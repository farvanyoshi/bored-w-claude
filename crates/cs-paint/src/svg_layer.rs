//! SVG group compositing: a [`cs_layout::svg::SvgLayer`] (group opacity,
//! `<mask>`) drawn offscreen and composited. Work package 2.
//!
//! The real version draws the layer's items into a [`cs_gfx::Layer`] over
//! the canvas clip (with [`SceneDraw::shifted`]), turns the mask's content
//! into a coverage mask (luminance or alpha, [`mask_value`]) limited to the
//! mask region, and composites with [`Canvas::composite`].

use cs_gfx::Canvas;

use crate::svg_image::SceneDraw;

/// Draw layer `li` of `d.scene` (its items `start..end`, and the layers
/// nested in it, which follow it in `scene.layers`).
///
/// Neutral version: the items are drawn directly with the layer's opacity
/// multiplied into their colours, and the mask is ignored.
pub fn draw_layer(d: &mut SceneDraw, canvas: &mut Canvas, li: usize) {
    let Some(l) = d.scene.layers.get(li) else {
        return;
    };
    let (start, end, opacity) = (l.start, l.end, l.opacity);
    let saved = d.alpha;
    d.alpha *= opacity;
    d.draw_range(canvas, start, end, li + 1);
    d.alpha = saved;
}

/// The mask value of a premultiplied mask pixel: for `luminance`, the
/// luminance of CSS Masking §7.2 (0.2125 R + 0.7154 G + 0.0721 B, in sRGB
/// as browsers do; premultiplied, so it is already times alpha); else
/// alpha.
///
/// Neutral version: fully covering.
pub fn mask_value(px: [u8; 4], luminance: bool) -> u8 {
    let _ = (px, luminance);
    255
}
