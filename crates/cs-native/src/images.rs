//! What `<img>` elements do beyond being shown: requests with
//! `crossorigin`, images outside the document (`new Image()`), the `load`
//! and `error` events, and which images a canvas may read.

use std::collections::HashSet;

use cs_dom::{NodeId, ROOT};
use cs_net::http::{Request, Response};
use cs_net::url::Url;

use crate::cors;
use crate::origin::Origin;
use crate::page::{Img, Page};

/// Images outside the document whose source may be set in one task.
const MAX_LOOSE: usize = 1000;

/// Images requested with `crossorigin` are kept under keys of their own
/// (no URL has a space): the plain request's answer says nothing about
/// whether the page may read the image.
const ANONYMOUS: &str = "cors ";
const CREDENTIALS: &str = "cors-credentials ";

#[derive(Default)]
pub(crate) struct ImageLoads {
    /// Keys of images whose pixels the page may read.
    clean: HashSet<String>,
    /// Elements whose `load` or `error` event is still to fire.
    waiting: Vec<NodeId>,
    /// Elements outside the document that got a source.
    loose: Vec<NodeId>,
}

impl ImageLoads {
    /// May the page read this image's pixels?
    pub fn is_clean(&self, key: &str) -> bool {
        self.clean.contains(key)
    }

    /// The image `n` shows was requested: tell its listeners how it went.
    pub fn wait(&mut self, n: NodeId) {
        if !self.waiting.contains(&n) {
            self.waiting.push(n);
        }
    }

    /// `n` is no `<img>`: nobody hears of it.
    pub fn forget(&mut self, n: NodeId) {
        self.waiting.retain(|w| *w != n);
    }

    pub fn take_loose(&mut self) -> Vec<NodeId> {
        std::mem::take(&mut self.loose)
    }

    /// Decide whether the page of origin `page` may use the image that arrived
    /// for `key`, and whether it may read it.
    pub fn arrived(&mut self, page: &Origin, key: &str, resp: &Response) -> Result<(), String> {
        let (url, credentials) = split_key(key);
        // (a redirect may have led through another origin)
        let own = Url::parse(url).is_ok_and(|u| readable(page, &u))
            && readable(page, &resp.url)
            && !resp.redirected;
        if let (false, Some(credentials)) = (own, credentials) {
            cors::cors_check(resp, &page.serialized(), credentials)?;
        }
        if own || credentials.is_some() {
            self.clean.insert(key.to_string());
        }
        Ok(())
    }
}

/// Is `target` of the page's own origin, as far as pixels are concerned?
/// Not for `file:`, where any page can name any picture on the disk.
fn readable(page: &Origin, target: &Url) -> bool {
    target.scheme != "file" && cors::same_origin(page, target)
}

/// The URL of an image's key, and for `crossorigin` images whether the
/// request had credentials.
pub(crate) fn split_key(key: &str) -> (&str, Option<bool>) {
    if let Some(u) = key.strip_prefix(ANONYMOUS) {
        (u, Some(false))
    } else if let Some(u) = key.strip_prefix(CREDENTIALS) {
        (u, Some(true))
    } else {
        (key, None)
    }
}

impl Page {
    /// The key of the image at `url` when `n` asks for it.
    pub(crate) fn image_key(&self, n: NodeId, url: &Url) -> String {
        match self.doc.attr(n, "crossorigin") {
            Some(v) if v.eq_ignore_ascii_case("use-credentials") => format!("{CREDENTIALS}{url}"),
            Some(_) => format!("{ANONYMOUS}{url}"),
            None => url.to_string(),
        }
    }

    /// Make the request for `key` one that follows CORS, if it must.
    pub(crate) fn image_cors(&self, mut r: Request, key: &str) -> Request {
        if let (_, Some(credentials)) = split_key(key) {
            if !cors::same_origin(&self.origin, &r.url) {
                r.headers.set("Origin", &self.origin.serialized());
            }
            if !credentials {
                r.cookie_origin = Some(self.origin.serialized());
            }
        }
        r
    }

    /// A script changed where the `<img>` `n` gets its image (maybe to what
    /// it was: that loads it again).
    pub(crate) fn image_source_set(&mut self, n: NodeId) {
        if !self.doc.is(n, "img") {
            return;
        }
        self.img_nodes.remove(&n);
        self.lay_out_again(n);
        let loads = &mut self.img_loads;
        if self.doc.attr(n, "src").is_none() && self.doc.attr(n, "srcset").is_none() {
            loads.waiting.retain(|w| *w != n);
            return;
        }
        if self.doc.is_inert(n) {
            return;
        }
        loads.wait(n);
        if !self.doc.is_ancestor(ROOT, n) && loads.loose.len() < MAX_LOOSE {
            loads.loose.push(n);
        }
    }

    /// Did the image of `n` load (`false`: it failed)? `None`: not yet.
    pub(crate) fn image_done(&self, n: NodeId) -> Option<bool> {
        match self.images.get(&self.img_nodes.get(&n)?.0)? {
            Img::Loaded(_) => Some(true),
            Img::Failed => Some(false),
            Img::Pending | Img::Decoding => None,
        }
    }

    /// Is an image's event due?
    pub(crate) fn image_events_due(&self) -> bool {
        let waiting = &self.img_loads.waiting;
        waiting.iter().any(|&n| self.image_done(n).is_some())
    }

    /// The images that finished, and how.
    pub(crate) fn take_image_events(&mut self) -> Vec<(NodeId, bool)> {
        if self.img_loads.waiting.is_empty() {
            return Vec::new();
        }
        let mut done = Vec::new();
        for n in std::mem::take(&mut self.img_loads.waiting) {
            match self.image_done(n) {
                Some(ok) => done.push((n, ok)),
                None => self.img_loads.waiting.push(n),
            }
        }
        done
    }
}
