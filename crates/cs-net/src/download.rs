//! Saving what a server sends: which responses are downloads, what the
//! file is called, and writing it without touching anything else. The
//! name comes from the server, so it is never trusted as a path.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::http::Response;
use crate::url::percent_decode_str;

/// Longest file name, in bytes (most file systems allow 255; this leaves
/// room for a number in front).
const MAX_NAME: usize = 200;

/// Does the server ask for this response to be saved, not shown
/// (`Content-Disposition: attachment`)? Sites rely on it to keep files
/// their users uploaded from running as pages of the site.
pub fn is_attachment(r: &Response) -> bool {
    r.headers.get("content-disposition").is_some_and(|v| {
        let kind = v.split(';').next().unwrap_or("").trim();
        // RFC 6266: an unknown type is handled as attachment
        !kind.is_empty() && !kind.contains('=') && !kind.eq_ignore_ascii_case("inline")
    })
}

/// The `filename*` or `filename` parameter of a Content-Disposition value.
fn disposition_name(v: &str) -> Option<String> {
    let mut plain = None;
    let mut rest = v.split_once(';')?.1;
    loop {
        let (key, after) = rest.split_once('=')?;
        let after = after.trim_start();
        let (value, tail) = if let Some(q) = after.strip_prefix('"') {
            let mut out = String::new();
            let mut chars = q.char_indices();
            let mut end = q.len();
            while let Some((i, c)) = chars.next() {
                match c {
                    '"' => {
                        end = i + 1;
                        break;
                    }
                    '\\' => out.extend(chars.next().map(|(_, c)| c)),
                    c => out.push(c),
                }
            }
            (out, &q[end..])
        } else {
            let end = after.find(';').unwrap_or(after.len());
            (after[..end].trim().to_string(), &after[end..])
        };
        match key.trim().to_ascii_lowercase().as_str() {
            // charset'language'percent-encoded
            "filename*" => {
                if let Some(name) = value.splitn(3, '\'').nth(2) {
                    return Some(percent_decode_str(name));
                }
            }
            "filename" if plain.is_none() => plain = Some(value),
            _ => {}
        }
        match tail.split_once(';') {
            Some((_, t)) => rest = t,
            None => return plain,
        }
    }
}

/// One harmless file name made of what a server suggested: no directories,
/// no control or direction-changing characters (they disguise a name in a
/// terminal), nothing hidden, nothing that looks like an option.
pub fn safe_name(suggested: &str) -> String {
    let last = suggested.rsplit(['/', '\\']).next().unwrap_or("");
    let mut name: String = last
        .chars()
        .map(|c| match c {
            '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' => '_',
            '\u{2066}'..='\u{2069}' => '_',
            ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    name = name.trim().trim_end_matches('.').to_string();
    if name.starts_with(['.', '-', '~']) {
        name.replace_range(..1, "_");
    }
    if name.len() > MAX_NAME {
        // keep the extension
        let ext = name.rfind('.').filter(|i| name.len() - i <= 16);
        let ext = ext.map(|i| name[i..].to_string()).unwrap_or_default();
        let mut end = MAX_NAME - ext.len();
        while !name.is_char_boundary(end) {
            end -= 1;
        }
        name.truncate(end);
        name.push_str(&ext);
    }
    if name.is_empty() {
        name = "download".into();
    }
    name
}

/// The name to save a response under: the server's, else the one a page
/// suggested, else the URL's.
pub fn name_for(r: &Response, suggested: &str) -> String {
    let given = r.headers.get("content-disposition");
    let given = given.and_then(disposition_name).filter(|n| !n.is_empty());
    let page = (!suggested.is_empty()).then(|| suggested.to_string());
    safe_name(&given.or(page).unwrap_or_else(|| r.url.file_name()))
}

/// Write `body` to a new file for the download `name` in `dir` (see
/// [`create`]).
pub fn save(dir: &Path, name: &str, body: &[u8]) -> io::Result<PathBuf> {
    let host = crate::host::host();
    let (mut file, path) = host.create(dir, name)?;
    if let Err(e) = file.write_all(body) {
        host.discard(&path);
        return Err(e);
    }
    Ok(path)
}

/// Make a new file `name` in `dir` (`1-name`, `2-name`, ... if it is
/// taken). Never replaces a file nor follows a link.
pub fn create(dir: &Path, name: &str) -> io::Result<(std::fs::File, PathBuf)> {
    std::fs::create_dir_all(dir)?;
    let name = safe_name(name);
    let mut path = dir.join(&name);
    for k in 1.. {
        let new = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path);
        match new {
            Ok(f) => return Ok((f, path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && k < 1000 => {
                path = dir.join(format!("{k}-{name}"));
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!("the loop returns")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Headers;
    use crate::url::Url;

    fn response(url: &str, disposition: Option<&str>) -> Response {
        let mut headers = Headers::default();
        if let Some(d) = disposition {
            headers.set("Content-Disposition", d);
        }
        Response {
            url: Url::parse(url).unwrap(),
            status: 200,
            status_text: String::new(),
            headers,
            body: Vec::new(),
            redirected: false,
            space: crate::Space::Public,
        }
    }

    #[test]
    fn names_are_never_paths() {
        for (given, want) in [
            ("report.pdf", "report.pdf"),
            ("../../.bashrc", "_bashrc"),
            ("/etc/cron.d/x", "x"),
            ("..\\..\\x.exe", "x.exe"),
            ("..", "download"),
            (".", "download"),
            ("", "download"),
            ("a/", "download"),
            ("-rf", "_rf"),
            ("~root", "_root"),
            ("a\u{1b}]52;c;x\u{7}b", "a_]52;c;x_b"),
            ("cod\u{202e}gpj.exe", "cod_gpj.exe"),
            ("a\0b", "a_b"),
        ] {
            assert_eq!(safe_name(given), want, "{given:?}");
        }
        let long = safe_name(&format!("{}.tar", "é".repeat(400)));
        assert!(long.len() <= MAX_NAME && long.ends_with("é.tar"));
    }

    #[test]
    fn the_server_may_name_the_file() {
        let name = |d| name_for(&response("https://a.example/get%2Fx?id=1", Some(d)), "");
        assert_eq!(
            name("attachment; filename=\"a \\\"b\\\".txt\""),
            "a _b_.txt"
        );
        assert_eq!(name("attachment; filename=plain.txt; size=3"), "plain.txt");
        assert_eq!(
            name("attachment; filename=\"x.txt\"; filename*=UTF-8''na%C3%AFve.txt"),
            "naïve.txt"
        );
        assert_eq!(name("attachment; filename=\"/etc/passwd\""), "passwd");
        assert_eq!(name("attachment; filename*=UTF-8''..%2F..%2F.ssh%2Fx"), "x");
        assert_eq!(name("attachment"), "x");
        // a page may only suggest one
        let r = response("https://a.example/x", Some("attachment; filename=a"));
        assert_eq!(name_for(&r, "../b"), "a");
        let r = response("https://a.example/x", None);
        assert_eq!(name_for(&r, "../b"), "b");
        for (d, want) in [
            (None, false),
            (Some("inline; filename=a"), false),
            (Some("attachment"), true),
            (Some("ATTACHMENT; filename=a"), true),
            (Some("odd"), true),
            (Some("filename=a"), false),
        ] {
            assert_eq!(is_attachment(&response("https://a.example/", d)), want);
        }
    }

    #[test]
    fn saving_replaces_nothing_and_follows_no_link() {
        let dir = std::env::temp_dir().join(format!("cs-net-download-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = save(&dir, "a.txt", b"1").unwrap();
        let second = save(&dir, "a.txt", b"2").unwrap();
        assert_eq!(first, dir.join("a.txt"));
        assert_eq!(second, dir.join("1-a.txt"));
        // a dangling link does not "exist", yet writing to it makes its target
        std::os::unix::fs::symlink(dir.join("victim"), dir.join("b.txt")).unwrap();
        assert_eq!(save(&dir, "b.txt", b"3").unwrap(), dir.join("1-b.txt"));
        assert!(!dir.join("victim").exists());
        assert_eq!(std::fs::read(first).unwrap(), b"1");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
