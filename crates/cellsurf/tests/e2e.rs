//! End-to-end tests: run the real `cellsurf` binary inside a pseudo
//! terminal, answer its capability probes like a Sixel terminal would,
//! inject keyboard/SGR-mouse bytes and reconstruct the screen with
//! cs-term's VirtualScreen (which decodes the Sixel images it emits).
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

struct Term {
    master: std::fs::File,
    child: Child,
    screen: VirtualScreen,
    raw: Vec<u8>,
    answered: bool,
}

impl Term {
    fn spawn(args: &[&str], home: &std::path::Path) -> Term {
        let mut master: RawFd = -1;
        let mut slave: RawFd = -1;
        let ws = libc::winsize { ws_row: ROWS, ws_col: COLS, ws_xpixel: COLS * CW, ws_ypixel: ROWS * CH };
        let r = unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null(), &ws) };
        assert_eq!(r, 0, "openpty failed");
        unsafe {
            let fl = libc::fcntl(master, libc::F_GETFL);
            libc::fcntl(master, libc::F_SETFL, fl | libc::O_NONBLOCK);
        }
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cellsurf"));
        cmd.args(args)
            .env("CELLSURF_HOME", home)
            .env("TERM", "xterm-256color")
            .env_remove("TERM_PROGRAM")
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
                        // Answer like a 256-color Sixel terminal with 10x20 cells
                        // and SGR-Pixels mouse support. DA1 goes last.
                        self.send(b"\x1bP>|cellsurf-e2e\x1b\\\x1b[6;20;10t\x1b[?1;0;256S\x1b[?1016;2$y\x1b[?63;1;2;4;6;9c");
                    }
                    self.screen.feed(data);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(10)),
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
        let rows: Vec<String> = (0..ROWS as usize).map(|r| self.screen.row_text(r)).collect();
        let _ = std::fs::write(std::env::temp_dir().join("cellsurf-e2e-fail.png"), self.screen.to_png());
        let _ = std::fs::write(std::env::temp_dir().join("cellsurf-e2e-fail.raw"), &self.raw);
        panic!("timed out waiting for {what}; screen text:\n{}", rows.join("\n"));
    }

    /// SGR-Pixels mouse report (1-based pixel coordinates).
    fn mouse(&mut self, button: u32, x: u32, y: u32, press: bool) {
        let s = format!("\x1b[<{button};{};{}{}", x + 1, y + 1, if press { 'M' } else { 'm' });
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
    t.wait_for("demo title bar", Duration::from_secs(10), |s| s.row_text(0).contains("cellsurf demo"));
    assert!(t.screen.row_text(0).contains("sixel"), "probe should select Sixel: {}", t.screen.row_text(0));
    assert!(t.screen.row_text(0).contains("SGR-Pixels"));
    // the gradient was painted with Sixel graphics below the title row
    let p = t.screen.pixel(5, 30);
    assert_eq!(p[3], 255, "viewport pixels should be painted");
    // click at pixel (300, 200): the demo box turns green (2nd color)
    t.click(300, 200);
    // (the color is quantized/dithered by the Sixel encoder: check dominance)
    t.wait_for("box recolored at the click position", Duration::from_secs(5), |s| {
        let p = s.pixel(300 - 37, 200 - 27);
        p[1] as i32 > p[0] as i32 + 80 && p[1] as i32 > p[2] as i32 + 80
    });
    t.wait_for("status line reports the press", Duration::from_secs(5), |s| {
        s.row_text(ROWS as usize - 1).contains("(Left)")
    });
    t.send(b"q");
    assert!(t.wait_exit(Duration::from_secs(5)), "demo did not exit on q");
    let tail = String::from_utf8_lossy(&t.raw[t.raw.len().saturating_sub(400)..]).to_string();
    assert!(tail.contains("\x1b[?1049l"), "terminal was not restored");
    assert!(tail.contains("\x1b[?1006l"), "mouse reporting was not disabled");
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
                let body = pages.iter().find(|(p, _)| *p == path).map(|(_, b)| b.clone());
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
    let mut t = Term::spawn(&["--headless", "--temp-profile", "--fps", "30", "--scale", "1", &url], &home);
    let tab = |s: &VirtualScreen, want: &str| s.row_text(0).contains(want);
    t.wait_for("page title in the tab strip", Duration::from_secs(30), |s| tab(s, "e2e ready"));
    // The viewport starts at row 2 (40px); the button covers (0..400, 40..240).
    t.click(150, 120);
    t.wait_for("JS click handler ran", Duration::from_secs(10), |s| tab(s, "clicked 1"));
    t.click(150, 120);
    t.wait_for("alert dialog overlay", Duration::from_secs(10), |s| (0..ROWS as usize).any(|r| s.row_text(r).contains("Hello e2e")));
    t.send(b"\r");
    t.wait_for("dialog dismissed", Duration::from_secs(10), |s| !(0..ROWS as usize).any(|r| s.row_text(r).contains("Hello e2e")));
    // Keyboard navigation: hint mode then follow the link to page two.
    t.send(b"f");
    t.wait_for("hint labels", Duration::from_secs(10), |s| s.row_text(ROWS as usize - 1).contains("hint"));
    // two targets (button, link) get labels "a" and "s"; the link is second
    t.send(b"s");
    t.wait_for("navigated to page two", Duration::from_secs(15), |s| tab(s, "page two"));
    // Back with H
    t.send(b"H");
    t.wait_for("back to page one", Duration::from_secs(15), |s| tab(s, "e2e ready") || tab(s, "clicked"));
    t.send(b"q");
    assert!(t.wait_exit(Duration::from_secs(20)), "cellsurf did not exit");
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
    let port = serve(vec![("/", page1.to_string()), ("/two", two), ("/search?q=abc", searched)]);
    let home = temp_home("native");
    let url = format!("http://127.0.0.1:{port}/");
    let mut t = Term::spawn(&["--engine", "native", "--fps", "30", "--scale", "1", &url], &home);
    let tab = |s: &VirtualScreen, want: &str| s.row_text(0).contains(want);
    t.wait_for("page title in the tab strip", Duration::from_secs(20), |s| tab(s, "native e2e"));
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
    t.wait_for("link URL in the status line", Duration::from_secs(10), |s| s.row_text(ROWS as usize - 1).contains("/two"));
    // click the text field (enters INSERT mode), type, submit with Enter
    let (ix, iy) = at(100.0, 265.0);
    t.click(ix, iy);
    t.wait_for("insert mode", Duration::from_secs(10), |s| s.row_text(ROWS as usize - 1).contains("INSERT"));
    t.send(b"abc");
    t.pump(Duration::from_millis(300));
    t.send(b"\r");
    t.wait_for("form submitted (GET)", Duration::from_secs(15), |s| tab(s, "searched abc"));
    // back, then follow the link through hint mode
    t.send(b"\x1b");
    t.pump(Duration::from_millis(200));
    t.send(b"H");
    t.wait_for("back on page one", Duration::from_secs(15), |s| tab(s, "native e2e"));
    t.send(b"f");
    t.wait_for("hint labels", Duration::from_secs(10), |s| s.row_text(ROWS as usize - 1).contains("hint"));
    t.send(b"a");
    t.wait_for("navigated to page two", Duration::from_secs(15), |s| tab(s, "page two"));
    t.send(b"q");
    assert!(t.wait_exit(Duration::from_secs(10)), "cellsurf did not exit");
}
