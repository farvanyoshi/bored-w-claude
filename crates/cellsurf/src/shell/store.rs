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
        let path = data_dir().join("bookmarks");
        Bookmarks {
            items: read_entries(&path),
            path,
        }
    }

    fn save(&self) {
        let _ = fs::create_dir_all(data_dir());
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

pub struct History {
    path: PathBuf,
    pub items: Vec<Entry>,
}

impl History {
    pub fn load() -> History {
        let path = data_dir().join("history");
        let mut items = read_entries(&path);
        // newest last in the file; keep the most recent 5000
        if items.len() > 5000 {
            items.drain(..items.len() - 5000);
        }
        History { path, items }
    }

    pub fn record(&mut self, url: &str, title: &str) {
        if url.is_empty() || url.starts_with("data:") || url == "about:blank" {
            return;
        }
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
        self.append(url, title);
    }

    fn append(&self, url: &str, title: &str) {
        let _ = fs::create_dir_all(data_dir());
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

    pub fn flag(&self, k: &str) -> Option<bool> {
        self.get(k)
            .map(|v| matches!(v, "1" | "true" | "yes" | "on"))
    }
}
