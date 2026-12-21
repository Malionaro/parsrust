//! Windowed client: winit window + softbuffer presenting.
//! Layout: video (letterboxed) left, interactive Todo sidebar on the RIGHT
//! (like OpenCode's right panel) - click a checkbox to toggle it, persisted via crate::todo.

use crate::capture::RawFrame;
use crate::minifont;
use crate::protocol::{write_msg, ControlMsg, InputEvent, MouseBtn, RemoteKey};
use crate::todo::TodoList;
use anyhow::{Context, Result};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub enum UserEvent {
    FrameReady,
    Disconnected,
    RelativeChanged(bool),
    Cursor {
        visible: bool,
        shape: crate::protocol::CursorShape,
    },
    /// Native connection panel: reconnect with new settings (self-restart
    /// with replaced CLI args, see user_event handler).
    ReconnectRequested {
        host: String,
        pin: String,
        fps: u32,
        bitrate_mbps: u32,
    },
}

/// Replace flag values in a captured launch-args vector (for reconnect).
pub fn with_replaced_args(
    base: &[String],
    host: &str,
    pin: &str,
    fps: u32,
    bitrate_mbps: u32,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(base.len() + 4);
    let replacements = [
        ("--host", host.to_string()),
        ("--pin", pin.to_string()),
        ("--fps", fps.to_string()),
        ("--bitrate-mbps", bitrate_mbps.to_string()),
    ];
    let mut seen = [false; 4];
    let mut i = 0;
    while i < base.len() {
        let arg = &base[i];
        if let Some(pos) = replacements.iter().position(|(flag, _)| flag == &arg.as_str()) {
            if !seen[pos] {
                out.push(arg.clone());
                out.push(replacements[pos].1.clone());
                seen[pos] = true;
            }
            i += 2; // skip old flag+value regardless
            continue;
        }
        out.push(arg.clone());
        i += 1;
    }
    for (pos, (flag, value)) in replacements.iter().enumerate() {
        if !seen[pos] {
            out.push(flag.to_string());
            out.push(value.clone());
        }
    }
    out
}

#[derive(Default)]
pub struct ClientStats {
    pub frames_decoded: AtomicU64,
    pub dropped: AtomicU64,
    pub keyframe_requests: AtomicU64,
    pub decode_errors: AtomicU64,
    pub simulated_drops: AtomicU64,
    /// UDP packets dropped because their source IP != TCP peer IP (pinning).
    pub foreign_drops: AtomicU64,
    pub packets_received: AtomicU64,
    pub frames_completed: AtomicU64,
    pub host_frames_sent: AtomicU64,
    /// host fps as f32 bits
    pub host_fps: AtomicU64,
    pub audio_packets: AtomicU64,
    pub audio_samples: AtomicU64,
    /// cumulative sum of squares (f64 bits) for RMS measurement
    pub audio_energy_bits: AtomicU64,
    /// mean |audio_ts - last_video_ts| in ms (f64 bits, host session clocks)
    pub av_offset_bits: AtomicU64,
}

// ---------- pure layout logic (unit-tested) ----------

pub const SIDEBAR_LOGICAL_W: f64 = 300.0;

/// Truncate a sidebar title with a visible ".." instead of cutting mid-word
/// at the window edge (regression from GUI screenshot).
pub fn truncate_title(title: &str, max_chars: usize) -> String {
    if title.chars().count() <= max_chars {
        return title.to_string();
    }
    if max_chars <= 2 {
        return title.chars().take(max_chars).collect();
    }
    let mut s: String = title.chars().take(max_chars - 2).collect();
    s.push_str("..");
    s
}

/// Initial window size (logical px): video fitted into 1600x960 budget
/// *next to* the sidebar, so the stream area starts at the remote aspect
/// ratio instead of producing large letterbox bars.
pub fn initial_window_logical(remote_w: u32, remote_h: u32) -> (f64, f64) {
    let avail_w = (1600.0 - SIDEBAR_LOGICAL_W).max(320.0);
    let avail_h = 960.0;
    let (w, h) = (remote_w.max(2) as f64, remote_h.max(2) as f64);
    let scale = f64::min(avail_w / w, avail_h / h).min(1.0);
    (w * scale + SIDEBAR_LOGICAL_W, h * scale)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SidebarLayout {
    pub sidebar_w: u32,
    pub list_top: u32,
    pub row_h: u32,
    pub font_scale: u32,
}

pub fn sidebar_layout(win_w: u32, scale_factor: f64) -> (SidebarLayout, u32) {
    // Below 560px the sidebar would squeeze the video too much; also this
    // avoids clamp(min > max) at widths 520..=539 (win_w/3 < 180) - regression.
    if win_w < 560 {
        let l = SidebarLayout { sidebar_w: 0, list_top: 0, row_h: 0, font_scale: 2 };
        return (l, win_w);
    }
    let font_scale = ((scale_factor * 2.0).round() as u32).clamp(2, 3);
    let sidebar_w = ((SIDEBAR_LOGICAL_W * scale_factor).round() as u32)
        .clamp(180, (win_w / 3).max(180));
    let list_top = 16 + 16 * font_scale;
    let row_h = 8 * font_scale + 12;
    (SidebarLayout { sidebar_w, list_top, row_h, font_scale }, win_w - sidebar_w)
}

/// Which todo row (if any) is under a physical point. Sidebar clicks are
/// consumed locally and never forwarded to the host as remote mouse input.
pub fn todo_index_at(x: f64, y: f64, win_w: u32, scale_factor: f64) -> Option<usize> {
    let (layout, stream_w) = sidebar_layout(win_w, scale_factor);
    if layout.sidebar_w == 0 || x < stream_w as f64 {
        return None;
    }
    let rel = y - layout.list_top as f64;
    if rel < 0.0 {
        return None;
    }
    Some((rel / layout.row_h as f64) as usize)
}

/// Letterboxed content rect of the video inside the stream area.
pub fn content_rect(stream_w: u32, stream_h: u32, vw: u32, vh: u32) -> (u32, u32, u32, u32) {
    if vw == 0 || vh == 0 || stream_w == 0 || stream_h == 0 {
        return (0, 0, stream_w, stream_h);
    }
    let scale = f64::min(stream_w as f64 / vw as f64, stream_h as f64 / vh as f64);
    let cw = (vw as f64 * scale) as u32;
    let ch = (vh as f64 * scale) as u32;
    ((stream_w - cw) / 2, (stream_h - ch) / 2, cw, ch)
}

// ---------- drawing helpers (softbuffer pixel format 0x00RRGGBB) ----------

fn fill_rect(buf: &mut [u32], bw: u32, bh: u32, x: u32, y: u32, w: u32, h: u32, color: u32) {
    for yy in y..y.saturating_add(h).min(bh) {
        for xx in x..x.saturating_add(w).min(bw) {
            buf[(yy * bw + xx) as usize] = color;
        }
    }
}

fn blit(
    buf: &mut [u32],
    bw: u32,
    bh: u32,
    frame: &RawFrame,
    rect: (u32, u32, u32, u32),
) {
    let (ox, oy, cw, ch) = rect;
    if cw == 0 || ch == 0 {
        return;
    }
    for dy in 0..ch {
        let sy = (dy * frame.height / ch).min(frame.height - 1);
        for dx in 0..cw {
            let sx = (dx * frame.width / cw).min(frame.width - 1);
            let i = ((sy * frame.width + sx) * 4) as usize;
            let (r, g, b) = (
                frame.rgba[i] as u32,
                frame.rgba[i + 1] as u32,
                frame.rgba[i + 2] as u32,
            );
            let (px, py) = (ox + dx, oy + dy);
            if px < bw && py < bh {
                buf[(py * bw + px) as usize] = (r << 16) | (g << 8) | b;
            }
        }
    }
}

// ---------- winit app ----------

struct App {
    context: Option<softbuffer::Context<winit::event_loop::OwnedDisplayHandle>>,
    window: Option<Arc<winit::window::Window>>,
    surface: Option<softbuffer::Surface<winit::event_loop::OwnedDisplayHandle, Arc<winit::window::Window>>>,
    latest: Arc<Mutex<Option<RawFrame>>>,
    current: Option<RawFrame>,
    writer: Arc<Mutex<crate::net::crypto::ControlStream>>,
    stop: Arc<AtomicBool>,
    stats: Arc<ClientStats>,
    remote_w: u32,
    remote_h: u32,
    todo: Arc<Mutex<TodoList>>,
    todo_path: std::path::PathBuf,
    last_cursor: (f64, f64),
    in_sidebar: Arc<AtomicBool>,
    relative_mode: Arc<AtomicBool>,
    native_enabled: bool,
    /// Leaked `NativeSidebar` pointer (0 = native sidebar off). Stored as
    /// `usize` only: the sidebar is `Box::leak`ed by `install`, and raw
    /// HWNDs must not cross threads - App stays on the UI thread.
    native_ptr: usize,
    last_native_sync: Instant,
    /// Created in `run()` from the `EventLoop` (winit 0.30 `ActiveEventLoop`
    /// has no `create_proxy`); cloned into the native sidebar at install.
    #[allow(dead_code)]
    proxy: Option<winit::event_loop::EventLoopProxy<UserEvent>>,
    rel_accum: (f64, f64),
    cursor_cache: std::collections::HashMap<u64, winit::window::CustomCursor>,
    remote_cursor: Option<(bool, crate::protocol::CursorShape)>,
    launch_args: Vec<String>,
    init_host: String,
    init_pin: String,
    init_fps: u32,
    init_bitrate: u32,
}

impl App {
    fn native_sidebar(&self) -> Option<&crate::ui::native_controls::NativeSidebar> {
        if self.native_ptr == 0 {
            None
        } else {
            // Safety: UI thread only; pointer comes from `install` (Box::leak).
            Some(unsafe { &*(self.native_ptr as *const crate::ui::native_controls::NativeSidebar) })
        }
    }

    fn native_sidebar_mut(&mut self) -> Option<&mut crate::ui::native_controls::NativeSidebar> {
        if self.native_ptr == 0 {
            None
        } else {
            // Safety: UI thread only; pointer comes from `install` (Box::leak).
            Some(unsafe { &mut *(self.native_ptr as *mut crate::ui::native_controls::NativeSidebar) })
        }
    }

    /// Apply the current remote cursor (or local default over the sidebar)
    /// to the window. No-op in relative mode (cursor is grabbed/hidden).
    fn apply_cursor(&mut self, el: &winit::event_loop::ActiveEventLoop) {
        if self.relative_mode.load(Ordering::SeqCst) {
            return;
        }
        let Some(window) = self.window.clone() else { return };
        if self.in_sidebar.load(Ordering::SeqCst) {
            window.set_cursor_visible(true);
            window.set_cursor(winit::window::CursorIcon::Default);
            return;
        }
        let Some((visible, shape)) = self.remote_cursor.clone() else {
            return;
        };
        if !visible {
            window.set_cursor_visible(false);
            return;
        }
        window.set_cursor_visible(true);
        use crate::protocol::CursorShape;
        match shape {
            CursorShape::Icon { icon } => {
                window.set_cursor(icon_from_name(&icon));
            }
            CursorShape::Custom { id, w: iw, h: ih, hotspot_x, hotspot_y, rgba_b64 } => {
                if let Some(cached) = self.cursor_cache.get(&id) {
                    window.set_cursor(cached.clone());
                    return;
                }
                use base64::Engine as _;
                let Ok(rgba) = base64::engine::general_purpose::STANDARD.decode(&rgba_b64)
                else {
                    return;
                };
                if rgba.len() != (iw as usize) * (ih as usize) * 4 {
                    return;
                }
                if let Ok(src) =
                    winit::window::CustomCursor::from_rgba(rgba, iw, ih, hotspot_x, hotspot_y)
                {
                    let c = el.create_custom_cursor(src);
                    if self.cursor_cache.len() > 32 {
                        self.cursor_cache.clear();
                    }
                    self.cursor_cache.insert(id, c.clone());
                    window.set_cursor(c);
                }
            }
        }
    }

    /// Toggle FPS relative-mouse mode: grab the cursor and report raw
    /// deltas (DeviceEvent::MouseMotion) instead of absolute positions.
    fn set_relative_mode(&mut self, on: bool, el: &winit::event_loop::ActiveEventLoop) {
        if self.relative_mode.load(Ordering::SeqCst) == on {
            return;
        }
        self.relative_mode.store(on, Ordering::SeqCst);
        self.rel_accum = (0.0, 0.0);
        if let Some(w) = self.window.clone() {
            use winit::window::CursorGrabMode;
            if on {
                if w.set_cursor_grab(CursorGrabMode::Locked).is_err() {
                    let _ = w.set_cursor_grab(CursorGrabMode::Confined);
                }
            } else {
                let _ = w.set_cursor_grab(CursorGrabMode::None);
            }
            w.set_title(if on {
                "ParsRust Client [RELATIVE MAUS]"
            } else {
                "ParsRust Client"
            });
            w.request_redraw();
        }
        if !on {
            self.send_input(InputEvent::ReleaseAll);
            self.apply_cursor(el);
        }
    }

    fn send_input(&self, event: InputEvent) {
        if let Ok(mut w) = self.writer.lock() {
            let _ = write_msg(&mut *w, &ControlMsg::Input { event });
        }
    }

    fn frame_size(&self) -> (u32, u32) {
        match &self.current {
            Some(f) => (f.width, f.height),
            None => (self.remote_w.max(1), self.remote_h.max(1)),
        }
    }

    /// Normalized 0..1 position over the video content rect, clamped at the edges.
    /// Returns None when the cursor is over the sidebar (input is local there).
    fn normalized_pos(&self, x: f64, y: f64) -> Option<(f32, f32)> {
        let win = self.window.as_ref()?;
        let size = win.inner_size();
        let (_, stream_w) = sidebar_layout(size.width, win.scale_factor());
        if x >= stream_w as f64 {
            return None;
        }
        let (vw, vh) = self.frame_size();
        let (cx, cy, cw, ch) = content_rect(stream_w, size.height, vw, vh);
        if cw == 0 || ch == 0 {
            return None;
        }
        let nx = ((x - cx as f64) / cw as f64).clamp(0.0, 1.0) as f32;
        let ny = ((y - cy as f64) / ch as f64).clamp(0.0, 1.0) as f32;
        Some((nx, ny))
    }

    fn draw(&mut self) {
        // Precompute before the mutable surface borrow below.
        let (vw0, vh0) = self.frame_size();
        let Some(window) = self.window.clone() else { return };
        let Some(surface) = self.surface.as_mut() else { return };
        let size = window.inner_size();
        let (bw, bh) = (size.width, size.height);
        if bw == 0 || bh == 0 {
            return; // minimized: classic 0x0 softbuffer panic avoided
        }
        if surface
            .resize(
                std::num::NonZeroU32::new(bw).unwrap(),
                std::num::NonZeroU32::new(bh).unwrap(),
            )
            .is_err()
        {
            return;
        }
        let scale_factor = window.scale_factor();
        let (layout, stream_w) = sidebar_layout(bw, scale_factor);
        let Ok(mut buf) = surface.buffer_mut() else { return };
        buf.fill(0x000000);

        // Video area.
        fill_rect(&mut buf, bw, bh, 0, 0, stream_w, bh, 0x202020);
        match &self.current {
            Some(frame) => {
                let rect = content_rect(stream_w, bh, frame.width, frame.height);
                blit(&mut buf, bw, bh, frame, rect);
            }
            None => {
                let msg = "WAITING FOR VIDEO";
                let fs = layout.font_scale;
                let tw = minifont::text_width(msg, fs);
                minifont::draw_text(
                    &mut buf, bw, bh,
                    stream_w.saturating_sub(tw) / 2, bh / 2,
                    msg, fs, 0x9CA3AF,
                );
            }
        }

        // Right sidebar: interactive todo + stream stats.
        if layout.sidebar_w > 0 {
            let fs = layout.font_scale;
            let x0 = stream_w;
            fill_rect(&mut buf, bw, bh, x0, 0, layout.sidebar_w, bh, 0x1E1E1E);
            fill_rect(&mut buf, bw, bh, x0, 0, (fs / 2).max(1), bh, 0x374151);
            // Native sidebar active: only the dark fill + separator above;
            // the real Win32 child controls are drawn on top of this rect.
            if self.native_ptr == 0 {
                let pad = 4 * fs;
                minifont::draw_text(&mut buf, bw, bh, x0 + pad, 10, "PARSRUST TODO", fs, 0x38BDF8);
                let list = self.todo.lock().unwrap();
                let done = list.done_count();
                let total = list.items.len();
                minifont::draw_text(
                    &mut buf, bw, bh, x0 + pad, 10 + 8 * fs,
                    &format!("DONE {done}/{total}"), fs, 0x9CA3AF,
                );
                let cb = 4 * fs; // checkbox size
                let max_chars = ((layout.sidebar_w.saturating_sub(pad * 2 + cb + 2 * fs)) / (4 * fs)) as usize;
                for (i, item) in list.items.iter().enumerate() {
                    let ry = layout.list_top + i as u32 * layout.row_h;
                    if ry + layout.row_h > bh {
                        break;
                    }
                    let bx = x0 + pad;
                    let by = ry + (layout.row_h - cb) / 2;
                    // Checkbox border.
                    let edge = (fs / 2).max(1);
                    fill_rect(&mut buf, bw, bh, bx, by, cb, edge, 0xE5E7EB);
                    fill_rect(&mut buf, bw, bh, bx, by + cb - edge, cb, edge, 0xE5E7EB);
                    fill_rect(&mut buf, bw, bh, bx, by, edge, cb, 0xE5E7EB);
                    fill_rect(&mut buf, bw, bh, bx + cb - edge, by, edge, cb, 0xE5E7EB);
                    if item.done {
                        fill_rect(&mut buf, bw, bh, bx + edge, by + edge, cb - 2 * edge, cb - 2 * edge, 0x22C55E);
                    }
                    let title = truncate_title(&item.title, max_chars.max(1));
                    let color = if item.done { 0x6B7280 } else { 0xE5E7EB };
                    minifont::draw_text(
                        &mut buf, bw, bh,
                        bx + cb + 2 * fs, ry + (layout.row_h - 5 * fs) / 2,
                        &title, fs, color,
                    );
                }
                // Stream stats below the list (no invented RTT - TCP ping not in protocol v1).
                let mut sy = layout.list_top + total as u32 * layout.row_h + 6 * fs;
                let (vw, vh) = (vw0, vh0);
                let lines = [
                    "STREAM".to_string(),
                    format!("RES {vw}x{vh}"),
                    format!("FPS {:.0}", f32::from_bits(self.stats.host_fps.load(Ordering::Relaxed) as u32)),
                    format!("FRAMES {}", self.stats.frames_decoded.load(Ordering::Relaxed)),
                    format!("SENT {}", self.stats.host_frames_sent.load(Ordering::Relaxed)),
                    format!("DROP {}", self.stats.dropped.load(Ordering::Relaxed)),
                    format!("AUD {}", self.stats.audio_packets.load(Ordering::Relaxed)),
                ];
                for line in &lines {
                    if sy + 5 * fs > bh {
                        break;
                    }
                    let c = if line == "STREAM" { 0x38BDF8 } else { 0xE5E7EB };
                    minifont::draw_text(&mut buf, bw, bh, x0 + pad, sy, line, fs, c);
                    sy += 8 * fs;
                }
                let hint_y = bh.saturating_sub(10 * fs);
                minifont::draw_text(&mut buf, bw, bh, x0 + pad, hint_y, "KLICK = TOGGLE", fs, 0x6B7280);
                let mode_label = if self.relative_mode.load(Ordering::SeqCst) { "RELATIV: AN" } else { "SCROLLLOCK = RELATIV" };
                minifont::draw_text(&mut buf, bw, bh, x0 + pad, hint_y.saturating_sub(8 * fs), mode_label, fs, 0x6B7280);
                drop(list);
            }
        }
        let _ = buf.present();
    }
}

impl winit::application::ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        let (lw, lh) = initial_window_logical(self.remote_w, self.remote_h);
        let attrs = winit::window::Window::default_attributes()
            .with_title("ParsRust Client")
            .with_inner_size(winit::dpi::LogicalSize::new(
                lw.max(320.0),
                lh.max(if self.native_enabled { 800.0 } else { 240.0 }),
            ));
        if let Ok(window) = event_loop.create_window(attrs) {
            let window = Arc::new(window);
            if let Some(ctx) = &self.context {
                self.surface = softbuffer::Surface::new(ctx, window.clone()).ok();
            }
            self.window = Some(window.clone());
            if self.native_enabled {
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
                    match (hwnd, self.proxy.clone()) {
                        (Some(hwnd), Some(proxy)) => {
                            let size = window.inner_size();
                            let (layout, _) =
                                sidebar_layout(size.width, window.scale_factor());
                            let ptr = crate::ui::native_controls::NativeSidebar::install(
                                hwnd,
                                layout.sidebar_w as usize,
                                self.todo.clone(),
                                self.todo_path.clone(),
                                self.in_sidebar.clone(),
                                self.relative_mode.clone(),
                                self.writer.clone(),
                                proxy,
                                &self.init_host,
                                &self.init_pin,
                                self.init_fps,
                                self.init_bitrate,
                            );
                            self.native_ptr = ptr;
                            if ptr != 0 {
                                if let Some(side) = self.native_sidebar() {
                                    side.layout(size.width as i32, size.height as i32);
                                }
                            }
                        }
                        _ => {
                            eprintln!("native sidebar: kein Win32-Window-Handle/Proxy, Mini-Font-Fallback");
                        }
                    }
                }
            }
        }
    }

    fn user_event(&mut self, _el: &winit::event_loop::ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::FrameReady => {
                if let Some(f) = self.latest.lock().unwrap().take() {
                    self.current = Some(f);
                }
                if self.native_ptr != 0
                    && self.last_native_sync.elapsed() >= Duration::from_millis(250)
                {
                    let (vw, vh) = self.frame_size();
                    let host_fps = f32::from_bits(
                        self.stats.host_fps.load(Ordering::Relaxed) as u32,
                    );
                    let stats_text = format!(
                        "{}x{} · {} fps · {} frames · drop {} · aud {}",
                        vw,
                        vh,
                        host_fps,
                        self.stats.frames_decoded.load(Ordering::Relaxed),
                        self.stats.dropped.load(Ordering::Relaxed),
                        self.stats.audio_packets.load(Ordering::Relaxed),
                    );
                    let mode_text = if self.relative_mode.load(Ordering::SeqCst) {
                        "RELATIV: AN"
                    } else {
                        "SCROLLLOCK = RELATIV"
                    };
                    if let Some(side) = self.native_sidebar() {
                        side.sync_from_todo();
                        side.set_stats(&stats_text);
                        side.set_mode(mode_text);
                    }
                    self.last_native_sync = Instant::now();
                }
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            UserEvent::RelativeChanged(on) => {
                self.set_relative_mode(on, _el);
            }
            UserEvent::Disconnected => {
                self.send_input(InputEvent::ReleaseAll);
                _el_exit(_el);
            }
            UserEvent::Cursor { visible, shape } => {
                self.remote_cursor = Some((visible, shape));
                self.apply_cursor(_el);
            }
            UserEvent::ReconnectRequested {
                host,
                pin,
                fps,
                bitrate_mbps,
            } => {
                let args = with_replaced_args(&self.launch_args, &host, &pin, fps, bitrate_mbps);
                eprintln!(
                    "ParsRust: verbinde neu mit {host} (FPS {fps}, {bitrate_mbps} Mbit/s) - Neustart des Clients ..."
                );
                match std::process::Command::new(
                    std::env::current_exe().unwrap_or_default(),
                )
                .args(&args)
                .spawn()
                {
                    Ok(_) => std::process::exit(0),
                    Err(e) => eprintln!("Neuverbindungs-Neustart fehlgeschlagen: {e}"),
                }
            }
        }
    }

    fn device_event(
        &mut self,
        _event_loop: &winit::event_loop::ActiveEventLoop,
        _device_id: winit::event::DeviceId,
        event: winit::event::DeviceEvent,
    ) {
        if !self.relative_mode.load(Ordering::SeqCst) {
            return;
        }
        if let winit::event::DeviceEvent::MouseMotion { delta } = event {
            self.rel_accum.0 += delta.0;
            self.rel_accum.1 += delta.1;
            let dx = self.rel_accum.0.trunc() as i32;
            let dy = self.rel_accum.1.trunc() as i32;
            if dx != 0 || dy != 0 {
                self.rel_accum.0 -= dx as f64;
                self.rel_accum.1 -= dy as f64;
                self.send_input(InputEvent::MouseRelative { dx, dy });
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &winit::event_loop::ActiveEventLoop,
        window_id: winit::window::WindowId,
        event: winit::event::WindowEvent,
    ) {
        use winit::event::{ElementState, MouseScrollDelta, WindowEvent};
        if let Some(w) = &self.window {
            if w.id() != window_id {
                return;
            }
        }
        match event {
            WindowEvent::CloseRequested => {
                self.send_input(InputEvent::ReleaseAll);
                self.stop.store(true, Ordering::SeqCst);
                event_loop.exit();
            }
            WindowEvent::Focused(false) => {
                self.set_relative_mode(false, event_loop);
                self.send_input(InputEvent::ReleaseAll);
            }
            WindowEvent::Resized(size) => {
                if self.native_ptr != 0 {
                    if let Some(window) = self.window.clone() {
                        let (layout, _) = sidebar_layout(size.width, window.scale_factor());
                        if let Some(side) = self.native_sidebar_mut() {
                            side.set_sidebar_width(layout.sidebar_w as usize);
                        }
                        if let Some(side) = self.native_sidebar() {
                            side.layout(size.width as i32, size.height as i32);
                        }
                    }
                }
                self.draw();
            }
            WindowEvent::RedrawRequested => self.draw(),
            WindowEvent::CursorMoved { position, .. } => {
                if self.relative_mode.load(Ordering::SeqCst) {
                    return; // absolute position is meaningless under cursor grab
                }
                self.last_cursor = (position.x, position.y);
                let win = self.window.clone().unwrap();
                let size = win.inner_size();
                let (_, stream_w) = sidebar_layout(size.width, win.scale_factor());
                if position.x >= stream_w as f64 {
                    if !self.in_sidebar.load(Ordering::SeqCst) {
                        self.in_sidebar.store(true, Ordering::SeqCst);
                        self.send_input(InputEvent::MouseLeave);
                        self.apply_cursor(event_loop);
                    }
                } else {
                    if self.in_sidebar.load(Ordering::SeqCst) {
                        self.in_sidebar.store(false, Ordering::SeqCst);
                        self.apply_cursor(event_loop);
                    }
                    self.in_sidebar.store(false, Ordering::SeqCst);
                    if let Some((nx, ny)) = self.normalized_pos(position.x, position.y) {
                        self.send_input(InputEvent::MouseMove { x: nx, y: ny });
                    }
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                use winit::event::MouseButton as WB;
                if self.relative_mode.load(Ordering::SeqCst) {
                    // No coordinates, no sidebar hit-testing under grab.
                    let btn = match button {
                        WB::Left => MouseBtn::Left,
                        WB::Middle => MouseBtn::Middle,
                        WB::Right => MouseBtn::Right,
                        _ => return,
                    };
                    self.send_input(InputEvent::MouseButtonRel {
                        button: btn,
                        pressed: state == ElementState::Pressed,
                    });
                    return;
                }
                let win = self.window.clone().unwrap();
                let size = win.inner_size();
                let (x, y) = self.last_cursor;
                // Sidebar clicks toggle todos LOCALLY (never forwarded to host).
                // Native mode: the Win32 checkbox handles the click itself,
                // so the mini-font hit-test block is skipped entirely.
                if self.native_ptr == 0 && state == ElementState::Pressed && button == WB::Left {
                    if let Some(idx) = todo_index_at(x, y, size.width, win.scale_factor()) {
                        let (layout2, _) = sidebar_layout(size.width, win.scale_factor());
                        let mut list = self.todo.lock().unwrap();
                        // Only toggle rows that are actually visible (not the
                        // stats area below the list, not clipped rows).
                        let row_visible = idx < list.items.len()
                            && layout2.list_top + idx as u32 * layout2.row_h + layout2.row_h
                                <= size.height;
                        if row_visible && list.toggle_index(idx) {
                            if let Err(e) = list.save(&self.todo_path) {
                                eprintln!("todo save: {e}");
                            }
                        }
                        drop(list);
                        win.request_redraw();
                        return;
                    }
                }
                if self.native_ptr != 0 {
                    // Subclass mouse tracking owns this flag in native mode
                    // (last_cursor can be stale over child controls).
                    if self.in_sidebar.load(Ordering::SeqCst) {
                        return;
                    }
                } else {
                    let in_sidebar =
                        x >= sidebar_layout(size.width, win.scale_factor()).1 as f64;
                    self.in_sidebar.store(in_sidebar, Ordering::SeqCst);
                    if in_sidebar {
                        return;
                    }
                }
                let btn = match button {
                    WB::Left => MouseBtn::Left,
                    WB::Middle => MouseBtn::Middle,
                    WB::Right => MouseBtn::Right,
                    _ => return,
                };
                let Some((nx, ny)) = self.normalized_pos(x, y) else { return };
                self.send_input(InputEvent::MouseButton {
                    button: btn,
                    pressed: state == ElementState::Pressed,
                    x: nx,
                    y: ny,
                });
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if self.in_sidebar.load(Ordering::SeqCst) {
                    return;
                }
                let (dx, dy): (f32, f32) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (x, y),
                    MouseScrollDelta::PixelDelta(p) => ((p.x / 40.0) as f32, (p.y / 40.0) as f32),
                };
                self.send_input(InputEvent::MouseWheel { dx, dy });
            }
            WindowEvent::KeyboardInput { event: key, .. } => {
                if key.repeat {
                    return;
                }
                let winit::keyboard::PhysicalKey::Code(code) = key.physical_key else { return };
                // ScrollLock toggles FPS relative-mouse mode; Escape exits it.
                // Both are consumed locally (not forwarded to the host).
                if key.state == ElementState::Pressed {
                    if code == winit::keyboard::KeyCode::ScrollLock {
                        let on = !self.relative_mode.load(Ordering::SeqCst);
                        self.set_relative_mode(on, event_loop);
                        return;
                    }
                    if self.relative_mode.load(Ordering::SeqCst)
                        && code == winit::keyboard::KeyCode::Escape
                    {
                        self.set_relative_mode(false, event_loop);
                        return;
                    }
                }
                let Some(remote) = map_keycode(code) else { return };
                self.send_input(InputEvent::Key {
                    key: remote,
                    pressed: key.state == ElementState::Pressed,
                });
            }
            _ => {}
        }
    }
}

fn _el_exit(el: &winit::event_loop::ActiveEventLoop) {
    el.exit();
}

/// Map a protocol icon name to a winit standard cursor.
pub fn icon_from_name(name: &str) -> winit::window::CursorIcon {
    use winit::window::CursorIcon as I;
    match name {
        "pointer" | "hand" => I::Pointer,
        "text" => I::Text,
        "wait" => I::Wait,
        "progress" => I::Progress,
        "crosshair" => I::Crosshair,
        "move" => I::Move,
        "grab" => I::Grab,
        "grabbing" => I::Grabbing,
        "ns-resize" => I::NsResize,
        "ew-resize" => I::EwResize,
        "ne-resize" => I::NeResize,
        "nw-resize" => I::NwResize,
        "se-resize" => I::SeResize,
        "sw-resize" => I::SwResize,
        "col-resize" => I::ColResize,
        "row-resize" => I::RowResize,
        "not-allowed" => I::NotAllowed,
        "zoom-in" => I::ZoomIn,
        "zoom-out" => I::ZoomOut,
        "help" => I::Help,
        _ => I::Default,
    }
}

pub fn map_keycode(code: winit::keyboard::KeyCode) -> Option<RemoteKey> {
    use winit::keyboard::KeyCode as K;
    use RemoteKey as R;
    Some(match code {
        K::KeyA => R::A, K::KeyB => R::B, K::KeyC => R::C, K::KeyD => R::D, K::KeyE => R::E,
        K::KeyF => R::F, K::KeyG => R::G, K::KeyH => R::H, K::KeyI => R::I, K::KeyJ => R::J,
        K::KeyK => R::K, K::KeyL => R::L, K::KeyM => R::M, K::KeyN => R::N, K::KeyO => R::O,
        K::KeyP => R::P, K::KeyQ => R::Q, K::KeyR => R::R, K::KeyS => R::S, K::KeyT => R::T,
        K::KeyU => R::U, K::KeyV => R::V, K::KeyW => R::W, K::KeyX => R::X, K::KeyY => R::Y,
        K::KeyZ => R::Z,
        K::Digit1 => R::Num1, K::Digit2 => R::Num2, K::Digit3 => R::Num3, K::Digit4 => R::Num4,
        K::Digit5 => R::Num5, K::Digit6 => R::Num6, K::Digit7 => R::Num7, K::Digit8 => R::Num8,
        K::Digit9 => R::Num9, K::Digit0 => R::Num0,
        K::F1 => R::F1, K::F2 => R::F2, K::F3 => R::F3, K::F4 => R::F4, K::F5 => R::F5,
        K::F6 => R::F6, K::F7 => R::F7, K::F8 => R::F8, K::F9 => R::F9, K::F10 => R::F10,
        K::F11 => R::F11, K::F12 => R::F12,
        K::Enter => R::Enter,
        K::Escape => R::Escape,
        K::Backspace => R::Backspace,
        K::Delete => R::Delete,
        K::Insert => R::Insert,
        K::Home => R::Home,
        K::End => R::End,
        K::PageUp => R::PageUp,
        K::PageDown => R::PageDown,
        K::ArrowUp => R::ArrowUp,
        K::ArrowDown => R::ArrowDown,
        K::ArrowLeft => R::ArrowLeft,
        K::ArrowRight => R::ArrowRight,
        K::ControlLeft => R::ControlLeft,
        K::ControlRight => R::ControlRight,
        K::AltLeft => R::AltLeft,
        K::AltRight => R::AltRight,
        K::ShiftLeft => R::ShiftLeft,
        K::ShiftRight => R::ShiftRight,
        K::SuperLeft => R::MetaLeft,
        K::SuperRight => R::MetaRight,
        K::Space => R::Space,
        K::Tab => R::Tab,
        K::CapsLock => R::CapsLock,
        K::Minus => R::Minus,
        K::Equal => R::Equal,
        K::BracketLeft => R::BracketLeft,
        K::BracketRight => R::BracketRight,
        K::Semicolon => R::Semicolon,
        K::Quote => R::Quote,
        K::Backslash => R::Backslash,
        K::Comma => R::Comma,
        K::Period => R::Period,
        K::Slash => R::Slash,
        K::Backquote => R::Backquote,
        _ => return None,
    })
}

pub fn run(
    event_loop: winit::event_loop::EventLoop<UserEvent>,
    latest: Arc<Mutex<Option<RawFrame>>>,
    writer: Arc<Mutex<crate::net::crypto::ControlStream>>,
    stop: Arc<AtomicBool>,
    stats: Arc<ClientStats>,
    remote_w: u32,
    remote_h: u32,
    todo_file: Option<&str>,
    native_sidebar: bool,
    launch_args: Vec<String>,
    initial_host: String,
    initial_pin: String,
    initial_fps: u32,
    initial_bitrate: u32,
) -> Result<()> {
    let todo_path = crate::todo::resolve_path(todo_file);
    let todo = TodoList::load(&todo_path).unwrap_or_else(|_| TodoList::seeded());
    let context = softbuffer::Context::new(event_loop.owned_display_handle())
        .map_err(|e| anyhow::anyhow!("softbuffer context: {e:?}"))?;
    let proxy = event_loop.create_proxy();
    let mut app = App {
        context: Some(context),
        window: None,
        surface: None,
        latest,
        current: None,
        writer,
        stop: stop.clone(),
        stats,
        remote_w,
        remote_h,
        todo: Arc::new(Mutex::new(todo)),
        todo_path,
        last_cursor: (0.0, 0.0),
        in_sidebar: Arc::new(AtomicBool::new(false)),
        relative_mode: Arc::new(AtomicBool::new(false)),
        native_enabled: native_sidebar,
        native_ptr: 0,
        last_native_sync: Instant::now(),
        proxy: Some(proxy),
        rel_accum: (0.0, 0.0),
        cursor_cache: std::collections::HashMap::new(),
        remote_cursor: None,
        launch_args,
        init_host: initial_host,
        init_pin: initial_pin,
        init_fps: initial_fps,
        init_bitrate: initial_bitrate,
    };
    event_loop.run_app(&mut app).context("winit event loop")?;
    stop.store(true, Ordering::SeqCst);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_replaced_args_swaps_flag_values() {
        let base: Vec<String> = [
            "client", "--host", "1.2.3.4:47990", "--pin", "111111", "--fps", "30",
            "--bitrate-mbps", "10", "--native-sidebar",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let out = with_replaced_args(&base, "192.168.1.5:47990", "999999", 60, 5);
        assert_eq!(
            out,
            vec![
                "client", "--host", "192.168.1.5:47990", "--pin", "999999", "--fps", "60",
                "--bitrate-mbps", "5", "--native-sidebar",
            ]
        );
        // Missing flags are appended.
        let out2 = with_replaced_args(&["client".to_string()], "h", "p", 60, 5);
        assert_eq!(
            out2,
            vec!["client", "--host", "h", "--pin", "p", "--fps", "60", "--bitrate-mbps", "5"]
        );
    }

    #[test]
    fn sidebar_hitbox_scale_2() {
        let (layout, stream_w) = sidebar_layout(1920, 2.0);
        assert_eq!(layout.sidebar_w, 600);
        assert_eq!(stream_w, 1320);
        assert_eq!(todo_index_at(1500.0, layout.list_top as f64 + 1.0, 1920, 2.0), Some(0));
        assert_eq!(
            todo_index_at(1500.0, (layout.list_top + layout.row_h + 1) as f64, 1920, 2.0),
            Some(1)
        );
        // Video area is never a todo hit.
        assert_eq!(todo_index_at(100.0, layout.list_top as f64 + 1.0, 1920, 2.0), None);
        // Above the list (title area) is not a row.
        assert_eq!(todo_index_at(1500.0, 2.0, 1920, 2.0), None);
        // Narrow window: no sidebar at all.
        let (l2, sw2) = sidebar_layout(400, 1.0);
        assert_eq!(l2.sidebar_w, 0);
        assert_eq!(sw2, 400);
        assert_eq!(todo_index_at(350.0, 100.0, 400, 1.0), None);
    }

    #[test]
    fn truncate_title_marks_cutoffs() {
        assert_eq!(truncate_title("Kurz", 10), "Kurz");
        assert_eq!(truncate_title("HOST-CLIENT VERBINDUNG TESTEN", 10), "HOST-CLI..");
        assert_eq!(truncate_title("LANGER TITEL HIER", 2), "LA");
        assert_eq!(truncate_title("LANGER TITEL HIER", 0), "");
    }

    #[test]
    fn initial_window_includes_sidebar() {
        // 720p remote: video unscaled next to the sidebar, no letterbox bars.
        let (w, h) = initial_window_logical(1280, 720);
        assert_eq!((w, h), (1280.0 + SIDEBAR_LOGICAL_W, 720.0));
        // 1080p remote: video scaled into the 1600px budget incl. sidebar.
        let (w, h) = initial_window_logical(1920, 1080);
        assert!(w <= 1600.001 && h <= 960.001, "{w}x{h}");
        let video_w = w - SIDEBAR_LOGICAL_W;
        assert!((video_w / h - 16.0 / 9.0).abs() < 0.01, "aspect preserved: {video_w}/{h}");
    }

    #[test]
    fn icon_name_mapping() {
        let dbg = |n: &str| format!("{:?}", icon_from_name(n));
        assert_eq!(dbg("default"), "Default");
        assert_eq!(dbg("pointer"), "Pointer");
        assert_eq!(dbg("text"), "Text");
        assert_eq!(dbg("wait"), "Wait");
        assert_eq!(dbg("ns-resize"), "NsResize");
        assert_eq!(dbg("ew-resize"), "EwResize");
        assert_eq!(dbg("bogus-name"), "Default");
    }

    #[test]
    fn content_rect_letterbox() {
        // 16:9 frame into square area.
        let (x, y, w, h) = content_rect(1000, 1000, 1280, 720);
        assert_eq!(w, 1000);
        assert_eq!(h, 562);
        assert_eq!(x, 0);
        assert!(y > 0);
    }
}
