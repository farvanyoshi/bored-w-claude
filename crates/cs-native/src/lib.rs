//! # cs-native — cellsurf's own page engine
//!
//! Implements the [`cs_api::Engine`] / [`cs_api::Tab`] contract with the
//! from-scratch stack: `cs-net` fetches, `cs-html` parses into a `cs-dom`
//! document, `cs-css` computes styles, `cs-layout` builds fragments and
//! `cs-paint` rasterizes them with `cs-gfx`/`cs-font`; images are decoded
//! by `cs-codec` on a worker pool. Pages run their JavaScript on our own
//! kelp engine (`js`): one VM per document, a DOM self-hosted in
//! `js/dom.js`, terminal input dispatched as DOM events.

mod anim;
mod cors;
mod csp;
mod css_anim;
mod fetch;
mod fields;
mod forms;
mod frame;
mod geometry;
mod idb;
mod images;
mod js;
mod media;
mod origin;
mod page;
mod selection;
mod stale;
mod storage;
mod tab;
#[cfg(test)]
mod tests;
mod textruns;
mod webfont;

// tests of the memory budget (F9) need heap bytes counted
#[cfg(test)]
#[global_allocator]
static ALLOC: cs_mem::Counting = cs_mem::Counting;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cs_api::{Ask, Engine, Permission, Tab, TabEvent, Viewport, Waker};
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
    pub disable_javascript: bool,
    /// Where `localStorage` is saved, one file per site. None keeps it in
    /// memory only (e.g. `--temp-profile`).
    pub storage_dir: Option<PathBuf>,
    /// Where cookies with an expiry date are kept between runs. None keeps
    /// every cookie in memory only.
    pub cookie_file: Option<PathBuf>,
    /// Latitude and longitude, for the sites the user lets know.
    pub location: Option<(f64, f64)>,
    /// Let `file:` pages read the files of their directory
    /// (`--file-access`).
    pub file_access: bool,
}

/// The cookie file is rewritten at most this often.
const SAVE_COOKIES_EVERY: Duration = Duration::from_secs(1);

pub(crate) struct Shared {
    pub client: Arc<Client>,
    pub fonts: Arc<FontDb>,
    pub waker: Waker,
    pub opts: NativeOptions,
    /// Every site's `localStorage`, shared by the tabs.
    pub storage: Arc<Mutex<storage::Store>>,
    pub asking: Rc<tab::Asking>,
    /// The latest new tabs that pages asked for, and who did: the shell
    /// only passes on the address.
    pub asked: Mutex<Vec<(String, frame::Initiator, Instant)>>,
}

impl Shared {
    /// The page that asked for a new tab with `url`, if one did.
    fn asked_for(&self, url: &str) -> Option<frame::Initiator> {
        let mut asked = cs_net::lock(&self.asked);
        let at = asked.iter().position(|(u, _, _)| u == url)?;
        Some(asked.remove(at).1)
    }
}

/// Work for a decoder thread.
enum Job {
    /// An image, and how many bytes of animation frames it may keep.
    Image(Vec<u8>, usize),
    Font(Vec<u8>),
}

pub(crate) enum Decoded {
    Image(Result<anim::Decoded, String>),
    /// `None`: no font we can read.
    Font(Option<Arc<cs_font::ttf::Font>>),
}

impl Job {
    fn run(self) -> Decoded {
        // a decoder panic on a hostile file fails that file, not the thread
        match self {
            Job::Image(bytes, budget) => {
                let r = std::panic::catch_unwind(|| {
                    anim::decode(&bytes, budget).map_err(|e| format!("{e:?}"))
                });
                Decoded::Image(r.unwrap_or_else(|p| {
                    let why = cs_net::panic_text(p.as_ref());
                    Err(format!("internal error: {why}"))
                }))
            }
            Job::Font(bytes) => {
                let r = std::panic::catch_unwind(|| {
                    let data = cs_font::woff::unpack(bytes)?;
                    cs_font::ttf::Font::parse(data.into(), 0).map(Arc::new)
                });
                Decoded::Font(r.unwrap_or(None))
            }
        }
    }
}

pub(crate) type DecodeResult = (u64, Decoded);

thread_local! {
    /// This thread catches its own panics (a worker).
    static CONTAINED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Will a panic on this thread be caught and turned into an error for one
/// page, request or image? True while the engine handles a page (scripts
/// included) and on the network and decoder threads. A panic hook uses it to tell these from a
/// crash of the browser itself.
pub fn panic_is_contained() -> bool {
    in_js_task()
        || tab::in_page_work()
        || CONTAINED.with(|c| c.get())
        || cs_net::fetch::in_worker()
        || cs_player::in_player()
}

/// Image and font decoding on worker threads (large JPEGs take 100+ ms).
/// They start with the first job: many frames never have one.
pub(crate) struct Decoder {
    threads: usize,
    waker: Waker,
    tx: Mutex<Option<Sender<(u64, Job)>>>,
    results: Arc<Mutex<Vec<DecodeResult>>>,
    next: Mutex<u64>,
}

impl Decoder {
    pub fn new(threads: usize, waker: Waker) -> Decoder {
        Decoder {
            threads: threads.max(1),
            waker,
            tx: Mutex::new(None),
            results: Arc::new(Mutex::new(Vec::new())),
            next: Mutex::new(1),
        }
    }

    fn spawn(&self) -> Sender<(u64, Job)> {
        let (tx, rx) = channel::<(u64, Job)>();
        let rx = Arc::new(Mutex::new(rx));
        for i in 0..self.threads {
            let rx = rx.clone();
            let results = self.results.clone();
            let waker = self.waker.clone();
            std::thread::Builder::new()
                .name(format!("decode-{i}"))
                .spawn(move || {
                    CONTAINED.with(|c| c.set(true));
                    loop {
                        let job = cs_net::lock(&rx).recv();
                        let Ok((id, job)) = job else { break };
                        let r = job.run();
                        cs_net::lock(&results).push((id, r));
                        waker();
                    }
                })
                .expect("spawn decoder");
        }
        tx
    }

    /// `budget`: bytes of animation frames the image may keep.
    pub fn submit(&self, bytes: Vec<u8>, budget: usize) -> u64 {
        self.start(Job::Image(bytes, budget))
    }

    pub fn submit_font(&self, bytes: Vec<u8>) -> u64 {
        self.start(Job::Font(bytes))
    }

    fn start(&self, job: Job) -> u64 {
        let id = {
            let mut n = cs_net::lock(&self.next);
            *n += 1;
            *n
        };
        let mut tx = cs_net::lock(&self.tx);
        let _ = tx.get_or_insert_with(|| self.spawn()).send((id, job));
        id
    }

    pub fn take(&self) -> Vec<DecodeResult> {
        std::mem::take(&mut *cs_net::lock(&self.results))
    }
}

/// The native engine: owns shared resources and drives every tab.
pub struct NativeEngine {
    shared: Rc<Shared>,
    tabs: Vec<Weak<RefCell<tab::TabCore>>>,
    /// `NativeOptions::cookie_file`, unless it could not be read.
    cookie_file: Option<PathBuf>,
    cookies_saved: Instant,
    /// The cookies and storage of private tabs, while there are any.
    private: Weak<Shared>,
    /// What sites may not use: holds for private tabs too.
    refused: Vec<(String, Permission)>,
}

/// Where the hosts are kept that want https only: next to the cookies.
fn https_only_file(cookies: &Path) -> PathBuf {
    cookies.with_file_name("https-only")
}

impl NativeEngine {
    pub fn new(opts: NativeOptions, waker: Waker) -> NativeEngine {
        NativeEngine::with_fonts(opts, waker, Arc::new(FontDb::system()))
    }

    /// An engine using `fonts` instead of the system's (the benchmarks use a
    /// built-in font so their counters do not depend on the machine).
    pub fn with_fonts(opts: NativeOptions, waker: Waker, fonts: Arc<FontDb>) -> NativeEngine {
        let mut client = Client::new();
        if let Some(ua) = &opts.user_agent {
            client.user_agent = ua.clone();
        }
        {
            // `ex` is the font's x-height
            let db = fonts.clone();
            cs_css::values::set_x_height_provider(move |families, weight, italic| {
                let spec = cs_font::FontSpec {
                    families: families.to_vec(),
                    size: 100.0,
                    weight,
                    italic,
                    ..Default::default()
                };
                let page = webfont::styling_fonts();
                page.as_ref().unwrap_or(&db).metrics(&spec).x_height / 100.0
            });
        }
        let storage = Arc::new(Mutex::new(storage::Store::new(opts.storage_dir.clone())));
        let mut cookie_file = opts.cookie_file.clone();
        if let Some(path) = opts.cookie_file.as_deref().map(https_only_file) {
            if let Err(e) = cs_net::lock(&client.hsts).load(&path) {
                eprintln!("https-only hosts: {}: {e}", path.display());
            }
        }
        if let Some(path) = &cookie_file {
            if let Err(e) = cs_net::lock(&client.cookies).load(path) {
                eprintln!("cookies: {}: {e}", path.display());
                // unreadable, not corrupt: leave the file as it is
                if e.kind() != std::io::ErrorKind::InvalidData {
                    cookie_file = None;
                }
            }
        }
        NativeEngine {
            cookie_file,
            cookies_saved: Instant::now(),
            shared: Rc::new(Shared {
                client: Arc::new(client),
                fonts,
                waker,
                asking: Rc::new(tab::Asking {
                    location: opts.location,
                    ..Default::default()
                }),
                opts,
                storage,
                asked: Mutex::default(),
            }),
            tabs: Vec::new(),
            private: Weak::new(),
            refused: Vec::new(),
        }
    }

    /// What private tabs share: like the others', but of its own, and in
    /// memory only.
    fn private_shared(&self) -> Rc<Shared> {
        let normal = &self.shared;
        let mut client = Client::new();
        client.user_agent = normal.client.user_agent.clone();
        let mut opts = normal.opts.clone();
        (opts.storage_dir, opts.cookie_file) = (None, None);
        let asking = tab::Asking {
            location: opts.location,
            ..Default::default()
        };
        (*asking.ask.borrow_mut()).clone_from(&normal.asking.ask.borrow());
        for (origin, what) in &self.refused {
            asking.decide(origin.clone(), *what, Some(false));
        }
        Rc::new(Shared {
            client: Arc::new(client),
            fonts: normal.fonts.clone(),
            waker: normal.waker.clone(),
            storage: Arc::new(Mutex::new(storage::Store::new(None))),
            asking: Rc::new(asking),
            opts,
            asked: Mutex::default(),
        })
    }

    fn tab(&mut self, shared: Rc<Shared>, url: &str, viewport: Viewport) -> Box<dyn Tab> {
        let core = Rc::new(RefCell::new(tab::TabCore::new(shared.clone(), viewport)));
        self.tabs.push(Rc::downgrade(&core));
        let t = NativeTab::new(core);
        if !url.is_empty() {
            t.open(url, shared.asked_for(url));
        }
        Box::new(t)
    }

    /// When the changed cookies are next to be saved.
    fn cookies_due(&self) -> Option<Instant> {
        self.cookie_file.as_ref()?;
        let client = &self.shared.client;
        let changed =
            cs_net::lock(&client.cookies).changed() || cs_net::lock(&client.hsts).changed();
        changed.then(|| self.cookies_saved + SAVE_COOKIES_EVERY)
    }

    fn save_cookies(&mut self) {
        let Some(path) = &self.cookie_file else {
            return;
        };
        let mut jar = cs_net::lock(&self.shared.client.cookies);
        if jar.changed() {
            if let Err(e) = jar.save(path) {
                eprintln!("cookies: can't save {}: {e}", path.display());
            }
            self.cookies_saved = Instant::now();
        }
        drop(jar);
        let mut hsts = cs_net::lock(&self.shared.client.hsts);
        if hsts.changed() {
            let path = https_only_file(path);
            if let Err(e) = hsts.save(&path) {
                eprintln!("https-only hosts: can't save {}: {e}", path.display());
            }
            self.cookies_saved = Instant::now();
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
        Ok(self.tab(self.shared.clone(), url, viewport))
    }

    fn create_private_tab(
        &mut self,
        url: &str,
        viewport: Viewport,
    ) -> Result<Box<dyn Tab>, String> {
        let shared = self.private.upgrade().unwrap_or_else(|| {
            let new = self.private_shared();
            self.private = Rc::downgrade(&new);
            new
        });
        Ok(self.tab(shared, url, viewport))
    }

    fn pump(&mut self) {
        for t in self.live() {
            if let Ok(mut c) = t.try_borrow_mut() {
                c.contained(|c| c.process());
            }
        }
        if self.cookies_due().is_some_and(|at| at <= Instant::now()) {
            self.save_cookies();
        }
    }

    fn set_ask(&mut self, ask: Ask) {
        if let Some(private) = self.private.upgrade() {
            *private.asking.ask.borrow_mut() = Some(ask.clone());
        }
        *self.shared.asking.ask.borrow_mut() = Some(ask);
    }

    fn set_permission(&mut self, origin: &str, what: Permission, allowed: Option<bool>) {
        self.shared.asking.decide(origin.into(), what, allowed);
        self.refused.retain(|(o, w)| o != origin || *w != what);
        if allowed == Some(false) {
            self.refused.push((origin.into(), what));
        }
        if let Some(private) = self.private.upgrade() {
            let refused = allowed.filter(|a| !a);
            private.asking.decide(origin.into(), what, refused);
        }
        for t in self.live() {
            if let Ok(mut c) = t.try_borrow_mut() {
                c.contained(|c| c.permissions_changed());
            }
        }
    }

    fn next_wakeup(&self) -> Option<Instant> {
        self.tabs
            .iter()
            .filter_map(|w| w.upgrade())
            .filter_map(|t| t.try_borrow().ok().and_then(|c| c.next_wakeup()))
            .chain(self.cookies_due())
            .min()
    }

    fn shutdown(&mut self) {
        self.tabs.clear();
        self.save_cookies();
    }
}

impl Drop for NativeEngine {
    fn drop(&mut self) {
        self.save_cookies();
    }
}

/// Load `url` headlessly and return a text dump of its fragment tree
/// (`cellsurf --dump-layout`), for debugging layout.
pub fn dump_layout(
    url: &str,
    viewport: Viewport,
    timeout: std::time::Duration,
) -> Result<String, String> {
    load_settled(
        url,
        viewport,
        timeout,
        std::time::Duration::from_millis(10),
        Arc::new(FontDb::system()),
    )
    .map(|l| l.dump)
}

/// A page loaded to the point of being idle (see [`load_settled`]).
pub struct Loaded {
    /// The text dump of the fragment tree.
    pub dump: String,
    /// The page's JavaScript work counters, if it ran scripts.
    pub js: Option<kelp::Stats>,
    /// Whether the page settled before the timeout. False means the dump
    /// and counters are of a page still busy with work.
    pub settled: bool,
    /// Files that the load saved. Nobody was asked anything, so a page that
    /// is the only thing loaded must leave this empty (`cs-fuzz` checks).
    pub saved: Vec<String>,
}

/// Load `url` headlessly, polling every `nap`, until the page is settled
/// (loaded, styled, laid out and idle) or `timeout` passes. Used by
/// `dump_layout` and by the benchmarks (`cs-bench`), which poll fast so the
/// wait does not show in their timings and bring their own `fonts`.
pub fn load_settled(
    url: &str,
    viewport: Viewport,
    timeout: std::time::Duration,
    nap: std::time::Duration,
    fonts: Arc<FontDb>,
) -> Result<Loaded, String> {
    let waker: Waker = Arc::new(|| {});
    let mut engine = NativeEngine::with_fonts(NativeOptions::default(), waker, fonts);
    let core = Rc::new(RefCell::new(tab::TabCore::new(
        engine.shared.clone(),
        viewport,
    )));
    engine.tabs.push(Rc::downgrade(&core));
    let mut t = NativeTab::new(core.clone());
    t.navigate(url);
    let start = Instant::now();
    let mut saved = Vec::new();
    let settled = loop {
        engine.pump();
        for e in t.poll_events() {
            if let TabEvent::Download(d) = e {
                saved.push(d.url);
            }
        }
        if core.borrow().is_settled() {
            break true;
        }
        if start.elapsed() > timeout {
            break false;
        }
        std::thread::sleep(nap);
    };
    let dump = core.borrow().layout_dump();
    let js = core.borrow().js_stats();
    Ok(Loaded {
        dump,
        js,
        settled,
        saved,
    })
}
