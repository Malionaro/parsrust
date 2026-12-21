# ParsRust Todo

> Repo-Roadmap (in GitHub sichtbar). Die **Laufzeit-Todos** der App liegen
> separat in `%APPDATA%\ParsRust\todos.json` und werden interaktiv verwaltet:
> `parsrust todo` (Terminal) und die Sidebar rechts im Client-Fenster
> (Klick = togglen). Beide nutzen denselben Datenbestand.

## Erledigt

- [x] Host-Client Verbindung testen (Loopback + LAN, PIN-Handshake)
- [x] Interaktive Todo-Sidebar rechts (Client-Fenster + `parsrust todo`)
- [x] H.264-Streaming: Capture (xcap/DXGI) -> openh264 -> UDP-Fragmente -> Decode -> Fenster
- [x] Eingaben zurück: Maus (absolut), Buttons, Wheel, Tastatur (enigo/SendInput)
- [x] Relative Maus (Raw Input) für FPS: ScrollLock-Toggle, Cursor-Grab, rohe Deltas (DeviceEvent), exakter Delta-Nachweis im Steuerungstest
- [x] Native Windows-UI Sidebar (Win32-Checkboxen per Subclass-FFI hinter --native-sidebar, Mini-Font-Fallback, Klick-E2E OK)
- [x] Verbindungs-Panel + Live-FPS/Bitrate: Host/PIN-Felder + Verbinden (Client-Neustart mit neuen Args), FPS-Slider 15-120 + Bitrate-Slider 1-20 live per SetFps/SetBitrate an den Host (Host-Pacing in µs aus Atomic)
- [x] Keyframe-Recovery bei Paketverlust (Gate + RequestKeyframe, periodisches IDR)
- [x] Audio-Streaming (Opus): WASAPI-Loopback -> Opus/UDP -> Client-Wiedergabe (WASAPI), RMS-/A/V-Sync-Messung im Headless-Test
- [x] Capture via scrap/DXGI statt xcap-Polling: nur geaenderte Frames, Recreate bei Access-Lost, Idle-Nachweis per scripts/test-scrap-idle.ps1
- [x] Adaptive Bitrate + FEC: XOR-Parity (10er-Gruppen), Client-Feedback-Loop mit Bitratenregler, Verlust-E2E per --simulate-loss (scripts/test-loss-recovery.ps1)
- [x] Selbsttest + Regressionstests für jeden gefundenen Fehler (`tests/regression.rs`)

## Offen (Details als GitHub-Issues)

- [x] Hardware-Encoding NVENC (rusty_nvenc, P3/ULL/VBV=1Frame, --encoder auto|nvenc|openh264 mit Fallback)
- [x] PIN-Härtung Minimalpaket: 60s-Sperre nach 5 Fehlversuchen (--pin-lockout-secs) + Client-UDP-Quellbindung auf Handshake-IP
- [x] Gamepad-Verdrahtung: Client-gilrs-Polling → InputEvent::Gamepad → Host-PadSink (Mock ohne Treiber, E2E: 3 Updates gezählt)
- [ ] Echtes virtuelles Pad via ViGEmBus-Treiber (Nutzerentscheidung: Kernel-Treiber installieren?)
- [x] Cursor-Form/Metadaten synchronisieren (Win32-Sampling alle 50 ms, Custom-Bitmap nur bei Änderung, Client-Cache + Sidebar-Override)
- [x] Verschlüsselte Verbindung (Noise-IK v2, Default): TCP + UDP (PSR2/PSA2) AEAD-verschlüsselt, Host-Key-Persistenz, TOFU/known_hosts, Replay-Fenster — Secure-Loopback-E2E OK
- [ ] Protokoll v2 zum Default machen (v1-Klartext nur noch per explizitem Flag) — Entscheidung offen
- [x] Auto-Erkennung im LAN (mDNS): Host-Announcement (_parsrust._tcp, keine Secrets im TXT) + client --discover, nach Instanz gruppiert
- [x] Relay-Server (Windows + Linux, reines std-Rust): `parsrust relay --listen 0.0.0.0:47998`, Host/Client `--relay` + `--relay-code`, TCP-Signaling-Splice + UDP-Weiterleitung (12-Byte-Header, gemeinsamer Host-UDP-Socket für Video+Audio), WinUI-Einstellungsseite mit Persistenz (`ui-settings.json`) — Live-E2E OK (120 Frames, 0 Fehler, Audio OK)
- [ ] Multi-Monitor-Auswahl + Fenster-/Auflösungswechsel zur Laufzeit
