//! The benchmarks: kelp scripts (`bench/js`), the HTML parser, the cascade,
//! layout, and whole pages through the native engine.

use std::time::Duration;

use cs_api::Viewport;
use cs_css::{Cascade, ElementState, MediaContext};
use cs_layout::ImageState;

use crate::{font, gen, Bench, Counters, Job};

/// The scripts under `bench/js`, by benchmark name.
const SCRIPTS: &[(&str, &str)] = &[
    ("js/arrays", include_str!("../../../bench/js/arrays.js")),
    ("js/closures", include_str!("../../../bench/js/closures.js")),
    ("js/json", include_str!("../../../bench/js/json.js")),
    ("js/regex", include_str!("../../../bench/js/regex.js")),
    (
        "js/scheduler",
        include_str!("../../../bench/js/scheduler.js"),
    ),
    ("js/strings", include_str!("../../../bench/js/strings.js")),
    ("js/tree", include_str!("../../../bench/js/tree.js")),
];

/// Pages loaded whole, with their scripts.
const PAGES: &[(&str, &str)] = &[
    ("page/changes", "bench/page/changes.html"),
    ("page/dom-forms", "tests/differential/dom/forms.html"),
    (
        "page/dom-innerhtml",
        "tests/differential/dom/innerhtml.html",
    ),
    ("page/js-json", "tests/differential/js/json.html"),
    ("page/js-regexp", "tests/differential/js/regexp.html"),
    (
        "page/layout-floats",
        "tests/differential/layout/floats.html",
    ),
    ("page/layout-table", "tests/differential/layout/table.html"),
];

/// Every benchmark, in the order `cs-bench run` prints them.
pub fn all() -> Vec<Bench> {
    let mut v = Vec::new();
    for &(name, src) in SCRIPTS {
        v.push(bench(name, move || Ok(js_job(name, src))));
    }
    v.push(bench("html/parse", || Ok(html_job())));
    v.push(bench("css/cascade", || Ok(css_job())));
    v.push(bench("layout/table", || layout_job(gen::table_page(1500))));
    v.push(bench("layout/nested-floats", || {
        layout_job(gen::nested_floats(400))
    }));
    v.push(bench("layout/flex-grid", || {
        layout_job(gen::flex_grid_page(1200))
    }));
    v.push(bench("layout/text", || layout_job(gen::text_page(400))));
    for &(name, file) in PAGES {
        v.push(bench(name, move || page_job(file)));
    }
    v
}

fn bench(name: &str, prepare: impl Fn() -> Result<Job, String> + 'static) -> Bench {
    Bench {
        name: name.into(),
        prepare: Box::new(prepare),
    }
}

fn counters(items: &[(&str, u64)]) -> Counters {
    items.iter().map(|&(k, v)| (k.to_string(), v)).collect()
}

/// Run a script in a fresh VM. The scripts check their own result and throw
/// when it is wrong.
fn js_job(name: &'static str, src: &'static str) -> Job {
    Box::new(move || {
        let mut vm = kelp::Vm::new();
        if let Err(e) = vm.eval_script(src, name, true) {
            return Err(format!("the script failed: {}", vm.error_text(&e)));
        }
        vm.run_jobs();
        let s = vm.stats();
        Ok(counters(&[
            ("js.steps", s.steps),
            ("js.gc_cycles", s.gc_cycles),
            ("js.peak_objects", s.peak_objects),
        ]))
    })
}

/// Parse a generated document of about 20,000 elements.
fn html_job() -> Job {
    let src = gen::document(20_000, 1);
    Box::new(move || {
        cs_html::stats::reset();
        let doc = cs_html::parse_document(&src, false);
        let nodes = std::hint::black_box(&doc).nodes.len() as u64;
        Ok(counters(&[
            ("html.nodes", nodes),
            ("html.tokens", cs_html::stats::tokens()),
        ]))
    })
}

fn media(width: f32) -> MediaContext {
    MediaContext {
        width,
        height: 800.0,
        dpr: 1.0,
        dark: false,
    }
}

/// Cascade a generated document of about 5,000 elements against a sheet of
/// 500 rules (the sheet's parsing is part of the work).
fn css_job() -> Job {
    let doc = cs_html::parse_document(&gen::document(5_000, 2), false);
    let sheet = gen::stylesheet(500, 3);
    Box::new(move || {
        cs_css::stats::reset();
        let ctx = media(1000.0);
        let mut cascade = Cascade::new();
        cascade.add_author_sheet(&sheet, &|u| u.to_string(), &ctx);
        let styles = cascade.compute(&doc, &ctx, &ElementState::default());
        std::hint::black_box(&styles);
        Ok(counters(&[
            ("css.elements_styled", cs_css::stats::elements_styled()),
            ("css.styles_built", cs_css::stats::styles_built()),
            ("css.selectors_tried", cs_css::stats::selectors_tried()),
        ]))
    })
}

/// Lay out a generated page (parsing and styling are done beforehand).
fn layout_job(html: String) -> Result<Job, String> {
    let fonts = font::db()?;
    let doc = cs_html::parse_document(&html, false);
    let ctx = media(1000.0);
    let mut cascade = Cascade::new();
    for style in doc.elements_by_tag(cs_dom::ROOT, "style") {
        cascade.add_author_sheet(&doc.text_content(style), &|u| u.to_string(), &ctx);
    }
    let styles = cascade.compute(&doc, &ctx, &ElementState::default());
    Ok(Box::new(move || {
        cs_layout::stats::reset();
        let result = cs_layout::layout(
            &doc,
            &styles,
            &fonts,
            &|_| ImageState::Loaded(100.0, 50.0),
            1000.0,
            800.0,
        );
        if result.root.is_none() {
            return Err("layout produced nothing".into());
        }
        std::hint::black_box(&result);
        Ok(counters(&[
            ("layout.boxes", cs_layout::stats::boxes_built()),
            ("layout.fragments", cs_layout::stats::fragments_made()),
        ]))
    }))
}

/// Load a page of the repository through the native engine until it
/// is settled: parse, scripts, cascade, layout.
fn page_job(file: &'static str) -> Result<Job, String> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(file);
    let path = path
        .canonicalize()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let url = format!("file://{}", path.display());
    let fonts = font::db()?;
    Ok(Box::new(move || {
        cs_html::stats::reset();
        cs_css::stats::reset();
        cs_layout::stats::reset();
        let viewport = Viewport {
            width: 1024,
            height: 768,
            scale: 1.0,
        };
        let loaded = cs_native::load_settled(
            &url,
            viewport,
            Duration::from_secs(20),
            Duration::from_micros(200),
            fonts.clone(),
        )?;
        if loaded.dump.starts_with("(no page)") {
            return Err("the page did not load".into());
        }
        if !loaded.settled {
            return Err(format!("page/{file} did not settle within the timeout"));
        }
        let mut c = counters(&[
            ("html.tokens", cs_html::stats::tokens()),
            ("css.elements_styled", cs_css::stats::elements_styled()),
            ("css.styles_built", cs_css::stats::styles_built()),
            ("css.selectors_tried", cs_css::stats::selectors_tried()),
            ("layout.boxes", cs_layout::stats::boxes_built()),
            ("layout.fragments", cs_layout::stats::fragments_made()),
        ]);
        if let Some(js) = loaded.js {
            c.insert("js.steps".into(), js.steps);
            c.insert("js.gc_cycles".into(), js.gc_cycles);
            c.insert("js.peak_objects".into(), js.peak_objects);
        }
        Ok(c)
    }))
}
