//! Tables (CSS 2 §17): the cell grid with colspan/rowspan, automatic
//! column widths from cell min/max-content, percentage columns,
//! border-spacing, row heights, cell vertical alignment (incl. baseline),
//! captions, and a simple collapsed-border model.

use cs_mem::LeanSort;
use std::sync::Arc;

use cs_css::style::{BorderStyle, Display, Position, VerticalAlign};
use cs_css::values::CColor;
use cs_css::ComputedStyle;
use cs_dom::Document;

use crate::block::{layout_box, shift, Constraints, ContentOut, Laid, WidthMode};
use crate::boxes::{BlockKind, BoxKind, LBox};
use crate::fragment::{FragKind, Fragment, Rect};
use crate::sticky::Sticky;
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

fn span_attr(doc: &Document, b: &LBox, name: &str, default: usize) -> usize {
    let Some(n) = b.node else { return default };
    match doc
        .attr(n, name)
        .and_then(|v| v.trim().parse::<usize>().ok())
    {
        Some(v) => v,
        None => default,
    }
}

fn build<'a>(doc: &Document, t: &'a LBox) -> Grid<'a> {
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
                    span_attr(doc, c, "colspan", 1).clamp(1, 1000)
                } else {
                    1
                };
                let mut rowspan = if is_cell {
                    span_attr(doc, c, "rowspan", 1)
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
    if t.style.rtl {
        // the first column is on the right
        for c in &mut g.cells {
            c.col = g.ncols.saturating_sub(c.col + c.colspan);
        }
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
    multi.lean_sort_by_key(|c| c.colspan);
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
    let g = build(ctx.doc, t);
    let (hs, _) = spacing(&t.style);
    let cols = columns(ctx, &g, hs);
    let edges = if g.ncols > 0 {
        hs * (g.ncols + 1) as f32
    } else {
        0.0
    };
    let mut mn = cols.iter().map(|c| c.min).sum::<f32>() + edges;
    let mut mx = cols.iter().map(|c| c.max).sum::<f32>() + edges;
    // captions are as wide as the table's border box
    let pb = crate::block::hsum(&crate::block::padding(&t.style, 0.0))
        + crate::block::hsum(&t.style.border_width);
    for cap in &g.captions {
        let (a, _) = intrinsic::outer_sizes(ctx, cap);
        let a = (a - pb).max(0.0);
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

/// Lay out the table grid in a content box `cw` wide, and the captions
/// above and below the table's border box (`bw` wide).
#[inline(never)]
pub(crate) fn layout<'a>(
    ctx: &Ctx<'a>,
    t: &'a LBox,
    cw: f32,
    bw: f32,
    ch: Option<f32>,
) -> ContentOut {
    let ts = &t.style;
    let g = build(ctx.doc, t);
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

    // captions: outside the table's border box (CSS 2.1 §17.4)
    let mut caps_y = 0.0f32;
    let mut after_caps = Vec::new();
    for cap in &g.captions {
        let mut c = Constraints::new(bw, None, WidthMode::Fill(bw));
        c.bfc_root = true;
        let laid = layout_box(ctx, cap, &c, None, false);
        if cap.style.caption_bottom {
            after_caps.push(laid);
        } else {
            let mut f = laid.frag;
            f.rect.x = laid.margin[3];
            f.rect.y = caps_y + laid.margin[0];
            caps_y += f.rect.h + laid.margin[0] + laid.margin[2];
            out.caps_top_frags.push(f);
        }
    }
    out.caps_top = caps_y;
    let grid_top = 0.0f32;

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
    let gx = hs;
    let gw = (col_x[nc] - hs - hs).max(0.0);
    // a sticky row or row group moves its cells: they become its children
    // (`parent` is the path to the fragment that takes a row's cells)
    let mut parent: Vec<Vec<usize>> = vec![Vec::new(); nr];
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
                if gb.style.position == Position::Sticky {
                    f.sticky = Sticky::of(&gb.style, cw);
                    f.positioned = true;
                    parent[grp.start..grp.end].fill(vec![out.children.len()]);
                }
                out.children.push(f);
            }
        }
    }
    for (r, row) in g.rows.iter().enumerate() {
        if let Some(rb) = row.b {
            let rect = Rect::new(gx, row_y[r], gw, heights[r]);
            let mut f = Fragment::new(rb.node, rb.style.clone(), FragKind::Box, rect);
            f.border = rb.style.border_width;
            let sticky = rb.style.position == Position::Sticky;
            if sticky {
                f.sticky = Sticky::of(&rb.style, cw);
                f.positioned = true;
            }
            let at = put(&mut out.children, &parent[r], f);
            if sticky {
                parent[r].push(at);
            }
        }
    }

    // cells
    let collapse = ts.border_collapse;
    let mut first_baseline = None;
    for (i, c) in g.cells.iter().enumerate() {
        let l = laid[i].take().unwrap();
        let end_r = (c.row + c.rowspan).min(nr);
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
        if off > 0.0 || collapse || c.b.atomic || c.b.is_out_of_flow() {
            f.memo = 0; // changed here, or `reuse` does not see it is a cell
        }
        if off > 0.0 {
            crate::reuse::open(&mut f);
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
            // each grid line is drawn once: by the table at its outer
            // edges, by the cell after / below it elsewhere
            let bd = f.border;
            let (first, side) = if ts.rtl {
                (c.col + c.colspan >= nc, 1)
            } else {
                (c.col == 0, 3)
            };
            let mut lines = [if c.row > 0 { bd[0] * 2.0 } else { 0.0 }, 0.0, 0.0, 0.0];
            if !first {
                lines[side] = bd[side] * 2.0;
            }
            f.paint_border = Some(lines);
            // the line is centred on the grid line, which is the cell's edge
            f.paint_offset = [if ts.rtl { bd[1] } else { -bd[3] }, -bd[0]];
        }
        put(&mut out.children, &parent[c.row], f);
    }

    // captions below
    let mut y = 0.0f32;
    for l in after_caps {
        let mut f = l.frag;
        f.rect.x = l.margin[3];
        f.rect.y = y + l.margin[0];
        y += f.rect.h + l.margin[0] + l.margin[2];
        out.caps_bottom_frags.push(f);
    }
    out.caps_bottom = y;
    out.height = grid_bottom;
    out.first_baseline = first_baseline;
    out.last_baseline = first_baseline;
    if nc > 0 {
        out.empty = false;
    }
    out
}

/// Add `f` (table coordinates) to the fragment at `path` under `top`, or to
/// `top` itself when the path is empty; returns its index there.
fn put(top: &mut Vec<Fragment>, path: &[usize], mut f: Fragment) -> usize {
    let mut v = top;
    for &i in path {
        let p = &mut v[i];
        shift(&mut f, -p.rect.x, -p.rect.y);
        v = &mut p.children;
    }
    v.push(f);
    v.len() - 1
}

// ---- collapsing border model (CSS 2.1 §17.6.2) ----

/// One border candidate at a grid line.
#[derive(Clone, Copy)]
struct Edge {
    w: f32,
    style: BorderStyle,
    color: CColor,
    /// Source: cell 4, row 3, row group 2, table 0 (higher wins a tie).
    rank: u8,
}

fn edge(s: &ComputedStyle, side: usize, rank: u8) -> Option<Edge> {
    if s.border_style[side] == BorderStyle::None {
        return None;
    }
    Some(Edge {
        w: s.border_width[side],
        style: s.border_style[side],
        color: s.border_color[side],
        rank,
    })
}

fn style_rank(s: BorderStyle) -> u8 {
    match s {
        BorderStyle::Double => 8,
        BorderStyle::Solid => 7,
        BorderStyle::Dashed => 6,
        BorderStyle::Dotted => 5,
        BorderStyle::Ridge => 4,
        BorderStyle::Outset => 3,
        BorderStyle::Groove => 2,
        BorderStyle::Inset => 1,
        _ => 0,
    }
}

/// Conflict resolution: `hidden` wins, then the widest, then the style,
/// then the source. `None` when no box has a border here.
fn resolve(cands: &[Edge]) -> Option<Edge> {
    if let Some(h) = cands.iter().find(|e| e.style == BorderStyle::Hidden) {
        return Some(*h);
    }
    let mut best: Option<Edge> = None;
    for e in cands {
        let better = match &best {
            None => true,
            Some(b) => (e.w, style_rank(e.style), e.rank) > (b.w, style_rank(b.style), b.rank),
        };
        if better {
            best = Some(*e);
        }
    }
    best
}

fn push(v: &mut Vec<Edge>, e: Option<Edge>) {
    if let Some(e) = e {
        v.push(e);
    }
}

/// Give the table, its cells and rows the borders of the collapsing
/// model: each box keeps half of the resolved border on each side (the
/// other half belongs to the neighbour, or to the table's border at the
/// outer edges), rows and row groups keep none. Layout then needs no
/// special cases: boxes just have these (half) borders.
pub(crate) fn collapse_borders(doc: &Document, t: &mut LBox) {
    use std::collections::{HashMap, HashSet};
    let (cell_edges, table_edges, zero) = {
        let g = build(doc, t);
        let nr = g.rows.len();
        let nc = g.ncols;
        let mut at: Vec<Vec<Option<usize>>> = vec![vec![None; nc]; nr];
        for (i, c) in g.cells.iter().enumerate() {
            for r in c.row..(c.row + c.rowspan).min(nr) {
                for col in c.col..(c.col + c.colspan).min(nc) {
                    at[r][col] = Some(i);
                }
            }
        }
        let mut group_of: Vec<Option<(&LBox, usize, usize)>> = vec![None; nr];
        for grp in &g.groups {
            if let Some(gb) = grp.b {
                for r in grp.start..grp.end {
                    group_of[r] = Some((gb, grp.start, grp.end));
                }
            }
        }
        let ts = &t.style;
        // candidates at the horizontal grid line `i` over column `col`
        let h_line = |i: usize, col: usize| -> Vec<Edge> {
            let mut v = Vec::new();
            if i > 0 {
                if let Some(a) = at[i - 1][col] {
                    push(&mut v, edge(&g.cells[a].b.style, 2, 4));
                }
                if let Some(rb) = g.rows[i - 1].b {
                    push(&mut v, edge(&rb.style, 2, 3));
                }
                if let Some((gb, _, end)) = group_of[i - 1] {
                    if end == i {
                        push(&mut v, edge(&gb.style, 2, 2));
                    }
                }
            } else {
                push(&mut v, edge(ts, 0, 0));
            }
            if i < nr {
                if let Some(a) = at[i][col] {
                    push(&mut v, edge(&g.cells[a].b.style, 0, 4));
                }
                if let Some(rb) = g.rows[i].b {
                    push(&mut v, edge(&rb.style, 0, 3));
                }
                if let Some((gb, start, _)) = group_of[i] {
                    if start == i {
                        push(&mut v, edge(&gb.style, 0, 2));
                    }
                }
            } else {
                push(&mut v, edge(ts, 2, 0));
            }
            v
        };
        // candidates at the vertical grid line `j` over row `r`
        let v_line = |j: usize, r: usize| -> Vec<Edge> {
            let mut v = Vec::new();
            if j > 0 {
                if let Some(a) = at[r][j - 1] {
                    push(&mut v, edge(&g.cells[a].b.style, 1, 4));
                }
            } else {
                push(&mut v, edge(ts, 3, 0));
                if let Some(rb) = g.rows[r].b {
                    push(&mut v, edge(&rb.style, 3, 3));
                }
                if let Some((gb, ..)) = group_of[r] {
                    push(&mut v, edge(&gb.style, 3, 2));
                }
            }
            if j < nc {
                if let Some(a) = at[r][j] {
                    push(&mut v, edge(&g.cells[a].b.style, 3, 4));
                }
            } else {
                push(&mut v, edge(ts, 1, 0));
                if let Some(rb) = g.rows[r].b {
                    push(&mut v, edge(&rb.style, 1, 3));
                }
                if let Some((gb, ..)) = group_of[r] {
                    push(&mut v, edge(&gb.style, 1, 2));
                }
            }
            if ts.rtl {
                v.reverse(); // the cell before wins a tie
            }
            v
        };
        let mut cells: HashMap<*const LBox, [Option<Edge>; 4]> = HashMap::new();
        for c in &g.cells {
            let (r1, c1) = ((c.row + c.rowspan).min(nr), (c.col + c.colspan).min(nc));
            let mut top = Vec::new();
            let mut bottom = Vec::new();
            for col in c.col..c1 {
                top.extend(h_line(c.row, col));
                bottom.extend(h_line(r1, col));
            }
            let mut left = Vec::new();
            let mut right = Vec::new();
            for r in c.row..r1 {
                left.extend(v_line(c.col, r));
                right.extend(v_line(c1, r));
            }
            cells.insert(
                c.b as *const LBox,
                [
                    resolve(&top),
                    resolve(&right),
                    resolve(&bottom),
                    resolve(&left),
                ],
            );
        }
        let mut tt = Vec::new();
        let mut tb = Vec::new();
        for col in 0..nc {
            tt.extend(h_line(0, col));
            tb.extend(h_line(nr, col));
        }
        let mut tl = Vec::new();
        let mut tr = Vec::new();
        for r in 0..nr {
            tl.extend(v_line(0, r));
            tr.extend(v_line(nc, r));
        }
        let table = [resolve(&tt), resolve(&tr), resolve(&tb), resolve(&tl)];
        let mut zero: HashSet<*const LBox> = HashSet::new();
        for grp in &g.groups {
            if let Some(gb) = grp.b {
                zero.insert(gb as *const LBox);
            }
        }
        for r in &g.rows {
            if let Some(rb) = r.b {
                zero.insert(rb as *const LBox);
            }
        }
        (cells, table, zero)
    };
    fn halve(b: &mut LBox, e: &[Option<Edge>; 4]) {
        let mut s = (*b.style).clone();
        for (i, e) in e.iter().enumerate() {
            match e {
                Some(e) if e.style != BorderStyle::Hidden => {
                    s.border_width[i] = e.w / 2.0;
                    s.border_style[i] = e.style;
                    s.border_color[i] = e.color;
                }
                _ => {
                    s.border_width[i] = 0.0;
                    s.border_style[i] = BorderStyle::None;
                }
            }
        }
        b.style = Arc::new(s);
        b.whole = false;
    }
    fn apply(
        b: &mut LBox,
        cells: &HashMap<*const LBox, [Option<Edge>; 4]>,
        zero: &HashSet<*const LBox>,
    ) {
        for c in &mut b.children {
            let p = c as *const LBox;
            if let Some(e) = cells.get(&p) {
                halve(c, e);
            } else if zero.contains(&p) {
                let mut s = (*c.style).clone();
                s.border_width = [0.0; 4];
                c.style = Arc::new(s);
                c.whole = false;
                apply(c, cells, zero);
            }
        }
    }
    apply(t, &cell_edges, &zero);
    halve(t, &table_edges);
}
