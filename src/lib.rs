//! ParsRust — open-source Parsec alternative in Rust (remote desktop streaming).
//!
//! Module map (see README.md "Projektstruktur"):
//! - `protocol`   wire format: TCP control (JSON lines) + UDP video packets, reassembly
//! - `capture`    screen capture (xcap) + synthetic test pattern, always even dimensions
//! - `codec`      H.264 encode/decode (openh264), encoder rebuilt on resolution change
//! - `host`       host mode: PIN handshake, operator approval, capture->UDP pump
//! - `input_host` applies remote input on the host via enigo (mouse/keyboard/wheel)
//! - `client`     client mode: handshake, UDP receive/decode thread, headless mode
//! - `display`    winit window + softbuffer, right-hand interactive todo sidebar
//! - `minifont`   tiny 3x5 bitmap font for the sidebar (no font-file dependency)
//! - `todo`       interactive todo list store + terminal UI (shared with the sidebar)
//! - `selftest`   codec + fragmentation + UDP-loopback self test

pub mod audio;
pub mod capture;
pub mod client;
pub mod codec;
pub mod discovery;
pub mod display;
pub mod host;
pub mod input_host;
pub mod minifont;
pub mod protocol;
pub mod selftest;
pub mod todo;
