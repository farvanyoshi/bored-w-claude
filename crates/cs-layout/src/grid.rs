//! CSS Grid Layout 1: the explicit grid from the templates (auto-fill and
//! auto-fit repetitions, named lines, `grid-template-areas`), line-based
//! placement with spans and named lines, the auto-placement algorithm
//! (row or column flow, sparse or dense), implicit tracks from
//! `grid-auto-rows`/`-columns`, the track sizing algorithm (§12: fixed,
//! percentage, `min-content`, `max-content`, `auto`, `fit-content()`,
//! `minmax()` and `fr` tracks, spanning items, maximizing, flexible
//! tracks, stretching `auto` tracks), and box alignment of items and of the
//! grid (`justify-*`/`align-*` `-items`, `-self`, `-content`).
//!
//! A `subgrid` axis (Grid 2 §9) takes its tracks from the parent grid. Its
//! items are sized as items of the parent: `col_spans` collects them for the
//! columns, and for the rows the subgrid is laid out once to measure them
//! (`Sub::measured`), then again when the parent's rows are known.
//!
//! Not done: baselines shared between a subgrid and its parent, and
//! orthogonal writing modes.

use cs_mem::LeanSort;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use cs_css::grid::{Breadth, GridLine, GridStyle, TrackSize, MAX_TRACKS};
use cs_css::style::{Align, ContainerType, Justify, Overflow};
use cs_css::{ComputedStyle, LpAuto};

use crate::align::{align_box, is_safe, never_stretches, side, space_content, Baselines};
use crate::block::{
    self, finish_item, hsum, layout_box, margins, measure_item, padding, rel_offset, vsum,
    Constraints, ContentOut, Laid, WidthMode,
};
use crate::boxes::{BlockKind, BoxKind, LBox};
use crate::fragment::Rect;
use crate::{intrinsic, AbsAmong, Ctx};

/// Lines are clamped to `[LO, HI]` (0 is the first explicit line), which
/// bounds the implicit grid and the occupancy map.
const LO: i32 = -1000;
const HI: i32 = MAX_TRACKS as i32 + 1000;

/// Subgrids nested deeper than this get their own tracks, like a grid that
/// is not in a grid.
const MAX_SUBGRID_DEPTH: u32 = 16;

/// A track's start and size, per track.
type Places = Rc<Vec<(f32, f32)>>;

/// Where the shared baselines of the rows are: down from the start of row
/// `r` for `(r, false)`, up from the end of the row before it for `(r, true)`.
type Shared = HashMap<(usize, bool), f32>;

/// What a subgrid takes from its parent in one axis.
#[derive(Clone)]
struct SubAxis {
    /// The names of the parent's lines, from the subgrid's first to its last.
    names: Rc<Vec<Vec<String>>>,
    /// Its tracks in its content box, once the parent has sized them.
    tracks: Option<Places>,
    /// The parent's shared baselines in them.
    shared: Rc<Shared>,
}

/// What a subgrid shares with its parent (`Ctx::subgrids`).
#[derive(Clone, Default)]
pub(crate) struct Sub {
    rows: Option<SubAxis>,
    cols: Option<SubAxis>,
    /// What its items ask of its rows, while the parent's are not sized.
    measured: Vec<Span>,
    depth: u32,
}

/// Which axes (rows, columns) of `b` ask to be subgrids.
fn subgrid_axes(b: &LBox) -> (bool, bool) {
    let g = b.style.grid_style();
    let sub = |t: &Option<std::sync::Arc<cs_css::grid::TrackList>>| {
        t.as_ref().is_some_and(|t| t.subgrid.is_some())
    };
    if matches!(b.kind, BoxKind::Block(BlockKind::Grid))
        && b.style.container_type == ContainerType::Normal
    {
        (sub(&g.template_rows), sub(&g.template_columns))
    } else {
        (false, false)
    }
}

/// Margin, border and padding of a subgrid on the (start, end) side.
fn edges(s: &ComputedStyle, cw: f32, rows: bool) -> (f32, f32) {
    let (m, p, b) = (margins(s, cw), padding(s, cw), s.border_width);
    let side = |i: usize| m[i].unwrap_or(0.0) + p[i] + b[i];
    if rows {
        (side(0), side(2))
    } else {
        (side(3), side(1))
    }
}

/// The gap of a subgrid; `None` is `normal`, the parent's gap.
fn sub_gap(s: &ComputedStyle, rows: bool) -> Option<f32> {
    let (gap, normal) = if rows {
        (&s.row_gap, s.row_gap_normal)
    } else {
        (&s.column_gap, s.column_gap_normal)
    };
    (!normal).then(|| gap.fixed().unwrap_or(0.0).max(0.0))
}

/// Add what the items `inner` of a subgrid over the tracks `[s, e)` ask of
/// the parent's tracks: at the subgrid's edges its margin, border and
/// padding count, elsewhere half the difference between the gaps.
fn lift(
    inner: &[Span],
    (s, e): (usize, usize),
    (start, end): (f32, f32),
    d: f32,
    out: &mut Vec<Span>,
) {
    let n = e - s;
    let grow = |c: Contrib, by: f32| Contrib {
        minimum: (c.minimum + by).max(0.0),
        min_content: (c.min_content + by).max(0.0),
        max_content: (c.max_content + by).max(0.0),
    };
    let side = |i: &Span| (if i.s == 0 { start } else { d }) + if i.e == n { end } else { d };
    out.extend(inner.iter().map(|i| Span {
        s: s + i.s,
        e: s + i.e,
        c: grow(i.c, side(i)),
        base: i.base.map(|(last, v)| match last {
            false => (last, v + if i.s == 0 { start } else { d }),
            true => (last, v + if i.e == n { end } else { d }),
        }),
    }));
    // the edges need room without items too
    let none = Contrib::default();
    for (at, by) in [
        (0, if n == 1 { start + end } else { start }),
        (n - 1, if n == 1 { 0.0 } else { end }),
    ] {
        if by > 0.0 {
            out.push(Span {
                s: s + at,
                e: s + at + 1,
                c: grow(none, by),
                base: None,
            });
        }
    }
}

/// The parent's tracks `[s, e)` in the content box of a subgrid over them.
fn sub_tracks(
    tracks: &[Track],
    pos: &[f32],
    (s, e): (usize, usize),
    (start, end): (f32, f32),
    gap: Option<f32>,
) -> Places {
    // half of what the subgrid's gutter before track `i` has over the parent's
    let d = |i: usize| match gap {
        Some(g) => (g - (pos[i] - pos[i - 1] - tracks[i - 1].base)) / 2.0,
        None => 0.0,
    };
    let origin = pos[s] + start;
    Rc::new(
        (s..e)
            .map(|i| {
                let a = pos[i] + if i == s { start } else { d(i) };
                let b = pos[i] + tracks[i].base - if i + 1 == e { end } else { d(i + 1) };
                (a - origin, (b - a).max(0.0))
            })
            .collect(),
    )
}

/// The parent's shared baselines in its rows `[s, e)`, for a subgrid that has
/// `places` in them; `origin`: where its content box starts.
fn sub_shared(
    shared: &Shared,
    (tracks, pos): (&[Track], &[f32]),
    (s, e): (usize, usize),
    origin: f32,
    places: &Places,
) -> Shared {
    let of = |(&(r, last), &v): (&(usize, bool), &f32)| {
        let i = if last { r.checked_sub(1)? } else { r };
        let &(at, size) = places.get(i.checked_sub(s)?).filter(|_| i < e)?;
        let v = match last {
            false => v - (origin + at - pos[i]),
            true => v - (pos[i] + tracks[i].base - origin - at - size),
        };
        Some(((r - s, last), v))
    };
    shared.iter().filter_map(of).collect()
}

/// Tell `b` where its tracks are.
fn set_sub_tracks(ctx: &Ctx, b: &LBox, rows: bool, places: Places, shared: Shared) {
    if let Some(sub) = ctx.subgrids.borrow_mut().get_mut(&(b as *const LBox)) {
        let ax = if rows { &mut sub.rows } else { &mut sub.cols };
        if let Some(ax) = ax {
            ax.tracks = Some(places);
            ax.shared = Rc::new(shared);
        }
    }
}

/// What the parent decided for a grid's columns: part of what its size
/// depends on (`measure_item`).
fn stamp(places: &Places) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for (a, b) in places.iter() {
        (a.to_bits(), b.to_bits()).hash(&mut h);
    }
    h.finish()
}

/// The grid area that an absolutely positioned child of a grid has as its
/// containing block (Grid 1, section 9): where it starts and ends across and
/// down in the grid's content box, `None` at the grid's padding edge.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Area([[Option<f32>; 2]; 2]);

impl Area {
    /// Make `cb`, the padding box of the grid, the area, and `stat`, its
    /// content box, the room of the static position.
    pub(crate) fn apply(&self, cb: &mut Rect, stat: &mut Rect) {
        let cut = |[start, end]: [Option<f32>; 2], cb: (f32, f32), stat: (f32, f32)| {
            let s = start.map_or(cb.0, |v| stat.0 + v);
            let e = end.map_or(cb.0 + cb.1, |v| stat.0 + v);
            let area = (s, (e - s).max(0.0));
            let auto = start.is_none() && end.is_none();
            (area, if auto { stat } else { area })
        };
        let [across, down] = self.0;
        let (c, s) = cut(across, (cb.x, cb.w), (stat.x, stat.w));
        ((cb.x, cb.w), (stat.x, stat.w)) = (c, s);
        let (c, s) = cut(down, (cb.y, cb.h), (stat.y, stat.h));
        ((cb.y, cb.h), (stat.y, stat.h)) = (c, s);
    }
}

/// The names of each line that has any.
type Names = HashMap<i32, Vec<String>>;

/// One axis of the explicit grid.
struct Axis {
    /// Sizes of the explicit tracks (template, then tracks only the areas
    /// define, which take the auto sizes).
    explicit: Vec<TrackSize>,
    /// `grid-auto-rows`/`-columns` (never empty).
    auto: Vec<TrackSize>,
    /// Line name → line indices (sorted, 0 = first explicit line).
    names: HashMap<String, Vec<i32>>,
    /// `repeat(auto-fit, …)` tracks: (first index, number of tracks).
    fit: Option<(usize, usize)>,
}

impl Axis {
    fn count(&self) -> i32 {
        self.explicit.len() as i32
    }

    /// The names of each line.
    fn by_line(&self) -> Names {
        let mut out = Names::new();
        for (name, lines) in &self.names {
            for &l in lines {
                out.entry(l).or_default().push(name.clone());
            }
        }
        out
    }

    /// The lines `s..=e` for a subgrid. `by_line` keeps the names per line
    /// between calls; `flip`: the subgrid runs the other way.
    fn part(&self, by_line: &mut Option<Names>, (s, e): (i32, i32), flip: bool) -> SubAxis {
        let at = by_line.get_or_insert_with(|| self.by_line());
        let at = |i: i32| at.get(&(if flip { s + e - i } else { i }));
        let names = (s..=e).map(|i| at(i).cloned().unwrap_or_default());
        SubAxis {
            names: Rc::new(names.collect()),
            tracks: None,
            shared: Rc::default(),
        }
    }

    /// The sizing function of track `i` (negative: before the explicit grid).
    fn track(&self, i: i32) -> &TrackSize {
        let n = self.count();
        let a = self.auto.len() as i32;
        if (0..n).contains(&i) {
            &self.explicit[i as usize]
        } else if i >= n {
            &self.auto[((i - n) % a) as usize]
        } else {
            &self.auto[(a - 1 - ((-i - 1) % a)) as usize]
        }
    }
}

/// How many times `repeat(auto-fill | auto-fit)` repeats (§7.2.3.2).
fn repeat_count(list: &cs_css::grid::TrackList, avail: Option<f32>, gap: f32) -> usize {
    let Some(a) = &list.auto else { return 0 };
    let Some(avail) = avail else { return 1 };
    let size = |t: &TrackSize| {
        let f = |b: &Breadth| match b {
            Breadth::Lp(l) => Some(l.resolve(avail)),
            _ => None,
        };
        match (f(&t.min), f(&t.max)) {
            (Some(mn), Some(mx)) => mx.max(mn),
            (_, Some(mx)) => mx,
            (Some(mn), _) => mn,
            _ => 0.0,
        }
    };
    let fixed: f32 = list.tracks.iter().map(size).sum();
    let nf = list.tracks.len() as f32;
    let rep: f32 = a.tracks.iter().map(size).sum();
    let t = a.tracks.len() as f32;
    // fixed + n * rep + gap * (nf + n * t - 1) <= avail
    let per = rep + gap * t;
    if per <= 0.0 || !per.is_finite() {
        return 1;
    }
    let room = avail - fixed - gap * (nf - 1.0);
    let n = (room / per).floor();
    if !n.is_finite() || n < 1.0 {
        1
    } else {
        (n as usize).min(MAX_TRACKS / a.tracks.len().max(1))
    }
}

/// Build one axis. `areas` gives the number of tracks and the line names
/// `grid-template-areas` defines in this axis, `sub` the lines of the parent
/// grid when this axis is a subgrid.
fn axis(
    list: Option<&cs_css::grid::TrackList>,
    auto: Option<&Vec<TrackSize>>,
    areas: Option<(usize, Vec<(&String, usize, usize)>)>,
    avail: Option<f32>,
    gap: f32,
    sub: Option<&SubAxis>,
) -> Axis {
    let mut explicit = Vec::new();
    let mut names: HashMap<String, Vec<i32>> = HashMap::new();
    let mut fit = None;
    if let Some(sub) = sub {
        let lines = sub.names.len();
        explicit = vec![TrackSize::auto(); lines - 1];
        let own = list.and_then(|l| l.subgrid.as_ref());
        let own = own.map(|l| l.expand(lines)).unwrap_or_default();
        for (i, ns) in own.iter().enumerate().chain(sub.names.iter().enumerate()) {
            for s in ns {
                names.entry(s.clone()).or_default().push(i as i32);
            }
        }
    } else if let Some(l) = list {
        let n = repeat_count(l, avail, gap);
        let (tracks, nm) = l.expand(n);
        if let Some(a) = &l.auto {
            if a.fit {
                fit = Some((a.at, tracks.len() - l.tracks.len()));
            }
        }
        explicit = tracks;
        for (i, ns) in nm.into_iter().enumerate() {
            for s in ns {
                names.entry(s).or_default().push(i as i32);
            }
        }
    }
    let auto: Vec<TrackSize> = match auto {
        Some(v) if !v.is_empty() => v.clone(),
        _ => vec![TrackSize::auto()],
    };
    if let Some((count, lines)) = areas {
        let tmpl = explicit.len();
        let count = if sub.is_some() { tmpl } else { count };
        for i in tmpl..count {
            explicit.push(auto[(i - tmpl) % auto.len()].clone());
        }
        for (name, s, e) in lines {
            names
                .entry(format!("{name}-start"))
                .or_default()
                .push(if sub.is_some() { s.min(count) } else { s } as i32);
            names
                .entry(format!("{name}-end"))
                .or_default()
                .push(if sub.is_some() { e.min(count) } else { e } as i32);
        }
    }
    for v in names.values_mut() {
        v.sort_unstable();
        v.dedup();
    }
    Axis {
        explicit,
        auto,
        names,
        fit,
    }
}

/// A placement in one axis before auto-placement.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Pos {
    /// Lines [start, end).
    Def(i32, i32),
    /// Auto position spanning this many tracks.
    Auto(i32),
}

impl Pos {
    /// Kept inside the first `n` tracks.
    fn within(self, n: i32) -> Pos {
        match self {
            Pos::Def(s, e) => {
                let s = s.clamp(0, n - 1);
                Pos::Def(s, e.clamp(s + 1, n))
            }
            Pos::Auto(k) => Pos::Auto(k.min(n)),
        }
    }
}

/// The `n`th line named `name` (1-based; negative counts from the end).
/// When there are not enough, implicit lines are assumed to have the name.
fn named_line(ax: &Axis, n: i32, name: &str) -> i32 {
    let lines = ax.names.get(name).map(Vec::as_slice).unwrap_or(&[]);
    let len = lines.len() as i32;
    if n > 0 {
        if len >= n {
            lines[(n - 1) as usize]
        } else {
            ax.count() + (n - len)
        }
    } else if len >= -n {
        lines[(len + n) as usize]
    } else {
        -(-n - len)
    }
}

/// A definite line for one side, or `None` for auto / span.
fn definite(l: &GridLine, ax: &Axis, start: bool) -> Option<i32> {
    match l {
        GridLine::Auto | GridLine::Span { .. } => None,
        GridLine::Line { n, name: None } => Some(if *n > 0 { n - 1 } else { ax.count() + 1 + n }),
        GridLine::Line { n, name: Some(s) } => Some(named_line(ax, *n, s)),
        GridLine::Name(s) => {
            let side = format!("{s}-{}", if start { "start" } else { "end" });
            Some(match ax.names.get(&side).and_then(|v| v.first()) {
                Some(&l) => l,
                None => named_line(ax, 1, s),
            })
        }
    }
}

/// The line `span` lines away from `from` (searching forwards or
/// backwards), counting only lines with `name` if given.
fn span_from(ax: &Axis, from: i32, n: u32, name: &Option<String>, forward: bool) -> i32 {
    let n = n.max(1) as i32;
    let Some(name) = name else {
        return if forward { from + n } else { from - n };
    };
    let lines = ax.names.get(name).map(Vec::as_slice).unwrap_or(&[]);
    if forward {
        let after: Vec<i32> = lines.iter().copied().filter(|&l| l > from).collect();
        match after.get((n - 1) as usize) {
            Some(&l) => l,
            None => from.max(ax.count()) + (n - after.len() as i32),
        }
    } else {
        let before: Vec<i32> = lines.iter().rev().copied().filter(|&l| l < from).collect();
        match before.get((n - 1) as usize) {
            Some(&l) => l,
            None => from.min(0) - (n - before.len() as i32),
        }
    }
}

/// Resolve the placement of an item in one axis (§8.3).
fn resolve(start: &GridLine, end: &GridLine, ax: &Axis) -> Pos {
    let ds = definite(start, ax, true);
    let de = definite(end, ax, false);
    let clamp = |v: i32| v.clamp(LO, HI);
    let (s, e) = match (ds, de) {
        (Some(s), Some(e)) => {
            let (s, e) = (s.min(e), s.max(e));
            (s, if e == s { s + 1 } else { e })
        }
        (Some(s), None) => match end {
            GridLine::Span { n, name } => (s, span_from(ax, s, *n, name, true)),
            _ => (s, s + 1),
        },
        (None, Some(e)) => match start {
            GridLine::Span { n, name } => (span_from(ax, e, *n, name, false), e),
            _ => (e - 1, e),
        },
        (None, None) => {
            // a span on the start side counts; a named span is one track
            let n = match (start, end) {
                (GridLine::Span { n, name: None }, _) => *n,
                (GridLine::Span { .. }, _) => 1,
                (_, GridLine::Span { n, name: None }) => *n,
                _ => 1,
            };
            return Pos::Auto(n.max(1) as i32);
        }
    };
    let s = clamp(s);
    Pos::Def(s, clamp(e).max(s + 1).min(HI + 1))
}

/// The lines of an absolutely positioned child, counted from the first of
/// `n` tracks, whose first line is `lo`; `None` for the grid's own edge.
/// `sub`: the axis is a subgrid.
fn abs_lines(
    start: &GridLine,
    end: &GridLine,
    ax: &Axis,
    (lo, n, sub): (i32, usize, bool),
) -> [Option<usize>; 2] {
    let auto = |l: &GridLine| matches!(l, GridLine::Auto);
    let Pos::Def(s, e) = resolve(start, end, ax) else {
        return [None, None];
    };
    let at = |l: i32| match usize::try_from(l - lo).ok() {
        Some(l) if l <= n => Some(l),
        // a subgrid has no lines past its own
        l if sub => Some(l.map_or(0, |_| n)),
        _ => None,
    };
    [at(s).filter(|_| !auto(start)), at(e).filter(|_| !auto(end))]
}

/// Cells taken so far: per major line, a bit set over minor lines.
struct Occ {
    rows: HashMap<i32, Vec<u64>>,
}

impl Occ {
    fn bit(m: i32) -> usize {
        (m - LO) as usize
    }
    fn free(&self, mj: (i32, i32), mn: (i32, i32)) -> bool {
        for r in mj.0..mj.1 {
            let Some(row) = self.rows.get(&r) else {
                continue;
            };
            for m in mn.0..mn.1 {
                let b = Self::bit(m);
                if row.get(b / 64).is_some_and(|w| w & (1 << (b % 64)) != 0) {
                    return false;
                }
            }
        }
        true
    }
    fn mark(&mut self, mj: (i32, i32), mn: (i32, i32)) {
        for r in mj.0..mj.1 {
            let row = self.rows.entry(r).or_default();
            for m in mn.0..mn.1 {
                let b = Self::bit(m);
                if row.len() <= b / 64 {
                    row.resize(b / 64 + 1, 0);
                }
                row[b / 64] |= 1 << (b % 64);
            }
        }
    }
}

/// Grid item placement (§8.5). `pos` holds each item's (major, minor)
/// placement, where the major axis is rows for `grid-auto-flow: row`.
/// Returns the lines (major start, major end, minor start, minor end).
fn place(pos: &[(Pos, Pos)], minor_explicit: i32, dense: bool) -> Vec<(i32, i32, i32, i32)> {
    let mut out: Vec<Option<(i32, i32, i32, i32)>> = vec![None; pos.len()];
    let mut occ = Occ {
        rows: HashMap::new(),
    };
    // 1. items with definite positions in both axes
    for (i, p) in pos.iter().enumerate() {
        if let (Pos::Def(a, b), Pos::Def(c, d)) = *p {
            occ.mark((a, b), (c, d));
            out[i] = Some((a, b, c, d));
        }
    }
    // 2. items locked to a major line
    let mut cursors: HashMap<i32, i32> = HashMap::new();
    for (i, p) in pos.iter().enumerate() {
        if let (Pos::Def(a, b), Pos::Auto(span)) = *p {
            let start = if dense {
                0
            } else {
                cursors.get(&a).copied().unwrap_or(0)
            };
            let mut m = start;
            while m + span <= HI + 1 && !occ.free((a, b), (m, m + span)) {
                m += 1;
            }
            let m = m.min(HI + 1 - span);
            occ.mark((a, b), (m, m + span));
            cursors.insert(a, m + span);
            out[i] = Some((a, b, m, m + span));
        }
    }
    // 3. the minor extent of the implicit grid
    let mut m_min = 0;
    let mut m_max = minor_explicit;
    let mut big_span = 0;
    let mut mj_min = 0;
    for (i, p) in pos.iter().enumerate() {
        if let Some((a, _, c, d)) = out[i] {
            m_min = m_min.min(c);
            m_max = m_max.max(d);
            mj_min = mj_min.min(a);
        } else {
            match p.1 {
                Pos::Def(c, d) => {
                    m_min = m_min.min(c);
                    m_max = m_max.max(d);
                }
                Pos::Auto(s) => big_span = big_span.max(s),
            }
        }
    }
    m_max = m_max.max(m_min + big_span);
    // 4. everything else, with the auto-placement cursor
    let (mut cr, mut cc) = (mj_min, m_min);
    for (i, p) in pos.iter().enumerate() {
        if out[i].is_some() {
            continue;
        }
        let span_mj = match p.0 {
            Pos::Auto(s) => s,
            Pos::Def(..) => unreachable!("placed in steps 1 and 2"),
        };
        match p.1 {
            Pos::Def(c, d) => {
                if dense {
                    cr = mj_min;
                } else if c < cc {
                    cr += 1;
                }
                cc = c;
                while cr + span_mj <= HI + 1 && !occ.free((cr, cr + span_mj), (c, d)) {
                    cr += 1;
                }
                cr = cr.min(HI + 1 - span_mj);
                occ.mark((cr, cr + span_mj), (c, d));
                out[i] = Some((cr, cr + span_mj, c, d));
            }
            Pos::Auto(span_m) => {
                if dense {
                    cr = mj_min;
                    cc = m_min;
                }
                loop {
                    if cr + span_mj > HI + 1 {
                        // the grid is as large as it may get: overlap
                        cr = HI + 1 - span_mj;
                        cc = m_min;
                        break;
                    }
                    if cc + span_m > m_max {
                        cr += 1;
                        cc = m_min;
                        continue;
                    }
                    if occ.free((cr, cr + span_mj), (cc, cc + span_m)) {
                        break;
                    }
                    cc += 1;
                }
                occ.mark((cr, cr + span_mj), (cc, cc + span_m));
                out[i] = Some((cr, cr + span_mj, cc, cc + span_m));
            }
        }
    }
    out.into_iter().map(|o| o.unwrap_or((0, 1, 0, 1))).collect()
}

/// A track during sizing.
#[derive(Clone, Debug)]
struct Track {
    min: Breadth,
    max: Breadth,
    base: f32,
    /// `f32::INFINITY` while infinite.
    limit: f32,
    /// An empty `auto-fit` track: size 0, its gutters collapse.
    collapsed: bool,
}

impl Track {
    fn flex(&self) -> Option<f32> {
        match self.max {
            Breadth::Fr(f) => Some(f),
            _ => None,
        }
    }
    fn intrinsic_min(&self) -> bool {
        matches!(
            self.min,
            Breadth::Auto | Breadth::MinContent | Breadth::MaxContent
        )
    }
    fn intrinsic_max(&self) -> bool {
        matches!(
            self.max,
            Breadth::Auto | Breadth::MinContent | Breadth::MaxContent | Breadth::FitContent(_)
        )
    }
    fn limit_or_base(&self) -> f32 {
        if self.limit.is_finite() {
            self.limit
        } else {
            self.base
        }
    }
}

/// An item's contributions in one axis (margin box).
#[derive(Clone, Copy, Debug, Default)]
struct Contrib {
    /// The minimum contribution (for `auto` minimums).
    minimum: f32,
    min_content: f32,
    max_content: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Sizing the grid under a min-content constraint.
    MinContent,
    /// Sizing the grid under a max-content constraint.
    MaxContent,
    /// Laying out, with the given (or an indefinite) available space.
    Layout,
}

/// Turn the sizing functions of the tracks in `[lo, hi)` into tracks;
/// percentages resolve against `basis` or behave as `auto`.
fn make_tracks(ax: &Axis, lo: i32, hi: i32, basis: Option<f32>) -> Vec<Track> {
    let res = |b: &Breadth| -> Breadth {
        match b {
            Breadth::Lp(l) if l.is_pct() => match basis {
                Some(v) => Breadth::Lp(cs_css::Lp::Px(l.resolve(v))),
                None => Breadth::Auto,
            },
            Breadth::FitContent(l) if l.is_pct() => match basis {
                Some(v) => Breadth::FitContent(cs_css::Lp::Px(l.resolve(v))),
                None => Breadth::MaxContent,
            },
            b => b.clone(),
        }
    };
    (lo..hi)
        .map(|i| {
            let t = ax.track(i);
            let mut min = res(&t.min);
            let max = res(&t.max);
            // a flexible minimum is invalid; an `fr` minimum is auto
            if matches!(min, Breadth::Fr(_)) {
                min = Breadth::Auto;
            }
            Track {
                min,
                max,
                base: 0.0,
                limit: 0.0,
                collapsed: false,
            }
        })
        .collect()
}

fn px(b: &Breadth) -> Option<f32> {
    match b {
        Breadth::Lp(l) => Some(l.resolve(0.0)),
        _ => None,
    }
}

/// Distribute `space` over the tracks `aff` (indices), equally, never past
/// `cap(track)` in the first round; whatever is left goes to `beyond`.
fn distribute(
    space: f32,
    aff: &[usize],
    beyond: &[usize],
    room: &dyn Fn(usize) -> f32,
    weights: Option<&dyn Fn(usize) -> f32>,
) -> HashMap<usize, f32> {
    let mut inc: HashMap<usize, f32> = aff.iter().map(|&t| (t, 0.0)).collect();
    let mut space = space;
    let mut open: Vec<usize> = aff.to_vec();
    let w = |t: usize| weights.map_or(1.0, |f| f(t));
    for _ in 0..aff.len() + 1 {
        if space <= 1e-4 || open.is_empty() {
            break;
        }
        let total: f32 = open.iter().map(|&t| w(t)).sum();
        if total <= 0.0 {
            break;
        }
        let mut froze = false;
        let mut next = Vec::with_capacity(open.len());
        let mut used = 0.0;
        for &t in &open {
            let share = space * w(t) / total;
            let r = room(t) - inc[&t];
            if r <= share {
                *inc.get_mut(&t).unwrap() += r.max(0.0);
                used += r.max(0.0);
                froze = true;
            } else {
                next.push(t);
            }
        }
        if !froze {
            for &t in &open {
                *inc.get_mut(&t).unwrap() += space * w(t) / total;
            }
            space = 0.0;
            break;
        }
        space -= used;
        open = next;
    }
    if space > 1e-4 && !beyond.is_empty() {
        let total: f32 = beyond.iter().map(|&t| w(t)).sum();
        for &t in beyond {
            let share = if total > 0.0 {
                space * w(t) / total
            } else {
                space / beyond.len() as f32
            };
            *inc.entry(t).or_insert(0.0) += share;
        }
    }
    inc
}

/// An item as the sizing algorithm sees it: tracks `[s, e)` and its
/// contributions.
#[derive(Clone, Copy)]
struct Span {
    s: usize,
    e: usize,
    c: Contrib,
    /// Its baseline, if it shares one with other items: the first, down from
    /// its start, or the last (`true`), up from its end.
    base: Option<(bool, f32)>,
}

impl Span {
    fn new((s, e): (usize, usize), c: Contrib) -> Span {
        Span {
            s,
            e,
            c,
            base: None,
        }
    }

    /// The items it shares a baseline with.
    fn group(&self, last: bool) -> (usize, bool) {
        (if last { self.e } else { self.s }, last)
    }
}

/// Move the items that share a baseline onto it, which takes room.
fn share_baselines(spans: &mut [Span]) -> Shared {
    let mut shared = Shared::new();
    for i in spans.iter() {
        if let Some((last, v)) = i.base {
            let far = shared.entry(i.group(last)).or_insert(v);
            *far = far.max(v);
        }
    }
    for i in spans.iter_mut() {
        if let Some((last, v)) = i.base {
            let by = shared[&i.group(last)] - v;
            i.c.minimum += by;
            i.c.min_content += by;
            i.c.max_content += by;
        }
    }
    shared
}

/// The track sizing algorithm (§12.3–12.7) for one axis. `avail` is the
/// definite space for the tracks and gutters, if any; `stretch` says
/// whether `auto` tracks stretch (content distribution normal/stretch).
fn size_tracks(
    tracks: &mut [Track],
    items: &[Span],
    avail: Option<f32>,
    gap: f32,
    mode: Mode,
    stretch: bool,
) {
    // gutters between the tracks [s, e) that are not collapsed
    let gaps_in = |tracks: &[Track], s: usize, e: usize| -> f32 {
        let n = tracks[s..e].iter().filter(|t| !t.collapsed).count();
        gap * n.saturating_sub(1) as f32
    };
    // 1. initialize
    for t in tracks.iter_mut() {
        if t.collapsed {
            t.min = Breadth::Lp(cs_css::Lp::Px(0.0));
            t.max = Breadth::Lp(cs_css::Lp::Px(0.0));
        }
        t.base = px(&t.min).unwrap_or(0.0);
        t.limit = px(&t.max).unwrap_or(f32::INFINITY);
        if t.limit < t.base {
            t.limit = t.base;
        }
    }
    let spans_flex =
        |tracks: &[Track], it: &Span| tracks[it.s..it.e].iter().any(|t| t.flex().is_some());
    let minimum = |c: &Contrib| match mode {
        Mode::MinContent => c.min_content,
        Mode::MaxContent => c.max_content,
        Mode::Layout => c.minimum,
    };
    // 2. span-1 items not in flexible tracks
    for it in items {
        if it.e - it.s != 1 || spans_flex(tracks, it) {
            continue;
        }
        let t = &mut tracks[it.s];
        if t.collapsed {
            continue;
        }
        let c = it.c;
        match t.min {
            Breadth::MinContent => t.base = t.base.max(c.min_content),
            Breadth::MaxContent => t.base = t.base.max(c.max_content),
            Breadth::Auto => {
                // limited by a fixed maximum
                let mut v = minimum(&c);
                if let Some(mx) = px(&t.max) {
                    if mode != Mode::Layout {
                        v = v.min(mx.max(t.base));
                    }
                }
                t.base = t.base.max(v);
            }
            _ => {}
        }
        let lim = match &t.max {
            Breadth::MinContent => Some(c.min_content),
            Breadth::MaxContent | Breadth::Auto => Some(c.max_content),
            Breadth::FitContent(l) => Some(c.max_content.min(l.resolve(0.0))),
            _ => None,
        };
        if let Some(v) = lim {
            t.limit = if t.limit.is_finite() {
                t.limit.max(v)
            } else {
                v
            };
        }
        if t.limit < t.base {
            t.limit = t.base;
        }
    }
    // 3. spanning items not crossing flexible tracks, by span size; then
    // 4. all items crossing flexible tracks, growing only those tracks
    let mut multi: Vec<&Span> = items
        .iter()
        .filter(|it| it.e - it.s > 1 && !spans_flex(tracks, it))
        .collect();
    multi.lean_sort_by_key(|it| it.e - it.s);
    let mut groups: Vec<(Vec<&Span>, bool)> = Vec::new();
    for it in multi {
        match groups.last_mut() {
            Some((g, false)) if g[0].e - g[0].s == it.e - it.s => g.push(it),
            _ => groups.push((vec![it], false)),
        }
    }
    let flexy: Vec<&Span> = items.iter().filter(|it| spans_flex(tracks, it)).collect();
    if !flexy.is_empty() {
        groups.push((flexy, true));
    }
    for (group, flex) in groups {
        // (which tracks, which contribution, grow the base or the limit)
        type Sel = fn(&Track) -> bool;
        let phases: [(Sel, u8, bool); 5] = [
            (|t| t.intrinsic_min(), 0, true),
            (
                |t| matches!(t.min, Breadth::MinContent | Breadth::MaxContent),
                1,
                true,
            ),
            (|t| matches!(t.min, Breadth::MaxContent), 2, true),
            (|t| t.intrinsic_max(), 1, false),
            (
                |t| {
                    matches!(
                        t.max,
                        Breadth::MaxContent | Breadth::Auto | Breadth::FitContent(_)
                    )
                },
                2,
                false,
            ),
        ];
        for (pi, (sel, which, base)) in phases.into_iter().enumerate() {
            if flex && !base {
                break;
            }
            let mut planned: HashMap<usize, f32> = HashMap::new();
            for it in &group {
                let aff: Vec<usize> = (it.s..it.e)
                    .filter(|&i| {
                        let t = &tracks[i];
                        !t.collapsed
                            && (sel(t)
                                || (pi == 2 && mode == Mode::MaxContent && t.min == Breadth::Auto))
                            && (!flex || t.flex().is_some())
                    })
                    .collect();
                if aff.is_empty() {
                    continue;
                }
                let contrib = match which {
                    0 => minimum(&it.c),
                    1 => it.c.min_content,
                    _ => it.c.max_content,
                };
                let have: f32 = tracks[it.s..it.e]
                    .iter()
                    .map(|t| if base { t.base } else { t.limit_or_base() })
                    .sum::<f32>()
                    + gaps_in(tracks, it.s, it.e);
                let space = contrib - have;
                if space <= 0.0 {
                    continue;
                }
                let tr: &[Track] = tracks;
                let room = |i: usize| -> f32 {
                    let t = &tr[i];
                    if base {
                        if t.limit.is_finite() {
                            t.limit - t.base
                        } else {
                            f32::INFINITY
                        }
                    } else {
                        match &t.max {
                            Breadth::FitContent(l) => (l.resolve(0.0) - t.limit_or_base()).max(0.0),
                            _ => f32::INFINITY,
                        }
                    }
                };
                let beyond: Vec<usize> = if base {
                    let v: Vec<usize> = aff
                        .iter()
                        .copied()
                        .filter(|&i| tr[i].intrinsic_max())
                        .collect();
                    if v.is_empty() {
                        aff.clone()
                    } else {
                        v
                    }
                } else {
                    aff.iter()
                        .copied()
                        .filter(|&i| !matches!(tr[i].max, Breadth::FitContent(_)))
                        .collect()
                };
                let fw = |i: usize| tr[i].flex().unwrap_or(0.0);
                let flex_sum: f32 = aff.iter().map(|&i| fw(i)).sum();
                let weights: Option<&dyn Fn(usize) -> f32> = if flex && flex_sum > 0.0 {
                    Some(&fw)
                } else {
                    None
                };
                let inc = distribute(space, &aff, &beyond, &room, weights);
                for (t, v) in inc {
                    let p = planned.entry(t).or_insert(0.0);
                    *p = p.max(v);
                }
            }
            for (i, v) in planned {
                let t = &mut tracks[i];
                if base {
                    t.base += v;
                } else if t.limit.is_finite() {
                    t.limit += v;
                } else {
                    t.limit = t.base + v;
                }
            }
            for t in tracks.iter_mut() {
                if t.limit < t.base {
                    t.limit = t.base;
                }
            }
        }
    }
    for t in tracks.iter_mut() {
        if !t.limit.is_finite() {
            t.limit = t.base;
        }
    }
    let total_gaps = gaps_in(tracks, 0, tracks.len());
    let used = |tracks: &[Track]| tracks.iter().map(|t| t.base).sum::<f32>() + total_gaps;
    // 5. maximize tracks
    let free_space = avail.map(|a| a - used(tracks));
    match (mode, free_space) {
        (Mode::MinContent, _) => {}
        (Mode::MaxContent, _) | (Mode::Layout, None) => {
            for t in tracks.iter_mut() {
                t.base = t.limit;
            }
        }
        (Mode::Layout, Some(free)) if free > 0.0 => {
            let all: Vec<usize> = (0..tracks.len())
                .filter(|&i| !tracks[i].collapsed)
                .collect();
            let tr: &[Track] = tracks;
            let inc = distribute(free, &all, &[], &|i| tr[i].limit - tr[i].base, None);
            for (i, v) in inc {
                tracks[i].base += v;
            }
        }
        _ => {}
    }
    // 6. expand flexible tracks
    if mode != Mode::MinContent && tracks.iter().any(|t| t.flex().is_some()) {
        let fr = match (mode, avail) {
            (Mode::Layout, Some(a)) => find_fr(
                tracks,
                &(0..tracks.len()).collect::<Vec<_>>(),
                a - total_gaps,
            ),
            _ => {
                let mut fr = 0.0f32;
                for t in tracks.iter() {
                    if let Some(f) = t.flex() {
                        fr = fr.max(if f > 1.0 { t.base / f } else { t.base });
                    }
                }
                for it in items {
                    if spans_flex(tracks, it) {
                        let idx: Vec<usize> = (it.s..it.e).collect();
                        let space = it.c.max_content - gaps_in(tracks, it.s, it.e);
                        fr = fr.max(find_fr(tracks, &idx, space));
                    }
                }
                fr
            }
        };
        for t in tracks.iter_mut() {
            if let Some(f) = t.flex() {
                if !t.collapsed {
                    t.base = t.base.max(fr * f);
                }
            }
        }
    }
    // 7. stretch auto tracks
    if mode == Mode::Layout && stretch {
        if let Some(a) = avail {
            let free = a - used(tracks);
            let autos: Vec<usize> = (0..tracks.len())
                .filter(|&i| !tracks[i].collapsed && tracks[i].max == Breadth::Auto)
                .collect();
            if free > 0.0 && !autos.is_empty() {
                let each = free / autos.len() as f32;
                for i in autos {
                    tracks[i].base += each;
                }
            }
        }
    }
}

/// Find the size of an fr (§12.7.1) for the tracks `idx` filling `space`.
fn find_fr(tracks: &[Track], idx: &[usize], space: f32) -> f32 {
    let mut inflexible: Vec<bool> = idx.iter().map(|&i| tracks[i].flex().is_none()).collect();
    for _ in 0..idx.len() + 1 {
        let leftover = space
            - idx
                .iter()
                .zip(&inflexible)
                .filter(|(_, &inf)| inf)
                .map(|(&i, _)| tracks[i].base)
                .sum::<f32>();
        let flex: f32 = idx
            .iter()
            .zip(&inflexible)
            .filter(|(_, &inf)| !inf)
            .map(|(&i, _)| tracks[i].flex().unwrap_or(0.0))
            .sum();
        let fr = (leftover / flex.max(1.0)).max(0.0);
        let mut changed = false;
        for (k, &i) in idx.iter().enumerate() {
            if !inflexible[k] {
                let f = tracks[i].flex().unwrap_or(0.0);
                if fr * f < tracks[i].base {
                    inflexible[k] = true;
                    changed = true;
                }
            }
        }
        if !changed {
            return fr;
        }
    }
    0.0
}

/// A grid item and its placement.
struct Item<'a> {
    b: &'a LBox,
    /// Track index ranges into the row and column track vectors.
    r: (usize, usize),
    c: (usize, usize),
}

/// The grid of a container: its items, placed, and the explicit axes.
struct Grid<'a> {
    items: Vec<Item<'a>>,
    rows: Vec<Track>,
    cols: Vec<Track>,
    /// How many rows and columns come before the explicit grid.
    before: (usize, usize),
    /// The lines (columns, rows) of the absolutely positioned children.
    abs: Vec<[[Option<usize>; 2]; 2]>,
    /// Set when this grid is itself a subgrid.
    sub: Sub,
    /// The shared baselines, once the rows are sized.
    shared: Rc<Shared>,
}

fn self_align(container: Align, own: Align) -> Align {
    if own == Align::Auto {
        container
    } else {
        own
    }
}

/// Place the items and set up the tracks. `w`/`h` are the definite
/// content sizes, if known (for auto repetitions and percentages).
/// Items that are subgrids are entered in `ctx.subgrids`.
fn build<'a>(ctx: &Ctx, b: &'a LBox, w: Option<f32>, h: Option<f32>) -> Grid<'a> {
    let sub = ctx.subgrids.borrow().get(&(b as *const LBox)).cloned();
    let mut sub = sub.unwrap_or_default();
    sub.measured = Vec::new();
    let s = &b.style;
    let g: &GridStyle = s.grid_style();
    let cgap = s.column_gap.resolve(w.unwrap_or(0.0)).max(0.0);
    let rgap = s.row_gap.resolve(h.unwrap_or(0.0)).max(0.0);
    let area_lines = |rows: bool| {
        g.areas.as_ref().map(|a| {
            let lines: Vec<(&String, usize, usize)> = a
                .areas
                .iter()
                .map(|(n, &(r0, r1, c0, c1))| if rows { (n, r0, r1) } else { (n, c0, c1) })
                .collect();
            (if rows { a.rows } else { a.cols }, lines)
        })
    };
    let rax = axis(
        g.template_rows.as_deref(),
        g.auto_rows.as_deref(),
        area_lines(true),
        h,
        rgap,
        sub.rows.as_ref(),
    );
    let cax = axis(
        g.template_columns.as_deref(),
        g.auto_columns.as_deref(),
        area_lines(false),
        w,
        cgap,
        sub.cols.as_ref(),
    );
    let mut kids: Vec<&'a LBox> = b
        .children
        .iter()
        .filter(|c| !c.is_abs() && !matches!(c.kind, BoxKind::Text(..) | BoxKind::LineBreak))
        .collect();
    kids.lean_sort_by_key(|c| c.style.order);
    let nested = |c: &LBox| match subgrid_axes(c) {
        _ if sub.depth >= MAX_SUBGRID_DEPTH => (false, false),
        axes => axes,
    };
    let pos: Vec<(Pos, Pos)> = kids
        .iter()
        .map(|c| {
            let ig = c.style.grid_style();
            let mut r = resolve(&ig.row_start, &ig.row_end, &rax);
            let mut cc = resolve(&ig.column_start, &ig.column_end, &cax);
            // a subgrid has no implicit tracks
            if sub.rows.is_some() {
                r = r.within(rax.count());
            }
            if sub.cols.is_some() {
                cc = cc.within(cax.count());
            }
            if g.flow_column {
                (cc, r)
            } else {
                (r, cc)
            }
        })
        .collect();
    let minor = if g.flow_column {
        rax.count()
    } else {
        cax.count()
    };
    let placed: Vec<(i32, i32, i32, i32)> = place(&pos, minor, g.dense)
        .into_iter()
        .map(|(a, b, c, d)| {
            if g.flow_column {
                (c, d, a, b)
            } else {
                (a, b, c, d)
            }
        })
        .map(|(a, b, c, d)| {
            let fit = |on: bool, s: i32, e: i32, n: i32| {
                if on {
                    let s = s.min(n - (e - s)).max(0);
                    (s, e.clamp(s + 1, n))
                } else {
                    (s, e)
                }
            };
            let r = fit(sub.rows.is_some(), a, b, rax.count());
            let c = fit(sub.cols.is_some(), c, d, cax.count());
            (r.0, r.1, c.0, c.1)
        })
        .collect();
    let (mut r_lo, mut r_hi, mut c_lo, mut c_hi) = (0, rax.count(), 0, cax.count());
    for &(r0, r1, c0, c1) in &placed {
        r_lo = r_lo.min(r0);
        r_hi = r_hi.max(r1);
        c_lo = c_lo.min(c0);
        c_hi = c_hi.max(c1);
    }
    let mut rows = make_tracks(&rax, r_lo, r_hi, h);
    let mut cols = make_tracks(&cax, c_lo, c_hi, w);
    // empty auto-fit tracks collapse
    for (ax, tracks, lo, rowax) in [
        (&rax, &mut rows, r_lo, true),
        (&cax, &mut cols, c_lo, false),
    ] {
        if let Some((at, n)) = ax.fit {
            for k in at..at + n {
                let k = k as i32;
                let used = placed.iter().any(|&(r0, r1, c0, c1)| {
                    let (a, b) = if rowax { (r0, r1) } else { (c0, c1) };
                    a <= k && k < b
                });
                if !used {
                    tracks[(k - lo) as usize].collapsed = true;
                }
            }
        }
    }
    let (mut row_names, mut col_names) = (None, None);
    for (nb, &(r0, r1, c0, c1)) in kids.iter().zip(&placed) {
        let (sr, sc) = nested(nb);
        let entry = Sub {
            rows: sr.then(|| rax.part(&mut row_names, (r0, r1), false)),
            cols: sc.then(|| cax.part(&mut col_names, (c0, c1), nb.style.rtl != b.style.rtl)),
            measured: Vec::new(),
            depth: sub.depth + 1,
        };
        let key = *nb as *const LBox;
        if sr || sc {
            ctx.subgrids.borrow_mut().insert(key, entry);
        } else {
            ctx.subgrids.borrow_mut().remove(&key);
        }
    }
    let items = kids
        .into_iter()
        .zip(placed)
        .map(|(b, (r0, r1, c0, c1))| Item {
            b,
            r: ((r0 - r_lo) as usize, (r1 - r_lo) as usize),
            c: ((c0 - c_lo) as usize, (c1 - c_lo) as usize),
        })
        .collect();
    let abs = b.children.iter().filter(|c| c.is_abs()).map(|c| {
        let g = c.style.grid_style();
        [
            abs_lines(
                &g.column_start,
                &g.column_end,
                &cax,
                (c_lo, cols.len(), sub.cols.is_some()),
            ),
            abs_lines(
                &g.row_start,
                &g.row_end,
                &rax,
                (r_lo, rows.len(), sub.rows.is_some()),
            ),
        ]
    });
    Grid {
        before: (-r_lo as usize, -c_lo as usize),
        abs: abs.collect(),
        items,
        rows,
        cols,
        sub,
        shared: Rc::default(),
    }
}

/// What the items of `g` ask of its columns, with those of its subgrids.
fn col_spans<'a>(ctx: &Ctx<'a>, g: &Grid<'a>, gap: f32) -> Vec<Span> {
    let mut out = Vec::with_capacity(g.items.len());
    for it in &g.items {
        if ctx.sub(it.b).is_some_and(|s| s.cols.is_some()) {
            let s = &it.b.style;
            let own = sub_gap(s, false).unwrap_or(gap);
            let inner = col_spans(ctx, &build(ctx, it.b, None, None), own);
            lift(
                &inner,
                it.c,
                edges(s, 0.0, false),
                (own - gap) / 2.0,
                &mut out,
            );
        } else {
            out.push(Span::new(it.c, col_contrib(ctx, it.b)));
        }
    }
    out
}

impl Ctx<'_> {
    pub(crate) fn is_subgrid(&self, b: &LBox) -> bool {
        let subs = self.subgrids.borrow();
        !subs.is_empty() && subs.contains_key(&(b as *const LBox))
    }

    fn sub(&self, b: &LBox) -> Option<Sub> {
        let subs = self.subgrids.borrow();
        if subs.is_empty() {
            return None;
        }
        subs.get(&(b as *const LBox)).cloned()
    }
}

/// Column-axis contributions of an item (margin box).
fn col_contrib<'a>(ctx: &Ctx<'a>, b: &'a LBox) -> Contrib {
    let (mn, mx) = intrinsic::outer_sizes(ctx, b);
    let s = &b.style;
    let least = |v: f32| {
        let pb = hsum(&padding(s, 0.0)) + hsum(&s.border_width);
        let m = margins(s, 0.0);
        let border_box = if s.border_box { v.max(pb) } else { v + pb };
        border_box + m[1].unwrap_or(0.0) + m[3].unwrap_or(0.0)
    };
    let set = s
        .min_width
        .resolve_opt(None)
        .filter(|_| s.width_kw.min.is_none());
    let minimum = if let Some(v) = set.filter(|_| s.width_is_auto()) {
        least(v)
    } else if s.width_is_auto() && s.overflow_x != Overflow::Visible && !b.is_replaced() {
        least(0.0)
    } else {
        mn
    };
    Contrib {
        minimum,
        min_content: mn,
        max_content: mx,
    }
}

/// Positions of the tracks along an axis: the start of each, with the
/// content-distribution offset and gutters.
fn positions(tracks: &[Track], gap: f32, avail: Option<f32>, j: Justify, right: bool) -> Vec<f32> {
    let live = tracks.iter().filter(|t| !t.collapsed).count();
    let total: f32 =
        tracks.iter().map(|t| t.base).sum::<f32>() + gap * live.saturating_sub(1) as f32;
    let free = avail.map_or(0.0, |a| a - total);
    let (start, between) = space_content(j, free, live, false, right);
    let mut out = Vec::with_capacity(tracks.len());
    let mut pos = start;
    let mut seen = 0;
    for t in tracks {
        out.push(pos);
        pos += t.base;
        if !t.collapsed {
            seen += 1;
            if seen < live {
                pos += gap + between;
            }
        }
    }
    out
}

/// The extent of tracks `[s, e)` given their start positions.
fn extent(tracks: &[Track], pos: &[f32], s: usize, e: usize) -> (f32, f32) {
    if s >= e {
        return (pos.get(s).copied().unwrap_or(0.0), 0.0);
    }
    let a = pos[s];
    let b = pos[e - 1] + tracks[e - 1].base;
    (a, (b - a).max(0.0))
}

/// Does an item's layout depend on its (stretched) height?
fn height_sensitive(b: &LBox) -> bool {
    matches!(
        b.kind,
        BoxKind::Block(BlockKind::Flex | BlockKind::Table | BlockKind::Grid)
    ) || matches!(&b.style.height, LpAuto::Lp(l) if l.is_pct())
        || b.children
            .iter()
            .any(|c| matches!(&c.style.height, LpAuto::Lp(l) if l.is_pct()))
}

/// Where an item goes in its columns.
struct Placed {
    /// From the side where the columns start.
    x: f32,
    aw: f32,
    m: [Option<f32>; 4],
    stretch_h: bool,
    al: Align,
    /// The rows are a subgrid.
    sub_rows: bool,
}

/// The first layout of the items, which finds their heights. Its frames are
/// kept small, like those of `layout`: they are on the stack once per level
/// of nested grids.
#[inline(never)]
fn measure_items<'a>(
    ctx: &Ctx<'a>,
    s: &ComputedStyle,
    g: &Grid<'a>,
    xs: &[f32],
) -> (Vec<Laid>, Vec<Placed>) {
    let mut placed: Vec<Placed> = Vec::with_capacity(g.items.len());
    let mut laid: Vec<Laid> = Vec::with_capacity(g.items.len());
    for it in &g.items {
        let (cons, seal, sub_rows) = item_constraints(ctx, s, it, &g.cols, xs);
        laid.push(if sub_rows {
            layout_box(ctx, it.b, &cons, None, false)
        } else {
            measure_item(ctx, it.b, cons, seal)
        });
        let w = laid[laid.len() - 1].frag.rect.w;
        placed.push(place_across(s, it, &g.cols, xs, w, sub_rows));
    }
    (laid, placed)
}

/// How to lay out an item in its columns, what the size also depends on (see
/// `measure_item`), and whether its rows are a subgrid.
#[inline(never)]
fn item_constraints<'a>(
    ctx: &Ctx<'a>,
    s: &ComputedStyle,
    it: &Item<'a>,
    cols: &[Track],
    xs: &[f32],
) -> (Constraints, u64, bool) {
    let cs = &it.b.style;
    let (_, aw) = extent(cols, xs, it.c.0, it.c.1);
    let m = margins(cs, aw);
    let pbh = hsum(&padding(cs, aw)) + hsum(&cs.border_width);
    let sub = ctx.sub(it.b);
    let (sub_rows, sub_cols) = sub.map_or((false, false), |s| (s.rows.is_some(), s.cols.is_some()));
    let mut seal = 0;
    if sub_cols {
        let at = sub_tracks(cols, xs, it.c, edges(cs, aw, false), sub_gap(cs, false));
        seal = stamp(&at);
        set_sub_tracks(ctx, it.b, false, at, Shared::new());
    }
    let (js, _) = item_align(s, it.b);
    let mode = if sub_cols {
        // always as wide as its tracks
        let m = m[1].unwrap_or(0.0) + m[3].unwrap_or(0.0);
        WidthMode::Exact((aw - m).max(pbh))
    } else if js == Align::Stretch && cs.width_is_auto() && m[1].is_some() && m[3].is_some() {
        let avail = (aw - m[1].unwrap_or(0.0) - m[3].unwrap_or(0.0) - pbh).max(0.0);
        WidthMode::Exact(block::used_clamp_width(ctx, it.b, avail, aw, avail, pbh) + pbh)
    } else {
        WidthMode::Shrink(aw)
    };
    let mut cons = Constraints::new(aw, None, mode);
    cons.bfc_root = true;
    (cons, seal, sub_rows)
}

/// The used (`justify-self`, `align-self`) of an item.
fn item_align(s: &ComputedStyle, b: &LBox) -> (Align, Align) {
    let (cs, replaced) = (&b.style, b.is_replaced());
    // with an `aspect-ratio`, `normal` doesn't stretch a box out of shape
    let ratio = !replaced && cs.aspect_ratio.is_some();
    let used = |container: Align, own: Align, keeps: bool| match self_align(container, own) {
        Align::Normal | Align::Auto if replaced || keeps => Align::Start,
        Align::Normal | Align::Auto => Align::Stretch,
        Align::Stretch if never_stretches(b) => Align::Start,
        a => a,
    };
    let across = used(
        s.justify_items,
        cs.justify_self,
        ratio && !cs.height.is_auto(),
    );
    // (nothing shares a baseline across the columns)
    let across = match across {
        Align::Baseline => Align::Start,
        Align::LastBaseline => Align::End,
        a => a,
    };
    (
        side(across, cs.rtl != s.rtl, s.rtl),
        side(used(s.align_items, cs.align_self, ratio), false, false),
    )
}

/// Position a measured item in its columns.
#[inline(never)]
fn place_across(
    s: &ComputedStyle,
    it: &Item,
    cols: &[Track],
    xs: &[f32],
    w: f32,
    sub_rows: bool,
) -> Placed {
    let cs = &it.b.style;
    let (x, aw) = extent(cols, xs, it.c.0, it.c.1);
    let m = margins(cs, aw);
    let (js, al) = item_align(s, it.b);
    let x_in = align_box(js, aw, w, (m[s.start()], m[s.end()]), false);
    let stretch_h = al == Align::Stretch && cs.height.is_auto() && m[0].is_some() && m[2].is_some();
    Placed {
        x: x + x_in,
        aw,
        m,
        stretch_h,
        al,
        sub_rows,
    }
}

/// The baseline that an item shares with others: see `Span::base`.
fn own_baseline(g: &Grid, it: &Item, l: &Laid, p: &Placed) -> Option<(bool, f32)> {
    let (Some(top), Some(bottom), false) = (p.m[0], p.m[2], p.sub_rows) else {
        return None;
    };
    let h = l.frag.rect.h;
    let v = match p.al {
        Align::Baseline => (false, top + l.first_baseline.unwrap_or(h)),
        Align::LastBaseline => (true, bottom + h - l.last_baseline.unwrap_or(h)),
        _ => return None,
    };
    // its height may not depend on rows that depend on its baseline
    let cs = &it.b.style;
    let pct = |l: &LpAuto| matches!(l, LpAuto::Lp(l) if l.is_pct());
    let sized = |t: &Track| t.intrinsic_min() || t.intrinsic_max() || t.flex().is_some();
    let loops =
        (pct(&cs.height) || pct(&cs.min_height)) && g.rows[it.r.0..it.r.1].iter().any(sized);
    (!loops).then_some(v)
}

/// What the items ask of the rows.
#[inline(never)]
fn row_spans(ctx: &Ctx, g: &Grid, laid: &[Laid], placed: &[Placed], rgap: f32) -> Vec<Span> {
    let mut rspans: Vec<Span> = Vec::with_capacity(g.items.len());
    for ((it, l), p) in g.items.iter().zip(laid).zip(placed) {
        if p.sub_rows {
            let inner = ctx.sub(it.b).map(|s| s.measured).unwrap_or_default();
            let cs = &it.b.style;
            let d = sub_gap(cs, true).map_or(0.0, |own| (own - rgap) / 2.0);
            lift(&inner, it.r, edges(cs, p.aw, true), d, &mut rspans);
            continue;
        }
        rspans.push({
            let cs = &it.b.style;
            let h = l.frag.rect.h + p.m[0].unwrap_or(0.0) + p.m[2].unwrap_or(0.0);
            // what a scroller or `min-height` lets it shrink to
            let least = match cs.min_height.resolve_opt(None) {
                None if cs.overflow_y != Overflow::Visible => Some(0.0),
                v => v,
            };
            let minimum = if let Some(v) = least.filter(|_| cs.height.is_auto()) {
                let pbv = vsum(&padding(cs, p.aw)) + vsum(&cs.border_width);
                let border_box = if cs.border_box { v.max(pbv) } else { v + pbv };
                border_box + p.m[0].unwrap_or(0.0) + p.m[2].unwrap_or(0.0)
            } else {
                h
            };
            // a picture with a percentage height gives way
            let squeezed = it.b.is_replaced() && intrinsic::height_by_percentage(it.b);
            Span {
                s: it.r.0,
                e: it.r.1,
                c: Contrib {
                    minimum: if squeezed { 0.0 } else { minimum },
                    min_content: h,
                    max_content: h,
                },
                base: own_baseline(g, it, l, p),
            }
        });
    }
    rspans
}

/// Lay out again the items whose layout depends on the rows.
#[inline(never)]
fn finish_items<'a>(
    ctx: &Ctx<'a>,
    s: &ComputedStyle,
    g: &Grid<'a>,
    (xs, ys): (&[f32], &[f32]),
    placed: &mut [Placed],
    laid: &mut [Laid],
) {
    for ((it, l), p) in g.items.iter().zip(laid).zip(placed) {
        if let Some(c) = final_constraints(ctx, it, p, &mut l.frag.rect, g, ys) {
            let w = l.frag.rect.w;
            *l = layout_box(ctx, it.b, &c, None, false);
            if l.frag.rect.w != w {
                p.x = place_across(s, it, &g.cols, xs, l.frag.rect.w, p.sub_rows).x;
            }
        }
        finish_item(ctx, it.b, l);
    }
}

/// Whether, and how, to lay out an item again now that the rows are known.
#[inline(never)]
fn final_constraints(
    ctx: &Ctx,
    it: &Item,
    p: &Placed,
    rect: &mut Rect,
    g: &Grid,
    ys: &[f32],
) -> Option<Constraints> {
    let cs = &it.b.style;
    let rows = &g.rows;
    let (_, ah) = extent(rows, ys, it.r.0, it.r.1);
    let m = p.m[0].unwrap_or(0.0) + p.m[2].unwrap_or(0.0);
    let mut c = Constraints::new(p.aw, Some(ah), WidthMode::Exact(rect.w));
    c.bfc_root = true;
    if p.sub_rows {
        let e = edges(cs, p.aw, true);
        let at = sub_tracks(rows, ys, it.r, e, sub_gap(cs, true));
        let shared = sub_shared(&g.shared, (rows, ys), it.r, ys[it.r.0] + e.0, &at);
        set_sub_tracks(ctx, it.b, true, at, shared);
        c.height = Some((ah - m).max(0.0));
        return Some(c);
    }
    if p.stretch_h {
        let pbv = vsum(&padding(cs, p.aw)) + vsum(&cs.border_width);
        let target = block::clamp_height(cs, (ah - m - pbv).max(0.0), Some(ah), pbv) + pbv;
        if (target - rect.h).abs() <= 0.01 {
            return None;
        }
        if !height_sensitive(it.b) {
            rect.h = target;
            return None;
        }
        c.height = Some(target);
        return Some(c);
    }
    if it.b.is_replaced() && cs.width_is_auto() && intrinsic::height_by_percentage(it.b) {
        // the ratio makes the width follow the height
        c.width = WidthMode::Shrink(p.aw);
        return Some(c);
    }
    // percentages inside now have a definite area to resolve against
    height_sensitive(it.b).then_some(c)
}

/// Lay out a grid container's content box, `cw` wide (and `ch` tall when
/// definite). The steps are functions of their own to keep small what stays
/// on the stack while the items are laid out.
#[inline(never)]
pub(crate) fn layout<'a>(
    ctx: &Ctx<'a>,
    b: &'a LBox,
    cw: f32,
    ch: Option<f32>,
    limits: (f32, f32),
) -> ContentOut {
    let (mut g, xs) = size_columns(ctx, b, cw, ch);
    let (mut laid, mut placed) = measure_items(ctx, &b.style, &g, &xs);
    let Some(ys) = size_rows(ctx, b, &mut g, &laid, &placed, ch, limits) else {
        // the parent sizes the rows, then lays this subgrid out again
        return ContentOut::default();
    };
    finish_items(ctx, &b.style, &g, (&xs, &ys), &mut placed, &mut laid);
    place_down(ctx, b, &g, (&xs, &ys), laid, &placed, (cw, ch), limits)
}

/// The tracks a subgrid was given: sets their sizes, returns their starts.
fn given(tracks: &mut [Track], at: &Places) -> Vec<f32> {
    for (t, p) in tracks.iter_mut().zip(at.iter()) {
        t.base = p.1;
    }
    at.iter().map(|p| p.0).collect()
}

fn stretchy(j: Justify) -> bool {
    matches!(j, Justify::Normal | Justify::Stretch)
}

/// Place the items and size the columns. Returns where the columns start.
#[inline(never)]
fn size_columns<'a>(ctx: &Ctx<'a>, b: &'a LBox, cw: f32, ch: Option<f32>) -> (Grid<'a>, Vec<f32>) {
    let s = &b.style;
    let mut g = build(ctx, b, Some(cw), ch);
    let gap = s.column_gap.resolve(cw).max(0.0);
    let xs = match g.sub.cols.as_ref().and_then(|c| c.tracks.clone()) {
        Some(at) => given(&mut g.cols, &at),
        None => {
            let spans = col_spans(ctx, &g, gap);
            size_tracks(
                &mut g.cols,
                &spans,
                Some(cw),
                gap,
                Mode::Layout,
                stretchy(s.justify_content),
            );
            positions(&g.cols, gap, Some(cw), s.justify_content, s.rtl)
        }
    };
    (g, xs)
}

/// Size the rows from the measured items. Returns where they start, or
/// `None` when the parent is to size them (what the items ask is kept).
#[inline(never)]
fn size_rows(
    ctx: &Ctx,
    b: &LBox,
    g: &mut Grid,
    laid: &[Laid],
    placed: &[Placed],
    ch: Option<f32>,
    limits: (f32, f32),
) -> Option<Vec<f32>> {
    let s = &b.style;
    let gap = s.row_gap.resolve(ch.unwrap_or(0.0)).max(0.0);
    if let Some(sub) = &g.sub.rows {
        if let Some(at) = &sub.tracks {
            g.shared = sub.shared.clone();
            return Some(given(&mut g.rows, at));
        }
    }
    let mut spans = row_spans(ctx, g, laid, placed, gap);
    if g.sub.rows.is_some() {
        if let Some(s) = ctx.subgrids.borrow_mut().get_mut(&(b as *const LBox)) {
            s.measured = spans;
        }
        return None;
    }
    g.shared = Rc::new(share_baselines(&mut spans));
    let live = g.rows.iter().filter(|t| !t.collapsed).count();
    let gaps = gap * live.saturating_sub(1) as f32;
    let stretch = stretchy(s.align_content);
    let size = |rows: &mut [Track], ch: Option<f32>| {
        size_tracks(rows, &spans, ch, gap, Mode::Layout, stretch);
        rows.iter().map(|t| t.base).sum::<f32>() + gaps
    };
    let limited = ch.is_none() && (limits.0 > 0.0 || limits.1 < f32::MAX);
    let unsized_rows = limited.then(|| g.rows.clone());
    let total = size(&mut g.rows, ch);
    let ch = match (ch, unsized_rows) {
        (Some(_), _) => Some(block::height_for(s, ch, total)),
        // the rows share out what `min-height` adds, and flexible ones what
        // `max-height` leaves
        (None, Some(mut rows)) => {
            let h = total.min(limits.1).max(limits.0);
            if h > total || h < total && rows.iter().any(|t| t.flex().is_some()) {
                size(&mut rows, Some(h));
                g.rows = rows;
            }
            Some(h)
        }
        (None, None) => None,
    };
    Some(positions(&g.rows, gap, ch, s.align_content, false))
}

/// The final positions, with the block-axis alignment.
#[inline(never)]
fn place_down<'a>(
    ctx: &Ctx<'a>,
    b: &'a LBox,
    g: &Grid<'a>,
    (xs, ys): (&[f32], &[f32]),
    laid: Vec<Laid>,
    placed: &[Placed],
    (cw, ch): (f32, Option<f32>),
    limits: (f32, f32),
) -> ContentOut {
    let mut out = ContentOut {
        empty: true,
        ..Default::default()
    };
    let line = |tracks: &[Track], pos: &[f32], i: usize, end: bool| match i {
        _ if tracks.is_empty() => 0.0,
        0 => pos[0],
        i if end || i == tracks.len() => pos[i - 1] + tracks[i - 1].base,
        i => pos[i],
    };
    let mut areas = g.abs.iter().map(|[across, down]| {
        let part = |tracks: &[Track], pos: &[f32], [s, e]: [Option<usize>; 2]| {
            [
                s.map(|i| line(tracks, pos, i, false)),
                e.map(|i| line(tracks, pos, i, true)),
            ]
        };
        let mut across = part(&g.cols, xs, *across);
        if b.style.rtl {
            across = [across[1].map(|v| cw - v), across[0].map(|v| cw - v)];
        }
        (b.node, Area([across, part(&g.rows, ys, *down)]))
    });
    let mut abs = AbsAmong::default();
    for c in &b.children {
        if !c.is_abs() {
            if !matches!(c.kind, BoxKind::Text(..) | BoxKind::LineBreak) {
                abs.item(c.style.order);
            }
        } else {
            let (js, al) = item_align(&b.style, c);
            let at = |al| align_box(al, 1.0, 0.0, (Some(0.0), Some(0.0)), false);
            let x = if b.style.rtl { 1.0 - at(js) } else { at(js) };
            let at = [(x, is_safe(js)), (at(al), is_safe(al))];
            abs.positioned(ctx, c, at, b.style.rtl, areas.next());
        }
    }
    let gap = b.style.row_gap.resolve(ch.unwrap_or(0.0)).max(0.0);
    let live_rows = g.rows.iter().filter(|t| !t.collapsed).count();
    let rows_total =
        g.rows.iter().map(|t| t.base).sum::<f32>() + gap * live_rows.saturating_sub(1) as f32;
    let first_row = g.items.iter().map(|it| it.r.0).min();
    let last_row = g.items.iter().map(|it| it.r.1).max();
    // an item's final height can move its baseline further down
    let mut shared = Shared::clone(&g.shared);
    for ((it, laid), p) in g.items.iter().zip(&laid).zip(placed.iter()) {
        if let Some((last, v)) = own_baseline(g, it, laid, p) {
            let r = if last { it.r.1 } else { it.r.0 };
            shared.entry((r, last)).and_modify(|at| *at = at.max(v));
        }
    }
    let mut baselines = Baselines::default();
    for ((it, laid), p) in g.items.iter().zip(laid).zip(placed) {
        let cs = &it.b.style;
        let (y, ah) = extent(&g.rows, ys, it.r.0, it.r.1);
        let h = laid.frag.rect.h;
        let y_in = align_box(p.al, ah, h, (p.m[0], p.m[2]), false)
            + match own_baseline(g, it, &laid, p) {
                Some((false, v)) => shared.get(&(it.r.0, false)).map_or(0.0, |at| at - v),
                Some((true, v)) => shared.get(&(it.r.1, true)).map_or(0.0, |at| v - at),
                None => 0.0,
            };
        let mut f = laid.frag;
        let (dx, dy) = rel_offset(cs, p.aw, Some(ah));
        let x = if b.style.rtl {
            cw - p.x - f.rect.w
        } else {
            p.x
        };
        f.rect.x = x + dx;
        f.rect.y = y + y_in + dy;
        let own = (laid.first_baseline, laid.last_baseline);
        let ends = (Some(it.r.0) == first_row, Some(it.r.1) == last_row);
        baselines.item((it.r.0, it.c.0), p.al, (y + y_in, h), own, ends);
        out.children.push(f);
        out.empty = false;
    }
    let h = match ch {
        Some(_) => block::height_for(&b.style, ch, rows_total),
        None => rows_total.min(limits.1).max(limits.0),
    };
    let used = |tracks: &[Track], before| (tracks.iter().map(|t| t.base).collect(), before);
    out.grid = Some(Box::new([
        used(&g.cols, g.before.1),
        used(&g.rows, g.before.0),
    ]));
    abs.merge_into(&mut out.children, (cw, h));
    out.height = rows_total;
    (out.first_baseline, out.last_baseline) = baselines.of_container();
    out
}

/// (min-content, max-content) content width of a grid container.
pub(crate) fn intrinsic<'a>(ctx: &Ctx<'a>, b: &'a LBox) -> (f32, f32) {
    let s = &b.style;
    let g = build(ctx, b, None, None);
    let gap = s.column_gap.fixed().unwrap_or(0.0).max(0.0);
    let spans = col_spans(ctx, &g, gap);
    let total = |tracks: &[Track]| {
        let live = tracks.iter().filter(|t| !t.collapsed).count();
        tracks.iter().map(|t| t.base).sum::<f32>() + gap * live.saturating_sub(1) as f32
    };
    let mut mn = g.cols.clone();
    size_tracks(&mut mn, &spans, None, gap, Mode::MinContent, false);
    let mut mx = g.cols;
    size_tracks(&mut mx, &spans, None, gap, Mode::MaxContent, false);
    let (a, z) = (total(&mn), total(&mx));
    (a, z.max(a))
}
