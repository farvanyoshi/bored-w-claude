//! The page process: runs the native engine and does what the shell says.

use std::collections::{HashMap, VecDeque};
use std::io::{BufReader, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use cs_api::*;
use cs_font::FontDb;
use cs_native::{NativeEngine, NativeOptions};
use cs_net::lock;

use crate::jail::{self, KEEP, READ};
use crate::proto::{Do, FromPage, Setup, ToPage, MAX_EVENTS, MAX_RECTS};
use crate::wire::{message, push, receive, MAX_TEXT};
use crate::{ask, broker, sys};

/// Events with more bytes go alone, and are looked at first: what a page
/// makes too large for the shell must not end the process.
const LARGE: usize = 64 << 10;

/// What the shell said, and wake-ups by the engine's threads.
#[derive(Default)]
struct Inbox {
    state: Mutex<(VecDeque<ToPage>, bool)>,
    changed: Condvar,
}

impl Inbox {
    fn wake(&self) {
        lock(&self.state).1 = true;
        self.changed.notify_all();
    }

    fn put(&self, m: ToPage) {
        lock(&self.state).0.push_back(m);
        self.changed.notify_all();
    }

    /// Everything that has come, waiting for something until `end`.
    fn take(&self, end: Option<Instant>) -> VecDeque<ToPage> {
        let mut s = lock(&self.state);
        while s.0.is_empty() && !s.1 {
            let left = end.map(|e| e.saturating_duration_since(Instant::now()));
            if left == Some(Duration::ZERO) {
                break;
            }
            let left = left.unwrap_or(Duration::from_secs(3600));
            let waited = self.changed.wait_timeout(s, left);
            s = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
        s.1 = false;
        std::mem::take(&mut s.0)
    }

    /// The answer to a script's question; all else stays for later.
    fn answer(&self) -> DialogResponse {
        let mut s = lock(&self.state);
        loop {
            if let Some(i) = s.0.iter().position(|m| matches!(m, ToPage::Answer(_))) {
                if let Some(ToPage::Answer(a)) = s.0.remove(i) {
                    return a;
                }
            }
            if s.0.iter().any(|m| matches!(m, ToPage::Quit)) {
                return DialogResponse::Cancel;
            }
            s = self.changed.wait(s).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// The way back to the shell. If that is gone, so is this process.
struct Shell(UnixStream);

impl Shell {
    fn write(&self, bytes: &[u8]) {
        if (&self.0).write_all(bytes).is_err() {
            std::process::exit(0);
        }
    }

    fn say(&self, m: &FromPage) {
        self.write(&message(m));
    }

    /// Will the shell take it?
    fn takes(m: &FromPage) -> bool {
        let b = message(m);
        b.len() <= LARGE || receive::<FromPage>(&mut &b[..]).is_ok()
    }
}

/// Be the page process of the cellsurf that started this one.
/// `char_width`: see [`TextCells`].
pub fn page_process(char_width: fn(char) -> usize) -> i32 {
    // SAFETY: the shell gives two sockets in the place of input and output,
    // which nothing in this process has touched yet.
    let [messages, requests] =
        [0, 1].map(|fd| UnixStream::from(unsafe { OwnedFd::from_raw_fd(fd) }));
    sys::let_go();
    sys::no_core_dump();
    let Ok(from) = messages.try_clone() else {
        return 1;
    };
    let mut from = BufReader::new(from);
    let Ok(setup) = receive::<Setup>(&mut from) else {
        eprintln!("cellsurf: {} is for cellsurf itself", crate::PAGE_PROCESS);
        return 1;
    };
    cs_mem::set_limit(setup.memory);
    // (reads a little of every font file)
    let fonts = Arc::new(FontDb::system());
    if setup.confined {
        let (files, calls) = jail::lock_up(&readable(&setup, &fonts));
        if !calls {
            eprintln!("page process: this system can't limit system calls (seccomp)");
        }
        if !files {
            eprintln!("page process: this system can't keep files from it (Landlock)");
        }
        // (every macOS can do both)
        if cfg!(target_os = "macos") && !files {
            return 1;
        }
    }
    ask::install(requests);

    let inbox = Arc::new(Inbox::default());
    let theirs = inbox.clone();
    let reads = broker::spawn("shell-messages", move || {
        while let Ok(m) = receive(&mut from) {
            theirs.put(m);
        }
        theirs.put(ToPage::Quit);
        // a page that doesn't come to an end is left behind
        std::thread::sleep(Duration::from_secs(5));
        std::process::exit(0);
    });
    if reads.is_err() {
        return 1;
    }
    let shell = Rc::new(Shell(messages));
    run(setup, fonts, inbox, shell, char_width);
    0
}

/// The files that the engine opens by itself. All others it gets from the
/// broker.
fn readable(setup: &Setup, fonts: &FontDb) -> Vec<(PathBuf, u64)> {
    let mut all: Vec<(PathBuf, u64)> = cs_net::tls::bundle_paths()
        .into_iter()
        .chain(["/dev/urandom", "/etc/localtime", "/usr/share/zoneinfo"].map(String::from))
        .map(|p| (p.into(), READ))
        .collect();
    // directories that hold only fonts, and fonts elsewhere one by one
    let dirs = match cfg!(target_os = "macos") {
        true => ["/System/Library/Fonts", "/Library/Fonts"],
        false => ["/usr/share/fonts", "/usr/local/share/fonts"],
    };
    all.extend(dirs.map(|d| (d.into(), READ)));
    for f in &fonts.faces {
        if !dirs.iter().any(|d| f.path.starts_with(d)) {
            all.push((f.path.clone(), READ));
        }
    }
    let own = setup.cookie_file.as_ref().and_then(|f| f.parent());
    for dir in setup.storage_dir.as_deref().into_iter().chain(own) {
        all.push((dir.into(), KEEP));
    }
    all
}

/// A tab, and what the shell knows of it.
struct Page {
    tab: Box<dyn Tab>,
    said: Option<(String, String, bool, f32)>,
    active: bool,
    /// Changes that the shell hasn't got, and whether it can take them.
    damage: Vec<Rect>,
    ready: bool,
    runs: Arc<Vec<TextRun>>,
    /// The shell's ids of scripts it had run, by the engine's.
    evals: HashMap<u64, u64>,
}

fn run(
    setup: Setup,
    fonts: Arc<FontDb>,
    inbox: Arc<Inbox>,
    shell: Rc<Shell>,
    char_width: fn(char) -> usize,
) {
    let waker: Waker = {
        let inbox = inbox.clone();
        Arc::new(move || inbox.wake())
    };
    let options = NativeOptions {
        download_dir: setup.download_dir,
        user_agent: setup.user_agent,
        disable_javascript: setup.disable_javascript,
        storage_dir: setup.storage_dir,
        cookie_file: setup.cookie_file,
        location: setup.location,
        file_access: setup.file_access,
    };
    let mut engine = NativeEngine::with_fonts(options, waker, fonts);
    let (asks, answers) = (shell.clone(), inbox.clone());
    engine.set_ask(Rc::new(move |d| {
        asks.say(&FromPage::Ask(d));
        answers.answer()
    }));
    let mut pages: HashMap<u32, Page> = HashMap::new();
    loop {
        let mut todo = inbox.take(engine.next_wakeup());
        while let Some(m) = todo.pop_front() {
            match m {
                ToPage::Quit => {
                    pages.values_mut().for_each(|p| p.tab.close());
                    pages.clear();
                    engine.shutdown();
                    return;
                }
                ToPage::Open {
                    tab,
                    url,
                    viewport,
                    private,
                } => {
                    let made = match private {
                        true => engine.create_private_tab(&url, viewport),
                        false => engine.create_tab(&url, viewport),
                    };
                    let Ok(made) = made else { continue };
                    let page = Page {
                        tab: made,
                        said: None,
                        active: true,
                        damage: Vec::new(),
                        ready: true,
                        runs: Arc::default(),
                        evals: HashMap::new(),
                    };
                    pages.insert(tab, page);
                }
                ToPage::Tab(id, Do::Close) => {
                    if let Some(mut p) = pages.remove(&id) {
                        p.tab.close();
                    }
                }
                ToPage::Tab(id, what) => {
                    // of the places the mouse went through while the page
                    // was busy, only the last matters
                    if let (Do::Mouse(a), Some(ToPage::Tab(next, Do::Mouse(b)))) =
                        (&what, todo.front())
                    {
                        if *next == id && (a.kind, b.kind) == (MouseKind::Move, MouseKind::Move) {
                            continue;
                        }
                    }
                    if let Some(p) = pages.get_mut(&id) {
                        p.obey(what, &shell, char_width);
                    }
                }
                ToPage::Permission {
                    origin,
                    what,
                    allowed,
                } => engine.set_permission(&origin, what, allowed),
                ToPage::Layout { url, viewport, ms } => {
                    let text = cs_native::dump_layout(&url, viewport, Duration::from_millis(ms));
                    let text = text.map(|mut t| {
                        while t.len() > MAX_TEXT {
                            let rest = t.split_off(t.floor_char_boundary(MAX_TEXT));
                            shell.say(&FromPage::Part(std::mem::replace(&mut t, rest)));
                        }
                        t
                    });
                    shell.say(&FromPage::Text(0, text));
                }
                ToPage::Answer(_) => {} // (nobody asks any more)
            }
        }
        engine.pump();
        for (id, p) in &mut pages {
            p.report(*id, &shell);
        }
    }
}

impl Page {
    fn obey(&mut self, what: Do, shell: &Shell, char_width: fn(char) -> usize) {
        let t = &mut self.tab;
        match what {
            Do::Navigate(url) => t.navigate(&url),
            Do::Back => t.go_back(),
            Do::Forward => t.go_forward(),
            Do::Reload(ignore_cache) => t.reload(ignore_cache),
            Do::Stop => t.stop(),
            Do::Resize(v) => {
                t.resize(v);
                // (changes of the old picture mean nothing in the new one)
                self.damage = vec![t.frame().bounds()];
            }
            Do::Active(on) => {
                self.active = on;
                t.set_active(on);
            }
            Do::Mouse(m) => t.mouse(&m),
            Do::Key(k) => t.key(&k),
            Do::Insert(text) => t.insert_text(&text),
            Do::CaretMode(on) => t.caret_mode(on),
            Do::MoveCaret {
                by,
                forward,
                extend,
            } => t.move_caret(by, forward, extend),
            Do::ClearSelection => t.clear_selection(),
            Do::Zoom(z) => t.set_zoom(z),
            Do::Find {
                query,
                forward,
                next,
            } => t.find(&query, forward, next),
            Do::StopFind(clear) => t.stop_find(clear),
            Do::Eval(id, code) => {
                let own = t.eval_js(&code);
                self.evals.insert(own, id);
            }
            Do::FillLogin(id, origin, user, password) => {
                let own = t.fill_login(&origin, &user, &password);
                self.evals.insert(own, id);
            }
            Do::ScrollToEdge(bottom) => t.scroll_to_edge(bottom),
            Do::Hints => t.request_hints(),
            Do::Respond(id, r) => t.respond_dialog(id, r),
            Do::TextCells(size) => t.set_text_cells(size.map(|(width, height)| TextCells {
                width,
                height,
                char_width,
            })),
            Do::Seen => self.ready = true,
            Do::SelectedText(id) => shell.say(&FromPage::Text(id, Ok(t.selected_text()))),
            Do::Close => {}
        }
    }

    /// Tell the shell what is new.
    fn report(&mut self, tab: u32, shell: &Shell) {
        let t = &mut self.tab;
        let mut events = t.poll_events();
        for e in &mut events {
            if let TabEvent::JsResult { id, .. } = e {
                *id = self.evals.remove(id).unwrap_or(0);
            }
        }
        self.damage.extend(t.take_damage());
        let mut out = Vec::new();
        let now = (t.url(), t.title(), t.failed(), t.zoom());
        if self.said.as_ref() != Some(&now) {
            let (url, title, failed, zoom) = now.clone();
            push(
                &mut out,
                &FromPage::State {
                    tab,
                    url,
                    title,
                    failed,
                    zoom,
                },
            );
            self.said = Some(now);
        }
        let mut some = Vec::new();
        let mut bytes = 0;
        for e in events {
            let own = message(&e).len();
            if !some.is_empty() && (bytes + own > LARGE || some.len() == MAX_EVENTS) {
                push(&mut out, &FromPage::Events(tab, std::mem::take(&mut some)));
                bytes = 0;
            }
            bytes += own;
            let question = match &e {
                TabEvent::Dialog(d) => Some(d.id),
                _ => None,
            };
            some.push(e);
            if own > LARGE {
                let m = FromPage::Events(tab, std::mem::take(&mut some));
                bytes = 0;
                if Shell::takes(&m) {
                    push(&mut out, &m);
                } else if let Some(id) = question {
                    t.respond_dialog(id, DialogResponse::Cancel);
                }
            }
        }
        if !some.is_empty() {
            push(&mut out, &FromPage::Events(tab, some));
        }
        if self.active && self.ready && !self.damage.is_empty() {
            self.ready = false;
            let runs = t.text_runs();
            let changed = !Arc::ptr_eq(&runs, &self.runs);
            let new = changed.then(|| runs.to_vec());
            self.runs = runs;
            let frame = t.frame();
            let rects = apart(std::mem::take(&mut self.damage), frame.bounds());
            let head = |runs| FromPage::Frame {
                tab,
                width: frame.width,
                height: frame.height,
                rects: rects.clone(),
                runs,
            };
            let with_text = head(new);
            match Shell::takes(&with_text) {
                true => push(&mut out, &with_text),
                false => push(&mut out, &head(None)),
            }
            // a whole picture is megabytes: only parts of a row are copied
            for r in &rects {
                let row = |y: i32| y as usize * frame.stride() + r.x as usize * 4;
                if r.w == frame.width as i32 {
                    shell.write(&out);
                    out.clear();
                    shell.write(&frame.pixels[row(r.y)..row(r.bottom())]);
                    continue;
                }
                for y in r.y..r.bottom() {
                    out.extend_from_slice(&frame.pixels[row(y)..][..r.w as usize * 4]);
                    if out.len() > 64 << 10 {
                        shell.write(&out);
                        out.clear();
                    }
                }
            }
        }
        if !out.is_empty() {
            shell.write(&out);
        }
    }
}

/// `rects` inside `whole`, none of them inside another, as one if there are
/// many.
fn apart(rects: Vec<Rect>, whole: Rect) -> Vec<Rect> {
    let mut out: Vec<Rect> = Vec::new();
    for r in rects {
        let r = r.intersect(&whole);
        if r.is_empty() || out.iter().any(|o| o.intersect(&r) == r) {
            continue;
        }
        out.retain(|o| r.intersect(o) != *o);
        out.push(r);
    }
    if out.len() > MAX_RECTS {
        let all = out.iter().fold(Rect::default(), |a, b| a.union(b));
        out = vec![all];
    }
    out
}
