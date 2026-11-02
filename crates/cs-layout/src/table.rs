//! Tables (CSS 2 §17): the cell grid with colspan/rowspan, automatic
//! column widths from cell min/max-content, percentage columns,
//! border-spacing, row heights, cell vertical alignment (incl. baseline),
//! captions, and a simple collapsed-border model.

use std::sync::Arc;

use cs_css::style::{Display, VerticalAlign};
use cs_css::ComputedStyle;

use crate::block::{layout_box, shift, Constraints, ContentOut, Laid, WidthMode};
use crate::boxes::{BlockKind, BoxKind, LBox};
use crate::fragment::{FragKind, Fragment, Rect};
use crate::{intrinsic, Ctx};

struct Cell<'a> {
    b: &'a LBox,
    row: usize,
    col: usize,
    rowspan: usize,
    colspan: usize,
}

struct Row<'a> {
    b: Option<&'a LBox>,
}

struct Group<'a> {
    b: Option<&'a LBox>,
    start: usize,
    end: usize,
}

struct Grid<'a> {
    rows: Vec<Row<'a>>,
    groups: Vec<Group<'a>>,
    cells: Vec<Cell<'a>>,
    ncols: usize,
    captions: Vec<&'a LBox>,
}

enum Src<'a> {
    Group(&'a LBox),
    /// Consecutive rows directly in the table.
    Rows(Vec<&'a LBox>),
}

fn span_attr(ctx: &Ctx, b: &LBox, name: &str, default: usize) -> usize {
    let Some(n) = b.node else { return default };
    match ctx
        .doc
        .attr(n, name)
        .and_then(|v| v.trim().parse::<usize>().ok())
    {
        Some(v) => v,
        None => default,
    }
}

fn build<'a>(ctx: &Ctx<'a>, t: &'a LBox) -> Grid<'a> {
    let mut heads: Vec<Src> = Vec::new();
    let mut bodies: Vec<Src> = Vec::new();
    let mut foots: Vec<Src> = Vec::new();
    let mut captions = Vec::new();
    for c in &t.children {
        match c.kind {
            BoxKind::Block(BlockKind::Caption) => captions.push(c),
            BoxKind::Block(BlockKind::RowGroup) => match c.style.display {
                Display::TableHeaderGroup if heads.is_empty() => heads.push(Src::Group(c)),
                Display::TableFooterGroup if foots.is_empty() => foots.push(Src::Group(c)),
                _ => bodies.push(Src::Group(c)),
            },
            _ => {
                // rows (or stray cells/blocks, which become rows of their own)
                if let Some(Src::Rows(v)) = bodies.last_mut() {
                    v.push(c);
                } else {
                    bodies.push(Src::Rows(vec![c]));
                }
            }
        }
    }
    let mut g = Grid {
        rows: Vec::new(),
        groups: Vec::new(),
        cells: Vec::new(),
        ncols: 0,
        captions,
    };
    let mut occupied: Vec<Vec<bool>> = Vec::new();
    for src in heads.into_iter().chain(bodies).chain(foots) {
        let (gb, rows): (Option<&LBox>, Vec<&LBox>) = match src {
            Src::Group(b) => (Some(b), b.children.iter().collect()),
            Src::Rows(v) => (None, v),
        };
        let start = g.rows.len();
        // rows of this group: Row boxes, or loose cells gathered into one row
        let mut row_list: Vec<(Option<&LBox>, Vec<&LBox>)> = Vec::new();
        for r in rows {
            match r.kind {
                BoxKind::Block(BlockKind::Row) => {
                    row_list.push((Some(r), r.children.iter().collect()))
                }
                _ => {
                    if let Some((None, v)) = row_list.last_mut() {
                        v.push(r);
                    } else {
                        row_list.push((None, vec![r]));
                    }
                }
            }
        }
        let group_rows = row_list.len();
        for (ri, (rb, cells)) in row_list.into_iter().enumerate() {
            let r = g.rows.len();
            g.rows.push(Row { b: rb });
            if occupied.len() <= r {
                occupied.resize(r + 1, Vec::new());
            }
            let mut col = 0;
            for c in cells {
                if c.is_collapsible_ws()
                    || matches!(c.kind, BoxKind::Text(..)) && c.is_collapsible_ws()
                {
                    continue;
                }
                while occupied[r].get(col).copied().unwrap_or(false) {
                    col += 1;
                }
                let is_cell = matches!(c.kind, BoxKind::Block(BlockKind::Cell));
                let colspan = if is_cell {
                    span_attr(ctx, c, "colspan", 1).clamp(1, 1000)
                } else {
                    1
                };
                let mut rowspan = if is_cell {
                    span_attr(ctx, c, "rowspan", 1)
                } else {
                    1
                };
                let remaining = group_rows - ri;
                if rowspan == 0 || rowspan > remaining {
                    rowspan = remaining;
                }
                let rowspan = rowspan.max(1);
                for rr in r..r + rowspan {
                    if occupied.len() <= rr {
                        occupied.resize(rr + 1, Vec::new());
                    }
                    let row = &mut occupied[rr];
                    if row.len() < col + colspan {
                        row.resize(col + colspan, false);
                    }
                    for cc in col..col + colspan {
                        row[cc] = true;
                    }
                }
                g.cells.push(Cell {
                    b: c,
                    row: r,
                    col,
                    rowspan,
                    colspan,
                });
                col += colspan;
                g.ncols = g.ncols.max(col);
            }
        }
        g.groups.push(Group {
            b: gb,
            start,
            end: g.rows.len(),
        });
    }
    for o in &occupied {
        g.ncols = g.ncols.max(o.len());
    }
    g
}

fn spacing(t: &ComputedStyle) -> (f32, f32) {
    if t.border_collapse {
        (0.0, 0.0)
    } else {
        t.border_spacing
    }
}

#[derive(Clone, Copy, Default)]
struct Col {
    min: f32,
    max: f32,
    pct: Option<f32>,
}

/// Column min/max widths (border-box widths of cells).
fn columns<'a>(ctx: &Ctx<'a>, g: &Grid<'a>, hs: f32) -> Vec<Col> {
    let mut cols = vec![Col::default(); g.ncols];
    let mut multi: Vec<&Cell> = Vec::new();
    for c in &g.cells {
        if c.colspan > 1 {
            multi.push(c);
            continue;
        }
        let (mn, mx, pct) = cell_sizes(ctx, c.b);
        let col = &mut cols[c.col];
        col.min = col.min.max(mn);
        col.max = col.max.max(mx);
        if let Some(p) = pct {
            col.pct = Some(col.pct.map_or(p, |q: f32| q.max(p)));
        }
    }
    multi.sort_by_key(|c| c.colspan);
    for c in multi {
        let (mn, mx, _) = cell_sizes(ctx, c.b);
        let span = c.col..(c.col + c.colspan).min(g.ncols);
        let gaps = hs * (c.colspan - 1) as f32;
        let cur_min: f32 = cols[span.clone()].iter().map(|c| c.min).sum::<f32>() + gaps;
        let cur_max: f32 = cols[span.clone()].iter().map(|c| c.max).sum::<f32>() + gaps;
        let n = span.len().max(1) as f32;
        if mn > cur_min {
            let extra = mn - cur_min;
            let wsum: f32 = cols[span.clone()].iter().map(|c| c.max).sum();
            for col in &mut cols[span.clone()] {
                col.min += if wsum > 0.0 {
                    extra * col.max / wsum
                } else {
                    extra / n
                };
            }
        }
        if mx > cur_max {
            let extra = mx - cur_max;
            let wsum: f32 = cols[span.clone()].iter().map(|c| c.max).sum();
            for col in &mut cols[span.clone()] {
                col.max += if wsum > 0.0 {
                    extra * col.max / wsum
                } else {
                    extra / n
                };
            }
        }
    }
    for c in &mut cols {
        c.max = c.max.max(c.min);
    }
    cols
}

/// (min, max, percentage) border-box widths of a cell.
fn cell_sizes<'a>(ctx: &Ctx<'a>, b: &'a LBox) -> (f32, f32, Option<f32>) {
    let (mn, mx) = intrinsic::outer_sizes(ctx, b);
    let pct = match &b.style.width {
        cs_css::LpAuto::Lp(cs_css::Lp::Pct(p)) => Some(*p),
        _ => None,
    };
    (mn, mx, pct)
}

/// (min-content, max-content) width of the table grid (content box).
pub(crate) fn intrinsic<'a>(ctx: &Ctx<'a>, t: &'a LBox) -> (f32, f32) {
    let g = build(ctx, t);
    let (hs, _) = spacing(&t.style);
    let cols = columns(ctx, &g, hs);
    let edges = if g.ncols > 0 {
        hs * (g.ncols + 1) as f32
    } else {
        0.0
    };
    let mut mn = cols.iter().map(|c| c.min).sum::<f32>() + edges;
    let mut mx = cols.iter().map(|c| c.max).sum::<f32>() + edges;
    for cap in &g.captions {
        let (a, _) = intrinsic::outer_sizes(ctx, cap);
        mn = mn.max(a);
        mx = mx.max(a);
    }
    (mn, mx.max(mn))
}

/// Distribute the grid width over the columns.
fn distribute(cols: &[Col], width: f32) -> Vec<f32> {
    let n = cols.len();
    if n == 0 {
        return Vec::new();
    }
    let mut w = vec![0.0f32; n];
    // percentage columns first, but never squeezing the other columns
    // below their min-content widths
    let auto_min: f32 = cols.iter().filter(|c| c.pct.is_none()).map(|c| c.min).sum();
    let pct_room = (width - auto_min).max(0.0);
    let pct_want: f32 = cols
        .iter()
        .filter_map(|c| c.pct.map(|p| c.min.max(width * p / 100.0)))
        .sum();
    let k = if pct_want > pct_room && pct_want > 0.0 {
        pct_room / pct_want
    } else {
        1.0
    };
    let mut rest = width;
    let mut auto_cols = Vec::new();
    for (i, c) in cols.iter().enumerate() {
        if let Some(p) = c.pct {
            w[i] = c.min.max(width * p / 100.0 * k);
            rest -= w[i];
        } else {
            auto_cols.push(i);
        }
    }
    if auto_cols.is_empty() {
        // only percentage columns: scale to fill
        let sum: f32 = w.iter().sum();
        if sum > 0.0 && sum < width {
            for v in &mut w {
                *v *= width / sum;
            }
        }
        return w;
    }
    let sum_min: f32 = auto_cols.iter().map(|&i| cols[i].min).sum();
    let sum_max: f32 = auto_cols.iter().map(|&i| cols[i].max).sum();
    if rest >= sum_max {
        let extra = rest - sum_max;
        for &i in &auto_cols {
            w[i] = cols[i].max
                + if sum_max > 0.0 {
                    extra * cols[i].max / sum_max
                } else {
                    extra / auto_cols.len() as f32
                };
        }
    } else if rest > sum_min {
        let t = (rest - sum_min) / (sum_max - sum_min).max(0.001);
        for &i in &auto_cols {
            w[i] = cols[i].min + (cols[i].max - cols[i].min) * t;
        }
    } else {
        for &i in &auto_cols {
            w[i] = cols[i].min;
        }
    }
    w
}

/// Lay out the table grid and captions in a content box `cw` wide.
pub(crate) fn layout<'a>(ctx: &Ctx<'a>, t: &'a LBox, cw: f32, ch: Option<f32>) -> ContentOut {
    let ts = &t.style;
    let g = build(ctx, t);
    let (hs, vs) = spacing(ts);
    let cols = columns(ctx, &g, hs);
    let nc = g.ncols;
    let nr = g.rows.len();
    let edges = if nc > 0 { hs * (nc + 1) as f32 } else { 0.0 };
    let widths = distribute(&cols, (cw - edges).max(0.0));
    let mut col_x = vec![0.0f32; nc + 1];
    let mut x = hs;
    for i in 0..nc {
        col_x[i] = x;
        x += widths[i] + hs;
    }
    col_x[nc] = x;
    let mut out = ContentOut {
        empty: nc == 0 && g.captions.is_empty(),
        ..Default::default()
    };

    // captions above
    let mut y = 0.0f32;
    let mut caption_frags = Vec::new();
    let mut after_caps = Vec::new();
    for cap in &g.captions {
        let mut c = Constraints::new(cw, None, WidthMode::Fill(cw));
        c.bfc_root = true;
        let laid = layout_box(ctx, cap, &c, None, false);
        if cap.style.caption_bottom {
            after_caps.push(laid);
        } else {
            let mut f = laid.frag;
            f.rect.x = laid.margin[3];
            f.rect.y = y + laid.margin[0];
            y += f.rect.h + laid.margin[0] + laid.margin[2];
            caption_frags.push(f);
        }
    }
    let grid_top = y;

    // lay out cells at their column widths
    let mut laid: Vec<Option<Laid>> = Vec::with_capacity(g.cells.len());
    for c in &g.cells {
        let end = (c.col + c.colspan).min(nc);
        let w = col_x[end] - col_x[c.col] - hs;
        let mut cons = Constraints::new(cw, None, WidthMode::Exact(w.max(0.0)));
        cons.bfc_root = true;
        laid.push(Some(layout_box(ctx, c.b, &cons, None, false)));
    }
    // row heights
    let mut heights = vec![0.0f32; nr];
    for (r, row) in g.rows.iter().enumerate() {
        if let Some(rb) = row.b {
            if let Some(h) = rb.style.height.resolve_opt(None) {
                heights[r] = heights[r].max(h);
            }
        }
    }
    let is_baseline = |s: &ComputedStyle| {
        matches!(
            s.vertical_align,
            VerticalAlign::Baseline
                | VerticalAlign::Sub
                | VerticalAlign::Super
                | VerticalAlign::Length(_)
        )
    };
    let mut above = vec![0.0f32; nr];
    let mut below = vec![0.0f32; nr];
    for (i, c) in g.cells.iter().enumerate() {
        let l = laid[i].as_ref().unwrap();
        let h = l.frag.rect.h;
        if c.rowspan == 1 {
            heights[c.row] = heights[c.row].max(h);
            if is_baseline(&c.b.style) {
                let a = l.first_baseline.unwrap_or(h);
                above[c.row] = above[c.row].max(a);
                below[c.row] = below[c.row].max(h - a);
            }
        }
    }
    for r in 0..nr {
        heights[r] = heights[r].max(above[r] + below[r]);
    }
    for (i, c) in g.cells.iter().enumerate() {
        if c.rowspan > 1 {
            let h = laid[i].as_ref().unwrap().frag.rect.h;
            let end = (c.row + c.rowspan).min(nr);
            let total: f32 =
                heights[c.row..end].iter().sum::<f32>() + vs * (end - c.row - 1) as f32;
            if h > total {
                heights[end - 1] += h - total;
            }
        }
    }
    // a taller specified table height grows the rows evenly
    let natural: f32 =
        heights.iter().sum::<f32>() + if nr > 0 { vs * (nr + 1) as f32 } else { 0.0 };
    if let Some(h) = ch {
        if h - grid_top > natural && nr > 0 {
            let add = (h - grid_top - natural) / nr as f32;
            for v in &mut heights {
                *v += add;
            }
        }
    }
    let mut row_y = vec![0.0f32; nr + 1];
    let mut yy = grid_top + if nr > 0 { vs } else { 0.0 };
    for r in 0..nr {
        row_y[r] = yy;
        yy += heights[r] + vs;
    }
    row_y[nr] = yy;
    let grid_bottom = if nr > 0 { yy } else { grid_top };

    // backgrounds of row groups and rows (painted below the cells)
    let anon = Arc::new(ComputedStyle::inherit_from(ts));
    let gx = hs;
    let gw = (col_x[nc] - hs - hs).max(0.0);
    for grp in &g.groups {
        if let Some(gb) = grp.b {
            if grp.end > grp.start {
                let r = Rect::new(
                    gx,
                    row_y[grp.start],
                    gw,
                    row_y[grp.end] - vs - row_y[grp.start],
                );
                let mut f = Fragment::new(gb.node, gb.style.clone(), FragKind::Box, r);
                f.border = gb.style.border_width;
                out.children.push(f);
            }
        }
    }
    for (r, row) in g.rows.iter().enumerate() {
        if let Some(rb) = row.b {
            let rect = Rect::new(gx, row_y[r], gw, heights[r]);
            let mut f = Fragment::new(rb.node, rb.style.clone(), FragKind::Box, rect);
            f.border = rb.style.border_width;
            out.children.push(f);
        }
    }
    let _ = anon;

    // cells
    let collapse = ts.border_collapse;
    let tb = ts.border_width;
    let mut first_baseline = None;
    for (i, c) in g.cells.iter().enumerate() {
        let l = laid[i].take().unwrap();
        let end_r = (c.row + c.rowspan).min(nr);
        let end_c = (c.col + c.colspan).min(nc);
        let h = row_y[end_r] - vs - row_y[c.row];
        let mut f = l.frag;
        let content_h = f.rect.h;
        let off = match &c.b.style.vertical_align {
            VerticalAlign::Top | VerticalAlign::TextTop => 0.0,
            VerticalAlign::Bottom | VerticalAlign::TextBottom => h - content_h,
            VerticalAlign::Middle => (h - content_h) / 2.0,
            _ => {
                if c.rowspan == 1 {
                    above[c.row] - l.first_baseline.unwrap_or(content_h)
                } else {
                    0.0
                }
            }
        };
        if off > 0.0 {
            for ch in &mut f.children {
                shift(ch, 0.0, off);
            }
        }
        if c.row == 0 && first_baseline.is_none() {
            first_baseline = l.first_baseline.map(|b| b + off + row_y[0]);
        }
        f.rect.x = col_x[c.col];
        f.rect.y = row_y[c.row];
        f.rect.h = h.max(content_h);
        if collapse {
            // one border per grid line: cells keep right/bottom, the table
            // (or the first row/column) provides the outer edges
            if c.col > 0 || tb[3] > 0.0 {
                f.border[3] = 0.0;
            }
            if c.row > 0 || tb[0] > 0.0 {
                f.border[0] = 0.0;
            }
            if end_c == nc && tb[1] > 0.0 {
                f.border[1] = 0.0;
            }
            if end_r == nr && tb[2] > 0.0 {
                f.border[2] = 0.0;
            }
        }
        out.children.push(f);
    }

    // captions below
    let mut y = grid_bottom;
    for l in after_caps {
        let mut f = l.frag;
        f.rect.x = l.margin[3];
        f.rect.y = y + l.margin[0];
        y += f.rect.h + l.margin[0] + l.margin[2];
        caption_frags.push(f);
    }
    out.children.splice(0..0, caption_frags);
    out.height = y;
    out.first_baseline = first_baseline;
    out.last_baseline = first_baseline;
    if nc > 0 {
        out.empty = false;
    }
    out
}
