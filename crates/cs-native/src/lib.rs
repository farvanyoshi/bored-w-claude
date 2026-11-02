//! # cs-native — cellsurf's own page engine
//!
//! Implements the [`cs_api::Engine`] / [`cs_api::Tab`] contract with the
//! from-scratch stack: `cs-net` fetches, `cs-html` parses into a `cs-dom`
//! document, `cs-css` computes styles, `cs-layout` builds fragments and
//! `cs-paint` rasterizes them with `cs-gfx`/`cs-font`; images are decoded
//! by `cs-codec` on a worker pool. Pages run their JavaScript on our own
//! kelp engine ([`js`]): one VM per document, a DOM self-hosted in
//! `js/dom.js`, terminal input dispatched as DOM events.

// TODO(handoff): used by module scripts and fetch/XHR once they are wired
// up (see HANDOFF.md, steps B and C); drop this allow then.
#[allow(dead_code)]
mod cors;
mod js;
mod page;
mod tab;
#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use cs_api::{Engine, Tab, Viewport, Waker};
use cs_font::FontDb;
use cs_net::http::Client;

pub use tab::{in_js_task, NativeTab};

/// Options for the native engine.
#[derive(Clone, Debug, Default)]
pub struct NativeOptions {
    /// Where non-displayable responses are saved.
    pub download_dir: PathBuf,
    /// Override the User-Agent (default: cs_net's honest native-engine UA).
    pub user_agent: Option<String>,
    /// Don't run page scripts (`--no-js`).
    // TODO(handoff) step D: `storage_dir: Option<PathBuf>` for
    // localStorage (None = in memory, e.g. --temp-profile).
    pub disable_javascript: bool,
}

pub(crate) struct Shared {
    pub client: Arc<Client>,
    pub fonts: Arc<FontDb>,
    pub waker: Waker,
    pub opts: NativeOptions,
}

pub type DecodeResult = (u64, Result<cs_codec::RgbaImage, String>);

/// Image decoding on worker threads (large JPEGs take 100+ ms).
pub(crate) struct Decoder {
    tx: Mutex<Option<Sender<(u64, Vec<u8>)>>>,
    results: Arc<Mutex<Vec<DecodeResult>>>,
    next: Mutex<u64>,
}

impl Decoder {
    pub fn new(threads: usize, waker: Waker) -> Decoder {
        let (tx, rx) = channel::<(u64, Vec<u8>)>();
        let rx = Arc::new(Mutex::new(rx));
        let results = Arc::new(Mutex::new(Vec::new()));
        for i in 0..threads.max(1) {
            let rx = rx.clone();
            let results = results.clone();
            let waker = waker.clone();
            std::thread::Builder::new()
                .name(format!("decode-{i}"))
                .spawn(move || loop {
                    let job = rx.lock().unwrap().recv();
                    let Ok((id, bytes)) = job else { break };
                    let r = cs_codec::decode_image(&bytes).map_err(|e| format!("{e:?}"));
                    results.lock().unwrap().push((id, r));
                    waker();
                })
                .expect("spawn decoder");
        }
        Decoder {
            tx: Mutex::new(Some(tx)),
            results,
            next: Mutex::new(1),
        }
    }

    pub fn submit(&self, bytes: Vec<u8>) -> u64 {
        let id = {
            let mut n = self.next.lock().unwrap();
            *n += 1;
            *n
        };
        if let Some(tx) = self.tx.lock().unwrap().as_ref() {
            let _ = tx.send((id, bytes));
        }
        id
    }

    pub fn take(&self) -> Vec<DecodeResult> {
        std::mem::take(&mut *self.results.lock().unwrap())
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.tx.lock().unwrap().take();
    }
}

/// The native engine: owns shared resources and drives every tab.
pub struct NativeEngine {
    shared: Arc<Shared>,
    tabs: Vec<Weak<RefCell<tab::TabCore>>>,
}

impl NativeEngine {
    pub fn new(opts: NativeOptions, waker: Waker) -> NativeEngine {
        let mut client = Client::new();
        if let Some(ua) = &opts.user_agent {
            client.user_agent = ua.clone();
        }
        let fonts = Arc::new(FontDb::system());
        NativeEngine {
            shared: Arc::new(Shared {
                client: Arc::new(client),
                fonts,
                waker,
                opts,
            }),
            tabs: Vec::new(),
        }
    }

    fn live(&mut self) -> Vec<Rc<RefCell<tab::TabCore>>> {
        self.tabs.retain(|w| w.strong_count() > 0);
        self.tabs.iter().filter_map(|w| w.upgrade()).collect()
    }
}

impl Engine for NativeEngine {
    fn name(&self) -> &'static str {
        "native"
    }

    fn create_tab(&mut self, url: &str, viewport: Viewport) -> Result<Box<dyn Tab>, String> {
        let core = Rc::new(RefCell::new(tab::TabCore::new(
            self.shared.clone(),
            viewport,
        )));
        self.tabs.push(Rc::downgrade(&core));
        let mut t = NativeTab::new(core);
        if !url.is_empty() {
            t.navigate(url);
        }
        Ok(Box::new(t))
    }

    fn pump(&mut self) {
        for t in self.live() {
            if let Ok(mut c) = t.try_borrow_mut() {
                c.process();
            }
        }
    }

    fn next_wakeup(&self) -> Option<Instant> {
        self.tabs
            .iter()
            .filter_map(|w| w.upgrade())
            .filter_map(|t| t.try_borrow().ok().and_then(|c| c.next_wakeup()))
            .min()
    }

    fn shutdown(&mut self) {
        self.tabs.clear();
    }
}

/// Load `url` headlessly and return a text dump of its fragment tree
/// (`cellsurf --dump-layout`), for debugging layout.
pub fn dump_layout(
    url: &str,
    viewport: Viewport,
    timeout: std::time::Duration,
) -> Result<String, String> {
    let waker: Waker = Arc::new(|| {});
    let mut engine = NativeEngine::new(NativeOptions::default(), waker);
    let core = Rc::new(RefCell::new(tab::TabCore::new(
        engine.shared.clone(),
        viewport,
    )));
    engine.tabs.push(Rc::downgrade(&core));
    let mut t = NativeTab::new(core.clone());
    t.navigate(url);
    let start = Instant::now();
    loop {
        engine.pump();
        let _ = t.poll_events();
        let done = core.borrow().is_settled();
        if done || start.elapsed() > timeout {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let out = core.borrow().layout_dump();
    Ok(out)
}
