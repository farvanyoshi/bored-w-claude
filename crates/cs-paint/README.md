# cs-paint: painting fragment trees

`src/lib.rs`: `paint(layout, frame, &PaintOptions)` draws a
`cs_layout::LayoutResult` into an RGBA `Frame` at a device scale and scroll
offset.

`repaint` paints only where the page looks different from the last frame:
it paints the page into a `cs_gfx::Trace` first and then only in the
rectangles that changed. A random test compares it with `paint`. What an
intermediate buffer holds must not depend on the part that is painted, so
such buffers cover `Canvas::whole_clip` and not `Canvas::clip`, and what a
`backdrop-filter` covers is painted wholly or not at all.

It follows the CSS 2 painting order (Appendix E) in simplified form, per
stacking context:
1. backgrounds and borders;
2. negative z-index children;
3. in-flow blocks;
4. floats;
5. inline content;
6. positioned descendants by z-index.

It draws backgrounds (colours, gradients, images), borders and radii,
text with decorations, images (`Raster`), and clipping. All
drawing goes through `cs-gfx`.

**Radii.** `Painter::radii` resolves the horizontal and vertical radii
(`25px/12px`) and scales them together to fit the box. Inner edges (the
padding and content clip, the inner border curve) are the outer radii minus
the adjacent widths, per axis, so unequal widths keep curved corners. A
border of one colour and all-solid sides is a `fill_rounded_ring`
(outer minus inner coverage, whatever the widths). Gradients and
background images are drawn normally, then `Canvas::with_rounded_clip`
(or `begin`/`end_rounded_clip`) puts back the pixels outside the rounded
corners. Not rounded: borders whose sides differ in colour or style,
`overflow: hidden` and `<img>` clipping.

**Decorations and images.** `text-decoration-style` (solid, double, dotted,
dashed, wavy), colour and thickness are carried per line in
`cs_layout::DecoLine` and drawn by `deco_line`. `<img>` follows
`object-fit` and `object-position`.

`opacity` on an HTML element multiplies the colours of what it paints, so
where content inside one translucent element overlaps itself it blends
differently from Chromium. (An element with an effect below is composited
as a group, as SVG groups are.)

**Effects (`src/effects.rs`).** `filter` (every function but `url()`),
`backdrop-filter`, `mix-blend-mode`, `background-blend-mode`, `isolation`,
`clip-path` shapes and reference boxes, and `mask-image`/`mask` with one
layer (a gradient or an image, with `mask-repeat`, `-position` and `-size`,
which is how icon sets draw) make their element a stacking context. Its subtree is painted into
a transparent `cs_gfx::Layer`, filtered, cut by a coverage mask and
composited. A layer covers only the canvas's clip, widened by how far the
filters reach. `backdrop-filter` filters a copy of what is behind the border
box, mirrored at its edges. Each paint has a budget of layer pixels
(`group_budget`: 24 frames, at least 32M) and layers nest at most 24 deep;
past either, elements are painted without their effects. A filter on the
root covers the whole frame. Text mode applies none of this but still hides
what `clip-path` or `filter: opacity(0)` hides. Not done: `url()` filters,
`clip-path: url()` on HTML elements, multi-layer masks (the masked
background is skipped), and clipped-away areas still take clicks.

**Shadows and outlines (`src/shadow.rs`).** `box-shadow` (outer and inset,
offset, blur, spread, several layers with the first on top, following
`border-radius`): the shadow shape is drawn into a coverage mask, blurred
with `cs_gfx::shadow` (a Gaussian of deviation blur/2, as three box
passes), and the box (outer) or everything outside the padding box (inset)
is cut away. The mask covers only the visible part plus the blur's reach;
the deviation is capped at 100 device px. `text-shadow` does the same per
text run (no shadow for list markers, and text decorations are not shadowed).
`outline` (solid, dashed, dotted, double, ...; `auto` is a solid 2px line;
`outline-offset`) is queued while painting and drawn at the end of its
stacking context, above the content, so it never affects layout; it has
square corners even with a `border-radius`.

**SVG (`src/svg_image.rs`).** `draw_scene` draws an inline `<svg>`'s
scene (solid colours and gradients through `Canvas::fill_path`, with clip
paths). `SvgImage` is an SVG file used as an image (`<img>`, CSS
backgrounds, `data:` URLs): parsed with `cs_html::xml`, styled with its own
`<style>` elements (no external resources, no scripts, no `:hover`), with
an intrinsic size from `width`/`height` (absolute lengths), else from the
viewBox ratio at 300px wide, else 300x150. A `Raster` with `svg` set has
that size and no pixels: cs-paint renders it at the device size it is drawn
at (an `<img>`'s object-fit box, a background tile), so it stays sharp at
any zoom; the last four renderings are cached and one is at most 4M pixels
(larger ones are scaled up). Without a `viewBox` the image is stretched
from its own size, as browsers do. Drawing a scene is bounded by
`MAX_SCENE_WORK` (64Mi): each item and clip path costs the visible area of
its bounds plus the rows its edges cross, and items past the budget are
not drawn; a clip path's mask is computed once per draw and shared by the
items it clips (found by the fuzzer: a 15,000-byte document took 15
seconds to draw at 5000x5000, and now takes 70ms). `SceneDraw` walks the
items and their nested `SvgLayer`s: `svg_layer.rs` draws a layer into a
`cs_gfx::Layer` and composites it with its opacity and mask (luminance or
alpha, limited to the mask region; a layer over 16M pixels falls back to
folded opacity without its mask); `svg_paint.rs` fills patterns (a tile
rendered at device resolution, at most 4M pixels, then sampled repeated)
and `<image>` rasters (bilinear, nearest for `pixelated`).

**Transforms.** A transformed box is a stacking context. A pure
translation just offsets its subtree. Any other matrix paints the subtree
(text and images included) into a transparent offscreen buffer, which is
then resampled through the inverse matrix with bilinear filtering. The
buffer covers only the part that can reach the visible area and is capped
(`MAX_OFFSCREEN_PIXELS`, `MAX_OFFSCREEN_SIDE`, and the `cs-mem` budget);
past the cap it is rendered at a lower resolution. Singular, infinite or
huge matrices paint nothing.

**Media controls (`src/media.rs`).** The bar over a `<video>` or `<audio>`
with `controls`: play, time, seek bar, sound. `media_parts` gives the places
of its parts, for hit testing; in text mode they are characters.

**Subtitles (`src/captions.rs`).** Lines on dark ground over the picture,
above the bar, a twentieth of its height large, or as text mode's
characters. Long lines are broken, and captions make way for each other as
WebVTT says.

**Text mode (`src/text_mode.rs`).** `paint_text_mode` leaves text out of
the frame and returns it as `cs_api::TextRun`s. Each character marks one
pixel of the frame, so whatever is painted later hides or tints it as it
would the glyph. Text fields, buttons, checkboxes and list markers become
characters too. A scaled or turned box with text in it is only moved.

**Scroll containers.** The children of a scrolled box are painted moved
by minus its offset (`Fragment::scroll`): in-flow content through the
painter's offset, layers through the offset recorded when they are
collected. Fixed boxes are not moved. A container the user can scroll
and that overflows gets thin overlay scrollbar thumbs (no layout space
is reserved, as with overlay scrollbars).
`cargo test -p cs-paint`.
