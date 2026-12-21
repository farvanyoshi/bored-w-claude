//! The cascade: collect matching declarations from the UA stylesheet,
//! HTML presentational hints, author stylesheets and `style` attributes,
//! order them by origin / importance / specificity / source order, resolve
//! custom properties and `var()`, and compute every element's style.

use std::collections::HashMap;
use std::sync::Arc;

use cs_dom::{Document, NodeData, NodeId};

use crate::media::{self, MediaContext};
use crate::parser::{parse_inline_style, parse_stylesheet, split_commas, Cv, Declaration, Rule};
use crate::selector::{matches, parse_selector_list, ElementState, PseudoElement, Selector};
use crate::style::{ComputedStyle, Display};
use crate::tokenizer::Token;
use crate::values::{parse_legacy_color, x_height_ratio, UnitCtx, DEFAULT_X_HEIGHT};

pub const UA_CSS: &str = include_str!("ua.css");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    UserAgent,
    Author,
}

struct Sheet {
    rules: Vec<Rule>,
    origin: Origin,
}

struct CompiledRule {
    selector: Selector,
    decls: Arc<Vec<Declaration>>,
    origin: Origin,
    order: u32,
}

#[derive(Default)]
struct Compiled {
    rules: Vec<CompiledRule>,
    by_id: HashMap<String, Vec<u32>>,
    by_class: HashMap<String, Vec<u32>>,
    by_tag: HashMap<String, Vec<u32>>,
    universal: Vec<u32>,
}

/// Styles for a document.
/// Elements nested deeper than this are not rendered (see [`Cascade::compute`]).
pub const MAX_RENDER_DEPTH: usize = 512;

#[derive(Default)]
pub struct StyleMap {
    /// Indexed by `NodeId::index()`; None for non-elements and elements
    /// inside `display: none` subtrees.
    pub styles: Vec<Option<Arc<ComputedStyle>>>,
    pub before: HashMap<NodeId, Arc<ComputedStyle>>,
    pub after: HashMap<NodeId, Arc<ComputedStyle>>,
    /// Styles of SVG elements inside a `display: none` SVG element (a
    /// sprite sheet such as `<svg style="display:none"><symbol>`): never
    /// rendered where they are, but `<use>` and paint servers (gradients,
    /// clip paths) refer to them. [`Self::get`] does not see these.
    pub svg_hidden: HashMap<NodeId, Arc<ComputedStyle>>,
}

impl StyleMap {
    pub fn get(&self, id: NodeId) -> Option<&Arc<ComputedStyle>> {
        self.styles.get(id.index()).and_then(|s| s.as_ref())
    }

    /// The style of an SVG element, also when it sits in a `display: none`
    /// SVG subtree (see [`Self::svg_hidden`]).
    pub fn get_svg(&self, id: NodeId) -> Option<&Arc<ComputedStyle>> {
        self.get(id).or_else(|| self.svg_hidden.get(&id))
    }
}

/// SVG elements styled inside `display: none` SVG subtrees, at most, per
/// document.
pub const MAX_SVG_HIDDEN: usize = 50_000;

pub struct Cascade {
    sheets: Vec<Sheet>,
    compiled: Option<(MediaContext, Compiled)>,
    inline_cache: HashMap<String, Arc<Vec<Declaration>>>,
}

impl Default for Cascade {
    fn default() -> Self {
        Self::new()
    }
}

/// Rewrite relative `url()`s using `resolve` (stylesheet base URL).
fn resolve_urls(cvs: &mut [Cv], resolve: &dyn Fn(&str) -> String) {
    for cv in cvs.iter_mut() {
        match cv {
            Cv::Tok(Token::Url(u)) => *u = resolve(u),
            Cv::Func(f, args) if f == "url" => {
                for a in args.iter_mut() {
                    if let Cv::Tok(Token::Str(s)) = a {
                        *s = resolve(s);
                    }
                }
            }
            Cv::Func(f, args) if f == "image-set" || f == "-webkit-image-set" => {
                for a in args.iter_mut() {
                    if let Cv::Tok(Token::Str(s)) = a {
                        *s = resolve(s);
                    }
                }
                resolve_urls(args, resolve);
            }
            Cv::Func(_, args) | Cv::Block(_, args) => resolve_urls(args, resolve),
            _ => {}
        }
    }
}

fn resolve_rule_urls(rules: &mut [Rule], resolve: &dyn Fn(&str) -> String) {
    for r in rules.iter_mut() {
        match r {
            Rule::Style { decls, .. } => {
                for d in decls.iter_mut() {
                    resolve_urls(&mut d.value, resolve);
                }
            }
            Rule::Media { rules, .. } | Rule::Supports { rules, .. } | Rule::Group { rules } => {
                resolve_rule_urls(rules, resolve)
            }
            Rule::Import { url, .. } => *url = resolve(url),
            Rule::Other => {}
        }
    }
}

/// Would `value` be accepted for property `name`? For `CSS.supports()` and
/// `el.style`, which ignores an invalid value. A value with `var()` is
/// accepted (it is checked when it is used), so the caller must check that
/// `name` is a property at all (dom.js does, with its property list).
pub fn supports_declaration(name: &str, value: &str) -> bool {
    let cvs = crate::parser::parse_component_values(value);
    has_var(&cvs) || accepts(&name.to_ascii_lowercase(), &cvs)
}

/// Would this declaration be accepted? (for `@supports`)
fn accepts(name: &str, value: &[Cv]) -> bool {
    if name.starts_with("--") {
        return true;
    }
    let mut s = ComputedStyle::default();
    let p = ComputedStyle::default();
    let u = UnitCtx {
        font_size: 16.0,
        root_font_size: 16.0,
        vw: 1000.0,
        vh: 800.0,
        x_height: DEFAULT_X_HEIGHT,
    };
    // properties we parse but treat as no-ops are still "supported"
    matches!(
        name,
        "transform"
            | "transition"
            | "animation"
            | "box-shadow"
            | "filter"
            | "backdrop-filter"
            | "outline"
            | "will-change"
            | "contain"
    ) || s.apply(name, value, &p, &u)
}

fn substitute(value: &[Cv], custom: &HashMap<String, Vec<Cv>>, depth: u32) -> Option<Vec<Cv>> {
    if depth > 16 {
        return None;
    }
    let mut out = Vec::with_capacity(value.len());
    for cv in value {
        match cv {
            Cv::Func(f, args) if f == "var" => {
                let parts = split_commas(args);
                let name = parts.first()?.iter().find_map(|c| c.ident())?.to_string();
                match custom.get(&name) {
                    Some(v) => out.extend(substitute(v, custom, depth + 1)?),
                    None => {
                        if parts.len() < 2 {
                            return None;
                        }
                        // fallback = everything after the first comma
                        let comma = args
                            .iter()
                            .position(|c| matches!(c, Cv::Tok(Token::Comma)))?;
                        out.extend(substitute(&args[comma + 1..], custom, depth + 1)?);
                    }
                }
            }
            Cv::Func(f, args) => out.push(Cv::Func(f.clone(), substitute(args, custom, depth)?)),
            Cv::Block(c, args) => out.push(Cv::Block(*c, substitute(args, custom, depth)?)),
            other => out.push(other.clone()),
        }
    }
    Some(out)
}

fn has_var(v: &[Cv]) -> bool {
    v.iter().any(|c| match c {
        Cv::Func(f, args) => f == "var" || has_var(args),
        Cv::Block(_, args) => has_var(args),
        _ => false,
    })
}

/// The SVG presentation attributes that are CSS properties here.
const SVG_PRESENTATION: &[&str] = &[
    "fill",
    "fill-opacity",
    "fill-rule",
    "stroke",
    "stroke-width",
    "stroke-opacity",
    "stroke-linejoin",
    "stroke-linecap",
    "stroke-miterlimit",
    "stroke-dasharray",
    "stroke-dashoffset",
    "opacity",
    "overflow",
    "color",
    "visibility",
    "display",
    "stop-color",
    "stop-opacity",
    "clip-path",
    "clip-rule",
    "text-anchor",
    "mask",
    "mask-type",
    "marker-start",
    "marker-mid",
    "marker-end",
    "font-family",
    "font-size",
    "font-weight",
    "font-style",
    "letter-spacing",
    "word-spacing",
];

/// HTML presentational attributes mapped to CSS (WHATWG rendering §15).
fn presentational_hints(doc: &Document, el: NodeId) -> String {
    let Some(e) = doc.element(el) else {
        return String::new();
    };
    let mut css = String::new();
    let a = |n: &str| e.attr(n);
    let len = |v: &str| -> Option<String> {
        let v = v.trim();
        let num: String = v
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        if num.is_empty() {
            return None;
        }
        Some(if v[num.len()..].starts_with('%') {
            format!("{num}%")
        } else {
            format!("{num}px")
        })
    };
    let tag = e.name.as_str();
    if e.ns == cs_dom::Namespace::Svg {
        // SVG presentation attributes are declarations of zero specificity.
        // The value is page text going into a style rule: one that could
        // end the declaration or start another is dropped.
        for name in SVG_PRESENTATION {
            if let Some(v) = a(name) {
                if !v.contains([';', '{', '}', '!', '\\', '/']) {
                    // a presentation attribute's length may be a bare
                    // number of user units (px)
                    let bare = matches!(*name, "font-size" | "letter-spacing" | "word-spacing")
                        && v.trim().parse::<f64>().is_ok_and(|n| n.is_finite());
                    let unit = if bare { "px" } else { "" };
                    css.push_str(&format!("{name}: {}{unit};", v.trim()));
                }
            }
        }
    }
    if e.ns == cs_dom::Namespace::MathMl && tag == "mi" {
        // MathML Core: a single-character <mi> is italic (math-auto)
        let t = doc.text_content(el);
        let mut it = t.trim().chars();
        if let (Some(c), None) = (it.next(), it.next()) {
            if crate::style::math_italic(c).is_some() {
                css.push_str("font-style: italic;");
            }
        }
    }
    if let Some(c) = a("bgcolor").and_then(parse_legacy_color) {
        if matches!(
            tag,
            "body" | "table" | "td" | "th" | "tr" | "tbody" | "thead" | "tfoot" | "marquee"
        ) {
            css.push_str(&format!("background-color: rgb({},{},{});", c.r, c.g, c.b));
        }
    }
    if tag == "body" {
        if let Some(c) = a("text").and_then(parse_legacy_color) {
            css.push_str(&format!("color: rgb({},{},{});", c.r, c.g, c.b));
        }
        if let Some(b) = a("background") {
            css.push_str(&format!(
                "background-image: url(\"{}\");",
                b.replace('"', "%22")
            ));
        }
        for (attr, prop) in [
            ("marginwidth", "margin-left"),
            ("leftmargin", "margin-left"),
            ("topmargin", "margin-top"),
            ("marginheight", "margin-top"),
        ] {
            if let Some(v) = a(attr).and_then(len) {
                css.push_str(&format!("{prop}: {v};"));
            }
        }
    }
    if matches!(
        tag,
        "table"
            | "td"
            | "th"
            | "col"
            | "img"
            | "iframe"
            | "embed"
            | "object"
            | "video"
            | "canvas"
            | "hr"
            | "pre"
            | "image"
    ) {
        if let Some(w) = a("width").and_then(len) {
            css.push_str(&format!("width: {w};"));
        }
    }
    if matches!(
        tag,
        "table"
            | "td"
            | "th"
            | "tr"
            | "img"
            | "iframe"
            | "embed"
            | "object"
            | "video"
            | "canvas"
            | "image"
    ) {
        if let Some(h) = a("height").and_then(len) {
            css.push_str(&format!("height: {h};"));
        }
    }
    if matches!(tag, "td" | "th") && a("nowrap").is_some() {
        css.push_str("white-space: nowrap;");
    }
    if let Some(v) = a("valign") {
        if matches!(
            tag,
            "td" | "th" | "tr" | "tbody" | "thead" | "tfoot" | "col"
        ) {
            css.push_str(&format!("vertical-align: {};", v.to_ascii_lowercase()));
        }
    }
    if let Some(al) = a("align").map(|s| s.to_ascii_lowercase()) {
        match tag {
            "div" | "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "td" | "th" | "tr"
            | "tbody" | "thead" | "tfoot" | "caption" | "legend" => {
                let v = match al.as_str() {
                    "center" | "middle" => "-webkit-center",
                    "left" => "-webkit-left",
                    "right" => "-webkit-right",
                    "justify" => "justify",
                    _ => "",
                };
                if !v.is_empty() {
                    css.push_str(&format!("text-align: {v};"));
                }
            }
            "table" => match al.as_str() {
                "center" => css.push_str("margin-left: auto; margin-right: auto;"),
                "left" => css.push_str("float: left;"),
                "right" => css.push_str("float: right;"),
                _ => {}
            },
            "img" | "iframe" | "embed" | "object" | "input" => match al.as_str() {
                "left" => css.push_str("float: left;"),
                "right" => css.push_str("float: right;"),
                "middle" | "center" | "absmiddle" => css.push_str("vertical-align: middle;"),
                "top" => css.push_str("vertical-align: top;"),
                "bottom" | "baseline" => css.push_str("vertical-align: baseline;"),
                _ => {}
            },
            "hr" => match al.as_str() {
                "left" => css.push_str("margin-left: 0; margin-right: auto;"),
                "right" => css.push_str("margin-left: auto; margin-right: 0;"),
                _ => {}
            },
            _ => {}
        }
    }
    if tag == "img" || tag == "object" {
        if let Some(b) = a("border").and_then(len) {
            css.push_str(&format!("border-width: {b}; border-style: solid;"));
        }
        if let Some(h) = a("hspace").and_then(len) {
            css.push_str(&format!("margin-left: {h}; margin-right: {h};"));
        }
        if let Some(v) = a("vspace").and_then(len) {
            css.push_str(&format!("margin-top: {v}; margin-bottom: {v};"));
        }
    }
    if tag == "table" {
        if let Some(b) = a("border") {
            let w = if b.trim().is_empty() {
                "1px".to_string()
            } else {
                len(b).unwrap_or("1px".into())
            };
            if w != "0px" {
                css.push_str(&format!("border: {w} outset gray;"));
            }
        }
        if let Some(s) = a("cellspacing").and_then(len) {
            css.push_str(&format!("border-spacing: {s};"));
        }
    }
    if matches!(tag, "td" | "th") {
        // cellpadding / border inherited from the table
        if let Some(table) = doc.ancestors(el).find(|&n| doc.is(n, "table")) {
            if let Some(p) = doc.attr(table, "cellpadding").and_then(len) {
                css.push_str(&format!("padding: {p};"));
            }
            if let Some(b) = doc.attr(table, "border") {
                if b.trim().is_empty() || len(b).map(|w| w != "0px").unwrap_or(false) {
                    css.push_str("border: 1px inset gray;");
                }
            }
        }
    }
    if tag == "font" {
        if let Some(c) = a("color").and_then(parse_legacy_color) {
            css.push_str(&format!("color: rgb({},{},{});", c.r, c.g, c.b));
        }
        if let Some(f) = a("face") {
            css.push_str(&format!(
                "font-family: {};",
                f.split(',')
                    .map(|x| format!("\"{}\"", x.trim().replace('"', "")))
                    .collect::<Vec<_>>()
                    .join(",")
            ));
        }
        if let Some(s) = a("size") {
            let s = s.trim();
            let n: i32 = if let Some(r) = s.strip_prefix('+') {
                3 + r.parse::<i32>().unwrap_or(0)
            } else if let Some(r) = s.strip_prefix('-') {
                3 - r.parse::<i32>().unwrap_or(0)
            } else {
                s.parse().unwrap_or(3)
            };
            let kw = match n.clamp(1, 7) {
                1 => "x-small",
                2 => "small",
                3 => "medium",
                4 => "large",
                5 => "x-large",
                6 => "xx-large",
                _ => "xxx-large",
            };
            css.push_str(&format!("font-size: {kw};"));
        }
    }
    if tag == "hr" {
        if let Some(c) = a("color").and_then(parse_legacy_color) {
            css.push_str(&format!(
                "border-color: rgb({0},{1},{2}); background-color: rgb({0},{1},{2});",
                c.r, c.g, c.b
            ));
        }
        if a("noshade").is_some() {
            css.push_str("border-style: solid; background-color: gray;");
        }
        if let Some(sz) = a("size").and_then(|s| s.trim().parse::<f32>().ok()) {
            css.push_str(&format!("height: {}px;", (sz - 2.0).max(0.0)));
        }
    }
    if matches!(tag, "ol" | "ul" | "li") {
        if let Some(t) = a("type") {
            let v = match t {
                "1" => "decimal",
                "a" => "lower-alpha",
                "A" => "upper-alpha",
                "i" => "lower-roman",
                "I" => "upper-roman",
                "disc" | "circle" | "square" => t,
                _ => "",
            };
            if !v.is_empty() {
                css.push_str(&format!("list-style-type: {v};"));
            }
        }
    }
    // input size and textarea cols/rows are intrinsic sizes (cs-layout)
    if a("hidden").is_some() {
        css.push_str("display: none;");
    }
    css
}

impl Cascade {
    pub fn new() -> Cascade {
        Cascade {
            sheets: vec![Sheet {
                rules: parse_stylesheet(UA_CSS),
                origin: Origin::UserAgent,
            }],
            compiled: None,
            inline_cache: HashMap::new(),
        }
    }

    /// Add an author stylesheet. Relative URLs are resolved with
    /// `resolve`. Returns the absolute URLs of `@import`ed sheets whose
    /// media query matches (the caller fetches and adds them).
    pub fn add_author_sheet(
        &mut self,
        css: &str,
        resolve: &dyn Fn(&str) -> String,
        ctx: &MediaContext,
    ) -> Vec<String> {
        let mut rules = parse_stylesheet(css);
        resolve_rule_urls(&mut rules, resolve);
        let imports = rules
            .iter()
            .filter_map(|r| match r {
                Rule::Import { url, media } if media::evaluate(media, ctx) => Some(url.clone()),
                _ => None,
            })
            .collect();
        self.sheets.push(Sheet {
            rules,
            origin: Origin::Author,
        });
        self.compiled = None;
        imports
    }

    pub fn clear_author_sheets(&mut self) {
        self.sheets.retain(|s| s.origin == Origin::UserAgent);
        self.compiled = None;
        self.inline_cache.clear();
    }

    pub fn author_sheet_count(&self) -> usize {
        self.sheets
            .iter()
            .filter(|s| s.origin == Origin::Author)
            .count()
    }

    fn compile(&mut self, ctx: &MediaContext) {
        if matches!(&self.compiled, Some((c, _)) if c == ctx) {
            return;
        }
        let mut c = Compiled::default();
        let mut order = 0u32;
        fn walk(
            rules: &[Rule],
            origin: Origin,
            ctx: &MediaContext,
            c: &mut Compiled,
            order: &mut u32,
        ) {
            for r in rules {
                match r {
                    Rule::Style { prelude, decls } => {
                        let Some(sels) = parse_selector_list(prelude) else {
                            continue;
                        };
                        if decls.is_empty() {
                            continue;
                        }
                        let decls = Arc::new(decls.clone());
                        for s in sels {
                            let idx = c.rules.len() as u32;
                            let key = s.key();
                            if let Some(id) = &key.id {
                                c.by_id.entry(id.clone()).or_default().push(idx);
                            } else if let Some(cl) = key.classes.first() {
                                c.by_class.entry(cl.clone()).or_default().push(idx);
                            } else if let Some(t) = &key.tag {
                                c.by_tag.entry(t.clone()).or_default().push(idx);
                            } else {
                                c.universal.push(idx);
                            }
                            c.rules.push(CompiledRule {
                                selector: s,
                                decls: decls.clone(),
                                origin,
                                order: *order,
                            });
                            *order += 1;
                        }
                    }
                    Rule::Media { query, rules } => {
                        if media::evaluate(query, ctx) {
                            walk(rules, origin, ctx, c, order);
                        }
                    }
                    Rule::Supports { condition, rules } => {
                        if media::supports(condition, &accepts) {
                            walk(rules, origin, ctx, c, order);
                        }
                    }
                    Rule::Group { rules } => walk(rules, origin, ctx, c, order),
                    _ => {}
                }
            }
        }
        for s in &self.sheets {
            walk(&s.rules, s.origin, ctx, &mut c, &mut order);
        }
        self.compiled = Some((*ctx, c));
    }

    /// Compute styles for every element of `doc`.
    pub fn compute(
        &mut self,
        doc: &Document,
        ctx: &MediaContext,
        state: &ElementState,
    ) -> StyleMap {
        self.compile(ctx);
        crate::selector::reset_has_budget();
        let mut map = StyleMap {
            styles: vec![None; doc.nodes.len()],
            ..Default::default()
        };
        let Some(root) = doc.document_element() else {
            return map;
        };
        let initial = ComputedStyle::default();
        // pre-order traversal with an explicit stack of (node, parent style,
        // depth); elements nested deeper than MAX_RENDER_DEPTH get no style,
        // so layout and paint (which recurse) stay bounded
        // the last field: the element is inside a display:none SVG
        // element (its style goes to `svg_hidden`)
        let mut stack: Vec<(NodeId, Arc<ComputedStyle>, usize, bool)> =
            vec![(root, Arc::new(initial), 1, false)];
        let mut root_font = 16.0;
        while let Some((el, parent, depth, hidden)) = stack.pop() {
            let is_svg = doc
                .element(el)
                .is_some_and(|e| e.ns == cs_dom::Namespace::Svg);
            if hidden && (!is_svg || map.svg_hidden.len() >= MAX_SVG_HIDDEN) {
                continue;
            }
            crate::stats::element_styled();
            let (style, before, after) =
                self.compute_element(doc, el, &parent, root_font, ctx, state);
            if el == root {
                root_font = style.font_size;
            }
            let style = Arc::new(style);
            if hidden {
                map.svg_hidden.insert(el, style.clone());
            } else {
                if let Some(b) = before {
                    map.before.insert(el, Arc::new(b));
                }
                if let Some(a) = after {
                    map.after.insert(el, Arc::new(a));
                }
                map.styles[el.index()] = Some(style.clone());
            }
            if depth >= MAX_RENDER_DEPTH {
                continue;
            }
            let hide = hidden || style.display == Display::None;
            if hide && !is_svg {
                continue;
            }
            let kids: Vec<NodeId> = doc.element_children(el).collect();
            for k in kids.into_iter().rev() {
                stack.push((k, style.clone(), depth + 1, hide));
            }
        }
        map
    }

    fn inline_decls(&mut self, s: &str) -> Arc<Vec<Declaration>> {
        if let Some(d) = self.inline_cache.get(s) {
            return d.clone();
        }
        let d = Arc::new(parse_inline_style(s));
        if self.inline_cache.len() > 4096 {
            self.inline_cache.clear();
        }
        self.inline_cache.insert(s.to_string(), d.clone());
        d
    }

    #[allow(clippy::type_complexity)]
    fn compute_element(
        &mut self,
        doc: &Document,
        el: NodeId,
        parent: &ComputedStyle,
        root_font: f32,
        ctx: &MediaContext,
        state: &ElementState,
    ) -> (ComputedStyle, Option<ComputedStyle>, Option<ComputedStyle>) {
        let Some(e) = doc.element(el) else {
            return (ComputedStyle::inherit_from(parent), None, None);
        };
        let compiled = &self.compiled.as_ref().unwrap().1;
        // candidate rules
        let mut cands: Vec<u32> = compiled.universal.clone();
        if let Some(v) = compiled.by_tag.get(&e.name) {
            cands.extend_from_slice(v);
        }
        if let Some(id) = e.id() {
            if let Some(v) = compiled.by_id.get(id) {
                cands.extend_from_slice(v);
            }
        }
        for c in &e.classes {
            if let Some(v) = compiled.by_class.get(c) {
                cands.extend_from_slice(v);
            }
        }
        cands.sort_unstable();
        cands.dedup();
        crate::stats::add_selectors_tried(cands.len());
        // (rank, specificity, order, decls, pseudo)
        type M = (
            u8,
            (u32, u32, u32),
            u32,
            Arc<Vec<Declaration>>,
            Option<PseudoElement>,
        );
        let mut matched: Vec<M> = Vec::new();
        for &i in &cands {
            let r = &compiled.rules[i as usize];
            if matches(&r.selector, doc, el, state) {
                let normal_rank = if r.origin == Origin::UserAgent { 0 } else { 2 };
                matched.push((
                    normal_rank,
                    r.selector.specificity,
                    r.order,
                    r.decls.clone(),
                    r.selector.pseudo_element,
                ));
            }
        }
        let hints = presentational_hints(doc, el);
        if !hints.is_empty() {
            matched.push((1, (0, 0, 0), 0, Arc::new(parse_inline_style(&hints)), None));
        }
        if let Some(s) = e.attr("style") {
            let d = self.inline_decls(s);
            matched.push((3, (0, 0, 0), u32::MAX, d, None));
        }
        // expand to individual declarations with importance ranks
        let mut decls: Vec<(
            u8,
            (u32, u32, u32),
            u32,
            usize,
            &Declaration,
            Option<PseudoElement>,
        )> = Vec::new();
        for (mi, m) in matched.iter().enumerate() {
            for d in m.3.iter() {
                let rank = if d.important {
                    match m.0 {
                        0 => 6, // UA !important beats everything
                        3 => 5, // inline !important
                        _ => 4,
                    }
                } else {
                    m.0
                };
                decls.push((rank, m.1, m.2, mi, d, m.4));
            }
        }
        decls.sort_by(|a, b| (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)));

        let mut style = ComputedStyle::inherit_from(parent);
        self.apply_decls(
            &mut style,
            parent,
            decls.iter().filter(|d| d.5.is_none()).map(|d| d.4),
            root_font,
            ctx,
        );
        // generated content
        let pseudo = |which: PseudoElement,
                      base: &ComputedStyle,
                      this: &mut Self|
         -> Option<ComputedStyle> {
            if !decls.iter().any(|d| d.5 == Some(which)) {
                return None;
            }
            let mut ps = ComputedStyle::inherit_from(base);
            this.apply_decls(
                &mut ps,
                base,
                decls.iter().filter(|d| d.5 == Some(which)).map(|d| d.4),
                root_font,
                ctx,
            );
            match &ps.content {
                crate::style::Content::Items(v)
                    if !v.is_empty() || ps.display != Display::Inline => {}
                _ => return None,
            }
            if ps.display == Display::None {
                return None;
            }
            Some(ps)
        };
        let before = pseudo(PseudoElement::Before, &style, self);
        let after = pseudo(PseudoElement::After, &style, self);
        // replaced elements and others never generate content
        if matches!(
            e.name.as_str(),
            "img" | "input" | "br" | "hr" | "textarea" | "select" | "iframe" | "video" | "canvas"
        ) {
            return (style, None, None);
        }
        (style, before, after)
    }

    fn apply_decls<'a>(
        &self,
        style: &mut ComputedStyle,
        parent: &ComputedStyle,
        decls: impl Iterator<Item = &'a Declaration> + Clone,
        root_font: f32,
        ctx: &MediaContext,
    ) {
        // 1. custom properties
        let customs: Vec<&Declaration> =
            decls.clone().filter(|d| d.name.starts_with("--")).collect();
        if !customs.is_empty() {
            let mut map = (*parent.custom).clone();
            for d in &customs {
                map.insert(d.name.clone(), d.value.clone());
            }
            // resolve var() references inside custom properties
            let snapshot = map.clone();
            for d in &customs {
                if has_var(&d.value) {
                    match substitute(&d.value, &snapshot, 0) {
                        Some(v) => {
                            map.insert(d.name.clone(), v);
                        }
                        None => {
                            map.remove(&d.name);
                        }
                    }
                }
            }
            style.custom = Arc::new(map);
        }
        let custom = style.custom.clone();
        let value_of = |d: &Declaration| -> Option<Vec<Cv>> {
            if has_var(&d.value) {
                substitute(&d.value, &custom, 0)
            } else {
                Some(d.value.clone())
            }
        };
        // 2. font-size first (em units in other properties depend on it)
        let u0 = UnitCtx {
            font_size: parent.font_size,
            root_font_size: root_font,
            vw: ctx.width,
            vh: ctx.height,
            x_height: x_height_ratio(&parent.font_family, parent.font_weight, parent.italic),
        };
        let fs_decls: Vec<&Declaration> = decls
            .clone()
            .filter(|d| d.name == "font-size" || d.name == "font")
            .collect();
        for d in fs_decls.iter().rev() {
            let mut scratch = style.clone();
            if let Some(v) = value_of(d) {
                if scratch.apply(&d.name, &v, parent, &u0) {
                    style.font_size = scratch.font_size;
                    break;
                }
            }
        }
        // 2b. the font (`ex` depends on it, whatever the declaration order)
        let mut font = style.clone();
        for d in decls.clone().filter(|d| {
            matches!(
                d.name.as_str(),
                "font" | "font-family" | "font-weight" | "font-style"
            )
        }) {
            if let Some(v) = value_of(d) {
                font.apply(&d.name, &v, parent, &u0);
            }
        }
        let x_height = x_height_ratio(&font.font_family, font.font_weight, font.italic);
        // 3. everything in cascade order
        let u = UnitCtx {
            font_size: style.font_size,
            x_height,
            ..u0
        };
        for d in decls {
            if d.name.starts_with("--") {
                continue;
            }
            if let Some(v) = value_of(d) {
                style.apply(&d.name, &v, parent, &u);
            }
        }
        style.finish();
    }
}

/// Is `n` rendered? (Has a style and isn't display:none.)
pub fn is_rendered(styles: &StyleMap, n: NodeId) -> bool {
    styles
        .get(n)
        .map(|s| s.display != Display::None)
        .unwrap_or(false)
}

/// Convenience: style of a text node = its parent element's style.
pub fn text_style<'a>(
    doc: &Document,
    styles: &'a StyleMap,
    text: NodeId,
) -> Option<&'a Arc<ComputedStyle>> {
    match doc.node(text).data {
        NodeData::Text(_) => doc.parent(text).and_then(|p| styles.get(p)),
        _ => styles.get(text),
    }
}
