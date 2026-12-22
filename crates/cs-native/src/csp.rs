//! Content Security Policy: parsing the header, matching source lists.
//!
//! What is enforced so far concerns frames: `frame-src` (and its fallbacks
//! `child-src` and `default-src`), `frame-ancestors` and `sandbox`; and
//! next to them the older `X-Frame-Options` ([`may_be_framed`]).

use cs_net::http::Headers;
use cs_net::url::Url;

use crate::origin::{Origin, Sandbox};

/// Directives read from one page's headers; the rest is ignored.
const MAX_DIRECTIVES: usize = 200;

/// The policies of a page; each one has to allow a thing.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Csp {
    policies: Vec<Policy>,
}

/// The directives of a policy: name and value, the first of a name counts.
type Policy = Vec<(String, String)>;

impl Csp {
    /// The policies in a response's `Content-Security-Policy` headers.
    pub fn from_headers(h: &Headers) -> Csp {
        let mut left = MAX_DIRECTIVES;
        let mut policies = Vec::new();
        for text in h
            .get_all("content-security-policy")
            .flat_map(|v| v.split(','))
        {
            let mut p: Policy = Vec::new();
            for d in text.split(';').map(str::trim).filter(|d| !d.is_empty()) {
                let (name, value) = d.split_once(|c: char| c.is_whitespace()).unwrap_or((d, ""));
                let name = name.to_ascii_lowercase();
                if left > 0 && !p.iter().any(|(n, _)| *n == name) {
                    p.push((name, value.trim().to_string()));
                    left -= 1;
                }
            }
            if !p.is_empty() {
                policies.push(p);
            }
        }
        Csp { policies }
    }

    /// The value of the first of `names` that each policy has.
    fn values<'a>(&'a self, names: &'a [&str]) -> impl Iterator<Item = &'a str> {
        self.policies.iter().filter_map(move |p| {
            names
                .iter()
                .find_map(|n| p.iter().find(|(k, _)| k == n))
                .map(|(_, v)| v.as_str())
        })
    }

    /// May the page (of origin `page`) show `url` in a frame? Where a
    /// redirect led there (`redirected`), the paths of sources don't count,
    /// so that a page can't learn from it where another site redirects.
    pub fn allows_frame(&self, page: &Origin, url: &Url, redirected: bool) -> bool {
        self.values(&["frame-src", "child-src", "default-src"])
            .all(|list| matches(list, page, url, redirected))
    }

    /// The sandbox that `sandbox` directives put the page in.
    pub fn sandbox(&self) -> Sandbox {
        self.values(&["sandbox"])
            .fold(Sandbox::default(), |s, v| s.and(Sandbox::parse(v)))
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
    for list in csp.values(&["frame-ancestors"]) {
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
    values.sort();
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

/// A scheme in a source matches itself and its secure sibling.
fn scheme_matches(want: &str, got: &str) -> bool {
    want.eq_ignore_ascii_case(got) || (want.eq_ignore_ascii_case("http") && got == "https")
}

fn source(s: &str, own: &Origin, url: &Url, any_path: bool) -> bool {
    if s == "*" {
        return matches!(url.scheme.as_str(), "http" | "https") || url.scheme == own.url.scheme;
    }
    if s.eq_ignore_ascii_case("'self'") {
        if own.opaque {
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
        assert!(csp("script-src 'none'").allows_frame(&own, &b, false));
        assert!(!csp("default-src 'self'").allows_frame(&own, &b, false));
        assert!(csp("default-src 'none'; frame-src b.example").allows_frame(&own, &b, false));
        // every policy has to agree
        assert!(!csp("frame-src b.example, child-src 'none'").allows_frame(&own, &b, false));
        // the first of a name counts
        assert!(!csp("frame-src 'none'; frame-src *").allows_frame(&own, &b, false));
        let s = csp("sandbox allow-scripts").sandbox();
        assert!(s.on && s.scripts && !s.forms);
        assert!(!csp("img-src *").sandbox().on);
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
