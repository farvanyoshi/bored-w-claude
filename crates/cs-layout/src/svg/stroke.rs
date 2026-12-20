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

/// Cut `subs` into the dashes of `pattern` (user units, `stroke-dasharray`;
/// an odd-length list is repeated), starting `offset` into the pattern.
/// Each dash is an open subpath; a dash of length zero is a subpath of two
/// equal points (a dot for round and square caps). At most `max_points`
/// points are produced; a pattern that adds up to nothing leaves the
/// subpaths whole.
pub fn dash(subs: &[Subpath], pattern: &[f64], offset: f64, max_points: usize) -> Vec<Subpath> {
    let mut pat: Vec<f64> = pattern.to_vec();
    if pat.len() % 2 == 1 {
        pat.extend_from_slice(pattern);
    }
    let total: f64 = pat.iter().sum();
    if pat.is_empty()
        || !(total.is_finite() && total > 0.0)
        || pat.iter().any(|d| !(d.is_finite() && *d >= 0.0))
        || !offset.is_finite()
    {
        return subs.to_vec();
    }
    let n = pat.len();
    let mut out: Vec<Subpath> = Vec::new();
    let mut points = 0usize;
    for sp in subs {
        let mut pts = sp.pts.clone();
        if sp.closed && pts.len() > 1 {
            pts.push(pts[0]);
        }
        if pts.is_empty() {
            continue;
        }
        // where the pattern starts
        let mut o = offset.rem_euclid(total);
        let mut idx = 0;
        for _ in 0..2 * n {
            // (at an entry's start a zero-length dash still draws)
            if o < pat[idx] || o <= 0.0 {
                break;
            }
            o -= pat[idx];
            idx = (idx + 1) % n;
        }
        let mut rem = (pat[idx] - o).max(0.0);
        let mut cur: Option<Vec<(f64, f64)>> = (idx % 2 == 0).then(|| vec![pts[0]]);
        for w in pts.windows(2) {
            let (a, b) = (w[0], w[1]);
            let len = (b.0 - a.0).hypot(b.1 - a.1);
            if !len.is_finite() {
                break;
            }
            let mut t = 0.0;
            while len - t > rem {
                t += rem;
                let k = t / len;
                let p = (a.0 + (b.0 - a.0) * k, a.1 + (b.1 - a.1) * k);
                match cur.take() {
                    Some(mut c) => {
                        c.push(p);
                        points += c.len();
                        out.push(Subpath {
                            pts: c,
                            closed: false,
                        });
                    }
                    None => cur = Some(vec![p]),
                }
                points += 1;
                if points >= max_points {
                    return out;
                }
                idx = (idx + 1) % n;
                rem = pat[idx];
            }
            rem -= len - t;
            if let Some(c) = cur.as_mut() {
                c.push(b);
                points += 1;
            }
        }
        if let Some(c) = cur {
            if c.len() >= 2 {
                out.push(Subpath {
                    pts: c,
                    closed: false,
                });
            }
        }
        if points >= max_points {
            break;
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

    fn line(pts: &[(f64, f64)], closed: bool) -> Vec<Subpath> {
        vec![Subpath {
            pts: pts.to_vec(),
            closed,
        }]
    }

    fn dashes(subs: &[Subpath]) -> Vec<Vec<(f64, f64)>> {
        subs.iter().map(|s| s.pts.clone()).collect()
    }

    #[test]
    fn dashes_along_a_line() {
        // a 10 long line, "3 2": on 0-3, off 3-5, on 5-8, off 8-10
        let d = dash(
            &line(&[(0.0, 0.0), (10.0, 0.0)], false),
            &[3.0, 2.0],
            0.0,
            1000,
        );
        assert_eq!(
            dashes(&d),
            vec![vec![(0.0, 0.0), (3.0, 0.0)], vec![(5.0, 0.0), (8.0, 0.0)]]
        );
        // an odd list repeats: "4" is "4 4": on 0-4, off 4-8, on 8-10
        let d = dash(&line(&[(0.0, 0.0), (10.0, 0.0)], false), &[4.0], 0.0, 1000);
        assert_eq!(
            dashes(&d),
            vec![vec![(0.0, 0.0), (4.0, 0.0)], vec![(8.0, 0.0), (10.0, 0.0)]]
        );
        // offset 4 into "3 2": starts 1 into the gap, so on 1-4, off 4-6,
        // on 6-9, off 9-10
        let d = dash(
            &line(&[(0.0, 0.0), (10.0, 0.0)], false),
            &[3.0, 2.0],
            4.0,
            1000,
        );
        assert_eq!(
            dashes(&d),
            vec![vec![(1.0, 0.0), (4.0, 0.0)], vec![(6.0, 0.0), (9.0, 0.0)]]
        );
        // a negative offset is taken modulo the pattern (5): -1 is 4
        let e = dash(
            &line(&[(0.0, 0.0), (10.0, 0.0)], false),
            &[3.0, 2.0],
            -1.0,
            1000,
        );
        assert_eq!(dashes(&e), dashes(&d));
    }

    #[test]
    fn dashes_turn_corners_and_close() {
        // a 4x4 square (perimeter 16), "6 2": on 0-6 (around the first
        // corner), off 6-8, on 8-14, off 14-16
        let sq = line(&[(0.0, 0.0), (4.0, 0.0), (4.0, 4.0), (0.0, 4.0)], true);
        let d = dash(&sq, &[6.0, 2.0], 0.0, 1000);
        assert_eq!(
            dashes(&d),
            vec![
                vec![(0.0, 0.0), (4.0, 0.0), (4.0, 2.0)],
                vec![(4.0, 4.0), (0.0, 4.0), (0.0, 2.0)],
            ]
        );
        // a zero-length dash is a dot (two equal points); one that would
        // start exactly at the end is not drawn
        let d = dash(
            &line(&[(0.0, 0.0), (10.0, 0.0)], false),
            &[0.0, 5.0],
            0.0,
            1000,
        );
        assert_eq!(
            dashes(&d),
            vec![vec![(0.0, 0.0), (0.0, 0.0)], vec![(5.0, 0.0), (5.0, 0.0)]]
        );
    }

    #[test]
    fn dashes_are_bounded() {
        // all zeros, or nothing: the path stays whole
        let l = line(&[(0.0, 0.0), (10.0, 0.0)], false);
        assert_eq!(dash(&l, &[0.0, 0.0], 0.0, 1000), l);
        assert_eq!(dash(&l, &[1.0, f64::NAN], 0.0, 1000), l);
        // a huge line with tiny dashes stops at the point budget
        let l = line(&[(0.0, 0.0), (1.0e9, 0.0)], false);
        let d = dash(&l, &[0.001, 0.001], 0.0, 10_000);
        let n: usize = d.iter().map(|s| s.pts.len()).sum();
        assert!(n <= 10_002, "{n} points");
    }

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
