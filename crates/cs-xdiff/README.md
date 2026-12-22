# cs-xdiff: the differential suite against Chromium (audit A4)

It compares the native engine with Chromium page by page. Chromium can't
run in CI (no CEF download there), so its results are recorded locally and
committed as reference files; CI checks the native engine against them.

| File | What it is |
|---|---|
| `src/dump.rs` | headless dumps from any engine: pixels, console messages, element boxes. `cellsurf --dump-png/--dump-console/--dump-boxes` uses it too, so references and checks come from the same code |
| `src/probe.js` | the box probe both engines run after a page settles: one `path, x, y, width, height, display` line per element of the body |
| `src/compare.rs` | console text exactly, boxes within 1 CSS px, pixels by mean difference and share of changed pixels |
| `src/golden.rs` | the golden screenshot tests: the native engine against its own committed PNGs in `tests/golden` (see its README) |
| `src/suite.rs` | the pages, the references, `expected-differences.tsv`, the check and its report |
| `src/main.rs` | the `cs-xdiff` command: `record` and `check` |
| `tests/suite.rs` | runs the check in `cargo test` |
| `tests/golden.rs` | runs the golden check in `cargo test`; `CELLSURF_BLESS=1` re-records the PNGs |

## The pages

`tests/differential/{js,dom,layout,paint}/*.html`, small and one subject
each; `dom`, `layout` and `paint` pages share `base.css` (DejaVu Sans
16px/20px, no caret, no animation). Next to each page are Chromium's
references: `NAME.ref.console`, `NAME.ref.boxes`, `NAME.ref.png`. All pages
are dumped at 800×600, scale 1.

| Directory | Compared |
|---|---|
| `js` | console |
| `dom` | console, boxes |
| `layout` | console, boxes, pixels (mean ≤ 4, ≤ 4% of pixels changed) |
| `paint` | console, boxes, pixels (mean ≤ 1.5, ≤ 1% changed) |

## Known differences

`tests/differential/expected-differences.tsv` lists every known difference:
page, kind (`console`, `box`, `pixels`), a pattern (a substring of the
difference's text: `line N:` for a console line, `path:` for a box) and the
reason, with its worklist number (`A4-Wn`, HANDOFF.md §4.9). `*` (any
difference) is allowed only for `pixels`, which gives one result per page:
on a console or box line it would hide a new regression on the same page.
The check **fails on a difference no line explains, on a line that explains
nothing any more, and on a line for a page that does not exist**, so the
list stays exact: when you fix a cause, remove its line. A malformed box
dump is an error, not a missing box.

## Commands

```bash
# check the native engine (also part of cargo test); writes
# target/xdiff/report.md, and per page NAME.native.{png,console,boxes}
# and NAME.diff.png (differing pixels in red)
cargo run --release -p cs-xdiff -- check [FILTER]

# golden screenshots of the native engine (also part of cargo test);
# --bless (or CELLSURF_BLESS=1) re-records them: look at each PNG first
cargo run --release -p cs-xdiff -- golden [--bless] [FILTER]

# record Chromium's references (needs cellsurf built with CEF); only
# after adding a page or changing one, then commit the .ref.* files
cargo build --release -p cellsurf
cargo run --release -p cs-xdiff -- record --cellsurf target/release/cellsurf [FILTER]
```

Without CEF, `node tools/xdiff-record.js FILTER...` records the same files
with Playwright's Chromium.

Recording is deterministic: two runs give identical files. Pages must be
too: no `requestAnimationFrame` timing, timers at least 10 ms apart, no
network, no dates from the clock.

## What it found

The first run found 138 differences on 52 pages. Five engine bugs, fixed
with the suite, and one test page that depended on timer races accounted
for 54 of them:
- `getBoundingClientRect` included the text overflowing an element
  (cs-native `fragment_rects`);
- anonymous boxes kept the initial 3px border widths, so content in an
  anonymous block was indented by 3px (`ComputedStyle::anonymous`);
- margins did not collapse through an empty box of `height: 0`;
- a document that ended before its body got no `<body>`;
- MutationObserver records were delivered after later promise jobs.

F92 was fixed on the way (an invalid `el.style` value replaced the valid
one; `CSS.supports` now checks values with the CSS parser). The 84 that
remain are listed by
cause (A4-W1 to A4-W19) in HANDOFF.md §4.9.

`cargo test -p cs-xdiff --release`
