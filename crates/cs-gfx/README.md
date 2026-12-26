# cs-gfx: a small software 2D renderer

`src/lib.rs`: a `Canvas` draws into a `cs_api::Frame`
(RGBA8, opaque for a page, premultiplied for a layer):
- solid and alpha-blended rectangles with anti-aliased fractional edges;
- rounded rectangles, CSS borders, linear gradients;
- scaled images: bilinear up, area-averaging down;
- anti-aliased text from `cs-font`.

- `shadow.rs`: `shape_mask` (draw into a one-byte mask), `blur_mask` (three
  box passes close to a Gaussian) and `Canvas::fill_mask` (a colour through
  a mask), the pieces of CSS shadows.

Everything is clipped to a stack of clip rects.

- `layer.rs`: a transparent `Layer`, composited with an opacity, a mask and
  a blend mode (`canvas2d::BlendOp`), or swapped in for the pixels under it.
- `trace.rs`: `Canvas::tracing` draws nothing but sums up what would be
  drawn, by 32-pixel tile, and `Trace::changes` tells where two frames
  differ. New drawing code must call `Canvas::note` with everything its
  pixels depend on, or `Canvas::lose` if it can't. A layer has a trace of
  its own, which `Canvas::note_layer` takes in.
- `filter.rs`: the CSS filter functions over a layer. A blur is three box
  passes, on a copy up to 8 times smaller when it is wide, with its
  deviation capped at 100 device px.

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

**The 2D canvas (`canvas2d.rs`, `canvas2d_paint.rs`)** has a compositor of
its own, since its bitmap starts transparent and keeps its alpha. `Pixmap`
holds premultiplied RGBA8. `Pixmap::composite` puts a `Paint` (a colour, a
gradient or a sampled image, asked for a row at a time) through a `Cover` (a
shape's coverage) and a `Clip`, with one of the 26 `BlendOp`s. A shape is
rasterized only inside the clip, with the covered columns of each row, so the
cost follows what shows and not the coordinates; one that would take more
than `MAX_SHAPE_WORK` is not drawn. Whole-pixel rectangles and unscaled images take
short cuts. A shrunk image is averaged over up to 8x8 samples per pixel,
fewer when it covers a very large area.
