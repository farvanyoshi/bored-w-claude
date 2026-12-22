//! Canvas paths: the current path and `Path2D`. Points are stored after
//! the transform in force when they were added (the identity for a
//! `Path2D`), so the path never has to be rebuilt when it changes.

use std::f64::consts::{FRAC_PI_4, TAU};

use cs_css::style::{LineCap, LineJoin};
use cs_gfx::raster::Poly;
use cs_layout::svg::path::{arc_center, flatten, parse, Seg, Subpath};
use cs_layout::svg::stroke;
use cs_layout::svg::transform::Tf;

/// Segments one path may have; the rest are ignored.
const MAX_SEGMENTS: usize = 1 << 20;
/// Points one path becomes when it is drawn.
const MAX_POINTS: usize = 1 << 20;
/// Points and polygons one stroke becomes, and the points of its dashes:
/// each costs more than one of a filled path.
const MAX_STROKE: usize = 1 << 19;
const MAX_DASHES: usize = 1 << 18;

#[derive(Clone, Debug, Default)]
pub struct Path {
    segs: Vec<Seg>,
    /// Where the current subpath started and where the pen is.
    start: (f64, f64),
    pen: Option<(f64, f64)>,
}

/// How a path is stroked (user units).
#[derive(Clone, Debug)]
pub struct Stroke {
    pub width: f64,
    pub cap: LineCap,
    pub join: LineJoin,
    pub miter: f64,
    pub dash: Vec<f64>,
    pub dash_offset: f64,
}

impl Path {
    pub fn clear(&mut self) {
        self.segs.clear();
        self.pen = None;
    }

    fn push(&mut self, s: Seg) {
        if self.segs.len() < MAX_SEGMENTS {
            cs_mem::check_push(&self.segs);
            self.segs.push(s);
        }
    }

    pub fn move_to(&mut self, t: &Tf, x: f64, y: f64) {
        let p = t.apply(x, y);
        // a move after a move replaces it
        if let Some(Seg::Move(a, b)) = self.segs.last_mut() {
            (*a, *b) = p;
        } else {
            self.push(Seg::Move(p.0, p.1));
        }
        self.start = p;
        self.pen = Some(p);
    }

    pub fn line_to(&mut self, t: &Tf, x: f64, y: f64) {
        if self.pen.is_none() {
            return self.move_to(t, x, y);
        }
        let p = t.apply(x, y);
        self.push(Seg::Line(p.0, p.1));
        self.pen = Some(p);
    }

    pub fn quad_to(&mut self, t: &Tf, [cx, cy, x, y]: [f64; 4]) {
        if self.pen.is_none() {
            self.move_to(t, cx, cy);
        }
        let (c, p) = (t.apply(cx, cy), t.apply(x, y));
        self.push(Seg::Quad(c.0, c.1, p.0, p.1));
        self.pen = Some(p);
    }

    pub fn cubic_to(&mut self, t: &Tf, [ax, ay, bx, by, x, y]: [f64; 6]) {
        if self.pen.is_none() {
            self.move_to(t, ax, ay);
        }
        let (a, b, p) = (t.apply(ax, ay), t.apply(bx, by), t.apply(x, y));
        self.push(Seg::Cubic(a.0, a.1, b.0, b.1, p.0, p.1));
        self.pen = Some(p);
    }

    pub fn close(&mut self) {
        if self.pen.is_some() && !matches!(self.segs.last(), Some(Seg::Close)) {
            self.push(Seg::Close);
            self.pen = Some(self.start);
        }
    }

    pub fn rect(&mut self, t: &Tf, x: f64, y: f64, w: f64, h: f64) {
        self.move_to(t, x, y);
        self.line_to(t, x + w, y);
        self.line_to(t, x + w, y + h);
        self.line_to(t, x, y + h);
        self.close();
        self.move_to(t, x, y);
    }

    /// `radii`: x and y for the top left, top right, bottom right and
    /// bottom left corners, not negative.
    pub fn round_rect(&mut self, t: &Tf, [x, y, w, h]: [f64; 4], radii: [(f64, f64); 4]) {
        // a negative size mirrors the rectangle, corners and all
        let [mut tl, mut tr, mut br, mut bl] = radii;
        let (sx, sy) = (w.signum(), h.signum());
        let (w, h) = (w.abs(), h.abs());
        // shrink radii that don't fit
        let k = [
            (tl.0 + tr.0, w),
            (bl.0 + br.0, w),
            (tl.1 + bl.1, h),
            (tr.1 + br.1, h),
        ]
        .iter()
        .filter(|(sum, _)| *sum > 0.0)
        .fold(1.0f64, |k, (sum, side)| k.min(side / sum));
        for r in [&mut tl, &mut tr, &mut br, &mut bl] {
            *r = (r.0 * k, r.1 * k);
        }
        let at = |px: f64, py: f64| (x + sx * px, y + sy * py);
        // the control points of a quarter ellipse
        const K: f64 = 1.0 - 0.552_284_749_830_793_4;
        let corner = |s: &mut Path, c: (f64, f64), from: (f64, f64), to: (f64, f64)| {
            let a = (c.0 + (from.0 - c.0) * K, c.1 + (from.1 - c.1) * K);
            let b = (c.0 + (to.0 - c.0) * K, c.1 + (to.1 - c.1) * K);
            let (f, a, b, to) = (
                at(from.0, from.1),
                at(a.0, a.1),
                at(b.0, b.1),
                at(to.0, to.1),
            );
            s.line_to(t, f.0, f.1);
            s.cubic_to(t, [a.0, a.1, b.0, b.1, to.0, to.1]);
        };
        let s = at(tl.0, 0.0);
        self.move_to(t, s.0, s.1);
        corner(self, (w, 0.0), (w - tr.0, 0.0), (w, tr.1));
        corner(self, (w, h), (w, h - br.1), (w - br.0, h));
        corner(self, (0.0, h), (bl.0, h), (0.0, h - bl.1));
        corner(self, (0.0, 0.0), (0.0, tl.1), (tl.0, 0.0));
        self.close();
        self.move_to(t, x, y);
    }

    /// `arc` and `ellipse`; the radii are not negative.
    #[allow(clippy::too_many_arguments)]
    pub fn ellipse(
        &mut self,
        t: &Tf,
        (cx, cy): (f64, f64),
        (rx, ry): (f64, f64),
        rotation: f64,
        from: f64,
        to: f64,
        ccw: bool,
    ) {
        let sweep = match ccw {
            false if to - from >= TAU => TAU,
            true if from - to >= TAU => -TAU,
            false => (to - from).rem_euclid(TAU),
            true => -(from - to).rem_euclid(TAU),
        };
        self.sweep(t, (cx, cy), (rx, ry), rotation, from, sweep);
    }

    /// An elliptical arc as cubic curves of at most an eighth of a turn.
    fn sweep(
        &mut self,
        t: &Tf,
        (cx, cy): (f64, f64),
        (rx, ry): (f64, f64),
        rotation: f64,
        from: f64,
        sweep: f64,
    ) {
        let (sr, cr) = rotation.sin_cos();
        let map = |x: f64, y: f64| {
            (
                cx + cr * x * rx - sr * y * ry,
                cy + sr * x * rx + cr * y * ry,
            )
        };
        let (s, c) = from.sin_cos();
        let p = map(c, s);
        self.line_to(t, p.0, p.1);
        let n = (sweep.abs() / FRAC_PI_4 - 1e-9).ceil().max(0.0) as usize;
        if n == 0 {
            return;
        }
        let d = sweep / n as f64;
        let k = 4.0 / 3.0 * (d / 4.0).tan();
        for i in 0..n {
            let (s0, c0) = (from + d * i as f64).sin_cos();
            let (s1, c1) = (from + d * (i + 1) as f64).sin_cos();
            let a = map(c0 - k * s0, s0 + k * c0);
            let b = map(c1 + k * s1, s1 - k * c1);
            let p = map(c1, s1);
            self.cubic_to(t, [a.0, a.1, b.0, b.1, p.0, p.1]);
        }
    }

    pub fn arc_to(&mut self, t: &Tf, [x1, y1, x2, y2]: [f64; 4], r: f64) {
        let Some(pen) = self.pen else {
            return self.move_to(t, x1, y1);
        };
        let Some((x0, y0)) = t.invert().map(|i| i.apply(pen.0, pen.1)) else {
            return;
        };
        // unit vectors from the corner to both ends
        let unit = |x: f64, y: f64| {
            let l = (x - x1).hypot(y - y1);
            ((x - x1) / l, (y - y1) / l, l)
        };
        let (a, b) = (unit(x0, y0), unit(x2, y2));
        let cross = a.0 * b.1 - a.1 * b.0;
        if a.2 == 0.0 || b.2 == 0.0 || r == 0.0 || cross.abs() < 1e-9 {
            return self.line_to(t, x1, y1);
        }
        let cos = a.0 * b.0 + a.1 * b.1;
        // from the corner to the tangent points
        let d = r * (1.0 + cos) / cross.abs();
        let (p, q) = ((x1 + a.0 * d, y1 + a.1 * d), (x1 + b.0 * d, y1 + b.1 * d));
        let side = -cross.signum();
        let c = (p.0 + a.1 * r * side, p.1 - a.0 * r * side);
        let from = (p.1 - c.1).atan2(p.0 - c.0);
        let to = (q.1 - c.1).atan2(q.0 - c.0);
        self.ellipse(t, c, (r, r), 0.0, from, to, cross > 0.0);
    }

    /// `Path2D(svg path data)`.
    pub fn from_svg(d: &str) -> Path {
        let mut out = Path::default();
        out.append(&parse(d), &Tf::ID);
        out
    }

    /// `addPath`.
    pub fn add(&mut self, other: &Path, t: &Tf) {
        self.append(&other.segs, t);
    }

    fn append(&mut self, segs: &[Seg], t: &Tf) {
        // the pen in the other path's own space, for its arcs
        let (mut cur, mut start) = ((0.0, 0.0), (0.0, 0.0));
        for s in segs {
            match *s {
                Seg::Move(x, y) => {
                    self.move_to(t, x, y);
                    (cur, start) = ((x, y), (x, y));
                }
                Seg::Line(x, y) => {
                    self.line_to(t, x, y);
                    cur = (x, y);
                }
                Seg::Quad(a, b, x, y) => {
                    self.quad_to(t, [a, b, x, y]);
                    cur = (x, y);
                }
                Seg::Cubic(a, b, c, d, x, y) => {
                    self.cubic_to(t, [a, b, c, d, x, y]);
                    cur = (x, y);
                }
                Seg::Arc {
                    rx,
                    ry,
                    rot,
                    large,
                    sweep,
                    x,
                    y,
                } => {
                    if let Some(a) = arc_center(cur.0, cur.1, rx, ry, rot, large, sweep, x, y) {
                        self.sweep(t, (a.cx, a.cy), (a.rx, a.ry), a.phi, a.theta, a.delta);
                    }
                    self.line_to(t, x, y);
                    cur = (x, y);
                }
                Seg::Close => {
                    self.close();
                    cur = start;
                }
            }
        }
    }

    /// Bytes this path takes.
    pub fn bytes(&self) -> usize {
        self.segs.capacity() * std::mem::size_of::<Seg>()
    }

    fn flat(&self, t: &Tf, max: usize) -> Vec<Subpath> {
        cs_mem::check_grow(self.segs.len().saturating_mul(64).min(max * 16));
        flatten(&self.segs, t.max_scale(), max)
    }

    /// The path filled, in device pixels, `t` applied.
    pub fn fill_polys(&self, t: &Tf) -> Vec<Poly> {
        self.flat(t, MAX_POINTS)
            .iter()
            .filter(|s| s.pts.len() > 2)
            .map(|s| to_poly(&s.pts, t))
            .collect()
    }

    /// The path's stroke, in device pixels. The path is in `path_tf`'s
    /// space; the pen is `pen_tf`'s circle. `None` of a singular transform.
    pub fn stroke_polys(&self, path_tf: &Tf, pen_tf: &Tf, s: &Stroke) -> Vec<Poly> {
        // the path as the pen sees it
        let Some(back) = pen_tf.invert() else {
            return Vec::new();
        };
        let into_user = back.then_after(*path_tf);
        let mut subs = self.flat(path_tf, MAX_STROKE);
        for sp in &mut subs {
            for p in &mut sp.pts {
                *p = into_user.apply(p.0, p.1);
            }
        }
        stroke_subpaths(&subs, pen_tf, s)
    }
}

/// Stroke subpaths given in user units; the polygons are in device pixels.
/// Subpaths without length leave no mark, whatever the caps (unlike SVG).
pub fn stroke_subpaths(subs: &[Subpath], t: &Tf, s: &Stroke) -> Vec<Poly> {
    let long = |s: &&Subpath| s.pts.iter().any(|p| *p != s.pts[0]);
    let subs: Vec<Subpath> = subs.iter().filter(long).cloned().collect();
    let dashed;
    let subs = if s.dash.iter().any(|&d| d > 0.0) {
        dashed = stroke::dash(&subs, &s.dash, s.dash_offset, MAX_DASHES);
        &dashed
    } else {
        &subs
    };
    let points: usize = subs.iter().map(|s| s.pts.len()).sum();
    cs_mem::check_grow(points.min(MAX_STROKE) * 256);
    let pen = stroke::Pen {
        width: s.width,
        join: s.join,
        cap: s.cap,
        miter_limit: s.miter,
        scale: t.max_scale(),
    };
    stroke::stroke(subs, &pen, MAX_STROKE)
        .iter()
        .map(|p| to_poly(p, t))
        .collect()
}

pub fn to_poly(pts: &[(f64, f64)], t: &Tf) -> Poly {
    pts.iter()
        .map(|&(x, y)| {
            let (x, y) = t.apply(x, y);
            (x as f32, y as f32)
        })
        .collect()
}

/// Is the point inside the polygons?
pub fn contains(polys: &[Poly], evenodd: bool, x: f64, y: f64) -> bool {
    let mut winding = 0i32;
    for p in polys {
        for (i, a) in p.iter().enumerate() {
            let b = p[(i + 1) % p.len()];
            let (ax, ay, bx, by) = (a.0 as f64, a.1 as f64, b.0 as f64, b.1 as f64);
            let cross = (bx - ax) * (y - ay) - (by - ay) * (x - ax);
            // a point on an edge is inside
            let on = cross == 0.0
                && x >= ax.min(bx)
                && x <= ax.max(bx)
                && y >= ay.min(by)
                && y <= ay.max(by);
            if on {
                return true;
            }
            if ay <= y && by > y && cross > 0.0 {
                winding += 1;
            } else if by <= y && ay > y && cross < 0.0 {
                winding -= 1;
            }
        }
    }
    if evenodd {
        winding % 2 != 0
    } else {
        winding != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(p: &[Poly]) -> [i32; 4] {
        let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for &(x, y) in p.iter().flatten() {
            b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
        }
        b.map(|v| (v * 10.0).round() as i32)
    }

    fn pen(width: f64) -> Stroke {
        Stroke {
            width,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter: 10.0,
            dash: Vec::new(),
            dash_offset: 0.0,
        }
    }

    #[test]
    fn arcs_go_the_way_the_standard_says() {
        let quarter = |from: f64, to: f64, ccw| {
            let mut p = Path::default();
            p.ellipse(&Tf::ID, (0.0, 0.0), (10.0, 10.0), 0.0, from, to, ccw);
            bounds(&p.fill_polys(&Tf::ID))
        };
        let q = TAU / 4.0;
        assert_eq!(quarter(0.0, q, false), [0, 0, 100, 100]);
        assert_eq!(quarter(0.0, q, true), [-100, -100, 100, 100]);
        assert_eq!(quarter(0.0, 3.0 * TAU, false), [-100, -100, 100, 100]);
        assert_eq!(quarter(0.0, -q, true), [0, -100, 100, 0]);
        assert_eq!(quarter(-q, 0.0, false), [0, -100, 100, 0]);
    }

    #[test]
    fn arc_to_rounds_a_corner() {
        for (x2, y2, end) in [(10.0, 10.0, [10.0, 5.0]), (10.0, -10.0, [10.0, -5.0])] {
            let mut p = Path::default();
            p.move_to(&Tf::ID, 0.0, 0.0);
            p.arc_to(&Tf::ID, [10.0, 0.0, x2, y2], 5.0);
            let e = p.pen.unwrap();
            assert!((e.0 - end[0]).abs() < 1e-9 && (e.1 - end[1]).abs() < 1e-9);
            assert!(p.segs.len() < 6, "the short way round: {:?}", p.segs);
        }
        // no corner: a line
        let mut p = Path::default();
        p.move_to(&Tf::ID, 0.0, 0.0);
        p.arc_to(&Tf::ID, [10.0, 0.0, 20.0, 0.0], 5.0);
        assert_eq!(p.pen, Some((10.0, 0.0)));
    }

    #[test]
    fn a_path_keeps_the_transform_it_was_built_with() {
        let mut p = Path::default();
        p.rect(&Tf::scale(2.0, 3.0), 1.0, 1.0, 10.0, 10.0);
        assert_eq!(bounds(&p.fill_polys(&Tf::ID)), [20, 30, 220, 330]);
        // the pen is the current transform's
        let s = p.stroke_polys(&Tf::ID, &Tf::scale(1.0, 4.0), &pen(2.0));
        assert_eq!(bounds(&s), [10, -10, 230, 370]);
        assert!(p
            .stroke_polys(&Tf::ID, &Tf::scale(0.0, 1.0), &pen(2.0))
            .is_empty());
    }

    #[test]
    fn round_rects_fit_their_radii() {
        let mut p = Path::default();
        let r = [(80.0, 80.0); 4];
        p.round_rect(&Tf::ID, [10.0, 10.0, 40.0, 20.0], r);
        let f = p.fill_polys(&Tf::ID);
        assert_eq!(bounds(&f), [100, 100, 500, 300]);
        assert!(!contains(&f, false, 11.0, 11.0) && contains(&f, false, 30.0, 11.0));
        // mirrored: the top left radius is at the bottom right
        let mut p = Path::default();
        let mut r = [(0.0, 0.0); 4];
        r[0] = (10.0, 10.0);
        p.round_rect(&Tf::ID, [50.0, 30.0, -40.0, -20.0], r);
        let f = p.fill_polys(&Tf::ID);
        assert!(contains(&f, false, 11.0, 11.0) && !contains(&f, false, 49.0, 29.0));
    }

    #[test]
    fn svg_data_and_hit_tests() {
        let p = Path::from_svg("M0 0 h10 v10 h-10 z M20 0 a5 5 0 0 1 10 0 z");
        let f = p.fill_polys(&Tf::translate(100.0, 0.0));
        assert_eq!(bounds(&f), [1000, -50, 1300, 100]);
        assert!(contains(&f, false, 105.0, 5.0) && !contains(&f, false, 115.0, 5.0));
        assert!(contains(&f, false, 125.0, -4.0) && !contains(&f, false, 125.0, 1.0));
        assert!(contains(&f, false, 100.0, 5.0), "on the edge");
        let mut q = Path::default();
        q.add(&p, &Tf::scale(2.0, 2.0));
        q.add(&p, &Tf::scale(1.0, 1.0));
        let f = q.fill_polys(&Tf::ID);
        assert!(contains(&f, false, 5.0, 5.0) && !contains(&f, true, 5.0, 5.0));
    }

    #[test]
    fn a_path_has_a_size_limit() {
        let mut p = Path::default();
        for i in 0..MAX_SEGMENTS + 10 {
            p.line_to(&Tf::ID, i as f64, 0.0);
        }
        assert_eq!(p.segs.len(), MAX_SEGMENTS);
    }
}
