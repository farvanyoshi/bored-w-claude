//! Frames: each `<iframe>` of the page is a tab core of its own, held by
//! the core of the page around it. This part starts, feeds and ends them,
//! gives them their place, passes input down and events up, and reads
//! their mail. What they may do is decided in [`crate::frame`].
//!
//! A page's frames run after the page itself, one after the other. A
//! failure in one ends that frame only; the tab's memory budget and the
//! time of a turn are shared by all of them.

use super::asking::Question;
use super::*;
use cs_api::DialogKind;
use cs_mem::LeanSort;
use cs_net::http::ReferrerPolicy;
use cs_net::http::Response;
use cs_paint::PaintOptions;

use crate::csp::{may_be_framed, Csp};
use crate::frame::{Dest, Initiator, Mail, Post, Tree, WinId, TOP};
use crate::js::TASK_BUDGET;
use crate::origin::{Origin, Sandbox};

/// Requests of one frame at once.
const FRAME_FETCHES: usize = 6;
/// Letters read per turn; the rest waits for the next.
const MAIL_PER_TURN: usize = 100;
/// `loading=lazy` frames load when this many screens away.
const LAZY_SCREENS: f32 = 2.0;
/// The size of a frame before it is laid out.
const DEFAULT_SIZE: (f32, f32) = (300.0, 150.0);

/// A frame of the page.
pub(super) struct Kid {
    /// Its element.
    pub node: NodeId,
    pub win: WinId,
    pub core: Box<TabCore>,
    /// The `name` attribute last seen.
    name: Option<String>,
    /// To be loaded once it is near the screen.
    lazy: bool,
    /// The document (`TabCore::doc_seq`) the element had its `load` event
    /// for.
    loaded: u64,
    /// Where its corner is in the window (device pixels).
    at: (f32, f32),
}

/// What a frame's page left to the page around it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Spill {
    Scroll(f32, f32),
    /// Tab went past the last thing to focus (or back past the first).
    Tab(bool),
    Escape,
}

/// What decides whether the frames have to be placed again.
type PlaceKey = (u64, [f32; 5], usize, bool, bool);

/// A core's frames, and what it is told as a frame itself.
pub(super) struct Frames {
    pub tree: Rc<RefCell<Tree>>,
    pub win: WinId,
    pub kids: Vec<Kid>,
    /// `Page::synced_version` when the kids were last matched to it.
    synced: Option<u64>,
    /// Elements that couldn't get a frame.
    refused: HashSet<NodeId>,
    placed: Option<PlaceKey>,
    /// The frame under the pointer, and the one a button went down in.
    over: Option<NodeId>,
    grab: Option<NodeId>,
    /// Where the next turn starts, after one that ran out of time.
    next: usize,

    /// As a frame: its size in CSS px. None for the tab's own page.
    size: Option<(f32, f32)>,
    /// The sandbox its element puts it in.
    sandbox: Sandbox,
    /// Is any of it on the screen?
    visible: bool,
    /// Does what the user types go to this page (or a frame in it)?
    pub has_focus: bool,
    /// The page asked for the focus; true if it needs no permission.
    wants_focus: Option<bool>,
    pub spill: Option<Spill>,
    /// To be loaded again from the element's attributes.
    reload: bool,
    /// The document that replaces this one without a request, at the next
    /// turn: whoever asked for it may still be at work in this one.
    pub(super) leaving: Option<Leaving>,
}

/// See [`Frames::leaving`].
pub(super) struct Leaving {
    url: Url,
    kind: NavKind,
    restore: Option<f32>,
    from: Option<Initiator>,
    /// Why it isn't shown, if it may not be.
    refused: Option<String>,
}

impl Default for Frames {
    fn default() -> Frames {
        Frames {
            tree: Rc::default(),
            win: TOP,
            kids: Vec::new(),
            synced: None,
            refused: HashSet::new(),
            placed: None,
            over: None,
            grab: None,
            next: 0,
            size: None,
            sandbox: Sandbox::default(),
            visible: true,
            has_focus: true,
            wants_focus: None,
            spill: None,
            reload: false,
            leaving: None,
        }
    }
}

/// Paint the page of the frame element `n`.
pub(super) fn show_kid(
    kids: &[Kid],
    n: NodeId,
    scale: f32,
    draw: &mut dyn FnMut(&cs_layout::LayoutResult, &PaintOptions),
) {
    if let Some(k) = kids.iter().find(|k| k.node == n) {
        k.core.show(scale, draw);
    }
}

/// Does showing this page take a VM? Most frames of a page that has many
/// are small and without scripts.
fn needs_scripts(html: &str) -> bool {
    let b = html.as_bytes();
    let at = |i: usize, w: &str| {
        b.get(i..i + w.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(w.as_bytes()))
    };
    (0..b.len()).any(|i| match b[i] {
        b'<' => at(i, "<script") || at(i, "<noscript"),
        b'j' | b'J' => at(i, "javascript:"),
        // on…= after a space, a quote or a slash
        b'o' | b'O' if i > 0 && at(i, "on") => {
            let word = b[i..].iter().take_while(|c| c.is_ascii_alphabetic());
            let end = i + word.count();
            let next = b[end..].iter().find(|c| !c.is_ascii_whitespace());
            next == Some(&b'=') && !b[i - 1].is_ascii_alphanumeric()
        }
        _ => false,
    })
}

/// The page shown instead of one that may not be in the frame.
fn refused_page(url: &str, why: &str) -> String {
    format!(
        "<!doctype html><body style=\"font:14px sans-serif;margin:1em;color:#555;background:#eee\">\
         <p>This page can’t be shown here.</p><p><a target=\"_blank\" href=\"{}\">Open it in a new tab</a></p>\
         <p style=\"font-size:12px\">{}</p>",
        esc(url),
        esc(why)
    )
}

impl TabCore {
    pub(super) fn is_framed(&self) -> bool {
        self.frames.size.is_some()
    }

    /// Size of the frame in CSS px, if the page is in one.
    pub(super) fn frame_size(&self) -> Option<(f32, f32)> {
        self.frames.size
    }

    /// The core of a frame of this page.
    fn new_kid(&self, win: WinId) -> TabCore {
        let frames = Frames {
            tree: self.frames.tree.clone(),
            win,
            size: Some(DEFAULT_SIZE),
            has_focus: false,
            ..Frames::default()
        };
        let viewport = Viewport {
            width: 1,
            height: 1,
            scale: self.scale(),
        };
        let mut c = TabCore::build(self.shared.clone(), viewport, FRAME_FETCHES, frames);
        c.session = self.session.clone();
        c.clock = self.clock.clone();
        c.text = self
            .text
            .as_ref()
            .map(|t| TextMode::new(t.cells, self.scale(), &self.shared.fonts));
        c
    }

    pub(super) fn kid(&self, n: NodeId) -> Option<&Kid> {
        self.frames.kids.iter().find(|k| k.node == n)
    }

    /// The frame that has the focus.
    pub(super) fn focused_kid(&self) -> Option<NodeId> {
        self.focus.filter(|&n| self.kid(n).is_some())
    }

    /// Run `f` on the frame of element `n` as a step of its own: a failure
    /// in it ends the frame, not the page.
    pub(super) fn with_kid<R>(
        &mut self,
        n: NodeId,
        f: impl FnOnce(&mut TabCore) -> R,
    ) -> Option<R> {
        let mut kids = std::mem::take(&mut self.frames.kids);
        let done = kids.iter_mut().find(|k| k.node == n).map(|k| {
            let outer = IN_TAB.with(|c| c.replace(false));
            let r = k.core.contained(f);
            IN_TAB.with(|c| c.set(outer));
            (r, std::mem::take(&mut k.core.events))
        });
        // (what a frame does can't reach the page it is in)
        self.frames.kids = kids;
        let (r, events) = done?;
        self.adopt(n, events);
        r
    }

    /// Pass on the events of the frame of `n` that concern the tab.
    fn adopt(&mut self, n: NodeId, events: Vec<TabEvent>) {
        let types = self.focus == Some(n) && self.kid(n).is_some_and(|k| k.core.frames.has_focus);
        for e in events {
            match e {
                TabEvent::Cursor(c) if self.frames.over == Some(n) => self.cursor = c,
                TabEvent::Dialog(d) => {
                    self.adopt_dialog(n, d);
                    continue;
                }
                TabEvent::DialogGone(id) => {
                    self.withdraw(|q| matches!(q, Question::Kid(k, i) if *k == n && *i == id));
                    continue;
                }
                TabEvent::EditableFocus(_) if types => {}
                TabEvent::Console { .. }
                | TabEvent::OpenTab { .. }
                | TabEvent::StatusText(_)
                | TabEvent::Notification { .. }
                | TabEvent::Notice(_)
                | TabEvent::Download(_) => {}
                // the rest is about pages, and a frame's isn't the tab's
                _ => continue,
            }
            self.events.push(e);
        }
    }

    // ------------------------------------------------------------ documents

    /// The current page as the source of a navigation.
    pub(super) fn initiator(&self) -> Option<Initiator> {
        self.page.as_ref().map(|p| Initiator {
            origin: p.origin.clone(),
            csp: p.csp.clone(),
            base: p.base.clone(),
        })
    }

    /// Whose the document at `url` is and what it may do. `r` is the
    /// response it came in; without policies there (`about:`, `data:`,
    /// `blob:`) it has those of the page `from`, which made it.
    pub(super) fn init_for(
        &self,
        url: &Url,
        from: Option<&Initiator>,
        r: Option<&Response>,
    ) -> DocInit {
        let mut init = DocInit::of(url);
        init.csp = r.map(|r| Csp::from_headers(&r.headers)).unwrap_or_default();
        if !self.is_framed() {
            init.sandbox = init.csp.sandbox();
        } else {
            let around = self.frames.tree.borrow().around(self.frames.win);
            let about = url.scheme == "about";
            let of = match from {
                Some(f) if about => Some(&f.origin),
                _ => around.first(),
            };
            if let Some(o) = of {
                init.origin = o.framed(url);
            }
            if let Some(f) = from {
                if matches!(url.scheme.as_str(), "about" | "data" | "blob") {
                    init.csp = f.csp.clone();
                    init.origin.referrer = f.origin.referrer;
                }
                if about {
                    init.base = Some(f.base.clone());
                }
            }
            init.sandbox = self.frames.sandbox.and(init.csp.sandbox());
        }
        if let Some(r) = r.filter(|_| !matches!(url.scheme.as_str(), "data" | "blob")) {
            init.origin.space = r.space;
        }
        init.origin.reads_files = self.shared.opts.file_access;
        if let Some(p) = r.and_then(|r| ReferrerPolicy::from_headers(&r.headers)) {
            init.origin.referrer = p;
        }
        if !init.sandbox.same_origin {
            init.origin = init.origin.into_opaque();
        }
        init
    }

    /// Should a document `html` get a VM?
    pub(super) fn runs_scripts(&self, html: &str, sandbox: Sandbox) -> bool {
        self.javascript_enabled() && sandbox.scripts && (!self.is_framed() || needs_scripts(html))
    }

    /// The request of a frame's navigation: made by, and cached for, the
    /// pages around it.
    pub(super) fn frame_request(&self, req: &mut Request, from: Option<&Initiator>) {
        let around = self.frames.tree.borrow().around(self.frames.win);
        if let Some(o) = around.first() {
            o.sign(req);
            req.partition = Some(o.framed(&req.url).partition());
            req.from = from.map(|f| f.origin.space).min(req.from).or(req.from);
        }
    }

    /// What a frame does with an address before anything is requested;
    /// true if there is nothing left to do.
    pub(super) fn frame_took(
        &mut self,
        u: &Url,
        kind: NavKind,
        restore: Option<f32>,
        from: &Option<Initiator>,
    ) -> bool {
        // (srcdoc: from its history)
        if u.scheme == "about" && u.path == "srcdoc" {
            self.frames.reload = true;
            return true;
        }
        let refused = match u.scheme.as_str() {
            "about" => None,
            _ => match self
                .frames
                .tree
                .borrow()
                .may_load(self.frames.win, u, false)
            {
                Ok(()) => return false,
                Err(why) => Some(why),
            },
        };
        self.nav = None;
        self.frames.leaving = Some(Leaving {
            url: u.clone(),
            kind,
            restore,
            from: from.clone(),
            refused,
        });
        // a frame that has no document yet gets this one at once
        if self.page.is_none() {
            self.leave();
        }
        true
    }

    /// Put the document that is waiting in the place of this one.
    pub(super) fn leave(&mut self) {
        let Some(l) = self.frames.leaving.take() else {
            return;
        };
        if let Some(why) = l.refused {
            return self.refuse(&l.url, &why, l.kind);
        }
        let init = self.init_for(&l.url, l.from.as_ref(), None);
        let how = Arrival {
            kind: l.kind,
            restore: l.restore,
            ..Arrival::default()
        };
        self.commit(l.url, "", init, how);
    }

    /// May the response be shown in this frame?
    pub(super) fn frame_shows(&self, r: &Response) -> Result<(), String> {
        let tree = self.frames.tree.borrow();
        tree.may_load(self.frames.win, &r.url, r.redirected)?;
        may_be_framed(&r.headers, &r.url, &tree.around(self.frames.win))
    }

    /// Say in the frame that `url` isn't shown.
    pub(super) fn refuse(&mut self, url: &Url, why: &str, kind: NavKind) {
        self.log(cs_api::LogLevel::Error, why.to_string());
        let mut init = DocInit::of(url);
        init.origin = init.origin.into_opaque();
        init.sandbox.scripts = false;
        let how = Arrival {
            kind,
            ..Arrival::default()
        };
        let html = refused_page(&url.to_string(), why);
        self.commit(url.clone(), &html, init, how);
    }

    /// Before the document `url` replaces the current one.
    pub(super) fn frames_leave(&mut self, url: &Url, init: &DocInit) {
        let f = &mut self.frames;
        f.leaving = None;
        f.kids.clear();
        f.refused.clear();
        (f.synced, f.placed, f.over, f.grab) = (None, None, None, None);
        f.tree.borrow_mut().set_document(
            f.win,
            url,
            &init.origin,
            &init.csp,
            init.sandbox,
            self.doc_seq == 0,
        );
    }

    /// The current page failed: its frames go with it.
    pub(super) fn frames_failed(&mut self) {
        let f = &mut self.frames;
        f.kids.clear();
        (f.synced, f.placed, f.over, f.grab) = (None, None, None, None);
        // (not borrowed: nothing that borrows it can fail)
        if let Ok(mut t) = f.tree.try_borrow_mut() {
            t.close_kids(f.win);
        }
    }

    /// The frame's history got an entry: so does the tab's.
    pub(super) fn note_push(&mut self) {
        if self.is_framed() {
            let mut t = self.frames.tree.borrow_mut();
            t.steps.push(self.frames.win);
        }
    }

    /// The address changed without a new document.
    pub(super) fn note_url(&mut self) {
        if let Some(p) = &self.page {
            let mut t = self.frames.tree.borrow_mut();
            t.set_url(self.frames.win, &p.url);
        }
    }

    /// Match the frames to the page's `<iframe>` elements: start those
    /// that are new, end those that are gone, load those that got a source.
    pub(super) fn sync_frames(&mut self) {
        let Some(p) = self.page.as_mut() else { return };
        let set = std::mem::take(&mut p.frame_sources);
        if self.frames.synced == Some(p.synced_version) && set.is_empty() {
            return;
        }
        self.frames.synced = Some(p.synced_version);
        let nodes = p.frames.clone();
        let tree = self.frames.tree.clone();
        let win = self.frames.win;
        if nodes.is_empty() && tree.borrow().kids(win).is_empty() {
            return;
        }
        let gone = tree.borrow_mut().sort_kids(win, &nodes);
        for g in gone {
            tree.borrow_mut().close(g);
            self.frames.kids.retain(|k| k.win != g);
        }
        for n in nodes {
            let attr = |k: &str| {
                let p = self.page.as_ref()?;
                p.doc.attr(n, k).map(str::to_string)
            };
            let name = attr("name");
            if let Some(k) = self.frames.kids.iter_mut().find(|k| k.node == n) {
                if k.name != name {
                    let v = name.as_deref().unwrap_or_default();
                    tree.borrow_mut().set_name(k.win, v);
                    k.name = name;
                }
                if set.contains(&n) {
                    self.load_kid(n);
                }
                continue;
            }
            let opened = tree.borrow_mut().open(
                win,
                n,
                name.as_deref().unwrap_or_default(),
                attr("sandbox").as_deref(),
            );
            let id = match opened {
                Ok(id) => id,
                Err(why) => {
                    if self.frames.refused.is_empty() {
                        self.log(cs_api::LogLevel::Warn, why);
                    }
                    self.frames.refused.insert(n);
                    continue;
                }
            };
            let lazy = attr("loading").is_some_and(|l| l.trim().eq_ignore_ascii_case("lazy"))
                && attr("srcdoc").is_none()
                && attr("src").is_some();
            let kid = Kid {
                node: n,
                win: id,
                core: Box::new(self.new_kid(id)),
                name,
                lazy,
                loaded: 0,
                at: (0.0, 0.0),
            };
            self.frames.kids.push(kid);
            self.frames.placed = None;
            if !lazy {
                self.load_kid(n);
            }
        }
    }

    /// Load the frame of `n` as its attributes say.
    fn load_kid(&mut self, n: NodeId) {
        let (Some(p), Some(from)) = (self.page.as_ref(), self.initiator()) else {
            return;
        };
        let sandbox = Sandbox::of_frame(p.doc.attr(n, "sandbox"), p.sandbox);
        let srcdoc = p.doc.attr(n, "srcdoc").map(str::to_string);
        let policy = p.doc.attr(n, "referrerpolicy");
        let policy = policy.and_then(ReferrerPolicy::parse);
        let src = p.doc.attr(n, "src").unwrap_or("").trim().to_string();
        let url = match p.base.join(&src) {
            Ok(u) if !src.is_empty() => u.to_string(),
            _ => "about:blank".into(),
        };
        if let Some(k) = self.frames.kids.iter_mut().find(|k| k.node == n) {
            k.lazy = false;
        }
        self.with_kid(n, |c| {
            c.frames.sandbox = sandbox;
            // the element's first document, and what replaces one that
            // hasn't loaded, is no step in the history
            let kind = if c.frame_done() && c.doc_seq > 0 {
                NavKind::Push
            } else {
                NavKind::Replace
            };
            if let Some(html) = srcdoc {
                c.nav = None;
                let u = Url::parse("about:srcdoc").expect("a valid URL");
                let init = c.init_for(&u, Some(&from), None);
                let how = Arrival {
                    kind,
                    ..Arrival::default()
                };
                c.commit(u, &html, init, how);
                return;
            }
            if url.starts_with("javascript:") && c.page.is_none() {
                let blank = Url::parse("about:blank").expect("a valid URL");
                c.frame_took(&blank, NavKind::Replace, None, &Some(from.clone()));
            }
            let mut from = from;
            if let Some(p) = policy {
                from.origin.referrer = p;
            }
            c.start_nav(&url, None, kind, None, Some(from));
        });
    }

    // ------------------------------------------------------------ a turn

    /// Has the frame shown its page, with all that belongs to it?
    fn frame_done(&self) -> bool {
        self.nav.is_none()
            && self.frames.leaving.is_none()
            && self
                .page
                .as_ref()
                .is_some_and(|p| p.load_fired && !p.loading())
            && !self.frames_loading()
    }

    /// Is a frame that the page's `load` event waits for still loading?
    pub(super) fn frames_loading(&self) -> bool {
        self.frames
            .kids
            .iter()
            .any(|k| !k.lazy && !k.core.frame_done())
    }

    /// Give the frames their place and size.
    fn place_kids(&mut self) {
        let Some(p) = self.page.as_ref().filter(|p| p.rendered) else {
            return;
        };
        let (vw, vh) = self.css_size();
        let s = self.scale();
        let shown = self.active && self.frames.visible;
        let nums = [p.scroll_x, p.scroll_y, vw, vh, s];
        let n = self.frames.kids.len();
        let key = (p.moves, nums, n, shown, self.text.is_some());
        if self.frames.placed == Some(key) {
            return;
        }
        self.frames.placed = Some(key);
        // where the boxes are on the page, and the size of their content
        let boxes = p.layout.element_boxes();
        let mut content = HashMap::new();
        p.layout.walk(&mut |f| {
            if let (FragKind::Embed, Some(n)) = (&f.kind, f.node) {
                content.insert(n, (f.content_box(), f.rect));
            }
        });
        let (sx, sy) = (p.scroll_x, p.scroll_y);
        let cells = self.text.as_ref().map(|t| t.cells);
        let mut near = Vec::new();
        let mut placed = Vec::new();
        for k in &mut self.frames.kids {
            let (Some((c, r)), Some(&(b, fixed))) = (content.get(&k.node), boxes.get(&k.node))
            else {
                placed.push((k.node, None, false));
                continue;
            };
            let (ox, oy) = if fixed { (0.0, 0.0) } else { (sx, sy) };
            let (x, y) = (b.x - ox, b.y - oy);
            k.at = ((x + c.x - r.x) * s, (y + c.y - r.y) * s);
            let visible = shown && x < vw && y < vh && x + b.w > 0.0 && y + b.h > 0.0;
            let margin = vh * LAZY_SCREENS;
            if k.lazy && y < vh + margin && y + b.h > -margin {
                near.push(k.node);
            }
            placed.push((k.node, Some((c.w, c.h)), visible && c.w > 0.0 && c.h > 0.0));
        }
        for (n, size, visible) in placed {
            self.with_kid(n, |c| c.set_place(size, visible, s, cells));
        }
        for n in near {
            self.load_kid(n);
        }
    }

    /// Where this frame is now: its size (None: it has no box), whether it
    /// can be seen, and how the page around it is shown.
    fn set_place(
        &mut self,
        size: Option<(f32, f32)>,
        visible: bool,
        scale: f32,
        cells: Option<cs_api::TextCells>,
    ) {
        self.frames.visible = visible;
        self.active = visible;
        let size = size.unwrap_or((0.0, 0.0));
        let text = self.text.as_ref().map(|t| t.cells) != cells;
        let new = self.frames.size != Some(size) || self.viewport.scale != scale;
        if !new && !text {
            return;
        }
        self.frames.size = Some(size);
        self.viewport.scale = scale;
        if text {
            self.text = cells.map(|t| TextMode::new(t, scale, &self.shared.fonts));
        }
        self.relayout_all();
        if new && self.js_on() {
            self.js_task(|js| {
                js.simple(None, "resize", false, false);
                js.media_changed();
            });
        }
    }

    /// Give each frame its turn, while there is time.
    pub(super) fn pump_kids(&mut self) {
        if self.frames.kids.is_empty() {
            return;
        }
        self.place_kids();
        let nodes: Vec<NodeId> = self.frames.kids.iter().map(|k| k.node).collect();
        let start = self.frames.next;
        self.frames.next = 0;
        let mut loaded = Vec::new();
        for i in 0..nodes.len() {
            let at = (start + i) % nodes.len();
            if self.frames.tree.borrow().turn.elapsed() > TASK_BUDGET {
                self.frames.next = at;
                break;
            }
            let n = nodes[at];
            self.with_kid(n, |c| c.process());
            let Some(k) = self.frames.kids.iter_mut().find(|k| k.node == n) else {
                continue;
            };
            let reload = std::mem::take(&mut k.core.frames.reload);
            let focus = k.core.frames.wants_focus.take();
            if !k.lazy && k.loaded != k.core.doc_seq && k.core.frame_done() {
                k.loaded = k.core.doc_seq;
                loaded.push(n);
            }
            let win = k.win;
            if focus.is_some_and(|ok| ok || self.frames.tree.borrow().may_take_focus(win)) {
                self.set_focus(Some(n));
            }
            if reload {
                self.load_kid(n);
            }
        }
        if !loaded.is_empty() && self.js_wants("load") {
            for n in loaded {
                self.js_task(|js| js.simple(Some(n), "load", false, false));
            }
        }
        self.check_ready_states();
    }

    /// When a frame needs a turn next.
    pub(super) fn frames_wakeup(&self) -> Option<Instant> {
        let f = &self.frames;
        if f.win == TOP && f.tree.borrow().has_mail()
            || f.reload
            || f.leaving.is_some()
            || f.next > 0
        {
            return Some(Instant::now());
        }
        f.kids.iter().filter_map(|k| k.core.next_wakeup()).min()
    }

    /// May animation frames run? Not in a stranger's frame that nobody
    /// sees.
    pub(super) fn animates(&self) -> bool {
        let f = &self.frames;
        !self.is_framed() || f.visible || f.tree.borrow().same(f.win, TOP)
    }

    /// Can't be seen, so it needn't be laid out.
    pub(super) fn is_hidden(&self) -> bool {
        self.is_framed() && !self.frames.visible
    }

    /// Read what other pages sent.
    pub(super) fn read_mail(&mut self) {
        for _ in 0..MAIL_PER_TURN {
            let m = self.frames.tree.borrow_mut().receive(self.frames.win);
            let Some(m) = m else { return };
            match m {
                Mail::Message {
                    from, origin, data, ..
                } => {
                    if self.js_wants("message") {
                        self.js_task(|js| js.window_message(from, &origin, data));
                    }
                }
                Mail::Navigate {
                    url,
                    replace,
                    post,
                    from,
                } => {
                    let kind = match replace {
                        true => NavKind::Replace,
                        false => NavKind::Push,
                    };
                    self.start_nav(&url, post, kind, None, Some(*from));
                }
                Mail::Write { html, from } if self.is_framed() => {
                    self.nav = None;
                    let u = Url::parse("about:blank").expect("a valid URL");
                    let init = self.init_for(&u, Some(&from), None);
                    let how = Arrival {
                        kind: NavKind::Replace,
                        ..Arrival::default()
                    };
                    self.commit(u, &html, init, how);
                }
                Mail::Write { .. } => {}
                Mail::Go(n) if self.is_framed() => self.step(n),
                Mail::Go(n) => self.go(n),
                Mail::Focus => self.frames.wants_focus = Some(true),
            }
        }
    }

    // ------------------------------------------------------------ painting

    /// Has something changed in a frame that can be seen?
    pub(super) fn kids_need_paint(&self) -> bool {
        self.frames.kids.iter().any(|k| {
            let c = &k.core;
            c.frames.visible
                && (c.page.as_ref().is_some_and(|p| p.rendered && p.paint_dirty)
                    || c.kids_need_paint())
        })
    }

    pub(super) fn kids_painted(&mut self) {
        for k in &mut self.frames.kids {
            if let Some(p) = k.core.page.as_mut().filter(|p| p.rendered) {
                p.paint_dirty = false;
            }
            k.core.kids_painted();
        }
    }

    /// Paint this frame's page as part of the one around it.
    fn show(&self, scale: f32, draw: &mut dyn FnMut(&cs_layout::LayoutResult, &PaintOptions)) {
        let Some(p) = self.page.as_ref().filter(|p| p.rendered) else {
            return;
        };
        let kids = &self.frames.kids;
        let frames =
            |n: NodeId, s: f32, d: &mut dyn FnMut(&cs_layout::LayoutResult, &PaintOptions)| {
                show_kid(kids, n, s, d)
            };
        p.show(&self.fonts(), scale, &self.look(&frames), draw);
    }

    /// The focus and the find matches as they are painted.
    pub(super) fn look<'a>(&'a self, frames: &'a cs_paint::Frames<'a>) -> Look<'a> {
        let own = self.frames.has_focus && self.focused_kid().is_none();
        let current = self.find_current.and_then(|i| self.find_matches.get(i));
        Look {
            focus: self.focus.filter(|_| own),
            caret: own && (self.editable || self.selecting.caret_mode),
            highlights: self.find_matches.concat(),
            current: current.map(Vec::as_slice).unwrap_or_default(),
            frames,
        }
    }

    // ------------------------------------------------------------ input

    /// Hand a pointer event to the frame it is in; false if there is none.
    pub(super) fn mouse_in_frame(&mut self, ev: &MouseInput) -> bool {
        if self.frames.kids.is_empty() {
            return false;
        }
        let grab = self.frames.grab.filter(|&n| self.kid(n).is_some());
        let n = match ev.kind {
            MouseKind::Leave => None,
            _ => grab.or_else(|| self.hit(ev.x, ev.y).filter(|&n| self.kid(n).is_some())),
        };
        if let Some(old) = self.frames.over.filter(|&o| Some(o) != n) {
            let leave = MouseInput {
                kind: MouseKind::Leave,
                ..*ev
            };
            self.with_kid(old, |c| c.mouse(&leave));
            self.frames.over = None;
            self.cursor = CursorShape::Default;
            self.events.push(TabEvent::Cursor(self.cursor));
        }
        let Some(n) = n else { return false };
        if self.hover != Some(n) {
            let enter = MouseInput {
                kind: MouseKind::Move,
                ..*ev
            };
            self.own_mouse(&enter);
        }
        let s = self.scale();
        let (x, y) = self.doc_point(ev.x, ev.y);
        let to = self
            .page
            .as_ref()
            .and_then(|p| p.layout.point_in(n, x, y, p.scroll_y));
        let Some((x, y)) = to else { return false };
        match ev.kind {
            // the tab's own history
            MouseKind::Down(MouseButton::Back | MouseButton::Forward) => return false,
            MouseKind::Down(b) => {
                self.frames.grab = Some(n);
                if b == MouseButton::Left {
                    self.set_focus(Some(n));
                }
            }
            MouseKind::Up(_) => self.frames.grab = None,
            _ => {}
        }
        self.frames.over = Some(n);
        let inner = MouseInput {
            x: x * s,
            y: y * s,
            ..*ev
        };
        self.with_kid(n, |c| c.mouse(&inner));
        self.take_spill(n);
        true
    }

    /// Hand a key to the frame with the focus; false if there is none.
    pub(super) fn key_in_frame(&mut self, k: &KeyInput) -> bool {
        let Some(n) = self.focused_kid() else {
            return false;
        };
        self.with_kid(n, |c| c.key(k));
        self.take_spill(n);
        true
    }

    pub(super) fn text_in_frame(&mut self, text: &str) -> bool {
        let Some(n) = self.focused_kid() else {
            return false;
        };
        self.with_kid(n, |c| c.insert_text(text));
        true
    }

    /// Do what the page in the frame of `n` left to this one.
    fn take_spill(&mut self, n: NodeId) {
        let k = self.frames.kids.iter_mut().find(|k| k.node == n);
        match k.and_then(|k| k.core.frames.spill.take()) {
            Some(Spill::Scroll(dx, dy)) => self.scroll_from(Some(n), dx, dy),
            Some(Spill::Tab(forward)) => self.focus_step(forward),
            Some(Spill::Escape) => self.set_focus(None),
            None => {}
        }
    }

    /// Leave something to the page around; false if there is none.
    pub(super) fn spill(&mut self, s: Spill) -> bool {
        if self.is_framed() {
            self.frames.spill = Some(s);
        }
        self.is_framed()
    }

    /// The user did something in this page.
    pub(super) fn touch(&mut self) {
        self.frames.tree.borrow_mut().touch(self.frames.win);
        if let Some(p) = self.page.as_mut() {
            p.media.activate();
        }
    }

    /// The focus moved between this page and one of its frames (`from` and
    /// `to` are elements).
    pub(super) fn focus_moved(&mut self, from: Option<NodeId>, to: Option<NodeId>) {
        let is_kid = |n: &NodeId| self.kid(*n).is_some();
        let (from, to) = (from.filter(is_kid), to.filter(is_kid));
        if let Some(n) = from {
            self.with_kid(n, |c| c.focus_window(false));
            if to.is_none() && self.frames.has_focus {
                self.window_event("focus");
            }
        }
        if let Some(n) = to {
            if from.is_none() && self.frames.has_focus {
                self.window_event("blur");
            }
            if self.frames.has_focus {
                self.with_kid(n, |c| c.focus_window(true));
            }
        }
        if !self.frames.has_focus {
            // a script in a frame: the page around has to agree
            self.frames.wants_focus.get_or_insert(false);
        }
    }

    fn window_event(&mut self, ty: &str) {
        if self.js_wants(ty) {
            self.js_task(|js| js.simple(None, ty, false, false));
        }
    }

    /// This frame gets or loses the keyboard.
    fn focus_window(&mut self, on: bool) {
        if self.frames.has_focus == on {
            return;
        }
        self.frames.has_focus = on;
        if let Some(p) = self.page.as_mut() {
            p.state_dirty = true;
            p.paint_dirty = true;
        }
        if let Some(n) = self.focused_kid() {
            self.with_kid(n, |c| c.focus_window(on));
        }
        // (`adopt` passes it on only while the frame has the focus)
        if self.editable {
            self.events.push(TabEvent::EditableFocus(on));
        }
        self.window_event(if on { "focus" } else { "blur" });
    }

    /// Tab came into the frame of `n`: go to the first (or last) thing to
    /// focus in it.
    pub(super) fn enter_kid(&mut self, n: NodeId, forward: bool) {
        self.with_kid(n, |c| {
            c.set_focus(None);
            if !c.focus_order().is_empty() {
                c.focus_step(forward);
            }
            c.frames.spill = None;
        });
    }

    // ------------------------------------------------------------ navigation

    /// Follow a link or submit a form of this page to `target`.
    pub(super) fn go_to(&mut self, url: &str, post: Option<Post>, target: &str) {
        let dest = {
            let tree = self.frames.tree.borrow();
            tree.resolve(self.frames.win, target)
        };
        match dest {
            Dest::Own => self.nav_from_page(url, post, NavKind::Push),
            Dest::New if post.is_some() => {
                self.events.push(TabEvent::StatusText(Some(
                    "POST into a new tab isn't supported; submitting here".into(),
                )));
                self.nav_from_page(url, post, NavKind::Push);
            }
            Dest::New => self.open_tab_from_page(url.to_string(), false),
            Dest::Window(w) => self.navigate_window(w, url, post, false),
        }
    }

    /// Navigate another window of the tab, if this page may.
    pub(super) fn navigate_window(
        &mut self,
        to: WinId,
        url: &str,
        post: Option<Post>,
        replace: bool,
    ) {
        if to == self.frames.win {
            let kind = match replace {
                true => NavKind::Replace,
                false => NavKind::Push,
            };
            return self.nav_from_page(url, post, kind);
        }
        let Some(from) = self.initiator() else { return };
        let Ok(u) = from.base.join(url) else { return };
        let ok = {
            let tree = self.frames.tree.borrow();
            tree.may_navigate(self.frames.win, to).and_then(|()| {
                // a script would run as the page that is there now
                if u.scheme != "javascript" || tree.same(self.frames.win, to) {
                    return Ok(());
                }
                Err("A javascript: URL may not run in another site's page.".into())
            })
        };
        if let Err(why) = ok {
            return self.log(cs_api::LogLevel::Error, why);
        }
        if !self.page_may_open(url, to == TOP) {
            return;
        }
        let m = Mail::Navigate {
            url: u.to_string(),
            replace,
            post,
            from: Box::new(from),
        };
        self.frames.tree.borrow_mut().send(to, m);
    }

    /// May this page open the tab `url`? A sandboxed one needs leave to,
    /// and a frame the user's click. The new tab is not in the sandbox, so
    /// without `allow-popups-to-escape-sandbox` the page can't open its own
    /// site there.
    pub(super) fn may_open_tab(&mut self, url: &str) -> bool {
        let Some(p) = &self.page else { return true };
        let s = p.sandbox;
        let target = p.base.join(url.trim()).map(|u| Origin::of(&u));
        let own = target.map_or(true, |t| {
            t.opaque || t.serialized() == p.origin.url.origin()
        });
        let why = if s.on && (!s.popups || !s.escape && own) {
            "the page is sandboxed"
        } else if self.is_framed() && !self.activated() {
            "a frame can open one only after a click"
        } else {
            return true;
        };
        self.log(
            cs_api::LogLevel::Warn,
            format!("Blocked opening '{url}' in a new tab: {why}."),
        );
        false
    }

    pub(super) fn activated(&self) -> bool {
        self.frames.tree.borrow().activated(self.frames.win)
    }

    /// May this page save a file?
    pub(super) fn may_download(&mut self) -> bool {
        let sandboxed = self
            .page
            .as_ref()
            .map_or(self.frames.sandbox, |p| p.sandbox)
            .and(self.frames.sandbox);
        let ok = sandboxed.downloads && (!self.is_framed() || self.activated());
        if !ok {
            self.log(
                cs_api::LogLevel::Warn,
                "Blocked a download: the page is sandboxed, or in a frame that wasn't clicked."
                    .into(),
            );
        }
        ok
    }

    /// May this page show a dialog? Not a stranger's: it would look like
    /// the tab's own.
    pub(super) fn may_show(&mut self, kind: DialogKind) -> bool {
        let allowed = self.page.as_ref().is_none_or(|p| p.sandbox.modals);
        if allowed && self.frames.of_tab() {
            return true;
        }
        self.log(
            cs_api::LogLevel::Warn,
            format!("Blocked a dialog ({kind:?}) of a frame."),
        );
        false
    }

    // ------------------------------------------------------------ for the tab

    /// Call `f` for each frame.
    pub(super) fn each_kid(&mut self, mut f: impl FnMut(&mut TabCore)) {
        let nodes: Vec<NodeId> = self.frames.kids.iter().map(|k| k.node).collect();
        for n in nodes {
            self.with_kid(n, &mut f);
        }
    }

    pub(super) fn kids_settled(&self) -> bool {
        self.frames
            .kids
            .iter()
            .all(|k| k.lazy || (k.core.frame_done() && (k.core.is_hidden() || k.core.is_settled())))
    }

    /// What the frames have to click, in this window's pixels.
    pub(super) fn kid_hints(&self) -> Vec<HintTarget> {
        let mut out = Vec::new();
        for k in self.frames.kids.iter().filter(|k| k.core.frames.visible) {
            let (w, h) = k.core.frames.size.unwrap_or_default();
            let s = self.scale();
            let (x, y) = (k.at.0.round() as i32, k.at.1.round() as i32);
            let all = Rect::new(
                0,
                0,
                self.viewport.width as i32,
                self.viewport.height as i32,
            );
            let bounds = match self.frames.size {
                Some((w, h)) => Rect::new(0, 0, (w * s) as i32, (h * s) as i32),
                None => all,
            };
            let clip = Rect::new(x, y, (w * s) as i32, (h * s) as i32).intersect(&bounds);
            for mut t in k.core.hint_targets() {
                t.rect.x += x;
                t.rect.y += y;
                t.rect = t.rect.intersect(&clip);
                if t.rect.w >= 2 && t.rect.h >= 2 {
                    out.push(t);
                }
            }
        }
        out
    }

    /// The dumps of the frames' layouts.
    pub(super) fn kid_dumps(&self) -> String {
        let mut out = String::new();
        for id in self.frames.tree.borrow().kids(self.frames.win) {
            if let Some(k) = self.frames.kids.iter().find(|k| k.win == id) {
                out.push_str(&format!("--- frame {}\n", k.core.url));
                out.push_str(&k.core.layout_dump());
            }
        }
        out
    }

    /// Evaluate `code` in a frame: the one at `path[0]`, in it that at
    /// `path[1]` and so on.
    #[cfg(test)]
    pub fn eval_in_frame(&mut self, path: &[usize], code: &str) -> Result<String, String> {
        let Some((&i, rest)) = path.split_first() else {
            return match self.js_task(|js| js.eval_repl(code)) {
                Some(r) => r,
                None => Err("no scripts here".into()),
            };
        };
        let win = self.frames.tree.borrow().kids(self.frames.win);
        let win = win.get(i).ok_or("no such frame")?;
        let k = self.frames.kids.iter().find(|k| k.win == *win);
        let n = k.ok_or("not started")?.node;
        self.with_kid(n, |c| c.eval_in_frame(rest, code))
            .unwrap_or(Err("the frame failed".into()))
    }

    // ------------------------------------------------------------ find

    /// Find `query` in this page and its frames: `find_order` lists all
    /// matches as they come on the page. Returns how many there are.
    pub(super) fn find_all(&mut self, query: &str) -> usize {
        self.find_current = None;
        self.find_matches = self.compute_matches(query);
        let tops = self.find_matches.iter().enumerate();
        let mut order: Vec<(f32, Found)> = tops.map(|(i, m)| (m[0].y, Found::Own(i))).collect();
        for n in self.frames.kids.iter().map(|k| k.node).collect::<Vec<_>>() {
            let count = self.with_kid(n, |c| match c.frames.visible || c.page.is_some() {
                true => c.find_all(query),
                false => 0,
            });
            let y = self.page.as_ref().and_then(|p| p.element_rect(n));
            if let Some(r) = y {
                order.extend((0..count.unwrap_or(0)).map(|i| (r.y, Found::Kid(n, i))));
            }
        }
        // (stable: matches of one place stay in order)
        order.lean_sort_by(|a, b| a.0.total_cmp(&b.0));
        self.find_order = order;
        self.mark_paint();
        self.find_order.len()
    }

    /// Mark the match `i` (of `find_order`) as the current one and bring it
    /// into view.
    pub(super) fn find_show(&mut self, i: Option<usize>) {
        let found = i.and_then(|i| self.find_order.get(i)).map(|f| f.1);
        self.find_current = match found {
            Some(Found::Own(i)) => Some(i),
            _ => None,
        };
        for n in self.frames.kids.iter().map(|k| k.node).collect::<Vec<_>>() {
            let i = match found {
                Some(Found::Kid(k, i)) if k == n => Some(i),
                _ => None,
            };
            self.with_kid(n, |c| c.find_show(i));
        }
        let rect = match found {
            Some(Found::Own(i)) => self.find_matches.get(i).map(|m| m[0]),
            Some(Found::Kid(n, _)) => self.page.as_ref().and_then(|p| p.element_rect(n)),
            None => None,
        };
        let (vw, vh) = self.css_size();
        if let (Some(r), Some(p)) = (rect, self.page.as_mut()) {
            if r.y < p.scroll_y || r.bottom() > p.scroll_y + vh {
                p.scroll_y = r.y - vh / 3.0;
                p.clamp_scroll(vw, vh);
            }
        }
        self.mark_paint();
    }
}

/// A match of find-in-page: one of the page's own, or of a frame's.
#[derive(Clone, Copy, Debug)]
pub(super) enum Found {
    Own(usize),
    Kid(NodeId, usize),
}

#[cfg(test)]
mod tests {
    use super::needs_scripts;

    #[test]
    fn pages_that_need_a_vm() {
        for yes in [
            "<SCRIPT src=x>",
            "<noscript>x</noscript>",
            "<a href=' JavaScript:x()'>",
            "<body onload=x>",
            "<svg/onload = x>",
            "<img src='x'onerror=x>",
        ] {
            assert!(needs_scripts(yes), "{yes}");
        }
        for no in ["", "<p id=button>on a time", "ton=1"] {
            assert!(!needs_scripts(no), "{no}");
        }
    }
}
