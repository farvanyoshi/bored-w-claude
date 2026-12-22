//! The drawing core of the `<canvas>` 2D context: a premultiplied RGBA8
//! [`Pixmap`], the 26 `globalCompositeOperation` modes ([`BlendOp`]) and
//! [`Pixmap::composite`], which puts a [`Paint`] through a [`Cover`] (a
//! shape's coverage) and a [`Clip`] onto it.
//!
//! The page renderer ([`crate::Canvas`]) blends onto an opaque frame; a
//! canvas starts transparent and keeps its alpha, so it has a compositor of
//! its own. Everything is bounded by the pixmap: shapes are rasterized
//! inside the clip, whatever their coordinates.

use std::rc::Rc;
use std::sync::Arc;

use cs_api::Rect;
use cs_font::color::Colors;
use cs_font::{GlyphBitmap, MAX_GLYPH_PIXELS};

use crate::canvas2d_paint::{apply, Affine};
use crate::raster::{self, coverage_spans, FillRule, Mask, Poly, Span};
use crate::Color;

/// A premultiplied RGBA8 pixel.
pub type Px = [u8; 4];

/// Raster work (see [`raster::work`]), on top of the area it is drawn in,
/// past which a shape is not drawn: a second or two.
pub const MAX_SHAPE_WORK: u64 = 32 << 20;

/// `a * b / 255`, rounded.
#[inline]
pub fn mul(a: u8, b: u8) -> u8 {
    let t = a as u32 * b as u32 + 128;
    ((t + (t >> 8)) >> 8) as u8
}

#[inline]
fn scale(p: Px, k: u8) -> Px {
    if k == 255 {
        p
    } else {
        p.map(|c| mul(c, k))
    }
}

/// Premultiply a straight-alpha pixel.
#[inline]
pub fn premul(p: Px) -> Px {
    match p[3] {
        255 => p,
        0 => [0; 4],
        a => [mul(p[0], a), mul(p[1], a), mul(p[2], a), a],
    }
}

/// Undo [`premul`].
#[inline]
pub fn unpremul(p: Px) -> Px {
    match p[3] {
        255 => p,
        0 => [0; 4],
        a => {
            let k = a as u32;
            let f = |c: u8| ((c as u32 * 255 + k / 2) / k).min(255) as u8;
            [f(p[0]), f(p[1]), f(p[2]), a]
        }
    }
}

/// `globalCompositeOperation`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BlendOp {
    #[default]
    SourceOver,
    SourceIn,
    SourceOut,
    SourceAtop,
    DestinationOver,
    DestinationIn,
    DestinationOut,
    DestinationAtop,
    Lighter,
    Copy,
    Xor,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

const OPS: [(&str, BlendOp); 26] = [
    ("source-over", BlendOp::SourceOver),
    ("source-in", BlendOp::SourceIn),
    ("source-out", BlendOp::SourceOut),
    ("source-atop", BlendOp::SourceAtop),
    ("destination-over", BlendOp::DestinationOver),
    ("destination-in", BlendOp::DestinationIn),
    ("destination-out", BlendOp::DestinationOut),
    ("destination-atop", BlendOp::DestinationAtop),
    ("lighter", BlendOp::Lighter),
    ("copy", BlendOp::Copy),
    ("xor", BlendOp::Xor),
    ("multiply", BlendOp::Multiply),
    ("screen", BlendOp::Screen),
    ("overlay", BlendOp::Overlay),
    ("darken", BlendOp::Darken),
    ("lighten", BlendOp::Lighten),
    ("color-dodge", BlendOp::ColorDodge),
    ("color-burn", BlendOp::ColorBurn),
    ("hard-light", BlendOp::HardLight),
    ("soft-light", BlendOp::SoftLight),
    ("difference", BlendOp::Difference),
    ("exclusion", BlendOp::Exclusion),
    ("hue", BlendOp::Hue),
    ("saturation", BlendOp::Saturation),
    ("color", BlendOp::Color),
    ("luminosity", BlendOp::Luminosity),
];

impl BlendOp {
    pub fn parse(s: &str) -> Option<BlendOp> {
        OPS.iter().find(|(n, _)| *n == s).map(|&(_, o)| o)
    }

    pub fn name(self) -> &'static str {
        OPS.iter().find(|(_, o)| *o == self).map_or("", |(n, _)| n)
    }

    /// Does a transparent source change the backdrop? Such an operation
    /// reaches the whole clip region, not just the shape.
    pub fn unbounded(self) -> bool {
        use BlendOp::*;
        matches!(
            self,
            SourceIn | SourceOut | DestinationIn | DestinationAtop | Copy
        )
    }

    /// `s` composited onto `d`, both premultiplied.
    #[inline]
    pub fn apply(self, s: Px, d: Px) -> Px {
        use BlendOp::*;
        // the Porter-Duff operators: s * fa + d * fb
        let (sa, da) = (s[3], d[3]);
        let (fa, fb) = match self {
            SourceOver => (255, 255 - sa),
            SourceIn => (da, 0),
            SourceOut => (255 - da, 0),
            SourceAtop => (da, 255 - sa),
            DestinationOver => (255 - da, 255),
            DestinationIn => (0, sa),
            DestinationOut => (0, 255 - sa),
            DestinationAtop => (255 - da, sa),
            Xor => (255 - da, 255 - sa),
            Copy => (255, 0),
            Lighter => (255, 255),
            _ => return self.blend(s, d),
        };
        std::array::from_fn(|i| mul(s[i], fa).saturating_add(mul(d[i], fb)))
    }

    /// The blend modes of Compositing and Blending Level 1.
    fn blend(self, s: Px, d: Px) -> Px {
        if s[3] == 0 {
            return d;
        }
        if d[3] == 0 {
            return s;
        }
        let f = |p: Px| p.map(|c| c as f32 / 255.0);
        let (s, d) = (f(s), f(d));
        let (sa, da) = (s[3], d[3]);
        let cs: [f32; 3] = std::array::from_fn(|i| (s[i] / sa).min(1.0));
        let cb: [f32; 3] = std::array::from_fn(|i| (d[i] / da).min(1.0));
        let b: [f32; 3] = match self {
            BlendOp::Hue => set_lum(set_sat(cs, sat(cb)), lum(cb)),
            BlendOp::Saturation => set_lum(set_sat(cb, sat(cs)), lum(cb)),
            BlendOp::Color => set_lum(cs, lum(cb)),
            BlendOp::Luminosity => set_lum(cb, lum(cs)),
            _ => std::array::from_fn(|i| self.channel(cb[i], cs[i])),
        };
        let out = |v: f32| (v * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
        let c = |i: usize| out(s[i] * (1.0 - da) + d[i] * (1.0 - sa) + sa * da * b[i]);
        [c(0), c(1), c(2), out(sa + da - sa * da)]
    }

    /// One channel of a separable blend mode: backdrop `b`, source `s`.
    fn channel(self, b: f32, s: f32) -> f32 {
        let hard = |b: f32, s: f32| {
            if s <= 0.5 {
                b * 2.0 * s
            } else {
                let t = 2.0 * s - 1.0;
                b + t - b * t
            }
        };
        match self {
            BlendOp::Multiply => b * s,
            BlendOp::Screen => b + s - b * s,
            BlendOp::Overlay => hard(s, b),
            BlendOp::HardLight => hard(b, s),
            BlendOp::Darken => b.min(s),
            BlendOp::Lighten => b.max(s),
            BlendOp::ColorDodge => {
                if b <= 0.0 {
                    0.0
                } else if s >= 1.0 {
                    1.0
                } else {
                    (b / (1.0 - s)).min(1.0)
                }
            }
            BlendOp::ColorBurn => {
                if b >= 1.0 {
                    1.0
                } else if s <= 0.0 {
                    0.0
                } else {
                    1.0 - ((1.0 - b) / s).min(1.0)
                }
            }
            BlendOp::SoftLight => {
                if s <= 0.5 {
                    b - (1.0 - 2.0 * s) * b * (1.0 - b)
                } else {
                    let g = if b <= 0.25 {
                        ((16.0 * b - 12.0) * b + 4.0) * b
                    } else {
                        b.sqrt()
                    };
                    b + (2.0 * s - 1.0) * (g - b)
                }
            }
            BlendOp::Difference => (b - s).abs(),
            BlendOp::Exclusion => b + s - 2.0 * b * s,
            _ => s,
        }
    }
}

fn lum(c: [f32; 3]) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

fn sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

fn set_lum(c: [f32; 3], l: f32) -> [f32; 3] {
    let d = l - lum(c);
    let c = c.map(|v| v + d);
    let l = lum(c);
    let (n, x) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
    c.map(|mut v| {
        if n < 0.0 {
            v = l + (v - l) * l / (l - n);
        }
        if x > 1.0 {
            v = l + (v - l) * (1.0 - l) / (x - l);
        }
        v
    })
}

fn set_sat(c: [f32; 3], s: f32) -> [f32; 3] {
    let (n, x) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
    if x <= n {
        return [0.0; 3];
    }
    c.map(|v| (v - n) * s / (x - n))
}

/// What colours a shape: premultiplied pixels, a row at a time.
pub trait Paint {
    /// The pixels of row `y` from column `x` on.
    fn row(&self, x: i32, y: i32, out: &mut [Px]);
    /// The one colour of every pixel, if there is one.
    fn solid(&self) -> Option<Px> {
        None
    }
}

impl Paint for Color {
    fn row(&self, _: i32, _: i32, out: &mut [Px]) {
        out.fill(premul([self.r, self.g, self.b, self.a]));
    }
    fn solid(&self) -> Option<Px> {
        Some(premul([self.r, self.g, self.b, self.a]))
    }
}

/// Which pixels a shape covers, and how much.
pub enum Cover {
    /// Whole pixels.
    Rect(Rect),
    /// Partial coverage, with the span of each row that may be covered.
    Mask(Mask, Vec<Span>),
}

impl Cover {
    pub fn rect(&self) -> Rect {
        match self {
            Cover::Rect(r) => *r,
            Cover::Mask(m, _) => m.rect,
        }
    }
}

/// A shape in device pixels.
pub enum Shape {
    Polys(Vec<Poly>, FillRule),
    /// Outlines (non-zero rule) and glyph images.
    Text(Vec<Poly>, Vec<PlacedGlyph>),
}

/// A glyph image with the pixel its pen position falls on.
pub type PlacedGlyph = (Arc<GlyphBitmap>, i32, i32);

impl Shape {
    pub fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Shape {
        Shape::Polys(
            vec![vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)]],
            FillRule::NonZero,
        )
    }

    /// The whole-pixel rectangle this shape is, if it is one.
    fn whole_rect(&self) -> Option<Rect> {
        let Shape::Polys(p, _) = self else {
            return None;
        };
        let [p] = &p[..] else { return None };
        let [a, b, c, d] = p[..] else { return None };
        let straight = (a.1 == b.1 && b.0 == c.0 && c.1 == d.1 && d.0 == a.0)
            || (a.0 == b.0 && b.1 == c.1 && c.0 == d.0 && d.1 == a.1);
        const FAR: f32 = (1 << 24) as f32;
        if !straight
            || [a.0, a.1, c.0, c.1]
                .iter()
                .any(|v| v.fract() != 0.0 || v.abs() > FAR)
        {
            return None;
        }
        let (x0, x1) = (a.0.min(c.0) as i32, a.0.max(c.0) as i32);
        let (y0, y1) = (a.1.min(c.1) as i32, a.1.max(c.1) as i32);
        Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
    }

    /// The shape's coverage inside `within`; `None` when it has none there
    /// or would take more than [`MAX_SHAPE_WORK`].
    pub fn cover(&self, within: Rect) -> Option<Cover> {
        if let Some(r) = self.whole_rect() {
            let r = r.intersect(&within);
            return (!r.is_empty()).then_some(Cover::Rect(r));
        }
        let filled = |p: &[Poly], rule| {
            let area = within.w.max(0) as u64 * within.h.max(0) as u64;
            if raster::work(p, within) > area + MAX_SHAPE_WORK {
                return None;
            }
            coverage_spans(p, rule, within)
        };
        match self {
            Shape::Polys(p, rule) => filled(p, *rule).map(|(m, s)| Cover::Mask(m, s)),
            Shape::Text(p, gs) => {
                let outlines = if p.is_empty() {
                    None
                } else {
                    filled(p, FillRule::NonZero)
                };
                glyph_cover(outlines.map(|o| o.0), gs, within)
            }
        }
    }
}

/// Where a glyph image goes.
fn place((g, x, y): &PlacedGlyph) -> Rect {
    Rect::new(
        x.saturating_add(g.left),
        y.saturating_sub(g.top),
        g.width as i32,
        g.height as i32,
    )
}

/// The coverage of glyph images and `more`.
fn glyph_cover(more: Option<Mask>, gs: &[PlacedGlyph], within: Rect) -> Option<Cover> {
    let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    let images = gs.iter().map(|g| place(g).intersect(&within));
    for r in images.chain(more.as_ref().map(|m| m.rect)) {
        if !r.is_empty() {
            (x0, y0) = (x0.min(r.x), y0.min(r.y));
            (x1, y1) = (x1.max(r.right()), y1.max(r.bottom()));
        }
    }
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    let rect = Rect::new(x0, y0, x1 - x0, y1 - y0);
    let w = rect.w as usize;
    let mut cov = vec![0u8; w * rect.h as usize];
    let images = gs.iter().map(|g| (place(g), &g.0.coverage));
    for (at, from) in images.chain(more.as_ref().map(|m| (m.rect, &m.cov))) {
        let r = at.intersect(&rect);
        for y in r.y..r.bottom() {
            let src = &from[(y - at.y) as usize * at.w as usize..][..at.w as usize];
            let dst = &mut cov[(y - rect.y) as usize * w..][..w];
            for x in r.x..r.right() {
                let o = &mut dst[(x - rect.x) as usize];
                *o = o.saturating_add(src[(x - at.x) as usize]);
            }
        }
    }
    let spans = vec![(0, rect.w as u32); rect.h as usize];
    Some(Cover::Mask(Mask { rect, cov }, spans))
}

/// The image of a colour glyph under a transform of the pixels around its
/// pen position.
pub fn transformed(g: &GlyphBitmap, m: Affine) -> Option<PlacedGlyph> {
    let colors = g.colors.as_ref()?;
    let (left, top) = (g.left as f64, -g.top as f64);
    let (w, h) = (g.width as f64, g.height as f64);
    let corners =
        [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)].map(|(x, y)| apply(&m, left + x, top + y));
    let least = |v: [f64; 4]| v.into_iter().fold(f64::MAX, f64::min).floor();
    let (x0, y0) = (least(corners.map(|c| c.0)), least(corners.map(|c| c.1)));
    let x1 = -least(corners.map(|c| -c.0));
    let y1 = -least(corners.map(|c| -c.1));
    let near = [x0, y0, x1, y1].iter().all(|v| v.abs() < 1e6);
    if !near || (x1 - x0) * (y1 - y0) > MAX_GLYPH_PIXELS as f64 {
        return None;
    }
    let det = m[0] * m[3] - m[1] * m[2];
    if det.abs() < 1e-9 || x1 <= x0 || y1 <= y0 {
        return None;
    }
    let back = |x: f64, y: f64| {
        let (x, y) = (x - m[4], y - m[5]);
        ((m[3] * x - m[2] * y) / det, (m[0] * y - m[1] * x) / det)
    };
    let (dw, dh) = ((x1 - x0) as usize, (y1 - y0) as usize);
    let inked = !colors.ink.is_empty();
    let mut out = Colors::default();
    let mut coverage = Vec::with_capacity(dw * dh);
    let (gw, gh) = (g.width as i64, g.height as i64);
    for i in 0..dw * dh {
        let (x, y) = back(x0 + (i % dw) as f64 + 0.5, y0 + (i / dw) as f64 + 0.5);
        let (x, y) = (x - left - 0.5, y - top - 0.5);
        let (fx, fy) = (x - x.floor(), y - y.floor());
        let (x, y) = (x.floor() as i64, y.floor() as i64);
        let mut sum = [0.0; 5];
        for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            let (x, y) = (x + dx, y + dy);
            if (0..gw).contains(&x) && (0..gh).contains(&y) {
                let i = (y * gw + x) as usize;
                let k =
                    (if dx == 0 { 1.0 - fx } else { fx }) * (if dy == 0 { 1.0 - fy } else { fy });
                let [red, green, blue] = colors.rgb[i];
                let ink = if inked { colors.ink[i] } else { 0 };
                for (s, v) in sum.iter_mut().zip([red, green, blue, g.coverage[i], ink]) {
                    *s += k * v as f64;
                }
            }
        }
        let [r, g, b, a, ink] = sum.map(|v| (v + 0.5) as u8);
        out.rgb.push([r, g, b]);
        coverage.push(a);
        if inked {
            out.ink.push(ink);
        }
    }
    let image = GlyphBitmap {
        width: dw as u32,
        height: dh as u32,
        left: 0,
        top: 0,
        coverage,
        colors: Some(out),
    };
    Some((Arc::new(image), x0 as i32, y0 as i32))
}

/// The paint of text: colour glyphs in their own colours, the rest in
/// `ink`.
pub struct TextPaint<'a> {
    pub ink: &'a dyn Paint,
    pub glyphs: &'a [PlacedGlyph],
}

impl Paint for TextPaint<'_> {
    fn row(&self, x: i32, y: i32, out: &mut [Px]) {
        self.ink.row(x, y, out);
        let row = Rect::new(x, y, out.len() as i32, 1);
        for g in self.glyphs.iter().filter(|g| g.0.colors.is_some()) {
            let at = place(g);
            let r = at.intersect(&row);
            for x in r.x..r.right() {
                let i = (y - at.y) as usize * at.w as usize + (x - at.x) as usize;
                let o = &mut out[(x - row.x) as usize];
                let [red, green, blue, _] = unpremul(*o);
                if let Some(p) = g.0.color_at(i, [red, green, blue]).filter(|p| p[3] > 0) {
                    // the cover has the glyph's alpha
                    let [r, g, b, _] = unpremul(p);
                    *o = scale([r, g, b, 255], o[3]);
                }
            }
        }
    }
}

/// The clip region: a rectangle, with partial coverage when it isn't one.
#[derive(Clone)]
pub struct Clip {
    pub rect: Rect,
    pub mask: Option<Rc<Mask>>,
}

impl Clip {
    pub fn all(w: u32, h: u32) -> Clip {
        Clip {
            rect: Rect::new(0, 0, w as i32, h as i32),
            mask: None,
        }
    }

    /// This region and `shape`.
    pub fn intersect(&self, shape: &Shape) -> Clip {
        match shape.cover(self.rect) {
            None => Clip {
                rect: Rect::new(0, 0, 0, 0),
                mask: None,
            },
            Some(Cover::Rect(rect)) => Clip {
                rect,
                mask: self.mask.clone(),
            },
            Some(Cover::Mask(mut m, _)) => {
                if let Some(old) = &self.mask {
                    let w = m.rect.w as usize;
                    for (i, v) in m.cov.iter_mut().enumerate() {
                        if *v != 0 {
                            let (x, y) = ((i % w) as i32, (i / w) as i32);
                            *v = mul(*v, old.get(m.rect.x + x, m.rect.y + y));
                        }
                    }
                }
                Clip {
                    rect: m.rect,
                    mask: Some(Rc::new(m)),
                }
            }
        }
    }
}

/// A mask's row `y` from column `x` on.
fn mask_row(m: &Mask, x: i32, y: i32) -> &[u8] {
    let w = m.rect.w as usize;
    let row = &m.cov[(y - m.rect.y) as usize * w..][..w];
    &row[(x - m.rect.x) as usize..]
}

/// Source-over for one pixel.
#[inline]
fn over(d: &mut [u8], s: Px) {
    match s[3] {
        0 => {}
        255 => d.copy_from_slice(&s),
        a => {
            for j in 0..4 {
                d[j] = s[j].saturating_add(mul(d[j], 255 - a));
            }
        }
    }
}

/// Premultiplied RGBA8 pixels.
#[derive(Clone)]
pub struct Pixmap {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl Pixmap {
    /// Transparent black.
    pub fn new(width: u32, height: u32) -> Pixmap {
        Pixmap {
            width,
            height,
            data: vec![0; width as usize * height as usize * 4],
        }
    }

    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.width as i32, self.height as i32)
    }

    fn row_mut(&mut self, y: i32, x0: i32, x1: i32) -> &mut [u8] {
        let s = self.width as usize * 4;
        &mut self.data[y as usize * s..][x0 as usize * 4..x1 as usize * 4]
    }

    /// The pixels of `r`, transparent outside the pixmap.
    pub fn crop(&self, r: Rect) -> Pixmap {
        let mut out = Pixmap::new(r.w.max(0) as u32, r.h.max(0) as u32);
        out.put(
            self,
            Rect::new(-r.x, -r.y, self.width as i32, self.height as i32),
            None,
        );
        out
    }

    /// Copy `src` over the pixels at `at` (its size is `src`'s), only
    /// inside `only`: no blending.
    pub fn put(&mut self, src: &Pixmap, at: Rect, only: Option<Rect>) {
        let mut r = at.intersect(&self.bounds());
        if let Some(o) = only {
            r = r.intersect(&o);
        }
        if r.is_empty() {
            return;
        }
        let n = r.w as usize * 4;
        for y in r.y..r.bottom() {
            let i = ((y - at.y) as usize * src.width as usize + (r.x - at.x) as usize) * 4;
            self.row_mut(y, r.x, r.right())
                .copy_from_slice(&src.data[i..i + n]);
        }
    }

    /// Make every pixel of `r` transparent.
    pub fn clear(&mut self, r: Rect) {
        let r = r.intersect(&self.bounds());
        for y in r.y..r.bottom() {
            self.row_mut(y, r.x, r.right()).fill(0);
        }
    }

    /// Make every pixel of `r` opaque (a canvas without alpha).
    pub fn make_opaque(&mut self, r: Rect) {
        let r = r.intersect(&self.bounds());
        for y in r.y..r.bottom() {
            for p in self.row_mut(y, r.x, r.right()).chunks_exact_mut(4) {
                p[3] = 255;
            }
        }
    }

    /// Composite `paint`, times `alpha`, through `cover` and `clip`.
    pub fn composite(
        &mut self,
        cover: &Cover,
        paint: &dyn Paint,
        alpha: u8,
        op: BlendOp,
        clip: &Clip,
    ) {
        let bounds = clip.rect.intersect(&self.bounds());
        let shape = cover.rect().intersect(&bounds);
        let area = if op.unbounded() { bounds } else { shape };
        if area.is_empty() || (alpha == 0 && !op.unbounded()) {
            return;
        }
        let solid = paint.solid().map(|c| scale(c, alpha));
        if op == BlendOp::SourceOver && clip.mask.is_none() {
            if let (Some(c), Cover::Rect(_)) = (solid, cover) {
                return self.fill(area, c);
            }
        }
        let mut src: Vec<Px> = vec![solid.unwrap_or_default(); area.w as usize];
        for y in area.y..area.bottom() {
            // the covered columns of this row
            let (mut a, mut b) = (shape.x, shape.right());
            if y < shape.y || y >= shape.bottom() {
                (a, b) = (0, 0);
            } else if let Cover::Mask(m, spans) = cover {
                let (s0, s1) = spans[(y - m.rect.y) as usize];
                a = a.max(m.rect.x + s0 as i32);
                b = b.min(m.rect.x + s1 as i32);
            }
            let covered = a < b;
            if op.unbounded() {
                let row = self.row_mut(y, area.x, area.right());
                let k = |x: i32| clip.mask.as_ref().map_or(255, |m| m.get(x, y));
                let n = if covered { (b - a) as usize } else { 0 };
                if solid.is_none() && n > 0 {
                    paint.row(a, y, &mut src[..n]);
                }
                for (i, d) in row.chunks_exact_mut(4).enumerate() {
                    let x = area.x + i as i32;
                    let k = k(x);
                    if k == 0 {
                        continue;
                    }
                    let mut s = [0; 4];
                    if covered && x >= a && x < b {
                        s = src[(x - a) as usize];
                        if solid.is_none() {
                            s = scale(s, alpha);
                        }
                        if let Cover::Mask(m, _) = cover {
                            s = scale(s, m.get(x, y));
                        }
                    }
                    let old = [d[0], d[1], d[2], d[3]];
                    let new = op.apply(s, old);
                    for j in 0..4 {
                        d[j] = if k == 255 {
                            new[j]
                        } else {
                            mul(new[j], k).saturating_add(mul(old[j], 255 - k))
                        };
                    }
                }
                continue;
            }
            if !covered {
                continue;
            }
            let n = (b - a) as usize;
            let src = &mut src[..n];
            if solid.is_none() {
                paint.row(a, y, src);
            }
            let cov = match cover {
                Cover::Rect(_) => None,
                Cover::Mask(m, _) => Some(&mask_row(m, a, y)[..n]),
            };
            let clip = clip.mask.as_ref().map(|m| &mask_row(m, a, y)[..n]);
            let row = self.row_mut(y, a, b);
            if op == BlendOp::SourceOver && cov.is_none() && clip.is_none() && alpha == 255 {
                for (s, d) in src.iter().zip(row.chunks_exact_mut(4)) {
                    over(d, *s);
                }
                continue;
            }
            for (i, d) in row.chunks_exact_mut(4).enumerate() {
                let mut k = cov.map_or(255, |c| c[i]);
                if let Some(c) = clip {
                    k = mul(k, c[i]);
                }
                if solid.is_none() {
                    k = mul(k, alpha);
                }
                if k == 0 {
                    continue;
                }
                let s = scale(src[i], k);
                if op == BlendOp::SourceOver {
                    over(d, s);
                } else {
                    let new = op.apply(s, [d[0], d[1], d[2], d[3]]);
                    d.copy_from_slice(&new);
                }
            }
        }
    }

    /// Source-over with one colour on whole pixels.
    fn fill(&mut self, r: Rect, c: Px) {
        if c[3] == 0 {
            return;
        }
        for y in r.y..r.bottom() {
            for d in self.row_mut(y, r.x, r.right()).chunks_exact_mut(4) {
                if c[3] == 255 {
                    d.copy_from_slice(&c);
                } else {
                    for j in 0..4 {
                        d[j] = c[j].saturating_add(mul(d[j], 255 - c[3]));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Color = Color::rgb(255, 0, 0);
    const BLUE: Color = Color::rgb(0, 0, 255);

    fn px(p: &Pixmap, x: i32, y: i32) -> Px {
        let i = (y as usize * p.width as usize + x as usize) * 4;
        p.data[i..i + 4].try_into().unwrap()
    }

    /// A red square at 0..6 and a blue one at 3..9, drawn with `op`: the
    /// pixels only red, both, only blue, neither.
    fn squares(op: BlendOp) -> [Px; 4] {
        let mut p = Pixmap::new(10, 10);
        let clip = Clip::all(10, 10);
        let sq = |a: f32| {
            Shape::rect(a, a, a + 6.0, a + 6.0)
                .cover(clip.rect)
                .unwrap()
        };
        p.composite(&sq(0.0), &RED, 255, BlendOp::SourceOver, &clip);
        p.composite(&sq(3.0), &BLUE, 255, op, &clip);
        [(1, 1), (4, 4), (7, 7), (9, 0)].map(|(x, y)| px(&p, x, y))
    }

    #[test]
    fn porter_duff_operators() {
        use BlendOp::*;
        let (r, b, o) = ([255, 0, 0, 255], [0, 0, 255, 255], [0; 4]);
        for (op, want) in [
            (SourceOver, [r, b, b, o]),
            (SourceIn, [o, b, o, o]),
            (SourceOut, [o, o, b, o]),
            (SourceAtop, [r, b, o, o]),
            (DestinationOver, [r, r, b, o]),
            (DestinationIn, [o, r, o, o]),
            (DestinationOut, [r, o, o, o]),
            (DestinationAtop, [o, r, b, o]),
            (Lighter, [r, [255, 0, 255, 255], b, o]),
            (Copy, [o, b, b, o]),
            (Xor, [r, o, b, o]),
        ] {
            assert_eq!(squares(op), want, "{op:?}");
        }
    }

    #[test]
    fn blend_modes() {
        use BlendOp::*;
        let (s, d) = ([200, 100, 50, 255], [100, 150, 250, 255]);
        for (op, want) in [
            (Multiply, [78, 59, 49]),
            (Screen, [222, 191, 251]),
            (Darken, [100, 100, 50]),
            (Lighten, [200, 150, 250]),
            (Difference, [100, 50, 200]),
            (Exclusion, [143, 132, 202]),
            (Overlay, [157, 127, 247]),
            (HardLight, [188, 118, 98]),
            (ColorDodge, [255, 247, 255]),
            (ColorBurn, [57, 0, 230]),
        ] {
            let got = op.apply(s, d);
            for i in 0..3 {
                let near = (got[i] as i32 - want[i]).abs() <= 1;
                assert!(near, "{op:?}: {got:?}, not {want:?}");
            }
            assert_eq!(got[3], 255);
        }
        // a non-separable mode keeps the backdrop's luminosity
        let l = |p: Px| 0.3 * p[0] as f32 + 0.59 * p[1] as f32 + 0.11 * p[2] as f32;
        for op in [Hue, Saturation, Color] {
            assert!((l(op.apply(s, d)) - l(d)).abs() < 2.0, "{op:?}");
        }
        assert!((l(Luminosity.apply(s, d)) - l(s)).abs() < 2.0);
    }

    #[test]
    fn every_operation_has_its_name() {
        for (n, op) in OPS {
            assert_eq!(BlendOp::parse(n), Some(op));
            assert_eq!(op.name(), n);
            // a transparent source changes nothing unless it is unbounded
            let d = [10, 20, 30, 200];
            assert_eq!(op.apply([0; 4], d) == d, !op.unbounded(), "{n}");
        }
        assert_eq!(BlendOp::parse("Source-Over"), None);
    }

    #[test]
    fn premultiplying_round_trips() {
        for a in [1u8, 7, 128, 254, 255] {
            for c in 0..=a {
                let p = [c, 0, a, a];
                assert_eq!(premul(unpremul(p)), p);
            }
        }
        assert_eq!(premul([9, 9, 9, 0]), [0; 4]);
    }

    #[test]
    fn clips_intersect() {
        let all = Clip::all(20, 20);
        let a = all.intersect(&Shape::rect(2.0, 2.0, 12.0, 12.0));
        assert!(a.mask.is_none());
        assert_eq!(a.rect, Rect::new(2, 2, 10, 10));
        let half = a.intersect(&Shape::rect(0.0, 0.0, 6.5, 20.0));
        let both = half.intersect(&Shape::rect(4.0, 4.0, 20.0, 20.0));
        let mut p = Pixmap::new(20, 20);
        let cover = Cover::Rect(all.rect);
        p.composite(&cover, &RED, 255, BlendOp::SourceOver, &both);
        assert_eq!(px(&p, 4, 4), [255, 0, 0, 255]);
        assert_eq!(px(&p, 6, 5)[3], 128);
        assert_eq!(px(&p, 7, 5), [0; 4]);
        assert_eq!(px(&p, 3, 5), [0; 4]);
        assert_eq!(px(&p, 4, 12), [0; 4]);
        // a copy clears only inside the clip
        p.composite(
            &Cover::Rect(Rect::new(0, 0, 1, 1)),
            &BLUE,
            255,
            BlendOp::Copy,
            &a,
        );
        assert_eq!(px(&p, 4, 4), [0; 4]);
        // nothing left
        let none = a.intersect(&Shape::rect(15.0, 15.0, 18.0, 18.0));
        p.composite(&cover, &RED, 255, BlendOp::Copy, &none);
        assert_eq!(px(&p, 16, 16), [0; 4]);
    }

    #[test]
    fn hostile_shapes_are_bounded() {
        let r = Rect::new(0, 0, 100, 100);
        // a million edges, each crossing every row
        let zigzag: Poly = (0..2_000_000)
            .map(|i| (i as f32 % 100.0, if i % 2 == 0 { -1e30 } else { 1e30 }))
            .collect();
        assert!(Shape::Polys(vec![zigzag], FillRule::EvenOdd)
            .cover(r)
            .is_none());
        let huge = Shape::rect(-1e30, -1e30, 1e30, 1e30);
        assert_eq!(huge.cover(r).unwrap().rect(), r);
        assert!(Shape::rect(f32::NAN, 0.0, 5.0, 5.0).cover(r).is_none());
    }

    #[test]
    fn crop_and_put() {
        let mut p = Pixmap::new(4, 4);
        p.composite(
            &Cover::Rect(Rect::new(1, 1, 2, 2)),
            &RED,
            255,
            BlendOp::SourceOver,
            &Clip::all(4, 4),
        );
        let c = p.crop(Rect::new(-1, 2, 4, 9));
        assert_eq!((c.width, c.height), (4, 9));
        assert_eq!(px(&c, 2, 0), [255, 0, 0, 255]);
        assert_eq!(px(&c, 1, 0), [0; 4]);
        let mut q = Pixmap::new(4, 4);
        q.put(&c, Rect::new(2, 3, 4, 9), Some(Rect::new(0, 0, 4, 4)));
        assert_eq!(px(&q, 3, 3), [0; 4]);
        q.put(&c, Rect::new(1, 3, 4, 9), None);
        assert_eq!(px(&q, 3, 3), [255, 0, 0, 255]);
    }
}
