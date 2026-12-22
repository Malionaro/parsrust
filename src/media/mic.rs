//! Microphone capture: WASAPI capture on the default input device,
//! mirroring `audio.rs` (same crate, event-shared mode, `initialize_mta`,
//! `DeviceEnumerator`, `get_audio*client`), but for a *capture* endpoint
//! (`Direction::Capture`, no loopback flag).
//!
//! Unlike the loopback source — which asks WASAPI for 48 kHz stereo float
//! and relies on `autoconvert` — the mic source initializes with the
//! device's own mix format. Microphones are typically mono and/or run at
//! 44.1 kHz, so the raw device samples are converted in software:
//! decode (float/int, any channel count) -> `resample_linear` to 48 kHz ->
//! `duplicate_to_stereo` (mono) / downmix (>2 channels) -> accumulated in
//! an internal `Vec<f32>` that `next_f32_frame` drains in
//! `FRAME_F32_LEN` chunks (20 ms stereo @ 48 kHz, the wire format of
//! `crate::protocol::AudioPacket`).
//!
//! `next_f32_frame` is a *poll*: it reads whatever packets are currently
//! available and returns `Ok(None)` when no complete frame is buffered
//! yet, so the caller thread should sleep a few ms on `None` instead of
//! busy-spinning. Not `Send` — create and use it on its own thread
//! (COM apartment), like the other WASAPI sources.

use crate::media::audio::FRAME_F32_LEN;
use crate::protocol::AUDIO_SAMPLE_RATE;
use anyhow::Result;

/// Duplicate a mono signal to interleaved stereo: `[a, b]` -> `[a, a, b, b]`.
pub fn duplicate_to_stereo(mono: &[f32]) -> Vec<f32> {
    let mut out = Vec::with_capacity(mono.len() * 2);
    for &s in mono {
        out.push(s);
        out.push(s);
    }
    out
}

/// Resample interleaved f32 samples by per-channel linear interpolation.
///
/// `samples` holds complete frames of `channels` samples each (a trailing
/// partial frame is ignored). The output length is approximately
/// `in_frames * to_rate / from_rate` frames. Identity rates pass through
/// unchanged (a copy). Empty input or zero rates/channels yield an empty
/// vector.
pub fn resample_linear(samples: &[f32], channels: usize, from_rate: u32, to_rate: u32) -> Vec<f32> {
    if samples.is_empty() || channels == 0 || from_rate == 0 || to_rate == 0 {
        return Vec::new();
    }
    if from_rate == to_rate {
        return samples.to_vec();
    }
    let in_frames = samples.len() / channels;
    if in_frames == 0 {
        return Vec::new();
    }
    if in_frames == 1 {
        return samples[..channels].to_vec();
    }
    let ratio = to_rate as f64 / from_rate as f64;
    let out_frames = ((in_frames - 1) as f64 * ratio).round() as usize + 1;
    let mut out = Vec::with_capacity(out_frames * channels);
    for i in 0..out_frames {
        let pos = i as f64 / ratio;
        let idx = pos.floor() as usize;
        let frac = (pos - idx as f64) as f32;
        let idx2 = (idx + 1).min(in_frames - 1);
        for ch in 0..channels {
            let a = samples[idx * channels + ch];
            let b = samples[idx2 * channels + ch];
            out.push(a + (b - a) * frac);
        }
    }
    out
}

/// Decode interleaved little-endian device samples to f32 in [-1, 1).
/// Supported containers: float 32/64 bit, int 8/16/24/32 bit (a 24-bit
/// value in a 32-bit container is left-justified, so scaling by 2^31 is
/// correct for both). Unsupported combos decode as silence; `new()`
/// rejects them up front.
fn decode_interleaved(raw: &[u8], bytes_per_sample: usize, is_float: bool) -> Vec<f32> {
    if bytes_per_sample == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(raw.len() / bytes_per_sample);
    for chunk in raw.chunks_exact(bytes_per_sample) {
        let s = match (is_float, bytes_per_sample) {
            (true, 4) => f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]),
            (true, 8) => {
                let bytes: [u8; 8] = chunk.try_into().unwrap();
                f64::from_le_bytes(bytes) as f32
            }
            (false, 1) => (chunk[0] as i32 - 128) as f32 / 128.0,
            (false, 2) => i16::from_le_bytes([chunk[0], chunk[1]]) as f32 / 32768.0,
            (false, 3) => {
                let mut v = chunk[0] as i32 | (chunk[1] as i32) << 8 | (chunk[2] as i32) << 16;
                if v & 0x0080_0000 != 0 {
                    v -= 0x0100_0000;
                }
                v as f32 / 8_388_608.0
            }
            (false, 4) => {
                i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as f32
                    / 2_147_483_648.0
            }
            _ => 0.0,
        };
        out.push(s);
    }
    out
}

/// WASAPI microphone capture on the default input device.
///
/// Created and used on its own thread (COM objects, like
/// `WasapiLoopbackSource`); see the module docs for the polling
/// semantics of `next_f32_frame`.
pub struct MicSource {
    /// Kept alive for the stream's lifetime (mirrors audio.rs).
    #[cfg(windows)]
    #[allow(dead_code)]
    client: wasapi::AudioClient,
    #[cfg(windows)]
    capture: wasapi::AudioCaptureClient,
    #[cfg(windows)]
    #[allow(dead_code)]
    event: wasapi::Handle,
    #[cfg(windows)]
    bytes_per_frame: usize,
    #[cfg(windows)]
    bytes_per_sample: usize,
    #[cfg(windows)]
    is_float: bool,
    /// Device channel count from the mix format (0 on non-Windows stub).
    channels: usize,
    /// Device sample rate in Hz from the mix format.
    sample_rate: u32,
    /// Converted stereo 48 kHz samples waiting to be drained.
    buffer: Vec<f32>,
}

impl MicSource {
    /// Open the default capture (microphone) device in shared mode using
    /// its mix format and start the stream.
    ///
    /// Errors are prefixed with `Mikrofon: ` (no input device, enumerator
    /// or init failure, unsupported device format, ...).
    #[cfg(windows)]
    pub fn new() -> Result<Self> {
        let _ = wasapi::initialize_mta();
        let enumerator = wasapi::DeviceEnumerator::new()
            .map_err(|e| anyhow::anyhow!("Mikrofon: WASAPI-Enumerator fehlgeschlagen: {e:?}"))?;
        let device = enumerator
            .get_default_device(wasapi::Direction::Capture)
            .map_err(|e| {
                anyhow::anyhow!("Mikrofon: kein Eingabegerät gefunden (Standard-Aufnahmegerät): {e:?}")
            })?;
        let mut client = device
            .get_iaudioclient()
            .map_err(|e| anyhow::anyhow!("Mikrofon: AudioClient fehlgeschlagen: {e:?}"))?;
        // Initialize with the device's own mix format; mono / non-48kHz
        // conversion happens in software (see module docs).
        let format = client
            .get_mixformat()
            .map_err(|e| anyhow::anyhow!("Mikrofon: Geräteformat (MixFormat) fehlgeschlagen: {e:?}"))?;
        let channels = format.get_nchannels() as usize;
        let sample_rate = format.get_samplespersec();
        let bytes_per_frame = format.get_blockalign() as usize;
        let is_float = matches!(format.get_subformat(), Ok(wasapi::SampleType::Float));
        if channels == 0 || sample_rate == 0 || bytes_per_frame == 0 || bytes_per_frame % channels != 0 {
            anyhow::bail!("Mikrofon: ungültiges Geräteformat ({format})");
        }
        let bytes_per_sample = bytes_per_frame / channels;
        let supported = matches!(
            (is_float, bytes_per_sample),
            (true, 4) | (true, 8) | (false, 1) | (false, 2) | (false, 3) | (false, 4)
        );
        if !supported {
            anyhow::bail!(
                "Mikrofon: nicht unterstütztes Geräteformat ({format}, {} Byte/Sample)",
                bytes_per_sample
            );
        }
        let (_def, min) = client
            .get_device_period()
            .map_err(|e| anyhow::anyhow!("Mikrofon: Geräteperiode fehlgeschlagen: {e:?}"))?;
        let mode = wasapi::StreamMode::EventsShared {
            autoconvert: false,
            buffer_duration_hns: min,
        };
        // Direction::Capture on a capture device: a normal microphone
        // stream (no AUDCLNT_STREAMFLAGS_LOOPBACK — that is
        // Render-device-as-Capture, see audio.rs loopback).
        client
            .initialize_client(&format, wasapi::Direction::Capture, mode, None)
            .map_err(|e| anyhow::anyhow!("Mikrofon: Initialisierung fehlgeschlagen: {e:?}"))?;
        let event = client
            .set_get_eventhandle()
            .map_err(|e| anyhow::anyhow!("Mikrofon: Event-Handle fehlgeschlagen: {e:?}"))?;
        let capture = client
            .get_audiocaptureclient()
            .map_err(|e| anyhow::anyhow!("Mikrofon: Capture-Client fehlgeschlagen: {e:?}"))?;
        client
            .start_stream()
            .map_err(|e| anyhow::anyhow!("Mikrofon: Start fehlgeschlagen: {e:?}"))?;
        eprintln!("Mikrofon-Capture gestartet: {format} (Standard-Aufnahmegerät)");
        Ok(Self {
            client,
            capture,
            event,
            bytes_per_frame,
            bytes_per_sample,
            is_float,
            channels,
            sample_rate,
            buffer: Vec::with_capacity(FRAME_F32_LEN * 10),
        })
    }

    /// Non-Windows stub: microphone capture is Windows-only in v1.
    #[cfg(not(windows))]
    pub fn new() -> Result<Self> {
        anyhow::bail!("Mikrofon: Aufnahme ist nur unter Windows verfügbar (kein Eingabegerät)")
    }

    /// Device sample rate in Hz (mix format; 0 on the non-Windows stub).
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Device channel count (mix format).
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Next 20 ms stereo frame: exactly `FRAME_F32_LEN` f32 samples at
    /// 48 kHz, or `Ok(None)` when no complete frame is buffered yet.
    ///
    /// Polls the device for currently available packets, converts them
    /// (decode -> resample to 48 kHz -> stereo) into the internal buffer
    /// and drains one frame. Callers should sleep a few ms on `None`.
    pub fn next_f32_frame(&mut self) -> Result<Option<Vec<f32>>> {
        #[cfg(windows)]
        self.pump_available()?;
        if self.buffer.len() >= FRAME_F32_LEN {
            Ok(Some(self.buffer.drain(..FRAME_F32_LEN).collect()))
        } else {
            Ok(None)
        }
    }

    /// Read all currently queued device packets, convert and append them
    /// to `self.buffer`. Silent packets arrive already zeroed by WASAPI
    /// (`read_from_device`); discontinuities are simply passed through
    /// as samples, mirroring the loopback source's deque handling.
    #[cfg(windows)]
    fn pump_available(&mut self) -> Result<()> {
        loop {
            let packet_frames = self
                .capture
                .get_next_packet_size()
                .map_err(|e| anyhow::anyhow!("Mikrofon: Paketgröße fehlgeschlagen: {e:?}"))?;
            let Some(frames) = packet_frames else { break };
            if frames == 0 {
                break;
            }
            let byte_len = frames as usize * self.bytes_per_frame;
            if byte_len == 0 {
                break;
            }
            let mut raw = vec![0u8; byte_len];
            let (read_frames, _info) = self
                .capture
                .read_from_device(&mut raw)
                .map_err(|e| anyhow::anyhow!("Mikrofon: Lesen fehlgeschlagen: {e:?}"))?;
            if read_frames == 0 {
                break;
            }
            raw.truncate(read_frames as usize * self.bytes_per_frame);

            let decoded = decode_interleaved(&raw, self.bytes_per_sample, self.is_float);
            let resampled = resample_linear(
                &decoded,
                self.channels,
                self.sample_rate,
                AUDIO_SAMPLE_RATE,
            );
            let stereo = match self.channels {
                1 => duplicate_to_stereo(&resampled),
                2 => resampled,
                _ => {
                    // Downmix >2 channels by averaging each frame to mono.
                    let frames = resampled.len() / self.channels;
                    let mut mono = Vec::with_capacity(frames);
                    for frame in resampled.chunks_exact(self.channels) {
                        mono.push(frame.iter().sum::<f32>() / self.channels as f32);
                    }
                    duplicate_to_stereo(&mono)
                }
            };
            self.buffer.extend(stereo);
            // Bound latency if the caller polls infrequently: drop the
            // oldest samples beyond ~1 s of buffered audio.
            const MAX_BUFFERED: usize = FRAME_F32_LEN * 50;
            if self.buffer.len() > MAX_BUFFERED {
                let excess = self.buffer.len() - MAX_BUFFERED;
                self.buffer.drain(..excess);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_mono_to_stereo() {
        assert_eq!(
            duplicate_to_stereo(&[0.25, -0.5, 0.0]),
            vec![0.25, 0.25, -0.5, -0.5, 0.0, 0.0]
        );
        assert!(duplicate_to_stereo(&[]).is_empty());
    }

    #[test]
    fn resample_identity_rate_passthrough() {
        let samples = vec![0.1, -0.2, 0.3, -0.4];
        assert_eq!(resample_linear(&samples, 2, 48_000, 48_000), samples);
        assert_eq!(resample_linear(&samples, 1, 44_100, 44_100), samples);
    }

    #[test]
    fn resample_44100_to_48000_length_approx() {
        // 441 mono frames @44.1k = 10 ms -> ~480 frames @48k.
        let mono: Vec<f32> = (0..441).map(|i| i as f32 / 441.0).collect();
        let out = resample_linear(&mono, 1, 44_100, 48_000);
        assert_eq!(out.len(), 480);
        assert_eq!(out[0], mono[0]);
        assert!((out[out.len() - 1] - mono[mono.len() - 1]).abs() < 0.01);

        // Same, interleaved stereo (441 frames -> 480 frames * 2 ch).
        let mut stereo_in = Vec::with_capacity(882);
        for &s in &mono {
            stereo_in.push(s);
            stereo_in.push(-s);
        }
        let out = resample_linear(&stereo_in, 2, 44_100, 48_000);
        assert_eq!(out.len(), 960);
        // Channels stay independent (L = -R throughout).
        for pair in out.chunks_exact(2) {
            assert!((pair[0] + pair[1]).abs() < 1e-6);
        }
    }

    #[test]
    fn resample_interpolates_midpoint() {
        // Two samples 0 -> 1 at 24k -> 48k: midpoint interpolates to 0.5.
        let out = resample_linear(&[0.0, 1.0], 1, 24_000, 48_000);
        assert_eq!(out.len(), 3);
        assert!((out[1] - 0.5).abs() < 1e-6, "midpoint {} != 0.5", out[1]);
        // Edge cases stay empty instead of panicking.
        assert!(resample_linear(&[], 1, 44_100, 48_000).is_empty());
        assert!(resample_linear(&[0.0], 0, 44_100, 48_000).is_empty());
        assert!(resample_linear(&[0.0], 1, 0, 48_000).is_empty());
    }

    #[test]
    fn decode_formats() {
        // Float32 passthrough.
        let raw: Vec<u8> = [0.5f32, -0.25f32].iter().flat_map(|s| s.to_le_bytes()).collect();
        assert_eq!(decode_interleaved(&raw, 4, true), vec![0.5, -0.25]);
        // Int16 full scale.
        let raw: Vec<u8> = [32767i16, -32768i16, 0i16]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        let out = decode_interleaved(&raw, 2, false);
        assert!((out[0] - 1.0).abs() < 0.001 && out[1] == -1.0 && out[2] == 0.0);
        // Int24 (left-justified max ~ +1, min = -1).
        let raw = [0xFFu8, 0xFF, 0x7F, 0x00, 0x00, 0x80];
        assert_eq!(decode_interleaved(&raw, 3, false).len(), 2);
        let out = decode_interleaved(&raw, 3, false);
        assert!(out[0] > 0.99 && out[1] == -1.0, "{out:?}");
        // Zero bytes-per-sample never panics.
        assert!(decode_interleaved(&raw, 0, false).is_empty());
    }

    /// Mirrors the loopback init test in audio.rs: on machines without an
    /// input device the constructor may Err with a `Mikrofon: ` message —
    /// both outcomes are graceful (no panic), and a freshly opened source
    /// with nothing recorded yet must not invent a frame.
    #[cfg(windows)]
    #[test]
    fn mic_init_is_graceful() {
        match MicSource::new() {
            Ok(mut mic) => {
                // No long recording: just confirm the poll path answers
                // immediately (None or a frame), never blocks/panics.
                let _ = mic.next_f32_frame().unwrap();
            }
            Err(e) => {
                assert!(
                    format!("{e:#}").contains("Mikrofon:"),
                    "mic error must carry Mikrofon context: {e:#}"
                );
            }
        }
    }
}
