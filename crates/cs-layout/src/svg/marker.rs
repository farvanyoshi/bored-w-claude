//! Markers: `marker-start`, `marker-mid`, `marker-end` on `path`, `line`,
//! `polyline` and `polygon` (SVG 2 §11.6). Work package 3.
//!
//! [`vertices`] finds the marker positions and `auto` angles of a path;
//! `Builder::markers` draws each marker's content there, like a `use`
//! of the `<marker>` with its own viewport (the items go into the scene
//! after the shape's fill and stroke).

use std::sync::Arc;

use cs_css::ComputedStyle;
use cs_dom::{Document, Namespace, NodeId};

use super::model::{MarkerAttrs, MarkerKind, MarkerVertex, Orient};
use super::path::{self, Seg};
use super::transform::{viewbox_transform, Tf};
use super::{
    attr_ci, length, view_box, Builder, SvgClip, MAX_CLIPS, MAX_ELEMENTS, MAX_SCENE_POINTS,
    MAX_SHAPE_POINTS,
};

/// Markers drawn for one shape, at most.
const MAX_MARKERS: usize = 20_000;

/// One drawn segment of a subpath: its ends and the directions (degrees)
/// it leaves and arrives with; `None` for a zero-length segment.
struct Edge {
    to: (f64, f64),
    out: Option<f64>,
    inn: Option<f64>,
}

fn dir(from: (f64, f64), to: (f64, f64)) -> Option<f64> {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    (dx != 0.0 || dy != 0.0).then(|| dy.atan2(dx).to_degrees())
}

/// The first non-degenerate direction of `from -> pts...` in order.
fn first_dir(from: (f64, f64), pts: &[(f64, f64)]) -> Option<f64> {
    pts.iter().find_map(|&p| dir(from, p))
}

/// The direction at a vertex: the bisector of the incoming and outgoing
/// directions (the shorter way round), or whichever exists.
fn bisect(inn: Option<f64>, out: Option<f64>) -> f64 {
    let a = match (inn, out) {
        (Some(i), Some(o)) => {
            let d = (o - i + 180.0).rem_euclid(360.0) - 180.0;
            i + d / 2.0
        }
        (Some(a), None) | (None, Some(a)) => a,
        (None, None) => 0.0,
    };
    a.rem_euclid(360.0)
}

/// The marker vertices of a path, in order: the start of the first
/// subpath, every other vertex as `Mid`, the end of the last as `End`.
pub fn vertices(segs: &[Seg]) -> Vec<MarkerVertex> {
    // subpaths: (start, edges, closed)
    let mut subs: Vec<((f64, f64), Vec<Edge>, bool)> = Vec::new();
    let mut cur = (0.0, 0.0);
    for s in segs {
        let edge = |to, o: Option<f64>, i: Option<f64>| Edge { to, out: o, inn: i };
        let (to, e) = match *s {
            Seg::Move(x, y) => {
                subs.push(((x, y), Vec::new(), false));
                cur = (x, y);
                continue;
            }
            Seg::Line(x, y) => {
                let d = dir(cur, (x, y));
                ((x, y), edge((x, y), d, d))
            }
            Seg::Cubic(a, b, c, d, x, y) => {
                let (p1, p2, p) = ((a, b), (c, d), (x, y));
                (
                    (x, y),
                    edge(
                        p,
                        first_dir(cur, &[p1, p2, p]),
                        first_dir(p, &[p2, p1, cur]).map(|v| (v + 180.0).rem_euclid(360.0)),
                    ),
                )
            }
            Seg::Quad(a, b, x, y) => {
                let (p1, p) = ((a, b), (x, y));
                (
                    (x, y),
                    edge(
                        p,
                        first_dir(cur, &[p1, p]),
                        first_dir(p, &[p1, cur]).map(|v| (v + 180.0).rem_euclid(360.0)),
                    ),
                )
            }
            Seg::Arc { x, y, .. } => {
                let one = [Seg::Move(cur.0, cur.1), *s];
                let pts = path::flatten(&one, 1.0, 600)
                    .into_iter()
                    .next()
                    .map(|sp| sp.pts)
                    .unwrap_or_default();
                let o = pts.windows(2).find_map(|w| dir(w[0], w[1]));
                let i = pts.windows(2).rev().find_map(|w| dir(w[0], w[1]));
                ((x, y), edge((x, y), o, i))
            }
            Seg::Close => {
                if let Some(last) = subs.last_mut() {
                    let d = dir(cur, last.0);
                    last.1.push(Edge {
                        to: last.0,
                        out: d,
                        inn: d,
                    });
                    last.2 = true;
                    cur = last.0;
                }
                continue;
            }
        };
        if subs.is_empty() {
            subs.push((cur, Vec::new(), false));
        }
        if let Some(last) = subs.last_mut() {
            last.1.push(e);
        }
        cur = to;
    }
    // a bare moveto draws nothing and gets no marker
    subs.retain(|s| !s.1.is_empty());
    let mut out = Vec::new();
    for (start, edges, closed) in &subs {
        let n = edges.len();
        for j in 0..=n {
            let pos = if j == 0 { *start } else { edges[j - 1].to };
            // nearest non-degenerate direction before / after the vertex
            let mut inn = edges[..j].iter().rev().find_map(|e| e.inn);
            let mut o = edges[j.min(n)..].iter().find_map(|e| e.out);
            if *closed && j == 0 {
                inn = edges.iter().rev().find_map(|e| e.inn);
            }
            if *closed && j == n {
                o = edges.iter().find_map(|e| e.out);
            }
            out.push(MarkerVertex {
                x: pos.0,
                y: pos.1,
                angle: bisect(inn, o),
                kind: MarkerKind::Mid,
            });
        }
    }
    if let Some(f) = out.first_mut() {
        f.kind = MarkerKind::Start;
    }
    if let Some(l) = out.last_mut() {
        l.kind = MarkerKind::End;
    }
    out
}

/// The segments of a marker-taking shape (`path`, `line`, `polyline`,
/// `polygon`) as written, before flattening; `None` for other elements.
pub fn segments(doc: &Document, el: NodeId, vp: (f64, f64), font: f64) -> Option<Vec<Seg>> {
    let e = doc.element(el)?;
    let len = |n: &str, r: f64| e.attr(n).and_then(|v| length(v, r, font)).unwrap_or(0.0);
    match e.name.as_str() {
        "path" => Some(path::parse(e.attr("d").unwrap_or(""))),
        "line" => Some(vec![
            Seg::Move(len("x1", vp.0), len("y1", vp.1)),
            Seg::Line(len("x2", vp.0), len("y2", vp.1)),
        ]),
        t @ ("polyline" | "polygon") => {
            let n = path::number_list(e.attr("points").unwrap_or(""), 2 * MAX_SHAPE_POINTS);
            let mut segs: Vec<Seg> = n
                .chunks_exact(2)
                .enumerate()
                .map(|(i, c)| {
                    if i == 0 {
                        Seg::Move(c[0], c[1])
                    } else {
                        Seg::Line(c[0], c[1])
                    }
                })
                .collect();
            if segs.len() < 2 {
                return None;
            }
            if t == "polygon" {
                segs.push(Seg::Close);
            }
            Some(segs)
        }
        _ => None,
    }
}

/// The attributes of the `<marker>` `el`.
pub fn attrs(doc: &Document, el: NodeId, style: &ComputedStyle) -> Option<MarkerAttrs> {
    let e = doc.element(el)?;
    if e.ns != Namespace::Svg || !e.name.eq_ignore_ascii_case("marker") {
        return None;
    }
    let font = style.font_size as f64;
    let a = |n: &str| attr_ci(doc, el, n).map(str::trim);
    let view_box = view_box(doc, el);
    let size = |n: &str| match a(n) {
        None => Some(3.0),
        Some(v) => length(v, 0.0, font).filter(|v| *v > 0.0),
    };
    let (width, height) = (size("markerWidth")?, size("markerHeight")?);
    // `refX`/`refY` are in the marker content's units; keywords place the
    // point on the viewBox (or viewport) edge or middle
    let (bw, bh) = view_box.map_or((width, height), |v| (v.2, v.3));
    let r = |n: &str, span: f64, kw: [&str; 3]| match a(n) {
        None => 0.0,
        Some(v) if v == kw[0] => 0.0,
        Some(v) if v == kw[1] => span / 2.0,
        Some(v) if v == kw[2] => span,
        Some(v) => length(v, span, font).unwrap_or(0.0),
    };
    let orient = match a("orient") {
        Some("auto") => Orient::Auto,
        Some("auto-start-reverse") => Orient::AutoStartReverse,
        Some(v) => Orient::Angle(angle(v).unwrap_or(0.0)),
        None => Orient::Angle(0.0),
    };
    Some(MarkerAttrs {
        stroke_width_units: a("markerUnits") != Some("userSpaceOnUse"),
        ref_x: r("refX", bw, ["left", "center", "right"]),
        ref_y: r("refY", bh, ["top", "center", "bottom"]),
        width,
        height,
        orient,
        view_box,
        par: Arc::from(a("preserveAspectRatio").unwrap_or("xMidYMid meet")),
    })
}

/// A CSS angle in degrees (a bare number is degrees).
fn angle(s: &str) -> Option<f64> {
    let (v, rest) = path::number_prefix(s)?;
    let k = match rest.trim() {
        "" | "deg" => 1.0,
        "grad" => 0.9,
        "rad" => 180.0 / std::f64::consts::PI,
        "turn" => 360.0,
        _ => return None,
    };
    let r = v * k;
    r.is_finite().then_some(r)
}

/// `overflow: visible` (or `auto`) set on the `<marker>` by attribute or
/// inline style; markers clip to their viewport otherwise (the UA default
/// is `hidden`, which the UA sheet does not carry for `marker`).
fn overflow_visible(doc: &Document, el: NodeId, style: &ComputedStyle) -> bool {
    use cs_css::style::Overflow;
    if !matches!(style.overflow_x, Overflow::Visible | Overflow::Auto) {
        return false;
    }
    let vis = |v: &str| matches!(v.trim(), "visible" | "auto");
    let by_attr = doc
        .element(el)
        .and_then(|e| e.attr("overflow"))
        .is_some_and(vis);
    let by_style = doc
        .element(el)
        .and_then(|e| e.attr("style"))
        .is_some_and(|s| {
            s.split(';').any(|d| {
                d.split_once(':').is_some_and(|(k, v)| {
                    k.trim().eq_ignore_ascii_case("overflow") && vis(&v.to_ascii_lowercase())
                })
            })
        });
    by_attr || by_style
}

impl Builder<'_> {
    /// Draw the markers of the shape `el` (tag `tag`, style `style`) drawn
    /// with `ctm` and `opacity` in the viewport `vp`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn markers(
        &mut self,
        el: NodeId,
        tag: &str,
        style: &ComputedStyle,
        ctm: Tf,
        opacity: f64,
        vp: (f64, f64),
        depth: usize,
    ) {
        if !matches!(tag, "path" | "line" | "polyline" | "polygon")
            || (style.marker_start.is_none()
                && style.marker_mid.is_none()
                && style.marker_end.is_none())
        {
            return;
        }
        let Some(segs) = segments(self.doc, el, vp, style.font_size as f64) else {
            return;
        };
        let verts = vertices(&segs);
        // a marker is parsed once per kind
        let mut defs: [Option<(NodeId, MarkerAttrs, Arc<ComputedStyle>)>; 3] = [None, None, None];
        for (slot, id) in [&style.marker_start, &style.marker_mid, &style.marker_end]
            .into_iter()
            .enumerate()
        {
            let Some(id) = id else { continue };
            let Some(m) = self.by_id(id) else { continue };
            let Some(ms) = self.styles.get_svg(m).cloned() else {
                continue;
            };
            if let Some(a) = attrs(self.doc, m, &ms) {
                defs[slot] = Some((m, a, ms));
            }
        }
        let sw = style.stroke_width as f64;
        for v in verts.iter().take(MAX_MARKERS) {
            if self.elements >= MAX_ELEMENTS || self.points >= MAX_SCENE_POINTS {
                break;
            }
            let slot = match v.kind {
                MarkerKind::Start => 0,
                MarkerKind::Mid => 1,
                MarkerKind::End => 2,
            };
            let Some((m, a, ms)) = &defs[slot] else {
                continue;
            };
            if self.active.contains(m) {
                continue;
            }
            let k = if a.stroke_width_units { sw } else { 1.0 };
            if !(k > 0.0 && k.is_finite()) {
                continue;
            }
            let deg = match a.orient {
                Orient::Angle(d) => d,
                Orient::Auto => v.angle,
                Orient::AutoStartReverse if v.kind == MarkerKind::Start => v.angle + 180.0,
                Orient::AutoStartReverse => v.angle,
            };
            let vb = a
                .view_box
                .map_or(Tf::ID, |b| viewbox_transform(b, &a.par, a.width, a.height));
            let (rx, ry) = vb.apply(a.ref_x, a.ref_y);
            let frame = ctm
                .then_after(Tf::translate(v.x, v.y))
                .then_after(Tf::rotate(deg))
                .then_after(Tf::scale(k, k))
                .then_after(Tf::translate(-rx, -ry));
            let content = frame.then_after(vb);
            let first = self.items.len();
            self.draw_content(*m, content, opacity, vp, depth + 1);
            if self.items.len() > first && !overflow_visible(self.doc, *m, ms) {
                let rect = [
                    (0.0, 0.0),
                    (a.width, 0.0),
                    (a.width, a.height),
                    (0.0, a.height),
                ];
                let quad = Self::device(&[&rect], frame);
                if quad.len() == 1 {
                    let clip = Arc::new(SvgClip {
                        parts: vec![(quad, false)],
                    });
                    for it in &mut self.items[first..] {
                        if it.clips.len() < MAX_CLIPS {
                            it.clips.push(clip.clone());
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cs_css::{Cascade, ElementState, MediaContext};

    fn scene(body: &str) -> super::super::SvgScene {
        let doc = cs_html::parse_document(&format!("<body>{body}"), false);
        let ctx = MediaContext {
            width: 800.0,
            height: 600.0,
            dpr: 1.0,
            dark: false,
        };
        let styles = Cascade::new().compute(&doc, &ctx, &ElementState::default());
        let root = doc
            .descendants(cs_dom::ROOT)
            .find(|&n| doc.tag(n) == Some("svg"))
            .expect("an svg");
        let fonts = cs_font::FontDb::reference();
        super::super::build(&doc, &styles, &fonts, root, 100.0, 100.0).0
    }

    fn bounds(it: &super::super::SvgItem) -> (f32, f32, f32, f32) {
        let mut b = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for &(x, y) in it.polys.iter().flatten() {
            b = (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y));
        }
        b
    }

    fn close(a: (f32, f32, f32, f32), b: (f32, f32, f32, f32)) {
        let ok = [a.0 - b.0, a.1 - b.1, a.2 - b.2, a.3 - b.3]
            .iter()
            .all(|d| d.abs() < 0.01);
        assert!(ok, "{a:?} != {b:?}");
    }

    fn vs(d: &str) -> Vec<MarkerVertex> {
        vertices(&path::parse(d))
    }

    fn v(x: f64, y: f64, angle: f64, kind: MarkerKind) -> MarkerVertex {
        MarkerVertex { x, y, angle, kind }
    }

    fn marker(attrs: &str, shape: &str) -> String {
        format!(
            "<svg width=100 height=100><marker id=m {attrs}><rect width=4 height=4></rect></marker>{shape}</svg>"
        )
    }

    const VB: &str = "markerWidth=4 markerHeight=4 refX=2 refY=2 viewBox='0 0 4 4'";

    /// The last item: the marker's rect (after the shape's own items).
    fn last(s: &super::super::SvgScene) -> (f32, f32, f32, f32) {
        bounds(s.items.last().unwrap())
    }

    #[test]
    fn vertices_of_an_open_path() {
        assert_eq!(
            vs("M0 0 L10 0 L10 10"),
            [
                v(0.0, 0.0, 0.0, MarkerKind::Start),
                v(10.0, 0.0, 45.0, MarkerKind::Mid),
                v(10.0, 10.0, 90.0, MarkerKind::End),
            ]
        );
    }

    #[test]
    fn closed_path_bisects_across_the_closing_vertex() {
        let r = vs("M0 0 L10 0 L10 10 Z");
        assert_eq!(r.len(), 4);
        assert_eq!((r[0].kind, r[3].kind), (MarkerKind::Start, MarkerKind::End));
        for i in [0, 3] {
            assert_eq!((r[i].x, r[i].y), (0.0, 0.0));
            assert!((r[i].angle - 292.5).abs() < 1e-9, "{}", r[i].angle);
        }
    }

    #[test]
    fn polyline_and_polygon_vertices() {
        let doc = cs_html::parse_document(
            "<svg><polyline points='0,0 10,0 10,10 0,10'/><polygon points='0,0 10,0 10,10'/>\
             <line x2=5 y2=5 /><rect/></svg>",
            false,
        );
        let el = |t: &str| {
            doc.descendants(cs_dom::ROOT)
                .find(|&n| doc.tag(n) == Some(t))
                .unwrap()
        };
        let count = |t: &str, k| {
            let segs = segments(&doc, el(t), (100.0, 100.0), 16.0).unwrap();
            vertices(&segs).iter().filter(|v| v.kind == k).count()
        };
        assert_eq!(count("polyline", MarkerKind::Start), 1);
        assert_eq!(count("polyline", MarkerKind::Mid), 2);
        assert_eq!(count("polyline", MarkerKind::End), 1);
        // a polygon closes: 3 + the closing vertex
        assert_eq!(count("polygon", MarkerKind::Mid), 2);
        assert_eq!(
            vertices(&segments(&doc, el("line"), (1.0, 1.0), 16.0).unwrap()).len(),
            2
        );
        assert!(segments(&doc, el("rect"), (1.0, 1.0), 16.0).is_none());
    }

    #[test]
    fn subpaths_curves_and_degenerate_segments() {
        // the second subpath starts with a Mid vertex; a zero-length segment
        // takes its direction from the neighbours
        let r = vs("M0 0 L10 0 M20 20 L20 30");
        let kinds: Vec<_> = r.iter().map(|v| v.kind).collect();
        assert_eq!(
            kinds,
            [
                MarkerKind::Start,
                MarkerKind::Mid,
                MarkerKind::Mid,
                MarkerKind::End
            ]
        );
        assert_eq!(r[2].angle, 90.0);
        let r = vs("M0 0 L5 0 L5 0 L5 5");
        assert_eq!(r[1].angle, 45.0);
        assert_eq!(r[2].angle, 45.0);
        // a curve leaves along its first control point
        let r = vs("M0 0 C0 10 10 10 10 0");
        assert_eq!((r[0].angle, r[1].angle), (90.0, 270.0));
        // a lone moveto has no markers, a bad path none
        assert!(vs("M5 5").is_empty());
        assert!(vs("").is_empty());
        // an arc ends heading the way it turns
        let r = vs("M0 0 A5 5 0 0 1 10 0");
        assert!(r[0].angle > 250.0 && r[0].angle < 290.0, "{}", r[0].angle);
    }

    #[test]
    fn marker_end_position_and_stroke_width_scale() {
        let line = |sw| format!("<line x2=10 stroke=black stroke-width={sw} marker-end=url(#m) />");
        let s = scene(&marker(VB, &line(1)));
        close(last(&s), (8.0, -2.0, 12.0, 2.0));
        let s = scene(&marker(VB, &line(2)));
        close(last(&s), (6.0, -4.0, 14.0, 4.0));
        // userSpaceOnUse ignores the stroke width
        let s = scene(&marker(
            &format!("{VB} markerUnits=userSpaceOnUse"),
            &line(2),
        ));
        close(last(&s), (8.0, -2.0, 12.0, 2.0));
    }

    #[test]
    fn orient_auto_and_start_reverse() {
        let s = scene(&marker(
            &format!("{VB} orient=auto"),
            "<line y2=10 stroke=black marker-end=url(#m) />",
        ));
        close(last(&s), (-2.0, 8.0, 2.0, 12.0));
        // a fixed angle: 90 degrees turns the 4x4 box about the ref point
        let s = scene(&marker(
            &format!("{VB} orient=90"),
            "<line x2=10 stroke=black marker-end=url(#m) />",
        ));
        close(last(&s), (8.0, -2.0, 12.0, 2.0));
        // auto-start-reverse flips the start marker only; use an off-centre ref
        let at = |o: &str| {
            let s = scene(&marker(
                &format!("markerWidth=4 markerHeight=4 refX=0 refY=0 viewBox='0 0 4 4' orient={o}"),
                "<line x1=10 x2=20 stroke=black marker-start=url(#m) marker-end=url(#m) />",
            ));
            // items: line stroke, start marker, end marker
            let n = s.items.len();
            (bounds(&s.items[n - 2]), bounds(&s.items[n - 1]))
        };
        let (st, en) = at("auto");
        close(st, (10.0, 0.0, 14.0, 4.0));
        close(en, (20.0, 0.0, 24.0, 4.0));
        let (st, en) = at("auto-start-reverse");
        close(st, (6.0, -4.0, 10.0, 0.0));
        close(en, (20.0, 0.0, 24.0, 4.0));
    }

    #[test]
    fn mid_markers_and_order() {
        let s = scene(&marker(
            VB,
            "<polyline points='10,10 30,10 30,30' fill=none stroke=black marker-mid=url(#m) />",
        ));
        // stroke, then one mid marker
        assert_eq!(s.items.len(), 2);
        close(last(&s), (28.0, 8.0, 32.0, 12.0));
    }

    #[test]
    fn marker_property_sets_all_three() {
        let s = scene(&marker(
            VB,
            "<path d='M10 10 L20 10 L30 10' fill=none stroke=black style='marker:url(#m)' />",
        ));
        // stroke + 3 markers
        assert_eq!(s.items.len(), 4);
    }

    #[test]
    fn viewport_clip_unless_overflow_visible() {
        // content bigger than the viewport is clipped to it
        let body = |extra: &str| {
            format!(
                "<svg width=100 height=100><marker id=m markerWidth=2 markerHeight=2 {extra}>\
                 <rect width=10 height=10></rect></marker>\
                 <line x2=10 stroke=black marker-end=url(#m) /></svg>"
            )
        };
        let s = scene(&body(""));
        let it = s.items.last().unwrap();
        assert_eq!(it.clips.len(), 1);
        assert_eq!(
            it.clips[0].parts[0].0[0],
            [(10.0, 0.0), (12.0, 0.0), (12.0, 2.0), (10.0, 2.0)]
        );
        let s = scene(&body("overflow=visible"));
        assert!(s.items.last().unwrap().clips.is_empty());
        let s = scene(&body("style='overflow:visible'"));
        assert!(s.items.last().unwrap().clips.is_empty());
    }

    #[test]
    fn missing_invalid_or_empty_markers_draw_nothing() {
        let line = "<line x2=10 stroke=black marker-end=url(#m) />";
        // missing reference, not a marker, zero size
        assert_eq!(scene(&format!("<svg>{line}</svg>")).items.len(), 1);
        assert_eq!(
            scene(&format!("<svg><rect id=m width=3 height=3 />{line}</svg>"))
                .items
                .len(),
            2
        );
        assert_eq!(scene(&marker("markerWidth=0", line)).items.len(), 1);
        assert_eq!(scene(&marker("markerHeight=-1", line)).items.len(), 1);
        // zero stroke width scales the marker away
        let z = "<line x2=10 stroke=black stroke-width=0 marker-end=url(#m) />";
        assert_eq!(scene(&marker("", z)).items.len(), 0);
    }

    #[test]
    fn a_marker_that_references_itself_is_bounded() {
        // the marker's own content has a path with the same marker
        let s = scene(
            "<svg width=100 height=100><marker id=m markerWidth=10 markerHeight=10>\
             <path d='M0 0 L5 5' stroke=black marker-start=url(#m) marker-end=url(#m) /></marker>\
             <path d='M10 10 L20 20' stroke=black marker-start=url(#m) marker-end=url(#m) /></svg>",
        );
        // the path's stroke and two markers' strokes
        assert_eq!(s.items.len(), 3);
        // two markers that use each other
        let s = scene(
            "<svg width=100 height=100>\
             <marker id=a><path d='M0 0 L5 5' stroke=black marker-end=url(#b) /></marker>\
             <marker id=b><path d='M0 0 L5 5' stroke=black marker-end=url(#a) /></marker>\
             <path d='M10 10 L20 20' stroke=black marker-end=url(#a) /></svg>",
        );
        assert!(s.items.len() <= 10, "{}", s.items.len());
    }

    #[test]
    fn marker_attribute_parsing() {
        let doc = cs_html::parse_document(
            "<svg><marker id=a orient=auto-start-reverse refX=right refY=center viewBox='0 0 8 6' \
             markerUnits=userSpaceOnUse /><marker id=b orient=0.5turn /><marker id=c orient=junk /><rect id=r /></svg>",
            false,
        );
        let ctx = MediaContext {
            width: 800.0,
            height: 600.0,
            dpr: 1.0,
            dark: false,
        };
        let styles = Cascade::new().compute(&doc, &ctx, &ElementState::default());
        let get = |id: &str| {
            let n = doc
                .descendants(cs_dom::ROOT)
                .find(|&n| doc.element(n).and_then(|e| e.id()) == Some(id))
                .unwrap();
            attrs(&doc, n, styles.get_svg(n).unwrap())
        };
        let a = get("a").unwrap();
        assert_eq!(
            (a.orient, a.ref_x, a.ref_y, a.stroke_width_units),
            (Orient::AutoStartReverse, 8.0, 3.0, false)
        );
        assert_eq!((a.width, a.height), (3.0, 3.0));
        assert_eq!(get("b").unwrap().orient, Orient::Angle(180.0));
        assert_eq!(get("c").unwrap().orient, Orient::Angle(0.0));
        assert!(get("r").is_none());
    }
}
