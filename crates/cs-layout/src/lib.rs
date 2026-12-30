//! # cs-layout — CSS layout from scratch
//!
//! Turns a DOM plus computed styles into a tree of positioned
//! [`Fragment`]s in CSS px:
//!
//! * [`boxes`]: the box tree (anonymous boxes, `display: contents`,
//!   generated content, replaced elements, list markers)
//! * `block`: block formatting contexts — width/height resolution, margin
//!   collapsing, floats and clearance, relative/absolute/fixed positioning
//! * `inline`: inline formatting contexts — white-space processing, line
//!   breaking, line boxes, `vertical-align`, `text-align` (incl. justify)
//! * `ellipsis`: `text-overflow: ellipsis` and `-webkit-line-clamp`
//! * `flex`: flexbox (direction, wrap, grow/shrink with freezing,
//!   justify/align, auto margins, gaps, order)
//! * `table`: tables (auto column widths from min/max content, colspan,
//!   rowspan, border-spacing, a simple collapsed-border model)
//! * `multicol`: multi-column layout, by cutting one tall column into pieces
//! * `intrinsic`: min-content / max-content widths
//! * `sticky`: `position: sticky`, applied after layout and on every scroll
//!
//! Layout runs in two phases. Normal flow produces fragments in coordinates
//! relative to their parent fragment; absolutely positioned boxes leave a
//! placeholder at their static position. After converting to document
//! coordinates, each absolutely positioned box is laid out against its
//! containing block and swapped in for its placeholder.

pub mod boxes;
pub mod fragment;
pub mod stats;

mod align;
mod block;
mod ellipsis;
mod flex;
mod grid;
mod inline;
mod intrinsic;
mod math;
mod multicol;
mod reuse;
mod sticky;
pub mod svg;
mod table;

use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use cs_css::style::Overflow;
use cs_css::transform::Mat;
use cs_css::{Color, ComputedStyle, StyleMap};
use cs_dom::{Document, NodeId};
use cs_font::{FontDb, FontSpec, LineMetrics, ShapedRun};

pub use boxes::{ImageState, LBox};
use fragment::Reused;
pub use fragment::{Control, DecoLine, Decoration, FragKind, Fragment, MeterZone, Rect, Xf};

/// The result of laying out a document.
#[derive(Clone, Debug)]
pub struct LayoutResult {
    /// The root element's fragment (document coordinates, CSS px).
    pub root: Option<Fragment>,
    /// Scrollable size of the document.
    pub width: f32,
    pub height: f32,
    /// Background of the canvas (propagated from the root or `<body>`).
    pub canvas_background: Color,
    /// The element whose background became the canvas background (its own
    /// background is not painted again).
    pub background_node: Option<NodeId>,
    /// What the viewport shows of the page (for `position: sticky`).
    view: Rect,
    kept: reuse::Kept,
}

/// What [`LayoutResult::scroll_info`] reports about a scroll container.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollInfo {
    pub offset: (f32, f32),
    /// The largest offsets in x and y.
    pub max: (f32, f32),
    /// Scrollable by the user (wheel, keys) in x and y: `auto` or `scroll`.
    pub user: (bool, bool),
    /// The padding box (unscrolled document coordinates).
    pub padding_box: Rect,
}

impl LayoutResult {
    pub fn empty() -> LayoutResult {
        LayoutResult {
            root: None,
            width: 0.0,
            height: 0.0,
            canvas_background: Color::WHITE,
            background_node: None,
            view: Rect::default(),
            kept: Default::default(),
        }
    }

    /// Tell the layout where the page is scrolled to: sticky boxes move.
    pub fn set_page_scroll(&mut self, x: f32, y: f32) {
        if (self.view.x, self.view.y) != (x, y) {
            (self.view.x, self.view.y) = (x, y);
            self.update_sticky();
        }
    }

    fn update_sticky(&mut self) {
        if let Some(r) = &mut self.root {
            sticky::update(r, self.view);
        }
    }

    /// The deepest node at document position (x, y).
    pub fn hit_test(&self, x: f32, y: f32, scroll_y: f32) -> Option<NodeId> {
        self.root.as_ref().and_then(|r| r.hit_test(x, y, scroll_y))
    }

    /// Document position (x, y) as a point in the content box of element `n`,
    /// back through scrolling and transforms; it may lie outside the box.
    pub fn point_in(&self, n: NodeId, x: f32, y: f32, scroll_y: f32) -> Option<(f32, f32)> {
        self.root.as_ref()?.point_in(n, x, y, scroll_y)
    }

    /// Visit every fragment.
    pub fn walk<'a>(&'a self, f: &mut dyn FnMut(&'a Fragment)) {
        if let Some(r) = &self.root {
            r.walk(f);
        }
    }

    /// Set the scroll offsets of scroll containers from `offsets` (by
    /// element), clamped to what each can scroll; the clamped values are
    /// written back, and entries for elements that are no longer scroll
    /// containers are dropped.
    pub fn apply_scroll(&mut self, offsets: &mut HashMap<NodeId, (f32, f32)>) {
        fn rec(
            f: &mut Fragment,
            offsets: &mut HashMap<NodeId, (f32, f32)>,
            seen: &mut Vec<NodeId>,
        ) {
            if let (Some(n), true) = (f.node, f.is_scroll_container()) {
                if let Some(o) = offsets.get_mut(&n) {
                    let (mx, my) = f.max_scroll();
                    *o = (o.0.clamp(0.0, mx), o.1.clamp(0.0, my));
                    f.scroll = *o;
                    seen.push(n);
                } else {
                    f.scroll = (0.0, 0.0);
                }
            }
            for c in &mut f.children {
                rec(c, offsets, seen);
            }
        }
        if offsets.is_empty() {
            return;
        }
        let mut seen = Vec::new();
        if let Some(r) = &mut self.root {
            rec(r, offsets, &mut seen);
        }
        offsets.retain(|n, _| seen.contains(n));
        self.update_sticky();
    }

    /// The scroll state of element `n` if it is a scroll container.
    pub fn scroll_info(&self, n: NodeId) -> Option<ScrollInfo> {
        let mut out = None;
        self.walk(&mut |f| {
            if out.is_none() && f.node == Some(n) && f.is_scroll_container() {
                out = Some(ScrollInfo {
                    offset: f.scroll,
                    max: f.max_scroll(),
                    user: f.user_scrollable(),
                    padding_box: f.padding_box(),
                });
            }
        });
        out
    }

    /// Bounding boxes of every element that produced fragments (text
    /// counts toward its parent element). The flag is true for boxes inside
    /// `position: fixed` (viewport coordinates).
    pub fn element_boxes(&self) -> HashMap<NodeId, (Rect, bool)> {
        let mut m: HashMap<NodeId, (Rect, bool)> = HashMap::new();
        // `acc` is the transform of the ancestors (a box inside a
        // transformed one is reported through it, as getBoundingClientRect
        // does); a box with a degenerate transform is empty
        fn rec(f: &Fragment, fixed: bool, acc: Option<Mat>, m: &mut HashMap<NodeId, (Rect, bool)>) {
            let fixed = fixed || f.fixed;
            let acc = match f.transform() {
                Xf::None => acc,
                Xf::Degenerate => Some(Mat {
                    a: 0.0,
                    b: 0.0,
                    c: 0.0,
                    d: 0.0,
                    ..acc.unwrap_or(Mat::IDENTITY)
                }),
                Xf::M(t) => Some(acc.map_or(t, |a| a.mul(&t))),
            };
            if let Some(n) = f.node {
                if !matches!(f.kind, FragKind::Marker { .. }) {
                    let r = match acc {
                        None => f.rect,
                        Some(a) => {
                            let (x0, y0, x1, y1) = a.bounds(f.rect.x, f.rect.y, f.rect.w, f.rect.h);
                            Rect::new(x0, y0, x1 - x0, y1 - y0)
                        }
                    };
                    m.entry(n)
                        .and_modify(|e| e.0 = e.0.union(&r))
                        .or_insert((r, fixed));
                }
            }
            // a scrolled box shows its children moved by minus its offset
            let cacc = if f.scroll != (0.0, 0.0) {
                Some(
                    acc.unwrap_or(Mat::IDENTITY)
                        .mul(&Mat::translate(-f.scroll.0, -f.scroll.1)),
                )
            } else {
                acc
            };
            for c in &f.children {
                rec(c, fixed, if c.fixed { acc } else { cacc }, m);
            }
        }
        if let Some(r) = &self.root {
            rec(r, false, None, &mut m);
        }
        m
    }
}

/// The font that text of style `s` asks for, at its CSS size.
pub fn font_spec(s: &ComputedStyle) -> FontSpec {
    FontSpec {
        families: (*s.font_family).clone(),
        size: s.font_size,
        weight: s.font_weight,
        italic: s.italic,
        features: Arc::new(s.font_features.all(s.letter_spacing != 0.0)),
    }
}

/// Font information for one computed style.
#[derive(Clone)]
pub(crate) struct FontInfo {
    pub key: u64,
    pub spec: Arc<FontSpec>,
    pub m: LineMetrics,
    /// Text mode: the height of a row ([`FontDb::grid_line`]).
    pub grid_line: Option<f32>,
}

pub(crate) struct AbsBox<'a> {
    pub b: &'a LBox,
    pub id: u32,
    /// Containing block element (None: initial containing block / viewport).
    pub cb: Option<NodeId>,
    /// Its containing block runs right to left.
    pub rtl: bool,
    pub at: AbsAt,
    /// Its containing block is only this part of the grid `cb` is.
    pub area: Option<grid::Area>,
}

/// Where an absolutely positioned box goes in the room of its static
/// position, per axis: the fraction of the free space before it, and whether
/// it starts at the start when it doesn't fit.
pub(crate) type AbsAt = [(f32, bool); 2];

/// The height percentages are of, when definite.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Basis {
    pub h: Option<f32>,
    /// The box itself is stretched to that height (a flex item).
    pub stretch: bool,
}

pub(crate) struct Ctx<'a> {
    pub doc: &'a Document,
    pub styles: &'a StyleMap,
    pub fonts: &'a FontDb,
    pub vw: f32,
    pub vh: f32,
    font_cache: RefCell<HashMap<u64, FontInfo>>,
    shape_cache: RefCell<HashMap<(u64, bool, String), Arc<ShapedRun>>>,
    pub abs: RefCell<Vec<AbsBox<'a>>>,
    /// Positioned ancestors of the box being laid out.
    pub positioned: RefCell<Vec<NodeId>>,
    /// Transformed ancestors of the box being laid out (containing blocks
    /// for fixed boxes).
    pub transformed: RefCell<Vec<NodeId>>,
    /// Text decorations in effect (propagated from decorating ancestors).
    pub deco: RefCell<Vec<Decoration>>,
    next_id: Cell<u32>,
    /// Above 0: block containers record their lines.
    pub lines: Cell<u32>,
    /// The width of the multi-column container whose block formatting
    /// context is being laid out (`column-span: all` boxes take it).
    pub span_w: Cell<Option<f32>>,
    /// What percentage heights in the box being sized or laid out go by.
    pub basis: Cell<Basis>,
    /// A width was found from [`Self::basis`]: it holds for that one only.
    pub basis_used: Cell<bool>,
    /// Sizes of flex and grid items measured before (`measure_item`).
    pub measured: RefCell<HashMap<block::MeasureKey, block::Measured>>,
    /// What the subgrids in the grids being laid out take from their parent.
    pub subgrids: RefCell<HashMap<*const LBox, grid::Sub>>,
    pub reuse: reuse::Reuse,
}

impl<'a> Ctx<'a> {
    pub fn font(&self, s: &ComputedStyle) -> FontInfo {
        let mut h = DefaultHasher::new();
        s.font_family.hash(&mut h);
        s.font_size.to_bits().hash(&mut h);
        s.font_weight.hash(&mut h);
        s.italic.hash(&mut h);
        let spec = font_spec(s);
        spec.features.hash(&mut h);
        let key = h.finish();
        if let Some(f) = self.font_cache.borrow().get(&key) {
            return f.clone();
        }
        let mut m = self.fonts.metrics(&spec);
        // like Chromium, whole-pixel ascent, descent and line gap
        m.ascent = m.ascent.round();
        m.descent = m.descent.round();
        m.line_gap = m.line_gap.round();
        let f = FontInfo {
            key,
            spec: Arc::new(spec),
            m,
            grid_line: self.fonts.grid_line(),
        };
        self.font_cache.borrow_mut().insert(key, f.clone());
        f
    }

    pub fn shape(&self, f: &FontInfo, text: &str) -> Arc<ShapedRun> {
        if cs_font::bidi::is_needed(text) {
            return Arc::new(self.fonts.shape(text, &f.spec));
        }
        self.shape_run(f, text, false)
    }

    /// Text that all runs one way (see [`cs_font::FontDb::shape_run`]).
    pub fn shape_run(&self, f: &FontInfo, text: &str, rtl: bool) -> Arc<ShapedRun> {
        let k = (f.key, rtl, text.to_string());
        if let Some(r) = self.shape_cache.borrow().get(&k) {
            return r.clone();
        }
        let r = Arc::new(self.fonts.shape_run(text, &f.spec, rtl));
        self.shape_cache.borrow_mut().insert(k, r.clone());
        r
    }

    /// Register an absolutely positioned box, which would start at `x` in a
    /// box of this direction; returns its placeholder.
    pub fn defer_abs(
        &self,
        b: &'a LBox,
        cb: Option<NodeId>,
        pos: (f32, f32),
        rtl: bool,
    ) -> Fragment {
        let start = if rtl { 1.0 } else { 0.0 };
        self.defer_abs_at(b, cb, pos, rtl, [(start, false), (0.0, false)], None)
    }

    fn defer_abs_at(
        &self,
        b: &'a LBox,
        cb: Option<NodeId>,
        (x, y): (f32, f32),
        rtl: bool,
        at: AbsAt,
        area: Option<(Option<NodeId>, grid::Area)>,
    ) -> Fragment {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        // a fixed box is contained by the nearest transformed ancestor,
        // else by the viewport
        let cb = if b.style.position == cs_css::style::Position::Fixed {
            self.transformed.borrow().last().copied()
        } else {
            cb
        };
        let area = area.and_then(|(grid, area)| (cb.is_some() && cb == grid).then_some(area));
        self.abs.borrow_mut().push(AbsBox {
            b,
            id,
            cb,
            rtl,
            at,
            area,
        });
        Fragment::new(
            b.node,
            b.style.clone(),
            FragKind::Placeholder(id),
            Rect::new(x, y, 0.0, 0.0),
        )
    }

    pub fn nearest_positioned(&self) -> Option<NodeId> {
        self.positioned.borrow().last().copied()
    }
}

/// The placeholders of a flex or grid container's positioned children, to be
/// put among its items: they are painted in order-modified document order,
/// where their own `order` counts as 0.
#[derive(Default)]
pub(crate) struct AbsAmong {
    /// Each with the items of `order` 0 before it.
    found: Vec<(usize, Fragment)>,
    zero: usize,
    negative: usize,
}

impl AbsAmong {
    /// Note the container's next child that is an item.
    pub(crate) fn item(&mut self, order: i32) {
        self.zero += usize::from(order == 0);
        self.negative += usize::from(order < 0);
    }

    /// `area`: what the grid with this node is as its containing block.
    pub(crate) fn positioned<'a>(
        &mut self,
        ctx: &Ctx<'a>,
        b: &'a LBox,
        at: AbsAt,
        rtl: bool,
        area: Option<(Option<NodeId>, grid::Area)>,
    ) {
        let cb = ctx.nearest_positioned();
        let f = ctx.defer_abs_at(b, cb, (0.0, 0.0), rtl, at, area);
        self.found.push((self.zero, f));
    }

    /// `items`: the items' fragments, in order-modified document order.
    /// `size`: of the container's content box.
    pub(crate) fn merge_into(self, items: &mut Vec<Fragment>, size: (f32, f32)) {
        if self.found.is_empty() {
            return;
        }
        let mut rest = std::mem::take(items).into_iter();
        let mut taken = 0;
        for (zero, mut placeholder) in self.found {
            (placeholder.rect.w, placeholder.rect.h) = size;
            let at = self.negative + zero;
            items.extend(rest.by_ref().take(at - taken));
            taken = at;
            items.push(placeholder);
        }
        items.extend(rest);
    }
}

/// Lay out `doc` for a viewport of `vw`×`vh` CSS px. `images` reports the
/// state of each `<img>`.
pub fn layout(
    doc: &Document,
    styles: &StyleMap,
    fonts: &FontDb,
    images: &dyn Fn(NodeId) -> ImageState,
    vw: f32,
    vh: f32,
) -> LayoutResult {
    let old = LayoutResult::empty();
    relayout(old, &HashSet::new(), doc, styles, fonts, images, vw, vh)
}

/// The `overflow` of the root, or of `<body>` where the root's is
/// `visible`, is the viewport's: that box itself doesn't clip.
fn viewport_overflow(root: &mut Fragment, body: Option<NodeId>) {
    let visible = |f: &Fragment| {
        f.style.overflow_x == Overflow::Visible && f.style.overflow_y == Overflow::Visible
    };
    let from_body = visible(root);
    root.clip = false;
    root.unfinish();
    let body = root.children.iter_mut().find(|c| c.node == body);
    if let Some(b) = body.filter(|b| b.node.is_some()) {
        b.clip = !from_body && !visible(b);
        b.unfinish();
    }
}

/// [`layout`], using again what it can of the `old` layout of the same
/// document with the same fonts. `changed` must have every element whose
/// style, attributes, children, text, form state or image is not what it was
/// then, except where that makes no difference to layout.
#[allow(clippy::too_many_arguments)]
pub fn relayout(
    old: LayoutResult,
    changed: &HashSet<NodeId>,
    doc: &Document,
    styles: &StyleMap,
    fonts: &FontDb,
    images: &dyn Fn(NodeId) -> ImageState,
    vw: f32,
    vh: f32,
) -> LayoutResult {
    let same_view = (old.view.w, old.view.h) == (vw, vh);
    let (reuse, boxes) = if same_view && old.kept.last_id < u32::MAX / 2 {
        reuse::take_apart(old, doc, changed)
    } else {
        Default::default()
    };
    let builder = boxes::Builder {
        doc,
        styles,
        images,
        old: RefCell::new(boxes),
    };
    let Some(root_box) = builder.build_root() else {
        return LayoutResult::empty();
    };
    let ctx = Ctx {
        doc,
        styles,
        fonts,
        vw,
        vh,
        font_cache: RefCell::new(HashMap::new()),
        shape_cache: RefCell::new(HashMap::new()),
        abs: RefCell::new(Vec::new()),
        positioned: RefCell::new(Vec::new()),
        transformed: RefCell::new(Vec::new()),
        deco: RefCell::new(Vec::new()),
        next_id: Cell::new(0),
        lines: Cell::new(0),
        span_w: Cell::new(None),
        basis: Cell::new(Basis::default()),
        basis_used: Cell::new(false),
        measured: RefCell::new(HashMap::new()),
        subgrids: RefCell::new(HashMap::new()),
        reuse,
    };
    let mut root = block::layout_root(&ctx, &root_box);
    absolutize(&mut root, 0.0, 0.0);
    let resolved = resolve_abs(&ctx, &mut root);
    viewport_overflow(&mut root, doc.body());

    // canvas background: root, else <body> (HTML)
    let mut canvas_background = Color::WHITE;
    let mut background_node = None;
    let root_bg = root.style.resolve(root.style.background_color);
    if !root_bg.is_transparent() {
        canvas_background = root_bg;
        background_node = root.node;
    } else if let Some(body) = doc.body() {
        if let Some(bs) = styles.get(body) {
            let c = bs.resolve(bs.background_color);
            if !c.is_transparent() {
                canvas_background = c;
                background_node = Some(body);
            }
        }
    }
    root.finish();
    let o = root.overflow_rect();
    let mut r = LayoutResult {
        width: o.right().max(vw),
        height: o.bottom().max(0.0),
        root: Some(root),
        canvas_background,
        background_node,
        view: Rect::new(0.0, 0.0, vw, vh),
        kept: Default::default(),
    };
    let last_id = ctx.reuse.last_id.get();
    drop(ctx);
    if resolved {
        r.kept = reuse::Kept {
            root: Some(Box::new(root_box)),
            last_id,
        };
    }
    r.update_sticky();
    r
}

/// Convert parent-relative coordinates into document coordinates.
pub(crate) fn absolutize(f: &mut Fragment, ox: f32, oy: f32) {
    if f.reused == Reused::Taken {
        let rel = [f.rect.x, f.rect.y, 0.0];
        f.rect.translate(ox, oy);
        reuse::settle(f);
        f.rel = rel;
        return;
    }
    f.rel = [f.rect.x, f.rect.y, 0.0];
    f.rect.translate(ox, oy);
    if let FragKind::Text { baseline, .. } | FragKind::Marker { baseline, .. } = &mut f.kind {
        f.rel[2] = *baseline;
        *baseline += oy;
    }
    let (x, y) = (f.rect.x, f.rect.y);
    for c in &mut f.children {
        absolutize(c, x, y);
    }
}

/// Second phase: lay out absolutely positioned boxes against their
/// containing blocks and replace their placeholders. Returns whether it got
/// to all of them.
fn resolve_abs(ctx: &Ctx, root: &mut Fragment) -> bool {
    for _round in 0..64 {
        let pending: Vec<AbsBox> = std::mem::take(&mut *ctx.abs.borrow_mut());
        if pending.is_empty() {
            return true;
        }
        // containing blocks (padding boxes) and static positions
        let mut cbs: HashMap<NodeId, Rect> = HashMap::new();
        let mut statics: HashMap<u32, (Rect, bool)> = HashMap::new();
        fn scan(
            f: &Fragment,
            fixed: bool,
            cbs: &mut HashMap<NodeId, Rect>,
            statics: &mut HashMap<u32, (Rect, bool)>,
        ) {
            let fixed = fixed || f.fixed;
            if let FragKind::Placeholder(id) = f.kind {
                statics.insert(id, (f.rect, fixed));
            }
            if f.positioned {
                if let Some(n) = f.node {
                    let pb = match f.kind {
                        FragKind::InlineBox => f.rect,
                        _ => f.padding_box(),
                    };
                    // a block cut into columns: its first piece
                    let inline = matches!(f.kind, FragKind::InlineBox);
                    cbs.entry(n)
                        .and_modify(|r| {
                            if inline {
                                *r = r.union(&pb)
                            }
                        })
                        .or_insert(pb);
                }
            }
            if f.reused != Reused::No {
                return; // nothing in it is needed
            }
            for c in &f.children {
                scan(c, fixed, cbs, statics);
            }
        }
        scan(root, false, &mut cbs, &mut statics);
        let mut done: HashMap<u32, (Fragment, bool)> = HashMap::new();
        for ab in &pending {
            let (mut stat, in_fixed) = statics.get(&ab.id).copied().unwrap_or_default();
            let fixed = ab.b.style.position == cs_css::style::Position::Fixed && ab.cb.is_none();
            // an inline box without a line has no fragment
            let cb = ab.cb.and_then(|n| cbs.get(&n)).copied();
            let loose = cb.is_none();
            let mut cb = cb.unwrap_or(Rect::new(0.0, 0.0, ctx.vw, ctx.vh));
            let whole = cb;
            let mut all = stat;
            if let Some(area) = &ab.area {
                cb = area.of(cb, stat);
                (stat, all) = (cb, whole);
            }
            let mut f = block::layout_abs(ctx, ab.b, (cb, whole), (stat, all), ab.at, ab.rtl);
            f.fixed = fixed && !in_fixed;
            done.insert(ab.id, (f, loose));
        }
        // whether `f` now has a box that does not depend on it alone
        fn replace(f: &mut Fragment, done: &mut HashMap<u32, (Fragment, bool)>) -> bool {
            if f.reused != Reused::No {
                return false; // nothing to replace in it
            }
            let mut any = false;
            for c in f.children.iter_mut() {
                if let FragKind::Placeholder(id) = c.kind {
                    if let Some((n, loose)) = done.remove(&id) {
                        *c = n;
                        any |= loose;
                        c.rel = [c.rect.x - f.rect.x, c.rect.y - f.rect.y, 0.0];
                        continue;
                    }
                }
                any |= replace(c, done);
            }
            if any {
                f.memo = 0;
            }
            any
        }
        replace(root, &mut done);
    }
    false
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod grid_tests;

#[cfg(test)]
mod flex_tests;

#[cfg(test)]
mod flow_tests;

#[cfg(test)]
mod reuse_tests;
