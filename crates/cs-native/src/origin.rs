//! Whose page a document is: the origin every same-origin check, CORS
//! request, store and message goes by, and the sandbox it may be in.
//!
//! It is mostly that of the document's URL, but a frame's `about:blank` or
//! `srcdoc` document has its parent's, and a sandboxed or `data:` document
//! has an opaque one: nobody else's, not even that of a copy of itself.

use cs_net::http::{ReferrerPolicy, Request};
use cs_net::site::site;
use cs_net::url::Url;
use cs_net::Space;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Origin {
    /// The address the origin comes from.
    pub url: Url,
    pub opaque: bool,
    /// The page or one around it came over https: it may load nothing over
    /// plain http (mixed content).
    pub secure: bool,
    /// The site whose cookies may all go with the page's requests
    /// ([`cs_net::Request::first_party`]).
    pub first_party: String,
    /// Where the page came from: it can load nothing from anywhere more
    /// private ([`cs_net::space`]).
    pub space: Space,
    /// A `file:` page may read the files of its directory.
    pub reads_files: bool,
    /// What the document asks about the `Referer` of its requests.
    pub referrer: ReferrerPolicy,
    /// For a page in a frame: the origin and the site of the tab's page.
    pub top: Option<(String, Option<String>)>,
}

impl Origin {
    /// The origin of a tab's page at `url`.
    pub fn of(url: &Url) -> Origin {
        Origin {
            opaque: url.origin() == "null" && url.scheme != "file",
            secure: url.scheme == "https",
            first_party: site(url).unwrap_or_default(),
            space: match url.scheme.as_str() {
                "file" => Space::Loopback,
                _ => Space::of_host(url.host_str()).unwrap_or_default(),
            },
            reads_files: false,
            referrer: ReferrerPolicy::default(),
            top: None,
            url: url.clone(),
        }
    }

    /// The origin of a page at `url` in a frame of a page with this one.
    pub fn framed(&self, url: &Url) -> Origin {
        // `about:blank` and `about:srcdoc` are the parent's own
        let mut o = if url.scheme == "about" {
            self.clone()
        } else {
            let mut o = Origin::of(url);
            if o.first_party != self.first_party {
                o.first_party.clear();
            }
            o.secure |= self.secure;
            if matches!(url.scheme.as_str(), "data" | "blob") {
                o.space = self.space;
            }
            o
        };
        o.top = Some(self.top());
        o
    }

    fn top(&self) -> (String, Option<String>) {
        match &self.top {
            Some(t) => t.clone(),
            None => (self.serialized(), site(&self.url)),
        }
    }

    /// The address of the tab's page (for a frame, only its origin).
    pub fn page_url(&self) -> Url {
        let top = self.top.as_ref().and_then(|(top, _)| Url::parse(top).ok());
        top.unwrap_or_else(|| self.url.clone())
    }

    /// The same page in a sandbox without `allow-same-origin`.
    pub fn into_opaque(mut self) -> Origin {
        self.opaque = true;
        self.first_party.clear();
        self
    }

    /// `https://example.com`, or `null` for an opaque origin and for files.
    pub fn serialized(&self) -> String {
        if self.opaque {
            "null".into()
        } else {
            self.url.origin()
        }
    }

    /// May documents of these origins reach into each other?
    pub fn same(&self, other: &Origin) -> bool {
        if self.opaque || other.opaque {
            return false;
        }
        let o = self.url.origin();
        // two files are strangers, but a file and its `about:blank` frame
        // are not
        (o != "null" && o == other.url.origin())
            || (self.url.scheme == "file"
                && self.url.without_fragment() == other.url.without_fragment())
    }

    /// Do the page's own requests go to another site than the address bar
    /// shows, so that only `SameSite=None` cookies count?
    pub fn cross_site(&self) -> bool {
        site(&self.url).is_none_or(|s| s != self.first_party)
    }

    /// Is the page in a frame of another site's page?
    pub fn third_party(&self) -> bool {
        self.top
            .as_ref()
            .is_some_and(|(_, top)| self.opaque || *top != site(&self.url))
    }

    /// Whose cached responses the page's requests share: what a site loads
    /// in frames of one site says nothing to its frames in another.
    pub fn partition(&self) -> String {
        match &self.top {
            Some((top, _)) => format!("{top} {}", self.serialized()),
            None => self.serialized(),
        }
    }

    /// Say in a request that this page makes it.
    pub fn sign(&self, req: &mut Request) {
        req.partition = Some(self.partition());
        req.first_party = Some(self.first_party.clone());
        req.secure = self.secure;
        req.from = Some(self.space);
    }

    /// The key of the page's storage: its origin, one shared key for all
    /// files, None without a usable origin. A frame of another site's page
    /// has storage of its own there, so that it can't follow the user from
    /// site to site.
    pub fn storage_key(&self) -> Option<String> {
        if self.opaque {
            return None;
        }
        let own = match self.url.scheme.as_str() {
            "file" => "file://".to_string(),
            _ => Some(self.url.origin()).filter(|o| o != "null")?,
        };
        Some(match &self.top {
            Some((_, top)) if self.third_party() => {
                format!("{own}^{}", top.as_deref().unwrap_or("file:"))
            }
            _ => own,
        })
    }
}

/// What a sandboxed page may do. The default is no sandbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sandbox {
    /// In a sandbox at all.
    pub on: bool,
    pub scripts: bool,
    pub same_origin: bool,
    pub forms: bool,
    pub popups: bool,
    /// Pages opened from it are not sandboxed.
    pub escape: bool,
    pub modals: bool,
    pub downloads: bool,
    /// Navigate the tab: always, or right after the user did something.
    pub top: bool,
    pub top_activated: bool,
}

impl Default for Sandbox {
    fn default() -> Sandbox {
        Sandbox {
            on: false,
            scripts: true,
            same_origin: true,
            forms: true,
            popups: true,
            escape: true,
            modals: true,
            downloads: true,
            top: true,
            top_activated: true,
        }
    }
}

impl Sandbox {
    /// The `sandbox` attribute or CSP directive with these tokens.
    pub fn parse(tokens: &str) -> Sandbox {
        let has = |t: &str| {
            tokens
                .split_ascii_whitespace()
                .any(|x| x.eq_ignore_ascii_case(t))
        };
        let top = has("allow-top-navigation");
        Sandbox {
            on: true,
            scripts: has("allow-scripts"),
            same_origin: has("allow-same-origin"),
            forms: has("allow-forms"),
            popups: has("allow-popups"),
            escape: has("allow-popups-to-escape-sandbox"),
            modals: has("allow-modals"),
            downloads: has("allow-downloads"),
            top,
            top_activated: top || has("allow-top-navigation-by-user-activation"),
        }
    }

    /// The sandbox of a page in a frame with this `sandbox` attribute, in
    /// a page that is in `outer`.
    pub fn of_frame(attr: Option<&str>, outer: Sandbox) -> Sandbox {
        attr.map(Sandbox::parse).unwrap_or_default().and(outer)
    }

    /// Only what both allow.
    pub fn and(self, o: Sandbox) -> Sandbox {
        Sandbox {
            on: self.on || o.on,
            scripts: self.scripts && o.scripts,
            same_origin: self.same_origin && o.same_origin,
            forms: self.forms && o.forms,
            popups: self.popups && o.popups,
            escape: self.escape && o.escape,
            modals: self.modals && o.modals,
            downloads: self.downloads && o.downloads,
            top: self.top && o.top,
            top_activated: self.top_activated && o.top_activated,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn o(u: &str) -> Origin {
        Origin::of(&Url::parse(u).unwrap())
    }
    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn frames_have_the_right_origin() {
        let top = o("https://www.a.example/x");
        let blank = top.framed(&u("about:blank"));
        assert!(blank.same(&top) && !blank.third_party());
        assert_eq!(blank.storage_key(), top.storage_key());
        let own = top.framed(&u("https://cdn.a.example/"));
        assert!(!own.same(&top) && !own.third_party());
        assert_eq!(own.first_party, "https://a.example");
        let ad = top.framed(&u("http://b.example/"));
        assert!(ad.third_party() && ad.secure && ad.first_party.is_empty());
        assert_eq!(
            ad.storage_key().unwrap(),
            "http://b.example^https://a.example"
        );
        assert_eq!(ad.partition(), "https://www.a.example http://b.example");
        // back home, but inside a stranger: still no cookies
        let home = ad.framed(&u("https://www.a.example/x"));
        assert!(home.same(&top) && home.first_party.is_empty());
        for other in [
            top.framed(&u("data:text/html,x")),
            blank.clone().into_opaque(),
        ] {
            assert!(!other.same(&other.clone()) && !other.same(&top));
            assert_eq!(other.serialized(), "null");
            assert_eq!(other.storage_key(), None);
            assert!(other.secure);
        }
        // files
        let file = o("file:///home/me/a.html");
        assert!(file.same(&file.framed(&u("about:srcdoc"))));
        assert!(!file.same(&file.framed(&u("file:///home/me/b.html"))));
    }

    #[test]
    fn sandboxes() {
        let s = Sandbox::parse("allow-scripts ALLOW-forms");
        assert!(s.on && s.scripts && s.forms && !s.same_origin && !s.popups);
        let both = s.and(Sandbox::parse("allow-scripts allow-popups"));
        assert!(both.scripts && !both.forms && !both.popups);
        assert_eq!(Sandbox::default().and(s), s);
    }
}
