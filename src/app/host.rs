//! ParsRust host: PIN handshake (TCP) + screen capture -> H.264 -> UDP video,
//! remote input applied via enigo on a dedicated reader thread.

use crate::capture::{even, FrameSource, RawFrame, ScreenSource, TestPatternSource};
#[cfg(windows)]
use crate::capture::ScrapScreenSource;
use crate::codec::VideoEncoder;
use crate::input_host::HostInput;
use crate::net::crypto::ControlStream;
use crate::protocol::{
    b64_decode, b64_encode, fragment, received_files_dir, sanitize_received_file_name, write_msg,
    ControlMsg, MsgReader, DEFAULT_PORT,
};
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::io::{BufRead, Read, Write};
use std::net::{SocketAddr, TcpListener, UdpSocket};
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
    /// Capture monitor index (`monitors-json` enumeration); None = primary.
    pub monitor_index: Option<usize>,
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
    /// Accept gamepad input (--gamepad): ViGEm sink if driver present, else mock sink.
    pub gamepad: bool,
    /// Noise-IK protocol v2 (encrypted TCP control); requires a host key.
    pub proto_v2: bool,
    /// Also accept v1 cleartext clients (only together with `proto_v2`).
    pub allow_cleartext_v1: bool,
    /// Optional relay server address (e.g. "relay.example.com:47998").
    pub relay: Option<String>,
    /// Numeric relay pairing code (e.g. "424242") used together with `relay`.
    pub relay_code: Option<String>,
    /// PIN check disabled (--no-pin; only for trusted networks).
    pub no_pin: bool,
    /// Capture all monitors simultaneously, tiled side by side (--all-monitors).
    pub all_monitors: bool,
}

struct PinState {
    pin: String,
    wrong_attempts: u32,
    locked_until: Option<Instant>,
    /// --no-pin: every attempt is accepted (trusted networks only).
    disabled: bool,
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
        if self.disabled {
            return PinGate::Accepted;
        }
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
    bind_udp_port(0)
}

/// Like `bind_udp`, but on a specific local port. The host binds its
/// session UDP socket to the TCP listen port so a client's UDP hole
/// punch (sent to that exact endpoint) creates the NAT mapping the
/// returning video stream needs.
pub fn bind_udp_port(port: u16) -> Result<UdpSocket> {
    // Best-effort large buffers: IDR bursts are hundreds of packets.
    let sock = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None)
        .context("udp socket create")?;
    let _ = sock.set_send_buffer_size(4 * 1024 * 1024);
    let _ = sock.set_recv_buffer_size(4 * 1024 * 1024);
    sock.bind(&SocketAddr::from(([0u8, 0, 0, 0], port)).into())
        .with_context(|| format!("udp bind :{port}"))?;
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

    // Protocol v2: the host key must load before the banner/server can start
    // (no silent fallback to cleartext).
    let host_priv: Option<Arc<Vec<u8>>> = if cfg.proto_v2 {
        match crate::net::crypto::load_or_create_host_key() {
            Ok((privk, pubk)) => {
                println!("  HostKey: {}", crate::net::crypto::hex_encode(&pubk));
                println!(
                    "  Fingerprint: {}",
                    crate::net::crypto::fingerprint_sha256(&pubk)
                );
                Some(Arc::new(privk))
            }
            Err(e) => return Err(e).context("Host-Key laden fehlgeschlagen"),
        }
    } else {
        None
    };

    let pin_state = Arc::new(Mutex::new(PinState {
        pin: String::new(),
        wrong_attempts: 0,
        locked_until: None,
        disabled: cfg.no_pin,
    }));
    let initial_pin = if cfg.no_pin {
        String::new()
    } else if cfg.pin.is_empty() {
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

    // UDP discovery responder (broadcast probes; also reachable across
    // routed VPN subnets where mDNS multicast does not propagate).
    let _udp_discovery = if cfg.discovery {
        Some(crate::discovery::spawn_udp_responder(port))
    } else {
        None
    };

    println!("ParsRust Host (open-source Parsec-Alternative)");
    println!("  Adresse : {ip}:{port}   (auch 127.0.0.1:{port} lokal)");
    if cfg.no_pin {
        println!("  PIN     : (keine - offen, nur vertrauenswuerdiges Netz!)");
    } else {
        println!("  PIN     : {initial_pin}");
    }
    println!("  Stream  : {} fps, {} Mbit/s, H.264/UDP, max. Breite {}", cfg.fps, cfg.bitrate_mbps, if cfg.max_width == 0 { "nativ".into() } else { cfg.max_width.to_string() });
    if cfg.test_pattern {
        println!("  Quelle  : TESTMUSTER (kein echtes Capture)");
    }
    if cfg.proto_v2 {
        if cfg.allow_cleartext_v1 {
            println!("  Protokoll: v2 (Noise-IK, TCP verschlüsselt) + v1-Klartext erlaubt");
        } else {
            println!("  Protokoll: v2 (Noise-IK, TCP verschlüsselt)");
        }
    }
    if cfg.auto_accept {
        println!("  WARNUNG : --auto-accept aktiv (kein Operator-Prompt, nur fuer Tests!)");
    }
    println!("  Client  : parsrust client --host {ip}:{port} --pin {initial_pin}");
    // Optional relay server agent: keeps outbound TCP registered and routes UDP
    // video/audio through the relay with a 12-byte header (no port forwarding).
    let stop_relay = Arc::new(AtomicBool::new(false));
    let _relay_agent = match (cfg.relay.as_deref(), cfg.relay_code.as_deref()) {
        (Some(r), Some(c)) if !r.trim().is_empty() && !c.trim().is_empty() => {
            let _ = crate::net::relay::parse_relay_code(c)?;
            println!("  Relay   : {r} (Code {c})");
            println!("  Client  : parsrust client --relay {r} --relay-code {c} --pin {initial_pin}");
            Some(crate::net::relay::spawn_host_agent(
                r.trim().to_string(),
                c.trim().to_string(),
                port,
                stop_relay.clone(),
            ))
        }
        (Some(_), None) | (None, Some(_)) => {
            anyhow::bail!("--relay und --relay-code muessen zusammen angegeben werden");
        }
        _ => None,
    };
    if cfg.proto_v2 {
        println!("  Internet: mit Proto-v2 verschluesselt; ueber Portweiterleitung (TCP+UDP {port}) oder VPN (Tailscale/WireGuard) erreichbar.");
    } else {
        println!("  ACHTUNG : Verkehr ist UNVERSCHLUESSELT - nur im vertrauten LAN nutzen, nicht ins Internet!");
    }
    std::io::stdout().flush().ok();

    // Best-effort public IPv4 (for manual port-forward setups): a plain
    // HTTP GET against ipify in a side thread; silently absent offline.
    fn public_ipv4() -> Option<String> {
        use std::io::{Read as _, Write as _};
        use std::net::{TcpStream, ToSocketAddrs as _};
        let mut addrs = ("api.ipify.org", 80u16).to_socket_addrs().ok()?;
        let addr = addrs.next()?;
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).ok()?;
        stream.set_read_timeout(Some(Duration::from_secs(3))).ok();
        stream.write_all(b"GET / HTTP/1.0\r\nHost: api.ipify.org\r\n\r\n").ok()?;
        let mut resp = String::new();
        std::io::Read::by_ref(&mut stream).take(4096).read_to_string(&mut resp).ok()?;
        let body = resp.rsplit("\r\n").next()?.trim();
        body.parse::<std::net::Ipv4Addr>().ok().map(|ip| ip.to_string())
    }
    {
        let port_c = port;
        std::thread::spawn(move || {
            if let Some(public_ip) = public_ipv4() {
                println!("  Internet: {public_ip}:{port_c} (Portweiterleitung TCP+UDP {port_c} am Router noetig, oder VPN/Tailscale nutzen)");
                std::io::stdout().flush().ok();
            }
        });
    }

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
                let _ = stream.set_nodelay(true);
                if cfg.proto_v2 {
                    // Short peek timeout: the accept loop must never stall
                    // for long on an idle pre-connection (clients send their
                    // first byte immediately after connecting). 2s instead of
                    // 500ms: first-launch AV scans can delay the client.
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut b = [0u8; 1];
                    match stream.peek(&mut b) {
                        Ok(n) if n > 0 && b[0] == b'X' => {
                            eprintln!("Probe: 'X' gepeeked, starte Probe-Thread");
                            if let Some(host_priv_probe) = host_priv.clone() {
                                let mut probe_stream = stream;
                                // handle_probe expects the 'X' mode byte already consumed.
                                let mut mode = [0u8; 1];
                                if let Err(e) = probe_stream.read_exact(&mut mode) {
                                    eprintln!("Probe-Modus-Byte lesen fehlgeschlagen: {e:#}");
                                    continue;
                                }
                                std::thread::spawn(move || {
                                    if let Err(e) = crate::net::crypto::handle_probe(
                                        &mut probe_stream,
                                        host_priv_probe.as_slice(),
                                    ) {
                                        eprintln!("Probe-Fehler: {e:#}");
                                    }
                                });
                            }
                            continue;
                        }
                        _ => {}
                    }
                }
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
                let host_priv2 = host_priv.clone();
                std::thread::spawn(move || {
                    let result: Result<()> = (|| {
                        let mut stream = stream;
                        if cfg2.proto_v2 {
                            let mut b = [0u8; 1];
                            let peeked = match stream.peek(&mut b) {
                                Ok(n) if n > 0 => Some(b[0]),
                                _ => None,
                            };
                            if peeked == Some(b'I') {
                                let mut mode = [0u8; 1];
                                if let Err(e) = stream.read_exact(&mut mode) {
                                    eprintln!("Noise-Modus-Byte lesen fehlgeschlagen: {e:#}");
                                    return Ok(());
                                }
                                let Some(host_priv_session) = host_priv2.as_deref() else {
                                    eprintln!("Noise-Handshake fehlgeschlagen: kein Host-Key");
                                    return Ok(());
                                };
                                match crate::net::crypto::establish_responder(
                                    stream,
                                    host_priv_session,
                                ) {
                                    Ok((writer_ctrl, reader_ctrl)) => {
                                        let arcs = writer_ctrl.transport_arcs();
                                        handle_session(
                                            reader_ctrl,
                                            Arc::new(Mutex::new(writer_ctrl)),
                                            peer,
                                            &cfg2,
                                            &pin_state2,
                                            true,
                                            arcs,
                                        )
                                    }
                                    Err(e) => {
                                        eprintln!("Noise-Handshake fehlgeschlagen: {e:#}");
                                        Ok(())
                                    }
                                }
                            } else if cfg2.allow_cleartext_v1 {
                                let reader_ctrl =
                                    ControlStream::Plain(stream.try_clone()?);
                                let writer_ctrl =
                                    ControlStream::Plain(stream.try_clone()?);
                                handle_session(
                                    reader_ctrl,
                                    Arc::new(Mutex::new(writer_ctrl)),
                                    peer,
                                    &cfg2,
                                    &pin_state2,
                                    false,
                                    None,
                                )
                            } else {
                                let mut reject_stream = stream;
                                let _ = reject_stream.write_all(
                                    b"{\"type\":\"reject\",\"message\":\"Host verlangt Protokoll v2 (Noise-IK): starte Client mit --proto-v2\"}\n",
                                );
                                let _ = reject_stream.flush();
                                Ok(())
                            }
                        } else {
                            let reader_ctrl = ControlStream::Plain(stream.try_clone()?);
                            let writer_ctrl = ControlStream::Plain(stream.try_clone()?);
                            handle_session(
                                reader_ctrl,
                                Arc::new(Mutex::new(writer_ctrl)),
                                peer,
                                &cfg2,
                                &pin_state2,
                                false,
                                None,
                            )
                        }
                    })();
                    if let Err(e) = result {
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
    stop_relay.store(true, Ordering::SeqCst);
    Ok(())
}

enum Source {
    Screen(ScreenSource),
    #[cfg(windows)]
    Scrap(ScrapScreenSource),
    Test(TestPatternSource),
    /// All monitors tiled side by side into one canvas (xcap only).
    Composite(crate::capture::CompositeSource),
}

impl FrameSource for Source {
    fn next_frame(&mut self, force_keyframe: bool) -> Result<Option<RawFrame>> {
        match self {
            Source::Screen(s) => s.next_frame(force_keyframe),
            #[cfg(windows)]
            Source::Scrap(s) => s.next_frame(force_keyframe),
            Source::Test(s) => s.next_frame(force_keyframe),
            Source::Composite(s) => s.next_frame(force_keyframe),
        }
    }
    fn width(&self) -> u32 {
        match self {
            Source::Screen(s) => s.width(),
            #[cfg(windows)]
            Source::Scrap(s) => s.width(),
            Source::Test(s) => s.width(),
            Source::Composite(s) => s.width(),
        }
    }
    fn height(&self) -> u32 {
        match self {
            Source::Screen(s) => s.height(),
            #[cfg(windows)]
            Source::Scrap(s) => s.height(),
            Source::Test(s) => s.height(),
            Source::Composite(s) => s.height(),
        }
    }
}

/// Creates the capture source. Returns (source, encode_w, encode_h, input_w, input_h).
/// Must be called on the thread that will use the source (capture handles are !Send).
fn make_source(
    test_pattern: bool,
    max_width: u32,
    capture: &str,
    monitor_index: Option<usize>,
    all_monitors: bool,
) -> Result<(Source, u32, u32, u32, u32)> {
    if test_pattern {
        let s = TestPatternSource::new(1280, 720);
        let (w, h) = (even(s.width()), even(s.height()));
        return Ok((Source::Test(s), w, h, w, h));
    }
    if all_monitors {
        let s = crate::capture::CompositeSource::new_all_monitors(max_width)?;
        let (w, h) = (even(s.width()), even(s.height()));
        let (iw, ih) = (s.real_width(), s.real_height());
        return Ok((Source::Composite(s), w, h, iw, ih));
    }
    fn screen_source(max_width: u32, monitor_index: Option<usize>) -> Result<(Source, u32, u32, u32, u32)> {
        let s = ScreenSource::with_monitor(max_width, monitor_index)?;
        let (w, h) = (even(s.width()), even(s.height()));
        let (iw, ih) = (s.real_width(), s.real_height());
        Ok((Source::Screen(s), w, h, iw, ih))
    }
    // A chosen index refers to the xcap enumeration (monitors-json / UI
    // list). Route indexed requests through xcap so the user's selection
    // is exactly the streamed display (scrap enumeration order differs
    // and includes virtual adapters), unless scrap was explicit.
    if monitor_index.is_some() && capture != "scrap" {
        return screen_source(max_width, monitor_index);
    }
    #[cfg(windows)]
    {
        if capture != "xcap" {
            match ScrapScreenSource::with_monitor(max_width, monitor_index) {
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
    screen_source(max_width, monitor_index)
}

fn approve_operator(peer: SocketAddr, auto_accept: bool) -> bool {
    if auto_accept {
        return true;
    }
    // Emit a newline-terminated marker so external UIs (WinUI 3) reading
    // stdout line-by-line see the approval request immediately.
    println!("PARSRUST_APPROVAL_REQUEST:{peer}");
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
    reader: ControlStream,
    writer: Arc<Mutex<ControlStream>>,
    peer: SocketAddr,
    cfg: &HostConfig,
    pin_state: &Arc<Mutex<PinState>>,
    secure: bool,
    udp_crypto: Option<(
        Arc<snow::StatelessTransportState>,
        Arc<std::sync::atomic::AtomicU64>,
        Arc<Mutex<crate::net::crypto::ReplayWindow>>,
    )>,
) -> Result<()> {
    let _ = reader.set_nodelay(true);
    let _ = reader.set_read_timeout(Some(Duration::from_secs(10)));

    let mut reader = MsgReader::new(reader);
    let hello = match reader.read_msg() {
        Some(ControlMsg::Hello { pin, udp_port, audio, version, .. }) => {
            (pin, udp_port, audio, version)
        }
        _ => {
            if let Ok(mut w) = writer.lock() {
                let _ = write_msg(
                    &mut *w,
                    &ControlMsg::Reject { message: "Erwartet: hello".into() },
                );
            }
            anyhow::bail!("ungueltiges Handshake von {peer}");
        }
    };
    let (pin, udp_port, client_audio, client_version) = hello;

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
            if let Ok(mut w) = writer.lock() {
                let _ = write_msg(
                    &mut *w,
                    &ControlMsg::Reject {
                        message: format!("PIN gesperrt (noch {secs}s)"),
                    },
                );
            }
            anyhow::bail!("PIN gesperrt, Versuch von {peer}");
        }
        PinGate::Wrong => {
            if let Ok(mut w) = writer.lock() {
                let _ = write_msg(
                    &mut *w,
                    &ControlMsg::Reject {
                        message: "Falsche PIN".into(),
                    },
                );
            }
            anyhow::bail!("falsche PIN von {peer} (kein PIN-Wert geloggt)");
        }
    }

    if secure && client_version != 2 {
        if let Ok(mut w) = writer.lock() {
            let _ = write_msg(
                &mut *w,
                &ControlMsg::Reject {
                    message: "unsupported protocol version: host=v2 client=v1".into(),
                },
            );
        }
        anyhow::bail!("unsupported protocol version: host=v2 client=v1 von {peer}");
    }

    if !approve_operator(peer, cfg.auto_accept) {
        if let Ok(mut w) = writer.lock() {
            let _ = write_msg(
                &mut *w,
                &ControlMsg::Reject {
                    message: "Operator hat abgelehnt".into(),
                },
            );
        }
        anyhow::bail!("Verbindung von {peer} abgelehnt");
    }

    if let Ok(w) = writer.lock() {
        let _ = w.set_read_timeout(None);
    }

    let session_id = u32::from_le_bytes(os_random_bytes::<4>()) | 1;
    let session: String = os_random_bytes::<16>().iter().map(|b| format!("{b:02x}")).collect();

    let stop = Arc::new(AtomicBool::new(false));
    let force_key = Arc::new(AtomicBool::new(true));
    let frames_sent = Arc::new(AtomicU64::new(0));
    let target_bitrate = Arc::new(AtomicU64::new(
        (cfg.bitrate_mbps * 1_000_000).max(100_000) as u64,
    ));
    let target_fps = Arc::new(AtomicU64::new(cfg.fps.max(1) as u64));
    let bytes_sent = Arc::new(AtomicU64::new(0));

    // Bind the session UDP socket to the listen port (hole-punch endpoint
    // for clients behind NAT/VPN); fall back to an ephemeral port.
    let listen_udp_port = cfg
        .listen
        .rsplit(':')
        .next()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(DEFAULT_PORT);
    let udp = match bind_udp_port(listen_udp_port) {
        Ok(s) => s,
        Err(e) => {
            eprintln!(
                "Host: UDP-Bind auf Listen-Port {listen_udp_port} fehlgeschlagen ({e:#}), Fallback: ephemerer Port (NAT-Hole-Punch ggf. eingeschraenkt)"
            );
            bind_udp()?
        }
    };
    let relay_udp: Option<(SocketAddr, u32)> = match (cfg.relay.as_deref(), cfg.relay_code.as_deref()) {
        (Some(r), Some(c)) if !r.trim().is_empty() && !c.trim().is_empty() => {
            use std::net::ToSocketAddrs as _;
            let code_num = crate::net::relay::parse_relay_code(c)?;
            let raddr = r
                .trim()
                .to_socket_addrs()
                .with_context(|| format!("Relay-Adresse '{r}' nicht aufloesbar"))?
                .next()
                .context("Relay-Adresse aufgeloest zu nichts")?;
            Some((raddr, code_num))
        }
        _ => None,
    };
    let udp_target = relay_udp
        .map(|(raddr, _)| raddr)
        .unwrap_or_else(|| SocketAddr::new(peer.ip(), udp_port));
    // Share the same UDP socket with the audio thread when relaying so the
    // relay server sees a single (IP, port) endpoint for ROLE_HOST.
    let udp_audio_shared = if relay_udp.is_some() {
        Some(udp.try_clone()?)
    } else {
        None
    };
    let relay_code_num = relay_udp.map(|(_, c)| c);
    let test_pattern = cfg.test_pattern;
    let max_width = cfg.max_width;
    let monitor_index = cfg.monitor_index;
    let all_monitors = cfg.all_monitors;
    let capture_backend = cfg.capture.clone();
    let encoder_pref = cfg.encoder.clone();

    // Parse encoder mode BEFORE spawning the send thread so a bad
    // --encoder value is rejected to the client before Welcome (no thread yet).
    let encoder_mode = match crate::codec::EncoderMode::parse(&encoder_pref) {
        Ok(m) => m,
        Err(e) => {
            stop.store(true, Ordering::SeqCst);
            let _ = write_msg(&mut *writer.lock().unwrap(), &ControlMsg::Reject {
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

    // Mid-session monitor switching: the client sets pending_monitor, the
    // send thread rebuilds its capture source; input_dims tracks the real
    // size of the currently streamed monitor for absolute mouse mapping.
    let pending_monitor: Arc<Mutex<Option<usize>>> = Arc::new(Mutex::new(None));
    let input_dims: Arc<Mutex<(u32, u32)>> = Arc::new(Mutex::new((0, 0)));

    // Send thread: capture -> encode -> fragment -> UDP.
    let send_handle = {
        let stop2 = stop.clone();
        let force2 = force_key.clone();
        let frames2 = frames_sent.clone();
        let bitrate_target2 = target_bitrate.clone();
        let udp_send2 = udp_crypto.clone();
        let fps_target2 = target_fps.clone();
        let bytes2 = bytes_sent.clone();
        let writer2 = writer.clone();
        let pending_s = pending_monitor.clone();
        let input_dims_s = input_dims.clone();
        let bitrate = (cfg.bitrate_mbps * 1_000_000).max(100_000);
        let fps = cfg.fps.max(1);
        std::thread::spawn(move || {
            let (mut source, enc_w, enc_h, _iw, _ih) = match make_source(test_pattern, max_width, &capture_backend, monitor_index, all_monitors) {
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
            let mut current_monitor = monitor_index;
            println!("Encoder: {}", encoder.backend_name());
            let mut last_stats_at = Instant::now();
            if dims_tx.send(Ok((enc_w, enc_h, _iw, _ih))).is_err() {
                return;
            }
            loop {
                if stop2.load(Ordering::SeqCst) {
                    return;
                }
                // Mid-session monitor switch (client SetMonitor): rebuild
                // the capture source; the encoder rebuilds itself on the
                // dimension change (next encode sees new frame size).
                if !test_pattern && !all_monitors {
                    if let Some(idx) = pending_s.lock().unwrap().take() {
                        if current_monitor != Some(idx) {
                            match make_source(false, max_width, &capture_backend, Some(idx), false) {
                                Ok((s, w2, h2, iw2, ih2)) => {
                                    source = s;
                                    current_monitor = Some(idx);
                                    *input_dims_s.lock().unwrap() =
                                        (iw2.max(w2), ih2.max(h2));
                                    eprintln!(
                                        "Host: Monitor gewechselt zu Index {idx} ({iw2}x{ih2})"
                                    );
                                    if let Ok(mut w) = writer2.lock() {
                                        let monitors: Vec<crate::protocol::MonitorSpec> =
                                            crate::capture::list_monitors()
                                                .into_iter()
                                                .map(|m| crate::protocol::MonitorSpec {
                                                    index: m.index as u32,
                                                    name: m.name,
                                                    width: m.width,
                                                    height: m.height,
                                                    primary: m.primary,
                                                })
                                                .collect();
                                        let _ = write_msg(
                                            &mut *w,
                                            &ControlMsg::Monitors {
                                                current: idx as u32,
                                                monitors,
                                            },
                                        );
                                    }
                                }
                                Err(e) => eprintln!(
                                    "Host: Monitorwechsel auf Index {idx} fehlgeschlagen: {e:#}"
                                ),
                            }
                        }
                    }
                }
                // Time-based stats (also on static desktops where the
                // frame-count trigger below may not fire for a long time).
                if last_stats_at.elapsed() >= Duration::from_secs(2) {
                    last_stats_at = Instant::now();
                    let stats = ControlMsg::Stats {
                        fps: encoder.fps() as f32,
                        frames_sent: frames2.load(Ordering::Relaxed),
                        bytes_sent: bytes2.load(Ordering::Relaxed),
                    };
                    if let Ok(mut w) = writer2.lock() {
                        let _ = write_msg(&mut *w, &stats);
                    }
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
                let packets: Vec<Vec<u8>> = if let Some((state, seq_arc, _)) = &udp_send2 {
                    crate::net::protocol::fragment_packets(
                        session_id,
                        frame_id,
                        ts,
                        frame.width,
                        frame.height,
                        is_key,
                        &bytes,
                        crate::net::protocol::V2_PLAIN_CHUNK,
                    )
                    .iter()
                    .filter_map(|p| {
                        let s = seq_arc.fetch_add(1, Ordering::SeqCst);
                        p.encode_v2(s, state)
                    })
                    .collect()
                } else {
                    fragment(session_id, frame_id, ts, frame.width, frame.height, is_key, &bytes)
                };
                let mut failed = false;
                for (i, p) in packets.iter().enumerate() {
                    // Burst pacing: at most 16 packets per millisecond
                    // (64-packet bursts overflowed receiver buffers with
                    // large NVENC frames on loopback).
                    if i > 0 && i % 16 == 0 {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    let wire_out;
                    let pkt_slice: &[u8] = if let Some(code_num) = relay_code_num {
                        wire_out = crate::net::relay::wrap(code_num, crate::net::relay::ROLE_HOST, p);
                        &wire_out
                    } else {
                        p
                    };
                    match udp.send_to(pkt_slice, udp_target) {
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
                if sent % (fps as u64 * 2).max(1) == 0 || last_stats_at.elapsed() >= Duration::from_secs(2) {
                    last_stats_at = Instant::now();
                    let stats = ControlMsg::Stats {
                        fps: encoder.fps() as f32,
                        frames_sent: sent,
                        bytes_sent: bytes2.load(Ordering::Relaxed),
                    };
                    if let Ok(mut w) = writer2.lock() {
                        let _ = write_msg(&mut *w, &stats);
                    }
                }
            }
        })
    };

    // Dims from the send thread -> Welcome -> start signal.
    let (width, height, input_w, input_h) = match dims_rx.recv() {
        Ok(Ok(d)) => d,
        Ok(Err(e)) => {
            let _ = write_msg(&mut *writer.lock().unwrap(), &ControlMsg::Reject {
                message: e.clone(),
            });
            stop.store(true, Ordering::SeqCst);
            anyhow::bail!("{e}");
        }
        Err(_) => anyhow::bail!("Send-Thread beendet vor Sitzungsstart"),
    };
    let negotiated_audio = cfg.audio && client_audio;
    write_msg(&mut *writer.lock().unwrap(), &ControlMsg::Welcome {
        session,
        session_id,
        width,
        height,
        fps: cfg.fps,
        audio: negotiated_audio,
        version: if secure { 2 } else { 1 },
    })?;
    *input_dims.lock().unwrap() = (input_w.max(width), input_h.max(height));
    {
        let monitors: Vec<crate::protocol::MonitorSpec> = crate::capture::list_monitors()
            .into_iter()
            .map(|m| crate::protocol::MonitorSpec {
                index: m.index as u32,
                name: m.name,
                width: m.width,
                height: m.height,
                primary: m.primary,
            })
            .collect();
        let current = cfg.monitor_index.unwrap_or_else(|| {
            monitors
                .iter()
                .find(|m| m.primary)
                .map(|m| m.index as usize)
                .unwrap_or(0)
        });
        if !monitors.is_empty() {
            if let Ok(mut w) = writer.lock() {
                let _ = write_msg(
                    &mut *w,
                    &ControlMsg::Monitors {
                        current: current as u32,
                        monitors,
                    },
                );
            }
        }
    }
    let _ = start_tx.send(());
    println!("Session aktiv mit {peer}: {width}x{height} @ {} fps, Audio: {}", cfg.fps,
        if negotiated_audio { "an (Opus 48kHz)" } else { "aus" });

    // File sending (operator stdin commands): only in --auto-accept mode,
    // where stdin is otherwise unused (the approval prompt reads it).
    // A line "send <path>" (path may be quoted) streams the file to the
    // client as FileBegin/FileChunk(32 KiB raw, base64)/FileEnd.
    if cfg.auto_accept {
        let writer_send = writer.clone();
        let stop_send = stop.clone();
        std::thread::spawn(move || {
            let stdin = std::io::stdin();
            for line in stdin.lock().lines() {
                let line = match line {
                    Ok(l) => l,
                    Err(_) => break,
                };
                let trimmed = line.trim();
                let Some(rest) = trimmed.strip_prefix("send ") else {
                    continue;
                };
                if stop_send.load(Ordering::SeqCst) {
                    break;
                }
                let mut path_str = rest.trim();
                if path_str.len() >= 2
                    && ((path_str.starts_with('"') && path_str.ends_with('"'))
                        || (path_str.starts_with('\'') && path_str.ends_with('\'')))
                {
                    path_str = &path_str[1..path_str.len() - 1];
                }
                let path = std::path::Path::new(path_str.trim());
                let meta = match std::fs::metadata(path) {
                    Ok(m) => m,
                    Err(e) => {
                        eprintln!("Host: Datei-Senden abgebrochen, {} nicht lesbar: {e}", path.display());
                        continue;
                    }
                };
                if !meta.is_file() {
                    eprintln!("Host: Datei-Senden abgebrochen, {} ist keine Datei", path.display());
                    continue;
                }
                let name = match path.file_name() {
                    Some(n) => n.to_string_lossy().into_owned(),
                    None => {
                        eprintln!("Host: Datei-Senden abgebrochen, kein Dateiname in {}", path.display());
                        continue;
                    }
                };
                let size = meta.len();
                let mut file = match std::fs::File::open(path) {
                    Ok(f) => f,
                    Err(e) => {
                        eprintln!("Host: Datei {} nicht oeffenbar: {e}", path.display());
                        continue;
                    }
                };
                let id: String = os_random_bytes::<8>()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                eprintln!("Host: sende Datei {} ({} Bytes, id={id})", path.display(), size);
                let send_msg = |writer: &Arc<Mutex<ControlStream>>, msg: &ControlMsg| -> bool {
                    match writer.lock() {
                        Ok(mut w) => write_msg(&mut *w, msg).is_ok(),
                        Err(_) => false,
                    }
                };
                if !send_msg(
                    &writer_send,
                    &ControlMsg::FileBegin {
                        id: id.clone(),
                        name: name.clone(),
                        size,
                        from_client: false,
                    },
                ) {
                    eprintln!("Host: Datei-Senden fehlgeschlagen (FileBegin, id={id})");
                    continue;
                }
                let mut buf = vec![0u8; 32 * 1024];
                let mut total: u64 = 0;
                let mut ok = true;
                loop {
                    match file.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            total += n as u64;
                            let data_b64 = b64_encode(&buf[..n]);
                            if !send_msg(
                                &writer_send,
                                &ControlMsg::FileChunk {
                                    id: id.clone(),
                                    data_b64,
                                },
                            ) {
                                eprintln!("Host: Datei-Senden fehlgeschlagen (Chunk, id={id})");
                                ok = false;
                                break;
                            }
                        }
                        Err(e) => {
                            eprintln!("Host: Datei-Lesefehler {}: {e}", path.display());
                            ok = false;
                            break;
                        }
                    }
                }
                if ok && send_msg(&writer_send, &ControlMsg::FileEnd { id: id.clone() }) {
                    eprintln!("Host: Datei gesendet {} ({} Bytes, id={id})", name, total);
                } else if ok {
                    eprintln!("Host: Datei-Senden fehlgeschlagen (FileEnd, id={id})");
                }
            }
        });
    }

    // Audio thread: capture source -> Opus -> UDP packets on the same socket
    // address the client already uses for video (demuxed by "PSA1" magic).
    let audio_sent = Arc::new(AtomicU64::new(0));
    let audio_handle = if negotiated_audio {
        let stop_a = stop.clone();
        let sent_a = audio_sent.clone();
        let udp_send_a = udp_crypto.clone();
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
            let udp_a = match udp_audio_shared {
                Some(s) => s,
                None => match bind_udp() {
                    Ok(s) => s,
                    Err(e) => {
                        eprintln!("Audio deaktiviert (UDP): {e:#}");
                        return;
                    }
                },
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
                let wire = if let Some((state, seq_arc, _)) = &udp_send_a {
                    if pkt.payload.len() > crate::net::protocol::V2_PLAIN_CHUNK {
                        continue;
                    }
                    let s = seq_arc.fetch_add(1, Ordering::SeqCst);
                    match pkt.encode_v2(s, state) {
                        Some(w) => w,
                        None => continue,
                    }
                } else {
                    pkt.encode()
                };
                let wire_out;
                let pkt_slice: &[u8] = if let Some(code_num) = relay_code_num {
                    wire_out = crate::net::relay::wrap(code_num, crate::net::relay::ROLE_HOST, &wire);
                    &wire_out
                } else {
                    &wire
                };
                if udp_a.send_to(pkt_slice, udp_target).is_ok() {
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
                            let _ = write_msg(&mut *w, &msg);
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }))
    };
    #[cfg(not(windows))]
    let cursor_handle: Option<std::thread::JoinHandle<()>> = None;

    // Clipboard sync: poll the host clipboard and send changes to the
    // client. `clip_last` is seeded with the current content (no initial
    // send) and updated by the reader when the client sends its text.
    let clip_last: Arc<Mutex<String>> =
        Arc::new(Mutex::new(crate::media::clipboard::get_text().unwrap_or_default()));
    let clip_handle = {
        let stop_cl = stop.clone();
        let writer_cl = writer.clone();
        let last_cl = clip_last.clone();
        std::thread::spawn(move || {
            while !stop_cl.load(Ordering::SeqCst) {
                if let Some(text) = crate::media::clipboard::get_text() {
                    if text.len() <= 262_144 {
                        let changed = {
                            let mut last = last_cl.lock().unwrap();
                            if *last != text {
                                *last = text.clone();
                                true
                            } else {
                                false
                            }
                        };
                        if changed {
                            eprintln!(
                                "Host: Zwischenablage gesendet ({} Zeichen)",
                                text.chars().count()
                            );
                            if let Ok(mut w) = writer_cl.lock() {
                                let _ = write_msg(&mut *w, &ControlMsg::Clipboard { text });
                            }
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(400));
            }
        })
    };

    // Microphone playback (client mic -> host speakers): queue + decoder
    // fed by MicAudio messages in the reader loop below.
    let mic_queue = crate::audio::new_queue();
    let _mic_playback = crate::audio::spawn_playback(mic_queue.clone(), stop.clone());
    let mic_packets = Arc::new(AtomicU64::new(0));
    let mut mic_decoder: Option<crate::audio::OpusAudioDecoder> = None;

    // Input thread (this thread): TCP reader -> enigo.
    let mut host_input = HostInput::new(input_w.max(width), input_h.max(height)).ok();
    if cfg.gamepad {
        if let Some(hi) = host_input.as_mut() {
            match crate::media::gamepad::VigemPadSink::new() {
                Ok(sink) => {
                    eprintln!("Gamepad: ViGEm-Sink aktiv");
                    hi.set_pad_sink(Box::new(sink));
                }
                Err(e) => {
                    eprintln!("Gamepad: kein ViGEm-Treiber ({e:#}) - Mock-Sink (nur Zähler/Log)");
                    hi.set_pad_sink(Box::new(crate::media::gamepad::MockPadSink::default()));
                }
            }
        }
    }
    let initial_bps = (cfg.bitrate_mbps * 1_000_000).max(100_000);
    let mut bitrate_controller = BitrateController::new(initial_bps, initial_bps);
    let mut prev_fb = (0u64, 0u64, 0u64); // completed, dropped, decode_errors
    // Incoming file transfers (client -> host): id -> (file, bytes written).
    let mut incoming_files: HashMap<String, (std::fs::File, u64)> = HashMap::new();
    loop {
        match reader.read_msg_result() {
            Ok(Some(msg)) => match msg {
                ControlMsg::Input { event } => {
                    if let Some(hi) = host_input.as_mut() {
                        let dims = *input_dims.lock().unwrap();
                        if dims != (0, 0) && hi.dims() != dims {
                            hi.set_dims(dims.0, dims.1);
                        }
                        hi.apply(&event);
                    }
                }
                ControlMsg::MicAudio { data_b64 } => {
                    mic_packets.fetch_add(1, Ordering::Relaxed);
                    if data_b64.len() <= 4096 {
                        if let Ok(payload) = crate::protocol::b64_decode(&data_b64) {
                            if mic_decoder.is_none() {
                                mic_decoder = crate::audio::OpusAudioDecoder::new().ok();
                            }
                            if let Some(dec) = mic_decoder.as_mut() {
                                if let Some(samples) = dec.decode(&payload) {
                                    let mut q = mic_queue.lock().unwrap();
                                    q.extend(samples);
                                    let cap = crate::audio::FRAME_F32_LEN * 100;
                                    if q.len() > cap {
                                        let excess = q.len() - cap;
                                        q.drain(..excess);
                                    }
                                }
                            }
                        }
                    }
                }
                ControlMsg::Clipboard { text } => {
                    if text.len() <= 262_144 {
                        *clip_last.lock().unwrap() = text.clone();
                        if crate::media::clipboard::set_text(&text) {
                            eprintln!(
                                "Host: Zwischenablage vom Client uebernommen ({} Zeichen)",
                                text.chars().count()
                            );
                        }
                    }
                }
                ControlMsg::FileBegin { id, name, size, from_client: _ } => {
                    match sanitize_received_file_name(&name) {
                        Some(file_name) => {
                            let dir = received_files_dir();
                            if let Err(e) = std::fs::create_dir_all(&dir) {
                                eprintln!("Host: Datei-Empfang abgelehnt id={id} Ordner {} nicht anlegbar: {e}", dir.display());
                            } else {
                                let path = dir.join(&file_name);
                                match std::fs::File::create(&path) {
                                    Ok(file) => {
                                        incoming_files.insert(id.clone(), (file, 0));
                                        eprintln!("Host: Datei-Empfang gestartet id={id} name={} size={size} path={}", file_name.to_string_lossy(), path.display());
                                    }
                                    Err(e) => {
                                        eprintln!("Host: Datei-Empfang abgelehnt id={id} {} nicht anlegbar: {e}", path.display());
                                    }
                                }
                            }
                        }
                        None => {
                            eprintln!("Host: Datei-Empfang abgelehnt id={id} ungueltiger Dateiname {name:?}");
                        }
                    }
                }
                ControlMsg::FileChunk { id, data_b64 } => {
                    match incoming_files.get_mut(&id) {
                        Some((file, count)) => match b64_decode(&data_b64) {
                            Ok(bytes) if bytes.len() <= 64 * 1024 => {
                                match file.write_all(&bytes) {
                                    Ok(()) => *count += bytes.len() as u64,
                                    Err(e) => eprintln!("Host: Datei-Schreiben fehlgeschlagen id={id}: {e}"),
                                }
                            }
                            Ok(bytes) => {
                                eprintln!("Host: Datei-Chunk zu gross id={id} bytes={} uebersprungen", bytes.len());
                            }
                            Err(e) => {
                                eprintln!("Host: Datei-Chunk ungueltig id={id} fehler={e}");
                            }
                        },
                        None => {
                            eprintln!("Host: Datei-Chunk ohne Begin id={id} verworfen");
                        }
                    }
                }
                ControlMsg::FileEnd { id } => {
                    match incoming_files.remove(&id) {
                        Some((mut file, count)) => {
                            let _ = file.flush();
                            eprintln!("Host: Datei empfangen id={id} bytes={count}");
                        }
                        None => {
                            eprintln!("Host: Datei-Ende ohne Begin id={id} verworfen");
                        }
                    }
                }
                ControlMsg::SetMonitor { index } => {
                    *pending_monitor.lock().unwrap() = Some(index as usize);
                    eprintln!("Host: Monitorwechsel angefordert: Index {index}");
                }
                ControlMsg::RequestKeyframe => force_key.store(true, Ordering::SeqCst),
                ControlMsg::Reject { .. }
                | ControlMsg::Welcome { .. }
                | ControlMsg::Hello { .. }
                | ControlMsg::Monitors { .. }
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
    let _ = clip_handle.join();
    println!("Session mit {peer} beendet ({} Frames gesendet, {} Audio-Pakete, {} Gamepad-Updates, {} Mikrofon-Pakete).",
        frames_sent.load(Ordering::Relaxed), audio_sent.load(Ordering::Relaxed),
        host_input.as_ref().map(|hi| hi.pad_updates()).unwrap_or(0),
        mic_packets.load(Ordering::Relaxed));

    // One-time PIN: rotate after every successful session (unless disabled).
    if !pin_state.lock().unwrap().disabled {
        let new_pin = generate_pin(pin_state);
        println!("Neue PIN fuer die naechste Verbindung: {new_pin}");
        println!("  Client  : parsrust client --host {ip}:{port} --pin {new_pin}", ip = local_ip(), port = cfg.listen.rsplit(':').next().unwrap_or("47990"));
    }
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
            disabled: false,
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
            disabled: false,
        };
        for _ in 0..5 {
            assert!(matches!(s.check("000000", t0, D::from_secs(0), "127.0.0.1:1"), PinGate::Wrong));
        }
        assert!(s.locked_until.is_none());
        assert_ne!(s.pin, "123456");
    }
}
