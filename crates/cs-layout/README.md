# cs-layout: CSS layout from scratch

`layout(...)` turns a DOM and its `StyleMap` into a `LayoutResult`: a tree
of positioned `Fragment`s in CSS px.

| File | Contents |
|---|---|
| `src/boxes.rs` | box tree: anonymous boxes, `display: contents`, generated content, replaced elements (images; iframe/canvas are empty boxes for now; `<svg>` see below), list markers |
| `src/block.rs` | block formatting: widths/heights, margin collapsing, floats and clearance, relative/absolute/fixed positioning, the empty-block memo |
| `src/inline.rs` | inline formatting: white-space, line breaking, line boxes, `vertical-align`, `text-align` |
| `src/flex.rs` | flexbox |
| `src/grid.rs` | CSS grid: explicit grid (auto-fill/auto-fit, named lines, areas), placement and auto-placement (row/column, dense), the track sizing algorithm (fixed, %, `fr`, `auto`, `min-content`, `max-content`, `minmax()`, `fit-content()`, spanning items), item and content alignment |
| `src/stats.rs` | thread-local work counters for the benchmarks: boxes built, fragments produced (`cs-bench`) |
| `src/table.rs` | tables: grid, column widths, captions outside the border box, the collapsing border model (resolved at box build; known gap: column and column-group borders are ignored) |
| `src/intrinsic.rs` | min-/max-content widths |
| `src/fragment.rs` | `Fragment` (incl. clipping for `overflow != visible`) and `hit_test` |
| `src/tests.rs`, `src/grid_tests.rs` | layout tests with numeric assertions |

**Two phases:**
1. Normal flow produces fragments relative to their parent; absolutely
   positioned boxes leave a placeholder.
2. Positioned boxes are then laid out against their containing block and
   swapped in for their placeholders.

**Form controls and fieldsets:** controls are replaced boxes sized like
Chromium's (`block.rs` `control_size`: text input `size`, textarea
`cols`/`rows`, select = widest option, checkbox/radio 13px on the baseline,
`<progress>`); a fieldset's first in-flow `<legend>` is kept in `LBox::legend`
and laid out over the top border (`Fragment::border_top_inset`, `border_gap`).

**SVG subset (`src/svg/`, A4-W6):** an `<svg>` is a replaced box whose
fragment (`FragKind::Svg`) carries a scene: polygons with a colour, in CSS
px from the content box, built at layout time from the subtree and the
computed `fill`/`stroke` properties (CSS and presentation attributes,
inherited). Each element with geometry also gets a `FragKind::SvgShape`
child that paints nothing and holds its box, which is what Chromium's
`getBoundingClientRect` gives: the fill bounding box (no stroke) taken
through the element's transform, and for a `<g>` the union of its children.
Supported: `viewBox` with `preserveAspectRatio`, `rect` (`rx`/`ry`),
`circle`, `ellipse`, `line`, `polyline`, `polygon`, `path` (M L H V C S Q T
A Z in both cases; curves and arcs flattened), `g`, `a`, nested `svg`,
`transform` lists, `fill`, `fill-opacity`, `fill-rule`, `stroke`,
`stroke-width`, `-opacity`, `-linejoin`, `-linecap`, `-miterlimit`,
`opacity` (multiplied into the colours, so a translucent group with
overlapping children differs from a real group). Strokes are polygons (a quad
per segment, wedge joins, cap polygons). Not drawn and without a box: text,
`use`/`defs`/`symbol`, gradients and patterns (a `url()` paint is its
fallback colour or none), clipPath, masks, filters, markers, dashes. Page
data is bounded: 100,000 path segments, 500,000 flattened points per shape,
2,000,000 per svg, 20,000 elements, depth 64, at most 100 pieces per curve
and 256 per arc; non-finite numbers are rejected and coordinates clamped to
±1e6. cs-paint fills the polygons with `cs_gfx::raster` (signed-area
coverage accumulation), clipped to the content box (`svg:not(:root)` is
`overflow: hidden`).

**CSS transforms** don't change layout. `Fragment::transform` gives a
box's matrix in its parent's coordinates (`Xf::Degenerate` for singular,
non-finite or huge ones). A transformed box is a positioned layer and the
containing block of its absolute and fixed descendants. Its transformed
bounds count toward the parent's overflow (and so the document's scroll
size), `hit_test` maps points back through the inverse matrix, and
`element_boxes` reports transformed bounds, as `getBoundingClientRect`
does.

**Scroll containers.** A fragment that clips (`overflow` other than
`visible`/`clip`) is a scroll container: `Fragment::max_scroll` is how far
its scrollable overflow (its padding box and its descendants' overflow)
reaches past the padding box. The embedder keeps the offsets and copies
them in with `LayoutResult::apply_scroll`; `hit_test` and `element_boxes`
then see the children where they are shown. `scroll_info` reports one
container's offset, range and whether the user may scroll it.

**Missing (M9; plan in HANDOFF.md §4.6):**
- grid: subgrid, baseline alignment (treated as start), grid areas as
  containing blocks of absolutely positioned children;
- the rest of SVG (see above).

`cargo test -p cs-layout`
