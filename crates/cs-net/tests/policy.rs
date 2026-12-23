//! What the client doesn't do for a page: reach the local network or this
//! computer by whatever way round, load over plain http what must come over
//! https, or show a site cookies for another one's request.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;

use cs_net::http::ErrorKind;
use cs_net::stream::Cancel;
use cs_net::ws::Handshake;
use cs_net::{Client, NetError, Request, Response, Space, Url};

/// A service on this computer: its port, and how many requests it got.
/// It redirects `/to?URL` to URL; the rest may be cached for an hour, and
/// the answer is the request's cookies.
fn service() -> (u16, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    std::thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            let count = count.clone();
            std::thread::spawn(move || {
                let mut buf = [0; 4096];
                while let Ok(n @ 1..) = s.read(&mut buf) {
                    count.fetch_add(1, SeqCst);
                    let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let path = head.split(' ').nth(1).unwrap();
                    let answer = match path.strip_prefix("/to?") {
                        Some(to) => format!("302 Found\r\nLocation: {to}"),
                        None => "200 OK\r\nCache-Control: max-age=3600".into(),
                    };
                    let mut lines = head.lines();
                    let body = lines.find_map(|l| l.strip_prefix("Cookie: "));
                    let (n, body) = (body.map_or(0, str::len), body.unwrap_or(""));
                    let r = format!("HTTP/1.1 {answer}\r\nContent-Length: {n}\r\n\r\n{body}");
                    s.write_all(r.as_bytes()).unwrap();
                }
            });
        }
    });
    (port, asked)
}

/// A client for which these names are this computer.
fn client(names: &[&str]) -> Client {
    let mut c = Client::new();
    c.proxy = Default::default();
    for n in names {
        c.names.insert(n.to_string(), [127, 0, 0, 1].into());
    }
    c
}

fn get(c: &Client, url: &str, from: Option<Space>) -> Result<Response, NetError> {
    let mut r = Request::get(Url::parse(url).unwrap());
    r.from = from;
    c.fetch(r)
}

fn blocked(r: Result<Response, NetError>) -> bool {
    r.is_err_and(|e| e.kind == ErrorKind::Blocked)
}

#[test]
fn a_public_page_reaches_only_the_internet() {
    let (port, asked) = service();
    let c = client(&["rebound.example"]);
    let public = Some(Space::Public);
    let hosts = ["127.0.0.1", "localhost", "0.0.0.0", "[::1]", "2130706433"];
    // by number and by a name that somebody points at this computer
    for host in hosts.into_iter().chain(["rebound.example"]) {
        let url = format!("http://{host}:{port}/");
        assert!(blocked(get(&c, &url, public)), "{host}");
        assert!(blocked(get(&c, &url, Some(Space::Local))), "{host}");
    }
    assert!(blocked(get(&c, "http://192.168.1.1/", public)));
    assert_eq!(asked.load(SeqCst), 0, "a request got through");

    // the user may go there, and so may its own pages
    let url = format!("http://rebound.example:{port}/");
    let r = get(&c, &url, None).unwrap();
    assert_eq!((r.space, r.status), (Space::Loopback, 200));
    assert!(get(&c, &url, Some(r.space)).is_ok());
    // which opens no way in through the connection or the copy that is kept
    let before = asked.load(SeqCst);
    assert!(blocked(get(&c, &url, public)), "from the cache");
    assert!(blocked(get(&c, &format!("{url}new"), public)), "pooled");
    // nor does a redirect
    let there = format!("http://127.0.0.1:{port}/to?http://127.0.0.1:{port}/");
    assert!(blocked(get(&c, &there, public)));
    assert_eq!(asked.load(SeqCst), before);
}

#[test]
fn some_ports_are_never_used() {
    let c = Client::new();
    for port in [22, 25, 6667] {
        let r = get(&c, &format!("http://127.0.0.1:{port}/"), None);
        assert!(blocked(r), "{port}");
    }
}

#[test]
fn https_pages_load_nothing_over_http() {
    let (port, asked) = service();
    let c = client(&["plain.example"]);
    let plain = format!("http://plain.example:{port}/");
    let mut r = Request::get(Url::parse(&format!("http://127.0.0.1:{port}/to?{plain}")).unwrap());
    r.secure = true;
    assert!(blocked(c.fetch(r.clone())), "a redirect to http");
    assert_eq!(asked.load(SeqCst), 1);
    r.secure = false;
    assert!(c.fetch(r).is_ok());

    // a host that asked for https gets no request in clear text
    let https = Url::parse("https://plain.example/").unwrap();
    c.hsts.lock().unwrap().note(&https, "max-age=1000");
    let kind = get(&c, &plain, None).unwrap_err().kind;
    assert_eq!(kind, ErrorKind::Tls);
}

#[test]
fn other_sites_requests_carry_no_cookies() {
    let (port, _) = service();
    let c = client(&["bank.example", "www.bank.example", "evil.example"]);
    let url = |host: &str| Url::parse(&format!("http://{host}:{port}/")).unwrap();
    let bank = url("bank.example");
    for v in ["strict=1; SameSite=Strict", "lax=1; SameSite=Lax", "old=1"] {
        c.cookies.lock().unwrap().set_from_header(&bank, v, false);
    }
    for cookie in &mut c.cookies.lock().unwrap().cookies {
        cookie.created -= std::time::Duration::from_secs(600);
    }
    let sent = |site: Option<&str>, navigation: bool, method: &str| {
        let mut r = Request::get(bank.clone());
        r.first_party = site.and_then(|s| cs_net::site::site(&url(s)));
        r.navigation = navigation;
        r.method = method.into();
        r.cache = cs_net::CacheMode::NoStore;
        c.fetch(r).unwrap().text()
    };
    let all = "strict=1; lax=1; old=1";
    assert_eq!(sent(None, false, "GET"), all);
    assert_eq!(sent(Some("www.bank.example"), false, "POST"), all);
    assert_eq!(sent(Some("evil.example"), true, "GET"), "lax=1; old=1");
    assert_eq!(sent(Some("evil.example"), true, "POST"), "");
    assert_eq!(sent(Some("evil.example"), false, "GET"), "");
}

/// A WebSocket is a request like any other.
#[test]
fn sockets_follow_the_same_rules() {
    let (port, asked) = service();
    let c = client(&["rebound.example", "shop.example", "strict.example"]);
    let strict = Url::parse("https://strict.example/").unwrap();
    c.hsts.lock().unwrap().note(&strict, "max-age=31536000");
    let open = |url: &str, change: fn(&mut Request)| {
        let mut request = Request::get(Url::parse(url).unwrap());
        change(&mut request);
        let ask = Handshake {
            request: &request,
            protocols: &[],
            max_message: 0,
            fits: |_| true,
        };
        let r = c.websocket(&ask, &Cancel::default());
        r.err().expect("nobody here speaks WebSocket").kind
    };
    for host in ["127.0.0.1", "rebound.example"] {
        let url = format!("ws://{host}:{port}/");
        assert_eq!(
            open(&url, |r| r.from = Some(Space::Public)),
            ErrorKind::Blocked
        );
    }
    let (url, mail) = (
        format!("ws://shop.example:{port}/"),
        "ws://shop.example:25/",
    );
    assert_eq!(open(&url, |r| r.secure = true), ErrorKind::Blocked);
    assert_eq!(open(mail, |_| ()), ErrorKind::Blocked);
    assert_eq!(asked.load(SeqCst), 0, "a request got through");
    // over TLS, which this server doesn't speak
    let url_strict = format!("ws://strict.example:{port}/");
    assert_eq!(open(&url_strict, |_| ()), ErrorKind::Tls);
    assert_eq!(open(&url, |_| ()), ErrorKind::Protocol);
}
