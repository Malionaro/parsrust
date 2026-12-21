# ParsRust

**Open-Source-Parsec-Alternative in Rust** — Remote-Desktop-Streaming mit
niedriger Latenz: Der Host captured den Bildschirm, encodiert ihn als H.264
und streamt ihn per UDP an den Client. Der Client zeigt den Stream in einem
Fenster an und schickt Maus/Tastatur-Eingaben zurück an den Host.

> ⚠️ **Sicherheit:** ParsRust v1 ist für **vertraute LANs** gedacht. Der
> Verkehr (Bild, Eingaben, PIN) ist **unverschlüsselt**. Niemals den Port
> ins Internet weiterleiten (kein Port-Forwarding). Für unvertraute Netze:
> ParsRust innerhalb eines WireGuard/Tailscale-VPNs betreiben.
> Details siehe [Sicherheit](#sicherheit).

## Features (v0.1.0)

- **Hardware-Encoding (NVENC)**: `--encoder auto|nvenc|openh264` — auf
  NVIDIA-GPUs (Windows) encodiert die GPU (P3/UltraLowLatency, VBV = 1 Frame,
  SPS/PPS in jedem IDR, Bitrate-Reconfigure ohne Rebuild); ohne GPU
  Fallback auf openh264-Software. Nachweis: `scripts/test-nvenc.ps1`.
- **Discovery**: Der Host kündigt sich per mDNS (`_parsrust._tcp`, **ohne PIN
  im TXT**) an; `parsrust client --discover` findet ihn im LAN und verbindet
  ohne manuell eingegebene IP (Auswahl bei mehreren). Per `--no-discovery`
  abschaltbar. Nachweis: `scripts/test-discovery.ps1`.
- **Host**: Bildschirmaufnahme per [scrap](https://crates.io/crates/scrap)
  (persistente DXGI-Duplication, sendet nur geänderte Frames — bei
  Stillstand fast keine CPU; `--capture scrap|xcap|auto`, Default `auto`
  mit xcap-Fallback), H.264-Encoding per
  [openh264](https://crates.io/crates/openh264), UDP-Streaming mit
  Fragmentierung (≤1200 Byte/Paket, MTU-sicher), Burst-Pacing, große
  Socket-Buffer, periodisches IDR + Keyframe-Request bei Verlust.
- **Client**: UDP-Empfang, Reassemblierung (mit Keyframe-Gate: nach Verlust
  wird bis zum nächsten IDR verworfen statt Müll zu decodieren), Decoding,
  Anzeige in einem [winit](https://crates.io/crates/winit)/
  [softbuffer](https://crates.io/crates/softbuffer)-Fenster (letterboxed,
  Nearest-Neighbor), Stream-Stats in der Sidebar.
- **Audio**: Systemaudio per WASAPI-Loopback (Host) → Opus (48 kHz Stereo,
  20-ms-Frames) → UDP auf demselben Socket (Magic `PSA1`, kein Warten bei
  Verlust) → Client dekodiert und spielt per WASAPI ab. Headless misst
  RMS-Pegel + A/V-Offset (`AUDIO_OK ...`). Spielt nichts auf dem Host, sendet
  der Host Stille-Keepalive-Frames. Per `--no-audio` beidseitig abschaltbar.
  Der Testmuster-Host sendet stattdessen einen deterministischen 440-Hz-Ton
  (RMS 0,354) für reproduzierbare Tests.
- **Adaptive Bitrate + FEC**: XOR-Parity pro 10er-Gruppe (~10 % Overhead)
  stellt einzelne Paketverluste ohne Wartezeit wieder her. Der Client meldet
  ~1×/s `Feedback{completed, dropped, decode_errors}`; der Host regelt die
  Encoder-Bitrate in 20-%-Schritten herunter (Hysterese + Cooldown, Clamp
  500 kbit/s–Startwert). Testbar per `parsrust client --simulate-loss <pct>`
  (`scripts/test-loss-recovery.ps1`).
- **Eingaben**: Absolute Maus (normalisiert 0..1, auflösungsunabhängig),
  Gamepad-Durchleitung per `--gamepad` beidseitig (Client pollt per
  gilrs/XInput; Host-Seite braucht für ein echtes virtuelles Pad den
  ViGEmBus-Treiber — ohne Treiber läuft ein Mock-Sink mit Zähler),
  Maus-Buttons, Wheel, **relative Maus für FPS** (ScrollLock toggelt rohe
Pixel-Deltas ohne Clamping/zentrierte Warp-Störung, Esc beendet den Modus),
**Cursor-Sync**: der Client zeigt Form/Sichtbarkeit des Host-Cursors
(Custom-Bitmap per Win32-Sampling, nur bei Änderung übertragen; Sidebar
behält den lokalen Zeiger), komplette Tastatur (Buchstaben, Ziffern, F-Tasten,
  Pfeile, Modifier …) — auf dem Host per [enigo](https://crates.io/crates/enigo)
  (SendInput) injiziert. Release-All bei Fokusverlust/Trennnung (keine
  hängenden Tasten).
- **PIN-Pairing**: 6-stellige PIN am Host (auto-generiert oder `--pin`),
  Operator-Prompt (`y/N`) am Host vor jeder Verbindung, max. 5 Fehlversuche
  → neue PIN, PIN rotiert nach jeder Session. Session-ID pro Sitzung als
  Stray-Packet-Filter in jedem UDP-Header.
- **Interaktive Todo-Liste** (wie OpenCode rechts): im Client-Fenster eine
  **rechte Sidebar** mit klickbaren Todo-Checkboxen + Stream-Stats und
  zusätzlich `parsrust todo` als interaktives Terminal-UI
  (j/k bewegen, Space togglen, a = neu, d = löschen, q = beenden).
  Persistenz: `%APPDATA%\ParsRust\todos.json` (Override: `--file` /
  Env `PARSRUST_TODO_FILE`).
- **Headless-Modus** für Tests/CI: decodiert ohne Fenster, zählt Frames,
  speichert auf Wunsch ein PNG (`--save-frame`).
- **Selftest**: `parsrust selftest` prüft Codec-Roundtrip, Fragmentierung
  und UDP-Loopback ohne Fenster/Capture und endet mit `SELFTEST OK`.

## Nicht enthalten (Roadmap)

Gamepad (ViGEm),
Cursor-Form-Sync (DXGI-Frames enthalten keinen Cursor),
Multi-Monitor, Verschlüsselung. Der Stand ist in
[`TODO.md`](TODO.md) und als GitHub-Issues nachvollziehbar.

## Bauen

Voraussetzungen: Rust (stable) + MSVC-Toolchain unter Windows
(openh264 wird aus den mitgelieferten Cisco-Quellen gebaut).
Kein NASM nötig (wird beim Build nicht vorausgesetzt).

```sh
cargo build --release   # Binary: target/release/parsrust(.exe)
cargo test              # Unit-Tests + Regressionstests (tests/regression.rs)
cargo run -- selftest   # schneller Funktionstest ohne Fenster
```

## Schnellstart

**Host** (auf dem Ziel-PC):

```sh
parsrust host
# zeigt IP, Port (47990) und eine 6-stellige PIN an, z.B.:
#   Client  : parsrust client --host 192.168.1.42:47990 --pin 482910
```

**Client** (anderer PC im selben LAN):

```sh
parsrust client --host 192.168.1.42:47990 --pin 482910
```

- Der Host fragt vor der Verbindung `Annehmen? [y/N]` (Operator-Prompt).
- `parsrust host --help` / `parsrust client --help` für alle Optionen
  (fps, bitrate, max-width, …).
- Erster Start auf Windows: Firewall-Prompt für privates Netzwerk erlauben
  (normal, Loopback `127.0.0.1` braucht das nicht).
- Für automatische Tests gibt es `--auto-accept` am Host (überspringt den
  Prompt — **nur für Tests**, wird beim Start deutlich gewarnt) und
  `--seconds N` (Host beendet sich nach N Sekunden).

### Testmodus ohne echte Bildschirmaufnahme

```sh
parsrust host --test-pattern --auto-accept --seconds 15
parsrust client --host 127.0.0.1:47990 --pin <PIN> --headless --seconds 6 --save-frame frame.png
powershell -File scripts/test-loopback.ps1   # beides + PNG-Prüfung in einem Rutsch
```

### Todo interaktiv

```sh
parsrust todo    # Terminal-UI: j/k, Space, a, d, q
```

Im Client-Fenster rechts die Checkboxen anklicken (Sidebar-Klicks werden
lokal verbraucht und **nicht** als ferngesteuerte Maus weitergeschickt).

### Über Internet verbinden (anderes Netzwerk)

Der Host zeigt beim Start seine öffentliche IP an (`Internet: <IP>:47990`).
Damit ein Client aus einem anderen Netz verbinden kann, gibt es zwei Wege:

1. **Relay-Server (ohne Portweiterleitung am Host, Windows & Linux)**:
   Auf einem erreichbaren Server (z. B. kleiner Linux-VPS oder eigener Windows-Rechner)
   starten:

   ```sh
   parsrust relay --listen 0.0.0.0:47998
   ```

   Im WinUI-Frontend unter **Einstellungen → Relay-Server (Internet)**
   „Über Relay-Server verbinden“ aktivieren, Server-Adresse (`IP:Port`) und
   einen numerischen Relay-Code (z. B. `424242`) eintragen (wird in
   `%APPDATA%\ParsRust\ui-settings.json` gespeichert). Danach nutzen sowohl
   **Host** als auch **Computers → Verbinden** automatisch den Relay-Server.
   Per CLI:

   ```sh
   parsrust host --relay <SERVER>:47998 --relay-code 424242
   parsrust client --relay <SERVER>:47998 --relay-code 424242 --pin <PIN>
   ```

   Mit Protokoll v2 (Standard) bleibt der Verkehr Ende-zu-Ende
   Noise-IK-verschlüsselt — der Relay sieht keine Klartext-Inhalte.
2. **Portweiterleitung am Router**: TCP **und** UDP 47990 auf die LAN-IP des
   Host-PCs weiterleiten. Der Client trägt dann die öffentliche IP ein
   (`parsrust client --host <öffentliche-IP>:47990 --pin <PIN>` oder im
   WinUI-Frontend unter „Computers“ manuell). Windows-Firewall für das
   (private) Netzwerk muss den Port erlauben.
3. **VPN (keine offenen Ports nötig)**: Host und Client z. B. per
   Tailscale oder WireGuard verbinden und zur VPN-IP des Hosts verbinden —
   läuft dann wie im LAN, mDNS-Discovery inklusive.

- Sicherheit: Standard ist Protokoll v2 (Noise-IK-verschlüsselt). **Niemals**
  `--no-proto-v2` über das Internet verwenden, PIN geheim halten und den
  Operator-Prompt am Host nicht mit `--auto-accept` abschalten.
- Grenzen: Kein UPnP-Auto-Portmapping; mDNS-Discovery funktioniert nur im
  lokalen Netz.
- Auflösung: Der Host streamt standardmäßig in **nativer Auflösung** jeder
  Anzeige (auch Ultrawide, z. B. 3840×1080); mit `--max-width 1920` lässt
  sich die Breite zum Bandbreitesparen begrenzen.

## Projektstruktur

Nachvollziehbar aufgebaut — Einstieg ist `src/main.rs` (nur CLI), die Logik
liegt in der Library (`src/lib.rs`):

```
ParsRust/
├── Cargo.toml             # Binary + Library "parsrust"
├── README.md / TODO.md / LICENSE (MIT)
├── src/
│   ├── main.rs            # CLI (clap): host | client | todo | selftest
│   ├── lib.rs             # Modulkarte + Crate-Root-Re-Exports (crate::protocol etc.)
│   ├── net/               # Netzwerk-Schicht
│   │   ├── mod.rs
│   │   ├── protocol.rs    # Wire-Protokoll: TCP-JSON-Lines + UDP-Header, FEC-Reassembler
│   │   └── discovery.rs   # mDNS-Announcement + --discover-Browse
│   ├── media/             # Medien-Pipeline
│   │   ├── mod.rs
│   │   ├── capture.rs     # scrap-DXGI (changed-only) + xcap-Polling + Testmuster
│   │   ├── codec.rs       # H.264: openh264-Software + NVENC-GPU, Rebuild bei Resize
│   │   ├── audio.rs       # WASAPI-Loopback/Ton, Opus, Wiedergabe
│   │   └── cursor.rs      # Win32-Cursor-Sampling (GetCursorInfo/DrawIconEx)
│   ├── app/               # Anwendungs-Modi
│   │   ├── mod.rs
│   │   ├── host.rs        # Host: PIN-Gate, Operator-Prompt, Capture->Encode->UDP
│   │   ├── client.rs      # Client: Handshake, UDP-Decode-Thread, Headless-Modus
│   │   ├── input_host.rs  # Remote-Input per enigo anwenden (Release-All-sicher)
│   │   ├── todo.rs        # Todo-Store (JSON) + Terminal-UI, geteilt mit der Sidebar
│   │   └── selftest.rs    # Codec + Fragmentierung + UDP-Loopback-Test
│   └── ui/                # Oberfläche
│       ├── mod.rs
│       ├── display.rs     # winit-Fenster + softbuffer, rechte Todo-Sidebar, Cursor
│       └── minifont.rs    # 3x5-Bitmap-Font für die Sidebar (keine Font-Datei nötig)
├── tests/
│   └── regression.rs      # Ein Test pro gefundenem Fehler (siehe Kopfkommentar)
├── scripts/
│   └── test-loopback.ps1  # E2E: Host-Testmuster -> Headless-Client -> PNG-Check
├── docs/
│   └── ARCHITECTURE.md    # Threading-Modell, Protokolltabellen, Fehlerpolitik
└── .github/
    ├── ISSUE_TEMPLATE/    # Bug-/Feature-Vorlagen
    └── workflows/ci.yml   # cargo test + selftest auf Windows
```

## Protokoll v1 (Kurzform)

- **TCP (Control, Port 47990)**: JSON-Lines. Client → `Hello{pin, udp_port, fps,
  bitrate}`; Host → `Welcome{session, session_id, width, height, fps}` oder
  `Reject`. Danach: `Input{event}`, `RequestKeyframe`, `Stats`.
- **UDP (Video, gleiche Portnummer)**: 32-Byte-LE-Header
  (`magic "PSR1"`, frame_id, timestamp_ms, frag_idx/count, width/height,
  keyframe-flag, payload_len, session_id) + ≤1200 Byte Annex-B-H.264.
  Der Client reassembliert pro Frame und verwirft Unvollständiges nach
  500 ms; nach Verlust gilt ein Keyframe-Gate bis zum nächsten IDR.
- Alles Weitere (Threading, Fehlerfälle) in
  [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md).

## Sicherheit

- **Unverschlüsselt (v1-Default).** Bildschirminhalt, Eingaben und PIN sind im Klartext
  lesbar. Nur im vertrauten LAN/Loopback nutzen, **kein Port-Forwarding**.
- **Protokoll v2 (Default, `--no-proto-v2` schaltet ab)**: Noise-IK-verschlüsseltes
  TCP + UDP (PSR2/PSA2, Replay-Schutz). Host-Key wird persistiert
  (`%APPDATA%\ParsRust\host.key`, Fingerprint im Host-Log), der Client lernt
  den Host per TOFU/`known_hosts` oder pinnt ihn mit `--host-key`.
  Nachweis: `scripts/test-secure-loopback.ps1`. Der Default bleibt v1, bis
  die Umstellung als eigener Schritt freigegeben wird.
- Die 6-stellige PIN (~20 Bit) ist ein Pairing-Code, kein Passwort.
  Schutz: 5 Fehlversuche → PIN-Sperre für 60 s (`--pin-lockout-secs`, auch die
korrekte PIN wird dann abgelehnt), danach rotiert die PIN; der Client pinnt
die UDP-Quelle auf die IP des TCP-Handshakes. Der Operator-Prompt am Host ist
  die eigentliche Autorisierung. Nach jeder Session rotiert die PIN.
- Session-ID im UDP-Header filtert Pakete fremder Sitzungen (Identifier,
  kein MAC — ein Angreifer im Pfad kann weiterhin injizieren; echte
  Sicherheit erfordert TLS/DTLS, siehe Issues).
- Empfänger validieren alle Längen/Counts vor der Allokation
  (max. 4 MiB/Frame, max. 8 Partial-Frames, max. 64 KiB Control-Zeile).
- Logs enthalten **nie** den PIN-Wert oder das Session-Token.
- Windows: Input-Injektion in **elevierte** Apps schlägt wegen UIPI fehl,
  wenn der Host nicht als Admin läuft. Capture/Eingabe brauchen eine
  interaktive Desktop-Sitzung (kein Session-0-Dienst).

## Bekannte Grenzen (v1)

- Cursor wird nicht im Videostream sichtbar (DXGI ohne Cursor) — der lokale
  Zeiger des Client-Fensters ist das Feedback.
- Maus-Bewegungen laufen über TCP (einfach, zuverlässig); UDP-Move-Pakete
  sind als Issue geplant. Wheel-Vorzeichen/Key-Mapping sind US-Positionen.
- Keine Audio-Übertragung, kein Gamepad, ein Monitor, eine Session zur Zeit,
  keine Auflösungserkennung zur Laufzeit (bei Moduswechsel reconnecten).

## Entwicklung

Jeder gefundene Fehler bekommt einen **Regressionstest** in
`tests/regression.rs` (mit Kommentar, welcher Fehler es war), bevor er als
gefixt gilt — die Datei ist die Fehlerhistorie des Projekts. Beiträge:
Issues über die Templates in `.github/ISSUE_TEMPLATE/` öffnen.

## Lizenz

MIT — siehe [`LICENSE`](LICENSE).
