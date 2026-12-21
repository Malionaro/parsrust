//! Host-side cursor sampling for protocol::CursorShape (Issue #9).
//!
//! DXGI Desktop Duplication frames never include the cursor, so the host
//! polls Win32 cursor state (~20 Hz, only changes are sent): `GetCursorInfo`
//! for visibility/handle, then renders the cursor bitmap into a top-down
//! 32-bpp DIB section with `DrawIconEx` (GDI blends mask/alpha correctly —
//! no hand-rolled AND/XOR mask math). All GDI objects obtained per sample
//! are released before returning (at 20 Hz a leak would be fatal).

use crate::protocol::CursorShape;

#[derive(Debug, Clone, PartialEq)]
pub struct CursorSample {
    pub visible: bool,
    pub shape: CursorShape,
}

/// FNV-1a over the bitmap + geometry: stable identity for change detection
/// and client-side caching (handles alone are reused by Windows).
pub fn cursor_id(rgba: &[u8], w: u16, h: u16, hx: u16, hy: u16) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |b: u8| {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    };
    for b in rgba {
        mix(*b);
    }
    for v in [w, h, hx, hy] {
        mix((v & 0xff) as u8);
        mix((v >> 8) as u8);
    }
    hash
}

#[cfg(windows)]
fn fallback_icon() -> CursorShape {
    CursorShape::Icon { icon: "default".to_string() }
}

#[cfg(not(windows))]
pub fn sample_cursor() -> Option<CursorSample> {
    None
}

#[cfg(windows)]
pub fn sample_cursor() -> Option<CursorSample> {
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }
    #[repr(C)]
    struct CursorInfo {
        cb_size: u32,
        flags: u32,
        h_cursor: *mut c_void,
        pt_screen_pos: Point,
    }
    #[repr(C)]
    struct IconInfo {
        f_icon: i32,
        x_hotspot: u32,
        y_hotspot: u32,
        hbm_mask: *mut c_void,
        hbm_color: *mut c_void,
    }
    #[repr(C)]
    struct Bitmap {
        bm_type: i32,
        bm_width: i32,
        bm_height: i32,
        bm_width_bytes: i32,
        bm_planes: u16,
        bm_bits_pixel: u16,
        bm_bits: *mut c_void,
    }
    #[repr(C)]
    struct BitmapInfoHeader {
        bi_size: u32,
        bi_width: i32,
        bi_height: i32,
        bi_planes: u16,
        bi_bit_count: u16,
        bi_compression: u32,
        bi_size_image: u32,
        bi_x_pels: i32,
        bi_y_pels: i32,
        bi_clr_used: u32,
        bi_clr_important: u32,
    }
    #[repr(C)]
    struct BitmapInfo {
        bmi_header: BitmapInfoHeader,
        bmi_colors: [u32; 1],
    }

    #[link(name = "user32")]
    extern "system" {
        fn GetCursorInfo(pci: *mut CursorInfo) -> i32;
        fn GetIconInfo(hicon: *mut c_void, piconinfo: *mut IconInfo) -> i32;
        fn DrawIconEx(
            hdc: *mut c_void,
            x: i32,
            y: i32,
            hicon: *mut c_void,
            w: i32,
            h: i32,
            step: u32,
            hbr: *mut c_void,
            flags: u32,
        ) -> i32;
    }
    #[link(name = "gdi32")]
    extern "system" {
        fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
        fn CreateDIBSection(
            hdc: *mut c_void,
            bmi: *const BitmapInfo,
            usage: u32,
            bits: *mut *mut c_void,
            section: *mut c_void,
            offset: u32,
        ) -> *mut c_void;
        fn DeleteObject(obj: *mut c_void) -> i32;
        fn DeleteDC(hdc: *mut c_void) -> i32;
        fn SelectObject(hdc: *mut c_void, hgdiobj: *mut c_void) -> *mut c_void;
        fn GetObjectW(obj: *mut c_void, count: i32, buf: *mut c_void) -> i32;
    }

    const CURSOR_SHOWING: u32 = 0x0000_0001;
    const CURSOR_SUPPRESSED: u32 = 0x0000_0002;
    const DI_NORMAL: u32 = 0x0003;

    unsafe fn bitmap_size(hbm: *mut c_void) -> Option<(i32, i32)> {
        if hbm.is_null() {
            return None;
        }
        let mut bmp: Bitmap = zeroed();
        let n = GetObjectW(hbm, size_of::<Bitmap>() as i32, &mut bmp as *mut _ as *mut c_void);
        if n == 0 || bmp.bm_width <= 0 || bmp.bm_height == 0 {
            return None;
        }
        Some((bmp.bm_width, bmp.bm_height))
    }

    unsafe {
        let mut info: CursorInfo = zeroed();
        info.cb_size = size_of::<CursorInfo>() as u32;
        if GetCursorInfo(&mut info) == 0 || info.h_cursor.is_null() {
            return None;
        }
        let visible = (info.flags & CURSOR_SHOWING) != 0 && (info.flags & CURSOR_SUPPRESSED) == 0;
        if !visible {
            return Some(CursorSample { visible: false, shape: fallback_icon() });
        }
        let hcursor = info.h_cursor;
        let mut icon: IconInfo = zeroed();
        if GetIconInfo(hcursor, &mut icon) == 0 {
            return Some(CursorSample { visible: true, shape: fallback_icon() });
        }
        // From here on we own hbm_mask/hbm_color and must DeleteObject both.
        let extracted = (|| {
            let (mut w, mut h) = bitmap_size(icon.hbm_color)
                .filter(|(w, h)| *w > 0 && *h > 0)
                .or_else(|| {
                    // Monochrome cursor: mask bitmap is stacked AND over XOR.
                    bitmap_size(icon.hbm_mask).map(|(w, h)| (w, h / 2))
                })?;
            if w > 128 || h > 128 || w <= 0 || h <= 0 {
                return None;
            }
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() {
                return None;
            }
            let bmi = BitmapInfo {
                bmi_header: BitmapInfoHeader {
                    bi_size: size_of::<BitmapInfoHeader>() as u32,
                    bi_width: w,
                    bi_height: -h, // top-down
                    bi_planes: 1,
                    bi_bit_count: 32,
                    bi_compression: 0, // BI_RGB
                    bi_size_image: 0,
                    bi_x_pels: 0,
                    bi_y_pels: 0,
                    bi_clr_used: 0,
                    bi_clr_important: 0,
                },
                bmi_colors: [0],
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let section = CreateDIBSection(
                dc,
                &bmi,
                0, // DIB_RGB_COLORS
                &mut bits,
                std::ptr::null_mut(),
                0,
            );
            if section.is_null() || bits.is_null() {
                DeleteObject(section);
                DeleteDC(dc);
                return None;
            }
            // The section must be selected into the DC or DrawIconEx draws
            // into the DC's default bitmap and the section stays untouched.
            let old_obj = SelectObject(dc, section);
            let drawn = DrawIconEx(dc, 0, 0, hcursor, w, h, 0, std::ptr::null_mut(), DI_NORMAL);
            if !old_obj.is_null() {
                SelectObject(dc, old_obj);
            }
            let mut rgba: Option<Vec<u8>> = None;
            if drawn != 0 {
                let total = (w * h * 4) as usize;
                let src = std::slice::from_raw_parts(bits as *const u8, total);
                let mut out = Vec::with_capacity(total);
                for px in src.chunks_exact(4) {
                    // DIB is BGRA; alpha as drawn by DrawIconEx (opaque where
                    // the cursor is opaque on color cursors; some drivers
                    // leave alpha 0 — treat a fully-zero alpha plane as opaque).
                    out.push(px[2]);
                    out.push(px[1]);
                    out.push(px[0]);
                    out.push(px[3]);
                }
                if out.chunks_exact(4).all(|p| p[3] == 0) {
                    for p in out.chunks_exact_mut(4) {
                        p[3] = 255;
                    }
                }
                rgba = Some(out);
            }
            DeleteObject(section);
            DeleteDC(dc);
            rgba.map(|bytes| (bytes, w as u16, h as u16))
        })();
        let hx = icon.x_hotspot.min(u16::MAX as u32) as u16;
        let hy = icon.y_hotspot.min(u16::MAX as u32) as u16;
        if !icon.hbm_mask.is_null() {
            DeleteObject(icon.hbm_mask);
        }
        if !icon.hbm_color.is_null() {
            DeleteObject(icon.hbm_color);
        }
        match extracted {
            Some((rgba, w, h)) => {
                let id = cursor_id(&rgba, w, h, hx, hy);
                use base64::Engine as _;
                Some(CursorSample {
                    visible: true,
                    shape: CursorShape::Custom {
                        id,
                        w,
                        h,
                        hotspot_x: hx,
                        hotspot_y: hy,
                        rgba_b64: base64::engine::general_purpose::STANDARD.encode(rgba),
                    },
                })
            }
            None => Some(CursorSample { visible: true, shape: fallback_icon() }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_id_is_stable_and_content_sensitive() {
        let a = vec![255u8, 0, 0, 255, 0, 255, 0, 255];
        assert_eq!(cursor_id(&a, 2, 1, 0, 0), cursor_id(&a, 2, 1, 0, 0));
        let mut b = a.clone();
        b[0] = 0;
        assert_ne!(cursor_id(&a, 2, 1, 0, 0), cursor_id(&b, 2, 1, 0, 0));
        assert_ne!(cursor_id(&a, 2, 1, 0, 0), cursor_id(&a, 2, 1, 1, 0));
    }

    #[cfg(windows)]
    #[test]
    fn sample_cursor_never_panics() {
        // On this desktop a sample should succeed; on headless CI it may be
        // None. Either is fine — panicking/leaking is not.
        let _ = sample_cursor();
    }
}
