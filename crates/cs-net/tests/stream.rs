//! Streamed responses ([`cs_net::Client::open`]) against a scripted server.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cs_net::stream::Cancel;
use cs_net::{Client, Request, Url};

fn read_head(s: &mut TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut b = [0];
    while !head.ends_with(b"\r\n\r\n") {
        if s.read(&mut b).ok()? == 0 {
            return None;
        }
        head.push(b[0]);
    }
    Some(String::from_utf8_lossy(&head).into_owned())
}

/// Serve every connection with `f(request head, socket)`; counts them.
fn server(f: fn(&str, &mut TcpStream)) -> (u16, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let conns = Arc::new(AtomicUsize::new(0));
    let n = conns.clone();
    std::thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            n.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                while let Some(head) = read_head(&mut s) {
                    f(&head, &mut s);
                }
            });
        }
    });
    (port, conns)
}

fn get(port: u16, path: &str) -> Request {
    Request::get(Url::parse(&format!("http://127.0.0.1:{port}{path}")).unwrap())
}

fn read_all(body: &mut cs_net::stream::Body) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    while let Some(v) = body.read().map_err(|e| e.to_string())? {
        assert!(!v.is_empty());
        out.extend(v);
    }
    Ok(out)
}

#[test]
fn pieces_arrive_before_the_end() {
    fn script(head: &str, s: &mut TcpStream) {
        if head.contains("/last") {
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            return;
        }
        let gzip = head.contains("/gzip");
        let coding = if gzip {
            "Content-Encoding: gzip\r\n"
        } else {
            ""
        };
        let _ = write!(
            s,
            "HTTP/1.1 200 OK\r\n{coding}Transfer-Encoding: chunked\r\n\r\n"
        );
        let mut data = b"first ".repeat(3000);
        let mut cut = 6;
        if gzip {
            data = cs_codec::gzip::compress(&data, 6);
            cut = data.len() - 12;
        }
        let _ = write!(s, "{cut:x}\r\n");
        let _ = s.write_all(&data[..cut]);
        let _ = s.write_all(b"\r\n");
        // the rest only once the client has seen the first piece
        std::thread::sleep(Duration::from_millis(300));
        let _ = write!(s, "{:x}\r\n", data.len() - cut);
        let _ = s.write_all(&data[cut..]);
        let _ = s.write_all(b"\r\n0\r\n\r\n");
    }
    let (port, conns) = server(script);
    let client = Arc::new(Client::new());
    for path in ["/plain", "/gzip"] {
        let start = Instant::now();
        let (head, mut body) = client.open(&get(port, path), &Cancel::default()).unwrap();
        assert_eq!((head.status, head.body.len()), (200, 0));
        let first = body.read().unwrap().unwrap();
        assert!(first.starts_with(b"first"));
        assert!(
            start.elapsed() < Duration::from_millis(250),
            "{path} waited"
        );
        let rest = read_all(&mut body).unwrap();
        assert_eq!(first.len() + rest.len(), 18000, "{path}");
    }
    // a body read to its end leaves the connection for the next request
    let (_, mut body) = client
        .open(&get(port, "/last"), &Cancel::default())
        .unwrap();
    assert_eq!(read_all(&mut body).unwrap(), b"ok");
    assert_eq!(conns.load(Ordering::SeqCst), 1);
}

#[test]
fn truncated_bodies_are_errors() {
    fn script(head: &str, s: &mut TcpStream) {
        let _ = s.write_all(match head {
            h if h.contains("/length") => {
                b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nshort" as &[u8]
            }
            h if h.contains("/gzip") => {
                b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 4\r\n\r\n\x1f\x8b\x08\x00"
            }
            _ => b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nshort\r\n",
        });
        let _ = s.shutdown(std::net::Shutdown::Both);
    }
    let (port, _) = server(script);
    let client = Arc::new(Client::new());
    for path in ["/length", "/chunked", "/gzip"] {
        let (_, mut body) = client.open(&get(port, path), &Cancel::default()).unwrap();
        assert!(read_all(&mut body).is_err(), "{path}");
    }
}

/// `cancel` ends a wait for the head and a wait for the body at once.
#[test]
fn cancel_ends_a_wait() {
    fn script(head: &str, s: &mut TcpStream) {
        if head.contains("/body") {
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nhalf");
        }
        std::thread::sleep(Duration::from_secs(20));
    }
    let (port, _) = server(script);
    let client = Arc::new(Client::new());
    for path in ["/head", "/body"] {
        let cancel = Cancel::default();
        let (tx, rx) = channel();
        let run = |tx: Sender<bool>, c: Cancel, client: Arc<Client>, req: Request| {
            std::thread::spawn(move || {
                let r = client
                    .open(&req, &c)
                    .map_err(|e| e.to_string())
                    .and_then(|(_, mut b)| read_all(&mut b));
                let _ = tx.send(r.is_err());
            });
        };
        run(tx, cancel.clone(), client.clone(), get(port, path));
        std::thread::sleep(Duration::from_millis(100));
        cancel.cancel();
        let ended = rx.recv_timeout(Duration::from_secs(5));
        assert_eq!(ended, Ok(true), "{path}");
        assert!(client.open(&get(port, path), &cancel).is_err());
    }
}

#[test]
fn blob_urls() {
    let client = Arc::new(Client::new());
    let url = "blob:https://a.example/1234";
    client
        .blobs
        .insert(url.into(), b"hello".to_vec(), "text/x".into());
    let u = Url::parse(url).unwrap();
    assert_eq!(u.origin(), "https://a.example");
    assert!(u.is_potentially_trustworthy());
    assert_eq!(Url::parse("blob:null/12").unwrap().origin(), "null");
    let r = client.fetch(Request::get(Url::parse(&format!("{url}#x")).unwrap()));
    let r = r.unwrap();
    assert_eq!(
        (r.content_type(), &r.body[..]),
        (Some("text/x"), &b"hello"[..])
    );
    let (_, mut body) = client
        .open(&Request::get(u.clone()), &Cancel::default())
        .unwrap();
    assert_eq!(read_all(&mut body).unwrap(), b"hello");
    client.blobs.remove(url);
    assert!(client.fetch(Request::get(u)).is_err());
}
