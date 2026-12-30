//! Multi-column layout (CSS Multi-column 1, CSS Fragmentation 3).
//!
//! The content is laid out once, as one tall strip as wide as a column, and
//! the strip is then cut into columns. `Strip` holds where it may be cut:
//! never through a line or a box that cannot be split, and only when
//! nothing else works through `break-inside: avoid` or the first or last
//! two lines of a paragraph. A box that is cut becomes one
//! fragment per column. `column-span: all` boxes are laid out in the strip
//! at the full width and separate rows of columns.
//!
//! Because the strip is laid out before it is cut, a float still shortens
//! the lines that move to the next column, and a multi-column box inside
//! another one is not itself cut.

use cs_mem::LeanSort;
use std::sync::Arc;

use cs_css::columns::ColumnStyle;
use cs_css::style::Float;
use cs_css::ComputedStyle;

use crate::block::{margins, shift, ContentOut};
use crate::boxes::LBox;
use crate::ellipsis::same_flow;
use crate::fragment::{FragKind, Fragment, Line, Rect};

/// Most columns made in one row; the last takes the rest of the content.
const MAX_MADE: usize = 1_000;
/// Most pieces boxes are cut into per container; the rest are not cut.
const MAX_PIECES: usize = 100_000;
const EPS: f32 = 0.01;

/// Where the strip may be cut. All positions are in strip coordinates.
#[derive(Default)]
struct Strip {
    /// Never cut inside these.
    hard: Vec<(f32, f32)>,
    /// Avoid cutting inside these.
    soft: Vec<(f32, f32)>,
    /// The largest end among `soft[..=i]`.
    soft_end: Vec<f32>,
    /// Space between two boxes (from, to) and the top margin of the second.
    /// A cut there drops the space.
    gaps: Vec<(f32, f32, f32)>,
    /// The same gaps by where they end.
    gaps_by_end: Vec<(f32, f32, f32)>,
    /// Forced breaks: the top of the box after it, and its top margin.
    forced: Vec<(f32, f32)>,
    /// The last two lines of paragraphs (`widows`), and the tops of the two
    /// lines before them: a cut above leaves two lines here or none.
    widows: Vec<[f32; 4]>,
    /// `column-span: all` boxes: top, bottom and the margin of the box above.
    spans: Vec<(f32, f32, f32)>,
    /// The bottoms of lines and of boxes without content.
    ends: Vec<f32>,
    /// Where the content ends (without its last margin).
    end: f32,
}

/// A box that goes to one column whole.
fn monolithic(f: &Fragment) -> bool {
    !matches!(f.kind, FragKind::Box)
        || f.is_scroll_container()
        || (f.style.display.is_inline_level() && f.style.float == Float::None)
        || f.style.column_style().is_container()
}

fn in_flow(f: &Fragment) -> bool {
    !matches!(f.kind, FragKind::Placeholder(_) | FragKind::Marker { .. })
        && f.style.float == Float::None
}

fn is_span(f: &Fragment) -> bool {
    f.style.column_style().span_all && in_flow(f)
}

/// The margin above the first box of `f`'s top edge: its own collapsed with
/// those of its first children.
fn top_margin(f: &Fragment, cw: f32) -> f32 {
    let m = margins(&f.style, cw)[0].unwrap_or(0.0);
    match f.children.iter().find(|c| in_flow(c)) {
        Some(c) if same_flow(f) && f.lines.is_empty() && c.rect.y.abs() < EPS => {
            m.max(top_margin(c, cw))
        }
        _ => m,
    }
}

/// The margin below the last box of `f`'s bottom edge.
fn bottom_margin(f: &Fragment, cw: f32) -> f32 {
    let m = margins(&f.style, cw)[2].unwrap_or(0.0);
    match f.children.iter().rfind(|c| in_flow(c)) {
        Some(c)
            if same_flow(f)
                && f.lines.is_empty()
                && (c.rect.bottom() - f.rect.h).abs() < EPS
                && c.rect.h > EPS =>
        {
            m.max(bottom_margin(c, cw))
        }
        _ => m,
    }
}

/// Does a box or its first (last) child ask for a break before (after) it?
fn wants_break(f: &Fragment, after: bool) -> bool {
    let c = f.style.column_style();
    let own = if after { c.break_after } else { c.break_before };
    let mut kids = f.children.iter().filter(|c| in_flow(c));
    let edge = if after { kids.next_back() } else { kids.next() };
    own || (same_flow(f) && f.lines.is_empty() && edge.is_some_and(|k| wants_break(k, after)))
}

impl Strip {
    fn new(kids: &[Fragment], lines: &[Line], cw: f32) -> Strip {
        let mut s = Strip::default();
        s.collect(kids, lines, 0.0, Some(0.0), true, cw);
        let by_start = |a: &(f32, f32), b: &(f32, f32)| a.0.total_cmp(&b.0);
        s.hard.retain(|h| h.1 - h.0 > EPS);
        s.hard.lean_sort_by(by_start);
        // overlapping ones act as one
        let mut merged: Vec<(f32, f32)> = Vec::with_capacity(s.hard.len());
        for h in std::mem::take(&mut s.hard) {
            match merged.last_mut() {
                Some(m) if h.0 < m.1 - EPS => m.1 = m.1.max(h.1),
                _ => merged.push(h),
            }
        }
        s.hard = merged;
        s.soft.lean_sort_by(by_start);
        let mut end = f32::NEG_INFINITY;
        s.soft_end = s
            .soft
            .iter()
            .map(|x| {
                end = end.max(x.1);
                end
            })
            .collect();
        s.widows.lean_sort_by(|a, b| a[0].total_cmp(&b[0]));
        s.ends.lean_sort_by(f32::total_cmp);
        s.gaps.lean_sort_by(|a, b| a.0.total_cmp(&b.0));
        s.gaps_by_end.clone_from(&s.gaps);
        s.gaps_by_end.lean_sort_by(|a, b| a.1.total_cmp(&b.1));
        s.forced.lean_sort_by(by_start);
        s.forced.dedup_by(|a, b| (a.0 - b.0).abs() < EPS);
        s.spans.lean_sort_by(|a, b| a.0.total_cmp(&b.0));
        s
    }

    /// `y` is the strip position of the parent's origin. The first content
    /// may not be cut off from what is above it since `lead`.
    fn collect(
        &mut self,
        kids: &[Fragment],
        lines: &[Line],
        y: f32,
        lead: Option<f32>,
        flow: bool,
        cw: f32,
    ) {
        for (i, l) in lines.iter().enumerate() {
            let top = lead.filter(|_| i == 0).unwrap_or(y + l.top);
            self.hard.push((top, y + l.bottom));
            self.ends.push(y + l.bottom);
            self.end = self.end.max(y + l.bottom);
        }
        // `orphans` and `widows` are 2; orphans win in three lines
        let n = lines.len();
        if n >= 2 {
            self.soft.push((y + lines[0].top, y + lines[1].bottom));
        }
        if n >= 4 {
            let top = |i: usize| y + lines[i].top;
            self.widows
                .push([top(n - 2), y + lines[n - 1].bottom, top(n - 4), top(n - 3)]);
        }
        let first = kids
            .iter()
            .filter(|k| in_flow(k))
            .map(|k| k.rect.y)
            .fold(f32::INFINITY, f32::min);
        // siblings in order, for the gaps between them
        let mut sib: Vec<(f32, f32, &Fragment)> = Vec::new();
        let mut after = false;
        let mut seen = false;
        for k in kids {
            if matches!(k.kind, FragKind::Placeholder(_) | FragKind::Marker { .. })
                || (!lines.is_empty() && k.style.float == Float::None)
            {
                continue;
            }
            let (t, b) = (y + k.rect.y, y + k.rect.bottom());
            self.end = self.end.max(b);
            let fl = in_flow(k);
            if k.children.is_empty() && k.lines.is_empty() {
                self.ends.push(b);
            }
            if fl {
                if flow && seen && (after || wants_break(k, false)) {
                    self.forced.push((t, top_margin(k, cw)));
                }
                after = wants_break(k, true);
                seen = true;
                sib.push((t, b, k));
            }
            if flow && is_span(k) {
                let above = sib.len().checked_sub(2).map(|i| sib[i].2);
                let above = above.filter(|f| !is_span(f));
                self.spans
                    .push((t, b, above.map_or(0.0, |f| bottom_margin(f, cw))));
                after = false;
                seen = false;
                continue;
            }
            let lead = lead.filter(|_| fl && k.rect.y <= first + EPS);
            if monolithic(k) {
                self.hard.push((lead.unwrap_or(t), b));
                continue;
            }
            if k.style.column_style().avoid_inside {
                self.soft.push((t, b));
            }
            let tail = k.border[2] + k.padding[2];
            if tail > 0.0 {
                // stays with the line or box right above it
                let last = k.children.iter().filter(|c| in_flow(c));
                let last = last.max_by(|a, b| a.rect.bottom().total_cmp(&b.rect.bottom()));
                let (end, margin) = match (last, k.lines.last()) {
                    (_, Some(l)) => (l.bottom, 0.0),
                    (Some(c), _) => (c.rect.bottom(), bottom_margin(c, cw)),
                    _ => (0.0, 0.0),
                };
                let from = b - tail;
                let close = t + end >= from - margin - EPS;
                let from = if close { from.min(t + end) } else { from };
                self.hard.push((from - 3.0 * EPS, b));
            }
            self.collect(
                &k.children,
                &k.lines,
                t,
                Some(lead.unwrap_or(t)),
                flow && same_flow(k),
                cw,
            );
        }
        sib.lean_sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut end = f32::INFINITY;
        for (t, b, k) in sib {
            if t > end + EPS {
                self.gaps
                    .push((end, t, if flow { top_margin(k, cw) } else { 0.0 }));
            }
            end = if end.is_finite() { end.max(b) } else { b };
        }
    }

    /// The hard interval `y` is strictly inside of.
    fn hard_at(&self, y: f32) -> Option<(f32, f32)> {
        let i = self.hard.partition_point(|h| h.0 < y - EPS);
        let h = *self.hard.get(i.checked_sub(1)?)?;
        (h.1 > y + EPS).then_some(h)
    }

    fn soft_at(&self, y: f32) -> Option<(f32, f32)> {
        let i = self.soft.partition_point(|h| h.0 < y - EPS);
        (0..i)
            .rev()
            .take(256)
            .take_while(|&k| self.soft_end[k] > y + EPS)
            .map(|k| self.soft[k])
            .find(|s| s.1 > y + EPS)
    }

    /// The two last lines of a paragraph `y` is between, unless moving both
    /// would leave a single line in the column that starts at `from`.
    fn widows_at(&self, from: f32, y: f32) -> Option<(f32, f32)> {
        let i = self.widows.partition_point(|w| w[0] < y - EPS);
        self.widows[..i]
            .iter()
            .rev()
            .take(16)
            .find(|w| w[1] > y + EPS && !(from > w[2] + EPS && from <= w[3] + EPS))
            .map(|w| (w[0], w[1]))
    }

    /// Where to end the column that starts at `from` and has room up to
    /// `limit`, and whether that cuts something to avoid cutting.
    fn cut(&self, from: f32, limit: f32) -> (f32, bool) {
        // rounding must not keep out what just fits
        let i = self.hard.partition_point(|h| h.1 <= limit);
        let end = self.hard.get(i).map_or(limit, |h| h.1);
        let limit = if end < limit + 2.0 * EPS { end } else { limit };
        let mut y = limit;
        loop {
            let h = self
                .hard_at(y)
                .or_else(|| self.soft_at(y))
                .or_else(|| self.widows_at(from, y));
            match h {
                None => return (y, false),
                Some(h) if h.0 > from + EPS => y = h.0,
                Some(_) => break,
            }
        }
        match self.hard_at(limit) {
            None => (limit, true),
            Some(h) if h.0 > from + EPS => (h.0, true),
            // too tall for any column: it overflows
            Some(h) => (h.1, false),
        }
    }

    /// Where the content after a cut at `y` starts.
    fn skip(&self, y: f32) -> f32 {
        let next = self.hard.partition_point(|h| h.1 <= y + EPS);
        let next = self.hard.get(next).map_or(f32::INFINITY, |h| h.0);
        // the last gaps before `y`: nested boxes end in the same place
        let i = self.gaps.partition_point(|g| g.0 <= y + EPS);
        self.gaps[..i]
            .iter()
            .rev()
            .take(64)
            .filter(|g| g.1 > y + EPS)
            .map(|g| g.1)
            .fold(y, f32::max)
            .min(next.max(y))
    }

    /// Cut the row `r` into columns `h` tall.
    fn fill(&self, r: &Row, h: f32) -> Filled {
        let mut out = Filled::default();
        let (mut from, mut origin) = (r.from, r.origin);
        while out.cols.len() < MAX_MADE {
            let limit = origin + h;
            let f = self.forced.partition_point(|f| f.0 <= from + EPS);
            let forced = self.forced.get(f).filter(|f| f.0 < r.end - EPS);
            let stop = match forced {
                Some(f) => self.gap_to(f.0).map_or(f.0, |g| g.0),
                None => r.end,
            };
            if stop <= limit + EPS {
                out.push(from, origin, stop);
                let Some(&(top, margin)) = forced else {
                    return out;
                };
                (from, origin) = (top, top - margin);
                continue;
            }
            let (mut y, bad) = self.cut(from, limit);
            if y <= from + EPS {
                y = from + h.max(1.0);
            }
            out.violated |= bad;
            out.push(from, origin, y.min(r.end));
            from = self.skip(y);
            origin = from;
            if from >= r.end - EPS {
                return out;
            }
        }
        out
    }

    /// The gap that ends at `y`.
    fn gap_to(&self, y: f32) -> Option<&(f32, f32, f32)> {
        let i = self.gaps_by_end.partition_point(|g| g.1 <= y - EPS);
        self.gaps_by_end.get(i).filter(|g| g.1 < y + EPS)
    }

    /// The gap that starts at `y`.
    fn gap_from(&self, y: f32) -> Option<&(f32, f32, f32)> {
        let i = self.gaps.partition_point(|g| g.0 <= y - EPS);
        self.gaps.get(i).filter(|g| g.0 < y + EPS)
    }

    /// The smallest height at which the row fits in `n` columns.
    fn balance(&self, r: &Row, n: usize) -> f32 {
        // each run between forced breaks gets a column, then the tallest
        // gets one more until there are `n`
        let mut runs: Vec<(f32, u32)> = Vec::new();
        let mut start = r.origin;
        let first = self.forced.partition_point(|f| f.0 <= r.from + EPS);
        for f in self.forced[first..]
            .iter()
            .take_while(|f| f.0 < r.end - EPS)
        {
            runs.push((f.0 - start, 1));
            start = f.0 - f.1;
        }
        runs.push((r.total - start, 1));
        let tallest = |runs: &[(f32, u32)]| {
            (0..runs.len())
                .max_by(|&a, &b| {
                    let v = |i: usize| runs[i].0 / runs[i].1 as f32;
                    v(a).total_cmp(&v(b))
                })
                .unwrap_or(0)
        };
        for _ in runs.len()..n {
            let i = tallest(&runs);
            runs[i].1 += 1;
        }
        let t = runs[tallest(&runs)];
        let ideal = t.0 / t.1 as f32;
        let n = n.max(runs.len());
        let fits = |h: f32| {
            let f = self.fill(r, h);
            f.cols.len() <= n && !f.violated && f.tallest <= h + 3.0 * EPS
        };
        if fits(ideal) {
            return ideal;
        }
        let (mut lo, mut hi) = (ideal, (r.total - r.origin).max(ideal));
        while hi - lo > 1.0 / 64.0 && (lo + hi) / 2.0 > lo && (lo + hi) / 2.0 < hi {
            let mid = (lo + hi) / 2.0;
            if fits(mid) {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        self.fill(r, hi).tallest.max(ideal)
    }
}

/// The content between two `column-span: all` boxes.
struct Row {
    from: f32,
    /// What is shown at the top of the first column (above `from` by the
    /// margin of the first box).
    origin: f32,
    end: f32,
    /// `end` with the last margin.
    total: f32,
}

#[derive(Default)]
struct Filled {
    /// (from, origin) of each column.
    cols: Vec<(f32, f32)>,
    tallest: f32,
    violated: bool,
}

impl Filled {
    fn push(&mut self, from: f32, origin: f32, to: f32) {
        self.cols.push((from, origin));
        self.tallest = self.tallest.max(to - origin);
    }
}

/// A column: the strip from `from` up to the next column's, drawn with
/// `origin` at (`x`, `y`) of the container.
struct Col {
    from: f32,
    origin: f32,
    x: f32,
    y: f32,
    h: f32,
}

/// The last column that starts at or above `y`.
fn locate(cols: &[Col], y: f32) -> usize {
    cols.partition_point(|c| c.from <= y + EPS)
        .saturating_sub(1)
}

/// Square off the corners of a fragment that continues above or below.
fn cut_corners(s: &mut Arc<ComputedStyle>, top: bool, bottom: bool) {
    let zero = cs_css::Lp::Px(0.0);
    for (i, cut) in [top, top, bottom, bottom].into_iter().enumerate() {
        if cut && (s.border_radius[i] != zero || s.border_radius_y[i] != zero) {
            let s = Arc::make_mut(s);
            s.border_radius[i] = zero.clone();
            s.border_radius_y[i] = zero.clone();
        }
    }
}

/// The columns, and what `split` leaves for its caller.
struct Splitter {
    cols: Vec<Col>,
    spans: Vec<Fragment>,
    /// Pieces that may still be made.
    pieces: usize,
}

/// Move `f`, whose parent is at (`x`, `y`) in the strip, to its columns.
/// Adds its fragments, in container coordinates, with their columns; the
/// `column-span: all` boxes in it go to `s.spans`.
fn split(
    mut f: Fragment,
    (x, y): (f32, f32),
    flow: bool,
    s: &mut Splitter,
    out: &mut Vec<(usize, Fragment)>,
) {
    if flow && is_span(&f) {
        s.spans.push(f);
        return;
    }
    let (t, b) = (y + f.rect.y, y + f.rect.bottom());
    let mono = monolithic(&f);
    let c0 = locate(&s.cols, if mono { (t + b) / 2.0 } else { t });
    let c1 = if mono {
        c0
    } else {
        locate(&s.cols, b - 2.0 * EPS).clamp(c0, c0 + s.pieces)
    };
    if c0 == c1 && !(flow && same_flow(&f) && has_span(&f)) {
        let c = &s.cols[c0];
        shift(&mut f, x + c.x, y + c.y - c.origin);
        f.lines = Vec::new();
        out.push((c0, f));
        return;
    }
    s.pieces -= c1 - c0;
    let kids = std::mem::take(&mut f.children);
    f.lines = Vec::new();
    let (fx, inner) = (x + f.rect.x, flow && same_flow(&f));
    let mut parts: Vec<Fragment> = (c0..=c1)
        .map(|i| {
            let c = &s.cols[i];
            let mut p = f.clone();
            let (first, last) = (i == c0, i == c1);
            let top = if first { (t - c.origin).max(0.0) } else { 0.0 };
            let bottom = if last { b - c.origin } else { c.h };
            p.rect = Rect::new(fx + c.x, c.y + top, f.rect.w, (bottom - top).max(0.0));
            if !first {
                (p.border[0], p.padding[0], p.caps[0]) = (0.0, 0.0, 0.0);
            }
            if !last {
                (p.border[2], p.padding[2], p.caps[1]) = (0.0, 0.0, 0.0);
            }
            if let Some(pb) = &mut p.paint_border {
                pb[0] *= first as u8 as f32;
                pb[2] *= last as u8 as f32;
            }
            cut_corners(&mut p.style, !first, !last);
            p
        })
        .collect();
    let mut sub = Vec::new();
    for k in kids {
        split(k, (fx, t), inner, s, &mut sub);
    }
    for (c, mut k) in sub {
        let p = &mut parts[c.clamp(c0, c1) - c0];
        shift(&mut k, -p.rect.x, -p.rect.y);
        p.children.push(k);
    }
    out.extend((c0..).zip(parts));
}

fn has_span(f: &Fragment) -> bool {
    f.children
        .iter()
        .any(|c| is_span(c) || (same_flow(c) && has_span(c)))
}

fn rule(b: &LBox, cs: &ColumnStyle, x: f32, y: f32, h: f32) -> Fragment {
    let w = cs.rule_px();
    let mut s = ComputedStyle::anonymous(&b.style);
    s.border_width = [0.0, 0.0, 0.0, w];
    s.border_style[3] = cs.rule_style;
    s.border_color[3] = cs_css::values::CColor::Rgba(b.style.resolve(cs.rule_color));
    let r = Rect::new(x - w / 2.0, y, w, h);
    let mut f = Fragment::new(None, Arc::new(s), FragKind::Box, r);
    f.border[3] = w;
    f
}

/// The columns of a multi-column container: how many fit, how wide they are
/// and the gap between them.
pub(crate) struct Columns {
    n: usize,
    pub w: f32,
    gap: f32,
}

impl Columns {
    /// `None` when `s` is not a multi-column container.
    pub(crate) fn of(s: &ComputedStyle, cw: f32) -> Option<Columns> {
        let cs = s.columns.as_ref().filter(|c| c.is_container())?;
        let gap = s.multicol_gap(cw);
        let (n, w) = cs.used(cw, gap);
        let n = n as usize;
        Some(Columns { n, w, gap })
    }
}

/// Cut `out`, the content of `b` laid out as one column, into columns in a
/// content box `cw` wide. `ch` is its height when definite, `max_h` the most
/// it may be.
#[inline(never)]
pub(crate) fn cut(
    b: &LBox,
    cw: f32,
    Columns { n, w: col_w, gap }: Columns,
    ch: Option<f32>,
    max_h: Option<f32>,
    out: &mut ContentOut,
) {
    let cs = b.style.column_style();
    let total = out.height + out.mb_pending.resolve();
    let strip = Strip::new(&out.children, &out.lines, col_w);

    // the strip as rows of columns and full-width boxes, top to bottom
    let limit = ch.or(max_h);
    let mut cols: Vec<Col> = Vec::new();
    let mut span_y: Vec<f32> = Vec::new();
    let mut rules: Vec<Fragment> = Vec::new();
    let (mut y, mut margin) = (0.0f32, 0.0f32);
    let (mut from, mut origin) = (0.0, 0.0);
    // span margins, in document order like `spans`
    let mut found: Vec<&Fragment> = Vec::new();
    find_spans(&out.children, &mut found);
    for i in 0..=strip.spans.len() {
        let span = strip.spans.get(i);
        let row = match span {
            Some(&(top, _, above)) => {
                let end = strip.gap_to(top).map_or(top, |g| g.0);
                Row {
                    from,
                    origin,
                    end,
                    total: (end + above).min(top),
                }
            }
            None => Row {
                from,
                origin,
                end: strip.end,
                total: total.max(strip.end),
            },
        };
        // is there anything but margins?
        let e = strip.ends.partition_point(|&e| e <= row.from + EPS);
        if strip.ends.get(e).is_some_and(|&e| e <= row.end + EPS) {
            y += margin;
            margin = 0.0;
            let room = limit.map_or(f32::INFINITY, |l| (l - y).max(1.0));
            let h = if !cs.fill_auto {
                strip.balance(&row, n).min(room)
            } else if room.is_finite() && ch.is_some() {
                room
            } else {
                (row.total - row.origin).min(room)
            };
            let made = strip.fill(&row, h).cols;
            if cs.rule_px() > 0.0 {
                for k in 1..made.len() {
                    let x = k as f32 * (col_w + gap) - gap / 2.0;
                    let x = if b.style.rtl { cw - x } else { x };
                    rules.push(rule(b, cs, x, y, h));
                }
            }
            cols.extend(made.into_iter().enumerate().map(|(k, (from, origin))| Col {
                from,
                origin,
                x: if b.style.rtl {
                    cw - col_w - k as f32 * (col_w + gap)
                } else {
                    k as f32 * (col_w + gap)
                },
                y,
                h,
            }));
            y += h;
        }
        if let (Some(&(_, bottom, _)), Some(f)) = (span, found.get(i)) {
            let m = margins(&f.style, cw);
            y += margin.max(m[0].unwrap_or(0.0));
            span_y.push(y);
            y += f.rect.h;
            margin = m[2].unwrap_or(0.0);
            (from, origin) = strip
                .gap_from(bottom)
                .map_or((bottom, bottom), |g| (g.1, g.1 - g.2));
        }
    }
    y += margin;
    if cols.is_empty() {
        // only empty boxes, or none
        cols.push(Col {
            from: 0.0,
            origin: 0.0,
            x: 0.0,
            y: 0.0,
            h: 0.0,
        });
    }

    let mut parts = Vec::new();
    let mut s = Splitter {
        cols,
        spans: Vec::new(),
        pieces: MAX_PIECES,
    };
    for f in std::mem::take(&mut out.children) {
        split(f, (0.0, 0.0), true, &mut s, &mut parts);
    }
    out.children = rules;
    out.children.extend(parts.into_iter().map(|p| p.1));
    for (mut f, y) in s.spans.into_iter().zip(span_y) {
        let left = margins(&f.style, cw)[3].unwrap_or(0.0);
        // `auto` margins were resolved against the full width
        let x = if b_is_auto(&f) {
            (cw - f.rect.w) / 2.0
        } else {
            left
        };
        let (dx, dy) = (x - f.rect.x, y - f.rect.y);
        shift(&mut f, dx, dy);
        out.children.push(f);
    }
    out.lines = Vec::new();
    out.height = y;
    out.mb_pending = Default::default();
    out.last_baseline = out.first_baseline;
    out.inline_baseline = out.first_baseline;
}

fn b_is_auto(f: &Fragment) -> bool {
    let m = &f.style.margin;
    m[1].is_auto() && m[3].is_auto()
}

fn find_spans<'f>(kids: &'f [Fragment], out: &mut Vec<&'f Fragment>) {
    for k in kids {
        if is_span(k) {
            out.push(k);
        } else if same_flow(k) {
            find_spans(&k.children, out);
        }
    }
}

/// The (min-content, max-content) width of a multi-column container whose
/// content has the widths `v`.
pub(crate) fn intrinsic(s: &ComputedStyle, v: (f32, f32)) -> (f32, f32) {
    let cs = s.column_style();
    let n = cs.count.unwrap_or(1) as f32;
    let (mn, mx) = match cs.width {
        Some(w) => (v.0.min(w), v.1.max(w)),
        None => v,
    };
    let gaps = s.multicol_gap(0.0) * (n - 1.0);
    (mn * n + gaps, mx * n + gaps)
}
