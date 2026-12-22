//! `structuredClone`, `MessageChannel`, `BroadcastChannel` and
//! `window.postMessage`.

use super::*;

fn page_with(script: &str) -> H {
    H::open(&[(
        "index.html",
        &format!(
            "<!doctype html><body><script>{OUT}
const caught = (f) => {{ try {{ f(); return 'none'; }} catch (e) {{ return e.name; }} }};
{script}</script>"
        ),
    )])
}

#[test]
fn values_are_cloned() {
    let mut h = page_with(
        r#"
const c = structuredClone;
const show = (...v) => v.map((x) => typeof x === 'bigint' ? x + 'n' : Object.is(x, -0) ? '-0' : String(x)).join();
out.primitives = show(c(1), c(-0), c(NaN), c(undefined), c(null), c('é\ud800') === 'é\ud800', c(10n ** 30n), c(true));
out.wrappers = [Object(1), Object('s'), Object(false), Object(5n)].map((x) => { const y = c(x); return typeof y + (y !== x) + y; }).join();
const o = { a: 1, list: [1, , 3], get b() { return 'got'; } };
Object.defineProperty(o, 'hidden', { value: 1 });
o[Symbol('s')] = 1;
o.self = o;
o.list.extra = o.list;
const d = c(o);
out.object = [d !== o, d.self === d, d.list.extra === d.list, 1 in d.list, d.list.length, d.b, 'hidden' in d, Object.getOwnPropertySymbols(d).length, Object.keys(d)].join();
class K { constructor() { this.x = 1; } get y() { return 2; } }
out.proto = Object.getPrototypeOf(c(new K())) === Object.prototype && c(new K()).y === undefined;
const m = new Map([[{ k: 1 }, new Set([1, 'two'])]]); m.set('me', m);
const n = c(m);
out.collections = [n instanceof Map, n.get('me') === n, [...n.keys()][0].k, [...[...n.values()][0]].join('+')].join();
out.date = c(new Date(5)).getTime() + ' ' + c(new Date(NaN)).getTime();
const r = /a(b)/gi; r.lastIndex = 3;
out.regexp = String(c(r)) + c(r).lastIndex;
const e = new RangeError('no', { cause: { why: 1 } }); e.extra = 1;
const f = c(e);
out.error = [f instanceof RangeError, f.name, f.message, f.cause.why, f.cause !== e.cause, f.extra, f.stack === e.stack, Object.keys(f).length].join();
const buf = new Uint8Array([1, 2, 3, 4]).buffer;
const [u, v, w] = c([new Uint8Array(buf, 1, 2), new DataView(buf, 2), buf]);
out.buffers = [u.join('+'), u.buffer === w, v.buffer === w, v.getUint8(0), w !== buf, w.byteLength].join();
const blob = c(new File(['héy'], 'n.txt', { type: 'text/plain', lastModified: 7 }));
t('file', blob.text().then((x) => [x, blob.name, blob.type, blob.lastModified, blob instanceof File].join()));
const x = c(new DOMException('msg', 'AbortError'));
out.domException = [x instanceof DOMException, x.name, x.message, x.code].join();
out.refused = [() => c(() => 1), () => c(Symbol()), () => c({ a: { b() {} } }), () => c(document.body), () => c(window), () => c(new WeakMap()), () => c(Promise.resolve()), () => c(new MessageChannel().port1), () => c(new Headers())].map(caught).join();
out.thrown = caught(() => c({ get a() { throw new RangeError('mine'); } }));
let deep = {}; for (let i = 0, p = deep; i < 100000; i++) p = p.a = {};
let depth = 0; for (let p = c(deep); p; p = p.a) depth++;
out.deep = depth;
"#,
    );
    h.wait_js("typeof out.file", "string");
    for (name, want) in [
        (
            "primitives",
            "1,-0,NaN,undefined,null,true,1000000000000000000000000000000n,true",
        ),
        (
            "wrappers",
            "objecttrue1,objecttrues,objecttruefalse,objecttrue5",
        ),
        ("object", "true,true,true,false,3,got,false,0,a,list,b,self"),
        ("proto", "true"),
        ("collections", "true,true,1,1+two"),
        ("date", "5 NaN"),
        ("regexp", "/a(b)/gi0"),
        ("error", "true,RangeError,no,1,true,,true,0"),
        ("buffers", "2+3,true,true,3,true,4"),
        ("file", "héy,n.txt,text/plain,7,true"),
        ("domException", "true,AbortError,msg,20"),
        ("refused", &["DataCloneError"; 9].join(",")),
        ("thrown", "RangeError"),
        ("deep", "100001"),
    ] {
        assert_eq!(h.js(&format!("out.{name}")), want, "{name}");
    }
}

#[test]
fn transferred_objects_move() {
    let mut h = page_with(
        r#"
const a = new Uint8Array([1, 2, 3]);
const b = structuredClone({ a, b: a.buffer }, { transfer: [a.buffer] });
out.buffer = [a.length, a.buffer.byteLength, b.a.join('+'), b.a.buffer === b.b].join();
const again = new ArrayBuffer(4);
out.twice = caught(() => structuredClone(1, { transfer: [again, again] }));
out.detached = caught(() => structuredClone(1, { transfer: [a.buffer] }));
out.other = caught(() => structuredClone(1, { transfer: [{}] }));
out.list = [null, 5, {}].map((transfer) => caught(() => structuredClone(1, { transfer }))).join();
// a view into a buffer that is gone holds nothing
const tail = new Uint8Array(new ArrayBuffer(4), 1, 2);
structuredClone(0, { transfer: [tail.buffer] });
out.gone = new Blob([tail]).size;
// a failed clone moves nothing
caught(() => structuredClone(() => 1, { transfer: [again] }));
out.kept = again.byteLength;
const { port1, port2 } = new MessageChannel();
port1.postMessage('waiting');
const moved = structuredClone({ p: port2 }, { transfer: [port2] }).p;
out.port = [moved instanceof MessagePort, moved !== port2, caught(() => structuredClone(1, { transfer: [port2] }))].join();
t('moved', new Promise((r) => { moved.onmessage = (e) => r(e.data); }));
out.itself = caught(() => port1.postMessage(1, [port1]));
"#,
    );
    h.wait_js("out.moved", "waiting");
    for (name, want) in [
        ("buffer", "0,0,1+2+3,true"),
        ("twice", "DataCloneError"),
        ("detached", "DataCloneError"),
        ("other", "DataCloneError"),
        ("list", "TypeError,TypeError,TypeError"),
        ("kept", "4"),
        ("gone", "0"),
        ("port", "true,true,DataCloneError"),
        ("itself", "DataCloneError"),
    ] {
        assert_eq!(h.js(&format!("out.{name}")), want, "{name}");
    }
}

#[test]
fn message_ports() {
    let mut h = page_with(
        r#"
window.log = [];
const { port1: a, port2: b } = new MessageChannel();
// addEventListener doesn't start a port, onmessage does
b.addEventListener('message', (e) => log.push('b' + e.data + e.ports.length + e.isTrusted + (e.target === b)));
a.postMessage(1); a.postMessage(2);
log.push('sync');
Promise.resolve().then(() => log.push('micro'));
setTimeout(() => { log.push('idle'); b.start(); }, 20);
// ports sent through ports, before anyone listens
const c = new MessageChannel(), d = new MessageChannel();
c.port1.postMessage('hop', [d.port2]);
d.port1.postMessage('through');
c.port2.onmessage = (e) => { e.ports[0].onmessage = (f) => { out.through = f.data; e.ports[0].postMessage('back'); }; };
d.port1.onmessage = (e) => { out.back = e.data; };
// a handler that throws doesn't lose the next message
const f = new MessageChannel();
f.port2.onmessage = (e) => { if (e.data === 1) throw new Error('first'); out.after = e.data; };
f.port1.postMessage(1); f.port1.postMessage(2);
// nothing arrives after close, on either side
const g = new MessageChannel();
g.port2.onmessage = () => { out.closed = 'message'; };
g.port1.postMessage(1); g.port2.close(); g.port1.postMessage(2);
// a port that keeps itself busy leaves room for everything else
const p = new MessageChannel();
window.spins = 0;
p.port2.onmessage = () => { spins++; p.port1.postMessage(0); };
p.port1.postMessage(0);
"#,
    );
    h.wait_js("log.length", "5");
    assert_eq!(
        h.js("log.join()"),
        "sync,micro,idle,b10truetrue,b20truetrue"
    );
    h.wait_js("out.back", "back");
    assert_eq!(
        h.js("out.through + out.after + out.closed"),
        "through2undefined"
    );
    assert!(h.console().join("\n").contains("first"));
    let n: u64 = h.js("spins").parse().unwrap();
    h.run_for(Duration::from_millis(50));
    let now: u64 = h.js("spins").parse().unwrap();
    assert!(n > 0 && now > n, "{n} {now}");
}

#[test]
fn window_post_message() {
    let mut h = page_with(
        r#"
window.log = [];
addEventListener('message', (e) => log.push([e.data, e.source === window, e.origin === location.origin, e.ports.length].join('/')));
postMessage('star', '*');
postMessage('slash', '/');
postMessage('none');
postMessage('elsewhere', 'https://example.com');
const c = new MessageChannel();
postMessage('port', { targetOrigin: '*', transfer: [c.port1] });
out.bad = caught(() => postMessage(1, 'not a url'));
out.clone = caught(() => postMessage(() => 1, '*'));
postMessage('last', '*');
log.push('sync');
"#,
    );
    h.wait_js(
        "log.join()",
        "sync,star/true/true/0,slash/true/true/0,none/true/true/0,port/true/true/1,last/true/true/0",
    );
    assert_eq!(
        h.js("out.bad + ' ' + out.clone"),
        "SyntaxError DataCloneError"
    );
}

#[test]
fn broadcasts_stay_within_the_origin() {
    let page = "<!doctype html><script>window.log = [];
const c = new BroadcastChannel('news'), d = new BroadcastChannel('other');
c.onmessage = (e) => log.push(e.data.n + e.origin);
d.onmessage = () => log.push('wrong');</script>";
    let (port, _) = serve(vec![route("/", "text/html", "", page)]);
    let (other, _) = serve(vec![route("/", "text/html", "", page)]);
    let mut h = open_port(port);
    let mut same = h.open_tab(&format!("http://127.0.0.1:{port}/"));
    let mut cross = h.open_tab(&format!("http://127.0.0.1:{other}/"));
    h.js("c.postMessage({ n: 1 }); new BroadcastChannel('news').postMessage({ n: 2 })");
    let origin = format!("http://127.0.0.1:{port}");
    // everyone but the sender
    h.wait_js_in(&mut same, "log.join()", &format!("1{origin},2{origin}"));
    h.wait_js("log.join()", &format!("2{origin}"));
    assert_eq!(h.js_in(&mut cross, "log.length"), "0");
    // a closed channel neither sends nor receives
    h.js_in(&mut same, "c.close()");
    assert!(h
        .js_in(&mut same, "try { c.postMessage(1); } catch (e) { e.name }")
        .contains("InvalidStateError"));
    h.js("c.postMessage({ n: 3 })");
    h.run_for(Duration::from_millis(30));
    assert_eq!(h.js_in(&mut same, "log.length"), "2");
}

#[test]
fn messages_are_bounded() {
    let mut h = page_with(
        r#"
window.ports = 0;
out.ports = caught(() => { for (;;) { new MessageChannel(); ports += 2; } });
"#,
    );
    assert_eq!(
        h.js("out.ports + ' ' + (ports <= 10000)"),
        "RangeError true"
    );
    // messages that nobody reads count as the page's memory
    let mut h =
        page_with("window.c = new MessageChannel(), window.big = 'x'.repeat(1 << 20) + 'é€';");
    let got = h.eval("for (let i = 0; i < 20000; i++) c.port1.postMessage(big); 'sent all'");
    assert_ne!(got.as_deref(), Ok("sent all"));
}
