//! # cs-term — everything between a pixel frame and the terminal
//!
//! * [`tty`]: raw mode on `/dev/tty`, window size, signal self-pipe, restore
//!   on exit/panic.
//! * [`input`]: byte stream → keys, SGR mouse reports, paste, focus and
//!   replies to our capability queries.
//! * [`probe`]: asks the terminal what it supports (Kitty graphics? Sixel?
//!   cell size in pixels? SGR-Pixels mouse?) and picks a graphics
//!   [`Protocol`].
//! * [`kitty`], [`sixel`], [`iterm2`], [`blocks`]: the four graphics
//!   encoders; [`tmux`] wraps escapes for tmux passthrough.
//! * [`render`]: splits frames into cell-aligned tiles and re-encodes only
//!   tiles whose pixels changed.
//! * [`textmode`]: the page as characters, without a graphics protocol;
//!   [`color`]: terminals with only 256 or 16 colours.
//! * [`text`]: drawing plain terminal text (URL bar, status line, menus).
//! * [`decode`]: Sixel / OSC 1337 / Kitty decoders and [`decode::VirtualScreen`],
//!   a model terminal used by tests and the end-to-end harness.

pub mod blocks;
pub mod color;
pub mod decode;
pub mod input;
pub mod iterm2;
pub mod kitty;
pub mod mouse;
pub mod probe;
pub mod render;
pub mod scroll;
pub mod sixel;
pub mod text;
pub mod textmode;
pub mod tmux;
pub mod tty;
pub mod width;
mod width_table;

pub use input::{Event, InputParser, Response};
pub use probe::{Caps, Protocol};
pub use render::{RenderConfig, Renderer};
pub use tty::Tty;
