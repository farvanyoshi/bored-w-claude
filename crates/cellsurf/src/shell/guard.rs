//! What a page may do to the window around it, and how its address is
//! shown: the parts of the shell that a hostile page would like to abuse.

use std::time::{Duration, Instant};

use cs_term::width::{char_width, str_width, truncate};

/// How long after a click or key a page may still open a tab, once.
const ACTIVATION: Duration = Duration::from_secs(5);
/// Dialogs that may wait for an answer in one tab.
pub const MAX_DIALOGS: usize = 10;

/// At most one notification in this time.
pub const NOTIFICATION_EVERY: Duration = Duration::from_secs(2);

/// A site's notification as one line. The site comes first, so the text
/// can't pose as another's (nor as one of the terminal's own commands).
pub fn notification(origin: &str, title: &str, body: &str) -> String {
    let (_, host, _) = split(origin);
    let words = format!("{title} {body}");
    let words: Vec<&str> = words.split_whitespace().collect();
    let clean: String = words
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    format!("{}: {}", tail(host, 40), truncate(&clean, 200))
}

/// The user's place in the config file (`latitude, longitude`), as engines
/// take it.
pub fn place(s: &str) -> Option<String> {
    let (lat, lon) = s.split_once(',')?;
    let (lat, lon): (f64, f64) = (lat.trim().parse().ok()?, lon.trim().parse().ok()?);
    (lat.abs() <= 90.0 && lon.abs() <= 180.0).then(|| format!("{lat},{lon}"))
}

/// The user's last click or key in a page, until the page has used it.
#[derive(Default)]
pub struct Gesture(Option<Instant>);

impl Gesture {
    pub fn note(&mut self) {
        self.0 = Some(Instant::now());
    }

    /// May the page open a tab now? Only right after a click or a key, and
    /// one tab for each.
    pub fn take(&mut self) -> bool {
        self.0.take().is_some_and(|t| t.elapsed() < ACTIVATION)
    }
}

/// May the page at `from` send the user to `to`, in a new tab? Web pages
/// may not name local files, the browser's own pages, scripts or `data:`
/// documents, which would show under no site's name.
pub fn may_open(from: &str, to: &str) -> bool {
    let scheme = |u: &str| {
        u.trim_start()
            .split_once(':')
            .map(|(s, _)| s.to_ascii_lowercase())
            .unwrap_or_default()
    };
    match scheme(to).as_str() {
        "http" | "https" | "about" | "blob" => true,
        "file" => scheme(from) == "file",
        _ => false,
    }
}

/// An address in the parts that matter: what comes before the host, the
/// host with its port, the rest. A user name in front of the host is left
/// out, as it can pose as one (`https://bank.example@evil.example/`).
fn split(url: &str) -> (&str, &str, &str) {
    let Some(i) = url.find("://") else {
        return ("", "", url);
    };
    let (scheme, rest) = url.split_at(i + 3);
    let end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    let host = authority.rsplit('@').next().unwrap_or(authority);
    (scheme, host, path)
}

/// The end of `s`, at most `max` cells wide, with a `…` before it.
fn tail(s: &str, max: usize) -> String {
    if str_width(s) <= max {
        return s.to_string();
    }
    let mut w = 1; // the `…`
    let mut from = s.len();
    for (i, c) in s.char_indices().rev() {
        w += char_width(c);
        if w > max {
            break;
        }
        from = i;
    }
    if max == 0 {
        return String::new();
    }
    format!("…{}", &s[from..])
}

/// `url` in at most `width` cells, as its host and what comes before and
/// after it. The end of a host says whose it is, so a host that is too
/// long loses its start.
pub fn address(url: &str, width: usize) -> (String, String, String) {
    let (scheme, host, path) = split(url);
    let scheme = truncate(scheme, width);
    let room = width - str_width(&scheme).min(width);
    let host = tail(host, room);
    let room = room - str_width(&host).min(room);
    (scheme, host, truncate(path, room))
}

/// [`address`] in one piece.
pub fn address_line(url: &str, width: usize) -> String {
    let (a, b, c) = address(url, width);
    a + &b + &c
}

/// Text pasted into the address bar, without a `javascript:` in front:
/// "paste this into your address bar" must not run a script as the site.
pub fn pasted_address(text: &str) -> &str {
    const SCRIPT: &str = "javascript:";
    let mut t = text.trim_start_matches(|c: char| c.is_whitespace() || c.is_control());
    while t
        .get(..SCRIPT.len())
        .is_some_and(|s| s.eq_ignore_ascii_case(SCRIPT))
    {
        t = t[SCRIPT.len()..].trim_start_matches(|c: char| c.is_whitespace() || c.is_control());
    }
    t.trim_end()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notification_is_one_line_with_its_site() {
        let n = notification("https://a.example/x", "4;1\x1b]0;x\x07", "two\nlines");
        assert_eq!(n, "a.example: 4;1]0;x two lines");
        assert!(notification("https://a.example", &"x".repeat(9999), "").len() < 300);
    }

    #[test]
    fn a_place_is_two_numbers() {
        assert_eq!(place("52.5, -13.4").as_deref(), Some("52.5,-13.4"));
        for bad in ["", "52.5", "91,0", "0,181", "a,b", "NaN,0"] {
            assert_eq!(place(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_gesture_opens_one_tab() {
        let mut g = Gesture::default();
        assert!(!g.take());
        g.note();
        assert!(g.take());
        assert!(!g.take());
        g.0 = Instant::now().checked_sub(ACTIVATION);
        assert!(!g.take());
    }

    #[test]
    fn web_pages_open_web_pages() {
        let web = "https://a.example/";
        for ok in ["https://b.example/", "http://b.example/", "about:blank"] {
            assert!(may_open(web, ok), "{ok}");
        }
        for bad in [
            "file:///etc/passwd",
            " FILE:///etc/passwd",
            "chrome://settings",
            "view-source:https://a.example/",
            "javascript:alert(1)",
            "data:text/html,x",
        ] {
            assert!(!may_open(web, bad), "{bad}");
        }
        assert!(may_open("file:///a.html", "file:///b.html"));
    }

    #[test]
    fn an_address_shows_whose_it_is() {
        let at = |u, w| address_line(u, w);
        let u = "https://example.com/some/path?q";
        assert_eq!(at(u, 80), u);
        assert_eq!(at(u, 24), "https://example.com/som…");
        // a user name isn't a host
        for u in [
            "https://bank.example@evil.example/",
            "https://bank.example:x@evil.example/",
            "https://bank.example%2f@evil.example/",
        ] {
            assert_eq!(at(u, 80), "https://evil.example/", "{u}");
        }
        // a long host keeps its end
        let long = format!(
            "https://bank.example.{}.evil.example/login",
            "a".repeat(200)
        );
        for w in 24..200 {
            let s = at(&long, w);
            assert!(str_width(&s) <= w, "{w}: {s}");
            assert!(
                s.ends_with(".evil.example") && s.starts_with("https://…"),
                "{w}: {s}"
            );
        }
        for w in 0..24 {
            assert!(str_width(&at(&long, w)) <= w, "{w}");
        }
        assert_eq!(at("about:blank", 80), "about:blank");
        assert_eq!(at("", 5), "");
    }

    #[test]
    fn a_pasted_script_loses_its_scheme() {
        assert_eq!(
            pasted_address(" https://a.example/ \n"),
            "https://a.example/"
        );
        for p in [
            "javascript:alert(1)",
            " JavaScript: javascript:alert(1)",
            "\u{1}\tjavascript:\njavascript:alert(1)",
        ] {
            assert_eq!(pasted_address(p), "alert(1)", "{p:?}");
        }
        assert_eq!(pasted_address("é"), "é");
        assert_eq!(pasted_address("javascripté:"), "javascripté:");
    }
}
