//! # cs-font — fonts from scratch
//!
//! * [`ttf`]: TrueType parsing (tables, cmap, metrics, outlines, kerning)
//! * [`raster`]: anti-aliased coverage rasterizer for quadratic outlines
//! * [`db`]: system font discovery, CSS family matching, fallback, caches
//!
//! [`FontDb::shape`] turns a string into positioned glyphs (per-character
//! fallback, kerning; no complex shaping).

pub mod db;
pub mod raster;
pub mod ttf;

pub use db::{FaceInfo, FontDb, GlyphBitmap, Synthesis, GLYPH_CACHE_BYTES, MAX_GLYPH_PIXELS};

/// What to draw text with.
#[derive(Clone, Debug, PartialEq)]
pub struct FontSpec {
    pub families: Vec<String>,
    /// Font size in device pixels.
    pub size: f32,
    pub weight: u16,
    pub italic: bool,
}

impl FontSpec {
    pub fn new(family: &str, size: f32) -> FontSpec {
        FontSpec {
            families: vec![family.to_string()],
            size,
            weight: 400,
            italic: false,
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
    pub synth: Synthesis,
    /// Byte offset of the source character.
    pub cluster: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShapedRun {
    pub glyphs: Vec<ShapedGlyph>,
    pub width: f32,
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

impl FontDb {
    pub fn primary_face(&self, spec: &FontSpec) -> Option<usize> {
        self.query(&spec.families, spec.weight, spec.italic)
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
        let Some(font) = self.primary_face(spec).and_then(|f| self.font(f)) else {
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
        let font = self.primary_face(spec).and_then(|f| self.font(f))?;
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

    /// Lay out `text` on one line. Characters missing from the primary
    /// face come from a fallback face.
    pub fn shape(&self, text: &str, spec: &FontSpec) -> ShapedRun {
        let mut run = ShapedRun::default();
        if let Some(g) = &self.grid {
            for (cluster, c) in text.char_indices() {
                let advance = (g.char_width)(c) as f32 * g.width;
                run.glyphs.push(ShapedGlyph {
                    face: 0,
                    gid: 0,
                    x: run.width,
                    advance,
                    synth: Synthesis::default(),
                    cluster,
                });
                run.width += advance;
            }
            return run;
        }
        let Some(primary) = self.primary_face(spec) else {
            return run;
        };
        let Some(pfont) = self.font(primary) else {
            return run;
        };
        let info = &self.faces[primary];
        let synth = Synthesis {
            bold: spec.weight >= 600 && info.weight < 550,
            italic: spec.italic && !info.italic,
        };
        let mono = info.monospace;
        let mut x = 0.0f32;
        let mut prev: Option<(usize, u16)> = None;
        for (i, c) in text.char_indices() {
            let (face, gid, font) = {
                let g = pfont.glyph_index(c);
                if g != 0 || c.is_control() {
                    (primary, g, pfont.clone())
                } else if let Some(fb) = self.fallback_for(c, mono) {
                    match self.font(fb) {
                        Some(f) => (fb, f.glyph_index(c), f),
                        None => (primary, 0, pfont.clone()),
                    }
                } else {
                    (primary, 0, pfont.clone())
                }
            };
            let scale = spec.size / font.units_per_em as f32;
            if let Some((pf, pg)) = prev {
                if pf == face {
                    let k = font.kerning(pg, gid);
                    if k != 0 {
                        x += k as f32 * scale;
                        if let Some(last) = run.glyphs.last_mut() {
                            last.advance += k as f32 * scale;
                        }
                    }
                }
            }
            let adv = font.advance(gid) as f32 * scale
                + if synth.bold {
                    (spec.size / 24.0).max(1.0).ceil() * 0.5
                } else {
                    0.0
                };
            run.glyphs.push(ShapedGlyph {
                face,
                gid,
                x,
                advance: adv,
                synth,
                cluster: i,
            });
            x += adv;
            prev = Some((face, gid));
        }
        run.width = x;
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
