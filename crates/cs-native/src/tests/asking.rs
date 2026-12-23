//! What pages ask the user, and what they can't do about the answer.

use cs_api::{DialogKind, DialogRequest, DialogResponse, Permission, Pick};

use super::*;

impl H {
    /// The questions that are open.
    fn asked(&self) -> Vec<DialogRequest> {
        let mut open: Vec<DialogRequest> = Vec::new();
        for e in &self.events {
            match e {
                TabEvent::Dialog(d) => open.push(d.clone()),
                TabEvent::DialogGone(id) => open.retain(|d| d.id != *id),
                _ => {}
            }
        }
        open
    }

    fn question(&mut self) -> DialogRequest {
        self.wait("a question", |h| !h.asked().is_empty());
        self.asked().remove(0)
    }

    fn respond(&mut self, id: u64, r: DialogResponse) {
        self.tab.respond_dialog(id, r);
        self.events.push(TabEvent::DialogGone(id));
        self.pump();
    }

    fn warned(&self, what: &str) -> bool {
        self.console().iter().any(|m| m.contains(what))
    }

    /// Answer scripts' dialogs with `r`; returns what they asked.
    fn answering(&mut self, r: DialogResponse) -> Rc<RefCell<Vec<DialogRequest>>> {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let log = seen.clone();
        self.engine.set_ask(Rc::new(move |d| {
            log.borrow_mut().push(d);
            r.clone()
        }));
        seen
    }
}

fn site(html: &str) -> (H, String) {
    let (port, _) = serve(vec![route("/", "text/html", "", html)]);
    let origin = format!("http://127.0.0.1:{port}");
    let h = H::open_url(
        &format!("{origin}/"),
        fixture(&[]),
        NativeOptions::default(),
    );
    (h, origin)
}

#[test]
fn script_dialogs_return_the_answer() {
    let (mut h, origin) = site("<title>t</title>");
    let seen = h.answering(DialogResponse::Accept(None));
    assert_eq!(
        h.js("String([confirm('a'), confirm(), alert(1)])"),
        "true,true,"
    );
    h.answering(DialogResponse::Accept(Some("x\u{1F600}".into())));
    assert_eq!(h.js("prompt('b', 5)"), "x\u{1F600}");
    let refused = h.answering(DialogResponse::Cancel);
    assert_eq!(h.js("String([confirm('c'), prompt('d')])"), "false,");
    assert_eq!(h.js("prompt('d') === null"), "true");
    let kinds: Vec<_> = seen.borrow().iter().map(|d| d.kind.clone()).collect();
    use DialogKind::*;
    assert_eq!(kinds, [Confirm, Confirm, Alert]);
    assert_eq!(seen.borrow()[0].message, "a");
    assert!(seen.borrow().iter().all(|d| d.origin == origin));
    let initial = Prompt { default: "".into() };
    assert_eq!(refused.borrow()[1].kind, initial);

    // a tab in the background doesn't ask, but its alert waits
    h.tab.set_active(false);
    refused.borrow_mut().clear();
    assert_eq!(
        h.js("alert('later'); String([confirm('e'), prompt('f')])"),
        "false,"
    );
    assert!(refused.borrow().is_empty());
    assert_eq!(h.question().message, "later");
    assert!(h.warned("only while its tab is shown"));
    // and can't pile up questions
    h.js("for (let i = 0; i < 1000; i++) alert(i)");
    h.pump();
    assert!(h.asked().len() < 10);
}

#[test]
fn waiting_for_an_answer_is_not_the_scripts_time() {
    let (mut h, _) = site("<title>t</title>");
    h.engine.set_ask(Rc::new(|_| {
        std::thread::sleep(Duration::from_millis(400));
        DialogResponse::Accept(None)
    }));
    crate::js::set_task_budget(Duration::from_millis(300));
    let got = h.eval("confirm('slow') && confirm('slower') && 'done'");
    crate::js::set_task_budget(Duration::from_secs(5));
    assert_eq!(got.as_deref(), Ok("done"));
}

#[test]
fn permissions_come_from_the_user_only() {
    let page = r#"<button style="position:absolute;left:0;top:0;width:200px;height:100px"
      onclick="Notification.requestPermission(p => log.push('cb ' + p)).then(p => log.push(p))">n</button>
      <script>var log = [];
      const place = () => navigator.geolocation.getCurrentPosition(
        p => log.push(p.coords.latitude + '/' + p.coords.longitude), e => log.push('E' + e.code));
      let status; navigator.permissions.query({name: 'geolocation'}).then(s => {
        status = s; s.onchange = () => log.push('now ' + s.state) });</script>"#;
    let (port, _) = serve(vec![route("/", "text/html", "", page)]);
    let origin = format!("http://127.0.0.1:{port}");
    let opts = NativeOptions {
        location: Some((1.5, -2.0)),
        ..Default::default()
    };
    let mut h = H::open_url(&format!("{origin}/"), fixture(&[]), opts);
    assert_eq!(
        h.js("status.state + Notification.permission"),
        "promptdefault"
    );
    // one question however often it asks
    h.js("place(); place(); place()");
    let q = h.question();
    assert_eq!(q.kind, DialogKind::Permission(vec![Permission::Location]));
    assert_eq!(q.origin, origin);
    h.js("place()");
    assert_eq!(h.asked().len(), 1);
    assert_eq!(h.js("log.join()"), "");
    // an answer to another question is none to this one
    h.tab.respond_dialog(q.id + 7, DialogResponse::Accept(None));
    h.run_for(Duration::from_millis(30));
    assert_eq!(h.js("log.join() + status.state"), "prompt");
    h.respond(q.id, DialogResponse::Accept(None));
    h.wait_js("log.join()", "now granted,1.5/-2,1.5/-2,1.5/-2,1.5/-2");
    // a second answer changes nothing
    h.tab.respond_dialog(q.id, DialogResponse::Cancel);
    assert_eq!(h.js("status.state"), "granted");
    // the shell takes it back, and refuses
    h.engine.set_permission(&origin, Permission::Location, None);
    h.wait_js("log.pop()", "now prompt");
    h.engine
        .set_permission(&origin, Permission::Location, Some(false));
    h.js("log = []; place()");
    h.wait_js("log.join()", "E1");
    assert!(h.asked().is_empty());

    // notifications: not out of the blue
    h.js("Notification.requestPermission().then(p => log.push('early ' + p))");
    h.wait_js("log.pop()", "early default");
    assert!(h.asked().is_empty());
    h.js("log = []; new Notification('no').onerror = () => log.push('error')");
    h.wait_js("log.join()", "error");
    h.click("button");
    let q = h.question();
    assert_eq!(
        q.kind,
        DialogKind::Permission(vec![Permission::Notifications])
    );
    h.respond(q.id, DialogResponse::Accept(None));
    h.wait_js("log.join()", "error,cb granted,granted");
    h.js("for (let i = 0; i < 99; i++) new Notification('T', {body: 'b'.repeat(5000)})");
    h.pump();
    let made: Vec<_> = h
        .events
        .iter()
        .filter_map(|e| match e {
            TabEvent::Notification { origin, body, .. } => Some((origin.clone(), body.len())),
            _ => None,
        })
        .collect();
    assert_eq!(made, vec![(origin.clone(), 1000); 5]);

    // the question goes with the page
    h.js("log = []");
    h.engine.set_permission(&origin, Permission::Location, None);
    h.js("place()");
    let old = h.question();
    h.js("location.reload()");
    h.wait("the question to go", |h| h.asked().is_empty());
    h.wait("the page", |h| h.core.borrow().is_settled());
    h.tab.respond_dialog(old.id, DialogResponse::Accept(None));
    assert_eq!(h.js("status.state"), "prompt");
}

/// Pages without a site of their own, over an open network, or in a frame
/// of another site get nothing, whatever they do.
#[test]
fn strangers_cannot_ask() {
    let ask = r#"<script>var log = [];
      navigator.geolocation.getCurrentPosition(() => log.push('yes'), e => log.push(e.code));
      log.push(confirm('Your bank asks') + ',' + prompt('Password?') + ',' + alert('Hi') + ',' + Notification.permission);</script>"#;
    let (inner, _) = serve(vec![route("/", "text/html", "", ask)]);
    let framed = format!(
        "<iframe src='http://localhost:{inner}/'></iframe><iframe sandbox='allow-scripts allow-modals' src='/same'></iframe><iframe src='/same'></iframe>"
    );
    let (port, _) = serve(vec![
        route("/", "text/html", "", &framed),
        route("/same", "text/html", "", ask),
    ]);
    let url = format!("http://127.0.0.1:{port}/");
    let mut h = H::open(&[("index.html", "<p>start")]);
    let seen = h.answering(DialogResponse::Accept(None));
    h.tab.navigate(&url);
    h.wait("frames", |h| {
        h.tab.url() == url && h.core.borrow().is_settled()
    });
    let frame = |h: &mut H, i: usize| h.core.borrow_mut().eval_in_frame(&[i], "log.sort().join()");
    for i in [0, 1] {
        h.wait("the refusals", |_| true);
        let start = Instant::now();
        while frame(&mut h, i).as_deref() != Ok("1,false,null,undefined,denied") {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "{:?}",
                frame(&mut h, i)
            );
            h.pump();
        }
    }
    // its own frame may
    assert_eq!(seen.borrow().len(), 3);
    let q = h.question();
    assert_eq!(q.origin, url.trim_end_matches('/'));
    assert_eq!(h.asked().len(), 1);
    // and the answer finds its way there; the frame's end is the question's
    h.js("document.querySelectorAll('iframe')[2].remove()");
    h.wait("the question to go", |h| h.asked().is_empty());

    // a file has no site to remember a decision for
    let mut h = H::open(&[("index.html", ask)]);
    h.wait_js("log.length", "2");
    let kinds: Vec<_> = h.asked().into_iter().map(|d| d.kind).collect();
    assert_eq!(kinds, [DialogKind::Alert]);
    assert_eq!(h.js("log[1]"), "1");
}

const FORM: &str = r#"<style>input,button{display:block;width:200px;height:40px}</style>
  <form method=post enctype=multipart/form-data action=/post target=out>
  <input type=file id=one name=one><input type=file id=many name=many multiple accept=".txt,image/*">
  <input type=file id=dir name=dir webkitdirectory><input name=text value="a&#10;b"><button id=go>go</button></form>
  <iframe name=out></iframe>
  <script>var log = []; for (const t of ['input', 'change', 'cancel'])
    document.addEventListener(t, e => log.push(t + ' ' + e.target.id));</script>"#;

#[test]
fn files_come_from_the_user_only() {
    let (port, seen) = serve(vec![
        route("/", "text/html", "", FORM),
        route("POST /post", "text/html", "", "ok"),
    ]);
    let dir = fixture(&[
        ("a.txt", "one"),
        ("q\"uote.bin", "\r\n--"),
        ("d/x/deep.txt", "deep"),
        ("d/top.html", "top"),
    ]);
    std::os::unix::fs::symlink("/etc/passwd", dir.join("d/link")).unwrap();
    let url = format!("http://127.0.0.1:{port}/");
    let mut h = H::open_url(&url, dir.clone(), NativeOptions::default());
    // a script alone can't open the dialog, nor name a file
    h.js("one.click()");
    h.pump();
    assert!(h.asked().is_empty());
    assert!(h.warned("only right after a click"));
    assert!(h.eval("one.showPicker()").is_err());
    assert!(h.eval("one.value = '/etc/passwd'").is_err());
    h.js("one.files = ['/etc/passwd']; one.setAttribute('value', '/etc/passwd')");
    assert_eq!(h.js("one.files.length + one.value"), "0");

    h.click("#one");
    let q = h.question();
    assert_eq!(q.kind, DialogKind::Files(Pick::File));
    // one click, one dialog
    h.js("one.click(); many.click()");
    assert_eq!(h.asked().len(), 1);
    h.respond(q.id, DialogResponse::Cancel);
    h.js("many.click()");
    h.pump();
    assert!(h.asked().is_empty());
    assert_eq!(h.js("log.join()"), "cancel one");

    h.click("#one");
    let q = h.question();
    h.respond(q.id, DialogResponse::Files(vec![dir.join("a.txt")]));
    assert_eq!(h.js("log.join()"), "cancel one,input one,change one");
    let about = "(f => [f.name, f.size, f.type, f.webkitRelativePath, f instanceof File].join())";
    assert_eq!(
        h.js(&format!("{about}(one.files[0])")),
        "a.txt,3,text/plain,,true"
    );
    assert_eq!(h.js("one.value"), "C:\\fakepath\\a.txt");
    assert_eq!(h.js("one.files === one.files && one.files.item(0) === one.files[0] && one.files.item(1) === null"), "true");
    let dump = h.core.borrow().layout_dump();
    assert!(dump.contains("Button(\"a.txt\")"), "{dump}");
    h.click("#many");
    let q = h.question();
    assert_eq!(q.kind, DialogKind::Files(Pick::Files));
    assert_eq!(q.message, ".txt,image/*");
    let two = vec![dir.join("a.txt"), dir.join("q\"uote.bin")];
    h.respond(q.id, DialogResponse::Files(two));
    h.click("#dir");
    let q = h.question();
    assert_eq!(q.kind, DialogKind::Files(Pick::Folder));
    h.respond(q.id, DialogResponse::Files(vec![dir.join("d")]));
    assert_eq!(
        h.js("[...dir.files].map(f => f.webkitRelativePath).join()"),
        "d/top.html,d/x/deep.txt"
    );
    assert_eq!(
        h.js("[...new FormData(document.forms[0])].map(([k, v]) => k + '=' + (v.name ?? v)).join('|')"),
        "one=a.txt|many=a.txt|many=q\"uote.bin|dir=top.html|dir=deep.txt|text=ab"
    );
    h.js("out = ''; one.cloneNode().files[0].text().then(t => out = t)");
    h.wait_js("out", "one");

    h.click("#go");
    h.wait("the form", |_| {
        seen.lock().unwrap().iter().any(|h| h.line == "POST /post")
    });
    let post = hit(&seen, "POST /post");
    let at = post.headers.find("boundary=").unwrap();
    let boundary = post.headers[at + 9..].lines().next().unwrap();
    let mut parts = String::new();
    for (head, body) in [
        (
            "name=\"one\"; filename=\"a.txt\"\r\nContent-Type: text/plain",
            "one",
        ),
        (
            "name=\"many\"; filename=\"a.txt\"\r\nContent-Type: text/plain",
            "one",
        ),
        (
            "name=\"many\"; filename=\"q%22uote.bin\"\r\nContent-Type: application/octet-stream",
            "\r\n--",
        ),
        (
            "name=\"dir\"; filename=\"top.html\"\r\nContent-Type: text/html",
            "top",
        ),
        (
            "name=\"dir\"; filename=\"deep.txt\"\r\nContent-Type: text/plain",
            "deep",
        ),
        ("name=\"text\"", "ab"),
    ] {
        parts += &format!("--B\r\nContent-Disposition: form-data; {head}\r\n\r\n{body}\r\n");
    }
    let sent = post
        .body
        .replacen(&post.body[..boundary.len() + 2], "--B", 1);
    let own = &post.body[2..boundary.len() + 2];
    assert_eq!(own.to_ascii_lowercase(), boundary);
    assert_eq!(sent.replace(own, "B"), parts + "--B--\r\n");

    h.js("document.forms[0].reset()");
    assert_eq!(
        h.js("one.files.length + many.files.length + one.value"),
        "0"
    );
    // an answer after the page is gone
    h.click("#one");
    let q = h.question();
    h.tab.navigate("about:blank");
    h.wait("the question to go", |h| h.asked().is_empty());
    h.respond(q.id, DialogResponse::Files(vec![dir.join("a.txt")]));
}

/// A server that lets in who says `u:p` in `/club/`, and `x:y` in `/other/`.
fn club() -> (u16, Seen) {
    let (listener, port) = bind();
    let seen = serve_with(listener, |hit| {
        let (path, line) = (hit.line.split(' ').nth(1).unwrap(), hit.line.clone());
        let (realm, key) = match path.split('/').nth(1).unwrap() {
            "club" | "annex" => ("club", "dtpw"), // u:p, in lower case
            "other" => ("other", "edp5"),
            _ => {
                let links = "<a style='position:absolute;left:0;top:0;width:99px;height:99px' href='/club/x'>x</a>";
                return Some(route("", "text/html", "", links));
            }
        };
        if hit.headers.contains(&format!("authorization: basic {key}")) {
            let body = format!("<title>in {line}</title><p>{}</p>", hit.body);
            return Some(route("", "text/html", "", &body));
        }
        let ask = format!("WWW-Authenticate: Basic realm=\"{realm}\"\r\n");
        Some(route("", "text/html", &ask, "<title>keep out</title>").status(401))
    });
    (port, seen)
}

#[test]
fn signing_in() {
    let (port, seen) = club();
    let origin = format!("http://127.0.0.1:{port}");
    let answer = |user: &str, password: &str| DialogResponse::SignIn {
        user: user.into(),
        password: password.into(),
    };
    let mut h = H::open_url(
        &format!("{origin}/"),
        fixture(&[]),
        NativeOptions::default(),
    );
    let titled = |h: &mut H, want: &str| h.wait(want, |h| h.tab.title() == want);
    // what a page loads never asks
    h.js("status = 0; fetch('/club/f').then(r => status = r.status)");
    h.wait_js("status", "401");
    assert!(h.asked().is_empty());
    h.click("a");
    let q = h.question();
    assert_eq!((q.message.as_str(), &q.origin), ("club", &origin));
    let first = |again| DialogKind::SignIn {
        proxy: false,
        again,
    };
    assert_eq!(q.kind, first(false));
    // cancelled: what the server has for strangers
    h.respond(q.id, DialogResponse::Cancel);
    assert_eq!(h.tab.title(), "keep out");
    let pages = h.js("history.length");
    h.tab.reload(false);
    let q = h.question();
    h.respond(q.id, answer("u", "wrong"));
    let q = h.question();
    assert_eq!(q.kind, first(true));
    h.respond(q.id, answer("u", "p"));
    titled(&mut h, "in GET /club/x");
    assert_eq!(h.js("history.length"), pages);
    // known from now on, in this part of the site and this realm
    h.js("fetch('/club/f').then(r => status = r.status)");
    h.wait_js("status", "200");
    h.tab.navigate(&format!("{origin}/annex/y"));
    titled(&mut h, "in GET /annex/y");
    h.tab.navigate(&format!("{origin}/public"));
    h.wait("the public page", |h| h.core.borrow().is_settled());
    assert!(!hit(&seen, "GET /public").headers.contains("authorization"));
    assert!(h.asked().is_empty());
    // a form is sent again
    h.js("document.body.innerHTML = '<form method=post action=/other/z><input name=a value=1></form>'; document.forms[0].submit()");
    let q = h.question();
    assert_eq!(q.message, "other");
    h.respond(q.id, answer("x", "y"));
    titled(&mut h, "in POST /other/z");
    assert_eq!(h.js("document.querySelector('p').textContent"), "a=1");
    // the question goes with the page
    h.tab.navigate(&format!("{origin}/other/../third/"));
    h.wait("the page", |h| h.core.borrow().is_settled());

    // another site can't use it
    let (evil, _) = serve(vec![route("/", "text/html", "", "<title>evil</title>")]);
    h.tab.navigate(&format!("http://localhost:{evil}/"));
    titled(&mut h, "evil");
    seen.lock().unwrap().clear();
    h.js(&format!("new Image().src = '{origin}/club/pixel'; fetch('{origin}/club/fetch', {{credentials: 'include', mode: 'no-cors'}})"));
    h.wait("the requests", |_| seen.lock().unwrap().len() >= 2);
    let sent = seen.lock().unwrap().clone();
    assert!(
        sent.iter().all(|h| !h.headers.contains("authorization")),
        "{sent:?}"
    );
    assert!(h.asked().is_empty());
}

#[test]
fn names_and_passwords_in_addresses() {
    let (port, seen) = club();
    let site = format!("127.0.0.1:{port}");
    // the user's own
    let url = format!("http://u:%70@{site}/club/x");
    let h = H::open_url(&url, fixture(&[]), NativeOptions::default());
    assert_eq!(h.tab.title(), "in GET /club/x");
    assert_eq!(h.tab.url(), format!("http://{site}/club/x"));
    assert!(h.asked().is_empty());
    // wrong: asked once, not tried for ever
    let url = format!("http://u:no@{site}/other/x");
    let mut h = H::open_url(&url, fixture(&[]), NativeOptions::default());
    let q = h.question();
    assert_eq!(
        q.kind,
        DialogKind::SignIn {
            proxy: false,
            again: true
        }
    );
    // a page's
    let mut h = H::open_url(
        &format!("http://{site}/"),
        fixture(&[]),
        NativeOptions::default(),
    );
    seen.lock().unwrap().clear();
    h.js(&format!("location.href = 'http://u:p@{site}/club/x'"));
    h.question();
    assert!(!hit(&seen, "GET /club/x").headers.contains("authorization"));
    assert_eq!(h.tab.url(), format!("http://{site}/club/x"));
}
