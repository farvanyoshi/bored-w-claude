//! A minimal SVG renderer's front half: an `<svg>` element's subtree
//! becomes a [`SvgScene`] (polygons to fill, each with a colour) and the
//! page-space bounding box of every element that has geometry.
//!
//! Supported: the viewport from `width`/`height` (the content box), `viewBox`
//! and `preserveAspectRatio`; `rect` (with `rx`/`ry`), `circle`, `ellipse`,
//! `line`, `polyline`, `polygon` and `path` (all commands); `g`, `a` and
//! nested `svg`; `transform` lists; `fill`, `stroke` and their opacities,
//! `fill-rule`, `stroke-width`, `-linejoin`, `-linecap`, `-miterlimit` and
//! `opacity` from attributes or CSS, inherited. Not supported (not drawn, no
//! box): text, `use`/`defs`/`symbol`, gradients and patterns, clipping,
//! masks, filters, markers, dashes.
//!
//! The boxes are what `getBoundingClientRect` reports in Chromium: the
//! bounds of the element's untransformed fill bounding box taken through
//! its transform to the page (no stroke), and for a group the union of its
//! children's.
//!
//! All numbers come from hostile pages: see [`path`] for the caps, and the
//! constants here for the element, depth and point limits.

pub mod path;
pub mod stroke;
pub mod transform;

use std::sync::Arc;

use cs_css::style::{Overflow, SvgPaint};
use cs_css::{Color, ComputedStyle, StyleMap};
use cs_dom::{Document, Namespace, NodeId};

use crate::fragment::Rect;
use path::{Seg, Subpath};
use stroke::{Pen, Poly};
use transform::{parse_transform, viewbox_transform, Tf};

/// Elements visited in one `<svg>`.
pub const MAX_ELEMENTS: usize = 20_000;
/// Nesting depth of groups.
pub const MAX_DEPTH: usize = 64;
/// Points kept for painting, in all, per `<svg>`.
pub const MAX_SCENE_POINTS: usize = 2_000_000;
/// Points one shape may flatten to.
pub const MAX_SHAPE_POINTS: usize = 500_000;
/// Coordinates are clamped to this before they reach the rasterizer.
pub const MAX_COORD: f64 = 1.0e6;

/// A polygon filled with one colour.
#[derive(Clone, Debug)]
pub struct SvgItem {
    /// CSS px from the top left of the svg's content box.
    pub polys: Vec<Vec<(f32, f32)>>,
    pub evenodd: bool,
    pub color: Color,
}

/// What to draw for one `<svg>`, in paint order.
#[derive(Clone, Debug, Default)]
pub struct SvgScene {
    /// The content box.
    pub width: f32,
    pub height: f32,
    /// Clip to the content box (`overflow` is not visible).
    pub clip: bool,
    pub items: Vec<SvgItem>,
}

/// The box of one element with geometry, relative to the content box.
#[derive(Clone, Debug)]
pub struct SvgBox {
    pub node: NodeId,
    pub style: Arc<ComputedStyle>,
    pub rect: Rect,
}

type Bounds = (f64, f64, f64, f64);

struct Builder<'a> {
    doc: &'a Document,
    styles: &'a StyleMap,
    items: Vec<SvgItem>,
    boxes: Vec<SvgBox>,
    points: usize,
    elements: usize,
}

/// Build the scene of the `<svg>` element `root`, whose content box is
/// `width` by `height` CSS px.
pub fn build(
    doc: &Document,
    styles: &StyleMap,
    root: NodeId,
    width: f32,
    height: f32,
) -> (SvgScene, Vec<SvgBox>) {
    let (w, h) = (width.max(0.0) as f64, height.max(0.0) as f64);
    let mut b = Builder {
        doc,
        styles,
        items: Vec::new(),
        boxes: Vec::new(),
        points: 0,
        elements: 0,
    };
    let clip = styles
        .get(root)
        .is_some_and(|s| s.overflow_x != Overflow::Visible || s.overflow_y != Overflow::Visible);
    if w > 0.0 && h > 0.0 {
        let vb = view_box(doc, root);
        let (ctm, vp) = match vb {
            Some(v) => (
                viewbox_transform(v, doc.attr(root, "preserveAspectRatio").unwrap_or(""), w, h),
                (v.2, v.3),
            ),
            None => (Tf::ID, (w, h)),
        };
        b.children(root, ctm, 1.0, vp, 0);
    }
    (
        SvgScene {
            width: width.max(0.0),
            height: height.max(0.0),
            clip,
            items: b.items,
        },
        b.boxes,
    )
}

/// `viewBox` as (min-x, min-y, width, height), if valid.
fn view_box(doc: &Document, el: NodeId) -> Option<Bounds> {
    let v = doc
        .attr(el, "viewBox")
        .or_else(|| doc.attr(el, "viewbox"))?;
    let n = path::number_list(v, 5);
    match n.as_slice() {
        &[x, y, w, h] if w > 0.0 && h > 0.0 => Some((x, y, w, h)),
        _ => None,
    }
}

fn union(a: Option<Bounds>, b: Bounds) -> Option<Bounds> {
    Some(match a {
        None => b,
        Some(a) => (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)),
    })
}

fn clamp_f32(v: f64) -> f32 {
    v.clamp(-MAX_COORD, MAX_COORD) as f32
}

impl Builder<'_> {
    /// Draw the children of `el`; the union of their bounds (in `el`'s
    /// space).
    fn children(
        &mut self,
        el: NodeId,
        ctm: Tf,
        opacity: f64,
        vp: (f64, f64),
        depth: usize,
    ) -> Option<Bounds> {
        let mut bounds = None;
        if depth >= MAX_DEPTH {
            return None;
        }
        for c in self.doc.element_children(el) {
            if self.elements >= MAX_ELEMENTS {
                break;
            }
            if let Some(b) = self.element(c, ctm, opacity, vp, depth + 1) {
                bounds = union(bounds, b);
            }
        }
        bounds
    }

    /// Draw one element; its bounds in the parent's space.
    fn element(
        &mut self,
        el: NodeId,
        parent: Tf,
        opacity: f64,
        vp: (f64, f64),
        depth: usize,
    ) -> Option<Bounds> {
        let e = self.doc.element(el)?;
        if e.ns != Namespace::Svg {
            return None;
        }
        let style = self.styles.get(el)?.clone();
        if style.display == cs_css::style::Display::None {
            return None;
        }
        self.elements += 1;
        let tag = e.name.as_str();
        let attr = |n: &str| e.attr(n);
        let font = style.font_size as f64;
        let len = |n: &str, r: f64| attr(n).and_then(|v| length(v, r, font));
        let own = attr("transform")
            .and_then(parse_transform)
            .unwrap_or(Tf::ID);
        let opacity = opacity * style.opacity as f64;

        // geometry of a shape, or the content space of a group
        let mut subs: Vec<Subpath> = Vec::new();
        let mut exact: Option<Bounds> = None;
        let mut extra = Tf::ID;
        let mut inner_vp = vp;
        let group = match tag {
            "g" | "a" => true,
            "svg" => {
                let (x, y) = (len("x", vp.0).unwrap_or(0.0), len("y", vp.1).unwrap_or(0.0));
                let w = len("width", vp.0).unwrap_or(vp.0);
                let h = len("height", vp.1).unwrap_or(vp.1);
                if !(w > 0.0 && h > 0.0) {
                    return None;
                }
                extra = Tf::translate(x, y);
                inner_vp = (w, h);
                if let Some(v) = view_box(self.doc, el) {
                    let par = attr("preserveAspectRatio").unwrap_or("");
                    extra = extra.then_after(viewbox_transform(v, par, w, h));
                    inner_vp = (v.2, v.3);
                }
                true
            }
            "rect" => {
                let (x, y) = (len("x", vp.0).unwrap_or(0.0), len("y", vp.1).unwrap_or(0.0));
                let w = len("width", vp.0).unwrap_or(0.0);
                let h = len("height", vp.1).unwrap_or(0.0);
                if !(w > 0.0 && h > 0.0) {
                    return None;
                }
                let rx = len("rx", vp.0).filter(|v| *v >= 0.0);
                let ry = len("ry", vp.1).filter(|v| *v >= 0.0);
                let (rx, ry) = match (rx, ry) {
                    (None, None) => (0.0, 0.0),
                    (Some(a), None) => (a, a),
                    (None, Some(b)) => (b, b),
                    (Some(a), Some(b)) => (a, b),
                };
                let (rx, ry) = (rx.min(w / 2.0), ry.min(h / 2.0));
                let segs = if rx > 0.0 && ry > 0.0 {
                    let arc = |x, y| Seg::Arc {
                        rx,
                        ry,
                        rot: 0.0,
                        large: false,
                        sweep: true,
                        x,
                        y,
                    };
                    vec![
                        Seg::Move(x + rx, y),
                        Seg::Line(x + w - rx, y),
                        arc(x + w, y + ry),
                        Seg::Line(x + w, y + h - ry),
                        arc(x + w - rx, y + h),
                        Seg::Line(x + rx, y + h),
                        arc(x, y + h - ry),
                        Seg::Line(x, y + ry),
                        arc(x + rx, y),
                        Seg::Close,
                    ]
                } else {
                    vec![
                        Seg::Move(x, y),
                        Seg::Line(x + w, y),
                        Seg::Line(x + w, y + h),
                        Seg::Line(x, y + h),
                        Seg::Close,
                    ]
                };
                subs = path::flatten(&segs, parent.max_scale(), MAX_SHAPE_POINTS);
                exact = Some((x, y, x + w, y + h));
                false
            }
            "circle" | "ellipse" => {
                let diag = ((vp.0 * vp.0 + vp.1 * vp.1) / 2.0).sqrt();
                let (cx, cy) = (
                    len("cx", vp.0).unwrap_or(0.0),
                    len("cy", vp.1).unwrap_or(0.0),
                );
                let (rx, ry) = if tag == "circle" {
                    let r = len("r", diag).unwrap_or(0.0);
                    (r, r)
                } else {
                    let rx = len("rx", vp.0).filter(|v| *v >= 0.0);
                    let ry = len("ry", vp.1).filter(|v| *v >= 0.0);
                    match (rx, ry) {
                        (Some(a), Some(b)) => (a, b),
                        (Some(a), None) => (a, a),
                        (None, Some(b)) => (b, b),
                        (None, None) => (0.0, 0.0),
                    }
                };
                if !(rx > 0.0 && ry > 0.0) {
                    return None;
                }
                let arc = |x, y| Seg::Arc {
                    rx,
                    ry,
                    rot: 0.0,
                    large: false,
                    sweep: true,
                    x,
                    y,
                };
                let segs = [
                    Seg::Move(cx + rx, cy),
                    arc(cx, cy + ry),
                    arc(cx - rx, cy),
                    arc(cx, cy - ry),
                    arc(cx + rx, cy),
                    Seg::Close,
                ];
                subs = path::flatten(&segs, parent.max_scale(), MAX_SHAPE_POINTS);
                exact = Some((cx - rx, cy - ry, cx + rx, cy + ry));
                false
            }
            "line" => {
                let p = |n: &str, r| len(n, r).unwrap_or(0.0);
                let segs = [
                    Seg::Move(p("x1", vp.0), p("y1", vp.1)),
                    Seg::Line(p("x2", vp.0), p("y2", vp.1)),
                ];
                subs = path::flatten(&segs, 1.0, 4);
                false
            }
            "polyline" | "polygon" => {
                let n = path::number_list(attr("points").unwrap_or(""), 2 * MAX_SHAPE_POINTS);
                let pts: Vec<(f64, f64)> = n.chunks_exact(2).map(|c| (c[0], c[1])).collect();
                if pts.len() >= 2 {
                    subs.push(Subpath {
                        pts,
                        closed: tag == "polygon",
                    });
                }
                false
            }
            "path" => {
                let segs = path::parse(attr("d").unwrap_or(""));
                subs = path::flatten(&segs, parent.max_scale(), MAX_SHAPE_POINTS);
                false
            }
            // text, use, defs, symbol, gradients, clipPath, mask, marker,
            // filter, image, foreignObject, title, ...: not drawn
            _ => return None,
        };

        let to_parent = own.then_after(extra);
        let ctm = parent.then_after(to_parent);
        if !ctm.is_finite() {
            return None;
        }
        let local = (if group {
            self.children(el, ctm, opacity, inner_vp, depth)
        } else {
            let mut b = exact;
            if b.is_none() {
                for s in &subs {
                    for &(x, y) in &s.pts {
                        b = union(b, (x, y, x, y));
                    }
                }
            }
            if b.is_some() {
                self.paint(&style, &subs, ctm, opacity);
            }
            b
        })?;
        // the page box, and the box in the parent's space
        let page = ctm.bounds_of(local);
        let up = to_parent.bounds_of(local);
        if ![page.0, page.1, page.2, page.3]
            .iter()
            .all(|v| v.is_finite())
        {
            return None;
        }
        let (x0, y0) = (clamp_f32(page.0), clamp_f32(page.1));
        let (x1, y1) = (clamp_f32(page.2), clamp_f32(page.3));
        self.boxes.push(SvgBox {
            node: el,
            style,
            rect: Rect::new(x0, y0, x1 - x0, y1 - y0),
        });
        Some(up)
    }

    /// Add the fill and stroke of a shape's subpaths.
    fn paint(&mut self, style: &ComputedStyle, subs: &[Subpath], ctm: Tf, opacity: f64) {
        if !style.visible || self.points >= MAX_SCENE_POINTS {
            return;
        }
        let colour = |p: SvgPaint, o: f32| -> Option<Color> {
            let mut c = match p {
                SvgPaint::None => return None,
                SvgPaint::Current => style.color,
                SvgPaint::Color(c) => c,
            };
            let a = (c.a as f64 * o as f64 * opacity).clamp(0.0, 255.0).round() as u8;
            c.a = a;
            (a > 0).then_some(c)
        };
        if let Some(color) = colour(style.fill, style.fill_opacity) {
            let polys: Vec<&[(f64, f64)]> = subs
                .iter()
                .filter(|s| s.pts.len() >= 3)
                .map(|s| s.pts.as_slice())
                .collect();
            self.push(&polys, ctm, style.fill_evenodd, color);
        }
        if style.stroke_width > 0.0 {
            if let Some(color) = colour(style.stroke, style.stroke_opacity) {
                let pen = Pen {
                    width: style.stroke_width as f64,
                    join: style.stroke_linejoin,
                    cap: style.stroke_linecap,
                    miter_limit: style.stroke_miterlimit as f64,
                    scale: ctm.max_scale(),
                };
                let polys: Vec<Poly> =
                    stroke::stroke(subs, &pen, MAX_SCENE_POINTS.saturating_sub(self.points) / 4);
                let refs: Vec<&[(f64, f64)]> = polys.iter().map(|p| p.as_slice()).collect();
                self.push(&refs, ctm, false, color);
            }
        }
    }

    fn push(&mut self, polys: &[&[(f64, f64)]], ctm: Tf, evenodd: bool, color: Color) {
        let n: usize = polys.iter().map(|p| p.len()).sum();
        if n == 0 || self.points + n > MAX_SCENE_POINTS {
            return;
        }
        cs_mem::check_grow(n.saturating_mul(std::mem::size_of::<(f32, f32)>()));
        self.points += n;
        // a transform can overflow (a scale of 1e308): a polygon with a
        // point that is not a number is dropped
        let polys: Vec<Vec<(f32, f32)>> = polys
            .iter()
            .filter_map(|p| {
                p.iter()
                    .map(|&(x, y)| {
                        let (x, y) = ctm.apply(x, y);
                        (x.is_finite() && y.is_finite()).then(|| (clamp_f32(x), clamp_f32(y)))
                    })
                    .collect()
            })
            .collect();
        if polys.is_empty() {
            return;
        }
        self.items.push(SvgItem {
            polys,
            evenodd,
            color,
        });
    }
}

/// A length: a number with an optional unit; a percentage is of `pct`.
fn length(s: &str, pct: f64, font: f64) -> Option<f64> {
    let (v, rest) = path::number_prefix(s.trim())?;
    let k = match rest.trim().to_ascii_lowercase().as_str() {
        "" | "px" => 1.0,
        "pt" => 4.0 / 3.0,
        "pc" => 16.0,
        "mm" => 96.0 / 25.4,
        "cm" => 96.0 / 2.54,
        "q" => 96.0 / 101.6,
        "in" => 96.0,
        "em" => font,
        "ex" => font / 2.0,
        "rem" => 16.0,
        "%" => pct / 100.0,
        _ => return None,
    };
    let r = v * k;
    r.is_finite().then_some(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths() {
        assert_eq!(length("10", 0.0, 16.0), Some(10.0));
        assert_eq!(length(" 10px ", 0.0, 16.0), Some(10.0));
        assert_eq!(length("50%", 200.0, 16.0), Some(100.0));
        assert_eq!(length("2em", 0.0, 10.0), Some(20.0));
        assert_eq!(length("1in", 0.0, 10.0), Some(96.0));
        assert_eq!(length("12pt", 0.0, 10.0), Some(16.0));
        assert_eq!(length("1e1", 0.0, 10.0), Some(10.0));
        assert_eq!(length("-.5", 0.0, 10.0), Some(-0.5));
        assert_eq!(length("10furlongs", 0.0, 10.0), None);
        assert_eq!(length("", 0.0, 10.0), None);
        assert_eq!(length("auto", 0.0, 10.0), None);
        assert_eq!(length("1e999", 0.0, 10.0), None);
    }
}
