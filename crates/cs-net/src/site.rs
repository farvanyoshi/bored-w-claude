//! Sites: what `SameSite` cookies and storage are kept apart by.
//!
//! A site is a scheme and a registrable domain (`https://example.com` for
//! `https://a.b.example.com:8443`). Without the Public Suffix List the
//! registrable domain is a guess that errs towards too long a name: two
//! hosts of one owner may count as two sites, which costs a cookie, not
//! safety.

use crate::url::Url;

/// Second-level names under which country registries sell domains.
const SECOND_LEVEL: [&str; 24] = [
    "ac", "asn", "co", "com", "edu", "gen", "go", "gob", "gov", "govt", "gv", "id", "ltd", "me",
    "mil", "ne", "net", "nhs", "nom", "or", "org", "plc", "police", "sch",
];

/// Hosts that give each customer a name below theirs.
const SHARED_HOSTS: [&str; 34] = [
    "amazonaws.com",
    "appspot.com",
    "azurewebsites.net",
    "blogspot.com",
    "cloudfront.net",
    "codeberg.page",
    "deno.dev",
    "firebaseapp.com",
    "fly.dev",
    "github.io",
    "gitlab.io",
    "glitch.me",
    "googleusercontent.com",
    "herokuapp.com",
    "myshopify.com",
    "neocities.org",
    "netlify.app",
    "ngrok.io",
    "ngrok-free.app",
    "onrender.com",
    "pages.dev",
    "pythonanywhere.com",
    "r2.dev",
    "readthedocs.io",
    "repl.co",
    "replit.app",
    "run.app",
    "surge.sh",
    "translate.goog",
    "usercontent.goog",
    "vercel.app",
    "web.app",
    "wordpress.com",
    "workers.dev",
];

/// The part of `host` one owner is taken to control.
fn registrable(host: &str) -> &str {
    let host = host.trim_end_matches('.');
    if host.starts_with('[') || host.parse::<std::net::Ipv4Addr>().is_ok() {
        return host;
    }
    let last = |n: usize| {
        let mut at = host.len();
        for _ in 0..n {
            match host[..at].rfind('.') {
                Some(i) => at = i,
                None => return host,
            }
        }
        &host[at + 1..]
    };
    for s in SHARED_HOSTS {
        if host == s || host.strip_suffix(s).is_some_and(|h| h.ends_with('.')) {
            // some of these have names of regions in between: take it all
            return host;
        }
    }
    let two = last(2);
    match two.split_once('.') {
        Some((sld, tld)) if tld.len() == 2 && SECOND_LEVEL.contains(&sld) => last(3),
        _ => two,
    }
}

/// The site of `url`; `None` for one without an origin (`file:`, `data:`).
pub fn site(url: &Url) -> Option<String> {
    let origin = url.origin();
    if origin == "null" {
        return None;
    }
    if url.scheme == "blob" {
        return site(&Url::parse(&origin).ok()?);
    }
    Some(format!("{}://{}", url.scheme, registrable(url.host_str())))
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
        is("https://a.s3.amazonaws.com/", "https://a.s3.amazonaws.com");
        is("http://127.0.0.1:81/", "http://127.0.0.1");
        is("http://[::1]:81/", "http://[::1]");
        is("http://localhost:81/", "http://localhost");
        is("blob:https://a.example.com/1-2", "https://example.com");
        assert_eq!(of("file:///etc/passwd"), None);
        assert_eq!(of("data:text/html,x"), None);
    }
}
