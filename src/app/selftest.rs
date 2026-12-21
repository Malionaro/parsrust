//! `parsrust selftest`: codec roundtrip + fragmentation/reassembly + UDP loopback.
//! No window, no screen capture — safe for CI.

use crate::capture::{FrameSource, TestPatternSource};
use crate::codec::{VideoDecoder, VideoEncoder};
use crate::host::bind_udp;
use crate::protocol::{fragment, Reassembler, VideoPacket};
use anyhow::{bail, Context, Result};

pub fn run() -> Result<()> {
    // 1) Codec roundtrip on synthetic frames (1 IDR + 2 P-frames, reference chain).
    let mut src = TestPatternSource::new(256, 192);
    let frame1 = src.next_frame(false)?.context("test pattern frame 1")?;
    let frame2 = src.next_frame(false)?.context("test pattern frame 2")?;
    let frame3 = src.next_frame(false)?.context("test pattern frame 3")?;

    let mut enc = VideoEncoder::new(2_000_000, 30)?;
    let (bytes1, key1) = enc.encode(&frame1)?;
    let (bytes2, _) = enc.encode(&frame2)?;
    let (bytes3, _) = enc.encode(&frame3)?;
    if bytes1.is_empty() || !key1 {
        bail!("first encoded frame must be a non-empty keyframe");
    }
    let mut dec = VideoDecoder::new()?;
    let out1 = dec.decode(&bytes1).context("decode IDR")?;
    if (out1.width, out1.height) != (256, 192) {
        bail!("decoded size {}x{} != 256x192", out1.width, out1.height);
    }
    let distinct: std::collections::HashSet<u8> = out1.rgba.iter().step_by(7).copied().collect();
    if distinct.len() < 8 {
        bail!("decoded frame looks degenerate ({} distinct sampled values)", distinct.len());
    }
    // P-frames must decode in sequence (frame2 is the reference for frame3).
    dec.decode(&bytes2).context("decode P frame 2")?;
    dec.decode(&bytes3).context("decode P frame 3")?;
    println!("PASS codec roundtrip ({} encoded bytes, keyframe)", bytes1.len());

    // 2) Fragmentation + reassembly: gate, order, wrong-session filter.
    let session = 42u32;
    let wires1 = fragment(session, 1, 0, frame1.width, frame1.height, true, &bytes1);
    let wires2 = fragment(session, 2, 150, frame2.width, frame2.height, false, &bytes2);
    let mut r = Reassembler::with_session(session);

    let mut wrong = VideoPacket::decode(&wires1[0]).context("packet decode")?;
    wrong.session_id = 999;
    if r.push(wrong).is_some() {
        bail!("packet with wrong session_id was accepted");
    }
    // P-frame before any IDR completes: gated out.
    for w in &wires2 {
        if r.push(VideoPacket::decode(w).context("packet decode")?).is_some() {
            bail!("P-frame completed before IDR (keyframe gate broken)");
        }
    }
    // IDR (reversed fragment order) completes and opens the gate.
    let mut got1 = None;
    for w in wires1.iter().rev() {
        if let Some(c) = r.push(VideoPacket::decode(w).context("packet decode")?) {
            got1 = Some(c);
        }
    }
    if got1.context("IDR never reassembled")?.data != bytes1 {
        bail!("reassembled IDR bytes differ");
    }
    // Now the P-frame (reversed) completes.
    let mut got2 = None;
    for w in wires2.iter().rev() {
        if let Some(c) = r.push(VideoPacket::decode(w).context("packet decode")?) {
            got2 = Some(c);
        }
    }
    if got2.context("P-frame never reassembled after IDR")?.data != bytes2 {
        bail!("reassembled P-frame bytes differ");
    }
    println!("PASS fragmentation + reassembly + session filter + keyframe gate");

    // 3) UDP loopback: send IDR -> P -> P, reassemble + decode in order.
    let rx = std::net::UdpSocket::bind("127.0.0.1:0")?;
    rx.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    let rx_addr = rx.local_addr()?;
    let tx = bind_udp()?;
    for w in &wires1 {
        tx.send_to(w, rx_addr)?;
    }
    for w in &wires2 {
        tx.send_to(w, rx_addr)?;
    }
    for w in &fragment(session, 3, 200, frame3.width, frame3.height, false, &bytes3) {
        tx.send_to(w, rx_addr)?;
    }
    let mut r4 = Reassembler::with_session(session);
    let mut dec4 = VideoDecoder::new()?;
    let mut buf = vec![0u8; 4096];
    let mut last: Option<crate::capture::RawFrame> = None;
    let mut completed = 0u32;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline && completed < 3 {
        let Ok((n, _)) = rx.recv_from(&mut buf) else { continue };
        if let Some(pkt) = VideoPacket::decode(&buf[..n]) {
            if let Some(c) = r4.push(pkt) {
                completed += 1;
                if let Some(f) = dec4.decode(&c.data) {
                    last = Some(f);
                }
            }
        }
    }
    if completed < 3 {
        bail!("UDP loopback completed only {completed}/3 frames");
    }
    let out3 = last.context("UDP last frame decode")?;
    if (out3.width, out3.height) != (256, 192) {
        bail!("UDP decoded size mismatch {}x{}", out3.width, out3.height);
    }
    println!("PASS udp loopback (3 frames in order, decoded {}x{})", out3.width, out3.height);

    println!("SELFTEST OK");
    Ok(())
}
