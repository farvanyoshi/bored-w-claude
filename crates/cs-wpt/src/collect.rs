//! Which files of a web-platform-tests checkout are tests, and how each one
//! is run.

use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Uses testharness.js; scores its subtests.
    Harness,
    /// Must render like (or unlike) its references.
    Reftest,
    /// Must load without the engine failing.
    Crash,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Harness => "testharness",
            Kind::Reftest => "reftest",
            Kind::Crash => "crash",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        [Kind::Harness, Kind::Reftest, Kind::Crash]
            .into_iter()
            .find(|k| k.name() == s)
    }
}

/// `(true, path)` for `rel=match`, `(false, path)` for `rel=mismatch`.
pub type Ref = (bool, String);

#[derive(Clone, Debug)]
pub struct Test {
    /// URL path on the test server without the leading slash. This is the
    /// test's name in the baseline.
    pub url: String,
    pub kind: Kind,
    /// `<meta name=timeout content=long>`.
    pub long: bool,
    pub refs: Vec<Ref>,
    /// Allowed difference of a reftest: largest channel difference and
    /// number of differing pixels.
    pub fuzzy: (u8, u64),
}

/// The tests under `root/dir`, sorted by name, and how many files need
/// something the runner doesn't offer (HTTPS, workers).
pub fn collect(root: &Path, dir: &str) -> std::io::Result<(Vec<Test>, usize)> {
    let mut files = Vec::new();
    walk(root, dir, &mut files)?;
    files.sort();
    let mut tests = Vec::new();
    let mut unsupported = 0;
    for rel in files {
        if needs_more(&rel) {
            unsupported += 1;
            continue;
        }
        let Ok(bytes) = std::fs::read(root.join(&rel)) else {
            continue;
        };
        tests.extend(classify(&rel, &String::from_utf8_lossy(&bytes)));
    }
    Ok((tests, unsupported))
}

fn walk(root: &Path, dir: &str, out: &mut Vec<String>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(root.join(dir))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = format!("{dir}/{name}");
        if entry.file_type()?.is_dir() {
            if !matches!(
                name.as_str(),
                "support" | "resources" | "reference" | "tools"
            ) {
                walk(root, &rel, out)?;
            }
        } else if is_candidate(&name) {
            out.push(rel);
        }
    }
    Ok(())
}

fn is_candidate(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    let page = matches!(ext, "html" | "htm" | "xhtml" | "xht" | "svg");
    let script = ext == "js"
        && [".any", ".window", ".worker"]
            .iter()
            .any(|s| stem.ends_with(s));
    let helper = ["-ref", "-notref", "-manual"]
        .iter()
        .any(|s| stem.ends_with(s));
    (page || script) && !helper
}

/// Needs an HTTPS server or a worker global.
fn needs_more(rel: &str) -> bool {
    rel.contains(".https.")
        || rel.contains(".h2.")
        || rel.contains(".serviceworker.")
        || rel.ends_with(".worker.js")
}

/// The test or tests (one per variant) that the file `rel` holds.
fn classify(rel: &str, src: &str) -> Vec<Test> {
    let test = |url: String, kind, long, refs, fuzzy| Test {
        url,
        kind,
        long,
        refs,
        fuzzy,
    };
    if let Some(stem) = rel.strip_suffix(".js") {
        // the server wraps `x.any.js` as `x.any.html`
        let meta = |key: &str| {
            src.lines()
                .filter_map(|l| l.strip_prefix("// META:"))
                .filter_map(|l| l.trim().strip_prefix(key)?.strip_prefix('='))
                .map(|v| v.trim().to_string())
                .collect::<Vec<_>>()
        };
        if stem.ends_with(".any") && !meta("global").iter().all(|g| has_window(g)) {
            return Vec::new();
        }
        let long = meta("timeout").iter().any(|v| v == "long");
        let mut variants = meta("variant");
        if variants.is_empty() {
            variants.push(String::new());
        }
        return variants
            .iter()
            .map(|v| {
                let url = format!("{stem}.html{v}");
                test(url, Kind::Harness, long, Vec::new(), (0, 0))
            })
            .collect();
    }
    let tags = tags(src);
    let meta = |name: &str| {
        tags.iter()
            .filter(|t| t.name == "meta" && t.get("name") == Some(name))
            .filter_map(|t| t.get("content"))
            .collect::<Vec<_>>()
    };
    let long = meta("timeout").contains(&"long");
    if src.contains("testharness.js") {
        let mut variants = meta("variant");
        if variants.is_empty() {
            variants.push("");
        }
        return variants
            .iter()
            .map(|v| {
                let url = format!("{rel}{v}");
                test(url, Kind::Harness, long, Vec::new(), (0, 0))
            })
            .collect();
    }
    let refs: Vec<Ref> = tags
        .iter()
        .filter(|t| t.name == "link")
        .filter_map(|t| {
            let matching = match t.get("rel")? {
                "match" => true,
                "mismatch" => false,
                _ => return None,
            };
            Some((matching, resolve(rel, t.get("href")?)))
        })
        .collect();
    if !refs.is_empty() {
        let fuzzy = meta("fuzzy").first().map_or((0, 0), |c| parse_fuzzy(c));
        return vec![test(rel.to_string(), Kind::Reftest, long, refs, fuzzy)];
    }
    let stem = rel.rsplit_once('.').map_or(rel, |p| p.0);
    if rel.contains("/crashtests/") || stem.ends_with("-crash") {
        return vec![test(rel.to_string(), Kind::Crash, long, Vec::new(), (0, 0))];
    }
    // manual and visual tests
    Vec::new()
}

/// Does a `global=` list include windows?
fn has_window(list: &str) -> bool {
    let items: Vec<&str> = list.split(',').map(str::trim).collect();
    items.contains(&"window") || items.iter().all(|i| i.starts_with('!') && *i != "!window")
}

struct Tag {
    name: &'static str,
    attrs: Vec<(String, String)>,
}

impl Tag {
    fn get(&self, key: &str) -> Option<&str> {
        self.attrs.iter().find(|a| a.0 == key).map(|a| a.1.as_str())
    }
}

/// The `<link>` and `<meta>` tags of a page (a scan, not a parser).
fn tags(src: &str) -> Vec<Tag> {
    let mut out = Vec::new();
    for piece in src.split('<').skip(1) {
        let name = ["link", "meta", "html:link", "html:meta"]
            .into_iter()
            .find(|n| {
                piece
                    .strip_prefix(n)
                    .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_whitespace()))
            });
        let Some(found) = name else { continue };
        let mut rest = &piece[found.len()..];
        let mut attrs = Vec::new();
        loop {
            rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '/');
            if rest.is_empty() || rest.starts_with('>') {
                break;
            }
            let end = rest
                .find(|c: char| c.is_ascii_whitespace() || c == '=' || c == '>')
                .unwrap_or(rest.len());
            let key = rest[..end].to_ascii_lowercase();
            rest = rest[end..].trim_start();
            let mut value = "";
            if let Some(after) = rest.strip_prefix('=') {
                let after = after.trim_start();
                match after.chars().next() {
                    Some(q @ ('"' | '\'')) => {
                        let body = &after[1..];
                        let end = body.find(q).unwrap_or(body.len());
                        value = &body[..end];
                        rest = body.get(end + 1..).unwrap_or("");
                    }
                    _ => {
                        let end = after
                            .find(|c: char| c.is_ascii_whitespace() || c == '>')
                            .unwrap_or(after.len());
                        value = &after[..end];
                        rest = &after[end..];
                    }
                }
            }
            attrs.push((key, value.to_string()));
        }
        out.push(Tag {
            name: if found.ends_with("link") {
                "link"
            } else {
                "meta"
            },
            attrs,
        });
    }
    out
}

/// `href` as seen from the file `base`, as a path under the checkout.
fn resolve(base: &str, href: &str) -> String {
    let (path, query) = match href.find(['?', '#']) {
        Some(i) => href.split_at(i),
        None => (href, ""),
    };
    let mut parts: Vec<&str> = Vec::new();
    if !path.starts_with('/') {
        parts.extend(base.split('/'));
        parts.pop();
    }
    for p in path.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    parts.join("/") + query
}

/// `[ref:]maxDifference=0-2;totalPixels=0-100` (the names are optional):
/// the upper ends of both ranges.
fn parse_fuzzy(content: &str) -> (u8, u64) {
    let ranges = content.rsplit_once(':').map_or(content, |p| p.1);
    let mut upper = ranges.split(';').map(|part| {
        let range = part.rsplit('=').next().unwrap_or("");
        let end = range.rsplit('-').next().unwrap_or("");
        end.trim().parse::<u64>().unwrap_or(0)
    });
    let difference = upper.next().unwrap_or(0).min(255) as u8;
    (difference, upper.next().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reftest_links_and_fuzziness() {
        let t = classify(
            "css/a/b.html",
            "<link rel=\"match\" href='../ref/c-ref.html'><link rel=mismatch href=/d.html>\
             <meta name=fuzzy content=\"maxDifference=0-2;totalPixels=0-100\">",
        );
        assert_eq!(t[0].kind, Kind::Reftest);
        assert_eq!(
            t[0].refs,
            [
                (true, "css/ref/c-ref.html".into()),
                (false, "d.html".into())
            ]
        );
        assert_eq!(t[0].fuzzy, (2, 100));
        assert_eq!(parse_fuzzy("c-ref.html:3;5"), (3, 5));
    }

    #[test]
    fn script_tests_get_the_servers_wrapper() {
        let src = "// META: global=window,worker\n// META: variant=?a\n// META: variant=?b\n";
        let urls: Vec<String> = classify("fetch/x.any.js", src)
            .into_iter()
            .map(|t| t.url)
            .collect();
        assert_eq!(urls, ["fetch/x.any.html?a", "fetch/x.any.html?b"]);
        assert!(classify("fetch/y.any.js", "// META: global=worker\n").is_empty());
        assert!(has_window("!shadowrealm"));
        assert!(needs_more("fetch/z.https.any.js"));
        assert!(!is_candidate("a-ref.html"));
    }
}
