//! Markers: `marker-start`, `marker-mid`, `marker-end` on `path`, `line`,
//! `polyline` and `polygon` (SVG 2 §11.6). Work package 3.
//!
//! [`vertices`] finds the marker positions and `auto` angles of a path;
//! `Builder::markers` draws each marker's content there, like a `use`
//! of the `<marker>` with its own viewport (the items go into the scene
//! after the shape's fill and stroke).

use cs_css::ComputedStyle;
use cs_dom::{Document, NodeId};

use super::model::{MarkerAttrs, MarkerVertex};
use super::path::Seg;
use super::transform::Tf;
use super::Builder;

/// The marker vertices of a path, in order: the start of the first
/// subpath, every other vertex as `Mid`, the end of the last as `End`.
pub fn vertices(segs: &[Seg]) -> Vec<MarkerVertex> {
    let _ = segs;
    Vec::new()
}

/// The segments of a marker-taking shape (`path`, `line`, `polyline`,
/// `polygon`) as written, before flattening; `None` for other elements.
pub fn segments(doc: &Document, el: NodeId, vp: (f64, f64), font: f64) -> Option<Vec<Seg>> {
    let _ = (doc, el, vp, font);
    None
}

/// The attributes of the `<marker>` `el`.
pub fn attrs(doc: &Document, el: NodeId, style: &ComputedStyle) -> Option<MarkerAttrs> {
    let _ = (doc, el, style);
    None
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
        let _ = (el, tag, style, ctm, opacity, vp, depth);
    }
}
