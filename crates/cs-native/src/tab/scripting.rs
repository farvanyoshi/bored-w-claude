//! The JavaScript side of a tab: lending the page to the VM (with panics
//! contained), driving the incremental parser through parser-inserted,
//! `defer`, `async` and script-inserted scripts, firing
//! `DOMContentLoaded`/`load`, timers and animation frames, and applying
//! what scripts asked for (navigation, focus, dialogs, …).

use std::cell::Cell;
use std::panic::AssertUnwindSafe;
use std::time::{Duration, Instant};

use cs_api::{DialogKind, DialogRequest, LogLevel, Modifiers, TabEvent};
use cs_dom::{NodeId, ROOT};
use cs_html::Step;
use cs_net::url::Url;

use super::{HistEntry, NavKind, TabCore};
use crate::csp::{Inline, Use};
use crate::frame::{Mail, TOP};
use crate::js::modules::{GraphState, ModError};
use crate::js::{Action, Env, Js, FRAME};
use crate::page::{script_kind, ParseState, Ready, ScriptKind};

/// How long the parser waits for a blocking script before skipping it.
pub(super) const SCRIPT_TIMEOUT: Duration = Duration::from_secs(15);

thread_local! {
    static IN_JS: Cell<bool> = const { Cell::new(false) };
}

/// Is JavaScript running on this thread? A panic raised meanwhile is
/// contained (the page loses JavaScript), so a panic hook can skip
/// crash handling for it.
pub fn in_js_task() -> bool {
    IN_JS.with(|c| c.get())
}

/// This thread runs nothing but JavaScript (a worker), and contains panics.
pub(crate) fn only_js_here() {
    IN_JS.with(|c| c.set(true));
}

fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panic".into())
}

impl TabCore {
    pub(super) fn log(&mut self, level: LogLevel, message: String) {
        self.events.push(TabEvent::Console {
            level,
            message,
            source: String::new(),
            line: 0,
        });
    }

    pub(super) fn js_env(&self) -> Env {
        let (vw, vh) = self.css_size();
        Env {
            vw,
            vh,
            scale: self.scale(),
            fonts: self.fonts(),
            fetcher: self.fetcher.clone(),
            client: self.shared.client.clone(),
            state: self.element_state(),
            media: self.media(),
            focus: self.focus,
            referrer: self.referrer.clone(),
            tree: self.frames.tree.clone(),
            win: self.frames.win,
            has_focus: self.frames.has_focus,
            asking: self.shared.asking.clone(),
            storage: self.shared.storage.clone(),
            session: self.session.clone(),
            tab_id: self.tab_id,
            waker: self.shared.waker.clone(),
        }
    }

    /// Run `f` with the page lent to the VM, then apply what scripts asked
    /// for. None when JavaScript is off (or just failed).
    pub(super) fn js_task<R>(&mut self, f: impl FnOnce(&mut Js) -> R) -> Option<R> {
        if self.js.is_none() || self.page.is_none() {
            return None;
        }
        let env = self.js_env();
        let page = self.page.take().unwrap();
        let js = self.js.as_mut().unwrap();
        js.lend(page, env);
        IN_JS.with(|c| c.set(true));
        let r = std::panic::catch_unwind(AssertUnwindSafe(|| f(js)));
        IN_JS.with(|c| c.set(false));
        let (page, actions) = js.reclaim();
        let console = js.take_console();
        self.page = page;
        for (level, message) in console {
            self.log(level, message);
        }
        let out = match r {
            Ok(v) => {
                if let Some(js) = self.js.as_mut() {
                    js.refresh_schedule();
                }
                Some(v)
            }
            Err(p) => {
                let msg = panic_text(p.as_ref());
                self.log(
                    LogLevel::Error,
                    format!("The JavaScript engine failed ({msg}); scripts are off for this page."),
                );
                self.js = None;
                None
            }
        };
        self.after_js(actions);
        out
    }

    fn after_js(&mut self, actions: Vec<Action>) {
        let dpr = self.scale();
        if let Some(p) = self.page.as_mut() {
            p.note_dom_changes();
            p.sync_resources(&self.fetcher, dpr);
            let t = p.title();
            let shown = if t.is_empty() {
                self.url.clone()
            } else {
                t.clone()
            };
            if t != self.title {
                self.title = t;
                self.events.push(TabEvent::TitleChanged(shown));
            }
        }
        self.sync_policy();
        // once an action has another document on its way here (`about:blank`
        // in a frame), what the script still asked for was of the old one
        for a in actions {
            if self.frames.leaving.is_some() {
                break;
            }
            self.apply_action(a);
        }
    }

    fn apply_action(&mut self, a: Action) {
        match a {
            Action::Navigate { url, replace } => {
                let kind = if replace {
                    NavKind::Replace
                } else {
                    NavKind::Push
                };
                self.nav_from_page(&url, None, kind);
            }
            Action::Reload | Action::HistoryGo(0) => {
                let url = self
                    .history
                    .get(self.index)
                    .map(|e| e.url.clone())
                    .unwrap_or_else(|| self.url.clone());
                let y = self.page.as_ref().map(|p| p.scroll_y);
                self.nav_cache = cs_net::CacheMode::NoCache;
                let from = self.initiator();
                self.start_nav(&url, None, NavKind::Replace, y, from);
            }
            // (there is one history for the tab)
            Action::HistoryGo(n) => {
                let mut tree = self.frames.tree.borrow_mut();
                tree.send(TOP, Mail::Go(n));
            }
            Action::PushState { url, replace } => {
                let doc = self.doc_seq;
                let y = self.page.as_ref().map(|p| p.scroll_y).unwrap_or(0.0);
                if replace || self.history.is_empty() {
                    match self.history.get_mut(self.index) {
                        Some(e) => {
                            e.url = url.clone();
                            e.doc = doc;
                        }
                        None => self.history.push(HistEntry {
                            url: url.clone(),
                            scroll_y: y,
                            doc,
                            frame: None,
                            by: None,
                        }),
                    }
                } else {
                    if let Some(e) = self.history.get_mut(self.index) {
                        e.scroll_y = y;
                    }
                    self.history.truncate(self.index + 1);
                    self.history.push(HistEntry {
                        url: url.clone(),
                        scroll_y: y,
                        doc,
                        frame: None,
                        by: self.led_here(),
                    });
                    self.index = self.history.len() - 1;
                    self.note_push();
                }
                self.url = url;
                self.note_url();
                self.events.push(TabEvent::UrlChanged(self.url.clone()));
                self.loading_event();
            }
            Action::Focus(n) => self.focus_quietly(n),
            Action::Copy(text) => cs_api::push_copy(&mut self.events, text),
            Action::Activate(n, bits) => {
                let mods = Modifiers {
                    shift: bits & 1 != 0,
                    ctrl: bits & 2 != 0,
                    alt: bits & 4 != 0,
                    meta: bits & 8 != 0,
                };
                let tag = self
                    .page
                    .as_ref()
                    .and_then(|p| p.doc.tag(n))
                    .unwrap_or("")
                    .to_string();
                match tag.as_str() {
                    "a" | "area" => self.follow(n, mods),
                    "video" | "audio" => self.media_click(n),
                    "input" if self.input_type(n) == "file" => self.pick_files(n),
                    "input" | "select" => self.open_picker(n),
                    _ => {}
                }
            }
            Action::Submit { form, submitter } => self.submit_form(Some(form), submitter),
            Action::Invalid(n) => self.report_invalid(n),
            Action::Alert(message) => {
                if !self.may_show(DialogKind::Alert) {
                    return;
                }
                self.next_dialog += 1;
                let origin = self.own_origin();
                self.events.push(TabEvent::Dialog(DialogRequest {
                    id: self.next_dialog,
                    kind: DialogKind::Alert,
                    message,
                    origin,
                }));
            }
            Action::Permission(what) => self.ask_permission(what),
            Action::Notify { title, body } => self.notify(title, body),
            Action::NoDevices => self.events.push(TabEvent::Notice(
                "Cameras and microphones need Chromium: press E to open the page in it".into(),
            )),
            Action::OpenTab(url) => self.open_tab_from_page(url, false),
            Action::Window { win, url, replace } => self.navigate_window(win, &url, None, replace),
            Action::Close => self.events.push(TabEvent::CloseRequested),
            Action::PrepareScript(n) => {
                if let Some(p) = self.page.as_mut() {
                    p.inserted.insert(n);
                }
                self.prepare_script(n, false);
            }
            Action::LoadScript(n, url) => {
                if let (Some(p), Ok(u)) = (self.page.as_mut(), Url::parse(&url)) {
                    p.inserted.insert(n);
                    p.fetch_script(&self.fetcher, n, u);
                    p.async_scripts.push(n);
                }
            }
        }
    }

    // ------------------------------------------------------------ scripts

    /// Parse as far as possible, running scripts on the way; then run
    /// loaded async/deferred scripts and fire readiness events.
    pub(super) fn pump_scripts(&mut self) {
        let dpr = self.scale();
        for _ in 0..100_000 {
            let Some(p) = self.page.as_mut() else { return };
            match p.parse {
                ParseState::Done => break,
                ParseState::Blocked(n, since) => {
                    if let Some(res) = p.script_src.remove(&n) {
                        p.parse = ParseState::Parsing;
                        self.exec_external(n, res);
                    } else if since.elapsed() > SCRIPT_TIMEOUT {
                        p.parse = ParseState::Parsing;
                        let src = p.doc.attr(n, "src").unwrap_or("").to_string();
                        self.log(
                            LogLevel::Warn,
                            format!(
                                "Script {src} didn't load in {} s; parsing went on without it",
                                SCRIPT_TIMEOUT.as_secs()
                            ),
                        );
                    } else {
                        break;
                    }
                }
                ParseState::Parsing => {
                    let step = {
                        let crate::page::Page { parser, doc, .. } = &mut *p;
                        match parser.as_mut() {
                            Some(parser) => parser.run(doc),
                            None => Step::Done,
                        }
                    };
                    p.sync_resources(&self.fetcher, dpr);
                    self.sync_policy();
                    if self.js.as_ref().is_some_and(|j| j.custom_elements) {
                        self.js_task(|js| js.upgrade_parsed());
                    }
                    let Some(p) = self.page.as_mut() else { return };
                    match step {
                        Step::Script(n) => self.parser_script(n),
                        Step::Done => {
                            p.parse = ParseState::Done;
                            p.parser = None;
                            p.forget_early();
                            if p.title() != self.title {
                                self.title = p.title();
                                let t = if self.title.is_empty() {
                                    self.url.clone()
                                } else {
                                    self.title.clone()
                                };
                                self.events.push(TabEvent::TitleChanged(t));
                            }
                        }
                    }
                }
            }
        }
        self.pump_links();
        self.pump_modules();
        self.run_ready_scripts();
        self.check_ready_states();
    }

    fn may_inline(&mut self, n: NodeId, text: &str) -> bool {
        let p = self.page.as_mut();
        p.is_some_and(|p| p.may_inline(n, Inline::Script, text))
    }

    /// The page's policy is new, or a `<meta>` added to it: tell those who
    /// have a copy.
    pub(super) fn sync_policy(&mut self) {
        let Some(p) = self.page.as_mut() else { return };
        if !std::mem::take(&mut p.csp_changed) {
            return;
        }
        if let Some(js) = self.js.as_mut() {
            js.forbid_eval(p.csp.refuses_eval());
        }
        let mut tree = self.frames.tree.borrow_mut();
        tree.set_csp(self.frames.win, &p.csp);
    }

    fn parser_script(&mut self, n: NodeId) {
        if self.js.is_none() {
            return;
        }
        let Some(p) = self.page.as_ref() else { return };
        // not connected to the document (a template's contents): inert
        if p.doc.composed_ancestors(n).last() != Some(cs_dom::ROOT) {
            return;
        }
        match script_kind(&p.doc, n) {
            ScriptKind::Classic => {}
            ScriptKind::Module | ScriptKind::ImportMap => {
                if self.js.as_mut().is_some_and(|j| j.mark_started(n)) {
                    self.prepare_script(n, true);
                }
                return;
            }
            ScriptKind::Other => return,
        }
        if !self.js.as_mut().is_some_and(|j| j.mark_started(n)) {
            return;
        }
        let src = p.doc.attr(n, "src").map(str::to_string);
        let is_async = p.doc.attr(n, "async").is_some();
        let defer = p.doc.attr(n, "defer").is_some();
        match src {
            None => {
                let text = p.doc.text_content(n);
                if !self.may_inline(n, &text) {
                    return;
                }
                let Some(p) = self.page.as_ref() else { return };
                let file = format!("{}#inline", p.url.without_fragment());
                self.js_task(|js| js.run_script(&text, &file, Some(n)));
            }
            Some(src) => {
                let Ok(u) = p.base.join(src.trim()) else {
                    self.log(LogLevel::Warn, format!("Bad script URL: {src}"));
                    return;
                };
                let p = self.page.as_mut().unwrap();
                p.fetch_script(&self.fetcher, n, u);
                if is_async {
                    p.async_scripts.push(n);
                } else if defer {
                    p.deferred.push_back(n);
                } else {
                    p.parse = ParseState::Blocked(n, Instant::now());
                    p.load_ahead(&self.fetcher);
                }
            }
        }
    }

    fn exec_external(&mut self, n: NodeId, res: Result<String, String>) {
        let url = self
            .page
            .as_ref()
            .and_then(|p| {
                p.doc.attr(n, "src").map(|s| {
                    p.base
                        .join(s.trim())
                        .map(|u| u.to_string())
                        .unwrap_or_else(|_| s.to_string())
                })
            })
            .unwrap_or_default();
        match res {
            Ok(text) => {
                self.js_task(|js| {
                    js.run_script(&text, &url, Some(n));
                    js.simple(Some(n), "load", false, false);
                });
            }
            Err(e) => {
                self.log(LogLevel::Warn, format!("Failed to load script {url}: {e}"));
                self.js_task(|js| js.simple(Some(n), "error", false, false));
            }
        }
    }

    /// A module script or an import map, found by the parser or inserted
    /// by a script (already marked as started). Module scripts never block
    /// the parser: they join the deferred queue, or the async one with
    /// `async` or when a script inserted them.
    fn prepare_script(&mut self, n: NodeId, parser_inserted: bool) {
        let Some(p) = self.page.as_ref() else { return };
        let kind = script_kind(&p.doc, n);
        let src = p.doc.attr(n, "src").map(str::to_string);
        let text = p.doc.text_content(n);
        let base = p.base.clone();
        let is_async = !parser_inserted || p.doc.attr(n, "async").is_some();
        if src.is_none() && !self.may_inline(n, &text) {
            self.js_task(|js| js.simple(Some(n), "error", false, false));
            return;
        }
        match kind {
            ScriptKind::ImportMap => {
                if src.is_some() {
                    self.log(
                        LogLevel::Error,
                        "External import maps are not supported: <script type=importmap> must be inline".into(),
                    );
                    self.js_task(|js| js.simple(Some(n), "error", false, false));
                    return;
                }
                self.js_task(|js| js.add_import_map(&text, &base));
            }
            ScriptKind::Module => {
                let url = match &src {
                    None => None,
                    Some(s) => match base.join(s.trim()) {
                        Ok(u) => Some(u),
                        Err(_) => {
                            self.log(LogLevel::Warn, format!("Bad script URL: {s}"));
                            self.js_task(|js| js.simple(Some(n), "error", false, false));
                            return;
                        }
                    },
                };
                if let (Some(u), Some(p)) = (&url, self.page.as_mut()) {
                    let ok = p.element_may(n, Use::Script, u, false);
                    if !p.noted(ok) {
                        self.js_task(|js| js.simple(Some(n), "error", false, false));
                        return;
                    }
                    if let Some(want) = p.doc.attr(n, "integrity") {
                        p.integrity.insert(u.to_string(), want.to_string());
                    }
                }
                self.js_task(|js| js.prepare_module_script(n, url.as_ref(), &text, &base));
                let Some(p) = self.page.as_mut() else { return };
                if is_async {
                    p.async_scripts.push(n);
                } else {
                    p.deferred.push_back(n);
                }
                // start fetching the graph now, while parsing goes on
                self.pump_modules();
            }
            ScriptKind::Classic | ScriptKind::Other => {}
        }
    }

    /// Fire `load` and `error` at `<link>`s that finished. Loaders of
    /// late CSS chunks wait for these before they go on.
    fn pump_links(&mut self) {
        let done = self
            .page
            .as_mut()
            .map(|p| std::mem::take(&mut p.link_events));
        for (n, ok) in done.unwrap_or_default() {
            let ty = if ok { "load" } else { "error" };
            if self.js_wants(ty) {
                self.js_task(|js| js.simple(Some(n), ty, false, false));
            }
        }
    }

    /// Move module loading forward: hand module files that arrived to the
    /// VM (which compiles them and finds what else each graph needs) and
    /// fetch what it asks for. Graphs that are complete become runnable
    /// module scripts or settle their `import()` promise.
    pub(super) fn pump_modules(&mut self) {
        for _ in 0..16 {
            let arrived = self
                .page
                .as_mut()
                .map(|p| std::mem::take(&mut p.module_src))
                .unwrap_or_default();
            let dirty = self.js.as_ref().is_some_and(|j| j.modules_pending);
            if arrived.is_empty() && !dirty {
                return;
            }
            if self.js_task(|js| js.modules_pump(arrived)).is_none() {
                return;
            }
            let want = self
                .js
                .as_mut()
                .map(|j| j.take_module_fetches())
                .unwrap_or_default();
            for (url, kind) in want {
                let warn = self
                    .page
                    .as_mut()
                    .and_then(|p| p.fetch_module(&self.fetcher, url, kind));
                if let Some(w) = warn {
                    self.log(LogLevel::Warn, w);
                }
            }
        }
    }

    /// Tell scripts what became of their requests (`fetch`, XHR), each
    /// piece of news in a task of its own.
    pub(super) fn pump_requests(&mut self) {
        for _ in 0..8 {
            let Some(js) = self.js.as_mut() else { return };
            let events = js.take_request_events();
            if events.is_empty() {
                return;
            }
            for e in events {
                self.js_task(|js| js.request_event(e));
            }
        }
    }

    /// Deliver what message ports, WebSockets and workers sent, but let the page draw and take
    /// input between long runs of messages.
    pub(super) fn pump_messages(&mut self) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(8)
            && self
                .js
                .as_ref()
                .is_some_and(|js| js.messages_ready() || js.sockets_ready() || js.workers_ready())
            && self.js_task(|js| js.deliver_message() | js.socket_event() | js.worker_event())
                == Some(true)
        {}
    }

    /// `localStorage`: save what changed (not more often than the store
    /// allows) and fire `storage` events for changes other tabs made to
    /// this page's site.
    pub(super) fn pump_storage(&mut self) {
        let (changes, errors) = {
            let mut store = self
                .shared
                .storage
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let errors = match store.flush_due() {
                Some(at) if at <= Instant::now() => store.flush(),
                _ => Vec::new(),
            };
            let seq = store.seq();
            // (the page's key is worked out only when there is news: it takes
            // a search of the list of domains, and every frame of the page
            // comes by here over and over)
            let origin = (seq != self.storage_seen)
                .then(|| self.page.as_ref().and_then(|p| p.origin.storage_key()))
                .flatten();
            let changes = match &origin {
                Some(o) => store.changes_for(self.storage_seen, o, self.tab_id),
                None => Vec::new(),
            };
            self.storage_seen = seq;
            (changes, errors)
        };
        for e in errors {
            self.log(LogLevel::Warn, e);
        }
        for c in changes {
            self.js_task(|js| js.storage_event(&c));
        }
    }

    /// Can the queued script `n` run: did its classic source arrive, or
    /// its module graph settle?
    fn script_ready(&mut self, n: NodeId) -> bool {
        if self
            .page
            .as_ref()
            .is_some_and(|p| p.script_src.contains_key(&n))
        {
            return true;
        }
        match self.js.as_mut() {
            Some(j) => j.module_script_settled(n),
            // JavaScript failed meanwhile: nothing will run, don't hold the page
            None => true,
        }
    }

    fn run_queued_script(&mut self, n: NodeId) {
        if let Some(res) = self.page.as_mut().and_then(|p| p.script_src.remove(&n)) {
            return self.exec_external(n, res);
        }
        let external = self
            .page
            .as_ref()
            .is_some_and(|p| p.doc.attr(n, "src").is_some());
        match self.js.as_mut().and_then(|j| j.take_module_script(n)) {
            Some(GraphState::Ready(id)) => {
                self.js_task(|js| {
                    js.run_module(id, "module script");
                    if external {
                        js.simple(Some(n), "load", false, false);
                    }
                });
            }
            // a file of the graph didn't load (logged when it failed)
            Some(GraphState::Failed(ModError::Fetch(..))) => {
                self.js_task(|js| js.simple(Some(n), "error", false, false));
            }
            Some(GraphState::Failed(ModError::Syntax(text))) => {
                self.log(LogLevel::Error, format!("Uncaught {text}"));
            }
            Some(GraphState::Failed(ModError::Resolve(msg))) => {
                self.log(LogLevel::Error, format!("Uncaught TypeError: {msg}"));
            }
            None => {}
        }
    }

    fn run_ready_scripts(&mut self) {
        loop {
            let queued = match self.page.as_ref() {
                Some(p) => p.async_scripts.clone(),
                None => return,
            };
            let Some(n) = queued.into_iter().find(|&n| self.script_ready(n)) else {
                break;
            };
            if let Some(p) = self.page.as_mut() {
                p.async_scripts.retain(|&x| x != n);
            }
            self.run_queued_script(n);
        }
        loop {
            let Some(p) = self.page.as_ref() else { return };
            if p.parse != ParseState::Done {
                break;
            }
            let Some(&n) = p.deferred.front() else { break };
            if !self.script_ready(n) {
                break;
            }
            if let Some(p) = self.page.as_mut() {
                p.deferred.pop_front();
            }
            self.run_queued_script(n);
        }
    }

    pub(super) fn check_ready_states(&mut self) {
        self.sync_frames();
        let frames = self.frames_loading();
        let Some(p) = self.page.as_mut() else { return };
        if p.parse == ParseState::Done && p.deferred.is_empty() && !p.dcl_fired {
            p.dcl_fired = true;
            p.ready = Ready::Interactive;
            self.js_task(|js| {
                js.simple(Some(ROOT), "readystatechange", false, false);
                js.simple(Some(ROOT), "DOMContentLoaded", true, false);
            });
        }
        let Some(p) = self.page.as_mut() else { return };
        if p.dcl_fired && !p.load_fired && !p.loading() && !frames && p.async_scripts.is_empty() {
            p.load_fired = true;
            p.ready = Ready::Complete;
            self.js_task(|js| {
                js.simple(Some(ROOT), "readystatechange", false, false);
                js.simple(None, "load", false, false);
                js.simple(None, "pageshow", false, false);
            });
        }
    }

    /// The parser is waiting for a script (for `next_wakeup`).
    pub(super) fn script_deadline(&self) -> Option<Instant> {
        match self.page.as_ref()?.parse {
            ParseState::Blocked(_, since) => Some(since + SCRIPT_TIMEOUT),
            _ => None,
        }
    }

    // ------------------------------------------------------------ timers

    /// Go on with promise jobs that took more than a turn. False while
    /// some are left: no other task of the page may start before them.
    pub(super) fn pump_jobs(&mut self) -> bool {
        if self.js.as_ref().is_some_and(|j| j.jobs_left) {
            self.js_task(|js| js.resume_jobs());
        }
        !self.js.as_ref().is_some_and(|j| j.jobs_left)
    }

    pub(super) fn pump_timers(&mut self) {
        let now = Instant::now();
        if self
            .js
            .as_ref()
            .and_then(|j| j.next_due)
            .is_some_and(|t| t <= now)
        {
            self.js_task(|js| js.fire_timers(now));
        }
    }

    pub(super) fn pump_frames(&mut self) {
        if self
            .js
            .as_ref()
            .is_some_and(|j| j.frames_pending && j.last_frame.elapsed() >= FRAME)
            && self.animates()
        {
            self.js_task(|js| js.run_frames());
        }
    }

    /// Fire `load` and `error` at images that finished.
    pub(super) fn pump_images(&mut self) {
        let done = self.page.as_mut().map(|p| p.take_image_events());
        for (n, ok) in done.unwrap_or_default() {
            let ty = if ok { "load" } else { "error" };
            if self.js_wants(ty) {
                self.js_task(|js| js.simple(Some(n), ty, false, false));
            }
        }
    }

    /// Bring audio and video up to the present and, if they are `idle`,
    /// tell scripts about it.
    pub(super) fn pump_media(&mut self, idle: bool) {
        let tools = crate::media::Tools {
            client: self.shared.client.clone(),
            waker: self.shared.waker.clone(),
        };
        let (vw, vh) = self.css_size();
        let (scale, focus) = (self.scale(), self.focus);
        let active = self.active && !self.is_hidden();
        let cell = self.text.as_ref().map(|t| t.cells.width as f32 / scale);
        let Some(p) = self.page.as_mut() else { return };
        p.media_look(focus, cell);
        p.tick_media(&tools, active, scale, vw, vh);
        let warnings = p.media.take_warnings();
        let events = if idle {
            p.media.take_events()
        } else {
            Vec::new()
        };
        for w in warnings {
            self.log(LogLevel::Warn, w);
        }
        for (n, ty) in events {
            // (the first ones settle promises, too)
            let for_play =
                matches!(ty, "playing" | "pause" | "emptied" | "error") || ty.starts_with('\0');
            if for_play && self.js_on() || self.js_wants(ty) {
                self.js_task(|js| js.media_event(n, ty));
            }
        }
    }

    pub(super) fn media_click(&mut self, n: NodeId) {
        if let Some(p) = self.page.as_mut() {
            p.media_click(n);
        }
    }

    /// Is `document.fonts.ready` due? (A hidden page has no layout to
    /// wait for.)
    fn fonts_due(&self) -> bool {
        self.page
            .as_ref()
            .is_some_and(|p| p.fonts_awaited && (p.fonts_settled() || self.is_hidden()))
    }

    pub(super) fn pump_fonts(&mut self) {
        if self.fonts_due() {
            if let Some(p) = self.page.as_mut() {
                p.fonts_awaited = false;
            }
            self.js_task(|js| js.fonts_ready());
        }
    }

    /// What the page's geometry is now, once it is laid out.
    fn geometry(&self) -> Option<crate::js::geometry::Key> {
        let p = self.page.as_ref()?;
        let (vw, vh) = self.css_size();
        (p.rendered && !p.needs_style() && !p.needs_layout())
            .then_some((p.moves, [p.scroll_x, p.scroll_y, vw, vh]))
    }

    /// When resize and intersection observers have to run next.
    fn observers_due(&self) -> Option<Instant> {
        self.js.as_ref()?.observers.due(self.geometry()?)
    }

    /// Run the page's observers if its geometry changed since they last
    /// ran; true when they ran.
    pub(super) fn pump_observers(&mut self) -> bool {
        if self.observers_due().is_none_or(|t| t > Instant::now()) {
            return false;
        }
        let Some(now) = self.geometry() else {
            return false;
        };
        self.js_task(|js| js.run_observers(now)).is_some()
    }

    /// When timers, animation frames or observers need the tab next.
    pub(super) fn js_wakeup(&self) -> Option<Instant> {
        let js = self.js.as_ref()?;
        if self
            .page
            .as_ref()
            .is_some_and(|p| !p.link_events.is_empty())
        {
            return Some(Instant::now());
        }
        if js.jobs_left
            || js.modules_pending
            || js.requests_ready()
            || js.messages_ready()
            || js.sockets_ready()
            || js.workers_ready()
        {
            // for their pumps
            return Some(Instant::now());
        }
        if self.fonts_due() || self.page.as_ref().is_some_and(|p| p.image_events_due()) {
            return Some(Instant::now());
        }
        let frame = (js.frames_pending && self.animates()).then(|| js.last_frame + FRAME);
        let deadline = self.script_deadline();
        [js.next_due, frame, deadline, self.observers_due()]
            .into_iter()
            .flatten()
            .min()
    }

    // ------------------------------------------------------------ helpers for input

    /// Is JavaScript running on this page?
    pub(super) fn js_on(&self) -> bool {
        self.js.is_some() && self.page.is_some()
    }

    /// Does something listen for `ty` (a listener, a handler property or an
    /// inline `on…` attribute)?
    pub(super) fn js_wants(&mut self, ty: &str) -> bool {
        if !self.js_on() {
            return false;
        }
        if self
            .page
            .as_ref()
            .is_some_and(|p| p.inline_handlers.contains(ty))
        {
            return true;
        }
        self.js.as_mut().is_some_and(|j| j.wants(ty))
    }

    /// The element for an event target (text nodes dispatch on their parent).
    pub(super) fn event_target(&self, n: Option<NodeId>) -> Option<NodeId> {
        let p = self.page.as_ref()?;
        let n = n?;
        if p.doc.is_element(n) {
            Some(n)
        } else {
            // (text directly in a shadow root: the host)
            let parent = p.doc.parent(n)?;
            let parent = p.doc.shadow_host(parent).unwrap_or(parent);
            Some(parent).filter(|&x| p.doc.is_element(x))
        }
    }

    /// Change focus without firing events (JavaScript already did).
    pub(super) fn focus_quietly(&mut self, n: Option<NodeId>) {
        let saved = self.js.take();
        self.set_focus(n);
        self.js = saved;
        if n.is_some() {
            self.focus_value = n.map(|f| self.value_of(f));
        }
    }

    /// Run a `javascript:` URL in the page.
    pub(super) fn run_js_url(&mut self, url: &str) -> bool {
        // a frame without scripts so far
        let may = self.page.as_ref().is_some_and(|p| p.sandbox.scripts);
        if self.js.is_none() && self.is_framed() && may && self.javascript_enabled() {
            self.start_js();
            if let Some(p) = self.page.as_mut() {
                p.csp_changed = true;
            }
            self.sync_policy();
        }
        if !self.js_on() {
            return false;
        }
        let code = cs_net::url::percent_decode_str(
            url.trim_start_matches(|c: char| c != ':')
                .trim_start_matches(':'),
        );
        if let Some(p) = self.page.as_mut() {
            let ok = p.csp.allows_inline(Inline::Url, &code, None);
            if !p.noted(ok) {
                return true;
            }
        }
        self.js_task(|js| js.run_js_url(&code));
        true
    }
}
