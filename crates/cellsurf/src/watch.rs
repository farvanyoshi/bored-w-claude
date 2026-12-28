//! Watching pages for changes (`:watch` and `--watch`): what of a page is
//! compared, what is new in it, and the file of watched pages. A page's
//! text is the page's to choose, so it is made safe before it is kept or
//! shown.

use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

use cs_api::Engine;
use cs_term::text::safe_text;
use cs_xdiff::dump;

/// The least and the usual number of minutes between two looks at a page.
pub const MIN_MINUTES: u64 = 1;
pub const USUAL_MINUTES: u64 = 10;
/// The most of a page that is compared: lines, and bytes of one.
const MAX_LINES: usize = 2000;
const MAX_LINE: usize = 300;

/// The lines of what print.js answered (title, NUL, text), without empty
/// ones.
pub fn lines(answer: &str) -> Vec<String> {
    let text = answer.split('\0').nth(1).unwrap_or_default();
    let line = |l: &str| {
        let l = safe_text(l);
        let words: Vec<&str> = l.split_whitespace().collect();
        let mut line = words.join(" ");
        line.truncate(line.floor_char_boundary(MAX_LINE));
        (!line.is_empty()).then_some(line)
    };
    text.split('\n').filter_map(line).take(MAX_LINES).collect()
}

/// A line without its "5 minutes ago", which changes by itself.
fn key(line: &str) -> String {
    const UNITS: [&str; 10] = [
        "sec", "second", "min", "minute", "hr", "hour", "day", "week", "month", "year",
    ];
    let mut words: Vec<&str> = Vec::new();
    for w in line.split(' ') {
        let ago = w.trim_end_matches(|c: char| c.is_ascii_punctuation()) == "ago";
        if let (true, [.., n, unit]) = (ago, words.as_slice()) {
            let number = matches!(*n, "a" | "an") || n.parse::<u32>().is_ok();
            if number && UNITS.contains(&unit.trim_end_matches('s')) {
                words.truncate(words.len() - 2);
                continue;
            }
        }
        words.push(w);
    }
    words.join(" ")
}

/// What `new` has lost (`- line`) and gained (`+ line`) since `old`, in the
/// page's order.
pub fn changes(old: &[String], new: &[String]) -> Vec<String> {
    let keyed = |all: &[String]| -> Vec<(String, String)> {
        let all = all.iter().map(|l| (key(l), l.clone()));
        all.filter(|(k, _)| !k.is_empty()).collect()
    };
    let (a, b) = (keyed(old), keyed(new));
    let same = |(x, y): &(&(String, String), &(String, String))| x.0 == y.0;
    let head = a.iter().zip(&b).take_while(same).count();
    let (a, b) = (&a[head..], &b[head..]);
    let tail = a.iter().rev().zip(b.iter().rev()).take_while(same).count();
    let (a, b) = (&a[..a.len() - tail], &b[..b.len() - tail]);
    // the longest common subsequence of a[i..] and b[j..], for each i and j
    let w = b.len() + 1;
    let mut most = vec![0u16; (a.len() + 1) * w];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            most[i * w + j] = if a[i].0 == b[j].0 {
                most[(i + 1) * w + j + 1] + 1
            } else {
                most[(i + 1) * w + j].max(most[i * w + j + 1])
            };
        }
    }
    let (mut i, mut j, mut out) = (0, 0, Vec::new());
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i].0 == b[j].0 {
            (i, j) = (i + 1, j + 1);
        } else if j == b.len() || (i < a.len() && most[(i + 1) * w + j] >= most[i * w + j + 1]) {
            out.push(format!("- {}", a[i].1));
            i += 1;
        } else {
            out.push(format!("+ {}", b[j].1));
            j += 1;
        }
    }
    out
}

/// A watched page, as the browser keeps it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Watch {
    pub url: String,
    pub engine: String,
    pub minutes: u64,
    /// Only the article is compared.
    pub reader: bool,
    /// When it was last looked at (seconds since 1970; 0: never).
    pub checked: u64,
    /// The user has not seen the changes.
    pub unseen: bool,
    /// The last look got nothing to compare.
    pub failed: bool,
    /// The page as it was; empty before the first look.
    pub text: Vec<String>,
    pub changes: Vec<String>,
}

/// The file has a line `@…` per page, followed by its text (`=line`) and
/// changes (`+ line`, `- line`).
pub fn load(path: &Path) -> Vec<Watch> {
    let file = std::fs::read_to_string(path).unwrap_or_default();
    let mut all: Vec<Watch> = Vec::new();
    for line in file.lines() {
        if let Some(head) = line.strip_prefix('@') {
            let f: Vec<&str> = head.split('\t').collect();
            if let [url, engine, minutes, reader, checked, unseen, failed] = f[..] {
                all.push(Watch {
                    url: url.into(),
                    engine: engine.into(),
                    minutes: minutes.parse().unwrap_or(USUAL_MINUTES).max(MIN_MINUTES),
                    reader: reader == "1",
                    checked: checked.parse().unwrap_or(0),
                    unseen: unseen == "1",
                    failed: failed == "1",
                    ..Watch::default()
                });
            }
        } else if let Some(w) = all.last_mut() {
            match line.strip_prefix('=') {
                Some(text) => w.text.push(text.into()),
                None => w.changes.push(line.into()),
            }
        }
    }
    all
}

pub fn save(path: &Path, all: &[Watch]) -> io::Result<()> {
    let mut out = Vec::new();
    for w in all {
        let flag = u8::from;
        writeln!(
            out,
            "@{}\t{}\t{}\t{}\t{}\t{}\t{}",
            safe_text(&w.url),
            w.engine,
            w.minutes,
            flag(w.reader),
            w.checked,
            flag(w.unseen),
            flag(w.failed),
        )?;
        for l in &w.text {
            writeln!(out, "={l}")?;
        }
        for l in &w.changes {
            writeln!(out, "{l}")?;
        }
    }
    let new = path.with_extension("new");
    std::fs::write(&new, out)?;
    std::fs::rename(new, path)
}

/// `--watch`: look at the page every so often until it changes, print how,
/// and stop.
pub fn run(
    engine: &mut dyn Engine,
    url: &str,
    opts: &dump::Options,
    minutes: u64,
    out: &mut dyn Write,
    say: &dyn Fn(&str),
) -> Result<(), String> {
    let mut old: Option<Vec<String>> = None;
    loop {
        let seen = dump::render(engine, url, opts, say).and_then(|d| {
            if d.failed {
                return Err(format!("could not load {}", safe_text(&d.url)));
            }
            let new = lines(d.answers.last().map_or("", |a| a.as_str()));
            match new.is_empty() {
                true => Err("the page shows no text".into()),
                false => Ok(new),
            }
        });
        match (seen, &old) {
            (Ok(new), None) => {
                say(&format!(
                    "cellsurf: watching, every {minutes} min (Ctrl-C stops)"
                ));
                old = Some(new);
            }
            (Ok(new), Some(old)) => {
                let changed = changes(old, &new);
                if !changed.is_empty() {
                    let text = changed.join("\n") + "\n";
                    return match out.write_all(text.as_bytes()) {
                        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => {
                            Err(format!("stdout: {e}"))
                        }
                        _ => Ok(()),
                    };
                }
            }
            (Err(e), None) => return Err(e),
            (Err(e), Some(_)) => say(&format!("cellsurf: {e}; trying again in {minutes} min")),
        }
        std::thread::sleep(Duration::from_secs(minutes.saturating_mul(60)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(t: &str) -> Vec<String> {
        lines(&format!("title\0{t}"))
    }

    #[test]
    fn lines_are_safe_and_not_empty() {
        assert_eq!(
            text("  a \t b \n\n\x1b]0;x\x07\n\u{202e}c"),
            ["a b", "]0;x", "c"]
        );
        assert_eq!(text(&"x\n".repeat(9999)).len(), MAX_LINES);
        assert!(text(&"é".repeat(999))[0].len() <= MAX_LINE);
    }

    #[test]
    fn changes_are_in_order() {
        let old = text("top\nItem A\nin stock\nItem B\nsold out\nend");
        let new = text("top\nItem A\nsold out\nItem B\nin stock\nend\nmore");
        let d = changes(&old, &new);
        assert_eq!(
            d,
            ["- in stock", "- Item B", "+ Item B", "+ in stock", "+ more"]
        );
        assert!(changes(&old, &old).is_empty());
        assert_eq!(changes(&[], &text("a")), ["+ a"]);
        assert_eq!(changes(&text("a"), &[]), ["- a"]);
    }

    #[test]
    fn the_passing_of_time_is_no_change() {
        let old = text("by ann 5 minutes ago | hide\nan hour ago\nprice 5");
        let new = text("by ann 2 hours ago | hide\n3 days ago\nprice 5");
        assert!(changes(&old, &new).is_empty());
        assert_eq!(key("long ago"), "long ago");
        assert_eq!(key("5 apples ago"), "5 apples ago");
        assert_eq!(changes(&old, &text("price 6")).len(), 3);
    }

    #[test]
    fn the_file_keeps_everything() {
        let path = std::env::temp_dir().join(format!("cellsurf-watch-{}", std::process::id()));
        let all = vec![
            Watch {
                url: "https://a.example/".into(),
                engine: "native".into(),
                minutes: 5,
                reader: true,
                checked: 7,
                unseen: true,
                failed: false,
                text: vec!["@not a page".into(), "=".into(), "- x".into()],
                changes: vec!["+ new".into(), "- =old".into()],
            },
            Watch {
                url: "file:///x".into(),
                engine: "cef".into(),
                minutes: 10,
                ..Watch::default()
            },
        ];
        save(&path, &all).unwrap();
        assert_eq!(load(&path), all);
        std::fs::remove_file(&path).unwrap();
        assert!(load(&path).is_empty());
    }
}
