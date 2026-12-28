//! `:watch`: while cellsurf runs, watched pages are loaded again now and
//! then, one at a time, in a tab that is never shown.

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use cs_api::{DialogResponse, Tab, TabEvent};
use cs_term::width::truncate;

use super::{guard, List, Menu, MenuAction, Shell};
use crate::watch::{self, Watch};

/// How often the file is looked at for a page that is due.
const LOOK: Duration = Duration::from_secs(5);
/// How long a page has after loading to fill itself in, and in all.
const SETTLE: Duration = Duration::from_secs(3);
const PATIENCE: Duration = Duration::from_secs(40);
const MAX_WATCHES: usize = 20;
const MAX_CHANGES: usize = 200;

/// A look at a page that is under way.
struct Check {
    tab: Box<dyn Tab>,
    url: String,
    reader: bool,
    started: Instant,
    loaded: Option<Instant>,
    /// The script that reads the page.
    script: Option<u64>,
}

#[derive(Default)]
pub(super) struct Watching {
    check: Option<Check>,
    next: Option<Instant>,
    /// Pages with changes the user has not seen.
    pub(super) unseen: usize,
}

fn file() -> PathBuf {
    crate::paths::data_dir().join("watched")
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| d.as_secs())
}

impl Shell {
    fn save_watches(&mut self, all: &[Watch]) {
        self.watching.unseen = all.iter().filter(|w| w.unseen).count();
        self.chrome_dirty = true;
        if let Err(e) = watch::save(&file(), all) {
            self.flash_error(format!("can't save the watched pages: {e}"));
        }
    }

    /// `:watch [MINUTES] [reader]`: watch the page in front.
    pub(super) fn watch_command(&mut self, arg: &str) {
        let (mut minutes, mut reader) = (watch::USUAL_MINUTES, false);
        for word in arg.split_whitespace() {
            match word.parse() {
                Ok(n) => minutes = watch::MIN_MINUTES.max(n),
                Err(_) if word == "reader" => reader = true,
                Err(_) => return self.flash_error("usage: :watch [MINUTES] [reader]"),
            }
        }
        let t = &self.tabs[self.active];
        let url = t.url.clone();
        let engine = t.tab.engine_name().to_string();
        if t.private || self.private_mode {
            return self.flash_error("a private page isn't kept, so it can't be watched");
        }
        let kind = ["http://", "https://", "file://"];
        if !kind.iter().any(|k| url.starts_with(k)) || url.chars().any(char::is_control) {
            return self.flash_error("only web pages and files can be watched");
        }
        let mut all = watch::load(&file());
        all.retain(|w| w.url != url);
        if all.len() >= MAX_WATCHES {
            return self.flash_error("that is too many pages to watch (:watches, then x)");
        }
        all.push(Watch {
            url,
            engine,
            minutes,
            reader,
            ..Watch::default()
        });
        self.flash(format!("watching this page every {minutes} min (:watches)"));
        self.save_watches(&all);
        self.watching.next = None;
    }

    /// `:unwatch`: stop watching the page in front.
    pub(super) fn unwatch_command(&mut self) {
        let url = self.tab().url.clone();
        let mut all = watch::load(&file());
        let n = all.len();
        all.retain(|w| w.url != url);
        if all.len() == n {
            return self.flash("this page isn't watched");
        }
        self.save_watches(&all);
        self.flash("no longer watching this page");
    }

    pub(super) fn delete_watch(&mut self, i: usize) {
        let mut all = watch::load(&file());
        if i < all.len() {
            all.remove(i);
            self.save_watches(&all);
        }
    }

    fn watch_menu(&mut self, title: &str, items: Vec<(String, MenuAction)>, list: Option<List>) {
        self.menu = Some(Menu {
            title: title.into(),
            items,
            selected: 0,
            anchor: None,
            list,
            scroll: 0,
        });
        self.overlay_dirty = true;
        self.chrome_dirty = true;
    }

    /// `:watches`
    pub(super) fn show_watches(&mut self) {
        let all = watch::load(&file());
        if all.is_empty() {
            return self.flash("no page is watched (:watch on a page)");
        }
        let line = |(i, w): (usize, &Watch)| {
            let state = match (w.unseen, w.failed) {
                (true, _) => "CHANGED  ",
                (false, true) => "couldn't load  ",
                _ => "",
            };
            let url = guard::address_line(&w.url, 60);
            let text = format!("{state}{url}  · every {} min", w.minutes);
            (text, MenuAction::Watch(i))
        };
        let items = all.iter().enumerate().map(line).collect();
        let title = " Watched pages — Enter what changed · x stop watching · Esc close ";
        self.watch_menu(title, items, Some(List::Watches));
    }

    /// What changed on the `i`th watched page; without changes, the page.
    pub(super) fn show_changes(&mut self, i: usize) {
        let mut all = watch::load(&file());
        let Some(w) = all.get_mut(i) else { return };
        let url = w.url.clone();
        w.unseen = false;
        let changes = w.changes.clone();
        self.save_watches(&all);
        if changes.is_empty() {
            return self.menu_action(MenuAction::Open(url));
        }
        let open = format!("open {}", guard::address_line(&url, 60));
        let lines = changes.into_iter().map(|c| truncate(&c, 200).to_string());
        let items = std::iter::once(open).chain(lines);
        let items = items.map(|t| (t, MenuAction::Open(url.clone())));
        let title = " What changed — Enter open the page · Esc close ";
        self.watch_menu(title, items.collect(), None);
    }

    /// Called from the main loop: go on with a look at a page, or start one.
    pub(super) fn watch_tick(&mut self) {
        if self.private_mode {
            return;
        }
        if self.watching.check.is_some() {
            return self.watch_progress();
        }
        if self.watching.next.is_some_and(|t| Instant::now() < t) {
            return;
        }
        self.watching.next = Some(Instant::now() + LOOK);
        let mut all = watch::load(&file());
        let unseen = all.iter().filter(|w| w.unseen).count();
        if unseen != self.watching.unseen {
            self.watching.unseen = unseen;
            self.chrome_dirty = true;
        }
        let now = now();
        let due = |w: &&mut Watch| now.abs_diff(w.checked) >= w.minutes.saturating_mul(60);
        let Some(w) = all.iter_mut().find(due) else {
            return;
        };
        // (noted first: a look that fails waits its turn like any other,
        // and another cellsurf leaves this one alone)
        w.checked = now;
        let (url, engine, reader) = (w.url.clone(), w.engine.clone(), w.reader);
        self.save_watches(&all);
        let i = match self.engine_index(&engine) {
            Ok(i) => i,
            Err(e) => return self.flash_error(e),
        };
        self.restored(&url, &engine);
        let vp = self.viewport();
        match self.engines[i].create_tab(&url, vp) {
            Ok(mut tab) => {
                // (no dialogs, no painting)
                tab.set_active(false);
                self.watching.check = Some(Check {
                    tab,
                    url,
                    reader,
                    started: Instant::now(),
                    loaded: None,
                    script: None,
                });
            }
            Err(e) => self.flash_error(format!("can't check {url}: {e}")),
        }
    }

    fn watch_progress(&mut self) {
        let Some(c) = self.watching.check.as_mut() else {
            return;
        };
        let (mut answer, mut saved, mut crashed) = (None, None, false);
        for ev in c.tab.poll_events() {
            match ev {
                TabEvent::LoadingState { loading, .. } => {
                    c.loaded = (!loading).then(Instant::now);
                }
                TabEvent::Dialog(d) => c.tab.respond_dialog(d.id, DialogResponse::Cancel),
                TabEvent::Download(d) if d.complete => saved = Some(d.path),
                TabEvent::JsResult { id, result } if c.script == Some(id) => {
                    answer = Some(result);
                }
                TabEvent::Crashed(_) => crashed = true,
                _ => {}
            }
        }
        c.tab.take_damage();
        if let Some(path) = saved {
            // (the address has turned into a file: nobody asked for a copy
            // of it every few minutes)
            let _ = std::fs::remove_file(path);
            let url = c.url.clone();
            self.end_check();
            let mut all = watch::load(&file());
            all.retain(|w| w.url != url);
            self.save_watches(&all);
            let url = guard::address_line(&url, 60);
            return self.flash_error(format!("stopped watching {url}: it is a file, not a page"));
        }
        if let Some(answer) = answer {
            return self.watch_done(answer.ok());
        }
        if crashed || c.started.elapsed() > PATIENCE {
            return self.watch_done(None);
        }
        if c.script.is_none() && c.loaded.is_some_and(|t| t.elapsed() >= SETTLE) {
            if c.tab.failed() {
                return self.watch_done(None);
            }
            for script in crate::print::page_scripts("text", c.reader) {
                c.script = Some(c.tab.eval_js(&script));
            }
        }
    }

    fn end_check(&mut self) -> Option<String> {
        let mut c = self.watching.check.take()?;
        c.tab.close();
        Some(c.url)
    }

    /// A look is over: compare what it read, if anything.
    fn watch_done(&mut self, answer: Option<String>) {
        let Some(url) = self.end_check() else { return };
        let mut all = watch::load(&file());
        // (the user may have stopped watching it meanwhile)
        let Some(w) = all.iter_mut().find(|w| w.url == url) else {
            return;
        };
        let new = answer.map(|a| watch::lines(&a)).unwrap_or_default();
        w.failed = new.is_empty();
        let mut told = None;
        if w.text.is_empty() {
            w.text = new;
        } else if !new.is_empty() {
            let changed = watch::changes(&w.text, &new);
            let first = changed.iter().find(|c| c.starts_with('+'));
            if let Some(first) = first.or(changed.first()) {
                told = Some(guard::notification(&url, "page changed", first));
                if !w.unseen {
                    w.changes.clear();
                }
                w.changes.extend(changed);
                let over = w.changes.len().saturating_sub(MAX_CHANGES);
                w.changes.drain(..over);
                w.unseen = true;
                w.text = new;
            }
        }
        self.save_watches(&all);
        if let Some(text) = told {
            // to the desktop, if the terminal passes it on
            let osc = format!("\x1b]9;{text}\x1b\\");
            self.session.borrow().write(osc.as_bytes());
            self.flash(format!("{text} (:watches)"));
        }
    }
}
