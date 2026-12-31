//! Headless tests of the native engine with JavaScript: fixture pages are
//! loaded from a temp directory, pumped until settled, inspected through
//! the console's `eval_js` path and driven with synthetic input.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cs_api::{
    Engine, Key, KeyInput, Modifiers, MouseButton, MouseInput, MouseKind, Tab, TabEvent, Viewport,
    Waker,
};

use crate::tab::TabCore;
use crate::{NativeEngine, NativeOptions, NativeTab};

mod asking;
mod canvas;
mod components;
mod computed;
mod events;
mod forms;
mod frames;
mod idb;
mod lists;
mod login;
mod media;
mod messaging;
mod motion;
mod nodes;
mod policy;
mod repaint;
mod selection;
mod shadow;
mod sockets;
mod streaming;
mod webgl;
mod workers;
mod xml;

struct H {
    engine: NativeEngine,
    core: Rc<RefCell<TabCore>>,
    tab: NativeTab,
    events: Vec<TabEvent>,
    dir: PathBuf,
}

fn fixture(files: &[(&str, &str)]) -> PathBuf {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let k = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("cs-native-js-{}-{k}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (name, body) in files {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    dir
}

/// A request a test server received.
#[derive(Clone, Debug)]
struct Hit {
    /// "METHOD path"
    line: String,
    /// The request head, lower-cased.
    headers: String,
    body: String,
}

/// What a test server saw, in order.
type Seen = Arc<std::sync::Mutex<Vec<Hit>>>;

/// One response of a test server.
#[derive(Clone)]
struct Route {
    /// A path ("/x": any method) or "METHOD /x".
    key: &'static str,
    status: u16,
    ty: &'static str,
    /// Extra header lines, each ending in `\r\n`.
    extra: String,
    body: Vec<u8>,
}

/// A 200 response.
fn route(key: &'static str, ty: &'static str, extra: &str, body: &str) -> Route {
    Route {
        key,
        status: 200,
        ty,
        extra: extra.to_string(),
        body: body.as_bytes().to_vec(),
    }
}

impl Route {
    fn status(mut self, status: u16) -> Route {
        self.status = status;
        self
    }

    /// A body that isn't UTF-8.
    fn bytes(mut self, body: &[u8]) -> Route {
        self.body = body.to_vec();
        self
    }
}

/// A loopback listener and its port (bind first when routes need to name
/// each other's ports).
fn bind() -> (std::net::TcpListener, u16) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

/// Serve `routes` on `listener`, recording every request.
fn serve_on(listener: std::net::TcpListener, routes: Vec<Route>) -> Seen {
    serve_with(listener, move |hit| {
        let path = hit.line.split(' ').nth(1);
        let found = routes.iter().find(|r| r.key == hit.line);
        found
            .or_else(|| routes.iter().find(|r| Some(r.key) == path))
            .cloned()
    })
}

/// Serve what `answer` makes of each request (None: 404), recording them.
fn serve_with(
    listener: std::net::TcpListener,
    answer: impl Fn(&Hit) -> Option<Route> + Send + 'static,
) -> Seen {
    use std::io::{Read, Write};
    let seen: Seen = Arc::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut s = stream;
            let mut buf = Vec::new();
            let mut chunk = [0u8; 2048];
            let end = loop {
                if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break i + 4;
                }
                match s.read(&mut chunk) {
                    Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
                    _ => break buf.len(),
                }
            };
            let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
            let len = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            while buf.len() < end + len {
                match s.read(&mut chunk) {
                    Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            let first = String::from_utf8_lossy(&buf[..end]).into_owned();
            let mut first = first.lines().next().unwrap_or("").split_whitespace();
            let method = first.next().unwrap_or("").to_string();
            let path = first.next().unwrap_or("/").to_string();
            let line = format!("{method} {path}");
            let hit = Hit {
                line,
                headers: head,
                body: String::from_utf8_lossy(&buf[end.min(buf.len())..]).into_owned(),
            };
            let found = answer(&hit);
            log.lock().unwrap().push(hit);
            let resp = match found {
                Some(r) => {
                    let mut out = format!(
                        "HTTP/1.1 {} X\r\nContent-Type: {}\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n",
                        r.status,
                        r.ty,
                        r.extra,
                        r.body.len()
                    )
                    .into_bytes();
                    out.extend_from_slice(&r.body);
                    out
                }
                None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_vec(),
            };
            let _ = s.write_all(&resp);
        }
    });
    seen
}

/// A tiny HTTP server on a loopback port. Two of them are two origins.
fn serve(routes: Vec<Route>) -> (u16, Seen) {
    let (listener, port) = bind();
    (port, serve_on(listener, routes))
}

/// The first request `what` ("METHOD path") a server saw.
fn hit(seen: &Seen, what: &str) -> Hit {
    let s = seen.lock().unwrap();
    s.iter()
        .find(|h| h.line == what)
        .cloned()
        .unwrap_or_else(|| {
            panic!(
                "no request {what}: {:?}",
                s.iter().map(|h| &h.line).collect::<Vec<_>>()
            )
        })
}

impl H {
    fn open(files: &[(&str, &str)]) -> H {
        Self::open_with(files, NativeOptions::default())
    }

    fn open_with(files: &[(&str, &str)], opts: NativeOptions) -> H {
        let dir = fixture(files);
        let url = format!("file://{}/{}", dir.display(), files[0].0);
        let opts = NativeOptions {
            file_access: true,
            ..opts
        };
        Self::open_url(&url, dir, opts)
    }

    /// Load `url` (e.g. from a test server); `dir` is removed on drop.
    fn open_url(url: &str, dir: PathBuf, opts: NativeOptions) -> H {
        Self::open_in(NativeEngine::new(opts, Arc::new(|| {})), url, dir)
    }

    fn open_in(mut engine: NativeEngine, url: &str, dir: PathBuf) -> H {
        let vp = Viewport {
            width: 800,
            height: 600,
            scale: 1.0,
        };
        let core = Rc::new(RefCell::new(TabCore::new(engine.shared.clone(), vp)));
        engine.tabs.push(Rc::downgrade(&core));
        let mut tab = NativeTab::new(core.clone());
        tab.navigate(url);
        let mut h = H {
            engine,
            core,
            tab,
            events: Vec::new(),
            dir,
        };
        h.wait("page to settle", |h| h.core.borrow().is_settled());
        h
    }

    fn pump(&mut self) {
        self.engine.pump();
        let ev = self.tab.poll_events();
        self.events.extend(ev);
    }

    fn wait(&mut self, what: &str, cond: impl Fn(&H) -> bool) {
        let start = Instant::now();
        loop {
            self.pump();
            if cond(self) {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "timed out waiting for {what}; console: {:?}",
                self.console()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Pump for a while (timers, frames).
    fn run_for(&mut self, d: Duration) {
        let start = Instant::now();
        while start.elapsed() < d {
            self.pump();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn eval(&mut self, code: &str) -> Result<String, String> {
        let id = self.tab.eval_js(code);
        let start = Instant::now();
        loop {
            self.pump();
            for e in &self.events {
                if let TabEvent::JsResult { id: i, result } = e {
                    if *i == id {
                        return result.clone();
                    }
                }
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "no result for {code}"
            );
        }
    }

    fn js(&mut self, code: &str) -> String {
        self.eval(code)
            .unwrap_or_else(|e| panic!("{code}: {e}\nconsole: {:?}", self.console()))
    }

    /// Another tab of the same engine, loading `url`.
    fn open_tab(&mut self, url: &str) -> NativeTab {
        let vp = Viewport {
            width: 800,
            height: 600,
            scale: 1.0,
        };
        let core = Rc::new(RefCell::new(TabCore::new(self.engine.shared.clone(), vp)));
        self.engine.tabs.push(Rc::downgrade(&core));
        let mut tab = NativeTab::new(core.clone());
        tab.navigate(url);
        let start = Instant::now();
        while !core.borrow().is_settled() {
            self.pump();
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "{url} didn't load"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        tab
    }

    /// Evaluate `code` in `tab` (one made by `open_tab`).
    fn js_in(&mut self, tab: &mut NativeTab, code: &str) -> String {
        let id = tab.eval_js(code);
        let start = Instant::now();
        loop {
            self.pump();
            for e in tab.poll_events() {
                if let TabEvent::JsResult { id: i, result } = e {
                    if i == id {
                        return result.unwrap_or_else(|e| panic!("{code}: {e}"));
                    }
                }
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "no result for {code}"
            );
        }
    }

    /// Pump until `code` evaluates to `want` in `tab`.
    fn wait_js_in(&mut self, tab: &mut NativeTab, code: &str, want: &str) {
        let start = Instant::now();
        loop {
            let got = self.js_in(tab, code);
            if got == want {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "{code}: wanted {want}, still {got}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Pump until the JavaScript expression `code` evaluates to `want`.
    fn wait_js(&mut self, code: &str, want: &str) {
        let start = Instant::now();
        loop {
            let got = self.js(code);
            if got == want {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "{code}: wanted {want}, still {got}; console: {:?}",
                self.console()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn console(&self) -> Vec<String> {
        self.events
            .iter()
            .filter_map(|e| {
                if let TabEvent::Console { message, .. } = e {
                    Some(message.clone())
                } else {
                    None
                }
            })
            .collect()
    }

    fn mouse(&mut self, kind: MouseKind, x: f32, y: f32, count: u32) {
        let ev = MouseInput {
            kind,
            x,
            y,
            mods: Modifiers::NONE,
            click_count: count,
            buttons: if matches!(kind, MouseKind::Down(_)) {
                1
            } else {
                0
            },
        };
        self.tab.mouse(&ev);
        self.pump();
    }

    /// Click the centre of the first element matching `sel`.
    fn click(&mut self, sel: &str) {
        let at = self.js(&format!("(() => {{ const r = document.querySelector({sel:?}).getBoundingClientRect(); return (r.left + r.width / 2) + ',' + (r.top + r.height / 2); }})()"));
        let (x, y) = at
            .split_once(',')
            .map(|(a, b)| (a.parse::<f32>().unwrap(), b.parse::<f32>().unwrap()))
            .unwrap();
        self.mouse(MouseKind::Move, x, y, 0);
        self.mouse(MouseKind::Down(MouseButton::Left), x, y, 1);
        self.mouse(MouseKind::Up(MouseButton::Left), x, y, 1);
    }

    fn key(&mut self, key: Key) {
        self.tab.key(&KeyInput::new(key));
        self.pump();
    }

    fn url(&self) -> String {
        self.tab.url()
    }
}

impl Drop for H {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn scripts_run_in_document_order() {
    let mut h = H::open(&[
        (
            "index.html",
            r#"<!doctype html><title>t</title>
<script>var log = ['inline ' + document.readyState];</script>
<script src="a.js"></script>
<script defer src="d.js"></script>
<script>log.push('after a: ' + (typeof fromA));</script>
<p id=p1>one</p>
<script>document.write('<p id=w>written ' + document.getElementsByTagName('p').length + '</p>'); document.write('<i>second write</i>');</script>
<script type="module">log.push('module ran');</script>
<script type="application/json" id=data>{"x": 1}</script>
<script>
document.addEventListener('DOMContentLoaded', () => log.push('DOMContentLoaded ' + document.readyState));
window.addEventListener('load', () => log.push('load ' + document.readyState));
</script>
<p>end</p>"#,
        ),
        (
            "a.js",
            "var fromA = 1; log.push('a.js ' + document.currentScript.getAttribute('src'));",
        ),
        (
            "d.js",
            "log.push('deferred sees ' + document.querySelectorAll('p').length + ' paragraphs');",
        ),
    ]);
    h.wait("load", |h| h.core.borrow().load_fired());
    assert_eq!(
        h.js("log.join(' | ')"),
        "inline loading | a.js a.js | after a: number | deferred sees 3 paragraphs | module ran | DOMContentLoaded interactive | load complete"
    );
    assert_eq!(
        h.js("document.getElementById('w').textContent"),
        "written 1"
    );
    assert_eq!(
        h.js("document.getElementById('w').nextElementSibling.tagName"),
        "I"
    );
    assert_eq!(
        h.js("JSON.parse(document.getElementById('data').textContent).x"),
        "1"
    );
}

#[test]
fn dom_changes_are_rendered() {
    let mut h = H::open(&[(
        "index.html",
        r#"<body><ul id=list></ul><script>
for (const t of ['alpha', 'beta']) { const li = document.createElement('li'); li.textContent = t; document.getElementById('list').appendChild(li); }
document.body.insertAdjacentHTML('beforeend', '<p class="note big">from <b>innerHTML</b></p>');
</script></body>"#,
    )]);
    let dump = h.core.borrow().layout_dump();
    assert!(
        dump.contains("\"alpha\"") && dump.contains("\"beta\"") && dump.contains("\"innerHTML\""),
        "{dump}"
    );
    h.js("document.querySelector('.note').remove(); document.getElementById('list').firstChild.textContent = 'gamma'");
    h.wait("relayout", |h| {
        !h.core.borrow().layout_dump().contains("\"alpha\"")
    });
    let dump = h.core.borrow().layout_dump();
    assert!(
        dump.contains("\"gamma\"") && !dump.contains("innerHTML"),
        "{dump}"
    );
}

#[test]
fn dom_api_basics() {
    let mut h = H::open(&[(
        "index.html",
        r#"<div id=a class="x y" data-user-id="7" style="color: red; margin: 1px"><span>s1</span><span class=k>s2</span>text</div>"#,
    )]);
    let a = "document.getElementById('a')";
    assert_eq!(
        h.js(&format!(
            "{a}.querySelectorAll('span').length + ',' + {a}.querySelector('.k').textContent"
        )),
        "2,s2"
    );
    assert_eq!(
        h.js(&format!(
            "{a}.classList.contains('y') + ',' + {a}.classList.length"
        )),
        "true,2"
    );
    h.js(&format!(
        "{a}.classList.add('z'); {a}.classList.remove('x'); {a}.classList.toggle('w')"
    ));
    assert_eq!(h.js(&format!("{a}.className")), "y z w");
    // a list that is held on to follows the attribute
    h.js(&format!(
        "window.l = {a}.classList; {a}.className = 'p q p'"
    ));
    assert_eq!(
        h.js(&format!(
            "[l.length, l.contains('y'), l.contains('q'), {a}.classList[1], {a}.classList[2], l.value].join()"
        )),
        "2,false,true,q,,p q p"
    );
    h.js(&format!("{a}.className = 'y z w'; {a}.inert = true"));
    assert_eq!(h.js(&format!("{a}.hasAttribute('inert')")), "true");
    h.js(&format!("'use strict'; {a}.inert = false"));
    assert_eq!(h.js(&format!("{a}.hasAttribute('inert')")), "false");
    assert_eq!(h.js(&format!("{a}.dataset.userId")), "7");
    h.js(&format!("{a}.dataset.fresh = 'yes'"));
    assert_eq!(h.js(&format!("{a}.getAttribute('data-fresh')")), "yes");
    assert_eq!(
        h.js(&format!("{a}.style.color + ',' + {a}.style.margin")),
        "red,1px"
    );
    h.js(&format!(
        "{a}.style.backgroundColor = 'blue'; {a}.style.color = ''"
    ));
    assert_eq!(
        h.js(&format!("{a}.getAttribute('style')")),
        "margin: 1px; background-color: blue;"
    );
    assert_eq!(
        h.js(&format!(
            "{a}.childNodes.length + ',' + {a}.children.length + ',' + {a}.lastChild.nodeType"
        )),
        "3,2,3"
    );
    assert_eq!(
        h.js(&format!(
            "{a} === document.querySelector('#a') && {a}.firstChild.parentNode === {a}"
        )),
        "true"
    );
    assert_eq!(
        h.js("document.body.innerHTML.length > 10 && document.documentElement.tagName"),
        "HTML"
    );
    assert_eq!(
        h.js("[...document.querySelectorAll('span')].map(s => s.matches('.k')).join()"),
        "false,true"
    );
    assert_eq!(h.js("document.querySelector('.k').closest('div').id"), "a");
    let err = h.eval("document.querySelector('!!')").unwrap_err();
    assert!(err.contains("SyntaxError"), "{err}");
    assert_eq!(h.js("document.createElement('div') instanceof HTMLDivElement && document.createTextNode('x') instanceof Text"), "true");
    assert_eq!(
        h.js("try { document.body.appendChild(document.documentElement) } catch (e) { e.name }"),
        "HierarchyRequestError"
    );
    assert_eq!(h.js("getComputedStyle(document.getElementById('a')).backgroundColor + ' ' + getComputedStyle(document.getElementById('a')).color"), "rgb(0, 0, 255) rgb(0, 0, 0)");
    assert_eq!(
        h.js("getComputedStyle(document.querySelector('span')).display"),
        "inline"
    );
    assert_eq!(h.js("(() => { const r = document.getElementById('a').getBoundingClientRect(); return r.width > 100 && r.height > 5 })()"), "true");
    assert_eq!(h.js("innerWidth + 'x' + innerHeight"), "800x600");
    assert_eq!(
        h.js("new URL('../x?a=1#h', 'https://e.com/p/q').href"),
        "https://e.com/x?a=1#h"
    );
    assert_eq!(
        h.js("new URLSearchParams('a=1&b=2&a=3').getAll('a').join()"),
        "1,3"
    );
    assert_eq!(h.js("atob(btoa('hello'))"), "hello");
    assert_eq!(
        h.js("location.protocol + typeof navigator.userAgent"),
        "file:string"
    );
}

#[test]
fn clicks_dispatch_events_and_default_actions() {
    let mut h = H::open(&[
        (
            "index.html",
            r#"<body style="margin:0">
<button id=b style="width:200px;height:40px" onclick="log.push('inline ' + event.type)">count</button>
<div id=outer><a id=link href="other.html" style="display:block;height:30px">go</a></div>
<a id=real href="other.html">real link</a>
<script>
var log = [], n = 0;
document.getElementById('b').addEventListener('click', e => { n++; const r = e.target.getBoundingClientRect(); log.push('listener ' + (Math.abs(e.clientX - (r.left + r.width / 2)) < 1) + ' ' + e.isTrusted); });
document.getElementById('outer').addEventListener('click', e => { log.push('capture ' + e.eventPhase); }, true);
document.getElementById('outer').addEventListener('click', e => { log.push('bubble ' + e.target.id); e.preventDefault(); });
document.addEventListener('mousedown', e => log.push('down ' + e.button));
</script>"#,
        ),
        ("other.html", "<title>other</title>other page"),
    ]);
    h.click("#b");
    assert_eq!(h.js("n"), "1");
    assert_eq!(
        h.js("log.join(' | ')"),
        "down 0 | inline click | listener true true"
    );
    h.js("log.length = 0");
    h.click("#link");
    h.run_for(Duration::from_millis(50));
    assert_eq!(h.js("log.join(' | ')"), "down 0 | capture 1 | bubble link");
    assert!(
        h.url().ends_with("index.html"),
        "prevented link navigated: {}",
        h.url()
    );
    // el.click() runs listeners too
    h.js("document.getElementById('b').click()");
    assert_eq!(h.js("n"), "2");
    // an unprevented link navigates
    h.click("#real");
    h.wait("navigation", |h| {
        h.url().ends_with("other.html") && h.core.borrow().is_settled()
    });
    assert_eq!(h.tab.title(), "other");
}

#[test]
fn dataset_is_live_both_ways() {
    let mut h = H::open(&[(
        "index.html",
        r#"<div id=a data-user-id="7" data-x="1" title=t></div><script>var a = document.getElementById('a'), d = a.dataset;</script>"#,
    )]);
    // reads, `in`, keys and descriptors come from the attributes
    assert_eq!(
        h.js("d.userId + d.x + ('userId' in d) + ('user-id' in d) + ('title' in d)"),
        "71truefalsefalse"
    );
    assert_eq!(
        h.js("Object.keys(d).join() + '|' + JSON.stringify(d)"),
        r#"userId,x|{"userId":"7","x":"1"}"#
    );
    assert_eq!(
        h.js("var p = Object.getOwnPropertyDescriptor(d, 'x'); [p.value, p.writable, p.enumerable, p.configurable].join()"),
        "1,true,true,true"
    );
    assert_eq!(h.js("Object.getOwnPropertySymbols(d).length + ',' + (d instanceof DOMStringMap) + ',' + (a.dataset === d)"), "0,true,true");
    // a new key is an attribute at once, not at the end of the task
    assert_eq!(
        h.js("d.newKey = 5; d.fooBarBaz = 'z'; a.getAttribute('data-new-key') + a.getAttribute('data-foo-bar-baz') + d.newKey"),
        "5z5"
    );
    assert_eq!(h.js("Object.defineProperty(d, 'viaDefine', { value: 'v' }); a.getAttribute('data-via-define')"), "v");
    assert_eq!(
        h.js("Reflect.defineProperty(d, 'acc', { get() { return 1; } })"),
        "false"
    );
    // attributes show up at once too
    assert_eq!(
        h.js("a.setAttribute('data-late', 'L'); d.late + Object.keys(d).length"),
        "L6"
    );
    assert_eq!(
        h.js("a.removeAttribute('data-late'); String(d.late) + ('late' in d)"),
        "undefinedfalse"
    );
    // delete removes the attribute; unknown names are left alone
    assert_eq!(
        h.js("delete d.userId; String(a.getAttribute('data-user-id')) + ('userId' in d)"),
        "nullfalse"
    );
    assert_eq!(h.js("delete d.nothing"), "true");
    // the spec's name rules
    assert_eq!(
        h.js("try { d['foo-bar'] = 1; 'set' } catch (e) { e.name + ':' + (e instanceof DOMException) + ':' + a.hasAttribute('data-foo-bar') }"),
        "SyntaxError:true:false"
    );
    assert_eq!(h.js("d['foo-1'] = 'n'; d.Upper = 'u'; a.getAttribute('data-foo-1') + a.getAttribute('data--upper') + d['foo-1'] + d.Upper"), "nunu");
    assert_eq!(
        h.js("try { d['a b'] = 1; 'set' } catch (e) { e.name }"),
        "InvalidCharacterError"
    );
    assert_eq!(
        h.js("a.setAttribute('data-', 'empty'); d[''] + Object.keys(d).includes('')"),
        "emptytrue"
    );
    // [LegacyOverrideBuiltIns]: a data attribute shadows Object.prototype
    assert_eq!(h.js("typeof d.toString + ',' + (d.toString = 'ts', a.getAttribute('data-to-string')) + ',' + d.toString"), "function,ts,ts");
    // values are strings; the map can't be frozen
    assert_eq!(h.js("d.n = 12; typeof d.n"), "string");
    assert_eq!(
        h.js("try { Object.freeze(d); 'frozen' } catch (e) { e.name }"),
        "TypeError"
    );
    // a dataset through the prototype chain does not write attributes
    assert_eq!(h.js("var o = Object.create(d); o.inherited = 1; a.hasAttribute('data-inherited') + ',' + o.hasOwnProperty('inherited')"), "false,true");
}

#[test]
fn window_named_properties() {
    let mut h = H::open(&[(
        "index.html",
        r#"<div id=box>b</div><form name=f1></form><img name=pic><img name=dup><p id=dup></p><iframe name=fr></iframe>
<span name=notnamed></span><div id=alert></div><div id=addEventListener></div><div id=declared></div><div id=locked></div>
<script>var declared = 'var wins'; let locked = 'let wins';</script>"#,
    )]);
    assert_eq!(
        h.js("box === document.getElementById('box') && window.box === box && 'box' in window"),
        "true"
    );
    assert_eq!(
        h.js("f1.tagName + pic.tagName + typeof notnamed + (fr === document.querySelector('iframe').contentWindow)"),
        "FORMIMGundefinedtrue"
    );
    assert_eq!(
        h.js(
            "dup instanceof HTMLCollection && dup.length === 2 && dup[0].tagName + dup[1].tagName"
        ),
        "IMGP"
    );
    // real properties and variables win
    assert_eq!(
        h.js("typeof alert + typeof addEventListener + declared + locked"),
        "functionfunctionvar winslet wins"
    );
    // not own properties of window, but of the WindowProperties object
    assert_eq!(
        h.js("var wp = Object.getPrototypeOf(Window.prototype); window.hasOwnProperty('box') + ',' + wp.hasOwnProperty('box') + ',' + Object.prototype.toString.call(wp) + ',' + (Object.getPrototypeOf(wp) === EventTarget.prototype)"),
        "false,true,[object WindowProperties],true"
    );
    assert_eq!(h.js("var p = Object.getOwnPropertyDescriptor(wp, 'box'); p.writable + ',' + p.enumerable + ',' + p.configurable"), "true,false,true");
    assert_eq!(
        h.js("Object.getOwnPropertyNames(wp).slice(0, 4).join()"),
        "box,f1,pic,dup"
    );
    assert_eq!(h.js("Reflect.defineProperty(wp, 'x', { value: 1 }) + ',' + delete wp.box + ',' + Reflect.setPrototypeOf(wp, null)"), "false,false,false");
    // live: new and removed elements, renamed ids
    assert_eq!(h.js("typeof later"), "undefined");
    assert_eq!(h.js("var e = document.createElement('b'); e.id = 'later'; document.body.append(e); later === e"), "true");
    assert_eq!(
        h.js("e.id = 'renamed'; typeof later + (renamed === e)"),
        "undefinedtrue"
    );
    assert_eq!(h.js("e.remove(); typeof renamed"), "undefined");
    // an assignment makes an own property that shadows the element
    assert_eq!(
        h.js("box = 5; box + ',' + window.hasOwnProperty('box')"),
        "5,true"
    );
    assert_eq!(h.js("delete window.box; box.id"), "box");
    // unknown names still throw
    assert_eq!(
        h.js("try { nosuchname; 'found' } catch (e) { e.name }"),
        "ReferenceError"
    );
}

#[test]
fn storage_named_properties_are_live() {
    let mut h = H::open(&[("index.html", "<p>s</p>")]);
    let st = "sessionStorage";
    assert_eq!(
        h.js(&format!(
            "{st}.a = 1; {st}.getItem('a') + ',' + {st}.length + ',' + typeof {st}.a"
        )),
        "1,1,string"
    );
    assert_eq!(
        h.js(&format!(
            "delete {st}.a; String({st}.getItem('a')) + ('a' in {st})"
        )),
        "nullfalse"
    );
    assert_eq!(
        h.js(&format!(
            "{st}.setItem('b', 'B'); {st}.b + ('b' in {st}) + Object.keys({st}).join()"
        )),
        "Btrueb"
    );
    // built-ins stay visible; assigning to them stores an item
    assert_eq!(
        h.js(&format!(
            "{st}.setItem('key', 'k'); typeof {st}.key + ',' + {st}.getItem('key')"
        )),
        "function,k"
    );
    assert_eq!(
        h.js(&format!(
            "{st}.length = 9; typeof {st}.length + ',' + {st}.getItem('length')"
        )),
        "number,9"
    );
    assert_eq!(
        h.js(&format!("var p = Object.getOwnPropertyDescriptor({st}, 'b'); p.value + p.enumerable + ',' + JSON.stringify(Object.getOwnPropertyDescriptor({st}, 'key'))")),
        "Btrue,undefined"
    );
    assert_eq!(h.js(&format!("Object.getOwnPropertySymbols({st}).length + ',' + ({st} instanceof Storage) + ',' + ({st} === window.sessionStorage)")), "0,true,true");
    assert_eq!(
        h.js(&format!(
            "{st}.clear(); Object.keys({st}).length + ',' + String({st}.b)"
        )),
        "0,undefined"
    );
}

/// Only [`Engine::pump`] runs the page. Asking a tab what is new ran it
/// too, so its scripts got three turns for every one of the browser's.
#[test]
fn only_pump_runs_the_page() {
    let mut h = H::open(&[("index.html", "<title>before</title>")]);
    h.js("setTimeout(() => document.title = 'after', 200); 0");
    std::thread::sleep(Duration::from_millis(300));
    h.tab.poll_events();
    h.tab.take_damage();
    assert_eq!(h.tab.title(), "before");
    h.wait("the timer", |h| h.tab.title() == "after");
}

#[test]
fn form_named_properties() {
    let mut h = H::open(&[(
        "index.html",
        r#"<form id=myform name=nm><input name=a value=1><input type=radio name=r value=x><input type=radio name=r value=y checked><input name=submit><input name=action value=act><input id=byid></form>
<form id=second></form><script>var f = document.forms.myform;</script>"#,
    )]);
    assert_eq!(h.js("f.a.value"), "1");
    assert_eq!(
        h.js(
            "f.elements.a === f.a && f.elements['a'] === f.a && f.elements.namedItem('a') === f.a"
        ),
        "true"
    );
    assert_eq!(
        h.js("f.elements.byid === document.getElementById('byid') && f.byid.id"),
        "byid"
    );
    assert_eq!(h.js("f[0] === f.a && f.length"), "6");
    assert_eq!(h.js("f.elements[0] === f.a"), "true");
    assert_eq!(
        h.js("f.r.length + f.r.value + f.elements.r.value + (f.r instanceof RadioNodeList)"),
        "2yytrue"
    );
    assert_eq!(h.js("f.elements.namedItem('r').value"), "y");
    assert_eq!(h.js("f.elements.namedItem('nope')"), "null");
    assert_eq!(h.js("String(f.nope)"), "undefined");
    // document.forms by id, name and index
    assert_eq!(h.js("document.forms.myform === f && document.forms['myform'] === f && document.forms.second.id"), "second");
    assert_eq!(
        h.js("document.forms[0] === f && document.forms.length"),
        "2"
    );
    // a control named like a built-in shadows it; built-ins still work
    assert_eq!(h.js("f.action.value + f.submit.name"), "actsubmit");
    assert_eq!(h.js("typeof f.reset + typeof f.id"), "functionstring");
    // live updates
    h.js("var i = document.createElement('input'); i.name = 'newname'; f.appendChild(i)");
    assert_eq!(
        h.js("f.elements.newname === i && f.newname === i && f.length"),
        "7"
    );
    h.js("i.remove()");
    assert_eq!(
        h.js("String(f.newname) + String(f.elements.newname)"),
        "undefinedundefined"
    );
    h.js("f.r.value = 'x'");
    assert_eq!(h.js("f.r.value"), "x");
    // a rename, and a control that joins from outside with form=
    assert_eq!(h.js("f.length + ' ' + String(f.elements.b)"), "6 undefined");
    h.js("f.a.name = 'b'");
    assert_eq!(h.js("f.b.value + String(f.elements.a)"), "1undefined");
    h.js("var o = document.createElement('input'); o.name = 'out'; document.body.appendChild(o)");
    assert_eq!(h.js("String(f.out)"), "undefined");
    h.js("o.setAttribute('form', 'myform')");
    assert_eq!(h.js("f.out === o && f.length"), "7");
    // a custom element that becomes a form's control once it is defined
    h.js("var c = document.createElement('x-c'); c.setAttribute('name', 'cc'); f.appendChild(c)");
    assert_eq!(h.js("f.length"), "7");
    h.js(
        "customElements.define('x-c', class extends HTMLElement { static formAssociated = true; })",
    );
    assert_eq!(h.js("f.length + ' ' + (f.cc === c)"), "8 true");
    // and one made after that, either way
    h.js("var d = document.createElement('x-c'); d.setAttribute('name', 'dd'); f.appendChild(d)");
    assert_eq!(h.js("f.length + ' ' + (f.dd === d)"), "9 true");
    h.js(
        "var e = new (customElements.get('x-c'))(); e.setAttribute('name', 'ee'); f.appendChild(e)",
    );
    assert_eq!(h.js("f.length + ' ' + (f.ee === e)"), "10 true");
}

#[test]
fn form_reset_restores_defaults() {
    let mut h = H::open(&[(
        "index.html",
        r#"<form id=f><input name=a value=1><input type=checkbox name=c checked><select name=s><option>x<option selected>y</select><textarea name=t>tt</textarea><input type=radio name=r value=1><input type=radio name=r value=2 checked></form><input name=out form=f value=o><form id=g><input name=b value=2></form><form id=h><input name=k value=k></form><script>var f = document.getElementById('f');</script>"#,
    )]);
    h.js("f.a.value = 'changed'; f.c.click(); f.s.selectedIndex = 0; f.t.value = 'new'; f.querySelectorAll('input[type=radio]')[0].click(); f.out.value = 'dirty'");
    assert_eq!(
        h.js("[f.a.value, f.c.checked, f.s.value, f.t.value, f.querySelectorAll('input[type=radio]')[0].checked, f.out.value].join('|')"),
        "changed|false|x|new|true|dirty"
    );
    h.js("f.reset()");
    assert_eq!(
        h.js("[f.a.value, f.c.checked, f.s.value, f.t.value, f.querySelectorAll('input[type=radio]')[0].checked, f.querySelectorAll('input[type=radio]')[1].checked, f.out.value].join('|')"),
        "1|true|y|tt|false|true|o"
    );
    // the reset event fires first and can see the old state; it can be cancelled
    h.js("var g = document.getElementById('g'), h = document.getElementById('h'); var seen = ''; g.addEventListener('reset', () => { seen = g.b.value; }); g.b.value = 'keep'; g.reset()");
    assert_eq!(h.js("seen + '/' + g.b.value"), "keep/2");
    h.js("h.addEventListener('reset', (e) => e.preventDefault()); h.k.value = 'kept'; h.reset()");
    assert_eq!(h.js("h.k.value"), "kept");
}

#[test]
fn clicking_a_reset_button_fires_a_cancelable_reset_event() {
    let mut h = H::open(&[(
        "index.html",
        r#"<body style="margin:0"><form id=f><input id=a name=a value=1><button id=b type=reset style="width:80px;height:30px">r</button><input id=i type=reset style="width:80px;height:30px"></form><button id=ext type=reset form=f style="width:80px;height:30px">e</button><form id=g onreset="log.push('onreset')"><input id=k name=k value=2><button id=gb type=reset style="width:80px;height:30px">r</button></form>
<script>
var log = [];
var f = document.getElementById('f'), g = document.getElementById('g');
f.addEventListener('reset', e => log.push('reset ' + e.cancelable + ' ' + f.a.value));
g.addEventListener('reset', e => { log.push('g reset'); e.preventDefault(); });
</script>"#,
    )]);
    // the button: the event is seen with the old values, then values reset
    h.js("f.a.value = 'x'");
    h.click("#b");
    assert_eq!(h.js("log.join('|')"), "reset true x");
    assert_eq!(h.js("f.a.value"), "1");
    // an <input type=reset>
    h.js("f.a.value = 'y'");
    h.click("#i");
    assert_eq!(
        h.js("log.join('|') + '/' + f.a.value"),
        "reset true x|reset true y/1"
    );
    // a button outside the form, associated with form=
    h.js("f.a.value = 'z'");
    h.click("#ext");
    assert_eq!(h.js("log.length + ' ' + f.a.value"), "3 1");
    // a canceled reset event leaves the form alone
    h.js("g.k.value = 'kept'");
    h.click("#gb");
    assert_eq!(
        h.js("g.k.value + ' ' + log[log.length - 1]"),
        "kept g reset"
    );
    assert_eq!(
        h.js("log.includes('onreset')"),
        "true",
        "the onreset attribute runs"
    );
}

#[test]
fn input_value_sanitization() {
    let mut h = H::open(&[("index.html", "<body></body>")]);
    let t = "var t = (type, v) => { const x = document.createElement('input'); x.type = type; x.value = v; return x.value; };";
    h.js(t);
    assert_eq!(
        h.js("JSON.stringify([t('number', '1.5e3'), t('number', '-.5'), t('number', '1.'), t('number', '+1'), t('number', ' 1'), t('number', 'Infinity'), t('number', 'abc')])"),
        r#"["1.5e3","-.5","","","","",""]"#
    );
    assert_eq!(
        h.js("JSON.stringify([t('range', '250'), t('range', '-3'), t('range', 'abc'), t('range', '42.5')])"),
        r#"["100","0","50","43"]"#
    );
    assert_eq!(
        h.js("JSON.stringify([t('color', '#ABCDEF'), t('color', 'red'), t('color', '#abc')])"),
        r##"["#abcdef","#000000","#000000"]"##
    );
    assert_eq!(
        h.js("JSON.stringify([t('email', ' a@b\\n.c '), t('text', 'a\\nb\\r\\nc'), t('url', ' http://x\\n/ '), t('password', 'p\\nw'), t('tel', '1\\n2'), t('search', 's\\n')])"),
        r#"["a@b.c","abc","http://x/","pw","12","s"]"#
    );
    assert_eq!(
        h.js("JSON.stringify([t('date', '2024-02-29'), t('date', '2023-02-29'), t('date', '2024-13-01'), t('date', '999-01-01'), t('time', '12:30'), t('time', '25:00'), t('time', '12:30:15.123'), t('time', '12:30.5')])"),
        r#"["2024-02-29","","","","12:30","","12:30:15.123",""]"#
    );
    // the value attribute is sanitized too, while the value is not dirty
    assert_eq!(
        h.js("var q = document.createElement('input'); q.type = 'number'; q.setAttribute('value', 'xyz'); JSON.stringify(q.value)"),
        r#""""#
    );
    // changing the type re-sanitizes a dirty value
    assert_eq!(
        h.js("var y = document.createElement('input'); y.value = 'abc'; y.type = 'number'; JSON.stringify(y.value)"),
        r#""""#
    );
    assert_eq!(
        h.js("var z = document.createElement('input'); z.value = 'a\\nb'; z.type = 'number'; z.type = 'text'; JSON.stringify(z.value)"),
        r#""""#
    );
}

#[test]
fn keyboard_and_forms() {
    let mut h = H::open(&[(
        "index.html",
        r#"<form id=f action="done.html"><input id=q name=q><input type=checkbox id=c><button id=go>go</button></form>
<script>
var log = [];
const q = document.getElementById('q');
q.addEventListener('keydown', e => { log.push('kd ' + e.key); if (e.key === 'x') e.preventDefault(); });
q.addEventListener('input', e => log.push('input ' + q.value));
q.addEventListener('change', () => log.push('change ' + q.value));
document.getElementById('c').addEventListener('change', e => log.push('checkbox ' + e.target.checked));
document.getElementById('f').addEventListener('submit', e => { e.preventDefault(); log.push('submit ' + new URLSearchParams([['q', q.value]])); });
</script>"#,
    )]);
    h.click("#q");
    h.key(Key::Char('h'));
    h.key(Key::Char('x'));
    h.key(Key::Char('i'));
    assert_eq!(h.js("q.value"), "hi");
    assert_eq!(h.js("document.activeElement.id"), "q");
    h.click("#c");
    assert_eq!(h.js("document.getElementById('c').checked"), "true");
    h.key(Key::Char(' '));
    h.key(Key::Char(' '));
    assert_eq!(h.js("document.getElementById('c').checked"), "true");
    h.click("#q");
    h.key(Key::Enter);
    h.run_for(Duration::from_millis(30));
    assert_eq!(h.js("log.join(' | ')"), "kd h | input h | kd x | kd i | input hi | change hi | checkbox true | checkbox false | checkbox true | kd Enter | submit q=hi");
    assert!(h.url().ends_with("index.html"), "{}", h.url());
    // setting value from script shows in the field
    h.js("q.value = 'set by js'");
    assert_eq!(h.js("q.value"), "set by js");
}

#[test]
fn timers_frames_and_promises() {
    let mut h = H::open(&[(
        "index.html",
        r#"<script>
var log = [], ticks = 0;
setTimeout(() => log.push('timeout 20'), 20);
setTimeout((a, b) => log.push('timeout 0 ' + a + b), 0, 'x', 'y');
const iv = setInterval(() => { if (++ticks === 3) { clearInterval(iv); log.push('interval done'); } }, 10);
const t = setTimeout(() => log.push('cleared!'), 5); clearTimeout(t);
requestAnimationFrame(ts => log.push('frame ' + (typeof ts)));
Promise.resolve().then(() => log.push('microtask'));
queueMicrotask(() => log.push('queued'));
</script>"#,
    )]);
    h.run_for(Duration::from_millis(250));
    let log = h.js("log.join(' | ')");
    for want in [
        "microtask",
        "queued",
        "timeout 0 xy",
        "timeout 20",
        "interval done",
        "frame number",
    ] {
        assert!(log.contains(want), "missing {want}: {log}");
    }
    assert!(!log.contains("cleared!"), "{log}");
    assert!(
        log.find("microtask").unwrap() < log.find("timeout 0").unwrap(),
        "{log}"
    );
}

#[test]
fn errors_and_runaway_scripts_are_contained() {
    crate::js::set_task_budget(Duration::from_millis(300));
    let mut h = H::open(&[(
        "index.html",
        r#"<script>var ok = []; throw new TypeError('boom');</script>
<script>ok.push('second'); while (true) {}</script>
<script>ok.push('third'); document.title = 'still alive';</script>
<p>content</p>"#,
    )]);
    assert_eq!(h.js("ok.join()"), "second,third");
    assert_eq!(h.tab.title(), "still alive");
    let c = h.console().join("\n");
    assert!(c.contains("Uncaught TypeError: boom"), "{c}");
    assert!(c.contains("ran too long"), "{c}");
    // a runaway timer is stopped too, and the page keeps working
    h.js("setTimeout(() => { for (;;) {} }, 0); 1");
    h.run_for(Duration::from_millis(500));
    assert_eq!(h.js("1 + 1"), "2");
    assert!(h.core.borrow().layout_dump().contains("\"content\""));
}

#[test]
fn history_and_location() {
    let mut h = H::open(&[(
        "index.html",
        r#"<script>var log = []; addEventListener('popstate', e => log.push('pop ' + JSON.stringify(e.state) + ' ' + location.pathname.split('/').pop() + location.search));</script>"#,
    )]);
    // a file: page may change its query and fragment, not its path
    h.js("history.pushState({n: 1}, '', '?page=2')");
    assert!(h.url().ends_with("/index.html?page=2"), "{}", h.url());
    assert_eq!(
        h.js("location.href.endsWith('?page=2') && history.length"),
        "2"
    );
    h.tab.go_back();
    h.pump();
    assert!(h.url().ends_with("/index.html"), "{}", h.url());
    h.tab.go_forward();
    h.pump();
    assert_eq!(
        h.js("log.join(' | ')"),
        "pop null index.html | pop {\"n\":1} index.html?page=2"
    );
    let err = h
        .eval("history.pushState(null, '', 'https://example.com/')")
        .unwrap_err();
    assert!(err.contains("SecurityError"), "{err}");
}

/// `pushState` may change only what the HTML standard allows ("can have
/// its URL rewritten"): path, query and fragment on http(s) pages, query
/// and fragment on `file:` pages, the fragment elsewhere. Anything more
/// would show a false address and, for `file:` pages, move the directory
/// they may read.
#[test]
fn push_state_keeps_a_page_where_it_is() {
    const TRY: &str = "var r = {}; function attempt(name, url) { try { history.pushState(null, '', url); r[name] = 'ok'; } catch (e) { r[name] = e.name; } }";
    // a file: page
    let script = format!(
        r#"{OUT}{TRY}
const read = (x) => x.text().then((v) => 'READ ' + v);
attempt('abs', 'file:///etc/x');
t('after_abs', fetch('file:///etc/hostname').then(read));
attempt('parent', '../index2.html');
t('after_parent', fetch('secret.txt').then(read));
attempt('sibling', 'other.html');
attempt('data', 'data:text/html,x');
attempt('http', 'http://example.com/');
attempt('query', '?q=1');
attempt('fragment', '#f');
"#
    );
    let page = format!("<!doctype html><script>{script}</script>");
    let mut h = H::open(&[
        ("site/index.html", page.as_str()),
        ("secret.txt", "TOP SECRET"),
    ]);
    h.wait_js("Object.keys(out).length", "2");
    assert_eq!(
        h.js("['abs', 'parent', 'sibling', 'data', 'http', 'query', 'fragment'].map((k) => k + ' ' + r[k]).join(', ')"),
        "abs SecurityError, parent SecurityError, sibling SecurityError, data SecurityError, http SecurityError, query ok, fragment ok"
    );
    assert_eq!(h.js("out.after_abs"), "TypeError: Failed to fetch");
    assert_eq!(h.js("out.after_parent"), "TypeError: Failed to fetch");
    assert!(h.url().ends_with("/site/index.html?q=1#f"), "{}", h.url());

    // an http page
    let (port, _seen) = serve(vec![route("/", "text/html", "", "<!doctype html><p>x")]);
    let (_, other) = bind();
    let mut h = open_port(port);
    h.js(TRY);
    for (name, url) in [
        ("path", "'/a/b?c=1#d'".to_string()),
        ("https", format!("'https://127.0.0.1:{port}/'")),
        ("port", format!("'http://127.0.0.1:{other}/'")),
        ("user", format!("'http://user@127.0.0.1:{port}/'")),
        ("host", "'http://bank.example/login'".to_string()),
        ("file", "'file:///etc/hostname'".to_string()),
    ] {
        h.js(&format!("attempt('{name}', {url})"));
    }
    assert_eq!(
        h.js("['path', 'https', 'port', 'user', 'host', 'file'].map((k) => k + ' ' + r[k]).join(', ')"),
        "path ok, https SecurityError, port SecurityError, user SecurityError, host SecurityError, file SecurityError"
    );
    assert_eq!(h.url(), format!("http://127.0.0.1:{port}/a/b?c=1#d"));
    // relative URLs resolve against the new address from then on
    assert_eq!(
        h.js("var a = document.createElement('a'); a.href = 'x?y'; a.href"),
        format!("http://127.0.0.1:{port}/a/x?y")
    );

    // a page without an origin
    let mut h = H::open_url(
        "data:text/html,<p>x</p>",
        fixture(&[]),
        NativeOptions::default(),
    );
    h.js(TRY);
    h.js("attempt('about', 'about:blank'); attempt('other', 'data:text/html,y'); attempt('fragment', '#f')");
    assert_eq!(
        h.js("['about', 'other', 'fragment'].map((k) => k + ' ' + r[k]).join(', ')"),
        "about SecurityError, other SecurityError, fragment ok"
    );
}

/// A failure of the engine itself (a panic while parsing, rendering or
/// handling input) ends that page, not the browser: the tab shows an error
/// page and says so, can go on to other pages, and other tabs carry on.
#[test]
fn engine_failures_are_contained_to_the_page() {
    let dir = fixture(&[
        ("index.html", "<!doctype html><title>fine</title><p>fine"),
        ("other.html", "<!doctype html><title>other</title><p>other"),
    ]);
    let base = format!("file://{}", dir.display());
    let mut h = H::open_url(
        &format!("{base}/index.html"),
        dir.clone(),
        NativeOptions::default(),
    );
    let mut second = h.open_tab(&format!("{base}/other.html"));
    assert_eq!(h.js_in(&mut second, "document.title"), "other");

    for phase in ["parse", "render", "mouse"] {
        h.events.clear();
        h.tab
            .navigate(&format!("{base}/index.html?cs-panic={phase}"));
        h.run_for(Duration::from_millis(100));
        if phase == "mouse" {
            h.mouse(MouseKind::Move, 10.0, 10.0, 0);
            h.mouse(MouseKind::Down(MouseButton::Left), 10.0, 10.0, 1);
        }
        h.wait(&format!("the {phase} failure to be reported"), |h| {
            h.events.iter().any(
                |e| matches!(e, TabEvent::Crashed(m) if m.contains(&format!("test panic in {phase}"))),
            )
        });
        h.wait("the error page", |h| h.core.borrow().is_settled());
        assert!(
            h.tab.title().contains("failed"),
            "{phase}: {}",
            h.tab.title()
        );
        assert!(
            h.console()
                .iter()
                .any(|m| m.contains(&format!("test panic in {phase}"))),
            "{phase}: {:?}",
            h.console()
        );
        // the address stays, so reload and back work as usual
        assert!(
            h.url().ends_with(&format!("cs-panic={phase}")),
            "{}",
            h.url()
        );
        // the tab goes on to another page, with scripts
        h.tab.navigate(&format!("{base}/other.html"));
        h.wait("another page", |h| {
            h.url().ends_with("/other.html") && h.core.borrow().is_settled()
        });
        assert_eq!(h.js("document.title + ' ' + (6 * 7)"), "other 42");
        // and the other tab never noticed
        assert_eq!(h.js_in(&mut second, "document.title"), "other");
    }

    // when even the error page fails, the tab stays empty: no loop
    h.events.clear();
    h.tab
        .navigate(&format!("{base}/index.html?cs-panic=always"));
    h.run_for(Duration::from_millis(300));
    let crashes = h
        .events
        .iter()
        .filter(|e| matches!(e, TabEvent::Crashed(_)))
        .count();
    assert_eq!(crashes, 2, "the page, then its error page");
    h.tab.navigate(&format!("{base}/other.html"));
    h.wait("another page after a double failure", |h| {
        h.url().ends_with("/other.html") && h.core.borrow().is_settled()
    });
    assert_eq!(h.js("document.title"), "other");

    // when building the error page fails too, the tab stays empty and works
    h.events.clear();
    h.tab.navigate(&format!(
        "{base}/index.html?cs-panic=parse&cs-panic=error-page"
    ));
    h.run_for(Duration::from_millis(300));
    let crashes = h
        .events
        .iter()
        .filter(|e| matches!(e, TabEvent::Crashed(_)))
        .count();
    assert_eq!(crashes, 1);
    assert_eq!(h.core.borrow().layout_dump(), "(no page)\n");
    h.tab.navigate(&format!("{base}/other.html"));
    h.wait("another page after a failed error page", |h| {
        h.url().ends_with("/other.html") && h.core.borrow().is_settled()
    });
    assert_eq!(h.js("document.title"), "other");
}

/// F9: a page that would use up memory is stopped, and the browser, the
/// tab and other tabs go on. The limit is per thread (each test runs its
/// tabs on its own thread), so parallel tests don't count each other.
#[test]
fn memory_limits_stop_the_page_not_the_browser() {
    crate::js::set_task_budget(Duration::from_millis(500));
    let text = format!("<p>{}", "x".repeat(20 << 20));
    let dir = fixture(&[
        ("other.html", "<!doctype html><title>other</title><p>other"),
        // 20 MB of text: its glyphs alone would take 1.3 GB
        ("text.html", text.as_str()),
        // the document grows past the node cap
        ("write.html", r#"<p>a<script>var s = "<p>x</p>".repeat(1e5); for (;;) document.write(s)</script>"#),
        // each clone doubles the body
        (
            "clone.html",
            "<p>a<script>for (var i = 0; i < 40; i++) document.body.appendChild(document.body.cloneNode(true))</script>",
        ),
        // the script heap grows without end
        (
            "heap.html",
            "<p>a<script>var a = []; for (;;) a.push('x'.repeat(1 << 20) + a.length)</script>",
        ),
        // markup over 64 MiB is refused, and the page can catch that
        (
            "inner.html",
            "<title>t</title><p>a<script>try { document.body.innerHTML = '<b>x</b>'.repeat(9 << 20) } catch (e) { document.title = e.name }</script>",
        ),
    ]);
    let base = format!("file://{}", dir.display());
    let mut h = H::open_url(
        &format!("{base}/other.html"),
        dir.clone(),
        NativeOptions::default(),
    );
    let mut second = h.open_tab(&format!("{base}/other.html"));
    cs_mem::set_thread_limit(256 << 20);

    for page in ["text", "write", "clone", "heap"] {
        h.events.clear();
        h.tab.navigate(&format!("{base}/{page}.html"));
        h.wait(&format!("{page} to be stopped"), |h| {
            h.events
                .iter()
                .any(|e| matches!(e, TabEvent::Crashed(m) if cs_mem::is_oom(m)))
        });
        h.wait("the failure page", |h| h.core.borrow().is_settled());
        assert!(
            h.tab.title().contains("failed"),
            "{page}: {}",
            h.tab.title()
        );
        assert!(
            !cs_mem::over_budget(),
            "{page}: the page's memory was given back"
        );
        // the tab goes on, and the other tab never noticed
        h.tab.navigate(&format!("{base}/other.html"));
        h.wait("another page", |h| {
            h.url().ends_with("/other.html") && h.core.borrow().is_settled()
        });
        assert_eq!(h.js("document.title + ' ' + (6 * 7)"), "other 42");
        assert_eq!(h.js_in(&mut second, "document.title"), "other");
    }

    h.tab.navigate(&format!("{base}/inner.html"));
    h.wait("inner.html", |h| {
        h.url().ends_with("/inner.html") && h.core.borrow().is_settled()
    });
    assert_eq!(h.js("document.title"), "QuotaExceededError");
    cs_mem::set_thread_limit(0);
}

/// Found by the differential suite (A4): an invalid value set through
/// `el.style` is ignored and the valid one stays (F92), `CSS.supports`
/// checks values, and an element's bounding box is its own box, not the
/// text overflowing it.
#[test]
fn style_values_and_bounding_boxes() {
    let mut h = H::open(&[(
        "index.html",
        "<body style='margin:0'><p id=p style='color: red'>p</p>\
         <div id=o style='width:50px;height:20px;overflow:hidden;font:16px/20px sans-serif'>a long line of text that overflows the box below and to the right</div>",
    )]);
    assert_eq!(h.js("var p = document.getElementById('p'), o = document.getElementById('o'); p.style.color = 'notacolor'; p.style.color"), "red");
    assert_eq!(h.js("getComputedStyle(p).color"), "rgb(255, 0, 0)");
    assert_eq!(h.js("p.style.width = '10px'; p.style.width"), "10px");
    assert_eq!(
        h.js("p.style.setProperty('--x', 'anything'); p.style.getPropertyValue('--x')"),
        "anything"
    );
    assert_eq!(
        h.js("[CSS.supports('color', 'red'), CSS.supports('color', '12px'), CSS.supports('(display: flex)'), CSS.supports('(display: nope)'), CSS.supports('width', 'var(--w)')].join()"),
        "true,false,true,false,true"
    );
    // var() is checked when used, but only on a property that exists
    assert_eq!(
        h.js("[CSS.supports('nonsense', 'var(--w)'), CSS.supports('(nonsense: var(--w))'), CSS.supports('--w', 'var(--v)')].join()"),
        "false,false,true"
    );
    assert_eq!(
        h.js("p.style.setProperty('nonsense', 'var(--w)'); p.style.getPropertyValue('nonsense')"),
        ""
    );
    assert_eq!(
        h.js("var r = o.getBoundingClientRect(); [r.width, r.height].join()"),
        "50,20"
    );
}

#[test]
fn javascript_can_be_turned_off() {
    let opts = NativeOptions {
        disable_javascript: true,
        ..NativeOptions::default()
    };
    let mut h = H::open_with(&[("index.html", "<p id=p>static</p><script>document.getElementById('p').textContent = 'scripted'</script><noscript>no js</noscript>")], opts);
    let dump = h.core.borrow().layout_dump();
    assert!(
        dump.contains("\"static\"") && dump.contains("\"no js\"") && !dump.contains("scripted"),
        "{dump}"
    );
    let err = h.eval("1").unwrap_err();
    assert!(err.contains("turned off"), "{err}");
}

#[test]
fn detached_documents_and_deep_trees() {
    let mut h = H::open(&[("index.html", "<p id=main>main</p>")]);
    // jQuery's startup feature test
    assert_eq!(h.js("(() => { const b = document.implementation.createHTMLDocument('').body; b.innerHTML = '<form></form><form></form>'; return b.childNodes.length; })()"), "2");
    assert_eq!(h.js("(() => { const d = new DOMParser().parseFromString('<title>T</title><p id=x>hi<script>window.ran = 1</script>', 'text/html'); return d.title === undefined ? 'n/a' : [d.getElementById('x').textContent, d.body.children.length, typeof window.ran, d.getElementById('main')].join(); })()"), "hiwindow.ran = 1,1,undefined,");
    assert_eq!(
        h.js("new XMLSerializer().serializeToString(document.getElementById('main'))"),
        "<p xmlns=\"http://www.w3.org/1999/xhtml\" id=\"main\">main</p>"
    );
    // nodes of another document are connected, to that document
    assert_eq!(
        h.js("document.implementation.createHTMLDocument('x').body.isConnected"),
        "true"
    );
    // and that one is in no window
    assert_eq!(
        h.js("[document.defaultView === window, document.implementation.createHTMLDocument('x').defaultView].join()"),
        "true,"
    );
    // a script-built tree deeper than the render limit doesn't crash anything
    let r = h.js("(() => { let root = document.createElement('div'), cur = root; for (let i = 0; i < 5000; i++) { const d = document.createElement('div'); cur.appendChild(d); cur = d; } cur.textContent = 'leaf'; document.body.appendChild(root); return [root.innerHTML.length, root.cloneNode(true).textContent, cur.getBoundingClientRect().width, root.getBoundingClientRect().width > 0].join(); })()");
    assert_eq!(r, "55004,leaf,0,true");
    h.run_for(Duration::from_millis(30));
    assert!(h.core.borrow().layout_dump().contains("\"main\""));
}

#[test]
fn module_scripts_order_and_import_maps() {
    let mut h = H::open(&[
        (
            "index.html",
            r#"<!doctype html><title>modules</title>
<script>window.order = [];</script>
<script type=importmap>{"imports": {"lib": "./lib/index.js", "lib/": "./lib/"}}</script>
<script type=module src="a.js"></script>
<script type=module>
import { name } from 'lib';
import { twice } from 'lib/util.js';
import data from './data.json' with { type: 'json' };
order.push('inline module ' + name + ' ' + data.n + ' ' + twice(4));
window.facts = [typeof this, String(document.currentScript), import.meta.url.split('/').pop(), import.meta.resolve('lib').split('/').slice(-2).join('/')].join(' ');
</script>
<script defer src="d.js"></script>
<script nomodule>order.push('nomodule fallback');</script>
<script type=module async src="b.js"></script>
<script>
order.push('classic inline');
document.addEventListener('DOMContentLoaded', () => order.push('DOMContentLoaded'));
</script>
<p>end</p>"#,
        ),
        (
            "a.js",
            "import { name } from './lib/index.js'; order.push('a.js sees ' + name);",
        ),
        ("b.js", "window.asyncModule = 'ran';"),
        ("d.js", "order.push('deferred classic');"),
        ("data.json", r#"{"n": 7}"#),
        (
            "lib/index.js",
            "order.push('lib evaluated once'); export const name = 'LIB';",
        ),
        ("lib/util.js", "export const twice = (x) => x * 2;"),
    ]);
    h.wait("load", |h| h.core.borrow().load_fired());
    // modules are deferred: after parsing, in document order with `defer`
    // scripts, before DOMContentLoaded; a shared dependency runs once
    assert_eq!(
        h.js("order.join(' | ')"),
        "classic inline | lib evaluated once | a.js sees LIB | inline module LIB 7 8 | deferred classic | DOMContentLoaded"
    );
    assert_eq!(h.js("facts"), "undefined null index.html lib/index.js");
    assert_eq!(h.js("asyncModule"), "ran");
    assert_eq!(h.console(), Vec::<String>::new());
}

#[test]
fn dynamic_import_and_inserted_modules() {
    let mut h = H::open(&[
        (
            "index.html",
            r#"<!doctype html><button id=b style="width:200px;height:50px">go</button>
<script>
window.log = [];
document.getElementById('b').onclick = () => {
  import('./m.js').then((ns) => log.push('ok ' + ns.default + ' ' + Object.keys(ns).join()));
  import('bare').catch((e) => log.push('bare ' + e.name));
  import('./missing.js').catch((e) => log.push('missing ' + e.name));
  import('./throws.js').catch((e) => log.push('throws ' + e.message));
  import('./syntax.js').catch((e) => log.push('syntax ' + e.name));
  import('../outside.js').catch((e) => log.push('outside ' + e.name));
};
</script>"#,
        ),
        ("m.js", "export default 'M'; export const x = 1;"),
        ("throws.js", "throw new Error('boom');"),
        ("syntax.js", "export const = ;"),
    ]);
    h.click("#b");
    h.wait_js("log.length", "6");
    assert_eq!(
        h.js("log.sort().join(' | ')"),
        "bare TypeError | missing TypeError | ok M default,x | outside TypeError | syntax SyntaxError | throws boom"
    );
    // a file: page can't import from outside its own directory
    assert!(
        h.console()
            .iter()
            .any(|m| m.contains("outside.js") && m.contains("Not allowed to load local resource")),
        "{:?}",
        h.console()
    );
    // from the console, and the same module record is reused
    h.js("import('./m.js').then((ns) => { window.again = ns.x; }), 0");
    h.wait_js("window.again", "1");
    // a module script inserted by a script runs too
    h.js("const s = document.createElement('script'); s.setAttribute('type', 'module'); s.textContent = \"import d from './m.js'; window.inserted = d;\"; document.head.appendChild(s); 0");
    h.wait_js("window.inserted", "M");
}

#[test]
fn cross_origin_modules_need_cors() {
    let js = "text/javascript";
    let (other, other_seen) = serve(vec![
        route(
            "/open.js",
            js,
            "Access-Control-Allow-Origin: *\r\n",
            "log.push('open ran');",
        ),
        route("/closed.js", js, "", "log.push('closed ran');"),
    ]);
    let page = format!(
        r#"<!doctype html><script>window.log = [];</script>
<script type=module src="http://127.0.0.1:{other}/open.js"></script>
<script type=module src="http://127.0.0.1:{other}/closed.js" onerror="log.push('closed blocked')"></script>
<script type=module src="/plain.js" onerror="log.push('plain blocked')"></script>
<script type=module src="/own.js"></script>"#
    );
    let (port, seen) = serve(vec![
        route("/", "text/html", "Set-Cookie: sid=1\r\n", &page),
        route("/plain.js", "text/plain", "", "log.push('plain ran');"),
        route("/own.js", js, "", "log.push('own ran');"),
    ]);
    let mut h = H::open_url(
        &format!("http://127.0.0.1:{port}/"),
        fixture(&[]),
        NativeOptions::default(),
    );
    h.wait("load", |h| h.core.borrow().load_fired());
    assert_eq!(
        h.js("log.join(' | ')"),
        "open ran | closed blocked | plain blocked | own ran"
    );
    let console = h.console().join("\n");
    assert!(console.contains("blocked by CORS policy"), "{console}");
    assert!(console.contains("MIME type"), "{console}");
    // the other origin was told who asks, and got no cookies; our own did
    let cross = hit(&other_seen, "GET /open.js").headers;
    assert!(
        cross.contains(&format!("origin: http://127.0.0.1:{port}\r\n")),
        "{cross}"
    );
    assert!(!cross.contains("cookie:"), "{cross}");
    let own = hit(&seen, "GET /own.js").headers;
    assert!(own.contains("cookie: sid=1"), "{own}");
    assert!(!own.contains("origin:"), "{own}");
}

/// Open the page at `/` of `port`.
fn open_port(port: u16) -> H {
    H::open_url(
        &format!("http://127.0.0.1:{port}/"),
        fixture(&[]),
        NativeOptions::default(),
    )
}

/// Each `t(name, promise)` in a test page stores the settled value (or
/// "ErrorName: message") in `out[name]`.
const OUT: &str = "window.out = {}; const t = (name, p) => p.then((v) => { out[name] = String(v); }, (e) => { out[name] = e.name + ': ' + e.message; });";

#[test]
fn fetch_same_origin() {
    let page = format!(
        r#"<!doctype html><script>{OUT}
t('get', fetch('/data.json').then(async (r) => [r.status, r.ok, r.type, r.redirected, r.url.split('/').pop(), r.headers.get('x-custom'), String(r.headers.get('set-cookie')), r.headers.get('Content-Type'), (await r.json()).n].join(' ')));
t('post', fetch('/echo', {{ method: 'post', body: 'héllo', headers: {{ 'X-Token': 't', 'Cookie': 'evil=1', 'User-Agent': 'Fake' }} }}).then((r) => r.text()));
t('form', fetch('/echo2', {{ method: 'POST', body: new URLSearchParams({{ a: '1 2', b: '&' }}) }}).then((r) => r.status));
t('missing', fetch('/missing').then((r) => r.status + ' ' + r.ok));
t('request', fetch(new Request('/data.json', {{ headers: new Headers([['Accept', 'application/json']]) }})).then((r) => r.text()));
t('head', fetch('/data.json', {{ method: 'HEAD' }}).then(async (r) => r.status + ' [' + (await r.text()) + ']'));
t('moved', fetch('/moved').then(async (r) => [r.redirected, r.url.split('/').pop(), (await r.json()).n].join(' ')));
t('manual', fetch('/moved', {{ redirect: 'manual' }}).then((r) => r.type + ' ' + r.status));
t('twice', fetch('/data.json').then(async (r) => {{ await r.text(); return r.bodyUsed + ' ' + await r.text().catch((e) => e.name); }}));
t('buffer', fetch('/data.json').then((r) => r.arrayBuffer()).then((b) => [b instanceof ArrayBuffer, b.byteLength, new Uint8Array(b)[0]].join(' ')));
t('bytes', fetch('/data.json').then((r) => r.bytes()).then((u) => [u instanceof Uint8Array, u.length, String.fromCharCode(u[1])].join(' ')));
</script>"#
    );
    let (port, seen) = serve(vec![
        route("/", "text/html", "Set-Cookie: sid=1\r\n", &page),
        route(
            "/data.json",
            "application/json",
            "X-Custom: yes\r\nSet-Cookie: s=1\r\n",
            r#"{"n": 5}"#,
        ),
        route("POST /echo", "text/plain", "", "posted"),
        route("POST /echo2", "text/plain", "", ""),
        route("/moved", "text/plain", "Location: /data.json\r\n", "").status(302),
    ]);
    let mut h = open_port(port);
    h.wait_js("Object.keys(out).length", "11");
    assert_eq!(
        h.js("out.get"),
        "200 true basic false data.json yes null application/json 5"
    );
    assert_eq!(h.js("out.post"), "posted");
    assert_eq!(h.js("out.form"), "200");
    assert_eq!(h.js("out.missing"), "404 false");
    assert_eq!(h.js("out.request"), r#"{"n": 5}"#);
    assert_eq!(h.js("out.head"), "200 []");
    assert_eq!(h.js("out.moved"), "true data.json 5");
    assert_eq!(h.js("out.manual"), "opaqueredirect 0");
    assert_eq!(h.js("out.twice"), "true TypeError");
    assert_eq!(h.js("out.buffer"), "true 8 123");
    assert_eq!(h.js("out.bytes"), "true 8 \"");
    // what the server got: the body as UTF-8, the script's own header, our
    // cookie, and neither the forged cookie nor the forged User-Agent
    let post = hit(&seen, "POST /echo");
    assert_eq!(post.body, "h\u{e9}llo");
    assert!(post.headers.contains("x-token: t\r\n"), "{post:?}");
    assert!(
        post.headers
            .contains("content-type: text/plain;charset=utf-8\r\n"),
        "{post:?}"
    );
    assert!(post.headers.contains("cookie: sid=1"), "{post:?}");
    assert!(
        !post.headers.contains("evil") && !post.headers.contains("fake"),
        "{post:?}"
    );
    let form = hit(&seen, "POST /echo2");
    assert_eq!(form.body, "a=1+2&b=%26");
    assert!(
        form.headers
            .contains("content-type: application/x-www-form-urlencoded;charset=utf-8"),
        "{form:?}"
    );
    // several requests for /data.json run at once, in any order: the one made
    // from a Request with its own Accept header sends it, the others send
    // the default
    let data: Vec<Hit> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|x| x.line == "GET /data.json")
        .cloned()
        .collect();
    let json = |x: &Hit| x.headers.contains("accept: application/json\r\n");
    assert_eq!(data.iter().filter(|x| json(x)).count(), 1, "{data:?}");
    assert!(
        data.len() > 1
            && data
                .iter()
                .all(|x| json(x) || x.headers.contains("accept: */*\r\n")),
        "{data:?}"
    );
}

#[test]
fn fetch_cross_origin_follows_cors() {
    let (listener, port) = bind();
    let (other_listener, other) = bind();
    let origin = format!("http://127.0.0.1:{port}");
    let acao = format!("Access-Control-Allow-Origin: {origin}\r\n");
    let other_seen = serve_on(
        other_listener,
        vec![
            route(
                "/open",
                "text/plain",
                "Access-Control-Allow-Origin: *\r\nX-Hidden: h\r\nX-Shown: s\r\nAccess-Control-Expose-Headers: X-Shown\r\n",
                "open",
            ),
            route("/closed", "text/plain", "", "closed"),
            route(
                "/creds",
                "text/plain",
                &format!("{acao}Access-Control-Allow-Credentials: true\r\n"),
                "creds",
            ),
            route(
                "OPTIONS /api",
                "text/plain",
                &format!("{acao}Access-Control-Allow-Methods: PUT\r\nAccess-Control-Allow-Headers: x-token, content-type\r\n"),
                "",
            )
            .status(204),
            route("PUT /api", "text/plain", &acao, "put ok"),
            route("OPTIONS /refuse", "text/plain", &acao, "").status(204),
            route("PUT /refuse", "text/plain", &acao, "must not be reached"),
        ],
    );
    let page = format!(
        r#"<!doctype html><script>{OUT}
const B = 'http://127.0.0.1:{other}';
t('open', fetch(B + '/open').then(async (r) => [r.type, String(r.headers.get('x-hidden')), r.headers.get('x-shown'), await r.text()].join(' ')));
t('closed', fetch(B + '/closed').then((r) => r.text()));
t('nocors', fetch(B + '/closed', {{ mode: 'no-cors' }}).then(async (r) => [r.type, r.status, (await r.text()).length].join(' ')));
t('sameorigin', fetch(B + '/open', {{ mode: 'same-origin' }}).then((r) => r.text()));
t('creds', fetch(B + '/creds', {{ credentials: 'include' }}).then((r) => r.text()));
t('credsStar', fetch(B + '/open', {{ credentials: 'include' }}).then((r) => r.text()));
t('put', fetch(B + '/api', {{ method: 'PUT', headers: {{ 'X-Token': 't', 'Content-Type': 'application/json' }}, body: '{{}}' }}).then((r) => r.text()));
t('refused', fetch(B + '/refuse', {{ method: 'PUT', headers: {{ 'X-Token': 't' }} }}).then((r) => r.text()));
t('hopOpen', fetch('/hop-open').then(async (r) => [r.redirected, r.type, r.url.split('/').pop(), await r.text()].join(' ')));
t('hopClosed', fetch('/hop-closed').then((r) => r.text()));
t('hopHeader', fetch('/hop-api', {{ headers: {{ 'X-Token': 't' }} }}).then((r) => r.text()));
t('noRedirect', fetch('/hop-open', {{ redirect: 'error' }}).then((r) => r.text()));
</script>"#
    );
    let to = |path: &str| format!("Location: http://127.0.0.1:{other}{path}\r\n");
    let seen = serve_on(
        listener,
        vec![
            route("/", "text/html", "Set-Cookie: sid=1\r\n", &page),
            route("/hop-open", "text/plain", &to("/open"), "").status(302),
            route("/hop-closed", "text/plain", &to("/closed"), "").status(302),
            route("/hop-api", "text/plain", &to("/refuse"), "").status(307),
        ],
    );
    let mut h = open_port(port);
    h.wait_js("Object.keys(out).length", "12");
    let failed = "TypeError: Failed to fetch";
    assert_eq!(h.js("out.open"), "cors null s open");
    assert_eq!(h.js("out.closed"), failed);
    assert_eq!(h.js("out.nocors"), "opaque 0 0");
    assert_eq!(h.js("out.sameorigin"), failed);
    assert_eq!(h.js("out.creds"), "creds");
    assert_eq!(h.js("out.credsStar"), failed);
    assert_eq!(h.js("out.put"), "put ok");
    assert_eq!(h.js("out.refused"), failed);
    assert_eq!(h.js("out.hopOpen"), "true cors open open");
    assert_eq!(h.js("out.hopClosed"), failed);
    assert_eq!(h.js("out.hopHeader"), failed);
    assert_eq!(h.js("out.noRedirect"), failed);
    // the reasons are in the console, not in what scripts can read
    let console = h.console().join("\n");
    for why in [
        "No 'Access-Control-Allow-Origin' header",
        "must not be the wildcard",
        "Request mode is \"same-origin\"",
        "x-token is not allowed by Access-Control-Allow-Headers",
        "redirect mode is \"error\"",
    ] {
        assert!(console.contains(why), "missing {why:?} in:\n{console}");
    }
    // the preflight asked first, without cookies or the header itself
    let pre = hit(&other_seen, "OPTIONS /api").headers;
    assert!(
        pre.contains("access-control-request-method: put\r\n"),
        "{pre}"
    );
    assert!(
        pre.contains("access-control-request-headers: content-type,x-token\r\n"),
        "{pre}"
    );
    assert!(pre.contains(&format!("origin: {origin}\r\n")), "{pre}");
    assert!(
        !pre.contains("cookie:") && !pre.contains("x-token: t"),
        "{pre}"
    );
    let put = hit(&other_seen, "PUT /api");
    assert!(
        put.headers.contains("x-token: t\r\n") && put.body == "{}",
        "{put:?}"
    );
    // a refused preflight means the real request never left, also when a
    // redirect from our own origin led there with a custom header
    let lines: Vec<String> = other_seen
        .lock()
        .unwrap()
        .iter()
        .map(|x| x.line.clone())
        .collect();
    assert!(!lines.contains(&"PUT /refuse".to_string()), "{lines:?}");
    assert!(!lines.contains(&"GET /refuse".to_string()), "{lines:?}");
    assert_eq!(
        lines.iter().filter(|l| *l == "OPTIONS /refuse").count(),
        2,
        "{lines:?}"
    );
    // cookies cross origins only with credentials: 'include'
    assert!(hit(&other_seen, "GET /creds")
        .headers
        .contains("cookie: sid=1"));
    assert!(!hit(&other_seen, "GET /closed").headers.contains("cookie:"));
    assert!(hit(&seen, "GET /hop-open")
        .headers
        .contains("cookie: sid=1"));
}

#[test]
fn fetch_api_abort_and_limits() {
    let page = format!(
        r#"<!doctype html><script>{OUT}
const c = new AbortController();
t('abort', fetch('/x', {{ signal: c.signal }}));
c.abort();
t('aborted', fetch('/x', {{ signal: AbortSignal.abort() }}));
t('trace', fetch('/x', {{ method: 'TRACE' }}));
t('getBody', fetch('/x', {{ body: 'b' }}));
t('badUrl', fetch('http://[bad'));
t('scheme', fetch('ftp://example.com/x'));
const h = new Headers({{ B: '1', a: '2' }});
h.append('b', '3');
h.set('X-Gone', 'v');
h.delete('x-gone');
out.headers = [...h].join(';') + ' ' + h.get('B') + ' ' + h.has('A') + ' ' + [...h.keys()].join();
try {{ new Headers({{ 'bad name': 1 }}); }} catch (e) {{ out.badName = e.name; }}
try {{ new Headers().set('a', 'x\r\ny'); }} catch (e) {{ out.badValue = e.name; }}
out.forbidden = new Request('/x', {{ headers: {{ Cookie: 'c', 'X-Ok': '1' }} }}).headers.has('cookie') + ' ' + new Request('/x', {{ method: 'put' }}).method;
const r = new Response('hi', {{ status: 201, statusText: 'Made', headers: {{ 'X-A': 'b' }} }});
t('response', r.clone().text().then(async (text) => [text, r.status, r.ok, r.statusText, r.headers.get('x-a'), r.headers.get('content-type'), await r.text()].join(' ')));
t('json', Response.json({{ a: [1, 2] }}).json().then((v) => v.a.length + ' ' + Response.json(1).headers.get('content-type')));
out.statics = [Response.error().type, Response.error().status, Response.redirect('/to', 301).headers.get('location').split('/').pop()].join(' ');
try {{ new Response('x', {{ status: 204 }}); }} catch (e) {{ out.nullBody = e.name; }}
try {{ new Response('x', {{ status: 99 }}); }} catch (e) {{ out.badStatus = e.name; }}
try {{ fetch('/x').then((res) => res.headers.set('a', 'b')).catch((e) => {{ out.immutable = e.name; }}); }} catch (e) {{}}
out.beacon = navigator.sendBeacon('/beacon', 'ping');
// more requests at once than a page may have
let refused = 0, settled = 0;
window.flood = (n) => {{ for (let i = 0; i < n; i++) fetch('/x').then(() => settled++, () => {{ refused++; settled++; }}); }};
window.flooded = () => settled + ' ' + refused;
flood(70);
</script>"#
    );
    let (port, seen) = serve(vec![
        route("/", "text/html", "", &page),
        route("/x", "text/plain", "", "x"),
        route("POST /beacon", "text/plain", "", ""),
    ]);
    let mut h = open_port(port);
    // 64 run at once, the others wait for their turn
    h.wait_js("flooded()", "70 0");
    h.wait_js("typeof out.immutable", "string");
    assert_eq!(
        h.js("out.abort"),
        "AbortError: signal is aborted without reason"
    );
    assert!(h.js("out.aborted").starts_with("AbortError"));
    assert!(h.js("out.trace").starts_with("TypeError"));
    assert!(h.js("out.getBody").starts_with("TypeError"));
    assert!(h.js("out.badUrl").starts_with("TypeError"));
    assert_eq!(h.js("out.scheme"), "TypeError: Failed to fetch");
    assert_eq!(h.js("out.headers"), "a,2;b,1, 3 1, 3 true a,b");
    assert_eq!(
        h.js("out.badName + ' ' + out.badValue"),
        "TypeError TypeError"
    );
    assert_eq!(h.js("out.forbidden"), "false PUT");
    assert_eq!(
        h.js("out.response"),
        "hi 201 true Made b text/plain;charset=UTF-8 hi"
    );
    assert_eq!(h.js("out.json"), "2 application/json");
    assert_eq!(h.js("out.statics"), "error 0 to");
    assert_eq!(
        h.js("out.nullBody + ' ' + out.badStatus"),
        "TypeError RangeError"
    );
    assert_eq!(h.js("out.immutable"), "TypeError");
    assert_eq!(h.js("out.beacon"), "true");
    // but no more than 1,024 do
    h.js("flood(1100)");
    h.wait_js("flooded().split(' ')[0]", "1170");
    assert_eq!(h.js("flooded().split(' ')[1]"), (1100 - 1024).to_string());
    let console = h.console().join("\n");
    assert!(console.contains("requests at once"), "{console}");
    assert!(
        console.contains("URL scheme \"ftp\" is not supported"),
        "{console}"
    );
    assert_eq!(hit(&seen, "POST /beacon").body, "ping");
    // an aborted request's answer is dropped without waking its script
    assert_eq!(
        h.js("out.abort"),
        "AbortError: signal is aborted without reason"
    );
}

#[test]
fn fetch_from_a_file_page() {
    let page = format!(
        r#"<!doctype html><script>{OUT}
t('sibling', fetch('data/items.json').then(async (r) => [r.status, r.type, (await r.json()).items.length].join(' ')));
t('outside', fetch('../secret.txt').then((r) => r.text()));
t('absolute', fetch('file:///etc/hostname').then((r) => r.text()));
t('missing', fetch('nothing.json').then((r) => r.status));
</script>"#
    );
    let mut h = H::open(&[
        ("index.html", page.as_str()),
        ("data/items.json", r#"{"items": [1, 2, 3]}"#),
    ]);
    h.wait_js("Object.keys(out).length", "4");
    assert_eq!(h.js("out.sibling"), "200 basic 3");
    assert_eq!(h.js("out.outside"), "TypeError: Failed to fetch");
    assert_eq!(h.js("out.absolute"), "TypeError: Failed to fetch");
    assert_eq!(h.js("out.missing"), "TypeError: Failed to fetch");
    let console = h.console().join("\n");
    assert!(
        console.contains("Not allowed to load local resource"),
        "{console}"
    );
}

/// A `file:` page may read files in its own directory tree and nothing
/// else, however the path is spelled.
#[test]
fn file_pages_cannot_escape_their_directory() {
    let script = r#"
const tries = {
  enc_slash: '..%2fsecret.txt',
  enc_slash_upper: '..%2Fsecret.txt',
  all_encoded: '%2e%2e%2fsecret.txt',
  nested: 'data/..%2f..%2fsecret.txt',
  via_missing_dir: 'x/..%2f..%2f..%2fsecret.txt',
  half_encoded_dots: '.%2e/secret.txt',
  upper_dots: '%2E%2E/secret.txt',
  nested_dots: 'data/%2e%2e/%2e%2e/secret.txt',
  enc_backslash: '..%5csecret.txt',
  plain: './data/../../secret.txt',
  double_encoded: '..%252fsecret.txt',
  nul: 'data/ok.json%00.txt',
  absolute: 'file:///etc/hostname',
  localhost: '//localhost/etc/hostname',
};
const read = (r) => r.text().then((x) => 'READ ' + x);
t('ok', fetch('data/ok.json').then(read));
t('ok_dot', fetch('./data/../data/ok.json').then(read));
for (const name in tries) {
  t(name, fetch(tries[name]).then(read));
  try {
    const x = new XMLHttpRequest();
    x.open('GET', tries[name], false);
    x.send();
    out['xhr_' + name] = 'READ ' + x.responseText;
  } catch (e) {
    out['xhr_' + name] = e.name;
  }
}
t('import_enc', import('./..%2fsecret.js').then((m) => 'READ ' + m.default));
t('import_plain', import('../secret.js').then((m) => 'READ ' + m.default));
window.total = 2 + 2 * Object.keys(tries).length + 2;
"#;
    let page = format!("<!doctype html><script>{OUT}{script}</script>");
    let mut h = H::open(&[
        ("site/index.html", page.as_str()),
        ("site/data/ok.json", "inside"),
        ("secret.txt", "TOP SECRET"),
        ("secret.js", "export default 'TOP SECRET';"),
    ]);
    h.wait_js("Object.keys(out).length === total", "true");
    assert_eq!(h.js("out.ok"), "READ inside");
    assert_eq!(h.js("out.ok_dot"), "READ inside");
    let leaked = h.js(
        "Object.keys(out).filter((k) => !k.startsWith('ok') && out[k].startsWith('READ')).map((k) => k + '=' + out[k]).join('; ')",
    );
    assert_eq!(leaked, "", "a file outside the page's directory was read");
    let console = h.console().join("\n");
    assert!(
        console.contains("Not allowed to load local resource"),
        "{console}"
    );
}

/// A server's redirect can't hand a page, or a navigation, a local file.
#[test]
fn redirects_cannot_reach_local_files() {
    let dir = fixture(&[
        ("local.js", "window.leaked = 'script ran';"),
        ("local.css", "p { color: rgb(1, 2, 3) }"),
        (
            "secret.html",
            "<!doctype html><title>secret</title><p>LOCAL SECRET",
        ),
    ]);
    let to = |name: &str| format!("Location: file://{}/{name}\r\n", dir.display());
    let (port, _seen) = serve(vec![
        route(
            "/",
            "text/html",
            "",
            r#"<!doctype html><link rel=stylesheet href="/to-css"><p id=p>x</p><script src="/to-js"></script><script>window.done = 1;</script>"#,
        ),
        route("/to-js", "text/plain", &to("local.js"), "").status(302),
        route("/to-css", "text/plain", &to("local.css"), "").status(302),
        route("/to-page", "text/plain", &to("secret.html"), "").status(302),
    ]);
    let mut h = open_port(port);
    h.wait_js("window.done", "1");
    assert_eq!(h.js("typeof leaked"), "undefined");
    assert_ne!(
        h.js("getComputedStyle(document.getElementById('p')).color"),
        "rgb(1, 2, 3)"
    );
    // a navigation through the redirect doesn't show the file either
    h.tab.navigate(&format!("http://127.0.0.1:{port}/to-page"));
    h.wait("the navigation to settle", |h| h.core.borrow().is_settled());
    assert!(!h.url().starts_with("file:"), "{}", h.url());
    let shown = h.js("document.documentElement ? document.documentElement.textContent : ''");
    assert!(!shown.contains("LOCAL SECRET"), "{shown}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Scripts, style sheets and images named in the markup follow rules too:
/// a web page gets nothing from the local disk, while a local page may use
/// local files from anywhere (only *reading* them is restricted).
#[test]
fn web_pages_cannot_load_local_subresources() {
    let png = cs_codec::png::encode_rgba(2, 2, &[200u8; 16], Default::default());
    let dir = fixture(&[
        ("shared/local.js", "window.leaked = 'script ran';"),
        ("shared/local.css", "#p { color: rgb(1, 2, 3) }"),
        ("shared/imported.css", "#q { color: rgb(4, 5, 6) }"),
        ("site/placeholder.txt", ""),
    ]);
    std::fs::write(dir.join("shared/pixel.png"), &png).unwrap();
    let markup = |base: &str| {
        format!(
            r#"<!doctype html>
<link rel=stylesheet href="{base}/local.css">
<style>@import "{base}/imported.css"; #b {{ background: url({base}/pixel.png) }}</style>
<p id=p>x</p><p id=q>y</p><div id=b>z</div>
<img id=i src="{base}/pixel.png">
<script src="{base}/local.js"></script>
<script>window.done = 1;</script>"#
        )
    };
    const STATE: &str = "[typeof leaked, getComputedStyle(document.getElementById('p')).color, getComputedStyle(document.getElementById('q')).color, document.getElementById('i').naturalWidth].join(' | ')";

    // a page from a web server
    let shared = format!("file://{}/shared", dir.display());
    let page = markup(&shared);
    let (port, _seen) = serve(vec![route("/", "text/html", "", &page)]);
    let mut h = open_port(port);
    h.wait_js("window.done", "1");
    h.run_for(Duration::from_millis(300));
    let state = h.js(STATE);
    assert!(
        state.starts_with("undefined | ")
            && !state.contains("rgb(1, 2, 3)")
            && !state.contains("rgb(4, 5, 6)")
            && state.ends_with(" | 0"),
        "a web page used local files: {state}"
    );
    let console = h.console().join("\n");
    for name in ["local.js", "local.css", "imported.css", "pixel.png"] {
        assert!(
            console.contains(&format!(
                "Not allowed to load local resource: {shared}/{name}"
            )),
            "no refusal logged for {name}:\n{console}"
        );
    }

    // a local page uses files from another directory
    std::fs::write(dir.join("site/index.html"), markup("../shared")).unwrap();
    let mut h = H::open_url(
        &format!("file://{}/site/index.html", dir.display()),
        fixture(&[]),
        NativeOptions::default(),
    );
    h.wait_js("window.done", "1");
    h.wait_js("document.getElementById('i').naturalWidth", "2");
    assert_eq!(h.js(STATE), "string | rgb(1, 2, 3) | rgb(4, 5, 6) | 2");
    let _ = std::fs::remove_dir_all(dir);
}

/// Content of a web page can't send the user to a local file: not with a
/// link, a form, `location` or `window.open`. The user still can, and a
/// local page may link to local pages.
#[test]
fn web_pages_cannot_navigate_to_local_files() {
    let dir = fixture(&[
        (
            "secret.html",
            "<!doctype html><title>secret</title><p>LOCAL SECRET",
        ),
        (
            "site/index.html",
            r#"<!doctype html><a id=l href="other.html">other</a><a id=up href="../secret.html">up</a>"#,
        ),
        ("site/other.html", "<!doctype html><p>other page"),
    ]);
    let secret = format!("file://{}/secret.html", dir.display());
    let page = format!(
        r#"<!doctype html><p><a id=l href="{secret}">local</a> <a id=b href="{secret}" target=_blank>blank</a></p>
<form id=f action="{secret}"><input name=q value=1></form>
<form id=g action="{secret}" method=post><input name=q value=1></form>"#
    );
    let (port, _seen) = serve(vec![route("/", "text/html", "", &page)]);
    let home = format!("http://127.0.0.1:{port}/");
    let mut h = open_port(port);
    let opened_local = |h: &H| {
        h.events
            .iter()
            .any(|e| matches!(e, TabEvent::OpenTab { url, .. } if url.starts_with("file:")))
    };
    let settle = |h: &mut H| {
        h.run_for(Duration::from_millis(150));
        h.wait("the tab to settle", |h| h.core.borrow().is_settled());
    };

    h.js(&format!("location.href = {secret:?}; 1"));
    settle(&mut h);
    assert_eq!(h.url(), home, "location.href");
    h.js(&format!("location.assign({secret:?}); 1"));
    settle(&mut h);
    assert_eq!(h.url(), home, "location.assign");
    h.js(&format!("location.replace({secret:?}); 1"));
    settle(&mut h);
    assert_eq!(h.url(), home, "location.replace");
    h.click("#l");
    settle(&mut h);
    assert_eq!(h.url(), home, "a link");
    h.js("document.getElementById('f').submit(); 1");
    settle(&mut h);
    assert_eq!(h.url(), home, "a GET form");
    h.js("document.getElementById('g').submit(); 1");
    settle(&mut h);
    assert_eq!(h.url(), home, "a POST form");
    h.js(&format!("window.open({secret:?}); 1"));
    settle(&mut h);
    assert!(!opened_local(&h), "window.open");
    h.click("#b");
    settle(&mut h);
    assert!(!opened_local(&h), "a target=_blank link");
    // a middle click on the link
    let at = h.js("(() => { const r = document.getElementById('l').getBoundingClientRect(); return (r.left + r.width / 2) + ',' + (r.top + r.height / 2); })()");
    let (x, y) = at.split_once(',').unwrap();
    let (x, y) = (x.parse::<f32>().unwrap(), y.parse::<f32>().unwrap());
    h.mouse(MouseKind::Move, x, y, 0);
    h.mouse(MouseKind::Down(MouseButton::Middle), x, y, 1);
    h.mouse(MouseKind::Up(MouseButton::Middle), x, y, 1);
    settle(&mut h);
    assert!(!opened_local(&h), "a middle click");
    assert_eq!(h.url(), home);
    let console = h.console().join("\n");
    assert!(
        console.contains(&format!("Not allowed to load local resource: {secret}")),
        "{console}"
    );
    assert!(!h
        .js("document.documentElement.textContent")
        .contains("LOCAL SECRET"));

    // the user may still go there
    h.tab.navigate(&secret);
    h.wait("the local page", |h| {
        h.url() == secret && h.core.borrow().is_settled()
    });
    h.wait_js("document.body.textContent.trim()", "LOCAL SECRET");

    // and a local page may link to local pages, in its directory or not
    let mut h = H::open_url(
        &format!("file://{}/site/index.html", dir.display()),
        fixture(&[]),
        NativeOptions::default(),
    );
    h.click("#l");
    h.wait("other.html", |h| {
        h.url().ends_with("/site/other.html") && h.core.borrow().is_settled()
    });
    h.wait_js("document.body.textContent.trim()", "other page");
    h.tab.go_back();
    h.wait("index.html again", |h| {
        h.url().ends_with("/site/index.html") && h.core.borrow().is_settled()
    });
    h.click("#up");
    h.wait("secret.html", |h| h.url() == secret);
    let _ = std::fs::remove_dir_all(dir);
}

/// A script's cookie travels in the `Cookie` header of later requests: it
/// must not be able to add header lines of its own.
#[test]
fn cookies_set_by_scripts_cannot_add_request_headers() {
    let page = format!(
        r#"<!doctype html><script>{OUT}
document.cookie = "a\r\nX-Injected: 1=b";
document.cookie = "c=d\r\nX-Injected: 2";
document.cookie = "fine=yes";
t('done', fetch('/check').then((r) => r.status));
</script>"#
    );
    let (port, seen) = serve(vec![
        route("/", "text/html", "", &page),
        route("/check", "text/plain", "", "ok"),
    ]);
    let mut h = open_port(port);
    h.wait_js("out.done", "200");
    let head = hit(&seen, "GET /check").headers;
    assert!(
        !head.contains("x-injected"),
        "a script added a request header:\n{head}"
    );
    assert!(head.contains("cookie: fine=yes"), "{head}");
}

#[test]
fn xml_http_request() {
    // a server that accepts connections and never answers
    let (_hang, hang_port) = bind();
    // the page's script may run 250 ms per task; a synchronous request may
    // block for 500 ms, and that wait must not count against the script
    crate::js::set_task_budget(Duration::from_millis(250));
    crate::js::set_sync_limit(Duration::from_millis(500));
    let page = format!(
        r#"<!doctype html><script>
window.out = {{}};
const HANG = 'http://127.0.0.1:{hang_port}/';
const xhr = (method, url, setup, done) => {{
  const x = new XMLHttpRequest();
  x.open(method, url);
  if (setup) setup(x);
  x.onloadend = () => done(x);
  return x;
}};
const ev = [];
const x = new XMLHttpRequest();
for (const t of ['readystatechange', 'loadstart', 'progress', 'load', 'loadend']) x.addEventListener(t, () => ev.push(t === 'readystatechange' ? 'rs' + x.readyState : t));
x.addEventListener('loadend', () => {{
  out.events = ev.join();
  out.basic = [x.status, x.statusText, x.responseURL.split('/').pop(), x.getResponseHeader('X-Custom'), x.getResponseHeader('content-type'), JSON.parse(x.responseText).n, x.response === x.responseText, x.getAllResponseHeaders().includes('x-custom: yes\r\n'), String(x.getResponseHeader('set-cookie'))].join(' ');
}});
x.open('GET', '/data.json');
x.setRequestHeader('X-Token', 't');
x.setRequestHeader('Cookie', 'evil=1');
x.send();
xhr('GET', '/data.json', (j) => {{ j.responseType = 'json'; }}, (j) => {{ let text; try {{ text = j.responseText; }} catch (e) {{ text = e.name; }} out.json = j.response.n + ' ' + text; }}).send();
xhr('GET', '/doc', (d) => {{ d.responseType = 'document'; }}, (d) => {{ out.doc = d.response.getElementById('x').textContent; }}).send();
xhr('GET', '/data.json', (b) => {{ b.responseType = 'blob'; }}, (b) => {{ b.response.text().then((text) => {{ out.blob = b.response.size + ' ' + b.response.type + ' ' + text; }}); }}).send();
xhr('GET', '/data.json', (b) => {{ b.responseType = 'arraybuffer'; }}, (b) => {{ out.abuf = [b.response instanceof ArrayBuffer, b.response.byteLength, b.response === b.response].join(' '); }}).send();
xhr('GET', '/latin', null, (l) => {{ out.latin = l.responseText; }}).send();
xhr('GET', '/latin', (o) => o.overrideMimeType('text/plain; charset=utf-8'), (o) => {{ out.override = o.responseText.length; }}).send();
xhr('GET', '/missing', null, (m) => {{ out.missing = m.status + ' ' + m.readyState; }}).send();
const fd = new FormData();
fd.append('a', '1');
fd.append('f', new Blob(['file body'], {{ type: 'text/plain' }}), 'f.txt');
xhr('POST', '/echo', null, (p) => {{ out.post = p.responseText; }}).send(fd);
const failing = xhr('GET', 'ftp://example.com/', null, (e) => {{ out.failed += ' loadend ' + e.status + ' ' + e.readyState + ' [' + e.responseText + ']'; }});
failing.onerror = () => {{ out.failed = 'error'; }};
failing.send();
const a = xhr('GET', '/data.json', null, () => {{}});
a.onabort = () => {{ out.abort = 'abort at ' + a.readyState; }};
a.send();
a.abort();
out.abort += ', then ' + a.readyState;
const slow = xhr('GET', HANG, (s) => {{ s.timeout = 60; }}, () => {{}});
slow.ontimeout = () => {{ out.timeout = 'timeout ' + slow.status + ' ' + slow.readyState; }};
slow.send();
const errors = [];
const attempt = (f) => {{ try {{ f(); errors.push('ok'); }} catch (e) {{ errors.push(e.name); }} }};
attempt(() => new XMLHttpRequest().send());
attempt(() => new XMLHttpRequest().open('TRACE', '/'));
attempt(() => new XMLHttpRequest().open('GET', 'http://[bad'));
attempt(() => {{ new XMLHttpRequest().responseType = 'arraybuffer'; }});
attempt(() => new XMLHttpRequest().setRequestHeader('a', 'b'));
attempt(() => {{ const q = new XMLHttpRequest(); q.open('GET', '/'); q.setRequestHeader('bad name', 'v'); }});
out.errors = errors.join();
out.constants = [XMLHttpRequest.DONE, new XMLHttpRequest().OPENED, new XMLHttpRequest().readyState].join();
</script>
<script>
// synchronous requests answer inline
const s = new XMLHttpRequest();
s.open('GET', '/data.json', false);
s.send();
out.sync = [s.status, s.readyState, JSON.parse(s.responseText).n, s.getResponseHeader('x-custom')].join(' ');
const sp = new XMLHttpRequest();
sp.open('POST', '/echo', false);
sp.setRequestHeader('Content-Type', 'application/json');
sp.send('{{"a":1}}');
out.syncPost = sp.responseText;
try {{
  const sh = new XMLHttpRequest();
  sh.open('GET', HANG, false);
  sh.send();
  out.syncHang = 'no error';
}} catch (e) {{
  out.syncHang = e.name;
}}
out.afterHang = 'the script went on';
</script>"#
    );
    let (port, seen) = serve(vec![
        route("/", "text/html", "Set-Cookie: sid=1\r\n", &page),
        route(
            "/data.json",
            "application/json",
            "X-Custom: yes\r\nSet-Cookie: s=1\r\n",
            r#"{"n": 5}"#,
        ),
        route("/doc", "text/html", "", "<p id=x>from a document</p>"),
        route("/latin", "text/plain; charset=iso-8859-1", "", "").bytes(b"caf\xe9"),
        route("POST /echo", "text/plain", "", "posted"),
    ]);
    let mut h = open_port(port);
    h.wait_js(
        "typeof out.timeout + typeof out.blob + typeof out.post + typeof out.abuf",
        "stringstringstringstring",
    );
    assert_eq!(
        h.js("out.events"),
        "rs1,loadstart,rs2,rs3,progress,rs4,load,loadend"
    );
    assert_eq!(
        h.js("out.basic"),
        "200 X data.json yes application/json 5 true true null"
    );
    assert_eq!(h.js("out.json"), "5 InvalidStateError");
    assert_eq!(h.js("out.doc"), "from a document");
    assert_eq!(h.js("out.blob"), "8 application/json {\"n\": 5}");
    assert_eq!(h.js("out.latin"), "caf\u{e9}");
    assert_eq!(h.js("out.override"), "4");
    assert_eq!(h.js("out.missing"), "404 4");
    assert_eq!(h.js("out.post"), "posted");
    assert_eq!(h.js("out.failed"), "error loadend 0 4 []");
    assert_eq!(h.js("out.abort"), "abort at 4, then 0");
    assert_eq!(h.js("out.timeout"), "timeout 0 4");
    assert_eq!(
        h.js("out.errors"),
        "InvalidStateError,SecurityError,SyntaxError,ok,InvalidStateError,SyntaxError"
    );
    assert_eq!(h.js("out.abuf"), "true 8 true");
    assert_eq!(h.js("out.constants"), "4,1,0");
    assert_eq!(h.js("out.sync"), "200 4 5 yes");
    assert_eq!(h.js("out.syncPost"), "posted");
    assert_eq!(h.js("out.syncHang"), "NetworkError");
    assert_eq!(h.js("out.afterHang"), "the script went on");
    let console = h.console().join("\n");
    assert!(console.contains("gave no answer within"), "{console}");
    assert!(
        console.contains("Synchronous XMLHttpRequest on the main thread is deprecated"),
        "{console}"
    );
    assert!(!console.contains("stopped after"), "{console}");
    // what the server got: several requests for /data.json run at once,
    // so find the one that set X-Token rather than taking the first
    let all: Vec<Hit> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|h| h.line == "GET /data.json")
        .cloned()
        .collect();
    let first = all
        .iter()
        .find(|h| h.headers.contains("x-token: t\r\n"))
        .unwrap_or_else(|| panic!("no request with X-Token: {all:?}"))
        .headers
        .clone();
    assert!(
        first.contains("cookie: sid=1") && !first.contains("evil"),
        "{first}"
    );
    let posts: Vec<Hit> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|x| x.line == "POST /echo")
        .cloned()
        .collect();
    let form = posts
        .iter()
        .find(|p| p.headers.contains("multipart/form-data; boundary="))
        .unwrap_or_else(|| panic!("{posts:?}"));
    assert!(
        form.body
            .contains("Content-Disposition: form-data; name=\"a\"\r\n\r\n1\r\n"),
        "{form:?}"
    );
    assert!(
        form.body.contains(
            "Content-Disposition: form-data; name=\"f\"; filename=\"f.txt\"\r\nContent-Type: text/plain\r\n\r\nfile body\r\n"
        ),
        "{form:?}"
    );
    let json = posts
        .iter()
        .find(|p| p.headers.contains("content-type: application/json"))
        .unwrap_or_else(|| panic!("{posts:?}"));
    assert_eq!(json.body, "{\"a\":1}");
}

#[test]
fn form_data_blobs_and_text_codecs() {
    let page = format!(
        r#"<!doctype html>
<form id=f><input name=q value="one"><input type=checkbox name=c checked><input type=checkbox name=d>
<select name=s><option>A<option selected>B</select><textarea name=t>line</textarea><input name=off value=x disabled>
<button name=btn value=1>go</button></form>
<script>{OUT}
const form = document.getElementById('f');
const fd = new FormData(form);
out.form = [...fd].map(([k, v]) => k + '=' + v).join('&');
out.submitter = new FormData(form, form.querySelector('button')).get('btn');
fd.append('x', 'a\nb');
fd.append('x', 2);
fd.set('q', 'changed');
fd.delete('c');
out.edit = [fd.getAll('x').join('|').length, fd.get('q'), fd.has('c'), String(fd.get('nope')), [...fd.keys()].join()].join(' ');
fd.append('file', new Blob(['héllo'], {{ type: 'text/plain' }}), 'né".txt');
const file = fd.get('file');
out.file = [file instanceof File, file.name, file.size, file.type].join(' ');
t('multipart', new Response(fd).formData().then(async (back) => [back.get('q'), JSON.stringify(back.getAll('x')), back.get('file').name, back.get('file').type, await back.get('file').text()].join(' ')));
t('urlencoded', new Response('a=1&b=x+y', {{ headers: {{ 'Content-Type': 'application/x-www-form-urlencoded' }} }}).formData().then((f) => f.get('a') + f.get('b')));
t('notForm', new Response('plain').formData());
out.requestType = new Request('/x', {{ method: 'POST', body: fd }}).headers.get('content-type').replace(/boundary=.*/, 'boundary=');
const b = new Blob(['ab', new Blob(['cd']), 'é'], {{ type: 'Text/Plain' }});
t('blob', b.slice(1, 4).text().then((s) => [b.size, b.type, s, b.slice(-2).size, b.slice(4, 1).size].join(' ')));
t('responseBlob', new Response('xyz', {{ headers: {{ 'content-type': 'a/b' }} }}).blob().then((x) => x.size + ' ' + x.type));
out.blobBody = new Response(new Blob(['q'], {{ type: 'x/y' }})).headers.get('content-type');
out.codec = [new TextEncoder().encode('é€').join(), new TextDecoder().decode(new Uint8Array([0xc3, 0xa9, 0x21])), new TextDecoder('latin1').decode(new Uint8Array([0xe9])), new TextDecoder().encoding].join(' ');
out.typed = [new TextEncoder().encode('é') instanceof Uint8Array, new TextDecoder().decode(new Uint8Array([0xc3, 0xa9, 0x21])), new TextDecoder().decode(new Uint8Array([0, 0xe2, 0x82, 0xac]).subarray(1)), new TextDecoder().decode(new Uint8Array([0xc3, 0xa9]).buffer), new Blob([new Uint8Array([104, 105]), new Uint16Array([0x6f6f]).buffer]).size].join(' ');
t('blobBuffer', new Blob(['hé']).arrayBuffer().then((b) => b.byteLength + ' ' + new Uint8Array(b).join()));
t('blobBytes', new Blob(['ab']).bytes().then((u) => u.constructor.name + u.length));
t('bufferBody', new Response(new Uint8Array([0x68, 0xc3, 0xa9])).text());
const reader3 = new FileReader();
reader3.onload = () => {{ out.readBuf = [reader3.result instanceof ArrayBuffer, reader3.result.byteLength].join(' '); }};
reader3.readAsArrayBuffer(new Blob(['xyz']));
try {{ new TextDecoder('klingon'); }} catch (e) {{ out.badLabel = e.name; }}
const reader = new FileReader();
reader.onload = () => {{ out.reader = reader.result + ' ' + reader.readyState; }};
reader.readAsText(new Blob(['read me']));
const reader2 = new FileReader();
reader2.onloadend = () => {{ out.dataUrl = reader2.result; }};
reader2.readAsDataURL(new Blob(['hi'], {{ type: 'text/plain' }}));
</script>"#
    );
    let mut h = H::open(&[("index.html", page.as_str())]);
    h.wait_js(
        "typeof out.dataUrl + typeof out.multipart + typeof out.readBuf",
        "stringstringstring",
    );
    assert_eq!(h.js("out.form"), "q=one&c=on&s=B&t=line");
    assert_eq!(h.js("out.submitter"), "1");
    assert_eq!(h.js("out.edit"), "5 changed false null q,s,t,x,x");
    assert_eq!(h.js("out.file"), "true n\u{e9}\".txt 6 text/plain");
    assert_eq!(
        h.js("out.multipart"),
        "changed [\"a\\r\\nb\",\"2\"] n\u{e9}\".txt text/plain h\u{e9}llo"
    );
    assert_eq!(h.js("out.urlencoded"), "1x y");
    assert!(h.js("out.notForm").starts_with("TypeError"));
    assert_eq!(h.js("out.requestType"), "multipart/form-data; boundary=");
    assert_eq!(h.js("out.blob"), "6 text/plain bcd 2 0");
    assert_eq!(h.js("out.responseBlob"), "3 a/b");
    assert_eq!(h.js("out.blobBody"), "x/y");
    assert_eq!(
        h.js("out.codec"),
        "195,169,226,130,172 \u{e9}! \u{e9} utf-8"
    );
    assert_eq!(h.js("out.typed"), "true \u{e9}! \u{20ac} \u{e9} 4");
    assert_eq!(h.js("out.blobBuffer"), "3 104,195,169");
    assert_eq!(h.js("out.blobBytes"), "Uint8Array2");
    assert_eq!(h.js("out.bufferBody"), "h\u{e9}");
    assert_eq!(h.js("out.readBuf"), "true 3");
    assert_eq!(h.js("out.badLabel"), "RangeError");
    assert_eq!(h.js("out.reader"), "read me 2");
    assert_eq!(h.js("out.dataUrl"), "data:text/plain;base64,aGk=");
}

#[test]
fn storage_is_shared_persistent_and_per_site() {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let store = std::env::temp_dir().join(format!(
        "cs-native-storage-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&store);
    let opts = || NativeOptions {
        storage_dir: Some(store.clone()),
        ..NativeOptions::default()
    };
    let page = r#"<!doctype html><script>
window.events = [];
window.addEventListener('storage', (e) => events.push([e.key, e.oldValue, e.newValue, e.url.split('/').pop(), e.storageArea === localStorage].map(String).join(':')));
</script>"#;
    let (port, _seen) = serve(vec![
        route("/", "text/html", "", page),
        route("/two", "text/html", "", page),
    ]);
    let (other_port, _other) = serve(vec![route("/", "text/html", "", page)]);
    let url = format!("http://127.0.0.1:{port}/");
    {
        let mut h = H::open_url(&url, fixture(&[]), opts());
        let mut two = h.open_tab(&format!("{url}two"));
        // items, and names used as properties (picked up after the task)
        h.js("localStorage.setItem('a', 1); localStorage.b = 'two'; sessionStorage.setItem('s', 'mine'); 0");
        assert_eq!(
            h.js("[localStorage.length, localStorage.getItem('b'), localStorage.a, Object.keys(localStorage).sort().join(), localStorage.key(0), String(localStorage.key(9)), String(localStorage.getItem('nope'))].join(' ')"),
            "2 two 1 a,b a null null"
        );
        // the other tab of the same site sees the items and hears about them
        assert_eq!(
            h.js_in(&mut two, "localStorage.getItem('a') + ' ' + localStorage.b + ' ' + sessionStorage.getItem('s')"),
            "1 two null"
        );
        h.wait_js_in(&mut two, "events.join()", "a:null:1::true,b:null:two::true");
        assert_eq!(h.js("events.length"), "0", "no event in the tab that wrote");
        // changes from the other tab arrive here, including by property
        h.js_in(
            &mut two,
            "localStorage.removeItem('a'); localStorage.b = 'again'; 0",
        );
        h.wait_js("events.join()", "a:1:null:two:true,b:two:again:two:true");
        assert_eq!(
            h.js("String(localStorage.a) + ' ' + localStorage.b"),
            "undefined again"
        );
        h.js("delete localStorage.b; 0");
        assert_eq!(h.js("String(localStorage.getItem('b'))"), "null");
        h.js("localStorage.setItem('x', 'y'); 0");
        h.js_in(&mut two, "events.length = 0; localStorage.clear(); 0");
        h.wait_js("events[events.length - 1]", "null:null:null:two:true");
        assert_eq!(h.js("localStorage.length"), "0");
        // 5 MiB per site: 3M characters are 6 MiB
        assert_eq!(
            h.js("try { localStorage.setItem('big', 'x'.repeat(3 * 1024 * 1024)); 'stored'; } catch (e) { e.name + ' ' + localStorage.length; }"),
            "QuotaExceededError 0"
        );
        // another site has its own storage
        h.js("localStorage.setItem('keep', 'vé\\n2'); sessionStorage.setItem('n', 1); 0");
        let mut other = h.open_tab(&format!("http://127.0.0.1:{other_port}/"));
        assert_eq!(
            h.js_in(&mut other, "localStorage.length + ' ' + events.length"),
            "0 0"
        );
        // sessionStorage stays with the tab across a navigation
        h.tab.navigate(&format!("{url}two"));
        h.wait("navigation", |h| {
            h.url().ends_with("/two") && h.core.borrow().is_settled()
        });
        assert_eq!(h.js("sessionStorage.getItem('s') + ' ' + sessionStorage.n + ' ' + localStorage.keep.length"), "mine 1 4");
    }
    // a new engine reads it back from disk
    assert!(store
        .join(format!("http%3A%2F%2F127.0.0.1%3A{port}.tsv"))
        .exists());
    let mut h = H::open_url(&url, fixture(&[]), opts());
    assert_eq!(
        h.js("localStorage.getItem('keep') + '|' + localStorage.length + '|' + sessionStorage.length"),
        "v\u{e9}\n2|1|0"
    );
    // without a storage directory nothing is written
    let mut temp = H::open_url(&url, fixture(&[]), NativeOptions::default());
    assert_eq!(
        temp.js("localStorage.setItem('t', 1); localStorage.length"),
        "1"
    );
    // documents without an origin have no storage
    let mut data = H::open_url(
        "data:text/html,<p>x</p>",
        fixture(&[]),
        NativeOptions::default(),
    );
    assert_eq!(
        data.js("try { localStorage; 'allowed'; } catch (e) { e.name; }"),
        "SecurityError"
    );
    drop((h, temp, data));
    let _ = std::fs::remove_dir_all(&store);
}

#[test]
fn mutation_observer() {
    let mut h = H::open(&[(
        "index.html",
        r#"<!doctype html><div id=root><p id=a class=x>text</p></div>
<script>
const fmt = (r) => r.type + ':' + (r.target.id || r.target.nodeName)
  + (r.type === 'attributes' ? ':' + r.attributeName + '=' + r.oldValue : '')
  + (r.type === 'childList' ? ':+' + r.addedNodes.length + '-' + r.removedNodes.length : '')
  + (r.type === 'characterData' ? ':' + r.oldValue : '');
const root = document.getElementById('root'), a = document.getElementById('a');
window.log = []; window.log2 = []; window.log3 = [];
const all = new MutationObserver((records, o) => log.push(records.map(fmt).join(' | ') + (o === all && records[0] instanceof MutationRecord ? '' : ' ?')));
all.observe(root, { childList: true, subtree: true, attributes: true, attributeOldValue: true, characterData: true, characterDataOldValue: true });
const titles = new MutationObserver((records) => log2.push(records.map(fmt).join(' | ')));
titles.observe(a, { attributeFilter: ['title'] });
window.step1 = () => {
  a.setAttribute('class', 'y');
  a.id = 'a2';
  const s = document.createElement('span');
  s.id = 's';
  root.appendChild(s);
  a.firstChild.data = 'new';
  Promise.resolve().then(() => log.push('then the later microtask'));
};
window.step2 = () => {
  a.title = 't';
  a.setAttribute('lang', 'en');
  a.remove();
  a.title = 'detached';
  root.innerHTML = '<b>1</b><i>2</i>';
  root.firstChild.textContent = 'one';
};
window.step3 = () => {
  root.setAttribute('data-x', '1');
  const taken = all.takeRecords().map(fmt).join();
  all.disconnect();
  root.setAttribute('data-y', '2');
  return taken + ' then ' + all.takeRecords().length;
};
const again = new MutationObserver((records) => {
  log3.push(records.length);
  if (log3.length < 3) root.setAttribute('data-n', String(log3.length));
});
window.step4 = () => {
  again.observe(root, { attributes: true });
  root.setAttribute('data-n', '0');
};
window.errors = [() => new MutationObserver(1), () => all.observe(root, {}), () => all.observe(null, { childList: true }), () => all.observe(root, { attributeOldValue: true, attributes: false })]
  .map((f) => { try { f(); return 'ok'; } catch (e) { return e.name; } }).join();
</script>"#,
    )]);
    assert_eq!(
        h.js("log.length + log2.length"),
        "0",
        "loading reports nothing"
    );
    h.js("step1(); 0");
    assert_eq!(
        h.js("log.join(' // ')"),
        // the first mutation queued the observers' microtask, before the
        // promise job (DOM standard; Chromium agrees, see the differential
        // suite's dom/mutation-observer)
        "attributes:a2:class=x | attributes:a2:id=a | childList:root:+1-0 | characterData:#text:text // then the later microtask"
    );
    h.js("log.length = 0; step2(); 0");
    assert_eq!(
        h.js("log.join(' // ')"),
        "attributes:a2:title=null | attributes:a2:lang=null | childList:root:+0-1 | childList:root:+2-1 | childList:B:+1-1"
    );
    // the filtered observer hears only about `title`, also once detached
    assert_eq!(
        h.js("log2.join(' // ')"),
        "attributes:a2:title=null | attributes:a2:title=null"
    );
    assert_eq!(h.js("step3()"), "attributes:root:data-x=null then 0");
    h.js("log.length = 0; step4(); 0");
    assert_eq!(h.js("log3.join() + ' ' + log.length"), "1,1,1 0");
    assert_eq!(h.js("errors"), "TypeError,TypeError,TypeError,TypeError");
    assert_eq!(h.console(), Vec::<String>::new());
}

#[test]
fn media_changes_and_unhandled_rejections() {
    let mut h = H::open(&[(
        "index.html",
        r#"<!doctype html><script>
window.log = [];
const narrow = matchMedia('(max-width: 500px)');
narrow.addEventListener('change', (e) => log.push('change ' + e.matches + ' ' + e.media));
narrow.addListener(() => log.push('listener ' + narrow.matches));
matchMedia('(min-width: 100px)').onchange = () => log.push('never: it stays true');
window.addEventListener('unhandledrejection', (e) => {
  log.push('unhandled ' + e.reason.message + ' ' + (e.promise instanceof Promise));
  if (e.reason.message === 'quiet') e.preventDefault();
});
Promise.reject(new Error('loud'));
Promise.reject(new Error('quiet'));
Promise.reject(new Error('caught')).catch(() => {});
const later = Promise.reject(new Error('caught in the same task'));
later.then(null, () => {});
(async () => { throw new TypeError('from an async function'); })();
</script>
<script type=module>
await Promise.resolve();
throw new RangeError('module failed after an await');
</script>"#,
    )]);
    h.wait("load", |h| h.core.borrow().load_fired());
    assert_eq!(
        h.js("log.join(' | ')"),
        "unhandled loud true | unhandled quiet true | unhandled from an async function true"
    );
    let console = h.console();
    let has = |what: &str| console.iter().any(|m| m.starts_with(what));
    assert!(has("Uncaught (in promise) Error: loud"), "{console:?}");
    assert!(
        has("Uncaught (in promise) TypeError: from an async function"),
        "{console:?}"
    );
    // a module script failing is an ordinary uncaught error
    assert!(
        has("Uncaught RangeError: module failed after an await"),
        "{console:?}"
    );
    assert_eq!(console.len(), 3, "{console:?}");
    // a narrower window flips the query, and back
    h.js("log.length = 0");
    let size = |width| Viewport {
        width,
        height: 600,
        scale: 1.0,
    };
    h.tab.resize(size(400));
    h.pump();
    assert_eq!(
        h.js("log.join(' | ') + ' ' + narrow.matches + ' ' + innerWidth"),
        "change true (max-width: 500px) | listener true true 400"
    );
    h.tab.resize(size(800));
    h.pump();
    assert_eq!(
        h.js("log.length + ' ' + log[2]"),
        "4 change false (max-width: 500px)"
    );
}

/// HTML's cloning steps apply to every node a deep `cloneNode` copies: a
/// script that has run stays "already started" in the copy (so it doesn't
/// run again when the copy is inserted), and form controls keep their
/// state. A script that appended a clone of its own container used to run
/// again from the clone, doubling the page until memory ran out.
#[test]
fn cloned_scripts_do_not_run_again() {
    let mut h = H::open(&[(
        "index.html",
        "<!doctype html><body><div id=a><script>window.runs = (window.runs || 0) + 1; \
         if (runs < 6) document.body.appendChild(document.getElementById('a').cloneNode(true));\
         </script><input id=t value=x><input id=c type=checkbox></div>",
    )]);
    assert_eq!(
        h.js("runs + ' ' + document.querySelectorAll('div').length"),
        "1 2"
    );
    // a clone of a script that never ran still runs once inserted, and so
    // does the original afterwards
    assert_eq!(
        h.js("(() => { const s = document.createElement('script'); s.textContent = 'window.k = (window.k || 0) + 1'; const c = s.cloneNode(true); document.body.append(c); const once = window.k; document.body.append(s); return once + ' ' + window.k; })()"),
        "1 2"
    );
    // form state inside a deep clone
    assert_eq!(
        h.js("(() => { document.getElementById('t').value = 'typed'; document.getElementById('c').checked = true; const k = document.getElementById('a').cloneNode(true); return k.querySelector('#t').value + ' ' + k.querySelector('#c').checked; })()"),
        "typed true"
    );
}

/// A navigation tells the next site where the user came from the way
/// browsers do by default (strict-origin-when-cross-origin): within a site
/// the whole address, but never the user name and password it may hold;
/// another site gets the origin only, also when a redirect leads there;
/// and an address the user typed gets nothing. `document.referrer` says
/// what the header said.
#[test]
fn navigations_send_only_the_referrer_the_policy_allows() {
    fn check(wrong: &mut Vec<String>, what: &str, got: &str, want: &str) {
        if got != want {
            wrong.push(format!("{what}: {got:?}, expected {want:?}"));
        }
    }
    let referer = |seen: &Seen, what: &str| {
        hit(seen, what)
            .headers
            .lines()
            .find_map(|l| l.strip_prefix("referer: "))
            .unwrap_or("none")
            .to_string()
    };
    let (other_listener, other) = bind();
    let to_other = format!("Location: http://127.0.0.1:{other}/after-hop\r\n");
    let (port, seen) = serve(vec![
        route(
            "/page?token=abc",
            "text/html",
            "",
            r#"<!doctype html><a id=same href="/next?q=1">same</a> <a id=hop href="/hop">hop</a>"#,
        ),
        route("/next?q=1", "text/html", "", "<!doctype html><p>next"),
        route("/hop", "text/plain", &to_other, "").status(302),
    ]);
    let other_seen = serve_on(
        other_listener,
        vec![
            route("/landing", "text/html", "", "<!doctype html><p>landing"),
            route("/after-hop", "text/html", "", "<!doctype html><p>after"),
            route("/typed", "text/html", "", "<!doctype html><p>typed"),
        ],
    );
    let site = format!("http://127.0.0.1:{port}");
    let (full, origin) = (format!("{site}/page?token=abc"), format!("{site}/"));
    let start = format!("http://user:secret@127.0.0.1:{port}/page?token=abc#frag");
    let mut h = H::open_url(&start, fixture(&[]), NativeOptions::default());
    let arrive = |h: &mut H, end: &str| {
        h.wait(end, |h| {
            h.url().split('#').next().unwrap_or("").ends_with(end) && h.core.borrow().is_settled()
        })
    };
    let mut wrong = Vec::new();

    // a link within the site
    h.click("#same");
    arrive(&mut h, "/next?q=1");
    let got = referer(&seen, "GET /next?q=1");
    check(&mut wrong, "same-site link", &got, &full);
    let got = h.js("document.referrer");
    check(&mut wrong, "  its document.referrer", &got, &full);

    // an address the user typed
    h.tab.navigate(&format!("http://127.0.0.1:{other}/typed"));
    arrive(&mut h, "/typed");
    let got = referer(&other_seen, "GET /typed");
    check(&mut wrong, "typed address", &got, "none");
    let got = h.js("document.referrer");
    check(&mut wrong, "  its document.referrer", &got, "");

    // a script sends the tab to another site
    h.tab.navigate(&start);
    arrive(&mut h, "/page?token=abc");
    h.js(&format!(
        "location.href = 'http://127.0.0.1:{other}/landing'; 1"
    ));
    arrive(&mut h, "/landing");
    let got = referer(&other_seen, "GET /landing");
    check(&mut wrong, "script to another site", &got, &origin);
    let got = h.js("document.referrer");
    check(&mut wrong, "  its document.referrer", &got, &origin);

    // a link within the site that redirects to another site
    h.tab.navigate(&start);
    arrive(&mut h, "/page?token=abc");
    h.click("#hop");
    arrive(&mut h, "/after-hop");
    let got = referer(&seen, "GET /hop");
    check(&mut wrong, "link to a redirect", &got, &full);
    let got = referer(&other_seen, "GET /after-hop");
    check(&mut wrong, "  where it led", &got, &origin);
    let got = h.js("document.referrer");
    check(&mut wrong, "  its document.referrer", &got, &origin);

    // the page itself was always typed, and the password goes nowhere
    let mut all: Vec<Hit> = seen.lock().unwrap().clone();
    all.extend(other_seen.lock().unwrap().iter().cloned());
    for x in &all {
        if x.line == "GET /page?token=abc" && x.headers.contains("referer:") {
            wrong.push(format!(
                "typed address {} sent a Referer:\n{}",
                x.line, x.headers
            ));
        }
        if x.headers.contains("secret") {
            wrong.push(format!("{} carried the password:\n{}", x.line, x.headers));
        }
    }
    assert!(
        wrong.is_empty(),
        "the referrer policy was not kept:\n{}",
        wrong.join("\n")
    );
}

/// `new URL` strips only C0 controls and spaces around its input, as the
/// URL Standard says: other white space, such as a no-break space, is part
/// of the URL (and gets percent-encoded).
#[test]
fn new_url_strips_only_c0_and_space() {
    let mut h = H::open(&[("index.html", "<!doctype html><p>x")]);
    let mut wrong = Vec::new();
    for (input, want) in [
        (
            "\\u00a0http://a.com/",
            "http://example.org/%C2%A0http://a.com/",
        ),
        (
            "\\u3000http://a.com/",
            "http://example.org/%E3%80%80http://a.com/",
        ),
        ("http://a.com/x\\u00a0", "http://a.com/x%C2%A0"),
        (" \\t\\u0001http://a.com/ \\n", "http://a.com/"),
    ] {
        let got = h.js(&format!("new URL('{input}', 'http://example.org/').href"));
        if got != want {
            wrong.push(format!("{input}: {got}, expected {want}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// F73: lengths past what layout can hold (`calc(1e308px * 10)`) are
/// clamped like Chromium's layout units, so scripts never read NaN or
/// Infinity back. The page is D's `nan.html`.
#[test]
fn huge_lengths_never_reach_scripts_as_nan_or_infinity() {
    let page = r#"<!doctype html><style>body{margin:8px;font:14px sans-serif} #w{width:calc(1e308px * 10)}</style>
<div id="w">
<div id="a" style="width:50%;margin:0 auto">a</div>
<div id="b" style="margin-left:auto;margin-right:auto;width:100px">b</div>
<p id="c" style="text-align:center">c</p><p id="d" style="text-align:right">d</p>
<div id="e" style="display:flex;justify-content:center"><span>e</span></div>
<div id="f" style="display:flex;justify-content:space-between"><span>f1</span><span>f2</span></div>
<div id="g" style="position:relative;left:50%">g</div>
<div id="h" style="position:relative"><div style="position:absolute;right:0;width:10px">h</div><div style="position:absolute;left:0;right:0;margin:auto;width:10px">h2</div></div>
<table id="t" style="width:100%"><tr><td style="width:50%">t1</td><td>t2</td></tr></table>
<div id="i" style="float:right">i</div><div id="j" style="display:inline-block;width:50%">j</div>
</div>
<div id="x" style="height:calc(1e308px * 10)">x</div><div id="y">after</div>"#;
    let mut h = H::open(&[("index.html", page)]);
    let bad = h.js(
        "(() => { const bad = [];
        const check = (what, v) => { if (typeof v === 'number' && !Number.isFinite(v)) bad.push(what + '=' + v); };
        for (const e of document.querySelectorAll('*')) {
          const name = e.tagName.toLowerCase() + (e.id ? '#' + e.id : '');
          const r = e.getBoundingClientRect();
          for (const k of ['left', 'top', 'right', 'bottom', 'width', 'height']) check(name + '.rect.' + k, r[k]);
          for (const k of ['offsetLeft', 'offsetTop', 'offsetWidth', 'offsetHeight', 'clientWidth', 'clientHeight', 'scrollWidth', 'scrollHeight']) check(name + '.' + k, e[k]);
        }
        return bad.join(' ') || 'none'; })()",
    );
    assert_eq!(bad, "none");
    // as wide and as tall as layout allows (2^25 px), and the next box below
    let rect =
        |id: &str, k: &str| format!("document.getElementById('{id}').getBoundingClientRect().{k}");
    assert_eq!(h.js(&rect("w", "width")), "33554432");
    assert_eq!(h.js(&rect("x", "height")), "33554432");
    let below = format!("{} > {}", rect("y", "top"), rect("x", "top"));
    assert_eq!(h.js(&below), "true");
}

// Matrix gaps (verification pass, D's report section 6): behaviours of the
// scripts/fetch/XHR/CORS/storage matrix that worked when tried by hand but
// that no test asserted. G6 is in fetch.rs, G7 in js/net.rs, the
// --temp-profile half of G8 in cellsurf's e2e tests.

/// G1 (an async classic script), G2 (inserted classic scripts, external
/// and inline), G3 (import map `scopes`), G5 (XHR `onreadystatechange`).
#[test]
fn async_inserted_and_scoped_scripts() {
    let mut h = H::open(&[
        (
            "index.html",
            r#"<!doctype html><script>window.log = [];</script>
<script type=importmap>{"imports": {"dep": "./v1/dep.js"}, "scopes": {"./scoped/": {"dep": "./v2/dep.js"}}}</script>
<script async src="as.js"></script>
<script>log.push('inline');
const s = document.createElement('script'); s.src = 'ins.js'; document.head.appendChild(s);
const t = document.createElement('script'); t.textContent = "log.push('inserted inline')"; document.head.appendChild(t);
window.addEventListener('load', () => log.push('load'));
const x = new XMLHttpRequest(); window.rs = []; x.onreadystatechange = () => rs.push(x.readyState); x.open('GET', 'as.js'); x.send();
</script>
<script type=module>import d from 'dep'; import s from './scoped/use.js'; window.scoped = d + ' ' + s;</script>"#,
        ),
        ("as.js", "log.push('async ran');"),
        (
            "ins.js",
            "log.push('inserted src ' + document.currentScript.src.split('/').pop());",
        ),
        ("v1/dep.js", "export default 'v1';"),
        ("v2/dep.js", "export default 'v2';"),
        (
            "scoped/use.js",
            "import d from 'dep'; export default 'scoped sees ' + d;",
        ),
    ]);
    h.wait("load", |h| h.core.borrow().load_fired());
    let log = h.js("log.join(' | ')");
    // an inserted inline script runs at once; async and inserted external
    // scripts run later, before load
    assert!(log.starts_with("inline | inserted inline | "), "{log}");
    assert!(
        log.contains("async ran")
            && log.contains("inserted src ins.js")
            && log.ends_with(" | load"),
        "{log}"
    );
    // a module under ./scoped/ resolves `dep` through the scope
    assert_eq!(h.js("scoped"), "v1 scoped sees v2");
    h.wait_js("rs.join()", "1,2,3,4");
    assert_eq!(h.console(), Vec::<String>::new());
}

/// G4 (XHR `withCredentials`) and G10 (a credentialed request to a server
/// that names the page's origin exactly but sends no
/// `Access-Control-Allow-Credentials`).
#[test]
fn xhr_with_credentials() {
    let (listener, port) = bind();
    let (other_listener, other) = bind();
    let acao = format!("Access-Control-Allow-Origin: http://127.0.0.1:{port}\r\n");
    let creds = format!("{acao}Access-Control-Allow-Credentials: true\r\n");
    let other_seen = serve_on(
        other_listener,
        vec![
            route("/plain", "text/plain", &acao, "plain"),
            route("/creds", "text/plain", &creds, "creds"),
            route("/nocreds", "text/plain", &acao, "nocreds"),
        ],
    );
    let page = format!(
        r#"<!doctype html><script>
window.out = {{}};
const go = (name, path, wc) => {{ const x = new XMLHttpRequest(); x.open('GET', 'http://127.0.0.1:{other}' + path);
  x.withCredentials = wc; x.onload = () => {{ out[name] = x.responseText; }}; x.onerror = () => {{ out[name] = 'error'; }}; x.send(); }};
go('plain', '/plain', false); go('creds', '/creds', true); go('nocreds', '/nocreds', true);
</script>"#
    );
    let _seen = serve_on(
        listener,
        vec![route("/", "text/html", "Set-Cookie: sid=1\r\n", &page)],
    );
    let mut h = open_port(port);
    h.wait_js("Object.keys(out).length", "3");
    assert_eq!(
        h.js("out.plain + ' ' + out.creds + ' ' + out.nocreds"),
        "plain creds error"
    );
    // the cookie of 127.0.0.1 goes along only when credentials are asked for
    assert!(!hit(&other_seen, "GET /plain").headers.contains("cookie:"));
    assert!(hit(&other_seen, "GET /creds")
        .headers
        .contains("cookie: sid=1"));
    let console = h.console().join("\n");
    assert!(
        console.contains("Access-Control-Allow-Credentials"),
        "{console}"
    );
}

/// G8: without a storage directory (cellsurf's --temp-profile) the items
/// live in memory only; with one they reach the disk.
#[test]
fn storage_without_a_directory_writes_nothing() {
    let store = std::env::temp_dir().join(format!("cs-native-nostore-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&store);
    let (port, _seen) = serve(vec![route("/", "text/html", "", "<!doctype html>")]);
    let url = format!("http://127.0.0.1:{port}/");
    let file = store.join(format!("http%3A%2F%2F127.0.0.1%3A{port}.tsv"));
    let with_dir = || NativeOptions {
        storage_dir: Some(store.clone()),
        ..NativeOptions::default()
    };
    {
        let mut temp = H::open_url(&url, fixture(&[]), NativeOptions::default());
        assert_eq!(
            temp.js("localStorage.setItem('t', 1); localStorage.length"),
            "1"
        );
    }
    let mut h = H::open_url(&url, fixture(&[]), with_dir());
    assert_eq!(h.js("String(localStorage.getItem('t'))"), "null");
    drop(h);
    assert!(
        std::fs::read_dir(&store).map_or(true, |d| d.count() == 0),
        "nothing was stored, so nothing is written"
    );
    // the same page with a directory does write
    let mut h = H::open_url(&url, fixture(&[]), with_dir());
    h.js("localStorage.setItem('u', 2); 0");
    drop(h);
    assert!(
        std::fs::read_to_string(&file).is_ok_and(|s| s.contains("u\t2")),
        "{file:?}"
    );
    let _ = std::fs::remove_dir_all(&store);
}

/// G11: an async module script runs when its graph has loaded: not while
/// the document is parsed (so after the classic script that follows it),
/// and before `load`.
#[test]
fn async_module_runs_after_parsing_and_before_load() {
    let mut h = H::open(&[
        (
            "index.html",
            r#"<!doctype html><script>window.order = []; addEventListener('load', () => order.push('load'));</script>
<script type=module async src="b.js"></script>
<script>order.push('classic inline');</script>"#,
        ),
        ("b.js", "import './dep.js'; order.push('async module');"),
        ("dep.js", "order.push('dep');"),
    ]);
    h.wait("load", |h| h.core.borrow().load_fired());
    assert_eq!(
        h.js("order.join(' | ')"),
        "classic inline | dep | async module | load"
    );
}

/// Browsers fire `scroll` whenever the scroll position changes, whatever
/// moved it: fragment navigation, `scrollIntoView()`, `scrollTo()`,
/// find-in-page, Home/End, history traversal; and one event per change,
/// also for the wheel and arrow keys, which already fired one.
#[test]
fn every_scroll_position_change_fires_scroll() {
    /// Do `act`; then exactly one more `scroll` event must arrive and the
    /// page must have moved.
    fn scrolls(h: &mut H, n: &mut u32, what: &str, act: impl FnOnce(&mut H)) {
        let before = h.js("scrollY");
        act(h);
        *n += 1;
        let want = n.to_string();
        // dispatched on a later turn of the event loop, as in browsers
        let start = Instant::now();
        loop {
            let got = h.js("n");
            if got == want {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "{what}: {got} scroll events, wanted {want}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        h.run_for(Duration::from_millis(30));
        assert_eq!(h.js("n"), want, "{what}: more than one scroll event");
        assert_ne!(h.js("scrollY"), before, "{what}: the page did not move");
    }
    let mut h = H::open(&[(
        "index.html",
        r#"<!doctype html><body style="margin:0"><div style="height:3000px">top</div>
<p id="far">far away</p><div style="height:3000px"></div>
<script>window.n = 0; addEventListener('scroll', () => { n++; });</script>"#,
    )]);
    h.run_for(Duration::from_millis(30));
    assert_eq!(h.js("n + ' ' + scrollY"), "0 0", "loading fires none");
    let mut n = 0;
    let n = &mut n;
    scrolls(&mut h, n, "location.hash", |h| {
        h.js("location.hash = '#far'; 0");
    });
    scrolls(&mut h, n, "scrollTo", |h| {
        h.js("scrollTo(0, 0); 0");
    });
    scrolls(&mut h, n, "scrollIntoView", |h| {
        h.js("document.getElementById('far').scrollIntoView(); 0");
    });
    scrolls(&mut h, n, "scrollTop", |h| {
        h.js("document.documentElement.scrollTop = 0; 0");
    });
    scrolls(&mut h, n, "find in page", |h| {
        h.tab.find("away", true, false)
    });
    scrolls(&mut h, n, "End", |h| h.key(Key::End));
    scrolls(&mut h, n, "Home", |h| h.key(Key::Home));
    scrolls(&mut h, n, "Down", |h| h.key(Key::Down));
    scrolls(&mut h, n, "history.back", |h| {
        h.js("history.back(); 0");
    });
    scrolls(&mut h, n, "history.forward", |h| {
        h.js("history.forward(); 0");
    });
}

/// A scroll listener that scrolls again gets one event per frame (33 ms),
/// as in browsers, not one per turn of the loop.
#[test]
fn a_listener_that_keeps_scrolling_gets_one_event_per_frame() {
    let mut h = H::open(&[(
        "index.html",
        r#"<!doctype html><body style="margin:0"><div style="height:100000px"></div>
<script>window.n = 0; addEventListener('scroll', () => { n++; scrollBy(0, 1); });</script>"#,
    )]);
    let start = Instant::now();
    h.js("scrollBy(0, 1); 0");
    h.run_for(Duration::from_millis(300));
    let n: u128 = h.js("n").parse().unwrap();
    let frames = start.elapsed().as_millis() / 33 + 2;
    assert!(
        (2..=frames).contains(&n),
        "{n} events in {:?}",
        start.elapsed()
    );
}

/// F94: following an in-page link remembers where the page was, so Back
/// returns there (it returned to the link's target).
#[test]
fn back_after_an_in_page_link_returns_to_where_the_page_was() {
    let mut h = H::open(&[(
        "index.html",
        r##"<!doctype html><body style="margin:0;font:16px sans-serif"><div style="height:700px">top</div>
<a href="#far">to far</a><div style="height:3000px"></div><p id="far">far away</p><div style="height:3000px"></div>"##,
    )]);
    h.js("scrollTo(0, 500); 0");
    h.click("a");
    h.wait_js("location.hash", "#far");
    assert_ne!(h.js("scrollY"), "500", "the link scrolled");
    h.js("history.back(); 0");
    h.wait_js("location.hash", "");
    assert_eq!(h.js("scrollY"), "500");
    // and Forward goes back to the target
    h.js("history.forward(); 0");
    h.wait_js("location.hash", "#far");
    assert_eq!(
        h.js("Math.round(document.getElementById('far').getBoundingClientRect().top)"),
        "0"
    );
}

/// The offsets and counts of CharacterData's methods and `splitText` are
/// WebIDL `unsigned long`s: undefined and NaN are 0, -1 is 2^32 - 1, an
/// offset past the end throws IndexSizeError and a count past the end
/// stops there. They were used as raw values in `slice`, where an
/// undefined end means "to the end" and `slice(NaN)` means "from the
/// start": `t.replaceData(undefined, 0, "x")` doubled the text, so a few
/// calls in a loop made a node of hundreds of megabytes.
#[test]
fn character_data_offsets_are_unsigned_longs() {
    let mut h = H::open(&[("index.html", "<p>x</p>")]);
    assert_eq!(
        h.js("(() => { const t = document.createTextNode('abc'), r = []; \
              t.replaceData(undefined, 0, 'x'); r.push(t.data); \
              t.insertData(undefined, 'y'); r.push(t.data); \
              t.deleteData(NaN, 1); r.push(t.data); \
              t.replaceData(1, 2 ** 32 + 1, 'z'); r.push(t.data); \
              t.deleteData(1, -1); r.push(t.data); \
              r.push(t.substringData(undefined, 2)); \
              for (const f of [() => t.insertData(-1, 'q'), () => t.deleteData(5, 1), () => t.replaceData(2 ** 32 - 1, 0, ''), () => t.substringData(9, 1), () => t.splitText(-1)]) { \
                try { f(); r.push('no error'); } catch (e) { r.push(e.name); } } \
              const u = document.createTextNode('abc'), v = u.splitText(undefined); r.push(JSON.stringify(u.data + '|' + v.data)); \
              return r.join(' '); })()"),
        "xabc yxabc xabc xzbc x x IndexSizeError IndexSizeError IndexSizeError IndexSizeError IndexSizeError \"|abc\""
    );
    // calls in a loop no longer grow the text
    assert_eq!(
        h.js("(() => { const c = document.createComment('ab'); for (let i = 0; i < 40; i++) { c.replaceData(undefined, 1, 'c'); c.insertData(NaN, ''); c.deleteData(undefined, 0); } return c.data; })()"),
        "cb"
    );
}

/// `load_settled` reports whether the page settled before its timeout: a
/// static page does, a page still waiting on a stylesheet that never
/// answers does not.
#[test]
fn load_settled_reports_whether_the_page_settled() {
    // a server that accepts connections and never answers
    let (_hang, hang_port) = bind();
    let dir = fixture(&[
        ("calm.html", "<p>hello</p>"),
        (
            "busy.html",
            &format!(
                r#"<p>x</p><link rel="stylesheet" href="http://127.0.0.1:{hang_port}/s.css">"#
            ),
        ),
    ]);
    let viewport = Viewport {
        width: 800,
        height: 600,
        scale: 1.0,
    };
    let url = |name: &str| format!("file://{}", dir.join(name).display());
    let fonts = Arc::new(cs_font::FontDb::system());
    let calm = crate::load_settled(
        &url("calm.html"),
        viewport,
        Duration::from_secs(20),
        Duration::from_millis(1),
        fonts.clone(),
    )
    .unwrap();
    assert!(calm.settled, "a static page should settle");
    let busy = crate::load_settled(
        &url("busy.html"),
        viewport,
        Duration::from_millis(200),
        Duration::from_millis(1),
        fonts,
    )
    .unwrap();
    assert!(
        !busy.settled,
        "a page waiting on a hung stylesheet should time out"
    );
}

#[test]
fn template_contents_are_a_separate_fragment() {
    let mut h = H::open(&[(
        "index.html",
        "<body><template id=t><p class=in>a</p><b>b</b></template><div id=d></div>",
    )]);
    let t = "document.getElementById('t')";
    assert_eq!(
        h.js(&format!(
            "{t}.childNodes.length + ',' + {t}.content.childNodes.length + ',' + ({t}.content.nodeType)"
        )),
        "0,2,11"
    );
    assert_eq!(h.js("document.querySelector('.in')"), "null");
    assert_eq!(
        h.js(&format!("{t}.content.querySelector('.in').textContent")),
        "a"
    );
    assert_eq!(h.js(&format!("{t}.content === {t}.content")), "true");
    assert_eq!(
        h.js(&format!("{t}.innerHTML")),
        "<p class=\"in\">a</p><b>b</b>"
    );
    h.js(&format!("{t}.innerHTML = '<i>x</i><tr><td>c'"));
    assert_eq!(h.js(&format!("{t}.content.childNodes.length")), "2");
    h.js(&format!("{t}.innerHTML = '<tr><td>c</td></tr>'"));
    assert_eq!(
        h.js(&format!(
            "{t}.content.firstChild.nodeName + {t}.childNodes.length"
        )),
        "TR0"
    );
    // a clone keeps the contents apart; so does importNode
    assert_eq!(
        h.js(&format!(
            "const c = {t}.cloneNode(true); c.content !== {t}.content && c.innerHTML + c.content.childNodes.length"
        )),
        "<tr><td>c</td></tr>1"
    );
    assert_eq!(
        h.js(&format!(
            "document.importNode({t}, true).content.firstChild.nodeName"
        )),
        "TR"
    );
    assert_eq!(
        h.js(&format!("{t}.cloneNode(false).content.childNodes.length")),
        "0"
    );
    // a created template works the same; its contents can be adopted
    h.js("const n = document.createElement('template'); n.innerHTML = '<span>q</span>'; document.getElementById('d').appendChild(n.content.cloneNode(true))");
    assert_eq!(
        h.js("document.getElementById('d').innerHTML"),
        "<span>q</span>"
    );
    assert_eq!(
        h.js("getComputedStyle(document.getElementById('t')).display"),
        "none"
    );
}

#[test]
fn noscript_is_hidden_when_scripts_run() {
    let mut h = H::open(&[(
        "index.html",
        "<style>noscript{display:block}</style><body>a<noscript><p>turn on JavaScript</p></noscript> b",
    )]);
    assert_eq!(h.js("document.body.innerText"), "a b");
}

#[test]
fn inner_text_is_the_rendered_text() {
    let mut h = H::open(&[(
        "index.html",
        "<style>.u{text-transform:uppercase}.g{visibility:hidden}.c{text-transform:capitalize}</style>\
<body><div id=a>  a <b>b</b>\n<i style='display:none'>hidden</i><span>  c  </span></div>\
<div id=p><p>one</p><p>two<br>three</p>tail</div>\
<div id=t><table><tr><td>a</td><td>b</td></tr><tr><td>c</td><td>d</td></tr></table></div>\
<div id=w>x <span class=u>up  per</span> <span class=g>gone</span> y</div>\
<pre id=r>  keep\n  this  </pre>\
<div id=bl><div>1</div><div>2</div><span>3</span> <span>4</span></div>\
<div id=cap class=c>hello wORLD <b>nested word</b></div>\
<div id=l>a<ul><li>x</li><li>y</li></ul>b</div>",
    )]);
    let it = |h: &mut H, id: &str| {
        h.js(&format!(
            "JSON.stringify(document.getElementById('{id}').innerText)"
        ))
    };
    assert_eq!(it(&mut h, "a"), r#""a b c""#);
    assert_eq!(it(&mut h, "p"), r#""one\n\ntwo\nthree\n\ntail""#);
    assert_eq!(it(&mut h, "t"), r#""a\tb\nc\td""#);
    assert_eq!(it(&mut h, "w"), r#""x UP PER y""#);
    assert_eq!(it(&mut h, "r"), r#""  keep\n  this  ""#);
    assert_eq!(it(&mut h, "bl"), r#""1\n2\n3 4""#);
    assert_eq!(it(&mut h, "cap"), r#""Hello WORLD Nested Word""#);
    assert_eq!(it(&mut h, "l"), r#""a\nx\ny\nb""#);
    // not rendered: the text content; a detached element too
    assert_eq!(
        h.js("const e = document.createElement('div'); e.innerHTML = 'a <b>b</b>\\n c'; JSON.stringify(e.innerText)"),
        r#""a b\n c""#
    );
    assert_eq!(
        h.js("JSON.stringify(document.querySelector('i').innerText)"),
        r#""hidden""#
    );
    // the setter: text and <br>
    h.js("const a = document.getElementById('a'); a.innerText = 'x\\ny\\r\\nz'");
    assert_eq!(
        h.js("document.getElementById('a').innerHTML"),
        "x<br>y<br>z"
    );
    h.js("document.getElementById('a').innerText = ''");
    assert_eq!(h.js("document.getElementById('a').childNodes.length"), "0");
}

#[test]
fn style_declarations_expand_and_compose_shorthands() {
    let mut h = H::open(&[(
        "index.html",
        "<p id=p style='color: red; margin: 1px 2px'>p</p><div id=d></div>",
    )]);
    assert_eq!(
        h.js("const s = document.getElementById('p').style; [s.marginLeft, s.marginTop, s.margin, s.length, s.cssText].join('|')"),
        "2px|1px|1px 2px|5|color: red; margin: 1px 2px;"
    );
    assert_eq!(
        h.js("s.marginLeft = '3px'; s.cssText"),
        "color: red; margin: 1px 2px 1px 3px;"
    );
    assert_eq!(h.js("s.removeProperty('margin'); s.cssText"), "color: red;");
    assert_eq!(
        h.js("const d = document.getElementById('d').style; d.border = '1px solid red'; [d.borderTopWidth, d.borderLeftColor, d.border, d.borderWidth, d.cssText].join('|')"),
        "1px|red|1px solid red|1px|border: 1px solid red;"
    );
    assert_eq!(
        h.js("d.borderTopColor = 'blue'; [d.border === '', d.borderStyle, d.cssText].join('|')"),
        "true|solid|border-width: 1px; border-style: solid; border-color: blue red red;"
    );
    assert_eq!(
        h.js("d.cssText = ''; d.paddingTop = '1px'; d.paddingBottom = '1px'; d.paddingLeft = '2px'; const a = d.padding === ''; d.paddingRight = '2px'; a + d.padding"),
        "true1px 2px"
    );
    assert_eq!(
        h.js("d.cssText = ''; d.border = 'none'; [d.border, d.borderTop, d.cssText].join('|')"),
        "none|none|border: none;"
    );
    assert_eq!(
        h.js("d.cssText = ''; d.marginTop = '1px'; d.margin = 'var(--m)'; [d.marginTop, d.getPropertyValue('margin'), d.length].join('|')"),
        "|var(--m)|1"
    );
    assert_eq!(
        h.js(
            "d.cssText = 'margin: 1px !important'; d.getPropertyPriority('margin-top') + d.cssText"
        ),
        "important".to_string() + "margin: 1px !important;"
    );
}

#[test]
fn scripts_in_templates_and_has_in_the_page() {
    let mut h = H::open(&[(
        "index.html",
        "<body><template><script>window.bad = 1</script><script type=module>window.bad = 2</script></template>\
<script>window.good = 1</script><ul><li id=a><b></b></li><li id=b></li></ul>",
    )]);
    assert_eq!(h.js("typeof window.bad + ',' + window.good"), "undefined,1");
    // a script cloned out of the template runs once inserted
    h.js("document.body.appendChild(document.querySelector('template').content.firstChild.cloneNode(true))");
    assert_eq!(h.js("String(window.bad)"), "1");
    assert_eq!(
        h.js("[...document.querySelectorAll('li:has(> b)')].map(e => e.id).join()"),
        "a"
    );
}

#[test]
fn offset_parent_is_the_box_offsets_count_from() {
    let page = r#"<!doctype html><style>body { margin: 8px }</style>
<div id=rel style="position: relative; margin-left: 30px; border: 2px solid; padding: 5px">
<div id=plain>a<b id=deep>b</b></div><div id=abs style="position: absolute; left: 7px; top: 9px">c</div></div>
<div id=fixed style="position: fixed; left: 4px; top: 6px"><i id=in>d</i></div>
<div id=moved style="transform: translateX(5px)"><div id=held style="position: fixed">e</div></div>
<table><tr><td id=td><span id=cell>f</span></table><div id=none style="display: none">g</div>
<p id=text>h</p>"#;
    let mut h = H::open(&[("index.html", page)]);
    let js = "['rel', 'plain', 'deep', 'abs', 'fixed', 'in', 'held', 'cell', 'td', 'none', 'text']
        .map((i) => { const p = document.getElementById(i).offsetParent; return p && (p.id || p.localName); }).join()";
    assert_eq!(h.js(js), "body,rel,rel,rel,,fixed,moved,td,table,,body");
    // a script that walks up the page ends
    assert_eq!(
        h.js("[document.body.offsetParent, document.documentElement.offsetParent, document.createElement('p').offsetParent].join('|')"),
        "||"
    );
    let at = "['rel', 'plain', 'abs', 'fixed', 'in'].map((i) => { const e = document.getElementById(i); return e.offsetLeft + ' ' + e.offsetTop; }).join()";
    assert_eq!(h.js(at), "38 8,5 5,7 9,4 6,0 0");
    assert_eq!(
        h.js("document.body.offsetLeft + document.body.offsetTop"),
        "0"
    );
}

/// Long chains of promise jobs give way to input and are finished before
/// the next timer; endless ones are stopped.
#[test]
fn promise_jobs_take_turns() {
    crate::js::set_task_budget(Duration::from_millis(200));
    let mut h = H::open(&[("index.html", "<!doctype html><p>x")]);
    // 500 ms in all, more than one job may take
    h.js("window.log = []; window.n = 0;
        const busy = () => { const t = performance.now(); while (performance.now() - t < 10); };
        setTimeout(() => log.push('timer ' + n));
        (async () => { for (; n < 50; n++) { busy(); await null; } log.push('done'); })(); 0");
    let seen: u32 = h.js("n").parse().unwrap();
    assert!((5..45).contains(&seen), "{seen} jobs ran before the answer");
    h.run_for(Duration::from_millis(1500));
    assert_eq!(h.js("log.join()"), "done,timer 50");
    assert!(!h.console().join("\n").contains("stopped"));
    // a job that runs too long loses its turn, not everyone's
    h.js("log = []; Promise.resolve().then(() => { for (;;); }); Promise.resolve().then(() => log.push('next')); 0");
    h.run_for(Duration::from_millis(400));
    assert_eq!(h.js("log.join()"), "next");
    // and an endless chain ends after a while
    h.js("log = []; const again = () => Promise.resolve().then(again); again(); setTimeout(() => log.push('timer')); 0");
    h.run_for(Duration::from_millis(2000));
    assert_eq!(h.js("log.join()"), "timer");
    assert!(h.console().join("\n").contains("promise jobs were stopped"));
}

/// Every timer of a turn may take its whole budget; the tab still has to
/// get back to input in between.
#[test]
fn slow_timers_take_turns() {
    let mut h = H::open(&[("index.html", "<!doctype html><p>x")]);
    h.js("window.ran = 0; for (let i = 0; i < 30; i++) setTimeout(() => { const t = performance.now(); while (performance.now() - t < 30); ran++; })");
    std::thread::sleep(std::time::Duration::from_millis(5));
    // one or two turns pass until the answer
    let ran: u32 = h.js("ran").parse().unwrap();
    assert!((1..10).contains(&ran), "{ran} timers ran before the answer");
}

#[test]
fn css_transforms_in_geometry_and_clicks() {
    let page = r#"<!doctype html><body style="margin:0">
<div id="r" style="position:absolute;left:100px;top:100px;width:100px;height:20px;transform:rotate(90deg);background:red"></div>
<div id="t" style="position:absolute;left:300px;top:100px;width:50px;height:50px;transform:translate(10px,20px) scale(2)"></div>
<script>window.log = [];
document.getElementById('r').addEventListener('click', () => log.push('r'));</script>"#;
    let mut h = H::open(&[("index.html", page)]);
    let rect = |h: &mut H, id: &str| {
        h.js(&format!(
            "(() => {{ const r = document.getElementById('{id}').getBoundingClientRect(); return [r.left, r.top, r.width, r.height].map(Math.round).join(); }})()"
        ))
    };
    // 100x20 turned about (150, 110): 20 wide, 100 tall
    assert_eq!(rect(&mut h, "r"), "140,60,20,100");
    // 50x50 doubled about its centre and moved
    assert_eq!(rect(&mut h, "t"), "285,95,100,100");
    // layout metrics are not transformed
    assert_eq!(
        h.js("(() => { const e = document.getElementById('r'); return [e.offsetWidth, e.offsetHeight, e.offsetLeft, e.offsetTop].join(); })()"),
        "100,20,100,100"
    );
    // a click on the rotated box's new area lands on it, one on its old area does not
    assert_eq!(
        h.js("document.elementFromPoint(150, 70).id + ',' + (document.elementFromPoint(105, 110) || {id: 'none'}).id"),
        "r,none"
    );
    h.click("#r");
    assert_eq!(h.js("log.join()"), "r");
}

/// Where the page has no box (below a short body, or outside the window
/// during a drag), pointer events go to the root element.
#[test]
fn pointer_events_off_every_box_reach_the_root_element() {
    let mut h = H::open(&[(
        "a.html",
        "<style>body{margin:0;height:20px}</style><script>var log=[];\
         for (const t of ['mousedown','mousemove','mouseup','click'])\
           document.addEventListener(t, e => log.push(t + ':' + e.target.localName))</script>",
    )]);
    h.mouse(MouseKind::Down(MouseButton::Left), 50.0, 300.0, 1);
    h.mouse(MouseKind::Move, 50.0, -40.0, 1);
    h.mouse(MouseKind::Up(MouseButton::Left), 50.0, 300.0, 1);
    assert_eq!(
        h.js("log.join()"),
        "mousedown:html,mousemove:html,mouseup:html,click:html"
    );
}

/// Inner scrolling: the wheel scrolls the innermost scroll container under
/// the pointer until it can't move, then the page; scripts read and set the
/// offsets; the content is painted and hit-tested where it scrolled to; the
/// element gets `scroll` events that don't bubble.
#[test]
fn inner_scrolling_with_the_wheel_keys_and_scripts() {
    let page = r#"<!doctype html><body style="margin:0;height:3000px">
<div id="box" style="position:absolute;left:0;top:0;width:200px;height:100px;overflow:auto">
<div id="a" style="height:100px;background:rgb(255,0,0)"></div>
<div id="b" style="height:100px;background:rgb(0,0,255)"></div>
<div id="c" style="height:200px;background:rgb(0,255,0)"></div></div>
<div id="hid" style="position:absolute;left:300px;top:0;width:100px;height:100px;overflow:hidden">
<div style="height:300px"></div></div>
<script>for (const id of ['box', 'a', 'b', 'c', 'hid']) window[id] = document.getElementById(id);
window.ev = 0; window.bubbled = 0;
box.addEventListener('scroll', () => ev++);
document.addEventListener('scroll', () => bubbled++, true);
window.pageEv = 0; addEventListener('scroll', e => { if (e.target === document) pageEv++; });</script>"#;
    let mut h = H::open(&[("index.html", page)]);
    let px = |h: &H, x: u32, y: u32| -> [u8; 3] {
        let f = h.tab.frame();
        let i = ((y * f.width + x) * 4) as usize;
        [f.pixels[i], f.pixels[i + 1], f.pixels[i + 2]]
    };
    let wheel = |h: &mut H, x: f32, y: f32, dy: i32| {
        h.mouse(
            MouseKind::Wheel {
                dx: 0.0,
                dy: dy as f32 * 100.0,
            },
            x,
            y,
            0,
        );
    };
    // 400px of content in a 100px box
    assert_eq!(
        h.js("[box.scrollTop, box.scrollHeight, box.clientHeight, box.scrollWidth].join()"),
        "0,400,100,200"
    );
    h.wait("first paint", |h| px(h, 50, 50) == [255, 0, 0]);

    // one notch (100px) scrolls the box, not the page
    wheel(&mut h, 50.0, 50.0, 1);
    assert_eq!(h.js("box.scrollTop + ',' + scrollY"), "100,0");
    h.wait("the box to repaint", |h| px(h, 50, 50) == [0, 0, 255]);
    h.wait_js("ev", "1");
    // the event did not bubble to the page's listeners (capture still sees it)
    assert_eq!(h.js("pageEv"), "0");
    // geometry and hit testing follow the content
    assert_eq!(h.js("document.elementFromPoint(50, 50).id"), "b");
    assert_eq!(h.js("b.getBoundingClientRect().top"), "0");
    assert_eq!(h.js("c.getBoundingClientRect().top"), "100");

    // at the end of the box the wheel scrolls the page
    wheel(&mut h, 50.0, 50.0, 1);
    wheel(&mut h, 50.0, 50.0, 1);
    assert_eq!(h.js("box.scrollTop + ',' + scrollY"), "300,0");
    wheel(&mut h, 50.0, 50.0, 1);
    assert_eq!(h.js("box.scrollTop + ',' + scrollY"), "300,100");
    h.js("scrollTo(0, 0)");

    // scripts: scrollTop, scrollTo with options, scrollBy, clamping
    assert_eq!(
        h.js("box.scrollTop = 50; const t1 = box.scrollTop; box.scrollTo({top: 9999}); const t2 = box.scrollTop; box.scrollBy(0, -100); [t1, t2, box.scrollTop].join()"),
        "50,300,200"
    );
    assert_eq!(h.js("box.scrollTop = -5; box.scrollTop"), "0");
    h.wait_js("ev > 1", "true");

    // overflow:hidden scrolls by script only: the wheel goes to the page
    wheel(&mut h, 350.0, 50.0, 1);
    assert_eq!(h.js("hid.scrollTop + ',' + scrollY"), "0,100");
    assert_eq!(h.js("hid.scrollTop = 20; hid.scrollTop"), "20");
    h.js("scrollTo(0, 0)");

    // the arrow keys scroll the box that was clicked last
    h.mouse(MouseKind::Down(MouseButton::Left), 50.0, 50.0, 1);
    h.mouse(MouseKind::Up(MouseButton::Left), 50.0, 50.0, 1);
    h.key(Key::Down);
    assert_eq!(h.js("box.scrollTop + ',' + scrollY"), "40,0");

    // a relayout keeps the offset, clamped to the new content
    assert_eq!(h.js("box.scrollTop = 300; box.scrollTop"), "300");
    h.js("c.style.height = '0px'");
    h.wait_js("box.scrollTop", "100");
    // non-scroll containers don't scroll
    assert_eq!(h.js("a.scrollTop = 10; a.scrollTop"), "0");
}

/// SVG images: a file `<img>`, a `data:` URL (percent-encoded and base64)
/// and a CSS background, each drawn at the size it is shown at, with the
/// intrinsic size from `width`/`height` (or the viewBox).
#[test]
fn svg_images_from_files_data_urls_and_backgrounds() {
    let icon = "<?xml version=\"1.0\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\" \
                width=\"20\" height=\"10\"><rect width=\"20\" height=\"10\" fill=\"rgb(255,0,0)\"/></svg>";
    let b64 = "PHN2ZyB4bWxucz0naHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmcnIHZpZXdCb3g9JzAgMCAxIDEnPjxy\
               ZWN0IHdpZHRoPScxJyBoZWlnaHQ9JzEnIGZpbGw9J2JsdWUnLz48L3N2Zz4=";
    let page = format!(
        "<!doctype html><body style='margin:0'>\
         <img id=a src=icon.svg style='position:absolute;left:0;top:0;width:40px;height:20px'>\
         <img id=b src=\"data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='8' \
         height='8'%3E%3Ccircle cx='4' cy='4' r='4' fill='%2300ff00'/%3E%3C/svg%3E\" \
         style='position:absolute;left:100px;top:0;width:40px;height:40px'>\
         <img id=c src='data:image/svg+xml;base64,{b64}' \
         style='position:absolute;left:200px;top:0;width:30px'>\
         <div style='position:absolute;left:300px;top:0;width:40px;height:20px;\
         background:url(icon.svg)'></div>\
         <picture><source type='image/avif' srcset=x.avif><source type='image/svg+xml' srcset=icon.svg>\
         <img id=d src=missing.png style='position:absolute;left:400px;top:0'></picture>"
    );
    let mut h = H::open(&[("index.html", &page), ("icon.svg", icon)]);
    let px = |h: &H, x: u32, y: u32| -> [u8; 3] {
        let f = h.tab.frame();
        let i = ((y * f.width + x) * 4) as usize;
        [f.pixels[i], f.pixels[i + 1], f.pixels[i + 2]]
    };
    h.wait_js(
        "[a, b, c].every(i => i.complete && i.naturalWidth > 0)",
        "true",
    );
    assert_eq!(
        h.js("[a.naturalWidth, a.naturalHeight, b.naturalWidth, c.naturalWidth, c.naturalHeight].join()"),
        "20,10,8,300,300"
    );
    // a viewBox-only image keeps its 1:1 ratio at width 30
    assert_eq!(h.js("c.getBoundingClientRect().height"), "30");
    h.wait("the images to paint", |h| px(h, 39, 19) == [255, 0, 0]);
    assert_eq!(px(&h, 41, 5), [255, 255, 255], "beyond the first image");
    // the circle fills its box: its centre is green, its corner is not
    assert_eq!(px(&h, 120, 20), [0, 255, 0]);
    assert_eq!(px(&h, 101, 1), [255, 255, 255]);
    assert_eq!(px(&h, 215, 15), [0, 0, 255]);
    // the background tiles at the intrinsic 20x10
    assert_eq!(px(&h, 305, 5), [255, 0, 0]);
    assert_eq!(px(&h, 335, 15), [255, 0, 0]);
    // a <picture> source of type image/svg+xml is chosen (AVIF is not)
    assert_eq!(h.js("d.naturalWidth + ',' + d.naturalHeight"), "20,10");
    assert_eq!(px(&h, 410, 5), [255, 0, 0]);
}

// ---------------------------------------------------------------------
// Animated images: frame advance, loop count, pausing, sharing, no repaints
// for still images. The tab's frame clock is a `ManualClock`.

/// A 4x4 GIF with one solid frame per entry of `frames` (palette indexes
/// 0 red, 1 green, 2 blue, 3 white) and a delay of `delay_ms` for each.
/// `loops`: the NETSCAPE2.0 repeat count, if any.
fn test_gif(frames: &[u8], delay_ms: u32, loops: Option<u16>) -> Vec<u8> {
    let mut g = b"GIF89a\x04\x00\x04\x00\x81\x00\x00".to_vec();
    g.extend_from_slice(&[255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255]);
    if let Some(n) = loops {
        g.extend_from_slice(b"\x21\xFF\x0BNETSCAPE2.0\x03\x01");
        g.extend_from_slice(&n.to_le_bytes());
        g.push(0);
    }
    for &c in frames {
        g.extend_from_slice(&[0x21, 0xF9, 4, 0]);
        g.extend_from_slice(&((delay_ms / 10) as u16).to_le_bytes());
        g.extend_from_slice(&[0, 0]);
        g.extend_from_slice(&[0x2C, 0, 0, 0, 0, 4, 0, 4, 0, 0, 2]);
        // LZW, 3-bit codes: a clear code before every pair of pixels
        let mut codes = Vec::new();
        for _ in 0..8 {
            codes.extend_from_slice(&[4, c as u32, c as u32]);
        }
        codes.push(5);
        let (mut bits, mut n, mut data) = (0u32, 0, Vec::new());
        for code in codes {
            bits |= code << n;
            n += 3;
            while n >= 8 {
                data.push(bits as u8);
                bits >>= 8;
                n -= 8;
            }
        }
        if n > 0 {
            data.push(bits as u8);
        }
        g.push(data.len() as u8);
        g.extend_from_slice(&data);
        g.push(0);
    }
    g.push(0x3B);
    g
}

const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];

struct AnimHarness {
    h: H,
    clock: Arc<crate::anim::ManualClock>,
}

impl AnimHarness {
    /// Open a page of `<img src=a.gif>`s with the given extra HTML.
    fn open(gif: Vec<u8>, body: &str) -> AnimHarness {
        Self::open_with(gif, body, true)
    }

    /// `paint`: wait for the image to show at the top left.
    fn open_with(gif: Vec<u8>, body: &str, paint: bool) -> AnimHarness {
        let page = format!("<!doctype html><body style='margin:0'>{body}");
        let dir = fixture(&[("index.html", &page)]);
        std::fs::write(dir.join("a.gif"), gif).unwrap();
        let url = format!("file://{}/index.html", dir.display());
        let waker: Waker = Arc::new(|| {});
        let mut engine = NativeEngine::new(NativeOptions::default(), waker);
        let vp = Viewport {
            width: 800,
            height: 600,
            scale: 1.0,
        };
        let clock = Arc::new(crate::anim::ManualClock::default());
        let mut core = TabCore::new(engine.shared.clone(), vp);
        core.clock = clock.clone();
        let core = Rc::new(RefCell::new(core));
        engine.tabs.push(Rc::downgrade(&core));
        let mut tab = NativeTab::new(core.clone());
        tab.navigate(&url);
        let mut h = H {
            engine,
            core,
            tab,
            events: Vec::new(),
            dir,
        };
        h.wait("page to settle", |h| h.core.borrow().is_settled());
        if paint {
            h.wait("the image to paint", |h| h.px(5, 5) != [255, 255, 255]);
        }
        AnimHarness { h, clock }
    }

    fn at(&mut self, ms: u64) {
        self.clock.advance(ms);
        self.h.pump();
    }

    fn wakeup(&self) -> bool {
        self.h.core.borrow().next_wakeup().is_some()
    }
}

impl H {
    fn px(&self, x: u32, y: u32) -> [u8; 3] {
        let f = self.tab.frame();
        let i = ((y * f.width + x) * 4) as usize;
        [f.pixels[i], f.pixels[i + 1], f.pixels[i + 2]]
    }
}

const ONE_IMG: &str =
    "<img src=a.gif style='position:absolute;left:0;top:0;width:40px;height:40px'>";

#[test]
fn animated_gif_advances_with_the_clock_and_stops_after_its_loops() {
    // NETSCAPE repeat 1 = two plays in all
    let mut a = AnimHarness::open(test_gif(&[0, 1, 2], 100, Some(1)), ONE_IMG);
    assert_eq!(a.h.px(5, 5), RED);
    assert!(a.wakeup(), "a visible animation wants its next frame");
    a.at(99);
    assert_eq!(a.h.px(5, 5), RED, "not yet");
    for (i, want) in [GREEN, BLUE, RED, GREEN, BLUE].into_iter().enumerate() {
        a.at(if i == 0 { 1 } else { 100 });
        assert_eq!(a.h.px(5, 5), want);
    }
    a.at(100);
    assert_eq!(a.h.px(5, 5), BLUE, "the last frame stays");
    assert!(!a.wakeup(), "a finished animation schedules nothing");
    a.at(100_000);
    assert_eq!(a.h.px(5, 5), BLUE);
}

#[test]
fn animated_gif_without_a_loop_extension_plays_once_and_with_zero_forever() {
    let mut once = AnimHarness::open(test_gif(&[0, 1], 100, None), ONE_IMG);
    once.at(100);
    assert_eq!(once.h.px(5, 5), GREEN);
    once.at(100);
    assert_eq!(once.h.px(5, 5), GREEN);
    assert!(!once.wakeup());

    let mut forever = AnimHarness::open(test_gif(&[0, 1], 100, Some(0)), ONE_IMG);
    for i in 0..9 {
        forever.at(100);
        assert_eq!(forever.h.px(5, 5), if i % 2 == 0 { GREEN } else { RED });
    }
    assert!(forever.wakeup());
}

#[test]
fn very_short_gif_delays_are_100ms() {
    let mut a = AnimHarness::open(test_gif(&[0, 1], 10, Some(0)), ONE_IMG);
    a.at(99);
    assert_eq!(a.h.px(5, 5), RED);
    a.at(1);
    assert_eq!(a.h.px(5, 5), GREEN);
}

#[test]
fn animation_pauses_while_the_tab_is_in_the_background() {
    let mut a = AnimHarness::open(test_gif(&[0, 1, 2], 100, Some(0)), ONE_IMG);
    a.at(50);
    a.h.tab.set_active(false);
    assert!(!a.wakeup(), "a hidden tab schedules no repaints");
    a.at(60_000);
    assert_eq!(a.h.px(5, 5), RED, "no frame while hidden");
    a.h.tab.set_active(true);
    assert!(a.wakeup());
    a.at(49);
    assert_eq!(a.h.px(5, 5), RED, "the 50 ms left on the frame run again");
    a.at(1);
    assert_eq!(a.h.px(5, 5), GREEN);
}

#[test]
fn off_screen_animations_do_not_run_or_schedule() {
    let below =
        "<img src=a.gif style='position:absolute;left:0;top:3000px;width:40px;height:40px'>";
    let mut a = AnimHarness::open(
        test_gif(&[0, 1], 100, Some(0)),
        &format!("{ONE_IMG}{below}"),
    );
    assert!(a.wakeup(), "the one in view runs");
    let mut b = AnimHarness::open_with(
        test_gif(&[0, 1], 100, Some(0)),
        &format!("{below}<p>x"),
        false,
    );
    b.h.wait("the image to decode", |h| {
        h.core
            .borrow()
            .page
            .as_ref()
            .is_some_and(|p| !p.anims.is_empty())
    });
    b.at(10_000);
    assert!(!b.wakeup(), "nothing animated is in view");
    assert_eq!(b.h.core.borrow().page.as_ref().unwrap().anims.len(), 1);
    a.at(100);
    assert_eq!(a.h.px(5, 5), GREEN);
}

#[test]
fn one_image_used_twice_shares_one_decode_and_one_position() {
    let two = "<img src=a.gif style='position:absolute;left:0;top:0;width:40px;height:40px'>\
               <img src=a.gif style='position:absolute;left:100px;top:0;width:40px;height:40px'>";
    let mut a = AnimHarness::open(test_gif(&[0, 1], 100, Some(0)), two);
    assert_eq!(
        a.h.core.borrow().page.as_ref().unwrap().anims.len(),
        1,
        "one player for the URL"
    );
    assert_eq!((a.h.px(5, 5), a.h.px(105, 5)), (RED, RED));
    a.at(100);
    assert_eq!((a.h.px(5, 5), a.h.px(105, 5)), (GREEN, GREEN));
}

#[test]
fn a_still_image_schedules_no_repaints() {
    // a one-frame GIF is a still image
    let mut a = AnimHarness::open(test_gif(&[0], 100, Some(0)), ONE_IMG);
    assert!(a.h.core.borrow().page.as_ref().unwrap().anims.is_empty());
    assert!(!a.wakeup());
    a.at(10_000);
    assert_eq!(a.h.px(5, 5), RED);
    assert!(!a.wakeup());
}

#[test]
fn frames_over_the_memory_budget_leave_the_first_frame_still() {
    // 4x4x4 = 64 bytes a frame: a budget of 100 bytes holds one frame
    let gif = test_gif(&[0, 1, 2], 100, Some(0));
    let d = crate::anim::decode(&gif, 100).unwrap();
    assert!(d.anim.is_none());
    let d = crate::anim::decode(&gif, 64 * 3).unwrap();
    assert_eq!(d.anim.unwrap().frames.len(), 3);
    // over the budget: still, not a cut-short loop of the frames that fit
    let d = crate::anim::decode(&gif, 64 * 2).unwrap();
    assert!(d.anim.is_none());
    assert_eq!((d.image.width, d.image.height), (4, 4));
}

#[test]
fn svg_markers_paint_at_path_vertices() {
    // a 4x4 red marker centred on each end of a thin line, clipped to its
    // viewport; the page is otherwise white
    let page = "<body style='margin:0'><svg width=40 height=20 style='display:block'>\
        <marker id=m markerWidth=4 markerHeight=4 refX=2 refY=2 viewBox='0 0 4 4' \
        markerUnits=userSpaceOnUse><rect width=4 height=4 fill=red></rect></marker>\
        <line x1=10 y1=10 x2=30 y2=10 stroke=white marker-start=url(#m) marker-end=url(#m) />\
        </svg>";
    let mut h = H::open(&[("index.html", page)]);
    let px = |h: &H, x: u32, y: u32| -> [u8; 3] {
        let f = h.tab.frame();
        let i = ((y * f.width + x) * 4) as usize;
        [f.pixels[i], f.pixels[i + 1], f.pixels[i + 2]]
    };
    h.wait("the markers to paint", |h| px(h, 10, 10) == [255, 0, 0]);
    assert_eq!(px(&h, 30, 10), [255, 0, 0]);
    assert_eq!(px(&h, 21, 10), [255, 255, 255], "between the markers");
    assert_eq!(px(&h, 5, 10), [255, 255, 255], "outside the viewport");
}

/// Group opacity and `<mask>` in an inline svg composite in the page.
#[test]
fn svg_group_opacity_and_masks_paint_in_the_page() {
    let page = "<!doctype html><body style='margin:0'>\
        <svg width=20 height=20 style='position:absolute;left:0;top:0'>\
        <g opacity=.5><rect width=12 height=20 fill=red></rect>\
        <rect x=8 width=12 height=20 fill=red></rect></g></svg>\
        <svg width=20 height=20 style='position:absolute;left:40px;top:0'>\
        <mask id=m><rect width=10 height=20 fill=white></rect></mask>\
        <rect width=20 height=20 fill=red mask=url(#m)></rect></svg>";
    let mut h = H::open(&[("index.html", page)]);
    let px = |h: &H, x: u32, y: u32| -> [u8; 3] {
        let f = h.tab.frame();
        let i = ((y * f.width + x) * 4) as usize;
        [f.pixels[i], f.pixels[i + 1], f.pixels[i + 2]]
    };
    h.wait("the svgs to paint", |h| px(h, 45, 5) == [255, 0, 0]);
    assert_eq!(px(&h, 10, 5), [255, 127, 127], "the overlap is not doubled");
    assert_eq!(px(&h, 55, 5), [255, 255, 255], "outside the mask");
}

/// An SVG `<image>` fetches its `href` like an `<img>` and paints the
/// raster in its viewport.
#[test]
fn svg_image_elements_fetch_and_paint() {
    let page = "<!doctype html><body style='margin:0'>\
        <svg width=40 height=20 style='display:block'>\
        <image width=20 height=20 preserveAspectRatio=none href=red.png />\
        <image x=20 width=20 height=20 preserveAspectRatio=none xlink:href=missing.png /></svg>";
    let dir = fixture(&[("index.html", page)]);
    let px = [255u8, 0, 0, 255].repeat(4);
    std::fs::write(
        dir.join("red.png"),
        cs_codec::png::encode_rgba(2, 2, &px, Default::default()),
    )
    .unwrap();
    let url = format!("file://{}/index.html", dir.display());
    let mut h = H::open_url(&url, dir, NativeOptions::default());
    let px = |h: &H, x: u32, y: u32| -> [u8; 3] {
        let f = h.tab.frame();
        let i = ((y * f.width + x) * 4) as usize;
        [f.pixels[i], f.pixels[i + 1], f.pixels[i + 2]]
    };
    h.wait("the image to paint", |h| px(h, 10, 10) == [255, 0, 0]);
    assert_eq!(px(&h, 19, 19), [255, 0, 0]);
    assert_eq!(
        px(&h, 30, 10),
        [255, 255, 255],
        "a missing image draws nothing"
    );
}

#[test]
fn svg_dom_bbox_ctm_lengths_and_points() {
    let page = "<body style='margin:8px'><svg id=s width=100 height=100 viewBox='0 0 50 50'>\
        <g id=g transform='translate(10 0)'>\
        <rect id=r x=10 y=20 width=30 height=40 transform='scale(2)'></rect>\
        <circle id=c r=5></circle></g>\
        <path id=p d='M0 0 L30 40'></path><path id=q d='M0 0 H10 V10'></path>\
        <circle id=k r=10></circle><rect id=z width=10 height=20></rect>\
        <text id=t x=2 y=20 font-size=10>Hi</text><defs id=d></defs></svg>\
        <div style='height:2000px'></div></body>";
    let mut h = H::open(&[("index.html", page)]);
    let j = |h: &mut H, c: &str| h.js(&format!("(() => {{ {c} }})()"));
    let id = "const $ = i => document.getElementById(i);";
    // getBBox ignores the element's own transform; a group unions its children
    let bb = "const b = $('r').getBBox(); return [b.x, b.y, b.width, b.height].join()";
    assert_eq!(j(&mut h, &format!("{id} {bb}")), "10,20,30,40");
    let bb = "const b = $('g').getBBox(); return [b.x, b.y, b.width, b.height].join()";
    assert_eq!(j(&mut h, &format!("{id} {bb}")), "-5,-5,85,125");
    // what draws nothing has a zero box, and the box is an SVGRect
    let bb = "const b = $('d').getBBox(); return [b.x, b.y, b.width, b.height].join() + (b instanceof SVGRect)";
    assert_eq!(j(&mut h, &format!("{id} {bb}")), "0,0,0,0true");
    // text: the glyph box
    let bb = "const b = $('t').getBBox(); return b.x >= 1 && b.x < 6 && b.width > 5 && b.y < 20 && b.height > 4";
    assert_eq!(j(&mut h, &format!("{id} {bb}")), "true");
    // getCTM: viewBox 2x, translate(10 0) and scale(2) -> [4 0 0 4 20 0]
    let m = "const m = $('r').getCTM(); return [m.a, m.b, m.c, m.d, m.e, m.f].join()";
    assert_eq!(j(&mut h, &format!("{id} {m}")), "4,0,0,4,20,0");
    // getScreenCTM adds the svg's content box (body margin 8)
    let m = "const m = $('r').getScreenCTM(); return [m.a, m.d, m.e, m.f].join()";
    assert_eq!(j(&mut h, &format!("{id} {m}")), "4,4,28,8");
    // ... less the page's scroll
    h.js("window.scrollTo(0, 5)");
    assert_eq!(j(&mut h, &format!("{id} {m}")), "4,4,28,3");
    h.js("window.scrollTo(0, 0)");
    // matrices and points
    let t = "const m = $('r').getCTM(); const p = $('s').createSVGPoint(); p.x = 1; p.y = 2; \
        const q = p.matrixTransform(m); const i = m.inverse().multiply(m); \
        return [q.x, q.y, i.a, i.d, i.e, i.f].join()";
    assert_eq!(j(&mut h, &format!("{id} {t}")), "24,8,1,1,0,0");
    let t = "try { new SVGMatrix(0, 0, 0, 0, 1, 1).inverse(); return 'no'; } catch (e) { return e.name; }";
    assert_eq!(j(&mut h, t), "InvalidStateError");
    // lengths
    assert_eq!(
        j(&mut h, &format!("{id} return $('p').getTotalLength()")),
        "50"
    );
    assert_eq!(
        j(&mut h, &format!("{id} return $('q').getTotalLength()")),
        "20"
    );
    assert_eq!(
        j(&mut h, &format!("{id} return $('z').getTotalLength()")),
        "60"
    );
    let l = "return Math.abs($('k').getTotalLength() - 62.83) < 0.05";
    assert_eq!(j(&mut h, &format!("{id} {l}")), "true");
    let p = "const a = $('p').getPointAtLength(25), b = $('p').getPointAtLength(99); \
        return [a.x, a.y, b.x, b.y].join()";
    assert_eq!(j(&mut h, &format!("{id} {p}")), "15,20,30,40");
    // a group has neither
    let e = "try { $('g').getTotalLength(); return 'no'; } catch (e) { return e.name; }";
    assert_eq!(j(&mut h, &format!("{id} {e}")), "TypeError");
}

#[test]
fn svg_dom_animated_lengths_view_box_and_transform_list() {
    let page = "<body><svg id=s width=200 height=100 viewBox='0 0 50 25'>\
        <rect id=r x=10 y=20 width=30 height=40 rx=25% transform='translate(5 6) scale(2)'></rect>\
        <circle id=c cx=1in r=3pt></circle><g id=g></g></svg></body>";
    let mut h = H::open(&[("index.html", page)]);
    let id = "const $ = i => document.getElementById(i);";
    let w = "return [$('r').width.baseVal.value, $('r').x.baseVal.value, $('r').height.animVal.value].join()";
    assert_eq!(h.js(&format!("(() => {{ {id} {w} }})()")), "30,10,40");
    // units, and a percentage of the viewBox
    let w = "return [$('c').cx.baseVal.value, $('c').r.baseVal.value, $('r').rx.baseVal.value, $('c').cx.baseVal.unitType, $('r').rx.baseVal.unitType].join()";
    assert_eq!(h.js(&format!("(() => {{ {id} {w} }})()")), "96,4,12.5,8,2");
    // absent: 0; elements without the attribute: undefined
    let w = "return [$('c').x === undefined, $('g').width === undefined, $('c').cy.baseVal.value].join()";
    assert_eq!(h.js(&format!("(() => {{ {id} {w} }})()")), "true,true,0");
    // setting the value sets the attribute
    let w = "$('r').width.baseVal.value = 7; $('r').x.baseVal.valueAsString = '3px'; \
        return [$('r').getAttribute('width'), $('r').getAttribute('x'), $('r').width.baseVal.value].join()";
    assert_eq!(h.js(&format!("(() => {{ {id} {w} }})()")), "7,3px,7");
    // viewBox.baseVal, live in both directions
    let w = "const v = $('s').viewBox.baseVal; const a = [v.x, v.y, v.width, v.height].join(); \
        v.width = 80; return a + ';' + $('s').getAttribute('viewBox') + ';' + ($('g').viewBox === undefined);";
    assert_eq!(
        h.js(&format!("(() => {{ {id} {w} }})()")),
        "0,0,50,25;0 0 80 25;true"
    );
    // transform.baseVal.consolidate(): translate(5 6) scale(2)
    let w = "const t = $('r').transform.baseVal; const m = t.consolidate().matrix; \
        return [t.numberOfItems, m.a, m.d, m.e, m.f].join()";
    assert_eq!(h.js(&format!("(() => {{ {id} {w} }})()")), "2,2,2,5,6");
    let w = "$('r').setAttribute('transform', 'rotate(90 10 10)'); const m = $('r').transform.baseVal.consolidate().matrix; \
        return [m.a, m.b, m.c, m.d, m.e, m.f].map(v => Math.round(v)).join()";
    assert_eq!(h.js(&format!("(() => {{ {id} {w} }})()")), "0,1,-1,0,20,0");
    // a bad list has no items; none gives null
    let w = "$('r').setAttribute('transform', 'bogus(1)'); const t = $('r').transform.baseVal; \
        return t.numberOfItems + ',' + t.consolidate()";
    assert_eq!(h.js(&format!("(() => {{ {id} {w} }})()")), "0,null");
}

/// Text mode: text comes as runs on the cell grid, follows edits, zoom and
/// resizing, and goes back to pixels when turned off.
#[test]
fn text_mode_reports_text_and_can_be_left() {
    let mut h = H::open(&[(
        "a.html",
        "<style>@font-face { font-family: web; src: url(web.woff2) }</style>\
         <body style='margin:0;background:#fff;font-family:web'><h1 style='margin:0'>Title</h1>\
         <table cellspacing=0><tr><td>ab<td>cd</table><input id=i value=typed>\
         <script>i.focus()</script>",
    )]);
    let cells = cs_api::TextCells {
        width: 10,
        height: 20,
        char_width: |_| 1,
    };
    // the heading's black pixels
    let dark = |h: &H| {
        let f = h.tab.frame();
        let top = f.pixels.chunks(4).take(800 * 30);
        top.filter(|p| p[2] < 80).count()
    };
    let find = |h: &H, t: &str| {
        h.tab
            .text_runs()
            .iter()
            .find(|r| r.text.trim() == t)
            .cloned()
    };
    assert!(h.tab.text_runs().is_empty());
    let drawn = dark(&h);
    h.tab.set_text_cells(Some(cells));
    h.wait("text", |h| find(h, "Title").is_some());
    assert!(!h.tab.take_damage().is_empty());
    assert!(dark(&h) == 0, "the glyphs are not in the frame");
    let t = find(&h, "Title").unwrap();
    assert_eq!((t.x, t.y, t.bold), (0.0, 0.0, true));
    // cells of a table do not run together
    let (a, b) = (find(&h, "ab").unwrap(), find(&h, "cd").unwrap());
    assert!(b.x >= a.x + 30.0, "{} {}", a.x, b.x);
    // the caret, after the text of the focused field
    let caret = h
        .tab
        .text_runs()
        .iter()
        .find(|r| r.reverse)
        .cloned()
        .unwrap();
    let field = find(&h, "typed").unwrap();
    assert_eq!((caret.x, caret.y), (field.x + 50.0, field.y));
    h.tab.insert_text("!");
    h.wait("the edit", |h| find(h, "typed!").is_some());
    // zoomed text still fits the cells
    h.tab.set_zoom(2.0);
    h.wait("zoom", |h| {
        find(h, "typed!").is_some_and(|r| r.y != field.y)
    });
    let (a, b) = (find(&h, "ab").unwrap(), find(&h, "cd").unwrap());
    assert!(b.x >= a.x + 30.0 && b.x < a.x + 60.0, "{} {}", a.x, b.x);
    h.tab.set_zoom(1.0);
    h.tab.set_text_cells(None);
    h.wait("pixels", |h| dark(h) > drawn / 2);
    assert!(h.tab.text_runs().is_empty());
}

// --------------------------------------------------------------- web fonts

const SCRIPT_FONT: &[u8] = include_bytes!("../../../tests/golden/fonts/script-small.woff");
const CFF_FONT: &[u8] = include_bytes!("../../../tests/golden/fonts/sans-cff.otf");

#[test]
fn web_fonts_load_when_text_needs_them() {
    let cors = "Access-Control-Allow-Origin: *\r\n";
    let font = |key, extra, bytes| route(key, "font/woff", extra, "").bytes(bytes);
    let (other, other_seen) = serve(vec![
        font("/open.woff", cors, SCRIPT_FONT),
        font("/closed.woff", "", SCRIPT_FONT),
    ]);
    let page = format!(
        r#"<!doctype html><style>
@font-face {{ font-family: Own; src: url(/broken.woff), url(/own.otf) }}
@font-face {{ font-family: Own; src: url(/greek.woff); unicode-range: U+370-3FF }}
@font-face {{ font-family: Open; src: url(http://127.0.0.1:{other}/open.woff) }}
@font-face {{ font-family: Closed; src: url(http://127.0.0.1:{other}/closed.woff) }}
@font-face {{ font-family: Unused; src: url(/unused.woff) }}
@media print {{ @font-face {{ font-family: Print; src: url(/print.woff) }} }}
span {{ font: 40px monospace }}</style>
<span id=mono>Woof</span> <span id=own style="font-family: Own, monospace">Woof</span>
<span id=open style="font-family: Open, monospace">Woof</span>
<span id=closed style="font-family: Closed, monospace">Woof</span>
<span id=print style="font-family: Print, monospace">Woof</span>
<p style="font-family: Unused"></p>"#
    );
    let (port, seen) = serve(vec![
        route("/", "text/html", "Set-Cookie: sid=1\r\n", &page),
        font("/broken.woff", "", b"wOFF, but nothing more"),
        font("/own.otf", "", CFF_FONT),
    ]);
    let mut h = H::open_url(
        &format!("http://127.0.0.1:{port}/"),
        fixture(&[]),
        NativeOptions::default(),
    );
    h.js("window.w = id => document.getElementById(id).getBoundingClientRect().width; 0");
    h.wait_js("w('own') !== w('mono') && w('open') !== w('mono')", "true");
    h.wait("fonts", |h| h.core.borrow().is_settled());
    assert_eq!(h.js("w('open') !== w('own')"), "true");
    // refused by CORS, or for another medium: the next family is used
    assert_eq!(h.js("w('closed') === w('mono')"), "true");
    assert_eq!(h.js("w('print') === w('mono')"), "true");
    let console = h.console().join("\n");
    assert!(console.contains("blocked by CORS policy"), "{console}");
    assert!(
        console.contains("Failed to decode downloaded font"),
        "{console}"
    );
    let cross = hit(&other_seen, "GET /open.woff").headers;
    assert!(
        cross.contains(&format!("origin: http://127.0.0.1:{port}\r\n")),
        "{cross}"
    );
    assert!(!cross.contains("cookie:"), "{cross}");
    let asked = |path: &str| seen.lock().unwrap().iter().any(|h| h.line.contains(path));
    for unused in ["greek", "unused", "print"] {
        assert!(!asked(unused), "{unused}");
    }
    // text that needs another file of the family, and a rule added later
    h.js("document.getElementById('own').textContent = 'αβγ'; 0");
    h.wait("the Greek file", |_| asked("greek"));
    h.js("const s = document.createElement('style'); s.textContent = '@font-face { font-family: Late; src: url(/own.otf) } #mono { font-family: Late, monospace }'; window.was = w('mono'); document.head.append(s); 0");
    h.wait_js("w('mono') !== was", "true");
}

/// `document.fonts.ready` waits for the fonts that text needs, also those
/// of a rule added just before, and does not wait without any.
#[test]
fn fonts_ready_waits_for_fonts() {
    let page = "<p><span id=a style='font: 40px monospace'>Woof</span></p>
<script>w = () => a.getBoundingClientRect().width; log = []; was = 0;
document.fonts.ready.then((f) => { log.push(f === document.fonts); was = w(); add(); });
const add = () => {
  const s = document.createElement('style');
  s.textContent = '@font-face { font-family: Own; src: url(/own.otf) } #a { font-family: Own !important }';
  document.head.append(s);
  const r = document.fonts.ready;
  log.push(r === document.fonts.ready);
  r.then(() => { log.push(w() !== was); a.style.color = 'red'; return document.fonts.ready; }).then(() => log.push('end'));
};</script>";
    let (port, _) = serve(vec![
        route("/", "text/html", "", page),
        route("/own.otf", "font/otf", "", "").bytes(CFF_FONT),
    ]);
    let url = format!("http://127.0.0.1:{port}/");
    let mut h = H::open_url(&url, fixture(&[]), NativeOptions::default());
    h.wait_js("log.join()", "true,true,true,end");
}

/// A login cookie outlives the engine when there is a cookie file; a
/// session cookie does not.
#[test]
fn cookies_are_kept_between_runs() {
    let file = std::env::temp_dir().join(format!("cs-native-cookies-{}", std::process::id()));
    let _ = std::fs::remove_file(&file);
    let (port, seen) = serve(vec![
        route(
            "/login",
            "text/html",
            "Set-Cookie: id=42; Max-Age=3600; HttpOnly\r\nSet-Cookie: tab=1\r\n",
            "in",
        ),
        route("/next", "text/html", "", "next"),
    ]);
    let url = |path: &str| format!("http://127.0.0.1:{port}{path}");
    let opts = || NativeOptions {
        cookie_file: Some(file.clone()),
        ..NativeOptions::default()
    };
    drop(H::open_url(&url("/login"), fixture(&[]), opts()));
    drop(H::open_url(&url("/next"), fixture(&[]), opts()));
    let seen = seen.lock().unwrap();
    let next = &seen.iter().find(|h| h.line == "GET /next").unwrap().headers;
    assert!(next.contains("id=42") && !next.contains("tab=1"), "{next}");
    let _ = std::fs::remove_file(&file);
}

#[test]
fn find_in_page_matches_phrases() {
    let mut h = H::open(&[(
        "index.html",
        "<!doctype html><body style='width:120px'>\
<p>hello <b>brave</b> <a href=#>new</a> world of many wrapping words</p>\
<p>bold<b>face</b> and e-mail-address-that-wraps&nbsp;here</p>\
<div>before <span style='float:right'>aside note</span> after</div>\
<p>line one<br>line two</p><p>ends here</p><p>starts there</p>",
    )]);
    h.run_for(Duration::from_millis(30));
    for (query, want) in [
        ("hello brave new world", 1),
        ("Brave New", 1),
        ("of many wrapping words", 1),
        ("boldface", 1),
        ("bold face", 0),
        ("e-mail-address-that-wraps here", 1),
        ("before after", 1),
        ("aside note", 1),
        ("line", 2),
        ("one line", 0),
        ("here starts", 0),
    ] {
        h.tab.find(query, true, false);
        h.run_for(Duration::from_millis(10));
        let total = h.events.iter().rev().find_map(|e| match e {
            TabEvent::FindResult { total, .. } => Some(*total),
            _ => None,
        });
        assert_eq!(total, Some(want), "{query}");
    }
}

/// A page and its stylesheet come from the HTTP cache when they may:
/// reloading checks the page only, a hard reload loads everything anew,
/// and going back asks for nothing.
#[test]
fn pages_use_the_http_cache() {
    let css = "Cache-Control: max-age=600\r\n";
    let html = "Cache-Control: no-cache\r\nETag: \"p\"\r\n";
    let page = "<link rel=stylesheet href=/s.css><p>page";
    let (port, seen) = serve(vec![
        route("/s.css", "text/css", css, "p { color: red }"),
        route("/a", "text/html", html, page),
        route("/b", "text/html", html, page),
    ]);
    let base = format!("http://127.0.0.1:{port}");
    let mut h = H::open_url(&format!("{base}/a"), fixture(&[]), NativeOptions::default());
    let mut from = 0;
    // the paths asked for since the last call, and the last request's head
    let mut asked = move || {
        let s = seen.lock().unwrap();
        let new = s[from..].iter().map(|h| h.line.replace("GET ", ""));
        let new: Vec<String> = new.collect();
        from = s.len();
        (new.join(" "), s[from - 1].headers.clone())
    };
    let settle = |h: &mut H| h.wait("the page", |h| h.core.borrow().is_settled());
    assert_eq!(asked().0, "/a /s.css");
    h.tab.navigate(&format!("{base}/b"));
    settle(&mut h);
    assert_eq!(asked().0, "/b");
    h.tab.go_back();
    settle(&mut h);
    assert_eq!(asked().0, "");
    assert_eq!(h.js("location.pathname"), "/a");
    h.tab.reload(false);
    settle(&mut h);
    let (paths, head) = asked();
    assert_eq!(paths, "/a");
    assert!(head.contains("if-none-match: \"p\"\r\n"), "{head}");
    h.tab.reload(true);
    settle(&mut h);
    let (paths, head) = asked();
    assert_eq!(paths, "/a /s.css");
    assert!(head.contains("cache-control: no-cache\r\n"), "{head}");
    h.js("location.reload()");
    settle(&mut h);
    assert_eq!(asked().0, "/a");

    // scripts say what they want
    let mut fetch = |h: &mut H, mode: &str| {
        h.js(&format!(
            "window.r = ''; fetch('/s.css', {{cache: '{mode}', mode: 'same-origin'}}).then(x => r = x.status, e => r = e.name); 1"
        ));
        let start = Instant::now();
        while h.js("r").is_empty() {
            assert!(start.elapsed() < Duration::from_secs(10), "{mode}");
        }
        asked().0
    };
    for (mode, want) in [
        ("default", ""),
        ("no-store", "/s.css"),
        ("reload", "/s.css"),
        ("no-cache", "/s.css"),
        ("force-cache", ""),
        ("only-if-cached", ""),
    ] {
        assert_eq!(fetch(&mut h, mode), want, "{mode}");
    }
    let bad = "try { new Request('/', {cache: 'x'}); 'no error' } catch (e) { e.name }";
    assert_eq!(h.js(bad), "TypeError");
}

#[test]
fn geometry_follows_layout_and_scrolling() {
    let mut h = H::open(&[(
        "index.html",
        "<body style='margin:0'><div id=s style='height:20px;overflow:auto'>\
<div id=a style='height:30px;width:10px'></div></div>",
    )]);
    let rect = "[a.getBoundingClientRect().top, a.offsetWidth].join()";
    assert_eq!(h.js(rect), "0,10");
    h.js("s.scrollTop = 7");
    assert_eq!(h.js(rect), "-7,10");
    h.js("a.style.width = '12px'");
    assert_eq!(h.js(rect), "-7,12");
}

#[test]
fn links_say_when_they_have_loaded() {
    let mut h = H::open(&[
        (
            "index.html",
            "<head></head><body><p>x</p><script>
globalThis.got = [];
for (const [rel, href] of [['stylesheet', 'a.css'], ['stylesheet', 'no.css'], ['preload', 'a.css?2']]) {
  const l = document.createElement('link');
  l.rel = rel; l.href = href; l.as = 'style';
  l.onload = () => got.push(rel + ' ' + href + ' load');
  l.onerror = () => got.push(rel + ' ' + href + ' error');
  document.head.appendChild(l);
}
</script>",
        ),
        ("a.css", "p { color: red }"),
    ]);
    assert_eq!(
        h.js("got.sort().join(', ')"),
        "preload a.css?2 load, stylesheet a.css load, stylesheet no.css error"
    );
}

#[test]
fn svg_interfaces_answer_instanceof() {
    let mut h = H::open(&[("index.html", "<body><svg><a id=l></a></svg><a id=h></a>")]);
    assert_eq!(
        h.js("const l = document.getElementById('l'), h = document.getElementById('h'); [l instanceof SVGAElement, l instanceof SVGElement, h instanceof SVGAElement, l instanceof SVGSVGElement].join()"),
        "true,true,false,false"
    );
}

/// Text that changes leaves the styles alone, except where a style sheet
/// can tell (`:empty`, the text of `<style>`); the layout follows always.
#[test]
fn text_changes_and_styles() {
    let page = |css: &str| {
        format!(
            "<!doctype html><style id=s>{css}</style><p id=p>one</p><div id=d></div>\
             <script>const $=i=>document.getElementById(i),w=()=>getComputedStyle($('d')).color;\
             const h=()=>$('p').offsetHeight</script>"
        )
    };
    let plain = page("p{font:20px/20px serif;width:100px}");
    let mut h = H::open(&[("a.html", &plain)]);
    h.js("h()");
    cs_css::stats::reset();
    assert_eq!(
        h.js("$('p').firstChild.data='some words that need several lines'; h() > 20"),
        "true"
    );
    assert_eq!(h.js("$('p').textContent='x'; h()"), "20");
    assert_eq!(cs_css::stats::elements_styled(), 0, "no restyle");
    h.js("$('s').firstChild.data='div{color:rgb(1,2,3)}'");
    assert_eq!(h.js("w()"), "rgb(1, 2, 3)");

    let empty = page("div:not(:empty){color:rgb(0,255,0)}");
    let mut h = H::open(&[("a.html", &empty)]);
    let was = h.js("w()");
    assert_eq!(h.js("$('d').append('x'); w()"), "rgb(0, 255, 0)");
    assert_eq!(h.js("$('d').firstChild.data=''; w()"), was);
}

#[test]
fn a_scroll_polyfill_does_not_recurse() {
    // what smoothscroll does: keep the old `scroll`, replace all of them
    let mut h = H::open(&[(
        "index.html",
        "<div id=d style='height:50px;overflow:auto'><div style='height:500px'></div></div><div style='height:2000px'></div>",
    )]);
    h.js("const oe = Element.prototype.scroll, ow = window.scroll;
Element.prototype.scroll = Element.prototype.scrollTo = function (x, y) { oe.call(this, x, y); };
window.scroll = window.scrollTo = function (x, y) { ow.call(window, x, y); };
document.getElementById('d').scrollTo(0, 20); window.scrollTo(0, 30); 0");
    assert_eq!(
        h.js("[document.getElementById('d').scrollTop, scrollY].join()"),
        "20,30"
    );
}

#[test]
fn dom_parser_reads_xml() {
    let mut h = H::open(&[("index.html", "<p>")]);
    let code = "var d = new DOMParser().parseFromString('<?xml version=\\'1.0\\'?><MPD xmlns=\\'urn:x\\'><Period id=\\'0\\'><S t=\\'0\\'/><S d=\\'5\\'/></Period></MPD>', 'text/xml'); var p = d.documentElement.firstElementChild; [d.documentElement.nodeName, d.documentElement.localName, p.getAttribute('id'), p.children.length, d.getElementsByTagName('S').length, p.lastElementChild.getAttribute('d'), d.getElementsByTagNameNS('*', 'parsererror').length].join()";
    assert_eq!(h.js(code), "MPD,MPD,0,2,2,5,0");
}

#[test]
fn events_can_be_copied_with_for_in() {
    let mut h = H::open(&[("index.html", "<p>")]);
    let code = "var e = new MouseEvent('click', {clientX: 3, bubbles: true}), c = {}; for (var k in e) c[k] = e[k]; [c.type, c.clientX, c.bubbles, typeof c.preventDefault, typeof c.isPropagationStopped, Object.keys(c).includes('constructor')].join()";
    assert_eq!(h.js(code), "click,3,true,function,undefined,false");
}

#[test]
fn handler_attributes_see_their_element_form_and_document() {
    let page = "<form name=f action=none><input name=q value=a><select id=s onchange=\"out = [elements.q.value, value, form === document.forms.f, title, remove()].join()\"></select></form><div onclick=\"}, window.broke = 1, function () {\">";
    let mut h = H::open(&[("index.html", page)]);
    let code = "var out, title = 'window', remove = () => 'mine'; document.title = 'doc'; document.querySelector('select').id = 's'; var sel = document.querySelector('select'); sel.title = ''; sel.dispatchEvent(new Event('change')); out";
    let got = h.js(code);
    assert_eq!(got, "a,,true,,mine", "{:?}", h.console());
    let code = "document.querySelector('div').click(); typeof window.broke";
    assert_eq!(h.js(code), "undefined");
}
