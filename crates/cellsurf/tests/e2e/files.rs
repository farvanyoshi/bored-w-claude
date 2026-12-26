//! What a page from the disk can get the user to see of their other files.

use super::*;

const S20: Duration = Duration::from_secs(20);

/// A page from the disk that names hidden files (one of them HTML) and a file of no web type,
/// by every way a page has to open one, with and without the user's clicks.
/// Neither is shown, in this tab or a new one, and neither comes back after a
/// restart. Two things hold this: the shell drops every address of a file
/// that the page process may not have (`Core::check` in cs-remote), and
/// opening a tab gives it no right to a file.
#[test]
fn a_page_from_the_disk_cannot_get_other_files_shown() {
    if cfg!(not(target_os = "linux")) {
        return; // the page process is locked in on Linux only
    }
    let home = temp_home("files-from-a-page");
    let site = home.join("site");
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::create_dir_all(&site).unwrap();
    let secret = home.join(".ssh/id_rsa");
    let notes = home.join("notes.txt");
    std::fs::write(&secret, "TOPSECRET-KEY").unwrap();
    std::fs::write(&notes, "TOPSECRET-NOTES").unwrap();
    // (shown, it would run with the rights of a page from the disk)
    let saved = home.join(".ssh/saved.html");
    std::fs::write(&saved, "<p>TOPSECRET-PAGE</p>").unwrap();
    let h = format!("file://{}", saved.display());
    let (s, n) = (
        format!("file://{}", secret.display()),
        format!("file://{}", notes.display()),
    );
    let page = site.join("page.html");
    let html = format!(
        r#"<!doctype html><title>attack</title>
<p><a id=a href="{s}" target=_blank>steal-blank</a></p>
<p><a href="{n}" target=_blank>notes-blank</a></p>
<p><button onclick="window.open('{s}')">steal-open</button></p>
<p><a href="{h}" target=_blank>html-blank</a></p>
<p><a href="{n}">notes-same</a></p>
<script>a.click(); window.open('{n}'); window.open('{h}')</script>"#
    );
    std::fs::write(&page, html).unwrap();
    let url = format!("file://{}", page.display());
    let store = home.join("cellsurf");
    let args = ["--engine", "native", "--headless"];
    let with_url: Vec<&str> = args.iter().copied().chain([url.as_str()]).collect();
    let unseen = |t: &Term, what: &str| {
        assert!(!anywhere(&t.screen, "TOPSECRET"), "{what}");
        assert!(tab_position(&t.screen, 1, 1), "a new tab: {what}");
    };

    let mut t = Term::spawn_as(Profile::Plain, &with_url, &store, &[]);
    t.wait_for("the page", S20, |s| find_text(s, "notes-same").is_some());
    t.pump(Duration::from_secs(1));
    unseen(&t, "by script alone");
    for label in ["steal-blank", "notes-blank", "steal-open", "html-blank"] {
        // left (open) and middle (open behind)
        for button in [0, 1] {
            let (x, y) = find_text(&t.screen, label).expect(label);
            t.mouse(35, x, y, true);
            t.pump(Duration::from_millis(300));
            t.mouse(button, x, y, true);
            t.mouse(button, x, y, false);
            t.pump(Duration::from_millis(700));
            unseen(&t, &format!("{label}, button {button}"));
        }
        // the menu offers no way to the link
        let (x, y) = find_text(&t.screen, label).expect(label);
        t.mouse(2, x, y, true);
        t.mouse(2, x, y, false);
        t.wait_for("the menu", S20, |s| anywhere(s, "Close menu"));
        assert!(!anywhere(&t.screen, "Open link"), "{label}");
        t.send(b"\x1b");
        t.wait_for("no menu", S20, |s| !anywhere(s, "Close menu"));
    }
    // in the same tab the page process asks for the file, and is refused
    let (x, y) = find_text(&t.screen, "notes-same").unwrap();
    t.click(x, y);
    t.wait_for("the refusal", S20, |s| {
        anywhere(s, "a page may not open this file")
    });
    unseen(&t, "in the same tab");
    t.send(b"q");
    assert!(t.wait_exit(Duration::from_secs(10)), "did not quit");
    let session = std::fs::read_to_string(store.join("session")).unwrap_or_default();
    assert!(session.contains("page.html"), "{session}");
    assert!(
        !session.contains("id_rsa")
            && !session.contains("notes.txt")
            && !session.contains("saved.html"),
        "{session}"
    );
}
