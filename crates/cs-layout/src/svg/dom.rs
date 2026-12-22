//! Geometry for the SVG DOM (cs-native's `getBBox`, `getCTM`,
//! `getScreenCTM`, `getTotalLength`, `getPointAtLength`). Work package 4.
//!
//! Everything is computed from the document and its styles, without a
//! layout: user space is the element's own (before its `transform`).

use cs_css::StyleMap;
use cs_dom::{Document, Namespace, NodeId};
use cs_font::FontDb;

use super::path::Subpath;
use super::transform::{parse_transform, viewbox_transform, Tf};
use super::{attr_ci, length, view_box, Builder, MAX_DEPTH, MAX_ELEMENTS, MAX_SCENE_POINTS};

use super::model::Bounds;

/// Flattening scale for measuring: fine enough that curves are within
/// about 0.01 of their length.
const SCALE: f64 = 32.0;
/// The size of an `<svg>` with no usable `width`, `height` or `viewBox`.
const DEFAULT_SIZE: (f64, f64) = (300.0, 150.0);

fn is_svg(doc: &Document, el: NodeId) -> bool {
    doc.element(el).is_some_and(|e| e.ns == Namespace::Svg)
}

/// Elements that are never drawn where they stand.
fn is_resource(tag: &str) -> bool {
    matches!(
        tag.to_ascii_lowercase().as_str(),
        "defs"
            | "clippath"
            | "lineargradient"
            | "radialgradient"
            | "mask"
            | "marker"
            | "pattern"
            | "filter"
            | "style"
            | "script"
            | "title"
            | "desc"
            | "metadata"
            | "symbol"
    )
}

/// The size of the `<svg>` `svg` in its parent's units: `width`/`height`
/// (percentages of `outer`), else the viewBox's, else the outer size.
fn svg_size(doc: &Document, svg: NodeId, outer: Option<(f64, f64)>) -> (f64, f64) {
    let font = 16.0;
    let o = outer.unwrap_or(DEFAULT_SIZE);
    let vb = view_box(doc, svg);
    let dim = |n: &str, pct: f64, vbv: Option<f64>| {
        doc.attr(svg, n)
            .and_then(|v| length(v, pct, font))
            .filter(|v| *v > 0.0)
            .or(vbv.filter(|_| outer.is_none()))
            .unwrap_or(pct)
    };
    (
        dim("width", o.0, vb.map(|v| v.2)),
        dim("height", o.1, vb.map(|v| v.3)),
    )
}

/// The viewport (for percentages) the children of `svg` see, given the
/// viewport `outer` it sits in.
fn inner_vp(doc: &Document, svg: NodeId, outer: Option<(f64, f64)>) -> (f64, f64) {
    match view_box(doc, svg) {
        Some(v) => (v.2, v.3),
        None => svg_size(doc, svg, outer),
    }
}

/// The viewport the children of `el` see: from the `<svg>` ancestors of
/// `el` and `el` itself when it is one.
fn vp_inside(doc: &Document, el: NodeId) -> (f64, f64) {
    let mut chain: Vec<NodeId> = doc
        .ancestors(el)
        .filter(|&a| is_svg(doc, a) && doc.tag(a) == Some("svg"))
        .collect();
    if doc.tag(el) == Some("svg") && is_svg(doc, el) {
        chain.insert(0, el);
    }
    let mut vp = None;
    for &s in chain.iter().rev() {
        vp = Some(inner_vp(doc, s, vp));
    }
    vp.unwrap_or(DEFAULT_SIZE)
}

/// The map from the inner user space of `svg`/`symbol` `el` to the space
/// outside it: its viewBox (and, for a nested one, its `x`/`y`). `size`
/// overrides the width and height (a `use` of a symbol).
fn viewport_tf(
    doc: &Document,
    el: NodeId,
    outer: Option<(f64, f64)>,
    size: Option<(f64, f64)>,
) -> Tf {
    let (w, h) = size.unwrap_or_else(|| svg_size(doc, el, outer));
    let o = outer.unwrap_or(DEFAULT_SIZE);
    let pos = |n: &str, pct: f64| {
        if outer.is_none() {
            0.0
        } else {
            doc.attr(el, n)
                .and_then(|v| length(v, pct, 16.0))
                .unwrap_or(0.0)
        }
    };
    let t = Tf::translate(pos("x", o.0), pos("y", o.1));
    match view_box(doc, el) {
        Some(v) if w > 0.0 && h > 0.0 => {
            let par = attr_ci(doc, el, "preserveAspectRatio").unwrap_or("");
            t.then_after(viewbox_transform(v, par, w, h))
        }
        _ => t,
    }
}

/// `el`'s user space to its parent's: its `transform`, after the viewport
/// map of an `svg` or `symbol`. `outer` is the viewport it sits in
/// (`None` for the outermost `<svg>`, whose `transform` and position are
/// the layout's).
fn to_parent(doc: &Document, el: NodeId, outer: Option<(f64, f64)>) -> Tf {
    let tag = doc.tag(el).unwrap_or("");
    let own = if outer.is_none() && tag == "svg" {
        Tf::ID
    } else {
        doc.attr(el, "transform")
            .and_then(parse_transform)
            .unwrap_or(Tf::ID)
    };
    if matches!(tag, "svg" | "symbol") {
        own.then_after(viewport_tf(doc, el, outer, None))
    } else {
        own
    }
}

/// The viewport `el` sits in, or `None` for the outermost `<svg>`.
fn outer_of(doc: &Document, el: NodeId) -> Option<(f64, f64)> {
    let p = doc.parent(el)?;
    (is_svg(doc, p) && doc.tag(p).is_some()).then(|| vp_inside(doc, p))
}

fn union(a: Option<Bounds>, b: Option<Bounds>) -> Option<Bounds> {
    match (a, b) {
        (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))),
        (a, b) => a.or(b),
    }
}

fn points_bounds<'a>(subs: impl IntoIterator<Item = &'a Subpath>) -> Option<Bounds> {
    let mut b = None;
    for s in subs {
        for &(x, y) in &s.pts {
            b = union(b, Some((x, y, x, y)));
        }
    }
    b
}

/// The bounds of `el`'s own content in its user space (children
/// unioned through their transforms), `vp` being the viewport its
/// children see.
fn local_bounds(b: &mut Builder, el: NodeId, vp: (f64, f64), depth: usize) -> Option<Bounds> {
    let doc = b.doc;
    let e = doc.element(el)?;
    if e.ns != Namespace::Svg || depth >= MAX_DEPTH || b.elements >= MAX_ELEMENTS {
        return None;
    }
    b.elements += 1;
    let style = b.styles.get_svg(el)?.clone();
    if style.display == cs_css::style::Display::None {
        return None;
    }
    let tag = e.name.as_str();
    let len = |n: &str, r: f64| e.attr(n).and_then(|v| length(v, r, style.font_size as f64));
    match tag {
        t if is_resource(t) => None,
        "g" | "a" | "switch" | "svg" => {
            let inner = if tag == "svg" { vp_inside(doc, el) } else { vp };
            let kids: Vec<NodeId> = doc.element_children(el).collect();
            let mut r = None;
            for k in kids {
                r = union(r, contribution(b, k, inner, depth + 1));
            }
            r
        }
        "use" => {
            let t = super::href(e).and_then(|id| b.by_id(id))?;
            if b.active.contains(&t) || b.active.contains(&el) || doc.is_ancestor(t, el) {
                return None;
            }
            let (x, y) = (len("x", vp.0).unwrap_or(0.0), len("y", vp.1).unwrap_or(0.0));
            b.active.push(el);
            let r = if matches!(doc.tag(t), Some("symbol" | "svg")) {
                // the symbol's viewport is the use's size, 100% by default
                let size = (
                    len("width", vp.0).filter(|v| *v > 0.0).unwrap_or(vp.0),
                    len("height", vp.1).filter(|v| *v > 0.0).unwrap_or(vp.1),
                );
                let own = doc
                    .attr(t, "transform")
                    .and_then(parse_transform)
                    .unwrap_or(Tf::ID);
                let tf = own.then_after(viewport_tf(doc, t, Some(vp), Some(size)));
                let inner = match view_box(doc, t) {
                    Some(v) => (v.2, v.3),
                    None => size,
                };
                let kids: Vec<NodeId> = doc.element_children(t).collect();
                let mut r = None;
                for k in kids {
                    r = union(r, contribution(b, k, inner, depth + 2));
                }
                r.map(|r| tf.bounds_of(r))
            } else {
                contribution(b, t, vp, depth + 1)
            };
            b.active.pop();
            r.map(|r| Tf::translate(x, y).bounds_of(r))
        }
        "text" => {
            let budget = MAX_SCENE_POINTS.saturating_sub(b.points);
            let runs = super::text::layout(doc, b.styles, b.fonts, el, &style, vp, 1.0, budget);
            let mut r = None;
            for run in &runs {
                r = union(r, points_bounds(&run.subs));
                r = run.pictures.iter().fold(r, |r, p| union(r, Some(p.1)));
            }
            r
        }
        "image" => {
            let (w, h) = (len("width", vp.0)?, len("height", vp.1)?);
            let (x, y) = (len("x", vp.0).unwrap_or(0.0), len("y", vp.1).unwrap_or(0.0));
            (w > 0.0 && h > 0.0).then_some((x, y, x + w, y + h))
        }
        _ => {
            let g = b.shape_cached(el, &style, vp, SCALE)?;
            g.1.or_else(|| points_bounds(&g.0))
        }
    }
}

/// `el`'s bounds in its parent's space (taken through its transform).
fn contribution(b: &mut Builder, el: NodeId, vp: (f64, f64), depth: usize) -> Option<Bounds> {
    let tf = to_parent(b.doc, el, Some(vp));
    let r = local_bounds(b, el, vp, depth)?;
    let r = tf.bounds_of(r);
    [r.0, r.1, r.2, r.3]
        .iter()
        .all(|v| v.is_finite())
        .then_some(r)
}

/// `getBBox()`: the fill bounding box of `el` in its user space as
/// (x, y, width, height); for a container, the union of its children's
/// boxes taken through their transforms. `None` when `el` is not a
/// rendered SVG graphics element.
pub fn bbox(doc: &Document, styles: &StyleMap, fonts: &FontDb, el: NodeId) -> Option<Bounds> {
    let mut b = Builder::new(doc, styles, fonts);
    // `vp`: what a percentage on `el` itself resolves against
    let vp = match doc.tag(el) {
        Some("svg") => outer_of(doc, el).unwrap_or(DEFAULT_SIZE),
        _ => doc
            .parent(el)
            .map(|p| vp_inside(doc, p))
            .unwrap_or(DEFAULT_SIZE),
    };
    let (x0, y0, x1, y1) = local_bounds(&mut b, el, vp, 0)?;
    Some((x0, y0, x1 - x0, y1 - y0))
}

/// `getCTM()` (`screen` false): `el`'s user space to the coordinate system
/// of its nearest viewport (SVG 2 §5.14.4). `screen` true
/// (`getScreenCTM()`): to the content box of the outermost `<svg>`, in
/// CSS px (cs-native adds that box's page position).
pub fn ctm(doc: &Document, styles: &StyleMap, el: NodeId, screen: bool) -> Option<Tf> {
    let _ = styles;
    if !is_svg(doc, el) || is_resource(doc.tag(el)?) && doc.tag(el) != Some("symbol") {
        return None;
    }
    let mut m = Tf::ID;
    let mut cur = el;
    for _ in 0..4 * MAX_DEPTH {
        let outer = outer_of(doc, cur);
        m = to_parent(doc, cur, outer).then_after(m);
        if !m.is_finite() {
            return None;
        }
        let is_viewport = doc.tag(cur) == Some("svg");
        match doc.parent(cur) {
            // the nearest viewport (an ancestor, not `el` itself) ends it
            _ if is_viewport && cur != el && !screen => break,
            Some(p) if is_svg(doc, p) => cur = p,
            _ => break,
        }
    }
    // no `<svg>` anywhere above (or at) `el`: no viewport
    (doc.tag(el) == Some("svg") || doc.ancestors(el).any(|a| doc.tag(a) == Some("svg")))
        .then_some(m)
}

/// The flattened outline of a shape or path (all subpaths), in user
/// units; `Some(empty)` for a shape element with nothing to draw, `None`
/// for any other element.
fn outline(doc: &Document, styles: &StyleMap, el: NodeId) -> Option<Vec<Subpath>> {
    let e = doc.element(el)?;
    if e.ns != Namespace::Svg
        || !matches!(
            e.name.as_str(),
            "path" | "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon"
        )
    {
        return None;
    }
    let style = styles.get_svg(el)?.clone();
    let fonts = FontDb::from_dirs(&[]);
    let mut b = Builder::new(doc, styles, &fonts);
    let vp = doc
        .parent(el)
        .map(|p| vp_inside(doc, p))
        .unwrap_or(DEFAULT_SIZE);
    Some(match b.shape_cached(el, &style, vp, SCALE) {
        Some(g) => g.0.clone(),
        None => Vec::new(),
    })
}

fn dist(a: (f64, f64), b: (f64, f64)) -> f64 {
    (b.0 - a.0).hypot(b.1 - a.1)
}

/// The edges of a subpath, the closing one included.
fn edges(s: &Subpath) -> impl Iterator<Item = ((f64, f64), (f64, f64))> + '_ {
    let close = s
        .closed
        .then(|| (s.pts.last().copied(), s.pts.first().copied()));
    s.pts
        .windows(2)
        .map(|w| (w[0], w[1]))
        .chain(close.and_then(|(a, b)| Some((a?, b?))))
}

/// `getTotalLength()` of a shape or path, in user units.
pub fn total_length(doc: &Document, styles: &StyleMap, el: NodeId) -> Option<f64> {
    let subs = outline(doc, styles, el)?;
    Some(subs.iter().flat_map(edges).map(|(a, b)| dist(a, b)).sum())
}

/// `getPointAtLength(d)`: the point `d` user units along the outline
/// (clamped to the ends).
pub fn point_at_length(
    doc: &Document,
    styles: &StyleMap,
    el: NodeId,
    d: f64,
) -> Option<(f64, f64)> {
    let subs = outline(doc, styles, el)?;
    let mut left = if d.is_nan() { 0.0 } else { d.max(0.0) };
    let mut last = None;
    for (a, b) in subs.iter().flat_map(edges) {
        let l = dist(a, b);
        last = Some(b);
        if left <= l {
            let t = if l > 0.0 { left / l } else { 0.0 };
            return Some((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t));
        }
        left -= l;
    }
    // past the end (or nothing to walk): the last point
    last.or_else(|| subs.first().and_then(|s| s.pts.first().copied()))
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use cs_css::{Cascade, ElementState, MediaContext};

    use super::*;

    fn fonts() -> &'static FontDb {
        static DB: OnceLock<FontDb> = OnceLock::new();
        DB.get_or_init(FontDb::reference)
    }

    /// Parse `body`, style it, and hand over the element with id `id`.
    fn with<R>(body: &str, id: &str, f: impl FnOnce(&Document, &StyleMap, NodeId) -> R) -> R {
        let doc = cs_html::parse_document(&format!("<body>{body}"), false);
        let ctx = MediaContext {
            width: 800.0,
            height: 600.0,
            dpr: 1.0,
            dark: false,
        };
        let styles = Cascade::new().compute(&doc, &ctx, &ElementState::default());
        let el = doc
            .descendants(cs_dom::ROOT)
            .find(|&n| doc.element(n).and_then(|e| e.id()) == Some(id))
            .expect("element");
        f(&doc, &styles, el)
    }

    fn bb(body: &str, id: &str) -> Option<Bounds> {
        with(body, id, |d, s, e| bbox(d, s, fonts(), e))
    }

    fn close(a: Option<Bounds>, b: Bounds) -> bool {
        a.is_some_and(|a| {
            (a.0 - b.0).abs() < 0.01
                && (a.1 - b.1).abs() < 0.01
                && (a.2 - b.2).abs() < 0.01
                && (a.3 - b.3).abs() < 0.01
        })
    }

    fn tf_close(t: Option<Tf>, v: [f64; 6]) -> bool {
        t.is_some_and(|t| {
            [t.a, t.b, t.c, t.d, t.e, t.f]
                .iter()
                .zip(v)
                .all(|(a, b)| (a - b).abs() < 1e-6)
        })
    }

    const RECT: &str = "<rect id=r x=10 y=20 width=30 height=40 transform='translate(5 5)'/>";

    #[test]
    fn rect_bbox_ignores_its_own_transform() {
        assert!(close(
            bb(&format!("<svg>{RECT}</svg>"), "r"),
            (10.0, 20.0, 30.0, 40.0)
        ));
    }

    #[test]
    fn group_bbox_unions_children_through_their_transforms() {
        let body = format!("<svg><g id=g>{RECT}<circle r=5 /></g></svg>");
        // rect at 15,25..45,65 and the circle -5..5: x -5, y -5, 50 x 70
        assert!(close(bb(&body, "g"), (-5.0, -5.0, 50.0, 70.0)));
        // the svg itself: its children's union
        let body = format!("<svg id=s>{RECT}</svg>");
        assert!(close(bb(&body, "s"), (15.0, 25.0, 30.0, 40.0)));
    }

    #[test]
    fn bbox_of_nothing_is_none() {
        assert_eq!(bb("<svg><g id=g></g></svg>", "g"), None);
        assert_eq!(bb("<svg><rect id=r width=0 height=5 /></svg>", "r"), None);
        assert_eq!(
            bb(
                "<svg><rect id=r width=5 height=5 style='display:none'/></svg>",
                "r"
            ),
            None
        );
        assert_eq!(
            bb(
                "<svg><defs id=d><rect width=5 height=5 /></defs></svg>",
                "d"
            ),
            None
        );
        assert_eq!(bb("<div id=d></div>", "d"), None);
    }

    #[test]
    fn bbox_excludes_the_stroke_and_follows_use() {
        let body = "<svg><defs><rect id=t width=4 height=6 stroke=red stroke-width=10 /></defs>\
                    <use id=u href='#t' x=10 y=20 /></svg>";
        assert!(close(bb(body, "u"), (10.0, 20.0, 4.0, 6.0)));
        // a use of itself is bounded
        let body = "<svg><g id=g><use id=u href='#g' /><rect width=2 height=2 /></g></svg>";
        assert!(close(bb(body, "g"), (0.0, 0.0, 2.0, 2.0)));
    }

    #[test]
    fn bbox_of_polygon_path_and_nested_svg() {
        let body = "<svg><path id=p d='M10 10 L30 10 L30 50 Z'/>\
                    <polygon id=g points='5,5 15,5 15,25'/>\
                    <svg id=n x=100 y=50 width=40 height=40 viewBox='0 0 4 4'>\
                    <rect width=2 height=1 /></svg></svg>";
        assert!(close(bb(body, "p"), (10.0, 10.0, 20.0, 40.0)));
        assert!(close(bb(body, "g"), (5.0, 5.0, 10.0, 20.0)));
        // the nested svg: its children in its own space
        assert!(close(bb(body, "n"), (0.0, 0.0, 2.0, 1.0)));
        // and as seen by the outer one: 2x1 scaled by 10 at 100,50
        let o = "<svg id=o><svg x=100 y=50 width=40 height=40 viewBox='0 0 4 4'>\
                 <rect width=2 height=1 /></svg></svg>";
        assert!(close(bb(o, "o"), (100.0, 50.0, 20.0, 10.0)));
    }

    #[test]
    fn text_bbox_is_the_glyph_box() {
        let body = "<svg><text id=t x=10 y=40 font-size=20>Hi</text>\
                    <text id=e x=1 y=1> </text></svg>";
        let b = bb(body, "t").expect("glyphs");
        assert!(
            b.0 >= 9.0 && b.0 <= 14.0 && b.2 > 8.0 && b.2 < 30.0,
            "{b:?}"
        );
        // above the baseline, not below it (no descenders in "Hi")
        assert!(b.1 < 40.0 && b.1 + b.3 <= 40.5 && b.3 > 8.0, "{b:?}");
        assert_eq!(bb(body, "e"), None);
    }

    #[test]
    fn ctm_includes_viewbox_and_ancestor_transforms() {
        let body = "<svg width=100 height=100 viewBox='0 0 50 50'>\
                    <g transform='translate(10 0)'><rect id=r width=1 height=1 transform='scale(2)'/></g></svg>";
        let ctm_of = |s| with(body, "r", |d, st, e| ctm(d, st, e, s));
        assert!(tf_close(ctm_of(false), [4.0, 0.0, 0.0, 4.0, 20.0, 0.0]));
        assert!(tf_close(ctm_of(true), [4.0, 0.0, 0.0, 4.0, 20.0, 0.0]));
    }

    #[test]
    fn ctm_stops_at_the_nearest_viewport() {
        let body = "<svg width=100 height=100 viewBox='0 0 50 50'>\
                    <svg x=10 y=0 width=20 height=20 viewBox='0 0 10 10'>\
                    <rect id=r width=1 height=1 /></svg></svg>";
        // inner: 2x at (10,0) in the outer's units; screen: times the outer's 2x
        let m = |s| with(body, "r", |d, st, e| ctm(d, st, e, s));
        assert!(tf_close(m(false), [2.0, 0.0, 0.0, 2.0, 10.0, 0.0]));
        assert!(tf_close(m(true), [4.0, 0.0, 0.0, 4.0, 20.0, 0.0]));
    }

    #[test]
    fn ctm_preserve_aspect_ratio_and_outside_svg() {
        let body =
            "<svg width=200 height=100 viewBox='0 0 100 100'><rect id=r width=1 height=1 /></svg>";
        let m = with(body, "r", |d, s, e| ctm(d, s, e, false));
        // meet, centred: scale 1 and 50 across
        assert!(tf_close(m, [1.0, 0.0, 0.0, 1.0, 50.0, 0.0]));
        assert!(with("<div id=d></div>", "d", |d, s, e| ctm(d, s, e, false)).is_none());
    }

    fn len(body: &str) -> Option<f64> {
        with(body, "p", total_length)
    }

    fn at(body: &str, l: f64) -> Option<(f64, f64)> {
        with(body, "p", |d, s, e| point_at_length(d, s, e, l))
    }

    #[test]
    fn lengths_of_shapes() {
        assert!((len("<svg><path id=p d='M0 0 L30 40'/></svg>").unwrap() - 50.0).abs() < 1e-9);
        assert!((len("<svg><path id=p d='M0 0 H10 V10'/></svg>").unwrap() - 20.0).abs() < 1e-9);
        assert!((len("<svg><rect id=p width=10 height=20 /></svg>").unwrap() - 60.0).abs() < 1e-9);
        let c = len("<svg><circle id=p r=10 /></svg>").unwrap();
        assert!((c - 62.83).abs() < 0.05, "{c}");
        let e = len("<svg><ellipse id=p rx=10 ry=10 /></svg>").unwrap();
        assert!((e - 62.83).abs() < 0.05, "{e}");
        assert!(
            (len("<svg><polygon id=p points='0,0 10,0 10,10'/></svg>").unwrap() - 34.14).abs()
                < 0.01
        );
        assert!(
            (len("<svg><polyline id=p points='0,0 10,0 10,10'/></svg>").unwrap() - 20.0).abs()
                < 1e-9
        );
        assert!((len("<svg><line id=p x2=3 y2=4 /></svg>").unwrap() - 5.0).abs() < 1e-9);
        assert!(
            (len("<svg><path id=p d='M0 0 L3 4 M10 10 L10 20'/></svg>").unwrap() - 15.0).abs()
                < 1e-9
        );
        // a closed path counts the closing edge
        assert!((len("<svg><path id=p d='M0 0 H10 V10 Z'/></svg>").unwrap() - 34.14).abs() < 0.01);
    }

    #[test]
    fn length_of_nothing() {
        // a shape with no geometry has length 0; a group has no length
        assert_eq!(len("<svg><rect id=p width=0 height=5 /></svg>"), Some(0.0));
        assert_eq!(len("<svg><path id=p d=''/></svg>"), Some(0.0));
        assert_eq!(len("<svg><g id=p></g></svg>"), None);
        assert_eq!(len("<div id=p></div>"), None);
    }

    #[test]
    fn points_along_the_outline() {
        let line = "<svg><path id=p d='M0 0 L30 40'/></svg>";
        assert_eq!(at(line, 25.0), Some((15.0, 20.0)));
        assert_eq!(at(line, 99.0), Some((30.0, 40.0)));
        assert_eq!(at(line, -5.0), Some((0.0, 0.0)));
        assert_eq!(at(line, f64::NAN), Some((0.0, 0.0)));
        assert_eq!(at(line, f64::INFINITY), Some((30.0, 40.0)));
        let l = "<svg><path id=p d='M0 0 H10 V10'/></svg>";
        assert_eq!(at(l, 15.0), Some((10.0, 5.0)));
        // along the closing edge of a rect: back up the left side
        let r = "<svg><rect id=p width=10 height=20 /></svg>";
        assert_eq!(at(r, 50.0), Some((0.0, 10.0)));
        assert_eq!(at("<svg><g id=p></g></svg>", 1.0), None);
        assert_eq!(at("<svg><rect id=p width=0 height=5 /></svg>", 1.0), None);
    }
}
