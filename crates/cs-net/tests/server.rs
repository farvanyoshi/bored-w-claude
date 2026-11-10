//! HTTP client tests against a scripted local server.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use cs_net::{Client, Request, Url};

/// Serve requests forever; `handler(path, headers) -> raw response bytes`.
fn server(handler: fn(&str, &str) -> Vec<u8>) -> (u16, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let conns = Arc::new(AtomicUsize::new(0));
    let c2 = conns.clone();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            c2.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut s = s;
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let mut headers = String::new();
                    let mut len = 0;
                    loop {
                        let mut h = String::new();
                        r.read_line(&mut h).unwrap();
                        if h == "\r\n" || h.is_empty() {
                            break;
                        }
                        if h.to_ascii_lowercase().starts_with("content-length:") {
                            len = h[15..].trim().parse().unwrap_or(0);
                        }
                        headers.push_str(&h);
                    }
                    let mut body = vec![0; len];
                    r.read_exact(&mut body).unwrap();
                    if s.write_all(&handler(&path, &headers)).is_err() {
                        return;
                    }
                }
            });
        }
    });
    (port, conns)
}

fn handler(path: &str, headers: &str) -> Vec<u8> {
    match path {
        "/plain" => b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Type: text/plain\r\n\r\nhello".to_vec(),
        "/chunked" => b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nWiki\r\n6;ext=1\r\npedia \r\nE\r\nin \r\n\r\nchunks.\r\n0\r\nX-Trailer: 1\r\n\r\n".to_vec(),
        "/gzip" => {
            let gz = cs_codec::gzip::compress(b"compressed body!", 6);
            let mut v = format!("HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n", gz.len()).into_bytes();
            v.extend_from_slice(&gz);
            v
        }
        "/redirect" => b"HTTP/1.1 302 Found\r\nLocation: /plain\r\nContent-Length: 0\r\n\r\n".to_vec(),
        "/setcookie" => b"HTTP/1.1 200 OK\r\nSet-Cookie: session=abc123; Path=/\r\nContent-Length: 2\r\n\r\nok".to_vec(),
        "/echocookie" => {
            let c = headers.lines().find(|l| l.to_ascii_lowercase().starts_with("cookie:")).unwrap_or("cookie: none").to_string();
            let c = c[7..].trim().to_string();
            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}", c.len(), c).into_bytes()
        }
        "/latin1" => {
            let mut v = b"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=iso-8859-1\r\nContent-Length: 4\r\n\r\ncaf".to_vec();
            v.push(0xe9);
            v
        }
        _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec(),
    }
}

#[test]
fn local_http_features() {
    let (port, conns) = server(handler);
    let base = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    let c = Client::new();
    let get = |p: &str| c.fetch(Request::get(base.join(p).unwrap())).unwrap();
    let r = get("/plain");
    assert_eq!((r.status, r.body.as_slice()), (200, &b"hello"[..]));
    assert_eq!(get("/chunked").body, b"Wikipedia in \r\n\r\nchunks.");
    assert_eq!(get("/gzip").body, b"compressed body!");
    let r = get("/redirect");
    assert!(r.redirected);
    assert_eq!(r.url.path, "/plain");
    assert_eq!(r.body, b"hello");
    get("/setcookie");
    assert_eq!(get("/echocookie").body, b"session=abc123");
    assert_eq!(get("/latin1").text(), "café");
    assert_eq!(get("/missing").status, 404);
    // all of the above reused one keep-alive connection
    assert_eq!(conns.load(Ordering::SeqCst), 1, "keep-alive pooling");
}

#[test]
fn live_https_through_proxy() {
    if std::env::var("CELLSURF_NET_TESTS").ok().as_deref() != Some("1") {
        eprintln!("skipped: set CELLSURF_NET_TESTS=1 for live network tests");
        return;
    }
    let c = Client::new();
    let r = c
        .fetch(Request::get(Url::parse("https://example.com/").unwrap()))
        .expect("fetch example.com");
    assert_eq!(r.status, 200);
    assert!(r.text().contains("Example Domain"));
    let r = c
        .fetch(Request::get(
            Url::parse("https://en.wikipedia.org/wiki/Sixel").unwrap(),
        ))
        .expect("fetch wikipedia");
    assert_eq!(r.status, 200);
    assert!(r.text().contains("Sixel"));
}
