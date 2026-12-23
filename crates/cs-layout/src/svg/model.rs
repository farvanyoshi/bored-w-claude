//! Data shared by the SVG features built on the scene (patterns, `<image>`,
//! masks, group opacity, markers): what the scene carries to the painter,
//! and the parsed attributes of the elements that define them. The parsers
//! live in each feature's module ([`super::pattern`], [`super::image`],
//! [`super::group`], [`super::marker`]); these types are shared, so a
//! change here touches every feature (see `docs/svg2-plan.md`).

use std::sync::Arc;

use cs_dom::NodeId;
use cs_font::GlyphBitmap;

use super::transform::Tf;
use super::{SvgClip, SvgScene};

/// (min-x, min-y, max-x, max-y), or for a `viewBox` (x, y, width, height).
pub type Bounds = (f64, f64, f64, f64);

/// A pattern as a paint ([`super::SvgFill::Pattern`]).
#[derive(Clone, Debug)]
pub struct SvgPattern {
    /// The tile in pattern space: x, y, width, height (both > 0).
    pub tile: Bounds,
    /// Pattern space to the content box (CSS px): the element's CTM, then
    /// the bounding box for `objectBoundingBox` units, then
    /// `patternTransform`.
    pub tf: Tf,
    /// One tile's content in pattern space (its `viewBox` or
    /// `patternContentUnits` already applied), drawn clipped to `tile` and
    /// repeated. `width`/`height` are the tile's size.
    pub content: SvgScene,
}

/// Where the pixels of an [`SvgImageRef`] are.
#[derive(Clone, Debug)]
pub enum SvgPixels {
    /// The raster the page fetched for this `<image>` (cs-paint's `images`
    /// callback).
    Element(NodeId),
    /// A colour glyph, in text of this colour.
    Glyph(Arc<GlyphBitmap>, [u8; 3]),
}

/// An `<image>` or a colour glyph as a paint ([`super::SvgFill::Image`]): the item's polygon
/// is the viewport rectangle; the painter maps the raster into it.
#[derive(Clone, Debug)]
pub struct SvgImageRef {
    pub pixels: SvgPixels,
    /// The viewport (`x`, `y`, `width`, `height`) in user space.
    pub viewport: Bounds,
    /// `preserveAspectRatio`, as written (`viewbox_transform` parses it).
    pub par: Arc<str>,
    /// User space to the content box.
    pub tf: Tf,
    /// Opacity to multiply in (`opacity` of the element and its groups).
    pub opacity: f32,
    /// `image-rendering: pixelated`/`crisp-edges`: nearest neighbour.
    pub pixelated: bool,
}

/// A range of [`SvgScene::items`] composited as one group: drawn into an
/// offscreen layer, then onto what is below with `opacity` and `mask`.
/// Layers nest: [`SvgScene::layers`] is sorted by `start`, then by `end`
/// descending, so an enclosing layer comes before the layers it holds.
#[derive(Clone, Debug)]
pub struct SvgLayer {
    /// Items `start..end`.
    pub start: usize,
    pub end: usize,
    /// Group opacity, 0 to 1.
    pub opacity: f32,
    pub mask: Option<Arc<SvgMask>>,
}

/// A `<mask>` applied to a layer.
#[derive(Clone, Debug)]
pub struct SvgMask {
    /// The mask's content in the content box's space (its width and height
    /// are the content box's).
    pub content: SvgScene,
    /// `mask-type: luminance` (the default): the mask value is the
    /// luminance times alpha; `alpha`: alpha alone.
    pub luminance: bool,
    /// The mask region (`x`/`y`/`width`/`height`) as a polygon in the
    /// content box's space: nothing outside it shows.
    pub region: Option<Arc<SvgClip>>,
}

/// `patternUnits`, `maskUnits`, `markerUnits`-like unit systems.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Units {
    #[default]
    UserSpaceOnUse,
    ObjectBoundingBox,
}

/// The attributes of a `<pattern>`, after following its `href` templates.
#[derive(Clone, Debug)]
pub struct PatternAttrs {
    /// `patternUnits` (default `objectBoundingBox`).
    pub units: Units,
    /// `patternContentUnits` (default `userSpaceOnUse`).
    pub content_units: Units,
    /// `patternTransform` (identity when absent).
    pub transform: Tf,
    /// `x`, `y`, `width`, `height` in `units` (fractions for
    /// `objectBoundingBox`).
    pub rect: Bounds,
    pub view_box: Option<Bounds>,
    pub par: Arc<str>,
    /// The element whose children are the content (the first in the
    /// `href` chain that has element children).
    pub content: Option<NodeId>,
}

/// The attributes of a `<mask>`.
#[derive(Clone, Debug)]
pub struct MaskAttrs {
    /// `maskUnits` (default `objectBoundingBox`).
    pub units: Units,
    /// `maskContentUnits` (default `userSpaceOnUse`).
    pub content_units: Units,
    /// `x`, `y`, `width`, `height` in `units`; default -10%, -10%, 120%,
    /// 120%.
    pub rect: Bounds,
    /// From `mask-type` (the computed style).
    pub luminance: bool,
}

/// `orient` of a `<marker>`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Orient {
    /// Degrees (the default, 0).
    Angle(f64),
    Auto,
    AutoStartReverse,
}

/// The attributes of a `<marker>`.
#[derive(Clone, Debug)]
pub struct MarkerAttrs {
    /// `markerUnits`: `strokeWidth` (the default) scales by the stroke
    /// width.
    pub stroke_width_units: bool,
    pub ref_x: f64,
    pub ref_y: f64,
    /// `markerWidth`/`markerHeight` (default 3).
    pub width: f64,
    pub height: f64,
    pub orient: Orient,
    pub view_box: Option<Bounds>,
    pub par: Arc<str>,
}

/// Where a marker goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkerKind {
    Start,
    Mid,
    End,
}

/// A vertex of a path that takes a marker, in user space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MarkerVertex {
    pub x: f64,
    pub y: f64,
    /// The `auto` angle in degrees (the bisector of the incoming and
    /// outgoing directions, SVG 2 §11.6.2).
    pub angle: f64,
    pub kind: MarkerKind,
}

/// The attributes of an `<image>`.
#[derive(Clone, Debug)]
pub struct ImageAttrs {
    /// `x`, `y`, `width`, `height` in user space (`auto` sizes resolved
    /// later from the raster: `None`).
    pub x: f64,
    pub y: f64,
    pub width: Option<f64>,
    pub height: Option<f64>,
    pub par: Arc<str>,
    pub href: Arc<str>,
}
