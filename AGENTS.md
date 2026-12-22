# AGENTS.md — Arbeitsstand & Aufgabensplit für ParsRust

Dieses Dokument ist das persistente Gedächtnis für laufende Arbeiten:
Was ist fertig, was läuft bei welchem Subagenten, was sind die nächsten
Schritte. Immer aktuell halten (bei jedem Issue-Abschluss mitpflegen).

## Projekt in einem Satz

ParsRust (privates GitHub-Repo `Malionaro/parsrust`) ist eine
Open-Source-Parsec-Alternative in reinem Rust: Host captured den Bildschirm
(scrap/DXGI), encodiert H.264 (openh264/NVENC) + Opus-Audio, streamt per
UDP an den Client; der Client zeigt ein winit-Fenster (Video + Todo-Sidebar),
dekodiert, spielt Audio ab und schickt Maus/Tastatur/Gamepad-Eingaben zurück.

## Bauen, Testen, Starten

```sh
cargo build --release        # Binary: <CARGO_TARGET_DIR>/release/parsrust.exe
cargo test                   # Unit- + Regressionstests (tests/regression.rs)
cargo run --release -- selftest
powershell -File scripts/test-loopback.ps1      # Video+Audio E2E (Testmuster)
powershell -File scripts/test-loss-recovery.ps1 # 15% Verlust + adaptive Bitrate
powershell -File scripts/test-scrap-idle.ps1    # Changed-only vs. Polling
powershell -File scripts/test-discovery.ps1     # mDNS --discover E2E
powershell -File scripts/test-nvenc.ps1         # NVENC E2E (GTX 1660)
powershell -File scripts/launch-demo.ps1        # sichtbare Demo (Host+GUI+Todo)
python scripts/control-test.py                  # Steuerung + Cursor-Sync E2E
python scripts/test-native-sidebar.py           # Klick auf native Checkbox (braucht --native-sidebar-Client)
cargo run --bin native_ui_spike                 # Native-Win32-UI-Spike (isoliert)
```

## Ordnerstruktur (seit Structure-Commit)

```
src/
  main.rs            CLI (clap): host|client|todo|selftest
  lib.rs             Modulkarte + Crate-Root-Re-Exports (crate::protocol etc. funktionieren weiter)
  net/    protocol.rs (TCP-JSON-Lines + UDP PSR1/PSA1, FEC-Reassembler), discovery.rs (mDNS)
  media/  capture.rs (scrap/xcap/Testmuster), codec.rs (openh264+NVENC), audio.rs (WASAPI/Opus/Ton), cursor.rs (Win32-Sampling)
  app/    host.rs, client.rs, input_host.rs, todo.rs, selftest.rs
  ui/     display.rs (winit-Fenster, Sidebar, Cursor-Anwendung), minifont.rs (3x5-Font)
  bin/native_ui_spike.rs   isolierter Native-Win32-Spike (Experiment, nicht Produktcode)
tests/regression.rs, scripts/*.ps1|py, docs/ARCHITECTURE.md, README.md, TODO.md
```

## Issue-Status (Stand: #10 zu, #9 zu, #7 zu, #6 zu, #5 zu, #4 zu, #3 zu, #1 zu*)

| # | Thema | Zustand |
|---|-------|---------|
| 1 | PIN-Härtung | **Minimalpaket fertig** (CSPRNG, Lockout 60 s, Rotation, Client-UDP-IP-Pinning). HMAC bewusst nicht portiert → ersetzt durch #2. |
| 2 | TLS/DTLS v2 | **Phase 1+2 fertig (Default, --no-proto-v2 zum Abschalten)**: Noise-IK TCP + UDP (PSR2/PSA2, Replay-Fenster), Host-Key-Persistenz, TOFU/known_hosts, Secure-Loopback-E2E OK. Default ist v2 (Opt-out --no-proto-v2). |
| 3 | Audio Opus | Fertig (WASAPI-Loopback, GUI-Wiedergabe, Stille-Keepalive). |
| 4 | HW-Encoding | Fertig für NVENC (`rusty_nvenc =0.7.0`, P3/ULL/VBV=1, reconfigure). AMF/QSV offen als Folge. |
| 5 | scrap-Capture | Fertig (Changed-only, Recreate, Idle-Nachweis). |
| 6 | Adaptive Bitrate + FEC | Fertig (Feedback-Loop, XOR-Parity, `--simulate-loss`). |
| 7 | Relative Maus | Fertig (ScrollLock-Toggle, DeviceEvent-Deltas, exakt (150,80) gemessen). |
| 8 | Gamepad ViGEm | **Verdrahtung fertig** (gilrs-Polling-Thread im Client, Host-PadSink mit Mock-Fallback + Zähler, E2E: 3 Updates). Offen nur der echte ViGEm-Treiber-Sink — braucht Nutzer-Entscheidung (Kernel-Treiber ViGEmBus 1.22.0, Admin) + physisches Pad zum Testen. |
| 9 | Cursor-Sync | Fertig (Win32-Sampling 50 ms, Custom-Bitmap, Sidebar-Override). |
| 10 | mDNS-Discovery | Fertig (`_parsrust._tcp`, ohne Secrets, `--discover`). |

## Laufende Subagenten-Arbeiten (Split nach Dateien, nie zwei an derselben Datei)

- **UI-Integration (fertig)**: native Sidebar im echten Client (`src/ui/native_controls.rs`, Subclass-FFI) hinter `--native-sidebar` (Mini-Font-Fallback bleibt). Klick-Test OK (`scripts/test-native-sidebar.py`: Button-Child getoggelt, Datei wiederhergestellt). Inkl. Verbindungs-Panel (Host/PIN-EDITs, Verbinden-Button → Client-Neustart mit neuen Args; FPS-Slider 15–120 + Bitrate-Slider 1–20 live per `SetFps`/`SetBitrate` an den Host, Host-Pacing in µs aus Atomic).
- **Gamepad (verdrahtet, Treiber-Sink offen)**: `src/media/gamepad.rs` + `InputEvent::Gamepad` + Client-Polling-Thread (`--gamepad`) + Host-Sink-Auswahl (ViGEm → sonst Mock mit Zähler, im Session-Log sichtbar). Echter ViGEm-Sink erst nach Nutzer-Treiberentscheidung (#8).
- **Krypto-Spike (fertig)**: `src/net/crypto.rs` In-Memory-Tests (Noise-IK-Roundtrip, falscher Key, Tamper, Fingerprint, Prologue). Verdrahtung (TCP-Framing + TOFU/known_hosts + UDP PSR2) ist Phase 1/2 von #2.

## Arbeitsregeln für Subagents (nicht vergessen!)

1. **Immer in Subagents splitten** (max. 3 parallel), Dateien disjunkt zuteilen, jeder Agent nur seine Dateien.
2. **Advisor früh einbeziehen** (bestehende Advisor-Session weiterverwenden) und am Ende auditieren lassen.
3. **Jeder gefundene Fehler = Regressionstest** in `tests/regression.rs` (mit „Error:"-Kommentar) oder im Modul, bevor er als gefixt gilt.
4. Nach jedem Feature: Tests + passende E2E-Skripte laufen lassen, Evidence (Zahlen/Zeilen) im Issue-Kommentar festhalten, Issue schließen (oder Kommentar bei Teilstand).
5. Diese Datei (`AGENTS.md`) + `TODO.md` bei jedem Abschluss mitpflegen.
6. Cargo.toml-Ergänzungen nur durch Hauptagent (verhindert Merge-Konflikte zwischen Agenten).

## Bekannte Fallstricke (gesammelte Fehler-Historie)

- Windows: akzeptierte Sockets erben den Nonblocking-Modus des Listeners → explizit `set_nonblocking(false)`.
- `wait_for_event` (wasapi) ist Millisekunden, nicht Mikrosekunden.
- Späte Parity-Pakete erzeugten Ghost-Partials, deren Expiry das Keyframe-Gate schloss → Pakete für `frame_id <= latest_completed` droppen.
- Parity-Zuerst-Einträge tragen die Gruppen- statt Frame-Größe → beim ersten Datenpaket resizen, Recovery nur für daten-gesizte Partials.
- NVENC P1 ohne VBV-Cap machte 40–80-KB-Frames → Burst-Verluste; P3 + VBV = 1 Frame.
- `DrawIconEx` braucht das DIBSection per `SelectObject` im DC, sonst bleibt das Cursor-Bitmap leer (Distinct-Colors=1 im Test).
- Cursor: `(0,0,0,255)`-Alpha-Fix nur wenn das ganze Bitmap Alpha 0 hat.
- Selbst gezeichnete UI (Mini-Font) vs. native Controls: Fokus/DPI/Resize-Fallstricke s. Advisor-Plan in `docs/ARCHITECTURE.md`.

## Nächste Schritte (nach laufenden Agents)

1. ~~UI-Agent integrieren~~ (erledigt: Klick-Test OK, native Sidebar läuft in der Demo).
2. Gamepad-Modul verdrahten (host PadSink + client Polling-Thread) — **vorher Nutzer-Entscheidung zu ViGEm-Treiber einholen** (s. #8).
3. ~~TLS Phase 1+2~~ (erledigt, Default v2: TCP Noise-IK + UDP PSR2/PSA2 mit Replay-Fenster, Secure-Loopback-E2E OK). Offen nur noch: WDP-ACL-Härtung der Key-Dateien.
4. #4-Folge: AMF/QSV hinter derselben Fassade, Zero-Copy-D3D11 optional.
5. WinUI-3-Frontend (`ui-winui/`, CleanHotspot-Stil) ist der Haupt-Client: Video per Named Pipe (`--frame-pipe`, Bgra8-SoftwareBitmap, serialisierte Anzeige), Eingaben als JSON über stdin. Verifiziert: Computers/Einstellungen, falsche PIN → Fehlermeldung im UI, natives Ultrawide (3840×1080) inkl. Maus-Input. Native C-UI in `ui-c/` bleibt Alternative. Ebenfalls erledigt: Host-Start aus der UI (eigene Host-Seite mit Status/Log/Copy-Buttons, Werte werden beim Stop geleert), Host-Freigabe-Prompt in der UI (Annehmen/Ablehnen + Auto-Accept-Toggle, Standard An), Remote-Cursor-Overlay im Viewer (Custom-Bitmaps via `PARSRUST_CURSOR`-Zeilen), Audio-Wiedergabe auch im Frame-Pipe-Modus, lesbare Handshake-Fehlermeldung (JSON-Reject wird dekodiert statt „31522 Byte“). Installer: WiX-MSI (`scripts/build-installer.ps1`), Relay-MSI (`scripts/build-relay-installer.ps1`) und Linux-Relay-Systemd-Skript (`scripts/install-relay-linux.sh`). MSI 0.1.1 gebaut, perMachine installiert (UAC) und installierte App live getestet (3840×1080, Shortcuts Desktop + Startmenü). Achtung: MSI ersetzt bei gleicher Produktversion unversionierte Dateien (ParsRustUI.dll) nicht → bei jedem Build Version erhöhen (Script-Default 0.1.5). Auto-Updater in der App (`ui-winui/Updater.cs`): prüft GitHub-Releases beim Start (+ manueller Button in Einstellungen), lädt die MSI und installiert sie per Klick (UAC; DryRun-Hook `PARSRUST_UPDATER_DRYRUN=1`, Version-Override `PARSRUST_UPDATER_CURRENT_VERSION`); Releases v0.1.3/v0.1.4/v0.1.5 mit MSI-Asset auf GitHub veröffentlicht, 0.1.5 hier installiert + Rauchtest ok. Private Repos: Token optional via `PARSRUST_GITHUB_TOKEN` oder `%APPDATA%\ParsRust\github-token.txt`. Monitor-Auswahl: `--monitor-index` (Index aus `monitors-json`/xcap-Liste; mit Index wird in `make_source` xcap bevorzugt statt scrap-Reihenfolge), Live-Wechsel via `Monitors`/`SetMonitor` (Viewer-Dropdown oben rechts; Send-Thread baut Capture neu, Input-Dims synchronisiert). Optional `--no-pin` (Host akzeptiert jeden PIN-Versuch; WinUI-Toggle „PIN erfordern“, Default Aus; Client promptet bei `--input-stdin` nie). UDP-Discovery: Host-Responder auf 47991 + Client-Probes an Subnetz-Broadcasts (auch VPN-Subnetze, mDNS-ergänzend in `discover()`). Direkt-Hole-Punch: Host-Session-UDP bindet auf den Listen-Port, Client sendet nach Welcome ein Punch-Datagramm (NAT/VPN-Rückweg). Viewer double-buffered SoftwareBitmapSources (kein Schwarz-Flackern bei SetBitmapAsync). Clipboard-Sync (Text ≤256KB): Host-Poll-Thread (400ms) + WinUI-Poll (1s) über `ControlMsg::Clipboard`, E2E `scripts/test-clipboard.py`; Viewer versteckt den lokalen Cursor (Remote-Overlay übernimmt). Datei-Transfer bidirektional (32KiB-Chunks, `FileBegin/Chunk/End`, Ziel `Downloads\ParsRust`, WinUI-Senden per Picker + Empfang als `PARSRUST_FILE`, E2E `scripts/test-filetransfer.py` beide Richtungen byte-exakt). Mikrofon-Durchreichung (`--mic`: WASAPI-Capture in `media/mic.rs` → Opus/`MicAudio` → Host-Wiedergabe, WinUI-Toggle, E2E 305 Pakete). Alle-Monitore: `CompositeSource` (xcap-Tiles, `tile_layout`) hinter `--all-monitors` (WinUI-Toggle); hier wird nur 1 echte Anzeige erkannt, daher nur Smoke-Test.
6. Internet / Relay: Host zeigt öffentliche IP an; **Relay-Server** (`src/net/relay.rs`, reines std-Rust → Windows + Linux VPS) per `parsrust relay --listen 0.0.0.0:47998`, Host/Client mit `--relay <IP:Port> --relay-code <Zahl>`. WinUI-Einstellungen (`%APPDATA%\ParsRust\ui-settings.json`) steuern Relay-Toggle, Server-IP:Port und Code direkt in der App (genutzt von Host- und Computers-Tab). Live-E2E verifiziert (120 Frames, 0 Decode-Fehler, 202 Audio-Pakete, `av_offset_ms=15.2`, Noise-IK Ende-zu-Ende). Portweiterleitung / VPN (Tailscale/WireGuard) funktionieren weiter.
7. Host-Standard `max_width` ist jetzt nativ (0); `--max-width 1920` begrenzt weiter. `ui-winui/bin|obj` per `.gitignore` + `git rm --cached` aus dem Repo entfernt.
