# cs-gfx: a small software 2D renderer

A single file, `src/lib.rs`. A `Canvas` draws into a `cs_api::Frame`
(opaque RGBA8):
- solid and alpha-blended rectangles with anti-aliased fractional edges;
- rounded rectangles, CSS borders, linear gradients;
- scaled images: bilinear up, area-averaging down;
- anti-aliased text from `cs-font`.

- `shadow.rs`: `shape_mask` (draw into a one-byte mask), `blur_mask` (three
  box passes close to a Gaussian) and `Canvas::fill_mask` (a colour through
  a mask), the pieces of CSS shadows.

Everything is clipped to a stack of clip rects.

(Resampling for CSS transforms lives in cs-paint's `offscreen`.)

`cargo test -p cs-gfx`

**Polygon fill (`raster.rs`):** `Canvas::fill_polygons` fills closed polygons
(nonzero or even-odd) with exact-area anti-aliasing: each edge adds the
signed area it sweeps to a buffer the size of the clip, and a running sum
per row gives the coverage. A 10x10 whole-pixel square covers exactly 100
pixels. Non-finite points drop their polygon and coordinates are clamped to
±1e6. `Canvas::fill_path` is the SVG fill: the same coverage, coloured by a
`Shader` (a colour, or a function of the pixel centre for gradients), times
the coverage of each clip path (the union of its parts, each with its own
rule). It keeps the frame's alpha (source over), so a frame that starts
transparent ends premultiplied (cs-paint's SVG images use this).
`sample_stops` gives a gradient's colour at an offset (premultiplied
interpolation).
