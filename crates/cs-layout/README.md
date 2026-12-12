# cs-layout: CSS layout from scratch

`layout(...)` turns a DOM and its `StyleMap` into a `LayoutResult`: a tree
of positioned `Fragment`s in CSS px.

| File | Contents |
|---|---|
| `src/boxes.rs` | box tree: anonymous boxes, `display: contents`, generated content, replaced elements (images; SVG/iframe/canvas are empty boxes for now), list markers |
| `src/block.rs` | block formatting: widths/heights, margin collapsing, floats and clearance, relative/absolute/fixed positioning, the empty-block memo |
| `src/inline.rs` | inline formatting: white-space, line breaking, line boxes, `vertical-align`, `text-align` |
| `src/flex.rs` | flexbox |
| `src/stats.rs` | thread-local work counters for the benchmarks: boxes built, fragments produced (`cs-bench`) |
| `src/table.rs` | tables: grid, column widths, captions outside the border box, the collapsing border model (resolved at box build; known gap: column and column-group borders are ignored) |
| `src/intrinsic.rs` | min-/max-content widths |
| `src/fragment.rs` | `Fragment` (incl. clipping for `overflow != visible`) and `hit_test` |
| `src/tests.rs` | layout tests with numeric assertions |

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

**Missing (M9; plan in HANDOFF.md §4.6):**
- inner scrolling: overflow containers clip but can't scroll;
- grid: laid out as block today;
- transforms;
- SVG.

`cargo test -p cs-layout`
