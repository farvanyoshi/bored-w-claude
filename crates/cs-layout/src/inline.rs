//! Inline formatting contexts (CSS 2 §9.4.2, §10.8; CSS Text 3):
//! white-space processing, soft wrap opportunities, greedy line breaking
//! around floats, line boxes with `vertical-align`, `text-align` including
//! justification, `text-indent`, letter/word spacing, text-transform, and
//! nested inline-box fragments that continue across lines.

mod bidi;

use std::sync::Arc;

use cs_css::breaking::{LineBreak, WordBreak};
use cs_css::style::{
    BorderStyle, LineHeight, Overflow, Position, TextAlign, TextTransform, VerticalAlign,
    WhiteSpace,
};
use cs_css::ComputedStyle;
use cs_dom::NodeId;
use cs_font::linebreak::{Breaker, Rules, Strictness, Words};
use cs_font::{OtherFont, ShapedGlyph, ShapedRun};

use crate::block::{self, shift, Constraints, ContentOut, Floats, Laid, WidthMode};
use crate::boxes::{BlockKind, BoxKind, LBox};
use crate::fragment::{Decoration, FragKind, Fragment, Line, Rect};
use crate::{ellipsis, intrinsic, Ctx, FontInfo};

/// Used line height for a style.
pub(crate) fn line_height(s: &ComputedStyle, fi: &FontInfo) -> f32 {
    if let Some(row) = fi.grid_line {
        // text mode: one row, whatever the font size, unless the line is
        // made high to centre its text
        let l = s.line_height_px();
        let centring = s.line_height != LineHeight::Normal && l > s.font_size * 2.2;
        return if centring { l.max(row) } else { row };
    }
    match s.line_height {
        LineHeight::Normal => fi.m.ascent + fi.m.descent + fi.m.line_gap,
        _ => s.line_height_px(),
    }
}

/// Half-leading above the font's ascent for a line of height `l`: the
/// leading is split in two and the upper half floored (as Chromium does), the
/// rest goes below.
pub(crate) fn leading_above(l: f32, fi: &FontInfo) -> f32 {
    ((l - (fi.m.ascent + fi.m.descent)) / 2.0).floor()
}

pub(crate) struct TextItem<'a> {
    pub b: &'a LBox,
    pub text: String,
    pub font: FontInfo,
    /// Its `x` count from where the text starts, on the right if it is
    /// `rtl`.
    pub run: Arc<ShapedRun>,
    /// The bidirectional level.
    pub level: u8,
    /// Soft wrap opportunities: byte offsets a line may end at, the end of
    /// the text included.
    pub breaks: Vec<usize>,
    /// What to show at a soft hyphen that ends a line, if there are any.
    pub hyphen: Option<Arc<ShapedRun>>,
    pub deco: Decoration,
    pub dom: Option<NodeId>,
    /// The white space between the previous text and this one.
    pub before: Option<char>,
}

impl<'a> TextItem<'a> {
    /// Pen position at byte offset `i`.
    pub fn x_at(&self, i: usize) -> f32 {
        if i >= self.text.len() {
            return self.run.width;
        }
        let g = &self.run.glyphs;
        let k = g.partition_point(|gl| gl.cluster < i);
        if k < g.len() {
            g[k].x
        } else {
            self.run.width
        }
    }
    /// Does a glyph's text start at byte offset `i`?
    fn starts_cluster(&self, i: usize) -> bool {
        let g = &self.run.glyphs;
        g.binary_search_by_key(&i, |g| g.cluster).is_ok()
    }
    pub fn width(&self, a: usize, b: usize) -> f32 {
        self.x_at(b) - self.x_at(a)
    }
    /// The hyphen that shows if a line ends at `b`.
    fn hyphen_at(&self, b: usize) -> Option<&ShapedRun> {
        let run = self.hyphen.as_deref()?;
        self.text[..b].ends_with('\u{AD}').then_some(run)
    }
    /// How much of the width of [a, b) does not count when a line ends at
    /// `b`: spaces hang, a hyphen is added.
    fn trail(&self, a: usize, b: usize) -> f32 {
        match self.hyphen_at(b) {
            Some(run) => -run.width,
            None => self.width(self.trim_end(a, b), b),
        }
    }
    /// End of [a, b) without its trailing (hanging) spaces.
    pub fn trim_end(&self, a: usize, b: usize) -> usize {
        let ws = self.b.style.white_space;
        if ws == WhiteSpace::Pre {
            return b;
        }
        let bytes = self.text.as_bytes();
        let mut e = b;
        while e > a && bytes[e - 1] == b' ' {
            e -= 1;
        }
        e
    }
}

pub(crate) enum Item<'a> {
    Text(TextItem<'a>),
    Open(&'a LBox),
    Close(&'a LBox),
    /// A box like an image, whether a line may end after it, and its level.
    Atomic(&'a LBox, bool, u8),
    Break(&'a LBox),
    Float(&'a LBox),
    Abs(&'a LBox),
}

/// How lines of `s` may end.
fn rules(s: &ComputedStyle) -> Rules {
    let b = &s.breaking;
    Rules {
        wrap: s.white_space.wraps(),
        words: match b.words {
            WordBreak::BreakAll => Words::BreakAll,
            WordBreak::KeepAll => Words::KeepAll,
            WordBreak::Normal | WordBreak::BreakWord => Words::Normal,
        },
        strictness: match b.lines {
            LineBreak::Loose => Strictness::Loose,
            LineBreak::Normal => Strictness::Normal,
            LineBreak::Strict => Strictness::Strict,
            LineBreak::Anywhere => Strictness::Anywhere,
        },
        hyphens: !b.no_hyphens,
        ..Rules::default()
    }
}

/// Soft wrap opportunities of each item: byte offsets in a text's own text,
/// and 1 after an atomic box.
fn compute_breaks(raw: &[Raw]) -> Vec<Vec<usize>> {
    let mut out = vec![Vec::new(); raw.len()];
    let mut breaker = Breaker::default();
    // the items of the paragraph and where they start in it
    let mut parts: Vec<(usize, usize)> = Vec::new();
    let mut at = 0;
    let mut flush = |breaker: &mut Breaker, parts: &mut Vec<(usize, usize)>| {
        let mut k = 0;
        for b in breaker.finish() {
            while parts.get(k + 1).is_some_and(|p| p.1 < b) {
                k += 1;
            }
            out[parts[k].0].push(b - parts[k].1);
        }
        parts.clear();
    };
    for (i, r) in raw.iter().enumerate() {
        match r {
            Raw::Text(t) if !t.text.is_empty() => {
                parts.push((i, at));
                breaker.text(&t.text, rules(&t.b.style));
                at += t.text.len();
            }
            Raw::Other(Item::Atomic(b, ..)) => {
                parts.push((i, at));
                breaker.object(1, wraps(b));
                at += 1;
            }
            Raw::Other(Item::Break(_)) => {
                flush(&mut breaker, &mut parts);
                at = 0;
            }
            _ => {}
        }
    }
    flush(&mut breaker, &mut parts);
    out
}

/// The hyphen that shows where a word is broken at a soft hyphen.
fn hyphen(ctx: &Ctx, font: &FontInfo) -> Arc<ShapedRun> {
    let has = |c| {
        let face = ctx.fonts.primary_face(&font.spec);
        face.and_then(|f| ctx.fonts.font(f))
            .is_some_and(|f| f.has_glyph(c))
    };
    ctx.shape(font, if has('\u{2010}') { "\u{2010}" } else { "-" })
}

fn apply_spacing(run: &ShapedRun, text: &str, ls: f32, ws: f32) -> ShapedRun {
    let mut r = run.clone();
    let mut acc = 0.0;
    for i in 0..r.glyphs.len() {
        r.glyphs[i].x += acc;
        if !r.ends_cluster(i) {
            continue;
        }
        let mut extra = ls;
        if text[r.glyphs[i].cluster..].starts_with(' ') {
            extra += ws;
        }
        r.glyphs[i].advance += extra;
        acc += extra;
    }
    r.width += acc;
    r
}

struct RawText<'a> {
    b: &'a LBox,
    text: String,
    dom: Option<NodeId>,
    deco: Decoration,
}

enum Raw<'a> {
    Text(RawText<'a>),
    Other(Item<'a>),
}

struct Collector<'a> {
    raw: Vec<Raw<'a>>,
    prev_space: bool,
    word_start: bool,
    col: usize,
}

impl<'a> Collector<'a> {
    fn walk(&mut self, b: &'a LBox, deco: Decoration) {
        for c in &b.children {
            if c.is_abs() {
                self.raw.push(Raw::Other(Item::Abs(c)));
                continue;
            }
            if c.is_float() {
                self.raw.push(Raw::Other(Item::Float(c)));
                continue;
            }
            match &c.kind {
                BoxKind::Text(t, dom) => self.text(c, t, *dom, deco),
                BoxKind::Inline => {
                    let d = deco.with(&c.style);
                    self.raw.push(Raw::Other(Item::Open(c)));
                    self.walk(c, d);
                    self.raw.push(Raw::Other(Item::Close(c)));
                }
                BoxKind::LineBreak => {
                    self.trim_last_space();
                    self.raw.push(Raw::Other(Item::Break(c)));
                    self.prev_space = true;
                    self.word_start = true;
                    self.col = 0;
                }
                _ => {
                    self.raw.push(Raw::Other(Item::Atomic(c, false, 0)));
                    self.prev_space = false;
                    self.word_start = false;
                }
            }
        }
    }

    fn trim_last_space(&mut self) {
        for r in self.raw.iter_mut().rev() {
            match r {
                Raw::Text(t) => {
                    if t.b.style.white_space.collapses_spaces() && t.text.ends_with(' ') {
                        t.text.pop();
                    }
                    return;
                }
                Raw::Other(Item::Open(_) | Item::Close(_)) => continue,
                _ => return,
            }
        }
    }

    fn collapse(&mut self, line: &str, out: &mut String) {
        for ch in line.chars() {
            let ch = if matches!(ch, '\n' | '\r' | '\t' | '\x0C') {
                ' '
            } else {
                ch
            };
            if ch == ' ' {
                if self.prev_space {
                    continue;
                }
                self.prev_space = true;
            } else {
                self.prev_space = false;
            }
            out.push(ch);
        }
    }

    fn text(&mut self, b: &'a LBox, raw: &str, dom: Option<NodeId>, deco: Decoration) {
        let ws = b.style.white_space;
        match ws {
            WhiteSpace::Normal | WhiteSpace::Nowrap => {
                let mut out = String::with_capacity(raw.len());
                self.collapse(raw, &mut out);
                self.emit(b, out, dom, deco);
            }
            WhiteSpace::PreLine => {
                for (i, line) in raw.split('\n').enumerate() {
                    if i > 0 {
                        self.trim_last_space();
                        self.raw.push(Raw::Other(Item::Break(b)));
                        self.prev_space = true;
                    }
                    let mut out = String::new();
                    self.collapse(line, &mut out);
                    self.emit(b, out, dom, deco);
                }
            }
            WhiteSpace::Pre | WhiteSpace::PreWrap => {
                for (i, line) in raw.split('\n').enumerate() {
                    if i > 0 {
                        self.raw.push(Raw::Other(Item::Break(b)));
                        self.col = 0;
                    }
                    let mut out = String::with_capacity(line.len());
                    for ch in line.chars() {
                        match ch {
                            '\t' => {
                                let n = 8 - (self.col % 8);
                                out.extend(std::iter::repeat_n(' ', n));
                                self.col += n;
                            }
                            '\r' => {}
                            c => {
                                out.push(c);
                                self.col += 1;
                            }
                        }
                    }
                    self.prev_space = false;
                    self.emit(b, out, dom, deco);
                }
            }
        }
    }

    fn emit(&mut self, b: &'a LBox, text: String, dom: Option<NodeId>, deco: Decoration) {
        if text.is_empty() {
            return;
        }
        let text = match b.style.text_transform {
            TextTransform::None => {
                if let Some(c) = text.chars().last() {
                    self.word_start = !c.is_alphanumeric();
                }
                text
            }
            TextTransform::Uppercase => text.to_uppercase(),
            TextTransform::Lowercase => text.to_lowercase(),
            TextTransform::Capitalize => {
                let mut out = String::with_capacity(text.len());
                for c in text.chars() {
                    if self.word_start && c.is_alphanumeric() {
                        out.extend(c.to_uppercase());
                        self.word_start = false;
                    } else {
                        if c.is_whitespace() || matches!(c, '-' | '(' | '"' | '“') {
                            self.word_start = true;
                        } else if c.is_alphanumeric() {
                            self.word_start = false;
                        }
                        out.push(c);
                    }
                }
                out
            }
        };
        self.raw.push(Raw::Text(RawText { b, text, dom, deco }));
    }
}

/// Collect the inline items of the block container `b`.
pub(crate) fn collect<'a>(ctx: &Ctx<'a>, b: &'a LBox) -> Vec<Item<'a>> {
    let deco = ctx.deco.borrow().last().copied().unwrap_or_default();
    let mut c = Collector {
        raw: Vec::new(),
        prev_space: true,
        word_start: true,
        col: 0,
    };
    c.walk(b, deco);
    c.trim_last_space();
    let mut before = None;
    let breaks = compute_breaks(&c.raw);
    let levels = bidi::levels(&c.raw, b).unwrap_or_else(|| vec![Vec::new(); c.raw.len()]);
    let mut items = Vec::with_capacity(c.raw.len());
    for ((r, breaks), levels) in c.raw.into_iter().zip(breaks).zip(levels) {
        let level = levels.first().map_or(0, |l| l.1);
        match r {
            Raw::Other(mut i) => {
                match &mut i {
                    Item::Break(_) => before = Some('\n'),
                    Item::Atomic(_, ends, at) => {
                        before = None;
                        *ends = !breaks.is_empty();
                        *at = level;
                    }
                    _ => {}
                }
                items.push(i);
            }
            Raw::Text(t) => {
                if t.text.is_empty() {
                    continue;
                }
                let s = &t.b.style;
                let font = ctx.font(s);
                // the memory budget (F9): a long text's glyphs, plus the
                // copies line fragments take of them, must fit
                cs_mem::check_grow(
                    t.text
                        .len()
                        .saturating_mul(2 * std::mem::size_of::<cs_font::ShapedGlyph>()),
                );
                let mut breaks = breaks.into_iter().peekable();
                for (k, from) in (0..levels.len().max(1)).map(|k| (k, levels.get(k))) {
                    let (from, level) = from.copied().unwrap_or((0, 0));
                    let to = levels.get(k + 1).map_or(t.text.len(), |l| l.0);
                    let text = &t.text[from..to];
                    let mut run = ctx.shape_run(&font, text, level % 2 == 1);
                    if (s.letter_spacing != 0.0 || s.word_spacing != 0.0)
                        && font.grid_line.is_none()
                    {
                        let (ls, ws) = (s.letter_spacing, s.word_spacing);
                        run = Arc::new(apply_spacing(&run, text, ls, ws));
                    }
                    let gap = std::mem::replace(&mut before, text.ends_with(' ').then_some(' '));
                    items.push(Item::Text(TextItem {
                        b: t.b,
                        text: text.to_string(),
                        font: font.clone(),
                        run,
                        level,
                        breaks: std::iter::from_fn(|| breaks.next_if(|b| *b <= to))
                            .map(|b| b - from)
                            .collect(),
                        hyphen: text.contains('\u{AD}').then(|| hyphen(ctx, &font)),
                        deco: t.deco,
                        dom: t.dom,
                        before: gap,
                    }));
                }
            }
        }
    }
    items
}

/// Horizontal (start, end) edge widths of an inline box.
fn edges(b: &LBox, cw: f32) -> (f32, f32) {
    let s = &b.style;
    let ml = s.margin[3].resolve(cw).unwrap_or(0.0);
    let mr = s.margin[1].resolve(cw).unwrap_or(0.0);
    let pl = s.padding[3].resolve(cw).max(0.0);
    let pr = s.padding[1].resolve(cw).max(0.0);
    (ml + s.border_width[3] + pl, mr + s.border_width[1] + pr)
}

/// The width of the edge where an inline box starts, and where it ends.
fn start_and_end(b: &LBox, cw: f32) -> (f32, f32) {
    let (left, right) = edges(b, cw);
    if b.style.rtl {
        (right, left)
    } else {
        (left, right)
    }
}

fn wraps(b: &LBox) -> bool {
    b.style.white_space.wraps()
}

/// May a word too long for its line be split? Never where lines don't wrap,
/// whatever `overflow-wrap` and `word-break` say.
fn may_split(s: &ComputedStyle) -> bool {
    s.white_space.wraps() && s.breaking.breaks_words()
}

/// (min-content, max-content) width of an inline formatting context.
pub(crate) fn intrinsic<'a>(ctx: &Ctx<'a>, b: &'a LBox) -> (f32, f32) {
    let items = collect(ctx, b);
    let indent = b.style.text_indent.fixed().unwrap_or(0.0);
    let (mut min, mut max) = (0.0f32, 0.0f32);
    let mut line = indent;
    let mut line_trail = 0.0;
    let mut seg = indent;
    let mut seg_trail = 0.0;
    // a line may end before the next content
    let mut ends = false;
    let end = |ends: &mut bool, min: &mut f32, seg: &mut f32, trail: &mut f32| {
        if std::mem::take(ends) {
            *min = min.max(*seg - *trail);
            (*seg, *trail) = (0.0, 0.0);
        }
    };
    for it in &items {
        match it {
            Item::Text(t) => {
                let len = t.text.len();
                let mut pos = 0;
                let mut bi = 0;
                while pos < len {
                    let (bp, is_break) = match t.breaks.get(bi) {
                        Some(&bp) => (bp, true),
                        None => (len, false),
                    };
                    bi += 1;
                    if bp <= pos {
                        continue;
                    }
                    end(&mut ends, &mut min, &mut seg, &mut seg_trail);
                    let w = t.width(pos, bp);
                    seg_trail = t.trail(pos, bp);
                    line_trail = seg_trail.max(0.0);
                    seg += w;
                    line += w;
                    if may_split(&t.b.style) && t.b.style.breaking.shrinks() {
                        let hi = t.run.glyphs.partition_point(|g| g.cluster < bp);
                        let lo = t.run.glyphs.partition_point(|g| g.cluster < pos);
                        let widest = t.run.glyphs[lo..hi].iter().map(|g| g.advance);
                        min = widest.fold(min, f32::max);
                        (seg, seg_trail) = (0.0, 0.0);
                    }
                    ends = is_break;
                    pos = bp;
                }
            }
            Item::Open(c) => {
                end(&mut ends, &mut min, &mut seg, &mut seg_trail);
                let w = start_and_end(c, 0.0).0;
                seg += w;
                line += w;
            }
            // what closes stays with the content
            Item::Close(c) => {
                let w = start_and_end(c, 0.0).1;
                seg += w;
                line += w;
            }
            Item::Atomic(c, after, _) => {
                end(&mut ends, &mut min, &mut seg, &mut seg_trail);
                let (mn, mx) = intrinsic::outer_sizes(ctx, c);
                seg += if wraps(c) { mn } else { mx };
                seg_trail = 0.0;
                line += mx;
                line_trail = 0.0;
                ends = *after;
            }
            Item::Break(_) => {
                ends = false;
                max = max.max(line - line_trail);
                min = min.max(seg - seg_trail);
                line = 0.0;
                seg = 0.0;
                line_trail = 0.0;
                seg_trail = 0.0;
            }
            Item::Float(c) => {
                let (mn, mx) = intrinsic::outer_sizes(ctx, c);
                min = min.max(mn);
                line += mx;
            }
            Item::Abs(_) => {}
        }
    }
    min = min.max(seg - seg_trail);
    max = max.max(line - line_trail);
    (min, max.max(min))
}

#[derive(Clone, Copy, Debug)]
enum PieceKind {
    Text {
        item: usize,
        a: usize,
        b: usize,
    },
    Open {
        item: usize,
    },
    Close {
        item: usize,
    },
    Atomic {
        item: usize,
    },
    Abs {
        item: usize,
    },
    Break,
    /// Where a box without content is.
    Empty,
}

#[derive(Clone, Copy, Debug)]
struct Piece {
    kind: PieceKind,
    w: f32,
    x: f32,
    /// Extra space per justification opportunity.
    justify: f32,
    /// It ends with a soft hyphen that shows.
    hyphen: bool,
    /// `Open` and `Close`: the box has its left, or right, edge here.
    edge: bool,
}

impl Piece {
    fn new(kind: PieceKind, w: f32) -> Piece {
        Piece {
            kind,
            w,
            x: 0.0,
            justify: 0.0,
            hyphen: false,
            edge: true,
        }
    }
}

/// An open inline box during fragment building.
struct OpenBox {
    item: usize,
    frag: Fragment,
    /// Baseline shift of its content.
    shift: f32,
    font: FontInfo,
}

struct Lines<'c, 'a, 'f> {
    /// Some of the text runs from the right.
    bidi: bool,
    ctx: &'c Ctx<'a>,
    root: &'a LBox,
    items: Vec<Item<'a>>,
    atomics: Vec<Option<Laid>>,
    cw: f32,
    ch: Option<f32>,
    floats: &'f mut Floats,
    bx: f32,
    by: f32,
    /// Top of the current line (content-box coordinates).
    y: f32,
    line: Vec<Piece>,
    line_w: f32,
    seg: Vec<Piece>,
    seg_w: f32,
    seg_trail: f32,
    /// A line may end after the segment.
    ends: bool,
    left: f32,
    right: f32,
    started: bool,
    first_line: bool,
    /// Inline boxes open at the start of the next line (item indices).
    open: Vec<usize>,
    pending_floats: Vec<usize>,
    out: ContentOut,
    root_font: FontInfo,
    strut_h: f32,
    indent: f32,
}

impl<'c, 'a, 'f> Lines<'c, 'a, 'f> {
    /// Does the line hold text of the block itself, not only of inline
    /// boxes in it? A list item's marker counts, and so does a line break
    /// that is alone on its line.
    fn own_text(&self, pieces: &[Piece]) -> bool {
        let mut depth = self.open.len();
        let mut empty = true;
        for p in pieces {
            match p.kind {
                PieceKind::Open { .. } => depth += 1,
                PieceKind::Close { .. } => depth = depth.saturating_sub(1),
                PieceKind::Text { a, b, .. } if b > a => {
                    empty = false;
                    if depth == 0 {
                        return true;
                    }
                }
                PieceKind::Atomic { item } => {
                    let b = self.box_of(item);
                    if b.node.is_none() && b.marker.is_some() {
                        return true;
                    }
                    empty = false;
                }
                PieceKind::Break if empty => return true,
                _ => {}
            }
        }
        self.first_line && self.root.style.display == cs_css::style::Display::ListItem
    }

    fn start_line(&mut self) {
        if self.started {
            return;
        }
        let (l, r) = self
            .floats
            .band(self.by + self.y, self.strut_h, self.bx, self.bx + self.cw);
        self.left = l - self.bx;
        self.right = r - self.bx;
        self.started = true;
    }

    fn avail(&self) -> f32 {
        self.right - self.left - if self.first_line { self.indent } else { 0.0 }
    }

    fn line_has_content(&self) -> bool {
        self.line.iter().any(|p| match p.kind {
            PieceKind::Text { .. } | PieceKind::Atomic { .. } | PieceKind::Break => {
                p.w > 0.0 || matches!(p.kind, PieceKind::Atomic { .. } | PieceKind::Break)
            }
            _ => p.w > 0.0,
        })
    }

    fn seg_breakable(&self) -> bool {
        self.seg.iter().any(|p| {
            matches!(p.kind, PieceKind::Text { item, .. } if may_split(&self.text(item).b.style))
        })
    }

    fn text(&self, item: usize) -> &TextItem<'a> {
        match &self.items[item] {
            Item::Text(t) => t,
            _ => unreachable!("not a text item"),
        }
    }

    fn box_of(&self, item: usize) -> &'a LBox {
        match self.items[item] {
            Item::Open(b)
            | Item::Close(b)
            | Item::Atomic(b, ..)
            | Item::Break(b)
            | Item::Float(b)
            | Item::Abs(b) => b,
            Item::Text(ref t) => t.b,
        }
    }

    /// Move the pending segment onto the line, breaking first if needed.
    fn commit(&mut self) {
        if self.seg.is_empty() {
            return;
        }
        self.start_line();
        let need = self.seg_w - self.seg_trail;
        if self.line_w + need > self.avail() + 0.01 && self.line_has_content() {
            self.finish_line(false);
            self.start_line();
        }
        // an empty line next to floats: move down until the segment fits
        let mut guard = 0;
        while !self.line_has_content()
            && need > self.avail() + 0.01
            && self
                .floats
                .intrudes(self.by + self.y, self.strut_h, self.bx, self.bx + self.cw)
            && guard < 100
        {
            guard += 1;
            match self.floats.next_bottom(self.by + self.y) {
                Some(ny) => {
                    self.y = ny - self.by;
                    self.started = false;
                    self.start_line();
                }
                None => break,
            }
        }
        // emergency break inside an over-long word
        if !self.line_has_content() && need > self.avail() + 0.01 && self.seg_breakable() {
            self.split_segment();
            return;
        }
        let seg = std::mem::take(&mut self.seg);
        self.line.extend(seg);
        self.line_w += self.seg_w;
        self.seg_w = 0.0;
        self.seg_trail = 0.0;
    }

    /// overflow-wrap: break-word — place the segment character by character.
    fn split_segment(&mut self) {
        let seg = std::mem::take(&mut self.seg);
        self.seg_w = 0.0;
        self.seg_trail = 0.0;
        for p in seg {
            match p.kind {
                PieceKind::Text { item, a, b } => {
                    let mut start = a;
                    while start < b {
                        let t = self.text(item);
                        let avail = (self.avail() - self.line_w).max(0.0);
                        // longest prefix that fits (at least one character)
                        let mut end = start;
                        for (off, ch) in t.text[start..b].char_indices() {
                            let e = start + off + ch.len_utf8();
                            // not inside a ligature or before a mark
                            if e < b && !t.starts_cluster(e) {
                                continue;
                            }
                            if t.width(start, e) > avail && end > start {
                                break;
                            }
                            end = e;
                            if t.width(start, e) > avail {
                                break;
                            }
                        }
                        let w = t.width(start, end);
                        self.line.push(Piece::new(
                            PieceKind::Text {
                                item,
                                a: start,
                                b: end,
                            },
                            w,
                        ));
                        self.line_w += w;
                        start = end;
                        if start < b {
                            self.finish_line(false);
                            self.start_line();
                        }
                    }
                }
                _ => {
                    self.line_w += p.w;
                    self.line.push(p);
                }
            }
        }
    }

    fn push_seg(&mut self, p: Piece) {
        self.seg_w += p.w;
        self.seg.push(p);
    }

    /// Commit the segment if a line may end after it.
    fn end_segment(&mut self) {
        if std::mem::take(&mut self.ends) {
            self.commit();
        }
    }

    fn run(&mut self) {
        for i in 0..self.items.len() {
            // what closes after a break opportunity stays with the content
            if !matches!(self.items[i], Item::Close(_)) {
                self.end_segment();
            }
            match &self.items[i] {
                Item::Text(t) => {
                    let len = t.text.len();
                    let breaks = t.breaks.clone();
                    let mut pos = 0;
                    let mut bi = 0;
                    while pos < len {
                        let (bp, is_break) = match breaks.get(bi) {
                            Some(&bp) => (bp, true),
                            None => (len, false),
                        };
                        bi += 1;
                        if bp <= pos {
                            continue;
                        }
                        self.end_segment();
                        let t = self.text(i);
                        let w = t.width(pos, bp);
                        let trail = t.trail(pos, bp);
                        self.push_seg(Piece::new(
                            PieceKind::Text {
                                item: i,
                                a: pos,
                                b: bp,
                            },
                            w,
                        ));
                        self.seg_trail = trail;
                        self.ends = is_break;
                        pos = bp;
                    }
                }
                Item::Open(b) => {
                    let w = start_and_end(b, self.cw).0;
                    self.push_seg(Piece::new(PieceKind::Open { item: i }, w));
                    self.seg_trail = 0.0;
                }
                Item::Close(b) => {
                    let w = start_and_end(b, self.cw).1;
                    self.push_seg(Piece::new(PieceKind::Close { item: i }, w));
                }
                Item::Atomic(_, after, _) => {
                    let after = *after;
                    let w = self.atomics[i].as_ref().map(|l| l.outer_w()).unwrap_or(0.0);
                    self.push_seg(Piece::new(PieceKind::Atomic { item: i }, w));
                    self.seg_trail = 0.0;
                    self.ends = after;
                }
                Item::Break(_) => {
                    self.commit();
                    self.start_line();
                    self.line.push(Piece::new(PieceKind::Break, 0.0));
                    self.finish_line(true);
                }
                Item::Float(b) => {
                    let b = *b;
                    self.float(i, b);
                }
                Item::Abs(_) => {
                    self.push_seg(Piece::new(PieceKind::Abs { item: i }, 0.0));
                }
            }
        }
        self.commit();
        if !self.line.is_empty() {
            self.finish_line(true);
        }
        self.place_pending_floats();
    }

    fn float(&mut self, i: usize, b: &'a LBox) {
        self.start_line();
        // fits on the current line?
        let (mn, mx) = intrinsic::outer_sizes(self.ctx, b);
        let est = mx.min(self.cw).max(mn);
        let used = self.line_w + self.seg_w;
        if used == 0.0 || used + est <= self.avail() + 0.01 {
            let f = block::place_float(
                self.ctx,
                b,
                self.cw,
                self.ch,
                self.floats,
                self.bx,
                self.by,
                self.y,
            );
            self.out.children.push(f);
            self.started = false;
            self.start_line();
        } else {
            self.pending_floats.push(i);
        }
    }

    fn place_pending_floats(&mut self) {
        for i in std::mem::take(&mut self.pending_floats) {
            let b = self.box_of(i);
            let f = block::place_float(
                self.ctx,
                b,
                self.cw,
                self.ch,
                self.floats,
                self.bx,
                self.by,
                self.y,
            );
            self.out.children.push(f);
        }
    }

    /// Baseline shift of an inline box relative to its parent.
    fn va_shift(s: &ComputedStyle, fi: &FontInfo, parent: &FontInfo) -> f32 {
        let pfs = parent.spec.size;
        match &s.vertical_align {
            VerticalAlign::Baseline | VerticalAlign::Top | VerticalAlign::Bottom => 0.0,
            VerticalAlign::Sub => pfs / 5.0 + 1.0,
            VerticalAlign::Super => -(pfs / 3.0 + 1.0),
            VerticalAlign::Length(l) => -l.resolve(line_height(s, fi)),
            VerticalAlign::Middle => -parent.m.x_height / 2.0 + (fi.m.ascent - fi.m.descent) / 2.0,
            VerticalAlign::TextTop => fi.m.ascent - parent.m.ascent,
            VerticalAlign::TextBottom => parent.m.descent - fi.m.descent,
        }
    }

    /// Baseline of an atomic inline, from its margin-box top.
    fn atomic_baseline(&self, b: &LBox, laid: &Laid) -> f32 {
        let s = &b.style;
        let from_border = match &b.kind {
            BoxKind::Block(_) if s.last_baseline == Some(true) => laid.last_baseline,
            BoxKind::Block(_) if s.last_baseline == Some(false) => laid.first_baseline,
            BoxKind::Block(BlockKind::Flex | BlockKind::Grid | BlockKind::Table) => {
                laid.first_baseline
            }
            BoxKind::Block(_) => {
                if s.overflow_x == Overflow::Visible && s.overflow_y == Overflow::Visible {
                    laid.inline_baseline
                } else {
                    None
                }
            }
            // a checkbox or radio sits on the baseline with its border box
            // (its margins hang below it)
            BoxKind::Control(crate::Control::Checkbox(_) | crate::Control::Radio(_)) => {
                Some(laid.frag.rect.h)
            }
            // a text area and a progress bar have no text baseline: the
            // bottom margin edge
            BoxKind::Control(
                crate::Control::TextArea(_)
                | crate::Control::Progress(_)
                | crate::Control::Meter(..)
                | crate::Control::Range(_),
            ) => None,
            // inline math sits on its math baseline
            BoxKind::Math => {
                let m = crate::block::math_out(self.ctx, b);
                Some(laid.frag.border[0] + laid.frag.padding[0] + m.asc)
            }
            BoxKind::Control(_) => {
                let fi = self.ctx.font(s);
                let inner = laid.frag.rect.h
                    - laid.frag.border[0]
                    - laid.frag.border[2]
                    - laid.frag.padding[0]
                    - laid.frag.padding[2];
                Some(
                    laid.frag.border[0]
                        + laid.frag.padding[0]
                        + leading_above(inner, &fi)
                        + fi.m.ascent,
                )
            }
            _ => None,
        };
        match from_border {
            Some(v) => laid.margin[0] + v,
            None => laid.outer_h(),
        }
    }

    fn finish_line(&mut self, last: bool) {
        self.start_line();
        let mut pieces = std::mem::take(&mut self.line);
        self.line_w = 0.0;
        // trailing spaces hang, and a soft hyphen shows
        for k in (0..pieces.len()).rev() {
            match pieces[k].kind {
                PieceKind::Text { item, a, b } => {
                    let t = self.text(item);
                    if let Some(h) = t.hyphen_at(b).filter(|_| !last) {
                        pieces[k].w += h.width;
                        pieces[k].hyphen = true;
                        break;
                    }
                    let e = t.trim_end(a, b);
                    if e < b {
                        pieces[k].kind = PieceKind::Text { item, a, b: e };
                        pieces[k].w = t.width(a, e);
                    }
                    if e > a {
                        break;
                    }
                }
                PieceKind::Close { .. } | PieceKind::Abs { .. } | PieceKind::Break => continue,
                _ => break,
            }
        }
        // text without a break in it is one fragment
        pieces.dedup_by(|p, last| match (p.kind, &mut last.kind) {
            (
                PieceKind::Text { item, a, b },
                PieceKind::Text {
                    item: i, b: end, ..
                },
            ) if item == *i && a == *end => {
                *end = b;
                last.w += p.w;
                last.hyphen = p.hyphen;
                true
            }
            _ => false,
        });
        let has_content = pieces.iter().any(|p| match p.kind {
            PieceKind::Text { a, b, .. } => b > a,
            PieceKind::Atomic { .. } | PieceKind::Break => true,
            PieceKind::Open { .. } | PieceKind::Close { .. } => p.w > 0.0,
            PieceKind::Abs { .. } | PieceKind::Empty => false,
        });
        let mut indent = if self.first_line { self.indent } else { 0.0 };
        if !has_content {
            // no line box: only keep the inline-box nesting and placeholders
            for p in &pieces {
                match p.kind {
                    PieceKind::Open { item } => self.open.push(item),
                    PieceKind::Close { item } => {
                        let b = self.box_of(item);
                        if let Some(pos) = self
                            .open
                            .iter()
                            .rposition(|&o| std::ptr::eq(self.box_of(o), b))
                        {
                            self.open.remove(pos);
                        }
                    }
                    PieceKind::Abs { item } => {
                        let cb = self.positioned_cb(&[]);
                        let rtl = self.root.style.rtl;
                        let x = if rtl {
                            self.right - indent
                        } else {
                            self.left + indent
                        };
                        let b = self.box_of(item);
                        let ph = self.ctx.defer_abs(b, cb, (x, self.y), rtl);
                        self.out.children.push(ph);
                    }
                    _ => {}
                }
            }
            self.started = false;
            self.place_pending_floats();
            return;
        }

        // text of both directions: every part of a box has its own ends, so
        // none is open before the line or after it
        let mut next_open = None;
        if self.bidi {
            pieces = self.reorder(pieces);
            next_open = Some(std::mem::take(&mut self.open));
        }

        // ---- horizontal placement ----
        let avail = self.right - self.left - indent;
        let used: f32 = pieces.iter().map(|p| p.w).sum();
        let s = &self.root.style;
        let mut align = s.text_align.of_lines();
        // spaces are whole cells in text mode
        let on_grid = self.root_font.grid_line.is_some();
        if align == TextAlign::Justify && (last || on_grid) {
            align = if s.text_align_last_end != s.rtl {
                TextAlign::Right
            } else {
                TextAlign::Left
            };
        }
        let free = avail - used;
        if s.rtl {
            // the line starts at the other side, and too long a one goes
            // past this one
            indent = free.min(0.0);
        }
        let mut x = self.left + indent;
        match align {
            TextAlign::Right if free > 0.0 => x += free,
            TextAlign::Center if free > 0.0 => x += free / 2.0,
            TextAlign::Justify if free > 0.0 => {
                let count: usize = pieces
                    .iter()
                    .map(|p| match p.kind {
                        PieceKind::Text { item, a, b } => {
                            self.text(item).text[a..b].matches(' ').count()
                        }
                        _ => 0,
                    })
                    .sum();
                if count > 0 {
                    let per = free / count as f32;
                    for p in pieces.iter_mut() {
                        if let PieceKind::Text { item, a, b } = p.kind {
                            let n = match &self.items[item] {
                                Item::Text(t) => t.text[a..b].matches(' ').count(),
                                _ => 0,
                            };
                            p.justify = per;
                            p.w += per * n as f32;
                        }
                    }
                }
            }
            _ => {}
        }
        for p in pieces.iter_mut() {
            p.x = x;
            x += p.w;
        }
        let line_end = x;

        // ---- vertical metrics ----
        let rf = self.root_font.clone();
        let rl = line_height(s, &rf);
        let hl = leading_above(rl, &rf);
        let mut top = -(rf.m.ascent + hl);
        let mut bottom = rl - rf.m.ascent - hl;
        // quirks: a line without text of its own is as high as what is in it
        // (in text mode every line is a terminal row)
        let quirk = self.ctx.doc.quirks || self.ctx.doc.limited_quirks;
        if quirk && !on_grid && !self.own_text(&pieces) {
            (top, bottom) = (0.0, 0.0);
        }
        // shift stack: (item, shift, font)
        let mut stack: Vec<(usize, f32, FontInfo)> = Vec::new();
        let replay = self.open.clone();
        for &item in &replay {
            let b = self.box_of(item);
            let fi = self.ctx.font(&b.style);
            let (ps, pf) = stack
                .last()
                .map(|(_, s, f)| (*s, f.clone()))
                .unwrap_or((0.0, rf.clone()));
            stack.push((item, ps + Self::va_shift(&b.style, &fi, &pf), fi));
        }
        let mut tops: Vec<f32> = vec![0.0; pieces.len()];
        let mut shifts: Vec<f32> = vec![0.0; pieces.len()];
        let mut deferred: Vec<(usize, bool, f32)> = Vec::new();
        for (k, p) in pieces.iter().enumerate() {
            let (ps, pf) = stack
                .last()
                .map(|(_, s, f)| (*s, f.clone()))
                .unwrap_or((0.0, rf.clone()));
            match p.kind {
                PieceKind::Open { item } => {
                    let b = self.box_of(item);
                    let fi = self.ctx.font(&b.style);
                    let sh = ps + Self::va_shift(&b.style, &fi, &pf);
                    shifts[k] = sh;
                    // the inline box's own strut
                    let l = line_height(&b.style, &fi);
                    let h = leading_above(l, &fi);
                    if p.w > 0.0 || b.style.border_width.iter().any(|w| *w > 0.0) {
                        top = top.min(sh - fi.m.ascent - h);
                        bottom = bottom.max(sh + l - fi.m.ascent - h);
                    }
                    stack.push((item, sh, fi));
                }
                PieceKind::Close { .. } => {
                    stack.pop();
                }
                PieceKind::Text { item, a, b } => {
                    if b <= a {
                        continue;
                    }
                    let t = self.text(item);
                    let fi = &t.font;
                    let l = line_height(&t.b.style, fi);
                    let h = leading_above(l, fi);
                    shifts[k] = ps;
                    top = top.min(ps - fi.m.ascent - h);
                    bottom = bottom.max(ps + l - fi.m.ascent - h);
                    if t.b.style.line_height == LineHeight::Normal {
                        let used = |o: &&OtherFont| o.range.start < b && a < o.range.end;
                        for o in t.run.others.iter().filter(used) {
                            top = top.min(ps - o.above);
                            bottom = bottom.max(ps + o.below);
                        }
                    }
                }
                PieceKind::Atomic { item } => {
                    let b = self.box_of(item);
                    let Some(laid) = self.atomics[item].as_ref() else {
                        continue;
                    };
                    let hgt = laid.outer_h();
                    let bl = self.atomic_baseline(b, laid);
                    let t = match &b.style.vertical_align {
                        VerticalAlign::Top => {
                            deferred.push((k, true, hgt));
                            continue;
                        }
                        VerticalAlign::Bottom => {
                            deferred.push((k, false, hgt));
                            continue;
                        }
                        VerticalAlign::Middle => ps - pf.m.x_height / 2.0 - hgt / 2.0,
                        VerticalAlign::TextTop => ps - pf.m.ascent,
                        VerticalAlign::TextBottom => ps + pf.m.descent - hgt,
                        VerticalAlign::Sub => ps + pf.spec.size / 5.0 + 1.0 - bl,
                        VerticalAlign::Super => ps - (pf.spec.size / 3.0 + 1.0) - bl,
                        VerticalAlign::Length(l) => {
                            ps - l.resolve(line_height(&b.style, &self.ctx.font(&b.style))) - bl
                        }
                        VerticalAlign::Baseline => ps - bl,
                    };
                    tops[k] = t;
                    top = top.min(t);
                    bottom = bottom.max(t + hgt);
                }
                _ => {}
            }
        }
        for &(_, _, hgt) in &deferred {
            if hgt > bottom - top {
                bottom = top + hgt;
            }
        }
        for &(k, at_top, hgt) in &deferred {
            tops[k] = if at_top { top } else { bottom - hgt };
        }
        let line_top = self.y;
        let baseline = line_top - top;
        let height = bottom - top;

        // ---- fragments ----
        let mut stack: Vec<OpenBox> = Vec::new();
        let mut line_frags: Vec<Fragment> = Vec::new();
        let replay = std::mem::take(&mut self.open);
        for &item in &replay {
            let b = self.box_of(item);
            let fi = self.ctx.font(&b.style);
            let (ps, pf) = stack
                .last()
                .map(|o| (o.shift, o.font.clone()))
                .unwrap_or((0.0, rf.clone()));
            let sh = ps + Self::va_shift(&b.style, &fi, &pf);
            let mut f = self.inline_frag(b, &fi, self.left + indent, baseline + sh);
            f.border[3] = 0.0;
            f.padding[3] = 0.0;
            stack.push(OpenBox {
                item,
                frag: f,
                shift: sh,
                font: fi,
            });
        }
        fn add(stack: &mut [OpenBox], line_frags: &mut Vec<Fragment>, mut f: Fragment) {
            if let Some(top) = stack.last_mut() {
                let (ox, oy) = (top.frag.rect.x, top.frag.rect.y);
                shift(&mut f, -ox, -oy);
                top.frag.children.push(f);
            } else {
                line_frags.push(f);
            }
        }
        for (k, p) in pieces.iter().enumerate() {
            match p.kind {
                PieceKind::Open { item } => {
                    let b = self.box_of(item);
                    let fi = self.ctx.font(&b.style);
                    let ml = b.style.margin[3].resolve(self.cw).unwrap_or(0.0);
                    let ml = if p.edge { ml } else { 0.0 };
                    let mut f = self.inline_frag(b, &fi, p.x + ml, baseline + shifts[k]);
                    if !p.edge {
                        (f.border[3], f.padding[3]) = (0.0, 0.0);
                    }
                    stack.push(OpenBox {
                        item,
                        frag: f,
                        shift: shifts[k],
                        font: fi,
                    });
                }
                PieceKind::Close { item } => {
                    let closing = self.box_of(item);
                    let Some(pos) = stack
                        .iter()
                        .rposition(|o| std::ptr::eq(self.box_of(o.item), closing))
                    else {
                        continue;
                    };
                    // close anything opened after it (mis-nesting can't happen, but be safe)
                    while stack.len() > pos {
                        let mut o = stack.pop().unwrap();
                        let b = self.box_of(o.item);
                        if !p.edge {
                            (o.frag.border[1], o.frag.padding[1]) = (0.0, 0.0);
                        }
                        let end = if std::ptr::eq(b, closing) && p.edge {
                            let mr = b.style.margin[1].resolve(self.cw).unwrap_or(0.0);
                            p.x + p.w - mr
                        } else {
                            p.x
                        };
                        o.frag.rect.w = (end - o.frag.rect.x).max(0.0);
                        let (dx, dy) = block::rel_offset(&b.style, self.cw, self.ch);
                        shift(&mut o.frag, dx, dy);
                        add(&mut stack, &mut line_frags, o.frag);
                    }
                }
                PieceKind::Text { item, a, b } => {
                    if b <= a {
                        continue;
                    }
                    let f = self.text_frag(item, a, b, p, baseline + shifts[k]);
                    add(&mut stack, &mut line_frags, f);
                }
                PieceKind::Atomic { item } => {
                    let b = self.box_of(item);
                    let Some(laid) = self.atomics[item].take() else {
                        continue;
                    };
                    let mut f = laid.frag;
                    let (dx, dy) = block::rel_offset(&b.style, self.cw, self.ch);
                    f.rect.x = p.x + laid.margin[3] + dx;
                    f.rect.y = baseline + tops[k] + laid.margin[0] + dy;
                    add(&mut stack, &mut line_frags, f);
                }
                PieceKind::Abs { item } => {
                    let cb = self.positioned_cb(&stack);
                    let ph = self.ctx.defer_abs(
                        self.box_of(item),
                        cb,
                        (p.x, line_top),
                        self.root.style.rtl,
                    );
                    add(&mut stack, &mut line_frags, ph);
                }
                PieceKind::Break | PieceKind::Empty => {}
            }
        }
        // boxes continuing on the next line
        let mut cont = Vec::new();
        while let Some(mut o) = stack.pop() {
            cont.push(o.item);
            o.frag.rect.w = (line_end - o.frag.rect.x).max(0.0);
            o.frag.border[1] = 0.0;
            o.frag.padding[1] = 0.0;
            let b = self.box_of(o.item);
            let (dx, dy) = block::rel_offset(&b.style, self.cw, self.ch);
            shift(&mut o.frag, dx, dy);
            add(&mut stack, &mut line_frags, o.frag);
        }
        cont.reverse();
        self.open = next_open.unwrap_or(cont);
        if s.text_overflow_ellipsis
            && s.overflow_x != Overflow::Visible
            && if s.rtl {
                indent < -0.01
            } else {
                line_end > self.right + 0.01
            }
        {
            let all = 0..line_frags.len();
            ellipsis::end_line(
                self.ctx,
                self.root.node,
                s,
                &mut line_frags,
                all,
                (self.left, self.right),
                baseline,
            );
        }
        if self.ctx.lines.get() > 0 {
            let at = self.out.children.len();
            self.out.lines.push(Line {
                top: line_top,
                bottom: line_top + height,
                baseline,
                right: self.right,
                kids: at..at + line_frags.len(),
            });
        }
        self.out.children.extend(line_frags);
        if self.out.first_baseline.is_none() {
            self.out.first_baseline = Some(baseline);
        }
        self.out.last_baseline = Some(baseline);
        self.out.inline_baseline = Some(baseline);
        self.out.empty = false;
        self.y = line_top + height;
        self.started = false;
        self.first_line = false;
        self.place_pending_floats();
    }

    /// The containing block for an absolutely positioned box inside the
    /// given open inline boxes.
    fn positioned_cb(&self, stack: &[OpenBox]) -> Option<NodeId> {
        for o in stack.iter().rev() {
            let b = self.box_of(o.item);
            if b.style.position != Position::Static {
                if let Some(n) = b.node {
                    return Some(n);
                }
            }
        }
        for &item in self.open.iter().rev() {
            let b = self.box_of(item);
            if b.style.position != Position::Static {
                if let Some(n) = b.node {
                    return Some(n);
                }
            }
        }
        self.ctx.nearest_positioned()
    }

    fn inline_frag(&self, b: &LBox, fi: &FontInfo, x: f32, baseline: f32) -> Fragment {
        let s = &b.style;
        let pad = block::padding(s, self.cw);
        let bor = s.border_width;
        let y = baseline - fi.m.ascent - pad[0] - bor[0];
        let h = fi.m.ascent + fi.m.descent + pad[0] + pad[2] + bor[0] + bor[2];
        let mut f = Fragment::new(
            b.node,
            s.clone(),
            FragKind::InlineBox,
            Rect::new(x, y, 0.0, h),
        );
        f.border = bor;
        f.padding = pad;
        f.positioned = s.position != Position::Static;
        f.sticky = crate::sticky::Sticky::of(s, self.cw);
        if s.border_style.iter().all(|st| *st == BorderStyle::None) {
            f.border = [0.0; 4];
        }
        f
    }

    fn text_frag(&self, item: usize, a: usize, b: usize, p: &Piece, baseline: f32) -> Fragment {
        let t = self.text(item);
        let x0 = t.x_at(a);
        let lo = t.run.glyphs.partition_point(|g| g.cluster < a);
        let hi = t.run.glyphs.partition_point(|g| g.cluster < b);
        cs_mem::check_grow((hi - lo).saturating_mul(std::mem::size_of::<cs_font::ShapedGlyph>()));
        let mut glyphs = t.run.glyphs[lo..hi].to_vec();
        let mut extra = 0.0;
        for g in glyphs.iter_mut() {
            g.x = g.x - x0 + extra;
            if p.justify != 0.0 && t.text[g.cluster..].starts_with(' ') {
                extra += p.justify;
                g.advance += p.justify;
            }
        }
        if let Some(h) = t.hyphen_at(b).filter(|_| p.hyphen) {
            let x = p.w - h.width;
            glyphs.extend(h.glyphs.iter().map(|g| ShapedGlyph {
                x: g.x + x,
                cluster: b - '\u{AD}'.len_utf8(),
                ..*g
            }));
        }
        let mut run = ShapedRun {
            glyphs,
            width: p.w,
            rtl: t.run.rtl,
            others: Vec::new(),
        };
        run.mirror();
        let fi = &t.font;
        let rect = Rect::new(p.x, baseline - fi.m.ascent, p.w, fi.m.ascent + fi.m.descent);
        Fragment::new(
            t.b.node,
            t.b.style.clone(),
            FragKind::Text {
                run,
                font: fi.spec.clone(),
                baseline,
                text: t.text[a..b].to_string(),
                deco: t.deco,
                text_node: t.dom,
                before: match a {
                    0 => t.before,
                    _ => t.text[..a].ends_with(' ').then_some(' '),
                },
            },
            rect,
        )
    }
}

/// Lay out the inline content of `b` in a content box `cw` wide whose
/// origin is at (`bx`, `by`) in the BFC.
#[inline(never)]
pub(crate) fn layout<'a>(
    ctx: &Ctx<'a>,
    b: &'a LBox,
    cw: f32,
    ch: Option<f32>,
    floats: &mut Floats,
    bx: f32,
    by: f32,
) -> ContentOut {
    let items = collect(ctx, b);
    let mut out = ContentOut {
        empty: true,
        ..Default::default()
    };
    if items.is_empty() {
        return out;
    }
    // lay out atomic inlines up front (their size doesn't depend on the line)
    let mut atomics: Vec<Option<Laid>> = Vec::with_capacity(items.len());
    for it in &items {
        atomics.push(match it {
            Item::Atomic(a, ..) => {
                let mut c = Constraints::new(cw, ch, WidthMode::Shrink(cw));
                c.bfc_root = true;
                Some(block::layout_box(ctx, a, &c, None, false))
            }
            _ => None,
        });
    }
    let root_font = ctx.font(&b.style);
    let strut_h = line_height(&b.style, &root_font);
    let indent = b.style.text_indent.resolve(cw);
    // is there anything to put in another order?
    let bidi = b.style.rtl
        || items.iter().any(|i| match i {
            Item::Text(t) => t.level > 0,
            Item::Atomic(_, _, level) => *level > 0,
            _ => false,
        });
    let mut lines = Lines {
        bidi,
        ctx,
        root: b,
        items,
        atomics,
        cw,
        ch,
        floats,
        bx,
        by,
        y: 0.0,
        line: Vec::new(),
        line_w: 0.0,
        seg: Vec::new(),
        seg_w: 0.0,
        seg_trail: 0.0,
        ends: false,
        left: 0.0,
        right: cw,
        started: false,
        first_line: true,
        open: Vec::new(),
        pending_floats: Vec::new(),
        out: std::mem::take(&mut out),
        root_font,
        strut_h,
        indent,
    };
    lines.run();
    let mut out = lines.out;
    out.height = if out.empty { 0.0 } else { lines.y };
    out
}
