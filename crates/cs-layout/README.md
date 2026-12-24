# cs-layout: CSS layout from scratch

`layout(...)` turns a DOM and its `StyleMap` into a `LayoutResult`: a tree
of positioned `Fragment`s in CSS px.

| File | Contents |
|---|---|
| `src/boxes.rs` | box tree: anonymous boxes, `display: contents`, generated content, replaced elements (images; a canvas is one the size of its bitmap; iframes are empty boxes for now; `<svg>` see below), list markers (`inside_marker`: text, or an empty inline box the shape is drawn in) |
| `src/block.rs` | block formatting: widths/heights, margin collapsing, floats and clearance, relative/absolute/fixed positioning, the empty-block memo |
| `src/inline.rs` | inline formatting: white-space, line breaking (rules in `cs_font::linebreak`; `break-spaces` is laid out as `pre-wrap`), line boxes, `vertical-align`, `text-align`; with `line-height: normal`, lines grow for the fallback fonts in them |
| `src/flex.rs` | flexbox |
| `src/sticky.rs` | `position: sticky`: layout leaves the box in place, `update` moves it (and what is in it) for the current scroll offsets |
| `src/multicol.rs` | multi-column layout: the content is laid out as one tall column, then cut where breaks are allowed (`break-*`, `column-fill`, `column-span: all`, `column-rule`, orphans and widows of 2); at most 1,000 columns per row |
| `src/inline/bidi.rs` | text of both directions: a level for each part of a paragraph, and the order the pieces of a line show in (boxes come apart where they must) |
| `src/ellipsis.rs` | `text-overflow: ellipsis` and `-webkit-line-clamp`: hides the end of a laid-out line and adds the "…" |
| `src/grid.rs` | CSS grid: explicit grid (auto-fill/auto-fit, named lines, areas), placement and auto-placement (row/column, dense), the track sizing algorithm (fixed, %, `fr`, `auto`, `min-content`, `max-content`, `minmax()`, `fit-content()`, spanning items), subgrid, item and content alignment |
| `src/stats.rs` | thread-local work counters for the benchmarks: boxes built, fragments produced (`cs-bench`) |
| `src/table.rs` | tables: grid, column widths, captions outside the border box, the collapsing border model (resolved at box build; known gap: column and column-group borders are ignored) |
| `src/intrinsic.rs` | min-/max-content widths |
| `src/reuse.rs` | laying out again after a small change: which boxes and fragments of the last layout are used again |
| `src/fragment.rs` | `Fragment` (incl. clipping for `overflow != visible`) and `hit_test` |
| `src/tests.rs`, `src/grid_tests.rs`, `src/flow_tests.rs` | layout tests with numeric assertions |
| `src/reuse_tests.rs` | random pages and changes: `relayout` must give what `layout` does (`ROUNDS=100000 FIRST=1` for a long run) |

**Two phases:**
1. Normal flow produces fragments relative to their parent; absolutely
   positioned boxes leave a placeholder.
2. Positioned boxes are then laid out against their containing block and
   swapped in for their placeholders.

**Laying out again** (`relayout`): a `LayoutResult` keeps its box tree. Given
the elements that changed, only their boxes and those of their ancestors are
built again. `block::layout_box` is the one place a result is used again: a
kept box laid out under the same constraints gets its old fragment, moved
into the new tree. So `layout_box` may depend only on the box, `Constraints`
and what `reuse::key` checks. Code that changes a fragment's children after
`layout_box` returned must call `reuse::open` first and set `memo` to 0.

**Text mode:** with `FontDb::on_grid` fonts a line is one terminal row
high, whatever the font size (`inline::line_height`; more only where a
large `line-height` centres the text), and letter spacing, word spacing
and justification are ignored, so characters stay on the cell grid.

**Quirks mode** (pages without a modern doctype): percentage heights see
through boxes of automatic height, `html` and `body` fill the window, and a
line without text of its own is only as high as what is in it (the last
also in limited quirks mode, but not in text mode).

**Replaced boxes:** percentage heights are also resolved while widths are
sized from content (`Ctx::basis`), so a logo with `height: 100%` gives its
link the right width. A picture whose width or `max-width` is a percentage
asks for no width of its own (`intrinsic::gives_way`), and an `<svg>` with
only a `viewBox` is as wide as there is room.

**Form controls and fieldsets:** controls are replaced boxes sized like
Chromium's (`block.rs` `control_size`: text input `size`, textarea
`cols`/`rows`, select = widest option, checkbox/radio 13px on the baseline,
`<progress>`, colour 50x27, range 129x16, `<meter>` 5em x 1em; `Control::Color`, `Range` and `Meter` carry the swatch, thumb fraction and meter region for cs-paint); a fieldset's first in-flow `<legend>` is kept in `LBox::legend`
and laid out over the top border (`Fragment::border_top_inset`, `border_gap`).

**SVG (`src/svg/`, A4-W6 and stage 6):** an `<svg>` is a replaced box whose
fragment (`FragKind::Svg`) carries a scene: polygons with a paint (a colour
or a gradient) and the clip paths that apply, in CSS px from the content
box, built at layout time from the subtree and the computed SVG properties
(CSS and presentation attributes, inherited). Each element with geometry
also gets a `FragKind::SvgShape` child that paints nothing and holds its
box, which is what Chromium's `getBoundingClientRect` gives: the fill
bounding box (no stroke) taken through the element's transform, and for a
`<g>` the union of its children (content drawn through a `use` has a box
only for the `use`).

| file | what |
|---|---|
| `svg/mod.rs` | the scene builder (ids are looked up in a map built once per document version, shared by every `<svg>` of a layout): viewports (`viewBox`, `preserveAspectRatio`, nested `svg`, `symbol`), `g`/`a`/`switch`, shapes, `use` (any element; `symbol` and `svg` get the `use`'s size; the copy re-inherits the SVG properties from the `use`, see `reinherit`), paint resolution, strokes and dashes, `clip-path` |
| `svg/path.rs` | `d` parsing (every command, both cases, the error rule) and flattening of curves and arcs |
| `svg/stroke.rs` | strokes as polygons (a quad per segment, wedge joins, cap polygons; one winding, so nonzero unions them) and `dash` (the dash pattern cuts subpaths into open ones) |
| `svg/server.rs` | `linearGradient`/`radialGradient`: `href` templates, units, `gradientTransform`, `spreadMethod`, the focal point; `offset_at` and `spread` for painting |
| `svg/text.rs` | `text`/`tspan`: white space, `x`/`y`/`dx`/`dy` lists, `text-anchor` per chunk, `letter-`/`word-spacing`, glyph outlines from cs-font as paths |
| `svg/transform.rs` | the affine `Tf`, `transform` lists, the viewBox map |
| `svg/model.rs` | data shared by the part 2 features: `SvgPattern`, `SvgImageRef`, `SvgLayer`, `SvgMask`, the parsed attributes of `pattern`/`mask`/`marker`/`image` |
| `svg/pattern.rs` | `<pattern>` paint servers: `href` templates (attributes and children), both unit systems, `patternContentUnits`, `viewBox`, `patternTransform`; one tile's content built as a scene of its own (`Builder::sub_scene`), nested patterns included |
| `svg/image.rs` | `<image>`: `href`/`xlink:href` (cs-native fetches it, `href_of`), `x`/`y`/`width`/`height` with `auto` sizes, `preserveAspectRatio`, `image-rendering`; an item whose polygon is the viewport, painted from the raster |
| `svg/group.rs` | group compositing: `opacity` below 1 on an element that draws more than one item makes an `SvgLayer` (one item: folded into its colour); `mask` (`maskUnits`, `maskContentUnits`, the mask region, `mask-type`) |
| `svg/marker.rs` | markers: vertices and `auto` angles (SVG 2 §11.6.2, closed subpaths), `orient` (angle, `auto`, `auto-start-reverse`), `markerUnits`, `refX`/`refY`, `viewBox`, clipped to the marker viewport unless `overflow` is visible; at most 20,000 per shape |
| `svg/dom.rs` | SVG DOM geometry without a layout: `bbox` (getBBox), `ctm` (getCTM/getScreenCTM), `total_length`, `point_at_length` |
| `svg/tests.rs` | scenes of small SVGs against hand-worked values |

Paint: `fill`, `stroke` (`none`, colours, `currentColor`, `url(#id)` with
a fallback), `fill-opacity`, `stroke-opacity`, `fill-rule`, `stroke-width`,
`-linejoin`, `-linecap`, `-miterlimit`, `-dasharray`, `-dashoffset`,
`opacity` (a group drawn offscreen and composited when the element draws
more than one item, else multiplied into the colour), patterns, `<image>`,
masks and markers (see the table). A gradient with one stop,
a zero-length vector or a zero radius paints its last colour; with no stops,
or in `objectBoundingBox` units on an empty box, nothing. `clipPath`:
`clipPathUnits`, the clip path's `transform`, `clip-rule` per child, `use`
and `text` children, `clip-path` on the clip path itself (intersected); a
missing reference clips nothing, an empty or self-referencing clip path
hides the element. SVG elements inside a `display: none` SVG element (a
sprite sheet) are styled for `use` (`StyleMap::get_svg`). Not drawn:
filters, `foreignObject`, `textPath`, `clip-path` on a child of a clip
path, CSS basic shapes in `clip-path`, a mask's own `mask` and
`transform`, an SVG file as an `<image>` raster.

Page data is bounded: 100,000 path segments, 500,000 flattened points per
shape, 2,000,000 per svg (once they are spent, later shapes are not even
parsed, and a shape's geometry is computed once per build however many
`use`s draw it), 20,000 elements (those drawn through `use` included, so
nested references cannot multiply the work; reference cycles draw
nothing), depth 64, 8 clip paths per item, 10,000 characters per
`text`, 16 gradient templates, 256 stops, at most 100 pieces per curve and
256 per arc; non-finite numbers are rejected and coordinates clamped to
±1e6. cs-paint fills the polygons with `cs_gfx::Canvas::fill_path`,
clipped to the content box (`svg:not(:root)` is `overflow: hidden`).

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

**Sticky boxes.** `LayoutResult::set_page_scroll` and `apply_scroll` move
them, so painting, hit testing and `element_boxes` see them where they show.
Like Chromium, the insets count from inside the scroll container's padding, a
grid item is held by its grid (not its area), and a table row, row group or
cell by its table. A sticky inline box that wraps moves line by line.

**Columns.** Because the content is laid out before it is cut, a float still
shortens the lines that move to the next column, a multi-column box inside
another one is not cut itself, and an absolutely positioned box is not cut.

**Subgrid.** Its items are placed and sized as the parent's: columns through
`grid::col_spans`; for rows it is laid out once to measure its items and again
when the parent's rows are known. Subgrids nested more than 16 deep get their
own tracks.

**Nested flex boxes and grids** measure an item, then may lay it out again at
its final size. `block::measure_item` keeps the sizes, so nesting does not
repeat the work at every level.

**Missing (M9; plan in HANDOFF.md §4.6):**
- grid: baseline alignment (treated as start), grid areas as
  containing blocks of absolutely positioned children;
- flex and grid: aligning absolutely positioned children without offsets
  (they go where lines start);
- Arabic letters don't join across inline boxes;
- the rest of SVG (see above): filters, `textPath`, `foreignObject`.

`cargo test -p cs-layout`
