//! `WebSocket` and `EventSource` against local servers. (The WebSocket
//! protocol itself is tested in cs-net's tests/ws.rs.)

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::mpsc::{channel, Sender};
use std::sync::Mutex;

use super::*;

/// A server whose handler gets the head of the request and the connection.
fn serve_heads(f: impl Fn(&str, &mut TcpStream) + Send + Sync + 'static) -> u16 {
    let (listener, port) = bind();
    let f = Arc::new(f);
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let f = f.clone();
            std::thread::spawn(move || {
                let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
                let mut head = Vec::new();
                let mut b = [0];
                while !head.ends_with(b"\r\n\r\n") {
                    match s.read(&mut b) {
                        Ok(1) => head.push(b[0]),
                        _ => return,
                    }
                }
                f(&String::from_utf8_lossy(&head), &mut s);
            });
        }
    });
    port
}

fn send_page(s: &mut TcpStream, script: &str) {
    let body = format!(
        "<!doctype html><body><script>window.out = {{}}; window.log = [];{script}</script>"
    );
    let _ = write!(
        s,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nSet-Cookie: sid=1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().find_map(|l| {
        let (k, v) = l.split_once(": ")?;
        k.eq_ignore_ascii_case(name).then_some(v)
    })
}

fn welcome(s: &mut TcpStream, head: &str, extra: &str) {
    let key = cs_net::ws::accept(header(head, "Sec-WebSocket-Key").unwrap_or(""));
    let _ = write!(s, "HTTP/1.1 101 OK\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {key}\r\n{extra}\r\n");
}

/// One frame from the client: its first byte and the unmasked payload.
fn read_frame(s: &mut TcpStream) -> Option<(u8, Vec<u8>)> {
    let mut h = [0; 2];
    s.read_exact(&mut h).ok()?;
    let size = match h[1] & 0x7F {
        126 => 2,
        127 => 8,
        _ => 0,
    };
    let mut more = vec![0; size];
    s.read_exact(&mut more).ok()?;
    let len = match size {
        0 => u64::from(h[1] & 0x7F),
        _ => more.iter().fold(0, |n, &b| n << 8 | u64::from(b)),
    };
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
        n => {
            out.push(127);
            out.extend((n as u64).to_be_bytes());
        }
    }
    out.extend_from_slice(payload);
    out
}

/// Echo until the client says goodbye.
fn echo(s: &mut TcpStream) {
    while let Some((first, payload)) = read_frame(s) {
        let _ = s.write_all(&frame(first, &payload));
        if first == 0x88 {
            return;
        }
    }
}

#[test]
fn websocket_talks_to_a_server() {
    let heads = Arc::new(Mutex::new(Vec::new()));
    let seen = heads.clone();
    let port = serve_heads(move |head, s| {
        if head.starts_with("GET / ") {
            return send_page(
                s,
                r#"
const show = (e) => log.push(e.type + (e.type === 'close' ? e.code + e.reason + e.wasClean : ''));
const ws = window.ws = new WebSocket('/chat', ['a', 'b']);
out.start = [ws.readyState, ws.url === 'ws://' + location.host + '/chat', ws.protocol, ws.extensions, ws.binaryType, ws.bufferedAmount].join();
try { ws.send('early'); } catch (e) { out.early = e.name; }
ws.addEventListener('error', show); ws.addEventListener('close', show);
ws.onopen = (e) => {
  show(e);
  out.open = [ws.readyState, ws.protocol, e.isTrusted].join();
  ws.send('é😀'); ws.send(new Uint8Array([1, 2, 3]).subarray(1)); ws.send(new Blob(['blob']));
  ws.send(12);
  // it doesn't change while a script runs
  const before = ws.bufferedAmount;
  for (const end = Date.now() + 30; Date.now() < end;);
  out.buffered = before + ' ' + ws.bufferedAmount;
};
const got = [];
ws.onmessage = async (e) => {
  got.push(e.data);
  if (got.length === 2) ws.binaryType = 'arraybuffer';
  if (got.length < 4) return;
  ws.onmessage = null;
  out.got = [got[0], got[1] instanceof Blob, [...new Uint8Array(await got[1].arrayBuffer())].join('+'),
    got[2] instanceof ArrayBuffer, got[2].byteLength, got[3], e.origin === 'ws://' + location.host].join();
  ws.close(3000, 'ciao é');
  out.closing = ws.readyState;
  ws.send('lost');
  setTimeout(() => { out.end = [ws.readyState, ws.bufferedAmount].join(); }, 100);
};
"#,
            );
        }
        seen.lock().unwrap().push(head.to_string());
        welcome(s, head, "Sec-WebSocket-Protocol: b\r\n");
        echo(s);
    });
    let mut h = open_port(port);
    h.wait_js("typeof out.end", "string");
    assert_eq!(h.js("out.start"), "0,true,,,blob,0");
    assert_eq!(h.js("out.early"), "InvalidStateError");
    assert_eq!(h.js("out.open"), "1,b,true");
    assert_eq!(h.js("out.buffered"), "14 14");
    assert_eq!(h.js("out.got"), "é😀,true,2+3,true,4,12,true");
    assert_eq!(h.js("out.closing"), "2");
    assert_eq!(h.js("out.end"), "3,4");
    assert_eq!(h.js("log.join()"), "open,close3000ciao étrue");
    let heads = heads.lock().unwrap();
    assert_eq!(header(&heads[0], "Cookie"), Some("sid=1"));
    let origin = format!("http://127.0.0.1:{port}");
    assert_eq!(header(&heads[0], "Origin"), Some(origin.as_str()));
}

#[test]
fn websocket_errors_and_policy() {
    let port = serve_heads(|head, s| match head.split(' ').nth(1) {
        Some("/") => send_page(
            s,
            r#"
const caught = (...a) => { try { new WebSocket(...a); return 'none'; } catch (e) { return e.name; } };
out.thrown = [['http://['], ['ftp://x/'], ['/x#y'], ['/x', ''], ['/x', 'a b'], ['/x', ['a', 'A']]].map((a) => caught(...a)).join();
const ws = (url) => new Promise((r) => {
  const w = new WebSocket(url), seen = [];
  w.onopen = w.onerror = (e) => seen.push(e.type);
  w.onclose = (e) => r([...seen, e.code, e.wasClean].join());
});
const w = new WebSocket('/slow');
out.close = [[999], [1001], [2999], [5000], [1000, 'é'.repeat(62)]].map((a) => { try { w.close(...a); return 'none'; } catch (e) { return e.name; } }).join();
w.onerror = w.onclose = (e) => log.push(e.type + (e.code || ''));
w.close();
out.state = w.readyState;
Promise.all([ws('/plain'), ws('/bad'), ws('/bye'), ws('ws://127.0.0.1:6667/')]).then((r) => { out.ends = r.join(' '); });
"#,
        ),
        Some("/bad") => {
            welcome(s, head, "");
            let _ = s.write_all(&frame(0x81, b"\xFF"));
            while read_frame(s).is_some() {}
        }
        Some("/bye") => {
            welcome(s, head, "");
            let _ = s.write_all(&frame(0x88, b"\x03\xF3"));
            while read_frame(s).is_some() {}
        }
        Some("/slow") => std::thread::sleep(Duration::from_secs(3)),
        _ => drop(s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")),
    });
    let mut h = open_port(port);
    h.wait_js("typeof out.ends", "string");
    assert_eq!(h.js("out.thrown"), ["SyntaxError"; 6].join(","));
    assert_eq!(
        h.js("out.close"),
        "InvalidAccessError,InvalidAccessError,InvalidAccessError,InvalidAccessError,SyntaxError"
    );
    assert_eq!(h.js("out.state"), "2");
    h.wait_js("log.join()", "error,close1006");
    assert_eq!(
        h.js("out.ends"),
        "error,1006,false open,error,1006,false open,1011,true error,1006,false"
    );
    let console = h.console().join("\n");
    for why in [
        "unexpected response code: 200",
        "UTF-8",
        "port 6667 is not for web pages",
    ] {
        assert!(console.contains(why), "missing {why:?} in:\n{console}");
    }
}

/// A page that goes away says goodbye, also when it isn't reading.
#[test]
fn websockets_end_with_their_page() {
    let (tx, ended) = channel::<Option<(u8, Vec<u8>)>>();
    let tx: Mutex<Sender<_>> = Mutex::new(tx);
    let port = serve_heads(move |head, s| {
        if head.starts_with("GET / ") {
            return send_page(
                s,
                "const w = new WebSocket('/x'); w.onmessage = () => { out.n = (out.n || 0) + 1; };",
            );
        }
        if head.starts_with("GET /other ") {
            return send_page(s, "");
        }
        welcome(s, head, "");
        let mut writer = s.try_clone().unwrap();
        std::thread::spawn(move || {
            let big = frame(0x82, &vec![0; 1 << 20]);
            while writer.write_all(&big).is_ok() {}
        });
        let _ = tx.lock().unwrap().send(read_frame(s));
    });
    let mut h = open_port(port);
    h.wait_js("out.n > 3", "true");
    h.js("setTimeout(() => { location.href = '/other'; }, 0)");
    h.wait("the next page", |h| h.url().ends_with("/other"));
    let start = Instant::now();
    let end = loop {
        h.pump();
        if let Ok(end) = ended.try_recv() {
            break end;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "still connected");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!(end, Some((0x88, 1001u16.to_be_bytes().to_vec())));
}

const STREAM: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=x\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n";

#[test]
fn eventsource_parses_and_reconnects() {
    let heads = Arc::new(Mutex::new(Vec::new()));
    let seen = heads.clone();
    let port = serve_heads(move |head, s| {
        if head.starts_with("GET / ") {
            return send_page(
                s,
                r#"
const es = new EventSource('/events');
out.start = [es.readyState, es.url === location.origin + '/events', es.withCredentials].join();
es.onopen = () => log.push('open' + es.readyState);
es.onerror = () => log.push('error' + es.readyState);
es.onmessage = (e) => { log.push(JSON.stringify(e.data) + e.lastEventId + (e.origin === location.origin)); if (e.data === 'stop') { es.close(); out.end = es.readyState; } };
es.addEventListener('named', (e) => log.push(e.type + e.data));
"#,
            );
        }
        let n = {
            let mut heads = seen.lock().unwrap();
            heads.push(head.to_string());
            heads.len()
        };
        let _ = s.write_all(STREAM.as_bytes());
        let pieces: &[&[u8]] = match n {
            1 => &[
                b"\xEF\xBB",
                b"\xBFdata:one\r",
                b"\ndata: two\r\rretry: 20\n: comment\nid: 7\n\ndata\n\n",
                b"event: named\ndata:x\n\nnonsense: 1\ndata: \xC3",
                b"\xA9\n\nid: 8\ndata: lost",
            ],
            _ => &[b"data: stop\n\ndata: never\n\n"],
        };
        for p in pieces {
            let _ = s.write_all(p);
            std::thread::sleep(Duration::from_millis(15));
        }
    });
    let mut h = open_port(port);
    h.wait_js("out.end", "2");
    h.run_for(Duration::from_millis(100));
    assert_eq!(h.js("out.start"), "0,true,false");
    assert_eq!(
        h.js("log.join()"),
        r#"open1,"one\ntwo"true,""7true,namedx,"é"7true,error0,open1,"stop"7true"#
    );
    let heads = heads.lock().unwrap();
    assert_eq!(heads.len(), 2);
    assert_eq!(header(&heads[0], "Accept"), Some("text/event-stream"));
    assert_eq!(header(&heads[0], "Last-Event-ID"), None);
    assert_eq!(header(&heads[1], "Last-Event-ID"), Some("7"));
}

#[test]
fn eventsource_failures_and_other_origins() {
    let heads = Arc::new(Mutex::new(Vec::new()));
    let seen = heads.clone();
    let other = serve_heads(move |head, s| {
        seen.lock().unwrap().push(head.to_string());
        let _ = s.write_all(STREAM.as_bytes());
        let _ = s.write_all(b"retry: 1\nid: z\ndata: far\n\n");
    });
    let closed = bind().1;
    let port = serve_heads(move |head, s| {
        match head.split(' ').nth(1) {
        Some("/") => send_page(
            s,
            &format!(
                r#"
const es = (name, url, init) => {{
  const e = new EventSource(url, init);
  let n = 0;
  e.onerror = () => {{ if (!out[name]) out[name] = 'error' + e.readyState; }};
  e.onmessage = (m) => {{ if (n++) {{ out[name] = m.data + n + m.origin; e.close(); }} }};
}};
es('status', '/status'); es('type', '/type'); es('ftp', 'ftp://example.com/');
es('down', 'http://127.0.0.1:{closed}/');
es('hop', '/hop'); es('creds', 'http://127.0.0.1:{other}/', {{ withCredentials: true }});
try {{ new EventSource('http://['); }} catch (e) {{ out.url = e.name; }}
"#
            ),
        ),
        Some("/type") => drop(s.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-streams\r\nContent-Length: 0\r\n\r\n",
        )),
        Some("/hop") => drop(write!(s, "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{other}/hopped\r\nContent-Length: 0\r\n\r\n")),
        _ => drop(s.write_all(b"HTTP/1.1 204 No Content\r\n\r\n")),
    }
    });
    let mut h = open_port(port);
    // (the stream from /hop reconnects once, so `hop` starts as an error)
    h.wait_js("Object.keys(out).length", "7");
    h.wait_js("out.hop", &format!("far2http://127.0.0.1:{other}"));
    for (name, want) in [
        ("status", "error2"),
        ("type", "error2"),
        ("ftp", "error2"),
        ("down", "error0"),
        // `*` isn't enough with credentials
        ("creds", "error2"),
        ("url", "SyntaxError"),
    ] {
        assert_eq!(h.js(&format!("out.{name}")), want, "{name}");
    }
    // Last-Event-ID goes to other origins without asking first
    let heads = heads.lock().unwrap();
    assert!(heads.iter().all(|h| h.starts_with("GET ")), "{heads:?}");
    assert!(heads
        .iter()
        .any(|h| header(h, "Last-Event-ID") == Some("z")));
}
