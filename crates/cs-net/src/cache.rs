//! A private HTTP cache (RFC 9111), in memory: responses that are still
//! fresh are used again without asking, stale ones are revalidated with
//! their `ETag` or `Last-Modified`.
//!
//! Entries are kept apart by the site that asked and by whether cookies
//! went along, so that a page can't find out from response times what
//! other sites loaded, and never gets a copy made for somebody signed in.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::cookies::parse_http_date;
use crate::http::Headers;
use crate::space::Space;

/// Bytes kept in all, and at most for one response.
pub const MAX_BYTES: usize = 64 << 20;
pub const MAX_ENTRY: usize = 16 << 20;
/// Without an explicit lifetime a response is reused for a tenth of its
/// age, but no longer than this.
const MAX_HEURISTIC: Duration = Duration::from_secs(24 * 3600);
/// Lifetimes are capped at a year.
const MAX_LIFETIME: u64 = 365 * 24 * 3600;

/// How a request uses the cache (Fetch's `Request.cache`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CacheMode {
    /// Fresh responses are reused, stale ones revalidated.
    #[default]
    Default,
    /// The cache is neither read nor written.
    NoStore,
    /// Always loaded anew; the response is stored (a hard reload).
    Reload,
    /// Always checked with the server first (a normal reload).
    NoCache,
    /// Whatever is stored, however old, or else the network (back and
    /// forward).
    ForceCache,
    /// Whatever is stored, or else an error.
    OnlyIfCached,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Key {
    /// The URL without its fragment.
    pub url: String,
    /// The origin of the page that asked.
    pub partition: String,
    pub cookies: bool,
}

/// A stored response, decoded.
pub struct Entry {
    pub status: u16,
    pub status_text: String,
    pub headers: Headers,
    pub body: Arc<Vec<u8>>,
    /// Where it came from.
    pub space: Space,
    /// The request headers `Vary` names, as they were.
    vary: Vec<(String, Option<String>)>,
    /// When it arrived, and how old it was then.
    stored: SystemTime,
    age: Duration,
    lifetime: Duration,
}

impl Entry {
    /// A response to store, or `None` if it must not or need not be.
    /// `asked` is when the request was sent.
    pub fn new(
        request: &Headers,
        status: u16,
        status_text: &str,
        headers: &Headers,
        body: Arc<Vec<u8>>,
        space: Space,
        asked: SystemTime,
        now: SystemTime,
    ) -> Option<Entry> {
        let cc = Directives::of(headers);
        // these may be reused by default, others only if they say so
        let by_default = matches!(status, 200 | 203 | 204 | 300 | 301 | 308 | 404 | 405 | 410);
        let on_request = matches!(status, 302 | 307);
        if cc.has("no-store") || !(by_default || on_request) || body.len() > MAX_ENTRY {
            return None;
        }
        let mut vary = Vec::new();
        for name in headers.get_all("vary").flat_map(|v| v.split(',')) {
            match name.trim() {
                "*" => return None,
                "" => {}
                n => vary.push((n.to_ascii_lowercase(), request.get(n).map(str::to_string))),
            }
        }
        let date = headers.get("date").and_then(parse_http_date);
        let explicit = if cc.has("no-cache") {
            Some(Duration::ZERO)
        } else if let Some(v) = cc.get("max-age") {
            // a value that makes no sense: stale at once
            let secs = v.parse::<u64>().unwrap_or(0).min(MAX_LIFETIME);
            Some(Duration::from_secs(secs))
        } else {
            headers.get("expires").map(|v| {
                parse_http_date(v)
                    .and_then(|t| t.duration_since(date.unwrap_or(now)).ok())
                    .unwrap_or_default()
                    .min(Duration::from_secs(MAX_LIFETIME))
            })
        };
        let lifetime = match explicit {
            Some(d) => d,
            None if by_default => headers
                .get("last-modified")
                .and_then(parse_http_date)
                .and_then(|t| date.unwrap_or(now).duration_since(t).ok())
                .map_or(Duration::ZERO, |d| (d / 10).min(MAX_HEURISTIC)),
            None => return None,
        };
        let checkable = headers.has("etag") || headers.has("last-modified");
        if lifetime.is_zero() && !checkable {
            return None;
        }
        // RFC 9111, 4.2.3
        let apparent = date.and_then(|d| now.duration_since(d).ok());
        let told = headers
            .get("age")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(|s| Duration::from_secs(s.min(MAX_LIFETIME)));
        let delay = now.duration_since(asked).unwrap_or_default();
        let age = apparent
            .unwrap_or_default()
            .max(told.unwrap_or_default() + delay);
        let mut headers = headers.clone();
        // a cookie is set when it arrives, not each time it is read back
        headers
            .0
            .retain(|(k, _)| !k.eq_ignore_ascii_case("set-cookie"));
        Some(Entry {
            status,
            status_text: status_text.to_string(),
            headers,
            body,
            space,
            vary,
            stored: now,
            age,
            lifetime,
        })
    }

    pub fn is_fresh(&self, now: SystemTime) -> bool {
        // a clock that was set back says nothing about the age
        now.duration_since(self.stored)
            .is_ok_and(|d| self.age + d < self.lifetime)
    }

    fn matches(&self, request: &Headers) -> bool {
        self.vary
            .iter()
            .all(|(k, v)| request.get(k) == v.as_deref())
    }

    /// The headers that ask the server whether this is still current.
    pub fn conditions(&self) -> Vec<(&'static str, &str)> {
        let h = &self.headers;
        [
            ("If-None-Match", h.get("etag")),
            ("If-Modified-Since", h.get("last-modified")),
        ]
        .into_iter()
        .filter_map(|(k, v)| Some((k, v?)))
        .collect()
    }

    /// The headers after a 304 with `new` ones. Those that describe the
    /// stored body stay.
    pub fn updated(&self, new: &Headers) -> Headers {
        let kept = |k: &str| {
            k.eq_ignore_ascii_case("transfer-encoding")
                || k.eq_ignore_ascii_case("connection")
                || k.len() > 8 && k.as_bytes()[..8].eq_ignore_ascii_case(b"content-")
        };
        // how old the stored response was no longer matters
        let old = |k: &str| k.eq_ignore_ascii_case("age") || k.eq_ignore_ascii_case("date");
        let mut h = self.headers.clone();
        h.0.retain(|(k, _)| kept(k) || !new.has(k) && !old(k));
        h.0.extend(new.0.iter().filter(|(k, _)| !kept(k)).cloned());
        h
    }

    fn size(&self, key: &Key) -> usize {
        let headers: usize = self.headers.0.iter().map(|(k, v)| k.len() + v.len()).sum();
        // a rough price for the bookkeeping, so that small ones count too
        self.body.len() + headers + 2 * (key.url.len() + key.partition.len()) + 512
    }
}

#[derive(Default)]
pub struct Cache {
    entries: HashMap<Key, (u64, Arc<Entry>)>,
    /// Keys by when they were last used.
    order: BTreeMap<u64, Key>,
    clock: u64,
    bytes: usize,
}

impl Cache {
    /// The stored response for a request with these headers.
    pub fn get(&mut self, key: &Key, request: &Headers) -> Option<Arc<Entry>> {
        let (used, e) = self.entries.get_mut(key)?;
        if !e.matches(request) {
            return None;
        }
        self.clock += 1;
        self.order.remove(used);
        self.order.insert(self.clock, key.clone());
        *used = self.clock;
        Some(e.clone())
    }

    pub fn put(&mut self, key: Key, entry: Entry) {
        self.remove(&key);
        self.bytes += entry.size(&key);
        self.clock += 1;
        self.order.insert(self.clock, key.clone());
        self.entries.insert(key, (self.clock, Arc::new(entry)));
        while self.bytes > MAX_BYTES {
            let Some((_, oldest)) = self.order.first_key_value() else {
                break;
            };
            let oldest = oldest.clone();
            self.remove(&oldest);
        }
    }

    pub fn remove(&mut self, key: &Key) {
        if let Some((used, e)) = self.entries.remove(key) {
            self.order.remove(&used);
            self.bytes -= e.size(key);
        }
    }

    /// Something other than a GET succeeded on this URL: every copy of it
    /// may be out of date.
    pub fn invalidate(&mut self, url: &str) {
        let gone: Vec<Key> = self
            .entries
            .keys()
            .filter(|k| k.url == url)
            .cloned()
            .collect();
        for k in gone {
            self.remove(&k);
        }
    }

    pub fn clear(&mut self) {
        *self = Cache::default();
    }

    /// How many bytes the stored responses take.
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

/// `Cache-Control`, with names in lower case.
pub struct Directives(Vec<(String, String)>);

impl Directives {
    pub fn of(headers: &Headers) -> Directives {
        let mut out = Vec::new();
        for v in headers.get_all("cache-control") {
            // commas inside quotes don't separate: private="a, b"
            let mut quoted = false;
            for d in v.split(|c| {
                quoted ^= c == '"';
                c == ',' && !quoted
            }) {
                let (k, v) = d.split_once('=').unwrap_or((d, ""));
                let k = k.trim().to_ascii_lowercase();
                if !k.is_empty() {
                    out.push((k, v.trim().trim_matches('"').to_string()));
                }
            }
        }
        Directives(out)
    }

    pub fn has(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_700_000_000; // Tue, 14 Nov 2023 22:13:20 GMT

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn headers(h: &[(&str, &str)]) -> Headers {
        Headers(
            h.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
    }

    fn entry(status: u16, h: &[(&str, &str)]) -> Option<Entry> {
        let body = Arc::new(b"body".to_vec());
        let none = Headers::default();
        Entry::new(
            &none,
            status,
            "",
            &headers(h),
            body,
            Space::Public,
            at(NOW),
            at(NOW),
        )
    }

    /// For how many seconds a response is fresh (`None`: not stored).
    fn fresh_for(status: u16, h: &[(&str, &str)]) -> Option<u64> {
        let e = entry(status, h)?;
        let left = e.lifetime.saturating_sub(e.age).as_secs();
        if left > 0 {
            assert!(e.is_fresh(at(NOW + left - 1)));
        }
        assert!(!e.is_fresh(at(NOW + left)));
        assert!(!e.is_fresh(at(NOW - 1)), "the clock went back");
        Some(left)
    }

    #[test]
    fn lifetimes() {
        let tag = ("ETag", "\"a\"");
        let date = ("Date", "Tue, 14 Nov 2023 22:13:20 GMT");
        let cc = |v| ("Cache-Control", v);
        assert_eq!(fresh_for(200, &[cc("max-age=60")]), Some(60));
        assert_eq!(fresh_for(200, &[cc("private, Max-Age=\"60\"")]), Some(60));
        assert_eq!(fresh_for(200, &[cc("max-age=60"), ("Age", "20")]), Some(40));
        assert_eq!(
            fresh_for(200, &[cc("max-age=99999999999")]),
            Some(MAX_LIFETIME)
        );
        // stale from the start: worth keeping only if it can be checked
        assert_eq!(fresh_for(200, &[]), None);
        assert_eq!(fresh_for(200, &[tag]), Some(0));
        assert_eq!(fresh_for(200, &[tag, cc("no-cache, max-age=60")]), Some(0));
        assert_eq!(fresh_for(200, &[tag, cc("max-age=soon")]), Some(0));
        assert_eq!(fresh_for(200, &[tag, ("Expires", "0")]), Some(0));
        // max-age wins over Expires, which counts from the server's clock
        let expires = ("Expires", "Tue, 14 Nov 2023 22:15:00 GMT");
        assert_eq!(fresh_for(200, &[date, expires]), Some(100));
        assert_eq!(fresh_for(200, &[expires, cc("max-age=5")]), Some(5));
        // a day old: a tenth of a day; years old: a day
        let modified = ("Last-Modified", "Mon, 13 Nov 2023 22:13:20 GMT");
        assert_eq!(fresh_for(200, &[date, modified]), Some(8640));
        let old = ("Last-Modified", "Sat, 01 Jan 2000 00:00:00 GMT");
        assert_eq!(fresh_for(200, &[old]), Some(86400));
        // never
        assert_eq!(fresh_for(200, &[tag, cc("no-store, max-age=60")]), None);
        assert_eq!(fresh_for(206, &[cc("max-age=60")]), None);
        assert_eq!(fresh_for(500, &[cc("max-age=60")]), None);
        assert_eq!(fresh_for(200, &[cc("max-age=60"), ("Vary", "*")]), None);
        // a temporary redirect only if it says so
        assert_eq!(fresh_for(302, &[old]), None);
        assert_eq!(fresh_for(302, &[cc("max-age=60")]), Some(60));
    }

    fn key(n: usize) -> Key {
        Key {
            url: format!("https://a.example/{n}"),
            partition: "https://a.example".into(),
            cookies: true,
        }
    }

    #[test]
    fn the_least_recently_used_go_first() {
        let mut c = Cache::default();
        let none = Headers::default();
        let big = |n: usize| {
            let h = headers(&[("Cache-Control", "max-age=60")]);
            let body = Arc::new(vec![0; n]);
            Entry::new(&none, 200, "", &h, body, Space::Public, at(NOW), at(NOW))
        };
        assert!(big(MAX_ENTRY + 1).is_none());
        let each = MAX_ENTRY / 2;
        for i in 0..7 {
            c.put(key(i), big(each).unwrap());
        }
        assert!(c.get(&key(0), &none).is_some()); // now 1 is the oldest
        c.put(key(7), big(each).unwrap());
        assert!(c.get(&key(1), &none).is_none());
        assert!(c.get(&key(0), &none).is_some());
        assert!(c.bytes() <= MAX_BYTES);
        c.put(key(0), big(1).unwrap());
        c.invalidate(&key(0).url);
        assert!(c.get(&key(0), &none).is_none());
        for i in 0..8 {
            c.remove(&key(i));
        }
        assert_eq!((c.bytes(), c.order.len()), (0, 0));
    }

    #[test]
    fn a_304_updates_the_headers() {
        let e = entry(
            200,
            &[
                ("ETag", "\"a\""),
                ("Content-Type", "text/css"),
                ("X-A", "1"),
                ("Age", "100"),
                ("Set-Cookie", "a=b"),
            ],
        )
        .unwrap();
        let new = e.updated(&headers(&[
            ("etag", "\"b\""),
            ("content-type", "text/html"),
            ("x-b", "2"),
        ]));
        let want = [
            ("Content-Type", "text/css"),
            ("X-A", "1"),
            ("etag", "\"b\""),
            ("x-b", "2"),
        ];
        assert_eq!(new, headers(&want));
        assert_eq!(e.conditions(), [("If-None-Match", "\"a\"")]);
    }
}
