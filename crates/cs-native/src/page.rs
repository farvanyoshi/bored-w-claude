//! One loaded document and its subresources: stylesheets (with
//! `@import`), images and background images, scripts; the cascade → layout
//! → paint pipeline with dirty flags. With JavaScript on, the document is
//! parsed incrementally (the parser pauses at each `<script>`), and
//! [`Page::sync_resources`] picks up stylesheets and images that parsing
//! or scripts add later.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cs_api::{Frame, Rect as IRect, TextCells, TextRun};
use cs_css::cascade::{supports_condition, SheetSource};
use cs_css::parser::{parse_stylesheet, Rule};
use cs_css::style::BgImage;
use cs_css::{Cascade, ElementState, MediaContext, StyleMap};
use cs_dom::{Changes, Document, Namespace, NodeId, Point, ROOT};
use cs_font::ttf::Font;
use cs_font::FontDb;
use cs_layout::{ImageState, LayoutResult, Rect};
use cs_net::fetch::{FetchResult, Fetcher};
use cs_net::http::Request;
use cs_net::url::Url;
use cs_paint::{PaintOptions, Raster};

use crate::anim::{Animation, Player, FRAME_BUDGET};
use crate::cors;
use crate::csp::{Csp, Inline, Use};
use crate::fields::Fields;
use crate::geometry::Geometry;
use crate::origin::{Origin, Sandbox};
use crate::selection::{editing_host, Places};
use crate::stale;
use crate::webfont::{self, WebFonts};
use crate::Decoder;

mod shadow;

/// Stylesheets may hold back the first render for this long.
const BLOCKING_TIMEOUT: Duration = Duration::from_millis(3000);
const MAX_SHEETS: usize = 120;
const MAX_IMAGES: usize = 400;
/// How often one layout may change what `@container` rules apply.
const MAX_CONTAINER_PASSES: usize = 4;

pub(crate) enum Res {
    Sheet(usize),
    Image(String),
    /// A `<link rel=preload as=style>`, fetched only to say when it is in.
    Preload(NodeId),
    /// A web font file.
    Font(String),
    Script(NodeId),
    /// A module file: (URL as requested, type: "" or "json").
    Module(String, String),
}

pub(crate) struct Sheet {
    /// Base URL for the sheet's relative references.
    pub base: Url,
    pub css: Option<String>,
    /// `media` attribute / `@import` media list, as `@media` prelude text.
    pub media: Option<String>,
    pub pending: bool,
    pub imports: Vec<usize>,
    pub is_import: bool,
    /// The cascade layer an `@import ... layer(a.b)` puts it in.
    pub layer: Vec<String>,
    /// The `<style>`/`<link>` element (None for `@import`ed sheets).
    pub node: Option<NodeId>,
    /// Inline text or link URL, to notice changes.
    pub source: String,
    /// Replaced or removed from the document.
    pub disabled: bool,
    /// The shadow root it styles; `None`: the document.
    pub root: Option<NodeId>,
    /// A shadow tree's `<link>` to a sheet that was fetched before: the
    /// one with the text.
    pub alias: Option<usize>,
}

/// `document.readyState`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ready {
    Loading,
    Interactive,
    Complete,
}

impl Ready {
    pub fn name(self) -> &'static str {
        match self {
            Ready::Loading => "loading",
            Ready::Interactive => "interactive",
            Ready::Complete => "complete",
        }
    }
}

/// Where incremental parsing is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ParseState {
    Parsing,
    /// Waiting for an external parser-blocking script (since when).
    Blocked(NodeId, Instant),
    Done,
}

/// What a `<script>` element is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScriptKind {
    Classic,
    Module,
    /// `<script type=importmap>`.
    ImportMap,
    Other,
}

/// What kind of script `n` is. Classic scripts marked `nomodule` are
/// `Other`: they are the fallback for browsers without modules.
pub(crate) fn script_kind(doc: &Document, n: NodeId) -> ScriptKind {
    match script_type(doc, n) {
        ScriptKind::Classic if doc.attr(n, "nomodule").is_some() => ScriptKind::Other,
        k => k,
    }
}

fn script_type(doc: &Document, n: NodeId) -> ScriptKind {
    if doc
        .element(n)
        .map(|e| e.ns != Namespace::Html)
        .unwrap_or(true)
    {
        return ScriptKind::Other;
    }
    match doc.attr(n, "type").map(|t| t.trim().to_ascii_lowercase()) {
        None => match doc
            .attr(n, "language")
            .map(|l| l.trim().to_ascii_lowercase())
        {
            None => ScriptKind::Classic,
            Some(l)
                if l.is_empty()
                    || l.starts_with("javascript")
                    || matches!(l.as_str(), "jscript" | "livescript" | "ecmascript") =>
            {
                ScriptKind::Classic
            }
            Some(_) => ScriptKind::Other,
        },
        Some(t) if t.is_empty() => ScriptKind::Classic,
        Some(t) if t == "module" => ScriptKind::Module,
        Some(t) if t == "importmap" => ScriptKind::ImportMap,
        Some(t) => {
            let t = t.split(';').next().unwrap_or("").trim();
            let js = matches!(
                t,
                "text/javascript"
                    | "application/javascript"
                    | "text/ecmascript"
                    | "application/ecmascript"
                    | "application/x-javascript"
                    | "application/x-ecmascript"
                    | "text/x-javascript"
                    | "text/x-ecmascript"
                    | "text/jscript"
                    | "text/livescript"
            ) || t
                .strip_prefix("text/javascript1.")
                .is_some_and(|v| v.len() == 1);
            if js {
                ScriptKind::Classic
            } else {
                ScriptKind::Other
            }
        }
    }
}

/// The current value of a form control (or option).
pub(crate) fn value_of(doc: &Document, n: NodeId) -> String {
    if doc.is(n, "select") {
        let opts: Vec<NodeId> = doc
            .descendants(n)
            .filter(|&o| doc.is(o, "option"))
            .collect();
        let i = selected_index(doc, n);
        return if i >= 0 {
            opts.get(i as usize)
                .map(|&o| value_of(doc, o))
                .unwrap_or_default()
        } else {
            String::new()
        };
    }
    if doc.is(n, "option") {
        return doc.attr(n, "value").map(str::to_string).unwrap_or_else(|| {
            doc.text_content(n)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        });
    }
    if let Some(v) = doc.values.get(&n) {
        return v.clone();
    }
    if doc.is(n, "textarea") {
        return doc.text_content(n);
    }
    let raw = doc.attr(n, "value").unwrap_or("");
    if doc.is(n, "input") {
        return sanitize_input(doc, n, raw);
    }
    raw.to_string()
}

const INPUT_TYPES: [&str; 22] = [
    "hidden",
    "text",
    "search",
    "tel",
    "url",
    "email",
    "password",
    "date",
    "month",
    "week",
    "time",
    "datetime-local",
    "number",
    "range",
    "color",
    "checkbox",
    "radio",
    "file",
    "submit",
    "image",
    "reset",
    "button",
];

const ASCII_WS: &[char] = &[' ', '\t', '\n', '\x0c', '\r'];

/// The HTML value sanitization algorithm for an `input` element: the value
/// as its type allows it (`""` for a number, date or time that is not valid,
/// a clamped range, a lowercase colour, single-line text, ...).
pub(crate) fn sanitize_input(doc: &Document, n: NodeId, v: &str) -> String {
    let ty = doc.attr(n, "type").unwrap_or("text").to_ascii_lowercase();
    let ty = if INPUT_TYPES.contains(&ty.as_str()) {
        ty
    } else {
        "text".into()
    };
    let single_line = || v.replace(['\r', '\n'], "");
    match ty.as_str() {
        "text" | "search" | "tel" | "password" => single_line(),
        "url" | "email" => single_line().trim_matches(ASCII_WS).to_string(),
        "number" => {
            if is_valid_float(v) {
                v.to_string()
            } else {
                String::new()
            }
        }
        "range" => {
            let num = |name: &str| {
                doc.attr(n, name)
                    .filter(|a| is_valid_float(a))?
                    .parse::<f64>()
                    .ok()
            };
            let min = num("min").unwrap_or(0.0);
            let max = num("max").unwrap_or(100.0).max(min);
            let default = min + (max - min) / 2.0;
            let x = if is_valid_float(v) {
                v.parse::<f64>().unwrap_or(default)
            } else {
                default
            };
            format_number(x.clamp(min, max))
        }
        "color" => {
            let hex = v.strip_prefix('#').unwrap_or("");
            if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                v.to_ascii_lowercase()
            } else {
                "#000000".into()
            }
        }
        "date" => {
            if is_valid_date(v) {
                v.to_string()
            } else {
                String::new()
            }
        }
        "time" => {
            if is_valid_time(v) {
                v.to_string()
            } else {
                String::new()
            }
        }
        _ => v.to_string(),
    }
}

/// A valid floating-point number: `-?(digits | . digits)(e[+-]?digits)?`.
fn is_valid_float(s: &str) -> bool {
    let b = s.as_bytes();
    let digits = |i: &mut usize| {
        let start = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        *i - start
    };
    let mut i = 0;
    if b.first() == Some(&b'-') {
        i += 1;
    }
    let int_digits = digits(&mut i);
    let mut frac_digits = 0;
    if b.get(i) == Some(&b'.') {
        i += 1;
        frac_digits = digits(&mut i);
        if frac_digits == 0 {
            return false;
        }
    }
    if int_digits == 0 && frac_digits == 0 {
        return false;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'-' | b'+')) {
            i += 1;
        }
        if digits(&mut i) == 0 {
            return false;
        }
    }
    i == b.len()
}

/// A number as script sees it: whole numbers without a fraction.
fn format_number(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 1e21 {
        format!("{}", x as i64)
    } else {
        format!("{x}")
    }
}

/// A valid date string: `YYYY-MM-DD`, the year four or more digits.
fn is_valid_date(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    let [y, m, d] = parts.as_slice() else {
        return false;
    };
    let all_digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    if y.len() < 4
        || !all_digits(y)
        || m.len() != 2
        || !all_digits(m)
        || d.len() != 2
        || !all_digits(d)
    {
        return false;
    }
    let (Ok(year), Ok(month), Ok(day)) = (y.parse::<u32>(), m.parse::<u32>(), d.parse::<u32>())
    else {
        return false;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    year > 0 && (1..=days).contains(&day)
}

/// A valid time string: `HH:MM`, or `HH:MM:SS` with an optional fraction of
/// one to three digits.
fn is_valid_time(s: &str) -> bool {
    let parts: Vec<&str> = s.split(':').collect();
    let two = |p: &str, max: u32| {
        p.len() == 2
            && p.bytes().all(|b| b.is_ascii_digit())
            && p.parse::<u32>().is_ok_and(|v| v <= max)
    };
    match parts.as_slice() {
        [h, m] => two(h, 23) && two(m, 59),
        [h, m, sec] => {
            let (whole, frac) = match sec.split_once('.') {
                Some((w, f)) => (w, Some(f)),
                None => (*sec, None),
            };
            let frac_ok = frac.is_none_or(|f| {
                (1..=3).contains(&f.len()) && f.bytes().all(|b| b.is_ascii_digit())
            });
            two(h, 23) && two(m, 59) && two(whole, 59) && frac_ok
        }
        _ => false,
    }
}

/// `form.reset()`: every control the form owns goes back to its default
/// state. The dirty value, checkedness or selection is dropped, so the value
/// attribute, `checked` attribute, `selected` option or text content applies.
pub(crate) fn reset_form(doc: &mut Document, form: NodeId) {
    let controls: Vec<NodeId> = doc
        .descendants(doc.tree_root(form))
        .filter(|&n| {
            doc.tag(n)
                .is_some_and(|t| matches!(t, "input" | "select" | "textarea"))
                && form_owner(doc, n) == Some(form)
        })
        .collect();
    for n in controls {
        doc.values.remove(&n);
        doc.checked.remove(&n);
        doc.files.remove(&n);
    }
}

/// Re-sanitize a dirty value after the element's `type` changed.
pub(crate) fn resanitize_input(doc: &mut Document, n: NodeId) {
    if !doc.is(n, "input") {
        return;
    }
    if let Some(cur) = doc.values.get(&n).cloned() {
        let v = sanitize_input(doc, n, &cur);
        doc.values.insert(n, v);
    }
}

/// The value of a form entry.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Entry {
    Text(String),
    File(cs_dom::File),
}

fn no_file() -> cs_dom::File {
    cs_dom::File {
        id: 0,
        name: String::new(),
        path: String::new(),
        mime: "application/octet-stream".into(),
        modified: 0.0,
        bytes: Vec::new().into(),
    }
}

/// How a form's entries are written into a request.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum FormType {
    UrlEncoded,
    Multipart,
    Plain,
}

/// The body of a form's request, and its type.
pub(crate) fn form_body(entries: &[(String, Entry)], how: FormType) -> (Vec<u8>, String) {
    let plain = |v: &Entry| match v {
        Entry::Text(t) => t.clone(),
        Entry::File(f) => f.name.clone(),
    };
    match how {
        FormType::UrlEncoded => {
            let encode = cs_net::url::form_encode;
            let pairs: Vec<String> = entries
                .iter()
                .map(|(k, v)| format!("{}={}", encode(k), encode(&plain(v))))
                .collect();
            let ty = "application/x-www-form-urlencoded";
            (pairs.join("&").into_bytes(), ty.into())
        }
        FormType::Plain => {
            let lines = entries.iter().map(|(k, v)| format!("{k}={}\r\n", plain(v)));
            (lines.collect::<String>().into_bytes(), "text/plain".into())
        }
        FormType::Multipart => {
            let mut boundary = String::from("----cellsurfFormBoundary");
            for b in crate::js::net::system_random(16).unwrap_or_default() {
                boundary += &format!("{b:02x}");
            }
            let name = |s: &str| {
                let s = s.replace("\r\n", "\n").replace(['\r', '\n'], "%0D%0A");
                s.replace('"', "%22")
            };
            let mut out = Vec::new();
            for (k, v) in entries {
                let head = format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"",
                    name(k)
                );
                out.extend_from_slice(head.as_bytes());
                match v {
                    Entry::Text(t) => {
                        out.extend_from_slice(format!("\r\n\r\n{t}").as_bytes());
                    }
                    Entry::File(f) => {
                        let mime = match f.mime.as_str() {
                            "" => "application/octet-stream",
                            m => m,
                        };
                        let head = format!(
                            "; filename=\"{}\"\r\nContent-Type: {mime}\r\n\r\n",
                            name(&f.name)
                        );
                        out.extend_from_slice(head.as_bytes());
                        out.extend_from_slice(&f.bytes);
                    }
                }
                out.extend_from_slice(b"\r\n");
            }
            out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
            (out, format!("multipart/form-data; boundary={boundary}"))
        }
    }
}

/// The entries a form submits (its "successful controls"), in tree order:
/// what `<form>` submission sends and `new FormData(form)` holds.
pub(crate) fn form_entries(
    d: &Document,
    form: NodeId,
    submitter: Option<NodeId>,
) -> Vec<(String, Entry)> {
    let mut pairs: Vec<(String, Entry)> = Vec::new();
    let text = |s: &str| Entry::Text(s.to_string());
    let controls: Vec<NodeId> = d.descendants(form).collect();
    for n in controls {
        let Some(tag) = d.tag(n) else { continue };
        if !matches!(tag, "input" | "select" | "textarea" | "button")
            || d.attr(n, "disabled").is_some()
        {
            continue;
        }
        let name = d.attr(n, "name").unwrap_or("").to_string();
        match tag {
            "input" => {
                let ty = d.attr(n, "type").unwrap_or("text").to_ascii_lowercase();
                match ty.as_str() {
                    "submit" | "button" | "reset" => {
                        if Some(n) == submitter && ty == "submit" && !name.is_empty() {
                            pairs.push((name, text(d.attr(n, "value").unwrap_or("Submit"))));
                        }
                    }
                    "image" => {
                        if Some(n) == submitter {
                            let pre = if name.is_empty() {
                                String::new()
                            } else {
                                format!("{name}.")
                            };
                            pairs.push((format!("{pre}x"), text("0")));
                            pairs.push((format!("{pre}y"), text("0")));
                        }
                    }
                    "checkbox" | "radio" => {
                        if !name.is_empty() && checked_of(d, n) {
                            pairs.push((name, text(d.attr(n, "value").unwrap_or("on"))));
                        }
                    }
                    "file" => {
                        let files = d.files.get(&n).cloned().unwrap_or_default();
                        // (none is one without a name)
                        let files = if files.is_empty() {
                            vec![no_file()]
                        } else {
                            files
                        };
                        if !name.is_empty() {
                            let files = files.into_iter().map(|f| (name.clone(), Entry::File(f)));
                            pairs.extend(files);
                        }
                    }
                    _ => {
                        if !name.is_empty() {
                            pairs.push((name, Entry::Text(value_of(d, n))));
                        }
                    }
                }
            }
            "textarea" => {
                if !name.is_empty() {
                    pairs.push((
                        name,
                        text(&value_of(d, n).replace("\r\n", "\n").replace('\n', "\r\n")),
                    ));
                }
            }
            "select" => {
                if !name.is_empty() {
                    let all: Vec<NodeId> =
                        d.descendants(n).filter(|&o| d.is(o, "option")).collect();
                    if let Some(&o) = all.get(selected_index(d, n).max(0) as usize) {
                        let v = d.attr(o, "value").map(str::to_string).unwrap_or_else(|| {
                            d.text_content(o)
                                .split_whitespace()
                                .collect::<Vec<_>>()
                                .join(" ")
                        });
                        pairs.push((name, Entry::Text(v)));
                    }
                }
            }
            "button" if Some(n) == submitter && !name.is_empty() => {
                pairs.push((name, text(d.attr(n, "value").unwrap_or(""))));
            }
            _ => {}
        }
    }
    pairs
}

pub(crate) fn checked_of(doc: &Document, n: NodeId) -> bool {
    doc.checked
        .get(&n)
        .copied()
        .unwrap_or(doc.attr(n, "checked").is_some())
}

/// Index of the selected option (-1 when there are none).
pub(crate) fn selected_index(doc: &Document, sel: NodeId) -> i64 {
    let all: Vec<NodeId> = doc
        .descendants(sel)
        .filter(|&o| doc.is(o, "option"))
        .collect();
    if all.is_empty() {
        return -1;
    }
    if let Some(i) = doc.values.get(&sel).and_then(|v| v.parse::<i64>().ok()) {
        return i.min(all.len() as i64 - 1);
    }
    all.iter()
        .position(|&o| doc.attr(o, "selected").is_some())
        .unwrap_or(0) as i64
}

pub(crate) fn form_owner(doc: &Document, n: NodeId) -> Option<NodeId> {
    if let Some(id) = doc.attr(n, "form") {
        if let Some(f) = doc.get_element_by_id(id).filter(|&f| doc.is(f, "form")) {
            return Some(f);
        }
    }
    doc.ancestors(n).find(|&a| doc.is(a, "form"))
}

/// The radio buttons that share `n`'s group (including `n`).
pub(crate) fn radio_group(doc: &Document, n: NodeId) -> Vec<NodeId> {
    let name = doc.attr(n, "name").unwrap_or("");
    if name.is_empty() {
        return vec![n];
    }
    let form = form_owner(doc, n);
    doc.descendants(doc.tree_root(n))
        .filter(|&r| {
            doc.is(r, "input")
                && doc
                    .attr(r, "type")
                    .map(|t| t.eq_ignore_ascii_case("radio"))
                    .unwrap_or(false)
                && doc.attr(r, "name") == Some(name)
                && form_owner(doc, r) == form
        })
        .collect()
}

pub(crate) fn is_focusable(doc: &Document, n: NodeId) -> bool {
    let Some(e) = doc.element(n) else {
        return false;
    };
    if e.attr("disabled").is_some() {
        return false;
    }
    let tabindex = e
        .attr("tabindex")
        .map(|t| t.trim().parse::<i32>().is_ok())
        .unwrap_or(false);
    match (e.ns, e.name.as_str()) {
        (Namespace::Html, "input") => e
            .attr("type")
            .map(|t| !t.eq_ignore_ascii_case("hidden"))
            .unwrap_or(true),
        (Namespace::Html, "textarea" | "select" | "button" | "summary" | "iframe") => true,
        (Namespace::Html, "video" | "audio") => e.attr("controls").is_some() || tabindex,
        (Namespace::Html, "a" | "area") => e.attr("href").is_some() || tabindex,
        _ => tabindex || e.attr("contenteditable").is_some() && editing_host(doc, n) == Some(n),
    }
}

#[derive(Debug)]
pub(crate) enum Img {
    Pending,
    Decoding,
    Loaded(Arc<Raster>),
    Failed,
}

/// What a document is given with its address: whose it is and what it may
/// do.
#[derive(Clone)]
pub(crate) struct DocInit {
    pub origin: Origin,
    pub csp: Csp,
    pub sandbox: Sandbox,
    /// What relative URLs resolve against, if not the page's own address.
    pub base: Option<Url>,
    /// Never in quirks mode, whatever the doctype.
    pub standards: bool,
}

impl DocInit {
    /// A tab's own page, without policies.
    pub fn of(url: &Url) -> DocInit {
        DocInit {
            origin: Origin::of(url),
            csp: Csp::default(),
            sandbox: Sandbox::default(),
            base: None,
            standards: url.scheme == "about" && url.path == "srcdoc",
        }
    }
}

/// A module file: URL, type, and its text and final address (redirects may
/// lead elsewhere) or why there is none.
pub(crate) type ModuleFile = (String, String, Result<(String, String), String>);

/// What a frame shows.
pub(crate) struct Painted {
    /// Not in text mode, nor while the page scrolls.
    trace: Option<cs_gfx::Trace>,
    /// How far the page was scrolled.
    scroll: (f32, f32),
}

pub(crate) struct Page {
    pub url: Url,
    pub base: Url,
    pub origin: Origin,
    pub csp: Csp,
    /// `csp` isn't known yet to those who have a copy.
    pub csp_changed: bool,
    pub sandbox: Sandbox,
    pub doc: Document,
    pub cascade: Cascade,
    pub sheets: Vec<Sheet>,
    pub sheets_dirty: bool,
    shadow_styles: shadow::ShadowStyles,
    pub styles: Option<StyleMap>,
    /// Text mode: the width of a character (CSS px).
    pub text_cell: Option<f32>,
    pub layout: LayoutResult,
    /// `layout` indexed by element, made when first asked for.
    geometry: Geometry,
    /// `geometry` is that of `layout`.
    geometry_read: bool,
    /// `<link>`s that finished loading (true) or failed, for the tab to
    /// fire their `load` and `error` events.
    pub link_events: Vec<(NodeId, bool)>,
    /// Links already preloaded or refused.
    linked: HashSet<NodeId>,
    pub images: HashMap<String, Img>,
    /// Animated images by URL: one player for every use of the image.
    pub anims: HashMap<String, Player>,
    pub img_nodes: HashMap<NodeId, (String, f32)>,
    pub img_loads: crate::images::ImageLoads,
    /// A script waits for `document.fonts.ready`.
    pub fonts_awaited: bool,
    /// Canvases scripts draw on.
    pub canvases: crate::js::canvas::Store,
    pub media: crate::media::Store,
    pub bg_urls: HashMap<String, String>,
    pub reqs: HashMap<u64, Res>,
    pub decodes: HashMap<u64, String>,
    pub fonts: WebFonts,
    pub scroll_x: f32,
    pub scroll_y: f32,
    /// The scroll position scripts were last told about: a `scroll` event
    /// fires when the position moves away from it.
    pub scroll_fired: (f32, f32),
    /// Scroll offsets of scroll containers (inner scrolling), by element;
    /// copied into the layout after each relayout.
    pub scroll_offsets: HashMap<NodeId, (f32, f32)>,
    /// Elements that scrolled since scripts were last told: each gets a
    /// `scroll` event (not bubbling).
    pub scrolled_elements: Vec<NodeId>,
    /// Counts layouts and inner scrolls (whatever moves boxes, but for
    /// the page's own scrolling).
    pub moves: u64,
    pub rendered: bool,
    pub created: Instant,
    /// Every style has to be computed again.
    pub style_dirty: bool,
    /// Styles, or the layout, may be out of date after changes of `doc`.
    dom_dirty: bool,
    /// Everything has to be laid out again.
    pub layout_dirty: bool,
    /// The elements that changed since the last layout; `stale`: enough to
    /// lay them out again.
    pub(crate) changed: HashSet<NodeId>,
    stale: bool,
    /// The fonts of the last layout.
    layout_fonts: Option<Arc<FontDb>>,
    pub paint_dirty: bool,
    pub total: usize,
    pub done: usize,
    has_hover_rules: bool,
    /// Scroll to restore (history navigation) or fragment to scroll to,
    /// applied after the first render.
    pub restore_scroll: Option<f32>,
    pub target: Option<NodeId>,
    /// Incremental parser while the document is loading with scripts.
    pub parser: Option<cs_html::Parser>,
    pub parse: ParseState,
    pub ready: Ready,
    /// `doc.version` when styles were last computed.
    styled_version: u64,
    pub synced_version: u64,
    /// Fetched external scripts: source text or the failure.
    pub script_src: HashMap<NodeId, Result<String, String>>,
    /// `defer` scripts in order, run after parsing.
    pub deferred: VecDeque<NodeId>,
    /// `async` and script-inserted external scripts, run when loaded.
    pub async_scripts: Vec<NodeId>,
    /// Module files that arrived (or failed), waiting for
    /// `Js::modules_pump`.
    pub module_src: Vec<ModuleFile>,
    /// Do cookies go with requests for module files (of this origin)?
    pub module_cookies: bool,
    /// In a worker that runs a module: its address, as asked for.
    pub worker_script: Option<String>,
    pub dcl_fired: bool,
    pub load_fired: bool,
    /// Scripts that a script inserted, not the parser.
    pub inserted: HashSet<NodeId>,
    /// The `integrity` of module scripts by URL.
    pub integrity: HashMap<String, String>,
    /// Policies found in the document.
    metas: HashSet<NodeId>,
    /// Event types with inline `on…` attributes in the document.
    pub inline_handlers: HashSet<String>,
    /// Subresource URLs this page was refused, each reported once, and the
    /// reports waiting for the console (drained by the tab).
    refused: HashSet<String>,
    pub blocked: Vec<String>,
    /// The `<base href>` has been applied.
    base_set: bool,
    /// The document's `<iframe>` elements, in order, and those whose `src`
    /// or `srcdoc` a script has set since the tab last looked.
    pub frames: Vec<NodeId>,
    pub frame_sources: Vec<NodeId>,
    /// The selection in each text field.
    pub fields: Fields,
}

/// How the tab wants a page painted.
pub(crate) struct Look<'a> {
    pub focus: Option<NodeId>,
    /// Show the caret in editable content.
    pub caret: bool,
    pub highlights: Vec<Rect>,
    pub current: &'a [Rect],
    pub frames: &'a cs_paint::Frames<'a>,
}

pub(crate) fn media_matches(media: &Option<String>, ctx: &MediaContext) -> bool {
    let Some(m) = media else { return true };
    let m = m.trim();
    if m.is_empty() || m.eq_ignore_ascii_case("all") || m.eq_ignore_ascii_case("screen") {
        return true;
    }
    match parse_stylesheet(&format!("@media {m} {{}}")).first() {
        Some(Rule::Media { query, .. }) => cs_css::media::evaluate(query, ctx),
        _ => true,
    }
}

fn css_request(url: Url) -> Request {
    let mut r = Request::get(url);
    r.headers.set("Accept", "text/css,*/*;q=0.1");
    r
}

fn image_request(url: Url) -> Request {
    let mut r = Request::get(url);
    // only formats we decode (cs-codec, and SVG documents), so content
    // negotiation avoids AVIF
    r.headers.set(
        "Accept",
        "image/webp,image/png,image/jpeg,image/gif,image/svg+xml,image/bmp;q=0.9,*/*;q=0.5",
    );
    r
}

/// Is an image response an SVG document? By sniffing, or by its type when
/// the bytes are no raster format (a PNG served as SVG is still a PNG).
fn is_svg_image(r: &cs_net::Response) -> bool {
    use cs_codec::ImageFormat;
    match cs_codec::sniff_image(&r.body) {
        ImageFormat::Svg => true,
        ImageFormat::Unknown => r.mime() == "image/svg+xml",
        _ => false,
    }
}

/// Image types we draw (cs-codec's, and SVG documents): a `<picture>`
/// `<source>` of another type is skipped.
const DECODABLE_TYPES: [&str; 6] = [
    "image/webp",
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/bmp",
    "image/svg+xml",
];

/// The first `<source>` of a `<picture>` before `img` whose `type` we
/// decode and whose `srcset` has a candidate. Sources with a `media`
/// condition are skipped: images are requested before layout, without a
/// viewport to evaluate it against, so those fall through to the `<img>`.
/// Width descriptors (`400w`) pick the narrowest candidate at least 640
/// CSS pixels wide at `dpr`, else the widest, shown at its natural size.
fn picture_source(doc: &Document, img: NodeId, dpr: f32) -> Option<(String, f32)> {
    let p = doc.parent(img).filter(|&p| doc.is(p, "picture"))?;
    for c in doc.children(p) {
        if c == img {
            break;
        }
        if !doc.is(c, "source") {
            continue;
        }
        if let Some(t) = doc.attr(c, "type") {
            let t = t
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if !t.is_empty() && !DECODABLE_TYPES.contains(&t.as_str()) {
                continue;
            }
        }
        if let Some(m) = doc.attr(c, "media").map(str::trim) {
            if !(m.is_empty() || m.eq_ignore_ascii_case("all") || m.eq_ignore_ascii_case("screen"))
            {
                continue;
            }
        }
        let Some(ss) = doc.attr(c, "srcset") else {
            continue;
        };
        let mut dens: Vec<(String, f32)> = Vec::new();
        let mut widths: Vec<(String, f32)> = Vec::new();
        for cand in ss.split(", ") {
            let mut parts = cand.split_whitespace();
            let Some(u) = parts.next() else { continue };
            match parts.next() {
                Some(d) if d.ends_with('w') => {
                    if let Ok(v) = d.trim_end_matches('w').parse::<f32>() {
                        widths.push((u.to_string(), v));
                    }
                }
                Some(d) if d.ends_with('x') => {
                    if let Ok(v) = d.trim_end_matches('x').parse::<f32>() {
                        dens.push((u.to_string(), v.max(0.1)));
                    }
                }
                _ => dens.push((u.to_string(), 1.0)),
            }
        }
        if !dens.is_empty() {
            dens.sort_by(|a, b| a.1.total_cmp(&b.1));
            return dens
                .iter()
                .find(|c| c.1 >= dpr - 0.01)
                .or(dens.last())
                .cloned();
        }
        if !widths.is_empty() {
            widths.sort_by(|a, b| a.1.total_cmp(&b.1));
            let want = 640.0 * dpr;
            let w = widths.iter().find(|c| c.1 >= want).or(widths.last())?;
            return Some((w.0.clone(), 1.0));
        }
    }
    None
}

/// Pick an `<img>` source: a `<picture>` source (see [`picture_source`]),
/// else `srcset` density candidates nearest above `dpr`, else `src`.
/// Returns (url, density).
fn pick_src(doc: &Document, n: NodeId, dpr: f32) -> Option<(String, f32)> {
    if let Some(s) = picture_source(doc, n, dpr) {
        return Some(s);
    }
    let src = doc.attr(n, "src").map(str::trim).filter(|s| !s.is_empty());
    if let Some(ss) = doc.attr(n, "srcset") {
        let mut cands: Vec<(String, f32)> = Vec::new();
        for c in ss.split(", ") {
            let mut parts = c.split_whitespace();
            let Some(u) = parts.next() else { continue };
            match parts.next() {
                Some(d) if d.ends_with('x') => {
                    if let Ok(v) = d.trim_end_matches('x').parse::<f32>() {
                        cands.push((u.to_string(), v.max(0.1)));
                    }
                }
                Some(d) if d.ends_with('w') => {}
                _ => cands.push((u.to_string(), 1.0)),
            }
        }
        if let Some(s) = src {
            if !cands.iter().any(|c| c.1 == 1.0) {
                cands.push((s.to_string(), 1.0));
            }
        }
        cands.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
        if let Some(c) = cands.iter().find(|c| c.1 >= dpr - 0.01).or(cands.last()) {
            return Some(c.clone());
        }
    }
    src.map(|s| (s.to_string(), 1.0))
}

impl Page {
    /// A page for `html`. With `scripting` the document starts empty and
    /// the tab drives [`Page::parser`]; otherwise it is parsed at once.
    pub fn new(
        url: Url,
        init: DocInit,
        html: &str,
        fetcher: &Fetcher,
        dpr: f32,
        scripting: bool,
    ) -> Page {
        let (doc, parser) = if scripting {
            let mut parser = cs_html::Parser::new(html, true);
            parser.standards = init.standards;
            (Document::new(), Some(parser))
        } else {
            let mut doc = cs_html::parse_document(html, false);
            doc.quirks &= !init.standards;
            doc.limited_quirks &= !init.standards;
            (doc, None)
        };
        let mut p = Page {
            base: init.base.unwrap_or_else(|| url.clone()),
            url,
            origin: init.origin,
            csp: init.csp,
            csp_changed: true,
            sandbox: init.sandbox,
            doc,
            cascade: if scripting {
                Cascade::with_scripting()
            } else {
                Cascade::new()
            },
            sheets: Vec::new(),
            sheets_dirty: true,
            shadow_styles: Default::default(),
            styles: None,
            text_cell: None,
            layout: LayoutResult::empty(),
            geometry: Geometry::default(),
            geometry_read: false,
            link_events: Vec::new(),
            linked: HashSet::new(),
            images: HashMap::new(),
            anims: HashMap::new(),
            img_nodes: HashMap::new(),
            img_loads: Default::default(),
            fonts_awaited: false,
            canvases: Default::default(),
            media: Default::default(),
            bg_urls: HashMap::new(),
            reqs: HashMap::new(),
            decodes: HashMap::new(),
            fonts: WebFonts::default(),
            scroll_x: 0.0,
            scroll_y: 0.0,
            scroll_fired: (0.0, 0.0),
            scroll_offsets: HashMap::new(),
            scrolled_elements: Vec::new(),
            moves: 0,
            rendered: false,
            created: Instant::now(),
            style_dirty: true,
            dom_dirty: false,
            layout_dirty: true,
            changed: HashSet::new(),
            stale: false,
            layout_fonts: None,
            paint_dirty: true,
            total: 0,
            done: 0,
            has_hover_rules: false,
            restore_scroll: None,
            target: None,
            parse: if scripting {
                ParseState::Parsing
            } else {
                ParseState::Done
            },
            parser,
            ready: if scripting {
                Ready::Loading
            } else {
                Ready::Complete
            },
            styled_version: 0,
            synced_version: u64::MAX,
            script_src: HashMap::new(),
            deferred: VecDeque::new(),
            async_scripts: Vec::new(),
            module_src: Vec::new(),
            module_cookies: true,
            worker_script: None,
            dcl_fired: !scripting,
            load_fired: !scripting,
            inserted: HashSet::new(),
            integrity: HashMap::new(),
            metas: HashSet::new(),
            inline_handlers: HashSet::new(),
            refused: HashSet::new(),
            blocked: Vec::new(),
            base_set: false,
            frames: Vec::new(),
            frame_sources: Vec::new(),
            fields: Fields::default(),
        };
        p.sync_resources(fetcher, dpr);
        p
    }

    /// Does a sheet of the document or of a shadow tree style `:hover`?
    pub fn has_hover_rules(&self) -> bool {
        self.has_hover_rules || self.shadow_styles.hover
    }

    /// The document changed since styles were computed: bring them up to
    /// date.
    pub fn note_dom_changes(&mut self) {
        self.dom_dirty = self.doc.version != self.styled_version;
    }

    /// Are the styles out of date?
    pub fn needs_style(&self) -> bool {
        let sheets = self.sheets_dirty || self.shadow_styles.dirty;
        self.style_dirty || self.dom_dirty || sheets || self.styles.is_none()
    }

    /// May this page load `u`, as far as its origin ([`cors::may_load`])
    /// and its policy go?
    fn may_load(&mut self, u: &Url, what: Use) -> bool {
        let ok = cors::may_load(&self.origin, u)
            .and_then(|()| self.csp.allows(what, &self.origin, u, false));
        self.noted(ok)
    }

    /// The same for the script or style sheet of element `n`.
    fn may_load_for(&mut self, n: NodeId, u: &Url, what: Use) -> bool {
        let ok = cors::may_load(&self.origin, u).and_then(|()| self.element_may(n, what, u, false));
        self.noted(ok)
    }

    /// Does the page's policy let element `n` use `u`?
    pub fn element_may(
        &self,
        n: NodeId,
        what: Use,
        u: &Url,
        redirected: bool,
    ) -> Result<(), String> {
        let nonce = self.doc.attr(n, "nonce");
        let by_parser = !self.inserted.contains(&n);
        self.csp
            .allows_element(what, &self.origin, u, redirected, nonce, by_parser)
    }

    /// Does it let element `n` have `text` as its script or style?
    pub fn may_inline(&mut self, n: NodeId, what: Inline, text: &str) -> bool {
        let ok = self
            .csp
            .allows_inline(what, text, self.doc.attr(n, "nonce"));
        self.noted(ok)
    }

    /// Is it allowed? A refusal is reported once.
    pub fn noted(&mut self, r: Result<(), String>) -> bool {
        let Err(why) = r else { return true };
        if self.refused.len() < 1000 && self.refused.insert(why.clone()) {
            self.blocked.push(why);
        }
        false
    }

    /// `u` as the page loads it: over https where the policy asks for that,
    /// and for images rather than not at all.
    pub fn upgraded(&self, mut u: Url, what: Use) -> Url {
        let image = what == Use::Image && self.origin.secure;
        if (image || self.csp.upgrades()) && !u.is_potentially_trustworthy() {
            cs_net::hsts::to_https(&mut u);
        }
        u
    }

    /// May the page use the response `r` to what it asked for?
    fn accepts(&mut self, res: &Res, r: &cs_net::Response) -> Result<(), String> {
        if !r.ok() {
            return Ok(()); // nobody uses it
        }
        let (what, node) = match res {
            Res::Script(n) => (Use::Script, Some(*n)),
            Res::Sheet(i) => {
                let s = self.sheets.get(*i);
                let link = s.filter(|s| !s.is_import).and_then(|s| s.node);
                (Use::Style, link)
            }
            Res::Preload(n) => (Use::Style, Some(*n)),
            Res::Image(_) => (Use::Image, None),
            Res::Font(_) => (Use::Font, None),
            Res::Module(url, _) => {
                if self.is_worker_script(url) {
                    return match cors::same_origin(&self.origin, &r.url) || !r.redirected {
                        true => Ok(()),
                        false => Err(format!("it was redirected to {}", r.url)),
                    };
                }
                if let Some(want) = self.integrity.get(url) {
                    cors::integrity(want, r)?;
                }
                return self.csp.allows_import(&self.origin, &r.url, r.redirected);
            }
        };
        // A redirect may have led somewhere this page may not load from
        // (an https page's script ending on http): check the final URL.
        cors::may_load(&self.origin, &r.url)?;
        if r.redirected {
            match node {
                Some(n) => self.element_may(n, what, &r.url, true)?,
                None => self.csp.allows(what, &self.origin, &r.url, true)?,
            }
        }
        match res {
            Res::Image(key) => return self.img_loads.arrived(&self.origin, key, r),
            Res::Font(_) => return cors::font_response(&self.origin, r),
            Res::Script(_) => cors::script_type(r)?,
            _ => cors::style_type(r)?,
        }
        let attr = |k| node.and_then(|n| self.doc.attr(n, k));
        cors::element_response(&self.origin, r, attr("crossorigin"), attr("integrity"))
    }

    /// Fetch a script for element `n` (counted in the load progress). A
    /// script the page may not load fails at once.
    pub fn fetch_script(&mut self, fetcher: &Fetcher, n: NodeId, url: Url) {
        let url = self.upgraded(url, Use::Script);
        if !self.may_load_for(n, &url, Use::Script) {
            self.script_src
                .insert(n, Err("blocked by the page's request policy".into()));
            return;
        }
        let mut r = Request::get(url);
        r.headers.set("Accept", "*/*");
        let r = self.element_request(n, r);
        self.submit(fetcher, r, Res::Script(n));
    }

    fn element_request(&self, n: NodeId, r: Request) -> Request {
        cors::element_request(&self.origin, r, self.doc.attr(n, "crossorigin"))
    }

    /// Fetch a module file for this page (counted in the load progress).
    /// A request the page may not make (mixed content, `file:` outside
    /// the page's directory) fails at once; the reason is returned for
    /// the console.
    pub fn fetch_module(&mut self, fetcher: &Fetcher, url: String, kind: String) -> Option<String> {
        let req = Url::parse(&url).map_err(|e| e.to_string()).and_then(|u| {
            let u = self.upgraded(u, Use::Script);
            if !self.is_worker_script(&url) {
                self.csp.allows_import(&self.origin, &u, false)?;
            }
            cors::module_request(&self.origin, &u, &kind)
        });
        match req {
            Ok(mut r) => {
                r.with_cookies = self.module_cookies;
                self.submit(fetcher, r, Res::Module(url, kind));
                None
            }
            Err(why) => {
                let warn = format!("Failed to load module script {url}: {why}");
                self.module_src.push((url, kind, Err(why)));
                Some(warn)
            }
        }
    }

    /// Is `url` the module that a worker runs? Whoever made the worker was
    /// asked if it may, and its response brings the policy for the rest.
    fn is_worker_script(&self, url: &str) -> bool {
        self.worker_script.as_deref() == Some(url)
    }

    /// Change the document's address without loading anything
    /// (`pushState`, fragment navigation, history traversal within the
    /// document). Relative URLs resolve against the new address from then
    /// on, unless a `<base href>` fixed the base.
    pub fn set_url(&mut self, url: Url) {
        if !self.base_set {
            self.base = url.clone();
        }
        if self.url.scheme != "about" {
            self.origin.url = url.clone();
        }
        self.url = url;
    }

    /// A script set the `src` or `srcdoc` of `n`; for a frame that loads
    /// it, also when the value is the old one.
    pub fn frame_source_set(&mut self, n: NodeId) {
        if self.frames.contains(&n) && !self.frame_sources.contains(&n) {
            self.frame_sources.push(n);
        }
    }

    /// The `target` that `<base>` gives links and forms without their own.
    pub fn base_target(&self) -> Option<&str> {
        self.doc
            .descendants(ROOT)
            .find(|&n| self.doc.is(n, "base") && self.doc.attr(n, "target").is_some())
            .and_then(|n| self.doc.attr(n, "target"))
    }

    pub fn title(&self) -> String {
        self.doc
            .title()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn submit(&mut self, fetcher: &Fetcher, mut req: Request, res: Res) {
        self.origin.sign(&mut req);
        let id = fetcher.submit(req);
        self.reqs.insert(id, res);
        self.total += 1;
    }

    /// Bring stylesheets, images and the base URL in line with the
    /// document (after parsing steps and scripts). Cheap when nothing
    /// changed.
    pub fn sync_resources(&mut self, fetcher: &Fetcher, dpr: f32) {
        if self.synced_version == self.doc.structure {
            return;
        }
        self.synced_version = self.doc.structure;
        for n in self.img_loads.take_loose() {
            if let Some((src, density)) = pick_src(&self.doc, n, dpr) {
                self.want_image(n, &src, density, fetcher);
            }
        }
        let nodes: Vec<NodeId> = self.doc.shadow_including_descendants(ROOT).collect();
        let mut seen: HashSet<NodeId> = HashSet::new();
        let mut changed = false;
        let mut shadow_changed = false;
        // the sheet in use of each `<style>` and `<link>`
        let by_node: HashMap<NodeId, usize> = (0..self.sheets.len())
            .filter(|&i| !self.sheets[i].disabled)
            .filter_map(|i| Some((self.sheets[i].node?, i)))
            .collect();
        self.frames.clear();
        for n in nodes {
            let Some(e) = self.doc.element(n) else {
                continue;
            };
            for a in &e.attrs {
                if let Some(ev) = a.name.strip_prefix("on") {
                    if !self.inline_handlers.contains(ev) {
                        self.inline_handlers.insert(ev.to_string());
                    }
                }
            }
            if e.ns == Namespace::Svg {
                // an SVG `<image>`: fetched like an `<img>` (see
                // cs_layout::svg::image)
                let src = cs_layout::svg::image::href_of(&self.doc, n).map(str::to_string);
                if let Some(src) = src {
                    self.want_image(n, &src, 1.0, fetcher);
                }
                continue;
            }
            if e.ns != Namespace::Html {
                continue;
            }
            let tag = e.name.clone();
            match tag.as_str() {
                "base" if !self.base_set => {
                    if let Some(href) = self.doc.attr(n, "href") {
                        if let Ok(u) = self.base.join(href.trim()) {
                            let ok = self.csp.allows(Use::Base, &self.origin, &u, false);
                            let odd = matches!(u.scheme.as_str(), "data" | "javascript");
                            if self.noted(ok) && !odd {
                                self.base = u;
                            }
                        }
                        self.base_set = true;
                    }
                }
                "meta" if !self.metas.contains(&n) => {
                    let of = |k| self.doc.attr(n, k).unwrap_or("").trim();
                    let policy = of("http-equiv").eq_ignore_ascii_case("content-security-policy");
                    let head = self.doc.parent(n).is_some_and(|p| self.doc.is(p, "head"));
                    if policy && head {
                        self.csp.add_meta(of("content"));
                        self.csp_changed = true;
                        self.metas.insert(n);
                    }
                }
                "style" => {
                    if self.doc.ancestors(n).any(|a| self.doc.is(a, "svg")) {
                        continue;
                    }
                    seen.insert(n);
                    let root = self.doc.containing_shadow_root(n);
                    let old = by_node.get(&n).copied();
                    // nearly always one text node that did not change: no
                    // need to copy it, a component has many
                    let text = self.doc.node(n).first_child;
                    let one = text.filter(|&t| self.doc.node(t).next_sibling.is_none());
                    let unchanged = old.is_some_and(|i| {
                        let s = &self.sheets[i];
                        s.root == root
                            && s.media.as_deref() == self.doc.attr(n, "media")
                            && one.and_then(|t| self.doc.text(t)) == Some(&s.source)
                    });
                    if unchanged {
                        continue;
                    }
                    let mut css = self.doc.text_content(n);
                    if !self.may_inline(n, Inline::Style, &css) {
                        css.clear();
                    }
                    let media = self.doc.attr(n, "media").map(str::to_string);
                    match old {
                        Some(i)
                            if self.sheets[i].source == css
                                && self.sheets[i].media == media
                                && self.sheets[i].root == root => {}
                        old => {
                            if let Some(i) = old {
                                self.sheets[i].disabled = true;
                                shadow_changed |= self.sheets[i].root.is_some();
                                changed |= self.sheets[i].root.is_none();
                            }
                            self.sheets.push(Sheet {
                                base: self.base.clone(),
                                css: Some(css.clone()),
                                media,
                                pending: false,
                                imports: Vec::new(),
                                is_import: false,
                                layer: Vec::new(),
                                node: Some(n),
                                source: css,
                                disabled: false,
                                root,
                                alias: None,
                            });
                            let i = self.sheets.len() - 1;
                            self.scan_imports(i, fetcher);
                            shadow_changed |= root.is_some();
                            changed |= root.is_none();
                        }
                    }
                }
                "link" => {
                    let rel = self.doc.attr(n, "rel").unwrap_or("").to_ascii_lowercase();
                    let rels: Vec<&str> = rel.split_whitespace().collect();
                    if rels.contains(&"preload") {
                        self.preload_style(n, fetcher);
                        continue;
                    }
                    if !rels.contains(&"stylesheet")
                        || rels.contains(&"alternate")
                        || self.doc.attr(n, "disabled").is_some()
                    {
                        continue;
                    }
                    let Some(href) = self.doc.attr(n, "href") else {
                        continue;
                    };
                    let Ok(u) = self.base.join(href.trim()) else {
                        continue;
                    };
                    let u = self.upgraded(u, Use::Style);
                    if !self.may_load_for(n, &u, Use::Style) {
                        if self.linked.len() < MAX_SHEETS && self.linked.insert(n) {
                            self.link_events.push((n, false));
                        }
                        continue;
                    }
                    let media = self.doc.attr(n, "media").map(str::to_string);
                    let key = u.to_string();
                    seen.insert(n);
                    let root = self.doc.containing_shadow_root(n);
                    match by_node.get(&n).copied() {
                        Some(i)
                            if self.sheets[i].source == key
                                && self.sheets[i].media == media
                                && self.sheets[i].root == root => {}
                        old => {
                            if let Some(i) = old {
                                self.sheets[i].disabled = true;
                                shadow_changed |= self.sheets[i].root.is_some();
                                changed |= self.sheets[i].root.is_none();
                            }
                            // every instance of a component links the same
                            // sheet: one request and one limit for all
                            let alias = root.and_then(|_| {
                                self.sheets.iter().position(|s| {
                                    s.alias.is_none()
                                        && !s.pending
                                        && s.source == key
                                        && s.css.is_some()
                                })
                            });
                            let own = self.sheets.iter().filter(|s| s.alias.is_none());
                            if alias.is_none() && own.count() >= MAX_SHEETS {
                                continue;
                            }
                            self.sheets.push(Sheet {
                                base: u.clone(),
                                css: None,
                                media,
                                pending: true,
                                imports: Vec::new(),
                                is_import: false,
                                layer: Vec::new(),
                                node: Some(n),
                                source: key,
                                disabled: false,
                                root,
                                alias,
                            });
                            let i = self.sheets.len() - 1;
                            shadow_changed |= root.is_some();
                            changed |= root.is_none();
                            if alias.is_some() {
                                self.sheets[i].pending = false;
                                self.link_events.push((n, true));
                                continue;
                            }
                            let r = self.element_request(n, css_request(u));
                            self.submit(fetcher, r, Res::Sheet(i));
                        }
                    }
                }
                "iframe" => self.frames.push(n),
                "video" | "audio" => {
                    if let Some(poster) = self.doc.attr(n, "poster").map(str::to_string) {
                        self.want_image(n, &poster, 1.0, fetcher);
                        self.img_loads.forget(n);
                    }
                    self.media_seen(n);
                }
                "img" => {
                    if let Some((src, density)) = pick_src(&self.doc, n, dpr) {
                        self.want_image(n, &src, density, fetcher);
                    }
                }
                "input"
                    if self
                        .doc
                        .attr(n, "type")
                        .map(|t| t.eq_ignore_ascii_case("image"))
                        .unwrap_or(false) =>
                {
                    if let Some(src) = self.doc.attr(n, "src").map(str::to_string) {
                        self.want_image(n, &src, 1.0, fetcher);
                    }
                }
                _ => {}
            }
        }
        for sh in self.sheets.iter_mut() {
            if let Some(n) = sh.node {
                if !sh.disabled && !seen.contains(&n) {
                    sh.disabled = true;
                    shadow_changed |= sh.root.is_some();
                    changed |= sh.root.is_none();
                }
            }
        }
        // imports go with the sheet that has them
        self.shadow_styles.dirty |= shadow_changed;
        if changed {
            self.sheets_dirty = true;
            self.style_dirty = true;
        }
    }

    /// Pages load styles late with `<link rel=preload as=style>` and turn
    /// it into a stylesheet from its `load` handler.
    fn preload_style(&mut self, n: NodeId, fetcher: &Fetcher) {
        let style = self.doc.attr(n, "as") == Some("style");
        let Some(Ok(u)) = self.doc.attr(n, "href").map(|h| self.base.join(h.trim())) else {
            return;
        };
        if !style || self.linked.len() >= MAX_SHEETS || !self.linked.insert(n) {
            return;
        }
        let u = self.upgraded(u, Use::Style);
        if self.may_load_for(n, &u, Use::Style) {
            let r = self.element_request(n, css_request(u));
            self.submit(fetcher, r, Res::Preload(n));
        } else {
            self.link_events.push((n, false));
        }
    }

    fn want_image(&mut self, n: NodeId, src: &str, density: f32, fetcher: &Fetcher) {
        let Ok(u) = self.base.join(src) else { return };
        let u = self.upgraded(u, Use::Image);
        let key = self.image_key(n, &u);
        if self
            .img_nodes
            .get(&n)
            .is_some_and(|(k, d)| *k == key && *d == density)
        {
            return;
        }
        self.img_nodes.insert(n, (key.clone(), density));
        self.img_loads.wait(n);
        self.lay_out_again(n);
        if !self.images.contains_key(&key) {
            if self.images.len() >= MAX_IMAGES || !self.may_load(&u, Use::Image) {
                self.images.insert(key, Img::Failed);
                return;
            }
            self.images.insert(key.clone(), Img::Pending);
            let r = self.image_cors(image_request(u), &key);
            self.submit(fetcher, r, Res::Image(key));
        }
    }

    fn want_background(&mut self, raw: &str, fetcher: &Fetcher) {
        if self.bg_urls.contains_key(raw) {
            return;
        }
        let Ok(u) = self.base.join(raw) else {
            self.bg_urls.insert(raw.to_string(), String::new());
            return;
        };
        let u = self.upgraded(u, Use::Image);
        let key = u.to_string();
        self.bg_urls.insert(raw.to_string(), key.clone());
        if !self.images.contains_key(&key)
            && self.images.len() < MAX_IMAGES
            && self.may_load(&u, Use::Image)
        {
            self.images.insert(key.clone(), Img::Pending);
            self.submit(fetcher, image_request(u), Res::Image(key));
        }
    }

    fn scan_imports(&mut self, i: usize, fetcher: &Fetcher) {
        let Some(css) = self.sheets[i].css.as_ref() else {
            return;
        };
        if !css.contains("@import") && !css.contains("@IMPORT") {
            return;
        }
        let base = self.sheets[i].base.clone();
        let mut found = Vec::new();
        for r in parse_stylesheet(css) {
            match r {
                Rule::Import {
                    url,
                    media,
                    layer,
                    supports,
                } => {
                    if supports.as_deref().is_none_or(supports_condition) {
                        found.push((url, cs_css::parser::to_css(&media), layer));
                    }
                }
                Rule::LayerOrder(_) if found.is_empty() => {}
                Rule::Other => {}
                _ => break,
            }
        }
        for (url, media, layer) in found {
            let Ok(u) = base.join(&url) else { continue };
            if self.sheets.len() >= MAX_SHEETS {
                break;
            }
            let u = self.upgraded(u, Use::Style);
            if !self.may_load(&u, Use::Style) {
                continue;
            }
            let media = (!media.trim().is_empty()).then_some(media);
            let mut path = self.sheets[i].layer.clone();
            match layer {
                Some(Some(name)) => path.extend(name),
                // no name can start like this, so nothing else is in it
                Some(None) => path.push(format!("\0{}", self.sheets.len())),
                None => {}
            }
            self.sheets.push(Sheet {
                base: u.clone(),
                css: None,
                media,
                pending: true,
                imports: Vec::new(),
                is_import: true,
                layer: path,
                node: None,
                source: String::new(),
                disabled: false,
                root: self.sheets[i].root,
                alias: None,
            });
            let j = self.sheets.len() - 1;
            self.sheets[i].imports.push(j);
            self.submit(fetcher, css_request(u), Res::Sheet(j));
        }
    }

    /// Stylesheets still loading that should delay the first render.
    pub fn render_blocked(&self) -> bool {
        self.created.elapsed() < BLOCKING_TIMEOUT
            && self.sheets.iter().any(|s| s.pending && !s.disabled)
    }

    pub fn loading(&self) -> bool {
        self.done < self.total
    }

    pub fn progress(&self) -> f32 {
        if self.total == 0 {
            1.0
        } else {
            self.done as f32 / self.total as f32
        }
    }

    /// Handle a finished subresource request; returns a console warning
    /// when it failed.
    pub fn on_fetch(
        &mut self,
        (id, result): FetchResult,
        fetcher: &Fetcher,
        decoder: &Decoder,
    ) -> Option<String> {
        if let Some(Res::Module(..)) = self.reqs.get(&id) {
            return self.on_module((id, result));
        }
        let res = self.reqs.remove(&id)?;
        self.done += 1;
        let result = result.and_then(|r| {
            let refuse = |why| cs_net::NetError::new(cs_net::http::ErrorKind::Blocked, why);
            self.accepts(&res, &r).map(|()| r).map_err(refuse)
        });
        let mut warn = match &result {
            Ok(r) if !r.ok() => Some(format!(
                "Failed to load resource: the server responded with a status of {} ({}) {}",
                r.status, r.status_text, r.url
            )),
            Err(e) => Some(format!(
                "Failed to load resource: {} ({})",
                e.message,
                match &res {
                    Res::Sheet(i) => self
                        .sheets
                        .get(*i)
                        .map(|s| s.base.to_string())
                        .unwrap_or_default(),
                    Res::Image(u) => crate::images::split_key(u).0.to_string(),
                    Res::Font(u) => u.clone(),
                    Res::Script(n) => self.doc.attr(*n, "src").unwrap_or("").to_string(),
                    Res::Module(u, _) => u.clone(),
                    Res::Preload(n) => self.doc.attr(*n, "href").unwrap_or("").to_string(),
                }
            )),
            _ => None,
        };
        match res {
            Res::Script(n) => {
                let r = match result {
                    Ok(r) if r.ok() => Ok(r.text()),
                    Ok(r) => Err(format!("HTTP {} {}", r.status, r.status_text)),
                    Err(e) => Err(e.message),
                };
                self.script_src.insert(n, r);
            }
            Res::Module(..) => {} // see on_module
            Res::Sheet(i) => {
                let css = match result {
                    Ok(r) if r.ok() => Some(cs_net::charset::decode(
                        &r.body,
                        cs_net::charset::Encoding::Utf8,
                    )),
                    _ => None,
                };
                let mut shadow = false;
                if let Some(s) = self.sheets.get_mut(i) {
                    if let Some(n) = s.node.filter(|&n| !s.is_import && self.doc.is(n, "link")) {
                        self.link_events.push((n, css.is_some()));
                    }
                    s.css = css;
                    s.pending = false;
                    shadow = s.root.is_some();
                }
                self.scan_imports(i, fetcher);
                if shadow {
                    self.shadow_styles.dirty = true;
                } else {
                    self.sheets_dirty = true;
                    self.style_dirty = true;
                }
            }
            Res::Preload(n) => {
                let ok = result.is_ok_and(|r| r.ok());
                self.link_events.push((n, ok));
            }
            Res::Font(url) => match result {
                Ok(r) if r.ok() => {
                    let did = decoder.submit_font(r.body);
                    self.decodes.insert(did, url);
                    self.total += 1;
                }
                _ => self.font_done(&url, None, fetcher),
            },
            Res::Image(url) => match result {
                Ok(r) if r.ok() && !r.body.is_empty() && is_svg_image(&r) => {
                    // parsed and styled here (it is drawn at whatever size
                    // it is painted at, so it is not decoded to pixels)
                    let entry = match cs_paint::SvgImage::parse(&r.body) {
                        Some(svg) => Img::Loaded(Arc::new(Raster {
                            width: svg.width.round().max(1.0) as u32,
                            height: svg.height.round().max(1.0) as u32,
                            rgba: Vec::new(),
                            svg: Some(Arc::new(svg)),
                            id: Default::default(),
                        })),
                        None => {
                            warn = Some(format!("Cannot decode image (not SVG): {url}"));
                            Img::Failed
                        }
                    };
                    self.image_changed(&url);
                    self.images.insert(url, entry);
                }
                Ok(r) if r.ok() && !r.body.is_empty() => {
                    let did =
                        decoder.submit(r.body, FRAME_BUDGET.saturating_sub(self.anim_bytes()));
                    self.decodes.insert(did, url.clone());
                    self.images.insert(url, Img::Decoding);
                    self.total += 1;
                }
                _ => {
                    self.image_changed(&url);
                    self.images.insert(url, Img::Failed);
                }
            },
        }
        warn
    }

    /// Handle a finished request for a module file, like [`Page::on_fetch`].
    pub fn on_module(&mut self, (id, result): FetchResult) -> Option<String> {
        let Some(Res::Module(url, kind)) = self.reqs.remove(&id) else {
            return None;
        };
        self.done += 1;
        let res = Res::Module(url.clone(), kind.clone());
        let r = result.map_err(|e| e.message).and_then(|resp| {
            self.accepts(&res, &resp)?;
            let text = cors::module_response(&self.origin, &resp, &kind)?;
            if self.is_worker_script(&url) && resp.url.scheme.starts_with("http") {
                self.csp = Csp::from_headers(&resp.headers);
                self.origin.space = resp.space;
            }
            let moved = resp.redirected.then(|| resp.url.to_string());
            Ok((text, moved.unwrap_or_else(|| url.clone())))
        });
        let warn = r.as_ref().err();
        let warn = warn.map(|why| format!("Failed to load module script {url}: {why}"));
        self.module_src.push((url, kind, r));
        warn
    }

    /// Handle a decoded image or font; returns a console warning when
    /// decoding failed.
    pub fn on_decoded(
        &mut self,
        id: u64,
        result: crate::Decoded,
        fetcher: &Fetcher,
    ) -> Option<String> {
        let url = self.decodes.remove(&id)?;
        self.done += 1;
        let result = match result {
            crate::Decoded::Image(r) => r,
            crate::Decoded::Font(f) => {
                let warn = f
                    .is_none()
                    .then(|| format!("Failed to decode downloaded font: {url}"));
                self.font_done(&url, f, fetcher);
                return warn;
            }
        };
        let (entry, warn) = match result {
            Ok(d) if d.image.width > 0 && d.image.height > 0 => {
                if let Some(a) = d.anim {
                    let a = Arc::new(Animation::new(a));
                    // the budget is shared by the page's animations: one
                    // that does not fit stays on its first frame
                    if self.anim_bytes() + a.bytes <= FRAME_BUDGET {
                        self.anims.insert(url.clone(), Player::new(a));
                    }
                }
                let img = d.image;
                (
                    Img::Loaded(Arc::new(Raster {
                        width: img.width,
                        height: img.height,
                        rgba: img.data,
                        svg: None,
                        id: Default::default(),
                    })),
                    None,
                )
            }
            Ok(_) => (Img::Failed, Some(format!("Empty image: {url}"))),
            Err(e) => (
                Img::Failed,
                Some(format!("Cannot decode image ({e}): {url}")),
            ),
        };
        self.image_changed(&url);
        self.images.insert(url, entry);
        warn
    }

    /// Is the page laid out with every font it asked for?
    pub fn fonts_settled(&self) -> bool {
        let clean = !self.needs_style() && !self.needs_layout();
        self.rendered && clean && !self.fonts.loading()
    }

    /// Fetch the web fonts that the last layout lacked.
    pub fn load_fonts(&mut self, fetcher: &Fetcher) {
        let mut fonts = std::mem::take(&mut self.fonts);
        let ready = fonts.load_wanted(&mut |u| self.fetch_font(u, fetcher));
        self.fonts = fonts;
        self.style_dirty |= ready;
    }

    fn fetch_font(&mut self, url: &str, fetcher: &Fetcher) -> bool {
        let req = Url::parse(url).map_err(|e| e.to_string()).and_then(|u| {
            let u = self.upgraded(u, Use::Font);
            self.csp.allows(Use::Font, &self.origin, &u, false)?;
            cors::font_request(&self.origin, &u)
        });
        match req {
            Ok(r) => self.submit(fetcher, r, Res::Font(url.to_string())),
            Err(why) => {
                self.blocked.push(why);
                return false;
            }
        }
        true
    }

    fn font_done(&mut self, url: &str, font: Option<Arc<Font>>, fetcher: &Fetcher) {
        let mut fonts = std::mem::take(&mut self.fonts);
        fonts.file_done(url, font, &mut |u| self.fetch_font(u, fetcher));
        self.fonts = fonts;
        // sizes in `ex` depend on the font too
        self.style_dirty = true;
    }

    /// Bytes of animation frames held.
    pub fn anim_bytes(&self) -> usize {
        self.anims.values().map(Player::bytes).sum()
    }

    /// Move animations on to the frames due at `now`. Only images inside the
    /// viewport (CSS px, `vw` x `vh` at the scroll position) of an `active`
    /// tab play; the others are frozen. Returns whether a frame changed (the
    /// page then needs a repaint).
    pub fn anim_tick(&mut self, now: u64, active: bool, vw: f32, vh: f32) -> bool {
        if self.anims.is_empty() {
            return false;
        }
        let mut visible: HashSet<&str> = HashSet::new();
        if active {
            let (x0, y0) = (self.scroll_x, self.scroll_y);
            let nodes = &self.img_nodes;
            let anims = &self.anims;
            self.layout.walk(&mut |f| {
                let Some((u, _)) = f.node.and_then(|n| nodes.get(&n)) else {
                    return;
                };
                if anims.contains_key(u)
                    && f.rect.x < x0 + vw
                    && f.rect.x + f.rect.w > x0
                    && f.rect.y < y0 + vh
                    && f.rect.y + f.rect.h > y0
                {
                    visible.insert(u.as_str());
                }
            });
        }
        let mut changed = false;
        for (u, p) in self.anims.iter_mut() {
            if p.step(now, visible.contains(u.as_str())) {
                self.images.insert(u.clone(), Img::Loaded(p.frame()));
                changed = true;
            }
        }
        self.paint_dirty |= changed;
        changed
    }

    /// When (on the frame clock) an animation needs the next repaint. None
    /// for static images, hidden or off-screen ones and finished ones.
    pub fn anim_next_due(&self) -> Option<u64> {
        self.anims.values().filter_map(Player::next_due).min()
    }

    /// The sheets in cascade order. One with imports comes twice: before
    /// them with only its leading `@layer` statements (true), and after.
    fn sheet_order(&self) -> Vec<(usize, bool)> {
        fn visit(p: &Page, i: usize, out: &mut Vec<(usize, bool)>, seen: &mut HashSet<usize>) {
            if !seen.insert(i) {
                return;
            }
            if !p.sheets[i].imports.is_empty() {
                out.push((i, true));
            }
            for &j in &p.sheets[i].imports {
                visit(p, j, out, seen);
            }
            out.push((i, false));
        }
        // top-level sheets in document order
        let pos: HashMap<NodeId, usize> = self
            .doc
            .shadow_including_descendants(ROOT)
            .enumerate()
            .map(|(i, n)| (n, i))
            .collect();
        let mut top: Vec<(usize, usize)> = (0..self.sheets.len())
            .filter(|&i| !self.sheets[i].is_import && !self.sheets[i].disabled)
            .map(|i| {
                (
                    self.sheets[i]
                        .node
                        .and_then(|n| pos.get(&n).copied())
                        .unwrap_or(usize::MAX),
                    i,
                )
            })
            .collect();
        top.sort();
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for (_, i) in top {
            visit(self, i, &mut out, &mut seen);
        }
        out
    }

    fn rebuild_cascade(&mut self, order: &[(usize, bool)], media: &MediaContext) {
        self.cascade.clear_author_sheets();
        let mut hover = false;
        let mut font_rules = Vec::new();
        for &(i, leading_layers_only) in order {
            let s = &self.sheets[i];
            let Some(css) = &s.css else { continue };
            if s.root.is_some() || !media_matches(&s.media, media) {
                continue;
            }
            hover |= css.contains(":hover");
            let base = s.base.clone();
            if !leading_layers_only {
                webfont::collect(css, &base, media, &mut font_rules);
            }
            let source = SheetSource {
                layer: s.layer.clone(),
                scope_root: s.node.and_then(|n| self.doc.parent(n)),
                leading_layers_only,
            };
            self.cascade.add_sheet(
                css,
                &|u: &str| {
                    base.join(u)
                        .map(|x| x.to_string())
                        .unwrap_or_else(|_| u.to_string())
                },
                media,
                source,
            );
        }
        // `document.adoptedStyleSheets` come after the document's own
        for css in self.adopted(ROOT).to_vec() {
            hover |= css.contains(":hover");
            let base = self.base.clone();
            webfont::collect(&css, &base, media, &mut font_rules);
            let resolve = |u: &str| match base.join(u) {
                Ok(x) => x.to_string(),
                Err(_) => u.to_string(),
            };
            self.cascade
                .add_sheet(&css, &resolve, media, SheetSource::default());
        }
        self.has_hover_rules = hover;
        self.fonts.set_rules(font_rules);
    }

    /// Recompute styles; queues background images.
    pub fn restyle(&mut self, state: &ElementState, media: &MediaContext, fetcher: &Fetcher) {
        let start = Instant::now();
        let nodes = self.doc.nodes.len();
        let mut all = self.style_dirty || self.sheets_dirty;
        if self.sheets_dirty || self.shadow_styles.dirty {
            let order = self.sheet_order();
            if self.sheets_dirty {
                self.rebuild_cascade(&order, media);
                self.sheets_dirty = false;
            }
            self.sync_shadow_styles(&order, media);
        }
        self.styled_version = self.doc.version;
        if self.fonts.take_changed() {
            self.cascade.fonts_changed();
            self.layout_dirty = true;
            all = true;
        }
        let changes = self.doc.take_changes();
        self.style_dirty = false;
        self.dom_dirty = false;
        let styling = webfont::Styling::new(self.fonts.web());
        let updated = match self.styles.as_mut() {
            Some(s) if !all => self.cascade.update(&self.doc, media, state, s, &changes),
            _ => Err("asked for"),
        };
        let why = updated.as_ref().err().copied();
        if let Ok(u) = updated {
            drop(styling);
            timed(start, || format!("restyle of some of {nodes} nodes"));
            let boxes = !u.changed.is_empty();
            self.stale_after(&changes, u.changed, true);
            if boxes {
                self.want_backgrounds(fetcher);
            }
            return;
        }
        let styles = self.cascade.compute(&self.doc, media, state);
        drop(styling);
        timed(start, || {
            format!("restyle of all {nodes} nodes: {}", why.unwrap_or_default())
        });
        let old = self.styles.replace(styles);
        match (old, &self.styles) {
            (Some(old), Some(new)) if !self.layout_dirty => {
                self.stale_after(&changes, stale::differing(&old, new), false);
            }
            _ => self.layout_dirty = true,
        }
        self.want_backgrounds(fetcher);
    }

    /// The styles of `changed` are not what the layout was made with.
    fn stale_after(&mut self, changes: &Changes, mut changed: HashSet<NodeId>, known: bool) {
        let Some(styles) = &self.styles else { return };
        if stale::add_changes(&self.doc, styles, changes, known, &mut changed) {
            self.stale |= !changed.is_empty();
            self.changed.extend(changed);
        } else {
            self.layout_dirty = true;
        }
    }

    /// Lay out the element `n` again: its content is not what it was.
    pub(crate) fn lay_out_again(&mut self, n: NodeId) {
        self.stale = true;
        self.changed.insert(n);
    }

    /// Lay out again the elements that show the image `url`.
    fn image_changed(&mut self, url: &str) {
        let with = |(n, (u, _)): (&NodeId, &(String, f32))| (u == url).then_some(*n);
        self.changed.extend(self.img_nodes.iter().filter_map(with));
        self.stale = true;
    }

    /// Is the layout out of date?
    pub fn needs_layout(&self) -> bool {
        self.layout_dirty || self.stale
    }

    /// Fetch the background images of the styles.
    fn want_backgrounds(&mut self, fetcher: &Fetcher) {
        let Some(styles) = &self.styles else { return };
        let mut bgs: Vec<String> = Vec::new();
        for s in styles
            .styles
            .iter()
            .flatten()
            .chain(styles.before.values())
            .chain(styles.after.values())
        {
            if let BgImage::Url(u) = &s.background_image {
                if !self.bg_urls.contains_key(u.as_str()) {
                    bgs.push(u.clone());
                }
            }
        }
        for u in bgs {
            self.want_background(&u, fetcher);
        }
    }

    /// `fonts` are the system's (so in `paint`): the page adds its own.
    pub fn relayout(&mut self, fonts: &Arc<FontDb>, vw: f32, vh: f32) {
        let fonts = self.fonts.db(fonts);
        let Some(styles) = &self.styles else { return };
        let mut spaced = None;
        if let Some(w) = self.text_cell {
            crate::textruns::space_table_cells(spaced.insert(styles.clone()), w);
        }
        let styles = spaced.as_ref().unwrap_or(styles);
        let images = &self.images;
        let nodes = &self.img_nodes;
        let media = &self.media;
        let state = |n: NodeId| -> ImageState {
            if let Some((w, h)) = media.size(n) {
                return ImageState::Loaded(w as f32, h as f32);
            }
            match nodes.get(&n) {
                Some((u, d)) => match images.get(u) {
                    Some(Img::Loaded(r)) => {
                        ImageState::Loaded(r.width as f32 / d, r.height as f32 / d)
                    }
                    Some(Img::Failed) => ImageState::Broken,
                    _ => ImageState::Loading,
                },
                None => ImageState::Broken,
            }
        };
        let same_fonts = self
            .layout_fonts
            .as_ref()
            .is_some_and(|f| Arc::ptr_eq(f, &fonts));
        let old = match same_fonts && !self.layout_dirty {
            true => std::mem::replace(&mut self.layout, LayoutResult::empty()),
            false => LayoutResult::empty(),
        };
        let changed = std::mem::take(&mut self.changed);
        self.layout = cs_layout::relayout(old, &changed, &self.doc, styles, &fonts, &state, vw, vh);
        self.layout_fonts = Some(fonts);
        self.stale = false;
        self.layout.apply_scroll(&mut self.scroll_offsets);
        self.moves += 1;
        self.geometry_read = false;
        self.layout_dirty = false;
        self.paint_dirty = true;
        self.clamp_scroll(vw, vh);
    }

    /// [`Self::relayout`], and again while the sizes it gives to query
    /// containers change what `@container` rules apply.
    #[allow(clippy::too_many_arguments)]
    pub fn relayout_settled(
        &mut self,
        state: &ElementState,
        media: &MediaContext,
        fetcher: &Fetcher,
        fonts: &Arc<FontDb>,
        vw: f32,
        vh: f32,
    ) {
        let (start, part) = (
            Instant::now(),
            if self.layout_dirty { "all" } else { "some" },
        );
        self.relayout(fonts, vw, vh);
        timed(start, || format!("layout of {part}"));
        for _ in 0..MAX_CONTAINER_PASSES {
            let containers = match &self.styles {
                Some(s) if !s.containers.is_empty() => &s.containers,
                _ => return,
            };
            let mut left: HashSet<NodeId> = containers.iter().copied().collect();
            let mut sizes = HashMap::with_capacity(left.len());
            self.layout.walk(&mut |f| {
                if let Some(n) = f.node.filter(|n| left.remove(n)) {
                    let (b, p) = (f.border, f.padding);
                    let w = f.rect.w - b[1] - b[3] - p[1] - p[3];
                    let h = f.rect.h - b[0] - b[2] - p[0] - p[2];
                    sizes.insert(n, (w.max(0.0), h.max(0.0)));
                }
            });
            if !self.cascade.set_container_sizes(sizes) {
                return;
            }
            self.style_dirty = true;
            self.restyle(state, media, fetcher);
            self.relayout(fonts, vw, vh);
        }
    }

    /// Scroll the scroll container `n` to (x, y) (each clamped; a non-finite
    /// coordinate keeps its value). Returns whether it moved; a move is
    /// queued for a `scroll` event at the element.
    pub fn scroll_element(&mut self, n: NodeId, x: f64, y: f64) -> bool {
        let Some(info) = self.layout.scroll_info(n) else {
            return false;
        };
        let pick = |v: f64, old: f32, max: f32| {
            if v.is_finite() {
                (v as f32).clamp(0.0, max)
            } else {
                old
            }
        };
        let to = (
            pick(x, info.offset.0, info.max.0),
            pick(y, info.offset.1, info.max.1),
        );
        if to == info.offset {
            return false;
        }
        self.scroll_offsets.insert(n, to);
        self.layout.apply_scroll(&mut self.scroll_offsets);
        self.moves += 1;
        self.geometry_read = false;
        self.paint_dirty = true;
        if !self.scrolled_elements.contains(&n) && self.scrolled_elements.len() < 1024 {
            self.scrolled_elements.push(n);
        }
        true
    }

    /// The fragments by element, and the layout they are in.
    pub fn geometry(&mut self) -> (&Geometry, &LayoutResult) {
        if !std::mem::replace(&mut self.geometry_read, true) {
            self.geometry.read(&self.layout);
        }
        (&self.geometry, &self.layout)
    }

    pub fn max_scroll(&self, vw: f32, vh: f32) -> (f32, f32) {
        (
            (self.layout.width - vw).max(0.0),
            (self.layout.height - vh).max(0.0),
        )
    }

    pub fn clamp_scroll(&mut self, vw: f32, vh: f32) {
        let (mx, my) = self.max_scroll(vw, vh);
        self.scroll_x = self.scroll_x.clamp(0.0, mx);
        self.scroll_y = self.scroll_y.clamp(0.0, my);
        self.layout.set_page_scroll(self.scroll_x, self.scroll_y);
    }

    /// Paint what is in view into `frame`, which shows `painted`; in text
    /// mode (`text`) without its text, which is returned. Returns also where
    /// the frame changed.
    pub fn paint(
        &mut self,
        frame: &mut Frame,
        painted: &mut Option<Painted>,
        fonts: &Arc<FontDb>,
        scale: f32,
        look: &Look,
        text: Option<TextCells>,
    ) -> (Vec<TextRun>, Vec<IRect>) {
        self.fonts.db(fonts);
        let (mut runs, mut changed) = (Vec::new(), vec![frame.bounds()]);
        let scroll = (self.scroll_x, self.scroll_y);
        let (mut last, still) = match painted.take() {
            Some(p) => (p.trace, p.scroll == scroll),
            None => (None, true),
        };
        self.show(fonts, scale, look, &mut |layout, o| match text {
            Some(cells) => runs = cs_paint::paint_text_mode(layout, frame, o, cells),
            None if still => changed = cs_paint::repaint(layout, frame, o, &mut last),
            // everything moved
            None => {
                last = None;
                cs_paint::paint(layout, frame, o);
            }
        });
        let trace = last.filter(|_| text.is_none());
        *painted = Some(Painted { trace, scroll });
        self.paint_dirty = false;
        (runs, changed)
    }

    /// The start and the end of what is selected in the document.
    pub fn selected_points(&self) -> Option<(Point, Point)> {
        let r = &self.doc.selection.as_ref()?.range;
        let (a, b) = (r.start.get(), r.end.get());
        self.doc.is_connected(a.node).then_some((a, b))
    }

    /// Call `draw` with what it takes to paint the page.
    pub fn show(
        &self,
        fonts: &Arc<FontDb>,
        scale: f32,
        look: &Look,
        draw: &mut dyn FnMut(&LayoutResult, &PaintOptions),
    ) {
        let own = self.fonts.current(fonts);
        let img = |n: NodeId| -> Option<Arc<Raster>> {
            if let Some(e) = self.media.get(n) {
                let poster = self.poster(n).filter(|_| e.shows_poster());
                return poster.or_else(|| e.raster());
            }
            let Some((u, _)) = self.img_nodes.get(&n) else {
                return self.canvases.raster(n);
            };
            match self.images.get(u)? {
                Img::Loaded(r) => Some(r.clone()),
                _ => None,
            }
        };
        let bg = |u: &str| -> Option<Arc<Raster>> {
            let key = self.bg_urls.get(u).map(String::as_str).unwrap_or(u);
            match self.images.get(key)? {
                Img::Loaded(r) => Some(r.clone()),
                _ => None,
            }
        };
        let sel = self.selected_points();
        let places = sel.and_then(|_| Places::new(self));
        let (mut selected, mut caret) = (None, None);
        if let (Some((a, b)), Some(p)) = (sel, &places) {
            if a != b {
                selected = Some(p.shown(a, b));
            } else if look.caret {
                let cs = self.styles.as_ref().and_then(|s| s.get(p.block(a.node)));
                caret = p.caret_at(a).zip(cs.map(|c| c.color));
            }
        }
        let o = PaintOptions {
            frames: Some(look.frames),
            media: &|n| self.media_controls(n),
            fonts: &own,
            scale,
            scroll_x: self.scroll_x,
            scroll_y: self.scroll_y,
            images: &img,
            backgrounds: &bg,
            focus: look.focus,
            marks: cs_paint::Marks {
                selected: selected.as_ref(),
                caret,
                fields: Some(&self.fields.marks),
            },
            highlights: &look.highlights,
            current_highlight: look.current,
        };
        draw(&self.layout, &o);
    }

    /// The element a URL fragment points at.
    pub fn anchor(&self, frag: &str) -> Option<NodeId> {
        let frag = cs_net::url::percent_decode_str(frag);
        if frag.is_empty() {
            return None;
        }
        self.doc.get_element_by_id(&frag).or_else(|| {
            self.doc
                .descendants(ROOT)
                .find(|&n| self.doc.is(n, "a") && self.doc.attr(n, "name") == Some(frag.as_str()))
        })
    }

    /// Document rect of an element (union of its fragments).
    pub fn element_rect(&self, n: NodeId) -> Option<Rect> {
        let mut r: Option<Rect> = None;
        self.layout.walk(&mut |f| {
            if f.node == Some(n) {
                r = Some(match r {
                    Some(a) => a.union(&f.rect),
                    None => f.rect,
                });
            }
        });
        if r.is_none() {
            // an empty anchor: use the first descendant or following box
            for d in self.doc.flat_descendants(n).skip(1) {
                if let Some(x) = self.element_rect_shallow(d) {
                    return Some(x);
                }
            }
        }
        r
    }

    fn element_rect_shallow(&self, n: NodeId) -> Option<Rect> {
        let mut r: Option<Rect> = None;
        self.layout.walk(&mut |f| {
            if r.is_none() && f.node == Some(n) {
                r = Some(f.rect);
            }
        });
        r
    }
}

/// With `CELLSURF_TIMING` set, say how long `what` took since `start`.
pub(crate) fn timed(start: Instant, what: impl FnOnce() -> String) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("CELLSURF_TIMING").is_some()) {
        eprintln!("[native] {} {:?}", what(), start.elapsed());
    }
}

#[cfg(test)]
mod picture_tests {
    use super::*;

    fn first_img(doc: &Document) -> NodeId {
        let mut stack = vec![doc.root()];
        while let Some(n) = stack.pop() {
            if doc.is(n, "img") {
                return n;
            }
            stack.extend(doc.children(n));
        }
        panic!("no img");
    }

    fn pick(html: &str, dpr: f32) -> Option<(String, f32)> {
        let doc = cs_html::parse_document(html, false);
        pick_src(&doc, first_img(&doc), dpr)
    }

    #[test]
    fn picture_sources_by_type_then_img() {
        let html = r#"<picture><source type="image/avif" srcset="a.avif">
            <source type="image/webp" srcset="a.webp 1x, a2.webp 2x">
            <img src="a.jpg"></picture>"#;
        assert_eq!(pick(html, 1.0), Some(("a.webp".into(), 1.0)));
        assert_eq!(pick(html, 2.0), Some(("a2.webp".into(), 2.0)));
        // nothing decodable: the img
        let html =
            r#"<picture><source type="image/avif" srcset="a.avif"><img src="a.jpg"></picture>"#;
        assert_eq!(pick(html, 1.0), Some(("a.jpg".into(), 1.0)));
        // media conditions are not evaluated before layout: skipped
        let html = r#"<picture><source media="(min-width: 900px)" srcset="big.webp">
            <source srcset="small.png"><img src="a.jpg"></picture>"#;
        assert_eq!(pick(html, 1.0), Some(("small.png".into(), 1.0)));
        // width descriptors: the narrowest at least 640 px wide at the dpr
        let html = r#"<picture><source type="image/webp"
            srcset="s.webp 320w, m.webp 800w, l.webp 1600w"><img src="a.jpg"></picture>"#;
        assert_eq!(pick(html, 1.0), Some(("m.webp".into(), 1.0)));
        assert_eq!(pick(html, 2.0), Some(("l.webp".into(), 1.0)));
        // an img outside a picture is unchanged
        assert_eq!(
            pick(r#"<img src="x.png">"#, 1.0),
            Some(("x.png".into(), 1.0))
        );
    }
}
