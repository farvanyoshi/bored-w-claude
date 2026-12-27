//! Flexbox (CSS Flexible Box Layout 1): flex base sizes, automatic minimum
//! sizes, line collection, resolving flexible lengths with freezing,
//! stretch/start/end/center/baseline alignment, auto margins,
//! justify-content, align-content, gaps, `order` and reversed directions.

use cs_css::style::{Align, FlexDirection, FlexWrap, Justify, Overflow};
use cs_css::{ComputedStyle, LpAuto};
use cs_mem::LeanSort;

use crate::block::{
    self, finish_item, hsum, layout_box, margins, measure_item, padding, rel_offset, spec_height,
    spec_width, used_clamp_width, used_spec_width, vsum, Constraints, ContentOut, Laid, WidthMode,
};
use crate::boxes::{BlockKind, BoxKind, LBox};
use crate::fragment::Fragment;
use crate::{intrinsic, AbsAmong, Basis, Ctx};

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
}

fn align_of(container: &ComputedStyle, item: &ComputedStyle) -> Align {
    let a = if item.align_self == Align::Auto {
        container.align_items
    } else {
        item.align_self
    };
    match a {
        Align::Auto | Align::Normal => Align::Stretch,
        a => a,
    }
}

/// Does a box's layout depend on its own (stretched) height?
fn height_sensitive(b: &LBox) -> bool {
    matches!(
        b.kind,
        BoxKind::Block(BlockKind::Flex | BlockKind::Grid | BlockKind::Table)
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

/// Starting offset and extra spacing between items for justify-content.
fn justify(j: Justify, free: f32, n: usize) -> (f32, f32) {
    match j {
        Justify::End => (free, 0.0),
        Justify::Center => (free / 2.0, 0.0),
        Justify::SpaceBetween if n > 1 && free > 0.0 => (0.0, free / (n - 1) as f32),
        Justify::SpaceAround if free > 0.0 => (free / n as f32 / 2.0, free / n as f32),
        Justify::SpaceAround => (free / 2.0, 0.0),
        Justify::SpaceEvenly if free > 0.0 => (free / (n + 1) as f32, free / (n + 1) as f32),
        Justify::SpaceEvenly => (free / 2.0, 0.0),
        _ => (0.0, 0.0),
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

#[inline(never)]
pub(crate) fn layout<'a>(ctx: &Ctx<'a>, b: &'a LBox, cw: f32, ch: Option<f32>) -> ContentOut {
    let s = &b.style;
    let mut out = ContentOut {
        empty: true,
        ..Default::default()
    };
    let mut kids: Vec<&'a LBox> = Vec::new();
    let mut abs = AbsAmong::default();
    for c in &b.children {
        if c.is_abs() {
            abs.positioned(ctx.defer_abs(
                c,
                ctx.nearest_positioned(),
                (if b.style.rtl { cw } else { 0.0 }, 0.0),
                b.style.rtl,
            ));
        } else if !matches!(c.kind, BoxKind::Text(..) | BoxKind::LineBreak) {
            abs.item(c.style.order);
            kids.push(c);
        }
    }
    kids.lean_sort_by_key(|c| c.style.order);
    let row = matches!(
        s.flex_direction,
        FlexDirection::Row | FlexDirection::RowReverse
    );
    let reverse = matches!(
        s.flex_direction,
        FlexDirection::RowReverse | FlexDirection::ColumnReverse
    );
    // a row runs like text
    let reverse = reverse != (row && s.rtl);
    let wrap = s.flex_wrap != FlexWrap::NoWrap;
    let col_gap = s.column_gap.resolve(cw);
    let row_gap = s.row_gap.resolve(ch.unwrap_or(0.0));
    if row {
        layout_row(
            ctx, b, kids, cw, ch, col_gap, row_gap, reverse, wrap, &mut out,
        );
    } else {
        layout_column(
            ctx, b, kids, cw, ch, row_gap, col_gap, reverse, wrap, &mut out,
        );
    }
    abs.merge_into(&mut out.children);
    out
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn layout_row<'a>(
    ctx: &Ctx<'a>,
    b: &'a LBox,
    kids: Vec<&'a LBox>,
    cw: f32,
    ch: Option<f32>,
    gap: f32,
    cross_gap: f32,
    reverse: bool,
    wrap: bool,
    out: &mut ContentOut,
) {
    let s = &b.style;
    let mut items: Vec<Item> = kids
        .into_iter()
        .map(|c| {
            let cs = &c.style;
            let pad = padding(cs, cw);
            let pbh = hsum(&pad) + hsum(&cs.border_width);
            let m = margins(cs, cw);
            let replaced = c.is_replaced();
            let basis = ctx.basis.get();
            let stretch = !wrap && stretches(s, cs);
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
    if items.is_empty() {
        out.height = 0.0;
        return;
    }
    let lines = collect_lines(&items, cw, gap, wrap, true);
    for r in &lines {
        let n = r.len();
        resolve(
            &mut items[r.clone()],
            cw - gap * (n.saturating_sub(1)) as f32,
            true,
        );
    }
    // cross sizes
    for it in items.iter_mut() {
        let mut c = Constraints::new(cw, ch, WidthMode::Exact(it.target));
        c.bfc_root = true;
        let laid = measure_item(ctx, it.b, c, 0);
        it.cross = laid.frag.rect.h;
        it.laid = Some(laid);
    }
    let baseline_of = |it: &Item| -> f32 {
        let l = it.laid.as_ref().unwrap();
        it.m[0].unwrap_or(0.0) + l.first_baseline.unwrap_or(l.frag.rect.h)
    };
    let mut line_cross: Vec<f32> = Vec::with_capacity(lines.len());
    let mut line_base: Vec<f32> = Vec::with_capacity(lines.len());
    for r in &lines {
        let (mut mo, mut above, mut below) = (0.0f32, 0.0f32, 0.0f32);
        for it in &items[r.clone()] {
            let outer = it.cross + it.cross_margins(true);
            if align_of(s, &it.b.style) == Align::Baseline {
                let a = baseline_of(it);
                above = above.max(a);
                below = below.max(outer - a);
            } else {
                mo = mo.max(outer);
            }
        }
        line_cross.push(mo.max(above + below));
        line_base.push(above);
    }
    if lines.len() == 1 {
        if let Some(h) = ch {
            line_cross[0] = block::height_for(s, Some(h), line_cross[0]);
        }
    }
    let total: f32 = line_cross.iter().sum::<f32>() + cross_gap * (lines.len() - 1) as f32;
    let container_h = block::height_for(s, ch, total);
    let free_cross = container_h - total;
    let (mut cross_pos, cross_between) = if lines.len() > 1 && free_cross > 0.0 {
        match s.align_content {
            Justify::Normal | Justify::Stretch => {
                let add = free_cross / lines.len() as f32;
                for lc in line_cross.iter_mut() {
                    *lc += add;
                }
                (0.0, 0.0)
            }
            j => justify(j, free_cross, lines.len()),
        }
    } else {
        (0.0, 0.0)
    };
    // stretch
    for (li, r) in lines.iter().enumerate() {
        for it in &mut items[r.clone()] {
            let cs = &it.b.style;
            if align_of(s, cs) == Align::Stretch
                && cs.height.is_auto()
                && it.m[0].is_some()
                && it.m[2].is_some()
            {
                let pbv = vsum(&padding(cs, cw)) + vsum(&cs.border_width);
                let mut target = (line_cross[li] - it.cross_margins(true)).max(0.0);
                target = block::clamp_height(cs, (target - pbv).max(0.0), ch, pbv) + pbv;
                if (target - it.cross).abs() > 0.5 {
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
    }
    // positions
    let mut first_baseline = None;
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
            justify(s.justify_content, free, n)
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
            let x = if reverse {
                cw - pos - mr - it.target
            } else {
                pos + ml
            };
            pos += ml + it.target + mr + gap + between;
            let al = align_of(s, &it.b.style);
            let y_in = match (it.m[0], it.m[2]) {
                (None, None) => ((lc - it.cross) / 2.0).max(0.0),
                (None, Some(mb)) => lc - it.cross - mb,
                (Some(mt), None) => mt,
                (Some(mt), Some(mb)) => match al {
                    Align::End => lc - it.cross - mb,
                    Align::Center => mt + (lc - it.cross - mt - mb) / 2.0,
                    Align::Baseline => line_base[li] - (baseline_of(it) - mt),
                    _ => mt,
                },
            };
            let mut laid = it.laid.take().unwrap();
            finish_item(ctx, it.b, &mut laid);
            let mut f = laid.frag;
            let (dx, dy) = rel_offset(&it.b.style, cw, ch);
            f.rect.x = x + dx;
            f.rect.y = cross_pos + y_in + dy;
            if first_baseline.is_none() {
                first_baseline = laid.first_baseline.map(|v| v + cross_pos + y_in);
            }
            placed.push(f);
        }
        cross_pos += lc + cross_gap + cross_between;
    }
    out.children.extend(placed);
    out.height = container_h;
    out.first_baseline = first_baseline;
    out.last_baseline = first_baseline;
    out.empty = false;
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn layout_column<'a>(
    ctx: &Ctx<'a>,
    b: &'a LBox,
    kids: Vec<&'a LBox>,
    cw: f32,
    ch: Option<f32>,
    gap: f32,
    cross_gap: f32,
    reverse: bool,
    wrap: bool,
    out: &mut ContentOut,
) {
    let s = &b.style;
    let mut items: Vec<Item> = Vec::with_capacity(kids.len());
    for c in kids {
        let cs = &c.style;
        let pad = padding(cs, cw);
        let pbh = hsum(&pad) + hsum(&cs.border_width);
        let pbv = vsum(&pad) + vsum(&cs.border_width);
        let m = margins(cs, cw);
        let al = align_of(s, cs);
        let avail = (cw - m[1].unwrap_or(0.0) - m[3].unwrap_or(0.0)).max(0.0);
        let mode = if al == Align::Stretch
            && cs.width_is_auto()
            && m[1].is_some()
            && m[3].is_some()
            && !c.is_replaced()
        {
            {
                let w = (avail - pbh).max(0.0);
                WidthMode::Exact(used_clamp_width(ctx, c, w, cw, w, pbh) + pbh)
            }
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
        let base = basis.unwrap_or(content_h);
        let min_main = if cs.min_height.is_auto() {
            if cs.overflow_y != Overflow::Visible {
                pbv
            } else {
                let mut v = content_h;
                if let Some(h) = spec_height(cs, ch, pbv) {
                    v = v.min(h + pbv);
                }
                v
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
    if items.is_empty() {
        out.height = ch.unwrap_or(0.0);
        return;
    }
    let lines = match ch {
        Some(h) => collect_lines(&items, h, gap, wrap, false),
        None => vec![0..items.len()],
    };
    if let Some(h) = ch {
        for r in &lines {
            let n = r.len();
            resolve(
                &mut items[r.clone()],
                h - gap * (n.saturating_sub(1)) as f32,
                false,
            );
        }
    }
    // apply main sizes
    for it in items.iter_mut() {
        let laid = it.laid.as_ref().unwrap();
        if (laid.frag.rect.h - it.target).abs() > 0.5 {
            if height_sensitive(it.b) || it.target > laid.frag.rect.h {
                let w = laid.frag.rect.w;
                let mut c = Constraints::new(cw, ch, WidthMode::Exact(w));
                c.bfc_root = true;
                c.height = Some(it.target);
                it.laid = Some(layout_box(ctx, it.b, &c, None, false));
            } else if let Some(l) = it.laid.as_mut() {
                l.frag.rect.h = it.target;
            }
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
    if lines.len() == 1 {
        line_cross[0] = cw;
    }
    let mut first_baseline = None;
    let mut cross_pos = 0.0;
    let mut placed = Vec::with_capacity(items.len());
    let mut max_used = 0.0f32;
    for (li, r) in lines.iter().enumerate() {
        let n = r.len();
        let used: f32 = items[r.clone()]
            .iter()
            .map(|it| it.target + it.main_margins(false))
            .sum::<f32>()
            + gap * (n.saturating_sub(1)) as f32;
        max_used = max_used.max(used);
        let free = block::height_for(s, ch, used) - used;
        let autos: usize = items[r.clone()]
            .iter()
            .map(|it| it.m[0].is_none() as usize + it.m[2].is_none() as usize)
            .sum();
        let (start, between) = if autos > 0 && free > 0.0 {
            (0.0, 0.0)
        } else {
            justify(s.justify_content, free, n)
        };
        let auto_each = if autos > 0 && free > 0.0 {
            free / autos as f32
        } else {
            0.0
        };
        let mut pos = start;
        let lc = line_cross[li];
        let total_h = ch.unwrap_or(used);
        // in order from the main-start edge (the bottom when reversed)
        for i in r.clone() {
            let it = &mut items[i];
            let mt = it.m[0].unwrap_or(auto_each);
            let mb = it.m[2].unwrap_or(auto_each);
            let y = if reverse {
                total_h - pos - mb - it.target
            } else {
                pos + mt
            };
            pos += mt + it.target + mb + gap + between;
            let mut laid = it.laid.take().unwrap();
            finish_item(ctx, it.b, &mut laid);
            let w = laid.frag.rect.w;
            let al = align_of(s, &it.b.style);
            // from the side where the row starts
            let x_in = match (it.m[s.start()], it.m[s.end()]) {
                (None, None) => ((lc - w) / 2.0).max(0.0),
                (None, Some(me)) => lc - w - me,
                (Some(ms), None) => ms,
                (Some(ms), Some(me)) => match al {
                    Align::End => lc - w - me,
                    Align::Center => ms + (lc - w - ms - me) / 2.0,
                    _ => ms,
                },
            };
            let x = cross_pos + x_in;
            let x = if s.rtl { cw - x - w } else { x };
            let mut f = laid.frag;
            let (dx, dy) = rel_offset(&it.b.style, cw, ch);
            f.rect.x = x + dx;
            f.rect.y = y + dy;
            if first_baseline.is_none() {
                first_baseline = laid.first_baseline.map(|v| v + y);
            }
            placed.push(f);
        }
        cross_pos += lc + cross_gap;
    }
    out.children.extend(placed);
    out.height = block::height_for(&b.style, ch, max_used);
    out.first_baseline = first_baseline;
    out.last_baseline = first_baseline;
    out.empty = false;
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

/// Is an item with style `cs` stretched across a row?
fn stretches(s: &ComputedStyle, cs: &ComputedStyle) -> bool {
    align_of(s, cs) == Align::Stretch
        && cs.height.is_auto()
        && !cs.margin[0].is_auto()
        && !cs.margin[2].is_auto()
}

pub(crate) fn intrinsic<'a>(ctx: &Ctx<'a>, b: &'a LBox) -> (f32, f32) {
    let s = &b.style;
    let row = matches!(
        s.flex_direction,
        FlexDirection::Row | FlexDirection::RowReverse
    );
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
        let stretch = row && !wrap && stretches(s, &c.style);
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
