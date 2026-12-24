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

    /// The product of two masks, over where their rectangles meet.
    pub fn intersect(&self, o: &Mask) -> Mask {
        let rect = self.rect.intersect(&o.rect);
        let mut cov = Vec::with_capacity(rect.w.max(0) as usize * rect.h.max(0) as usize);
        for y in rect.y..rect.bottom() {
            cov.extend(
                (rect.x..rect.right())
                    .map(|x| ((self.get(x, y) as u32 * o.get(x, y) as u32 + 127) / 255) as u8),
            );
        }
        Mask { rect, cov }
    }
}

/// Which side of a crossing counts as inside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FillRule {
    NonZero,
    EvenOdd,
}

/// The raster work of `polys` inside `clip`: the visible area of their
/// bounds plus the rows each edge crosses. Callers that draw what a page
/// asks for refuse a shape whose work is out of proportion.
pub fn work(polys: &[Poly], clip: Rect) -> u64 {
    let (cy0, cy1) = (clip.y as f32, clip.bottom() as f32);
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    let mut rows = 0u64;
    for p in polys {
        for (i, &(x, y)) in p.iter().enumerate() {
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            let (_, ny) = p[(i + 1) % p.len()];
            let (a, b) = (y.min(ny).max(cy0), y.max(ny).min(cy1));
            rows += (b - a).max(0.0) as u64 + 1;
        }
    }
    let w = (x1.min(clip.right() as f32) - x0.max(clip.x as f32)).max(0.0) as u64 + 1;
    let h = (y1.min(cy1) - y0.max(cy0)).max(0.0) as u64 + 1;
    rows.saturating_add(w.saturating_mul(h))
}

/// The coverage of `polys` inside `clip`; `None` if nothing is covered
/// (or there is nothing to cover).
pub fn coverage(polys: &[Poly], rule: FillRule, clip: Rect) -> Option<Mask> {
    coverage_spans(polys, rule, clip).map(|(m, _)| m)
}

/// The columns of a mask's row that may be covered, `start..end` from the
/// mask's left edge; the row is zero outside them.
pub type Span = (u32, u32);

/// [`coverage`], with the span of every row, so a long thin diagonal costs
/// its length and not its bounding box.
pub fn coverage_spans(polys: &[Poly], rule: FillRule, clip: Rect) -> Option<(Mask, Vec<Span>)> {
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
    let mut spans: Vec<Span> = vec![(u32::MAX, 0); h];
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
                &mut spans,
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
        // past the last cell an edge touched the sum is back to zero
        let (a, b) = (spans[y].0 as usize, (spans[y].1 as usize).min(w));
        if a >= b {
            spans[y] = (0, 0);
            continue;
        }
        spans[y].1 = b as u32;
        let row = &acc[y * stride + a..y * stride + b];
        let out = &mut cov[y * w + a..y * w + b];
        let mut sum = 0.0f32;
        for (o, &a) in out.iter_mut().zip(row) {
            sum += a;
            let c = fold(sum, rule);
            let v = (c * 255.0 + 0.5) as u8;
            any |= v != 0;
            *o = v;
        }
    }
    any.then_some((Mask { rect, cov }, spans))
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

/// Add one edge's area to `acc` (coordinates relative to the buffer) and
/// widen the spans of the rows it crosses.
fn edge(
    acc: &mut [f32],
    spans: &mut [Span],
    stride: usize,
    w: usize,
    h: usize,
    p0: (f32, f32),
    p1: (f32, f32),
) {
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
        let line = &mut acc[y * stride..][..stride];
        let dy = ((y + 1) as f32).min(p1.1) - (y as f32).max(p0.1);
        let xnext = x + dxdy * dy;
        let d = dy * dir;
        let (a, b) = if x < xnext { (x, xnext) } else { (xnext, x) };
        // the parts of an edge outside the buffer still change the sum of
        // the pixels to their right: pin them to the border
        let part = |from: f32, to: f32| if b > a { (to - from) / (b - a) } else { 1.0 };
        let (ca, cb) = (a.clamp(0.0, wf), b.clamp(0.0, wf));
        if a < 0.0 && b > 0.0 {
            add(line, 0.0, 0.0, d * part(a, 0.0));
        }
        if a < wf && b > wf {
            add(line, wf, wf, d * part(wf, b));
        }
        let inside = if ca < cb { d * part(ca, cb) } else { d };
        add(line, ca, cb, inside);
        let (a_i, b_i) = (ca.floor() as usize, cb.ceil() as usize);
        let sp = &mut spans[y];
        sp.0 = sp.0.min(a_i as u32);
        sp.1 = sp.1.max(b_i.max(a_i + 1) as u32 + 1);
        x = xnext;
    }
}

/// Add the area of an edge from `a` to `b` that crosses `d` of a row.
fn add(line: &mut [f32], a: f32, b: f32, d: f32) {
    let (a_floor, b_ceil) = (a.floor(), b.ceil());
    let (a_i, b_i) = (a_floor as usize, b_ceil as usize);
    if b_i <= a_i + 1 {
        let xmf = 0.5 * (a + b) - a_floor;
        line[a_i] += d - d * xmf;
        line[a_i + 1] += d * xmf;
    } else {
        let s = 1.0 / (b - a);
        let af = a - a_floor;
        let a0 = 0.5 * s * (1.0 - af) * (1.0 - af);
        let bf = b - b_ceil + 1.0;
        let am = 0.5 * s * bf * bf;
        line[a_i] += d * a0;
        if b_i == a_i + 2 {
            line[a_i + 1] += d * (1.0 - a0 - am);
        } else {
            let a1 = s * (1.5 - af);
            line[a_i + 1] += d * (a1 - a0);
            for xi in a_i + 2..b_i - 1 {
                line[xi] += d * s;
            }
            let a2 = a1 + (b_i - a_i - 3) as f32 * s;
            line[b_i - 1] += d * (1.0 - a2 - am);
        }
        line[b_i] += d * am;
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
    fn spans_hold_every_covered_pixel() {
        let clip = Rect::new(10, 0, 60, 80);
        let shapes = [
            vec![star()],
            vec![vec![(0.0, 0.0), (90.0, 79.0), (90.0, 80.0), (0.0, 1.0)]],
            vec![rect(-5.0, 3.0, 200.0, 4.5), rect(30.5, 20.0, 1.0, 9.0)],
        ];
        for polys in shapes {
            let (m, spans) = coverage_spans(&polys, FillRule::NonZero, clip).unwrap();
            assert_eq!(spans.len(), m.rect.h as usize);
            for (y, &(a, b)) in spans.iter().enumerate() {
                assert!(b as i32 <= m.rect.w);
                for x in 0..m.rect.w as u32 {
                    let v = m.cov[y * m.rect.w as usize + x as usize];
                    assert!(v == 0 || (a..b).contains(&x), "({x}, {y}) outside {a}..{b}");
                }
            }
        }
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
