//! `<pattern>` paint servers (SVG 2 §14.3, "Patterns"). Work package 1.
//!
//! [`attrs`] reads a pattern's attributes through its `href` templates;
//! `Builder::pattern_paint` builds one tile's content as a scene (with
//! the builder's own element walk, so shapes, text, gradients and nested
//! patterns work inside it) and returns [`SvgFill::Pattern`]. The painter
//! (`cs_paint::svg_paint::fill_pattern`) renders and repeats the tile.

use cs_dom::{Document, NodeId};

use super::model::{Bounds, PatternAttrs};
use super::transform::Tf;
use super::{Builder, SvgFill};

/// The attributes of the `<pattern>` `el`, following `href` templates
/// (`lookup` finds an element by id); `None` if `el` is not a pattern.
pub fn attrs(
    doc: &Document,
    el: NodeId,
    lookup: &dyn Fn(&str) -> Option<NodeId>,
) -> Option<PatternAttrs> {
    let _ = (doc, el, lookup);
    None
}

impl Builder<'_> {
    /// The paint `url(#id)` gives when `id` names `target`, for an element
    /// whose fill bounding box is `bbox` (user space) drawn with `ctm`;
    /// `alpha` is the fill or stroke opacity times the group opacity.
    ///
    /// `None`: `target` is not a pattern (the caller tries the fallback).
    /// `Some(None)`: a pattern that paints nothing (no content, an empty
    /// tile, or `objectBoundingBox` units on an empty box).
    pub(super) fn pattern_paint(
        &mut self,
        target: NodeId,
        bbox: Option<Bounds>,
        ctm: Tf,
        alpha: f64,
    ) -> Option<Option<SvgFill>> {
        let _ = (target, bbox, ctm, alpha);
        None
    }
}
