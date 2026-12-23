//! Canvas text: the `font` property, measuring, and laying a string out as
//! glyph images or outlines.

use std::sync::Arc;

use cs_css::parser::parse_component_values;
use cs_css::values::{significant, x_height_ratio, UnitCtx};
use cs_css::ComputedStyle;
use cs_font::{FontDb, FontSpec, ShapedRun};
use cs_gfx::canvas2d::{transformed, PlacedGlyph, Shape};
use cs_gfx::raster::Poly;
use cs_layout::svg::path::{flatten, Subpath};
use cs_layout::svg::text::glyph_segs;
use cs_layout::svg::transform::Tf;

use super::affine;
use super::path::{stroke_subpaths, to_poly, Stroke};

/// Characters of one string that are drawn or measured.
const MAX_CHARS: usize = 1 << 16;
/// Points the outlines of one string become.
const MAX_POINTS: usize = 1 << 20;
/// Glyphs larger than this (device pixels per em) are drawn from their
/// outlines.
const MAX_BITMAP: f64 = 200.0;
/// Colour glyphs are at most so big (px per em) before they are scaled, and
/// the scaled ones of one string have at most so many pixels.
const MAX_PICTURE: f64 = 512.0;
const MAX_PICTURES: usize = 1 << 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Start,
    End,
    Left,
    Right,
    Center,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Baseline {
    Top,
    Hanging,
    Middle,
    Alphabetic,
    Ideographic,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Inherit,
    Ltr,
    Rtl,
}

/// The canvas `font`.
#[derive(Clone, Debug)]
pub struct Font {
    /// What the `font` getter returns.
    pub css: Arc<str>,
    pub spec: Arc<FontSpec>,
}

impl Default for Font {
    fn default() -> Font {
        Font {
            css: "10px sans-serif".into(),
            spec: Arc::new(FontSpec::new("sans-serif", 10.0)),
        }
    }
}

/// Parse the CSS `font` shorthand. Relative sizes are relative to `parent`
/// (the canvas element's style). `None`: not a font.
pub fn parse_font(s: &str, parent: &ComputedStyle, vw: f32, vh: f32) -> Option<Font> {
    if s.len() > 4096 {
        return None;
    }
    let cvs = parse_component_values(s);
    // `inherit` and its kin are not fonts here
    let wide = ["inherit", "initial", "unset", "revert", "revert-layer"];
    match significant(&cvs)[..] {
        [] => return None,
        [one]
            if one
                .ident()
                .is_some_and(|i| wide.contains(&i.to_ascii_lowercase().as_str())) =>
        {
            return None
        }
        _ => {}
    }
    let mut st = ComputedStyle::inherit_from(parent);
    let u = UnitCtx {
        font_size: parent.font_size,
        root_font_size: 16.0,
        vw,
        vh,
        x_height: x_height_ratio(&parent.font_family, parent.font_weight, parent.italic),
        cqw: vw,
        cqh: vh,
    };
    st.apply("font", &cvs, parent, &u).then(|| font_of(&st))
}

/// The font of a computed style, as the canvas serializes it.
fn font_of(st: &ComputedStyle) -> Font {
    let mut css = String::new();
    if st.italic {
        css.push_str("italic ");
    }
    match st.font_weight {
        400 => {}
        700 => css.push_str("bold "),
        w => css.push_str(&format!("{w} ")),
    }
    if st.small_caps {
        css.push_str("small-caps ");
    }
    css.push_str(&format!("{}px ", st.font_size));
    for (i, f) in st.font_family.iter().enumerate() {
        if i > 0 {
            css.push_str(", ");
        }
        // a family that isn't one identifier is quoted
        let plain = matches!(&parse_component_values(f)[..], [v] if v.ident().is_some());
        if plain {
            css.push_str(f);
        } else {
            css.push_str(&format!("\"{}\"", f.replace('"', "\\\"")));
        }
    }
    Font {
        css: css.into(),
        spec: Arc::new(cs_layout::font_spec(st)),
    }
}

/// Everything about how text is placed.
#[derive(Clone, Debug)]
pub struct TextStyle {
    pub font: Font,
    pub align: Align,
    pub baseline: Baseline,
    pub direction: Direction,
    /// `letterSpacing` and `wordSpacing`: as set, and in pixels.
    pub letter: (Arc<str>, f32),
    pub word: (Arc<str>, f32),
}

impl Default for TextStyle {
    fn default() -> TextStyle {
        TextStyle {
            font: Font::default(),
            align: Align::Start,
            baseline: Baseline::Alphabetic,
            direction: Direction::Inherit,
            letter: ("0px".into(), 0.0),
            word: ("0px".into(), 0.0),
        }
    }
}

/// Font measures, in pixels from the alphabetic baseline (descents are
/// positive downwards).
pub struct Metrics {
    pub ascent: f32,
    pub descent: f32,
    pub em_ascent: f32,
    pub em_descent: f32,
}

/// A string laid out: its glyphs from the origin on, and its width.
pub struct Line {
    run: ShapedRun,
    pub width: f32,
    /// What to add to y for the baseline in use.
    pub dy: f32,
    pub metrics: Metrics,
}

impl TextStyle {
    fn metrics(&self, db: &FontDb) -> Metrics {
        let spec = &self.font.spec;
        let m = db.metrics(spec);
        let typo = db
            .primary_face(spec)
            .and_then(|f| db.font(f))
            .map_or((4, -1), |f| f.typo);
        let (a, d) = (typo.0 as f32, -(typo.1 as f32));
        let k = if a + d > 0.0 {
            spec.size / (a + d)
        } else {
            0.0
        };
        Metrics {
            ascent: m.ascent.round(),
            descent: m.descent.round(),
            em_ascent: a * k,
            em_descent: d * k,
        }
    }

    /// How far the text starts left of its x.
    pub fn align_offset(&self, width: f32) -> f32 {
        let rtl = self.direction == Direction::Rtl;
        match self.align {
            Align::Left => 0.0,
            Align::Right => width,
            Align::Center => width / 2.0,
            Align::Start => [0.0, width][rtl as usize],
            Align::End => [width, 0.0][rtl as usize],
        }
    }

    pub fn layout(&self, db: &FontDb, text: &str) -> Line {
        let text: String = text
            .chars()
            .take(MAX_CHARS)
            .map(|c| match c {
                '\t' | '\n' | '\r' | '\x0b' | '\x0c' => ' ',
                c => c,
            })
            .collect();
        let mut run = db.shape(&text, &self.font.spec);
        if self.letter.1 != 0.0 || self.word.1 != 0.0 {
            let mut add = 0.0;
            for i in 0..run.glyphs.len() {
                run.glyphs[i].x += add;
                if !run.ends_cluster(i) {
                    continue;
                }
                add += self.letter.1;
                if text[run.glyphs[i].cluster..].starts_with([' ', '\u{a0}']) {
                    add += self.word.1;
                }
            }
            run.width += add;
        }
        let m = self.metrics(db);
        let dy = match self.baseline {
            Baseline::Alphabetic => 0.0,
            Baseline::Top => m.em_ascent,
            Baseline::Hanging => m.ascent * 0.8,
            Baseline::Middle => (m.em_ascent - m.em_descent) / 2.0,
            Baseline::Ideographic => -m.descent,
            Baseline::Bottom => -m.em_descent,
        };
        Line {
            width: run.width,
            run,
            dy,
            metrics: m,
        }
    }
}

impl Line {
    /// The glyphs' outlines in the space of `t`, cut finely enough for it.
    fn outlines(&self, db: &FontDb, spec: &FontSpec, t: &Tf) -> Vec<Subpath> {
        let mut out: Vec<Subpath> = Vec::new();
        let mut points = 0;
        for g in &self.run.glyphs {
            let Some(font) = db.font(g.face) else {
                continue;
            };
            let Some(o) = font.outline(g.gid) else {
                continue;
            };
            let k = spec.size as f64 / font.units_per_em as f64;
            let slant = if g.synth.italic { 0.2 } else { 0.0 };
            // a synthesized bold is drawn twice, a little apart
            let bold = [0.0, spec.size as f64 / 24.0];
            for dx in &bold[..1 + g.synth.bold as usize] {
                let x = (g.x + g.offset.0) as f64 + dx;
                let segs = glyph_segs(&o, k, x, g.offset.1 as f64, slant);
                let subs = flatten(&segs, t.max_scale(), MAX_POINTS - points);
                points += subs.iter().map(|s| s.pts.len()).sum::<usize>();
                out.extend(subs);
            }
            if points >= MAX_POINTS {
                break;
            }
        }
        out
    }

    /// The filled text with its origin at the origin of `t`.
    pub fn fill(&self, db: &FontDb, spec: &FontSpec, t: &Tf) -> Shape {
        let size = spec.size as f64 * t.a;
        let upright = t.b == 0.0 && t.c == 0.0 && t.a == t.d && t.a > 0.0;
        if upright && size <= MAX_BITMAP && t.e.abs() < 1e6 && t.f.abs() < 1e6 {
            let glyphs = self.run.glyphs.iter().filter_map(|g| {
                // glyph images come at quarter pixels
                let x = ((t.e + (g.x + g.offset.0) as f64 * t.a) * 4.0).round() / 4.0;
                let y = (t.f + g.offset.1 as f64 * t.d).round() as i32;
                let x0 = x.floor();
                if x0.abs() > 1e6 {
                    return None;
                }
                let g = db.glyph(g.face, g.gid, size as f32, (x - x0) as f32, g.synth)?;
                Some((g, x0 as i32, y))
            });
            return Shape::Text(Vec::new(), glyphs.collect());
        }
        let subs = self.outlines(db, spec, t);
        let polys: Vec<Poly> = subs.iter().map(|s| to_poly(&s.pts, t)).collect();
        Shape::Text(polys, self.pictures(db, spec, t))
    }

    /// The colour glyphs, seen through `t`.
    fn pictures(&self, db: &FontDb, spec: &FontSpec, t: &Tf) -> Vec<PlacedGlyph> {
        let k = t.max_scale().min(MAX_PICTURE / spec.size.max(1.0) as f64);
        let mut room = MAX_PICTURES;
        let mut out = Vec::new();
        for g in &self.run.glyphs {
            if !db.font(g.face).is_some_and(|f| f.is_color()) {
                continue;
            }
            let Some(image) = db.glyph(g.face, g.gid, spec.size * k as f32, 0.0, g.synth) else {
                continue;
            };
            let (x, y) = ((g.x + g.offset.0) as f64, g.offset.1 as f64);
            let m = t
                .then_after(Tf::translate(x, y))
                .then_after(Tf::scale(1.0 / k, 1.0 / k));
            if let Some(p) = transformed(&image, affine(&m)) {
                let Some(left) = room.checked_sub(p.0.coverage.len()) else {
                    break;
                };
                room = left;
                out.push(p);
            }
        }
        out
    }

    pub fn stroke(&self, db: &FontDb, spec: &FontSpec, t: &Tf, s: &Stroke) -> Shape {
        let subs = self.outlines(db, spec, t);
        Shape::Text(stroke_subpaths(&subs, t, s), self.pictures(db, spec, t))
    }

    /// The ink's bounds `(left, top, right, bottom)` around the origin.
    pub fn ink(&self, db: &FontDb, spec: &FontSpec) -> Option<(f32, f32, f32, f32)> {
        let mut b: Option<(f32, f32, f32, f32)> = None;
        for g in &self.run.glyphs {
            let Some(font) = db.font(g.face) else {
                continue;
            };
            let (x, y) = (g.x + g.offset.0, g.offset.1);
            let r = if font.is_color() {
                let Some(i) = db.glyph(g.face, g.gid, spec.size, 0.0, g.synth) else {
                    continue;
                };
                let (left, top) = (x + i.left as f32, y - i.top as f32);
                (left, top, left + i.width as f32, top + i.height as f32)
            } else {
                let Some(o) = font.outline(g.gid).filter(|o| !o.contours.is_empty()) else {
                    continue;
                };
                let k = spec.size / font.units_per_em as f32;
                (
                    x + o.x_min * k,
                    y - o.y_max * k,
                    x + o.x_max * k,
                    y - o.y_min * k,
                )
            };
            b = Some(b.map_or(r, |b| {
                (b.0.min(r.0), b.1.min(r.1), b.2.max(r.2), b.3.max(r.3))
            }));
        }
        b
    }
}

/// A CSS length for `letterSpacing` and `wordSpacing`, in pixels.
pub fn parse_length(s: &str, font_size: f32, vw: f32, vh: f32) -> Option<f32> {
    let cvs = parse_component_values(s);
    let [cv] = significant(&cvs)[..] else {
        return None;
    };
    let u = UnitCtx {
        font_size,
        root_font_size: 16.0,
        vw,
        vh,
        x_height: 0.5,
        cqw: vw,
        cqh: vh,
    };
    if cs_css::values::parse_number(cv).is_some() {
        return None;
    }
    cs_css::values::parse_lp(cv, &u)?.fixed()
}
