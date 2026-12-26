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

/// One response per connection, then close: for responses that are broken
/// on purpose. `handler(path) -> raw bytes`.
fn raw_server(handler: fn(&str) -> Vec<u8>) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            std::thread::spawn(move || {
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut s = s;
                let mut line = String::new();
                if r.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                }
                let _ = s.write_all(&handler(&path));
                let _ = s.shutdown(std::net::Shutdown::Write);
            });
        }
    });
    port
}

fn broken_handler(path: &str) -> Vec<u8> {
    let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
    match path {
        // a chunk size that overflows the running total
        "/chunk-overflow" => {
            let mut v = chunked;
            v.extend_from_slice(b"5\r\nhello\r\nfffffffffffffffd\r\n");
            v.extend(std::iter::repeat_n(b'x', 100_000));
            v
        }
        // a chunk-size line far over the limit that does end, in one read
        "/long-line" => {
            let mut v = chunked;
            v.extend(std::iter::repeat_n(b'0', 12_000));
            v.extend_from_slice(b"5\r\nhello\r\n0\r\n\r\n");
            v
        }
        // a chunk-size line that never ends
        "/endless-line" => {
            let mut v = chunked;
            v.extend(std::iter::repeat_n(b'f', 10_000_000));
            v
        }
        // interim responses without end
        "/interim" => {
            let mut v = b"HTTP/1.1 100 Continue\r\n\r\n".repeat(1000);
            v.extend_from_slice(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            v
        }
        "/huge-head" => {
            let mut v = b"HTTP/1.1 200 OK\r\nX-Big: ".to_vec();
            v.extend(std::iter::repeat_n(b'a', 200 * 1024));
            v.extend_from_slice(b"\r\nContent-Length: 2\r\n\r\nok");
            v
        }
        "/gzip-bomb" => {
            let gz = cs_codec::gzip::compress(&vec![0u8; 4 << 20], 6);
            let mut v = format!(
                "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n",
                gz.len()
            )
            .into_bytes();
            v.extend_from_slice(&gz);
            v
        }
        "/short" => b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nshort".to_vec(),
        "/too-long" => b"HTTP/1.1 200 OK\r\nContent-Length: 99999999999\r\n\r\nx".to_vec(),
        "/no-status" => b"HTTP/1.1 abc\r\n\r\n".to_vec(),
        _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec(),
    }
}

/// A server can send anything. Each broken response must end in an error,
/// promptly, without the client holding more than its body limit.
#[test]
fn broken_responses_fail_cleanly() {
    use cs_net::http::ErrorKind;
    use std::time::{Duration, Instant};
    let port = raw_server(broken_handler);
    let base = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    let mut c = Client::new();
    c.max_body = 64 * 1024;
    let fetch = |p: &str| {
        let start = Instant::now();
        let r = c.fetch(Request::get(base.join(p).unwrap()));
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{p} took {:?}",
            start.elapsed()
        );
        r.map(|r| r.status)
    };
    // every case is tried, and the problems are reported together
    let mut problems = Vec::new();
    let mut check = |p: &str, ok: &dyn Fn(&cs_net::NetError) -> bool| match fetch(p) {
        Ok(status) => problems.push(format!("{p}: accepted (status {status})")),
        Err(e) if !ok(&e) => problems.push(format!("{p}: wrong error: {e}")),
        Err(_) => {}
    };
    check("/chunk-overflow", &|e| e.kind == ErrorKind::TooLarge);
    check("/endless-line", &|e| e.message.contains("too long"));
    check("/long-line", &|e| e.message.contains("too long"));
    check("/interim", &|e| e.message.contains("interim"));
    check("/huge-head", &|e| e.message.contains("too large"));
    check("/gzip-bomb", &|e| {
        e.kind == ErrorKind::TooLarge || e.to_string().contains("too large")
    });
    check("/short", &|_| true);
    check("/too-long", &|e| e.kind == ErrorKind::TooLarge);
    check("/no-status", &|_| true);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Local files are read with the same limit, and only regular files and
/// directories are read at all: a device or a pipe never ends.
#[test]
fn local_files_are_read_with_limits() {
    use std::time::{Duration, Instant};
    let dir = std::env::temp_dir().join(format!("cs-net-files-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("ok.txt"), "fine").unwrap();
    std::fs::write(dir.join("big.bin"), vec![0u8; 200 * 1024]).unwrap();
    let fifo = dir.join("pipe");
    let made = std::process::Command::new("mkfifo").arg(&fifo).status();
    let mut c = Client::new();
    c.max_body = 64 * 1024;
    let get = |path: &str| {
        let start = Instant::now();
        let r = c.fetch(Request::get(Url::parse(&format!("file://{path}")).unwrap()));
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{path} took {:?}",
            start.elapsed()
        );
        r
    };
    assert_eq!(
        get(&format!("{}/ok.txt", dir.display())).unwrap().body,
        b"fine"
    );
    assert!(get(&format!("{}/", dir.display()))
        .unwrap()
        .text()
        .contains("ok.txt"));
    assert!(
        get(&format!("{}/big.bin", dir.display())).is_err(),
        "over the body limit"
    );
    assert!(get("/dev/zero").is_err(), "a device");
    if made.is_ok_and(|s| s.success()) {
        assert!(get(&fifo.display().to_string()).is_err(), "a pipe");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The response the mutation test serves next.
static NEXT_RESPONSE: std::sync::Mutex<Vec<u8>> = std::sync::Mutex::new(Vec::new());

fn mutated_handler(_path: &str) -> Vec<u8> {
    NEXT_RESPONSE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Seeded mutations of valid responses (plain, chunked, gzip, redirects,
/// cookies) through a real socket: every one must end in a response or an
/// error, quickly, without a panic. HTTP_ROUNDS=n runs n per seed (the
/// default is small, to keep the suite fast).
#[test]
fn mutated_responses_never_panic() {
    use std::time::{Duration, Instant};
    let rounds: usize = std::env::var("HTTP_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    let gz = cs_codec::gzip::compress(b"compressed body, long enough to matter", 6);
    let mut gzip = format!(
        "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n",
        gz.len()
    )
    .into_bytes();
    gzip.extend_from_slice(&gz);
    let seeds: Vec<Vec<u8>> = vec![
        b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Type: text/plain\r\n\r\nhello".to_vec(),
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nWiki\r\n6;ext=1\r\npedia \r\n0\r\nX-Trailer: 1\r\n\r\n".to_vec(),
        gzip,
        b"HTTP/1.1 302 Found\r\nLocation: /next\r\nContent-Length: 0\r\n\r\n".to_vec(),
        b"HTTP/1.0 200 OK\r\nSet-Cookie: a=b; Max-Age=60; Path=/; Domain=127.0.0.1\r\nConnection: close\r\n\r\nbody until close".to_vec(),
        b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 204 No Content\r\n\r\n".to_vec(),
    ];
    let tokens: &[&[u8]] = &[
        b"\r\n",
        b"\r\n\r\n",
        b":",
        b";",
        b" ",
        b"0",
        b"ffffffff",
        b"-1",
        b"chunked",
        b"Content-Length: ",
        b"Transfer-Encoding: ",
        b"HTTP/1.1 100 Continue\r\n\r\n",
        b"\0",
    ];
    let port = raw_server(mutated_handler);
    let url = Url::parse(&format!("http://127.0.0.1:{port}/m")).unwrap();
    let mut client = Client::new();
    client.max_body = 1 << 20;
    client.timeout = Duration::from_secs(2);
    let mut rng: u64 = 0x5EED_4854_5450_0001;
    let mut next = |n: usize| {
        rng ^= rng >> 12;
        rng ^= rng << 25;
        rng ^= rng >> 27;
        (rng.wrapping_mul(0x2545_F491_4F6C_DD1D) % n.max(1) as u64) as usize
    };
    let mut slow = Vec::new();
    for seed in &seeds {
        for _ in 0..rounds {
            let mut d = seed.clone();
            for _ in 0..1 + next(3) {
                let i = next(d.len().max(1));
                match next(6) {
                    0 if !d.is_empty() => {
                        let at = i.min(d.len() - 1);
                        d[at] ^= 1 << next(8);
                    }
                    1 => d.truncate(i),
                    2 if !d.is_empty() => {
                        let at = i.min(d.len());
                        let n = (1 + next(16)).min(d.len() - at);
                        d.drain(at..at + n);
                    }
                    3 => {
                        let t = tokens[next(tokens.len())];
                        let at = i.min(d.len());
                        for _ in 0..1 + next(20) {
                            d.splice(at..at, t.iter().copied());
                        }
                    }
                    4 if !d.is_empty() => {
                        let a = i.min(d.len() - 1);
                        let run = d[a..(a + 1 + next(32)).min(d.len())].to_vec();
                        d.splice(a..a, run);
                    }
                    _ => {}
                }
            }
            *NEXT_RESPONSE.lock().unwrap_or_else(|e| e.into_inner()) = d.clone();
            let start = Instant::now();
            let mut req = Request::get(url.clone());
            req.follow_redirects = false;
            let _ = client.fetch(req);
            if start.elapsed() > Duration::from_secs(3) {
                slow.push(String::from_utf8_lossy(&d).into_owned());
            }
        }
    }
    assert!(
        slow.is_empty(),
        "{} responses took too long, e.g. {:?}",
        slow.len(),
        slow.first()
    );
}

/// The port `referrer_handler` serves on.
static REFERRER_PORT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);

/// `/to-other` redirects to another origin (the same server, named
/// `localhost`), `/to-same` within the origin; anything else answers with
/// the `Referer` it received.
fn referrer_handler(path: &str, headers: &str) -> Vec<u8> {
    let port = REFERRER_PORT.load(Ordering::SeqCst);
    let moved = |to: &str| {
        format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\n\r\n").into_bytes()
    };
    match path {
        "/to-other" => moved(&format!("http://localhost:{port}/end")),
        "/to-same" => moved("/end"),
        _ => {
            let r = headers
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("referer")
                        .then(|| v.trim().to_string())
                })
                .unwrap_or_else(|| "none".into());
            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{r}", r.len()).into_bytes()
        }
    }
}

/// A redirect is a new request: the `Referer` follows the policy again for
/// where it leads (the whole address within the origin, the origin alone
/// anywhere else), instead of carrying the first request's on.
#[test]
fn redirects_apply_the_referrer_policy_again() {
    let (port, _) = server(referrer_handler);
    REFERRER_PORT.store(port, Ordering::SeqCst);
    let c = Client::new();
    let from = format!("http://127.0.0.1:{port}/page?secret=1");
    let get = |path: &str| {
        let url = Url::parse(&format!("http://127.0.0.1:{port}{path}")).unwrap();
        let mut req = Request::get(url);
        req.headers.set("Referer", &from);
        let r = c.fetch(req).unwrap();
        (
            r.url.host_str().to_string(),
            String::from_utf8(r.body).unwrap(),
        )
    };
    assert_eq!(get("/to-same"), ("127.0.0.1".into(), from.clone()));
    assert_eq!(
        get("/to-other"),
        ("localhost".into(), format!("http://127.0.0.1:{port}/"))
    );
}

static TAINT_PORT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);

/// `/to-other` passes a post on to another origin; anything else answers
/// with the `Origin` it received.
fn taint_handler(path: &str, headers: &str) -> Vec<u8> {
    let port = TAINT_PORT.load(Ordering::SeqCst);
    if path == "/to-other" {
        return format!(
            "HTTP/1.1 307 X\r\nLocation: http://localhost:{port}/end\r\nContent-Length: 0\r\n\r\n"
        )
        .into_bytes();
    }
    let o = headers
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("origin")
                .then(|| v.trim().to_string())
        })
        .unwrap_or_else(|| "none".into());
    format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{o}", o.len()).into_bytes()
}

/// A server can't pass a post on to a third one in the sender's name.
#[test]
fn a_redirect_to_a_third_origin_loses_the_sender() {
    let (port, _) = server(taint_handler);
    TAINT_PORT.store(port, Ordering::SeqCst);
    let url = Url::parse(&format!("http://127.0.0.1:{port}/to-other")).unwrap();
    let mut req = Request::get(url);
    req.method = "POST".into();
    req.headers.set("Origin", "http://a.example");
    let r = Client::new().fetch(req).unwrap();
    assert_eq!(String::from_utf8(r.body).unwrap(), "null");
}
