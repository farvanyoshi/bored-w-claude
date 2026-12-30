//! Streams, streamed response bodies, blob URLs and `crypto`, against
//! local servers that decide when each byte is sent.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::channel;

use super::*;

/// A server whose handler gets "METHOD /path" and the connection (one
/// thread each, closed when the handler returns).
pub(super) fn serve_raw(f: impl Fn(&str, &mut TcpStream) + Send + Sync + 'static) -> u16 {
    let (listener, port) = bind();
    let f = Arc::new(f);
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let f = f.clone();
            std::thread::spawn(move || {
                let mut head = Vec::new();
                let mut b = [0];
                while !head.ends_with(b"\r\n\r\n") {
                    match s.read(&mut b) {
                        Ok(1) => head.push(b[0]),
                        _ => return,
                    }
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                let line = head.lines().next().unwrap_or("");
                f(line.trim_end_matches(" HTTP/1.1"), &mut s);
            });
        }
    });
    port
}

fn page(s: &mut TcpStream, script: &str) {
    let body = format!("<!doctype html><body><script>{OUT}{script}</script>");
    let n = body.len();
    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {n}\r\nConnection: close\r\n\r\n{body}");
}

/// Head of a body that ends when the connection does.
fn open_ended(s: &mut TcpStream) {
    let _ =
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n");
}

#[test]
fn a_response_body_is_read_while_it_arrives() {
    let (tell, told) = channel::<()>();
    let (tell, told) = (std::sync::Mutex::new(tell), std::sync::Mutex::new(told));
    let port = serve_raw(move |line, s| match line {
        "GET /" => page(
            s,
            r#"
t('pieces', (async () => {
  const r = await fetch('/slow');
  const reader = r.body.pipeThrough(new TextDecoderStream()).getReader();
  const seen = [(await reader.read()).value];
  // only now does the server send the rest
  await fetch('/go');
  for (;;) {
    const { value, done } = await reader.read();
    if (done) break;
    seen.push(value);
  }
  return seen[0] + '|' + seen.slice(1).join('') + '|' + r.bodyUsed + r.body.locked;
})());"#,
        ),
        "GET /slow" => {
            open_ended(s);
            let _ = s.write_all("one é".as_bytes());
            let _ = told.lock().unwrap().recv_timeout(Duration::from_secs(8));
            // a character cut in two
            let _ = s.write_all(b"two \xc3");
            std::thread::sleep(Duration::from_millis(30));
            let _ = s.write_all(b"\xa9");
        }
        _ => {
            let _ = tell.lock().unwrap().send(());
            let _ = s.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n");
        }
    });
    let mut h = open_port(port);
    h.wait_js("out.pieces", "one é|two é|truetrue");
}

#[test]
fn aborting_a_response_body_closes_the_connection() {
    let closed = Arc::new(AtomicBool::new(false));
    let flag = closed.clone();
    let port = serve_raw(move |line, s| {
        if line == "GET /" {
            return page(
                s,
                r#"
const c = new AbortController();
t('read', fetch('/hang', { signal: c.signal }).then(async (r) => {
  const reader = r.body.getReader();
  await reader.read();
  setTimeout(() => c.abort(), 0);
  await reader.read();
}));
const d = new AbortController();
t('text', fetch('/hang', { signal: d.signal }).then((r) => {
  setTimeout(() => d.abort(new RangeError('mine')), 0);
  return r.text();
}));"#,
            );
        }
        open_ended(s);
        let _ = s.write_all(b"start");
        // until the browser hangs up
        if matches!(s.read(&mut [0; 8]), Ok(0) | Err(_)) {
            flag.store(true, Ordering::SeqCst);
        }
    });
    let mut h = open_port(port);
    h.wait_js("typeof out.read + typeof out.text", "stringstring");
    assert!(h.js("out.read").starts_with("AbortError"));
    assert_eq!(h.js("out.text"), "RangeError: mine");
    h.wait("the connection to close", |_| closed.load(Ordering::SeqCst));
}

/// A page that reads slowly holds the server back; cancelling ends it.
#[test]
fn unread_response_bodies_are_not_buffered_without_bound() {
    let sent = Arc::new(AtomicUsize::new(0));
    let ended = Arc::new(AtomicBool::new(false));
    let (n, over) = (sent.clone(), ended.clone());
    let port = serve_raw(move |line, s| {
        if line == "GET /" {
            return page(s, "fetch('/endless').then(async (r) => { window.reader = r.body.getReader(); out.first = (await reader.read()).value.length > 0; });");
        }
        open_ended(s);
        while s.write_all(&[b'x'; 65536]).is_ok() {
            n.fetch_add(65536, Ordering::SeqCst);
        }
        over.store(true, Ordering::SeqCst);
    });
    let mut h = open_port(port);
    h.wait_js("out.first", "true");
    // the read-ahead and the socket buffers fill up, then nothing moves
    let mut before = usize::MAX;
    while before != sent.load(Ordering::SeqCst) {
        before = sent.load(Ordering::SeqCst);
        h.run_for(Duration::from_millis(200));
    }
    assert!(before < 32 << 20, "{before} bytes taken from the server");
    h.js("reader.cancel(); 1");
    h.wait("the server to stop", |_| ended.load(Ordering::SeqCst));
}

#[test]
fn response_bodies_clone_and_lock() {
    let (port, _) = serve(vec![
        route(
            "/",
            "text/html",
            "",
            &format!(
                r#"<!doctype html><script>{OUT}
t('clone', fetch('/text').then(async (r) => {{ const c = r.clone(); return [await r.text(), await c.text(), r.bodyUsed].join(' '); }}));
t('twice', fetch('/text').then(async (r) => {{ await r.text(); return r.text(); }}));
t('late', fetch('/text').then(async (r) => {{ await r.text(); return r.body.locked; }}));
t('locked', fetch('/text').then((r) => {{ r.body.getReader(); return r.text(); }}));
t('released', fetch('/text').then((r) => {{ r.body.getReader().releaseLock(); return r.text(); }}));
t('own', new Response(new ReadableStream({{ start(c) {{ c.enqueue(new Uint8Array([104, 105])); c.close(); }} }})).text());
t('upload', fetch('/echo', {{ method: 'POST', duplex: 'half', body: new Blob(['up', 'load']).stream() }}).then((r) => r.status));
t('blob', new Blob(['stream', 'ed']).stream().getReader().read().then((x) => new TextDecoder().decode(x.value)));
</script>"#
            ),
        ),
        route("/text", "text/plain", "", "hello"),
        route("POST /echo", "text/plain", "", "").status(201),
    ]);
    let mut h = open_port(port);
    h.wait_js("Object.keys(out).length", "8");
    assert_eq!(h.js("out.clone"), "hello hello true");
    assert!(h.js("out.twice").starts_with("TypeError"));
    assert_eq!(h.js("out.late"), "true");
    assert!(h.js("out.locked").starts_with("TypeError"));
    assert_eq!(h.js("out.released"), "hello");
    assert_eq!(h.js("out.own"), "hi");
    assert_eq!(h.js("out.upload"), "201");
    assert_eq!(h.js("out.blob"), "streamed");
}

/// The Streams Standard's own tests are run by hand (web-platform-tests);
/// these keep the parts together.
#[test]
fn streams_pipe_transform_tee_and_iterate() {
    let mut h = H::open(&[(
        "index.html",
        &format!(
            r#"<!doctype html><script>{OUT}
const count = (n, strategy) => {{ let i = 0; return new ReadableStream({{ pull(c) {{ if (i < n) c.enqueue(++i); else c.close(); }} }}, strategy); }};
const all = async (s) => {{ const o = []; for await (const x of s) o.push(x); return o.join(); }};
const double = () => new TransformStream({{ transform(x, c) {{ c.enqueue(x); c.enqueue(-x); }}, flush(c) {{ c.enqueue('end'); }} }});
t('iterate', all(count(4)));
t('transform', all(count(2).pipeThrough(double())));
t('tee', Promise.all(count(3).tee().map(all)).then((x) => x.join('|')));
t('from', all(ReadableStream.from([7, 8])));
const wrote = [];
t('pipe', count(3).pipeTo(new WritableStream({{ async write(x) {{ await null; wrote.push(x); }}, close() {{ wrote.push('closed'); }} }}, new CountQueuingStrategy({{ highWaterMark: 1 }}))).then(() => wrote.join()));
t('error', all(new ReadableStream({{ pull() {{ throw new RangeError('no'); }} }})));
t('cancel', new Promise((r) => {{ new ReadableStream({{ cancel: r }}).cancel('why'); }}));
t('byob', (async () => {{
  const s = new ReadableStream({{ type: 'bytes', pull(c) {{ const v = c.byobRequest.view; v[0] = 9; c.byobRequest.respond(1); }} }});
  const {{ value }} = await s.getReader({{ mode: 'byob' }}).read(new Uint8Array(4));
  return [value.length, value[0], value.buffer.byteLength].join();
}})());
t('text', all(count(1).pipeThrough(new TransformStream({{ transform(_, c) {{ c.enqueue('é😀'); }} }})).pipeThrough(new TextEncoderStream()).pipeThrough(new TextDecoderStream())));
</script>"#
        ),
    )]);
    h.wait_js("Object.keys(out).length", "9");
    assert_eq!(h.js("out.iterate"), "1,2,3,4");
    assert_eq!(h.js("out.transform"), "1,-1,2,-2,end");
    assert_eq!(h.js("out.tee"), "1,2,3|1,2,3");
    assert_eq!(h.js("out.from"), "7,8");
    assert_eq!(h.js("out.pipe"), "1,2,3,closed");
    assert_eq!(h.js("out.error"), "RangeError: no");
    assert_eq!(h.js("out.cancel"), "why");
    assert_eq!(h.js("out.byob"), "1,9,4");
    assert_eq!(h.js("out.text"), "é😀");
}

const PNG: &[u8] = include_bytes!("../../../../tests/fixtures/codec/gray8.png");

#[test]
fn blob_urls_load_as_scripts_styles_images_and_requests() {
    let (port, _) = serve(vec![
        route(
            "/",
            "text/html",
            "",
            &format!(
                r#"<!doctype html><p id=p>text</p><img id=i><script>{OUT}
const url = (x, type) => URL.createObjectURL(new Blob([x], {{ type }}));
const text = url('body', 'text/plain');
out.form = /^blob:http:\/\/127\.0\.0\.1:\d+\/[0-9a-f]{{8}}(-[0-9a-f]{{4}}){{3}}-[0-9a-f]{{12}}$/.test(text);
t('fetch', fetch(text + '#x').then(async (r) => [r.status, r.headers.get('content-type'), await r.text()].join(' ')));
t('post', fetch(text, {{ method: 'POST' }}));
t('foreign', fetch(text.replace('127.0.0.1', '127.0.0.2')));
const once = url('once', '');
t('raced', fetch(once).then((r) => r.text()));
URL.revokeObjectURL(once);
t('revoked', fetch(once));
const s = document.createElement('script');
s.src = url('out.script = "ran"', 'text/javascript');
document.head.append(s);
const l = document.createElement('link');
l.rel = 'stylesheet';
l.href = url('p {{ color: rgb(1, 2, 3) }}', 'text/css');
document.head.append(l);
fetch('/p.png').then((r) => r.blob()).then((b) => {{ i.src = URL.createObjectURL(b); }});
</script>"#
            ),
        ),
        route("/p.png", "image/png", "", "").bytes(PNG),
    ]);
    let mut h = open_port(port);
    h.wait_js("out.script", "ran");
    h.wait_js("typeof out.fetch + typeof out.raced", "stringstring");
    assert_eq!(h.js("out.form"), "true");
    assert_eq!(h.js("out.fetch"), "200 text/plain body");
    assert_eq!(h.js("out.raced"), "once");
    for name in ["post", "foreign", "revoked"] {
        h.wait_js(&format!("out.{name}"), "TypeError: Failed to fetch");
    }
    h.wait_js("getComputedStyle(p).color", "rgb(1, 2, 3)");
    h.wait_js("i.naturalWidth > 0", "true");
    // another origin can neither load nor open it
    let url = h.js("text");
    let (other, _) = serve(vec![route("/", "text/html", "", "<!doctype html>")]);
    let mut b = open_port(other);
    b.js(&format!(
        "window.out = ''; fetch({url:?}).catch((e) => {{ out = e.name; }}); 1"
    ));
    b.wait_js("out", "TypeError");
    let home = b.url();
    b.js(&format!("location.href = {url:?}; 1"));
    b.run_for(Duration::from_millis(50));
    assert_eq!(b.url(), home);
}

#[test]
fn blob_urls_end_with_their_page() {
    let mut h = H::open(&[
        (
            "index.html",
            "<!doctype html><script>const u = URL.createObjectURL(new Blob(['x']));</script>",
        ),
        ("next.html", "<!doctype html>"),
    ]);
    let url = cs_net::url::Url::parse(&h.js("u")).unwrap();
    let client = h.engine.shared.client.clone();
    assert!(client.blobs.is_live(&url));
    let next = format!("file://{}/next.html", h.dir.display());
    h.tab.navigate(&next);
    h.wait("the next page", |h| {
        h.url() == next && h.core.borrow().is_settled()
    });
    assert!(!client.blobs.is_live(&url));
}

#[test]
fn downloads_stay_in_the_download_directory() {
    let dir = fixture(&[]);
    let opts = NativeOptions {
        download_dir: dir.join("a/b"),
        ..NativeOptions::default()
    };
    let (port, _) = serve(vec![
        route(
            "/",
            "text/html",
            "",
            "<!doctype html><a id=a>save</a><a id=e href='/x/..%2f..%2fevil.bin'>x</a>",
        ),
        route(
            "/x/..%2f..%2fevil.bin",
            "application/octet-stream",
            "",
            "evil",
        ),
    ]);
    let url = format!("http://127.0.0.1:{port}/");
    let mut h = H::open_url(&url, dir.clone(), opts);
    // the usual way to let a user save something a page made
    h.js("a.href = URL.createObjectURL(new Blob(['mine'])); a.download = '../.note\\u202etxt.exe'; a.click(); URL.revokeObjectURL(a.href); 1");
    let saved = |h: &H| {
        let mut files: Vec<String> = std::fs::read_dir(h.dir.join("a/b"))
            .map(|d| {
                d.flatten()
                    .map(|f| f.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        files.sort();
        files
    };
    let asked = |h: &H| {
        h.events.iter().find_map(|e| match e {
            cs_api::TabEvent::Dialog(d) if d.kind == cs_api::DialogKind::Download => Some(d.id),
            _ => None,
        })
    };
    h.wait("the question", |h| asked(h).is_some());
    assert!(saved(&h).is_empty(), "written before the answer");
    let id = asked(&h).unwrap();
    h.tab
        .respond_dialog(id, cs_api::DialogResponse::Accept(None));
    h.wait("the file", |h| saved(h) == ["_note_txt.exe"]);
    assert_eq!(h.url(), url, "saving doesn't leave the page");
    assert_eq!(
        std::fs::read(dir.join("a/b/_note_txt.exe")).unwrap(),
        b"mine"
    );
    h.events.clear();
    h.click("#e");
    h.wait("the second question", |h| asked(h).is_some());
    let id = asked(&h).unwrap();
    h.tab
        .respond_dialog(id, cs_api::DialogResponse::Accept(None));
    h.wait("the second file", |h| {
        saved(h) == ["_note_txt.exe", "evil.bin"]
    });
    assert!(!dir.join("evil.bin").exists());
}

#[test]
fn crypto_random_values() {
    let mut h = H::open(&[("index.html", "<!doctype html>")]);
    let e = |code: &str| {
        format!("(() => {{ try {{ return String({code}); }} catch (e) {{ return e.name; }} }})()")
    };
    assert_eq!(
        h.js("const a = new Uint32Array(64); crypto.getRandomValues(a) === a"),
        "true"
    );
    // (all but certainly)
    assert_eq!(h.js("new Set(a).size > 60 && new Set(crypto.getRandomValues(new Uint8Array(65536))).size === 256"), "true");
    // only the view's own part of the buffer changes
    assert_eq!(h.js("const b = new ArrayBuffer(64); crypto.getRandomValues(new BigInt64Array(b, 8, 4)); const v = [...new Uint8Array(b)]; [v.slice(0, 8), v.slice(40)].flat().every((x) => x === 0) && v.slice(8, 40).some((x) => x !== 0)"), "true");
    assert_eq!(
        h.js(&e("crypto.getRandomValues(new Float32Array(1))")),
        "TypeMismatchError"
    );
    assert_eq!(
        h.js(&e("crypto.getRandomValues(new Uint8Array(65537))")),
        "QuotaExceededError"
    );
    assert_eq!(h.js(&e("crypto.getRandomValues([1])")), "TypeError");
    assert_eq!(h.js("/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(crypto.randomUUID()) && crypto.randomUUID() !== crypto.randomUUID()"), "true");
}

/// A response with a header that is not allowed fails the request; it must
/// not leave the script waiting.
#[test]
fn malformed_response_headers_are_network_errors() {
    let port = serve_raw(|line, s| {
        let header = match line {
            "GET /name" => "x bad: 1",
            "GET /value" => "x-bad: a\0b",
            "GET /good" => "x-good: \ta b ",
            _ => {
                return page(
                    s,
                    r#"
const get = (u) => fetch(u).then((r) => r.headers.get('x-good'), (e) => e.name);
t('all', Promise.all(['/name', '/value', '/good'].map(get)).then((r) => r.join('|')));"#,
                )
            }
        };
        let _ = write!(
            s,
            "HTTP/1.1 200 OK\r\n{header}\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
        );
    });
    let url = format!("http://127.0.0.1:{port}/");
    let mut h = H::open_url(&url, fixture(&[]), NativeOptions::default());
    h.wait_js("out.all", "TypeError|TypeError|a b");
}

/// While the parser waits for a script, what comes after it is loaded; each
/// file once, and still checked for the element that gets it.
#[test]
fn a_waiting_parser_loads_ahead() {
    const AFTER: &[&str] = &["/b.js", "/c.js", "/d.css", "/evil.js"];
    const PAGE: &str = "<!doctype html><script>out = []</script><script src=a.js></script>\
        <script src=b.js></script><script src=c.js defer></script>\
        <script src=evil.js integrity='sha256-AAAA'></script>\
        <template><script src=never.js></script></template>\
        <link rel=stylesheet href=d.css><p id=p>x</p>";
    let asked = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let log = asked.clone();
    let port = serve_raw(move |line, s| {
        let path = line.trim_start_matches("GET ");
        log.lock().unwrap().push(path.into());
        let (ty, body) = match path {
            "/" => ("text/html", PAGE.into()),
            "/a.js" => {
                // it comes only once the others were asked for
                let start = Instant::now();
                let all = || {
                    AFTER
                        .iter()
                        .all(|p| log.lock().unwrap().iter().any(|l| l == p))
                };
                while !all() && start.elapsed() < Duration::from_secs(5) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                ("text/javascript", format!("out.push('a', {})", all()))
            }
            "/d.css" => ("text/css", "p { color: rgb(1, 2, 3) }".into()),
            _ => ("text/javascript", format!("out.push('{path}')")),
        };
        let n = body.len();
        let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: {ty}\r\nCache-Control: no-store\r\nContent-Length: {n}\r\nConnection: close\r\n\r\n{body}");
    });
    let mut h = H::open_url(
        &format!("http://127.0.0.1:{port}/"),
        fixture(&[]),
        NativeOptions::default(),
    );
    assert_eq!(h.js("out.join()"), "a,true,/b.js,/c.js");
    let color = h.js("getComputedStyle(document.getElementById('p')).color");
    assert_eq!(color, "rgb(1, 2, 3)");
    let mut asked = asked.lock().unwrap().clone();
    asked.retain(|p| p != "/favicon.ico");
    asked.sort();
    let want = ["/", "/a.js", "/b.js", "/c.js", "/d.css", "/evil.js"];
    assert_eq!(asked, want);
}

/// A module that exports `f`, which returns 42. Its bytes are ASCII, so
/// they can be sent in a string body.
const WASM_F_42: &str = "\0asm\x01\0\0\0\x01\x05\x01\x60\x00\x01\x7f\x03\x02\x01\x00\x07\x05\x01\x01\x66\x00\x00\x0a\x06\x01\x04\x00\x41\x2a\x0b";

#[test]
fn wasm_streams_compile_and_instantiate_from_fetch_responses() {
    let (port, _) = serve(vec![
        route(
            "/",
            "text/html",
            "",
            &format!(
                r#"<!doctype html><script>{OUT}
t('ok', WebAssembly.instantiateStreaming(fetch('/m.wasm')).then((r) => r.instance.exports.f()));
t('mime', WebAssembly.compileStreaming(fetch('/plain.wasm')).then(() => 'loaded'));
t('status', WebAssembly.compileStreaming(fetch('/missing.wasm')).then(() => 'loaded'));
t('arg', WebAssembly.compileStreaming(5).then(() => 'loaded'));
</script>"#
            ),
        ),
        route("/m.wasm", "application/wasm", "", WASM_F_42),
        route("/plain.wasm", "text/plain", "", WASM_F_42),
        route("/missing.wasm", "application/wasm", "", WASM_F_42).status(404),
    ]);
    let mut h = open_port(port);
    h.wait_js("Object.keys(out).length", "4");
    assert_eq!(h.js("out.ok"), "42");
    assert!(h.js("out.mime").starts_with("TypeError"));
    assert!(h.js("out.status").starts_with("TypeError"));
    assert!(h.js("out.arg").starts_with("TypeError"));
}
