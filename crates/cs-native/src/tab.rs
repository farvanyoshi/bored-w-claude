//! A native-engine tab: navigation and history, mouse and keyboard input
//! (hover, links, focus, form editing and submission), find-in-page, hint
//! targets, and frame production. With JavaScript on, input becomes DOM
//! events first and the default actions run only when they aren't
//! prevented; [`scripting`] runs the page's scripts.

mod asking;
mod find;
mod frames;
mod scripting;

pub(crate) use asking::Asking;
pub use scripting::in_js_task;

use std::cell::{Ref, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cs_api::{
    CursorShape, DialogResponse, DownloadInfo, Frame, FrameGuard, HintKind, HintTarget, Key,
    KeyInput, Modifiers, MouseButton, MouseInput, MouseKind, Rect, Tab, TabEvent, TextCells,
    TextRun, Viewport,
};
use cs_css::{ElementState, MediaContext};
use cs_dom::NodeId;
use cs_font::FontDb;
use cs_layout::{Control, FragKind, Fragment, Rect as LRect};
use cs_net::cache::CacheMode;
use cs_net::fetch::{FetchResult, Fetcher};
use cs_net::http::{referrer_for, ErrorKind, Request};
use cs_net::url::Url;
use find::{fold, FindText};
use frames::{show_kid, Found, Frames, Spill};

use crate::csp::Use;
use crate::frame::{Initiator, WinId, TOP};
use crate::js::{mods_bits, Js, FRAME};
use crate::page::{form_body, DocInit, FormType, Look, Page};
use crate::textruns::TextMode;
use crate::{Decoder, Shared};

const NOTCH: f32 = 100.0;
const RELAYOUT_THROTTLE: Duration = Duration::from_millis(150);
const HOVER_RESTYLE_DELAY: Duration = Duration::from_millis(40);

struct HistEntry {
    url: String,
    scroll_y: f32,
    /// The document the entry belongs to (`pushState` and fragment entries
    /// share their document's id, so moving between them doesn't reload).
    doc: u64,
    /// The frame whose navigation made the entry (the page stayed).
    frame: Option<WinId>,
    /// The site of the page that led there; None: the user went.
    by: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
enum NavKind {
    Push,
    #[default]
    Replace,
    History(usize),
}

/// Files a page may be saving at once.
const MAX_DOWNLOADS: usize = 10;

/// How a new document comes about.
#[derive(Default)]
struct Arrival {
    kind: NavKind,
    /// Where to scroll to.
    restore: Option<f32>,
    /// The `Referer` the request went with.
    referrer: Option<String>,
    /// A hard reload: what the page loads isn't taken from the cache either.
    fresh: bool,
    /// For [`HistEntry::by`].
    by: Option<String>,
}

struct PendingNav {
    id: u64,
    url: Url,
    how: Arrival,
    /// The page that asked for it.
    from: Option<Initiator>,
    /// What it posts, to post it again with a sign-in.
    post: Option<(Vec<u8>, String)>,
    /// The name and password in the address the user typed.
    login: Option<(String, String)>,
}

pub(crate) struct TabCore {
    shared: Rc<Shared>,
    fetcher: Rc<Fetcher>,
    decoder: Decoder,
    viewport: Viewport,
    zoom: f32,
    frame: Frame,
    damage: Vec<Rect>,
    events: Vec<TabEvent>,
    history: Vec<HistEntry>,
    index: usize,
    nav: Option<PendingNav>,
    /// Files being fetched for `<a download>`, by request, with their names.
    downloads: HashMap<u64, String>,
    /// How the next navigation uses the HTTP cache.
    nav_cache: CacheMode,
    pub(crate) page: Option<Page>,
    url: String,
    title: String,
    loading: bool,
    last_progress: f32,
    hover: Option<NodeId>,
    hover_link: Option<String>,
    cursor: CursorShape,
    focus: Option<NodeId>,
    editable: bool,
    caret: usize,
    pressed: Option<NodeId>,
    /// Where the left button last went down: keys scroll the scroll
    /// container around it.
    scroll_anchor: Option<NodeId>,
    find_query: String,
    find_matches: Vec<Vec<LRect>>,
    /// All matches, with those in frames, and which one is current.
    find_order: Vec<(f32, Found)>,
    find_index: usize,
    /// The current match, if it is one of the page's own.
    find_current: Option<usize>,
    next_js: u64,
    last_render: Instant,
    /// When the last `scroll` event was fired (at most one per frame).
    last_scroll_event: Instant,
    restyle_at: Option<Instant>,
    closed: bool,
    /// The page's JavaScript (None when off, or after the engine failed).
    js: Option<Js>,
    /// URL of the previous document (`document.referrer`).
    referrer: String,
    /// The focused control's value when it got focus (for `change`).
    focus_value: Option<String>,
    /// Id of the current document (see [`HistEntry::doc`]).
    doc_seq: u64,
    next_dialog: u64,
    /// What the page wants to know from the user.
    questions: Vec<(u64, asking::Question)>,
    /// The page says why the one at its address could not be shown.
    failed: bool,
    /// This tab's id for `storage` events, its `sessionStorage` by origin,
    /// and the last `localStorage` change it has seen.
    tab_id: u64,
    session: Rc<RefCell<HashMap<String, crate::storage::Area>>>,
    storage_seen: u64,
    /// The page on show is the error page of an engine failure
    /// ([`TabCore::page_failed`]); if that fails too, nothing is shown.
    showing_failure: bool,
    /// Engine failures since the last navigation (only the first two are
    /// reported, so a failure that keeps happening can't flood the shell).
    failures: u32,
    /// Time for animated images; tests inject their own.
    pub(crate) clock: Arc<dyn crate::anim::FrameClock>,
    /// Is this the tab being shown? Animated images pause when not.
    active: bool,
    /// The frames in the page, and the one it is in.
    frames: Frames,
    /// Text mode, when on.
    text: Option<TextMode>,
}

thread_local! {
    static IN_TAB: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Is the native engine handling a page on this thread? A panic meanwhile
/// is caught and ends that page only ([`TabCore::contained`]).
pub fn in_page_work() -> bool {
    IN_TAB.with(|c| c.get())
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Test builds only: panic in `phase` when the page's URL asks for it with
/// `?cs-panic=<phase>`, to test that a failure of the engine is contained.
#[cfg(test)]
fn test_panic(url: &str, phase: &str) {
    if url.contains(&format!("cs-panic={phase}")) {
        panic!("test panic in {phase}");
    }
}

fn error_page(url: &str, msg: &str) -> String {
    format!(
        "<!doctype html><title>Can’t open page</title><body style=\"font-family:sans-serif;margin:3em;color:#333;line-height:1.5\">\
         <h1 style=\"font-size:1.5em\">This page couldn’t be loaded</h1><p><code>{}</code></p><p style=\"color:#a00\">{}</p>\
         <p style=\"color:#666\">cellsurf native engine — press <b>r</b> to retry, or <b>E</b> to open the page in Chromium.</p>",
        esc(url),
        esc(msg)
    )
}

fn failure_page(url: &str, msg: &str) -> String {
    format!(
        "<!doctype html><title>Page failed</title><body style=\"font-family:sans-serif;margin:3em;color:#333;line-height:1.5\">\
         <h1 style=\"font-size:1.5em\">The native engine failed on this page</h1><p><code>{}</code></p><p style=\"color:#a00\">{}</p>\
         <p style=\"color:#666\">The page was stopped; other tabs are not affected. Press <b>r</b> to try again, or <b>E</b> to open the page in Chromium.</p>",
        esc(url),
        esc(msg)
    )
}

fn is_text_input_type(t: &str) -> bool {
    matches!(
        t,
        "text"
            | "search"
            | "email"
            | "url"
            | "password"
            | "tel"
            | "number"
            | "date"
            | "time"
            | "datetime-local"
            | "month"
            | "week"
            | "color"
            | "range"
            | ""
    )
}

impl TabCore {
    pub fn new(shared: Rc<Shared>, viewport: Viewport) -> TabCore {
        // many requests can share an HTTP/2 connection; HTTP/1.1 servers
        // are held to six by the client
        TabCore::build(shared, viewport, 24, Frames::default())
    }

    /// The core of a tab or a frame, which makes up to `fetches` requests
    /// at once.
    fn build(shared: Rc<Shared>, viewport: Viewport, fetches: usize, frames: Frames) -> TabCore {
        let fetcher = Rc::new(Fetcher::new(
            shared.client.clone(),
            fetches,
            shared.waker.clone(),
        ));
        let decoder = Decoder::new(2, shared.waker.clone());
        let (tab_id, storage_seen) = {
            let mut s = shared.storage.lock().unwrap_or_else(|e| e.into_inner());
            (s.new_tab(), s.seq())
        };
        TabCore {
            shared,
            fetcher,
            decoder,
            viewport,
            zoom: 1.0,
            frame: Frame::new(viewport.width.max(1), viewport.height.max(1)),
            damage: Vec::new(),
            events: Vec::new(),
            history: Vec::new(),
            index: 0,
            nav: None,
            downloads: HashMap::new(),
            nav_cache: CacheMode::Default,
            page: None,
            url: String::new(),
            title: String::new(),
            loading: false,
            last_progress: -1.0,
            hover: None,
            hover_link: None,
            cursor: CursorShape::Default,
            focus: None,
            editable: false,
            caret: 0,
            pressed: None,
            scroll_anchor: None,
            find_query: String::new(),
            find_matches: Vec::new(),
            find_order: Vec::new(),
            find_index: 0,
            find_current: None,
            next_js: 1,
            last_render: Instant::now() - Duration::from_secs(1),
            last_scroll_event: Instant::now() - Duration::from_secs(1),
            restyle_at: None,
            closed: false,
            js: None,
            referrer: String::new(),
            focus_value: None,
            doc_seq: 0,
            next_dialog: 0,
            questions: Vec::new(),
            failed: false,
            tab_id,
            session: Rc::default(),
            storage_seen,
            showing_failure: false,
            failures: 0,
            clock: Arc::new(crate::anim::SystemClock::new()),
            active: true,
            frames,
            text: None,
        }
    }

    /// The fonts to lay out and measure text with.
    pub(crate) fn fonts(&self) -> Arc<FontDb> {
        match &self.text {
            Some(t) => t.fonts.clone(),
            None => self.shared.fonts.clone(),
        }
    }

    fn javascript_enabled(&self) -> bool {
        !self.shared.opts.disable_javascript
    }

    fn scale(&self) -> f32 {
        (self.viewport.scale * self.zoom).max(0.1)
    }

    /// Viewport size in CSS px.
    fn css_size(&self) -> (f32, f32) {
        if let Some(size) = self.frame_size() {
            return size;
        }
        let s = self.scale();
        (
            self.viewport.width as f32 / s,
            self.viewport.height as f32 / s,
        )
    }

    fn media(&self) -> MediaContext {
        let (w, h) = self.css_size();
        MediaContext {
            width: w,
            height: h,
            dpr: self.scale(),
            dark: false,
        }
    }

    fn element_state(&self) -> ElementState {
        let mut st = ElementState::default();
        let Some(p) = &self.page else { return st };
        let chain = |n: NodeId, set: &mut HashSet<NodeId>| {
            let mut c = Some(n);
            while let Some(x) = c {
                set.insert(x);
                c = p.doc.parent(x);
            }
        };
        if let Some(h) = self.hover {
            chain(h, &mut st.hover);
        }
        if let Some(a) = self.pressed {
            chain(a, &mut st.active);
        }
        let focus = self.focus.filter(|_| self.frames.has_focus);
        st.focus = focus;
        if let Some(f) = focus {
            chain(f, &mut st.focus_within);
        }
        st.target = p.target;
        st
    }

    fn can_back(&self) -> bool {
        self.index > 0
    }

    fn can_forward(&self) -> bool {
        self.index + 1 < self.history.len()
    }

    fn loading_event(&mut self) {
        let ev = TabEvent::LoadingState {
            loading: self.loading,
            can_go_back: self.can_back(),
            can_go_forward: self.can_forward(),
        };
        self.events.push(ev);
    }

    // ------------------------------------------------------------ navigation

    /// Run `f`, one step of handling this tab: parsing, style, layout,
    /// paint, input, navigation. A panic in it (a bug in the engine that
    /// some page reaches) ends the page instead of the browser; see
    /// [`TabCore::page_failed`]. Nested calls leave it to the outermost.
    pub(crate) fn contained<R>(&mut self, f: impl FnOnce(&mut TabCore) -> R) -> Option<R> {
        let outer = IN_TAB.with(|c| c.replace(true));
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self)));
        IN_TAB.with(|c| c.set(outer));
        match r {
            // the memory budget (F9): a step that left the heap over the
            // limit ends the page, and dropping it gives the memory back
            Ok(_)
                if !outer
                    && cs_mem::over_budget()
                    && self.page.is_some()
                    && !self.showing_failure =>
            {
                self.page_failed(cs_mem::OOM);
                None
            }
            Ok(v) => Some(v),
            Err(p) if outer => std::panic::resume_unwind(p),
            Err(p) => {
                self.page_failed(&cs_net::panic_text(p.as_ref()));
                None
            }
        }
    }

    /// The engine failed on the current page. Its state (and its scripts'
    /// state) can't be trusted any more, so the page goes; a plain error
    /// page takes its place, the console and the shell are told, and the
    /// address and history stay, so reloading works as usual.
    fn page_failed(&mut self, what: &str) {
        self.frames_failed();
        self.withdraw(|_| true);
        self.js = None;
        self.nav = None;
        self.page = None;
        self.hover = None;
        self.pressed = None;
        self.scroll_anchor = None;
        self.focus = None;
        self.find_matches.clear();
        if self.hover_link.take().is_some() {
            self.events.push(TabEvent::StatusText(None));
        }
        if self.editable {
            self.editable = false;
            self.events.push(TabEvent::EditableFocus(false));
        }
        self.failures += 1;
        if self.failures <= 2 {
            self.events.push(TabEvent::Console {
                level: cs_api::LogLevel::Error,
                message: format!("The native engine failed on this page and stopped it: {what}"),
                source: String::new(),
                line: 0,
            });
            self.events.push(TabEvent::Crashed(what.to_string()));
        }
        // the error page is plain HTML without scripts or subresources; if
        // even that fails (in rendering, the next `contained` call catches
        // it; in building it, this one does), the tab stays empty until the
        // next navigation
        if !self.showing_failure {
            self.showing_failure = true;
            let url = Url::parse(&self.url)
                .unwrap_or_else(|_| Url::parse("about:blank").expect("about:blank is a valid URL"));
            let html = failure_page(&self.url, what);
            let dpr = self.scale();
            let outer = IN_TAB.with(|c| c.replace(true));
            let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                #[cfg(test)]
                test_panic(&self.url, "error-page");
                Page::new(
                    url.clone(),
                    DocInit::of(&url),
                    &html,
                    &self.fetcher,
                    dpr,
                    false,
                )
            }));
            IN_TAB.with(|c| c.set(outer));
            if let Ok(page) = built {
                self.title = page.title();
                self.page = Some(page);
                self.events.push(TabEvent::TitleChanged(self.title.clone()));
            }
        }
        self.update_loading();
    }

    /// May content of the current page send the user to `url`: a link, a
    /// form, `location`, `window.open`? A web page may not point the
    /// browser at a local file (the user still can, from the address bar),
    /// nor (`top`) fill a tab with a `data:` page of its making, whose
    /// address says nothing about who made it.
    /// A refusal is reported in the console.
    fn page_may_open(&mut self, url: &str, top: bool) -> bool {
        let Some(p) = &self.page else { return true };
        let target = p.base.join(url.trim()).or_else(|_| Url::parse(url.trim()));
        match target {
            Ok(t)
                if (t.scheme == "file" && (p.origin.url.scheme != "file" || p.origin.opaque))
                    || (t.scheme == "data" && top)
                    || (t.scheme == "blob" && !crate::cors::same_origin(&p.origin, &t)) =>
            {
                self.events.push(TabEvent::Console {
                    level: cs_api::LogLevel::Error,
                    message: match t.scheme.as_str() {
                        "data" => "Not allowed to show a data: URL in a whole tab".into(),
                        _ => format!("Not allowed to load local resource: {t}"),
                    },
                    source: String::new(),
                    line: 0,
                });
                false
            }
            _ => true,
        }
    }

    /// A navigation asked for by the page's content (see
    /// [`TabCore::page_may_open`]).
    fn nav_from_page(&mut self, url: &str, post: Option<(Vec<u8>, String)>, kind: NavKind) {
        if self.page_may_open(url, !self.is_framed()) {
            let from = self.initiator();
            self.start_nav(url, post, kind, None, from);
        }
    }

    /// A new tab asked for by the page's content.
    fn open_tab_from_page(&mut self, url: String, background: bool) {
        if self.page_may_open(&url, true) && self.may_open_tab(&url) {
            if let Some(from) = self.initiator() {
                let mut asked = cs_net::lock(&self.shared.asked);
                asked.truncate(15);
                asked.insert(0, (url.clone(), from));
            }
            self.events.push(TabEvent::OpenTab { url, background });
        }
    }

    /// [`HistEntry::by`] for another entry of the same page.
    fn led_here(&self) -> Option<String> {
        self.history.get(self.index).and_then(|e| e.by.clone())
    }

    /// Go to `url`. If the page `from` asks for it, the request tells the
    /// server so, as far as [`referrer_for`] allows; an address the user
    /// typed or picked is nobody's.
    fn start_nav(
        &mut self,
        url: &str,
        post: Option<(Vec<u8>, String)>,
        kind: NavKind,
        restore: Option<f32>,
        from: Option<Initiator>,
    ) {
        let cache = std::mem::take(&mut self.nav_cache);
        let url = url.trim();
        let parsed = match &self.page {
            Some(p) => p.base.join(url).or_else(|_| Url::parse(url)),
            None => Url::parse(url),
        };
        let Ok(mut u) = parsed else {
            self.events
                .push(TabEvent::StatusText(Some(format!("invalid URL: {url}"))));
            return;
        };
        // a name and password in the address are for the server only, and
        // only if the user wrote them (a link's could pass for a site)
        let (user, password) = (
            std::mem::take(&mut u.username),
            std::mem::take(&mut u.password),
        );
        let decode = cs_net::url::percent_decode_str;
        let login = (from.is_none() && !(user.is_empty() && password.is_empty()))
            .then(|| (decode(&user), decode(&password)));
        if let Some(f) = from.as_ref().filter(|f| f.csp.upgrades()) {
            let near = self.is_framed() || f.origin.url.host == u.host;
            if near && !u.is_potentially_trustworthy() {
                cs_net::hsts::to_https(&mut u);
            }
        }
        match u.scheme.as_str() {
            "javascript" => {
                if !self.run_js_url(url) {
                    self.events.push(TabEvent::StatusText(Some("javascript: links need JavaScript, which is off for this page (press E for Chromium)".into())));
                }
                return;
            }
            "mailto" | "tel" | "sms" => {
                self.events.push(TabEvent::StatusText(Some(format!(
                    "can't open {} links",
                    u.scheme
                ))));
                return;
            }
            _ => {}
        }
        // a frame that hasn't loaded yet keeps nothing to go back to
        let kind = match &self.page {
            Some(p) if p.load_fired => kind,
            _ if self.is_framed() && kind == NavKind::Push => NavKind::Replace,
            _ => kind,
        };
        // same-document fragment navigation
        if post.is_none() && kind == NavKind::Push {
            if let Some(p) = &self.page {
                if p.url.without_fragment().to_string() == u.without_fragment().to_string()
                    && u.fragment.is_some()
                {
                    // the entry we leave keeps where the page was, for Back
                    let y = p.scroll_y;
                    if let Some(e) = self.history.get_mut(self.index) {
                        e.scroll_y = y;
                    }
                    self.scroll_to_fragment(&u);
                    self.history.truncate(self.index + 1);
                    self.history.push(HistEntry {
                        url: u.to_string(),
                        scroll_y: 0.0,
                        doc: self.doc_seq,
                        frame: None,
                        by: self.led_here(),
                    });
                    self.index = self.history.len() - 1;
                    self.note_push();
                    self.url = u.to_string();
                    if let Some(p) = self.page.as_mut() {
                        p.set_url(u.clone());
                    }
                    self.note_url();
                    self.events.push(TabEvent::UrlChanged(self.url.clone()));
                    self.loading_event();
                    self.js_task(|js| js.popstate(true));
                    return;
                }
            }
        }
        // remember where we were
        if let (Some(p), Some(e)) = (&self.page, self.history.get_mut(self.index)) {
            e.scroll_y = p.scroll_y;
        }
        if self.is_framed() && self.frame_took(&u, kind, restore, &from) {
            return;
        }
        let mut req = Request::get(u.clone());
        if let Some((body, ctype)) = &post {
            req.method = "POST".into();
            req.headers.set("Content-Type", ctype);
            req.body = body.clone();
        }
        let referrer = from.as_ref().and_then(|f| referrer_for(&f.origin.url, &u));
        if let Some(r) = &referrer {
            req.headers.set("Referer", r);
        }
        // back and forward show what is stored, however old
        req.cache = match kind {
            NavKind::History(_) if cache == CacheMode::Default => CacheMode::ForceCache,
            _ => cache,
        };
        // (going back is as going there was)
        let by = match kind {
            NavKind::History(i) => self.history.get(i).and_then(|e| e.by.clone()),
            _ => from.as_ref().map(|f| f.origin.first_party.clone()),
        };
        if self.is_framed() {
            self.frame_request(&mut req, from.as_ref());
        } else {
            req.first_party = by.clone();
            req.navigation = true;
        }
        self.fetcher.bypass_cache(false);
        let id = self.fetcher.submit(req);
        self.nav = Some(PendingNav {
            id,
            url: u.clone(),
            how: Arrival {
                kind,
                restore,
                referrer,
                fresh: cache == CacheMode::Reload,
                by,
            },
            from,
            post,
            login,
        });
        self.url = u.to_string();
        self.loading = true;
        self.events.push(TabEvent::UrlChanged(self.url.clone()));
        self.loading_event();
        self.events.push(TabEvent::Progress(0.05));
    }

    fn scroll_to_fragment(&mut self, u: &Url) {
        let (vw, vh) = self.css_size();
        let Some(p) = self.page.as_mut() else { return };
        let frag = u.fragment.clone().unwrap_or_default();
        p.target = p.anchor(&frag);
        if frag.is_empty() || frag.eq_ignore_ascii_case("top") {
            p.scroll_y = 0.0;
        } else if let Some(r) = p.target.and_then(|n| p.element_rect(n)) {
            p.scroll_y = r.y;
        }
        p.clamp_scroll(vw, vh);
        p.style_dirty = true;
        p.paint_dirty = true;
    }

    /// Save a response in the download directory, as `name` if the page
    /// gave one; returns the path.
    fn save(&mut self, r: &cs_net::http::Response, name: &str) -> std::io::Result<String> {
        use cs_net::download;
        let dir = &self.shared.opts.download_dir;
        let saved = if name.is_empty() {
            download::save(dir, &download::name_for(r), &r.body)
        } else {
            download::save(dir, name, &r.body)
        };
        let saved = saved.map(|p| p.display().to_string());
        let size = r.body.len() as i64;
        self.events.push(TabEvent::Download(DownloadInfo {
            id: 1,
            url: r.url.to_string(),
            path: saved.as_deref().unwrap_or_default().to_string(),
            received: size,
            total: size,
            complete: saved.is_ok(),
            canceled: saved.is_err(),
        }));
        saved
    }

    /// Save a response the engine doesn't show; the page that says so.
    fn download(&mut self, r: &cs_net::http::Response) -> String {
        let url = esc(&r.url.to_string());
        let text = match self.save(r, "") {
            Ok(path) => format!(
                "Saved <code>{url}</code> ({} bytes, {}) to <code>{}</code>.",
                r.body.len(),
                esc(&r.mime()),
                esc(&path)
            ),
            Err(e) => format!("Could not save <code>{url}</code>: {}", esc(&e.to_string())),
        };
        format!("<!doctype html><title>Download</title><body style=\"font-family:sans-serif;margin:3em\"><p>{text}</p>")
    }

    fn finish_nav(&mut self, (_, res): FetchResult) {
        let Some(mut nav) = self.nav.take() else {
            return;
        };
        let framed = self.is_framed();
        let mut sign_in = None;
        let mut failed = false;
        let (final_url, html, init) = match res {
            Ok(r) => {
                if framed {
                    if let Err(why) = self.frame_shows(&r) {
                        return self.refuse(&r.url, &why, nav.how.kind);
                    }
                } else {
                    sign_in = match self.challenged(&r, &mut nav) {
                        Ok(s) => s,
                        Err(()) => return,
                    };
                }
                let mut init = self.init_for(&r.url, nav.from.as_ref(), Some(&r));
                let mime = r.mime();
                init.standards = mime == "application/xhtml+xml";
                let url = r.url.clone();
                let shown = mime.is_empty()
                    || mime == "text/html"
                    || mime == "application/xhtml+xml"
                    || mime.starts_with("image/")
                    || mime.starts_with("text/")
                    || mime.ends_with("json")
                    || mime.ends_with("javascript")
                    || mime.ends_with("xml");
                let file = !shown || cs_net::download::is_attachment(&r);
                if file && framed {
                    // the page stays as it is
                    if self.may_download() {
                        let _ = self.save(&r, "");
                    }
                    if self.page.is_none() {
                        self.refuse(&r.url, "The address is a file to save.", nav.how.kind);
                    }
                    return;
                }
                let html = if file {
                    self.download(&r)
                } else if mime.is_empty() || mime == "text/html" || mime == "application/xhtml+xml"
                {
                    r.text()
                } else if mime.starts_with("image/") {
                    format!("<!doctype html><title>{}</title><body style=\"margin:0;background:#1e1e1e;text-align:center\"><img src=\"{}\" style=\"max-width:100%\">", esc(&url.file_name()), esc(&url.to_string()))
                } else if mime.starts_with("text/")
                    || mime.ends_with("json")
                    || mime.ends_with("javascript")
                    || mime.ends_with("xml")
                {
                    format!("<!doctype html><pre style=\"white-space:pre-wrap;word-wrap:break-word;margin:8px\">{}</pre>", esc(&r.text()))
                } else {
                    self.download(&r)
                };
                (url, html, init)
            }
            Err(e) => {
                let cert = match e.kind {
                    ErrorKind::Certificate(b) => Some(asking::cert_problem(b)),
                    _ => None,
                };
                let why = cert.map_or(e.message.as_str(), |c| c.summary());
                if framed {
                    return self.refuse(&nav.url, why, nav.how.kind);
                }
                failed = true;
                self.events.push(TabEvent::LoadError {
                    url: nav.url.to_string(),
                    code: -2,
                    text: why.to_string(),
                });
                (
                    nav.url.clone(),
                    match cert {
                        Some(c) => format!(
                            "<!doctype html><title>Not safe</title><body style=\"font-family:sans-serif;margin:3em;color:#333;line-height:1.5\">{}",
                            c.page(&esc(nav.url.origin().trim_start_matches("https://")))
                        ),
                        None => error_page(&nav.url.to_string(), why),
                    },
                    DocInit::of(&nav.url),
                )
            }
        };
        self.commit(final_url, &html, init, nav.how);
        self.failed = failed;
        if let Some((s, again)) = sign_in {
            self.ask_sign_in(s, again);
        }
    }

    /// Show the document `html` that is now at `final_url`.
    fn commit(&mut self, final_url: Url, html: &str, init: DocInit, how: Arrival) {
        let dpr = self.scale();
        self.withdraw(|_| true);
        self.failed = false;
        // what the last request of a redirect chain carried
        self.referrer = how
            .referrer
            .and_then(|r| Url::parse(&r).ok())
            .and_then(|r| referrer_for(&r, &final_url))
            .unwrap_or_default();
        // the new document hears only about storage changes from now on
        self.storage_seen = self
            .shared
            .storage
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .seq();
        self.frames_leave(&final_url, &init);
        // a fresh VM per document
        self.js = None;
        if self.runs_scripts(html, init.sandbox) {
            self.start_js();
        }
        let scripting = self.js.is_some();
        #[cfg(test)]
        test_panic(&final_url.to_string(), "parse");
        self.fetcher.bypass_cache(how.fresh);
        let mut page = Page::new(final_url.clone(), init, html, &self.fetcher, dpr, scripting);
        self.doc_seq += 1;
        let entry = HistEntry {
            url: final_url.to_string(),
            scroll_y: 0.0,
            doc: self.doc_seq,
            frame: None,
            by: how.by,
        };
        match how.kind {
            NavKind::Push => {
                if !self.history.is_empty() {
                    self.history.truncate(self.index + 1);
                }
                self.history.push(entry);
                self.index = self.history.len() - 1;
                self.note_push();
            }
            NavKind::Replace => {
                if self.history.is_empty() {
                    self.history.push(entry);
                    self.index = 0;
                } else {
                    self.history[self.index] = entry;
                }
            }
            NavKind::History(i) => {
                self.index = i.min(self.history.len().saturating_sub(1));
                if let Some(e) = self.history.get_mut(self.index) {
                    e.url = final_url.to_string();
                    e.doc = self.doc_seq;
                }
            }
        }
        page.restore_scroll = how.restore;
        if let Some(f) = &final_url.fragment {
            page.target = page.anchor(f);
        }
        self.title = page.title();
        self.page = Some(page);
        self.showing_failure = false;
        self.failures = 0;
        self.focus_value = None;
        self.hover = None;
        self.pressed = None;
        self.scroll_anchor = None;
        self.restyle_at = None;
        if self.focus.take().is_some() && self.editable {
            self.editable = false;
            self.events.push(TabEvent::EditableFocus(false));
        }
        if self.hover_link.take().is_some() {
            self.events.push(TabEvent::StatusText(None));
        }
        self.find_matches.clear();
        self.find_order.clear();
        self.find_query.clear();
        self.url = final_url.to_string();
        self.events.push(TabEvent::UrlChanged(self.url.clone()));
        let t = if self.title.is_empty() {
            self.url.clone()
        } else {
            self.title.clone()
        };
        self.events.push(TabEvent::TitleChanged(t));
        self.loading_event();
        self.events.push(TabEvent::Progress(0.3));
    }

    /// Give the page a VM.
    fn start_js(&mut self) {
        match Js::new(self.shared.client.clone(), self.shared.waker.clone()) {
            Ok(js) => self.js = Some(js),
            Err(e) => self.log(
                cs_api::LogLevel::Error,
                format!("JavaScript failed to start: {e}"),
            ),
        }
    }

    // ------------------------------------------------------------ the loop

    pub fn process(&mut self) {
        if self.closed {
            return;
        }
        if self.frames.win == TOP {
            let mut t = self.frames.tree.borrow_mut();
            t.turn = Instant::now();
            t.history_len = self.history.len();
        }
        self.read_mail();
        let mut warnings = Vec::new();
        for r in self.fetcher.take_results() {
            if self.nav.as_ref().map(|n| n.id) == Some(r.0) {
                self.finish_nav(r);
            } else if let Some(name) = self.downloads.remove(&r.0) {
                match r.1 {
                    Ok(resp) => {
                        let text = match self.save(&resp, &name) {
                            Ok(path) => format!("saved {path}"),
                            Err(e) => format!("download failed: {e}"),
                        };
                        self.events.push(TabEvent::StatusText(Some(text)));
                    }
                    Err(e) => self.events.push(TabEvent::StatusText(Some(format!(
                        "download failed: {}",
                        e.message
                    )))),
                }
            } else if let Some(p) = self.page.as_mut() {
                warnings.extend(p.on_fetch(r, &self.fetcher, &self.decoder));
            }
        }
        for (id, res) in self.decoder.take() {
            if let Some(p) = self.page.as_mut() {
                warnings.extend(p.on_decoded(id, res, &self.fetcher));
            }
        }
        if let Some(p) = self.page.as_mut() {
            warnings.append(&mut p.blocked);
        }
        for message in warnings {
            self.events.push(TabEvent::Console {
                level: cs_api::LogLevel::Warn,
                message,
                source: String::new(),
                line: 0,
            });
        }
        self.pump_images();
        self.pump_fonts();
        self.pump_scripts();
        self.pump_requests();
        self.pump_storage();
        self.pump_timers();
        if let Some(t) = self.restyle_at {
            if Instant::now() >= t {
                self.restyle_at = None;
                if let Some(p) = self.page.as_mut() {
                    p.style_dirty = true;
                }
            }
        }
        self.pump_frames();
        self.withdraw_lost();
        self.tick_anims();
        self.render();
        self.record_steps();
        if let Some(p) = self.page.as_mut() {
            p.load_fonts(&self.fetcher);
        }
        self.notice_scroll();
        self.update_loading();
    }

    pub fn next_wakeup(&self) -> Option<Instant> {
        let mut t = self.frames_wakeup();
        let Some(p) = self.page.as_ref() else {
            return t;
        };
        if let Some(at) = self.restyle_at {
            t = Some(t.map_or(at, |x| x.min(at)));
        }
        if self.is_hidden() {
            // not laid out, but its scripts run
            let j = self.js_wakeup();
            return t.into_iter().chain(j).min();
        }
        if p.rendered && (p.needs_layout() || p.needs_style()) {
            let at = self.last_render + RELAYOUT_THROTTLE;
            t = Some(t.map_or(at, |x| x.min(at)));
        }
        if !p.rendered {
            let at = Instant::now() + Duration::from_millis(50);
            t = Some(t.map_or(at, |x| x.min(at)));
        }
        // elements that scrolled get their `scroll` events at once
        if !p.scrolled_elements.is_empty() {
            t = Some(Instant::now());
        }
        // moved since scripts were last told: a `scroll` event is due
        if self.scroll_moved() {
            let at = self.last_scroll_event + FRAME;
            t = Some(t.map_or(at, |x| x.min(at)));
        }
        if let Some(j) = self.js_wakeup() {
            t = Some(t.map_or(j, |x| x.min(j)));
        }
        // the next frame of a visible animated image
        if let Some(due) = p.anim_next_due() {
            let wait = Duration::from_millis(due.saturating_sub(self.clock.now_ms()));
            let at = Instant::now() + wait;
            t = Some(t.map_or(at, |x| x.min(at)));
        }
        // localStorage waiting to be saved
        let flush = self
            .shared
            .storage
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .flush_due();
        if let Some(f) = flush {
            t = Some(t.map_or(f, |x| x.min(f)));
        }
        t
    }

    /// Advance animated images to the clock's time (see [`crate::anim`]).
    fn tick_anims(&mut self) {
        let (vw, vh) = self.css_size();
        let now = self.clock.now_ms();
        let active = self.active;
        if let Some(p) = self.page.as_mut() {
            p.anim_tick(now, active, vw, vh);
        }
    }

    fn update_loading(&mut self) {
        let page_loading = self
            .page
            .as_ref()
            .map(|p| p.loading() || !p.rendered)
            .unwrap_or(false)
            || self.frames_loading();
        let loading = self.nav.is_some() || page_loading;
        if let Some(p) = &self.page {
            if self.nav.is_none() {
                let prog = 0.3 + 0.7 * p.progress();
                if (prog - self.last_progress).abs() >= 0.05
                    || (prog >= 1.0 && self.last_progress < 1.0)
                {
                    self.last_progress = prog;
                    self.events.push(TabEvent::Progress(prog));
                }
            }
        }
        if loading != self.loading {
            self.loading = loading;
            self.loading_event();
        }
    }

    fn render(&mut self) {
        let ready = !self.is_hidden() && self.lay_out();
        if ready && self.pump_observers() {
            self.lay_out();
        }
        self.sync_frames();
        self.pump_kids();
        // (the page around a frame paints it)
        if ready && !self.is_framed() {
            self.paint();
        }
    }

    /// Bring style and layout up to date; false when the page can't be
    /// painted yet or this has to wait.
    fn lay_out(&mut self) -> bool {
        let Some(p) = self.page.as_ref() else {
            return false;
        };
        #[cfg(test)]
        {
            if !self.showing_failure {
                test_panic(&self.url, "render");
            }
            test_panic(&self.url, "always");
        }
        if !p.rendered && p.render_blocked() {
            return false;
        }
        let needs_layout = p.needs_layout() || p.needs_style();
        if p.rendered
            && needs_layout
            && p.loading()
            && self.last_render.elapsed() < RELAYOUT_THROTTLE
            && !p.paint_dirty
        {
            return false;
        }
        let state = self.element_state();
        let media = self.media();
        let (vw, vh) = self.css_size();
        let scale = self.scale();
        let fonts = self.fonts();
        let throttled = p.rendered
            && needs_layout
            && p.loading()
            && self.last_render.elapsed() < RELAYOUT_THROTTLE;
        let text_cell = self.text.as_ref().map(|t| t.cells.width as f32 / scale);
        let page = self.page.as_mut().unwrap();
        page.text_cell = text_cell;
        let timing = std::env::var_os("CELLSURF_TIMING").is_some();
        if !throttled {
            if page.needs_style() {
                let t = Instant::now();
                page.restyle(&state, &media, &self.fetcher);
                if timing {
                    eprintln!(
                        "[native] restyle {:?} ({} nodes)",
                        t.elapsed(),
                        page.doc.nodes.len()
                    );
                }
            }
            if page.needs_layout() {
                let t = Instant::now();
                page.relayout_settled(&state, &media, &self.fetcher, &fonts, vw, vh);
                if timing {
                    eprintln!("[native] layout {:?}", t.elapsed());
                }
                self.last_render = Instant::now();
            }
        }
        if !page.rendered && page.styles.is_some() {
            page.rendered = true;
            if let Some(y) = page.restore_scroll.take() {
                page.scroll_y = y;
            } else if let Some(r) = page.target.and_then(|n| page.element_rect(n)) {
                page.scroll_y = r.y;
            }
            page.clamp_scroll(vw, vh);
            page.paint_dirty = true;
        }
        true
    }

    fn paint(&mut self) {
        let kids = self.kids_need_paint();
        let Some(mut page) = self.page.take_if(|p| p.rendered && (p.paint_dirty || kids)) else {
            return;
        };
        let (w, h) = (self.viewport.width.max(1), self.viewport.height.max(1));
        let mut frame = std::mem::replace(&mut self.frame, Frame::new(1, 1));
        if frame.width != w || frame.height != h {
            frame = Frame::new(w, h);
        }
        let t = Instant::now();
        let frames =
            |n: NodeId,
             s: f32,
             d: &mut dyn FnMut(&cs_layout::LayoutResult, &cs_paint::PaintOptions)| {
                show_kid(&self.frames.kids, n, s, d)
            };
        let runs = page.paint(
            &mut frame,
            &self.fonts(),
            self.scale(),
            &self.look(&frames),
            self.text.as_ref().map(|t| t.cells),
        );
        if std::env::var_os("CELLSURF_TIMING").is_some() {
            eprintln!("[native] paint {:?}", t.elapsed());
        }
        self.page = Some(page);
        self.kids_painted();
        if let Some(t) = self.text.as_mut() {
            t.runs = Arc::new(runs);
        }
        self.damage = vec![frame.bounds()];
        self.frame = frame;
    }

    fn mark_paint(&mut self) {
        if let Some(p) = self.page.as_mut() {
            p.paint_dirty = true;
        }
    }

    // ------------------------------------------------------------ queries

    fn doc_point(&self, x: f32, y: f32) -> (f32, f32) {
        let s = self.scale();
        let (sx, sy) = self
            .page
            .as_ref()
            .map(|p| (p.scroll_x, p.scroll_y))
            .unwrap_or((0.0, 0.0));
        (x / s + sx, y / s + sy)
    }

    fn hit(&self, x: f32, y: f32) -> Option<NodeId> {
        let p = self.page.as_ref()?;
        let (dx, dy) = self.doc_point(x, y);
        p.layout.hit_test(dx, dy, p.scroll_y)
    }

    /// The node a pointer event is for: the root element where the page has
    /// no box (below a short body, or outside the window during a drag).
    fn pointer_node(&self, ev: &MouseInput) -> Option<NodeId> {
        self.hit(ev.x, ev.y)
            .or_else(|| self.page.as_ref()?.doc.document_element())
    }

    fn link_for(&self, n: NodeId) -> Option<String> {
        let p = self.page.as_ref()?;
        let mut c = Some(n);
        while let Some(x) = c {
            if p.doc.is(x, "a") || p.doc.is(x, "area") {
                if let Some(h) = p.doc.attr(x, "href") {
                    let h = h.trim();
                    return Some(
                        p.base
                            .join(h)
                            .map(|u| u.to_string())
                            .unwrap_or_else(|_| h.to_string()),
                    );
                }
            }
            c = p.doc.parent(x);
        }
        None
    }

    fn link_element(&self, n: NodeId) -> Option<NodeId> {
        let p = self.page.as_ref()?;
        let mut c = Some(n);
        while let Some(x) = c {
            if (p.doc.is(x, "a") || p.doc.is(x, "area")) && p.doc.attr(x, "href").is_some() {
                return Some(x);
            }
            c = p.doc.parent(x);
        }
        None
    }

    fn input_type(&self, n: NodeId) -> String {
        self.page
            .as_ref()
            .and_then(|p| p.doc.attr(n, "type"))
            .unwrap_or("text")
            .to_ascii_lowercase()
    }

    fn is_text_control(&self, n: NodeId) -> bool {
        let Some(p) = self.page.as_ref() else {
            return false;
        };
        if p.doc.attr(n, "disabled").is_some() || p.doc.attr(n, "readonly").is_some() {
            return false;
        }
        p.doc.is(n, "textarea") || (p.doc.is(n, "input") && is_text_input_type(&self.input_type(n)))
    }

    fn is_focusable(&self, n: NodeId) -> bool {
        let Some(p) = self.page.as_ref() else {
            return false;
        };
        let d = &p.doc;
        // tabindex="-1" elements are focusable by script but not by Tab/click
        if d.attr(n, "tabindex")
            .and_then(|t| t.trim().parse::<i32>().ok())
            .is_some_and(|v| v < 0)
            && !matches!(
                d.tag(n),
                Some("input" | "textarea" | "select" | "button" | "a")
            )
        {
            return false;
        }
        crate::page::is_focusable(d, n)
    }

    fn focusable_ancestor(&self, n: NodeId) -> Option<NodeId> {
        let p = self.page.as_ref()?;
        let mut c = Some(n);
        while let Some(x) = c {
            if self.is_focusable(x) {
                return Some(x);
            }
            c = p.doc.parent(x);
        }
        None
    }

    fn value_of(&self, n: NodeId) -> String {
        self.page
            .as_ref()
            .map(|p| crate::page::value_of(&p.doc, n))
            .unwrap_or_default()
    }

    fn checked_of(&self, n: NodeId) -> bool {
        self.page
            .as_ref()
            .map(|p| crate::page::checked_of(&p.doc, n))
            .unwrap_or(false)
    }

    fn cursor_for(&self, hit: Option<NodeId>) -> CursorShape {
        let Some(n) = hit else {
            return CursorShape::Default;
        };
        let Some(p) = self.page.as_ref() else {
            return CursorShape::Default;
        };
        let cur = p
            .styles
            .as_ref()
            .and_then(|s| s.get(n))
            .map(|s| s.cursor.clone())
            .unwrap_or_default();
        match cur.as_str() {
            "pointer" => CursorShape::Pointer,
            "text" | "vertical-text" => CursorShape::Text,
            "move" | "all-scroll" => CursorShape::Move,
            "wait" => CursorShape::Wait,
            "progress" => CursorShape::Progress,
            "help" => CursorShape::Help,
            "not-allowed" | "no-drop" => CursorShape::NotAllowed,
            "crosshair" | "cell" => CursorShape::Crosshair,
            "grab" => CursorShape::Grab,
            "grabbing" => CursorShape::Grabbing,
            "zoom-in" => CursorShape::ZoomIn,
            "zoom-out" => CursorShape::ZoomOut,
            "ew-resize" | "col-resize" | "e-resize" | "w-resize" => CursorShape::ResizeEW,
            "ns-resize" | "row-resize" | "n-resize" | "s-resize" => CursorShape::ResizeNS,
            "nesw-resize" | "ne-resize" | "sw-resize" => CursorShape::ResizeNESW,
            "nwse-resize" | "nw-resize" | "se-resize" => CursorShape::ResizeNWSE,
            "default" => CursorShape::Default,
            "none" => CursorShape::None,
            _ => {
                if self.link_element(n).is_some() {
                    CursorShape::Pointer
                } else if self.is_text_control(n) {
                    CursorShape::Text
                } else {
                    CursorShape::Default
                }
            }
        }
    }

    // ------------------------------------------------------------ input

    fn set_hover(&mut self, hit: Option<NodeId>) {
        if hit == self.hover {
            return;
        }
        self.hover = hit;
        let link = hit.and_then(|n| self.link_for(n));
        if link != self.hover_link {
            self.hover_link = link.clone();
            self.events.push(TabEvent::StatusText(link));
        }
        let c = self.cursor_for(hit);
        if c != self.cursor {
            self.cursor = c;
            self.events.push(TabEvent::Cursor(c));
        }
        if self
            .page
            .as_ref()
            .map(|p| p.has_hover_rules)
            .unwrap_or(false)
        {
            self.restyle_at = Some(Instant::now() + HOVER_RESTYLE_DELAY);
        }
    }

    fn set_focus(&mut self, n: Option<NodeId>) {
        if n == self.focus {
            return;
        }
        let old = self.focus;
        let moved = (old, n);
        let changed = match (old, self.focus_value.take()) {
            (Some(o), Some(v)) => self.is_text_control(o) && v != self.value_of(o),
            _ => false,
        };
        self.focus = n;
        self.focus_value = n.map(|f| self.value_of(f));
        let editable = n.map(|n| self.is_text_control(n)).unwrap_or(false);
        if let Some(f) = n {
            self.caret = self.value_of(f).len();
        }
        if editable != self.editable {
            self.editable = editable;
            self.events.push(TabEvent::EditableFocus(editable));
        }
        if let Some(p) = self.page.as_mut() {
            p.style_dirty = true;
            p.paint_dirty = true;
        }
        if self.js_on() {
            self.js_task(|js| {
                if let Some(o) = old {
                    if changed {
                        js.simple(Some(o), "change", true, false);
                    }
                    js.focus_event(o, "blur", n);
                    js.focus_event(o, "focusout", n);
                }
                if let Some(f) = n {
                    js.focus_event(f, "focus", old);
                    js.focus_event(f, "focusin", old);
                }
            });
        }
        self.focus_moved(moved.0, moved.1);
    }

    /// Submit a form: with JavaScript the `submit` event comes first and
    /// may cancel it.
    fn request_submit(&mut self, form: Option<NodeId>, submitter: Option<NodeId>) {
        let Some(f) = form else { return };
        if self.js_on() {
            // dom.js fires `submit` and, unless prevented, queues the submission
            self.js_task(|js| js.submit(f, submitter));
        } else {
            self.submit_form(Some(f), submitter);
        }
    }

    /// The pointer as a DOM event in CSS px.
    fn mouse_js(&mut self, ev: &MouseInput) {
        let s = self.scale();
        let (cx, cy) = (ev.x / s, ev.y / s);
        let mods = mods_bits(&ev.mods);
        // DOM `buttons`: 1 left, 2 right, 4 middle
        let buttons = ((ev.buttons & 1) | ((ev.buttons & 2) << 1) | ((ev.buttons & 4) >> 1)) as i32;
        let dom_button = |b: MouseButton| match b {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
            MouseButton::Back => 3,
            MouseButton::Forward => 4,
        };
        match ev.kind {
            MouseKind::Move | MouseKind::Leave => {
                let h = if ev.kind == MouseKind::Leave {
                    None
                } else {
                    self.pointer_node(ev)
                };
                let old_t = self.event_target(self.hover);
                let new_t = self.event_target(h);
                self.set_hover(h);
                let hover_types = [
                    "mouseover",
                    "mouseout",
                    "mouseenter",
                    "mouseleave",
                    "pointerover",
                    "pointerout",
                    "pointerenter",
                    "pointerleave",
                ];
                if old_t != new_t && hover_types.iter().any(|t| self.js_wants(t)) {
                    self.js_task(|js| js.hover(old_t, new_t, cx, cy, mods));
                }
                if let Some(t) = new_t {
                    if ev.kind == MouseKind::Move
                        && (self.js_wants("mousemove") || self.js_wants("pointermove"))
                    {
                        self.js_task(|js| {
                            js.mouse(t, "mousemove", cx, cy, 0, buttons, mods, 0, None)
                        });
                    }
                }
            }
            MouseKind::Down(b) => {
                if b == MouseButton::Back || b == MouseButton::Forward {
                    self.go(if b == MouseButton::Back { -1 } else { 1 });
                    return;
                }
                let h = self.pointer_node(ev);
                let t = self.event_target(h);
                let detail = ev.click_count.max(1) as i32;
                let ok = match t {
                    Some(t) => self
                        .js_task(|js| {
                            js.mouse(
                                t,
                                "mousedown",
                                cx,
                                cy,
                                dom_button(b),
                                buttons,
                                mods,
                                detail,
                                None,
                            )
                        })
                        .unwrap_or(true),
                    None => true,
                };
                if b == MouseButton::Left {
                    self.pressed = h;
                    self.scroll_anchor = h;
                    if ok {
                        let f = h.and_then(|n| self.focusable_ancestor(n));
                        self.set_focus(f);
                        if let (Some(f), true) = (f, self.editable) {
                            self.place_caret(f, ev.x);
                        }
                    }
                }
            }
            MouseKind::Up(b) => {
                if b == MouseButton::Back || b == MouseButton::Forward {
                    return;
                }
                let h = self.pointer_node(ev);
                let t = self.event_target(h);
                let detail = ev.click_count.max(1) as i32;
                if let Some(t) = t {
                    self.js_task(|js| {
                        js.mouse(
                            t,
                            "mouseup",
                            cx,
                            cy,
                            dom_button(b),
                            buttons,
                            mods,
                            detail,
                            None,
                        )
                    });
                }
                match b {
                    MouseButton::Left => {
                        let pressed = self.pressed.take();
                        if let (Some(h), Some(p), Some(t)) = (h, pressed, t) {
                            let same = h == p
                                || self.link_element(h).is_some()
                                    && self.link_element(h) == self.link_element(p)
                                || self.focusable_ancestor(h) == self.focusable_ancestor(p);
                            if same {
                                // the click hook also runs the default action
                                self.js_task(|js| {
                                    js.mouse(t, "click", cx, cy, 0, buttons, mods, detail, None)
                                });
                                if ev.click_count == 2 {
                                    self.js_task(|js| {
                                        js.mouse(t, "dblclick", cx, cy, 0, buttons, mods, 2, None)
                                    });
                                }
                            }
                        }
                        if let Some(p) = self.page.as_mut() {
                            if p.has_hover_rules {
                                p.style_dirty = true;
                            }
                        }
                    }
                    MouseButton::Middle => {
                        if let Some(t) = t {
                            let ok = self
                                .js_task(|js| {
                                    js.mouse(t, "auxclick", cx, cy, 1, buttons, mods, 1, None)
                                })
                                .unwrap_or(true);
                            if ok {
                                if let Some(url) = self.link_for(t) {
                                    self.open_tab_from_page(url, true);
                                }
                            }
                        }
                    }
                    MouseButton::Right => {
                        if let Some(t) = t {
                            self.js_task(|js| {
                                js.mouse(t, "contextmenu", cx, cy, 2, buttons, mods, 1, None)
                            });
                        }
                    }
                    _ => {}
                }
            }
            MouseKind::Wheel { dx, dy } => {
                let (fx, fy) = if ev.mods.shift { (dy, dx) } else { (dx, dy) };
                let t = self.event_target(self.pointer_node(ev));
                let ok = match t {
                    Some(t) if self.js_wants("wheel") => self
                        .js_task(|js| {
                            js.wheel(
                                t,
                                fx as f64 * NOTCH as f64,
                                fy as f64 * NOTCH as f64,
                                cx,
                                cy,
                                mods,
                            )
                        })
                        .unwrap_or(true),
                    _ => true,
                };
                if ok {
                    let h = self.pointer_node(ev);
                    self.scroll_from(h, fx as f32 * NOTCH, fy as f32 * NOTCH);
                }
            }
        }
    }

    pub fn mouse(&mut self, ev: &MouseInput) {
        #[cfg(test)]
        if !self.showing_failure {
            test_panic(&self.url, "mouse");
        }
        if self.page.is_none() || self.mouse_in_frame(ev) {
            return;
        }
        if matches!(ev.kind, MouseKind::Down(_)) {
            self.touch();
        }
        self.own_mouse(ev);
    }

    /// A pointer event that is not for a frame.
    fn own_mouse(&mut self, ev: &MouseInput) {
        if self.js_on() {
            self.mouse_js(ev);
            return;
        }
        match ev.kind {
            MouseKind::Move => {
                let h = self.hit(ev.x, ev.y);
                self.set_hover(h);
            }
            MouseKind::Leave => self.set_hover(None),
            MouseKind::Down(MouseButton::Left) => {
                let h = self.hit(ev.x, ev.y);
                self.pressed = h;
                self.scroll_anchor = h;
                let f = h.and_then(|n| self.focusable_ancestor(n));
                self.set_focus(f);
                if let (Some(f), true) = (f, self.editable) {
                    self.place_caret(f, ev.x);
                }
            }
            MouseKind::Up(MouseButton::Left) => {
                let h = self.hit(ev.x, ev.y);
                let pressed = self.pressed.take();
                if let (Some(h), Some(p)) = (h, pressed) {
                    let same = h == p
                        || self.link_element(h).is_some()
                            && self.link_element(h) == self.link_element(p)
                        || self.focusable_ancestor(h) == self.focusable_ancestor(p);
                    if same {
                        self.activate(h, ev.mods);
                    }
                }
                if let Some(p) = self.page.as_mut() {
                    if p.has_hover_rules {
                        p.style_dirty = true;
                    }
                }
            }
            MouseKind::Up(MouseButton::Middle) => {
                if let Some(url) = self.hit(ev.x, ev.y).and_then(|n| self.link_for(n)) {
                    self.open_tab_from_page(url, true);
                }
            }
            MouseKind::Down(MouseButton::Back) => self.go(-1),
            MouseKind::Down(MouseButton::Forward) => self.go(1),
            MouseKind::Wheel { dx, dy } => {
                let (fx, fy) = if ev.mods.shift { (dy, dx) } else { (dx, dy) };
                let h = self.hit(ev.x, ev.y);
                self.scroll_from(h, fx as f32 * NOTCH, fy as f32 * NOTCH);
            }
            _ => {}
        }
    }

    /// Put the caret of a text control under device x.
    fn place_caret(&mut self, n: NodeId, x: f32) {
        let s = self.scale();
        let v = self.value_of(n);
        let fonts = self.fonts();
        let Some(p) = self.page.as_mut() else { return };
        let fonts = p.fonts.db(&fonts);
        let Some(style) = p.styles.as_ref().and_then(|st| st.get(n)).cloned() else {
            return;
        };
        let mut left = None;
        p.layout.walk(&mut |f| {
            if f.node == Some(n) && left.is_none() {
                left = Some(f.rect.x + f.border[3] + f.padding[3]);
            }
        });
        let Some(left) = left else { return };
        let target = x / s + p.scroll_x - left;
        let spec = cs_layout::font_spec(&style);
        let mut best = v.len();
        for (i, _) in v.char_indices().chain(std::iter::once((v.len(), ' '))) {
            if fonts.measure(&v[..i], &spec) > target {
                best = i;
                let prev = v[..i].char_indices().last().map(|(j, _)| j).unwrap_or(0);
                let wp = fonts.measure(&v[..prev], &spec);
                let wi = fonts.measure(&v[..i], &spec);
                if target - wp < wi - target {
                    best = prev;
                }
                break;
            }
        }
        self.caret = best;
        self.mark_paint();
    }

    /// Scroll by (dx, dy) starting at `n`: the innermost scroll container
    /// around it that the user can scroll and that can still move that
    /// way, else the page.
    fn scroll_from(&mut self, n: Option<NodeId>, dx: f32, dy: f32) {
        let mut moved = None;
        if let Some(p) = self.page.as_mut() {
            let mut c = n;
            while let Some(x) = c {
                if let Some(i) = p.layout.scroll_info(x) {
                    let can = |user: bool, d: f32, at: f32, max: f32| {
                        user && ((d > 0.0 && at < max - 0.5) || (d < 0.0 && at > 0.5))
                    };
                    if can(i.user.0, dx, i.offset.0, i.max.0)
                        || can(i.user.1, dy, i.offset.1, i.max.1)
                    {
                        let to = (
                            if i.user.0 {
                                i.offset.0 + dx
                            } else {
                                i.offset.0
                            },
                            if i.user.1 {
                                i.offset.1 + dy
                            } else {
                                i.offset.1
                            },
                        );
                        if p.scroll_element(x, to.0 as f64, to.1 as f64) {
                            moved = Some(x);
                            break;
                        }
                    }
                }
                c = p.doc.parent(x);
            }
        }
        if moved.is_some() {
            // the element under the pointer changes as content moves
            self.hover = None;
            self.fire_element_scrolls();
        } else {
            self.scroll_by(dx, dy);
        }
    }

    /// Fire the `scroll` events of elements that scrolled.
    fn fire_element_scrolls(&mut self) {
        let Some(p) = self.page.as_mut() else { return };
        let els = std::mem::take(&mut p.scrolled_elements);
        if els.is_empty() || !self.js_wants("scroll") {
            return;
        }
        for n in els {
            self.js_task(|js| js.simple(Some(n), "scroll", false, false));
        }
    }

    fn scroll_by(&mut self, dx: f32, dy: f32) {
        let (vw, vh) = self.css_size();
        let Some(p) = self.page.as_mut() else { return };
        let (ox, oy) = (p.scroll_x, p.scroll_y);
        p.scroll_x += dx;
        p.scroll_y += dy;
        p.clamp_scroll(vw, vh);
        if p.scroll_x != ox || p.scroll_y != oy {
            p.paint_dirty = true;
            // the element under the pointer changes as content moves
            self.hover = None;
            self.fire_scroll();
        } else {
            self.spill(Spill::Scroll(dx, dy));
        }
    }

    /// Tell scripts the page scrolled to where it is now.
    fn fire_scroll(&mut self) {
        self.last_scroll_event = Instant::now();
        if let Some(p) = self.page.as_mut() {
            p.scroll_fired = (p.scroll_x, p.scroll_y);
        }
        if self.js_wants("scroll") {
            self.js_task(|js| js.simple(Some(cs_dom::ROOT), "scroll", true, false));
        }
    }

    /// Has the page moved since scripts were last told?
    fn scroll_moved(&self) -> bool {
        self.page
            .as_ref()
            .is_some_and(|p| (p.scroll_x, p.scroll_y) != p.scroll_fired)
    }

    /// Browsers fire `scroll` whenever the position changes, whatever moved
    /// it: find, fragment and history navigation, focus, Home/End, scripts
    /// (`scrollTo`, `scrollIntoView`), a relayout that clamped it. Checked
    /// on each turn of the loop, at most once per frame (a listener that
    /// scrolls again gets one event per frame, not a busy loop); the wheel
    /// and arrow keys fire theirs at once.
    fn notice_scroll(&mut self) {
        if self.scroll_moved() && self.last_scroll_event.elapsed() >= FRAME {
            self.fire_scroll();
        }
        if self
            .page
            .as_ref()
            .is_some_and(|p| !p.scrolled_elements.is_empty())
        {
            self.fire_element_scrolls();
        }
    }

    fn scroll_into_view(&mut self, n: NodeId) {
        let (vw, vh) = self.css_size();
        let Some(p) = self.page.as_mut() else { return };
        let Some(r) = p.element_rect(n) else { return };
        if r.y < p.scroll_y || r.bottom() > p.scroll_y + vh {
            p.scroll_y = r.y - vh / 3.0;
            p.clamp_scroll(vw, vh);
            p.paint_dirty = true;
        }
    }

    /// The file name a link asks to save `url` as (its `download`
    /// attribute, which counts only for what the page itself may read).
    fn download_name(&self, link: NodeId, url: &str) -> Option<String> {
        let p = self.page.as_ref()?;
        let name = p.doc.attr(self.link_element(link)?, "download")?;
        let u = Url::parse(url).ok()?;
        let own = crate::cors::same_origin(&p.origin, &u);
        (own && crate::cors::may_request(&p.origin, &u).is_ok()).then(|| name.to_string())
    }

    fn follow(&mut self, link: NodeId, mods: Modifiers) {
        let Some(url) = self.link_for(link) else {
            return;
        };
        let el = self.link_element(link).unwrap_or(link);
        let target = self
            .page
            .as_ref()
            .and_then(|p| p.doc.attr(el, "target").or_else(|| p.base_target()))
            .unwrap_or_default()
            .to_string();
        if let Some(name) = self.download_name(link, &url) {
            if self.downloads.len() < MAX_DOWNLOADS && self.may_download() {
                if let Ok(u) = Url::parse(&url) {
                    let mut r = Request::get(u);
                    if let Some(p) = &self.page {
                        p.origin.sign(&mut r);
                    }
                    let id = self.fetcher.submit(r);
                    self.downloads.insert(id, name);
                }
            }
        } else if mods.ctrl || mods.meta {
            self.open_tab_from_page(url, true);
        } else if mods.shift {
            self.open_tab_from_page(url, false);
        } else {
            self.go_to(&url, None, &target);
        }
    }

    fn activate(&mut self, n: NodeId, mods: Modifiers) {
        if self.js_on() {
            // a click event; dom.js runs the activation behaviour
            if let Some(t) = self.event_target(Some(n)) {
                let m = mods_bits(&mods);
                self.js_task(|js| js.mouse(t, "click", 0.0, 0.0, 0, 0, m, 0, None));
            }
            return;
        }
        let Some(p) = self.page.as_ref() else { return };
        let chain: Vec<NodeId> = {
            let mut v = Vec::new();
            let mut c = Some(n);
            while let Some(x) = c {
                v.push(x);
                c = p.doc.parent(x);
            }
            v
        };
        for x in chain {
            let tag = self
                .page
                .as_ref()
                .unwrap()
                .doc
                .tag(x)
                .unwrap_or("")
                .to_string();
            match tag.as_str() {
                "a" | "area" if self.link_element(x) == Some(x) => {
                    self.follow(x, mods);
                    return;
                }
                "label" => {
                    let p = self.page.as_ref().unwrap();
                    let ctl = match p.doc.attr(x, "for") {
                        Some(id) => p.doc.get_element_by_id(id),
                        None => p.doc.descendants(x).find(|&d| {
                            matches!(
                                p.doc.tag(d),
                                Some("input" | "select" | "textarea" | "button")
                            )
                        }),
                    };
                    if let Some(c) = ctl {
                        if c != n {
                            self.set_focus(Some(c));
                            self.activate_control(c);
                        }
                    }
                    return;
                }
                "input" | "button" | "select" => {
                    self.activate_control(x);
                    return;
                }
                "summary" => {
                    let p = self.page.as_mut().unwrap();
                    if let Some(d) = p.doc.parent(x).filter(|&d| p.doc.is(d, "details")) {
                        if p.doc.attr(d, "open").is_some() {
                            p.doc.remove_attr(d, "open");
                        } else {
                            p.doc.set_attr(d, "open", "");
                        }
                        p.style_dirty = true;
                    }
                    return;
                }
                _ => {}
            }
        }
    }

    fn form_of(&self, n: NodeId) -> Option<NodeId> {
        let p = self.page.as_ref()?;
        if let Some(id) = p.doc.attr(n, "form") {
            if let Some(f) = p.doc.get_element_by_id(id) {
                return Some(f);
            }
        }
        p.doc.ancestors(n).find(|&a| p.doc.is(a, "form"))
    }

    fn activate_control(&mut self, n: NodeId) {
        let Some(p) = self.page.as_ref() else { return };
        if p.doc.attr(n, "disabled").is_some() {
            return;
        }
        let tag = p.doc.tag(n).unwrap_or("").to_string();
        match tag.as_str() {
            "input" => match self.input_type(n).as_str() {
                "checkbox" => {
                    let v = !self.checked_of(n);
                    let p = self.page.as_mut().unwrap();
                    p.doc.checked.insert(n, v);
                    p.layout_dirty = true;
                    p.style_dirty = true;
                }
                "radio" => {
                    let name = p.doc.attr(n, "name").unwrap_or("").to_string();
                    let form = self.form_of(n);
                    let p = self.page.as_ref().unwrap();
                    let group: Vec<NodeId> = p
                        .doc
                        .descendants(cs_dom::ROOT)
                        .filter(|&r| {
                            p.doc.is(r, "input")
                                && p.doc
                                    .attr(r, "type")
                                    .map(|t| t.eq_ignore_ascii_case("radio"))
                                    .unwrap_or(false)
                                && p.doc.attr(r, "name").unwrap_or("") == name
                        })
                        .collect();
                    let group: Vec<NodeId> = group
                        .into_iter()
                        .filter(|&r| name.is_empty() && r == n || self.form_of(r) == form)
                        .collect();
                    let p = self.page.as_mut().unwrap();
                    for r in group {
                        p.doc.checked.insert(r, r == n);
                    }
                    p.layout_dirty = true;
                    p.style_dirty = true;
                }
                "submit" | "image" => {
                    let f = self.form_of(n);
                    self.request_submit(f, Some(n));
                }
                "reset" => {
                    if let Some(f) = self.form_of(n) {
                        self.reset_form(f);
                    }
                }
                "file" => self.pick_files(n),
                _ => {}
            },
            "button" => {
                let ty = p
                    .doc
                    .attr(n, "type")
                    .unwrap_or("submit")
                    .to_ascii_lowercase();
                match ty.as_str() {
                    "reset" => {
                        if let Some(f) = self.form_of(n) {
                            self.reset_form(f);
                        }
                    }
                    "button" => {}
                    _ => {
                        let f = self.form_of(n);
                        self.request_submit(f, Some(n));
                    }
                }
            }
            "select" => {
                // no popup yet: cycle through the options
                let opts: Vec<NodeId> = p
                    .doc
                    .descendants(n)
                    .filter(|&o| p.doc.is(o, "option") && p.doc.attr(o, "disabled").is_none())
                    .collect();
                let all: Vec<NodeId> = p
                    .doc
                    .descendants(n)
                    .filter(|&o| p.doc.is(o, "option"))
                    .collect();
                if opts.is_empty() {
                    return;
                }
                let cur = self.selected_index(n);
                let cur_node = all.get(cur).copied();
                let pos = cur_node
                    .and_then(|c| opts.iter().position(|&o| o == c))
                    .unwrap_or(0);
                let next = opts[(pos + 1) % opts.len()];
                let idx = all.iter().position(|&o| o == next).unwrap_or(0);
                let label = p
                    .doc
                    .text_content(next)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                let p = self.page.as_mut().unwrap();
                p.doc.values.insert(n, idx.to_string());
                p.layout_dirty = true;
                self.events
                    .push(TabEvent::StatusText(Some(format!("selected: {label}"))));
            }
            _ => {}
        }
    }

    fn selected_index(&self, sel: NodeId) -> usize {
        self.page
            .as_ref()
            .map(|p| crate::page::selected_index(&p.doc, sel).max(0) as usize)
            .unwrap_or(0)
    }

    fn reset_form(&mut self, form: NodeId) {
        let Some(p) = self.page.as_mut() else { return };
        crate::page::reset_form(&mut p.doc, form);
        p.style_dirty = true;
        p.layout_dirty = true;
    }

    fn submit_form(&mut self, form: Option<NodeId>, submitter: Option<NodeId>) {
        let Some(form) = form else { return };
        let Some(p) = self.page.as_ref() else { return };
        let d = &p.doc;
        let entries = crate::page::form_entries(d, form, submitter);
        let attr = |k: &str| {
            submitter
                .and_then(|s| d.attr(s, &format!("form{k}")))
                .or_else(|| d.attr(form, k))
                .map(str::to_string)
        };
        let action = attr("action").filter(|a| !a.trim().is_empty());
        let target = match action {
            Some(a) => p.base.join(a.trim()),
            None => Ok(p.url.clone()),
        };
        let Ok(mut target) = target else { return };
        if p.csp.upgrades() && !target.is_potentially_trustworthy() {
            cs_net::hsts::to_https(&mut target);
        }
        let method = attr("method").unwrap_or_default().to_ascii_lowercase();
        let enctype = attr("enctype").unwrap_or_default();
        let name = attr("target")
            .or_else(|| p.base_target().map(str::to_string))
            .unwrap_or_default();
        if !p.sandbox.forms {
            return self.log(
                cs_api::LogLevel::Error,
                "Blocked a form submission: the page is sandboxed.".into(),
            );
        }
        if let Err(why) = p.csp.allows(Use::Form, &p.origin, &target, false) {
            return self.log(cs_api::LogLevel::Error, why);
        }
        if method == "post" {
            let how = match enctype.to_ascii_lowercase().as_str() {
                "multipart/form-data" => FormType::Multipart,
                "text/plain" => FormType::Plain,
                _ => FormType::UrlEncoded,
            };
            let post = form_body(&entries, how);
            self.go_to(&target.to_string(), Some(post), &name);
        } else {
            let (query, _) = form_body(&entries, FormType::UrlEncoded);
            target.query = String::from_utf8(query).ok();
            target.fragment = None;
            self.go_to(&target.to_string(), None, &name);
        }
    }

    /// What Tab stops at, in order.
    fn focus_order(&self) -> Vec<NodeId> {
        let Some(p) = self.page.as_ref() else {
            return Vec::new();
        };
        let boxes = p.layout.element_boxes();
        p.doc
            .descendants(cs_dom::ROOT)
            .filter(|&n| boxes.contains_key(&n) && self.is_focusable(n))
            .collect()
    }

    fn focus_step(&mut self, forward: bool) {
        let order = self.focus_order();
        let pos = self.focus.and_then(|f| order.iter().position(|&o| o == f));
        let last = match (pos, forward) {
            (Some(i), true) => i + 1 == order.len(),
            (Some(i), false) => i == 0,
            (None, _) => order.is_empty(),
        };
        if last && self.spill(Spill::Tab(forward)) || order.is_empty() {
            return;
        }
        let next = match (pos, forward) {
            (Some(i), true) => order[(i + 1) % order.len()],
            (Some(i), false) => order[(i + order.len() - 1) % order.len()],
            (None, true) => order[0],
            (None, false) => order[order.len() - 1],
        };
        self.set_focus(Some(next));
        self.scroll_into_view(next);
        self.enter_kid(next, forward);
        if let Some(l) = self.link_for(next) {
            self.events.push(TabEvent::StatusText(Some(l)));
        }
    }

    /// Update a text control's value without a full relayout.
    fn set_value(&mut self, n: NodeId, v: String) {
        let placeholder = self
            .page
            .as_ref()
            .and_then(|p| p.doc.attr(n, "placeholder"))
            .unwrap_or("")
            .to_string();
        let password = self.input_type(n) == "password";
        let Some(p) = self.page.as_mut() else { return };
        p.doc.values.insert(n, v.clone());
        fn patch(f: &mut Fragment, n: NodeId, v: &str, ph: &str, pw: bool) -> bool {
            if f.node == Some(n) {
                if let FragKind::Control(c) = &mut f.kind {
                    *c = match c {
                        Control::TextArea(_) => Control::TextArea(v.to_string()),
                        _ if v.is_empty() => Control::Text {
                            value: ph.to_string(),
                            placeholder: true,
                            password: pw,
                        },
                        _ => Control::Text {
                            value: v.to_string(),
                            placeholder: false,
                            password: pw,
                        },
                    };
                    return true;
                }
            }
            f.children.iter_mut().any(|c| patch(c, n, v, ph, pw))
        }
        let patched = match p.layout.root.as_mut() {
            Some(r) => patch(r, n, &v, &placeholder, password),
            None => false,
        };
        // the next layout needs to know, even when this one is patched
        p.changed.insert(n);
        if !patched {
            p.lay_out_again(n);
        }
        p.paint_dirty = true;
    }

    fn edit_key(&mut self, k: &KeyInput) -> bool {
        let Some(f) = self.focus else { return false };
        if !self.is_text_control(f) {
            return false;
        }
        let textarea = self
            .page
            .as_ref()
            .map(|p| p.doc.is(f, "textarea"))
            .unwrap_or(false);
        let mut v = self.value_of(f);
        let mut c = self.caret.min(v.len());
        while !v.is_char_boundary(c) {
            c -= 1;
        }
        let prev = |s: &str, i: usize| s[..i].char_indices().last().map(|(j, _)| j).unwrap_or(0);
        let next = |s: &str, i: usize| {
            s[i..]
                .chars()
                .next()
                .map(|ch| i + ch.len_utf8())
                .unwrap_or(i)
        };
        let ctrl = k.mods.ctrl;
        match k.key {
            Key::Char(ch) if !ctrl && !k.mods.alt && !k.mods.meta => {
                let max = self
                    .page
                    .as_ref()
                    .and_then(|p| p.doc.attr(f, "maxlength"))
                    .and_then(|m| m.parse::<usize>().ok());
                if max.map(|m| v.chars().count() >= m).unwrap_or(false) {
                    return true;
                }
                v.insert(c, ch);
                c += ch.len_utf8();
            }
            Key::Char('a') if ctrl => c = 0,
            Key::Char('e') if ctrl => c = v.len(),
            Key::Char('u') if ctrl => {
                v.replace_range(..c, "");
                c = 0;
            }
            Key::Char('k') if ctrl => v.truncate(c),
            Key::Char('w') if ctrl => {
                let t = v[..c].trim_end();
                let start = t
                    .rfind(|ch: char| ch.is_whitespace())
                    .map(|i| i + 1)
                    .unwrap_or(0);
                v.replace_range(start..c, "");
                c = start;
            }
            Key::Backspace => {
                if c > 0 {
                    let p = prev(&v, c);
                    v.replace_range(p..c, "");
                    c = p;
                }
            }
            Key::Delete => {
                if c < v.len() {
                    let nx = next(&v, c);
                    v.replace_range(c..nx, "");
                }
            }
            Key::Left => c = prev(&v, c),
            Key::Right => c = next(&v, c),
            Key::Home => c = 0,
            Key::End => c = v.len(),
            Key::Enter => {
                if textarea {
                    v.insert(c, '\n');
                    c += 1;
                } else {
                    let form = self.form_of(f);
                    self.request_submit(form, None);
                    return true;
                }
            }
            Key::Tab => {
                self.focus_step(true);
                return true;
            }
            Key::BackTab => {
                self.focus_step(false);
                return true;
            }
            _ => return false,
        }
        self.caret = c;
        self.set_value(f, v);
        true
    }

    pub fn key(&mut self, k: &KeyInput) {
        if self.page.is_none() || self.key_in_frame(k) {
            return;
        }
        self.touch();
        if !self.js_on() {
            self.key_default(k);
            return;
        }
        let target = self.focus;
        let (key, code) = key_names(k);
        let mods = mods_bits(&k.mods);
        let ok = self
            .js_task(|js| js.key(target, "keydown", &key, &code, mods))
            .unwrap_or(true);
        let printable =
            matches!(k.key, Key::Char(_)) && !k.mods.ctrl && !k.mods.alt && !k.mods.meta
                || k.key == Key::Enter;
        let ok = ok
            && (!printable
                || self
                    .js_task(|js| js.key(target, "keypress", &key, &code, mods))
                    .unwrap_or(true));
        if ok {
            let edited = self.focus.filter(|&f| self.is_text_control(f));
            let before = edited.map(|f| self.value_of(f));
            self.key_default(k);
            if let (Some(f), Some(before)) = (edited, before) {
                if self.page.is_some() && self.value_of(f) != before {
                    let (data, ty) = match k.key {
                        Key::Char(c) if printable => (Some(c.to_string()), "insertText"),
                        Key::Enter => (None, "insertLineBreak"),
                        Key::Backspace => (None, "deleteContentBackward"),
                        Key::Delete => (None, "deleteContentForward"),
                        _ => (None, "insertText"),
                    };
                    self.js_task(|js| js.input(f, data.as_deref(), ty));
                }
            }
        }
        self.js_task(|js| js.key(target, "keyup", &key, &code, mods));
    }

    fn key_default(&mut self, k: &KeyInput) {
        if self.edit_key(k) {
            return;
        }
        let (_, vh) = self.css_size();
        // keys scroll the scroll container around the focus or the last
        // click, then the page
        let from = self.focus.or(self.scroll_anchor);
        match k.key {
            Key::Up => self.scroll_from(from, 0.0, -40.0),
            Key::Down => self.scroll_from(from, 0.0, 40.0),
            Key::Left => self.scroll_from(from, -40.0, 0.0),
            Key::Right => self.scroll_from(from, 40.0, 0.0),
            Key::PageUp => self.scroll_from(from, 0.0, -vh * 0.9),
            Key::PageDown => self.scroll_from(from, 0.0, vh * 0.9),
            Key::Home => self.scroll_edge(false),
            Key::End => self.scroll_edge(true),
            Key::Tab => self.focus_step(true),
            Key::BackTab => self.focus_step(false),
            Key::Escape => {
                if self.focus.is_some() || !self.spill(Spill::Escape) {
                    self.set_focus(None);
                }
            }
            Key::Enter => {
                if let Some(f) = self.focus {
                    // Enter on a checkbox or radio submits its form; Space toggles it
                    let checkable = self.page.as_ref().is_some_and(|p| p.doc.is(f, "input"))
                        && matches!(self.input_type(f).as_str(), "checkbox" | "radio");
                    if checkable {
                        let form = self.form_of(f);
                        self.request_submit(form, None);
                    } else {
                        self.activate(f, k.mods);
                    }
                }
            }
            Key::Char(' ') if !k.mods.ctrl => {
                let control = self.focus.filter(|&f| {
                    self.page
                        .as_ref()
                        .map(|p| {
                            p.doc.is(f, "button")
                                || p.doc.is(f, "input")
                                || p.doc.is(f, "select")
                                || p.doc.is(f, "summary")
                        })
                        .unwrap_or(false)
                });
                match control {
                    Some(f) => self.activate(f, k.mods),
                    None => self.scroll_by(0.0, if k.mods.shift { -vh * 0.9 } else { vh * 0.9 }),
                }
            }
            _ => {}
        }
    }

    pub fn insert_text(&mut self, text: &str) {
        if self.text_in_frame(text) {
            return;
        }
        self.touch();
        let Some(f) = self.focus else { return };
        if !self.is_text_control(f) {
            return;
        }
        let textarea = self
            .page
            .as_ref()
            .map(|p| p.doc.is(f, "textarea"))
            .unwrap_or(false);
        let text: String = if textarea {
            text.replace("\r\n", "\n")
        } else {
            text.replace(['\r', '\n'], " ")
        };
        let mut v = self.value_of(f);
        let mut c = self.caret.min(v.len());
        while !v.is_char_boundary(c) {
            c -= 1;
        }
        v.insert_str(c, &text);
        self.caret = c + text.len();
        self.set_value(f, v);
        if self.js_on() {
            self.js_task(|js| js.input(f, Some(&text), "insertFromPaste"));
        }
    }

    fn scroll_edge(&mut self, bottom: bool) {
        let (vw, vh) = self.css_size();
        let Some(p) = self.page.as_ref() else { return };
        let (max, at) = (p.max_scroll(vw, vh).1, p.scroll_y);
        if max < 1.0 && self.spill(Spill::Scroll(0.0, if bottom { 1e9 } else { -1e9 })) {
            return;
        }
        let y = if bottom { max } else { 0.0 };
        // like any other scroll: repaint, new hover target, `scroll` event
        self.scroll_by(0.0, y - at);
    }

    /// Add the frames' navigations to the tab's history.
    fn record_steps(&mut self) {
        if self.is_framed() {
            return;
        }
        let steps = std::mem::take(&mut self.frames.tree.borrow_mut().steps);
        if steps.is_empty() || self.history.is_empty() {
            return;
        }
        for win in steps {
            let y = self.page.as_ref().map_or(0.0, |p| p.scroll_y);
            self.history.truncate(self.index + 1);
            self.history.push(HistEntry {
                url: self.history[self.index].url.clone(),
                scroll_y: y,
                doc: self.doc_seq,
                frame: Some(win),
                by: self.led_here(),
            });
            self.index += 1;
        }
        self.loading_event();
    }

    /// Go back or forward in the tab's history. Entries that a frame's
    /// navigation made move that frame.
    fn go(&mut self, delta: i32) {
        let step = delta.signum() as i64;
        let mut left = delta.unsigned_abs();
        let mut i = self.index as i64;
        let mut moves = Vec::new();
        while left > 0 {
            let crossed = if step < 0 { i } else { i + 1 };
            i += step;
            if i < 0 || i as usize >= self.history.len() {
                return;
            }
            match self.history[crossed as usize].frame {
                // the frame is gone: the entry is no step any more
                Some(w) if !self.frames.tree.borrow().is_open(w) => {}
                Some(w) => {
                    moves.push(w);
                    left -= 1;
                }
                None => left -= 1,
            }
        }
        let i = i as usize;
        if self.history[i].doc == self.doc_seq && self.nav.is_none() {
            let mut tree = self.frames.tree.borrow_mut();
            for w in &moves {
                tree.send(*w, crate::frame::Mail::Go(step as i32));
            }
            drop(tree);
            if self.history[i].url == self.history[self.index].url && !moves.is_empty() {
                self.index = i;
                return self.loading_event();
            }
        }
        self.go_entry(i);
    }

    /// Go back or forward in this frame's own history.
    fn step(&mut self, delta: i32) {
        let i = self.index as i64 + delta as i64;
        if i >= 0 && (i as usize) < self.history.len() {
            self.go_entry(i as usize);
        }
    }

    fn go_entry(&mut self, i: usize) {
        let url = self.history[i].url.clone();
        let restore = self.history[i].scroll_y;
        if let (Some(p), Some(e)) = (&self.page, self.history.get_mut(self.index)) {
            e.scroll_y = p.scroll_y;
        }
        // entries of the current document (fragments, pushState) don't reload
        if let (Some(_), Ok(u)) = (&self.page, Url::parse(&url)) {
            if self.history[i].doc == self.doc_seq && self.nav.is_none() {
                self.index = i;
                let (vw, vh) = self.css_size();
                let p = self.page.as_mut().unwrap();
                let hash_changed = p.url.without_fragment().to_string()
                    == u.without_fragment().to_string()
                    && p.url.fragment != u.fragment;
                p.target = u.fragment.as_deref().and_then(|f| p.anchor(f));
                p.set_url(u);
                p.scroll_y = restore;
                p.clamp_scroll(vw, vh);
                p.paint_dirty = true;
                p.style_dirty = true;
                self.url = url;
                self.note_url();
                self.events.push(TabEvent::UrlChanged(self.url.clone()));
                self.loading_event();
                self.js_task(|js| js.popstate(hash_changed));
                return;
            }
        }
        let from = self.initiator();
        self.start_nav(&url, None, NavKind::History(i), Some(restore), from);
    }

    // ------------------------------------------------------------ find, hints

    /// The rectangles of each match, one per text fragment it touches.
    fn compute_matches(&self, query: &str) -> Vec<Vec<LRect>> {
        let q: String = query.chars().flat_map(fold).collect();
        let Some(root) = self.page.as_ref().and_then(|p| p.layout.root.as_ref()) else {
            return Vec::new();
        };
        if q.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut text = FindText::default();
        text.collect(root, false, &q, &mut out);
        text.search(&q, &mut out);
        out.sort_by(|a, b| {
            (a[0].y, a[0].x)
                .partial_cmp(&(b[0].y, b[0].x))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        out
    }

    pub fn find(&mut self, query: &str, forward: bool, find_next: bool) {
        if query.is_empty() {
            self.stop_find();
            return;
        }
        let n = if query != self.find_query || !find_next || self.find_order.is_empty() {
            self.find_query = query.to_string();
            let n = self.find_all(query);
            // start at the first match below the current scroll position
            let sy = self.page.as_ref().map(|p| p.scroll_y).unwrap_or(0.0);
            let first = self.find_order.iter().position(|(y, _)| *y >= sy);
            self.find_index = match first.unwrap_or(0) {
                i if forward || n == 0 => i,
                i => (i + n - 1) % n,
            };
            n
        } else {
            let n = self.find_order.len();
            self.find_index = if forward {
                (self.find_index + 1) % n
            } else {
                (self.find_index + n - 1) % n
            };
            n
        };
        let total = n as u32;
        self.find_show(Some(self.find_index));
        let active = if total > 0 {
            self.find_index as u32 + 1
        } else {
            0
        };
        self.events.push(TabEvent::FindResult {
            active,
            total,
            final_update: true,
        });
    }

    pub fn stop_find(&mut self) {
        self.find_query.clear();
        self.find_matches.clear();
        self.find_order.clear();
        self.each_kid(|c| c.stop_find());
        self.mark_paint();
    }

    pub fn hints(&mut self) {
        let mut out = self.hint_targets();
        out.sort_by_key(|h| (h.rect.y, h.rect.x));
        self.events.push(TabEvent::HintTargets(out));
    }

    /// What there is to click in view, in the frames too.
    fn hint_targets(&self) -> Vec<HintTarget> {
        let mut out = self.kid_hints();
        let s = self.scale();
        let (vw, vh) = self.css_size();
        let (fw, fh) = (vw * s, vh * s);
        if let Some(p) = self.page.as_ref() {
            let boxes = p.layout.element_boxes();
            for (&n, &(r, fixed)) in &boxes {
                let d = &p.doc;
                let Some(tag) = d.tag(n) else { continue };
                let kind = match tag {
                    "a" | "area" if d.attr(n, "href").is_some() => HintKind::Link,
                    "input" => match self.input_type(n).as_str() {
                        "hidden" => continue,
                        "submit" | "button" | "reset" | "image" | "checkbox" | "radio" | "file" => {
                            HintKind::Button
                        }
                        _ => HintKind::Input,
                    },
                    "textarea" | "select" => HintKind::Input,
                    "button" => HintKind::Button,
                    "summary" => HintKind::Other,
                    "label" if d.attr(n, "for").is_some() => HintKind::Other,
                    _ if d.attr(n, "onclick").is_some()
                        || d.attr(n, "tabindex").is_some()
                        || matches!(
                            d.attr(n, "role"),
                            Some("button" | "link" | "tab" | "menuitem" | "checkbox")
                        ) =>
                    {
                        HintKind::Other
                    }
                    _ => continue,
                };
                if d.attr(n, "disabled").is_some() {
                    continue;
                }
                let (sx, sy) = if fixed {
                    (0.0, 0.0)
                } else {
                    (p.scroll_x, p.scroll_y)
                };
                let x0 = ((r.x - sx) * s).max(0.0);
                let y0 = ((r.y - sy) * s).max(0.0);
                let x1 = ((r.right() - sx) * s).min(fw);
                let y1 = ((r.bottom() - sy) * s).min(fh);
                if x1 - x0 < 2.0 || y1 - y0 < 2.0 {
                    continue;
                }
                let text: String = d
                    .text_content(n)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(60)
                    .collect();
                let url = if kind == HintKind::Link {
                    self.link_for(n)
                } else {
                    None
                };
                out.push(HintTarget {
                    rect: Rect::new(x0 as i32, y0 as i32, (x1 - x0) as i32, (y1 - y0) as i32),
                    kind,
                    url,
                    text,
                });
            }
        }
        out
    }

    fn eval(&mut self, code: &str) -> u64 {
        let id = self.next_js;
        self.next_js += 1;
        if self.js_on() {
            let result = self.js_task(|js| js.eval_repl(code)).unwrap_or_else(|| {
                Err("the JavaScript engine failed; scripts are off for this page".into())
            });
            self.events.push(TabEvent::JsResult { id, result });
            return id;
        }
        let c = code.trim();
        // the shell's own scroll helpers work without a JS engine
        if c.starts_with("window.scrollTo(0,0)") {
            self.scroll_edge(false);
            self.events.push(TabEvent::JsResult {
                id,
                result: Ok("undefined".into()),
            });
        } else if c.starts_with("window.scrollTo(0,Math.max(") {
            self.scroll_edge(true);
            self.events.push(TabEvent::JsResult {
                id,
                result: Ok("undefined".into()),
            });
        } else {
            let why = if self.javascript_enabled() {
                "JavaScript failed on this page"
            } else {
                "JavaScript is turned off (--no-js)"
            };
            self.events.push(TabEvent::JsResult {
                id,
                result: Err(format!("{why}; press E to switch to Chromium.")),
            });
        }
        id
    }

    /// The `load` event has fired.
    #[cfg(test)]
    pub fn load_fired(&self) -> bool {
        self.page.as_ref().is_some_and(|p| p.load_fired)
    }

    /// Loaded, rendered and idle (for headless dumps).
    pub fn is_settled(&self) -> bool {
        self.nav.is_none()
            && self.kids_settled()
            && self
                .page
                .as_ref()
                .map(|p| {
                    p.rendered
                        && !p.loading()
                        && !p.needs_layout()
                        && !p.needs_style()
                        && p.parse == crate::page::ParseState::Done
                        && p.dcl_fired
                })
                .unwrap_or(false)
    }

    /// The page's JavaScript work counters (for the benchmarks).
    pub fn js_stats(&self) -> Option<kelp::Stats> {
        self.js.as_ref().map(|j| j.vm.stats())
    }

    /// Text dump of the fragment tree.
    pub fn layout_dump(&self) -> String {
        let Some(p) = self.page.as_ref() else {
            return "(no page)\n".into();
        };
        let mut out = String::new();
        fn label(d: &cs_dom::Document, n: Option<NodeId>) -> String {
            let Some(n) = n else { return "(anon)".into() };
            let Some(e) = d.element(n) else {
                return "#text".into();
            };
            let mut s = e.name.clone();
            if let Some(id) = e.attr("id") {
                s.push('#');
                s.push_str(id);
            }
            for c in e.classes.iter().take(2) {
                s.push('.');
                s.push_str(c);
            }
            s
        }
        fn rec(f: &Fragment, d: &cs_dom::Document, depth: usize, out: &mut String) {
            use std::fmt::Write;
            let r = f.rect;
            let kind = match &f.kind {
                FragKind::Box => "Box".to_string(),
                FragKind::InlineBox => "Inline".to_string(),
                FragKind::Text { text, baseline, .. } => format!(
                    "Text {:?} bl={:.1}",
                    text.chars().take(40).collect::<String>(),
                    baseline
                ),
                FragKind::Image { .. } => "Image".to_string(),
                FragKind::Control(c) => format!("Control {c:?}"),
                FragKind::Embed => "Embed".to_string(),
                FragKind::Svg(s) => format!("Svg {} items", s.items.len()),
                FragKind::SvgShape => "SvgShape".to_string(),
                FragKind::Marker { text, .. } => format!("Marker {text:?}"),
                FragKind::Placeholder(i) => format!("Placeholder {i}"),
            };
            let flags = format!(
                "{}{}{}",
                if f.positioned { " pos" } else { "" },
                if f.fixed { " fixed" } else { "" },
                if f.clip { " clip" } else { "" }
            );
            let _ = writeln!(
                out,
                "{:indent$}{} {} [{:.1},{:.1} {:.1}x{:.1}]{}",
                "",
                kind,
                label(d, f.node),
                r.x,
                r.y,
                r.w,
                r.h,
                flags,
                indent = depth * 2
            );
            for c in &f.children {
                rec(c, d, depth + 1, out);
            }
        }
        if let Some(r) = &p.layout.root {
            rec(r, &p.doc, 0, &mut out);
        }
        out.push_str(&self.kid_dumps());
        out
    }

    /// Stop loading, in the frames too.
    fn stop(&mut self) {
        if self.nav.take().is_some() {
            self.url = self
                .history
                .get(self.index)
                .map(|e| e.url.clone())
                .unwrap_or_default();
            self.events.push(TabEvent::UrlChanged(self.url.clone()));
        }
        if let Some(p) = self.page.as_mut() {
            p.reqs.clear();
            p.decodes.clear();
            p.done = p.total;
        }
        if let Some(js) = self.js.as_mut() {
            js.stop_requests();
        }
        self.each_kid(|c| c.stop());
        self.update_loading();
    }

    fn relayout_all(&mut self) {
        // the grid is in CSS px, which zooming and resizing change
        if let Some(t) = self.text.take() {
            self.text = Some(TextMode::new(t.cells, self.scale(), &self.shared.fonts));
        }
        if let Some(p) = self.page.as_mut() {
            p.sheets_dirty = true;
            p.style_dirty = true;
            p.layout_dirty = true;
            p.paint_dirty = true;
        }
        self.last_render = Instant::now() - RELAYOUT_THROTTLE;
    }
}

/// The [`Tab`] handed to the shell.
pub struct NativeTab {
    core: Rc<RefCell<TabCore>>,
}

impl NativeTab {
    pub(crate) fn new(core: Rc<RefCell<TabCore>>) -> NativeTab {
        NativeTab { core }
    }

    /// Go to `url`, for the page `from` or the user.
    pub(crate) fn open(&self, url: &str, from: Option<Initiator>) {
        self.core
            .borrow_mut()
            .contained(|c| c.start_nav(url, None, NavKind::Push, None, from));
    }
}

impl Tab for NativeTab {
    fn engine_name(&self) -> &'static str {
        "native"
    }

    fn url(&self) -> String {
        self.core.borrow().url.clone()
    }

    fn title(&self) -> String {
        let c = self.core.borrow();
        if c.title.is_empty() {
            c.url.clone()
        } else {
            c.title.clone()
        }
    }

    fn navigate(&mut self, url: &str) {
        self.open(url, None);
    }

    fn go_back(&mut self) {
        self.core.borrow_mut().contained(|c| c.go(-1));
    }

    fn go_forward(&mut self) {
        self.core.borrow_mut().contained(|c| c.go(1));
    }

    fn reload(&mut self, ignore_cache: bool) {
        self.core.borrow_mut().contained(|c| {
            let url = c
                .history
                .get(c.index)
                .map(|e| e.url.clone())
                .unwrap_or_else(|| c.url.clone());
            if url.is_empty() {
                return;
            }
            let y = c.page.as_ref().map(|p| p.scroll_y);
            c.nav_cache = match ignore_cache {
                true => CacheMode::Reload,
                false => CacheMode::NoCache,
            };
            let from = c.initiator();
            let kind = match c.index < c.history.len() {
                true => NavKind::History(c.index),
                false => NavKind::Replace,
            };
            c.start_nav(&url, None, kind, y, from);
        });
    }

    fn stop(&mut self) {
        self.core.borrow_mut().contained(|c| c.stop());
    }

    fn resize(&mut self, viewport: Viewport) {
        self.core.borrow_mut().contained(|c| {
            if c.viewport == viewport {
                return;
            }
            c.viewport = viewport;
            c.frame = Frame::new(viewport.width.max(1), viewport.height.max(1));
            c.relayout_all();
            if c.js_on() {
                c.js_task(|js| {
                    js.simple(None, "resize", false, false);
                    js.media_changed();
                });
            }
        });
    }

    fn set_active(&mut self, active: bool) {
        self.core.borrow_mut().contained(|c| {
            c.active = active;
            c.frames.tree.borrow_mut().front = active;
            c.tick_anims(); // freezes or resumes the animated images
            if active {
                c.mark_paint();
            }
        });
    }

    fn mouse(&mut self, ev: &MouseInput) {
        self.core.borrow_mut().contained(|c| c.mouse(ev));
    }

    fn key(&mut self, ev: &KeyInput) {
        self.core.borrow_mut().contained(|c| c.key(ev));
    }

    fn insert_text(&mut self, text: &str) {
        self.core.borrow_mut().contained(|c| c.insert_text(text));
    }

    fn set_zoom(&mut self, zoom: f32) {
        self.core.borrow_mut().contained(|c| {
            let z = zoom.clamp(0.25, 5.0);
            if (c.zoom - z).abs() > 0.001 {
                c.zoom = z;
                c.relayout_all();
                if c.js_on() {
                    // zooming changes the viewport in CSS pixels
                    c.js_task(|js| {
                        js.simple(None, "resize", false, false);
                        js.media_changed();
                    });
                }
            }
        });
    }

    fn zoom(&self) -> f32 {
        self.core.borrow().zoom
    }

    fn find(&mut self, query: &str, forward: bool, find_next: bool) {
        self.core
            .borrow_mut()
            .contained(|c| c.find(query, forward, find_next));
    }

    fn stop_find(&mut self, _clear_selection: bool) {
        self.core.borrow_mut().contained(|c| c.stop_find());
    }

    fn eval_js(&mut self, code: &str) -> u64 {
        self.core
            .borrow_mut()
            .contained(|c| c.eval(code))
            .unwrap_or(0)
    }

    fn scroll_to_edge(&mut self, bottom: bool) {
        self.core.borrow_mut().contained(|c| c.scroll_edge(bottom));
    }

    fn request_hints(&mut self) {
        self.core.borrow_mut().contained(|c| c.hints());
    }

    fn respond_dialog(&mut self, id: u64, response: DialogResponse) {
        self.core.borrow_mut().contained(|c| c.answer(id, response));
    }

    fn failed(&self) -> bool {
        let c = self.core.borrow();
        c.failed || c.showing_failure
    }

    fn frame(&self) -> FrameGuard<'_> {
        Box::new(Ref::map(self.core.borrow(), |c| &c.frame))
    }

    fn take_damage(&mut self) -> Vec<Rect> {
        let mut c = self.core.borrow_mut();
        c.contained(|c| c.process());
        std::mem::take(&mut c.damage)
    }

    fn poll_events(&mut self) -> Vec<TabEvent> {
        let mut c = self.core.borrow_mut();
        c.contained(|c| c.process());
        std::mem::take(&mut c.events)
    }

    fn set_text_cells(&mut self, cells: Option<TextCells>) {
        self.core.borrow_mut().contained(|c| {
            if c.text.as_ref().map(|t| t.cells) != cells {
                c.text = cells.map(|t| TextMode::new(t, c.scale(), &c.shared.fonts));
                c.relayout_all();
            }
        });
    }

    fn text_runs(&self) -> Arc<Vec<TextRun>> {
        let c = self.core.borrow();
        c.text
            .as_ref()
            .map_or_else(Arc::default, |t| t.runs.clone())
    }

    fn close(&mut self) {
        let mut c = self.core.borrow_mut();
        c.closed = true;
        c.frames_failed();
        c.page = None;
        c.nav = None;
    }
}

/// DOM `key` and `code` for a terminal key.
fn key_names(k: &KeyInput) -> (String, String) {
    let named = |s: &str| (s.to_string(), s.to_string());
    match k.key {
        Key::Char(' ') => (" ".into(), "Space".into()),
        Key::Char(c) => {
            let code = if c.is_ascii_alphabetic() {
                format!("Key{}", c.to_ascii_uppercase())
            } else if c.is_ascii_digit() {
                format!("Digit{c}")
            } else {
                match c {
                    '-' => "Minus",
                    '=' => "Equal",
                    '[' => "BracketLeft",
                    ']' => "BracketRight",
                    '\\' => "Backslash",
                    ';' => "Semicolon",
                    '\'' => "Quote",
                    ',' => "Comma",
                    '.' => "Period",
                    '/' => "Slash",
                    '`' => "Backquote",
                    _ => "",
                }
                .to_string()
            };
            (c.to_string(), code)
        }
        Key::Enter => named("Enter"),
        Key::Tab | Key::BackTab => named("Tab"),
        Key::Backspace => named("Backspace"),
        Key::Escape => named("Escape"),
        Key::Up => named("ArrowUp"),
        Key::Down => named("ArrowDown"),
        Key::Left => named("ArrowLeft"),
        Key::Right => named("ArrowRight"),
        Key::Home => named("Home"),
        Key::End => named("End"),
        Key::PageUp => named("PageUp"),
        Key::PageDown => named("PageDown"),
        Key::Insert => named("Insert"),
        Key::Delete => named("Delete"),
        Key::F(n) => named(&format!("F{n}")),
    }
}
