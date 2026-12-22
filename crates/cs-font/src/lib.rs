//! # cs-font — fonts from scratch
//!
//! * [`ttf`]: TrueType/OpenType parsing (tables, cmap, metrics, outlines,
//!   kerning), variable fonts included; `cff` holds CFF outlines
//! * [`woff`]: WOFF and WOFF2 files unpacked
//! * [`web`]: a page's `@font-face` fonts on top of the system's
//! * [`raster`]: anti-aliased coverage rasterizer for quadratic outlines
//! * [`db`]: system font discovery, CSS family matching, fallback, caches
//!
//! [`FontDb::shape`] turns a string into positioned glyphs (per-character
//! fallback, kerning; no complex shaping).

mod bytes;
mod cff;
pub mod db;
pub mod raster;
pub mod ttf;
mod variation;
pub mod web;
pub mod woff;

pub use web::{WebFace, WebState};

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
    fn fallback(&self, c: char, spec: &FontSpec, primary: &db::Pick) -> Option<db::Pick> {
        let listed = spec.families.iter().find_map(|f| {
            let i = self.in_family(f, spec.weight, spec.italic)?;
            self.pick_system(i, spec).filter(|p| p.font.has_glyph(c))
        });
        listed.or_else(|| {
            let i = self.fallback_for(c, primary.monospace)?;
            let synth = primary.synth;
            Some(db::Pick {
                synth,
                ..self.pick_system(i, spec)?
            })
        })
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
        let mut chain = None;
        let mut system = self;
        if let Some(w) = &self.web {
            system = &w.base;
            chain = self.web_chain(spec);
            if chain.is_none() {
                return system.shape(text, spec);
            }
        }
        let primary = match &chain {
            Some(chain) => chain.primary(),
            None => self.primary(spec),
        };
        let Some(primary) = primary else {
            // nothing to draw with yet: note the web fonts it takes
            for c in text.chars() {
                let _ = chain.as_ref().and_then(|chain| chain.pick(c));
            }
            return run;
        };
        let mut x = 0.0f32;
        let mut prev: Option<(usize, u16)> = None;
        for (i, c) in text.char_indices() {
            let mut gid = primary.font.glyph_index(c);
            let other = match &chain {
                _ if c.is_control() => None,
                Some(chain) => chain.pick(c),
                None if gid != 0 => None,
                None => system.fallback(c, spec, &primary),
            };
            if let Some(p) = &other {
                gid = p.font.glyph_index(c);
            }
            let db::Pick {
                face, font, synth, ..
            } = other.as_ref().unwrap_or(&primary);
            let (face, synth) = (*face, *synth);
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
