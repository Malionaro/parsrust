//! Noise-Protokoll (Issue #2): Phase-0-Spike (In-Memory-IK-Handshake +
//! `encrypt_frame`/`decrypt_frame`) plus Phase-1-Transport-Schicht
//! (`SecureIo`/`ControlStream` über TCP, Handshake-Etablierung, XX-Probe
//! für den Host-Public-Key, Host-Key-Persistenz, known_hosts-TOFU).
//! Die Verdrahtung in host/client erfolgt separat; dieses Modul bleibt
//! ohne GUI-/Anwendungs-Abhängigkeiten.
//!
//! Design: `Noise_IK_25519_ChaChaPoly_SHA256` (snow 0.10), Client =
//! Initiator, Host = Responder, Prologue `b"parsrust-noise-v2"`.
//! Der Host besitzt ein langlebiges Static-Keypair (TOFU/Fingerprint
//! via known_hosts); der Client erzeugt pro Verbindung ein frisches
//! ephemeres Static-Keypair für den IK-Handshake. Die XX-Probe
//! (`probe_host_pubkey`/`handle_probe`, Modus-Byte `b'X'`) dient dazu,
//! den Host-Public-Key vor der eigentlichen IK-Verbindung zu holen.
//!
//! Transport ist `StatelessTransportState`: Der Nonce wird von aussen
//! (UDP-Sequenznummer) gesetzt, `aad` bindet Header-Felder (z. B. PSR2)
//! an das Tag. Replay-Schutz / Fenster ist Verdrahtungs-Sache (Phase 2).
//! Für TCP (Phase 1) ist `aad` leer und die Sequenznummer die
//! verbindungslokale Frame-Zählung in `SecureIo`.
//!
//! TCP-Frame-Format (`SecureIo`): `[u16 BE ct-Länge][u64 BE seq][ct]`
//! mit `ct = plain + 16-Byte-Tag`. Die Längenangabe ist die
//! Ciphertext-Länge; Frames mit `ct-Länge > 65535-16` werden abgelehnt
//! (maximale Plain-Länge damit 65503 Byte).

use anyhow::Context;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Domain-Trenner im Handshake-Hash (muss auf beiden Seiten gleich sein).
pub const NOISE_PROLOGUE: &[u8] = b"parsrust-noise-v2";

/// Noise-Muster: IK (Initiator kennt Host-Static-Key voraus), X25519,
/// ChaCha20-Poly1305, SHA-256.
pub const NOISE_PATTERN: &str = "Noise_IK_25519_ChaChaPoly_SHA256";

/// Puffergrösse für Handshake-Nachrichten. snow exportiert `MAXMSGLEN`
/// (65535) nicht öffentlich (`mod constants` ist privat), IK-Nachrichten
/// sind < 128 Byte — 2048 als Fallback genügt mit Abstand.
pub const HANDSHAKE_BUF_LEN: usize = 2048;

/// Auth-Tag-Länge von ChaCha20-Poly1305 (16 Byte, wie in snow intern).
const TAG_LEN: usize = 16;

fn params() -> anyhow::Result<snow::params::NoiseParams> {
    // snow 0.10: `Builder::new` nimmt ein `NoiseParams`, kein `&str`.
    Ok(NOISE_PATTERN.parse()?)
}

/// Langlebiges Host-Keypair erzeugen: `(private, public)`, je 32 Byte.
pub fn generate_host_keypair() -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
    let keypair = snow::Builder::new(params()?).generate_keypair()?;
    Ok((keypair.private, keypair.public))
}

/// OpenSSH-artiger Fingerprint: SHA-256 über den Roh-Public-Key als
/// `SHA256:AB:CD:...` (Doppelpunkt-Hex, Grossbuchstaben, 102 Zeichen bei
/// 32-Byte-Keys).
pub fn fingerprint_sha256(pubkey: &[u8]) -> String {
    let digest = Sha256::digest(pubkey);
    let mut out = String::with_capacity(7 + digest.len() * 3);
    out.push_str("SHA256:");
    for (i, byte) in digest.iter().enumerate() {
        if i > 0 {
            out.push(':');
        }
        out.push_str(&format!("{byte:02X}"));
    }
    out
}

/// Initiator-Seite (Client) Schritt 1: frisches ephemeres Static-Keypair
/// pro Verbindung, Handshake-Nachricht 1 (`e, es, s, ss`, Payload leer)
/// an den Responder schicken. `host_pub` ist der gepinnte Host-Key.
pub fn initiator_handshake(host_pub: &[u8]) -> anyhow::Result<(snow::HandshakeState, Vec<u8>)> {
    let builder = snow::Builder::new(params()?);
    let ephemeral = builder.generate_keypair()?;
    let mut hs = builder
        .local_private_key(&ephemeral.private)?
        .remote_public_key(host_pub)?
        .prologue(NOISE_PROLOGUE)?
        .build_initiator()?;
    let mut msg = vec![0u8; HANDSHAKE_BUF_LEN];
    let len = hs.write_message(b"", &mut msg)?;
    msg.truncate(len);
    Ok((hs, msg))
}

/// Responder-Seite (Host) Schritt 1: Nachricht 1 lesen (Payload leer),
/// Nachricht 2 (`e, ee, se`) erzeugen.
pub fn responder_handshake(host_priv: &[u8], msg1: &[u8]) -> anyhow::Result<(snow::HandshakeState, Vec<u8>)> {
    let mut hs = snow::Builder::new(params()?)
        .local_private_key(host_priv)?
        .prologue(NOISE_PROLOGUE)?
        .build_responder()?;
    let mut payload = vec![0u8; HANDSHAKE_BUF_LEN];
    hs.read_message(msg1, &mut payload)?;
    let mut msg2 = vec![0u8; HANDSHAKE_BUF_LEN];
    let len = hs.write_message(b"", &mut msg2)?;
    msg2.truncate(len);
    Ok((hs, msg2))
}

/// Initiator-Seite Schritt 2: Nachricht 2 lesen, in den (stateless)
/// Transport-Modus wechseln. Schlägt fehl, wenn `msg2` nicht zum
/// erwarteten Host-Key / Handshake passt.
pub fn initiator_finish(
    mut hs: snow::HandshakeState,
    msg2: &[u8],
) -> anyhow::Result<snow::StatelessTransportState> {
    let mut payload = vec![0u8; HANDSHAKE_BUF_LEN];
    hs.read_message(msg2, &mut payload)?;
    Ok(hs.into_stateless_transport_mode()?)
}

/// Responder-Seite Schritt 2: in den Transport-Modus wechseln.
///
/// Abweichung vom ursprünglichen Plan: snow gibt hier kein
/// `StatelessTransportState` direkt zurück, sondern
/// `Result<StatelessTransportState, snow::Error>` (Fehler, wenn der
/// Handshake nicht fertig ist) — wir reichen das als `anyhow::Result`
/// durch, statt zu unwrap-paniken.
pub fn responder_finish(hs: snow::HandshakeState) -> anyhow::Result<snow::StatelessTransportState> {
    Ok(hs.into_stateless_transport_mode()?)
}

/// Einen Frame verschlüsseln. `seq` ist der Nonce (= UDP-Sequenznummer
/// der Verbindung, in Phase 2), `aad` werden in den Auth-Tag gemischt
/// (z. B. PSR2-Header). Ergebnis: `plain.len() + 16` (Tag am Ende).
pub fn encrypt_frame(
    state: &snow::StatelessTransportState,
    seq: u64,
    aad: &[u8],
    plain: &[u8],
) -> anyhow::Result<Vec<u8>> {
    let mut buf = vec![0u8; plain.len() + TAG_LEN];
    let len = state.write_message_with_additional_data(seq, aad, plain, &mut buf)?;
    buf.truncate(len);
    Ok(buf)
}

/// Einen Frame entschlüsseln; Fehler bei falschem `seq`, falschem `aad`
/// oder manipuliertem Ciphertext.
pub fn decrypt_frame(
    state: &snow::StatelessTransportState,
    seq: u64,
    aad: &[u8],
    cipher: &[u8],
) -> anyhow::Result<Vec<u8>> {
    let mut buf = vec![0u8; cipher.len()];
    let len = state.read_message_with_additional_data(seq, aad, cipher, &mut buf)?;
    buf.truncate(len);
    Ok(buf)
}

// ---------------------------------------------------------------------------
// Phase 1: Transport-Schicht über TCP (SecureIo / ControlStream)
// ---------------------------------------------------------------------------

/// Maximale Ciphertext-Länge eines `SecureIo`-Frames. Die Vorgabe
/// lehnt `len > 65535-16` ab; `len` ist hier die Ciphertext-Länge
/// (`plain + TAG_LEN`), die maximale Plain-Länge also 65503 Byte.
const MAX_CT_LEN: usize = 65535 - TAG_LEN;

/// XX-Muster für die Host-Key-Probe (Modus-Byte `b'X'`): Beide Seiten
/// authentisieren sich mit statischen Keys, der Client lernt den
/// Host-Key aus `msg2` (`get_remote_static`).
const PROBE_PATTERN: &str = "Noise_XX_25519_ChaChaPoly_SHA256";

fn probe_params() -> anyhow::Result<snow::params::NoiseParams> {
    Ok(PROBE_PATTERN.parse()?)
}

/// Eine Ende-zu-Ende-verschlüsselte TCP-Verbindungsseite (Phase 1).
///
/// `Write` sendet jeden `write(buf)`-Aufruf als genau einen Frame
/// `[u16 BE ct-Länge][u64 BE seq][ct]` (`aad` leer) und liefert
/// `Ok(buf.len())`. `Read` puffert entpackende Plaintext-Frames in
/// `plain_buf` und bedient `buf` daraus; ein sauberes EOF am
/// Frame-Anfang ergibt `Ok(0)`, ein `seq` ungleich dem erwarteten
/// Zähler oder ein Decrypt-Fehler `InvalidData`.
/// Sliding replay window for one direction's shared sequence space:
/// TCP frames and UDP packets draw seqs from the SAME counter per
/// direction, so the receiver must tolerate gaps (UDP consumed seqs
/// between TCP frames) and out-of-order UDP delivery within 256.
#[derive(Debug)]
pub struct ReplayWindow {
    max: Option<u64>,
    seen: [bool; 256],
}

impl Default for ReplayWindow {
    fn default() -> Self {
        Self { max: None, seen: [false; 256] }
    }
}

impl ReplayWindow {
    pub fn new() -> Self {
        Self::default()
    }

    /// True wenn `seq` frisch ist (wird dann markiert), sonst Replay/zu alt.
    pub fn accept(&mut self, seq: u64) -> bool {
        match self.max {
            None => {
                self.max = Some(seq);
                self.seen = [false; 256];
                self.seen[0] = true;
                true
            }
            Some(m) if seq > m => {
                let shift = (seq - m) as usize;
                if shift >= 256 {
                    self.seen = [false; 256];
                } else {
                    self.seen.copy_within(0..256 - shift, shift);
                    for slot in &mut self.seen[..shift] {
                        *slot = false;
                    }
                }
                self.max = Some(seq);
                self.seen[0] = true;
                true
            }
            Some(m) => {
                let d = (m - seq) as usize;
                if d >= 256 || self.seen[d] {
                    false
                } else {
                    self.seen[d] = true;
                    true
                }
            }
        }
    }
}

pub struct SecureIo {
    stream: TcpStream,
    state: Arc<snow::StatelessTransportState>,
    send_seq: Arc<AtomicU64>,
    recv_window: Arc<Mutex<ReplayWindow>>,
    plain_buf: VecDeque<u8>,
}

impl SecureIo {
    /// Aus `plain_buf` (falls gefüllt) oder dem nächsten Frame lesen.
    fn read_frame(&mut self) -> io::Result<bool> {
        // Gibt `true` zurück, wenn ein Frame entschlüsselt und in
        // `plain_buf` gelegt wurde; `false` bei sauberem EOF direkt
        // am Frame-Anfang (noch kein Längen-Byte gelesen).
        let mut len_bytes = [0u8; 2];
        let mut read_so_far = 0usize;
        while read_so_far < len_bytes.len() {
            match self.stream.read(&mut len_bytes[read_so_far..]) {
                Ok(0) => {
                    if read_so_far == 0 {
                        return Ok(false);
                    }
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "TCP-Frame: EOF mitten in der Längenangabe",
                    ));
                }
                Ok(n) => read_so_far += n,
                Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        let ct_len = u16::from_be_bytes(len_bytes) as usize;
        if ct_len > MAX_CT_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("TCP-Frame: Ciphertext-Länge {ct_len} > {MAX_CT_LEN}"),
            ));
        }
        if ct_len < TAG_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("TCP-Frame: Ciphertext-Länge {ct_len} < Tag-Länge {TAG_LEN}"),
            ));
        }
        let mut seq_bytes = [0u8; 8];
        self.stream.read_exact(&mut seq_bytes)?;
        let seq = u64::from_be_bytes(seq_bytes);
        let mut ct = vec![0u8; ct_len];
        self.stream.read_exact(&mut ct)?;
        let plain = decrypt_frame(&self.state, seq, b"", &ct).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("TCP-Frame: Entschlüsselung fehlgeschlagen (seq {seq}): {e}"),
            )
        })?;
        {
            // Shared with the UDP receiver: gaps are legal (UDP consumed
            // seqs), replays/ancient seqs are not.
            let mut w = self.recv_window.lock().unwrap();
            if !w.accept(seq) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("TCP-Frame: Replay/out-of-window seq {seq}"),
                ));
            }
        }
        self.plain_buf.extend(plain);
        Ok(true)
    }
}

impl Read for SecureIo {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if !self.plain_buf.is_empty() {
                let n = buf.len().min(self.plain_buf.len());
                for slot in buf.iter_mut().take(n) {
                    *slot = self.plain_buf.pop_front().expect("plain_buf-geprüft");
                }
                return Ok(n);
            }
            // Leerer Plaintext (0-Byte-Frame) darf kein falsches EOF
            // sein: Schleife liest dann den nächsten Frame.
            if !self.read_frame()? {
                return Ok(0);
            }
        }
    }
}

impl Write for SecureIo {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() + TAG_LEN > MAX_CT_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "TCP-Frame: Nachricht von {} Byte überschreitet das Maximum von {} Byte (plain)",
                    buf.len(),
                    MAX_CT_LEN - TAG_LEN
                ),
            ));
        }
        let seq = self.send_seq.fetch_add(1, Ordering::SeqCst);
        let ct = encrypt_frame(&self.state, seq, b"", buf).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("TCP-Frame: Verschlüsselung fehlgeschlagen (seq {seq}): {e}"),
            )
        })?;
        let mut frame = Vec::with_capacity(2 + 8 + ct.len());
        frame.extend_from_slice(&(ct.len() as u16).to_be_bytes());
        frame.extend_from_slice(&seq.to_be_bytes());
        frame.extend_from_slice(&ct);
        self.stream.write_all(&frame)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

/// Ein Kontroll-Kanal (TCP) — entweder unverschlüsselt (`Plain`,
/// Phase-Altlast/`--proto-v1`) oder Noise-verschlüsselt (`Secure`).
pub enum ControlStream {
    Plain(TcpStream),
    Secure(SecureIo),
}

impl ControlStream {
    /// Unverschlüsselter Kontroll-Kanal.
    pub fn plain(s: TcpStream) -> Self {
        ControlStream::Plain(s)
    }

    /// Socket duplizieren wie `TcpStream::try_clone`: Bei `Secure`
    /// werden der Transport-State und die Sequenz-Zähler per `Arc`
    /// geteilt, nur der Plaintext-Puffer startet frisch leer (der
    /// Clone darf daher erst eingesetzt werden, wenn der Ausgelesene
    /// keine gepufferten Bytes mehr enthält).
    pub fn try_clone(&self) -> std::io::Result<ControlStream> {
        match self {
            ControlStream::Plain(stream) => Ok(ControlStream::Plain(stream.try_clone()?)),
            ControlStream::Secure(sio) => Ok(ControlStream::Secure(SecureIo {
                stream: sio.stream.try_clone()?,
                state: Arc::clone(&sio.state),
                send_seq: Arc::clone(&sio.send_seq),
                recv_window: Arc::clone(&sio.recv_window),
                plain_buf: VecDeque::new(),
            })),
        }
    }

    /// An das innere `TcpStream` delegiert.
    pub fn set_nodelay(&self, b: bool) -> std::io::Result<()> {
        match self {
            ControlStream::Plain(stream) => stream.set_nodelay(b),
            ControlStream::Secure(sio) => sio.stream.set_nodelay(b),
        }
    }

    /// UDP-Phase-2-Zugriff: geteilte Transport-Arcs (State + Sende-Sequenz
    /// + Replay-Fenster) für UDP-Sender/Empfänger auf demselben Kanal.
    /// `None` bei Plain. Die Sende-Sequenz ist mit dem TCP-Writer geteilt,
    /// damit Nonces über TCP+UDP nie kollidieren.
    pub fn transport_arcs(
        &self,
    ) -> Option<(
        Arc<snow::StatelessTransportState>,
        Arc<AtomicU64>,
        Arc<Mutex<ReplayWindow>>,
    )> {
        match self {
            ControlStream::Plain(_) => None,
            ControlStream::Secure(sio) => Some((
                Arc::clone(&sio.state),
                Arc::clone(&sio.send_seq),
                Arc::clone(&sio.recv_window),
            )),
        }
    }

    /// An das innere `TcpStream` delegiert.
    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> std::io::Result<()> {
        match self {
            ControlStream::Plain(stream) => stream.set_read_timeout(timeout),
            ControlStream::Secure(sio) => sio.stream.set_read_timeout(timeout),
        }
    }
}

impl Read for ControlStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            ControlStream::Plain(stream) => stream.read(buf),
            ControlStream::Secure(sio) => sio.read(buf),
        }
    }
}

impl Write for ControlStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            ControlStream::Plain(stream) => stream.write(buf),
            ControlStream::Secure(sio) => sio.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            ControlStream::Plain(stream) => stream.flush(),
            ControlStream::Secure(sio) => sio.flush(),
        }
    }
}

/// Aus einem etablierten Transport-State ein (Writer, Reader)-Paar
/// bauen: zwei `TcpStream`-Clones, State und beide Sequenz-Zähler
/// als geteilte `Arc`s.
fn secure_pair(
    stream: TcpStream,
    state: snow::StatelessTransportState,
) -> anyhow::Result<(ControlStream, ControlStream)> {
    let state = Arc::new(state);
    let send_seq = Arc::new(AtomicU64::new(0));
    let recv_window = Arc::new(Mutex::new(ReplayWindow::default()));
    let writer_stream = stream
        .try_clone()
        .context("TcpStream::try_clone für Secure-Writer fehlgeschlagen")?;
    let writer = ControlStream::Secure(SecureIo {
        stream: writer_stream,
        state: Arc::clone(&state),
        send_seq: Arc::clone(&send_seq),
        recv_window: Arc::clone(&recv_window),
        plain_buf: VecDeque::new(),
    });
    let reader = ControlStream::Secure(SecureIo {
        stream,
        state,
        send_seq,
        recv_window,
        plain_buf: VecDeque::new(),
    });
    Ok((writer, reader))
}

// ---------------------------------------------------------------------------
// Längen-präfixiertes Framing (Handshake-Nachrichten)
// ---------------------------------------------------------------------------

/// `[u16 BE len][msg]` schreiben. `msg` darf höchstens 65535 Byte lang sein.
pub fn write_len_prefixed(stream: &mut TcpStream, msg: &[u8]) -> anyhow::Result<()> {
    anyhow::ensure!(
        msg.len() <= u16::MAX as usize,
        "len-prefixed Nachricht zu lang: {} Byte > 65535",
        msg.len()
    );
    // Single write: two small writes would stall on Nagle vs. the peer's
    // delayed ACK (observed 5 s probe timeout on loopback).
    let mut framed = Vec::with_capacity(2 + msg.len());
    framed.extend_from_slice(&(msg.len() as u16).to_be_bytes());
    framed.extend_from_slice(msg);
    stream
        .write_all(&framed)
        .context("len-prefixed Nachricht schreiben fehlgeschlagen")?;
    Ok(())
}

/// `[u16 BE len][msg]` lesen; `len > cap` ist ein Fehler.
pub fn read_len_prefixed(stream: &mut TcpStream, cap: usize) -> anyhow::Result<Vec<u8>> {
    let mut len_bytes = [0u8; 2];
    stream
        .read_exact(&mut len_bytes)
        .context("len-prefix lesen fehlgeschlagen")?;
    let len = u16::from_be_bytes(len_bytes) as usize;
    if len_bytes == *b"{\"" {
        // Host sent a plaintext JSON line (e.g. Reject/busy) instead of a
        // Noise handshake message. Read the line and surface its message.
        let mut buf = len_bytes.to_vec();
        let mut b = [0u8; 1];
        while buf.len() < 512 {
            match stream.read(&mut b) {
                Ok(0) => break,
                Ok(_) => {
                    if b[0] == b'\n' {
                        break;
                    }
                    buf.push(b[0]);
                }
                Err(_) => break,
            }
        }
        let line = String::from_utf8_lossy(&buf).trim().to_string();
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
            if let Some(msg) = v.get("message").and_then(|m| m.as_str()) {
                anyhow::bail!("Host lehnt ab: {msg}");
            }
        }
        anyhow::bail!("Host hat Klartext statt Noise-Handshake gesendet: {line}");
    }
    anyhow::ensure!(
        len <= cap,
        "len-prefixed Nachricht zu gross: {len} Byte > Cap {cap}"
    );
    let mut msg = vec![0u8; len];
    stream
        .read_exact(&mut msg)
        .context("len-prefixed Nachricht lesen fehlgeschlagen")?;
    Ok(msg)
}

// ---------------------------------------------------------------------------
// Handshake-Etablierung (IK) und XX-Probe
// ---------------------------------------------------------------------------

/// Client-Seite (Initiator): Modus-Byte `b'I'` schreiben, IK-Handshake
/// führen und `(writer, reader)` als `ControlStream`s zurückgeben.
pub fn establish_client(stream: TcpStream, host_pub: &[u8]) -> anyhow::Result<(ControlStream, ControlStream)> {
    let mut stream = stream;
    stream
        .write_all(b"I")
        .context("Modus-Byte 'I' schreiben fehlgeschlagen")?;
    let (hs, msg1) = initiator_handshake(host_pub).context("Initiator-Handshake (Schritt 1) fehlgeschlagen")?;
    write_len_prefixed(&mut stream, &msg1).context("Handshake-Nachricht 1 schreiben fehlgeschlagen")?;
    let msg2 = read_len_prefixed(&mut stream, HANDSHAKE_BUF_LEN)
        .context("Handshake-Nachricht 2 lesen fehlgeschlagen (Host antwortet evtl. ohne v2 oder falscher Port/Relay)")?;
    let state = initiator_finish(hs, &msg2).context("Initiator-Handshake (Schritt 2) fehlgeschlagen")?;
    secure_pair(stream, state)
}

/// Host-Seite (Responder): Geht davon aus, dass das Modus-Byte `b'I'`
/// bereits vom Aufrufer konsumiert wurde. Führt den IK-Handshake aus
/// und gibt `(writer, reader)` zurück.
pub fn establish_responder(stream: TcpStream, host_priv: &[u8]) -> anyhow::Result<(ControlStream, ControlStream)> {
    let mut stream = stream;
    let msg1 = read_len_prefixed(&mut stream, HANDSHAKE_BUF_LEN)
        .context("Handshake-Nachricht 1 lesen fehlgeschlagen")?;
    let (hs, msg2) = responder_handshake(host_priv, &msg1).context("Responder-Handshake (Schritt 1) fehlgeschlagen")?;
    write_len_prefixed(&mut stream, &msg2).context("Handshake-Nachricht 2 schreiben fehlgeschlagen")?;
    let state = responder_finish(hs).context("Responder-Handshake (Schritt 2) fehlgeschlagen")?;
    secure_pair(stream, state)
}

/// Host-Key-Probe (Client): neuen TCP-Kanal zu `addr` öffnen, `b'X'`
/// schreiben und per XX-Handshake den Static-Public-Key des Hosts
/// (32 Byte) erfragen.
pub fn probe_host_pubkey(addr: SocketAddr, timeout: Duration) -> anyhow::Result<Vec<u8>> {
    let stream = TcpStream::connect_timeout(&addr, timeout)
        .with_context(|| format!("Probe: Verbindungsaufbau zu {addr} fehlgeschlagen"))?;
    stream
        .set_nodelay(true)
        .context("Probe: set_nodelay fehlgeschlagen")?;
    probe_host_pubkey_stream(stream, timeout)
}

/// Same XX probe over an already-connected stream (e.g. a relay-spliced
/// connection, where dialing the relay address directly would not reach
/// the host).
pub fn probe_host_pubkey_stream(mut stream: TcpStream, timeout: Duration) -> anyhow::Result<Vec<u8>> {
    stream
        .set_read_timeout(Some(timeout))
        .context("Probe: set_read_timeout fehlgeschlagen")?;
    stream
        .set_write_timeout(Some(timeout))
        .context("Probe: set_write_timeout fehlgeschlagen")?;
    stream
        .write_all(b"X")
        .context("Probe: Modus-Byte 'X' schreiben fehlgeschlagen")?;

    let builder = snow::Builder::new(probe_params().context("Probe: XX-Parameter ungültig")?);
    let ephemeral = builder
        .generate_keypair()
        .context("Probe: ephemeres Keypair erzeugen fehlgeschlagen")?;
    let mut hs = builder
        .local_private_key(&ephemeral.private)
        .context("Probe: lokaler Static-Key ungültig")?
        .prologue(NOISE_PROLOGUE)
        .context("Probe: Prologue setzen fehlgeschlagen")?
        .build_initiator()
        .context("Probe: build_initiator fehlgeschlagen")?;
    let mut msg1 = vec![0u8; HANDSHAKE_BUF_LEN];
    let len = hs
        .write_message(b"", &mut msg1)
        .context("Probe: XX-Nachricht 1 schreiben fehlgeschlagen")?;
    msg1.truncate(len);
    write_len_prefixed(&mut stream, &msg1).context("Probe: XX-Nachricht 1 senden fehlgeschlagen")?;

    let msg2 = read_len_prefixed(&mut stream, HANDSHAKE_BUF_LEN)
        .context("Probe: XX-Nachricht 2 lesen fehlgeschlagen")?;
    let mut payload = vec![0u8; HANDSHAKE_BUF_LEN];
    hs.read_message(&msg2, &mut payload)
        .context("Probe: XX-Nachricht 2 lesen (Handshake) fehlgeschlagen")?;
    let pubkey = hs
        .get_remote_static()
        .ok_or_else(|| anyhow::anyhow!("Probe: Host lieferte keinen Static-Public-Key (XX msg2)"))?
        .to_vec();
    anyhow::ensure!(
        pubkey.len() == 32,
        "Probe: Host-Public-Key hat {} Byte, erwartet werden 32",
        pubkey.len()
    );
    Ok(pubkey)
}

/// Host-Key-Probe (Host): Geht davon aus, dass `b'X'` bereits vom
/// Aufrufer konsumiert wurde. Führt den XX-Handshake bis zur
/// Antwort-Nachricht aus (kein Transport-Modus nötig).
pub fn handle_probe(conn: &mut TcpStream, host_priv: &[u8]) -> anyhow::Result<()> {
    let msg1 = read_len_prefixed(conn, HANDSHAKE_BUF_LEN)
        .context("Probe: XX-Nachricht 1 lesen fehlgeschlagen")?;
    let mut hs = snow::Builder::new(probe_params().context("Probe: XX-Parameter ungültig")?)
        .local_private_key(host_priv)
        .context("Probe: Host-Static-Key ungültig")?
        .prologue(NOISE_PROLOGUE)
        .context("Probe: Prologue setzen fehlgeschlagen")?
        .build_responder()
        .context("Probe: build_responder fehlgeschlagen")?;
    let mut payload = vec![0u8; HANDSHAKE_BUF_LEN];
    hs.read_message(&msg1, &mut payload)
        .context("Probe: XX-Nachricht 1 lesen (Handshake) fehlgeschlagen")?;
    let mut msg2 = vec![0u8; HANDSHAKE_BUF_LEN];
    let len = hs
        .write_message(b"", &mut msg2)
        .context("Probe: XX-Nachricht 2 schreiben fehlgeschlagen")?;
    msg2.truncate(len);
    write_len_prefixed(conn, &msg2).context("Probe: XX-Nachricht 2 senden fehlgeschlagen")?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Pfad-Auflösung (Muster wie `resolve_path` in `app::todo`)
// ---------------------------------------------------------------------------

/// Env > `%APPDATA%\ParsRust\<file>` (Windows) bzw.
/// `$XDG_CONFIG_HOME/parsrust/<file>` (sonst) > `./.parsrust/<file>`.
fn resolved_path(env_var: &str, filename: &str) -> PathBuf {
    if let Ok(p) = std::env::var(env_var) {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    #[cfg(windows)]
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.is_empty() {
            return PathBuf::from(appdata).join("ParsRust").join(filename);
        }
    }
    #[cfg(not(windows))]
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("parsrust").join(filename);
        }
    }
    PathBuf::from(".parsrust").join(filename)
}

// ---------------------------------------------------------------------------
// Langlebiger Host-Key
// ---------------------------------------------------------------------------

/// Pfad des langlebigen Host-Static-Keys (`PARSRUST_HOST_KEY` > Standardpfad).
pub fn host_key_path() -> PathBuf {
    resolved_path("PARSRUST_HOST_KEY", "host.key")
}

fn read_host_key_file(path: &Path) -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
    let bytes = fs::read(path).with_context(|| format!("Host-Key {} lesen fehlgeschlagen", path.display()))?;
    if bytes.len() != 64 {
        anyhow::bail!(
            "Host-Key-Datei {} hat {} Byte, erwartet werden 64 (32 priv + 32 pub) — Datei wird nicht überschrieben",
            path.display(),
            bytes.len()
        );
    }
    Ok((bytes[..32].to_vec(), bytes[32..].to_vec()))
}

fn load_or_create_host_key_at(path: &Path) -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
    match fs::read(path) {
        Ok(bytes) => {
            if bytes.len() != 64 {
                anyhow::bail!(
                    "Host-Key-Datei {} hat {} Byte, erwartet werden 64 (32 priv + 32 pub) — Datei wird nicht überschrieben",
                    path.display(),
                    bytes.len()
                );
            }
            return Ok((bytes[..32].to_vec(), bytes[32..].to_vec()));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(e).with_context(|| format!("Host-Key {} lesen fehlgeschlagen", path.display()));
        }
    }

    let (priv_key, pub_key) = generate_host_keypair().context("Host-Keypair erzeugen fehlgeschlagen")?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .with_context(|| format!("Host-Key-Verzeichnis {} anlegen fehlgeschlagen", parent.display()))?;
        }
    }
    let mut combined = Vec::with_capacity(64);
    combined.extend_from_slice(&priv_key);
    combined.extend_from_slice(&pub_key);
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => {
            file.write_all(&combined)
                .with_context(|| format!("Host-Key {} schreiben fehlgeschlagen", path.display()))?;
            Ok((priv_key, pub_key))
        }
        // Datei wurde parallel (z. B. von einem zweiten Prozess)
        // angelegt: deren Inhalt ist massgeblich, nie überschreiben.
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => read_host_key_file(path),
        Err(e) => Err(e).with_context(|| format!("Host-Key {} anlegen fehlgeschlagen", path.display())),
    }
}

/// `(priv, pub)` des langlebigen Host-Static-Keys laden oder einmalig
/// neu erzeugen und in `host_key_path()` ablegen (64 Byte: priv ‖ pub).
/// Eine existierende Datei mit falscher Länge ist ein harter Fehler
/// und wird niemals stillschweigend überschrieben.
pub fn load_or_create_host_key() -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
    load_or_create_host_key_at(&host_key_path())
}

// ---------------------------------------------------------------------------
// known_hosts (TOFU-Store)
// ---------------------------------------------------------------------------

/// Pfad der known_hosts-Datei (`PARSRUST_KNOWN_HOSTS` > Standardpfad).
pub fn known_hosts_path() -> PathBuf {
    resolved_path("PARSRUST_KNOWN_HOSTS", "known_hosts")
}

/// Kleine Hex-Hilfsfunktionen (keine neue Dependency).
pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0F) as usize] as char);
    }
    out
}

/// Hex dekodieren (Gross-/Kleinschreibung); `None` bei ungerader
/// Länge oder Nicht-Hex-Zeichen.
pub fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if s.len() % 2 != 0 {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(s.len() / 2);
    for pair in bytes.chunks(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

fn lookup_host_key_at(path: &Path, label: &str) -> Option<Vec<u8>> {
    let content = fs::read_to_string(path).ok()?;
    for line in content.lines() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut fields = line.split('\t');
        if fields.next()? != label {
            continue;
        }
        return hex_decode(fields.next()?);
    }
    None
}

/// Host-Public-Key zum `label` aus der known_hosts-Datei der
/// Vorgabe-Pfads lesen (`<label>\t<pubkey_hex>\t<fingerprint>\t<secs>`).
pub fn lookup_host_key(label: &str) -> Option<Vec<u8>> {
    lookup_host_key_at(&known_hosts_path(), label)
}

fn epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn store_host_key_at(path: &Path, label: &str, pubkey: &[u8]) -> anyhow::Result<()> {
    anyhow::ensure!(
        !label.is_empty() && !label.contains(['\t', '\n', '\r']),
        "known_hosts: ungültiges Label {label:?}"
    );
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).with_context(|| {
                format!("known_hosts-Verzeichnis {} anlegen fehlgeschlagen", parent.display())
            })?;
        }
    }

    let existing = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(e).with_context(|| format!("known_hosts {} lesen fehlgeschlagen", path.display()));
        }
    };

    // Feld 4 = Sekunden seit Epoch (dezimal) statt ISO8601 — bewusst
    // einfach; kein Datums-Formatierer in der Stdlib vorhanden.
    let new_line = format!(
        "{label}\t{}\t{}\t{}",
        hex_encode(pubkey),
        fingerprint_sha256(pubkey),
        epoch_secs()
    );
    let mut retained: Vec<&str> = Vec::new();
    for line in existing.lines() {
        let trimmed = line.trim_start();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('#') {
            retained.push(line);
            continue;
        }
        if line.split('\t').next() == Some(label) {
            continue; // wird durch die neue Zeile ersetzt
        }
        retained.push(line);
    }
    retained.push(&new_line);
    let mut content = retained.join("\n");
    content.push('\n');

    // Atomar schreiben: Temp-Datei im selben Verzeichnis (mit PID im
    // Namen) + rename über die Zieldatei.
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let tmp_path = dir.join(format!(".known_hosts.tmp.{}", std::process::id()));
    fs::write(&tmp_path, &content)
        .with_context(|| format!("known_hosts-Tempdatei {} schreiben fehlgeschlagen", tmp_path.display()))?;
    if let Err(rename_err) = fs::rename(&tmp_path, path) {
        // Windows-Rename über eine existierende Datei kann fehlschlagen:
        // Fallback ist kurzzeitiges Entfernen + erneutes Rename.
        let _ = fs::remove_file(path);
        if let Err(second_err) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(second_err).with_context(|| {
                format!(
                    "known_hosts {} atomar ersetzen fehlgeschlagen (Rename-Fehler: {rename_err})",
                    path.display()
                )
            });
        }
    }
    Ok(())
}

/// Host-Key unter `label` in der known_hosts-Datei speichern
/// (existierende Zeile für das Label wird ersetzt, atomares Schreiben).
pub fn store_host_key(label: &str, pubkey: &[u8]) -> anyhow::Result<()> {
    store_host_key_at(&known_hosts_path(), label, pubkey)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    /// Kompletter IK-Handshake in-memory; liefert (Initiator-, Responder-Transport).
    fn establish() -> (snow::StatelessTransportState, snow::StatelessTransportState) {
        let (host_priv, host_pub) = generate_host_keypair().unwrap();
        assert_eq!(host_priv.len(), 32);
        assert_eq!(host_pub.len(), 32);

        let (init_hs, msg1) = initiator_handshake(&host_pub).unwrap();
        let (resp_hs, msg2) = responder_handshake(&host_priv, &msg1).unwrap();
        let initiator = initiator_finish(init_hs, &msg2).unwrap();
        let responder = responder_finish(resp_hs).unwrap();
        assert!(initiator.is_initiator());
        assert!(!responder.is_initiator());
        (initiator, responder)
    }

    #[test]
    fn ik_roundtrip() {
        let (initiator, responder) = establish();

        // Initiator -> Responder, seq 0.
        let plain = b"hello-parsrust";
        let cipher = encrypt_frame(&initiator, 0, b"header0", plain).unwrap();
        assert_eq!(cipher.len(), plain.len() + TAG_LEN);
        let decrypted = decrypt_frame(&responder, 0, b"header0", &cipher).unwrap();
        assert_eq!(decrypted, plain);

        // Falsche seq (Nonce) muss fehlschlagen.
        assert!(decrypt_frame(&responder, 1, b"header0", &cipher).is_err());

        // Responder -> Initiator, seq 0 (eigene Zählung, stateless).
        let answer = b"antwort-vom-host";
        let cipher2 = encrypt_frame(&responder, 0, b"header0", answer).unwrap();
        let decrypted2 = decrypt_frame(&initiator, 0, b"header0", &cipher2).unwrap();
        assert_eq!(decrypted2, answer);
    }

    #[test]
    fn wrong_host_key_fails() {
        // Error: Initiator pinnt einen fremden Host-Key -> Handshake muss scheitern.
        let (host_priv, _host_pub) = generate_host_keypair().unwrap();
        let (_other_priv, wrong_pub) = generate_host_keypair().unwrap();

        let (init_hs, msg1) = initiator_handshake(&wrong_pub).unwrap();
        match responder_handshake(&host_priv, &msg1) {
            // Empirisch der reale Pfad: Pre-Message-Hash divergiert ->
            // Responder kann enc(s) in msg1 nicht entschlüsseln.
            Err(_) => {}
            Ok((_resp_hs, msg2)) => {
                assert!(
                    initiator_finish(init_hs, &msg2).is_err(),
                    "fremder Host-Key darf den Handshake nicht abschliessen"
                );
            }
        }
    }

    #[test]
    fn tamper_fails() {
        // Error: manipulierter Ciphertext / AAD muss Decrypt-Fehler geben.
        let (initiator, responder) = establish();
        let plain = b"hello-parsrust";
        let cipher = encrypt_frame(&initiator, 0, b"header0", plain).unwrap();

        let mut tampered = cipher.clone();
        tampered[0] ^= 0x01;
        assert!(decrypt_frame(&responder, 0, b"header0", &tampered).is_err());

        let mut aad = b"header0".to_vec();
        aad[0] ^= 0x01;
        assert!(decrypt_frame(&responder, 0, &aad, &cipher).is_err());

        // Unverändertes Paket geht weiterhin (stateless: kein Zustand verbraucht).
        assert_eq!(decrypt_frame(&responder, 0, b"header0", &cipher).unwrap(), plain);
    }

    #[test]
    fn fingerprint_format() {
        let key = [0xABu8; 32];
        let fp = fingerprint_sha256(&key);
        assert!(fp.starts_with("SHA256:"), "fp = {fp}");
        assert_eq!(fp.len(), 7 + 64 + 31, "fp = {fp}");

        let parts: Vec<&str> = fp.split(':').collect();
        assert_eq!(parts.len(), 33);
        assert_eq!(parts[0], "SHA256");
        for part in &parts[1..] {
            assert_eq!(part.len(), 2, "fp = {fp}");
            assert!(
                part.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase()),
                "fp = {fp}"
            );
        }

        // Deterministisch, und anderer Key -> anderer Fingerprint.
        assert_eq!(fp, fingerprint_sha256(&key));
        assert_ne!(fp, fingerprint_sha256(&[0xCDu8; 32]));
    }

    #[test]
    fn prologue_mismatch_fails() {
        // Error: Responder mit anderem Prologue verwirft msg1.
        let (host_priv, host_pub) = generate_host_keypair().unwrap();
        let (_init_hs, msg1) = initiator_handshake(&host_pub).unwrap();

        let mut responder = snow::Builder::new(params().unwrap())
            .local_private_key(&host_priv)
            .unwrap()
            .prologue(b"parsrust-noise-vX")
            .unwrap()
            .build_responder()
            .unwrap();
        let mut payload = vec![0u8; HANDSHAKE_BUF_LEN];
        assert!(responder.read_message(&msg1, &mut payload).is_err());
    }

    /// Eindeutiges Temp-Verzeichnis pro Test (ohne tempfile-Dependency).
    fn unique_temp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "parsrust-crypto-test-{}-{tag}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn tcp_handshake_roundtrip() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (host_priv, host_pub) = generate_host_keypair().unwrap();
        let client_pub = host_pub.clone();

        let client_thread = thread::spawn(move || {
            let stream = TcpStream::connect(addr).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let (mut writer, mut reader) = establish_client(stream, &client_pub).unwrap();
            writer.set_nodelay(true).unwrap();
            writer.write_all(b"Hallo Host").unwrap();
            writer.flush().unwrap();
            let mut buf = vec![0u8; b"Hallo Client".len()];
            reader.read_exact(&mut buf).unwrap();
            // try_clone muss State + Sequenz-Zähler teilen: Die zweite
            // Nachricht läuft über den Clone mit fortlaufender seq.
            let mut writer_clone = writer.try_clone().unwrap();
            writer_clone.write_all(b"zweite Nachricht").unwrap();
            buf
        });

        let (mut conn, _) = listener.accept().unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut mode = [0u8; 1];
        conn.read_exact(&mut mode).unwrap();
        assert_eq!(mode, *b"I");
        let (mut srv_writer, mut srv_reader) = establish_responder(conn, &host_priv).unwrap();

        let mut buf = vec![0u8; b"Hallo Host".len()];
        srv_reader.read_exact(&mut buf).unwrap();
        assert_eq!(buf, b"Hallo Host");

        srv_writer.write_all(b"Hallo Client").unwrap();

        let mut buf2 = vec![0u8; b"zweite Nachricht".len()];
        // Reader-Clone trägt die Empfangs-Sequenz weiter (srv_reader
        // hat den ersten Frame exakt konsumiert, kein Puffer-Rest).
        let mut srv_reader2 = srv_reader.try_clone().unwrap();
        srv_reader2.read_exact(&mut buf2).unwrap();
        assert_eq!(buf2, b"zweite Nachricht");

        let client_buf = client_thread.join().unwrap();
        assert_eq!(client_buf, b"Hallo Client");
    }

    #[test]
    fn wrong_host_pubkey_fails_handshake() {
        // Error: Client pinnt einen falschen Host-Key -> establish_client
        // muss mit Err enden (egal, auf welcher Seite der Handshake reißt).
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (host_priv, _host_pub) = generate_host_keypair().unwrap();
        let (_other_priv, wrong_pub) = generate_host_keypair().unwrap();

        let client_thread = thread::spawn(move || {
            let stream = TcpStream::connect(addr).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            match establish_client(stream, &wrong_pub) {
                Ok(_) => false,
                Err(_) => true,
            }
        });

        let (mut conn, _) = listener.accept().unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut mode = [0u8; 1];
        conn.read_exact(&mut mode).unwrap();
        assert_eq!(mode, *b"I");
        let server_result = establish_responder(conn, &host_priv);
        drop(server_result);

        assert!(
            client_thread.join().unwrap(),
            "establish_client mit falschem Host-Pub muss fehlschlagen"
        );
    }

    #[test]
    fn probe_roundtrip() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (host_priv, host_pub) = generate_host_keypair().unwrap();

        let server_thread = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut mode = [0u8; 1];
            conn.read_exact(&mut mode).unwrap();
            assert_eq!(mode, *b"X");
            handle_probe(&mut conn, &host_priv).unwrap();
        });

        let probed = probe_host_pubkey(addr, Duration::from_secs(5)).unwrap();
        assert_eq!(probed, host_pub);
        server_thread.join().unwrap();
    }

    #[test]
    fn known_hosts_roundtrip() {
        // Interne *_at-Helfer mit explizitem Temp-Pfad (kein Env-Ping-Pong
        // zwischen parallelen Tests).
        let dir = unique_temp_dir("known-hosts");
        let path = dir.join("known_hosts");
        let pub1 = vec![0x11u8; 32];
        let pub2 = vec![0xABu8; 32];

        store_host_key_at(&path, "host1", &pub1).unwrap();
        store_host_key_at(&path, "host2", &pub2).unwrap();
        assert_eq!(lookup_host_key_at(&path, "host1"), Some(pub1.clone()));
        assert_eq!(lookup_host_key_at(&path, "host2"), Some(pub2.clone()));
        assert_eq!(lookup_host_key_at(&path, "unbekannt"), None);

        // Ersetzen: gleiche Label-Zeile wird ersetzt, nicht dupliziert.
        store_host_key_at(&path, "host1", &pub2).unwrap();
        assert_eq!(lookup_host_key_at(&path, "host1"), Some(pub2.clone()));
        let content = fs::read_to_string(&path).unwrap();
        let host1_lines: Vec<&str> = content
            .lines()
            .filter(|line| line.starts_with("host1\t"))
            .collect();
        assert_eq!(host1_lines.len(), 1, "known_hosts:\n{content}");
        let fields: Vec<&str> = host1_lines[0].split('\t').collect();
        assert_eq!(fields.len(), 4, "Zeile: {}", host1_lines[0]);
        assert_eq!(fields[1], hex_encode(&pub2));
        assert_eq!(fields[2], fingerprint_sha256(&pub2));
        let secs: u64 = fields[3].parse().expect("Feld 4 = epoch secs");
        assert!(secs > 0, "Feld 4 = {secs}");

        // Kaputtes Hex in einer Zeile -> None statt Panic.
        let corrupt_path = dir.join("known_hosts_corrupt");
        fs::write(
            &corrupt_path,
            format!("kaputt\tzzzz\t{}\t0\n", fingerprint_sha256(&pub1)),
        )
        .unwrap();
        assert_eq!(lookup_host_key_at(&corrupt_path, "kaputt"), None);

        // Hex-Codec direkt.
        assert_eq!(hex_decode(&hex_encode(&pub1)), Some(pub1.clone()));
        assert_eq!(hex_decode("ABCD"), Some(vec![0xAB, 0xCD]));
        assert_eq!(hex_decode("abc"), None);
        assert_eq!(hex_decode("zz"), None);
        assert_eq!(hex_decode(""), Some(Vec::new()));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn host_key_load_or_create() {
        let dir = unique_temp_dir("host-key");
        let path = dir.join("host.key"); // Parent existiert noch nicht.

        let (priv1, pub1) = load_or_create_host_key_at(&path).unwrap();
        assert_eq!(priv1.len(), 32);
        assert_eq!(pub1.len(), 32);
        let on_disk = fs::read(&path).unwrap();
        assert_eq!(on_disk.len(), 64);
        let mut expected = priv1.clone();
        expected.extend_from_slice(&pub1);
        assert_eq!(on_disk, expected);

        // Zweites Laden liefert dasselbe Paar (kein Neu-Erzeugen).
        let (priv2, pub2) = load_or_create_host_key_at(&path).unwrap();
        assert_eq!((priv1, pub1), (priv2, pub2));

        // Error: korrupte Länge -> Err und Datei unverändert.
        let corrupt_path = dir.join("corrupt.key");
        fs::write(&corrupt_path, vec![7u8; 10]).unwrap();
        assert!(load_or_create_host_key_at(&corrupt_path).is_err());
        assert_eq!(fs::read(&corrupt_path).unwrap(), vec![7u8; 10]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn replay_window_accepts_fresh_rejects_replay_and_old() {
        let mut w = ReplayWindow::new();
        assert!(w.accept(10));
        assert!(!w.accept(10), "duplicate must be rejected");
        assert!(w.accept(12), "gap (UDP consumed seqs) is fine");
        assert!(w.accept(11), "out-of-order within window");
        assert!(!w.accept(11), "second delivery is a replay");
        assert!(w.accept(300), "jump beyond the window resets it");
        assert!(w.accept(299), "299 is still inside the new window and unseen");
        assert!(!w.accept(299), "second delivery of 299 is a replay");
        assert!(!w.accept(12), "ancient seq rejected (outside window)");
        assert!(w.accept(301));
    }
}
