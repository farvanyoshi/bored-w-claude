//! Media Source Extensions: a page's script downloads the media and hands
//! it over in pieces (`media-source.js` builds the interface). A
//! [`cs_player::Feed`] keeps them, and a media element whose address is
//! that of a `MediaSource` plays the feed.

use std::collections::HashMap;
use std::sync::Arc;

use cs_dom::NodeId;
use cs_player::Feed;

use super::{Element, DECODE_ERROR, NETWORK_ERROR};
use crate::page::Page;

/// `MediaSource`s a page may have; the oldest unused ones stop working.
const MAX_SOURCES: usize = 100;

struct Source {
    feed: Arc<Feed>,
    /// The element that plays it.
    element: Option<NodeId>,
}

#[derive(Default)]
pub(crate) struct Sources {
    list: HashMap<u32, Source>,
    count: u32,
    urls: HashMap<String, u32>,
    /// Addresses that are gone, except for elements that have been given
    /// one just now.
    revoked: Vec<String>,
}

impl Sources {
    /// A new one, with its address; `None` if too many are in use.
    pub fn add(&mut self) -> Option<u32> {
        if self.list.len() >= MAX_SOURCES {
            let unused = self.list.iter().filter(|s| s.1.element.is_none());
            let oldest = *unused.map(|s| s.0).min()?;
            self.list.remove(&oldest);
            self.urls.retain(|_, id| *id != oldest);
        }
        self.count += 1;
        let source = Source {
            feed: Arc::default(),
            element: None,
        };
        self.list.insert(self.count, source);
        Some(self.count)
    }

    pub fn name(&mut self, id: u32, url: String) {
        // (a page has no use for many addresses of the same)
        if self.list.contains_key(&id) && self.urls.len() < 2 * MAX_SOURCES {
            self.urls.insert(url, id);
        }
    }

    pub fn revoke(&mut self, url: &str) {
        if self.urls.contains_key(url) && !self.revoked.iter().any(|u| u == url) {
            self.revoked.push(url.into());
        }
    }

    /// Whether the address is that of a source (that may be in use).
    pub fn at(&self, url: &str) -> Option<u32> {
        self.urls.get(url).copied()
    }

    pub fn feed(&self, id: u32) -> Option<Arc<Feed>> {
        self.list.get(&id).map(|s| s.feed.clone())
    }

    /// Element `n` begins to play it, unless another one does.
    pub(super) fn attach(&mut self, id: u32, n: NodeId) -> Option<Arc<Feed>> {
        let s = self.list.get_mut(&id).filter(|s| s.element.is_none())?;
        s.element = Some(n);
        Some(s.feed.clone())
    }

    /// Close those whose element has something else to play now.
    pub(super) fn close_unused(&mut self, elements: &mut HashMap<NodeId, Element>) {
        for (id, s) in &mut self.list {
            let Some(n) = s.element else { continue };
            let e = elements.get_mut(&n);
            if e.as_ref().is_some_and(|e| e.feed == Some(*id)) {
                continue;
            }
            s.element = None;
            s.feed.clear();
            if let Some(e) = e {
                e.event("\0close");
            }
        }
    }

    pub(super) fn drop_revoked(&mut self) {
        for url in self.revoked.drain(..) {
            self.urls.remove(&url);
        }
    }
}

impl Page {
    /// More came although the source had said that it was all.
    pub(crate) fn media_reopened(&mut self, id: u32) {
        let element = self.media.sources.list.get(&id).and_then(|s| s.element);
        let e = element.and_then(|n| self.media.elements.get(&n));
        if let Some(l) = e.and_then(|e| e.live.as_ref()) {
            // it may have read to the end already
            l.player.seek(l.player.time());
        }
    }

    /// The page says that it can't go on.
    pub(crate) fn media_source_failed(&mut self, id: u32, network: bool, why: &str) {
        let element = self.media.sources.list.get(&id).and_then(|s| s.element);
        let Some(e) = element.and_then(|n| self.media.elements.get_mut(&n)) else {
            return;
        };
        let code = if network { NETWORK_ERROR } else { DECODE_ERROR };
        e.at = e.time();
        e.live = None;
        e.running = false;
        e.due = None;
        e.failing = Some((code, why.into()));
        self.media.fresh = true;
    }
}
