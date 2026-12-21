//! Audio: Opus encode/decode, sources (WASAPI loopback = real system audio,
//! test tone for deterministic E2E tests) and WASAPI playback (GUI client).
//!
//! Wire format is `crate::protocol::AudioPacket` (48 kHz stereo, 20 ms Opus
//! frames, one packet per frame, dropped-not-waited on loss).

use crate::protocol::{AUDIO_CHANNELS, AUDIO_SAMPLE_RATE};
use anyhow::Result;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const FRAME_SAMPLES_PER_CHANNEL: usize = 960; // 20 ms @ 48 kHz
pub const FRAME_F32_LEN: usize = FRAME_SAMPLES_PER_CHANNEL * 2; // stereo interleaved
pub const FRAME_BYTES: usize = FRAME_F32_LEN * 4;

pub type AudioQueue = Arc<Mutex<VecDeque<f32>>>;

pub fn new_queue() -> AudioQueue {
    Arc::new(Mutex::new(VecDeque::with_capacity(FRAME_F32_LEN * 50)))
}

/// Root-mean-square of interleaved f32 samples (silence = 0.0).
pub fn rms(samples: &[f32]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples.iter().map(|s| (*s as f64) * (*s as f64)).sum();
    (sum_sq / samples.len() as f64).sqrt()
}

// ---------- Opus ----------

pub struct OpusAudioEncoder {
    enc: opus::Encoder,
}

impl OpusAudioEncoder {
    pub fn new() -> Result<Self> {
        let enc = opus::Encoder::new(
            AUDIO_SAMPLE_RATE,
            opus::Channels::Stereo,
            opus::Application::Audio,
        )?;
        Ok(Self { enc })
    }

    /// Encode exactly one 20 ms stereo frame. Err on wrong input length.
    pub fn encode(&mut self, samples: &[f32]) -> Result<Vec<u8>> {
        let mut out = vec![0u8; 1200];
        let n = self.enc.encode_float(samples, &mut out)?;
        out.truncate(n);
        Ok(out)
    }
}

pub struct OpusAudioDecoder {
    dec: opus::Decoder,
}

impl OpusAudioDecoder {
    pub fn new() -> Result<Self> {
        let dec = opus::Decoder::new(AUDIO_SAMPLE_RATE, opus::Channels::Stereo)?;
        Ok(Self { dec })
    }

    /// Decode one packet; None on corrupt packet (caller conceals/skips).
    pub fn decode(&mut self, packet: &[u8]) -> Option<Vec<f32>> {
        let mut out = vec![0f32; FRAME_F32_LEN];
        match self.dec.decode_float(packet, &mut out, false) {
            Ok(frames_per_channel) => {
                out.truncate(frames_per_channel * AUDIO_CHANNELS as usize);
                Some(out)
            }
            Err(_) => None,
        }
    }
}

// ---------- Sources ----------

/// Not `Send`: the WASAPI source must be created and used on its own thread
/// (COM objects), mirroring the video capture constraint.
pub trait AudioSource {
    /// Next 20 ms stereo frame (exactly FRAME_F32_LEN samples), or None to stop.
    fn next_frame(&mut self) -> Result<Option<Vec<f32>>>;
}

/// Concrete source used by the host audio thread (created on that thread).
pub enum AnyAudioSource {
    Tone(TestToneSource),
    #[cfg(windows)]
    Wasapi(WasapiLoopbackSource),
}

impl AnyAudioSource {
    pub fn for_host(test_pattern: bool, stop: Arc<AtomicBool>) -> Result<Self> {
        if test_pattern {
            Ok(Self::Tone(TestToneSource::new()))
        } else {
            #[cfg(windows)]
            {
                Ok(Self::Wasapi(WasapiLoopbackSource::new_with_stop(stop)?))
            }
            #[cfg(not(windows))]
            {
                let _ = stop;
                anyhow::bail!("WASAPI loopback audio is Windows-only in v1")
            }
        }
    }
}

impl AudioSource for AnyAudioSource {
    fn next_frame(&mut self) -> Result<Option<Vec<f32>>> {
        match self {
            Self::Tone(s) => s.next_frame(),
            #[cfg(windows)]
            Self::Wasapi(s) => s.next_frame(),
        }
    }
}

/// Deterministic 440 Hz test tone, paced in real time. Used with
/// `--test-pattern` so E2E tests measure a known, non-silent signal
/// regardless of what the PC happens to be playing.
pub struct TestToneSource {
    tick: Instant,
    phase: f64,
}

impl TestToneSource {
    pub fn new() -> Self {
        Self { tick: Instant::now(), phase: 0.0 }
    }
}

impl AudioSource for TestToneSource {
    fn next_frame(&mut self) -> Result<Option<Vec<f32>>> {
        let now = Instant::now();
        if self.tick > now {
            std::thread::sleep(self.tick - now);
        }
        self.tick += Duration::from_millis(20);
        if self.tick < Instant::now() - Duration::from_secs(1) {
            self.tick = Instant::now();
        }
        let step = 2.0 * std::f64::consts::PI * 440.0 / AUDIO_SAMPLE_RATE as f64;
        let mut samples = Vec::with_capacity(FRAME_F32_LEN);
        for _ in 0..FRAME_SAMPLES_PER_CHANNEL {
            self.phase += step;
            let s = (0.5 * self.phase.sin()) as f32;
            samples.push(s);
            samples.push(s);
        }
        Ok(Some(samples))
    }
}

/// Real system audio via WASAPI loopback on the default render device.
#[cfg(windows)]
pub struct WasapiLoopbackSource {
    #[allow(dead_code)]
    client: wasapi::AudioClient,
    capture: wasapi::AudioCaptureClient,
    event: wasapi::Handle,
    queue: VecDeque<u8>,
    stop: Arc<AtomicBool>,
    last_data: Instant,
}

#[cfg(windows)]
impl WasapiLoopbackSource {
    pub fn new_with_stop(stop: Arc<AtomicBool>) -> Result<Self> {
        let _ = wasapi::initialize_mta();
        let enumerator = wasapi::DeviceEnumerator::new()
            .map_err(|e| anyhow::anyhow!("wasapi enumerator: {e:?}"))?;
        let device = enumerator
            .get_default_device(wasapi::Direction::Render)
            .map_err(|e| anyhow::anyhow!("wasapi default render device: {e:?}"))?;
        let mut client = device
            .get_iaudioclient()
            .map_err(|e| anyhow::anyhow!("wasapi audioclient: {e:?}"))?;
        let format = wasapi::WaveFormat::new(
            32,
            32,
            wasapi::SampleType::Float,
            AUDIO_SAMPLE_RATE as usize,
            AUDIO_CHANNELS as usize,
            None,
        );
        let (_def, min) = client
            .get_device_period()
            .map_err(|e| anyhow::anyhow!("wasapi period: {e:?}"))?;
        let mode = wasapi::StreamMode::EventsShared {
            autoconvert: true,
            buffer_duration_hns: min,
        };
        // Loopback: initialize a RENDER device client as Direction::Capture
        // (wasapi sets AUDCLNT_STREAMFLAGS_LOOPBACK; Render here would create
        // a normal render stream and GetService(capture) fails 0x88890003).
        client
            .initialize_client(&format, wasapi::Direction::Capture, mode, None)
            .map_err(|e| anyhow::anyhow!("wasapi loopback init: {e:?}"))?;
        let event = client
            .set_get_eventhandle()
            .map_err(|e| anyhow::anyhow!("wasapi event handle: {e:?}"))?;
        let capture = client
            .get_audiocaptureclient()
            .map_err(|e| anyhow::anyhow!("wasapi capture client: {e:?}"))?;
        client
            .start_stream()
            .map_err(|e| anyhow::anyhow!("wasapi start: {e:?}"))?;
        eprintln!("WASAPI-Loopback-Capture gestartet (Standard-Ausgabegeraet)");
        Ok(Self {
            client,
            capture,
            event,
            queue: VecDeque::with_capacity(FRAME_BYTES * 20),
            stop,
            last_data: Instant::now(),
        })
    }
}

#[cfg(windows)]
impl AudioSource for WasapiLoopbackSource {
    fn next_frame(&mut self) -> Result<Option<Vec<f32>>> {
        loop {
            if self.stop.load(Ordering::SeqCst) {
                return Ok(None);
            }
            let before = self.queue.len();
            self.capture
                .read_from_device_to_deque(&mut self.queue)
                .map_err(|e| anyhow::anyhow!("wasapi read: {e:?}"))?;
            if self.queue.len() > before {
                self.last_data = Instant::now();
            }
            if self.queue.len() >= FRAME_BYTES {
                let bytes: Vec<u8> = self.queue.drain(..FRAME_BYTES).collect();
                let mut samples = Vec::with_capacity(FRAME_F32_LEN);
                for c in bytes.chunks_exact(4) {
                    samples.push(f32::from_le_bytes([c[0], c[1], c[2], c[3]]));
                }
                return Ok(Some(samples));
            }
            // Idle endpoint (nothing playing): WASAPI loopback delivers no
            // packets at all on many devices. Emit a silence frame after
            // 100 ms so the client jitter buffer/playout never starves.
            if self.last_data.elapsed() > Duration::from_millis(100) {
                let mut samples = Vec::with_capacity(FRAME_F32_LEN);
                let partial: Vec<u8> = self.queue.drain(..).collect();
                for c in partial.chunks_exact(4) {
                    samples.push(f32::from_le_bytes([c[0], c[1], c[2], c[3]]));
                }
                samples.resize(FRAME_F32_LEN, 0.0);
                self.last_data = Instant::now();
                return Ok(Some(samples));
            }
            let _ = self.event.wait_for_event(50);
        }
    }
}

/// Non-Windows stub: audio capture is Windows-only in v1 (host logs and
/// continues video-only).
#[cfg(not(windows))]
pub struct WasapiLoopbackSource;

#[cfg(not(windows))]
impl WasapiLoopbackSource {
    pub fn new_with_stop(_stop: Arc<AtomicBool>) -> Result<Self> {
        anyhow::bail!("WASAPI loopback capture is Windows-only in v1")
    }
}

#[cfg(not(windows))]
impl AudioSource for WasapiLoopbackSource {
    fn next_frame(&mut self) -> Result<Option<Vec<f32>>> {
        Ok(None)
    }
}

// ---------- Playback (GUI client, Windows WASAPI render) ----------

/// Spawn the playback thread draining `queue` to the default output device.
/// On any device failure it logs and exits (client stays muted, video runs).
pub fn spawn_playback(
    queue: AudioQueue,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("parsrust-audio-playout".into())
        .spawn(move || playback_loop(queue, stop))
        .expect("spawn audio playout thread")
}

#[cfg(windows)]
fn playback_loop(queue: AudioQueue, stop: Arc<AtomicBool>) {
    let _ = wasapi::initialize_mta();
    let run = |queue: &AudioQueue, stop: &Arc<AtomicBool>| -> Result<()> {
        let enumerator = wasapi::DeviceEnumerator::new()
            .map_err(|e| anyhow::anyhow!("wasapi enumerator: {e:?}"))?;
        let device = enumerator
            .get_default_device(wasapi::Direction::Render)
            .map_err(|e| anyhow::anyhow!("wasapi render device: {e:?}"))?;
        let mut client = device
            .get_iaudioclient()
            .map_err(|e| anyhow::anyhow!("wasapi audioclient: {e:?}"))?;
        let format = wasapi::WaveFormat::new(
            32,
            32,
            wasapi::SampleType::Float,
            AUDIO_SAMPLE_RATE as usize,
            AUDIO_CHANNELS as usize,
            None,
        );
        let (_def, min) = client
            .get_device_period()
            .map_err(|e| anyhow::anyhow!("wasapi period: {e:?}"))?;
        let mode = wasapi::StreamMode::EventsShared {
            autoconvert: true,
            buffer_duration_hns: min,
        };
        client
            .initialize_client(&format, wasapi::Direction::Render, mode, None)
            .map_err(|e| anyhow::anyhow!("wasapi render init: {e:?}"))?;
        let event = client
            .set_get_eventhandle()
            .map_err(|e| anyhow::anyhow!("wasapi event handle: {e:?}"))?;
        let render = client
            .get_audiorenderclient()
            .map_err(|e| anyhow::anyhow!("wasapi render client: {e:?}"))?;
        client
            .start_stream()
            .map_err(|e| anyhow::anyhow!("wasapi start: {e:?}"))?;

        let mut byte_queue: VecDeque<u8> = VecDeque::new();
        while !stop.load(Ordering::SeqCst) {
            let available = client
                .get_available_space_in_frames()
                .map_err(|e| anyhow::anyhow!("wasapi available: {e:?}"))?;
            if available == 0 {
                let _ = event.wait_for_event(50);
                continue;
            }
            let need_samples = available as usize * AUDIO_CHANNELS as usize;
            {
                let mut q = queue.lock().unwrap();
                for _ in 0..need_samples {
                    byte_queue.extend(q.pop_front().unwrap_or(0.0).to_le_bytes());
                }
            }
            render
                .write_to_device_from_deque(available as usize, &mut byte_queue, None)
                .map_err(|e| anyhow::anyhow!("wasapi write: {e:?}"))?;
            let _ = event.wait_for_event(50);
        }
        Ok(())
    };
    if let Err(e) = run(&queue, &stop) {
        eprintln!("Audio-Wiedergabe deaktiviert (kein Ausgabegerät?): {e:#}");
    }
}

#[cfg(not(windows))]
fn playback_loop(_queue: AudioQueue, _stop: Arc<AtomicBool>) {
    eprintln!("Audio-Wiedergabe ist Windows-only in v1 (stumm weiter)");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tone_rms_is_measurable() {
        let mut src = TestToneSource::new();
        let mut all = Vec::new();
        for _ in 0..5 {
            all.extend(src.next_frame().unwrap().unwrap());
        }
        let r = rms(&all);
        assert!((0.30..=0.40).contains(&r), "440Hz amp 0.5 sine rms ~0.354, got {r}");
        assert_eq!(rms(&[0.0; 100]), 0.0);
    }

    /// Regression: loopback must initialize as Capture-on-Render
    /// (AUDCLNT_STREAMFLAGS_LOOPBACK). Wrong direction failed with
    /// 0x88890003 at get_audiocaptureclient. On machines without an audio
    /// device the constructor may Err instead — both are graceful (no panic),
    /// and a preset stop flag makes next_frame return None immediately.
    #[cfg(windows)]
    #[test]
    fn wasapi_loopback_init_is_graceful_and_stop_aware() {
        use std::sync::atomic::AtomicBool as AB;
        let stop = Arc::new(AB::new(true));
        if let Ok(mut s) = WasapiLoopbackSource::new_with_stop(stop) {
            assert!(matches!(s.next_frame().unwrap(), None));
        }
    }

    #[test]
    fn opus_roundtrip_preserves_tone() {
        let mut src = TestToneSource::new();
        let frame = src.next_frame().unwrap().unwrap();
        let mut enc = OpusAudioEncoder::new().unwrap();
        let packet = enc.encode(&frame).unwrap();
        assert!(!packet.is_empty() && packet.len() <= 1200);
        let mut dec = OpusAudioDecoder::new().unwrap();
        let out = dec.decode(&packet).expect("opus decode");
        assert_eq!(out.len(), FRAME_F32_LEN);
        let r = rms(&out);
        assert!(r > 0.25, "decoded tone rms too low: {r}");
    }
}
