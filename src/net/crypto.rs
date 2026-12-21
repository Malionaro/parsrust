//! Noise-Protokoll-Spike (Issue #2, Phase 0) — noch NICHT in host/client
//! verdrahtet, nur In-Memory-Handshake + Transport-Helfer + Unit-Tests.
//!
//! Design: `Noise_IK_25519_ChaChaPoly_SHA256` (snow 0.10), Client =
//! Initiator, Host = Responder, Prologue `b"parsrust-noise-v2"`.
//! Der Host besitzt ein langlebiges Static-Keypair (TOFU/Fingerprint
//! folgt in Phase 1); der Client erzeugt pro Verbindung ein frisches
//! ephemeres Static-Keypair für den IK-Handshake.
//!
//! Transport ist `StatelessTransportState`: Der Nonce wird von aussen
//! (UDP-Sequenznummer) gesetzt, `aad` bindet Header-Felder (z. B. PSR2)
//! an das Tag. Replay-Schutz / Fenster ist Verdrahtungs-Sache (Phase 2).

use sha2::{Digest, Sha256};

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
