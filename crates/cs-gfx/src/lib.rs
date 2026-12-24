//! # cs-gfx — a small software 2D renderer
//!
//! Draws into a [`cs_api::Frame`] (opaque RGBA8): solid and alpha-blended
//! rectangles with anti-aliased fractional edges, rounded rectangles,
//! CSS-style borders, linear gradients, scaled images (bilinear up,
//! area-averaging down) and anti-aliased text from `cs-font`. All drawing
//! is clipped to a stack of clip rectangles.

pub mod canvas2d;
pub mod canvas2d_paint;
pub mod filter;
pub mod layer;
pub mod raster;
mod rounded;
pub mod shadow;
pub mod trace;

pub use layer::Layer;
pub use raster::FillRule;
pub use trace::Trace;

use std::sync::atomic::{AtomicU64, Ordering};

use cs_api::{Frame, Rect};
use cs_font::{FontDb, FontSpec, GlyphBitmap, ShapedRun};
use trace::Key;

/// Straight-alpha RGBA color.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const BLACK: Color = Color {
        r: 0,
        g: 0,
        b: 0,
        a: 255,
    };
    pub const WHITE: Color = Color {
        r: 255,
        g: 255,
        b: 255,
        a: 255,
    };
    pub const TRANSPARENT: Color = Color {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };
    pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
        Color { r, g, b, a: 255 }
    }
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
        Color { r, g, b, a }
    }
    pub fn with_alpha(self, a: f32) -> Color {
        Color {
            a: (self.a as f32 * a.clamp(0.0, 1.0)).round() as u8,
            ..self
        }
    }
}

/// Rectangle with float coordinates (CSS layout positions are fractional).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> RectF {
        RectF { x, y, w, h }
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn is_empty(&self) -> bool {
        self.w <= 0.0 || self.h <= 0.0
    }
    /// Smallest integer rect containing this one, with edges clamped to
    /// ±2^24 px: far past any canvas, and close enough to zero that the
    /// integer width and edges can't overflow.
    pub fn round_out(&self) -> Rect {
        const FAR: f32 = (1 << 24) as f32;
        let i = |v: f32| v.clamp(-FAR, FAR) as i32;
        let x0 = i(self.x.floor());
        let y0 = i(self.y.floor());
        let x1 = i(self.right().ceil());
        let y1 = i(self.bottom().ceil());
        Rect::new(x0, y0, x1 - x0, y1 - y0)
    }
    pub fn inset(&self, t: f32, r: f32, b: f32, l: f32) -> RectF {
        RectF::new(
            self.x + l,
            self.y + t,
            (self.w - l - r).max(0.0),
            (self.h - t - b).max(0.0),
        )
    }
    pub fn intersect(&self, o: &RectF) -> RectF {
        let x0 = self.x.max(o.x);
        let y0 = self.y.max(o.y);
        let x1 = self.right().min(o.right());
        let y1 = self.bottom().min(o.bottom());
        RectF::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
    }
}

/// How [`Canvas::draw_image_sampled`] picks source pixels for a scaled image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sampling {
    /// Bilinear when enlarging, a box average when shrinking.
    Smooth,
    /// The source pixel under each destination pixel's centre
    /// (`image-rendering: pixelated`).
    Nearest,
}

/// An image to draw (straight-alpha RGBA8).
pub struct Image<'a> {
    pub width: u32,
    pub height: u32,
    pub data: &'a [u8],
    /// No other image has it.
    pub id: Option<ImageId>,
}

/// Tells images apart without looking at their pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageId(u64);

impl Default for ImageId {
    /// A new one.
    fn default() -> ImageId {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        ImageId(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BorderStyle {
    None,
    Solid,
    Dashed,
    Dotted,
    Double,
    /// A ridge or groove side: `colors[i]` paints the outer half of the
    /// side and this colour the inner half.
    TwoTone(Color),
}

impl Color {
    /// Blink's `Color::Dark()`: the colour of the shaded side of an inset,
    /// outset, ridge or groove border.
    pub fn dark(self) -> Color {
        if (self.r, self.g, self.b) == (0, 0, 0) {
            return Color::rgba(0, 0, 0, self.a);
        }
        let v = self.r.max(self.g).max(self.b) as f32 / 255.0;
        let m = ((v - 0.33) / v).max(0.0);
        let f = |c: u8| (c as f32 * m).round() as u8;
        Color::rgba(f(self.r), f(self.g), f(self.b), self.a)
    }

    /// Blink's `Color::Light()`.
    pub fn light(self) -> Color {
        if (self.r, self.g, self.b) == (0, 0, 0) {
            return Color::rgba(0x54, 0x54, 0x54, self.a);
        }
        let v = self.r.max(self.g).max(self.b) as f32 / 255.0;
        let m = (v + 0.33).min(1.0) / v;
        let f = |c: u8| (c as f32 * m).min(255.0) as u8;
        Color::rgba(f(self.r), f(self.g), f(self.b), self.a)
    }
}

/// Blink's `SelectBestDashGap`: the gap nearest to `gap` that lets a whole
/// number of `dash`es fill `len`, starting and ending on a dash. Returns
/// the number of dashes and the gap.
fn best_dash_gap(len: f32, dash: f32, gap: f32) -> (u32, f32) {
    let min_n = ((len + gap) / (dash + gap)).floor();
    if min_n < 2.0 {
        return (min_n.max(1.0) as u32, gap);
    }
    let max_n = min_n + 1.0;
    let min_gap = (len - min_n * dash) / (min_n - 1.0);
    let max_gap = (len - max_n * dash) / (max_n - 1.0);
    if max_gap <= 0.0 || (min_gap - gap).abs() < (max_gap - gap).abs() {
        (min_n as u32, min_gap)
    } else {
        (max_n as u32, max_gap)
    }
}

/// Source-over onto a pixel. On an opaque frame only the colour changes; on
/// a transparent one (a [`Layer`]) the result is premultiplied and the alpha
/// grows. An alpha of 254 is left alone: text mode marks pixels with it.
#[inline]
fn blend(dst: &mut [u8], c: Color, cov: u32) {
    // cov in 0..=255, combined with the color's alpha
    let a = (c.a as u32 * cov + 127) / 255;
    if a == 0 {
        return;
    }
    if a >= 255 {
        dst[0] = c.r;
        dst[1] = c.g;
        dst[2] = c.b;
        dst[3] = 255;
        return;
    }
    let ia = 255 - a;
    if dst[3] < 254 {
        dst[3] = (a + (dst[3] as u32 * ia + 127) / 255).min(255) as u8;
    }
    dst[0] = ((c.r as u32 * a + dst[0] as u32 * ia + 127) / 255) as u8;
    dst[1] = ((c.g as u32 * a + dst[1] as u32 * ia + 127) / 255) as u8;
    dst[2] = ((c.b as u32 * a + dst[2] as u32 * ia + 127) / 255) as u8;
}

/// How [`Canvas::fill_path`] colours a pixel.
pub enum Shader<'a> {
    Solid(Color),
    /// The colour at a device pixel's centre (a gradient).
    Function(&'a dyn Fn(f32, f32) -> Color),
}

pub struct Canvas<'a> {
    pub frame: &'a mut Frame,
    clips: Vec<Rect>,
    /// `clips` for painting the whole frame, on a canvas [`Canvas::within`]
    /// a part of it.
    whole: Vec<Rect>,
    part: Rect,
    /// Where the drawing goes instead ([`Canvas::tracing`]).
    trace: Option<&'a mut Trace>,
}

/// The pixels under a rounded clip's corners, from
/// [`Canvas::begin_rounded_clip`].
pub struct CornerSave {
    r: RectF,
    rx: [f32; 4],
    ry: [f32; 4],
    boxes: [Rect; 4],
    saved: Vec<Vec<u8>>,
}

/// Whether (`sx`, `sy`) is inside the ellipse of the corner box it lies
/// in; `None` outside all four corner boxes.
fn corner(r: RectF, rx: &[f32; 4], ry: &[f32; 4], sx: f32, sy: f32) -> Option<bool> {
    // centre of each corner's ellipse
    let cs = [
        (r.x + rx[0], r.y + ry[0], -1.0, -1.0),
        (r.right() - rx[1], r.y + ry[1], 1.0, -1.0),
        (r.right() - rx[2], r.bottom() - ry[2], 1.0, 1.0),
        (r.x + rx[3], r.bottom() - ry[3], -1.0, 1.0),
    ];
    for (i, (cx, cy, kx, ky)) in cs.into_iter().enumerate() {
        if rx[i] > 0.0 && ry[i] > 0.0 && (sx - cx) * kx > 0.0 && (sy - cy) * ky > 0.0 {
            let (dx, dy) = ((sx - cx) / rx[i], (sy - cy) / ry[i]);
            return Some(dx * dx + dy * dy <= 1.0);
        }
    }
    None
}

/// Whether the point (`x`, `y`) is inside the rounded rectangle.
fn rrect_inside(r: RectF, rx: &[f32; 4], ry: &[f32; 4], x: f32, y: f32) -> bool {
    x >= r.x
        && x < r.right()
        && y >= r.y
        && y < r.bottom()
        && corner(r, rx, ry, x, y).unwrap_or(true)
}

/// The coverage (0..=255) of pixel (`x`, `y`) by the rounded rectangle `r`
/// with elliptical corners `rx`/`ry` (top-left, top-right, bottom-right,
/// bottom-left): 4x4 supersampled near corners, exact elsewhere.
fn rrect_cov(r: RectF, rx: &[f32; 4], ry: &[f32; 4], x: i32, y: i32) -> u32 {
    if r.is_empty() {
        return 0;
    }
    let (px, py) = (x as f32, y as f32);
    let near = (px < r.x + rx[0].max(rx[3]) + 1.0 || px + 1.0 > r.right() - rx[1].max(rx[2]) - 1.0)
        && (py < r.y + ry[0].max(ry[1]) + 1.0 || py + 1.0 > r.bottom() - ry[2].max(ry[3]) - 1.0);
    if !near {
        let cx = ((x + 1) as f32).min(r.right()) - px.max(r.x);
        let cy = ((y + 1) as f32).min(r.bottom()) - py.max(r.y);
        return ((cx * cy).clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    }
    let mut n = 0;
    for sy in 0..4 {
        for sx in 0..4 {
            let (ax, ay) = (px + (sx as f32 + 0.5) / 4.0, py + (sy as f32 + 0.5) / 4.0);
            let inside = corner(r, rx, ry, ax, ay)
                .unwrap_or(ax >= r.x && ax <= r.right() && ay >= r.y && ay <= r.bottom());
            n += inside as u32;
        }
    }
    n * 255 / 16
}

/// Pixels of row `y` that [`rrect_cov`] covers alike: all but those near a
/// corner or a side.
fn even_run(r: RectF, rx: &[f32; 4], ry: &[f32; 4], y: i32) -> std::ops::Range<i32> {
    let py = y as f32;
    let corners =
        py < r.y + ry[0].max(ry[1]) + 1.0 || py + 1.0 > r.bottom() - ry[2].max(ry[3]) - 1.0;
    let (left, right) = match corners {
        true => (rx[0].max(rx[3]) + 1.0, rx[1].max(rx[2]) + 1.0),
        false => (0.0, 0.0),
    };
    (r.x + left).ceil() as i32..(r.right() - right).floor() as i32
}

impl<'a> Canvas<'a> {
    pub fn new(frame: &'a mut Frame) -> Canvas<'a> {
        let b = frame.bounds();
        Canvas {
            frame,
            clips: vec![b],
            whole: vec![b],
            part: b,
            trace: None,
        }
    }

    /// A canvas on the same pixels that draws only within `clip` (and this
    /// one's clip).
    pub fn nested(&mut self, clip: Rect) -> Canvas<'_> {
        let whole = self.whole_clip().intersect(&clip);
        let clip = self.clip().intersect(&clip);
        Canvas {
            frame: self.frame,
            clips: vec![clip],
            whole: vec![whole],
            part: self.part,
            trace: self.trace.as_deref_mut(),
        }
    }

    pub fn clip(&self) -> Rect {
        *self.clips.last().unwrap()
    }

    /// The clip if everything were painted: what an intermediate result has
    /// to cover for it not to depend on which part is.
    pub fn whole_clip(&self) -> Rect {
        *self.whole.last().unwrap()
    }

    /// The part of the frame that is painted.
    pub fn part(&self) -> Rect {
        self.part
    }

    /// Restrict drawing to `r` (intersected with the current clip).
    pub fn push_clip(&mut self, r: Rect) {
        let c = self.clip().intersect(&r);
        self.clips.push(c);
        let c = self.whole_clip().intersect(&r);
        self.whole.push(c);
    }

    pub fn pop_clip(&mut self) {
        if self.clips.len() > 1 {
            self.clips.pop();
            self.whole.pop();
        }
    }

    pub fn clear(&mut self, c: Color) {
        let r = self.clip();
        if self.note(r, |k| {
            k.n(1).color(c);
        }) {
            return;
        }
        self.frame.fill_rect(r, [c.r, c.g, c.b, 255]);
    }

    /// Fill a rectangle with anti-aliased fractional edges.
    pub fn fill_rect(&mut self, r: RectF, c: Color) {
        if r.is_empty() || c.a == 0 {
            return;
        }
        let ir = r.round_out().intersect(&self.clip());
        if ir.is_empty()
            || self.note(ir, |k| {
                k.n(2).rect(&r).color(c);
            })
        {
            return;
        }
        let stride = self.frame.width as usize * 4;
        // fast path: pixel-aligned opaque rectangle
        let aligned =
            r.x.fract() == 0.0 && r.y.fract() == 0.0 && r.w.fract() == 0.0 && r.h.fract() == 0.0;
        for y in ir.y..ir.bottom() {
            let cy = ((y + 1) as f32).min(r.bottom()) - (y as f32).max(r.y);
            let row = &mut self.frame.pixels[y as usize * stride..][..stride];
            for x in ir.x..ir.right() {
                let cov = if aligned {
                    255
                } else {
                    let cx = ((x + 1) as f32).min(r.right()) - (x as f32).max(r.x);
                    ((cx * cy).clamp(0.0, 1.0) * 255.0 + 0.5) as u32
                };
                blend(&mut row[x as usize * 4..x as usize * 4 + 4], c, cov);
            }
        }
    }

    /// Fill polygons (device pixels, closed implicitly) with anti-aliased
    /// edges by `rule`: the SVG path fill. Clipped like everything else.
    pub fn fill_polygons(&mut self, polys: &[raster::Poly], rule: FillRule, c: Color) {
        let key = |k: &mut Key| {
            k.n(3 + rule as u64).polys(polys).color(c);
        };
        if c.a == 0 || self.note(trace::reach(polys), key) {
            return;
        }
        let Some(m) = raster::coverage(polys, rule, self.clip()) else {
            return;
        };
        let stride = self.frame.width as usize * 4;
        let w = m.rect.w as usize;
        for y in 0..m.rect.h as usize {
            let row = &mut self.frame.pixels[(m.rect.y as usize + y) * stride..][..stride];
            for (x, &cov) in m.cov[y * w..(y + 1) * w].iter().enumerate() {
                if cov != 0 {
                    let px = (m.rect.x as usize + x) * 4;
                    blend(&mut row[px..px + 4], c, cov as u32);
                }
            }
        }
    }

    /// The coverage of a clip path over the current clip: the union of
    /// its parts, each filled by its own rule. `None` when it covers
    /// nothing.
    pub fn clip_mask(&self, parts: &[(Vec<raster::Poly>, FillRule)]) -> Option<raster::Mask> {
        let clip = self.clip();
        let masks: Vec<raster::Mask> = parts
            .iter()
            .filter_map(|(p, r)| raster::coverage(p, *r, clip))
            .collect();
        let first = masks.first()?;
        if masks.len() == 1 {
            return masks.into_iter().next();
        }
        // the union of the parts' rectangles, each pixel the most covered
        let (mut x0, mut y0) = (first.rect.x, first.rect.y);
        let (mut x1, mut y1) = (first.rect.right(), first.rect.bottom());
        for m in &masks {
            x0 = x0.min(m.rect.x);
            y0 = y0.min(m.rect.y);
            x1 = x1.max(m.rect.right());
            y1 = y1.max(m.rect.bottom());
        }
        let rect = Rect::new(x0, y0, x1 - x0, y1 - y0);
        let w = rect.w as usize;
        let mut cov = vec![0u8; w * rect.h as usize];
        for m in &masks {
            let mw = m.rect.w as usize;
            for y in 0..m.rect.h as usize {
                let row = (m.rect.y - y0) as usize + y;
                let off = row * w + (m.rect.x - x0) as usize;
                for (d, &v) in cov[off..off + mw]
                    .iter_mut()
                    .zip(&m.cov[y * mw..(y + 1) * mw])
                {
                    *d = (*d).max(v);
                }
            }
        }
        Some(raster::Mask { rect, cov })
    }

    /// Fill polygons like [`Self::fill_polygons`], coloured by `shader`
    /// and multiplied by the coverage of every mask in `clips` (from
    /// [`Self::clip_mask`]): an SVG path with a gradient and clip paths.
    pub fn fill_path(
        &mut self,
        polys: &[raster::Poly],
        rule: FillRule,
        shader: &Shader,
        clips: &[&raster::Mask],
    ) {
        if let Shader::Solid(c) = shader {
            if c.a == 0 {
                return;
            }
        }
        // only where every clip covers something
        let mut area = self.clip();
        for c in clips {
            area = area.intersect(&c.rect);
        }
        if self.trace.is_some() {
            return self.note_path(
                trace::reach(polys).intersect(&area),
                polys,
                rule,
                shader,
                clips,
            );
        }
        let Some(m) = raster::coverage(polys, rule, area) else {
            return;
        };
        let w = m.rect.w as usize;
        let mut cov = m.cov;
        for clip in clips {
            for y in 0..m.rect.h as usize {
                let py = m.rect.y + y as i32;
                for (x, v) in cov[y * w..(y + 1) * w].iter_mut().enumerate() {
                    if *v != 0 {
                        let k = clip.get(m.rect.x + x as i32, py);
                        *v = ((*v as u32 * k as u32 + 127) / 255) as u8;
                    }
                }
            }
        }
        let stride = self.frame.width as usize * 4;
        for y in 0..m.rect.h as usize {
            let py = m.rect.y as usize + y;
            let row = &mut self.frame.pixels[py * stride..][..stride];
            for (x, &cv) in cov[y * w..(y + 1) * w].iter().enumerate() {
                if cv == 0 {
                    continue;
                }
                let px = m.rect.x as usize + x;
                let c = match shader {
                    Shader::Solid(c) => *c,
                    Shader::Function(f) => f(px as f32 + 0.5, py as f32 + 0.5),
                };
                blend(&mut row[px * 4..px * 4 + 4], c, cv as u32);
            }
        }
    }

    /// [`Self::fill_path`] in `area` on a canvas that traces.
    fn note_path(
        &mut self,
        area: Rect,
        polys: &[raster::Poly],
        rule: FillRule,
        shader: &Shader,
        clips: &[&raster::Mask],
    ) {
        let pixels = area.w.max(0) as usize * area.h.max(0) as usize;
        if matches!(shader, Shader::Function(_)) && self.lose_layer(pixels) {
            return;
        }
        self.note(area, |k| {
            k.n(5 + rule as u64).polys(polys);
            for m in clips {
                k.n((m.rect.x as u64) << 32 | m.rect.y as u32 as u64);
                k.n(m.rect.w as u64).bytes(&m.cov);
            }
            match shader {
                Shader::Solid(c) => {
                    k.color(*c);
                }
                Shader::Function(f) => {
                    for y in area.y..area.bottom() {
                        for x in area.x..area.right() {
                            k.color(f(x as f32 + 0.5, y as f32 + 0.5));
                        }
                    }
                }
            }
        });
    }

    /// Fill a rounded rectangle (radii: top-left, top-right, bottom-right,
    /// bottom-left; circular corners).
    pub fn fill_rounded_rect(&mut self, r: RectF, radii: [f32; 4], c: Color) {
        if radii.iter().all(|&v| v <= 0.0) {
            return self.fill_rect(r, c);
        }
        let m = (r.w.min(r.h) / 2.0).max(0.0);
        let rad = radii.map(|v| v.clamp(0.0, m));
        self.fill_rounded_rect_xy(r, rad, rad, c);
    }

    /// Fill a rounded rectangle with elliptical corners: `rx` and `ry` are
    /// the horizontal and vertical radii (same corner order), which must
    /// already fit the rectangle.
    pub fn fill_rounded_rect_xy(&mut self, r: RectF, rx: [f32; 4], ry: [f32; 4], c: Color) {
        self.fill_rounded_ring(r, rx, ry, None, c);
    }

    /// Fill the rounded rectangle `outer` minus `inner` (a rounded
    /// rectangle too: `(rect, rx, ry)`), as a border does.
    pub fn fill_rounded_ring(
        &mut self,
        outer: RectF,
        rx: [f32; 4],
        ry: [f32; 4],
        inner: Option<(RectF, [f32; 4], [f32; 4])>,
        c: Color,
    ) {
        if outer.is_empty() || c.a == 0 {
            return;
        }
        let ir = outer.round_out().intersect(&self.clip());
        let traced = self.note(ir, |k| {
            k.n(7).rect(&outer).f(&rx).f(&ry).color(c);
            if let Some((r, rx, ry)) = &inner {
                k.rect(r).f(rx).f(ry);
            }
        });
        if traced {
            return;
        }
        let stride = self.frame.width as usize * 4;
        for y in ir.y..ir.bottom() {
            let flat = even_run(outer, &rx, &ry, y);
            let flat_in = match &inner {
                Some((r, irx, iry)) => even_run(*r, irx, iry, y),
                None => flat.clone(),
            };
            let mut x = ir.x;
            while x < ir.right() {
                let mut cov = rrect_cov(outer, &rx, &ry, x, y);
                if let (Some((r, irx, iry)), true) = (&inner, cov > 0) {
                    cov = cov.saturating_sub(rrect_cov(*r, irx, iry, x, y));
                }
                let end = match flat.contains(&x) && flat_in.contains(&x) {
                    true => flat.end.min(flat_in.end).min(ir.right()),
                    false => x + 1,
                };
                if cov > 0 {
                    let row = y as usize * stride;
                    let run = row + x as usize * 4..row + end as usize * 4;
                    for px in self.frame.pixels[run].chunks_exact_mut(4) {
                        blend(px, c, cov);
                    }
                }
                x = end;
            }
        }
    }

    /// Run `draw` (which paints inside `r`'s bounds) and then take back
    /// what it painted outside the rounded rectangle, anti-aliased: a
    /// gradient or image clipped to rounded corners.
    pub fn with_rounded_clip(
        &mut self,
        r: RectF,
        rx: [f32; 4],
        ry: [f32; 4],
        draw: impl FnOnce(&mut Canvas),
    ) {
        let save = self.begin_rounded_clip(r, rx, ry);
        draw(self);
        self.end_rounded_clip(save);
    }

    /// The first half of [`Self::with_rounded_clip`], for drawing that
    /// can't be a closure: remember the pixels under the corners.
    pub fn begin_rounded_clip(
        &mut self,
        r: RectF,
        rx: [f32; 4],
        ry: [f32; 4],
    ) -> Option<CornerSave> {
        if rx.iter().chain(&ry).all(|&v| v <= 0.0) {
            return None;
        }
        let clip = self.clip();
        let boxes = [
            RectF::new(r.x, r.y, rx[0], ry[0]),
            RectF::new(r.right() - rx[1], r.y, rx[1], ry[1]),
            RectF::new(r.right() - rx[2], r.bottom() - ry[2], rx[2], ry[2]),
            RectF::new(r.x, r.bottom() - ry[3], rx[3], ry[3]),
        ]
        .map(|b| b.round_out().intersect(&clip));
        if self.note(r.round_out(), |k| {
            k.n(8).rect(&r).f(&rx).f(&ry);
        }) {
            let saved = Vec::new();
            return Some(CornerSave {
                r,
                rx,
                ry,
                boxes,
                saved,
            });
        }
        let stride = self.frame.width as usize * 4;
        let saved = boxes
            .iter()
            .map(|b| {
                let mut v = Vec::with_capacity((b.w.max(0) * b.h.max(0)) as usize * 4);
                for y in b.y..b.bottom() {
                    let i = y as usize * stride + b.x as usize * 4;
                    v.extend_from_slice(&self.frame.pixels[i..i + b.w as usize * 4]);
                }
                v
            })
            .collect();
        Some(CornerSave {
            r,
            rx,
            ry,
            boxes,
            saved,
        })
    }

    /// Put back what was painted outside the rounded rectangle.
    pub fn end_rounded_clip(&mut self, save: Option<CornerSave>) {
        let Some(CornerSave {
            r,
            rx,
            ry,
            boxes,
            saved,
        }) = save
        else {
            return;
        };
        if self.note(r.round_out(), |k| {
            k.n(9).rect(&r).f(&rx).f(&ry);
        }) {
            return;
        }
        let stride = self.frame.width as usize * 4;
        for (n, b) in boxes.iter().enumerate() {
            for y in b.y..b.bottom() {
                for x in b.x..b.right() {
                    // a pixel two boxes share is restored once
                    if boxes[..n]
                        .iter()
                        .any(|o| x >= o.x && x < o.right() && y >= o.y && y < o.bottom())
                    {
                        continue;
                    }
                    let cov = rrect_cov(r, &rx, &ry, x, y);
                    if cov == 255 {
                        continue;
                    }
                    let si = ((y - b.y) as usize * b.w as usize + (x - b.x) as usize) * 4;
                    let i = y as usize * stride + x as usize * 4;
                    for k in 0..4 {
                        let (o, d) = (saved[n][si + k] as i32, self.frame.pixels[i + k] as i32);
                        self.frame.pixels[i + k] = (o + ((d - o) * cov as i32 + 127) / 255) as u8;
                    }
                }
            }
        }
    }

    /// Draw CSS-style borders inside `r`: widths and colors for top, right,
    /// bottom, left.
    pub fn draw_border(
        &mut self,
        r: RectF,
        widths: [f32; 4],
        colors: [Color; 4],
        styles: [BorderStyle; 4],
    ) {
        let [t, rt, b, l] = widths;
        let sides = [
            (RectF::new(r.x, r.y, r.w, t), true),
            (RectF::new(r.right() - rt, r.y + t, rt, r.h - t - b), false),
            (RectF::new(r.x, r.bottom() - b, r.w, b), true),
            (RectF::new(r.x, r.y + t, l, r.h - t - b), false),
        ];
        // where two solid sides of different colours meet, the corner is
        // split along the diagonal from its outer to its inner point
        // (a mitre), as Blink draws it; indexed top-left, top-right,
        // bottom-right, bottom-left
        let corners: [(usize, usize); 4] = [(0, 3), (0, 1), (2, 1), (2, 3)];
        let mitred: [bool; 4] = std::array::from_fn(|k| {
            let (h, v) = corners[k];
            widths[h] > 0.0
                && widths[v] > 0.0
                && styles[h] == BorderStyle::Solid
                && styles[v] == BorderStyle::Solid
                && colors[h] != colors[v]
        });
        for (i, (side, horizontal)) in sides.iter().enumerate() {
            let w = widths[i];
            if w <= 0.0 || colors[i].a == 0 {
                continue;
            }
            match styles[i] {
                BorderStyle::None => {}
                BorderStyle::Solid => {
                    let mut s = *side;
                    if *horizontal {
                        // leave the mitred corners to the diagonal pass
                        let (left, right) = if i == 0 { (0, 1) } else { (3, 2) };
                        if mitred[left] {
                            s.x += l;
                            s.w -= l;
                        }
                        if mitred[right] {
                            s.w -= rt;
                        }
                    }
                    self.fill_rect(s, colors[i]);
                }
                BorderStyle::Double if w >= 3.0 => {
                    let third = w / 3.0;
                    if *horizontal {
                        self.fill_rect(RectF::new(side.x, side.y, side.w, third), colors[i]);
                        self.fill_rect(
                            RectF::new(side.x, side.bottom() - third, side.w, third),
                            colors[i],
                        );
                    } else {
                        self.fill_rect(RectF::new(side.x, side.y, third, side.h), colors[i]);
                        self.fill_rect(
                            RectF::new(side.right() - third, side.y, third, side.h),
                            colors[i],
                        );
                    }
                }
                BorderStyle::Double => self.fill_rect(*side, colors[i]),
                BorderStyle::TwoTone(inner) => {
                    let half = w / 2.0;
                    // the outer half is on the outside of the box: top and
                    // left sides start with it, right and bottom end with it
                    let outer_first = i == 0 || i == 3;
                    let (a, b) = if *horizontal {
                        let (o, n) = if outer_first {
                            (side.y, side.y + half)
                        } else {
                            (side.bottom() - half, side.y)
                        };
                        (
                            RectF::new(side.x, o, side.w, half),
                            RectF::new(side.x, n, side.w, w - half),
                        )
                    } else {
                        let (o, n) = if outer_first {
                            (side.x, side.x + half)
                        } else {
                            (side.right() - half, side.x)
                        };
                        (
                            RectF::new(o, side.y, half, side.h),
                            RectF::new(n, side.y, w - half, side.h),
                        )
                    };
                    self.fill_rect(a, colors[i]);
                    self.fill_rect(b, inner);
                }
                BorderStyle::Dashed | BorderStyle::Dotted => {
                    let dotted = styles[i] == BorderStyle::Dotted;
                    // a side whose neighbours are patterned too is drawn
                    // over its whole outer length, so corners start a dash
                    let same = |j: usize| styles[j] == styles[i] && colors[j] == colors[i];
                    let full = same((i + 1) % 4) && same((i + 3) % 4);
                    let (a0, len, thick) = if *horizontal {
                        if full {
                            (r.x, r.w, side.h)
                        } else {
                            (side.x, side.w, side.h)
                        }
                    } else if full {
                        (r.y, r.h, side.w)
                    } else {
                        (side.y, side.h, side.w)
                    };
                    let (dash, gap) = match (dotted, w >= 3.0) {
                        (true, _) => (w, w),
                        (false, true) => (w * 2.0, w),
                        (false, false) => (w * 3.0, w * 2.0),
                    };
                    let (n, gap) = if len <= dash {
                        (1, 0.0)
                    } else {
                        best_dash_gap(len, dash, gap)
                    };
                    for k in 0..n {
                        let p = a0 + k as f32 * (dash + gap);
                        let seg = dash.min(a0 + len - p);
                        let rr = if *horizontal {
                            RectF::new(p, side.y, seg, thick)
                        } else {
                            RectF::new(side.x, p, thick, seg)
                        };
                        if dotted && w >= 3.0 {
                            self.fill_rounded_rect(rr, [w / 2.0; 4], colors[i]);
                        } else {
                            self.fill_rect(rr, colors[i]);
                        }
                    }
                }
            }
        }
        let rects = [
            RectF::new(r.x, r.y, l, t),
            RectF::new(r.right() - rt, r.y, rt, t),
            RectF::new(r.right() - rt, r.bottom() - b, rt, b),
            RectF::new(r.x, r.bottom() - b, l, b),
        ];
        for k in 0..4 {
            if mitred[k] {
                let (h, v) = corners[k];
                self.mitre_corner(k, rects[k], colors[h], colors[v]);
            }
        }
    }

    /// The mitred corners of `draw_border` (see there): corner `k` is a
    /// `vw` by `hh` rectangle at `cr`, split between the horizontal side's
    /// colour `ch` and the vertical side's `cv`.
    fn mitre_corner(&mut self, k: usize, cr: RectF, ch: Color, cv: Color) {
        let ir = cr.round_out().intersect(&self.clip());
        if self.note(ir, |key| {
            key.n(10 + k as u64).rect(&cr).color(ch).color(cv);
        }) {
            return;
        }
        let stride = self.frame.width as usize * 4;
        // distance from the outer vertical and horizontal edges, scaled
        // by the side widths: the horizontal side owns v < u
        let (flip_x, flip_y) = (k == 1 || k == 2, k >= 2);
        for y in ir.y..ir.bottom() {
            for x in ir.x..ir.right() {
                let (mut nh, mut nv) = (0u32, 0u32);
                for sy in 0..4 {
                    for sx in 0..4 {
                        let px = x as f32 + (sx as f32 + 0.5) / 4.0;
                        let py = y as f32 + (sy as f32 + 0.5) / 4.0;
                        if px < cr.x || px >= cr.right() || py < cr.y || py >= cr.bottom() {
                            continue;
                        }
                        let mut u = (px - cr.x) / cr.w;
                        let mut v = (py - cr.y) / cr.h;
                        if flip_x {
                            u = 1.0 - u;
                        }
                        if flip_y {
                            v = 1.0 - v;
                        }
                        if v < u {
                            nh += 1;
                        } else {
                            nv += 1;
                        }
                    }
                }
                // both colours over the backdrop in one step, so the two
                // halves of a pixel do not blend into each other
                let ah = ch.a as f32 / 255.0 * nh as f32 / 16.0;
                let av = cv.a as f32 / 255.0 * nv as f32 / 16.0;
                if ah + av <= 0.0 {
                    continue;
                }
                let i = y as usize * stride + x as usize * 4;
                let px = &mut self.frame.pixels[i..i + 4];
                let keep = 1.0 - ah - av;
                let mix = |h: u8, v: u8, d: u8| {
                    (h as f32 * ah + v as f32 * av + d as f32 * keep + 0.5).clamp(0.0, 255.0) as u8
                };
                px[0] = mix(ch.r, cv.r, px[0]);
                px[1] = mix(ch.g, cv.g, px[1]);
                px[2] = mix(ch.b, cv.b, px[2]);
            }
        }
    }

    /// Vertical/horizontal/angled linear gradient over a rectangle.
    /// `angle_deg` follows CSS: 180 = top to bottom, 90 = left to right.
    pub fn linear_gradient(
        &mut self,
        r: RectF,
        angle_deg: f32,
        stops: &[(f32, Color)],
        repeating: bool,
    ) {
        if stops.is_empty() || r.is_empty() {
            return;
        }
        let ir = r.round_out().intersect(&self.clip());
        if self.note(ir, |k| {
            k.n(14).rect(&r).f(&[angle_deg]).stops(stops, repeating);
        }) {
            return;
        }
        let a = angle_deg.to_radians();
        let (dx, dy) = (a.sin(), -a.cos());
        let half_len = (r.w * dx.abs() + r.h * dy.abs()) / 2.0;
        let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        let stride = self.frame.width as usize * 4;
        for y in ir.y..ir.bottom() {
            for x in ir.x..ir.right() {
                let px = x as f32 + 0.5 - cx;
                let py = y as f32 + 0.5 - cy;
                let t = if half_len > 0.0 {
                    ((px * dx + py * dy) / half_len + 1.0) / 2.0
                } else {
                    0.0
                };
                let c = sample_stops(stops, wrap(stops, t, repeating));
                let i = y as usize * stride + x as usize * 4;
                blend(&mut self.frame.pixels[i..i + 4], c, 255);
            }
        }
    }

    /// An elliptical radial gradient centred at `(cx, cy)` with radii
    /// `rx`, `ry`, painted over `r`. Stop positions are fractions of the
    /// radius.
    pub fn radial_gradient(
        &mut self,
        r: RectF,
        centre: (f32, f32),
        rx: f32,
        ry: f32,
        stops: &[(f32, Color)],
        repeating: bool,
    ) {
        if stops.is_empty() || r.is_empty() {
            return;
        }
        let ir = r.round_out().intersect(&self.clip());
        if self.note(ir, |k| {
            k.n(15)
                .rect(&r)
                .f(&[centre.0, centre.1, rx, ry])
                .stops(stops, repeating);
        }) {
            return;
        }
        let stride = self.frame.width as usize * 4;
        for y in ir.y..ir.bottom() {
            for x in ir.x..ir.right() {
                let dx = x as f32 + 0.5 - centre.0;
                let dy = y as f32 + 0.5 - centre.1;
                let t = if rx > 0.0 && ry > 0.0 {
                    ((dx / rx).powi(2) + (dy / ry).powi(2)).sqrt()
                } else {
                    1.0
                };
                let c = sample_stops(stops, wrap(stops, t, repeating));
                let i = y as usize * stride + x as usize * 4;
                blend(&mut self.frame.pixels[i..i + 4], c, 255);
            }
        }
    }

    /// A conic gradient around `centre`, painted over `r`. Stop positions
    /// are fractions of a turn; the first stop is at `from_deg` clockwise
    /// from the top.
    pub fn conic_gradient(
        &mut self,
        r: RectF,
        centre: (f32, f32),
        from_deg: f32,
        stops: &[(f32, Color)],
        repeating: bool,
    ) {
        if stops.is_empty() || r.is_empty() {
            return;
        }
        let ir = r.round_out().intersect(&self.clip());
        if self.note(ir, |k| {
            k.n(16)
                .rect(&r)
                .f(&[centre.0, centre.1, from_deg])
                .stops(stops, repeating);
        }) {
            return;
        }
        let stride = self.frame.width as usize * 4;
        for y in ir.y..ir.bottom() {
            for x in ir.x..ir.right() {
                let dx = x as f32 + 0.5 - centre.0;
                let dy = y as f32 + 0.5 - centre.1;
                // clockwise from the top
                let deg = dx.atan2(-dy).to_degrees() - from_deg;
                let t = deg.rem_euclid(360.0) / 360.0;
                let c = sample_stops(stops, wrap(stops, t, repeating));
                let i = y as usize * stride + x as usize * 4;
                blend(&mut self.frame.pixels[i..i + 4], c, 255);
            }
        }
    }

    /// Draw `img` scaled into `dst` (with `opacity`), clipped, smoothly.
    pub fn draw_image(&mut self, img: &Image, dst: RectF, opacity: f32) {
        self.draw_image_sampled(img, dst, opacity, Sampling::Smooth);
    }

    /// Draw `img` scaled into `dst` (with `opacity`), clipped, picking
    /// source pixels as `sampling` says.
    pub fn draw_image_sampled(
        &mut self,
        img: &Image,
        dst: RectF,
        opacity: f32,
        sampling: Sampling,
    ) {
        if img.width == 0 || img.height == 0 || dst.is_empty() {
            return;
        }
        let ir = dst.round_out().intersect(&self.clip());
        let traced = self.note(ir, |k| {
            k.n(17 + sampling as u64).rect(&dst).f(&[opacity]);
            k.n((img.width as u64) << 32 | img.height as u64);
            match img.id {
                Some(id) => {
                    k.n(id.0);
                }
                None => {
                    k.bytes(img.data);
                }
            }
        });
        if ir.is_empty() || traced {
            return;
        }
        let sx = img.width as f32 / dst.w;
        let sy = img.height as f32 / dst.h;
        let stride = self.frame.width as usize * 4;
        let op = (opacity.clamp(0.0, 1.0) * 255.0) as u32;
        // drawn at its own size on whole pixels (a canvas, most often):
        // nothing to sample
        if sx == 1.0 && sy == 1.0 && dst.x.fract() == 0.0 && dst.y.fract() == 0.0 {
            let (ox, oy) = (dst.x as i32, dst.y as i32);
            for y in ir.y..ir.bottom() {
                let i = ((y - oy) as usize * img.width as usize + (ir.x - ox) as usize) * 4;
                let src = &img.data[i..i + ir.w as usize * 4];
                let j = y as usize * stride + ir.x as usize * 4;
                let row = &mut self.frame.pixels[j..j + ir.w as usize * 4];
                for (d, p) in row.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                    blend(d, Color::rgba(p[0], p[1], p[2], p[3]), op);
                }
            }
            return;
        }
        let px = |x: u32, y: u32| -> [u32; 4] {
            let i = ((y.min(img.height - 1) * img.width + x.min(img.width - 1)) * 4) as usize;
            [
                img.data[i] as u32,
                img.data[i + 1] as u32,
                img.data[i + 2] as u32,
                img.data[i + 3] as u32,
            ]
        };
        for y in ir.y..ir.bottom() {
            for x in ir.x..ir.right() {
                let u = (x as f32 + 0.5 - dst.x) * sx;
                let v = (y as f32 + 0.5 - dst.y) * sy;
                let c = if sampling == Sampling::Nearest {
                    let p = px(u.max(0.0) as u32, v.max(0.0) as u32);
                    Color::rgba(p[0] as u8, p[1] as u8, p[2] as u8, p[3] as u8)
                } else if sx > 1.5 || sy > 1.5 {
                    // downscale: average the source box (premultiplied)
                    let x0 = (u - sx / 2.0).max(0.0) as u32;
                    let x1 = ((u + sx / 2.0).ceil() as u32).min(img.width).max(x0 + 1);
                    let y0 = (v - sy / 2.0).max(0.0) as u32;
                    let y1 = ((v + sy / 2.0).ceil() as u32).min(img.height).max(y0 + 1);
                    let (mut r, mut g, mut b, mut a, mut n) = (0u32, 0u32, 0u32, 0u32, 0u32);
                    let step_x = ((x1 - x0) / 8).max(1);
                    let step_y = ((y1 - y0) / 8).max(1);
                    let mut yy = y0;
                    while yy < y1 {
                        let mut xx = x0;
                        while xx < x1 {
                            let p = px(xx, yy);
                            r += p[0] * p[3];
                            g += p[1] * p[3];
                            b += p[2] * p[3];
                            a += p[3];
                            n += 1;
                            xx += step_x;
                        }
                        yy += step_y;
                    }
                    if a == 0 {
                        continue;
                    }
                    Color::rgba((r / a) as u8, (g / a) as u8, (b / a) as u8, (a / n) as u8)
                } else {
                    // bilinear
                    let fu = (u - 0.5).max(0.0);
                    let fv = (v - 0.5).max(0.0);
                    let (x0, y0) = (fu as u32, fv as u32);
                    let (tx, ty) = (fu - x0 as f32, fv - y0 as f32);
                    let (p00, p10, p01, p11) = (
                        px(x0, y0),
                        px(x0 + 1, y0),
                        px(x0, y0 + 1),
                        px(x0 + 1, y0 + 1),
                    );
                    let mut out = [0f32; 4];
                    let w = [
                        (1.0 - tx) * (1.0 - ty),
                        tx * (1.0 - ty),
                        (1.0 - tx) * ty,
                        tx * ty,
                    ];
                    let mut asum = 0.0;
                    for (k, p) in [p00, p10, p01, p11].iter().enumerate() {
                        let pa = p[3] as f32 * w[k];
                        asum += pa;
                        for ch in 0..3 {
                            out[ch] += p[ch] as f32 * pa;
                        }
                    }
                    if asum <= 0.0 {
                        continue;
                    }
                    Color::rgba(
                        (out[0] / asum) as u8,
                        (out[1] / asum) as u8,
                        (out[2] / asum) as u8,
                        asum.round().min(255.0) as u8,
                    )
                };
                let i = y as usize * stride + x as usize * 4;
                blend(&mut self.frame.pixels[i..i + 4], c, op);
            }
        }
    }

    /// Draw one glyph bitmap with its pen position at (x, baseline). `flat`
    /// draws a colour glyph in `c` too.
    fn draw_glyph(&mut self, g: &GlyphBitmap, x: i32, baseline: i32, c: Color, flat: bool) {
        if g.width == 0 {
            return;
        }
        let gx = x + g.left;
        let gy = baseline - g.top;
        let r = Rect::new(gx, gy, g.width as i32, g.height as i32).intersect(&self.clip());
        let traced = self.note(r, |k| {
            k.n((gx as u64) << 32 | gy as u32 as u64);
            k.n(19 + flat as u64).color(c).bytes(&g.coverage);
            if let Some(colors) = &g.colors {
                k.bytes(colors.rgb.as_flattened()).bytes(&colors.ink);
            }
        });
        if r.is_empty() || traced {
            return;
        }
        let stride = self.frame.width as usize * 4;
        for y in r.y..r.bottom() {
            let srow = ((y - gy) as u32 * g.width) as usize;
            for x in r.x..r.right() {
                let cov = g.coverage[srow + (x - gx) as usize];
                if cov == 0 {
                    continue;
                }
                let i = y as usize * stride + x as usize * 4;
                if g.colors.is_some() {
                    if flat {
                        blend(&mut self.frame.pixels[i..i + 4], c, cov as u32);
                    } else if let Some(p) = g.color_at(srow + (x - gx) as usize, [c.r, c.g, c.b]) {
                        let d = &mut self.frame.pixels[i..i + 4];
                        let a = c.a as u32;
                        // an alpha of 254 marks a pixel in text mode
                        let n = if d[3] < 254 { 4 } else { 3 };
                        for (d, s) in d[..n].iter_mut().zip(p) {
                            let under = *d as u32 * (255 * 255 - p[3] as u32 * a);
                            let v = (s as u32 * a * 255 + under + 32512) / (255 * 255);
                            *d = v.min(255) as u8;
                        }
                    }
                    continue;
                }
                // slight contrast boost for small text without hinting
                let cov = ((cov as f32 / 255.0).powf(0.85) * 255.0) as u32;
                blend(&mut self.frame.pixels[i..i + 4], c, cov);
            }
        }
    }

    /// Draw a shaped run with its start at (x, baseline).
    pub fn draw_run(
        &mut self,
        db: &FontDb,
        run: &ShapedRun,
        spec: &FontSpec,
        x: f32,
        baseline: f32,
        c: Color,
    ) {
        for g in &run.glyphs {
            let pen = x + g.x + g.offset.0;
            let by = (baseline + g.offset.1).round() as i32;
            let ix = pen.floor();
            if let Some(bmp) = db.glyph(g.face, g.gid, spec.size, pen - ix, g.synth) {
                self.draw_glyph(&bmp, ix as i32, by, c, false);
            }
        }
    }

    /// Draw a run shaped at `spec.size` in layout units, scaled by `scale`
    /// into device pixels; (x, baseline) are device coordinates.
    /// `shadow`: draw colour glyphs in `c`, as a shadow of the text.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_run_scaled(
        &mut self,
        db: &FontDb,
        run: &ShapedRun,
        spec: &FontSpec,
        x: f32,
        baseline: f32,
        scale: f32,
        c: Color,
        shadow: bool,
    ) {
        let size = spec.size * scale;
        let clip = self.clip();
        for g in &run.glyphs {
            let pen = x + (g.x + g.offset.0) * scale;
            let by = (baseline + g.offset.1 * scale).round() as i32;
            if pen > clip.right() as f32 + size || pen + g.advance * scale < clip.x as f32 - size {
                continue;
            }
            let ix = pen.floor();
            if let Some(bmp) = db.glyph(g.face, g.gid, size, pen - ix, g.synth) {
                self.draw_glyph(&bmp, ix as i32, by, c, shadow);
            }
        }
    }

    /// Convenience: shape and draw `text`. Returns the advance width.
    pub fn draw_text(
        &mut self,
        db: &FontDb,
        text: &str,
        spec: &FontSpec,
        x: f32,
        baseline: f32,
        c: Color,
    ) -> f32 {
        let run = db.shape(text, spec);
        self.draw_run(db, &run, spec, x, baseline, c);
        run.width
    }
}

/// Fold `t` into the first-to-last stop range, for a repeating gradient.
fn wrap(stops: &[(f32, Color)], t: f32, repeating: bool) -> f32 {
    if !repeating {
        return t;
    }
    let (a, b) = (stops[0].0, stops[stops.len() - 1].0);
    if b - a <= 1e-6 {
        return b;
    }
    a + (t - a).rem_euclid(b - a)
}

/// The colour at `t` of a gradient with `stops` (positions non-decreasing;
/// before the first stop its colour, after the last the last's),
/// interpolated premultiplied.
pub fn sample_stops(stops: &[(f32, Color)], t: f32) -> Color {
    if stops.is_empty() {
        return Color::TRANSPARENT;
    }
    if t <= stops[0].0 {
        return stops[0].1;
    }
    for w in stops.windows(2) {
        let (a, b) = (w[0], w[1]);
        if t <= b.0 {
            let f = if b.0 > a.0 {
                (t - a.0) / (b.0 - a.0)
            } else {
                1.0
            };
            // interpolate premultiplied, like Skia
            let pm = |c: Color| {
                let al = c.a as f32 / 255.0;
                [
                    c.r as f32 * al,
                    c.g as f32 * al,
                    c.b as f32 * al,
                    c.a as f32,
                ]
            };
            let (p, q) = (pm(a.1), pm(b.1));
            let m: [f32; 4] = std::array::from_fn(|k| p[k] + (q[k] - p[k]) * f);
            if m[3] <= 0.0 {
                return Color::TRANSPARENT;
            }
            let un = |v: f32| (v * 255.0 / m[3]).round().clamp(0.0, 255.0) as u8;
            return Color::rgba(un(m[0]), un(m[1]), un(m[2]), m[3].round() as u8);
        }
    }
    stops[stops.len() - 1].1
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rounded shapes at odd places against the coverage of each pixel.
    #[test]
    fn rounded_rings_fill_runs_like_pixels() {
        let mut seed = 5u32;
        let mut rnd = |n: f32| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            // whole and quarter pixels
            ((seed >> 8) % (n as u32 * 4)) as f32 / if seed & 0x80 == 0 { 4.0 } else { 1.0 } % n
        };
        let c = Color::rgba(200, 40, 90, 170);
        for _ in 0..400 {
            let r = RectF::new(rnd(20.0) - 5.0, rnd(20.0) - 5.0, rnd(60.0), rnd(60.0));
            let (rx, ry) = ([0; 4].map(|_| rnd(14.0)), [0; 4].map(|_| rnd(14.0)));
            let (rx, ry) = (rx.map(|v| v.min(r.w / 2.0)), ry.map(|v| v.min(r.h / 2.0)));
            let b = rnd(8.0);
            let inner = RectF::new(r.x + b, r.y + 1.0, r.w - b - rnd(4.0), r.h - 1.0 - b);
            let thin = |v: [f32; 4]| v.map(|v| (v - b).max(0.0));
            let inner = (rnd(3.0) >= 1.0).then_some((inner, thin(rx), thin(ry)));
            let mut runs = Frame::filled(64, 64, [10, 20, 30, 255]);
            let mut pixels = runs.clone();
            Canvas::new(&mut runs).fill_rounded_ring(r, rx, ry, inner, c);
            for (i, px) in pixels.pixels.chunks_exact_mut(4).enumerate() {
                let (x, y) = (i as i32 % 64, i as i32 / 64);
                let hole = inner.map_or(0, |(r, rx, ry)| rrect_cov(r, &rx, &ry, x, y));
                let cov = rrect_cov(r, &rx, &ry, x, y).saturating_sub(hole);
                if cov > 0 && !r.is_empty() {
                    blend(px, c, cov);
                }
            }
            assert!(
                runs.pixels == pixels.pixels,
                "{r:?} {rx:?} {ry:?} {inner:?}"
            );
        }
    }

    #[test]
    fn fills_and_clips() {
        let mut f = Frame::filled(20, 20, [255, 255, 255, 255]);
        let mut c = Canvas::new(&mut f);
        c.push_clip(Rect::new(0, 0, 10, 10));
        c.fill_rect(RectF::new(5.0, 5.0, 10.0, 10.0), Color::BLACK);
        c.pop_clip();
        c.fill_rect(RectF::new(0.5, 15.0, 1.0, 1.0), Color::BLACK);
        assert_eq!(f.get(6, 6), [0, 0, 0, 255]);
        assert_eq!(f.get(12, 12), [255, 255, 255, 255], "clipped");
        assert_eq!(f.get(0, 15)[0], 127, "half-covered pixel");
        let mut g = Frame::filled(4, 1, [0, 0, 0, 255]);
        let img = [255u8, 0, 0, 255];
        Canvas::new(&mut g).draw_image(
            &Image {
                width: 1,
                height: 1,
                data: &img,
                id: None,
            },
            RectF::new(0.0, 0.0, 4.0, 1.0),
            1.0,
        );
        assert_eq!(g.get(2, 0), [255, 0, 0, 255]);
    }

    #[test]
    fn fills_polygons_with_the_rule() {
        let mut f = Frame::filled(12, 12, [255, 255, 255, 255]);
        let mut c = Canvas::new(&mut f);
        c.push_clip(Rect::new(0, 0, 10, 12));
        let sq = |x: f32| vec![(x, 2.0), (x + 6.0, 2.0), (x + 6.0, 8.0), (x, 8.0)];
        c.fill_polygons(
            &[sq(1.0), sq(4.0)],
            FillRule::EvenOdd,
            Color::rgb(0, 128, 0),
        );
        assert_eq!(f.get(2, 3), [0, 128, 0, 255]);
        assert_eq!(f.get(5, 3), [255, 255, 255, 255], "even-odd hole");
        assert_eq!(f.get(8, 3), [0, 128, 0, 255]);
        assert_eq!(f.get(10, 3), [255, 255, 255, 255], "clipped");
        assert_eq!(f.get(2, 9), [255, 255, 255, 255]);
    }

    /// A box far bigger than any canvas, reaching past it on both sides
    /// (`margin:-1e30px; border:1e30px solid`), still covers the canvas:
    /// its integer bounds must not overflow (a panic with overflow checks,
    /// a negative width that draws nothing without them).
    #[test]
    fn huge_rects_cover_the_canvas() {
        let r = RectF::new(-1e30, -1e30, 2e30, 2e30).round_out();
        assert!(
            r.x <= 0 && r.y <= 0 && r.right() >= 1 << 20 && r.bottom() >= 1 << 20,
            "{r:?}"
        );
        let mut f = Frame::filled(8, 8, [255, 255, 255, 255]);
        let mut c = Canvas::new(&mut f);
        c.fill_rect(RectF::new(-1e30, -1e30, 2e30, 2e30), Color::BLACK);
        c.fill_rect(RectF::new(-3e9, 2.0, 6e9, 1.0), Color::rgb(255, 0, 0));
        assert_eq!(f.get(6, 6), [0, 0, 0, 255]);
        assert_eq!(f.get(6, 2), [255, 0, 0, 255]);
        // nothing panics on NaN or infinite bounds either
        let mut g = Frame::filled(8, 8, [255, 255, 255, 255]);
        let mut c = Canvas::new(&mut g);
        for v in [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::MAX,
            f32::MIN,
        ] {
            let _ = RectF::new(v, v, v, v).round_out();
            c.fill_rect(RectF::new(v, 0.0, 4.0, 4.0), Color::BLACK);
            c.fill_rect(RectF::new(0.0, 0.0, v, v), Color::BLACK);
        }
    }

    #[test]
    fn elliptical_corners_ring_and_clip() {
        let white = [255, 255, 255, 255];
        // a 40x20 box with 20x10 elliptical corners is a full ellipse
        let r = RectF::new(0.0, 0.0, 40.0, 20.0);
        let mut f = Frame::filled(40, 20, white);
        Canvas::new(&mut f).fill_rounded_rect_xy(r, [20.0; 4], [10.0; 4], Color::BLACK);
        assert_eq!(f.get(20, 10), [0, 0, 0, 255]);
        assert_eq!(f.get(1, 1), white, "outside the ellipse");
        assert_eq!(f.get(0, 10)[0], 0, "left tip");
        // the ring leaves the inner rounded rectangle alone
        let mut f = Frame::filled(40, 20, white);
        let inner = r.inset(4.0, 4.0, 4.0, 4.0);
        Canvas::new(&mut f).fill_rounded_ring(
            r,
            [20.0; 4],
            [10.0; 4],
            Some((inner, [16.0; 4], [6.0; 4])),
            Color::BLACK,
        );
        assert_eq!(f.get(20, 1), [0, 0, 0, 255], "top band");
        assert_eq!(f.get(20, 10), white, "hole");
        // a filled box takes back what lies outside the corners
        let mut f = Frame::filled(40, 20, white);
        Canvas::new(&mut f)
            .with_rounded_clip(r, [20.0; 4], [10.0; 4], |c| c.fill_rect(r, Color::BLACK));
        assert_eq!(f.get(20, 10), [0, 0, 0, 255]);
        assert_eq!(f.get(1, 1), white, "corner restored");
        assert_eq!(f.get(38, 18), white, "corner restored");
    }
}
