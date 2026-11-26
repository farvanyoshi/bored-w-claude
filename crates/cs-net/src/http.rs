//! HTTP/1.1 client: keep-alive connection pool, chunked transfer coding,
//! gzip/deflate content coding, redirects, cookies, proxies (CONNECT
//! tunnels and absolute-form requests), plus `data:`, `file:` and
//! `about:` URLs so callers can load any resource the same way.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::cookies::CookieJar;
use crate::proxy::{ProxyAddr, ProxyConfig};
use crate::url::Url;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    Dns,
    Connect,
    Tls,
    Proxy,
    Protocol,
    Timeout,
    TooManyRedirects,
    Io,
    Unsupported,
    NotFound,
    TooLarge,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetError {
    pub kind: ErrorKind,
    pub message: String,
}

impl NetError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> NetError {
        NetError {
            kind,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}

impl std::error::Error for NetError {}

fn io_err(e: std::io::Error) -> NetError {
    let kind = match e.kind() {
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => ErrorKind::Timeout,
        _ => ErrorKind::Io,
    };
    NetError::new(kind, e.to_string())
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Headers(pub Vec<(String, String)>);

impl Headers {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    pub fn get_all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.0
            .iter()
            .filter(move |(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    pub fn set(&mut self, name: &str, value: &str) {
        self.0.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
        self.0.push((name.to_string(), value.to_string()));
    }
    pub fn has(&self, name: &str) -> bool {
        self.get(name).is_some()
    }
}

#[derive(Clone, Debug)]
pub struct Request {
    pub method: String,
    pub url: Url,
    pub headers: Headers,
    pub body: Vec<u8>,
    /// Follow redirects automatically (fetch's redirect: "follow").
    pub follow_redirects: bool,
    /// Send/accept cookies (credentials: "include"/"same-origin").
    pub with_cookies: bool,
    /// With `with_cookies`: only while the URL (after redirects) has this
    /// origin (fetch's `credentials: "same-origin"`).
    pub cookie_origin: Option<String>,
}

impl Request {
    pub fn get(url: Url) -> Request {
        Request {
            method: "GET".into(),
            url,
            headers: Headers::default(),
            body: Vec::new(),
            follow_redirects: true,
            with_cookies: true,
            cookie_origin: None,
        }
    }

    /// Are cookies sent and stored for the request's current URL?
    pub fn cookies_allowed(&self) -> bool {
        self.with_cookies
            && self
                .cookie_origin
                .as_ref()
                .is_none_or(|o| *o == self.url.origin())
    }
}

/// The `Referer` that a request to `to` may carry when the document at
/// `from` makes it (or when a redirect leads from `from` to `to`), under
/// the policy browsers use by default, strict-origin-when-cross-origin (W3C
/// Referrer Policy):
/// * the same origin gets the whole address, without user name, password
///   or fragment (just the origin if that is longer than 4,096 bytes);
/// * another origin gets the origin alone (`https://example.com/`);
/// * nothing goes from a potentially trustworthy URL to one that isn't
///   (https to plain http), and nothing from a document without an origin
///   of its own (`file:`, `data:`, `about:`).
pub fn referrer_for(from: &Url, to: &Url) -> Option<String> {
    if !matches!(from.scheme.as_str(), "http" | "https") {
        return None;
    }
    let origin = format!("{}/", from.origin());
    if from.origin() == to.origin() {
        let mut full = from.clone();
        full.username.clear();
        full.password.clear();
        full.fragment = None;
        let full = full.to_string();
        return Some(if full.len() > 4096 { origin } else { full });
    }
    if from.is_potentially_trustworthy() && !to.is_potentially_trustworthy() {
        return None;
    }
    Some(origin)
}

#[derive(Clone, Debug)]
pub struct Response {
    /// Final URL after redirects.
    pub url: Url,
    pub status: u16,
    pub status_text: String,
    pub headers: Headers,
    pub body: Vec<u8>,
    pub redirected: bool,
}

impl Response {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    pub fn content_type(&self) -> Option<&str> {
        self.headers.get("content-type")
    }
    /// MIME type without parameters, lower-case.
    pub fn mime(&self) -> String {
        self.content_type()
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase()
    }
    /// Decode the body as text using its charset (BOM / header / meta / UTF-8).
    pub fn text(&self) -> String {
        let enc = crate::charset::sniff_html(&self.body, self.content_type());
        crate::charset::decode(&self.body, enc)
    }
}

// ---------------------------------------------------------------- streams

enum Stream {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(buf),
            Stream::Tls(s) => match s.read(buf) {
                // servers that close without close_notify: treat as EOF
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(0),
                r => r,
            },
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(buf),
            Stream::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            Stream::Tls(s) => s.flush(),
        }
    }
}

/// A connection with a read buffer.
struct Conn {
    stream: Stream,
    buf: Vec<u8>,
    pos: usize,
}

impl Conn {
    fn new(stream: Stream) -> Conn {
        Conn {
            stream,
            buf: Vec::with_capacity(16 * 1024),
            pos: 0,
        }
    }

    fn fill(&mut self) -> Result<usize, NetError> {
        if self.pos > 0 && self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        }
        let mut tmp = [0u8; 16 * 1024];
        let n = self.stream.read(&mut tmp).map_err(io_err)?;
        self.buf.extend_from_slice(&tmp[..n]);
        Ok(n)
    }

    /// Read up to and including CRLF CRLF (the response head).
    fn read_head(&mut self) -> Result<Vec<u8>, NetError> {
        loop {
            if let Some(i) = self.buf[self.pos..]
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
            {
                let head = self.buf[self.pos..self.pos + i + 4].to_vec();
                self.pos += i + 4;
                return Ok(head);
            }
            if self.buf.len() - self.pos > 128 * 1024 {
                return Err(NetError::new(
                    ErrorKind::Protocol,
                    "response head too large",
                ));
            }
            if self.fill()? == 0 {
                return Err(NetError::new(
                    ErrorKind::Protocol,
                    "connection closed before response",
                ));
            }
        }
    }

    fn read_line(&mut self) -> Result<String, NetError> {
        // a chunk-size or trailer line; real ones are a few bytes
        let too_long = || NetError::new(ErrorKind::Protocol, "line too long in a chunked body");
        loop {
            if let Some(i) = self.buf[self.pos..].windows(2).position(|w| w == b"\r\n") {
                if i > MAX_LINE {
                    return Err(too_long());
                }
                let line = String::from_utf8_lossy(&self.buf[self.pos..self.pos + i]).into_owned();
                self.pos += i + 2;
                return Ok(line);
            }
            if self.buf.len() - self.pos > MAX_LINE {
                return Err(too_long());
            }
            if self.fill()? == 0 {
                return Err(NetError::new(
                    ErrorKind::Protocol,
                    "unexpected end of chunked body",
                ));
            }
        }
    }

    fn read_exact_into(&mut self, mut n: usize, out: &mut Vec<u8>) -> Result<(), NetError> {
        while n > 0 {
            if self.pos == self.buf.len() && self.fill()? == 0 {
                return Err(NetError::new(ErrorKind::Protocol, "unexpected end of body"));
            }
            let take = n.min(self.buf.len() - self.pos);
            out.extend_from_slice(&self.buf[self.pos..self.pos + take]);
            self.pos += take;
            n -= take;
        }
        Ok(())
    }

    fn read_to_end_into(&mut self, out: &mut Vec<u8>, limit: usize) -> Result<(), NetError> {
        loop {
            out.extend_from_slice(&self.buf[self.pos..]);
            self.pos = self.buf.len();
            if out.len() > limit {
                return Err(NetError::new(ErrorKind::TooLarge, "body too large"));
            }
            if self.fill()? == 0 {
                return Ok(());
            }
        }
    }
}

/// Longest line accepted in a chunked body (chunk sizes and trailers).
const MAX_LINE: usize = 8 * 1024;
/// Interim (1xx) responses accepted before the final one.
const MAX_INTERIM: usize = 32;

#[derive(Clone, PartialEq, Eq, Hash)]
struct PoolKey {
    scheme: String,
    host: String,
    port: u16,
}

// ----------------------------------------------------------------- client

pub struct Client {
    pool: Mutex<HashMap<PoolKey, Vec<Conn>>>,
    pub cookies: Arc<Mutex<CookieJar>>,
    proxy: ProxyConfig,
    pub user_agent: String,
    pub timeout: Duration,
    pub max_body: usize,
}

pub const DEFAULT_USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64) cellsurf/0.1 (native engine; +https://github.com/farvanyoshi/bored-w-claude)";

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

impl Client {
    pub fn new() -> Client {
        Client {
            pool: Mutex::new(HashMap::new()),
            cookies: Arc::new(Mutex::new(CookieJar::new())),
            proxy: ProxyConfig::from_env(),
            user_agent: DEFAULT_USER_AGENT.into(),
            timeout: Duration::from_secs(30),
            max_body: 256 << 20,
        }
    }

    /// Perform a request, following redirects if asked to.
    pub fn fetch(&self, req: Request) -> Result<Response, NetError> {
        let mut req = req;
        let mut redirected = false;
        for _ in 0..20 {
            let mut resp = self.send_once(&req)?;
            resp.redirected = redirected;
            let location = resp.headers.get("location").map(str::to_string);
            if req.follow_redirects && matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
                if let Some(loc) = location {
                    let next = req.url.join(&loc).map_err(|e| {
                        NetError::new(ErrorKind::Protocol, format!("bad redirect: {e}"))
                    })?;
                    // A server may send us to another http(s) URL and nowhere
                    // else: following `Location: file:///…` or `data:…` would
                    // give a web page, or a navigation, local or made-up content
                    // under the server's say-so.
                    if !matches!(next.scheme.as_str(), "http" | "https") {
                        return Err(NetError::new(
                            ErrorKind::Protocol,
                            format!(
                                "redirect from {} to a {}: URL is not allowed",
                                req.url, next.scheme
                            ),
                        ));
                    }
                    let keep_method = matches!(resp.status, 307 | 308) || (req.method == "HEAD");
                    if !keep_method {
                        req.method = "GET".into();
                        req.body.clear();
                        req.headers.0.retain(|(k, _)| {
                            !k.eq_ignore_ascii_case("content-type")
                                && !k.eq_ignore_ascii_case("content-length")
                        });
                    }
                    if next.origin() != req.url.origin() {
                        req.headers
                            .0
                            .retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
                    }
                    // the redirected request gets a Referer of its own: the
                    // first one may hold an address only its origin may see
                    if let Some(r) = req.headers.get("referer") {
                        match Url::parse(r).ok().and_then(|r| referrer_for(&r, &next)) {
                            Some(r) => req.headers.set("Referer", &r),
                            None => req
                                .headers
                                .0
                                .retain(|(k, _)| !k.eq_ignore_ascii_case("referer")),
                        }
                    }
                    req.url = next;
                    redirected = true;
                    continue;
                }
            }
            return Ok(resp);
        }
        Err(NetError::new(
            ErrorKind::TooManyRedirects,
            req.url.to_string(),
        ))
    }

    fn send_once(&self, req: &Request) -> Result<Response, NetError> {
        match req.url.scheme.as_str() {
            "http" | "https" => self.http(req),
            "data" => crate::data::load_data_url(&req.url),
            "file" => load_file(&req.url, self.max_body),
            // test-only: a request that makes the worker panic
            #[cfg(test)]
            "panic" => panic!("test panic in a fetch worker"),
            "about" => Ok(Response {
                url: req.url.clone(),
                status: 200,
                status_text: "OK".into(),
                headers: Headers(vec![(
                    "content-type".into(),
                    "text/html; charset=utf-8".into(),
                )]),
                body: Vec::new(),
                redirected: false,
            }),
            other => Err(NetError::new(
                ErrorKind::Unsupported,
                format!("unsupported scheme {other}:"),
            )),
        }
    }

    fn connect(&self, url: &Url) -> Result<Conn, NetError> {
        let host = url.host_str().trim_matches(['[', ']']).to_string();
        let port = url.port_or_default().unwrap_or(80);
        let proxy = self.proxy.for_url(&url.scheme, url.host_str());
        let tcp = match proxy {
            Some((p, true)) => self.tunnel(p, &host, port)?,
            Some((p, false)) => self.tcp(&p.host, p.port)?,
            None => self.tcp(&host, port)?,
        };
        if url.scheme == "https" {
            let name = rustls::pki_types::ServerName::try_from(host.clone()).map_err(|_| {
                NetError::new(ErrorKind::Tls, format!("invalid TLS server name {host}"))
            })?;
            let conn = rustls::ClientConnection::new(crate::tls::client_config(), name)
                .map_err(|e| NetError::new(ErrorKind::Tls, e.to_string()))?;
            let mut s = rustls::StreamOwned::new(conn, tcp);
            // complete the handshake now to report TLS errors clearly
            while s.conn.is_handshaking() {
                s.conn
                    .complete_io(&mut s.sock)
                    .map_err(|e| NetError::new(ErrorKind::Tls, format!("{host}: {e}")))?;
            }
            Ok(Conn::new(Stream::Tls(Box::new(s))))
        } else {
            Ok(Conn::new(Stream::Plain(tcp)))
        }
    }

    fn tcp(&self, host: &str, port: u16) -> Result<TcpStream, NetError> {
        let addrs: Vec<_> = (host, port)
            .to_socket_addrs()
            .map_err(|e| NetError::new(ErrorKind::Dns, format!("{host}: {e}")))?
            .collect();
        if addrs.is_empty() {
            return Err(NetError::new(
                ErrorKind::Dns,
                format!("{host}: no addresses"),
            ));
        }
        let mut last = None;
        for a in addrs {
            match TcpStream::connect_timeout(&a, Duration::from_secs(15)) {
                Ok(s) => {
                    let _ = s.set_read_timeout(Some(self.timeout));
                    let _ = s.set_write_timeout(Some(self.timeout));
                    let _ = s.set_nodelay(true);
                    return Ok(s);
                }
                Err(e) => last = Some(e),
            }
        }
        Err(NetError::new(
            ErrorKind::Connect,
            format!(
                "{host}:{port}: {}",
                last.map(|e| e.to_string()).unwrap_or_default()
            ),
        ))
    }

    /// Open a CONNECT tunnel through an HTTP proxy.
    fn tunnel(&self, p: &ProxyAddr, host: &str, port: u16) -> Result<TcpStream, NetError> {
        let mut s = self.tcp(&p.host, p.port)?;
        let target = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        let mut req = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
        if let Some(auth) = &p.auth {
            req.push_str(&format!(
                "Proxy-Authorization: Basic {}\r\n",
                cs_codec::base64::encode(auth.as_bytes())
            ));
        }
        req.push_str("\r\n");
        s.write_all(req.as_bytes()).map_err(io_err)?;
        // read the proxy's response head byte by byte (it must not be over-read)
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            let n = s.read(&mut b).map_err(io_err)?;
            if n == 0 || head.len() > 16 * 1024 {
                return Err(NetError::new(
                    ErrorKind::Proxy,
                    "proxy closed the connection",
                ));
            }
            head.push(b[0]);
        }
        let line = String::from_utf8_lossy(&head);
        let status = line.split_whitespace().nth(1).unwrap_or("");
        if status != "200" {
            return Err(NetError::new(
                ErrorKind::Proxy,
                format!(
                    "proxy refused CONNECT {target}: {}",
                    line.lines().next().unwrap_or("")
                ),
            ));
        }
        Ok(s)
    }

    fn http(&self, req: &Request) -> Result<Response, NetError> {
        let url = &req.url;
        let key = PoolKey {
            scheme: url.scheme.clone(),
            host: url.host_str().to_string(),
            port: url.port_or_default().unwrap_or(0),
        };
        let proxy_direct = matches!(
            self.proxy.for_url(&url.scheme, url.host_str()),
            Some((_, false))
        );
        let target = if proxy_direct {
            url.without_fragment().to_string()
        } else {
            url.path_and_query()
        };
        let host_header = match url.port {
            Some(p) => format!("{}:{p}", url.host_str()),
            None => url.host_str().to_string(),
        };
        let mut head = format!(
            "{} {} HTTP/1.1\r\nHost: {}\r\n",
            req.method, target, host_header
        );
        let mut add = |k: &str, v: &str| {
            if !req.headers.has(k) {
                head.push_str(&format!("{k}: {v}\r\n"));
            }
        };
        add("User-Agent", &self.user_agent);
        add("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,image/png,image/jpeg,image/gif,*/*;q=0.8");
        add("Accept-Language", "en-US,en;q=0.9");
        add("Accept-Encoding", "gzip, deflate");
        add("Connection", "keep-alive");
        if req.cookies_allowed() {
            if let Some(c) = crate::lock(&self.cookies).header_for(url, false) {
                add("Cookie", &c);
            }
        }
        if !req.body.is_empty() || matches!(req.method.as_str(), "POST" | "PUT" | "PATCH") {
            add("Content-Length", &req.body.len().to_string());
        }
        for (k, v) in &req.headers.0 {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");

        // Try a pooled connection first; on failure retry once on a new one.
        for attempt in 0..2 {
            let reused;
            let mut conn = {
                let pooled = if attempt == 0 {
                    crate::lock(&self.pool).get_mut(&key).and_then(|v| v.pop())
                } else {
                    None
                };
                match pooled {
                    Some(c) => {
                        reused = true;
                        c
                    }
                    None => {
                        reused = false;
                        self.connect(url)?
                    }
                }
            };
            let sent = conn
                .stream
                .write_all(head.as_bytes())
                .and_then(|_| conn.stream.write_all(&req.body))
                .and_then(|_| conn.stream.flush());
            if let Err(e) = sent {
                if reused {
                    continue;
                }
                return Err(io_err(e));
            }
            let result = self.read_response(&mut conn, req);
            match result {
                Ok((resp, keep)) => {
                    if keep {
                        let mut pool = crate::lock(&self.pool);
                        let v = pool.entry(key.clone()).or_default();
                        if v.len() < 6 {
                            v.push(conn);
                        }
                    }
                    return Ok(resp);
                }
                Err(e) if reused && e.kind != ErrorKind::TooLarge => continue,
                Err(e) => return Err(e),
            }
        }
        Err(NetError::new(ErrorKind::Io, "request failed"))
    }

    fn read_response(&self, conn: &mut Conn, req: &Request) -> Result<(Response, bool), NetError> {
        let mut interim = 0;
        let (status, status_text, version11, headers) = loop {
            let head = conn.read_head()?;
            let text = String::from_utf8_lossy(&head);
            let mut lines = text.split("\r\n");
            let status_line = lines.next().unwrap_or("");
            let mut parts = status_line.splitn(3, ' ');
            let version = parts.next().unwrap_or("");
            if !version.starts_with("HTTP/") {
                return Err(NetError::new(
                    ErrorKind::Protocol,
                    format!("bad status line: {status_line}"),
                ));
            }
            let status: u16 = parts
                .next()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| NetError::new(ErrorKind::Protocol, "bad status code"))?;
            let reason = parts.next().unwrap_or("").to_string();
            let mut headers = Headers::default();
            for l in lines {
                if let Some((k, v)) = l.split_once(':') {
                    headers.0.push((k.trim().to_string(), v.trim().to_string()));
                }
            }
            if (100..200).contains(&status) && status != 101 {
                // 100 Continue, 103 Early Hints; a server could send them
                // for ever
                interim += 1;
                if interim > MAX_INTERIM {
                    return Err(NetError::new(
                        ErrorKind::Protocol,
                        "too many interim (1xx) responses",
                    ));
                }
                continue;
            }
            break (status, reason, version == "HTTP/1.1", headers);
        };
        if req.cookies_allowed() {
            let mut jar = crate::lock(&self.cookies);
            for sc in headers.get_all("set-cookie") {
                jar.set_from_header(&req.url, sc, false);
            }
        }
        let conn_close = headers
            .get("connection")
            .map(|v| v.to_ascii_lowercase().contains("close"))
            .unwrap_or(!version11);
        let mut body = Vec::new();
        let mut keep = !conn_close;
        let no_body = req.method == "HEAD" || status == 204 || status == 304;
        if !no_body {
            let chunked = headers
                .get("transfer-encoding")
                .map(|v| v.to_ascii_lowercase().contains("chunked"))
                .unwrap_or(false);
            if chunked {
                loop {
                    let line = conn.read_line()?;
                    let size_str = line.split(';').next().unwrap_or("").trim();
                    let size = usize::from_str_radix(size_str, 16).map_err(|_| {
                        NetError::new(ErrorKind::Protocol, format!("bad chunk size {size_str:?}"))
                    })?;
                    if size == 0 {
                        // trailers
                        while !conn.read_line()?.is_empty() {}
                        break;
                    }
                    // (written so that a huge size can't wrap the sum)
                    if size > self.max_body.saturating_sub(body.len()) {
                        return Err(NetError::new(ErrorKind::TooLarge, "body too large"));
                    }
                    conn.read_exact_into(size, &mut body)?;
                    conn.read_line()?;
                }
            } else if let Some(len) = headers
                .get("content-length")
                .and_then(|v| v.trim().parse::<usize>().ok())
            {
                if len > self.max_body {
                    return Err(NetError::new(ErrorKind::TooLarge, "body too large"));
                }
                conn.read_exact_into(len, &mut body)?;
            } else {
                conn.read_to_end_into(&mut body, self.max_body)?;
                keep = false;
            }
        }
        let body = match headers
            .get("content-encoding")
            .map(|v| v.trim().to_ascii_lowercase())
        {
            Some(ref e) if e == "gzip" || e == "x-gzip" => {
                cs_codec::gzip::decompress_limit(&body, self.max_body)
                    .map_err(|e| NetError::new(ErrorKind::Protocol, format!("gzip: {e}")))?
            }
            Some(ref e) if e == "deflate" => if cs_codec::zlib::looks_like_zlib(&body) {
                cs_codec::zlib::decompress_limit(&body, self.max_body)
            } else {
                cs_codec::inflate::decompress_partial(&body, self.max_body).map(|(v, _)| v)
            }
            .map_err(|e| NetError::new(ErrorKind::Protocol, format!("deflate: {e}")))?,
            _ => body,
        };
        Ok((
            Response {
                url: req.url.clone(),
                status,
                status_text,
                headers,
                body,
                redirected: false,
            },
            keep,
        ))
    }
}

/// Guess a MIME type from a file name.
pub fn mime_from_path(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" | "xhtml" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "json" => "application/json",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "txt" | "md" | "rs" | "toml" | "c" | "h" | "py" => "text/plain",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

fn load_file(url: &Url, max_body: usize) -> Result<Response, NetError> {
    let path = url
        .to_file_path()
        .ok_or_else(|| NetError::new(ErrorKind::NotFound, url.to_string()))?;
    let meta = std::fs::metadata(&path)
        .map_err(|e| NetError::new(ErrorKind::NotFound, format!("{}: {e}", path.display())))?;
    // a device or a pipe never ends (or never answers): regular files and
    // directories only
    if !meta.is_file() && !meta.is_dir() {
        return Err(NetError::new(
            ErrorKind::Unsupported,
            format!("{}: not a regular file", path.display()),
        ));
    }
    if meta.is_file() && meta.len() > max_body as u64 {
        return Err(NetError::new(
            ErrorKind::TooLarge,
            format!("{}: too large", path.display()),
        ));
    }
    if meta.is_dir() {
        // a simple directory listing
        let mut entries: Vec<String> = std::fs::read_dir(&path)
            .map_err(io_err)?
            .flatten()
            .map(|e| {
                let mut n = e.file_name().to_string_lossy().into_owned();
                if e.path().is_dir() {
                    n.push('/');
                }
                n
            })
            .collect();
        entries.sort();
        let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;");
        let mut html = format!(
            "<!doctype html><title>Index of {0}</title><h1>Index of {0}</h1><ul>",
            esc(&path.to_string_lossy())
        );
        html.push_str("<li><a href=\"../\">../</a></li>");
        for e in entries {
            html.push_str(&format!(
                "<li><a href=\"{}\">{}</a></li>",
                crate::url::percent_encode(&e, crate::url::in_component).replace("%2F", "/"),
                esc(&e)
            ));
        }
        html.push_str("</ul>");
        return Ok(Response {
            url: url.clone(),
            status: 200,
            status_text: "OK".into(),
            headers: Headers(vec![(
                "content-type".into(),
                "text/html; charset=utf-8".into(),
            )]),
            body: html.into_bytes(),
            redirected: false,
        });
    }
    // read at most the limit, even if the file grows meanwhile
    let mut body = Vec::new();
    std::fs::File::open(&path)
        .and_then(|f| f.take(max_body as u64 + 1).read_to_end(&mut body))
        .map_err(|e| NetError::new(ErrorKind::NotFound, format!("{}: {e}", path.display())))?;
    if body.len() > max_body {
        return Err(NetError::new(
            ErrorKind::TooLarge,
            format!("{}: too large", path.display()),
        ));
    }
    Ok(Response {
        url: url.clone(),
        status: 200,
        status_text: "OK".into(),
        headers: Headers(vec![(
            "content-type".into(),
            mime_from_path(&path.to_string_lossy()).into(),
        )]),
        body,
        redirected: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn referrer_policy() {
        let r = |from: &str, to: &str| {
            referrer_for(&Url::parse(from).unwrap(), &Url::parse(to).unwrap())
        };
        let page = "https://user:pw@a.example/p/q?x=1#frag";
        // the same origin: the whole address, but no credentials or fragment
        assert_eq!(
            r(page, "https://a.example/other").as_deref(),
            Some("https://a.example/p/q?x=1")
        );
        assert_eq!(
            r("http://u@[::1]:8080/x#y", "http://[::1]:8080/z").as_deref(),
            Some("http://[::1]:8080/x")
        );
        // another origin (host, port or scheme): the origin alone
        assert_eq!(
            r(page, "https://b.example/").as_deref(),
            Some("https://a.example/")
        );
        assert_eq!(
            r("http://a.example/p?q", "http://a.example:8080/").as_deref(),
            Some("http://a.example/")
        );
        assert_eq!(
            r("http://a.example:8080/p?q", "https://a.example:8080/p").as_deref(),
            Some("http://a.example:8080/")
        );
        // https to http: nothing, unless the target is this computer
        assert_eq!(r(page, "http://a.example/p/q?x=1"), None);
        assert_eq!(r(page, "http://b.example/"), None);
        assert_eq!(r(page, "http://127.attacker.example/"), None);
        assert_eq!(
            r(page, "http://localhost:8000/").as_deref(),
            Some("https://a.example/")
        );
        assert_eq!(
            r(page, "http://127.0.0.1/").as_deref(),
            Some("https://a.example/")
        );
        // documents without an origin of their own tell nobody anything
        for from in [
            "file:///home/u/private/page.html",
            "data:text/html,x",
            "about:blank",
            "javascript:1",
        ] {
            assert_eq!(r(from, "https://b.example/"), None, "{from}");
            assert_eq!(r(from, from), None, "{from}");
        }
        // an address too long for the header shrinks to the origin
        let long = format!("https://a.example/{}", "x".repeat(5000));
        assert_eq!(
            r(&long, "https://a.example/").as_deref(),
            Some("https://a.example/")
        );
        // a redirect applies the policy to the Referer the request already
        // carries: once cut to the origin, it stays cut, even back home
        let first = r(page, "https://b.example/").unwrap();
        assert_eq!(
            r(&first, "https://a.example/p/q").as_deref(),
            Some("https://a.example/")
        );
    }
}
