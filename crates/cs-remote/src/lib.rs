//! # cs-remote — the native engine in a process of its own
//!
//! A page that found a mistake in the engine could do whatever the process
//! it runs in may do. So on Linux the engine runs in a second cellsurf that
//! may do next to nothing, and the first one asks the user, shows the
//! picture and fetches what that process may have:
//!
//! ```text
//! shell ⇄ RemoteEngine (engine.rs) ⇄ messages (proto.rs) ⇄ page_process (page.rs) ⇄ NativeEngine
//!              broker.rs           ⇄ requests with file descriptors ⇄ ask.rs ⇄ cs-net, cs-audio, cs-block
//! ```
//!
//! The page process is confined (`jail.rs`) before it hears of any page. Of
//! the user's files it can open the fonts, the certificates and what the
//! engine itself stores; it can't connect, start programs or signal others.
//! What it sends is not trusted: `wire.rs` checks its form, `engine.rs` its
//! meaning, `broker.rs` whether it may have what it asks for.
#![cfg(target_os = "linux")]

mod ask;
mod broker;
mod engine;
mod files;
mod jail;
mod page;
mod proto;
mod sys;
mod wire;

pub use engine::{dump_layout, RemoteEngine};
pub use jail::write_only_below;
pub use page::page_process;

/// The only argument of a page process.
pub const PAGE_PROCESS: &str = "--page-process";

/// How the engine is to run.
#[derive(Clone, Default)]
pub struct Options {
    pub native: cs_native::NativeOptions,
    /// Bytes of heap that pages may take.
    pub memory: usize,
    /// Lock the process up. (Off for `--no-sandbox`.)
    pub confined: bool,
}
