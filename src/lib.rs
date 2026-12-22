//! ParsRust — open-source Parsec alternative in Rust (remote desktop streaming).
//!
//! Folder structure (see README.md "Projektstruktur"):
//! - `net`   wire protocol (TCP control + UDP video/audio packets, FEC
//!   reassembly) and mDNS discovery
//! - `media` capture sources (scrap/xcap/test pattern), H.264 codecs
//!   (openh264 software + NVENC), audio (WASAPI/Opus/tone), cursor sampling
//! - `app`   host/client modes, host input injection, todo store, selftest
//! - `ui`    client window (video + interactive todo sidebar) and bitmap font
//!
//! Crate-root re-exports below keep the historic flat paths
//! (`crate::protocol`, `parsrust::codec`, ...) working alongside the
//! grouped paths (`crate::net::protocol`, `crate::media::codec`, ...).

pub mod app;
pub mod media;
pub mod net;
pub mod ui;

pub use app::{client, host, input_host, selftest, todo};
pub use media::{audio, capture, clipboard, codec, cursor, gamepad, mic};
pub use net::{crypto, discovery, framepipe, protocol, relay};
pub use ui::{display, launcher, minifont};
