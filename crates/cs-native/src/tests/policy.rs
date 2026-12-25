//! What pages may not do: reach more private networks, run what their
//! policy forbids, use what isn't as they said, read files.

use super::*;

const HTML: &str = "text/html";
const JS: &str = "text/javascript";

fn open(url: &str) -> H {
    H::open_url(url, fixture(&[]), NativeOptions::default())
}

/// A page of a public site: it comes through a proxy, so that nobody can
/// tell its address.
fn open_public(url: &str, routes: Vec<Route>) -> H {
    let (port, _) = serve(routes);
    let mut engine = NativeEngine::new(NativeOptions::default(), Arc::new(|| {}));
    let shared = Rc::get_mut(&mut engine.shared).expect("no tab yet");
    let client = Arc::get_mut(&mut shared.client).expect("no request yet");
    client.proxy = cs_net::proxy::ProxyConfig {
        http: Some(cs_net::proxy::ProxyAddr {
            host: "127.0.0.1".into(),
            port,
            auth: None,
        }),
        https: None,
        no_proxy: vec!["127.0.0.1".into()],
    };
    H::open_in(engine, url, fixture(&[]))
}

fn lines(seen: &Seen) -> Vec<String> {
    let mut v: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|h| h.line.clone())
        .collect();
    v.sort();
    v
}

/// A web page can't send requests to servers on this computer, whatever it
/// uses for it; a page of this computer can.
#[test]
fn a_public_page_cannot_reach_this_computer() {
    let any = "Access-Control-Allow-Origin: *\r\n";
    let service = || {
        let names = [
            "/img", "/css", "/js", "/mod", "/fetch", "/xhr", "/sync", "/bg", "/frame", "/self",
            "/ws", "/events", "/work", "/import",
        ];
        serve(names.iter().map(|n| route(n, HTML, any, "")).collect())
    };
    let page = |port: u16| {
        format!(
            r#"<img src="http://127.0.0.1:{port}/img"><link rel=stylesheet href="http://127.0.0.1:{port}/css">
<script src="http://127.0.0.1:{port}/js"></script><script type=module src="http://127.0.0.1:{port}/mod"></script>
<div style="background:url(http://127.0.0.1:{port}/bg)">x</div><iframe src="http://127.0.0.1:{port}/frame"></iframe>
<iframe srcdoc="<script>location = 'http://127.0.0.1:{port}/self'</script>"></iframe>
<script>
var done = [], end = (n) => () => done.push(n);
fetch("http://127.0.0.1:{port}/fetch", {{ mode: "no-cors" }}).then(end("ok"), end("no"));
var x = new XMLHttpRequest(); x.open("GET", "http://127.0.0.1:{port}/xhr"); x.onload = end("ok"); x.onerror = end("no"); x.send();
x = new XMLHttpRequest(); x.open("GET", "http://127.0.0.1:{port}/sync", false);
try {{ x.send(); end("ok")(); }} catch (e) {{ end("no")(); }}
new WebSocket("ws://127.0.0.1:{port}/ws").onclose = end("ws");
new EventSource("http://127.0.0.1:{port}/events").onerror = end("events");
const code = `(async () => {{
  try {{ importScripts("http://127.0.0.1:{port}/import"); }} catch {{}}
  await fetch("http://127.0.0.1:{port}/work", {{ mode: "no-cors" }}).catch(() => 0);
  postMessage("work");
}})()`;
new Worker(URL.createObjectURL(new Blob([code]))).onmessage = (e) => end(e.data)();
</script>"#
        )
    };
    let (port, seen) = service();
    let body = page(port);
    let mut h = open_public(
        "http://evil.example/",
        vec![route("http://evil.example/", HTML, "", &body)],
    );
    h.wait_js("done.sort().join()", "events,no,no,no,work,ws");
    assert_eq!(lines(&seen), Vec::<String>::new());

    let (port, seen) = service();
    let (own, _) = serve(vec![route("/", HTML, "", &page(port))]);
    let mut h = open(&format!("http://127.0.0.1:{own}/"));
    h.wait_js("done.sort().join()", "events,ok,ok,ok,work,ws");
    h.wait("all requests", |_| lines(&seen).len() == 14);
}

#[test]
fn a_policy_decides_what_runs_and_loads() {
    let (other, seen) = serve(vec![
        route("/a.js", JS, "", "log.push('other')"),
        route("/x", HTML, "Access-Control-Allow-Origin: *\r\n", ""),
    ]);
    let csp = "Content-Security-Policy: script-src 'nonce-n' 'self'; connect-src 'self'; style-src 'self'; form-action 'none'; base-uri 'none'\r\n";
    let page = format!(
        r##"<meta http-equiv=content-security-policy content="img-src 'none'">
<base href="http://127.0.0.1:{other}/">
<style>p {{ color: rgb(1, 2, 3) }}</style>
<script nonce=n>var log = ['nonce'], err = (e) => e.name;</script>
<script>log.push('inline')</script><script nonce=N>log.push('case')</script>
<script src="/own.js"></script><script src="http://127.0.0.1:{other}/a.js"></script>
<script nonce=n src="http://127.0.0.1:{other}/a.js"></script>
<script type=module>log.push('module')</script><script type=module nonce=n>log.push('module nonce')</script>
<p id=p onclick="log.push('handler')">p</p><a id=a href="javascript:log.push('url')">a</a>
<img src="/pic"><form id=f action="/form"></form>
<script nonce=n>
for (const f of [() => eval("1"), () => (0, eval)("1"), () => Function("1"), () => (async () => {{}}).constructor("1")])
  try {{ f(); log.push("ran"); }} catch (e) {{ log.push(e.name); }}
const s = document.createElement("script"); s.textContent = "log.push('inserted')"; document.body.append(s);
p.click(); a.click(); f.submit();
fetch("http://127.0.0.1:{other}/x").then(() => log.push("fetched"), () => log.push("no fetch"));
</script>"##
    );
    let (port, own) = serve(vec![
        route("/", HTML, csp, &page),
        route("/own.js", JS, "", "log.push('own')"),
        route("/pic", "image/png", "", ""),
    ]);
    let mut h = open(&format!("http://127.0.0.1:{port}/"));
    h.wait_js(
        "log.includes('no fetch') && log.includes('module nonce')",
        "true",
    );
    let mut log: Vec<String> = h.js("log.join()").split(',').map(str::to_string).collect();
    log.sort();
    assert_eq!(
        log.join(","),
        "EvalError,EvalError,EvalError,EvalError,module nonce,no fetch,nonce,other,own"
    );
    assert_eq!(h.js("getComputedStyle(p).color"), "rgb(0, 0, 0)");
    assert_eq!(h.js("document.baseURI == location.href"), "true");
    assert_eq!(lines(&own), ["GET /", "GET /own.js"]);
    assert_eq!(lines(&seen), ["GET /a.js"]);
    let said = h.console().join("\n");
    for what in [
        "img-src 'none'",
        "inline event handler",
        "javascript: URL",
        "form-action",
    ] {
        assert!(said.contains(what), "{what}: {said}");
    }
}

/// Sockets need `connect-src` and workers `worker-src`. A worker that the
/// page made of its own text has the page's policy, any other its own.
#[test]
fn a_policy_covers_sockets_and_workers() {
    let any = "Access-Control-Allow-Origin: *\r\n";
    let (other, seen) = serve(vec![
        route("/x", HTML, any, ""),
        route("/lib.js", JS, any, "libs.push('other')"),
        route("/lib.mjs", JS, any, "export default 1"),
        route("/ws", HTML, "", ""),
        route("/events", "text/event-stream", any, "data: 1\n\n"),
    ]);
    let tries = format!(
        r#"const out = [], libs = [];
const say = () => postMessage([out, ...libs].join());
try {{ eval("1"); out.push("eval"); }} catch (e) {{ out.push(e.name); }}
try {{ importScripts("http://127.0.0.1:{other}/lib.js"); }} catch (e) {{ out.push(e.name); }}
fetch("http://127.0.0.1:{other}/x").then(() => out.push("fetched"), () => out.push("no fetch")).then(say);"#
    );
    let module = format!(
        r#"let out; try {{ eval("1"); out = "eval"; }} catch (e) {{ out = e.name; }}
import("http://127.0.0.1:{other}/lib.mjs").then(() => "imported", () => "no import").then((s) => postMessage(out + "," + s));"#
    );
    let page = format!(
        r#"<script>
var out = {{}};
const run = (name, url, options) => {{
  const w = new Worker(url, options);
  w.onmessage = (e) => out[name] = e.data;
  w.onerror = () => out[name] = "refused";
}};
const blob = URL.createObjectURL(new Blob([{tries:?}]));
run("blob", blob); run("own", "/own.js"); run("free", "/free.js"); run("module", "/module.mjs", {{ type: "module" }});
run("data", "data:text/javascript,postMessage(1)"); run("path", "/other/own.js"); run("moved", "/moved.js");
new WebSocket("ws://127.0.0.1:{other}/ws").onclose = () => out.ws = "closed";
new WebSocket(`ws://${{location.host}}/ws`).onclose = () => out.own_ws = "closed";
new EventSource("http://127.0.0.1:{other}/events").onerror = () => out.events = "refused";
</script>"#
    );
    let csp = "Content-Security-Policy: script-src 'unsafe-inline'; connect-src 'self'; worker-src blob: http://127.0.0.1:*/own.js http://127.0.0.1:*/free.js http://127.0.0.1:*/module.mjs http://127.0.0.1:*/moved.js\r\n";
    let own = "Content-Security-Policy: script-src 'self'; connect-src 'none'\r\n";
    let away = format!("Location: http://127.0.0.1:{other}/lib.js\r\n");
    let (port, asked) = serve(vec![
        route("/", HTML, csp, &page),
        route("/own.js", JS, own, &tries),
        route("/free.js", JS, "", &tries),
        route("/module.mjs", JS, own, &module),
        route("/other/own.js", JS, "", &tries),
        route("/moved.js", JS, &away, "").status(302),
        route("/ws", HTML, "", ""),
    ]);
    let mut h = open(&format!("http://127.0.0.1:{port}/"));
    h.wait_js(
        "Object.keys(out).sort().map((k) => k + ': ' + out[k]).join('\\n')",
        "blob: EvalError,NetworkError,no fetch
data: refused
events: refused
free: eval,fetched,other
module: EvalError,no import
moved: refused
own: EvalError,NetworkError,no fetch
own_ws: closed
path: refused
ws: closed",
    );
    assert!(!lines(&asked).contains(&"GET /other/own.js".to_string()));
    assert!(lines(&asked).contains(&"GET /ws".to_string()));
    // (by /free.js, and once by the redirect)
    assert_eq!(lines(&seen), ["GET /lib.js", "GET /lib.js", "GET /x"]);
}

/// A page can't use a socket with the cookies its user has on another site.
#[test]
fn sockets_to_other_sites_carry_no_cookies() {
    let (a, seen) = serve(vec![
        route("/set", HTML, "Set-Cookie: s=1\r\n", "a"),
        route("/ws", HTML, "", ""),
    ]);
    let (b, _) = serve(vec![route("/", HTML, "", "b")]);
    let mut h = open(&format!("http://127.0.0.1:{a}/set"));
    let ask =
        format!("var end = 0; new WebSocket('ws://127.0.0.1:{a}/ws').onclose = () => end = 1; 0");
    let cookies = |h: &mut H| {
        h.js(&ask);
        h.wait_js("end", "1");
        let s = seen.lock().unwrap();
        let last = s.last().unwrap();
        assert_eq!(last.line, "GET /ws");
        let from = last
            .headers
            .lines()
            .find_map(|l| l.strip_prefix("origin: "));
        (
            last.headers.contains("cookie: s=1"),
            from.unwrap().to_string(),
        )
    };
    assert_eq!(cookies(&mut h), (true, format!("http://127.0.0.1:{a}")));
    let other = format!("http://localhost:{b}");
    h.tab.navigate(&format!("{other}/"));
    h.wait("the other site", |h| {
        h.core.borrow().is_settled() && h.tab.url().starts_with("http://localhost")
    });
    assert_eq!(cookies(&mut h), (false, other));
}

/// Scripts and styles are taken for what the server says they are, and
/// must be what `integrity` says.
#[test]
fn scripts_must_be_what_they_are_said_to_be() {
    let digest = |s: &str| {
        let d = cs_codec::sha2::sha384(s.as_bytes());
        format!("sha384-{}", cs_codec::base64::encode(&d))
    };
    let any = "Access-Control-Allow-Origin: *\r\n";
    let sniff = "X-Content-Type-Options: nosniff\r\n";
    let (other, _) = serve(vec![
        route("/open", JS, any, "log.push('open')"),
        route("/closed", JS, "", "log.push('closed')"),
    ]);
    let (good, open_js, closed) = (
        digest("log.push('good')"),
        digest("log.push('open')"),
        digest("log.push('closed')"),
    );
    let page = format!(
        r#"<script>var log = []</script>
<script src=/upload></script><script src=/text></script><script src=/nosniff></script>
<script src=/good integrity="{good}"></script><script src=/bad integrity="{good}"></script>
<script crossorigin src="http://127.0.0.1:{other}/open" integrity="{open_js}"></script>
<script src="http://127.0.0.1:{other}/open" integrity="{open_js}"></script>
<script crossorigin src="http://127.0.0.1:{other}/closed" integrity="{closed}"></script>
<script type=module src=/bad?2 integrity="{good}"></script>
<link rel=stylesheet href=/style><link rel=stylesheet href=/plain integrity="{good}"><p id=p>p</p>
<script>onload = () => log.push('end')</script>"#
    );
    let (port, _) = serve(vec![
        route("/", HTML, "", &page),
        route("/upload", "image/png", "", "log.push('upload')"),
        route("/text", "text/plain", "", "log.push('text')"),
        route("/nosniff", "text/plain", sniff, "log.push('nosniff')"),
        route("/good", JS, "", "log.push('good')"),
        route("/bad", JS, "", "log.push('bad')"),
        route("/bad?2", JS, "", "log.push('bad')"),
        route("/style", "text/plain", sniff, "p { color: rgb(1, 2, 3) }"),
        route("/plain", "text/css", "", "p { color: rgb(1, 2, 4) }"),
    ]);
    let mut h = open(&format!("http://127.0.0.1:{port}/"));
    h.wait_js("log.includes('end')", "true");
    assert_eq!(h.js("log.join()"), "text,good,open,end");
    assert_eq!(h.js("getComputedStyle(p).color"), "rgb(0, 0, 0)");
}

/// A page from the disk can't read what lies next to it.
#[test]
fn a_file_cannot_read_its_neighbours() {
    let dir = fixture(&[
        (
            "a.html",
            "<script src=ok.js></script><script type=module src=m.js></script>",
        ),
        ("ok.js", "var ran = 1"),
        ("m.js", "ran = 2"),
        ("secret.txt", "secret"),
    ]);
    let url = format!("file://{}/a.html", dir.display());
    let mut h = H::open_url(&url, dir, NativeOptions::default());
    let read = "var out = ''; fetch('secret.txt').then((r) => r.text()).then((t) => out = t, () => out = 'no'); 0";
    h.js(read);
    h.wait_js("out", "no");
    assert_eq!(h.js("ran"), "1");
}

/// Nor can a page fill a tab with a page that has no address of its own.
#[test]
fn data_pages_are_for_frames() {
    let (port, _) = serve(vec![route(
        "/",
        HTML,
        "",
        "<a id=a href='data:text/html,bank'>a</a><iframe id=f src='data:text/html,<p>x'></iframe>",
    )]);
    let url = format!("http://127.0.0.1:{port}/");
    let mut h = open(&url);
    h.js("a.click(); a.target = '_blank'; a.click(); location = a.href; open(a.href); 0");
    h.run_for(Duration::from_millis(50));
    assert_eq!(h.js("location.href"), url);
    let opened = |e: &TabEvent| matches!(e, TabEvent::OpenTab { .. });
    assert!(!h.events.iter().any(opened));
    assert!(h.core.borrow().layout_dump().contains("Text \"x\""));
}

/// `SameSite` for pages the user is led to, and on the way back there.
#[test]
fn links_from_other_sites_carry_no_strict_cookies() {
    let (a, seen) = serve(vec![
        route("/", HTML, "", "a"),
        route("/set", HTML, "Set-Cookie: s=1; SameSite=Strict\r\n", "a"),
    ]);
    let (b, _) = serve(vec![route("/", HTML, "", "b")]);
    let mut h = open(&format!("http://127.0.0.1:{a}/set"));
    let last = |seen: &Seen| {
        let s = seen.lock().unwrap();
        let hit = s.iter().rev().find(|h| h.line == "GET /").unwrap();
        hit.headers.contains("cookie: s=1")
    };
    let go = |h: &mut H, url: &str, by_page: bool| {
        match by_page {
            true => drop(h.js(&format!("location = '{url}'; 0"))),
            false => h.tab.navigate(url),
        }
        let url = url.to_string();
        h.wait("the page", move |h| {
            h.core.borrow().is_settled() && h.tab.url() == url
        });
    };
    let (a, b) = (
        format!("http://127.0.0.1:{a}/"),
        format!("http://localhost:{b}/"),
    );
    go(&mut h, &a, true);
    assert!(last(&seen), "from the site itself");
    go(&mut h, &b, true);
    go(&mut h, &a, true);
    assert!(!last(&seen), "from another site");
    h.tab.reload(true);
    h.wait("the reload", |h| h.core.borrow().is_settled());
    assert!(!last(&seen), "the same again");
    // in a new tab, which the shell opens
    go(&mut h, &b, true);
    let count = |seen: &Seen| seen.lock().unwrap().len();
    for (by_page, strict) in [(true, false), (false, true)] {
        if by_page {
            h.js(&format!("open('{a}', '_blank', 'noopener'); 0"));
        }
        let before = count(&seen);
        let tab = h.engine.create_tab(
            &a,
            Viewport {
                width: 80,
                height: 60,
                scale: 1.0,
            },
        );
        h.wait("the new tab", |_| count(&seen) > before);
        assert_eq!(last(&seen), strict, "a new tab, by the page: {by_page}");
        drop(tab);
    }
    go(&mut h, &a, false);
    assert!(last(&seen), "typed");
}

/// What the ad and tracker lists name is never asked for, however a page
/// goes about it, redirects included; the switch for the site lets it
/// through.
#[test]
fn listed_requests_are_not_sent() {
    // (the blocker is one for the whole test run: these rules name nothing
    // that another test asks for)
    let lists = cs_block::shared();
    lists.install(cs_block::Filter::new([
        "/listed-by-test/*\n@@/listed-by-test/allowed^",
    ]));
    let any = "Access-Control-Allow-Origin: *\r\n";
    let names = [
        "/listed-by-test/img",
        "/listed-by-test/css",
        "/listed-by-test/js",
        "/listed-by-test/mod",
        "/listed-by-test/fetch",
        "/listed-by-test/frame",
        "/listed-by-test/work",
        "/listed-by-test/bg",
        "/listed-by-test/target",
    ];
    let mut routes: Vec<Route> = names.iter().map(|n| route(n, JS, any, "")).collect();
    routes.push(route(
        "/listed-by-test/allowed",
        JS,
        "",
        "log.push('allowed')",
    ));
    routes.push(route("/ok.js", JS, "", "log.push('ok')"));
    routes.push(route("/hop.js", JS, "Location: /listed-by-test/target\r\n", "").status(302));
    routes.push(route(
        "/",
        HTML,
        "",
        r#"<script>var log = [], fail = (n) => () => log.push('no ' + n);</script>
<img src="/listed-by-test/img" onerror="log.push('no img')">
<link rel=stylesheet href="/listed-by-test/css">
<script src="/listed-by-test/js" onerror="log.push('no js')"></script>
<script type=module src="/listed-by-test/mod"></script>
<script src="/listed-by-test/allowed"></script><script src="/ok.js"></script>
<script src="/hop.js" onerror="log.push('no hop')"></script>
<div style="background:url(/listed-by-test/bg)">x</div><iframe src="/listed-by-test/frame"></iframe>
<script>
fetch("/listed-by-test/fetch").then(fail('?'), fail('fetch'));
new Worker(URL.createObjectURL(new Blob([`importScripts("${location.origin}/listed-by-test/work")`])))
  .onerror = fail('import');
try { new Worker("/listed-by-test/work").onerror = fail('worker'); } catch { fail('worker')(); }
</script>"#,
    ));
    let (port, seen) = serve(routes);
    let url = format!("http://127.0.0.1:{port}/");
    let mut h = open(&url);
    h.wait_js(
        "['allowed', 'ok', 'no img', 'no js', 'no hop', 'no fetch', 'no worker', 'no import'].filter(x => !log.includes(x)).join()",
        "",
    );
    assert_eq!(
        lines(&seen),
        [
            "GET /",
            "GET /hop.js",
            "GET /listed-by-test/allowed",
            "GET /ok.js"
        ]
    );
    let said = h.console().join("\n");
    assert!(said.contains("ad and tracker lists"), "{said}");

    let page = cs_net::url::Url::parse(&url).unwrap();
    lists.set_site(&page, false, false).unwrap();
    let mut again = open(&url);
    again.wait_js("log.includes('allowed')", "true");
    again.wait("the listed script", |_| {
        lines(&seen).contains(&"GET /listed-by-test/js".to_string())
    });
    lists.set_site(&page, true, false).unwrap();
}
