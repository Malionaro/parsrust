# ParsRust — Architektur & Protokoll

## Threading-Modell (std::threads, kein Tokio)

Tokio wurde bewusst vermieden: winit braucht den Main-Thread, DXGI/Enigo sind
blockierende Windows-APIs, und die Socket-Zahl ist winzig. Ein async-Rewrite
bleibt möglich, ist für v1 aber unnötige Komplexität.

**Host** (`src/host.rs`)
- Main/Accept-Loop: `TcpListener` (nonblocking gepollt, damit `--seconds`
  greift). Windows vererbt den Nonblocking-Modus an akzeptierte Sockets —
  deshalb wird jeder akzeptierte Stream explizit `set_nonblocking(false)`
  gesetzt (Regressionstest: `host_accepted_socket_is_blocking_not_wouldblock`).
- Session-Thread (pro Verbindung, max. eine aktiv): Handshake, Operator-Prompt,
  TCP-Reader → `HostInput` (enigo, besitzt den Handle exklusiv).
- Send-Thread: erstellt die Capture-Quelle **in sich selbst**
  (xcap `Monitor` ist `!Send` und darf keine Thread-Grenze überschreiten),
  meldet Maße per Channel an den Session-Thread (für `Welcome`), wartet auf
  das Start-Signal und taktet dann Capture → Encode → Fragmentierung → UDP
  mit Burst-Pacing (max. 64 Pakete/ms).

**Client** (`src/client.rs`, `src/display.rs`)
- Main-Thread: zuerst `EventLoop` erzeugen (damit der Decode-Thread per
  `EventLoopProxy` wecken kann), Handshake, dann winit-Loop.
- UDP-Thread: Receive → Reassemble → Decode → Latest-Slot
  (`Arc<Mutex<Option<RawFrame>>>`, immer nur neuestes Frame) + Proxy-Event.
  Keyframe-Requests, wenn >1 s kein Frame fertig wurde (Throttle 500 ms).
- TCP-Reader-Thread: Host-Stats + Disconnect-Erkennung. **Ein** `MsgReader`
  für Welcome und Reader-Thread — ein zweiter `BufReader` könnte gepufferte
  Bytes verschlucken.
- Display (Main): `FrameReady` → neuestes Frame holen → Redraw. Sidebar-Klicks
  werden lokal konsumiert (Todo togglen) und nie als Remote-Maus gesendet.

## Encoder-Backends (`src/codec.rs`)

`VideoEncoder` dispatcht auf zwei Backends (Host `--encoder`, Default `auto`):
- **openh264 (Software)**: ScreenContent-Preset, RGBA→YUV420 intern,
  IDR-Periode = 2 s, Bitratewechsel = Rebuild (nächstes Frame IDR).
- **NVENC (Windows/x86_64, `rusty_nvenc =0.7.0` gepinnt)**: CPU-NV12-Upload
  (eigene BT.601-Konvertierung), Preset P3 + UltraLowLatency, CBR mit
  VBV = 1 Frame (keine Größenspitzen), `INFINITE_GOP` + explizite IDR-Forces
  (SPS/PPS im IDR — der Client braucht sie fürs Keyframe-Gate), `output_delay=0`
  (Paket im selben `encode()`-Call), Bitrate per `reconfigure` ohne Rebuild/IDR.
  Init-Fehler → Fallback Software (auto) bzw. harter Fehler (explizit `nvenc`).
  Hardware-Test ist `#[ignore]` (GTX 1660 im Repo-PC, `scripts/test-nvenc.ps1`).
  Solo-Loopback bei 15 % Verlust ist mit 35-KB-NVENC-Frames härter als mit
  Software-Frames (FEC-Gruppen) — Akzeptanzpfad für Verlust bleibt Software.

## Capture-Backends (`src/capture.rs`)

- **scrap (Default `auto`, Windows)**: persistente DXGI-Duplication.
  `frame()` liefert `WouldBlock`, wenn sich nichts geändert hat → Host sendet
  nichts (Stillstand = fast keine CPU, nur der 30/60-fps-Pacing-Schlaf).
  BGRA-Frames werden mit Stride-Repacking **direkt auf die Zielgröße gesampelt**
  (kein 4K-Zwischenbild, kein Triangle-Resize). Bei Access-Lost
  (Moduswechsel/Sperrbildschirm) wird der Capturer neu erstellt statt zu sterben.
  Forced-Keyframes (Paketverlust) encodieren das gecachte letzte Frame neu.
- **xcap**: Polling (`capture_image()` pro Tick, immer ein Frame) — Fallback
  und `--capture xcap`. Downscales laufen über Nearest (Streaming-schonend).
- Nachweis: `scripts/test-scrap-idle.ps1` — gleicher Desktop, gleiche Session:
  scrap sendet nur Änderungen (hier 48 Frames/6 s bei animiertem Desktop),
  xcap pollt voll (95 Frames), CPU 8,3 % vs. 36,2 % eines Kerns (s. Issue #5).

## Protokoll v2 (Noise-IK, opt-in `--proto-v2`)

- **Modus-Byte** als erstes TCP-Byte: `I` = IK-Session, `X` = XX-TOFU-Probe
  (liefert nur den Host-Public-Key, kein Busy, kein PIN), `{` = v1-JSON.
  Der Host peeked nur 500 ms (Accept-Loop darf nie blockieren); der Client
  probt *vor* seinem Haupt-Connect, sonst blockiert der Peek.
- **Handshake**: IK (`Noise_IK_25519_ChaChaPoly_SHA256`, Prologue
  `parsrust-noise-v2`), Nachrichten längenpräfixiert (u16 BE). Danach ist
  jeder TCP-Frame `[u16 BE ct-Länge][u64 BE seq][ct]` (AAD leer); das
  Hello-JSON (mit `version: 2`) ist der erste geschützte Frame — die PIN
  wird nie vor der Host-Authentifizierung gesendet.
- **UDP v2**: Magic `PSR2`/`PSA2`, 40-Byte-Header (v1-Felder + u64-seq),
  Plain-Fragmente 1176 B (Datagramm 1232 B wie v1), AAD = Header.
  **Ein** Sende-Sequenzraum pro Richtung über TCP+UDP (nonce-Eindeutigkeit!),
  Empfang über ein gleitendes Replay-Fenster (256) statt strikter Zählung,
  weil TCP- und UDP-Seqs sich mischen. AEAD-/Replay-Fehler droppen nur das
  Paket (Zähler), nie die Session.
- **Schlüssel**: Host-Keypair persistiert (`%APPDATA%\ParsRust\host.key`,
  64 B priv‖pub, nie still regenerieren), Fingerprint = SHA256 über Pubkey
  (wird im Host-Log gedruckt). Client: `--host-key` (pinnt) > `known_hosts`
  (TOFU-Store, atomar) > XX-Probe mit Prompt/`--expect-fingerprint`/`--accept-host-key`.
- **Fallstricke**: Nagle vs. delayed ACK (Probe-Handshake hing 5 s) →
  `TCP_NODELAY` auf Probe-/Accept-Sockets + ein zusammenhängender Write
  fürs Längen-Framing. Default bleibt v1; `--allow-cleartext-v1` (Host)
  akzeptiert zusätzlich v1-Clients auf derselben Listening-Socket.

## Protokoll v1

### TCP-Control (JSON-Lines, eine Nachricht pro Zeile, max. 64 KiB)

| Richtung | `type` | Felder |
|---|---|---|
| C→H | `hello` | `pin`, `udp_port`, `fps`, `bitrate_mbps` |
| H→C | `welcome` | `session`, `session_id`, `width`, `height`, `fps` |
| H→C | `reject` | `message` |
| C→H | `input` | `event` (s. u.) |
| C→H | `request_keyframe` | — |
| H→C | `stats` | `fps`, `frames_sent`, `bytes_sent` |

`read_msg_result` unterscheidet EOF (`Ok(None)`) von Parse-/Längenfehlern
(`Err(InvalidData)`) — ein Abbruch ist kein Protokollfehler und umgekehrt.
`WouldBlock`/`TimedOut` gelten nie als Disconnect (beide Reader-Loops).

### Input-Events (`{"kind": ...}`)

`mouse_move{x,y}` (0..1 normalisiert), `mouse_button{button,pressed,x,y}`,
`mouse_relative{dx,dy}` (rohe Pixel-Deltas, FPS-Modus) + `mouse_button_rel`
(Buttons ohne Koordinaten/Warp),
`mouse_wheel{dx,dy}` (winit: dy>0 = hoch; enigo scrollt positiv = runter →
Vorzeichen wird invertiert), `key{key,pressed}` (physische Position,
US-Layout), `mouse_leave`, `release_all`. Host→Client kommt zusätzlich `cursor{visible,shape}`
(Custom-RGBA als Base64 mit FNV-ID oder Icon-Name; der Host-Sampler pollt
`GetCursorInfo`/`DrawIconEx` alle 50 ms und sendet nur bei Änderung — DXGI
liefert selbst keinen Cursor). Der Host trackt gedrückte
Tasten/Buttons und released alles bei `release_all`, `mouse_leave`
(nur Buttons) und TCP-Ende — keine hängenden Tasten.

### UDP-Video (32-Byte-Header, little-endian)

| Offset | Feld |
|---|---|
| 0..4 | Magic `PSR1` (0x50535231) |
| 4..8 | `frame_id` u32 (Session-weit monoton) |
| 8..16 | `timestamp_ms` u64 (Host-monoton, nur zur Anzeige/Statistik) |
| 16..18 | `frag_idx` u16 |
| 18..20 | `frag_count` u16 |
| 20..22 / 22..24 | `width` / `height` u16 |
| 24 | Flags (Bit 0 = Keyframe/IDR) |
| 26..28 | `payload_len` u16 (≤ 1200) |
| 28..32 | `session_id` u32 |

Payload: Annex-B-Access-Unit (openh264 `to_vec()`, inkl. SPS/PPS im IDR).

### Audio (UDP, Magic `PSA1`, gleicher Socket wie Video)

32-Byte-LE-Header (Magic, seq, timestamp_ms, sample_rate, samples_per_channel,
channels, payload_len, session_id) + ein Opus-Paket (≤1200 Byte, 48 kHz Stereo,
960 Samples = 20 ms). Audio wird **nie fragmentiert** — Verlust = Frame wird
übersprungen (Opus-Concealment), nie gewartet.

- Host-Audio-Thread (`src/audio.rs`): Quelle ist WASAPI-Loopback auf dem
  Default-Render-Gerät (Client als `Direction::Capture` initialisiert =
  `AUDCLNT_STREAMFLAGS_LOOPBACK`; `Render` wäre ein normaler Render-Stream und
  `GetService(IAudioCaptureClient)` scheiterte mit `0x88890003` — Regressionstest).
  `wait_for_event` erwartet **Millisekunden**. Liefert das Endpoint nichts
  (nichts spielt), sendet der Host nach 100 ms Stille-Frames als Keepalive.
  Mit `--test-pattern` kommt stattdessen ein 440-Hz-Testton (RMS 0,354) für
  deterministische E2E-Tests.
- Client: Demux per Magic im UDP-Thread. Headless: dekodieren + RMS messen +
  A/V-Offset = |audio_ts − letzte_video_ts| nur gegen frische Video-Frames
  (<500 ms alt). GUI: WASAPI-Render-Thread spielt aus einer Queue (Cap ~2 s,
  Ältestes wird verworfen). Auf demselben PC (Loopback-Demo) daher
  `--no-audio` am Client, sonst Feedbackschleife.
- Negotiation: `Hello.audio` / `Welcome.audio` (beide Seiten müssen zustimmen).

### Adaptive Bitrate + FEC (Issue #6)

- **FEC**: `fragment()` sendet pro 10 Datenfragmenten ein XOR-Parity-Paket
  (Flag `0x02`, Payload = [orig. Länge des letzten Fragments u16][XOR] ≤ 1202 B).
  Der Reassembler speichert Parity pro Gruppe und rekonstruiert exakt **einen**
  fehlenden Fragment-Index (auch wenn Parity vor den Daten ankommt oder das
  letzte Datenfragment erst danach eintrifft). Overhead ≈ 10 %.
- **Feedback-Loop**: Client sendet ~1×/s `Feedback{frames_completed,
  frames_dropped, keyframe_requests, decode_errors}` (Zähler, keine Raten).
  Der Host-`BitrateController` vergleicht Fenster-Deltas: Verlust > 5 % oder
  Decoder-Fehler → −20 % (Cooldown 2 s); Verlust < 1 % an 3 Fenstern in Folge
  → +15 %; 1–5 % = Totzone (Hysterese). Clamp 500 kbit/s … Startwert.
  Der Send-Thread übernimmt Zielwerte per `AtomicU64` (`VideoEncoder::set_bitrate`
  baut den Encoder neu; erstes Frame danach ist IDR).
- **Testbarkeit**: `client --simulate-loss <pct>` verwirft deterministisch
  (LCG) so viele Video-Pakete auf dem Empfangsweg. `scripts/test-loss-recovery.ps1`
  beweist: 15 % Verlust → Frames kommen weiter an, Host-Log zeigt die
  Bitrate-Schritte (10000 → 8000 → 6400 → 5120 kbit/s).

### Reassembler-Regeln (`protocol::Reassembler`, pure Logik, unit-getestet)

- Validierung **vor** Allokation: Magic, Längen, `frag_count ≤ 3496`,
  max. 8 Partial-Frames gleichzeitig, Session-ID muss passen.
- >500 ms alte Partials werden verworfen.
- **Keyframe-Gate**: Nach jedem Verlust (oder zu Beginn) werden Nicht-IDR-Pakete
  verworfen, bis ein IDR vollständig ankommt — P-Frames ohne Referenz würden
  sonst Müll zeigen. Der Host forciert IDRs periodisch (alle ~2 s) und auf
  `request_keyframe` hin.
- Frames, die älter als das neueste fertige sind, werden ignoriert.

## Fehlerpolitik

1. **Jeder gefundene Fehler wird ein Regressionstest** in
   `tests/regression.rs` mit Kommentar („Error: …“), bevor er als gefixt gilt.
   Die Datei ist die nachvollziehbare Fehlerhistorie (z. B. der
   Nonblocking-Socket, der Encoder-Resize, das Keyframe-Gate).
2. `parsrust selftest` muss immer `SELFTEST OK` liefern;
   `scripts/test-loopback.ps1` muss ein nicht-schwarzes PNG prüfen.
3. Caps gegen jeden untrusted Input (siehe README „Sicherheit“); keine
   Allokation aus ungeprüften Längenangaben.

## Bekannte Windows-Eigenheiten

- Akzeptierte Sockets erben den Nonblocking-Modus des Listeners (s. o.).
- DPI-Virtualisierung: Host setzt Per-Monitor-Awareness (`enigo`), sonst
  liegen Capture-Auflösung und SendInput-Koordinaten bei 125/150 % auseinander.
- DXGI-Duplication liefert **keinen Cursor** und schlägt auf dem
  Secure Desktop (UAC/Lock) fehl — `capture_image`-Fehler werden geloggt und
  als „kein Frame“ übersprungen statt die Session zu killen.
- Input in Admin-Fenster braucht einen Admin-Host (UIPI).
