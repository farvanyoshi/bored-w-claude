//! # cs-term — everything between a pixel frame and the terminal
//!
//! * [`tty`]: raw mode on `/dev/tty`, window size, signal self-pipe, restore
//!   on exit/panic.
//! * [`input`]: byte stream → keys, SGR mouse reports, paste, focus and
//!   replies to our capability queries.
//! * [`probe`]: asks the terminal what it supports (Sixel? cell size in
//!   pixels? SGR-Pixels mouse?) and picks a graphics [`Protocol`].
//! * [`sixel`], [`iterm2`], [`blocks`]: the three graphics encoders.
//! * [`render`]: splits frames into cell-aligned tiles and re-encodes only
//!   tiles whose pixels changed.
//! * [`text`]: drawing plain terminal text (URL bar, status line, menus).
//! * [`decode`]: Sixel / OSC 1337 decoders used by tests and the test harness.

pub mod blocks;
pub mod decode;
pub mod input;
pub mod iterm2;
pub mod mouse;
pub mod probe;
pub mod render;
pub mod sixel;
pub mod text;
pub mod tty;
pub mod width;

pub use input::{Event, InputParser, Response};
pub use probe::{Caps, Protocol};
pub use render::{RenderConfig, Renderer};
pub use tty::Tty;
