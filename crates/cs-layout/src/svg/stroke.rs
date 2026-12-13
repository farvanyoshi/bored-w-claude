//! Strokes as polygons: a quad per segment, a wedge per join, a cap
//! polygon per open end. Every polygon is oriented the same way, so the
//! nonzero rule takes their union. Work is done in user space, before the
//! transform, so a non-uniform scale gives an elliptical pen.

use cs_css::style::{LineCap, LineJoin};

use super::path::Subpath;

/// Stroke parameters (user units).
#[derive(Clone, Copy, Debug)]
pub struct Pen {
    pub width: f64,
    pub join: LineJoin,
    pub cap: LineCap,
    pub miter_limit: f64,
    /// User units to device pixels, for choosing how finely to cut arcs.
    pub scale: f64,
}

pub type Poly = Vec<(f64, f64)>;

/// The polygons of the stroke of `subs`, at most `max_polys` of them.
pub fn stroke(subs: &[Subpath], pen: &Pen, max_polys: usize) -> Vec<Poly> {
    let mut out: Vec<Poly> = Vec::new();
    let hw = pen.width / 2.0;
    if !(hw.is_finite() && hw > 0.0) {
        return out;
    }
    for sp in subs {
        if out.len() >= max_polys {
            break;
        }
        // drop repeated points
        let mut pts: Vec<(f64, f64)> = Vec::with_capacity(sp.pts.len());
        for &p in &sp.pts {
            if pts.last() != Some(&p) {
                pts.push(p);
            }
        }
        let mut closed = sp.closed;
        if closed && pts.len() > 1 && pts.first() == pts.last() {
            pts.pop();
        }
        if pts.len() == 1 {
            // a dot: only round and square caps draw it
            let (x, y) = pts[0];
            if sp.pts.len() > 1 || closed {
                match pen.cap {
                    LineCap::Round => out.push(circle(x, y, hw, pen.scale)),
                    LineCap::Square => out.push(vec![
                        (x - hw, y - hw),
                        (x + hw, y - hw),
                        (x + hw, y + hw),
                        (x - hw, y + hw),
                    ]),
                    LineCap::Butt => {}
                }
            }
            continue;
        }
        if pts.len() < 2 {
            continue;
        }
        if pts.len() == 2 {
            closed = false; // a closed two-point path is a line there and back
        }
        let n = pts.len();
        let nseg = if closed { n } else { n - 1 };
        // unit direction of each segment
        let dirs: Vec<(f64, f64)> = (0..nseg)
            .map(|i| {
                let a = pts[i];
                let b = pts[(i + 1) % n];
                let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                let l = dx.hypot(dy);
                (dx / l, dy / l)
            })
            .collect();
        for i in 0..nseg {
            let a = pts[i];
            let b = pts[(i + 1) % n];
            let d = dirs[i];
            let nx = -d.1 * hw;
            let ny = d.0 * hw;
            let (mut a0, mut b0) = (a, b);
            if !closed && pen.cap == LineCap::Square {
                if i == 0 {
                    a0 = (a.0 - d.0 * hw, a.1 - d.1 * hw);
                }
                if i == nseg - 1 {
                    b0 = (b.0 + d.0 * hw, b.1 + d.1 * hw);
                }
            }
            out.push(orient(vec![
                (a0.0 + nx, a0.1 + ny),
                (b0.0 + nx, b0.1 + ny),
                (b0.0 - nx, b0.1 - ny),
                (a0.0 - nx, a0.1 - ny),
            ]));
            if out.len() >= max_polys {
                return out;
            }
        }
        // joins
        let joins = if closed { 0..n } else { 1..n - 1 };
        for i in joins {
            let d0 = dirs[(i + nseg - 1) % nseg];
            let d1 = dirs[i % nseg];
            if let Some(w) = join(pts[i], d0, d1, hw, pen) {
                out.push(orient(w));
            }
            if out.len() >= max_polys {
                return out;
            }
        }
        // round caps
        if !closed && pen.cap == LineCap::Round {
            out.push(orient(half_disc(
                pts[0],
                (-dirs[0].0, -dirs[0].1),
                hw,
                pen.scale,
            )));
            let l = dirs[nseg - 1];
            out.push(orient(half_disc(pts[n - 1], l, hw, pen.scale)));
        }
    }
    out
}

fn orient(mut p: Poly) -> Poly {
    let mut a = 0.0;
    for i in 0..p.len() {
        let (x0, y0) = p[i];
        let (x1, y1) = p[(i + 1) % p.len()];
        a += x0 * y1 - x1 * y0;
    }
    if a < 0.0 {
        p.reverse();
    }
    p
}

/// Points per full turn of a circle of `r` user units.
fn turn_steps(r: f64, scale: f64) -> f64 {
    let rd = (r * scale).max(0.01);
    // a chord error under about 0.1 device pixel
    let step = 2.0 * (1.0 - 0.05 / rd).clamp(-1.0, 1.0).acos();
    (std::f64::consts::TAU / step.max(0.05)).clamp(12.0, 128.0)
}

fn circle(x: f64, y: f64, r: f64, scale: f64) -> Poly {
    let n = turn_steps(r, scale) as usize;
    (0..n)
        .map(|i| {
            let a = i as f64 / n as f64 * std::f64::consts::TAU;
            (x + r * a.cos(), y + r * a.sin())
        })
        .collect()
}

/// The half disc at `p`, bulging along the unit vector `out`.
fn half_disc(p: (f64, f64), out: (f64, f64), r: f64, scale: f64) -> Poly {
    let n = (turn_steps(r, scale) / 2.0).ceil() as usize;
    let base = out.1.atan2(out.0) - std::f64::consts::FRAC_PI_2;
    (0..=n)
        .map(|i| {
            let a = base + i as f64 / n as f64 * std::f64::consts::PI;
            (p.0 + r * a.cos(), p.1 + r * a.sin())
        })
        .collect()
}

/// The wedge that fills the outside of the corner at `p`, where the path
/// turns from direction `d0` to `d1`.
fn join(p: (f64, f64), d0: (f64, f64), d1: (f64, f64), hw: f64, pen: &Pen) -> Option<Poly> {
    let cross = d0.0 * d1.1 - d0.1 * d1.0;
    let dot = d0.0 * d1.0 + d0.1 * d1.1;
    if cross.abs() < 1e-12 && dot > 0.0 {
        return None; // straight on
    }
    // the outer side is opposite the turn
    let side = if cross > 0.0 { -1.0 } else { 1.0 };
    let n0 = (-d0.1 * side, d0.0 * side);
    let n1 = (-d1.1 * side, d1.0 * side);
    let a = (p.0 + n0.0 * hw, p.1 + n0.1 * hw);
    let b = (p.0 + n1.0 * hw, p.1 + n1.1 * hw);
    match pen.join {
        LineJoin::Round => {
            let a0 = n0.1.atan2(n0.0);
            let mut da = n1.1.atan2(n1.0) - a0;
            while da > std::f64::consts::PI {
                da -= std::f64::consts::TAU;
            }
            while da < -std::f64::consts::PI {
                da += std::f64::consts::TAU;
            }
            let k = ((da.abs() / std::f64::consts::TAU * turn_steps(hw, pen.scale)).ceil()
                as usize)
                .max(1);
            let mut w = vec![p];
            for i in 0..=k {
                let t = a0 + da * i as f64 / k as f64;
                w.push((p.0 + hw * t.cos(), p.1 + hw * t.sin()));
            }
            Some(w)
        }
        LineJoin::Miter => {
            // miter length / width = 1 / sin(theta / 2), theta the angle
            // between the segments; cos(turn) = dot
            let cos_turn = dot.clamp(-1.0, 1.0);
            let sin_half = ((1.0 + cos_turn) / 2.0).max(0.0).sqrt();
            if sin_half > 1e-9 && 1.0 / sin_half <= pen.miter_limit {
                // the tip lies along n0 + n1 at hw / cos(half the turn)
                let (mx, my) = (n0.0 + n1.0, n0.1 + n1.1);
                let ml = mx.hypot(my);
                if ml > 1e-12 {
                    let k = hw / ((1.0 + dot) / 2.0).max(1e-12).sqrt() / ml;
                    let tip = (p.0 + mx * k, p.1 + my * k);
                    return Some(vec![p, a, tip, b]);
                }
            }
            Some(vec![p, a, b])
        }
        LineJoin::Bevel => Some(vec![p, a, b]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cs_gfx::raster::{coverage, FillRule};

    fn pen(width: f64) -> Pen {
        Pen {
            width,
            join: LineJoin::Miter,
            cap: LineCap::Butt,
            miter_limit: 4.0,
            scale: 1.0,
        }
    }

    fn sub(pts: &[(f64, f64)], closed: bool) -> Subpath {
        Subpath {
            pts: pts.to_vec(),
            closed,
        }
    }

    /// Pixels covered, by the nonzero rule, in units of whole pixels.
    fn area(polys: &[Poly]) -> f64 {
        let ps: Vec<Vec<(f32, f32)>> = polys
            .iter()
            .map(|p| p.iter().map(|&(x, y)| (x as f32, y as f32)).collect())
            .collect();
        let clip = cs_api::Rect::new(-500, -500, 1000, 1000);
        coverage(&ps, FillRule::NonZero, clip)
            .map(|m| m.cov.iter().map(|&c| c as f64).sum::<f64>() / 255.0)
            .unwrap_or(0.0)
    }

    #[test]
    fn a_line_is_a_rectangle() {
        let s = stroke(&[sub(&[(0.0, 5.0), (10.0, 5.0)], false)], &pen(4.0), 100);
        assert!((area(&s) - 40.0).abs() < 0.2, "{}", area(&s));
        let sq = Pen {
            cap: LineCap::Square,
            ..pen(4.0)
        };
        let s = stroke(&[sub(&[(0.0, 5.0), (10.0, 5.0)], false)], &sq, 100);
        assert!((area(&s) - 56.0).abs() < 0.3, "{}", area(&s));
        let rd = Pen {
            cap: LineCap::Round,
            ..pen(4.0)
        };
        let s = stroke(&[sub(&[(0.0, 5.0), (10.0, 5.0)], false)], &rd, 100);
        let want = 40.0 + std::f64::consts::PI * 4.0;
        assert!((area(&s) - want).abs() < 1.0, "{} vs {want}", area(&s));
    }

    #[test]
    fn a_closed_square_is_a_ring_with_mitred_corners() {
        let sq = [(10.0, 10.0), (30.0, 10.0), (30.0, 30.0), (10.0, 30.0)];
        let s = stroke(&[sub(&sq, true)], &pen(4.0), 100);
        // outer 24x24 minus inner 16x16
        assert!((area(&s) - (576.0 - 256.0)).abs() < 0.5, "{}", area(&s));
        // a bevel cuts each corner by a triangle of 2*2/2
        let bev = Pen {
            join: LineJoin::Bevel,
            ..pen(4.0)
        };
        let s = stroke(&[sub(&sq, true)], &bev, 100);
        assert!(
            (area(&s) - (576.0 - 256.0 - 4.0 * 2.0)).abs() < 0.5,
            "{}",
            area(&s)
        );
        // round: a quarter disc of radius 2 on each corner instead of a
        // 2x2 square
        let rnd = Pen {
            join: LineJoin::Round,
            ..pen(4.0)
        };
        let s = stroke(&[sub(&sq, true)], &rnd, 100);
        let want = 576.0 - 256.0 - 4.0 * (4.0 - std::f64::consts::PI);
        assert!((area(&s) - want).abs() < 1.0, "{} vs {want}", area(&s));
    }

    #[test]
    fn the_miter_limit_bevels_sharp_corners() {
        // a 30 degree corner: miter ratio 1/sin(15 deg) = 3.86
        let v = [(0.0, 0.0), (40.0, 10.7), (0.0, 21.4)];
        let with = |limit| {
            let p = Pen {
                miter_limit: limit,
                ..pen(4.0)
            };
            area(&stroke(&[sub(&v, false)], &p, 100))
        };
        assert!(with(10.0) > with(2.0) + 1.0, "{} {}", with(10.0), with(2.0));
    }

    #[test]
    fn a_zero_length_subpath_is_a_dot_with_round_or_square_caps() {
        let dot = sub(&[(5.0, 5.0), (5.0, 5.0)], false);
        assert_eq!(
            area(&stroke(std::slice::from_ref(&dot), &pen(4.0), 10)),
            0.0
        );
        let rd = Pen {
            cap: LineCap::Round,
            ..pen(4.0)
        };
        let a = area(&stroke(std::slice::from_ref(&dot), &rd, 10));
        assert!((a - std::f64::consts::PI * 4.0).abs() < 0.7, "{a}");
        let sq = Pen {
            cap: LineCap::Square,
            ..pen(4.0)
        };
        assert!((area(&stroke(&[dot], &sq, 10)) - 16.0).abs() < 0.1);
        // a lone point never draws
        let one = sub(&[(5.0, 5.0)], false);
        assert!(stroke(&[one], &rd, 10).is_empty());
    }

    #[test]
    fn hostile_widths_and_counts() {
        let line = sub(&[(0.0, 0.0), (10.0, 0.0)], false);
        for w in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(stroke(std::slice::from_ref(&line), &pen(w), 10).is_empty());
        }
        let long: Vec<(f64, f64)> = (0..1000).map(|i| (i as f64, (i % 2) as f64)).collect();
        let s = stroke(&[sub(&long, false)], &pen(1.0), 50);
        assert!(s.len() <= 51);
        for p in &s {
            assert!(p.iter().all(|q| q.0.is_finite() && q.1.is_finite()));
        }
        // a reversal on itself (a 180 degree turn) stays finite
        let back = sub(&[(0.0, 0.0), (10.0, 0.0), (0.0, 0.0)], false);
        for join in [LineJoin::Miter, LineJoin::Round, LineJoin::Bevel] {
            let p = Pen { join, ..pen(2.0) };
            for poly in stroke(std::slice::from_ref(&back), &p, 100) {
                assert!(poly.iter().all(|q| q.0.is_finite() && q.1.is_finite()));
            }
        }
    }

    #[test]
    fn all_polygons_wind_the_same_way() {
        let tri = [(0.0, 0.0), (20.0, 0.0), (10.0, 17.0)];
        let rd = Pen {
            cap: LineCap::Round,
            join: LineJoin::Round,
            ..pen(3.0)
        };
        for poly in stroke(&[sub(&tri, false), sub(&tri, true)], &rd, 1000) {
            let mut a = 0.0;
            for i in 0..poly.len() {
                let (x0, y0) = poly[i];
                let (x1, y1) = poly[(i + 1) % poly.len()];
                a += x0 * y1 - x1 * y0;
            }
            assert!(a >= 0.0, "{poly:?}");
        }
    }
}
