//! Frames: what they show, that strangers stay apart, and that the mouse
//! and the keyboard reach into them. Two test servers are two sites when
//! one is `127.0.0.1` and the other `localhost`.

use super::*;

impl H {
    /// Evaluate `code` in the frame at `path`.
    fn try_frame(&mut self, path: &[usize], code: &str) -> Result<String, String> {
        let r = self.core.borrow_mut().eval_in_frame(path, code);
        self.pump();
        r
    }

    fn frame(&mut self, path: &[usize], code: &str) -> String {
        self.try_frame(path, code)
            .unwrap_or_else(|e| panic!("{path:?} {code}: {e}\nconsole: {:?}", self.console()))
    }

    fn wait_frame(&mut self, path: &[usize], code: &str, want: &str) {
        let start = Instant::now();
        loop {
            let got = self.try_frame(path, code);
            if got.as_deref() == Ok(want) {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "{path:?} {code}: wanted {want}, still {got:?}; console: {:?}",
                self.console()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The colour on the screen.
    pub(super) fn pixel(&mut self, x: usize, y: usize) -> [u8; 3] {
        self.pump();
        self.tab.take_damage();
        let f = self.tab.frame();
        let i = (y * f.width as usize + x) * 4;
        [f.pixels[i], f.pixels[i + 1], f.pixels[i + 2]]
    }

    pub(super) fn press(&mut self, x: f32, y: f32) {
        self.mouse(MouseKind::Move, x, y, 0);
        self.mouse(MouseKind::Down(MouseButton::Left), x, y, 1);
        self.mouse(MouseKind::Up(MouseButton::Left), x, y, 1);
    }

    fn dump(&self) -> String {
        self.core.borrow().layout_dump()
    }

    /// All text, laid out in the page and its frames.
    fn texts(&self) -> String {
        let dump = self.dump();
        let texts = dump.lines().filter_map(|l| {
            let t = l.trim_start().strip_prefix("Text \"")?;
            Some(t.split_once("\" bl=")?.0)
        });
        texts.map(|t| t.trim_end().to_string() + " ").collect()
    }

    fn said(&self, what: &str) -> bool {
        self.console().iter().any(|m| m.contains(what))
    }
}

/// `page` at `/` of a site, and `routes` (which can name it as `{TOP}`) of
/// another one, which `page` can name as `{B}`.
fn two_sites(page: &str, routes: Vec<Route>) -> (H, Seen, Seen) {
    let (a, pa) = bind();
    let (b, pb) = bind();
    let top = format!("http://127.0.0.1:{pa}");
    let other = format!("http://localhost:{pb}");
    let fill = |mut r: Route| {
        let body = String::from_utf8(r.body).unwrap();
        r.body = body.replace("{TOP}", &top).replace("{B}", &other).into();
        r.extra = r.extra.replace("{TOP}", &top).replace("{B}", &other);
        r
    };
    let html = page.replace("{B}", &other).replace("{TOP}", &top);
    let sa = serve_on(a, vec![route("/", "text/html", "", &html)]);
    let sb = serve_on(b, routes.into_iter().map(fill).collect());
    let h = H::open_url(&format!("{top}/"), fixture(&[]), NativeOptions::default());
    (h, sa, sb)
}

/// The frame `f` at the corner of the page, 200 by 100, without a border.
const FRAME: &str = "<!doctype html><style>body{margin:0}iframe{border:0;width:200px;height:100px;display:block}</style>";

#[test]
fn frames_are_drawn_and_load_first() {
    let mut h = H::open(&[
        (
            "index.html",
            &format!(
                r#"{FRAME}<script>var log = []; onload = () => log.push('page');</script>
<iframe src=in.html onload="log.push('frame')"></iframe>
<iframe srcdoc="<body style='background:#00f'><iframe srcdoc='<body bgcolor=#ff0>' style='border:0;margin:20px;width:50px;height:20px'></iframe>"></iframe>
<iframe id=clear srcdoc="<p>see through"></iframe><style>body{{background:#0f0}}</style>"#
            ),
        ),
        (
            "in.html",
            "<style>body{background:red;margin:0}</style><script>var size = innerWidth + 'x' + innerHeight;</script>",
        ),
    ]);
    assert_eq!(h.js("log.join()"), "frame,page");
    assert_eq!(h.frame(&[0], "size"), "200x100");
    assert_eq!(h.pixel(100, 50), [255, 0, 0]);
    assert_eq!(h.pixel(150, 180), [0, 0, 255]);
    // a frame in a frame
    assert_eq!(h.pixel(40, 138), [255, 255, 0]);
    // without a background, the page behind shows
    assert_eq!(h.pixel(190, 290), [0, 255, 0]);
    assert!(h.texts().contains("see through"), "{}", h.texts());
    assert_eq!(
        h.js("length + ',' + (frames[1] === document.querySelectorAll('iframe')[1].contentWindow)"),
        "3,true"
    );

    // changes in a frame, of its size, of its source, and its end
    h.frame(&[0], "document.body.style.background = '#000'");
    h.wait("the frame to change", |_| true);
    assert_eq!(h.pixel(100, 50), [0, 0, 0]);
    h.js("document.querySelector('iframe').style.width = '120px'");
    h.wait_frame(&[0], "innerWidth", "120");
    h.js("document.querySelector('iframe').srcdoc = '<body bgcolor=#123456>'");
    h.wait_js("log.join()", "frame,page,frame");
    assert_eq!(h.pixel(100, 50), [0x12, 0x34, 0x56]);
    h.js("w = frames[0]; document.querySelector('iframe').remove()");
    assert_eq!(h.js("length + ',' + w.closed + ',' + w.length"), "2,true,0");
    assert_eq!(h.pixel(100, 50), [0, 0, 255]);
}

/// A page and a frame of another site can't look into each other, and
/// their messages say truly whom they are from.
#[test]
fn sites_stay_apart() {
    let page = format!(
        r#"{FRAME}<iframe src="{{B}}/f"></iframe><script>
document.cookie = 'top=1'; localStorage.k = 'top'; secret = 42;
got = []; onmessage = (e) => got.push(e.origin + ' ' + e.data + ' ' + (e.source === frames[0]) + ' ' + e.isTrusted);
const why = (f) => {{ try {{ return 'got ' + f(); }} catch (e) {{ return e.name; }} }};
</script>"#
    );
    let inner = r#"<script>
const why = (f) => { try { return 'got ' + f(); } catch (e) { return e.name; } };
got = []; onmessage = (e) => got.push(e.origin + ' ' + e.data);
parent.postMessage('hello', '*');
parent.postMessage('to me', '{TOP}');
parent.postMessage('to another', 'https://example.com');
</script>"#;
    let (mut h, _, seen) = two_sites(
        &page,
        vec![
            route(
                "/f",
                "text/html",
                "Set-Cookie: strict=1; SameSite=Strict\r\nSet-Cookie: plain=1\r\n",
                inner,
            ),
            route("/x", "text/plain", "", "secret"),
            route("/own", "text/html", "", "<script>0</script>"),
        ],
    );
    let b = h.js("document.querySelector('iframe').src.replace('/f', '')");
    h.wait_js("got.length", "2");
    assert_eq!(
        h.js("got.join('|')"),
        format!("{b} hello true true|{b} to me true true")
    );
    for code in [
        "frames[0].document",
        "frames[0].secret",
        "frames[0].location.href",
        "frames[0].name",
        "frames[0].x = 1",
        "Object.getOwnPropertyDescriptor(frames[0], 'document')",
        "frames[0].localStorage",
        "delete frames[0].x",
    ] {
        assert_eq!(
            h.js(&format!("why(() => {code})")),
            "SecurityError",
            "{code}"
        );
    }
    assert_eq!(
        h.js("document.querySelector('iframe').contentDocument"),
        "null"
    );
    assert_eq!(
        h.js("Object.getPrototypeOf(frames[0]) + ',' + frames[0].length + ',' + frames[0].closed"),
        "null,0,false"
    );
    for code in [
        "parent.document",
        "parent.secret",
        "top.document.cookie",
        "parent.location.href",
        "parent.eval",
        "parent.location.assign('/x')",
    ] {
        assert_eq!(
            h.frame(&[0], &format!("why(() => {code})")),
            "SecurityError",
            "{code}"
        );
    }
    assert_eq!(
        h.frame(
            &[0],
            "(parent === top) + ',' + (parent !== window) + ',' + frameElement"
        ),
        "true,true,null"
    );
    assert_eq!(h.frame(&[0], "location.ancestorOrigins[0]"), h.js("origin"));

    // to the wrong address nothing comes
    h.js("frames[0].postMessage('lost', origin); frames[0].postMessage('found', '*')");
    let origin = h.js("origin");
    h.wait_frame(&[0], "got.join('|')", &format!("{origin} found"));

    // no cookies for strangers: not in requests, not in scripts
    assert!(!hit(&seen, "GET /f").headers.contains("cookie:"));
    assert_eq!(
        h.frame(&[0], "document.cookie = 'mine=1'; document.cookie"),
        "\"\"".trim_matches('"')
    );
    h.frame(&[0], "fetch('/x', {credentials: 'include'}).then((r) => r.text()).then((t) => { answer = t; }); 0");
    h.wait_frame(&[0], "typeof answer === 'string' && answer", "secret");
    assert!(!hit(&seen, "GET /x").headers.contains("cookie:"));

    // storage of its own here, which the site's own pages don't see
    assert_eq!(h.frame(&[0], "localStorage.length"), "0");
    h.frame(&[0], "localStorage.k = 'framed'");
    assert_eq!(h.js("localStorage.k"), "top");
    // (databases too)
    let list = "dbs = 0; indexedDB.databases().then((l) => { dbs = l.map((d) => d.name).join() + '.'; }); 0";
    h.frame(
        &[0],
        "indexedDB.open('framed').onsuccess = () => { made = 1; }; 0",
    );
    h.wait_frame(&[0], "typeof made", "number");
    h.frame(&[0], list);
    h.wait_frame(&[0], "dbs", "framed.");
    let mut tab = h.open_tab(&format!("{b}/own"));
    assert_eq!(
        h.js_in(&mut tab, "localStorage.length + ',' + document.cookie"),
        "0,"
    );
    h.js_in(&mut tab, list);
    h.pump();
    assert_eq!(h.js_in(&mut tab, "dbs"), ".");
}

/// Frames of the page's own site share its cookies and storage.
#[test]
fn frames_of_the_same_site() {
    let (port, seen) = serve(vec![
        route(
            "/",
            "text/html",
            "Set-Cookie: s=1; SameSite=Strict\r\n",
            &format!(
                "{FRAME}<script>localStorage.k = 'v';</script><iframe name=in src=/f></iframe>"
            ),
        ),
        route(
            "/f",
            "text/html",
            "",
            "<script>onstorage = (e) => { changed = e.key; };</script>",
        ),
    ]);
    let url = format!("http://127.0.0.1:{port}/");
    let mut h = H::open_url(&url, fixture(&[]), NativeOptions::default());
    assert!(hit(&seen, "GET /f").headers.contains("cookie: s=1"));
    assert_eq!(
        h.frame(&[0], "document.cookie + localStorage.k + name"),
        "s=1vin"
    );
    h.js("localStorage.other = 1");
    h.wait_frame(&[0], "typeof changed === 'string' && changed", "other");
    // what works between pages of one origin
    assert_eq!(
        h.js("frames[0].name + ',' + frames.in.location.pathname"),
        "in,/f"
    );
    h.js("var d = document.querySelector('iframe').contentDocument; d.open(); d.write('<p id=w>'); d.write('written<script>var x = 5<\\/script>'); d.close()");
    h.wait_frame(
        &[0],
        "w.firstChild.data + x + location.href + origin",
        &format!("written5about:blankhttp://127.0.0.1:{port}"),
    );
    // a fresh blank frame has the built-ins at once (reCAPTCHA takes JSON)
    assert_eq!(
        h.js("var f = document.createElement('iframe'); document.body.append(f); [f.contentWindow.JSON.parse('[1]')[0], typeof f.contentWindow.setTimeout, f.contentWindow.Array === Array].join()"),
        "1,function,true"
    );
}

#[test]
fn sandboxes() {
    let inner = "<title>i</title><noscript>no scripts</noscript><script>ran = 1; parent.postMessage([origin, (() => { try { return localStorage.length; } catch (e) { return e.name; } })(), (() => { try { return document.cookie; } catch (e) { return e.name; } })()].join(), '*');</script>";
    let page = format!(
        r#"{FRAME}<script>got = []; onmessage = (e) => got.push(e.origin + ':' + e.data);</script>
<iframe sandbox src=/i></iframe>
<iframe sandbox="allow-scripts" src=/i></iframe>
<iframe sandbox="allow-scripts allow-same-origin" src=/i></iframe>
<iframe src=/csp></iframe>
<iframe sandbox="allow-scripts" srcdoc="<iframe srcdoc='<script>inner = 1; parent.ran = 1</script>'></iframe><script>why = 0; try {{ parent.document }} catch (e) {{ why = e.name }}</script>"></iframe>"#
    );
    let (port, _) = serve(vec![
        route("/", "text/html", "", &page),
        route("/i", "text/html", "", inner),
        route(
            "/csp",
            "text/html",
            "Content-Security-Policy: sandbox allow-scripts\r\n",
            inner,
        ),
    ]);
    let url = format!("http://127.0.0.1:{port}");
    let mut h = H::open_url(&url, fixture(&[]), NativeOptions::default());
    h.wait_js("got.length", "3");
    let mut got: Vec<String> = h
        .js("got.join('|')")
        .split('|')
        .map(str::to_string)
        .collect();
    got.sort();
    assert_eq!(
        got,
        [
            format!("{url}:{url},0,"),
            "null:null,SecurityError,SecurityError".into(),
            "null:null,SecurityError,SecurityError".into(),
        ]
    );
    // a stranger's built-ins are not to be had
    assert_eq!(
        h.js("try { String(frames[0].JSON) } catch (e) { e.name }"),
        "SecurityError"
    );
    // no scripts: what `<noscript>` has is shown
    assert_eq!(h.try_frame(&[0], "1"), Err("no scripts here".into()));
    assert!(h.texts().contains("no scripts"), "{}", h.texts());
    assert_eq!(h.js("document.querySelector('iframe').sandbox.length + document.querySelectorAll('iframe')[2].sandbox.contains('allow-scripts')"), "1");
    // the sandbox holds for the frames in it
    assert_eq!(h.frame(&[4], "why"), "SecurityError");
    assert_eq!(h.frame(&[4, 0], "inner + origin"), "1null");
    assert!(h.try_frame(&[4], "ran").is_err());

    // what else it forbids
    h.events.clear();
    h.frame(&[1], "alert(1); open('/other'); document.body.innerHTML = '<form action=/x><button>'; document.querySelector('form').submit(); top.location = '/evil'; 0");
    h.run_for(Duration::from_millis(50));
    let bad = |e: &TabEvent| matches!(e, TabEvent::Dialog(_) | TabEvent::OpenTab { .. });
    assert!(!h.events.iter().any(bad));
    for what in [
        "Blocked a dialog",
        "in a new tab: the page is sandboxed",
        "Blocked a form",
        "may not navigate another window: it is sandboxed",
    ] {
        assert!(h.said(what), "{what}: {:?}", h.console());
    }
    assert_eq!(h.url(), format!("{url}/"));
}

#[test]
fn pages_that_may_not_be_framed() {
    let page = format!(
        "{FRAME}<script>loads = 0;</script>{}",
        ["deny", "same", "anc", "ok", "to-deny", "wins"]
            .map(|p| format!("<iframe src='{{B}}/{p}' onload='loads++'></iframe>"))
            .concat()
    );
    let secret = "<script>ran = 1</script><p>secret";
    let xfo = |v: &str| format!("X-Frame-Options: {v}\r\n");
    let csp = |v: &str| format!("Content-Security-Policy: frame-ancestors {v}\r\n");
    let (mut h, _, _) = two_sites(
        &page,
        vec![
            route("/deny", "text/html", &xfo("DENY"), secret),
            route("/same", "text/html", &xfo("sameorigin"), secret),
            route(
                "/anc",
                "text/html",
                &csp("'self' https://example.com"),
                secret,
            ),
            route(
                "/ok",
                "text/html",
                &csp("{TOP}"),
                "<script>ran = 1</script><p>okay",
            ),
            route("/to-deny", "text/html", "Location: /deny\r\n", "").status(302),
            route(
                "/wins",
                "text/html",
                &(xfo("DENY") + &csp("*")),
                "<script>ran = 1</script><p>okay",
            ),
        ],
    );
    h.wait_js("loads", "6");
    let dump = h.texts();
    assert!(!dump.contains("secret"), "{dump}");
    assert_eq!(dump.matches("okay").count(), 2);
    assert_eq!(dump.matches("shown here.").count(), 4, "{dump}");
    for i in [0, 1, 2, 4] {
        assert!(h.try_frame(&[i], "1").is_err());
    }
    assert!(h.said("'X-Frame-Options' to 'deny'") && h.said("frame-ancestors 'self'"));
    // the page's own say, whether it is http or not
    let (port, seen) = serve(vec![
        route("/", "text/html", "Content-Security-Policy: frame-src 'self'\r\n", "<iframe src=/in></iframe><iframe src=//localhost:1/x></iframe><iframe src='data:text/html,<p>data'></iframe><iframe srcdoc='<p>doc<iframe src=//localhost:1/y>'></iframe><iframe src=file:///etc/passwd></iframe>"),
        route("/in", "text/html", "", "<p>in"),
    ]);
    let h = H::open_url(
        &format!("http://127.0.0.1:{port}/"),
        fixture(&[]),
        NativeOptions::default(),
    );
    hit(&seen, "GET /in");
    let dump = h.texts();
    assert!(dump.contains("in ") && dump.contains("doc "), "{dump}");
    assert!(!dump.contains("data ") && !dump.contains("root:"), "{dump}");
    assert_eq!(dump.matches("shown here.").count(), 4, "{dump}");
}

#[test]
fn frames_have_limits() {
    // a page in itself, once
    let h = H::open(&[("index.html", "<p>me</p><iframe src=index.html></iframe>")]);
    assert_eq!(h.dump().matches("\"me\"").count(), 2, "{}", h.dump());
    // different addresses: until it is too deep
    let (port, seen) = serve(
        (0..20)
            .map(|i| {
                let next = format!("<p>level</p><iframe src=/{}></iframe>", i + 1);
                route(
                    Box::leak(format!("/{i}").into_boxed_str()),
                    "text/html",
                    "",
                    &next,
                )
            })
            .collect(),
    );
    let h = H::open_url(
        &format!("http://127.0.0.1:{port}/0"),
        fixture(&[]),
        NativeOptions::default(),
    );
    assert_eq!(seen.lock().unwrap().len(), 9);
    assert!(h.said("deep are not shown"));
    // side by side
    let many = "<iframe srcdoc='<p>x'></iframe>".repeat(300);
    let mut h = H::open(&[("index.html", &many)]);
    assert_eq!(h.dump().matches("--- frame").count(), 100);
    assert!(h.said("more than 100 frames"));
    assert_eq!(
        h.js("[...document.querySelectorAll('iframe')].filter((f) => f.contentWindow).length"),
        "100"
    );
    // room for others once some are gone
    h.js("[...document.querySelectorAll('iframe')].slice(0, 290).forEach((f) => f.remove())");
    h.wait("the last ones", |h| {
        h.dump().matches("--- frame").count() == 10
    });
}

/// What goes wrong in a frame ends the frame.
#[test]
fn failures_stay_in_their_frame() {
    let mut h = H::open(&[
        ("index.html", &format!("{FRAME}<script>ticks = 0; setInterval(() => ticks++, 5);</script><iframe src='in.html?cs-panic=render'></iframe><iframe src='in.html?cs-panic=parse'></iframe><iframe src=in.html></iframe><p>outside")),
        ("in.html", "<script>ok = 1</script><p>inside"),
    ]);
    let dump = h.texts();
    assert!(
        dump.contains("outside") && dump.contains("inside"),
        "{dump}"
    );
    assert!(dump.matches("engine failed on this").count() >= 1, "{dump}");
    assert!(!h.events.iter().any(|e| matches!(e, TabEvent::Crashed(_))));
    assert_eq!(h.frame(&[2], "ok"), "1");
    let n: u32 = h.js("ticks").parse().unwrap();
    h.run_for(Duration::from_millis(50));
    assert!(h.js("ticks").parse::<u32>().unwrap() > n);
    // a frame that never stops is stopped; the others go on
    crate::js::set_task_budget(Duration::from_millis(100));
    let _ = h.try_frame(&[2], "for (;;);");
    assert_eq!(h.frame(&[2], "ok"), "1");
}

#[test]
fn clicking_and_typing_in_frames() {
    let inner = r#"<!doctype html><style>body{margin:0;height:900px}a,button,input{display:block;margin:0 0 0 30px;width:100px;height:20px;border:0;padding:0}button:hover{background:#f00}</style>
<button onclick="n = (window.n || 0) + 1">b</button><input id=i><input id=j>
<a href=#there>link</a>
<script>keys = []; addEventListener('keydown', (e) => keys.push(e.key)); focused = [];
for (const t of ['focus', 'blur']) addEventListener(t, (e) => { if (e.target === window) focused.push(t); });
onscroll = () => { y = scrollY; }; onclick = (e) => { at = e.clientX + ',' + e.clientY; }</script>"#;
    let page = format!("{FRAME}<style>iframe{{margin:50px;transform:translate(10px)}}body{{height:3000px}}</style><input id=own style='position:absolute;top:200px'><iframe src='{{B}}/f'></iframe><script>keys = 0; onkeydown = () => keys++; over = []; const f = document.querySelector('iframe'); f.onmouseover = () => over.push('in'); f.onmouseout = () => over.push('out');</script>");
    let (mut h, ..) = two_sites(&page, vec![route("/f", "text/html", "", inner)]);
    // the frame's corner is at (60, 50)
    h.press(60.0 + 40.0, 50.0 + 10.0);
    assert_eq!(h.frame(&[0], "n + ':' + at"), "1:40,10");
    assert_eq!(
        h.js("over.join() + (document.activeElement === f)"),
        "intrue"
    );
    h.wait("the hover style", |_| true);
    h.run_for(Duration::from_millis(80));
    assert_eq!(h.pixel(60 + 125, 50 + 2), [255, 0, 0]);
    // typing
    h.events.clear();
    h.press(60.0 + 40.0, 50.0 + 30.0);
    assert!(h.events.contains(&TabEvent::EditableFocus(true)));
    for c in "hi".chars() {
        h.key(Key::Char(c));
    }
    h.tab.insert_text(" there");
    assert_eq!(h.frame(&[0], "i.value + keys.join('')"), "hi therehi");
    assert_eq!(h.js("keys"), "0");
    // Tab goes through the frame and out of it
    h.key(Key::Tab);
    h.key(Key::Char('2'));
    assert_eq!(
        h.frame(&[0], "j.value + document.activeElement.id + focused.join()"),
        "2jfocus"
    );
    h.key(Key::Tab);
    assert_eq!(h.frame(&[0], "document.activeElement.tagName"), "A");
    h.events.clear();
    h.key(Key::Tab);
    assert!(h.events.contains(&TabEvent::EditableFocus(true)));
    h.key(Key::Char('o'));
    assert_eq!(h.js("document.activeElement.id + own.value"), "owno");
    assert_eq!(
        h.frame(&[0], "document.hasFocus() + focused.join()"),
        "falsefocus,blur"
    );
    // and back in, to the last thing
    h.key(Key::BackTab);
    assert_eq!(h.js("document.activeElement === f"), "true");
    h.key(Key::Enter);
    h.wait_frame(&[0], "location.hash", "#there");
    // the wheel scrolls the frame, then the page around it
    let wheel = |h: &mut H, dy: i32| {
        h.mouse(
            MouseKind::Wheel {
                dx: 0.0,
                dy: dy as f32 * 100.0,
            },
            100.0,
            100.0,
            0,
        )
    };
    wheel(&mut h, 2);
    assert_eq!(h.frame(&[0], "scrollY + ',' + y"), "200,200");
    assert_eq!(h.js("scrollY"), "0");
    wheel(&mut h, 50);
    assert_eq!(h.frame(&[0], "scrollY"), "800");
    assert_eq!(h.js("scrollY"), "0");
    wheel(&mut h, 1);
    assert_eq!(h.frame(&[0], "scrollY"), "800");
    assert_eq!(h.js("scrollY"), "100");
    // a drag that leaves the frame still belongs to it
    h.js("scrollTo(0, 0)");
    h.frame(
        &[0],
        "scrollTo(0, 0); document.onmouseup = (e) => { up = e.clientY; }; 0",
    );
    h.mouse(MouseKind::Move, 100.0, 60.0, 0);
    h.mouse(MouseKind::Down(MouseButton::Left), 100.0, 60.0, 1);
    h.mouse(MouseKind::Move, 100.0, 400.0, 0);
    h.mouse(MouseKind::Up(MouseButton::Left), 100.0, 400.0, 1);
    assert_eq!(h.frame(&[0], "up"), "350");
    h.mouse(MouseKind::Move, 100.0, 401.0, 0);
    assert_eq!(h.js("over.at(-1)"), "out");
    // keys go to the page again after a click on it
    h.press(400.0, 500.0);
    h.key(Key::Char('x'));
    assert_ne!(h.js("keys"), "0");
}

/// A frame of a stranger can't take the keyboard from the page.
#[test]
fn focus_is_not_stolen() {
    let page = format!("{FRAME}<iframe src='{{B}}/f'></iframe><input id=own>");
    let inner = "<input id=i style='width:100px;height:30px'><script>i.focus(); setInterval(() => i.focus(), 5)</script>";
    let (mut h, ..) = two_sites(&page, vec![route("/f", "text/html", "", inner)]);
    h.click("#own");
    h.run_for(Duration::from_millis(30));
    h.key(Key::Char('p'));
    assert_eq!(h.js("own.value"), "p");
    assert_eq!(h.frame(&[0], "i.value"), "");
    // with the user's click it can
    h.press(180.0, 80.0);
    h.run_for(Duration::from_millis(30));
    h.key(Key::Char('q'));
    assert_eq!(h.frame(&[0], "i.value"), "q");
}

#[test]
fn navigation_and_history_of_frames() {
    let page = |t: &str| format!("<title>{t}</title><script>var t = '{t}';</script>");
    let index = format!("{FRAME}<title>top</title><script>var stay = 1;</script><a id=l target=f href=/b>l</a><iframe name=f src=/a></iframe><iframe name=g src=/c></iframe>");
    let (port, seen) = serve(vec![
        route("/", "text/html", "", &index),
        route("/a", "text/html", "", &(page("a") + "<a id=n href=/b style='display:block;height:40px'>n</a><a target=_top href=/d style='display:block;height:40px'>up</a>")),
        route("/b", "text/html", "", &page("b")),
        route("/c", "text/html", "", &page("c")),
        route("/d", "text/html", "", &page("d")),
        route("POST /p", "text/html", "", &page("p")),
    ]);
    let mut h = H::open_url(
        &format!("http://127.0.0.1:{port}/"),
        fixture(&[]),
        NativeOptions::default(),
    );
    let can = |h: &H| {
        h.events.iter().rev().find_map(|e| match e {
            TabEvent::LoadingState {
                can_go_back,
                can_go_forward,
                ..
            } => Some((*can_go_back, *can_go_forward)),
            _ => None,
        })
    };
    assert_eq!(can(&h), Some((false, false)));
    // a link in the frame, a link to the frame, a script
    h.press(20.0, 60.0);
    h.wait_frame(&[0], "t", "b");
    assert!(hit(&seen, "GET /b")
        .headers
        .contains(&format!("referer: http://127.0.0.1:{port}/a")));
    assert_eq!(can(&h), Some((true, false)));
    h.js("frames.g.location = '/d'");
    h.wait_frame(&[1], "t", "d");
    assert_eq!(h.js("history.length + ',' + stay"), "3,1");
    // Back and Forward move the frames in turn; the page stays
    h.tab.go_back();
    h.wait_frame(&[1], "t", "c");
    assert_eq!(h.frame(&[0], "t"), "b");
    h.frame(&[1], "history.back()");
    h.wait_frame(&[0], "t", "a");
    assert_eq!(can(&h), Some((false, true)));
    h.tab.go_forward();
    h.wait_frame(&[0], "t", "b");
    assert_eq!(h.js("stay"), "1");
    // a form that posts into a frame
    h.js("document.body.insertAdjacentHTML('beforeend', '<form method=post action=/p target=g><input name=x value=1>'); document.querySelector('form').submit()");
    h.wait_frame(&[1], "t", "p");
    assert_eq!(hit(&seen, "POST /p").body, "x=1");
    // to the top
    h.tab.go_back();
    h.tab.go_back();
    h.wait_frame(&[0], "t", "a");
    h.press(20.0, 100.0);
    h.wait("the new page", |h| {
        h.url().ends_with("/d") && h.core.borrow().is_settled()
    });
}

/// A stranger's frame may take the user away only after a click in it.
#[test]
fn frames_and_the_top_page() {
    let page = format!("{FRAME}<iframe src='{{B}}/f'></iframe>");
    let (mut h, ..) = two_sites(
        &page,
        vec![
            route("/f", "text/html", "", "<body style='height:90px' onclick='top.location = \"/gone\"'><script>top.location = '/early'; parent.location.href = 'javascript:stolen = 1'; open('/pop'); alert('hello')</script>"),
            route("/gone", "text/html", "", "<p>gone"),
        ],
    );
    h.run_for(Duration::from_millis(50));
    assert!(h.url().ends_with("/"));
    assert_eq!(h.js("typeof stolen"), "undefined");
    assert!(h.said("may not navigate another window") && h.said("only after a click"));
    assert!(!h
        .events
        .iter()
        .any(|e| matches!(e, TabEvent::Dialog(_) | TabEvent::OpenTab { .. })));
    h.frame(
        &[0],
        "onclick = () => { parent.location.href = 'javascript:stolen = 1'; }",
    );
    h.press(20.0, 60.0);
    h.wait("the page to go", |h| h.url().ends_with("/gone"));
    assert!(h.said("may not run in another site"));
}

#[test]
fn messages_carry_structured_data() {
    let mut h = H::open(&[(
        "index.html",
        r#"<iframe srcdoc="<script>onmessage = (e) => { e.source.postMessage(e.data, '*', e.ports); };</script>"></iframe>
<script>
const say = (v) => new Promise((r) => { onmessage = (e) => r(e); frames[0].postMessage(v, '*'); });
const same = async (v) => JSON.stringify([(await say(v)).data]);
const name = (f) => { try { f(); return 'fine'; } catch (e) { return e.name; } };
</script>"#,
    )]);
    let mut ask = |code: &str, want: &str| {
        h.js(&format!("out = 0; (async () => {code})().then((v) => {{ out = 'ok:' + v; }}, (e) => {{ out = 'ok:!' + e; }}); 0"));
        h.wait_js("out && out.slice(3)", want);
    };
    ask(
        "same([1, 'a\\u2028\"', null, true, {a: {b: [2]}}])",
        "[[1,\"a\u{2028}\\\"\",null,true,{\"a\":{\"b\":[2]}}]]",
    );
    ask("{ const d = (await say([undefined, NaN, -0, Infinity, 12n, 1e21])).data; return [d[0], d[1], Object.is(d[2], -0), d[3], typeof d[4], d[5]].join(); }", ",NaN,true,Infinity,bigint,1e+21");
    ask("{ const a = {x: 1}; a.me = a; const d = (await say([a, a])).data; return d[0] === d[1] && d[0].me === d[0] && d[0].x; }", "1");
    ask("{ const d = (await say({m: new Map([[1, new Set(['s'])]]), d: new Date(5), r: /a\\/b/gi, e: new RangeError('no'), s: [1,,3], b: Object(true)})).data; return [[...d.m.get(1)], +d.d, d.r, d.e instanceof RangeError, d.e.message, 1 in d.s, d.s.length, typeof d.b, d.b == true].join(); }", "s,5,/a\\/b/gi,true,no,false,3,object,true");
    ask("{ const u = new Uint16Array([1, 256, 65535]); const d = (await say({u: u.subarray(1), v: new DataView(u.buffer, 2, 2), b: u.buffer})).data; return [d.u.constructor.name, [...d.u], d.v.getUint8(1), d.b === d.u.buffer, d.b.byteLength].join(); }", "Uint16Array,256,65535,1,true,6");
    ask("{ const d = (await say(new File(['héllo'], 'f.txt', {type: 'text/plain', lastModified: 7}))).data; return [d instanceof File, d.name, d.type, d.lastModified, await d.text()].join(); }", "true,f.txt,text/plain,7,héllo");
    ask("{ const i = new ImageData(2, 1); i.data[5] = 9; const d = (await say(i)).data; return [d instanceof ImageData, d.width, d.data[5]].join(); }", "true,2,9");
    // keys that are special are only names
    ask("{ const d = (await say(JSON.parse('{\"__proto__\": 1, \"constructor\": 2}'))).data; return Object.keys(d).join() + (Object.getPrototypeOf(d) === Object.prototype); }", "__proto__,constructortrue");
    for bad in [
        "() => 1",
        "Symbol()",
        "document.body",
        "window",
        "frames[0]",
        "Promise.resolve()",
        "new Event('x')",
        "{a: [localStorage]}",
    ] {
        ask(
            &format!("name(() => frames[0].postMessage({bad}, '*'))"),
            "DataCloneError",
        );
    }
    ask(
        "name(() => frames[0].postMessage(1, 'nonsense'))",
        "SyntaxError",
    );
    // ports, there and back, and what was sent before they were moved
    ask("{ const c = new MessageChannel(); c.port1.postMessage('early'); const e = await new Promise((r) => { onmessage = r; frames[0].postMessage('x', '*', [c.port2]); }); const [p] = e.ports; const got = []; await new Promise((r) => { p.onmessage = (e) => { got.push(e.data); if (got.length === 2) r(); }; c.port1.postMessage({late: 1}); }); return got[0] + got[1].late + name(() => frames[0].postMessage(1, '*', [c.port2])); }", "early1DataCloneError");
    ask("{ const c = new MessageChannel(); const p = new Promise((r) => { c.port1.onmessage = r; }); const b = new ArrayBuffer(8); c.port2.postMessage(b, [b]); return (await p).data.byteLength + ',' + b.byteLength; }", "8,0");
    ask("{ const c = new MessageChannel(); c.port1.onmessage = () => { bad = 1; }; c.port1.close(); c.port2.postMessage(1); await new Promise((r) => setTimeout(r, 20)); return typeof bad; }", "undefined");
    // to oneself; structuredClone
    ask("{ const e = await new Promise((r) => { onmessage = r; postMessage([1], '*'); }); return e.data[0] + ',' + (e.source === window); }", "1,true");
    ask("{ const o = {a: new Date(1)}, c = structuredClone(o); return c !== o && c.a !== o.a && +c.a; }", "1");
    ask(
        "structuredClone(new ArrayBuffer(3)).byteLength + name(() => structuredClone())",
        "3TypeError",
    );
}

#[test]
fn find_and_hints_reach_into_frames() {
    let mut h = H::open(&[(
        "index.html",
        &format!(
            "{FRAME}<p style='margin:0;height:20px'>word one</p><iframe srcdoc=\"<body style='margin:0;height:900px'><a href=/x style='display:block;height:20px'>link</a><p style='margin-top:500px'>word two\"></iframe><p>word three"
        ),
    )]);
    let found = |h: &H| {
        h.events.iter().rev().find_map(|e| match e {
            TabEvent::FindResult { active, total, .. } => Some((*active, *total)),
            _ => None,
        })
    };
    h.tab.find("word", true, false);
    h.pump();
    assert_eq!(found(&h), Some((1, 3)));
    h.tab.find("word", true, true);
    h.pump();
    assert_eq!(found(&h), Some((2, 3)));
    // the match was brought into view: its highlight is on the screen
    let orange = (0..100).any(|y| h.pixel(3, 20 + y) != [255, 255, 255]);
    assert!(orange);
    h.tab.find("word", true, true);
    h.tab.find("word", true, true);
    h.pump();
    assert_eq!(found(&h), Some((1, 3)));
    h.tab.stop_find(true);
    h.core
        .borrow_mut()
        .eval_in_frame(&[0], "scrollTo(0, 0)")
        .unwrap_err();

    let mut h = H::open(&[(
        "index.html",
        &format!("{FRAME}<p style='margin:0;height:20px'></p><iframe srcdoc=\"<body style='margin:0'><a href=http://x.example/ style='display:block;margin-top:10px;height:20px'>link</a>\"></iframe>"),
    )]);
    h.tab.request_hints();
    h.pump();
    let hints = h.events.iter().find_map(|e| match e {
        TabEvent::HintTargets(t) => Some(t.clone()),
        _ => None,
    });
    let hints = hints.unwrap();
    assert_eq!(hints.len(), 1);
    assert_eq!(hints[0].url.as_deref(), Some("http://x.example/"));
    assert_eq!((hints[0].rect.y, hints[0].rect.h), (30, 20));
}

#[test]
fn text_of_frames_in_text_mode() {
    let mut h = H::open(&[(
        "index.html",
        &format!("{FRAME}<p>outside</p><iframe srcdoc=\"<body style='margin:0'><p>inside</p><p style='margin-top:300px'>below\"></iframe>"),
    )]);
    h.tab.set_text_cells(Some(cs_api::TextCells {
        width: 8,
        height: 16,
        char_width: |_| 1,
    }));
    h.run_for(Duration::from_millis(50));
    let runs = h.tab.text_runs();
    let text: Vec<&str> = runs.iter().map(|r| r.text.trim()).collect();
    assert_eq!(text, ["outside", "inside"]);
    let y = runs[1].y;
    assert!(y > runs[0].y, "{y}");
}

#[test]
fn lazy_frames_wait() {
    let (port, seen) = serve(vec![
        route("/", "text/html", "", &format!("{FRAME}<iframe loading=lazy src=/near></iframe><div style='height:5000px'></div><iframe loading=lazy src=/far></iframe>")),
        route("/near", "text/html", "", "near"),
        route("/far", "text/html", "", "far"),
    ]);
    let mut h = H::open_url(
        &format!("http://127.0.0.1:{port}/"),
        fixture(&[]),
        NativeOptions::default(),
    );
    h.wait("the near frame", |h| h.dump().contains("\"near\""));
    assert!(!seen.lock().unwrap().iter().any(|h| h.line == "GET /far"));
    h.js("scrollTo(0, 5000)");
    h.wait("the far frame", |h| h.dump().contains("\"far\""));
}

/// Frames that aren't shown still run, as sign-in pages count on.
#[test]
fn hidden_frames_run() {
    let mut h = H::open(&[(
        "index.html",
        r#"<style>iframe{display:none}</style><script>got = []; onmessage = (e) => got.push(e.data);</script>
<iframe onload="got.push('load')" srcdoc="<p id=p>x</p><script>parent.postMessage(innerWidth + ',' + p.offsetWidth, '*'); setTimeout(() => parent.postMessage('timer', '*'), 5);</script>"></iframe>"#,
    )]);
    h.wait_js("got.length", "3");
    assert_eq!(h.js("got.sort().join('|')"), "0,0|load|timer");
    // shown later, it has its size
    h.js("document.querySelector('iframe').style.display = 'block'");
    h.wait_frame(&[0], "innerWidth + ',' + (p.offsetWidth > 0)", "300,true");
}

#[test]
fn quiet_frames_let_the_browser_sleep() {
    let mut h = H::open(&[(
        "index.html",
        "<script>onmessage = () => {};</script><iframe srcdoc='<script>onmessage = () => {}; onload = () => parent.postMessage(1, \"*\");</script><p>x'></iframe><iframe style='display:none' srcdoc='<p>y'></iframe>",
    )]);
    h.run_for(Duration::from_millis(30));
    assert_eq!(h.core.borrow().next_wakeup(), None);
}

/// Neither a flood of messages nor two pages that never stop talking
/// fill the memory or hold up the tab.
#[test]
fn floods_of_messages_end() {
    // (30,000 clones take a while when every allocation may collect)
    crate::js::set_task_budget(Duration::from_secs(60));
    let mut h = H::open(&[(
        "index.html",
        r#"<script>n = 0; onmessage = (e) => { n++; e.source.postMessage(1, '*'); };</script>
<iframe srcdoc="<script>onmessage = (e) => { e.source.postMessage(1, '*'); }; parent.postMessage(1, '*');</script>"></iframe>
<iframe srcdoc="<script>m = 0; onmessage = () => m++;</script>"></iframe>"#,
    )]);
    let t = Instant::now();
    h.pump();
    assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    h.wait_js("n > 5", "true");
    // (10,000 messages under KELP_GC_STRESS on a busy machine)
    crate::js::set_task_budget(Duration::from_secs(60));
    h.js("sent = 0; try { for (; sent < 30000; sent++) frames[1].postMessage(sent, '*'); } catch (e) { why = e.name; }");
    crate::js::set_task_budget(crate::js::TASK_BUDGET);
    assert_eq!(h.js("why + (sent <= 10000)"), "QuotaExceededErrortrue");
    h.wait_frame(&[1], "m > 5000", "true");
    h.run_for(Duration::from_millis(100));
    let m: usize = h.frame(&[1], "m").parse().unwrap();
    assert!(m <= 10_000, "{m}");
}

/// A file in a frame is saved, never shown, and only after a click.
#[test]
fn attachments_in_frames() {
    let file = "Content-Disposition: attachment; filename=f.html\r\n";
    let (port, _) = serve(vec![
        route("/", "text/html", "", &format!("{FRAME}<iframe src=/file></iframe><iframe src=/link></iframe>")),
        route("/file", "text/html", file, "<script>ran = 1</script>evil"),
        route("/link", "text/html", "", "<script>stays = 1; location = '/file';</script><body style='margin:0'><a href=/file style='display:block;height:50px'>get</a>"),
    ]);
    let dir = std::env::temp_dir().join(format!("cs-native-frame-dl-{}", std::process::id()));
    let opts = NativeOptions {
        download_dir: dir.clone(),
        ..NativeOptions::default()
    };
    let mut h = H::open_url(&format!("http://127.0.0.1:{port}/"), fixture(&[]), opts);
    h.wait("both refusals", |h| {
        h.console()
            .iter()
            .filter(|m| m.contains("Blocked a download"))
            .count()
            == 2
    });
    assert!(!h.texts().contains("evil"));
    assert!(!dir.exists());
    h.press(20.0, 120.0);
    let asked = |h: &H| {
        h.events.iter().find_map(|e| match e {
            TabEvent::Dialog(d) if d.kind == cs_api::DialogKind::Download => Some(d.id),
            _ => None,
        })
    };
    h.wait("the question", |h| asked(h).is_some());
    assert!(!dir.exists(), "written before the answer");
    let id = asked(&h).unwrap();
    h.tab
        .respond_dialog(id, cs_api::DialogResponse::Accept(None));
    h.wait("the file", |h| {
        h.events
            .iter()
            .any(|e| matches!(e, TabEvent::Download(d) if d.complete))
    });
    assert_eq!(
        std::fs::read_to_string(dir.join("f.html")).unwrap(),
        "<script>ran = 1</script>evil"
    );
    assert_eq!(h.frame(&[1], "stays"), "1");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Blending and filters on a frame's root stop at the edges of the frame.
#[test]
fn effects_stay_in_their_frame() {
    let mut h = H::open(&[(
        "index.html",
        r#"<body style="margin:0;background:#ff0"><style>iframe { position:absolute; top:50px; width:100px; height:100px; border:0 }</style>
<iframe style="left:0" srcdoc="<html style='filter:invert(1)'><body style='margin:0;background:#f00'>"></iframe>
<iframe style="left:200px" srcdoc="<body style='margin:0'><div style='height:50px;background:#0ff;mix-blend-mode:multiply'>"></iframe>"#,
    )]);
    h.wait("both frames", |h| h.core.borrow().is_settled());
    assert_eq!(h.pixel(50, 20), [255, 255, 0]);
    assert_eq!(h.pixel(150, 100), [255, 255, 0]);
    // not multiplied with the page's yellow
    assert_eq!(h.pixel(250, 75), [0, 255, 255]);
    assert_eq!(h.pixel(250, 125), [255, 255, 0]);
}

/// `srcdoc` and XHTML documents need no doctype for the standard layout.
#[test]
fn standards_mode_without_a_doctype() {
    let probe = "<div id=t style='width:50'></div><script></script>";
    let mut h = H::open(&[
        (
            "index.html",
            &format!("<!doctype html><iframe srcdoc=\"{probe}\"></iframe><iframe src=old.html></iframe><iframe src=new.xhtml></iframe>"),
        ),
        ("old.html", probe),
        ("new.xhtml", probe),
    ]);
    // a length without a unit is a quirk
    for (i, quirk) in [(0, "false"), (1, "true"), (2, "false")] {
        h.wait_frame(&[i], "t.offsetWidth === 50", quirk);
    }
}

/// XHTML is read as XML: CDATA sections, `<x/>`, and scripts that see what
/// is before them.
#[test]
fn xhtml_pages_are_xml() {
    let page = r#"<!DOCTYPE html><html xmlns="http://www.w3.org/1999/xhtml"><head><script src="a.js"/>
        <style><![CDATA[ div { height: 30px } ]]></style></head>
        <body><div id="a"/><script><![CDATA[ seen = 1 < 2 && !document.getElementById("b"); ]]></script>
        <div id="b"/></body></html>"#;
    let mut h = H::open(&[
        ("index.html", "<!doctype html><iframe src=p.xhtml></iframe>"),
        ("p.xhtml", page),
        ("a.js", "first = document.body === null"),
    ]);
    h.wait_frame(
        &[0],
        "[seen, first, a.offsetHeight, a.childNodes.length, b.previousElementSibling.localName].join()",
        "true,true,30,0,script",
    );
}

/// A script of a frame that replaces its document asks for something of the
/// old one in the same turn: that must not reach the new one.
#[test]
fn a_script_cannot_act_on_the_document_that_replaced_its_own() {
    let mut h = H::open(&[(
        "index.html",
        r#"<!doctype html><iframe srcdoc="<form></form><script>open('about:k', '_self'); document.forms[0].submit()</script>"></iframe>"#,
    )]);
    h.wait("the new document", |h| h.core.borrow().is_settled());
    assert!(
        !h.console()
            .iter()
            .any(|m| m.contains("engine failed") || m.contains("out of bounds")),
        "{:?}",
        h.console()
    );
    assert_eq!(h.js("frames[0].location.href"), "about:k");
}

/// What the user does in a frame goes on after its script has run, with an
/// element that must still be there.
#[test]
fn input_goes_on_in_a_frame_that_is_leaving() {
    let away = "window.open('about:k', '_self')";
    let cases = [
        ("onmousedown", away, "about:k"),
        ("onmouseup", away, "about:k"),
        ("onfocusin", away, "about:k"),
        ("onbeforeinput", away, "about:k"),
        ("onfocusout", away, "about:k"),
        // the form is sent after this, and the newest address wins
        ("onformdata", away, "about:x?t="),
    ];
    for (event, script, expected) in cases {
        let page = format!(
            r#"<!doctype html><style>*{{margin:0}}iframe{{border:0}}</style><iframe width=300 height=200 srcdoc="<style>*{{margin:0;padding:0}}input,button{{display:block;width:200px;height:20px;border:0}}</style>{filler}<form action='about:x' {event}=&quot;{script}&quot;><input id=t name=t><button>go</button></form>"></iframe>"#,
            filler = "<b><i></i></b>".repeat(20),
        );
        let mut h = H::open(&[("index.html", page.leak())]);
        h.wait("the frame", |h| h.core.borrow().is_settled());
        h.press(20.0, 10.0);
        h.key(Key::Char('a'));
        h.press(20.0, 30.0);
        h.press(20.0, 10.0);
        h.key(Key::Enter);
        h.wait("the frame to settle", |h| h.core.borrow().is_settled());
        assert!(
            !h.console()
                .iter()
                .any(|m| m.contains("engine failed") || m.contains("out of bounds")),
            "{event}: {:?}",
            h.console()
        );
        let at = h.js("frames[0].location.href");
        assert!(at.starts_with(expected), "{event}: {at}");
    }
}
