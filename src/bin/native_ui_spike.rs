//! Native Windows UI spike (Issue: native Win32 controls from pure Rust).
//!
//! Separate binary, does not touch the production client UI. Proves the
//! hybrid architecture the advisor recommended: a winit window whose HWND
//! is subclassed (SetWindowSubclass) to additionally host real native
//! child controls (checkboxes + trackbar) in a right-hand sidebar area,
//! while WM_COMMAND/WM_HSCROLL notifications are observed by our code and
//! all other messages chain to winit's original procedure.
//!
//! Run: cargo run --bin native_ui_spike

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Arc;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::window::{Window, WindowId};

// ---------- Win32 FFI (user32 / comctl32, declared directly) ----------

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
    fn SendMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
}

#[link(name = "comctl32")]
extern "system" {
    fn InitCommonControlsEx(icce: *const InitCommonControlsExStruct) -> i32;
    fn SetWindowSubclass(
        hwnd: *mut c_void,
        proc_: Option<SubclassProc>,
        id: usize,
        ref_data: usize,
    ) -> i32;
    fn DefSubclassProc(
        hwnd: *mut c_void,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize;
}

type SubclassProc = unsafe extern "system" fn(
    hwnd: *mut c_void,
    msg: u32,
    wparam: usize,
    lparam: isize,
    id: usize,
    ref_data: usize,
) -> isize;

#[repr(C)]
struct InitCommonControlsExStruct {
    dw_size: u32,
    dw_icc: u32,
}

const ICC_STANDARD_CLASSES: u32 = 0x0000_0040;
const ICC_BAR_CLASSES: u32 = 0x0000_0008;

const WS_CHILD: u32 = 0x4000_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const BS_PUSHBUTTON: u32 = 0x0000_0000;
const BS_AUTOCHECKBOX: u32 = 0x0000_0003;
const SWP_NOZORDER: u32 = 0x0004;

const WM_COMMAND: u32 = 0x0111;
const WM_HSCROLL: u32 = 0x0114;
const WM_SIZE: u32 = 0x0005;

const BN_CLICKED: u32 = 0;
const TB_THUMBTRACK: u32 = 5;
const TB_ENDSCROLL: u32 = 8;
const TBM_GETPOS: u32 = 0x0400;
const TBM_SETRANGE: u32 = 0x0401;
const TBM_SETPOS: u32 = 0x0405;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn create_control(
    class: &str,
    text: &str,
    style: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    parent: *mut c_void,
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
            parent,
            id as *mut c_void,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    }
}

// ---------- Spike state (owned by the subclass ref-data pointer) ----------

struct SpikeState {
    labels: HashMap<u32, String>,
    checkboxes: Vec<*mut c_void>,
    trackbar: *mut c_void,
    value_label: *mut c_void,
    exit_button: *mut c_void,
    /// # Safety: only touched on the UI thread (window proc + winit callbacks run there).
    _not_send: std::marker::PhantomData<*mut c_void>,
}

const ID_CHECK_FIRST: u32 = 100;
const ID_TRACKBAR: u32 = 200;
const ID_EXIT: u32 = 300;

const CHECKBOX_TEXTS: [&str; 4] = [
    "Host-Client Verbindung testen",
    "Interaktive Todo-Sidebar rechts",
    "Audio-Streaming (Opus)",
    "Hardware-Encoding NVENC",
];

unsafe fn layout_controls(state: &SpikeState, client_w: i32, client_h: i32) {
    let sidebar_w = 280i32;
    let x = (client_w - sidebar_w).max(0);
    for (i, hwnd) in state.checkboxes.iter().enumerate() {
        SetWindowPos(*hwnd, std::ptr::null_mut(), x + 12, 24 + i as i32 * 28, sidebar_w - 24, 24, SWP_NOZORDER);
    }
    let track_y = 24 + (state.checkboxes.len() as i32) * 28 + 16;
    SetWindowPos(state.trackbar, std::ptr::null_mut(), x + 12, track_y, sidebar_w - 24, 28, SWP_NOZORDER);
    SetWindowPos(state.value_label, std::ptr::null_mut(), x + 12, track_y + 30, sidebar_w - 24, 22, SWP_NOZORDER);
    SetWindowPos(
        state.exit_button,
        std::ptr::null_mut(),
        x + 12,
        client_h - 52,
        160,
        36,
        SWP_NOZORDER,
    );
}

unsafe extern "system" fn subclass_proc(
    hwnd: *mut c_void,
    msg: u32,
    wparam: usize,
    lparam: isize,
    _id: usize,
    ref_data: usize,
) -> isize {
    let state = &*(ref_data as *const SpikeState);
    match msg {
        WM_COMMAND => {
            let id = (wparam & 0xffff) as u32;
            let code = ((wparam >> 16) & 0xffff) as u32;
            if code == BN_CLICKED {
                if id == ID_EXIT {
                    println!("SPIKE: Beenden-Button geklickt");
                    DestroyWindow(hwnd);
                    return 0;
                }
                if let Some(label) = state.labels.get(&id) {
                    // Native checkbox toggles itself (BS_AUTOCHECKBOX); we
                    // only observe + log (BM_GETCHECK would read state).
                    let check_hwnd = state.checkboxes[(id - ID_CHECK_FIRST) as usize];
                    let checked = SendMessageW(check_hwnd, 0x00F0 /* BM_GETCHECK */, 0, 0);
                    println!(
                        "SPIKE: checkbox {} '{}' -> {}",
                        id,
                        label,
                        if checked != 0 { "checked" } else { "unchecked" }
                    );
                }
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
        WM_HSCROLL => {
            let code = (wparam & 0xffff) as u32;
            if code == TB_THUMBTRACK || code == TB_ENDSCROLL {
                let pos = SendMessageW(state.trackbar, TBM_GETPOS, 0, 0);
                println!("SPIKE: bitrate slider -> {pos} Mbit/s");
                let text = wide(&format!("Bitrate: {pos} Mbit/s"));
                SetWindowTextW(state.value_label, text.as_ptr());
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
        WM_SIZE => {
            let result = DefSubclassProc(hwnd, msg, wparam, lparam);
            let w = (lparam & 0xffff) as i32;
            let h = ((lparam >> 16) & 0xffff) as i32;
            if w > 0 && h > 0 {
                layout_controls(state, w, h);
            }
            result
        }
        _ => DefSubclassProc(hwnd, msg, wparam, lparam),
    }
}

// ---------- winit shell ----------

struct App {
    window: Option<Arc<Window>>,
}

impl App {
    fn setup_native_controls(&self, window: &Window) {
        let hwnd = match window.window_handle() {
            Ok(handle) => match handle.as_raw() {
                RawWindowHandle::Win32(h) => h.hwnd.get() as *mut c_void,
                other => {
                    eprintln!("SPIKE: kein Win32-Handle: {other:?}");
                    return;
                }
            },
            Err(e) => {
                eprintln!("SPIKE: window_handle Fehler: {e:?}");
                return;
            }
        };

        unsafe {
            // Common controls (trackbar) must be initialized before creating it.
            let icce = InitCommonControlsExStruct {
                dw_size: std::mem::size_of::<InitCommonControlsExStruct>() as u32,
                dw_icc: ICC_STANDARD_CLASSES | ICC_BAR_CLASSES,
            };
            InitCommonControlsEx(&icce);

            let mut state = SpikeState {
                labels: HashMap::new(),
                checkboxes: Vec::new(),
                trackbar: std::ptr::null_mut(),
                value_label: std::ptr::null_mut(),
                exit_button: std::ptr::null_mut(),
                _not_send: std::marker::PhantomData,
            };

            // Title + fake "video area" label on the left.
            create_control(
                "STATIC",
                "VIDEO (im echten Client: softbuffer)",
                0,
                16,
                16,
                420,
                24,
                hwnd,
                400,
            );
            create_control(
                "STATIC",
                "ParsRust Todo (nativ)",
                0,
                620,
                4,
                260,
                20,
                hwnd,
                401,
            );

            for (i, text) in CHECKBOX_TEXTS.iter().enumerate() {
                let id = ID_CHECK_FIRST + i as u32;
                let check = create_control(
                    "BUTTON",
                    text,
                    BS_AUTOCHECKBOX,
                    620,
                    24 + i as i32 * 28,
                    256,
                    24,
                    hwnd,
                    id,
                );
                if check.is_null() {
                    eprintln!("SPIKE: Checkbox '{text}' konnte nicht erstellt werden");
                } else {
                    state.labels.insert(id, text.to_string());
                    state.checkboxes.push(check);
                }
            }

            let track_y = 24 + (CHECKBOX_TEXTS.len() as i32) * 28 + 16;
            let track = create_control(
                "msctls_trackbar32",
                "",
                0,
                620,
                track_y,
                256,
                28,
                hwnd,
                ID_TRACKBAR,
            );
            state.trackbar = track;
            if !track.is_null() {
                // Range 1..=20 Mbit, start at 10.
                SendMessageW(track, TBM_SETRANGE, 1, (1 | (20 << 16)) as isize);
                SendMessageW(track, TBM_SETPOS, 1, 10);
            }
            state.value_label = create_control(
                "STATIC",
                "Bitrate: 10 Mbit/s",
                0,
                620,
                track_y + 30,
                256,
                22,
                hwnd,
                402,
            );
            state.exit_button = create_control(
                "BUTTON",
                "Beenden",
                BS_PUSHBUTTON,
                620,
                420,
                160,
                36,
                hwnd,
                ID_EXIT,
            );

            // Leak the state: the subclass proc reads it via ref-data for the
            // window's lifetime (spike: process exit reclaims everything).
            let state_ptr = Box::leak(Box::new(state)) as *mut SpikeState;
            let ok = SetWindowSubclass(
                hwnd,
                Some(subclass_proc),
                1,
                state_ptr as usize,
            );
            if ok == 0 {
                eprintln!("SPIKE: SetWindowSubclass fehlgeschlagen");
            } else {
                println!("SPIKE: native Controls erstellt + subclass installiert");
            }
            layout_controls(&*state_ptr, 900, 540);
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let attrs = Window::default_attributes()
            .with_title("ParsRust Native UI Spike")
            .with_inner_size(winit::dpi::LogicalSize::new(900, 540));
        match event_loop.create_window(attrs) {
            Ok(window) => {
                let window = Arc::new(window);
                self.setup_native_controls(&window);
                self.window = Some(window);
            }
            Err(e) => eprintln!("SPIKE: Fenster konnte nicht erstellt werden: {e:?}"),
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        if let Some(w) = &self.window {
            if w.id() != window_id {
                return;
            }
        }
        if matches!(event, WindowEvent::CloseRequested) {
            event_loop.exit();
        }
    }
}

fn main() {
    let event_loop = EventLoop::new().expect("event loop");
    let mut app = App { window: None };
    // winit owns the loop; our subclass proc observes native control events
    // on the same thread while winit keeps handling everything else.
    event_loop.run_app(&mut app).expect("run_app");
    println!("SPIKE: beendet");
}
