//! Sites: what `SameSite` cookies and storage are kept apart by.
//!
//! A site is a scheme and a registrable domain (`https://example.com` for
//! `https://a.b.example.com:8443`), or the whole host where there is none.

use crate::psl::registrable;
use crate::url::Url;

/// The site of `url`; `None` for one without an origin (`file:`, `data:`).
pub fn site(url: &Url) -> Option<String> {
    let origin = url.origin();
    if origin == "null" {
        return None;
    }
    if url.scheme == "blob" {
        return site(&Url::parse(&origin).ok()?);
    }
    let host = url.host_str();
    let owner = registrable(host).unwrap_or(host);
    Some(format!("{}://{owner}", url.scheme))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sites() {
        let of = |u: &str| site(&Url::parse(u).unwrap());
        let is = |u: &str, s: &str| assert_eq!(of(u).as_deref(), Some(s), "{u}");
        is("https://a.b.example.com:8443/x", "https://example.com");
        is("https://example.com/", "https://example.com");
        is("http://example.com/", "http://example.com");
        is("https://www.bbc.co.uk/", "https://bbc.co.uk");
        is("https://x.com.au/", "https://x.com.au");
        is("https://me.github.io/", "https://me.github.io");
        is("https://github.io/", "https://github.io");
        is("http://127.0.0.1:81/", "http://127.0.0.1");
        is("http://[::1]:81/", "http://[::1]");
        is("http://localhost:81/", "http://localhost");
        is("blob:https://a.example.com/1-2", "https://example.com");
        assert_eq!(of("file:///etc/passwd"), None);
        assert_eq!(of("data:text/html,x"), None);
    }
}
