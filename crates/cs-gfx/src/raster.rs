//! Anti-aliased polygon fill by signed-area coverage accumulation.
//!
//! Every edge adds the signed area it sweeps to the cells of its scanlines;
//! a running sum along each row then gives the winding-weighted coverage of
//! each pixel. An axis-aligned polygon with whole-pixel corners covers its
//! pixels exactly; slanted edges get exact area coverage while they cross a
//! pixel alone (where two edges share a pixel the sum is exact for the
//! non-overlapping case and approximate otherwise, which is invisible).
//!
//! The polygons come from hostile pages: non-finite points are dropped with
//! their polygon, coordinates are clamped to [`MAX_COORD`], and the buffer
//! never exceeds the clip rectangle.

use cs_api::Rect;

/// Coordinates beyond this are clamped before rasterizing.
pub const MAX_COORD: f32 = 1.0e6;

/// A polygon: closed implicitly.
pub type Poly = Vec<(f32, f32)>;

/// Per-pixel coverage (0..=255) of a rectangle of the canvas.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mask {
    pub rect: Rect,
    /// `rect.w * rect.h` values, row by row.
    pub cov: Vec<u8>,
}

impl Mask {
    pub fn get(&self, x: i32, y: i32) -> u8 {
        if !self.rect.contains(x, y) {
            return 0;
        }
        self.cov[(y - self.rect.y) as usize * self.rect.w as usize + (x - self.rect.x) as usize]
    }
}

/// Which side of a crossing counts as inside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FillRule {
    NonZero,
    EvenOdd,
}

/// The coverage of `polys` inside `clip`; `None` if nothing is covered
/// (or there is nothing to cover).
pub fn coverage(polys: &[Poly], rule: FillRule, clip: Rect) -> Option<Mask> {
    if clip.is_empty() {
        return None;
    }
    // bounds of the usable polygons
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    let mut usable = false;
    for p in polys {
        if p.len() < 3 || p.iter().any(|&(x, y)| !x.is_finite() || !y.is_finite()) {
            continue;
        }
        usable = true;
        for &(x, y) in p {
            let (x, y) = (clamp(x), clamp(y));
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
    }
    if !usable {
        return None;
    }
    let bounds = Rect::new(
        x0.floor() as i32,
        y0.floor() as i32,
        (x1.ceil() as i32 - x0.floor() as i32).max(0),
        (y1.ceil() as i32 - y0.floor() as i32).max(0),
    );
    let rect = bounds.intersect(&clip);
    if rect.is_empty() {
        return None;
    }
    let (w, h) = (rect.w as usize, rect.h as usize);
    let stride = w + 2;
    let mut acc = vec![0.0f32; stride * h];
    let (ox, oy) = (rect.x as f32, rect.y as f32);
    for p in polys {
        if p.len() < 3 || p.iter().any(|&(x, y)| !x.is_finite() || !y.is_finite()) {
            continue;
        }
        let n = p.len();
        for i in 0..n {
            let (ax, ay) = p[i];
            let (bx, by) = p[(i + 1) % n];
            edge(
                &mut acc,
                stride,
                w,
                h,
                (clamp(ax) - ox, clamp(ay) - oy),
                (clamp(bx) - ox, clamp(by) - oy),
            );
        }
    }
    let mut cov = vec![0u8; w * h];
    let mut any = false;
    for y in 0..h {
        let row = &acc[y * stride..y * stride + w];
        let out = &mut cov[y * w..(y + 1) * w];
        let mut sum = 0.0f32;
        for (o, &a) in out.iter_mut().zip(row) {
            sum += a;
            let c = fold(sum, rule);
            let v = (c * 255.0 + 0.5) as u8;
            any |= v != 0;
            *o = v;
        }
    }
    any.then_some(Mask { rect, cov })
}

fn clamp(v: f32) -> f32 {
    v.clamp(-MAX_COORD, MAX_COORD)
}

fn fold(sum: f32, rule: FillRule) -> f32 {
    let a = sum.abs();
    match rule {
        FillRule::NonZero => a.min(1.0),
        FillRule::EvenOdd => {
            let t = a % 2.0;
            if t > 1.0 {
                2.0 - t
            } else {
                t
            }
        }
    }
}

/// Add one edge's area to `acc` (coordinates relative to the buffer).
fn edge(acc: &mut [f32], stride: usize, w: usize, h: usize, p0: (f32, f32), p1: (f32, f32)) {
    if p0.1 == p1.1 {
        return;
    }
    let (dir, p0, p1) = if p0.1 < p1.1 {
        (1.0f32, p0, p1)
    } else {
        (-1.0, p1, p0)
    };
    if p1.1 <= 0.0 || p0.1 >= h as f32 {
        return;
    }
    let dxdy = (p1.0 - p0.0) / (p1.1 - p0.1);
    let mut x = p0.0;
    if p0.1 < 0.0 {
        x -= p0.1 * dxdy;
    }
    let wf = w as f32;
    let y_first = p0.1.max(0.0) as usize;
    let y_last = (p1.1.ceil() as usize).min(h);
    for y in y_first..y_last {
        let line = y * stride;
        let dy = ((y + 1) as f32).min(p1.1) - (y as f32).max(p0.1);
        let xnext = x + dxdy * dy;
        let d = dy * dir;
        let (a, b) = if x < xnext { (x, xnext) } else { (xnext, x) };
        // an edge outside the buffer still changes the sum of the pixels
        // to its right: pin it to the border
        let (a, b) = (a.clamp(0.0, wf), b.clamp(0.0, wf));
        let a_floor = a.floor();
        let a_i = a_floor as usize;
        let b_ceil = b.ceil();
        let b_i = b_ceil as usize;
        if b_i <= a_i + 1 {
            let xmf = 0.5 * (a + b) - a_floor;
            acc[line + a_i] += d - d * xmf;
            acc[line + a_i + 1] += d * xmf;
        } else {
            let s = 1.0 / (b - a);
            let af = a - a_floor;
            let a0 = 0.5 * s * (1.0 - af) * (1.0 - af);
            let bf = b - b_ceil + 1.0;
            let am = 0.5 * s * bf * bf;
            acc[line + a_i] += d * a0;
            if b_i == a_i + 2 {
                acc[line + a_i + 1] += d * (1.0 - a0 - am);
            } else {
                let a1 = s * (1.5 - af);
                acc[line + a_i + 1] += d * (a1 - a0);
                for xi in a_i + 2..b_i - 1 {
                    acc[line + xi] += d * s;
                }
                let a2 = a1 + (b_i - a_i - 3) as f32 * s;
                acc[line + b_i - 1] += d * (1.0 - a2 - am);
            }
            acc[line + b_i] += d * am;
        }
        x = xnext;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BIG: Rect = Rect::new(-1000, -1000, 4000, 4000);

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Poly {
        vec![(x, y), (x + w, y), (x + w, y + h), (x, y + h)]
    }

    fn area(m: &Mask) -> f64 {
        m.cov.iter().map(|&c| c as f64).sum::<f64>() / 255.0
    }

    #[test]
    fn a_whole_pixel_rect_covers_exactly_its_pixels() {
        let m = coverage(&[rect(3.0, 4.0, 10.0, 10.0)], FillRule::NonZero, BIG).unwrap();
        let full = m.cov.iter().filter(|&&c| c == 255).count();
        let part = m.cov.iter().filter(|&&c| c != 0 && c != 255).count();
        assert_eq!((full, part), (100, 0));
        assert_eq!(m.rect, Rect::new(3, 4, 10, 10));
        assert_eq!(m.get(3, 4), 255);
        assert_eq!(m.get(12, 13), 255);
        assert_eq!(m.get(13, 13), 0);
        assert_eq!(m.get(2, 4), 0);
    }

    #[test]
    fn a_fractional_rect_has_area_coverage() {
        let m = coverage(&[rect(0.5, 0.25, 2.0, 1.0)], FillRule::NonZero, BIG).unwrap();
        assert!((area(&m) - 2.0).abs() < 0.02, "{}", area(&m));
        assert_eq!(m.get(0, 0), 96, "0.5 x 0.75 of a pixel");
        assert_eq!(m.get(1, 0), 191, "a whole column, 0.75 high");
    }

    #[test]
    fn a_circle_has_area_pi_r_squared() {
        for r in [3.0f32, 20.0, 100.0] {
            let pts: Poly = (0..720)
                .map(|i| {
                    let a = i as f32 / 720.0 * std::f32::consts::TAU;
                    (50.3 + r * a.cos(), 61.7 + r * a.sin())
                })
                .collect();
            let m = coverage(&[pts], FillRule::NonZero, BIG).unwrap();
            let want = std::f64::consts::PI * (r as f64).powi(2);
            assert!(
                (area(&m) - want).abs() / want < 0.005,
                "r={r}: {} vs {want}",
                area(&m)
            );
        }
    }

    #[test]
    fn orientation_does_not_matter() {
        let mut p = rect(1.0, 1.0, 5.0, 3.0);
        let a = coverage(&[p.clone()], FillRule::NonZero, BIG).unwrap();
        p.reverse();
        assert_eq!(a, coverage(&[p], FillRule::NonZero, BIG).unwrap());
    }

    fn star() -> Poly {
        // a pentagram drawn in one stroke: the middle pentagon winds twice
        (0..5)
            .map(|i| {
                let a = (i * 2) as f32 / 5.0 * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
                (50.0 + 40.0 * a.cos(), 50.0 + 40.0 * a.sin())
            })
            .collect()
    }

    #[test]
    fn nonzero_fills_the_star_centre_and_evenodd_does_not() {
        let nz = coverage(&[star()], FillRule::NonZero, BIG).unwrap();
        let eo = coverage(&[star()], FillRule::EvenOdd, BIG).unwrap();
        assert_eq!(nz.get(50, 50), 255);
        assert_eq!(eo.get(50, 50), 0);
        // a point of an arm is filled by both
        assert_eq!(nz.get(50, 20), 255);
        assert_eq!(eo.get(50, 20), 255);
        assert!(area(&nz) > area(&eo) + 300.0, "{} {}", area(&nz), area(&eo));
    }

    #[test]
    fn two_overlapping_same_way_rects_union_for_nonzero_and_cancel_for_evenodd() {
        let polys = [rect(0.0, 0.0, 10.0, 10.0), rect(5.0, 0.0, 10.0, 10.0)];
        let nz = coverage(&polys, FillRule::NonZero, BIG).unwrap();
        assert_eq!(area(&nz), 150.0);
        let eo = coverage(&polys, FillRule::EvenOdd, BIG).unwrap();
        assert_eq!(area(&eo), 100.0);
        assert_eq!(eo.get(7, 5), 0);
    }

    #[test]
    fn the_clip_bounds_the_mask() {
        let clip = Rect::new(5, 5, 3, 3);
        let m = coverage(&[rect(0.0, 0.0, 100.0, 100.0)], FillRule::NonZero, clip).unwrap();
        assert_eq!(m.rect, clip);
        assert!(m.cov.iter().all(|&c| c == 255));
        assert!(coverage(&[rect(20.0, 20.0, 5.0, 5.0)], FillRule::NonZero, clip).is_none());
        // edges left of and above the clip still fill what they enclose
        let m = coverage(&[rect(-50.0, -50.0, 56.0, 56.0)], FillRule::NonZero, clip).unwrap();
        assert_eq!(m.get(5, 5), 255);
        assert_eq!(m.get(6, 6), 0);
    }

    #[test]
    fn hostile_coordinates_are_survived() {
        let clip = Rect::new(0, 0, 50, 50);
        for v in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let p = vec![(0.0, 0.0), (v, 10.0), (10.0, 10.0)];
            assert!(coverage(&[p], FillRule::NonZero, clip).is_none());
        }
        let huge = vec![(-1e30, -1e30), (1e30, -1e30), (1e30, 1e30), (-1e30, 1e30)];
        let m = coverage(&[huge], FillRule::NonZero, clip).unwrap();
        assert!(m.cov.iter().all(|&c| c == 255));
        let sliver = vec![(0.0, 0.0), (1e30, 1.0), (-1e30, 2.0)];
        let _ = coverage(&[sliver], FillRule::EvenOdd, clip);
        // degenerate: fewer than three points, zero area
        assert!(coverage(&[vec![(1.0, 1.0), (5.0, 5.0)]], FillRule::NonZero, clip).is_none());
        assert!(coverage(&[rect(3.0, 3.0, 0.0, 9.0)], FillRule::NonZero, clip).is_none());
    }

    #[test]
    fn a_diagonal_half_square() {
        let tri = vec![(0.0, 0.0), (10.0, 0.0), (0.0, 10.0)];
        let m = coverage(&[tri], FillRule::NonZero, BIG).unwrap();
        assert!((area(&m) - 50.0).abs() < 0.1, "{}", area(&m));
        assert_eq!(m.get(0, 0), 255);
        assert_eq!(m.get(9, 9), 0);
    }
}
