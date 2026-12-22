//! URL parsing and serialization, following the WHATWG URL Standard closely
//! enough for real-world web content: special schemes, relative
//! resolution, dot-segment removal, percent-encode sets, IPv6 hosts and
//! IDNA (punycode) for internationalized host names.

use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Url {
    /// Lower-case scheme without the colon.
    pub scheme: String,
    pub username: String,
    pub password: String,
    /// ASCII host (lower-case, punycode); IPv6 in brackets. None for
    /// URLs without an authority (data:, about:, mailto:).
    pub host: Option<String>,
    /// Port if not the scheme's default.
    pub port: Option<u16>,
    /// Path (percent-encoded). Starts with `/` for hierarchical URLs.
    pub path: String,
    pub query: Option<String>,
    pub fragment: Option<String>,
    /// "Cannot be a base" URL (data:, javascript:, mailto:, about:blank).
    pub opaque: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UrlError {
    Empty,
    RelativeWithoutBase,
    InvalidHost,
    InvalidPort,
}

impl fmt::Display for UrlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            UrlError::Empty => "empty URL",
            UrlError::RelativeWithoutBase => "relative URL without a base",
            UrlError::InvalidHost => "invalid host",
            UrlError::InvalidPort => "invalid port",
        };
        f.write_str(s)
    }
}

impl std::error::Error for UrlError {}

pub fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        "ftp" => Some(21),
        _ => None,
    }
}

/// Ports of other protocols, whose servers a page could confuse with a
/// request (the Fetch standard's "bad ports").
const BAD_PORTS: [u16; 82] = [
    0, 1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95, 101,
    102, 103, 104, 109, 110, 111, 113, 115, 117, 119, 123, 135, 137, 139, 143, 161, 179, 389, 427,
    465, 512, 513, 514, 515, 526, 530, 531, 532, 540, 548, 554, 556, 563, 587, 601, 636, 989, 990,
    993, 995, 1719, 1720, 1723, 2049, 3659, 4045, 4190, 5060, 5061, 6000, 6566, 6665, 6666, 6667,
    6668, 6669, 6679, 6697,
];

pub fn is_special(scheme: &str) -> bool {
    matches!(scheme, "http" | "https" | "ws" | "wss" | "ftp" | "file")
}

/// Is `host` (as [`Url::host`] holds it) this computer: `localhost`, an
/// address in 127.0.0.0/8, or `[::1]`? Only what the system resolves
/// without asking DNS counts. `127.0.0.1.example.com`, `localhost.` and
/// names under `.localhost` are looked up like any other name (glibc's
/// `files dns`), and whoever answers can point them anywhere.
pub fn is_loopback_host(host: &str) -> bool {
    if host == "localhost" {
        return true;
    }
    match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        Some(v6) => v6
            .parse::<std::net::Ipv6Addr>()
            .is_ok_and(|a| a.is_loopback()),
        None => host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|a| a.is_loopback()),
    }
}

// Percent-encode sets (WHATWG §1.3).
fn in_c0(b: u8) -> bool {
    !(0x20..=0x7E).contains(&b)
}
fn in_fragment(b: u8) -> bool {
    in_c0(b) || matches!(b, b' ' | b'"' | b'<' | b'>' | b'`')
}
fn in_query(b: u8) -> bool {
    in_c0(b) || matches!(b, b' ' | b'"' | b'#' | b'<' | b'>')
}
fn in_special_query(b: u8) -> bool {
    in_query(b) || b == b'\''
}
fn in_path(b: u8) -> bool {
    in_query(b) || matches!(b, b'?' | b'`' | b'{' | b'}')
}
fn in_userinfo(b: u8) -> bool {
    in_path(b)
        || matches!(
            b,
            b'/' | b':' | b';' | b'=' | b'@' | b'[' | b'\\' | b']' | b'^' | b'|'
        )
}
/// `application/x-www-form-urlencoded` / `encodeURIComponent`-like set.
pub fn in_component(b: u8) -> bool {
    in_userinfo(b) || matches!(b, b'$' | b'%' | b'&' | b'+' | b',')
}

pub fn percent_encode(s: &str, set: fn(u8) -> bool) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if set(b) {
            out.push_str(&format!("%{b:02X}"));
        } else {
            out.push(b as char);
        }
    }
    out
}

/// Percent-decode to bytes (invalid escapes are kept literally).
pub fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let h = |c: u8| (c as char).to_digit(16);
            if let (Some(a), Some(c)) = (h(b[i + 1]), h(b[i + 2])) {
                out.push((a * 16 + c) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

pub fn percent_decode_str(s: &str) -> String {
    String::from_utf8_lossy(&percent_decode(s)).into_owned()
}

/// application/x-www-form-urlencoded serialization of one name or value.
pub fn form_encode(s: &str) -> String {
    let mut out = String::new();
    for &b in s.as_bytes() {
        match b {
            b' ' => out.push('+'),
            b'*' | b'-' | b'.' | b'_' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Parse an application/x-www-form-urlencoded string into pairs.
pub fn form_decode(s: &str) -> Vec<(String, String)> {
    s.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            let d = |x: &str| percent_decode_str(&x.replace('+', " "));
            (d(k), d(v))
        })
        .collect()
}

// ---- IDNA / punycode (RFC 3492) ----

fn punycode_encode(input: &[char]) -> Option<String> {
    const BASE: u32 = 36;
    const TMIN: u32 = 1;
    const TMAX: u32 = 26;
    const SKEW: u32 = 38;
    const DAMP: u32 = 700;
    let adapt = |mut delta: u32, num: u32, first: bool| {
        delta = if first { delta / DAMP } else { delta / 2 };
        delta += delta / num;
        let mut k = 0;
        while delta > ((BASE - TMIN) * TMAX) / 2 {
            delta /= BASE - TMIN;
            k += BASE;
        }
        k + (((BASE - TMIN + 1) * delta) / (delta + SKEW))
    };
    let digit = |d: u32| -> char {
        if d < 26 {
            (b'a' + d as u8) as char
        } else {
            (b'0' + (d - 26) as u8) as char
        }
    };
    let mut out: String = input.iter().filter(|c| c.is_ascii()).collect();
    let b = out.len() as u32;
    let mut h = b;
    if b > 0 {
        out.push('-');
    }
    let (mut n, mut delta, mut bias) = (128u32, 0u32, 72u32);
    let total = input.len() as u32;
    while h < total {
        let m = input.iter().map(|&c| c as u32).filter(|&c| c >= n).min()?;
        delta = delta.checked_add((m - n).checked_mul(h + 1)?)?;
        n = m;
        for &c in input {
            let c = c as u32;
            if c < n {
                delta = delta.checked_add(1)?;
            }
            if c == n {
                let mut q = delta;
                let mut k = BASE;
                loop {
                    let t = if k <= bias {
                        TMIN
                    } else if k >= bias + TMAX {
                        TMAX
                    } else {
                        k - bias
                    };
                    if q < t {
                        break;
                    }
                    out.push(digit(t + (q - t) % (BASE - t)));
                    q = (q - t) / (BASE - t);
                    k += BASE;
                }
                out.push(digit(q));
                bias = adapt(delta, h + 1, h == b);
                delta = 0;
                h += 1;
            }
        }
        delta += 1;
        n += 1;
    }
    Some(out)
}

fn host_to_ascii(host: &str) -> Result<String, UrlError> {
    let mut labels = Vec::new();
    for label in host.split(['.', '。', '．', '｡']) {
        let lower: String = label.chars().flat_map(|c| c.to_lowercase()).collect();
        if lower.is_ascii() {
            labels.push(lower);
        } else {
            let chars: Vec<char> = lower.chars().collect();
            labels.push(format!(
                "xn--{}",
                punycode_encode(&chars).ok_or(UrlError::InvalidHost)?
            ));
        }
    }
    Ok(labels.join("."))
}

/// WHATWG "ends in a number": the host's last label (a final empty one
/// aside) is all digits, or a number in the form the IPv4 parser reads.
fn ends_in_a_number(host: &str) -> bool {
    let mut parts: Vec<&str> = host.split('.').collect();
    if parts.last() == Some(&"") {
        if parts.len() == 1 {
            return false;
        }
        parts.pop();
    }
    let last = parts.last().copied().unwrap_or("");
    (!last.is_empty() && last.bytes().all(|b| b.is_ascii_digit())) || ipv4_number(last).is_some()
}

/// WHATWG IPv4 number parser: decimal, `0x` hexadecimal or `0` octal.
/// A number too big for a u64 comes back as u64::MAX, out of range all
/// the same.
fn ipv4_number(part: &str) -> Option<u64> {
    if part.is_empty() {
        return None;
    }
    let (digits, radix) = if let Some(h) = part.strip_prefix("0x").or(part.strip_prefix("0X")) {
        (h, 16)
    } else if part.len() > 1 && part.starts_with('0') {
        (&part[1..], 8)
    } else {
        (part, 10)
    };
    let mut n: u64 = 0;
    for c in digits.chars() {
        let d = c.to_digit(radix)?;
        n = n.saturating_mul(radix as u64).saturating_add(d as u64);
    }
    Some(n)
}

/// WHATWG IPv4 parser, for a host that ends in a number: up to four
/// parts, the last filling the bytes the others leave (`127.1`,
/// `0x7f000001`).
fn parse_ipv4(host: &str) -> Option<std::net::Ipv4Addr> {
    let mut parts: Vec<&str> = host.split('.').collect();
    if parts.len() > 1 && parts.last() == Some(&"") {
        parts.pop();
    }
    if parts.len() > 4 {
        return None;
    }
    let numbers = parts
        .iter()
        .map(|p| ipv4_number(p))
        .collect::<Option<Vec<u64>>>()?;
    let (&last, rest) = numbers.split_last()?;
    if rest.iter().any(|&n| n > 255) || last >= 256u64.pow(5 - numbers.len() as u32) {
        return None;
    }
    let mut ip = last;
    for (i, &n) in rest.iter().enumerate() {
        ip += n << (8 * (3 - i));
    }
    Some(std::net::Ipv4Addr::from(ip as u32))
}

/// WHATWG IPv6 parser (the text between the brackets): eight pieces, at
/// most one `::`, and maybe an IPv4 address in the last two.
fn parse_ipv6(input: &str) -> Option<[u16; 8]> {
    let c: Vec<char> = input.chars().collect();
    let at = |i: usize| c.get(i).copied();
    let mut address = [0u16; 8];
    let (mut piece, mut p) = (0usize, 0usize);
    let mut compress = None;
    if at(0) == Some(':') {
        if at(1) != Some(':') {
            return None;
        }
        p = 2;
        piece = 1;
        compress = Some(1);
    }
    while let Some(ch) = at(p) {
        if piece == 8 {
            return None;
        }
        if ch == ':' {
            if compress.is_some() {
                return None;
            }
            p += 1;
            piece += 1;
            compress = Some(piece);
            continue;
        }
        let (mut value, mut length) = (0u32, 0);
        while length < 4 {
            let Some(d) = at(p).and_then(|c| c.to_digit(16)) else {
                break;
            };
            value = value * 16 + d;
            p += 1;
            length += 1;
        }
        match at(p) {
            Some('.') => {
                // an IPv4 address in the last two pieces
                if length == 0 || piece > 6 {
                    return None;
                }
                p -= length;
                let mut seen = 0;
                while at(p).is_some() {
                    if seen > 0 {
                        if at(p) != Some('.') || seen == 4 {
                            return None;
                        }
                        p += 1;
                    }
                    let mut part: Option<u32> = None;
                    while let Some(d) = at(p).and_then(|c| c.to_digit(10)) {
                        part = match part {
                            None => Some(d),
                            Some(0) => return None,
                            Some(n) => Some(n * 10 + d),
                        };
                        if part > Some(255) {
                            return None;
                        }
                        p += 1;
                    }
                    let part = part? as u16;
                    address[piece] = address[piece] * 0x100 + part;
                    seen += 1;
                    if seen == 2 || seen == 4 {
                        piece += 1;
                    }
                }
                if seen != 4 {
                    return None;
                }
                break;
            }
            Some(':') => {
                p += 1;
                at(p)?;
            }
            Some(_) => return None,
            None => {}
        }
        address[piece] = value as u16;
        piece += 1;
    }
    match compress {
        Some(compress) => {
            let mut swaps = piece - compress;
            let mut i = 7;
            while i != 0 && swaps > 0 {
                address.swap(i, compress + swaps - 1);
                i -= 1;
                swaps -= 1;
            }
        }
        None if piece != 8 => return None,
        None => {}
    }
    Some(address)
}

/// WHATWG IPv6 serializer: lower-case hexadecimal, the first longest run
/// of two or more zero pieces written `::`.
fn serialize_ipv6(a: &[u16; 8]) -> String {
    let (mut compress, mut longest) = (None, 1);
    let mut i = 0;
    while i < 8 {
        let start = i;
        while i < 8 && a[i] == 0 {
            i += 1;
        }
        if i - start > longest {
            compress = Some(start);
            longest = i - start;
        }
        i = i.max(start + 1);
    }
    let mut out = String::new();
    let mut ignore0 = false;
    for (i, &piece) in a.iter().enumerate() {
        if ignore0 && piece == 0 {
            continue;
        }
        ignore0 = false;
        if compress == Some(i) {
            out.push_str(if i == 0 { "::" } else { ":" });
            ignore0 = true;
            continue;
        }
        out.push_str(&format!("{piece:x}"));
        if i != 7 {
            out.push(':');
        }
    }
    out
}

fn parse_host(input: &str, special: bool) -> Result<String, UrlError> {
    if let Some(inner) = input.strip_prefix('[') {
        let inner = inner.strip_suffix(']').ok_or(UrlError::InvalidHost)?;
        let address = parse_ipv6(inner).ok_or(UrlError::InvalidHost)?;
        return Ok(format!("[{}]", serialize_ipv6(&address)));
    }
    if !special {
        // the opaque-host parser: no forbidden host code point (a ':'
        // kept here would read back as the start of a port)
        let forbidden = |c: char| {
            matches!(
                c,
                '\0' | '\t'
                    | '\n'
                    | '\r'
                    | ' '
                    | '#'
                    | '/'
                    | ':'
                    | '<'
                    | '>'
                    | '?'
                    | '@'
                    | '['
                    | '\\'
                    | ']'
                    | '^'
                    | '|'
            )
        };
        if input.chars().any(forbidden) {
            return Err(UrlError::InvalidHost);
        }
        return Ok(percent_encode(input, in_c0));
    }
    let decoded = percent_decode_str(input);
    let ascii = host_to_ascii(&decoded)?;
    if ascii.is_empty()
        || ascii.bytes().any(|b| {
            matches!(
                b,
                0 | b'\t'
                    | b'\n'
                    | b'\r'
                    | b' '
                    | b'#'
                    | b'/'
                    | b':'
                    | b'<'
                    | b'>'
                    | b'?'
                    | b'@'
                    | b'['
                    | b'\\'
                    | b']'
                    | b'^'
                    | b'|'
                    | b'%'
            )
        })
    {
        return Err(UrlError::InvalidHost);
    }
    // a host that ends in a number is an IPv4 address, or an error
    if ends_in_a_number(&ascii) {
        return parse_ipv4(&ascii)
            .map(|a| a.to_string())
            .ok_or(UrlError::InvalidHost);
    }
    Ok(ascii)
}

/// Remove `.` and `..` segments (also their percent-encoded forms).
fn normalize_path(segments: &[&str], special: bool) -> String {
    let mut out: Vec<String> = Vec::new();
    let n = segments.len();
    for (i, seg) in segments.iter().enumerate() {
        let last = i + 1 == n;
        let lower = seg.to_ascii_lowercase();
        let single = lower == "." || lower == "%2e";
        let double = matches!(lower.as_str(), ".." | ".%2e" | "%2e." | "%2e%2e");
        if double {
            out.pop();
            if last {
                out.push(String::new());
            }
        } else if single {
            if last {
                out.push(String::new());
            }
        } else {
            out.push(percent_encode(seg, in_path));
        }
    }
    let _ = special;
    let mut s = String::new();
    for seg in &out {
        s.push('/');
        s.push_str(seg);
    }
    if s.is_empty() {
        s.push('/');
    }
    s
}

impl Url {
    /// Parse an absolute URL.
    pub fn parse(input: &str) -> Result<Url, UrlError> {
        Url::parse_with_base(input, None)
    }

    /// Resolve `input` against this URL (like `new URL(input, base)`).
    pub fn join(&self, input: &str) -> Result<Url, UrlError> {
        Url::parse_with_base(input, Some(self))
    }

    pub fn parse_with_base(input: &str, base: Option<&Url>) -> Result<Url, UrlError> {
        let trimmed = input.trim_matches(|c: char| c <= ' ');
        let cleaned: String = trimmed
            .chars()
            .filter(|&c| c != '\t' && c != '\n' && c != '\r')
            .collect();
        let s = cleaned.as_str();
        // scheme?
        let scheme_end = s.find(':').filter(|&i| {
            i > 0
                && s.as_bytes()[0].is_ascii_alphabetic()
                && s[..i]
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        });
        if let Some(i) = scheme_end {
            let scheme = s[..i].to_ascii_lowercase();
            let rest = &s[i + 1..];
            let special = is_special(&scheme);
            if special {
                if let Some(b) = base.filter(|b| {
                    b.scheme == scheme && !rest.starts_with('/') && !rest.starts_with('\\')
                }) {
                    return Url::relative(rest, b);
                }
                if scheme == "file" {
                    return Url::parse_file(rest, base);
                }
                let after = rest.trim_start_matches(['/', '\\']);
                return Url::parse_authority_and_rest(&scheme, after);
            }
            if let Some(after) = rest.strip_prefix("//") {
                return Url::parse_authority_and_rest(&scheme, after);
            }
            if rest.starts_with('/') {
                let (path, query, fragment) = split_pqf(rest);
                let segments: Vec<&str> = path[1..].split('/').collect();
                return Ok(Url {
                    scheme,
                    username: String::new(),
                    password: String::new(),
                    host: None,
                    port: None,
                    path: normalize_path(&segments, false),
                    query: query.map(|q| percent_encode(q, in_query)),
                    fragment: fragment.map(|f| percent_encode(f, in_fragment)),
                    opaque: false,
                });
            }
            // opaque path (cannot-be-a-base)
            let (path, query, fragment) = split_pqf(rest);
            return Ok(Url {
                scheme,
                username: String::new(),
                password: String::new(),
                host: None,
                port: None,
                path: percent_encode(path, in_c0),
                query: query.map(|q| percent_encode(q, in_query)),
                fragment: fragment.map(|f| percent_encode(f, in_fragment)),
                opaque: true,
            });
        }
        let base = base.ok_or(if s.is_empty() {
            UrlError::Empty
        } else {
            UrlError::RelativeWithoutBase
        })?;
        if base.opaque {
            if let Some(f) = s.strip_prefix('#') {
                let mut u = base.clone();
                u.fragment = Some(percent_encode(f, in_fragment));
                return Ok(u);
            }
            return Err(UrlError::RelativeWithoutBase);
        }
        Url::relative(s, base)
    }

    fn parse_file(rest: &str, base: Option<&Url>) -> Result<Url, UrlError> {
        let (host, path_part) = if let Some(after) = rest
            .strip_prefix("//")
            .or_else(|| rest.strip_prefix("\\\\"))
        {
            let end = after.find(['/', '\\', '?', '#']).unwrap_or(after.len());
            let h = &after[..end];
            let h = if h.eq_ignore_ascii_case("localhost") {
                ""
            } else {
                h
            };
            (h.to_string(), &after[end..])
        } else if rest.starts_with('/') {
            (String::new(), rest)
        } else if let Some(b) = base.filter(|b| b.scheme == "file") {
            return Url::relative(rest, b);
        } else {
            (String::new(), rest)
        };
        let (path, query, fragment) = split_pqf(path_part);
        let p = path.replace('\\', "/");
        // only the slash that starts the path stands outside it: the empty
        // segments after it belong to the path (`file:////x` is `//x`)
        let p = p.strip_prefix('/').unwrap_or(&p);
        let segments: Vec<&str> = p.split('/').collect();
        Ok(Url {
            scheme: "file".into(),
            username: String::new(),
            password: String::new(),
            host: Some(if host.is_empty() {
                String::new()
            } else {
                parse_host(&host, true)?
            }),
            port: None,
            path: normalize_path(&segments, true),
            query: query.map(|q| percent_encode(q, in_query)),
            fragment: fragment.map(|f| percent_encode(f, in_fragment)),
            opaque: false,
        })
    }

    fn parse_authority_and_rest(scheme: &str, after: &str) -> Result<Url, UrlError> {
        let special = is_special(scheme);
        let end = after
            .find(|c: char| c == '/' || c == '?' || c == '#' || (special && c == '\\'))
            .unwrap_or(after.len());
        let authority = &after[..end];
        let rest = &after[end..];
        let (userinfo, hostport) = match authority.rfind('@') {
            Some(i) => (Some(&authority[..i]), &authority[i + 1..]),
            None => (None, authority),
        };
        let (username, password) = match userinfo {
            Some(ui) => {
                let (u, p) = ui.split_once(':').unwrap_or((ui, ""));
                (
                    percent_encode(u, in_userinfo),
                    percent_encode(p, in_userinfo),
                )
            }
            None => (String::new(), String::new()),
        };
        // the host ends at the first ':' outside brackets (WHATWG host state)
        let mut inside = false;
        let colon = hostport.char_indices().find_map(|(i, c)| {
            match c {
                '[' => inside = true,
                ']' => inside = false,
                ':' if !inside => return Some(i),
                _ => {}
            }
            None
        });
        let (host_str, port_str) = match colon {
            Some(i) => (&hostport[..i], Some(&hostport[i + 1..])),
            None => (hostport, None),
        };
        if host_str.is_empty() && special {
            return Err(UrlError::InvalidHost);
        }
        let host = parse_host(host_str, special)?;
        let port = match port_str {
            None | Some("") => None,
            Some(p) => {
                if !p.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(UrlError::InvalidPort);
                }
                let v: u32 = p.parse().map_err(|_| UrlError::InvalidPort)?;
                if v > 65535 {
                    return Err(UrlError::InvalidPort);
                }
                Some(v as u16)
            }
        };
        let port = if port == default_port(scheme) {
            None
        } else {
            port
        };
        let (path, query, fragment) = split_pqf(rest);
        let path = if path.is_empty() {
            if special {
                "/".to_string()
            } else {
                String::new()
            }
        } else {
            let p = if special {
                path.replace('\\', "/")
            } else {
                path.to_string()
            };
            let segments: Vec<&str> = p[1..].split('/').collect();
            normalize_path(&segments, special)
        };
        let qset = if special { in_special_query } else { in_query };
        Ok(Url {
            scheme: scheme.to_string(),
            username,
            password,
            host: Some(host),
            port,
            path,
            query: query.map(|q| percent_encode(q, qset)),
            fragment: fragment.map(|f| percent_encode(f, in_fragment)),
            opaque: false,
        })
    }

    fn relative(s: &str, base: &Url) -> Result<Url, UrlError> {
        let special = is_special(&base.scheme);
        let is_slash = |c: char| c == '/' || (special && c == '\\');
        let mut chars = s.chars();
        let first = chars.next();
        let second = chars.next();
        if first.map(is_slash).unwrap_or(false) && second.map(is_slash).unwrap_or(false) {
            // scheme-relative: //host/path
            if base.scheme == "file" {
                return Url::parse_file(s, None);
            }
            return Url::parse_authority_and_rest(&base.scheme, &s[2..]);
        }
        let qset = if special { in_special_query } else { in_query };
        let mut u = base.clone();
        u.fragment = None;
        if s.is_empty() {
            return Ok(u);
        }
        if let Some(f) = s.strip_prefix('#') {
            u.fragment = Some(percent_encode(f, in_fragment));
            return Ok(u);
        }
        let (path, query, fragment) = split_pqf(s);
        u.fragment = fragment.map(|f| percent_encode(f, in_fragment));
        if path.is_empty() {
            // only query changes
            u.query = query.map(|q| percent_encode(q, qset));
            return Ok(u);
        }
        u.query = query.map(|q| percent_encode(q, qset));
        let path = if special {
            path.replace('\\', "/")
        } else {
            path.to_string()
        };
        let merged = if path.starts_with('/') {
            path
        } else {
            let dir = match base.path.rfind('/') {
                Some(i) => &base.path[..=i],
                None => "/",
            };
            format!("{dir}{path}")
        };
        let segments: Vec<&str> = merged[1..].split('/').collect();
        u.path = normalize_path(&segments, special);
        Ok(u)
    }

    pub fn is_special(&self) -> bool {
        is_special(&self.scheme)
    }

    pub fn host_str(&self) -> &str {
        self.host.as_deref().unwrap_or("")
    }

    /// Port, falling back to the scheme default.
    pub fn port_or_default(&self) -> Option<u16> {
        self.port.or_else(|| default_port(&self.scheme))
    }

    /// `/path?query` for an HTTP request line.
    pub fn path_and_query(&self) -> String {
        let mut s = if self.path.is_empty() {
            "/".to_string()
        } else {
            self.path.clone()
        };
        if let Some(q) = &self.query {
            s.push('?');
            s.push_str(q);
        }
        s
    }

    /// `scheme://host[:port]` (or "null" for opaque origins). A `blob:` URL
    /// has the origin of the http(s) URL within it.
    pub fn origin(&self) -> String {
        if self.scheme == "blob" {
            return match Url::parse(&self.path) {
                Ok(u) if matches!(u.scheme.as_str(), "http" | "https") => u.origin(),
                _ => "null".into(),
            };
        }
        match (&self.host, self.is_special() && self.scheme != "file") {
            (Some(h), true) => match self.port {
                Some(p) => format!("{}://{}:{}", self.scheme, h, p),
                None => format!("{}://{}", self.scheme, h),
            },
            _ => "null".into(),
        }
    }

    /// "Is url potentially trustworthy?" (W3C Secure Contexts): https and
    /// wss URLs, `file:`, `data:` and `about:` URLs, and URLs with an origin
    /// on a loopback host ([`is_loopback_host`]).
    pub fn is_potentially_trustworthy(&self) -> bool {
        if self.scheme == "blob" {
            return Url::parse(&self.path)
                .is_ok_and(|u| u.scheme != "blob" && u.is_potentially_trustworthy());
        }
        matches!(
            self.scheme.as_str(),
            "https" | "wss" | "file" | "data" | "about"
        ) || (self.origin() != "null" && is_loopback_host(self.host_str()))
    }

    /// Is the port one that pages may not reach over HTTP or WebSocket?
    pub fn has_bad_port(&self) -> bool {
        self.port
            .is_some_and(|p| p == 10080 || BAD_PORTS.contains(&p))
    }

    pub fn without_fragment(&self) -> Url {
        let mut u = self.clone();
        u.fragment = None;
        u
    }

    /// The decoded file-system path of a file: URL.
    pub fn to_file_path(&self) -> Option<std::path::PathBuf> {
        if self.scheme != "file" {
            return None;
        }
        Some(std::path::PathBuf::from(percent_decode_str(&self.path)))
    }

    /// The last path segment, decoded.
    pub fn file_name(&self) -> String {
        percent_decode_str(self.path.rsplit('/').next().unwrap_or(""))
    }

    pub fn query_pairs(&self) -> Vec<(String, String)> {
        self.query.as_deref().map(form_decode).unwrap_or_default()
    }
}

fn split_pqf(s: &str) -> (&str, Option<&str>, Option<&str>) {
    let (before_frag, fragment) = match s.find('#') {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let (path, query) = match before_frag.find('?') {
        Some(i) => (&before_frag[..i], Some(&before_frag[i + 1..])),
        None => (before_frag, None),
    };
    (path, query, fragment)
}

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:", self.scheme)?;
        if let Some(h) = &self.host {
            f.write_str("//")?;
            if !self.username.is_empty() || !self.password.is_empty() {
                f.write_str(&self.username)?;
                if !self.password.is_empty() {
                    write!(f, ":{}", self.password)?;
                }
                f.write_str("@")?;
            }
            f.write_str(h)?;
            if let Some(p) = self.port {
                write!(f, ":{p}")?;
            }
        } else if !self.opaque && self.path.starts_with("//") {
            f.write_str("/.")?;
        }
        f.write_str(&self.path)?;
        if let Some(q) = &self.query {
            write!(f, "?{q}")?;
        }
        if let Some(fr) = &self.fragment {
            write!(f, "#{fr}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(base: &str, rel: &str) -> String {
        Url::parse(base).unwrap().join(rel).unwrap().to_string()
    }

    #[test]
    fn absolute_urls() {
        let u = Url::parse("HTTPS://User:Pw@Example.COM:443/a/./b/../c?x=1 2#frag ment").unwrap();
        assert_eq!(u.scheme, "https");
        assert_eq!(u.host_str(), "example.com");
        assert_eq!(u.port, None);
        assert_eq!(
            u.to_string(),
            "https://User:Pw@example.com/a/c?x=1%202#frag%20ment"
        );
        assert_eq!(
            Url::parse("http://example.com").unwrap().to_string(),
            "http://example.com/"
        );
        assert_eq!(
            Url::parse("http://example.com:8080/").unwrap().port,
            Some(8080)
        );
        assert_eq!(
            Url::parse("http://[::1]:3000/x").unwrap().host_str(),
            "[::1]"
        );
        assert_eq!(
            Url::parse("data:text/html,<b>hi</b>").unwrap().path,
            "text/html,<b>hi</b>"
        );
        assert!(Url::parse("data:x").unwrap().opaque);
        assert_eq!(
            Url::parse("file:///tmp/a%20b.html")
                .unwrap()
                .to_file_path()
                .unwrap()
                .to_str(),
            Some("/tmp/a b.html")
        );
        assert_eq!(
            Url::parse("about:blank").unwrap().to_string(),
            "about:blank"
        );
        assert!(Url::parse("http://exa mple.com/").is_err());
        assert!(Url::parse("http://example.com:99999/").is_err());
    }

    #[test]
    fn rfc3986_resolution() {
        // RFC 3986 §5.4 normal and abnormal examples
        let b = "http://a/b/c/d;p?q";
        for (rel, want) in [
            ("g", "http://a/b/c/g"),
            ("./g", "http://a/b/c/g"),
            ("g/", "http://a/b/c/g/"),
            ("/g", "http://a/g"),
            ("//g", "http://g/"),
            ("?y", "http://a/b/c/d;p?y"),
            ("g?y", "http://a/b/c/g?y"),
            ("#s", "http://a/b/c/d;p?q#s"),
            ("g#s", "http://a/b/c/g#s"),
            (";x", "http://a/b/c/;x"),
            ("", "http://a/b/c/d;p?q"),
            (".", "http://a/b/c/"),
            ("./", "http://a/b/c/"),
            ("..", "http://a/b/"),
            ("../", "http://a/b/"),
            ("../g", "http://a/b/g"),
            ("../..", "http://a/"),
            ("../../g", "http://a/g"),
            ("../../../g", "http://a/g"),
            ("/./g", "http://a/g"),
            ("/../g", "http://a/g"),
            ("g.", "http://a/b/c/g."),
            ("..g", "http://a/b/c/..g"),
            ("./../g", "http://a/b/g"),
            ("g;x=1/../y", "http://a/b/c/y"),
            ("http:g", "http://a/b/c/g"),
            ("https://other/x", "https://other/x"),
        ] {
            assert_eq!(r(b, rel), want, "resolving {rel:?}");
        }
    }

    #[test]
    fn idna_and_encoding() {
        let u = Url::parse("https://bücher.example/ü?q=ä").unwrap();
        assert_eq!(u.host_str(), "xn--bcher-kva.example");
        assert_eq!(u.path, "/%C3%BC");
        assert_eq!(u.query.as_deref(), Some("q=%C3%A4"));
        assert_eq!(
            Url::parse("https://münchen.de/").unwrap().host_str(),
            "xn--mnchen-3ya.de"
        );
        assert_eq!(form_encode("a b&c=ü"), "a+b%26c%3D%C3%BC");
        assert_eq!(
            form_decode("a+b=c%26d&x"),
            vec![("a b".into(), "c&d".into()), ("x".into(), "".into())]
        );
        assert_eq!(
            Url::parse("https://a.com:443/").unwrap().origin(),
            "https://a.com"
        );
    }

    #[test]
    fn file_urls_keep_empty_segments() {
        // Only the slash that starts a file: path stands outside it
        // (WHATWG URL Standard), so empty segments at its front stay, and
        // serializing then parsing gives the same URL back.
        let mut wrong = Vec::new();
        for (input, want) in [
            ("file:.//C:/x/y", "file:////C:/x/y"),
            ("file:..//a", "file:////a"),
            ("file:/.//a", "file:////a"),
            ("file://h/.//a", "file://h//a"),
            ("file:////x", "file:////x"),
            ("file:///x", "file:///x"),
            ("file:x", "file:///x"),
            ("file://h", "file://h/"),
        ] {
            let u = Url::parse(input).unwrap();
            let again = Url::parse(&u.to_string()).unwrap();
            if u.to_string() != want || again != u {
                wrong.push(format!("{input} -> {u} -> {again}, expected {want}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn hosts_end_at_the_first_colon() {
        // WHATWG host state: the host ends at the first ':' outside
        // brackets, a port is ASCII digits only, nothing may follow an
        // IPv6 address but a port, and the opaque host of a non-special
        // URL holds no forbidden host code point. Each of these parsed.
        let mut wrong = Vec::new();
        for bad in [
            "htvp://1:db8::",
            "ht4p://K2001:db8::1]:",
            "x://a b/",
            "x://a<b/",
            "x://a^b/",
            "x://a|b/",
            "x://a\\b/",
            "x://a]b/",
            "http://[::1]x/",
            "http://[::1]x:80/",
            "http://a:+80/",
        ] {
            if let Ok(u) = Url::parse(bad) {
                wrong.push(format!("{bad} parsed as {u}"));
            }
        }
        for (good, want) in [
            ("x://h:8080/p", "x://h:8080/p"),
            ("x://user:pw@h:1/", "x://user:pw@h:1/"),
            ("x://[::1]:9/", "x://[::1]:9/"),
            ("x://a%3Ab/", "x://a%3Ab/"),
            ("http://a:/", "http://a/"),
            ("http://a:0080/", "http://a/"),
            ("ftp://[2001:db8::1]:21/", "ftp://[2001:db8::1]/"),
        ] {
            match Url::parse(good) {
                Ok(u) if u.to_string() == want => {}
                other => wrong.push(format!("{good} gave {other:?}, expected {want}")),
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// Parse each input and compare with `want` (None: must fail).
    fn host_table(cases: &[(&str, Option<&str>)]) -> Vec<String> {
        let mut wrong = Vec::new();
        for &(input, want) in cases {
            let got = Url::parse(input).ok().map(|u| u.to_string());
            if got.as_deref() != want {
                wrong.push(format!("{input}: {got:?}, expected {want:?}"));
            }
        }
        wrong
    }

    /// WHATWG IPv4 parser: a host that ends in a number is an address,
    /// in any of the forms the resolver also reads (hex, octal, fewer
    /// parts), serialized as a dotted quad; out of range is an error.
    #[test]
    fn ipv4_hosts() {
        let ok = "http://127.0.0.1/";
        let mut wrong = host_table(&[
            ("http://0x7f.1/", Some(ok)),
            ("http://2130706433/", Some(ok)),
            ("http://0177.0.0.1/", Some(ok)),
            ("http://0x7f000001/", Some(ok)),
            ("http://127.1/", Some(ok)),
            ("http://127.0.1/", Some(ok)),
            ("http://127.0.0.1./", Some(ok)),
            ("http://4294967295/", Some("http://255.255.255.255/")),
            ("http://0x/", Some("http://0.0.0.0/")),
            ("http://1.2.3.4./x", Some("http://1.2.3.4/x")),
            (
                "http://192.168.0.1:8080/x",
                Some("http://192.168.0.1:8080/x"),
            ),
            ("file://0x7f.1/x", Some("file://127.0.0.1/x")),
            // out of range, too many parts, not a number: errors
            ("http://192.168.0.257/", None),
            ("http://1.2.3.4.5/", None),
            ("http://256.256.256.256/", None),
            ("http://0x100000000/", None),
            ("http://4294967296/", None),
            ("http://99999999999999999999999/", None),
            ("http://1.2.3.08/", None),
            ("http://08/", None),
            ("http://foo.09/", None),
            ("http://foo.0x4/", None),
            ("http://127.attacker.1/", None),
            ("http://1..2/", None),
            // names that don't end in a number stay names
            (
                "http://127.0.0.1.attacker.example/",
                Some("http://127.0.0.1.attacker.example/"),
            ),
            ("http://0x7g/", Some("http://0x7g/")),
            ("http://09a/", Some("http://09a/")),
            // only special URLs have IPv4 hosts
            ("x://0x7f.1/", Some("x://0x7f.1/")),
        ]);
        // what the canonical address decides: this computer, and cookies
        for spelling in ["http://0x7f.1/", "http://2130706433/", "http://127.1/"] {
            let u = Url::parse(spelling).unwrap();
            if !u.is_potentially_trustworthy() || !is_loopback_host(u.host_str()) {
                wrong.push(format!("{spelling} is not this computer"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// WHATWG IPv6 parser and serializer: eight pieces, at most one `::`,
    /// an IPv4 address at the end; written in lower case with the first
    /// longest run of zero pieces compressed.
    #[test]
    fn ipv6_hosts() {
        let wrong = host_table(&[
            ("http://[0:0:0:0:0:0:0:1]:8080/", Some("http://[::1]:8080/")),
            (
                "http://[2001:db8:0:0:1:0:0:1]/",
                Some("http://[2001:db8::1:0:0:1]/"),
            ),
            (
                "http://[::ffff:192.168.0.1]/",
                Some("http://[::ffff:c0a8:1]/"),
            ),
            ("http://[::127.0.0.1]/", Some("http://[::7f00:1]/")),
            ("http://[0::0:1]/", Some("http://[::1]/")),
            ("http://[::0001]/", Some("http://[::1]/")),
            (
                "http://[0:0:0:0:0:ffff:7f00:1]/",
                Some("http://[::ffff:7f00:1]/"),
            ),
            ("http://[2001:DB8::A]/", Some("http://[2001:db8::a]/")),
            ("http://[::]/", Some("http://[::]/")),
            ("http://[1::]/", Some("http://[1::]/")),
            ("http://[1:0:0:2:0:0:0:3]/", Some("http://[1:0:0:2::3]/")),
            ("http://[1:0:0:2:0:0:3:4]/", Some("http://[1::2:0:0:3:4]/")),
            (
                "http://[1:2:3:4:5:6:7:0]/",
                Some("http://[1:2:3:4:5:6:7:0]/"),
            ),
            (
                "http://[1:2:3:4:5:6:7::]/",
                Some("http://[1:2:3:4:5:6:7:0]/"),
            ),
            ("x://[0:0::1]/", Some("x://[::1]/")),
            ("file://[0::1]/x", Some("file://[::1]/x")),
            ("http://[1:2:3]/", None),
            ("http://[::1::2]/", None),
            ("http://[1:2:3:4:5:6:7:8:9]/", None),
            ("http://[1:2:3:4:5:6:7:8::]/", None),
            ("http://[::1.2.3]/", None),
            ("http://[::1.2.3.256]/", None),
            ("http://[::1.2.3.04]/", None),
            ("http://[1:2:3:4:5:6:7:1.2.3.4]/", None),
            ("http://[:1]/", None),
            ("http://[1:]/", None),
            ("http://[12345::]/", None),
            ("http://[g::]/", None),
            ("http://[::1%25eth0]/", None),
            ("http://[]/", None),
        ]);
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn trustworthy_urls_and_loopback_hosts() {
        for yes in [
            "https://a.example/",
            "wss://a.example/",
            "file:///tmp/x.html",
            "data:,x",
            "about:blank",
            "http://localhost:8000/",
            "http://127.0.0.1/",
            "http://127.255.0.9:1/",
            "http://[::1]:3000/",
            "http://[0:0:0:0:0:0:0:1]/",
            "ws://localhost/",
            // the parser writes these 127.0.0.1, where they connect to
            "http://127.0.0.1./",
            "http://0x7f.1/",
        ] {
            assert!(
                Url::parse(yes).unwrap().is_potentially_trustworthy(),
                "{yes}"
            );
        }
        for no in [
            "http://a.example/",
            // names the resolver asks DNS about, so anyone can answer
            "http://127.attacker.example/",
            "http://127.0.0.1.attacker.example/",
            "http://localhost.attacker.example/",
            "http://app.localhost/",
            "http://localhost./",
            "http://10.0.0.1/",
            "http://[::ffff:127.0.0.1]/",
            "http://[::2]/",
            "ws://a.example/",
            "ftp://a.example/",
            "javascript:1",
            // no origin of its own, whatever the host
            "x-custom://127.0.0.1/",
        ] {
            assert!(
                !Url::parse(no).unwrap().is_potentially_trustworthy(),
                "{no}"
            );
        }
        assert!(is_loopback_host("127.0.0.1") && is_loopback_host("[::1]"));
        assert!(!is_loopback_host("127.0.0.1.nip.io") && !is_loopback_host(""));
    }
}
