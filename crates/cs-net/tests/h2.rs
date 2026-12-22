//! HTTP/2 against scripted servers: many requests on one connection, flow
//! control both ways, connections that go away, and servers that break
//! every rule. Most run without TLS (`Client::h2_cleartext`); one checks
//! the negotiation over TLS.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cs_net::hpack::{Decoder, Encoder};
use cs_net::http::ErrorKind;
use cs_net::stream::Cancel;
use cs_net::{Client, NetError, Request, Response, Url};

const DATA: u8 = 0;
const HEADERS: u8 = 1;
const PRIORITY: u8 = 2;
const RST_STREAM: u8 = 3;
const SETTINGS: u8 = 4;
const PUSH_PROMISE: u8 = 5;
const PING: u8 = 6;
const GOAWAY: u8 = 7;
const WINDOW_UPDATE: u8 = 8;
const CONTINUATION: u8 = 9;

const END_STREAM: u8 = 1;
const ACK: u8 = 1;
const END_HEADERS: u8 = 4;
const PADDED: u8 = 8;

fn frame(kind: u8, flags: u8, id: u32, payload: &[u8]) -> Vec<u8> {
    let mut f = (payload.len() as u32).to_be_bytes()[1..].to_vec();
    f.extend([kind, flags]);
    f.extend(id.to_be_bytes());
    f.extend(payload);
    f
}

fn setting(id: u16, value: u32) -> Vec<u8> {
    let mut p = id.to_be_bytes().to_vec();
    p.extend(value.to_be_bytes());
    p
}

/// A header block that leaves the tables alone.
fn block(headers: &[(&str, &str)]) -> Vec<u8> {
    let mut b = Vec::new();
    for (k, v) in headers {
        b.extend([0, k.len() as u8]);
        b.extend(k.as_bytes());
        b.push(v.len() as u8);
        b.extend(v.as_bytes());
    }
    b
}

fn ok(id: u32) -> Vec<u8> {
    frame(HEADERS, END_HEADERS, id, &block(&[(":status", "200")]))
}

/// The server's end of a connection.
struct Peer<S> {
    s: S,
    dec: Decoder,
}

struct Asked {
    id: u32,
    headers: Vec<(String, String)>,
    /// The request ends with its headers.
    end: bool,
}

impl Asked {
    fn get(&self, name: &str) -> &str {
        let h = self.headers.iter().find(|(k, _)| k == name);
        h.map_or("", |(_, v)| v)
    }
}

impl<S: Read + Write> Peer<S> {
    /// Read the client's preface and answer with `settings`.
    fn new(mut s: S, settings: &[u8]) -> Option<Peer<S>> {
        let mut hello = [0; 24];
        s.read_exact(&mut hello).ok()?;
        assert_eq!(&hello, b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n");
        s.write_all(&frame(SETTINGS, 0, 0, settings)).ok()?;
        let dec = Decoder::default();
        Some(Peer { s, dec })
    }

    fn send(&mut self, f: &[u8]) -> bool {
        self.s.write_all(f).is_ok()
    }

    /// The next frame, whatever it is.
    fn frame(&mut self) -> Option<(u8, u8, u32, Vec<u8>)> {
        let mut h = [0; 9];
        self.s.read_exact(&mut h).ok()?;
        let len = u32::from_be_bytes([0, h[0], h[1], h[2]]);
        let mut p = vec![0; len as usize];
        self.s.read_exact(&mut p).ok()?;
        let id = u32::from_be_bytes([h[5], h[6], h[7], h[8]]);
        Some((h[3], h[4], id, p))
    }

    /// The next frame of kind `want`; others are passed over.
    fn until(&mut self, want: u8) -> Option<(u8, u32, Vec<u8>)> {
        loop {
            let (kind, flags, id, p) = self.frame()?;
            if kind == want {
                return Some((flags, id, p));
            }
        }
    }

    fn request(&mut self) -> Option<Asked> {
        let (flags, id, p) = self.until(HEADERS)?;
        assert_ne!(flags & END_HEADERS, 0);
        Some(Asked {
            id,
            headers: self.dec.decode(&p, 1 << 16).unwrap(),
            end: flags & END_STREAM != 0,
        })
    }

    /// Answer one request. What the client sends after that keeps to our
    /// settings: before, it may not have seen them yet.
    fn warm_up(&mut self) {
        let a = self.request().unwrap();
        self.send(&ok(a.id));
        self.send(&frame(DATA, END_STREAM, a.id, b"warm"));
    }

    /// Read until the client hangs up.
    fn drain(&mut self) {
        while self.frame().is_some() {}
    }
}

/// Run `script(n, socket)` for the n-th connection made to the port.
fn listen(script: impl Fn(usize, TcpStream) + Send + Sync + 'static) -> (Url, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let count = Arc::new(AtomicUsize::new(0));
    let c = count.clone();
    let script = Arc::new(script);
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let n = c.fetch_add(1, SeqCst);
            let script = script.clone();
            s.set_nodelay(true).unwrap();
            std::thread::spawn(move || script(n, s));
        }
    });
    let url = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    (url, count)
}

fn client() -> Client {
    let mut c = Client::new();
    c.h2_cleartext = true;
    c.timeout = Duration::from_secs(5);
    c
}

fn post(url: &Url, body: Vec<u8>) -> Request {
    let mut r = Request::get(url.clone());
    r.method = "POST".into();
    r.body = body;
    r
}

fn get(c: &Client, url: &Url) -> Result<Response, NetError> {
    c.fetch(Request::get(url.clone()))
}

#[test]
fn requests_share_one_connection() {
    const N: usize = 30;
    let (url, conns) = listen(|_, s| {
        let mut p = Peer::new(s, &[]).unwrap();
        // nothing is answered before everything was asked, and then the
        // last one first, one byte of each at a time
        let all: Vec<Asked> = (0..N).map(|_| p.request().unwrap()).collect();
        for a in all.iter().rev() {
            assert!(a.end);
            assert_eq!(a.get(":method"), "GET");
            assert!(a.get("user-agent").contains("cellsurf"));
            assert_eq!(a.get("connection"), "");
            p.send(&ok(a.id));
        }
        let mut i = 0;
        let mut left = N;
        while left > 0 {
            for a in all.iter().rev() {
                let path = a.get(":path").as_bytes();
                if i < path.len() {
                    let last = i + 1 == path.len();
                    p.send(&frame(DATA, last as u8, a.id, &path[i..=i]));
                    left -= last as usize;
                }
            }
            i += 1;
        }
        p.drain();
    });
    let c = client();
    std::thread::scope(|t| {
        for i in 0..N {
            let (c, u) = (&c, url.join(&format!("/item/{i}")).unwrap());
            t.spawn(move || {
                let r = get(c, &u).unwrap();
                assert_eq!((r.status, r.text()), (200, format!("/item/{i}")));
            });
        }
    });
    assert_eq!(conns.load(SeqCst), 1);
}

#[test]
fn at_most_as_many_streams_as_the_server_allows() {
    let (url, _) = listen(|_, s| {
        let mut p = Peer::new(s, &setting(3, 2)).unwrap();
        p.warm_up();
        for _ in 0..5 {
            let (a, b) = (p.request().unwrap(), p.request().unwrap());
            p.s.set_read_timeout(Some(Duration::from_millis(30)))
                .unwrap();
            assert!(p.frame().is_none(), "a third stream");
            p.s.set_read_timeout(None).unwrap();
            let mut both = Vec::new();
            for a in [a, b] {
                both.extend(ok(a.id));
                both.extend(frame(DATA, END_STREAM, a.id, b"x"));
            }
            p.send(&both);
        }
        p.drain();
    });
    let c = client();
    get(&c, &url).unwrap();
    std::thread::scope(|t| {
        for i in 0..10 {
            let (c, u) = (&c, url.join(&format!("/{i}")).unwrap());
            t.spawn(move || assert_eq!(get(c, &u).unwrap().body, b"x"));
        }
    });
}

#[test]
fn uploads_keep_to_the_windows() {
    let (url, _) = listen(|_, s| {
        let mut p = Peer::new(s, &setting(4, 1000)).unwrap();
        p.warm_up();
        let a = p.request().unwrap();
        assert_eq!(a.get("content-length"), "200000");
        assert!(!a.end);
        let (mut stream, mut conn) = (1000i64, 65_535i64);
        let mut body = Vec::new();
        loop {
            let (flags, id, data) = p.until(DATA).unwrap();
            assert_eq!(id, a.id);
            stream -= data.len() as i64;
            conn -= data.len() as i64;
            assert!(stream >= 0 && conn >= 0, "window exceeded");
            body.extend(data);
            if flags & END_STREAM != 0 {
                break;
            }
            for (id, n) in [(a.id, 1500u32), (0, 1400)] {
                p.send(&frame(WINDOW_UPDATE, 0, id, &n.to_be_bytes()));
            }
            stream += 1500;
            conn += 1400;
        }
        let same = body.iter().enumerate().all(|(i, b)| *b == i as u8);
        p.send(&ok(a.id));
        let text = format!("{} {same}", body.len());
        p.send(&frame(DATA, END_STREAM, a.id, text.as_bytes()));
        p.drain();
    });
    let body = (0..200_000).map(|i| i as u8).collect();
    let c = client();
    get(&c, &url).unwrap();
    let r = c.fetch(post(&url, body)).unwrap();
    assert_eq!(r.text(), "200000 true");
}

#[test]
fn downloads_larger_than_the_window() {
    const SIZE: usize = 40 << 20;
    let (url, _) = listen(|_, s| {
        let mut p = Peer::new(s, &[]).unwrap();
        // the client opens its windows before it asks
        let (mut stream, mut conn) = (0u64, 65_535u64);
        let a = loop {
            let (kind, _, id, d) = p.frame().unwrap();
            match kind {
                SETTINGS => {
                    let four = d.chunks(6).find(|s| s[1] == 4);
                    if let Some(s) = four {
                        stream = u32::from_be_bytes(s[2..].try_into().unwrap()) as u64;
                    }
                }
                WINDOW_UPDATE => conn += u32::from_be_bytes(d.try_into().unwrap()) as u64,
                _ => break id,
            }
        };
        p.send(&ok(a));
        let chunk = [7; 16_384];
        let mut left = SIZE;
        while left > 0 {
            while stream < 16_384 || conn < 16_384 {
                let (_, id, d) = p.until(WINDOW_UPDATE).unwrap();
                let n = u32::from_be_bytes(d.try_into().unwrap()) as u64;
                *(if id == 0 { &mut conn } else { &mut stream }) += n;
            }
            left -= chunk.len();
            stream -= 16_384;
            conn -= 16_384;
            p.send(&frame(DATA, (left == 0) as u8, a, &chunk));
        }
        p.drain();
    });
    let r = get(&client(), &url).unwrap();
    assert_eq!(r.body.len(), SIZE);
    assert!(r.body.iter().all(|b| *b == 7));
}

/// Everything unusual that is allowed, in one response.
#[test]
fn unusual_but_valid_responses() {
    let (url, _) = listen(|_, s| {
        let mut p = Peer::new(s, &[]).unwrap();
        let id = p.request().unwrap().id;
        p.send(&frame(0xEE, 0xFF, 0, b"an extension's frame"));
        p.send(&frame(PRIORITY, 0, id, &[0; 5]));
        p.send(&frame(PING, 0, 0, b"12345678"));
        let (flags, _, d) = p.until(PING).unwrap();
        assert_eq!((flags, &d[..]), (ACK, &b"12345678"[..]));
        let early = block(&[(":status", "103"), ("link", "</a.css>")]);
        p.send(&frame(HEADERS, END_HEADERS, id, &early));
        // headers in three pieces, the first padded and prioritized, with
        // a new entry for the table and a Huffman-coded value
        let mut b = Vec::new();
        let mut e = Encoder::default();
        for (k, v) in [
            (":status", "200"),
            ("content-type", "text/plain; charset=utf-8"),
            ("set-cookie", "a=1"),
            ("set-cookie", "b=2"),
            ("content-length", "8"),
        ] {
            e.encode(k, v, &mut b);
        }
        let mut first = vec![3, 0, 0, 0, 0, 9];
        first.extend(&b[..5]);
        first.extend([0; 3]);
        p.send(&frame(HEADERS, PADDED | 0x20, id, &first));
        p.send(&frame(CONTINUATION, 0, id, &b[5..6]));
        p.send(&frame(CONTINUATION, END_HEADERS, id, &b[6..]));
        p.send(&frame(DATA, 0, id, b""));
        p.send(&frame(DATA, PADDED, id, b"\x02body\0\0"));
        p.send(&frame(DATA, 0, id, b"body"));
        let trailers = block(&[("x-checksum", "1")]);
        p.send(&frame(HEADERS, END_HEADERS | END_STREAM, id, &trailers));
        p.send(&frame(RST_STREAM, 0, id, &[0; 4]));
        // the cookies come back, and the tables still agree
        let a = p.request().unwrap();
        assert_eq!(a.get("cookie"), "a=1; b=2");
        assert_eq!(a.get(":method"), "HEAD");
        let mut b = Vec::new();
        for (k, v) in [(":status", "204"), ("set-cookie", "b=2")] {
            e.encode(k, v, &mut b);
        }
        b.extend(block(&[("content-length", "99")]));
        p.send(&frame(HEADERS, END_HEADERS | END_STREAM, a.id, &b));
        p.drain();
    });
    let c = client();
    let r = get(&c, &url).unwrap();
    assert_eq!(
        (r.text().as_str(), r.mime().as_str()),
        ("bodybody", "text/plain")
    );
    let mut head = Request::get(url);
    head.method = "HEAD".into();
    let r = c.fetch(head).unwrap();
    assert_eq!((r.status, r.headers.get("set-cookie")), (204, Some("b=2")));
}

/// A connection the server closes politely: what it didn't get to is sent
/// again on a new one, whatever the method.
#[test]
fn requests_a_closing_server_ignored_are_repeated() {
    let (url, conns) = listen(|n, s| {
        let mut p = Peer::new(s, &[]).unwrap();
        let a = p.request().unwrap();
        match n {
            0 => p.send(&frame(GOAWAY, 0, 0, &[0; 8])),
            1 => p.send(&frame(RST_STREAM, 0, a.id, &7u32.to_be_bytes())),
            _ => p.send(&ok(a.id)) && p.send(&frame(DATA, END_STREAM, a.id, b"third")),
        };
        if n == 1 {
            // refused, but the connection goes on
            let a = p.request().unwrap();
            p.send(&ok(a.id));
            p.send(&frame(DATA, END_STREAM, a.id, b"second"));
        }
        p.drain();
    });
    let c = client();
    assert_eq!(c.fetch(post(&url, b"x".to_vec())).unwrap().body, b"second");
    assert_eq!(conns.load(SeqCst), 2);
}

/// A connection that breaks with a request on it: only a request that
/// changes nothing goes out again.
#[test]
fn broken_connections() {
    let (url, conns) = listen(|_, s| {
        let mut p = Peer::new(s, &[]).unwrap();
        let a = p.request().unwrap();
        p.send(&ok(a.id));
        p.send(&frame(DATA, END_STREAM, a.id, b"ok"));
        p.request(); // and hang up
    });
    let c = client();
    assert_eq!(get(&c, &url).unwrap().body, b"ok");
    assert_eq!(get(&c, &url).unwrap().body, b"ok"); // lost, repeated
    assert_eq!(conns.load(SeqCst), 2);
    let e = c.fetch(post(&url, b"pay".to_vec())).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Io, "{e}");
    assert_eq!(conns.load(SeqCst), 2, "a POST was repeated");
}

/// A connection that went silent while it was idle is noticed long before
/// the timeout.
#[test]
fn dead_connections_are_replaced() {
    let (url, conns) = listen(|n, s| {
        let mut p = Peer::new(s, &[]).unwrap();
        let a = p.request().unwrap();
        p.send(&ok(a.id));
        p.send(&frame(DATA, END_STREAM, a.id, b"ok"));
        if n == 0 {
            std::thread::sleep(Duration::from_secs(20));
        }
        p.drain();
    });
    let mut c = client();
    c.timeout = Duration::from_secs(3);
    get(&c, &url).unwrap();
    std::thread::sleep(Duration::from_millis(700));
    let start = Instant::now();
    assert_eq!(get(&c, &url).unwrap().body, b"ok");
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(conns.load(SeqCst), 2);
}

#[test]
fn servers_that_want_http1_get_it() {
    let (url, _) = listen(|n, mut s| {
        if n == 0 {
            let mut p = Peer::new(s, &[]).unwrap();
            let a = p.request().unwrap();
            p.send(&frame(RST_STREAM, 0, a.id, &13u32.to_be_bytes()));
            return p.drain();
        }
        let mut b = [0; 2000];
        while let Ok(n @ 1..) = s.read(&mut b) {
            assert!(b[..n].starts_with(b"GET / HTTP/1.1\r\n"));
            let r = b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nold";
            s.write_all(r).unwrap();
        }
    });
    let c = client();
    for _ in 0..3 {
        assert_eq!(get(&c, &url).unwrap().body, b"old");
    }
}

/// What a hostile server may send after a request came in on stream 1.
fn attacks() -> Vec<(&'static str, Vec<u8>)> {
    let headers = |h: &[(&str, &str)]| frame(HEADERS, END_HEADERS, 1, &block(h));
    let join = |parts: &[Vec<u8>]| parts.concat();
    let whole = |h: &[(&str, &str)]| join(&[headers(h), frame(DATA, END_STREAM, 1, b"body")]);
    let mut bomb = Vec::new();
    Encoder::default().encode("x", &"\u{1}".repeat(4000), &mut bomb);
    bomb.extend([0xBE; 10_000]);
    vec![
        ("not HTTP/2", b"HTTP/1.1 400 Bad Request\r\n\r\n".to_vec()),
        ("a huge frame", vec![0xFF, 0xFF, 0xFF, DATA, 0, 0, 0, 0, 1]),
        ("data first", frame(DATA, END_STREAM, 1, b"x")),
        (
            "an unopened stream",
            frame(HEADERS, END_HEADERS, 3, &[0x88]),
        ),
        ("a server's stream", frame(HEADERS, END_HEADERS, 2, &[0x88])),
        (
            "a push",
            frame(PUSH_PROMISE, END_HEADERS, 1, &[0, 0, 0, 2, 0x82]),
        ),
        ("stream 0", frame(DATA, 0, 0, b"x")),
        ("settings on a stream", frame(SETTINGS, 0, 1, b"")),
        ("short settings", frame(SETTINGS, 0, 0, b"12345")),
        (
            "a window of 4 GB",
            frame(SETTINGS, 0, 0, &setting(4, u32::MAX)),
        ),
        ("a frame size of 0", frame(SETTINGS, 0, 0, &setting(5, 0))),
        ("a short ping", frame(PING, 0, 0, b"1")),
        ("a short GOAWAY", frame(GOAWAY, 0, 0, b"1")),
        ("a short reset", frame(RST_STREAM, 0, 1, b"1")),
        ("no window", frame(WINDOW_UPDATE, 0, 1, &[0; 4])),
        (
            "a full window",
            frame(WINDOW_UPDATE, 0, 0, &[0x7F, 0xFF, 0xFF, 0xFF]),
        ),
        (
            "a lone CONTINUATION",
            frame(CONTINUATION, END_HEADERS, 1, &[0x88]),
        ),
        (
            "an interrupted block",
            join(&[frame(HEADERS, 0, 1, &[0x88]), frame(PING, 0, 0, &[0; 8])]),
        ),
        (
            "bad padding",
            join(&[ok(1), frame(DATA, PADDED, 1, &[200, 1, 2])]),
        ),
        (
            "a bad index",
            frame(HEADERS, END_HEADERS, 1, &[0xFF, 0x80, 0x01]),
        ),
        ("a header bomb", frame(HEADERS, END_HEADERS, 1, &bomb)),
        ("no status", whole(&[("a", "b")])),
        ("a bad status", whole(&[(":status", "2000")])),
        (
            "two statuses",
            whole(&[(":status", "200"), (":status", "200")]),
        ),
        ("a late status", whole(&[("a", "b"), (":status", "200")])),
        ("status 101", whole(&[(":status", "101")])),
        (
            "an upper-case name",
            whole(&[(":status", "200"), ("X-A", "b")]),
        ),
        (
            "a line break",
            whole(&[(":status", "200"), ("a", "b\r\nset-cookie: c")]),
        ),
        (
            "a hop header",
            whole(&[(":status", "200"), ("transfer-encoding", "chunked")]),
        ),
        (
            "a false length",
            whole(&[(":status", "200"), ("content-length", "5")]),
        ),
        (
            "trailers without an end",
            join(&[ok(1), headers(&[("a", "b")])]),
        ),
        ("a cut-off body", join(&[ok(1), frame(DATA, 0, 1, b"half")])),
        (
            "too much data",
            join(&[ok(1), frame(DATA, 0, 1, &[0; 16_384]).repeat(1100)]),
        ),
        (
            "endless interim responses",
            headers(&[(":status", "103")]).repeat(100),
        ),
        (
            "an endless header block",
            join(&[
                frame(HEADERS, 0, 1, &[0x88]),
                frame(CONTINUATION, 0, 1, b"").repeat(100_000),
            ]),
        ),
        (
            "a huge header block",
            join(&[
                frame(HEADERS, 0, 1, &[0x88]),
                frame(CONTINUATION, 0, 1, &[0; 16_384]).repeat(20),
            ]),
        ),
        ("a ping flood", frame(PING, 0, 0, &[0; 8]).repeat(200_000)),
        (
            "a settings flood",
            frame(SETTINGS, 0, 0, &[]).repeat(200_000),
        ),
        (
            "a priority flood",
            frame(PRIORITY, 0, 1, &[0; 5]).repeat(200_000),
        ),
        (
            "an empty data flood",
            join(&[ok(1), frame(DATA, 0, 1, b"").repeat(200_000)]),
        ),
    ]
}

static ATTACK: AtomicUsize = AtomicUsize::new(0);

#[test]
fn hostile_servers_get_an_error() {
    let all = Arc::new(attacks());
    let script = all.clone();
    let (url, _) = listen(move |_, s| {
        let (name, bytes) = &script[ATTACK.load(SeqCst)];
        if *name == "not HTTP/2" {
            let _ = (&s).write_all(bytes);
            return;
        }
        let mut reader = s.try_clone().unwrap();
        let Some(mut p) = Peer::new(s, &[]) else {
            return;
        };
        if p.request().is_none() {
            return;
        }
        // read along, so that nothing depends on full buffers
        std::thread::spawn(move || std::io::copy(&mut reader, &mut std::io::sink()));
        p.send(bytes);
        let _ = p.s.shutdown(std::net::Shutdown::Write);
        std::thread::sleep(Duration::from_millis(500));
    });
    for (i, (name, _)) in all.iter().enumerate() {
        ATTACK.store(i, SeqCst);
        let mut c = client();
        c.max_body = 8 << 20;
        let start = Instant::now();
        let r = get(&c, &url);
        let e = r.map(|r| r.status).expect_err(name);
        assert!(!e.message.contains("internal"), "{name}: {e}");
        assert!(start.elapsed() < Duration::from_secs(3), "{name}: slow");
    }
}

/// One request's failure is its own: others on the connection go on.
#[test]
fn a_bad_response_spares_the_connection() {
    let (url, conns) = listen(|_, s| {
        let mut p = Peer::new(s, &[]).unwrap();
        while let Some(a) = p.request() {
            if a.get(":path") == "/bad" {
                p.send(&ok(a.id));
                p.send(&frame(DATA, 0, a.id, &[0; 5000]));
                let (_, id, _) = p.until(RST_STREAM).unwrap();
                assert_eq!(id, a.id);
                // it didn't know yet: ignored
                p.send(&frame(DATA, END_STREAM, a.id, &[0; 5000]));
            } else {
                p.send(&ok(a.id));
                p.send(&frame(DATA, END_STREAM, a.id, b"good"));
            }
        }
    });
    let mut c = client();
    c.max_body = 4000;
    for _ in 0..3 {
        let e = get(&c, &url.join("/bad").unwrap()).unwrap_err();
        assert_eq!(e.kind, ErrorKind::TooLarge);
        assert_eq!(get(&c, &url).unwrap().body, b"good");
    }
    assert_eq!(conns.load(SeqCst), 1);
}

static MUTANT: std::sync::Mutex<Vec<u8>> = std::sync::Mutex::new(Vec::new());

/// Seeded damage to a server's side of a conversation: a response or an
/// error, never a panic or a hang. `HTTP_ROUNDS=n` for more rounds.
#[test]
fn mutated_conversations_never_panic() {
    let rounds: usize = std::env::var("HTTP_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    let (url, _) = listen(|_, mut s| {
        let bytes = MUTANT.lock().unwrap().clone();
        let mut b = [0; 4096];
        let _ = s.read(&mut b);
        let _ = s.write_all(&bytes);
        let _ = s.shutdown(std::net::Shutdown::Write);
        while matches!(s.read(&mut b), Ok(1..)) {}
    });
    let mut table = Vec::new();
    let mut e = Encoder::default();
    for (k, v) in [
        (":status", "200"),
        ("etag", "\"abc\""),
        ("x-long", "aaaaaaaa"),
    ] {
        e.encode(k, v, &mut table);
    }
    let seed: Vec<u8> = [
        frame(
            SETTINGS,
            0,
            0,
            &[setting(3, 100), setting(4, 65_536)].concat(),
        ),
        frame(WINDOW_UPDATE, 0, 0, &[0, 1, 0, 0]),
        frame(SETTINGS, ACK, 0, &[]),
        frame(
            HEADERS,
            END_HEADERS,
            1,
            &block(&[(":status", "103"), ("a", "b")]),
        ),
        frame(HEADERS, 0, 1, &table[..4]),
        frame(CONTINUATION, END_HEADERS, 1, &table[4..]),
        frame(DATA, PADDED, 1, b"\x02body\0\0"),
        frame(PING, 0, 0, &[1; 8]),
        frame(DATA, 0, 1, b"more"),
        frame(HEADERS, END_HEADERS | END_STREAM, 1, &block(&[("t", "1")])),
        frame(GOAWAY, 0, 0, &[0, 0, 0, 1, 0, 0, 0, 0]),
    ]
    .concat();
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    let mut next = |n: usize| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x % n.max(1) as u64) as usize
    };
    for round in 0..=rounds {
        let mut d = seed.clone();
        for _ in 0..if round == 0 { 0 } else { 1 + next(3) } {
            let i = next(d.len());
            match next(5) {
                0 => d[i] ^= 1 << next(8),
                1 => d[i] = [0, 1, 2, 0x7F, 0x80, 0xFF][next(6)],
                2 => d.truncate(i.max(1)),
                3 => {
                    d.drain(i..(i + 1 + next(9)).min(d.len()));
                    d.push(0);
                }
                _ => {
                    let run = d[i..(i + 1 + next(40)).min(d.len())].to_vec();
                    d.splice(i..i, run);
                }
            }
        }
        *MUTANT.lock().unwrap() = d.clone();
        let mut c = client();
        c.timeout = Duration::from_secs(2);
        let start = Instant::now();
        let r = get(&c, &url);
        assert!(start.elapsed() < Duration::from_secs(3), "slow: {d:?}");
        match r {
            Ok(r) if round == 0 => assert_eq!(r.body, b"bodymore"),
            Err(e) if round == 0 => panic!("{e}"),
            Err(e) if e.message.contains("internal") => panic!("{e}: {d:?}"),
            _ => {}
        }
    }
}

/// Over TLS the server chooses: HTTP/2 if it can, HTTP/1.1 otherwise.
#[test]
fn negotiation_over_tls() {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    let dir = std::env::temp_dir().join(format!("cs-net-h2-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let made = std::process::Command::new("openssl")
        .args("req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes".split(' '))
        .args("-days 2 -subj /CN=localhost -keyout key.pem -out cert.pem".split(' '))
        .args(["-addext", "subjectAltName=DNS:localhost"])
        .args(["-addext", "basicConstraints=critical,CA:FALSE"])
        .current_dir(&dir)
        .output();
    if !made.is_ok_and(|o| o.status.success()) {
        eprintln!("skipped: no openssl");
        return;
    }
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap();
    let cert = cs_net::tls::pem_certificates(&read("cert.pem")).remove(0);
    let key: String = read("key.pem")
        .lines()
        .filter(|l| !l.starts_with('-'))
        .collect();
    let key = cs_codec::base64::decode(key.as_bytes()).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let cert = CertificateDer::from(cert);

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.clone()).unwrap();
    let mut ours = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    ours.alpn_protocols = cs_net::tls::client_config().alpn_protocols.clone();
    let ours = Arc::new(ours);

    for (offers, want) in [
        (&[b"h2".to_vec(), b"http/1.1".to_vec()][..], "two"),
        (&[b"http/1.1".to_vec()][..], "one"),
        (&[][..], "one"),
    ] {
        let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(key.clone()));
        let mut theirs = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.clone()], key)
            .unwrap();
        theirs.alpn_protocols = offers.to_vec();
        let theirs = Arc::new(theirs);
        let (url, conns) = listen(move |_, mut s| {
            let mut c = rustls::ServerConnection::new(theirs.clone()).unwrap();
            while c.is_handshaking() {
                if c.complete_io(&mut s).is_err() {
                    return;
                }
            }
            let h2 = c.alpn_protocol() == Some(b"h2");
            let mut s = rustls::StreamOwned::new(c, s);
            if !h2 {
                let mut b = [0; 4096];
                while matches!(s.read(&mut b), Ok(1..)) {
                    let r = b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\none";
                    s.write_all(r).unwrap();
                }
                return;
            }
            let mut p = Peer::new(s, &[]).unwrap();
            while let Some(a) = p.request() {
                assert_eq!(a.get(":scheme"), "https");
                assert_eq!(a.get("accept-encoding"), "gzip, deflate, br, zstd");
                p.send(&ok(a.id));
                p.send(&frame(DATA, END_STREAM, a.id, b"two"));
            }
        });
        let url = Url::parse(&format!("https://localhost:{}/", url.port.unwrap())).unwrap();
        let mut c = Client::new();
        c.tls = Some(ours.clone());
        // all at once: they wait to learn what the server speaks
        std::thread::scope(|t| {
            for _ in 0..12 {
                t.spawn(|| assert_eq!(get(&c, &url).unwrap().text(), want));
            }
        });
        let n = conns.load(SeqCst);
        assert!(if want == "two" { n == 1 } else { n <= 6 }, "{want}: {n}");
    }
}

/// Bodies read as they arrive: a piece is there before the next is sent, a
/// reader that stops holds only its own server stream back, and cancelling
/// resets the stream but keeps the connection.
#[test]
fn streamed_bodies() {
    const WINDOW: usize = 4 << 20;
    let (tell, told) = std::sync::mpsc::channel();
    let tell = std::sync::Mutex::new(tell);
    let (url, conns) = listen(move |_, s| {
        let mut p = Peer::new(s, &[]).unwrap();
        // two pieces, the second only once the client has the first
        let a = p.request().unwrap();
        p.send(&ok(a.id));
        p.send(&frame(DATA, 0, a.id, b"one"));
        let b = p.request().unwrap();
        p.send(&frame(DATA, END_STREAM, a.id, b"two"));
        // as much as the window of one stream allows
        p.send(&ok(b.id));
        for _ in 0..WINDOW / 16384 {
            p.send(&frame(DATA, 0, b.id, &[7; 16384]));
        }
        // another request gets through meanwhile
        p.warm_up();
        let mut opened = false;
        loop {
            match p.frame() {
                Some((WINDOW_UPDATE, _, id, _)) if id == b.id => opened = true,
                Some((RST_STREAM, _, id, _)) if id == b.id => break,
                Some(_) => {}
                None => panic!("the connection ended"),
            }
        }
        tell.lock().unwrap().send(opened).unwrap();
        p.warm_up();
        p.drain();
    });
    let c = Arc::new(client());
    let request = |path: &str| Request::get(url.join(path).unwrap());
    let never = Cancel::default();
    let (head, mut a) = c.open(&request("/a"), &never).unwrap();
    assert_eq!(head.status, 200);
    assert_eq!(a.read().unwrap().unwrap(), b"one");
    let cancel = Cancel::default();
    let (_, mut b) = c.open(&request("/b"), &cancel).unwrap();
    assert_eq!(a.read().unwrap().unwrap(), b"two");
    assert!(a.read().unwrap().is_none());
    // `b` isn't read, and holds nobody up
    assert_eq!(get(&c, &url.join("/c").unwrap()).unwrap().body, b"warm");
    let mut n = 0;
    while n < WINDOW {
        n += b.read().unwrap().unwrap().len();
    }
    // the server sends no more: the read ends when it is cancelled
    std::thread::scope(|t| {
        t.spawn(|| {
            std::thread::sleep(Duration::from_millis(50));
            cancel.cancel();
        });
        assert!(b.read().is_err());
    });
    assert!(told.recv_timeout(Duration::from_secs(5)).unwrap());
    assert_eq!(get(&c, &url.join("/d").unwrap()).unwrap().body, b"warm");
    assert_eq!(conns.load(SeqCst), 1);
}
