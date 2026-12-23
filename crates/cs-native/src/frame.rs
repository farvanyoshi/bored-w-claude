//! The frames of a tab, seen from outside: which windows there are, whose
//! page each one shows, who may navigate or write to whom, and the mail
//! between them.
//!
//! Every frame runs as a page of its own (`TabCore`) with its own
//! JavaScript engine; nothing of one page can be reached from another. All
//! they share is this [`Tree`]: windows learn about each other from it and
//! leave [`Mail`], which the receiver takes on its next turn. The checks
//! that keep strangers apart are made here, out of the scripts' reach.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use cs_dom::NodeId;
use cs_net::url::Url;

use crate::cors;
use crate::csp::{Csp, Use};
use crate::origin::{Origin, Sandbox};

pub(crate) type WinId = u32;
/// The window of the tab's own page.
pub(crate) const TOP: WinId = 1;

/// Frames within frames within the page.
const MAX_DEPTH: usize = 8;
/// Frames in one tab: each has its own document, most their own VM.
const MAX_FRAMES: usize = 100;
/// A frame isn't started when the heap has less room left than this.
const ROOM: usize = 16 << 20;
/// Mail waiting in one tab.
const MAX_MAIL: usize = 10_000;
const MAX_MAIL_BYTES: usize = 64 << 20;
const MAX_PORTS: usize = 100_000;
/// How long a click or key press counts as the user's wish.
const ACTIVATION: Duration = Duration::from_secs(5);

/// Who asked for a navigation: what the new document may inherit, and the
/// address its request names as the referrer.
#[derive(Clone)]
pub(crate) struct Initiator {
    pub origin: Origin,
    pub csp: Csp,
    pub base: Url,
}

/// A message as it travels: the structured clone in dom.js's JSON form,
/// its binary parts, and the ports that move with it.
#[derive(Clone, Default)]
pub(crate) struct Data {
    pub json: String,
    pub buffers: Vec<Vec<u8>>,
    pub ports: Vec<u32>,
}

impl Data {
    fn bytes(&self) -> usize {
        self.json.len() + self.buffers.iter().map(Vec::len).sum::<usize>()
    }
}

/// A form's body and its content type.
pub(crate) type Post = (Vec<u8>, String);

pub(crate) enum Mail {
    /// `postMessage`; `to` is the origin it is meant for, None for any.
    Message {
        from: WinId,
        origin: String,
        to: Option<String>,
        data: Data,
    },
    /// A message for a `MessagePort` of the window.
    Port {
        id: u32,
        data: Data,
    },
    Navigate {
        url: String,
        replace: bool,
        post: Option<Post>,
        from: Box<Initiator>,
    },
    /// `document.write` into the window: its whole new document.
    Write {
        html: String,
        from: Box<Initiator>,
    },
    /// A step in its history.
    Go(i32),
    Focus,
}

impl Mail {
    fn bytes(&self) -> usize {
        match self {
            Mail::Message { data, .. } | Mail::Port { data, .. } => data.bytes(),
            Mail::Write { html, .. } => html.len(),
            Mail::Navigate { url, post, .. } => {
                url.len() + post.as_ref().map_or(0, |(b, _)| b.len())
            }
            Mail::Go(_) | Mail::Focus => 0,
        }
    }
}

struct Window {
    parent: Option<WinId>,
    /// The frame element, in the parent's document.
    node: NodeId,
    name: String,
    url: Url,
    origin: Origin,
    csp: Csp,
    sandbox: Sandbox,
    /// Its frames, in document order.
    kids: Vec<WinId>,
    inbox: VecDeque<Mail>,
}

struct Port {
    /// The other end, None once it is closed.
    peer: Option<u32>,
    owner: WinId,
    /// Messages from before `start()`.
    queue: Vec<Data>,
    started: bool,
}

/// Where a link or form with a `target` goes.
#[derive(Debug, PartialEq, Clone, Copy)]
pub(crate) enum Dest {
    Own,
    New,
    Window(WinId),
}

pub(crate) struct Tree {
    windows: BTreeMap<WinId, Window>,
    next: WinId,
    ports: BTreeMap<u32, Port>,
    next_port: u32,
    waiting: usize,
    waiting_bytes: usize,
    /// The window the user last clicked or typed in.
    touched: Option<(WinId, Instant)>,
    /// Is the tab the one on show?
    pub front: bool,
    /// Navigations in frames that the tab's history has yet to record.
    pub steps: Vec<WinId>,
    /// Length of the tab's history.
    pub history_len: usize,
    /// When the tab's current turn began (its frames share the time).
    pub turn: Instant,
}

impl Default for Tree {
    fn default() -> Tree {
        let blank = Url::parse("about:blank").expect("a valid URL");
        let top = Window {
            parent: None,
            node: cs_dom::ROOT,
            name: String::new(),
            origin: Origin::of(&blank),
            url: blank,
            csp: Csp::default(),
            sandbox: Sandbox::default(),
            kids: Vec::new(),
            inbox: VecDeque::new(),
        };
        Tree {
            windows: BTreeMap::from([(TOP, top)]),
            next: TOP + 1,
            ports: BTreeMap::new(),
            next_port: 1,
            waiting: 0,
            waiting_bytes: 0,
            touched: None,
            front: true,
            steps: Vec::new(),
            history_len: 0,
            turn: Instant::now(),
        }
    }
}

impl Tree {
    // ------------------------------------------------------------ windows

    /// The window of the frame element `node` of the page in `parent`; a
    /// new one, with an empty document, if it has none yet. The error says
    /// why it can't have one.
    pub fn open(
        &mut self,
        parent: WinId,
        node: NodeId,
        name: &str,
        sandbox: Option<&str>,
    ) -> Result<WinId, String> {
        if let Some(id) = self.frame_of(parent, node) {
            return Ok(id);
        }
        if self.ancestors(parent).count() >= MAX_DEPTH {
            return Err(format!("Frames more than {MAX_DEPTH} deep are not shown."));
        }
        if self.windows.len() > MAX_FRAMES {
            return Err(format!(
                "This page has more than {MAX_FRAMES} frames; the rest are not shown."
            ));
        }
        if cs_mem::would_exceed(ROOM) {
            return Err("There is no memory left for another frame.".into());
        }
        let Some(p) = self.windows.get(&parent) else {
            return Err("The frame's page is gone.".into());
        };
        let url = Url::parse("about:blank").expect("a valid URL");
        let sandbox = Sandbox::of_frame(sandbox, p.sandbox);
        let mut origin = p.origin.framed(&url);
        if !sandbox.same_origin {
            origin = origin.into_opaque();
        }
        let w = Window {
            parent: Some(parent),
            node,
            name: name.to_string(),
            url,
            origin,
            csp: p.csp.clone(),
            sandbox,
            kids: Vec::new(),
            inbox: VecDeque::new(),
        };
        let id = self.next;
        self.next += 1;
        self.windows.insert(id, w);
        if let Some(p) = self.windows.get_mut(&parent) {
            p.kids.push(id);
        }
        Ok(id)
    }

    /// The window `id` is gone, with its frames.
    pub fn close(&mut self, id: WinId) {
        self.close_kids(id);
        self.leave(id);
        if let Some(w) = self.windows.remove(&id) {
            if let Some(p) = w.parent.and_then(|p| self.windows.get_mut(&p)) {
                p.kids.retain(|&k| k != id);
            }
        }
    }

    pub fn close_kids(&mut self, id: WinId) {
        for k in self.kids(id) {
            self.close(k);
        }
    }

    /// The document in `id` ends: so do its ports, and what was sent to it
    /// is lost.
    fn leave(&mut self, id: WinId) {
        let gone: Vec<u32> = self
            .ports
            .iter()
            .filter(|(_, p)| p.owner == id)
            .map(|(&k, _)| k)
            .collect();
        for p in gone {
            self.close_port(p);
        }
        let mail = self
            .windows
            .get_mut(&id)
            .map(|w| std::mem::take(&mut w.inbox));
        for m in mail.unwrap_or_default() {
            self.took(&m);
        }
    }

    /// `id` shows another document from now on. Its frames are gone, and
    /// unless it is the first one, the mail for the one before.
    pub fn set_document(
        &mut self,
        id: WinId,
        url: &Url,
        origin: &Origin,
        csp: &Csp,
        sandbox: Sandbox,
        first: bool,
    ) {
        self.close_kids(id);
        if !first {
            self.leave(id);
        }
        if let Some(w) = self.windows.get_mut(&id) {
            w.url = url.clone();
            w.origin = origin.clone();
            w.csp = csp.clone();
            w.sandbox = sandbox;
        }
    }

    pub fn set_csp(&mut self, id: WinId, csp: &Csp) {
        if let Some(w) = self.windows.get_mut(&id) {
            w.csp = csp.clone();
        }
    }

    pub fn set_url(&mut self, id: WinId, url: &Url) {
        if let Some(w) = self.windows.get_mut(&id) {
            w.url = url.clone();
        }
    }

    pub fn url(&self, id: WinId) -> Option<&Url> {
        self.windows.get(&id).map(|w| &w.url)
    }

    pub fn is_open(&self, id: WinId) -> bool {
        self.windows.contains_key(&id)
    }

    pub fn frame_of(&self, parent: WinId, node: NodeId) -> Option<WinId> {
        let kids = &self.windows.get(&parent)?.kids;
        let is = |k: &&WinId| self.windows.get(k).is_some_and(|w| w.node == node);
        kids.iter().find(is).copied()
    }

    pub fn kids(&self, id: WinId) -> Vec<WinId> {
        self.windows
            .get(&id)
            .map(|w| w.kids.clone())
            .unwrap_or_default()
    }

    /// Put the frames of `id` in document order (`nodes`); returns those
    /// whose element isn't there any more.
    pub fn sort_kids(&mut self, id: WinId, nodes: &[NodeId]) -> Vec<WinId> {
        let mut at: Vec<(usize, WinId)> = Vec::new();
        let mut gone = Vec::new();
        for k in self.kids(id) {
            let node = self.windows.get(&k).map(|w| w.node);
            match nodes.iter().position(|n| Some(*n) == node) {
                Some(i) => at.push((i, k)),
                None => gone.push(k),
            }
        }
        at.sort_unstable();
        if let Some(w) = self.windows.get_mut(&id) {
            w.kids = at.into_iter().map(|(_, k)| k).collect();
            w.kids.extend(&gone);
        }
        gone
    }

    pub fn parent(&self, id: WinId) -> Option<WinId> {
        self.windows.get(&id)?.parent
    }

    pub fn name(&self, id: WinId) -> &str {
        self.windows.get(&id).map_or("", |w| &w.name)
    }

    pub fn set_name(&mut self, id: WinId, name: &str) {
        if let Some(w) = self.windows.get_mut(&id) {
            w.name = name.to_string();
        }
    }

    /// The windows around `id`, from the inside out.
    fn ancestors(&self, id: WinId) -> impl Iterator<Item = (WinId, &Window)> {
        std::iter::successors(self.parent(id), |&p| self.parent(p))
            .filter_map(|p| Some((p, self.windows.get(&p)?)))
    }

    /// The origins of the pages around `id`, from the inside out.
    pub fn around(&self, id: WinId) -> Vec<Origin> {
        self.ancestors(id).map(|(_, w)| w.origin.clone()).collect()
    }

    fn is_within(&self, id: WinId, outer: WinId) -> bool {
        id == outer || self.ancestors(id).any(|(a, _)| a == outer)
    }

    /// May the pages in `a` and `b` reach into each other?
    pub fn same(&self, a: WinId, b: WinId) -> bool {
        if a == b {
            return true;
        }
        match (self.windows.get(&a), self.windows.get(&b)) {
            (Some(a), Some(b)) => a.origin.same(&b.origin),
            _ => false,
        }
    }

    // ------------------------------------------------------------ the user

    /// The user clicked or typed in `id`.
    pub fn touch(&mut self, id: WinId) {
        self.touched = Some((id, Instant::now()));
    }

    /// What the user did has been used for something it allows only once.
    pub fn spend_touch(&mut self) {
        self.touched = None;
    }

    /// Did the user just do something in `id` or a frame of it?
    pub fn activated(&self, id: WinId) -> bool {
        self.touched
            .is_some_and(|(w, at)| at.elapsed() < ACTIVATION && self.is_within(w, id))
    }

    /// May the page in `id` take the keyboard focus from another one? Not
    /// a stranger's: it would read what the user types elsewhere.
    pub fn may_take_focus(&self, id: WinId) -> bool {
        self.same(id, TOP) || self.activated(id)
    }

    // ------------------------------------------------------------ navigation

    /// May the frame `id` load `url`? The page around it decides, with its
    /// mixed content rule and its Content Security Policy; `redirected`
    /// when `url` is not what was asked for.
    pub fn may_load(&self, id: WinId, url: &Url, redirected: bool) -> Result<(), String> {
        let Some(p) = self.parent(id).and_then(|p| self.windows.get(&p)) else {
            return Ok(());
        };
        if url.scheme == "about" {
            return Ok(());
        }
        if url.scheme == "blob" {
            let own = self.windows.get(&id).map(|w| &w.origin);
            if ![Some(&p.origin), own]
                .iter()
                .flatten()
                .any(|o| cors::same_origin(o, url))
            {
                return Err(format!("Not allowed to load local resource: {url}"));
            }
        } else {
            cors::may_load(&p.origin, url)?;
        }
        p.csp.allows(Use::Frame, &p.origin, url, redirected)?;
        // a page may show itself once (some do, with another purpose)
        let bare = url.without_fragment();
        let same = |w: &Window| w.url.without_fragment() == bare;
        if self.ancestors(id).filter(|(_, w)| same(w)).count() > 1 {
            return Err(format!("'{url}' is not shown within itself again."));
        }
        Ok(())
    }

    /// The window a `target` attribute or `window.open` names.
    pub fn resolve(&self, from: WinId, target: &str) -> Dest {
        let to = |w: WinId| match w == from {
            true => Dest::Own,
            false => Dest::Window(w),
        };
        match target.trim().to_ascii_lowercase().as_str() {
            "" | "_self" => return Dest::Own,
            "_blank" => return Dest::New,
            "_top" => return to(TOP),
            "_parent" => return to(self.parent(from).unwrap_or(from)),
            _ => {}
        }
        let named = |w: &WinId| self.name(*w) == target;
        // the page's own frames first
        let all = || self.windows.keys().copied();
        all()
            .filter(|&w| self.is_within(w, from))
            .find(named)
            .or_else(|| all().find(named))
            .map_or(Dest::New, to)
    }

    /// May the page in `from` navigate the window `to`?
    pub fn may_navigate(&self, from: WinId, to: WinId) -> Result<(), String> {
        let (Some(f), Some(_)) = (self.windows.get(&from), self.windows.get(&to)) else {
            return Err("The window is closed.".into());
        };
        if self.is_within(to, from) {
            return Ok(());
        }
        let s = f.sandbox;
        let clicked = self.activated(from);
        let ok = if to == TOP {
            // unasked, only the page's own kind may take the user away
            if s.on {
                s.top || s.top_activated && clicked
            } else {
                clicked || self.same(from, to)
            }
        } else {
            !s.on && (self.same(from, to) || self.ancestors(to).any(|(a, _)| self.same(from, a)))
        };
        if ok {
            return Ok(());
        }
        Err(format!(
            "A frame ({}) may not navigate another window{}.",
            f.origin.serialized(),
            if s.on { ": it is sandboxed" } else { "" }
        ))
    }

    // ------------------------------------------------------------ mail

    /// Leave `m` for the window `to`; false if the mailbox is full.
    pub fn send(&mut self, to: WinId, m: Mail) -> bool {
        let size = m.bytes();
        if self.waiting >= MAX_MAIL || self.waiting_bytes + size > MAX_MAIL_BYTES {
            return false;
        }
        if let Some(w) = self.windows.get_mut(&to) {
            w.inbox.push_back(m);
            self.waiting += 1;
            self.waiting_bytes += size;
        }
        true
    }

    fn took(&mut self, m: &Mail) {
        self.waiting -= 1;
        self.waiting_bytes -= m.bytes();
    }

    /// The next mail for `id`. Messages meant for another origin than that
    /// of the page now there are dropped.
    pub fn receive(&mut self, id: WinId) -> Option<Mail> {
        loop {
            let w = self.windows.get_mut(&id)?;
            let m = w.inbox.pop_front()?;
            let wanted = match &m {
                Mail::Message { to: Some(to), .. } => {
                    !w.origin.opaque && w.origin.serialized() == *to
                }
                _ => true,
            };
            self.took(&m);
            if wanted {
                return Some(m);
            }
        }
    }

    pub fn has_mail(&self) -> bool {
        self.waiting > 0
    }

    /// `postMessage` from the page in `from` to that in `to`. `target` is
    /// the origin it is for: `*`, `/` (the sender's own) or a URL.
    pub fn post(
        &mut self,
        from: WinId,
        to: WinId,
        target: &str,
        data: Data,
    ) -> Result<(), PostError> {
        let origin = match self.windows.get(&from) {
            Some(w) => w.origin.serialized(),
            None => return Ok(()),
        };
        let meant = match target {
            "*" => None,
            "/" => Some(origin.clone()),
            url => Some(Url::parse(url).map_err(|_| PostError::Origin)?.origin()),
        };
        self.hand_over(&data.ports, to);
        let m = Mail::Message {
            from,
            origin,
            to: meant,
            data,
        };
        match self.send(to, m) {
            true => Ok(()),
            false => Err(PostError::Full),
        }
    }

    // ------------------------------------------------------------ ports

    /// Two connected ports of `owner`.
    pub fn channel(&mut self, owner: WinId) -> Option<(u32, u32)> {
        if self.ports.len() + 2 > MAX_PORTS {
            return None;
        }
        let a = self.next_port;
        self.next_port += 2;
        for (id, peer) in [(a, a + 1), (a + 1, a)] {
            let p = Port {
                peer: Some(peer),
                owner,
                queue: Vec::new(),
                started: false,
            };
            self.ports.insert(id, p);
        }
        Some((a, a + 1))
    }

    pub fn owns_port(&self, win: WinId, id: u32) -> bool {
        self.ports.get(&id).is_some_and(|p| p.owner == win)
    }

    /// The ports move to `to`, with what was sent to them.
    fn hand_over(&mut self, ports: &[u32], to: WinId) {
        for &id in ports {
            let Some(owner) = self.ports.get(&id).map(|p| p.owner) else {
                continue;
            };
            let mut moved = Vec::new();
            if let Some(w) = self.windows.get_mut(&owner) {
                for m in std::mem::take(&mut w.inbox) {
                    match m {
                        Mail::Port { id: i, data } if i == id => moved.push(data),
                        m => w.inbox.push_back(m),
                    }
                }
            }
            self.waiting -= moved.len();
            if let Some(p) = self.ports.get_mut(&id) {
                moved.append(&mut p.queue);
                self.waiting += moved.len();
                p.queue = moved;
                p.owner = to;
                p.started = false;
            }
        }
    }

    /// Send `data` out of the port `id`; false if there is no room.
    pub fn port_send(&mut self, id: u32, data: Data) -> bool {
        let Some(peer) = self.ports.get(&id).and_then(|p| p.peer) else {
            return true;
        };
        let Some((owner, started)) = self.ports.get(&peer).map(|p| (p.owner, p.started)) else {
            return true;
        };
        self.hand_over(&data.ports, owner);
        if started {
            return self.send(owner, Mail::Port { id: peer, data });
        }
        let size = data.bytes();
        if self.waiting >= MAX_MAIL || self.waiting_bytes + size > MAX_MAIL_BYTES {
            return false;
        }
        if let Some(p) = self.ports.get_mut(&peer) {
            p.queue.push(data);
            self.waiting += 1;
            self.waiting_bytes += size;
        }
        true
    }

    /// Deliver what the port `id` got, now and from now on.
    pub fn port_start(&mut self, id: u32) {
        let Some(p) = self.ports.get_mut(&id).filter(|p| !p.started) else {
            return;
        };
        p.started = true;
        let owner = p.owner;
        let queue = std::mem::take(&mut p.queue);
        let mail = queue.into_iter().map(|data| Mail::Port { id, data });
        // (counted already)
        if let Some(w) = self.windows.get_mut(&owner) {
            w.inbox.extend(mail);
        }
    }

    pub fn close_port(&mut self, id: u32) {
        let Some(p) = self.ports.remove(&id) else {
            return;
        };
        self.waiting -= p.queue.len();
        self.waiting_bytes -= p.queue.iter().map(Data::bytes).sum::<usize>();
        // the other end keeps what it got
        if let Some(q) = p.peer.and_then(|q| self.ports.get_mut(&q)) {
            q.peer = None;
        }
    }
}

/// Why a message wasn't sent.
#[derive(Debug, PartialEq)]
pub(crate) enum PostError {
    /// The target origin is none.
    Origin,
    Full,
}
