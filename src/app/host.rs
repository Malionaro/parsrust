//! ParsRust host: PIN handshake (TCP) + screen capture -> H.264 -> UDP video,
//! remote input applied via enigo on a dedicated reader thread.

use crate::capture::{even, FrameSource, RawFrame, ScreenSource, TestPatternSource};
#[cfg(windows)]
use crate::capture::ScrapScreenSource;
use crate::codec::VideoEncoder;
use crate::input_host::HostInput;
use crate::protocol::{
    fragment, write_msg, ControlMsg, MsgReader, DEFAULT_PORT,
};
use anyhow::{Context, Result};
use std::io::{BufRead, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct HostConfig {
    pub listen: String,
    pub pin: String,
    /// Skip the operator approval prompt (unsafe dev mode, for tests/scripts).
    pub auto_accept: bool,
    pub fps: u32,
    pub bitrate_mbps: u32,
    pub test_pattern: bool,
    pub max_width: u32,
    pub seconds: u64,
    /// Stream audio (Opus) when the client also wants it.
    pub audio: bool,
    /// Capture backend: "auto" | "scrap" | "xcap".
    pub capture: String,
    /// Announce via mDNS (_parsrust._tcp, no secrets in TXT).
    pub discovery: bool,
    /// Seconds the PIN stays locked after 5 wrong attempts (0 = rotate immediately).
    pub pin_lockout_secs: u32,
    /// Encoder backend: "auto" | "nvenc" | "openh264".
    pub encoder: String,
}

struct PinState {
    pin: String,
    wrong_attempts: u32,
    locked_until: Option<Instant>,
}

pub enum PinGate {
    Accepted,
    Wrong,
    Locked(u64), // remaining seconds
}

impl PinState {
    /// One PIN attempt. After 5 wrong attempts the PIN locks for `lockout`
    /// (0 = legacy immediate rotation) instead of rotating silently: during
    /// the lock even the correct PIN is refused, time-based (not attempt
    /// based), which throttles online guessing far better than rotation.
    /// After expiry a fresh PIN is generated (printed on the host console).
    fn check(
        &mut self,
        attempt: &str,
        now: Instant,
        lockout: Duration,
        peer: &str,
    ) -> PinGate {
        if let Some(until) = self.locked_until {
            if now < until {
                return PinGate::Locked(until.duration_since(now).as_secs().max(1));
            }
            self.locked_until = None;
            self.pin = generate_pin_value();
            self.wrong_attempts = 0;
            eprintln!("PIN-Sperre abgelaufen (Versuch von {peer}), neue PIN: {}", self.pin);
            return PinGate::Wrong;
        }
        if constant_time_eq(attempt, &self.pin) {
            self.wrong_attempts = 0;
            return PinGate::Accepted;
        }
        self.wrong_attempts += 1;
        if self.wrong_attempts >= 5 {
            self.wrong_attempts = 0;
            if lockout.is_zero() {
                self.pin = generate_pin_value();
                eprintln!("5 Fehlversuche: neue PIN: {}", self.pin);
            } else {
                self.locked_until = Some(now + lockout);
                eprintln!("PIN locked by {peer} for {}s", lockout.as_secs());
            }
        }
        PinGate::Wrong
    }
}

/// OS CSPRNG bytes (PIN/session material must never come from a clock+PID
/// construction a LAN attacker could enumerate - Advisor P0).
fn os_random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    getrandom::fill(&mut buf).expect("OS random source unavailable");
    buf
}

fn generate_pin_value() -> String {
    let b = os_random_bytes::<4>();
    format!("{:06}", u32::from_le_bytes(b) % 1_000_000)
}

/// Constant-time equality for the PIN comparison (length is public: 6 digits).
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let (x, y) = (a.as_bytes(), b.as_bytes());
    let mut acc: u8 = if x.len() == y.len() { 0 } else { 1 };
    for i in 0..x.len().max(y.len()) {
        acc |= x.get(i).copied().unwrap_or(0) ^ y.get(i).copied().unwrap_or(0);
    }
    acc == 0
}

fn generate_pin(state: &Arc<Mutex<PinState>>) -> String {
    let pin = generate_pin_value();
    let mut s = state.lock().unwrap();
    s.pin = pin.clone();
    s.wrong_attempts = 0;
    s.locked_until = None;
    pin
}

fn local_ip() -> String {
    let sock = match UdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(_) => return "127.0.0.1".into(),
    };
    if sock.connect("8.8.8.8:80").is_ok() {
        if let Ok(addr) = sock.local_addr() {
            return addr.ip().to_string();
        }
    }
    "127.0.0.1".into()
}

pub fn bind_udp() -> Result<UdpSocket> {
    // Best-effort large buffers: IDR bursts are hundreds of packets.
    let sock = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None)
        .context("udp socket create")?;
    let _ = sock.set_send_buffer_size(4 * 1024 * 1024);
    let _ = sock.set_recv_buffer_size(4 * 1024 * 1024);
    sock.bind(&SocketAddr::from(([0u8, 0, 0, 0], 0)).into()).context("udp bind")?;
    Ok(sock.into())
}

pub fn run_host(cfg: HostConfig) -> Result<()> {
    // DPI awareness BEFORE any monitor enumeration/capture in this process,
    // otherwise at 125/150% scaling xcap coords and SendInput coords diverge.
    #[cfg(windows)]
    {
        let _ = enigo::set_dpi_awareness();
    }
    let listener = TcpListener::bind(&cfg.listen)
        .with_context(|| format!("cannot bind {}", cfg.listen))?;
    listener.set_nonblocking(true).ok();
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(DEFAULT_PORT);
    let ip = local_ip();

    let pin_state = Arc::new(Mutex::new(PinState {
        pin: String::new(),
        wrong_attempts: 0,
        locked_until: None,
    }));
    let initial_pin = if cfg.pin.is_empty() {
        generate_pin(&pin_state)
    } else {
        pin_state.lock().unwrap().pin = cfg.pin.clone();
        cfg.pin.clone()
    };

    // mDNS announcement for the host's lifetime (never contains the PIN).
    let _mdns_daemon = if cfg.discovery {
        match crate::discovery::register(port) {
            Ok(d) => {
                println!("  mDNS    : angekündigt (_parsrust._tcp, ohne PIN)");
                Some(d)
            }
            Err(e) => {
                eprintln!("mDNS deaktiviert (Registrierung fehlgeschlagen): {e:#}");
                None
            }
        }
    } else {
        None
    };

    println!("ParsRust Host (open-source Parsec-Alternative)");
    println!("  Adresse : {ip}:{port}   (auch 127.0.0.1:{port} lokal)");
    println!("  PIN     : {initial_pin}");
    println!("  Stream  : {} fps, {} Mbit/s, H.264/UDP, max. Breite {}", cfg.fps, cfg.bitrate_mbps, if cfg.max_width == 0 { "nativ".into() } else { cfg.max_width.to_string() });
    if cfg.test_pattern {
        println!("  Quelle  : TESTMUSTER (kein echtes Capture)");
    }
    if cfg.auto_accept {
        println!("  WARNUNG : --auto-accept aktiv (kein Operator-Prompt, nur fuer Tests!)");
    }
    println!("  Client  : parsrust client --host {ip}:{port} --pin {initial_pin}");
    println!("  ACHTUNG : Verkehr ist UNVERSCHLUESSELT - nur im vertrauten LAN nutzen, nicht ins Internet!");
    std::io::stdout().flush().ok();

    let busy = Arc::new(AtomicBool::new(false));
    let start = Instant::now();
    loop {
        if cfg.seconds > 0 && start.elapsed().as_secs() >= cfg.seconds {
            println!("Host: Zeitlimit erreicht, beende.");
            break;
        }
        match listener.accept() {
            Ok((stream, peer)) => {
                // Windows: accepted sockets inherit the listener's non-blocking
                // mode. Force blocking or every read returns WouldBlock instantly
                // (regression: session died after the first frame).
                let _ = stream.set_nonblocking(false);
                if busy
                    .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                    .is_err()
                {
                    let mut s = stream;
                    let _ = write_msg(&mut s, &ControlMsg::Reject {
                        message: "Host ist bereits mit einem Client verbunden (busy)".into(),
                    });
                    continue;
                }
                let cfg2 = cfg.clone();
                let pin_state2 = pin_state.clone();
                let busy2 = busy.clone();
                std::thread::spawn(move || {
                    if let Err(e) = handle_session(stream, peer, &cfg2, &pin_state2) {
                        eprintln!("Session beendet mit Fehler: {e:#}");
                    }
                    busy2.store(false, Ordering::SeqCst);
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                eprintln!("accept-Fehler: {e}");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    Ok(())
}

enum Source {
    Screen(ScreenSource),
    #[cfg(windows)]
    Scrap(ScrapScreenSource),
    Test(TestPatternSource),
}

impl FrameSource for Source {
    fn next_frame(&mut self, force_keyframe: bool) -> Result<Option<RawFrame>> {
        match self {
            Source::Screen(s) => s.next_frame(force_keyframe),
            #[cfg(windows)]
            Source::Scrap(s) => s.next_frame(force_keyframe),
            Source::Test(s) => s.next_frame(force_keyframe),
        }
    }
    fn width(&self) -> u32 {
        match self {
            Source::Screen(s) => s.width(),
            #[cfg(windows)]
            Source::Scrap(s) => s.width(),
            Source::Test(s) => s.width(),
        }
    }
    fn height(&self) -> u32 {
        match self {
            Source::Screen(s) => s.height(),
            #[cfg(windows)]
            Source::Scrap(s) => s.height(),
            Source::Test(s) => s.height(),
        }
    }
}

/// Creates the capture source. Returns (source, encode_w, encode_h, input_w, input_h).
/// Must be called on the thread that will use the source (capture handles are !Send).
fn make_source(
    test_pattern: bool,
    max_width: u32,
    capture: &str,
) -> Result<(Source, u32, u32, u32, u32)> {
    if test_pattern {
        let s = TestPatternSource::new(1280, 720);
        let (w, h) = (even(s.width()), even(s.height()));
        return Ok((Source::Test(s), w, h, w, h));
    }
    fn screen_source(max_width: u32) -> Result<(Source, u32, u32, u32, u32)> {
        let s = ScreenSource::new(max_width)?;
        let (w, h) = (even(s.width()), even(s.height()));
        let (iw, ih) = (s.real_width(), s.real_height());
        Ok((Source::Screen(s), w, h, iw, ih))
    }
    #[cfg(windows)]
    {
        if capture != "xcap" {
            match ScrapScreenSource::new(max_width) {
                Ok(s) => {
                    let (w, h) = (even(s.width()), even(s.height()));
                    let (iw, ih) = (s.real_width(), s.real_height());
                    return Ok((Source::Scrap(s), w, h, iw, ih));
                }
                Err(e) => {
                    if capture == "scrap" {
                        return Err(e).context("scrap capture explicitly requested but unavailable");
                    }
                    eprintln!("scrap nicht verfuegbar ({e:#}), Fallback: xcap");
                }
            }
        }
    }
    #[cfg(not(windows))]
    if capture == "scrap" {
        anyhow::bail!("scrap capture is Windows-only in v1 (use --capture xcap)");
    }
    screen_source(max_width)
}

fn approve_operator(peer: SocketAddr, auto_accept: bool) -> bool {
    if auto_accept {
        return true;
    }
    print!("Verbindung von {peer} anfragen. Annehmen? [y/N] ");
    std::io::stdout().flush().ok();
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(_) => {
            let a = line.trim().to_ascii_lowercase();
            a == "y" || a == "yes" || a == "j" || a == "ja"
        }
        Err(_) => false,
    }
}

fn handle_session(
    mut stream: TcpStream,
    peer: SocketAddr,
    cfg: &HostConfig,
    pin_state: &Arc<Mutex<PinState>>,
) -> Result<()> {
    stream.set_nodelay(true).ok();
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok();

    let mut reader = MsgReader::new(stream.try_clone()?);
    let hello = match reader.read_msg() {
        Some(ControlMsg::Hello { pin, udp_port, audio, .. }) => (pin, udp_port, audio),
        _ => {
            let _ = write_msg(&mut stream, &ControlMsg::Reject { message: "Erwartet: hello".into() });
            anyhow::bail!("ungueltiges Handshake von {peer}");
        }
    };
    let (pin, udp_port, client_audio) = hello;

    // PIN gate: 5 wrong attempts lock the PIN for pin_lockout_secs
    // (time-based throttling, also against correct-PIN guesses during lock).
    let gate = {
        let mut s = pin_state.lock().unwrap();
        s.check(
            &pin,
            Instant::now(),
            Duration::from_secs(cfg.pin_lockout_secs as u64),
            &peer.to_string(),
        )
    };
    match gate {
        PinGate::Accepted => {}
        PinGate::Locked(secs) => {
            eprintln!("PIN-Pruefung: gesperrt (noch {secs}s), Versuch von {peer} abgelehnt");
            let _ = write_msg(&mut stream, &ControlMsg::Reject {
                message: format!("PIN gesperrt (noch {secs}s)"),
            });
            anyhow::bail!("PIN gesperrt, Versuch von {peer}");
        }
        PinGate::Wrong => {
            let _ = write_msg(&mut stream, &ControlMsg::Reject {
                message: "Falsche PIN".into(),
            });
            anyhow::bail!("falsche PIN von {peer} (kein PIN-Wert geloggt)");
        }
    }

    if !approve_operator(peer, cfg.auto_accept) {
        let _ = write_msg(&mut stream, &ControlMsg::Reject {
            message: "Operator hat abgelehnt".into(),
        });
        anyhow::bail!("Verbindung von {peer} abgelehnt");
    }

    stream.set_read_timeout(None).ok();

    let session_id = u32::from_le_bytes(os_random_bytes::<4>()) | 1;
    let session: String = os_random_bytes::<16>().iter().map(|b| format!("{b:02x}")).collect();
    let writer = Arc::new(Mutex::new(stream.try_clone()?));

    let stop = Arc::new(AtomicBool::new(false));
    let force_key = Arc::new(AtomicBool::new(true));
    let frames_sent = Arc::new(AtomicU64::new(0));
    let target_bitrate = Arc::new(AtomicU64::new(
        (cfg.bitrate_mbps * 1_000_000).max(100_000) as u64,
    ));
    let target_fps = Arc::new(AtomicU64::new(cfg.fps.max(1) as u64));
    let bytes_sent = Arc::new(AtomicU64::new(0));

    let udp = bind_udp()?;
    let udp_target = SocketAddr::new(peer.ip(), udp_port);
    let test_pattern = cfg.test_pattern;
    let max_width = cfg.max_width;
    let capture_backend = cfg.capture.clone();
    let encoder_pref = cfg.encoder.clone();

    // Parse encoder mode BEFORE spawning the send thread so a bad
    // --encoder value is rejected to the client before Welcome (no thread yet).
    let encoder_mode = match crate::codec::EncoderMode::parse(&encoder_pref) {
        Ok(m) => m,
        Err(e) => {
            stop.store(true, Ordering::SeqCst);
            let _ = write_msg(&mut writer.lock().unwrap(), &ControlMsg::Reject {
                message: format!("Encoder: {e:#}"),
            });
            anyhow::bail!("Encoder: {e:#}");
        }
    };

    // The capture source is created INSIDE the send thread: xcap::Monitor is
    // !Send and must never cross a thread boundary. Dims/start go over channels
    // so Welcome is sent before the first video packet.
    let (dims_tx, dims_rx) =
        std::sync::mpsc::channel::<std::result::Result<(u32, u32, u32, u32), String>>();
    let (start_tx, start_rx) = std::sync::mpsc::channel::<()>();

    // Send thread: capture -> encode -> fragment -> UDP.
    let send_handle = {
        let stop2 = stop.clone();
        let force2 = force_key.clone();
        let frames2 = frames_sent.clone();
        let bitrate_target2 = target_bitrate.clone();
        let fps_target2 = target_fps.clone();
        let bytes2 = bytes_sent.clone();
        let writer2 = writer.clone();
        let bitrate = (cfg.bitrate_mbps * 1_000_000).max(100_000);
        let fps = cfg.fps.max(1);
        std::thread::spawn(move || {
            let (mut source, enc_w, enc_h, _iw, _ih) = match make_source(test_pattern, max_width, &capture_backend) {
                Ok(x) => x,
                Err(e) => {
                    let _ = dims_tx.send(Err(format!("{e:#}")));
                    stop2.store(true, Ordering::SeqCst);
                    return;
                }
            };
            let mut encoder =
                match VideoEncoder::with_mode_and_dims(encoder_mode, bitrate, fps, enc_w, enc_h) {
                    Ok(e) => e,
                    Err(e) => {
                        eprintln!("Encoder-Init fehlgeschlagen: {e:#}");
                        let _ = dims_tx.send(Err(format!("Encoder: {e:#}")));
                        stop2.store(true, Ordering::SeqCst);
                        return;
                    }
                };
            println!("Encoder: {}", encoder.backend_name());
            if dims_tx.send(Ok((enc_w, enc_h, _iw, _ih))).is_err() {
                return;
            }
            loop {
                if stop2.load(Ordering::SeqCst) {
                    return;
                }
                match start_rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(()) => break,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
            let mut frame_id: u32 = 0;
            let session_start = Instant::now();
            let mut next_tick = Instant::now();
            while !stop2.load(Ordering::SeqCst) {
                let cur_fps = fps_target2.load(Ordering::SeqCst).max(1) as u32;
                next_tick += Duration::from_micros(1_000_000 / cur_fps as u64);
                let now = Instant::now();
                if next_tick > now {
                    std::thread::sleep(next_tick - now);
                } else {
                    next_tick = now;
                }
                if cur_fps != encoder.fps() {
                    encoder.set_fps(cur_fps);
                }
                let target_bps = bitrate_target2.load(Ordering::SeqCst) as u32;
                if target_bps != encoder.bitrate_bps() {
                    if let Err(e) = encoder.set_bitrate(target_bps) {
                        eprintln!("Bitrate-Wechsel fehlgeschlagen: {e:#}");
                    }
                }
                let force_keyframe = force2.swap(false, Ordering::SeqCst);
                let frame = match source.next_frame(force_keyframe) {
                    Ok(Some(f)) => f,
                    Ok(None) => continue,
                    Err(e) => {
                        eprintln!("Capture-Fehler (weiter): {e:#}");
                        continue;
                    }
                };
                if force_keyframe {
                    encoder.force_keyframe();
                }
                let (bytes, is_key) = match encoder.encode(&frame) {
                    Ok(x) => x,
                    Err(e) => {
                        eprintln!("Encode-Fehler (weiter): {e:#}");
                        continue;
                    }
                };
                if bytes.is_empty() {
                    continue;
                }
                frame_id = frame_id.wrapping_add(1);
                let ts = session_start.elapsed().as_millis() as u64;
                let packets = fragment(session_id, frame_id, ts, frame.width, frame.height, is_key, &bytes);
                let mut failed = false;
                for (i, p) in packets.iter().enumerate() {
                    // Burst pacing: at most 16 packets per millisecond
                    // (64-packet bursts overflowed receiver buffers with
                    // large NVENC frames on loopback).
                    if i > 0 && i % 16 == 0 {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    match udp.send_to(p, udp_target) {
                        Ok(n) => {
                            bytes2.fetch_add(n as u64, Ordering::Relaxed);
                        }
                        Err(e) => {
                            eprintln!("UDP send fehlgeschlagen: {e}");
                            failed = true;
                            break;
                        }
                    }
                }
                if failed {
                    break;
                }
                let sent = frames2.fetch_add(1, Ordering::Relaxed) + 1;
                if sent % (fps as u64 * 2).max(1) == 0 {
                    let stats = ControlMsg::Stats {
                        fps: encoder.fps() as f32,
                        frames_sent: sent,
                        bytes_sent: bytes2.load(Ordering::Relaxed),
                    };
                    if let Ok(mut w) = writer2.lock() {
                        let _ = write_msg(&mut w, &stats);
                    }
                }
            }
        })
    };

    // Dims from the send thread -> Welcome -> start signal.
    let (width, height, input_w, input_h) = match dims_rx.recv() {
        Ok(Ok(d)) => d,
        Ok(Err(e)) => {
            let _ = write_msg(&mut writer.lock().unwrap(), &ControlMsg::Reject {
                message: e.clone(),
            });
            stop.store(true, Ordering::SeqCst);
            anyhow::bail!("{e}");
        }
        Err(_) => anyhow::bail!("Send-Thread beendet vor Sitzungsstart"),
    };
    let negotiated_audio = cfg.audio && client_audio;
    write_msg(&mut writer.lock().unwrap(), &ControlMsg::Welcome {
        session,
        session_id,
        width,
        height,
        fps: cfg.fps,
        audio: negotiated_audio,
    })?;
    let _ = start_tx.send(());
    println!("Session aktiv mit {peer}: {width}x{height} @ {} fps, Audio: {}", cfg.fps,
        if negotiated_audio { "an (Opus 48kHz)" } else { "aus" });

    // Audio thread: capture source -> Opus -> UDP packets on the same socket
    // address the client already uses for video (demuxed by "PSA1" magic).
    let audio_sent = Arc::new(AtomicU64::new(0));
    let audio_handle = if negotiated_audio {
        let stop_a = stop.clone();
        let sent_a = audio_sent.clone();
        let testp = cfg.test_pattern;
        Some(std::thread::spawn(move || {
            use crate::audio::AudioSource as _;
            let mut source = match crate::audio::AnyAudioSource::for_host(testp, stop_a.clone()) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("Audio deaktiviert (Quelle nicht verfuegbar): {e:#}");
                    return;
                }
            };
            let mut encoder = match crate::audio::OpusAudioEncoder::new() {
                Ok(e) => e,
                Err(e) => {
                    eprintln!("Audio deaktiviert (Opus-Encoder): {e:#}");
                    return;
                }
            };
            let udp_a = match bind_udp() {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("Audio deaktiviert (UDP): {e:#}");
                    return;
                }
            };
            let start = Instant::now();
            let mut seq: u32 = 0;
            while !stop_a.load(Ordering::SeqCst) {
                let samples = match source.next_frame() {
                    Ok(Some(s)) => s,
                    Ok(None) => break,
                    Err(e) => {
                        eprintln!("Audio-Capture-Fehler (Audio aus): {e:#}");
                        break;
                    }
                };
                if samples.len() != crate::audio::FRAME_F32_LEN {
                    continue;
                }
                let payload = match encoder.encode(&samples) {
                    Ok(p) => p,
                    Err(_) => continue,
                };
                if payload.is_empty() || payload.len() > 1200 {
                    continue;
                }
                let pkt = crate::protocol::AudioPacket::new(
                    seq,
                    start.elapsed().as_millis() as u64,
                    session_id,
                    payload,
                );
                seq = seq.wrapping_add(1);
                if udp_a.send_to(&pkt.encode(), udp_target).is_ok() {
                    sent_a.fetch_add(1, Ordering::Relaxed);
                }
            }
        }))
    } else {
        None
    };

    // Cursor thread (Issue #9): poll OS cursor ~20 Hz, send only on change.
    #[cfg(windows)]
    let cursor_handle = {
        let stop_c = stop.clone();
        let writer_c = writer.clone();
        Some(std::thread::spawn(move || {
            let mut last: Option<(bool, crate::protocol::CursorShape)> = None;
            while !stop_c.load(Ordering::SeqCst) {
                if let Some(sample) = crate::cursor::sample_cursor() {
                    let key = (sample.visible, sample.shape.clone());
                    if last.as_ref() != Some(&key) {
                        last = Some(key);
                        let msg = ControlMsg::Cursor {
                            visible: sample.visible,
                            shape: sample.shape,
                        };
                        if let Ok(mut w) = writer_c.lock() {
                            let _ = write_msg(&mut w, &msg);
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }))
    };
    #[cfg(not(windows))]
    let cursor_handle: Option<std::thread::JoinHandle<()>> = None;

    // Input thread (this thread): TCP reader -> enigo.
    let mut host_input = HostInput::new(input_w.max(width), input_h.max(height)).ok();
    let initial_bps = (cfg.bitrate_mbps * 1_000_000).max(100_000);
    let mut bitrate_controller = BitrateController::new(initial_bps, initial_bps);
    let mut prev_fb = (0u64, 0u64, 0u64); // completed, dropped, decode_errors
    loop {
        match reader.read_msg_result() {
            Ok(Some(msg)) => match msg {
                ControlMsg::Input { event } => {
                    if let Some(hi) = host_input.as_mut() {
                        hi.apply(&event);
                    }
                }
                ControlMsg::RequestKeyframe => force_key.store(true, Ordering::SeqCst),
                ControlMsg::Reject { .. }
                | ControlMsg::Welcome { .. }
                | ControlMsg::Hello { .. }
                | ControlMsg::Cursor { .. } => {}
                ControlMsg::Feedback {
                    frames_completed,
                    frames_dropped,
                    decode_errors,
                    ..
                } => {
                    let c_delta = frames_completed.saturating_sub(prev_fb.0);
                    let d_delta = frames_dropped.saturating_sub(prev_fb.1);
                    let e_delta = decode_errors.saturating_sub(prev_fb.2);
                    prev_fb = (frames_completed, frames_dropped, decode_errors);
                    if let Some(new_bps) = bitrate_controller
                        .on_feedback(c_delta, d_delta, e_delta, Instant::now())
                    {
                        let total = c_delta + d_delta;
                        let loss_pct =
                            if total > 0 { d_delta as f64 * 100.0 / total as f64 } else { 0.0 };
                        eprintln!(
                            "Host: Bitrate angepasst auf {} kbit/s (Verlust {:.1}%, Decoder-Fehler +{}, Feedback completed+{} dropped+{})",
                            new_bps / 1000, loss_pct, e_delta, c_delta, d_delta
                        );
                        target_bitrate.store(new_bps as u64, Ordering::SeqCst);
                    }
                }
                ControlMsg::SetFps { fps } => {
                    let clamped = fps.clamp(5, 240);
                    target_fps.store(clamped as u64, Ordering::SeqCst);
                    eprintln!("Host: FPS gesetzt auf {clamped}");
                }
                ControlMsg::SetBitrate { bitrate_mbps } => {
                    let bps = bitrate_mbps.clamp(1, 50) * 1_000_000;
                    let applied = bitrate_controller.force_target(bps);
                    target_bitrate.store(applied as u64, Ordering::SeqCst);
                    eprintln!("Host: Bitrate-Ziel {} kbit/s (Client-Wunsch)", applied / 1000);
                }
                ControlMsg::Stats { .. } => {}
            },
            Ok(None) => {
                eprintln!("Host: TCP-EOF von {peer} (Client getrennt)");
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
                || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                // Defensive: a timeout is not a disconnect.
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            Err(e) => {
                eprintln!("Host: TCP-Lesefehler {e} (kind={:?})", e.kind());
                break;
            }
        }
    }
    if let Some(hi) = host_input.as_mut() {
        hi.release_all();
    }
    stop.store(true, Ordering::SeqCst);
    let _ = send_handle.join();
    if let Some(h) = audio_handle {
        let _ = h.join();
    }
    if let Some(h) = cursor_handle {
        let _ = h.join();
    }
    println!("Session mit {peer} beendet ({} Frames gesendet, {} Audio-Pakete).",
        frames_sent.load(Ordering::Relaxed), audio_sent.load(Ordering::Relaxed));

    // One-time PIN: rotate after every successful session.
    let new_pin = generate_pin(pin_state);
    println!("Neue PIN fuer die naechste Verbindung: {new_pin}");
    println!("  Client  : parsrust client --host {ip}:{port} --pin {new_pin}", ip = local_ip(), port = cfg.listen.rsplit(':').next().unwrap_or("47990"));
    Ok(())
}

/// Adaptive bitrate controller (Issue #6): reacts to client feedback windows.
/// - loss > 5% or any decode error: step down 20% (at most every 2 s)
/// - loss < 1% for 3 consecutive windows: step up 15%
/// - 1–5% dead zone: hold (hysteresis against ping-pong)
/// - clamped to [500 kbit/s, negotiated max]
pub struct BitrateController {
    current_bps: u32,
    min_bps: u32,
    max_bps: u32,
    last_adjust: Instant,
    good_streak: u32,
}

impl BitrateController {
    pub fn new(initial_bps: u32, max_bps: u32) -> Self {
        let max_bps = max_bps.max(500_000);
        Self {
            current_bps: initial_bps.clamp(500_000, max_bps),
            min_bps: 500_000,
            max_bps,
            last_adjust: Instant::now(),
            good_streak: 0,
        }
    }

    pub fn current_bps(&self) -> u32 {
        self.current_bps
    }

    /// Force a new target bitrate (client UI slider): raises the ceiling
    /// to at least `bps` so adaptive up-steps can exceed the initial
    /// negotiated max, and jumps straight to the clamped target.
    pub fn force_target(&mut self, bps: u32) -> u32 {
        self.max_bps = bps.max(500_000);
        self.current_bps = bps.clamp(self.min_bps, self.max_bps);
        self.last_adjust = Instant::now();
        self.good_streak = 0;
        self.current_bps
    }

    /// Feed one feedback window (deltas since last feedback).
    /// Returns Some(new_bps) when the target changed.
    pub fn on_feedback(
        &mut self,
        completed_delta: u64,
        dropped_delta: u64,
        decode_errors_delta: u64,
        now: Instant,
    ) -> Option<u32> {
        let total = completed_delta + dropped_delta;
        if total == 0 {
            return None;
        }
        if now.duration_since(self.last_adjust) < Duration::from_secs(2) {
            return None; // cooldown
        }
        let loss = dropped_delta as f64 / total as f64;
        let apply = |c: &mut Self, new_bps: u32, now: Instant| -> Option<u32> {
            let new_bps = new_bps.clamp(c.min_bps, c.max_bps);
            if new_bps != c.current_bps {
                c.current_bps = new_bps;
                c.last_adjust = now;
                Some(new_bps)
            } else {
                None
            }
        };
        if loss > 0.05 || decode_errors_delta > 0 {
            self.good_streak = 0;
            let new_bps = (self.current_bps as f64 * 0.8) as u32;
            apply(self, new_bps, now)
        } else if loss < 0.01 {
            self.good_streak += 1;
            if self.good_streak >= 3 {
                self.good_streak = 0;
                let new_bps = (self.current_bps as f64 * 1.15) as u32;
                apply(self, new_bps, now)
            } else {
                None
            }
        } else {
            self.good_streak = 0;
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration as D;

    #[test]
    fn bitrate_steps_down_on_loss_and_up_after_streak() {
        let t0 = Instant::now();
        let mut c = BitrateController::new(10_000_000, 10_000_000);
        // Cooldown: immediate feedback is ignored.
        assert_eq!(c.on_feedback(90, 10, 0, t0), None);
        // 10% loss after cooldown: -20%.
        assert_eq!(c.on_feedback(90, 10, 0, t0 + D::from_secs(3)), Some(8_000_000));
        // Three clean windows (2 s apart) step back up 15%.
        assert_eq!(c.on_feedback(100, 0, 0, t0 + D::from_secs(5)), None);
        assert_eq!(c.on_feedback(100, 0, 0, t0 + D::from_secs(7)), None);
        assert_eq!(c.on_feedback(100, 0, 0, t0 + D::from_secs(9)), Some(9_200_000));
        // Dead zone (3% loss): hold.
        assert_eq!(c.on_feedback(97, 3, 0, t0 + D::from_secs(11)), None);
        assert_eq!(c.current_bps(), 9_200_000);
    }

    #[test]
    fn bitrate_decode_error_steps_down_and_clamps() {
        let t0 = Instant::now();
        let mut c = BitrateController::new(600_000, 10_000_000);
        // Decode error alone (no frame loss) still steps down, clamped to min.
        assert_eq!(c.on_feedback(100, 0, 2, t0 + D::from_secs(3)), Some(500_000));
        // Already at min: no further change reported.
        assert_eq!(c.on_feedback(90, 10, 0, t0 + D::from_secs(5)), None);
        // Max clamp: good streaks at max report no change.
        let mut c2 = BitrateController::new(10_000_000, 10_000_000);
        for i in 0..3 {
            assert_eq!(
                c2.on_feedback(100, 0, 0, t0 + D::from_secs(3 + i * 2)),
                None,
                "window {i}"
            );
        }
        assert_eq!(c2.current_bps(), 10_000_000);
    }

    #[test]
    fn bitrate_force_target_raises_max_and_clamps_min() {
        let t0 = Instant::now();
        let mut c = BitrateController::new(10_000_000, 10_000_000);
        // Force above the negotiated max: ceiling rises with it.
        assert_eq!(c.force_target(20_000_000), 20_000_000);
        assert_eq!(c.current_bps(), 20_000_000);
        // Step down on loss (cooldown from force_target has elapsed by t0+3s)...
        assert_eq!(c.on_feedback(90, 10, 0, t0 + D::from_secs(3)), Some(16_000_000));
        // ...and good streaks can step back up past the old 10 Mbit/s ceiling.
        assert_eq!(c.on_feedback(100, 0, 0, t0 + D::from_secs(5)), None);
        assert_eq!(c.on_feedback(100, 0, 0, t0 + D::from_secs(7)), None);
        assert_eq!(c.on_feedback(100, 0, 0, t0 + D::from_secs(9)), Some(18_400_000));
        assert!(c.current_bps() > 10_000_000);
        // Clamp to the 500 kbit/s minimum.
        assert_eq!(c.force_target(100_000), 500_000);
        assert_eq!(c.current_bps(), 500_000);
    }

    #[test]
    fn pin_gate_locks_after_five_wrong_and_rotates_after_expiry() {
        let t0 = Instant::now();
        let lockout = D::from_secs(60);
        let mut s = PinState {
            pin: "123456".to_string(),
            wrong_attempts: 0,
            locked_until: None,
        };
        for _ in 0..4 {
            assert!(matches!(s.check("000000", t0, lockout, "127.0.0.1:1"), PinGate::Wrong));
        }
        // 5th wrong: locks now.
        assert!(matches!(s.check("000000", t0, lockout, "127.0.0.1:1"), PinGate::Wrong));
        assert!(s.locked_until.is_some());
        // Correct PIN during lock is still refused (time-based throttle).
        match s.check("123456", t0 + D::from_secs(10), lockout, "127.0.0.1:1") {
            PinGate::Locked(secs) => assert!((45..=60).contains(&secs), "{secs}"),
            _ => panic!("expected Locked during lockout"),
        }
        // After expiry the PIN has rotated: old PIN is just wrong...
        assert!(matches!(s.check("123456", t0 + D::from_secs(61), lockout, "127.0.0.1:1"), PinGate::Wrong));
        assert!(s.locked_until.is_none());
        let rotated = s.pin.clone();
        assert_ne!(rotated, "123456");
        assert_eq!(rotated.len(), 6);
        // ...and the rotated PIN works.
        assert!(matches!(s.check(&rotated, t0 + D::from_secs(62), lockout, "127.0.0.1:1"), PinGate::Accepted));
    }

    #[test]
    fn pin_gate_zero_lockout_rotates_immediately() {
        let t0 = Instant::now();
        let mut s = PinState {
            pin: "123456".to_string(),
            wrong_attempts: 0,
            locked_until: None,
        };
        for _ in 0..5 {
            assert!(matches!(s.check("000000", t0, D::from_secs(0), "127.0.0.1:1"), PinGate::Wrong));
        }
        assert!(s.locked_until.is_none());
        assert_ne!(s.pin, "123456");
    }
}
