//! `<pattern>` paint servers (SVG 2 §14.3, "Patterns"). Work package 1.
//!
//! [`attrs`] reads a pattern's attributes through its `href` templates;
//! `Builder::pattern_paint` builds one tile's content as a scene (with
//! the builder's own element walk, so shapes, text, gradients and nested
//! patterns work inside it) and returns [`SvgFill::Pattern`]. The painter
//! (`cs_paint::svg_paint::fill_pattern`) renders and repeats the tile.

use std::sync::Arc;

use cs_dom::{Document, Namespace, NodeId};

use super::model::{Bounds, PatternAttrs, SvgPattern, Units};
use super::server::MAX_HREF_CHAIN;
use super::transform::{parse_transform, viewbox_transform, Tf};
use super::{attr_ci, length, path, view_box, Builder, SvgFill, MAX_DEPTH};

fn is_pattern(doc: &Document, el: NodeId) -> bool {
    doc.element(el)
        .is_some_and(|e| e.ns == Namespace::Svg && e.name.eq_ignore_ascii_case("pattern"))
}

/// A tile coordinate: in bounding-box units a number or a percentage (a
/// fraction of the box); in user space a length. (No viewport is at hand
/// here, so a user-space percentage counts of 100, as in `clipPath`.)
fn coord(v: &str, bbox_units: bool) -> Option<f64> {
    if !bbox_units {
        return length(v, 100.0, 16.0);
    }
    let v = v.trim();
    match v.strip_suffix('%') {
        Some(p) => path::number_prefix(p.trim())
            .filter(|(n, rest)| n.is_finite() && rest.trim().is_empty())
            .map(|(n, _)| n / 100.0),
        None => length(v, 1.0, 16.0),
    }
}

/// The attributes of the `<pattern>` `el`, following `href` templates
/// (`lookup` finds an element by id); `None` if `el` is not a pattern.
/// Each attribute comes from the first pattern of the chain that sets it;
/// the content from the first that has element children. A missing or
/// invalid `width`/`height` is 0 (an empty tile).
pub fn attrs(
    doc: &Document,
    el: NodeId,
    lookup: &dyn Fn(&str) -> Option<NodeId>,
) -> Option<PatternAttrs> {
    if !is_pattern(doc, el) {
        return None;
    }
    let mut ch = vec![el];
    while ch.len() < MAX_HREF_CHAIN {
        let last = *ch.last()?;
        match doc.element(last).and_then(super::href).and_then(lookup) {
            Some(n) if !ch.contains(&n) && is_pattern(doc, n) => ch.push(n),
            _ => break,
        }
    }
    let get = |name: &str| ch.iter().find_map(|&n| attr_ci(doc, n, name));
    let units = |name: &str, default: Units| match get(name) {
        Some("userSpaceOnUse") => Units::UserSpaceOnUse,
        Some("objectBoundingBox") => Units::ObjectBoundingBox,
        _ => default,
    };
    let u = units("patternUnits", Units::ObjectBoundingBox);
    let bb = u == Units::ObjectBoundingBox;
    let c = |name: &str| get(name).and_then(|v| coord(v, bb)).unwrap_or(0.0);
    let size = |name: &str| c(name).max(0.0);
    Some(PatternAttrs {
        units: u,
        content_units: units("patternContentUnits", Units::UserSpaceOnUse),
        transform: get("patternTransform")
            .and_then(parse_transform)
            .unwrap_or(Tf::ID),
        rect: (c("x"), c("y"), size("width"), size("height")),
        view_box: ch
            .iter()
            .find(|&&n| attr_ci(doc, n, "viewBox").is_some())
            .and_then(|&n| view_box(doc, n)),
        par: get("preserveAspectRatio").unwrap_or("").into(),
        content: ch
            .iter()
            .copied()
            .find(|&n| doc.element_children(n).next().is_some()),
    })
}

impl Builder<'_> {
    /// The paint `url(#id)` gives when `id` names `target`, for an element
    /// whose fill bounding box is `bbox` (user space) drawn with `ctm`;
    /// `alpha` is the fill or stroke opacity times the group opacity.
    ///
    /// `None`: `target` is not a pattern (the caller tries the fallback).
    /// `Some(None)`: a pattern that paints nothing (no content, an empty
    /// tile, or `objectBoundingBox` units on an empty box).
    ///
    /// The tile is `a.rect` in user space (bounding-box units resolved);
    /// its content scene is in tile space: the origin at the tile's corner,
    /// `width` by `height` the tile's size (see [`SvgPattern`]).
    pub(super) fn pattern_paint(
        &mut self,
        target: NodeId,
        bbox: Option<Bounds>,
        ctm: Tf,
        alpha: f64,
    ) -> Option<Option<SvgFill>> {
        let a = {
            let this = &*self;
            attrs(this.doc, target, &|i| this.lookup(i))?
        };
        let depth = self.active.len();
        if self.active.contains(&target) || depth >= MAX_DEPTH || alpha.is_nan() || alpha <= 0.0 {
            return Some(None);
        }
        let Some(content) = a.content else {
            return Some(None);
        };
        let (x, y, w, h) = a.rect;
        let bb = bbox.filter(|b| b.2 > b.0 && b.3 > b.1);
        let by_box = a.units == Units::ObjectBoundingBox
            || (a.content_units == Units::ObjectBoundingBox && a.view_box.is_none());
        let (bx, by, bw, bh) =
            bb.map_or((0.0, 0.0, 0.0, 0.0), |b| (b.0, b.1, b.2 - b.0, b.3 - b.1));
        if by_box && bb.is_none() {
            return Some(None);
        }
        let tile = match a.units {
            Units::ObjectBoundingBox => (bx + x * bw, by + y * bh, w * bw, h * bh),
            Units::UserSpaceOnUse => (x, y, w, h),
        };
        let tf = ctm.then_after(a.transform);
        let ok = [tile.0, tile.1, tile.2, tile.3]
            .iter()
            .all(|v| v.is_finite())
            && tile.2 > 0.0
            && tile.3 > 0.0
            && tf.invert().is_some();
        if !ok {
            return Some(None);
        }
        // content space to tile space
        let (cctm, vp) = match (a.view_box, a.content_units) {
            (Some(vb), _) => (viewbox_transform(vb, &a.par, tile.2, tile.3), (vb.2, vb.3)),
            (None, Units::ObjectBoundingBox) => (Tf::scale(bw, bh), (tile.2, tile.3)),
            (None, Units::UserSpaceOnUse) => (Tf::ID, (tile.2, tile.3)),
        };
        // `draw_content` marks the content element active; mark the pattern
        // too when it is another (a template's children)
        let extra = target != content;
        if extra {
            self.active.push(target);
        }
        let scene = self.sub_scene(
            content,
            cctm,
            alpha,
            vp,
            depth,
            tile.2.min(1.0e6) as f32,
            tile.3.min(1.0e6) as f32,
        );
        if extra {
            self.active.pop();
        }
        if scene.items.is_empty() {
            return Some(None);
        }
        Some(Some(SvgFill::Pattern(Arc::new(SvgPattern {
            tile,
            tf,
            content: scene,
        }))))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use cs_css::{Cascade, ElementState, MediaContext};
    use cs_font::FontDb;

    use super::super::{build, SvgScene};
    use super::*;

    fn fonts() -> &'static FontDb {
        static DB: OnceLock<FontDb> = OnceLock::new();
        DB.get_or_init(FontDb::reference)
    }

    fn doc_of(body: &str) -> Document {
        cs_html::parse_document(&format!("<body>{body}"), false)
    }

    fn by_id(doc: &Document, id: &str) -> NodeId {
        doc.descendants(cs_dom::ROOT)
            .find(|&n| doc.element(n).and_then(|e| e.id()) == Some(id))
            .unwrap()
    }

    fn scene(body: &str) -> SvgScene {
        let doc = doc_of(body);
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
            .unwrap();
        build(&doc, &styles, fonts(), root, 100.0, 100.0).0
    }

    fn bounds_of(polys: &[Vec<(f32, f32)>]) -> (f32, f32, f32, f32) {
        let pts = polys.iter().flatten();
        pts.fold((f32::MAX, f32::MAX, f32::MIN, f32::MIN), |b, &(x, y)| {
            (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y))
        })
    }

    fn pattern(s: &SvgScene) -> Arc<SvgPattern> {
        match &s.items.last().expect("an item").paint {
            SvgFill::Pattern(p) => p.clone(),
            other => panic!("not a pattern: {other:?}"),
        }
    }

    #[test]
    fn attributes_come_through_href_templates() {
        let doc = doc_of(
            "<svg><pattern id=a width=4 height=6 x=1 patternUnits=userSpaceOnUse \
             patternContentUnits=objectBoundingBox viewBox='0 0 2 3' preserveAspectRatio=none \
             patternTransform='scale(2)'><rect/></pattern>\
             <pattern id=b href=#a width=8><circle/><circle/></pattern>\
             <pattern id=c href=#b /><pattern id=d href=#a /><rect id=r /></svg>",
        );
        let find = |i: &str| by_id(&doc, i);
        let at = |i: &str| attrs(&doc, find(i), &|id| Some(find(id))).unwrap();
        let a = at("a");
        assert_eq!(a.rect, (1.0, 0.0, 4.0, 6.0));
        assert_eq!(a.units, Units::UserSpaceOnUse);
        assert_eq!(a.content_units, Units::ObjectBoundingBox);
        assert_eq!(a.view_box, Some((0.0, 0.0, 2.0, 3.0)));
        assert_eq!(&*a.par, "none");
        assert_eq!(a.transform, Tf::scale(2.0, 2.0));
        assert_eq!(a.content, Some(find("a")));
        // b: its own width and children, the rest from a
        let b = at("b");
        assert_eq!(b.rect, (1.0, 0.0, 8.0, 6.0));
        assert_eq!(b.units, Units::UserSpaceOnUse);
        assert_eq!(b.content, Some(find("b")));
        // c: two links deep; its content is the first that has children
        let c = at("c");
        assert_eq!(c.rect, (1.0, 0.0, 8.0, 6.0));
        assert_eq!(c.content, Some(find("b")));
        assert_eq!(at("d").content, Some(find("a")));
        // not a pattern
        assert!(attrs(&doc, find("r"), &|id| Some(find(id))).is_none());
    }

    #[test]
    fn defaults_and_units() {
        let doc = doc_of(
            "<svg><pattern id=p width=50% height=.25 x=10% /><pattern id=q width=5 height=-5 /></svg>",
        );
        let p = by_id(&doc, "p");
        let a = attrs(&doc, p, &|_| None).unwrap();
        assert_eq!(a.units, Units::ObjectBoundingBox, "the default");
        assert_eq!(a.content_units, Units::UserSpaceOnUse);
        assert_eq!(a.rect, (0.1, 0.0, 0.5, 0.25), "fractions, a percentage too");
        assert_eq!(a.transform, Tf::ID);
        assert!(a.view_box.is_none() && a.content.is_none());
        let q = attrs(&doc, by_id(&doc, "q"), &|_| None).unwrap();
        assert_eq!(q.rect.3, 0.0, "a negative size is empty");
    }

    #[test]
    fn a_cycle_of_templates_ends() {
        let doc =
            doc_of("<svg><pattern id=a href=#b width=3 /><pattern id=b href=#a height=4 /></svg>");
        let find = |i: &str| by_id(&doc, i);
        let a = attrs(&doc, find("a"), &|id| Some(find(id))).unwrap();
        assert_eq!((a.rect.2, a.rect.3), (3.0, 4.0));
    }

    #[test]
    fn the_scene_item_carries_the_tile_and_transform() {
        // 40x10 rect at (10, 20): bounding-box units resolve against it
        let s = scene(
            "<svg><defs><pattern id=p width=.5 height=1 x=.25 patternTransform='translate(1 2)'>\
             <rect width=10 height=10></pattern></defs>\
             <g transform='translate(3 4)'><rect x=10 y=20 width=40 height=10 fill='url(#p)'/></g></svg>",
        );
        assert_eq!(s.items.len(), 1);
        let p = pattern(&s);
        assert_eq!(p.tile, (20.0, 20.0, 20.0, 10.0));
        // user space -> content box: the group's translate, then the
        // pattern's own
        assert_eq!(
            p.tf,
            Tf::translate(3.0, 4.0).then_after(Tf::translate(1.0, 2.0))
        );
        // the tile's content is one rect, in tile space, size of the tile
        assert_eq!((p.content.width, p.content.height), (20.0, 10.0));
        assert_eq!(p.content.items.len(), 1);
        assert_eq!(bounds_of(&p.content.items[0].polys), (0.0, 0.0, 10.0, 10.0));
    }

    #[test]
    fn content_units_and_view_box_map_the_content() {
        // objectBoundingBox content: a 1x1 rect scales by the 40x10 box
        let s = scene(
            "<svg><defs><pattern id=p width=1 height=1 patternContentUnits=objectBoundingBox>\
             <rect width=.5 height=1></pattern></defs>\
             <rect width=40 height=10 fill='url(#p)'/></svg>",
        );
        let p = pattern(&s);
        assert_eq!(bounds_of(&p.content.items[0].polys), (0.0, 0.0, 20.0, 10.0));
        // a viewBox wins over patternContentUnits and keeps its ratio
        let s = scene(
            "<svg><defs><pattern id=p width=20 height=10 patternUnits=userSpaceOnUse \
             patternContentUnits=objectBoundingBox viewBox='0 0 10 10'>\
             <rect width=10 height=10></pattern></defs>\
             <rect width=40 height=10 fill='url(#p)'/></svg>",
        );
        let p = pattern(&s);
        assert_eq!(
            bounds_of(&p.content.items[0].polys),
            (5.0, 0.0, 15.0, 10.0),
            "xMidYMid meet"
        );
    }

    #[test]
    fn what_paints_nothing() {
        let body = |p: &str, fill: &str| {
            format!("<svg><defs>{p}</defs><rect width=40 height=10 fill='{fill}'/></svg>")
        };
        let none = |s: SvgScene| assert!(s.items.is_empty(), "{:?}", s.items);
        // no width, no content, content that draws nothing
        none(scene(&body("<pattern id=p height=10 patternUnits=userSpaceOnUse><rect width=5 height=5/></pattern>", "url(#p) red")));
        none(scene(&body(
            "<pattern id=p width=5 height=5 patternUnits=userSpaceOnUse></pattern>",
            "url(#p) red",
        )));
        none(scene(&body(
            "<pattern id=p width=5 height=5 patternUnits=userSpaceOnUse><defs/></pattern>",
            "url(#p) red",
        )));
        // a singular patternTransform
        none(scene(&body("<pattern id=p width=5 height=5 patternTransform='scale(0)'><rect width=1 height=1/></pattern>", "url(#p) red")));
        // bounding-box units on a line (empty box)
        let s = scene(
            "<svg><defs><pattern id=p width=1 height=1><rect width=5 height=5/></pattern></defs>\
             <line x2=10 stroke='url(#p)' stroke-width=2 /></svg>",
        );
        none(s);
        // a reference to itself ends: the inner fill paints nothing (not
        // its fallback), so the tile is empty
        let s = scene(&body(
            "<pattern id=p width=5 height=5 patternUnits=userSpaceOnUse><rect width=5 height=5 fill='url(#p) blue'/></pattern>",
            "url(#p)",
        ));
        none(s);
        // not a paint server at all: the fallback
        let s = scene(&body("<rect id=p />", "url(#p) red"));
        assert!(matches!(s.items[0].paint, SvgFill::Solid(c) if c.r == 255));
    }

    #[test]
    fn fill_opacity_reaches_the_tile() {
        let s = scene(
            "<svg><defs><pattern id=p width=5 height=5 patternUnits=userSpaceOnUse>\
             <rect width=5 height=5 fill=blue></pattern></defs>\
             <rect width=10 height=10 fill='url(#p)' fill-opacity='.5'/></svg>",
        );
        let p = pattern(&s);
        assert_eq!(p.content.items[0].solid().unwrap().a, 128);
    }

    #[test]
    fn chains_of_patterns_stay_bounded() {
        // 100 patterns, each filling its tile with the next
        let mut defs = String::new();
        for i in 0..100 {
            defs += &format!(
                "<pattern id=p{i} width=5 height=5 patternUnits=userSpaceOnUse>\
                 <rect width=5 height=5 fill='url(#p{})'/></pattern>",
                i + 1
            );
        }
        let s = scene(&format!(
            "<svg><defs>{defs}</defs><rect width=10 height=10 fill='url(#p0)'/></svg>"
        ));
        assert!(s.items.len() <= 1);
    }
}
