//! Paint servers: `linearGradient` and `radialGradient` resolved for one
//! element into stops, a spread method and the map from gradient space to
//! the content box.
//!
//! Attributes and stops come through `href` templates (at most
//! [`MAX_HREF_CHAIN`] deep, cycles stop the chain). Stop offsets are
//! clamped to 0..1 and made non-decreasing; the stop colour carries
//! `stop-opacity` and the paint's own opacity. A gradient with no stops
//! paints nothing, one with a single stop (or a zero-length vector, or a
//! zero radius) paints its last stop's colour, and one in
//! `objectBoundingBox` units on an element with an empty box paints
//! nothing.

use cs_css::values::CColor;
use cs_css::{Color, StyleMap};
use cs_dom::{Document, Namespace, NodeId};

use super::transform::{parse_transform, Tf};
use super::{attr_ci, length};

/// `href` templates followed, at most.
pub const MAX_HREF_CHAIN: usize = 16;
/// Stops kept, at most.
pub const MAX_STOPS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spread {
    Pad,
    Reflect,
    Repeat,
}

/// The geometry of a gradient, in gradient space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GradShape {
    /// The gradient vector: offset 0 at (x1, y1), 1 at (x2, y2).
    Linear { x1: f64, y1: f64, x2: f64, y2: f64 },
    /// Offset 0 at the focal point, 1 on the circle (SVG 1.1; a focal
    /// point outside the circle is moved onto it).
    Radial {
        cx: f64,
        cy: f64,
        r: f64,
        fx: f64,
        fy: f64,
    },
}

/// A gradient ready to paint.
#[derive(Clone, Debug, PartialEq)]
pub struct SvgGradient {
    pub shape: GradShape,
    /// Offsets in 0..=1, non-decreasing; colours with every opacity applied.
    pub stops: Vec<(f32, Color)>,
    pub spread: Spread,
    /// Gradient space to the content box (CSS px).
    pub tf: Tf,
}

pub(crate) enum Resolved {
    Gradient(SvgGradient),
    Solid(Color),
    Nothing,
}

/// The templates of `el`: `el` first, then what its `href`s name.
fn chain(doc: &Document, el: NodeId, by_id: &dyn Fn(&str) -> Option<NodeId>) -> Vec<NodeId> {
    let mut out = vec![el];
    let mut cur = el;
    while out.len() < MAX_HREF_CHAIN {
        let Some(next) = doc.element(cur).and_then(super::href).and_then(by_id) else {
            break;
        };
        if out.contains(&next) || !is_gradient(doc, next) {
            break;
        }
        out.push(next);
        cur = next;
    }
    out
}

fn is_gradient(doc: &Document, el: NodeId) -> bool {
    doc.element(el).is_some_and(|e| {
        e.ns == Namespace::Svg
            && (e.name.eq_ignore_ascii_case("linearGradient")
                || e.name.eq_ignore_ascii_case("radialGradient"))
    })
}

/// A gradient coordinate: in bounding-box units a number or a percentage
/// (a fraction of the box); in user space a length (a percentage of `pct`).
fn coord(v: &str, bbox_units: bool, pct: f64, font: f64) -> Option<f64> {
    if bbox_units {
        let v = v.trim();
        match v.strip_suffix('%') {
            Some(p) => super::path::number_prefix(p.trim())
                .filter(|(_, rest)| rest.trim().is_empty())
                .map(|(n, _)| n / 100.0),
            None => length(v, 1.0, font),
        }
    } else {
        length(v, pct, font)
    }
}

/// A stop offset: a number or a percentage, clamped to 0..1.
fn offset(v: &str) -> f64 {
    let v = v.trim();
    let n = match v.strip_suffix('%') {
        Some(p) => super::path::number_prefix(p.trim()).map(|(n, _)| n / 100.0),
        None => super::path::number_prefix(v).map(|(n, _)| n),
    };
    n.filter(|n| n.is_finite()).unwrap_or(0.0).clamp(0.0, 1.0)
}

/// Resolve the paint server `el` for an element with the user-space fill
/// bounding box `bbox`, drawn with `ctm`, with the paint opacity `alpha`
/// (fill or stroke opacity times `opacity`). `None` when `el` is not a
/// gradient (the paint's fallback applies).
#[allow(clippy::too_many_arguments)]
pub(crate) fn gradient(
    doc: &Document,
    styles: &StyleMap,
    el: NodeId,
    bbox: Option<(f64, f64, f64, f64)>,
    ctm: Tf,
    alpha: f64,
    vp: (f64, f64),
    by_id: &dyn Fn(&str) -> Option<NodeId>,
) -> Option<Resolved> {
    if !is_gradient(doc, el) {
        return None;
    }
    let linear = doc
        .element(el)
        .is_some_and(|e| e.name.eq_ignore_ascii_case("linearGradient"));
    let ch = chain(doc, el, by_id);
    let get = |name: &str| ch.iter().find_map(|&n| attr_ci(doc, n, name));
    // stops: those of the first template that has any
    let font = styles
        .get_svg(el)
        .map(|s| s.font_size as f64)
        .unwrap_or(16.0);
    let mut stops: Vec<(f32, Color)> = Vec::new();
    for &g in &ch {
        let kids: Vec<NodeId> = doc
            .element_children(g)
            .filter(|&k| {
                doc.element(k)
                    .is_some_and(|e| e.ns == Namespace::Svg && e.name == "stop")
            })
            .collect();
        if kids.is_empty() {
            continue;
        }
        let mut last = 0.0f64;
        for k in kids.into_iter().take(MAX_STOPS) {
            let o = offset(doc.attr(k, "offset").unwrap_or("0")).max(last);
            last = o;
            let (c, so) = match styles.get_svg(k) {
                Some(s) => (
                    match s.stop_color {
                        CColor::Rgba(c) => c,
                        CColor::Current => s.color,
                    },
                    s.stop_opacity as f64,
                ),
                None => (Color::BLACK, 1.0),
            };
            let a = (c.a as f64 * so * alpha).clamp(0.0, 255.0).round() as u8;
            stops.push((o as f32, Color { a, ..c }));
        }
        break;
    }
    let Some(&(_, last_colour)) = stops.last() else {
        return Some(Resolved::Nothing);
    };
    if stops.len() == 1 {
        return Some(Resolved::Solid(last_colour));
    }
    let bbox_units = get("gradientUnits") != Some("userSpaceOnUse");
    let mut tf = ctm;
    if bbox_units {
        let Some((x0, y0, x1, y1)) = bbox else {
            return Some(Resolved::Nothing);
        };
        if !(x1 > x0 && y1 > y0) {
            return Some(Resolved::Nothing);
        }
        tf = tf.then_after(Tf {
            a: x1 - x0,
            b: 0.0,
            c: 0.0,
            d: y1 - y0,
            e: x0,
            f: y0,
        });
    }
    if let Some(t) = get("gradientTransform").and_then(parse_transform) {
        tf = tf.then_after(t);
    }
    if !tf.is_finite() || tf.invert().is_none() {
        return Some(Resolved::Nothing);
    }
    let diag = ((vp.0 * vp.0 + vp.1 * vp.1) / 2.0).sqrt();
    let c = |name: &str, pct: f64, default: f64| {
        get(name)
            .and_then(|v| coord(v, bbox_units, pct, font))
            .unwrap_or(default)
    };
    let (w, h) = if bbox_units { (1.0, 1.0) } else { vp };
    let half = |p: f64| if bbox_units { 0.5 } else { p * 0.5 };
    let shape = if linear {
        let (x1, y1) = (c("x1", w, 0.0), c("y1", h, 0.0));
        let (x2, y2) = (
            c("x2", w, if bbox_units { 1.0 } else { w }),
            c("y2", h, 0.0),
        );
        if x1 == x2 && y1 == y2 {
            return Some(Resolved::Solid(last_colour));
        }
        GradShape::Linear { x1, y1, x2, y2 }
    } else {
        let d = if bbox_units { 1.0 } else { diag };
        let (cx, cy, r) = (c("cx", w, half(w)), c("cy", h, half(h)), c("r", d, half(d)));
        if r.is_nan() || r <= 0.0 {
            return Some(Resolved::Solid(last_colour));
        }
        let (mut fx, mut fy) = (c("fx", w, cx), c("fy", h, cy));
        // a focal point on or outside the circle moves just inside it
        let (dx, dy) = (fx - cx, fy - cy);
        let dist = dx.hypot(dy);
        if dist > r * 0.999 {
            let k = r * 0.999 / dist;
            fx = cx + dx * k;
            fy = cy + dy * k;
        }
        GradShape::Radial { cx, cy, r, fx, fy }
    };
    let spread = match get("spreadMethod") {
        Some("reflect") => Spread::Reflect,
        Some("repeat") => Spread::Repeat,
        _ => Spread::Pad,
    };
    Some(Resolved::Gradient(SvgGradient {
        shape,
        stops,
        spread,
        tf,
    }))
}

/// The gradient offset at the point `(x, y)` of gradient space (before the
/// spread method).
pub fn offset_at(shape: &GradShape, x: f64, y: f64) -> f64 {
    match *shape {
        GradShape::Linear { x1, y1, x2, y2 } => {
            let (dx, dy) = (x2 - x1, y2 - y1);
            ((x - x1) * dx + (y - y1) * dy) / (dx * dx + dy * dy)
        }
        GradShape::Radial { cx, cy, r, fx, fy } => {
            // the ray from the focal point through (x, y) meets the circle
            // at f + s d; the offset is 1 / s
            let (dx, dy) = (x - fx, y - fy);
            if dx == 0.0 && dy == 0.0 {
                return 0.0;
            }
            let (ox, oy) = (fx - cx, fy - cy);
            let a = dx * dx + dy * dy;
            let b = 2.0 * (ox * dx + oy * dy);
            let c = ox * ox + oy * oy - r * r;
            let disc = b * b - 4.0 * a * c;
            if disc < 0.0 {
                return 1.0;
            }
            let s = (-b + disc.sqrt()) / (2.0 * a);
            if s > 0.0 {
                1.0 / s
            } else {
                1.0
            }
        }
    }
}

/// `t` after the spread method: in 0..=1.
pub fn spread(t: f64, s: Spread) -> f64 {
    if !t.is_finite() {
        return 0.0;
    }
    match s {
        Spread::Pad => t.clamp(0.0, 1.0),
        Spread::Repeat => t.rem_euclid(1.0),
        Spread::Reflect => {
            let m = t.rem_euclid(2.0);
            if m > 1.0 {
                2.0 - m
            } else {
                m
            }
        }
    }
}
