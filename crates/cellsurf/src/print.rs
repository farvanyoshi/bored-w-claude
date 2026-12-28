//! `--print`: a page on stdout, as text, Markdown or JSON, for scripts and
//! pipes. All of it is the page's to choose, so nothing in it may reach a
//! terminal as a control code, wherever stdout leads now.

use std::io::{self, Write};

use cs_term::text::{json_string, safe_text};
use cs_xdiff::dump::Dump;

use crate::args::{Args, Format};

const SCRIPT: &str = include_str!("print.js");

/// What [`write()`] needs asked of the page.
pub fn scripts(args: &Args) -> Vec<String> {
    let Some(format) = args.print else {
        return Vec::new();
    };
    let what = match format {
        Format::Text => "text",
        Format::Markdown => "md",
        Format::Json => "json",
    };
    page_scripts(what, args.reader)
}

/// The scripts that read a page; the last one answers (see print.js).
pub fn page_scripts(what: &str, reader: bool) -> Vec<String> {
    let reader = reader.then(|| crate::shell::READER.to_string());
    reader
        .into_iter()
        .chain([format!("{SCRIPT}('{what}')")])
        .collect()
}

/// Write the page to `out`. An error if it did not load.
pub fn write(
    out: &mut dyn Write,
    format: Format,
    d: &Dump,
    say: &dyn Fn(&str),
) -> Result<(), String> {
    if d.failed {
        return Err(format!("could not load {}", safe_text(&d.url)));
    }
    // (with --reader, its answer comes before the page's)
    if d.answers.len() > 1 && d.answers[0] == "nothing" {
        say("cellsurf: no article found, so this is the whole page");
    }
    let answer = d.answers.last().map_or("", |a| a.as_str());
    match out.write_all(render(format, &d.url, answer).as_bytes()) {
        // (`| head` has read enough)
        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => Err(format!("stdout: {e}")),
        _ => Ok(()),
    }
}

/// `answer` is what print.js gave: the title, the text, and then each link's
/// text and address, with NULs between.
fn render(format: Format, url: &str, answer: &str) -> String {
    let mut parts = answer.split('\0');
    let title = parts.next().unwrap_or_default();
    let body = parts.next().unwrap_or_default().trim_matches('\n');
    if format != Format::Json {
        let mut out = lines(body);
        if !out.is_empty() {
            out.push('\n');
        }
        return out;
    }
    let mut links = Vec::new();
    while let (Some(text), Some(href)) = (parts.next(), parts.next()) {
        links.push(format!(
            "{{\"text\":{},\"url\":{}}}",
            json_string(text),
            json_string(href)
        ));
    }
    format!(
        "{{\"url\":{},\"title\":{},\"text\":{},\"links\":[{}]}}\n",
        json_string(url),
        json_string(title),
        json_string(body),
        links.join(",")
    )
}

/// Keep line breaks and tabs, and no other control characters.
fn lines(text: &str) -> String {
    let line = |l: &str| {
        let cells: Vec<_> = l.split('\t').map(safe_text).collect();
        cells.join("\t")
    };
    let all: Vec<_> = text.split('\n').map(line).collect();
    all.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_control_codes_come_out() {
        let answer = "T\x1b]0;x\x07\0a\tb\x1b[2J\r\n\u{9b}31m\u{202e}c\0go\0https://a/\u{1b}";
        for format in [Format::Text, Format::Markdown, Format::Json] {
            let out = render(format, "https://a/", answer);
            assert!(
                out.chars()
                    .all(|c| c == '\n' || c == '\t' || !c.is_control()),
                "{out:?}"
            );
            assert!(!out.contains('\u{202e}'), "{out:?}");
        }
        assert_eq!(render(Format::Text, "", answer), "a\tb [2J \n 31mc\n");
    }

    #[test]
    fn json_keeps_everything() {
        let out = render(
            Format::Json,
            "https://a/?q=\"",
            "T\\\0one\ntwo\u{1b}\u{10eeee}\0x\0https://b/",
        );
        assert_eq!(
            out,
            "{\"url\":\"https://a/?q=\\\"\",\"title\":\"T\\\\\",\
             \"text\":\"one\\ntwo\\u001b\\udbfb\\udeee\",\
             \"links\":[{\"text\":\"x\",\"url\":\"https://b/\"}]}\n"
        );
    }
}
