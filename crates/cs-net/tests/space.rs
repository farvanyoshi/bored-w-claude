//! What a page from the internet can reach: not the local network, and not
//! this computer, by whatever way round.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;

use cs_net::http::ErrorKind;
use cs_net::{Client, NetError, Request, Response, Space, Url};

/// A service on this computer: its port, and how many requests it got.
/// It redirects `/to?URL` to URL; the rest may be cached for an hour.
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
                    let r = format!("HTTP/1.1 {answer}\r\nContent-Length: 2\r\n\r\nok");
                    s.write_all(r.as_bytes()).unwrap();
                }
            });
        }
    });
    (port, asked)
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
    let mut c = Client::new();
    c.proxy = Default::default();
    let ip = "127.0.0.1".parse().unwrap();
    c.names.insert("rebound.example".into(), ip);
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
