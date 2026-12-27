//! Servers that asked to be spoken to over https only (HTTP Strict
//! Transport Security, RFC 6797), kept in a file between runs. Without it
//! whoever runs the network could answer the first `http:` request to a
//! bank in its place.

use cs_mem::LeanSort;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::cookies::{is_ip_address, write_private};
use crate::url::Url;

const MAX_AGE: u64 = 2 * 365 * 86400;
const MAX_HOSTS: usize = 10_000;
const FILE_HEADER: &str = "# cellsurf https-only hosts 1";

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rule {
    /// Seconds since 1970.
    until: u64,
    subdomains: bool,
}

#[derive(Default, Debug)]
pub struct Hsts {
    hosts: HashMap<String, Rule>,
    /// Hosts to be written to the file (or removed from it).
    dirty: HashSet<String>,
}

fn seconds(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// `max-age` and `includeSubDomains`; `None` if the header is malformed.
fn parse(header: &str) -> Option<(u64, bool)> {
    let (mut age, mut subdomains) = (None, false);
    for d in header.split(';') {
        let (k, v) = d.split_once('=').unwrap_or((d, ""));
        match k.trim().to_ascii_lowercase().as_str() {
            "max-age" if age.is_some() => return None,
            "max-age" => {
                let v = v.trim();
                let v = v
                    .strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .unwrap_or(v);
                if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                age = Some(v.parse().unwrap_or(MAX_AGE).min(MAX_AGE));
            }
            "includesubdomains" => subdomains = true,
            _ => {}
        }
    }
    Some((age?, subdomains))
}

fn trimmed(host: &str) -> &str {
    host.strip_suffix('.').unwrap_or(host)
}

/// Turn an `http:` URL into the `https:` one it most likely stands for.
pub fn to_https(url: &mut Url) {
    if url.scheme == "http" {
        url.scheme = "https".into();
        if matches!(url.port, Some(80 | 443)) {
            url.port = None;
        }
    }
}

impl Hsts {
    /// The `Strict-Transport-Security` header of a response from `url`,
    /// which counts only if nobody on the way can have written it.
    pub fn note(&mut self, url: &Url, header: &str) {
        let host = trimmed(url.host_str());
        if url.scheme != "https" || host.is_empty() || is_ip_address(host) {
            return;
        }
        let Some((age, subdomains)) = parse(header) else {
            return;
        };
        let now = seconds(SystemTime::now());
        let until = now + age;
        let new = (age > 0).then_some(Rule { until, subdomains });
        // (a day's difference isn't worth writing the file for)
        let known = self.hosts.get(host).copied();
        if let (Some(a), Some(b)) = (known, new) {
            if a.subdomains == b.subdomains && a.until.abs_diff(b.until) < 86400 {
                return;
            }
        } else if known == new {
            return;
        }
        match new {
            Some(rule) => {
                if self.hosts.len() >= MAX_HOSTS {
                    self.hosts.retain(|_, r| r.until > now);
                }
                if self.hosts.len() >= MAX_HOSTS {
                    return;
                }
                self.hosts.insert(host.to_string(), rule);
            }
            None => {
                self.hosts.remove(host);
            }
        }
        self.dirty.insert(host.to_string());
    }

    fn applies(&self, host: &str) -> bool {
        let now = seconds(SystemTime::now());
        let host = trimmed(host);
        let mut name = Some(host);
        while let Some(n) = name {
            if let Some(r) = self.hosts.get(n) {
                if r.until > now && (r.subdomains || n == host) {
                    return true;
                }
            }
            name = n.split_once('.').map(|(_, up)| up);
        }
        false
    }

    /// Turn an `http:` URL of such a host into an `https:` one.
    pub fn upgrade(&self, url: &mut Url) {
        if self.applies(url.host_str()) {
            to_https(url);
        }
    }

    pub fn changed(&self) -> bool {
        !self.dirty.is_empty()
    }

    /// Add what the file at `path` says; it may be missing.
    pub fn load(&mut self, path: &Path) -> io::Result<()> {
        let text = match std::fs::read_to_string(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            r => r?,
        };
        let now = seconds(SystemTime::now());
        let mut lines = text.lines();
        if lines.next() != Some(FILE_HEADER) {
            return Ok(()); // it will be written anew
        }
        for l in lines.take(MAX_HOSTS) {
            let f: Vec<&str> = l.split('\t').collect();
            let [until, subdomains, host] = f[..] else {
                continue;
            };
            let Ok(until) = until.parse::<u64>() else {
                continue;
            };
            if until > now && !host.is_empty() {
                let rule = Rule {
                    until: until.min(now + MAX_AGE),
                    subdomains: subdomains == "1",
                };
                self.hosts.insert(host.to_string(), rule);
            }
        }
        Ok(())
    }

    /// Bring the file up to date with what changed here, and keep what
    /// other browsers wrote.
    pub fn save(&mut self, path: &Path) -> io::Result<()> {
        let mut file = Hsts::default();
        file.load(path)?;
        for host in self.dirty.drain() {
            match self.hosts.get(&host) {
                Some(r) => file.hosts.insert(host, *r),
                None => file.hosts.remove(&host),
            };
        }
        let mut lines: Vec<String> = file
            .hosts
            .iter()
            .map(|(h, r)| format!("{}\t{}\t{h}\n", r.until, u8::from(r.subdomains)))
            .collect();
        lines.lean_sort();
        write_private(
            path,
            format!("{FILE_HEADER}\n{}", lines.concat()).as_bytes(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upgraded(h: &Hsts, url: &str) -> String {
        let mut u = Url::parse(url).unwrap();
        h.upgrade(&mut u);
        u.to_string()
    }

    fn hsts(url: &str, header: &str) -> Hsts {
        let mut h = Hsts::default();
        h.note(&Url::parse(url).unwrap(), header);
        h
    }

    #[test]
    fn hosts_are_upgraded() {
        let bank = "https://bank.example/";
        let h = hsts(bank, "max-age=1000");
        assert_eq!(
            upgraded(&h, "http://bank.example/x?y"),
            "https://bank.example/x?y"
        );
        assert_eq!(
            upgraded(&h, "http://bank.example:80/"),
            "https://bank.example/"
        );
        assert_eq!(
            upgraded(&h, "http://bank.example:8080/"),
            "https://bank.example:8080/"
        );
        for other in [
            "http://www.bank.example/",
            "http://example/",
            "http://xbank.example/",
        ] {
            assert_eq!(upgraded(&h, other), other);
        }
        let h = hsts(bank, " includeSubDomains ; Max-Age=\"1000\"; preload");
        assert_eq!(
            upgraded(&h, "http://a.b.bank.example/"),
            "https://a.b.bank.example/"
        );
        assert_eq!(
            upgraded(&h, "http://xbank.example/"),
            "http://xbank.example/"
        );
    }

    #[test]
    fn only_https_sites_can_ask() {
        for (url, header) in [
            ("http://bank.example/", "max-age=1000"),
            ("https://127.0.0.1/", "max-age=1000"),
            ("https://[::1]/", "max-age=1000"),
            ("https://bank.example/", "max-age"),
            ("https://bank.example/", "max-age=-1"),
            ("https://bank.example/", "max-age=1; max-age=2"),
            ("https://bank.example/", "includeSubDomains"),
        ] {
            assert!(!hsts(url, header).changed(), "{url} {header}");
        }
        // a server can take it back
        let bank = Url::parse("https://bank.example/").unwrap();
        let mut h = hsts("https://bank.example/", "max-age=99999999999999999999");
        assert!(h.applies("bank.example"));
        h.note(&bank, "max-age=0");
        assert!(!h.applies("bank.example"));
    }

    #[test]
    fn it_is_remembered() {
        let dir = std::env::temp_dir().join(format!("cs-hsts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("hsts");
        let mut a = hsts("https://a.example/", "max-age=1000; includeSubDomains");
        let mut b = hsts("https://b.example/", "max-age=1000");
        a.save(&file).unwrap();
        b.save(&file).unwrap();
        assert!(!a.changed());
        let mut h = Hsts::default();
        h.load(&file).unwrap();
        assert!(h.applies("x.a.example") && h.applies("b.example") && !h.applies("x.b.example"));
        // and forgotten, in the file too
        a.note(&Url::parse("https://a.example/").unwrap(), "max-age=0");
        a.save(&file).unwrap();
        let mut h = Hsts::default();
        h.load(&file).unwrap();
        assert!(!h.applies("a.example") && h.applies("b.example"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
