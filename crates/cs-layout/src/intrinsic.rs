//! Intrinsic sizes (CSS Sizing 3): min-content and max-content widths of
//! boxes, and their margin-box contributions to a parent.

use crate::block::{self, has_block_children, hsum, padding};
use crate::boxes::{BlockKind, BoxKind, LBox};
use crate::{flex, grid, inline, multicol, table, Ctx};

/// (min-content, max-content) content-box widths of `b` (cached).
pub(crate) fn content_sizes<'a>(ctx: &Ctx<'a>, b: &'a LBox) -> (f32, f32) {
    if let Some(v) = b.intrinsic.get() {
        return v;
    }
    let v = if b.is_replaced() {
        let (w, _) = block::replaced_size(ctx, b, None, None);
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
    b.intrinsic.set(Some(v));
    v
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
        content_sizes(ctx, b)
    } else if let Some(w) = block::spec_width(s, None, pb) {
        let w = if matches!(b.kind, BoxKind::Block(BlockKind::Table)) {
            w.max(content_sizes(ctx, b).0)
        } else {
            w
        };
        (w, w)
    } else {
        content_sizes(ctx, b)
    };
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
