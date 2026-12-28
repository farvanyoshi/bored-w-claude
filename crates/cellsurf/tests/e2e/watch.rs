//! `:watch` and `--watch`: told when a page changes.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{temp_home, Term};

/// The page's body and one more header of its answer.
type Page = Arc<Mutex<(String, &'static str)>>;

/// A page that the test can change.
fn serve(body: &str) -> (Page, String) {
    let page: Page = Arc::new(Mutex::new((body.into(), "")));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://127.0.0.1:{}/",
        listener.local_addr().unwrap().port()
    );
    let served = page.clone();
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let (body, header) = served.lock().unwrap().clone();
            std::thread::spawn(move || {
                let _ = s.read(&mut [0u8; 4096]);
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n{header}Cache-Control: no-store\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    (page, url)
}

/// Make every watched page due.
fn due(watched: &std::path::Path) {
    let file = std::fs::read_to_string(watched).unwrap();
    let mut out = String::new();
    for line in file.lines() {
        match line.starts_with('@') {
            true => {
                let mut fields: Vec<&str> = line.split('\t').collect();
                fields[4] = "0";
                out += &fields.join("\t");
            }
            false => out += line,
        }
        out.push('\n');
    }
    std::fs::write(watched, out).unwrap();
}

#[test]
fn a_watched_page_that_changes_is_told_of() {
    let home = temp_home("watch");
    let data = home.join(".cellsurf");
    std::fs::create_dir_all(&data).unwrap();
    let watched = data.join("watched");
    let (page, url) = serve("<title>Shop</title><p>Kettle</p><p>sold out</p>");
    let mut t = Term::spawn_as(
        super::Profile::Xterm,
        &["--engine", "native", &url],
        &data,
        &[("HOME", home.to_str().unwrap())],
    );
    let slow = Duration::from_secs(40);
    let status = |s: &cs_term::decode::VirtualScreen| s.row_text(s.rows - 1);
    t.wait_for("the page", slow, |s| status(s).contains("Shop"));
    t.send(b":watch 1\r");
    let file_has = |t: &mut Term, what: &str| {
        let end = Instant::now() + slow;
        while !std::fs::read_to_string(&watched).is_ok_and(|f| f.contains(what)) {
            assert!(Instant::now() < end, "no {what:?} in the file");
            t.pump(Duration::from_millis(100));
        }
    };
    file_has(&mut t, "=sold out");

    page.lock().unwrap().0 =
        "<title>Shop</title><p>Kettle</p><p>in stock</p><script>alert('boo')</script>".into();
    due(&watched);
    t.wait_for("the news", slow, |s| status(s).contains("1 changed (gw)"));
    assert!(
        t.raw.windows(4).any(|w| w == b"\x1b]9;"),
        "no desktop notification"
    );
    let screen: String = (0..t.screen.rows).map(|r| t.screen.row_text(r)).collect();
    assert!(
        !screen.contains("boo"),
        "the unseen page asked the user: {screen}"
    );

    t.send(b"gw");
    let shows = |t: &mut Term, what: &'static str| {
        t.wait_for(what, slow, |s| {
            (0..s.rows).any(|r| s.row_text(r).contains(what))
        });
    };
    shows(&mut t, "CHANGED");
    t.send(b"\r");
    shows(&mut t, "+ in stock");
    shows(&mut t, "- sold out");
    t.send(b"\x1b");
    t.wait_for("seen", slow, |s| !status(s).contains("changed (gw)"));

    // an address that turns into a file leaves none behind
    page.lock().unwrap().1 = "Content-Disposition: attachment; filename=drop.txt\r\n";
    due(&watched);
    t.wait_for("the end of it", slow, |s| {
        status(s).contains("stopped watching")
    });
    assert!(!home.join("Downloads/drop.txt").exists());
    assert_eq!(std::fs::read_to_string(&watched).unwrap(), "");
    t.send(b"q");
    assert!(t.wait_exit(slow));
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn watch_waits_for_a_change_and_prints_it() {
    let home = temp_home("watch-cli");
    let (page, url) = serve("<title>News</title><p>old line</p><p>5 minutes ago</p>");
    let mut child = Command::new(env!("CARGO_BIN_EXE_cellsurf"))
        .args(["--engine", "native", "--temp-profile"])
        .args(["--watch", &url, "--every", "1"])
        .env("CELLSURF_BLOCK_LISTS", "")
        .env("CELLSURF_HOME", home.join(".cellsurf"))
        .env("HOME", &home)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run cellsurf");
    // (changed once the first look is over, which it says)
    let mut said = std::io::BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    std::io::BufRead::read_line(&mut said, &mut line).unwrap();
    assert!(line.contains("watching, every 1 min"), "{line}");
    page.lock().unwrap().0 = "<title>News</title><p>new line</p><p>2 hours ago</p>".into();
    let end = Instant::now() + Duration::from_secs(120);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > end {
            let _ = child.kill();
            panic!("--watch did not see the change");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "- old line\n+ new line\n"
    );
    let _ = std::fs::remove_dir_all(home);
}
