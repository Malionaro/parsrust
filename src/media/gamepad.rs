//! Gamepad scaffold (Issue #8): plain-data pad state, pure conversion to the
//! XUSB wire layout, gilrs polling, and host-side pad sinks.
//!
//! No wiring yet (no client polling thread, no host virtual pad): the
//! `PadSink` trait is the seam the ViGEm integration will plug into once the
//! ViGEmBus driver decision is made.

use gilrs::{Axis, Button};

/// XInput button bits (`XINPUT_GAMEPAD_*`, as packed in `GamepadState::buttons`).
pub const BTN_DPAD_UP: u16 = 0x0001;
pub const BTN_DPAD_DOWN: u16 = 0x0002;
pub const BTN_DPAD_LEFT: u16 = 0x0004;
pub const BTN_DPAD_RIGHT: u16 = 0x0008;
pub const BTN_START: u16 = 0x0010;
pub const BTN_BACK: u16 = 0x0020;
pub const BTN_LEFT_THUMB: u16 = 0x0040;
pub const BTN_RIGHT_THUMB: u16 = 0x0080;
pub const BTN_LEFT_SHOULDER: u16 = 0x0100;
pub const BTN_RIGHT_SHOULDER: u16 = 0x0200;
pub const BTN_GUIDE: u16 = 0x0400;
pub const BTN_A: u16 = 0x1000;
pub const BTN_B: u16 = 0x2000;
pub const BTN_X: u16 = 0x4000;
pub const BTN_Y: u16 = 0x8000;

/// Virtual-pad state in XUSB layout: the exact shape a ViGEm/XInput report
/// (and `InputEvent::Gamepad` on the wire) is built from. All-zero is neutral.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GamepadState {
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub thumb_lx: i16,
    pub thumb_ly: i16,
    pub thumb_rx: i16,
    pub thumb_ry: i16,
}

/// Plain pad input (no gilrs types), filled by polling or by tests.
/// Axes/triggers are normalized floats: sticks in [-1, 1], triggers in [0, 1].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RawPadInput {
    pub south: bool,
    pub east: bool,
    pub north: bool,
    pub west: bool,
    pub select: bool,
    pub start: bool,
    pub mode: bool,
    pub left_thumb: bool,
    pub right_thumb: bool,
    pub left_bumper: bool,
    pub right_bumper: bool,
    pub dpad_up: bool,
    pub dpad_down: bool,
    pub dpad_left: bool,
    pub dpad_right: bool,
    pub left_trigger: f32,
    pub right_trigger: f32,
    pub left_stick_x: f32,
    pub left_stick_y: f32,
    pub right_stick_x: f32,
    pub right_stick_y: f32,
}

/// Stick axis -> XInput i16. The XInput thumb range is asymmetric
/// [-32768, 32767], so the negative side scales by 32768 (hence -1.0 maps
/// exactly to i16::MIN) and the positive side by 32767 (1.0 -> 32767);
/// 0.5 -> round(16383.5) = 16384. Input is clamped to [-1, 1] first (NaN -> 0).
fn axis_to_i16(v: f32) -> i16 {
    if v.is_nan() {
        return 0;
    }
    let c = v.clamp(-1.0, 1.0);
    let scaled = if c < 0.0 { c * 32768.0 } else { c * 32767.0 };
    scaled.round().clamp(-32768.0, 32767.0) as i16
}

/// Trigger axis -> XInput u8: clamp(0, 1) * 255, rounded (0.5 -> 128).
fn trigger_to_u8(v: f32) -> u8 {
    if v.is_nan() {
        return 0;
    }
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Pure conversion from normalized pad input to the XUSB wire state.
pub fn build_state(raw: &RawPadInput) -> GamepadState {
    let mut buttons = 0u16;
    if raw.dpad_up {
        buttons |= BTN_DPAD_UP;
    }
    if raw.dpad_down {
        buttons |= BTN_DPAD_DOWN;
    }
    if raw.dpad_left {
        buttons |= BTN_DPAD_LEFT;
    }
    if raw.dpad_right {
        buttons |= BTN_DPAD_RIGHT;
    }
    if raw.start {
        buttons |= BTN_START;
    }
    if raw.select {
        buttons |= BTN_BACK;
    }
    if raw.left_thumb {
        buttons |= BTN_LEFT_THUMB;
    }
    if raw.right_thumb {
        buttons |= BTN_RIGHT_THUMB;
    }
    if raw.left_bumper {
        buttons |= BTN_LEFT_SHOULDER;
    }
    if raw.right_bumper {
        buttons |= BTN_RIGHT_SHOULDER;
    }
    if raw.mode {
        buttons |= BTN_GUIDE;
    }
    if raw.south {
        buttons |= BTN_A;
    }
    if raw.east {
        buttons |= BTN_B;
    }
    if raw.west {
        buttons |= BTN_X;
    }
    if raw.north {
        buttons |= BTN_Y;
    }
    GamepadState {
        buttons,
        left_trigger: trigger_to_u8(raw.left_trigger),
        right_trigger: trigger_to_u8(raw.right_trigger),
        thumb_lx: axis_to_i16(raw.left_stick_x),
        thumb_ly: axis_to_i16(raw.left_stick_y),
        thumb_rx: axis_to_i16(raw.right_stick_x),
        thumb_ry: axis_to_i16(raw.right_stick_y),
    }
}

/// Analog trigger value for a gilrs trigger button, in [0, 1].
///
/// gilrs 0.11 has no `Gamepad::value(Button)`: `value()` takes an `Axis`.
/// Analog buttons expose their value via `button_data(..).value()`
/// (filled from `ButtonChanged` events). Fallback when no data was cached
/// yet: pressed -> fully pulled.
// Note: `gilrs::Gamepad` is the handle type yielded by `Gilrs::gamepads()`.
fn trigger_value(pad: &gilrs::Gamepad<'_>, btn: Button) -> f32 {
    pad.button_data(btn)
        .map(|d| d.value())
        .unwrap_or_else(|| pad.is_pressed(btn) as u8 as f32)
}

/// Poll the first connected gamepad into plain data; `None` if none is connected.
///
/// gilrs only refreshes its cached state while events are drained, so the
/// pending events are consumed first — otherwise every poll would read the
/// initial (all-neutral) snapshot forever.
///
/// gilrs naming trap (verified in gilrs-0.11.2 `mapping/mod.rs` and
/// gilrs-core-0.6.8 `windows_xinput/gamepad.rs`): `Button::LeftTrigger` is
/// SDL "leftshoulder" = the digital LB bumper (XInput LEFT_SHOULDER), while
/// the analog LT is `Button::LeftTrigger2` (SDL "lefttrigger", XInput
/// `bLeftTrigger` via AXIS_LT2). Same for RightTrigger/RightTrigger2.
pub fn poll_first_pad(gilrs: &mut gilrs::Gilrs) -> Option<RawPadInput> {
    while gilrs.next_event().is_some() {}
    let (_id, pad) = gilrs.gamepads().next()?;
    Some(RawPadInput {
        south: pad.is_pressed(Button::South),
        east: pad.is_pressed(Button::East),
        north: pad.is_pressed(Button::North),
        west: pad.is_pressed(Button::West),
        select: pad.is_pressed(Button::Select),
        start: pad.is_pressed(Button::Start),
        mode: pad.is_pressed(Button::Mode),
        left_thumb: pad.is_pressed(Button::LeftThumb),
        right_thumb: pad.is_pressed(Button::RightThumb),
        left_bumper: pad.is_pressed(Button::LeftTrigger),
        right_bumper: pad.is_pressed(Button::RightTrigger),
        dpad_up: pad.is_pressed(Button::DPadUp),
        dpad_down: pad.is_pressed(Button::DPadDown),
        dpad_left: pad.is_pressed(Button::DPadLeft),
        dpad_right: pad.is_pressed(Button::DPadRight),
        left_trigger: trigger_value(&pad, Button::LeftTrigger2),
        right_trigger: trigger_value(&pad, Button::RightTrigger2),
        left_stick_x: pad.value(Axis::LeftStickX),
        left_stick_y: pad.value(Axis::LeftStickY),
        right_stick_x: pad.value(Axis::RightStickX),
        right_stick_y: pad.value(Axis::RightStickY),
    })
}

/// Host-side destination for virtual-pad states (ViGEm sink, or a test mock).
pub trait PadSink: Send {
    fn update(&mut self, state: &GamepadState) -> anyhow::Result<()>;
    fn update_count(&self) -> u64 {
        0
    }
}

/// Sink that discards every state (pad input not forwarded to the host).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NullPadSink {
    pub update_count: u64,
}

impl NullPadSink {
    pub fn new() -> Self {
        Self::default()
    }
}

impl PadSink for NullPadSink {
    fn update(&mut self, _state: &GamepadState) -> anyhow::Result<()> {
        self.update_count = self.update_count.saturating_add(1);
        Ok(())
    }
    fn update_count(&self) -> u64 {
        self.update_count
    }
}

/// Test sink: remembers the last state seen and how many updates arrived.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MockPadSink {
    pub last: Option<GamepadState>,
    pub updates: u64,
}

impl PadSink for MockPadSink {
    fn update(&mut self, state: &GamepadState) -> anyhow::Result<()> {
        self.last = Some(*state);
        self.updates = self.updates.saturating_add(1);
        Ok(())
    }
    fn update_count(&self) -> u64 {
        self.updates
    }
}

const VIGEM_MISSING: &str = "ViGEmBus driver not installed: install ViGEmBus 1.22.0 (Admin) to enable gamepad passthrough — see docs/ARCHITECTURE.md";

/// ViGEm virtual-pad sink — stub until the ViGEmBus driver decision (Issue #8):
/// the real vigem-rust integration will implement this same `PadSink` trait
/// once the user approves installing ViGEmBus 1.22.0 (Admin). Until then
/// construction always fails with an actionable error instead of silently
/// dropping pad input.
#[derive(Debug, Clone, Copy)]
pub struct VigemPadSink;

impl VigemPadSink {
    pub fn new() -> anyhow::Result<Self> {
        anyhow::bail!(VIGEM_MISSING)
    }
}

impl PadSink for VigemPadSink {
    fn update(&mut self, _state: &GamepadState) -> anyhow::Result<()> {
        anyhow::bail!(VIGEM_MISSING)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one_button(f: impl Fn(&mut RawPadInput)) -> u16 {
        let mut raw = RawPadInput::default();
        f(&mut raw);
        build_state(&raw).buttons
    }

    #[test]
    fn neutral_raw_maps_to_default_state() {
        assert_eq!(build_state(&RawPadInput::default()), GamepadState::default());
        assert_eq!(GamepadState::default().buttons, 0);
    }

    #[test]
    fn build_state_maps_each_button_bit() {
        assert_eq!(one_button(|r| r.south = true), BTN_A);
        assert_eq!(one_button(|r| r.east = true), BTN_B);
        assert_eq!(one_button(|r| r.north = true), BTN_Y);
        assert_eq!(one_button(|r| r.west = true), BTN_X);
        assert_eq!(one_button(|r| r.select = true), BTN_BACK);
        assert_eq!(one_button(|r| r.start = true), BTN_START);
        assert_eq!(one_button(|r| r.mode = true), BTN_GUIDE);
        assert_eq!(one_button(|r| r.left_thumb = true), BTN_LEFT_THUMB);
        assert_eq!(one_button(|r| r.right_thumb = true), BTN_RIGHT_THUMB);
        assert_eq!(one_button(|r| r.left_bumper = true), BTN_LEFT_SHOULDER);
        assert_eq!(one_button(|r| r.right_bumper = true), BTN_RIGHT_SHOULDER);
        assert_eq!(one_button(|r| r.dpad_up = true), BTN_DPAD_UP);
        assert_eq!(one_button(|r| r.dpad_down = true), BTN_DPAD_DOWN);
        assert_eq!(one_button(|r| r.dpad_left = true), BTN_DPAD_LEFT);
        assert_eq!(one_button(|r| r.dpad_right = true), BTN_DPAD_RIGHT);
    }

    #[test]
    fn build_state_combines_buttons() {
        let raw = RawPadInput {
            south: true,
            east: true,
            start: true,
            left_bumper: true,
            dpad_up: true,
            ..RawPadInput::default()
        };
        assert_eq!(
            build_state(&raw).buttons,
            BTN_A | BTN_B | BTN_START | BTN_LEFT_SHOULDER | BTN_DPAD_UP
        );
        // Every defined bit at once (0x0800 is undefined/reserved in XUSB).
        let all = RawPadInput {
            south: true,
            east: true,
            north: true,
            west: true,
            select: true,
            start: true,
            mode: true,
            left_thumb: true,
            right_thumb: true,
            left_bumper: true,
            right_bumper: true,
            dpad_up: true,
            dpad_down: true,
            dpad_left: true,
            dpad_right: true,
            ..RawPadInput::default()
        };
        assert_eq!(build_state(&all).buttons, 0xF7FF);
    }

    #[test]
    fn axis_scaling_clamps_and_rounds() {
        // Endpoints: XInput's asymmetric range reaches i16::MIN at -1.0.
        let mk = |v: f32| {
            build_state(&RawPadInput { left_stick_x: v, ..RawPadInput::default() }).thumb_lx
        };
        assert_eq!(mk(-1.0), -32768);
        assert_eq!(mk(1.0), 32767);
        assert_eq!(mk(0.0), 0);
        assert_eq!(mk(0.5), 16384); // round(0.5 * 32767) = round(16383.5)
        assert_eq!(mk(-0.5), -16384);
        assert_eq!(mk(0.25), 8192);
        // Out-of-range input saturates instead of overflowing.
        assert_eq!(mk(2.0), 32767);
        assert_eq!(mk(-2.0), -32768);
        assert_eq!(mk(f32::INFINITY), 32767);
        assert_eq!(mk(f32::NEG_INFINITY), -32768);
        assert_eq!(mk(f32::NAN), 0);
    }

    #[test]
    fn axes_land_on_their_own_fields() {
        let raw = RawPadInput {
            left_stick_x: 1.0,
            left_stick_y: -1.0,
            right_stick_x: 0.5,
            right_stick_y: -0.5,
            ..RawPadInput::default()
        };
        let s = build_state(&raw);
        assert_eq!(s.thumb_lx, 32767);
        assert_eq!(s.thumb_ly, -32768);
        assert_eq!(s.thumb_rx, 16384);
        assert_eq!(s.thumb_ry, -16384);
    }

    #[test]
    fn trigger_scaling_clamps_and_rounds() {
        let mk = |l: f32, r: f32| {
            let s = build_state(&RawPadInput {
                left_trigger: l,
                right_trigger: r,
                ..RawPadInput::default()
            });
            (s.left_trigger, s.right_trigger)
        };
        assert_eq!(mk(0.0, 1.0), (0, 255));
        assert_eq!(mk(0.5, 0.5), (128, 128)); // round(0.5 * 255) = round(127.5)
        assert_eq!(mk(-0.5, 1.5), (0, 255));
        assert_eq!(mk(f32::NAN, f32::NAN), (0, 0));
    }

    #[test]
    fn mock_pad_sink_stores_last_state() {
        let mut sink = MockPadSink::default();
        assert_eq!(sink.last, None);
        let s1 = GamepadState { buttons: BTN_A, ..GamepadState::default() };
        let s2 = GamepadState { buttons: BTN_B, thumb_lx: 12345, ..GamepadState::default() };
        sink.update(&s1).unwrap();
        sink.update(&s2).unwrap();
        assert_eq!(sink.last, Some(s2));
        assert_eq!(sink.updates, 2);
    }

    #[test]
    fn null_pad_sink_counts_and_accepts() {
        let mut sink = NullPadSink::new();
        sink.update(&GamepadState::default()).unwrap();
        sink.update(&GamepadState::default()).unwrap();
        assert_eq!(sink.update_count, 2);
    }

    #[test]
    fn vigem_sink_always_reports_missing_driver() {
        let err = VigemPadSink::new().unwrap_err();
        assert!(
            err.to_string().contains("ViGEmBus 1.22.0"),
            "unexpected message: {err}"
        );
        let mut sink = VigemPadSink;
        let err = sink.update(&GamepadState::default()).unwrap_err();
        assert!(
            err.to_string().contains("ViGEmBus 1.22.0"),
            "unexpected message: {err}"
        );
    }
}
