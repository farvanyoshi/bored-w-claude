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
use cs_dom::{Document, NodeId};

use super::model::{Bounds, MaskAttrs, SvgMask};
use super::transform::Tf;
use super::{Builder, Ctx, SvgLayer};

/// What `Builder::layer_begin` decided for one element.
pub(super) struct LayerPlan {
    /// The opacity the element's own items and children are drawn with.
    pub opacity: f64,
    /// The layer's opacity (1: none needed for opacity).
    pub layer_opacity: f32,
    /// The mask's id, from `mask: url(#id)`.
    pub mask: Option<Arc<str>>,
}

/// The attributes of the `<mask>` `el` (`luminance` from its style).
pub fn mask_attrs(doc: &Document, el: NodeId, style: &ComputedStyle) -> Option<MaskAttrs> {
    let _ = (doc, el, style);
    None
}

impl Builder<'_> {
    /// Before `el` (whose tag is `tag`) draws. The neutral plan multiplies
    /// the opacity into the children, as before.
    pub(super) fn layer_begin(
        &mut self,
        el: NodeId,
        tag: &str,
        style: &ComputedStyle,
        ctx: &Ctx,
    ) -> LayerPlan {
        let _ = (el, tag);
        LayerPlan {
            opacity: ctx.opacity * style.opacity as f64,
            layer_opacity: 1.0,
            mask: None,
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
        let mask = match plan.mask {
            Some(id) => match self.mask(&id, ctm, bbox, depth) {
                Some(Some(m)) => Some(m),
                // a mask that hides everything
                Some(None) => {
                    self.items.truncate(first_item);
                    self.layers.retain(|l| l.end <= first_item);
                    return;
                }
                None => None,
            },
            None => None,
        };
        if plan.layer_opacity < 1.0 || mask.is_some() {
            self.layers.push(SvgLayer {
                start: first_item,
                end: self.items.len(),
                opacity: plan.layer_opacity.clamp(0.0, 1.0),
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
        let _ = (id, ctm, bbox, depth);
        None
    }
}
