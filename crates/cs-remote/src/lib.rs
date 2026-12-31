//! # cs-remote — the native engine in a process of its own
//!
//! A page that found a mistake in the engine could do whatever the process
//! it runs in may do. So the engine runs in a second cellsurf that may do
//! next to nothing, and the first one asks the user, shows the
//! picture and fetches what that process may have:
//!
//! ```text
//! shell ⇄ RemoteEngine (engine.rs) ⇄ messages (proto.rs) ⇄ page_process (page.rs) ⇄ NativeEngine
//!              broker.rs           ⇄ requests with file descriptors ⇄ ask.rs ⇄ cs-net, cs-audio, cs-block
//! ```
//!
//! The page process is confined (`jail.rs`, on macOS `jail_mac.rs`) before it hears of any page. Of
//! the user's files it can open the fonts, the certificates and what the
//! engine itself stores; it can't connect, start programs or signal others.
//! What it sends is not trusted: `wire.rs` checks its form, `engine.rs` its
//! meaning, `broker.rs` whether it may have what it asks for.
mod ask;
mod broker;
mod engine;
mod files;
#[cfg_attr(target_os = "macos", path = "jail_mac.rs")]
mod jail;
mod page;
mod proto;
mod sys;
mod wire;

pub use engine::{dump_layout, hear, RemoteEngine};
#[cfg(target_os = "linux")]
pub use jail::{can_lock_up_drawing, lock_up_drawing, write_only_below};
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

/// Messages that a page process might send, made with the random numbers of
/// `below` (each less than its argument). For `cs-fuzz`.
#[doc(hidden)]
pub fn chatter(below: &mut dyn FnMut(u64) -> u64) -> Vec<u8> {
    use cs_api::*;
    use proto::FromPage;
    let mut out = Vec::new();
    for _ in 0..1 + below(6) {
        let n = below(1 << 32);
        let tab = 1 + u32::from(below(8) == 0);
        let urls = [
            "https://a.example/",
            "file:///etc/passwd",
            "x:",
            "",
            "FILE:/etc/x",
        ];
        let url = urls[below(5) as usize].to_string();
        let rect = Rect::new(below(9) as i32 - 1, below(8) as i32, below(8) as i32, 1);
        let message = match below(5) {
            0 => FromPage::State {
                tab,
                url,
                title: "t".into(),
                failed: false,
                zoom: f32::from_bits(n as u32),
            },
            1 => FromPage::Frame {
                tab,
                width: 8,
                height: 8,
                rects: vec![rect],
                runs: (below(2) == 0).then(|| vec![TextRun::default()]),
            },
            2 => FromPage::Text(n, Ok(url)),
            _ => {
                let event = match below(7) {
                    0 => TabEvent::UrlChanged(url),
                    1 => TabEvent::StatusText(Some(url)),
                    2 => TabEvent::OpenTab {
                        url,
                        background: true,
                    },
                    3 => TabEvent::HintTargets(vec![HintTarget {
                        rect,
                        kind: HintKind::Link,
                        url: Some(url),
                        text: String::new(),
                    }]),
                    4 => TabEvent::Dialog(DialogRequest {
                        id: n,
                        kind: DialogKind::Files(Pick::Files),
                        message: url,
                        origin: String::new(),
                    }),
                    5 => TabEvent::Progress(n as f32),
                    _ => TabEvent::Copy(url),
                };
                FromPage::Events(tab, vec![event])
            }
        };
        wire::push(&mut out, &message);
        if matches!(message, FromPage::Frame { .. }) {
            out.extend(vec![n as u8; 4 * below(9) as usize]);
        }
    }
    out
}
