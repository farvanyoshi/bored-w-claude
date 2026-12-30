//! CSS Grid Layout 1 values: track lists (with `repeat()`, `minmax()`,
//! named lines), `grid-template-areas`, grid lines for item placement, and
//! the `grid-template` / `grid` shorthands.
//!
//! The computed forms are plain data; `cs-layout` resolves them (auto-fill
//! counts, percentages, line names) against the container.

use std::collections::HashMap;
use std::sync::Arc;

use crate::parser::Cv;
use crate::tokenizer::Token;
use crate::values::{parse_lp_nonneg, significant, Lp, UnitCtx};

/// The most tracks one axis is expanded to (`repeat()` counts, auto-fill,
/// implicit tracks). Hostile pages cannot make the grid larger.
pub const MAX_TRACKS: usize = 10_000;
/// Line numbers are clamped to this magnitude.
pub const MAX_LINE: i32 = 10_000;
/// `span` counts are clamped to this.
pub const MAX_SPAN: u32 = 1_000;
/// Most cells `grid-template-areas` may name.
const MAX_AREA_CELLS: usize = 100_000;

/// A track sizing function's min or max.
#[derive(Clone, Debug, PartialEq)]
pub enum Breadth {
    Lp(Lp),
    Fr(f32),
    Auto,
    MinContent,
    MaxContent,
    /// `fit-content(<length-percentage>)` (only as a max).
    FitContent(Lp),
}

/// `minmax(min, max)`; the other forms are shorthand for it.
#[derive(Clone, Debug, PartialEq)]
pub struct TrackSize {
    pub min: Breadth,
    pub max: Breadth,
}

impl TrackSize {
    pub fn auto() -> TrackSize {
        TrackSize {
            min: Breadth::Auto,
            max: Breadth::Auto,
        }
    }
}

/// `repeat(auto-fill | auto-fit, ...)`.
#[derive(Clone, Debug, PartialEq)]
pub struct AutoRepeat {
    /// Index into `TrackList::tracks` where the repeated tracks go.
    pub at: usize,
    pub fit: bool,
    pub tracks: Vec<TrackSize>,
    /// Line names around the repeated tracks (`tracks.len() + 1`).
    pub names: Vec<Vec<String>>,
    /// Names written just before and after the `repeat()`.
    pub before: Vec<String>,
    pub after: Vec<String>,
}

/// An explicit track list: tracks and the names of the lines between them.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct TrackList {
    pub tracks: Vec<TrackSize>,
    /// `tracks.len() + 1` entries: the names of line i (before track i).
    /// With an auto repeat, entry `auto.at` is unused (see `AutoRepeat`).
    pub names: Vec<Vec<String>>,
    pub auto: Option<AutoRepeat>,
    /// `subgrid`: the parent grid's tracks are used. `tracks` is then empty,
    /// and these are the line names given after the keyword.
    pub subgrid: Option<LineNames>,
}

/// The line names of a `subgrid` (Grid 2, section 9).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct LineNames {
    pub names: Vec<Vec<String>>,
    /// `repeat(auto-fill, ...)`: where it goes in `names`, and its names.
    pub auto: Option<(usize, Vec<Vec<String>>)>,
}

impl LineNames {
    /// The names of `lines` grid lines (extra names are dropped).
    pub fn expand(&self, lines: usize) -> Vec<Vec<String>> {
        let mut out = self.names.clone();
        if let Some((at, rep)) = &self.auto {
            let n = lines.saturating_sub(out.len()) / rep.len().max(1);
            let fill: Vec<Vec<String>> = rep.iter().cycle().take(n * rep.len()).cloned().collect();
            out.splice(*at..*at, fill);
        }
        out.resize(lines, Vec::new());
        out
    }
}

/// What follows `subgrid`: `[ [names] | repeat(<n> | auto-fill, [names]+) ]*`.
fn parse_line_names(items: &[&Cv]) -> Option<LineNames> {
    let mut out = LineNames::default();
    for cv in items {
        match cv {
            Cv::Block('[', inner) => out.names.push(names_of(inner)?),
            Cv::Func(f, args) if f.eq_ignore_ascii_case("repeat") => {
                let parts = crate::parser::split_commas(args);
                let [head, body] = parts.as_slice() else {
                    return None;
                };
                let names: Vec<Vec<String>> = significant(body)
                    .into_iter()
                    .map(|c| match c {
                        Cv::Block('[', inner) => names_of(inner),
                        _ => None,
                    })
                    .collect::<Option<_>>()?;
                if names.is_empty() {
                    return None;
                }
                match significant(head).as_slice() {
                    [Cv::Tok(Token::Number(v, true))] if *v >= 1.0 => {
                        let room = (MAX_TRACKS + 1).saturating_sub(out.names.len()) / names.len();
                        for _ in 0..(*v as usize).min(room) {
                            out.names.extend_from_slice(&names);
                        }
                    }
                    [c] if kw(c).as_deref() == Some("auto-fill") && out.auto.is_none() => {
                        out.auto = Some((out.names.len(), names));
                    }
                    _ => return None,
                }
            }
            _ => return None,
        }
    }
    out.names.truncate(MAX_TRACKS + 1);
    Some(out)
}

impl TrackList {
    /// The tracks and line names with the auto repeat expanded `n` times.
    pub fn expand(&self, n: usize) -> (Vec<TrackSize>, Vec<Vec<String>>) {
        let Some(a) = &self.auto else {
            return (self.tracks.clone(), self.names.clone());
        };
        let t = a.tracks.len();
        let n = n.min(MAX_TRACKS.saturating_sub(self.tracks.len()) / t.max(1));
        let mut tracks = Vec::with_capacity(self.tracks.len() + n * t);
        let mut names: Vec<Vec<String>> = Vec::with_capacity(self.tracks.len() + n * t + 1);
        tracks.extend_from_slice(&self.tracks[..a.at]);
        names.extend_from_slice(&self.names[..a.at]);
        let mut cur: Vec<String> = a.before.iter().chain(&a.names[0]).cloned().collect();
        for k in 0..n {
            for j in 0..t {
                names.push(std::mem::take(&mut cur));
                tracks.push(a.tracks[j].clone());
                cur = a.names[j + 1].clone();
            }
            if k + 1 < n {
                cur.extend(a.names[0].iter().cloned());
            }
        }
        cur.extend(a.after.iter().cloned());
        names.push(cur);
        tracks.extend_from_slice(&self.tracks[a.at..]);
        names.extend_from_slice(&self.names[(a.at + 1).min(self.names.len())..]);
        (tracks, names)
    }
}

/// `grid-template-areas`: a rectangular matrix of names.
#[derive(Clone, Debug, PartialEq)]
pub struct GridAreas {
    pub rows: usize,
    pub cols: usize,
    /// name → (row start, row end, col start, col end) in 0-based lines.
    pub areas: HashMap<String, (usize, usize, usize, usize)>,
}

/// One side of an item's placement.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum GridLine {
    #[default]
    Auto,
    /// `<integer> <name>?`: the nth line (counting from the end if
    /// negative), optionally the nth line with that name.
    Line { n: i32, name: Option<String> },
    /// `span <integer>? <name>?`
    Span { n: u32, name: Option<String> },
    /// A bare `<custom-ident>` (a named line or an area).
    Name(String),
}

/// The grid properties that are not alignment or gaps. One shared record
/// (`ComputedStyle::grid`), because most elements set none of them.
#[derive(Clone, Debug, PartialEq)]
pub struct GridStyle {
    pub template_columns: Option<Arc<TrackList>>,
    pub template_rows: Option<Arc<TrackList>>,
    pub areas: Option<Arc<GridAreas>>,
    pub auto_columns: Option<Arc<Vec<TrackSize>>>,
    pub auto_rows: Option<Arc<Vec<TrackSize>>>,
    /// `grid-auto-flow: column`.
    pub flow_column: bool,
    pub dense: bool,
    pub row_start: GridLine,
    pub row_end: GridLine,
    pub column_start: GridLine,
    pub column_end: GridLine,
}

pub static GRID_INITIAL: GridStyle = GridStyle {
    template_columns: None,
    template_rows: None,
    areas: None,
    auto_columns: None,
    auto_rows: None,
    flow_column: false,
    dense: false,
    row_start: GridLine::Auto,
    row_end: GridLine::Auto,
    column_start: GridLine::Auto,
    column_end: GridLine::Auto,
};

fn kw(cv: &Cv) -> Option<String> {
    cv.ident().map(|s| s.to_ascii_lowercase())
}

fn parse_breadth(cv: &Cv, u: &UnitCtx, allow_fr: bool) -> Option<Breadth> {
    match cv {
        Cv::Tok(Token::Dimension(v, unit)) if unit.eq_ignore_ascii_case("fr") => {
            if allow_fr && *v >= 0.0 {
                Some(Breadth::Fr((*v as f32).min(1e18)))
            } else {
                None
            }
        }
        Cv::Tok(Token::Ident(s)) => match s.to_ascii_lowercase().as_str() {
            "auto" => Some(Breadth::Auto),
            "min-content" => Some(Breadth::MinContent),
            "max-content" => Some(Breadth::MaxContent),
            _ => None,
        },
        _ => parse_lp_nonneg(cv, u).map(Breadth::Lp),
    }
}

/// One `<track-size>`.
fn parse_track_size(cv: &Cv, u: &UnitCtx) -> Option<TrackSize> {
    if let Cv::Func(name, args) = cv {
        if name.eq_ignore_ascii_case("minmax") {
            let parts = crate::parser::split_commas(args);
            if parts.len() != 2 {
                return None;
            }
            let a = significant(&parts[0]);
            let b = significant(&parts[1]);
            if a.len() != 1 || b.len() != 1 {
                return None;
            }
            let min = parse_breadth(a[0], u, false)?;
            let max = parse_breadth(b[0], u, true)?;
            return Some(TrackSize { min, max });
        }
        if name.eq_ignore_ascii_case("fit-content") {
            let a = significant(args);
            if a.len() != 1 {
                return None;
            }
            let l = parse_lp_nonneg(a[0], u)?;
            return Some(TrackSize {
                min: Breadth::Auto,
                max: Breadth::FitContent(l),
            });
        }
    }
    let b = parse_breadth(cv, u, true)?;
    Some(match b {
        Breadth::Fr(f) => TrackSize {
            min: Breadth::Auto,
            max: Breadth::Fr(f),
        },
        b => TrackSize {
            min: b.clone(),
            max: b,
        },
    })
}

fn is_fixed(b: &Breadth) -> bool {
    matches!(b, Breadth::Lp(_))
}

fn names_of(inner: &[Cv]) -> Option<Vec<String>> {
    let mut v = Vec::new();
    for c in significant(inner) {
        let s = c.ident()?;
        if s.eq_ignore_ascii_case("span")
            || s.eq_ignore_ascii_case("auto")
            || s.eq_ignore_ascii_case("none")
        {
            return None;
        }
        v.push(s.to_string());
    }
    Some(v)
}

/// A track list (`<track-list>` / `<auto-track-list>`) from component
/// values with whitespace removed.
pub fn parse_track_list(items: &[&Cv], u: &UnitCtx) -> Option<TrackList> {
    let mut list = TrackList {
        names: vec![Vec::new()],
        ..Default::default()
    };
    // after an auto repeat, names before the next track belong to `after`
    let mut after_auto = false;
    for cv in items {
        match cv {
            Cv::Block('[', inner) => {
                let n = names_of(inner)?;
                if after_auto {
                    list.auto.as_mut()?.after.extend(n);
                } else {
                    list.names.last_mut()?.extend(n);
                }
            }
            Cv::Func(f, args) if f.eq_ignore_ascii_case("repeat") => {
                let parts = crate::parser::split_commas(args);
                if parts.len() != 2 {
                    return None;
                }
                let head = significant(&parts[0]);
                if head.len() != 1 {
                    return None;
                }
                let body: Vec<&Cv> = significant(&parts[1]);
                // repeat() does not nest
                if body
                    .iter()
                    .any(|c| matches!(c, Cv::Func(f, _) if f.eq_ignore_ascii_case("repeat")))
                {
                    return None;
                }
                let inner = parse_track_list(&body, u)?;
                if inner.auto.is_some() || inner.tracks.is_empty() {
                    return None;
                }
                match head[0] {
                    Cv::Tok(Token::Number(v, true)) if *v >= 1.0 => {
                        after_auto = false;
                        let t = inner.tracks.len();
                        let room = MAX_TRACKS.saturating_sub(list.tracks.len()) / t;
                        let n = (*v as usize).min(room);
                        for _ in 0..n {
                            list.names
                                .last_mut()?
                                .extend(inner.names[0].iter().cloned());
                            for j in 0..t {
                                list.tracks.push(inner.tracks[j].clone());
                                list.names.push(inner.names[j + 1].clone());
                            }
                        }
                    }
                    Cv::Tok(Token::Ident(k))
                        if k.eq_ignore_ascii_case("auto-fill")
                            || k.eq_ignore_ascii_case("auto-fit") =>
                    {
                        if list.auto.is_some() {
                            return None;
                        }
                        // every repeated track needs a fixed min or max
                        if !inner
                            .tracks
                            .iter()
                            .all(|t| is_fixed(&t.min) || is_fixed(&t.max))
                        {
                            return None;
                        }
                        let before = std::mem::take(list.names.last_mut()?);
                        list.auto = Some(AutoRepeat {
                            at: list.tracks.len(),
                            fit: k.eq_ignore_ascii_case("auto-fit"),
                            tracks: inner.tracks,
                            names: inner.names,
                            before,
                            after: Vec::new(),
                        });
                        after_auto = true;
                        continue;
                    }
                    _ => return None,
                }
            }
            cv => {
                after_auto = false;
                list.tracks.push(parse_track_size(cv, u)?);
                list.names.push(Vec::new());
            }
        }
        if list.tracks.len() + list.auto.as_ref().map_or(0, |a| a.tracks.len()) > MAX_TRACKS {
            list.tracks.truncate(MAX_TRACKS);
            list.names.truncate(MAX_TRACKS + 1);
            break;
        }
    }
    if list.auto.is_none() && list.tracks.is_empty() {
        return None;
    }
    Some(list)
}

/// `grid-template-columns` / `-rows`: `none` is `Ok(None)`.
pub fn parse_template(items: &[&Cv], u: &UnitCtx) -> Option<Option<Arc<TrackList>>> {
    if items.len() == 1 && kw(items[0]).as_deref() == Some("none") {
        return Some(None);
    }
    if let Some((first, rest)) = items.split_first() {
        if kw(first).as_deref() == Some("subgrid") {
            return Some(Some(Arc::new(TrackList {
                names: vec![Vec::new()],
                subgrid: Some(parse_line_names(rest)?),
                ..Default::default()
            })));
        }
    }
    parse_track_list(items, u).map(|l| Some(Arc::new(l)))
}

/// `grid-auto-rows` / `-columns`: a list of track sizes.
pub fn parse_auto_tracks(items: &[&Cv], u: &UnitCtx) -> Option<Option<Arc<Vec<TrackSize>>>> {
    let mut v = Vec::new();
    for c in items {
        v.push(parse_track_size(c, u)?);
        if v.len() > MAX_TRACKS {
            break;
        }
    }
    if v.is_empty() {
        return None;
    }
    // the initial value (a single `auto`) is stored as None
    if v.len() == 1 && v[0] == TrackSize::auto() {
        return Some(None);
    }
    Some(Some(Arc::new(v)))
}

/// `grid-template-areas`: `none` or one or more strings.
pub fn parse_areas(items: &[&Cv]) -> Option<Option<Arc<GridAreas>>> {
    if items.len() == 1 && kw(items[0]).as_deref() == Some("none") {
        return Some(None);
    }
    let mut rows: Vec<Vec<String>> = Vec::new();
    for c in items {
        let Cv::Tok(Token::Str(s)) = c else {
            return None;
        };
        let cells: Vec<String> = s.split_ascii_whitespace().map(str::to_string).collect();
        if cells.is_empty() {
            return None;
        }
        rows.push(cells);
    }
    build_areas(rows).map(|a| Some(Arc::new(a)))
}

fn build_areas(rows: Vec<Vec<String>>) -> Option<GridAreas> {
    let cols = rows.first()?.len();
    if rows.iter().any(|r| r.len() != cols) || rows.len() * cols > MAX_AREA_CELLS {
        return None;
    }
    let mut areas: HashMap<String, (usize, usize, usize, usize)> = HashMap::new();
    for (r, row) in rows.iter().enumerate() {
        for (c, name) in row.iter().enumerate() {
            if name.bytes().all(|b| b == b'.') {
                continue;
            }
            match areas.get_mut(name) {
                None => {
                    areas.insert(name.clone(), (r, r + 1, c, c + 1));
                }
                Some(a) => {
                    a.0 = a.0.min(r);
                    a.1 = a.1.max(r + 1);
                    a.2 = a.2.min(c);
                    a.3 = a.3.max(c + 1);
                }
            }
        }
    }
    // every named area must be exactly a rectangle (checked by area count:
    // each cell inside the box must carry the name)
    for (name, &(r0, r1, c0, c1)) in &areas {
        for row in rows.iter().take(r1).skip(r0) {
            if row[c0..c1].iter().any(|n| n != name) {
                return None;
            }
        }
        let count: usize = rows
            .iter()
            .map(|r| r.iter().filter(|n| *n == name).count())
            .sum();
        if count != (r1 - r0) * (c1 - c0) {
            return None;
        }
    }
    Some(GridAreas {
        rows: rows.len(),
        cols,
        areas,
    })
}

/// One side of a placement.
pub fn parse_grid_line(items: &[&Cv]) -> Option<GridLine> {
    if items.is_empty() || items.len() > 3 {
        return None;
    }
    let (mut span, mut int, mut name) = (false, None::<i32>, None::<String>);
    for c in items {
        match c {
            Cv::Tok(Token::Number(v, true)) => {
                if int.is_some() || *v == 0.0 {
                    return None;
                }
                int = Some((*v).clamp(-(MAX_LINE as f64), MAX_LINE as f64) as i32);
            }
            Cv::Tok(Token::Ident(s)) => {
                let l = s.to_ascii_lowercase();
                match l.as_str() {
                    "span" => {
                        if span {
                            return None;
                        }
                        span = true;
                    }
                    "auto" => {
                        if items.len() != 1 {
                            return None;
                        }
                        return Some(GridLine::Auto);
                    }
                    "inherit" | "initial" | "unset" | "revert" | "revert-layer" | "default" => {
                        return None
                    }
                    _ => {
                        if name.is_some() {
                            return None;
                        }
                        name = Some(s.clone());
                    }
                }
            }
            _ => return None,
        }
    }
    if span {
        let n = int.unwrap_or(1);
        if n < 1 {
            return None;
        }
        return Some(GridLine::Span {
            n: (n as u32).min(MAX_SPAN),
            name,
        });
    }
    match (int, name) {
        (Some(n), name) => Some(GridLine::Line { n, name }),
        (None, Some(s)) => Some(GridLine::Name(s)),
        (None, None) => None,
    }
}

/// Split component values at top-level `/`.
pub fn split_slash<'a>(items: &[&'a Cv]) -> Vec<Vec<&'a Cv>> {
    let mut parts: Vec<Vec<&Cv>> = vec![Vec::new()];
    for c in items {
        if matches!(c, Cv::Tok(Token::Delim('/'))) {
            parts.push(Vec::new());
        } else {
            parts.last_mut().unwrap().push(c);
        }
    }
    parts
}

/// `grid-row` / `grid-column`: `start [/ end]`.
pub fn parse_line_pair(items: &[&Cv]) -> Option<(GridLine, GridLine)> {
    let parts = split_slash(items);
    if parts.len() > 2 {
        return None;
    }
    let a = parse_grid_line(&parts[0])?;
    let b = match parts.get(1) {
        Some(p) => parse_grid_line(p)?,
        None => match &a {
            GridLine::Name(_) => a.clone(),
            _ => GridLine::Auto,
        },
    };
    Some((a, b))
}

/// `grid-area`: `row-start [/ column-start [/ row-end [/ column-end]]]`;
/// returns (row-start, column-start, row-end, column-end).
pub fn parse_area_shorthand(items: &[&Cv]) -> Option<[GridLine; 4]> {
    let parts = split_slash(items);
    if parts.len() > 4 {
        return None;
    }
    let mut v: Vec<GridLine> = Vec::new();
    for p in &parts {
        v.push(parse_grid_line(p)?);
    }
    let copy = |l: &GridLine| match l {
        GridLine::Name(_) => l.clone(),
        _ => GridLine::Auto,
    };
    let rs = v[0].clone();
    let cs = v.get(1).cloned().unwrap_or_else(|| copy(&rs));
    let re = v.get(2).cloned().unwrap_or_else(|| copy(&rs));
    let ce = v.get(3).cloned().unwrap_or_else(|| copy(&cs));
    Some([rs, cs, re, ce])
}

/// `grid-auto-flow`.
pub fn parse_auto_flow(items: &[&Cv]) -> Option<(bool, bool)> {
    let (mut column, mut dense, mut axis) = (false, false, false);
    for c in items {
        match kw(c).as_deref() {
            Some("row") if !axis => axis = true,
            Some("column") if !axis => {
                axis = true;
                column = true;
            }
            Some("dense") if !dense => dense = true,
            _ => return None,
        }
    }
    if items.is_empty() {
        return None;
    }
    Some((column, dense))
}

/// The result of the `grid-template` form of the shorthands.
pub struct Template {
    pub rows: Option<Arc<TrackList>>,
    pub columns: Option<Arc<TrackList>>,
    pub areas: Option<Arc<GridAreas>>,
}

/// `grid-template`: `none | <rows> / <columns> | areas-with-sizes [/ cols]`.
pub fn parse_grid_template(items: &[&Cv], u: &UnitCtx) -> Option<Template> {
    if items.len() == 1 && kw(items[0]).as_deref() == Some("none") {
        return Some(Template {
            rows: None,
            columns: None,
            areas: None,
        });
    }
    let parts = split_slash(items);
    if parts.len() > 2 {
        return None;
    }
    let has_str = parts[0].iter().any(|c| matches!(c, Cv::Tok(Token::Str(_))));
    if !has_str {
        if parts.len() != 2 {
            return None;
        }
        return Some(Template {
            rows: parse_template(&parts[0], u)?,
            columns: parse_template(&parts[1], u)?,
            areas: None,
        });
    }
    // [<line-names>? <string> <track-size>? <line-names>?]+
    let mut area_rows: Vec<Vec<String>> = Vec::new();
    let mut list = TrackList {
        names: vec![Vec::new()],
        ..Default::default()
    };
    let mut have_row = false;
    for cv in &parts[0] {
        match cv {
            Cv::Block('[', inner) => {
                list.names.last_mut()?.extend(names_of(inner)?);
            }
            Cv::Tok(Token::Str(s)) => {
                if have_row {
                    // the previous row had no size: auto
                    list.tracks.push(TrackSize::auto());
                    list.names.push(Vec::new());
                }
                let cells: Vec<String> = s.split_ascii_whitespace().map(str::to_string).collect();
                if cells.is_empty() {
                    return None;
                }
                area_rows.push(cells);
                have_row = true;
            }
            cv => {
                if !have_row {
                    return None;
                }
                list.tracks.push(parse_track_size(cv, u)?);
                list.names.push(Vec::new());
                have_row = false;
            }
        }
    }
    if have_row {
        list.tracks.push(TrackSize::auto());
        list.names.push(Vec::new());
    }
    let areas = build_areas(area_rows)?;
    let columns = match parts.get(1) {
        Some(p) => parse_template(p, u)?,
        None => None,
    };
    Some(Template {
        rows: Some(Arc::new(list)),
        columns,
        areas: Some(Arc::new(areas)),
    })
}

/// The result of the `grid` shorthand.
pub struct GridShorthand {
    pub template: Template,
    pub auto_rows: Option<Arc<Vec<TrackSize>>>,
    pub auto_columns: Option<Arc<Vec<TrackSize>>>,
    pub flow_column: bool,
    pub dense: bool,
}

/// `grid`: a `grid-template`, or an auto-flow form.
pub fn parse_grid_shorthand(items: &[&Cv], u: &UnitCtx) -> Option<GridShorthand> {
    let none = || Template {
        rows: None,
        columns: None,
        areas: None,
    };
    let parts = split_slash(items);
    let auto_form = |p: &[&Cv]| -> Option<(bool, Option<Arc<Vec<TrackSize>>>)> {
        let mut dense = false;
        let mut seen = false;
        let mut rest: Vec<&Cv> = Vec::new();
        for c in p {
            match kw(c).as_deref() {
                Some("auto-flow") if !seen => seen = true,
                Some("dense") if !dense => dense = true,
                _ => rest.push(c),
            }
        }
        if !seen {
            return None;
        }
        let auto = if rest.is_empty() {
            None
        } else {
            parse_auto_tracks(&rest, u)?
        };
        Some((dense, auto))
    };
    if parts.len() == 2 {
        if let Some((dense, auto_rows)) = auto_form(&parts[0]) {
            let columns = parse_template(&parts[1], u)?;
            return Some(GridShorthand {
                template: Template {
                    rows: None,
                    columns,
                    areas: None,
                },
                auto_rows,
                auto_columns: None,
                flow_column: false,
                dense,
            });
        }
        if let Some((dense, auto_columns)) = auto_form(&parts[1]) {
            let rows = parse_template(&parts[0], u)?;
            return Some(GridShorthand {
                template: Template {
                    rows,
                    columns: None,
                    areas: None,
                },
                auto_rows: None,
                auto_columns,
                flow_column: true,
                dense,
            });
        }
    }
    let template = parse_grid_template(items, u)?;
    let _ = none;
    Some(GridShorthand {
        template,
        auto_rows: None,
        auto_columns: None,
        flow_column: false,
        dense: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::ComputedStyle;

    fn u() -> UnitCtx {
        UnitCtx {
            font_size: 16.0,
            root_font_size: 16.0,
            vw: 800.0,
            vh: 600.0,
            x_height: 0.5,
            ..Default::default()
        }
    }

    fn style(decls: &[(&str, &str)]) -> ComputedStyle {
        let parent = ComputedStyle::default();
        let mut s = ComputedStyle::default();
        for (n, v) in decls {
            let cv = crate::parser::parse_component_values(v);
            assert!(s.apply(n, &cv, &parent, &u()), "{n}: {v} rejected");
        }
        s
    }

    fn rejected(n: &str, v: &str) -> bool {
        let cv = crate::parser::parse_component_values(v);
        !ComputedStyle::default().apply(n, &cv, &ComputedStyle::default(), &u())
    }

    fn cols(v: &str) -> Arc<TrackList> {
        style(&[("grid-template-columns", v)])
            .grid_style()
            .template_columns
            .clone()
            .unwrap()
    }

    fn px(v: f32) -> Breadth {
        Breadth::Lp(Lp::Px(v))
    }

    #[test]
    fn track_sizes() {
        let l =
            cols("100px 1fr minmax(20px, 2fr) auto min-content max-content fit-content(50%) 10%");
        let t = &l.tracks;
        assert_eq!(t.len(), 8);
        assert_eq!(
            t[0],
            TrackSize {
                min: px(100.0),
                max: px(100.0)
            }
        );
        // a bare fr is minmax(auto, 1fr)
        assert_eq!(
            t[1],
            TrackSize {
                min: Breadth::Auto,
                max: Breadth::Fr(1.0)
            }
        );
        assert_eq!(
            t[2],
            TrackSize {
                min: px(20.0),
                max: Breadth::Fr(2.0)
            }
        );
        assert_eq!(t[3], TrackSize::auto());
        assert_eq!(t[4].max, Breadth::MinContent);
        assert_eq!(t[5].min, Breadth::MaxContent);
        assert_eq!(
            t[6],
            TrackSize {
                min: Breadth::Auto,
                max: Breadth::FitContent(Lp::Pct(50.0))
            }
        );
        assert_eq!(t[7].min, Breadth::Lp(Lp::Pct(10.0)));
    }

    #[test]
    fn invalid_track_lists() {
        for v in [
            "1fr minmax(1fr, 10px)",
            "-10px",
            "repeat(0, 10px)",
            "repeat(auto-fill, 1fr)",
            "repeat(auto-fill, 10px) repeat(auto-fit, 10px)",
            "repeat(2, repeat(2, 10px))",
            "[span] 10px",
            "foo",
        ] {
            assert!(rejected("grid-template-columns", v), "{v}");
        }
        assert!(!rejected("grid-template-columns", "none"));
        assert!(!rejected(
            "grid-template-columns",
            "repeat(auto-fill, minmax(100px, 1fr))"
        ));
    }

    #[test]
    fn repeat_and_line_names() {
        // [a] 10px [b c] 10px [b d] 20px [e]
        let l = cols("[a] repeat(2, 10px [b]) [d] 20px [e]");
        assert_eq!(l.tracks.len(), 3);
        assert_eq!(
            l.names,
            vec![
                vec!["a".to_string()],
                vec!["b".to_string()],
                vec!["b".to_string(), "d".to_string()],
                vec!["e".to_string()],
            ]
        );
        // auto repetitions: expanded on demand, names merged at the seams
        let l = cols("[s] 5px repeat(auto-fit, [x] 10px [y]) [z]");
        let a = l.auto.as_ref().unwrap();
        assert!(a.fit);
        assert_eq!(a.at, 1);
        let (t, n) = l.expand(2);
        assert_eq!(t.len(), 3);
        let n: Vec<String> = n.iter().map(|v| v.join(",")).collect();
        assert_eq!(n, vec!["s", "x", "y,x", "y,z"]);
        // huge repetition counts are capped
        assert_eq!(cols("repeat(99999999, 1px)").tracks.len(), MAX_TRACKS);
    }

    #[test]
    fn areas() {
        let s = style(&[("grid-template-areas", "\"a a b\" \"c . b\"")]);
        let a = s.grid_style().areas.clone().unwrap();
        assert_eq!((a.rows, a.cols), (2, 3));
        assert_eq!(a.areas["a"], (0, 1, 0, 2));
        assert_eq!(a.areas["b"], (0, 2, 2, 3));
        assert_eq!(a.areas["c"], (1, 2, 0, 1));
        assert!(!a.areas.contains_key("."));
        // rows of different lengths, and areas that are not rectangles
        assert!(rejected("grid-template-areas", "\"a b\" \"c\""));
        assert!(rejected("grid-template-areas", "\"a a\" \"a b\""));
        assert!(rejected("grid-template-areas", "\"a b a\""));
        assert!(rejected("grid-template-areas", "\"\""));
    }

    #[test]
    fn placement_lines() {
        let g = |v: &str| {
            let s = style(&[("grid-column", v)]);
            let g = s.grid_style();
            (g.column_start.clone(), g.column_end.clone())
        };
        let line = |n, name: Option<&str>| GridLine::Line {
            n,
            name: name.map(str::to_string),
        };
        assert_eq!(g("2"), (line(2, None), GridLine::Auto));
        assert_eq!(g("-1 / 3"), (line(-1, None), line(3, None)));
        assert_eq!(
            g("span 2 / 5"),
            (GridLine::Span { n: 2, name: None }, line(5, None))
        );
        assert_eq!(
            g("2 a / span b"),
            (
                line(2, Some("a")),
                GridLine::Span {
                    n: 1,
                    name: Some("b".into())
                }
            )
        );
        // a lone name is copied to the end side
        assert_eq!(
            g("main"),
            (GridLine::Name("main".into()), GridLine::Name("main".into()))
        );
        for v in ["0", "span 0", "span -1", "1 / 2 / 3", "auto 2", "span span"] {
            assert!(rejected("grid-column", v), "{v}");
        }
    }

    #[test]
    fn grid_area_shorthand_fills_in_missing_sides() {
        let s = style(&[("grid-area", "hd")]);
        let g = s.grid_style();
        let n = GridLine::Name("hd".into());
        assert_eq!(
            [&g.row_start, &g.column_start, &g.row_end, &g.column_end],
            [&n, &n, &n, &n]
        );
        let s = style(&[("grid-area", "1 / 2 / 3")]);
        let g = s.grid_style();
        assert_eq!(g.column_end, GridLine::Auto);
        assert_eq!(g.row_end, GridLine::Line { n: 3, name: None });
    }

    #[test]
    fn auto_flow_and_shorthands() {
        let s = style(&[("grid-auto-flow", "dense column")]);
        assert!(s.grid_style().flow_column && s.grid_style().dense);
        assert!(rejected("grid-auto-flow", "row column"));
        let s = style(&[("grid", "auto-flow dense 30px / 1fr 1fr")]);
        let g = s.grid_style();
        assert!(!g.flow_column && g.dense);
        assert_eq!(g.auto_rows.as_ref().unwrap()[0].min, px(30.0));
        assert_eq!(g.template_columns.as_ref().unwrap().tracks.len(), 2);
        let s = style(&[("grid", "100px / auto-flow 40px")]);
        let g = s.grid_style();
        assert!(g.flow_column);
        assert_eq!(g.auto_columns.as_ref().unwrap()[0].max, px(40.0));
        // grid-template with areas: each string row may carry a size
        let s = style(&[("grid-template", "\"a a\" 40px \"b c\" / 1fr 2fr")]);
        let g = s.grid_style();
        let rows = g.template_rows.as_ref().unwrap();
        assert_eq!(rows.tracks[0].min, px(40.0));
        assert_eq!(rows.tracks[1], TrackSize::auto());
        assert_eq!(g.areas.as_ref().unwrap().areas["c"], (1, 2, 1, 2));
    }

    #[test]
    fn alignment_properties() {
        use crate::style::Align;
        let s = style(&[("justify-items", "legacy center"), ("justify-self", "end")]);
        assert_eq!(s.justify_items, Align::Center);
        assert_eq!(s.justify_self, Align::End);
        let s = style(&[("place-items", "start end")]);
        assert_eq!((s.align_items, s.justify_items), (Align::Start, Align::End));
        let s = style(&[("place-self", "center")]);
        assert_eq!(
            (s.align_self, s.justify_self),
            (Align::Center, Align::Center)
        );
        let s = style(&[
            ("align-items", "last baseline"),
            ("align-self", "first baseline"),
            ("place-self", "last baseline center"),
        ]);
        assert_eq!(s.align_items, Align::LastBaseline);
        assert_eq!(
            (s.align_self, s.justify_self),
            (Align::LastBaseline, Align::Center)
        );
        let s = style(&[("align-self", "first baseline")]);
        assert_eq!(s.align_self, Align::Baseline);
        // gaps: the legacy grid- names are aliases
        let s = style(&[("grid-gap", "4px 8px")]);
        assert_eq!(
            (s.row_gap.clone(), s.column_gap.clone()),
            (Lp::Px(4.0), Lp::Px(8.0))
        );
    }
}
