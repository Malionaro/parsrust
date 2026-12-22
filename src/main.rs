//! ParsRust CLI entry point. All logic lives in the `parsrust` library (src/lib.rs).

use clap::{Parser, Subcommand};
use parsrust::protocol::DEFAULT_PORT;

#[derive(Parser)]
#[command(
    name = "parsrust",
    version,
    about = "ParsRust - Open-Source-Parsec-Alternative in Rust: Remote-Desktop-Streaming (Host + Client)"
)]
struct Cli {
    /// No subcommand = ParsRust launcher (double-click friendly start screen).
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Host: Bildschirm capturen, H.264 encodieren, per UDP an den Client streamen (PIN + TCP-Control).
    Host {
        /// Listen-Adresse (TCP-Control + UDP-Video, gleiche Portnummer)
        #[arg(long, default_value_t = format!("0.0.0.0:{DEFAULT_PORT}"))]
        listen: String,
        /// PIN (leer = automatisch generieren und anzeigen)
        #[arg(long, default_value = "")]
        pin: String,
        /// Operator-Prompt ueberspringen (UNSAFE Dev-Modus, nur fuer Tests)
        #[arg(long)]
        auto_accept: bool,
        /// Ziel-Framerate
        #[arg(long, default_value_t = 30)]
        fps: u32,
        /// Bitrate in Mbit/s
        #[arg(long, default_value_t = 10)]
        bitrate_mbps: u32,
        /// Testmuster streamen statt echter Bildschirmaufnahme (fuer Tests/CI)
        #[arg(long)]
        test_pattern: bool,
        /// Maximale Capture-Breite (0 = native Aufloesung, Standard; z.B. 1920 zum Begrenzen)
        #[arg(long, default_value_t = 0)]
        max_width: u32,
        /// Monitor-Index capturen (siehe 'monitors-json'; ohne Angabe: primaerer Monitor)
        #[arg(long = "monitor-index")]
        monitor_index: Option<usize>,
        /// Nach N Sekunden beenden (0 = endlos, fuer automatische Tests)
        #[arg(long, default_value_t = 0)]
        seconds: u64,
        /// Audio-Streaming deaktivieren (Standard: an; Testmuster-Host sendet Testton)
        #[arg(long = "no-audio")]
        no_audio: bool,
        /// Capture-Backend: auto (scrap, Fallback xcap), scrap (DXGI, nur Aenderungen), xcap (Polling)
        #[arg(long, default_value = "auto")]
        capture: String,
        /// mDNS-Ankündigung deaktivieren (Standard: an, ohne PIN im TXT)
        #[arg(long = "no-discovery")]
        no_discovery: bool,
        /// Sekunden PIN-Sperre nach 5 Fehlversuchen (0 = sofort rotieren)
        #[arg(long, default_value_t = 60)]
        pin_lockout_secs: u32,
        /// Encoder-Backend: auto (NVENC mit Software-Fallback), nvenc, openh264
        #[arg(long, default_value = "auto")]
        encoder: String,
        /// Noise-IK-verschlüsseltes Protokoll v2 (Standard: an); Host-Key wird in %APPDATA%\ParsRust\host.key persistiert
        #[arg(long)]
        proto_v2: bool,
        /// Protokoll v2 deaktivieren (v1-Klartext, nur vertrautes LAN)
        #[arg(long = "no-proto-v2")]
        no_proto_v2: bool,
        /// v1-Klartext-Clients zusätzlich akzeptieren (nur Tests/LAN)
        #[arg(long)]
        allow_cleartext_v1: bool,
        /// Gamepad-Eingaben an virtuelles Pad weiterleiten (ViGEm-Treiber nötig, sonst Mock-Sink)
        #[arg(long)]
        gamepad: bool,
        /// Optionaler Relay-Server (z.B. relay.example.com:47998) fuer NAT-Traversal ohne Portfreigabe
        #[arg(long)]
        relay: Option<String>,
        /// Numerischer Relay-Code (z.B. 424242), zusammen mit --relay
        #[arg(long = "relay-code")]
        relay_code: Option<String>,
        /// PIN-Pruefung deaktivieren (jeder Client darf verbinden; nur vertrauenswuerdiges Netz!)
        #[arg(long = "no-pin")]
        no_pin: bool,
        /// Alle Monitore gleichzeitig capturen und nebeneinander als ein Bild streamen
        #[arg(long = "all-monitors")]
        all_monitors: bool,
    },
    /// Client: Video empfangen/decodieren/anzeigen, Eingaben zurueck an den Host senden.
    Client {
        /// Host-Adresse, z.B. 192.168.1.42:47990 (Port optional, Default 47990)
        #[arg(long, default_value = "")]
        host: String,
        /// Host per mDNS-Discovery finden (_parsrust._tcp) statt --host
        #[arg(long)]
        discover: bool,
        /// PIN vom Host (leer = interaktiv fragen)
        #[arg(long, default_value = "")]
        pin: String,
        /// Gewuenschte Framerate
        #[arg(long, default_value_t = 30)]
        fps: u32,
        /// Gewuenschte Bitrate in Mbit/s
        #[arg(long, default_value_t = 10)]
        bitrate_mbps: u32,
        /// Kein Fenster: nur decodieren + zaehlen (fuer Tests)
        #[arg(long)]
        headless: bool,
        /// Headless: ersten decodierten Frame als PNG speichern
        #[arg(long)]
        save_frame: Option<String>,
        /// Headless-Laufzeit in Sekunden (0 = bis Abbruch)
        #[arg(long, default_value_t = 0)]
        seconds: u64,
        /// Todo-Datei (Sidebar). Default: %APPDATA%\ParsRust\todos.json bzw. PARSRUST_TODO_FILE
        #[arg(long)]
        todo_file: Option<String>,
        /// Audio deaktivieren (Standard: an; GUI spielt ab, Headless misst nur)
        #[arg(long = "no-audio")]
        no_audio: bool,
        /// Dev/Test: simuliert UDP-Paketverlust auf dem Empfangsweg (Prozent)
        #[arg(long = "simulate-loss", default_value_t = 0)]
        simulate_loss: u32,
        /// Native Win32-Sidebar (Checkboxen/Labels) statt Mini-Font-Sidebar
        #[arg(long)]
        native_sidebar: bool,
        /// Noise-IK-verschlüsseltes Protokoll v2 (Standard: an)
        #[arg(long)]
        proto_v2: bool,
        /// Protokoll v2 deaktivieren (v1-Klartext, nur vertrautes LAN)
        #[arg(long = "no-proto-v2")]
        no_proto_v2: bool,
        /// Host-Public-Key Hex (64 Zeichen) pinnen
        #[arg(long)]
        host_key: Option<String>,
        /// Erwarteter Host-Fingerprint (z.B. SHA256:AB:CD:...)
        #[arg(long)]
        expect_fingerprint: Option<String>,
        /// TOFU-Host-Key ohne Prompt akzeptieren (Tests)
        #[arg(long)]
        accept_host_key: bool,
        /// Physikalischen Gamepad pollen (gilrs/XInput) und an den Host senden
        #[arg(long)]
        gamepad: bool,
        /// Startbildschirm (Computers + Einstellungen) vor dem Verbinden zeigen
        #[arg(long)]
        launcher: bool,
        /// Startbildschirm ueberspringen, direkt verbinden (Demos/Skripte)
        #[arg(long = "no-launcher")]
        no_launcher: bool,
        /// Decodierte Frames an eine Windows Named Pipe schreiben (externe UI, z.B. C#)
        #[arg(long = "frame-pipe")]
        frame_pipe: Option<String>,
        /// Eingaben als JSON-Zeilen (InputEvent-Wireformat) von stdin lesen (externe UI)
        #[arg(long = "input-stdin")]
        input_stdin: bool,
        /// Optionaler Relay-Server (z.B. relay.example.com:47998) statt --host
        #[arg(long)]
        relay: Option<String>,
        /// Numerischer Relay-Code (z.B. 424242), zusammen mit --relay
        #[arg(long = "relay-code")]
        relay_code: Option<String>,
        /// Mikrofon aufnehmen und an den Host durchreichen (Opus)
        #[arg(long)]
        mic: bool,
    },
    /// Relay-Server (TCP-Signaling + UDP-Weiterleitung, plattformunabhaengig: Windows + Linux)
    Relay {
        /// Listen-Adresse (TCP + UDP auf demselben Port)
        #[arg(long, default_value = "0.0.0.0:47998")]
        listen: String,
    },
    /// Monitore als JSON auflisten (fuer externe UIs, z.B. C#)
    MonitorsJson,
    /// Hosts per mDNS suchen und als JSON ausgeben (fuer externe UIs, z.B. C#)
    DiscoverJson {
        /// Suchdauer in Millisekunden
        #[arg(long = "timeout-ms", default_value_t = 4000)]
        timeout_ms: u64,
    },
    /// Interaktive Todo-Liste (Terminal-UI, gleicher Datenbestand wie die Client-Sidebar rechts).
    Todo {
        /// Todo-Datei (JSON)
        #[arg(long)]
        file: Option<String>,
    },
    /// Selbsttest: Codec-Roundtrip + Fragmentierung + UDP-Loopback, ohne Fenster/Capture.
    Selftest,
}

fn main() {
    let cli = Cli::parse();
    let result = match cli.command {
        // Double-click / no arguments: Parsec-like launcher start screen.
        None => parsrust::client::run_client(parsrust::client::ClientConfig {
            host: String::new(),
            pin: String::new(),
            fps: 60,
            bitrate_mbps: 10,
            headless: false,
            save_frame: None,
            seconds: 0,
            todo_file: None,
            audio: true,
            simulate_loss_percent: 0,
            discover: false,
            native_sidebar: true,
            proto_v2: true,
            host_key: None,
            expect_fingerprint: None,
            accept_host_key: false,
            gamepad: false,
            launcher: true,
            no_launcher: false,
            frame_pipe: None,
            input_stdin: false,
            mic: false,
            relay: None,
            relay_code: None,
        }),
        Some(Command::Host { listen, pin, auto_accept, fps, bitrate_mbps, test_pattern, max_width, monitor_index, seconds, no_audio, capture, no_discovery, pin_lockout_secs, encoder, proto_v2, no_proto_v2, allow_cleartext_v1, gamepad, relay, relay_code, no_pin, all_monitors }) => {
            parsrust::host::run_host(parsrust::host::HostConfig {
                listen,
                pin,
                auto_accept,
                fps,
                bitrate_mbps,
                test_pattern,
                max_width,
                monitor_index,
                seconds,
                audio: !no_audio,
                capture,
                discovery: !no_discovery,
                pin_lockout_secs,
                encoder,
                proto_v2: proto_v2 || !no_proto_v2,
                allow_cleartext_v1,
                gamepad,
                relay,
                relay_code,
                no_pin,
                all_monitors,
            })
        }
        Some(Command::Client { host, pin, fps, bitrate_mbps, headless, save_frame, seconds, todo_file, no_audio, simulate_loss, discover, native_sidebar, proto_v2, no_proto_v2, host_key, expect_fingerprint, accept_host_key, gamepad, launcher, no_launcher, frame_pipe, input_stdin, relay, relay_code, mic }) => {
            parsrust::client::run_client(parsrust::client::ClientConfig {
                host,
                pin,
                fps,
                bitrate_mbps,
                headless,
                save_frame: save_frame.map(std::path::PathBuf::from),
                seconds,
                todo_file,
                audio: !no_audio,
                simulate_loss_percent: simulate_loss.min(90),
                discover,
                native_sidebar,
                proto_v2: proto_v2 || !no_proto_v2,
                host_key,
                expect_fingerprint,
                accept_host_key,
                gamepad,
                launcher,
                no_launcher,
                frame_pipe,
                input_stdin,
                relay,
                relay_code,
                mic,
            })
        }
        Some(Command::Relay { listen }) => parsrust::relay::run_relay(&listen),
        Some(Command::MonitorsJson) => {
            let arr: Vec<serde_json::Value> = parsrust::capture::list_monitors()
                .iter()
                .map(|m| {
                    serde_json::json!({
                        "index": m.index,
                        "name": m.name,
                        "width": m.width,
                        "height": m.height,
                        "primary": m.primary,
                    })
                })
                .collect();
            println!("{}", serde_json::to_string(&arr).unwrap_or_else(|_| "[]".into()));
            Ok(())
        }
        Some(Command::DiscoverJson { timeout_ms }) => {
            let found = parsrust::discovery::discover(std::time::Duration::from_millis(timeout_ms))
                .unwrap_or_default();
            let arr: Vec<serde_json::Value> = found
                .iter()
                .map(|h| {
                    serde_json::json!({
                        "instance": h.instance,
                        "addr": h.addr.to_string(),
                    })
                })
                .collect();
            println!("{}", serde_json::to_string(&arr).unwrap_or_else(|_| "[]".into()));
            Ok(())
        }
        Some(Command::Todo { file }) => parsrust::todo::run_todo(file.as_deref()),
        Some(Command::Selftest) => parsrust::selftest::run(),
    };
    if let Err(e) = result {
        eprintln!("Fehler: {e:#}");
        std::process::exit(1);
    }
}
