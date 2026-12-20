//! ParsRust client: TCP handshake (PIN) + UDP video receive/decode thread
//! + winit window (or headless mode for tests).

use crate::codec::VideoDecoder;
use crate::display::{self, ClientStats, UserEvent};
use crate::host::bind_udp;
use crate::protocol::{
    write_msg, ControlMsg, MsgReader, VideoPacket, DEFAULT_PORT,
};
use crate::protocol::Reassembler;
use anyhow::{bail, Context, Result};
use std::io::{BufRead, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub host: String,
    pub pin: String,
    pub fps: u32,
    pub bitrate_mbps: u32,
    pub headless: bool,
    pub save_frame: Option<PathBuf>,
    pub seconds: u64,
    pub todo_file: Option<String>,
}

fn resolve_host(host: &str) -> Result<SocketAddr> {
    let with_port = if host.contains(':') {
        host.to_string()
    } else {
        format!("{host}:{DEFAULT_PORT}")
    };
    with_port
        .to_socket_addrs()
        .context("host address")?
        .next()
        .context("host address resolved to nothing")
}

fn prompt_pin() -> String {
    print!("PIN eingeben: ");
    std::io::stdout().flush().ok();
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
    line.trim().to_string()
}

pub fn run_client(cfg: ClientConfig) -> Result<()> {
    let pin = if cfg.pin.trim().is_empty() { prompt_pin() } else { cfg.pin.clone() };
    let addr = resolve_host(&cfg.host)?;

    // Create the event loop (windowed mode) BEFORE spawning threads so the
    // decode thread can wake the UI via EventLoopProxy.
    let (event_loop, proxy) = if cfg.headless {
        (None, None)
    } else {
        let el = winit::event_loop::EventLoop::<UserEvent>::with_user_event().build()?;
        let proxy = el.create_proxy();
        (Some(el), Some(proxy))
    };

    let udp = bind_udp()?;
    let udp_port = udp.local_addr()?.port();
    udp.set_read_timeout(Some(Duration::from_millis(200))).ok();

    let tcp = TcpStream::connect(addr)
        .with_context(|| format!("connect to {addr}"))?;
    tcp.set_nodelay(true).ok();
    tcp.set_read_timeout(Some(Duration::from_secs(40))).ok();

    let writer = Arc::new(Mutex::new(tcp.try_clone()?));
    // ONE MsgReader for welcome + the reader thread: a second BufReader could
    // silently swallow bytes the first one buffered.
    let mut reader = MsgReader::new(tcp.try_clone()?);

    write_msg(&mut writer.lock().unwrap(), &ControlMsg::Hello {
        pin,
        udp_port,
        fps: cfg.fps,
        bitrate_mbps: cfg.bitrate_mbps,
    })?;

    let (session_id, remote_w, remote_h) = match reader.read_msg() {
        Some(ControlMsg::Welcome { session_id, width, height, .. }) => (session_id, width, height),
        Some(ControlMsg::Reject { message }) => bail!("Host lehnt ab: {message}"),
        Some(_) => bail!("Unerwartete Antwort vom Host"),
        None => bail!("Keine Antwort vom Host (Timeout oder Verbindung getrennt)"),
    };
    tcp.set_read_timeout(None).ok();
    println!("Verbunden: {remote_w}x{remote_h} (session 0x{session_id:08x})");

    let stats = Arc::new(ClientStats::default());
    let latest: Arc<Mutex<Option<crate::capture::RawFrame>>> = Arc::new(Mutex::new(None));
    let stop = Arc::new(AtomicBool::new(false));

    // TCP reader thread: host stats + disconnect detection.
    {
        let stats2 = stats.clone();
        let stop2 = stop.clone();
        let proxy2 = proxy.clone();
        std::thread::spawn(move || {
            loop {
                match reader.read_msg_result() {
                    Ok(Some(ControlMsg::Stats { fps, frames_sent, .. })) => {
                        stats2.host_fps.store(fps.to_bits() as u64, Ordering::Relaxed);
                        stats2.host_frames_sent.store(frames_sent, Ordering::Relaxed);
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => break, // clean EOF
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                    {
                        // A timeout is not a disconnect (and never busy-spin).
                        std::thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    Err(e) => {
                        eprintln!("Client: TCP-Lesefehler {e} (kind={:?})", e.kind());
                        break;
                    }
                }
            }
            let was_stopped = stop2.swap(true, Ordering::SeqCst);
            if !was_stopped {
                eprintln!("Verbindung zum Host getrennt.");
                if let Some(p) = proxy2 {
                    let _ = p.send_event(UserEvent::Disconnected);
                }
            }
        });
    }

    // UDP video thread: receive -> reassemble -> decode -> latest slot (+ UI wakeup).
    {
        let stats2 = stats.clone();
        let latest2 = latest.clone();
        let stop2 = stop.clone();
        let writer2 = writer.clone();
        let proxy2 = proxy.clone();
        std::thread::spawn(move || {
            let mut reassembler = Reassembler::with_session(session_id);
            let mut decoder = match VideoDecoder::new() {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("Decoder-Init fehlgeschlagen: {e:#}");
                    stop2.store(true, Ordering::SeqCst);
                    return;
                }
            };
            let mut buf = vec![0u8; 2048];
            let mut last_frame_at = Instant::now();
            let mut last_kf_at = Instant::now() - Duration::from_secs(1);
            loop {
                if stop2.load(Ordering::SeqCst) {
                    break;
                }
                match udp.recv_from(&mut buf) {
                    Ok((n, _peer)) => {
                        let Some(pkt) = VideoPacket::decode(&buf[..n]) else { continue };
                        if let Some(done) = reassembler.push(pkt) {
                            stats2.dropped.store(reassembler.dropped_frames, Ordering::Relaxed);
                            if let Some(frame) = decoder.decode(&done.data) {
                                *latest2.lock().unwrap() = Some(frame);
                                stats2.frames_decoded.fetch_add(1, Ordering::Relaxed);
                                last_frame_at = Instant::now();
                                if let Some(p) = &proxy2 {
                                    let _ = p.send_event(UserEvent::FrameReady);
                                }
                            }
                            // decode() == None on a complete frame: damaged chain,
                            // the keyframe throttle below recovers it.
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => {
                        // fallthrough to keyframe check
                    }
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                // Recovery: no completed frame for >1s -> request IDR (max 1 per 500ms).
                let now = Instant::now();
                if now.duration_since(last_frame_at) > Duration::from_secs(1)
                    && now.duration_since(last_kf_at) >= Duration::from_millis(500)
                {
                    last_kf_at = now;
                    stats2.keyframe_requests.fetch_add(1, Ordering::Relaxed);
                    if let Ok(mut w) = writer2.lock() {
                        let _ = write_msg(&mut w, &ControlMsg::RequestKeyframe);
                    }
                }
            }
        });
    }

    if cfg.headless {
        let deadline = if cfg.seconds > 0 {
            Some(Instant::now() + Duration::from_secs(cfg.seconds))
        } else {
            None
        };
        let mut saved = false;
        loop {
            if let Some(d) = deadline {
                if Instant::now() >= d {
                    break;
                }
            }
            if stop.load(Ordering::SeqCst) && stats.frames_decoded.load(Ordering::Relaxed) > 0 {
                // Host went away after delivering frames: clean test exit.
                // (If stop was set by the reader thread EOF after --seconds host exit.)
                if deadline.is_some() {
                    break;
                }
            }
            if !saved {
                if let Some(path) = &cfg.save_frame {
                    let frame = latest.lock().unwrap().clone();
                    if let Some(f) = frame {
                        let img = image::RgbaImage::from_raw(f.width, f.height, f.rgba)
                            .context("frame buffer")?;
                        img.save_with_format(path, image::ImageFormat::Png)
                            .with_context(|| format!("save frame to {}", path.display()))?;
                        println!("Frame gespeichert: {} ({}x{})", path.display(), f.width, f.height);
                        saved = true;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        stop.store(true, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(250)); // let threads see stop
        // Final save attempt (the loop may have broken via disconnect before polling).
        if !saved {
            if let Some(path) = &cfg.save_frame {
                if let Some(f) = latest.lock().unwrap().clone() {
                    let img = image::RgbaImage::from_raw(f.width, f.height, f.rgba)
                        .context("frame buffer")?;
                    img.save_with_format(path, image::ImageFormat::Png)
                        .with_context(|| format!("save frame to {}", path.display()))?;
                    println!("Frame gespeichert: {} ({}x{})", path.display(), f.width, f.height);
                    saved = true;
                }
            }
        }
        let frames = stats.frames_decoded.load(Ordering::Relaxed);
        println!("CLIENT_OK frames={frames} dropped={} keyframe_requests={}",
            stats.dropped.load(Ordering::Relaxed),
            stats.keyframe_requests.load(Ordering::Relaxed));
        if frames == 0 {
            bail!("keine Frames decodiert (Host erreicht? PIN korrekt? UDP offen?)");
        }
        if let Some(path) = &cfg.save_frame {
            if !saved {
                bail!("kein Frame zum Speichern erhalten: {}", path.display());
            }
        }
        return Ok(());
    }

    // Windowed: winit owns the main thread from here.
    let event_loop = event_loop.expect("windowed mode has an event loop");
    display::run(
        event_loop,
        latest,
        writer,
        stop,
        stats,
        remote_w,
        remote_h,
        cfg.todo_file.as_deref(),
    )
}
