//! Borders with rounded corners that are not one solid colour, and rounded outlines: supersampled, one blend per pixel so no
//! seam shows where sides or bands meet.

use crate::trace::Key;
use crate::{best_dash_gap, blend, rrect_cov, rrect_inside, BorderStyle, Canvas, Color, RectF};

/// A rounded rectangle: the rectangle and its corner radii.
type Rr = (RectF, [f32; 4], [f32; 4]);

/// `o` moved inwards by `d` (top, right, bottom, left).
fn inset((r, rx, ry): Rr, d: [f32; 4]) -> Rr {
    let h = [d[3], d[1], d[1], d[3]];
    let v = [d[0], d[0], d[2], d[2]];
    (
        r.inset(d[0], d[1], d[2], d[3]),
        std::array::from_fn(|i| (rx[i] - h[i]).max(0.0)),
        std::array::from_fn(|i| (ry[i] - v[i]).max(0.0)),
    )
}

fn inside(o: &Rr, x: f32, y: f32) -> bool {
    rrect_inside(o.0, &o.1, &o.2, x, y)
}

/// The centre line of each side, from the middle of one corner's arc to
/// the middle of the next (top, right, bottom, left), clockwise.
fn centre_lines((r, rx, ry): Rr) -> [Vec<(f32, f32)>; 4] {
    const HALF: usize = 12;
    // corner i (tl, tr, br, bl) from angle 180 + 90 i degrees, a quarter turn
    let arc = |i: usize, from: usize| {
        let (cx, cy) = [
            (r.x + rx[0], r.y + ry[0]),
            (r.right() - rx[1], r.y + ry[1]),
            (r.right() - rx[2], r.bottom() - ry[2]),
            (r.x + rx[3], r.bottom() - ry[3]),
        ][i];
        (from..=from + HALF).map(move |k| {
            let a = (2 + i) as f32 * std::f32::consts::FRAC_PI_2
                + k as f32 / (2 * HALF) as f32 * std::f32::consts::FRAC_PI_2;
            (cx + rx[i] * a.cos(), cy + ry[i] * a.sin())
        })
    };
    std::array::from_fn(|s| arc(s, HALF).chain(arc((s + 1) % 4, 0)).collect())
}

fn length(line: &[(f32, f32)]) -> f32 {
    line.windows(2)
        .map(|p| (p[1].0 - p[0].0).hypot(p[1].1 - p[0].1))
        .sum()
}

/// The point of `line` nearest to (`x`, `y`): its distance along the line
/// and its distance from the point.
fn nearest(line: &[(f32, f32)], x: f32, y: f32) -> (f32, f32) {
    let (mut at, mut best) = (0.0, (0.0, f32::MAX));
    for p in line.windows(2) {
        let (dx, dy) = (p[1].0 - p[0].0, p[1].1 - p[0].1);
        let len2 = dx * dx + dy * dy;
        if len2 <= 0.0 {
            continue;
        }
        let t = (((x - p[0].0) * dx + (y - p[0].1) * dy) / len2).clamp(0.0, 1.0);
        let d = (x - p[0].0 - t * dx).hypot(y - p[0].1 - t * dy);
        if d < best.1 {
            best = (at + t * len2.sqrt(), d);
        }
        at += len2.sqrt();
    }
    best
}

/// How a dashed or dotted side is laid along its centre line.
struct Pattern {
    /// Where this side starts in the pattern.
    start: f32,
    dash: f32,
    period: f32,
}

impl Canvas<'_> {
    /// [`Canvas::draw_border`] inside the rounded rectangle `r` with
    /// elliptical corners `rx`/`ry` (which must fit it). Sides meet on the
    /// line from the outer to the inner corner, continued along the curve.
    pub fn draw_rounded_border(
        &mut self,
        r: RectF,
        rx: [f32; 4],
        ry: [f32; 4],
        widths: [f32; 4],
        colors: [Color; 4],
        styles: [BorderStyle; 4],
    ) {
        let key = |k: &mut Key| {
            k.n(21).rect(&r).f(&rx).f(&ry).f(&widths);
            for (c, s) in colors.iter().zip(&styles) {
                k.color(*c);
                match s {
                    BorderStyle::TwoTone(c) => k.n(1).color(*c),
                    BorderStyle::None => k.n(2),
                    BorderStyle::Solid => k.n(3),
                    BorderStyle::Dashed => k.n(4),
                    BorderStyle::Dotted => k.n(5),
                    BorderStyle::Double => k.n(6),
                };
            }
        };
        if r.is_empty() || self.note(r.round_out(), key) {
            return;
        }
        let outer = (r, rx, ry);
        let part = |k: f32| inset(outer, widths.map(|w| w * k));
        let (inner, third, half, two_thirds) =
            (part(1.0), part(1.0 / 3.0), part(0.5), part(2.0 / 3.0));
        let lines = centre_lines(half);
        let lens: [f32; 4] = std::array::from_fn(|i| length(&lines[i]));
        // four like sides are one closed loop; otherwise each side starts
        // and ends with a dash
        let closed = (1..4)
            .all(|i| styles[i] == styles[0] && colors[i] == colors[0] && widths[i] == widths[0]);
        let patterns: [Option<Pattern>; 4] = std::array::from_fn(|i| {
            let w = widths[i];
            let (dash, gap) = match (styles[i], w >= 3.0) {
                (BorderStyle::Dotted, _) => (w, w),
                (BorderStyle::Dashed, true) => (w * 2.0, w),
                (BorderStyle::Dashed, false) => (w * 3.0, w * 2.0),
                _ => return None,
            };
            Some(if closed {
                let total: f32 = lens.iter().sum();
                let n = (total / (dash + gap)).round().max(1.0);
                Pattern {
                    start: lens[..i].iter().sum(),
                    dash,
                    period: total / n,
                }
            } else {
                let gap = if lens[i] <= dash {
                    gap
                } else {
                    best_dash_gap(lens[i], dash, gap).1
                };
                Pattern {
                    start: 0.0,
                    dash,
                    period: dash + gap,
                }
            })
        });
        // the colour at a point of the plane, if the border covers it
        let shade = |x: f32, y: f32| -> Option<Color> {
            if !inside(&outer, x, y) || inside(&inner, x, y) {
                return None;
            }
            // the side whose edge is nearest, in units of its width
            let depth = [y - r.y, r.right() - x, r.bottom() - y, x - r.x];
            let i = (0..4)
                .filter(|&i| widths[i] > 0.0)
                .min_by(|&a, &b| (depth[a] / widths[a]).total_cmp(&(depth[b] / widths[b])))?;
            match styles[i] {
                BorderStyle::None => None,
                BorderStyle::Solid => Some(colors[i]),
                BorderStyle::Double => {
                    let gap =
                        widths[i] >= 3.0 && inside(&third, x, y) && !inside(&two_thirds, x, y);
                    (!gap).then_some(colors[i])
                }
                BorderStyle::TwoTone(c) => Some(if inside(&half, x, y) { c } else { colors[i] }),
                BorderStyle::Dashed | BorderStyle::Dotted => {
                    let p = patterns[i].as_ref()?;
                    let (s, d) = nearest(&lines[i], x, y);
                    let s = p.start + s;
                    let on = if styles[i] == BorderStyle::Dotted && widths[i] >= 3.0 {
                        // round dots, one centred on each dash
                        let c = if closed { 0.0 } else { p.dash / 2.0 };
                        let off = (s - c).rem_euclid(p.period);
                        off.min(p.period - off).hypot(d) <= widths[i] / 2.0
                    } else {
                        s.rem_euclid(p.period) < p.dash
                    };
                    on.then_some(colors[i])
                }
            }
        };
        let ir = r.round_out().intersect(&self.clip());
        let stride = self.frame.width as usize * 4;
        for y in ir.y..ir.bottom() {
            for x in ir.x..ir.right() {
                // nothing to sample in the hole or outside
                if rrect_cov(outer.0, &outer.1, &outer.2, x, y) == 0
                    || rrect_cov(inner.0, &inner.1, &inner.2, x, y) == 255
                {
                    continue;
                }
                let mut sum = [0u32; 4];
                for k in 0..16 {
                    let px = x as f32 + ((k % 4) as f32 + 0.5) / 4.0;
                    let py = y as f32 + ((k / 4) as f32 + 0.5) / 4.0;
                    if let Some(c) = shade(px, py) {
                        let a = c.a as u32;
                        sum[0] += c.r as u32 * a;
                        sum[1] += c.g as u32 * a;
                        sum[2] += c.b as u32 * a;
                        sum[3] += a;
                    }
                }
                if sum[3] == 0 {
                    continue;
                }
                let mean = |v: u32| ((v + sum[3] / 2) / sum[3]) as u8;
                let c = Color::rgba(
                    mean(sum[0]),
                    mean(sum[1]),
                    mean(sum[2]),
                    ((sum[3] + 8) / 16) as u8,
                );
                let i = y as usize * stride + x as usize * 4;
                blend(&mut self.frame.pixels[i..i + 4], c, 255);
            }
        }
    }
}
