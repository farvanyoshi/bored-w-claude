//! Group compositing: `opacity` on a group as a real offscreen group, and
//! `mask` (SVG 2 §14.4, CSS Masking 1 §7). Work package 2.
//!
//! `Builder::layer_begin` decides, before an element draws, which opacity
//! its children get and whether it needs a layer; `Builder::layer_end`
//! records an [`SvgLayer`] over the items it drew (with
//! its mask, built by `Builder::mask`). The painter
//! (`cs_paint::svg_layer::draw_layer`) composites each layer.

use std::sync::Arc;

use cs_css::ComputedStyle;
use cs_dom::{Document, Namespace, NodeId};

use super::model::{Bounds, MaskAttrs, SvgMask, Units};
use super::transform::Tf;
use super::{attr_ci, length, view_box, Builder, Ctx, SvgClip, SvgFill, SvgLayer, MAX_DEPTH};

/// What `Builder::layer_begin` decided for one element.
pub(super) struct LayerPlan {
    /// The opacity the element's own items and children are drawn with.
    pub opacity: f64,
    /// The layer's opacity (1: none needed for opacity).
    pub layer_opacity: f32,
    /// The mask's id, from `mask: url(#id)`.
    pub mask: Option<Arc<str>>,
}

/// The viewport percentages in a `<mask>` refer to: that of the nearest
/// `<svg>` ancestor (its `viewBox`, else its `width`/`height`, else 300x150).
fn ancestor_vp(doc: &Document, el: NodeId) -> (f64, f64) {
    let mut n = doc.parent(el);
    while let Some(a) = n {
        if doc.tag(a) == Some("svg") {
            if let Some(v) = view_box(doc, a) {
                return (v.2, v.3);
            }
            let dim = |name: &str, d: f64| {
                doc.attr(a, name)
                    .and_then(|v| length(v, 0.0, 16.0))
                    .filter(|v| *v > 0.0)
                    .unwrap_or(d)
            };
            return (dim("width", 300.0), dim("height", 150.0));
        }
        n = doc.parent(a);
    }
    (300.0, 150.0)
}

/// The attributes of the `<mask>` `el` (`luminance` from its style).
pub fn mask_attrs(doc: &Document, el: NodeId, style: &ComputedStyle) -> Option<MaskAttrs> {
    let e = doc.element(el)?;
    if e.ns != Namespace::Svg || !e.name.eq_ignore_ascii_case("mask") {
        return None;
    }
    let units = match attr_ci(doc, el, "maskUnits") {
        Some("userSpaceOnUse") => Units::UserSpaceOnUse,
        _ => Units::ObjectBoundingBox,
    };
    let content_units = match attr_ci(doc, el, "maskContentUnits") {
        Some("objectBoundingBox") => Units::ObjectBoundingBox,
        _ => Units::UserSpaceOnUse,
    };
    // fractions of the box, or lengths (percentages of the viewport)
    let (vw, vh) = ancestor_vp(doc, el);
    let font = style.font_size as f64;
    let bbox = units == Units::ObjectBoundingBox;
    let get = |name: &str, def: f64, pct: f64| {
        let r = if bbox { 1.0 } else { pct };
        e.attr(name)
            .and_then(|v| length(v, r, font))
            .unwrap_or(def * r / 100.0)
    };
    let rect = (
        get("x", -10.0, vw),
        get("y", -10.0, vh),
        get("width", 120.0, vw),
        get("height", 120.0, vh),
    );
    Some(MaskAttrs {
        units,
        content_units,
        rect,
        luminance: !style.mask_type_alpha,
    })
}

impl Builder<'_> {
    /// Before `el` (whose tag is `tag`) draws. Opacity below 1 is a layer
    /// over what the element draws (children keep the opacity they were
    /// given); `layer_end` folds it into the colour when that is one item.
    pub(super) fn layer_begin(
        &mut self,
        el: NodeId,
        tag: &str,
        style: &ComputedStyle,
        ctx: &Ctx,
    ) -> LayerPlan {
        let _ = (el, tag);
        LayerPlan {
            opacity: ctx.opacity,
            layer_opacity: style.opacity.clamp(0.0, 1.0),
            mask: style.mask.clone(),
        }
    }

    /// After `el` drew items `first_item..` (its clip path already
    /// applied): push the layer `plan` asks for, with the mask from
    /// `Self::mask` (a mask that hides everything removes the items).
    /// `bbox` is the element's user-space bounding box and `ctm` its user
    /// space to the content box. (Plumbing: complete as it is.)
    pub(super) fn layer_end(
        &mut self,
        plan: LayerPlan,
        first_item: usize,
        ctm: Tf,
        bbox: Option<Bounds>,
        depth: usize,
    ) {
        if self.items.len() <= first_item {
            return;
        }
        let hide = |this: &mut Self| {
            this.items.truncate(first_item);
            this.layers.retain(|l| l.end <= first_item);
        };
        if plan.layer_opacity <= 0.0 {
            return hide(self);
        }
        let mask = match plan.mask {
            Some(id) => match self.mask(&id, ctm, bbox, depth) {
                Some(Some(m)) => Some(m),
                // a mask that hides everything
                Some(None) => return hide(self),
                None => None,
            },
            None => None,
        };
        let mut opacity = plan.layer_opacity;
        if opacity < 1.0
            && self.items.len() == first_item + 1
            && fold(&mut self.items[first_item], opacity)
        {
            opacity = 1.0;
        }
        if opacity < 1.0 || mask.is_some() {
            self.layers.push(SvgLayer {
                start: first_item,
                end: self.items.len(),
                opacity,
                mask,
            });
        }
    }

    /// The mask `mask: url(#id)` stands for. `None`: the reference is not a
    /// mask (no masking); `Some(None)`: a mask that hides everything.
    pub(super) fn mask(
        &mut self,
        id: &str,
        ctm: Tf,
        bbox: Option<Bounds>,
        depth: usize,
    ) -> Option<Option<Arc<SvgMask>>> {
        let me = self.by_id(id)?;
        let style = self.styles.get_svg(me)?.clone();
        let a = mask_attrs(self.doc, me, &style)?;
        // a reference back to a mask being drawn hides the element
        if self.active.contains(&me) || depth >= MAX_DEPTH {
            return Some(None);
        }
        let boxed =
            a.units == Units::ObjectBoundingBox || a.content_units == Units::ObjectBoundingBox;
        let bb = match bbox {
            Some((x0, y0, x1, y1)) if x1 > x0 && y1 > y0 => Some((x0, y0, x1 - x0, y1 - y0)),
            _ => None,
        };
        // an empty bounding box disables bounding box units
        if boxed && bb.is_none() {
            return Some(None);
        }
        let (bx, by, bw, bh) = bb.unwrap_or((0.0, 0.0, 1.0, 1.0));
        let (rx, ry, rw, rh) = a.rect;
        let (x, y, w, h) = if a.units == Units::ObjectBoundingBox {
            (bx + rx * bw, by + ry * bh, rw * bw, rh * bh)
        } else {
            (rx, ry, rw, rh)
        };
        if !(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()) {
            return Some(None);
        }
        let tf = if a.content_units == Units::ObjectBoundingBox {
            ctm.then_after(Tf {
                a: bw,
                b: 0.0,
                c: 0.0,
                d: bh,
                e: bx,
                f: by,
            })
        } else {
            ctm
        };
        let quad = [(x, y), (x + w, y), (x + w, y + h), (x, y + h)];
        let region = Self::device(&[&quad[..]], ctm);
        let (mut mw, mut mh) = (0f32, 0f32);
        for &(px, py) in region.iter().flatten() {
            (mw, mh) = (mw.max(px), mh.max(py));
        }
        if region.is_empty() {
            return Some(None);
        }
        let vp = ancestor_vp(self.doc, me);
        let content = self.sub_scene(me, tf, 1.0, vp, depth + 1, mw, mh);
        // an empty mask hides the element
        if content.items.is_empty() {
            return Some(None);
        }
        Some(Some(Arc::new(SvgMask {
            content,
            luminance: a.luminance,
            region: Some(Arc::new(SvgClip {
                parts: vec![(region, false)],
            })),
        })))
    }
}

/// Multiply `opacity` into the paint of a lone item; false when the paint
/// cannot take it (a pattern).
fn fold(it: &mut super::SvgItem, opacity: f32) -> bool {
    let k = |c: &mut cs_css::Color| c.a = (c.a as f32 * opacity).round() as u8;
    match &mut it.paint {
        SvgFill::Solid(c) => k(c),
        SvgFill::Gradient(g) => Arc::make_mut(g).stops.iter_mut().for_each(|s| k(&mut s.1)),
        SvgFill::Image(i) => Arc::make_mut(i).opacity *= opacity,
        SvgFill::Pattern(_) => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::super::SvgScene;
    use super::*;
    use cs_css::{Cascade, ElementState, MediaContext};

    fn scene(body: &str) -> SvgScene {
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
            .unwrap();
        let fonts = cs_font::FontDb::reference();
        super::super::build(&doc, &styles, &fonts, root, 100.0, 100.0).0
    }

    fn bounds(p: &[(f32, f32)]) -> (f32, f32, f32, f32) {
        let f = |g: fn(f32, f32) -> f32, i: usize, init: f32| {
            p.iter()
                .fold(init, |a, q| g(a, if i == 0 { q.0 } else { q.1 }))
        };
        (
            f(f32::min, 0, f32::MAX),
            f(f32::min, 1, f32::MAX),
            f(f32::max, 0, f32::MIN),
            f(f32::max, 1, f32::MIN),
        )
    }

    fn layers(s: &SvgScene) -> Vec<(usize, usize, f32)> {
        s.layers
            .iter()
            .map(|l| (l.start, l.end, l.opacity))
            .collect()
    }

    #[test]
    fn group_opacity_is_a_layer_over_opaque_items() {
        let s = scene(
            "<svg><g opacity=.5><rect width=10 height=10 fill=red></rect>\
             <rect x=5 width=10 height=10 fill=red></rect></g></svg>",
        );
        assert_eq!(layers(&s), [(0, 2, 0.5)]);
        assert!(s
            .items
            .iter()
            .all(|i| i.solid().is_some_and(|c| c.a == 255)));
    }

    #[test]
    fn a_lone_item_folds_its_opacity() {
        let s = scene("<svg><rect width=10 height=10 fill=red opacity=.5></rect></svg>");
        assert!(s.layers.is_empty());
        assert_eq!(s.items[0].solid().map(|c| c.a), Some(128));
        // fill and stroke are two items: one layer
        let s =
            scene("<svg><rect width=10 height=10 fill=red stroke=blue opacity=.5></rect></svg>");
        assert_eq!(layers(&s), [(0, 2, 0.5)]);
        // a group holding one item folds too, and a folded child inside a
        // layer keeps the product
        let s = scene(
            "<svg><g opacity=.5><rect width=10 height=10 fill=red opacity=.5></rect></g></svg>",
        );
        assert!(s.layers.is_empty());
        assert_eq!(s.items[0].solid().map(|c| c.a), Some(64));
    }

    #[test]
    fn opacity_zero_draws_nothing() {
        let s = scene("<svg><g opacity=0><rect width=10 height=10></rect></g></svg>");
        assert!(s.items.is_empty() && s.layers.is_empty());
    }

    #[test]
    fn nested_layers_are_sorted_outer_first() {
        let s = scene(
            "<svg><g opacity=.5><g opacity=.25><rect width=5 height=5 stroke=red></rect>\
             </g><rect width=5 height=5 fill=blue></rect></g></svg>",
        );
        assert_eq!(layers(&s), [(0, 3, 0.5), (0, 2, 0.25)]);
    }

    #[test]
    fn masks_build_a_region_and_content() {
        let s = scene(
            "<svg width=20 height=20><mask id=m maskUnits=userSpaceOnUse x=2 y=3 width=5 height=6>\
             <rect width=20 height=20 fill=white></rect></mask>\
             <rect width=20 height=20 mask=url(#m)></rect></svg>",
        );
        let m = s.layers[0].mask.as_ref().expect("mask");
        assert!(m.luminance);
        assert_eq!(m.content.items.len(), 1);
        let reg = &m.region.as_ref().unwrap().parts[0].0[0];
        assert_eq!(bounds(reg), (2.0, 3.0, 7.0, 9.0));
        // a mask-type: alpha mask
        let s = scene(
            "<svg><mask id=m style='mask-type:alpha'><rect width=20 height=20></rect></mask>\
             <rect width=20 height=20 mask=url(#m)></rect></svg>",
        );
        assert!(!s.layers[0].mask.as_ref().unwrap().luminance);
    }

    #[test]
    fn the_default_region_surrounds_the_bounding_box() {
        let s = scene(
            "<svg><mask id=m><rect width=20 height=20 fill=white></rect></mask>\
             <rect x=10 y=10 width=10 height=20 mask=url(#m)></rect></svg>",
        );
        let reg = &s.layers[0]
            .mask
            .as_ref()
            .unwrap()
            .region
            .as_ref()
            .unwrap()
            .parts[0]
            .0[0];
        // -10% .. 110% of 10x20 at (10, 10)
        assert_eq!(bounds(reg), (9.0, 8.0, 21.0, 32.0));
    }

    #[test]
    fn bounding_box_units_need_a_box() {
        // a zero-width rect has no box: hidden
        let s = scene(
            "<svg><mask id=m><rect width=20 height=20 fill=white></rect></mask>\
             <line x2=10 stroke=red mask=url(#m)></line></svg>",
        );
        assert!(s.items.is_empty());
    }

    #[test]
    fn only_mask_elements_mask() {
        let s = scene(
            "<svg><rect id=r width=5 height=5></rect>\
             <rect width=20 height=20 mask=url(#r)></rect></svg>",
        );
        assert!(s.layers.is_empty());
        assert_eq!(s.items.len(), 2);
    }

    #[test]
    fn mask_attrs_defaults_and_units() {
        let doc = cs_html::parse_document(
            "<svg width=200 height=100><rect id=r></rect><mask id=a></mask>\
             <mask id=b maskUnits=userSpaceOnUse maskContentUnits=objectBoundingBox x=5 width=50%></mask></svg>",
            false,
        );
        let st = cs_css::ComputedStyle::default();
        let a = mask_attrs(&doc, doc.get_element_by_id("a").unwrap(), &st).unwrap();
        assert_eq!(
            (a.units, a.content_units),
            (Units::ObjectBoundingBox, Units::UserSpaceOnUse)
        );
        let r = a.rect;
        assert!((r.0 + 0.1).abs() < 1e-9 && (r.2 - 1.2).abs() < 1e-9);
        let b = mask_attrs(&doc, doc.get_element_by_id("b").unwrap(), &st).unwrap();
        assert_eq!(b.content_units, Units::ObjectBoundingBox);
        // percentages of the svg's 200x100; y defaults to -10%
        assert_eq!(b.rect, (5.0, -10.0, 100.0, 120.0));
        assert!(mask_attrs(&doc, doc.get_element_by_id("r").unwrap(), &st).is_none());
    }
}
