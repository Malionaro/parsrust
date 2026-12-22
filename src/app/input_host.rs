//! Host side: apply remote input events with enigo (dedicated thread owns the Enigo handle).

use crate::media::gamepad::PadSink as _;
use crate::protocol::{InputEvent, MouseBtn, RemoteKey};
use anyhow::Result;
use enigo::{
    Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings,
};
use std::collections::HashSet;

pub struct HostInput {
    enigo: Enigo,
    screen_w: i32,
    screen_h: i32,
    pressed_keys: HashSet<RemoteKey>,
    pressed_buttons: HashSet<MouseBtn>,
    pad_sink: Option<Box<dyn crate::media::gamepad::PadSink>>,
}

impl HostInput {
    pub fn new(screen_w: u32, screen_h: u32) -> Result<Self> {
        #[cfg(windows)]
        {
            // Per-monitor DPI awareness so absolute SendInput coords match captured pixels.
            let _ = enigo::set_dpi_awareness();
        }
        let enigo = Enigo::new(&Settings::default())?;
        Ok(Self {
            enigo,
            screen_w: screen_w as i32,
            screen_h: screen_h as i32,
            pressed_keys: HashSet::new(),
            pressed_buttons: HashSet::new(),
            pad_sink: None,
        })
    }

    /// Install the gamepad sink (Issue #8 wiring; None = ignore pad events).
    pub fn set_pad_sink(&mut self, sink: Box<dyn crate::media::gamepad::PadSink>) {
        self.pad_sink = Some(sink);
    }

    pub fn pad_updates(&self) -> u64 {
        self.pad_sink.as_ref().map(|s| s.update_count()).unwrap_or(0)
    }

    /// Current absolute-input space (remote monitor size in pixels).
    pub fn dims(&self) -> (u32, u32) {
        (self.screen_w.max(0) as u32, self.screen_h.max(0) as u32)
    }

    /// Update the absolute-input space (after a mid-session monitor switch).
    pub fn set_dims(&mut self, w: u32, h: u32) {
        self.screen_w = w as i32;
        self.screen_h = h as i32;
    }

    pub fn apply(&mut self, ev: &InputEvent) {
        match *ev {
            InputEvent::MouseMove { x, y } => self.move_to(x, y),
            InputEvent::MouseButton { button, pressed, x, y } => {
                self.move_to(x, y);
                let btn = match button {
                    MouseBtn::Left => Button::Left,
                    MouseBtn::Middle => Button::Middle,
                    MouseBtn::Right => Button::Right,
                };
                let dir = if pressed { Direction::Press } else { Direction::Release };
                let _ = self.enigo.button(btn, dir);
                if pressed {
                    self.pressed_buttons.insert(button);
                } else {
                    self.pressed_buttons.remove(&button);
                }
            }
            InputEvent::MouseRelative { dx, dy } => {
                // Clamp absurd deltas from a buggy/hostile client.
                let dx = dx.clamp(-1000, 1000);
                let dy = dy.clamp(-1000, 1000);
                let _ = self.enigo.move_mouse(dx, dy, Coordinate::Rel);
            }
            InputEvent::MouseButtonRel { button, pressed } => {
                let btn = match button {
                    MouseBtn::Left => Button::Left,
                    MouseBtn::Middle => Button::Middle,
                    MouseBtn::Right => Button::Right,
                };
                let dir = if pressed { Direction::Press } else { Direction::Release };
                let _ = self.enigo.button(btn, dir);
                if pressed {
                    self.pressed_buttons.insert(button);
                } else {
                    self.pressed_buttons.remove(&button);
                }
            }
            InputEvent::MouseWheel { dx, dy } => {
                // winit: dy > 0 = wheel up. enigo scroll(): positive Z = down on Windows,
                // so negate. Clamp like a sane wheel (max ~10 notches per event burst).
                let sx = (dx.round() as i32).clamp(-10, 10);
                let sy = (-dy.round() as i32).clamp(-10, 10);
                if sx != 0 {
                    let _ = self.enigo.scroll(sx, Axis::Horizontal);
                }
                if sy != 0 {
                    let _ = self.enigo.scroll(sy, Axis::Vertical);
                }
            }
            InputEvent::Key { key, pressed } => {
                let Some(k) = enigo_key(key) else { return };
                let dir = if pressed { Direction::Press } else { Direction::Release };
                let _ = self.enigo.key(k, dir);
                if pressed {
                    self.pressed_keys.insert(key);
                } else {
                    self.pressed_keys.remove(&key);
                }
            }
            InputEvent::Gamepad {
                buttons,
                left_trigger,
                right_trigger,
                thumb_lx,
                thumb_ly,
                thumb_rx,
                thumb_ry,
            } => {
                if let Some(sink) = self.pad_sink.as_mut() {
                    let state = crate::media::gamepad::GamepadState {
                        buttons,
                        left_trigger,
                        right_trigger,
                        thumb_lx,
                        thumb_ly,
                        thumb_rx,
                        thumb_ry,
                    };
                    if let Err(e) = sink.update(&state) {
                        eprintln!("Gamepad-Sink Fehler: {e:#}");
                    }
                }
            }
            InputEvent::MouseLeave => self.release_buttons(),
            InputEvent::ReleaseAll => {
                self.release_buttons();
                self.release_keys();
            }
        }
    }

    fn move_to(&mut self, x: f32, y: f32) {
        let ax = (x.clamp(0.0, 1.0) * self.screen_w.max(1) as f32) as i32;
        let ay = (y.clamp(0.0, 1.0) * self.screen_h.max(1) as f32) as i32;
        let _ = self.enigo.move_mouse(ax, ay, Coordinate::Abs);
    }

    fn release_buttons(&mut self) {
        let held: Vec<MouseBtn> = self.pressed_buttons.drain().collect();
        for b in held {
            let btn = match b {
                MouseBtn::Left => Button::Left,
                MouseBtn::Middle => Button::Middle,
                MouseBtn::Right => Button::Right,
            };
            let _ = self.enigo.button(btn, Direction::Release);
        }
    }

    fn release_keys(&mut self) {
        let held: Vec<RemoteKey> = self.pressed_keys.drain().collect();
        for k in held {
            if let Some(key) = enigo_key(k) {
                let _ = self.enigo.key(key, Direction::Release);
            }
        }
    }

    /// Safety net: on disconnect never leave a stuck key/button on the host.
    pub fn release_all(&mut self) {
        self.release_buttons();
        self.release_keys();
    }
}

pub fn enigo_key(k: RemoteKey) -> Option<Key> {
    use RemoteKey as R;
    Some(match k {
        R::A => Key::A, R::B => Key::B, R::C => Key::C, R::D => Key::D, R::E => Key::E,
        R::F => Key::F, R::G => Key::G, R::H => Key::H, R::I => Key::I, R::J => Key::J,
        R::K => Key::K, R::L => Key::L, R::M => Key::M, R::N => Key::N, R::O => Key::O,
        R::P => Key::P, R::Q => Key::Q, R::R => Key::R, R::S => Key::S, R::T => Key::T,
        R::U => Key::U, R::V => Key::V, R::W => Key::W, R::X => Key::X, R::Y => Key::Y,
        R::Z => Key::Z,
        R::Num0 => Key::Num0, R::Num1 => Key::Num1, R::Num2 => Key::Num2, R::Num3 => Key::Num3,
        R::Num4 => Key::Num4, R::Num5 => Key::Num5, R::Num6 => Key::Num6, R::Num7 => Key::Num7,
        R::Num8 => Key::Num8, R::Num9 => Key::Num9,
        R::F1 => Key::F1, R::F2 => Key::F2, R::F3 => Key::F3, R::F4 => Key::F4,
        R::F5 => Key::F5, R::F6 => Key::F6, R::F7 => Key::F7, R::F8 => Key::F8,
        R::F9 => Key::F9, R::F10 => Key::F10, R::F11 => Key::F11, R::F12 => Key::F12,
        R::Enter => Key::Return,
        R::Escape => Key::Escape,
        R::Backspace => Key::Backspace,
        R::Delete => Key::Delete,
        R::Insert => Key::Insert,
        R::Home => Key::Home,
        R::End => Key::End,
        R::PageUp => Key::PageUp,
        R::PageDown => Key::PageDown,
        R::ArrowUp => Key::UpArrow,
        R::ArrowDown => Key::DownArrow,
        R::ArrowLeft => Key::LeftArrow,
        R::ArrowRight => Key::RightArrow,
        R::ControlLeft | R::ControlRight => Key::Control,
        R::AltLeft | R::AltRight => Key::Alt,
        R::ShiftLeft | R::ShiftRight => Key::Shift,
        R::MetaLeft | R::MetaRight => Key::Meta,
        R::Space => Key::Space,
        R::Tab => Key::Tab,
        R::CapsLock => Key::CapsLock,
        // Punctuation by US position; layout-dependent on the host, good enough for v1.
        R::Minus => Key::Unicode('-'),
        R::Equal => Key::Unicode('='),
        R::BracketLeft => Key::Unicode('['),
        R::BracketRight => Key::Unicode(']'),
        R::Semicolon => Key::Unicode(';'),
        R::Quote => Key::Unicode('\''),
        R::Backslash => Key::Unicode('\\'),
        R::Comma => Key::Unicode(','),
        R::Period => Key::Unicode('.'),
        R::Slash => Key::Unicode('/'),
        R::Backquote => Key::Unicode('`'),
    })
}
