//! # cs-font — fonts from scratch
//!
//! * [`ttf`]: TrueType/OpenType parsing (tables, cmap, metrics, outlines,
//!   kerning), variable fonts included; `cff` holds CFF outlines
//! * [`woff`]: WOFF and WOFF2 files unpacked
//! * [`web`]: a page's `@font-face` fonts on top of the system's
//! * `otl`, `shape`: OpenType layout (`GSUB`, `GPOS`): ligatures, kerning,
//!   marks; `unicode` and `ucd` hold what it asks about characters
//! * [`linebreak`]: where lines may end (UAX #14)
//! * [`color`]: colour glyphs (`COLR`, `CBDT`, `sbix`)
//! * [`raster`]: anti-aliased coverage rasterizer for quadratic outlines
//! * [`db`]: system font discovery, CSS family matching, fallback, caches
//!
//! [`FontDb::shape`] turns a string into positioned glyphs, with fallback
//! fonts for the characters that the first one lacks.

pub mod arabic;
pub mod bidi;
mod bytes;
mod cff;
pub mod color;
pub mod db;
mod indic;
pub mod linebreak;
mod normalize;
mod otl;
pub mod raster;
mod shape;
mod southeast;
mod syllable;
pub mod ttf;
mod ucd;
mod unicode;
mod universal;
mod variation;
pub mod web;
pub mod woff;

pub use web::{WebFace, WebState};

pub use db::{FaceInfo, FontDb, GlyphBitmap, Synthesis, GLYPH_CACHE_BYTES, MAX_GLYPH_PIXELS};

use cs_mem::LeanSort;
use std::ops::Range;
use std::sync::Arc;

use unicode::Presentation;

/// What to draw text with.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FontSpec {
    pub families: Vec<String>,
    /// Font size in device pixels.
    pub size: f32,
    pub weight: u16,
    pub italic: bool,
    /// OpenType features to turn on (1, or which alternate) or off (0), on
    /// top of the usual ones; a later one wins.
    pub features: Arc<Vec<([u8; 4], u16)>>,
}

impl FontSpec {
    pub fn new(family: &str, size: f32) -> FontSpec {
        FontSpec {
            families: vec![family.to_string()],
            size,
            weight: 400,
            italic: false,
            features: Arc::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShapedGlyph {
    pub face: usize,
    pub gid: u16,
    /// Pen x position relative to the run start (pixels).
    pub x: f32,
    pub advance: f32,
    /// Where to draw it from the pen position, in pixels (x right, y down).
    pub offset: (f32, f32),
    pub synth: Synthesis,
    /// Byte offset of the source character: the first one of a ligature,
    /// and of a character with its marks.
    pub cluster: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShapedRun {
    /// In the order of the text, whatever way it runs.
    pub glyphs: Vec<ShapedGlyph>,
    pub width: f32,
    /// It all runs from right to left.
    pub rtl: bool,
    /// Parts in other fonts than the first one asked for.
    pub others: Vec<OtherFont>,
}

/// A part of a text in a font that makes its line higher.
#[derive(Clone, Debug, PartialEq)]
pub struct OtherFont {
    /// Bytes of the text.
    pub range: Range<usize>,
    /// The part of the line above and below the baseline.
    pub above: f32,
    pub below: f32,
}

impl ShapedRun {
    /// `letter-spacing` and `word-spacing` for a line of text.
    pub fn add_spacing(&mut self, text: &str, letter: f32, word: f32) {
        if letter == 0.0 && word == 0.0 {
            return;
        }
        let g = &mut self.glyphs;
        let mut order: Vec<usize> = (0..g.len()).collect();
        order.lean_sort_by(|&a, &b| g[a].x.total_cmp(&g[b].x));
        let mut add = 0.0;
        for (k, &i) in order.iter().enumerate() {
            g[i].x += add;
            let c = g[i].cluster;
            if order.get(k + 1).is_none_or(|&j| g[j].cluster != c) {
                add += letter;
                if text[c..].starts_with([' ', '\u{a0}']) {
                    add += word;
                }
            }
        }
        self.width += add;
    }

    /// Count `x` from the other side, if the text runs from the right: the
    /// parts of such a run are measured and cut from its start.
    pub fn mirror(&mut self) {
        if self.rtl {
            for g in &mut self.glyphs {
                g.x = self.width - g.x - g.advance;
            }
        }
    }

    /// Is glyph `i` the last of its character (or ligature)? That is where
    /// letter spacing goes.
    pub fn ends_cluster(&self, i: usize) -> bool {
        let next = self.glyphs.get(i + 1);
        next.is_none_or(|n| n.cluster != self.glyphs[i].cluster)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LineMetrics {
    pub ascent: f32,
    pub descent: f32,
    pub line_gap: f32,
    pub x_height: f32,
    pub underline_position: f32,
    pub underline_thickness: f32,
}

/// Text of one script in one font.
struct Item {
    pick: db::Pick,
    script: unicode::Script,
    rtl: bool,
    text: Vec<(u32, char, u16)>,
    /// The face of the first font.
    primary: usize,
}

impl Item {
    /// Shape the text and start over.
    fn flush(&mut self, spec: &FontSpec, run: &mut ShapedRun) {
        let font = &self.pick.font;
        let scale = spec.size / font.units_per_em as f32;
        let bolder = if self.pick.synth.bold {
            (spec.size / 24.0).max(1.0).ceil() * 0.5
        } else {
            0.0
        };
        let clusters = self.text.first().zip(self.text.last());
        if let Some((a, b)) = clusters.filter(|_| self.pick.face != self.primary) {
            // whole pixels, like Chromium
            let ascent = (font.ascender as f32 * scale).round();
            let descent = (-(font.descender as f32) * scale).round();
            let gap = (font.line_gap as f32 * scale).round();
            let above = ascent + (gap / 2.0).floor();
            run.others.push(OtherFont {
                range: a.0 as usize..b.0 as usize + 1,
                above,
                below: ascent + descent + gap - above,
            });
        }
        let mut rest = &self.text[..];
        while !rest.is_empty() {
            let mut n = rest.len().min(shape::MAX_PART);
            if n < rest.len() {
                // between words, else between characters
                let word = rest[..n].iter().rposition(|t| t.1 == ' ');
                let whole = |i: &usize| rest[*i].0 != rest[i - 1].0;
                n = match word {
                    Some(i) => i + 1,
                    None => (1..n).rev().find(whole).unwrap_or(n),
                };
            }
            let (glyphs, places) = font.shape(&rest[..n], self.script, self.rtl, &spec.features);
            rest = &rest[n..];
            for (g, p) in glyphs.iter().zip(&places) {
                let advance = p.advance as f32 * scale + if p.advance != 0 { bolder } else { 0.0 };
                run.glyphs.push(ShapedGlyph {
                    face: self.pick.face,
                    gid: g.gid,
                    x: run.width,
                    advance,
                    offset: (p.x as f32 * scale, -p.y as f32 * scale),
                    synth: self.pick.synth,
                    cluster: g.cluster as usize,
                });
                run.width += advance;
            }
        }
        self.text.clear();
        self.script = unicode::COMMON;
    }
}

impl FontDb {
    pub fn primary_face(&self, spec: &FontSpec) -> Option<usize> {
        self.primary(spec).map(|p| p.face)
    }

    fn primary(&self, spec: &FontSpec) -> Option<db::Pick> {
        if let Some(w) = &self.web {
            return match self.web_chain(spec) {
                Some(chain) => chain.primary(),
                None => w.base.primary(spec),
            };
        }
        let i = self.query(&spec.families, spec.weight, spec.italic)?;
        self.pick_system(i, spec)
    }

    pub fn metrics(&self, spec: &FontSpec) -> LineMetrics {
        if let Some(g) = &self.grid {
            return LineMetrics {
                ascent: g.height * 0.75,
                descent: g.height * 0.25,
                line_gap: 0.0,
                x_height: g.height * 0.5,
                underline_position: g.height * 0.1,
                underline_thickness: 1.0,
            };
        }
        let Some(font) = self.primary(spec).map(|p| p.font) else {
            return LineMetrics {
                ascent: spec.size * 0.8,
                descent: spec.size * 0.2,
                line_gap: 0.0,
                x_height: spec.size * 0.5,
                underline_position: spec.size * 0.1,
                underline_thickness: (spec.size / 14.0).max(1.0),
            };
        };
        let s = spec.size / font.units_per_em as f32;
        LineMetrics {
            ascent: font.ascender as f32 * s,
            descent: -(font.descender as f32) * s,
            line_gap: font.line_gap as f32 * s,
            x_height: font.x_height as f32 * s,
            underline_position: -(font.underline_position as f32) * s,
            underline_thickness: (font.underline_thickness as f32 * s).max(1.0),
        }
    }

    /// The primary face's average and maximum character widths in px, each
    /// rounded to a whole pixel like Chromium does (they size text fields
    /// and text areas). `None` without a face.
    pub fn char_widths(&self, spec: &FontSpec) -> Option<(f32, f32)> {
        if let Some(g) = &self.grid {
            return Some((g.width, g.width));
        }
        let font = self.primary(spec)?.font;
        let s = spec.size / font.units_per_em as f32;
        let max = (font.max_char_width as f32 * s).round();
        let avg = if font.avg_char_width > 0 {
            (font.avg_char_width as f32 * s).round()
        } else {
            let g = font.glyph_index('x');
            (font.advance(g) as f32 * s).round()
        };
        Some((avg, max))
    }

    /// The font for a character that the primary face lacks: another
    /// family of the list, else any system face that has it.
    fn fallback(
        &self,
        c: char,
        look: Presentation,
        spec: &FontSpec,
        primary: &db::Pick,
    ) -> Option<db::Pick> {
        let listed = spec.families.iter().find_map(|f| {
            let i = self.in_family(f, spec.weight, spec.italic)?;
            let color = look != Presentation::Color || self.faces[i].color;
            let pick = self.pick_system(i, spec).filter(|_| color)?;
            pick.font.has_glyph(c).then_some(pick)
        });
        listed.or_else(|| {
            let i = self.fallback_for(c, primary.monospace, look != Presentation::Text)?;
            let synth = primary.synth;
            Some(db::Pick {
                synth,
                ..self.pick_system(i, spec)?
            })
        })
    }

    /// Lay out `text` on one line, its parts in the order that they are
    /// read: glyphs are in the order of the text, and their `x` says where
    /// they are. Characters missing from the primary face come from a
    /// fallback face.
    pub fn shape(&self, text: &str, spec: &FontSpec) -> ShapedRun {
        self.shape_line(text, spec, false)
    }

    /// The same for a line that starts on the right, with `rtl`.
    pub fn shape_line(&self, text: &str, spec: &FontSpec, rtl: bool) -> ShapedRun {
        if !rtl && !bidi::is_needed(text) {
            return self.shape_run(text, spec, false);
        }
        let (_, starts) = bidi::levels(text, Some(rtl));
        let mut runs: Vec<ShapedRun> = Vec::with_capacity(starts.len());
        for (i, &(from, level)) in starts.iter().enumerate() {
            let to = starts.get(i + 1).map_or(text.len(), |n| n.0);
            let mut run = self.shape_run(&text[from..to], spec, level % 2 == 1);
            run.mirror();
            for g in &mut run.glyphs {
                g.cluster += from;
            }
            for o in &mut run.others {
                o.range = o.range.start + from..o.range.end + from;
            }
            runs.push(run);
        }
        let levels: Vec<u8> = starts.iter().map(|s| s.1).collect();
        let mut line = ShapedRun::default();
        for i in bidi::order(&levels) {
            for g in &mut runs[i].glyphs {
                g.x += line.width;
            }
            line.width += runs[i].width;
        }
        for run in runs {
            line.glyphs.extend(run.glyphs);
            line.others.extend(run.others);
        }
        line
    }

    /// Lay out text that all runs one way. With `rtl`, `x` counts from the
    /// right (see [`ShapedRun::mirror`]).
    pub fn shape_run(&self, text: &str, spec: &FontSpec, rtl: bool) -> ShapedRun {
        let mut run = ShapedRun {
            rtl,
            ..ShapedRun::default()
        };
        if let Some(g) = &self.grid {
            let mut before = None;
            for (cluster, c) in text.char_indices() {
                let mut advance = (g.char_width)(c) as f32 * g.width;
                if rtl && arabic::joins_lam(before.replace(c), c) {
                    advance = 0.0; // one character on the screen
                }
                run.glyphs.push(ShapedGlyph {
                    face: 0,
                    gid: 0,
                    x: run.width,
                    advance,
                    offset: (0.0, 0.0),
                    synth: Synthesis::default(),
                    cluster,
                });
                run.width += advance;
            }
            return run;
        }
        let mut chain = None;
        let mut system = self;
        if let Some(w) = &self.web {
            system = &w.base;
            chain = self.web_chain(spec);
            if chain.is_none() {
                return system.shape_run(text, spec, rtl);
            }
        }
        let primary = match &chain {
            Some(chain) => chain.primary(),
            None => self.primary(spec),
        };
        let Some(primary) = primary else {
            // nothing to draw with yet: note the web fonts it takes
            for c in text.chars() {
                let _ = (chain.as_ref()).and_then(|chain| chain.pick(c, Presentation::Text));
            }
            return run;
        };
        let mut item = Item {
            pick: primary.clone(),
            primary: primary.face,
            script: unicode::COMMON,
            rtl,
            text: Vec::with_capacity(text.len().min(shape::MAX_PART)),
        };
        let mut prev = None;
        let mut cluster = 0;
        let mut look = Presentation::Text;
        // the last character is the first letter of a flag
        let mut flag = false;
        for (i, c) in text.char_indices() {
            flag = unicode::is_flag_letter(c) && !flag;
            let paired = !flag && unicode::is_flag_letter(c);
            let follows = paired || unicode::continues(prev, c);
            if !follows {
                cluster = i as u32;
                look = unicode::presentation(&text[i..]);
            }
            let before = prev.replace(c);
            let mut gid = item.pick.font.glyph_index(c);
            // a mark stays in the font of its letter, if it can
            let hidden = c.is_control() || unicode::is_ignorable(c);
            let whole = |a| unicode::compose(a, c).is_some_and(|c| item.pick.font.has_glyph(c));
            if !(hidden || follows && (gid != 0 || before.is_some_and(whole))) {
                let fits = |p: &db::Pick| look != Presentation::Color || p.font.is_color();
                let first = fits(&primary)
                    && (primary.font.has_glyph(c) || normalize::has_parts(&primary.font, c));
                // neighbours mostly need the same font
                let same = || item.pick.font.is_color() == (look != Presentation::Text);
                let other = match &chain {
                    Some(chain) => chain.pick(c, look),
                    None if first => None,
                    None if gid != 0 && same() => Some(item.pick.clone()),
                    None => system.fallback(c, look, spec, &primary),
                };
                let pick = other.as_ref().unwrap_or(&primary);
                if (pick.face, pick.synth) != (item.pick.face, item.pick.synth) {
                    // the letter goes with its mark, if the font has both
                    let n = item
                        .text
                        .iter()
                        .rev()
                        .take_while(|t| t.0 == cluster)
                        .count();
                    let mut letter = item.text.split_off(item.text.len() - n);
                    for t in &mut letter {
                        t.2 = pick.font.glyph_index(t.1);
                    }
                    if letter
                        .iter()
                        .any(|t| t.2 == 0 && !unicode::is_ignorable(t.1))
                    {
                        for t in &mut letter {
                            t.2 = item.pick.font.glyph_index(t.1);
                        }
                        item.text.append(&mut letter);
                    }
                    let script = item.script;
                    item.flush(spec, &mut run);
                    if !letter.is_empty() {
                        (item.text, item.script) = (letter, script);
                    }
                    item.pick = pick.clone();
                    gid = pick.font.glyph_index(c);
                }
            }
            let script = unicode::script(c);
            if script > unicode::INHERITED && script != item.script {
                if item.script != unicode::COMMON {
                    item.flush(spec, &mut run);
                }
                item.script = script;
            }
            item.text.push((cluster, c, gid));
        }
        item.flush(spec, &mut run);
        run
    }

    /// Width of `text` in pixels.
    pub fn measure(&self, text: &str, spec: &FontSpec) -> f32 {
        self.shape(text, spec).width
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::OnceLock;

    fn db() -> &'static FontDb {
        static DB: OnceLock<FontDb> = OnceLock::new();
        DB.get_or_init(FontDb::system)
    }

    #[test]
    fn finds_and_rasterizes_system_fonts() {
        let db = db();
        if db.faces.is_empty() {
            eprintln!("no system fonts; skipping");
            return;
        }
        let spec = FontSpec::new("sans-serif", 32.0);
        let face = db.primary_face(&spec).unwrap();
        let font = db.font(face).unwrap();
        assert!(font.has_glyph('A'));
        let run = db.shape("Hello, World", &spec);
        assert_eq!(run.glyphs.len(), 12);
        assert!(
            run.width > 100.0 && run.width < 300.0,
            "width {}",
            run.width
        );
        let g = db
            .glyph(face, font.glyph_index('O'), 32.0, 0.0, Synthesis::default())
            .unwrap();
        assert!(g.width > 10 && g.height > 15);
        // 'O' has a hole in the middle and ink on its left edge
        let mid = (g.height / 2 * g.width + g.width / 2) as usize;
        assert!(g.coverage[mid] < 60, "center should be empty");
        let ink: u32 = g.coverage.iter().map(|&c| c as u32).sum();
        assert!(ink > 255 * 50);
        // bold is wider than regular
        let bold = FontSpec {
            weight: 700,
            ..spec.clone()
        };
        assert!(db.measure("Hello", &bold) >= db.measure("Hello", &spec));
        let m = db.metrics(&spec);
        assert!(m.ascent > 20.0 && m.descent > 3.0);
    }

    /// `font-size: 1e9px` on a form control, or on text kept on screen with
    /// `line-height: 0`, reaches `glyph` with that size: it must neither ask
    /// for a buffer that size (an allocation failure aborts the process)
    /// nor flatten curves for ever.
    #[test]
    fn huge_font_sizes_are_not_rasterized() {
        let db = db();
        if db.faces.is_empty() {
            eprintln!("no system fonts; skipping");
            return;
        }
        let spec = FontSpec::new("sans-serif", 16.0);
        let face = db.primary_face(&spec).unwrap();
        let gid = db.font(face).unwrap().glyph_index('x');
        let bold = Synthesis {
            bold: true,
            italic: true,
        };
        for px in [
            1e9,
            1.234_567_9e29,
            1e5,
            1e38,
            f32::MAX,
            f32::INFINITY,
            f32::NAN,
            -1e9,
        ] {
            for synth in [Synthesis::default(), bold] {
                if let Some(g) = db.glyph(face, gid, px, 0.25, synth) {
                    assert!(
                        g.coverage.len() <= MAX_GLYPH_PIXELS,
                        "{px} px: {}×{} glyph",
                        g.width,
                        g.height
                    );
                }
            }
        }
        // big text still renders
        let g = db.glyph(face, gid, 1000.0, 0.0, bold).unwrap();
        assert!(g.width > 300 && g.height > 300, "{}×{}", g.width, g.height);
    }

    /// Many different big glyphs (a page of CJK text at a huge size) must
    /// not fill memory through the glyph cache.
    #[test]
    fn the_glyph_cache_has_a_byte_budget() {
        let db = FontDb::system();
        if db.faces.is_empty() {
            eprintln!("no system fonts; skipping");
            return;
        }
        let spec = FontSpec::new("sans-serif", 16.0);
        let face = db.primary_face(&spec).unwrap();
        let font = db.font(face).unwrap();
        // draw distinct glyphs until they add up to twice the budget
        let mut drawn = 0;
        for c in ('!'..='~').chain('À'..='ÿ') {
            if let Some(g) = db.glyph(face, font.glyph_index(c), 1800.0, 0.0, Synthesis::default())
            {
                drawn += g.coverage.len();
                if drawn > 2 * GLYPH_CACHE_BYTES {
                    break;
                }
            }
        }
        assert!(drawn > 2 * GLYPH_CACHE_BYTES, "only {drawn} bytes drawn");
        let bytes = db.cached_glyph_bytes();
        assert!(
            bytes <= GLYPH_CACHE_BYTES,
            "the glyph cache holds {bytes} bytes"
        );
    }
}
