# cs-css: CSS from scratch

| File | Contents |
|---|---|
| `src/tokenizer.rs`, `src/parser.rs` | CSS Syntax Level 3 (with nesting): rules, at-rules, declarations. Blocks and functions nested deeper than `MAX_NESTING` (128) are skipped |
| `src/selector.rs` | Selectors Level 4 subset: all combinators, common pseudo-classes (incl. `:is/:where/:not/:has`, state pseudo-classes via `ElementState`), `::before`/`::after`, specificity |
| `src/values.rs` | lengths (container units too), percentages, `calc()`. Every length is clamped to ±`MAX_PX` (2^25 px, as Chromium's layout units), so no infinity or NaN reaches layout or scripts |
| `src/math.rs` | the CSS Values 4 math functions (`round`, `mod`, `sin`, `pow`, `hypot`, `progress`, …) with type checking |
| `src/color.rs` | colours: `rgb`/`hsl`/`hwb`/`lab`/`lch`/`oklab`/`oklch`, `color()` in every predefined space, `color-mix()`, relative colours, `light-dark()`, system colours. All become sRGB |
| `src/effects.rs` | animations and transitions (`Motion`), `filter`/`backdrop-filter` lists (`Filter`), `clip-path` shapes (`ClipShape`) |
| `src/interpolate.rs` | which properties animate (`Prop`), and the value between two computed styles |
| `src/stats.rs` | thread-local work counters for the benchmarks: elements styled, candidate selectors tried (`cs-bench`) |
| `src/media.rs` | media queries (`MediaContext`), container query conditions and `@supports`, with unknown features making a query false |
| `src/style.rs` | `ComputedStyle`: every supported property, parsing and computing values; negative values are invalid where CSS forbids them (`padding`, `line-height`, sizes, border widths, …). SVG: `fill`/`stroke` (`SvgPaint`: none, colour, `currentColor`, `url(#id)` with its fallback), their opacities, `fill-rule`, `stroke-width`, `-linejoin`, `-linecap`, `-miterlimit`, `-dasharray`, `-dashoffset`, `clip-rule`, `text-anchor` (all inherited), `stop-color`, `stop-opacity`, `clip-path` (an id) |
| `src/columns.rs` | multi-column values (`columns`, `column-rule`, `column-fill`, `column-span`, `break-*`) → `ColumnStyle`; `ColumnStyle::used` gives the column count and width |
| `src/breaking.rs` | `word-break`, `line-break`, `overflow-wrap`, `hyphens` (`auto` is `manual`: there are no hyphenation dictionaries) |
| `src/direction.rs` | `unicode-bidi` and the `dir` attribute; `direction` is applied before the other properties, because it says which side `start` is |
| `src/features.rs` | `font-feature-settings`, `font-kerning`, `font-variant-ligatures`, `font-variant-numeric` |
| `src/cascade.rs` | the cascade: UA sheet (`src/ua.css`), presentational hints (SVG presentation attributes too, a bare number being px for `font-size` and the spacings), author sheets, inline styles, `@layer`, `@scope`, `@container`, `@property`, `revert`/`revert-layer`, `var()`, `env()`, inheritance → `StyleMap`; `MAX_RENDER_DEPTH` (512). SVG elements inside a `display: none` SVG element (sprite sheets) are styled too, into `StyleMap::svg_hidden` (at most `MAX_SVG_HIDDEN`), which only `StyleMap::get_svg` sees |
| `src/cascade/playback.rs` | keyframes (`Frames`) and what plays on an element (`Effects`), applied while styling |

**Shadow trees.** Each shadow root has its own list of sheets
(`set_shadow_sheets`; roots with the same list share the compiled rules).
They style that tree and, through `:host`, `::slotted()` and `::part()`
(with `exportparts`), its host, the host's children and parts further in.
For the same importance, the outer tree wins over the inner one, and the
other way round for `!important`. Children inherit along the flat tree.

**Styling again** (`Cascade::update`, `src/invalidate.rs`): from the
document's list of changes, what is hovered, focused, pressed or the target
since, and the names the sheets' selectors use, only the elements a change can
reach are styled. A change that a `:has()` looks for asks it again of the
elements around, and the answers of those that reach further than their
element are remembered. When a sheet comes or goes, only the elements that
match its rules or use its `@keyframes` are styled. Sheets are parsed once
(`ParsedSheet`), and one that comes is compiled alone and joins the others'
rules (`Compiled::insert`), unless it has `@layer`, `@scope`, `@property` or
`::part()`. A random test compares it with a full pass. What is in a query
container is styled again when it changes size. It fails where a full pass is
needed (`rem` after a root font change, sheets with `@scope`, other
`@property` rules or another order).

**Quirks mode** (`src/quirks.rs`, when `Document::quirks`): tables do not
inherit the font or alignment, lengths may lack a unit and colours their
`#`, and class and ID selectors match in any case. Scripts are not told:
`document.compatMode` stays `CSS1Compat`, because the window's size and
scrolling are still read from the root element.

**Transforms** (`src/transform.rs`): `transform` (translate, scale,
rotate, skew and matrix with their X/Y variants; 3D functions are reduced
to their 2D projection, `perspective()` is dropped), `transform-origin`,
and the individual `translate`, `rotate` and `scale` properties, computed
into a 2D affine matrix (`TransformStyle::matrix`).

**Shadows and outlines:** `box-shadow` (a list of `inset`? offset-x offset-y
blur spread colour, up to 32; `ComputedStyle::box_shadow`), `text-shadow`
(inherited), and `outline`, `outline-width`, `-style` (`auto` is solid, 2px),
`-color` and `-offset`. A shadow colour defaults to `currentcolor`, which
is resolved when painting.

**Container queries:** `StyleMap::containers` lists the query containers.
After layout the embedder passes their content box sizes to
`Cascade::set_container_sizes` and, if it returns true, updates the styles.
`@container` matches nothing until then.

**Animations and transitions** play when the embedder asks
(`Cascade::set_playing`). The embedder keeps time and hands each element's
keyframes and running transitions to the cascade (`set_effects`); the next
`update` restyles those elements, and their children only when an inherited
value moved. `Updated::moving` says which elements changed what they animate
or transition. Without playback, an element gets the keyframes its animations
rest at (`Animation::resting_progress`) and transitions jump to their end.
`grid-template`, `clip-path`, gradients and other values with nothing between
them switch halfway.

**Parsed but not painted:** `filter`, `backdrop-filter` and `clip-path`
shapes. **Accepted, whatever the value:** `will-change` and `contain`.

**Parsed for cs-layout:** `position: sticky`; the multi-column properties
(`ComputedStyle::column_style`, `multicol_gap`); `-webkit-line-clamp`
(`line_clamp` is set only when it applies, and `display` is then
`FlowRoot`/`InlineBlock`); `subgrid` with its line names
(`TrackList::subgrid`, `LineNames::expand`).

**Grid** (`src/grid.rs`): track lists (`px`, `%`, `fr`, `auto`,
`min-content`, `max-content`, `minmax()`, `fit-content()`, `repeat()` with
counts, `auto-fill` and `auto-fit`, named lines), `grid-template-areas`,
`grid-auto-rows`/`-columns`/`-flow`, line placement (`grid-row`,
`grid-column`, `grid-area` and their longhands: numbers, negative lines,
names, `span`), and the `grid-template` and `grid` shorthands. Repetition
and line counts are capped (`MAX_TRACKS`, `MAX_LINE`, `MAX_SPAN`).
Alignment: `justify-items`/`-self` and `place-items`/`-self` alongside the
flexbox ones. Grid layout itself is in cs-layout.

`cargo test -p cs-css`
