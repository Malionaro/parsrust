//! Screen capture (real monitor via xcap, or synthetic test pattern).

use anyhow::{Context, Result};

#[derive(Debug, Clone)]
pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    /// RGBA8, tightly packed, row-major top-to-bottom.
    pub rgba: Vec<u8>,
}

impl RawFrame {
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Self {
        assert_eq!(rgba.len(), (width * height * 4) as usize);
        Self { width, height, rgba }
    }
}

/// H.264 (openh264) requires even dimensions.
pub fn even(v: u32) -> u32 {
    (v & !1).max(2)
}

/// Not `Send`: the xcap-backed source must be created and used on one thread.
pub trait FrameSource {
    fn next_frame(&mut self) -> Result<Option<RawFrame>>;
    fn width(&self) -> u32;
    fn height(&self) -> u32;
}

/// Real screen via xcap (DXGI Desktop Duplication on Windows).
pub struct ScreenSource {
    monitor: xcap::Monitor,
    max_width: u32,
    width: u32,
    height: u32,
    real_width: u32,
    real_height: u32,
}

impl ScreenSource {
    /// Native monitor size (before downscaling) - the correct space for absolute mouse input.
    pub fn real_width(&self) -> u32 {
        self.real_width
    }
    pub fn real_height(&self) -> u32 {
        self.real_height
    }
}

impl ScreenSource {
    pub fn new(max_width: u32) -> Result<Self> {
        let monitors = xcap::Monitor::all().context("xcap: no monitors found")?;
        let monitor = monitors
            .into_iter()
            .find(|m| m.is_primary().unwrap_or(false))
            .context("xcap: no primary monitor")?;
        let mut w = monitor.width().unwrap_or(1920);
        let mut h = monitor.height().unwrap_or(1080);
        let (real_width, real_height) = (w, h);
        if max_width > 0 && w > max_width {
            h = even(h * max_width / w);
            w = even(max_width);
        } else {
            w = even(w);
            h = even(h);
        }
        Ok(Self { monitor, max_width, width: w, height: h, real_width, real_height })
    }
}

impl FrameSource for ScreenSource {
    fn next_frame(&mut self) -> Result<Option<RawFrame>> {
        let img = match self.monitor.capture_image() {
            Ok(img) => img,
            Err(e) => {
                // Transient DXGI errors (mode switch, lock screen) must not kill the stream.
                eprintln!("capture_image failed (retrying next frame): {e}");
                return Ok(None);
            }
        };
        let (mut w, mut h) = (img.width(), img.height());
        let img = if self.max_width > 0 && w > self.max_width {
            h = h * self.max_width / w;
            w = self.max_width;
            image::imageops::resize(&img, w, h, image::imageops::FilterType::Triangle)
        } else {
            img
        };
        let (w, h) = (even(w), even(h));
        let img = if img.width() != w || img.height() != h {
            image::imageops::crop_imm(&img, 0, 0, w, h).to_image()
        } else {
            img
        };
        // Single source of truth: frames always match the cached width()/height()
        // that the host negotiated in Welcome (mode changes mid-session are rescaled).
        let img = if img.width() != self.width || img.height() != self.height {
            image::imageops::resize(
                &img,
                self.width,
                self.height,
                image::imageops::FilterType::Triangle,
            )
        } else {
            img
        };
        Ok(Some(RawFrame::new(self.width, self.height, img.into_raw())))
    }
    fn width(&self) -> u32 {
        self.width
    }
    fn height(&self) -> u32 {
        self.height
    }
}

/// Animated synthetic frame: proves the full pipeline without depending on OS capture,
/// and is what CI / loopback tests stream.
pub struct TestPatternSource {
    width: u32,
    height: u32,
    frame: u32,
}

impl TestPatternSource {
    pub fn new(width: u32, height: u32) -> Self {
        Self { width: even(width), height: even(height), frame: 0 }
    }
}

impl FrameSource for TestPatternSource {
    fn next_frame(&mut self) -> Result<Option<RawFrame>> {
        let (w, h) = (self.width as usize, self.height as usize);
        let f = self.frame;
        self.frame = self.frame.wrapping_add(1);
        let box_x = ((f * 13) % (w as u32).max(1)) as usize;
        let bar_y = ((f * 3) % (h as u32).max(1)) as usize;
        let mut rgba = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                // Gradient background.
                rgba[i] = (x * 255 / w.max(1)) as u8;
                rgba[i + 1] = (y * 255 / h.max(1)) as u8;
                rgba[i + 2] = 128;
                rgba[i + 3] = 255;
                // Moving white box (motion the encoder must track).
                if (x + 40).abs_diff(box_x) < 40 && y.abs_diff(h / 2) < 40 {
                    rgba[i] = 255;
                    rgba[i + 1] = 255;
                    rgba[i + 2] = 255;
                }
                // Horizontal scan bar + frame counter stripes in the top-left.
                if y.abs_diff(bar_y) < 4 {
                    rgba[i] = 255;
                    rgba[i + 1] = 0;
                    rgba[i + 2] = 0;
                }
                if y < 24 && x < 24 + ((f % 16) as usize) * 16 && (x / 16) % 2 == 0 {
                    rgba[i] = 255;
                    rgba[i + 1] = 255;
                    rgba[i + 2] = 0;
                }
            }
        }
        Ok(Some(RawFrame::new(self.width, self.height, rgba)))
    }
    fn width(&self) -> u32 {
        self.width
    }
    fn height(&self) -> u32 {
        self.height
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pattern_even_and_opaque() {
        let mut s = TestPatternSource::new(641, 481);
        let f = s.next_frame().unwrap().unwrap();
        assert_eq!((f.width, f.height), (640, 480));
        assert_eq!(f.rgba.len(), 640 * 480 * 4);
        assert!(f.rgba.chunks(4).all(|p| p[3] == 255));
    }
}
