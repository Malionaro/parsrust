//! Wire protocol: TCP control (JSON lines) + UDP video packets (binary header).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

pub const DEFAULT_PORT: u16 = 47990;
pub const VIDEO_MAGIC: u32 = 0x5053_5231; // "PSR1"
pub const HEADER_LEN: usize = 32;
pub const MAX_PAYLOAD: usize = 1200;
/// Hard caps against hostile/buggy senders (Advisor P0): never allocate unboundedly.
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_FRAGS_PER_FRAME: usize = MAX_FRAME_BYTES.div_ceil(MAX_PAYLOAD);
pub const MAX_PARTIAL_FRAMES: usize = 8;
pub const MAX_TCP_LINE: usize = 65_536;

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
    },
    Reject {
        message: String,
    },
    Input {
        event: InputEvent,
    },
    RequestKeyframe,
    Stats {
        fps: f32,
        frames_sent: u64,
        bytes_sent: u64,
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
    MouseWheel { dx: f32, dy: f32 },
    MouseLeave,
    Key { key: RemoteKey, pressed: bool },
    ReleaseAll,
}

pub fn write_msg(w: &mut TcpStream, msg: &ControlMsg) -> std::io::Result<()> {
    let mut line = serde_json::to_string(msg).expect("control msg serializes");
    line.push('\n');
    w.write_all(line.as_bytes())?;
    w.flush()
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
//    24  flags u8 (bit0 = keyframe)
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
        out.push(self.keyframe as u8);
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
        if payload_len > MAX_PAYLOAD || HEADER_LEN + payload_len > bytes.len() {
            return None;
        }
        Some(VideoPacket {
            frame_id: u32::from_le_bytes(bytes[4..8].try_into().ok()?),
            timestamp_ms: u64::from_le_bytes(bytes[8..16].try_into().ok()?),
            frag_idx: u16::from_le_bytes(bytes[16..18].try_into().ok()?),
            frag_count: u16::from_le_bytes(bytes[18..20].try_into().ok()?),
            width: u16::from_le_bytes(bytes[20..22].try_into().ok()?),
            height: u16::from_le_bytes(bytes[22..24].try_into().ok()?),
            keyframe: bytes[24] & 1 == 1,
            session_id: u32::from_le_bytes(bytes[28..32].try_into().ok()?),
            payload: bytes[HEADER_LEN..HEADER_LEN + payload_len].to_vec(),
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
    if data.len() > MAX_FRAME_BYTES {
        // Caller guards this; never emit a frame the receiver would reject anyway.
        eprintln!("fragment: frame too large ({} bytes), dropped", data.len());
        return Vec::new();
    }
    let chunks: Vec<&[u8]> = data.chunks(MAX_PAYLOAD).collect();
    let count = chunks.len().max(1) as u16;
    chunks
        .into_iter()
        .enumerate()
        .map(|(i, c)| {
            VideoPacket {
                frame_id,
                timestamp_ms,
                frag_idx: i as u16,
                frag_count: count,
                width: width as u16,
                height: height as u16,
                keyframe,
                session_id,
                payload: c.to_vec(),
            }
            .encode()
        })
        .collect()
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
        if !stale.is_empty() {
            self.awaiting_keyframe = true;
        }
        for id in stale {
            self.partials.remove(&id);
            self.dropped_frames += 1;
        }

        if pkt.frag_count == 0
            || pkt.frag_idx >= pkt.frag_count
            || pkt.frag_count as usize > MAX_FRAGS_PER_FRAME
        {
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
        if self.latest_completed.map(|lc| pkt.frame_id < lc).unwrap_or(false) {
            return None;
        }
        let entry = self.partials.entry(pkt.frame_id).or_insert_with(|| Partial {
            frag_count: pkt.frag_count,
            keyframe: pkt.keyframe,
            width: pkt.width as u32,
            height: pkt.height as u32,
            timestamp_ms: pkt.timestamp_ms,
            parts: vec![None; pkt.frag_count as usize],
            received: 0,
            first_seen: now,
        });
        if entry.frag_count != pkt.frag_count {
            return None;
        }
        let slot = &mut entry.parts[pkt.frag_idx as usize];
        if slot.is_none() {
            *slot = Some(pkt.payload);
            entry.received += 1;
        }
        if entry.received == entry.frag_count as usize {
            let done = self.partials.remove(&pkt.frame_id).expect("just inserted");
            let mut data = Vec::new();
            for part in done.parts.iter().flatten() {
                data.extend_from_slice(part);
            }
            self.latest_completed = Some(pkt.frame_id);
            if done.keyframe {
                self.awaiting_keyframe = false;
            }
            return Some(CompletedFrame {
                frame_id: pkt.frame_id,
                timestamp_ms: done.timestamp_ms,
                width: done.width,
                height: done.height,
                keyframe: done.keyframe,
                data,
            });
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
}
