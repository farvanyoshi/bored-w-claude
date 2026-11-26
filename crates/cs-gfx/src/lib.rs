//! # cs-gfx — a small software 2D renderer
//!
//! Draws into a [`cs_api::Frame`] (opaque RGBA8): solid and alpha-blended
//! rectangles with anti-aliased fractional edges, rounded rectangles,
//! CSS-style borders, linear gradients, scaled images (bilinear up,
//! area-averaging down) and anti-aliased text from `cs-font`. All drawing
//! is clipped to a stack of clip rectangles.

use cs_api::{Frame, Rect};
use cs_font::{FontDb, FontSpec, GlyphBitmap, ShapedRun};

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

/// An image to draw (straight-alpha RGBA8).
pub struct Image<'a> {
    pub width: u32,
    pub height: u32,
    pub data: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BorderStyle {
    None,
    Solid,
    Dashed,
    Dotted,
    Double,
}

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
        return;
    }
    let ia = 255 - a;
    dst[0] = ((c.r as u32 * a + dst[0] as u32 * ia + 127) / 255) as u8;
    dst[1] = ((c.g as u32 * a + dst[1] as u32 * ia + 127) / 255) as u8;
    dst[2] = ((c.b as u32 * a + dst[2] as u32 * ia + 127) / 255) as u8;
}

pub struct Canvas<'a> {
    pub frame: &'a mut Frame,
    clips: Vec<Rect>,
}

impl<'a> Canvas<'a> {
    pub fn new(frame: &'a mut Frame) -> Canvas<'a> {
        let b = frame.bounds();
        Canvas {
            frame,
            clips: vec![b],
        }
    }

    pub fn clip(&self) -> Rect {
        *self.clips.last().unwrap()
    }

    /// Restrict drawing to `r` (intersected with the current clip).
    pub fn push_clip(&mut self, r: Rect) {
        let c = self.clip().intersect(&r);
        self.clips.push(c);
    }

    pub fn pop_clip(&mut self) {
        if self.clips.len() > 1 {
            self.clips.pop();
        }
    }

    pub fn clear(&mut self, c: Color) {
        let r = self.clip();
        self.frame.fill_rect(r, [c.r, c.g, c.b, 255]);
    }

    /// Fill a rectangle with anti-aliased fractional edges.
    pub fn fill_rect(&mut self, r: RectF, c: Color) {
        if r.is_empty() || c.a == 0 {
            return;
        }
        let ir = r.round_out().intersect(&self.clip());
        if ir.is_empty() {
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

    /// Fill a rounded rectangle (radii: top-left, top-right, bottom-right,
    /// bottom-left; elliptical corners use the same radius on both axes).
    pub fn fill_rounded_rect(&mut self, r: RectF, radii: [f32; 4], c: Color) {
        if radii.iter().all(|&v| v <= 0.0) {
            return self.fill_rect(r, c);
        }
        if r.is_empty() || c.a == 0 {
            return;
        }
        // clamp radii so they fit
        let maxr = (r.w.min(r.h) / 2.0).max(0.0);
        let rad: Vec<f32> = radii.iter().map(|&v| v.clamp(0.0, maxr)).collect();
        let ir = r.round_out().intersect(&self.clip());
        let stride = self.frame.width as usize * 4;
        for y in ir.y..ir.bottom() {
            for x in ir.x..ir.right() {
                // 4x4 supersampling for the corners, exact coverage elsewhere
                let px = x as f32;
                let py = y as f32;
                let in_corner = |sx: f32, sy: f32| -> bool {
                    let checks = [
                        (
                            r.x + rad[0],
                            r.y + rad[0],
                            rad[0],
                            sx < r.x + rad[0] && sy < r.y + rad[0],
                        ),
                        (
                            r.right() - rad[1],
                            r.y + rad[1],
                            rad[1],
                            sx > r.right() - rad[1] && sy < r.y + rad[1],
                        ),
                        (
                            r.right() - rad[2],
                            r.bottom() - rad[2],
                            rad[2],
                            sx > r.right() - rad[2] && sy > r.bottom() - rad[2],
                        ),
                        (
                            r.x + rad[3],
                            r.bottom() - rad[3],
                            rad[3],
                            sx < r.x + rad[3] && sy > r.bottom() - rad[3],
                        ),
                    ];
                    for (cx, cy, rr, inside) in checks {
                        if inside && rr > 0.0 {
                            let dx = sx - cx;
                            let dy = sy - cy;
                            return dx * dx + dy * dy <= rr * rr;
                        }
                    }
                    sx >= r.x && sx <= r.right() && sy >= r.y && sy <= r.bottom()
                };
                let near_corner = (px < r.x + rad[0].max(rad[3]) + 1.0
                    || px + 1.0 > r.right() - rad[1].max(rad[2]) - 1.0)
                    && (py < r.y + rad[0].max(rad[1]) + 1.0
                        || py + 1.0 > r.bottom() - rad[2].max(rad[3]) - 1.0);
                let cov = if near_corner {
                    let mut n = 0;
                    for sy in 0..4 {
                        for sx in 0..4 {
                            if in_corner(px + (sx as f32 + 0.5) / 4.0, py + (sy as f32 + 0.5) / 4.0)
                            {
                                n += 1;
                            }
                        }
                    }
                    n * 255 / 16
                } else {
                    let cx = ((x + 1) as f32).min(r.right()) - px.max(r.x);
                    let cy = ((y + 1) as f32).min(r.bottom()) - py.max(r.y);
                    ((cx * cy).clamp(0.0, 1.0) * 255.0 + 0.5) as u32
                };
                if cov > 0 {
                    let i = y as usize * stride + x as usize * 4;
                    blend(&mut self.frame.pixels[i..i + 4], c, cov);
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
        for (i, (side, horizontal)) in sides.iter().enumerate() {
            let w = widths[i];
            if w <= 0.0 || colors[i].a == 0 {
                continue;
            }
            match styles[i] {
                BorderStyle::None => {}
                BorderStyle::Solid => self.fill_rect(*side, colors[i]),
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
                BorderStyle::Dashed | BorderStyle::Dotted => {
                    let dash = if styles[i] == BorderStyle::Dotted {
                        w.max(1.0)
                    } else {
                        (w * 3.0).max(3.0)
                    };
                    let len = if *horizontal { side.w } else { side.h };
                    let mut p = 0.0;
                    while p < len {
                        let seg = dash.min(len - p);
                        let rr = if *horizontal {
                            RectF::new(side.x + p, side.y, seg, side.h)
                        } else {
                            RectF::new(side.x, side.y + p, side.w, seg)
                        };
                        self.fill_rect(rr, colors[i]);
                        p += dash * 2.0;
                    }
                }
            }
        }
    }

    /// Vertical/horizontal/angled linear gradient over a rectangle.
    /// `angle_deg` follows CSS: 180 = top to bottom, 90 = left to right.
    pub fn linear_gradient(&mut self, r: RectF, angle_deg: f32, stops: &[(f32, Color)]) {
        if stops.is_empty() || r.is_empty() {
            return;
        }
        let ir = r.round_out().intersect(&self.clip());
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
                let c = sample_stops(stops, t);
                let i = y as usize * stride + x as usize * 4;
                blend(&mut self.frame.pixels[i..i + 4], c, 255);
            }
        }
    }

    /// Draw `img` scaled into `dst` (with `opacity`), clipped.
    pub fn draw_image(&mut self, img: &Image, dst: RectF, opacity: f32) {
        if img.width == 0 || img.height == 0 || dst.is_empty() {
            return;
        }
        let ir = dst.round_out().intersect(&self.clip());
        if ir.is_empty() {
            return;
        }
        let sx = img.width as f32 / dst.w;
        let sy = img.height as f32 / dst.h;
        let stride = self.frame.width as usize * 4;
        let op = (opacity.clamp(0.0, 1.0) * 255.0) as u32;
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
                let c = if sx > 1.5 || sy > 1.5 {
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

    /// Draw one glyph bitmap with its pen position at (x, baseline).
    pub fn draw_glyph(&mut self, g: &GlyphBitmap, x: i32, baseline: i32, c: Color) {
        if g.width == 0 {
            return;
        }
        let gx = x + g.left;
        let gy = baseline - g.top;
        let r = Rect::new(gx, gy, g.width as i32, g.height as i32).intersect(&self.clip());
        if r.is_empty() {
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
                // slight contrast boost for small text without hinting
                let cov = ((cov as f32 / 255.0).powf(0.85) * 255.0) as u32;
                let i = y as usize * stride + x as usize * 4;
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
        let by = baseline.round() as i32;
        for g in &run.glyphs {
            let pen = x + g.x;
            let ix = pen.floor();
            if let Some(bmp) = db.glyph(g.face, g.gid, spec.size, pen - ix, g.synth) {
                self.draw_glyph(&bmp, ix as i32, by, c);
            }
        }
    }

    /// Draw a run shaped at `spec.size` in layout units, scaled by `scale`
    /// into device pixels; (x, baseline) are device coordinates.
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
    ) {
        let by = baseline.round() as i32;
        let size = spec.size * scale;
        let clip = self.clip();
        for g in &run.glyphs {
            let pen = x + g.x * scale;
            if pen > clip.right() as f32 + size || pen + g.advance * scale < clip.x as f32 - size {
                continue;
            }
            let ix = pen.floor();
            if let Some(bmp) = db.glyph(g.face, g.gid, size, pen - ix, g.synth) {
                self.draw_glyph(&bmp, ix as i32, by, c);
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

fn sample_stops(stops: &[(f32, Color)], t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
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
            let lerp = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * f).round() as u8;
            return Color::rgba(
                lerp(a.1.r, b.1.r),
                lerp(a.1.g, b.1.g),
                lerp(a.1.b, b.1.b),
                lerp(a.1.a, b.1.a),
            );
        }
    }
    stops[stops.len() - 1].1
}

#[cfg(test)]
mod tests {
    use super::*;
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
            },
            RectF::new(0.0, 0.0, 4.0, 1.0),
            1.0,
        );
        assert_eq!(g.get(2, 0), [255, 0, 0, 255]);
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
}
