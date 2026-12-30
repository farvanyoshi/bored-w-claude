//! Flexbox (CSS Flexible Box Layout 1): flex base sizes, automatic minimum
//! sizes, line collection, resolving flexible lengths with freezing,
//! stretch/start/end/center/baseline alignment, auto margins,
//! justify-content, align-content, gaps, `order` and reversed directions.

use cs_css::style::{Align, FlexDirection, FlexWrap, Justify, Overflow};
use cs_css::{ComputedStyle, LpAuto};
use cs_mem::LeanSort;

use crate::align::{align_box, is_safe, never_stretches, side, space_content, Baselines};
use crate::block::{
    self, finish_item, hsum, layout_box, margins, measure_item, padding, rel_offset, spec_height,
    spec_width, used_clamp_width, used_spec_width, vsum, Constraints, ContentOut, Laid, WidthMode,
};
use crate::boxes::{BlockKind, BoxKind, LBox};
use crate::fragment::Fragment;
use crate::{intrinsic, AbsAmong, AbsAt, Basis, Ctx};

const INF: f32 = 1.0e9;

struct Item<'a> {
    b: &'a LBox,
    /// Margins (top, right, bottom, left); None for auto.
    m: [Option<f32>; 4],
    base: f32,
    hypo: f32,
    min_main: f32,
    max_main: f32,
    target: f32,
    frozen: bool,
    viol: f32,
    grow: f32,
    shrink: f32,
    laid: Option<Laid>,
    /// Border-box cross size.
    cross: f32,
}

impl<'a> Item<'a> {
    fn main_margins(&self, row: bool) -> f32 {
        if row {
            self.m[1].unwrap_or(0.0) + self.m[3].unwrap_or(0.0)
        } else {
            self.m[0].unwrap_or(0.0) + self.m[2].unwrap_or(0.0)
        }
    }
    fn cross_margins(&self, row: bool) -> f32 {
        if row {
            self.m[0].unwrap_or(0.0) + self.m[2].unwrap_or(0.0)
        } else {
            self.m[1].unwrap_or(0.0) + self.m[3].unwrap_or(0.0)
        }
    }
    /// Its height when it fills a line of a row.
    fn stretched_h(&self, line: f32, cw: f32, ch: Option<f32>) -> f32 {
        let cs = &self.b.style;
        let pbv = vsum(&padding(cs, cw)) + vsum(&cs.border_width);
        let h = (line - self.cross_margins(true) - pbv).max(0.0);
        block::clamp_height(cs, h, ch, pbv) + pbv
    }
}

/// The used `align-self` of an item in a container of style `s`.
fn align_of(s: &ComputedStyle, b: &LBox) -> Align {
    let a = match b.style.align_self {
        Align::Auto => s.align_items,
        a => a,
    };
    match a {
        Align::Auto | Align::Normal | Align::Stretch if never_stretches(b) => Align::FlexStart,
        Align::Auto | Align::Normal => Align::Stretch,
        a => side(a, !is_row(s) && b.style.rtl != s.rtl, false),
    }
}

fn is_row(s: &ComputedStyle) -> bool {
    matches!(
        s.flex_direction,
        FlexDirection::Row | FlexDirection::RowReverse
    )
}

fn scrolls(o: Overflow) -> bool {
    matches!(o, Overflow::Scroll | Overflow::Auto)
}

/// How a container lays out its items.
struct Axes {
    row: bool,
    /// The items start where the text or the block ends.
    reverse: bool,
    /// They start on the right, or at the bottom.
    far: bool,
    wrap: bool,
    /// The lines start where the text or the block ends.
    wrap_reverse: bool,
    /// What doesn't fit along the items can be scrolled to.
    scrolls: bool,
}

impl Axes {
    fn of(s: &ComputedStyle) -> Axes {
        let row = is_row(s);
        let reverse = matches!(
            s.flex_direction,
            FlexDirection::RowReverse | FlexDirection::ColumnReverse
        );
        Axes {
            row,
            reverse,
            far: reverse != (row && s.rtl),
            wrap: s.flex_wrap != FlexWrap::NoWrap,
            wrap_reverse: s.flex_wrap == FlexWrap::WrapReverse,
            scrolls: scrolls(if row { s.overflow_x } else { s.overflow_y }),
        }
    }

    /// Line `li` of `lines` as counted from the top, or from the start for
    /// columns, and a number for the place of item `i` in it, likewise.
    fn order(&self, li: usize, lines: usize, i: usize) -> (usize, usize) {
        let li = if self.wrap_reverse {
            lines - 1 - li
        } else {
            li
        };
        (li, if self.reverse { usize::MAX - i } else { i })
    }

    /// Where the items of a line start, and the extra space between them.
    fn justify(&self, s: &ComputedStyle, free: f32, n: usize) -> (f32, f32) {
        let j = match s.justify_content {
            Justify::Left | Justify::Right if !self.row => Justify::Start,
            // the start of a scroller is where it can be scrolled to
            Justify::Normal | Justify::FlexStart if free < 0.0 && self.scrolls => Justify::Start,
            j => j,
        };
        space_content(j, free, n, self.reverse, self.far)
    }

    /// Where an absolutely positioned child goes, as fractions of the room
    /// there is: as if it were the only item. And whether it is centred only
    /// if it fits.
    fn alone(&self, s: &ComputedStyle, b: &LBox) -> AbsAt {
        let flip = |v: f32, far: bool| if far { 1.0 - v } else { v };
        let main = flip(self.justify(s, 1.0, 1).0, self.far);
        let none = (Some(0.0), Some(0.0));
        let al = match align_of(s, b) {
            Align::Baseline => Align::Start,
            al => al,
        };
        let cross = align_box(al, 1.0, 0.0, none, self.wrap_reverse);
        let cross = flip(cross, self.wrap_reverse != (!self.row && s.rtl));
        let safe = matches!(
            s.justify_content,
            Justify::SafeCenter | Justify::SafeEnd | Justify::SafeFlexEnd
        );
        let main = (main, safe);
        let cross = (cross, is_safe(al));
        if self.row {
            [main, cross]
        } else {
            [cross, main]
        }
    }
}

/// Where the lines start across the container, whose lines take `total` of
/// its `room`, and the extra space between them. Stretches them.
fn align_lines(s: &ComputedStyle, ax: &Axes, lines: &mut [f32], room: f32, gap: f32) -> (f32, f32) {
    let n = lines.len();
    if !ax.wrap {
        lines[0] = room;
        return (0.0, 0.0);
    }
    let free = room - lines.iter().sum::<f32>() - gap * (n - 1) as f32;
    // what doesn't fit in a scroller must start where it can be scrolled to
    let start = match free < 0.0 && scrolls(s.overflow_y) {
        true => Justify::Start,
        false => Justify::FlexStart,
    };
    if matches!(s.align_content, Justify::Normal | Justify::Stretch) {
        for l in lines.iter_mut() {
            *l += free.max(0.0) / n as f32;
        }
        return space_content(start, free.min(0.0), n, ax.wrap_reverse, false);
    }
    let j = match s.align_content {
        Justify::Left | Justify::Right => Justify::Start,
        j => j,
    };
    space_content(j, free, n, ax.wrap_reverse, false)
}

/// Does a box's layout depend on its own (stretched) height?
fn height_sensitive(b: &LBox) -> bool {
    matches!(
        b.kind,
        BoxKind::Embed | BoxKind::Block(BlockKind::Flex | BlockKind::Grid | BlockKind::Table)
    ) || b
        .children
        .iter()
        .any(|c| matches!(&c.style.height, LpAuto::Lp(l) if l.is_pct()))
}

/// Resolve flexible lengths of one line (§9.7). `avail` excludes gaps.
fn resolve(items: &mut [Item], avail: f32, row: bool) {
    let margins: f32 = items.iter().map(|it| it.main_margins(row)).sum();
    let sum_hypo: f32 = items.iter().map(|it| it.hypo).sum::<f32>() + margins;
    let grow = sum_hypo < avail;
    for it in items.iter_mut() {
        it.target = it.hypo;
        let factor = if grow { it.grow } else { it.shrink };
        it.frozen = factor == 0.0 || (grow && it.base > it.hypo) || (!grow && it.base < it.hypo);
    }
    let initial_free = avail
        - items
            .iter()
            .map(|it| if it.frozen { it.target } else { it.base })
            .sum::<f32>()
        - margins;
    for _ in 0..items.len() + 2 {
        if items.iter().all(|it| it.frozen) {
            break;
        }
        let used: f32 = items
            .iter()
            .map(|it| if it.frozen { it.target } else { it.base })
            .sum::<f32>()
            + margins;
        let mut free = avail - used;
        let sum_factor: f32 = items
            .iter()
            .filter(|it| !it.frozen)
            .map(|it| if grow { it.grow } else { it.shrink })
            .sum();
        if sum_factor < 1.0 {
            let scaled = initial_free * sum_factor;
            if scaled.abs() < free.abs() {
                free = scaled;
            }
        }
        let sum_scaled: f32 = items
            .iter()
            .filter(|it| !it.frozen)
            .map(|it| if grow { it.grow } else { it.shrink * it.base })
            .sum();
        for it in items.iter_mut().filter(|it| !it.frozen) {
            it.target = if sum_scaled > 0.0 {
                if grow {
                    it.base + free * it.grow / sum_scaled
                } else {
                    it.base + free * (it.shrink * it.base) / sum_scaled
                }
            } else {
                it.base
            };
        }
        let mut total = 0.0;
        for it in items.iter_mut().filter(|it| !it.frozen) {
            let c = it.target.clamp(it.min_main, it.max_main.max(it.min_main));
            it.viol = c - it.target;
            total += it.viol;
            it.target = c;
        }
        for it in items.iter_mut().filter(|it| !it.frozen) {
            if total.abs() < 0.001
                || (total > 0.0 && it.viol > 0.0)
                || (total < 0.0 && it.viol < 0.0)
            {
                it.frozen = true;
            }
        }
    }
}

fn collect_lines(
    items: &[Item],
    avail: f32,
    gap: f32,
    wrap: bool,
    row: bool,
) -> Vec<std::ops::Range<usize>> {
    let n = items.len();
    if !wrap || n == 0 {
        return vec![0..n];
    }
    let mut lines = Vec::new();
    let mut start = 0;
    let mut used = 0.0;
    for (i, it) in items.iter().enumerate() {
        let w = it.hypo + it.main_margins(row);
        if i > start && used + gap + w > avail + 0.01 {
            lines.push(start..i);
            start = i;
            used = w;
        } else {
            used += if i > start { gap } else { 0.0 } + w;
        }
    }
    lines.push(start..n);
    lines
}

/// Lay out a flex container's content box, `cw` wide and `ch` tall when
/// that is definite; else its height is kept within `limits`.
#[inline(never)]
pub(crate) fn layout<'a>(
    ctx: &Ctx<'a>,
    b: &'a LBox,
    cw: f32,
    ch: Option<f32>,
    limits: (f32, f32),
) -> ContentOut {
    let s = &b.style;
    let mut out = ContentOut {
        empty: true,
        ..Default::default()
    };
    let ax = Axes::of(s);
    let mut kids: Vec<&'a LBox> = Vec::new();
    let mut abs = AbsAmong::default();
    for c in &b.children {
        if c.is_abs() {
            abs.positioned(ctx, c, ax.alone(s, c), s.rtl, None);
        } else if !matches!(c.kind, BoxKind::Text(..) | BoxKind::LineBreak) {
            abs.item(c.style.order);
            kids.push(c);
        }
    }
    kids.lean_sort_by_key(|c| c.style.order);
    let h = if kids.is_empty() {
        ch.unwrap_or(limits.0)
    } else if ax.row {
        layout_row(ctx, s, &ax, kids, cw, ch, limits, &mut out)
    } else {
        layout_column(ctx, s, &ax, kids, cw, ch, limits, &mut out)
    };
    abs.merge_into(&mut out.children, (cw, h));
    out
}

/// Lay out the items of a row; returns the container's height.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn layout_row<'a>(
    ctx: &Ctx<'a>,
    s: &ComputedStyle,
    ax: &Axes,
    kids: Vec<&'a LBox>,
    cw: f32,
    ch: Option<f32>,
    limits: (f32, f32),
    out: &mut ContentOut,
) -> f32 {
    let gap = s.column_gap.resolve(cw);
    let cross_gap = s.row_gap.resolve(ch.unwrap_or(0.0));
    let mut items: Vec<Item> = kids
        .into_iter()
        .map(|c| {
            let cs = &c.style;
            let pad = padding(cs, cw);
            let pbh = hsum(&pad) + hsum(&cs.border_width);
            let m = margins(cs, cw);
            let replaced = c.is_replaced();
            let basis = ctx.basis.get();
            let stretch = !ax.wrap && stretches(s, c);
            ctx.basis.set(Basis { stretch, ..basis });
            let room = cw - m[1].unwrap_or(0.0) - m[3].unwrap_or(0.0) - pbh;
            let own = match &cs.flex_basis {
                LpAuto::Lp(l) => {
                    let v = l.resolve(cw);
                    Some(if cs.border_box {
                        (v - pbh).max(0.0)
                    } else {
                        v.max(0.0)
                    })
                }
                LpAuto::Auto if replaced => spec_width(cs, Some(cw), pbh),
                LpAuto::Auto => used_spec_width(ctx, c, cw, room, pbh).or_else(|| {
                    let pbv = vsum(&pad) + vsum(&cs.border_width);
                    block::ratio_width(c, ch, pbh, pbv)
                }),
            };
            let base_content = match own {
                Some(v) => v,
                None if replaced => block::replaced_size(ctx, c, Some(cw), ch).0,
                None => intrinsic::content_sizes(ctx, c).1,
            };
            let kw = if replaced {
                Default::default()
            } else {
                cs.width_kw
            };
            let kw_only = |w: f32| used_clamp_width(ctx, c, w, cw, room, pbh) + pbh;
            let min_main = if kw.min.is_some() {
                kw_only(0.0)
            } else if cs.min_width.is_auto() {
                if cs.overflow_x != Overflow::Visible {
                    pbh
                } else {
                    let mut v = if intrinsic::gives_way(c) {
                        0.0
                    } else if replaced {
                        block::replaced_size(ctx, c, Some(cw), ch).0
                    } else {
                        intrinsic::content_sizes(ctx, c).0
                    };
                    let spec = match kw.width {
                        Some(_) => used_spec_width(ctx, c, cw, room, pbh),
                        None => spec_width(cs, Some(cw), pbh),
                    };
                    if let Some(w) = spec {
                        v = v.min(w);
                    }
                    if let Some(mx) = cs.max_width.as_ref().map(|l| l.resolve(cw)) {
                        v = v.min(if cs.border_box { mx - pbh } else { mx });
                    }
                    v.max(0.0) + pbh
                }
            } else {
                let v = cs.min_width.resolve(cw).unwrap_or(0.0);
                if cs.border_box {
                    v.max(pbh)
                } else {
                    v + pbh
                }
            };
            let max_main = if kw.max.is_some() {
                kw_only(INF)
            } else {
                cs.max_width
                    .as_ref()
                    .map(|l| l.resolve(cw))
                    .map(|v| if cs.border_box { v } else { v + pbh })
                    .unwrap_or(INF)
            };
            ctx.basis.set(basis);
            let base = base_content + pbh;
            let hypo = base.clamp(min_main, max_main.max(min_main));
            Item {
                b: c,
                m,
                base,
                hypo,
                min_main,
                max_main,
                target: hypo,
                frozen: false,
                viol: 0.0,
                grow: cs.flex_grow,
                shrink: cs.flex_shrink,
                laid: None,
                cross: 0.0,
            }
        })
        .collect();
    let lines = collect_lines(&items, cw, gap, ax.wrap, true);
    for r in &lines {
        let n = r.len();
        resolve(
            &mut items[r.clone()],
            cw - gap * (n.saturating_sub(1)) as f32,
            true,
        );
    }
    // cross sizes: an item that fills a line of known height has it at once
    let line_h = ch.filter(|_| !ax.wrap && !block::ratio_grows(s));
    for it in items.iter_mut() {
        let mut c = Constraints::new(cw, ch, WidthMode::Exact(it.target));
        c.bfc_root = true;
        c.height = line_h
            .filter(|_| stretches(s, it.b))
            .map(|h| it.stretched_h(h, cw, ch));
        let laid = measure_item(ctx, it.b, c, 0);
        it.cross = laid.frag.rect.h;
        it.laid = Some(laid);
    }
    // from the side where the lines start
    let baseline_of = |it: &Item| -> f32 {
        let l = it.laid.as_ref().unwrap();
        let y = it.m[0].unwrap_or(0.0) + l.first_baseline.unwrap_or(l.frag.rect.h);
        if ax.wrap_reverse {
            it.cross + it.cross_margins(true) - y
        } else {
            y
        }
    };
    // from a last baseline to the side where the lines end
    let below_last = |it: &Item| -> f32 {
        let l = it.laid.as_ref().unwrap();
        let y = it.m[0].unwrap_or(0.0) + l.last_baseline.unwrap_or(l.frag.rect.h);
        if ax.wrap_reverse {
            y
        } else {
            it.cross + it.cross_margins(true) - y
        }
    };
    let mut line_cross: Vec<f32> = Vec::with_capacity(lines.len());
    // the first baseline from the start, the last one from the end
    let mut line_base: Vec<(f32, f32)> = Vec::with_capacity(lines.len());
    for r in &lines {
        let (mut mo, mut above, mut below) = (0.0f32, 0.0f32, 0.0f32);
        let (mut above_last, mut last) = (0.0f32, 0.0f32);
        for it in &items[r.clone()] {
            let outer = it.cross + it.cross_margins(true);
            match align_of(s, it.b) {
                Align::Baseline => {
                    let a = baseline_of(it);
                    above = above.max(a);
                    below = below.max(outer - a);
                }
                Align::LastBaseline => {
                    let b = below_last(it);
                    last = last.max(b);
                    above_last = above_last.max(outer - b);
                }
                _ => mo = mo.max(outer),
            }
        }
        line_cross.push(mo.max(above + below).max(above_last + last));
        line_base.push((above, last));
    }
    let total: f32 = line_cross.iter().sum::<f32>() + cross_gap * (lines.len() - 1) as f32;
    let container_h = match ch {
        Some(_) => block::height_for(s, ch, total),
        None => total.min(limits.1).max(limits.0),
    };
    let (mut cross_pos, cross_between) =
        align_lines(s, ax, &mut line_cross, container_h, cross_gap);
    // stretch
    for (li, r) in lines.iter().enumerate() {
        for it in &mut items[r.clone()] {
            if !stretches(s, it.b) {
                continue;
            }
            let target = it.stretched_h(line_cross[li], cw, ch);
            // (percentages in a column that `min-height` made this tall now
            // have a height to resolve against)
            let settles = line_h.is_none()
                && !it.b.style.min_height.is_auto()
                && matches!(it.b.kind, BoxKind::Block(BlockKind::Flex));
            if (target - it.cross).abs() > 0.5 || settles {
                if height_sensitive(it.b) {
                    let mut c = Constraints::new(cw, ch, WidthMode::Exact(it.target));
                    c.bfc_root = true;
                    c.height = Some(target);
                    it.laid = Some(layout_box(ctx, it.b, &c, None, false));
                } else if let Some(l) = it.laid.as_mut() {
                    l.frag.rect.h = target;
                }
                it.cross = target;
            }
        }
    }
    // positions
    let mut baselines = Baselines::default();
    let mut placed: Vec<Fragment> = Vec::with_capacity(items.len());
    for (li, r) in lines.iter().enumerate() {
        let n = r.len();
        let used: f32 = items[r.clone()]
            .iter()
            .map(|it| it.target + it.main_margins(true))
            .sum::<f32>()
            + gap * (n.saturating_sub(1)) as f32;
        let free = cw - used;
        let autos: usize = items[r.clone()]
            .iter()
            .map(|it| it.m[1].is_none() as usize + it.m[3].is_none() as usize)
            .sum();
        let (start, between) = if autos > 0 && free > 0.0 {
            (0.0, 0.0)
        } else {
            ax.justify(s, free, n)
        };
        let auto_each = if autos > 0 && free > 0.0 {
            free / autos as f32
        } else {
            0.0
        };
        let mut pos = start;
        let lc = line_cross[li];
        // items go in order from the main-start edge, which a reversed
        // direction puts on the right
        for i in r.clone() {
            let it = &mut items[i];
            let ml = it.m[3].unwrap_or(auto_each);
            let mr = it.m[1].unwrap_or(auto_each);
            let x = if ax.far {
                cw - pos - mr - it.target
            } else {
                pos + ml
            };
            pos += ml + it.target + mr + gap + between;
            let (ms, me) = match ax.wrap_reverse {
                false => (it.m[0], it.m[2]),
                true => (it.m[2], it.m[0]),
            };
            let y = match (align_of(s, it.b), ms, me) {
                (Align::Baseline, Some(ms), Some(_)) => ms + line_base[li].0 - baseline_of(it),
                (Align::LastBaseline, Some(_), Some(me)) => {
                    lc - it.cross - me - line_base[li].1 + below_last(it)
                }
                (al, ..) => align_box(al, lc, it.cross, (ms, me), ax.wrap_reverse),
            };
            let y = match ax.wrap_reverse {
                false => cross_pos + y,
                true => container_h - cross_pos - y - it.cross,
            };
            let mut laid = it.laid.take().unwrap();
            finish_item(ctx, it.b, &mut laid);
            let mut f = laid.frag;
            let (dx, dy) = rel_offset(&it.b.style, cw, ch);
            f.rect.x = x + dx;
            f.rect.y = y + dy;
            let line = ax.order(li, lines.len(), i).0;
            baselines.item(
                ax.order(li, lines.len(), i),
                align_of(s, it.b),
                (y, it.cross),
                (laid.first_baseline, laid.last_baseline),
                ((line == 0, line + 1 == lines.len()), true),
            );
            placed.push(f);
        }
        cross_pos += lc + cross_gap + cross_between;
    }
    out.children.extend(placed);
    out.height = total;
    (out.first_baseline, out.last_baseline) = baselines.of_container();
    out.empty = false;
    container_h
}

/// Lay out the items of a column; returns the container's height.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn layout_column<'a>(
    ctx: &Ctx<'a>,
    s: &ComputedStyle,
    ax: &Axes,
    kids: Vec<&'a LBox>,
    cw: f32,
    ch: Option<f32>,
    limits: (f32, f32),
    out: &mut ContentOut,
) -> f32 {
    let gap = s.row_gap.resolve(ch.unwrap_or(0.0));
    let cross_gap = s.column_gap.resolve(cw);
    // one line as wide as the container
    let one_line = !ax.wrap
        || ch.is_none()
            && limits.1 >= INF
            && matches!(s.align_content, Justify::Normal | Justify::Stretch);
    let mut items: Vec<Item> = Vec::with_capacity(kids.len());
    for c in kids {
        let cs = &c.style;
        let pad = padding(cs, cw);
        let pbh = hsum(&pad) + hsum(&cs.border_width);
        let pbv = vsum(&pad) + vsum(&cs.border_width);
        let m = margins(cs, cw);
        let avail = (cw - m[1].unwrap_or(0.0) - m[3].unwrap_or(0.0)).max(0.0);
        let mode = if one_line && stretches_w(s, c) {
            let w = (avail - pbh).max(0.0);
            WidthMode::Exact(used_clamp_width(ctx, c, w, cw, w, pbh) + pbh)
        } else {
            WidthMode::Shrink(avail + m[1].unwrap_or(0.0) + m[3].unwrap_or(0.0))
        };
        let mut cons = Constraints::new(cw, ch, mode);
        cons.bfc_root = true;
        let laid = measure_item(ctx, c, cons, 0);
        let content_h = laid.frag.rect.h;
        let basis = match &cs.flex_basis {
            LpAuto::Lp(l) => match ch {
                Some(h) => Some(l.resolve(h)),
                None => l.fixed(),
            }
            .map(|v| if cs.border_box { v.max(pbv) } else { v + pbv }),
            LpAuto::Auto => spec_height(cs, ch, pbv).map(|h| h + pbv),
        };
        // (its own limits come later)
        let base = basis.unwrap_or_else(|| {
            let own = cs.width_is_auto() && cs.max_width.is_none() && cs.min_width.is_auto();
            if c.is_replaced() && own && !cs.min_height.is_auto() && !stretches_w(s, c) {
                block::natural_height(ctx, c, pbh).map_or(content_h, |h| h + pbv)
            } else if c.is_replaced() || cs.aspect_ratio.is_some() {
                content_h
            } else {
                laid.content_h
            }
        });
        let min_main = if cs.min_height.is_auto() {
            if cs.overflow_y != Overflow::Visible {
                pbv
            } else {
                match spec_height(cs, ch, pbv) {
                    Some(h) => laid.content_h.min(h + pbv),
                    None => content_h,
                }
            }
        } else {
            let v = cs.min_height.resolve_opt(ch).unwrap_or(0.0);
            if cs.border_box {
                v.max(pbv)
            } else {
                v + pbv
            }
        };
        let max_main = cs
            .max_height
            .as_ref()
            .and_then(|l| match ch {
                Some(h) => Some(l.resolve(h)),
                None => l.fixed(),
            })
            .map(|v| if cs.border_box { v } else { v + pbv })
            .unwrap_or(INF);
        let hypo = base.clamp(min_main, max_main.max(min_main));
        let cross = laid.frag.rect.w;
        items.push(Item {
            b: c,
            m,
            base,
            hypo,
            min_main,
            max_main,
            target: hypo,
            frozen: false,
            viol: 0.0,
            grow: cs.flex_grow,
            shrink: cs.flex_shrink,
            laid: Some(laid),
            cross,
        });
    }
    let room = ch.unwrap_or(limits.1);
    let lines = collect_lines(&items, room, gap, ax.wrap, false);
    // how tall the items make the container
    let natural = lines
        .iter()
        .map(|r| {
            let sizes = items[r.clone()]
                .iter()
                .map(|it| it.hypo + it.main_margins(false));
            sizes.sum::<f32>() + gap * r.len().saturating_sub(1) as f32
        })
        .fold(0.0, f32::max);
    let container_h = match ch {
        Some(_) => block::height_for(s, ch, natural),
        None => natural.min(limits.1).max(limits.0),
    };
    for r in &lines {
        let gaps = gap * r.len().saturating_sub(1) as f32;
        resolve(&mut items[r.clone()], container_h - gaps, false);
    }
    // a picture's width follows its height
    for it in items.iter_mut() {
        let h = it.laid.as_ref().unwrap().frag.rect.h;
        if (h - it.target).abs() > 0.5 && it.b.is_replaced() && !stretches_w(s, it.b) {
            it.cross = block::width_for(ctx, it.b, it.target, cw).unwrap_or(it.cross);
        }
    }
    // line cross sizes (widths)
    let mut line_cross: Vec<f32> = lines
        .iter()
        .map(|r| {
            items[r.clone()]
                .iter()
                .map(|it| it.cross + it.cross_margins(false))
                .fold(0.0, f32::max)
        })
        .collect();
    let (mut cross_pos, cross_between) = align_lines(s, ax, &mut line_cross, cw, cross_gap);
    // apply the sizes
    for (li, r) in lines.iter().enumerate() {
        for it in &mut items[r.clone()] {
            if !one_line && stretches_w(s, it.b) {
                let cs = &it.b.style;
                let pbh = hsum(&padding(cs, cw)) + hsum(&cs.border_width);
                let w = (line_cross[li] - it.cross_margins(false) - pbh).max(0.0);
                it.cross = used_clamp_width(ctx, it.b, w, cw, w, pbh) + pbh;
            }
            let rect = it.laid.as_ref().unwrap().frag.rect;
            let wider = (rect.w - it.cross).abs() > 0.01;
            if !wider && (rect.h - it.target).abs() <= 0.5 {
                continue;
            }
            if wider || height_sensitive(it.b) || it.target > rect.h {
                let mut c = Constraints::new(cw, ch, WidthMode::Exact(it.cross));
                c.bfc_root = true;
                c.height = Some(it.target);
                // the height of an item that can't flex is its own
                let own = it.grow == 0.0 && it.shrink == 0.0;
                c.soft = ch.is_none() && !(own && matches!(it.b.style.flex_basis, LpAuto::Lp(_)));
                it.laid = Some(layout_box(ctx, it.b, &c, None, false));
            } else if let Some(l) = it.laid.as_mut() {
                l.frag.rect.h = it.target;
            }
        }
    }
    let mut baselines = Baselines::default();
    let mut placed = Vec::with_capacity(items.len());
    for (li, r) in lines.iter().enumerate() {
        let n = r.len();
        let used: f32 = items[r.clone()]
            .iter()
            .map(|it| it.target + it.main_margins(false))
            .sum::<f32>()
            + gap * (n.saturating_sub(1)) as f32;
        let free = container_h - used;
        let autos: usize = items[r.clone()]
            .iter()
            .map(|it| it.m[0].is_none() as usize + it.m[2].is_none() as usize)
            .sum();
        let (start, between) = if autos > 0 && free > 0.0 {
            (0.0, 0.0)
        } else {
            ax.justify(s, free, n)
        };
        let auto_each = if autos > 0 && free > 0.0 {
            free / autos as f32
        } else {
            0.0
        };
        let mut pos = start;
        let lc = line_cross[li];
        // in order from the main-start edge (the bottom when reversed)
        for i in r.clone() {
            let it = &mut items[i];
            let mt = it.m[0].unwrap_or(auto_each);
            let mb = it.m[2].unwrap_or(auto_each);
            let y = if ax.far {
                container_h - pos - mb - it.target
            } else {
                pos + mt
            };
            pos += mt + it.target + mb + gap + between;
            let mut laid = it.laid.take().unwrap();
            finish_item(ctx, it.b, &mut laid);
            let w = laid.frag.rect.w;
            // from the side where the lines start
            let (ms, me) = match ax.wrap_reverse {
                false => (it.m[s.start()], it.m[s.end()]),
                true => (it.m[s.end()], it.m[s.start()]),
            };
            let x = cross_pos + align_box(align_of(s, it.b), lc, w, (ms, me), ax.wrap_reverse);
            let x = match ax.wrap_reverse != s.rtl {
                false => x,
                true => cw - x - w,
            };
            let mut f = laid.frag;
            let (dx, dy) = rel_offset(&it.b.style, cw, ch);
            f.rect.x = x + dx;
            f.rect.y = y + dy;
            let own = (laid.first_baseline, laid.last_baseline);
            let order = ax.order(li, lines.len(), i);
            baselines.item(
                order,
                Align::Normal,
                (y, f.rect.h),
                own,
                ((false, false), true),
            );
            placed.push(f);
        }
        cross_pos += lc + cross_gap + cross_between;
    }
    out.children.extend(placed);
    out.height = natural;
    (out.first_baseline, out.last_baseline) = baselines.of_container();
    out.empty = false;
    container_h
}

/// (min-content, max-content) content width of a flex container.
/// The outer width that a row's item never gets below: a `flex-basis` in
/// pixels, if the item does not shrink.
fn rigid_basis(cs: &ComputedStyle) -> Option<f32> {
    let LpAuto::Lp(l) = &cs.flex_basis else {
        return None;
    };
    let v = l.fixed().filter(|_| cs.flex_shrink == 0.0)?.max(0.0);
    let max = cs.max_width.as_ref().and_then(|l| l.fixed());
    let v = v.min(max.unwrap_or(INF));
    let pb = hsum(&padding(cs, 0.0)) + hsum(&cs.border_width);
    let own = if cs.border_box { v.max(pb) } else { v + pb };
    let side = |i: usize| cs.margin[i].resolve_opt(None).unwrap_or(0.0);
    Some(own + side(1) + side(3))
}

/// Is the item `b` stretched across a row?
fn stretches(s: &ComputedStyle, b: &LBox) -> bool {
    let cs = &b.style;
    cs.height.is_auto()
        && !cs.margin[0].is_auto()
        && !cs.margin[2].is_auto()
        && align_of(s, b) == Align::Stretch
}

/// Is the item `b` stretched across a column?
fn stretches_w(s: &ComputedStyle, b: &LBox) -> bool {
    let cs = &b.style;
    cs.width_is_auto()
        && !cs.margin[1].is_auto()
        && !cs.margin[3].is_auto()
        && align_of(s, b) == Align::Stretch
}

pub(crate) fn intrinsic<'a>(ctx: &Ctx<'a>, b: &'a LBox) -> (f32, f32) {
    let s = &b.style;
    let row = is_row(s);
    let wrap = s.flex_wrap != FlexWrap::NoWrap;
    let gap = s.column_gap.fixed().unwrap_or(0.0);
    let (mut mn, mut mx, mut sum_min) = (0.0f32, 0.0f32, 0.0f32);
    let mut n = 0;
    for c in &b.children {
        if c.is_abs() || matches!(c.kind, BoxKind::Text(..) | BoxKind::LineBreak) {
            continue;
        }
        n += 1;
        let basis = ctx.basis.get();
        let stretch = row && !wrap && stretches(s, c);
        ctx.basis.set(Basis { stretch, ..basis });
        let (mut a, mut z) = intrinsic::outer_sizes(ctx, c);
        ctx.basis.set(basis);
        if let Some(v) = row.then(|| rigid_basis(&c.style)).flatten() {
            (a, z) = (a.max(v), z.max(v));
        }
        if row {
            mx += z;
            sum_min += a;
            mn = mn.max(a);
        } else {
            mn = mn.max(a);
            mx = mx.max(z);
        }
    }
    if row && n > 1 {
        mx += gap * (n - 1) as f32;
        sum_min += gap * (n - 1) as f32;
    }
    if row && !wrap {
        mn = sum_min;
    }
    (mn, mx.max(mn))
}
