//! Tabs that come back after quitting and crashing, private tabs, the search
//! engine, `:settings` and `:import`.

use super::*;

const S20: Duration = Duration::from_secs(20);

fn pages() -> Vec<(&'static str, String)> {
    let page = |name: &str| {
        format!(
            "<!doctype html><title>page {name}</title>\
             <body style='margin:0;background:white'>\
             <div style='height:200px;background:rgb(255,0,0)'></div><h1>body {name}</h1>"
        )
    };
    vec![("/one", page("one")), ("/two", page("two"))]
}

/// The requests for `path` so far.
fn gets(log: &Mutex<Vec<String>>, path: &str) -> usize {
    let start = format!("GET {path} ");
    let log = log.lock().unwrap();
    log.iter().filter(|r| r.starts_with(&start)).count()
}

fn quit(t: &mut Term) {
    t.send(b"q");
    assert!(t.wait_exit(Duration::from_secs(10)), "did not quit");
}

fn read(home: &std::path::Path, name: &str) -> String {
    std::fs::read_to_string(home.join(name)).unwrap_or_default()
}

/// Open `url` in a new tab with `key` (`t`, or `P` for a private one).
fn open_tab(t: &mut Term, key: &str, url: &str) {
    t.send(key.as_bytes());
    t.pump(Duration::from_millis(200));
    t.send(url.as_bytes());
    t.send(b"\r");
}

fn tabs_come_back(engine: &str) {
    let modes: [(Profile, &[&str]); 4] = [
        (Profile::Xterm, &[]),
        (Profile::Kitty, &[]),
        (Profile::Xterm, &["--protocol", "iterm2"]),
        (Profile::Plain, &[]),
    ];
    for (i, (profile, extra)) in modes.into_iter().enumerate() {
        let (port, log) = serve_logged(pages());
        let home = temp_home(&format!("restore-{engine}-{i}"));
        let one = format!("http://127.0.0.1:{port}/one");
        let two = format!("http://127.0.0.1:{port}/two");
        let mut args = vec!["--engine", engine, "--headless"];
        args.extend(extra);
        let mode = format!("{engine} {profile:?} {extra:?}");

        let with_url: Vec<&str> = args.iter().copied().chain([one.as_str()]).collect();
        let mut t = Term::spawn_as(profile, &with_url, &home, &[]);
        t.wait_for(&format!("page one ({mode})"), S20, |s| {
            tabs_show(s, "page one")
        });
        open_tab(&mut t, "t", &two);
        t.wait_for(&format!("page two ({mode})"), S20, |s| {
            tabs_show(s, "page two") && tab_position(s, 2, 2)
        });
        quit(&mut t);
        let before = gets(&log, "/one");

        // back again: both tabs, the second in front, the first not loaded
        let mut t = Term::spawn_as(profile, &args, &home, &[]);
        t.wait_for(&format!("both tabs ({mode})"), S20, |s| {
            tabs_show(s, "page one") && tabs_show(s, "page two") && tab_position(s, 2, 2)
        });
        t.wait_for(&format!("the page of the second ({mode})"), S20, |s| {
            anywhere(s, "body two") || red_at(s, 500, 100)
        });
        t.pump(Duration::from_millis(500));
        assert_eq!(gets(&log, "/one"), before, "loaded before shown ({mode})");
        t.send(b"K");
        // (the status line knows the title before the page has been asked for)
        t.wait_for(&format!("the first ({mode})"), S20, |s| {
            tab_position(s, 1, 2) && status_shows(s, "page one") && gets(&log, "/one") > before
        });
        assert_eq!(gets(&log, "/one"), before + 1, "{mode}");
        // and a click reaches it
        t.wait_for(&format!("its page ({mode})"), S20, |s| {
            anywhere(s, "body one") || red_at(s, 500, 100)
        });
        quit(&mut t);

        // an address on the command line goes after them
        let mut t = Term::spawn_as(profile, &with_url, &home, &[]);
        t.wait_for(&format!("a third ({mode})"), S20, |s| {
            tab_position(s, 3, 3) && tabs_show(s, "page two")
        });
        quit(&mut t);
        let _ = std::fs::remove_dir_all(&home);
    }
}

#[test]
fn native_engine_tabs_come_back_in_every_graphics_mode() {
    tabs_come_back("native");
}

#[test]
fn chromium_tabs_come_back_in_every_graphics_mode() {
    if std::env::var("CELLSURF_E2E_CEF").ok().as_deref() != Some("1") {
        eprintln!("skipped: set CELLSURF_E2E_CEF=1");
        return;
    }
    tabs_come_back("cef");
}

#[test]
fn tabs_come_back_after_a_crash_but_not_for_ever() {
    let (port, _) = serve_logged(pages());
    let home = temp_home("crash");
    let one = format!("http://127.0.0.1:{port}/one");
    let two = format!("http://127.0.0.1:{port}/two");
    let args = ["--engine", "native"];

    let mut t = Term::spawn(&["--engine", "native", &one], &home);
    t.wait_for("page one", S20, |s| tabs_show(s, "page one"));
    open_tab(&mut t, "t", &two);
    t.wait_for("page two", S20, |s| tabs_show(s, "page two"));
    let end = Instant::now() + S20;
    while !read(&home, "session").contains(&two) {
        assert!(Instant::now() < end, "{:?}", read(&home, "session"));
        t.pump(Duration::from_millis(100));
    }
    drop(t); // killed, with no time to say goodbye

    // twice more, each dying soon after the tabs are back
    for n in 1..=2 {
        let mut t = Term::spawn(&args, &home);
        t.wait_for("the tabs after a crash", S20, |s| {
            tabs_show(s, "page one") && tab_position(s, 2, 2)
        });
        assert!(read(&home, "session").contains(&format!("unsettled\t{n}\n")));
        drop(t);
    }
    // then they are left alone, until asked for
    let mut t = Term::spawn(&args, &home);
    t.wait_for("the refusal", S20, |s| {
        status_shows(s, "tabs not reopened") && tab_position(s, 1, 1)
    });
    t.send(b":restore\r");
    t.wait_for("the tabs on request", S20, |s| {
        tabs_show(s, "page one") && tab_position(s, 2, 3)
    });
    quit(&mut t);
    // a run that quits counts as none that died
    assert!(read(&home, "session").contains("unsettled\t0\n"));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn restore_can_be_turned_off() {
    let (port, _) = serve_logged(pages());
    let home = temp_home("restore-off");
    std::fs::write(home.join("config"), "restore = no\n").unwrap();
    let one = format!("http://127.0.0.1:{port}/one");
    let mut t = Term::spawn(&["--engine", "native", &one], &home);
    t.wait_for("page one", S20, |s| tabs_show(s, "page one"));
    quit(&mut t);
    let mut t = Term::spawn(&["--engine", "native"], &home);
    t.wait_for("the start page only", S20, |s| {
        tabs_show(s, "cellsurf") && tab_position(s, 1, 1)
    });
    t.send(b":restore\r");
    t.wait_for("the tab on request", S20, |s| {
        tabs_show(s, "page one") && tab_position(s, 2, 2)
    });
    quit(&mut t);
    let _ = std::fs::remove_dir_all(&home);
}

/// Says whether it finds a cookie and a stored value from before, then
/// leaves them; and hears other pages that open.
const WHO: &str = r#"<!doctype html><title>who</title><body><h1 id=o></h1><p id=h></p>
<script>
var had = /seen=1/.test(document.cookie), kept = localStorage.getItem('k');
document.cookie = 'seen=1; Max-Age=3600';
localStorage.setItem('k', 'v');
o.textContent = (had ? 'cookie ' : 'fresh ') + (kept ? 'stored' : 'empty');
var c = new BroadcastChannel('c');
c.onmessage = function (e) { h.textContent += ' heard-' + e.data; };
c.postMessage(location.pathname.slice(1));
</script>"#;

fn private_tabs(engine: &'static str) {
    let (port, _) = serve_logged(vec![("/open", WHO.into()), ("/shy", WHO.into())]);
    let home = temp_home(&format!("private-{engine}"));
    let open = format!("http://127.0.0.1:{port}/open");
    let shy = format!("http://127.0.0.1:{port}/shy");
    let args = ["--engine", engine, "--headless", &open];
    let mut t = Term::spawn_as(Profile::Plain, &args, &home, &[]);
    let wait = Duration::from_secs(40);
    let sees = |t: &mut Term, what: &str, text: &str, private: bool| {
        t.wait_for(&format!("{what} ({engine})"), wait, |s| {
            anywhere(s, text) && status_shows(s, "PRIVATE") == private
        });
    };
    sees(&mut t, "the first visit", "fresh empty", false);

    open_tab(&mut t, "P", &shy);
    sees(&mut t, "a private tab knows nothing", "fresh empty", true);
    // another tab from a private one is private, and they share
    open_tab(&mut t, "t", &shy);
    sees(&mut t, "private tabs share", "cookie stored", true);
    t.send(b"K");
    sees(&mut t, "the first private one heard it", "heard-shy", true);
    t.send(b"K");
    sees(&mut t, "the normal tab", "fresh empty", false);
    assert!(
        !anywhere(&t.screen, "heard"),
        "a normal tab heard a private one ({engine})"
    );

    // closing the last private tab forgets
    t.send(b"Jxx");
    t.wait_for(&format!("one tab ({engine})"), wait, |s| {
        tab_position(s, 1, 1)
    });
    t.pump(Duration::from_secs(1));
    open_tab(&mut t, "P", &shy);
    sees(&mut t, "forgotten", "fresh empty", true);

    // and the normal tabs still have their own
    t.send(b"K");
    sees(&mut t, "the normal tab again", "fresh empty", false);
    open_tab(&mut t, "t", &open);
    sees(&mut t, "normal tabs remember", "cookie stored", false);
    quit(&mut t);
    for name in ["history", "session"] {
        let text = read(&home, name);
        assert!(text.contains("/open"), "{name} ({engine}): {text:?}");
        assert!(!text.contains("/shy"), "{name} ({engine}): {text:?}");
    }
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn native_engine_private_tabs_leave_nothing() {
    private_tabs("native");
}

#[test]
fn chromium_private_tabs_leave_nothing() {
    if std::env::var("CELLSURF_E2E_CEF").ok().as_deref() != Some("1") {
        eprintln!("skipped: set CELLSURF_E2E_CEF=1");
        return;
    }
    private_tabs("cef");
}

#[test]
fn a_private_window_writes_nothing_down() {
    let (port, _) = serve_logged(pages());
    let home = temp_home("private-window");
    let one = format!("http://127.0.0.1:{port}/one");
    let mut t = Term::spawn(&["--engine", "native", "--private", &one], &home);
    t.wait_for("page one", S20, |s| {
        tabs_show(s, "page one") && status_shows(s, "PRIVATE")
    });
    // even a tab asked for as a normal one
    t.send(b":normal\r");
    t.wait_for("a second tab", S20, |s| {
        tab_position(s, 2, 2) && status_shows(s, "PRIVATE")
    });
    quit(&mut t);
    let left: Vec<_> = std::fs::read_dir(&home)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(left.is_empty(), "{left:?}");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn settings_search_and_import_work() {
    let (port, log) = serve_logged(pages());
    let home = temp_home("settings");
    let one = format!("http://127.0.0.1:{port}/one");
    let mut t = Term::spawn(&["--engine", "native", &one], &home);
    t.wait_for("page one", S20, |s| tabs_show(s, "page one"));

    // the list, and Enter on its first row, the search engine
    t.send(b":settings\r");
    t.wait_for("the settings", S20, |s| {
        anywhere(s, "search engine") && anywhere(s, "duckduckgo")
    });
    t.send(b"\r");
    t.wait_for("the next choice", S20, |s| anywhere(s, "google"));
    assert!(read(&home, "config").contains("search = google\n"));
    t.send(b"\x1b");
    t.pump(Duration::from_millis(500));

    // an address of one's own
    t.send(format!(":set search http://127.0.0.1:{port}/find?q=%s\r").as_bytes());
    t.wait_for("it set", S20, |s| status_shows(s, "search = "));
    t.send(b"o");
    t.pump(Duration::from_millis(200));
    t.send(b"two words\r");
    let end = Instant::now() + S20;
    while gets(&log, "/find?q=two+words") == 0 {
        assert!(Instant::now() < end, "{:?}", log.lock().unwrap());
        t.pump(Duration::from_millis(100));
    }
    t.send(b":set zoom lots\r");
    t.wait_for("a refusal", S20, |s| status_shows(s, "zoom: a number"));

    let file = home.join("exported.html");
    std::fs::write(
        &file,
        "<!DOCTYPE NETSCAPE-Bookmark-file-1><DL><DT><A HREF=\"https://kept.example/\">Kept one</A></DL>",
    )
    .unwrap();
    t.send(format!(":import {}\r", file.display()).as_bytes());
    t.wait_for("the import", S20, |s| {
        status_shows(s, "imported 1 bookmarks")
    });
    t.send(b"b");
    t.wait_for("the bookmark", S20, |s| anywhere(s, "Kept one"));
    assert!(read(&home, "bookmarks").contains("https://kept.example/\tKept one"));
    let _ = std::fs::remove_dir_all(&home);
}
