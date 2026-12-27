//! Questions to the user: scripts' `alert()`, `confirm()` and `prompt()`,
//! and the browser's own (permissions, sign-ins, files to hand over).
//!
//! A page must not be able to fake or answer one:
//! * The browser's own questions hang from its toolbar, where no page can
//!   draw; a script's stay inside the page and say which site is talking.
//!   The words of the browser's questions are written here, and what a
//!   server says in them is marked as such.
//! * The browser's questions take no key or click until half a second has
//!   passed without one, so what was meant for the page can't answer them.
//! * A permission is granted only by moving to that line (or clicking it):
//!   Enter alone refuses.

use cs_mem::LeanSort;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use cs_api::{
    DialogKind, DialogRequest, DialogResponse, Key, KeyInput, Permission, Pick, ValueKind,
};
use cs_term::color::ColorDepth;
use cs_term::input::Event;
use cs_term::mouse::{TermButton, TermMouseKind};
use cs_term::text::{self, Style};
use cs_term::width::str_width;

use super::lineedit::{EditResult, LineEdit};
use super::overlay::{theme, CellRect, Hit, Line, Overlay};
use super::pickers::Picking;
use super::{caret_line, guard, site};
use crate::session::{Session, SessionEvent};

/// How long the user must leave keyboard and mouse alone before one of the
/// browser's own questions listens.
const QUIET: Duration = Duration::from_millis(500);
/// Entries of a directory that the file picker shows at most.
const MAX_ENTRIES: usize = 10_000;

/// What clicking a line of a dialog does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Press {
    Ok,
    Cancel,
    Mute,
    /// A line of a permission question.
    Choice(usize),
    /// The user name (false) or the password (true).
    Field(bool),
    /// A file in the picker's list.
    Entry(usize),
    /// A line of a form field's picker.
    Pick(usize),
}

pub enum Outcome {
    Stay,
    /// `always`: also from now on, on this site.
    Answer {
        response: DialogResponse,
        always: bool,
    },
    /// No, and nothing more from this site.
    Mute,
}

fn answer(response: DialogResponse) -> Outcome {
    Outcome::Answer {
        response,
        always: false,
    }
}

/// The part of the screen between the bars.
#[derive(Clone, Copy)]
pub struct Area {
    pub cols: u32,
    pub top: u32,
    pub rows: u32,
}

pub struct Dialog {
    pub req: DialogRequest,
    /// The site of the tab's page, if the question comes from a frame of
    /// another site.
    inside: Option<String>,
    /// Offer to hear no more from the site.
    mutable: bool,
    edit: LineEdit,
    password: LineEdit,
    in_password: bool,
    picker: Option<Picker>,
    /// A form field's: a list, a calendar or a palette.
    picking: Option<Picking>,
    /// The column of the box that was clicked last, and where the box is.
    column: usize,
    left: u32,
    choice: usize,
    quiet_since: Option<Instant>,
    ready: bool,
}

/// The lines of a permission question: allow it, and from now on?
const CHOICES: [(&str, bool, bool); 4] = [
    ("Don't allow", false, false),
    ("Allow this time", true, false),
    ("Always allow on this site", true, true),
    ("Never on this site", false, true),
];

impl Dialog {
    /// `page` is the address the tab shows, `dir` where a file picker
    /// starts.
    pub fn new(req: DialogRequest, page: &str, mutable: bool, dir: &Path) -> Dialog {
        let (mut text, mut picker) = (String::new(), None);
        match &req.kind {
            DialogKind::Prompt { default } => text = default.clone(),
            DialogKind::Files(pick) => {
                if let Pick::Save(path) = pick {
                    text = path.to_string_lossy().into_owned();
                }
                let mut p = Picker::new(pick.clone(), dir.to_path_buf());
                p.refresh(&text);
                picker = Some(p);
            }
            _ => {}
        }
        let inside = Some(site(page)).filter(|s| *s != site(&req.origin));
        let picking = Picking::new(&req.kind);
        Dialog {
            inside: inside.filter(|_| matches!(req.kind, DialogKind::Permission(_))),
            req,
            mutable,
            edit: LineEdit::new(&text),
            password: LineEdit::default(),
            in_password: false,
            picker,
            picking,
            column: 0,
            left: 0,
            choice: 0,
            quiet_since: None,
            ready: false,
        }
    }

    /// Does a page's script ask (and not the browser)?
    pub fn is_scripts(&self) -> bool {
        matches!(
            self.req.kind,
            DialogKind::Alert
                | DialogKind::Confirm
                | DialogKind::Prompt { .. }
                | DialogKind::BeforeUnload
        )
    }

    /// The dialog went out of sight.
    pub fn hidden(&mut self) {
        self.quiet_since = None;
        self.ready = false;
    }

    /// Is the user talking to this dialog, or still to the page?
    fn listens(&mut self) -> bool {
        // (a form field's picker opens from a click or a key and holds only
        // what the page can set itself, so it listens at once)
        if !self.ready && !self.is_scripts() && self.picking.is_none() {
            let now = Instant::now();
            match self.quiet_since {
                Some(t) if now - t >= QUIET => {}
                // (it isn't on the screen yet, or came just now)
                seen => {
                    self.quiet_since = seen.map(|_| now);
                    return false;
                }
            }
        }
        self.ready = true;
        true
    }

    fn accept(&mut self) -> Outcome {
        match &self.req.kind {
            DialogKind::Prompt { .. } => answer(DialogResponse::Accept(Some(self.edit.value()))),
            DialogKind::Permission(_) => self.choose(self.choice),
            DialogKind::SignIn { .. } => answer(DialogResponse::SignIn {
                user: self.edit.value(),
                password: self.password.value(),
            }),
            DialogKind::Files(_) => self.pick(),
            DialogKind::Choose { .. } | DialogKind::Value { .. } => {
                let answered = self.picking.as_mut().and_then(Picking::accept);
                answered.map_or(Outcome::Stay, answer)
            }
            _ => answer(DialogResponse::Accept(None)),
        }
    }

    fn choose(&mut self, i: usize) -> Outcome {
        let (_, allow, always) = CHOICES[i];
        let response = if allow {
            DialogResponse::Accept(None)
        } else {
            DialogResponse::Cancel
        };
        Outcome::Answer { response, always }
    }

    fn pick(&mut self) -> Outcome {
        let Some(p) = self.picker.as_mut() else {
            return Outcome::Stay;
        };
        match p.choose(&self.edit.value()) {
            Picked::Files(files) => answer(DialogResponse::Files(files)),
            Picked::Enter(dir) => {
                self.edit.set(&p.shown_dir(&dir));
                p.refresh(&self.edit.value());
                Outcome::Stay
            }
            Picked::Nothing(why) => {
                p.note = why;
                Outcome::Stay
            }
        }
    }

    pub fn key(&mut self, k: &KeyInput) -> Outcome {
        if !self.listens() {
            return Outcome::Stay;
        }
        if let Some(p) = self.picking.as_mut() {
            return p.key(k).map_or(Outcome::Stay, answer);
        }
        let r = match &self.req.kind {
            DialogKind::Prompt { .. } => self.edit.key(k),
            DialogKind::SignIn { .. } => match k.key {
                Key::Enter if !self.in_password => {
                    self.in_password = true;
                    EditResult::Edited
                }
                Key::Tab | Key::BackTab | Key::Up | Key::Down => {
                    self.in_password = !self.in_password;
                    EditResult::Edited
                }
                _ if self.in_password => self.password.key(k),
                _ => self.edit.key(k),
            },
            DialogKind::Files(_) => {
                let p = self.picker.as_mut().expect("a file dialog has a picker");
                if p.key(k, &mut self.edit) {
                    return Outcome::Stay;
                }
                let r = self.edit.key(k);
                if let EditResult::Edited = r {
                    p.refresh(&self.edit.value());
                }
                r
            }
            DialogKind::Permission(_) => {
                let n = CHOICES.len();
                match k.key {
                    Key::Down | Key::Tab | Key::Char('j') => self.choice = (self.choice + 1) % n,
                    Key::Up | Key::BackTab | Key::Char('k') => {
                        self.choice = (self.choice + n - 1) % n
                    }
                    Key::Enter => return self.choose(self.choice),
                    Key::Escape | Key::Char('n') => return self.choose(0),
                    _ => {}
                }
                return Outcome::Stay;
            }
            _ => match k.key {
                Key::Enter | Key::Char('y') | Key::Char('o') => EditResult::Submit,
                Key::Escape | Key::Char('n') | Key::Char('c') => EditResult::Cancel,
                Key::Char('x') if self.mutable => return Outcome::Mute,
                _ => EditResult::Unhandled,
            },
        };
        match r {
            EditResult::Submit => self.accept(),
            EditResult::Cancel => answer(DialogResponse::Cancel),
            _ => Outcome::Stay,
        }
    }

    pub fn press(&mut self, p: Press) -> Outcome {
        if !self.listens() {
            return Outcome::Stay;
        }
        match p {
            Press::Ok => return self.accept(),
            Press::Cancel => return answer(DialogResponse::Cancel),
            Press::Mute => return Outcome::Mute,
            Press::Choice(i) => return self.choose(i),
            Press::Pick(i) => {
                let column = self.column;
                let answered = self.picking.as_mut().and_then(|p| p.click(i, column));
                return answered.map_or(Outcome::Stay, answer);
            }
            Press::Field(password) => self.in_password = password,
            Press::Entry(i) => {
                if let Some(p) = self.picker.as_mut() {
                    // a second click on the same line opens or takes it
                    if p.sel.replace(i) == Some(i) || p.is_dir(i) {
                        return self.pick();
                    }
                }
            }
        }
        Outcome::Stay
    }

    /// A click at this column of the screen comes next.
    pub fn at_column(&mut self, col: u32) {
        self.column = col.saturating_sub(self.left) as usize;
    }

    pub fn wheel(&mut self, dy: i32) {
        if let Some(p) = self.picking.as_mut() {
            p.wheel(dy);
        }
        if let Some(p) = self.picker.as_mut() {
            p.step(dy.signum() * 3);
        }
    }

    pub fn paste(&mut self, text: &str) {
        if !self.listens() {
            return;
        }
        if let Some(p) = self.picking.as_mut() {
            return p.paste(text);
        }
        if self.in_password {
            self.password.insert_str(text);
        } else {
            self.edit.insert_str(text);
        }
        if let Some(p) = self.picker.as_mut() {
            p.refresh(&self.edit.value());
        }
    }

    /// The box to draw. Being asked for it counts as being shown.
    pub fn view(&mut self, at: Area) -> Overlay {
        self.quiet_since.get_or_insert_with(Instant::now);
        let script = self.is_scripts();
        let w = (at.cols * 2 / 3).clamp(30.min(at.cols), 90.min(at.cols));
        let inner = w.saturating_sub(4) as usize;
        let title = match self.req.kind {
            DialogKind::Alert => "Alert",
            DialogKind::Confirm => "Confirm",
            DialogKind::Prompt { .. } => "Prompt",
            DialogKind::BeforeUnload => "Leave page?",
            DialogKind::Download => "Download",
            DialogKind::Permission(_) => "Permission",
            DialogKind::SignIn { .. } => "Sign in",
            DialogKind::Files(Pick::Save(_)) => "Save",
            DialogKind::Files(_) => "Hand over files",
            DialogKind::Choose { multiple: true, .. } => "Choose any",
            DialogKind::Choose { .. } => "Choose",
            DialogKind::Value {
                of: ValueKind::Color,
                ..
            } => "Pick a colour",
            DialogKind::Value {
                of: ValueKind::Time,
                ..
            } => "Pick a time",
            DialogKind::Value { .. } => "Pick a date",
        };
        let head = format!(" {title} — ");
        let room = (w as usize).saturating_sub(str_width(&head) + 1);
        let origin = guard::address_line(&site(&self.req.origin), room);

        // the lines under the text: fields and buttons
        let mut end: Vec<Line> = Vec::new();
        let blank = || Line::plain("", theme::MENU);
        let button = |label: &str, press| {
            let style = match press {
                Press::Ok => theme::MENU_SEL,
                _ => theme::MENU,
            };
            Line::plain(format!("   {label}"), style).with_hit(Hit::Dialog(press))
        };
        match &self.req.kind {
            DialogKind::Permission(_) => {
                for (i, (label, ..)) in CHOICES.iter().enumerate() {
                    let on = i == self.choice;
                    let style = if on { theme::MENU_SEL } else { theme::MENU };
                    let mark = if on { "›" } else { " " };
                    end.push(
                        Line::plain(format!(" {mark} [{label}]"), style)
                            .with_hit(Hit::Dialog(Press::Choice(i))),
                    );
                }
                end.push(blank());
                end.push(Line::plain(
                    "   ↑↓ choose · Enter confirm · Esc don't allow",
                    theme::MENU_DIM,
                ));
            }
            DialogKind::SignIn { .. } => {
                let hidden = |e: &LineEdit| {
                    let n = e.text.len().min(inner.saturating_sub(12));
                    ("•".repeat(n), n)
                };
                for (label, on) in [("User name: ", false), ("Password:  ", true)] {
                    let (txt, cur) = if on {
                        hidden(&self.password)
                    } else {
                        self.edit.view(inner.saturating_sub(11))
                    };
                    let line = if on == self.in_password {
                        caret_line(&format!("  {label}"), &txt, cur, theme::URL_EDIT)
                    } else {
                        Line::plain(format!("  {label}{txt}"), theme::MENU)
                    };
                    end.push(line.with_hit(Hit::Dialog(Press::Field(on))));
                }
                end.push(blank());
                end.push(button("[Sign in]  (Enter)", Press::Ok));
                end.push(button("[Cancel]   (Esc)", Press::Cancel));
            }
            DialogKind::Files(pick) => {
                let (txt, cur) = self.edit.view(inner);
                end.push(caret_line("  ", &txt, cur, theme::URL_EDIT));
                if let Some(p) = self.picker.as_mut() {
                    let list = at.rows.saturating_sub(12).clamp(3, 14) as usize;
                    end.extend(p.lines(list));
                }
                let (ok, keys) = match pick {
                    Pick::File => ("Hand over", "↑↓ choose · Tab complete"),
                    Pick::Files => ("Hand over", "↑↓ choose · Tab mark several"),
                    Pick::Folder => ("Hand over this folder", "↑↓ and Enter open a folder"),
                    Pick::Save(_) => ("Save", "Tab complete"),
                };
                end.push(button(&format!("[{ok}]  (Enter)"), Press::Ok));
                end.push(button("[Cancel]  (Esc)", Press::Cancel));
                end.push(Line::plain(format!("   {keys}"), theme::MENU_DIM));
            }
            DialogKind::Choose { .. } | DialogKind::Value { .. } => {
                let list = at.rows.saturating_sub(10).clamp(3, 16) as usize;
                if let Some(p) = self.picking.as_mut() {
                    end.extend(p.lines(inner, list));
                }
                end.push(button("[  OK  ]  (Enter)", Press::Ok));
                end.push(button("[Cancel]  (Esc)", Press::Cancel));
            }
            kind => {
                let typed = matches!(kind, DialogKind::Prompt { .. });
                if typed {
                    let (txt, cur) = self.edit.view(inner);
                    end.push(caret_line("  ", &txt, cur, theme::URL_EDIT));
                    end.push(blank());
                }
                end.push(button("[  OK  ]  (Enter)", Press::Ok));
                if *kind != DialogKind::Alert {
                    end.push(button("[Cancel]  (Esc)", Press::Cancel));
                }
                if self.mutable && *kind != DialogKind::BeforeUnload {
                    let key = if typed { "" } else { "  (x)" };
                    end.push(button(
                        &format!("[No more from this site]{key}"),
                        Press::Mute,
                    ));
                }
            }
        }

        // a script's box floats in the page; ours covers the toolbar's edge
        let (top, room) = if script {
            (at.top, at.rows)
        } else {
            (at.top.saturating_sub(1), at.rows + 1)
        };
        let mut lines = vec![
            Line::plain(format!("{head}{origin}"), theme::MENU_TITLE),
            blank(),
        ];
        let mut body = self.words(inner);
        body.truncate((room as usize).saturating_sub(end.len() + 3).max(1));
        lines.extend(
            body.into_iter()
                .map(|(l, style)| Line::plain(format!("  {l}"), style)),
        );
        lines.push(blank());
        lines.extend(end);
        let h = (lines.len() as u32).min(room);
        self.left = (at.cols - w) / 2;
        let row = if script { top + (room - h) / 2 } else { top };
        Overlay {
            rect: CellRect {
                col: (at.cols - w) / 2,
                row,
                w,
                h,
            },
            lines,
        }
    }

    /// The text of the question, in lines of `width` cells.
    fn words(&self, width: usize) -> Vec<(String, Style)> {
        let mut out = Vec::new();
        let mut say = |s: &str, style: Style| {
            out.extend(wrap(s, width).into_iter().map(|l| (l, style)));
        };
        let said = &self.req.message;
        match &self.req.kind {
            DialogKind::Permission(wants) => {
                if let Some(top) = &self.inside {
                    let top = guard::address_line(top, width.saturating_sub(13));
                    say(&format!("It is inside {top}"), theme::MENU);
                }
                say("This site wants to", theme::MENU);
                for p in wants {
                    say(&format!("  • {}", p.allows()), theme::MENU.bold());
                }
            }
            DialogKind::SignIn { proxy, again } => {
                let who = if *proxy { "proxy" } else { "server" };
                say(&format!("The {who} asks you to sign in."), theme::MENU);
                if !said.is_empty() {
                    // (long enough for any honest name)
                    let said: String = said.chars().take(100).collect();
                    say(&format!("It says: {said}"), theme::MENU_DIM);
                }
                if *again {
                    say("It did not accept the last answer.", theme::MENU.bold());
                }
                if !private(&self.req.origin) {
                    let warn = "The connection is not encrypted: others on the network can read what you send.";
                    say(warn, theme::MENU.bold());
                }
            }
            DialogKind::Files(pick) => {
                let what = match pick {
                    Pick::File => "This page gets a copy of the file you choose.",
                    Pick::Files => "This page gets a copy of the files you choose.",
                    Pick::Folder => "This page gets a copy of everything in the folder you choose.",
                    Pick::Save(_) => "This page may write to the file you name here.",
                };
                say(what, theme::MENU);
                if !said.is_empty() {
                    let said: String = said.chars().take(200).collect();
                    say(&format!("It asks for: {said}"), theme::MENU_DIM);
                }
            }
            DialogKind::Choose { .. } | DialogKind::Value { .. } => {
                if !said.is_empty() {
                    say(&format!("For: {said}"), theme::MENU_DIM);
                }
            }
            _ => said.lines().for_each(|l| say(l, theme::MENU)),
        }
        out
    }
}

/// Can nobody on the way read what is sent to `origin`?
fn private(origin: &str) -> bool {
    let host = origin.split('/').nth(2).unwrap_or("");
    origin.starts_with("https:")
        || ["127.", "localhost:", "[::1]"]
            .iter()
            .any(|h| host.starts_with(h))
        || host == "localhost"
}

fn wrap(s: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut line = String::new();
    for word in s.split(' ') {
        if !line.is_empty() && str_width(&line) + str_width(word) + 1 > width {
            out.push(std::mem::take(&mut line));
        } else if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    out.push(line);
    out
}

// ---------------------------------------------------------------- files

struct Picker {
    pick: Pick,
    /// Where names without a path are looked up.
    base: PathBuf,
    /// The directory that is listed.
    dir: PathBuf,
    read: Option<PathBuf>,
    entries: Vec<(String, bool)>,
    /// Those that fit what is typed.
    shown: Vec<usize>,
    /// Which of `shown` is selected.
    sel: Option<usize>,
    scroll: usize,
    marked: Vec<PathBuf>,
    note: String,
    /// The file the user was warned about replacing.
    replace: Option<PathBuf>,
}

enum Picked {
    Files(Vec<PathBuf>),
    Enter(PathBuf),
    Nothing(String),
}

impl Picker {
    fn new(pick: Pick, base: PathBuf) -> Picker {
        Picker {
            pick,
            dir: base.clone(),
            base,
            read: None,
            entries: Vec::new(),
            shown: Vec::new(),
            sel: None,
            scroll: 0,
            marked: Vec::new(),
            note: String::new(),
            replace: None,
        }
    }

    /// List what fits the text in the field.
    fn refresh(&mut self, typed: &str) {
        self.sel = None;
        self.scroll = 0;
        self.note.clear();
        let (dir, name) = match typed.rfind('/') {
            Some(i) => typed.split_at(i + 1),
            None => ("", typed),
        };
        self.dir = self.base.join(expand(dir, home()));
        if self.read.as_ref() != Some(&self.dir) {
            let is_dir = |e: &std::fs::DirEntry| e.path().is_dir();
            let list = std::fs::read_dir(&self.dir).into_iter().flatten().flatten();
            self.entries = list
                .take(MAX_ENTRIES)
                .map(|e| (e.file_name().to_string_lossy().into_owned(), is_dir(&e)))
                .filter(|e| e.1 || self.pick != Pick::Folder)
                .collect();
            self.entries
                .lean_sort_by_key(|(n, d)| (!d, n.to_lowercase(), n.clone()));
            self.read = Some(self.dir.clone());
        }
        let name = name.to_lowercase();
        let fits = |n: &str| {
            n.to_lowercase().contains(&name) && (name.starts_with('.') || !n.starts_with('.'))
        };
        self.shown = (0..self.entries.len())
            .filter(|&i| fits(&self.entries[i].0))
            .collect();
    }

    fn entry(&self, i: usize) -> Option<(PathBuf, bool)> {
        let (name, is_dir) = self.entries.get(*self.shown.get(i)?)?;
        Some((self.dir.join(name), *is_dir))
    }

    fn is_dir(&self, i: usize) -> bool {
        self.entry(i).is_some_and(|e| e.1)
    }

    /// How a directory is written in the field.
    fn shown_dir(&self, dir: &Path) -> String {
        let dir = match home().and_then(|h| dir.strip_prefix(h).ok()) {
            Some(rest) => Path::new("~").join(rest),
            None => dir.to_path_buf(),
        };
        format!("{}/", dir.to_string_lossy().trim_end_matches('/'))
    }

    fn step(&mut self, by: i32) {
        let n = self.shown.len() as i32;
        if n > 0 {
            let at = match self.sel {
                Some(i) => i as i32 + by,
                None if by > 0 => by - 1,
                None => n - 1,
            };
            self.sel = Some(at.clamp(0, n - 1) as usize);
        }
    }

    /// A key for the list; false if it is for the text field.
    fn key(&mut self, k: &KeyInput, edit: &mut LineEdit) -> bool {
        match k.key {
            Key::Down => self.step(1),
            Key::Up => self.step(-1),
            Key::PageDown => self.step(10),
            Key::PageUp => self.step(-10),
            Key::Tab => {
                let i = self.sel.unwrap_or(0);
                let Some((path, is_dir)) = self.entry(i) else {
                    return true;
                };
                if self.pick == Pick::Files && self.sel.is_some() && !is_dir {
                    match self.marked.iter().position(|m| *m == path) {
                        Some(m) => drop(self.marked.remove(m)),
                        None => self.marked.push(path),
                    }
                    self.step(1);
                } else {
                    let shown = self.shown_dir(&path);
                    let end = if is_dir { shown.len() } else { shown.len() - 1 };
                    edit.set(&shown[..end]);
                    self.refresh(&edit.value());
                }
            }
            _ => return false,
        }
        true
    }

    /// Enter: what the list and the field say.
    fn choose(&mut self, typed: &str) -> Picked {
        if let Some((path, is_dir)) = self.sel.and_then(|i| self.entry(i)) {
            if is_dir {
                return Picked::Enter(path);
            }
            if !matches!(self.pick, Pick::Save(_)) {
                let mut files = self.marked.clone();
                if !files.contains(&path) {
                    files.push(path);
                }
                return Picked::Files(files);
            }
            return self.save_to(path);
        }
        if !self.marked.is_empty() {
            return Picked::Files(self.marked.clone());
        }
        if typed.trim().is_empty() {
            return match self.pick {
                Pick::Folder => Picked::Files(vec![self.dir.clone()]),
                _ => Picked::Nothing("Choose one with the arrow keys, or type its name.".into()),
            };
        }
        match paths(typed, &self.pick, &self.base, home()) {
            Ok(files) => match &self.pick {
                Pick::Save(_) => self.save_to(files.into_iter().next().unwrap_or_default()),
                _ => Picked::Files(files),
            },
            Err(path) if path.is_dir() => Picked::Enter(path),
            Err(path) => {
                let what = match self.pick {
                    Pick::File | Pick::Files => "There is no such file",
                    Pick::Folder => "There is no such folder",
                    Pick::Save(_) => "Cannot save there",
                };
                Picked::Nothing(format!("{what}: {}", path.display()))
            }
        }
    }

    fn save_to(&mut self, path: PathBuf) -> Picked {
        if path.exists() && self.replace.as_ref() != Some(&path) {
            self.replace = Some(path);
            return Picked::Nothing("That file exists. Enter again replaces it.".into());
        }
        Picked::Files(vec![path])
    }

    fn lines(&mut self, height: usize) -> Vec<Line> {
        let sel = self.sel.unwrap_or(0);
        self.scroll = self.scroll.min(sel).max((sel + 1).saturating_sub(height));
        let mut out = Vec::new();
        for i in self.scroll..self.scroll + height {
            let Some((path, is_dir)) = self.entry(i) else {
                out.push(Line::plain("", theme::MENU));
                continue;
            };
            let on = self.sel == Some(i);
            let style = if on { theme::MENU_SEL } else { theme::MENU };
            let mark = if self.marked.contains(&path) {
                "✓"
            } else {
                " "
            };
            let name = &self.entries[self.shown[i]].0;
            let slash = if is_dir { "/" } else { "" };
            out.push(
                Line::plain(format!("  {mark} {name}{slash}"), style)
                    .with_hit(Hit::Dialog(Press::Entry(i))),
            );
        }
        let note = match (self.note.as_str(), self.shown.len(), self.marked.len()) {
            ("", 0, _) => "Nothing here fits.".to_string(),
            ("", _, 0) => String::new(),
            ("", _, n) => format!("{n} marked"),
            (note, ..) => note.to_string(),
        };
        out.push(Line::plain(format!("  {note}"), theme::MENU.bold()));
        out
    }
}

fn home() -> Option<&'static Path> {
    Some(crate::paths::home())
}

fn expand(name: &str, home: Option<&Path>) -> PathBuf {
    match (name.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(name),
    }
}

/// The files that the user typed (or pasted: terminals quote or escape the
/// path of a file dropped on them), or the first path that won't do.
fn paths(
    typed: &str,
    pick: &Pick,
    base: &Path,
    home: Option<&Path>,
) -> Result<Vec<PathBuf>, PathBuf> {
    let plain = |n: &str| base.join(expand(n, home));
    let names = match pick {
        Pick::Files if !plain(typed.trim()).exists() => typed.split(';').collect(),
        _ => vec![typed],
    };
    let mut out = Vec::new();
    for name in names.iter().map(|n| n.trim()).filter(|n| !n.is_empty()) {
        let quoted = ['\'', '"']
            .iter()
            .find_map(|q| name.strip_prefix(*q)?.strip_suffix(*q));
        let path = match quoted {
            Some(inner) => plain(inner),
            None if !plain(name).exists() && name.contains('\\') => plain(&unescape(name)),
            None => plain(name),
        };
        let path = std::path::absolute(&path).unwrap_or(path);
        let ok = match pick {
            Pick::File | Pick::Files => path.is_file(),
            Pick::Folder => path.is_dir(),
            Pick::Save(_) => !path.is_dir() && path.parent().is_some_and(Path::is_dir),
        };
        if !ok {
            return Err(path);
        }
        out.push(path);
    }
    if out.is_empty() {
        return Err(PathBuf::new());
    }
    Ok(out)
}

/// Undo a shell's backslash escapes.
fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        out.extend(if c == '\\' { chars.next() } else { Some(c) });
    }
    out
}

// ---------------------------------------------------------- waiting scripts

/// What scripts of a tab have asked so far.
#[derive(Default)]
pub struct Asked {
    pub count: u32,
    /// One of the browser's own questions is open: the user may be typing
    /// a password, which no script may get by asking just then.
    pub busy: bool,
    /// The site the user wants to hear no more from.
    pub muted: Option<String>,
}

/// Shows the dialogs of scripts that wait for the answer (the native
/// engine's, whose scripts run on this thread): a small event loop of its
/// own inside the shell's.
pub struct Asker {
    session: Rc<RefCell<Session>>,
    colors: ColorDepth,
    /// Of the tab in front.
    pub asked: RefCell<Rc<RefCell<Asked>>>,
    /// Input that isn't for the dialog.
    later: RefCell<Vec<SessionEvent>>,
    drawn: RefCell<Vec<CellRect>>,
    quitting: std::cell::Cell<bool>,
}

impl Asker {
    pub fn new(session: Rc<RefCell<Session>>, colors: ColorDepth) -> Asker {
        Asker {
            session,
            colors,
            asked: RefCell::default(),
            later: RefCell::default(),
            drawn: RefCell::default(),
            quitting: std::cell::Cell::new(false),
        }
    }

    /// What arrived for the shell while a dialog was open.
    pub fn take_later(&self) -> Vec<SessionEvent> {
        self.later.take()
    }

    /// Where dialogs were drawn since the last call.
    pub fn take_drawn(&self) -> Vec<CellRect> {
        self.drawn.take()
    }

    pub fn ask(&self, req: DialogRequest) -> DialogResponse {
        let asked = self.asked.borrow().clone();
        let from = site(&req.origin);
        let again = {
            let mut a = asked.borrow_mut();
            if self.quitting.get() || a.busy || a.muted.as_ref() == Some(&from) {
                return DialogResponse::Cancel;
            }
            a.count += 1;
            a.count > 1
        };
        let page = req.origin.clone();
        let mut d = Dialog::new(req, &page, again, Path::new("/"));
        let mut box_ = self.draw(&mut d);
        loop {
            let events = self.session.borrow_mut().poll(Some(Duration::from_secs(5)));
            if events.is_empty() {
                continue;
            }
            let mut events = events.into_iter();
            while let Some(ev) = events.next() {
                let outcome = match ev {
                    SessionEvent::Input(Event::Key(k)) if k == KeyInput::ctrl('q') => self.quit(),
                    SessionEvent::Input(Event::Key(k)) => d.key(&k),
                    SessionEvent::Input(Event::Paste(p)) => {
                        d.paste(&p);
                        Outcome::Stay
                    }
                    SessionEvent::Input(Event::Mouse(m)) => {
                        let (col, row, ..) = {
                            let s = self.session.borrow();
                            s.mouse_position(&m, &s.viewport(super::TOP_ROWS, super::BOTTOM_ROWS))
                        };
                        match (m.kind, box_.hit(col, row)) {
                            (TermMouseKind::Press(TermButton::Left), Some(Hit::Dialog(p))) => {
                                d.press(*p)
                            }
                            // the page is waiting for this one
                            (TermMouseKind::Release(_), _) => {
                                let ev = SessionEvent::Input(Event::Mouse(m));
                                self.later.borrow_mut().push(ev);
                                Outcome::Stay
                            }
                            _ => Outcome::Stay,
                        }
                    }
                    SessionEvent::Terminate => self.quit(),
                    SessionEvent::Wake => continue,
                    other => {
                        if let SessionEvent::Resized = other {
                            self.session.borrow().write(b"\x1b[0m\x1b[2J");
                        }
                        self.later.borrow_mut().push(other);
                        Outcome::Stay
                    }
                };
                let response = match outcome {
                    Outcome::Stay => continue,
                    Outcome::Answer { response, .. } => response,
                    Outcome::Mute => {
                        asked.borrow_mut().muted = Some(from);
                        DialogResponse::Cancel
                    }
                };
                self.later.borrow_mut().extend(events);
                return response;
            }
            box_ = self.draw(&mut d);
        }
    }

    fn quit(&self) -> Outcome {
        self.quitting.set(true);
        self.later.borrow_mut().push(SessionEvent::Terminate);
        answer(DialogResponse::Cancel)
    }

    fn draw(&self, d: &mut Dialog) -> Overlay {
        let s = self.session.borrow();
        let vp = s.viewport(super::TOP_ROWS, super::BOTTOM_ROWS);
        let o = d.view(Area {
            cols: s.cols,
            top: vp.origin_row,
            rows: vp.rows,
        });
        let mut out = b"\x1b[?2026h".to_vec();
        o.draw(&mut out);
        let mode = " DIALOG ";
        text::write_spans(
            &mut out,
            s.rows - 1,
            0,
            mode.len() as u32,
            &[(mode, theme::MODE_OTHER)],
            theme::MODE_OTHER,
        );
        out.extend_from_slice(b"\x1b[?2026l");
        s.write(&self.colors.convert(out));
        self.drawn.borrow_mut().push(o.rect);
        o
    }
}

// ------------------------------------------------------------- decisions

/// What the user has decided for good about what sites may use.
pub struct Decisions {
    /// None: kept for this run only.
    path: Option<PathBuf>,
    pub items: Vec<(String, Permission, bool)>,
}

impl Decisions {
    /// One line each: `allow camera https://a.example`.
    pub fn load(path: Option<PathBuf>) -> Decisions {
        let text = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok());
        let text = text.unwrap_or_default();
        let items = text.lines().filter_map(|l| {
            let mut words = l.split_whitespace();
            let allowed = match words.next()? {
                "allow" => true,
                "refuse" => false,
                _ => return None,
            };
            let what = Permission::from_name(words.next()?)?;
            Some((words.next()?.to_string(), what, allowed))
        });
        Decisions {
            items: items.collect(),
            path,
        }
    }

    pub fn get(&self, origin: &str, what: Permission) -> Option<bool> {
        let mut all = self.items.iter();
        all.find(|(o, p, _)| o == origin && *p == what).map(|i| i.2)
    }

    pub fn set(&mut self, origin: &str, what: Permission, allowed: bool) {
        self.items.retain(|(o, p, _)| o != origin || *p != what);
        self.items.push((origin.to_string(), what, allowed));
        self.save();
    }

    pub fn remove(&mut self, i: usize) -> Option<(String, Permission, bool)> {
        let gone = (i < self.items.len()).then(|| self.items.remove(i));
        self.save();
        gone
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        let line = |(o, p, allowed): &(String, Permission, bool)| {
            let word = if *allowed { "allow" } else { "refuse" };
            format!("{word} {} {o}\n", p.name())
        };
        // whole or not at all: half a list would forget refusals
        let tmp = path.with_extension("tmp");
        let text: String = self.items.iter().map(line).collect();
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Area = Area {
        cols: 100,
        top: 2,
        rows: 27,
    };

    fn dialog(kind: DialogKind, dir: &Path) -> Dialog {
        let req = DialogRequest {
            id: 1,
            kind,
            message: "words".into(),
            origin: "http://a.example/x".into(),
        };
        Dialog::new(req, "http://a.example/", false, dir)
    }

    /// As if on the screen for longer than [`QUIET`].
    fn seen(mut d: Dialog) -> Dialog {
        d.view(AREA);
        d.quiet_since = Instant::now().checked_sub(QUIET);
        d
    }

    fn text(d: &mut Dialog) -> String {
        let lines = d.view(AREA).lines.into_iter();
        lines
            .map(|l| l.spans.into_iter().map(|s| s.0).collect::<String>() + "\n")
            .collect()
    }

    fn press(d: &mut Dialog, key: Key) -> Outcome {
        d.key(&KeyInput::new(key))
    }

    fn granted(o: Outcome) -> Option<(bool, bool)> {
        match o {
            Outcome::Answer { response, always } => {
                Some((response != DialogResponse::Cancel, always))
            }
            _ => None,
        }
    }

    /// The answer of a click on the `n`th thing of the box that reads `what`,
    /// as the shell passes it on.
    fn click(d: &mut Dialog, what: &str) -> Outcome {
        let overlay = d.view(AREA);
        for line in &overlay.lines {
            let text: String = line.spans.iter().map(|s| s.0.as_str()).collect();
            if let (Some(at), &Hit::Dialog(p)) = (text.find(what), &line.hit) {
                d.at_column(overlay.rect.col + text[..at].chars().count() as u32);
                return d.press(p);
            }
        }
        panic!("no {what} to click in {}", self::text(d));
    }

    fn response(o: Outcome) -> Option<DialogResponse> {
        match o {
            Outcome::Answer { response, .. } => Some(response),
            _ => None,
        }
    }

    #[test]
    fn a_form_fields_picker_is_used_at_once() {
        let item = |label: &str| cs_api::ChoiceItem {
            label: label.into(),
            ..Default::default()
        };
        let kind = DialogKind::Choose {
            items: vec![item("Apple"), item("Lime")],
            multiple: false,
        };
        let mut d = dialog(kind.clone(), Path::new("/"));
        assert!(text(&mut d).contains("Choose"));
        assert!(text(&mut d).contains("For: words"));
        assert!(response(click(&mut d, "Lime")) == Some(DialogResponse::Chosen(vec![1])));
        let mut d = dialog(kind, Path::new("/"));
        press(&mut d, Key::Down);
        assert!(response(press(&mut d, Key::Enter)) == Some(DialogResponse::Chosen(vec![1])));

        let date = DialogKind::Value {
            of: ValueKind::Date,
            value: "2026-12-24".into(),
            min: String::new(),
            max: String::new(),
        };
        let mut d = dialog(date, Path::new("/"));
        assert!(text(&mut d).contains("December 2026"));
        click(&mut d, "17");
        assert!(
            response(click(&mut d, "OK"))
                == Some(DialogResponse::Accept(Some("2026-12-17".into())))
        );
        assert!(response(press(&mut d, Key::Escape)) == Some(DialogResponse::Cancel));
    }

    fn camera() -> Dialog {
        dialog(
            DialogKind::Permission(vec![Permission::Camera]),
            Path::new("/"),
        )
    }

    #[test]
    fn a_permission_takes_more_than_enter() {
        assert_eq!(
            granted(press(&mut seen(camera()), Key::Enter)),
            Some((false, false))
        );
        assert_eq!(
            granted(press(&mut seen(camera()), Key::Escape)),
            Some((false, false))
        );
        for (downs, want) in [(1, (true, false)), (2, (true, true)), (3, (false, true))] {
            let mut d = seen(camera());
            for _ in 0..downs {
                assert_eq!(granted(press(&mut d, Key::Down)), None);
            }
            assert_eq!(granted(press(&mut d, Key::Enter)), Some(want));
        }
        let mut d = seen(camera());
        for c in "ayo xAY".chars() {
            assert_eq!(granted(press(&mut d, Key::Char(c))), None, "{c}");
        }
    }

    #[test]
    fn what_was_meant_for_the_page_answers_nothing() {
        let allow = Press::Choice(1);
        let mut d = camera();
        assert_eq!(granted(d.press(allow)), None, "not on the screen yet");
        d.view(AREA);
        for _ in 0..3 {
            assert_eq!(granted(press(&mut d, Key::Down)), None);
            assert_eq!(granted(d.press(allow)), None);
        }
        assert_eq!(d.choice, 0);
        // each of them started the wait again
        d.quiet_since = Instant::now().checked_sub(QUIET);
        assert_eq!(granted(d.press(allow)), Some((true, false)));
        // and so does coming back to the tab
        let mut d = seen(camera());
        press(&mut d, Key::Down);
        d.hidden();
        d.view(AREA);
        assert_eq!(granted(press(&mut d, Key::Enter)), None);
        // a script's own dialog may be answered at once
        let mut d = dialog(DialogKind::Confirm, Path::new("/"));
        assert_eq!(granted(press(&mut d, Key::Enter)), Some((true, false)));
    }

    #[test]
    fn only_our_questions_reach_the_toolbar() {
        let long = "x\n".repeat(200);
        for kind in [
            DialogKind::Alert,
            DialogKind::Confirm,
            DialogKind::Prompt {
                default: long.clone(),
            },
        ] {
            let mut d = dialog(kind, Path::new("/"));
            d.req.message = long.clone();
            for rows in [1, 5, 27] {
                let r = d.view(Area { rows, ..AREA }).rect;
                assert!(r.row >= AREA.top && r.row + r.h <= AREA.top + rows, "{r:?}");
            }
        }
        let again = DialogKind::SignIn {
            proxy: false,
            again: true,
        };
        for kind in [DialogKind::Permission(vec![Permission::Camera]), again] {
            assert_eq!(dialog(kind, Path::new("/")).view(AREA).rect.row, 1);
        }
    }

    #[test]
    fn a_question_says_who_asks() {
        let mut d = camera();
        d.req.origin = "https://ads.example".into();
        let mut d = Dialog::new(d.req, "https://news.example/a", false, Path::new("/"));
        let t = text(&mut d);
        assert!(t.contains("Permission — https://ads.example"), "{t}");
        assert!(t.contains("inside https://news.example"), "{t}");
        assert!(t.contains("use your camera"), "{t}");
    }

    #[test]
    fn signing_in() {
        let kind = |again| DialogKind::SignIn {
            proxy: false,
            again,
        };
        let mut d = seen(dialog(kind(true), Path::new("/")));
        let t = text(&mut d);
        for want in ["It says: words", "not encrypted", "did not accept"] {
            assert!(t.contains(want), "{want}: {t}");
        }
        d.paste("me");
        press(&mut d, Key::Enter);
        d.paste("secret");
        let t = text(&mut d);
        assert!(t.contains("••••••") && !t.contains("secret"), "{t}");
        let Outcome::Answer { response, .. } = press(&mut d, Key::Enter) else {
            panic!("no answer")
        };
        let want = DialogResponse::SignIn {
            user: "me".into(),
            password: "secret".into(),
        };
        assert!(response == want);
        d.req.origin = "https://a.example".into();
        assert!(!text(&mut d).contains("not encrypted"));
        assert!(private("http://localhost:80/") && private("http://127.0.0.1/"));
        assert!(!private("http://localhost.example/"));
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cellsurf-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        for f in ["a b.txt", "c;d.txt", ".hidden", "sub/inner.txt"] {
            std::fs::write(dir.join(f), "").unwrap();
        }
        dir
    }

    fn files(o: Outcome) -> Option<Vec<PathBuf>> {
        match o {
            Outcome::Answer {
                response: DialogResponse::Files(f),
                ..
            } => Some(f),
            _ => None,
        }
    }

    #[test]
    fn picking_files() {
        let dir = folder("pick");
        let open = |pick| seen(dialog(DialogKind::Files(pick), &dir));
        let mut d = open(Pick::File);
        let t = text(&mut d);
        assert!(t.contains("sub/") && t.contains("a b.txt"), "{t}");
        assert!(!t.contains(".hidden"), "{t}");
        // nothing is chosen by Enter alone
        assert!(files(press(&mut d, Key::Enter)).is_none());
        // into the folder, and the file in it
        press(&mut d, Key::Down);
        assert!(files(press(&mut d, Key::Enter)).is_none());
        assert!(text(&mut d).contains("inner.txt"));
        press(&mut d, Key::Down);
        let inner = dir.join("sub/inner.txt");
        assert!(files(press(&mut d, Key::Enter)) == Some(vec![inner]));
        // by typing part of a name
        let mut d = open(Pick::File);
        d.paste("B.t");
        assert!(!text(&mut d).contains("c;d.txt"));
        press(&mut d, Key::Tab);
        assert!(files(press(&mut d, Key::Enter)) == Some(vec![dir.join("a b.txt")]));
        // several
        let mut d = open(Pick::Files);
        press(&mut d, Key::Down);
        press(&mut d, Key::Down);
        press(&mut d, Key::Tab);
        let both = vec![dir.join("a b.txt"), dir.join("c;d.txt")];
        assert!(files(press(&mut d, Key::Enter)) == Some(both));
        // a folder
        let mut d = open(Pick::Folder);
        assert!(!text(&mut d).contains("a b.txt"));
        assert!(files(press(&mut d, Key::Enter)) == Some(vec![dir.clone()]));
        // replacing a file takes a second Enter
        let mut d = open(Pick::Save(dir.join("a b.txt")));
        assert!(files(press(&mut d, Key::Enter)).is_none());
        assert!(text(&mut d).contains("exists"));
        assert!(files(press(&mut d, Key::Enter)) == Some(vec![dir.join("a b.txt")]));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn typed_paths() {
        let dir = folder("typed");
        let (a, b) = (dir.join("a b.txt"), dir.join("c;d.txt"));
        let elsewhere = Path::new("/");
        let get = |typed: &str, pick| paths(typed, &pick, elsewhere, Some(&dir));
        let (a_name, b_name) = (a.to_str().unwrap(), b.to_str().unwrap());
        for typed in [
            a_name.to_string(),
            format!(" {a_name} "),
            format!("'{a_name}'"),
            a_name.replace(' ', "\\ "),
            "~/a b.txt".into(),
        ] {
            assert_eq!(get(&typed, Pick::File), Ok(vec![a.clone()]), "{typed}");
        }
        assert_eq!(get(b_name, Pick::Files), Ok(vec![b.clone()]));
        let twice = format!("{a_name}; ~/a b.txt;");
        assert_eq!(get(&twice, Pick::Files), Ok(vec![a.clone(), a.clone()]));
        let save = || Pick::Save(PathBuf::new());
        assert_eq!(get("~/new", save()), Ok(vec![dir.join("new")]));
        assert!(get("~/no/new", save()).is_err());
        assert!(get("~/none", Pick::File).is_err());
        assert!(get(a_name, Pick::Folder).is_err());
        assert!(get(" ", Pick::File).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn decisions_last() {
        let path = std::env::temp_dir().join(format!("cellsurf-decide-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let site = "https://a.example";
        let mut d = Decisions::load(Some(path.clone()));
        d.set(site, Permission::Camera, true);
        d.set(site, Permission::Location, true);
        d.set(site, Permission::Camera, false);
        let mut d = Decisions::load(Some(path.clone()));
        assert!(d.get(site, Permission::Camera) == Some(false));
        assert!(d.get(site, Permission::Location) == Some(true));
        assert!(d.get("http://a.example", Permission::Location).is_none());
        d.remove(0);
        assert!(Decisions::load(Some(path.clone())).items == d.items);
        assert_eq!(d.items.len(), 1);
        std::fs::remove_file(&path).unwrap();
    }
}
