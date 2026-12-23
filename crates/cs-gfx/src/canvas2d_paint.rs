//! The canvas's gradients and image sampler ([`Paint`]s).

use crate::canvas2d::{premul, Paint, Px};
use crate::Color;

/// An affine map `[a, b, c, d, e, f]`: `x' = a x + c y + e`,
/// `y' = b x + d y + f`.
pub type Affine = [f64; 6];

pub(crate) fn apply(m: &Affine, x: f64, y: f64) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GradientShape {
    Linear {
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
    },
    /// Between two circles.
    Radial {
        x0: f64,
        y0: f64,
        r0: f64,
        x1: f64,
        y1: f64,
        r1: f64,
    },
    /// From `angle` (radians, clockwise from the x axis) around a point.
    Conic {
        angle: f64,
        x: f64,
        y: f64,
    },
}

/// A gradient; its stops are kept in order.
#[derive(Clone, Debug, PartialEq)]
pub struct Gradient {
    pub shape: GradientShape,
    stops: Vec<(f32, Color)>,
}

impl Gradient {
    pub fn new(shape: GradientShape) -> Gradient {
        Gradient {
            shape,
            stops: Vec::new(),
        }
    }

    pub fn stop_count(&self) -> usize {
        self.stops.len()
    }

    /// Add a stop after those at the same or a smaller offset.
    pub fn add_stop(&mut self, offset: f32, c: Color) {
        let i = self.stops.partition_point(|s| s.0 <= offset);
        self.stops.insert(i, (offset, c));
    }

    /// Does this gradient paint nothing (no stops, or no extent)?
    pub fn is_empty(&self) -> bool {
        self.stops.is_empty()
            || match self.shape {
                GradientShape::Linear { x0, y0, x1, y1 } => x0 == x1 && y0 == y1,
                GradientShape::Radial {
                    x0,
                    y0,
                    r0,
                    x1,
                    y1,
                    r1,
                } => x0 == x1 && y0 == y1 && r0 == r1,
                GradientShape::Conic { .. } => false,
            }
    }

    /// The stretches of one interpolation each, in order; they cover every
    /// offset.
    fn ramps(&self) -> Vec<Ramp> {
        let c = |c: Color| [c.r as f32, c.g as f32, c.b as f32, c.a as f32 / 255.0];
        let (Some(first), Some(last)) = (self.stops.first(), self.stops.last()) else {
            return Vec::new();
        };
        let flat = |end: f32, color: Color| Ramp {
            start: 0.0,
            end,
            from: c(color),
            by: [0.0; 4],
        };
        let mut out = vec![flat(first.0, first.1)];
        for w in self.stops.windows(2) {
            let ((o0, a), (o1, b)) = (w[0], w[1]);
            if o1 > o0 {
                let (a, b) = (c(a), c(b));
                out.push(Ramp {
                    start: o0,
                    end: o1,
                    from: a,
                    by: std::array::from_fn(|i| (b[i] - a[i]) / (o1 - o0)),
                });
            }
        }
        out.push(flat(f32::INFINITY, last.1));
        out
    }

    /// The map from points to offsets, with what it needs worked out.
    fn field(&self) -> Field {
        match self.shape {
            GradientShape::Linear { x0, y0, x1, y1 } => {
                let (dx, dy) = (x1 - x0, y1 - y0);
                let l = dx * dx + dy * dy;
                Field::Linear(dx / l, dy / l, -(x0 * dx + y0 * dy) / l)
            }
            // around one centre: the distance, scaled
            GradientShape::Radial {
                x0,
                y0,
                r0,
                x1,
                y1,
                r1,
            } if x0 == x1 && y0 == y1 => Field::Rings {
                x: x0,
                y: y0,
                k: 1.0 / (r1 - r0),
                t0: -r0 / (r1 - r0),
            },
            shape => Field::Other(shape),
        }
    }
}

/// Colours between two offsets: straight, the alpha from 0 to 1.
struct Ramp {
    start: f32,
    end: f32,
    from: [f32; 4],
    /// The change per unit of offset.
    by: [f32; 4],
}

impl Ramp {
    /// The colour at `t`, interpolated without premultiplying (as the
    /// canvas standard asks, unlike CSS gradients).
    #[inline]
    fn color(&self, t: f32) -> Px {
        let k = t - self.start;
        let al = self.from[3] + self.by[3] * k;
        let ch = |i: usize| ((self.from[i] + self.by[i] * k) * al + 0.5) as u8;
        [ch(0), ch(1), ch(2), (al * 255.0 + 0.5) as u8]
    }
}

enum Field {
    /// `a x + b y + c`.
    Linear(f64, f64, f64),
    Rings {
        x: f64,
        y: f64,
        k: f64,
        t0: f64,
    },
    Other(GradientShape),
}

impl Field {
    /// How far along the gradient a point is; `None` where a radial
    /// gradient's circles never reach.
    #[inline]
    fn offset(&self, x: f64, y: f64) -> Option<f64> {
        match *self {
            Field::Linear(a, b, c) => Some(a * x + b * y + c),
            Field::Rings {
                x: cx,
                y: cy,
                k,
                t0,
            } => {
                let (dx, dy) = (x - cx, y - cy);
                Some((dx * dx + dy * dy).sqrt() * k + t0)
            }
            Field::Other(GradientShape::Conic {
                angle,
                x: cx,
                y: cy,
            }) => {
                let t = ((y - cy).atan2(x - cx) - angle) / std::f64::consts::TAU;
                Some(t.rem_euclid(1.0))
            }
            Field::Other(GradientShape::Radial {
                x0,
                y0,
                r0,
                x1,
                y1,
                r1,
            }) => {
                // the largest t with |p - c(t)| = r(t) and r(t) >= 0
                let (cx, cy, dr) = (x1 - x0, y1 - y0, r1 - r0);
                let (px, py) = (x - x0, y - y0);
                let a = cx * cx + cy * cy - dr * dr;
                let b = px * cx + py * cy + r0 * dr;
                let c = px * px + py * py - r0 * r0;
                let ok = |t: f64| (r0 + t * dr >= 0.0).then_some(t);
                if a.abs() < 1e-9 {
                    return if b == 0.0 { None } else { ok(c / (2.0 * b)) };
                }
                let disc = b * b - a * c;
                if disc < 0.0 {
                    return None;
                }
                let s = disc.sqrt();
                let (t0, t1) = ((b + s) / a, (b - s) / a);
                ok(t0.max(t1)).or_else(|| ok(t0.min(t1)))
            }
            Field::Other(GradientShape::Linear { .. }) => None,
        }
    }
}

/// A gradient seen through a transform.
pub struct GradientPaint {
    ramps: Vec<Ramp>,
    field: Field,
    /// Device pixels to the gradient's space.
    inverse: Affine,
}

impl GradientPaint {
    pub fn new(gradient: &Gradient, inverse: Affine) -> GradientPaint {
        GradientPaint {
            ramps: gradient.ramps(),
            field: gradient.field(),
            inverse,
        }
    }
}

impl Paint for GradientPaint {
    fn row(&self, x: i32, y: i32, out: &mut [Px]) {
        let m = &self.inverse;
        let (ux, uy) = apply(m, x as f64 + 0.5, y as f64 + 0.5);
        // neighbours are mostly on the same ramp
        let mut r = 0;
        for (i, o) in out.iter_mut().enumerate() {
            let i = i as f64;
            let Some(t) = self.field.offset(ux + m[0] * i, uy + m[1] * i) else {
                *o = [0; 4];
                continue;
            };
            let t = t as f32;
            while r > 0 && t < self.ramps[r - 1].end {
                r -= 1;
            }
            while r + 1 < self.ramps.len() && t >= self.ramps[r].end {
                r += 1;
            }
            *o = self.ramps.get(r).map_or([0; 4], |r| r.color(t));
        }
    }
}

/// An image seen through a transform.
pub struct ImagePaint<'a> {
    pub width: u32,
    pub height: u32,
    /// RGBA8, `width * height` pixels.
    pub data: &'a [u8],
    /// Are the pixels premultiplied?
    pub premultiplied: bool,
    /// Device pixels to image pixels.
    pub inverse: Affine,
    /// The pixels that may be read (`x0, y0, x1, y1`, not empty, inside the
    /// image): outside them the nearest one is used, so a sprite doesn't
    /// bleed into its neighbour.
    pub source: [u32; 4],
    /// Repeat across x and y (a pattern). `None`: a drawn image, whose
    /// edges are extended.
    pub tile: Option<(bool, bool)>,
    pub smooth: bool,
    /// Samples per axis at most, when the image is shrunk (see [`box_for`]).
    pub samples: f64,
}

/// Four channels at once, `f / 256` of the way from `a` to `b`.
#[inline]
fn lerp(a: u32, b: u32, f: u32) -> u32 {
    const HALF: u32 = 0x00ff_00ff;
    let mix = |a: u32, b: u32| (a * (256 - f) + b * f + 0x0080_0080) >> 8 & HALF;
    mix(a & HALF, b & HALF) | mix(a >> 8 & HALF, b >> 8 & HALF) << 8
}

/// Samples per axis when an image is shrunk, for a drawing of a usual size.
const MAX_BOX: f64 = 8.0;
/// Samples one drawing may take in all.
const MAX_SAMPLES: f64 = (1 << 26) as f64;

/// The samples per axis for a drawing of `area` device pixels.
pub fn box_for(area: u64) -> f64 {
    (MAX_SAMPLES / area.max(1) as f64)
        .sqrt()
        .clamp(1.0, MAX_BOX)
}

impl ImagePaint<'_> {
    #[inline]
    fn at(&self, x: usize, y: usize) -> Px {
        let i = (y * self.width as usize + x) * 4;
        let d = &self.data[i..i + 4];
        let p = [d[0], d[1], d[2], d[3]];
        if self.premultiplied {
            p
        } else {
            premul(p)
        }
    }

    /// The pixel at `(x, y)`, which may lie outside the image.
    #[inline]
    fn get(&self, x: i64, y: i64) -> Px {
        let [x0, y0, x1, y1] = self.source.map(i64::from);
        let axis = |v: i64, a: i64, b: i64, tile: Option<bool>| match tile {
            Some(true) => Some(v.rem_euclid(b)),
            Some(false) => (a..b).contains(&v).then_some(v),
            None => Some(v.clamp(a, b - 1)),
        };
        let tx = axis(x, x0, x1, self.tile.map(|t| t.0));
        let ty = axis(y, y0, y1, self.tile.map(|t| t.1));
        match (tx, ty) {
            (Some(x), Some(y)) => self.at(x as usize, y as usize),
            _ => [0; 4],
        }
    }

    /// Whole pixels from `(x, y)` on, one after the other.
    fn copy(&self, mut x: i64, y: i64, mut out: &mut [Px]) {
        let [x0, y0, x1, y1] = self.source.map(i64::from);
        let y = match self.tile {
            Some((_, true)) => y.rem_euclid(y1),
            Some((_, false)) if !(y0..y1).contains(&y) => return out.fill([0; 4]),
            Some(_) => y,
            None => y.clamp(y0, y1 - 1),
        };
        while !out.is_empty() {
            if self.tile.is_some_and(|t| t.0) {
                x = x.rem_euclid(x1);
            }
            let (n, inside) = if x < x0 {
                (x0 - x, false)
            } else if x < x1 {
                (x1 - x, true)
            } else {
                (i64::MAX, false)
            };
            let n = n.min(out.len() as i64) as usize;
            let (run, rest) = out.split_at_mut(n);
            if inside {
                let i = (y as usize * self.width as usize + x as usize) * 4;
                let src = self.data[i..i + n * 4].chunks_exact(4);
                for (o, p) in run.iter_mut().zip(src) {
                    let p = [p[0], p[1], p[2], p[3]];
                    *o = if self.premultiplied { p } else { premul(p) };
                }
            } else {
                run.fill(self.get(x, y));
            }
            x += n as i64;
            out = rest;
        }
    }

    /// Between the four pixels around `(u, v)`.
    #[inline]
    fn bilinear(&self, u: f64, v: f64) -> Px {
        let (u, v) = (u - 0.5, v - 0.5);
        let (x, y) = (u.floor(), v.floor());
        let fx = ((u - x) * 256.0 + 0.5) as u32;
        let fy = ((v - y) * 256.0 + 0.5) as u32;
        let (x, y) = (x.clamp(-1e12, 1e12) as i64, y.clamp(-1e12, 1e12) as i64);
        let [x0, y0, x1, y1] = self.source.map(i64::from);
        let inside = x >= x0 && y >= y0 && x < x1 - 1 && y < y1 - 1;
        let get = |x, y| {
            u32::from_le_bytes(if inside {
                self.at(x as usize, y as usize)
            } else {
                self.get(x, y)
            })
        };
        let top = lerp(get(x, y), get(x + 1, y), fx);
        let bot = lerp(get(x, y + 1), get(x + 1, y + 1), fx);
        lerp(top, bot, fy).to_le_bytes()
    }

    /// The average of the `sx` by `sy` pixels around `(u, v)`.
    fn average(&self, u: f64, v: f64, sx: f64, sy: f64) -> Px {
        let (nx, ny) = (
            sx.ceil().min(self.samples) as i64,
            sy.ceil().min(self.samples) as i64,
        );
        let mut sum = [0u32; 4];
        for j in 0..ny {
            let y = (v + ((j as f64 + 0.5) / ny as f64 - 0.5) * sy).floor() as i64;
            for i in 0..nx {
                let x = (u + ((i as f64 + 0.5) / nx as f64 - 0.5) * sx).floor() as i64;
                let p = self.get(x, y);
                for k in 0..4 {
                    sum[k] += p[k] as u32;
                }
            }
        }
        let n = (nx * ny) as u32;
        sum.map(|s| ((s + n / 2) / n) as u8)
    }
}

impl Paint for ImagePaint<'_> {
    fn row(&self, x: i32, y: i32, out: &mut [Px]) {
        let m = &self.inverse;
        let (u, v) = apply(m, x as f64 + 0.5, y as f64 + 0.5);
        let (du, dv) = (m[0], m[1]);
        // image pixels per device pixel
        let (sx, sy) = (m[0].hypot(m[2]), m[1].hypot(m[3]));
        // not scaled or turned, and on whole pixels: a copy
        let still = *m == [1.0, 0.0, 0.0, 1.0, m[4], m[5]];
        if still && (!self.smooth || (m[4].fract() == 0.0 && m[5].fract() == 0.0)) {
            let whole = |v: f64| (v + 1e-6).floor().clamp(-1e12, 1e12) as i64;
            self.copy(whole(u), whole(v), out);
        } else if !self.smooth {
            // (nudged, so a pixel centre on a boundary doesn't flicker)
            for (i, o) in out.iter_mut().enumerate() {
                let (u, v) = (u + du * i as f64, v + dv * i as f64);
                *o = self.get((u + 1e-6).floor() as i64, (v + 1e-6).floor() as i64);
            }
        } else if sx > 1.5 || sy > 1.5 {
            let (sx, sy) = (sx.max(1.0), sy.max(1.0));
            for (i, o) in out.iter_mut().enumerate() {
                *o = self.average(u + du * i as f64, v + dv * i as f64, sx, sy);
            }
        } else {
            for (i, o) in out.iter_mut().enumerate() {
                *o = self.bilinear(u + du * i as f64, v + dv * i as f64);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: Affine = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

    fn row(p: &dyn Paint, y: i32, n: usize) -> Vec<Px> {
        let mut v = vec![[0; 4]; n];
        p.row(0, y, &mut v);
        v
    }

    fn black_to_white(shape: GradientShape) -> Gradient {
        let mut g = Gradient::new(shape);
        g.add_stop(1.0, Color::WHITE);
        g.add_stop(0.0, Color::BLACK);
        g
    }

    #[test]
    fn linear_gradients() {
        let g = black_to_white(GradientShape::Linear {
            x0: 0.0,
            y0: 0.0,
            x1: 100.0,
            y1: 0.0,
        });
        let paint = |g| GradientPaint::new(g, ID);
        let r = row(&paint(&g), 0, 120);
        assert_eq!(r[0][0], 1);
        assert!((r[50][0] as i32 - 128).abs() <= 1);
        assert_eq!(r[110], [255; 4]);
        // stops at one offset make a hard edge, in the order they came
        let mut h = Gradient::new(g.shape);
        for (o, c) in [(0.5, Color::BLACK), (0.5, Color::WHITE)] {
            h.add_stop(o, c);
        }
        let r = row(&paint(&h), 0, 100);
        assert_eq!((r[49][0], r[50][0]), (0, 255));
        // a fade to transparent red stays red
        let mut f = Gradient::new(g.shape);
        f.add_stop(0.0, Color::rgb(255, 0, 0));
        f.add_stop(1.0, Color::rgba(255, 0, 0, 0));
        let r = row(&paint(&f), 0, 100);
        assert_eq!(r[50][0], r[50][3]);
        assert!(Gradient::new(g.shape).is_empty());
    }

    #[test]
    fn radial_and_conic_gradients() {
        let g = black_to_white(GradientShape::Radial {
            x0: 50.0,
            y0: 0.5,
            r0: 0.0,
            x1: 50.0,
            y1: 0.5,
            r1: 50.0,
        });
        let r = row(&GradientPaint::new(&g, ID), 0, 120);
        assert!(r[50][0] < 5 && r[75][0].abs_diff(130) < 3 && r[110][0] == 255);
        // two equal circles side by side: a band, nothing outside it
        let g = black_to_white(GradientShape::Radial {
            x0: 0.0,
            y0: 0.0,
            r0: 10.0,
            x1: 100.0,
            y1: 0.0,
            r1: 10.0,
        });
        assert_eq!(g.field().offset(50.0, 11.0), None);
        assert!(g.field().offset(50.0, 0.0).is_some());
        let c = black_to_white(GradientShape::Conic {
            angle: 0.0,
            x: 0.0,
            y: 0.0,
        });
        assert_eq!(c.field().offset(0.0, 1.0), Some(0.25));
        assert_eq!(c.field().offset(-1.0, 0.0), Some(0.5));
    }

    fn checks() -> Vec<u8> {
        // 2x2: white, black / black, white
        [[255u8; 4], [0, 0, 0, 255], [0, 0, 0, 255], [255; 4]].concat()
    }

    fn image(data: &[u8]) -> ImagePaint<'_> {
        ImagePaint {
            width: 2,
            height: 2,
            data,
            premultiplied: true,
            inverse: ID,
            source: [0, 0, 2, 2],
            tile: None,
            smooth: true,
            samples: MAX_BOX,
        }
    }

    #[test]
    fn image_sampling() {
        let d = checks();
        let reds = |p: &ImagePaint, y, n| row(p, y, n).iter().map(|p| p[0]).collect::<Vec<_>>();
        assert_eq!(
            reds(&image(&d), 0, 3),
            [255, 0, 0],
            "a copy, edges extended"
        );
        let big = ImagePaint {
            inverse: [0.5, 0.0, 0.0, 0.5, 0.0, 0.0],
            ..image(&d)
        };
        assert_eq!(reds(&big, 0, 4), [255, 191, 64, 0]);
        let sharp = ImagePaint {
            smooth: false,
            samples: MAX_BOX,
            ..big
        };
        assert_eq!(reds(&sharp, 0, 4), [255, 255, 0, 0]);
        let small = ImagePaint {
            inverse: [2.0, 0.0, 0.0, 2.0, 0.0, 0.0],
            ..image(&d)
        };
        assert_eq!(reds(&small, 0, 1), [128]);
        // a sprite at the image's right half never reads the left half
        let sprite = ImagePaint {
            inverse: [0.25, 0.0, 0.0, 0.25, 1.0, 0.0],
            source: [1, 0, 2, 1],
            ..image(&d)
        };
        assert_eq!(reds(&sprite, 0, 4), [0; 4]);
    }

    #[test]
    fn patterns_repeat() {
        let d = checks();
        let tiled = |t| ImagePaint {
            tile: Some(t),
            ..image(&d)
        };
        let alphas = |p: &ImagePaint, y| row(p, y, 5).iter().map(|p| p[3]).collect::<Vec<_>>();
        let r = row(&tiled((true, true)), 7, 4);
        assert_eq!([r[0][0], r[1][0], r[2][0], r[3][0]], [0, 255, 0, 255]);
        assert_eq!(alphas(&tiled((false, true)), 9), [255, 255, 0, 0, 0]);
        assert_eq!(alphas(&tiled((true, false)), 1), [255; 5]);
        assert_eq!(alphas(&tiled((true, false)), 2), [0; 5]);
    }
}
