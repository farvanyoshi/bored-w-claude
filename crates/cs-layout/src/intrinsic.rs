//! Intrinsic sizes (CSS Sizing 3): min-content and max-content widths of
//! boxes, and their margin-box contributions to a parent.

use cs_css::style::SizeKw;
use cs_css::LpAuto;

use crate::block::{self, has_block_children, hsum, padding, vsum};
use crate::boxes::{BlockKind, BoxKind, LBox};
use crate::{flex, grid, inline, multicol, table, Ctx};

/// (min-content, max-content) content-box widths of `b` (cached).
pub(crate) fn content_sizes<'a>(ctx: &Ctx<'a>, b: &'a LBox) -> (f32, f32) {
    let basis = ctx.basis.get();
    if let Some((v, of)) = b.intrinsic.get() {
        if of.is_none_or(|of| of == basis) {
            ctx.basis_used.set(ctx.basis_used.get() || of.is_some());
            return v;
        }
    }
    let used_before = ctx.basis_used.replace(false);
    ctx.basis.set(block::inner_basis(b, basis));
    let v = if b.is_replaced() {
        ctx.basis_used.set(height_by_percentage(b));
        let (w, _) = block::replaced_size(ctx, b, None, basis.h);
        (w, w)
    } else {
        match b.kind {
            _ if block::is_size_contained(b) => (0.0, 0.0),
            BoxKind::Block(BlockKind::Flex) => flex::intrinsic(ctx, b),
            BoxKind::Block(BlockKind::Grid) => grid::intrinsic(ctx, b),
            BoxKind::Block(BlockKind::Table) => table::intrinsic(ctx, b),
            _ if has_block_children(b) => {
                let (mut mn, mut mx) = (0.0f32, 0.0f32);
                let mut float_run = 0.0f32;
                for c in &b.children {
                    if c.is_abs() || matches!(c.kind, BoxKind::Text(..)) {
                        continue;
                    }
                    let (a, z) = outer_sizes(ctx, c);
                    mn = mn.max(a);
                    if c.is_float() {
                        float_run += z;
                        mx = mx.max(float_run);
                    } else {
                        float_run = 0.0;
                        mx = mx.max(z);
                    }
                }
                (mn, mx)
            }
            _ => inline::intrinsic(ctx, b),
        }
    };
    let v = if b.style.column_style().is_container() && block::is_flow_container(b) {
        multicol::intrinsic(&b.style, v)
    } else {
        v
    };
    let v = match &b.legend {
        // the fieldset is at least as wide as its legend
        Some(lg) => {
            let (mn, mx) = outer_sizes(ctx, lg);
            (v.0.max(mn), v.1.max(mx))
        }
        None => v,
    };
    ctx.basis.set(basis);
    let used = ctx.basis_used.get();
    ctx.basis_used.set(used || used_before);
    b.intrinsic.set(Some((v, used.then_some(basis))));
    v
}

/// Is `b` a picture whose width or largest width is a percentage? It asks
/// for no width of its own then (CSS Sizing 3 §5.2.2).
pub(crate) fn gives_way(b: &LBox) -> bool {
    let s = &b.style;
    b.is_replaced()
        && (matches!(&s.width, LpAuto::Lp(l) if l.is_pct())
            || s.max_width.as_ref().is_some_and(|l| l.is_pct()))
}

/// Is a height of `b` a percentage?
pub(crate) fn height_by_percentage(b: &LBox) -> bool {
    let s = &b.style;
    let pct = |l: &LpAuto| matches!(l, LpAuto::Lp(l) if l.is_pct());
    pct(&s.height) || pct(&s.min_height) || s.max_height.as_ref().is_some_and(|l| l.is_pct())
}

/// Margin-box (min, max) contributions of `b` to its parent's intrinsic
/// size. Percentages count as zero / auto.
pub(crate) fn outer_sizes<'a>(ctx: &Ctx<'a>, b: &'a LBox) -> (f32, f32) {
    let s = &b.style;
    let pad = padding(s, 0.0);
    let pb = hsum(&pad) + hsum(&s.border_width);
    let ml = s.margin[3].resolve_opt(None).unwrap_or(0.0);
    let mr = s.margin[1].resolve_opt(None).unwrap_or(0.0);
    let (mut mn, mut mx) = if b.is_replaced() {
        let (mn, mx) = content_sizes(ctx, b);
        (if gives_way(b) { 0.0 } else { mn }, mx)
    } else if let Some(w) = block::spec_width(s, None, pb).or_else(|| {
        let pbv = vsum(&pad) + vsum(&s.border_width);
        block::ratio_width(b, None, pb, pbv)
    }) {
        let w = if matches!(b.kind, BoxKind::Block(BlockKind::Table)) {
            w.max(content_sizes(ctx, b).0)
        } else {
            w
        };
        (w, w)
    } else {
        content_sizes(ctx, b)
    };
    if s.width_kw != Default::default() && !b.is_replaced() {
        let (lo, hi) = content_sizes(ctx, b);
        // `fit-content` and `stretch` have no space to go by yet
        let at = |k: Option<SizeKw>| match k {
            Some(SizeKw::MinContent) => Some(lo),
            Some(SizeKw::MaxContent) => Some(hi),
            _ => None,
        };
        if let Some(w) = at(s.width_kw.width) {
            (mn, mx) = (w, w);
        }
        if let Some(w) = at(s.width_kw.max) {
            (mn, mx) = (mn.min(w), mx.min(w));
        }
        if let Some(w) = at(s.width_kw.min) {
            (mn, mx) = (mn.max(w), mx.max(w));
        }
    }
    let adj = |v: f32| if s.border_box { (v - pb).max(0.0) } else { v };
    if let Some(v) = s.max_width.as_ref().and_then(|l| l.fixed()) {
        mn = mn.min(adj(v));
        mx = mx.min(adj(v));
    }
    if let Some(v) = s.min_width.resolve_opt(None) {
        mn = mn.max(adj(v));
        mx = mx.max(adj(v));
    }
    (mn + pb + ml + mr, mx.max(mn) + pb + ml + mr)
}
