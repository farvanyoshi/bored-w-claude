//! The cascade: collect matching declarations from the UA stylesheet,
//! HTML presentational hints, author stylesheets and `style` attributes,
//! order them by origin / importance / specificity / source order, resolve
//! custom properties and `var()`, and compute every element's style.

use cs_mem::LeanSort;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use cs_dom::{Changes, Document, ElementData, NodeData, NodeId};

use crate::color::{bind_current, uses_current};
use crate::invalidate::Features;
use crate::media::{self, MediaContext};
use crate::parser::{
    parse_inline_style, parse_stylesheet, Cv, Declaration, Keyframes, ParsedOnce, Rule,
};
use crate::selector::{
    matches, matches_any, parse_scoped_list, parse_selector_list, Combinator, Compound,
    ElementState, PseudoClass, PseudoElement, Selector,
};
use crate::style::{ComputedStyle, ContainerType, CustomMap, Customs, Display};
use crate::tokenizer::Token;
use crate::values::{parse_legacy_color, x_height_ratio, UnitCtx, DEFAULT_X_HEIGHT, EX_USED};

pub const UA_CSS: &str = include_str!("ua.css");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    UserAgent,
    Author,
}

#[derive(Clone)]
struct Sheet {
    parsed: Arc<ParsedSheet>,
    origin: Origin,
    source: SheetSource,
}

impl Sheet {
    fn is(&self, o: &Sheet) -> bool {
        Arc::ptr_eq(&self.parsed, &o.parsed) && self.origin == o.origin && self.source == o.source
    }

    /// The rules that count.
    fn rules(&self) -> &[Rule] {
        let rules = &self.parsed.rules[..];
        if !self.source.leading_layers_only {
            return rules;
        }
        let leading = |r: &&Rule| matches!(r, Rule::LayerOrder(_) | Rule::Other);
        &rules[..rules.iter().take_while(leading).count()]
    }
}

/// Where an author sheet comes from (see [`Cascade::add_sheet`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SheetSource {
    /// The cascade layer of an `@import ... layer(a.b)`: `["a", "b"]`.
    pub layer: Vec<String>,
    /// The scoping root of an `@scope` without one: the parent of the
    /// `<style>` or `<link>` element.
    pub scope_root: Option<NodeId>,
    /// Only take the `@layer a, b;` statements the sheet starts with. A
    /// sheet's imports come before its rules, but these come before both.
    pub leading_layers_only: bool,
}

/// One selector of a rule.
#[derive(Debug)]
pub struct RuleSelector {
    /// What the element's ancestors must have, for [`AncestorFilter`].
    needs: Vec<u32>,
    selector: Selector,
}

fn rule_selectors(list: Option<Vec<Selector>>) -> Arc<[RuleSelector]> {
    let with_needs = |s: Selector| RuleSelector {
        needs: ancestor_needs(&s),
        selector: s,
    };
    list.unwrap_or_default()
        .into_iter()
        .map(with_needs)
        .collect()
}

struct CompiledRule {
    /// The rule's selectors, and which of them this is.
    selectors: Arc<[RuleSelector]>,
    which: u32,
    /// The address of the rule's declarations in its sheet: names the rule
    /// while the sheet is there.
    source: usize,
    decls: Arc<Vec<Declaration>>,
    origin: Origin,
    /// The rank of the cascade layer (a later layer is higher, and rules
    /// outside any layer are the highest).
    layer: u32,
    order: u32,
    cond: Option<Arc<Cond>>,
}

impl CompiledRule {
    fn selector(&self) -> &Selector {
        &self.selectors[self.which as usize].selector
    }

    fn needs(&self) -> &[u32] {
        &self.selectors[self.which as usize].needs
    }
}

/// What a rule depends on besides its selector: the `@container` and
/// `@scope` rules around it, innermost first.
struct Cond {
    outer: Option<Arc<Cond>>,
    kind: CondKind,
}

enum CondKind {
    Container {
        name: Option<String>,
        query: Vec<Cv>,
        /// The axes the query is about.
        inline: bool,
        block: bool,
    },
    Scope {
        start: Option<Vec<Selector>>,
        end: Option<Vec<Selector>>,
        /// The scoping root without `start`.
        implicit: Option<NodeId>,
    },
}

/// The cascade layers of the author sheets: a tree, node 0 being the rules
/// outside any layer.
struct Layers(Vec<(Option<String>, Vec<u32>)>);

impl Layers {
    /// The layer `name` inside `parent`, new unless it exists already (an
    /// anonymous one is always new).
    fn child(&mut self, parent: u32, name: Option<&str>) -> u32 {
        if name.is_some() {
            for &k in &self.0[parent as usize].1 {
                if self.0[k as usize].0.as_deref() == name {
                    return k;
                }
            }
        }
        let id = self.0.len() as u32;
        self.0.push((name.map(str::to_string), Vec::new()));
        self.0[parent as usize].1.push(id);
        id
    }

    fn path(&mut self, parent: u32, name: &[String]) -> u32 {
        name.iter().fold(parent, |p, n| self.child(p, Some(n)))
    }

    /// Ranks by node: sublayers in order of appearance, then the layer's
    /// own rules.
    fn ranks(&self) -> Vec<u32> {
        let mut out = vec![0; self.0.len()];
        let mut next = 0;
        let mut stack = vec![(0u32, false)];
        while let Some((n, done)) = stack.pop() {
            if done {
                out[n as usize] = next;
                next += 1;
            } else {
                stack.push((n, true));
                stack.extend(self.0[n as usize].1.iter().rev().map(|&k| (k, false)));
            }
        }
        out
    }
}

/// A custom property registered with `@property`.
#[derive(PartialEq)]
struct Registered {
    inherits: bool,
    initial: Option<Arc<[Cv]>>,
}

#[derive(Default)]
struct Compiled {
    rules: Vec<CompiledRule>,
    index: Index,
    keyframes: HashMap<String, Arc<Keyframes>>,
    registered: HashMap<String, Registered>,
    features: Features,
    /// There are `@container style()` rules.
    style_queries: bool,
    /// Rules whose subject is `:host`, `::slotted()` or `::part()`: not
    /// looked up by what an element has, as they are about elements of
    /// another tree than their sheet's.
    host: Vec<u32>,
    slotted: Vec<u32>,
    part: Vec<u32>,
    /// What the rules are from ([`CompiledRule::source`] points into it),
    /// and the order of each one's first.
    sheets: Vec<(Sheet, u32)>,
    /// The rank of the rules outside any layer.
    top_layer: u32,
}

impl Compiled {
    /// Take in `new`, the rules of `sheet` alone, as those of the sheet
    /// `at`. The new rules come last in `rules`, whatever their order.
    fn insert(&mut self, at: usize, sheet: Sheet, new: Compiled) {
        let (first, n) = (self.rules.len() as u32, new.rules.len() as u32);
        let order = self.sheets.get(at).map_or(first, |s| s.1);
        for r in self.rules.iter_mut().filter(|r| r.order >= order) {
            r.order += n;
        }
        for s in &mut self.sheets[at..] {
            s.1 += n;
        }
        self.sheets.insert(at, (sheet, order));
        self.rules
            .extend(new.rules.into_iter().map(|r| CompiledRule {
                order: r.order + order,
                layer: self.top_layer,
                ..r
            }));
        self.index.merge(new.index, first);
        self.host.extend(new.host.iter().map(|i| i + first));
        self.slotted.extend(new.slotted.iter().map(|i| i + first));
        self.keyframes.extend(new.keyframes);
        self.features.merge(&new.features);
        self.style_queries |= new.style_queries;
    }
}

/// Rules by something an element must have to match them.
#[derive(Clone, Default)]
struct Index {
    by_id: HashMap<String, Vec<u32>>,
    by_class: HashMap<String, Vec<u32>>,
    by_tag: HashMap<String, Vec<u32>>,
    by_attr: HashMap<String, Vec<u32>>,
    universal: Vec<u32>,
}

impl Index {
    /// Add those of `other`, whose rules are `by` further on here.
    fn merge(&mut self, other: Index, by: u32) {
        let maps = [
            (&mut self.by_id, other.by_id),
            (&mut self.by_class, other.by_class),
            (&mut self.by_tag, other.by_tag),
            (&mut self.by_attr, other.by_attr),
        ];
        for (map, new) in maps {
            for (k, v) in new {
                map.entry(k).or_default().extend(v.iter().map(|i| i + by));
            }
        }
        self.universal
            .extend(other.universal.iter().map(|i| i + by));
    }

    fn is_empty(&self) -> bool {
        let maps = [&self.by_id, &self.by_class, &self.by_tag, &self.by_attr];
        self.universal.is_empty() && maps.iter().all(|m| m.is_empty())
    }

    /// File rule `i`, which has the selector `s`.
    fn add(&mut self, s: &Selector, i: u32, quirks: bool) {
        fn push(map: &mut HashMap<String, Vec<u32>>, key: &str, i: u32) {
            match map.get_mut(key) {
                Some(list) => list.push(i),
                None => drop(map.insert(key.into(), vec![i])),
            }
        }
        for key in bucket_keys(s.key()) {
            if let Some(id) = &key.id {
                push(&mut self.by_id, &fold(quirks, id), i);
            } else if let Some(class) = key.classes.first() {
                push(&mut self.by_class, &fold(quirks, class), i);
            } else if let Some(t) = &key.tag {
                push(&mut self.by_tag, t, i);
            } else if let Some(a) = key.attrs.first() {
                push(&mut self.by_attr, &a.name, i);
            } else {
                self.universal.push(i);
            }
        }
    }
}

/// A style sheet, parsed (see [`Cascade::add_parsed`] and
/// [`Cascade::set_shadow_sheets`]).
pub struct ParsedSheet {
    rules: Vec<Rule>,
}

impl ParsedSheet {
    /// Relative URLs are resolved with `resolve`.
    pub fn new(css: &str, resolve: &dyn Fn(&str) -> String) -> ParsedSheet {
        let mut rules = parse_stylesheet(css);
        resolve_rule_urls(&mut rules, resolve);
        ParsedSheet { rules }
    }
}

/// The compiled rules of one list of sheets; shadow trees with equal lists
/// share it.
struct Scope {
    /// Never 0, which is the document's.
    id: u32,
    rules: Compiled,
    /// Keeps the addresses in the cache key theirs.
    _sheets: Vec<Arc<ParsedSheet>>,
}

/// The shadow rules with `@keyframes` an element can use: those of the tree
/// it is in, and of its own tree (which `:host` rules come from).
type Trees<'a> = [Option<&'a Compiled>; 2];

#[derive(Default)]
struct Shadows {
    /// The sheets of each shadow root, in cascade order.
    sheets: HashMap<NodeId, Vec<Arc<ParsedSheet>>>,
    /// Compiled, by the addresses of the sheets.
    compiled: HashMap<Vec<usize>, Arc<Scope>>,
    roots: HashMap<NodeId, Arc<Scope>>,
    /// Roots whose sheets changed since the last pass.
    dirty: Vec<NodeId>,
    next_id: u32,
}

impl Shadows {
    fn keyframe_trees(&self, doc: &Document, el: NodeId) -> Trees<'_> {
        [doc.containing_shadow_root(el), doc.shadow_root(el)]
            .map(|r| self.roots.get(&r?).map(|s| &s.rules))
    }
}

mod playback;

pub use playback::{Effects, Frames, Sample, Target, Transit};

/// Cascade ranks (the first sort key), lowest first.
mod rank {
    pub const USER_AGENT: u8 = 0;
    /// Presentational attributes.
    pub const HINT: u8 = 1;
    pub const AUTHOR: u8 = 2;
    pub const INLINE: u8 = 3;
    pub const ANIMATION: u8 = 4;
    pub const AUTHOR_IMPORTANT: u8 = 5;
    pub const INLINE_IMPORTANT: u8 = 6;
    pub const USER_AGENT_IMPORTANT: u8 = 7;
}

/// Where a declaration stands before specificity and order: its tier (the
/// origin and importance), its context (which tree's sheet it is from), its
/// rank and its layer.
type Level = (u8, u32, u8, u32);

fn tier(rank: u8) -> u8 {
    match rank {
        rank::INLINE => rank::AUTHOR,
        rank::INLINE_IMPORTANT => rank::AUTHOR_IMPORTANT,
        r => r,
    }
}

/// A declaration that applies to the element, with its place in the
/// cascade.
#[derive(Clone, Copy)]
struct Hit<'a> {
    rank: u8,
    /// Higher wins: of normal declarations those of the outer tree, of
    /// important ones those of the inner.
    context: u32,
    /// Layer rank; reversed for important declarations.
    layer: u32,
    specificity: (u32, u32, u32),
    /// `u32::MAX` minus the distance to the scoping root; 0 outside scopes.
    proximity: u32,
    order: u32,
    decl: &'a Declaration,
}

impl Hit<'_> {
    fn level(&self) -> Level {
        (tier(self.rank), self.context, self.rank, self.layer)
    }

    /// For `revert` and `revert-layer`: the level that declarations must be
    /// below to count.
    fn rolls_back_to(&self) -> Option<Level> {
        // of a normal declaration from the same tree as this important one
        let normal = u32::MAX - self.context;
        match single_keyword(&self.decl.value)? {
            "revert" if self.rank != rank::ANIMATION => Some((rank::HINT, 0, 0, 0)),
            "revert-layer" => Some(match self.rank {
                // the normal declarations of the layer are dropped too
                rank::AUTHOR_IMPORTANT => {
                    (rank::AUTHOR, normal, rank::AUTHOR, u32::MAX - self.layer)
                }
                rank::INLINE_IMPORTANT => (rank::AUTHOR, normal, rank::INLINE, 0),
                _ => self.level(),
            }),
            _ => None,
        }
    }
}

fn single_keyword(v: &[Cv]) -> Option<&str> {
    const KEYWORDS: [&str; 5] = ["initial", "inherit", "unset", "revert", "revert-layer"];
    let mut it = v.iter().filter(|c| !c.is_ws());
    match (it.next(), it.next()) {
        (Some(c), None) => {
            let word = c.ident()?;
            KEYWORDS.into_iter().find(|k| word.eq_ignore_ascii_case(k))
        }
        _ => None,
    }
}

/// Elements nested deeper than this are not rendered (see [`Cascade::compute`]).
pub const MAX_RENDER_DEPTH: usize = 512;

/// Styles for a document.
#[derive(Clone, Default)]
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
    /// The query containers (`container-type` other than `normal`). Their
    /// sizes come from layout: see [`Cascade::set_container_sizes`].
    pub containers: Vec<NodeId>,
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

    /// Drop the containers that have no style any more.
    fn forget_containers(&mut self) {
        let styles = &self.styles;
        self.containers.retain(|n| styles[n.index()].is_some());
    }
}

impl StyleMap {
    /// Forget the styles of `n` and what is in it. Did any have a box?
    fn clear(&mut self, doc: &Document, n: NodeId) -> bool {
        let mut boxes = false;
        // what is in `n`, in its shadow trees and in the slots among them
        let mut stack = vec![n];
        while let Some(n) = stack.pop() {
            stack.extend(doc.children(n));
            stack.extend(doc.shadow_root(n));
            stack.extend(doc.assigned_nodes(n));
            if let Some(s) = self.styles.get_mut(n.index()).and_then(Option::take) {
                boxes |= s.display != Display::None;
                self.before.remove(&n);
                self.after.remove(&n);
            }
            self.svg_hidden.remove(&n);
        }
        boxes
    }
}

/// SVG elements styled inside `display: none` SVG subtrees, at most, per
/// document.
pub const MAX_SVG_HIDDEN: usize = 50_000;

/// An SVG element that is not rendered, with the filter for what is in it.
struct Hidden {
    el: NodeId,
    style: Arc<ComputedStyle>,
    depth: usize,
    filter: AncestorFilter,
    /// Is its box a flex or grid item?
    item: bool,
}

pub struct Cascade {
    sheets: Vec<Sheet>,
    compiled: Option<(MediaContext, Compiled)>,
    /// `compiled` is of other sheets.
    sheets_changed: bool,
    quirks_sheet: Option<Arc<ParsedSheet>>,
    /// The document is in quirks mode (see [`crate::quirks`]).
    quirks: bool,
    inline_cache: HashMap<String, Arc<Vec<Declaration>>>,
    container_sizes: HashMap<NodeId, (f32, f32)>,
    /// The containers whose size changed since the last pass.
    resized: HashSet<NodeId>,
    /// The parent style of the root element.
    initial: Arc<ComputedStyle>,
    shared: HashMap<StyleKey, Shared>,
    /// Counts the calls of [`Cascade::compute`] and [`Cascade::update`].
    pass: u32,
    /// The size of `shared` after the last [`Cascade::compute`].
    kept: usize,
    play: playback::Playback,
    shadows: Shadows,
    /// The custom properties last made for an element. Equal ones are kept,
    /// as comparing them for each element below takes long.
    customs: HashMap<NodeId, Customs>,
    /// What all compiled rules look at.
    features: Features,
    /// The state of the elements when they were last styled.
    state: ElementState,
    /// Some style has a length that was given in `ex`.
    ex: bool,
}

/// What [`Cascade::update`] did.
pub struct Updated {
    /// The elements with boxes, now or before, whose styles changed or
    /// that came or went. Without any the layout is still right.
    pub changed: HashSet<NodeId>,
    /// Elements and pseudo-elements whose animations or transitions may
    /// have to start or stop, with the style they had.
    pub moving: Vec<(Target, Option<Arc<ComputedStyle>>)>,
}

fn put<V>(map: &mut HashMap<NodeId, V>, n: NodeId, v: Option<V>) {
    match v {
        Some(v) => map.insert(n, v),
        None => map.remove(&n),
    };
}

/// Everything the style of an element depends on. Elements with equal keys
/// get the same style: a list's items, and an element that did not change
/// since the last [`Cascade::compute`]. Pointers are to values that the
/// [`Shared`] entry keeps alive.
#[derive(PartialEq, Eq, Hash)]
struct StyleKey {
    parent: *const ComputedStyle,
    inline: Option<*const Vec<Declaration>>,
    /// The rules that match, in order.
    rules: Vec<u64>,
    hints: String,
    /// Root font size and the `cq*` units' sizes, as bits.
    units: [u32; 3],
    /// Can the element have generated content?
    generates: bool,
    /// Is it a flex or grid item?
    item: bool,
}

/// An element's style and those of its `::before` and `::after`.
#[derive(Clone)]
struct Styled {
    own: Arc<ComputedStyle>,
    before: Option<Arc<ComputedStyle>>,
    after: Option<Arc<ComputedStyle>>,
}

struct Shared {
    styled: Styled,
    /// The last pass that used it.
    pass: u32,
    _parent: Arc<ComputedStyle>,
    _inline: Option<Arc<Vec<Declaration>>>,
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
                for d in Arc::make_mut(decls) {
                    resolve_urls(&mut d.value, resolve);
                }
            }
            Rule::Media { rules, .. }
            | Rule::Supports { rules, .. }
            | Rule::Layer { rules, .. }
            | Rule::Container { rules, .. }
            | Rule::Scope { rules, .. } => resolve_rule_urls(rules, resolve),
            Rule::Keyframes(k) => {
                for (_, decls) in k.frames.iter_mut() {
                    for d in Arc::make_mut(decls) {
                        resolve_urls(&mut d.value, resolve);
                    }
                }
            }
            Rule::Import { url, .. } => *url = resolve(url),
            Rule::LayerOrder(_) | Rule::Property { .. } | Rule::Other => {}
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
        ..Default::default()
    };
    // properties we parse but treat as no-ops are still "supported"
    matches!(name, "will-change" | "contain") || s.apply(name, value, &p, &u)
}

/// Component values one `var()` substitution may produce: a chain of
/// properties that each use the next one twice grows exponentially.
const MAX_SUBSTITUTED: usize = 65_536;

/// Replace `var()` and `env()`. `None` when a reference has no value.
fn substitute(value: &[Cv], custom: &CustomMap) -> Option<Vec<Cv>> {
    let mut left = MAX_SUBSTITUTED;
    expand(value, custom, 0, &mut left)
}

fn expand(value: &[Cv], custom: &CustomMap, depth: u32, left: &mut usize) -> Option<Vec<Cv>> {
    if depth > 16 {
        return None;
    }
    *left = left.checked_sub(value.len())?;
    let mut out = Vec::with_capacity(value.len());
    for cv in value {
        match cv {
            Cv::Func(f, args) if f == "var" || f == "env" => {
                let comma = args.iter().position(|c| *c == Cv::Tok(Token::Comma));
                let head = &args[..comma.unwrap_or(args.len())];
                let name = head.iter().find_map(|c| c.ident())?;
                if f == "env" && name.starts_with("safe-area-inset-") {
                    // a terminal has no notch
                    out.push(Cv::Tok(Token::Dimension(0.0, "px".into())));
                    continue;
                }
                match custom.get(name).filter(|_| f == "var") {
                    Some(v) => out.extend(expand(v, custom, depth + 1, left)?),
                    // the fallback is everything after the first comma
                    None => out.extend(expand(&args[comma? + 1..], custom, depth + 1, left)?),
                }
            }
            Cv::Func(f, args) => {
                out.push(Cv::Func(f.clone(), expand(args, custom, depth, left)?));
            }
            Cv::Block(c, args) => out.push(Cv::Block(*c, expand(args, custom, depth, left)?)),
            other => out.push(other.clone()),
        }
    }
    Some(out)
}

fn has_var(v: &[Cv]) -> bool {
    v.iter().any(|c| match c {
        Cv::Func(f, args) => f == "var" || f == "env" || has_var(args),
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
    if e.ns != cs_dom::Namespace::Svg {
        crate::direction::hints(doc, el, tag, &mut css);
    } else {
        // SVG presentation attributes are declarations of zero specificity.
        // The value is page text going into a style rule: one that could
        // end the declaration or start another is dropped.
        let size: &[&str] = if tag == "svg" {
            &["width", "height"]
        } else {
            &[]
        };
        for name in SVG_PRESENTATION.iter().chain(size) {
            if let Some(v) = a(name) {
                if !v.contains([';', '{', '}', '!', '\\', '/']) {
                    // a presentation attribute's length may be a bare
                    // number of user units (px)
                    let bare = matches!(
                        *name,
                        "font-size" | "letter-spacing" | "word-spacing" | "width" | "height"
                    ) && v.trim().parse::<f64>().is_ok_and(|n| n.is_finite());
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
        "table" | "td" | "th" | "tr" | "img" | "iframe" | "embed" | "object" | "video" | "image"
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
                parsed: Arc::new(ParsedSheet::new(UA_CSS, &str::to_string)),
                origin: Origin::UserAgent,
                source: SheetSource::default(),
            }],
            compiled: None,
            sheets_changed: false,
            quirks_sheet: None,
            quirks: false,
            inline_cache: HashMap::new(),
            container_sizes: HashMap::new(),
            resized: HashSet::new(),
            initial: Arc::default(),
            shared: HashMap::new(),
            pass: 0,
            kept: 0,
            play: Default::default(),
            shadows: Shadows::default(),
            customs: HashMap::new(),
            features: Features::default(),
            state: ElementState::default(),
            ex: false,
        }
    }

    /// The cascade of a document whose scripts run: `<noscript>` is hidden
    /// (its content is raw text there and would show as markup).
    pub fn with_scripting() -> Cascade {
        let mut c = Cascade::new();
        c.sheets.push(Sheet {
            parsed: Arc::new(ParsedSheet::new(
                "noscript { display: none !important }",
                &str::to_string,
            )),
            origin: Origin::UserAgent,
            source: SheetSource::default(),
        });
        c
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
        self.add_sheet(css, resolve, ctx, SheetSource::default())
    }

    /// [`Self::add_author_sheet`] for a sheet in a cascade layer or with a
    /// scoping root.
    pub fn add_sheet(
        &mut self,
        css: &str,
        resolve: &dyn Fn(&str) -> String,
        ctx: &MediaContext,
        source: SheetSource,
    ) -> Vec<String> {
        let parsed = Arc::new(ParsedSheet::new(css, resolve));
        let only_layers = source.leading_layers_only;
        let imports = parsed
            .rules
            .iter()
            .filter(|_| !only_layers)
            .filter_map(|r| match r {
                Rule::Import {
                    url,
                    media,
                    supports,
                    ..
                } if media::evaluate(media, ctx)
                    && supports.as_deref().is_none_or(supports_condition) =>
                {
                    Some(url.clone())
                }
                _ => None,
            })
            .collect();
        self.add_parsed(parsed, source);
        imports
    }

    /// [`Self::add_sheet`] for one that is already parsed.
    pub fn add_parsed(&mut self, parsed: Arc<ParsedSheet>, source: SheetSource) {
        self.sheets.push(Sheet {
            parsed,
            origin: Origin::Author,
            source,
        });
        self.sheets_changed = true;
    }

    /// The sheets that style the shadow tree under `root`, none of them
    /// from [`Self::add_sheet`]. Equal lists (of the same `Arc`s) are
    /// compiled once. Returns whether the list is another than before.
    pub fn set_shadow_sheets(&mut self, root: NodeId, sheets: Vec<Arc<ParsedSheet>>) -> bool {
        let old = self
            .shadows
            .sheets
            .get(&root)
            .map_or(&[][..], Vec::as_slice);
        let same =
            old.len() == sheets.len() && old.iter().zip(&sheets).all(|(a, b)| Arc::ptr_eq(a, b));
        if same {
            return false;
        }
        if sheets.is_empty() {
            self.shadows.sheets.remove(&root);
        } else {
            self.shadows.sheets.insert(root, sheets);
        }
        self.shadows.roots.remove(&root);
        self.shadows.dirty.push(root);
        true
    }

    /// Compile the scopes of roots that have none.
    fn compile_scopes(&mut self, ctx: &MediaContext) {
        let shadows = &mut self.shadows;
        if shadows.roots.len() == shadows.sheets.len() {
            return;
        }
        for (&root, sheets) in &shadows.sheets {
            if shadows.roots.contains_key(&root) {
                continue;
            }
            let key: Vec<usize> = sheets.iter().map(|s| Arc::as_ptr(s) as usize).collect();
            let scope = match shadows.compiled.get(&key) {
                Some(s) => s.clone(),
                None => {
                    let mut w = Walk::new(ctx, self.quirks);
                    w.origin = Origin::Author;
                    for s in sheets {
                        w.rules(&s.rules, 0, None);
                    }
                    let rules = w.finish();
                    self.features.merge(&rules.features);
                    shadows.next_id += 1;
                    let scope = Arc::new(Scope {
                        id: shadows.next_id,
                        rules,
                        _sheets: sheets.clone(),
                    });
                    shadows.compiled.insert(key, scope.clone());
                    scope
                }
            };
            shadows.roots.insert(root, scope);
        }
    }

    /// The content box sizes of the query containers
    /// ([`StyleMap::containers`]), from the last layout. The next
    /// [`Self::compute`] or [`Self::update`] uses them for `@container` and
    /// the `cq*` units. A
    /// container without a size matches no size query. Returns whether they
    /// changed.
    pub fn set_container_sizes(&mut self, sizes: HashMap<NodeId, (f32, f32)>) -> bool {
        let old = std::mem::replace(&mut self.container_sizes, sizes);
        let new = &self.container_sizes;
        let gone = old.keys().filter(|n| !new.contains_key(n));
        let other = new.iter().filter(|(n, s)| old.get(n) != Some(s));
        let before = self.resized.len();
        self.resized.extend(gone.chain(other.map(|(n, _)| n)));
        self.resized.len() > before
    }

    /// Do the rules see what form controls hold (`:invalid`)?
    pub fn sees_state(&self) -> bool {
        let compiled = self.compiled.as_ref();
        compiled.is_some_and(|(_, c)| c.features.state)
    }

    /// Do styles depend on which fonts there are? Only lengths in `ex` do
    /// (those worked out elsewhere count for every document).
    pub fn sees_fonts(&self) -> bool {
        self.ex || EX_USED.get()
    }

    /// Do `f`, and note if it works out lengths in `ex`.
    fn noting_ex<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let elsewhere = EX_USED.replace(false);
        let out = f(self);
        self.ex |= EX_USED.replace(elsewhere);
        out
    }

    /// The fonts that `ex` is measured with changed.
    pub fn fonts_changed(&mut self) {
        self.shared.clear();
    }

    pub fn clear_author_sheets(&mut self) {
        self.sheets.retain(|s| s.origin == Origin::UserAgent);
        self.sheets_changed = true;
    }

    pub fn author_sheet_count(&self) -> usize {
        self.sheets
            .iter()
            .filter(|s| s.origin == Origin::Author)
            .count()
    }

    fn compile(&mut self, ctx: &MediaContext) {
        let same = matches!(&self.compiled, Some((c, _)) if c == ctx);
        if same && !self.sheets_changed {
            return;
        }
        if !same {
            self.shadows.compiled.clear();
            self.shadows.roots.clear();
        }
        let c = self.compile_sheets(ctx);
        self.use_compiled(ctx, c);
    }

    fn use_compiled(&mut self, ctx: &MediaContext, c: Compiled) {
        self.compiled = Some((*ctx, c));
        self.sheets_changed = false;
        self.gather_features();
        self.shared.clear();
        self.play.frames.clear();
    }

    fn gather_features(&mut self) {
        if let Some((_, c)) = &self.compiled {
            self.features = c.features.clone();
            for scope in self.shadows.compiled.values() {
                self.features.merge(&scope.rules.features);
            }
        }
    }

    fn compile_sheets(&mut self, ctx: &MediaContext) -> Compiled {
        let mut w = Walk::new(ctx, self.quirks);
        if self.quirks {
            let parse = || Arc::new(ParsedSheet::new(crate::quirks::UA_CSS, &str::to_string));
            let sheet = self.quirks_sheet.get_or_insert_with(parse);
            w.rules(&sheet.rules, 0, None);
        }
        let mut sheets = Vec::with_capacity(self.sheets.len());
        for s in &self.sheets {
            w.origin = s.origin;
            w.scope_root = s.source.scope_root;
            let layer = w.layers.path(0, &s.source.layer);
            sheets.push((s.clone(), w.order));
            w.rules(s.rules(), layer, None);
        }
        let mut c = w.finish();
        c.sheets = sheets;
        c
    }

    /// If the sheets are those of `compiled` and a few more, compile only
    /// these. Returns the places of their rules and the names of their
    /// `@keyframes`; `None`: compile them all.
    fn insert_sheets(&mut self, ctx: &MediaContext) -> Option<(Vec<Index>, HashSet<String>)> {
        let (_, c) = self.compiled.as_mut()?;
        let mut new = Vec::new();
        let mut old = c.sheets.iter().map(|s| &s.0).peekable();
        for (at, s) in self.sheets.iter().enumerate() {
            if old.next_if(|o| o.is(s)).is_some() {
                continue;
            }
            if !s.source.layer.is_empty() || !insertable(s.rules()) {
                return None;
            }
            let mut w = Walk::new(ctx, self.quirks);
            w.origin = s.origin;
            w.scope_root = s.source.scope_root;
            w.rules(s.rules(), 0, None);
            let rules = w.finish();
            let known = |k: &String| c.keyframes.contains_key(k);
            if !rules.part.is_empty() || rules.keyframes.keys().any(known) {
                return None;
            }
            new.push((at, s.clone(), rules));
        }
        let scoped = |r: &CompiledRule| r.cond.as_deref().is_some_and(Cond::is_scoped);
        // (the same name twice among the new ones)
        let mut names = HashSet::new();
        let twice = |k: &String| !names.insert(k.clone());
        let mut keyframes = new.iter().flat_map(|(_, _, r)| r.keyframes.keys());
        if old.next().is_some() || keyframes.any(twice) || c.rules.iter().any(scoped) {
            return None;
        }
        let mut found = Vec::new();
        for (at, sheet, rules) in new {
            let mut index = Index::default();
            index.merge(rules.index.clone(), c.rules.len() as u32);
            found.push(index);
            self.features.merge(&rules.features);
            c.insert(at, sheet, rules);
        }
        self.sheets_changed = false;
        Some((found, names))
    }

    /// Compute styles for every element of `doc`.
    pub fn compute(
        &mut self,
        doc: &Document,
        ctx: &MediaContext,
        state: &ElementState,
    ) -> StyleMap {
        self.noting_ex(|c| c.compute_all(doc, ctx, state))
    }

    fn compute_all(
        &mut self,
        doc: &Document,
        ctx: &MediaContext,
        state: &ElementState,
    ) -> StyleMap {
        if doc.quirks != self.quirks {
            self.quirks = doc.quirks;
            self.compiled = None;
            self.inline_cache.clear();
            self.shared.clear();
        }
        self.compile(ctx);
        self.compile_scopes(ctx);
        self.shadows.dirty.clear();
        // forget the scopes no tree has any more
        let roots = &self.shadows.roots;
        if self.shadows.compiled.len() > 2 * roots.len() + 16 {
            let used: HashSet<u32> = roots.values().map(|s| s.id).collect();
            self.shadows.compiled.retain(|_, s| used.contains(&s.id));
            // and what only their selectors looked for
            self.gather_features();
        }
        crate::selector::reset_has_budget();
        self.play.touched.clear();
        self.play.targets.clear();
        self.resized.clear();
        // the answers of `:has()` that `update` remembers
        self.features.refresh(doc, state);
        self.state = state.clone();
        crate::selector::reset_has_budget();
        let mut map = StyleMap {
            styles: vec![None; doc.nodes.len()],
            ..Default::default()
        };
        let Some(root) = doc.document_element() else {
            return map;
        };
        self.pass = self.pass.wrapping_add(1);
        // pre-order traversal with an explicit stack of (node, parent style,
        // depth, .., filter); elements nested deeper than MAX_RENDER_DEPTH get no style,
        // so layout and paint (which recurse) stay bounded
        // the fourth field: the element is inside a display:none SVG
        // element (its style goes to `svg_hidden`); the fifth: its box is
        // a flex or grid item
        type Todo = (
            NodeId,
            Arc<ComputedStyle>,
            usize,
            bool,
            bool,
            AncestorFilter,
        );
        let mut stack: Vec<Todo> = vec![(
            root,
            self.initial.clone(),
            1,
            false,
            false,
            AncestorFilter::default(),
        )];
        let mut root_font = 16.0;
        while let Some((el, parent, depth, hidden, item, filter)) = stack.pop() {
            let is_svg = doc
                .element(el)
                .is_some_and(|e| e.ns == cs_dom::Namespace::Svg);
            if hidden && (!is_svg || map.svg_hidden.len() >= MAX_SVG_HIDDEN) {
                continue;
            }
            crate::stats::element_styled();
            let Styled {
                own: style,
                before,
                after,
            } = self.compute_element(doc, el, &parent, root_font, ctx, state, &map, &filter, item);
            if style.container_type != ContainerType::Normal && !hidden {
                map.containers.push(el);
            }
            if el == root {
                root_font = style.font_size;
            }
            let item = items_inside(&style, item);
            if hidden {
                map.svg_hidden.insert(el, style.clone());
            } else {
                if let Some(b) = before {
                    map.before.insert(el, b);
                }
                if let Some(a) = after {
                    map.after.insert(el, a);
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
            let filter = doc.element(el).map_or(filter, |e| filter.with(e));
            let first = stack.len();
            stack.extend(
                doc.flat_element_children(el)
                    .map(|k| (k, style.clone(), depth + 1, hide, item, filter)),
            );
            stack[first..].reverse();
        }
        // forget the styles of elements that changed or went away
        self.customs.retain(|n, _| map.get(*n).is_some());
        let pass = self.pass;
        self.shared.retain(|_, s| s.pass == pass);
        self.kept = self.shared.len();
        map
    }

    /// Bring `map`, the last result of [`Self::compute`] or this for `doc`,
    /// up to date with what changed in `doc` and the element state since. The
    /// media context and the fonts must be the same as then. `Err`: that
    /// takes computing every style again (`map` is then of no use).
    pub fn update(
        &mut self,
        doc: &Document,
        ctx: &MediaContext,
        state: &ElementState,
        map: &mut StyleMap,
        changes: &Changes,
    ) -> Result<Updated, &'static str> {
        self.noting_ex(|c| c.compute_some(doc, ctx, state, map, changes))
    }

    fn compute_some(
        &mut self,
        doc: &Document,
        ctx: &MediaContext,
        state: &ElementState,
        map: &mut StyleMap,
        changes: &Changes,
    ) -> Result<Updated, &'static str> {
        match &self.compiled {
            Some((c, _)) if c == ctx && doc.quirks == self.quirks => {}
            _ => return Err("other rules"),
        }
        self.compile_scopes(ctx);
        // `shared` would keep what only old passes used
        if self.shared.len() > 2 * self.kept + 1000 {
            return Err("time to forget old styles");
        }
        crate::selector::reset_has_budget();
        // (what matched a rule that went, and no longer would, is known to
        // the old rules)
        let mut stale = self.features.stale(doc, changes, &self.state, state)?;
        self.state = state.clone();
        // `@keyframes` that came or went leave the styles that name them as
        // they were, but what plays may be another
        let other_rules = self.sheets_changed || !self.shadows.dirty.is_empty();
        if self.sheets_changed {
            let found = match self.insert_sheets(ctx) {
                Some((new, keyframes)) => {
                    let rules = self.compiled.as_ref().map(|(_, c)| c).ok_or("no rules")?;
                    let lone: Vec<_> = new.into_iter().map(|i| (rules, i)).collect();
                    let mut out = match keyframes.is_empty() {
                        true => Vec::new(),
                        false => animated(map, |n| keyframes.contains(n)),
                    };
                    out.extend(matching(&lone, self.quirks, doc, state));
                    Ok(out)
                }
                None => {
                    let new = self.compile_sheets(ctx);
                    let old = self.compiled.take();
                    let old = old.map(|(_, c)| c).unwrap_or_default();
                    let found = rules_reach(&old, &new, self.quirks, doc, state, map);
                    self.use_compiled(ctx, new);
                    found
                }
            };
            for n in found? {
                stale.own.insert(n);
                for a in doc.flat_ancestors(n) {
                    if !stale.above.insert(a) {
                        break;
                    }
                }
            }
        }
        let document = self.compiled.as_ref().is_some_and(|(_, r)| r.style_queries);
        let mut scopes = self.shadows.compiled.values();
        let style_queries = document || scopes.any(|s| s.rules.style_queries);
        // trees with other sheets than before
        for root in std::mem::take(&mut self.shadows.dirty) {
            let host = doc.shadow_host(root).filter(|&h| doc.is_connected(h));
            if let Some(h) = host {
                stale.deep.insert(h);
                stale.above.extend(doc.flat_ancestors(h));
            }
        }
        let root = doc.document_element().ok_or("no root")?;
        map.get(root).ok_or("no styles")?;
        map.styles.resize(doc.nodes.len(), None);
        let mut boxes = HashSet::new();
        for n in &stale.moved {
            if map.clear(doc, *n) {
                boxes.insert(*n);
            }
        }
        map.forget_containers();
        // elements to style again only because their animations moved on
        let mut ticked = HashSet::new();
        for n in std::mem::take(&mut self.play.touched) {
            if !doc.is_connected(n) || stale.deep.contains(&n) {
                continue;
            }
            if stale.own.insert(n) {
                ticked.insert(n);
            }
            stale.above.extend(doc.flat_ancestors(n));
        }
        for n in std::mem::take(&mut self.resized) {
            if map.get(n).is_some() {
                stale.deep.insert(n);
                stale.above.extend(doc.flat_ancestors(n));
            }
        }
        let mut moving = Vec::new();
        self.pass = self.pass.wrapping_add(1);
        struct Visit {
            el: NodeId,
            parent: Arc<ComputedStyle>,
            depth: usize,
            filter: AncestorFilter,
            /// Is its box a flex or grid item?
            item: bool,
            /// Compute its style / those of everything in it.
            own: bool,
            deep: bool,
        }
        let mut stack = vec![Visit {
            el: root,
            parent: self.initial.clone(),
            depth: 1,
            filter: AncestorFilter::default(),
            item: false,
            own: false,
            deep: false,
        }];
        let mut root_font = 16.0;
        while let Some(v) = stack.pop() {
            let el = v.el;
            let Some(e) = doc.element(el) else { continue };
            let mut deep = v.deep || stale.deep.contains(&el);
            let old = map.get(el).cloned();
            let mut quiet = false;
            let (style, changed) = match old {
                Some(s) if !(deep || v.own || stale.own.contains(&el)) => (s, false),
                old => {
                    crate::stats::element_styled();
                    let mut new = self.compute_element(
                        doc, el, &v.parent, root_font, ctx, state, map, &v.filter, v.item,
                    );
                    // styles that depend on `@container` rules are not
                    // shared, so an equal one may be another (what is in
                    // `display: contents` also depends on the box around)
                    let equal = |o: &&Arc<ComputedStyle>| {
                        ***o == *new.own && o.display != Display::Contents
                    };
                    if let Some(old) = old.as_ref().filter(equal) {
                        new.own = old.clone();
                    }
                    let sized = |s: &Arc<ComputedStyle>| s.container_type != ContainerType::Normal;
                    match (old.as_ref().is_some_and(sized), sized(&new.own)) {
                        (false, true) => map.containers.push(el),
                        (true, false) => map.containers.retain(|n| *n != el),
                        _ => {}
                    }
                    // so do the rules for what is inside
                    deep |= old
                        .as_ref()
                        .is_some_and(|o| container(o) != container(&new.own));
                    let same = |a: Option<&Arc<ComputedStyle>>, b: Option<&Arc<ComputedStyle>>| {
                        a.map(Arc::as_ptr) == b.map(Arc::as_ptr)
                    };
                    let changed = !same(old.as_ref(), Some(&new.own));
                    let around = !same(map.before.get(&el), new.before.as_ref())
                        || !same(map.after.get(&el), new.after.as_ref());
                    let moves = |target: Target,
                                 old: Option<&Arc<ComputedStyle>>,
                                 new: Option<&Arc<ComputedStyle>>| {
                        let has =
                            |s: Option<&Arc<ComputedStyle>>| s.is_some_and(|s| s.motion.is_some());
                        ((other_rules || !same(old, new)) && (has(old) || has(new)))
                            || self.play.targets.contains_key(&target)
                    };
                    if moves((el, None), old.as_ref(), Some(&new.own)) {
                        moving.push(((el, None), old.clone()));
                    }
                    for (which, was, now) in [
                        (
                            PseudoElement::Before,
                            map.before.get(&el),
                            new.before.as_ref(),
                        ),
                        (PseudoElement::After, map.after.get(&el), new.after.as_ref()),
                    ] {
                        if moves((el, Some(which)), was, now) {
                            moving.push(((el, Some(which)), was.cloned()));
                        }
                    }
                    // a tick that changes nothing children take over
                    // leaves them as they are
                    quiet = ticked.contains(&el)
                        && old.as_ref().is_some_and(|o| {
                            o.display == new.own.display
                                && ComputedStyle::inherit_from(o)
                                    == ComputedStyle::inherit_from(&new.own)
                        });
                    if around {
                        put(&mut map.before, el, new.before);
                        put(&mut map.after, el, new.after);
                    }
                    // `@container style()` rules for what is inside look at
                    // these
                    let custom = |s: &Arc<ComputedStyle>| s.custom != new.own.custom;
                    deep |= style_queries && old.as_ref().is_some_and(custom);
                    if changed {
                        let shown = |s: &ComputedStyle| s.display != Display::None;
                        if old.as_deref().is_some_and(shown) || shown(&new.own) {
                            boxes.insert(el);
                        }
                        if el == root && old.is_some_and(|o| o.font_size != new.own.font_size) {
                            return Err("rem");
                        }
                        map.styles[el.index()] = Some(new.own.clone());
                    }
                    if around {
                        boxes.insert(el);
                    }
                    (new.own, changed)
                }
            };
            if el == root {
                root_font = style.font_size;
            }
            let spread = changed && !quiet;
            let inside = deep || spread || stale.above.contains(&el);
            if style.display == Display::None {
                let in_svg = inside && e.ns == cs_dom::Namespace::Svg;
                let old: Vec<_> = match in_svg {
                    true => doc
                        .descendants(el)
                        .filter_map(|n| map.svg_hidden.remove_entry(&n))
                        .collect(),
                    false => Vec::new(),
                };
                if changed {
                    let inside = doc.children(el).chain(doc.shadow_root(el));
                    for k in inside.chain(doc.assigned_nodes(el).iter().copied()) {
                        map.clear(doc, k);
                    }
                }
                if in_svg {
                    let top = Hidden {
                        el,
                        style,
                        depth: v.depth,
                        filter: v.filter.with(e),
                        item: v.item,
                    };
                    self.style_hidden_svg(doc, top, root_font, ctx, state, map);
                    if map.svg_hidden.len() >= MAX_SVG_HIDDEN {
                        return Err("much hidden SVG");
                    }
                    // what shows it is laid out again if it changed
                    let differs =
                        |(n, s): &(NodeId, Arc<ComputedStyle>)| map.svg_hidden.get(n) != Some(s);
                    let now = doc
                        .descendants(el)
                        .filter(|n| map.svg_hidden.contains_key(n));
                    if old.len() != now.count() || old.iter().any(differs) {
                        boxes.insert(el);
                    }
                }
                continue;
            }
            if v.depth >= MAX_RENDER_DEPTH || !inside {
                continue;
            }
            let filter = v.filter.with(e);
            let item = items_inside(&style, v.item);
            let first = stack.len();
            stack.extend(
                doc.flat_element_children(el)
                    .filter(|k| {
                        deep || spread
                            || stale.own.contains(k)
                            || stale.deep.contains(k)
                            || stale.above.contains(k)
                            // newly in a slot, or fallback that shows now
                            || map.get(*k).is_none()
                    })
                    .map(|k| Visit {
                        el: k,
                        parent: style.clone(),
                        depth: v.depth + 1,
                        filter,
                        item,
                        own: spread,
                        deep,
                    }),
            );
            stack[first..].reverse();
        }
        map.forget_containers();
        Ok(Updated {
            changed: boxes,
            moving,
        })
    }

    /// Style what is in the SVG element `top`, which has `display: none`,
    /// into [`StyleMap::svg_hidden`].
    fn style_hidden_svg(
        &mut self,
        doc: &Document,
        top: Hidden,
        root_font: f32,
        ctx: &MediaContext,
        state: &ElementState,
        map: &mut StyleMap,
    ) {
        let mut stack = vec![top];
        while let Some(h) = stack.pop() {
            if h.depth >= MAX_RENDER_DEPTH {
                continue;
            }
            let item = items_inside(&h.style, h.item);
            for k in doc.element_children(h.el) {
                let Some(e) = doc.element(k) else { continue };
                if e.ns != cs_dom::Namespace::Svg || map.svg_hidden.len() >= MAX_SVG_HIDDEN {
                    continue;
                }
                crate::stats::element_styled();
                let style = self
                    .compute_element(
                        doc, k, &h.style, root_font, ctx, state, map, &h.filter, item,
                    )
                    .own;
                map.svg_hidden.insert(k, style.clone());
                stack.push(Hidden {
                    el: k,
                    style,
                    depth: h.depth + 1,
                    filter: h.filter.with(e),
                    item,
                });
            }
        }
    }

    fn inline_decls(&mut self, s: &str) -> Arc<Vec<Declaration>> {
        if let Some(d) = self.inline_cache.get(s) {
            return d.clone();
        }
        let mut decls = parse_inline_style(s);
        if self.quirks {
            crate::quirks::fix(&mut decls);
        }
        let d = Arc::new(decls);
        if self.inline_cache.len() > 4096 {
            self.inline_cache.clear();
        }
        self.inline_cache.insert(s.to_string(), d.clone());
        d
    }

    #[allow(clippy::too_many_arguments)]
    fn compute_element(
        &mut self,
        doc: &Document,
        el: NodeId,
        parent: &Arc<ComputedStyle>,
        root_font: f32,
        ctx: &MediaContext,
        state: &ElementState,
        map: &StyleMap,
        above_filter: &AncestorFilter,
        item: bool,
    ) -> Styled {
        let Some(e) = doc.element(el) else {
            return Styled {
                own: Arc::new(ComputedStyle::inherit_from(parent)),
                before: None,
                after: None,
            };
        };
        let inline = e.attr("style").map(|s| self.inline_decls(s));
        let compiled = &self.compiled.as_ref().unwrap().1;
        // the rules that could apply, by where they come from
        let mut sources = vec![Source {
            rules: compiled,
            id: 0,
            cands: candidates(compiled, &compiled.index, e, self.quirks, above_filter),
            depth: 0,
            host: None,
            ua_only: false,
        }];
        let mut depth = 0;
        if doc.has_shadows() {
            let what = (compiled, &self.shadows, self.quirks);
            depth = shadow_sources(what, doc, el, e, above_filter, &mut sources);
        }
        crate::stats::add_selectors_tried(sources.iter().map(|s| s.cands.len()).sum());
        struct Matched {
            rank: u8,
            context: u32,
            layer: u32,
            specificity: (u32, u32, u32),
            proximity: u32,
            order: u32,
            decls: Arc<Vec<Declaration>>,
            pseudo: Option<PseudoElement>,
            cond: Option<Arc<Cond>>,
        }
        // the ancestors queried by a rule for the element itself
        let above = Containers {
            sizes: &self.container_sizes,
            doc,
            map,
            own: None,
            first: doc.flat_parent(el),
            root_font,
            ctx,
        };
        let mut matched: Vec<Matched> = Vec::new();
        let mut rules = Vec::new();
        for source in &sources {
            state.host.set(source.host);
            for &i in &source.cands {
                let r = &source.rules.rules[i as usize];
                let ua = r.origin == Origin::UserAgent;
                if source.ua_only && !ua {
                    continue;
                }
                let cond = r.cond.as_deref();
                let Some(proximity) = rule_matches(r.selector(), cond, doc, el, state) else {
                    continue;
                };
                if r.selector().pseudo_element.is_none() && !above.satisfy(cond) {
                    continue;
                }
                rules.push((source.id as u64) << 40 | (source.depth as u64) << 32 | i as u64);
                matched.push(Matched {
                    rank: if ua { rank::USER_AGENT } else { rank::AUTHOR },
                    context: if ua { 0 } else { source.depth },
                    layer: if ua { 0 } else { r.layer },
                    specificity: r.selector().specificity,
                    proximity,
                    order: r.order,
                    decls: r.decls.clone(),
                    pseudo: r.selector().pseudo_element,
                    cond: r.cond.clone(),
                });
            }
        }
        state.host.set(None);
        let mut units = UnitCtx {
            root_font_size: root_font,
            vw: ctx.width,
            vh: ctx.height,
            ..Default::default()
        };
        (units.cqw, units.cqh) = above.unit_sizes();
        let own = |rank: u8, decls: Arc<Vec<Declaration>>| Matched {
            rank,
            context: depth,
            layer: 0,
            specificity: (0, 0, 0),
            proximity: 0,
            order: 0,
            decls,
            pseudo: None,
            cond: None,
        };
        let hints = presentational_hints(doc, el);
        // replaced elements and others never generate content
        let generates = !matches!(
            e.name.as_str(),
            "img" | "input" | "br" | "hr" | "textarea" | "select" | "iframe" | "video" | "canvas"
        );
        // `@container` and `@scope` rules depend on more than the key has,
        // as do elements that are animating
        let animating = self.play.has(el);
        let shareable = !animating && matched.iter().all(|m| m.cond.is_none());
        let key = shareable.then(|| StyleKey {
            parent: Arc::as_ptr(parent),
            inline: inline.as_ref().map(Arc::as_ptr),
            rules,
            hints: hints.clone(),
            units: [root_font, units.cqw, units.cqh].map(f32::to_bits),
            generates,
            item,
        });
        if let Some(s) = key.as_ref().and_then(|k| self.shared.get_mut(k)) {
            s.pass = self.pass;
            return s.styled.clone();
        }
        let inline_kept = inline.clone();
        if !hints.is_empty() {
            matched.push(own(rank::HINT, Arc::new(parse_inline_style(&hints))));
        }
        if let Some(d) = inline {
            matched.push(own(rank::INLINE, d));
        }
        // expand to individual declarations with importance ranks
        let hits_of = |which: Option<PseudoElement>, conds: Option<&Containers>| {
            let mut hits: Vec<Hit> = Vec::new();
            for m in matched.iter().filter(|m| m.pseudo == which) {
                if conds.is_some_and(|c| !c.satisfy(m.cond.as_deref())) {
                    continue;
                }
                hits.extend(m.decls.iter().map(|decl| {
                    let (rank, layer) = match (decl.important, m.rank) {
                        (false, r) => (r, m.layer),
                        (true, rank::USER_AGENT) => (rank::USER_AGENT_IMPORTANT, 0),
                        (true, rank::INLINE) => (rank::INLINE_IMPORTANT, 0),
                        (true, _) => (rank::AUTHOR_IMPORTANT, u32::MAX - m.layer),
                    };
                    let context = if decl.important {
                        m.context
                    } else {
                        u32::MAX - m.context
                    };
                    Hit {
                        rank,
                        context,
                        layer,
                        specificity: m.specificity,
                        proximity: m.proximity,
                        order: m.order,
                        decl,
                    }
                }));
            }
            hits.sort_by_key(|h| (h.level(), h.specificity, h.proximity, h.order));
            hits
        };
        // the animations of the element's own shadow tree come first
        let trees = self.shadows.keyframe_trees(doc, el);
        let play = &self.play;
        let effects = |which| play.on.then(|| play.effects.get(&(el, which)));
        let mut targets = Vec::new();
        let (mut style, target) =
            compiled.style_from(hits_of(None, None), parent, &units, trees, effects(None));
        if let Some(mut t) = target {
            if item {
                t.display = t.display.blockify();
            }
            targets.push(((el, None), Arc::new(t)));
        }
        if item {
            style.display = style.display.blockify();
        }
        if !Arc::ptr_eq(&style.custom.0, &parent.custom.0) {
            match self.customs.get(&el) {
                Some(old) if *old == style.custom => style.custom = old.clone(),
                _ => {
                    self.customs.insert(el, style.custom.clone());
                }
            }
        }
        crate::stats::style_built();
        // generated content
        let mut pseudo = |which: PseudoElement| -> Option<ComputedStyle> {
            if !generates || !matched.iter().any(|m| m.pseudo == Some(which)) {
                return None;
            }
            // the element itself can be the container
            let around = Containers {
                own: Some((el, &style)),
                first: Some(el),
                ..above
            };
            let hits = hits_of(Some(which), Some(&around));
            if hits.is_empty() {
                return None;
            }
            let mut units = units;
            (units.cqw, units.cqh) = around.unit_sizes();
            let (ps, target) =
                compiled.style_from(hits, &style, &units, trees, effects(Some(which)));
            if let Some(t) = target {
                targets.push(((el, Some(which)), Arc::new(t)));
            }
            match &ps.content {
                crate::style::Content::Items(v)
                    if !v.is_empty() || ps.display != Display::Inline => {}
                _ => return None,
            }
            (ps.display != Display::None).then_some(ps)
        };
        let before = pseudo(PseudoElement::Before).map(Arc::new);
        let after = pseudo(PseudoElement::After).map(Arc::new);
        let styled = Styled {
            own: Arc::new(style),
            before,
            after,
        };
        self.play.targets.extend(targets);
        if let Some(key) = key {
            let entry = Shared {
                styled: styled.clone(),
                pass: self.pass,
                _parent: parent.clone(),
                _inline: inline_kept,
            };
            self.shared.insert(key, entry);
        }
        styled
    }
}

/// The elements that match a rule that only one of `old` and `new` has, or
/// use such `@keyframes`. `Err`: the rest differs too.
fn rules_reach(
    old: &Compiled,
    new: &Compiled,
    quirks: bool,
    doc: &Document,
    state: &ElementState,
    map: &StyleMap,
) -> Result<Vec<NodeId>, &'static str> {
    if old.registered != new.registered {
        return Err("other @property rules");
    }
    let name = |r: &CompiledRule| (r.source, r.which);
    let names = |c: &Compiled| c.rules.iter().map(name).collect::<HashSet<_>>();
    let (was, is) = (names(old), names(new));
    // those in both must stand in the same order
    let place = |r: &CompiledRule| (name(r), r.layer);
    let kept = |c: &Compiled, other: &HashSet<_>| -> Vec<_> {
        let mut both: Vec<_> = c.rules.iter().collect();
        both.retain(|r| other.contains(&name(r)));
        both.lean_sort_by_key(|r| r.order);
        both.into_iter().map(place).collect()
    };
    if kept(old, &is) != kept(new, &was) {
        return Err("other places of the rules");
    }
    let sides = [(old, &is), (new, &was)];
    for (c, other) in sides {
        let lone = |i: &u32| !other.contains(&name(&c.rules[*i as usize]));
        let scoped = |r: &CompiledRule| r.cond.as_deref().is_some_and(Cond::is_scoped);
        if c.part.iter().any(lone) || c.rules.iter().any(scoped) {
            return Err("rules with other scopes");
        }
    }
    let mut out = Vec::new();
    if old.keyframes != new.keyframes {
        let differ = |n: &str| old.keyframes.get(n) != new.keyframes.get(n);
        out = animated(map, differ);
    }
    // the rules that only one of them has
    let mut lone = Vec::new();
    for (c, other) in sides {
        let mut index = Index::default();
        let apart: HashSet<u32> = [&c.host, &c.slotted]
            .into_iter()
            .flatten()
            .copied()
            .collect();
        let mut any = false;
        for (i, r) in (0..).zip(&c.rules) {
            if !other.contains(&name(r)) && !apart.contains(&i) {
                index.add(r.selector(), i, quirks);
                any = true;
            }
        }
        if any {
            lone.push((c, index));
        }
    }
    out.extend(matching(&lone, quirks, doc, state));
    Ok(out)
}

/// The elements with an animation whose name is `one`.
fn animated(map: &StyleMap, one: impl Fn(&str) -> bool) -> Vec<NodeId> {
    let uses = |s: &ComputedStyle| {
        let animations = s.motion().animations();
        let mut names = animations.iter().filter_map(|a| a.name.as_deref());
        names.any(&one)
    };
    let all = (0..map.styles.len() as u32).map(NodeId);
    all.filter(|n| {
        let own = map.get(*n).or_else(|| map.svg_hidden.get(n));
        let around = [map.before.get(n), map.after.get(n)];
        let styles = own.into_iter().chain(around.into_iter().flatten());
        styles.into_iter().any(|s| uses(s))
    })
    .collect()
}

/// The elements that match a rule in one of the indices.
fn matching(
    rules: &[(&Compiled, Index)],
    quirks: bool,
    doc: &Document,
    state: &ElementState,
) -> Vec<NodeId> {
    let mut out = Vec::new();
    if rules.iter().all(|(_, i)| i.is_empty()) {
        return out;
    }
    let mut stack: Vec<_> = doc.document_element().into_iter().collect();
    let mut filters = vec![AncestorFilter::default(); stack.len()];
    while let (Some(n), Some(filter)) = (stack.pop(), filters.pop()) {
        let Some(e) = doc.element(n) else { continue };
        let hit = rules.iter().any(|(c, index)| {
            let mut found = candidates(c, index, e, quirks, &filter).into_iter();
            found.any(|i| matches(c.rules[i as usize].selector(), doc, n, state))
        });
        if hit {
            out.push(n);
        }
        let inside = filter.with(e);
        for k in doc.element_children(n) {
            stack.push(k);
            filters.push(inside);
        }
    }
    out
}

/// Add to `sources` the rules of shadow trees that could apply to `el`, and
/// return how many shadow roots it is in.
fn shadow_sources<'a>(
    (document, shadows, quirks): (&'a Compiled, &'a Shadows, bool),
    doc: &Document,
    el: NodeId,
    e: &ElementData,
    filter: &AncestorFilter,
    sources: &mut Vec<Source<'a>>,
) -> u32 {
    // how deep the tree under `root` is
    let depth_of = |root: Option<NodeId>| {
        std::iter::successors(root, |&r| doc.containing_shadow_root(doc.shadow_host(r)?)).count()
            as u32
    };
    let tree = doc.containing_shadow_root(el);
    let depth = depth_of(tree);
    // the rules of `root`'s scope that `pick` takes from them
    let add =
        |sources: &mut Vec<Source<'a>>, root: NodeId, pick: &dyn Fn(&Compiled) -> Vec<u32>| {
            let Some(scope) = shadows.roots.get(&root) else {
                return;
            };
            let cands = pick(&scope.rules);
            if !cands.is_empty() {
                sources.push(Source {
                    rules: &scope.rules,
                    id: scope.id,
                    cands,
                    depth: depth_of(Some(root)),
                    host: doc.shadow_host(root),
                    ua_only: false,
                });
            }
        };
    // the sheets of its own tree
    if let Some(root) = tree {
        add(sources, root, &|c| {
            candidates(c, &c.index, e, quirks, filter)
        });
    }
    // `:host` in its shadow tree's sheets
    if let Some(root) = doc.shadow_root(el) {
        add(sources, root, &|c| c.host.clone());
    }
    // `::slotted()` in the sheets of the trees it is slotted into
    let mut slot = doc.assigned_slot(el);
    while let Some(s) = slot {
        if let Some(root) = doc.containing_shadow_root(s) {
            add(sources, root, &|c| c.slotted.clone());
        }
        slot = doc.assigned_slot(s);
    }
    // `::part()` from the trees around
    if tree.is_some() && e.attr("part").is_some() {
        let parts = |c: &Compiled| c.part.clone();
        if let Some(root) = tree {
            add(sources, root, &parts);
        }
        let mut inner = tree;
        while let Some(host) = inner.and_then(|r| doc.shadow_host(r)) {
            inner = doc.containing_shadow_root(host);
            match inner {
                Some(root) => add(sources, root, &parts),
                None => sources.push(Source {
                    rules: document,
                    id: 0,
                    cands: parts(document),
                    depth: 0,
                    host: None,
                    ua_only: false,
                }),
            }
            if doc.attr(host, "exportparts").is_none() {
                break;
            }
        }
    }
    // the document's sheets stay out of shadow trees
    if tree.is_some() {
        sources[0].ua_only = true;
    }
    depth
}

/// Rules that could apply to an element, from one list of sheets.
struct Source<'a> {
    rules: &'a Compiled,
    /// The list's (0 is the document's).
    id: u32,
    cands: Vec<u32>,
    /// How many shadow roots the sheets are in.
    depth: u32,
    /// The host of their shadow tree.
    host: Option<NodeId>,
    ua_only: bool,
}

/// The rules of `compiled` that `index` has filed under something `e` has.
fn candidates(
    compiled: &Compiled,
    index: &Index,
    e: &ElementData,
    quirks: bool,
    above_filter: &AncestorFilter,
) -> Vec<u32> {
    let by_class = e
        .classes
        .iter()
        .filter_map(|c| index.by_class.get(&*fold(quirks, c)));
    let by_attr = match index.by_attr.is_empty() {
        true => &[][..],
        false => &e.attrs[..],
    }
    .iter()
    .filter_map(|a| index.by_attr.get(&*a.name));
    let mut cands: Vec<u32> = [
        Some(&index.universal),
        index.by_tag.get(&e.name),
        e.id().and_then(|id| index.by_id.get(&*fold(quirks, id))),
    ]
    .into_iter()
    .flatten()
    .chain(by_class)
    .chain(by_attr)
    .flatten()
    .copied()
    .filter(|&i| above_filter.may_have(compiled.rules[i as usize].needs()))
    .collect();
    cands.sort_unstable();
    cands.dedup();
    cands
}

/// Are the boxes in an element with style `s` flex or grid items? `item`: is
/// its own.
fn items_inside(s: &ComputedStyle, item: bool) -> bool {
    match s.display {
        Display::Contents => item,
        Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid => true,
        _ => false,
    }
}

/// A class or ID to look rules up by: they match in any case in quirks mode.
fn fold(quirks: bool, name: &str) -> Cow<'_, str> {
    match quirks {
        true => name.to_ascii_lowercase().into(),
        false => name.into(),
    }
}

/// The compounds an element must match one of, to look a rule up by:
/// `:is(ul, ol)` is found under `ul` and `ol`.
fn bucket_keys(key: &Compound) -> Vec<&Compound> {
    if key.id.is_none() && key.classes.is_empty() && key.tag.is_none() {
        for p in &key.pseudos {
            if let PseudoClass::Is(list) | PseudoClass::Where(list) = p {
                return list.iter().flat_map(|s| bucket_keys(s.key())).collect();
            }
        }
    }
    vec![key]
}

/// The tags, classes and ids of an element's ancestors, as a Bloom filter:
/// most `.nav a` rules are ruled out without looking at the ancestors.
#[derive(Clone, Copy, Default)]
struct AncestorFilter([u64; 8]);

impl AncestorFilter {
    /// The filter for the children of an element.
    fn with(mut self, e: &ElementData) -> AncestorFilter {
        self.add(name_hash('<', &e.name));
        for c in &e.classes {
            self.add(name_hash('.', c));
        }
        if let Some(id) = e.id() {
            self.add(name_hash('#', id));
        }
        self
    }

    fn add(&mut self, h: u32) {
        self.0[(h >> 6) as usize & 7] |= 1 << (h & 63);
    }

    /// False when an ancestor that `needs` asks for is certainly missing.
    fn may_have(&self, needs: &[u32]) -> bool {
        needs
            .iter()
            .all(|h| self.0[(h >> 6) as usize & 7] & (1 << (h & 63)) != 0)
    }
}

/// FNV-1a, ignoring case (tags compare that way outside HTML).
pub(crate) fn name_hash(kind: char, name: &str) -> u32 {
    let h = name.bytes().fold(0x811C_9DC5 ^ kind as u32, |h, b| {
        (h ^ b.to_ascii_lowercase() as u32).wrapping_mul(0x0100_0193)
    });
    h ^ (h >> 15)
}

fn ancestor_needs(s: &Selector) -> Vec<u32> {
    let mut out = Vec::new();
    for w in s.parts.windows(2) {
        // a sibling is no ancestor, but what is left of it is
        if matches!(w[0].1, Combinator::Descendant | Combinator::Child) {
            let c = &w[1].0;
            out.extend(c.tag.iter().map(|t| name_hash('<', t)));
            out.extend(c.classes.iter().map(|c| name_hash('.', c)));
            out.extend(c.id.iter().map(|i| name_hash('#', i)));
        }
    }
    out
}

/// Does the rule's selector match `el` within its `@scope`s? Returns the
/// scope proximity (see [`Hit::proximity`]).
fn rule_matches(
    sel: &Selector,
    cond: Option<&Cond>,
    doc: &Document,
    el: NodeId,
    state: &ElementState,
) -> Option<u32> {
    if !cond.is_some_and(Cond::is_scoped) {
        return matches(sel, doc, el, state).then_some(0);
    }
    let mut found = None;
    in_scope(cond, doc, el, state, &mut |hops| {
        if matches(sel, doc, el, state) {
            found = Some(u32::MAX - hops);
        }
        found.is_some()
    });
    state.scope.set(None);
    found
}

/// Call `f` for each scoping root `el` is in scope of, nearest first, with
/// `:scope` set to that root, until it returns true. Without a scope, `f`
/// is called once.
fn in_scope(
    cond: Option<&Cond>,
    doc: &Document,
    el: NodeId,
    state: &ElementState,
    f: &mut dyn FnMut(u32) -> bool,
) -> bool {
    let mut c = cond;
    let (start, end, implicit, outer) = loop {
        let Some(k) = c else {
            state.scope.set(None);
            return f(0);
        };
        if let CondKind::Scope {
            start,
            end,
            implicit,
        } = &k.kind
        {
            break (start, end, *implicit, k.outer.as_deref());
        }
        c = k.outer.as_deref();
    };
    let chain = || {
        std::iter::once(el)
            .chain(doc.ancestors(el))
            .filter(|&n| doc.is_element(n))
    };
    for (hops, root) in chain().enumerate() {
        let is_root = in_scope(outer, doc, root, state, &mut |_| match start {
            Some(list) => matches_any(list, doc, root, state),
            None => match implicit {
                Some(i) => i == root,
                // the root of a document or of a shadow tree
                None => doc
                    .parent(root)
                    .is_some_and(|p| p == doc.root() || doc.shadow_host(p).is_some()),
            },
        });
        if !is_root {
            continue;
        }
        state.scope.set(Some(root));
        let limited = end.as_ref().is_some_and(|list| {
            chain()
                .take(hops + 1)
                .any(|n| matches_any(list, doc, n, state))
        });
        if !limited && f(hops as u32) {
            return true;
        }
    }
    false
}

/// What the rules for the content of `s` can depend on, if it is a query
/// container.
fn container(s: &ComputedStyle) -> Option<(ContainerType, &Option<Arc<Vec<String>>>, f32)> {
    let is = s.container_type != ContainerType::Normal || s.container_names.is_some();
    is.then_some((s.container_type, &s.container_names, s.font_size))
}

impl Cond {
    fn is_scoped(&self) -> bool {
        matches!(self.kind, CondKind::Scope { .. })
            || self.outer.as_ref().is_some_and(|o| o.is_scoped())
    }
}

/// The query containers around an element.
struct Containers<'a> {
    sizes: &'a HashMap<NodeId, (f32, f32)>,
    doc: &'a Document,
    map: &'a StyleMap,
    /// A pseudo-element's own element, which has no entry in `map` yet.
    own: Option<(NodeId, &'a ComputedStyle)>,
    /// The nearest candidate.
    first: Option<NodeId>,
    root_font: f32,
    ctx: &'a MediaContext,
}

impl Containers<'_> {
    /// The nearest element for which `ok` holds, and its style.
    fn find(&self, ok: impl Fn(&ComputedStyle) -> bool) -> Option<(NodeId, &ComputedStyle)> {
        let mut cur = self.first;
        while let Some(n) = cur {
            let style = match self.own {
                Some((o, s)) if o == n => Some(s),
                _ => self.map.get(n).map(|s| &**s),
            };
            if let Some(s) = style.filter(|s| ok(s)) {
                return Some((n, s));
            }
            cur = self.doc.flat_parent(n);
        }
        None
    }

    /// Do all the `@container` rules in `cond` hold?
    fn satisfy(&self, mut cond: Option<&Cond>) -> bool {
        while let Some(c) = cond {
            cond = c.outer.as_deref();
            let CondKind::Container {
                name,
                query,
                inline,
                block,
            } = &c.kind
            else {
                continue;
            };
            let found = self.find(|s| {
                let named = name
                    .as_ref()
                    .is_none_or(|n| s.container_names.as_ref().is_some_and(|l| l.contains(n)));
                named
                    && (!inline || s.container_type != ContainerType::Normal)
                    && (!block || s.container_type == ContainerType::Size)
            });
            let Some((node, s)) = found else {
                return false;
            };
            if query.is_empty() {
                continue;
            }
            let size = match self.sizes.get(&node) {
                Some(size) => *size,
                None if *inline || *block => return false,
                None => (0.0, 0.0),
            };
            let units = UnitCtx {
                font_size: s.font_size,
                root_font_size: self.root_font,
                vw: self.ctx.width,
                vh: self.ctx.height,
                ..Default::default()
            };
            if !media::evaluate_container(query, size, units, &|q| style_query(q, s)) {
                return false;
            }
        }
        true
    }

    /// What `100cqw` and `100cqh` are.
    fn unit_sizes(&self) -> (f32, f32) {
        let viewport = (self.ctx.width, self.ctx.height);
        if self.sizes.is_empty() {
            return viewport;
        }
        let size = |t: fn(ContainerType) -> bool| {
            let (n, _) = self.find(|s| t(s.container_type))?;
            self.sizes.get(&n)
        };
        (
            size(|t| t != ContainerType::Normal).map_or(viewport.0, |s| s.0),
            size(|t| t == ContainerType::Size).map_or(viewport.1, |s| s.1),
        )
    }
}

/// `style(--name)` or `style(--name: value)` (other properties: false).
fn style_query(q: &[Cv], s: &ComputedStyle) -> bool {
    let items: Vec<&Cv> = q.iter().filter(|c| !c.is_ws()).collect();
    let Some(name) = items.first().and_then(|c| c.ident()) else {
        return false;
    };
    let Some(have) = s.custom.get(name) else {
        return false;
    };
    match items.get(1) {
        None => true,
        Some(Cv::Tok(Token::Colon)) => {
            let want: Vec<Cv> = items[2..].iter().map(|c| (*c).clone()).collect();
            let want = substitute(&want, &s.custom).unwrap_or_default();
            have.iter().filter(|c| !c.is_ws()).eq(want.iter())
        }
        _ => false,
    }
}

/// Do `rules` only add to what other sheets say, whichever they are?
fn insertable(rules: &[Rule]) -> bool {
    rules.iter().all(|r| match r {
        Rule::Style { .. } | Rule::Keyframes(_) | Rule::Import { .. } | Rule::Other => true,
        Rule::Media { rules, .. }
        | Rule::Supports { rules, .. }
        | Rule::Container { rules, .. } => insertable(rules),
        Rule::LayerOrder(_) | Rule::Layer { .. } | Rule::Scope { .. } | Rule::Property { .. } => {
            false
        }
    })
}

/// Collects the rules that apply in a media context.
struct Walk<'a> {
    ctx: &'a MediaContext,
    /// `CompiledRule::layer` is a node of `layers` at first.
    out: Compiled,
    layers: Layers,
    keyframes: Vec<(u32, Arc<Keyframes>)>,
    order: u32,
    origin: Origin,
    scope_root: Option<NodeId>,
    quirks: bool,
}

impl<'a> Walk<'a> {
    fn new(ctx: &'a MediaContext, quirks: bool) -> Walk<'a> {
        Walk {
            ctx,
            out: Compiled::default(),
            layers: Layers(vec![(None, Vec::new())]),
            keyframes: Vec::new(),
            order: 0,
            origin: Origin::UserAgent,
            scope_root: None,
            quirks,
        }
    }

    /// The rules walked, with their layers ranked.
    fn finish(self) -> Compiled {
        let ranks = self.layers.ranks();
        let mut c = self.out;
        c.top_layer = ranks[0];
        for r in &mut c.rules {
            r.layer = ranks[r.layer as usize];
        }
        // the last @keyframes of the highest layer wins
        let mut keyframes = self.keyframes;
        keyframes.lean_sort_by_key(|(layer, _)| ranks[*layer as usize]);
        for (_, k) in keyframes {
            c.keyframes.insert(k.name.clone(), k);
        }
        c
    }

    fn rules(&mut self, rules: &[Rule], layer: u32, cond: Option<&Arc<Cond>>) {
        for r in rules {
            match r {
                Rule::Style {
                    prelude,
                    decls,
                    selectors,
                } => self.style((prelude, selectors), decls, layer, cond),
                Rule::Media { query, rules } => {
                    if media::evaluate(query, self.ctx) {
                        self.rules(rules, layer, cond);
                    }
                }
                Rule::Supports { condition, rules } => {
                    if supports_condition(condition) {
                        self.rules(rules, layer, cond);
                    }
                }
                Rule::LayerOrder(names) => {
                    for n in names {
                        self.layers.path(layer, n);
                    }
                }
                Rule::Layer { name, rules } => {
                    let layer = match name {
                        Some(n) => self.layers.path(layer, n),
                        None => self.layers.child(layer, None),
                    };
                    self.rules(rules, layer, cond);
                }
                Rule::Container { name, query, rules } => {
                    let (inline, block) = media::container_axes(query);
                    self.out.style_queries |= media::queries_style(query);
                    let kind = CondKind::Container {
                        name: name.clone(),
                        query: query.clone(),
                        inline,
                        block,
                    };
                    self.conditional(kind, rules, layer, cond);
                }
                Rule::Scope { start, end, rules } => {
                    let start = match start {
                        Some(s) => match parse_selector_list(s) {
                            Some(l) => Some(l),
                            None => continue,
                        },
                        None => None,
                    };
                    let end = match end {
                        Some(s) => match parse_scoped_list(s) {
                            Some(l) => Some(l),
                            None => continue,
                        },
                        None => None,
                    };
                    for s in start.iter().chain(&end).flatten() {
                        self.out.features.add_scope(s);
                    }
                    let kind = CondKind::Scope {
                        start,
                        end,
                        implicit: self.scope_root,
                    };
                    self.conditional(kind, rules, layer, cond);
                }
                Rule::Keyframes(k) => self.keyframes.push((layer, Arc::new(k.clone()))),
                Rule::Property {
                    name,
                    inherits,
                    initial,
                } => {
                    let r = Registered {
                        inherits: *inherits,
                        initial: initial.as_deref().map(Into::into),
                    };
                    self.out.registered.insert(name.clone(), r);
                }
                Rule::Import { .. } | Rule::Other => {}
            }
        }
    }

    fn conditional(
        &mut self,
        kind: CondKind,
        rules: &[Rule],
        layer: u32,
        outer: Option<&Arc<Cond>>,
    ) {
        let cond = Arc::new(Cond {
            outer: outer.cloned(),
            kind,
        });
        self.rules(rules, layer, Some(&cond));
    }

    fn style(
        &mut self,
        (prelude, parsed): (&[Cv], &ParsedOnce),
        decls: &Arc<Vec<Declaration>>,
        layer: u32,
        cond: Option<&Arc<Cond>>,
    ) {
        if decls.is_empty() {
            return;
        }
        let selectors = if cond.is_some_and(|c| c.is_scoped()) {
            rule_selectors(parse_scoped_list(prelude))
        } else {
            let parse = || rule_selectors(parse_selector_list(prelude));
            parsed.0.get_or_init(parse).clone()
        };
        let source = Arc::as_ptr(decls) as usize;
        let mut decls = decls.clone();
        let quirks = self.quirks && self.origin == Origin::Author;
        if quirks {
            crate::quirks::fix(Arc::<Vec<Declaration>>::make_mut(&mut decls));
        }
        let c = &mut self.out;
        for (which, RuleSelector { selector: s, .. }) in selectors.iter().enumerate() {
            let idx = c.rules.len() as u32;
            let is_host =
                |p: &PseudoClass| matches!(p, PseudoClass::Host(_) | PseudoClass::HostContext(_));
            let apart = match s.parts[0].1 {
                Combinator::Slot => Some(&mut c.slotted),
                Combinator::Part => Some(&mut c.part),
                _ if s.key().pseudos.iter().any(is_host) => Some(&mut c.host),
                _ => None,
            };
            match apart {
                Some(list) => list.push(idx),
                None => c.index.add(s, idx, self.quirks),
            }
            c.features.add(s);
            c.rules.push(CompiledRule {
                selectors: selectors.clone(),
                which: which as u32,
                source,
                decls: decls.clone(),
                origin: self.origin,
                layer,
                order: self.order,
                cond: cond.cloned(),
            });
            self.order += 1;
        }
    }
}

pub fn supports_condition(cond: &[Cv]) -> bool {
    media::supports(cond, &accepts)
}

impl Compiled {
    /// The style `hits` (in cascade order) give an element or
    /// pseudo-element. `playing`: what its animations and transitions do
    /// now; when nothing plays yet, animations are shown at rest. With
    /// transitions, also returns the style they lead to.
    fn style_from(
        &self,
        hits: Vec<Hit>,
        parent: &ComputedStyle,
        base: &UnitCtx,
        trees: Trees,
        playing: Option<Option<&Effects>>,
    ) -> (ComputedStyle, Option<ComputedStyle>) {
        let mut style = ComputedStyle::inherit_from(parent);
        self.apply_decls(&mut style, parent, &hits, base);
        if let Some(effects) = playing {
            let target = effects.and_then(|fx| self.play(&mut style, parent, &hits, base, fx));
            return (style, target);
        }
        let frames = self.resting_frames(&style, trees);
        if !frames.is_empty() {
            let mut hits: Vec<Hit> = hits.clone();
            let at = hits.partition_point(|h| h.rank < rank::ANIMATION);
            let animated = frames
                .iter()
                .flat_map(|d| d.iter())
                .filter(|d| !crate::effects::handles_motion(crate::effects::unprefixed(&d.name)));
            hits.splice(
                at..at,
                animated.map(|decl| Hit {
                    rank: rank::ANIMATION,
                    context: 0,
                    layer: 0,
                    specificity: (0, 0, 0),
                    proximity: 0,
                    order: 0,
                    decl,
                }),
            );
            style = ComputedStyle::inherit_from(parent);
            self.apply_decls(&mut style, parent, &hits, base);
        }
        (style, None)
    }

    /// The `@keyframes` called `name` of these rules, the document's, or of
    /// the shadow trees around an element.
    fn find_keyframes<'a>(
        &'a self,
        [local, hosted]: Trees<'a>,
        name: &str,
    ) -> Option<&'a Arc<Keyframes>> {
        let local = local.and_then(|c| c.keyframes.get(name));
        local
            .or_else(|| self.keyframes.get(name))
            .or_else(|| hosted?.keyframes.get(name))
    }

    /// The keyframe declarations the element's animations come to rest at
    /// (nothing plays yet). Between two keyframes, the earlier one counts.
    fn resting_frames(&self, style: &ComputedStyle, trees: Trees) -> Vec<Arc<Vec<Declaration>>> {
        let mut out = Vec::new();
        let mut all = trees.iter().flatten().copied().chain([self]);
        let none = all.all(|c| c.keyframes.is_empty());
        if none || !style.motion().is_animated() {
            return out;
        }
        for a in style.motion().animations() {
            let k = a
                .name
                .as_deref()
                .and_then(|n| self.find_keyframes(trees, n));
            let (Some(k), Some(p)) = (k, a.resting_progress()) else {
                continue;
            };
            let mut frames: Vec<&(f32, Arc<Vec<Declaration>>)> = k
                .frames
                .iter()
                // at either end only that keyframe has a say: what others
                // set goes back to the element's own value there
                .filter(|(o, _)| {
                    if p == 0.0 || p == 1.0 {
                        *o == p
                    } else {
                        *o <= p
                    }
                })
                .collect();
            frames.lean_sort_by(|a, b| a.0.total_cmp(&b.0));
            out.extend(frames.into_iter().map(|(_, d)| d.clone()));
        }
        out
    }

    /// The custom properties of an element.
    fn custom_properties(&self, parent: &ComputedStyle, hits: &[Hit]) -> Customs {
        let from_parent = |n: &str| -> Option<&Arc<[Cv]>> {
            match self.registered.get(n) {
                Some(r) if !r.inherits => r.initial.as_ref(),
                Some(r) => parent.custom.get(n).or(r.initial.as_ref()),
                None => parent.custom.get(n),
            }
        };
        let resets: Vec<&str> = self
            .registered
            .keys()
            .map(String::as_str)
            .filter(|n| from_parent(n) != parent.custom.get(*n))
            .collect();
        let customs = || hits.iter().filter(|h| h.decl.name.starts_with("--"));
        if resets.is_empty() && customs().next().is_none() {
            return parent.custom.clone();
        }
        let mut map = CustomMap::clone(&parent.custom);
        let set = |map: &mut CustomMap, n: &str, v: Option<Arc<[Cv]>>| match v {
            Some(v) => match map.get_mut(n) {
                Some(old) => *old = v,
                None => {
                    map.insert(n.into(), v);
                }
            },
            None => {
                map.remove(n);
            }
        };
        for n in resets {
            set(&mut map, n, from_parent(n).cloned());
        }
        let mut names: Vec<&str> = Vec::new();
        for (i, h) in hits.iter().enumerate() {
            let n = &h.decl.name;
            if !n.starts_with("--") {
                continue;
            }
            names.push(n);
            let v = match single_keyword(&h.decl.value) {
                Some("initial") => self.registered.get(n).and_then(|r| r.initial.clone()),
                Some("inherit") => parent.custom.get(n.as_str()).cloned(),
                Some("unset" | "revert") => from_parent(n).cloned(),
                Some("revert-layer") => {
                    let level = h.rolls_back_to().unwrap_or(h.level());
                    hits[..i]
                        .iter()
                        .rev()
                        .find(|o| o.decl.name == *n && o.level() < level)
                        .map(|o| o.decl.value.as_slice().into())
                        .or_else(|| from_parent(n).cloned())
                }
                _ => Some(h.decl.value.as_slice().into()),
            };
            set(&mut map, n, v);
        }
        // resolve var() references inside custom properties
        names.sort_unstable();
        names.dedup();
        if names
            .iter()
            .any(|n| map.get(*n).is_some_and(|v| has_var(v)))
        {
            let snapshot = map.clone();
            for n in names {
                if let Some(v) = snapshot.get(n).filter(|v| has_var(v)) {
                    let v = substitute(v, &snapshot)
                        .map(Arc::from)
                        .or_else(|| from_parent(n).cloned());
                    set(&mut map, n, v);
                }
            }
        }
        Customs(Arc::new(map))
    }

    /// Apply declarations in cascade order. `base` has the units that do
    /// not depend on the element.
    fn apply_decls<'a>(
        &self,
        style: &mut ComputedStyle,
        parent: &ComputedStyle,
        hits: &[Hit<'a>],
        base: &UnitCtx,
    ) {
        // 1. custom properties
        let custom = self.custom_properties(parent, hits);
        style.custom = custom.clone();
        let value_of = |d: &'a Declaration| -> Option<Cow<'a, [Cv]>> {
            if has_var(&d.value) {
                substitute(&d.value, &custom).map(Cow::Owned)
            } else {
                Some(Cow::Borrowed(&d.value))
            }
        };
        // 2. font-size first (em units in other properties depend on it)
        let u0 = UnitCtx {
            font_size: parent.font_size,
            x_height: x_height_ratio(&parent.font_family, parent.font_weight, parent.italic),
            ..*base
        };
        let mut below = (u8::MAX, 0, 0, 0);
        for h in hits.iter().rev() {
            let name = match h.decl.name.as_str() {
                n @ ("font-size" | "font") => n,
                "all" => "font-size",
                _ => continue,
            };
            if h.level() >= below {
                continue;
            }
            if let Some(b) = h.rolls_back_to() {
                below = b;
                continue;
            }
            let mut scratch = style.clone();
            if let Some(v) = value_of(h.decl) {
                if scratch.apply(name, &v, parent, &u0) {
                    style.font_size = scratch.font_size;
                    break;
                }
            }
        }
        // the direction too: it says which sides `start` and `end` are
        for h in hits.iter().filter(|h| h.decl.name == "direction") {
            if let Some(v) = value_of(h.decl) {
                style.apply("direction", &v, parent, &u0);
            }
        }
        // 2b. the font (`ex` depends on it, whatever the declaration order)
        let inherited_color = style.color;
        let mut font = Cow::Borrowed(&*style);
        for h in hits.iter().filter(|h| {
            matches!(
                h.decl.name.as_str(),
                "font" | "font-family" | "font-weight" | "font-style"
            )
        }) {
            if let Some(v) = value_of(h.decl) {
                font.to_mut().apply(&h.decl.name, &v, parent, &u0);
            }
        }
        let u = UnitCtx {
            font_size: style.font_size,
            x_height: x_height_ratio(&font.font_family, font.font_weight, font.italic),
            ..u0
        };
        // 2c. `color`, only when a colour function uses `currentcolor`
        let color = std::cell::OnceCell::new();
        let current = |name: &str| {
            if name == "color" {
                return parent.color;
            }
            *color.get_or_init(|| {
                let mut s = ComputedStyle {
                    color: inherited_color,
                    ..Default::default()
                };
                for h in hits.iter().filter(|h| h.decl.name == "color") {
                    if let Some(v) = value_of(h.decl) {
                        s.apply("color", &bind_current(&v, parent.color), parent, &u);
                    }
                }
                s.color
            })
        };
        // 3. everything in cascade order. `revert` and `revert-layer` go
        // back to the style as it was before an origin or layer
        let rolls_back = hits.iter().any(|h| h.rolls_back_to().is_some());
        let mut history: Vec<(Level, ComputedStyle)> = Vec::new();
        for h in hits {
            let name = h.decl.name.as_str();
            if name.starts_with("--") {
                continue;
            }
            if rolls_back {
                if history.last().is_none_or(|(l, _)| *l != h.level()) {
                    history.push((h.level(), style.clone()));
                }
                if let Some(to) = h.rolls_back_to() {
                    let then = history.iter().find(|(l, _)| *l >= to);
                    if let Some((_, then)) = then {
                        style.copy_property(name, then);
                        continue;
                    }
                }
            }
            if let Some(mut v) = value_of(h.decl) {
                if uses_current(&v) {
                    v = Cow::Owned(bind_current(&v, current(name)));
                }
                style.apply(name, &v, parent, &u);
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
        NodeData::Text(_) => doc.flat_parent(text).and_then(|p| styles.get(p)),
        _ => styles.get(text),
    }
}

#[cfg(test)]
mod tests;
