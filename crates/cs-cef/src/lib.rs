//! # cs-cef — the Chromium page engine
//!
//! Implements the [`cs_api::Engine`] / [`cs_api::Tab`] traits on top of the
//! Chromium Embedded Framework in *off-screen rendering* (OSR) mode:
//! Chromium renders each tab into a BGRA buffer and hands it to us in
//! `RenderHandler::on_paint` together with the dirty rectangles; we copy
//! those rectangles into the tab's RGBA [`cs_api::Frame`]. Mouse and
//! keyboard input from the terminal is forwarded through
//! `BrowserHost::send_*_event`.
//!
//! Process model: Chromium spawns renderer/GPU/utility subprocesses by
//! re-executing the current binary with `--type=...`. The binary must call
//! [`run_subprocess_if_needed`] first thing in `main`.
//!
//! Threading: we use CEF's *external message pump*. CEF tells us (from any
//! thread) when it wants `do_message_loop_work` called; the shell's event
//! loop calls [`cs_api::Engine::pump`], so every CEF callback runs on the
//! main thread.

mod app;
mod bridge;
mod cdp;
mod client;
mod dialogs;
mod engine;
mod hints;
mod keys;
mod sandbox;
mod tab;
mod textmode;

pub use engine::{CefEngine, CefOptions};

/// If this process is a Chromium subprocess (renderer, GPU, utility...),
/// run it to completion and return its exit code. Returns `None` in the
/// main (browser) process.
pub fn run_subprocess_if_needed() -> Option<i32> {
    let _ = cef::api_hash(cef::sys::CEF_API_VERSION_LAST, 0);
    let is_subprocess = std::env::args().any(|a| a.starts_with("--type="));
    if !is_subprocess {
        return None;
    }
    let args = cef::args::Args::new();
    let mut app = app::make_app(app::AppConfig::default(), None);
    let code = cef::execute_process(
        Some(args.as_main_args()),
        Some(&mut app),
        std::ptr::null_mut(),
    );
    Some(code.max(0))
}
