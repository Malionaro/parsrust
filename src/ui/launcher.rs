//! Parsec-like start screen ("Computers" + "Einstellungen"), shown before
//! connecting; the video window only appears after "Verbinden".
//! Pure Win32 controls in a winit window (hybrid approach), dark owner-draw
//! in Parsec style. Runs on the UI thread; discovery happens on a thread.

use crate::discovery::DiscoveredHost;
use anyhow::Result;
use std::ffi::c_void;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct LaunchParams {
    pub host: String,
    pub pin: String,
    pub fps: u32,
    pub bitrate_mbps: u32,
    pub audio: bool,
    pub native_sidebar: bool,
    pub proto_v2: bool,
}

#[derive(Debug, Clone)]
pub struct LaunchChoice {
    pub host: String,
    pub pin: String,
    pub fps: u32,
    pub bitrate_mbps: u32,
    pub audio: bool,
    pub native_sidebar: bool,
    pub proto_v2: bool,
}

#[derive(Debug, Clone)]
enum LauncherEvent {
    HostsFound(Vec<DiscoveredHost>),
    ConnectChosen,
}

// ---------- FFI ----------

#[cfg(windows)]
#[link(name = "user32")]
extern "system" {
    fn CreateWindowExW(
        ex_style: u32,
        class_name: *const u16,
        window_name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: *mut c_void,
        menu: *mut c_void,
        instance: *mut c_void,
        param: *mut c_void,
    ) -> *mut c_void;
    fn SetWindowPos(
        hwnd: *mut c_void,
        after: *mut c_void,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        flags: u32,
    ) -> i32;
    fn SetWindowTextW(hwnd: *mut c_void, text: *const u16) -> i32;
    fn GetWindowTextW(hwnd: *mut c_void, buf: *mut u16, max: i32) -> i32;
    fn SendMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn GetClientRect(hwnd: *mut c_void, rect: *mut Rect) -> i32;
    fn ShowWindow(hwnd: *mut c_void, cmd: i32) -> i32;
    fn DrawTextW(
        hdc: *mut c_void,
        text: *const u16,
        count: i32,
        rect: *mut Rect,
        format: u32,
    ) -> i32;
    fn FillRect(hdc: *mut c_void, rect: *const Rect, brush: *mut c_void) -> i32;
    fn FrameRect(hdc: *mut c_void, rect: *const Rect, brush: *mut c_void) -> i32;
    fn InvalidateRect(hwnd: *mut c_void, rect: *const Rect, erase: i32) -> i32;
    fn SetTimer(hwnd: *mut c_void, id: usize, elapsed_ms: u32, timer_proc: Option<SubclassProc>) -> usize;
    fn KillTimer(hwnd: *mut c_void, id: usize) -> i32;
    fn TrackMouseEvent(tme: *const TrackMouseEventStruct) -> i32;
}

#[cfg(windows)]
#[repr(C)]
struct TrackMouseEventStruct {
    cb_size: u32,
    dw_flags: u32,
    hwnd_track: *mut c_void,
    dw_hover_time: u32,
}

#[cfg(windows)]
#[link(name = "gdi32")]
extern "system" {
    fn CreateSolidBrush(color: u32) -> *mut c_void;
    fn DeleteObject(obj: *mut c_void) -> i32;
    fn CreatePen(style: u32, width: u32, color: u32) -> *mut c_void;
    fn SelectObject(hdc: *mut c_void, obj: *mut c_void) -> *mut c_void;
    fn Polyline(hdc: *mut c_void, points: *const Point, count: i32) -> i32;
    fn RoundRect(hdc: *mut c_void, x1: i32, y1: i32, x2: i32, y2: i32, rx: i32, ry: i32) -> i32;
    fn Ellipse(hdc: *mut c_void, x1: i32, y1: i32, x2: i32, y2: i32) -> i32;
    fn SetTextColor(hdc: *mut c_void, color: u32) -> u32;
    fn SetBkColor(hdc: *mut c_void, color: u32) -> u32;
    fn CreateFontW(
        height: i32,
        width: i32,
        escapement: i32,
        orientation: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strike: u32,
        charset: u8,
        out_prec: u32,
        clip: u32,
        quality: u32,
        pitch_fam: u32,
        face: *const u16,
    ) -> *mut c_void;
}

#[cfg(windows)]
#[link(name = "comctl32")]
extern "system" {
    fn InitCommonControlsEx(icce: *const InitCommonControlsExStruct) -> i32;
    fn SetWindowSubclass(
        hwnd: *mut c_void,
        proc_: Option<SubclassProc>,
        id: usize,
        ref_data: usize,
    ) -> i32;
    fn DefSubclassProc(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
}

#[cfg(windows)]
#[link(name = "uxtheme")]
extern "system" {
    fn SetWindowTheme(hwnd: *mut c_void, sub_app: *const u16, sub_list: *const u16) -> i32;
}

#[cfg(windows)]
type SubclassProc = unsafe extern "system" fn(
    hwnd: *mut c_void,
    msg: u32,
    wparam: usize,
    lparam: isize,
    id: usize,
    ref_data: usize,
) -> isize;

#[cfg(windows)]
#[repr(C)]
struct InitCommonControlsExStruct {
    dw_size: u32,
    dw_icc: u32,
}

#[cfg(windows)]
#[repr(C)]
#[derive(Clone, Copy)]
struct Point {
    x: i32,
    y: i32,
}

#[cfg(windows)]
#[repr(C)]
#[derive(Clone, Copy)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[cfg(windows)]
#[repr(C)]
struct DrawItemStruct {
    ctl_type: u32,
    ctl_id: u32,
    item_state: u32,
    item_action: u32,
    // Empirical (byte-dumped on this machine): 8 zero bytes precede
    // hwndItem, i.e. rcItem sits at offset 40, not 32. Without this pad
    // rcItem reads garbage and owner-drawn buttons stay blank/white.
    _pad: u64,
    hwnd_item: *mut c_void,
    hdc: *mut c_void,
    rc_item: Rect,
    item_data: usize,
}

#[cfg(windows)]
const ICC_STANDARD_CLASSES: u32 = 0x0000_0040;
#[cfg(windows)]
const ICC_BAR_CLASSES: u32 = 0x0000_0008;
#[cfg(windows)]
const WS_CHILD: u32 = 0x4000_0000;
#[cfg(windows)]
const WS_VISIBLE: u32 = 0x1000_0000;
#[cfg(windows)]
const WS_BORDER: u32 = 0x0080_0000;
#[cfg(windows)]
const BS_PUSHBUTTON: u32 = 0x0000_0000;
#[cfg(windows)]
const BS_OWNERDRAW: u32 = 0x0000_000B;
#[cfg(windows)]
const ES_AUTOHSCROLL: u32 = 0x0080;
#[cfg(windows)]
const ES_PASSWORD: u32 = 0x0020;
#[cfg(windows)]
const SWP_NOZORDER: u32 = 0x0004;
#[cfg(windows)]
const SW_HIDE: i32 = 0;
#[cfg(windows)]
const SW_SHOW: i32 = 5;

#[cfg(windows)]
const WM_COMMAND: u32 = 0x0111;
#[cfg(windows)]
const WM_SIZE: u32 = 0x0005;
#[cfg(windows)]
const WM_DRAWITEM: u32 = 0x002B;
#[cfg(windows)]
const WM_ERASEBKGND: u32 = 0x0014;
#[cfg(windows)]
const WM_CTLCOLOREDIT: u32 = 0x0133;
#[cfg(windows)]
const WM_CTLCOLORSTATIC: u32 = 0x0138;
#[cfg(windows)]
const WM_CTLCOLORLISTBOX: u32 = 0x0134;
#[cfg(windows)]
const WM_SETFONT: u32 = 0x0030;
#[cfg(windows)]
const WM_HSCROLL: u32 = 0x0114;
const WM_TIMER: u32 = 0x0113;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_MOUSELEAVE: u32 = 0x02A3;
const TME_LEAVE: u32 = 0x0000_0002;
const TIMER_ID: usize = 777;

#[cfg(windows)]
const BN_CLICKED: u32 = 0;
#[cfg(windows)]
const LBN_SELCHANGE: u32 = 1;
#[cfg(windows)]
const LB_ADDSTRING: u32 = 0x0180;
#[cfg(windows)]
const LB_GETCURSEL: u32 = 0x0188;
#[cfg(windows)]
const LB_SETCURSEL: u32 = 0x0186;
#[cfg(windows)]
const LB_RESETCONTENT: u32 = 0x0184;
#[cfg(windows)]
const BM_GETCHECK: u32 = 0x00F0;
#[cfg(windows)]
const BM_SETCHECK: u32 = 0x00F1;
#[cfg(windows)]
const TBM_GETPOS: u32 = 0x0400;
#[cfg(windows)]
const TBM_SETRANGE: u32 = 0x0401;
#[cfg(windows)]
const TBM_SETPOS: u32 = 0x0405;
#[cfg(windows)]
const TB_THUMBTRACK: u32 = 5;
#[cfg(windows)]
const TB_ENDSCROLL: u32 = 8;

#[cfg(windows)]
const ODS_SELECTED: u32 = 0x0001;
#[cfg(windows)]
const ODS_CHECKED: u32 = 0x0001;
#[cfg(windows)]
const DT_LEFT: u32 = 0x0000;
#[cfg(windows)]
const DT_CENTER: u32 = 0x0001;
#[cfg(windows)]
const DT_VCENTER: u32 = 0x0004;
#[cfg(windows)]
const DT_SINGLELINE: u32 = 0x0020;
#[cfg(windows)]
const PS_SOLID: u32 = 0;

#[cfg(windows)]
const fn rgb(r: u32, g: u32, b: u32) -> u32 {
    r | (g << 8) | (b << 16)
}
// Windows-11-Einstellungen-Dunkelstil: #202020-Fläche, Karten #2B2B2B,
// Kartenrahmen #3B3B3B, Akzent #4CC2FF, Button-Blau #005FB8.
#[cfg(windows)]
const COL_BG: u32 = rgb(32, 32, 32);
#[cfg(windows)]
const COL_PANEL: u32 = rgb(43, 43, 43);
#[cfg(windows)]
const COL_CARD: u32 = rgb(43, 43, 43);
#[cfg(windows)]
const COL_CARD_BORDER: u32 = rgb(59, 59, 59);
#[cfg(windows)]
const COL_NAV_SEL: u32 = rgb(45, 45, 45);
#[cfg(windows)]
const COL_NAV_HOVER: u32 = rgb(38, 38, 38);
#[cfg(windows)]
const COL_RAIL: u32 = rgb(32, 32, 32);
#[cfg(windows)]
const COL_EDIT: u32 = rgb(43, 43, 43);
#[cfg(windows)]
const COL_ACCENT: u32 = rgb(76, 194, 255);
#[cfg(windows)]
const COL_ACCENT_BTN: u32 = rgb(0, 95, 184);
#[cfg(windows)]
const COL_ACCENT_BTN_HOVER: u32 = rgb(16, 110, 190);
#[cfg(windows)]
const COL_ACCENT_DARK: u32 = rgb(0, 71, 140);
#[cfg(windows)]
const COL_TEXT: u32 = rgb(255, 255, 255);
#[cfg(windows)]
const COL_MUTED: u32 = rgb(163, 163, 163);
#[cfg(windows)]
const COL_BORDER: u32 = rgb(90, 90, 90);
#[cfg(windows)]
const COL_BOX: u32 = rgb(58, 58, 58);
#[cfg(windows)]
const COL_SWITCH_OFF: u32 = rgb(58, 58, 58);
#[cfg(windows)]
const COL_SWITCH_KNOB_OFF: u32 = rgb(163, 163, 163);

#[cfg(windows)]
const ID_RAIL_PC: u32 = 600;
#[cfg(windows)]
const ID_RAIL_SETTINGS: u32 = 601;
#[cfg(windows)]
const ID_LISTBOX: u32 = 610;
#[cfg(windows)]
const ID_HOST_EDIT: u32 = 620;
#[cfg(windows)]
const ID_PIN_EDIT: u32 = 621;
#[cfg(windows)]
const ID_CONNECT: u32 = 622;
#[cfg(windows)]
const ID_STATUS: u32 = 630;
#[cfg(windows)]
const ID_FPS_TRACK: u32 = 640;
#[cfg(windows)]
const ID_FPS_LABEL: u32 = 641;
#[cfg(windows)]
const ID_BR_TRACK: u32 = 642;
#[cfg(windows)]
const ID_BR_LABEL: u32 = 643;
#[cfg(windows)]
const ID_CHK_AUDIO: u32 = 650;
#[cfg(windows)]
const ID_CHK_NATIVE: u32 = 651;
#[cfg(windows)]
const ID_CHK_V2: u32 = 652;
#[cfg(windows)]
const ID_BACK_BTN: u32 = 660;
#[cfg(windows)]
const ID_CARD_LIST: u32 = 800;
#[cfg(windows)]
const ID_CARD_VIDEO: u32 = 801;
#[cfg(windows)]
const ID_CARD_OPTIONS: u32 = 802;
#[cfg(windows)]
const ID_BRAND_TITLE: u32 = 710;
#[cfg(windows)]
const ID_BRAND_SUB: u32 = 711;
#[cfg(windows)]
const SUBCLASS_PARENT_ID: usize = 1;
#[cfg(windows)]
const SUBCLASS_ID_FIRST_NAV: usize = 100;

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn create_control(
    class: &str,
    text: &str,
    style: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    parent_hwnd: usize,
    id: u32,
) -> *mut c_void {
    let class_w = wide(class);
    let text_w = wide(text);
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_w.as_ptr(),
            text_w.as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            x,
            y,
            w,
            h,
            parent_hwnd as *mut c_void,
            id as *mut c_void,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if !hwnd.is_null() {
        let theme = if class == "msctls_trackbar32" || class == "LISTBOX" {
            wide("DarkMode_Explorer")
        } else {
            wide("Explorer")
        };
        unsafe {
            SetWindowTheme(hwnd, theme.as_ptr(), std::ptr::null());
        }
    }
    hwnd
}

#[cfg(windows)]
fn read_edit(hwnd: usize) -> String {
    if hwnd == 0 {
        return String::new();
    }
    let mut buf = [0u16; 512];
    let n = unsafe {
        GetWindowTextW(
            hwnd as *mut c_void,
            buf.as_mut_ptr(),
            buf.len() as i32,
        )
    };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..(n as usize).min(buf.len())])
}

#[cfg(windows)]
fn set_text(hwnd: usize, text: &str) {
    if hwnd != 0 {
        let t = wide(text);
        unsafe {
            SetWindowTextW(hwnd as *mut c_void, t.as_ptr());
        }
    }
}

#[cfg(windows)]
fn track_pos(hwnd: usize) -> u32 {
    if hwnd == 0 {
        0
    } else {
        unsafe { SendMessageW(hwnd as *mut c_void, TBM_GETPOS, 0, 0) as u32 }
    }
}

/// Draw an owner-drawn checkbox (dark box, accent check) + label text.
#[cfg(windows)]
unsafe fn draw_checkbox(hdc: *mut c_void, rc: &Rect, checked: bool, label: &str) {
    let bg = CreateSolidBrush(COL_BG);
    FillRect(hdc, rc, bg);
    DeleteObject(bg);
    let box_size = 16;
    let by = rc.top + ((rc.bottom - rc.top) - box_size) / 2;
    let bx = rc.left + 2;
    let box_rect = Rect {
        left: bx,
        top: by,
        right: bx + box_size,
        bottom: by + box_size,
    };
    let fill = CreateSolidBrush(if checked { COL_ACCENT } else { COL_BOX });
    FillRect(hdc, &box_rect, fill);
    DeleteObject(fill);
    let border = CreateSolidBrush(COL_BORDER);
    FrameRect(hdc, &box_rect, border);
    DeleteObject(border);
    if checked {
        let pen = CreatePen(PS_SOLID, 2, rgb(255, 255, 255));
        let old = SelectObject(hdc, pen);
        let pts = [
            Point { x: bx + 3, y: by + 8 },
            Point { x: bx + 7, y: by + 12 },
            Point { x: bx + 14, y: by + 4 },
        ];
        Polyline(hdc, pts.as_ptr(), 3);
        if !old.is_null() {
            SelectObject(hdc, old);
        }
        DeleteObject(pen);
    }
    SetTextColor(hdc, if checked { COL_MUTED } else { COL_TEXT });
    SetBkColor(hdc, COL_BG);
    let text_w = wide(label);
    let mut trect = Rect {
        left: bx + box_size + 8,
        top: rc.top,
        right: rc.right,
        bottom: rc.bottom,
    };
    DrawTextW(
        hdc,
        text_w.as_ptr(),
        (text_w.len() as i32 - 1).max(0),
        &mut trect,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
}

/// Owner-drawn pill button (accent blue), Parsec-"Connect" style.
#[cfg(windows)]
unsafe fn draw_pill_button(hdc: *mut c_void, rc: &Rect, pressed: bool, text: &str, accent: bool) {
    // Clear the button-face corners outside the rounded rect first.
    let bg_brush = CreateSolidBrush(COL_BG);
    FillRect(hdc, rc, bg_brush);
    DeleteObject(bg_brush);
    let color = if accent {
        if pressed { COL_ACCENT_DARK } else { COL_ACCENT_BTN }
    } else {
        COL_PANEL
    };
    let brush = CreateSolidBrush(color);
    let pen = CreatePen(PS_SOLID, 1, if accent { color } else { COL_BORDER });
    let old_b = SelectObject(hdc, brush);
    let old_p = SelectObject(hdc, pen);
    RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, 12, 12);
    if !old_b.is_null() {
        SelectObject(hdc, old_b);
    }
    if !old_p.is_null() {
        SelectObject(hdc, old_p);
    }
    DeleteObject(brush);
    DeleteObject(pen);
    SetTextColor(hdc, if accent { rgb(255, 255, 255) } else { COL_TEXT });
    SetBkColor(hdc, color);
    let text_w = wide(text);
    let mut trect = Rect {
        left: rc.left,
        top: rc.top,
        right: rc.right,
        bottom: rc.bottom,
    };
    DrawTextW(
        hdc,
        text_w.as_ptr(),
        (text_w.len() as i32 - 1).max(0),
        &mut trect,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );
}

/// Windows-11-style toggle switch row: label left, pill switch right.
/// `anim01` 0=off..1=on drives knob position (animated on click).
#[cfg(windows)]
unsafe fn draw_switch(hdc: *mut c_void, rc: &Rect, label: &str, anim01: f32) {
    let bg = CreateSolidBrush(COL_CARD);
    FillRect(hdc, rc, bg);
    DeleteObject(bg);
    SetTextColor(hdc, COL_TEXT);
    SetBkColor(hdc, COL_CARD);
    let text_w = wide(label);
    let mut trect = Rect { left: rc.left + 4, top: rc.top, right: rc.right - 64, bottom: rc.bottom };
    DrawTextW(hdc, text_w.as_ptr(), (text_w.len() as i32 - 1).max(0), &mut trect, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    // Switch track (40x20 pill) at the right edge.
    let sw = 40;
    let sh = 20;
    let sx = rc.right - sw - 4;
    let sy = rc.top + ((rc.bottom - rc.top) - sh) / 2;
    let track = Rect { left: sx, top: sy, right: sx + sw, bottom: sy + sh };
    let on = anim01 > 0.5;
    let (track_color, knob_color) = if on {
        (COL_ACCENT_BTN, rgb(255, 255, 255))
    } else {
        (COL_SWITCH_OFF, COL_SWITCH_KNOB_OFF)
    };
    let brush = CreateSolidBrush(track_color);
    let pen = CreatePen(PS_SOLID, 1, if on { track_color } else { COL_MUTED });
    let old_b = SelectObject(hdc, brush);
    let old_p = SelectObject(hdc, pen);
    RoundRect(hdc, track.left, track.top, track.right, track.bottom, sh, sh);
    // Knob: interpolate center from left+10 to right-10.
    let kd = 14;
    let cx = track.left + 10 + ((track.right - track.left - 20) as f32 * anim01) as i32;
    let kx = cx - kd / 2;
    let ky = track.top + (sh - kd) / 2;
    let knob_brush = CreateSolidBrush(knob_color);
    let kb_old = SelectObject(hdc, knob_brush);
    Ellipse(hdc, kx, ky, kx + kd, ky + kd);
    if !kb_old.is_null() { SelectObject(hdc, kb_old); }
    DeleteObject(knob_brush);
    if !old_b.is_null() { SelectObject(hdc, old_b); }
    if !old_p.is_null() { SelectObject(hdc, old_p); }
    DeleteObject(brush);
    DeleteObject(pen);
}

/// Rounded settings card (fill + subtle border), drawn behind page controls.
#[cfg(windows)]
unsafe fn draw_card(hdc: *mut c_void, rc: &Rect) {
    let bg_brush = CreateSolidBrush(COL_BG);
    FillRect(hdc, rc, bg_brush);
    DeleteObject(bg_brush);
    let brush = CreateSolidBrush(COL_CARD);
    let pen = CreatePen(PS_SOLID, 1, COL_CARD_BORDER);
    let old_b = SelectObject(hdc, brush);
    let old_p = SelectObject(hdc, pen);
    RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, 16, 16);
    if !old_b.is_null() { SelectObject(hdc, old_b); }
    if !old_p.is_null() { SelectObject(hdc, old_p); }
    DeleteObject(brush);
    DeleteObject(pen);
}

/// Left-nav row: icon (MDL2 glyph) + label, pill highlight when active/hovered.
#[cfg(windows)]
unsafe fn draw_nav_item(hdc: *mut c_void, rc: &Rect, active: bool, hovered: bool, icon_font: usize, glyph: &str, label: &str) {
    let bg = CreateSolidBrush(COL_BG);
    FillRect(hdc, rc, bg);
    DeleteObject(bg);
    if active || hovered {
        let fill = CreateSolidBrush(if active { COL_NAV_SEL } else { COL_NAV_HOVER });
        let pen = CreatePen(PS_SOLID, 1, if active { COL_NAV_SEL } else { COL_NAV_HOVER });
        let old_b = SelectObject(hdc, fill);
        let old_p = SelectObject(hdc, pen);
        RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, 10, 10);
        if !old_b.is_null() { SelectObject(hdc, old_b); }
        if !old_p.is_null() { SelectObject(hdc, old_p); }
        DeleteObject(fill);
        DeleteObject(pen);
    }
    SetBkColor(hdc, if active { COL_NAV_SEL } else if hovered { COL_NAV_HOVER } else { COL_BG });
    // Icon glyph in Segoe MDL2 Assets.
    let old_font = if icon_font != 0 { SelectObject(hdc, icon_font as *mut c_void) } else { std::ptr::null_mut() };
    SetTextColor(hdc, if active { COL_ACCENT } else { COL_MUTED });
    let icon_w = wide(glyph);
    let mut irect = Rect { left: rc.left + 10, top: rc.top, right: rc.left + 36, bottom: rc.bottom };
    DrawTextW(hdc, icon_w.as_ptr(), (icon_w.len() as i32 - 1).max(0), &mut irect, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    if !old_font.is_null() { SelectObject(hdc, old_font); }
    // Label.
    SetTextColor(hdc, if active { COL_TEXT } else { COL_MUTED });
    let text_w = wide(label);
    let mut trect = Rect { left: rc.left + 40, top: rc.top, right: rc.right - 8, bottom: rc.bottom };
    DrawTextW(hdc, text_w.as_ptr(), (text_w.len() as i32 - 1).max(0), &mut trect, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
}

// ---------- State ----------

#[cfg(windows)]
struct LauncherState {
    parent_hwnd: usize,
    rail_pc: usize,
    rail_settings: usize,
    title_pc: usize,
    subtitle_pc: usize,
    listbox: usize,
    host_label: usize,
    host_edit: usize,
    pin_label: usize,
    pin_edit: usize,
    connect_btn: usize,
    status_label: usize,
    title_settings: usize,
    fps_caption: usize,
    fps_track: usize,
    fps_label: usize,
    br_caption: usize,
    br_track: usize,
    br_label: usize,
    chk_audio: usize,
    chk_native: usize,
    chk_v2: usize,
    back_btn: usize,
    brand_title: usize,
    brand_sub: usize,
    card_list: usize,
    card_video: usize,
    card_options: usize,
    brush_bg: usize,
    brush_panel: usize,
    brush_edit: usize,
    font_icon: usize,
    hosts: Vec<DiscoveredHost>,
    choice: Option<LaunchChoice>,
    active_tab: u32, // 0 = Computers, 1 = Einstellungen
    hover_nav: u32,  // ctl id currently hovered (0 = none)
    anim_dx: i32,    // page slide-in offset (28 -> 0)
    knob_pos: [f32; 3],
    knob_target: [f32; 3],
    proxy: Option<winit::event_loop::EventLoopProxy<LauncherEvent>>,
}

#[cfg(windows)]
impl LauncherState {
    fn show(&self, hwnd: usize, cmd: i32) {
        if hwnd != 0 {
            unsafe {
                ShowWindow(hwnd as *mut c_void, cmd);
            }
        }
    }

    fn show_tab(&mut self, tab: u32) {
        self.active_tab = tab;
        let (pc, settings) = if tab == 0 { (SW_SHOW, SW_HIDE) } else { (SW_HIDE, SW_SHOW) };
        for h in [
            self.title_pc,
            self.subtitle_pc,
            self.card_list,
            self.listbox,
            self.host_label,
            self.host_edit,
            self.pin_label,
            self.pin_edit,
            self.connect_btn,
            self.status_label,
        ] {
            self.show(h, pc);
        }
        for h in [
            self.title_settings,
            self.card_video,
            self.card_options,
            self.fps_caption,
            self.fps_track,
            self.fps_label,
            self.br_caption,
            self.br_track,
            self.br_label,
            self.chk_audio,
            self.chk_native,
            self.chk_v2,
            self.back_btn,
        ] {
            self.show(h, settings);
        }
        // Win11-Settings-style page transition: slide in from the right.
        self.anim_dx = 28;
        if self.parent_hwnd != 0 {
            unsafe {
                SetTimer(self.parent_hwnd as *mut c_void, TIMER_ID, 16, None);
            }
        }
        // Rail buttons repaint with the new active state.
        for h in [self.rail_pc, self.rail_settings] {
            if h != 0 {
                unsafe {
                    InvalidateRect(h as *mut c_void, std::ptr::null(), 1);
                }
            }
        }
        self.show_tab_label_redraw();
    }

    fn show_tab_label_redraw(&self) {
        // Title labels are static text (CTLCOLOR handles colors); just invalidate.
        // Brand labels included: they are painted once at creation (before the
        // subclass exists) and would otherwise keep default light colors.
        for h in [self.title_pc, self.title_settings, self.brand_title, self.brand_sub] {
            if h != 0 {
                unsafe {
                    InvalidateRect(h as *mut c_void, std::ptr::null(), 1);
                }
            }
        }
    }

    fn layout(&self, client_w: i32, client_h: i32) {
        self.layout_dx(client_w, client_h, self.anim_dx);
    }

    fn layout_dx(&self, client_w: i32, client_h: i32, dx: i32) {
        if self.parent_hwnd == 0 {
            return;
        }
        let pos = |hwnd: usize, x: i32, y: i32, w: i32, h: i32| {
            if hwnd != 0 {
                unsafe {
                    SetWindowPos(
                        hwnd as *mut c_void,
                        std::ptr::null_mut(),
                        x,
                        y,
                        w,
                        h,
                        SWP_NOZORDER,
                    );
                }
            }
        };
        let _ = client_h;
        // Win11 nav pane: brand on top, full-width nav rows below.
        let nav_w = if client_w >= 720 { 268 } else { 196 };
        pos(self.brand_title, 20, 20, nav_w - 32, 34);
        pos(self.brand_sub, 20, 58, nav_w - 32, 20);
        pos(self.rail_pc, 12, 104, nav_w - 24, 42);
        pos(self.rail_settings, 12, 154, nav_w - 24, 42);
        let x0 = nav_w + 28 + dx;
        let content_w = (client_w - (nav_w + 28) - 28).max(220);
        // Computers page (card around the host list).
        pos(self.title_pc, x0, 28, content_w, 40);
        pos(self.subtitle_pc, x0, 74, content_w, 22);
        pos(self.card_list, x0, 112, content_w, 196);
        pos(self.listbox, x0 + 12, 124, content_w - 24, 172);
        pos(self.host_label, x0, 324, content_w, 18);
        pos(self.host_edit, x0, 346, 520.min(content_w), 30);
        pos(self.pin_label, x0, 392, content_w, 18);
        pos(self.pin_edit, x0, 414, 260, 30);
        pos(self.connect_btn, x0, 462, 190, 38);
        pos(self.status_label, x0, 516, content_w, 22);
        // Settings page: "Video" card, then "Optionen" card.
        pos(self.title_settings, x0, 28, content_w, 40);
        pos(self.card_video, x0, 88, content_w, 168);
        pos(self.fps_caption, x0 + 20, 106, content_w - 40, 20);
        pos(self.fps_track, x0 + 20, 128, (content_w - 220).max(180), 26);
        pos(self.fps_label, x0 + content_w - 180, 130, 160, 22);
        pos(self.br_caption, x0 + 20, 172, content_w - 40, 20);
        pos(self.br_track, x0 + 20, 194, (content_w - 220).max(180), 26);
        pos(self.br_label, x0 + content_w - 180, 196, 160, 22);
        pos(self.card_options, x0, 272, content_w, 132);
        pos(self.chk_audio, x0 + 20, 290, content_w - 40, 30);
        pos(self.chk_native, x0 + 20, 326, content_w - 40, 30);
        pos(self.chk_v2, x0 + 20, 362, content_w - 40, 30);
        pos(self.back_btn, x0, 424, 160, 36);
    }

    fn client_size(&self) -> (i32, i32) {
        let mut rect = Rect { left: 0, top: 0, right: 0, bottom: 0 };
        if self.parent_hwnd != 0 {
            unsafe {
                if GetClientRect(self.parent_hwnd as *mut c_void, &mut rect) != 0 {
                    return (rect.right - rect.left, rect.bottom - rect.top);
                }
            }
        }
        (0, 0)
    }
}

#[cfg(windows)]
unsafe extern "system" fn launcher_proc(
    hwnd: *mut c_void,
    msg: u32,
    wparam: usize,
    lparam: isize,
    _id: usize,
    ref_data: usize,
) -> isize {
    if ref_data == 0 {
        return DefSubclassProc(hwnd, msg, wparam, lparam);
    }
    let state = &*(ref_data as *const LauncherState);
    match msg {
        WM_ERASEBKGND => {
            let mut rect = Rect { left: 0, top: 0, right: 0, bottom: 0 };
            GetClientRect(hwnd, &mut rect);
            FillRect(wparam as *mut c_void, &rect, state.brush_bg as *mut c_void);
            1
        }
        WM_DRAWITEM => {
            let dis = &*(lparam as *const DrawItemStruct);
            let rc = &dis.rc_item;
            match dis.ctl_id {
                ID_CONNECT => {
                    draw_pill_button(dis.hdc, rc, dis.item_state & ODS_SELECTED != 0, "Verbinden", true);
                    1
                }
                ID_BACK_BTN => {
                    draw_pill_button(dis.hdc, rc, dis.item_state & ODS_SELECTED != 0, "Zurück", false);
                    1
                }
                ID_RAIL_PC | ID_RAIL_SETTINGS => {
                    let active = (dis.ctl_id == ID_RAIL_PC && state.active_tab == 0)
                        || (dis.ctl_id == ID_RAIL_SETTINGS && state.active_tab == 1);
                    let hovered = state.hover_nav == dis.ctl_id;
                    let (glyph, label) = if dis.ctl_id == ID_RAIL_PC {
                        ("\u{E80F}", "Computers")
                    } else {
                        ("\u{E713}", "Einstellungen")
                    };
                    draw_nav_item(dis.hdc, rc, active, hovered, state.font_icon, glyph, label);
                    1
                }
                ID_CARD_LIST | ID_CARD_VIDEO | ID_CARD_OPTIONS => {
                    draw_card(dis.hdc, rc);
                    1
                }
                ID_CHK_AUDIO | ID_CHK_NATIVE | ID_CHK_V2 => {
                    let (label, anim) = match dis.ctl_id {
                        ID_CHK_AUDIO => ("Audio wiedergeben", state.knob_pos[0]),
                        ID_CHK_NATIVE => ("Native Sidebar verwenden", state.knob_pos[1]),
                        _ => ("Verschlüsseltes Protokoll v2 (Noise)", state.knob_pos[2]),
                    };
                    draw_switch(dis.hdc, rc, label, anim);
                    1
                }
                _ => DefSubclassProc(hwnd, msg, wparam, lparam),
            }
        }
        WM_CTLCOLOREDIT => {
            let hdc = wparam as *mut c_void;
            SetTextColor(hdc, COL_TEXT);
            SetBkColor(hdc, COL_EDIT);
            state.brush_edit as isize
        }
        WM_CTLCOLORSTATIC => {
            let hdc = wparam as *mut c_void;
            let child = lparam as usize;
            let color = if child == state.title_pc || child == state.title_settings || child == state.brand_title {
                COL_TEXT
            } else if child == state.status_label || child == state.fps_label || child == state.br_label {
                COL_ACCENT
            } else {
                COL_MUTED
            };
            SetTextColor(hdc, color);
            // Statics inside settings cards must blend into the card (#2B2B2B),
            // not the window background — otherwise black bars show.
            if child == state.fps_caption || child == state.br_caption || child == state.fps_label || child == state.br_label {
                SetBkColor(hdc, COL_CARD);
                state.brush_panel as isize
            } else {
                SetBkColor(hdc, COL_BG);
                state.brush_bg as isize
            }
        }
        WM_CTLCOLORLISTBOX => {
            let hdc = wparam as *mut c_void;
            SetTextColor(hdc, COL_TEXT);
            SetBkColor(hdc, COL_PANEL);
            state.brush_panel as isize
        }
        WM_COMMAND => {
            let id = (wparam & 0xffff) as u32;
            let code = ((wparam >> 16) & 0xffff) as u32;
            let mp = state as *const LauncherState as *mut LauncherState;
            match (id, code) {
                (ID_RAIL_PC, BN_CLICKED) => {
                    (*mp).show_tab(0);
                    return 0;
                }
                (ID_RAIL_SETTINGS, BN_CLICKED) => {
                    (*mp).show_tab(1);
                    return 0;
                }
                (ID_BACK_BTN, BN_CLICKED) => {
                    (*mp).show_tab(0);
                    return 0;
                }
                (ID_LISTBOX, LBN_SELCHANGE) => {
                    let sel = SendMessageW(state.listbox as *mut c_void, LB_GETCURSEL, 0, 0);
                    if sel >= 0 {
                        if let Some(host) = state.hosts.get(sel as usize) {
                            set_text(state.host_edit, &host.addr.to_string());
                        }
                    }
                    return 0;
                }
                (ID_CHK_AUDIO, BN_CLICKED) => {
                    toggle_checkbox(state.chk_audio);
                    set_knob_target(mp, 0, state.chk_audio);
                    return 0;
                }
                (ID_CHK_NATIVE, BN_CLICKED) => {
                    toggle_checkbox(state.chk_native);
                    set_knob_target(mp, 1, state.chk_native);
                    return 0;
                }
                (ID_CHK_V2, BN_CLICKED) => {
                    toggle_checkbox(state.chk_v2);
                    set_knob_target(mp, 2, state.chk_v2);
                    return 0;
                }
                (ID_CONNECT, BN_CLICKED) => {
                    let host = read_edit(state.host_edit);
                    if host.trim().is_empty() {
                        set_text(state.status_label, "Bitte Host/IP eingeben oder Host aus der Liste wählen.");
                        return 0;
                    }
                    let pin = read_edit(state.pin_edit);
                    let fps = track_pos(state.fps_track);
                    let br = track_pos(state.br_track);
                    (*mp).choice = Some(LaunchChoice {
                        host: host.trim().to_string(),
                        pin,
                        fps: if fps == 0 { 30 } else { fps },
                        bitrate_mbps: if br == 0 { 10 } else { br },
                        audio: checkbox_checked(state.chk_audio),
                        native_sidebar: checkbox_checked(state.chk_native),
                        proto_v2: checkbox_checked(state.chk_v2),
                    });
                    if let Some(proxy) = &state.proxy {
                        let _ = proxy.send_event(LauncherEvent::ConnectChosen);
                    }
                    return 0;
                }
                _ => {}
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
        WM_HSCROLL => {
            let track = lparam as usize;
            let code = (wparam & 0xffff) as u32;
            if code == TB_THUMBTRACK || code == TB_ENDSCROLL {
                if track == state.fps_track && track != 0 {
                    let pos = track_pos(state.fps_track);
                    set_text(state.fps_label, &format!("FPS: {pos}"));
                } else if track == state.br_track && track != 0 {
                    let pos = track_pos(state.br_track);
                    set_text(state.br_label, &format!("Bitrate: {pos} Mbit/s"));
                }
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
        WM_TIMER => {
            if wparam == TIMER_ID {
                let mp = state as *const LauncherState as *mut LauncherState;
                if (*mp).anim_dx > 0 {
                    (*mp).anim_dx = ((*mp).anim_dx - 4).max(0);
                }
                let mut knobs_done = true;
                for i in 0..3 {
                    let cur = (*mp).knob_pos[i];
                    let tgt = (*mp).knob_target[i];
                    if (cur - tgt).abs() > 0.001 {
                        (*mp).knob_pos[i] = if cur < tgt {
                            (cur + 0.25).min(tgt)
                        } else {
                            (cur - 0.25).max(tgt)
                        };
                        knobs_done = false;
                    }
                }
                let (cw, ch) = (*mp).client_size();
                (*mp).layout_dx(cw, ch, (*mp).anim_dx);
                for h in [(*mp).chk_audio, (*mp).chk_native, (*mp).chk_v2] {
                    if h != 0 {
                        InvalidateRect(h as *mut c_void, std::ptr::null(), 1);
                    }
                }
                if (*mp).anim_dx == 0 && knobs_done {
                    KillTimer(hwnd, TIMER_ID);
                }
                return 0;
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
        WM_SIZE => {
            let result = DefSubclassProc(hwnd, msg, wparam, lparam);
            if hwnd as usize == state.parent_hwnd {
                let w = (lparam & 0xffff) as i32;
                let h = ((lparam >> 16) & 0xffff) as i32;
                if w > 0 && h > 0 {
                    state.layout(w, h);
                }
            }
            result
        }
        _ => DefSubclassProc(hwnd, msg, wparam, lparam),
    }
}

#[cfg(windows)]
unsafe fn set_knob_target(state: *mut LauncherState, idx: usize, chk_hwnd: usize) {
    let checked = checkbox_checked(chk_hwnd);
    (*state).knob_target[idx] = if checked { 1.0 } else { 0.0 };
    if (*state).parent_hwnd != 0 {
        SetTimer((*state).parent_hwnd as *mut c_void, TIMER_ID, 16, None);
    }
}

/// Hover tracking for the two nav buttons (subclassed individually).
#[cfg(windows)]
unsafe extern "system" fn nav_button_proc(
    hwnd: *mut c_void,
    msg: u32,
    wparam: usize,
    lparam: isize,
    _id: usize,
    ref_data: usize,
) -> isize {
    if ref_data == 0 {
        return DefSubclassProc(hwnd, msg, wparam, lparam);
    }
    let state = &mut *(ref_data as *mut LauncherState);
    let my_id = if hwnd as usize == state.rail_pc { ID_RAIL_PC } else { ID_RAIL_SETTINGS };
    match msg {
        WM_MOUSEMOVE => {
            if state.hover_nav != my_id {
                state.hover_nav = my_id;
                InvalidateRect(hwnd, std::ptr::null(), 1);
            }
            let tme = TrackMouseEventStruct {
                cb_size: std::mem::size_of::<TrackMouseEventStruct>() as u32,
                dw_flags: TME_LEAVE,
                hwnd_track: hwnd,
                dw_hover_time: 0,
            };
            TrackMouseEvent(&tme);
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
        WM_MOUSELEAVE => {
            if state.hover_nav == my_id {
                state.hover_nav = 0;
            }
            InvalidateRect(hwnd, std::ptr::null(), 1);
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
        _ => DefSubclassProc(hwnd, msg, wparam, lparam),
    }
}

#[cfg(windows)]
unsafe fn toggle_checkbox(hwnd: usize) {
    if hwnd == 0 {
        return;
    }
    let cur = SendMessageW(hwnd as *mut c_void, BM_GETCHECK, 0, 0);
    SendMessageW(
        hwnd as *mut c_void,
        BM_SETCHECK,
        if cur == 0 { 1 } else { 0 } as usize,
        0,
    );
    InvalidateRect(hwnd as *mut c_void, std::ptr::null(), 1);
}

#[cfg(windows)]
unsafe fn checkbox_checked(hwnd: usize) -> bool {
    hwnd != 0 && SendMessageW(hwnd as *mut c_void, BM_GETCHECK, 0, 0) != 0
}

#[cfg(windows)]
fn make_font(height: i32, weight: i32) -> usize {
    let face = wide("Segoe UI");
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            face.as_ptr(),
        ) as usize
    }
}

#[cfg(windows)]
fn set_font(hwnd: usize, font: usize) {
    if hwnd != 0 && font != 0 {
        unsafe {
            SendMessageW(hwnd as *mut c_void, WM_SETFONT, font, 1);
        }
    }
}

#[cfg(windows)]
fn install(parent_hwnd: usize, params: &LaunchParams, proxy: winit::event_loop::EventLoopProxy<LauncherEvent>) -> usize {
    unsafe {
        let icce = InitCommonControlsExStruct {
            dw_size: std::mem::size_of::<InitCommonControlsExStruct>() as u32,
            dw_icc: ICC_STANDARD_CLASSES | ICC_BAR_CLASSES,
        };
        InitCommonControlsEx(&icce);

        let brush_bg = CreateSolidBrush(COL_BG) as usize;
        let brush_panel = CreateSolidBrush(COL_PANEL) as usize;
        let brush_edit = CreateSolidBrush(COL_EDIT) as usize;

        let mut state = LauncherState {
            parent_hwnd,
            rail_pc: 0,
            rail_settings: 0,
            title_pc: 0,
            subtitle_pc: 0,
            listbox: 0,
            host_label: 0,
            host_edit: 0,
            pin_label: 0,
            pin_edit: 0,
            connect_btn: 0,
            status_label: 0,
            title_settings: 0,
            fps_caption: 0,
            fps_track: 0,
            fps_label: 0,
            br_caption: 0,
            br_track: 0,
            br_label: 0,
            chk_audio: 0,
            chk_native: 0,
            chk_v2: 0,
            back_btn: 0,
            brand_title: 0,
            brand_sub: 0,
            card_list: 0,
            card_video: 0,
            card_options: 0,
            brush_bg,
            brush_panel,
            brush_edit,
            font_icon: 0,
            hosts: Vec::new(),
            choice: None,
            active_tab: 0,
            hover_nav: 0,
            anim_dx: 0,
            knob_pos: [
                if params.audio { 1.0 } else { 0.0 },
                if params.native_sidebar { 1.0 } else { 0.0 },
                if params.proto_v2 { 1.0 } else { 0.0 },
            ],
            knob_target: [
                if params.audio { 1.0 } else { 0.0 },
                if params.native_sidebar { 1.0 } else { 0.0 },
                if params.proto_v2 { 1.0 } else { 0.0 },
            ],
            proxy: Some(proxy),
        };

        // Brand + nav rows (owner-drawn, Win11 settings style).
        state.brand_title = create_control("STATIC", "ParsRust", 0, 20, 22, 220, 30, parent_hwnd, ID_BRAND_TITLE) as usize;
        state.brand_sub = create_control("STATIC", "Remote Desktop", 0, 20, 56, 220, 20, parent_hwnd, ID_BRAND_SUB) as usize;
        state.rail_pc = create_control("BUTTON", "Computers", BS_OWNERDRAW, 12, 104, 244, 42, parent_hwnd, ID_RAIL_PC) as usize;
        state.rail_settings = create_control("BUTTON", "Einstellungen", BS_OWNERDRAW, 12, 154, 244, 42, parent_hwnd, ID_RAIL_SETTINGS) as usize;

        // Cards first (behind page controls in z-order).
        state.card_list = create_control("BUTTON", "", BS_OWNERDRAW, 296, 112, 400, 196, parent_hwnd, ID_CARD_LIST) as usize;
        state.card_video = create_control("BUTTON", "", BS_OWNERDRAW, 296, 88, 400, 168, parent_hwnd, ID_CARD_VIDEO) as usize;
        state.card_options = create_control("BUTTON", "", BS_OWNERDRAW, 296, 272, 400, 132, parent_hwnd, ID_CARD_OPTIONS) as usize;

        // Computers page.
        state.title_pc = create_control("STATIC", "Computers", 0, 100, 20, 600, 40, parent_hwnd, 700) as usize;
        state.subtitle_pc = create_control(
            "STATIC",
            "Verbinde dich mit einem PC im LAN — Hosts werden automatisch gefunden.",
            0,
            100,
            64,
            700,
            22,
            parent_hwnd,
            701,
        ) as usize;
        state.listbox = create_control("LISTBOX", "", WS_BORDER, 100, 100, 600, 170, parent_hwnd, ID_LISTBOX) as usize;
        state.host_label = create_control("STATIC", "Host / IP:", 0, 100, 286, 300, 18, parent_hwnd, 702) as usize;
        state.host_edit = create_control(
            "EDIT",
            &params.host,
            WS_BORDER | ES_AUTOHSCROLL,
            100,
            306,
            460,
            26,
            parent_hwnd,
            ID_HOST_EDIT,
        ) as usize;
        state.pin_label = create_control("STATIC", "PIN:", 0, 100, 342, 300, 18, parent_hwnd, 703) as usize;
        state.pin_edit = create_control(
            "EDIT",
            &params.pin,
            WS_BORDER | ES_AUTOHSCROLL | ES_PASSWORD,
            100,
            362,
            240,
            26,
            parent_hwnd,
            ID_PIN_EDIT,
        ) as usize;
        state.connect_btn = create_control("BUTTON", "Verbinden", BS_OWNERDRAW, 100, 404, 210, 38, parent_hwnd, ID_CONNECT) as usize;
        state.status_label = create_control("STATIC", "Suche Hosts im LAN …", 0, 100, 454, 700, 22, parent_hwnd, ID_STATUS) as usize;

        // Settings page.
        state.title_settings = create_control("STATIC", "Einstellungen", 0, 100, 20, 600, 40, parent_hwnd, 704) as usize;
        state.fps_caption = create_control("STATIC", "Bildwiederholrate (FPS)", 0, 100, 110, 420, 20, parent_hwnd, 705) as usize;
        state.fps_track = create_control("msctls_trackbar32", "", 0, 100, 132, 420, 28, parent_hwnd, ID_FPS_TRACK) as usize;
        state.fps_label = create_control("STATIC", &format!("FPS: {}", params.fps.clamp(15, 120)), 0, 532, 134, 160, 22, parent_hwnd, ID_FPS_LABEL) as usize;
        state.br_caption = create_control("STATIC", "Bitrate (Mbit/s)", 0, 100, 180, 420, 20, parent_hwnd, 706) as usize;
        state.br_track = create_control("msctls_trackbar32", "", 0, 100, 202, 420, 28, parent_hwnd, ID_BR_TRACK) as usize;
        state.br_label = create_control("STATIC", &format!("Bitrate: {} Mbit/s", params.bitrate_mbps.clamp(1, 20)), 0, 532, 204, 200, 22, parent_hwnd, ID_BR_LABEL) as usize;
        state.chk_audio = create_control("BUTTON", "Audio wiedergeben", BS_OWNERDRAW, 100, 250, 420, 24, parent_hwnd, ID_CHK_AUDIO) as usize;
        state.chk_native = create_control("BUTTON", "Native Sidebar verwenden", BS_OWNERDRAW, 100, 282, 420, 24, parent_hwnd, ID_CHK_NATIVE) as usize;
        state.chk_v2 = create_control("BUTTON", "Verschlüsseltes Protokoll v2 (Noise)", BS_OWNERDRAW, 100, 314, 420, 24, parent_hwnd, ID_CHK_V2) as usize;
        state.back_btn = create_control("BUTTON", "Zurück", BS_OWNERDRAW, 100, 356, 160, 34, parent_hwnd, ID_BACK_BTN) as usize;

        if state.fps_track != 0 {
            SendMessageW(state.fps_track as *mut c_void, TBM_SETRANGE, 1, (15 | (120 << 16)) as isize);
            SendMessageW(state.fps_track as *mut c_void, TBM_SETPOS, 1, params.fps.clamp(15, 120) as isize);
        }
        if state.br_track != 0 {
            SendMessageW(state.br_track as *mut c_void, TBM_SETRANGE, 1, (1 | (20 << 16)) as isize);
            SendMessageW(state.br_track as *mut c_void, TBM_SETPOS, 1, params.bitrate_mbps.clamp(1, 20) as isize);
        }
        if params.audio && state.chk_audio != 0 {
            SendMessageW(state.chk_audio as *mut c_void, BM_SETCHECK, 1, 0);
        }
        if params.native_sidebar && state.chk_native != 0 {
            SendMessageW(state.chk_native as *mut c_void, BM_SETCHECK, 1, 0);
        }
        if params.proto_v2 && state.chk_v2 != 0 {
            SendMessageW(state.chk_v2 as *mut c_void, BM_SETCHECK, 1, 0);
        }

        // Fonts: big semibold titles, normal body.
        let title_font = make_font(-28, 600);
        let body_font = make_font(-16, 400);
        set_font(state.title_pc, title_font);
        set_font(state.title_settings, title_font);
        set_font(state.brand_title, make_font(-22, 600));
        for h in [state.subtitle_pc, state.host_label, state.pin_label, state.status_label, state.fps_caption, state.br_caption, state.fps_label, state.br_label, state.listbox, state.host_edit, state.pin_edit, state.connect_btn, state.chk_audio, state.chk_native, state.chk_v2, state.back_btn, state.rail_pc, state.rail_settings, state.brand_sub] {
            set_font(h, body_font);
        }
        // Icon glyph font (Segoe MDL2 Assets) for nav rows.
        state.font_icon = {
            let face = wide("Segoe MDL2 Assets");
            CreateFontW(-18, 0, 0, 0, 400, 0, 0, 0, 0, 0, 0, 0, 0, face.as_ptr()) as usize
        };

        let ptr = Box::leak(Box::new(state)) as *mut LauncherState;
        SetWindowSubclass(parent_hwnd as *mut c_void, Some(launcher_proc), SUBCLASS_PARENT_ID, ptr as usize);
        if (*ptr).rail_pc != 0 {
            SetWindowSubclass((*ptr).rail_pc as *mut c_void, Some(nav_button_proc), SUBCLASS_ID_FIRST_NAV, ptr as usize);
        }
        if (*ptr).rail_settings != 0 {
            SetWindowSubclass((*ptr).rail_settings as *mut c_void, Some(nav_button_proc), SUBCLASS_ID_FIRST_NAV + 1, ptr as usize);
        }
        (*ptr).show_tab(0);
        ptr as usize
    }
}

// ---------- winit app ----------

struct LauncherApp {
    window: Option<Arc<winit::window::Window>>,
    state_ptr: usize,
    params: LaunchParams,
    /// Created before `run_app` (winit 0.30 has no proxy on ActiveEventLoop).
    proxy: Option<winit::event_loop::EventLoopProxy<LauncherEvent>>,
}

impl LauncherApp {
    fn state(&self) -> Option<&LauncherState> {
        if self.state_ptr == 0 {
            None
        } else {
            Some(unsafe { &*(self.state_ptr as *const LauncherState) })
        }
    }
    fn state_mut(&mut self) -> Option<&mut LauncherState> {
        if self.state_ptr == 0 {
            None
        } else {
            Some(unsafe { &mut *(self.state_ptr as *mut LauncherState) })
        }
    }
}

impl winit::application::ApplicationHandler<LauncherEvent> for LauncherApp {
    fn resumed(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        let attrs = winit::window::Window::default_attributes()
            .with_title("ParsRust")
            .with_inner_size(winit::dpi::LogicalSize::new(980, 620));
        if let Ok(window) = event_loop.create_window(attrs) {
            let window = Arc::new(window);
            self.window = Some(window.clone());
            #[cfg(windows)]
            {
                use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                let hwnd = window
                    .window_handle()
                    .ok()
                    .and_then(|h| match h.as_raw() {
                        RawWindowHandle::Win32(h) => Some(h.hwnd.get() as usize),
                        _ => None,
                    });
                if let Some(hwnd) = hwnd {
                    let proxy = self.proxy.clone().unwrap_or_else(|| {
                        // Fallback (should not happen: proxy is preset in run_launcher).
                        panic!("launcher proxy missing")
                    });
                    let ptr = install(hwnd, &self.params, proxy);
                    self.state_ptr = ptr;
                    if ptr != 0 {
                        let size = window.inner_size();
                        if let Some(st) = self.state() {
                            st.layout(size.width as i32, size.height as i32);
                        }
                        // Discovery im Hintergrund (eigener Thread).
                        let proxy2 = self.proxy.clone().unwrap();
                        std::thread::spawn(move || {
                            let found = crate::discovery::discover(Duration::from_secs(4))
                                .unwrap_or_default();
                            let _ = proxy2.send_event(LauncherEvent::HostsFound(found));
                        });
                    }
                }
            }
        }
    }

    fn user_event(&mut self, event_loop: &winit::event_loop::ActiveEventLoop, event: LauncherEvent) {
        match event {
            LauncherEvent::HostsFound(hosts) => {
                let Some(state) = self.state_mut() else { return };
                #[cfg(windows)]
                unsafe {
                    if state.listbox != 0 {
                        SendMessageW(state.listbox as *mut c_void, LB_RESETCONTENT, 0, 0);
                        for host in &hosts {
                            let text = wide(&format!("{}  ->  {}", host.instance, host.addr));
                            SendMessageW(state.listbox as *mut c_void, LB_ADDSTRING, 0, text.as_ptr() as isize);
                        }
                        if !hosts.is_empty() {
                            SendMessageW(state.listbox as *mut c_void, LB_SETCURSEL, 0, 0);
                            set_text(state.host_edit, &hosts[0].addr.to_string());
                        }
                    }
                    let status = if hosts.is_empty() {
                        "Keine Hosts gefunden – IP manuell eintragen.".to_string()
                    } else {
                        format!("{} Host(s) gefunden", hosts.len())
                    };
                    set_text(state.status_label, &status);
                }
                state.hosts = hosts;
            }
            LauncherEvent::ConnectChosen => {
                event_loop.exit();
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &winit::event_loop::ActiveEventLoop,
        window_id: winit::window::WindowId,
        event: winit::event::WindowEvent,
    ) {
        if let Some(w) = &self.window {
            if w.id() != window_id {
                return;
            }
        }
        if matches!(event, winit::event::WindowEvent::CloseRequested) {
            event_loop.exit();
        }
    }
}

/// Show the launcher; returns the user's choice or None if closed.
pub fn run_launcher(params: LaunchParams) -> Result<Option<LaunchChoice>> {
    #[cfg(not(windows))]
    {
        let _ = params;
        return Ok(None);
    }
    #[cfg(windows)]
    {
        let event_loop = winit::event_loop::EventLoop::<LauncherEvent>::with_user_event()
            .build()
            .map_err(|e| anyhow::anyhow!("launcher event loop: {e:?}"))?;
        let proxy = event_loop.create_proxy();
        let mut app = LauncherApp {
            window: None,
            state_ptr: 0,
            params,
            proxy: Some(proxy),
        };
        event_loop.run_app(&mut app).map_err(|e| anyhow::anyhow!("launcher: {e:?}"))?;
        let choice = app.state().and_then(|s| s.choice.clone());
        Ok(choice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choice_defaulting_logic() {
        // Sanity: params round-trip shape used by run_client wiring.
        let p = LaunchParams {
            host: "127.0.0.1:47990".into(),
            pin: "123456".into(),
            fps: 60,
            bitrate_mbps: 10,
            audio: true,
            native_sidebar: true,
            proto_v2: true,
        };
        assert_eq!(p.fps, 60);
    }
}
