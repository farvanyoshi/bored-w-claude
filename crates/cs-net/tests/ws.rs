//! WebSocket connections against scripted servers.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use cs_net::stream::Cancel;
use cs_net::ws::{accept, Closed, Handshake, Message, Opened};
use cs_net::{Client, Request, Url};

mod tls;

fn read_head(s: &mut impl Read) -> String {
    let mut head = Vec::new();
    let mut b = [0];
    while !head.ends_with(b"\r\n\r\n") {
        s.read_exact(&mut b).unwrap();
        head.push(b[0]);
    }
    String::from_utf8(head).unwrap()
}

/// Serve one connection with `f`, which gets the request's head; what it
/// returns comes out of the receiver.
fn server<T: Send + 'static>(
    f: impl FnOnce(String, &mut TcpStream) -> T + Send + 'static,
) -> (Url, Receiver<T>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut s = l.accept().unwrap().0;
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let head = read_head(&mut s);
        let _ = tx.send(f(head, &mut s));
    });
    let url = Url::parse(&format!("ws://127.0.0.1:{port}/chat?x=1")).unwrap();
    (url, rx)
}

fn header<'a>(head: &'a str, name: &str) -> &'a str {
    let start = format!("{name}: ");
    head.lines()
        .find_map(|l| l.strip_prefix(&start))
        .unwrap_or("")
}

fn welcome(head: &str, extra: &str) -> String {
    let key = accept(header(head, "Sec-WebSocket-Key"));
    format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: WebSocket\r\nConnection: keep-alive, Upgrade\r\nSec-WebSocket-Accept: {key}\r\n{extra}\r\n")
}

/// A frame as clients send them: `(first byte, unmasked payload)`.
fn read_frame(s: &mut impl Read) -> Option<(u8, Vec<u8>)> {
    let mut h = [0; 2];
    s.read_exact(&mut h).ok()?;
    assert_eq!(h[1] & 0x80, 0x80, "clients mask");
    let mut len = u64::from(h[1] & 0x7F);
    if len >= 126 {
        let mut more = vec![0; if len == 126 { 2 } else { 8 }];
        s.read_exact(&mut more).ok()?;
        len = more.iter().fold(0, |n, &b| n << 8 | u64::from(b));
    }
    let mut mask = [0; 4];
    s.read_exact(&mut mask).ok()?;
    let mut payload = vec![0; len as usize];
    s.read_exact(&mut payload).ok()?;
    for (i, b) in payload.iter_mut().enumerate() {
        *b ^= mask[i & 3];
    }
    Some((h[0], payload))
}

fn frame(first: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![first];
    match payload.len() {
        n @ 0..=125 => out.push(n as u8),
        n @ 126..=0xFFFF => {
            out.push(126);
            out.extend((n as u16).to_be_bytes());
        }
        n => {
            out.push(127);
            out.extend((n as u64).to_be_bytes());
        }
    }
    out.extend_from_slice(payload);
    out
}

fn open_with(
    client: &Client,
    url: &Url,
    protocols: &[&str],
    max_message: usize,
) -> Result<Opened, String> {
    let protocols: Vec<String> = protocols.iter().map(|s| s.to_string()).collect();
    let mut request = Request::get(url.clone());
    request.headers.set("Origin", "http://page.example");
    let ask = Handshake {
        request: &request,
        protocols: &protocols,
        max_message,
        fits: |_| true,
    };
    client
        .websocket(&ask, &Cancel::default())
        .map_err(|e| e.message)
}

fn open(url: &Url) -> Opened {
    open_with(&Client::new(), url, &[], 1 << 20).unwrap()
}

fn text(s: &str) -> Message {
    Message::Text(s.into())
}

#[test]
fn handshake_messages_and_goodbye() {
    let (url, seen) = server(|head, s| {
        let extra = "Sec-WebSocket-Protocol: b\r\nSet-Cookie: later=1\r\n";
        // the first message comes together with the head
        let mut first = welcome(&head, extra).into_bytes();
        first.extend(frame(0x81, "héllo".as_bytes()));
        s.write_all(&first).unwrap();
        let mut got = Vec::new();
        while let Some(f) = read_frame(s) {
            let done = f.0 == 0x88;
            let echo = frame(f.0, &f.1);
            got.push(f);
            s.write_all(&echo).unwrap();
            if done {
                break;
            }
        }
        // the client closes first
        assert_eq!(s.read(&mut [0]).unwrap(), 0);
        (head, got)
    });
    let client = Client::new();
    client.cookies.lock().unwrap().set_from_header(
        &Url::parse("http://127.0.0.1/").unwrap(),
        "sid=7",
        false,
    );
    let mut o = open_with(&client, &url, &["a", "b"], 1 << 20).unwrap();
    assert_eq!(o.protocol, "b");
    assert_eq!(o.incoming.next(), Ok(text("héllo")));
    let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    let sent = [
        text(""),
        Message::Binary(vec![0, 255]),
        text(&"x".repeat(126)),
        text(&"y".repeat(65_536)),
        Message::Binary(big),
    ];
    for m in &sent {
        assert!(o.socket.send(m.clone()));
    }
    for m in &sent {
        assert_eq!(o.incoming.next().as_ref(), Ok(m));
    }
    // the last piece is counted when its write returns, which can be after
    // the echo
    let all = 2 + 126 + 65_536 + 200_000;
    let start = Instant::now();
    while o.socket.written() < all && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(o.socket.written(), all);
    o.socket.close(Some(3001), "bye é");
    assert!(!o.socket.send(text("too late")));
    let end = Closed {
        code: 3001,
        reason: "bye é".into(),
        clean: true,
        error: None,
    };
    assert_eq!(o.incoming.next(), Err(end));
    let (head, got) = seen.recv().unwrap();
    assert!(head.starts_with("GET /chat?x=1 HTTP/1.1\r\n"), "{head}");
    for (name, want) in [
        ("Host", &url.origin()[5..]),
        ("Origin", "http://page.example"),
        ("Upgrade", "websocket"),
        ("Connection", "Upgrade"),
        ("Sec-WebSocket-Version", "13"),
        ("Sec-WebSocket-Protocol", "a, b"),
        ("Cookie", "sid=7"),
    ] {
        assert_eq!(header(&head, name), want, "{name}");
    }
    assert_eq!(header(&head, "Sec-WebSocket-Key").len(), 24);
    assert_eq!(got.len(), sent.len() + 1);
    let jar = client.cookies.lock().unwrap();
    assert!(jar.cookies.iter().any(|c| c.name == "later"));
}

#[test]
fn bad_handshakes_are_refused() {
    type Answer = fn(&str) -> String;
    let cases: [(&str, Answer); 9] = [
        ("unexpected response code: 200", |_| {
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".into()
        }),
        ("unexpected response code: 302", |_| {
            "HTTP/1.1 302 Found\r\nLocation: ws://127.0.0.1/\r\n\r\n".into()
        }),
        ("'Upgrade: websocket'", |h| {
            welcome(h, "").replace("Upgrade: WebSocket", "Upgrade: h2c")
        }),
        ("'Connection: Upgrade'", |h| {
            welcome(h, "").replace("keep-alive, Upgrade", "keep-alive")
        }),
        ("wrong 'Sec-WebSocket-Accept'", |h| {
            welcome(&h.to_lowercase(), "")
        }),
        ("extension", |h| {
            welcome(h, "Sec-WebSocket-Extensions: permessage-deflate\r\n")
        }),
        ("subprotocol", |h| {
            welcome(h, "Sec-WebSocket-Protocol: other\r\n")
        }),
        ("more than one", |h| {
            welcome(
                h,
                "Sec-WebSocket-Protocol: a\r\nSec-WebSocket-Protocol: a\r\n",
            )
        }),
        ("closed before", |_| String::new()),
    ];
    for (want, answer) in cases {
        let (url, _) = server(move |head, s| s.write_all(answer(&head).as_bytes()));
        let e = open_with(&Client::new(), &url, &["a"], 100).err().unwrap();
        assert!(e.contains(want), "{want}: {e}");
    }
}

#[test]
fn fragments_and_control_frames() {
    let (url, seen) = server(|head, s| {
        let mut out = welcome(&head, "").into_bytes();
        let e = "é".as_bytes();
        out.extend(frame(0x01, &[b'a', e[0]]));
        out.extend(frame(0x89, b"one"));
        out.extend(frame(0x00, &[]));
        out.extend(frame(0x8A, b"nobody asked"));
        out.extend(frame(0x80, &[e[1], b'z']));
        out.extend(frame(0x82, &[]));
        // byte by byte
        for b in out {
            s.write_all(&[b]).unwrap();
        }
        let pong = read_frame(s);
        s.write_all(&frame(0x88, &[])).unwrap();
        (pong, read_frame(s))
    });
    let mut o = open(&url);
    assert_eq!(o.incoming.next(), Ok(text("aéz")));
    assert_eq!(o.incoming.next(), Ok(Message::Binary(Vec::new())));
    let end = o.incoming.next().unwrap_err();
    assert_eq!((end.code, end.clean), (1005, true));
    let (pong, close) = seen.recv().unwrap();
    assert_eq!(pong, Some((0x8A, b"one".to_vec())));
    assert_eq!(close, Some((0x88, Vec::new())));
}

#[test]
fn what_breaks_the_rules_ends_the_connection() {
    let long = |n: u64| {
        let mut v = vec![0x82, 127];
        v.extend(n.to_be_bytes());
        v
    };
    let cases: [(u16, &str, Vec<u8>); 17] = [
        (1002, "reserved", frame(0xC1, b"x")),
        (1002, "masked", vec![0x81, 0x81, 0, 0, 0, 0, b'x']),
        (1002, "unknown kind", frame(0x83, b"")),
        (1002, "control frame", frame(0x09, b"")),
        (1002, "control frame", frame(0x89, &[0; 126])),
        (1002, "continuation", frame(0x80, b"x")),
        (
            1002,
            "inside another",
            [frame(1, b"x"), frame(1, b"x")].concat(),
        ),
        (1002, "length", vec![0x82, 126, 0, 5]),
        (1002, "length", long(500)),
        (1002, "length", long(1 << 63)),
        (1009, "too large", long(1 << 40)),
        (1009, "too large", frame(0x82, &[0; 1001])),
        (
            1009,
            "too large",
            [frame(2, &[0; 600]), frame(0x80, &[0; 600])].concat(),
        ),
        (1007, "UTF-8", frame(0x81, b"\xC3")),
        (1007, "UTF-8", frame(0x88, b"\x03\xE8\xFF")),
        (1002, "half a code", frame(0x88, b"\x03")),
        (1002, "code 1005", frame(0x88, b"\x03\xED")),
    ];
    for (code, why, bytes) in cases {
        let (url, seen) = server(move |head, s| {
            s.write_all(welcome(&head, "").as_bytes()).unwrap();
            s.write_all(&bytes).unwrap();
            (read_frame(s), s.read(&mut [0]).unwrap_or(0))
        });
        let mut o = open_with(&Client::new(), &url, &[], 1000).unwrap();
        let end = o.incoming.next().unwrap_err();
        assert_eq!((end.code, end.clean), (1006, false), "{why}");
        let error = end.error.unwrap();
        assert!(error.contains(why), "{why}: {error}");
        // the server hears the code, then nothing more
        let close = (0x88, code.to_be_bytes().to_vec());
        assert_eq!(seen.recv().unwrap(), (Some(close), 0), "{why}");
    }
}

#[test]
fn endings_without_goodbye() {
    // the server hangs up
    let (url, _) = server(|head, s| s.write_all(welcome(&head, "").as_bytes()));
    let end = open(&url).incoming.next().unwrap_err();
    assert_eq!((end.code, end.clean, end.error), (1006, false, None));

    // the page goes while the server reads nothing and a message is stuck
    let (url, seen) = server(|head, s| {
        s.write_all(welcome(&head, "").as_bytes()).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let mut all = Vec::new();
        let _ = s.read_to_end(&mut all);
        all.len()
    });
    let o = open(&url);
    let size = 64 << 20;
    o.socket.send(Message::Binary(vec![1; size]));
    o.socket.send(text("never sent"));
    while o.socket.written() == 0 {
        std::thread::sleep(Duration::from_millis(1));
    }
    let start = Instant::now();
    o.socket.leave();
    assert!(start.elapsed() < Duration::from_millis(100));
    let mut incoming = o.incoming;
    assert!(incoming.next().is_err());
    assert!(seen.recv().unwrap() < size);

    // `cancel` works from another thread, in the middle of a handshake
    let (url, _) = server(|_, _| std::thread::sleep(Duration::from_secs(5)));
    let cancel = Cancel::default();
    let c = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        c.cancel();
    });
    let ask = Handshake {
        request: &Request::get(url),
        protocols: &[],
        max_message: 0,
        fits: |_| true,
    };
    let start = Instant::now();
    assert!(Client::new().websocket(&ask, &cancel).is_err());
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn a_flood_of_pings_queues_one_answer() {
    let (url, seen) = server(|head, s| {
        s.write_all(welcome(&head, "").as_bytes()).unwrap();
        let mut out = Vec::new();
        for i in 0..200_000u32 {
            out.extend(frame(0x89, &i.to_be_bytes()));
        }
        out.extend(frame(0x81, b"done"));
        // (reads nothing until all is out)
        s.write_all(&out).unwrap();
        let mut last = None;
        while let Some(f) = read_frame(s) {
            if f.0 == 0x88 {
                break;
            }
            last = Some(f);
        }
        last
    });
    let mut o = open(&url);
    assert_eq!(o.incoming.next(), Ok(text("done")));
    std::thread::sleep(Duration::from_millis(50));
    o.socket.close(None, "");
    let last = seen.recv().unwrap();
    assert_eq!(last, Some((0x8A, 199_999u32.to_be_bytes().to_vec())));
}

/// `wss:` is TLS, never with HTTP/2; and a server nobody vouches for is
/// refused.
#[test]
fn over_tls() {
    let Some(local) = tls::Local::new("ws") else {
        eprintln!("skipped: no openssl");
        return;
    };
    let config = local.server(&[b"h2".to_vec(), b"http/1.1".to_vec()]);
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut s in l.incoming().flatten() {
            let mut c = rustls::ServerConnection::new(config.clone()).unwrap();
            while c.is_handshaking() {
                if c.complete_io(&mut s).is_err() {
                    break;
                }
            }
            if c.is_handshaking() {
                continue;
            }
            assert_eq!(c.alpn_protocol(), Some(&b"http/1.1"[..]));
            let mut s = rustls::StreamOwned::new(c, s);
            let head = read_head(&mut s);
            let mut first = welcome(&head, "").into_bytes();
            first.extend(frame(0x81, b"hello"));
            s.write_all(&first).unwrap();
            while let Some((first, payload)) = read_frame(&mut s) {
                if s.write_all(&frame(first, &payload)).is_err() {
                    break;
                }
            }
        }
    });
    let url = Url::parse(&format!("wss://localhost:{port}/")).unwrap();
    assert!(open_with(&Client::new(), &url, &[], 10).is_err());
    let mut client = Client::new();
    client.tls = Some(local.client.clone());
    let mut o = open_with(&client, &url, &[], 1 << 22).unwrap();
    assert_eq!(o.incoming.next(), Ok(text("hello")));
    // both ways at once
    let big = Message::Binary((0..3_000_000u32).map(|i| (i % 253) as u8).collect());
    for _ in 0..3 {
        o.socket.send(big.clone());
    }
    for _ in 0..3 {
        assert_eq!(o.incoming.next().as_ref(), Ok(&big));
    }
    o.socket.close(Some(1000), "");
    let end = o.incoming.next().unwrap_err();
    assert_eq!((end.code, end.clean), (1000, true));
}
