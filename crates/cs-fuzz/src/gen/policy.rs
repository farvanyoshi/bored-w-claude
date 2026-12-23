//! Pages with frames in frames, policies, and scripts that reach across.

use crate::gen::{html, js};
use crate::rng::Rng;

const DIRECTIVES: &[&str] = &[
    "default-src",
    "script-src",
    "script-src-elem",
    "script-src-attr",
    "style-src",
    "img-src",
    "font-src",
    "connect-src",
    "frame-src",
    "child-src",
    "worker-src",
    "form-action",
    "base-uri",
    "sandbox",
    "frame-ancestors",
    "upgrade-insecure-requests",
    "report-uri",
    "SCRIPT-SRC",
    "nonsense",
];

const SOURCES: &[&str] = &[
    "'self'",
    "'none'",
    "*",
    "'unsafe-inline'",
    "'unsafe-eval'",
    "'unsafe-hashes'",
    "'strict-dynamic'",
    "'nonce-a'",
    "'nonce-'",
    "'sha256-ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0='",
    "'sha999-x'",
    "data:",
    "blob:",
    "https:",
    "https://*.example",
    "http://e.x:*/a/b",
    "//e.x",
    "*.",
    "http://[::1]:99999/",
    "é",
    "allow-scripts",
    "allow-same-origin",
    "allow-popups allow-forms",
];

const URLS: &[&str] = &[
    "",
    "#x",
    "about:blank",
    "about:srcdoc",
    "javascript:parent.x=1",
    "javascript:'<p>made</p>'",
    "data:text/html,<p>d<script>top.x=1</script>",
    "data:text/javascript,x=2",
    "data:text/css,p{color:red}",
    "data:,",
    "blob:null/x",
    "file:///etc/passwd",
    "http://127.0.0.1:1/x",
    "https://[",
    "no-such-file.html",
];

const ACTIONS: &[&str] = &[
    "frames[0].postMessage({a: [1, new Map([[1, 2]])]}, '*')",
    "parent.postMessage('up', location.origin)",
    "top.location = 'javascript:1'",
    "frames[0].location.href = 'about:blank'",
    "document.querySelector('iframe').remove()",
    "document.querySelector('iframe').srcdoc = '<script>parent.document.body.remove()</script>'",
    "document.querySelector('iframe').contentDocument.write('<p>w')",
    "document.body.append(document.querySelector('iframe'))",
    "document.querySelector('iframe').contentWindow.eval('parent.y = this')",
    "document.body.append(document.createElement('iframe'))",
    "eval('x = 1')",
    "new Function('return this')().z = 1",
    "setTimeout('x = 2', 0)",
    "document.head.innerHTML += '<meta http-equiv=content-security-policy content=\"script-src none\">'",
    "onmessage = (e) => { e.source.postMessage(e.data, '*'); }",
    "const c = new MessageChannel(); frames[0].postMessage(1, '*', [c.port1]); c.port2.postMessage(c)",
    "const s = document.createElement('script'); s.nonce = 'a'; s.text = 'x = 3'; document.body.append(s)",
    "fetch('data:,x', {headers: {cookie: 'a', 'x-http-method-override': 'TRACE'}}).catch(() => 0)",
    "document.forms[0].submit()",
    "history.pushState(1, '', '#' + history.length)",
    "document.cookie = 'a=b; domain=.e.x; samesite=none'",
    "localStorage.x = frames.length",
    "open('about:blank', '_self')",
    "document.open(); document.write('<iframe srcdoc=x>'); document.close()",
    "document.domain = 'e.x'",
    "new Worker('data:text/javascript,onmessage=(e)=>{postMessage(e.data);close()}').postMessage([1])",
    "const w = new Worker(URL.createObjectURL(new Blob(['importScripts(\"data:text/javascript,x=1\"); eval(\"1\"); onmessage = (e) => e.ports[0].postMessage(origin)']))); const m = new MessageChannel(); w.postMessage(1, [m.port1]); m.port2.onmessage = () => w.terminate()",
    "new Worker('data:text/javascript,import(\"data:text/javascript,1\");new Worker(\"data:,\")', {type: 'module'}).onerror = (e) => e.preventDefault()",
    "new WebSocket('ws://127.0.0.1:1/', ['a', 'b']).close(3000, 'x')",
    "new EventSource('data:text/event-stream,data: 1%0a%0a').onmessage = (e) => e.target.close()",
    "const b = new BroadcastChannel('a'); b.onmessage = () => b.close(); new BroadcastChannel('a').postMessage(new Map([[1, new Blob(['x'])]]))",
];

fn words(rng: &mut Rng, from: &[&str]) -> String {
    let n = rng.small();
    let words: Vec<&str> = (0..n).map(|_| *rng.pick(from)).collect();
    words.join(" ")
}

fn policy(rng: &mut Rng) -> String {
    let mut out = String::new();
    for _ in 0..rng.range(1, 4) {
        out.push_str(rng.pick(DIRECTIVES));
        out.push(' ');
        out.push_str(&words(rng, SOURCES));
        out.push_str(rng.pick(&[";", "; ", ",", ";;", "\t;\n"]));
    }
    out
}

fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('&', "&amp;").replace('"', "&quot;"))
}

fn script(rng: &mut Rng, out: &mut String) {
    out.push_str("<script");
    if rng.chance(1, 2) {
        out.push_str(" nonce=a");
    }
    if rng.chance(1, 6) {
        out.push_str(" type=module");
    }
    if rng.chance(1, 4) {
        let sum = quoted(&words(
            rng,
            &["sha256-AAAA", "sha512-", "sha384-x?y", "md5-x"],
        ));
        let src = quoted(rng.pick(URLS));
        out.push_str(&format!(" src={src} integrity={sum}></script>"));
        return;
    }
    out.push('>');
    for _ in 0..rng.range(1, 5) {
        out.push_str(&format!("try {{ {} }} catch (e) {{}}\n", rng.pick(ACTIONS)));
    }
    if rng.chance(1, 4) {
        out.push_str(&js::program(rng, true).replace("</script", "<\\/script"));
    }
    out.push_str("</script>");
}

/// A document with frames up to `depth` levels down.
pub fn page(rng: &mut Rng, depth: usize) -> String {
    let mut out = String::from("<!DOCTYPE html>");
    for _ in 0..rng.small() {
        let p = quoted(&policy(rng));
        out.push_str(&format!(
            "<meta http-equiv=Content-Security-Policy content={p}>"
        ));
    }
    if rng.chance(1, 5) {
        out.push_str(&format!("<base href={}>", quoted(rng.pick(URLS))));
    }
    for _ in 0..rng.range(1, 6) {
        match rng.below(8) {
            0..=2 if depth > 0 => {
                out.push_str("<iframe");
                if rng.chance(1, 3) {
                    out.push_str(&format!(" sandbox={}", quoted(&words(rng, SOURCES))));
                }
                if rng.chance(1, 4) {
                    out.push_str(&format!(" src={}", quoted(rng.pick(URLS))));
                } else {
                    out.push_str(&format!(" srcdoc={}", quoted(&page(rng, depth - 1))));
                }
                out.push_str("></iframe>");
            }
            0..=4 => script(rng, &mut out),
            5 => out.push_str(&format!(
                "<form action={}><input name=a></form>",
                quoted(rng.pick(URLS))
            )),
            6 => out.push_str(&format!(
                "<img src={0} onerror={0}>",
                quoted(rng.pick(URLS))
            )),
            _ => out.push_str(&html::fragment(rng, 2)),
        }
    }
    out
}
