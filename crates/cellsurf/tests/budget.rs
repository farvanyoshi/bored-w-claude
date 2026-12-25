//! Performance budgets of the whole browser: the real `cellsurf` binary in
//! a pseudo terminal, measured from outside (see BENCHMARKS.md, "Budgets").
//!
//! Every number is compared with a fixed ceiling in [`BUDGETS`]. Times are
//! CPU time or medians and their ceilings are several times what a run
//! takes, so a busy machine does not fail them; bytes and sizes barely vary
//! and have tight ceilings. Release builds only.
//!
//!     cargo test --release -p cellsurf --no-default-features --test budget -- --nocapture
#![cfg(all(target_os = "linux", not(debug_assertions)))]

use std::fmt::Write as _;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// (name, unit, ceiling)
const BUDGETS: &[(&str, &str, f64)] = &[
    // code and data of the binary, without symbols
    // (a release is about 0.9 MiB smaller, see release.yml)
    ("binary", "MiB", 12.3),
    // the start page: complete on screen, and CPU time until it quits
    ("startup", "ms", 500.0),
    ("startup-cpu", "ms", 400.0),
    ("startup-memory", "MiB", 50.0),
    // an article of 3,000 elements
    ("load", "ms", 600.0),
    ("load-memory", "MiB", 60.0),
    ("load-bytes/kitty", "KiB", 260.0),
    ("load-bytes/sixel", "KiB", 540.0),
    ("load-bytes/iterm2", "KiB", 310.0),
    ("load-bytes/blocks", "KiB", 20.0),
    // one wheel notch
    ("scroll/kitty", "ms", 80.0),
    ("scroll/sixel", "ms", 100.0),
    ("scroll/iterm2", "ms", 80.0),
    ("scroll/blocks", "ms", 60.0),
    ("scroll-bytes/kitty", "KiB", 45.0),
    ("scroll-bytes/sixel", "KiB", 120.0),
    ("scroll-bytes/iterm2", "KiB", 50.0),
    ("scroll-bytes/blocks", "KiB", 3.0),
    // nothing going on
    ("idle-cpu", "ms/s", 3.0),
    ("idle-wakeups", "/s", 5.0),
    // 12,000 elements, 1,500 rules; then one word changes
    ("app-load", "ms", 900.0),
    ("app-change", "ms", 250.0),
    // the same page: 40 times, a script changes a word and reads a size
    ("app-thrash", "ms", 900.0),
    ("app-memory", "MiB", 110.0),
];

const COLS: u16 = 120;
const ROWS: u16 = 40;
const CW: u16 = 10;
const CH: u16 = 20;
/// Ends every frame the shell draws (synchronized output off).
const FRAME_END: &[u8] = b"\x1b[?2026l";
/// Starts a tile of the page (the probe sends a query, `a=q`).
const KITTY_TILE: &[u8] = b"\x1b_Ga=T";

struct Term {
    master: std::fs::File,
    child: Child,
    protocol: String,
    started: Instant,
    last: Duration,
    raw: Vec<u8>,
    answered: bool,
}

/// What cellsurf and its page process used over their lives.
struct Usage {
    cpu_ms: f64,
    peak_mib: f64,
}

impl Term {
    fn spawn(protocol: &str, url: &str, home: &Path) -> Term {
        let (mut master, mut slave): (RawFd, RawFd) = (-1, -1);
        let ws = libc::winsize {
            ws_row: ROWS,
            ws_col: COLS,
            ws_xpixel: COLS * CW,
            ws_ypixel: ROWS * CH,
        };
        let null = std::ptr::null_mut();
        let r = unsafe { libc::openpty(&mut master, &mut slave, null, std::ptr::null(), &ws) };
        assert_eq!(r, 0, "openpty failed");
        unsafe {
            let fl = libc::fcntl(master, libc::F_GETFL);
            libc::fcntl(master, libc::F_SETFL, fl | libc::O_NONBLOCK);
        }
        let dup = || unsafe { Stdio::from_raw_fd(libc::dup(slave)) };
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cellsurf"));
        cmd.args([
            "--engine",
            "native",
            "--temp-profile",
            "--protocol",
            protocol,
        ])
        .args((!url.is_empty()).then_some(url))
        // no downloads of block lists in tests
        .env("CELLSURF_BLOCK_LISTS", "")
        .env("CELLSURF_HOME", home)
        .env("TERM", "xterm-256color")
        .env_remove("TERM_PROGRAM")
        .env_remove("TMUX")
        .env_remove("SSH_TTY")
        .env_remove("SSH_CONNECTION")
        .stdin(dup())
        .stdout(dup())
        .stderr(dup());
        unsafe {
            cmd.pre_exec(move || {
                libc::setsid();
                libc::ioctl(slave, libc::TIOCSCTTY as _, 0);
                Ok(())
            });
        }
        let started = Instant::now();
        let child = cmd.spawn().expect("spawn cellsurf");
        unsafe { libc::close(slave) };
        Term {
            master: unsafe { std::fs::File::from_raw_fd(master) },
            child,
            protocol: protocol.into(),
            started,
            last: Duration::ZERO,
            raw: Vec::new(),
            answered: false,
        }
    }

    fn send(&mut self, bytes: &[u8]) {
        self.master.write_all(bytes).unwrap();
    }

    /// Wait up to `d` for output and read what there is.
    fn read(&mut self, d: Duration) -> bool {
        let mut p = libc::pollfd {
            fd: self.master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut p, 1, d.as_millis() as i32) } <= 0 {
            return false;
        }
        let mut buf = [0u8; 65536];
        let mut any = false;
        while let Ok(n @ 1..) = self.master.read(&mut buf) {
            self.raw.extend_from_slice(&buf[..n]);
            any = true;
            self.last = self.started.elapsed();
        }
        if !self.answered && find(&self.raw, b"\x1b[c").is_some() {
            self.answered = true;
            let name = match self.protocol.as_str() {
                "kitty" => "kitty(0.40.0)",
                "iterm2" => "iTerm2 3.5.0",
                _ => "XTerm(390)",
            };
            self.send(format!("\x1bP>|{name}\x1b\\").as_bytes());
            self.send(b"\x1b[6;20;10t\x1b[?1;0;256S\x1b[?1016;2$y\x1b[?63;1;2;4;6;9c");
        }
        any
    }

    /// Read until a whole frame with `what` in it arrived after `from`.
    fn frame_with(&mut self, from: usize, what: &[u8]) {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(i) = find(&self.raw[from..], what) {
                if find(&self.raw[from + i..], FRAME_END).is_some() {
                    return;
                }
            }
            assert!(Instant::now() < end, "no frame with {what:?}");
            self.read(Duration::from_millis(100));
        }
    }

    /// Read until nothing arrives for `d`. Returns how long after the start
    /// the last output came (ms).
    fn quiet(&mut self, d: Duration) -> f64 {
        while self.read(d) {}
        self.last.as_secs_f64() * 1e3
    }

    /// Send input and time the frame it leads to; (ms, bytes).
    fn respond(&mut self, input: &[u8]) -> (f64, f64) {
        let from = self.raw.len();
        let t = Instant::now();
        self.send(input);
        self.frame_with(from, FRAME_END);
        let ms = t.elapsed().as_secs_f64() * 1e3;
        self.quiet(Duration::from_millis(60));
        (ms, (self.raw.len() - from) as f64)
    }

    /// cellsurf and the process that runs its pages.
    fn processes(&self) -> Vec<String> {
        let id = self.child.id();
        let children = std::fs::read_to_string(format!("/proc/{id}/task/{id}/children"));
        let mut all = vec![id.to_string()];
        all.extend(children.unwrap().split_whitespace().map(String::from));
        all
    }

    /// The most memory that both have held (MiB). What they share, the
    /// program itself, counts once.
    fn peak(&self) -> f64 {
        let mut shared = 0.0;
        let mut sum = 0.0;
        for id in self.processes() {
            let status = std::fs::read_to_string(format!("/proc/{id}/status")).unwrap();
            let kib = |key: &str| {
                let line = status.lines().find_map(|l| l.strip_prefix(key)).unwrap();
                let n = line.trim().split(' ').next().unwrap();
                n.parse::<f64>().unwrap()
            };
            let file = kib("RssFile:");
            sum += kib("VmHWM:") - f64::min(shared, file);
            shared = file;
        }
        sum / 1024.0
    }

    /// CPU time of every live thread (ms) and how often they slept.
    fn activity(&self) -> (f64, f64) {
        let (mut ns, mut switches) = (0u64, 0u64);
        let tasks = self
            .processes()
            .into_iter()
            .flat_map(|id| std::fs::read_dir(format!("/proc/{id}/task")).unwrap());
        for t in tasks.flatten() {
            let read = |f: &str| std::fs::read_to_string(t.path().join(f)).unwrap_or_default();
            let first = |s: &str| s.split_whitespace().next().and_then(|v| v.parse().ok());
            ns += first(&read("schedstat")).unwrap_or(0);
            switches += read("status")
                .lines()
                .find_map(|l| l.strip_prefix("voluntary_ctxt_switches:").and_then(first))
                .unwrap_or(0);
        }
        (ns as f64 / 1e6, switches as f64)
    }

    fn quit(mut self) -> Usage {
        let peak_mib = self.peak();
        self.send(b"q");
        let mut status = 0;
        let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
        let end = Instant::now() + Duration::from_secs(10);
        let pid = self.child.id() as i32;
        while unsafe { libc::wait4(pid, &mut status, libc::WNOHANG, &mut ru) } == 0 {
            assert!(Instant::now() < end, "cellsurf did not quit");
            if self.read(Duration::from_millis(5)) && self.raw.ends_with(b"\x1b[?1049l\x1b[c") {
                self.send(b"\x1b[?62c");
            }
        }
        let ms = |t: libc::timeval| t.tv_sec as f64 * 1e3 + t.tv_usec as f64 / 1e3;
        Usage {
            cpu_ms: ms(ru.ru_utime) + ms(ru.ru_stime),
            peak_mib,
        }
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// An article of about 3,000 elements: headings, paragraphs with links and
/// inline markup, lists and tables, under a sheet like a site's.
fn article() -> String {
    let mut h = String::from(
        "<!doctype html><title>READY</title><style>body{font:16px/1.5 serif;max-width:900px;\
         margin:0 auto;color:#222}a{color:#06c}h2{border-bottom:1px solid #ccc}\
         table{border-collapse:collapse}td{border:1px solid #aaa;padding:4px}\
         code{background:#eee;padding:1px 4px}</style><h1>An article</h1>",
    );
    let words =
        "the terminal draws every page as tiles of pixels and only sends what changed since";
    for s in 0..60 {
        let _ = write!(h, "<h2 id=s{s}>Section {s}</h2>");
        for p in 0..6 {
            let _ = write!(
                h,
                "<p>{words} <a href=#s{p}>frame {s}.{p}</a>, {words} <b>{p}</b> <code>x{s}</code> {words}.</p>"
            );
        }
        h.push_str("<ul>");
        for i in 0..5 {
            let _ = write!(h, "<li>item {i} of <i>{s}</i></li>");
        }
        h.push_str("</ul><table>");
        for r in 0..4 {
            let _ = write!(h, "<tr><td>{r}<td>{}<td>{words}</tr>", r * s);
        }
        h.push_str("</table>");
    }
    h
}

/// 12,000 elements under 1,500 rules; a click anywhere changes one word, and
/// from the tenth on, 40 more with the height of the page read after each.
fn application() -> String {
    let mut h = String::from("<!doctype html><title>READY</title><style>");
    for i in 0..1500 {
        let _ = match i % 4 {
            0 => write!(h, ".c{i}{{color:#{:03x}}}", i % 4096),
            1 => write!(h, ".c{} .c{i}{{padding:{}px}}", i - 1, i % 7),
            2 => write!(h, "div.c{i}>span{{margin-left:{}px}}", i % 5),
            _ => write!(h, ".row .c{i}:first-child{{font-weight:bold}}"),
        };
    }
    h.push_str("</style><p id=w>word 0</p>");
    for i in 0..3000 {
        let _ = write!(
            h,
            "<div class='row c{}'><span class=c{}>cell {i}</span><span class=c{}><i>x</i></span></div>",
            i % 1500,
            (i * 7) % 1500,
            (i * 11) % 1500
        );
    }
    h.push_str(
        "<script>let n=0,w=document.getElementById('w'),all=document.querySelectorAll('i');\
         addEventListener('click',()=>{w.firstChild.data='word '+ ++n;if(n>9)\
         for(let i=0;i<40;i++){all[i*50].textContent=n+i;document.body.offsetHeight}})</script>",
    );
    h
}

/// Bytes the loader maps from the binary: code and data, without symbols.
fn loaded_mib() -> f64 {
    let b = std::fs::read(env!("CARGO_BIN_EXE_cellsurf")).unwrap();
    let n = |at: usize, len: usize| {
        let mut v = [0u8; 8];
        v[..len].copy_from_slice(&b[at..at + len]);
        u64::from_le_bytes(v) as usize
    };
    assert_eq!(&b[..5], b"\x7fELF\x02", "a 64-bit ELF file");
    let (off, size, count) = (n(32, 8), n(54, 2), n(56, 2));
    let load = (0..count).map(|i| off + i * size).filter(|&p| n(p, 4) == 1);
    load.map(|p| n(p + 32, 8)).sum::<usize>() as f64 / (1 << 20) as f64
}

fn wheel_down() -> Vec<u8> {
    b"\x1b[<65;600;400M".to_vec()
}

#[test]
fn budgets_hold() {
    let home: PathBuf =
        std::env::temp_dir().join(format!("cellsurf-budget-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let page = |name: &str, html: String| {
        let f = home.join(name);
        std::fs::write(&f, html).unwrap();
        format!("file://{}", f.display())
    };
    let article = page("article.html", article());
    let application = page("application.html", application());
    let settle = Duration::from_millis(250);
    let mut got: Vec<(String, f64)> = vec![("binary".into(), loaded_mib())];

    // start-up: the start page on screen, then quit
    let (mut wall, mut cpu, mut peak) = (vec![], vec![], vec![]);
    for _ in 0..5 {
        let mut t = Term::spawn("kitty", "", &home);
        t.frame_with(0, KITTY_TILE);
        wall.push(t.quiet(settle));
        let u = t.quit();
        cpu.push(u.cpu_ms);
        peak.push(u.peak_mib);
    }
    got.push(("startup".into(), median(wall)));
    got.push(("startup-cpu".into(), median(cpu)));
    got.push(("startup-memory".into(), median(peak)));

    // the article in each protocol: load, scroll, then sit idle
    for protocol in ["kitty", "sixel", "iterm2", "blocks"] {
        let mut t = Term::spawn(protocol, &article, &home);
        t.frame_with(0, b"READY");
        let load = t.quiet(settle);
        got.push((
            format!("load-bytes/{protocol}"),
            t.raw.len() as f64 / 1024.0,
        ));
        let (ms, bytes): (Vec<f64>, Vec<f64>) = (0..15).map(|_| t.respond(&wheel_down())).unzip();
        got.push((format!("scroll/{protocol}"), median(ms)));
        got.push((format!("scroll-bytes/{protocol}"), median(bytes) / 1024.0));
        if protocol == "kitty" {
            got.push(("load".into(), load));
            t.quiet(settle);
            let a = t.activity();
            std::thread::sleep(Duration::from_secs(3));
            let b = t.activity();
            got.push(("idle-cpu".into(), (b.0 - a.0) / 3.0));
            got.push(("idle-wakeups".into(), (b.1 - a.1) / 3.0));
            let u = t.quit();
            got.push(("load-memory".into(), u.peak_mib));
        } else {
            t.quit();
        }
    }

    // the application: load it, then change one word at a time
    let mut t = Term::spawn("kitty", &application, &home);
    t.frame_with(0, b"READY");
    got.push(("app-load".into(), t.quiet(settle)));
    let mut ms = Vec::new();
    for _ in 0..14 {
        t.send(b"\x1b[<0;900;500M");
        ms.push(t.respond(b"\x1b[<0;900;500m").0);
    }
    let thrash = ms.split_off(9);
    got.push(("app-change".into(), median(ms)));
    got.push(("app-thrash".into(), median(thrash)));
    got.push(("app-memory".into(), t.quit().peak_mib));
    let _ = std::fs::remove_dir_all(&home);

    let mut over = Vec::new();
    println!("{:<22} {:>10} {:>10}", "budget", "measured", "ceiling");
    for (name, v) in &got {
        let b = BUDGETS.iter().find(|b| b.0 == name);
        let (unit, max) = b.map_or(("no budget", f64::NAN), |b| (b.1, b.2));
        println!("{name:<22} {v:>10.2} {max:>10.2} {unit}");
        if v.partial_cmp(&max).is_none_or(|o| o.is_gt()) {
            over.push(name.as_str());
        }
    }
    assert!(over.is_empty(), "over budget: {}", over.join(", "));
}
