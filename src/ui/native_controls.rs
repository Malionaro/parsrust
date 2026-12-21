//! Native Win32 sidebar controls (Stufe 1, hinter `--native-sidebar`).
//!
//! Real child windows (BUTTON checkboxes + STATIC labels) inside the winit
//! window's client area, created via direct user32/comctl32 FFI (pattern
//! proven in `src/bin/native_ui_spike.rs`). The parent window and every
//! checkbox are subclassed (`SetWindowSubclass`) so clicks, mouse tracking
//! and ScrollLock/Esc handling work even over child controls, where winit
//! may not deliver `CursorMoved`/`KeyboardInput`.
//!
//! The leaked `NativeSidebar` lives for the window's lifetime (like the
//! spike); only the UI thread touches it. On non-Windows platforms every
//! entry point is a stub (`install` returns 0) so callers stay portable.

use crate::display::UserEvent;
#[cfg(windows)]
use crate::net::protocol::{write_msg, ControlMsg};
use crate::todo::TodoList;
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use winit::event_loop::EventLoopProxy;

#[cfg(windows)]
use std::ffi::c_void;
#[cfg(windows)]
use std::sync::atomic::Ordering;

/// Is client-area x inside the sidebar (right `sidebar_w` pixels)?
pub fn point_in_sidebar(client_w: i32, sidebar_w: i32, x: i32) -> bool {
    x >= client_w - sidebar_w
}

#[allow(dead_code)]
pub struct NativeSidebar {
    parent_hwnd: usize,
    checkboxes: Vec<usize>,
    labels: Vec<String>,
    title_label: usize,
    stats_label: usize,
    mode_label: usize,
    host_edit: usize,
    pin_edit: usize,
    host_label: usize,
    pin_label: usize,
    connect_button: usize,
    fps_track: usize,
    fps_label: usize,
    br_track: usize,
    br_label: usize,
    cur_fps: u32,
    cur_bitrate: u32,
    sidebar_w: usize,
    todo: Arc<Mutex<TodoList>>,
    todo_path: PathBuf,
    in_sidebar: Arc<AtomicBool>,
    relative: Arc<AtomicBool>,
    writer: Arc<Mutex<TcpStream>>,
    proxy: Option<EventLoopProxy<UserEvent>>,
    mouse_tracked: bool,
}

// ---------- Win32 FFI (user32 / comctl32) ----------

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
    fn DestroyWindow(hwnd: *mut c_void) -> i32;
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
    fn GetCursorPos(point: *mut Point) -> i32;
    fn ScreenToClient(hwnd: *mut c_void, point: *mut Point) -> i32;
    fn SetFocus(hwnd: *mut c_void) -> *mut c_void;
    fn TrackMouseEvent(track: *const TrackMouseEvent) -> i32;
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
struct Point {
    x: i32,
    y: i32,
}

#[cfg(windows)]
#[repr(C)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[cfg(windows)]
#[repr(C)]
struct TrackMouseEvent {
    cb_size: u32,
    dw_flags: u32,
    hwnd_track: *mut c_void,
    dw_hover_time: u32,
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
const BS_AUTOCHECKBOX: u32 = 0x0000_0003;
#[cfg(windows)]
const BS_PUSHBUTTON: u32 = 0x0000_0000;
#[cfg(windows)]
const ES_AUTOHSCROLL: u32 = 0x0080;
#[cfg(windows)]
const ES_PASSWORD: u32 = 0x0020;
#[cfg(windows)]
const SWP_NOZORDER: u32 = 0x0004;

#[cfg(windows)]
const WM_COMMAND: u32 = 0x0111;
#[cfg(windows)]
const WM_SIZE: u32 = 0x0005;
#[cfg(windows)]
const WM_SETFOCUS: u32 = 0x0007;
#[cfg(windows)]
const WM_KEYDOWN: u32 = 0x0100;
#[cfg(windows)]
const WM_SYSKEYDOWN: u32 = 0x0104;
#[cfg(windows)]
const WM_MOUSEMOVE: u32 = 0x0200;
#[cfg(windows)]
const WM_MOUSELEAVE: u32 = 0x02A3;
#[cfg(windows)]
const WM_HSCROLL: u32 = 0x0114;
#[cfg(windows)]
const TB_THUMBTRACK: u32 = 5;
#[cfg(windows)]
const TB_ENDSCROLL: u32 = 8;
#[cfg(windows)]
const TBM_GETPOS: u32 = 0x0400;
#[cfg(windows)]
const TBM_SETRANGE: u32 = 0x0401;
#[cfg(windows)]
const TBM_SETPOS: u32 = 0x0405;

#[cfg(windows)]
const BN_CLICKED: u32 = 0;
#[cfg(windows)]
const BM_GETCHECK: u32 = 0x00F0;
#[cfg(windows)]
const BM_SETCHECK: u32 = 0x00F1;
#[cfg(windows)]
const VK_ESCAPE: u32 = 0x1B;
#[cfg(windows)]
const VK_SCROLL: u32 = 0x91;
#[cfg(windows)]
const TME_LEAVE: u32 = 0x0000_0002;

#[cfg(windows)]
const ID_CHECK_FIRST: u32 = 100;
#[cfg(windows)]
const ID_TITLE: u32 = 400;
#[cfg(windows)]
const ID_STATS: u32 = 401;
#[cfg(windows)]
const ID_MODE: u32 = 402;
#[cfg(windows)]
const ID_HOST_EDIT: u32 = 500;
#[cfg(windows)]
const ID_PIN_EDIT: u32 = 501;
#[cfg(windows)]
const ID_CONNECT: u32 = 502;
#[cfg(windows)]
const ID_FPS_TRACK: u32 = 503;
#[cfg(windows)]
const ID_FPS_LABEL: u32 = 504;
#[cfg(windows)]
const ID_BR_TRACK: u32 = 505;
#[cfg(windows)]
const ID_BR_LABEL: u32 = 506;
#[cfg(windows)]
const ID_HOST_LABEL: u32 = 507;
#[cfg(windows)]
const ID_PIN_LABEL: u32 = 508;
#[cfg(windows)]
const SUBCLASS_PARENT_ID: usize = 1;
#[cfg(windows)]
const SUBCLASS_CHECK_FIRST: usize = 1000;

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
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
    unsafe {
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
    }
}

#[cfg(windows)]
fn client_size(hwnd: usize) -> (i32, i32) {
    if hwnd == 0 {
        return (0, 0);
    }
    let mut rect = Rect { left: 0, top: 0, right: 0, bottom: 0 };
    unsafe {
        if GetClientRect(hwnd as *mut c_void, &mut rect) != 0 {
            (rect.right - rect.left, rect.bottom - rect.top)
        } else {
            (0, 0)
        }
    }
}

/// Raw pointer to the leaked sidebar for field writes from `&self` methods
/// and the subclass proc. The sidebar is only ever touched on the UI thread
/// (subclass proc + winit callbacks), so no concurrent access can race;
/// writes go through the raw pointer place expression (`(*ptr).field = ..`)
/// without materialising an `&mut` (which `invalid_reference_casting`
/// rightly denies).
#[cfg(windows)]
fn state_ptr(state: &NativeSidebar) -> *mut NativeSidebar {
    state as *const NativeSidebar as *mut NativeSidebar
}

#[cfg(windows)]
fn snapshot_todo(todo: &Arc<Mutex<TodoList>>) -> Vec<(String, bool)> {
    let list = match todo.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    list.items.iter().map(|it| (it.title.clone(), it.done)).collect()
}

/// Subclass procedure installed on the parent window and every checkbox.
/// `ref_data` is the leaked `NativeSidebar` pointer.
#[cfg(windows)]
unsafe extern "system" fn subclass_proc(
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
    let state = &*(ref_data as *const NativeSidebar);
    match msg {
        WM_COMMAND => {
            let id = (wparam & 0xffff) as u32;
            let code = ((wparam >> 16) & 0xffff) as u32;
            if id == ID_CONNECT && code == BN_CLICKED {
                let host = read_edit(state.host_edit);
                let pin = read_edit(state.pin_edit);
                let fps = if state.fps_track != 0 {
                    SendMessageW(state.fps_track as *mut c_void, TBM_GETPOS, 0, 0) as u32
                } else {
                    state.cur_fps
                };
                let br = if state.br_track != 0 {
                    SendMessageW(state.br_track as *mut c_void, TBM_GETPOS, 0, 0) as u32
                } else {
                    state.cur_bitrate
                };
                if let Some(proxy) = &state.proxy {
                    let _ = proxy.send_event(UserEvent::ReconnectRequested {
                        host,
                        pin,
                        fps,
                        bitrate_mbps: br,
                    });
                }
                return 0;
            }
            if code == BN_CLICKED && id >= ID_CHECK_FIRST {
                let idx = (id - ID_CHECK_FIRST) as usize;
                if idx < state.checkboxes.len() {
                    // lparam = clicked child HWND; fall back to our table.
                    let child = if lparam != 0 {
                        lparam as usize as *mut c_void
                    } else {
                        state.checkboxes[idx] as *mut c_void
                    };
                    let done = SendMessageW(child, BM_GETCHECK, 0, 0) != 0;
                    let mut list = match state.todo.lock() {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                    if let Some(item) = list.items.get_mut(idx) {
                        item.done = done;
                        if let Err(e) = list.save(&state.todo_path) {
                            eprintln!("native sidebar: todo save: {e}");
                        }
                    }
                    return 0; // consumed: do not chain to DefSubclassProc
                }
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            let parent = state.parent_hwnd as *mut c_void;
            let (client_w, _) = client_size(state.parent_hwnd);
            let mut pt = Point { x: 0, y: 0 };
            GetCursorPos(&mut pt);
            ScreenToClient(parent, &mut pt);
            let sw = state.sidebar_w.min(i32::MAX as usize) as i32;
            state
                .in_sidebar
                .store(point_in_sidebar(client_w, sw, pt.x), Ordering::SeqCst);
            if !state.mouse_tracked {
                let tme = TrackMouseEvent {
                    cb_size: std::mem::size_of::<TrackMouseEvent>() as u32,
                    dw_flags: TME_LEAVE,
                    hwnd_track: parent,
                    dw_hover_time: 0,
                };
                if TrackMouseEvent(&tme) != 0 {
                    (*state_ptr(state)).mouse_tracked = true;
                }
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
        WM_MOUSELEAVE => {
            if hwnd as usize == state.parent_hwnd {
                state.in_sidebar.store(false, Ordering::SeqCst);
                (*state_ptr(state)).mouse_tracked = false;
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wparam as u32;
            if vk == VK_SCROLL {
                if let Some(proxy) = &state.proxy {
                    let _ = proxy.send_event(UserEvent::RelativeChanged(
                        !state.relative.load(Ordering::SeqCst),
                    ));
                }
                return 0;
            }
            if vk == VK_ESCAPE && state.relative.load(Ordering::SeqCst) {
                if let Some(proxy) = &state.proxy {
                    let _ = proxy.send_event(UserEvent::RelativeChanged(false));
                }
                return 0;
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
        WM_SETFOCUS => {
            if state.relative.load(Ordering::SeqCst) {
                SetFocus(state.parent_hwnd as *mut c_void);
                return 0;
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
        WM_HSCROLL => {
            let code = (wparam & 0xffff) as u32;
            if code == TB_THUMBTRACK || code == TB_ENDSCROLL {
                let track_hwnd = lparam as usize;
                if track_hwnd != 0 && track_hwnd == state.fps_track {
                    let pos = SendMessageW(
                        state.fps_track as *mut c_void,
                        TBM_GETPOS,
                        0,
                        0,
                    ) as u32;
                    (*state_ptr(state)).cur_fps = pos;
                    if state.fps_label != 0 {
                        let t = wide(&format!("FPS: {pos}"));
                        SetWindowTextW(state.fps_label as *mut c_void, t.as_ptr());
                    }
                    match state.writer.lock() {
                        Ok(mut lock) => {
                            let _ = write_msg(&mut lock, &ControlMsg::SetFps { fps: pos });
                        }
                        Err(p) => {
                            let _ = write_msg(
                                &mut p.into_inner(),
                                &ControlMsg::SetFps { fps: pos },
                            );
                        }
                    }
                } else if track_hwnd != 0 && track_hwnd == state.br_track {
                    let pos = SendMessageW(
                        state.br_track as *mut c_void,
                        TBM_GETPOS,
                        0,
                        0,
                    ) as u32;
                    (*state_ptr(state)).cur_bitrate = pos;
                    if state.br_label != 0 {
                        let t = wide(&format!("Bitrate: {pos} Mbit/s"));
                        SetWindowTextW(state.br_label as *mut c_void, t.as_ptr());
                    }
                    match state.writer.lock() {
                        Ok(mut lock) => {
                            let _ = write_msg(
                                &mut lock,
                                &ControlMsg::SetBitrate { bitrate_mbps: pos },
                            );
                        }
                        Err(p) => {
                            let _ = write_msg(
                                &mut p.into_inner(),
                                &ControlMsg::SetBitrate { bitrate_mbps: pos },
                            );
                        }
                    }
                }
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
        WM_SIZE => {
            let result = DefSubclassProc(hwnd, msg, wparam, lparam);
            // Only the parent's WM_SIZE describes the client area (a
            // checkbox subclass would report its own size instead).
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

impl NativeSidebar {
    /// Create the native controls inside `parent_hwnd` and subclass the
    /// parent + every checkbox. Returns the leaked sidebar as `usize`
    /// (0 on failure / non-Windows).
    #[cfg(windows)]
    pub fn install(
        parent_hwnd: usize,
        sidebar_w: usize,
        todo: Arc<Mutex<TodoList>>,
        todo_path: PathBuf,
        in_sidebar: Arc<AtomicBool>,
        relative: Arc<AtomicBool>,
        writer: Arc<Mutex<TcpStream>>,
        proxy: EventLoopProxy<UserEvent>,
        initial_host: &str,
        initial_pin: &str,
        initial_fps: u32,
        initial_bitrate: u32,
    ) -> usize {
        if parent_hwnd == 0 {
            return 0;
        }
        let snapshot = snapshot_todo(&todo);
        let labels: Vec<String> = snapshot.iter().map(|(t, _)| t.clone()).collect();

        let mut state = NativeSidebar {
            parent_hwnd,
            checkboxes: Vec::new(),
            labels,
            title_label: 0,
            stats_label: 0,
            mode_label: 0,
            host_edit: 0,
            pin_edit: 0,
            host_label: 0,
            pin_label: 0,
            connect_button: 0,
            fps_track: 0,
            fps_label: 0,
            br_track: 0,
            br_label: 0,
            cur_fps: initial_fps.clamp(15, 120),
            cur_bitrate: initial_bitrate.clamp(1, 20),
            sidebar_w,
            todo,
            todo_path,
            in_sidebar,
            relative,
            writer,
            proxy: Some(proxy),
            mouse_tracked: false,
        };

        unsafe {
            let icce = InitCommonControlsExStruct {
                dw_size: std::mem::size_of::<InitCommonControlsExStruct>() as u32,
                dw_icc: ICC_STANDARD_CLASSES | ICC_BAR_CLASSES,
            };
            InitCommonControlsEx(&icce);

            let (client_w, client_h) = client_size(parent_hwnd);
            let sw = sidebar_w.min(i32::MAX as usize) as i32;
            let x = (client_w - sw).max(0);
            let w = (sw - 24).max(0);

            let title = create_control(
                "STATIC",
                "ParsRust Todo (nativ)",
                0,
                x + 12,
                4,
                w,
                20,
                parent_hwnd,
                ID_TITLE,
            );
            state.title_label = title as usize;

            for (i, (text, done)) in snapshot.iter().enumerate() {
                let check = create_control(
                    "BUTTON",
                    text,
                    BS_AUTOCHECKBOX,
                    x + 12,
                    24 + i as i32 * 28,
                    w,
                    24,
                    parent_hwnd,
                    ID_CHECK_FIRST + i as u32,
                );
                if check.is_null() {
                    eprintln!("native sidebar: Checkbox '{text}' konnte nicht erstellt werden");
                } else {
                    if *done {
                        SendMessageW(check, BM_SETCHECK, 1, 0);
                    }
                    state.checkboxes.push(check as usize);
                }
            }

            let stats_y = 24 + snapshot.len() as i32 * 28 + 16;
            let stats = create_control(
                "STATIC",
                "",
                0,
                x + 12,
                stats_y,
                w,
                22,
                parent_hwnd,
                ID_STATS,
            );
            state.stats_label = stats as usize;
            let mode = create_control(
                "STATIC",
                "",
                0,
                x + 12,
                stats_y + 24,
                w,
                22,
                parent_hwnd,
                ID_MODE,
            );
            state.mode_label = mode as usize;

            // Connection panel (below stats/mode).
            let conn_y = stats_y + 24 + 28;
            let fps = initial_fps.clamp(15, 120);
            let br = initial_bitrate.clamp(1, 20);
            state.cur_fps = fps;
            state.cur_bitrate = br;

            let host_label = create_control(
                "STATIC",
                "Host / IP:",
                0,
                x + 12,
                conn_y,
                w,
                18,
                parent_hwnd,
                ID_HOST_LABEL,
            );
            state.host_label = host_label as usize;

            let host_edit = create_control(
                "EDIT",
                initial_host,
                WS_BORDER | ES_AUTOHSCROLL,
                x + 12,
                conn_y + 20,
                w,
                24,
                parent_hwnd,
                ID_HOST_EDIT,
            );
            state.host_edit = host_edit as usize;

            let pin_label = create_control(
                "STATIC",
                "PIN:",
                0,
                x + 12,
                conn_y + 50,
                w,
                18,
                parent_hwnd,
                ID_PIN_LABEL,
            );
            state.pin_label = pin_label as usize;

            let pin_edit = create_control(
                "EDIT",
                initial_pin,
                WS_BORDER | ES_AUTOHSCROLL | ES_PASSWORD,
                x + 12,
                conn_y + 70,
                w,
                24,
                parent_hwnd,
                ID_PIN_EDIT,
            );
            state.pin_edit = pin_edit as usize;

            let connect = create_control(
                "BUTTON",
                "Verbinden",
                BS_PUSHBUTTON,
                x + 12,
                conn_y + 102,
                160,
                30,
                parent_hwnd,
                ID_CONNECT,
            );
            state.connect_button = connect as usize;

            let fps_label = create_control(
                "STATIC",
                &format!("FPS: {fps}"),
                0,
                x + 12,
                conn_y + 142,
                w,
                20,
                parent_hwnd,
                ID_FPS_LABEL,
            );
            state.fps_label = fps_label as usize;

            let fps_track = create_control(
                "msctls_trackbar32",
                "",
                0,
                x + 12,
                conn_y + 164,
                w,
                28,
                parent_hwnd,
                ID_FPS_TRACK,
            );
            state.fps_track = fps_track as usize;
            if !fps_track.is_null() {
                let range = (15 | (120 << 16)) as isize;
                SendMessageW(fps_track, TBM_SETRANGE, 1, range);
                SendMessageW(fps_track, TBM_SETPOS, 1, fps as isize);
            }

            let br_label = create_control(
                "STATIC",
                &format!("Bitrate: {br} Mbit/s"),
                0,
                x + 12,
                conn_y + 200,
                w,
                20,
                parent_hwnd,
                ID_BR_LABEL,
            );
            state.br_label = br_label as usize;

            let br_track = create_control(
                "msctls_trackbar32",
                "",
                0,
                x + 12,
                conn_y + 222,
                w,
                28,
                parent_hwnd,
                ID_BR_TRACK,
            );
            state.br_track = br_track as usize;
            if !br_track.is_null() {
                let range = (1 | (20 << 16)) as isize;
                SendMessageW(br_track, TBM_SETRANGE, 1, range);
                SendMessageW(br_track, TBM_SETPOS, 1, br as isize);
            }

            // Leak: the subclass proc reads this via ref-data for the
            // window's lifetime (process exit reclaims everything).
            let ptr = Box::leak(Box::new(state)) as *mut NativeSidebar;
            let checkbox_hwnds = (*ptr).checkboxes.clone();

            let ok = SetWindowSubclass(
                parent_hwnd as *mut c_void,
                Some(subclass_proc),
                SUBCLASS_PARENT_ID,
                ptr as usize,
            );
            if ok == 0 {
                eprintln!("native sidebar: SetWindowSubclass (parent) fehlgeschlagen");
            }
            for (i, cb) in checkbox_hwnds.iter().enumerate() {
                SetWindowSubclass(
                    *cb as *mut c_void,
                    Some(subclass_proc),
                    SUBCLASS_CHECK_FIRST + i,
                    ptr as usize,
                );
            }

            if client_w > 0 && client_h > 0 {
                (*ptr).layout(client_w, client_h);
            }
            ptr as usize
        }
    }

    #[cfg(not(windows))]
    pub fn install(
        _parent_hwnd: usize,
        _sidebar_w: usize,
        _todo: Arc<Mutex<TodoList>>,
        _todo_path: PathBuf,
        _in_sidebar: Arc<AtomicBool>,
        _relative: Arc<AtomicBool>,
        _writer: Arc<Mutex<TcpStream>>,
        _proxy: EventLoopProxy<UserEvent>,
        _initial_host: &str,
        _initial_pin: &str,
        _initial_fps: u32,
        _initial_bitrate: u32,
    ) -> usize {
        0
    }

    pub fn set_sidebar_width(&mut self, w: usize) {
        self.sidebar_w = w;
    }

    #[cfg(windows)]
    pub fn layout(&self, client_w: i32, _client_h: i32) {
        if self.parent_hwnd == 0 {
            return;
        }
        let sw = self.sidebar_w.min(i32::MAX as usize) as i32;
        let x = (client_w - sw).max(0);
        let w = (sw - 24).max(0);
        unsafe {
            if self.title_label != 0 {
                SetWindowPos(
                    self.title_label as *mut c_void,
                    std::ptr::null_mut(),
                    x + 12,
                    4,
                    w,
                    20,
                    SWP_NOZORDER,
                );
            }
            for (i, cb) in self.checkboxes.iter().enumerate() {
                if *cb != 0 {
                    SetWindowPos(
                        *cb as *mut c_void,
                        std::ptr::null_mut(),
                        x + 12,
                        24 + i as i32 * 28,
                        w,
                        24,
                        SWP_NOZORDER,
                    );
                }
            }
            let stats_y = 24 + self.checkboxes.len() as i32 * 28 + 16;
            if self.stats_label != 0 {
                SetWindowPos(
                    self.stats_label as *mut c_void,
                    std::ptr::null_mut(),
                    x + 12,
                    stats_y,
                    w,
                    22,
                    SWP_NOZORDER,
                );
            }
            if self.mode_label != 0 {
                SetWindowPos(
                    self.mode_label as *mut c_void,
                    std::ptr::null_mut(),
                    x + 12,
                    stats_y + 24,
                    w,
                    22,
                    SWP_NOZORDER,
                );
            }
            let conn_y = stats_y + 24 + 28;
            if self.host_label != 0 {
                SetWindowPos(
                    self.host_label as *mut c_void,
                    std::ptr::null_mut(),
                    x + 12,
                    conn_y,
                    w,
                    18,
                    SWP_NOZORDER,
                );
            }
            if self.host_edit != 0 {
                SetWindowPos(
                    self.host_edit as *mut c_void,
                    std::ptr::null_mut(),
                    x + 12,
                    conn_y + 20,
                    w,
                    24,
                    SWP_NOZORDER,
                );
            }
            if self.pin_label != 0 {
                SetWindowPos(
                    self.pin_label as *mut c_void,
                    std::ptr::null_mut(),
                    x + 12,
                    conn_y + 50,
                    w,
                    18,
                    SWP_NOZORDER,
                );
            }
            if self.pin_edit != 0 {
                SetWindowPos(
                    self.pin_edit as *mut c_void,
                    std::ptr::null_mut(),
                    x + 12,
                    conn_y + 70,
                    w,
                    24,
                    SWP_NOZORDER,
                );
            }
            if self.connect_button != 0 {
                SetWindowPos(
                    self.connect_button as *mut c_void,
                    std::ptr::null_mut(),
                    x + 12,
                    conn_y + 102,
                    160,
                    30,
                    SWP_NOZORDER,
                );
            }
            if self.fps_label != 0 {
                SetWindowPos(
                    self.fps_label as *mut c_void,
                    std::ptr::null_mut(),
                    x + 12,
                    conn_y + 142,
                    w,
                    20,
                    SWP_NOZORDER,
                );
            }
            if self.fps_track != 0 {
                SetWindowPos(
                    self.fps_track as *mut c_void,
                    std::ptr::null_mut(),
                    x + 12,
                    conn_y + 164,
                    w,
                    28,
                    SWP_NOZORDER,
                );
            }
            if self.br_label != 0 {
                SetWindowPos(
                    self.br_label as *mut c_void,
                    std::ptr::null_mut(),
                    x + 12,
                    conn_y + 200,
                    w,
                    20,
                    SWP_NOZORDER,
                );
            }
            if self.br_track != 0 {
                SetWindowPos(
                    self.br_track as *mut c_void,
                    std::ptr::null_mut(),
                    x + 12,
                    conn_y + 222,
                    w,
                    28,
                    SWP_NOZORDER,
                );
            }
        }
    }

    #[cfg(not(windows))]
    pub fn layout(&self, _client_w: i32, _client_h: i32) {}

    #[cfg(windows)]
    pub fn sync_from_todo(&self) {
        if self.parent_hwnd == 0 {
            return;
        }
        let snapshot = snapshot_todo(&self.todo);
        unsafe {
            if snapshot.len() != self.checkboxes.len() {
                // Mutate fields via raw pointer: UI-thread only (see state_ptr).
                let this_ptr = state_ptr(self);
                // Take the old HWNDs out first so no borrow is held across
                // DestroyWindow (which re-enters the subclass proc).
                let old: Vec<usize> = std::mem::take(&mut (*this_ptr).checkboxes);
                for cb in old {
                    if cb != 0 {
                        DestroyWindow(cb as *mut c_void);
                    }
                }
                (*this_ptr).labels = snapshot.iter().map(|(t, _)| t.clone()).collect();
                let (client_w, client_h) = client_size(self.parent_hwnd);
                let sw = self.sidebar_w.min(i32::MAX as usize) as i32;
                let x = (client_w - sw).max(0);
                let w = (sw - 24).max(0);
                let self_ptr = self as *const NativeSidebar as usize;
                for (i, (text, done)) in snapshot.iter().enumerate() {
                    let check = create_control(
                        "BUTTON",
                        text,
                        BS_AUTOCHECKBOX,
                        x + 12,
                        24 + i as i32 * 28,
                        w,
                        24,
                        self.parent_hwnd,
                        ID_CHECK_FIRST + i as u32,
                    );
                    if check.is_null() {
                        eprintln!("native sidebar: Checkbox '{text}' konnte nicht erstellt werden");
                    } else {
                        if *done {
                            SendMessageW(check, BM_SETCHECK, 1, 0);
                        }
                        (&mut (*this_ptr).checkboxes).push(check as usize);
                        SetWindowSubclass(
                            check,
                            Some(subclass_proc),
                            SUBCLASS_CHECK_FIRST + i,
                            self_ptr,
                        );
                    }
                }
                if client_w > 0 && client_h > 0 {
                    self.layout(client_w, client_h);
                }
                return;
            }
            // Same count: reconcile check states (BM_SETCHECK sends no
            // WM_COMMAND, so there is no recursion into the subclass proc).
            let this_ptr = state_ptr(self);
            for i in 0..self.checkboxes.len() {
                let cb = self.checkboxes[i];
                if cb == 0 {
                    continue;
                }
                let child = cb as *mut c_void;
                let (title, done) = &snapshot[i];
                if self.labels.get(i) != Some(title) {
                    let t = wide(title);
                    SetWindowTextW(child, t.as_ptr());
                    (&mut (*this_ptr).labels)[i] = title.clone();
                }
                let checked = SendMessageW(child, BM_GETCHECK, 0, 0) != 0;
                if checked != *done {
                    SendMessageW(child, BM_SETCHECK, *done as usize, 0);
                }
            }
        }
    }

    #[cfg(not(windows))]
    pub fn sync_from_todo(&self) {}

    #[cfg(windows)]
    pub fn set_stats(&self, text: &str) {
        if self.stats_label != 0 {
            let t = wide(text);
            unsafe {
                SetWindowTextW(self.stats_label as *mut c_void, t.as_ptr());
            }
        }
    }

    #[cfg(not(windows))]
    pub fn set_stats(&self, _text: &str) {}

    #[cfg(windows)]
    pub fn set_mode(&self, text: &str) {
        if self.mode_label != 0 {
            let t = wide(text);
            unsafe {
                SetWindowTextW(self.mode_label as *mut c_void, t.as_ptr());
            }
        }
    }

    #[cfg(not(windows))]
    pub fn set_mode(&self, _text: &str) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn point_in_sidebar_edges() {
        // Inside the right 300px of a 1000px window.
        assert!(point_in_sidebar(1000, 300, 700));
        assert!(point_in_sidebar(1000, 300, 999));
        assert!(point_in_sidebar(1000, 300, 1000));
        // Just left of the sidebar is still video area.
        assert!(!point_in_sidebar(1000, 300, 699));
        assert!(!point_in_sidebar(1000, 300, 0));
        // No sidebar width: nothing left of the right edge counts.
        assert!(!point_in_sidebar(1000, 0, 999));
    }
}
