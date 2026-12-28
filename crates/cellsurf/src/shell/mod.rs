//! The browser shell: tabs, URL bar, status line, vim-style modes, mouse
//! routing, overlays (hints, menus, dialogs, console) and the frame loop.
//! It only talks to page engines through the `cs_api` traits.

mod dialogs;
mod edit;
mod guard;
mod hints;
mod import;
mod keys;
mod lineedit;
pub mod overlay;
pub mod passwords;
mod pickers;
mod restore;
mod select;
mod settings;
pub mod store;
mod view;
mod watch;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use cs_api::{
    CursorShape, DialogKind, DialogRequest, DialogResponse, Engine, HintKind, HintTarget, Key,
    KeyInput, LogLevel, Modifiers, MouseButton, MouseInput, MouseKind, Permission, Rect, Tab,
    TabEvent, Viewport,
};
use cs_term::color::ColorDepth;
use cs_term::input::Event;
use cs_term::mouse::{TermButton, TermMouse, TermMouseKind};
use cs_term::render::RenderConfig;
use cs_term::text::{self, Style};
use cs_term::width::{str_width, truncate};

use crate::args::fixup_url_with;
use crate::session::{Session, SessionEvent};
use dialogs::{Area, Asked, Asker, Decisions, Dialog, Outcome};
use edit::Edit;
use lineedit::{EditResult, LineEdit};
use overlay::{theme, CellRect, Hit, Line, Overlay};
use select::Selecting;
use store::{Bookmarks, Config, History};
use view::PageView;

/// Rows used by the chrome above and below the page viewport.
const TOP_ROWS: u32 = 2;
const BOTTOM_ROWS: u32 = 1;

/// The most text a page may copy, in bytes.
const MAX_COPY: usize = 1 << 20;

/// How soon after a page copied something it can do so again. Each copy goes
/// through the terminal and may start a program.
const COPY_PAUSE: Duration = Duration::from_millis(500);

pub(crate) const READER: &str = include_str!("reader.js");

const ZOOM_STEPS: &[f32] = &[
    0.25, 0.33, 0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 5.0,
];

pub struct ShellOptions {
    pub start_url: Option<String>,
    pub fps: u32,
    pub zoom: f32,
    pub scale: Option<f32>,
    pub homepage: String,
    /// Remember between runs what sites may use.
    pub remember: bool,
    /// A problem to show at the start.
    pub notice: Option<String>,
    /// Where the open tabs are kept for the next start; none are with
    /// `--temp-profile`.
    pub session_dir: Option<PathBuf>,
    /// Every tab is private (`--private`).
    pub private: bool,
    /// The process that asks the user's password manager.
    pub passwords: Option<passwords::Helper>,
}

struct TabEntry {
    tab: Box<dyn Tab>,
    url: String,
    title: String,
    loading: bool,
    progress: f32,
    can_back: bool,
    can_forward: bool,
    hover: Option<String>,
    cursor: CursorShape,
    zoom: f32,
    find: Option<(u32, u32)>,
    console: VecDeque<(LogLevel, String)>,
    gesture: guard::Gesture,
    /// A page opened it, so its page may close it.
    by_page: bool,
    /// Its cookies, storage and addresses are forgotten.
    private: bool,
    /// Restored and not shown yet: it has no page (see restore.rs).
    asleep: bool,
    asked: Rc<RefCell<Asked>>,
    /// What the user let sites use, or not, until the tab leaves the site.
    answers: Vec<(String, Permission, bool)>,
    /// The script that switches the reader view, until it answers.
    reader: Option<u64>,
    /// The script asked for something to edit, until it answers.
    edit: Option<(u64, Edit)>,
    /// The script that fills in a login, until it answers.
    filling: Option<u64>,
}

impl TabEntry {
    fn new(tab: Box<dyn Tab>, url: &str, zoom: f32) -> TabEntry {
        TabEntry {
            tab,
            url: url.to_string(),
            title: String::new(),
            loading: true,
            progress: 0.0,
            can_back: false,
            can_forward: false,
            hover: None,
            cursor: CursorShape::Default,
            zoom,
            find: None,
            console: VecDeque::new(),
            gesture: guard::Gesture::default(),
            by_page: false,
            private: false,
            asleep: false,
            asked: Rc::default(),
            answers: Vec::new(),
            reader: None,
            edit: None,
            filling: None,
        }
    }

    fn label(&self) -> String {
        if !self.title.trim().is_empty() {
            self.title.trim().to_string()
        } else {
            let u = self
                .url
                .trim_start_matches("https://")
                .trim_start_matches("http://");
            if is_start_page(u) {
                "start".into()
            } else {
                u.to_string()
            }
        }
    }

    fn log(&mut self, level: LogLevel, msg: String) {
        for line in msg.lines() {
            // (a line is a row of the console)
            let line = &line[..line.floor_char_boundary(8 << 10)];
            self.console.push_back((level, line.to_string()));
        }
        while self.console.len() > 1000 {
            self.console.pop_front();
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum MenuAction {
    Back,
    Forward,
    Reload,
    OpenNewTab(String),
    /// A link of the page in front.
    OpenLink(String),
    Open(String),
    CopyText(String),
    BookmarkPage,
    Reader,
    /// Fill in this login of the list that the menu shows.
    Login(usize),
    OtherEngine,
    ViewSource,
    /// Of the list that the menu shows.
    Delete(usize),
    OpenPrivate(String),
    /// What changed on the watched page in this row.
    Watch(usize),
    /// Change the setting in this row.
    Setting(usize),
    Close,
}

/// Lists whose items `x` deletes.
#[derive(Clone, Copy, PartialEq)]
enum List {
    Bookmarks,
    Permissions,
    Watches,
}

struct Menu {
    title: String,
    items: Vec<(String, MenuAction)>,
    selected: usize,
    /// Anchor cell (top-left) — None = centered.
    anchor: Option<(u32, u32)>,
    list: Option<List>,
    scroll: usize,
}

struct HintState {
    targets: Vec<(String, HintTarget)>,
    typed: String,
    new_tab: bool,
    waiting: bool,
}

struct UrlEdit {
    edit: LineEdit,
    new_tab: bool,
    /// The new tab is to be private.
    private: bool,
    suggestions: Vec<store::Entry>,
    selected: Option<usize>,
}

enum Prompt {
    Find(LineEdit),
    Command(LineEdit),
}

struct Console {
    open: bool,
    edit: LineEdit,
    scroll: usize,
    history: Vec<String>,
    history_pos: Option<usize>,
}

#[derive(Default)]
struct MouseState {
    buttons: u8,
    last_press: Option<(Instant, f32, f32, TermButton)>,
    click_count: u32,
    in_viewport: bool,
    last_pos: (f32, f32),
}

pub struct Shell {
    session: Rc<RefCell<Session>>,
    asker: Rc<Asker>,
    engines: Vec<Box<dyn Engine>>,
    make_engine: Box<dyn FnMut(&str) -> Result<Box<dyn Engine>, String>>,
    default_engine: String,
    /// The file of open tabs, if this run has it.
    session_file: Option<restore::Session>,
    private_mode: bool,
    tabs: Vec<TabEntry>,
    active: usize,
    closed: Vec<(String, &'static str)>,
    renderer: PageView,
    colors: ColorDepth,
    vp: RenderConfig,
    scale_override: Option<f32>,
    insert: bool,
    selecting: Option<Selecting>,
    /// What a page copied, until it is on the clipboard.
    page_copy: Option<String>,
    page_copied: Option<Instant>,
    keys: keys::Keys,
    /// The keys pressed so far, of several for one command.
    chord: Vec<KeyInput>,
    url_edit: Option<UrlEdit>,
    prompt: Option<Prompt>,
    last_find: String,
    hints: Option<HintState>,
    menu: Option<Menu>,
    dialogs: VecDeque<(usize, Dialog)>,
    /// Keep choices between runs (not with `--temp-profile`).
    remember: bool,
    decisions: Decisions,
    /// Where the file picker starts.
    folder: PathBuf,
    last_notification: Option<Instant>,
    console: Console,
    /// Text to open in the editor: whether it goes back into a box, one of
    /// one line, and the text.
    edit_job: Option<(bool, bool, String)>,
    help: bool,
    passwords: passwords::Passwords,
    watching: watch::Watching,
    message: Option<(String, Instant, bool)>,
    bookmarks: Bookmarks,
    history: History,
    config: Config,
    homepage: String,
    default_zoom: f32,
    damage: Vec<Rect>,
    full_redraw: bool,
    chrome_dirty: bool,
    overlay_dirty: bool,
    prev_overlays: Vec<CellRect>,
    /// The toolbar rows and the status line as the terminal shows them
    /// (empty: unknown), so that low-data mode sends only what changed.
    chrome_sent: [Vec<u8>; 3],
    tab_regions: Vec<(u32, u32, usize)>,
    new_tab_region: (u32, u32),
    nav_regions: Vec<(u32, u32, &'static str)>,
    url_region: (u32, u32),
    pointer: CursorShape,
    mouse: MouseState,
    frame_interval: Duration,
    last_frame: Instant,
    quit: bool,
    title_sent: String,
    show_stats: bool,
    last_stats: String,
}

/// A zoom typed as a number (`:zoom N`, `--zoom N`, `zoom = N` in the
/// config): over 10 it is a percentage, and the result stays within the
/// zoom steps (25 % to 500 %); NaN means no zoom (100 %).
pub fn zoom_factor(z: f32) -> f32 {
    if z.is_nan() {
        return 1.0;
    }
    let z = if z > 10.0 { z / 100.0 } else { z };
    z.clamp(ZOOM_STEPS[0], ZOOM_STEPS[ZOOM_STEPS.len() - 1])
}

fn find_zoom_step(z: f32, dir: i32) -> f32 {
    let idx = ZOOM_STEPS.iter().position(|&s| (s - z).abs() < 0.01);
    match (idx, dir) {
        (_, 0) => 1.0,
        (Some(i), d) if d > 0 => ZOOM_STEPS[(i + 1).min(ZOOM_STEPS.len() - 1)],
        (Some(i), _) => ZOOM_STEPS[i.saturating_sub(1)],
        (None, d) if d > 0 => *ZOOM_STEPS.iter().find(|&&s| s > z).unwrap_or(&5.0),
        (None, _) => *ZOOM_STEPS.iter().rev().find(|&&s| s < z).unwrap_or(&0.25),
    }
}

/// What the start page's address begins with; other `data:` addresses are
/// shown as they are.
const START_PAGE: &str = "data:text/html;charset=utf-8,%3C!doctype%20html%3E%3Chtml%3E%3Chead%3E%3Cmeta%20charset=utf-8%3E%3Ctitle%3Ecellsurf%3C/title%3E";

fn is_start_page(url: &str) -> bool {
    url.starts_with(START_PAGE)
}

/// Scheme, host and port of the page a dialog comes from.
fn site(origin: &str) -> String {
    let mut parts = origin.split('/');
    let first = parts.by_ref().take(3).collect::<Vec<_>>();
    first.join("/")
}

/// The start page shown for new tabs.
pub fn start_page(bookmarks: &Bookmarks) -> String {
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    };
    let mut links = String::new();
    for b in bookmarks.items.iter().take(30) {
        let t = if b.title.is_empty() { &b.url } else { &b.title };
        links.push_str(&format!(
            "<li><a href=\"{}\">{}</a></li>",
            esc(&b.url),
            esc(t)
        ));
    }
    if links.is_empty() {
        links = "<li>No bookmarks yet — press <kbd>B</kbd> on a page to add one.</li>".into();
    }
    let html = format!(
        "<!doctype html><html><head><meta charset=utf-8><title>cellsurf</title><style>\
body{{font:16px/1.5 system-ui,sans-serif;margin:0;background:#f4f5f7;color:#222}}\
main{{max-width:760px;margin:0 auto;padding:32px 24px}}h1{{font-size:30px;margin:0 0 4px}}\
.sub{{color:#666;margin:0 0 24px}}kbd{{background:#fff;border:1px solid #bbb;border-radius:4px;padding:0 5px;font:13px monospace}}\
section{{background:#fff;border-radius:10px;padding:14px 20px;margin:14px 0;box-shadow:0 1px 3px #0002}}\
table td{{padding:2px 14px 2px 0}}a{{color:#1a55c4}}</style></head><body><main>\
<h1>🌊 cellsurf</h1><p class=sub>A web browser for your terminal — Sixel / iTerm2 graphics, real mouse support.</p>\
<section><b>Bookmarks</b><ul>{links}</ul></section>\
<section><b>Keys</b> (NORMAL mode)<table>\
<tr><td><kbd>o</kbd> open URL</td><td><kbd>O</kbd>/<kbd>t</kbd> open in new tab</td><td><kbd>f</kbd> follow link hints</td></tr>\
<tr><td><kbd>j</kbd>/<kbd>k</kbd> scroll</td><td><kbd>d</kbd>/<kbd>u</kbd> half page</td><td><kbd>gg</kbd>/<kbd>G</kbd> top/bottom</td></tr>\
<tr><td><kbd>H</kbd>/<kbd>L</kbd> back/forward</td><td><kbd>r</kbd> reload</td><td><kbd>/</kbd> find, <kbd>n</kbd>/<kbd>N</kbd></td></tr>\
<tr><td><kbd>J</kbd>/<kbd>K</kbd> next/prev tab</td><td><kbd>x</kbd> close tab, <kbd>X</kbd> undo</td><td><kbd>+</kbd>/<kbd>-</kbd>/<kbd>0</kbd> zoom</td></tr>\
<tr><td><kbd>i</kbd> insert mode, <kbd>Esc</kbd> leave</td><td><kbd>c</kbd> JS console</td><td><kbd>B</kbd>/<kbd>b</kbd> bookmark/list</td></tr>\
<tr><td><kbd>v</kbd> select text, <kbd>y</kbd> copy it or the URL</td><td><kbd>E</kbd> switch engine</td><td><kbd>?</kbd> help, <kbd>q</kbd> quit</td></tr>\
<tr><td><kbd>P</kbd> private tab</td><td><kbd>:settings</kbd> settings</td><td><kbd>:import</kbd> bookmarks</td></tr>\
</table><p>Mouse: click, wheel, middle-click opens in a new tab, right-click for a menu.</p></section>\
</main></body></html>"
    );
    let mut enc = String::from("data:text/html;charset=utf-8,");
    for b in html.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~!*'();:@&=+$,/?#[]".contains(&b) && b != b'#' {
            enc.push(b as char);
        } else {
            enc.push_str(&format!("%{b:02X}"));
        }
    }
    enc
}

impl Shell {
    pub fn new(
        session: Session,
        engine: Box<dyn Engine>,
        make_engine: Box<dyn FnMut(&str) -> Result<Box<dyn Engine>, String>>,
        opts: ShellOptions,
    ) -> Shell {
        let vp = session.viewport(TOP_ROWS, BOTTOM_ROWS);
        let config = Config::load();
        let colors = config
            .get("colors")
            .and_then(ColorDepth::parse)
            .unwrap_or_else(|| detect_colors(&session));
        let renderer = PageView::new(vp.clone(), colors);
        session.set_graphics_teardown(&renderer.teardown_bytes());
        let bookmarks = Bookmarks::load();
        let default_engine = engine.name().to_string();
        let session = Rc::new(RefCell::new(session));
        let decided = crate::paths::data_dir().join("permissions");
        let mut shell = Shell {
            asker: Rc::new(Asker::new(session.clone(), colors)),
            session,
            engines: Vec::new(),
            make_engine,
            default_engine,
            session_file: None,
            private_mode: opts.private,
            tabs: Vec::new(),
            active: 0,
            closed: Vec::new(),
            renderer,
            colors,
            vp,
            scale_override: opts.scale,
            insert: false,
            selecting: None,
            page_copy: None,
            page_copied: None,
            keys: keys::Keys::default(),
            chord: Vec::new(),
            url_edit: None,
            prompt: None,
            last_find: String::new(),
            hints: None,
            menu: None,
            dialogs: VecDeque::new(),
            decisions: Decisions::load(opts.remember.then_some(decided)),
            remember: opts.remember,
            folder: std::env::current_dir().unwrap_or_else(|_| "/".into()),
            last_notification: None,
            edit_job: None,
            console: Console {
                open: false,
                edit: LineEdit::default(),
                scroll: 0,
                history: Vec::new(),
                history_pos: None,
            },
            help: false,
            watching: watch::Watching::default(),
            passwords: passwords::Passwords::new(opts.passwords),
            message: None,
            bookmarks,
            history: History::load(),
            config,
            homepage: opts.homepage,
            default_zoom: opts.zoom,
            damage: Vec::new(),
            full_redraw: true,
            chrome_dirty: true,
            overlay_dirty: true,
            prev_overlays: Vec::new(),
            chrome_sent: Default::default(),
            tab_regions: Vec::new(),
            new_tab_region: (0, 0),
            nav_regions: Vec::new(),
            url_region: (0, 0),
            pointer: CursorShape::Default,
            mouse: MouseState::default(),
            frame_interval: Duration::from_millis(1000 / opts.fps.clamp(1, 60) as u64),
            last_frame: Instant::now() - Duration::from_secs(1),
            quit: false,
            title_sent: String::new(),
            show_stats: false,
            last_stats: String::new(),
        };
        shell.add_engine(engine);
        let restored = opts.session_dir.is_some_and(|d| shell.open_session(&d));
        match (restored, opts.start_url) {
            (true, None) => shell.switch_tab(shell.active),
            // the address asked for goes after the restored tabs
            (true, Some(url)) => {
                shell.active = shell.tabs.len() - 1;
                shell.chosen(&url);
                shell.open_tab(&url, None, true);
            }
            (false, url) => {
                let url = url.unwrap_or_else(|| shell.home_url());
                shell.chosen(&url);
                shell.open_tab(&url, None, true);
            }
        }
        shell.load_keys(&[]);
        if let Some(n) = opts.notice {
            shell.flash_error(n);
        }
        shell
    }

    fn home_url(&self) -> String {
        if self.homepage.is_empty() || self.homepage == "start" {
            start_page(&self.bookmarks)
        } else {
            self.address(&self.homepage)
        }
    }

    /// The user typed or picked `url`, which is opened next.
    fn chosen(&mut self, url: &str) {
        self.engines.iter_mut().for_each(|e| e.chosen(url));
    }

    /// The engine `name` is to open again a tab of the user's at `url`
    /// (see [`Engine::restored`]).
    fn restored(&mut self, url: &str, name: &str) {
        // (only the native engine holds files back, and Chromium can't be
        // started twice)
        if name == "native" {
            if let Ok(i) = self.engine_index(name) {
                self.engines[i].restored(url);
            }
        }
    }

    /// The address for what the user typed.
    fn address(&self, typed: &str) -> String {
        fixup_url_with(typed, self.config.get("search").unwrap_or("duckduckgo"))
    }

    fn detected_colors(&self) -> ColorDepth {
        detect_colors(&self.session.borrow())
    }

    // ---------------------------------------------------------------- tabs

    fn viewport(&self) -> Viewport {
        let (w, h) = self.vp.viewport_px();
        let scale = self
            .scale_override
            .or_else(|| self.config.num::<f32>("scale"))
            .unwrap_or_else(|| (self.session.borrow().cell_h as f32 / 18.0).clamp(1.0, 3.0));
        Viewport {
            width: w,
            height: h,
            scale,
        }
    }

    fn engine_index(&mut self, name: &str) -> Result<usize, String> {
        if let Some(i) = self.engines.iter().position(|e| e.name() == name) {
            return Ok(i);
        }
        let e = (self.make_engine)(name)?;
        self.add_engine(e);
        Ok(self.engines.len() - 1)
    }

    fn add_engine(&mut self, mut e: Box<dyn Engine>) {
        let asker = self.asker.clone();
        e.set_ask(Rc::new(move |req| asker.ask(req)));
        for (origin, what, allowed) in &self.decisions.items {
            e.set_permission(origin, *what, Some(*allowed));
        }
        self.engines.push(e);
    }

    /// Open what a link or script of the page in tab `i` names.
    fn open_from_page(&mut self, i: usize, url: &str, engine: Option<&str>, focus: bool) {
        let to = guard::address_line(url, 60);
        if !guard::may_open(&self.tabs[i].url, url) {
            self.flash_error(format!("a web page may not open {to}"));
            return;
        }
        let private = self.tabs[i].private;
        if let Some(at) = self.open_tab_as(url, engine, focus, private) {
            self.tabs[at].by_page = true;
            if !focus {
                self.flash(format!("opened in background: {to}"));
            }
        }
    }

    /// The tab in front is private: what is opened from it is too.
    fn private_here(&self) -> bool {
        self.private_mode || self.tabs.get(self.active).is_some_and(|t| t.private)
    }

    /// Open `url` in a new tab like the one in front; returns its index.
    fn open_tab(&mut self, url: &str, engine: Option<&str>, focus: bool) -> Option<usize> {
        self.open_tab_as(url, engine, focus, self.private_here())
    }

    fn open_tab_as(
        &mut self,
        url: &str,
        engine: Option<&str>,
        focus: bool,
        private: bool,
    ) -> Option<usize> {
        let private = private || self.private_mode;
        let engine = engine
            .map(str::to_string)
            .unwrap_or_else(|| self.default_engine.clone());
        let idx = match self.engine_index(&engine) {
            Ok(i) => i,
            Err(e) => {
                self.flash_error(e);
                return None;
            }
        };
        let vp = self.viewport();
        let tab = if private {
            self.engines[idx].create_private_tab(url, vp)
        } else {
            self.engines[idx].create_tab(url, vp)
        };
        match tab {
            Ok(tab) => Some(self.add_tab(tab, url, focus, private)),
            Err(e) => {
                self.flash_error(format!("cannot open tab: {e}"));
                None
            }
        }
    }

    /// Put a new tab to the right of the active one.
    fn add_tab(&mut self, mut tab: Box<dyn Tab>, url: &str, focus: bool, private: bool) -> usize {
        tab.set_zoom(self.default_zoom);
        tab.set_text_cells(self.renderer.text_cells());
        let mut entry = TabEntry::new(tab, url, self.default_zoom);
        entry.private = private;
        let at = if self.tabs.is_empty() {
            0
        } else {
            self.active + 1
        };
        self.tabs.insert(at, entry);
        for (t, _) in self.dialogs.iter_mut() {
            *t += usize::from(*t >= at);
        }
        if focus || self.tabs.len() == 1 {
            self.switch_tab(at);
        } else {
            self.tabs[at].tab.set_active(false);
            self.chrome_dirty = true;
        }
        self.session_changed();
        at
    }

    /// The dialog in front: a tab's dialogs wait until it is shown, so that
    /// no page can ask something over another one.
    fn dialog(&mut self) -> Option<&mut Dialog> {
        let active = self.active;
        let mut all = self.dialogs.iter_mut();
        all.find(|(t, _)| *t == active).map(|(_, d)| d)
    }

    fn asking(&self) -> bool {
        self.dialogs.iter().any(|(t, _)| *t == self.active)
    }

    /// The page in front got a click or a key.
    fn touched(&mut self) {
        self.tab().gesture.note();
    }

    fn switch_tab(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        if self.active < self.tabs.len() && self.active != i {
            self.stop_selecting(true);
            self.tabs[self.active].tab.set_active(false);
        }
        if let Some(d) = self.dialog() {
            d.hidden();
        }
        self.active = i;
        self.wake(i);
        self.session_changed();
        *self.asker.asked.borrow_mut() = self.tabs[i].asked.clone();
        self.tabs[i].tab.set_active(true);
        self.hints = None;
        self.insert = false;
        self.damage
            .push(Rect::new(0, 0, i32::MAX / 2, i32::MAX / 2));
        self.renderer.invalidate_all();
        self.chrome_dirty = true;
        self.overlay_dirty = true;
    }

    fn close_tab(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        let mut entry = self.tabs.remove(i);
        if !entry.private {
            self.closed
                .push((entry.url.clone(), entry.tab.engine_name()));
        }
        self.session_changed();
        entry.tab.close();
        self.forget(std::mem::take(&mut entry.answers));
        drop(entry);
        self.dialogs.retain(|(t, _)| *t != i);
        for d in self.dialogs.iter_mut() {
            if d.0 > i {
                d.0 -= 1;
            }
        }
        if self.tabs.is_empty() {
            self.quit = true;
            return;
        }
        let next = if self.active > i || self.active >= self.tabs.len() {
            self.active.saturating_sub(1)
        } else {
            self.active
        };
        self.active = usize::MAX; // force activation
        self.switch_tab(next.min(self.tabs.len() - 1));
    }

    fn tab(&mut self) -> &mut TabEntry {
        &mut self.tabs[self.active]
    }

    // ------------------------------------------------------------ messages

    fn flash(&mut self, msg: impl Into<String>) {
        self.message = Some((msg.into(), Instant::now(), false));
        self.chrome_dirty = true;
    }

    fn flash_error(&mut self, msg: impl Into<String>) {
        self.message = Some((msg.into(), Instant::now(), true));
        self.chrome_dirty = true;
    }

    // ----------------------------------------------------------- main loop

    pub fn run(mut self) {
        while !self.quit {
            let now = Instant::now();
            let mut timeout = Duration::from_millis(500);
            for e in &self.engines {
                if let Some(t) = e.next_wakeup() {
                    timeout = timeout.min(t.saturating_duration_since(now));
                }
            }
            if self.needs_draw() && !self.session.borrow_mut().behind() {
                timeout = timeout.min(
                    self.frame_interval
                        .saturating_sub(self.last_frame.elapsed()),
                );
            }
            timeout = timeout.min(self.copy_wait().unwrap_or(timeout));
            let mut events = self.asker.take_later();
            if events.is_empty() {
                events = self.session.borrow_mut().poll(Some(timeout));
            }
            let mut last_move: Option<TermMouse> = None;
            for ev in events {
                match ev {
                    // coalesce pointer motion: only the latest position matters
                    SessionEvent::Input(Event::Mouse(m))
                        if matches!(m.kind, TermMouseKind::Motion) =>
                    {
                        last_move = Some(m)
                    }
                    other => {
                        if let Some(m) = last_move.take() {
                            self.on_mouse(m);
                        }
                        self.on_session_event(other);
                    }
                }
            }
            if let Some(m) = last_move {
                self.on_mouse(m);
            }
            let own = self.dialog().is_some_and(|d| !d.is_scripts());
            if let Some(t) = self.tabs.get(self.active) {
                t.asked.borrow_mut().busy = own;
            }
            for e in self.engines.iter_mut() {
                e.pump();
            }
            self.collect_tab_events();
            self.password_answers();
            self.watch_tick();
            if let Some((to_box, one_line, text)) = self.edit_job.take() {
                self.run_editor(to_box, one_line, &text);
            }
            if self.copy_wait().is_some_and(|t| t.is_zero()) {
                self.copy_for_page();
            }
            let drawn = self.asker.take_drawn();
            if !drawn.is_empty() {
                self.prev_overlays.extend(drawn);
                // (a script's dialog writes on the status line too)
                self.chrome_sent = Default::default();
                self.overlay_dirty = true;
                self.chrome_dirty = true;
            }
            if let Some((_, t, _)) = &self.message {
                if t.elapsed() > Duration::from_secs(4) {
                    self.message = None;
                    self.chrome_dirty = true;
                }
            }
            self.save_session(false);
            if self.needs_draw()
                && self.last_frame.elapsed() >= self.frame_interval
                && !self.session.borrow_mut().behind()
            {
                self.draw();
            }
        }
        self.shutdown();
    }

    fn shutdown(mut self) {
        // Give the user their terminal back first; Chromium shutdown can take a moment.
        self.session.borrow_mut().finish();
        self.save_session(true);
        for t in self.tabs.iter_mut() {
            t.tab.close();
        }
        self.tabs.clear();
        for e in self.engines.iter_mut() {
            e.shutdown();
        }
    }

    fn needs_draw(&self) -> bool {
        self.full_redraw || self.chrome_dirty || self.overlay_dirty || !self.damage.is_empty()
    }

    fn on_session_event(&mut self, ev: SessionEvent) {
        match ev {
            SessionEvent::Terminate => self.quit = true,
            SessionEvent::Resized => self.on_resize(),
            SessionEvent::Wake => {}
            SessionEvent::Input(Event::Key(k)) => self.on_key(k),
            SessionEvent::Input(Event::Mouse(m)) => self.on_mouse(m),
            SessionEvent::Input(Event::Paste(p)) => self.on_paste(&p),
            SessionEvent::Input(Event::FocusIn) => {
                self.full_redraw = true;
            }
            SessionEvent::Input(_) => {}
        }
    }

    fn on_resize(&mut self) {
        // Kitty keeps images until told otherwise: remove the old tiles
        let old = self.renderer.teardown_bytes();
        if !old.is_empty() {
            self.session.borrow().write(&old);
        }
        self.vp = self.session.borrow().viewport(TOP_ROWS, BOTTOM_ROWS);
        self.renderer = PageView::new(self.vp.clone(), self.colors);
        self.session
            .borrow()
            .set_graphics_teardown(&self.renderer.teardown_bytes());
        let vp = self.viewport();
        for t in self.tabs.iter_mut() {
            t.tab.resize(vp);
            t.tab.set_text_cells(self.renderer.text_cells());
        }
        self.full_redraw = true;
        self.hints = None;
    }

    // ------------------------------------------------------- tab events

    fn collect_tab_events(&mut self) {
        let mut i = 0;
        while i < self.tabs.len() {
            let mut events = self.tabs[i].tab.poll_events();
            let damage = self.tabs[i].tab.take_damage();
            if i == self.active && !damage.is_empty() {
                self.damage.extend(damage);
            }
            let n = events.len();
            events.retain(|e| *e != TabEvent::CloseRequested);
            // (Chromium decides for its own tabs)
            let t = &mut self.tabs[i];
            let may_close = t.by_page || t.tab.engine_name() != "native";
            let close = events.len() < n && may_close;
            if events.len() < n && !may_close {
                let why = "A page may only close a tab that a page opened.";
                t.log(LogLevel::Warn, why.into());
            }
            for ev in events {
                self.on_tab_event(i, ev);
            }
            if close {
                // back to the tab on the left, which opened this one
                let back = (i == self.active && i > 0).then(|| i - 1);
                self.close_tab(i);
                if let Some(back) = back {
                    self.switch_tab(back);
                }
            } else {
                i += 1;
            }
        }
    }

    fn on_tab_event(&mut self, i: usize, ev: TabEvent) {
        let active = i == self.active;
        match ev {
            TabEvent::UrlChanged(u) => {
                let t = &mut self.tabs[i];
                if site(&t.url) != site(&u) {
                    let answers = std::mem::take(&mut t.answers);
                    self.forget(answers);
                }
                let t = &mut self.tabs[i];
                t.url = u.clone();
                t.find = None;
                let (title, private) = (t.title.clone(), t.private);
                if !private {
                    self.history.record(&u, &title);
                }
                self.session_changed();
                if active {
                    self.stop_selecting(false);
                    self.chrome_dirty = true;
                    self.hints = None;
                }
            }
            TabEvent::TitleChanged(title) => {
                let t = &mut self.tabs[i];
                t.title = title.clone();
                let url = t.url.clone();
                if !t.private {
                    self.history.record(&url, &title);
                }
                self.session_changed();
                self.chrome_dirty = true;
            }
            TabEvent::StatusText(s) => {
                self.tabs[i].hover = s;
                if active {
                    self.chrome_dirty = true;
                }
            }
            TabEvent::Cursor(c) => self.tabs[i].cursor = c,
            TabEvent::LoadingState {
                loading,
                can_go_back,
                can_go_forward,
            } => {
                let t = &mut self.tabs[i];
                t.loading = loading;
                t.can_back = can_go_back;
                t.can_forward = can_go_forward;
                if !loading {
                    t.progress = 1.0;
                }
                if active {
                    self.chrome_dirty = true;
                }
            }
            TabEvent::Progress(p) => {
                self.tabs[i].progress = p;
                if active {
                    self.chrome_dirty = true;
                }
            }
            TabEvent::LoadError { url, code, text } => {
                if active {
                    self.flash_error(format!("{text} ({code}): {url}"));
                }
            }
            TabEvent::Console {
                level,
                message,
                source,
                line,
            } => {
                let src = source.rsplit('/').next().unwrap_or("").to_string();
                let msg = if src.is_empty() {
                    message
                } else {
                    format!("{message}   ({src}:{line})")
                };
                self.tabs[i].log(level, msg);
                if active && self.console.open {
                    self.overlay_dirty = true;
                }
            }
            TabEvent::JsResult { id, result } if self.tabs[i].reader == Some(id) => {
                self.tabs[i].reader = None;
                if active {
                    self.reader_answer(result);
                }
            }
            TabEvent::JsResult { id, result }
                if self.tabs[i].edit.as_ref().is_some_and(|e| e.0 == id) =>
            {
                let what = self.tabs[i].edit.take();
                if let Some((_, what)) = what.filter(|_| active) {
                    self.edit_answer(what, result);
                }
            }
            TabEvent::JsResult { id, result } if self.tabs[i].filling == Some(id) => {
                self.tabs[i].filling = None;
                if active {
                    self.filled(result);
                }
            }
            TabEvent::JsResult { result, .. } => {
                match result {
                    Ok(v) => self.tabs[i].log(LogLevel::Debug, format!("← {v}")),
                    Err(e) => self.tabs[i].log(LogLevel::Error, format!("✖ {e}")),
                }
                if active {
                    self.overlay_dirty = true;
                }
            }
            TabEvent::Dialog(req) => self.on_dialog(i, req),
            TabEvent::DialogGone(id) => {
                self.dialogs.retain(|(t, d)| *t != i || d.req.id != id);
                self.overlay_dirty = true;
                self.chrome_dirty = true;
            }
            TabEvent::Notification {
                origin,
                title,
                body,
            } => self.notify(&origin, &title, &body),
            TabEvent::Notice(text) => {
                self.tabs[i].log(LogLevel::Info, text.clone());
                if active {
                    self.flash(text);
                }
            }
            TabEvent::OpenTab { url, background } => {
                let t = &mut self.tabs[i];
                let engine = t.tab.engine_name();
                if !t.gesture.take() {
                    let msg = format!("Blocked a new tab the user didn't ask for: {url}");
                    t.log(LogLevel::Warn, msg);
                    if active {
                        let to = guard::address_line(&url, 60);
                        self.flash(format!("blocked a pop-up: {to}"));
                    }
                } else {
                    self.open_from_page(i, &url, Some(engine), !background);
                }
            }
            TabEvent::Popup { id, background } => {
                let name = self.tabs[i].tab.engine_name();
                let engine = self.engines.iter_mut().find(|e| e.name() == name);
                if let Some(tab) = engine.and_then(|e| e.take_popup(id)) {
                    let url = tab.url();
                    let private = self.tabs[i].private;
                    let at = self.add_tab(tab, &url, !background, private);
                    self.tabs[at].by_page = true;
                    if background {
                        let to = guard::address_line(&url, 60);
                        self.flash(format!("opened in background: {to}"));
                    }
                }
            }
            TabEvent::EditableFocus(editable) => {
                if active && self.hints.is_none() && self.url_edit.is_none() {
                    if editable != self.insert {
                        self.stop_selecting(false);
                        self.insert = editable;
                        self.chrome_dirty = true;
                    }
                }
            }
            // (engines only send this for what the user did)
            TabEvent::Copy(text) => {
                if active && text.len() <= MAX_COPY {
                    self.page_copy = Some(text);
                }
            }
            TabEvent::FindResult {
                active: a, total, ..
            } => {
                // intermediate updates report ordinal 0: keep the last real one
                let prev = self.tabs[i].find.map(|f| f.0).unwrap_or(0);
                let a = if a == 0 && total > 0 {
                    prev.max(1).min(total)
                } else {
                    a
                };
                self.tabs[i].find = Some((a, total));
                if active {
                    self.chrome_dirty = true;
                }
            }
            TabEvent::HintTargets(targets) => {
                if active {
                    self.show_hints(targets);
                }
            }
            TabEvent::Download(d) => {
                if d.complete {
                    self.flash(format!("downloaded {}", crate::paths::tidy(&d.path)));
                } else if d.canceled {
                    self.flash_error(format!("download canceled: {}", d.url));
                } else if d.total > 0 {
                    self.flash(format!(
                        "downloading {} — {}%",
                        crate::paths::tidy(&d.path),
                        d.received.saturating_mul(100) / d.total.max(1)
                    ));
                }
            }
            TabEvent::CloseRequested => {} // see collect_tab_events
            TabEvent::Crashed(m) => {
                self.tabs[i].log(LogLevel::Error, m.clone());
                if active {
                    self.flash_error(format!("page crashed: {m} — press r to reload"));
                }
            }
        }
    }

    // ---------------------------------------------------------- keyboard

    fn mode_name(&self) -> &'static str {
        if self.asking() {
            "DIALOG"
        } else if self.menu.is_some() {
            "MENU"
        } else if self.hints.is_some() {
            "HINT"
        } else if self.url_edit.is_some() {
            "URL"
        } else if let Some(p) = &self.prompt {
            match p {
                Prompt::Find(_) => "FIND",
                Prompt::Command(_) => "COMMAND",
            }
        } else if self.console.open {
            "CONSOLE"
        } else if self.help {
            "HELP"
        } else if self.insert {
            "INSERT"
        } else if self.selecting.is_some() {
            "SELECT"
        } else {
            "NORMAL"
        }
    }

    fn on_paste(&mut self, text: &str) {
        if let Some(d) = self.dialog() {
            d.paste(text);
            self.overlay_dirty = true;
        } else if let Some(u) = self.url_edit.as_mut() {
            u.edit.insert_str(guard::pasted_address(text));
            self.update_suggestions();
            self.chrome_dirty = true;
        } else if let Some(Prompt::Find(e) | Prompt::Command(e)) = self.prompt.as_mut() {
            e.insert_str(text);
            self.chrome_dirty = true;
        } else if self.console.open {
            self.console.edit.insert_str(text);
            self.overlay_dirty = true;
        } else if !self.tabs.is_empty() {
            self.touched();
            self.tab().tab.insert_text(text);
        }
    }

    fn on_key(&mut self, k: KeyInput) {
        if self.tabs.is_empty() {
            return;
        }
        if k.mods.ctrl && k.key == Key::Char('q') {
            self.quit = true;
            return;
        }
        if self.asking() {
            return self.dialog_key(k);
        }
        if self.menu.is_some() {
            return self.menu_key(k);
        }
        if self.hints.is_some() {
            return self.hint_key(k);
        }
        if self.url_edit.is_some() {
            return self.url_key(k);
        }
        if self.prompt.is_some() {
            return self.prompt_key(k);
        }
        if self.console.open {
            return self.console_key(k);
        }
        if self.help {
            self.help = false;
            self.overlay_dirty = true;
            self.chrome_dirty = true;
            return;
        }
        if self.insert {
            if k.mods.ctrl && k.key == Key::Char('e') {
                self.edit(Edit::Box);
            } else if k.key == Key::Escape {
                self.insert = false;
                self.chrome_dirty = true;
            } else {
                self.touched();
                self.tab().tab.key(&k);
            }
            return;
        }
        if self.selecting.is_some() {
            return self.select_key(k);
        }
        self.normal_key(k);
    }

    /// Device pixels for one notch of the wheel: about 100 CSS pixels, as
    /// in Chromium, but whole rows, which the terminal can move by itself.
    fn notch(&self) -> f32 {
        let row = self.vp.cell_h as f32;
        (100.0 * self.viewport().scale / row).round().max(1.0) * row
    }

    fn wheel(&self, dx: i32, dy: i32) -> MouseKind {
        MouseKind::Wheel {
            dx: dx as f32 * self.notch(),
            dy: dy as f32 * self.notch(),
        }
    }

    fn scroll(&mut self, dx: i32, dy: i32) {
        let (w, h) = self.vp.viewport_px();
        let (x, y) = if self.mouse.in_viewport {
            self.mouse.last_pos
        } else {
            (w as f32 / 2.0, h as f32 / 2.0)
        };
        let ev = MouseInput {
            kind: self.wheel(dx, dy),
            x,
            y,
            mods: Modifiers::NONE,
            click_count: 0,
            buttons: 0,
        };
        self.tab().tab.mouse(&ev);
    }

    fn page_notches(&self, fraction: f32) -> i32 {
        let vp = self.viewport();
        (vp.height as f32 * fraction / self.notch())
            .round()
            .max(1.0) as i32
    }

    /// A key of NORMAL mode that has no command.
    fn unbound_key(&mut self, k: KeyInput) {
        match k.key {
            Key::Char('c') if k.mods.ctrl => {
                if !self.copy_selection() {
                    self.flash("press q or Ctrl-Q to quit")
                }
            }
            Key::Escape => {
                self.tab().tab.stop_find(true);
                self.tabs[self.active].find = None;
                self.message = None;
                self.chrome_dirty = true;
                self.tab().tab.key(&k); // pages close menus with it (no gesture)
            }
            // anything else goes to the page (Enter on a focused link, Tab, ...)
            _ => {
                self.touched();
                self.tab().tab.key(&k)
            }
        }
    }

    /// Scroll by so many pages.
    fn scroll_pages(&mut self, pages: f32) {
        let n = self.page_notches(pages.abs());
        self.scroll(0, if pages < 0.0 { -n } else { n })
    }

    /// Show only the page's article, or the page again.
    fn toggle_reader(&mut self) {
        let t = self.tab();
        t.reader = Some(t.tab.eval_js(READER));
    }

    /// (The page may have made this up. It says nothing about the browser.)
    fn reader_answer(&mut self, answer: Result<String, String>) {
        match answer.as_deref().map(|a| a.trim_matches(['"', '\''])) {
            Ok("open") => self.flash("reader view: once more for the whole page"),
            Ok("closed") => self.flash("the whole page"),
            Ok(_) => self.flash("no article found on this page"),
            Err(_) => {
                self.flash_error("the reader view needs scripts, which are off or failed here")
            }
        }
    }

    fn go_up(&mut self) {
        let url = self.tab().url.clone();
        let trimmed = url.trim_end_matches('/');
        if let Some(pos) = trimmed.rfind('/') {
            if pos > trimmed.find("//").map(|p| p + 1).unwrap_or(0) {
                let up = format!("{}/", &trimmed[..pos]);
                self.chosen(&up);
                self.tab().tab.navigate(&up);
            }
        }
    }

    fn next_tab(&mut self, dir: i32) {
        let n = self.tabs.len() as i32;
        let next = (self.active as i32 + dir).rem_euclid(n) as usize;
        self.switch_tab(next);
    }

    fn zoom(&mut self, dir: i32) {
        let z = find_zoom_step(self.tab().zoom, dir);
        let t = self.tab();
        t.zoom = z;
        t.tab.set_zoom(z);
        self.session_changed();
        self.flash(format!("zoom {}%", (z * 100.0).round()));
    }

    fn find_next(&mut self, forward: bool) {
        if self.last_find.is_empty() {
            return;
        }
        let q = self.last_find.clone();
        self.tab().tab.find(&q, forward, true);
    }

    fn bookmark_page(&mut self) {
        let (url, title) = (self.tab().url.clone(), self.tab().title.clone());
        if url.starts_with("data:") {
            return;
        }
        if self.bookmarks.add(&url, &title) {
            self.flash(format!("bookmarked {}", truncate(&title, 60)));
        } else {
            self.flash("bookmark moved to the top");
        }
    }

    fn show_bookmarks(&mut self) {
        let items: Vec<(String, MenuAction)> = self
            .bookmarks
            .items
            .iter()
            .map(|b| {
                let t = if b.title.is_empty() {
                    b.url.clone()
                } else {
                    format!("{}  —  {}", b.title, b.url)
                };
                (t, MenuAction::Open(b.url.clone()))
            })
            .collect();
        if items.is_empty() {
            self.flash("no bookmarks yet (press B on a page)");
            return;
        }
        self.menu = Some(Menu {
            title: " Bookmarks — Enter open · Shift+Enter new tab · x delete · Esc close ".into(),
            items,
            selected: 0,
            anchor: None,
            list: Some(List::Bookmarks),
            scroll: 0,
        });
        self.overlay_dirty = true;
        self.chrome_dirty = true;
    }

    /// What sites may use: decided for good, then this tab's answers.
    fn show_permissions(&mut self) {
        let word = |allowed| if allowed { "may" } else { "may not" };
        let line = |(o, p, a): &(String, Permission, bool), when| {
            let text = format!("{o}  —  {} {}{when}", word(*a), p.allows());
            (text, MenuAction::Close)
        };
        let here = self.tabs[self.active].answers.iter();
        let always = self.decisions.items.iter().map(|d| line(d, ""));
        let items: Vec<_> = always
            .chain(here.map(|d| line(d, "  (this time)")))
            .collect();
        if items.is_empty() {
            return self.flash("no site has been allowed or refused anything");
        }
        self.menu = Some(Menu {
            title: " What sites may use — x delete, to be asked again · Esc close ".into(),
            items,
            selected: 0,
            anchor: None,
            list: Some(List::Permissions),
            scroll: 0,
        });
        self.overlay_dirty = true;
        self.chrome_dirty = true;
    }

    /// `:block`: what was blocked here; `off` and `on` for this site.
    fn block_command(&mut self, arg: &str) {
        let blocker = cs_block::shared();
        let tab = &self.tabs[self.active];
        let url = cs_block::Url::parse(&tab.url);
        match arg {
            "on" | "off" => {
                let on = arg == "on";
                let remember = self.remember && !tab.private;
                let done = url
                    .map_err(|e| e.to_string())
                    .and_then(|u| blocker.set_site(&u, on, remember));
                match done {
                    Ok(site) => {
                        // (from the server: what Chromium has cached it
                        // gives out without asking the lists)
                        self.tab().tab.reload(true);
                        self.flash(format!("blocking {arg} for {site}"));
                    }
                    Err(why) => self.flash_error(why),
                }
            }
            "update" => {
                blocker.update();
                self.flash("downloading the block lists");
            }
            "" => {
                let url = url.or_else(|_| cs_block::Url::parse("about:blank"));
                if let Ok(url) = url {
                    self.flash(block_status(&blocker.status(&url)));
                }
            }
            _ => self.flash_error("usage: :block [off|on|update]"),
        }
    }

    fn delete_permission(&mut self, i: usize) {
        let always = self.decisions.items.len();
        if let Some((origin, what, _)) = self.decisions.remove(i) {
            self.tell_engines(&origin, what);
        } else if i - always < self.tab().answers.len() {
            let answer = self.tab().answers.remove(i - always);
            self.forget(vec![answer]);
        }
    }

    fn reopen_in_other_engine(&mut self) {
        let current = self.tab().tab.engine_name();
        let other = if current == "cef" { "native" } else { "cef" };
        let url = self.tab().url.clone();
        let before = self.tabs.len();
        self.restored(&url, other);
        self.open_tab(&url, Some(other), true);
        if self.tabs.len() > before {
            self.flash(format!("opened in the {other} engine"));
        }
    }

    fn start_url_edit(&mut self, new_tab: bool, prefill: bool) {
        let mut edit = LineEdit::new(if prefill {
            &self.tabs[self.active].url
        } else {
            ""
        });
        if prefill && edit.value().starts_with("data:") {
            edit = LineEdit::new("");
        }
        edit.select_all = prefill;
        self.url_edit = Some(UrlEdit {
            edit,
            new_tab,
            private: false,
            suggestions: Vec::new(),
            selected: None,
        });
        self.insert = false;
        self.chrome_dirty = true;
        self.overlay_dirty = true;
    }

    fn update_suggestions(&mut self) {
        let Some(u) = self.url_edit.as_mut() else {
            return;
        };
        let q = u.edit.value();
        let mut list: Vec<store::Entry> = Vec::new();
        if !q.trim().is_empty() && !u.edit.select_all {
            let ql = q.to_lowercase();
            for b in &self.bookmarks.items {
                if list.len() >= 4 {
                    break;
                }
                if b.url.to_lowercase().contains(&ql) || b.title.to_lowercase().contains(&ql) {
                    list.push(b.clone());
                }
            }
            for h in self.history.search(&q, 12) {
                if list.len() >= 8 {
                    break;
                }
                if !list.iter().any(|e| e.url == h.url) {
                    list.push(h);
                }
            }
        }
        u.suggestions = list;
        u.selected = None;
        self.overlay_dirty = true;
    }

    fn url_key(&mut self, k: KeyInput) {
        let u = self.url_edit.as_mut().unwrap();
        match u.edit.key(&k) {
            EditResult::Submit => {
                let u = self.url_edit.take().unwrap();
                let target = match u.selected {
                    Some(i) => u.suggestions[i].url.clone(),
                    None if u.private && u.edit.value().trim().is_empty() => self.home_url(),
                    None => self.address(&u.edit.value()),
                };
                self.chosen(&target);
                if u.private {
                    self.open_tab_as(&target, None, true, true);
                } else if u.new_tab {
                    self.open_tab(&target, None, true);
                } else {
                    self.tab().url = target.clone();
                    self.tab().tab.navigate(&target);
                }
                self.overlay_dirty = true;
            }
            EditResult::Cancel => {
                self.url_edit = None;
                self.overlay_dirty = true;
            }
            EditResult::Edited => self.update_suggestions(),
            EditResult::Unhandled => {
                let n = u.suggestions.len();
                if n > 0 {
                    match k.key {
                        Key::Down | Key::Tab => {
                            u.selected = Some(u.selected.map_or(0, |s| (s + 1) % n))
                        }
                        Key::Up | Key::BackTab => {
                            u.selected = Some(u.selected.map_or(n - 1, |s| (s + n - 1) % n))
                        }
                        _ => {}
                    }
                    self.overlay_dirty = true;
                }
            }
        }
        self.chrome_dirty = true;
    }

    fn prompt_key(&mut self, k: KeyInput) {
        let Some(p) = self.prompt.as_mut() else {
            return;
        };
        let (edit, is_find) = match p {
            Prompt::Find(e) => (e, true),
            Prompt::Command(e) => (e, false),
        };
        match edit.key(&k) {
            EditResult::Submit => {
                let v = edit.value();
                self.prompt = None;
                if is_find {
                    if !v.is_empty() {
                        self.last_find = v;
                    }
                } else {
                    self.run_command(&v);
                }
            }
            EditResult::Cancel => {
                self.prompt = None;
                if is_find {
                    self.tab().tab.stop_find(true);
                    self.tabs[self.active].find = None;
                }
            }
            EditResult::Edited if is_find => {
                let q = edit.value();
                if q.is_empty() {
                    self.tab().tab.stop_find(true);
                    self.tabs[self.active].find = None;
                } else {
                    self.last_find = q.clone();
                    self.tab().tab.find(&q, true, false);
                }
            }
            _ => {}
        }
        self.chrome_dirty = true;
    }

    fn run_command(&mut self, cmd: &str) {
        let cmd = cmd.trim();
        let (name, arg) = cmd
            .split_once(' ')
            .map(|(a, b)| (a, b.trim()))
            .unwrap_or((cmd, ""));
        match name {
            "q" | "quit" | "qa" | "wq" => self.quit = true,
            "down" => self.scroll(0, 1),
            "up" => self.scroll(0, -1),
            "left" => self.scroll(-1, 0),
            "right" => self.scroll(1, 0),
            "half-down" => self.scroll_pages(0.5),
            "half-up" => self.scroll_pages(-0.5),
            "page-down" => self.scroll_pages(0.85),
            "page-up" => self.scroll_pages(-0.85),
            "top" => self.tab().tab.scroll_to_edge(false),
            "bottom" => self.tab().tab.scroll_to_edge(true),
            "back" => self.tab().tab.go_back(),
            "forward" => self.tab().tab.go_forward(),
            "reload" => self.tab().tab.reload(false),
            "hard-reload" => self.tab().tab.reload(true),
            "home" => {
                let h = self.home_url();
                self.chosen(&h);
                self.tab().tab.navigate(&h);
            }
            "parent" => self.go_up(),
            "reader" => self.toggle_reader(),
            "edit" => self.edit(Edit::Page),
            "edit-code" => self.edit(Edit::Code),
            "edit-box" => self.edit(Edit::Box),
            "password" => self.ask_for_logins(),
            "hint" => self.start_hints(false),
            "hint-tab" => self.start_hints(true),
            "next-tab" => self.next_tab(1),
            "previous-tab" => self.next_tab(-1),
            "tab" => match arg.parse::<usize>() {
                Ok(n @ 1..) => self.switch_tab((n - 1).min(self.tabs.len() - 1)),
                _ => self.flash_error("usage: :tab N"),
            },
            "new-tab" => self.start_url_edit(true, false),
            "new-private-tab" => {
                self.start_url_edit(true, false);
                if let Some(u) = self.url_edit.as_mut() {
                    u.private = true;
                }
                self.flash("private tab: type an address, or Enter for the start page");
            }
            "reopen" => {
                if let Some((url, engine)) = self.closed.pop() {
                    self.restored(&url, engine);
                    self.open_tab_as(&url, Some(engine), true, false);
                }
            }
            "find" => {
                self.prompt = Some(Prompt::Find(LineEdit::new("")));
                self.chrome_dirty = true;
            }
            "find-next" => self.find_next(true),
            "find-previous" => self.find_next(false),
            "command" => {
                self.prompt = Some(Prompt::Command(LineEdit::new("")));
                self.chrome_dirty = true;
            }
            "zoom-in" => self.zoom(1),
            "zoom-out" => self.zoom(-1),
            "zoom-reset" => self.zoom(0),
            "console" => {
                self.console.open = true;
                self.console.scroll = 0;
                self.overlay_dirty = true;
                self.chrome_dirty = true;
            }
            "copy" => {
                if !self.copy_selection() {
                    let url = self.tab().url.clone();
                    self.copy(&url);
                }
            }
            "select" => self.start_selecting(),
            "insert" => {
                self.insert = true;
                self.chrome_dirty = true;
            }
            "bookmark" => self.bookmark_page(),
            "other-engine" => self.reopen_in_other_engine(),
            "watch" => self.watch_command(arg),
            "unwatch" => self.unwatch_command(),
            "watches" => self.show_watches(),
            "keys" => self.show_keys(),
            "bind" => self.bind_command(arg),
            "o" | "open" if arg.is_empty() => self.start_url_edit(false, true),
            "o" | "open" => {
                let u = self.address(arg);
                self.chosen(&u);
                self.tab().tab.navigate(&u)
            }
            "t" | "tabopen" | "tabnew" | "private" | "normal" => {
                let u = if arg.is_empty() {
                    self.home_url()
                } else {
                    self.address(arg)
                };
                self.chosen(&u);
                match name {
                    "private" => self.open_tab_as(&u, None, true, true),
                    "normal" => self.open_tab_as(&u, None, true, false),
                    _ => self.open_tab(&u, None, true),
                };
            }
            "settings" => self.show_settings(0),
            "set" => self.set_command(arg),
            "restore" => self.restore_previous(),
            "import" => self.import_bookmarks(arg),
            "tabclose" | "close" => self.close_tab(self.active),
            "engine" => {
                let url = self.tab().url.clone();
                let e = if arg.is_empty() { "native" } else { arg };
                self.restored(&url, e);
                self.open_tab(&url, Some(e), true);
            }
            "zoom" => {
                if let Ok(z) = arg.trim_end_matches('%').parse::<f32>() {
                    let z = zoom_factor(z);
                    let t = self.tab();
                    t.zoom = z;
                    t.tab.set_zoom(z);
                    self.session_changed();
                }
            }
            "protocol" => match cs_term::probe::Protocol::parse(arg) {
                Some(p) => {
                    self.session.borrow_mut().set_protocol(p);
                    self.on_resize();
                    self.flash(format!("graphics protocol: {}", p.name()));
                }
                None => self.flash_error("usage: :protocol kitty|sixel|iterm2|blocks"),
            },
            "bookmarks" | "bm" => self.show_bookmarks(),
            "permissions" => self.show_permissions(),
            "block" => self.block_command(arg),
            "stats" => {
                self.show_stats = !self.show_stats;
                self.chrome_dirty = true;
            }
            "help" | "h" => {
                self.help = true;
                self.overlay_dirty = true;
                self.chrome_dirty = true;
            }
            "js" => {
                if !arg.is_empty() {
                    self.tab().tab.eval_js(arg);
                    self.console.open = true;
                    self.overlay_dirty = true;
                }
            }
            "" => {}
            other => self.flash_error(format!("unknown command :{other}")),
        }
    }

    fn console_key(&mut self, k: KeyInput) {
        match k.key {
            Key::PageUp => {
                self.console.scroll += 5;
                self.overlay_dirty = true;
                return;
            }
            Key::PageDown => {
                self.console.scroll = self.console.scroll.saturating_sub(5);
                self.overlay_dirty = true;
                return;
            }
            Key::Up | Key::Down if !self.console.history.is_empty() => {
                let n = self.console.history.len();
                let pos = match (self.console.history_pos, k.key) {
                    (None, Key::Up) => Some(n - 1),
                    (Some(p), Key::Up) => Some(p.saturating_sub(1)),
                    (Some(p), Key::Down) if p + 1 < n => Some(p + 1),
                    _ => None,
                };
                self.console.history_pos = pos;
                let v = pos
                    .map(|p| self.console.history[p].clone())
                    .unwrap_or_default();
                self.console.edit.set(&v);
                self.overlay_dirty = true;
                return;
            }
            _ => {}
        }
        match self.console.edit.key(&k) {
            EditResult::Submit => {
                let code = self.console.edit.value();
                if !code.trim().is_empty() {
                    self.console.history.push(code.clone());
                    self.console.history_pos = None;
                    self.tab().log(LogLevel::Info, format!("› {code}"));
                    self.tab().tab.eval_js(&code);
                }
                self.console.edit.set("");
                self.console.scroll = 0;
            }
            EditResult::Cancel => {
                self.console.open = false;
                self.chrome_dirty = true;
            }
            _ => {}
        }
        self.overlay_dirty = true;
    }

    fn on_dialog(&mut self, i: usize, req: DialogRequest) {
        let waiting = self.dialogs.iter().filter(|(t, _)| *t == i).count();
        let from = site(&req.origin);
        let t = &mut self.tabs[i];
        let mut again = false;
        match &req.kind {
            DialogKind::Alert | DialogKind::Confirm | DialogKind::Prompt { .. } => {
                let mut asked = t.asked.borrow_mut();
                if asked.muted.as_ref() == Some(&from) {
                    return t.tab.respond_dialog(req.id, DialogResponse::Cancel);
                }
                asked.count += 1;
                again = asked.count > 1;
            }
            DialogKind::Permission(wants) => {
                let answers = |p: &Permission| {
                    let mut here = t.answers.iter();
                    let here = here.find(|(o, q, _)| *o == from && q == p).map(|a| a.2);
                    // (a private tab asks again for what was allowed)
                    let kept = self.decisions.get(&from, *p);
                    kept.filter(|allowed| !(t.private && *allowed)).or(here)
                };
                let answers: Vec<_> = wants.iter().map(answers).collect();
                let refused = answers.contains(&Some(false));
                if refused || !answers.contains(&None) {
                    let r = self.permission(wants, !refused);
                    return self.tabs[i].tab.respond_dialog(req.id, r);
                }
            }
            _ => {}
        }
        if waiting >= guard::MAX_DIALOGS {
            return t.tab.respond_dialog(req.id, DialogResponse::Cancel);
        }
        let d = Dialog::new(req, &t.url, again, &self.folder);
        if i != self.active {
            self.flash(format!("tab {} ({from}) is asking something", i + 1));
        }
        self.dialogs.push_back((i, d));
        self.overlay_dirty = true;
        self.chrome_dirty = true;
    }

    /// The answer to a request for `wants`.
    fn permission(&mut self, wants: &[Permission], allowed: bool) -> DialogResponse {
        if !allowed {
            return DialogResponse::Cancel;
        }
        if wants.contains(&Permission::Location) && self.config.location().is_none() {
            self.flash("cellsurf doesn't know where you are: to tell sites, put `location = 52.5, 13.4` in ~/.cellsurf/config");
        }
        DialogResponse::Accept(None)
    }

    fn dialog_key(&mut self, k: KeyInput) {
        if let Some(o) = self.dialog().map(|d| d.key(&k)) {
            self.dialog_outcome(o);
        }
    }

    fn dialog_outcome(&mut self, o: Outcome) {
        match o {
            Outcome::Stay => {}
            Outcome::Answer { response, always } => self.finish_dialog(response, always),
            Outcome::Mute => self.mute_dialogs(),
        }
        self.overlay_dirty = true;
    }

    /// Refuse this dialog and all others of its site's scripts in this tab.
    fn mute_dialogs(&mut self) {
        let Some(from) = self.dialog().map(|d| site(&d.req.origin)) else {
            return;
        };
        while self
            .dialog()
            .is_some_and(|d| d.is_scripts() && site(&d.req.origin) == from)
        {
            self.finish_dialog(DialogResponse::Cancel, false);
        }
        self.tab().asked.borrow_mut().muted = Some(from);
    }

    fn finish_dialog(&mut self, mut response: DialogResponse, always: bool) {
        let front = self.dialogs.iter().position(|(t, _)| *t == self.active);
        if let Some((tab, d)) = front.and_then(|i| self.dialogs.remove(i)) {
            if let DialogKind::Permission(wants) = &d.req.kind {
                let allowed = response != DialogResponse::Cancel;
                let from = site(&d.req.origin);
                for &p in wants {
                    if always && !self.tabs[tab].private {
                        self.decisions.set(&from, p, allowed);
                        self.tell_engines(&from, p);
                    } else {
                        self.tabs[tab].answers.push((from.clone(), p, allowed));
                    }
                }
                response = self.permission(wants, allowed);
            }
            if let DialogResponse::Files(files) = &response {
                if let Some(dir) = files.first().and_then(|f| f.parent()) {
                    self.folder = dir.to_path_buf();
                }
            }
            if let Some(t) = self.tabs.get_mut(tab) {
                t.tab.respond_dialog(d.req.id, response);
            }
        }
        self.overlay_dirty = true;
        self.chrome_dirty = true;
    }

    /// Engines remember what a site may use: tell them what holds from now.
    fn tell_engines(&mut self, origin: &str, what: Permission) {
        let decided = self.decisions.get(origin, what);
        for e in &mut self.engines {
            e.set_permission(origin, what, decided);
        }
    }

    /// Answers "for this time" of a tab that no longer hold.
    fn forget(&mut self, answers: Vec<(String, Permission, bool)>) {
        for a in answers {
            if !self.tabs.iter().any(|t| t.answers.contains(&a)) {
                self.tell_engines(&a.0, a.1);
            }
        }
    }

    /// Show a site's notification, here and on the desktop if the terminal
    /// can pass it on.
    fn notify(&mut self, origin: &str, title: &str, body: &str) {
        let now = Instant::now();
        let last = self.last_notification;
        if last.is_some_and(|t| now - t < guard::NOTIFICATION_EVERY) {
            return;
        }
        self.last_notification = Some(now);
        let text = guard::notification(origin, title, body);
        let osc = format!("\x1b]9;{text}\x1b\\");
        self.session.borrow().write(osc.as_bytes());
        self.flash(text);
    }

    fn menu_key(&mut self, k: KeyInput) {
        let Some(m) = self.menu.as_mut() else { return };
        let n = m.items.len();
        match k.key {
            Key::Escape | Key::Char('q') => self.menu = None,
            Key::Down | Key::Char('j') | Key::Tab => m.selected = (m.selected + 1) % n.max(1),
            Key::Up | Key::Char('k') | Key::BackTab => m.selected = (m.selected + n - 1) % n.max(1),
            Key::Home => m.selected = 0,
            Key::End => m.selected = n.saturating_sub(1),
            Key::Char('x') | Key::Delete if m.list.is_some() => {
                let i = m.selected;
                let action = MenuAction::Delete(i);
                self.menu_action(action);
                return;
            }
            Key::Enter => {
                let mut action = m.items[m.selected].1.clone();
                if k.mods.shift || k.mods.alt {
                    if let MenuAction::Open(u) = action {
                        action = MenuAction::OpenNewTab(u);
                    }
                }
                self.menu = None;
                self.menu_action(action);
            }
            _ => {}
        }
        self.overlay_dirty = true;
        self.chrome_dirty = true;
    }

    fn menu_action(&mut self, a: MenuAction) {
        match a {
            MenuAction::Back => self.tab().tab.go_back(),
            MenuAction::Forward => self.tab().tab.go_forward(),
            MenuAction::Reload => self.tab().tab.reload(false),
            MenuAction::OpenNewTab(u) => {
                self.chosen(&u);
                self.open_tab(&u, None, true);
            }
            MenuAction::OpenLink(u) => self.open_from_page(self.active, &u, None, true),
            MenuAction::OpenPrivate(u) => {
                if guard::may_open(&self.tabs[self.active].url, &u) {
                    self.open_tab_as(&u, None, true, true);
                }
            }
            MenuAction::Setting(i) => self.change_setting(i),
            MenuAction::Open(u) => {
                self.chosen(&u);
                self.tab().tab.navigate(&u)
            }
            MenuAction::CopyText(t) => self.copy(&t),
            MenuAction::BookmarkPage => self.bookmark_page(),
            MenuAction::Reader => self.toggle_reader(),
            MenuAction::Login(i) => self.pick_login(i),
            MenuAction::OtherEngine => self.reopen_in_other_engine(),
            MenuAction::ViewSource => {
                let u = format!("view-source:{}", self.tab().url);
                self.open_tab(&u, None, true);
            }
            MenuAction::Watch(i) => self.show_changes(i),
            MenuAction::Delete(i) => {
                match self.menu.take().and_then(|m| m.list) {
                    Some(List::Permissions) => {
                        self.delete_permission(i);
                        self.show_permissions();
                    }
                    Some(List::Watches) => {
                        self.delete_watch(i);
                        self.show_watches();
                    }
                    _ => {
                        self.bookmarks.remove(i);
                        self.show_bookmarks();
                    }
                }
                if let Some(m) = self.menu.as_mut() {
                    m.selected = i.min(m.items.len().saturating_sub(1));
                }
            }
            MenuAction::Close => {}
        }
        self.overlay_dirty = true;
        self.chrome_dirty = true;
    }

    fn context_menu(&mut self, col: u32, row: u32) {
        let t = &self.tabs[self.active];
        let mut items = Vec::new();
        if let Some(link) = t.hover.clone().filter(|h| h.contains("://")) {
            items.push((
                "Open link in new tab".to_string(),
                MenuAction::OpenLink(link.clone()),
            ));
            items.push((
                "Open link in private tab".to_string(),
                MenuAction::OpenPrivate(link.clone()),
            ));
            items.push(("Copy link address".to_string(), MenuAction::CopyText(link)));
        }
        let selected = t.tab.selected_text();
        if !selected.is_empty() {
            items.push((
                "Copy selected text".to_string(),
                MenuAction::CopyText(selected),
            ));
        }
        items.push((
            format!("{}Back", if t.can_back { "" } else { "  " }),
            MenuAction::Back,
        ));
        items.push((
            format!("{}Forward", if t.can_forward { "" } else { "  " }),
            MenuAction::Forward,
        ));
        items.push(("Reload".into(), MenuAction::Reload));
        items.push((
            "Copy page address".into(),
            MenuAction::CopyText(t.url.clone()),
        ));
        items.push(("Bookmark this page".into(), MenuAction::BookmarkPage));
        items.push(("Reader view on or off".into(), MenuAction::Reader));
        items.push(("View page source".into(), MenuAction::ViewSource));
        let other = if t.tab.engine_name() == "cef" {
            "native"
        } else {
            "Chromium"
        };
        items.push((format!("Open in {other} engine"), MenuAction::OtherEngine));
        items.push(("Close menu".into(), MenuAction::Close));
        self.menu = Some(Menu {
            title: String::new(),
            items,
            selected: 0,
            anchor: Some((col, row)),
            list: None,
            scroll: 0,
        });
        self.overlay_dirty = true;
        self.chrome_dirty = true;
    }

    // ------------------------------------------------------------- hints

    fn start_hints(&mut self, new_tab: bool) {
        self.hints = Some(HintState {
            targets: Vec::new(),
            typed: String::new(),
            new_tab,
            waiting: true,
        });
        self.tab().tab.request_hints();
        self.chrome_dirty = true;
    }

    fn show_hints(&mut self, targets: Vec<HintTarget>) {
        let Some(h) = self.hints.as_mut() else { return };
        if targets.is_empty() {
            self.hints = None;
            self.flash("no clickable elements in view");
            return;
        }
        let labels = hints::labels(targets.len());
        h.targets = labels.into_iter().zip(targets).collect();
        h.waiting = false;
        self.overlay_dirty = true;
        self.chrome_dirty = true;
    }

    fn hint_key(&mut self, k: KeyInput) {
        let Some(h) = self.hints.as_mut() else { return };
        match k.key {
            Key::Escape => self.hints = None,
            Key::Backspace => {
                h.typed.pop();
            }
            Key::Char(c) if !k.mods.ctrl && !k.mods.alt => {
                h.typed.push(c.to_ascii_lowercase());
                let matches: Vec<usize> = h
                    .targets
                    .iter()
                    .enumerate()
                    .filter(|(_, (l, _))| l.starts_with(&h.typed))
                    .map(|(i, _)| i)
                    .collect();
                if matches.is_empty() {
                    h.typed.pop();
                } else if matches.len() == 1 && h.targets[matches[0]].0 == h.typed {
                    let (_, target) = h.targets[matches[0]].clone();
                    let new_tab = h.new_tab;
                    self.hints = None;
                    self.activate_hint(target, new_tab);
                }
            }
            _ => {}
        }
        self.overlay_dirty = true;
        self.chrome_dirty = true;
    }

    fn activate_hint(&mut self, t: HintTarget, new_tab: bool) {
        if new_tab {
            if let Some(url) = t.url.clone() {
                self.open_from_page(self.active, &url, None, false);
                return;
            }
        }
        let c = t.rect.center();
        let (x, y) = (c.x as f32 + 0.5, c.y as f32 + 0.5);
        let base = MouseInput {
            kind: MouseKind::Move,
            x,
            y,
            mods: Modifiers::NONE,
            click_count: 1,
            buttons: 0,
        };
        self.touched();
        let tab = &mut self.tabs[self.active].tab;
        tab.mouse(&base);
        tab.mouse(&MouseInput {
            kind: MouseKind::Down(MouseButton::Left),
            buttons: 1,
            ..base
        });
        tab.mouse(&MouseInput {
            kind: MouseKind::Up(MouseButton::Left),
            ..base
        });
        if t.kind == HintKind::Input {
            self.insert = true;
            self.chrome_dirty = true;
        }
    }

    // ------------------------------------------------------------- mouse

    fn current_overlays(&mut self) -> Vec<Overlay> {
        let mut v = Vec::new();
        let cols = self.session.borrow().cols;
        let top = self.vp.origin_row;
        let vrows = self.vp.rows;
        // URL suggestions dropdown
        if let Some(u) = self.url_edit.as_ref() {
            if !u.suggestions.is_empty() {
                let (c0, c1) = self.url_region;
                let w = (c1.saturating_sub(c0)).max(20).min(cols);
                let lines = u
                    .suggestions
                    .iter()
                    .enumerate()
                    .map(|(i, e)| {
                        let st = if u.selected == Some(i) {
                            theme::MENU_SEL
                        } else {
                            theme::MENU
                        };
                        let dim = if u.selected == Some(i) {
                            theme::MENU_SEL
                        } else {
                            theme::MENU_DIM
                        };
                        Line {
                            spans: vec![
                                (format!(" {} ", e.title), st),
                                (format!(" {}", e.url), dim),
                            ],
                            fill: st,
                            hit: Hit::Suggestion(i),
                        }
                    })
                    .collect::<Vec<_>>();
                v.push(Overlay {
                    rect: CellRect {
                        col: c0,
                        row: top,
                        w,
                        h: lines.len() as u32,
                    },
                    lines,
                });
            }
        }
        // hint labels
        if let Some(h) = self.hints.as_ref() {
            for (label, t) in &h.targets {
                if !label.starts_with(&h.typed) {
                    continue;
                }
                let (col, row) = self
                    .vp
                    .px_to_cell(t.rect.x.max(0) as f32, t.rect.y.max(0) as f32);
                if row >= top + vrows {
                    continue;
                }
                let w = label.len() as u32;
                let col = col.min(cols.saturating_sub(w));
                let typed = &label[..h.typed.len()];
                let rest = &label[h.typed.len()..];
                v.push(Overlay {
                    rect: CellRect { col, row, w, h: 1 },
                    lines: vec![Line {
                        spans: vec![
                            (typed.to_uppercase(), theme::HINT_TYPED),
                            (rest.to_uppercase(), theme::HINT),
                        ],
                        fill: theme::HINT,
                        hit: Hit::None,
                    }],
                });
            }
        }
        // console
        if self.console.open && !self.tabs.is_empty() {
            let h = (vrows / 2).clamp(4, 16);
            let row0 = top + vrows - h;
            let log_rows = (h - 2) as usize;
            let t = &self.tabs[self.active];
            let n = t.console.len();
            let end = n.saturating_sub(self.console.scroll.min(n));
            let start = end.saturating_sub(log_rows);
            let mut lines = vec![Line::plain(
                format!(" JavaScript console — {} — Enter run · ↑↓ history · PgUp/PgDn scroll · Esc close", t.tab.engine_name()),
                theme::MENU_TITLE,
            )];
            for i in start..end {
                let (lvl, msg) = &t.console[i];
                let st = match lvl {
                    LogLevel::Error => theme::CONSOLE_ERR,
                    LogLevel::Warn => theme::CONSOLE_WARN,
                    LogLevel::Debug => theme::CONSOLE_RES,
                    LogLevel::Info => theme::CONSOLE,
                };
                lines.push(Line::plain(format!(" {msg}"), st));
            }
            while lines.len() < h as usize - 1 {
                lines.push(Line::plain("", theme::CONSOLE));
            }
            let (txt, cur) = self.console.edit.view(cols.saturating_sub(4) as usize);
            lines.push(caret_line("› ", &txt, cur, theme::CONSOLE_IN));
            v.push(Overlay {
                rect: CellRect {
                    col: 0,
                    row: row0,
                    w: cols,
                    h,
                },
                lines,
            });
        }
        // menu
        if let Some(m) = self.menu.as_mut() {
            let maxw = cols.saturating_sub(4).max(10);
            let content_w = m
                .items
                .iter()
                .map(|(s, _)| str_width(s) as u32 + 4)
                .max()
                .unwrap_or(10)
                .max(str_width(&m.title) as u32 + 2);
            let w = content_w.clamp(20, maxw);
            let max_items = vrows.saturating_sub(3).max(3) as usize;
            if m.selected < m.scroll {
                m.scroll = m.selected;
            }
            if m.selected >= m.scroll + max_items {
                m.scroll = m.selected + 1 - max_items;
            }
            let shown = m.items.len().min(max_items);
            let h = shown as u32 + if m.title.is_empty() { 0 } else { 1 };
            let (col, row) = match m.anchor {
                Some((c, r)) => (
                    c.min(cols.saturating_sub(w)),
                    r.min((top + vrows).saturating_sub(h)).max(top),
                ),
                None => (
                    (cols.saturating_sub(w)) / 2,
                    top + (vrows.saturating_sub(h)) / 2,
                ),
            };
            let mut lines = Vec::new();
            if !m.title.is_empty() {
                lines.push(Line::plain(m.title.clone(), theme::MENU_TITLE).with_hit(Hit::Close));
            }
            for i in m.scroll..m.scroll + shown {
                let st = if i == m.selected {
                    theme::MENU_SEL
                } else {
                    theme::MENU
                };
                lines.push(
                    Line::plain(format!("  {}", m.items[i].0), st).with_hit(Hit::MenuItem(i)),
                );
            }
            v.push(Overlay {
                rect: CellRect { col, row, w, h },
                lines,
            });
        }
        // help
        if self.help {
            let help = HELP_TEXT;
            let w = help.lines().map(str_width).max().unwrap_or(40) as u32 + 4;
            let w = w.min(cols);
            let h = (help.lines().count() as u32 + 2).min(vrows);
            let col = (cols.saturating_sub(w)) / 2;
            let row = top + (vrows.saturating_sub(h)) / 2;
            let mut lines =
                vec![
                    Line::plain(" cellsurf keys — press any key to close", theme::MENU_TITLE)
                        .with_hit(Hit::Close),
                ];
            for l in help.lines() {
                lines.push(Line::plain(format!("  {l}"), theme::MENU).with_hit(Hit::Close));
            }
            lines.push(Line::plain("", theme::MENU).with_hit(Hit::Close));
            v.push(Overlay {
                rect: CellRect { col, row, w, h },
                lines,
            });
        }
        // dialog (topmost)
        let area = Area {
            cols,
            top,
            rows: vrows,
        };
        v.extend(self.dialog().map(|d| d.view(area)));
        v
    }

    fn on_mouse(&mut self, m: TermMouse) {
        if self.tabs.is_empty() {
            return;
        }
        let (col, row, vx, vy) = self.session.borrow().mouse_position(&m, &self.vp);
        let (vx, vy) = self.renderer.mouse(vx, vy);
        let in_viewport = m.kind != TermMouseKind::Leave
            && row >= self.vp.origin_row
            && row < self.vp.origin_row + self.vp.rows;
        let bit = |b: TermButton| match b {
            TermButton::Left => 1u8,
            TermButton::Middle => 2,
            TermButton::Right => 4,
            _ => 0,
        };
        // the page gets the release of every button it saw pressed, and no
        // other (a menu may have closed under the press)
        if let TermMouseKind::Release(b) = m.kind {
            if self.mouse.buttons & bit(b) == 0 {
                return;
            }
        }
        // a drag that began on the page stays with it, wherever it goes
        let captured = self.mouse.buttons != 0
            && matches!(m.kind, TermMouseKind::Drag(_) | TermMouseKind::Release(_));
        // overlays get first dibs on presses/wheel
        if !matches!(
            m.kind,
            TermMouseKind::Motion
                | TermMouseKind::Drag(_)
                | TermMouseKind::Release(_)
                | TermMouseKind::Leave
        ) {
            let overlays = self.current_overlays();
            let hit = overlays.iter().rev().find_map(|o| o.hit(col, row).cloned());
            let asking = self.asking();
            let modal = asking || self.menu.is_some() || self.help;
            if let Some(hit) = hit {
                if let TermMouseKind::Press(TermButton::Left) = m.kind {
                    if let Some(d) = self.dialog() {
                        d.at_column(col);
                    }
                    self.overlay_click(hit, m.mods);
                } else if let TermMouseKind::Wheel { dy, .. } = m.kind {
                    if let Some(d) = self.dialog() {
                        d.wheel(dy);
                        self.overlay_dirty = true;
                    } else if self.console.open {
                        self.console.scroll = if dy < 0 {
                            self.console.scroll + 3
                        } else {
                            self.console.scroll.saturating_sub(3)
                        };
                        self.overlay_dirty = true;
                    } else if let Some(menu) = self.menu.as_mut() {
                        let n = menu.items.len();
                        menu.selected = ((menu.selected as i32 + dy).rem_euclid(n as i32)) as usize;
                        self.overlay_dirty = true;
                    }
                }
                return;
            }
            if modal {
                // click outside a modal closes menus/help (dialogs stay,
                // but other tabs can be reached)
                if let TermMouseKind::Press(b) = m.kind {
                    if !asking {
                        self.menu = None;
                        self.help = false;
                        self.overlay_dirty = true;
                        self.chrome_dirty = true;
                    } else if row == 0 {
                        self.chrome_click(col, row, b);
                    }
                }
                return;
            }
        }
        if !in_viewport && !captured {
            self.mouse_leave();
            if let TermMouseKind::Press(b) = m.kind {
                self.chrome_click(col, row, b);
            }
            return;
        }
        if self.url_edit.is_some() && matches!(m.kind, TermMouseKind::Press(_)) {
            self.url_edit = None;
            self.overlay_dirty = true;
            self.chrome_dirty = true;
        }
        if matches!(m.kind, TermMouseKind::Press(_)) {
            self.stop_selecting(false);
        }
        if self.hints.is_some() && matches!(m.kind, TermMouseKind::Press(_)) {
            self.hints = None;
            self.overlay_dirty = true;
        }
        self.mouse.in_viewport = true;
        self.mouse.last_pos = (vx, vy);
        let kind = match m.kind {
            TermMouseKind::Press(TermButton::Back) => {
                self.tab().tab.go_back();
                return;
            }
            TermMouseKind::Press(TermButton::Forward) => {
                self.tab().tab.go_forward();
                return;
            }
            TermMouseKind::Press(TermButton::Right) if !m.mods.shift => {
                self.context_menu(col, row);
                return;
            }
            TermMouseKind::Press(b) => {
                let now = Instant::now();
                self.mouse.click_count = match self.mouse.last_press {
                    Some((t, x, y, lb))
                        if lb == b
                            && now - t < Duration::from_millis(450)
                            && (x - vx).abs() < 6.0
                            && (y - vy).abs() < 6.0 =>
                    {
                        (self.mouse.click_count % 3) + 1
                    }
                    _ => 1,
                };
                self.mouse.last_press = Some((now, vx, vy, b));
                self.mouse.buttons |= bit(b);
                MouseKind::Down(map_button(b))
            }
            TermMouseKind::Release(b) => {
                self.mouse.buttons &= !bit(b);
                MouseKind::Up(map_button(b))
            }
            TermMouseKind::Motion | TermMouseKind::Drag(_) => MouseKind::Move,
            TermMouseKind::Leave => return, // not in the viewport
            TermMouseKind::Wheel { dx, dy } => self.wheel(dx, dy),
        };
        let ev = MouseInput {
            kind,
            x: vx,
            y: vy,
            mods: m.mods,
            click_count: self.mouse.click_count.max(1),
            buttons: self.mouse.buttons,
        };
        if matches!(ev.kind, MouseKind::Down(_) | MouseKind::Up(_)) {
            self.touched();
        }
        self.tab().tab.mouse(&ev);
        if !in_viewport && self.mouse.buttons == 0 {
            self.mouse_leave();
        }
    }

    /// The pointer went to the toolbar or out of the window.
    fn mouse_leave(&mut self) {
        if std::mem::take(&mut self.mouse.in_viewport) {
            let (x, y) = self.mouse.last_pos;
            self.tab().tab.mouse(&MouseInput {
                kind: MouseKind::Leave,
                x,
                y,
                mods: Modifiers::NONE,
                click_count: 0,
                buttons: 0,
            });
        }
    }

    fn overlay_click(&mut self, hit: Hit, mods: Modifiers) {
        match hit {
            Hit::None => {}
            Hit::Close => {
                self.help = false;
                self.menu = None;
            }
            Hit::MenuItem(i) => {
                if let Some(m) = self.menu.take() {
                    let mut a = m.items[i].1.clone();
                    if mods.shift || mods.ctrl {
                        if let MenuAction::Open(u) = a {
                            a = MenuAction::OpenNewTab(u);
                        }
                    }
                    self.menu_action(a);
                }
            }
            Hit::Dialog(p) => {
                if let Some(o) = self.dialog().map(|d| d.press(p)) {
                    self.dialog_outcome(o);
                }
            }
            Hit::Suggestion(i) => {
                if let Some(u) = self.url_edit.as_mut() {
                    u.selected = Some(i);
                }
                self.url_key(KeyInput::new(Key::Enter));
            }
        }
        self.overlay_dirty = true;
        self.chrome_dirty = true;
    }

    fn chrome_click(&mut self, col: u32, row: u32, b: TermButton) {
        if row == 0 {
            if let Some(&(_, _, i)) = self
                .tab_regions
                .iter()
                .find(|(a, z, _)| col >= *a && col < *z)
            {
                match b {
                    TermButton::Middle => self.close_tab(i),
                    _ => self.switch_tab(i),
                }
            } else if col >= self.new_tab_region.0 && col < self.new_tab_region.1 {
                self.start_url_edit(true, false);
            }
        } else if row == 1 {
            if let Some(&(_, _, what)) = self
                .nav_regions
                .iter()
                .find(|(a, z, _)| col >= *a && col < *z)
            {
                match what {
                    "back" => self.tab().tab.go_back(),
                    "forward" => self.tab().tab.go_forward(),
                    "reload" => {
                        if self.tabs[self.active].loading {
                            self.tab().tab.stop()
                        } else {
                            self.tab().tab.reload(false)
                        }
                    }
                    "home" => {
                        let h = self.home_url();
                        self.chosen(&h);
                        self.tab().tab.navigate(&h)
                    }
                    "engine" => self.reopen_in_other_engine(),
                    _ => {}
                }
            } else if col >= self.url_region.0 && col < self.url_region.1 {
                if self.url_edit.is_none() {
                    self.start_url_edit(false, true);
                }
                if let Some(u) = self.url_edit.as_mut() {
                    u.edit.select_all = false;
                    u.edit
                        .click((col - self.url_region.0).saturating_sub(1) as usize);
                }
            }
        }
        self.chrome_dirty = true;
    }

    // ------------------------------------------------------------ drawing

    fn draw(&mut self) {
        if self.tabs.is_empty() {
            return;
        }
        let mut out = Vec::with_capacity(64 * 1024);
        out.extend_from_slice(b"\x1b[?2026h");
        if self.full_redraw {
            out.extend_from_slice(b"\x1b[0m\x1b[2J");
            self.renderer.invalidate_all();
            self.chrome_dirty = true;
            self.overlay_dirty = true;
            self.damage
                .push(Rect::new(0, 0, i32::MAX / 2, i32::MAX / 2));
            self.full_redraw = false;
            self.chrome_sent = Default::default();
        }
        // what lay under an overlay has to be written again
        let last = self.session.borrow().rows - 1;
        for (sent, row) in self.chrome_sent.iter_mut().zip([0, 1, last]) {
            let under = |r: &CellRect| (r.row..r.row + r.h).contains(&row);
            if self.prev_overlays.iter().any(under) {
                sent.clear();
            }
        }
        // (dialogs cover part of the toolbar)
        let over_chrome = self.chrome_dirty && self.asking();
        let overlays = if self.overlay_dirty || over_chrome || !self.damage.is_empty() {
            Some(self.current_overlays())
        } else {
            None
        };
        if self.overlay_dirty {
            for r in std::mem::take(&mut self.prev_overlays) {
                self.renderer.invalidate_cells(r.col, r.row, r.w, r.h);
            }
        }
        let over = overlays.as_ref().is_some_and(|o| !o.is_empty());
        self.renderer
            .set_overlaid(over || !self.prev_overlays.is_empty());
        let damage = std::mem::take(&mut self.damage);
        let tab = &self.tabs[self.active].tab;
        let stats = self.renderer.render(tab.as_ref(), &damage, &mut out);
        if self.show_stats && stats.tiles_encoded > 0 {
            self.last_stats = format!(
                "{} tiles {}KiB {:.1}ms  ",
                stats.tiles_encoded,
                stats.bytes / 1024,
                stats.micros as f64 / 1000.0
            );
            self.chrome_dirty = true;
        }
        if self.chrome_dirty {
            self.draw_chrome(&mut out);
            self.chrome_dirty = false;
        }
        if let Some(overlays) = overlays {
            if stats.tiles_encoded > 0 || self.overlay_dirty || over_chrome {
                for o in &overlays {
                    o.draw(&mut out);
                }
                self.prev_overlays = overlays.iter().map(|o| o.rect).collect();
            }
        }
        self.overlay_dirty = false;
        let shape = if self.mouse.in_viewport {
            self.tabs[self.active].cursor
        } else {
            CursorShape::Default
        };
        if shape != self.pointer {
            text::pointer_shape(&mut out, shape.osc22_name());
            self.pointer = shape;
        }
        let title = self.tabs[self.active].label();
        if title != self.title_sent {
            text::window_title(&mut out, &format!("{title} — cellsurf"));
            self.title_sent = title;
        }
        out.extend_from_slice(b"\x1b[?2026l");
        let out = self.colors.convert(out);
        self.session.borrow_mut().write_frame(out);
        self.last_frame = Instant::now();
    }

    fn draw_chrome(&mut self, out: &mut Vec<u8>) {
        let cols = self.session.borrow().cols;
        // Row 0: tab strip
        self.tab_regions.clear();
        let n = self.tabs.len() as u32;
        let avail = cols.saturating_sub(4);
        let per = (avail / n.max(1)).clamp(8, 32);
        let mut spans: Vec<(String, Style)> = Vec::new();
        let mut c = 0u32;
        let first = if (self.active as u32 + 1) * per > avail {
            (self.active as u32 + 1).saturating_sub(avail / per) as usize
        } else {
            0
        };
        for (i, t) in self.tabs.iter().enumerate().skip(first) {
            if c + per > avail {
                break;
            }
            let asking = self.dialogs.iter().any(|(t, _)| *t == i);
            let busy = match t.loading {
                _ if asking && i != self.active => "? ",
                true => "◌",
                false => "",
            };
            let engine = if t.tab.engine_name() == "native" {
                "ⁿ"
            } else {
                ""
            };
            let private = if t.private { "ᵖ" } else { "" };
            let label = format!(" {}{}{}{}:{} ", busy, i + 1, engine, private, t.label());
            let label = truncate(&label, per as usize - 1);
            let pad = per as usize - str_width(&label);
            let st = if i == self.active {
                theme::TAB_ACTIVE
            } else {
                theme::TAB
            };
            spans.push((format!("{label}{}", " ".repeat(pad.saturating_sub(1))), st));
            spans.push(("▏".into(), theme::BAR));
            self.tab_regions.push((c, c + per, i));
            c += per;
        }
        spans.push((" + ".into(), theme::BUTTON));
        self.new_tab_region = (c, c + 3);
        let sp: Vec<(&str, Style)> = spans.iter().map(|(s, st)| (s.as_str(), *st)).collect();
        let from = out.len();
        text::write_spans(out, 0, 0, cols, &sp, theme::BAR);
        self.unless_shown(0, from, out);

        // Row 1: navigation bar
        let t = &self.tabs[self.active];
        let back = if t.can_back {
            theme::BUTTON
        } else {
            theme::BUTTON_OFF
        };
        let fwd = if t.can_forward {
            theme::BUTTON
        } else {
            theme::BUTTON_OFF
        };
        let reload = if t.loading { " ✕ " } else { " ⟳ " };
        let engine_tag = format!(" {} ", t.tab.engine_name());
        self.nav_regions = vec![
            (0, 3, "back"),
            (3, 6, "forward"),
            (6, 9, "reload"),
            (9, 12, "home"),
        ];
        let url_start = 12;
        let tag_w = str_width(&engine_tag) as u32;
        let url_end = cols.saturating_sub(tag_w + 1);
        self.url_region = (url_start, url_end);
        self.nav_regions.push((url_end + 1, cols, "engine"));
        let mut nav: Vec<(String, Style)> = vec![
            (" ◀ ".into(), back),
            (" ▶ ".into(), fwd),
            (reload.into(), theme::BUTTON),
            (" ⌂ ".into(), theme::BUTTON),
        ];
        let field_w = url_end.saturating_sub(url_start) as usize;
        if let Some(u) = self.url_edit.as_mut() {
            let (txt, cur) = u.edit.view(field_w.saturating_sub(2));
            let st = if u.edit.select_all {
                Style {
                    reverse: true,
                    ..theme::URL_EDIT
                }
            } else {
                theme::URL_EDIT
            };
            let chars: Vec<char> = txt.chars().collect();
            let mut before = String::new();
            let mut w = 0;
            let mut idx = 0;
            while idx < chars.len() && w < cur {
                w += cs_term::width::char_width(chars[idx]);
                before.push(chars[idx]);
                idx += 1;
            }
            let at = chars.get(idx).copied().unwrap_or(' ');
            let after: String = chars.iter().skip(idx + 1).collect();
            nav.push((" ".into(), theme::URL_EDIT));
            nav.push((before, st));
            nav.push((at.to_string(), theme::CARET));
            nav.push((after, st));
            let used = 1 + str_width(&txt).max(cur + 1);
            nav.push((" ".repeat(field_w.saturating_sub(used)), theme::URL_EDIT));
        } else {
            let shown = if is_start_page(&t.url) { "" } else { &t.url };
            let (lock, shown) = match shown.strip_prefix("https://") {
                Some(_) if !t.tab.failed() => ("🔒", shown),
                _ => (" ", shown),
            };
            let room = field_w.saturating_sub(2 + str_width(lock));
            // (https goes without saying, next to the lock)
            let scheme = if lock == " " { 0 } else { "https://".len() };
            let (a, host, rest) = guard::address(shown, room + scheme);
            let a = if scheme > 0 { String::new() } else { a };
            let used = 1 + str_width(lock) + str_width(&a) + str_width(&host) + str_width(&rest);
            nav.push((format!(" {lock}{a}"), theme::URL));
            nav.push((host, theme::URL.bold()));
            nav.push((rest, theme::URL));
            nav.push((" ".repeat(field_w.saturating_sub(used)), theme::URL));
        }
        nav.push((" ".into(), theme::BAR));
        nav.push((engine_tag, theme::MODE_OTHER));
        let sp: Vec<(&str, Style)> = nav.iter().map(|(s, st)| (s.as_str(), *st)).collect();
        let from = out.len();
        text::write_spans(out, 1, 0, cols, &sp, theme::BAR);
        self.unless_shown(1, from, out);

        let t = &self.tabs[self.active];

        // Last row: status line
        let row = self.session.borrow().rows - 1;
        let mode = self.mode_name();
        let mode_style = match mode {
            "NORMAL" => theme::MODE_NORMAL,
            "INSERT" => theme::MODE_INSERT,
            _ => theme::MODE_OTHER,
        };
        let mut st: Vec<(String, Style)> = vec![
            (format!(" {mode} "), mode_style),
            (" ".into(), theme::STATUS),
        ];
        if t.private {
            st.push(("PRIVATE".into(), theme::MODE_OTHER));
            st.push((" ".into(), theme::STATUS));
        }
        let private_w = if t.private { 8 } else { 0 };
        let mut right = String::new();
        if t.loading {
            let filled = (t.progress.clamp(0.0, 1.0) * 10.0).round() as usize;
            right.push_str(&format!(
                "{}{} {:>3}%  ",
                "▰".repeat(filled),
                "▱".repeat(10 - filled),
                (t.progress * 100.0) as u32
            ));
        }
        if self.show_stats {
            right.push_str(&self.last_stats);
        }
        if let Some((a, total)) = t.find {
            right.push_str(&format!("{a}/{total}  "));
        }
        if (t.zoom - 1.0).abs() > 0.01 {
            right.push_str(&format!("{}%  ", (t.zoom * 100.0).round()));
        }
        let session = self.session.borrow();
        right.push_str(&format!(
            "{}{}  {}/{} ",
            session.protocol.name(),
            if session.low_data { ", low data" } else { "" },
            self.active + 1,
            self.tabs.len()
        ));
        drop(session);
        if self.watching.unseen > 0 {
            right = format!("{} changed (gw)  {right}", self.watching.unseen);
        }
        let right_w = str_width(&right) as u32;
        let left_w = cols.saturating_sub(right_w + str_width(mode) as u32 + 3 + private_w) as usize;
        let (left, left_style): (String, Style) = match &mut self.prompt {
            Some(Prompt::Find(e)) | Some(Prompt::Command(e)) => {
                let prefix = if mode == "FIND" { "/" } else { ":" };
                let (txt, cur) = e.view(left_w.saturating_sub(2));
                let chars: Vec<char> = txt.chars().collect();
                let split = chars
                    .iter()
                    .scan(0usize, |w, c| {
                        *w += cs_term::width::char_width(*c);
                        Some(*w)
                    })
                    .take_while(|&w| w <= cur)
                    .count();
                let before: String = chars[..split].iter().collect();
                let at = chars.get(split).copied().unwrap_or(' ');
                let after: String = chars.iter().skip(split + 1).collect();
                st.push((format!("{prefix}{before}"), theme::STATUS));
                st.push((at.to_string(), theme::CARET));
                st.push((after, theme::STATUS));
                (String::new(), theme::STATUS)
            }
            None => {
                if let Some((m, _, err)) = &self.message {
                    (m.clone(), if *err { theme::ERROR } else { theme::STATUS })
                } else if self.hints.as_ref().map(|h| h.waiting).unwrap_or(false) {
                    ("collecting links…".into(), theme::STATUS)
                } else if self.hints.is_some() {
                    ("type a hint label · Esc cancels".into(), theme::STATUS)
                } else if !self.chord.is_empty() {
                    (format!("{}…", self.chord_text()), theme::STATUS)
                } else if let Some(h) = &t.hover {
                    (guard::address_line(h, left_w), theme::STATUS)
                } else {
                    (t.title.clone(), theme::STATUS)
                }
            }
        };
        if !left.is_empty() {
            st.push((truncate(&left, left_w), left_style));
        }
        let used: usize = st.iter().map(|(s, _)| str_width(s)).sum();
        let pad = (cols as usize).saturating_sub(used + right_w as usize);
        st.push((" ".repeat(pad), theme::STATUS));
        st.push((right, theme::STATUS));
        let sp: Vec<(&str, Style)> = st.iter().map(|(s, stl)| (s.as_str(), *stl)).collect();
        let from = out.len();
        text::write_spans(out, row, 0, cols, &sp, theme::STATUS);
        self.unless_shown(2, from, out);
    }

    /// In low-data mode, take back the row written at `out[from..]` if the
    /// terminal shows it already.
    fn unless_shown(&mut self, i: usize, from: usize, out: &mut Vec<u8>) {
        if !self.session.borrow().low_data {
            return;
        }
        if out[from..] == self.chrome_sent[i][..] {
            out.truncate(from);
        } else {
            self.chrome_sent[i] = out[from..].to_vec();
        }
    }
}

/// The colours the terminal says it can show.
fn detect_colors(session: &Session) -> ColorDepth {
    let env = |k| std::env::var(k).unwrap_or_default();
    let named = session.caps.version.is_some();
    ColorDepth::detect(&env("TERM"), &env("COLORTERM"), named)
}

fn map_button(b: TermButton) -> MouseButton {
    match b {
        TermButton::Left => MouseButton::Left,
        TermButton::Middle => MouseButton::Middle,
        TermButton::Right => MouseButton::Right,
        TermButton::Back => MouseButton::Back,
        TermButton::Forward => MouseButton::Forward,
    }
}

/// A line showing an editable field with a block caret.
fn caret_line(prefix: &str, txt: &str, cur: usize, style: Style) -> Line {
    let chars: Vec<char> = txt.chars().collect();
    let mut w = 0;
    let mut idx = 0;
    while idx < chars.len() && w < cur {
        w += cs_term::width::char_width(chars[idx]);
        idx += 1;
    }
    let before: String = chars[..idx].iter().collect();
    let at = chars.get(idx).copied().unwrap_or(' ');
    let after: String = chars.iter().skip(idx + 1).collect();
    Line {
        spans: vec![
            (format!("{prefix}{before}"), style),
            (at.to_string(), theme::CARET),
            (after, style),
        ],
        fill: style,
        hit: Hit::None,
    }
}

/// The line that `:block` answers with.
fn block_status(s: &cs_block::Status) -> String {
    if !s.on {
        return "not blocking (:set block yes turns it on)".into();
    }
    if s.rules == 0 {
        return match (&s.failed, s.updating) {
            (_, true) => "the block lists are still downloading".into(),
            (Some(why), _) => format!("no block lists: {why}"),
            (None, false) => "no block lists (:block update downloads them)".into(),
        };
    }
    let here = match &s.site {
        Some(site) if s.site_off => format!("off for {site} (:block on)"),
        Some(site) => format!("{} blocked on {site} (:block off)", s.blocked),
        None => "on".into(),
    };
    let failed = s
        .failed
        .as_ref()
        .map(|why| format!(" · update failed: {why}"));
    format!(
        "{here} · {} rules, EasyList and EasyPrivacy{}",
        s.rules,
        failed.unwrap_or_default()
    )
}

const HELP_TEXT: &str = "\
NORMAL mode (:keys lists the keys in force, yours too)
  o / O / t        open URL (here / new tab)       ge  edit current URL
  f / F            follow link by hint (here / new background tab)
  j k h l, arrows  scroll                          d u  half page
  Space / PgDn     page down                       gg G  top / bottom
  H / L            back / forward                  r R  reload / hard reload
  J K, gt gT, g1-9 switch tabs                     x X  close / reopen tab
  / n N            find in page                    + - 0  zoom
  B / b            bookmark page / bookmarks       y  copy selection or URL
  v                select with the keys: move with h j k l w b 0 $ g G,
                   v or Space starts, y copies, Esc leaves
  gr               reader view: the article only (again: the page)
  e / gc           page text / code blocks in $EDITOR
  Ctrl+E           edit the focused text box in $EDITOR
  gp               fill in a login from your password manager
  :watch [min]     tell me when this page changes    gw  watched pages
  c                JavaScript console              E  open in other engine
  i                insert mode (keys go to page)   Esc  leave insert mode
  P                private tab
  :                command (open, tabopen, private, normal, engine, zoom,
                   protocol, js, permissions, block, settings, set,
                   reader, password, keys, bind, restore,
                   watch, unwatch, watches, import, q)
  q / Ctrl-Q       quit
Mouse
  click, double-click, drag, wheel go to the page; middle-click opens a
  link in a new tab; right-click opens the menu; Shift+right-click goes
  to the page; back/forward mouse buttons navigate; click tabs/URL bar.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_start_page_is_the_start_page() {
        let none = Bookmarks::load_from("/nonexistent".into());
        assert!(is_start_page(&start_page(&none)));
        assert!(!is_start_page("data:text/html,<title>cellsurf</title>"));
    }

    #[test]
    fn a_site_is_scheme_host_and_port() {
        assert_eq!(site("https://a.example:8443/x/y"), "https://a.example:8443");
        assert_eq!(site("https://a.example"), "https://a.example");
    }
}
