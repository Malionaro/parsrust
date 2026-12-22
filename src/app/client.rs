//! ParsRust client: TCP handshake (PIN) + UDP video receive/decode thread
//! + winit window (or headless mode for tests).

use crate::codec::VideoDecoder;
use crate::display::{self, ClientStats, UserEvent};
use crate::host::bind_udp;
use crate::protocol::{
    b64_decode, received_files_dir, sanitize_received_file_name, write_msg, AudioPacket,
    ControlMsg, MsgReader, VideoPacket, AUDIO_MAGIC, DEFAULT_PORT,
};
use crate::protocol::Reassembler;
use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::io::{BufRead, IsTerminal, Write};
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
    /// Receive (and in GUI mode play) audio when the host offers it.
    pub audio: bool,
    /// Dev/test: drop this % of incoming video packets (deterministic LCG).
    pub simulate_loss_percent: u32,
    /// Discover the host via mDNS (_parsrust._tcp) instead of --host.
    pub discover: bool,
    /// Native Win32 sidebar (checkboxes/labels) instead of the mini-font sidebar.
    pub native_sidebar: bool,
    /// Protocol v2: Noise-IK encrypted TCP control (Phase 1: UDP still v1).
    pub proto_v2: bool,
    /// Explicit host public key (hex, 64 chars) — pins the host, skips TOFU.
    pub host_key: Option<String>,
    /// Expected host fingerprint ("SHA256:AB:..." or bare hex) for TOFU probe.
    pub expect_fingerprint: Option<String>,
    /// Accept an unknown host key without prompting (tests only).
    pub accept_host_key: bool,
    /// Poll a physical gamepad (gilrs/XInput) and forward states to the host.
    pub gamepad: bool,
    /// Force the Parsec-like launcher (start screen) before connecting.
    pub launcher: bool,
    /// Never show the launcher — connect directly (scripts/demos/reconnect).
    pub no_launcher: bool,
    /// Write decoded frames to a named pipe for an external UI (C# front-end).
    /// Implies headless transport (no winit window owned by this process).
    pub frame_pipe: Option<String>,
    /// Read input events as JSON lines (wire `InputEvent` format) from stdin.
    pub input_stdin: bool,
    /// Capture the local microphone and forward it to the host (--mic).
    pub mic: bool,
    /// Optional relay server address (e.g. "relay.example.com:47998").
    pub relay: Option<String>,
    /// Numeric relay pairing code (e.g. "424242") used together with `relay`.
    pub relay_code: Option<String>,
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

/// Resolve the host's Noise public key for a v2 connection:
/// explicit --host-key > known_hosts[label] > TOFU probe (prompt/expect/accept).
fn resolve_host_key(
    label: &str,
    addr: SocketAddr,
    relay: Option<(&str, &str)>,
    cfg: &ClientConfig,
) -> Result<Vec<u8>> {
    use crate::net::crypto as crypto;
    if let Some(hex) = &cfg.host_key {
        let key = crypto::hex_decode(hex.trim())
            .context("--host-key ist kein gültiges Hex")?;
        if key.len() != 32 {
            bail!("--host-key muss 32 Byte (64 Hex-Zeichen) sein, waren {} Byte", key.len());
        }
        return Ok(key);
    }
    if let Some(key) = crypto::lookup_host_key(label) {
        return Ok(key);
    }
    // TOFU probe (XX handshake against a throwaway connection).
    let probed = if let Some((r_addr, r_code)) = relay {
        let stream = crate::net::relay::relay_join(r_addr, r_code, Duration::from_secs(10))?;
        crypto::probe_host_pubkey_stream(stream, Duration::from_secs(10))?
    } else {
        crypto::probe_host_pubkey(addr, Duration::from_secs(5))?
    };
    let fp = crypto::fingerprint_sha256(&probed);
    println!("Host-Key (TOFU): {fp}");
    println!("  Host-Key Hex: {}", crypto::hex_encode(&probed));
    if let Some(expected) = &cfg.expect_fingerprint {
        let norm = |s: &str| {
            s.trim()
                .trim_start_matches("SHA256:")
                .replace(':', "")
                .to_ascii_uppercase()
        };
        if norm(expected) != norm(&fp) {
            bail!("Fingerprint-Mismatch: erwartet {expected}, Host liefert {fp}");
        }
    } else if cfg.accept_host_key {
        eprintln!("WARNUNG: Host-Key wird ohne Prüfung akzeptiert (--accept-host-key)");
    } else if std::io::stdin().is_terminal() {
        print!("Host-Key {fp} akzeptieren? [y/N] ");
        std::io::stdout().flush().ok();
        let mut line = String::new();
        let _ = std::io::stdin().lock().read_line(&mut line);
        let a = line.trim().to_ascii_lowercase();
        if !(a == "y" || a == "yes" || a == "j" || a == "ja") {
            bail!("Host-Key abgelehnt");
        }
    } else {
        bail!(
            "Host-Key unbekannt. Fingerprint: {fp} — erneut mit --accept-host-key oder --expect-fingerprint {fp} starten"
        );
    }
    crypto::store_host_key(label, &probed)?;
    Ok(probed)
}

fn prompt_pin() -> String {
    print!("PIN eingeben: ");
    std::io::stdout().flush().ok();
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
    line.trim().to_string()
}

pub fn run_client(mut cfg: ClientConfig) -> Result<()> {
    // External-UI mode (C# front-end): frames go to a named pipe and input
    // arrives on stdin, so this process must not open its own window.
    if cfg.frame_pipe.is_some() {
        cfg.headless = true;
    }
    // Parsec-like start screen: in GUI mode without an explicit host (or when
    // --launcher is given) show the launcher first; the video window only
    // appears after the user picks a computer and clicks "Verbinden".
    let relay_cfg: Option<(String, String, u32)> = match (cfg.relay.as_deref(), cfg.relay_code.as_deref()) {
        (Some(r), Some(c)) if !r.trim().is_empty() && !c.trim().is_empty() => {
            let code_num = crate::net::relay::parse_relay_code(c)?;
            Some((r.trim().to_string(), c.trim().to_string(), code_num))
        }
        (Some(_), None) | (None, Some(_)) => {
            bail!("--relay und --relay-code muessen zusammen angegeben werden");
        }
        _ => None,
    };
    #[cfg(windows)]
    let want_launcher = !cfg.headless
        && !cfg.no_launcher
        && relay_cfg.is_none()
        && (cfg.launcher || (cfg.host.trim().is_empty() && !cfg.discover));
    #[cfg(not(windows))]
    let want_launcher = false;
    if want_launcher {
        let params = crate::launcher::LaunchParams {
            host: cfg.host.clone(),
            pin: cfg.pin.clone(),
            fps: cfg.fps,
            bitrate_mbps: cfg.bitrate_mbps,
            audio: cfg.audio,
            native_sidebar: cfg.native_sidebar,
            proto_v2: cfg.proto_v2,
        };
        match crate::launcher::run_launcher(params)? {
            Some(choice) => {
                cfg.host = choice.host;
                cfg.pin = choice.pin;
                cfg.fps = choice.fps;
                cfg.bitrate_mbps = choice.bitrate_mbps;
                cfg.audio = choice.audio;
                cfg.native_sidebar = choice.native_sidebar;
                cfg.proto_v2 = choice.proto_v2;
                cfg.discover = false;
                // The user explicitly picked this host in the GUI and pressed
                // Connect: TOFU like Parsec's first-connect pairing (the key
                // is still stored in known_hosts and pinned from then on).
                cfg.accept_host_key = true;
            }
            None => {
                println!("Launcher geschlossen – keine Verbindung aufgebaut.");
                return Ok(());
            }
        }
    }
    // External UIs (WinUI) own stdin for input events — never block on a
    // console PIN prompt there (empty PIN is valid with --no-pin hosts).
    let pin = if cfg.pin.trim().is_empty() && !cfg.input_stdin {
        prompt_pin()
    } else {
        cfg.pin.clone()
    };
    let pin_for_launch = pin.clone(); // Hello below moves `pin`
    let host_target: String = if let Some((r, c, _)) = &relay_cfg {
        println!("Relay: verbinde ueber {r} (Code {c})");
        r.clone()
    } else if cfg.discover {
        let found = crate::discovery::discover(Duration::from_secs(5))?;
        if found.is_empty() {
            bail!("keine ParsRust-Hosts gefunden (mDNS-Discovery, 5s Timeout)");
        }
        println!("Discovery: {} ParsRust-Host(s) gefunden:", found.len());
        for (i, h) in found.iter().enumerate() {
            println!("  {}. {} -> {}", i + 1, h.instance, h.addr);
        }
        let chosen = if found.len() == 1 || !std::io::stdin().is_terminal() {
            found.into_iter().next().unwrap()
        } else {
            print!("Nummer wählen [1]: ");
            std::io::stdout().flush().ok();
            let mut line = String::new();
            let _ = std::io::stdin().lock().read_line(&mut line);
            let idx = line
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|n| *n >= 1 && *n <= found.len())
                .unwrap_or(1)
                - 1;
            found.into_iter().nth(idx).unwrap()
        };
        println!("Discovery: verbinde mit {} -> {}", chosen.instance, chosen.addr);
        chosen.addr.to_string()
    } else if cfg.host.trim().is_empty() {
        bail!("--host fehlt (oder --discover verwenden)");
    } else {
        cfg.host.clone()
    };
    let addr = resolve_host(&host_target)?;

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

    // Transport: cleartext (v1) or Noise-IK encrypted (v2: TCP + UDP).
    // WICHTIG: TOFU-Probe VOR dem Haupt-Connect — sonst blockiert der Host
    // im Accept-Peek auf der Hauptverbindung, während die Probe wartet
    // (beobachtet: 5s-Timeout). ONE MsgReader for welcome + reader thread.
    let label = if let Some((r, c, _)) = &relay_cfg {
        format!("relay:{r}:{c}")
    } else {
        host_target.clone()
    };
    let connect_tcp = || -> Result<TcpStream> {
        let tcp = if let Some((r, c, _)) = &relay_cfg {
            let s = crate::net::relay::relay_join(r, c, Duration::from_secs(15))?;
            s.set_read_timeout(Some(Duration::from_secs(40))).ok();
            s
        } else {
            let s = TcpStream::connect(addr).with_context(|| format!("connect to {addr}"))?;
            s.set_nodelay(true).ok();
            s.set_read_timeout(Some(Duration::from_secs(40))).ok();
            s
        };
        Ok(tcp)
    };
    let (writer, mut reader, udp_recv) = if cfg.proto_v2 {
        let relay_pair = relay_cfg.as_ref().map(|(r, c, _)| (r.as_str(), c.as_str()));
        let host_key = resolve_host_key(&label, addr, relay_pair, &cfg)?;
        let tcp = connect_tcp()?;
        let (w_stream, r_stream) =
            crate::net::crypto::establish_client(tcp, &host_key)?;
        // UDP phase 2 shares the transport state + replay window (seq space
        // is shared with TCP frames — see crypto::ReplayWindow).
        let udp_recv = w_stream.transport_arcs().map(|(st, _seq, win)| (st, win));
        (
            Arc::new(Mutex::new(w_stream)),
            MsgReader::new(r_stream),
            udp_recv,
        )
    } else {
        let tcp = connect_tcp()?;
        let w = Arc::new(Mutex::new(crate::net::crypto::ControlStream::plain(
            tcp.try_clone()?,
        )));
        let r = MsgReader::new(crate::net::crypto::ControlStream::plain(
            tcp.try_clone()?,
        ));
        (w, r, None)
    };

    {
        let mut g = writer.lock().unwrap();
        write_msg(
            &mut *g,
            &ControlMsg::Hello {
                pin,
                udp_port,
                fps: cfg.fps,
                bitrate_mbps: cfg.bitrate_mbps,
                audio: cfg.audio,
                version: if cfg.proto_v2 { 2 } else { 1 },
            },
        )?;
    }

    let (session_id, remote_w, remote_h, host_audio) = match reader.read_msg() {
        Some(ControlMsg::Welcome { session_id, width, height, audio, .. }) => (session_id, width, height, audio),
        Some(ControlMsg::Reject { message }) => bail!("Host lehnt ab: {message}"),
        Some(_) => bail!("Unerwartete Antwort vom Host"),
        None => bail!("Keine Antwort vom Host (Timeout oder Verbindung getrennt)"),
    };
    {
        let g = writer.lock().unwrap();
        g.set_read_timeout(None).ok();
    }
    println!("Verbunden: {remote_w}x{remote_h} (session 0x{session_id:08x})");

    // Direct-mode UDP hole punch: one outbound datagram from our session
    // UDP socket to the host's listen endpoint creates the NAT mapping
    // (endpoint-dependent filtering) that the host's video stream needs
    // to reach us behind NAT/VPN. The host session socket binds that
    // same port, so its source endpoint matches the punched destination.
    // Relay mode already punches in the receive thread.
    if relay_cfg.is_none() {
        let punch_dest = SocketAddr::new(addr.ip(), addr.port());
        let _ = udp.send_to(b"PARSRUST_PUNCH", punch_dest);
    }

    let stats = Arc::new(ClientStats::default());
    let latest: Arc<Mutex<Option<crate::capture::RawFrame>>> = Arc::new(Mutex::new(None));
    let frame_seq = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));

    // External UI (C#): pump decoded frames to a named pipe, and accept
    // input events as JSON lines on stdin (same format as the wire).
    if let Some(pipe_name) = &cfg.frame_pipe {
        let latest_p = latest.clone();
        let seq_p = frame_seq.clone();
        let stop_p = stop.clone();
        let name_p = pipe_name.clone();
        std::thread::spawn(move || crate::framepipe::serve_frames(&name_p, latest_p, seq_p, stop_p));
    }
    if cfg.input_stdin {
        let writer_in = writer.clone();
        let stop_in = stop.clone();
        std::thread::spawn(move || {
            use std::io::BufRead as _;
            let stdin = std::io::stdin();
            for line in stdin.lock().lines() {
                let line = match line {
                    Ok(l) => l,
                    Err(_) => break,
                };
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
                    if v.get("kind").and_then(|k| k.as_str()) == Some("set_monitor") {
                        if let Some(idx) = v.get("index").and_then(|i| i.as_u64()) {
                            if let Ok(mut w) = writer_in.lock() {
                                let _ = write_msg(
                                    &mut *w,
                                    &ControlMsg::SetMonitor { index: idx as u32 },
                                );
                            }
                        }
                        continue;
                    } else if v.get("kind").and_then(|k| k.as_str()) == Some("clipboard") {
                        if let Some(t) = v.get("text").and_then(|x| x.as_str()) {
                            if t.len() <= 262_144 {
                                if let Ok(mut w) = writer_in.lock() {
                                    let _ = write_msg(
                                        &mut *w,
                                        &ControlMsg::Clipboard {
                                            text: t.to_string(),
                                        },
                                    );
                                }
                            }
                        }
                        continue;
                    } else if v.get("kind").and_then(|k| k.as_str()) == Some("set_fps") {
                        if let Some(fps) = v.get("fps").and_then(|x| x.as_u64()) {
                            if let Ok(mut w) = writer_in.lock() {
                                let _ = write_msg(
                                    &mut *w,
                                    &ControlMsg::SetFps {
                                        fps: fps.clamp(5, 240) as u32,
                                    },
                                );
                            }
                        }
                        continue;
                    } else if v.get("kind").and_then(|k| k.as_str()) == Some("set_bitrate") {
                        if let Some(br) = v.get("bitrate_mbps").and_then(|x| x.as_u64()) {
                            if let Ok(mut w) = writer_in.lock() {
                                let _ = write_msg(
                                    &mut *w,
                                    &ControlMsg::SetBitrate {
                                        bitrate_mbps: (br.clamp(1, 50)) as u32,
                                    },
                                );
                            }
                        }
                        continue;
                    } else if v.get("kind").and_then(|k| k.as_str()) == Some("file_begin") {
                        let id = v.get("id").and_then(|x| x.as_str());
                        let name = v.get("name").and_then(|x| x.as_str());
                        let size = v.get("size").and_then(|x| x.as_u64());
                        if let (Some(id), Some(name), Some(size)) = (id, name, size) {
                            if let Ok(mut w) = writer_in.lock() {
                                let _ = write_msg(
                                    &mut *w,
                                    &ControlMsg::FileBegin {
                                        id: id.to_string(),
                                        name: name.to_string(),
                                        size,
                                        from_client: true,
                                    },
                                );
                            }
                        }
                        continue;
                    } else if v.get("kind").and_then(|k| k.as_str()) == Some("file_chunk") {
                        let id = v.get("id").and_then(|x| x.as_str());
                        let data_b64 = v.get("data_b64").and_then(|x| x.as_str());
                        if let (Some(id), Some(data_b64)) = (id, data_b64) {
                            // A JSON line over ~64 KiB would be rejected by the
                            // peer's MsgReader and kill the control channel —
                            // senders must chunk (32 KiB raw is the norm).
                            if data_b64.len() > 60_000 {
                                eprintln!("Client: Datei-Chunk zu gross id={id} b64-Laenge {} uebersprungen", data_b64.len());
                            } else if let Ok(mut w) = writer_in.lock() {
                                let _ = write_msg(
                                    &mut *w,
                                    &ControlMsg::FileChunk {
                                        id: id.to_string(),
                                        data_b64: data_b64.to_string(),
                                    },
                                );
                            }
                        }
                        continue;
                    } else if v.get("kind").and_then(|k| k.as_str()) == Some("file_end") {
                        if let Some(id) = v.get("id").and_then(|x| x.as_str()) {
                            if let Ok(mut w) = writer_in.lock() {
                                let _ = write_msg(
                                    &mut *w,
                                    &ControlMsg::FileEnd {
                                        id: id.to_string(),
                                    },
                                );
                            }
                        }
                        continue;
                    }
                }
                if let Ok(event) = serde_json::from_str::<crate::protocol::InputEvent>(trimmed) {
                    if let Ok(mut w) = writer_in.lock() {
                        let _ = write_msg(&mut *w, &ControlMsg::Input { event });
                    }
                }
            }
            // UI stdin closed = UI gone: end the session cleanly.
            stop_in.store(true, Ordering::SeqCst);
        });
    }

    // TCP reader thread: host stats + disconnect detection.
    {
        let stats2 = stats.clone();
        let stop2 = stop.clone();
        let proxy2 = proxy.clone();
        let external_ui = cfg.frame_pipe.is_some();
        std::thread::spawn(move || {
            // GUI-mode incoming files (host -> client): id -> (file, bytes written).
            // In external-UI mode nothing is saved here; PARSRUST_FILE stdout
            // lines hand the stream to the front-end instead.
            let mut incoming_files: HashMap<String, (std::fs::File, u64)> = HashMap::new();
            loop {
                match reader.read_msg_result() {
                    Ok(Some(ControlMsg::Stats {
                        fps,
                        frames_sent,
                        bytes_sent,
                    })) => {
                        stats2.host_fps.store(fps.to_bits() as u64, Ordering::Relaxed);
                        stats2.host_frames_sent.store(frames_sent, Ordering::Relaxed);
                        if external_ui {
                            if let Ok(json) = serde_json::to_string(&serde_json::json!({
                                "fps": fps,
                                "frames_sent": frames_sent,
                                "bytes_sent": bytes_sent,
                            })) {
                                let mut out = std::io::stdout().lock();
                                let _ = writeln!(out, "PARSRUST_STATS:{json}");
                                let _ = out.flush();
                            }
                        }
                    }
                    Ok(Some(ControlMsg::Cursor { visible, shape })) => {
                        if external_ui {
                            if let Ok(json) = serde_json::to_string(&serde_json::json!({
                                "visible": visible,
                                "shape": shape,
                            })) {
                                let mut out = std::io::stdout().lock();
                                let _ = writeln!(out, "PARSRUST_CURSOR:{json}");
                                let _ = out.flush();
                            }
                        } else if let Some(p) = &proxy2 {
                            let _ = p.send_event(UserEvent::Cursor { visible, shape });
                        }
                    }
                    Ok(Some(ControlMsg::Monitors { current, monitors })) => {
                        if external_ui {
                            if let Ok(json) = serde_json::to_string(
                                &serde_json::json!({"current": current, "monitors": monitors}),
                            ) {
                                let mut out = std::io::stdout().lock();
                                let _ = writeln!(out, "PARSRUST_MONITORS:{json}");
                                let _ = out.flush();
                            }
                        }
                    }
                    Ok(Some(ControlMsg::Clipboard { text })) => {
                        if external_ui {
                            if let Ok(json) =
                                serde_json::to_string(&serde_json::json!({"text": text}))
                            {
                                let mut out = std::io::stdout().lock();
                                let _ = writeln!(out, "PARSRUST_CLIPBOARD:{json}");
                                let _ = out.flush();
                            }
                        } else {
                            crate::media::clipboard::set_text(&text);
                        }
                    }
                    Ok(Some(ControlMsg::FileBegin { id, name, size, from_client: _ })) => {
                        if external_ui {
                            if let Ok(json) = serde_json::to_string(&serde_json::json!({
                                "kind": "begin", "id": id, "name": name, "size": size,
                            })) {
                                let mut out = std::io::stdout().lock();
                                let _ = writeln!(out, "PARSRUST_FILE:{json}");
                                let _ = out.flush();
                            }
                        } else {
                            match sanitize_received_file_name(&name) {
                                Some(file_name) => {
                                    let dir = received_files_dir();
                                    if let Err(e) = std::fs::create_dir_all(&dir) {
                                        eprintln!("Client: Datei-Empfang abgelehnt id={id} Ordner {} nicht anlegbar: {e}", dir.display());
                                    } else {
                                        let path = dir.join(&file_name);
                                        match std::fs::File::create(&path) {
                                            Ok(file) => {
                                                incoming_files.insert(id.clone(), (file, 0));
                                                eprintln!("Client: Datei-Empfang gestartet id={id} name={} size={size} path={}", file_name.to_string_lossy(), path.display());
                                            }
                                            Err(e) => {
                                                eprintln!("Client: Datei-Empfang abgelehnt id={id} {} nicht anlegbar: {e}", path.display());
                                            }
                                        }
                                    }
                                }
                                None => {
                                    eprintln!("Client: Datei-Empfang abgelehnt id={id} ungueltiger Dateiname {name:?}");
                                }
                            }
                        }
                    }
                    Ok(Some(ControlMsg::FileChunk { id, data_b64 })) => {
                        if external_ui {
                            if let Ok(json) = serde_json::to_string(&serde_json::json!({
                                "kind": "chunk", "id": id, "data_b64": data_b64,
                            })) {
                                let mut out = std::io::stdout().lock();
                                let _ = writeln!(out, "PARSRUST_FILE:{json}");
                                let _ = out.flush();
                            }
                        } else {
                            match incoming_files.get_mut(&id) {
                                Some((file, count)) => match b64_decode(&data_b64) {
                                    Ok(bytes) if bytes.len() <= 64 * 1024 => {
                                        match file.write_all(&bytes) {
                                            Ok(()) => *count += bytes.len() as u64,
                                            Err(e) => eprintln!("Client: Datei-Schreiben fehlgeschlagen id={id}: {e}"),
                                        }
                                    }
                                    Ok(bytes) => {
                                        eprintln!("Client: Datei-Chunk zu gross id={id} bytes={} uebersprungen", bytes.len());
                                    }
                                    Err(e) => {
                                        eprintln!("Client: Datei-Chunk ungueltig id={id} fehler={e}");
                                    }
                                },
                                None => {
                                    eprintln!("Client: Datei-Chunk ohne Begin id={id} verworfen");
                                }
                            }
                        }
                    }
                    Ok(Some(ControlMsg::FileEnd { id })) => {
                        if external_ui {
                            if let Ok(json) = serde_json::to_string(&serde_json::json!({
                                "kind": "end", "id": id,
                            })) {
                                let mut out = std::io::stdout().lock();
                                let _ = writeln!(out, "PARSRUST_FILE:{json}");
                                let _ = out.flush();
                            }
                        } else {
                            match incoming_files.remove(&id) {
                                Some((mut file, count)) => {
                                    let _ = file.flush();
                                    eprintln!("Client: Datei empfangen id={id} bytes={count}");
                                }
                                None => {
                                    eprintln!("Client: Datei-Ende ohne Begin id={id} verworfen");
                                }
                            }
                        }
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

    // Microphone passthrough (--mic): WASAPI capture -> Opus -> MicAudio
    // messages to the host (played there). No device = clean disable.
    if cfg.mic {
        let stop_m = stop.clone();
        let writer_m = writer.clone();
        std::thread::spawn(move || {
            let mut mic = match crate::media::mic::MicSource::new() {
                Ok(m) => m,
                Err(e) => {
                    eprintln!("Mikrofon deaktiviert: {e:#}");
                    return;
                }
            };
            let mut encoder = match crate::audio::OpusAudioEncoder::new() {
                Ok(e) => e,
                Err(e) => {
                    eprintln!("Mikrofon deaktiviert (Opus-Encoder): {e:#}");
                    return;
                }
            };
            eprintln!(
                "Mikrofon aktiv ({} Hz, {} Kanäle)",
                mic.sample_rate(),
                mic.channels()
            );
            while !stop_m.load(Ordering::SeqCst) {
                match mic.next_f32_frame() {
                    Ok(Some(samples)) => {
                        if let Ok(payload) = encoder.encode(&samples) {
                            if !payload.is_empty() && payload.len() <= 1200 {
                                let msg = ControlMsg::MicAudio {
                                    data_b64: crate::protocol::b64_encode(&payload),
                                };
                                if let Ok(mut w) = writer_m.lock() {
                                    let _ = write_msg(&mut *w, &msg);
                                }
                            }
                        }
                    }
                    Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                    Err(e) => {
                        eprintln!("Mikrofon-Fehler (deaktiviert): {e:#}");
                        break;
                    }
                }
            }
        });
    }

    // Gamepad polling thread (--gamepad, Issue #8): gilrs/XInput -> InputEvent::Gamepad.
    if cfg.gamepad {
        let stop_g = stop.clone();
        let writer_g = writer.clone();
        std::thread::spawn(move || {
            let mut gilrs = match gilrs::Gilrs::new() {
                Ok(g) => g,
                Err(e) => {
                    eprintln!("Gamepad: gilrs nicht verfügbar: {e:?}");
                    return;
                }
            };
            let mut last_sent: Option<crate::media::gamepad::GamepadState> = None;
            let mut last_at = Instant::now() - Duration::from_millis(250);
            loop {
                if stop_g.load(Ordering::SeqCst) {
                    break;
                }
                let state = crate::media::gamepad::poll_first_pad(&mut gilrs)
                    .map(|r| crate::media::gamepad::build_state(&r));
                let now = Instant::now();
                let should_send = match (state, last_sent) {
                    (Some(s), Some(prev)) => {
                        s != prev || now.duration_since(last_at) >= Duration::from_millis(250)
                    }
                    (Some(_), None) => true,
                    (None, Some(_)) => true, // pad disconnected -> neutral once
                    (None, None) => false,
                };
                if should_send {
                    let send_state = state.unwrap_or_default();
                    last_sent = state;
                    last_at = now;
                    let ev = crate::protocol::InputEvent::Gamepad {
                        buttons: send_state.buttons,
                        left_trigger: send_state.left_trigger,
                        right_trigger: send_state.right_trigger,
                        thumb_lx: send_state.thumb_lx,
                        thumb_ly: send_state.thumb_ly,
                        thumb_rx: send_state.thumb_rx,
                        thumb_ry: send_state.thumb_ry,
                    };
                    if let Ok(mut w) = writer_g.lock() {
                        let _ = write_msg(&mut *w, &ControlMsg::Input { event: ev });
                    }
                }
                std::thread::sleep(Duration::from_millis(8));
            }
        });
    }

    // Playback: WASAPI render thread draining the audio queue. Active in
    // GUI mode and in external-UI (frame-pipe) mode so WinUI/C# front-ends
    // get sound too; muted automatically on failure.
    // Kept alive until display::run returns; muted automatically on failure.
    let (playback_queue, _audio_handle): (
        Option<crate::audio::AudioQueue>,
        Option<std::thread::JoinHandle<()>>,
    ) = if (!cfg.headless || cfg.frame_pipe.is_some()) && cfg.audio && host_audio {
        let q = crate::audio::new_queue();
        let h = crate::audio::spawn_playback(q.clone(), stop.clone());
        (Some(q), Some(h))
    } else {
        (None, None)
    };

    // UDP video+audio thread: receive -> demux -> reassemble/decode video,
    // decode audio (measure RMS + A/V offset, queue for playback in GUI mode).
    {
        let stats2 = stats.clone();
        let latest2 = latest.clone();
        let frame_seq2 = frame_seq.clone();
        let stop2 = stop.clone();
        let writer2 = writer.clone();
        let proxy2 = proxy.clone();
        let queue2 = playback_queue.clone();
        let udp_recv2 = udp_recv.clone();
        // UDP source pinning (Issue #1): video/audio only from the IP the
        // TCP handshake came from — stray/spoofed LAN packets are dropped.
        let expected_ip = addr.ip();
        let sim_pct = cfg.simulate_loss_percent;
        let relay_punch = relay_cfg.as_ref().map(|(_, _, code_num)| (addr, *code_num));
        std::thread::spawn(move || {
            if let Some((r_addr, code_num)) = relay_punch {
                let punch = crate::net::relay::wrap(code_num, crate::net::relay::ROLE_CLIENT, b"");
                let _ = udp.send_to(&punch, r_addr);
            }
            let mut last_punch_at = Instant::now();
            let mut loss_state: u32 = 0x1234_5678;
            let mut last_feedback_at = Instant::now();
            let mut foreign_logged = false;
            let mut reassembler = Reassembler::with_session(session_id);
            let mut audio_dec: Option<crate::audio::OpusAudioDecoder> = None;
            let mut last_video_ts: Option<u64> = None;
            let mut last_video_arrival: Option<Instant> = None;
            let mut av_sum: f64 = 0.0;
            let mut av_n: u64 = 0;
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
                if let Some((r_addr, code_num)) = relay_punch {
                    if last_punch_at.elapsed() >= Duration::from_secs(2) {
                        let punch = crate::net::relay::wrap(code_num, crate::net::relay::ROLE_CLIENT, b"");
                        let _ = udp.send_to(&punch, r_addr);
                        last_punch_at = Instant::now();
                    }
                }
                match udp.recv_from(&mut buf) {
                    Ok((n, peer)) => {
                        stats2.packets_received.fetch_add(1, Ordering::Relaxed);
                        if peer.ip() != expected_ip {
                            stats2.foreign_drops.fetch_add(1, Ordering::Relaxed);
                            if !foreign_logged {
                                foreign_logged = true;
                                eprintln!(
                                    "Client: UDP-Pakete von fremder Quelle {} ignoriert (Quellbindung auf {})",
                                    peer.ip(),
                                    expected_ip
                                );
                            }
                            continue;
                        }
                        let magic = if n >= 4 {
                            u32::from_le_bytes(buf[0..4].try_into().unwrap())
                        } else {
                            0
                        };
                        // Dev/test loss injection (video only; audio untouched
                        // so sync measurement stays meaningful).
                        let sim_drop = if (magic == crate::protocol::VIDEO_MAGIC
                            || magic == crate::protocol::VIDEO_MAGIC2)
                            && sim_pct > 0
                        {
                            loss_state = loss_state
                                .wrapping_mul(1664525)
                                .wrapping_add(1013904223);
                            loss_state % 100 < sim_pct
                        } else {
                            false
                        };
                        if sim_drop {
                            stats2.simulated_drops.fetch_add(1, Ordering::Relaxed);
                        } else if magic == AUDIO_MAGIC || magic == crate::protocol::AUDIO_MAGIC2 {
                            let pkt_opt = if magic == crate::protocol::AUDIO_MAGIC2 {
                                match &udp_recv2 {
                                    Some((st, win)) => AudioPacket::decode_v2(
                                        &buf[..n],
                                        st,
                                        &mut win.lock().unwrap(),
                                    ),
                                    None => None,
                                }
                            } else {
                                AudioPacket::decode(&buf[..n])
                            };
                            if let Some(pkt) = pkt_opt {
                                if pkt.session_id == session_id {
                                    if audio_dec.is_none() {
                                        audio_dec = crate::audio::OpusAudioDecoder::new().ok();
                                    }
                                    if let Some(dec) = audio_dec.as_mut() {
                                        if let Some(samples) = dec.decode(&pkt.payload) {
                                            stats2.audio_packets.fetch_add(1, Ordering::Relaxed);
                                            stats2.audio_samples
                                                .fetch_add(samples.len() as u64, Ordering::Relaxed);
                                            let energy: f64 = samples
                                                .iter()
                                                .map(|s| (*s as f64) * (*s as f64))
                                                .sum();
                                            let prev = f64::from_bits(
                                                stats2.audio_energy_bits.load(Ordering::Relaxed),
                                            );
                                            stats2.audio_energy_bits
                                                .store((prev + energy).to_bits(), Ordering::Relaxed);
                                            // Sync metric only against a *fresh*
                                            // video frame (stale frames would
                                            // inflate the offset artificially).
                                            if let (Some(vt), Some(arr)) =
                                                (last_video_ts, last_video_arrival)
                                            {
                                                if arr.elapsed() < Duration::from_millis(500) {
                                                    av_sum += (pkt.timestamp_ms as i64
                                                        - vt as i64)
                                                        .abs() as f64;
                                                    av_n += 1;
                                                    stats2.av_offset_bits.store(
                                                        (av_sum / av_n as f64).to_bits(),
                                                        Ordering::Relaxed,
                                                    );
                                                }
                                            }
                                            if let Some(q) = &queue2 {
                                                let mut q = q.lock().unwrap();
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
                        } else {
                            let pkt_opt = if magic == crate::protocol::VIDEO_MAGIC2 {
                                match &udp_recv2 {
                                    Some((st, win)) => VideoPacket::decode_v2(
                                        &buf[..n],
                                        st,
                                        &mut win.lock().unwrap(),
                                    ),
                                    None => None,
                                }
                            } else {
                                VideoPacket::decode(&buf[..n])
                            };
                            if let Some(pkt) = pkt_opt {
                            if let Some(done) = reassembler.push(pkt) {
                                stats2.frames_completed.fetch_add(1, Ordering::Relaxed);
                                stats2.dropped.store(reassembler.dropped_frames, Ordering::Relaxed);
                                if let Some(frame) = decoder.decode(&done.data) {
                                    *latest2.lock().unwrap() = Some(frame);
                                    frame_seq2.fetch_add(1, Ordering::Relaxed);
                                    stats2.frames_decoded.fetch_add(1, Ordering::Relaxed);
                                    last_video_ts = Some(done.timestamp_ms);
                                    last_video_arrival = Some(Instant::now());
                                    last_frame_at = Instant::now();
                                    if let Some(p) = &proxy2 {
                                        let _ = p.send_event(UserEvent::FrameReady);
                                    }
                                } else {
                                    stats2.decode_errors.fetch_add(1, Ordering::Relaxed);
                                }
                                // decode() == None on a complete frame: damaged chain,
                                // the keyframe throttle below recovers it.
                            }
                            }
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
                        let _ = write_msg(&mut *w, &ControlMsg::RequestKeyframe);
                    }
                }
                // Quality feedback ~1/s -> host adaptive bitrate controller.
                if now.duration_since(last_feedback_at) >= Duration::from_secs(1) {
                    last_feedback_at = now;
                    let fb = ControlMsg::Feedback {
                        frames_completed: stats2.frames_decoded.load(Ordering::Relaxed),
                        frames_dropped: reassembler.dropped_frames,
                        keyframe_requests: stats2.keyframe_requests.load(Ordering::Relaxed),
                        decode_errors: stats2.decode_errors.load(Ordering::Relaxed),
                    };
                    if let Ok(mut w) = writer2.lock() {
                        let _ = write_msg(&mut *w, &fb);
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
                // External-UI mode (frame pipe): stdin EOF sets `stop` and the
                // session should end even without a --seconds deadline.
                if deadline.is_some() || cfg.frame_pipe.is_some() {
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
        println!("CLIENT_OK frames={frames} completed={} decode_errors={} dropped={} keyframe_requests={} sim_dropped={} foreign={} packets={}",
            stats.frames_completed.load(Ordering::Relaxed),
            stats.decode_errors.load(Ordering::Relaxed),
            stats.dropped.load(Ordering::Relaxed),
            stats.keyframe_requests.load(Ordering::Relaxed),
            stats.simulated_drops.load(Ordering::Relaxed),
            stats.foreign_drops.load(Ordering::Relaxed),
            stats.packets_received.load(Ordering::Relaxed));
        let a_samples = stats.audio_samples.load(Ordering::Relaxed);
        let a_energy = f64::from_bits(stats.audio_energy_bits.load(Ordering::Relaxed));
        let a_rms = if a_samples > 0 { (a_energy / a_samples as f64).sqrt() } else { 0.0 };
        let av = f64::from_bits(stats.av_offset_bits.load(Ordering::Relaxed));
        println!("AUDIO_OK frames={} samples={} rms={:.4} av_offset_ms={:.1}",
            stats.audio_packets.load(Ordering::Relaxed), a_samples, a_rms, av);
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
    // Args for a possible reconnect-restart from the native panel.
    let mut launch_args: Vec<String> = vec![
        "client".into(),
        "--host".into(),
        host_target.clone(),
        "--pin".into(),
        pin_for_launch.clone(),
        "--fps".into(),
        cfg.fps.to_string(),
        "--bitrate-mbps".into(),
        cfg.bitrate_mbps.to_string(),
    ];
    if !cfg.audio {
        launch_args.push("--no-audio".into());
    }
    if cfg.native_sidebar {
        launch_args.push("--native-sidebar".into());
    }
    if cfg.proto_v2 {
        launch_args.push("--proto-v2".into());
    }
    if cfg.gamepad {
        launch_args.push("--gamepad".into());
    }
    // Reconnect-restart must go straight to the stream, not the launcher.
    launch_args.push("--no-launcher".into());
    if cfg.simulate_loss_percent > 0 {
        launch_args.push("--simulate-loss".into());
        launch_args.push(cfg.simulate_loss_percent.to_string());
    }
    display::run(
        event_loop,
        latest,
        writer,
        stop,
        stats,
        remote_w,
        remote_h,
        cfg.todo_file.as_deref(),
        cfg.native_sidebar,
        launch_args,
        host_target.clone(),
        pin_for_launch,
        cfg.fps,
        cfg.bitrate_mbps,
    )
}
