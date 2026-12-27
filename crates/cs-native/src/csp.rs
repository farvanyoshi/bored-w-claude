//! Content Security Policy: what a page may load, run and embed, and who
//! may embed it (with the older `X-Frame-Options`, [`may_be_framed`]).
//!
//! Not enforced: `style=` attributes (which can't be told from styles that
//! scripts set), `object-src` (there is nothing to load), and
//! Trusted Types. Nothing is reported to the site.

use cs_mem::LeanSort;
use std::sync::Arc;

use cs_block::Kind;
use cs_codec::sha2;
use cs_net::http::Headers;
use cs_net::url::Url;

use crate::origin::{Origin, Sandbox};

/// Directives and policies read for one page; the rest is ignored.
const MAX_DIRECTIVES: usize = 200;
const MAX_POLICIES: usize = 50;

/// The policies of a page; each one has to allow a thing.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Csp {
    policies: Arc<Vec<Policy>>,
}

/// The directives of a policy: name and value, the first of a name counts.
type Policy = Vec<(String, String)>;

/// What a page does with a URL.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Use {
    Script,
    Style,
    Image,
    Font,
    /// `<audio>` and `<video>`.
    Media,
    /// `fetch`, sockets and their like.
    Connect,
    Worker,
    Frame,
    /// Sending a form there.
    Form,
    /// `<base href>`.
    Base,
}

impl Use {
    /// The directives that decide; the first one a policy has counts.
    fn directives(self) -> &'static [&'static str] {
        match self {
            Use::Script => &["script-src-elem", "script-src", "default-src"],
            Use::Style => &["style-src-elem", "style-src", "default-src"],
            Use::Image => &["img-src", "default-src"],
            Use::Font => &["font-src", "default-src"],
            Use::Media => &["media-src", "default-src"],
            Use::Connect => &["connect-src", "default-src"],
            Use::Worker => &["worker-src", "child-src", "script-src", "default-src"],
            Use::Frame => &["frame-src", "child-src", "default-src"],
            Use::Form => &["form-action"],
            Use::Base => &["base-uri"],
        }
    }
}

/// Code and styles in the page itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Inline {
    /// A `<script>`.
    Script,
    /// An `on…` attribute.
    Handler,
    /// A `javascript:` URL.
    Url,
    /// A `<style>`.
    Style,
}

fn parse(text: &str, left: &mut usize) -> Policy {
    let mut p: Policy = Vec::new();
    for d in text.split(';').map(str::trim).filter(|d| !d.is_empty()) {
        let (name, value) = d.split_once(|c: char| c.is_whitespace()).unwrap_or((d, ""));
        let name = name.to_ascii_lowercase();
        if *left > 0 && !p.iter().any(|(n, _)| *n == name) {
            p.push((name, value.trim().to_string()));
            *left -= 1;
        }
    }
    p
}

/// Has the source list the keyword `word` (with its quotes)?
fn has(list: &str, word: &str) -> bool {
    list.split_ascii_whitespace()
        .any(|s| s.eq_ignore_ascii_case(word))
}

/// The values of `'kind-value'` sources.
fn quoted<'a>(list: &'a str, kind: &'a str) -> impl Iterator<Item = &'a str> {
    list.split_ascii_whitespace().filter_map(move |s| {
        let s = s.strip_prefix('\'')?.strip_suffix('\'')?;
        let (k, v) = s.split_once('-')?;
        k.eq_ignore_ascii_case(kind).then_some(v)
    })
}

fn nonce_matches(list: &str, nonce: Option<&str>) -> bool {
    nonce.is_some_and(|n| !n.is_empty() && quoted(list, "nonce").any(|v| v == n))
}

/// Is `b64` (in either alphabet) the digest `kind` of `data`?
fn digest_is(kind: &str, b64: &str, data: &[u8]) -> bool {
    let got = match kind {
        "sha256" => sha2::sha256(data).to_vec(),
        "sha384" => sha2::sha384(data).to_vec(),
        _ => sha2::sha512(data).to_vec(),
    };
    let want = b64.replace('-', "+").replace('_', "/");
    cs_codec::base64::encode(&got).trim_end_matches('=') == want.trim_end_matches('=')
}

const DIGESTS: [&str; 3] = ["sha512", "sha384", "sha256"];

/// Is `data` what the `integrity` attribute `want` says (Subresource
/// Integrity)? The strongest kind of digest in it counts.
pub(crate) fn intact(want: &str, data: &[u8]) -> bool {
    for kind in DIGESTS {
        let mut known = want.split_ascii_whitespace().filter_map(|t| {
            let (k, v) = t.split_once('-')?;
            k.eq_ignore_ascii_case(kind)
                .then(|| v.split('?').next().unwrap_or(""))
        });
        if let Some(first) = known.next() {
            return digest_is(kind, first, data) || known.any(|v| digest_is(kind, v, data));
        }
    }
    true
}

impl Csp {
    /// The policies in a response's `Content-Security-Policy` headers.
    pub fn from_headers(h: &Headers) -> Csp {
        let mut left = MAX_DIRECTIVES;
        let policies = h
            .get_all("content-security-policy")
            .flat_map(|v| v.split(','))
            .map(|text| parse(text, &mut left))
            .filter(|p| !p.is_empty())
            .collect();
        Csp {
            policies: Arc::new(policies),
        }
    }

    /// Add the policy of a `<meta http-equiv>`, which can't say how the page
    /// is embedded.
    pub fn add_meta(&mut self, text: &str) {
        let mut p = parse(text, &mut MAX_DIRECTIVES.clone());
        p.retain(|(n, _)| !matches!(n.as_str(), "frame-ancestors" | "sandbox" | "report-uri"));
        if !p.is_empty() && self.policies.len() < MAX_POLICIES {
            Arc::make_mut(&mut self.policies).push(p);
        }
    }

    /// Of each policy the first of the directives `names` that it has.
    fn values<'a>(&'a self, names: &'a [&str]) -> impl Iterator<Item = (&'a str, &'a str)> {
        self.policies.iter().filter_map(move |p| {
            names
                .iter()
                .find_map(|n| p.iter().find(|(k, _)| k == n))
                .map(|(k, v)| (k.as_str(), v.as_str()))
        })
    }

    /// The directive that `ok` says no to, as an error.
    fn check(
        &self,
        names: &[&str],
        what: impl Fn() -> String,
        ok: impl Fn(&str) -> bool,
    ) -> Result<(), String> {
        match self.values(names).find(|(_, list)| !ok(list)) {
            None => Ok(()),
            Some((name, list)) => Err(format!(
                "Refused to {} because it violates the page's Content Security Policy directive: \"{name} {list}\".",
                what()
            )),
        }
    }

    /// May the page (of origin `page`) load or use `url` like this? Where a
    /// redirect led there (`redirected`), the paths of sources don't count,
    /// so that a page can't learn from it where another site redirects.
    pub fn allows(
        &self,
        what: Use,
        page: &Origin,
        url: &Url,
        redirected: bool,
    ) -> Result<(), String> {
        self.allows_element(what, page, url, redirected, None, true)
    }

    /// [`Csp::allows`] for a script or a style sheet with a `nonce`, which
    /// the parser found or (`by_parser` is false) a script inserted.
    pub fn allows_element(
        &self,
        what: Use,
        page: &Origin,
        url: &Url,
        redirected: bool,
        nonce: Option<&str>,
        by_parser: bool,
    ) -> Result<(), String> {
        unlisted(what, page, url)?;
        // a socket is opened by an ordinary request
        let mut asked = url.clone();
        match url.scheme.as_str() {
            "ws" => asked.scheme = "http".into(),
            "wss" => asked.scheme = "https".into(),
            _ => {}
        }
        self.check(
            what.directives(),
            || match what {
                Use::Frame => format!("frame '{url}'"),
                Use::Form => format!("send a form to '{url}'"),
                Use::Base => format!("set the base URL to '{url}'"),
                _ => format!("load '{url}'"),
            },
            |list| {
                nonce_matches(list, nonce)
                    || match matches!(what, Use::Script | Use::Worker)
                        && has(list, "'strict-dynamic'")
                    {
                        true => !by_parser,
                        false => matches(list, page, &asked, redirected),
                    }
            },
        )
    }

    /// May a module the page runs import `url`? What a script with a nonce
    /// asks for is trusted as it is.
    pub fn allows_import(&self, page: &Origin, url: &Url, redirected: bool) -> Result<(), String> {
        unlisted(Use::Script, page, url)?;
        self.check(
            Use::Script.directives(),
            || format!("load '{url}'"),
            |list| {
                quoted(list, "nonce").next().is_some()
                    || has(list, "'strict-dynamic'")
                    || matches(list, page, url, redirected)
            },
        )
    }

    /// May the page run (or use as styles) `text` of its own?
    pub fn allows_inline(
        &self,
        what: Inline,
        text: &str,
        nonce: Option<&str>,
    ) -> Result<(), String> {
        let (names, name): (&[&str], _) = match what {
            Inline::Script => (Use::Script.directives(), "run an inline script"),
            Inline::Url => (Use::Script.directives(), "run a javascript: URL"),
            Inline::Handler => (
                &["script-src-attr", "script-src", "default-src"],
                "run an inline event handler",
            ),
            Inline::Style => (Use::Style.directives(), "apply an inline style"),
        };
        let element = matches!(what, Inline::Script | Inline::Style);
        self.check(
            names,
            || name.into(),
            |list| {
                let mut digests = DIGESTS
                    .iter()
                    .flat_map(|k| quoted(list, k).map(move |v| (*k, v)))
                    .peekable();
                let strict = digests.peek().is_some()
                    || quoted(list, "nonce").next().is_some()
                    || what != Inline::Style && has(list, "'strict-dynamic'");
                has(list, "'unsafe-inline'") && !strict
                    || element && nonce_matches(list, nonce)
                    || (element || has(list, "'unsafe-hashes'"))
                        && digests.any(|(k, v)| digest_is(k, v, text.as_bytes()))
            },
        )
    }

    /// Why the page may not turn strings into code, if it may not.
    pub fn refuses_eval(&self) -> Option<String> {
        self.check(
            &["script-src", "default-src"],
            || "evaluate a string as JavaScript".into(),
            |list| has(list, "'unsafe-eval'"),
        )
        .err()
    }

    /// Is the page to load over https what it names with http?
    pub fn upgrades(&self) -> bool {
        self.values(&["upgrade-insecure-requests"]).next().is_some()
    }

    /// The sandbox that `sandbox` directives put the page in.
    pub fn sandbox(&self) -> Sandbox {
        self.values(&["sandbox"])
            .fold(Sandbox::default(), |s, (_, v)| s.and(Sandbox::parse(v)))
    }
}

/// May the response at `url` be shown in a frame of pages with the origins
/// `ancestors`? `frame-ancestors` decides, or without it `X-Frame-Options`.
pub(crate) fn may_be_framed(
    headers: &Headers,
    url: &Url,
    ancestors: &[Origin],
) -> Result<(), String> {
    let csp = Csp::from_headers(headers);
    let own = Origin::of(url);
    let mut any = false;
    for (_, list) in csp.values(&["frame-ancestors"]) {
        any = true;
        for a in ancestors {
            if a.opaque || !matches(list, &own, &a.url, false) {
                return Err(format!(
                    "Refused to frame '{url}' because an ancestor violates its Content Security Policy directive: \"frame-ancestors {list}\"."
                ));
            }
        }
    }
    if any {
        return Ok(());
    }
    let mut values: Vec<String> = headers
        .get_all("x-frame-options")
        .flat_map(|v| v.split(','))
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
        .collect();
    values.lean_sort();
    values.dedup();
    let known = |v: &String| matches!(v.as_str(), "deny" | "sameorigin" | "allowall");
    let ok = match values.as_slice() {
        [v] if v == "sameorigin" => ancestors.iter().all(|a| a.same(&own)),
        [v] => v != "deny",
        // contradictions are taken seriously, nonsense is not
        many => !many.iter().any(known),
    };
    if ok {
        return Ok(());
    }
    Err(format!(
        "Refused to display '{url}' in a frame because it set 'X-Frame-Options' to '{}'.",
        values.join(", ")
    ))
}

/// Does the source list `list` of a page of origin `own` match `url`,
/// whatever its path with `any_path`? A list without a source matches none.
fn matches(list: &str, own: &Origin, url: &Url, any_path: bool) -> bool {
    list.split_ascii_whitespace()
        .any(|s| source(s, own, url, any_path))
}

/// A scheme in a source matches itself and its secure sibling. (Sockets
/// arrive here as `http` and `https`, see [`Csp::allows_element`].)
fn scheme_matches(want: &str, got: &str) -> bool {
    match want.to_ascii_lowercase().as_str() {
        "http" | "ws" => matches!(got, "http" | "https"),
        "wss" => got == "https",
        w => w == got,
    }
}

fn source(s: &str, own: &Origin, url: &Url, any_path: bool) -> bool {
    if s == "*" {
        return matches!(url.scheme.as_str(), "http" | "https") || url.scheme == own.url.scheme;
    }
    if s.eq_ignore_ascii_case("'self'") {
        // (what scripts made needs `blob:`, as in other browsers)
        if own.opaque || url.scheme == "blob" {
            return false;
        }
        let o = &own.url;
        return own.same(&Origin::of(url))
            || (o.host == url.host
                && o.port == url.port
                && o.scheme == "http"
                && url.scheme == "https");
    }
    if s.starts_with('\'') {
        return false;
    }
    if let Some(scheme) = s.strip_suffix(':') {
        return scheme_matches(scheme, &url.scheme);
    }
    // [scheme://]host[:port][/path]
    let (scheme, rest) = match s.split_once("://") {
        Some((a, b)) => (Some(a), b),
        None => (None, s),
    };
    let (host, path) = match rest.find('/') {
        Some(i) => rest.split_at(i),
        None => (rest, ""),
    };
    // (the colons within the brackets of an IPv6 address are not a port's)
    let (host, port) = match host.rsplit_once(':') {
        Some((h, p)) if !p.contains(']') => (h, Some(p)),
        _ => (host, None),
    };
    if !scheme_matches(scheme.unwrap_or(&own.url.scheme), &url.scheme) {
        return false;
    }
    let got = url.host_str();
    let host_ok = match host.strip_prefix("*.") {
        Some(tail) => {
            got.len() > tail.len() + 1
                && got.is_char_boundary(got.len() - tail.len())
                && got[got.len() - tail.len()..].eq_ignore_ascii_case(tail)
                && got.as_bytes()[got.len() - tail.len() - 1] == b'.'
        }
        None => host == "*" || got.eq_ignore_ascii_case(host),
    };
    let port_ok = match port {
        Some("*") => true,
        Some(p) => {
            let p = p.parse::<u16>().ok();
            p.is_some()
                && (p == url.port_or_default()
                    || p == Some(80) && url.scheme == "https" && url.port.is_none())
        }
        None => url.port.is_none(),
    };
    let path_ok = any_path
        || path.is_empty()
        || if path.ends_with('/') {
            url.path.starts_with(path)
        } else {
            url.path == path
        };
    !got.is_empty() && host_ok && port_ok && path_ok
}

/// The ad and tracker lists have a say over every load a policy is asked
/// about.
fn unlisted(what: Use, page: &Origin, url: &Url) -> Result<(), String> {
    let lists = cs_block::shared();
    if !lists.is_active() {
        return Ok(());
    }
    let kind = match what {
        Use::Script | Use::Worker => Kind::Script,
        Use::Style => Kind::Style,
        Use::Image => Kind::Image,
        Use::Font => Kind::Font,
        Use::Media => Kind::Media,
        Use::Connect if matches!(&*url.scheme, "ws" | "wss") => Kind::WebSocket,
        Use::Connect => Kind::Fetch,
        Use::Frame => Kind::Frame,
        // where the user goes is not for a list to say
        Use::Form | Use::Base => return Ok(()),
    };
    match lists.blocks(url, kind, &page.url, &page.page_url()) {
        true => Err(format!("Blocked by the ad and tracker lists: {url}")),
        false => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }
    fn headers(h: &[(&str, &str)]) -> Headers {
        Headers(
            h.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
    }
    fn csp(v: &str) -> Csp {
        Csp::from_headers(&headers(&[("Content-Security-Policy", v)]))
    }

    #[test]
    fn source_lists() {
        let own = Origin::of(&u("https://a.example/page"));
        let ok = |list: &str, url: &str| matches(list, &own, &u(url), false);
        assert!(ok("'self'", "https://a.example/x"));
        assert!(!ok("'self'", "http://a.example/x"));
        assert!(!ok("'self' https:", "blob:https://a.example/x"));
        assert!(ok("blob:", "blob:https://a.example/x"));
        assert!(!ok("'self'", "https://a.example:444/x"));
        assert!(!ok("'none'", "https://a.example/x") && !ok("", "https://a.example/x"));
        assert!(ok("*", "http://b.example/") && !ok("*", "data:text/html,x"));
        assert!(ok("data:", "data:text/html,x") && ok("http:", "https://b.example/"));
        assert!(ok("b.example", "https://b.example/") && !ok("b.example", "http://b.example/"));
        assert!(ok("*.b.example", "https://x.b.example/"));
        assert!(!ok("*.b.example", "https://b.example/"));
        assert!(!ok("*.b.example", "https://evilb.example/"));
        assert!(ok("b.example:*", "https://b.example:8443/"));
        assert!(!ok("b.example", "https://b.example:8443/"));
        assert!(ok("https://b.example/dir/", "https://b.example/dir/x"));
        assert!(!ok("https://b.example/dir", "https://b.example/dir/x"));
        assert!(ok("http://[::1]:81", "http://[::1]:81/"));
        assert!(ok("wss://b.example", "https://b.example/"));
        assert!(!ok("wss:", "http://b.example/") && ok("ws:", "http://b.example/"));
        // after a redirect the path doesn't count
        let path = "https://b.example/dir";
        assert!(matches(path, &own, &u("https://b.example/x"), true));
        assert!(!matches(path, &own, &u("https://c.example/dir"), true));
        // junk must not panic
        for s in [":", "://", "*.", "*.é", "[", "a:b:c", "/", "'", "*:*", "é"] {
            ok(s, "https://é.example/");
            ok(s, "data:,");
        }
    }

    #[test]
    fn frame_directives() {
        let own = Origin::of(&u("https://a.example/"));
        let b = u("https://b.example/");
        let frame = |c: &str| csp(c).allows(Use::Frame, &own, &b, false).is_ok();
        assert!(frame("script-src 'none'") && !frame("default-src 'self'"));
        assert!(frame("default-src 'none'; frame-src b.example"));
        // every policy has to agree
        assert!(!frame("frame-src b.example, child-src 'none'"));
        // the first of a name counts
        assert!(!frame("frame-src 'none'; frame-src *"));
        let s = csp("sandbox allow-scripts").sandbox();
        assert!(s.on && s.scripts && !s.forms);
        assert!(!csp("img-src *").sandbox().on);
    }

    #[test]
    fn script_policies() {
        let own = Origin::of(&u("https://a.example/"));
        let load = |c: &str, url: &str, nonce, by_parser| {
            csp(c)
                .allows_element(Use::Script, &own, &u(url), false, nonce, by_parser)
                .is_ok()
        };
        let evil = "https://evil.example/x.js";
        assert!(load("img-src 'none'", evil, None, true));
        assert!(!load("script-src 'self'", evil, None, true));
        assert!(!load(
            "default-src 'self'; script-src-elem 'none'",
            evil,
            None,
            true
        ));
        // a nonce, exactly as it is
        let nonce = "script-src 'nonce-aBc'";
        assert!(load(nonce, evil, Some("aBc"), true));
        assert!(!load(nonce, evil, Some("abc"), true) && !load(nonce, evil, None, true));
        assert!(!load("script-src 'nonce-'", evil, Some(""), true));
        // trust in what trusted scripts insert, and in no address
        let strict = "script-src 'strict-dynamic' 'nonce-a' https:";
        assert!(load(strict, evil, None, false) && !load(strict, evil, None, true));
        assert!(csp(strict).allows_import(&own, &u(evil), false).is_ok());
        assert!(csp("script-src 'self'")
            .allows_import(&own, &u(evil), false)
            .is_err());

        let inline =
            |c: &str, what, text: &str, nonce| csp(c).allows_inline(what, text, nonce).is_ok();
        let all = [Inline::Script, Inline::Handler, Inline::Url];
        for what in all {
            assert!(inline("img-src *", what, "x", None));
            assert!(!inline("script-src * data:", what, "x", None));
            assert!(inline("script-src 'unsafe-inline'", what, "x", None));
            // which counts for nothing next to something better
            for better in ["'nonce-a'", "'strict-dynamic'", "'sha256-AAAA'"] {
                let c = format!("script-src 'unsafe-inline' {better}");
                assert!(!inline(&c, what, "x", None), "{c}");
            }
        }
        assert!(inline(
            "script-src 'nonce-a'",
            Inline::Script,
            "x",
            Some("a")
        ));
        assert!(!inline(
            "script-src 'nonce-a'",
            Inline::Handler,
            "x",
            Some("a")
        ));
        // sha256 of "abc"
        let hash = "'sha256-ungWv48Bz-pBQUDeXa4iI7ADYaOWF3qctBD_YfIAFa0='";
        let c = format!("default-src {hash}");
        assert!(inline(&c, Inline::Script, "abc", None) && inline(&c, Inline::Style, "abc", None));
        assert!(!inline(&c, Inline::Script, "abd", None));
        assert!(!inline(&c, Inline::Handler, "abc", None));
        let c = format!("script-src 'unsafe-hashes' {hash}");
        assert!(inline(&c, Inline::Handler, "abc", None) && inline(&c, Inline::Url, "abc", None));

        assert!(csp("script-src 'self'").refuses_eval().is_some());
        assert!(csp("script-src 'unsafe-eval'").refuses_eval().is_none());
        assert!(csp("script-src-elem 'none'").refuses_eval().is_none());
        assert!(csp("upgrade-insecure-requests").upgrades() && !csp("img-src *").upgrades());

        let mut meta = Csp::default();
        meta.add_meta("frame-ancestors 'none'; sandbox; script-src 'none'");
        assert!(!meta.sandbox().on && meta.refuses_eval().is_some());
    }

    #[test]
    fn integrity() {
        let abc = "sha256-ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=";
        assert!(intact(abc, b"abc") && !intact(abc, b"abd"));
        assert!(intact(&format!("sha256-AAAA {abc}?x"), b"abc"));
        // what isn't known says nothing, and the strongest counts
        assert!(intact("", b"x") && intact("md5-AAAA nonsense", b"x"));
        assert!(!intact(&format!("{abc} sha512-AAAA"), b"abc"));
    }

    #[test]
    fn framing() {
        let a = Origin::of(&u("https://a.example/"));
        let b = Origin::of(&u("https://b.example/"));
        let url = u("https://a.example/x");
        let ok = |h: &[(&str, &str)], anc: &[Origin]| may_be_framed(&headers(h), &url, anc).is_ok();
        let same = [a.clone()];
        let mixed = [a.clone(), b.clone()];
        let xfo = "X-Frame-Options";
        let c = "Content-Security-Policy";
        assert!(ok(&[], &mixed));
        assert!(!ok(&[(xfo, "DENY")], &same));
        assert!(ok(&[(xfo, "SameOrigin")], &same) && !ok(&[(xfo, "SameOrigin")], &mixed));
        assert!(!ok(&[(xfo, "SAMEORIGIN, DENY")], &same));
        assert!(ok(&[(xfo, "ALLOW-FROM https://b.example")], &mixed));
        assert!(!ok(&[(c, "frame-ancestors 'none'")], &same));
        assert!(!ok(&[(c, "frame-ancestors 'self'")], &mixed));
        // frame-ancestors wins over X-Frame-Options
        let both = [(xfo, "DENY"), (c, "frame-ancestors 'self' b.example")];
        assert!(ok(&both, &mixed));
        assert!(!ok(&both, &[b.into_opaque()]));
    }
}
