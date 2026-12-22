//! Web Storage: `localStorage` and `sessionStorage`.
//!
//! * `localStorage` is one [`Area`] per origin, shared by every tab of the
//!   engine ([`Store`], behind a mutex in `Shared`) and saved to a file per
//!   origin in `NativeOptions::storage_dir` (in memory only when that is
//!   `None`, e.g. with `--temp-profile`).
//! * `sessionStorage` is one area per origin per tab, kept across
//!   navigations in the tab and never written to disk.
//!
//! Each area holds at most [`QUOTA`] bytes, counted as browsers do (two
//! bytes per UTF-16 unit of keys and values). Changes to `localStorage`
//! are also recorded so other tabs showing the same origin can fire
//! `storage` events.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use cs_net::url::Url;

/// Bytes one origin may store in one area.
pub(crate) const QUOTA: usize = 5 << 20;
/// Changes kept for tabs that haven't seen them yet.
const MAX_CHANGES: usize = 1000;
/// Files are rewritten at most this often.
const FLUSH_EVERY: Duration = Duration::from_millis(500);

fn cost(k: &str, v: &str) -> usize {
    2 * (k.encode_utf16().count() + v.encode_utf16().count())
}

/// The key of the storage of a page at `url`: its origin, one shared key
/// for all `file:` pages, or None for pages without a usable origin
/// (`data:`, `about:blank`), which get no storage.
pub(crate) fn storage_origin(url: &Url) -> Option<String> {
    if url.scheme == "file" {
        return Some("file://".into());
    }
    let o = url.origin();
    (o != "null").then_some(o)
}

/// One storage area: ordered key/value pairs.
#[derive(Default, Clone, Debug)]
pub(crate) struct Area {
    items: Vec<(String, String)>,
    bytes: usize,
}

impl Area {
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn key(&self, i: usize) -> Option<&str> {
        self.items.get(i).map(|(k, _)| k.as_str())
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.items
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.items.iter().map(|(k, _)| k.as_str())
    }

    /// Store `value`; the old value on success, or Err when it would go
    /// over the quota (nothing changes then).
    #[allow(clippy::result_unit_err)]
    pub fn set(&mut self, key: &str, value: &str) -> Result<Option<String>, ()> {
        let i = self.items.iter().position(|(k, _)| k == key);
        let old = i.map(|i| cost(key, &self.items[i].1)).unwrap_or(0);
        let new = cost(key, value);
        if self.bytes - old + new > QUOTA {
            return Err(());
        }
        self.bytes = self.bytes - old + new;
        Ok(match i {
            Some(i) => Some(std::mem::replace(&mut self.items[i].1, value.to_string())),
            None => {
                self.items.push((key.to_string(), value.to_string()));
                None
            }
        })
    }

    pub fn remove(&mut self, key: &str) -> Option<String> {
        let i = self.items.iter().position(|(k, _)| k == key)?;
        let (k, v) = self.items.remove(i);
        self.bytes -= cost(&k, &v);
        Some(v)
    }

    /// Remove everything; false when it was empty already.
    pub fn clear(&mut self) -> bool {
        let had = !self.items.is_empty();
        self.items.clear();
        self.bytes = 0;
        had
    }

    /// One `key<TAB>value` line per item; `\`, tab, CR and LF are escaped.
    fn serialize(&self) -> String {
        fn esc(s: &str, out: &mut String) {
            for c in s.chars() {
                match c {
                    '\\' => out.push_str("\\\\"),
                    '\t' => out.push_str("\\t"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    c => out.push(c),
                }
            }
        }
        let mut out = String::new();
        for (k, v) in &self.items {
            esc(k, &mut out);
            out.push('\t');
            esc(v, &mut out);
            out.push('\n');
        }
        out
    }

    fn parse(text: &str) -> Area {
        fn unesc(s: &str) -> String {
            let mut out = String::with_capacity(s.len());
            let mut chars = s.chars();
            while let Some(c) = chars.next() {
                if c != '\\' {
                    out.push(c);
                    continue;
                }
                match chars.next() {
                    Some('t') => out.push('\t'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some(other) => out.push(other),
                    None => {}
                }
            }
            out
        }
        let mut a = Area::default();
        for line in text.split('\n') {
            if let Some((k, v)) = line.split_once('\t') {
                // a file edited by hand may be over the quota: keep what fits
                let _ = a.set(&unesc(k), &unesc(v));
            }
        }
        a
    }
}

/// A change to `localStorage`, for `storage` events in other tabs.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Change {
    pub origin: String,
    /// The tab that made it (it gets no event itself).
    pub tab: u64,
    /// None for `clear()`.
    pub key: Option<String>,
    pub old: Option<String>,
    pub new: Option<String>,
    /// The URL of the document that made the change.
    pub url: String,
}

/// Every origin's `localStorage`.
pub(crate) struct Store {
    dir: Option<PathBuf>,
    areas: HashMap<String, Area>,
    dirty: HashSet<String>,
    /// Recent changes with their sequence numbers.
    changes: Vec<(u64, Change)>,
    seq: u64,
    last_flush: Instant,
    next_tab: u64,
    /// Every origin's IndexedDB, saved and flushed with the rest.
    pub idb: crate::idb::Store,
}

pub(crate) fn file_name(origin: &str) -> String {
    let mut out = String::new();
    for b in origin.bytes() {
        if b.is_ascii_alphanumeric() || b == b'.' || b == b'-' {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out.push_str(".tsv");
    out
}

impl Store {
    pub fn new(dir: Option<PathBuf>) -> Store {
        Store {
            idb: crate::idb::Store::new(dir.clone()),
            dir,
            areas: HashMap::new(),
            dirty: HashSet::new(),
            changes: Vec::new(),
            seq: 0,
            last_flush: Instant::now(),
            next_tab: 0,
        }
    }

    /// A new id for a tab (to tell whose changes are whose).
    pub fn new_tab(&mut self) -> u64 {
        self.next_tab += 1;
        self.next_tab
    }

    /// The area of `origin`, read from disk on first use.
    pub fn area(&mut self, origin: &str) -> &mut Area {
        if !self.areas.contains_key(origin) {
            let loaded = self
                .dir
                .as_ref()
                .and_then(|d| std::fs::read_to_string(d.join(file_name(origin))).ok())
                .map(|t| Area::parse(&t))
                .unwrap_or_default();
            self.areas.insert(origin.to_string(), loaded);
        }
        self.areas.get_mut(origin).expect("just inserted")
    }

    /// Note a change made by `change.tab` (to save and to tell other tabs).
    pub fn changed(&mut self, change: Change) {
        self.dirty.insert(change.origin.clone());
        self.seq += 1;
        self.changes.push((self.seq, change));
        if self.changes.len() > MAX_CHANGES {
            let drop = self.changes.len() - MAX_CHANGES;
            self.changes.drain(..drop);
        }
    }

    /// The newest change's number.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// Changes after number `seen` to `origin` made by tabs other than `tab`.
    pub fn changes_for(&self, seen: u64, origin: &str, tab: u64) -> Vec<Change> {
        self.changes
            .iter()
            .filter(|(n, c)| *n > seen && c.origin == origin && c.tab != tab)
            .map(|(_, c)| c.clone())
            .collect()
    }

    /// Is there something to save, and may it be saved now?
    pub fn flush_due(&self) -> Option<Instant> {
        let own =
            (!self.dirty.is_empty() && self.dir.is_some()).then_some(self.last_flush + FLUSH_EVERY);
        [own, self.idb.flush_due()].into_iter().flatten().min()
    }

    /// Write changed areas to their files (atomically: a temporary file,
    /// then a rename). Errors are returned for the log; the data stays in
    /// memory either way.
    pub fn flush(&mut self) -> Vec<String> {
        let mut errors = self.idb.flush();
        self.last_flush = Instant::now();
        let Some(dir) = self.dir.clone() else {
            self.dirty.clear();
            return errors;
        };
        if self.dirty.is_empty() {
            return errors;
        }
        if let Err(e) = std::fs::create_dir_all(&dir) {
            errors.push(format!("localStorage: can't create {}: {e}", dir.display()));
            self.dirty.clear();
            return errors;
        }
        for origin in std::mem::take(&mut self.dirty) {
            let Some(area) = self.areas.get(&origin) else {
                continue;
            };
            let path = dir.join(file_name(&origin));
            let result = if area.len() == 0 {
                match std::fs::remove_file(&path) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                    _ => Ok(()),
                }
            } else {
                let tmp = path.with_extension("tmp");
                std::fs::write(&tmp, area.serialize()).and_then(|_| std::fs::rename(&tmp, &path))
            };
            if let Err(e) = result {
                errors.push(format!("localStorage: can't save {}: {e}", path.display()));
            }
        }
        errors
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn areas_keep_order_and_enforce_the_quota() {
        let mut a = Area::default();
        assert_eq!(a.set("b", "1"), Ok(None));
        assert_eq!(a.set("a", "2"), Ok(None));
        assert_eq!(a.set("b", "3"), Ok(Some("1".into())));
        assert_eq!(a.keys().collect::<Vec<_>>(), ["b", "a"]);
        assert_eq!(
            (a.len(), a.key(1), a.key(2), a.get("b")),
            (2, Some("a"), None, Some("3"))
        );
        assert_eq!(a.remove("b"), Some("3".into()));
        assert_eq!(a.remove("b"), None);
        // 5 MiB at two bytes per UTF-16 unit
        let big = "x".repeat(QUOTA / 2 - 10);
        assert!(a.set("big", &big).is_ok());
        assert!(a.set("more", "0123456789").is_err(), "over the quota");
        assert_eq!(a.get("more"), None);
        assert!(
            a.set("big", "small").is_ok(),
            "replacing frees its old size"
        );
        assert!(a.set("more", "0123456789").is_ok());
        assert!(a.clear() && !a.clear());
        assert!(a.set("k", &"\u{20ac}".repeat(QUOTA / 2)).is_err());
    }

    #[test]
    fn values_survive_a_round_trip_through_the_file_format() {
        let mut a = Area::default();
        for (k, v) in [
            ("plain", "value"),
            ("tab\tkey", "line1\nline2\r\n"),
            ("back\\slash", "\\t is not a tab"),
            ("", "empty key"),
            ("empty value", ""),
            ("\u{e9}\u{20ac}", "\u{1f600}"),
        ] {
            a.set(k, v).unwrap();
        }
        let b = Area::parse(&a.serialize());
        assert_eq!(a.items, b.items);
        assert_eq!(a.bytes, b.bytes);
    }

    #[test]
    fn the_store_persists_and_reports_changes() {
        let dir = std::env::temp_dir().join(format!("cs-storage-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let origin = "https://a.example:8443";
        {
            let mut s = Store::new(Some(dir.clone()));
            let (t1, t2) = (s.new_tab(), s.new_tab());
            assert_ne!(t1, t2);
            s.area(origin).set("k", "v").unwrap();
            s.changed(Change {
                origin: origin.into(),
                tab: t1,
                key: Some("k".into()),
                old: None,
                new: Some("v".into()),
                url: "https://a.example:8443/page".into(),
            });
            // the other tab on that origin hears about it; the writer and
            // other origins don't
            assert_eq!(s.changes_for(0, origin, t2).len(), 1);
            assert!(s.changes_for(0, origin, t1).is_empty());
            assert!(s.changes_for(0, "https://b.example", t2).is_empty());
            assert!(s.changes_for(s.seq(), origin, t2).is_empty());
            assert!(s.flush_due().is_some());
            assert!(s.flush().is_empty());
            assert!(s.flush_due().is_none());
        }
        assert!(dir.join("https%3A%2F%2Fa.example%3A8443.tsv").exists());
        let mut s = Store::new(Some(dir.clone()));
        assert_eq!(s.area(origin).get("k"), Some("v"));
        // an emptied area removes its file (also through Drop)
        s.area(origin).clear();
        s.changed(Change {
            origin: origin.into(),
            tab: 1,
            key: None,
            old: None,
            new: None,
            url: String::new(),
        });
        drop(s);
        assert!(!dir.join("https%3A%2F%2Fa.example%3A8443.tsv").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn which_pages_get_storage() {
        let u = |s: &str| Url::parse(s).unwrap();
        assert_eq!(
            storage_origin(&u("https://a.example/x?y")),
            Some("https://a.example".into())
        );
        assert_eq!(
            storage_origin(&u("http://a.example:8080/")),
            Some("http://a.example:8080".into())
        );
        assert_eq!(
            storage_origin(&u("file:///home/me/a.html")),
            Some("file://".into())
        );
        assert_eq!(storage_origin(&u("data:text/html,x")), None);
        assert_eq!(storage_origin(&u("about:blank")), None);
    }
}
