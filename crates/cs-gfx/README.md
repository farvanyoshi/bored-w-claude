# cs-gfx: a small software 2D renderer

A single file, `src/lib.rs`. A `Canvas` draws into a `cs_api::Frame`
(opaque RGBA8):
- solid and alpha-blended rectangles with anti-aliased fractional edges;
- rounded rectangles, CSS borders, linear gradients;
- scaled images: bilinear up, area-averaging down;
- anti-aliased text from `cs-font`.

Everything is clipped to a stack of clip rects.

**Needed next** (HANDOFF.md §4.6):
- general path filling and stroking for SVG;
- affine-transformed image resampling for CSS transforms.

**Formatting:** this crate is not rustfmt-formatted. Don't run `cargo fmt`
on it as part of a feature change.

`cargo test -p cs-gfx`
