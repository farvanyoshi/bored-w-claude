//! Proxy configuration from the environment (HTTPS_PROXY, HTTP_PROXY,
//! ALL_PROXY, NO_PROXY) — needed in corporate networks and sandboxes.

#[derive(Clone, Debug, PartialEq)]
pub struct ProxyAddr {
    pub host: String,
    pub port: u16,
    /// `user:password` for Proxy-Authorization: Basic.
    pub auth: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct ProxyConfig {
    pub https: Option<ProxyAddr>,
    pub http: Option<ProxyAddr>,
    pub no_proxy: Vec<String>,
}

fn parse_proxy(v: &str) -> Option<ProxyAddr> {
    let v = v.trim();
    if v.is_empty() {
        return None;
    }
    let rest = v.split_once("://").map(|(_, r)| r).unwrap_or(v);
    let rest = rest.trim_end_matches('/');
    let (auth, hostport) = match rest.rsplit_once('@') {
        Some((a, h)) => (Some(crate::url::percent_decode_str(a)), h),
        None => (None, rest),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) if !h.ends_with(']') || hostport.starts_with('[') => {
            (h.trim_matches(['[', ']']).to_string(), p.parse().ok()?)
        }
        _ => (hostport.to_string(), 80),
    };
    Some(ProxyAddr { host, port, auth })
}

fn env(names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|n| std::env::var(n).ok().filter(|v| !v.is_empty()))
}

impl ProxyConfig {
    pub fn from_env() -> ProxyConfig {
        let all = env(&["ALL_PROXY", "all_proxy"]).and_then(|v| parse_proxy(&v));
        let https = env(&["HTTPS_PROXY", "https_proxy"])
            .and_then(|v| parse_proxy(&v))
            .or_else(|| all.clone());
        let http = env(&["HTTP_PROXY", "http_proxy"])
            .and_then(|v| parse_proxy(&v))
            .or(all);
        let no_proxy = env(&["NO_PROXY", "no_proxy"])
            .map(|v| {
                v.split(',')
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        ProxyConfig {
            https,
            http,
            no_proxy,
        }
    }

    fn bypass(&self, host: &str) -> bool {
        let host = host.trim_matches(['[', ']']).to_ascii_lowercase();
        let ip: Option<[u8; 4]> = {
            let p: Vec<u8> = host.split('.').filter_map(|x| x.parse().ok()).collect();
            if p.len() == 4 && host.split('.').count() == 4 {
                Some([p[0], p[1], p[2], p[3]])
            } else {
                None
            }
        };
        self.no_proxy.iter().any(|e| {
            if e == "*" {
                return true;
            }
            if let (Some(ip), Some((net, bits))) = (ip, e.split_once('/')) {
                let n: Vec<u8> = net.split('.').filter_map(|x| x.parse().ok()).collect();
                if let (4, Ok(bits)) = (n.len(), bits.parse::<u32>()) {
                    let a = u32::from_be_bytes(ip);
                    let b = u32::from_be_bytes([n[0], n[1], n[2], n[3]]);
                    let mask = if bits == 0 {
                        0
                    } else {
                        u32::MAX << (32 - bits.min(32))
                    };
                    return a & mask == b & mask;
                }
                return false;
            }
            let e = e.trim_start_matches("*.").trim_start_matches('.');
            host == e || host.ends_with(&format!(".{e}"))
        })
    }

    /// The proxy to use for a request, if any. Plain-HTTP requests fall
    /// back to the HTTPS proxy (tunnelled with CONNECT) when no HTTP proxy
    /// is configured.
    pub fn for_url(&self, scheme: &str, host: &str) -> Option<(&ProxyAddr, bool)> {
        if self.bypass(host) || crate::url::is_loopback_host(host) {
            return None;
        }
        match scheme {
            "https" | "wss" => self.https.as_ref().map(|p| (p, true)),
            _ => match &self.http {
                Some(p) => Some((p, false)),
                None => self.https.as_ref().map(|p| (p, true)),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_and_bypass() {
        let p = parse_proxy("http://user:p%40ss@proxy.local:3128/").unwrap();
        assert_eq!(
            (p.host.as_str(), p.port, p.auth.as_deref()),
            ("proxy.local", 3128, Some("user:p@ss"))
        );
        let cfg = ProxyConfig {
            https: Some(p.clone()),
            http: None,
            no_proxy: vec![
                ".internal".into(),
                "10.0.0.0/8".into(),
                "example.org".into(),
            ],
        };
        assert!(cfg.for_url("https", "a.internal").is_none());
        assert!(cfg.for_url("https", "10.1.2.3").is_none());
        assert!(cfg.for_url("https", "www.example.org").is_none());
        assert!(cfg.for_url("https", "example.com").is_some());
        assert_eq!(cfg.for_url("http", "example.com").map(|x| x.1), Some(true));
        // this computer is reached directly; names that only look like it
        // go through the proxy like any other name
        for direct in ["localhost", "127.0.0.1", "127.9.8.7", "[::1]"] {
            assert!(cfg.for_url("http", direct).is_none(), "{direct}");
        }
        for name in ["127.0.0.1.attacker.example", "127.attacker.example"] {
            assert!(cfg.for_url("https", name).is_some(), "{name}");
        }
        // however a URL spells this computer, the parser writes it the one way
        for spelling in ["http://0x7f.1/", "http://2130706433/", "http://[0::1]/"] {
            let host = crate::url::Url::parse(spelling).unwrap();
            assert!(cfg.for_url("http", host.host_str()).is_none(), "{spelling}");
        }
    }
}
