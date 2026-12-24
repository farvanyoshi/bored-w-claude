# Golden screenshot tests

60 small self-contained pages (`NAME.html`) and the PNG the native engine
must render for each (`NAME.png`). No network, no clock, no outside files:
images are under `img/`, fonts under `fonts/`, the stylesheet is `base.css` (DejaVu Sans 14px/18px,
no caret, no animation).

| Pages | What they cover |
|---|---|
| `text-*`, `inline-layout`, `lists` | faces, sizes, alignment, wrapping, decoration, inline boxes, lists |
| `floats`, `float-clear`, `positioned`, `sticky`, `opacity-zindex`, `overflow-scroll` | floats, clearing, positioning, sticky boxes in scrolled pages and boxes, stacking, scroll bars and scroll offsets |
| `line-clamp` | `-webkit-line-clamp` and `text-overflow: ellipsis` |
| `multicol` | multi-column layout: balancing, rules, spanning headings, breaks, a split box |
| `list-inside` | list markers inside the item, `details`, a `fit-content` box |
| `quirks` | an old-style page without a doctype: tables, `<center>`, `align`, lengths without units |
| `subgrid` | rows and columns shared with the parent grid |
| `flex-*`, `grid-*`, `table-*` | flex rows, wrapping and columns; grid tracks, spans and areas; tables, spans, fixed layout |
| `transforms`, `gradients`, `borders`, `border-radius`, `backgrounds` | transforms, linear/radial/conic gradients, border styles, radii, background images |
| `box-shadow`, `text-shadow`, `outline` | offset, blurred, spread, inset and stacked shadows; hard and blurred text shadows; outline styles and offsets |
| `text-decoration-styles`, `radius-widths`, `object-fit` | decoration style, colour and thickness; curved corners with unequal border widths and elliptical radii; `object-fit` and `object-position` |
| `radius-outline`, `radius-borders`, `radius-clip` | rounded outlines, rounded borders that are not one solid colour, `overflow` and `<img>` clipped to the radius |
| `font-woff2`, `font-cff`, `font-variable` | `@font-face`: WOFF2 and WOFF, OpenType with CFF outlines, variable fonts (`glyf` and CFF2); fallback, `unicode-range`, `size-adjust`. The fonts, in `fonts/`, are subsets of Pacifico, Inter and Fraunces under the SIL Open Font License 1.1 (each file carries its notice), made by `tools/gen_fonts.py` |
| `icon-font` | ligatures (an icon font), kerning, fractions and marks. The fonts are subsets of Material Icons (Apache License 2.0) and Inter (OFL), made by `tools/gen_shaping.py` |
| `svg-*`, `img-png/jpeg/gif/webp` | SVG shapes, text, `use`, clipping, SVG as `<img>`; the four raster codecs, scaled and with alpha |
| `forms`, `form-controls-rich`, `mathml`, `mathml-tables`, `mathml-align`, `js-dom` | form controls (colour, range, meter), MathML (tables, alignment and lines, under/over scripts, movable limits), a page built by script (DOM calls, `innerHTML`, JSON) |
| `line-breaking` | where lines end in Japanese, Korean and Thai and in web addresses, soft hyphens, `<wbr>`, and `word-break`, `line-break`, `hyphens`, `overflow-wrap`. The fonts are subsets of Noto Sans KR and Noto Sans Thai (OFL), made by `tools/gen_shaping.py` |
| `bidi`, `rtl-layout` | Arabic and Hebrew in lines of both directions, `dir`, `unicode-bidi`; lists, tables, flex and grid from right to left |
| `syllables` | eleven scripts of India, Cambodia and Burma: signs that move or have several parts, joined letters, lines that grow for tall fonts. The fonts are subsets of Noto Sans (OFL), made by `tools/gen_shaping.py` |
| `syllables-more` | the same for Sinhala, Tibetan, Javanese, Balinese, Tai Tham, Mongolian and N'Ko, with the universal shaper. Subsets of Noto fonts too |
| `color-font` | colour glyphs: every kind of `COLR` paint, `CBDT` and `sbix` pictures, which characters are shown in colour, text shadows, SVG text and canvas text. The fonts are made by `tools/gen_color_fonts.py`; the pictures are from Noto Color Emoji (OFL) |
| `canvas-chart`, `canvas-game` | the 2D canvas: a chart (gradients, clips, dashes, curves, turned and measured text, a shadow) and a game frame (sprites from `putImageData`, patterns, flips and turns, `lighter`, `destination-out` from an `OffscreenCanvas`, outlined text) |

## How a page is checked

`cargo test --release -p cs-xdiff --test golden` (part of `cargo test`; also
`cargo run --release -p cs-xdiff -- golden [FILTER]`):

1. each page is rendered **twice** headlessly at **400x300**, scale 1, with
   `cs_font::FontDb::reference()` (the font set `cs-xdiff check` uses), and
   the two renders must be identical, byte for byte;
2. the render is compared with `NAME.png`. A pixel is different when a
   channel differs by more than **8**; the page fails when more than
   **0.1%** of its pixels are different, or the size changed;
3. on a failure `target/golden/` gets `NAME.diff.png` (differences in red),
   `NAME.actual.png` and `report.md`.

A `.png` with no page, a page with no `.png` and a page that cannot render
all fail. Nothing is skipped or ignored.

## Changing a reference (bless)

A failure is either a regression (fix the engine) or an intended change.
For an intended change, re-record and **look at every changed image** before
you commit it: a reference records what the engine does, not what is right.

```bash
CELLSURF_BLESS=1 cargo test --release -p cs-xdiff --test golden
# or: cargo run --release -p cs-xdiff -- golden --bless [FILTER]
git diff --stat tests/golden       # only the PNGs you meant to change
```

Only references that differ in some pixel are rewritten, so a bless that
changes nothing leaves the tree clean. Needs the fonts of the reference set
(`apt-get install fonts-dejavu-core fonts-liberation`).

## Adding a page

Write `NAME.html` (link `base.css`; quote every SVG attribute value, an
unquoted `3/>` swallows the slash), bless it, look at the PNG, commit both.
Keep the page free of timers and clocks, and the PNG small (the biggest are
about 26 KB).

Pages leave out features the native engine lacks, so no reference shows a
wrong rendering; those are listed in HANDOFF.md §4.8.
