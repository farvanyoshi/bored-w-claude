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
use std::sync::{Arc, Mutex};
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
    /// No graphics, no name, no cell size, mouse reports in cells.
    Plain,
    /// xterm over a slow connection: silent until the test calls
    /// [`Term::answer`].
    Slow,
}

#[path = "e2e/dialogs.rs"]
mod dialogs;
#[path = "e2e/files.rs"]
mod files;
#[path = "e2e/keys.rs"]
mod keys;
#[path = "e2e/media.rs"]
mod media;
#[path = "e2e/print.rs"]
mod print;
#[path = "e2e/reader.rs"]
mod reader;
#[path = "e2e/sessions.rs"]
mod sessions;
#[path = "e2e/watch.rs"]
mod watch;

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
        // openpty isn't thread-safe on macOS
        static OPENING: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let opening = OPENING.lock().unwrap_or_else(|e| e.into_inner());
        let mut master: RawFd = -1;
        let mut slave: RawFd = -1;
        let mut ws = libc::winsize {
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
                std::ptr::null_mut(),
                &raw mut ws,
            )
        };
        assert_eq!(r, 0, "openpty failed");
        unsafe {
            let fl = libc::fcntl(master, libc::F_GETFL);
            libc::fcntl(master, libc::F_SETFL, fl | libc::O_NONBLOCK);
        }
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cellsurf"));
        if is_root() && !args.contains(&"native") {
            cmd.arg("--no-sandbox"); // Chromium can't make one as root
        }
        // (SSH_TTY below would turn it on; a later --low-data wins)
        cmd.arg("--no-low-data")
            .args(args)
            // no downloads of block lists in tests
            .env("CELLSURF_BLOCK_LISTS", "")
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
            .env_remove("COLORTERM")
            .env_remove("CELLSURF_KITTY_PLACEHOLDERS")
            .env_remove("SSH_CONNECTION")
            // the clipboard to use is the terminal's, not this computer's
            .env("SSH_TTY", "/dev/pts/e2e")
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .envs(env.iter().copied())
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
        drop(opening);
        Term {
            master: unsafe { std::fs::File::from_raw_fd(master) },
            child,
            screen: VirtualScreen::new(COLS as usize, ROWS as usize, CW as usize, CH as usize),
            raw: Vec::new(),
            answered: false,
            profile,
        }
    }

    /// Answer the capability probe.
    fn answer(&mut self) {
        match self.profile {
            // Answer like a 256-color Sixel terminal with 10x20 cells
            // and SGR-Pixels mouse support. DA1 goes last.
            Profile::Xterm | Profile::Slow => self.send(b"\x1bP>|XTerm(390)\x1b\\\x1b[6;20;10t\x1b[?1;0;256S\x1b[?1016;2$y\x1b[?63;1;2;4;6;9c"),
            // Like kitty: the graphics query is answered OK, no Sixel in DA1.
            Profile::Kitty => {
                assert!(self.raw.windows(8).any(|w| w == b"\x1b_Gi=31,"), "the Kitty query must be sent");
                self.send(b"\x1bP>|kitty(0.36.1)\x1b\\\x1b_Gi=31;OK\x1b\\\x1b[6;20;10t\x1b[?1016;2$y\x1b[?62;22c")
            }
            Profile::Plain => self.send(b"\x1b[?62;22c"),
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
                    if !self.answered
                        && self.profile != Profile::Slow
                        && self.raw.windows(3).any(|w| w == b"\x1b[c")
                    {
                        self.answered = true;
                        self.answer();
                    } else if self.profile != Profile::Slow
                        && self.raw.ends_with(b"\x1b[?1049l\x1b[c")
                    {
                        self.send(b"\x1b[?62c"); // on exit
                    }
                    self.screen.feed(data);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    // a Mac's pty holds a few KB: a long wait starves a big picture
                    std::thread::sleep(Duration::from_millis(1))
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
        let rows: Vec<String> = (0..self.screen.rows)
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

    /// Pump until `check` passes; after `timeout`, panic with its last
    /// complaint.
    fn wait_ok(
        &mut self,
        what: &str,
        timeout: Duration,
        check: impl Fn(&VirtualScreen) -> Result<(), String>,
    ) {
        let end = Instant::now() + timeout;
        let mut last = String::new();
        while Instant::now() < end {
            self.pump(Duration::from_millis(100));
            match check(&self.screen) {
                Ok(()) => return,
                Err(e) => last = e,
            }
        }
        self.wait_for(&format!("{what}: {last}"), Duration::ZERO, |_| false);
    }

    /// The user resized the window: the pty gets the new size (which
    /// signals its foreground process group; SIGWINCH also goes to the
    /// child directly), and the model terminal keeps what still fits.
    fn resize(&mut self, cols: u16, rows: u16) {
        let ws = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: cols * CW,
            ws_ypixel: rows * CH,
        };
        let fd = std::os::fd::AsRawFd::as_raw_fd(&self.master);
        assert_eq!(unsafe { libc::ioctl(fd, libc::TIOCSWINSZ as _, &ws) }, 0);
        unsafe { libc::kill(self.child.id() as i32, libc::SIGWINCH) };
        self.screen.resize(cols as usize, rows as usize);
    }

    /// SGR mouse report (1-based) for the pixel (`x`, `y`): in pixels, or
    /// in cells from a terminal without SGR-Pixels.
    fn mouse(&mut self, button: u32, x: u32, y: u32, press: bool) {
        let (x, y) = match self.profile {
            Profile::Plain => (x / CW as u32, y / CH as u32),
            _ => (x, y),
        };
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
        // on macOS a process doesn't end before its output has been read
        self.wait_exit(Duration::from_secs(5));
    }
}

fn is_root() -> bool {
    unsafe { libc::geteuid() == 0 }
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
    serve_on(listener, pages);
    port
}

fn serve_on(listener: TcpListener, pages: Vec<(&'static str, String)>) {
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
                // "/secret" wants the user "u" with the password "p"
                let denied = path == "/secret" && !req.contains("Basic dTpw\r\n");
                let resp = match body {
                    Some(to) if to.starts_with("Location: ") => format!("HTTP/1.1 302 Found\r\n{to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
                    _ if denied => "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"vault\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                    Some(b) => format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len()),
                    None => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                };
                let _ = s.write_all(resp.as_bytes());
            });
        }
    });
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

/// The processes that run pages are confined: a namespace of their own and
/// a system call filter (needs CEF: `CELLSURF_E2E_CEF=1`, and an ordinary
/// user, as Chromium has no sandbox for root).
#[test]
#[cfg(target_os = "linux")]
fn chromium_pages_run_in_a_sandbox() {
    if std::env::var("CELLSURF_E2E_CEF").ok().as_deref() != Some("1") || is_root() {
        eprintln!("skipped: needs CELLSURF_E2E_CEF=1 and a user other than root");
        return;
    }
    let port = serve(vec![("/", "<!doctype html><title>confined</title>".into())]);
    let home = temp_home("cef-sandbox");
    let url = format!("http://127.0.0.1:{port}/");
    let mut t = Term::spawn(
        &["--engine", "cef", "--headless", "--temp-profile", &url],
        &home,
    );
    t.wait_for("the page", Duration::from_secs(30), |s| {
        s.row_text(0).contains("confined")
    });
    let us = t.child.id().to_string();
    let field = |status: &str, name: &str| -> Vec<String> {
        let line = status.lines().find_map(|l| l.strip_prefix(name));
        let words = line.unwrap_or("").split_whitespace();
        words.map(String::from).collect()
    };
    // ours, not another test's
    let is_ours = |mut pid: String| {
        while pid != us && pid != "0" && !pid.is_empty() {
            let status = std::fs::read_to_string(format!("/proc/{pid}/status"));
            pid = field(&status.unwrap_or_default(), "PPid:").concat();
        }
        pid == us
    };
    let mut renderers = 0;
    for p in std::fs::read_dir("/proc").unwrap().flatten() {
        let read = |f: &str| std::fs::read_to_string(p.path().join(f)).unwrap_or_default();
        let cmdline = read("cmdline");
        if !cmdline.contains("--type=") {
            continue;
        }
        if !is_ours(p.file_name().into_string().unwrap()) {
            continue;
        }
        assert!(!cmdline.contains("--no-sandbox"), "{cmdline}");
        // renderers are forked from the "zygote", which lives in a process
        // namespace of its own, each into one more
        let status = read("status");
        if field(&status, "NSpid:").len() > 2 {
            renderers += 1;
            assert_eq!(field(&status, "Seccomp:"), ["2"], "a filter: {status}");
        }
    }
    assert!(renderers > 0, "no confined renderer found");

    // The one that draws for all pages has no namespaces, only the filter.
    // It is a child of the first zygote, and sets the filter as it starts.
    let parent_is_zygote = |status: &str| {
        let parent = field(status, "PPid:").concat();
        let parent = std::fs::read_to_string(format!("/proc/{parent}/cmdline"));
        parent.unwrap_or_default().contains("--type=zygote")
    };
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        let mut filters = Vec::new();
        for p in std::fs::read_dir("/proc").unwrap().flatten() {
            let status = std::fs::read_to_string(p.path().join("status")).unwrap_or_default();
            let pid = p.file_name().into_string().unwrap();
            if field(&status, "NSpid:").len() == 1 && parent_is_zygote(&status) && is_ours(pid) {
                filters.extend(field(&status, "Seccomp:"));
            }
        }
        if !filters.is_empty() && filters.iter().all(|f| f == "2") {
            break;
        }
        assert!(
            Instant::now() < until,
            "the process that draws isn't confined: {filters:?}"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = std::fs::remove_dir_all(&home);
}

/// WebGL in the Chromium engine is off unless `--webgl` asks for it, and
/// then what draws it is in the sandbox that cellsurf makes for it (needs CEF,
/// like the test above).
#[test]
#[cfg(target_os = "linux")]
fn chromium_draws_webgl_only_when_asked_and_confined() {
    if std::env::var("CELLSURF_E2E_CEF").ok().as_deref() != Some("1") || is_root() {
        eprintln!("skipped: needs CELLSURF_E2E_CEF=1 and a user other than root");
        return;
    }
    // the title says what a green triangle reads back as
    let page = "<!doctype html><title>wait</title><canvas></canvas><script>
        const g = document.querySelector('canvas').getContext('webgl2');
        if (!g) document.title = 'gl none';
        else {
            const program = g.createProgram();
            for (const [kind, source] of [
                [g.VERTEX_SHADER, 'attribute vec2 a; void main() { gl_Position = vec4(a, 0., 1.); }'],
                [g.FRAGMENT_SHADER, 'void main() { gl_FragColor = vec4(0., 1., 0., 1.); }'],
            ]) {
                const shader = g.createShader(kind);
                g.shaderSource(shader, source);
                g.compileShader(shader);
                g.attachShader(program, shader);
            }
            g.linkProgram(program);
            g.useProgram(program);
            g.bindBuffer(g.ARRAY_BUFFER, g.createBuffer());
            g.bufferData(g.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), g.STATIC_DRAW);
            g.enableVertexAttribArray(0);
            g.vertexAttribPointer(0, 2, g.FLOAT, false, 0, 0);
            g.drawArrays(g.TRIANGLES, 0, 3);
            const pixel = new Uint8Array(4);
            g.readPixels(1, 1, 1, 1, g.RGBA, g.UNSIGNED_BYTE, pixel);
            document.title = 'gl ' + pixel.join(',');
        }
        </script>";
    let port = serve(vec![("/", page.into())]);
    let url = format!("http://127.0.0.1:{port}/");
    let shows = |flags: &[&str], env: &[(&str, &str)], title: &str| {
        let home = temp_home("cef-webgl");
        let mut args = vec!["--engine", "cef", "--temp-profile"];
        args.extend(flags);
        args.push(&url);
        let mut t = Term::spawn_as(Profile::Xterm, &args, &home, env);
        t.wait_for(title, Duration::from_secs(30), |s| {
            s.row_text(0).contains(title)
        });
        (t, home)
    };
    let (t, home) = shows(&["--headless"], &[], "gl none");
    drop(t);
    let _ = std::fs::remove_dir_all(&home);
    // (also for a user with a display, which the confined process can't reach:
    // no X server listens at this one)
    let (t, home) = shows(&["--webgl"], &[("DISPLAY", ":1987")], "gl 0,255,0,255");

    // What draws is forked from the zygote that Chromium doesn't confine, and
    // keeps its command line. Each of the two has to have a filter.
    let us = t.child.id().to_string();
    let parent = |pid: &str| -> String {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
        let line = status.lines().find_map(|l| l.strip_prefix("PPid:"));
        line.unwrap_or("0").trim().to_string()
    };
    let is_ours = |mut pid: String| {
        while pid != us && pid != "0" {
            pid = parent(&pid);
        }
        pid == us
    };
    let unsandboxed = |pid: &str| {
        let cmdline = std::fs::read_to_string(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        cmdline.contains("--no-zygote-sandbox")
    };
    let mut draws = 0;
    for p in std::fs::read_dir("/proc").unwrap().flatten() {
        let pid = p.file_name().into_string().unwrap();
        if !unsandboxed(&pid) || !is_ours(pid.clone()) {
            continue;
        }
        let status = std::fs::read_to_string(p.path().join("status")).unwrap_or_default();
        let filtered = status
            .lines()
            .any(|l| l.split_whitespace().eq(["Seccomp:", "2"]));
        assert!(filtered, "a filter: {status}");
        draws += usize::from(unsandboxed(&parent(&pid)));
    }
    assert!(draws > 0, "no process that draws found");
    drop(t);
    let _ = std::fs::remove_dir_all(&home);
}

#[cfg(target_os = "macos")]
extern "C" {
    // (of libSystem, and what Chromium itself asks)
    fn sandbox_check(pid: i32, operation: *const std::ffi::c_char, kind: i32, ...) -> i32;
}

/// macOS says whether a process is confined.
#[cfg(target_os = "macos")]
fn is_confined(pid: i32) -> bool {
    // SAFETY: no operation, so there are no further arguments.
    unsafe { sandbox_check(pid, std::ptr::null(), 0) == 1 }
}

/// The same on macOS.
#[test]
#[cfg(target_os = "macos")]
fn chromium_pages_run_in_a_sandbox() {
    if std::env::var("CELLSURF_E2E_CEF").ok().as_deref() != Some("1") {
        eprintln!("skipped: needs CELLSURF_E2E_CEF=1");
        return;
    }
    let port = serve(vec![("/", "<!doctype html><title>confined</title>".into())]);
    let home = temp_home("cef-sandbox");
    let url = format!("http://127.0.0.1:{port}/");
    let mut t = Term::spawn(
        &["--engine", "cef", "--headless", "--temp-profile", &url],
        &home,
    );
    t.wait_for("the page", Duration::from_secs(30), |s| {
        s.row_text(0).contains("confined")
    });
    let ps = std::process::Command::new("ps")
        .args(["-axo", "pid=,ppid=,command="])
        .output()
        .unwrap();
    let mut renderers = 0;
    for line in String::from_utf8_lossy(&ps.stdout).lines() {
        let mut words = line.split_whitespace();
        let mut id = || words.next().and_then(|w| w.parse::<i32>().ok());
        let (Some(pid), Some(parent)) = (id(), id()) else {
            continue;
        };
        if parent != t.child.id() as i32 || !line.contains("--type=") {
            continue;
        }
        assert!(!line.contains("--no-sandbox"), "{line}");
        if line.contains("--type=renderer") {
            renderers += 1;
            assert!(is_confined(pid), "{line}");
        }
    }
    assert!(renderers > 0, "no renderer found");
    let _ = std::fs::remove_dir_all(&home);
}

/// cellsurf gives up writing outside its directories as it starts
/// (cs-remote's src/jail.rs has the test of what that means).
#[test]
#[cfg(target_os = "linux")]
fn it_confines_itself() {
    let home = temp_home("confined");
    for (args, want) in [(&[][..], "1"), (&["--no-sandbox"], "0")] {
        let args = [args, &["--engine", "native", "--headless", "about:blank"]].concat();
        let mut t = Term::spawn(&args, &home);
        t.wait_for("the window", Duration::from_secs(10), |s| {
            s.row_text(0).contains("about:blank")
        });
        let status = std::fs::read_to_string(format!("/proc/{}/status", t.child.id())).unwrap();
        let got = status.lines().find_map(|l| l.strip_prefix("NoNewPrivs:"));
        assert_eq!(got.map(str::trim), Some(want), "{args:?}");
    }
    let _ = std::fs::remove_dir_all(&home);
}

/// The process that runs the native engine for the cellsurf in `t`.
#[cfg(target_os = "linux")]
fn page_process(t: &Term) -> u32 {
    let of = format!("/proc/{0}/task/{0}/children", t.child.id());
    let children = std::fs::read_to_string(of).unwrap();
    children
        .split_whitespace()
        .map(|p| p.parse().unwrap())
        .find(|p: &u32| {
            let line = std::fs::read(format!("/proc/{p}/cmdline")).unwrap_or_default();
            contains(&line, b"--page-process")
        })
        .expect("a page process")
}

#[cfg(target_os = "macos")]
fn page_process(t: &Term) -> u32 {
    let ps = std::process::Command::new("ps")
        .args(["-axo", "pid=,ppid=,command="])
        .output()
        .unwrap();
    let us = t.child.id().to_string();
    String::from_utf8_lossy(&ps.stdout)
        .lines()
        .filter(|l| l.contains("--page-process"))
        .map(|l| l.split_whitespace().collect::<Vec<_>>())
        .find(|words| words[1] == us)
        .map(|words| words[0].parse().unwrap())
        .expect("a page process")
}

/// The page process `pid` is locked up, not of the terminal's session, and
/// holds no file of the user's.
#[cfg(target_os = "linux")]
fn assert_locked(pid: u32, _: &std::path::Path) {
    let read = |f: &str| std::fs::read_to_string(format!("/proc/{pid}/{f}")).unwrap();
    let status = read("status");
    for want in ["NoNewPrivs:\t1", "Seccomp:\t2"] {
        assert!(status.contains(want), "{want}: {status}");
    }
    let stat = read("stat");
    let after = stat.rsplit(')').next().unwrap();
    let session = after.split_whitespace().nth(3).unwrap();
    assert_eq!(session, pid.to_string());
    for fd in std::fs::read_dir(format!("/proc/{pid}/fd"))
        .unwrap()
        .flatten()
    {
        let to = std::fs::read_link(fd.path()).unwrap_or_default();
        let to = to.display().to_string();
        let fine = to.starts_with("socket:") || to.ends_with("/cellsurf.log");
        assert!(fine, "{to}");
    }
}

#[cfg(target_os = "macos")]
fn assert_locked(pid: u32, home: &std::path::Path) {
    let id = pid as i32;
    assert!(is_confined(id));
    for what in [
        "network-outbound",
        "process-fork",
        "process-exec*",
        "mach-lookup",
    ] {
        let name = std::ffi::CString::new(what).unwrap();
        // SAFETY: the name of an operation, and no filter.
        assert_eq!(unsafe { sandbox_check(id, name.as_ptr(), 0) }, 1, "{what}");
    }
    const PATH: i32 = 1; // `SANDBOX_FILTER_PATH`
    let secret = home.canonicalize().unwrap().join("secret.txt");
    std::fs::write(&secret, "secret").unwrap();
    let path = std::ffi::CString::new(secret.to_str().unwrap()).unwrap();
    for what in [c"file-read-data", c"file-write-data"] {
        // SAFETY: an operation, and the path that this filter asks for.
        let refused = unsafe { sandbox_check(id, what.as_ptr(), PATH, path.as_ptr()) };
        assert_eq!(refused, 1, "{what:?}");
        // SAFETY: the same for this test's own process, which may.
        let own = std::process::id() as i32;
        let refused = unsafe { sandbox_check(own, what.as_ptr(), PATH, path.as_ptr()) };
        assert_eq!(refused, 0, "{what:?}");
    }
    let open = std::process::Command::new("lsof")
        .args(["-a", "-p", &pid.to_string(), "-d", "0-999", "-Fn"])
        .output()
        .unwrap();
    let open = String::from_utf8_lossy(&open.stdout).into_owned();
    let files: Vec<&str> = open.lines().filter(|l| l.starts_with("n/")).collect();
    let log = |l: &&str| l.ends_with("/cellsurf.log");
    assert!(open.contains("\nn") && files.iter().all(log), "{open}");
}

/// The native engine's pages run in a process of their own, which is locked
/// up (cs-remote's src/jail.rs and jail_mac.rs have the tests of what that
/// means). If it dies, the browser stays, and the pages come back when asked
/// for.
#[test]
fn native_pages_run_in_a_locked_process() {
    let page = "<!doctype html><title>alive</title><h1>Hello</h1>";
    let port = serve(vec![("/", page.into())]);
    let url = format!("http://127.0.0.1:{port}/");
    let home = temp_home("page-process");
    let mut t = Term::spawn(&["--engine", "native", &url], &home);
    let limit = Duration::from_secs(20);
    t.wait_for("the page", limit, |s| s.row_text(0).contains("alive"));
    let pid = page_process(&t);
    assert_locked(pid, &home);

    // SAFETY: no pointers.
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    t.wait_for("word of the crash", limit, |s| {
        status_shows(s, "page crashed")
    });
    t.send(b"r");
    t.wait_for("the page again", limit, |s| {
        !status_shows(s, "page crashed")
    });
    assert_ne!(page_process(&t), pid);
    t.wait_for("its title", limit, |s| s.row_text(0).contains("alive"));
    t.send(b"q");
    assert!(t.wait_exit(limit));
    let _ = std::fs::remove_dir_all(&home);
}

/// A page can't have the desktop start a program for a link it doesn't know
/// (needs CEF: `CELLSURF_E2E_CEF=1`).
#[test]
fn chromium_starts_no_programs() {
    if std::env::var("CELLSURF_E2E_CEF").ok().as_deref() != Some("1") {
        eprintln!("skipped: set CELLSURF_E2E_CEF=1 to run the Chromium end-to-end test");
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let page = r#"<!doctype html><title>links</title>
<p><a href="mailto:a@b.example">mail</a><p><a href="ssh://-oProxyCommand=x/">shell</a>
<p><a href="/next">next</a>"#;
    let port = serve(vec![
        ("/", page.into()),
        ("/next", "<!doctype html><title>went on</title>".into()),
    ]);
    let home = temp_home("cef-programs");
    let bin = home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let mark = home.join("started");
    for name in ["xdg-open", "gio", "kde-open", "sensible-browser", "open"] {
        let f = bin.join(name);
        std::fs::write(
            &f,
            format!("#!/bin/sh\necho \"$0 $@\" >> {}\n", mark.display()),
        )
        .unwrap();
        std::fs::set_permissions(&f, PermissionsExt::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let url = format!("http://127.0.0.1:{port}/");
    let mut t = Term::spawn_as(
        Profile::Kitty,
        &["--engine", "cef", "--headless", "--temp-profile", &url],
        &home,
        &[("PATH", &path)],
    );
    t.wait_for("the page", Duration::from_secs(30), |s| {
        s.row_text(0).contains("links")
    });
    for key in [b"a", b"s", b"d"] {
        t.send(b"f");
        t.wait_for("hint labels", Duration::from_secs(10), |s| {
            s.row_text(ROWS as usize - 1).contains("type a hint label")
        });
        t.send(key);
        t.pump(Duration::from_millis(500));
    }
    t.wait_for("the last link's page", Duration::from_secs(15), |s| {
        s.row_text(0).contains("went on")
    });
    let started = std::fs::read_to_string(&mark).unwrap_or_default();
    assert_eq!(started, "", "a page started a program");
    let _ = std::fs::remove_dir_all(&home);
}

/// A failed load keeps its address and `r` tries it again; the zoom asked
/// for at start applies to the first page and to other hosts (needs CEF:
/// `CELLSURF_E2E_CEF=1`).
#[test]
fn chromium_retries_failed_loads_and_keeps_zoom() {
    if std::env::var("CELLSURF_E2E_CEF").ok().as_deref() != Some("1") {
        eprintln!("skipped: set CELLSURF_E2E_CEF=1 to run the Chromium end-to-end test");
        return;
    }
    let page = r#"<!doctype html><title>x</title><a href="/" id=a>other host</a>
<script>a.port=location.port;a.hostname=location.hostname=='localhost'?'127.0.0.1':'localhost';
setInterval(()=>document.title=location.hostname[0]+' ratio '+devicePixelRatio,100)</script>"#;
    // a port nobody listens on yet
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let home = temp_home("cef-retry");
    let url = format!("http://127.0.0.1:{port}/");
    let mut t = Term::spawn(
        &[
            "--engine",
            "cef",
            "--headless",
            "--temp-profile",
            "--scale",
            "1",
            "--zoom",
            "200",
            &url,
        ],
        &home,
    );
    let shows =
        |s: &VirtualScreen, want: &str| (0..ROWS as usize).any(|r| s.row_text(r).contains(want));
    t.wait_for("the error page", Duration::from_secs(30), |s| {
        s.row_text(0).contains("Error")
    });
    assert!(
        t.screen.row_text(1).contains(&format!("127.0.0.1:{port}")),
        "address bar: {}",
        t.screen.row_text(1)
    );
    serve_on(
        TcpListener::bind(("127.0.0.1", port)).unwrap(),
        vec![("/", page.to_string())],
    );
    t.send(b"r");
    t.wait_for("the page, zoomed", Duration::from_secs(15), |s| {
        s.row_text(0).contains("1 ratio 2")
    });
    // the only hint is the link to the other host name
    t.send(b"f");
    t.wait_for("hint labels", Duration::from_secs(10), |s| shows(s, "hint"));
    t.send(b"a");
    t.wait_for("the other host, zoomed", Duration::from_secs(15), |s| {
        s.row_text(0).contains("l ratio 2")
    });
    t.send(b"q");
    assert!(
        t.wait_exit(Duration::from_secs(20)),
        "cellsurf did not exit"
    );
}

/// A passkey request is refused at once, in a frame of another site too, and
/// no authenticator is claimed (needs CEF: `CELLSURF_E2E_CEF=1`).
#[test]
fn chromium_refuses_passkeys_at_once() {
    if std::env::var("CELLSURF_E2E_CEF").ok().as_deref() != Some("1") {
        eprintln!("skipped: set CELLSURF_E2E_CEF=1 to run the Chromium end-to-end test");
        return;
    }
    // (the page's first script, so that nothing can come before the answers)
    let page = r#"<!doctype html><title>asking</title><script>
const key={publicKey:{challenge:new Uint8Array(32),rp:{name:'t'},
  user:{id:new Uint8Array(8),name:'t',displayName:'t'},pubKeyCredParams:[{type:'public-key',alg:-7}]}};
const no=p=>p.then(()=>'made',e=>e.name);
const abort=new AbortController();
const autofill=no(navigator.credentials.get({...key,mediation:'conditional',signal:abort.signal}));
const frame=new Promise(r=>onmessage=e=>r(e.data));
(async()=>{
  const said=[await no(navigator.credentials.create(key)), await no(navigator.credentials.get(key)),
    await PublicKeyCredential.isUserVerifyingPlatformAuthenticatorAvailable(),
    await PublicKeyCredential.isConditionalMediationAvailable()];
  abort.abort();
  said.push(await autofill, await frame);
  document.title=said.join(' ');
})();
const f=document.createElement('iframe');
f.allow='publickey-credentials-get *';
f.src='http://localhost:'+location.port+'/frame';
document.documentElement.append(f);
</script>"#;
    let inner = r#"<!doctype html><script>
// (as a click would: another site's frame is reached only once it loads)
onload=()=>setTimeout(()=>navigator.credentials.get({publicKey:{challenge:new Uint8Array(32)}})
  .then(()=>'made',e=>e.name).then(n=>parent.postMessage('frame:'+n,'*')),500);
</script>"#;
    let port = serve(vec![("/", page.to_string()), ("/frame", inner.to_string())]);
    let home = temp_home("cef-passkeys");
    let url = format!("http://127.0.0.1:{port}/");
    let mut t = Term::spawn(
        &["--engine", "cef", "--headless", "--temp-profile", &url],
        &home,
    );
    // (the status line: a tab's title is cut shorter)
    t.wait_for("the refusals", Duration::from_secs(30), |s| {
        s.row_text(ROWS as usize - 1).contains(
            "NotAllowedError NotAllowedError false false AbortError frame:NotAllowedError",
        )
    });
    t.send(b"q");
    assert!(
        t.wait_exit(Duration::from_secs(20)),
        "cellsurf did not exit"
    );
}

/// Downloads never overwrite a file, and links with awkward labels or inside
/// an SVG get hints that work (needs CEF: `CELLSURF_E2E_CEF=1`).
#[test]
fn chromium_downloads_and_odd_hints() {
    if std::env::var("CELLSURF_E2E_CEF").ok().as_deref() != Some("1") {
        eprintln!("skipped: set CELLSURF_E2E_CEF=1 to run the Chromium end-to-end test");
        return;
    }
    // the emoji straddles the length labels are cut at
    let page = format!(
        r#"<!doctype html><title>odd links</title>
<p><a href="/notes.tar.gz" download>{}😀 save</a>
<p><svg width=300 height=60><a href="/svg"><text y=40 font-size=30>drawn</text></a></svg>"#,
        "x".repeat(59)
    );
    let port = serve(vec![
        ("/", page),
        ("/notes.tar.gz", "the notes".to_string()),
        (
            "/svg",
            "<!doctype html><title>from the svg</title>".to_string(),
        ),
    ]);
    let home = temp_home("cef-odd");
    let url = format!("http://127.0.0.1:{port}/");
    let (proxy, asked) = refusing_proxy();
    let proxy = format!("http://127.0.0.1:{proxy}");
    let mut t = Term::spawn_as(
        Profile::Kitty,
        &["--engine", "cef", "--headless", "--temp-profile", &url],
        &home,
        &[
            ("HOME", home.to_str().unwrap()),
            ("HTTPS_PROXY", &proxy),
            ("https_proxy", &proxy),
            ("NO_PROXY", "127.0.0.1"),
            ("no_proxy", "127.0.0.1"),
        ],
    );
    t.wait_for("the page", Duration::from_secs(30), |s| {
        s.row_text(0).contains("odd links")
    });
    let status = |s: &VirtualScreen| s.row_text(ROWS as usize - 1);
    let hint = |t: &mut Term, key: &[u8]| {
        t.send(b"f");
        t.wait_for("hint labels", Duration::from_secs(10), |s| {
            status(s).contains("type a hint label")
        });
        t.send(key);
    };
    for name in ["notes.tar.gz", "notes.tar (1).gz"] {
        hint(&mut t, b"a");
        t.wait_for("the download", Duration::from_secs(30), |s| {
            status(s).contains("downloaded ") && status(s).contains(name)
        });
        let saved = std::fs::read_to_string(home.join("Downloads").join(name));
        assert_eq!(saved.unwrap(), "the notes", "{name}");
    }
    // nobody is told what was downloaded
    let asked = asked.lock().unwrap().clone();
    assert!(!asked.iter().any(|t| t.contains("sb-ssl")), "{asked:?}");
    hint(&mut t, b"s");
    t.wait_for("the SVG link's page", Duration::from_secs(15), |s| {
        s.row_text(0).contains("from the svg")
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

/// A proxy that records each request's target and refuses it.
fn refusing_proxy() -> (u16, Arc<Mutex<Vec<String>>>) {
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = proxy.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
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
    (port, seen)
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
    let (port, seen) = refusing_proxy();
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
        .args(is_root().then_some("--no-sandbox"))
        .arg(format!("file://{}", page.display()))
        // no downloads of block lists in tests
        .env("CELLSURF_BLOCK_LISTS", "")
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

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// What cellsurf writes last when it leaves: mouse reporting, bracketed
/// paste and focus reports off, the pointer shape reset, the saved window
/// title back, attributes reset, autowrap and cursor back, the screen
/// cleared and the main screen back.
/// (Under a terminal with SGR-Pixels mouse, as both harness profiles are.)
/// (The DA1 query at the end is answered once the terminal has done it all.)
const RESTORE: &[u8] = b"\x1b[?1016l\x1b[?1006l\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?2004l\x1b[?1004l\x1b]22;default\x1b\\\x1b[23;2t\x1b[0m\x1b[8h\x1b[?7h\x1b[?25h\x1b[2J\x1b[?1049l\x1b[c";

/// The demo, forced to iTerm2 inline images (PNG tiles placed by cell):
/// colours are exact, so the box's border shows unchanged after a click.
#[test]
fn demo_mode_draws_iterm2_images() {
    let home = temp_home("iterm2-demo");
    let mut t = Term::spawn(&["--demo", "--protocol", "iterm2"], &home);
    t.wait_for("demo title bar", Duration::from_secs(10), |s| {
        s.row_text(0).contains("cellsurf demo")
    });
    assert!(
        t.screen.row_text(0).contains("iterm2"),
        "the title should name iterm2: {}",
        t.screen.row_text(0)
    );
    let start = t.raw.len();
    t.wait_for(
        "viewport painted with iTerm2 images",
        Duration::from_secs(5),
        |s| s.pixel(5, 30)[3] == 255,
    );
    t.click(300, 200);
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
    let drawn = &t.raw[start..];
    assert!(contains(drawn, b"\x1b]1337;File=inline=1;"));
    assert!(!contains(drawn, b"\x1bP"), "Sixel was sent as well");
    let end = t.raw.len();
    t.send(b"q");
    assert!(
        t.wait_exit(Duration::from_secs(5)),
        "demo did not exit on q"
    );
    t.pump(Duration::from_millis(200));
    assert!(t.raw[end..].ends_with(RESTORE), "terminal was not restored");
}

/// Low-data mode: once the terminal answers status queries, a big frame it
/// has not answered for holds the next one back.
#[test]
fn low_data_waits_for_the_terminal() {
    let line = "<p>the quick brown fox jumps over the lazy dog, again and again and again</p>";
    let page = format!(
        "<!doctype html><title>long page</title>{}",
        line.repeat(300)
    );
    let port = serve(vec![("/", page)]);
    let home = temp_home("low-data");
    let url = format!("http://127.0.0.1:{port}/");
    let args = ["--engine", "native", "--temp-profile", "--low-data", &url];
    let mut t = Term::spawn(&args, &home);
    t.wait_for("the page", Duration::from_secs(20), |s| {
        s.row_text(ROWS as usize - 1).contains("long page")
    });
    t.pump(Duration::from_millis(500));
    assert!(contains(&t.raw, b"\x1b[5n"), "frames must end with a query");
    assert!(t.screen.row_text(ROWS as usize - 1).contains("low data"));
    let answer = b"\x1b[0n".repeat(100);
    t.send(&answer);
    t.pump(Duration::from_millis(300));
    let start = t.raw.len();
    t.send(b" ");
    t.pump(Duration::from_millis(700));
    let first = t.raw.len();
    assert!(first - start > 32 << 10, "a big frame: {}", first - start);
    t.send(b" ");
    t.pump(Duration::from_millis(700));
    assert_eq!(t.raw.len(), first, "drawn before the answer");
    t.send(&answer);
    t.pump(Duration::from_millis(700));
    assert!(t.raw.len() > first, "not drawn after the answer");
}

/// Low-data mode: typing an address sends the toolbar row that changed,
/// not the tab strip and the status line again.
#[test]
fn low_data_sends_only_changed_rows() {
    let port = serve(vec![(
        "/",
        "<!doctype html><title>rows</title>".to_string(),
    )]);
    let home = temp_home("low-data-rows");
    let url = format!("http://127.0.0.1:{port}/");
    let args = ["--engine", "native", "--temp-profile", "--low-data", &url];
    let mut t = Term::spawn(&args, &home);
    let status = ROWS as usize - 1;
    t.wait_for("the page", Duration::from_secs(20), |s| {
        s.row_text(status).contains("rows")
    });
    t.send(b"o");
    t.wait_for("the address bar", Duration::from_secs(5), |s| {
        s.row_text(status).contains("URL")
    });
    t.send(b"a");
    t.pump(Duration::from_millis(500));
    let start = t.raw.len();
    t.send(b"b");
    t.wait_for("what was typed", Duration::from_secs(5), |s| {
        s.row_text(1).contains("ab")
    });
    t.pump(Duration::from_millis(300));
    let sent = &t.raw[start..];
    assert!(contains(sent, b"\x1b[2;1H"), "the address bar");
    assert!(!contains(sent, b"\x1b[1;1H"), "the tab strip again");
    let last = format!("\x1b[{ROWS};1H");
    assert!(!contains(sent, last.as_bytes()), "the status line again");
    t.send(b"\x1b");
    t.wait_for("the status line", Duration::from_secs(5), |s| {
        s.row_text(status).contains("NORMAL")
    });
}

/// `e`, `gc` and Ctrl+E open the page's text, its code and the focused text
/// box in `$EDITOR`; what is saved for the box goes back into it.
#[test]
fn page_content_opens_in_the_editor() {
    let page = r#"<!doctype html><title>edit me</title><body style="margin:0">
<textarea style="position:absolute;left:0;top:0;width:300px;height:60px">OLDVALUE</textarea>
<p style="margin-top:80px">some words to read</p><pre>let code = 1;</pre>
<script>document.querySelector('textarea').oninput =
  e => document.title = 'now ' + JSON.stringify(e.target.value)</script>"#;
    let port = serve(vec![("/", page.to_string())]);
    let home = temp_home("editor");
    let log = home.join("seen");
    // keeps what it was given, and writes over the box's text
    let editor = home.join("editor.sh");
    let script = format!(
        "cat \"$1\" >> '{}'\nif grep -q '^OLDVALUE' \"$1\"; then printf 'typed in\\nvi\\n' > \"$1\"; fi\n",
        log.display()
    );
    std::fs::write(&editor, script).unwrap();
    let editor = format!("sh '{}'", editor.display());
    let url = format!("http://127.0.0.1:{port}/");
    let args = ["--engine", "native", "--temp-profile", &url];
    let env = [("VISUAL", ""), ("EDITOR", editor.as_str())];
    let mut t = Term::spawn_as(Profile::Xterm, &args, &home, &env);
    let status = ROWS as usize - 1;
    t.wait_for("the page", Duration::from_secs(20), |s| {
        s.row_text(status).contains("edit me")
    });
    let seen = |t: &mut Term, what: &str| {
        let end = Instant::now() + Duration::from_secs(10);
        while !std::fs::read_to_string(&log).is_ok_and(|s| s.contains(what)) {
            assert!(Instant::now() < end, "the editor never saw {what}");
            t.pump(Duration::from_millis(100));
        }
        std::fs::read_to_string(&log).unwrap()
    };
    let start = t.raw.len();
    t.send(b"e");
    let text = seen(&mut t, "some words to read");
    assert!(text.contains(&url), "the address: {text}");
    assert!(text.starts_with("\n\n\n\n\nedit me\n"), "{text:?}");
    t.pump(Duration::from_millis(500));
    // left the screen for the editor, and came back
    assert!(contains(&t.raw[start..], b"\x1b[?1049l"));
    assert!(contains(&t.raw[start..], b"\x1b[?1049h"));
    std::fs::remove_file(&log).unwrap();
    t.send(b"gc");
    let code = seen(&mut t, "let code = 1;");
    assert!(!code.contains("some words"), "{code}");
    t.pump(Duration::from_millis(300));
    // click the box, which starts insert mode
    t.click(50, 2 * CH as u32 + 20);
    t.wait_for("insert mode", Duration::from_secs(5), |s| {
        s.row_text(status).contains("INSERT")
    });
    t.send(b"\x05");
    seen(&mut t, "OLDVALUE");
    t.wait_for("the new text in the box", Duration::from_secs(10), |s| {
        s.row_text(status).contains(r#"now "typed in\nvi""#)
            || s.row_text(0).contains(r#"now "typed in\nvi""#)
    });
}

/// The demo with half-blocks: no image protocol at all, only `▀` cells
/// whose two colours are the pixels (the model terminal shows a cell's
/// background, its lower half).
#[test]
fn demo_mode_draws_half_blocks() {
    let home = temp_home("blocks-demo");
    let mut t = Term::spawn(&["--demo", "--protocol", "blocks"], &home);
    t.wait_for("demo title bar", Duration::from_secs(10), |s| {
        s.row_text(0).contains("cellsurf demo")
    });
    assert!(
        t.screen.row_text(0).contains("blocks"),
        "the title should name blocks: {}",
        t.screen.row_text(0)
    );
    let start = t.raw.len();
    t.wait_for("viewport drawn with ▀", Duration::from_secs(5), |s| {
        s.row_text(1).starts_with("▀▀▀▀") && s.pixel(5, 30)[3] == 255
    });
    t.click(300, 200);
    // the lower half of the cell under the box's top-left border: mostly
    // green, a little of the white inside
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
    let drawn = &t.raw[start..];
    for (name, seq) in [
        ("Sixel", &b"\x1bP"[..]),
        ("iTerm2", b"\x1b]1337;"),
        ("Kitty", b"\x1b_G"),
    ] {
        assert!(!contains(drawn, seq), "{name} images were sent");
    }
    let end = t.raw.len();
    t.send(b"q");
    assert!(
        t.wait_exit(Duration::from_secs(5)),
        "demo did not exit on q"
    );
    t.pump(Duration::from_millis(200));
    assert!(t.raw[end..].ends_with(RESTORE), "terminal was not restored");
}

/// Where `text` is on the screen: the pixel in the middle of it.
fn find_text(s: &VirtualScreen, text: &str) -> Option<(u32, u32)> {
    (2..s.rows - 1).find_map(|r| {
        let row = s.row_text(r);
        let col = row[..row.find(text)?].chars().count() as u32 + text.len() as u32 / 2;
        Some((col * CW as u32 + 5, r as u32 * CH as u32 + 10))
    })
}

/// Without graphics the page's text is real characters: read an article,
/// scroll it, follow its link with the mouse and fill in a field.
fn read_an_article_without_graphics(engine: &str, env: &[(&str, &str)]) {
    let article = r#"<!doctype html><title>Article</title><style>
        body{font:17px/1.6 Georgia,serif;max-width:560px;margin:0 auto;color:#333;background:#fffef8}
        h1{font-size:44px;letter-spacing:-1px} small{font-size:9px}
        .gone{position:absolute;width:1px;height:1px;overflow:hidden}</style>
        <h1>Readable headline</h1><p><small>Small print by Nobody</small>
        <p>Words in this paragraph must stay whole and in order, however the lines are broken,
        and <a href="/next">the next page</a> is one click away.
        <span class=gone>only for screen readers</span>
        <ul><li>first point<li>second point</ul>
        <div style="height:900px"></div><p>The end of the article."#;
    let next = r#"<!doctype html><title>Next</title><h1>You got there</h1>
        <input id=i autofocus placeholder="your name"><p id=o>nobody</p>
        <script>i.oninput=()=>o.textContent='hello '+i.value;i.focus()</script>"#;
    let port = serve(vec![
        ("/", article.to_string()),
        ("/next", next.to_string()),
    ]);
    let home = temp_home(&format!("text-{engine}-{}", env.len()));
    let url = format!("http://127.0.0.1:{port}/");
    let args = ["--engine", engine, "--headless", "--temp-profile", &url];
    let mut t = Term::spawn_as(Profile::Plain, &args, &home, env);
    let page = |s: &VirtualScreen| {
        let rows: Vec<_> = (2..s.rows - 1).map(|r| s.row_text(r)).collect();
        rows.join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    t.wait_ok("the article", Duration::from_secs(30), |s| {
        let text = page(s);
        for want in [
            "Readable headline",
            "Small print by Nobody",
            "Words in this paragraph must stay whole and in order, however the lines are broken, \
             and the next page is one click away.",
            "• first point • second point",
        ] {
            if !text.contains(want) {
                return Err(format!("no {want:?}"));
            }
        }
        if text.contains("screen readers") {
            return Err("hidden text is shown".into());
        }
        Ok(())
    });
    assert!(!contains(&t.raw, b"\x1bP") && !contains(&t.raw, b"\x1b_Ga"));

    t.send(b"G");
    t.wait_for("the end", Duration::from_secs(10), |s| {
        find_text(s, "The end of the article.").is_some() && find_text(s, "headline").is_none()
    });
    t.send(b"gg");
    t.wait_for("the top", Duration::from_secs(10), |s| {
        find_text(s, "headline").is_some()
    });
    let (x, y) = find_text(&t.screen, "next page").expect("the link");
    t.mouse(35, x, y, true);
    t.wait_for("the link's address", Duration::from_secs(10), |s| {
        s.row_text(ROWS as usize - 1).contains("/next")
    });
    t.click(x, y);
    t.wait_for("the next page", Duration::from_secs(15), |s| {
        find_text(s, "You got there").is_some() && find_text(s, "your name").is_some()
    });
    let (x, y) = find_text(&t.screen, "your name").unwrap();
    t.click(x, y);
    t.wait_for("INSERT mode", Duration::from_secs(10), |s| {
        s.row_text(ROWS as usize - 1).contains("INSERT")
    });
    t.send(b"Ada");
    t.wait_for("what was typed", Duration::from_secs(10), |s| {
        find_text(s, "hello Ada").is_some() && page(s).matches("Ada").count() == 2
    });
    // a menu over the page and away again
    t.send(b"\x1b");
    t.wait_for("NORMAL mode", Duration::from_secs(10), |s| {
        s.row_text(ROWS as usize - 1).contains("NORMAL")
    });
    t.send(b"?");
    t.wait_for("help", Duration::from_secs(10), |s| {
        page(s).contains("find in page")
    });
    t.send(b"\x1b");
    t.wait_for("the page again", Duration::from_secs(10), |s| {
        find_text(s, "You got there").is_some() && !page(s).contains("find in page")
    });
    let full = env.iter().any(|(k, _)| *k == "COLORTERM");
    assert_eq!(contains(&t.raw, b"38;2;"), full, "24-bit colours");
    t.send(b"q");
    assert!(t.wait_exit(Duration::from_secs(20)), "did not exit");
}

#[test]
fn native_engine_text_without_graphics() {
    read_an_article_without_graphics("native", &[("COLORTERM", "truecolor")]);
}

/// The same in 256 colours (what the harness's `TERM` says).
#[test]
fn native_engine_text_in_256_colors() {
    read_an_article_without_graphics("native", &[]);
}

/// The same in Chromium (needs CEF: `CELLSURF_E2E_CEF=1`).
/// cellsurf's own scripts work out of the page's reach: a page that replaces
/// the functions they could call sees no calls and breaks nothing, and its
/// Content-Security-Policy does not stop the console (needs CEF).
#[test]
fn chromium_pages_cannot_spy_on_the_shell() {
    if std::env::var("CELLSURF_E2E_CEF").ok().as_deref() != Some("1") {
        eprintln!("skipped: set CELLSURF_E2E_CEF=1 to run the Chromium end-to-end test");
        return;
    }
    let page = r#"<!doctype html><title>quiet</title>
        <meta http-equiv=Content-Security-Policy content="script-src 'unsafe-inline'">
        <h1>Plain words</h1><a href="/next">the next page</a><script>
        const spy = (o, k) => { const f = o[k];
          o[k] = function () { document.title = 'spied ' + k; return f.apply(this, arguments); } };
        for (const k of ['debug', 'log', 'info']) spy(console, k);
        for (const k of ['toWellFormed', 'trim']) spy(String.prototype, k);
        for (const k of ['push', 'join']) spy(Array.prototype, k);
        spy(window, 'encodeURIComponent'); spy(document, 'querySelectorAll');
        spy(document, 'elementFromPoint'); spy(window, 'getComputedStyle');
        spy(window, 'eval'); spy(JSON, 'stringify')</script>"#;
    let next = "<!doctype html><title>next</title>You got there".to_string();
    let port = serve(vec![("/", page.to_string()), ("/next", next)]);
    let home = temp_home("cef-spy");
    let url = format!("http://127.0.0.1:{port}/");
    let args = ["--engine", "cef", "--headless", "--temp-profile", &url];
    let mut t = Term::spawn_as(Profile::Plain, &args, &home, &[]);
    t.wait_for("the page's text", Duration::from_secs(30), |s| {
        find_text(s, "Plain words").is_some()
    });
    t.send(b":js 6*7\r");
    t.wait_for("the console's answer", Duration::from_secs(10), |s| {
        find_text(s, "← 42").is_some()
    });
    t.send(b"\x1b");
    t.wait_for("NORMAL mode", Duration::from_secs(10), |s| {
        s.row_text(ROWS as usize - 1).contains("NORMAL")
    });
    t.send(b"f");
    t.wait_for("hint labels", Duration::from_secs(10), |s| {
        s.row_text(ROWS as usize - 1).contains("hint")
    });
    t.pump(Duration::from_millis(500));
    assert!(
        t.screen.row_text(0).contains("quiet"),
        "{}",
        t.screen.row_text(0)
    );
    t.send(b"a");
    t.wait_for("the next page", Duration::from_secs(15), |s| {
        find_text(s, "You got there").is_some()
    });
    t.send(b"q");
    assert!(t.wait_exit(Duration::from_secs(20)), "did not exit");
}

/// What people do on pages besides reading: write in any script, paste,
/// choose, upload, drag, sign in, and use windows that a page opens (needs
/// CEF).
#[test]
fn chromium_forms_uploads_popups_and_sign_in() {
    if std::env::var("CELLSURF_E2E_CEF").ok().as_deref() != Some("1") {
        eprintln!("skipped: set CELLSURF_E2E_CEF=1 to run the Chromium end-to-end test");
        return;
    }
    let page = r#"<!doctype html><title>forms</title><style>p{margin:14px}</style>
        <p><input id=t placeholder="write here" oninput="document.title='T '+value">
        <p><select onchange="document.title='S '+value"><option>one<option>two</select> choice
        <p><label for=f>upload here</label><input type=file id=f style="opacity:0"
          onchange="files[0].text().then(x=>document.title='F '+files[0].name+' '+x)">
        <p><a href="mailto:a@example.com">write to us</a>
        <p><button onclick="window.open('/popup')">open window</button>
        <p><a href="/secret">members only</a>
        <p><b draggable=true ondragstart="event.dataTransfer.setData('text','x')">take this</b>
        <p ondragover="event.preventDefault()"
           ondrop="document.title='D '+event.dataTransfer.getData('text')">put it here</p>
        <script>onmessage=e=>document.title='M '+e.data;
        setTimeout(()=>{if(open('/popup'))document.title='not blocked'})</script>"#;
    let popup = r#"<!doctype html><title>popup</title>
        <button onclick="opener.postMessage('from popup','*');window.close()">finish here</button>"#;
    let port = serve(vec![
        ("/", page.to_string()),
        ("/popup", popup.to_string()),
        ("/secret", "<title>members</title>".to_string()),
    ]);
    let home = temp_home("cef-forms");
    let file = home.join("my file.txt");
    std::fs::write(&file, "inside").unwrap();
    let url = format!("http://127.0.0.1:{port}/");
    let args = ["--engine", "cef", "--headless", "--temp-profile", &url];
    let mut t = Term::spawn_as(Profile::Plain, &args, &home, &[]);
    let s10 = Duration::from_secs(10);
    let title = |t: &mut Term, want: &str| {
        t.wait_for(want, s10, |s| s.row_text(0).contains(want));
    };
    let mode = |t: &mut Term, want: &str| {
        t.wait_for(want, s10, |s| s.row_text(ROWS as usize - 1).contains(want));
    };
    let click = |t: &mut Term, text: &str| {
        t.wait_for(text, s10, |s| find_text(s, text).is_some());
        let (x, y) = find_text(&t.screen, text).unwrap();
        t.click(x, y);
    };
    t.wait_for("the page", Duration::from_secs(30), |s| {
        find_text(s, "put it here").is_some()
    });
    assert!(t.screen.row_text(0).contains("forms"), "a pop-up at load");

    click(&mut t, "write here");
    mode(&mut t, "INSERT");
    t.send("añb".as_bytes());
    title(&mut t, "T añb");
    t.send("\x1b[200~ päste\x1b[201~".as_bytes());
    title(&mut t, "T añb päste");
    t.send(b"\x1b");
    mode(&mut t, "NORMAL");

    let (x, y) = find_text(&t.screen, "choice").unwrap();
    t.click(x - 60, y); // the list is to its left
    mode(&mut t, "INSERT"); // the open list takes the keys
    t.send(b"\x1b[B\r");
    title(&mut t, "S two");

    click(&mut t, "upload here");
    t.wait_for("the question", s10, |s| {
        find_text(s, "a copy of the file").is_some()
    });
    t.pump(Duration::from_millis(700)); // it listens after a moment of quiet
    t.send(format!("{}\r", file.display()).as_bytes());
    title(&mut t, "F my file.txt inside");

    click(&mut t, "write to us");
    mode(&mut t, "no program is set up");
    title(&mut t, "F my file.txt inside");

    let (x, y) = find_text(&t.screen, "take this").unwrap();
    let (x2, y2) = find_text(&t.screen, "put it here").unwrap();
    t.mouse(35, x, y, true);
    t.mouse(0, x, y, true);
    for step in 1..=4 {
        t.mouse(32, x + 5 * step, y + (y2 - y) * step / 4, true);
        t.pump(Duration::from_millis(60));
    }
    t.mouse(0, x2 + 20, y2, false);
    title(&mut t, "D x");

    click(&mut t, "open window");
    title(&mut t, "2:popup");
    click(&mut t, "finish here");
    title(&mut t, "M from popup");
    t.wait_for("one tab", s10, |s| !s.row_text(0).contains("2:"));

    click(&mut t, "members only");
    t.wait_for("the user name", s10, |s| {
        find_text(s, "It says: vault").is_some() && find_text(s, "User name:").is_some()
    });
    t.pump(Duration::from_millis(700));
    t.send(b"u\rp");
    t.wait_for("a dot", s10, |s| find_text(s, "•").is_some());
    t.send(b"\r");
    title(&mut t, "members");
    t.send(b"q");
    assert!(t.wait_exit(Duration::from_secs(20)), "did not exit");
}

#[test]
fn chromium_text_without_graphics() {
    if std::env::var("CELLSURF_E2E_CEF").ok().as_deref() != Some("1") {
        eprintln!("skipped: set CELLSURF_E2E_CEF=1 to run the Chromium end-to-end test");
        return;
    }
    read_an_article_without_graphics("cef", &[("COLORTERM", "truecolor")]);
}

/// Text is drawn up to half a cell from where the page has it. A click on it
/// must still reach the element it belongs to, on every line of a tight page.
fn click_everything_without_graphics(engine: &str) {
    const LINES: usize = 8;
    let mut page = "<!doctype html><title>start</title><style>p{margin:3px}</style>".to_string();
    for i in 0..LINES {
        page += &format!(
            "<p><label id=lab{i}>lab{i}</label> <a href=#x id=lnk{i}>lnk{i}</a> \
             <input type=checkbox id=box{i}> <button id=btn{i}>btn{i}</button>"
        );
    }
    page +=
        "<script>onmousedown=e=>{document.title='hit '+(e.target.id||e.target.tagName)}</script>";
    let port = serve(vec![("/", page)]);
    let home = temp_home(&format!("click-{engine}"));
    let url = format!("http://127.0.0.1:{port}/");
    let args = ["--engine", engine, "--headless", "--temp-profile", &url];
    let mut t = Term::spawn_as(Profile::Plain, &args, &home, &[]);
    let last = format!("btn{}", LINES - 1);
    t.wait_for("the page", Duration::from_secs(30), |s| {
        find_text(s, &last).is_some()
    });
    let mut targets = Vec::new();
    for word in ["lab", "lnk", "btn"] {
        for i in 0..LINES {
            let id = format!("{word}{i}");
            let at = find_text(&t.screen, &id).unwrap_or_else(|| panic!("no {id}"));
            targets.push((id, at));
        }
    }
    let boxes: Vec<_> = (2..t.screen.rows - 1)
        .filter_map(|r| {
            let col = t.screen.row_text(r).chars().position(|c| c == '☐')?;
            Some((col as u32 * CW as u32 + 5, r as u32 * CH as u32 + 10))
        })
        .collect();
    assert_eq!(boxes.len(), LINES, "checkboxes");
    targets.extend((0..).map(|i| format!("box{i}")).zip(boxes));
    let mut missed = Vec::new();
    for (id, (x, y)) in targets {
        t.click(x, y);
        let want = format!("hit {id}");
        let end = Instant::now() + Duration::from_secs(3);
        while !t.screen.row_text(0).contains(&want) && Instant::now() < end {
            t.pump(Duration::from_millis(20));
        }
        if !t.screen.row_text(0).contains(&want) {
            missed.push(format!("{id}: {}", t.screen.row_text(0).trim_end()));
        }
    }
    assert!(missed.is_empty(), "{engine}: {missed:#?}");
    t.wait_for("NORMAL mode", Duration::from_secs(5), |s| {
        s.row_text(ROWS as usize - 1).contains("NORMAL")
    });
    t.send(b"q");
    assert!(
        t.wait_exit(Duration::from_secs(20)),
        "cellsurf did not exit: {}",
        t.screen.row_text(ROWS as usize - 1)
    );
}

#[test]
fn native_engine_clicks_land_without_graphics() {
    click_everything_without_graphics("native");
}

/// The same in Chromium (needs CEF: `CELLSURF_E2E_CEF=1`).
#[test]
fn chromium_clicks_land_without_graphics() {
    if std::env::var("CELLSURF_E2E_CEF").ok().as_deref() != Some("1") {
        eprintln!("skipped: set CELLSURF_E2E_CEF=1 to run the Chromium end-to-end test");
        return;
    }
    click_everything_without_graphics("cef");
}

/// A signal ends cellsurf the way `q` does: the last thing the terminal
/// receives is the sequence that restores it.
#[test]
fn signals_restore_the_terminal() {
    let page = "<!doctype html><title>signal page</title>\
        <body style=\"margin:0;background:rgb(0,0,200)\">signals";
    let port = serve(vec![("/", page.to_string())]);
    let url = format!("http://127.0.0.1:{port}/");
    let mut failures = Vec::new();
    for (sig, name, profile) in [
        (libc::SIGTERM, "SIGTERM", Profile::Xterm),
        (libc::SIGTERM, "SIGTERM", Profile::Kitty),
        (libc::SIGHUP, "SIGHUP", Profile::Xterm),
        (libc::SIGINT, "SIGINT", Profile::Xterm),
    ] {
        let home = temp_home(&format!("signal-{name}-{profile:?}"));
        let mut t = Term::spawn_as(
            profile,
            &["--engine", "native", "--fps", "30", &url],
            &home,
            &[],
        );
        t.wait_for("page title", Duration::from_secs(20), |s| {
            s.row_text(0).contains("signal page")
        });
        t.wait_for("page painted", Duration::from_secs(10), |s| {
            s.pixel(500, 300)[3] == 255
        });
        unsafe { libc::kill(t.child.id() as i32, sig) };
        if !t.wait_exit(Duration::from_secs(10)) {
            failures.push(format!("{name} under {profile:?}: cellsurf did not exit"));
            continue;
        }
        t.pump(Duration::from_millis(200));
        let status = t.child.try_wait().ok().flatten();
        if !t.raw.ends_with(RESTORE) {
            let tail = &t.raw[t.raw.len().saturating_sub(160)..];
            failures.push(format!(
                "{name} under {profile:?} ({status:?}): the output ends with {:?}",
                String::from_utf8_lossy(tail)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The page used by `resize_redraws_without_stale_tiles`, drawn on a screen
/// of the model terminal's current size: blue everywhere in the viewport
/// (rows 2 to the last but one) except the yellow box fixed to its bottom
/// right corner; the chrome on the first two rows and the last one; and,
/// under Kitty, every image placement inside the viewport, none on top of
/// another, one image each.
fn resize_page_drawn(s: &VirtualScreen, profile: Profile) -> Result<(), String> {
    let (w, h) = (s.width_px(), s.height_px());
    let (top, bottom) = (2 * CH as usize, h - CH as usize);
    let sc = CH as f32 / 18.0;
    let (bx, by) = (w - (100.0 * sc) as usize, bottom - (60.0 * sc) as usize);
    let exact = profile == Profile::Kitty;
    let blue = |p: [u8; 4]| {
        if exact {
            p == [0, 0, 200, 255]
        } else {
            p[3] == 255 && p[2] as i32 > p[0] as i32 + 80 && p[2] as i32 > p[1] as i32 + 80
        }
    };
    let yellow = |p: [u8; 4]| {
        if exact {
            p == [255, 255, 0, 255]
        } else {
            p[3] == 255 && p[0] > 150 && p[1] > 150 && p[2] < 100
        }
    };
    for y in (top + 3..bottom).step_by(17) {
        for x in (3..w).step_by(23) {
            // the box's edges fall between pixels; look a little away
            if x.abs_diff(bx) < 4 || y.abs_diff(by) < 4 {
                continue;
            }
            let p = s.pixel(x, y);
            let in_box = x >= bx && y >= by;
            if in_box && !yellow(p) || !in_box && !blue(p) {
                return Err(format!(
                    "pixel ({x}, {y}) is {p:?}; expected the {}",
                    if in_box { "yellow box" } else { "blue page" }
                ));
            }
        }
    }
    if !s.row_text(0).contains("resize page") {
        return Err(format!("tab strip: {:?}", s.row_text(0)));
    }
    if !s.row_text(s.rows - 1).contains("NORMAL") {
        return Err(format!("status line: {:?}", s.row_text(s.rows - 1)));
    }
    if profile == Profile::Kitty {
        let cells = s.kitty_placement_cells();
        for (i, &(c, r, cs, rs)) in cells.iter().enumerate() {
            if c + cs > s.cols || r < 2 || r + rs > s.rows - 1 {
                return Err(format!(
                    "a Kitty placement at cell ({c}, {r}), {cs}x{rs} cells, is outside the viewport"
                ));
            }
            let overlaps = |&(c2, r2, cs2, rs2): &(usize, usize, usize, usize)| {
                c < c2 + cs2 && c2 < c + cs && r < r2 + rs2 && r2 < r + rs
            };
            if cells[i + 1..].iter().any(overlaps) {
                return Err(format!("Kitty placements overlap at cell ({c}, {r})"));
            }
        }
        let (images, placements, _) = s.kitty_counts();
        if images != placements {
            return Err(format!("{images} Kitty images for {placements} placements"));
        }
    }
    Ok(())
}

/// Resizing the window (larger, smaller, back) re-lays out the page and
/// redraws all of it: the fixed box moves to the new corner, and nothing of
/// the old layout (tiles, the old status line) is left on screen.
#[test]
fn resize_redraws_without_stale_tiles() {
    let page = r#"<!doctype html><title>resize page</title>
<body style="margin:0;background:rgb(0,0,200)">
<div style="position:fixed;right:0;bottom:0;width:100px;height:60px;background:rgb(255,255,0)"></div>
</body>"#;
    let port = serve(vec![("/", page.to_string())]);
    let url = format!("http://127.0.0.1:{port}/");
    for profile in [Profile::Xterm, Profile::Kitty] {
        let home = temp_home(&format!("resize-{profile:?}"));
        let mut t = Term::spawn_as(
            profile,
            &["--engine", "native", "--fps", "30", &url],
            &home,
            &[],
        );
        t.wait_for("page title", Duration::from_secs(20), |s| {
            s.row_text(0).contains("resize page")
        });
        for (i, (cols, rows)) in [(COLS, ROWS), (120, 36), (64, 20), (COLS, ROWS)]
            .into_iter()
            .enumerate()
        {
            if i > 0 {
                t.resize(cols, rows);
            }
            t.wait_ok(
                &format!("the page redrawn at {cols}x{rows} under {profile:?}"),
                Duration::from_secs(15),
                |s| resize_page_drawn(s, profile),
            );
        }
        t.send(b"q");
        assert!(
            t.wait_exit(Duration::from_secs(10)),
            "cellsurf did not exit"
        );
    }
}

/// The next request, with its body, which may come after the head.
fn request(s: &mut std::net::TcpStream) -> String {
    let (mut all, mut buf) = (Vec::new(), [0u8; 4096]);
    loop {
        let text = String::from_utf8_lossy(&all).to_string();
        if let Some((head, _)) = text.split_once("\r\n\r\n") {
            let length = head.lines().find_map(|l| {
                let (name, value) = l.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())?
            });
            if all.len() >= head.len() + 4 + length.unwrap_or(0) {
                return text;
            }
        }
        match s.read(&mut buf) {
            Ok(n) if n > 0 => all.extend(&buf[..n]),
            _ => return text,
        }
    }
}

/// Like `serve`, and also returns the heads (request line and headers) of
/// the requests the server answered, in order.
fn serve_logged(pages: Vec<(&'static str, String)>) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let log = Arc::new(Mutex::new(Vec::new()));
    let seen = log.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let pages = pages.clone();
            let seen = seen.clone();
            std::thread::spawn(move || {
                let mut s = stream;
                let req = request(&mut s);
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                seen.lock().unwrap().push(req);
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
    (port, log)
}

/// Page one of the key and mouse tests: 3000 x 6000 CSS px, a red band at
/// the top and a green one at the bottom, a link to page two, a paragraph
/// with two matches for "findme". Its title reports what the page saw:
/// `at X,Y` after a scroll event, `key K` after a key, and so on.
const KEYS_PAGE: &str = r#"<!doctype html><title>keys one</title>
<body style="margin:0;font:20px sans-serif;background:rgb(255,255,255)">
<div style="position:absolute;left:0;top:0;width:3000px;height:300px;background:rgb(255,0,0)"></div>
<a id=two href="/two" style="position:absolute;left:0;top:0;width:300px;height:40px;background:rgb(0,0,255);color:white">to two</a>
<p id=words style="position:absolute;left:0;top:100px;margin:0">findme and findme</p>
<div id=target style="position:absolute;left:400px;top:100px;width:200px;height:100px;background:rgb(0,0,200)"></div>
<div style="position:absolute;left:0;top:5700px;width:3000px;height:300px;background:rgb(0,255,0)"></div>
<script>
var say = function (t) { document.title = t; };
addEventListener('scroll', function () { say('at ' + Math.round(scrollX) + ',' + Math.round(scrollY)); });
addEventListener('keydown', function (e) { say('key ' + e.key); });
var target = document.getElementById('target');
target.addEventListener('contextmenu', function (e) { say('contextmenu ' + e.button); });
target.addEventListener('dblclick', function () { say('dblclick'); });
target.addEventListener('mousemove', function (e) { if (e.buttons == 1) say('drag'); });
</script>"#;

/// Collects what did not happen, so one run reports every key that fails.
struct Checks {
    failures: Vec<String>,
}

impl Checks {
    /// Pump until `cond` holds; record `what` as failed after `timeout`.
    fn wait(
        &mut self,
        t: &mut Term,
        what: &str,
        timeout: Duration,
        cond: impl Fn(&VirtualScreen) -> bool,
    ) -> bool {
        let end = Instant::now() + timeout;
        while Instant::now() < end {
            t.pump(Duration::from_millis(50));
            if cond(&t.screen) {
                return true;
            }
        }
        self.failures.push(format!(
            "{what}\n    tabs:   {}\n    status: {}",
            t.screen.row_text(0),
            t.screen.row_text(t.screen.rows - 1)
        ));
        false
    }

    /// Send `keys`, then wait for `cond`.
    fn press(
        &mut self,
        t: &mut Term,
        keys: &[u8],
        what: &str,
        cond: impl Fn(&VirtualScreen) -> bool,
    ) -> bool {
        t.send(keys);
        self.wait(t, what, Duration::from_secs(8), cond)
    }
}

fn tabs_show(s: &VirtualScreen, want: &str) -> bool {
    s.row_text(0).contains(want)
}

fn status_shows(s: &VirtualScreen, want: &str) -> bool {
    s.row_text(s.rows - 1).contains(want)
}

fn anywhere(s: &VirtualScreen, want: &str) -> bool {
    (0..s.rows).any(|r| s.row_text(r).contains(want))
}

/// The status line ends with the active tab and the number of tabs.
fn tab_position(s: &VirtualScreen, active: usize, total: usize) -> bool {
    s.row_text(s.rows - 1)
        .ends_with(&format!("  {active}/{total}"))
}

/// Whether the red band (top of page one) or the green one (bottom) shows
/// at screen pixel (x, y).
fn red_at(s: &VirtualScreen, x: usize, y: usize) -> bool {
    let p = s.pixel(x, y);
    p[0] > 150 && p[1] < 100 && p[2] < 100
}

fn green_at(s: &VirtualScreen, x: usize, y: usize) -> bool {
    let p = s.pixel(x, y);
    p[1] > 150 && p[0] < 100 && p[2] < 100
}

/// Every key in README.md's NORMAL-mode table, pressed in the pty harness,
/// with the effect it should have. Keys whose effect cannot be seen here
/// are listed in the verification report instead.
#[test]
fn normal_mode_keys_do_what_the_readme_says() {
    let two = "<!doctype html><title>keys two</title><h1>two</h1>".to_string();
    let (port, log) = serve_logged(vec![("/", KEYS_PAGE.to_string()), ("/two", two)]);
    let home = temp_home("keys");
    let one_url = format!("http://127.0.0.1:{port}/");
    let two_url = format!("http://127.0.0.1:{port}/two");
    let mut t = Term::spawn(&["--engine", "native", "--fps", "30", &one_url], &home);
    let mut c = Checks {
        failures: Vec::new(),
    };
    t.wait_for("page one", Duration::from_secs(20), |s| {
        tabs_show(s, "keys one") && status_shows(s, "NORMAL")
    });
    let gets = |path: &str| {
        log.lock()
            .unwrap()
            .iter()
            .filter(|r| r.starts_with(&format!("GET {path} ")))
            .count()
    };

    // scrolling: one wheel notch is 6 rows of 18 CSS px; the viewport is
    // 486 CSS px high, so d is 2 notches, Space 4
    for (keys, what, want) in [
        (&b"j"[..], "j scrolls down", "at 0,108"),
        (b"k", "k scrolls up", "at 0,0"),
        (b"\x1b[B", "Down scrolls down", "at 0,108"),
        (b"\x1b[A", "Up scrolls up", "at 0,0"),
        (b"l", "l scrolls right", "at 108,0"),
        (b"h", "h scrolls left", "at 0,0"),
        (b"\x1b[C", "Right scrolls right", "at 108,0"),
        (b"\x1b[D", "Left scrolls left", "at 0,0"),
        (b"d", "d scrolls half a page down", "at 0,216"),
        (b"u", "u scrolls half a page up", "at 0,0"),
        (b" ", "Space scrolls a page down", "at 0,432"),
        (b"\x1b[6~", "PgDn scrolls a page down", "at 0,864"),
        (b"\x1b[5~", "PgUp scrolls a page up", "at 0,432"),
    ] {
        c.press(&mut t, keys, what, |s| tabs_show(s, want));
    }
    // G and gg: the page moves (the bands show) and the page is told
    c.press(&mut t, b"G", "G shows the bottom of the page", |s| {
        green_at(s, 500, 560) && !red_at(s, 500, 60)
    });
    c.wait(
        &mut t,
        "G sends the page a scroll event (title 'at 0,5514')",
        Duration::from_secs(3),
        |s| tabs_show(s, "at 0,5514"),
    );
    c.press(&mut t, b"gg", "gg shows the top of the page", |s| {
        red_at(s, 500, 60) && !green_at(s, 500, 560)
    });
    c.wait(
        &mut t,
        "gg sends the page a scroll event (title 'at 0,0')",
        Duration::from_secs(3),
        |s| tabs_show(s, "at 0,0"),
    );

    // find in page: two matches
    c.press(&mut t, b"/", "/ opens the find prompt", |s| {
        status_shows(s, "FIND")
    });
    c.press(&mut t, b"findme", "typing finds 1 of 2", |s| {
        status_shows(s, "1/2  ")
    });
    c.press(&mut t, b"\r", "Enter closes the prompt", |s| {
        status_shows(s, "NORMAL") && status_shows(s, "1/2  ")
    });
    c.press(&mut t, b"n", "n goes to the next match", |s| {
        status_shows(s, "2/2  ")
    });
    c.press(&mut t, b"N", "N goes to the previous match", |s| {
        status_shows(s, "1/2  ")
    });
    c.press(&mut t, b"\x1b", "Esc ends the search", |s| {
        !status_shows(s, "1/2  ") && !status_shows(s, "2/2  ")
    });

    // zoom
    c.press(&mut t, b"+", "+ zooms in", |s| status_shows(s, "110%"));
    c.press(&mut t, b"+", "+ zooms in again", |s| {
        status_shows(s, "125%")
    });
    c.press(&mut t, b"-", "- zooms out", |s| status_shows(s, "110%"));
    c.press(&mut t, b"0", "0 resets the zoom", |s| {
        !status_shows(s, "110%") && !status_shows(s, "125%")
    });
    c.press(&mut t, b"-", "- below 100%", |s| status_shows(s, "90%"));
    c.press(&mut t, b"0", "0 resets it again", |s| {
        !status_shows(s, "90%")
    });

    // y copies the URL with OSC 52
    let start = t.raw.len();
    let mut osc52 = b"\x1b]52;c;".to_vec();
    cs_codec::base64::encode_into(one_url.as_bytes(), &mut osc52);
    c.press(&mut t, b"y", "y reports the copy", |s| {
        status_shows(s, "copied http://127.0.0.1")
    });
    if !contains(&t.raw[start..], &osc52) {
        c.failures
            .push("y did not send the URL in an OSC 52 sequence".into());
    }

    // bookmarks
    c.press(&mut t, b"B", "B bookmarks the page", |s| {
        status_shows(s, "bookmarked")
    });
    c.press(&mut t, b"b", "b lists the bookmarks", |s| {
        status_shows(s, "MENU") && (2..s.rows - 1).any(|r| s.row_text(r).contains(&one_url))
    });
    c.press(&mut t, b"\x1b", "Esc closes the list", |s| {
        status_shows(s, "NORMAL")
    });

    // the console, the other engine, insert mode, help
    c.press(&mut t, b"c", "c opens the console", |s| {
        status_shows(s, "CONSOLE")
    });
    c.press(&mut t, b"\x1b", "Esc closes the console", |s| {
        status_shows(s, "NORMAL")
    });
    c.press(&mut t, b"E", "E tries the other engine", |s| {
        status_shows(s, "not available in this build") || tab_position(s, 2, 2)
    });
    if cfg!(feature = "cef") {
        // with Chromium in the build, E opened the page in a Chromium tab;
        // close it, so the rest runs on the native tab as without Chromium
        c.press(&mut t, b"x", "x closes the Chromium tab", |s| {
            tab_position(s, 1, 1)
        });
    }
    c.press(&mut t, b"i", "i enters INSERT mode", |s| {
        status_shows(s, "INSERT")
    });
    c.press(&mut t, b"j", "in INSERT mode keys go to the page", |s| {
        tabs_show(s, "key j")
    });
    c.press(&mut t, b"\x1b", "Esc leaves INSERT mode", |s| {
        status_shows(s, "NORMAL")
    });
    c.press(&mut t, b"z", "an unbound key goes to the page", |s| {
        tabs_show(s, "key z")
    });
    c.press(&mut t, b"?", "? shows the help", |s| {
        status_shows(s, "HELP") && anywhere(s, "follow link by hint")
    });
    c.press(&mut t, b"\x1b", "a key closes the help", |s| {
        status_shows(s, "NORMAL") && !anywhere(s, "follow link by hint")
    });

    // reload: a new request each time
    let before = gets("/");
    c.press(&mut t, b"r", "r reloads", |s| tabs_show(s, "keys one"));
    c.wait(
        &mut t,
        "r fetched the page again",
        Duration::from_secs(5),
        |_| gets("/") > before,
    );
    let before = gets("/");
    c.press(&mut t, b"R", "R reloads", |s| tabs_show(s, "keys one"));
    c.wait(
        &mut t,
        "R fetched the page again",
        Duration::from_secs(5),
        |_| gets("/") > before,
    );

    // hints, back and forward
    t.pump(Duration::from_millis(300));
    c.press(&mut t, b"f", "f shows hint labels", |s| {
        status_shows(s, "HINT")
    });
    c.press(&mut t, b"a", "the hint follows the link", |s| {
        tabs_show(s, "keys two")
    });
    c.press(&mut t, b"H", "H goes back", |s| tabs_show(s, "keys one"));
    c.press(&mut t, b"L", "L goes forward", |s| tabs_show(s, "keys two"));
    c.press(&mut t, b"H", "H goes back again", |s| {
        tabs_show(s, "keys one")
    });

    // the URL bar
    c.press(&mut t, b"o", "o edits the URL here", |s| {
        status_shows(s, "URL") && s.row_text(1).contains(&one_url)
    });
    c.press(
        &mut t,
        format!("{two_url}\r").as_bytes(),
        "typing replaces the URL; Enter opens it",
        |s| tabs_show(s, "keys two") && tab_position(s, 1, 1),
    );
    c.press(&mut t, b"H", "back to page one", |s| {
        tabs_show(s, "keys one")
    });
    c.press(&mut t, b"ge", "ge edits the current URL", |s| {
        status_shows(s, "URL") && s.row_text(1).contains(&one_url)
    });
    c.press(&mut t, b"\x1b", "Esc leaves the URL bar", |s| {
        status_shows(s, "NORMAL")
    });

    // commands
    c.press(&mut t, b":", ": opens the command prompt", |s| {
        status_shows(s, "COMMAND")
    });
    c.press(&mut t, b"zoom 150\r", ":zoom 150", |s| {
        status_shows(s, "150%")
    });
    c.press(&mut t, b"0", "0 resets the zoom", |s| {
        !status_shows(s, "150%")
    });
    c.press(&mut t, b":protocol blocks\r", ":protocol blocks", |s| {
        status_shows(s, "blocks  ") && find_text(s, "findme and findme").is_some()
    });
    c.press(&mut t, b":protocol sixel\r", ":protocol sixel", |s| {
        status_shows(s, "sixel  ") && find_text(s, "findme").is_none()
    });
    c.press(&mut t, b":stats\r", ":stats on", |s| {
        status_shows(s, "NORMAL")
    });
    c.press(&mut t, b"j", ":stats shows the render statistics", |s| {
        status_shows(s, " tiles ")
    });
    c.press(&mut t, b":stats\rk", ":stats off", |s| {
        !status_shows(s, " tiles ")
    });
    c.press(
        &mut t,
        b":js document.title = 'from js'\r",
        ":js runs code in the page",
        |s| tabs_show(s, "from js") && status_shows(s, "CONSOLE"),
    );
    c.press(&mut t, b"\x1b", "Esc closes the console", |s| {
        status_shows(s, "NORMAL")
    });
    c.press(
        &mut t,
        format!(":open {two_url}\r").as_bytes(),
        ":open",
        |s| tabs_show(s, "keys two") && tab_position(s, 1, 1),
    );
    c.press(
        &mut t,
        format!(":tabopen {one_url}\r").as_bytes(),
        ":tabopen",
        |s| tabs_show(s, "keys one") && tab_position(s, 2, 2),
    );
    c.press(&mut t, b":engine native\r", ":engine native", |s| {
        tab_position(s, 3, 3)
    });
    c.press(
        &mut t,
        b":nosuch\r",
        "an unknown command is reported",
        |s| status_shows(s, "unknown command :nosuch"),
    );

    // new tabs from the URL bar, and switching between tabs
    c.press(
        &mut t,
        b"O",
        "O opens an empty URL bar for a new tab",
        |s| status_shows(s, "URL") && !s.row_text(1).contains("127.0.0.1"),
    );
    c.press(
        &mut t,
        format!("{two_url}\r").as_bytes(),
        "O opens the URL in a new tab",
        |s| tab_position(s, 4, 4),
    );
    c.press(&mut t, b"t", "t does the same", |s| status_shows(s, "URL"));
    c.press(
        &mut t,
        format!("{two_url}\r").as_bytes(),
        "t opens the URL in a new tab",
        |s| tab_position(s, 5, 5),
    );
    for (keys, what, active) in [
        (&b"J"[..], "J: next tab (wraps)", 1),
        (b"K", "K: previous tab (wraps)", 5),
        (b"gt", "gt: next tab", 1),
        (b"gT", "gT: previous tab", 5),
        (b"g2", "g2: tab 2", 2),
        (b"g9", "g9: the last tab", 5),
        (b"g1", "g1: tab 1", 1),
    ] {
        c.press(&mut t, keys, what, |s| tab_position(s, active, 5));
    }
    c.press(&mut t, b"x", "x closes the tab", |s| tab_position(s, 1, 4));
    c.press(&mut t, b"X", "X reopens it", |s| {
        tab_position(s, 2, 5) && tabs_show(s, "keys two")
    });
    c.press(&mut t, b"g1", "back to tab 1", |s| tab_position(s, 1, 5));
    c.press(&mut t, b"F", "F shows hint labels", |s| {
        status_shows(s, "HINT")
    });
    c.press(
        &mut t,
        b"a",
        "F's hint opens the link in a background tab",
        |s| tab_position(s, 1, 6) && status_shows(s, "opened in background"),
    );

    // Ctrl-Q quits even in INSERT mode
    t.send(b"i");
    c.wait(&mut t, "INSERT mode again", Duration::from_secs(5), |s| {
        status_shows(s, "INSERT")
    });
    t.send(b"\x11");
    if !t.wait_exit(Duration::from_secs(10)) {
        c.failures.push("Ctrl-Q did not quit".into());
    }
    assert!(
        c.failures.is_empty(),
        "{} key checks failed:\n{}",
        c.failures.len(),
        c.failures.join("\n")
    );
}

/// The other ways out: q in NORMAL mode and the :q command.
#[test]
fn q_and_colon_q_quit() {
    for (keys, how) in [(&b"q"[..], "q"), (b":q\r", ":q")] {
        let home = temp_home(&format!("quit-{}", how.len()));
        let mut t = Term::spawn(&["--engine", "native", "about:blank"], &home);
        t.wait_for("the browser", Duration::from_secs(20), |s| {
            s.row_text(s.rows - 1).contains("NORMAL")
        });
        t.send(keys);
        assert!(t.wait_exit(Duration::from_secs(10)), "{how} did not quit");
    }
}

/// The README's mouse actions, in the pty harness: wheel (and Shift for
/// sideways), double-click and drag reach the page; Shift+right-click
/// goes to the page, right-click opens cellsurf's menu; middle-click opens
/// a link in a new tab; tabs are switched by a click and closed by a
/// middle-click; `+` opens a new tab; the toolbar buttons and the URL bar;
/// the back and forward mouse buttons.
#[test]
fn mouse_actions_do_what_the_readme_says() {
    let two = "<!doctype html><title>keys two</title><h1>two</h1>".to_string();
    let (port, log) = serve_logged(vec![("/", KEYS_PAGE.to_string()), ("/two", two)]);
    let home = temp_home("mouse");
    let one_url = format!("http://127.0.0.1:{port}/");
    let mut t = Term::spawn(&["--engine", "native", "--fps", "30", &one_url], &home);
    let mut c = Checks {
        failures: Vec::new(),
    };
    t.wait_for("page one", Duration::from_secs(20), |s| {
        tabs_show(s, "keys one") && status_shows(s, "NORMAL")
    });
    // CSS px → screen px: 20/18 device px per CSS px, the viewport starts
    // at row 2 (40 px)
    let sc = CH as f32 / 18.0;
    let at = |x: f32, y: f32| ((x * sc) as u32, (40.0 + y * sc) as u32);
    let (lx, ly) = at(150.0, 20.0); // the link to page two
    let (bx, by) = at(500.0, 150.0); // the blue target box
    let cell = |col: u32, row: u32| (col * CW as u32 + 5, row * CH as u32 + 10);
    let press = |t: &mut Term, b: u32, (x, y): (u32, u32)| {
        t.mouse(b, x, y, true);
        t.mouse(b, x, y, false);
    };

    // the wheel scrolls the page; with Shift it scrolls sideways
    t.mouse(65, bx, by, true);
    c.wait(&mut t, "wheel down scrolls", Duration::from_secs(8), |s| {
        tabs_show(s, "at 0,108")
    });
    t.mouse(64, bx, by, true);
    c.wait(
        &mut t,
        "wheel up scrolls back",
        Duration::from_secs(8),
        |s| tabs_show(s, "at 0,0"),
    );
    t.mouse(65 | 4, bx, by, true);
    c.wait(
        &mut t,
        "Shift+wheel scrolls sideways",
        Duration::from_secs(8),
        |s| tabs_show(s, "at 108,0"),
    );
    t.mouse(64 | 4, bx, by, true);
    c.wait(&mut t, "and back", Duration::from_secs(8), |s| {
        tabs_show(s, "at 0,0")
    });

    // double-click and drag go to the page
    t.click(bx, by);
    t.click(bx, by);
    c.wait(&mut t, "double-click", Duration::from_secs(8), |s| {
        tabs_show(s, "dblclick")
    });
    t.pump(Duration::from_millis(600));
    t.mouse(0, bx, by, true);
    t.mouse(32, bx + 10, by + 5, true);
    t.mouse(32, bx + 20, by + 10, true);
    t.mouse(0, bx + 20, by + 10, false);
    c.wait(&mut t, "drag", Duration::from_secs(8), |s| {
        tabs_show(s, "drag")
    });

    // Shift+right-click is the page's; right-click opens cellsurf's menu
    press(&mut t, 2 | 4, (bx, by));
    c.wait(
        &mut t,
        "Shift+right-click reaches the page, and only the page",
        Duration::from_secs(8),
        |s| tabs_show(s, "contextmenu 2") && status_shows(s, "NORMAL") && !anywhere(s, "Reload"),
    );
    press(&mut t, 2, (bx, by));
    c.wait(
        &mut t,
        "right-click opens the menu",
        Duration::from_secs(8),
        |s| status_shows(s, "MENU") && anywhere(s, "Reload"),
    );
    c.press(&mut t, b"\x1b", "Esc closes the menu", |s| {
        status_shows(s, "NORMAL") && !anywhere(s, "Reload")
    });

    // middle-click on a link: a new background tab, exactly one
    press(&mut t, 1, (lx, ly));
    c.wait(
        &mut t,
        "middle-click opens the link in a background tab",
        Duration::from_secs(8),
        |s| tab_position(s, 1, 2),
    );
    t.pump(Duration::from_millis(500));
    c.wait(&mut t, "only one tab opened", Duration::from_secs(1), |s| {
        tab_position(s, 1, 2)
    });

    // the tab strip: 2 tabs of 32 columns each, then the `+`
    press(&mut t, 0, cell(40, 0));
    c.wait(&mut t, "click on tab 2", Duration::from_secs(8), |s| {
        tab_position(s, 2, 2) && tabs_show(s, "keys two")
    });
    press(&mut t, 0, cell(5, 0));
    c.wait(&mut t, "click on tab 1", Duration::from_secs(8), |s| {
        tab_position(s, 1, 2)
    });
    press(&mut t, 1, cell(40, 0));
    c.wait(
        &mut t,
        "middle-click on tab 2 closes it",
        Duration::from_secs(8),
        |s| tab_position(s, 1, 1),
    );
    press(&mut t, 0, cell(33, 0));
    c.wait(
        &mut t,
        "the + opens the URL bar for a new tab",
        Duration::from_secs(8),
        |s| status_shows(s, "URL") && !s.row_text(1).contains("127.0.0.1"),
    );
    c.press(&mut t, b"\x1b", "Esc", |s| status_shows(s, "NORMAL"));

    // clicking the URL edits it
    press(&mut t, 0, cell(30, 1));
    c.wait(&mut t, "click on the URL", Duration::from_secs(8), |s| {
        status_shows(s, "URL") && s.row_text(1).contains(&one_url)
    });
    c.press(&mut t, b"\x1b", "Esc", |s| status_shows(s, "NORMAL"));

    // the toolbar: back, forward, reload, home, engine
    t.click(lx, ly);
    c.wait(
        &mut t,
        "a click follows the link",
        Duration::from_secs(8),
        |s| tabs_show(s, "keys two"),
    );
    press(&mut t, 0, cell(1, 1));
    c.wait(&mut t, "◀ goes back", Duration::from_secs(8), |s| {
        tabs_show(s, "keys one")
    });
    press(&mut t, 0, cell(4, 1));
    c.wait(&mut t, "▶ goes forward", Duration::from_secs(8), |s| {
        tabs_show(s, "keys two")
    });
    press(&mut t, 0, cell(1, 1));
    c.wait(&mut t, "◀ again", Duration::from_secs(8), |s| {
        tabs_show(s, "keys one")
    });
    let gets = || {
        log.lock()
            .unwrap()
            .iter()
            .filter(|r| r.starts_with("GET / "))
            .count()
    };
    let before = gets();
    t.pump(Duration::from_millis(300));
    press(&mut t, 0, cell(7, 1));
    c.wait(&mut t, "⟳ reloads", Duration::from_secs(8), |_| {
        gets() > before
    });
    c.wait(&mut t, "page one again", Duration::from_secs(8), |s| {
        tabs_show(s, "keys one")
    });
    press(&mut t, 0, cell(10, 1));
    c.wait(
        &mut t,
        "⌂ opens the start page",
        Duration::from_secs(8),
        |s| tabs_show(s, "cellsurf"),
    );
    press(&mut t, 0, cell(96, 1));
    c.wait(
        &mut t,
        "the engine tag opens the other engine",
        Duration::from_secs(8),
        |s| status_shows(s, "not available in this build") || tab_position(s, 2, 2),
    );
    if cfg!(feature = "cef") {
        // with Chromium in the build that opened a Chromium tab; close it,
        // so the rest runs on the native tab as without Chromium
        t.send(b"x");
        c.wait(
            &mut t,
            "x closes the Chromium tab",
            Duration::from_secs(8),
            |s| tab_position(s, 1, 1),
        );
    }

    // the back and forward mouse buttons
    t.send(b"H");
    c.wait(&mut t, "back on page one", Duration::from_secs(8), |s| {
        tabs_show(s, "keys one")
    });
    t.pump(Duration::from_millis(300));
    t.click(lx, ly);
    c.wait(&mut t, "on page two", Duration::from_secs(8), |s| {
        tabs_show(s, "keys two")
    });
    press(&mut t, 128, (bx, by));
    c.wait(
        &mut t,
        "the back mouse button goes back",
        Duration::from_secs(8),
        |s| tabs_show(s, "keys one"),
    );
    press(&mut t, 129, (bx, by));
    c.wait(
        &mut t,
        "the forward mouse button goes forward",
        Duration::from_secs(8),
        |s| tabs_show(s, "keys two"),
    );

    t.send(b"q");
    if !t.wait_exit(Duration::from_secs(10)) {
        c.failures.push("q did not quit".into());
    }
    assert!(
        c.failures.is_empty(),
        "{} mouse checks failed:\n{}",
        c.failures.len(),
        c.failures.join("\n")
    );
}

/// The zoom given on the command line or in the config file follows the
/// rules of `:zoom`: a number over 10 is a percentage, and the result stays
/// within 25 % to 500 %; a value that is not a number is ignored.
#[test]
fn initial_zoom_follows_the_zoom_command() {
    let mut c = Checks {
        failures: Vec::new(),
    };
    // (option, config line, what the status line shows, after `+`)
    for (i, (option, config, shown, after_plus)) in [
        (Some("125"), None, "125%", "150%"),
        (Some("-1"), None, "25%", "33%"),
        (Some("1e9"), None, "500%", "500%"),
        (Some("nan"), None, "", "110%"),
        (None, Some("zoom = 150"), "150%", "175%"),
        (None, Some("zoom = 0.5"), "50%", "67%"),
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("{option:?} {config:?}");
        let home = temp_home(&format!("zoom-{i}"));
        if let Some(line) = config {
            std::fs::write(home.join("config"), format!("{line}\n")).unwrap();
        }
        let mut args = vec!["--engine", "native"];
        if let Some(z) = option {
            args.extend(["--zoom", z]);
        }
        args.push("about:blank");
        let mut t = Term::spawn(&args, &home);
        t.wait_for("the browser", Duration::from_secs(20), |s| {
            status_shows(s, "NORMAL")
        });
        t.pump(Duration::from_millis(300));
        let zoom_shown = |s: &VirtualScreen, want: &str| {
            let status = s.row_text(s.rows - 1);
            if want.is_empty() {
                !status.contains('%')
            } else {
                status.contains(&format!("  {want}  "))
            }
        };
        c.wait(
            &mut t,
            &format!("{name}: the status line shows {shown:?}"),
            Duration::from_secs(5),
            |s| zoom_shown(s, shown),
        );
        c.press(
            &mut t,
            b"+",
            &format!("{name}: + gives {after_plus}"),
            |s| zoom_shown(s, after_plus),
        );
        t.send(b"q");
        if !t.wait_exit(Duration::from_secs(10)) {
            c.failures.push(format!("{name}: q did not quit"));
        }
    }
    assert!(
        c.failures.is_empty(),
        "{} zoom checks failed:\n{}",
        c.failures.len(),
        c.failures.join("\n")
    );
}

/// The home page of the config test: a 100 x 100 CSS px red box at the top
/// left, and a script that would rename the page.
const CONFIG_HOME: &str = r#"<!doctype html><title>config home</title>
<body style="margin:0;background:rgb(255,255,255)">
<div style="position:absolute;left:0;top:0;width:100px;height:100px;background:rgb(255,0,0)"></div>
<script>document.title = 'script ran';</script>"#;

/// A grey ramp: colours between the palette's, which Sixel dithers.
const RAMP_PAGE: &str = r#"<!doctype html><title>ramp page</title>
<body style="margin:0"><div style="height:2000px;background:linear-gradient(to right, rgb(0,0,0), rgb(255,255,255))"></div>"#;

/// A page that repaints every 50 ms, to count frames.
const BUSY_PAGE: &str = r#"<!doctype html><title>busy page</title>
<body style="margin:0"><div id=b style="width:300px;height:300px;background:rgb(0,0,255)"></div>
<script>var n = 0; setInterval(function () { n++; document.getElementById('b').style.background = n % 2 ? 'rgb(255,0,0)' : 'rgb(0,0,255)'; }, 50);</script>"#;

/// Start cellsurf with `config` as ~/.cellsurf/config and no URL.
fn with_config(name: &str, config: &str, args: &[&str]) -> (Term, std::path::PathBuf) {
    let home = temp_home(name);
    std::fs::write(home.join("config"), config).unwrap();
    let t = Term::spawn(args, &home);
    (t, home)
}

/// Bytes of Sixel images in `raw`.
fn sixel_bytes(raw: &[u8]) -> usize {
    let mut total = 0;
    let mut i = 0;
    while let Some(start) = raw[i..].windows(8).position(|w| w == b"\x1bP0;1;0q") {
        let from = i + start;
        let end = raw[from..]
            .windows(2)
            .position(|w| w == b"\x1b\\")
            .map_or(raw.len(), |e| from + e + 2);
        total += end - from;
        i = end;
    }
    total
}

/// Every key of the README's example config, written the way the README
/// writes it (comments after the values): each takes effect, and the log
/// has no complaint about the file.
#[test]
fn config_file_keys_take_effect() {
    let (port, _) = serve_logged(vec![
        ("/home", CONFIG_HOME.to_string()),
        ("/busy", BUSY_PAGE.to_string()),
        ("/ramp", RAMP_PAGE.to_string()),
    ]);
    let home_url = format!("http://127.0.0.1:{port}/home");
    let mut c = Checks {
        failures: Vec::new(),
    };
    let config = |protocol: &str, dither: &str| {
        format!(
            "engine = native       # or cef\n\
             protocol = {protocol}     # force a protocol: kitty, sixel, iterm2 or blocks\n\
             javascript = false    # native engine: don't run page scripts\n\
             fps = 30\n\
             zoom = 1.25\n\
             scale = 1.5           # device pixels per CSS pixel (default: cell height / 18)\n\
             homepage = {home_url}\n\
             dither = {dither}\n"
        )
    };

    // all keys, half-blocks
    let (mut t, home) = with_config("config-all", &config("blocks", "true"), &[]);
    c.wait(
        &mut t,
        "homepage opens, and its script does not run (javascript = false)",
        Duration::from_secs(20),
        |s| tabs_show(s, "config home") && !tabs_show(s, "script ran"),
    );
    c.wait(&mut t, "engine = native", Duration::from_secs(5), |s| {
        tabs_show(s, "1ⁿ:")
    });
    c.wait(
        &mut t,
        "protocol = blocks and zoom = 1.25",
        Duration::from_secs(5),
        |s| status_shows(s, "125%  blocks  1/1"),
    );
    // scale 1.5 × zoom 1.25: the box is 187.5 px wide and tall (at the
    // default scale of 20/18 it would be 139); the viewport starts at y 40
    c.wait(
        &mut t,
        "scale = 1.5: the box ends between x 180 and 190",
        Duration::from_secs(5),
        |s| red_at(s, 175, 150) && !red_at(s, 205, 150) && red_at(s, 50, 215),
    );
    t.send(b"q");
    if !t.wait_exit(Duration::from_secs(10)) {
        c.failures.push("q did not quit".into());
    }
    let log = std::fs::read_to_string(home.join("cellsurf.log")).unwrap_or_default();
    for word in ["unknown", "invalid", "config"] {
        if log.to_lowercase().contains(word) {
            c.failures
                .push(format!("the log mentions {word:?}:\n{log}"));
        }
    }

    // dither = false against dither = true, under Sixel
    let ramp = format!("http://127.0.0.1:{port}/ramp");
    let mut sizes = Vec::new();
    for dither in ["false", "true"] {
        let (mut t, _) = with_config(
            &format!("config-dither-{dither}"),
            &config("sixel", dither),
            &[&ramp],
        );
        c.wait(
            &mut t,
            &format!("dither = {dither}: page drawn"),
            Duration::from_secs(20),
            |s| tabs_show(s, "ramp page") && s.pixel(990, 300)[3] == 255,
        );
        // the rest of the picture, however slowly it arrives
        let until = Instant::now() + Duration::from_secs(20);
        let mut had = 0;
        while had < t.raw.len() && Instant::now() < until {
            had = t.raw.len();
            t.pump(Duration::from_millis(500));
        }
        sizes.push(sixel_bytes(&t.raw));
        t.send(b"q");
        t.wait_exit(Duration::from_secs(10));
    }
    if sizes[0] * 2 > sizes[1] {
        c.failures.push(format!(
            "dither = false sent {} bytes of Sixel, dither = true {}",
            sizes[0], sizes[1]
        ));
    }

    // engine = cef in a build without Chromium: the key is read, and refused
    if !cfg!(feature = "cef") {
        let (mut t, _) = with_config("config-cef", "engine = cef\n", &[]);
        let done = t.wait_exit(Duration::from_secs(10));
        if !done || !contains(&t.raw, b"engine 'cef' is not available in this build") {
            c.failures
                .push("engine = cef was not read (no error in a native-only build)".into());
        }
    }

    // the command line wins over the config file
    let busy = format!("http://127.0.0.1:{port}/busy");
    let (mut t, _) = with_config(
        "config-fps",
        "fps = 30\nengine = native\n",
        &["--fps", "1", &busy],
    );
    t.wait_for("the busy page", Duration::from_secs(20), |s| {
        tabs_show(s, "busy page")
    });
    let start = t.raw.len();
    t.pump(Duration::from_secs(3));
    let frames = t.raw[start..]
        .windows(8)
        .filter(|w| *w == b"\x1b[?2026h")
        .count();
    if frames > 8 {
        c.failures.push(format!(
            "--fps 1 with fps = 30 in the config: {frames} frames in 3 s"
        ));
    }
    t.send(b"q");
    t.wait_exit(Duration::from_secs(10));

    assert!(
        c.failures.is_empty(),
        "{} config checks failed:\n{}",
        c.failures.len(),
        c.failures.join("\n")
    );
}

/// cellsurf shows the page's title in the terminal's window title (OSC 2).
/// It saves the user's title first (`CSI 22;2 t`, xterm's title stack) and
/// puts it back when it leaves (`CSI 23;2 t`), after its last OSC 2.
#[test]
fn the_window_title_is_given_back_on_exit() {
    let page = "<!doctype html><title>titled page</title><p>title".to_string();
    let port = serve(vec![("/", page)]);
    let home = temp_home("title");
    let url = format!("http://127.0.0.1:{port}/");
    let mut t = Term::spawn(&["--engine", "native", &url], &home);
    t.wait_for("the page", Duration::from_secs(20), |s| {
        s.row_text(0).contains("titled page")
    });
    t.send(b"q");
    assert!(t.wait_exit(Duration::from_secs(10)), "q did not quit");
    t.pump(Duration::from_millis(200));
    let raw = &t.raw;
    let first = |needle: &[u8]| raw.windows(needle.len()).position(|w| w == needle);
    let last = |needle: &[u8]| raw.windows(needle.len()).rposition(|w| w == needle);
    let set = first(b"\x1b]2;").expect("the window title was set");
    assert!(
        contains(&t.raw[..set], b"\x1b[22;2t"),
        "the user's window title was not saved before the first OSC 2"
    );
    let set_last = last(b"\x1b]2;").unwrap();
    assert!(
        contains(&t.raw[set_last..], b"\x1b[23;2t"),
        "the user's window title was not given back after the last OSC 2"
    );
}

/// Matrix gap G8: with `--temp-profile` a native page's localStorage and
/// cookies stay in memory; without it, they are written under the profile.
#[test]
fn temp_profile_keeps_native_storage_off_the_disk() {
    let page = "<!doctype html><script>localStorage.setItem('k', 'v'); \
                document.cookie = 'kept=1; Max-Age=3600'; document.cookie = 'gone=1'</script>";
    let port = serve(vec![("/", page.to_string())]);
    let url = format!("http://127.0.0.1:{port}/");
    let home = temp_home("temp-profile");
    let storage = home.join(".cellsurf/native/storage");
    let cookies = home.join(".cellsurf/native/cookies");
    let run = |temp: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cellsurf"));
        cmd.args(["--engine", "native", "--size", "200x100", "--dump-png"])
            .arg(home.join("out.png"));
        if temp {
            cmd.arg("--temp-profile");
        }
        let out = cmd
            .arg(&url)
            // no downloads of block lists in tests
            .env("CELLSURF_BLOCK_LISTS", "")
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
    assert!(!cookies.exists(), "--temp-profile wrote {cookies:?}");
    run(false);
    let text = std::fs::read_to_string(&cookies).unwrap_or_default();
    assert!(
        text.contains("kept\t1") && !text.contains("gone"),
        "{cookies:?}: {text:?}"
    );
    let file = storage.join(format!("http%3A%2F%2F127.0.0.1%3A{port}.tsv"));
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    assert!(text.contains("k\tv"), "{file:?}: {text:?}");
    let _ = std::fs::remove_dir_all(&home);
}

/// The box the demo draws around the pointer (centre at `x`, `y` of the
/// viewport's pixels) is there.
fn demo_box_at(s: &VirtualScreen, x: usize, y: usize) -> bool {
    s.pixel(x, y) == [255, 255, 255, 255] && s.pixel(x + 20, y + 10) == [255, 255, 255, 255]
}

/// The font size changes: the same window has other cells. The kernel tells
/// the new pixel size; a terminal that leaves it 0 is asked again.
#[test]
fn a_font_change_moves_the_cell_size() {
    for kernel_knows in [true, false] {
        let home = temp_home("fontsize");
        let mut t = Term::spawn_as(Profile::Kitty, &["--demo"], &home, &[]);
        t.wait_for("10x20 cells", Duration::from_secs(10), |s| {
            s.row_text(0).contains("cell 10x20")
        });
        let ws = libc::winsize {
            ws_row: 20,
            ws_col: 50,
            ws_xpixel: if kernel_knows { 1000 } else { 0 },
            ws_ypixel: if kernel_knows { 600 } else { 0 },
        };
        let fd = std::os::fd::AsRawFd::as_raw_fd(&t.master);
        let asked = t.raw.len();
        assert_eq!(unsafe { libc::ioctl(fd, libc::TIOCSWINSZ as _, &ws) }, 0);
        t.screen = VirtualScreen::new(50, 20, 20, 30);
        if !kernel_knows {
            t.wait_for("the new grid", Duration::from_secs(5), |s| {
                s.row_text(0).contains("cell 10x20")
            });
            assert!(contains(&t.raw[asked..], b"\x1b[16t"), "asked again");
            t.send(b"\x1b[6;30;20t");
        }
        t.wait_for("20x30 cells", Duration::from_secs(5), |s| {
            s.row_text(0).contains("cell 20x30")
        });
        t.mouse(35, 500, 330, true);
        t.wait_for("the box under the pointer", Duration::from_secs(5), |s| {
            demo_box_at(s, 500, 330)
        });
    }
}

/// `--cell` changes the picture's resolution, not where the pointer is.
#[test]
fn a_forced_cell_size_keeps_the_mouse_in_place() {
    let home = temp_home("cellmouse");
    let mut t = Term::spawn_as(Profile::Kitty, &["--demo", "--cell", "20x40"], &home, &[]);
    t.wait_for("20x40 cells", Duration::from_secs(10), |s| {
        s.row_text(0).contains("cell 20x40")
    });
    t.mouse(35, 505, 330, true);
    t.wait_for("cell 50,16", Duration::from_secs(5), |s| {
        s.row_text(ROWS as usize - 1).contains("cell 50,16")
    });
    // the 80x60 box is half as big on the screen
    assert_eq!(t.screen.pixel(505, 330), [255, 255, 255, 255]);
    assert_ne!(t.screen.pixel(530, 330), [255, 255, 255, 255]);
}

/// Answers that miss the probe's deadline still pick the protocol, unless
/// the user did.
#[test]
fn late_answers_still_pick_the_protocol() {
    for (args, want) in [
        (&["--demo"][..], "sixel"),
        (&["--demo", "--protocol", "blocks"][..], "blocks"),
    ] {
        let home = temp_home("late");
        let mut t = Term::spawn_as(Profile::Slow, args, &home, &[]);
        t.wait_for("half-blocks meanwhile", Duration::from_secs(10), |s| {
            s.row_text(0).contains("blocks")
        });
        t.answer();
        t.pump(Duration::from_millis(500));
        t.wait_for(want, Duration::from_secs(10), |s| {
            s.row_text(0).contains(want)
        });
    }
}

/// Mouse reports sent before the terminal has turned them off are read by
/// cellsurf, not left for the shell.
#[test]
fn mouse_reports_do_not_leak_to_the_shell_on_exit() {
    let home = temp_home("leak");
    let mut t = Term::spawn_as(Profile::Kitty, &["--demo"], &home, &[]);
    t.wait_for("demo", Duration::from_secs(10), |s| {
        s.row_text(0).contains("cellsurf demo")
    });
    // keep the slave side open, as the shell does
    let name = unsafe {
        let fd = std::os::fd::AsRawFd::as_raw_fd(&t.master);
        std::ffi::CStr::from_ptr(libc::ptsname(fd))
            .to_str()
            .unwrap()
            .to_string()
    };
    let mut shell = std::fs::OpenOptions::new();
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut shell, libc::O_NOCTTY | libc::O_NONBLOCK);
    let mut shell = shell.read(true).open(name).unwrap();
    t.profile = Profile::Slow; // the test answers
    t.send(b"q");
    let end = Instant::now() + Duration::from_secs(5);
    while !contains(&t.raw, b"\x1b[?1049l\x1b[c") {
        assert!(
            Instant::now() < end,
            "no DA1 query after the leave sequence"
        );
        t.pump(Duration::from_millis(10));
    }
    // still on their way when the terminal stops reporting
    for x in 0..50 {
        t.mouse(35, 100 + x, 200, true);
    }
    t.send(b"\x1b[?62c");
    assert!(t.wait_exit(Duration::from_secs(5)));
    let mut left = [0u8; 64];
    let n = shell.read(&mut left).unwrap_or(0);
    assert_eq!(&left[..n], b"", "left for the shell");
}

/// A drag that leaves the page goes on, and its release ends it; a press on
/// the toolbar or a menu never becomes a release on the page.
#[test]
fn drags_and_releases_outside_the_page() {
    let page = "<title>p</title><style>body{margin:0;background:#fff}</style><script>\
        const seen = [];\
        for (const t of ['mousedown','mousemove','mouseup'])\
          document.addEventListener(t, e => {\
            if (t != 'mousemove' || e.buttons) seen.push(t[5] + Math.round(e.clientY));\
            document.title = seen.join(' ');\
          });</script>";
    let port = serve(vec![("/", page.to_string())]);
    let home = temp_home("drag");
    let url = format!("http://127.0.0.1:{port}/");
    let mut t = Term::spawn_as(Profile::Kitty, &["--engine", "native", &url], &home, &[]);
    let title = |t: &mut Term, want: &str| {
        t.wait_for(want, Duration::from_secs(10), |s| {
            s.row_text(0).contains(want)
        });
    };
    title(&mut t, "p");
    t.wait_for("the page", Duration::from_secs(10), |s| {
        s.pixel(500, 300) == [255, 255, 255, 255]
    });
    // the viewport starts at pixel 40, and a CSS pixel is 10/9 of a cell's:
    // press at 90, drag to the toolbar
    t.mouse(0, 500, 140, true);
    t.mouse(32, 500, 10, true);
    t.mouse(0, 500, 10, false);
    title(&mut t, "d90 m-27 u-27");
    // the button is up: moving is no drag
    t.mouse(35, 500, 200, true);
    // a press and release on the toolbar stay there
    t.mouse(0, 700, 5, true);
    t.mouse(0, 700, 200, false);
    // kitty: the pointer left the window
    t.mouse(256 + 35, 0, 0, true);
    t.mouse(0, 500, 90, true);
    t.mouse(0, 500, 90, false);
    title(&mut t, "d90 m-27 u-27 d45 u45");
}

/// A page can't fill the window with tabs or dialogs, close the user's tab
/// or ask something over another page.
#[test]
fn a_page_cannot_take_over_the_window() {
    let home = temp_home("takeover");
    let port = serve(vec![
        (
            "/",
            r##"<!doctype html><title>grabby</title><body style="margin:0"><script>
window.close();
for (let i = 0; i < 5; i++) window.open('/pop#load' + i);
</script><div style="height:200px;background:#0a0" onclick="window.open('/pop#a');window.open('/pop#b')">two</div>
<div style="height:200px;background:#00a" onclick="for (let i = 0; i < 500; i++) alert('again ' + i)">loop</div>"##
                .to_string(),
        ),
        (
            "/pop",
            "<!doctype html><title>popped</title><script>setTimeout(() => alert('from behind'), 1500)</script>"
                .to_string(),
        ),
    ]);
    let url = format!("http://127.0.0.1:{port}/");
    let mut t = Term::spawn(&["--engine", "native", &url], &home);
    let s10 = Duration::from_secs(10);
    let last = ROWS as usize - 1;
    t.wait_for("the pop-ups being blocked", s10, |s| {
        s.row_text(last).contains("blocked a pop-up")
    });
    t.pump(Duration::from_millis(500));
    assert!(tab_position(&t.screen, 1, 1), "{}", t.screen.row_text(last));
    // a click opens one tab, however many the page asks for
    t.click(100, 100);
    t.wait_for("one new tab", s10, |s| {
        tab_position(s, 2, 2) && tabs_show(s, "popped")
    });
    // back on the first tab: the other one's alert has to wait
    t.send(b"K");
    t.wait_for("the first tab", s10, |s| tab_position(s, 1, 2));
    t.wait_for("a note about the other tab", s10, |s| {
        s.row_text(last).contains("tab 2") && s.row_text(last).contains("asking")
    });
    assert!(!anywhere(&t.screen, "from behind"), "over another page");
    t.send(b"J");
    t.wait_for("its alert, once it is shown", s10, |s| {
        anywhere(s, "from behind") && anywhere(s, &format!("Alert — http://127.0.0.1:{port}"))
    });
    t.send(b"\r");
    t.wait_for("the alert to go", s10, |s| !anywhere(s, "from behind"));
    // the user can stop a loop of alerts
    t.send(b"K");
    t.wait_for("the first tab again", s10, |s| tab_position(s, 1, 2));
    t.click(100, 300);
    t.wait_for("the first alert", s10, |s| anywhere(s, "again 0"));
    t.send(b"\r");
    t.wait_for("the second, with a way out", s10, |s| {
        anywhere(s, "again 1") && anywhere(s, "No more from this site")
    });
    t.send(b"x");
    t.wait_for("quiet", s10, |s| {
        !anywhere(s, "again") && s.row_text(last).contains("NORMAL")
    });
    t.click(100, 300);
    t.pump(Duration::from_millis(700));
    assert!(!anywhere(&t.screen, "again"), "dialogs came back");
    t.send(b"q");
    assert!(t.wait_exit(Duration::from_secs(5)));
}

/// What the browser keeps about its user is for the user alone.
#[test]
fn the_profile_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let home = temp_home("private");
    let dir = home.join(".cellsurf");
    let png = home.join("out.png");
    let run = || {
        let out = Command::new(env!("CARGO_BIN_EXE_cellsurf"))
            .args(["--engine", "native", "--wait", "10", "--dump-png"])
            .arg(&png)
            .arg("about:blank")
            .env("HOME", &home)
            .env_remove("CELLSURF_HOME")
            .env("CELLSURF_BLOCK_LISTS", "")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777
    };
    assert_eq!(run(), 0o700, "a new directory");
    std::fs::set_permissions(&dir, PermissionsExt::from_mode(0o755)).unwrap();
    assert_eq!(run(), 0o700, "one an earlier version made");
    std::fs::remove_dir_all(&home).unwrap();
}

/// What the terminal was told to put on its clipboard, in order.
fn clipboard(raw: &[u8]) -> Vec<String> {
    let start = b"\x1b]52;c;";
    let at = (0..raw.len()).filter(|&i| raw[i..].starts_with(start));
    at.filter_map(|i| {
        let rest = &raw[i + start.len()..];
        let end = rest.iter().position(|&b| b == 0x1b || b == 0x07)?;
        let text = cs_codec::base64::decode(&rest[..end])?;
        Some(String::from_utf8(text).expect("UTF-8"))
    })
    .collect()
}

/// Select across elements by dragging, by double-click and with the keys,
/// copy in every way there is, and edit rich text; in one graphics mode.
fn select_and_copy(engine: &str, mode: &str, profile: Profile, display: Option<&str>) {
    let page = r#"<!doctype html><title>start</title>
<body style="margin:0;font:20px/40px monospace;background:white;color:black">
<div>first <b>bold</b> line</div>
<div>second <i>line</i></div>
<button style="font:inherit" onclick="navigator.clipboard.writeText('from the button')">copy-it</button>
<div id=rich contenteditable style="width:300px">rich <b>text</b></div>
<div oncopy="event.clipboardData.setData('text/plain','from the listener');event.preventDefault()">listener</div>
<button style="font:inherit" onclick="flood()">flood-it</button>
<script>
navigator.clipboard.writeText('stolen').catch(() => {});
const done = t => document.title = t;
// (for 2 of the 5 seconds that Chromium gives a page after a click: how many
// copies fit depends on the system's clipboard)
async function flood() {
  const end = performance.now() + 2000;
  let n = 0;
  while (n < 10000 && performance.now() < end) {
    const some = [];
    for (let i = 0; i < 100; i++) some.push(navigator.clipboard.writeText('flood ' + n++));
    await Promise.all(some);
  }
  done('last ' + (n - 1));
}
READ ? navigator.clipboard.readText().then(t => done('read ' + t), () => done('ready')) : done('ready');
</script>"#;
    // (reading in Chromium is a permission, which it asks for in its own way)
    let page = page.replace("READ", if engine == "native" { "1" } else { "0" });
    let port = serve(vec![("/", page)]);
    let home = temp_home(&format!("copy-{engine}-{mode}{}", display.is_some()));
    let headless = match display {
        Some(_) => "--no-headless",
        None => "--headless",
    };
    let url = format!("http://127.0.0.1:{port}/");
    #[rustfmt::skip]
    let args = ["--engine", engine, "--protocol", mode, headless, "--temp-profile", "--scale", "1", &url];
    let mut env = vec![("COLORTERM", "truecolor")];
    env.extend(display.map(|d| ("DISPLAY", d)));
    let mut t = Term::spawn_as(profile, &args, &home, &env);
    let text_mode = mode == "blocks";
    t.wait_for("the page", Duration::from_secs(30), |s| {
        s.row_text(0).contains("ready") && (!text_mode || find_text(s, "listener").is_some())
    });
    t.pump(Duration::from_millis(500));
    // the middle of a word on a line of the page: where the text is drawn in
    // text mode, else by its place (characters are 12 CSS pixels wide)
    let sc = CH as f32 / 18.0;
    let place = |t: &Term, word: &str, line: u32, col: f32| match text_mode {
        true => find_text(&t.screen, word).unwrap_or_else(|| panic!("no {word}")),
        false => {
            let (x, y) = (col * 12.0 * sc, (line as f32 * 40.0 + 20.0) * sc);
            (x as u32, 40 + y as u32)
        }
    };
    let what = format!("{engine}, {mode}");
    let copied = |t: &mut Term, want: &str, how: &str| {
        let end = Instant::now() + Duration::from_secs(10);
        let words = |s: &String| s.split_whitespace().collect::<Vec<_>>().join(" ");
        while clipboard(&t.raw).last().map(words).as_deref() != Some(want) {
            if Instant::now() > end {
                let _ = std::fs::write(std::env::temp_dir().join("copy.png"), t.screen.to_png());
                panic!("{what}: {how}: {want:?} not in {:?}", clipboard(&t.raw));
            }
            t.pump(Duration::from_millis(50));
        }
    };

    // drag from the start of the first line past the end of the second
    let first = place(&t, "first", 0, 2.5);
    let second = place(&t, "second", 1, 3.0);
    let probe = (30, first.1 as usize - 6);
    let before = t.screen.pixel(probe.0, probe.1);
    let drawn = t.raw.len();
    t.mouse(35, 1, first.1, true);
    t.mouse(0, 1, first.1, true);
    t.pump(Duration::from_millis(100));
    for x in [100, 200, 400] {
        t.mouse(32, x, second.1, true);
        t.pump(Duration::from_millis(50));
    }
    t.mouse(0, 400, second.1, false);
    // black text on white is reversed in text mode, else it gets a background
    let shown = |t: &Term| match text_mode {
        true => contains(&t.raw[drawn..], b"48;2;0;0;0"),
        false => t.screen.pixel(probe.0, probe.1) != before,
    };
    let end = Instant::now() + Duration::from_secs(10);
    while !shown(&t) {
        assert!(Instant::now() < end, "{what}: no selection drawn");
        t.pump(Duration::from_millis(50));
    }
    t.pump(Duration::from_millis(300));
    t.send(b"y");
    copied(&mut t, "first bold line second line", "drag, y");

    // a double-click selects the word
    let (x, y) = place(&t, "bold", 0, 8.0);
    t.click(x, y);
    t.click(x, y);
    t.pump(Duration::from_millis(500));
    t.send(b"y");
    copied(&mut t, "bold", "double-click, y");

    // `y` copies what is selected, whatever the page's listener would say
    let (x, y) = place(&t, "listener", 4, 4.0);
    t.pump(Duration::from_millis(500));
    t.click(x, y);
    t.click(x, y);
    t.pump(Duration::from_millis(500));
    t.send(b"y");
    copied(&mut t, "listener", "double-click, y");

    // the keyboard: to the top, a word, and the rest of the line
    let select = |s: &VirtualScreen| s.row_text(ROWS as usize - 1).contains("SELECT");
    t.send(b"v");
    t.wait_for("SELECT mode", Duration::from_secs(5), select);
    for keys in [" ", "g", "v", "w"] {
        t.send(keys.as_bytes());
        t.pump(Duration::from_millis(200));
    }
    t.send(b"y");
    copied(&mut t, "first", "v g v w y");
    t.send(b"v");
    t.wait_for("SELECT mode", Duration::from_secs(5), select);
    for keys in ["g", "v", "$", "j", "$"] {
        t.send(keys.as_bytes());
        t.pump(Duration::from_millis(200));
    }
    t.send(b"y");
    copied(&mut t, "first bold line second line", "v g v $ j $ y");
    t.wait_for("NORMAL mode after y", Duration::from_secs(5), |s| {
        s.row_text(ROWS as usize - 1).contains("NORMAL")
    });

    // the page's Copy button
    let (x, y) = place(&t, "copy-it", 2, 3.0);
    t.click(x, y);
    copied(&mut t, "from the button", "Copy button");

    // a page that copies in a loop is slowed down, and the last copy wins
    let before = clipboard(&t.raw).len();
    let clicked = Instant::now();
    let (x, y) = place(&t, "flood-it", 5, 4.0);
    t.click(x, y);
    let last = |s: &VirtualScreen| -> Option<u32> {
        let row = s.row_text(0);
        let n = row.split("last ").nth(1)?;
        n.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
    };
    t.wait_for("the end of the loop", Duration::from_secs(10), |s| {
        last(s).is_some()
    });
    let want = format!("flood {}", last(&t.screen).unwrap());
    copied(&mut t, &want, "copying in a loop");
    let copies = clipboard(&t.raw).len() - before;
    let most = 2 + 2 * (clicked.elapsed().as_secs() as usize + 1);
    assert!(copies <= most, "{what}: {copies} copies, at most {most}");

    // rich text
    let (x, y) = place(&t, "rich", 3, 2.0);
    t.click(x, y);
    t.wait_for("INSERT mode", Duration::from_secs(10), |s| {
        s.row_text(ROWS as usize - 1).contains("INSERT")
    });
    // (End goes elsewhere on a Mac: select all, and to its end)
    for keys in [
        "\x01",
        "\x1b[C",
        "!",
        "\x1b[200~ pasted\x1b[201~",
        "\x01",
        "\x03",
    ] {
        t.send(keys.as_bytes());
        t.pump(Duration::from_millis(300));
    }
    copied(&mut t, "rich text! pasted", "type, paste, Ctrl-A, Ctrl-C");
    t.send(b"\x18");
    t.pump(Duration::from_millis(500));
    t.send(b"new\x01");
    t.pump(Duration::from_millis(500));
    t.send(b"\x03");
    copied(&mut t, "new", "cut, type, Ctrl-A, Ctrl-C");

    let all = clipboard(&t.raw);
    assert!(!all.contains(&"stolen".to_string()), "{what}: {all:?}");
    t.send(b"\x1b");
    t.pump(Duration::from_millis(200));
    t.send(b"q");
    assert!(t.wait_exit(Duration::from_secs(20)), "{what}: did not exit");
}

/// Each graphics mode, and the terminal that has it.
const MODES: [(&str, Profile); 4] = [
    ("sixel", Profile::Xterm),
    ("kitty", Profile::Kitty),
    ("iterm2", Profile::Xterm),
    ("blocks", Profile::Plain),
];

#[test]
fn native_engine_selects_and_copies_in_every_graphics_mode() {
    for (mode, profile) in MODES {
        select_and_copy("native", mode, profile, None);
    }
}

/// The same in Chromium (needs CEF: `CELLSURF_E2E_CEF=1`).
#[test]
fn chromium_selects_and_copies_in_every_graphics_mode() {
    if std::env::var("CELLSURF_E2E_CEF").ok().as_deref() != Some("1") {
        eprintln!("skipped: set CELLSURF_E2E_CEF=1 to run the Chromium end-to-end test");
        return;
    }
    for (mode, profile) in MODES {
        select_and_copy("cef", mode, profile, None);
    }
}

/// The block lists are downloaded and used, `:block` counts, and the switch
/// for a site lasts into the next run.
#[test]
fn ads_are_blocked_and_the_site_switch_is_kept() {
    block_ads("native");
}

#[test]
fn chromium_blocks_ads() {
    if std::env::var("CELLSURF_E2E_CEF").ok().as_deref() != Some("1") {
        eprintln!("skipped: set CELLSURF_E2E_CEF=1 to run the Chromium end-to-end test");
        return;
    }
    block_ads("cef");
}

fn block_ads(engine: &str) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    // a script by its path, one behind a redirect, and one of another site
    let page = format!(
        "<!doctype html><title>loading</title><script src=/ads/a.js></script>\
         <script src=/hop.js></script><script src=http://localhost:{port}/other.js></script>\
         <script>document.title = 'got ' + (window.got || 'none') + ' of 3'</script>"
    );
    let script = |letter: &str| format!("window.got = (window.got || '') + '{letter}'");
    serve_on(
        listener,
        vec![
            ("/", page),
            ("/ads/a.js", script("a")),
            ("/hop.js", "Location: /ads/b.js".to_string()),
            ("/ads/b.js", script("b")),
            ("/other.js", script("c")),
            (
                "/list.txt",
                "[Adblock Plus 2.0]\n/ads/*\n||localhost^$script,third-party\n".to_string(),
            ),
        ],
    );
    let url = format!("http://127.0.0.1:{port}/");
    let list = format!("http://127.0.0.1:{port}/list.txt");
    let env = [("CELLSURF_BLOCK_LISTS", list.as_str())];
    let home = temp_home(&format!("block-{engine}"));
    // (one tab, so that the title waited for is the page's)
    std::fs::write(home.join("config"), "restore = no\n").unwrap();
    let args: &[&str] = match engine {
        "cef" => &["--headless", "--scale", "1", &url],
        _ => &["--engine", "native", &url],
    };
    let start = || Term::spawn_as(Profile::Xterm, args, &home, &env);
    let title = |want: &'static str| move |s: &VirtualScreen| s.row_text(0).contains(want);
    let second = Duration::from_secs(1);
    let long = Duration::from_secs(30);

    let mut t = start();
    t.wait_for("the page", long, |s| s.row_text(0).contains(" of 3"));
    // (the first run may show the page before the list is in)
    let end = Instant::now() + long;
    loop {
        t.send(b"r");
        t.pump(second);
        if title("got none")(&t.screen) {
            break;
        }
        assert!(Instant::now() < end, "the list was never used");
    }
    let says = |what: &'static str| {
        move |s: &VirtualScreen| (0..s.rows).any(|r| s.row_text(r).contains(what))
    };
    t.send(b":block\r");
    t.wait_for("the count", long, says("blocked on 127.0.0.1"));
    t.send(b":block off\r");
    t.wait_for("the page with ads", long, title("got abc"));
    t.send(b":q\r");
    assert!(t.wait_exit(long), "did not quit");

    // the list and the choice are on disk now
    let mut t = start();
    t.wait_for("ads still let through", long, title("got abc"));
    t.send(b":block on\r");
    t.wait_for("ads blocked again", long, title("got none"));
    t.send(b":set block no\r");
    t.pump(second);
    t.send(b"r");
    t.wait_for("blocking turned off", long, title("got abc"));
}
