//! WebSocket connections (RFC 6455, the client side), without extensions.
//!
//! [`Client::websocket`] shakes hands and starts a thread that writes; the
//! caller reads with [`Incoming::next`] on a thread of its own. The server
//! is not trusted: a message is put together only up to a limit, memory
//! grows with what has arrived (never with what a length field claims), and
//! at most one answer to a ping waits to be sent.

use std::collections::VecDeque;
use std::io::{ErrorKind as Io, Read};
use std::net::Shutdown;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use rustls::crypto::SecureRandom;

use crate::duplex::Duplex;
use crate::http::{authority, io_err, may_ask, parse_head, Purpose, MAX_HEAD};
use crate::http::{Client, ErrorKind, Headers, NetError, Request};
use crate::lock;
use crate::stream::{Cancel, Stop};
use crate::url::{percent_decode_str, Url};

/// How long the server may take to answer our Close.
const CLOSE_PATIENCE: Duration = Duration::from_secs(10);
/// Bytes of a message masked, encrypted and written at a time.
const PIECE: usize = 64 << 10;

const CONTINUATION: u8 = 0;
const TEXT: u8 = 1;
const BINARY: u8 = 2;
const CLOSE: u8 = 8;
const PING: u8 = 9;
const PONG: u8 = 10;

#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    Text(String),
    Binary(Vec<u8>),
}

/// How a connection ended.
#[derive(Clone, Debug, PartialEq)]
pub struct Closed {
    /// The server's code; 1005 if it gave none, 1006 without a Close.
    pub code: u16,
    pub reason: String,
    /// Both sides said goodbye.
    pub clean: bool,
    /// What the server did wrong.
    pub error: Option<String>,
}

/// The sending side, for any thread.
pub struct WebSocket {
    io: Duplex,
    out: Mutex<Out>,
    changed: Condvar,
    random: &'static dyn SecureRandom,
}

#[derive(Default)]
struct Out {
    queue: VecDeque<(u8, Vec<u8>)>,
    /// Bytes of messages (without framing) handed to the system.
    written: u64,
    /// Our Close is queued or sent: nothing follows it.
    closing: bool,
    /// The server's Close came, or none will.
    answered: bool,
    /// Nobody cares for messages any more, not even for half-written ones.
    hurry: bool,
    /// The connection is gone.
    ended: bool,
}

/// The receiving side.
pub struct Incoming {
    socket: Arc<WebSocket>,
    /// Decrypted bytes, used up to `at`.
    buf: Vec<u8>,
    at: usize,
    raw: Vec<u8>,
    /// What is left of a data frame, and whether it is the message's last.
    frame: Option<(u64, bool)>,
    /// The message so far, and whether it is text.
    message: Option<(bool, Vec<u8>)>,
    max: usize,
    fits: fn(usize) -> bool,
}

pub struct Opened {
    pub socket: Arc<WebSocket>,
    pub incoming: Incoming,
    /// The subprotocol the server chose, or "".
    pub protocol: String,
}

/// What a script asks for.
pub struct Handshake<'a> {
    /// The `ws:` or `wss:` URL, the page's `Origin`, and what the page may
    /// ask for, as for any other request.
    pub request: &'a Request,
    pub protocols: &'a [String],
    /// Largest message to accept.
    pub max_message: usize,
    /// Is there memory for so many bytes more?
    pub fits: fn(usize) -> bool,
}

fn protocol(why: impl Into<String>) -> NetError {
    NetError::new(ErrorKind::Protocol, why)
}

/// The `Sec-WebSocket-Accept` that proves that a server read the key.
pub fn accept(key: &str) -> String {
    let all = format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    cs_codec::base64::encode(&sha1(all.as_bytes()))
}

/// SHA-1, which the handshake needs to show that the server knows the
/// protocol (nothing secret depends on it).
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    msg.push(0x80);
    msg.resize((msg.len() + 8).next_multiple_of(64) - 8, 0);
    msg.extend_from_slice(&(data.len() as u64 * 8).to_be_bytes());
    for block in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (i, b) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, w) in w.iter().enumerate() {
            let (f, k) = match i / 20 {
                0 => (b & c | !b & d, 0x5A827999),
                1 => (b ^ c ^ d, 0x6ED9EBA1),
                2 => (b & c | b & d | c & d, 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e);
            let t = t.wrapping_add(k).wrapping_add(*w);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (h, v) in h.iter_mut().zip([a, b, c, d, e]) {
            *h = h.wrapping_add(v);
        }
    }
    let mut out = [0; 20];
    for (o, h) in out.chunks_exact_mut(4).zip(h) {
        o.copy_from_slice(&h.to_be_bytes());
    }
    out
}

/// The right to connect to a server: one WebSocket at a time may, so that
/// a page can't flood a server with handshakes.
struct Turn<'a>(&'a Client, String);

impl Turn<'_> {
    fn take<'a>(client: &'a Client, url: &Url, cancel: &Cancel) -> Result<Turn<'a>, NetError> {
        let key = url.origin();
        let (busy, freed) = &client.ws_turns;
        let mut servers = lock(busy);
        while servers.contains(&key) {
            if cancel.is_canceled() {
                return Err(NetError::new(ErrorKind::Io, "canceled"));
            }
            servers = freed
                .wait_timeout(servers, Duration::from_millis(200))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        servers.insert(key.clone());
        Ok(Turn(client, key))
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        lock(&self.0.ws_turns.0).remove(&self.1);
        self.0.ws_turns.1.notify_all();
    }
}

impl Client {
    /// Open a WebSocket connection. `cancel` ends it at any time, without a
    /// goodbye.
    pub fn websocket(&self, ask: &Handshake, cancel: &Cancel) -> Result<Opened, NetError> {
        let mut req = ask.request.clone();
        req.url.scheme = match req.url.scheme.as_str() {
            "ws" => "http".into(),
            "wss" => "https".into(),
            other => return Err(protocol(format!("not a WebSocket scheme: {other}"))),
        };
        lock(&self.hsts).upgrade(&mut req.url);
        if req.secure && !req.url.is_potentially_trustworthy() {
            let why = "a page that came over https may not use an insecure connection";
            return Err(NetError::new(ErrorKind::Blocked, why));
        }
        may_ask(&req)?;
        let url = &req.url;
        let random = rustls::crypto::ring::default_provider().secure_random;
        let mut key = [0; 16];
        random
            .fill(&mut key)
            .map_err(|_| NetError::new(ErrorKind::Io, "no random numbers from the system"))?;
        let key = cs_codec::base64::encode(&key);

        let _turn = Turn::take(self, url, cancel)?;
        let (sock, tls, space) = self.dial(url, Purpose::WebSocket, req.from)?;
        cancel.attach(Stop::Socket(sock.try_clone().map_err(io_err)?))?;
        let _ = sock.set_write_timeout(Some(Duration::from_secs(5)));
        let io = Duplex::new(sock, tls);
        io.send(self.hello(&req, ask.protocols, &key).as_bytes(), || false)
            .map_err(io_err)?;

        let mut raw = vec![0; 32 << 10];
        let mut buf = Vec::new();
        io.decrypt(&[], &mut buf)?;
        let end = loop {
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break i + 4;
            }
            if buf.len() > MAX_HEAD {
                return Err(protocol("response head too large"));
            }
            match (&io.sock).read(&mut raw) {
                Ok(0) => return Err(protocol("connection closed before response")),
                Ok(n) => io.decrypt(&raw[..n], &mut buf)?,
                Err(e) if e.kind() == Io::Interrupted => {}
                Err(e) => return Err(io_err(e)),
            }
        };
        let (head, _) = parse_head(&buf[..end], space)?;
        if req.cookies_allowed() {
            let mut jar = lock(&self.cookies);
            for c in head.headers.get_all("set-cookie") {
                jar.set(url, c, req.access_to_set());
            }
        }
        let chosen = check(head.status, &head.headers, &key, ask.protocols)?;
        io.sock.set_read_timeout(None).map_err(io_err)?;

        let socket = Arc::new(WebSocket {
            io,
            out: Mutex::default(),
            changed: Condvar::new(),
            random,
        });
        let writer = socket.clone();
        std::thread::Builder::new()
            .name("websocket".into())
            .stack_size(256 << 10)
            .spawn(move || {
                writer.write_loop();
                writer.end();
            })
            .map_err(io_err)?;
        Ok(Opened {
            incoming: Incoming {
                socket: socket.clone(),
                buf,
                at: end,
                raw,
                frame: None,
                message: None,
                max: ask.max_message,
                fits: ask.fits,
            },
            socket,
            protocol: chosen,
        })
    }

    fn hello(&self, req: &Request, protocols: &[String], key: &str) -> String {
        let url = &req.url;
        let mut s = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {}\r\nOrigin: {}\r\n",
            url.path_and_query(),
            authority(url),
            self.user_agent,
            req.headers.get("Origin").unwrap_or("null")
        );
        s.push_str("Connection: Upgrade\r\nUpgrade: websocket\r\nPragma: no-cache\r\nCache-Control: no-cache\r\nAccept-Language: en-US,en;q=0.9\r\nSec-WebSocket-Version: 13\r\n");
        let mut add = |k: &str, v: &str| s.push_str(&format!("{k}: {v}\r\n"));
        add("Sec-WebSocket-Key", key);
        if !protocols.is_empty() {
            add("Sec-WebSocket-Protocol", &protocols.join(", "));
        }
        if !url.username.is_empty() || !url.password.is_empty() {
            let [name, password] = [&url.username, &url.password].map(|s| percent_decode_str(s));
            let both = cs_codec::base64::encode(format!("{name}:{password}").as_bytes());
            add("Authorization", &format!("Basic {both}"));
        }
        if req.cookies_allowed() {
            if let Some(c) = lock(&self.cookies).get(url, req.access()) {
                add("Cookie", &c);
            }
        }
        s.push_str("\r\n");
        s
    }
}

/// Did the server accept? Returns the subprotocol it chose.
fn check(
    status: u16,
    headers: &Headers,
    key: &str,
    protocols: &[String],
) -> Result<String, NetError> {
    if status != 101 {
        return Err(protocol(format!("unexpected response code: {status}")));
    }
    let one = |name: &str| {
        let mut all = headers.get_all(name);
        let first = all.next().unwrap_or("").to_string();
        match all.next() {
            Some(_) => Err(protocol(format!("more than one {name} header"))),
            None => Ok(first),
        }
    };
    if !one("Upgrade")?.eq_ignore_ascii_case("websocket") {
        return Err(protocol("no 'Upgrade: websocket' in the response"));
    }
    if !headers
        .get_all("Connection")
        .flat_map(|v| v.split(','))
        .any(|t| t.trim().eq_ignore_ascii_case("upgrade"))
    {
        return Err(protocol("no 'Connection: Upgrade' in the response"));
    }
    if one("Sec-WebSocket-Accept")? != accept(key) {
        return Err(protocol("wrong 'Sec-WebSocket-Accept' in the response"));
    }
    if !one("Sec-WebSocket-Extensions")?.is_empty() {
        return Err(protocol("the server uses an extension nobody asked for"));
    }
    let chosen = one("Sec-WebSocket-Protocol")?;
    if headers.has("Sec-WebSocket-Protocol") && !protocols.contains(&chosen) {
        return Err(protocol(format!(
            "the server chose a subprotocol nobody asked for: {chosen:?}"
        )));
    }
    Ok(chosen)
}

impl WebSocket {
    /// Queue a message; false when the connection is closing or closed.
    pub fn send(&self, m: Message) -> bool {
        let mut o = lock(&self.out);
        if o.closing || o.ended {
            return false;
        }
        o.queue.push_back(match m {
            Message::Text(s) => (TEXT, s.into_bytes()),
            Message::Binary(b) => (BINARY, b),
        });
        self.changed.notify_all();
        true
    }

    /// Bytes of messages that have been handed to the system so far.
    pub fn written(&self) -> u64 {
        lock(&self.out).written
    }

    /// Say goodbye after what is queued.
    pub fn close(&self, code: Option<u16>, reason: &str) {
        self.say_close(&mut lock(&self.out), code, reason);
    }

    /// The page is gone: say goodbye now.
    pub fn leave(&self) {
        let mut o = lock(&self.out);
        o.queue.retain(|m| m.0 == CLOSE);
        o.hurry = true;
        self.say_close(&mut o, Some(1001), "");
    }

    fn say_close(&self, o: &mut Out, code: Option<u16>, reason: &str) {
        if !o.closing {
            o.closing = true;
            let mut payload = Vec::new();
            if let Some(c) = code {
                payload.extend_from_slice(&c.to_be_bytes());
                payload.extend_from_slice(reason.as_bytes());
            }
            o.queue.push_back((CLOSE, payload));
        }
        self.changed.notify_all();
    }

    /// The connection is over, whatever is still queued.
    fn end(&self) {
        lock(&self.out).ended = true;
        self.changed.notify_all();
        let _ = self.io.sock.shutdown(Shutdown::Both);
    }

    fn write_loop(&self) {
        loop {
            let mut o = lock(&self.out);
            let (kind, payload) = loop {
                if o.ended {
                    return;
                }
                if let Some(next) = o.queue.pop_front() {
                    break next;
                }
                o = self.changed.wait(o).unwrap_or_else(|e| e.into_inner());
            };
            drop(o);
            if self.write(kind, payload).is_err() {
                return;
            }
            if kind == CLOSE {
                let o = lock(&self.out);
                let _ = self
                    .changed
                    .wait_timeout_while(o, CLOSE_PATIENCE, |o| !o.answered && !o.ended);
                return;
            }
        }
    }

    /// Write one frame, masked: what a page sends must not look like, say,
    /// an HTTP request to whatever is on the way.
    fn write(&self, kind: u8, mut payload: Vec<u8>) -> std::io::Result<()> {
        let mut mask = [0; 4];
        self.random
            .fill(&mut mask)
            .map_err(|_| std::io::Error::other("no random numbers"))?;
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i & 3];
        }
        let mut out = vec![0x80 | kind];
        match payload.len() {
            n @ 0..=125 => out.push(0x80 | n as u8),
            n @ 126..=0xFFFF => {
                out.push(0x80 | 126);
                out.extend_from_slice(&(n as u16).to_be_bytes());
            }
            n => {
                out.push(0x80 | 127);
                out.extend_from_slice(&(n as u64).to_be_bytes());
            }
        }
        out.extend_from_slice(&mask);
        let mut at = 0;
        loop {
            let to = payload.len().min(at + PIECE);
            out.extend_from_slice(&payload[at..to]);
            // (a server that takes nothing for a while is only slow)
            self.io.send(&out, || !lock(&self.out).hurry)?;
            let mut o = lock(&self.out);
            if matches!(kind, TEXT | BINARY) {
                o.written += (to - at) as u64;
            }
            if to == payload.len() {
                return Ok(());
            }
            if o.hurry || o.ended {
                return Err(Io::Interrupted.into());
            }
            drop(o);
            at = to;
            out.clear();
        }
    }
}

/// Why this end gives up on a connection: the code for the server, and what
/// it did.
struct Broken(u16, String);

fn broken<T>(code: u16, why: impl Into<String>) -> Result<T, Broken> {
    Err(Broken(code, why.into()))
}

enum Step {
    Message(Message),
    Closed(Closed),
    More,
}

impl Incoming {
    /// The next message, however long it takes.
    pub fn next(&mut self) -> Result<Message, Closed> {
        let gone = |error| Closed {
            code: 1006,
            reason: String::new(),
            clean: false,
            error,
        };
        loop {
            match self.step() {
                Ok(Step::Message(m)) => return Ok(m),
                Ok(Step::Closed(c)) => return Err(c),
                Ok(Step::More) => {}
                Err(Broken(code, why)) => {
                    let mut o = lock(&self.socket.out);
                    o.queue.clear();
                    (o.closing, o.answered, o.hurry) = (false, true, true);
                    self.socket.say_close(&mut o, Some(code), "");
                    return Err(gone(Some(why)));
                }
            }
            self.buf.drain(..self.at);
            self.at = 0;
            let read = (&self.socket.io.sock).read(&mut self.raw);
            let got = match read {
                Ok(0) => return Err(gone(None)),
                Ok(n) => self.socket.io.decrypt(&self.raw[..n], &mut self.buf),
                Err(e) if e.kind() == Io::Interrupted => Ok(()),
                Err(_) => return Err(gone(None)),
            };
            if let Err(e) = got {
                return Err(gone(Some(e.message)));
            }
        }
    }

    /// Use what is in the buffer, up to the end of a message.
    fn step(&mut self) -> Result<Step, Broken> {
        loop {
            if let Some((left, last)) = self.frame {
                let Some((_, message)) = &mut self.message else {
                    return broken(1002, "a frame of no message");
                };
                let there = (self.buf.len() - self.at) as u64;
                let n = left.min(there) as usize;
                if !(self.fits)(n) {
                    return broken(1009, "no memory left for a message");
                }
                message.extend_from_slice(&self.buf[self.at..self.at + n]);
                self.at += n;
                let left = left - n as u64;
                if left > 0 {
                    self.frame = Some((left, last));
                    return Ok(Step::More);
                }
                self.frame = None;
                if last {
                    return self.whole();
                }
            }
            let Some((kind, last, len, head)) = header(&self.buf[self.at..])? else {
                return Ok(Step::More);
            };
            if kind < CLOSE {
                self.start(kind)?;
                let so_far = self.message.as_ref().map_or(0, |m| m.1.len());
                if len > (self.max - so_far.min(self.max)) as u64 {
                    return broken(1009, "a message is too large");
                }
                self.at += head;
                self.frame = Some((len, last));
                continue;
            }
            let from = self.at + head;
            let Some(payload) = self.buf.get(from..from + len as usize) else {
                return Ok(Step::More);
            };
            self.at = from + len as usize;
            match kind {
                PING => {
                    let mut o = lock(&self.socket.out);
                    // only the latest ping needs an answer
                    o.queue.retain(|m| m.0 != PONG);
                    if !o.closing {
                        o.queue.push_front((PONG, payload.to_vec()));
                        self.socket.changed.notify_all();
                    }
                }
                PONG => {}
                _ => {
                    let (code, reason) = goodbye(payload)?;
                    let mut o = lock(&self.socket.out);
                    o.answered = true;
                    o.queue.retain(|m| m.0 == CLOSE);
                    self.socket
                        .say_close(&mut o, (code != 1005).then_some(code), "");
                    return Ok(Step::Closed(Closed {
                        code,
                        reason,
                        clean: true,
                        error: None,
                    }));
                }
            }
        }
    }

    fn start(&mut self, kind: u8) -> Result<(), Broken> {
        match (kind, &self.message) {
            (CONTINUATION, None) => broken(1002, "a continuation of no message"),
            (CONTINUATION, Some(_)) => Ok(()),
            (_, Some(_)) => broken(1002, "a new message inside another"),
            (_, None) => {
                self.message = Some((kind == TEXT, Vec::new()));
                Ok(())
            }
        }
    }

    fn whole(&mut self) -> Result<Step, Broken> {
        let Some((text, bytes)) = self.message.take() else {
            return Ok(Step::More);
        };
        if !text {
            return Ok(Step::Message(Message::Binary(bytes)));
        }
        match String::from_utf8(bytes) {
            Ok(s) => Ok(Step::Message(Message::Text(s))),
            Err(_) => broken(1007, "a text message isn't valid UTF-8"),
        }
    }
}

impl Drop for Incoming {
    fn drop(&mut self) {
        // (the writing thread still has a Close to send if it was answered)
        if !lock(&self.socket.out).answered {
            self.socket.end();
        }
    }
}

/// Kind, "last of its message", payload length and size of the frame header
/// at the start of `b`, or None if it isn't all there.
#[allow(clippy::type_complexity)]
fn header(b: &[u8]) -> Result<Option<(u8, bool, u64, usize)>, Broken> {
    let &[first, second, ..] = b else {
        return Ok(None);
    };
    let (kind, last) = (first & 15, first & 0x80 != 0);
    if first & 0x70 != 0 {
        return broken(1002, "reserved bits are set");
    }
    if second & 0x80 != 0 {
        return broken(1002, "the server masked a frame");
    }
    if !matches!(kind, CONTINUATION | TEXT | BINARY | CLOSE | PING | PONG) {
        return broken(1002, format!("unknown kind of frame: {kind}"));
    }
    let short = u64::from(second);
    if kind >= CLOSE && (!last || short > 125) {
        return broken(1002, "a control frame is too long or in pieces");
    }
    let size = match short {
        126 => 2,
        127 => 8,
        _ => return Ok(Some((kind, last, short, 2))),
    };
    let Some(b) = b.get(2..2 + size) else {
        return Ok(None);
    };
    let len = b.iter().fold(0, |n, &b| n << 8 | u64::from(b));
    if len >> 63 != 0 || len < 126 || size == 8 && len <= 0xFFFF {
        return broken(1002, "a length is badly written");
    }
    Ok(Some((kind, last, len, 2 + size)))
}

/// Code and reason of a Close frame.
fn goodbye(payload: &[u8]) -> Result<(u16, String), Broken> {
    let (code, reason) = match payload {
        [] => return Ok((1005, String::new())),
        [_] => return broken(1002, "a Close with half a code"),
        [a, b, reason @ ..] => (u16::from_be_bytes([*a, *b]), reason),
    };
    if !matches!(code, 1000..=1003 | 1007..=1014 | 3000..=4999) {
        return broken(1002, format!("a Close with the code {code}"));
    }
    match std::str::from_utf8(reason) {
        Ok(s) => Ok((code, s.into())),
        Err(_) => broken(1007, "a Close whose reason isn't valid UTF-8"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_and_accept() {
        let hex = |d: &[u8]| -> String { sha1(d).iter().map(|b| format!("{b:02x}")).collect() };
        assert_eq!(hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            hex(&[b'a'; 1_000_000]),
            "34aa973cd4c4daa4f61eeb2bdbad27316534016f"
        );
        for n in 54..=66 {
            assert_ne!(hex(&vec![b'a'; n]), hex(&vec![b'a'; n + 1]));
        }
        // the example of RFC 6455
        assert_eq!(
            accept("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }
}
