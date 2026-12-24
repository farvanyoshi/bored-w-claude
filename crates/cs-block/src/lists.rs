//! The lists: read from disk, downloaded when they are old, and the file of
//! sites that are left alone. None is part of the program.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use cs_net::http::{Client, Request};
use cs_net::url::Url;

use crate::{Blocker, Filter};

/// EasyList (ads) and EasyPrivacy (trackers), by the EasyList authors,
/// <https://easylist.to/>, GPL 3 or later, or CC BY-SA 3.0 or later.
pub const DEFAULT_LISTS: [&str; 2] = [
    "https://easylist.to/easylist/easylist.txt",
    "https://easylist.to/easylist/easyprivacy.txt",
];

/// The user's own rules, beside the downloaded lists.
const OWN_RULES: &str = "my-rules.txt";
const OFF_SITES: &str = "off-sites";
/// How often the lists ask to be fetched again.
const OLD: Duration = Duration::from_secs(4 * 24 * 3600);
const MAX_LIST: usize = 32 << 20;

/// Where the list at `url` is kept.
fn file_for(dir: &Path, url: &str) -> PathBuf {
    let hash = url.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)
    });
    let name = url.split(['?', '#']).next().unwrap_or_default();
    let name: String = name
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(32)
        .collect();
    dir.join(format!("{name}-{hash:016x}.txt"))
}

fn read(dir: &Path, sources: &[String]) -> Filter {
    let files = sources.iter().map(|u| file_for(dir, u));
    let texts: Vec<String> = files
        .chain([dir.join(OWN_RULES)])
        .filter_map(|f| std::fs::read(f).ok())
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .collect();
    Filter::new(texts.iter().map(String::as_str))
}

fn old(file: &Path) -> bool {
    let age = std::fs::metadata(file)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok());
    age.is_none_or(|a| a > OLD)
}

/// Write `text` where no reader can see half of it.
fn replace(file: &Path, text: &[u8]) -> io::Result<()> {
    let tmp = file.with_extension(format!("new-{}", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, file)
}

fn download(url: &str, file: &Path) -> Result<(), String> {
    let mut client = Client::new();
    client.max_body = MAX_LIST;
    let request = Request::get(Url::parse(url).map_err(|e| e.to_string())?);
    let answer = client.fetch(request).map_err(|e| e.message)?;
    if answer.status != 200 {
        return Err(format!("{url}: status {}", answer.status));
    }
    // (not a portal's sign-in page in place of the list)
    let head = &answer.body[..answer.body.len().min(64)];
    let page = head.trim_ascii_start().starts_with(b"<");
    if page || Filter::new([&*String::from_utf8_lossy(&answer.body)]).is_empty() {
        return Err(format!("{url}: not a filter list"));
    }
    replace(file, &answer.body).map_err(|e| format!("{}: {e}", file.display()))
}

fn load_off(dir: &Path) -> HashSet<String> {
    let text = std::fs::read_to_string(dir.join(OFF_SITES)).unwrap_or_default();
    let lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    lines.map(str::to_string).collect()
}

pub(crate) fn save_off(dir: &Path, off: &HashSet<String>) -> io::Result<()> {
    let mut sites: Vec<&str> = off.iter().map(String::as_str).collect();
    sites.sort_unstable();
    let text: String = sites.iter().map(|s| format!("{s}\n")).collect();
    std::fs::create_dir_all(dir)?;
    replace(&dir.join(OFF_SITES), text.as_bytes())
}

impl Blocker {
    /// Block by the lists from `sources` kept in `dir`, and by the rules in
    /// `my-rules.txt` there. In the background: read what is there, and with
    /// `fetch` download what is missing or old. While blocking is off
    /// ([`Blocker::set_on`]) nothing is read until it is turned on.
    pub fn start(&'static self, dir: PathBuf, sources: Vec<String>, fetch: bool) {
        let mut s = self.lock();
        s.off = load_off(&dir);
        s.dir = Some(dir);
        s.sources = sources;
        s.fetch = fetch;
        let on = s.on;
        s.loading = on;
        self.note_active(&s);
        drop(s);
        if on {
            self.run(true, fetch, false);
        }
    }

    /// Download every list anew, in the background.
    pub fn update(&'static self) {
        let may = self.lock().fetch;
        if may {
            self.run(false, true, true);
        }
    }

    pub(crate) fn run(&'static self, load: bool, fetch: bool, all: bool) {
        let (dir, sources) = {
            let mut s = self.lock();
            let Some(dir) = s.dir.clone() else { return };
            let busy = s.updating;
            s.updating |= fetch;
            if busy && !load {
                return;
            }
            (dir, s.sources.clone())
        };
        let work = move || {
            if load {
                self.install(read(&dir, &sources));
            }
            if !fetch {
                return;
            }
            let mut failed = None;
            let mut new = false;
            for url in &sources {
                let file = file_for(&dir, url);
                if all || old(&file) {
                    let _ = std::fs::create_dir_all(&dir);
                    match download(url, &file) {
                        Ok(()) => new = true,
                        Err(e) => failed = Some(e),
                    }
                }
            }
            if new {
                self.install(read(&dir, &sources));
            }
            let mut s = self.lock();
            s.updating = false;
            s.failed = failed;
        };
        let started = std::thread::Builder::new()
            .name("block-lists".into())
            // its panics end only this thread
            .spawn(move || drop(cs_net::fetch::contained(work)));
        if started.is_err() {
            self.install(Filter::default());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Kind;
    use std::time::Instant;

    fn blocked(b: &Blocker, url: &str) -> bool {
        let page = Url::parse("https://news.example/").unwrap();
        b.blocks(&Url::parse(url).unwrap(), Kind::Image, &page, &page)
    }

    #[test]
    fn files_are_read_and_the_switch_is_kept() {
        let dir = std::env::temp_dir().join(format!("cs-block-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = "https://lists.example/a/list.txt?x";
        std::fs::write(file_for(&dir, source), "||ads.example^\n").unwrap();
        std::fs::write(dir.join(OWN_RULES), "||own.example^\n").unwrap();
        let start = || {
            let b: &'static Blocker = Box::leak(Box::new(Blocker::new()));
            b.start(dir.clone(), vec![source.into()], false);
            b
        };
        let b = start();
        // (asked at once: the answer waits for the files)
        assert!(blocked(b, "https://ads.example/x"));
        assert!(blocked(b, "https://own.example/x"));
        let page = Url::parse("https://news.example/").unwrap();
        b.set_site(&page, false, true).unwrap();
        let again = start();
        let until = Instant::now() + Duration::from_secs(5);
        while again.status(&page).rules == 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(again.status(&page).rules, 2);
        assert!(again.status(&page).site_off);
        assert!(!blocked(again, "https://ads.example/x"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_name_for_each_list() {
        let dir = Path::new("/d");
        let [a, b] = DEFAULT_LISTS.map(|u| file_for(dir, u));
        assert_ne!(a, b);
        assert!(a.to_str().unwrap().starts_with("/d/easylisttxt-"), "{a:?}");
    }
}
