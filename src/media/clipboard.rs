//! System clipboard text access (Windows: CF_UNICODETEXT via Win32;
//! other platforms: no-op stubs — clipboard sync is a Windows-host
//! feature in v1, matching the capture backends in this build).

/// Current clipboard text, if it holds Unicode text.
pub fn get_text() -> Option<String> {
    #[cfg(windows)]
    {
        win_get_text()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Replace the clipboard content with `text`. Returns success.
pub fn set_text(text: &str) -> bool {
    #[cfg(windows)]
    {
        win_set_text(text)
    }
    #[cfg(not(windows))]
    {
        let _ = text;
        false
    }
}

#[cfg(windows)]
fn win_get_text() -> Option<String> {
    use std::ffi::c_void;
    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(hwnd: *mut c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn GetClipboardData(format: u32) -> *mut c_void;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalLock(handle: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(handle: *mut c_void) -> i32;
    }
    const CF_UNICODETEXT: u32 = 13;
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let result = (|| {
            let handle = GetClipboardData(CF_UNICODETEXT);
            if handle.is_null() {
                return None;
            }
            let ptr = GlobalLock(handle) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let text = String::from_utf16_lossy(slice);
            GlobalUnlock(handle);
            Some(text)
        })();
        CloseClipboard();
        result
    }
}

#[cfg(windows)]
fn win_set_text(text: &str) -> bool {
    use std::ffi::c_void;
    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(hwnd: *mut c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(format: u32, handle: *mut c_void) -> *mut c_void;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalLock(handle: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(handle: *mut c_void) -> i32;
        fn GlobalFree(handle: *mut c_void) -> *mut c_void;
    }
    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 0x0002;
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return false;
        }
        let ok = (|| {
            EmptyClipboard();
            let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let handle = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2);
            if handle.is_null() {
                return false;
            }
            let ptr = GlobalLock(handle) as *mut u16;
            if ptr.is_null() {
                GlobalFree(handle);
                return false;
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            GlobalUnlock(handle);
            // Clipboard owns the handle now (on success).
            SetClipboardData(CF_UNICODETEXT, handle) != std::ptr::null_mut()
                || {
                    GlobalFree(handle);
                    false
                }
        })();
        CloseClipboard();
        ok
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn clipboard_set_get_roundtrip() {
        // Tolerant: headless CI may have no clipboard owner available.
        if set_text("ParsRustClipboardTest123") {
            assert_eq!(get_text().as_deref(), Some("ParsRustClipboardTest123"));
        }
    }
}
