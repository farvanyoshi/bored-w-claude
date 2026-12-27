//! The HTTP client: HTTP/2 where the server offers it (see `h2.rs`)
//! and HTTP/1.1 with keep-alive connections elsewhere, a cache
//! ([`crate::cache`]), content codings, redirects, cookies, proxies
//! (CONNECT tunnels and absolute-form requests), plus `data:`, `blob:`, `file:` and
//! `about:` URLs so callers can load any resource the same way.

use cs_mem::LeanSort;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{IpAddr, TcpStream};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use crate::blob::Blobs;
use crate::cache::{self, Cache, CacheMode};
use crate::cookies::{Access, CookieJar};
use crate::h2;
use crate::hsts::Hsts;
use crate::mime::Mime;
use crate::proxy::{ProxyAddr, ProxyConfig};
use crate::site::site;
use crate::space::{blocked_port, Space};
use crate::stream::{Cancel, Framed, Stop};
use crate::url::Url;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    Dns,
    Connect,
    Tls,
    /// The server's certificate was refused.
    Certificate(BadCertificate),
    Proxy,
    Protocol,
    Timeout,
    TooManyRedirects,
    Io,
    Unsupported,
    NotFound,
    TooLarge,
    /// Not allowed, whatever the server would say.
    Blocked,
}

/// Why a certificate was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadCertificate {
    Expired,
    NotYetValid,
    WrongName,
    UnknownIssuer,
    Revoked,
    Weak,
    Other,
}

impl BadCertificate {
    fn of(e: &rustls::Error) -> Option<BadCertificate> {
        use rustls::CertificateError as C;
        let rustls::Error::InvalidCertificate(e) = e else {
            return None;
        };
        Some(match e {
            C::Expired | C::ExpiredContext { .. } => BadCertificate::Expired,
            C::NotValidYet | C::NotValidYetContext { .. } => BadCertificate::NotYetValid,
            C::NotValidForName | C::NotValidForNameContext { .. } => BadCertificate::WrongName,
            C::UnknownIssuer => BadCertificate::UnknownIssuer,
            C::Revoked => BadCertificate::Revoked,
            C::UnsupportedSignatureAlgorithmContext { .. } => BadCertificate::Weak,
            // signed by itself: nobody else vouches for it
            C::Other(e) if format!("{e:?}").contains("CaUsedAsEndEntity") => {
                BadCertificate::UnknownIssuer
            }
            _ => BadCertificate::Other,
        })
    }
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

pub(crate) fn io_err(e: std::io::Error) -> NetError {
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
    /// How the cache is used.
    pub cache: CacheMode,
    /// The origin of the page the request is for, whose cached responses it
    /// may use; `None` for a page itself (each origin has its own).
    pub partition: Option<String>,
    /// The site ([`crate::site`]) whose cookies may all go with the request:
    /// that of the page making it, if every page around that one is of the
    /// same site, else an empty string. A request to another site gets only
    /// `SameSite=None` cookies. `None` for a page the user goes to.
    pub first_party: Option<String>,
    /// The request takes the user to another page.
    pub navigation: bool,
    /// The page the request is for came over https: nothing for it may come
    /// over http, where anybody could replace it.
    pub secure: bool,
    /// Where the page came from that the request is for: it can't reach a
    /// more private address (see [`crate::space`]). `None` for an address
    /// the user goes to.
    pub from: Option<Space>,
    /// Asked about each address a redirect leads to, before going there.
    pub vet: Option<Vet>,
    /// Applied to the `Referer` again at each redirect.
    pub referrer_policy: ReferrerPolicy,
}

/// A say over where a request may be redirected (an ad blocker's).
#[derive(Clone)]
pub struct Vet(Arc<VetFn>);

type VetFn = dyn Fn(&Url) -> Result<(), String> + Send + Sync;

impl Vet {
    pub fn new(f: impl Fn(&Url) -> Result<(), String> + Send + Sync + 'static) -> Vet {
        Vet(Arc::new(f))
    }
}

impl std::fmt::Debug for Vet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Vet")
    }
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
            cache: CacheMode::Default,
            partition: None,
            first_party: None,
            navigation: false,
            secure: false,
            from: None,
            vet: None,
            referrer_policy: ReferrerPolicy::default(),
        }
    }

    /// Which cookies go along to the request's current URL.
    pub(crate) fn access(&self) -> Access {
        match &self.first_party {
            Some(f) if site(&self.url).as_ref() != Some(f) => match self.navigation {
                true if matches!(self.method.as_str(), "GET" | "HEAD") => Access::Link,
                true => Access::Post,
                false => Access::CrossSite,
            },
            _ => Access::SameSite,
        }
    }

    /// Which cookies the answer may set: all, once it is the user's page.
    pub(crate) fn access_to_set(&self) -> Access {
        match self.access() {
            Access::CrossSite => Access::CrossSite,
            _ => Access::SameSite,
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

/// What a page asks about the `Referer` of its requests (W3C Referrer
/// Policy). Only what tells less than the default is followed: a page that
/// asks to tell more gets the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReferrerPolicy {
    /// strict-origin-when-cross-origin, see [`referrer_for`].
    #[default]
    Default,
    /// Nothing to anybody.
    NoReferrer,
    /// Nothing to another origin.
    SameOrigin,
    /// The origin alone, to its own pages too.
    Origin,
}

impl ReferrerPolicy {
    pub fn parse(token: &str) -> Option<ReferrerPolicy> {
        Some(match token.trim().to_ascii_lowercase().as_str() {
            "no-referrer" => ReferrerPolicy::NoReferrer,
            "same-origin" => ReferrerPolicy::SameOrigin,
            "origin" | "strict-origin" => ReferrerPolicy::Origin,
            "no-referrer-when-downgrade"
            | "strict-origin-when-cross-origin"
            | "origin-when-cross-origin"
            | "unsafe-url" => ReferrerPolicy::Default,
            _ => return None,
        })
    }

    /// The last policy that the `Referrer-Policy` headers name.
    pub fn from_headers(h: &Headers) -> Option<ReferrerPolicy> {
        h.get_all("referrer-policy")
            .flat_map(|v| v.split(','))
            .filter_map(ReferrerPolicy::parse)
            .last()
    }

    /// [`referrer_for`], as far as the policy allows.
    pub fn referrer(self, from: &Url, to: &Url) -> Option<String> {
        let most = referrer_for(from, to)?;
        match self {
            ReferrerPolicy::Default => Some(most),
            ReferrerPolicy::NoReferrer => None,
            ReferrerPolicy::SameOrigin => (from.origin() == to.origin()).then_some(most),
            ReferrerPolicy::Origin => Some(format!("{}/", from.origin())),
        }
    }

    /// Must a form or other post from `from` to `to` say `Origin: null`?
    pub fn hides(self, from: &Url, to: &Url) -> bool {
        match self {
            ReferrerPolicy::NoReferrer => true,
            ReferrerPolicy::SameOrigin => from.origin() != to.origin(),
            _ => from.is_potentially_trustworthy() && !to.is_potentially_trustworthy(),
        }
    }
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
    /// Where it came from: this computer for a file, and the internet when
    /// a proxy fetched it and the host's name doesn't tell.
    pub space: Space,
}

impl Response {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    pub fn content_type(&self) -> Option<&str> {
        self.headers.get("content-type")
    }
    /// MIME type without parameters, lower-case; empty if there is none.
    pub fn mime(&self) -> String {
        Mime::of(&self.headers).map_or(String::new(), |m| m.essence)
    }
    /// Decode the body as text using its charset (BOM / header / meta / UTF-8).
    pub fn text(&self) -> String {
        let ty = Mime::of(&self.headers).map(|m| m.to_string());
        let enc = crate::charset::sniff_html(&self.body, ty.as_deref());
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

/// An HTTP/1.1 connection with a read buffer.
pub(crate) struct Conn {
    stream: Stream,
    buf: Vec<u8>,
    pos: usize,
    /// When it was last put in the pool.
    since: Instant,
    space: Space,
}

impl Conn {
    fn new(stream: Stream, space: Space) -> Conn {
        Conn {
            stream,
            buf: Vec::with_capacity(16 * 1024),
            pos: 0,
            since: Instant::now(),
            space,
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
            if self.buf.len() - self.pos > MAX_HEAD {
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

    pub(crate) fn read_line(&mut self) -> Result<String, NetError> {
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

    /// Up to `max` bytes, as soon as there are any; empty at the end.
    pub(crate) fn read_some(&mut self, max: usize) -> Result<Vec<u8>, NetError> {
        if self.pos == self.buf.len() {
            self.fill()?;
        }
        let n = max.min(self.buf.len() - self.pos);
        self.pos += n;
        Ok(self.buf[self.pos - n..self.pos].to_vec())
    }

    pub(crate) fn socket(&self) -> &TcpStream {
        match &self.stream {
            Stream::Plain(s) => s,
            Stream::Tls(s) => &s.sock,
        }
    }

    pub(crate) fn set_read_timeout(&self, t: Option<Duration>) {
        let _ = self.socket().set_read_timeout(t);
    }
}

/// Longest line accepted in a chunked body (chunk sizes and trailers).
const MAX_LINE: usize = 8 * 1024;
/// Largest response head (HTTP/2: header list) accepted.
pub(crate) const MAX_HEAD: usize = 128 * 1024;
/// Interim (1xx) responses accepted before the final one.
pub(crate) const MAX_INTERIM: usize = 32;
/// Content codings accepted on one response.
const MAX_CODINGS: usize = 4;
/// HTTP/1.1 connections to one server at a time.
const MAX_PER_HOST: usize = 6;
/// An idle HTTP/1.1 connection is dropped after this long.
const IDLE: Duration = Duration::from_secs(90);

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct PoolKey {
    scheme: String,
    host: String,
    port: u16,
}

/// The connections to one server.
#[derive(Default)]
struct Host {
    idle: Vec<Conn>,
    /// HTTP/1.1 connections in use or being made.
    active: usize,
    h2: Option<(Arc<h2::Connection>, Space)>,
    /// The first connection is being made: it will tell which protocol the
    /// server speaks.
    asking: bool,
    /// It speaks HTTP/1.1.
    http1: bool,
    /// It asked not to be spoken to in HTTP/2.
    refuses_h2: bool,
}

/// The connections of a [`Client`].
#[derive(Default)]
pub(crate) struct Pool {
    hosts: Mutex<HashMap<PoolKey, Host>>,
    /// Woken when a connection becomes available or its protocol known.
    freed: Condvar,
}

impl Pool {
    /// Keep an HTTP/1.1 connection for the next request, and forget the
    /// connections nobody has used for a while.
    fn keep(&self, key: &PoolKey, mut conn: Conn) {
        conn.since = Instant::now();
        let mut hosts = crate::lock(&self.hosts);
        let h = hosts.entry(key.clone()).or_default();
        if h.idle.len() < MAX_PER_HOST {
            h.idle.push(conn);
        }
        hosts.retain(|_, h| {
            h.idle.retain(|c| c.since.elapsed() < IDLE);
            if h.h2.as_ref().is_some_and(|(c, _)| !c.usable()) {
                h.h2 = None;
            }
            // (what is known about a server's protocol is worth keeping,
            // but not for ever)
            h.active > 0 || h.h2.is_some() || !h.idle.is_empty()
        });
    }
}

/// A connection to send a request on.
enum Link {
    Http1 {
        conn: Conn,
        reused: bool,
        slot: Slot,
    },
    Http2 {
        conn: Arc<h2::Connection>,
        reused: bool,
        space: Space,
    },
}

/// A place among a host's HTTP/1.1 connections, given back when dropped.
pub(crate) struct Slot {
    pool: Arc<Pool>,
    key: PoolKey,
    asking: bool,
}

impl Drop for Slot {
    fn drop(&mut self) {
        if let Some(h) = crate::lock(&self.pool.hosts).get_mut(&self.key) {
            h.active -= 1;
            if self.asking {
                h.asking = false;
            }
        }
        self.pool.freed.notify_all();
    }
}

/// A response up to its body.
pub(crate) struct Head {
    pub status: u16,
    pub status_text: String,
    pub headers: Headers,
    pub space: Space,
}

impl Head {
    pub fn response(self, url: &Url, body: Vec<u8>) -> Response {
        Response {
            url: url.clone(),
            status: self.status,
            status_text: self.status_text,
            headers: self.headers,
            body,
            redirected: false,
            space: self.space,
        }
    }
}

/// Where the body of a response comes from.
pub(crate) enum Wire {
    Http1(Conn, Framed, Slot),
    Http2(h2::Reader),
}

impl Wire {
    /// How long the server may be silent.
    pub fn set_patience(&mut self, t: Option<Duration>) {
        match self {
            Wire::Http1(conn, ..) => conn.set_read_timeout(t),
            Wire::Http2(r) => r.patience = t,
        }
    }

    /// The next bytes of the body as sent; None at its end.
    pub fn next(&mut self) -> Result<Option<Vec<u8>>, NetError> {
        match self {
            Wire::Http1(conn, framed, _) => framed.next(conn),
            Wire::Http2(r) => r.read(),
        }
    }

    /// Bytes still to come, if that is known.
    pub fn left(&self) -> Option<usize> {
        match self {
            Wire::Http1(_, framed, _) => framed.length(),
            Wire::Http2(_) => None,
        }
    }

    /// The body has been read: keep the connection for the next request.
    pub fn release(self) {
        if let Wire::Http1(conn, framed, slot) = self {
            if framed.reusable() {
                slot.pool.keep(&slot.key, conn);
            }
        }
    }
}

/// What becomes of a response in the cache once its body is there.
pub(crate) struct Store {
    pub key: cache::Key,
    pub entry: cache::Entry,
}

/// A response whose body is still to be read, or one from the cache.
pub(crate) enum Begun {
    Wire(Head, Box<Wire>, Option<Box<Store>>),
    Stored(Head, Arc<Vec<u8>>),
}

// ----------------------------------------------------------------- client

pub struct Client {
    pool: Arc<Pool>,
    pub cache: Mutex<Cache>,
    pub cookies: Arc<Mutex<CookieJar>>,
    /// What the user signed in to with HTTP authentication.
    pub logins: Mutex<crate::auth::Logins>,
    pub hsts: Mutex<Hsts>,
    pub proxy: ProxyConfig,
    pub user_agent: String,
    pub timeout: Duration,
    pub max_body: usize,
    /// Instead of the system's certificates (tests).
    pub tls: Option<Arc<rustls::ClientConfig>>,
    /// Addresses of names, looked up before asking DNS (tests).
    pub names: HashMap<String, IpAddr>,
    /// Speak HTTP/2 to `http:` servers too, unasked (tests).
    pub h2_cleartext: bool,
    /// What `blob:` URLs stand for.
    pub blobs: Blobs,
    /// Servers a WebSocket handshake is under way with.
    pub(crate) ws_turns: (Mutex<HashSet<String>>, Condvar),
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
            pool: Arc::default(),
            cache: Mutex::default(),
            cookies: Arc::new(Mutex::new(CookieJar::new())),
            logins: Mutex::default(),
            hsts: Mutex::default(),
            proxy: ProxyConfig::from_env(),
            user_agent: DEFAULT_USER_AGENT.into(),
            timeout: Duration::from_secs(30),
            max_body: 256 << 20,
            tls: None,
            names: HashMap::new(),
            h2_cleartext: false,
            blobs: Blobs::default(),
            ws_turns: Default::default(),
        }
    }

    /// Perform a request, following redirects if asked to.
    pub fn fetch(&self, req: Request) -> Result<Response, NetError> {
        let mut req = req;
        let mut redirected = false;
        for _ in 0..20 {
            crate::lock(&self.hsts).upgrade(&mut req.url);
            let mut resp = self.send_once(&req)?;
            resp.redirected = redirected;
            let location = resp.headers.get("location").map(str::to_string);
            if req.follow_redirects && matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
                if let Some(loc) = location {
                    let mut next = req.url.join(&loc).map_err(|e| {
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
                    crate::lock(&self.hsts).upgrade(&mut next);
                    if req.secure && !next.is_potentially_trustworthy() {
                        return Err(NetError::new(
                            ErrorKind::Blocked,
                            format!("mixed content: {} was redirected to {next}", req.url),
                        ));
                    }
                    if let Some(Err(why)) = req.vet.as_ref().map(|v| (v.0)(&next)) {
                        return Err(NetError::new(ErrorKind::Blocked, format!("{next}: {why}")));
                    }
                    let keep_method = matches!(resp.status, 307 | 308) || (req.method == "HEAD");
                    if !keep_method {
                        req.method = "GET".into();
                        req.body.clear();
                        req.headers.0.retain(|(k, _)| {
                            !k.eq_ignore_ascii_case("content-type")
                                && !k.eq_ignore_ascii_case("content-length")
                                && !(req.navigation && k.eq_ignore_ascii_case("origin"))
                        });
                    }
                    // a server that passes another site's request on to a
                    // third doesn't pass on whose it was (Fetch, "tainted")
                    let here = req.url.origin();
                    if let Some(p) = ReferrerPolicy::from_headers(&resp.headers) {
                        req.referrer_policy = p;
                    }
                    if let Some(sender) = req.headers.get("origin") {
                        let tainted = next.origin() != here && sender != here;
                        let policy = req.referrer_policy;
                        if tainted || Url::parse(sender).is_ok_and(|s| policy.hides(&s, &next)) {
                            req.headers.set("Origin", "null");
                        }
                    }
                    if next.origin() != req.url.origin() {
                        req.headers
                            .0
                            .retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
                    }
                    // the redirected request gets a Referer of its own: the
                    // first one may hold an address only its origin may see
                    if let Some(r) = req.headers.get("referer") {
                        match Url::parse(r)
                            .ok()
                            .and_then(|r| req.referrer_policy.referrer(&r, &next))
                        {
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

    pub(crate) fn send_once(&self, req: &Request) -> Result<Response, NetError> {
        match req.url.scheme.as_str() {
            "http" | "https" => self.http(req),
            "data" => crate::data::load_data_url(&req.url),
            "blob" => self.blobs.load(&req.url),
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
                space: Space::Public,
            }),
            other => Err(NetError::new(
                ErrorKind::Unsupported,
                format!("unsupported scheme {other}:"),
            )),
        }
    }

    /// A connection to the server of `url`, its TLS handshake done.
    #[allow(clippy::type_complexity)]
    pub(crate) fn dial(
        &self,
        url: &Url,
        to: Purpose,
        from: Option<Space>,
    ) -> Result<(TcpStream, Option<rustls::ClientConnection>, Space), NetError> {
        let host = url.host_str().trim_matches(['[', ']']).to_string();
        let port = url.port_or_default().unwrap_or(80);
        let proxy = self.proxy.for_url(&url.scheme, url.host_str());
        let named = Space::of_host(url.host_str()).unwrap_or_default();
        let (mut tcp, space) = match proxy {
            Some((p, tunnel)) if tunnel || to == Purpose::WebSocket => {
                (self.tunnel(p, &host, port)?, named)
            }
            Some((p, _)) => (self.tcp(&p.host, p.port, None)?.0, named),
            None => self.tcp(&host, port, from)?,
        };
        let mut tls = None;
        if url.scheme == "https" {
            let name = rustls::pki_types::ServerName::try_from(host.clone()).map_err(|_| {
                NetError::new(ErrorKind::Tls, format!("invalid TLS server name {host}"))
            })?;
            let mut config = self.tls.clone().unwrap_or_else(crate::tls::client_config);
            if to != Purpose::Any {
                Arc::make_mut(&mut config).alpn_protocols = vec![b"http/1.1".to_vec()];
            }
            let mut conn = rustls::ClientConnection::new(config, name)
                .map_err(|e| NetError::new(ErrorKind::Tls, e.to_string()))?;
            // complete the handshake now to report TLS errors clearly
            while conn.is_handshaking() {
                conn.complete_io(&mut tcp).map_err(|e| {
                    let tls = e.get_ref().and_then(|e| e.downcast_ref());
                    let kind = tls
                        .and_then(BadCertificate::of)
                        .map_or(ErrorKind::Tls, ErrorKind::Certificate);
                    NetError::new(kind, format!("{host}: {e}"))
                })?;
            }
            tls = Some(conn);
        }
        Ok((tcp, tls, space))
    }

    fn connect(
        &self,
        url: &Url,
        slot: Slot,
        h2: bool,
        from: Option<Space>,
    ) -> Result<Link, NetError> {
        let to = if h2 { Purpose::Any } else { Purpose::Http1 };
        let (tcp, tls, space) = self.dial(url, to, from)?;
        let speaks_h2 = match &tls {
            Some(t) => t.alpn_protocol() == Some(b"h2"),
            None => self.h2_cleartext,
        };
        if speaks_h2 && h2 {
            let conn = h2::Connection::start(tcp, tls, self.timeout).map_err(io_err)?;
            if let Some(h) = crate::lock(&self.pool.hosts).get_mut(&slot.key) {
                h.h2 = Some((conn.clone(), space));
            }
            return Ok(Link::Http2 {
                conn,
                reused: false,
                space,
            });
        }
        let stream = match tls {
            Some(conn) => Stream::Tls(Box::new(rustls::StreamOwned::new(conn, tcp))),
            None => Stream::Plain(tcp),
        };
        if let Some(h) = crate::lock(&self.pool.hosts).get_mut(&slot.key) {
            h.http1 = true;
            h.asking = false;
        }
        self.pool.freed.notify_all();
        Ok(Link::Http1 {
            conn: Conn::new(stream, space),
            reused: false,
            slot,
        })
    }

    /// A connection for a request to `url`: a shared HTTP/2 one, an idle
    /// one (unless `fresh`), or a new one once there is room for it.
    fn link(
        &self,
        key: &PoolKey,
        url: &Url,
        fresh: bool,
        from: Option<Space>,
        cancel: &Cancel,
    ) -> Result<Link, NetError> {
        let started = Instant::now();
        let mut hosts = crate::lock(&self.pool.hosts);
        loop {
            if cancel.is_canceled() {
                return Err(NetError::new(ErrorKind::Io, "canceled"));
            }
            let h = hosts.entry(key.clone()).or_default();
            if h.h2.as_ref().is_some_and(|(c, _)| !c.usable()) {
                h.h2 = None;
            }
            if let Some((conn, space)) = &h.h2 {
                return Ok(Link::Http2 {
                    conn: conn.clone(),
                    reused: true,
                    space: *space,
                });
            }
            let idle = if fresh { None } else { h.idle.pop() };
            // a server that keeps every connection busy may hold up a
            // request only for so long
            let patient = started.elapsed() < self.timeout;
            if idle.is_none() && patient && (h.asking || h.active >= MAX_PER_HOST) {
                hosts = self
                    .pool
                    .freed
                    .wait_timeout(hosts, Duration::from_secs(1))
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
                continue;
            }
            h.active += 1;
            let asking = idle.is_none() && !h.http1;
            h.asking |= asking;
            let h2 = !h.refuses_h2;
            drop(hosts);
            let slot = Slot {
                pool: self.pool.clone(),
                key: key.clone(),
                asking,
            };
            return match idle {
                Some(conn) => Ok(Link::Http1 {
                    conn,
                    reused: true,
                    slot,
                }),
                None => self.connect(url, slot, h2, from),
            };
        }
    }

    /// Connect to `host`, but to none of its addresses that a page `from`
    /// somewhere may not reach.
    fn tcp(
        &self,
        host: &str,
        port: u16,
        from: Option<Space>,
    ) -> Result<(TcpStream, Space), NetError> {
        let (s, space) = match self.names.get(host) {
            Some(ip) => crate::host::reach(host, std::iter::once((*ip, port).into()), from)?,
            None => crate::host::host().connect(host, port, from)?,
        };
        let _ = s.set_read_timeout(Some(self.timeout));
        let _ = s.set_write_timeout(Some(self.timeout));
        let _ = s.set_nodelay(true);
        Ok((s, space))
    }

    /// Open a CONNECT tunnel through an HTTP proxy.
    fn tunnel(&self, p: &ProxyAddr, host: &str, port: u16) -> Result<TcpStream, NetError> {
        let mut s = self.tcp(&p.host, p.port, None)?.0;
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

    /// A whole response.
    fn http(&self, req: &Request) -> Result<Response, NetError> {
        let (head, body) = match self.begin(req, &Cancel::default(), self.timeout)? {
            Begun::Stored(head, body) => (head, body.to_vec()),
            Begun::Wire(head, mut wire, store) => {
                let too_large = || NetError::new(ErrorKind::TooLarge, "body too large");
                if wire.left().is_some_and(|n| n > self.max_body) {
                    return Err(too_large());
                }
                let mut body = Vec::new();
                while let Some(piece) = wire.next()? {
                    if piece.len() > self.max_body - body.len() {
                        return Err(too_large());
                    }
                    body.extend_from_slice(&piece);
                }
                wire.release();
                let mut body = decode_body(&head.headers, body, self.max_body)?;
                if let Some(s) = store {
                    let shared = Arc::new(body);
                    self.store(*s, shared.clone());
                    body = Arc::try_unwrap(shared).unwrap_or_else(|b| b.to_vec());
                }
                (head, body)
            }
        };
        Ok(head.response(&req.url, body))
    }

    /// Answer a request from the cache, or send it and read the head of
    /// the response, waiting at most `patience` for each piece of it.
    pub(crate) fn begin(
        &self,
        req: &Request,
        cancel: &Cancel,
        patience: Duration,
    ) -> Result<Begun, NetError> {
        let mut headers = self.request_headers(req);
        may_ask(req)?;
        let stored = |e: &cache::Entry, headers: Headers, space| {
            may_reach(req.from, space, req.url.host_str())?;
            let (status, status_text) = (e.status, e.status_text.clone());
            let head = Head {
                status,
                status_text,
                headers,
                space,
            };
            Ok(Begun::Stored(head, e.body.clone()))
        };

        let mode = cache_mode(req);
        let key = cache::Key {
            url: req.url.without_fragment().to_string(),
            partition: req.partition.clone().unwrap_or_else(|| req.url.origin()),
            cookies: req.cookies_allowed(),
        };
        let mut old = None;
        if !matches!(mode, CacheMode::NoStore | CacheMode::Reload) {
            old = crate::lock(&self.cache).get(&key, &headers);
            if let Some(e) = &old {
                let any_age = matches!(mode, CacheMode::ForceCache | CacheMode::OnlyIfCached);
                if any_age || mode == CacheMode::Default && e.is_fresh(SystemTime::now()) {
                    return stored(e, e.headers.clone(), e.space);
                }
            }
        }
        if mode == CacheMode::OnlyIfCached {
            return Err(NetError::new(ErrorKind::NotFound, "not in the cache"));
        }
        // what `Vary` compares later: the request without our additions
        let plain = headers.clone();
        if let Some(e) = &old {
            for (k, v) in e.conditions() {
                headers.set(k, v);
            }
        }
        // caches on the way are to act alike
        if mode == CacheMode::Reload && !headers.has("cache-control") {
            headers.set("Cache-Control", "no-cache");
        } else if mode == CacheMode::NoCache && !headers.has("cache-control") {
            headers.set("Cache-Control", "max-age=0");
        }

        let asked = SystemTime::now();
        let (head, mut wire) = self.exchange(req, &headers, cancel, patience)?;
        if let Some(h) = head.headers.get("strict-transport-security") {
            crate::lock(&self.hsts).note(&req.url, h);
        }
        if req.cookies_allowed() {
            let mut jar = crate::lock(&self.cookies);
            for sc in head.headers.get_all("set-cookie") {
                jar.set(&req.url, sc, req.access_to_set());
            }
        }
        let entry = |status, text: &str, headers: &Headers, body| {
            cache::Entry::new(
                &plain,
                status,
                text,
                headers,
                body,
                head.space,
                asked,
                SystemTime::now(),
            )
        };
        if let Some(e) = old.filter(|_| head.status == 304) {
            // (it has no body)
            if let Ok(None) = wire.next() {
                wire.release();
            }
            let headers = e.updated(&head.headers);
            match entry(e.status, &e.status_text, &headers, e.body.clone()) {
                Some(new) => crate::lock(&self.cache).put(key, new),
                None => crate::lock(&self.cache).remove(&key),
            }
            return stored(&e, headers, head.space);
        }
        let mut store = None;
        if mode != CacheMode::NoStore {
            match entry(
                head.status,
                &head.status_text,
                &head.headers,
                Arc::default(),
            ) {
                Some(entry) => store = Some(Box::new(Store { key, entry })),
                // (a server error doesn't make the old copy wrong)
                None if head.status < 500 => crate::lock(&self.cache).remove(&key),
                None => {}
            }
        } else if !matches!(req.method.as_str(), "GET" | "HEAD" | "OPTIONS") && head.status < 400 {
            crate::lock(&self.cache).invalidate(&key.url);
        }
        Ok(Begun::Wire(head, Box::new(wire), store))
    }

    /// The decoded body of a response to store has arrived.
    pub(crate) fn store(&self, s: Store, body: Arc<Vec<u8>>) {
        let Store { key, mut entry } = s;
        let mut cache = crate::lock(&self.cache);
        if body.len() > cache::MAX_ENTRY {
            return cache.remove(&key);
        }
        entry.body = body;
        cache.put(key, entry);
    }

    /// Every header of a request but those of the connection.
    fn request_headers(&self, req: &Request) -> Headers {
        let mut h = Headers::default();
        let mut add = |k: &str, v: &str| {
            if !req.headers.has(k) {
                h.0.push((k.into(), v.into()));
            }
        };
        add("User-Agent", &self.user_agent);
        add("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,image/png,image/jpeg,image/gif,*/*;q=0.8");
        add("Accept-Language", "en-US,en;q=0.9");
        // the newer codings only where no old proxy can stumble over them
        add(
            "Accept-Encoding",
            if req.url.is_potentially_trustworthy() {
                "gzip, deflate, br, zstd"
            } else {
                "gzip, deflate"
            },
        );
        if req.cookies_allowed() {
            if let Some(c) = crate::lock(&self.cookies).get(&req.url, req.access()) {
                add("Cookie", &c);
            }
            // (another site's page can't use the user's sign-in at all)
            if req.access() != Access::CrossSite {
                if let Some(a) = crate::lock(&self.logins).header(&req.url) {
                    add("Authorization", a);
                }
            }
        }
        if !req.body.is_empty() || matches!(req.method.as_str(), "POST" | "PUT" | "PATCH") {
            add("Content-Length", &req.body.len().to_string());
        }
        // (a line break in a value would start a header of its own)
        let sound = |s: &str| !s.contains(['\r', '\n', '\0']);
        let own = req.headers.0.iter();
        h.0.extend(own.filter(|(k, v)| sound(k) && sound(v)).cloned());
        h
    }

    /// Send a request, over a connection kept from earlier if there is one;
    /// where such a connection turns out to be gone, on a new one.
    fn exchange(
        &self,
        req: &Request,
        headers: &Headers,
        cancel: &Cancel,
        patience: Duration,
    ) -> Result<(Head, Wire), NetError> {
        let url = &req.url;
        let key = PoolKey {
            scheme: url.scheme.clone(),
            host: url.host_str().to_string(),
            port: url.port_or_default().unwrap_or(0),
        };
        let repeatable = matches!(
            req.method.as_str(),
            "GET" | "HEAD" | "OPTIONS" | "PUT" | "DELETE"
        );
        let mut fresh = false;
        let mut last = NetError::new(ErrorKind::Io, "request failed");
        for _ in 0..3 {
            let link = self.link(&key, url, fresh, req.from, cancel)?;
            // (one that was made for somebody else)
            let (Link::Http1 {
                conn: Conn { space, .. },
                ..
            }
            | Link::Http2 { space, .. }) = &link;
            may_reach(req.from, *space, url.host_str())?;
            match link {
                Link::Http1 {
                    mut conn,
                    reused,
                    slot,
                } => {
                    conn.set_read_timeout(Some(patience));
                    cancel.attach(Stop::Socket(conn.socket().try_clone().map_err(io_err)?))?;
                    match self.http1(&mut conn, req, headers) {
                        Ok((head, framed)) => {
                            return Ok((head, Wire::Http1(conn, framed, slot)));
                        }
                        // The server may close a kept connection just as the
                        // next request goes out. A request that changes
                        // something is only repeated if that is what happened.
                        Err((e, answered))
                            if reused
                                && e.kind != ErrorKind::TooLarge
                                && (repeatable || !answered && e.kind != ErrorKind::Timeout) =>
                        {
                            last = e;
                        }
                        Err((e, _)) => return Err(e),
                    }
                }
                Link::Http2 {
                    conn,
                    reused,
                    space,
                } => {
                    let list = h2_headers(req, headers);
                    let head_only = req.method == "HEAD";
                    match conn.request(&list, &req.body, head_only, cancel, patience) {
                        Ok((status, headers, reader)) => {
                            let head = Head {
                                status,
                                status_text: String::new(),
                                headers,
                                space,
                            };
                            return Ok((head, Wire::Http2(reader)));
                        }
                        Err(h2::Error::Unprocessed(e)) => last = e,
                        Err(h2::Error::Lost(e)) if reused && repeatable => last = e,
                        Err(h2::Error::Http11Required) => {
                            last = NetError::new(ErrorKind::Protocol, "HTTP/1.1 required");
                            if let Some(h) = crate::lock(&self.pool.hosts).get_mut(&key) {
                                h.refuses_h2 = true;
                                h.h2 = None;
                            }
                        }
                        Err(h2::Error::Lost(e) | h2::Error::Failed(e)) => return Err(e),
                    }
                }
            }
            fresh = true;
        }
        Err(last)
    }

    /// One HTTP/1.1 exchange, up to the body of the response, or an error
    /// and whether any of the response came.
    fn http1(
        &self,
        conn: &mut Conn,
        req: &Request,
        headers: &Headers,
    ) -> Result<(Head, Framed), (NetError, bool)> {
        let url = &req.url;
        let proxy_direct = matches!(
            self.proxy.for_url(&url.scheme, url.host_str()),
            Some((_, false))
        );
        let target = if proxy_direct {
            url.without_fragment().to_string()
        } else {
            url.path_and_query()
        };
        let mut head = format!(
            "{} {target} HTTP/1.1\r\nHost: {}\r\n",
            req.method,
            authority(url)
        );
        if !headers.has("connection") {
            head.push_str("Connection: keep-alive\r\n");
        }
        for (k, v) in &headers.0 {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        conn.stream
            .write_all(head.as_bytes())
            .and_then(|_| conn.stream.write_all(&req.body))
            .and_then(|_| conn.stream.flush())
            .map_err(|e| (io_err(e), false))?;
        let answered = match conn.pos < conn.buf.len() {
            true => Ok(1),
            false => conn.fill(),
        };
        match answered {
            Ok(0) => {
                let why = "connection closed before response";
                Err((NetError::new(ErrorKind::Protocol, why), false))
            }
            Ok(_) => self.read_response_head(conn, req).map_err(|e| (e, true)),
            Err(e) => Err((e, false)),
        }
    }

    fn read_response_head(
        &self,
        conn: &mut Conn,
        req: &Request,
    ) -> Result<(Head, Framed), NetError> {
        let mut interim = 0;
        let (head, version11) = loop {
            let head = conn.read_head()?;
            let (head, version11) = parse_head(&head, conn.space)?;
            if (100..200).contains(&head.status) && head.status != 101 {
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
            break (head, version11);
        };
        let framed = Framed::new(req, head.status, &head.headers, version11);
        Ok((head, framed))
    }
}

/// The head of an HTTP/1 response that came from `space`, and whether that is version 1.1.
pub(crate) fn parse_head(head: &[u8], space: Space) -> Result<(Head, bool), NetError> {
    let text = String::from_utf8_lossy(head);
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
    let status_text = parts.next().unwrap_or("").to_string();
    let mut headers = Headers::default();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            headers.0.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let version11 = version == "HTTP/1.1";
    let head = Head {
        status,
        status_text,
        headers,
        space,
    };
    Ok((head, version11))
}

impl Drop for Client {
    fn drop(&mut self) {
        // their reading threads would hold on to them
        for h in crate::lock(&self.pool.hosts).values() {
            if let Some(c) = &h.h2 {
                c.0.close();
            }
        }
    }
}

/// May a page `from` somewhere load something of `host`, which is in
/// `space`? (`None`: it is the user who goes there.)
pub(crate) fn may_reach(from: Option<Space>, space: Space, host: &str) -> Result<(), NetError> {
    match from {
        Some(from) if space > from => Err(NetError::new(
            ErrorKind::Blocked,
            format!("a page from {from} may not reach {host} on {space}"),
        )),
        _ => Ok(()),
    }
}

/// Is the request's address one that such a request may go to, as far as it
/// tells?
pub(crate) fn may_ask(req: &Request) -> Result<(), NetError> {
    let host = req.url.host_str();
    if let Some(space) = Space::of_host(host) {
        may_reach(req.from, space, host)?;
    }
    let port = req.url.port_or_default().unwrap_or(0);
    if blocked_port(port) {
        let why = format!("{host}: port {port} is not for web pages");
        return Err(NetError::new(ErrorKind::Blocked, why));
    }
    Ok(())
}

/// How a request uses the cache: as asked, unless its method or headers
/// have no use for it.
fn cache_mode(req: &Request) -> CacheMode {
    let own = |k: &str| {
        let k = k.to_ascii_lowercase();
        k == "range" || k == "authorization" || k.starts_with("if-")
    };
    if req.method != "GET" || req.headers.0.iter().any(|(k, _)| own(k)) {
        return CacheMode::NoStore;
    }
    if req.cache == CacheMode::Default {
        let cc = cache::Directives::of(&req.headers);
        if cc.has("no-store") {
            return CacheMode::NoStore;
        }
        if cc.has("no-cache") || cc.has("max-age") || req.headers.has("pragma") {
            return CacheMode::NoCache;
        }
    }
    req.cache
}

/// What a new connection is for.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Purpose {
    /// Requests, over HTTP/2 if the server speaks it.
    Any,
    Http1,
    /// Goes through any proxy as a tunnel.
    WebSocket,
}

/// `host[:port]`, without a scheme's usual port.
pub(crate) fn authority(url: &Url) -> String {
    match url.port {
        Some(p) => format!("{}:{p}", url.host_str()),
        None => url.host_str().to_string(),
    }
}

/// A request's header list as HTTP/2 wants it.
fn h2_headers(req: &Request, headers: &Headers) -> Vec<(String, String)> {
    let mut out = vec![
        (":method".into(), req.method.clone()),
        (":scheme".into(), req.url.scheme.clone()),
        (":authority".into(), authority(&req.url)),
        (":path".into(), req.url.path_and_query()),
    ];
    for (k, v) in &headers.0 {
        let k = k.to_ascii_lowercase();
        // about the connection, which isn't HTTP/1.1's
        let hop = matches!(
            k.as_str(),
            "connection"
                | "host"
                | "keep-alive"
                | "proxy-connection"
                | "te"
                | "transfer-encoding"
                | "upgrade"
        );
        if !hop {
            out.push((k, v.clone()));
        }
    }
    out
}

/// The content codings of a response, in the order they were applied.
pub(crate) fn codings(headers: &Headers) -> Result<Vec<String>, NetError> {
    let all: Vec<String> = headers
        .get_all("content-encoding")
        .flat_map(|v| v.split(','))
        .map(|c| c.trim().to_ascii_lowercase())
        .filter(|c| !c.is_empty() && c != "identity")
        .collect();
    if all.len() > MAX_CODINGS {
        let why = "too many content codings";
        return Err(NetError::new(ErrorKind::Protocol, why));
    }
    Ok(all)
}

/// Undo a response's content codings, the last one applied first.
pub(crate) fn decode_body(
    headers: &Headers,
    body: Vec<u8>,
    max: usize,
) -> Result<Vec<u8>, NetError> {
    let all = codings(headers)?;
    let mut body = body;
    for coding in all.iter().rev() {
        // a response without a body (to HEAD, say) still names its coding
        if body.is_empty() {
            break;
        }
        body = match coding.as_str() {
            "gzip" | "x-gzip" => cs_codec::gzip::decompress_limit(&body, max),
            "deflate" if cs_codec::zlib::looks_like_zlib(&body) => {
                cs_codec::zlib::decompress_limit(&body, max)
            }
            "deflate" => cs_codec::inflate::decompress_partial(&body, max).map(|(v, _)| v),
            "br" => cs_codec::brotli::decompress_limited(&body, max),
            "zstd" => cs_codec::zstd::decompress_limit(&body, max),
            // not one we asked for: hand it on as it is
            _ => return Ok(body),
        }
        .map_err(|e| {
            let kind = match e {
                cs_codec::CodecError::TooLarge => ErrorKind::TooLarge,
                _ => ErrorKind::Protocol,
            };
            NetError::new(kind, format!("{coding}: {e}"))
        })?;
    }
    Ok(body)
}

/// Guess a MIME type from a file name.
pub fn mime_from_path(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => "text/html",
        "xhtml" => "application/xhtml+xml",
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
    let host = crate::host::host();
    let failed = |e: std::io::Error| {
        let kind = match e.kind() {
            std::io::ErrorKind::Unsupported => ErrorKind::Unsupported,
            _ => ErrorKind::NotFound,
        };
        NetError::new(kind, format!("{}: {e}", path.display()))
    };
    let opened = host.open(&path);
    if matches!(&opened, Err(e) if e.kind() == std::io::ErrorKind::IsADirectory) {
        // a simple directory listing
        let entries = host.list(&path).map_err(io_err)?.into_iter();
        let mut entries: Vec<String> = entries
            .map(|e| if e.is_dir { e.name + "/" } else { e.name })
            .collect();
        entries.lean_sort();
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
            space: Space::Loopback,
        });
    }
    // read at most the limit, even if the file grows meanwhile
    let file = opened.map_err(failed)?;
    let size = file.metadata().map_or(0, |m| m.len());
    let limit = max_body as u64;
    let mut body = Vec::new();
    if size <= limit {
        file.take(limit + 1)
            .read_to_end(&mut body)
            .map_err(failed)?;
    }
    if size.max(body.len() as u64) > limit {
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
        space: Space::Loopback,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn why_a_certificate_is_refused() {
        use rustls::CertificateError as C;
        let of = |c| BadCertificate::of(&rustls::Error::InvalidCertificate(c));
        assert_eq!(of(C::Expired), Some(BadCertificate::Expired));
        assert_eq!(of(C::NotValidYet), Some(BadCertificate::NotYetValid));
        assert_eq!(of(C::NotValidForName), Some(BadCertificate::WrongName));
        assert_eq!(of(C::UnknownIssuer), Some(BadCertificate::UnknownIssuer));
        assert_eq!(of(C::Revoked), Some(BadCertificate::Revoked));
        assert_eq!(of(C::BadSignature), Some(BadCertificate::Other));
        assert_eq!(BadCertificate::of(&rustls::Error::DecryptError), None);
    }

    #[test]
    fn a_stricter_referrer_policy_tells_less() {
        use ReferrerPolicy as P;
        let u = |s: &str| Url::parse(s).unwrap();
        let from = u("https://a.example/p?q");
        let (own, other) = (u("https://a.example/x"), u("https://b.example/"));
        let got = |p: P, to: &Url| p.referrer(&from, to);
        assert_eq!(got(P::NoReferrer, &own), None);
        assert_eq!(got(P::SameOrigin, &other), None);
        assert_eq!(
            got(P::SameOrigin, &own).as_deref(),
            Some("https://a.example/p?q")
        );
        assert_eq!(got(P::Origin, &own).as_deref(), Some("https://a.example/"));
        let mut h = Headers::default();
        h.set("Referrer-Policy", "unsafe-url, no-referrer, nonsense");
        assert_eq!(P::from_headers(&h), Some(P::NoReferrer));
    }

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
