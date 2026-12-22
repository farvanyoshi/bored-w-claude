//! Where an address is: on the internet, on the local network or on this
//! computer (the address spaces of the Local Network Access draft), and the
//! ports no page may use.
//!
//! Routers, printers and programs that listen on this computer often trust
//! whoever can reach them. A page from the internet can't reach them, but
//! the browser it runs in can; so what a page loads may only come from a
//! space that is as public as its own, or more. The check is on the address
//! that is connected to, not on the name, whose owner can point it anywhere
//! at any time (DNS rebinding).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Ordered from the most public to the most private.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Space {
    #[default]
    Public,
    Local,
    Loopback,
}

impl Space {
    pub fn of(ip: IpAddr) -> Space {
        match ip {
            IpAddr::V4(ip) => Space::of_v4(ip),
            IpAddr::V6(ip) => Space::of_v6(ip),
        }
    }

    fn of_v4(ip: Ipv4Addr) -> Space {
        let [a, b, ..] = ip.octets();
        match a {
            // (connecting to 0.0.0.0 reaches this computer)
            0 | 127 => Space::Loopback,
            10 => Space::Local,
            100 if b & 0xc0 == 64 => Space::Local, // the provider's
            169 if b == 254 => Space::Local,
            172 if b & 0xf0 == 16 => Space::Local,
            192 if b == 168 => Space::Local,
            198 if b & 0xfe == 18 => Space::Local, // test networks
            // multicast, reserved and broadcast addresses
            224.. => Space::Local,
            _ => Space::Public,
        }
    }

    fn of_v6(ip: Ipv6Addr) -> Space {
        let s = ip.segments();
        let v4 = |hi: u16, lo: u16| Ipv4Addr::from(u32::from(hi) << 16 | u32::from(lo));
        match s {
            [0, 0, 0, 0, 0, 0, 0, 0 | 1] => Space::Loopback,
            // an IPv4 address in IPv6 clothes: mapped, compatible,
            // translated (NAT64) and 6to4
            [0, 0, 0, 0, 0, 0 | 0xffff, hi, lo] => Space::of_v4(v4(hi, lo)),
            [0x64, 0xff9b, 0, 0, 0, 0, hi, lo] => Space::of_v4(v4(hi, lo)),
            [0x2002, hi, lo, ..] => Space::of_v4(v4(hi, lo)),
            [0x64, 0xff9b, 1, ..] => Space::Local,
            // unique local, link-local, site-local, multicast
            [a, ..] if a & 0xfe00 == 0xfc00 || a >= 0xfe80 => Space::Local,
            _ => Space::Public,
        }
    }

    /// The space of a URL's host, if that can be told without asking DNS.
    pub fn of_host(host: &str) -> Option<Space> {
        let host = host.strip_suffix('.').unwrap_or(host);
        if host == "localhost" || host.ends_with(".localhost") {
            return Some(Space::Loopback);
        }
        let v6 = host.strip_prefix('[').and_then(|h| h.strip_suffix(']'));
        let ip = match v6 {
            Some(v6) => IpAddr::V6(v6.parse().ok()?),
            None => IpAddr::V4(host.parse().ok()?),
        };
        Some(Space::of(ip))
    }
}

impl std::fmt::Display for Space {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Space::Public => "the internet",
            Space::Local => "the local network",
            Space::Loopback => "this computer",
        })
    }
}

/// Is `port` one that http(s) URLs may not use (Fetch, "bad port")? Behind
/// them are services that act on lines of text, such as mail servers, and
/// would obey those a page hides in a request.
pub fn blocked_port(port: u16) -> bool {
    const BLOCKED: [u16; 83] = [
        0, 1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95,
        101, 102, 103, 104, 109, 110, 111, 113, 115, 117, 119, 123, 135, 137, 139, 143, 161, 179,
        389, 427, 465, 512, 513, 514, 515, 526, 530, 531, 532, 540, 548, 554, 556, 563, 587, 601,
        636, 989, 990, 993, 995, 1719, 1720, 1723, 2049, 3659, 4045, 4190, 5060, 5061, 6000, 6566,
        6665, 6666, 6667, 6668, 6669, 6679, 6697, 10080,
    ];
    BLOCKED.binary_search(&port).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::url::Url;

    #[test]
    fn addresses_have_a_space() {
        for (host, space) in [
            ("8.8.8.8", Space::Public),
            ("172.15.0.1", Space::Public),
            ("172.32.0.1", Space::Public),
            ("100.128.0.1", Space::Public),
            ("[2606:4700::1111]", Space::Public),
            ("[::ffff:8.8.8.8]", Space::Public),
            ("10.1.2.3", Space::Local),
            ("172.16.0.1", Space::Local),
            ("172.31.255.255", Space::Local),
            ("192.168.1.1", Space::Local),
            ("169.254.169.254", Space::Local),
            ("100.64.0.1", Space::Local),
            ("255.255.255.255", Space::Local),
            ("[fd00::1]", Space::Local),
            ("[fe80::1]", Space::Local),
            ("[::ffff:192.168.1.1]", Space::Local),
            ("[64:ff9b::a00:1]", Space::Local),
            ("[2002:c0a8:101::1]", Space::Local),
            ("127.0.0.1", Space::Loopback),
            ("0.0.0.0", Space::Loopback),
            ("[::]", Space::Loopback),
            ("[::1]", Space::Loopback),
            ("[::ffff:127.0.0.1]", Space::Loopback),
            ("[::7f00:1]", Space::Loopback),
            // however a URL writes it
            ("2130706433", Space::Loopback),
            ("0x7f.1", Space::Loopback),
            ("0300.0250.1.1", Space::Local),
            ("localhost", Space::Loopback),
            ("LOCALHOST.", Space::Loopback),
            ("a.localhost", Space::Loopback),
        ] {
            let url = Url::parse(&format!("http://{host}/")).unwrap();
            assert_eq!(Space::of_host(url.host_str()), Some(space), "{host}");
        }
        for name in ["example.com", "localhost.example.com", "127.0.0.1.example"] {
            assert_eq!(Space::of_host(name), None, "{name}");
        }
        assert!(Space::Public < Space::Local && Space::Local < Space::Loopback);
    }

    #[test]
    fn mail_and_chat_ports_are_blocked() {
        for p in [0, 22, 25, 110, 6000, 6667, 6697, 10080] {
            assert!(blocked_port(p), "{p}");
        }
        for p in [80, 443, 3000, 5000, 6001, 8000, 8080, 9000, 65535] {
            assert!(!blocked_port(p), "{p}");
        }
    }
}
