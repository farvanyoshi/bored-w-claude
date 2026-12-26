//! The reader view (`gr`), in both engines, with graphics and without.

use super::*;

const WAIT: Duration = Duration::from_secs(20);

/// An article among all that others put around theirs. Its policy allows no
/// styles, its script follows links by itself, and it breaks what it can.
fn article() -> String {
    let text = "Plain words of the story, one after the other, and then some more of them. ";
    format!(
        "<!doctype html><html><head><title>Story</title>\
         <meta http-equiv='Content-Security-Policy' content=\"style-src 'none'\">\
         <meta name=author content='A. Writer'></head>\
         <body bgcolor=red><nav>NAVIGATION bar</nav>\
         <div class='cookie-banner'><p>COOKIES are good for you. {text}</p></div>\
         <div class='page'><div class='content'><h1>The headline</h1>\
         <p>{text}{text}</p>\
         <div class='share social'>SHARE this</div>\
         <p>Read <a href='/next'>the next part</a> too. {text}</p>\
         <pre>let a = 1;\n  let b = 2;</pre>\
         <p hidden>HIDDEN words. {text}</p>\
         <script>var SCRIPTED = 'text';</script></div>\
         <div class='sidebar'><p>SIDEBAR. {text}</p></div></div>\
         <footer>FOOTER here</footer>\
         <script>document.addEventListener('click', function (e) {{\
         e.preventDefault(); document.title = 'router'; }});</script></body></html>"
    )
}

fn reader_view(engine: &str) {
    let next = "<!doctype html><title>next part</title><p>short</p>".to_string();
    let (port, _) = serve_logged(vec![("/", article()), ("/next", next)]);
    let url = format!("http://127.0.0.1:{port}/");
    let args = ["--engine", engine, "--headless", &url];
    let junk = [
        "NAVIGATION",
        "COOKIES",
        "SHARE",
        "HIDDEN",
        "SCRIPTED",
        "SIDEBAR",
        "FOOTER",
    ];

    // without graphics, where the words can be read
    let home = temp_home(&format!("reader-{engine}"));
    let mut t = Term::spawn_as(Profile::Plain, &args, &home, &[]);
    let page = |s: &VirtualScreen| anywhere(s, "The headline") && anywhere(s, "NAVIGATION");
    t.wait_for("the page", WAIT, page);
    t.send(b"gr");
    t.wait_for("the article", WAIT, |s| {
        anywhere(s, "A. Writer · 127.0.0.1")
            && anywhere(s, "The headline")
            && anywhere(s, "Plain words")
            && anywhere(s, "  let b = 2;")
            && !junk.iter().any(|j| anywhere(s, j))
    });
    assert!(tabs_show(&t.screen, "Story"), "the title is lost");
    assert!(t.screen.row_text(1).contains(&url), "the address is lost");
    t.send(b":reader\r");
    t.wait_for("the page again", WAIT, page);
    t.send(b"gr");
    t.wait_for("the article again", WAIT, |s| anywhere(s, "A. Writer"));
    // a link goes where it says, and there is no article there
    t.send(b"f");
    t.wait_for("the hint", WAIT, |s| status_shows(s, "type a hint label"));
    t.send(b"a");
    t.wait_for("the next page", WAIT, |s| tabs_show(s, "next part"));
    t.wait_for("its text", WAIT, |s| anywhere(s, "short"));
    t.send(b"gr");
    t.wait_for("the refusal", WAIT, |s| status_shows(s, "no article found"));
    drop(t);

    // with graphics: the page is red, the article on paper
    let mut t = Term::spawn_as(Profile::Kitty, &args, &home, &[]);
    t.wait_for("red", WAIT, |s| red_at(s, 990, 500));
    t.send(b"gr");
    t.wait_for("paper", WAIT, |s| {
        s.pixel(990, 500).iter().all(|c| *c > 230)
    });
    t.send(b"gr");
    t.wait_for("red again", WAIT, |s| red_at(s, 990, 500));
    drop(t);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn native_engine_shows_the_article_only() {
    reader_view("native");
}

#[test]
fn chromium_shows_the_article_only() {
    if std::env::var("CELLSURF_E2E_CEF").ok().as_deref() != Some("1") {
        eprintln!("skipped: set CELLSURF_E2E_CEF=1");
        return;
    }
    reader_view("cef");
}
