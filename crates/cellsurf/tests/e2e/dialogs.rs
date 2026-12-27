//! Questions to the user, in both engines: scripts' dialogs, permissions,
//! files, sign-ins, certificate errors; and link hints in embedded pages.

use super::*;

#[path = "passwords.rs"]
mod passwords;

/// Like the other tests' `find_text`, with the toolbar, which the browser's
/// own questions cover.
fn find_text(s: &VirtualScreen, text: &str) -> Option<(u32, u32)> {
    (1..s.rows - 1).find_map(|r| {
        let line = s.row_text(r);
        let col = line[..line.find(text)?].chars().count() as u32;
        let (cw, ch) = (u32::from(CW), u32::from(CH));
        Some((col * cw + cw / 2, r as u32 * ch + ch / 2))
    })
}

const S10: Duration = Duration::from_secs(10);

/// A browser in text mode, so that the tests can find words.
struct Browser {
    t: Term,
    engine: &'static str,
}

impl Browser {
    fn open(engine: &'static str, home: &std::path::Path, url: &str, title: &str) -> Browser {
        Browser::with(engine, home, url, title, &[])
    }

    fn with(
        engine: &'static str,
        home: &std::path::Path,
        url: &str,
        title: &str,
        env: &[(&str, &str)],
    ) -> Browser {
        let display = env.iter().any(|(k, _)| *k == "DISPLAY");
        let headless = if display {
            "--no-headless"
        } else {
            "--headless"
        };
        let args = ["--engine", engine, headless, url];
        let t = Term::spawn_as(Profile::Plain, &args, home, env);
        let mut b = Browser { t, engine };
        let engine = b.engine;
        b.t.wait_for(
            &format!("{title} ({engine})"),
            Duration::from_secs(30),
            |s| s.row_text(0).contains(title),
        );
        b
    }

    fn title(&mut self, want: &str) {
        let what = format!("the title {want} ({})", self.engine);
        self.t
            .wait_for(&what, S10, |s| s.row_text(0).contains(want));
    }

    fn see(&mut self, want: &str) {
        let what = format!("{want} ({})", self.engine);
        self.t
            .wait_for(&what, S10, |s| find_text(s, want).is_some());
    }

    fn gone(&mut self, text: &str) {
        let what = format!("no {text} ({})", self.engine);
        self.t
            .wait_for(&what, S10, |s| find_text(s, text).is_none());
    }

    fn click(&mut self, text: &str) {
        self.see(text);
        let (x, y) = find_text(&self.t.screen, text).unwrap();
        self.t.click(x, y);
    }

    fn send(&mut self, keys: &str) {
        self.t.send(keys.as_bytes());
    }

    /// Leave a question alone for as long as it wants before it listens.
    fn settle(&mut self) {
        self.t.pump(Duration::from_millis(700));
    }

    fn row(&self, text: &str) -> u32 {
        let (_, y) = find_text(&self.t.screen, text).unwrap();
        y / u32::from(CH)
    }

    fn command(&mut self, line: &str) {
        self.send("\x1b");
        self.t.pump(Duration::from_millis(200));
        self.send(&format!(":{line}\r"));
    }

    fn quit(mut self) {
        self.t.send(b"\x11"); // Ctrl+Q
        let engine = self.engine;
        assert!(
            self.t.wait_exit(Duration::from_secs(20)),
            "{engine} did not exit"
        );
    }
}

fn chromium() -> bool {
    let on = std::env::var("CELLSURF_E2E_CEF").ok().as_deref() == Some("1");
    if !on {
        eprintln!("skipped: set CELLSURF_E2E_CEF=1 to run the Chromium end-to-end test");
    }
    on
}

fn url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/")
}

fn script_dialogs(engine: &'static str) {
    let page = r#"<!doctype html><title>start</title>
        <p><button onclick="document.title='C '+confirm('Really do it?')+' '+(++n)">confirm it</button>
        <p><button onclick="document.title='P '+prompt('Your name?','Ann')">prompt me</button>
        <p><button onclick="for(let i=0;i<99;i++)alert('flood '+i);document.title='flooded'">flood it</button>
        <script>n=0</script>"#;
    let port = serve(vec![("/", page.into())]);
    let home = temp_home(&format!("script-dialogs-{engine}"));
    let mut b = Browser::open(engine, &home, &url(port), "start");
    b.click("confirm it");
    b.see("Really do it?");
    b.see(&format!("Confirm — http://127.0.0.1:{port}"));
    // a page's dialog stays off the toolbar
    assert!(b.row("Confirm —") > 2);
    b.send("\r");
    b.title("C true 1");
    b.gone("Really do it?");
    b.click("confirm it");
    b.see("Really do it?");
    b.send("\x1b");
    b.title("C false 2");
    b.click("confirm it");
    b.see("Really do it?");
    b.click("[Cancel]");
    b.title("C false 3");

    b.click("prompt me");
    b.see("Your name?");
    b.send("\x1b[200~ Lee\x1b[201~\r");
    b.title("P Ann Lee");
    b.click("prompt me");
    b.see("Your name?");
    b.send("\x1b");
    b.title("P null");

    b.click("flood it");
    b.see("flood 0");
    b.send("x"); // no more from this site
    b.title("flooded");
    b.click("confirm it");
    b.title("C false 4");
    b.quit();
}

#[test]
fn native_script_dialogs() {
    script_dialogs("native");
}

#[test]
fn chromium_script_dialogs() {
    if chromium() {
        script_dialogs("cef");
    }
}

const PERMISSIONS: &str = r#"<!doctype html><title>start</title>
    <p><button onclick="where()">where am I</button>
    <p><button onclick="Notification.requestPermission().then(p=>document.title='N '+p+' '+(++n))">notify me</button>
    <p><button onclick="new Notification('Tea',{body:'is ready'})">tell me</button>
    <p><button onclick="state()">look up</button>
    <script>n=0;
    function where(){navigator.geolocation.getCurrentPosition(
      p=>document.title='L '+p.coords.latitude+' '+p.coords.longitude+' '+(++n),
      e=>document.title='L error '+e.code+' '+(++n))}
    async function state(){const q=async name=>(await navigator.permissions.query({name})).state;
      document.title='Q '+await q('geolocation')+' '+Notification.permission+' '+(++n)}
    </script>"#;

fn permissions(engine: &'static str, env: &[(&str, &str)]) {
    let port = serve(vec![("/", PERMISSIONS.into()), ("/2", PERMISSIONS.into())]);
    let home = temp_home(&format!("permissions-{engine}{}", env.len()));
    std::fs::write(home.join("config"), "location = 52.5, 13.25\n").unwrap();
    let site = format!("http://127.0.0.1:{port}");
    let mut b = Browser::with(engine, &home, &url(port), "start", env);
    b.click("look up");
    b.title("Q prompt default 1");

    b.click("where am I");
    b.see("know your location");
    b.see(&format!("Permission — {site}"));
    // it covers the toolbar, where no page can draw
    assert_eq!(b.row("Permission —"), 1);
    // keys and clicks meant for the page don't answer it
    b.send("\x1b[B\r\r");
    b.click("[Allow this time]");
    b.t.pump(Duration::from_millis(200));
    b.see("[Allow this time]");
    b.settle();
    b.send("\r"); // Enter alone refuses
    b.title("L error 1 2");
    // and it doesn't nag
    b.click("where am I");
    b.title("L error 1 3");

    b.click("notify me");
    b.see("send you notifications");
    b.settle();
    b.send("\x1b[B\x1b[B\r"); // always
    b.title("N granted 4");
    b.click("tell me");
    if engine == "native" {
        let line = format!("127.0.0.1:{port}: Tea is ready");
        b.t.wait_for(&line, S10, |s| s.row_text(s.rows - 1).contains(&line));
        let osc = format!("\x1b]9;127.0.0.1:{port}: Tea is ready\x1b\\");
        assert!(
            contains(&b.t.raw, osc.as_bytes()),
            "no desktop notification"
        );
    }
    let saved = std::fs::read_to_string(home.join("permissions")).unwrap();
    assert_eq!(saved, format!("allow notifications {site}\n"));

    // a refusal for this time can be taken back
    b.command("permissions");
    b.see("may not know your location");
    b.send("\x1b[Bx");
    b.gone("may not know your location");
    b.send("\x1b");
    b.click("where am I");
    b.see("know your location");
    b.settle();
    b.click("[Allow this time]");
    b.title("L 52.5 13.25 5");
    b.quit();

    // the next run knows what was decided for good, and only that
    let mut b = Browser::with(engine, &home, &url(port), "start", env);
    b.click("look up");
    b.title("Q prompt granted 1");
    b.command("permissions");
    b.see("may send you notifications");
    b.send("x");
    b.gone("may send you notifications");
    b.command(&format!("open {site}/2"));
    b.title("start");
    b.click("look up");
    b.title("Q prompt default 1");
    b.quit();
    assert_eq!(
        std::fs::read_to_string(home.join("permissions")).unwrap(),
        ""
    );
}

#[test]
fn native_permissions() {
    permissions("native", &[]);
}

#[test]
fn chromium_permissions() {
    if chromium() {
        permissions("cef", &[]);
    }
}

/// With a display Chromium asks in another way (see `permissions.js`).
#[test]
fn chromium_permissions_with_a_display() {
    if !chromium() {
        return;
    }
    let Some((_server, display)) = display(200) else {
        return;
    };
    permissions("cef", &[("DISPLAY", &display)]);
}

#[test]
fn chromium_questions_in_the_background_with_a_display() {
    if !chromium() {
        return;
    }
    let Some((_server, display)) = display(1000) else {
        return;
    };
    questions_in_the_background("cef", &[("DISPLAY", &display)]);
}

/// A page that copies while it loads isn't worth a question, which Chromium
/// would ask here and on a Mac: it would take the mouse and the keys.
#[test]
fn chromium_selects_and_copies_with_a_display() {
    if !chromium() {
        return;
    }
    let Some((_server, display)) = display(1800) else {
        return;
    };
    select_and_copy("cef", "sixel", Profile::Xterm, Some(&display));
}

/// An X server that shows nothing, with a number from `from` on.
fn display(from: u32) -> Option<(Server, String)> {
    let display = format!(":{}", from + std::process::id() % 700);
    let args = [&display, "-screen", "0", "640x480x24", "-nolisten", "tcp"];
    let Ok(server) = Command::new("Xvfb").args(args).spawn() else {
        eprintln!("skipped: no Xvfb command");
        return None;
    };
    std::thread::sleep(Duration::from_secs(1));
    Some((Server(server), display))
}

/// A question waits until its tab is shown, says which page a frame is in,
/// and a script can't ask something over it. (Chromium with a display, which
/// a Mac always has, keeps its question to itself until then: the script's
/// comes first.)
fn questions_in_the_background(engine: &'static str, env: &[(&str, &str)]) {
    let held = engine == "cef" && (!env.is_empty() || cfg!(target_os = "macos"));
    let page = r#"<!doctype html><title>start</title>
        <p><button onclick="setTimeout(ask,1500)">ask later</button>
        <script>function ask(){navigator.geolocation.getCurrentPosition(
          p=>document.title='L yes',e=>document.title='L error '+e.code);
          setTimeout(()=>{document.title='S '+prompt('Password?')},300)}</script>"#;
    let port = serve(vec![
        ("/", page.into()),
        ("/2", "<title>two</title>".into()),
    ]);
    let home = temp_home(&format!("background-{engine}{}", env.len()));
    // (decisions of every kind are fine with the engine)
    let mut all = String::new();
    for p in cs_api::Permission::ALL {
        for word in ["allow", "refuse"] {
            all += &format!("{word} {} https://{word}.example\n", p.name());
        }
    }
    std::fs::write(home.join("permissions"), all).unwrap();
    let mut b = Browser::with(engine, &home, &url(port), "start", env);
    b.click("ask later");
    b.command(&format!("tabopen {}2", url(port)));
    b.title("two");
    b.t.wait_for("the mark on the tab", S10, |s| {
        s.row_text(0).contains("? 1")
    });
    assert!(find_text(&b.t.screen, "know your location").is_none());
    b.send("K"); // the tab on the left
    if held {
        b.see("Password?");
        b.send("\x1b");
        b.title("S null");
    }
    b.see("know your location");
    b.t.pump(Duration::from_millis(800));
    assert!(find_text(&b.t.screen, "Password?").is_none());
    b.send("\x1b");
    b.quit();
}

#[test]
fn native_questions_in_the_background() {
    questions_in_the_background("native", &[]);
}

#[test]
fn chromium_questions_in_the_background() {
    if chromium() {
        questions_in_the_background("cef", &[]);
    }
}

fn files(engine: &'static str) {
    let page = r#"<!doctype html><title>start</title>
        <p><label for=f>one file</label> <input type=file id=f accept=".txt" onchange="show(this)">
        <p><label for=g>some files</label> <input type=file id=g multiple onchange="show(this)">
        <p><button onclick="document.getElementById('f').value='';document.title='cleared '+f.files.length">clear</button>
        <form method=post enctype=multipart/form-data action="/post"><p><input type=file name=up id=h>
        <button>send it</button></form>
        <script>async function show(i){let t='';
          for(const f of i.files)t+=' '+f.name+'='+await f.text();document.title='F'+t}</script>"#;
    let (port, log) = serve_logged(vec![
        ("/", page.into()),
        ("/post", "<title>posted</title>".into()),
    ]);
    let home = temp_home(&format!("files-{engine}"));
    let dir = home.join("docs");
    std::fs::create_dir(&dir).unwrap();
    for (name, text) in [("a one.txt", "1"), ("b two.txt", "2"), (".hidden", "3")] {
        std::fs::write(dir.join(name), text).unwrap();
    }
    let mut b = Browser::open(engine, &home, &url(port), "start");
    b.click("one file");
    b.see("Hand over files —");
    b.see(".txt"); // what the page asks for
    b.settle();
    b.send(&format!("{}/", dir.display()));
    b.see("b two.txt");
    assert!(find_text(&b.t.screen, ".hidden").is_none());
    b.send("two\r"); // (no such file: only part of a name)
    b.see("There is no such file");
    b.send("\x1b[B\r");
    b.title("F b two.txt=2");
    b.click("some files"); // starts where the last one was
    b.see("a one.txt");
    b.settle();
    b.send("\x1b[B\t\t\r");
    b.title("F a one.txt=1 b two.txt=2");
    b.click("one file");
    b.see("Hand over files —");
    b.settle();
    b.send("\x1b");
    b.gone("Hand over files —");
    b.click("clear");
    b.title("cleared 0");

    b.click("send it");
    b.title("posted");
    b.send("\x1b");
    b.t.pump(Duration::from_millis(200));
    b.send("H");
    b.title("start");
    b.quit();
    let log = log.lock().unwrap();
    let post = log.iter().find(|r| r.starts_with("POST /post")).unwrap();
    assert!(post.contains("multipart/form-data; boundary="), "{post}");
    assert!(post.contains(r#"name="up"; filename="""#), "{post}");
}

#[test]
fn native_files() {
    files("native");
}

#[test]
fn chromium_files() {
    if chromium() {
        files("cef");
    }
}

fn sign_in(engine: &'static str) {
    let port = serve(vec![
        (
            "/",
            "<title>start</title><a href=/secret>members only</a>".into(),
        ),
        ("/secret", "<title>members</title><a href=/>out</a>".into()),
    ]);
    let home = temp_home(&format!("sign-in-{engine}"));
    let mut b = Browser::open(engine, &home, &url(port), "start");
    b.click("members only");
    b.see(&format!("Sign in — http://127.0.0.1:{port}"));
    assert_eq!(b.row("Sign in —"), 1);
    b.see("It says: vault");
    b.settle();
    b.send("u\rwrong");
    b.see("•••••");
    assert!(find_text(&b.t.screen, "wrong").is_none());
    b.send("\r");
    b.see("did not accept");
    b.settle();
    b.send("u\tp\r");
    b.title("members");
    // once is enough
    b.click("out");
    b.title("start");
    b.click("members only");
    b.title("members");
    b.quit();
    // no trace of it on the disk
    let mut dirs = vec![home];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            if e.path().is_dir() {
                dirs.push(e.path());
            } else {
                let bytes = std::fs::read(e.path()).unwrap_or_default();
                assert!(!contains(&bytes, b"dTpw"), "{:?}", e.path());
            }
        }
    }
}

#[test]
fn native_sign_in() {
    sign_in("native");
}

#[test]
fn chromium_sign_in() {
    if chromium() {
        sign_in("cef");
    }
}

/// A helper program, stopped on drop.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `openssl s_server` with a certificate nobody signed.
fn tls_server(dir: &std::path::Path, host: &str) -> Option<(Server, u16)> {
    let run = |cmd: &mut Command| {
        cmd.current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    };
    let subject = format!("/CN={host}");
    let name = format!("subjectAltName=DNS:{host}");
    let mut made = run(Command::new("openssl").args([
        "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", "key.pem", "-out", "cert.pem",
        "-days", "2", "-subj", &subject, "-addext", &name,
    ]))
    .ok()?;
    assert!(made.wait().unwrap().success());
    std::fs::write(
        dir.join("page"),
        "HTTP/1.0 200 OK\r\n\r\n<title>got in</title>",
    )
    .unwrap();
    let port = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let accept = format!("127.0.0.1:{port}");
    let server = Server(
        run(Command::new("openssl").args([
            "s_server", "-quiet", "-HTTP", "-cert", "cert.pem", "-key", "key.pem", "-accept",
            &accept,
        ]))
        .unwrap(),
    );
    let end = Instant::now() + S10;
    while std::net::TcpStream::connect(&accept).is_err() {
        assert!(Instant::now() < end, "s_server did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    Some((server, port))
}

fn bad_certificate(engine: &'static str) {
    let home = temp_home(&format!("certificate-{engine}"));
    let Some((_server, port)) = tls_server(&home, "localhost") else {
        eprintln!("skipped: no openssl command");
        return;
    };
    let site = format!("https://localhost:{port}/page");
    let http = serve(vec![(
        "/",
        format!("<title>start</title><a href={site}>shop</a>"),
    )]);
    let mut b = Browser::open(engine, &home, &url(http), "start");
    b.click("shop");
    b.see("This connection is not safe");
    b.see("nobody this computer trusts");
    b.see(&format!("localhost:{port}"));
    let bar = b.t.screen.row_text(1);
    assert!(bar.contains("https://localhost"), "{bar}");
    assert!(!bar.contains('🔒'), "a lock for a page that failed: {bar}");
    assert!(!b.t.screen.row_text(0).contains("got in"));
    b.quit();
}

#[test]
fn native_bad_certificate() {
    bad_certificate("native");
}

#[test]
fn chromium_bad_certificate() {
    if chromium() {
        bad_certificate("cef");
    }
}

/// Hints reach links in frames of the same site, of another one, and in a
/// frame inside that.
fn hints_in_frames(engine: &'static str) {
    let link = |name: &str| {
        format!("<!doctype html><title>x</title><a href=# onclick=\"parent.postMessage('{name}','*');top.postMessage('{name}','*');return false\">{name} link</a>")
    };
    let inner = serve(vec![("/", link("deep"))]);
    let other = serve(vec![(
        "/",
        format!(
            "{}<br><iframe src='http://127.0.0.1:{inner}/' height=60 style='margin-left:40px'></iframe>",
            link("other")
        ),
    )]);
    let page = format!(
        "<!doctype html><title>start</title><a href=#here>page link</a>
         <p style='margin-left:150px'><iframe src=/same height=60></iframe>
         <p style='margin-left:100px'><iframe src='http://localhost:{other}/' height=160 width=400></iframe>
         <script>onmessage=e=>document.title='got '+e.data</script>"
    );
    let port = serve(vec![("/", page), ("/same", link("same"))]);
    let home = temp_home(&format!("frame-hints-{engine}"));
    let mut b = Browser::open(engine, &home, &url(port), "start");
    for (i, name) in ["same", "other", "deep"].iter().enumerate() {
        // (once all frames are there)
        let end = Instant::now() + S10;
        let mut labels = Vec::new();
        while labels.len() < 4 {
            assert!(Instant::now() < end, "hints ({engine}): {labels:?}");
            b.send("\x1b");
            b.t.pump(Duration::from_millis(200));
            b.send("f");
            b.t.pump(Duration::from_millis(500));
            labels = hint_labels(&b.t.screen);
        }
        b.send(&labels[i + 1].to_lowercase().to_string());
        b.title(&format!("got {name}"));
    }
    b.quit();
}

/// Hint labels from top to bottom (the only capital letters in the page).
fn hint_labels(s: &VirtualScreen) -> Vec<char> {
    let page = (2..s.rows - 1).map(|r| s.row_text(r));
    let text: String = page.collect();
    text.chars().filter(char::is_ascii_uppercase).collect()
}

#[test]
fn native_hints_in_frames() {
    hints_in_frames("native");
}

#[test]
fn chromium_hints_in_frames() {
    if chromium() {
        hints_in_frames("cef");
    }
}
