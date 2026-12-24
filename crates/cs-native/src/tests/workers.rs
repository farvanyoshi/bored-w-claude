//! Dedicated workers, against local servers.

use super::*;

/// A page at `/` with `script`, and `files` (path, type, body) beside it.
fn open_with(script: &str, files: &[(&'static str, &'static str, &str)]) -> (H, u16, Seen) {
    let page = format!("<!doctype html><script>window.log = [];{OUT}\n{script}</script>");
    let mut routes = vec![route("/", "text/html", "Set-Cookie: sid=1\r\n", &page)];
    for (path, ty, body) in files {
        routes.push(route(path, ty, "", body));
    }
    let (listener, port) = bind();
    let away = format!("Location: http://localhost:{port}/m/dep.js\r\n");
    routes.push(route("/moved.js", JS, &away, "").status(302));
    let near = "Location: /m/main.js\r\n";
    routes.push(route("/near.js", JS, near, "").status(302));
    let seen = serve_on(listener, routes);
    (open_port(port), port, seen)
}

const JS: &str = "text/javascript";

#[test]
fn workers_run_and_talk() {
    let (mut h, port, _) = open_with(
        r#"
const w = new Worker('/w.js', { name: 'bee' });
const log2 = (e) => log.push(typeof e.data === 'string' ? e.data : JSON.stringify(e.data));
w.onmessage = log2;
w.postMessage({ n: 20 });
const buf = new ArrayBuffer(8);
w.postMessage(buf, [buf]);
out.moved = String(buf.byteLength);
const { port1, port2 } = new MessageChannel();
port1.onmessage = (e) => { out.port = e.data; };
w.postMessage('port', { transfer: [port2] });
"#,
        &[
            (
                "/w.js",
                JS,
                r#"
importScripts('/lib.js', '/lib2.js');
onmessage = (e) => {
  if (e.data === 'port') e.ports[0].postMessage('through');
  else if (e.data instanceof ArrayBuffer) postMessage('bytes ' + e.data.byteLength);
  else postMessage({ fib: fib(e.data.n), added });
};
const no = ['window', 'document', 'localStorage', 'alert', 'Node', 'HTMLElement', 'Element', 'parent', 'history', 'Image', 'getComputedStyle'].filter((k) => k in self);
postMessage([self === globalThis, no.length, name, location.pathname, location.href === origin + '/w.js', self instanceof DedicatedWorkerGlobalScope,
  Object.prototype.toString.call(self), navigator.userAgent.length > 10, typeof fetch, typeof WebSocket, typeof Worker, isSecureContext, crypto.randomUUID().length, Object.keys(self).includes('N')].join());
(async () => {
  const r = await fetch('/data.json');
  const x = new XMLHttpRequest(); x.open('GET', '/data.json', false); x.send();
  postMessage('net ' + (await r.json()).v + JSON.parse(x.responseText).v);
  setTimeout(() => postMessage('timer'), 5);
})();
"#,
            ),
            (
                "/lib.js",
                JS,
                "const fib = (n) => (n < 2 ? n : fib(n - 1) + fib(n - 2)); let added = 1;",
            ),
            ("/lib2.js", JS, "added += 1;"),
            ("/data.json", "application/json", r#"{"v": 7}"#),
        ],
    );
    h.wait_js("log.length", "5");
    assert_eq!(h.js("out.moved"), "0");
    h.wait_js("out.port", "through");
    let log = h.js("log.join('|')");
    // Messages arrive in the order they were sent, and the timer is set after
    // the replies of the network; how the two mix is up to the network.
    let (net, sent): (Vec<&str>, Vec<&str>) = log
        .split('|')
        .partition(|l| l.starts_with("net ") || *l == "timer");
    assert_eq!(
        sent,
        [
            "true,0,bee,/w.js,true,true,[object DedicatedWorkerGlobalScope],true,function,function,function,true,36,false",
            "{\"fib\":6765,\"added\":2}",
            "bytes 8",
        ]
    );
    assert_eq!(net, ["net 77", "timer"]);
    assert!(h.console().is_empty(), "{:?} {port}", h.console());
}

#[test]
fn module_workers_and_other_urls() {
    let (mut h, port, seen) = open_with(
        r#"
const run = (name, url, o) => new Promise((r) => {
  const w = new Worker(url, o);
  w.onmessage = (e) => r(e.data);
  w.onerror = (e) => { r('error ' + e.message); };
}).then((v) => { out[name] = v; });
run('module', 'm/main.js', { type: 'module' });
run('quiet', 'm/main.js?omit', { type: 'module', credentials: 'omit' });
run('near', 'near.js', { type: 'module' });
run('movedModule', 'moved.js', { type: 'module' });
const url = URL.createObjectURL(new Blob([`postMessage([location.protocol, origin === '${origin}'].join()); fetch('${origin}/data').then((r) => r.text()).then((x) => postMessage(x));`]));
const b = new Worker(url); const got = []; URL.revokeObjectURL(url);
b.onmessage = (e) => { got.push(e.data); if (got.length === 2) out.blob = got.join('|'); };
run('data', 'data:text/javascript,postMessage(origin + ' + encodeURIComponent('" " + location.protocol') + ')');
run('gone', '/nothing.js'); run('html', '/page.html'); run('moved', '/moved.js');
run('badModule', '/bad.js', { type: 'module' }); run('syntax', '/syntax.js');
const caught = (...a) => { try { new Worker(...a); return 'none'; } catch (e) { return e.name; } };
out.thrown = [['http://127.0.0.1:1/x.js'], ['http://['], ['/x', { type: 'other' }], []].map((a) => caught(...a)).join();
"#,
        &[
            (
                "/m/main.js",
                JS,
                r#"
import { twice } from './dep.js';
const later = await import('./later.js');
let scripts; try { importScripts('/x'); } catch (e) { scripts = e.name; }
postMessage([twice(4), later.default, import.meta.url.endsWith('/m/main.js'), location.pathname, this === undefined, scripts].join());
"#,
            ),
            ("/m/dep.js", JS, "export const twice = (x) => 2 * x;"),
            ("/m/later.js", JS, "export default 'later';"),
            ("/data", "text/plain", "data"),
            ("/page.html", "text/html", "postMessage(1)"),
            ("/bad.js", JS, "import './missing.js'; postMessage(1);"),
            ("/syntax.js", JS, "let let = 1;"),
        ],
    );
    h.wait_js(
        "Object.keys(out).sort().join()",
        "badModule,blob,data,gone,html,module,moved,movedModule,near,quiet,syntax,thrown",
    );
    for (name, want) in [
        ("module", "8,later,true,/m/main.js,true,TypeError"),
        // relative to where it was found
        ("near", "8,later,true,/m/main.js,true,TypeError"),
        ("movedModule", "error undefined"),
        ("blob", "blob:,true|data"),
        ("data", "null data:"),
        ("gone", "error undefined"),
        ("html", "error undefined"),
        ("moved", "error undefined"),
        ("badModule", "error undefined"),
        ("thrown", "SecurityError,SyntaxError,TypeError,TypeError"),
    ] {
        assert_eq!(h.js(&format!("out.{name}")), want, "{name}");
    }
    let syntax = h.js("out.syntax");
    assert!(syntax.contains("SyntaxError"), "{syntax}");
    assert!(hit(&seen, "GET /m/main.js")
        .headers
        .contains("cookie: sid=1"));
    assert!(!hit(&seen, "GET /m/main.js?omit").headers.contains("cookie"));
    let console = h.console().join("\n");
    assert!(
        console.contains("its MIME type (\"text/html\")"),
        "{console} {port}"
    );
}

#[test]
fn worker_errors_reach_the_page() {
    let (mut h, ..) = open_with(
        r#"
const w = new Worker('/w.js');
w.onmessage = (e) => log.push(e.data);
w.onerror = (e) => log.push([e.message, e.filename.split('/').pop(), e.lineno, e instanceof ErrorEvent].join());
window.w = w;
"#,
        &[(
            "/w.js",
            JS,
            "onmessage = (e) => {\n  throw new (e.data === 'range' ? RangeError : TypeError)('oops');\n};\nself.onerror = (message, file, line, column, error) => { postMessage([message, line, error.name].join()); if (error.name === 'RangeError') throw new Error('again'); return true; };\naddEventListener('unhandledrejection', (e) => { postMessage('rejected ' + e.reason); e.preventDefault(); });\nPromise.reject('p');\nsetTimeout(() => { postMessage('ready'); });",
        )],
    );
    h.wait_js("log.join()", "rejected p,ready");
    h.js("w.postMessage(1); 0");
    h.wait_js("log[2]", "Uncaught TypeError: oops,2,TypeError");
    assert_eq!(h.js("log.length"), "3");
    // an error in the handler is the page's, and so its window's
    h.js("w.onerror = (e) => { log.push(e.message + e.filename.split('/').pop()); }; window.onerror = (m, f, line) => { log.push('window ' + m + line); return true; }; w.postMessage('range'); 0");
    h.wait_js(
        "log.slice(4).join()",
        "Uncaught Error: againw.js,window Uncaught Error: again4,Uncaught RangeError: oopsw.js,window Uncaught RangeError: oops2",
    );
    h.js("log.length = 3; 0");
    // the same at a window: `true` keeps it out of the console
    h.js("window.onerror = (...a) => { log.push(a.length + a[0]); return true; }; setTimeout(() => { throw new Error('mine'); }); 0");
    h.wait_js("log[3]", "5Uncaught Error: mine");
    assert!(h.console().is_empty(), "{:?}", h.console());
    let (mut h, ..) = open_with(
        "const w = new Worker('/w.js'); w.onerror = (e) => log.push([e.message, e.filename.split('/').pop(), e.lineno, e.type].join());",
        &[("/w.js", JS, "\nconsole.log('hello');\nnope();")],
    );
    h.wait_js("log.length", "1");
    assert_eq!(
        h.js("log[0]"),
        "Uncaught ReferenceError: nope is not defined,w.js,3,error"
    );
    let console = h.console().join("\n");
    assert!(
        console.contains("hello") && console.contains("nope is not defined"),
        "{console}"
    );
}

#[test]
fn workers_end() {
    let running = || crate::js::worker::running();
    let (mut h, port, _) = open_with(
        r#"
window.count = 0;
const spin = new Worker('/spin.js');
spin.onmessage = () => { count++; };
window.spin = spin;
const c = new Worker('/close.js');
c.onmessage = (e) => { log.push(e.data); };
"#,
        &[
            // no deadline for a worker, and only `terminate` ends it
            ("/spin.js", JS, "postMessage(0); try { for (;;) {} } finally { postMessage(1); }"),
            (
                "/close.js",
                JS,
                "setTimeout(() => postMessage('never')); new Worker('/spin.js'); postMessage('one'); close(); postMessage('two');",
            ),
        ],
    );
    h.wait_js("log.join() + count", "one,two1");
    h.js("spin.terminate(); spin.postMessage(1); 0");
    h.run_for(Duration::from_millis(100));
    assert_eq!(h.js("log.join() + count"), "one,two1");
    // a page takes its workers along, whatever they are doing
    h.js("for (let i = 0; i < 3; i++) new Worker('/spin.js').onmessage = () => { count++; }; 0");
    h.wait_js("count", "4");
    assert!(running() >= 3);
    h.js(&format!(
        "setTimeout(() => {{ location.href = 'http://127.0.0.1:{port}/close.js'; }}); 0"
    ));
    h.wait("the next page", |h| h.url().ends_with("/close.js"));
    drop(h);
    let start = Instant::now();
    while running() > 0 && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(5));
    }
    // (other tests that run at the same time may have some)
    let (mut h, ..) = open_with(
        r#"
let failed = 0;
for (let i = 0; i < 40; i++) new Worker('/idle.js').onerror = () => { out.failed = ++failed; };
"#,
        &[("/idle.js", JS, "")],
    );
    h.wait_js("out.failed", "8");
}

#[test]
fn a_worker_out_of_memory_ends_alone() {
    let (mut h, ..) = open_with(
        "const w = new Worker('/w.js'); w.onerror = () => log.push('error'); w.onmessage = (e) => log.push(e.data);",
        &[("/w.js", JS, "setTimeout(() => postMessage('never')); const a = []; for (;;) a.push('x'.repeat(1 << 20) + a.length);")],
    );
    h.wait_js("log.join()", "error");
    let console = h.console().join("\n");
    assert!(console.contains("used too much memory"), "{console}");
    assert_eq!(h.js("1 + 1"), "2");
}

#[test]
fn a_worker_filters_pixels() {
    let (mut h, ..) = open_with(
        r#"
const c = document.createElement('canvas'); c.width = 2; c.height = 1;
const g = c.getContext('2d'); g.fillStyle = '#102030'; g.fillRect(0, 0, 2, 1);
const pixels = g.getImageData(0, 0, 2, 1);
const w = new Worker('/w.js');
w.onmessage = (e) => {
  const d = e.data;
  if (typeof d === 'string') { out.worker = d; return; }
  g.putImageData(d, 0, 0);
  out.done = [d instanceof ImageData, d.width, d.height, [...g.getImageData(1, 0, 1, 1).data].join('+')].join();
};
w.postMessage(pixels, [pixels.data.buffer]);
out.moved = pixels.data.length;
"#,
        &[(
            "/w.js",
            JS,
            r#"
onmessage = (e) => { const d = e.data; for (let i = 0; i < d.data.length; i += 4) d.data[i] = 255; postMessage(d); };
const c = new OffscreenCanvas(1, 1), g = c.getContext('2d');
g.fillStyle = 'rgb(1, 2, 3)'; g.fillRect(0, 0, 1, 1);
postMessage([typeof HTMLCanvasElement, [...g.getImageData(0, 0, 1, 1).data].join('+')].join());
"#,
        )],
    );
    h.wait_js("out.done", "true,2,1,255+32+48+255");
    assert_eq!(h.js("out.moved"), "0");
    h.wait_js("out.worker", "undefined,1+2+3+255");
    assert!(h.console().is_empty(), "{:?}", h.console());
}

/// A port goes from the page through a frame of another origin into that
/// frame's worker, and works from there.
#[test]
fn a_port_reaches_a_worker_in_a_frame() {
    let mut h = H::open(&[(
        "index.html",
        r#"<script>
const c = new MessageChannel(); got = [];
c.port1.onmessage = (e) => got.push(e.data);
c.port1.postMessage('early');
const b = new BroadcastChannel('x'); b.onmessage = (e) => got.push('leaked ' + e.data);
onmessage = (e) => { if (e.data === 'ready') frames[0].postMessage('port', '*', [c.port2]); else got.push(e.data); };
</script>
<iframe sandbox="allow-scripts" srcdoc="<script>
const code = `onmessage = (e) => { const [p] = e.ports; p.onmessage = (m) => p.postMessage([m.data, origin].join()); };`;
const w = new Worker(URL.createObjectURL(new Blob([code])));
onmessage = (e) => w.postMessage('port', e.ports);
const b = new BroadcastChannel('x'); b.postMessage('hello');
try { new Worker('https://example.com/w.js'); } catch (e) { parent.postMessage(e.name, '*'); }
parent.postMessage('ready', '*');
</script>"></iframe>"#,
    )]);
    h.wait_js("got.join(' ')", "SecurityError early,null");
    h.js("c.port1.postMessage('late')");
    h.wait_js("got.join(' ')", "SecurityError early,null late,null");
}
