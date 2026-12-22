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

/// Not `Send`: capture-backed sources must be created and used on one thread.
pub trait FrameSource {
    /// Next frame, or `Ok(None)` when there is nothing new to send right now
    /// (changed-only backends on a static desktop). `force_keyframe` asks the
    /// source to return a frame even unchanged (host re-encodes it as IDR) —
    /// polling sources ignore it and always return a fresh frame.
    fn next_frame(&mut self, force_keyframe: bool) -> Result<Option<RawFrame>>;
    fn width(&self) -> u32;
    fn height(&self) -> u32;
}

/// Negotiated encode size for a real display size (`max_width` 0 = native).
pub fn encode_dims(real_w: u32, real_h: u32, max_width: u32) -> (u32, u32) {
    if max_width > 0 && real_w > max_width {
        (even(max_width), even(real_h * max_width / real_w.max(1)))
    } else {
        (even(real_w), even(real_h))
    }
}

/// Scale/crop a captured image to the negotiated encode size. Single source
/// of truth for xcap and scrap so `width()/height()` always match frames.
fn fit_image(
    img: image::RgbaImage,
    max_width: u32,
    target_w: u32,
    target_h: u32,
) -> image::RgbaImage {
    // Nearest-neighbor for downscales: streaming favors speed over filter
    // quality (a Triangle resize of a 4K source costs tens of ms/frame and
    // dominated the idle-CPU measurement - see scripts/test-scrap-idle.ps1).
    let (mut w, mut h) = (img.width(), img.height());
    let img = if max_width > 0 && w > max_width {
        h = h * max_width / w;
        w = max_width;
        image::imageops::resize(&img, w, h, image::imageops::FilterType::Nearest)
    } else {
        img
    };
    let (ew, eh) = (even(w), even(h));
    let img = if img.width() != ew || img.height() != eh {
        image::imageops::crop_imm(&img, 0, 0, ew, eh).to_image()
    } else {
        img
    };
    if img.width() != target_w || img.height() != target_h {
        image::imageops::resize(&img, target_w, target_h, image::imageops::FilterType::Nearest)
    } else {
        img
    }
}

/// Repack a scrap BGRA frame (rows may be stride-padded) to tight RGBA,
/// sampling directly to the destination size (nearest neighbor). Avoids
/// materializing a full 4K RGBA intermediate just to downscale it.
pub fn bgra_frame_to_rgba_scaled(
    frame: &[u8],
    stride: usize,
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(dst_w * dst_h * 4);
    for dy in 0..dst_h {
        let sy = (dy * src_h / dst_h.max(1)).min(src_h.saturating_sub(1));
        let row = &frame[sy * stride..];
        for dx in 0..dst_w {
            let sx = (dx * src_w / dst_w.max(1)).min(src_w.saturating_sub(1));
            let i = sx * 4;
            out.push(row[i + 2]);
            out.push(row[i + 1]);
            out.push(row[i]);
            out.push(255);
        }
    }
    out
}

/// Repack a scrap BGRA frame (rows may be stride-padded) to tight RGBA.
pub fn bgra_frame_to_rgba(frame: &[u8], stride: usize, w: usize, h: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        let row = &frame[y * stride..];
        for x in 0..w {
            let i = x * 4;
            out.push(row[i + 2]); // R
            out.push(row[i + 1]); // G
            out.push(row[i]); // B
            out.push(255);
        }
    }
    out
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
        Self::with_monitor(max_width, None)
    }

    /// `index` selects the monitor by enumeration order (see
    /// `list_monitors`); `None` picks the primary monitor.
    pub fn with_monitor(max_width: u32, index: Option<usize>) -> Result<Self> {
        let monitors = xcap::Monitor::all().context("xcap: no monitors found")?;
        let count = monitors.len();
        let monitor = match index {
            Some(i) => monitors
                .into_iter()
                .nth(i)
                .with_context(|| format!("xcap: Monitor-Index {i} ausserhalb ({count} Monitore)"))?,
            None => monitors
                .into_iter()
                .find(|m| m.is_primary().unwrap_or(false))
                .context("xcap: no primary monitor")?,
        };
        let real_width = monitor.width().unwrap_or(1920);
        let real_height = monitor.height().unwrap_or(1080);
        let (w, h) = encode_dims(real_width, real_height, max_width);
        Ok(Self { monitor, max_width, width: w, height: h, real_width, real_height })
    }
}

/// One enumerated display (for `monitors-json` / UI selection).
#[derive(Debug, Clone)]
pub struct MonitorInfo {
    pub index: usize,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

/// List monitors in xcap enumeration order (the same order
/// `ScreenSource::with_monitor` indexes into).
pub fn list_monitors() -> Vec<MonitorInfo> {
    match xcap::Monitor::all() {
        Ok(monitors) => monitors
            .into_iter()
            .enumerate()
            .map(|(index, m)| MonitorInfo {
                index,
                name: m.name().unwrap_or_default(),
                width: m.width().unwrap_or(0),
                height: m.height().unwrap_or(0),
                primary: m.is_primary().unwrap_or(false),
            })
            .collect(),
        Err(_) => Vec::new(),
    }
}

impl FrameSource for ScreenSource {
    fn next_frame(&mut self, _force_keyframe: bool) -> Result<Option<RawFrame>> {
        let img = match self.monitor.capture_image() {
            Ok(img) => img,
            Err(e) => {
                // Transient DXGI errors (mode switch, lock screen) must not kill the stream.
                eprintln!("capture_image failed (retrying next frame): {e}");
                return Ok(None);
            }
        };
        // Frames always match the cached width()/height() negotiated in Welcome.
        let img = fit_image(img, self.max_width, self.width, self.height);
        Ok(Some(RawFrame::new(self.width, self.height, img.into_raw())))
    }
    fn width(&self) -> u32 {
        self.width
    }
    fn height(&self) -> u32 {
        self.height
    }
}

/// Pure side-by-side ("video wall") layout for tiles of differing heights:
/// total width is the sum of tile widths, total height the tallest tile
/// height (0 for empty input), and each tile is vertically centered
/// (`y = (max_h - h) / 2`, integer division). Offsets are returned in
/// input order.
pub fn tile_layout(dims: &[(u32, u32)]) -> (u32, u32, Vec<(u32, u32)>) {
    let total_width: u32 = dims.iter().map(|d| d.0).sum();
    let total_height: u32 = dims.iter().map(|d| d.1).max().unwrap_or(0);
    let mut offsets = Vec::with_capacity(dims.len());
    let mut x: u32 = 0;
    for &(w, h) in dims {
        offsets.push((x, (total_height - h) / 2));
        x += w;
    }
    (total_width, total_height, offsets)
}

/// All monitors captured simultaneously (one `ScreenSource` per monitor)
/// and composited side-by-side into a single canvas frame. Tiles are
/// placed by their *encode* dimensions (what `width()`/`height()` report
/// and what frames contain); `real_width`/`real_height` mirror each
/// monitor's native size summed/maxed the same way `tile_layout`
/// combines them, so they describe the native input space.
#[allow(dead_code)]
pub struct CompositeSource {
    sources: Vec<ScreenSource>,
    width: u32,
    height: u32,
    real_width: u32,
    real_height: u32,
    offsets: Vec<(u32, u32)>,
}

impl CompositeSource {
    /// Build one `ScreenSource` per enumerated monitor (`max_width` 0 =
    /// native per monitor). Monitors that fail to open are skipped (with
    /// an `eprintln!` naming index and error); errors only if *no*
    /// monitor could be captured.
    #[allow(dead_code)]
    pub fn new_all_monitors(max_width: u32) -> Result<Self> {
        let monitors = list_monitors();
        let mut sources: Vec<ScreenSource> = Vec::new();
        for info in &monitors {
            match ScreenSource::with_monitor(max_width, Some(info.index)) {
                Ok(source) => sources.push(source),
                Err(e) => {
                    eprintln!(
                        "CompositeSource: skipping monitor {} ({:?}): {e:#}",
                        info.index, info.name
                    );
                }
            }
        }
        if sources.is_empty() {
            return Err(anyhow::anyhow!(
                "CompositeSource: no monitor could be captured ({} enumerated)",
                monitors.len()
            ));
        }
        let enc_dims: Vec<(u32, u32)> = sources
            .iter()
            .map(|s| {
                (
                    <ScreenSource as FrameSource>::width(s),
                    <ScreenSource as FrameSource>::height(s),
                )
            })
            .collect();
        let (width, height, offsets) = tile_layout(&enc_dims);
        let real_dims: Vec<(u32, u32)> = sources
            .iter()
            .map(|s| (s.real_width(), s.real_height()))
            .collect();
        let (real_width, real_height, _real_offsets) = tile_layout(&real_dims);
        Ok(Self {
            sources,
            width,
            height,
            real_width,
            real_height,
            offsets,
        })
    }

    /// Native combined width (sum of the monitors' native widths) - the
    /// correct space for absolute mouse input, mirroring `ScreenSource`.
    pub fn real_width(&self) -> u32 {
        self.real_width
    }
    /// Native combined height (max of the monitors' native heights).
    pub fn real_height(&self) -> u32 {
        self.real_height
    }
}

impl FrameSource for CompositeSource {
    fn next_frame(&mut self, force_keyframe: bool) -> Result<Option<RawFrame>> {
        let (w, h) = (self.width as usize, self.height as usize);
        if w == 0 || h == 0 {
            return Ok(None);
        }
        // Black canvas, fully opaque (alpha 255 everywhere, including the
        // letterbox bars next to shorter tiles).
        let mut canvas = vec![0u8; w * h * 4];
        for px in canvas.chunks_mut(4) {
            px[3] = 255;
        }
        let offsets = self.offsets.clone();
        let mut any = false;
        for (index, source) in self.sources.iter_mut().enumerate() {
            let tile = match source.next_frame(force_keyframe) {
                Ok(Some(tile)) => tile,
                Ok(None) => continue,
                Err(e) => {
                    eprintln!("CompositeSource: tile {index} failed (treating as missing): {e:#}");
                    continue;
                }
            };
            any = true;
            let (off_x, off_y) = offsets.get(index).copied().unwrap_or((0, 0));
            let (off_x, off_y) = (off_x as usize, off_y as usize);
            let tile_w = tile.width as usize;
            let tile_h = tile.height as usize;
            // Only the part that fits inside the canvas is copied.
            let copy_w = tile_w.min(w.saturating_sub(off_x));
            if copy_w == 0 {
                continue;
            }
            for row in 0..tile_h {
                let dest_y = off_y + row;
                if dest_y >= h {
                    break;
                }
                let src_start = row * tile_w * 4;
                let src_end = src_start + copy_w * 4;
                if src_end > tile.rgba.len() {
                    break;
                }
                let dest_start = (dest_y * w + off_x) * 4;
                canvas[dest_start..dest_start + copy_w * 4]
                    .copy_from_slice(&tile.rgba[src_start..src_end]);
            }
        }
        if !any {
            return Ok(None);
        }
        assert_eq!(canvas.len(), (self.width * self.height * 4) as usize);
        Ok(Some(RawFrame::new(self.width, self.height, canvas)))
    }
    fn width(&self) -> u32 {
        self.width
    }
    fn height(&self) -> u32 {
        self.height
    }
}

/// Real screen via scrap: persistent DXGI Desktop Duplication handle that
/// only yields frames when the desktop changed (`WouldBlock` otherwise) —
/// no polling, near-zero idle CPU, and the host sends nothing on a static
/// desktop. Forced keyframes re-encode the cached last frame.
#[cfg(windows)]
pub struct ScrapScreenSource {
    capturer: scrap::Capturer,
    width: u32,
    height: u32,
    real_width: u32,
    real_height: u32,
    last_frame: Option<RawFrame>,
    errors: u64,
    monitor_index: Option<usize>,
}

#[cfg(windows)]
fn pick_scrap_display(index: Option<usize>) -> Result<scrap::Display> {
    match index {
        Some(i) => {
            let all = scrap::Display::all().context("scrap: displays auflisten fehlgeschlagen")?;
            let count = all.len();
            all.into_iter()
                .nth(i)
                .with_context(|| format!("scrap: Monitor-Index {i} ausserhalb ({count} Displays)"))
        }
        None => scrap::Display::primary().context("scrap: no primary display"),
    }
}

#[cfg(windows)]
impl ScrapScreenSource {
    pub fn new(max_width: u32) -> Result<Self> {
        Self::with_monitor(max_width, None)
    }

    pub fn with_monitor(max_width: u32, monitor_index: Option<usize>) -> Result<Self> {
        let display = pick_scrap_display(monitor_index)?;
        let capturer = scrap::Capturer::new(display).context("scrap: capturer init")?;
        let real_width = capturer.width() as u32;
        let real_height = capturer.height() as u32;
        let (width, height) = encode_dims(real_width, real_height, max_width);
        Ok(Self {
            capturer,
            width,
            height,
            real_width,
            real_height,
            last_frame: None,
            errors: 0,
            monitor_index,
        })
    }

    /// Native monitor size (before downscaling): space for absolute mouse input.
    pub fn real_width(&self) -> u32 {
        self.real_width
    }
    pub fn real_height(&self) -> u32 {
        self.real_height
    }

    fn recreate(&mut self) -> Result<()> {
        let display = pick_scrap_display(self.monitor_index)
            .context("scrap: no display on recreate")?;
        self.capturer = scrap::Capturer::new(display).context("scrap: capturer recreate")?;
        self.real_width = self.capturer.width() as u32;
        self.real_height = self.capturer.height() as u32;
        Ok(())
    }
}

#[cfg(windows)]
impl FrameSource for ScrapScreenSource {
    fn next_frame(&mut self, force_keyframe: bool) -> Result<Option<RawFrame>> {
        match self.capturer.frame() {
            Ok(frame) => {
                // Cached real dims (frame() mutably borrows the capturer);
                // refreshed in recreate() after mode changes.
                let (w, h) = (self.real_width as usize, self.real_height as usize);
                if w == 0 || h == 0 {
                    return Ok(None);
                }
                let stride = frame.len() / h;
                if stride < w * 4 || frame.len() < stride * h {
                    return Ok(None);
                }
                // Sample BGRA straight to the negotiated encode size:
                // no full-resolution RGBA intermediate, no Triangle resize.
                let rgba = bgra_frame_to_rgba_scaled(
                    &frame,
                    stride,
                    w,
                    h,
                    self.width as usize,
                    self.height as usize,
                );
                let raw = RawFrame::new(self.width, self.height, rgba);
                self.last_frame = Some(raw.clone());
                Ok(Some(raw))
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                // Desktop unchanged. On a forced keyframe, hand back the
                // cached frame so the host can re-encode it as IDR.
                if force_keyframe {
                    if let Some(cached) = &self.last_frame {
                        return Ok(Some(cached.clone()));
                    }
                }
                Ok(None)
            }
            Err(e) => {
                // Access lost (mode change, lock screen, monitor hotplug):
                // recreate the duplication handle instead of dying.
                self.errors += 1;
                if self.errors <= 3 || self.errors % 100 == 0 {
                    eprintln!("scrap frame error (recreate #{}): {e}", self.errors);
                }
                match self.recreate() {
                    Ok(()) => {
                        if force_keyframe {
                            if let Some(cached) = &self.last_frame {
                                return Ok(Some(cached.clone()));
                            }
                        }
                        Ok(None)
                    }
                    Err(re) => {
                        if self.errors <= 3 {
                            eprintln!("scrap recreate failed: {re:#}");
                        }
                        Ok(None)
                    }
                }
            }
        }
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
    fn next_frame(&mut self, _force_keyframe: bool) -> Result<Option<RawFrame>> {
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
        let f = s.next_frame(false).unwrap().unwrap();
        assert_eq!((f.width, f.height), (640, 480));
        assert_eq!(f.rgba.len(), 640 * 480 * 4);
        assert!(f.rgba.chunks(4).all(|p| p[3] == 255));
    }

    #[test]
    fn bgra_repack_with_stride_padding() {
        // 2x2 BGRA, stride 12 (4 bytes padding per row).
        let frame: Vec<u8> = vec![
            10, 20, 30, 0, 40, 50, 60, 0, 99, 99, 99, 99, // row 0 + pad
            70, 80, 90, 0, 100, 110, 120, 0, 88, 88, 88, 88, // row 1 + pad
        ];
        let rgba = bgra_frame_to_rgba(&frame, 12, 2, 2);
        assert_eq!(
            rgba,
            vec![
                30, 20, 10, 255, 60, 50, 40, 255, // R,G,B,A
                90, 80, 70, 255, 120, 110, 100, 255,
            ]
        );
    }

    #[test]
    fn bgra_scaled_downsample_picks_nearest() {
        // 4x1 BGRA -> 2x1: picks source pixels 0 and 2.
        let frame: Vec<u8> = vec![
            1, 2, 3, 0, 4, 5, 6, 0, 7, 8, 9, 0, 10, 11, 12, 0,
        ];
        let rgba = bgra_frame_to_rgba_scaled(&frame, 16, 4, 1, 2, 1);
        assert_eq!(rgba, vec![3, 2, 1, 255, 9, 8, 7, 255]);
        // Identity size == plain repack.
        assert_eq!(
            bgra_frame_to_rgba_scaled(&frame, 16, 4, 1, 4, 1),
            bgra_frame_to_rgba(&frame, 16, 4, 1)
        );
    }

    #[test]
    fn encode_dims_cases() {
        assert_eq!(encode_dims(3840, 1080, 1920), (1920, 540));
        // Native mode (default): every resolution passes through, incl. ultrawide.
        assert_eq!(encode_dims(3840, 1080, 0), (3840, 1080));
        assert_eq!(encode_dims(3440, 1440, 0), (3440, 1440));
        assert_eq!(encode_dims(5120, 1440, 0), (5120, 1440));
        assert_eq!(encode_dims(1920, 1080, 0), (1920, 1080));
        assert_eq!(encode_dims(641, 481, 0), (640, 480));
        assert_eq!(encode_dims(1280, 720, 1920), (1280, 720));
    }

    /// Regression (Issue #5): scrap source must construct gracefully (real
    /// display here, Err on headless CI) and never panic on next_frame.
    #[cfg(windows)]
    #[test]
    fn scrap_source_constructs_gracefully() {
        match ScrapScreenSource::new(1920) {
            Ok(mut s) => {
                assert_eq!(s.width() % 2, 0);
                assert_eq!(s.height() % 2, 0);
                // Changed-only: Ok(None) on a static desktop is legitimate,
                // Ok(Some) with negotiated dims is too. Panic/Err is not.
                let r = s.next_frame(false);
                assert!(r.is_ok(), "next_frame must not Err: {r:?}");
                if let Ok(Some(f)) = &r {
                    assert_eq!((f.width, f.height), (s.width(), s.height()));
                }
            }
            Err(_) => { /* headless machine without displays: graceful */ }
        }
    }

    #[test]
    fn tile_layout_empty() {
        assert_eq!(tile_layout(&[]), (0, 0, vec![]));
    }

    #[test]
    fn tile_layout_single() {
        assert_eq!(tile_layout(&[(1920, 1080)]), (1920, 1080, vec![(0, 0)]));
    }

    /// Two same-height tiles sit side by side; total width is the sum.
    #[test]
    fn tile_layout_two_same_height() {
        assert_eq!(
            tile_layout(&[(1920, 1080), (1920, 1080)]),
            (3840, 1080, vec![(0, 0), (1920, 0)])
        );
    }

    /// Tiles of different heights are vertically centered against the
    /// tallest tile; widths accumulate left to right.
    #[test]
    fn tile_layout_different_heights_centered() {
        let (w, h, offsets) = tile_layout(&[(1920, 1080), (1280, 720), (800, 1000)]);
        assert_eq!(w, 1920 + 1280 + 800);
        assert_eq!(h, 1080);
        assert_eq!(offsets, vec![(0, 0), (1920, 180), (3200, 40)]);
        // Odd height difference truncates toward zero (integer division).
        let (_, _, offsets) = tile_layout(&[(100, 1081), (100, 720)]);
        assert_eq!(offsets, vec![(0, 0), (100, 180)]);
    }
}
