//! Anti-aliased scanline coverage rasterizer.
//!
//! Each line segment of the outline adds its signed area contribution to
//! an accumulation buffer; a running prefix sum over the buffer then
//! yields exact per-pixel coverage (the approach popularized by font-rs).
//! Quadratic Bézier curves are flattened to lines first.

use crate::ttf::{Outline, Point};

pub struct Rasterizer {
    w: usize,
    h: usize,
    acc: Vec<f32>,
}

impl Rasterizer {
    pub fn new(w: usize, h: usize) -> Rasterizer {
        Rasterizer {
            w,
            h,
            acc: vec![0.0; w * h + 4],
        }
    }

    /// Add a line of an outline. Left and right of the image count as its
    /// edges.
    pub fn line(&mut self, p0: (f32, f32), p1: (f32, f32)) {
        let w = self.w as f32;
        let inside = |x: f32| (0.0..=w).contains(&x);
        if inside(p0.0) && inside(p1.0) {
            return self.line_inside(p0, p1);
        }
        // cut where it crosses the edges
        let mut cuts = [0.0, 1.0, 1.0, 1.0];
        let mut n = 1;
        for edge in [0.0, w] {
            let t = (edge - p0.0) / (p1.0 - p0.0);
            if t > 0.0 && t < 1.0 {
                cuts[n] = t;
                n += 1;
            }
        }
        if n == 3 && cuts[1] > cuts[2] {
            cuts.swap(1, 2);
        }
        let at = |t: f32| {
            let p = if t == 1.0 {
                p1
            } else {
                (p0.0 + (p1.0 - p0.0) * t, p0.1 + (p1.1 - p0.1) * t)
            };
            (p.0.clamp(0.0, w), p.1)
        };
        for c in cuts[..n + 1].windows(2) {
            self.line_inside(at(c[0]), at(c[1]));
        }
    }

    fn line_inside(&mut self, p0: (f32, f32), p1: (f32, f32)) {
        if (p0.1 - p1.1).abs() <= f32::EPSILON {
            return;
        }
        let (dir, p0, p1) = if p0.1 < p1.1 {
            (1.0, p0, p1)
        } else {
            (-1.0, p1, p0)
        };
        let dxdy = (p1.0 - p0.0) / (p1.1 - p0.1);
        let mut x = p0.0;
        let y0 = p0.1.max(0.0) as usize;
        if p0.1 < 0.0 {
            x -= p0.1 * dxdy;
        }
        let w = self.w;
        let acc = &mut self.acc;
        let last = acc.len() - 1;
        for y in y0..self.h.min(p1.1.ceil().max(0.0) as usize) {
            let linestart = y * w;
            let dy = ((y + 1) as f32).min(p1.1) - (y as f32).max(p0.1);
            let xnext = x + dxdy * dy;
            let d = dy * dir;
            let (x0, x1) = if x < xnext { (x, xnext) } else { (xnext, x) };
            let x0floor = x0.floor();
            let x0i = x0floor as i64;
            let x1ceil = x1.ceil();
            let x1i = x1ceil as i64;
            let idx = |xi: i64| -> usize { ((linestart as i64 + xi).max(0) as usize).min(last) };
            if x1i <= x0i + 1 {
                let xmf = 0.5 * (x + xnext) - x0floor;
                acc[idx(x0i)] += d - d * xmf;
                acc[idx(x0i + 1)] += d * xmf;
            } else {
                let s = (x1 - x0).recip();
                let x0f = x0 - x0floor;
                let a0 = 0.5 * s * (1.0 - x0f) * (1.0 - x0f);
                let x1f = x1 - x1ceil + 1.0;
                let am = 0.5 * s * x1f * x1f;
                acc[idx(x0i)] += d * a0;
                if x1i == x0i + 2 {
                    acc[idx(x0i + 1)] += d * (1.0 - a0 - am);
                } else {
                    let a1 = s * (1.5 - x0f);
                    acc[idx(x0i + 1)] += d * (a1 - a0);
                    for xi in x0i + 2..x1i - 1 {
                        acc[idx(xi)] += d * s;
                    }
                    let a2 = a1 + (x1i - x0i - 3) as f32 * s;
                    acc[idx(x1i - 1)] += d * (1.0 - a2 - am);
                }
                acc[idx(x1i)] += d * am;
            }
            x = xnext;
        }
    }

    pub fn quad(&mut self, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32)) {
        let devx = p0.0 - 2.0 * p1.0 + p2.0;
        let devy = p0.1 - 2.0 * p1.1 + p2.1;
        let devsq = devx * devx + devy * devy;
        if devsq < 0.333 {
            self.line(p0, p2);
            return;
        }
        let tol = 3.0;
        let n = 1 + (tol * devsq).sqrt().sqrt().floor() as usize;
        let mut prev = p0;
        let nrecip = 1.0 / n as f32;
        let mut t = 0.0;
        for _ in 0..n - 1 {
            t += nrecip;
            let a = (prev.0, prev.1);
            let _ = a;
            let mt = 1.0 - t;
            let p = (
                mt * mt * p0.0 + 2.0 * mt * t * p1.0 + t * t * p2.0,
                mt * mt * p0.1 + 2.0 * mt * t * p1.1 + t * t * p2.1,
            );
            self.line(prev, p);
            prev = p;
        }
        self.line(prev, p2);
    }

    /// Coverage values 0..=255 (row-major, w × h).
    pub fn coverage(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.w * self.h);
        let mut sum = 0.0f32;
        for &a in &self.acc[..self.w * self.h] {
            sum += a;
            let c = sum.abs().min(1.0);
            out.push((c * 255.0 + 0.5) as u8);
        }
        out
    }
}

/// Rasterize an outline transformed by `scale` (font units → pixels),
/// with the pixel origin at (`ox`, `oy`) and y pointing down.
pub fn rasterize(
    outline: &Outline,
    scale: f32,
    ox: f32,
    oy: f32,
    w: usize,
    h: usize,
    synthetic_skew: f32,
) -> Vec<u8> {
    let mut r = Rasterizer::new(w, h);
    let tf = |p: &Point| {
        (
            p.x * scale + ox + p.y * scale * synthetic_skew,
            oy - p.y * scale,
        )
    };
    for c in &outline.contours {
        let n = c.len();
        if n < 2 {
            continue;
        }
        // Start at an on-curve point (or the midpoint of two off-curve ones).
        let start_idx = c.iter().position(|p| p.on);
        let (start, rotated): ((f32, f32), Vec<Point>) = match start_idx {
            Some(i) => (
                tf(&c[i]),
                c[i..].iter().chain(c[..i].iter()).copied().collect(),
            ),
            None => {
                let a = tf(&c[0]);
                let b = tf(&c[n - 1]);
                (((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0), c.clone())
            }
        };
        let mut cur = start;
        let mut ctrl: Option<(f32, f32)> = None;
        let pts: Vec<Point> = if start_idx.is_some() {
            rotated[1..].to_vec()
        } else {
            rotated
        };
        for p in pts.iter().chain(std::iter::once(&Point {
            x: f32::NAN,
            y: f32::NAN,
            on: true,
        })) {
            let (q, on) = if p.x.is_nan() {
                (start, true)
            } else {
                (tf(p), p.on)
            };
            match (ctrl, on) {
                (None, true) => {
                    r.line(cur, q);
                    cur = q;
                }
                (None, false) => ctrl = Some(q),
                (Some(c1), true) => {
                    r.quad(cur, c1, q);
                    cur = q;
                    ctrl = None;
                }
                (Some(c1), false) => {
                    let mid = ((c1.0 + q.0) / 2.0, (c1.1 + q.1) / 2.0);
                    r.quad(cur, c1, mid);
                    cur = mid;
                    ctrl = Some(q);
                }
            }
        }
    }
    r.coverage()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn square_coverage() {
        let mut r = Rasterizer::new(10, 10);
        // a 4x4 square from (2,2) to (6,6), clockwise in y-down space
        r.line((2.0, 2.0), (6.0, 2.0));
        r.line((6.0, 2.0), (6.0, 6.0));
        r.line((6.0, 6.0), (2.0, 6.0));
        r.line((2.0, 6.0), (2.0, 2.0));
        let c = r.coverage();
        assert_eq!(c[3 * 10 + 3], 255);
        assert_eq!(c[1 * 10 + 1], 0);
        assert_eq!(c[7 * 10 + 7], 0);
        let total: u32 = c.iter().map(|&v| v as u32).sum();
        assert_eq!(total, 16 * 255);
        // half-pixel offset gives partial coverage at the edges
        let mut r = Rasterizer::new(10, 10);
        r.line((2.5, 2.0), (6.5, 2.0));
        r.line((6.5, 2.0), (6.5, 6.0));
        r.line((6.5, 6.0), (2.5, 6.0));
        r.line((2.5, 6.0), (2.5, 2.0));
        let c = r.coverage();
        assert!((126..=129).contains(&c[3 * 10 + 2]));
    }
}
