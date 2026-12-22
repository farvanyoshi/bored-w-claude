//! The HTTP cache, content codings and HTTP/1.1 connection handling,
//! against local servers that count what they are asked.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cs_net::{CacheMode, Client, Request, Url};

/// What a server was asked: the request line and headers, in lower case.
type Log = Arc<Mutex<Vec<String>>>;

struct Server {
    url: Url,
    log: Log,
}

impl Server {
    /// `answer(path, request, n)` gives the header lines and body of the
    /// response to the n-th request; the status is 200 unless the first
    /// line says otherwise (`HTTP/1.1 …`).
    fn new(
        answer: impl Fn(&str, &str, usize) -> (String, Vec<u8>) + Send + Sync + 'static,
    ) -> Server {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let log = Log::default();
        let (log2, answer) = (log.clone(), Arc::new(answer));
        std::thread::spawn(move || {
            for mut s in l.incoming().flatten() {
                let (log, answer) = (log2.clone(), answer.clone());
                std::thread::spawn(move || {
                    let mut r = BufReader::new(s.try_clone().unwrap());
                    loop {
                        let mut head = String::new();
                        while !head.ends_with("\r\n\r\n") {
                            if r.read_line(&mut head).unwrap_or(0) == 0 {
                                return;
                            }
                        }
                        let head = head.to_ascii_lowercase();
                        let len = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length: "))
                            .map_or(0, |n| n.parse().unwrap());
                        r.read_exact(&mut vec![0; len]).unwrap();
                        let n = {
                            let mut log = log.lock().unwrap();
                            log.push(head.clone());
                            log.len()
                        };
                        let path = head.split(' ').nth(1).unwrap();
                        let (h, body) = answer(path, &head, n);
                        let mut out = String::new();
                        if !h.starts_with("HTTP/") {
                            out.push_str("HTTP/1.1 200 OK\r\n");
                        }
                        out.push_str(&h);
                        out.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
                        s.write_all(out.as_bytes()).unwrap();
                        s.write_all(&body).unwrap();
                    }
                });
            }
        });
        let url = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
        Server { url, log }
    }

    fn get(&self, path: &str) -> Request {
        Request::get(self.url.join(path).unwrap())
    }

    fn asked(&self) -> usize {
        self.log.lock().unwrap().len()
    }

    fn last(&self) -> String {
        self.log.lock().unwrap().last().unwrap().clone()
    }
}

/// Each response's body is its number.
fn numbered(headers: &'static str) -> Server {
    Server::new(move |_, _, n| (headers.into(), n.to_string().into_bytes()))
}

fn text(c: &Client, r: Request) -> String {
    c.fetch(r).unwrap().text()
}

fn with(mut r: Request, mode: CacheMode) -> Request {
    r.cache = mode;
    r
}

#[test]
fn fresh_responses_are_reused() {
    let s = numbered("Cache-Control: max-age=60\r\nSet-Cookie: a=1\r\nX-A: b\r\n");
    let c = Client::new();
    assert_eq!(text(&c, s.get("/")), "1");
    let again = c.fetch(s.get("/#part")).unwrap();
    assert_eq!((again.status, again.body), (200, b"1".to_vec()));
    assert_eq!(again.url.fragment.as_deref(), Some("part"));
    assert_eq!(again.headers.get("x-a"), Some("b"));
    assert_eq!(s.asked(), 1);
    assert_eq!(text(&c, s.get("/?other")), "2");

    // each mode of Fetch's `Request.cache`
    use CacheMode::*;
    let get = |m| text(&c, with(s.get("/"), m));
    assert_eq!(get(NoStore), "3");
    assert_eq!(get(ForceCache), "1");
    assert_eq!(get(OnlyIfCached), "1");
    assert_eq!(get(NoCache), "4");
    assert!(s.last().contains("cache-control: max-age=0\r\n"));
    assert_eq!(get(Default), "4");
    assert_eq!(get(Reload), "5");
    assert!(s.last().contains("cache-control: no-cache\r\n"));
    assert_eq!(get(Default), "5");
    let missing = with(s.get("/missing"), OnlyIfCached);
    assert!(c.fetch(missing).is_err());
    assert_eq!(s.asked(), 5);

    // requests with headers of their own on the matter
    for (k, v, want) in [
        ("Cache-Control", "no-store", "6"),
        ("Range", "bytes=0-1", "7"),
        ("If-None-Match", "\"x\"", "8"),
        ("Authorization", "Basic x", "9"),
        ("Pragma", "no-cache", "10"),
        ("X-Other", "y", "10"), // stored by the one before
    ] {
        let mut r = s.get("/");
        r.headers.set(k, v);
        assert_eq!(text(&c, r), want, "{k}");
    }
}

#[test]
fn stale_responses_are_revalidated() {
    let s = Server::new(|path, head, n| {
        let (tag, condition) = match path {
            "/tag" => ("ETag: \"v1\"\r\n", "if-none-match: \"v1\"\r\n"),
            _ => (
                "Last-Modified: Mon, 13 Nov 2023 22:13:20 GMT\r\nCache-Control: no-cache\r\n",
                "if-modified-since: mon, 13 nov 2023 22:13:20 gmt\r\n",
            ),
        };
        if n < 6 && head.contains(condition) {
            let h = format!("HTTP/1.1 304 Not Modified\r\n{tag}X-Count: {n}\r\n");
            return (h, Vec::new());
        }
        let h = format!("{tag}X-Count: {n}\r\nContent-Encoding: gzip\r\n");
        (h, cs_codec::gzip::compress(n.to_string().as_bytes(), 6))
    });
    let c = Client::new();
    let get = |p: &str| {
        let r = c.fetch(s.get(p)).unwrap();
        let count = r.headers.get("x-count").unwrap().to_string();
        (r.status, r.text(), count)
    };
    let is = |body: &str, count: &str| (200, body.to_string(), count.to_string());
    assert_eq!(get("/tag"), is("1", "1"));
    assert_eq!(get("/tag"), is("1", "2")); // the stored body, new headers
    assert_eq!(get("/date"), is("3", "3"));
    assert_eq!(get("/date"), is("3", "4"));
    assert_eq!(get("/tag"), is("1", "5"));
    assert_eq!(get("/tag"), is("6", "6")); // it changed
    assert_eq!(get("/date"), is("7", "7"));
}

#[test]
fn responses_vary() {
    let s = numbered("Cache-Control: max-age=60\r\nVary: Accept, X-Mode\r\n");
    let c = Client::new();
    let get = |mode: Option<&str>| {
        let mut r = s.get("/");
        if let Some(m) = mode {
            r.headers.set("X-Mode", m);
        }
        text(&c, r)
    };
    assert_eq!(get(None), "1");
    assert_eq!(get(None), "1");
    assert_eq!(get(Some("a")), "2");
    assert_eq!(get(Some("a")), "2");
    assert_eq!(get(Some("b")), "3");
    assert_eq!(get(None), "4");
}

/// What one site loaded can't be noticed by another, and what was loaded
/// with cookies isn't given to a request without them.
#[test]
fn sites_and_credentials_are_kept_apart() {
    let s = numbered("Cache-Control: max-age=60\r\n");
    let c = Client::new();
    let get = |site: Option<&str>, cookies: bool| {
        let mut r = s.get("/lib.js");
        r.partition = site.map(str::to_string);
        r.with_cookies = cookies;
        text(&c, r)
    };
    let own = s.url.origin();
    assert_eq!(get(Some("https://a.example"), true), "1");
    assert_eq!(get(Some("https://b.example"), true), "2");
    assert_eq!(get(Some("https://a.example"), false), "3");
    assert_eq!(get(None, true), "4");
    assert_eq!(get(Some(&own), true), "4");
    assert_eq!(get(Some("https://a.example"), true), "1");
}

#[test]
fn what_is_not_stored() {
    let s = Server::new(|path, head, n| {
        let h = match path {
            "/no-store" => "Cache-Control: no-store, max-age=60\r\n",
            "/plain" => "",
            "/error" => "HTTP/1.1 500 Oops\r\nCache-Control: max-age=60\r\n",
            "/moved" => "HTTP/1.1 301 Moved\r\nLocation: /end\r\n",
            _ if head.starts_with("post") => "HTTP/1.1 201 Created\r\nETag: \"p\"\r\n",
            _ => "Cache-Control: max-age=60\r\n",
        };
        (h.into(), n.to_string().into_bytes())
    });
    let c = Client::new();
    for p in ["/no-store", "/plain", "/error"] {
        let first = text(&c, s.get(p));
        assert_ne!(text(&c, s.get(p)), first, "{p}");
    }
    // a redirect's target is cached under its own address
    let n = s.asked();
    assert_eq!(text(&c, s.get("/moved")), (n + 2).to_string());
    assert_eq!(text(&c, s.get("/end")), (n + 2).to_string());
    // sending something to an address forgets what it showed
    let mut post = s.get("/end");
    post.method = "POST".into();
    post.body = b"x".to_vec();
    c.fetch(post).unwrap();
    assert_eq!(text(&c, s.get("/end")), (n + 4).to_string());
}

fn hex(s: &str) -> Vec<u8> {
    let byte = |i| u8::from_str_radix(&s[i..i + 2], 16).unwrap();
    (0..s.len()).step_by(2).map(byte).collect()
}

/// `compressed body! ` 20 times, by Node's zlib.
const BR: &str = "1b5301f88d54b5bf06196b7b13212948279325082ec4937747f701";
const ZSTD: &str = "28b52ffd605400c5000088636f6d7072657373656420626f64792120010081489d4b";

#[test]
fn content_codings() {
    let s = Server::new(|path, head, _| {
        let gz = |d: &[u8]| cs_codec::gzip::compress(d, 6);
        assert!(head.contains("accept-encoding: gzip, deflate, br, zstd\r\n"));
        let (coding, body) = match path {
            "/br" => ("br", hex(BR)),
            "/zstd" => ("ZSTD", hex(ZSTD)),
            "/both" => ("br, x-gzip", gz(&hex(BR))),
            "/cut" => ("zstd", hex(&ZSTD[..60])),
            "/bomb" => ("gzip, gzip", gz(&gz(&vec![0; 3 << 20]))),
            "/many" => ("gzip, gzip, gzip, gzip, gzip", gz(b"")),
            "/empty" => ("br", Vec::new()),
            _ => ("identity", b"plain".to_vec()),
        };
        (format!("Content-Encoding: {coding}\r\n"), body)
    });
    let mut c = Client::new();
    c.max_body = 2 << 20;
    let want = "compressed body! ".repeat(20);
    for p in ["/br", "/zstd", "/both"] {
        assert_eq!(text(&c, s.get(p)), want, "{p}");
    }
    for p in ["/cut", "/bomb", "/many"] {
        assert!(c.fetch(s.get(p)).is_err(), "{p}");
    }
    assert_eq!(text(&c, s.get("/empty")), "");
    assert_eq!(text(&c, s.get("/identity")), "plain");
}

/// No more than six HTTP/1.1 connections to a server, however many
/// requests there are.
#[test]
fn connections_per_server() {
    static NOW: AtomicUsize = AtomicUsize::new(0);
    static MOST: AtomicUsize = AtomicUsize::new(0);
    let s = Server::new(|_, _, _| {
        MOST.fetch_max(NOW.fetch_add(1, SeqCst) + 1, SeqCst);
        std::thread::sleep(Duration::from_millis(20));
        NOW.fetch_sub(1, SeqCst);
        (String::new(), b"ok".to_vec())
    });
    let c = Client::new();
    std::thread::scope(|t| {
        for i in 0..24 {
            let (c, r) = (&c, s.get(&format!("/{i}")));
            t.spawn(move || assert_eq!(text(c, r), "ok"));
        }
    });
    assert_eq!(s.asked(), 24);
    let most = MOST.load(SeqCst);
    assert!((2..=6).contains(&most), "{most} at once");
}

/// A kept connection that the server closes when the next request comes:
/// repeating it is safe, unless part of an answer to a POST was seen.
#[test]
fn lost_connections() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let conns = Arc::new(AtomicUsize::new(0));
    let count = conns.clone();
    std::thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            count.fetch_add(1, SeqCst);
            std::thread::spawn(move || {
                let mut b = [0; 4096];
                let _ = s.read(&mut b);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                let _ = s.read(&mut b);
                if b.starts_with(b"POST /half") {
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nok");
                }
            });
        }
    });
    let url = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    let post = |path: &str| {
        let mut r = Request::get(url.join(path).unwrap());
        r.method = "POST".into();
        r
    };
    let c = Client::new();
    assert_eq!(text(&c, Request::get(url.clone())), "ok");
    assert_eq!(text(&c, Request::get(url.clone())), "ok");
    assert_eq!(conns.load(SeqCst), 2);
    assert_eq!(text(&c, post("/")), "ok");
    assert_eq!(conns.load(SeqCst), 3);
    assert!(c.fetch(post("/half")).is_err());
    assert_eq!(conns.load(SeqCst), 3, "a POST was repeated");
}

/// A body read piece by piece is stored once all of it was read, and comes
/// from the cache next time, also for whoever wants it whole.
#[test]
fn streamed_responses_are_cached() {
    let s = Server::new(|_, _, _| ("Cache-Control: max-age=60\r\n".into(), vec![b'x'; 300_000]));
    let c = Arc::new(Client::new());
    let open = |path: &str| c.open(&s.get(path), &Default::default()).unwrap().1;
    // given up in the middle: not stored
    assert!(open("/a").read().unwrap().is_some());
    for _ in 0..2 {
        let (mut body, mut n) = (open("/a"), 0);
        while let Some(piece) = body.read().unwrap() {
            n += piece.len();
        }
        assert_eq!(n, 300_000);
    }
    assert_eq!(s.log.lock().unwrap().len(), 2);
    let mut whole = s.get("/a");
    // (the same variant, had the server sent `Vary`)
    whole.headers.set("Accept-Encoding", "gzip, deflate");
    assert_eq!(c.fetch(whole).unwrap().body.len(), 300_000);
    assert_eq!(s.log.lock().unwrap().len(), 2);
}
