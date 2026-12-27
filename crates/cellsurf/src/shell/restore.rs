//! The tabs of the last run: written down as they change, so that they come
//! back after quitting, and after a crash. A restored tab loads only when it
//! is first shown.
//!
//! `~/.cellsurf/session` holds the tabs as they are, `session.previous` those
//! found at the last start (`:restore`). Private tabs are in neither.

use std::fs;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cs_api::{
    DialogResponse, Frame, FrameGuard, KeyInput, MouseInput, Rect, Tab, TabEvent, Viewport,
};

use super::{is_start_page, start_page, zoom_factor, Shell, TabEntry};

/// The most tabs that are kept, and the longest address.
const MAX_TABS: usize = 200;
const MAX_URL: usize = 64 << 10;
const MAX_TITLE: usize = 300;
/// The most of a session file that is read.
const MAX_FILE: u64 = 16 << 20;

/// Stands for the start page, which is made anew.
const START: &str = "cellsurf:start";

/// A run that lasts this long with its tabs back has survived them.
const SETTLED_AFTER: Duration = Duration::from_secs(10);
/// Tabs that ended this many runs in a row before that are left closed.
const MAX_UNSETTLED: u32 = 2;
/// How often a changing session is written, at most.
const SAVE_EVERY: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq)]
pub struct SavedTab {
    pub engine: &'static str,
    pub zoom: f32,
    pub url: String,
    pub title: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Saved {
    pub tabs: Vec<SavedTab>,
    pub active: usize,
    /// Runs in a row that reopened these and did not last.
    pub unsettled: u32,
}

fn engine_name(name: &str) -> &'static str {
    if name == "cef" {
        "cef"
    } else {
        "native"
    }
}

/// The address to write down for a tab, if it is one to come back to.
fn keep_url(url: &str) -> Option<&str> {
    if is_start_page(url) {
        return Some(START);
    }
    let gone = |scheme: &str| url.starts_with(scheme);
    let skip = url.is_empty() || url == "about:blank" || gone("blob:") || gone("javascript:");
    (!skip && url.len() <= MAX_URL && !url.chars().any(char::is_control)).then_some(url)
}

impl Saved {
    fn parse(text: &str) -> Saved {
        let mut s = Saved::default();
        for line in text.lines() {
            let mut parts = line.split('\t');
            let number = |v: Option<&str>| v.and_then(|v| v.parse().ok()).unwrap_or(0);
            match parts.next() {
                Some("active") => s.active = number(parts.next()) as usize,
                Some("unsettled") => s.unsettled = number(parts.next()),
                Some("tab") if s.tabs.len() < MAX_TABS => {
                    let (Some(engine), Some(zoom), Some(url)) =
                        (parts.next(), parts.next(), parts.next())
                    else {
                        continue;
                    };
                    let title = parts.next().unwrap_or("");
                    if url.is_empty() || url.len() > MAX_URL {
                        continue;
                    }
                    s.tabs.push(SavedTab {
                        engine: engine_name(engine),
                        zoom: zoom_factor(zoom.parse().unwrap_or(1.0)),
                        url: url.to_string(),
                        title: title.to_string(),
                    });
                }
                _ => {}
            }
        }
        s.active = s.active.min(s.tabs.len().saturating_sub(1));
        s
    }

    fn to_text(&self) -> String {
        let mut out = format!("active\t{}\nunsettled\t{}\n", self.active, self.unsettled);
        for t in &self.tabs {
            let title: String = t.title.chars().take(MAX_TITLE).collect();
            let title = cs_term::text::safe_text(&title);
            let title = title.replace(['\t', '\n', '\r'], " ");
            out += &format!("tab\t{}\t{}\t{}\t{title}\n", t.engine, t.zoom, t.url);
        }
        out
    }

    /// More than start pages: worth reopening.
    fn worth_keeping(&self) -> bool {
        self.tabs.iter().any(|t| t.url != START)
    }
}

/// The session files. One cellsurf at a time has them.
pub struct Store {
    dir: PathBuf,
    /// Locked while this is open.
    _lock: fs::File,
    written: String,
}

impl Store {
    /// None when another cellsurf has them.
    pub fn open(dir: &Path) -> Option<Store> {
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(dir.join("session.lock"))
            .ok()?;
        // SAFETY: the descriptor is open, and stays so while `lock` lives.
        let got = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        (got == 0).then(|| Store {
            dir: dir.to_path_buf(),
            _lock: lock,
            written: String::new(),
        })
    }

    fn read(&self, name: &str) -> Saved {
        let path = self.dir.join(name);
        match fs::metadata(&path) {
            Ok(m) if m.is_file() && m.len() <= MAX_FILE => {}
            _ => return Saved::default(),
        }
        Saved::parse(&String::from_utf8_lossy(
            &fs::read(path).unwrap_or_default(),
        ))
    }

    /// Replace the file `name` in one step: a crash leaves the old one or the
    /// new one.
    fn replace(&self, name: &str, text: &str) -> std::io::Result<()> {
        let tmp = self.dir.join(format!("{name}.tmp"));
        let mut f = fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(text.as_bytes())?;
        fs::rename(tmp, self.dir.join(name))
    }

    fn write(&mut self, s: &Saved) {
        let text = s.to_text();
        if text != self.written && self.replace("session", &text).is_ok() {
            self.written = text;
        }
    }
}

/// A tab that has not been shown since it was restored: its address, and no
/// page yet.
struct Asleep {
    engine: &'static str,
    url: String,
    frame: Frame,
}

impl Tab for Asleep {
    fn engine_name(&self) -> &'static str {
        self.engine
    }
    fn url(&self) -> String {
        self.url.clone()
    }
    fn title(&self) -> String {
        String::new()
    }
    fn navigate(&mut self, url: &str) {
        self.url = url.to_string();
    }
    fn go_back(&mut self) {}
    fn go_forward(&mut self) {}
    fn reload(&mut self, _: bool) {}
    fn stop(&mut self) {}
    fn resize(&mut self, _: Viewport) {}
    fn set_active(&mut self, _: bool) {}
    fn mouse(&mut self, _: &MouseInput) {}
    fn key(&mut self, _: &KeyInput) {}
    fn insert_text(&mut self, _: &str) {}
    fn set_zoom(&mut self, _: f32) {}
    fn zoom(&self) -> f32 {
        1.0
    }
    fn find(&mut self, _: &str, _: bool, _: bool) {}
    fn stop_find(&mut self, _: bool) {}
    fn eval_js(&mut self, _: &str) -> u64 {
        0
    }
    fn request_hints(&mut self) {}
    fn respond_dialog(&mut self, _: u64, _: DialogResponse) {}
    fn frame(&self) -> FrameGuard<'_> {
        Box::new(&self.frame)
    }
    fn take_damage(&mut self) -> Vec<Rect> {
        Vec::new()
    }
    fn poll_events(&mut self) -> Vec<TabEvent> {
        Vec::new()
    }
    fn close(&mut self) {}
}

/// The shell's side of it.
pub struct Session {
    store: Store,
    /// Something to write.
    pub dirty: bool,
    saved_at: Instant,
    unsettled: u32,
    started: Instant,
}

impl Shell {
    /// Take the session files in `dir`, and reopen their tabs, unless
    /// `restore = no`. True if any were: none is loaded yet, and the one to
    /// show is the active one.
    pub(super) fn open_session(&mut self, dir: &Path) -> bool {
        let Some(store) = Store::open(dir) else {
            return false;
        };
        let saved = store.read("session");
        // (a run that showed only the start page leaves the older one be)
        if saved.worth_keeping() {
            let _ = store.replace("session.previous", &saved.to_text());
        }
        self.session_file = Some(Session {
            store,
            dirty: true,
            saved_at: Instant::now() - SAVE_EVERY,
            unsettled: 0,
            started: Instant::now(),
        });
        if self.config.flag("restore") == Some(false) || !saved.worth_keeping() {
            return false;
        }
        if saved.unsettled >= MAX_UNSETTLED {
            self.flash_error("tabs not reopened: cellsurf stopped twice with them (:restore)");
            return false;
        }
        self.add_asleep(&saved);
        self.active = saved.active;
        if let Some(s) = self.session_file.as_mut() {
            s.unsettled = saved.unsettled + 1;
        }
        // written before any of it loads: if that kills us, it is counted
        self.write_session();
        true
    }

    /// Put the saved tabs after those there are, not loaded.
    fn add_asleep(&mut self, saved: &Saved) {
        for t in &saved.tabs {
            let url = if t.url == START {
                start_page(&self.bookmarks)
            } else {
                t.url.clone()
            };
            let tab = Box::new(Asleep {
                engine: t.engine,
                url: url.clone(),
                frame: Frame::new(1, 1),
            });
            let mut entry = TabEntry::new(tab, &url, t.zoom);
            entry.title = t.title.clone();
            entry.loading = false;
            entry.asleep = true;
            self.tabs.push(entry);
        }
    }

    /// Load the page of tab `i`, if it has none yet.
    pub(super) fn wake(&mut self, i: usize) {
        if !self.tabs[i].asleep {
            return;
        }
        let url = self.tabs[i].url.clone();
        let saved = self.tabs[i].tab.engine_name();
        let fallback = self.default_engine.clone();
        let vp = self.viewport();
        let mut made = None;
        for engine in [saved, fallback.as_str()] {
            let tab = self.engine_index(engine).and_then(|e| {
                self.engines[e].restored(&url);
                self.engines[e].create_tab(&url, vp)
            });
            match tab {
                Ok(t) => {
                    made = Some(t);
                    break;
                }
                Err(e) => self.flash_error(format!("cannot open tab: {e}")),
            }
        }
        let Some(mut tab) = made else {
            return;
        };
        tab.set_zoom(self.tabs[i].zoom);
        tab.set_text_cells(self.renderer.text_cells());
        let entry = &mut self.tabs[i];
        entry.tab = tab;
        entry.asleep = false;
        entry.loading = true;
    }

    /// What there is to write: every tab but the private ones.
    fn saved_tabs(&self) -> Saved {
        let mut s = Saved::default();
        for (i, t) in self.tabs.iter().enumerate() {
            if t.private || s.tabs.len() >= MAX_TABS {
                continue;
            }
            let Some(url) = keep_url(&t.url) else {
                continue;
            };
            if i <= self.active {
                s.active = s.tabs.len();
            }
            s.tabs.push(SavedTab {
                engine: engine_name(t.tab.engine_name()),
                zoom: t.zoom,
                url: url.to_string(),
                title: t.title.clone(),
            });
        }
        s
    }

    /// Write the session if it changed; `quitting`, or not right after the
    /// last time.
    pub(super) fn save_session(&mut self, quitting: bool) {
        let Some(s) = self.session_file.as_mut() else {
            return;
        };
        if s.unsettled > 0 && (quitting || s.started.elapsed() >= SETTLED_AFTER) {
            s.unsettled = 0;
            s.dirty = true;
        }
        if !quitting && (!s.dirty || s.saved_at.elapsed() < SAVE_EVERY) {
            return;
        }
        self.write_session();
    }

    fn write_session(&mut self) {
        let mut saved = self.saved_tabs();
        let Some(s) = self.session_file.as_mut() else {
            return;
        };
        saved.unsettled = s.unsettled;
        s.store.write(&saved);
        s.dirty = false;
        s.saved_at = Instant::now();
    }

    pub(super) fn session_changed(&mut self) {
        if let Some(s) = self.session_file.as_mut() {
            s.dirty = true;
        }
    }

    /// `:restore`: the tabs found at the last start, once more.
    pub(super) fn restore_previous(&mut self) {
        let Some(s) = self.session_file.as_ref() else {
            return self.flash_error("no saved session here");
        };
        let mut saved = s.store.read("session.previous");
        saved.tabs.retain(|t| t.url != START);
        if saved.tabs.is_empty() {
            return self.flash("no earlier tabs to reopen");
        }
        let first = self.tabs.len();
        self.add_asleep(&saved);
        self.switch_tab(first);
        self.flash(format!("reopened {} tabs", saved.tabs.len()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(url: &str, title: &str) -> SavedTab {
        SavedTab {
            engine: "native",
            zoom: 1.25,
            url: url.into(),
            title: title.into(),
        }
    }

    #[test]
    fn a_session_reads_back() {
        let s = Saved {
            tabs: vec![tab("https://a.example/", "A"), tab(START, "")],
            active: 1,
            unsettled: 1,
        };
        assert_eq!(Saved::parse(&s.to_text()), s);
        // a title can't add a line
        let odd = Saved {
            tabs: vec![tab("https://a.example/", "x\ny\tz\u{1b}")],
            ..s
        };
        let back = Saved::parse(&odd.to_text());
        assert_eq!((back.tabs.len(), back.active), (1, 0));
    }

    #[test]
    fn a_damaged_session_file_reads_as_far_as_it_can() {
        let text = "junk\nactive\t99\ntab\tnative\nunsettled\t-1\ntab\tx\tNaN\thttps://a.example/\n\u{0}\ntab\tcef\t999999\tfile:///x\tT\textra";
        let s = Saved::parse(text);
        assert_eq!(s.tabs.len(), 2);
        assert_eq!((s.active, s.unsettled), (1, 0));
        assert_eq!((s.tabs[0].engine, s.tabs[0].zoom), ("native", 1.0));
        assert_eq!((s.tabs[1].engine, s.tabs[1].zoom), ("cef", 5.0));
        let many = "tab\tnative\t1\thttps://a.example/\n".repeat(3 * MAX_TABS);
        assert_eq!(Saved::parse(&many).tabs.len(), MAX_TABS);
    }

    #[test]
    fn some_addresses_are_not_come_back_to() {
        for url in [
            "",
            "about:blank",
            "blob:https://a.example/1",
            "javascript:void 0",
        ] {
            assert_eq!(keep_url(url), None, "{url}");
        }
        assert_eq!(keep_url(&"x".repeat(MAX_URL + 1)), None);
        assert_eq!(keep_url("file:///tmp/a"), Some("file:///tmp/a"));
    }

    #[test]
    fn one_cellsurf_has_the_session() {
        let dir = std::env::temp_dir().join(format!("cellsurf-session-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let first = Store::open(&dir).unwrap();
        assert!(Store::open(&dir).is_none());
        drop(first);
        assert!(Store::open(&dir).is_some());
        fs::remove_dir_all(dir).unwrap();
    }
}
