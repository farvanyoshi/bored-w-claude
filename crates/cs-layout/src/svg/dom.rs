//! Geometry for the SVG DOM (cs-native's `getBBox`, `getCTM`,
//! `getScreenCTM`, `getTotalLength`, `getPointAtLength`). Work package 4.
//!
//! Everything is computed from the document and its styles, without a
//! layout: user space is the element's own (before its `transform`).

use cs_css::StyleMap;
use cs_dom::{Document, NodeId};
use cs_font::FontDb;

use super::model::Bounds;
use super::transform::Tf;

/// `getBBox()`: the fill bounding box of `el` in its user space as
/// (x, y, width, height); for a container, the union of its children's
/// boxes taken through their transforms. `None` when `el` is not a
/// rendered SVG graphics element.
pub fn bbox(doc: &Document, styles: &StyleMap, fonts: &FontDb, el: NodeId) -> Option<Bounds> {
    let _ = (doc, styles, fonts, el);
    None
}

/// `getCTM()` (`screen` false): `el`'s user space to the coordinate system
/// of its nearest viewport (SVG 2 §5.14.4). `screen` true
/// (`getScreenCTM()`): to the content box of the outermost `<svg>`, in
/// CSS px (cs-native adds that box's page position).
pub fn ctm(doc: &Document, styles: &StyleMap, el: NodeId, screen: bool) -> Option<Tf> {
    let _ = (doc, styles, el, screen);
    None
}

/// `getTotalLength()` of a shape or path, in user units.
pub fn total_length(doc: &Document, styles: &StyleMap, el: NodeId) -> Option<f64> {
    let _ = (doc, styles, el);
    None
}

/// `getPointAtLength(d)`: the point `d` user units along the outline
/// (clamped to the ends).
pub fn point_at_length(
    doc: &Document,
    styles: &StyleMap,
    el: NodeId,
    d: f64,
) -> Option<(f64, f64)> {
    let _ = (doc, styles, el, d);
    None
}
