//! The differential suite: pages under `tests/differential/{js,dom,layout,paint}`,
//! Chromium's dumps of them committed next to each page as references, and
//! a check of the native engine against those references, with the known
//! differences listed in `tests/differential/expected-differences.tsv`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use cs_api::Viewport;

use crate::compare::{self, Diff};
use crate::dump::{self, Dump};

/// The directories, in order, and what each compares.
pub const KINDS: &[&str] = &["js", "dom", "layout", "paint"];

/// The viewport every page is dumped at.
pub const VIEWPORT: Viewport = Viewport {
    width: 800,
    height: 600,
    scale: 1.0,
};

/// Box edges may differ by this many CSS pixels.
pub const BOX_TOLERANCE: f64 = 1.0;

/// Dump options shared by recording and checking.
pub fn options() -> dump::Options {
    dump::Options {
        viewport: VIEWPORT,
        settle: Duration::from_millis(300),
        timeout: Duration::from_secs(20),
        text: false,
        probe: true,
        verbose: false,
        patience: Duration::MAX,
        scripts: Vec::new(),
        pages_only: false,
    }
}

/// Pixel limits per directory: (mean difference, share of changed
/// pixels). `None`: pixels are not compared there.
pub fn pixel_limits(kind: &str) -> Option<(f64, f64)> {
    match kind {
        "paint" => Some((1.5, 0.01)),
        "layout" => Some((4.0, 0.04)),
        _ => None,
    }
}

/// `tests/differential` in the source tree.
pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/differential")
}

/// Where reports and the native engine's images go.
pub fn out_dir() -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    target.join("xdiff")
}

/// A page of the suite, named like `layout/float`.
#[derive(Clone, Debug)]
pub struct Page {
    pub name: String,
    pub kind: &'static str,
    pub html: PathBuf,
}

impl Page {
    pub fn url(&self) -> String {
        let p = self
            .html
            .canonicalize()
            .unwrap_or_else(|_| self.html.clone());
        format!("file://{}", p.display())
    }
    /// The reference file with extension `ext` (`png`, `console`, `boxes`).
    pub fn reference(&self, ext: &str) -> PathBuf {
        self.html.with_extension(format!("ref.{ext}"))
    }
}

/// Every page whose name contains `filter`, in order.
pub fn pages(filter: &str) -> Vec<Page> {
    let mut out = Vec::new();
    for &kind in KINDS {
        let Ok(rd) = std::fs::read_dir(root().join(kind)) else {
            continue;
        };
        let mut files: Vec<PathBuf> = rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "html"))
            .collect();
        files.sort();
        for html in files {
            let stem = html
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let name = format!("{kind}/{stem}");
            if name.contains(filter) {
                out.push(Page { name, kind, html });
            }
        }
    }
    out
}

/// A line of `expected-differences.tsv`: page, kind, pattern, reason.
#[derive(Clone, Debug)]
pub struct Expected {
    pub page: String,
    pub kind: String,
    pub pattern: String,
    pub reason: String,
    pub line: usize,
}

impl Expected {
    fn matches(&self, page: &str, d: &Diff) -> bool {
        self.page == page
            && self.kind == d.kind
            && (self.pattern == "*" || d.detail.contains(&self.pattern))
    }
}

pub fn expected() -> Result<Vec<Expected>, String> {
    let path = root().join("expected-differences.tsv");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse_expected(&text)
}

fn parse_expected(text: &str) -> Result<Vec<Expected>, String> {
    let mut out = Vec::new();
    for (i, l) in text.lines().enumerate() {
        if l.trim().is_empty() || l.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = l.split('\t').collect();
        if f.len() < 4 {
            return Err(format!(
                "expected-differences.tsv:{}: want 4 tab-separated fields",
                i + 1
            ));
        }
        if !["console", "box", "pixels"].contains(&f[1]) || f[2].is_empty() {
            return Err(format!(
                "expected-differences.tsv:{}: kind must be console, box or pixels, with a pattern",
                i + 1
            ));
        }
        // `*` would explain every later difference of its kind on the
        // page, a regression included; only pixels (one result a page)
        // may use it
        if f[2] == "*" && f[1] != "pixels" {
            return Err(format!(
                "expected-differences.tsv:{}: `*` is only for pixels; name the line or the box",
                i + 1
            ));
        }
        out.push(Expected {
            page: f[0].into(),
            kind: f[1].into(),
            pattern: f[2].into(),
            reason: f[3].into(),
            line: i + 1,
        });
    }
    Ok(out)
}

/// Compare one page's native dump with its references.
pub fn compare_page(page: &Page, native: &Dump) -> Result<Vec<Diff>, String> {
    let read = |ext: &str| {
        let p = page.reference(ext);
        std::fs::read(&p).map_err(|e| format!("{}: {e} (record the references first)", p.display()))
    };
    let mut out = Vec::new();
    let console = String::from_utf8_lossy(&read("console")?).into_owned();
    out.extend(compare::console(&console, &native.console_text()));
    if page.kind != "js" {
        let boxes = String::from_utf8_lossy(&read("boxes")?).into_owned();
        let native_boxes = native.boxes.as_deref().unwrap_or("");
        out.extend(compare::boxes(&boxes, native_boxes, BOX_TOLERANCE)?);
    }
    if let Some((mean, changed)) = pixel_limits(page.kind) {
        let png = read("png")?;
        let img = cs_codec::png::decode(&png).map_err(|e| format!("{}: {e:?}", page.name))?;
        if (img.width, img.height) != (native.width, native.height) {
            out.push(Diff {
                kind: "pixels",
                detail: format!(
                    "size chromium {}x{} / native {}x{}",
                    img.width, img.height, native.width, native.height
                ),
            });
        } else {
            let s = compare::pixel_stats(&img.data, &native.pixels);
            if s.mean > mean || s.changed > changed {
                out.push(Diff {
                    kind: "pixels",
                    detail: format!(
                        "mean difference {:.2} (limit {mean}), {:.2}% of pixels changed (limit {}%)",
                        s.mean,
                        s.changed * 100.0,
                        changed * 100.0
                    ),
                });
            }
        }
    }
    Ok(out)
}

/// The result of a check.
#[derive(Default)]
pub struct Outcome {
    pub pages: usize,
    /// Differences no line of the TSV explains.
    pub unexpected: Vec<(String, Diff)>,
    /// Differences a line explains.
    pub explained: Vec<(String, Diff, usize)>,
    /// TSV lines that explain nothing any more (for the pages checked).
    pub stale: Vec<Expected>,
    /// Pages that could not be dumped or compared.
    pub errors: Vec<(String, String)>,
}

impl Outcome {
    pub fn passed(&self) -> bool {
        self.unexpected.is_empty() && self.stale.is_empty() && self.errors.is_empty()
    }

    pub fn report(&self) -> String {
        let mut s = format!(
            "# Differential suite\n\n{} pages: {} unexpected differences, {} explained, {} stale entries, {} errors.\n",
            self.pages,
            self.unexpected.len(),
            self.explained.len(),
            self.stale.len(),
            self.errors.len()
        );
        if !self.errors.is_empty() {
            s.push_str("\n## Errors\n\n");
            for (p, e) in &self.errors {
                s.push_str(&format!("- `{p}`: {e}\n"));
            }
        }
        if !self.unexpected.is_empty() {
            s.push_str("\n## Unexpected differences\n\nAdd each to `expected-differences.tsv` with a reason, or fix it.\n\n");
            for (p, d) in &self.unexpected {
                s.push_str(&format!("- `{p}` {}: {}\n", d.kind, d.detail));
            }
        }
        if !self.stale.is_empty() {
            s.push_str("\n## Stale entries\n\nThese lines of `expected-differences.tsv` no longer match a difference, or name a page that does not exist: remove or fix them.\n\n");
            for e in &self.stale {
                s.push_str(&format!(
                    "- line {}: `{}` {} `{}`\n",
                    e.line, e.page, e.kind, e.pattern
                ));
            }
        }
        if !self.explained.is_empty() {
            s.push_str("\n## Explained differences\n\n");
            for (p, d, line) in &self.explained {
                s.push_str(&format!("- `{p}` {} (line {line}): {}\n", d.kind, d.detail));
            }
        }
        s
    }
}

/// Check the native engine against the references for every page whose
/// name contains `filter`. The native dumps and diff images are written to
/// [`out_dir`].
pub fn check(filter: &str) -> Outcome {
    let mut out = Outcome::default();
    let expected = match expected() {
        Ok(e) => e,
        Err(e) => {
            out.errors.push(("expected-differences.tsv".into(), e));
            return out;
        }
    };
    let dir = out_dir();
    let _ = std::fs::create_dir_all(&dir);
    // The references were recorded with a fixed font set; other fonts the
    // machine has (a real DejaVu Sans Oblique, say) must not change layout.
    let mut engine = cs_native::NativeEngine::with_fonts(
        cs_native::NativeOptions {
            download_dir: dir.join("downloads"),
            user_agent: None,
            disable_javascript: false,
            storage_dir: None,
            cookie_file: None,
            location: None,
            file_access: false,
        },
        std::sync::Arc::new(|| {}),
        std::sync::Arc::new(cs_font::FontDb::reference()),
    );
    let pages = pages(filter);
    out.pages = pages.len();
    let mut used = vec![false; expected.len()];
    for page in &pages {
        let dumped = dump::render(&mut engine, &page.url(), &options(), &|_| {});
        let native = match dumped {
            Ok(d) => d,
            Err(e) => {
                out.errors.push((page.name.clone(), e));
                continue;
            }
        };
        let flat = page.name.replace('/', "-");
        let _ = std::fs::write(dir.join(format!("{flat}.native.png")), native.png());
        let _ = std::fs::write(
            dir.join(format!("{flat}.native.console")),
            native.console_text(),
        );
        let _ = std::fs::write(
            dir.join(format!("{flat}.native.boxes")),
            native.boxes.as_deref().unwrap_or(""),
        );
        if let Ok(img) = std::fs::read(page.reference("png"))
            .map_err(|_| ())
            .and_then(|b| cs_codec::png::decode(&b).map_err(|_| ()))
        {
            if (img.width, img.height) == (native.width, native.height) {
                let d = compare::diff_image(&img.data, &native.pixels);
                let png = cs_codec::png::encode_rgba(
                    img.width,
                    img.height,
                    &d,
                    cs_codec::png::EncodeOptions {
                        level: 6,
                        filter: cs_codec::png::FilterStrategy::Adaptive,
                        alpha: false,
                    },
                );
                let _ = std::fs::write(dir.join(format!("{flat}.diff.png")), png);
            }
        }
        match compare_page(page, &native) {
            Ok(diffs) => {
                for d in diffs {
                    match expected.iter().position(|e| e.matches(&page.name, &d)) {
                        Some(i) => {
                            used[i] = true;
                            out.explained.push((page.name.clone(), d, expected[i].line));
                        }
                        None => out.unexpected.push((page.name.clone(), d)),
                    }
                }
            }
            Err(e) => out.errors.push((page.name.clone(), e)),
        }
    }
    // stale: its page was checked and nothing matched it, or its page
    // does not exist (a typo or a removed page), whatever the filter
    let all = self::pages("");
    for (e, u) in expected.iter().zip(&used) {
        let checked = pages.iter().any(|p| p.name == e.page);
        let exists = all.iter().any(|p| p.name == e.page);
        if (checked && !u) || !exists {
            out.stale.push(e.clone());
        }
    }
    engine_shutdown(&mut engine);
    let _ = std::fs::write(dir.join("report.md"), out.report());
    out
}

fn engine_shutdown(engine: &mut cs_native::NativeEngine) {
    use cs_api::Engine;
    engine.shutdown();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards_only_for_pixels() {
        let ok = "# c\npaint/a\tpixels\t*\tW1\nlayout/b\tbox\tbody/p[0]:\tW2\n";
        assert_eq!(parse_expected(ok).unwrap().len(), 2);
        for bad in [
            "dom/x\tconsole\t*\tW",
            "layout/y\tbox\t*\tW",
            "a/b\tboxes\tbody:\tW",
            "a/b\tbox\t\tW",
        ] {
            let e = parse_expected(bad).expect_err(bad);
            assert!(e.contains("expected-differences.tsv:1"), "{e}");
        }
    }
}
