//! Wire protocol: TCP control (JSON lines) + UDP video packets (binary header).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::time::{Duration, Instant};

pub const DEFAULT_PORT: u16 = 47990;
pub const VIDEO_MAGIC: u32 = 0x5053_5231; // "PSR1"
/// Protocol v2 (Noise-encrypted UDP, Phase 2): 40-byte header (v1 fields +
/// u64 transport seq at 32..40), payload is AEAD ciphertext (AAD = header).
pub const VIDEO_MAGIC2: u32 = 0x5053_5232; // "PSR2"
pub const AUDIO_MAGIC2: u32 = 0x5053_4132; // "PSA2"
pub const V2_HEADER_LEN: usize = 40;
/// Plaintext chunk size for v2 video (40 header + 1176 plain + 16 tag = 1232 B datagram, same as v1 max).
pub const V2_PLAIN_CHUNK: usize = 1176;
pub const HEADER_LEN: usize = 32;
pub const MAX_PAYLOAD: usize = 1200;
/// Hard caps against hostile/buggy senders (Advisor P0): never allocate unboundedly.
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_FRAGS_PER_FRAME: usize = MAX_FRAME_BYTES.div_ceil(MAX_PAYLOAD);
pub const MAX_PARTIAL_FRAMES: usize = 8;
pub const MAX_TCP_LINE: usize = 65_536;
/// Header flag bits (video packet byte 24).
pub const FLAG_KEYFRAME: u8 = 0x01;
pub const FLAG_FEC_PARITY: u8 = 0x02;
/// XOR parity groups: one parity packet per group of up to this many data
/// fragments (~10% overhead, recovers exactly one loss per group).
pub const FEC_GROUP_SIZE: usize = 10;

// ---------- Control channel (TCP, newline-delimited JSON) ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlMsg {
    Hello {
        pin: String,
        /// Client UDP socket port the host should send video+audio to.
        udp_port: u16,
        fps: u32,
        bitrate_mbps: u32,
        /// Client wants audio (Opus, 48 kHz stereo, 20 ms frames).
        audio: bool,
        /// Protocol version (1 = cleartext JSON, 2 = Noise-IK encrypted).
        /// Default 1 keeps old peers parseable.
        #[serde(default = "default_version")]
        version: u32,
    },
    Welcome {
        session: String,
        /// Random per-session id copied into every UDP header (stray-packet filter).
        session_id: u32,
        width: u32,
        height: u32,
        fps: u32,
        /// Host will stream audio on the same UDP socket (magic "PSA1").
        audio: bool,
        #[serde(default = "default_version")]
        version: u32,
    },
    Reject {
        message: String,
    },
    Input {
        event: InputEvent,
    },
    RequestKeyframe,
    /// Client -> host quality feedback (~1/s), drives host bitrate adaptation.
    Feedback {
        frames_completed: u64,
        frames_dropped: u64,
        keyframe_requests: u64,
        decode_errors: u64,
    },
    Stats {
        fps: f32,
        frames_sent: u64,
        bytes_sent: u64,
    },
    /// Client -> host live FPS target (UI slider), clamp 5..=240 hostseitig.
    SetFps { fps: u32 },
    /// Client -> host live bitrate target in Mbit/s (UI slider), clamp 1..=50 hostseitig.
    SetBitrate { bitrate_mbps: u32 },
    /// Host -> client cursor state (Issue #9), sent only on change (~20 Hz poll).
    Cursor {
        visible: bool,
        shape: CursorShape,
    },
    /// Host -> client: monitors available for capture + currently streamed index.
    Monitors {
        current: u32,
        monitors: Vec<MonitorSpec>,
    },
    /// Client -> host: switch the capture monitor mid-session.
    SetMonitor {
        index: u32,
    },
    /// Bidirectional clipboard text sync (host polls its clipboard and
    /// sends changes; the client applies received text locally and can
    /// send its own clipboard text back the same way).
    Clipboard {
        text: String,
    },
    /// File transfer (bidirectional): announce a file. `from_client`
    /// marks the direction (true = client -> host, false = host -> client).
    FileBegin {
        id: String,
        name: String,
        size: u64,
        from_client: bool,
    },
    /// File transfer data chunk (raw bytes base64-encoded; senders use
    /// 32 KiB raw chunks, receivers accept at most 64 KiB decoded).
    FileChunk { id: String, data_b64: String },
    /// File transfer finished for `id` (earlier chunks are complete).
    FileEnd { id: String },
    /// Client -> host microphone audio (Opus packet, base64), played on the host.
    MicAudio { data_b64: String },
}

/// One capturable display as advertised by the host (`Monitors`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorSpec {
    pub index: u32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

/// Cursor appearance from the host (DXGI frames carry no cursor).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CursorShape {
    /// Named standard shape ("default", "pointer", "text", "wait", ...).
    Icon { icon: String },
    /// Full cursor bitmap (RGBA, base64), hotspot in pixels.
    Custom {
        id: u64,
        w: u16,
        h: u16,
        hotspot_x: u16,
        hotspot_y: u16,
        rgba_b64: String,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum MouseBtn {
    Left,
    Middle,
    Right,
}

/// Layout-independent physical key, serialized compactly (e.g. "a", "f5", "arrow_up").
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum RemoteKey {
    A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
    Num0, Num1, Num2, Num3, Num4, Num5, Num6, Num7, Num8, Num9,
    F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12,
    Enter, Escape, Backspace, Delete, Insert, Home, End, PageUp, PageDown,
    ArrowUp, ArrowDown, ArrowLeft, ArrowRight,
    ControlLeft, ControlRight, AltLeft, AltRight, ShiftLeft, ShiftRight,
    MetaLeft, MetaRight, Space, Tab, CapsLock,
    Minus, Equal, BracketLeft, BracketRight, Semicolon, Quote, Backslash,
    Comma, Period, Slash, Backquote,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InputEvent {
    /// Normalized 0.0..=1.0 relative to the remote screen.
    MouseMove { x: f32, y: f32 },
    MouseButton {
        button: MouseBtn,
        pressed: bool,
        x: f32,
        y: f32,
    },
    /// dy > 0 = wheel up (away from user), as reported by winit.
    /// Relative raw mouse motion in pixels (FPS/relative mode, Issue #7):
    /// no absolute position, no clamping, host applies it 1:1.
    MouseRelative { dx: i32, dy: i32 },
    /// Button transition without coordinates (relative mode: the host must
    /// not warp the cursor to a normalized position first).
    MouseButtonRel { button: MouseBtn, pressed: bool },
    MouseWheel { dx: f32, dy: f32 },
    MouseLeave,
    Key { key: RemoteKey, pressed: bool },
    ReleaseAll,
    /// Virtual gamepad state (Issue #8), XUSB layout (see `media::gamepad`).
    Gamepad {
        buttons: u16,
        left_trigger: u8,
        right_trigger: u8,
        thumb_lx: i16,
        thumb_ly: i16,
        thumb_rx: i16,
        thumb_ry: i16,
    },
}

fn default_version() -> u32 {
    1
}

/// Write one control message as a JSON line over any byte stream
/// (plain TcpStream or Noise-secure ControlStream).
pub fn write_msg<W: Write>(w: &mut W, msg: &ControlMsg) -> std::io::Result<()> {
    let mut line = serde_json::to_string(msg).expect("control msg serializes");
    line.push('\n');
    w.write_all(line.as_bytes())?;
    w.flush()
}

/// Standard-alphabet base64 (padded) — shared by cursor bitmaps and file
/// transfer chunks. Wraps the `base64` crate used elsewhere in the tree.
pub fn b64_encode(data: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(data)
}

/// Decode base64, tolerating embedded ASCII whitespace. Errors are plain
/// strings so callers can log them on a single line.
pub fn b64_decode(s: &str) -> Result<Vec<u8>, String> {
    use base64::Engine as _;
    let cleaned: String = s.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    base64::engine::general_purpose::STANDARD
        .decode(cleaned.as_bytes())
        .map_err(|e| e.to_string())
}

/// Directory received files are written to: `%USERPROFILE%\Downloads\ParsRust`
/// (fallback: relative `ParsRustReceived` when USERPROFILE is unset/empty).
pub fn received_files_dir() -> std::path::PathBuf {
    if let Ok(profile) = std::env::var("USERPROFILE") {
        if !profile.trim().is_empty() {
            return std::path::PathBuf::from(profile)
                .join("Downloads")
                .join("ParsRust");
        }
    }
    std::path::PathBuf::from("ParsRustReceived")
}

/// Reduce a peer-supplied file name to a plain file name (`Path::file_name`):
/// strips any directory components so a hostile/buggy sender cannot escape
/// the receive directory. Returns None for empty/`.`/`..` names.
pub fn sanitize_received_file_name(name: &str) -> Option<std::ffi::OsString> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let file_name = std::path::Path::new(trimmed).file_name()?;
    if file_name.is_empty() || file_name == "." || file_name == ".." {
        return None;
    }
    Some(file_name.to_os_string())
}

pub struct MsgReader<R: Read> {
    inner: BufReader<R>,
}

impl<R: Read> MsgReader<R> {
    pub fn new(r: R) -> Self {
        Self { inner: BufReader::new(r) }
    }
    /// Distinguishes EOF (`Ok(None)`) from parse/protocol errors (`Err`) -
    /// a dropped connection must not look identical to a malformed message.
    pub fn read_msg_result(&mut self) -> std::io::Result<Option<ControlMsg>> {
        // Loop (not recursion) over blank lines: a peer flooding "\n" before
        // the handshake must not grow the stack (Advisor P0 regression).
        loop {
            let mut line = String::new();
            let mut limited = self.inner.by_ref().take(MAX_TCP_LINE as u64 + 1);
            let n = limited.read_line(&mut line)?;
            if n == 0 {
                return Ok(None);
            }
            if line.len() > MAX_TCP_LINE {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "control line too long"));
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            return serde_json::from_str(trimmed)
                .map(Some)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()));
        }
    }

    pub fn read_msg(&mut self) -> Option<ControlMsg> {
        self.read_msg_result().ok().flatten()
    }
}

// ---------- Video packets (UDP, binary) ----------
// LE layout, 32 bytes:
//  0..4  magic "PSR1"
//  4..8  frame_id u32
//  8..16 timestamp_ms u64
// 16..18 frag_idx u16
// 18..20 frag_count u16
// 20..22 width u16
// 22..24 height u16
//    24  flags u8 (bit0 = keyframe, bit1 = FEC parity)
//    25  reserved
// 26..28 payload_len u16
// 28..32 session_id u32

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoPacket {
    pub frame_id: u32,
    pub timestamp_ms: u64,
    pub frag_idx: u16,
    pub frag_count: u16,
    pub width: u16,
    pub height: u16,
    pub keyframe: bool,
    /// XOR parity packet for a group (see `fragment`): `frag_idx` = group
    /// start, `frag_count` = group size, payload = [orig_last_len u16][xor].
    pub fec_parity: bool,
    pub session_id: u32,
    pub payload: Vec<u8>,
}

impl VideoPacket {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN + self.payload.len());
        out.extend_from_slice(&VIDEO_MAGIC.to_le_bytes());
        out.extend_from_slice(&self.frame_id.to_le_bytes());
        out.extend_from_slice(&self.timestamp_ms.to_le_bytes());
        out.extend_from_slice(&self.frag_idx.to_le_bytes());
        out.extend_from_slice(&self.frag_count.to_le_bytes());
        out.extend_from_slice(&self.width.to_le_bytes());
        out.extend_from_slice(&self.height.to_le_bytes());
        out.push(
            (self.keyframe as u8) | ((self.fec_parity as u8) << 1),
        );
        out.push(0);
        out.extend_from_slice(&(self.payload.len() as u16).to_le_bytes());
        out.extend_from_slice(&self.session_id.to_le_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<VideoPacket> {
        if bytes.len() < HEADER_LEN {
            return None;
        }
        if u32::from_le_bytes(bytes[0..4].try_into().ok()?) != VIDEO_MAGIC {
            return None;
        }
        let payload_len = u16::from_le_bytes(bytes[26..28].try_into().ok()?) as usize;
        // Parity payloads carry a 2-byte original-length prefix + up to
        // MAX_PAYLOAD XOR bytes; the datagram (1234 B) still fits the MTU.
        let fec = bytes[24] & FLAG_FEC_PARITY != 0;
        let max_payload = if fec { MAX_PAYLOAD + 2 } else { MAX_PAYLOAD };
        if payload_len > max_payload || HEADER_LEN + payload_len > bytes.len() {
            return None;
        }
        Some(VideoPacket {
            frame_id: u32::from_le_bytes(bytes[4..8].try_into().ok()?),
            timestamp_ms: u64::from_le_bytes(bytes[8..16].try_into().ok()?),
            frag_idx: u16::from_le_bytes(bytes[16..18].try_into().ok()?),
            frag_count: u16::from_le_bytes(bytes[18..20].try_into().ok()?),
            width: u16::from_le_bytes(bytes[20..22].try_into().ok()?),
            height: u16::from_le_bytes(bytes[22..24].try_into().ok()?),
            keyframe: bytes[24] & FLAG_KEYFRAME != 0,
            fec_parity: fec,
            session_id: u32::from_le_bytes(bytes[28..32].try_into().ok()?),
            payload: bytes[HEADER_LEN..HEADER_LEN + payload_len].to_vec(),
        })
    }

    /// Protocol v2: 40-byte header (v1 layout + u64 seq at 32..40), payload
    /// AEAD-encrypted with the header as AAD. `seq` must be unique per
    /// direction/key (shared counter with TCP frames — see crypto.rs).
    pub fn encode_v2(
        &self,
        seq: u64,
        state: &snow::StatelessTransportState,
    ) -> Option<Vec<u8>> {
        let mut header = Vec::with_capacity(V2_HEADER_LEN);
        header.extend_from_slice(&VIDEO_MAGIC2.to_le_bytes());
        header.extend_from_slice(&self.frame_id.to_le_bytes());
        header.extend_from_slice(&self.timestamp_ms.to_le_bytes());
        header.extend_from_slice(&self.frag_idx.to_le_bytes());
        header.extend_from_slice(&self.frag_count.to_le_bytes());
        header.extend_from_slice(&(self.width as u16).to_le_bytes());
        header.extend_from_slice(&(self.height as u16).to_le_bytes());
        header.push((self.keyframe as u8) | ((self.fec_parity as u8) << 1));
        header.push(0);
        header.extend_from_slice(&((self.payload.len() + 16) as u16).to_le_bytes());
        header.extend_from_slice(&self.session_id.to_le_bytes());
        header.extend_from_slice(&seq.to_le_bytes());
        debug_assert_eq!(header.len(), V2_HEADER_LEN);
        let ct = crate::net::crypto::encrypt_frame(state, seq, &header, &self.payload).ok()?;
        header.extend_from_slice(&ct);
        Some(header)
    }

    /// Inverse of `encode_v2`: decrypts (AAD = 40-byte header), then applies
    /// the replay window. Any failure (tamper, replay, wrong key) → None.
    pub fn decode_v2(
        bytes: &[u8],
        state: &snow::StatelessTransportState,
        window: &mut crate::net::crypto::ReplayWindow,
    ) -> Option<VideoPacket> {
        if bytes.len() < V2_HEADER_LEN {
            return None;
        }
        if u32::from_le_bytes(bytes[0..4].try_into().ok()?) != VIDEO_MAGIC2 {
            return None;
        }
        let ct_len = u16::from_le_bytes(bytes[26..28].try_into().ok()?) as usize;
        if ct_len < 16 || V2_HEADER_LEN + ct_len > bytes.len() {
            return None;
        }
        let seq = u64::from_le_bytes(bytes[32..40].try_into().ok()?);
        let plain = crate::net::crypto::decrypt_frame(
            state,
            seq,
            &bytes[..V2_HEADER_LEN],
            &bytes[V2_HEADER_LEN..V2_HEADER_LEN + ct_len],
        )
        .ok()?;
        if !window.accept(seq) {
            return None;
        }
        let frag_count = u16::from_le_bytes(bytes[18..20].try_into().ok()?);
        if frag_count == 0 || frag_count as usize > MAX_FRAGS_PER_FRAME {
            return None;
        }
        Some(VideoPacket {
            frame_id: u32::from_le_bytes(bytes[4..8].try_into().ok()?),
            timestamp_ms: u64::from_le_bytes(bytes[8..16].try_into().ok()?),
            frag_idx: u16::from_le_bytes(bytes[16..18].try_into().ok()?),
            frag_count,
            width: u16::from_le_bytes(bytes[20..22].try_into().ok()?),
            height: u16::from_le_bytes(bytes[22..24].try_into().ok()?),
            keyframe: bytes[24] & FLAG_KEYFRAME != 0,
            fec_parity: bytes[24] & FLAG_FEC_PARITY != 0,
            session_id: u32::from_le_bytes(bytes[28..32].try_into().ok()?),
            payload: plain,
        })
    }
}

/// Split one encoded frame into wire packets (each <= HEADER_LEN + MAX_PAYLOAD bytes).
pub fn fragment(
    session_id: u32,
    frame_id: u32,
    timestamp_ms: u64,
    width: u32,
    height: u32,
    keyframe: bool,
    data: &[u8],
) -> Vec<Vec<u8>> {
    fragment_packets(
        session_id,
        frame_id,
        timestamp_ms,
        width,
        height,
        keyframe,
        data,
        MAX_PAYLOAD,
    )
    .into_iter()
    .map(|p| p.encode())
    .collect()
}

/// Plaintext packets of one frame (caller encodes v1 via `encode()` or
/// v2 via `encode_v2()`); `chunk_size` is MAX_PAYLOAD (v1) or
/// V2_PLAIN_CHUNK (v2). FEC parity is computed over plaintext chunks.
pub fn fragment_packets(
    session_id: u32,
    frame_id: u32,
    timestamp_ms: u64,
    width: u32,
    height: u32,
    keyframe: bool,
    data: &[u8],
    chunk_size: usize,
) -> Vec<VideoPacket> {
    if data.len() > MAX_FRAME_BYTES {
        // Caller guards this; never emit a frame the receiver would reject anyway.
        eprintln!("fragment: frame too large ({} bytes), dropped", data.len());
        return Vec::new();
    }
    let chunks: Vec<&[u8]> = data.chunks(chunk_size).collect();
    let count = chunks.len().max(1) as u16;
    let mut out: Vec<VideoPacket> = Vec::new();
    for (gi, group) in chunks.chunks(FEC_GROUP_SIZE).enumerate() {
        for (i, c) in group.iter().enumerate() {
            out.push(
                VideoPacket {
                    frame_id,
                    timestamp_ms,
                    frag_idx: (gi * FEC_GROUP_SIZE + i) as u16,
                    frag_count: count,
                    width: width as u16,
                    height: height as u16,
                    keyframe,
                    fec_parity: false,
                    session_id,
                    payload: c.to_vec(),
                },
            );
        }
        // XOR parity for this group (skipped for singletons: header + copy
        // would double the packet count with no grouping benefit).
        if group.len() >= 2 {
            let maxlen = group.iter().map(|c| c.len()).max().unwrap_or(0);
            let mut xor = vec![0u8; maxlen];
            for c in group {
                for (i, &b) in c.iter().enumerate() {
                    xor[i] ^= b;
                }
            }
            let mut payload = Vec::with_capacity(2 + xor.len());
            payload.extend_from_slice(&(group.last().unwrap().len() as u16).to_le_bytes());
            payload.extend_from_slice(&xor);
            out.push(
                VideoPacket {
                    frame_id,
                    timestamp_ms,
                    frag_idx: (gi * FEC_GROUP_SIZE) as u16,
                    frag_count: group.len() as u16,
                    width: width as u16,
                    height: height as u16,
                    keyframe,
                    fec_parity: true,
                    session_id,
                    payload,
                },
            );
        }
    }
    out
}

// ---------- Audio packets (UDP, binary, same socket as video) ----------
// LE layout, 32 bytes. Demuxed by magic ("PSA1" vs video "PSR1"):
//  0..4  magic "PSA1"
//  4..8  seq u32 (per audio packet, wraps)
//  8..16 timestamp_ms u64 (host session clock, same base as video)
// 16..20 sample_rate u32 (48000 in v1)
// 20..22 samples_per_channel u16 (960 = 20 ms at 48 kHz)
//    22  channels u8 (1 or 2)
//    23  reserved
// 24..26 payload_len u16 (<= 1200, one Opus packet - never fragmented;
//        a lost audio packet is simply concealed/skipped, never waited on)
// 26..28 reserved u16
// 28..32 session_id u32

pub const AUDIO_MAGIC: u32 = 0x5053_4131; // "PSA1"
pub const AUDIO_HEADER_LEN: usize = 32;
pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: u8 = 2;
pub const AUDIO_SAMPLES_PER_CHANNEL: u16 = 960; // 20 ms at 48 kHz

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioPacket {
    pub seq: u32,
    pub timestamp_ms: u64,
    pub sample_rate: u32,
    pub samples_per_channel: u16,
    pub channels: u8,
    pub session_id: u32,
    pub payload: Vec<u8>,
}

impl AudioPacket {
    pub fn new(seq: u32, timestamp_ms: u64, session_id: u32, payload: Vec<u8>) -> Self {
        Self {
            seq,
            timestamp_ms,
            sample_rate: AUDIO_SAMPLE_RATE,
            samples_per_channel: AUDIO_SAMPLES_PER_CHANNEL,
            channels: AUDIO_CHANNELS,
            session_id,
            payload,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(AUDIO_HEADER_LEN + self.payload.len());
        out.extend_from_slice(&AUDIO_MAGIC.to_le_bytes());
        out.extend_from_slice(&self.seq.to_le_bytes());
        out.extend_from_slice(&self.timestamp_ms.to_le_bytes());
        out.extend_from_slice(&self.sample_rate.to_le_bytes());
        out.extend_from_slice(&self.samples_per_channel.to_le_bytes());
        out.push(self.channels);
        out.push(0);
        out.extend_from_slice(&(self.payload.len() as u16).to_le_bytes());
        out.extend_from_slice(&[0u8; 2]);
        out.extend_from_slice(&self.session_id.to_le_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<AudioPacket> {
        if bytes.len() < AUDIO_HEADER_LEN {
            return None;
        }
        if u32::from_le_bytes(bytes[0..4].try_into().ok()?) != AUDIO_MAGIC {
            return None;
        }
        let payload_len = u16::from_le_bytes(bytes[24..26].try_into().ok()?) as usize;
        let channels = bytes[22];
        if payload_len > MAX_PAYLOAD
            || AUDIO_HEADER_LEN + payload_len > bytes.len()
            || !(channels == 1 || channels == 2)
        {
            return None;
        }
        Some(AudioPacket {
            seq: u32::from_le_bytes(bytes[4..8].try_into().ok()?),
            timestamp_ms: u64::from_le_bytes(bytes[8..16].try_into().ok()?),
            sample_rate: u32::from_le_bytes(bytes[16..20].try_into().ok()?),
            samples_per_channel: u16::from_le_bytes(bytes[20..22].try_into().ok()?),
            channels,
            session_id: u32::from_le_bytes(bytes[28..32].try_into().ok()?),
            payload: bytes[AUDIO_HEADER_LEN..AUDIO_HEADER_LEN + payload_len].to_vec(),
        })
    }

    /// Protocol v2 audio: 40-byte header (v1 audio layout + u64 transport
    /// seq at 32..40), AEAD payload with header as AAD.
    pub fn encode_v2(
        &self,
        seq: u64,
        state: &snow::StatelessTransportState,
    ) -> Option<Vec<u8>> {
        let mut header = Vec::with_capacity(V2_HEADER_LEN);
        header.extend_from_slice(&AUDIO_MAGIC2.to_le_bytes());
        header.extend_from_slice(&self.seq.to_le_bytes());
        header.extend_from_slice(&self.timestamp_ms.to_le_bytes());
        header.extend_from_slice(&self.sample_rate.to_le_bytes());
        header.extend_from_slice(&self.samples_per_channel.to_le_bytes());
        header.push(self.channels);
        header.push(0);
        header.extend_from_slice(&((self.payload.len() + 16) as u16).to_le_bytes());
        header.extend_from_slice(&[0u8; 2]);
        header.extend_from_slice(&self.session_id.to_le_bytes());
        header.extend_from_slice(&seq.to_le_bytes());
        debug_assert_eq!(header.len(), V2_HEADER_LEN);
        let ct = crate::net::crypto::encrypt_frame(state, seq, &header, &self.payload).ok()?;
        header.extend_from_slice(&ct);
        Some(header)
    }

    pub fn decode_v2(
        bytes: &[u8],
        state: &snow::StatelessTransportState,
        window: &mut crate::net::crypto::ReplayWindow,
    ) -> Option<AudioPacket> {
        if bytes.len() < V2_HEADER_LEN {
            return None;
        }
        if u32::from_le_bytes(bytes[0..4].try_into().ok()?) != AUDIO_MAGIC2 {
            return None;
        }
        let ct_len = u16::from_le_bytes(bytes[24..26].try_into().ok()?) as usize;
        let channels = bytes[22];
        if ct_len < 16 || V2_HEADER_LEN + ct_len > bytes.len() || !(channels == 1 || channels == 2) {
            return None;
        }
        let seq = u64::from_le_bytes(bytes[32..40].try_into().ok()?);
        let plain = crate::net::crypto::decrypt_frame(
            state,
            seq,
            &bytes[..V2_HEADER_LEN],
            &bytes[V2_HEADER_LEN..V2_HEADER_LEN + ct_len],
        )
        .ok()?;
        if !window.accept(seq) {
            return None;
        }
        Some(AudioPacket {
            seq: u32::from_le_bytes(bytes[4..8].try_into().ok()?),
            timestamp_ms: u64::from_le_bytes(bytes[8..16].try_into().ok()?),
            sample_rate: u32::from_le_bytes(bytes[16..20].try_into().ok()?),
            samples_per_channel: u16::from_le_bytes(bytes[20..22].try_into().ok()?),
            channels,
            session_id: u32::from_le_bytes(bytes[28..32].try_into().ok()?),
            payload: plain,
        })
    }
}

#[derive(Debug, Clone)]
#[allow(dead_code)] // fields are read by tests / future stats
pub struct CompletedFrame {
    pub frame_id: u32,
    pub timestamp_ms: u64,
    pub width: u32,
    pub height: u32,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

struct Partial {
    frag_count: u16,
    keyframe: bool,
    width: u32,
    height: u32,
    timestamp_ms: u64,
    parts: Vec<Option<Vec<u8>>>,
    received: usize,
    first_seen: Instant,
    /// True once a data packet created/resized this entry; parity-only
    /// entries must never complete via FEC alone.
    sized_by_data: bool,
    /// FEC parity by group start: (group_count, orig_last_len, xor_bytes).
    parity: HashMap<u16, (u16, u16, Vec<u8>)>,
}

/// Reassembles fragmented frames. Late/incomplete frames are dropped, never waited on:
/// for remote desktop a fresh frame now beats a complete frame late.
/// Keyframe gate: after any loss the decode chain is broken, so non-keyframe packets
/// are dropped until the next IDR completes (avoids decoding garbage P-frames).
pub struct Reassembler {
    partials: HashMap<u32, Partial>,
    latest_completed: Option<u32>,
    expected_session: Option<u32>,
    awaiting_keyframe: bool,
    pub dropped_frames: u64,
}

impl Reassembler {
    pub fn new() -> Self {
        Self {
            partials: HashMap::new(),
            latest_completed: None,
            expected_session: None,
            awaiting_keyframe: true,
            dropped_frames: 0,
        }
    }

    pub fn with_session(session_id: u32) -> Self {
        Self { expected_session: Some(session_id), ..Self::new() }
    }

    pub fn awaiting_keyframe(&self) -> bool {
        self.awaiting_keyframe
    }

    pub fn push(&mut self, pkt: VideoPacket) -> Option<CompletedFrame> {
        if let Some(expected) = self.expected_session {
            if pkt.session_id != expected {
                return None;
            }
        }
        // Expire stale partials (older than 500 ms) and anything behind the newest completed frame.
        let now = Instant::now();
        let stale: Vec<u32> = self
            .partials
            .iter()
            .filter(|(id, p)| {
                now.duration_since(p.first_seen) > Duration::from_millis(500)
                    || self.latest_completed.map(|lc| **id < lc).unwrap_or(false)
            })
            .map(|(id, _)| *id)
            .collect();
        // Only a genuinely incomplete *newer* frame closing the gate matters.
        // Ghost partials behind latest_completed (e.g. a late parity packet
        // recreating a finished frame) purging must NOT set awaiting_keyframe
        // — that closed the gate after nearly every frame (regression).
        if stale
            .iter()
            .any(|id| self.latest_completed.map(|lc| *id > lc).unwrap_or(true))
        {
            self.awaiting_keyframe = true;
        }
        for id in stale {
            self.partials.remove(&id);
            self.dropped_frames += 1;
        }

        let invalid = if pkt.fec_parity {
            pkt.frag_count == 0
                || pkt.frag_count as usize > FEC_GROUP_SIZE
                || pkt.frag_idx % FEC_GROUP_SIZE as u16 != 0
                || pkt.payload.len() < 2
        } else {
            pkt.frag_count == 0 || pkt.frag_idx >= pkt.frag_count
        };
        if invalid || pkt.frag_count as usize > MAX_FRAGS_PER_FRAME {
            return None;
        }
        if self.awaiting_keyframe && !pkt.keyframe {
            return None;
        }
        if !self.partials.contains_key(&pkt.frame_id)
            && self.partials.len() >= MAX_PARTIAL_FRAMES
        {
            return None;
        }
        // Drop anything for an already-completed frame (late parity/data
        // duplicates must not recreate ghost partials — see stale sweep).
        if self.latest_completed.map(|lc| pkt.frame_id <= lc).unwrap_or(false) {
            return None;
        }
        // Parity packets carry the *group* size in frag_count, data packets
        // the frame size. Whichever arrives first creates the entry; a
        // parity-created entry is resized by the first data packet (below).
        let complete_now = {
            let entry = self.partials.entry(pkt.frame_id).or_insert_with(|| Partial {
                frag_count: pkt.frag_count,
                keyframe: pkt.keyframe,
                width: pkt.width as u32,
                height: pkt.height as u32,
                timestamp_ms: pkt.timestamp_ms,
                parts: vec![None; pkt.frag_count as usize],
                received: 0,
                first_seen: now,
                sized_by_data: !pkt.fec_parity,
                parity: HashMap::new(),
            });
            if pkt.fec_parity {
                // Entry may have been created by this parity packet with
                // frag_count = group size; a later data packet with the real
                // frame count would mismatch. Guard: treat parity-created
                // entries by resizing when the first data packet arrives.
                let orig_last =
                    u16::from_le_bytes(pkt.payload[0..2].try_into().unwrap());
                // DoS cap: never store thousands of parity entries per frame.
                if entry.parity.len() < MAX_FRAGS_PER_FRAME / FEC_GROUP_SIZE + 1 {
                    entry.parity.insert(
                        pkt.frag_idx,
                        (pkt.frag_count, orig_last, pkt.payload[2..].to_vec()),
                    );
                }
                entry.received == entry.frag_count as usize
            } else {
                // First data packet for a parity-created entry: resize to the
                // real frame count (parity carried only its group size).
                if entry.parts.iter().all(|p| p.is_none())
                    && entry.received == 0
                    && entry.parts.len() as u16 != pkt.frag_count
                {
                    entry.frag_count = pkt.frag_count;
                    entry.parts = vec![None; pkt.frag_count as usize];
                    entry.keyframe = pkt.keyframe;
                    entry.width = pkt.width as u32;
                    entry.height = pkt.height as u32;
                    entry.timestamp_ms = pkt.timestamp_ms;
                    entry.sized_by_data = true;
                    entry.parity.retain(|start, _| *start < pkt.frag_count);
                } else if entry.frag_count != pkt.frag_count {
                    return None;
                }
                let slot = &mut entry.parts[pkt.frag_idx as usize];
                if slot.is_none() {
                    *slot = Some(pkt.payload);
                    entry.received += 1;
                }
                // Also set when no resize was needed (parts.len() happened
                // to match pkt.frag_count for a parity-created entry).
                entry.sized_by_data = true;
                entry.received == entry.frag_count as usize
            }
        };
        if complete_now {
            return self.take_completed(pkt.frame_id);
        }
        self.try_recover(pkt.frame_id)
    }

    fn take_completed(&mut self, frame_id: u32) -> Option<CompletedFrame> {
        let done = self.partials.remove(&frame_id)?;
        let mut data = Vec::new();
        for part in done.parts.iter().flatten() {
            data.extend_from_slice(part);
        }
        self.latest_completed = Some(frame_id);
        if done.keyframe {
            self.awaiting_keyframe = false;
        }
        Some(CompletedFrame {
            frame_id,
            timestamp_ms: done.timestamp_ms,
            width: done.width,
            height: done.height,
            keyframe: done.keyframe,
            data,
        })
    }

    /// XOR recovery: for each group with a stored parity packet and exactly
    /// one missing data fragment, reconstruct it (parity XOR all present).
    fn try_recover(&mut self, frame_id: u32) -> Option<CompletedFrame> {
        if !self.partials.get(&frame_id)?.sized_by_data {
            return None;
        }
        let group_starts: Vec<u16> = self
            .partials
            .get(&frame_id)
            .map(|p| p.parity.keys().copied().collect())
            .unwrap_or_default();
        for start in group_starts {
            let recovered: Option<(u16, Vec<u8>)> = (|| {
                let p = self.partials.get(&frame_id)?;
                let (group_count, orig_last, xor) = p.parity.get(&start)?;
                let end = (start + *group_count).min(p.frag_count);
                let missing: Vec<u16> = (start..end)
                    .filter(|i| p.parts[*i as usize].is_none())
                    .collect();
                if missing.len() != 1 {
                    return None;
                }
                let m = missing[0];
                let mut rec = xor.clone();
                for i in start..end {
                    if i != m {
                        if let Some(part) = &p.parts[i as usize] {
                            for (j, &b) in part.iter().enumerate() {
                                if j < rec.len() {
                                    rec[j] ^= b;
                                }
                            }
                        }
                    }
                }
                let expected = if m == p.frag_count - 1 {
                    *orig_last as usize
                } else {
                    rec.len()
                };
                rec.truncate(expected.min(rec.len()));
                Some((m, rec))
            })();
            let Some((missing_idx, payload)) = recovered else { continue };
            let complete = {
                let Some(p) = self.partials.get_mut(&frame_id) else { continue };
                if p.parts[missing_idx as usize].is_none() {
                    p.parts[missing_idx as usize] = Some(payload);
                    p.received += 1;
                }
                p.received == p.frag_count as usize
            };
            if complete {
                return self.take_completed(frame_id);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkt(frame: u32, idx: u16, count: u16, payload: &[u8]) -> VideoPacket {
        VideoPacket {
            frame_id: frame,
            timestamp_ms: 42,
            frag_idx: idx,
            frag_count: count,
            width: 640,
            height: 360,
            keyframe: frame == 1,
            fec_parity: false,
            session_id: 0,
            payload: payload.to_vec(),
        }
    }

    #[test]
    fn packet_roundtrip_and_bad_magic() {
        let p = pkt(7, 1, 3, b"hello");
        let bytes = p.encode();
        assert_eq!(VideoPacket::decode(&bytes), Some(p));
        let mut bad = bytes.clone();
        bad[0] = 0;
        assert_eq!(VideoPacket::decode(&bad), None);
        assert_eq!(VideoPacket::decode(&bytes[..10]), None);
    }

    #[test]
    fn audio_packet_roundtrip_and_magic_demux() {
        let p = AudioPacket::new(9, 1234, 77, vec![1, 2, 3, 4, 5]);
        let bytes = p.encode();
        assert_eq!(AudioPacket::decode(&bytes), Some(p.clone()));
        // Demux: video decoder must reject audio magic and vice versa.
        assert_eq!(VideoPacket::decode(&bytes), None);
        let v = pkt(1, 0, 1, b"v");
        assert_eq!(AudioPacket::decode(&v.encode()), None);
        // Lying length / bad channels rejected.
        let mut bad = bytes.clone();
        bad[22] = 7;
        assert_eq!(AudioPacket::decode(&bad), None);
        let mut bad2 = bytes;
        bad2[24] = 0xFF;
        assert_eq!(AudioPacket::decode(&bad2), None);
    }

    #[test]
    fn fec_recovers_single_loss_and_counts_parity() {
        // 2500 bytes = 3 fragments (1200+1200+100) + 1 parity packet.
        let data: Vec<u8> = (0..2500u32).map(|i| (i % 251) as u8).collect();
        let wires = fragment(0, 1, 0, 640, 360, true, &data);
        let decoded: Vec<VideoPacket> =
            wires.iter().map(|w| VideoPacket::decode(w).unwrap()).collect();
        let parity: Vec<&VideoPacket> = decoded.iter().filter(|p| p.fec_parity).collect();
        assert_eq!(parity.len(), 1);
        assert_eq!(decoded.iter().filter(|p| !p.fec_parity).count(), 3);

        // Drop fragment 1 (middle), deliver parity first (reordering): the
        // group must still complete byte-identical via XOR recovery.
        let mut r = Reassembler::new();
        let mut done = None;
        let order = [3usize, 0, 2]; // parity, frag0, frag2(last, short)
        for &i in &order {
            if let Some(c) = r.push(decoded[i].clone()) {
                done = Some(c);
            }
        }
        let done = done.expect("FEC must recover the single lost fragment");
        assert_eq!(done.data, data);
    }

    #[test]
    fn fec_cannot_recover_double_loss() {
        let data: Vec<u8> = (0..2500u32).map(|i| (i % 251) as u8).collect();
        let wires = fragment(0, 1, 0, 640, 360, true, &data);
        let decoded: Vec<VideoPacket> =
            wires.iter().map(|w| VideoPacket::decode(w).unwrap()).collect();
        let mut r = Reassembler::new();
        // Parity + only frag0: two fragments missing -> no recovery possible.
        assert!(r.push(decoded[3].clone()).is_none());
        assert!(r.push(decoded[0].clone()).is_none());
        // Delivering frag1 leaves exactly one missing (frag2): recovery on
        // data arrival completes the frame — frag2 itself never arrives.
        let done = r.push(decoded[1].clone()).expect("FEC completes after frag1");
        assert_eq!(done.data, data);
        // A late frag2 for the completed frame is ignored (stale).
        assert!(r.push(decoded[2].clone()).is_none());
    }

    #[test]
    fn fragment_emits_parity_per_group() {
        // 25_000 bytes = 21 fragments -> groups 10+10+1 -> 2 parity packets.
        let wires = fragment(0, 1, 0, 640, 360, true, &vec![7u8; 25_000]);
        let decoded: Vec<VideoPacket> =
            wires.iter().map(|w| VideoPacket::decode(w).unwrap()).collect();
        assert_eq!(decoded.iter().filter(|p| !p.fec_parity).count(), 21);
        assert_eq!(decoded.iter().filter(|p| p.fec_parity).count(), 2);
        // Parity roundtrip through flags.
        let p = decoded.iter().find(|p| p.fec_parity).unwrap();
        assert!(p.fec_parity && p.keyframe);
        assert_eq!(p.frag_count, 10);
    }

    /// Regression: a parity packet arriving AFTER its frame completed must
    /// not recreate a ghost partial whose later expiry closes the keyframe
    /// gate (this dropped most P-frames in live streams: 12/180 decoded).
    #[test]
    fn late_parity_does_not_close_gate() {
        let data1: Vec<u8> = (0..2500u32).map(|i| (i % 251) as u8).collect();
        let wires1 = fragment(0, 1, 0, 640, 360, true, &data1);
        let pkts1: Vec<VideoPacket> =
            wires1.iter().map(|w| VideoPacket::decode(w).unwrap()).collect();
        let mut r = Reassembler::new();
        let mut done = None;
        for p in &pkts1[..3] {
            done = r.push(p.clone()).or(done);
        }
        assert!(done.is_some(), "frame 1 completes on its data fragments");
        assert!(!r.awaiting_keyframe());
        // Late parity for frame 1: must be ignored completely.
        assert!(r.push(pkts1[3].clone()).is_none());
        assert!(!r.awaiting_keyframe(), "ghost parity must not close the gate");
        // Frame 2 (P-frame) now completes normally.
        let data2: Vec<u8> = (0..2500u32).map(|i| (i % 241) as u8).collect();
        let wires2 = fragment(0, 2, 33, 640, 360, false, &data2);
        let mut done2 = None;
        for w in &wires2 {
            if let Some(c) = r.push(VideoPacket::decode(w).unwrap()) {
                done2 = Some(c);
            }
        }
        assert_eq!(done2.expect("frame 2 completes").data, data2);
    }

    /// Regression: parity arriving BEFORE any data packet (reordering) must
    /// not lock the partial into the group size — the first data packet
    /// resizes it to the real frame count.
    #[test]
    fn parity_before_data_resizes_entry() {
        let data: Vec<u8> = (0..25_000u32).map(|i| (i % 251) as u8).collect();
        let wires = fragment(0, 1, 0, 640, 360, true, &data);
        let pkts: Vec<VideoPacket> =
            wires.iter().map(|w| VideoPacket::decode(w).unwrap()).collect();
        let parity_first: Vec<&VideoPacket> = pkts.iter().filter(|p| p.fec_parity).collect();
        let mut r = Reassembler::new();
        for p in &parity_first {
            assert!(r.push((*p).clone()).is_none());
        }
        let mut done = None;
        for p in pkts.iter().filter(|p| !p.fec_parity) {
            if let Some(c) = r.push(p.clone()) {
                done = Some(c);
            }
        }
        assert_eq!(done.expect("frame completes after resize").data, data);
    }

    #[test]
    fn v2_video_roundtrip_replay_and_tamper() {
        use crate::net::crypto::{
            generate_host_keypair, initiator_finish, initiator_handshake, responder_finish,
            responder_handshake, ReplayWindow,
        };
        let (privk, pubk) = generate_host_keypair().unwrap();
        let (chs, msg1) = initiator_handshake(&pubk).unwrap();
        let (shs, msg2) = responder_handshake(&privk, &msg1).unwrap();
        let client_state = initiator_finish(chs, &msg2).unwrap();
        let server_state = responder_finish(shs).unwrap();

        let pkt = pkt(1, 0, 1, b"hello-v2");
        let wire = pkt.encode_v2(7, &client_state).expect("encrypt v2");
        assert_eq!(wire.len(), V2_HEADER_LEN + pkt.payload.len() + 16);

        let mut win = ReplayWindow::new();
        let back = VideoPacket::decode_v2(&wire, &server_state, &mut win).expect("decode v2");
        assert_eq!(back, pkt);
        // Replay of the identical datagram is rejected by the window.
        assert!(VideoPacket::decode_v2(&wire, &server_state, &mut win).is_none());

        // Tampered ciphertext fails the AEAD check (fresh window).
        let mut bad = wire.clone();
        let last = bad.len() - 1;
        bad[last] ^= 1;
        let mut win2 = ReplayWindow::new();
        assert!(VideoPacket::decode_v2(&bad, &server_state, &mut win2).is_none());

        // Audio v2 roundtrip on the same connection (next seq).
        let apkt = AudioPacket::new(3, 999, 77, vec![1, 2, 3, 4, 5]);
        let awire = apkt.encode_v2(8, &client_state).expect("encrypt audio v2");
        let aback = AudioPacket::decode_v2(&awire, &server_state, &mut win).expect("decode audio v2");
        assert_eq!(aback, apkt);
    }

    #[test]
    fn fragment_then_reassemble_out_of_order() {
        let data: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
        let wires = fragment(0, 3, 100, 640, 360, true, &data);
        assert!(wires.len() > 1);
        let mut r = Reassembler::new();
        let mut done = None;
        // Reverse order stresses the reassembler.
        for w in wires.iter().rev() {
            if let Some(c) = r.push(VideoPacket::decode(w).unwrap()) {
                done = Some(c);
            }
        }
        let done = done.expect("frame must complete");
        assert_eq!(done.data, data);
        assert!(done.keyframe);
        assert_eq!((done.width, done.height), (640, 360));
    }

    #[test]
    fn incomplete_old_frame_is_dropped_for_newer() {
        let mut r = Reassembler::new();
        assert!(r.push(pkt(1, 0, 2, b"a")).is_none());
        // Non-keyframe frame 2 is gated out while awaiting a keyframe.
        for idx in 0..2 {
            assert!(r.push(pkt(2, idx, 2, b"b")).is_none());
        }
        // A fresh keyframe completes and clears the gate.
        let mut last = None;
        for idx in 0..2 {
            let mut p = pkt(3, idx, 2, b"c");
            p.keyframe = true;
            last = r.push(p);
        }
        assert!(last.is_some());
        assert!(!r.awaiting_keyframe());
        // Late fragment of frame 1 must be ignored now (behind latest_completed).
        assert!(r.push(pkt(1, 1, 2, b"a")).is_none());
    }

    #[test]
    fn singleton_parity_cannot_complete_alone() {
        let mut r = Reassembler::new();
        let parity_bytes = b"FAKE!";
        let mut parity_payload = Vec::new();
        parity_payload.extend_from_slice(&(parity_bytes.len() as u16).to_le_bytes());
        parity_payload.extend_from_slice(parity_bytes);
        let parity_pkt = VideoPacket {
            frame_id: 1,
            timestamp_ms: 42,
            frag_idx: 0,
            frag_count: 1,
            width: 640,
            height: 360,
            keyframe: true,
            fec_parity: true,
            session_id: 0,
            payload: parity_payload,
        };
        assert!(
            r.push(parity_pkt).is_none(),
            "parity-only singleton must not complete"
        );
        let data_pkt = VideoPacket {
            frame_id: 1,
            timestamp_ms: 42,
            frag_idx: 0,
            frag_count: 1,
            width: 640,
            height: 360,
            keyframe: true,
            fec_parity: false,
            session_id: 0,
            payload: b"HELLO".to_vec(),
        };
        let done = r
            .push(data_pkt)
            .expect("data packet must complete the frame");
        assert_eq!(done.data, b"HELLO".to_vec());
    }

    #[test]
    fn parity_cap() {
        let mut r = Reassembler::new();
        let cap = MAX_FRAGS_PER_FRAME / FEC_GROUP_SIZE + 1;
        for i in 0..1000u16 {
            let start = i * FEC_GROUP_SIZE as u16;
            let mut payload = Vec::new();
            payload.extend_from_slice(&4u16.to_le_bytes());
            payload.extend_from_slice(b"xxxx");
            let pkt = VideoPacket {
                frame_id: 1,
                timestamp_ms: 42,
                frag_idx: start,
                frag_count: FEC_GROUP_SIZE as u16,
                width: 640,
                height: 360,
                keyframe: true,
                fec_parity: true,
                session_id: 0,
                payload,
            };
            assert!(r.push(pkt).is_none());
        }
        let partial = r.partials.get(&1).expect("partial must exist");
        assert!(partial.parity.len() <= cap);
    }

    #[test]
    fn gamepad_input_event_serde_roundtrip() {
        let ev = InputEvent::Gamepad {
            buttons: 0xF7FF,
            left_trigger: 128,
            right_trigger: 255,
            thumb_lx: -32768,
            thumb_ly: 32767,
            thumb_rx: 16384,
            thumb_ry: -16384,
        };
        let v = serde_json::to_value(&ev).unwrap();
        assert_eq!(v["kind"], "gamepad");
        assert_eq!(v["buttons"], 0xF7FF);
        assert_eq!(v["left_trigger"], 128);
        assert_eq!(v["right_trigger"], 255);
        assert_eq!(v["thumb_lx"], -32768);
        assert_eq!(v["thumb_ly"], 32767);
        assert_eq!(v["thumb_rx"], 16384);
        assert_eq!(v["thumb_ry"], -16384);
        let back: InputEvent = serde_json::from_value(v).unwrap();
        assert_eq!(back, ev);
    }

    #[test]
    fn set_fps_and_set_bitrate_serde_roundtrip() {
        let fps_msg = ControlMsg::SetFps { fps: 120 };
        let fps_json = serde_json::to_string(&fps_msg).unwrap();
        assert!(fps_json.contains(r#""type":"set_fps""#), "{fps_json}");
        assert!(fps_json.contains(r#""fps":120"#), "{fps_json}");
        let fps_back: ControlMsg = serde_json::from_str(&fps_json).unwrap();
        assert!(matches!(fps_back, ControlMsg::SetFps { fps: 120 }));

        let br_msg = ControlMsg::SetBitrate { bitrate_mbps: 20 };
        let br_json = serde_json::to_string(&br_msg).unwrap();
        assert!(br_json.contains(r#""type":"set_bitrate""#), "{br_json}");
        assert!(br_json.contains(r#""bitrate_mbps":20"#), "{br_json}");
        let br_back: ControlMsg = serde_json::from_str(&br_json).unwrap();
        assert!(matches!(br_back, ControlMsg::SetBitrate { bitrate_mbps: 20 }));
    }

    #[test]
    fn file_transfer_msgs_serde_roundtrip() {
        let begin = ControlMsg::FileBegin {
            id: "0123456789abcdef".into(),
            name: "report.pdf".into(),
            size: 200_000,
            from_client: false,
        };
        let json = serde_json::to_string(&begin).unwrap();
        assert!(json.contains(r#""type":"file_begin""#), "{json}");
        assert!(json.contains(r#""from_client":false"#), "{json}");
        assert!(json.contains(r#""size":200000"#), "{json}");
        assert!(matches!(
            serde_json::from_str::<ControlMsg>(&json).unwrap(),
            ControlMsg::FileBegin { size: 200_000, from_client: false, .. }
        ));

        let chunk = ControlMsg::FileChunk {
            id: "0123456789abcdef".into(),
            data_b64: b64_encode(&[1, 2, 3, 250]),
        };
        let json = serde_json::to_string(&chunk).unwrap();
        assert!(json.contains(r#""type":"file_chunk""#), "{json}");
        match serde_json::from_str::<ControlMsg>(&json).unwrap() {
            ControlMsg::FileChunk { id, data_b64 } => {
                assert_eq!(id, "0123456789abcdef");
                assert_eq!(b64_decode(&data_b64).unwrap(), vec![1, 2, 3, 250]);
            }
            other => panic!("unexpected {other:?}"),
        }

        let end = ControlMsg::FileEnd { id: "0123456789abcdef".into() };
        let json = serde_json::to_string(&end).unwrap();
        assert!(json.contains(r#""type":"file_end""#), "{json}");
        assert!(matches!(
            serde_json::from_str::<ControlMsg>(&json).unwrap(),
            ControlMsg::FileEnd { .. }
        ));
    }

    #[test]
    fn b64_helpers_roundtrip_and_reject_garbage() {
        assert_eq!(b64_encode(b""), "");
        assert_eq!(b64_encode(b"hello"), "aGVsbG8=");
        assert_eq!(b64_decode("aGVsbG8=").unwrap(), b"hello".to_vec());
        // Whitespace tolerated, garbage rejected.
        assert_eq!(b64_decode("aGVs bG8=\n").unwrap(), b"hello".to_vec());
        assert!(b64_decode("!!not-base64!!").is_err());
        // 32 KiB sender chunk roundtrips and stays under the TCP line cap.
        let data: Vec<u8> = (0..32 * 1024u32).map(|i| (i % 251) as u8).collect();
        let enc = b64_encode(&data);
        assert!(enc.len() < MAX_TCP_LINE, "encoded chunk too long: {}", enc.len());
        assert_eq!(b64_decode(&enc).unwrap(), data);
    }

    #[test]
    fn sanitize_received_file_name_strips_directories() {
        let f = |n: &str| sanitize_received_file_name(n).and_then(|s| s.into_string().ok());
        assert_eq!(f("report.pdf").as_deref(), Some("report.pdf"));
        assert_eq!(f(r"C:\evil\..\..\report.pdf").as_deref(), Some("report.pdf"));
        assert_eq!(f("/etc/passwd").as_deref(), Some("passwd"));
        assert_eq!(f(""), None);
        assert_eq!(f("   "), None);
        assert_eq!(f("."), None);
        assert_eq!(f(".."), None);
        assert_eq!(f(r"..\.."), None);
    }
}
