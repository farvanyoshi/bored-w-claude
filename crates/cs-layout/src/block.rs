//! Block formatting: the box model (CSS2 §10), normal flow with margin
//! collapsing (§8.3.1), floats and clearance (§9.5), relative and absolute
//! positioning (§9.3, §10.3.7, §10.6.4), replaced elements and list markers.

use cs_css::style::{
    Align, Clear, ContainerType, Display, Float, LineHeight, Overflow, Position, SizeKw, TextAlign,
};
use cs_css::ComputedStyle;

use crate::align::{align_box, side};
use crate::boxes::{drawn_marker, marker_size, BlockKind, BoxKind, LBox};
use crate::fragment::{Control, FragKind, Fragment, GridTracks, Line, Rect};
use crate::{
    absolutize, ellipsis, flex, grid, inline, intrinsic, multicol, reuse, table, AbsAt, Basis, Ctx,
};

/// A set of adjoining margins being collapsed: the largest positive and the
/// most negative one.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Margin {
    pos: f32,
    neg: f32,
}

impl Margin {
    pub fn of(v: f32) -> Margin {
        if v >= 0.0 {
            Margin { pos: v, neg: 0.0 }
        } else {
            Margin { pos: 0.0, neg: v }
        }
    }
    pub fn add(self, o: Margin) -> Margin {
        Margin {
            pos: self.pos.max(o.pos),
            neg: self.neg.min(o.neg),
        }
    }
    pub fn add_px(self, v: f32) -> Margin {
        self.add(Margin::of(v))
    }
    pub fn resolve(self) -> f32 {
        self.pos + self.neg
    }
}

pub(crate) fn padding(s: &ComputedStyle, cb_w: f32) -> [f32; 4] {
    [
        s.padding[0].resolve(cb_w).max(0.0),
        s.padding[1].resolve(cb_w).max(0.0),
        s.padding[2].resolve(cb_w).max(0.0),
        s.padding[3].resolve(cb_w).max(0.0),
    ]
}

/// Margins; `None` for `auto`.
pub(crate) fn margins(s: &ComputedStyle, cb_w: f32) -> [Option<f32>; 4] {
    [
        s.margin[0].resolve(cb_w),
        s.margin[1].resolve(cb_w),
        s.margin[2].resolve(cb_w),
        s.margin[3].resolve(cb_w),
    ]
}

pub(crate) fn hsum(e: &[f32; 4]) -> f32 {
    e[1] + e[3]
}

pub(crate) fn vsum(e: &[f32; 4]) -> f32 {
    e[0] + e[2]
}

/// Content-box width from `width` (None for auto, or a percentage of an
/// unknown basis).
pub(crate) fn spec_width(s: &ComputedStyle, cb_w: Option<f32>, pbh: f32) -> Option<f32> {
    let w = s.width.resolve_opt(cb_w)?;
    Some(if s.border_box {
        (w - pbh).max(0.0)
    } else {
        w.max(0.0)
    })
}

/// A sizing keyword as a content-box width, with `avail` for the content.
#[inline(never)]
fn keyword_width<'a>(ctx: &Ctx<'a>, b: &'a LBox, k: SizeKw, avail: f32) -> f32 {
    let (mn, mx) = intrinsic::content_sizes(ctx, b);
    match k {
        SizeKw::MinContent => mn,
        SizeKw::MaxContent => mx,
        SizeKw::FitContent => mx.min(avail).max(mn),
        SizeKw::Stretch => avail.max(0.0),
    }
}

/// The `aspect-ratio` of a box that has no size of its own (a replaced one
/// is sized by [`replaced_size`], a table by its cells).
fn box_ratio(b: &LBox) -> Option<f32> {
    let table = matches!(b.kind, BoxKind::Block(BlockKind::Table));
    b.style.aspect_ratio.filter(|_| !b.is_replaced() && !table)
}

/// The content-box width that a height of `h` (content box) gives a box
/// with an `aspect-ratio`. The ratio is of the box that `box-sizing` names.
fn ratio_width_of(b: &LBox, h: f32, pbh: f32, pbv: f32) -> Option<f32> {
    let r = box_ratio(b)?;
    Some(match b.style.border_box {
        true => ((h + pbv) * r - pbh).max(0.0),
        false => h * r,
    })
}

/// The width that `aspect-ratio` gives a box of a set height.
pub(crate) fn ratio_width(b: &LBox, cb_h: Option<f32>, pbh: f32, pbv: f32) -> Option<f32> {
    box_ratio(b)?;
    let h = spec_height(&b.style, cb_h, pbv)?;
    ratio_width_of(b, clamp_height(&b.style, h, cb_h, pbv), pbh, pbv)
}

/// The height that `aspect-ratio` gives a box `cw` wide.
fn ratio_height(b: &LBox, cw: f32, pbh: f32, pbv: f32) -> Option<f32> {
    let r = box_ratio(b)?;
    Some(match b.style.border_box {
        true => ((cw + pbh) / r - pbv).max(0.0),
        false => cw / r,
    })
}

/// Whether a height that came from `aspect-ratio` gives way to content that
/// doesn't fit: not when it is clipped or `min-height` says otherwise.
pub(crate) fn ratio_grows(s: &ComputedStyle) -> bool {
    s.aspect_ratio.is_some()
        && s.height.is_auto()
        && s.min_height.is_auto()
        && s.overflow_y == Overflow::Visible
}

/// The height a flex or grid container of `content` height takes when it
/// was given `ch`: content that outgrows an `aspect-ratio` makes it taller,
/// rather than being aligned within the ratio's height.
pub(crate) fn height_for(s: &ComputedStyle, ch: Option<f32>, content: f32) -> f32 {
    match ch {
        Some(h) if ratio_grows(s) => h.max(content),
        Some(h) => h,
        None => content,
    }
}

/// `spec_width`, also for the sizing keywords.
pub(crate) fn used_spec_width<'a>(
    ctx: &Ctx<'a>,
    b: &'a LBox,
    cb_w: f32,
    avail: f32,
    pbh: f32,
) -> Option<f32> {
    match b.style.width_kw.width {
        Some(k) => Some(keyword_width(ctx, b, k, avail)),
        None => spec_width(&b.style, Some(cb_w), pbh),
    }
}

/// `clamp_width`, also for the sizing keywords.
pub(crate) fn used_clamp_width<'a>(
    ctx: &Ctx<'a>,
    b: &'a LBox,
    w: f32,
    cb_w: f32,
    avail: f32,
    pbh: f32,
) -> f32 {
    let (s, kw) = (&b.style, b.style.width_kw);
    let mut w = w;
    if let Some(k) = kw.max {
        w = w.min(keyword_width(ctx, b, k, avail));
    }
    w = clamp_width(s, w, Some(cb_w), pbh);
    if let Some(k) = kw.min {
        w = w.max(keyword_width(ctx, b, k, avail));
    }
    w
}

pub(crate) fn spec_height(s: &ComputedStyle, cb_h: Option<f32>, pbv: f32) -> Option<f32> {
    let h = s.height.resolve_opt(cb_h)?;
    Some(if s.border_box {
        (h - pbv).max(0.0)
    } else {
        h.max(0.0)
    })
}

fn resolve_max(m: &Option<cs_css::Lp>, basis: Option<f32>) -> Option<f32> {
    let m = m.as_ref()?;
    match basis {
        Some(b) => Some(m.resolve(b)),
        None => m.fixed(),
    }
}

/// Apply min-width/max-width to a content-box width.
pub(crate) fn clamp_width(s: &ComputedStyle, w: f32, cb_w: Option<f32>, pbh: f32) -> f32 {
    let adj = |v: f32| if s.border_box { v - pbh } else { v };
    let mut w = w;
    if let Some(mx) = resolve_max(&s.max_width, cb_w) {
        w = w.min(adj(mx));
    }
    if let Some(mn) = s.min_width.resolve_opt(cb_w) {
        w = w.max(adj(mn));
    }
    w.max(0.0)
}

pub(crate) fn clamp_height(s: &ComputedStyle, h: f32, cb_h: Option<f32>, pbv: f32) -> f32 {
    let adj = |v: f32| if s.border_box { v - pbv } else { v };
    let mut h = h;
    if let Some(mx) = resolve_max(&s.max_height, cb_h) {
        h = h.min(adj(mx));
    }
    if let Some(mn) = s.min_height.resolve_opt(cb_h) {
        h = h.max(adj(mn));
    }
    h.max(0.0)
}

/// Whether `container-type` lays the box out as if it were empty in the
/// queried axes (CSS Containment 2: not for table boxes and inlines).
pub(crate) fn is_size_contained(b: &LBox) -> bool {
    b.style.container_type != ContainerType::Normal
        && matches!(
            b.kind,
            BoxKind::Block(
                BlockKind::Flow | BlockKind::ListItem | BlockKind::Flex | BlockKind::Grid
            )
        )
}

/// Does this box establish a new block formatting context?
pub(crate) fn is_bfc_root(b: &LBox) -> bool {
    let s = &b.style;
    b.atomic
        || b.is_replaced()
        || b.is_out_of_flow()
        || s.overflow_x != Overflow::Visible
        || s.overflow_y != Overflow::Visible
        || s.container_type != ContainerType::Normal
        || s.columns
            .as_ref()
            .is_some_and(|c| c.is_container() || c.span_all)
        || matches!(
            s.display,
            Display::FlowRoot
                | Display::Flex
                | Display::InlineFlex
                | Display::Grid
                | Display::InlineGrid
                | Display::Table
                | Display::InlineTable
                | Display::TableCell
                | Display::TableCaption
                | Display::InlineBlock
        )
        || matches!(
            b.kind,
            BoxKind::Block(
                BlockKind::Flex
                    | BlockKind::Grid
                    | BlockKind::Table
                    | BlockKind::Cell
                    | BlockKind::Caption
            )
        )
}

pub(crate) fn is_flow_container(b: &LBox) -> bool {
    matches!(
        b.kind,
        BoxKind::Block(
            BlockKind::Flow
                | BlockKind::ListItem
                | BlockKind::Cell
                | BlockKind::Caption
                | BlockKind::Row
                | BlockKind::RowGroup
        ) | BoxKind::Inline
    )
}

/// Can this box's top margin collapse with its first child's?
fn collapses_top(b: &LBox, cb_w: f32) -> bool {
    if is_bfc_root(b) || !is_flow_container(b) {
        return false;
    }
    let p = b.style.padding[0].resolve(cb_w);
    p == 0.0 && b.style.border_width[0] == 0.0
}

pub(crate) fn has_block_children(b: &LBox) -> bool {
    b.children.iter().any(|c| c.is_in_flow_block())
}

fn lp_zero(l: &cs_css::Lp) -> bool {
    l.fixed() == Some(0.0)
}

/// An in-flow block with no content whose top and bottom margins collapse
/// through it (judged from the box tree, before layout; memoized).
fn is_empty_block(b: &LBox) -> bool {
    if let Some(v) = b.empty.get() {
        return v;
    }
    let v = empty_block_uncached(b);
    b.empty.set(Some(v));
    v
}

fn empty_block_uncached(b: &LBox) -> bool {
    if !b.is_in_flow_block() || is_bfc_root(b) || !is_flow_container(b) {
        return false;
    }
    let s = &b.style;
    if !lp_zero(&s.padding[0])
        || !lp_zero(&s.padding[2])
        || s.border_width[0] > 0.0
        || s.border_width[2] > 0.0
    {
        return false;
    }
    if !(s.height.is_auto() || matches!(&s.height, cs_css::LpAuto::Lp(l) if lp_zero(l))) {
        return false;
    }
    if !(s.min_height.is_auto() || matches!(&s.min_height, cs_css::LpAuto::Lp(l) if lp_zero(l))) {
        return false;
    }
    fn inline_empty(b: &LBox) -> bool {
        b.children.iter().all(|c| match &c.kind {
            BoxKind::Text(..) => c.is_collapsible_ws(),
            _ if c.is_out_of_flow() => true,
            BoxKind::Inline => {
                let s = &c.style;
                lp_zero(&s.padding[1])
                    && lp_zero(&s.padding[3])
                    && s.border_width[1] == 0.0
                    && s.border_width[3] == 0.0
                    && inline_empty(c)
            }
            BoxKind::Block(_) if c.is_in_flow_block() => is_empty_block(c),
            _ => false,
        })
    }
    inline_empty(b)
}

/// The collapsed margin at the top of `b`: its own top margin plus, when
/// they adjoin, those of its first in-flow descendants.
fn top_chain(b: &LBox, cb_w: f32) -> Margin {
    let mut m = Margin::of(b.style.margin[0].resolve(cb_w).unwrap_or(0.0));
    if collapses_top(b, cb_w) && has_block_children(b) {
        for c in &b.children {
            if !c.is_in_flow_block() {
                continue;
            }
            if c.style.clear != Clear::None {
                break;
            }
            m = m.add(top_chain(c, cb_w));
            if is_empty_block(c) {
                m = m.add_px(c.style.margin[2].resolve(cb_w).unwrap_or(0.0));
            } else {
                break;
            }
        }
    }
    m
}

/// Offsets of `position: relative`.
pub(crate) fn rel_offset(s: &ComputedStyle, cb_w: f32, cb_h: Option<f32>) -> (f32, f32) {
    if s.position != Position::Relative {
        return (0.0, 0.0);
    }
    let l = s.inset[3].resolve(cb_w);
    let r = s.inset[1].resolve(cb_w).map(|r| -r);
    let t = s.inset[0].resolve_opt(cb_h);
    let b = s.inset[2].resolve_opt(cb_h);
    (
        if s.rtl { r.or(l) } else { l.or(r) }.unwrap_or(0.0),
        t.or(b.map(|b| -b)).unwrap_or(0.0),
    )
}

/// Move a fragment that uses parent-relative coordinates (children follow
/// automatically).
pub(crate) fn shift(f: &mut Fragment, dx: f32, dy: f32) {
    f.rect.x += dx;
    f.rect.y += dy;
    if let FragKind::Text { baseline, .. } | FragKind::Marker { baseline, .. } = &mut f.kind {
        *baseline += dy;
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum WidthMode {
    /// Normal flow: fill this much horizontal space.
    Fill(f32),
    /// Shrink-to-fit within this much space.
    Shrink(f32),
    /// Exactly this border-box width.
    Exact(f32),
}

#[derive(Clone, Copy)]
pub(crate) struct Constraints {
    /// Containing block width (percentage basis).
    pub cb_w: f32,
    /// Containing block height, when definite.
    pub cb_h: Option<f32>,
    pub width: WidthMode,
    /// Forced border-box height (flex stretch, table rows).
    pub height: Option<f32>,
    /// Percentages in the box don't resolve against `height`.
    pub soft: bool,
    /// Establish a new BFC regardless of style (flex items, cells).
    pub bfc_root: bool,
    /// `text-align` of the parent, which can align blocks too.
    pub align: TextAlign,
    /// The containing block's lines start on the right.
    pub rtl: bool,
}

impl Constraints {
    pub fn new(cb_w: f32, cb_h: Option<f32>, width: WidthMode) -> Constraints {
        Constraints {
            cb_w,
            cb_h,
            width,
            height: None,
            soft: false,
            bfc_root: false,
            align: TextAlign::Left,
            rtl: false,
        }
    }
}

/// What percentage heights in `b` go by, when its own go by `outer`.
pub(crate) fn inner_basis(b: &LBox, outer: Basis) -> Basis {
    let s = &b.style;
    let h = match b.kind {
        // the rows' heights are not known yet
        BoxKind::Block(BlockKind::Grid | BlockKind::Table) => None,
        _ => {
            let pbv = vsum(&padding(s, 0.0)) + vsum(&s.border_width);
            let m = margins(s, 0.0);
            let whole = outer.h.filter(|_| outer.stretch);
            whole
                .map(|h| (h - pbv - m[0].unwrap_or(0.0) - m[2].unwrap_or(0.0)).max(0.0))
                .or_else(|| spec_height(s, outer.h, pbv))
                .map(|h| clamp_height(s, h, outer.h, pbv))
        }
    };
    Basis { h, stretch: false }
}

/// A laid-out box: the fragment's rect is at (0, 0); the caller positions it.
pub(crate) struct Laid {
    pub frag: Fragment,
    /// Used margins (top, right, bottom, left).
    pub margin: [f32; 4],
    /// Collapsed margin leaving the bottom of the box.
    pub mb_out: Margin,
    /// Empty box whose margins collapsed through it.
    pub collapsed_through: bool,
    /// Baselines relative to the border-box top.
    pub first_baseline: Option<f32>,
    pub last_baseline: Option<f32>,
    /// The one of an inline-block: the last, but the first of a grid, a
    /// flexbox or a table that comes last in it.
    pub inline_baseline: Option<f32>,
    /// Border-box height that the content alone would give it.
    pub content_h: f32,
    /// Set by `measure_item` when `frag` has only a size: the constraints to
    /// lay the box out with (see `finish_item`).
    pub again: Option<Constraints>,
}

/// What `measure_item` keeps: the constraints and the box's identity, and
/// what came out, without fragments.
pub(crate) type MeasureKey = (*const LBox, u64, [u32; 6]);
pub(crate) type Measured = ([f32; 3], [f32; 4], Option<f32>, Option<f32>);

/// Lay out a flex or grid item to learn its size. Containers do this before
/// they lay the item out again at its final size, so nested ones would
/// repeat the work at every level: the second time the same item is
/// measured with the same constraints, only the sizes are returned.
/// `stamp` stands for anything else the result depends on.
pub(crate) fn measure_item<'a>(ctx: &Ctx<'a>, b: &'a LBox, c: Constraints, stamp: u64) -> Laid {
    if b.children.is_empty() {
        return layout_box(ctx, b, &c, None, false);
    }
    let key = measure_key(b, &c, stamp);
    let seen = ctx.measured.borrow().get(&key).copied();
    if let Some(v) = seen {
        return measured(b, &c, v);
    }
    let (mut l, whole) = reuse::measuring(ctx, || layout_box(ctx, b, &c, None, false));
    if !whole {
        l.again = Some(c);
    }
    let r = l.frag.rect;
    let size = [r.w, r.h, l.content_h];
    let v = (size, l.margin, l.first_baseline, l.last_baseline);
    ctx.measured.borrow_mut().insert(key, v);
    l
}

fn measure_key(b: &LBox, c: &Constraints, stamp: u64) -> MeasureKey {
    let (mode, w) = match c.width {
        WidthMode::Fill(w) => (0, w),
        WidthMode::Shrink(w) => (1, w),
        WidthMode::Exact(w) => (2, w),
    };
    let opt = |v: Option<f32>| v.unwrap_or(f32::NAN).to_bits();
    let size = [
        c.cb_w.to_bits(),
        opt(c.cb_h),
        mode,
        w.to_bits(),
        opt(c.height),
        c.bfc_root as u32 | (c.soft as u32) << 1,
    ];
    (b, stamp, size)
}

#[inline(never)]
fn measured(b: &LBox, c: &Constraints, v: Measured) -> Laid {
    let ([w, h, content_h], margin, first_baseline, last_baseline) = v;
    let r = Rect::new(0.0, 0.0, w, h);
    Laid {
        frag: Fragment::new(b.node, b.style.clone(), FragKind::Box, r),
        margin,
        mb_out: Margin::default(),
        collapsed_through: false,
        first_baseline,
        last_baseline,
        inline_baseline: last_baseline,
        content_h,
        again: Some(*c),
    }
}

/// Give a measured item that keeps its size its content.
pub(crate) fn finish_item<'a>(ctx: &Ctx<'a>, b: &'a LBox, laid: &mut Laid) {
    if let Some(c) = laid.again.take() {
        let rect = laid.frag.rect;
        *laid = layout_box(ctx, b, &c, None, false);
        laid.frag.rect = rect;
    }
    laid.keep_baselines_inside();
}

impl Laid {
    /// Content outside a scroller doesn't move its baselines outside
    /// (CSS Align 3, section 9.1).
    fn keep_baselines_inside(&mut self) {
        if self.frag.style.overflow_y != Overflow::Visible {
            let h = self.frag.rect.h.max(0.0);
            for v in [
                &mut self.first_baseline,
                &mut self.last_baseline,
                &mut self.inline_baseline,
            ] {
                *v = v.map(|v| v.clamp(0.0, h));
            }
        }
    }

    pub fn outer_w(&self) -> f32 {
        self.frag.rect.w + self.margin[1] + self.margin[3]
    }
    pub fn outer_h(&self) -> f32 {
        self.frag.rect.h + self.margin[0] + self.margin[2]
    }
}

/// What a formatting context produced for a container's content box.
#[derive(Default)]
pub(crate) struct ContentOut {
    /// Positioned relative to the content-box origin.
    pub children: Vec<Fragment>,
    pub height: f32,
    /// Margin still pending after the last child.
    pub mb_pending: Margin,
    pub first_baseline: Option<f32>,
    pub last_baseline: Option<f32>,
    /// See [`Laid::inline_baseline`] (the first one's, when not set).
    pub inline_baseline: Option<f32>,
    /// The lines, when `Ctx::lines` asks for them.
    pub lines: Vec<Line>,
    /// No in-flow content.
    pub empty: bool,
    /// Table captions, outside the table's border box (CSS 2.1 §17.4):
    /// positioned relative to the table wrapper's origin. The top ones
    /// take `caps_top` of height above the grid box; the bottom ones are
    /// positioned relative to the end of the grid box (`caps_bottom`).
    pub caps_top: f32,
    pub caps_bottom: f32,
    pub caps_top_frags: Vec<Fragment>,
    pub caps_bottom_frags: Vec<Fragment>,
    /// See [`Fragment::grid`].
    pub grid: Option<Box<GridTracks>>,
}

#[derive(Clone, Copy, Debug)]
struct FloatRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    left: bool,
}

/// The floats of one block formatting context (margin boxes in the BFC
/// root's content coordinates).
#[derive(Default)]
pub(crate) struct Floats {
    items: Vec<FloatRect>,
}

impl Floats {
    /// Free horizontal interval within [cl, cr] for the band [y, y+h).
    pub fn band(&self, y: f32, h: f32, cl: f32, cr: f32) -> (f32, f32) {
        let (mut l, mut r) = (cl, cr);
        let h = h.max(0.01);
        for f in &self.items {
            if f.y < y + h && f.y + f.h > y && f.h > 0.0 {
                if f.left {
                    l = l.max(f.x + f.w);
                } else {
                    r = r.min(f.x);
                }
            }
        }
        (l, r.max(l))
    }

    /// Is the band narrowed by any float?
    pub fn intrudes(&self, y: f32, h: f32, cl: f32, cr: f32) -> bool {
        let (l, r) = self.band(y, h, cl, cr);
        l > cl || r < cr
    }

    /// The nearest float bottom below `y`.
    pub fn next_bottom(&self, y: f32) -> Option<f32> {
        self.items
            .iter()
            .map(|f| f.y + f.h)
            .filter(|&b| b > y + 0.001)
            .fold(None, |a: Option<f32>, b| Some(a.map_or(b, |a| a.min(b))))
    }

    /// Bottom of the floats `clear` must get past.
    pub fn clear_y(&self, clear: Clear) -> Option<f32> {
        self.items
            .iter()
            .filter(|f| match clear {
                Clear::Left => f.left,
                Clear::Right => !f.left,
                Clear::Both => true,
                Clear::None => false,
            })
            .map(|f| f.y + f.h)
            .fold(None, |a: Option<f32>, b| Some(a.map_or(b, |a| a.max(b))))
    }

    pub fn bottom(&self) -> f32 {
        self.items.iter().map(|f| f.y + f.h).fold(0.0, f32::max)
    }

    /// Place a float with margin box `w`×`h` at or below `y`; returns the
    /// margin box's top-left corner.
    pub fn place(&mut self, w: f32, h: f32, y: f32, cl: f32, cr: f32, left: bool) -> (f32, f32) {
        // not above any earlier float
        let mut y = self.items.iter().map(|f| f.y).fold(y, f32::max);
        for _ in 0..1000 {
            let (l, r) = self.band(y, h, cl, cr);
            if r - l >= w - 0.01 || (l <= cl && r >= cr) {
                let x = if left { l } else { r - w };
                self.items.push(FloatRect { x, y, w, h, left });
                return (x, y);
            }
            match self.next_bottom(y) {
                Some(ny) => y = ny,
                None => break,
            }
        }
        let x = if left { cl } else { cr - w };
        self.items.push(FloatRect { x, y, w, h, left });
        (x, y)
    }
}

/// Where a box sits in its parent's block formatting context.
pub(crate) struct BfcPos<'f> {
    pub floats: &'f mut Floats,
    /// Containing block content-left, in BFC coordinates.
    pub cb_x: f32,
    /// Border-box top, in BFC coordinates.
    pub y: f32,
}

/// Lay out a box of any kind under the given constraints, or use an earlier
/// layout again.
pub(crate) fn layout_box<'a>(
    ctx: &Ctx<'a>,
    b: &'a LBox,
    c: &Constraints,
    mut bfc: Option<BfcPos>,
    absorbed: bool,
) -> Laid {
    let own_bfc = c.bfc_root || bfc.is_none() || is_bfc_root(b);
    let free = |p: &Option<BfcPos>| own_bfc || p.as_ref().is_none_or(|p| p.floats.items.is_empty());
    let key = match free(&bfc) {
        true => reuse::key(ctx, b, c, own_bfc, absorbed),
        false => None,
    };
    let Some(key) = key else {
        return lay_out_box(ctx, b, c, bfc, absorbed);
    };
    if let Some(l) = reuse::find(ctx, b, c, &key) {
        return l;
    }
    let before = reuse::before(ctx);
    let pos = bfc.as_mut().map(|p| BfcPos {
        floats: &mut *p.floats,
        cb_x: p.cb_x,
        y: p.y,
    });
    let mut laid = lay_out_box(ctx, b, c, pos, absorbed);
    // floats that reach out of the box matter to what comes after it
    reuse::record(ctx, b, c, free(&bfc).then_some(key), before, &mut laid);
    laid
}

// Nested boxes recurse through here. What lays out one kind of content is
// never inlined: the frames of all kinds would add up at every level.
fn lay_out_box<'a>(
    ctx: &Ctx<'a>,
    b: &'a LBox,
    c: &Constraints,
    bfc: Option<BfcPos>,
    absorbed: bool,
) -> Laid {
    let s = &b.style;
    let pad = padding(s, c.cb_w);
    let bor = s.border_width;
    let pbh = hsum(&pad) + hsum(&bor);
    let pbv = vsum(&pad) + vsum(&bor);
    let m = margins(s, c.cb_w);
    let replaced = b.is_replaced();
    let rsize = if replaced {
        Some(replaced_size(ctx, b, Some(c.cb_w), c.cb_h))
    } else {
        None
    };
    let is_table = matches!(b.kind, BoxKind::Block(BlockKind::Table));
    // `display: block math` is as wide as a block; its content is centred
    let block_math = matches!(b.kind, BoxKind::Math) && s.display == Display::BlockMath;

    // ---- width and horizontal margins ----
    let basis = ctx.basis.replace(Basis {
        h: c.cb_h,
        stretch: false,
    });
    let (cw, ml, mr) = match c.width {
        WidthMode::Exact(bw) => (
            (bw - pbh).max(0.0),
            m[3].unwrap_or(0.0),
            m[1].unwrap_or(0.0),
        ),
        WidthMode::Shrink(avail) => {
            let ml = m[3].unwrap_or(0.0);
            let mr = m[1].unwrap_or(0.0);
            let room = avail - ml - mr - pbh;
            let w = if let Some((w, _)) = rsize {
                w
            } else {
                let w = used_spec_width(ctx, b, c.cb_w, room, pbh)
                    .or_else(|| ratio_width(b, c.cb_h, pbh, pbv))
                    .unwrap_or_else(|| keyword_width(ctx, b, SizeKw::FitContent, room));
                used_clamp_width(ctx, b, w, c.cb_w, room, pbh)
            };
            (w, ml, mr)
        }
        WidthMode::Fill(avail) => {
            let (ml0, mr0) = (m[3].unwrap_or(0.0), m[1].unwrap_or(0.0));
            let room = avail - ml0 - mr0 - pbh;
            let spec = if let Some((w, _)) = rsize.filter(|_| !block_math) {
                Some(w)
            } else if let Some(w) = used_spec_width(ctx, b, c.cb_w, room, pbh) {
                Some(if is_table {
                    w.max(intrinsic::content_sizes(ctx, b).0)
                } else {
                    w
                })
            } else if is_table {
                Some(keyword_width(ctx, b, SizeKw::FitContent, room))
            } else {
                ratio_width(b, c.cb_h, pbh, pbv)
            };
            let tentative = spec.unwrap_or(room.max(0.0));
            let used = if replaced {
                tentative
            } else {
                used_clamp_width(ctx, b, tentative, c.cb_w, room, pbh)
            };
            if spec.is_none() && (used - tentative).abs() < 0.01 {
                (used, ml0, mr0)
            } else {
                let free = avail - used - pbh;
                match (m[3], m[1]) {
                    _ if c.rtl && free < ml0 + mr0 => (used, free - mr0, mr0),
                    (None, None) => {
                        let h = (free / 2.0).max(0.0);
                        (used, h, free - h)
                    }
                    (None, Some(r)) => (used, if free - r > 0.0 { free - r } else { 0.0 }, r),
                    (Some(l), None) => (used, l, free - l),
                    (Some(l), Some(r)) => {
                        let mut share = c.align.block_share();
                        if c.rtl && c.align == c.align.of_lines() {
                            share = 1.0;
                        }
                        let extra = (free - l - r).max(0.0) * share;
                        (used, l + extra, r)
                    }
                }
            }
        }
    };

    // ---- heights ----
    let forced_h = c.height.map(|bh| (bh - pbv).max(0.0));
    let soft_h = forced_h.filter(|_| c.soft && !is_table && !replaced);
    // what a flex or grid container goes by without a definite height
    let limits = match soft_h {
        Some(h) => (h, h),
        // (the limits of a fieldset are not those of the box in it)
        None if b.legend.is_some() || b.node.is_some_and(|n| ctx.doc.is(n, "fieldset")) => {
            (0.0, f32::MAX)
        }
        None => (
            clamp_height(s, 0.0, c.cb_h, pbv),
            clamp_height(s, f32::MAX, c.cb_h, pbv),
        ),
    };
    let spec_h = spec_height(s, c.cb_h, pbv).map(|h| clamp_height(s, h, c.cb_h, pbv));
    // `aspect-ratio`: the width decides an automatic height
    let ratio_h = ratio_height(b, cw, pbh, pbv)
        .filter(|_| forced_h.is_none() && spec_h.is_none())
        .map(|h| clamp_height(s, h, c.cb_h, pbv));
    let definite_h = match soft_h {
        Some(_) => None,
        None => forced_h.or(spec_h).or(ratio_h),
    };
    // quirks mode: percentages see through boxes of automatic height, and
    // `html` and `body` fill the window
    let is = |tag| b.node.is_some_and(|n| ctx.doc.is(n, tag));
    let quirks = ctx.doc.quirks && !b.is_out_of_flow();
    let page_box = quirks && (is("html") || is("body"));
    let fills = c.cb_h.filter(|_| page_box && definite_h.is_none());
    let fills = fills.map(|h| (h - m[0].unwrap_or(0.0) - m[2].unwrap_or(0.0) - pbv).max(0.0));
    // (not flex items and cells)
    let see_through = quirks && (b.atomic || !c.bfc_root);
    let inner_h = definite_h.or(fills).or(c.cb_h.filter(|_| see_through));
    let own_bfc = c.bfc_root || is_bfc_root(b) || bfc.is_none();
    let flow = is_flow_container(b) && !replaced;
    let collapse_top = !own_bfc && flow && pad[0] == 0.0 && bor[0] == 0.0;
    let min_h_zero = s.min_height.resolve_opt(c.cb_h).unwrap_or(0.0) <= 0.0;
    let collapse_bottom =
        !own_bfc && flow && pad[2] == 0.0 && bor[2] == 0.0 && definite_h.is_none() && min_h_zero;

    // a transformed box is a containing block for absolute and fixed
    // descendants, like a positioned one
    let transformed = s.transform.is_set() && b.node.is_some();
    let positioned = (s.position != Position::Static || transformed) && b.node.is_some();
    if positioned {
        ctx.positioned.borrow_mut().push(b.node.unwrap());
    }
    if transformed {
        ctx.transformed.borrow_mut().push(b.node.unwrap());
    }
    // text decorations propagate to in-flow descendants only
    let deco = {
        let parent = if b.atomic || b.is_out_of_flow() {
            Default::default()
        } else {
            ctx.deco.borrow().last().copied().unwrap_or_default()
        };
        crate::Decoration::with(parent, s)
    };
    ctx.deco.borrow_mut().push(deco);

    ctx.basis.set(Basis {
        h: inner_h
            .filter(|_| !matches!(b.kind, BoxKind::Block(BlockKind::Grid | BlockKind::Table))),
        stretch: false,
    });

    // ---- content ----
    let content_x = bor[3] + pad[3];
    // a fieldset's rendered legend straddles the top border: it is laid
    // out shrink-to-fit, the border is drawn at its vertical middle, and
    // the content starts below it
    let legend = b.legend.as_ref().map(|lg| layout_legend(ctx, lg, cw));
    let legend_extra = legend.as_ref().map_or(0.0, |l| (l.h - bor[0]).max(0.0));
    let content_y = bor[0] + pad[0] + legend_extra;
    let mut out = if replaced {
        ContentOut {
            empty: false,
            ..Default::default()
        }
    } else {
        match b.kind {
            BoxKind::Block(BlockKind::Flex) => flex::layout(ctx, b, cw, definite_h, limits),
            BoxKind::Block(BlockKind::Grid) => grid::layout(ctx, b, cw, definite_h, limits),
            BoxKind::Block(BlockKind::Table) => table::layout(ctx, b, cw, cw + pbh, definite_h),
            _ => {
                let span_w = ctx.span_w.get();
                if own_bfc {
                    ctx.span_w.set(None);
                }
                let clamp = s.line_clamp.filter(|_| own_bfc);
                let cols = multicol::Columns::of(s, cw);
                if cols.is_some() {
                    ctx.span_w.set(Some(cw));
                }
                let record = clamp.is_some() || cols.is_some();
                ctx.lines.set(ctx.lines.get() + record as u32);
                // the content is laid out as one column, then cut
                let one = cols.as_ref().map_or(cw, |c| c.w);
                let mut own = Floats::default();
                let (floats, bx, by): (&mut Floats, f32, f32) = match bfc {
                    Some(p) if !own_bfc => (p.floats, p.cb_x + ml + content_x, p.y + content_y),
                    _ => (&mut own, 0.0, 0.0),
                };
                let mut r = if has_block_children(b) {
                    layout_blocks(
                        ctx,
                        b,
                        one,
                        inner_h,
                        floats,
                        bx,
                        by,
                        absorbed && collapse_top,
                    )
                } else {
                    inline::layout(ctx, b, one, inner_h, floats, bx, by)
                };
                if own_bfc {
                    let fb = floats.bottom();
                    if fb > r.height + r.mb_pending.resolve() {
                        r.height = fb;
                        r.mb_pending = Margin::default();
                    }
                }
                ctx.span_w.set(span_w);
                ctx.lines.set(ctx.lines.get() - record as u32);
                if let Some(cols) = cols {
                    let max = s.max_height.as_ref().and_then(|_| {
                        let m = clamp_height(s, f32::MAX, c.cb_h, pbv);
                        (m < f32::MAX).then_some(m)
                    });
                    multicol::cut(b, cw, cols, definite_h, max, &mut r);
                }
                if let Some(n) = clamp {
                    ellipsis::clamp(ctx, b, &mut r, n);
                }
                r
            }
        }
    };

    ctx.basis.set(basis);

    let mt = m[0].unwrap_or(0.0);
    let mb = m[2].unwrap_or(0.0);
    // (content that doesn't fit makes the box taller than its ratio, unless
    // it is clipped or `min-height` says otherwise)
    let grows = ratio_h.is_some() && ratio_grows(s);
    let mut natural_h = out.height;
    if !collapse_bottom {
        natural_h += out.mb_pending.resolve();
    }
    let mut ch = match definite_h.filter(|_| !grows) {
        Some(h) => h,
        None => {
            let mut h = natural_h;
            h = h.max(fills.unwrap_or(0.0)).max(ratio_h.unwrap_or(0.0));
            // size containment: as if empty
            if is_size_contained(b) && s.container_type == ContainerType::Size {
                h = 0.0;
            }
            soft_h.unwrap_or_else(|| clamp_height(s, h.max(0.0), c.cb_h, pbv))
        }
    };
    if let Some((rw, rh)) = rsize {
        ch = forced_h.unwrap_or(rh);
        // made wider or narrower than its own width: the ratio decides
        if (rw - cw).abs() > 0.01 && spec_h.is_none() && c.height.is_none() && !block_math {
            if let Some(r) = replaced_ratio(ctx, b).filter(|r| *r > 0.0) {
                ch = clamp_height(s, cw / r, c.cb_h, pbv);
            }
        }
    }
    // margins collapse through an empty box whose height is auto or zero
    // (CSS 2.1 §8.3.1), not only an auto one like `collapse_bottom`
    let through_ok = !own_bfc
        && flow
        && pad[2] == 0.0
        && bor[2] == 0.0
        && definite_h.is_none_or(|h| h <= 0.0)
        && min_h_zero;
    let collapsed_through = collapse_top && through_ok && out.empty && ch <= 0.0;
    let mb_out = if collapsed_through {
        out.mb_pending.add_px(mt).add_px(mb)
    } else if collapse_bottom {
        out.mb_pending.add_px(mb)
    } else {
        Margin::of(mb)
    };

    let frag = build_frag(
        ctx,
        b,
        c,
        &mut out,
        Size {
            cw,
            ch,
            pad,
            block_math,
            legend,
        },
    );

    ctx.deco.borrow_mut().pop();
    if transformed {
        ctx.transformed.borrow_mut().pop();
    }
    if positioned {
        ctx.positioned.borrow_mut().pop();
    }
    let content_h = match replaced {
        true => frag.rect.h,
        false => natural_h.max(0.0) + pbv + legend_extra,
    };
    let mut laid = Laid {
        content_h,
        frag,
        margin: [mt, mr, mb, ml],
        mb_out,
        collapsed_through,
        first_baseline: out.first_baseline.map(|v| v + content_y + out.caps_top),
        last_baseline: out.last_baseline.map(|v| v + content_y + out.caps_top),
        inline_baseline: (out.inline_baseline.or(out.first_baseline))
            .map(|v| v + content_y + out.caps_top),
        again: None,
    };
    laid.keep_baselines_inside();
    laid
}

/// A fieldset's legend, laid out at its margin offset.
struct Legend {
    frag: Fragment,
    ml: f32,
    mr: f32,
    /// Height with the margins.
    h: f32,
}

#[inline(never)]
fn layout_legend<'a>(ctx: &Ctx<'a>, b: &'a LBox, cw: f32) -> Box<Legend> {
    let mut cons = Constraints::new(cw, None, WidthMode::Shrink(cw));
    cons.bfc_root = true;
    let laid = layout_box(ctx, b, &cons, None, false);
    let (h, [mt, mr, _, ml]) = (laid.outer_h(), laid.margin);
    let mut frag = laid.frag;
    shift(&mut frag, ml, mt);
    Box::new(Legend { frag, ml, mr, h })
}

/// The used size of a box: its content box, padding and legend.
struct Size {
    cw: f32,
    ch: f32,
    pad: [f32; 4],
    block_math: bool,
    legend: Option<Box<Legend>>,
}

/// The fragment of a box whose content is laid out. Not part of
/// `layout_box`, to keep its stack frame small: it recurses once per level
/// of nesting.
#[inline(never)]
fn build_frag(ctx: &Ctx, b: &LBox, c: &Constraints, out: &mut ContentOut, size: Size) -> Fragment {
    let s = &b.style;
    let Size {
        cw,
        ch,
        pad,
        block_math,
        legend,
    } = size;
    let bor = s.border_width;
    let (pbh, pbv) = (hsum(&pad) + hsum(&bor), vsum(&pad) + vsum(&bor));
    let legend_extra = legend.as_ref().map_or(0.0, |l| (l.h - bor[0]).max(0.0));
    let (content_x, content_y) = (bor[3] + pad[3], bor[0] + pad[0] + legend_extra);
    let kind = match &b.kind {
        BoxKind::Image { node, .. } => FragKind::Image { node: *node },
        BoxKind::Control(ctl) => FragKind::Control(ctl.clone()),
        BoxKind::Embed => FragKind::Embed,
        _ => FragKind::Box,
    };
    // an <svg>: its scene, drawn in the content box
    let mut svg_shapes = Vec::new();
    let kind = match (&kind, b.node) {
        (FragKind::Embed, Some(n)) if is_svg(ctx, n) => {
            let (scene, shapes) = crate::svg::build(ctx.doc, ctx.styles, ctx.fonts, n, cw, ch);
            svg_shapes = shapes;
            FragKind::Svg(std::sync::Arc::new(scene))
        }
        _ => kind,
    };
    let mut frag = Fragment::new(
        b.node,
        s.clone(),
        kind,
        Rect::new(
            0.0,
            0.0,
            cw + pbh,
            ch + pbv + legend_extra + out.caps_top + out.caps_bottom,
        ),
    );
    frag.broken_icon = b.broken_icon;
    frag.border = bor;
    frag.caps = [out.caps_top, out.caps_bottom];
    if matches!(b.kind, BoxKind::Block(BlockKind::Table)) && s.border_collapse {
        // the halves held in the layout border draw as whole lines
        frag.paint_border = Some(bor.map(|w| w * 2.0));
    }
    frag.padding = pad;
    frag.clip = !b.is_replaced()
        && (s.overflow_x != Overflow::Visible || s.overflow_y != Overflow::Visible);
    frag.positioned = s.position != Position::Static || s.transform.is_set();
    frag.grid = out.grid.take();
    frag.sticky = crate::sticky::Sticky::of(s, c.cb_w);
    let mut children = std::mem::take(&mut out.children);
    for ch in &mut children {
        shift(ch, content_x, content_y + out.caps_top);
    }
    let mut caps = std::mem::take(&mut out.caps_top_frags);
    for mut c in std::mem::take(&mut out.caps_bottom_frags) {
        shift(&mut c, 0.0, out.caps_top + ch + pbv);
        caps.push(c);
    }
    caps.extend(children);
    frag.children = caps;
    if matches!(b.kind, BoxKind::Math) {
        let m = math_out(ctx, b);
        let dx = if block_math {
            ((cw - m.w) / 2.0).max(0.0)
        } else {
            0.0
        };
        for mut f in m.frags {
            shift(&mut f, content_x + dx, content_y);
            frag.children.push(f);
        }
    }
    for sh in svg_shapes {
        let mut r = sh.rect;
        r.translate(content_x, content_y);
        frag.children.push(Fragment::new(
            Some(sh.node),
            sh.style,
            FragKind::SvgShape,
            r,
        ));
    }
    if let Some(l) = legend {
        let mut lf = l.frag;
        shift(&mut lf, content_x, 0.0);
        frag.border_top_inset = ((l.h - bor[0]) / 2.0).max(0.0);
        frag.border_gap = Some((lf.rect.x - l.ml, lf.rect.right() + l.mr));
        frag.children.insert(0, lf);
    }

    // list marker
    if let (BoxKind::Block(BlockKind::ListItem), Some(text)) = (&b.kind, &b.marker) {
        frag.children.insert(
            0,
            marker(
                ctx,
                b,
                text,
                (content_x, cw),
                out.first_baseline.map(|v| v + content_y),
                content_y,
            ),
        );
    }

    if !out.lines.is_empty() {
        // things put before the lines' fragments
        let first = usize::from(frag.border_gap.is_some())
            + usize::from(
                matches!(b.kind, BoxKind::Block(BlockKind::ListItem)) && b.marker.is_some(),
            );
        frag.lines = std::mem::take(&mut out.lines);
        for l in &mut frag.lines {
            l.top += content_y;
            l.bottom += content_y;
            l.baseline += content_y;
            l.right += content_x;
            l.kids = l.kids.start + first..l.kids.end + first;
        }
    }
    frag
}

/// The math layout of a `<math>` box (cheap enough to redo: it is only
/// asked for twice, for the size and for the fragments).
pub(crate) fn math_out(ctx: &Ctx, b: &LBox) -> crate::math::MathOut {
    match b.node {
        Some(n) => crate::math::layout_root(ctx, n, &b.style),
        None => crate::math::MathOut {
            w: 0.0,
            asc: 0.0,
            desc: 0.0,
            frags: Vec::new(),
        },
    }
}

/// Is `n` an `<svg>` element (in the SVG namespace, or the HTML parser's
/// `svg` before it knows better)?
fn is_svg(ctx: &Ctx, n: cs_dom::NodeId) -> bool {
    ctx.doc.tag(n) == Some("svg")
}

fn marker(
    ctx: &Ctx,
    b: &LBox,
    text: &str,
    (content_x, cw): (f32, f32),
    first_baseline: Option<f32>,
    content_y: f32,
) -> Fragment {
    let s = &b.style;
    let fi = ctx.font(s);
    let lh = fi.grid_line.unwrap_or_else(|| s.line_height_px());
    let half_leading = crate::inline::leading_above(lh, &fi);
    let baseline = first_baseline.unwrap_or(content_y + half_leading + fi.m.ascent);
    let em = s.font_size;
    let bullet = drawn_marker(text);
    let rect = if let Some(shape) = bullet {
        let d = marker_size(shape, em);
        // an inside marker is in a box of its own, on the baseline
        let inside = b.node.is_none();
        let baseline = if inside { content_y } else { baseline };
        let cx = if inside {
            if s.rtl {
                content_x + cw - d / 2.0
            } else {
                content_x + d / 2.0
            }
        } else if s.rtl {
            content_x + cw + em * 0.9
        } else {
            content_x - em * 0.9
        };
        let cy = baseline - fi.m.x_height.max(em * 0.4) / 2.0;
        Rect::new(cx - d / 2.0, cy - d / 2.0, d, d)
    } else {
        let w = ctx.shape(&fi, text).width + ctx.shape(&fi, " ").width;
        Rect::new(
            if s.rtl {
                content_x + cw + ctx.shape(&fi, " ").width
            } else {
                content_x - w
            },
            baseline - fi.m.ascent,
            w,
            fi.m.ascent + fi.m.descent,
        )
    };
    let mut st = (**s).clone();
    st.background_color = cs_css::values::CColor::Rgba(cs_css::Color::TRANSPARENT);
    st.border_width = [0.0; 4];
    let mut f = Fragment::new(
        b.node,
        std::sync::Arc::new(st),
        FragKind::Marker {
            text: match s.rtl {
                // what is around the text makes it run like the list
                true => format!("\u{200F}{text}\u{200F}"),
                false => text.to_string(),
            },
            font: fi.spec.clone(),
            baseline,
            bullet,
        },
        rect,
    );
    f.positioned = false;
    f
}

/// Normal flow of block-level children (content-box coordinates).
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn layout_blocks<'a>(
    ctx: &Ctx<'a>,
    b: &'a LBox,
    cw: f32,
    ch: Option<f32>,
    floats: &mut Floats,
    bx: f32,
    by: f32,
    absorbed: bool,
) -> ContentOut {
    let mut out = ContentOut {
        empty: true,
        ..Default::default()
    };
    let mut cursor = 0.0f32;
    let mut pending = Margin::default();
    let mut absorbing = absorbed;
    for child in &b.children {
        let here = cursor + if absorbing { 0.0 } else { pending.resolve() };
        if child.is_abs() {
            out.children.push(ctx.defer_abs(
                child,
                ctx.nearest_positioned(),
                (if b.style.rtl { cw } else { 0.0 }, here),
                b.style.rtl,
            ));
            continue;
        }
        if child.is_float() {
            let f = place_float(ctx, child, cw, ch, floats, bx, by, here);
            out.children.push(f);
            continue;
        }
        if !child.is_in_flow_block() {
            continue;
        }
        let cs = &child.style;
        let chain = top_chain(child, cw);
        let mut y = if absorbing {
            cursor
        } else {
            cursor + pending.add(chain).resolve()
        };
        let mut cleared = false;
        if cs.clear != Clear::None {
            if let Some(cy) = floats.clear_y(cs.clear) {
                let cy = cy - by;
                if cy > y {
                    y = cy;
                    cleared = true;
                }
            }
        }
        let child_bfc = is_bfc_root(child);
        // a new BFC must not overlap floats
        let (mut x_off, mut avail) = (0.0, cw);
        if child_bfc && floats.intrudes(by + y, 1.0, bx, bx + cw) {
            let (l, r) = floats.band(by + y, 1.0, bx, bx + cw);
            // its margins may reach under them
            let m = margins(cs, cw).map(|m| m.unwrap_or(0.0));
            x_off = (l - bx - m[3]).max(0.0);
            avail = (r - bx + m[1]).min(cw) - x_off;
        }
        let collapse = !cleared && collapses_top(child, cw);
        // a box across all columns, laid out under everything before it
        let span = ctx.span_w.get().filter(|_| cs.column_style().span_all);
        if span.is_some() {
            y = y.max(floats.bottom() - by);
            x_off = 0.0;
        }
        let laid = {
            let mut cons = match span {
                Some(w) => Constraints::new(w, ch, WidthMode::Fill(w)),
                None => Constraints::new(cw, ch, WidthMode::Fill(avail)),
            };
            cons.align = b.style.text_align;
            cons.rtl = b.style.rtl;
            let pos = if child_bfc {
                None
            } else {
                Some(BfcPos {
                    floats: &mut *floats,
                    cb_x: bx + x_off,
                    y: by + y,
                })
            };
            layout_box(ctx, child, &cons, pos, collapse)
        };
        let mut frag = laid.frag;
        let (dx, dy) = rel_offset(cs, cw, ch);
        frag.rect.x = x_off + laid.margin[3] + dx;
        frag.rect.y = y + dy;
        if laid.collapsed_through && !cleared {
            if !absorbing {
                pending = pending.add(chain).add(laid.mb_out);
            }
        } else {
            cursor = y + frag.rect.h;
            pending = laid.mb_out;
            absorbing = false;
            if out.first_baseline.is_none() {
                out.first_baseline = laid.first_baseline.map(|v| v + y);
            }
            if let Some(v) = laid.last_baseline {
                out.last_baseline = Some(v + y);
            }
            if let Some(v) = laid.inline_baseline {
                out.inline_baseline = Some(v + y);
            }
            out.empty = false;
        }
        out.children.push(frag);
    }
    out.height = cursor;
    out.mb_pending = if absorbing {
        Margin::default()
    } else {
        pending
    };
    out
}

/// Lay out a float and place it in the BFC at or below the local
/// position `y` of the content box whose origin is (`bx`, `by`) in BFC
/// coordinates. Returns the fragment relative to that content box.
#[allow(clippy::too_many_arguments)]
pub(crate) fn place_float<'a>(
    ctx: &Ctx<'a>,
    child: &'a LBox,
    cw: f32,
    ch: Option<f32>,
    floats: &mut Floats,
    bx: f32,
    by: f32,
    y: f32,
) -> Fragment {
    let mut cons = Constraints::new(cw, ch, WidthMode::Shrink(cw));
    cons.bfc_root = true;
    let laid = layout_box(ctx, child, &cons, None, false);
    let mut y = by + y;
    if child.style.clear != Clear::None {
        if let Some(cy) = floats.clear_y(child.style.clear) {
            y = y.max(cy);
        }
    }
    let left = child.style.float != Float::Right;
    let (fx, fy) = floats.place(laid.outer_w(), laid.outer_h(), y, bx, bx + cw, left);
    let (dx, dy) = rel_offset(&child.style, cw, ch);
    let mut f = laid.frag;
    f.rect.x = fx - bx + laid.margin[3] + dx;
    f.rect.y = fy - by + laid.margin[0] + dy;
    f
}

/// The width-to-height ratio of a replaced box.
fn replaced_ratio(ctx: &Ctx, b: &LBox) -> Option<f32> {
    b.style
        .aspect_ratio
        .or_else(|| natural_size(ctx, b, None, 0.0).1)
}

/// The border-box width that a replaced box `h` tall gets from its ratio.
pub(crate) fn width_for(ctx: &Ctx, b: &LBox, h: f32, cb_w: f32) -> Option<f32> {
    let s = &b.style;
    let pad = padding(s, cb_w);
    let pbh = hsum(&pad) + hsum(&s.border_width);
    let pbv = vsum(&pad) + vsum(&s.border_width);
    let ratio = replaced_ratio(ctx, b).filter(|_| s.width_is_auto())?;
    let w = (h - pbv).max(0.0) * ratio;
    Some(clamp_width(s, w, Some(cb_w), pbh) + pbh)
}

/// The height a replaced box has without its own limits, if it has one.
pub(crate) fn natural_height(ctx: &Ctx, b: &LBox, pbh: f32) -> Option<f32> {
    Some(natural_size(ctx, b, None, pbh).0?.1)
}

/// The natural size and ratio of a replaced box; `pbh` is its horizontal
/// padding and border.
fn natural_size(
    ctx: &Ctx,
    b: &LBox,
    cb_w: Option<f32>,
    pbh: f32,
) -> (Option<(f32, f32)>, Option<f32>) {
    let s = &b.style;
    match &b.kind {
        BoxKind::Image { natural, .. } => (
            *natural,
            natural.and_then(|(w, h)| (h > 0.0).then(|| w / h)),
        ),
        BoxKind::Control(c) => (Some(control_size(ctx, b, c)), None),
        BoxKind::Embed => {
            let m = margins(s, cb_w.unwrap_or(0.0));
            let taken = pbh + m[1].unwrap_or(0.0) + m[3].unwrap_or(0.0);
            embed_size(ctx, b, cb_w.map_or(0.0, |w| (w - taken).max(0.0)))
        }
        BoxKind::Math => {
            let m = math_out(ctx, b);
            (Some((m.w, m.asc + m.desc)), None)
        }
        _ => (None, None),
    }
}

/// Size of a replaced element's content box (CSS2 §10.3.2, §10.6.2, §10.4).
/// `cb_w` is None while computing intrinsic sizes (percentages act as auto).
pub(crate) fn replaced_size(
    ctx: &Ctx,
    b: &LBox,
    cb_w: Option<f32>,
    cb_h: Option<f32>,
) -> (f32, f32) {
    let s = &b.style;
    let pad = padding(s, cb_w.unwrap_or(0.0));
    let bor = s.border_width;
    let pbh = hsum(&pad) + hsum(&bor);
    let pbv = vsum(&pad) + vsum(&bor);
    let (natural, ratio) = natural_size(ctx, b, cb_w, pbh);
    let ratio = s.aspect_ratio.or(ratio);
    let sw = spec_width(s, cb_w, pbh);
    let sh = spec_height(s, cb_h, pbv);
    let (mut w, mut h) = match (sw, sh) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (
            w,
            ratio
                .filter(|r| *r > 0.0)
                .map(|r| w / r)
                .or(natural.map(|n| n.1))
                .unwrap_or(0.0),
        ),
        (None, Some(h)) => (
            ratio.map(|r| h * r).or(natural.map(|n| n.0)).unwrap_or(0.0),
            h,
        ),
        (None, None) => natural.unwrap_or((0.0, 0.0)),
    };
    let w2 = clamp_width(s, w, cb_w, pbh);
    if (w2 - w).abs() > 0.01 {
        if sh.is_none() {
            if let Some(r) = ratio.filter(|r| *r > 0.0) {
                h = w2 / r;
            }
        }
        w = w2;
    }
    let h2 = clamp_height(s, h, cb_h, pbv);
    if (h2 - h).abs() > 0.01 {
        if sw.is_none() {
            if let Some(r) = ratio {
                w = clamp_width(s, h2 * r, cb_w, pbh);
            }
        }
        h = h2;
    }
    (w.max(0.0), h.max(0.0))
}

fn attr_px(v: Option<&str>) -> Option<f32> {
    let v = v?.trim();
    let num: String = v
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if v.ends_with('%') {
        return None;
    }
    num.parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .map(|v| v.min(cs_css::values::MAX_PX))
}

/// The natural size and ratio of an embedded box with `room` beside it.
fn embed_size(ctx: &Ctx, b: &LBox, room: f32) -> (Option<(f32, f32)>, Option<f32>) {
    let Some(n) = b.node else {
        return (Some((300.0, 150.0)), Some(2.0));
    };
    let doc = ctx.doc;
    let svg = doc.element(n).is_some_and(|e| e.name == "svg");
    // an SVG length can have any unit; those are left to the cascade
    let attr = |name: &str| {
        let v = doc.attr(n, name)?.trim();
        let number = v.strip_suffix("px").unwrap_or(v);
        attr_px(Some(v)).filter(|_| !svg || number.parse::<f32>().is_ok())
    };
    let (aw, ah) = (attr("width"), attr("height"));
    let vb = doc
        .attr(n, "viewBox")
        .or_else(|| doc.attr(n, "viewbox"))
        .and_then(|v| {
            let p: Vec<f32> = v
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|s| !s.is_empty())
                .filter_map(|s| s.parse().ok())
                .collect();
            // the ratio of a hostile viewBox ("1e308 1") must stay usable
            (p.len() == 4 && p[2] > 0.0 && p[3] > 0.0)
                .then(|| p[2] / p[3])
                .filter(|r| r.is_finite())
                .map(|r| r.clamp(1.0e-6, 1.0e6))
        });
    match (aw, ah) {
        (Some(w), Some(h)) => (Some((w, h)), if h > 0.0 { Some(w / h) } else { None }),
        (Some(w), None) => (Some((w, vb.map(|r| w / r).unwrap_or(150.0))), vb),
        (None, Some(h)) => (Some((vb.map(|r| h * r).unwrap_or(300.0), h)), vb),
        (None, None) => match vb {
            // as wide as there is room
            Some(r) if svg => (Some((room, room / r)), Some(r)),
            _ if svg => (Some((300.0, 150.0)), None),
            _ => (Some((300.0, 150.0)), Some(2.0)),
        },
    }
}

/// Chromium rounds a font's ascent, descent and line gap to whole pixels
/// before adding them up, so a control's `normal` line is an integer high.
pub(crate) fn rounded_line(fi: &crate::FontInfo) -> (f32, f32, f32) {
    let (a, d) = (fi.m.ascent.round(), fi.m.descent.round());
    (a, d, a + d + fi.m.line_gap.round())
}

/// A positive integer attribute (`size`, `cols`, `rows`), or `default`.
fn attr_count(doc: &cs_dom::Document, n: Option<cs_dom::NodeId>, name: &str, default: f32) -> f32 {
    n.and_then(|n| doc.attr(n, name))
        .and_then(|v| v.trim().parse::<i32>().ok())
        .filter(|v| *v > 0)
        .map_or(default, |v| v as f32)
}

/// The content-box size of a form control with `auto` width and height:
/// what Chromium's `LayoutTextControl` and friends use.
fn control_size(ctx: &Ctx, b: &LBox, c: &Control) -> (f32, f32) {
    let s = &b.style;
    let fi = ctx.font(s);
    let lh = match s.line_height {
        _ if fi.grid_line.is_some() => crate::inline::line_height(s, &fi),
        LineHeight::Normal => rounded_line(&fi).2,
        _ => s.line_height_px(),
    };
    let chars = ctx.fonts.char_widths(&fi.spec);
    match c {
        Control::Text { .. } => {
            let size = attr_count(ctx.doc, b.node, "size", 20.0);
            let w = match chars {
                // `size` average characters plus the widest glyph's excess
                Some((avg, max)) => avg * size + (max - avg).max(0.0),
                None => s.font_size * 10.0,
            };
            (w, lh)
        }
        Control::Button(label) => (ctx.shape(&fi, label).width, lh),
        Control::Checkbox(_) | Control::Radio(_) => (13.0, 13.0),
        Control::Select(label) => {
            // the widest option, rounded up, plus room for the arrow
            let mut w = ctx.shape(&fi, label).width;
            if let Some(n) = b.node {
                for o in ctx.doc.descendants(n).filter(|&o| ctx.doc.is(o, "option")) {
                    let t = ctx.doc.text_content(o);
                    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
                    w = w.max(ctx.shape(&fi, &t).width);
                }
            }
            (w.ceil() + 12.0, lh)
        }
        Control::List { size, .. } => {
            let mut w = 0.0f32;
            if let Some(n) = b.node {
                for o in ctx.doc.options(n) {
                    w = w.max(ctx.shape(&fi, &ctx.doc.option_text(o)).width);
                }
            }
            (w.ceil() + 12.0, lh * *size as f32)
        }
        Control::TextArea(_) => {
            let cols = attr_count(ctx.doc, b.node, "cols", 20.0);
            let rows = attr_count(ctx.doc, b.node, "rows", 2.0);
            // columns of average characters plus a scrollbar's room
            let w = chars.map_or(s.font_size * 12.0, |(avg, _)| avg * cols + 16.0);
            (w, lh * rows)
        }
        Control::Progress(_) => (s.font_size * 10.0, s.font_size),
        Control::Color(_) => (50.0, 27.0),
        Control::Range(_) => (129.0, 16.0),
        Control::Meter(..) => (s.font_size * 5.0, s.font_size),
    }
}

/// The root element in the initial containing block.
pub(crate) fn layout_root<'a>(ctx: &Ctx<'a>, b: &'a LBox) -> Fragment {
    let mut c = Constraints::new(ctx.vw, Some(ctx.vh), WidthMode::Fill(ctx.vw));
    c.bfc_root = true;
    let laid = layout_box(ctx, b, &c, None, false);
    let mut f = laid.frag;
    let (dx, dy) = rel_offset(&b.style, ctx.vw, Some(ctx.vh));
    f.rect.x = laid.margin[3] + dx;
    f.rect.y = laid.margin[0] + dy;
    f
}

/// Lay out an absolutely positioned box against its containing block
/// (`cb`, document coordinates: the padding box `whole` or a grid area in
/// it); `at` is where in `stat` its static position is (`all`: the room for
/// that without a grid area). Returns the fragment in document coordinates.
pub(crate) fn layout_abs<'a>(
    ctx: &Ctx<'a>,
    b: &'a LBox,
    (cb, whole): (Rect, Rect),
    (stat, all): (Rect, Rect),
    at: AbsAt,
    rtl: bool,
) -> Fragment {
    let s = &b.style;
    let pad = padding(s, cb.w);
    let bor = s.border_width;
    let pbh = hsum(&pad) + hsum(&bor);
    let pbv = vsum(&pad) + vsum(&bor);
    let m = margins(s, cb.w);
    let left = s.inset[3].resolve(cb.w);
    let right = s.inset[1].resolve(cb.w);
    let top = s.inset[0].resolve(cb.h);
    let bottom = s.inset[2].resolve(cb.h);
    let replaced = b.is_replaced();

    // `justify-self` and `align-self` between insets that are both set
    let between = |own: Align, a: Option<f32>, b: Option<f32>| {
        let own = match own {
            Align::Auto | Align::Normal | Align::Stretch => return None,
            Align::Baseline => Align::Start,
            Align::LastBaseline => Align::End,
            own => own,
        };
        (a.is_some() && b.is_some()).then_some(own)
    };
    let across = between(s.justify_self, left, right).map(|a| side(a, s.rtl != rtl, rtl));
    let down = between(s.align_self, top, bottom).map(|a| side(a, false, false));

    // width
    let (ml0, mr0) = (m[3].unwrap_or(0.0), m[1].unwrap_or(0.0));
    let room = cb.w - left.unwrap_or(0.0) - right.unwrap_or(0.0) - ml0 - mr0 - pbh;
    let room = if left.is_none() && right.is_none() {
        let beside = match at[0].0 {
            0.0 => cb.x + cb.w - stat.x,
            1.0 => stat.x + stat.w - cb.x,
            _ => 0.0,
        };
        (beside - ml0 - mr0 - pbh).max(room.min(cb.w))
    } else {
        room
    };
    let own = replaced.then(|| replaced_size(ctx, b, Some(cb.w), Some(cb.h)));
    // a drawing with only a ratio is as wide as the room
    let fills = own.is_some_and(|(w, _)| w > room.max(0.0))
        && s.width_is_auto()
        && spec_height(s, Some(cb.h), pbv).is_none()
        && natural_size(ctx, b, None, 0.0).0 == Some((0.0, 0.0));
    let spec_w = if let Some((w, _)) = own {
        Some(if fills { room.max(0.0) } else { w })
    } else {
        used_spec_width(ctx, b, cb.w, room, pbh)
    };
    // `aspect-ratio`: a height that is set, or stretched between `top` and
    // `bottom`, decides an automatic width
    let stretched_h = match (top, bottom) {
        (Some(t), Some(bo)) if left.is_none() || right.is_none() => {
            let (mt, mb) = (m[0].unwrap_or(0.0), m[2].unwrap_or(0.0));
            Some((cb.h - t - bo - mt - mb - pbv).max(0.0))
        }
        _ => None,
    };
    let from_stretch = spec_w.is_none() && spec_height(s, Some(cb.h), pbv).is_none();
    let spec_w = spec_w
        .or_else(|| ratio_width(b, Some(cb.h), pbh, pbv))
        .or_else(|| {
            let h = clamp_height(s, stretched_h?, Some(cb.h), pbv);
            ratio_width_of(b, h, pbh, pbv).filter(|_| from_stretch)
        });
    // with a ratio, only a height that gave the width stays stretched
    let keeps_ratio = box_ratio(b).is_some() && !(from_stretch && stretched_h.is_some());
    let cw = match (spec_w, left, right) {
        (Some(w), _, _) => w,
        (None, Some(_), Some(_)) if across.is_none() => room.max(0.0),
        _ => keyword_width(ctx, b, SizeKw::FitContent, room),
    };
    let cw = if replaced {
        cw
    } else {
        used_clamp_width(ctx, b, cw, cb.w, room, pbh)
    };
    let bw = cw + pbh;
    let (ml, mr) = match (left, right, m[3], m[1]) {
        (Some(l), Some(r), None, None) => {
            let free = cb.w - l - r - bw;
            if free >= 0.0 {
                (free / 2.0, free / 2.0)
            } else if rtl {
                (free, 0.0)
            } else {
                (0.0, free)
            }
        }
        (Some(l), Some(r), None, Some(mr)) => (cb.w - l - r - bw - mr, mr),
        (Some(l), Some(r), Some(ml), None) => (ml, cb.w - l - r - bw - ml),
        _ => (ml0, mr0),
    };

    // height
    let spec_h = if let Some((_, h)) = own {
        (!fills).then_some(h)
    } else {
        spec_height(s, Some(cb.h), pbv)
    };
    let (mt0, mb0) = (m[0].unwrap_or(0.0), m[2].unwrap_or(0.0));
    let forced = match (spec_h, top, bottom) {
        (Some(h), _, _) => Some(clamp_height(s, h, Some(cb.h), pbv) + pbv),
        (None, Some(t), Some(bo)) if !replaced && !keeps_ratio && down.is_none() => Some(
            clamp_height(
                s,
                (cb.h - t - bo - mt0 - mb0 - pbv).max(0.0),
                Some(cb.h),
                pbv,
            ) + pbv,
        ),
        _ => None,
    };
    let mut cons = Constraints::new(cb.w, Some(cb.h), WidthMode::Exact(bw));
    cons.height = forced;
    cons.bfc_root = true;
    let laid = layout_box(ctx, b, &cons, None, false);
    let mut f = laid.frag;
    let bh = f.rect.h;
    let (mt, mb) = match (top, bottom, m[0], m[2]) {
        (Some(t), Some(bo), None, None) => {
            let free = cb.h - t - bo - bh;
            if free >= 0.0 {
                (free / 2.0, free / 2.0)
            } else {
                (0.0, free)
            }
        }
        _ => (mt0, mb0),
    };
    // where the margin box starts in its static position; a safe one moves
    // to the start of `all` if it doesn't fit in the containing block either
    let place = |i: usize, (pos, room): (f32, f32), size: f32, (lo, len): (f32, f32), start| {
        let all = [(all.x, all.w), (all.y, all.h)][i];
        let (at, safe) = at[i];
        let free = room - size;
        let p = pos + free * at;
        match safe && free < 0.0 && (p < lo || p + size > lo + len) {
            true => all.0 + (all.1 - size) * start,
            false => p,
        }
    };
    // the same between insets, where one that is too large for the containing
    // block starts at its start
    let aligned = |al: Align, (lo, len): (f32, f32), (a, b): (f32, f32), size: f32, rev: bool| {
        let at = align_box(al, len - a - b, size, (Some(0.0), Some(0.0)), rev);
        match rev {
            true => {
                lo + (len - b - at - size)
                    .min(len - size)
                    .max((len - size).min(0.0))
            }
            false => lo + (a + at).min(len - size).max(0.0),
        }
    };
    let auto = |a: usize, b: usize| m[a].is_none() || m[b].is_none();
    let x = match (left, right) {
        (Some(l), Some(r)) if across.is_some() && !auto(1, 3) => {
            let al = across.unwrap_or(Align::Start);
            aligned(al, (cb.x, cb.w), (l, r), ml + bw + mr, rtl) + ml
        }
        (Some(l), r) if r.is_none() || !rtl => cb.x + l + ml,
        (_, Some(r)) => cb.x + cb.w - r - mr - bw,
        _ => {
            let start = if rtl { 1.0 } else { 0.0 };
            place(0, (stat.x, stat.w), ml + bw + mr, (whole.x, whole.w), start) + ml
        }
    };
    let y = match (top, bottom) {
        (Some(t), Some(bo)) if down.is_some() && !auto(0, 2) => {
            let al = down.unwrap_or(Align::Start);
            aligned(al, (cb.y, cb.h), (t, bo), mt + bh + mb, false) + mt
        }
        (Some(t), _) => cb.y + t + mt,
        (None, Some(bo)) => cb.y + cb.h - bo - mb - bh,
        (None, None) => place(1, (stat.y, stat.h), mt + bh + mb, (whole.y, whole.h), 0.0) + mt,
    };
    f.positioned = true;
    absolutize(&mut f, x, y);
    f
}
