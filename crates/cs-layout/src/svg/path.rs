//! SVG path data: parsing `d` into absolute segments, and flattening
//! curves and arcs into polylines.
//!
//! The data comes from hostile pages. Parsing follows the SVG error rule
//! (render up to the first error), stops at [`MAX_SEGMENTS`], and never
//! produces a non-finite number. Flattening bounds the subdivision of every
//! curve and arc ([`MAX_CURVE_STEPS`], [`MAX_ARC_STEPS`]) and the points of
//! the whole path.

use std::f64::consts::PI;

/// Segments kept from one path's data.
pub const MAX_SEGMENTS: usize = 100_000;
/// Line segments one cubic or quadratic curve becomes, at most.
pub const MAX_CURVE_STEPS: usize = 100;
/// Line segments one elliptical arc becomes, at most.
pub const MAX_ARC_STEPS: usize = 256;

/// One absolute path segment. `S`, `T`, `H`, `V` and every relative form
/// are rewritten into these; a drawing command after `Z` starts with an
/// explicit `Move` to the subpath's start.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Seg {
    Move(f64, f64),
    Line(f64, f64),
    /// Two control points, then the end point.
    Cubic(f64, f64, f64, f64, f64, f64),
    /// One control point, then the end point.
    Quad(f64, f64, f64, f64),
    Arc {
        rx: f64,
        ry: f64,
        /// x-axis rotation, degrees.
        rot: f64,
        large: bool,
        sweep: bool,
        x: f64,
        y: f64,
    },
    Close,
}

/// A flattened subpath.
#[derive(Clone, Debug, PartialEq)]
pub struct Subpath {
    pub pts: Vec<(f64, f64)>,
    pub closed: bool,
}

struct Scan<'a> {
    b: &'a [u8],
    i: usize,
}

impl Scan<'_> {
    fn skip_sep(&mut self) {
        while self.i < self.b.len()
            && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r' | 0x0c | b',')
        {
            self.i += 1;
        }
    }

    fn at_end(&mut self) -> bool {
        self.skip_sep();
        self.i >= self.b.len()
    }

    /// A number: `[+-]digits[.digits][e[+-]digits]`, `.5` and `1.` too.
    fn number(&mut self) -> Option<f64> {
        self.skip_sep();
        let b = self.b;
        let start = self.i;
        let mut i = start;
        if i < b.len() && matches!(b[i], b'+' | b'-') {
            i += 1;
        }
        let digits = |i: &mut usize| {
            let s = *i;
            while *i < b.len() && b[*i].is_ascii_digit() {
                *i += 1;
            }
            *i - s
        };
        let mut n = digits(&mut i);
        if i < b.len() && b[i] == b'.' {
            i += 1;
            n += digits(&mut i);
        }
        if n == 0 {
            return None;
        }
        if i < b.len() && matches!(b[i], b'e' | b'E') {
            let mut j = i + 1;
            if j < b.len() && matches!(b[j], b'+' | b'-') {
                j += 1;
            }
            if j < b.len() && b[j].is_ascii_digit() {
                digits(&mut j);
                i = j;
            }
        }
        // ASCII by construction
        let v: f64 = std::str::from_utf8(&b[start..i]).ok()?.parse().ok()?;
        self.i = i;
        v.is_finite().then_some(v)
    }

    /// An arc flag: one `0` or `1`, which needs no separator after it.
    fn flag(&mut self) -> Option<bool> {
        self.skip_sep();
        match self.b.get(self.i) {
            Some(b'0') => {
                self.i += 1;
                Some(false)
            }
            Some(b'1') => {
                self.i += 1;
                Some(true)
            }
            _ => None,
        }
    }

    fn pair(&mut self) -> Option<(f64, f64)> {
        Some((self.number()?, self.number()?))
    }
}

/// The number at the start of `s` and the rest after it.
pub fn number_prefix(s: &str) -> Option<(f64, &str)> {
    let mut sc = Scan {
        b: s.as_bytes(),
        i: 0,
    };
    let v = sc.number()?;
    Some((v, &s[sc.i..]))
}

/// All the numbers of a list (`points`), separated by whitespace and
/// commas, up to the first error and at most `max` of them.
pub fn number_list(s: &str, max: usize) -> Vec<f64> {
    let mut sc = Scan {
        b: s.as_bytes(),
        i: 0,
    };
    let mut out = Vec::new();
    while out.len() < max {
        match sc.number() {
            Some(v) => out.push(v),
            None => break,
        }
    }
    out
}

/// Parse path data. Everything before the first error is kept; data that
/// doesn't start with a moveto gives nothing.
pub fn parse(d: &str) -> Vec<Seg> {
    let mut out: Vec<Seg> = Vec::new();
    let mut sc = Scan {
        b: d.as_bytes(),
        i: 0,
    };
    let (mut cx, mut cy) = (0.0f64, 0.0f64);
    let (mut sx, mut sy) = (0.0f64, 0.0f64);
    // the second control point of the last cubic / the control point of the
    // last quadratic, for S and T
    let mut last_c: Option<(f64, f64)> = None;
    let mut last_q: Option<(f64, f64)> = None;
    let mut cmd = 0u8;
    let mut first = true;
    let mut after_close = false;
    while !sc.at_end() {
        if out.len() >= MAX_SEGMENTS {
            break;
        }
        let c = sc.b[sc.i];
        if c.is_ascii_alphabetic() {
            cmd = c;
            sc.i += 1;
        } else if cmd == 0 || matches!(cmd, b'z' | b'Z') {
            break; // a number with no command, or after Z
        } else if cmd == b'M' {
            cmd = b'L';
        } else if cmd == b'm' {
            cmd = b'l';
        }
        if first && !matches!(cmd, b'M' | b'm') {
            break;
        }
        first = false;
        let rel = cmd.is_ascii_lowercase();
        let (ox, oy) = if rel { (cx, cy) } else { (0.0, 0.0) };
        // a drawing command after Z continues from the subpath's start
        let restart = |out: &mut Vec<Seg>, after_close: &mut bool, cx: f64, cy: f64| {
            if *after_close {
                out.push(Seg::Move(cx, cy));
                *after_close = false;
            }
        };
        let mut new_c = None;
        let mut new_q = None;
        let ok = match cmd.to_ascii_uppercase() {
            b'M' => sc.pair().map(|(x, y)| {
                let (x, y) = (ox + x, oy + y);
                out.push(Seg::Move(x, y));
                after_close = false;
                (cx, cy, sx, sy) = (x, y, x, y);
            }),
            b'L' => sc.pair().map(|(x, y)| {
                restart(&mut out, &mut after_close, cx, cy);
                (cx, cy) = (ox + x, oy + y);
                out.push(Seg::Line(cx, cy));
            }),
            b'H' => sc.number().map(|x| {
                restart(&mut out, &mut after_close, cx, cy);
                cx = if rel { cx + x } else { x };
                out.push(Seg::Line(cx, cy));
            }),
            b'V' => sc.number().map(|y| {
                restart(&mut out, &mut after_close, cx, cy);
                cy = if rel { cy + y } else { y };
                out.push(Seg::Line(cx, cy));
            }),
            b'C' => (|| {
                let (a, b) = sc.pair()?;
                let (c, d) = sc.pair()?;
                let (x, y) = sc.pair()?;
                Some((a, b, c, d, x, y))
            })()
            .map(|(a, b, c, d, x, y)| {
                restart(&mut out, &mut after_close, cx, cy);
                let s = Seg::Cubic(ox + a, oy + b, ox + c, oy + d, ox + x, oy + y);
                new_c = Some((ox + c, oy + d));
                (cx, cy) = (ox + x, oy + y);
                out.push(s);
            }),
            b'S' => (|| {
                let (c, d) = sc.pair()?;
                let (x, y) = sc.pair()?;
                Some((c, d, x, y))
            })()
            .map(|(c, d, x, y)| {
                restart(&mut out, &mut after_close, cx, cy);
                let (a, b) = match last_c {
                    Some((px, py)) => (2.0 * cx - px, 2.0 * cy - py),
                    None => (cx, cy),
                };
                out.push(Seg::Cubic(a, b, ox + c, oy + d, ox + x, oy + y));
                new_c = Some((ox + c, oy + d));
                (cx, cy) = (ox + x, oy + y);
            }),
            b'Q' => (|| {
                let (a, b) = sc.pair()?;
                let (x, y) = sc.pair()?;
                Some((a, b, x, y))
            })()
            .map(|(a, b, x, y)| {
                restart(&mut out, &mut after_close, cx, cy);
                out.push(Seg::Quad(ox + a, oy + b, ox + x, oy + y));
                new_q = Some((ox + a, oy + b));
                (cx, cy) = (ox + x, oy + y);
            }),
            b'T' => sc.pair().map(|(x, y)| {
                restart(&mut out, &mut after_close, cx, cy);
                let (a, b) = match last_q {
                    Some((px, py)) => (2.0 * cx - px, 2.0 * cy - py),
                    None => (cx, cy),
                };
                out.push(Seg::Quad(a, b, ox + x, oy + y));
                new_q = Some((a, b));
                (cx, cy) = (ox + x, oy + y);
            }),
            b'A' => (|| {
                let rx = sc.number()?;
                let ry = sc.number()?;
                let rot = sc.number()?;
                let large = sc.flag()?;
                let sweep = sc.flag()?;
                let (x, y) = sc.pair()?;
                Some((rx, ry, rot, large, sweep, x, y))
            })()
            .map(|(rx, ry, rot, large, sweep, x, y)| {
                restart(&mut out, &mut after_close, cx, cy);
                out.push(Seg::Arc {
                    rx,
                    ry,
                    rot,
                    large,
                    sweep,
                    x: ox + x,
                    y: oy + y,
                });
                (cx, cy) = (ox + x, oy + y);
            }),
            b'Z' => {
                out.push(Seg::Close);
                (cx, cy) = (sx, sy);
                after_close = true;
                Some(())
            }
            _ => None,
        };
        if ok.is_none() {
            break;
        }
        last_c = new_c;
        last_q = new_q;
    }
    out
}

/// The center parameterization of an arc (SVG 1.1 implementation notes
/// F.6.5): center, start angle, sweep angle, and the radii after the
/// out-of-range correction. `None` when the arc is a straight line or
/// nothing (a zero radius, equal end points).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArcCenter {
    pub cx: f64,
    pub cy: f64,
    pub rx: f64,
    pub ry: f64,
    pub phi: f64,
    pub theta: f64,
    pub delta: f64,
}

#[allow(clippy::too_many_arguments)]
pub fn arc_center(
    x1: f64,
    y1: f64,
    rx: f64,
    ry: f64,
    rot_deg: f64,
    large: bool,
    sweep: bool,
    x2: f64,
    y2: f64,
) -> Option<ArcCenter> {
    let (mut rx, mut ry) = (rx.abs(), ry.abs());
    if rx == 0.0 || ry == 0.0 || (x1 == x2 && y1 == y2) {
        return None;
    }
    let phi = rot_deg.to_radians();
    let (sp, cp) = phi.sin_cos();
    let (dx, dy) = ((x1 - x2) / 2.0, (y1 - y2) / 2.0);
    let x1p = cp * dx + sp * dy;
    let y1p = -sp * dx + cp * dy;
    let lambda = (x1p / rx).powi(2) + (y1p / ry).powi(2);
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }
    let (rx2, ry2) = (rx * rx, ry * ry);
    let num = rx2 * ry2 - rx2 * y1p * y1p - ry2 * x1p * x1p;
    let den = rx2 * y1p * y1p + ry2 * x1p * x1p;
    if den == 0.0 || !den.is_finite() {
        return None;
    }
    let mut k = (num / den).max(0.0).sqrt();
    if large == sweep {
        k = -k;
    }
    let cxp = k * rx * y1p / ry;
    let cyp = -k * ry * x1p / rx;
    let cx = cp * cxp - sp * cyp + (x1 + x2) / 2.0;
    let cy = sp * cxp + cp * cyp + (y1 + y2) / 2.0;
    let angle = |ux: f64, uy: f64, vx: f64, vy: f64| {
        let a = (ux * vy - uy * vx).atan2(ux * vx + uy * vy);
        if a.is_finite() {
            a
        } else {
            0.0
        }
    };
    let theta = angle(1.0, 0.0, (x1p - cxp) / rx, (y1p - cyp) / ry);
    let mut delta = angle(
        (x1p - cxp) / rx,
        (y1p - cyp) / ry,
        (-x1p - cxp) / rx,
        (-y1p - cyp) / ry,
    );
    if !sweep && delta > 0.0 {
        delta -= 2.0 * PI;
    } else if sweep && delta < 0.0 {
        delta += 2.0 * PI;
    }
    if ![cx, cy, rx, ry, theta, delta].iter().all(|v| v.is_finite()) {
        return None;
    }
    Some(ArcCenter {
        cx,
        cy,
        rx,
        ry,
        phi,
        theta,
        delta,
    })
}

impl ArcCenter {
    pub fn point(&self, t: f64) -> (f64, f64) {
        let a = self.theta + self.delta * t;
        let (sa, ca) = a.sin_cos();
        let (sp, cp) = self.phi.sin_cos();
        (
            self.cx + cp * self.rx * ca - sp * self.ry * sa,
            self.cy + sp * self.rx * ca + cp * self.ry * sa,
        )
    }
}

/// Flatten `segs` into subpaths. `scale` is how much a user unit grows on
/// screen (it sets how finely curves are cut); at most `max_points` points
/// are produced in all.
pub fn flatten(segs: &[Seg], scale: f64, max_points: usize) -> Vec<Subpath> {
    let scale = if scale.is_finite() && scale > 1e-6 {
        scale
    } else {
        1.0
    };
    let mut out: Vec<Subpath> = Vec::new();
    let mut total = 0usize;
    let mut cur = (0.0f64, 0.0f64);
    let mut open = false; // is out.last() the subpath being built
    macro_rules! push {
        ($p:expr) => {{
            let p: (f64, f64) = $p;
            if total < max_points && p.0.is_finite() && p.1.is_finite() {
                if !open {
                    out.push(Subpath {
                        pts: vec![cur],
                        closed: false,
                    });
                    total += 1;
                    open = true;
                }
                if let Some(s) = out.last_mut() {
                    s.pts.push(p);
                }
                total += 1;
            }
            cur = p;
        }};
    }
    for seg in segs {
        match *seg {
            Seg::Move(x, y) => {
                cur = (x, y);
                open = false;
            }
            Seg::Line(x, y) => push!((x, y)),
            Seg::Cubic(a, b, c, d, x, y) => {
                let (p0, p1, p2, p3) = (cur, (a, b), (c, d), (x, y));
                let len = dist(p0, p1) + dist(p1, p2) + dist(p2, p3);
                let n = steps(len * scale, MAX_CURVE_STEPS);
                for i in 1..=n {
                    let t = i as f64 / n as f64;
                    let u = 1.0 - t;
                    let (b0, b1, b2, b3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
                    let p = if i == n {
                        p3
                    } else {
                        (
                            b0 * p0.0 + b1 * p1.0 + b2 * p2.0 + b3 * p3.0,
                            b0 * p0.1 + b1 * p1.1 + b2 * p2.1 + b3 * p3.1,
                        )
                    };
                    push!(p);
                }
            }
            Seg::Quad(a, b, x, y) => {
                let (p0, p1, p2) = (cur, (a, b), (x, y));
                let len = dist(p0, p1) + dist(p1, p2);
                let n = steps(len * scale, MAX_CURVE_STEPS);
                for i in 1..=n {
                    let t = i as f64 / n as f64;
                    let u = 1.0 - t;
                    let p = if i == n {
                        p2
                    } else {
                        (
                            u * u * p0.0 + 2.0 * u * t * p1.0 + t * t * p2.0,
                            u * u * p0.1 + 2.0 * u * t * p1.1 + t * t * p2.1,
                        )
                    };
                    push!(p);
                }
            }
            Seg::Arc {
                rx,
                ry,
                rot,
                large,
                sweep,
                x,
                y,
            } => match arc_center(cur.0, cur.1, rx, ry, rot, large, sweep, x, y) {
                Some(a) => {
                    // a chord error under about 0.1px
                    let r = a.rx.max(a.ry) * scale;
                    let max_step = (0.8 / r.max(1e-9)).sqrt().clamp(0.02, PI / 4.0);
                    let n = ((a.delta.abs() / max_step).ceil() as usize).clamp(1, MAX_ARC_STEPS);
                    for i in 1..=n {
                        let p = if i == n {
                            (x, y)
                        } else {
                            a.point(i as f64 / n as f64)
                        };
                        push!(p);
                    }
                }
                // a zero radius is a line; equal end points draw nothing
                None if rx == 0.0 || ry == 0.0 => push!((x, y)),
                None => {}
            },
            Seg::Close => {
                if open {
                    if let Some(s) = out.last_mut() {
                        s.closed = true;
                        cur = s.pts[0];
                    }
                }
                open = false;
            }
        }
    }
    out
}

fn dist(a: (f64, f64), b: (f64, f64)) -> f64 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

/// Pieces for a curve whose control polygon is `len` device pixels long.
fn steps(len: f64, cap: usize) -> usize {
    if !len.is_finite() {
        return cap;
    }
    ((len.sqrt() * 1.5).ceil() as usize).clamp(2, cap)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(d: &str) -> Vec<Seg> {
        parse(d)
    }

    fn near(a: (f64, f64), b: (f64, f64)) -> bool {
        (a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6
    }

    #[test]
    fn every_command_in_both_cases() {
        use Seg::*;
        assert_eq!(p("M1 2L3 4"), [Move(1.0, 2.0), Line(3.0, 4.0)]);
        assert_eq!(p("m1 2l3 4"), [Move(1.0, 2.0), Line(4.0, 6.0)]);
        assert_eq!(
            p("M1 1H5V7"),
            [Move(1.0, 1.0), Line(5.0, 1.0), Line(5.0, 7.0)]
        );
        assert_eq!(
            p("m1 1h4v6h-2v-1"),
            [
                Move(1.0, 1.0),
                Line(5.0, 1.0),
                Line(5.0, 7.0),
                Line(3.0, 7.0),
                Line(3.0, 6.0)
            ]
        );
        assert_eq!(
            p("M0 0C1 2 3 4 5 6"),
            [Move(0.0, 0.0), Cubic(1.0, 2.0, 3.0, 4.0, 5.0, 6.0)]
        );
        assert_eq!(
            p("m1 1c1 2 3 4 5 6"),
            [Move(1.0, 1.0), Cubic(2.0, 3.0, 4.0, 5.0, 6.0, 7.0)]
        );
        assert_eq!(
            p("M0 0Q1 2 3 4"),
            [Move(0.0, 0.0), Quad(1.0, 2.0, 3.0, 4.0)]
        );
        assert_eq!(
            p("m1 1q1 2 3 4"),
            [Move(1.0, 1.0), Quad(2.0, 3.0, 4.0, 5.0)]
        );
        assert_eq!(p("M5 5Z"), [Move(5.0, 5.0), Close]);
        assert_eq!(p("M5 5z"), [Move(5.0, 5.0), Close]);
        assert_eq!(
            p("M0 0A5 6 30 1 0 10 0"),
            [
                Move(0.0, 0.0),
                Arc {
                    rx: 5.0,
                    ry: 6.0,
                    rot: 30.0,
                    large: true,
                    sweep: false,
                    x: 10.0,
                    y: 0.0
                }
            ]
        );
        assert_eq!(
            p("m1 1a5 6 30 0 1 10 0"),
            [
                Move(1.0, 1.0),
                Arc {
                    rx: 5.0,
                    ry: 6.0,
                    rot: 30.0,
                    large: false,
                    sweep: true,
                    x: 11.0,
                    y: 1.0
                }
            ]
        );
    }

    #[test]
    fn smooth_commands_reflect_the_last_control_point() {
        use Seg::*;
        // S after C: first control point is the reflection of (3,4) about (5,6)
        assert_eq!(
            p("M0 0C1 2 3 4 5 6S9 9 10 10"),
            [
                Move(0.0, 0.0),
                Cubic(1.0, 2.0, 3.0, 4.0, 5.0, 6.0),
                Cubic(7.0, 8.0, 9.0, 9.0, 10.0, 10.0)
            ]
        );
        // S not after a curve: the first control point is the current point
        assert_eq!(
            p("M1 1S2 2 3 3"),
            [Move(1.0, 1.0), Cubic(1.0, 1.0, 2.0, 2.0, 3.0, 3.0)]
        );
        assert_eq!(
            p("m1 1c1 0 2 0 3 0s1 1 2 2"),
            [
                Move(1.0, 1.0),
                Cubic(2.0, 1.0, 3.0, 1.0, 4.0, 1.0),
                Cubic(5.0, 1.0, 5.0, 2.0, 6.0, 3.0)
            ]
        );
        // T reflects the last quadratic's control point, also through T
        assert_eq!(
            p("M0 0Q2 2 4 0T8 0T12 0"),
            [
                Move(0.0, 0.0),
                Quad(2.0, 2.0, 4.0, 0.0),
                Quad(6.0, -2.0, 8.0, 0.0),
                Quad(10.0, 2.0, 12.0, 0.0)
            ]
        );
        // T after a line: control point = current point
        assert_eq!(
            p("M0 0L2 0T4 0"),
            [Move(0.0, 0.0), Line(2.0, 0.0), Quad(2.0, 0.0, 4.0, 0.0)]
        );
        // a cubic does not feed T, nor a quad S
        assert_eq!(
            p("M0 0C1 1 2 2 3 3T5 5"),
            [
                Move(0.0, 0.0),
                Cubic(1.0, 1.0, 2.0, 2.0, 3.0, 3.0),
                Quad(3.0, 3.0, 5.0, 5.0)
            ]
        );
    }

    #[test]
    fn implicit_repeats() {
        use Seg::*;
        // extra pairs after M are linetos; after m, relative linetos
        assert_eq!(
            p("M0 0 1 1 2 2"),
            [Move(0.0, 0.0), Line(1.0, 1.0), Line(2.0, 2.0)]
        );
        assert_eq!(
            p("m1 1 1 1 1 1"),
            [Move(1.0, 1.0), Line(2.0, 2.0), Line(3.0, 3.0)]
        );
        assert_eq!(
            p("M0 0L1 0 2 0 3 0"),
            [
                Move(0.0, 0.0),
                Line(1.0, 0.0),
                Line(2.0, 0.0),
                Line(3.0, 0.0)
            ]
        );
        assert_eq!(
            p("M0 0H1 2 3"),
            [
                Move(0.0, 0.0),
                Line(1.0, 0.0),
                Line(2.0, 0.0),
                Line(3.0, 0.0)
            ]
        );
        assert_eq!(
            p("M0 0c1 1 1 1 1 1 1 1 1 1 1 1"),
            [
                Move(0.0, 0.0),
                Cubic(1.0, 1.0, 1.0, 1.0, 1.0, 1.0),
                Cubic(2.0, 2.0, 2.0, 2.0, 2.0, 2.0)
            ]
        );
        // arcs repeat too, flags packed without separators
        assert_eq!(p("M0 0a1 1 0 0110 0 1 1 0 0120 0").len(), 3);
    }

    #[test]
    fn number_formats() {
        use Seg::*;
        assert_eq!(
            p("M1.5.5L-1-2"),
            [Move(1.5, 0.5), Line(-1.0, -2.0)],
            "1.5.5 is 1.5 and .5; -1-2 is -1 and -2"
        );
        assert_eq!(p("M1e2 2E1"), [Move(100.0, 20.0)]);
        assert_eq!(p("M1e-1,2e+1"), [Move(0.1, 20.0)]);
        assert_eq!(p("M+1 -.5"), [Move(1.0, -0.5)]);
        assert_eq!(p("M1. 2."), [Move(1.0, 2.0)]);
        assert_eq!(p("M .5.5"), [Move(0.5, 0.5)]);
        assert_eq!(
            p("  M\t1\n2 \r\n L 3\u{c}4 "),
            [Move(1.0, 2.0), Line(3.0, 4.0)]
        );
        assert_eq!(p("M10-20L1,2"), [Move(10.0, -20.0), Line(1.0, 2.0)]);
        // an exponent with no digits is not part of the number
        assert_eq!(p("M1e 2"), [], "e is not a command");
    }

    #[test]
    fn errors_keep_what_came_before() {
        use Seg::*;
        assert_eq!(p(""), []);
        assert_eq!(p("L1 1"), [], "must start with a moveto");
        assert_eq!(p("1 1"), []);
        assert_eq!(p("M1 1L2"), [Move(1.0, 1.0)], "missing coordinate");
        assert_eq!(p("M1 1L2 2 X 3 3"), [Move(1.0, 1.0), Line(2.0, 2.0)]);
        assert_eq!(p("M1 1Z 5 5"), [Move(1.0, 1.0), Close], "number after Z");
        assert_eq!(
            p("M0 0A1 1 0 2 0 5 5"),
            [Move(0.0, 0.0)],
            "flag must be 0 or 1"
        );
        assert_eq!(p("M0 0A1 1 0 1 1 5"), [Move(0.0, 0.0)]);
        assert_eq!(p("M1e999 0"), [], "overflow is an error");
        assert_eq!(p("Mnan 0"), []);
        assert_eq!(p("M0 0Linf 0"), [Move(0.0, 0.0)]);
    }

    #[test]
    fn a_command_after_close_starts_at_the_subpath_start() {
        use Seg::*;
        assert_eq!(
            p("M1 1L5 1L5 5ZL9 9"),
            [
                Move(1.0, 1.0),
                Line(5.0, 1.0),
                Line(5.0, 5.0),
                Close,
                Move(1.0, 1.0),
                Line(9.0, 9.0)
            ]
        );
        // relative moveto after Z is relative to the start point
        assert_eq!(
            p("M1 1L5 5zm1 1"),
            [Move(1.0, 1.0), Line(5.0, 5.0), Close, Move(2.0, 2.0)]
        );
    }

    #[test]
    fn the_segment_count_is_capped() {
        let d = format!("M0 0{}", "l1 1".repeat(MAX_SEGMENTS * 2));
        assert_eq!(parse(&d).len(), MAX_SEGMENTS);
        let d = "M0 0".to_string() + &" 1 1".repeat(MAX_SEGMENTS + 10);
        assert_eq!(parse(&d).len(), MAX_SEGMENTS);
    }

    #[test]
    fn flatten_lines_and_close() {
        let s = flatten(&p("M0 0L10 0L10 10zM20 20L30 30"), 1.0, 1000);
        assert_eq!(s.len(), 2);
        assert!(s[0].closed && !s[1].closed);
        assert_eq!(s[0].pts, [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0)]);
        assert_eq!(s[1].pts, [(20.0, 20.0), (30.0, 30.0)]);
        // a lone moveto draws nothing
        assert!(flatten(&p("M5 5"), 1.0, 10).is_empty());
        assert!(flatten(&p("M5 5M6 6"), 1.0, 10).is_empty());
    }

    #[test]
    fn flatten_curves_hits_the_end_and_stays_on_the_curve() {
        let s = flatten(&p("M0 0C0 10 10 10 10 0"), 1.0, 1000);
        let pts = &s[0].pts;
        assert!(pts.len() > 4 && pts.len() <= MAX_CURVE_STEPS + 1);
        assert_eq!(*pts.last().unwrap(), (10.0, 0.0));
        // the midpoint of this cubic is (5, 7.5)
        // the true midpoint (5, 7.5) is within the flattening error of the
        // polyline: the nearest point of some chord
        let near_chord = pts.windows(2).any(|w| {
            let (dx, dy) = (w[1].0 - w[0].0, w[1].1 - w[0].1);
            let t =
                (((5.0 - w[0].0) * dx + (7.5 - w[0].1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
            let (x, y) = (w[0].0 + t * dx, w[0].1 + t * dy);
            ((x - 5.0).powi(2) + (y - 7.5).powi(2)).sqrt() < 0.15
        });
        assert!(near_chord, "{pts:?}");
        let s = flatten(&p("M0 0Q5 10 10 0"), 1.0, 1000);
        assert_eq!(*s[0].pts.last().unwrap(), (10.0, 0.0));
        assert!(s[0].pts.iter().all(|q| q.1 >= -1e-9 && q.1 <= 5.0 + 1e-9));
        // huge curves are capped
        let s = flatten(&p("M0 0C0 1e9 1e9 1e9 1e9 0"), 1.0, 1_000_000);
        assert_eq!(s[0].pts.len(), MAX_CURVE_STEPS + 1);
    }

    #[test]
    fn total_points_are_capped() {
        let s = flatten(&p(&format!("M0 0{}", "l1 1".repeat(5000))), 1.0, 100);
        assert_eq!(s.iter().map(|s| s.pts.len()).sum::<usize>(), 100);
    }

    #[test]
    fn arc_center_of_a_semicircle() {
        let a = arc_center(-10.0, 0.0, 10.0, 10.0, 0.0, false, true, 10.0, 0.0).unwrap();
        assert!(near((a.cx, a.cy), (0.0, 0.0)), "{a:?}");
        assert!((a.delta.abs() - PI).abs() < 1e-9);
        // sweep=1 goes clockwise on screen (positive angle): over the top is -y
        assert!(near(a.point(0.5), (0.0, -10.0)), "{:?}", a.point(0.5));
        let b = arc_center(-10.0, 0.0, 10.0, 10.0, 0.0, false, false, 10.0, 0.0).unwrap();
        assert!(near(b.point(0.5), (0.0, 10.0)));
        assert!(near(a.point(0.0), (-10.0, 0.0)) && near(a.point(1.0), (10.0, 0.0)));
    }

    #[test]
    fn arc_center_large_flag_and_radius_correction() {
        // a quarter circle of radius 10 from (10,0) to (0,10): the small arc
        // is centred at the origin, the large one at (10,10)
        let small = arc_center(10.0, 0.0, 10.0, 10.0, 0.0, false, true, 0.0, 10.0).unwrap();
        assert!(near((small.cx, small.cy), (0.0, 0.0)));
        assert!((small.delta - PI / 2.0).abs() < 1e-9);
        let large = arc_center(10.0, 0.0, 10.0, 10.0, 0.0, true, true, 0.0, 10.0).unwrap();
        assert!(near((large.cx, large.cy), (10.0, 10.0)), "{large:?}");
        assert!((large.delta - 3.0 * PI / 2.0).abs() < 1e-9);
        // radii too small are scaled up so the arc is a half ellipse
        let r = arc_center(0.0, 0.0, 1.0, 1.0, 0.0, false, true, 10.0, 0.0).unwrap();
        assert!(near((r.cx, r.cy), (5.0, 0.0)) && (r.rx - 5.0).abs() < 1e-9);
        // every point of a rotated ellipse arc lies on the ellipse
        let e = arc_center(0.0, 0.0, 8.0, 3.0, 40.0, false, true, 6.0, 5.0).unwrap();
        let (sp, cp) = e.phi.sin_cos();
        for i in 0..=10 {
            let (x, y) = e.point(i as f64 / 10.0);
            let (dx, dy) = (x - e.cx, y - e.cy);
            let (u, v) = (cp * dx + sp * dy, -sp * dx + cp * dy);
            assert!(((u / e.rx).powi(2) + (v / e.ry).powi(2) - 1.0).abs() < 1e-9);
        }
        assert!(near(e.point(0.0), (0.0, 0.0)) && near(e.point(1.0), (6.0, 5.0)));
    }

    #[test]
    fn degenerate_arcs() {
        assert!(arc_center(0.0, 0.0, 0.0, 5.0, 0.0, false, false, 5.0, 5.0).is_none());
        assert!(arc_center(1.0, 1.0, 5.0, 5.0, 0.0, false, false, 1.0, 1.0).is_none());
        // overflowing arithmetic is no arc, not a panic
        let _ = arc_center(0.0, 0.0, 1e300, 1e300, 0.0, false, false, 1e300, 1e300);
        let _ = arc_center(-1e308, 0.0, 1e308, 1e-308, 90.0, true, true, 1e308, 0.0);
        // a zero radius is a straight line; equal points nothing
        let s = flatten(&p("M0 0A0 5 0 0 0 10 10"), 1.0, 100);
        assert_eq!(s[0].pts, [(0.0, 0.0), (10.0, 10.0)]);
        assert!(flatten(&p("M3 3A5 5 0 0 0 3 3"), 1.0, 100).is_empty());
        // a negative radius is its absolute value
        let a = flatten(&p("M-10 0A-10 -10 0 0 1 10 0"), 1.0, 100);
        assert!(a[0].pts.iter().any(|&q| near(q, (0.0, -10.0))));
    }

    #[test]
    fn arcs_are_subdivided_within_bounds() {
        let s = flatten(&p("M-10 0A10 10 0 0 1 10 0"), 1.0, 1000);
        let n = s[0].pts.len();
        assert!((6..=40).contains(&n), "{n}");
        assert_eq!(*s[0].pts.last().unwrap(), (10.0, 0.0));
        // the farthest point from the centre is the radius (within the
        // flattening error)
        for q in &s[0].pts {
            let r = (q.0 * q.0 + q.1 * q.1).sqrt();
            assert!((9.9..=10.0 + 1e-9).contains(&r), "{r}");
        }
        let s = flatten(&p("M0 0A1e9 1e9 0 1 1 1 1"), 1e6, 100_000);
        assert!(s[0].pts.len() <= MAX_ARC_STEPS + 1);
    }

    #[test]
    fn non_finite_results_are_dropped() {
        // 1e308 control points overflow the maths
        let s = flatten(&p("M0 0C1e308 1e308 -1e308 1e308 1e308 -1e308"), 1.0, 1000);
        for sp in &s {
            assert!(sp.pts.iter().all(|q| q.0.is_finite() && q.1.is_finite()));
        }
    }
}
