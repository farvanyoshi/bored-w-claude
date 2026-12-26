//! Ad and tracker blocking for both engines. Each asks [`shared`] before it
//! sends a request for a page; the lists come from [`Blocker::start`].

mod filter;
mod lists;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};

pub use cs_net::url::Url;
pub use filter::{Filter, Kind, Query};
pub use lists::DEFAULT_LISTS;

struct State {
    filter: Arc<Filter>,
    on: bool,
    /// The lists on disk are being read: requests wait for them.
    loading: bool,
    /// Lists are being downloaded.
    updating: bool,
    /// Why the last download of a list failed.
    failed: Option<String>,
    /// Sites where nothing is blocked (kept in a file).
    off: HashSet<String>,
    /// The same for this run only (private tabs).
    off_now: HashSet<String>,
    /// Requests blocked so far on each site's pages.
    counts: HashMap<String, u32>,
    dir: Option<PathBuf>,
    sources: Vec<String>,
    /// May lists be downloaded?
    fetch: bool,
}

/// What `:block` tells the user.
#[derive(Debug, PartialEq)]
pub struct Status {
    pub on: bool,
    pub rules: usize,
    /// The site of the page, if it has one.
    pub site: Option<String>,
    pub site_off: bool,
    /// Requests blocked on that site's pages since the start.
    pub blocked: u32,
    pub updating: bool,
    pub failed: Option<String>,
}

/// Answers [`Blocker::blocks`] for a process that has no lists.
pub type Ask = Box<dyn Fn(&Url, Kind, &Url, &Url) -> bool + Send + Sync>;

pub struct Blocker {
    ask: OnceLock<Ask>,
    /// Is there anything to ask? Saves the lock when not.
    active: AtomicBool,
    state: Mutex<State>,
    loaded: Condvar,
}

/// The blocker that the engines ask. It blocks nothing until it is given
/// lists.
pub fn shared() -> &'static Blocker {
    static SHARED: OnceLock<Blocker> = OnceLock::new();
    SHARED.get_or_init(Blocker::new)
}

/// What the per-site switch and the counts go by: the registrable domain of
/// `url`, or its whole host where there is none.
pub fn site_of(url: &Url) -> Option<String> {
    let host = url.host_str();
    (!host.is_empty()).then(|| {
        cs_net::psl::registrable(host)
            .unwrap_or(host)
            .to_ascii_lowercase()
    })
}

impl Default for Blocker {
    fn default() -> Self {
        Self::new()
    }
}

impl Blocker {
    pub fn new() -> Blocker {
        Blocker {
            ask: OnceLock::new(),
            active: AtomicBool::new(false),
            state: Mutex::new(State {
                filter: Arc::default(),
                on: true,
                loading: false,
                updating: false,
                failed: None,
                off: HashSet::new(),
                off_now: HashSet::new(),
                counts: HashMap::new(),
                dir: None,
                sources: Vec::new(),
                fetch: false,
            }),
            loaded: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn note_active(&self, s: &State) {
        self.active
            .store(s.on && (s.loading || !s.filter.is_empty()), Relaxed);
    }

    /// Leave every decision to `ask`. Only the first call counts.
    pub fn defer(&self, ask: Ask) {
        let _ = self.ask.set(ask);
        self.active.store(true, Relaxed);
    }

    /// Block by these rules.
    pub fn install(&self, filter: Filter) {
        let mut s = self.lock();
        s.filter = Arc::new(filter);
        s.loading = false;
        self.note_active(&s);
        drop(s);
        self.loaded.notify_all();
    }

    pub fn set_on(&'static self, on: bool) {
        let mut s = self.lock();
        s.on = on;
        // turned on for the first time: the lists are still to be read
        let read = on && s.filter.is_empty() && s.dir.is_some() && !s.loading;
        s.loading |= read;
        let fetch = s.fetch;
        self.note_active(&s);
        drop(s);
        if read {
            self.run(true, fetch, false);
        }
    }

    /// Can [`Blocker::blocks`] say yes at all? (To spare asking.)
    pub fn is_active(&self) -> bool {
        self.active.load(Relaxed)
    }

    /// Should a request for `url` be dropped? `document` is the address of
    /// the document that asks, `page` that of the tab it is in.
    pub fn blocks(&self, url: &Url, kind: Kind, document: &Url, page: &Url) -> bool {
        if !self.is_active() || !matches!(&*url.scheme, "http" | "https" | "ws" | "wss") {
            return false;
        }
        if let Some(ask) = self.ask.get() {
            return ask(url, kind, document, page);
        }
        let site = site_of(page);
        let filter = {
            let mut s = self.lock();
            while s.loading {
                s = self.loaded.wait(s).unwrap_or_else(PoisonError::into_inner);
            }
            let off = |x: &String| s.off.contains(x) || s.off_now.contains(x);
            if !s.on || site.as_ref().is_some_and(off) {
                return false;
            }
            s.filter.clone()
        };
        // a `data:` document asks on behalf of its page
        let from = match document.host_str() {
            "" => page,
            _ => document,
        };
        let third_party = site_of(from).is_some_and(|f| site_of(url) != Some(f));
        let text = url.to_string();
        let q = Query::new(&text, url.host_str(), kind, third_party, from.host_str());
        let page_text = page.to_string();
        let blocked = filter.blocks(&q, || Query::page(&page_text, page.host_str()));
        if let (true, Some(site)) = (blocked, site) {
            let mut s = self.lock();
            let n = s.counts.entry(site).or_default();
            *n = n.saturating_add(1);
        }
        blocked
    }

    /// Turn blocking off (or back on) for the site of `page`, and say which
    /// that is. With `remember`, for later runs too.
    pub fn set_site(&self, page: &Url, block: bool, remember: bool) -> Result<String, String> {
        let site = site_of(page).ok_or("this page has no site")?;
        let mut s = self.lock();
        if block {
            s.off_now.remove(&site);
        } else if !remember {
            s.off_now.insert(site.clone());
        }
        // turning it on again takes a remembered "off" back, even from a
        // private tab: the user asks for more protection, not for less
        if remember || block {
            let changed = match block {
                true => s.off.remove(&site),
                false => s.off.insert(site.clone()),
            };
            if let (true, Some(dir)) = (changed, &s.dir) {
                lists::save_off(dir, &s.off).map_err(|e| format!("can't save that: {e}"))?;
            }
        }
        Ok(site)
    }

    pub fn status(&self, page: &Url) -> Status {
        let site = site_of(page);
        let s = self.lock();
        Status {
            on: s.on,
            rules: s.filter.len(),
            site_off: site
                .as_ref()
                .is_some_and(|x| s.off.contains(x) || s.off_now.contains(x)),
            blocked: site
                .as_ref()
                .and_then(|x| s.counts.get(x).copied())
                .unwrap_or(0),
            site,
            updating: s.updating,
            failed: s.failed.clone(),
        }
    }

    /// The closure a request takes to ask about redirects
    /// ([`cs_net::http::Request::vet`]).
    pub fn vet(&'static self, kind: Kind, document: &Url, page: &Url) -> Option<cs_net::http::Vet> {
        if !self.is_active() {
            return None;
        }
        let (document, page) = (document.clone(), page.clone());
        Some(cs_net::http::Vet::new(move |url| {
            match self.blocks(url, kind, &document, &page) {
                true => Err("blocked by the ad and tracker lists".into()),
                false => Ok(()),
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn asks(b: &Blocker, url: &str, page: &str) -> bool {
        b.blocks(&u(url), Kind::Script, &u(page), &u(page))
    }

    #[test]
    fn the_switches() {
        let b: &'static Blocker = Box::leak(Box::new(Blocker::new()));
        let (ad, page) = ("https://ads.example/a.js", "https://www.news.example/x");
        assert!(!asks(b, ad, page), "nothing without lists");
        b.install(Filter::new(["||ads.example^"]));
        assert!(asks(b, ad, page));
        assert!(!asks(b, "data:text/plain,ads.example", page));
        assert!(asks(b, "wss://ads.example/s", page));
        assert_eq!(b.status(&u(page)).blocked, 2);
        assert_eq!(b.set_site(&u(page), false, false).unwrap(), "news.example");
        assert!(!asks(b, ad, page));
        assert!(!asks(b, ad, "https://news.example/other"));
        assert!(asks(b, ad, "https://other.example/"));
        assert!(b.status(&u(page)).site_off);
        b.set_site(&u(page), true, false).unwrap();
        assert!(asks(b, ad, page));
        b.set_on(false);
        assert!(!asks(b, ad, page));
        assert!(b.set_site(&u("data:text/html,x"), false, true).is_err());
    }

    #[test]
    fn third_party_goes_by_site() {
        let b = Blocker::new();
        b.install(Filter::new(["||cdn.example^$third-party"]));
        assert!(asks(
            &b,
            "https://cdn.example/a.js",
            "https://news.example/"
        ));
        assert!(!asks(
            &b,
            "https://cdn.example/a.js",
            "https://www.cdn.example/"
        ));
    }
}
