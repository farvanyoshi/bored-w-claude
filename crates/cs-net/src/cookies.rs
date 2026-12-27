//! The cookie jar (RFC 6265bis), with the public-suffix list, `SameSite`
//! and the `__Host-` and `__Secure-` name prefixes.
//! Cookies with an expiry date can be saved to a file and loaded again;
//! session cookies are never written. Saving merges this jar's changes into
//! the file under a lock, so several browsers can share it.

use cs_mem::LeanSort;
use std::collections::HashSet;
use std::fs::TryLockError;
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::psl;
use crate::url::Url;

/// The longest a cookie may live, whatever `Max-Age` or `Expires` asks
/// for (400 days, as in current browsers).
pub const MAX_LIFETIME: Duration = Duration::from_secs(400 * 86400);
/// How long after it was set a cookie without a `SameSite` goes along with a
/// `POST` from another site too: sign-ins come back that way (Chromium's
/// "Lax+POST").
const LAX_POST: Duration = Duration::from_secs(120);
/// Cookies kept per registrable domain and in all (the oldest go first), and the
/// most a cookie's name and value may hold together, as in current
/// browsers.
pub const MAX_PER_DOMAIN: usize = 180;
pub const MAX_COOKIES: usize = 3000;
pub const MAX_COOKIE_BYTES: usize = 4096;
/// A longer attribute value is ignored (RFC 6265bis 5.6).
const MAX_ATTRIBUTE_BYTES: usize = 1024;
/// The first line of a cookie file, and the most such a file may hold
/// (more than a full jar needs).
const FILE_HEADER: &str = "# cellsurf cookies 1";
const MAX_FILE_BYTES: u64 = 64 << 20;

/// A cookie's `SameSite`: which requests of other sites' pages it goes
/// along with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SameSite {
    /// None given: like `Lax`, but for a while after it was set a `POST`
    /// from another site has it too.
    #[default]
    Unset,
    /// All of them.
    None,
    /// Going to the site with `GET`: a link.
    Lax,
    Strict,
}

/// Who is asking for cookies, or setting them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// A script of the site.
    Script,
    /// A script of the site, in a frame of another site's page.
    FrameScript,
    /// A request that the user or a page of the same site makes.
    SameSite,
    /// Another site's page sends the user there, with a method that only
    /// reads (`GET`), or another one.
    Link,
    Post,
    /// Another site's page loads something.
    CrossSite,
}

impl Access {
    /// May a request of this kind carry `c`?
    fn sees(self, c: &Cookie, now: SystemTime) -> bool {
        match self {
            Access::Script => !c.http_only,
            Access::FrameScript => !c.http_only && c.same_site == SameSite::None,
            Access::SameSite => true,
            Access::Link => c.same_site != SameSite::Strict,
            Access::Post if c.same_site == SameSite::Unset => {
                now.duration_since(c.created).unwrap_or_default() < LAX_POST
            }
            Access::Post | Access::CrossSite => c.same_site == SameSite::None,
        }
    }
}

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
    pub same_site: SameSite,
    pub created: SystemTime,
}

/// What makes two cookies the same one: name, domain and path.
type Key = (String, String, String);

impl Cookie {
    fn key(&self) -> Key {
        (self.name.clone(), self.domain.clone(), self.path.clone())
    }
}

#[derive(Default, Debug)]
pub struct CookieJar {
    pub cookies: Vec<Cookie>,
    /// Cookies whose place in the file this jar has changed (at most
    /// `MAX_COOKIES`), and whether any did since the last save.
    dirty: HashSet<Key>,
    unsaved: bool,
}

/// A field of a cookie file line: tabs separate fields, so they are
/// escaped (the other control characters never get into the jar).
fn escape(s: &str) -> String {
    s.replace('%', "%25").replace('\t', "%09")
}

fn unescape(s: &str) -> String {
    s.replace("%09", "\t").replace("%25", "%")
}

/// One cookie file line; None if it is malformed or has expired.
fn parse_line(line: &str, now: SystemTime) -> Option<Cookie> {
    let f: Vec<&str> = line.split('\t').collect();
    let [domain, path, expires, flags, name, value] = f[..] else {
        return None;
    };
    let expires = UNIX_EPOCH.checked_add(Duration::from_secs(expires.parse().ok()?))?;
    let c = Cookie {
        name: unescape(name),
        value: unescape(value),
        domain: unescape(domain),
        host_only: flags.contains('h'),
        path: unescape(path),
        expires: Some(expires.min(now + MAX_LIFETIME)),
        secure: flags.contains('s'),
        http_only: flags.contains('o'),
        same_site: match () {
            _ if flags.contains('n') => SameSite::None,
            _ if flags.contains('l') => SameSite::Lax,
            _ if flags.contains('t') => SameSite::Strict,
            _ => SameSite::Unset,
        },
        created: UNIX_EPOCH,
    };
    let text = [&c.name, &c.value, &c.domain, &c.path];
    let clean = !text
        .iter()
        .any(|s| s.chars().any(|ch| ch.is_ascii_control() && ch != '\t'));
    (clean
        && expires > now
        && !c.domain.is_empty()
        && c.path.starts_with('/')
        && c.name.len() + c.value.len() <= MAX_COOKIE_BYTES)
        .then_some(c)
}

/// An exclusive lock on the file `path`, held until it is dropped. Waits
/// up to a second for another holder.
fn lock_file(path: &Path) -> io::Result<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if start.elapsed() < Duration::from_secs(1) => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// Replace `path` with `bytes` atomically, readable by the owner only.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let result = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| {
            f.write_all(bytes)?;
            f.sync_all()
        })
        .and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn default_path(url: &Url) -> String {
    match url.path.rfind('/') {
        Some(0) | None => "/".into(),
        Some(i) => url.path[..i].to_string(),
    }
}

/// Is `host` an IP address? An IPv6 one is in brackets; an IPv4 one ends
/// in a number (the WHATWG URL Standard's test, which also covers forms
/// such as `127.1` that the URL parser keeps as written). No host name
/// does.
pub(crate) fn is_ip_address(host: &str) -> bool {
    let last = host
        .strip_suffix('.')
        .unwrap_or(host)
        .rsplit('.')
        .next()
        .unwrap_or("");
    let hex = last.strip_prefix("0x").or_else(|| last.strip_prefix("0X"));
    host.starts_with('[')
        || (!last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()))
        || hex.is_some_and(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// RFC 6265, 5.1.3: the same host, or a host name under `domain`. An IP
/// address matches only itself.
fn domain_match(host: &str, domain: &str) -> bool {
    host == domain
        || (!is_ip_address(host)
            && host.ends_with(domain)
            && host[..host.len() - domain.len()].ends_with('.'))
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

    /// Store a `Set-Cookie` header value received from `url`, or what a
    /// script of the site wrote to `document.cookie`.
    pub fn set_from_header(&mut self, url: &Url, header: &str, from_script: bool) {
        let by = if from_script {
            Access::Script
        } else {
            Access::SameSite
        };
        self.set(url, header, by);
    }

    /// Store a `Set-Cookie` header value.
    pub fn set(&mut self, url: &Url, header: &str, by: Access) {
        // RFC 6265bis 5.6: a cookie with control characters (a tab aside)
        // is ignored. Kept, a line break in it would become a header line
        // of its own in every later request to the site.
        if header.chars().any(|c| c.is_ascii_control() && c != '\t') {
            return;
        }
        let mut parts = header.split(';');
        let Some(nv) = parts.next() else { return };
        let (name, value) = match nv.split_once('=') {
            Some((n, v)) => (n.trim().to_string(), v.trim().trim_matches('"').to_string()),
            None => (String::new(), nv.trim().to_string()),
        };
        if (name.is_empty() && value.is_empty()) || name.len() + value.len() > MAX_COOKIE_BYTES {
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
            same_site: SameSite::Unset,
            created: SystemTime::now(),
        };
        let mut max_age_set = false;
        for attr in parts {
            let (k, v) = attr
                .split_once('=')
                .map(|(k, v)| (k.trim(), v.trim()))
                .unwrap_or((attr.trim(), ""));
            if v.len() > MAX_ATTRIBUTE_BYTES {
                continue;
            }
            match k.to_ascii_lowercase().as_str() {
                "domain" => {
                    let d = v.trim_start_matches('.').to_ascii_lowercase();
                    if d.is_empty() {
                        continue;
                    }
                    if !domain_match(&host, &d) {
                        return;
                    }
                    if psl::is_public_suffix(&d) {
                        // it would go to everybody under `d`
                        if d != host {
                            return;
                        }
                        continue;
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
                "samesite" => {
                    c.same_site = match v.to_ascii_lowercase().as_str() {
                        "none" => SameSite::None,
                        "lax" => SameSite::Lax,
                        "strict" => SameSite::Strict,
                        _ => SameSite::Unset,
                    }
                }
                _ => {}
            }
        }
        // The name can promise how the cookie was set (a nameless one's
        // value would be read as its name). Otherwise a subdomain, or
        // whoever runs the network, could plant one.
        let named = if c.name.is_empty() { &c.value } else { &c.name };
        let promises = |prefix: &str| {
            named
                .get(..prefix.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(prefix))
        };
        let (host_prefix, secure_prefix) = (promises("__Host-"), promises("__Secure-"));
        if (host_prefix || secure_prefix) && (!c.secure || c.name.is_empty())
            || host_prefix && !(c.host_only && c.path == "/")
        {
            return;
        }
        // for every site to see, but not for everybody on the way
        if c.same_site == SameSite::None && !c.secure {
            return;
        }
        // another site's page can't set what it wouldn't be shown
        let frame = matches!(by, Access::CrossSite | Access::FrameScript);
        if frame && c.same_site != SameSite::None {
            return;
        }
        // RFC 6265bis 5.7: a script can neither make an HttpOnly cookie nor
        // replace one
        let key = c.key();
        if matches!(by, Access::Script | Access::FrameScript)
            && (c.http_only || self.cookies.iter().any(|o| o.http_only && o.key() == key))
        {
            return;
        }
        let secure = url.is_potentially_trustworthy();
        if c.secure && !secure {
            return;
        }
        // nor can plain http, where anybody may have written this, replace
        // or hide a cookie that came over https
        let hides = |o: &Cookie| {
            o.secure
                && o.name == c.name
                && (domain_match(&o.domain, &c.domain) || domain_match(&c.domain, &o.domain))
                && path_match(&c.path, &o.path)
        };
        if !secure && self.cookies.iter().any(hides) {
            return;
        }
        let now = SystemTime::now();
        // an expiry date, even a past one, says what the file should hold
        let mut in_file = c.expires.is_some();
        self.cookies.retain(|o| {
            let same = o.key() == key;
            in_file |= same && o.expires.is_some();
            !same && o.expires.is_none_or(|e| e > now)
        });
        if c.expires.is_none_or(|e| e > now) {
            self.push(c);
        }
        if in_file && self.dirty.len() < MAX_COOKIES {
            self.dirty.insert(key);
            self.unsaved = true;
        }
    }

    /// Add a cookie. When full, the domain's oldest goes first (one that
    /// scripts and plain http can write, if there is one), then the jar's
    /// oldest.
    fn push(&mut self, c: Cookie) {
        let owner = psl::registrable(&c.domain).unwrap_or(&c.domain);
        let theirs = self.cookies.iter().enumerate();
        let theirs = theirs.filter(|(_, o)| domain_match(&o.domain, owner));
        if theirs.clone().count() >= MAX_PER_DOMAIN {
            if let Some((i, _)) = theirs.min_by_key(|(i, o)| (o.secure || o.http_only, *i)) {
                self.cookies.remove(i);
            }
        }
        if self.cookies.len() >= MAX_COOKIES {
            self.cookies.remove(0);
        }
        self.cookies.push(c);
    }

    /// Add the unexpired cookies saved in `path`; a missing file is fine.
    /// A file that is not a cookie file is set aside as `*.corrupt`, and
    /// that is reported as an error. After any other error the file is
    /// still there, and must not be saved over.
    pub fn load(&mut self, path: &Path) -> io::Result<()> {
        let file = match std::fs::File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
        let text = std::str::from_utf8(&bytes)
            .ok()
            .filter(|_| bytes.len() as u64 <= MAX_FILE_BYTES)
            .filter(|t| t.lines().next() == Some(FILE_HEADER));
        let Some(text) = text else {
            let aside = path.with_extension("corrupt");
            std::fs::rename(path, &aside)?;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("not a cookie file; moved to {}", aside.display()),
            ));
        };
        let now = SystemTime::now();
        let saved = text.lines().skip(1).filter_map(|l| parse_line(l, now));
        self.cookies.extend(saved);
        let extra = self.cookies.len().saturating_sub(MAX_COOKIES);
        self.cookies.drain(..extra);
        Ok(())
    }

    /// Is there something new to [`save`](Self::save)?
    pub fn changed(&self) -> bool {
        self.unsaved
    }

    /// The cookie file's contents: the unexpired cookies that have an
    /// expiry date.
    fn serialize(&self) -> String {
        let now = SystemTime::now();
        let mut out = format!("{FILE_HEADER}\n");
        for c in &self.cookies {
            let Some(expires) = c.expires.filter(|e| *e > now) else {
                continue;
            };
            let secs = expires.duration_since(UNIX_EPOCH).unwrap_or_default();
            let flags: String = [
                (c.host_only, 'h'),
                (c.secure, 's'),
                (c.http_only, 'o'),
                (c.same_site == SameSite::None, 'n'),
                (c.same_site == SameSite::Lax, 'l'),
                (c.same_site == SameSite::Strict, 't'),
            ]
            .iter()
            .filter_map(|&(on, ch)| on.then_some(ch))
            .collect();
            out.push_str(&format!(
                "{}\t{}\t{}\t{flags}\t{}\t{}\n",
                escape(&c.domain),
                escape(&c.path),
                secs.as_secs(),
                escape(&c.name),
                escape(&c.value),
            ));
        }
        out
    }

    /// Merge this jar's changes into the cookie file at `path`, leaving
    /// what others saved there alone. The file is replaced atomically and is
    /// readable by its owner only. If another process keeps it locked, the
    /// changes stay [`changed`](Self::changed), to be saved later.
    pub fn save(&mut self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let _lock = lock_file(&path.with_extension("lock"))?;
        // on an error from here on, wait for the next change to retry
        self.unsaved = false;
        let mut file = CookieJar::new();
        match file.load(path) {
            // a corrupt file has been set aside: write all we have
            Err(e) if e.kind() == io::ErrorKind::InvalidData => file.cookies = self.cookies.clone(),
            r => r?,
        }
        file.cookies.retain(|c| !self.dirty.contains(&c.key()));
        for c in self
            .cookies
            .iter()
            .filter(|c| self.dirty.contains(&c.key()))
        {
            file.push(c.clone());
        }
        write_private(path, file.serialize().as_bytes())?;
        self.dirty.clear();
        Ok(())
    }

    /// The cookies a request to `url` carries, or a script there sees, if
    /// there are any.
    pub fn header_for(&self, url: &Url, from_script: bool) -> Option<String> {
        let by = if from_script {
            Access::Script
        } else {
            Access::SameSite
        };
        self.get(url, by)
    }

    /// The `Cookie` header value for a request to `url` (None if empty).
    pub fn get(&self, url: &Url, by: Access) -> Option<String> {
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
                    && (!c.secure || url.is_potentially_trustworthy())
                    && c.expires.map(|e| e > now).unwrap_or(true)
                    && by.sees(c, now)
            })
            .collect();
        if matching.is_empty() {
            return None;
        }
        matching.lean_sort_by(|a, b| b.path.len().cmp(&a.path.len()));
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
    /// A cookie a script sets goes into the `Cookie` header of later
    /// requests, so it must not be able to carry a line break or other
    /// control characters (RFC 6265bis 5.6: ignore such a cookie).
    #[test]
    fn cookies_with_control_characters_are_ignored() {
        let u = Url::parse("https://www.example.com/").unwrap();
        let mut j = CookieJar::new();
        for bad in [
            "a=b\r\nX-Injected: 1",
            "a=b\nX-Injected: 1",
            "a=b\rX: 1",
            "a\r\nX-Injected: 1=b",
            "a=b\0c",
            "a=\x7fb",
            "a=b; Path=/\r\nX-Injected: 1",
        ] {
            j.set_from_header(&u, bad, true);
            j.set_from_header(&u, bad, false);
        }
        let h = j.header_for(&u, false).unwrap_or_default();
        assert!(
            !h.chars().any(|c| c.is_control()),
            "control characters in the Cookie header: {h:?}"
        );
        assert!(j.cookies.is_empty(), "{:?}", j.cookies);
        // a tab is allowed, as the specification says
        j.set_from_header(&u, "t=a\tb", true);
        assert_eq!(j.cookies.len(), 1);
    }

    /// The jar can't be grown without bound by one site.
    #[test]
    fn the_jar_has_limits() {
        let u = Url::parse("https://www.example.com/").unwrap();
        let mut j = CookieJar::new();
        // name and value together at most 4096 bytes
        j.set_from_header(&u, &format!("big={}", "x".repeat(5000)), true);
        assert!(j.cookies.is_empty());
        j.set_from_header(&u, &format!("ok={}", "x".repeat(4000)), true);
        assert_eq!(j.cookies.len(), 1);
        // at most MAX_PER_DOMAIN per domain, the oldest go first
        for i in 0..1000 {
            j.set_from_header(&u, &format!("c{i}=1"), true);
        }
        assert_eq!(j.cookies.len(), MAX_PER_DOMAIN);
        assert!(j.cookies.iter().any(|c| c.name == "c999"));
        assert!(!j.cookies.iter().any(|c| c.name == "c0"));
        // and at most MAX_COOKIES in all
        for d in 0..40 {
            let other = Url::parse(&format!("https://site{d}.example/")).unwrap();
            for i in 0..MAX_PER_DOMAIN {
                j.set_from_header(&other, &format!("c{i}=1"), true);
            }
        }
        assert_eq!(j.cookies.len(), MAX_COOKIES);
    }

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

    /// Domain-matching by suffix is for host names (RFC 6265, 5.1.3): a
    /// cookie from an IP address belongs to that address alone. By suffix,
    /// a server at 1.2.3.4 could set `Domain=2.3.4` and reach 10.2.3.4.
    #[test]
    fn addresses_match_only_themselves() {
        let mut j = CookieJar::new();
        let from = Url::parse("http://1.2.3.4/").unwrap();
        for c in [
            "a=1; Domain=2.3.4",
            "b=2; Domain=3.4",
            "own=3; Domain=1.2.3.4",
            "plain=4",
        ] {
            j.set_from_header(&from, c, false);
        }
        let other = Url::parse("http://10.2.3.4/").unwrap();
        assert_eq!(j.header_for(&other, false), None);
        let own = j.header_for(&from, false).unwrap_or_default();
        assert_eq!(own, "own=3; plain=4");
        // also an address written short, which the URL parser keeps
        let short = Url::parse("http://1.2.3/").unwrap();
        j.set_from_header(&short, "s=1; Domain=2.3", false);
        let next = Url::parse("http://5.2.3/").unwrap();
        assert_eq!(j.header_for(&next, false), None);
        // host names still share cookies with their parent domain
        let www = Url::parse("http://www.example.com/").unwrap();
        j.set_from_header(&www, "site=1; Domain=example.com", false);
        let api = Url::parse("http://api.example.com/").unwrap();
        assert_eq!(j.header_for(&api, false).as_deref(), Some("site=1"));
    }

    /// A cookie belongs to an address however a URL spells it: the URL
    /// parser writes every address the one canonical way.
    #[test]
    fn cookies_follow_the_canonical_address() {
        let mut j = CookieJar::new();
        let hex = Url::parse("http://0x7f.1/").unwrap();
        j.set_from_header(&hex, "a=1", false);
        j.set_from_header(&hex, "b=2; Domain=0.1", false);
        let dotted = Url::parse("http://127.0.0.1/").unwrap();
        assert_eq!(j.header_for(&dotted, false).as_deref(), Some("a=1"));
        let other = Url::parse("http://127.1.0.1/").unwrap();
        assert_eq!(j.header_for(&other, false), None);
        let long = Url::parse("http://[0:0:0:0:0:0:0:1]/").unwrap();
        j.set_from_header(&long, "c=3", false);
        let short = Url::parse("http://[::1]/").unwrap();
        assert_eq!(j.header_for(&short, false).as_deref(), Some("c=3"));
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

    /// A file in a fresh directory of its own.
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("cs-cookies-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("cookies")
    }

    #[test]
    fn persistent_cookies_survive_a_save_and_load() {
        use std::os::unix::fs::PermissionsExt;
        let file = scratch("reload");
        let u = Url::parse("https://www.example.com/a/b").unwrap();
        let mut j = CookieJar::new();
        j.set_from_header(&u, "session=1", false);
        assert!(!j.changed(), "session cookies are not saved");
        for c in [
            "host=a%09\tb; Max-Age=3600; Secure; HttpOnly",
            "wide=2; Domain=example.com; Path=/; Expires=Fri, 31 Dec 2100 00:00:00 GMT",
        ] {
            j.set_from_header(&u, c, false);
        }
        assert!(j.changed());
        j.save(&file).unwrap();
        assert!(!j.changed());
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(!std::fs::read_to_string(&file).unwrap().contains("session"));

        let mut back = CookieJar::new();
        back.load(&file).unwrap();
        assert!(!back.changed());
        assert_eq!(back.cookies.len(), 2);
        for (old, new) in j.cookies[1..].iter().zip(&back.cookies) {
            let secs = |c: &Cookie| c.expires.unwrap().duration_since(UNIX_EPOCH).unwrap();
            assert_eq!(secs(old).as_secs(), secs(new).as_secs());
            let mut old = old.clone();
            old.expires = new.expires;
            old.created = new.created; // not in the file
            assert_eq!(&old, new);
        }
        // deleting one is saved too
        back.set_from_header(&u, "host=; Max-Age=0", false);
        assert!(back.changed());
        back.save(&file).unwrap();
        assert!(!std::fs::read_to_string(&file).unwrap().contains("host="));
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn expired_and_malformed_lines_are_not_loaded() {
        let file = scratch("expiry");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let far = u64::MAX;
        std::fs::write(
            &file,
            format!(
                "{FILE_HEADER}\n\
                 a.example\t/\t1\th\told\t1\n\
                 a.example\t/\t{far}\th\toverflow\t1\n\
                 a.example\t/\t9999999999\th\tlong\t1\n\
                 a.example\tnot-a-path\t9999999999\th\tbad\t1\n\
                 garbage\n"
            ),
        )
        .unwrap();
        let mut j = CookieJar::new();
        j.load(&file).unwrap();
        let names: Vec<&str> = j.cookies.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["long"]);
        assert!(j.cookies[0].expires.unwrap() <= SystemTime::now() + MAX_LIFETIME);
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn a_corrupt_file_is_set_aside() {
        let file = scratch("corrupt");
        let mut j = CookieJar::new();
        j.load(&file).expect("a missing file is fine");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"\xff\0junk").unwrap();
        assert!(j.load(&file).is_err());
        assert!(j.cookies.is_empty() && !file.exists());
        assert_eq!(
            std::fs::read(file.with_extension("corrupt")).unwrap(),
            b"\xff\0junk"
        );
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn oversized_attributes_are_ignored() {
        let u = Url::parse("https://example.com/").unwrap();
        let mut j = CookieJar::new();
        j.set_from_header(&u, &format!("a=1; Path=/{}", "x".repeat(2000)), false);
        assert_eq!(j.cookies[0].path, "/");
    }

    #[test]
    fn jars_sharing_a_file_keep_each_others_cookies() {
        let file = scratch("shared");
        let u = Url::parse("https://example.com/").unwrap();
        let saved = || {
            let mut j = CookieJar::new();
            j.load(&file).unwrap();
            j.header_for(&u, false).unwrap_or_default()
        };
        let (mut one, mut two) = (CookieJar::new(), CookieJar::new());
        one.set_from_header(&u, "a=1; Max-Age=60", false);
        one.save(&file).unwrap();
        two.set_from_header(&u, "b=2; Max-Age=60", false);
        two.save(&file).unwrap();
        assert_eq!(saved(), "a=1; b=2");
        // a logout in one is not undone by the other, which still has `b`
        one.set_from_header(&u, "b=; Max-Age=0", false);
        one.save(&file).unwrap();
        two.set_from_header(&u, "c=3; Max-Age=60", false);
        two.save(&file).unwrap();
        assert_eq!(saved(), "a=1; c=3");
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn a_locked_file_is_saved_later() {
        let file = scratch("locked");
        let u = Url::parse("https://example.com/").unwrap();
        let mut j = CookieJar::new();
        j.set_from_header(&u, "a=1; Max-Age=60", false);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let held = lock_file(&file.with_extension("lock")).unwrap();
        assert!(j.save(&file).is_err());
        assert!(j.changed() && !file.exists());
        drop(held);
        j.save(&file).unwrap();
        assert!(!j.changed() && file.exists());
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn scripts_cannot_replace_http_only_cookies() {
        let u = Url::parse("https://example.com/").unwrap();
        let mut j = CookieJar::new();
        j.set_from_header(&u, "id=1; HttpOnly", false);
        j.set_from_header(&u, "id=2", true);
        j.set_from_header(&u, "id=; Max-Age=0", true);
        assert_eq!(j.header_for(&u, false).as_deref(), Some("id=1"));
    }
    fn jar_of(sets: &[(&str, &str)]) -> CookieJar {
        let mut j = CookieJar::new();
        for (url, header) in sets {
            j.set_from_header(&Url::parse(url).unwrap(), header, false);
        }
        j
    }

    fn sees(j: &CookieJar, url: &str, by: Access) -> String {
        j.get(&Url::parse(url).unwrap(), by).unwrap_or_default()
    }

    #[test]
    fn same_site_keeps_cookies_from_other_sites_requests() {
        let https = "https://bank.example/";
        let mut j = jar_of(&[
            (https, "strict=1; Secure; SameSite=Strict"),
            (https, "lax=1; Secure; SameSite=lax"),
            (https, "none=1; Secure; SameSite=None"),
            (https, "unset=1; Secure"),
            // shown to every site, so not in clear text
            (https, "open=1; SameSite=None"),
        ]);
        let all = "strict=1; lax=1; none=1; unset=1";
        assert_eq!(sees(&j, https, Access::SameSite), all);
        assert_eq!(sees(&j, https, Access::Script), all);
        assert_eq!(sees(&j, https, Access::Link), "lax=1; none=1; unset=1");
        assert_eq!(sees(&j, https, Access::CrossSite), "none=1");
        assert_eq!(sees(&j, https, Access::FrameScript), "none=1");
        // a new cookie without SameSite survives the way back from a sign-in
        assert_eq!(sees(&j, https, Access::Post), "none=1; unset=1");
        for c in &mut j.cookies {
            c.created -= LAX_POST;
        }
        assert_eq!(sees(&j, https, Access::Post), "none=1");
        // it is kept in the file
        let file = scratch("samesite");
        let mut j = jar_of(&[
            (https, "strict=1; Secure; Max-Age=60; SameSite=Strict"),
            (https, "lax=1; Secure; Max-Age=60; SameSite=Lax"),
            (https, "none=1; Secure; Max-Age=60; SameSite=None"),
            (https, "unset=1; Secure; Max-Age=60"),
        ]);
        j.save(&file).unwrap();
        let mut j = CookieJar::new();
        j.load(&file).unwrap();
        assert_eq!(sees(&j, https, Access::SameSite), all);
        assert_eq!(sees(&j, https, Access::Link), "lax=1; none=1; unset=1");
        assert_eq!(sees(&j, https, Access::CrossSite), "none=1");
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
        // another site's page doesn't get to set the others
        let mut j = CookieJar::new();
        let u = Url::parse(https).unwrap();
        for v in [
            "a=1; Secure",
            "b=1; Secure; SameSite=Lax",
            "c=1; Secure; SameSite=None",
        ] {
            j.set(&u, v, Access::CrossSite);
        }
        assert_eq!(sees(&j, https, Access::SameSite), "c=1");
    }

    #[test]
    fn nobody_sets_cookies_for_everybody() {
        let j = jar_of(&[
            ("https://a.example.co.uk/", "x=1; Domain=co.uk"),
            ("https://me.github.io/", "x=1; Domain=github.io"),
            ("https://a.example.com/", "x=1; Domain=com"),
            ("https://a.example.com/", "x=1; Domain=other.com"),
        ]);
        assert!(j.cookies.is_empty(), "{:?}", j.cookies);
        // the suffix itself may, for itself
        let j = jar_of(&[("https://github.io/", "x=1; Domain=github.io")]);
        assert!(j.cookies[0].host_only);
        let j = jar_of(&[("https://a.example.co.uk/", "x=1; Domain=example.co.uk")]);
        assert_eq!(
            sees(&j, "https://b.example.co.uk/", Access::SameSite),
            "x=1"
        );
    }

    #[test]
    fn names_keep_their_promises() {
        let https = "https://a.example.com/";
        for bad in [
            "__Host-x=1",
            "__Host-x=1; Secure; Path=/y",
            "__Host-x=1; Secure; Path=/; Domain=example.com",
            "__secure-x=1",
            "=__Host-x=1; Secure; Path=/",
            "__Secure-; Secure",
        ] {
            assert!(jar_of(&[(https, bad)]).cookies.is_empty(), "{bad}");
        }
        for good in [
            "__Host-x=1; Secure; Path=/",
            "__Secure-x=1; Secure; Domain=example.com",
        ] {
            assert_eq!(jar_of(&[(https, good)]).cookies.len(), 1, "{good}");
        }
    }

    /// Anybody on the way can answer for an `http:` site.
    #[test]
    fn plain_http_cannot_replace_secure_cookies() {
        let id = (
            "https://www.example.com/",
            "id=1; Secure; Domain=example.com",
        );
        for (url, header) in [
            ("http://www.example.com/", "id=2"),
            ("http://www.example.com/", "id=2; Domain=example.com"),
            (
                "http://www.example.com/",
                "id=; Domain=example.com; Max-Age=0",
            ),
            (
                "http://other.example.com/",
                "id=2; Domain=example.com; Path=/login",
            ),
        ] {
            let j = jar_of(&[id, (url, header)]);
            let got = sees(&j, "https://www.example.com/login", Access::SameSite);
            assert_eq!(got, "id=1", "{url} {header}");
        }
        // the site itself can, and this computer counts as safe
        let j = jar_of(&[id, ("https://example.com/", "id=2; Domain=example.com")]);
        assert_eq!(sees(&j, "https://example.com/", Access::SameSite), "id=2");
        let j = jar_of(&[("http://localhost:3000/", "id=1; Secure")]);
        assert_eq!(sees(&j, "http://localhost:3000/", Access::SameSite), "id=1");
    }

    /// Filling the jar from many subdomains doesn't sign the user out
    /// elsewhere, and scripts can't push out what they can't write.
    #[test]
    fn a_site_has_its_own_share_of_the_jar() {
        let mut j = jar_of(&[
            ("https://bank.example/", "id=1; Secure"),
            (
                "https://evil.example.com/",
                "sid=1; HttpOnly; Domain=example.com",
            ),
        ]);
        for i in 0..2 * MAX_COOKIES {
            let u = Url::parse(&format!("https://h{i}.example.com/")).unwrap();
            j.set_from_header(&u, &format!("c{i}=1"), true);
        }
        assert_eq!(j.cookies.len(), MAX_PER_DOMAIN + 1);
        assert_eq!(sees(&j, "https://bank.example/", Access::SameSite), "id=1");
        let theirs = sees(&j, "https://www.example.com/", Access::SameSite);
        assert_eq!(theirs, "sid=1");
    }
}
