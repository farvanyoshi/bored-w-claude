//! SVG paints drawn from other pixels: `<pattern>` tiles and `<image>`
//! rasters. Work package 1.
//!
//! Each fills `polys` (device pixels, already clipped by `clips`) through
//! [`Canvas::fill_path`] with a [`cs_gfx::Shader::Function`] and returns
//! the raster work it spent beyond the fill itself (a tile's rendering),
//! which the caller adds to the scene's budget.

use cs_gfx::raster::Mask;
use cs_gfx::{Canvas, FillRule};
use cs_layout::svg::{SvgImageRef, SvgPattern};

use crate::svg_image::{DevPolys, SceneDraw};
use crate::Raster;

/// Fill `polys` with the pattern `p`: render one tile of `p.content` at the
/// device resolution of `d` (through `p.tf`) into a [`cs_gfx::Layer`],
/// then sample it, repeated, for each pixel.
///
/// Neutral version: draws nothing.
pub fn fill_pattern(
    d: &SceneDraw,
    canvas: &mut Canvas,
    polys: &DevPolys,
    rule: FillRule,
    p: &SvgPattern,
    clips: &[&Mask],
) -> u64 {
    let _ = (d, canvas, polys, rule, p, clips);
    0
}

/// Fill `polys` (the `<image>` viewport) with `raster` placed by
/// `img.par` in `img.viewport`, through `img.tf`. `None` (not loaded, or
/// an SVG image with no fetching): nothing.
///
/// Neutral version: draws nothing.
pub fn fill_image(
    d: &SceneDraw,
    canvas: &mut Canvas,
    polys: &DevPolys,
    rule: FillRule,
    img: &SvgImageRef,
    raster: Option<&Raster>,
    clips: &[&Mask],
) -> u64 {
    let _ = (d, canvas, polys, rule, img, raster, clips);
    0
}
