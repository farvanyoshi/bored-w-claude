//! Which part of a host name belongs to one owner: the Public Suffix List
//! (`psl.txt`, made by `tools/update-psl.py`; Mozilla Public License 2.0)
//! says under which names anybody can register one, such as `co.uk` or
//! `github.io`.

use crate::url::Url;

/// One rule a line, sorted by byte.
static RULES: &str = include_str!("psl.txt");

/// Is `rule` in the list?
fn has(rule: &str) -> bool {
    let bytes = RULES.as_bytes();
    let (mut lo, mut hi) = (0, bytes.len());
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let start = bytes[lo..mid]
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(lo, |i| lo + i + 1);
        let end = bytes[mid..]
            .iter()
            .position(|b| *b == b'\n')
            .map_or(bytes.len(), |i| mid + i);
        match rule.as_bytes().cmp(&bytes[start..end]) {
            std::cmp::Ordering::Equal => return true,
            std::cmp::Ordering::Less => hi = start,
            std::cmp::Ordering::Greater => lo = end + 1,
        }
    }
    false
}

/// The registrable domain of `host` (`example.co.uk` for
/// `www.example.co.uk`), or `None` if `host` is a public suffix itself, an
/// IP address or a name without a dot.
pub fn registrable(host: &str) -> Option<&str> {
    if crate::cookies::is_ip_address(host) {
        return None;
    }
    let name = host.strip_suffix('.').unwrap_or(host);
    // the names under `name`'s end, longest first: a.b.c, b.c, c
    let mut parent = None; // the one before, with a label more
    let mut rest = Some(name);
    while let Some(suffix) = rest {
        if suffix.is_empty() || suffix.starts_with('.') {
            return None;
        }
        let up = suffix.split_once('.').map(|(_, up)| up);
        if has(&format!("!{suffix}")) {
            return Some(suffix);
        }
        let wild = up.is_some_and(|up| has(&format!("*.{up}")));
        // (the last label is a suffix even if the list doesn't know it)
        if wild || has(suffix) || up.is_none() {
            return parent;
        }
        parent = Some(suffix);
        rest = up;
    }
    None
}

/// Can anybody register names directly under `domain`?
pub fn is_public_suffix(domain: &str) -> bool {
    registrable(domain).is_none() && !crate::cookies::is_ip_address(domain)
}

/// Do two URLs belong to one site: the same scheme, and the same
/// registrable domain or the same host?
pub fn same_site(a: &Url, b: &Url) -> bool {
    let (x, y) = (a.host_str(), b.host_str());
    a.scheme == b.scheme
        && !x.is_empty()
        && (x == y || registrable(x).is_some_and(|d| registrable(y) == Some(d)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_rule_is_found() {
        let rules: Vec<&str> = RULES.lines().collect();
        assert!(rules.len() > 9000 && rules.windows(2).all(|w| w[0] < w[1]));
        assert!(rules.iter().all(|r| has(r)));
        for r in ["", "a", "co.u", "co.ukk", "zzzz", "!", "\u{7f}"] {
            assert!(!has(r), "{r}");
        }
    }

    /// From the list's own test vectors.
    #[test]
    fn registrable_domains() {
        for (host, want) in [
            ("com", None),
            ("example.com", Some("example.com")),
            ("a.b.example.com", Some("example.com")),
            ("a.b.example.com.", Some("example.com")),
            ("biz", None),
            ("co.uk", None),
            ("www.example.co.uk", Some("example.co.uk")),
            ("jp", None),
            ("kyoto.jp", None),
            ("ide.kyoto.jp", None),
            ("a.b.ide.kyoto.jp", Some("b.ide.kyoto.jp")),
            ("c.kobe.jp", None),
            ("a.b.c.kobe.jp", Some("b.c.kobe.jp")),
            ("www.city.kobe.jp", Some("city.kobe.jp")),
            ("ck", None),
            ("test.ck", None),
            ("a.b.test.ck", Some("b.test.ck")),
            ("www.www.ck", Some("www.ck")),
            ("github.io", None),
            ("me.github.io", Some("me.github.io")),
            (
                "xn--85x722f.xn--55qx5d.cn",
                Some("xn--85x722f.xn--55qx5d.cn"),
            ),
            // not in the list
            ("example", None),
            ("a.b.example", Some("b.example")),
            ("localhost", None),
            ("127.0.0.1", None),
            ("[::1]", None),
            ("", None),
            (".com", None),
            ("a..com", None),
        ] {
            assert_eq!(registrable(host), want, "{host}");
        }
    }

    #[test]
    fn sites() {
        let same = |a: &str, b: &str| same_site(&Url::parse(a).unwrap(), &Url::parse(b).unwrap());
        assert!(same(
            "https://a.example.com/",
            "https://b.example.com:8443/x"
        ));
        assert!(same("http://localhost:1/", "http://localhost:2/"));
        assert!(same("http://10.0.0.1/", "http://10.0.0.1:81/"));
        assert!(!same("https://a.example.com/", "http://a.example.com/"));
        assert!(!same("https://a.github.io/", "https://b.github.io/"));
        assert!(!same("http://10.0.0.1/", "http://11.0.0.1/"));
        assert!(!same("data:,x", "data:,x"));
    }
}
