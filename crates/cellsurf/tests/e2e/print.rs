//! `--print`: a page on stdout.

use std::process::{Command, Output};

use super::{is_root, serve, temp_home};

fn run(engine: &str, args: &[&str]) -> Output {
    let home = temp_home(&format!("print-{engine}-{}", args.join("").len()));
    let out = Command::new(env!("CARGO_BIN_EXE_cellsurf"))
        .args(["--engine", engine, "--temp-profile"])
        .args((engine == "cef" && is_root()).then_some("--no-sandbox"))
        .args(args)
        .env("CELLSURF_BLOCK_LISTS", "")
        .env("CELLSURF_HOME", home.join(".cellsurf"))
        .env("HOME", &home)
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .output()
        .expect("run cellsurf");
    let _ = std::fs::remove_dir_all(home);
    out
}

fn print(engine: &str) {
    let article = "Words of the article, enough of them to count as one. ".repeat(8);
    let page = format!(
        r#"<!doctype html><title>Printed</title><nav><a href="/menu">Menu</a></nav>
<article><h1>Heading</h1><p>{article}<a href="/next">Onward</a></p>
<ul><li>one<li>two</ul><pre>a  b
    c</pre></article><p hidden>unseen</p>
<script>alert(1); document.body.append("\x1b]52;c;eA==\x07 tail \u009b2J")</script>"#
    );
    let port = serve(vec![("/", page)]);
    let url = format!("http://127.0.0.1:{port}/");
    let printed = |args: &[&str]| {
        let out = run(engine, args);
        let text = String::from_utf8(out.stdout).expect("UTF-8");
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            text.chars()
                .all(|c| c == '\n' || c == '\t' || !c.is_control()),
            "control characters: {text:?}"
        );
        assert!(!text.contains("unseen"), "{text}");
        text
    };
    let has = |text: &str, want: &str| assert!(text.contains(want), "no {want:?} in {text:?}");

    let md = printed(&["--print", "md", &url]);
    has(&md, "\n# Heading\n");
    has(&md, &format!("[Onward]({url}next)"));
    has(&md, "\n- one\n- two\n");
    has(&md, "```\na  b\n    c\n```");
    has(&md, "[Menu]");

    let text = printed(&["--print", "text", &url]);
    has(&text, "Onward");
    has(&text, "tail");
    assert!(!text.contains("]("), "{text}");

    let json = printed(&["--print", "json", &url]);
    has(&json, &format!("{{\"url\":\"{url}\",\"title\":\"Printed\""));
    has(
        &json,
        &format!("{{\"text\":\"Onward\",\"url\":\"{url}next\"}}"),
    );
    has(&json, "\\u001b]52;c;eA==\\u0007");

    let reader = printed(&["--print", "md", "--reader", &url]);
    has(&reader, "# Heading");
    assert!(!reader.contains("Menu"), "{reader}");

    // nothing listens there
    let gone = run(engine, &["--print", "md", "http://127.0.0.1:9/"]);
    assert_eq!(gone.status.code(), Some(1));
    assert!(gone.stdout.is_empty(), "{:?}", gone.stdout);
}

#[test]
fn native_engine_prints_pages() {
    print("native");
}

#[test]
fn chromium_prints_pages() {
    if std::env::var("CELLSURF_E2E_CEF").ok().as_deref() != Some("1") {
        eprintln!("skipped: set CELLSURF_E2E_CEF=1 to run the Chromium end-to-end test");
        return;
    }
    print("cef");
}
