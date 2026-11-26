//! End-to-end tests: run the real `cellsurf` binary inside a pseudo
//! terminal, answer its capability probes like a Sixel terminal (xterm) or
//! a Kitty-graphics terminal would, inject keyboard/SGR-mouse bytes and
//! reconstruct the screen with cs-term's VirtualScreen (which decodes the
//! Sixel, iTerm2 and Kitty images it emits).
//!
//! The Chromium test needs the CEF runtime and network-free localhost; it
//! runs when CELLSURF_E2E_CEF=1 is set.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::fd::{FromRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use cs_term::decode::VirtualScreen;

const COLS: u16 = 100;
const ROWS: u16 = 30;
const CW: u16 = 10;
const CH: u16 = 20;

/// Which terminal the harness pretends to be when answering probes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Profile {
    /// xterm -ti vt340: Sixel with 256 color registers.
    Xterm,
    /// kitty: answers the Kitty graphics query, no Sixel.
    Kitty,
}

struct Term {
    master: std::fs::File,
    child: Child,
    screen: VirtualScreen,
    raw: Vec<u8>,
    answered: bool,
    profile: Profile,
}

impl Term {
    fn spawn(args: &[&str], home: &std::path::Path) -> Term {
        Term::spawn_as(Profile::Xterm, args, home, &[])
    }

    fn spawn_as(
        profile: Profile,
        args: &[&str],
        home: &std::path::Path,
        env: &[(&str, &str)],
    ) -> Term {
        let mut master: RawFd = -1;
        let mut slave: RawFd = -1;
        let ws = libc::winsize {
            ws_row: ROWS,
            ws_col: COLS,
            ws_xpixel: COLS * CW,
            ws_ypixel: ROWS * CH,
        };
        let r = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                &ws,
            )
        };
        assert_eq!(r, 0, "openpty failed");
        unsafe {
            let fl = libc::fcntl(master, libc::F_GETFL);
            libc::fcntl(master, libc::F_SETFL, fl | libc::O_NONBLOCK);
        }
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cellsurf"));
        cmd.args(args)
            .env("CELLSURF_HOME", home)
            .env(
                "TERM",
                if profile == Profile::Kitty {
                    "xterm-kitty"
                } else {
                    "xterm-256color"
                },
            )
            .env_remove("TERM_PROGRAM")
            .env_remove("TMUX")
            .env_remove("CELLSURF_KITTY_PLACEHOLDERS")
            .envs(env.iter().copied())
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .stdin(unsafe { Stdio::from_raw_fd(libc::dup(slave)) })
            .stdout(unsafe { Stdio::from_raw_fd(libc::dup(slave)) })
            .stderr(unsafe { Stdio::from_raw_fd(libc::dup(slave)) });
        unsafe {
            cmd.pre_exec(move || {
                libc::setsid();
                libc::ioctl(slave, libc::TIOCSCTTY as _, 0);
                Ok(())
            });
        }
        let child = cmd.spawn().expect("spawn cellsurf");
        unsafe { libc::close(slave) };
        Term {
            master: unsafe { std::fs::File::from_raw_fd(master) },
            child,
            screen: VirtualScreen::new(COLS as usize, ROWS as usize, CW as usize, CH as usize),
            raw: Vec::new(),
            answered: false,
            profile,
        }
    }

    fn send(&mut self, bytes: &[u8]) {
        self.master.write_all(bytes).unwrap();
    }

    /// Read output for up to `d`, answering probes, feeding the screen.
    fn pump(&mut self, d: Duration) {
        let end = Instant::now() + d;
        let mut buf = [0u8; 65536];
        while Instant::now() < end {
            match self.master.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let data = &buf[..n];
                    self.raw.extend_from_slice(data);
                    if !self.answered && self.raw.windows(3).any(|w| w == b"\x1b[c") {
                        self.answered = true;
                        match self.profile {
                            // Answer like a 256-color Sixel terminal with 10x20 cells
                            // and SGR-Pixels mouse support. DA1 goes last.
                            Profile::Xterm => self.send(b"\x1bP>|cellsurf-e2e\x1b\\\x1b[6;20;10t\x1b[?1;0;256S\x1b[?1016;2$y\x1b[?63;1;2;4;6;9c"),
                            // Like kitty: the graphics query is answered OK, no Sixel in DA1.
                            Profile::Kitty => {
                                assert!(self.raw.windows(8).any(|w| w == b"\x1b_Gi=31,"), "the Kitty query must be sent");
                                self.send(b"\x1bP>|kitty(0.36.1)\x1b\\\x1b_Gi=31;OK\x1b\\\x1b[6;20;10t\x1b[?1016;2$y\x1b[?62;22c")
                            }
                        }
                    }
                    self.screen.feed(data);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(_) => break,
            }
        }
    }

    /// Pump until `cond` holds (or panic after `timeout`).
    fn wait_for(&mut self, what: &str, timeout: Duration, cond: impl Fn(&VirtualScreen) -> bool) {
        let end = Instant::now() + timeout;
        while Instant::now() < end {
            self.pump(Duration::from_millis(100));
            if cond(&self.screen) {
                return;
            }
        }
        let rows: Vec<String> = (0..ROWS as usize)
            .map(|r| self.screen.row_text(r))
            .collect();
        let _ = std::fs::write(
            std::env::temp_dir().join("cellsurf-e2e-fail.png"),
            self.screen.to_png(),
        );
        let _ = std::fs::write(
            std::env::temp_dir().join("cellsurf-e2e-fail.raw"),
            &self.raw,
        );
        panic!(
            "timed out waiting for {what}; screen text:\n{}",
            rows.join("\n")
        );
    }

    /// SGR-Pixels mouse report (1-based pixel coordinates).
    fn mouse(&mut self, button: u32, x: u32, y: u32, press: bool) {
        let s = format!(
            "\x1b[<{button};{};{}{}",
            x + 1,
            y + 1,
            if press { 'M' } else { 'm' }
        );
        self.send(s.as_bytes());
    }

    fn click(&mut self, x: u32, y: u32) {
        self.mouse(35, x, y, true); // motion first (hover)
        self.pump(Duration::from_millis(100));
        self.mouse(0, x, y, true);
        self.mouse(0, x, y, false);
    }

    fn wait_exit(&mut self, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        while Instant::now() < end {
            self.pump(Duration::from_millis(50));
            if let Ok(Some(_)) = self.child.try_wait() {
                return true;
            }
        }
        false
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn temp_home(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("cellsurf-e2e-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn demo_mode_draws_sixel_and_follows_the_mouse() {
    let home = temp_home("demo");
    let mut t = Term::spawn(&["--demo"], &home);
    t.wait_for("demo title bar", Duration::from_secs(10), |s| {
        s.row_text(0).contains("cellsurf demo")
    });
    assert!(
        t.screen.row_text(0).contains("sixel"),
        "probe should select Sixel: {}",
        t.screen.row_text(0)
    );
    assert!(t.screen.row_text(0).contains("SGR-Pixels"));
    // the gradient was painted with Sixel graphics below the title row
    let p = t.screen.pixel(5, 30);
    assert_eq!(p[3], 255, "viewport pixels should be painted");
    // click at pixel (300, 200): the demo box turns green (2nd color)
    t.click(300, 200);
    // (the color is quantized/dithered by the Sixel encoder: check dominance)
    t.wait_for(
        "box recolored at the click position",
        Duration::from_secs(5),
        |s| {
            let p = s.pixel(300 - 37, 200 - 27);
            p[1] as i32 > p[0] as i32 + 80 && p[1] as i32 > p[2] as i32 + 80
        },
    );
    t.wait_for(
        "status line reports the press",
        Duration::from_secs(5),
        |s| s.row_text(ROWS as usize - 1).contains("(Left)"),
    );
    t.send(b"q");
    assert!(
        t.wait_exit(Duration::from_secs(5)),
        "demo did not exit on q"
    );
    let tail = String::from_utf8_lossy(&t.raw[t.raw.len().saturating_sub(400)..]).to_string();
    assert!(tail.contains("\x1b[?1049l"), "terminal was not restored");
    assert!(
        tail.contains("\x1b[?1006l"),
        "mouse reporting was not disabled"
    );
}

/// The demo under a Kitty-graphics terminal: the box must follow a click.
fn kitty_demo(env: &[(&str, &str)]) -> Term {
    let home = temp_home(if env.is_empty() {
        "kitty-demo"
    } else {
        "kitty-demo-ph"
    });
    let mut t = Term::spawn_as(Profile::Kitty, &["--demo"], &home, env);
    t.wait_for("demo title bar", Duration::from_secs(10), |s| {
        s.row_text(0).contains("cellsurf demo")
    });
    assert!(
        t.screen.row_text(0).contains("kitty"),
        "probe should select Kitty: {}",
        t.screen.row_text(0)
    );
    t.wait_for(
        "viewport painted with Kitty images",
        Duration::from_secs(5),
        |s| s.pixel(5, 30)[3] == 255,
    );
    t.click(300, 200);
    // Kitty sends exact 24-bit colors: the box's green border shows unchanged
    t.wait_for(
        "box recolored at the click position",
        Duration::from_secs(5),
        |s| s.pixel(300 - 37, 200 - 27) == [64, 200, 64, 255],
    );
    t.wait_for(
        "status line reports the press",
        Duration::from_secs(5),
        |s| s.row_text(ROWS as usize - 1).contains("(Left)"),
    );
    let start = t.raw.len();
    t.send(b"q");
    assert!(
        t.wait_exit(Duration::from_secs(5)),
        "demo did not exit on q"
    );
    let tail = &t.raw[start..];
    assert!(
        tail.windows(8).any(|w| w == b"\x1b[?1049l"),
        "terminal was not restored"
    );
    t.raw = tail.to_vec();
    t
}

#[test]
fn demo_mode_draws_kitty_and_follows_the_mouse() {
    let t = kitty_demo(&[]);
    let s = String::from_utf8_lossy(&t.raw);
    assert!(
        s.contains("\x1b_Ga=d,d=Z,z=-1073741825,q=2\x1b\\"),
        "Kitty tiles were not deleted on exit"
    );
    let (images, placements, _) = t.screen.kitty_counts();
    assert_eq!((images, placements), (0, 0), "images left behind");
}

#[test]
fn demo_mode_draws_kitty_unicode_placeholders() {
    let t = kitty_demo(&[("CELLSURF_KITTY_PLACEHOLDERS", "1")]);
    let s = String::from_utf8_lossy(&t.raw);
    assert!(
        s.contains("\x1b_Ga=d,d=I,i="),
        "virtual placements were not deleted on exit"
    );
    assert_eq!(t.screen.kitty_counts(), (0, 0, 0), "images left behind");
}

/// A tiny HTTP server for the CEF test pages.
fn serve(pages: Vec<(&'static str, String)>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let pages = pages.clone();
            std::thread::spawn(move || {
                let mut s = stream;
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let body = pages
                    .iter()
                    .find(|(p, _)| *p == path)
                    .map(|(_, b)| b.clone());
                let resp = match body {
                    Some(b) => format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len()),
                    None => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                };
                let _ = s.write_all(resp.as_bytes());
            });
        }
    });
    port
}

#[test]
fn chromium_engine_clicks_dialogs_and_navigation() {
    if std::env::var("CELLSURF_E2E_CEF").ok().as_deref() != Some("1") {
        eprintln!("skipped: set CELLSURF_E2E_CEF=1 to run the Chromium end-to-end test");
        return;
    }
    let page1 = r#"<!doctype html><title>e2e ready</title>
<body style="margin:0">
<button id=b style="position:absolute;left:0;top:0;width:400px;height:200px;font-size:30px"
 onclick="n=(window.n||0)+1;document.title='clicked '+n;if(n==2)alert('Hello e2e')">Click</button>
<a href="/two" style="position:absolute;left:0;top:250px;font-size:30px">go to page two</a>
</body>"#;
    let page2 = "<!doctype html><title>page two</title><h1>Two</h1>".to_string();
    let port = serve(vec![("/", page1.to_string()), ("/two", page2)]);
    let home = temp_home("cef");
    let url = format!("http://127.0.0.1:{port}/");
    let mut t = Term::spawn(
        &[
            "--headless",
            "--temp-profile",
            "--fps",
            "30",
            "--scale",
            "1",
            &url,
        ],
        &home,
    );
    let tab = |s: &VirtualScreen, want: &str| s.row_text(0).contains(want);
    t.wait_for(
        "page title in the tab strip",
        Duration::from_secs(30),
        |s| tab(s, "e2e ready"),
    );
    // The viewport starts at row 2 (40px); the button covers (0..400, 40..240).
    t.click(150, 120);
    t.wait_for("JS click handler ran", Duration::from_secs(10), |s| {
        tab(s, "clicked 1")
    });
    t.click(150, 120);
    t.wait_for("alert dialog overlay", Duration::from_secs(10), |s| {
        (0..ROWS as usize).any(|r| s.row_text(r).contains("Hello e2e"))
    });
    t.send(b"\r");
    t.wait_for("dialog dismissed", Duration::from_secs(10), |s| {
        !(0..ROWS as usize).any(|r| s.row_text(r).contains("Hello e2e"))
    });
    // Keyboard navigation: hint mode then follow the link to page two.
    t.send(b"f");
    t.wait_for("hint labels", Duration::from_secs(10), |s| {
        s.row_text(ROWS as usize - 1).contains("hint")
    });
    // two targets (button, link) get labels "a" and "s"; the link is second
    t.send(b"s");
    t.wait_for("navigated to page two", Duration::from_secs(15), |s| {
        tab(s, "page two")
    });
    // Back with H
    t.send(b"H");
    t.wait_for("back to page one", Duration::from_secs(15), |s| {
        tab(s, "e2e ready") || tab(s, "clicked")
    });
    t.send(b"q");
    assert!(
        t.wait_exit(Duration::from_secs(20)),
        "cellsurf did not exit"
    );
}

#[test]
fn native_engine_runs_page_javascript() {
    // the title is set by a module script, so the page only gets its
    // name if modules run
    let page = r#"<!doctype html><title>loading</title>
<script type=module>
const name = await Promise.resolve('js counter');
document.title = name;
</script>
<body style="margin:0;font:20px sans-serif">
<button id=b style="position:absolute;left:0;top:0;width:300px;height:100px;background:rgb(0,0,255);color:white;border:0">count</button>
<div id=out style="position:absolute;left:0;top:150px;width:300px;height:100px;background:rgb(255,0,0)"></div>
<script>
var n = 0;
document.getElementById('b').addEventListener('click', function () {
  n++;
  console.log('clicked ' + n);
  document.getElementById('out').style.background = 'rgb(0,255,0)';
  // the new title comes from the server, so it only appears if fetch works
  fetch('/label?n=' + n).then((r) => r.text()).then((label) => { document.title = label + ' ' + n; });
});
</script>"#;
    let port = serve(vec![
        ("/", page.to_string()),
        ("/label?n=1", "count".to_string()),
    ]);
    let home = temp_home("native-js");
    let url = format!("http://127.0.0.1:{port}/");
    let mut t = Term::spawn(
        &["--engine", "native", "--fps", "30", "--scale", "1", &url],
        &home,
    );
    let tab = |s: &VirtualScreen, want: &str| s.row_text(0).contains(want);
    t.wait_for("page title", Duration::from_secs(20), |s| {
        tab(s, "js counter")
    });
    let sc = CH as f32 / 18.0;
    let at = |x: f32, y: f32| ((x * sc) as u32, (40.0 + y * sc) as u32);
    let (ox, oy) = at(150.0, 200.0);
    t.wait_for("red box painted", Duration::from_secs(10), |s| {
        let p = s.pixel(ox as usize, oy as usize);
        p[0] > 200 && p[1] < 80 && p[2] < 80
    });
    // a terminal click becomes a DOM click event
    let (bx, by) = at(150.0, 50.0);
    t.click(bx, by);
    t.wait_for(
        "title set by the click listener",
        Duration::from_secs(10),
        |s| tab(s, "count 1"),
    );
    t.wait_for("box recoloured by script", Duration::from_secs(10), |s| {
        let p = s.pixel(ox as usize, oy as usize);
        p[1] > 200 && p[0] < 80 && p[2] < 80
    });
    // the JS console shows the page's console.log and evaluates in the page
    t.send(b"c");
    t.wait_for(
        "console.log in the console panel",
        Duration::from_secs(10),
        |s| (0..ROWS as usize).any(|r| s.row_text(r).contains("clicked 1")),
    );
    t.send(b"n * 10 + 7\r");
    t.wait_for("console result", Duration::from_secs(10), |s| {
        (0..ROWS as usize).any(|r| s.row_text(r).contains("17"))
    });
    t.send(b"\x1b");
    t.pump(Duration::from_millis(200));
    t.send(b"q");
    assert!(
        t.wait_exit(Duration::from_secs(10)),
        "cellsurf did not exit"
    );
}

/// Text that comes from a page (its title, a link under the pointer, its
/// console output, an alert) is shown by the shell as terminal text. None
/// of it may reach the terminal as an escape sequence: a page could
/// otherwise write the clipboard (OSC 52), repaint the screen or ask the
/// terminal questions.
#[test]
fn page_text_cannot_inject_terminal_sequences() {
    injection("native");
}

/// The same with Chromium supplying the titles, console messages and
/// dialogs (needs CEF: `CELLSURF_E2E_CEF=1`).
#[test]
fn page_text_cannot_inject_terminal_sequences_chromium() {
    if std::env::var("CELLSURF_E2E_CEF").ok().as_deref() != Some("1") {
        eprintln!("skipped: set CELLSURF_E2E_CEF=1 to run the Chromium end-to-end test");
        return;
    }
    injection("cef");
}

fn injection(engine: &str) {
    // "SU5KRUNU…" is base64 for INJECT1 … INJECT5: it must never follow
    // an OSC 52 introducer in what the terminal receives
    let page = r#"<!doctype html><title>&#27;]52;c;SU5KRUNUMQ==&#7;first title</title>
<body style="margin:0;font:20px sans-serif">
<a id=l href="/next&#27;]52;c;SU5KRUNUMg==&#7;" style="position:absolute;left:0;top:0;width:300px;height:100px;background:rgb(0,0,255);color:white">link</a>
<script>
console.log("log \x1b]52;c;SU5KRUNUMw==\x07 end-of-log");
console.log("c1 \u009d52;c;SU5KRUNUNA==\u009c \u009b2J end-of-c1");
setTimeout(function () { document.title = "\x1b]52;c;SU5KRUNUNQ==\x07second \u202etitle"; }, 400);
setTimeout(function () { alert("alert \x1b]52;c;SU5KRUNUNg==\x07\x1b[2J end-of-alert"); }, 1200);
</script>"#;
    let port = serve(vec![("/", page.to_string())]);
    let home = temp_home(&format!("inject-{engine}"));
    let url = format!("http://127.0.0.1:{port}/");
    let mut t = Term::spawn(
        &["--engine", engine, "--fps", "30", "--scale", "1", &url],
        &home,
    );
    let shows =
        |s: &VirtualScreen, want: &str| (0..ROWS as usize).any(|r| s.row_text(r).contains(want));
    t.wait_for("the first title", Duration::from_secs(20), |s| {
        s.row_text(0).contains("first title") || s.row_text(0).contains("second")
    });
    // hover the link: its address goes to the status line
    let sc = CH as f32 / 18.0;
    t.mouse(35, (150.0 * sc) as u32, (40.0 + 50.0 * sc) as u32, true);
    t.wait_for("the title set by script", Duration::from_secs(10), |s| {
        s.row_text(0).contains("second")
    });
    t.wait_for("the alert", Duration::from_secs(10), |s| {
        shows(s, "end-of-alert")
    });
    t.send(b"\r");
    t.pump(Duration::from_millis(300));
    // the console panel shows what the page logged
    t.send(b"c");
    t.wait_for("the console panel", Duration::from_secs(10), |s| {
        shows(s, "end-of-log") && shows(s, "end-of-c1")
    });
    t.send(b"\x1b");
    t.pump(Duration::from_millis(200));
    // a bookmark keeps the title; the list shows it again
    t.send(b"B");
    t.pump(Duration::from_millis(300));
    t.send(b"b");
    t.wait_for("the bookmark list", Duration::from_secs(10), |s| {
        (2..ROWS as usize).any(|r| s.row_text(r).contains("second"))
    });
    t.send(b"\x1b");
    t.pump(Duration::from_millis(200));
    t.send(b"q");
    assert!(
        t.wait_exit(Duration::from_secs(10)),
        "cellsurf did not exit"
    );
    let raw = &t.raw;
    let find = |needle: &[u8]| raw.windows(needle.len()).position(|w| w == needle);
    // which of the page's six clipboard sequences arrived intact?
    let routes = [
        ("the <title> element", "SU5KRUNUMQ=="),
        ("a link's address", "SU5KRUNUMg=="),
        ("console.log", "SU5KRUNUMw=="),
        ("console.log with C1 controls", "SU5KRUNUNA=="),
        ("document.title", "SU5KRUNUNQ=="),
        ("alert()", "SU5KRUNUNg=="),
    ];
    let arrived: Vec<&str> = routes
        .iter()
        .filter(|(_, marker)| {
            find(format!("\x1b]52;c;{marker}").as_bytes()).is_some()
                || find(format!("\u{9d}52;c;{marker}").as_bytes()).is_some()
        })
        .map(|(route, _)| *route)
        .collect();
    assert!(
        arrived.is_empty() && find(b"\x1b]52;").is_none(),
        "clipboard (OSC 52) sequences from the page reached the terminal through: {arrived:?}"
    );
    assert!(
        find(b"SU5KRUNU").is_some(),
        "the page's text was shown at all"
    );
    // what was stored for later (bookmarks, history) is clean as well
    let mut stored = 0;
    for name in ["bookmarks", "history"] {
        // the harness sets CELLSURF_HOME, so the files sit right in `home`
        let Ok(bytes) = std::fs::read(home.join(name)) else {
            continue;
        };
        stored += 1;
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("second"), "{name} holds the page: {text:?}");
        assert!(
            !text
                .chars()
                .any(|c| (c.is_control() && c != '\n' && c != '\t') || c == '\u{202e}'),
            "{name} holds control characters: {text:?}"
        );
    }
    assert_eq!(stored, 2, "bookmarks and history were written");
    for (name, bytes) in [
        ("C1 CSI", &b"\xc2\x9b"[..]),
        ("C1 OSC", &b"\xc2\x9d"[..]),
        ("C1 ST", &b"\xc2\x9c"[..]),
        ("BEL", &b"\x07"[..]),
        ("right-to-left override", "\u{202e}".as_bytes()),
    ] {
        assert!(
            find(bytes).is_none(),
            "{name} from the page reached the terminal"
        );
    }
}

#[test]
fn native_engine_renders_hovers_types_and_navigates() {
    let page1 = r#"<!doctype html><title>native e2e</title>
<body style="margin:0;font:20px sans-serif">
<div style="position:absolute;left:0;top:0;width:300px;height:100px;background:rgb(255,0,0)"></div>
<a href="/two" style="position:absolute;left:0;top:150px">go to page two</a>
<form action="/search" style="position:absolute;left:0;top:250px"><input name=q style="width:300px;font-size:20px"></form>
</body>"#;
    let two = "<!doctype html><title>page two</title><h1>Two</h1>".to_string();
    let searched = "<!doctype html><title>searched abc</title><p>results".to_string();
    let port = serve(vec![
        ("/", page1.to_string()),
        ("/two", two),
        ("/search?q=abc", searched),
    ]);
    let home = temp_home("native");
    let url = format!("http://127.0.0.1:{port}/");
    let mut t = Term::spawn(
        &["--engine", "native", "--fps", "30", "--scale", "1", &url],
        &home,
    );
    let tab = |s: &VirtualScreen, want: &str| s.row_text(0).contains(want);
    t.wait_for(
        "page title in the tab strip",
        Duration::from_secs(20),
        |s| tab(s, "native e2e"),
    );
    // The shell renders at cell_h/18 device px per CSS px; the viewport
    // starts at row 2 (40px). Map CSS px to screen pixels:
    let sc = CH as f32 / 18.0;
    let at = |x: f32, y: f32| ((x * sc) as u32, (40.0 + y * sc) as u32);
    // the red box was drawn with Sixel graphics
    t.wait_for("red box painted", Duration::from_secs(10), |s| {
        let p = s.pixel(150, 90);
        p[0] > 200 && p[1] < 80 && p[2] < 80
    });
    // hovering the link shows its URL in the status line
    let (lx, ly) = at(50.0, 162.0);
    t.mouse(35, lx, ly, true);
    t.wait_for(
        "link URL in the status line",
        Duration::from_secs(10),
        |s| s.row_text(ROWS as usize - 1).contains("/two"),
    );
    // click the text field (enters INSERT mode), type, submit with Enter
    let (ix, iy) = at(100.0, 265.0);
    t.click(ix, iy);
    t.wait_for("insert mode", Duration::from_secs(10), |s| {
        s.row_text(ROWS as usize - 1).contains("INSERT")
    });
    t.send(b"abc");
    t.pump(Duration::from_millis(300));
    t.send(b"\r");
    t.wait_for("form submitted (GET)", Duration::from_secs(15), |s| {
        tab(s, "searched abc")
    });
    // back, then follow the link through hint mode
    t.send(b"\x1b");
    t.pump(Duration::from_millis(200));
    t.send(b"H");
    t.wait_for("back on page one", Duration::from_secs(15), |s| {
        tab(s, "native e2e")
    });
    t.send(b"f");
    t.wait_for("hint labels", Duration::from_secs(10), |s| {
        s.row_text(ROWS as usize - 1).contains("hint")
    });
    t.send(b"a");
    t.wait_for("navigated to page two", Duration::from_secs(15), |s| {
        tab(s, "page two")
    });
    t.send(b"q");
    assert!(
        t.wait_exit(Duration::from_secs(10)),
        "cellsurf did not exit"
    );
}

#[test]
fn native_engine_menus_cover_kitty_tiles() {
    let page = r#"<!doctype html><title>kitty page</title>
<body style="margin:0;background:rgb(200,0,0)"><p style="color:white">red page</p></body>"#;
    let port = serve(vec![("/", page.to_string())]);
    let home = temp_home("native-kitty");
    let url = format!("http://127.0.0.1:{port}/");
    let mut t = Term::spawn_as(
        Profile::Kitty,
        &["--engine", "native", "--fps", "30", "--scale", "1", &url],
        &home,
        &[],
    );
    t.wait_for(
        "page title in the tab strip",
        Duration::from_secs(20),
        |s| s.row_text(0).contains("kitty page"),
    );
    let red = |p: [u8; 4]| p == [200, 0, 0, 255];
    // the viewport starts at row 2 (40 px); pick a point well inside the page
    t.wait_for(
        "page painted with Kitty images",
        Duration::from_secs(10),
        |s| red(s.pixel(250, 200)),
    );
    // right-click: the shell's context menu (text with a background) must
    // cover the page image under it
    t.mouse(2, 200, 160, true);
    t.mouse(2, 200, 160, false);
    t.wait_for("context menu over the page", Duration::from_secs(10), |s| {
        (2..ROWS as usize).any(|r| s.row_text(r).contains("Reload"))
    });
    let row = (2..ROWS as usize)
        .find(|&r| t.screen.row_text(r).contains("Reload"))
        .unwrap();
    let col = t.screen.row_text(row).find("Reload").unwrap();
    let (mx, my) = (col * CW as usize + 5, row * CH as usize + 10);
    assert!(
        !red(t.screen.pixel(mx, my)),
        "the menu must hide the page image"
    );
    // Escape closes it: the page shows again
    t.send(b"\x1b");
    t.wait_for(
        "page visible again after closing the menu",
        Duration::from_secs(10),
        |s| red(s.pixel(mx, my)) && !s.row_text(row).contains("Reload"),
    );
    t.send(b"q");
    assert!(
        t.wait_exit(Duration::from_secs(10)),
        "cellsurf did not exit"
    );
}

/// Chromium in dump mode prints nothing over the user's terminal, and starts
/// no traffic of its own beyond the two requests it cannot be talked out of
/// (README, "Chromium engine"): no network-time checks, no downloads, no
/// DNS-over-HTTPS probing (needs CEF: `CELLSURF_E2E_CEF=1`).
#[test]
fn chromium_is_quiet_and_keeps_to_itself() {
    if std::env::var("CELLSURF_E2E_CEF").ok().as_deref() != Some("1") {
        eprintln!("skipped: set CELLSURF_E2E_CEF=1 to run the Chromium end-to-end test");
        return;
    }
    // a proxy that records each request's target and refuses it
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = proxy.local_addr().unwrap().port();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for conn in proxy.incoming() {
            let Ok(mut conn) = conn else { continue };
            let mut head = Vec::new();
            let mut b = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") && head.len() < 65536 {
                match conn.read(&mut b) {
                    Ok(1) => head.push(b[0]),
                    _ => break,
                }
            }
            let line = String::from_utf8_lossy(&head);
            let target = line.split_whitespace().nth(1).unwrap_or("").to_string();
            log.lock().unwrap().push(target);
            let _ = conn.write_all(
                b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    });
    let home = temp_home("cef-quiet");
    let page = home.join("page.html");
    std::fs::write(&page, "<!doctype html><title>quiet</title><p>hello</p>").unwrap();
    let png = home.join("out.png");
    let proxy_url = format!("http://127.0.0.1:{port}");
    let out = Command::new(env!("CARGO_BIN_EXE_cellsurf"))
        .args([
            "--engine",
            "cef",
            "--wait",
            "3000",
            "--size",
            "400x300",
            "--dump-png",
        ])
        .arg(&png)
        .arg(format!("file://{}", page.display()))
        .env("CELLSURF_HOME", home.join(".cellsurf"))
        .env("HOME", &home)
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .envs(
            ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"]
                .map(|k| (k, proxy_url.as_str())),
        )
        .env("NO_PROXY", "localhost,127.0.0.1")
        .env("no_proxy", "localhost,127.0.0.1")
        .output()
        .expect("run cellsurf");
    assert!(out.status.success(), "exit status {:?}", out.status);
    assert!(
        std::fs::metadata(&png)
            .map(|m| m.len() > 0)
            .unwrap_or(false),
        "no image"
    );
    assert!(
        out.stdout.is_empty() && out.stderr.is_empty(),
        "Chromium wrote to the terminal:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // what Chromium could not be stopped from doing is documented; anything
    // else is new background traffic
    let known = |t: &str| {
        let host = t
            .trim_start_matches("http://")
            .split(['/', ':'])
            .next()
            .unwrap_or("");
        host == "update.googleapis.com" || host == "www.google.com"
    };
    let seen = seen.lock().unwrap().clone();
    let unexpected: Vec<&String> = seen.iter().filter(|t| !known(t)).collect();
    assert!(
        unexpected.is_empty(),
        "background requests: {unexpected:?} (all: {seen:?})"
    );
    // the DNS-over-HTTPS probes go around the proxy, so check the setting
    let state = std::fs::read_to_string(home.join(".cellsurf/cef-profile/Local State"))
        .unwrap_or_default()
        .replace([' ', '\n'], "");
    assert!(
        state.contains(r#""dns_over_https":{"mode":"off"}"#),
        "DNS-over-HTTPS is not off in Local State"
    );
}

/// Matrix gap G8: with `--temp-profile` a native page's localStorage stays
/// in memory; without it, it is written under the profile.
#[test]
fn temp_profile_keeps_native_storage_off_the_disk() {
    let page = "<!doctype html><script>localStorage.setItem('k', 'v')</script>";
    let port = serve(vec![("/", page.to_string())]);
    let url = format!("http://127.0.0.1:{port}/");
    let home = temp_home("temp-profile");
    let storage = home.join(".cellsurf/native-storage");
    let run = |temp: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cellsurf"));
        cmd.args(["--engine", "native", "--size", "200x100", "--dump-png"])
            .arg(home.join("out.png"));
        if temp {
            cmd.arg("--temp-profile");
        }
        let out = cmd
            .arg(&url)
            .env("CELLSURF_HOME", home.join(".cellsurf"))
            .env("HOME", &home)
            .output()
            .expect("run cellsurf");
        assert!(
            out.status.success(),
            "exit status {:?}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(true);
    assert!(!storage.exists(), "--temp-profile wrote {storage:?}");
    run(false);
    let file = storage.join(format!("http%3A%2F%2F127.0.0.1%3A{port}.tsv"));
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    assert!(text.contains("k\tv"), "{file:?}: {text:?}");
    let _ = std::fs::remove_dir_all(&home);
}
