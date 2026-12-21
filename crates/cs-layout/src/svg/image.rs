//! The `<image>` element (SVG 2 §12.3). Work package 1.
//!
//! Layout adds one item per `<image>`: the viewport rectangle as a polygon,
//! painted with [`SvgFill::Image`](crate::svg::SvgFill::Image); the painter
//! (`cs_paint::svg_paint::fill_image`) maps the raster into it with
//! `preserveAspectRatio`. cs-native fetches the raster: it asks
//! [`href_of`] for every SVG element and stores the result under the
//! element's node, as for `<img>`.

use cs_css::ComputedStyle;
use cs_dom::{Document, NodeId};

use super::model::{Bounds, ImageAttrs};
use super::transform::Tf;
use super::Builder;

/// The URL to fetch for `el` when it is an SVG `<image>` with an `href`
/// (or `xlink:href`); `None` for anything else.
pub fn href_of(doc: &Document, el: NodeId) -> Option<&str> {
    let _ = (doc, el);
    None
}

/// The attributes of the `<image>` `el`, lengths resolved against the
/// viewport `vp` and the font size in `style`.
pub fn attrs(
    doc: &Document,
    el: NodeId,
    style: &ComputedStyle,
    vp: (f64, f64),
) -> Option<ImageAttrs> {
    let _ = (doc, el, style, vp);
    None
}

impl Builder<'_> {
    /// Draw the `<image>` `el`: push its item; its bounds in user space
    /// (the viewport rectangle), `None` when it has no size.
    pub(super) fn image(
        &mut self,
        el: NodeId,
        style: &ComputedStyle,
        ctm: Tf,
        opacity: f64,
        vp: (f64, f64),
    ) -> Option<Bounds> {
        let _ = (el, style, ctm, opacity, vp);
        None
    }
}
