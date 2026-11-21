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

/// A file a redirect must never reach.
fn secret_path() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("cs-net-secret-{}.txt", std::process::id()))
}

fn redirect_handler(path: &str, _headers: &str) -> Vec<u8> {
    let to = |location: &str| {
        format!("HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\n\r\n")
            .into_bytes()
    };
    match path {
        "/to-file" => to(&format!("file://{}", secret_path().display())),
        "/to-data" => to("data:text/html,<p>from data</p>"),
        "/to-js" => to("javascript:alert(1)"),
        "/to-about" => to("about:blank"),
        "/to-ftp" => to("ftp://example.com/x"),
        "/to-http" => to("/plain"),
        "/plain" => b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello".to_vec(),
        _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec(),
    }
}

/// A server can only redirect to http(s) URLs. Following a `Location` to
/// `file:` would hand a web page (or a navigation) a local file.
#[test]
fn redirects_only_lead_to_http() {
    std::fs::write(secret_path(), "LOCAL SECRET").unwrap();
    let (port, _) = server(redirect_handler);
    let base = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    let c = Client::new();
    for p in ["/to-file", "/to-data", "/to-js", "/to-about", "/to-ftp"] {
        match c.fetch(Request::get(base.join(p).unwrap())) {
            Ok(r) => panic!(
                "{p}: the redirect was followed to {} (status {}, body {:?})",
                r.url,
                r.status,
                String::from_utf8_lossy(&r.body)
            ),
            Err(e) => assert!(e.to_string().contains("redirect"), "{p}: {e}"),
        }
    }
    // ordinary redirects still work
    let r = c
        .fetch(Request::get(base.join("/to-http").unwrap()))
        .unwrap();
    assert_eq!((r.redirected, r.body.as_slice()), (true, &b"hello"[..]));
    // and a caller that handles redirects itself still sees the response
    let mut manual = Request::get(base.join("/to-file").unwrap());
    manual.follow_redirects = false;
    let r = c.fetch(manual).unwrap();
    assert_eq!(r.status, 302);
    assert!(r.headers.get("location").unwrap().starts_with("file:"));
    let _ = std::fs::remove_file(secret_path());
}

fn cookie_bomb_handler(path: &str, _headers: &str) -> Vec<u8> {
    match path {
        "/bomb" => b"HTTP/1.1 200 OK\r\nSet-Cookie: a=b; Max-Age=9223372036854775807\r\nContent-Length: 2\r\n\r\nok".to_vec(),
        "/ok" => b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_vec(),
        _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec(),
    }
}

/// One response header must not be able to stop the network threads: a
/// cookie lifetime that overflowed used to panic a worker while it held
/// the cookie jar, and every later request then failed on the poisoned
/// lock.
#[test]
fn a_hostile_cookie_does_not_stop_the_network() {
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    let (port, _) = server(cookie_bomb_handler);
    let base = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    let fetcher = cs_net::fetch::Fetcher::new(Arc::new(Client::new()), 2, Arc::new(|| {}));
    let paths = ["/bomb", "/ok", "/bomb", "/ok", "/ok", "/bomb", "/ok"];
    let ids: Vec<u64> = paths
        .iter()
        .map(|p| fetcher.submit(Request::get(base.join(p).unwrap())))
        .collect();
    let mut got = HashMap::new();
    let end = Instant::now() + Duration::from_secs(5);
    while got.len() < ids.len() && Instant::now() < end {
        for (id, r) in fetcher.take_results() {
            got.insert(id, r);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        got.len(),
        ids.len(),
        "every request must finish; only {} of {} did",
        got.len(),
        ids.len()
    );
    for (id, path) in ids.iter().zip(paths) {
        match &got[id] {
            Ok(r) => assert_eq!(r.status, 200, "{path}"),
            Err(e) => panic!("{path}: {e}"),
        }
    }
}
