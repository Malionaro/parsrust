//! H.264 encode/decode via openh264 (pure-Rust bindings, Cisco OpenH264 source bundled).

use crate::capture::RawFrame;
use anyhow::{Context, Result};
use openh264::decoder::Decoder;
use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, RateControlMode, UsageType};
use openh264::formats::{RgbaSliceU8, YUVBuffer, YUVSource};
use openh264::OpenH264API;

/// Encoder backend selection (`--encoder`). `Auto` tries NVENC on
/// Windows/x86_64 and falls back to openh264 software with a log line.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum EncoderMode {
    #[default]
    Auto,
    Nvenc,
    Software,
}

impl EncoderMode {
    pub fn parse(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "nvenc" => Ok(Self::Nvenc),
            "openh264" | "software" => Ok(Self::Software),
            _ => anyhow::bail!("unknown --encoder '{s}' (auto|nvenc|openh264)"),
        }
    }
}

enum Backend {
    Software { enc: Encoder, yuv: Option<YUVBuffer> },
    #[cfg(all(windows, target_arch = "x86_64"))]
    Nvenc { enc: rusty_nvenc::Encoder, nv12: Vec<u8> },
}

pub struct VideoEncoder {
    backend: Option<Backend>,
    mode: EncoderMode,
    dims: (u32, u32),
    bitrate_bps: u32,
    fps: u32,
    pending_force: bool,
    frame_no: u64,
}

/// Convert tight RGBA8 to NV12 (BT.601 limited-range, 2x2-averaged chroma).
/// Output layout: w*h luma bytes, then w*h/2 interleaved chroma bytes.
pub fn rgba_to_nv12(frame: &RawFrame, out: &mut Vec<u8>) {
    let (w, h) = (frame.width as usize, frame.height as usize);
    out.resize(w * h * 3 / 2, 0);
    let px = |x: usize, y: usize| -> (i32, i32, i32) {
        let i = (y * w + x) * 4;
        (
            frame.rgba[i] as i32,
            frame.rgba[i + 1] as i32,
            frame.rgba[i + 2] as i32,
        )
    };
    let clamp = |v: i32, lo: i32, hi: i32| v.clamp(lo, hi);
    for y in 0..h {
        for x in 0..w {
            let (r, g, b) = px(x, y);
            out[y * w + x] = clamp(16 + ((66 * r + 129 * g + 25 * b + 128) >> 8), 16, 235) as u8;
        }
    }
    let uv_start = w * h;
    for by in 0..h / 2 {
        for bx in 0..w / 2 {
            let (mut sr, mut sg, mut sb) = (0i32, 0i32, 0i32);
            for dy in 0..2 {
                for dx in 0..2 {
                    let (r, g, b) = px(bx * 2 + dx, by * 2 + dy);
                    sr += r;
                    sg += g;
                    sb += b;
                }
            }
            let (r, g, b) = (sr / 4, sg / 4, sb / 4);
            let u = clamp(128 + ((-38 * r - 74 * g + 112 * b + 128) >> 8), 16, 240) as u8;
            let v = clamp(128 + ((112 * r - 94 * g - 18 * b + 128) >> 8), 16, 240) as u8;
            let i = uv_start + (by * w + bx * 2);
            out[i] = u;
            out[i + 1] = v;
        }
    }
}

fn build_encoder(bitrate_bps: u32, fps: u32) -> Result<Encoder> {
    let config = EncoderConfig::new()
        .bitrate(BitRate::from_bps(bitrate_bps.max(100_000)))
        .max_frame_rate(FrameRate::from_hz(fps.max(1) as f32))
        .usage_type(UsageType::ScreenContentRealTime)
        .rate_control_mode(RateControlMode::Bitrate)
        .intra_frame_period(openh264::encoder::IntraFramePeriod::from_num_frames(
            (fps * 2).max(1),
        ))
        // Screen-content mode rejects these and floods stderr with
        // ParamValidation warnings on every encoder creation.
        .adaptive_quantization(false)
        .background_detection(false);
    Ok(Encoder::with_api_config(OpenH264API::from_source(), config)
        .context("openh264 encoder init")?)
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn build_nvenc(w: u32, h: u32, bitrate_bps: u32, fps: u32) -> Result<rusty_nvenc::Encoder> {
    use rusty_nvenc::{Config, Preset, RateControl, Tuning};
    let mut cfg = Config::h264(w, h);
    cfg.frame_rate = (fps.max(1), 1);
    // P3 (not P1): P1's poor prediction made 40-80 KB P-frames at 720p,
    // whose 70-packet bursts overflowed receiver buffers on loopback.
    cfg.preset = Preset::P3;
    cfg.tuning = Tuning::UltraLowLatency;
    // VBV capped at one frame of bits: no frame-size spikes beyond budget.
    let mut br = rusty_nvenc::Bitrate::new(bitrate_bps.max(100_000));
    br.vbv_buffer_size = br.one_frame_vbv((fps.max(1), 1));
    cfg.rate_control = RateControl::Cbr(br);
    cfg.gop_length = Some(Config::INFINITE_GOP); // IDR only on demand (wrapper paces ~2 s)
    cfg.b_frames = Some(0);
    cfg.zero_reorder_delay = Some(true);
    cfg.output_delay = Some(0); // packet returned by the same encode() call
    rusty_nvenc::Encoder::new(&cfg).context("NVENC session init")
}

impl VideoEncoder {
    /// Software encoder (deterministic; used by tests/selftest).
    pub fn new(bitrate_bps: u32, fps: u32) -> Result<Self> {
        Self::with_mode(EncoderMode::Software, bitrate_bps, fps)
    }

    pub fn with_mode(mode: EncoderMode, bitrate_bps: u32, fps: u32) -> Result<Self> {
        Ok(Self {
            backend: None,
            mode,
            dims: (0, 0),
            bitrate_bps: bitrate_bps.max(100_000),
            fps,
            pending_force: false,
            frame_no: 0,
        })
    }

    /// Eager variant used by the host (dims known from the capture source):
    /// explicit `--encoder nvenc` fails here instead of at the first frame.
    pub fn with_mode_and_dims(
        mode: EncoderMode,
        bitrate_bps: u32,
        fps: u32,
        w: u32,
        h: u32,
    ) -> Result<Self> {
        let mut s = Self::with_mode(mode, bitrate_bps, fps)?;
        s.init_backend(w, h)?;
        Ok(s)
    }

    pub fn backend_name(&self) -> &'static str {
        match &self.backend {
            #[cfg(all(windows, target_arch = "x86_64"))]
            Some(Backend::Nvenc { .. }) => "NVENC (H.264, GPU)",
            Some(Backend::Software { .. }) => "openh264 (Software)",
            None => "nicht initialisiert",
        }
    }

    fn init_backend(&mut self, w: u32, h: u32) -> Result<()> {
        self.dims = (w, h);
        #[cfg(all(windows, target_arch = "x86_64"))]
        if self.mode != EncoderMode::Software {
            match build_nvenc(w, h, self.bitrate_bps, self.fps) {
                Ok(enc) => {
                    self.backend = Some(Backend::Nvenc { enc, nv12: Vec::new() });
                    self.pending_force = true;
                    return Ok(());
                }
                Err(e) => {
                    if self.mode == EncoderMode::Nvenc {
                        return Err(e).context("NVENC requested but unavailable");
                    }
                    eprintln!("NVENC nicht verfuegbar ({e:#}), Fallback: openh264 (Software)");
                }
            }
        }
        #[cfg(not(all(windows, target_arch = "x86_64")))]
        if self.mode == EncoderMode::Nvenc {
            anyhow::bail!("NVENC requested but this build/platform has no NVENC support");
        }
        self.backend = Some(Backend::Software {
            enc: build_encoder(self.bitrate_bps, self.fps)?,
            yuv: None,
        });
        self.pending_force = true;
        Ok(())
    }

    /// Returns (Annex-B bytes, is_keyframe). Empty bytes = nothing to send
    /// this tick (only possible if a backend buffers; ours are configured
    /// for zero-delay output, so this is a safety path).
    pub fn encode(&mut self, frame: &RawFrame) -> Result<(Vec<u8>, bool)> {
        if self.backend.is_none() {
            self.init_backend(frame.width, frame.height)?;
        }
        let dims = (frame.width, frame.height);
        if self.dims != dims {
            // Neither backend switches resolution dynamically: rebuild.
            self.backend = None;
            self.init_backend(dims.0, dims.1)?;
        }
        let periodic = self.fps > 0 && self.frame_no % (2 * self.fps as u64).max(1) == 0;
        let force = self.pending_force || periodic;

        let result = match self.backend.as_mut().expect("backend initialized") {
            Backend::Software { enc, yuv } => {
                if yuv.is_none() {
                    *yuv = Some(YUVBuffer::new(dims.0 as usize, dims.1 as usize));
                }
                if force {
                    enc.force_intra_frame();
                }
                let yuv_buf = yuv.as_mut().expect("yuv just created");
                yuv_buf.read_rgba8(RgbaSliceU8::new(
                    &frame.rgba,
                    (dims.0 as usize, dims.1 as usize),
                ));
                let stream = enc.encode(yuv_buf).context("openh264 encode")?;
                let bytes = stream.to_vec();
                let is_key = matches!(
                    stream.frame_type(),
                    openh264::encoder::FrameType::IDR | openh264::encoder::FrameType::I
                ) || nal_is_idr(&bytes);
                Ok((bytes, is_key))
            }
            #[cfg(all(windows, target_arch = "x86_64"))]
            Backend::Nvenc { enc, nv12 } => {
                if dims.0 % 2 != 0 || dims.1 % 2 != 0 {
                    anyhow::bail!("NVENC needs even dimensions, got {dims:?}");
                }
                rgba_to_nv12(frame, nv12);
                let mut f = rusty_nvenc::Frame::from_nv12(nv12, dims.0, dims.1, self.frame_no)
                    .context("NVENC frame")?;
                f.force_keyframe = force;
                match enc.encode(&f).context("NVENC encode")? {
                    Some(pkt) => Ok((pkt.data, pkt.keyframe)),
                    None => Ok((Vec::new(), false)),
                }
            }
        };
        if let Ok((bytes, _)) = &result {
            if !bytes.is_empty() {
                self.pending_force = false;
                self.frame_no += 1;
            }
        }
        result
    }

    /// Force the next encoded frame to be an IDR (client keyframe request).
    pub fn force_keyframe(&mut self) {
        self.pending_force = true;
    }

    pub fn bitrate_bps(&self) -> u32 {
        self.bitrate_bps
    }

    pub fn fps(&self) -> u32 {
        self.fps
    }

    /// Change target framerate at runtime (UI slider): the encoder rebuilds
    /// on the next frame (dims reset) with the new frame-rate config; the
    /// host pacing loop reads the same value from its atomic.
    pub fn set_fps(&mut self, fps: u32) {
        let fps = fps.max(1);
        if fps != self.fps {
            self.fps = fps;
            self.dims = (0, 0);
        }
    }

    /// Change target bitrate at runtime (adaptive bitrate loop).
    /// NVENC: in-place `reconfigure` (no IDR, no rebuild).
    /// Software: rebuild on next encode (next frame is an IDR there).
    pub fn set_bitrate(&mut self, bps: u32) -> Result<()> {
        let bps = bps.max(100_000);
        if bps == self.bitrate_bps {
            return Ok(());
        }
        #[cfg(all(windows, target_arch = "x86_64"))]
        if let Some(Backend::Nvenc { enc, .. }) = &mut self.backend {
            let fps = self.fps.max(1);
            let mut br = rusty_nvenc::Bitrate::new(bps);
            br.vbv_buffer_size = br.one_frame_vbv((fps, 1));
            enc.reconfigure(rusty_nvenc::RateControl::Cbr(br))
                .context("NVENC reconfigure")?;
            self.bitrate_bps = bps;
            return Ok(());
        }
        self.bitrate_bps = bps;
        // Next encode sees dims mismatch and rebuilds with the new bitrate.
        self.dims = (0, 0);
        Ok(())
    }
}

pub struct VideoDecoder {
    dec: Decoder,
}

impl VideoDecoder {
    pub fn new() -> Result<Self> {
        Ok(Self { dec: Decoder::new().context("openh264 decoder init")? })
    }

    /// Decode one reassembled Annex-B frame. Returns None if more data is needed / packet damaged.
    pub fn decode(&mut self, data: &[u8]) -> Option<RawFrame> {
        match self.dec.decode(data) {
            Ok(Some(yuv)) => {
                let (w, h) = yuv.dimensions();
                let mut rgba = vec![0u8; w * h * 4];
                yuv.write_rgba8(&mut rgba);
                Some(RawFrame::new(w as u32, h as u32, rgba))
            }
            Ok(None) => None,
            Err(_) => None,
        }
    }
}

/// Annex-B scan: true if any NAL unit is an IDR slice (type 5).
pub fn nal_is_idr(data: &[u8]) -> bool {
    let mut i = 0;
    while i + 3 < data.len() {
        // Start code: 00 00 01 or 00 00 00 01
        let sc_len = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            3
        } else if i + 4 <= data.len() && data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 0 && data[i + 3] == 1 {
            4
        } else {
            i += 1;
            continue;
        };
        if i + sc_len < data.len() && data[i + sc_len] & 0x1f == 5 {
            return true;
        }
        i += sc_len;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{FrameSource, TestPatternSource};

    #[test]
    fn encode_decode_roundtrip() {
        let mut src = TestPatternSource::new(128, 96);
        let frame = src.next_frame(false).unwrap().unwrap();
        let mut enc = VideoEncoder::new(2_000_000, 30).unwrap();
        let (bytes, is_key) = enc.encode(&frame).unwrap();
        assert!(!bytes.is_empty());
        assert!(is_key, "first frame must be a keyframe");
        assert!(nal_is_idr(&bytes));

        let mut dec = VideoDecoder::new().unwrap();
        let out = dec.decode(&bytes).expect("must decode first frame");
        assert_eq!((out.width, out.height), (128, 96));
        // Not all black / all one colour: pattern survived the roundtrip.
        let hash: u64 = out.rgba.iter().step_by(997).map(|&b| b as u64).sum();
        assert!(hash > 0);
        let distinct: std::collections::HashSet<u8> = out.rgba.iter().step_by(13).copied().collect();
        assert!(distinct.len() > 4, "decoded frame looks degenerate: {distinct:?}");

        // Second (delta) frame also decodes, keyframe flag is a plain bool via scanner.
        let frame2 = src.next_frame(false).unwrap().unwrap();
        let (bytes2, _) = enc.encode(&frame2).unwrap();
        assert!(dec.decode(&bytes2).is_some());
    }

    /// Issue #4 spike (hardware-gated): NVENC session on a real NVIDIA GPU
    /// must produce an Annex-B IDR packet (with SPS/PPS) that the existing
    /// openh264 decoder can decode. Run on the GTX 1660 PC with:
    ///   cargo test --lib nvenc_spike -- --ignored --nocapture
    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    #[ignore = "needs NVIDIA GPU + driver (NVENC); run with --ignored on the target PC"]
    fn nvenc_spike_encode_decode() {
        use rusty_nvenc::{Config, Encoder, Frame, Preset, RateControl, Tuning};

        fn nal_types(data: &[u8]) -> Vec<u8> {
            let mut out = Vec::new();
            let mut i = 0;
            while i + 3 < data.len() {
                let sc = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
                    Some(3)
                } else if i + 4 <= data.len()
                    && data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 0 && data[i + 3] == 1
                {
                    Some(4)
                } else {
                    None
                };
                if let Some(sc) = sc {
                    if i + sc < data.len() {
                        out.push(data[i + sc] & 0x1f);
                    }
                    i += sc;
                } else {
                    i += 1;
                }
            }
            out
        }

        let (w, h) = (320u32, 240u32);
        let mut cfg = Config::h264(w, h);
        cfg.frame_rate = (30, 1);
        cfg.preset = Preset::P1;
        cfg.tuning = Tuning::UltraLowLatency;
        cfg.rate_control = RateControl::cbr(2_000_000);
        cfg.gop_length = Some(Config::INFINITE_GOP);
        cfg.b_frames = Some(0);
        cfg.zero_reorder_delay = Some(true);
        cfg.output_delay = Some(0);

        let mut enc = Encoder::new(&cfg).expect("NVENC session init");
        // Flat NV12 frame (w*h luma + w*h/2 chroma), mid-grey.
        let nv12 = vec![128u8; (w * h * 3 / 2) as usize];
        let mut frame = Frame::from_nv12(&nv12, w, h, 0).expect("nv12 frame");
        frame.force_keyframe = true;
        let pkt = enc
            .encode(&frame)
            .expect("nvenc encode")
            .expect("packet in same call (output_delay=0)");
        assert!(pkt.keyframe, "first forced frame must be keyframe");
        let types = nal_types(&pkt.data);
        assert!(types.contains(&5), "IDR slice missing, NALs: {types:?}");
        assert!(types.contains(&7), "SPS missing in IDR packet, NALs: {types:?}");
        assert!(types.contains(&8), "PPS missing in IDR packet, NALs: {types:?}");

        let mut dec = VideoDecoder::new().unwrap();
        let out = dec.decode(&pkt.data).expect("openh264 decodes NVENC frame");
        assert_eq!((out.width, out.height), (w, h));
        println!("NVENC SPIKE OK: {} bytes, NALs {types:?}", pkt.data.len());

        // Size probe at streaming resolution/content (burst-loss diagnosis):
        // a 720p test-pattern frame + one P-frame at 10 Mbit/s CBR.
        let mut src = crate::capture::TestPatternSource::new(1280, 720);
        let mut cfg2 = Config::h264(1280, 720);
        cfg2.frame_rate = (30, 1);
        cfg2.preset = Preset::P3;
        cfg2.tuning = Tuning::UltraLowLatency;
        let mut br2 = rusty_nvenc::Bitrate::new(10_000_000);
        br2.vbv_buffer_size = br2.one_frame_vbv((30, 1));
        cfg2.rate_control = RateControl::Cbr(br2);
        cfg2.gop_length = Some(Config::INFINITE_GOP);
        cfg2.b_frames = Some(0);
        cfg2.zero_reorder_delay = Some(true);
        cfg2.output_delay = Some(0);
        let mut enc2 = Encoder::new(&cfg2).expect("NVENC 720p session");
        let mut nv12 = Vec::new();
        for i in 0..6u64 {
            let f = src.next_frame(false).unwrap().unwrap();
            rgba_to_nv12(&f, &mut nv12);
            let mut fr = Frame::from_nv12(&nv12, 1280, 720, i).unwrap();
            fr.force_keyframe = i == 0;
            match enc2.encode(&fr).unwrap() {
                Some(p) => println!(
                    "NVENC720 frame {i}: {} bytes keyframe={}",
                    p.data.len(),
                    p.keyframe
                ),
                None => println!("NVENC720 frame {i}: None (no packet this call)"),
            }
        }
    }

    #[test]
    fn rgba_to_nv12_solid_colors() {
        // 2x2 solid red.
        let red = RawFrame::new(2, 2, vec![255, 0, 0, 255].repeat(4));
        let mut out = Vec::new();
        rgba_to_nv12(&red, &mut out);
        assert_eq!(out.len(), 6); // 4 luma + 1 UV pair
        assert!(out[..4].iter().all(|&y| (75..=88).contains(&y)), "red Y: {:?}", &out[..4]);
        assert!((84..=96).contains(&out[4]), "red U: {}", out[4]);
        assert!((234..=240).contains(&out[5]), "red V: {}", out[5]);
        // White -> Y~235, UV~128. Black -> Y=16, UV~128.
        let white = RawFrame::new(2, 2, vec![255, 255, 255, 255].repeat(4));
        rgba_to_nv12(&white, &mut out);
        assert!(out[..4].iter().all(|&y| y >= 230), "white Y: {:?}", &out[..4]);
        assert!((124..=132).contains(&out[4]) && (124..=132).contains(&out[5]), "white UV");
        let black = RawFrame::new(2, 2, vec![0, 0, 0, 255].repeat(4));
        rgba_to_nv12(&black, &mut out);
        assert!(out[..4].iter().all(|&y| y == 16), "black Y: {:?}", &out[..4]);
    }

    #[test]
    fn set_bitrate_rebuilds_and_still_decodes() {
        let mut src = TestPatternSource::new(128, 96);
        let f1 = src.next_frame(false).unwrap().unwrap();
        let mut enc = VideoEncoder::new(4_000_000, 30).unwrap();
        let (b1, _) = enc.encode(&f1).unwrap();
        enc.set_bitrate(500_000).unwrap();
        assert_eq!(enc.bitrate_bps(), 500_000);
        let f2 = src.next_frame(false).unwrap().unwrap();
        let (b2, k2) = enc.encode(&f2).unwrap();
        assert!(k2, "first frame after bitrate rebuild must be IDR");
        let mut dec = VideoDecoder::new().unwrap();
        assert!(dec.decode(&b1).is_some());
        let out = dec.decode(&b2).expect("decode after bitrate change");
        assert_eq!((out.width, out.height), (128, 96));
    }

    #[test]
    fn nal_idr_scanner() {
        assert!(nal_is_idr(&[0, 0, 0, 1, 0x65, 1, 2, 3])); // IDR slice, 4-byte SC
        assert!(!nal_is_idr(&[0, 0, 1, 0x41, 1, 2, 3])); // non-IDR slice, 3-byte SC
        assert!(nal_is_idr(&[0, 0, 1, 0x67, 0, 0, 1, 0x65])); // SPS then IDR
        assert!(!nal_is_idr(&[]));
    }
}
