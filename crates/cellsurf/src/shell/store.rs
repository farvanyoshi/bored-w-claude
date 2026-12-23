//! Bookmarks, history and the config file under ~/.cellsurf.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::PathBuf;

use crate::paths::data_dir;

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub url: String,
    pub title: String,
}

/// A URL or title as it is stored: one field of one line. Control
/// characters become spaces (titles come from pages, and these files get
/// shown again, here and in `cat`).
fn clean(s: &str) -> String {
    cs_term::text::safe_text(s).into_owned()
}

fn read_entries(path: &PathBuf) -> Vec<Entry> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut parts = l.split('\t');
            let first = parts.next()?;
            // history lines start with a timestamp
            let (url, title) = if first.chars().all(|c| c.is_ascii_digit()) && !first.is_empty() {
                (parts.next()?, parts.next().unwrap_or(""))
            } else {
                (first, parts.next().unwrap_or(""))
            };
            if url.is_empty() {
                None
            } else {
                Some(Entry {
                    url: url.to_string(),
                    title: title.to_string(),
                })
            }
        })
        .collect()
}

pub struct Bookmarks {
    path: PathBuf,
    pub items: Vec<Entry>,
}

impl Bookmarks {
    pub fn load() -> Bookmarks {
        Bookmarks::load_from(data_dir().join("bookmarks"))
    }

    pub fn load_from(path: PathBuf) -> Bookmarks {
        Bookmarks {
            items: read_entries(&path),
            path,
        }
    }

    fn save(&self) {
        let body: String = self
            .items
            .iter()
            .map(|e| format!("{}\t{}\n", clean(&e.url), clean(&e.title)))
            .collect();
        let _ = fs::write(&self.path, body);
    }

    /// Add (or move to the top); returns false if it was already there.
    pub fn add(&mut self, url: &str, title: &str) -> bool {
        let existed = self.items.iter().any(|e| e.url == url);
        self.items.retain(|e| e.url != url);
        self.items.insert(
            0,
            Entry {
                url: url.into(),
                title: title.into(),
            },
        );
        self.save();
        !existed
    }

    pub fn remove(&mut self, index: usize) {
        if index < self.items.len() {
            self.items.remove(index);
            self.save();
        }
    }
}

/// Addresses in the history, and the most of an address or title that is
/// kept. Pages choose both, and can add an address a millisecond.
const MAX_HISTORY: usize = 5000;
const MAX_URL: usize = 2048;
const MAX_TITLE: usize = 300;
/// The file is written anew after growing by this much.
const MAX_GROWTH: usize = 1 << 20;

pub struct History {
    path: PathBuf,
    pub items: Vec<Entry>,
    grown: usize,
}

impl History {
    pub fn load() -> History {
        History::open(data_dir().join("history"))
    }

    fn open(path: PathBuf) -> History {
        let mut items = read_entries(&path);
        // newest last in the file
        items.drain(..items.len().saturating_sub(MAX_HISTORY));
        let grown = 0;
        History { path, items, grown }
    }

    pub fn record(&mut self, url: &str, title: &str) {
        let skip = url.is_empty() || url.starts_with("data:") || url == "about:blank";
        if skip || url.len() > MAX_URL {
            return;
        }
        let title: String = title.chars().take(MAX_TITLE).collect();
        let title = title.as_str();
        if let Some(last) = self.items.last_mut() {
            if last.url == url {
                if !title.is_empty() && last.title != title {
                    last.title = title.to_string();
                    self.append(url, title);
                }
                return;
            }
        }
        self.items.push(Entry {
            url: url.into(),
            title: title.into(),
        });
        if self.items.len() > 2 * MAX_HISTORY {
            self.items.drain(..MAX_HISTORY);
        }
        self.append(url, title);
    }

    fn append(&mut self, url: &str, title: &str) {
        self.grown += url.len() + title.len() + 16;
        if self.grown > MAX_GROWTH {
            self.grown = 0;
            self.compact();
        }
        if let Ok(mut f) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let _ = writeln!(f, "{ts}\t{}\t{}", clean(url), clean(title));
        }
    }

    /// Cut the file down to the most recent entries. (Not to this run's:
    /// another cellsurf may have added its own.)
    fn compact(&self) {
        let Ok(text) = fs::read_to_string(&self.path) else {
            return;
        };
        let skip = text.lines().count().saturating_sub(MAX_HISTORY);
        let kept: String = text.lines().skip(skip).flat_map(|l| [l, "\n"]).collect();
        let tmp = self.path.with_extension("tmp");
        if fs::write(&tmp, kept).is_ok() {
            let _ = fs::rename(&tmp, &self.path);
        }
    }

    /// Distinct entries matching all words of `query`, most recent first.
    pub fn search(&self, query: &str, limit: usize) -> Vec<Entry> {
        let words: Vec<String> = query
            .to_lowercase()
            .split_whitespace()
            .map(String::from)
            .collect();
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for e in self.items.iter().rev() {
            if out.len() >= limit {
                break;
            }
            let hay = format!("{} {}", e.url, e.title).to_lowercase();
            if words.iter().all(|w| hay.contains(w)) && seen.insert(e.url.clone()) {
                out.push(e.clone());
            }
        }
        out
    }
}

/// `key = value` settings from ~/.cellsurf/config (`#` comments).
#[derive(Default, Clone)]
pub struct Config {
    pub values: HashMap<String, String>,
}

impl Config {
    pub fn load() -> Config {
        let mut values = HashMap::new();
        for line in fs::read_to_string(data_dir().join("config"))
            .unwrap_or_default()
            .lines()
        {
            let line = line.split('#').next().unwrap_or("").trim();
            if let Some((k, v)) = line.split_once('=') {
                values.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
        Config { values }
    }

    pub fn get(&self, k: &str) -> Option<&str> {
        self.values
            .get(k)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    }

    pub fn num<T: std::str::FromStr>(&self, k: &str) -> Option<T> {
        self.get(k).and_then(|v| v.parse().ok())
    }

    /// `location = latitude, longitude`: what sites that may know the
    /// user's place are told.
    pub fn location(&self) -> Option<(f64, f64)> {
        let (lat, lon) = self.get("location")?.split_once(',')?;
        let (lat, lon): (f64, f64) = (lat.trim().parse().ok()?, lon.trim().parse().ok()?);
        (lat.abs() <= 90.0 && lon.abs() <= 180.0).then_some((lat, lon))
    }

    pub fn flag(&self, k: &str) -> Option<bool> {
        self.get(k)
            .map(|v| matches!(v, "1" | "true" | "yes" | "on"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_location_is_two_numbers() {
        let get = |v: &str| {
            let values = HashMap::from([("location".to_string(), v.to_string())]);
            Config { values }.location()
        };
        assert_eq!(get("52.5, -13.4"), Some((52.5, -13.4)));
        for bad in ["", "52.5", "91,0", "0,181", "a,b", "NaN,0"] {
            assert_eq!(get(bad), None, "{bad}");
        }
    }

    /// `history.pushState` in a loop fills neither memory nor disk.
    #[test]
    fn the_history_has_limits() {
        let path = std::env::temp_dir().join(format!("cellsurf-hist-{}", std::process::id()));
        let _ = fs::remove_file(&path);
        let mut h = History::open(path.clone());
        h.record(
            &format!("https://a.example/{}", "x".repeat(MAX_URL)),
            "long",
        );
        assert!(h.items.is_empty());
        for i in 0..3 * MAX_HISTORY {
            let url = format!("https://a.example/{i}/{}", "x".repeat(500));
            h.record(&url, &"t".repeat(10_000));
        }
        assert!(h.items.len() <= 2 * MAX_HISTORY);
        let size = fs::metadata(&path).unwrap().len() as usize;
        let line = 500 + MAX_TITLE + 50;
        assert!(size < MAX_HISTORY * line + 2 * MAX_GROWTH, "{size}");
        let again = History::open(path.clone());
        assert_eq!(again.items.len(), MAX_HISTORY);
        assert_eq!(again.items.last(), h.items.last());
        fs::remove_file(&path).unwrap();
    }
}
