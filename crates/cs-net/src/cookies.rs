//! An in-memory cookie jar (RFC 6265, simplified: no public-suffix list).

use std::time::{Duration, SystemTime};

use crate::url::Url;

/// The longest a cookie may live, whatever `Max-Age` or `Expires` asks
/// for (400 days, as in current browsers).
pub const MAX_LIFETIME: Duration = Duration::from_secs(400 * 86400);

#[derive(Clone, Debug, PartialEq)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub host_only: bool,
    pub path: String,
    pub expires: Option<SystemTime>,
    pub secure: bool,
    pub http_only: bool,
}

#[derive(Default, Debug)]
pub struct CookieJar {
    pub cookies: Vec<Cookie>,
}

fn default_path(url: &Url) -> String {
    match url.path.rfind('/') {
        Some(0) | None => "/".into(),
        Some(i) => url.path[..i].to_string(),
    }
}

fn domain_match(host: &str, domain: &str) -> bool {
    host == domain || (host.ends_with(domain) && host[..host.len() - domain.len()].ends_with('.'))
}

fn path_match(req: &str, cookie: &str) -> bool {
    req == cookie
        || (req.starts_with(cookie)
            && (cookie.ends_with('/') || req.as_bytes().get(cookie.len()) == Some(&b'/')))
}

/// Parse an HTTP date (IMF-fixdate and the common obsolete forms) into a
/// SystemTime. Only what cookies need.
pub fn parse_http_date(s: &str) -> Option<SystemTime> {
    let months = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let (mut day, mut month, mut year, mut hms) = (None, None, None, None);
    for tok in s.split([' ', ',', '-']).filter(|t| !t.is_empty()) {
        if tok.contains(':') {
            let p: Vec<u32> = tok.split(':').filter_map(|x| x.parse().ok()).collect();
            if p.len() == 3 {
                hms = Some((p[0], p[1], p[2]));
            }
        } else if let Ok(n) = tok.parse::<u32>() {
            if day.is_none() && n <= 31 && tok.len() <= 2 {
                day = Some(n);
            } else if year.is_none() {
                year = Some(if n < 70 {
                    2000 + n
                } else if n < 100 {
                    1900 + n
                } else {
                    n
                });
            }
        } else if let Some(m) = months
            .iter()
            .position(|m| tok.to_ascii_lowercase().starts_with(m))
        {
            month = Some(m as u32 + 1);
        }
    }
    let (d, m, y, (hh, mm, ss)) = (day?, month?, year?, hms.unwrap_or((0, 0, 0)));
    // RFC 6265, section 5.1.1: out-of-range fields make the date invalid
    // (and unchecked they overflowed the arithmetic below)
    if !(1..=31).contains(&d) || y < 1601 || hh > 23 || mm > 59 || ss > 59 {
        return None;
    }
    // days from civil (Howard Hinnant)
    let y = if m <= 2 { y as i64 - 1 } else { y as i64 };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = days * 86400 + (hh * 3600 + mm * 60 + ss) as i64;
    if secs < 0 {
        return Some(SystemTime::UNIX_EPOCH);
    }
    // a year too far ahead for the clock type is simply "far in the future"
    Some(
        SystemTime::UNIX_EPOCH
            .checked_add(Duration::from_secs(secs as u64))
            .unwrap_or_else(|| SystemTime::now() + MAX_LIFETIME),
    )
}

impl CookieJar {
    pub fn new() -> Self {
        Self::default()
    }

    /// Store a `Set-Cookie` header value received from `url`.
    pub fn set_from_header(&mut self, url: &Url, header: &str, from_script: bool) {
        let mut parts = header.split(';');
        let Some(nv) = parts.next() else { return };
        let (name, value) = match nv.split_once('=') {
            Some((n, v)) => (n.trim().to_string(), v.trim().trim_matches('"').to_string()),
            None => (String::new(), nv.trim().to_string()),
        };
        if name.is_empty() && value.is_empty() {
            return;
        }
        let host = url.host_str().to_string();
        let mut c = Cookie {
            name,
            value,
            domain: host.clone(),
            host_only: true,
            path: default_path(url),
            expires: None,
            secure: false,
            http_only: false,
        };
        let mut max_age_set = false;
        for attr in parts {
            let (k, v) = attr
                .split_once('=')
                .map(|(k, v)| (k.trim(), v.trim()))
                .unwrap_or((attr.trim(), ""));
            match k.to_ascii_lowercase().as_str() {
                "domain" => {
                    let d = v.trim_start_matches('.').to_ascii_lowercase();
                    if d.is_empty() {
                        continue;
                    }
                    if !domain_match(&host, &d) || !d.contains('.') && d != host {
                        return; // foreign or top-level domain: reject
                    }
                    c.domain = d;
                    c.host_only = false;
                }
                "path" if v.starts_with('/') => c.path = v.to_string(),
                "max-age" => {
                    if let Ok(secs) = v.parse::<i64>() {
                        max_age_set = true;
                        c.expires = Some(if secs <= 0 {
                            SystemTime::UNIX_EPOCH
                        } else {
                            // capped: adding an enormous Max-Age to the
                            // clock overflows, and that used to panic
                            SystemTime::now() + Duration::from_secs(secs as u64).min(MAX_LIFETIME)
                        });
                    }
                }
                "expires" if !max_age_set => {
                    c.expires = parse_http_date(v).map(|t| t.min(SystemTime::now() + MAX_LIFETIME))
                }
                "secure" => c.secure = true,
                "httponly" => c.http_only = true,
                _ => {}
            }
        }
        if from_script && c.http_only {
            return;
        }
        if c.secure && url.scheme != "https" {
            return;
        }
        self.cookies
            .retain(|o| !(o.name == c.name && o.domain == c.domain && o.path == c.path));
        if c.expires.map(|e| e > SystemTime::now()).unwrap_or(true) {
            self.cookies.push(c);
        }
    }

    /// The `Cookie` header value for a request to `url` (None if empty).
    pub fn header_for(&self, url: &Url, from_script: bool) -> Option<String> {
        let host = url.host_str();
        let now = SystemTime::now();
        let mut matching: Vec<&Cookie> = self
            .cookies
            .iter()
            .filter(|c| {
                (if c.host_only {
                    host == c.domain
                } else {
                    domain_match(host, &c.domain)
                }) && path_match(&url.path, &c.path)
                    && (!c.secure || url.scheme == "https")
                    && c.expires.map(|e| e > now).unwrap_or(true)
                    && !(from_script && c.http_only)
            })
            .collect();
        if matching.is_empty() {
            return None;
        }
        matching.sort_by(|a, b| b.path.len().cmp(&a.path.len()));
        Some(
            matching
                .iter()
                .map(|c| {
                    if c.name.is_empty() {
                        c.value.clone()
                    } else {
                        format!("{}={}", c.name, c.value)
                    }
                })
                .collect::<Vec<_>>()
                .join("; "),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whatever a server (or a page's `document.cookie`) writes for a
    /// cookie's lifetime, the jar must not panic: it runs on the network
    /// threads, with the jar locked.
    #[test]
    fn lifetimes_never_panic() {
        let u = Url::parse("https://www.example.com/").unwrap();
        let mut j = CookieJar::new();
        for attr in [
            "Max-Age=9223372036854775807",
            "Max-Age=-9223372036854775808",
            "Max-Age=0",
            "Max-Age=99999999999999999999999",
            "Max-Age=",
            "Expires=Fri, 31 Dec 99999999999 23:59:59 GMT",
            "Expires=Fri, 31 Dec 4294967295 23:59:59 GMT",
            "Expires=Fri, 31 Dec 9999 99999999:99999999:99999999 GMT",
            "Expires=Fri, 31 Dec 9999 4294967295:4294967295:4294967295 GMT",
            "Expires=Fri, 0 Dec 2030 00:00:00 GMT",
            "Expires=Fri, 32 Dec 2030 00:00:00 GMT",
            "Expires=Thu, 01 Jan 1970 00:00:00 GMT",
            "Expires=Thu, 01 Jan 0 00:00:00 GMT",
            "Expires=garbage",
            "Expires=",
        ] {
            j.set_from_header(&u, &format!("c=1; {attr}"), false);
            j.set_from_header(&u, &format!("c=1; {attr}"), true);
        }
        // a huge lifetime is a cookie that stays, for a bounded time
        j.set_from_header(&u, "long=1; Max-Age=9223372036854775807", false);
        assert!(j.header_for(&u, false).unwrap().contains("long=1"));
        let c = j.cookies.iter().find(|c| c.name == "long").unwrap();
        let left = c
            .expires
            .unwrap()
            .duration_since(SystemTime::now())
            .unwrap();
        assert!(
            left <= MAX_LIFETIME && left > MAX_LIFETIME - Duration::from_secs(60),
            "{left:?}"
        );
        // and a date in the past still deletes
        j.set_from_header(&u, "long=1; Expires=Thu, 01 Jan 1970 00:00:00 GMT", false);
        assert!(!j.cookies.iter().any(|c| c.name == "long"));
    }
    #[test]
    fn jar() {
        let u = Url::parse("https://www.example.com/a/b").unwrap();
        let mut j = CookieJar::new();
        j.set_from_header(&u, "sid=1; Path=/; HttpOnly", false);
        j.set_from_header(
            &u,
            "theme=dark; Domain=example.com; Path=/; Max-Age=3600",
            false,
        );
        j.set_from_header(&u, "evil=1; Domain=other.com", false);
        j.set_from_header(&u, "local=x", false); // path /a
        let other = Url::parse("https://api.example.com/x").unwrap();
        assert_eq!(j.header_for(&other, false).as_deref(), Some("theme=dark"));
        let h = j
            .header_for(&Url::parse("https://www.example.com/a/c").unwrap(), false)
            .unwrap();
        assert!(h.contains("sid=1") && h.contains("theme=dark") && h.contains("local=x"));
        assert!(
            !j.header_for(&u, true).unwrap().contains("sid"),
            "HttpOnly hidden from script"
        );
        j.set_from_header(&u, "theme=; Domain=example.com; Path=/; Max-Age=0", false);
        assert!(j.header_for(&other, false).is_none());
        let t = parse_http_date("Wed, 21 Oct 2015 07:28:00 GMT").unwrap();
        assert_eq!(
            t.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs(),
            1445412480
        );
    }
}
