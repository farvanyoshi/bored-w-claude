//! Golden screenshot tests for the native engine: pages under
//! `tests/golden/*.html`, committed PNGs next to them (`NAME.png`), and a
//! check that re-renders each page and compares.
//!
//! Unlike the differential suite there is no Chromium here: the PNGs are the
//! native engine's own output, looked at by a person when recorded
//! ("blessed"). They catch changes, not wrong rendering: a change is either
//! a regression to fix or an improvement to bless on purpose.
//!
//! Every page is rendered at a fixed viewport with the reference font set
//! ([`cs_font::FontDb::reference`], the one the differential suite uses) and
//! twice, and the two renders must be identical, byte for byte.

use std::path::{Path, PathBuf};
use std::time::Duration;

use cs_api::Viewport;

use crate::compare;
use crate::dump::{self, Options};

/// The viewport every golden page is rendered at. Small, so the PNGs are.
pub const VIEWPORT: Viewport = Viewport {
    width: 400,
    height: 300,
    scale: 1.0,
};

/// A pixel counts as different when some channel differs by more than this.
pub const PIXEL_TOLERANCE: u8 = 8;

/// A page passes when at most this share of its pixels is different.
pub const MAX_DIFFERENT: f64 = 0.001;

/// The environment variable that turns a check into a re-recording.
pub const BLESS_VAR: &str = "CELLSURF_BLESS";

/// `tests/golden` in the source tree.
pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/golden")
}

/// Where the engine's output and the diff images of failing pages go.
pub fn out_dir() -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    target.join("golden")
}

fn options() -> Options {
    Options {
        viewport: VIEWPORT,
        settle: Duration::from_millis(150),
        timeout: Duration::from_secs(20),
        probe: false,
        text: false,
        verbose: false,
        patience: Duration::MAX,
        scripts: Vec::new(),
        pages_only: false,
    }
}

/// A page of the suite, named by its file stem.
#[derive(Clone, Debug)]
pub struct Page {
    pub name: String,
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
    /// The committed reference image.
    pub fn reference(&self) -> PathBuf {
        self.html.with_extension("png")
    }
}

/// Every page whose name contains `filter`, in name order.
pub fn pages(filter: &str) -> Vec<Page> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(root())
        .map(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|e| e == "html"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    files
        .into_iter()
        .filter_map(|html| {
            let name = html.file_stem()?.to_string_lossy().into_owned();
            name.contains(filter).then_some(Page { name, html })
        })
        .collect()
}

/// How two same-sized RGBA images differ.
pub struct Difference {
    /// Pixels where some channel differs by more than [`PIXEL_TOLERANCE`].
    pub pixels: usize,
    pub total: usize,
    /// The largest channel difference anywhere.
    pub max: u8,
}

impl Difference {
    pub fn share(&self) -> f64 {
        self.pixels as f64 / self.total.max(1) as f64
    }
    pub fn acceptable(&self) -> bool {
        self.share() <= MAX_DIFFERENT
    }
}

pub fn difference(reference: &[u8], actual: &[u8]) -> Difference {
    let mut d = Difference {
        pixels: 0,
        total: reference.len() / 4,
        max: 0,
    };
    for (p, q) in reference.chunks_exact(4).zip(actual.chunks_exact(4)) {
        let worst = (0..4).map(|c| p[c].abs_diff(q[c])).max().unwrap_or(0);
        d.max = d.max.max(worst);
        d.pixels += (worst > PIXEL_TOLERANCE) as usize;
    }
    d
}

/// The result of a check.
#[derive(Default)]
pub struct Outcome {
    pub pages: usize,
    /// Pages whose reference was (re)written because blessing was on.
    pub blessed: Vec<String>,
    /// `(page, what is wrong)`.
    pub failures: Vec<(String, String)>,
}

impl Outcome {
    pub fn passed(&self) -> bool {
        self.failures.is_empty()
    }

    pub fn report(&self) -> String {
        let mut s = format!(
            "# Golden tests\n\n{} pages, {} failed, {} blessed.\n",
            self.pages,
            self.failures.len(),
            self.blessed.len()
        );
        if !self.failures.is_empty() {
            s.push_str(&format!(
                "\n## Failures\n\nLook at `{}/NAME.diff.png` (differing pixels in red) and \
                 `NAME.actual.png`. A regression: fix the engine. An intended change: look at the \
                 new image, then re-record with `{BLESS_VAR}=1 cargo test --release -p cs-xdiff \
                 --test golden`.\n\n",
                out_dir().display()
            ));
            for (p, e) in &self.failures {
                s.push_str(&format!("- `{p}`: {e}\n"));
            }
        }
        if !self.blessed.is_empty() {
            s.push_str("\n## Blessed\n\nLook at each image before you commit it.\n\n");
            for p in &self.blessed {
                s.push_str(&format!("- `{p}`\n"));
            }
        }
        s
    }
}

fn encode(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    cs_codec::png::encode_rgba(
        width,
        height,
        rgba,
        cs_codec::png::EncodeOptions {
            level: 9,
            filter: cs_codec::png::FilterStrategy::Adaptive,
            alpha: false,
        },
    )
}

fn engine(dir: &Path) -> cs_native::NativeEngine {
    cs_native::NativeEngine::with_fonts(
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
    )
}

/// Render every page whose name contains `filter` and compare it with its
/// reference, or, with `bless`, write the reference instead. Images of
/// failing pages go to [`out_dir`].
pub fn check(filter: &str, bless: bool) -> Outcome {
    use cs_api::Engine;
    let mut out = Outcome::default();
    let dir = out_dir();
    let _ = std::fs::create_dir_all(&dir);
    let pages = pages(filter);
    out.pages = pages.len();
    let fail = |out: &mut Outcome, p: &Page, e: String| out.failures.push((p.name.clone(), e));
    // A reference with no page is a stale file: it would never be checked.
    if filter.is_empty() {
        if let Ok(rd) = std::fs::read_dir(root()) {
            let mut names: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
            names.sort();
            for p in names
                .iter()
                .filter(|p| p.extension().is_some_and(|e| e == "png"))
            {
                if !p.with_extension("html").exists() {
                    out.failures.push((
                        p.file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                        "a reference image with no page: delete it".into(),
                    ));
                }
            }
        }
    }
    let mut eng = engine(&dir);
    for page in &pages {
        // Twice, on separate tabs of one engine: the render must not
        // depend on timing or on what ran before it.
        let first = dump::render(&mut eng, &page.url(), &options(), &|_| {});
        let second = dump::render(&mut eng, &page.url(), &options(), &|_| {});
        let (a, b) = match (first, second) {
            (Ok(a), Ok(b)) => (a, b),
            (Err(e), _) | (_, Err(e)) => {
                fail(&mut out, page, format!("could not render: {e}"));
                continue;
            }
        };
        if (a.width, a.height) != (VIEWPORT.width, VIEWPORT.height) {
            fail(
                &mut out,
                page,
                format!("rendered {}x{}, not the viewport", a.width, a.height),
            );
            continue;
        }
        if a.pixels != b.pixels {
            let d = difference(&a.pixels, &b.pixels);
            let _ = std::fs::write(dir.join(format!("{}.actual.png", page.name)), a.png());
            let _ = std::fs::write(dir.join(format!("{}.second.png", page.name)), b.png());
            fail(
                &mut out,
                page,
                format!(
                    "two renders differ ({} pixels, largest channel difference {}): the page is not deterministic",
                    d.pixels, d.max
                ),
            );
            continue;
        }
        let png = encode(a.width, a.height, &a.pixels);
        let reference = std::fs::read(page.reference())
            .ok()
            .and_then(|b| cs_codec::png::decode(&b).ok());
        let same = reference.as_ref().is_some_and(|r| {
            (r.width, r.height) == (a.width, a.height) && difference(&r.data, &a.pixels).pixels == 0
        });
        if bless {
            if !same {
                if let Err(e) = std::fs::write(page.reference(), &png) {
                    fail(
                        &mut out,
                        page,
                        format!("{}: {e}", page.reference().display()),
                    );
                    continue;
                }
                out.blessed.push(page.name.clone());
            }
            continue;
        }
        let Some(r) = reference else {
            let _ = std::fs::write(dir.join(format!("{}.actual.png", page.name)), &png);
            fail(
                &mut out,
                page,
                format!(
                    "no readable reference {} (record it with {BLESS_VAR}=1)",
                    page.reference().display()
                ),
            );
            continue;
        };
        if (r.width, r.height) != (a.width, a.height) {
            fail(
                &mut out,
                page,
                format!(
                    "size: reference {}x{}, rendered {}x{}",
                    r.width, r.height, a.width, a.height
                ),
            );
            continue;
        }
        let d = difference(&r.data, &a.pixels);
        if !d.acceptable() {
            let diff = compare::diff_image(&r.data, &a.pixels);
            let _ = std::fs::write(
                dir.join(format!("{}.diff.png", page.name)),
                encode(a.width, a.height, &diff),
            );
            let _ = std::fs::write(dir.join(format!("{}.actual.png", page.name)), &png);
            fail(
                &mut out,
                page,
                format!(
                    "{} of {} pixels differ by more than {PIXEL_TOLERANCE} ({:.3}%, limit {:.3}%), largest channel difference {}",
                    d.pixels,
                    d.total,
                    d.share() * 100.0,
                    MAX_DIFFERENT * 100.0,
                    d.max
                ),
            );
        }
    }
    eng.shutdown();
    let _ = std::fs::write(dir.join("report.md"), out.report());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tolerance() {
        let a = [10u8, 10, 10, 255, 0, 0, 0, 255, 5, 5, 5, 255, 9, 9, 9, 255];
        let mut b = a;
        b[0] += PIXEL_TOLERANCE; // within
        b[4] += PIXEL_TOLERANCE + 1; // outside
        let d = difference(&a, &b);
        assert_eq!((d.pixels, d.total, d.max), (1, 4, PIXEL_TOLERANCE + 1));
        assert!(!d.acceptable());
        assert!(difference(&a, &a).acceptable());
    }
}
