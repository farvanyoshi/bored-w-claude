//! SVG `text`: characters from the `text` element and its `tspan` (and
//! `a`) descendants, white space collapsed as SVG does by default (newlines
//! removed, tabs made spaces, runs of spaces made one, leading and trailing
//! space dropped), placed by the `x`, `y`, `dx` and `dy` lists (the i-th
//! value of an element's list goes to its i-th character; an inner
//! element's value wins), shaped with cs-font, shifted per text chunk by
//! `text-anchor`, and turned into the glyphs' outlines in user space (the
//! fill and stroke then draw like a path's). `letter-spacing` and
//! `word-spacing` apply; a synthesized italic slants the outline.
//!
//! Not supported: `textPath`, `textLength`, `rotate`, vertical text,
//! `dominant-baseline`/`alignment-baseline` (the baseline is the
//! alphabetic one), bidirectional reordering.

use std::collections::HashMap;
use std::sync::Arc;

use cs_css::style::TextAnchor;
use cs_css::{ComputedStyle, StyleMap};
use cs_dom::{Document, Namespace, NodeData, NodeId};
use cs_font::{FontDb, GlyphBitmap, Synthesis};

use super::model::Bounds;
use super::path::{self, Seg, Subpath};
use super::{length, reinherit};

/// Characters one `text` element may hold, at most.
pub const MAX_CHARS: usize = 10_000;
/// Nesting depth of `tspan`s followed.
const MAX_NEST: usize = 32;
/// Points the outlines of one `text` element may flatten to.
const MAX_POINTS: usize = 400_000;
/// Colour glyphs are at most so big (px per em) before they are scaled.
const MAX_PICTURE: f64 = 512.0;

/// Glyph outlines drawn with one style, in user space.
pub struct TextRun {
    pub style: Arc<ComputedStyle>,
    pub subs: Vec<Subpath>,
    /// Colour glyphs and where they go.
    pub pictures: Vec<(Arc<GlyphBitmap>, Bounds)>,
}

#[derive(Clone, Copy)]
struct Ch {
    c: char,
    style: usize,
    x: Option<f64>,
    y: Option<f64>,
    dx: f64,
    dy: f64,
}

/// An element's position lists over its characters `start..end`.
struct Span {
    start: usize,
    end: usize,
    node: NodeId,
    style: usize,
}

struct Collect<'a> {
    doc: &'a Document,
    styles: &'a StyleMap,
    chars: Vec<Ch>,
    /// Effective styles, by index.
    st: Vec<Arc<ComputedStyle>>,
    spans: Vec<Span>,
    /// The last character kept was a space (or there is none yet).
    space: bool,
}

impl Collect<'_> {
    /// Add the characters of `el` (whose effective style is `st[s]`, and
    /// whose style in the document is `orig`).
    fn element(&mut self, el: NodeId, s: usize, orig: &Arc<ComputedStyle>, depth: usize) {
        let span = self.spans.len();
        self.spans.push(Span {
            start: self.chars.len(),
            end: self.chars.len(),
            node: el,
            style: s,
        });
        for c in self.doc.children(el) {
            if self.chars.len() >= MAX_CHARS {
                break;
            }
            match &self.doc.node(c).data {
                NodeData::Text(t) => {
                    for ch in t.chars() {
                        let ch = match ch {
                            '\n' | '\r' => continue,
                            '\t' => ' ',
                            c => c,
                        };
                        if ch == ' ' && self.space {
                            continue;
                        }
                        self.space = ch == ' ';
                        if self.chars.len() < MAX_CHARS {
                            self.chars.push(Ch {
                                c: ch,
                                style: s,
                                x: None,
                                y: None,
                                dx: 0.0,
                                dy: 0.0,
                            });
                        }
                    }
                }
                NodeData::Element(e)
                    if e.ns == Namespace::Svg
                        && matches!(e.name.as_str(), "tspan" | "a")
                        && depth < MAX_NEST =>
                {
                    let Some(own) = self.styles.get_svg(c) else {
                        continue;
                    };
                    if own.display == cs_css::style::Display::None {
                        continue;
                    }
                    let eff = if Arc::ptr_eq(orig, &self.st[s]) {
                        own.clone()
                    } else {
                        Arc::new(reinherit(own, orig, &self.st[s]))
                    };
                    self.st.push(eff);
                    let i = self.st.len() - 1;
                    let own = own.clone();
                    self.element(c, i, &own, depth + 1);
                }
                _ => {}
            }
        }
        self.spans[span].end = self.chars.len();
    }
}

/// The values of a position list (`x="10 20 30%"`).
fn lengths(v: &str, pct: f64, font: f64) -> Vec<f64> {
    v.split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .take(MAX_CHARS)
        .map_while(|s| length(s, pct, font))
        .collect()
}

/// The quadratic outline of a glyph as path segments in user space: font
/// units (y up) scaled by `k`, flipped, and placed at `(ox, oy)`; `slant`
/// shears it (synthesized italic).
pub fn glyph_segs(o: &cs_font::ttf::Outline, k: f64, ox: f64, oy: f64, slant: f64) -> Vec<Seg> {
    let map = |p: &cs_font::ttf::Point| {
        let (x, y) = (p.x as f64, p.y as f64);
        (ox + (x + y * slant) * k, oy - y * k)
    };
    let mut segs = Vec::new();
    for c in &o.contours {
        if c.is_empty() {
            continue;
        }
        // start at an on-curve point (or between two off-curve ones)
        let n = c.len();
        let start = c.iter().position(|p| p.on);
        let (s, order): ((f64, f64), Vec<usize>) = match start {
            Some(i) => (map(&c[i]), (1..=n).map(|k| (i + k) % n).collect()),
            None => {
                let (a, b) = (map(&c[n - 1]), map(&c[0]));
                (((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0), (0..n).collect())
            }
        };
        segs.push(Seg::Move(s.0, s.1));
        let mut ctrl: Option<(f64, f64)> = None;
        let mut pts: Vec<(bool, (f64, f64))> =
            order.iter().map(|&i| (c[i].on, map(&c[i]))).collect();
        if start.is_none() {
            pts.push((true, s));
        }
        for (on, p) in pts {
            match (on, ctrl) {
                (true, None) => segs.push(Seg::Line(p.0, p.1)),
                (true, Some(q)) => {
                    segs.push(Seg::Quad(q.0, q.1, p.0, p.1));
                    ctrl = None;
                }
                (false, None) => ctrl = Some(p),
                (false, Some(q)) => {
                    let m = ((q.0 + p.0) / 2.0, (q.1 + p.1) / 2.0);
                    segs.push(Seg::Quad(q.0, q.1, m.0, m.1));
                    ctrl = Some(p);
                }
            }
        }
        if let Some(q) = ctrl {
            segs.push(Seg::Quad(q.0, q.1, s.0, s.1));
        }
        segs.push(Seg::Close);
    }
    segs
}

/// Lay out the `text` element `el`, drawn with the effective style
/// `style`, in a viewport of `vp` user units, cutting curves for a
/// user-to-device `scale`, into at most `max_points` points. Runs come in
/// drawing order.
#[allow(clippy::too_many_arguments)]
pub fn layout(
    doc: &Document,
    styles: &StyleMap,
    fonts: &FontDb,
    el: NodeId,
    style: &Arc<ComputedStyle>,
    vp: (f64, f64),
    scale: f64,
    max_points: usize,
) -> Vec<TextRun> {
    let max_points = max_points.min(MAX_POINTS);
    let orig = styles.get_svg(el).cloned().unwrap_or_else(|| style.clone());
    let mut col = Collect {
        doc,
        styles,
        chars: Vec::new(),
        st: vec![style.clone()],
        spans: Vec::new(),
        space: true,
    };
    col.element(el, 0, &orig, 0);
    let Collect {
        mut chars,
        st,
        spans,
        ..
    } = col;
    if chars.last().is_some_and(|c| c.c == ' ') {
        chars.pop();
    }
    if chars.is_empty() {
        return Vec::new();
    }
    // position lists, outer elements first so inner ones win
    for sp in &spans {
        let font = st[sp.style].font_size as f64;
        let end = sp.end.min(chars.len());
        if sp.start >= end {
            continue;
        }
        let range = &mut chars[sp.start..end];
        let list = |n: &str, pct: f64| {
            doc.attr(sp.node, n)
                .map(|v| lengths(v, pct, font))
                .unwrap_or_default()
        };
        for (c, v) in range.iter_mut().zip(list("x", vp.0)) {
            c.x = Some(v);
        }
        for (c, v) in range.iter_mut().zip(list("y", vp.1)) {
            c.y = Some(v);
        }
        for (c, v) in range.iter_mut().zip(list("dx", vp.0)) {
            c.dx = v;
        }
        for (c, v) in range.iter_mut().zip(list("dy", vp.1)) {
            c.dy = v;
        }
    }

    // glyphs: (style, face, gid, x, y, font size, synthesis)
    struct G {
        style: usize,
        face: usize,
        gid: u16,
        x: f64,
        y: f64,
        size: f64,
        synth: Synthesis,
    }
    let mut glyphs: Vec<G> = Vec::new();
    // chunks: (first glyph, anchor, start x, end x)
    let mut chunks: Vec<(usize, TextAnchor, f64, f64)> = Vec::new();
    let (mut px, mut py) = (0.0f64, 0.0f64);
    let mut i = 0;
    while i < chars.len() {
        let first = chars[i];
        if first.x.is_some() || chunks.is_empty() {
            if let Some(c) = chunks.last_mut() {
                c.3 = px;
            }
            if let Some(x) = first.x {
                px = x;
            }
            chunks.push((glyphs.len(), st[first.style].text_anchor, px, px));
        }
        if let Some(y) = first.y {
            py = y;
        }
        px += first.dx;
        py += first.dy;
        // a run: same style, no new position
        let mut j = i + 1;
        while j < chars.len() {
            let c = &chars[j];
            if c.style != first.style
                || c.x.is_some()
                || c.y.is_some()
                || c.dx != 0.0
                || c.dy != 0.0
            {
                break;
            }
            j += 1;
        }
        let s = &st[first.style];
        let text: String = chars[i..j].iter().map(|c| c.c).collect();
        let size = s.font_size as f64;
        let spec = crate::font_spec(s);
        let run = fonts.shape(&text, &spec);
        let ls = s.letter_spacing as f64;
        let ws = s.word_spacing as f64;
        let mut extra = 0.0;
        for (k, g) in run.glyphs.iter().enumerate() {
            glyphs.push(G {
                style: first.style,
                face: g.face,
                gid: g.gid,
                x: px + (g.x + g.offset.0) as f64 + extra,
                y: py + g.offset.1 as f64,
                size,
                synth: g.synth,
            });
            if !run.ends_cluster(k) {
                continue;
            }
            extra += ls;
            if text[g.cluster..].starts_with(' ') {
                extra += ws;
            }
        }
        px += run.width as f64 + extra;
        i = j;
    }
    if let Some(c) = chunks.last_mut() {
        c.3 = px;
    }
    // text-anchor: shift each chunk
    for (k, &(g0, anchor, x0, x1)) in chunks.iter().enumerate() {
        let g1 = chunks.get(k + 1).map(|c| c.0).unwrap_or(glyphs.len());
        let shift = match anchor {
            TextAnchor::Start => 0.0,
            TextAnchor::Middle => -(x1 - x0) / 2.0,
            TextAnchor::End => -(x1 - x0),
        };
        for g in &mut glyphs[g0..g1] {
            g.x += shift;
        }
    }

    // outlines, grouped into runs of one style
    let mut out: Vec<TextRun> = Vec::new();
    let mut cache: HashMap<(usize, u16), Option<cs_font::ttf::Outline>> = HashMap::new();
    let mut fonts_by_face: HashMap<usize, Option<Arc<cs_font::ttf::Font>>> = HashMap::new();
    let mut points = 0usize;
    for g in &glyphs {
        let Some(font) = fonts_by_face
            .entry(g.face)
            .or_insert_with(|| fonts.font(g.face))
            .clone()
        else {
            continue;
        };
        if font.is_color() {
            // twice the size, for screens with small pixels
            let k = (2.0 * scale).clamp(1e-3, MAX_PICTURE / g.size.max(1.0));
            let image = fonts.glyph(g.face, g.gid, (g.size * k) as f32, 0.0, g.synth);
            if let Some(i) = image.filter(|i| i.colors.is_some()) {
                let (x, y) = (g.x + i.left as f64 / k, g.y - i.top as f64 / k);
                let (w, h) = (i.width as f64 / k, i.height as f64 / k);
                run_for(&mut out, &st[g.style])
                    .pictures
                    .push((i, (x, y, x + w, y + h)));
                continue;
            }
        }
        let outline = cache
            .entry((g.face, g.gid))
            .or_insert_with(|| font.outline(g.gid));
        let Some(o) = outline else { continue };
        let k = g.size / font.units_per_em.max(1) as f64;
        let segs = glyph_segs(o, k, g.x, g.y, if g.synth.italic { 0.2 } else { 0.0 });
        let subs = path::flatten(&segs, scale, max_points.saturating_sub(points));
        points += subs.iter().map(|s| s.pts.len()).sum::<usize>();
        if subs.is_empty() {
            continue;
        }
        run_for(&mut out, &st[g.style]).subs.extend(subs);
        if points >= max_points {
            break;
        }
    }
    out
}

/// The last run, or a new one if that has another style.
fn run_for<'a>(out: &'a mut Vec<TextRun>, style: &Arc<ComputedStyle>) -> &'a mut TextRun {
    if !out.last().is_some_and(|r| Arc::ptr_eq(&r.style, style)) {
        out.push(TextRun {
            style: style.clone(),
            subs: Vec::new(),
            pictures: Vec::new(),
        });
    }
    out.last_mut().unwrap()
}
