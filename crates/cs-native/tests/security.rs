//! What a hostile site may not do, end to end through the engine's public
//! interface. The threat model is in `docs/SECURITY.md`.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cs_api::{DialogKind, DialogResponse, Engine, Tab, TabEvent, Viewport, Waker};
use cs_native::{NativeEngine, NativeOptions};

/// A loopback server that answers `GET path` with `(path, headers, body)`.
fn serve(pages: Vec<(&'static str, &'static str, &'static str)>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 2048];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                match s.read(&mut chunk) {
                    Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            let head = String::from_utf8_lossy(&buf).into_owned();
            let path = head.split_whitespace().nth(1).unwrap_or("/");
            let answer = match pages.iter().find(|p| p.0 == path) {
                Some((_, headers, body)) => format!(
                    "HTTP/1.1 200 OK\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                ),
                None => "HTTP/1.1 404 X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
            };
            let _ = s.write_all(answer.as_bytes());
        }
    });
    port
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cs-native-sec-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn open(opts: NativeOptions, url: &str) -> (NativeEngine, Box<dyn Tab>) {
    let waker: Waker = Arc::new(|| {});
    let mut engine = NativeEngine::new(opts, waker);
    let vp = Viewport {
        width: 400,
        height: 300,
        scale: 1.0,
    };
    let tab = engine.create_tab(url, vp).expect("tab");
    (engine, tab)
}

/// Pump until an event satisfies `want`; every event seen.
fn until(
    engine: &mut NativeEngine,
    tab: &mut Box<dyn Tab>,
    want: impl Fn(&TabEvent) -> bool,
) -> Vec<TabEvent> {
    let start = Instant::now();
    let mut seen = Vec::new();
    loop {
        engine.pump();
        seen.extend(tab.poll_events());
        if seen.iter().any(&want) {
            return seen;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "nothing happened; events: {seen:?}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Every file under `dir`, relative to it.
fn files(dir: &std::path::Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            if e.file_type().unwrap().is_dir() {
                todo.push(e.path());
            } else {
                let p = e.path();
                out.push(p.strip_prefix(dir).unwrap().display().to_string());
            }
        }
    }
    out.sort();
    out
}

/// A download lands in the download directory whatever its address says.
#[test]
fn a_download_cannot_leave_its_directory() {
    let home = temp_dir("traversal");
    let binary = "Content-Type: application/octet-stream\r\n";
    let port = serve(vec![
        ("/%2e%2e%2f.bashrc", binary, "evil"),
        ("/a/..%2F..%2f.profile", binary, "evil"),
    ]);
    let downloads = home.join("Downloads");
    let absolute = home.join("abs").display().to_string().replace('/', "%2F");
    let absolute: &'static str = Box::leak(format!("/{absolute}").into_boxed_str());
    let port2 = serve(vec![(absolute, binary, "evil")]);
    for url in [
        format!("http://127.0.0.1:{port}/%2e%2e%2f.bashrc"),
        format!("http://127.0.0.1:{port}/a/..%2F..%2f.profile"),
        format!("http://127.0.0.1:{port2}{absolute}"),
    ] {
        let opts = NativeOptions {
            download_dir: downloads.clone(),
            ..Default::default()
        };
        let (mut engine, mut tab) = open(opts, &url);
        until(
            &mut engine,
            &mut tab,
            |e| matches!(e, TabEvent::Download(d) if d.complete),
        );
    }
    let all = files(&home);
    assert_eq!(all.len(), 3, "{all:?}");
    assert!(all.iter().all(|f| f.starts_with("Downloads/")), "{all:?}");
    let _ = std::fs::remove_dir_all(&home);
}

/// What a site marks as a file to save is not run as a page of the site
/// (it may be something a user of the site uploaded).
#[test]
fn an_attachment_is_saved_not_shown() {
    let home = temp_dir("attachment");
    let port = serve(vec![(
        "/upload",
        "Content-Type: text/html\r\nContent-Disposition: attachment; filename=\"../a.html\"\r\n",
        "<title>ran</title><script>document.title = 'script ran'</script>",
    )]);
    let opts = NativeOptions {
        download_dir: home.join("Downloads"),
        ..Default::default()
    };
    let (mut engine, mut tab) = open(opts, &format!("http://127.0.0.1:{port}/upload"));
    let events = until(&mut engine, &mut tab, |e| {
        matches!(e, TabEvent::TitleChanged(_))
    });
    assert!(events.contains(&TabEvent::TitleChanged("Download".into())));
    assert_eq!(files(&home), ["Downloads/a.html"]);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_form_says_which_site_sent_it() {
    let target = TcpListener::bind("127.0.0.1:0").unwrap();
    let to = target.local_addr().unwrap().port();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for mut s in target.incoming().flatten() {
            let mut chunk = [0u8; 4096];
            let n = s.read(&mut chunk).unwrap_or(0);
            let _ = tx.send(String::from_utf8_lossy(&chunk[..n]).into_owned());
            let _ =
                s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    });
    let page: &'static str = Box::leak(
        format!(
            "<form id=f method=post action=http://localhost:{to}/x><input name=a value=1></form>\
             <script>f.submit()</script>"
        )
        .into_boxed_str(),
    );
    let port = serve(vec![("/p", "Content-Type: text/html\r\n", page)]);
    let (mut engine, _tab) = open(Default::default(), &format!("http://127.0.0.1:{port}/p"));
    let start = Instant::now();
    let head = loop {
        engine.pump();
        if let Ok(head) = rx.try_recv() {
            break head.to_ascii_lowercase();
        }
        assert!(start.elapsed() < Duration::from_secs(20), "no form arrived");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(
        head.contains(&format!("\r\norigin: http://127.0.0.1:{port}\r\n")),
        "{head}"
    );
}

#[test]
fn a_page_can_ask_to_say_nothing_of_itself() {
    let target = TcpListener::bind("127.0.0.1:0").unwrap();
    let to = target.local_addr().unwrap().port();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for mut s in target.incoming().flatten() {
            let mut chunk = [0u8; 4096];
            let n = s.read(&mut chunk).unwrap_or(0);
            let _ = tx.send(String::from_utf8_lossy(&chunk[..n]).into_owned());
            let _ =
                s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    });
    let form = format!(
        "<form id=f method=post action=http://localhost:{to}/x></form><script>f.submit()</script>"
    );
    let meta: &'static str =
        Box::leak(format!("<meta name=referrer content=no-referrer>{form}").into_boxed_str());
    let header: &'static str = Box::leak(form.into_boxed_str());
    let link: &'static str = Box::leak(
        format!(
            "<a id=a rel=noreferrer href=http://localhost:{to}/x>x</a><script>a.click()</script>"
        )
        .into_boxed_str(),
    );
    let port = serve(vec![
        ("/meta", "Content-Type: text/html\r\n", meta),
        (
            "/header",
            "Content-Type: text/html\r\nReferrer-Policy: no-referrer\r\n",
            header,
        ),
        ("/link", "Content-Type: text/html\r\n", link),
    ]);
    for path in ["meta", "header", "link"] {
        let (mut engine, _tab) = open(
            Default::default(),
            &format!("http://127.0.0.1:{port}/{path}"),
        );
        let start = Instant::now();
        let head = loop {
            engine.pump();
            if let Ok(head) = rx.try_recv() {
                break head.to_ascii_lowercase();
            }
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "{path}: nothing arrived"
            );
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(!head.contains("\r\nreferer:"), "{path}: {head}");
        assert!(
            !head.contains(&format!("127.0.0.1:{port}")),
            "{path}: {head}"
        );
    }
}

/// A page can ask for a file to be saved; only the user's yes writes it.
#[test]
fn a_page_cannot_save_a_file_without_asking() {
    let port = serve(vec![
        (
            "/go",
            "Content-Type: text/html\r\n",
            "<title>page</title><script>location.href = '/file'</script>",
        ),
        (
            "/open",
            "Content-Type: text/html\r\n",
            "<script>window.open('/file')</script>",
        ),
        (
            "/file",
            "Content-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=a.bin\r\n",
            "evil",
        ),
    ]);
    let url = |p: &str| format!("http://127.0.0.1:{port}{p}");
    for (path, yes) in [("/go", false), ("/go", true), ("/open", true)] {
        let home = temp_dir("asked-download");
        let opts = NativeOptions {
            download_dir: home.join("Downloads"),
            ..Default::default()
        };
        let (mut engine, mut tab) = open(opts, &url(path));
        if path == "/open" {
            let events = until(&mut engine, &mut tab, |e| {
                matches!(e, TabEvent::OpenTab { .. })
            });
            let new = events.iter().find_map(|e| match e {
                TabEvent::OpenTab { url, .. } => Some(url.clone()),
                _ => None,
            });
            let vp = Viewport {
                width: 400,
                height: 300,
                scale: 1.0,
            };
            tab = engine.create_tab(&new.unwrap(), vp).expect("tab");
        }
        let question =
            |e: &TabEvent| matches!(e, TabEvent::Dialog(d) if d.kind == DialogKind::Download);
        let events = until(&mut engine, &mut tab, question);
        let Some(TabEvent::Dialog(d)) = events.into_iter().find(|e| question(e)) else {
            unreachable!()
        };
        assert!(d.message.contains("a.bin"), "{}", d.message);
        assert!(files(&home).is_empty(), "{path}: written before the answer");
        // the page stays; a new tab doesn't keep the file's address
        let stays = if path == "/open" {
            "about:blank".into()
        } else {
            url(path)
        };
        assert_eq!(tab.url(), stays);
        tab.respond_dialog(
            d.id,
            if yes {
                DialogResponse::Accept(None)
            } else {
                DialogResponse::Cancel
            },
        );
        engine.pump();
        let want: &[&str] = if yes { &["Downloads/a.bin"] } else { &[] };
        assert_eq!(files(&home), want, "{path}");
        let _ = std::fs::remove_dir_all(&home);
    }
}

/// While the next page loads, the one on show still runs: the address must
/// stay its own, or it could pass for the next one.
#[test]
fn a_page_cannot_wear_the_address_of_the_one_it_leads_to() {
    let slow = TcpListener::bind("127.0.0.1:0").unwrap();
    let to = slow.local_addr().unwrap().port();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for mut s in slow.incoming().flatten() {
            let _ = s.read(&mut [0u8; 4096]);
            let _ = tx.send(());
            let _ = wait.recv();
            let _ =
                s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 14\r\nConnection: close\r\n\r\n<title>b</title");
        }
    });
    let page: &'static str = Box::leak(
        format!("<title>a</title><script>location.href = 'http://localhost:{to}/bank'</script>")
            .into_boxed_str(),
    );
    let port = serve(vec![("/p", "Content-Type: text/html\r\n", page)]);
    let own = format!("http://127.0.0.1:{port}/p");
    let next = format!("http://localhost:{to}/bank");
    let (mut engine, mut tab) = open(Default::default(), &own);
    let start = Instant::now();
    let mut seen = Vec::new();
    while rx.try_recv().is_err() {
        engine.pump();
        seen.extend(tab.poll_events());
        assert!(start.elapsed() < Duration::from_secs(20), "not asked for");
        std::thread::sleep(Duration::from_millis(5));
    }
    engine.pump();
    seen.extend(tab.poll_events());
    assert_eq!(tab.url(), own);
    assert!(
        !seen.contains(&TabEvent::UrlChanged(next.clone())),
        "{seen:?}"
    );
    go.send(()).unwrap();
    until(
        &mut engine,
        &mut tab,
        |e| matches!(e, TabEvent::UrlChanged(u) if *u == next),
    );
    assert_eq!(tab.url(), next);
}
