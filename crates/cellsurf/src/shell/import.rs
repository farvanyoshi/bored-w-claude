//! `:import FILE`: bookmarks from another browser, in the HTML file that
//! every one of them exports.

use std::io::Read;
use std::path::PathBuf;

use super::store::Entry;
use super::Shell;

/// The largest file read, and the most bookmarks taken from one.
const MAX_FILE: u64 = 32 << 20;
const MAX_ENTRIES: usize = 20_000;
const MAX_URL: usize = 8 << 10;
const MAX_TITLE: usize = 300;

/// The links of an exported bookmarks file, in order. (Its folders are not
/// kept: cellsurf has one list.)
fn links(html: &str) -> Vec<Entry> {
    let doc = cs_html::parse_document(html, false);
    let kept = ["http://", "https://", "file://", "ftp://"];
    doc.elements_by_tag(doc.root(), "a")
        .into_iter()
        .filter_map(|a| {
            let url = doc.attr(a, "href")?.trim();
            let lower = url.to_ascii_lowercase();
            if !kept.iter().any(|s| lower.starts_with(s)) || url.len() > MAX_URL {
                return None;
            }
            let title = doc.text_content(a);
            let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
            Some(Entry {
                url: url.to_string(),
                title: title.chars().take(MAX_TITLE).collect(),
            })
        })
        .take(MAX_ENTRIES)
        .collect()
}

fn read(path: &PathBuf) -> Result<String, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("not a file".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_FILE {
        return Err("too large for a bookmarks file".into());
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

impl Shell {
    pub(super) fn import_bookmarks(&mut self, arg: &str) {
        if arg.is_empty() {
            return self.flash_error("usage: :import bookmarks.html");
        }
        let path = match arg.strip_prefix("~/") {
            Some(rest) => crate::paths::home().join(rest),
            None => PathBuf::from(arg),
        };
        match read(&path).map(|html| links(&html)) {
            Err(e) => self.flash_error(format!("can't import {arg}: {e}")),
            Ok(found) if found.is_empty() => {
                self.flash_error("no bookmarks in it (export them as HTML)")
            }
            Ok(found) => {
                let n = self.bookmarks.import(found);
                self.flash(format!("imported {n} bookmarks"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exported_file_gives_its_links() {
        // as Chrome and Firefox write it
        let html = r#"<!DOCTYPE NETSCAPE-Bookmark-file-1>
<TITLE>Bookmarks</TITLE><H1>Bookmarks</H1>
<DL><p>
  <DT><H3>Folder</H3>
  <DL><p>
    <DT><A HREF="https://a.example/?q=1&amp;r=2" ADD_DATE="1">A  &amp; B</A>
    <DT><A HREF="javascript:alert(1)">a script</A>
    <DT><A HREF="place:sort=8">Recent</A>
  </DL><p>
  <DT><A HREF="http://b.example/"></A>
</DL>"#;
        let got = links(html);
        let got: Vec<_> = got.iter().map(|e| (&*e.url, &*e.title)).collect();
        assert_eq!(
            got,
            [
                ("https://a.example/?q=1&r=2", "A & B"),
                ("http://b.example/", "")
            ]
        );
        assert!(links("not html at all").is_empty());
    }
}
