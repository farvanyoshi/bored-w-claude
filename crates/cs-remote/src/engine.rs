//! The shell's side: an [`Engine`] and its [`Tab`]s that pass everything on
//! to the page process and keep what it last said about each tab.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead, BufReader, Read};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::rc::{Rc, Weak};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use cs_api::*;
use cs_net::lock;

use crate::broker;
use crate::files::Files;
use crate::proto::{Do, FromPage, Setup, ToPage};
use crate::wire::{receive, send};
use crate::Options;

/// Messages the shell has not looked at yet; the page process waits when
/// there are more.
const MAX_WAITING: usize = 4096;
/// How long the shell waits for an answer that it can't go on without.
const PATIENCE: Duration = Duration::from_secs(3);
/// A page process that takes nothing for so long is stuck, or hostile.
const STUCK: Duration = Duration::from_secs(5);

type Picture = Arc<Mutex<Frame>>;

/// Where the thread that reads leaves what it read.
#[derive(Default)]
struct Inbox {
    queue: Mutex<Queue>,
    changed: Condvar,
    /// The pictures that pixels go into, by tab.
    pictures: Mutex<HashMap<u32, Picture>>,
}

#[derive(Default)]
struct Queue {
    messages: VecDeque<FromPage>,
    /// Nothing more will come, and why.
    over: Option<String>,
    /// The shell is done with this process.
    dropped: bool,
}

/// A running page process.
struct Process {
    child: Child,
    to: UnixStream,
    inbox: Arc<Inbox>,
}

impl Drop for Process {
    fn drop(&mut self) {
        lock(&self.inbox.queue).dropped = true;
        self.inbox.changed.notify_all();
        let _ = self.to.shutdown(std::net::Shutdown::Both);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn setup_of(o: &Options) -> Setup {
    let n = o.native.clone();
    Setup {
        download_dir: n.download_dir,
        user_agent: n.user_agent,
        disable_javascript: n.disable_javascript,
        storage_dir: n.storage_dir,
        cookie_file: n.cookie_file,
        location: n.location,
        file_access: n.file_access,
        memory: o.memory,
        confined: o.confined,
    }
}

impl Process {
    fn start(opts: &Options, files: &Arc<Files>, waker: Waker) -> io::Result<Process> {
        let (mut to, theirs) = UnixStream::pair()?;
        let (requests, their_requests) = UnixStream::pair()?;
        // (this program, even if there is a newer one at its place)
        let mut command = Command::new("/proc/self/exe");
        command
            .arg(crate::PAGE_PROCESS)
            .stdin(OwnedFd::from(theirs))
            .stdout(OwnedFd::from(their_requests));
        // its words must not reach a terminal as they are
        let tty = std::io::IsTerminal::is_terminal(&io::stderr());
        if tty {
            command.stderr(Stdio::piped());
        }
        let mut child = command.spawn()?;
        if let Some(errors) = child.stderr.take() {
            broker::spawn("page-errors", move || {
                for line in BufReader::new(errors).split(b'\n').map_while(Result::ok) {
                    let line = String::from_utf8_lossy(&line);
                    let clean: String = line.chars().filter(|c| !c.is_control()).collect();
                    eprintln!("{clean}");
                }
            })?;
        }
        broker::start(requests, files.clone())?;
        let inbox = Arc::new(Inbox::default());
        let (from, its) = (to.try_clone()?, inbox.clone());
        broker::spawn("page-messages", move || {
            let why = its.fill(BufReader::with_capacity(64 << 10, from), &waker);
            lock(&its.queue).over = Some(why.to_string());
            its.changed.notify_all();
            waker();
        })?;
        to.set_write_timeout(Some(STUCK))?;
        send(&mut to, &setup_of(opts))?;
        Ok(Process { child, to, inbox })
    }
}

impl Inbox {
    /// Read messages until something is wrong with them or they end.
    fn fill(&self, mut from: impl Read, waker: &Waker) -> io::Error {
        loop {
            let mut message = match receive(&mut from) {
                Ok(m) => m,
                Err(e) => return e,
            };
            if let FromPage::Frame {
                tab,
                width,
                height,
                rects,
                ..
            } = &mut message
            {
                let picture = lock(&self.pictures).get(tab).cloned();
                if let Err(e) = take_pixels(&mut from, picture, (*width, *height), rects) {
                    return e;
                }
            }
            let mut q = lock(&self.queue);
            while q.messages.len() >= MAX_WAITING && !q.dropped {
                q = self.changed.wait(q).unwrap_or_else(PoisonError::into_inner);
            }
            if q.dropped {
                return io::ErrorKind::ConnectionAborted.into();
            }
            q.messages.push_back(message);
            drop(q);
            self.changed.notify_all();
            waker();
        }
    }

    /// The next message, waiting for it until `end`.
    fn next(&self, end: Option<Instant>) -> Option<FromPage> {
        let mut q = lock(&self.queue);
        loop {
            if let Some(m) = q.messages.pop_front() {
                self.changed.notify_all();
                return Some(m);
            }
            let left = end?.checked_duration_since(Instant::now())?;
            if q.over.is_some() {
                return None;
            }
            q = self
                .changed
                .wait_timeout(q, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

/// Read the pixels of `rects` of a picture of that size into `picture`. If
/// that has another size by now, they are read and forgotten, and `rects`
/// left empty.
fn take_pixels(
    from: &mut impl Read,
    picture: Option<Picture>,
    (width, height): (u32, u32),
    rects: &mut Vec<Rect>,
) -> io::Result<()> {
    let whole = Rect::new(0, 0, width as i32, height as i32);
    let wrong = |r: &Rect| r.is_empty() || r.intersect(&whole) != *r;
    if width.max(height) > 1 << 16 || rects.iter().any(wrong) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut picture = picture.as_ref().map(|p| lock(p));
    let mut fits = picture
        .as_mut()
        .filter(|p| (p.width, p.height) == (width, height));
    let mut lost = Vec::new();
    for r in rects.iter() {
        let n = r.w as usize * 4;
        for y in r.y as usize..r.bottom() as usize {
            let at = (y * width as usize + r.x as usize) * 4;
            let row = match &mut fits {
                Some(p) => &mut p.pixels[at..at + n],
                None => {
                    lost.resize(n, 0);
                    &mut lost[..]
                }
            };
            from.read_exact(row)?;
        }
    }
    if fits.is_none() {
        rects.clear();
    }
    Ok(())
}

/// What the page process last said about a tab.
struct View {
    id: u32,
    private: bool,
    viewport: Viewport,
    active: bool,
    cells: Option<TextCells>,
    url: String,
    title: String,
    failed: bool,
    zoom: f32,
    events: Vec<TabEvent>,
    damage: Vec<Rect>,
    picture: Picture,
    runs: Arc<Vec<TextRun>>,
    /// A frame came that the page process doesn't know to have arrived.
    unseen: bool,
    /// The process that had this tab is gone.
    lost: bool,
}

struct Core {
    opts: Options,
    waker: Waker,
    files: Arc<Files>,
    process: Option<Process>,
    tabs: Vec<Weak<RefCell<View>>>,
    next: u32,
    next_id: u64,
    ask: Option<Ask>,
    /// The user's decisions, for the next process.
    permissions: Vec<(String, Permission, bool)>,
}

impl Core {
    fn new(opts: Options, waker: Waker) -> Core {
        let n = &opts.native;
        let files = Files::new(n.download_dir.clone(), n.file_access);
        Core {
            files: Arc::new(files),
            opts,
            waker,
            process: None,
            tabs: Vec::new(),
            next: 0,
            next_id: 0,
            ask: None,
            permissions: Vec::new(),
        }
    }

    /// Have a page process.
    fn ensure(&mut self) -> Result<(), String> {
        if self.process.is_none() {
            let p = Process::start(&self.opts, &self.files, self.waker.clone());
            self.process = Some(p.map_err(|e| format!("can't start the page process: {e}"))?);
            for (origin, what, allowed) in self.permissions.clone() {
                self.tell(&ToPage::Permission {
                    origin,
                    what,
                    allowed: Some(allowed),
                });
            }
        }
        Ok(())
    }

    fn tell(&mut self, m: &ToPage) {
        let Some(p) = &mut self.process else { return };
        if send(&mut p.to, m).is_err() {
            // (part of the message may have been sent: there is no going on)
            let _ = p.to.shutdown(std::net::Shutdown::Both);
        }
    }

    fn open(&mut self, v: &RefCell<View>, url: &str) -> Result<(), String> {
        self.ensure()?;
        let mut v = v.borrow_mut();
        v.lost = false;
        let p = self.process.as_ref().expect("started above");
        lock(&p.inbox.pictures).insert(v.id, v.picture.clone());
        self.tell(&ToPage::Open {
            tab: v.id,
            url: url.into(),
            viewport: v.viewport,
            private: v.private,
        });
        self.tell(&ToPage::Tab(v.id, Do::Zoom(v.zoom)));
        let cells = v.cells.map(|c| (c.width, c.height));
        self.tell(&ToPage::Tab(v.id, Do::TextCells(cells)));
        if !v.active {
            self.tell(&ToPage::Tab(v.id, Do::Active(false)));
        }
        Ok(())
    }

    fn view(&self, tab: u32) -> Option<Rc<RefCell<View>>> {
        let mut views = self.tabs.iter().filter_map(Weak::upgrade);
        views.find(|v| v.borrow().id == tab)
    }

    fn take(&mut self, m: FromPage) {
        match m {
            FromPage::State {
                tab,
                url,
                title,
                failed,
                zoom,
            } => {
                let Some(v) = self.view(tab) else { return };
                let mut v = v.borrow_mut();
                if self.files.may_name(&url) {
                    v.url = url;
                }
                (v.title, v.failed, v.zoom) = (title, failed, zoom);
            }
            FromPage::Events(tab, events) => {
                let Some(v) = self.view(tab) else { return };
                let checked = events.into_iter().filter_map(|e| self.check(e));
                v.borrow_mut().events.extend(checked);
            }
            FromPage::Frame {
                tab, rects, runs, ..
            } => {
                let Some(v) = self.view(tab) else { return };
                let mut v = v.borrow_mut();
                v.unseen = true;
                v.damage.extend(rects);
                if let Some(r) = runs {
                    v.runs = Arc::new(r);
                }
            }
            FromPage::Ask(_) | FromPage::Text(..) => {}
        }
    }

    /// The addresses that a page process gives must not lead the user, or
    /// the shell, to a file that it may not have.
    fn check(&self, mut e: TabEvent) -> Option<TabEvent> {
        let fine = |u: &str| self.files.may_name(u);
        match &mut e {
            TabEvent::UrlChanged(u) | TabEvent::OpenTab { url: u, .. } if !fine(u) => return None,
            TabEvent::StatusText(t) if t.as_ref().is_some_and(|u| !fine(u)) => *t = None,
            TabEvent::HintTargets(all) => all.retain(|t| t.url.as_deref().is_none_or(fine)),
            // the native engine has none
            TabEvent::Popup { .. } => return None,
            _ => {}
        }
        Some(e)
    }

    /// The page process ended: every tab is told.
    fn lost(&mut self, why: String) {
        let Some(mut p) = self.process.take() else {
            return;
        };
        let _ = p.child.kill();
        let status = p.child.wait().map_or(String::new(), |s| format!(", {s}"));
        drop(p);
        eprintln!("the page process ended: {why}{status}");
        for v in self.tabs.iter().filter_map(Weak::upgrade) {
            let mut v = v.borrow_mut();
            v.lost = true;
            v.events.extend([
                TabEvent::LoadingState {
                    loading: false,
                    can_go_back: false,
                    can_go_forward: false,
                },
                TabEvent::Crashed(format!("the page process ended{status}")),
            ]);
        }
    }
}

type Shared = Rc<RefCell<Core>>;

/// Take in what has arrived; with `until`, also what comes up to the answer
/// with that id.
fn pump(core: &Shared, until: Option<u64>) -> Option<Result<String, String>> {
    let end = until.map(|_| Instant::now() + PATIENCE);
    loop {
        let inbox = core.borrow().process.as_ref().map(|p| p.inbox.clone())?;
        let Some(m) = inbox.next(end) else {
            let mut q = lock(&inbox.queue);
            if q.messages.is_empty() {
                if let Some(why) = q.over.take() {
                    drop(q);
                    core.borrow_mut().lost(why);
                }
                return None;
            }
            continue;
        };
        match m {
            FromPage::Text(id, text) if until == Some(id) => return Some(text),
            // the user may take any time, so nothing else is waited for
            FromPage::Ask(_) if until.is_some() => {
                lock(&inbox.queue).messages.push_front(m);
                (core.borrow().waker)();
                return None;
            }
            FromPage::Ask(d) => {
                // (the shell goes on drawing while it asks)
                let ask = core.borrow().ask.clone();
                let answer = ask.map_or(DialogResponse::Cancel, |ask| ask(d));
                core.borrow_mut().tell(&ToPage::Answer(answer));
            }
            m => core.borrow_mut().take(m),
        }
    }
}

/// The native engine, in another process.
pub struct RemoteEngine(Shared);

impl RemoteEngine {
    /// Starts the page process, which gets ready while the shell goes on.
    pub fn new(opts: Options, waker: Waker) -> Result<RemoteEngine, String> {
        let mut core = Core::new(opts, waker);
        core.ensure()?;
        Ok(RemoteEngine(Rc::new(RefCell::new(core))))
    }

    fn tab(
        &mut self,
        url: &str,
        viewport: Viewport,
        private: bool,
    ) -> Result<Box<dyn Tab>, String> {
        let tab = self.new_tab(url, viewport, private);
        let mut core = self.0.borrow_mut();
        core.files.visit(url);
        core.open(&tab.view, url)?;
        Ok(Box::new(tab))
    }

    fn new_tab(&mut self, url: &str, viewport: Viewport, private: bool) -> RemoteTab {
        let mut core = self.0.borrow_mut();
        core.next += 1;
        let frame = Frame::new(viewport.width.max(1), viewport.height.max(1));
        let picture = Arc::new(Mutex::new(frame));
        let view = Rc::new(RefCell::new(View {
            id: core.next,
            private,
            viewport,
            active: true,
            cells: None,
            url: url.into(),
            title: url.into(),
            failed: false,
            zoom: 1.0,
            events: Vec::new(),
            damage: Vec::new(),
            picture: picture.clone(),
            runs: Arc::default(),
            unseen: false,
            lost: false,
        }));
        core.tabs.retain(|t| t.strong_count() > 0);
        core.tabs.push(Rc::downgrade(&view));
        RemoteTab {
            core: self.0.clone(),
            picture,
            view,
        }
    }
}

impl Engine for RemoteEngine {
    fn name(&self) -> &'static str {
        "native"
    }

    fn create_tab(&mut self, url: &str, viewport: Viewport) -> Result<Box<dyn Tab>, String> {
        self.tab(url, viewport, false)
    }

    fn create_private_tab(
        &mut self,
        url: &str,
        viewport: Viewport,
    ) -> Result<Box<dyn Tab>, String> {
        self.tab(url, viewport, true)
    }

    fn set_ask(&mut self, ask: Ask) {
        self.0.borrow_mut().ask = Some(ask);
    }

    fn set_permission(&mut self, origin: &str, what: Permission, allowed: Option<bool>) {
        let mut core = self.0.borrow_mut();
        core.permissions
            .retain(|(o, w, _)| o != origin || *w != what);
        if let Some(a) = allowed {
            core.permissions.push((origin.into(), what, a));
        }
        core.tell(&ToPage::Permission {
            origin: origin.into(),
            what,
            allowed,
        });
    }

    fn pump(&mut self) {
        pump(&self.0, None);
    }

    /// (the waker says when)
    fn next_wakeup(&self) -> Option<Instant> {
        None
    }

    fn shutdown(&mut self) {
        let mut core = self.0.borrow_mut();
        core.tell(&ToPage::Quit);
        let Some(mut p) = core.process.take() else {
            return;
        };
        // it saves cookies and storage
        let _ = p.to.shutdown(std::net::Shutdown::Write);
        let end = Instant::now() + PATIENCE;
        while matches!(p.child.try_wait(), Ok(None)) && Instant::now() < end {
            while p.inbox.next(None).is_some() {}
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Drop for RemoteEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct RemoteTab {
    core: Shared,
    view: Rc<RefCell<View>>,
    picture: Picture,
}

impl RemoteTab {
    fn tell(&self, what: Do) {
        let v = self.view.borrow();
        if !v.lost {
            self.core.borrow_mut().tell(&ToPage::Tab(v.id, what));
        }
    }

    fn id(&self) -> u64 {
        let mut core = self.core.borrow_mut();
        core.next_id += 1;
        core.next_id
    }

    /// Open `url` in a new process, if the tab's is gone.
    fn reopen(&self, url: &str) -> bool {
        if !self.view.borrow().lost {
            return false;
        }
        let opened = self.core.borrow_mut().open(&self.view, url);
        if let Err(e) = opened {
            self.view.borrow_mut().events.push(TabEvent::Crashed(e));
        }
        true
    }
}

struct Shown<'a>(MutexGuard<'a, Frame>);

impl std::ops::Deref for Shown<'_> {
    type Target = Frame;
    fn deref(&self) -> &Frame {
        &self.0
    }
}

impl Tab for RemoteTab {
    fn engine_name(&self) -> &'static str {
        "native"
    }

    fn url(&self) -> String {
        self.view.borrow().url.clone()
    }

    fn title(&self) -> String {
        self.view.borrow().title.clone()
    }

    fn failed(&self) -> bool {
        self.view.borrow().failed
    }

    fn navigate(&mut self, url: &str) {
        self.core.borrow().files.visit(url);
        if !self.reopen(url) {
            self.tell(Do::Navigate(url.into()));
        }
    }

    fn go_back(&mut self) {
        self.tell(Do::Back);
    }

    fn go_forward(&mut self) {
        self.tell(Do::Forward);
    }

    fn reload(&mut self, ignore_cache: bool) {
        let url = self.url();
        if !self.reopen(&url) {
            self.tell(Do::Reload(ignore_cache));
        }
    }

    fn stop(&mut self) {
        self.tell(Do::Stop);
    }

    fn resize(&mut self, viewport: Viewport) {
        let mut v = self.view.borrow_mut();
        if v.viewport == viewport {
            return;
        }
        v.viewport = viewport;
        lock(&v.picture).resize(viewport.width.max(1), viewport.height.max(1));
        drop(v);
        self.tell(Do::Resize(viewport));
    }

    fn set_active(&mut self, active: bool) {
        self.view.borrow_mut().active = active;
        self.tell(Do::Active(active));
    }

    fn mouse(&mut self, ev: &MouseInput) {
        self.tell(Do::Mouse(*ev));
    }

    fn key(&mut self, ev: &KeyInput) {
        self.tell(Do::Key(*ev));
    }

    fn insert_text(&mut self, text: &str) {
        self.tell(Do::Insert(text.into()));
    }

    fn selected_text(&self) -> String {
        if self.view.borrow().lost {
            return String::new();
        }
        let id = self.id();
        self.tell(Do::SelectedText(id));
        let text = pump(&self.core, Some(id));
        text.and_then(Result::ok).unwrap_or_default()
    }

    fn caret_mode(&mut self, on: bool) {
        self.tell(Do::CaretMode(on));
    }

    fn move_caret(&mut self, by: Motion, forward: bool, extend: bool) {
        self.tell(Do::MoveCaret {
            by,
            forward,
            extend,
        });
    }

    fn clear_selection(&mut self) {
        self.tell(Do::ClearSelection);
    }

    fn set_zoom(&mut self, zoom: f32) {
        self.view.borrow_mut().zoom = zoom.clamp(0.25, 5.0);
        self.tell(Do::Zoom(zoom));
    }

    fn zoom(&self) -> f32 {
        self.view.borrow().zoom
    }

    fn find(&mut self, query: &str, forward: bool, find_next: bool) {
        self.tell(Do::Find {
            query: query.into(),
            forward,
            next: find_next,
        });
    }

    fn stop_find(&mut self, clear_selection: bool) {
        self.tell(Do::StopFind(clear_selection));
    }

    fn eval_js(&mut self, code: &str) -> u64 {
        let id = self.id();
        self.tell(Do::Eval(id, code.into()));
        id
    }

    fn scroll_to_edge(&mut self, bottom: bool) {
        self.tell(Do::ScrollToEdge(bottom));
    }

    fn request_hints(&mut self) {
        self.tell(Do::Hints);
    }

    fn respond_dialog(&mut self, id: u64, response: DialogResponse) {
        if let DialogResponse::Files(paths) = &response {
            let files = self.core.borrow().files.clone();
            paths.iter().for_each(|p| files.pick(p));
        }
        self.tell(Do::Respond(id, response));
    }

    fn frame(&self) -> FrameGuard<'_> {
        Box::new(Shown(lock(&self.picture)))
    }

    fn take_damage(&mut self) -> Vec<Rect> {
        let mut v = self.view.borrow_mut();
        let damage = std::mem::take(&mut v.damage);
        let seen = std::mem::take(&mut v.unseen);
        drop(v);
        if seen {
            self.tell(Do::Seen);
        }
        damage
    }

    fn poll_events(&mut self) -> Vec<TabEvent> {
        std::mem::take(&mut self.view.borrow_mut().events)
    }

    fn set_text_cells(&mut self, cells: Option<TextCells>) {
        let mut v = self.view.borrow_mut();
        if v.cells != cells {
            v.cells = cells;
            drop(v);
            self.tell(Do::TextCells(cells.map(|c| (c.width, c.height))));
        }
    }

    fn text_runs(&self) -> Arc<Vec<TextRun>> {
        self.view.borrow().runs.clone()
    }

    fn close(&mut self) {
        self.tell(Do::Close);
        let v = self.view.borrow();
        if let Some(p) = &self.core.borrow().process {
            lock(&p.inbox.pictures).remove(&v.id);
        }
    }
}

/// What a tab of this size tells the shell when its page process sends
/// `bytes`, whatever they are. For `cs-fuzz` and the tests.
#[doc(hidden)]
pub fn hear(bytes: &[u8], width: u32, height: u32) -> (Vec<TabEvent>, Vec<Rect>, String) {
    let core = Core::new(Options::default(), Arc::new(|| {}));
    let mut engine = RemoteEngine(Rc::new(RefCell::new(core)));
    let viewport = Viewport {
        width,
        height,
        scale: 1.0,
    };
    let mut tab = engine.new_tab("about:blank", viewport, false);
    let inbox = Inbox::default();
    lock(&inbox.pictures).insert(tab.view.borrow().id, tab.picture.clone());
    // (few enough messages that none has to wait)
    inbox.fill(
        &bytes[..bytes.len().min(MAX_WAITING)],
        &(Arc::new(|| {}) as Waker),
    );
    while let Some(m) = inbox.next(None) {
        engine.0.borrow_mut().take(m);
    }
    (tab.poll_events(), tab.take_damage(), tab.url())
}

/// `cellsurf --dump-layout`: load `url` and return a text dump of its
/// fragment tree.
pub fn dump_layout(
    opts: Options,
    url: &str,
    viewport: Viewport,
    timeout: Duration,
) -> Result<String, String> {
    let mut core = Core::new(opts, Arc::new(|| {}));
    core.ensure()?;
    core.files.visit(url);
    core.tell(&ToPage::Layout {
        url: url.into(),
        viewport,
        ms: timeout.as_millis() as u64,
    });
    let inbox = core.process.as_ref().expect("started above").inbox.clone();
    let end = Instant::now() + timeout + PATIENCE;
    while let Some(m) = inbox.next(Some(end)) {
        if let FromPage::Text(_, text) = m {
            return text;
        }
    }
    Err("the page process didn't answer".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::push;

    fn state(url: &str) -> FromPage {
        FromPage::State {
            tab: 1,
            url: url.into(),
            title: "t".into(),
            failed: false,
            zoom: 1.0,
        }
    }

    fn frame(size: (u32, u32), rects: Vec<Rect>) -> FromPage {
        FromPage::Frame {
            tab: 1,
            width: size.0,
            height: size.1,
            rects,
            runs: None,
        }
    }

    #[test]
    fn an_address_leads_to_no_file() {
        let secret = || "file:///etc/passwd".to_string();
        let mut b = Vec::new();
        push(&mut b, &state("https://a.example/"));
        push(&mut b, &state(&secret()));
        let link = |url: Option<String>| HintTarget {
            rect: Rect::default(),
            kind: HintKind::Link,
            url,
            text: String::new(),
        };
        let events = vec![
            TabEvent::UrlChanged(secret()),
            TabEvent::StatusText(Some(secret())),
            TabEvent::OpenTab {
                url: secret(),
                background: false,
            },
            TabEvent::Popup {
                id: 1,
                background: false,
            },
            TabEvent::HintTargets(vec![link(Some(secret())), link(None)]),
        ];
        push(&mut b, &FromPage::Events(1, events));
        // (and tabs that there aren't)
        push(&mut b, &FromPage::Events(7, vec![TabEvent::CloseRequested]));
        let (events, _, url) = hear(&b, 8, 8);
        let want = [
            TabEvent::StatusText(None),
            TabEvent::HintTargets(vec![link(None)]),
        ];
        assert_eq!(events, want);
        assert_eq!(url, "https://a.example/");
    }

    #[test]
    fn pixels_stay_in_the_picture() {
        let last = || FromPage::Events(1, vec![TabEvent::CloseRequested]);
        let whole = Rect::new(0, 0, 8, 8);
        for (size, rect, pixels, goes_on, damage) in [
            ((8, 8), Rect::new(6, 7, 2, 1), 8, true, 1),
            // a size that is no longer the tab's
            ((9, 9), Rect::new(8, 8, 1, 1), 4, true, 0),
            ((8, 8), Rect::new(6, 7, 3, 1), 12, false, 0),
            ((8, 8), Rect::new(-1, 0, 2, 1), 8, false, 0),
            ((8, 8), Rect::new(0, 0, 0, 1), 0, false, 0),
            ((1 << 20, 1 << 20), whole, 256, false, 0),
        ] {
            let mut b = Vec::new();
            push(&mut b, &frame(size, vec![rect]));
            b.extend(vec![1; pixels]);
            push(&mut b, &last());
            let (events, got, _) = hear(&b, 8, 8);
            assert_eq!(
                (!events.is_empty(), got.len()),
                (goes_on, damage),
                "{rect:?}"
            );
        }
    }
}
