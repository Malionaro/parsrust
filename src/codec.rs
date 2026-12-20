//! H.264 encode/decode via openh264 (pure-Rust bindings, Cisco OpenH264 source bundled).

use crate::capture::RawFrame;
use anyhow::{Context, Result};
use openh264::decoder::Decoder;
use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, RateControlMode, UsageType};
use openh264::formats::{RgbaSliceU8, YUVBuffer, YUVSource};
use openh264::OpenH264API;

pub struct VideoEncoder {
    enc: Encoder,
    yuv: Option<YUVBuffer>,
    dims: (u32, u32),
    bitrate_bps: u32,
    fps: u32,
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

impl VideoEncoder {
    pub fn new(bitrate_bps: u32, fps: u32) -> Result<Self> {
        Ok(Self {
            enc: build_encoder(bitrate_bps, fps)?,
            yuv: None,
            dims: (0, 0),
            bitrate_bps,
            fps,
        })
    }

    /// Returns (Annex-B bytes, is_keyframe).
    pub fn encode(&mut self, frame: &RawFrame) -> Result<(Vec<u8>, bool)> {
        let dims = (frame.width, frame.height);
        if self.dims != dims {
            // openh264 cannot switch resolution dynamically: rebuild the encoder.
            if self.dims != (0, 0) {
                self.enc = build_encoder(self.bitrate_bps, self.fps)?;
            }
            self.yuv = Some(YUVBuffer::new(dims.0 as usize, dims.1 as usize));
            self.dims = dims;
        }
        let yuv = self.yuv.as_mut().expect("yuv just created");
        yuv.read_rgba8(RgbaSliceU8::new(&frame.rgba, (dims.0 as usize, dims.1 as usize)));
        let stream = self.enc.encode(yuv).context("openh264 encode")?;
        let bytes = stream.to_vec();
        let is_key = matches!(
            stream.frame_type(),
            openh264::encoder::FrameType::IDR | openh264::encoder::FrameType::I
        ) || nal_is_idr(&bytes);
        Ok((bytes, is_key))
    }

    pub fn force_keyframe(&mut self) {
        self.enc.force_intra_frame();
    }

    pub fn bitrate_bps(&self) -> u32 {
        self.bitrate_bps
    }

    /// Change target bitrate at runtime (adaptive bitrate loop): rebuilds the
    /// encoder; the next encoded frame is an IDR with the new parameters.
    pub fn set_bitrate(&mut self, bps: u32) -> Result<()> {
        let bps = bps.max(100_000);
        if bps == self.bitrate_bps {
            return Ok(());
        }
        self.enc = build_encoder(bps, self.fps)?;
        self.bitrate_bps = bps;
        // Force re-init of the YUV buffer on next encode without a second
        // encoder rebuild (dims==(0,0) branch in encode()).
        self.dims = (0, 0);
        self.yuv = None;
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
