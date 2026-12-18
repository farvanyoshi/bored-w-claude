# cs-gfx: a small software 2D renderer

A single file, `src/lib.rs`. A `Canvas` draws into a `cs_api::Frame`
(opaque RGBA8):
- solid and alpha-blended rectangles with anti-aliased fractional edges;
- rounded rectangles, CSS borders, linear gradients;
- scaled images: bilinear up, area-averaging down;
- anti-aliased text from `cs-font`.

Everything is clipped to a stack of clip rects.

**Needed next** (HANDOFF.md §4.6):
- general path filling and stroking for SVG.

(Resampling for CSS transforms lives in cs-paint's `offscreen`.)

`cargo test -p cs-gfx`

**Polygon fill (`raster.rs`):** `Canvas::fill_polygons` fills closed polygons
(nonzero or even-odd) with exact-area anti-aliasing: each edge adds the
signed area it sweeps to a buffer the size of the clip, and a running sum
per row gives the coverage. A 10x10 whole-pixel square covers exactly 100
pixels. Non-finite points drop their polygon and coordinates are clamped to
±1e6. Used for SVG.
