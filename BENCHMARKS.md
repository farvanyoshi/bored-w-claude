# Benchmarks

`cs-bench` (audit A3, [`crates/cs-bench`](crates/cs-bench/)) measures the
native engine's JavaScript, HTML, CSS and layout work on generated input.
Each benchmark reports

- **counters**: how much work was done. They depend only on the input and
  the code, never on timing, so two runs give identical counters, on any
  machine. **The gate uses only these.**
- **wall time**: min, median and median absolute deviation (MAD) over N
  samples, after one warm-up run. Machines differ and neighbours steal
  time, so these are for looking at, not for gating.

## The counters

| Counter | From | What it counts |
|---|---|---|
| `js.steps` | `kelp::Vm::stats()` | units of JavaScript work: loop back-edges, calls, and loop steps inside natives. These are the events that also meter the deadline, so a step is not one bytecode instruction; it tracks instructions closely for loop-and-call code |
| `js.gc_cycles` | `kelp::Vm::stats()` | collections. The collector runs when 50,000 objects were allocated since the last one (the threshold then follows the live heap), so the count depends on allocation counts only |
| `js.peak_objects` | `kelp::Vm::stats()` | the most live heap objects, sampled at each collection and at the end. It includes the roughly 6,900 objects of the standard library, and while nothing has been collected it is the live count at the end |
| `html.tokens` | `cs_html::stats` | steps of the tree builder (tokens, with reprocessed ones counted again) |
| `html.nodes` | the document | nodes of the parsed document, text nodes included |
| `css.elements_styled` | `cs_css::stats` | elements the cascade computed a style for (elements under `display: none` and past the depth cap get none) |
| `css.styles_built` | `cs_css::stats` | styles computed from declarations; the other elements shared the style of an equal one |
| `css.selectors_tried` | `cs_css::stats` | candidate rules matched against an element, after the tag, id and class indexes and the ancestor filter narrowed them: the cascade's real work |
| `layout.boxes` | `cs_layout::stats` | boxes built (`LBox`), anonymous ones included |
| `layout.fragments` | `cs_layout::stats` | fragments produced; repeated measuring of the same box counts again |

Each counter is one integer add on a path that already does work: a field
of `Vm` in kelp, a thread-local `Cell` in the other crates, no atomics. On
kelp's `arrays.js`, `scheduler.js` and `tree.js` the run time with and
without the counters differed by less than the run-to-run noise (about 5%).

## The benchmarks

| Name | Work |
|---|---|
| `js/scheduler` | a task scheduler: classes, two binary heaps, dependency lists, 3 × 2,500 tasks on 4 simulated workers |
| `js/strings` | 36,000 words built by concatenation, split on regexes and lines, joined, searched, padded, hashed by character |
| `js/regex` | 7,500 generated log lines: global match, `exec` loop with named groups, replace with a callback, per-line tests, sticky tokenizing |
| `js/json` | 3,000 nested records: stringify, parse, stringify again (must be identical), reviver, indent, key list and replacer function |
| `js/arrays` | sorting 20,000 numbers, 8,000 strings and 6,000 objects with comparators; map, filter, reduce, grouping with `Map`, `flat`, `includes`, `indexOf` |
| `js/closures` | closure factories, memoization, `reduceRight` composition, a class hierarchy with accessors, `super`, statics and private fields |
| `js/tree` | recursive binary trees (depth 13, 40 × depth 10, a forest of 64 replaced 400 times): garbage collection pressure |
| `html/parse` | a generated document of 20,000 elements: nesting up to 14 deep, entities, attributes, comments, lists, tables |
| `css/cascade` | a generated document of 5,000 elements against 500 rules (tags, classes, ids, compounds, descendant, child and sibling combinators, attribute selectors, `:nth-child`, `:not`, `::before`, lists, `@media`); parsing the sheet is included |
| `layout/table` | a table of 1,500 rows of 8 cells with column spans and a head |
| `layout/nested-floats` | 400 nested blocks, each with two floats and a paragraph that flows around them |
| `layout/flex-grid` | 1,200 sections of flex rows, wrapping flex, flex columns and grid containers (this engine lays grid out as blocks today) |
| `layout/text` | 400 long paragraphs with inline markup, left, centred and justified |
| `page/changes` | `bench/page/changes.html`: 600 rows; 20 text changes and 20 class changes, each followed by reading a size, so each is styled and laid out |
| `page/*` | six pages of `tests/differential` (`dom/forms`, `dom/innerhtml`, `js/json`, `js/regexp`, `layout/floats`, `layout/table`) loaded whole through the native engine: fetch from `file:`, parse, scripts, cascade, layout, paint; waits until the page is settled |

The kelp scripts end by comparing their result with a value written in the
script and throw when it differs. The values were computed with another
JavaScript engine (Node), so a wrong answer from kelp fails the benchmark
instead of looking fast. The page benchmarks are small pages, so their cost
is mostly starting the page's VM (about 8,800 steps and 9,300 objects of
`dom.js` and the standard library) and the 1 ms or so of everything else.

**Fonts.** Line breaking depends on glyph widths, so counters measured with
a machine's own fonts would differ between machines. The layout and page
benchmarks therefore use a font built in code (`crates/cs-bench/src/font.rs`:
Latin-1, a box for each glyph, widths from 300 to 580 units per em) and
ignore the system's fonts.

## Running

```bash
cargo run --release -p cs-bench -- run                # all, 10 samples
cargo run --release -p cs-bench -- run layout --samples 20
cargo run --release -p cs-bench -- check              # counters against the baseline
cargo run --release -p cs-bench -- record             # rewrite bench/baseline.json
cargo test --release -p cs-bench                      # the same check, as CI runs it
```

`run` takes one warm-up run and N timed ones, and **fails if any sample
reports different counters** from the first: that is the determinism gate.
`check` runs 2 samples of each benchmark and compares the counters with
`bench/baseline.json`:

- a counter more than 2% above its baseline fails;
- a counter more than 2% below passes and says to re-record;
- a benchmark or counter missing from either side fails.

`cargo test` runs the same check (`crates/cs-bench/tests/bench.rs`, about 3
seconds in release), so CI has no separate benchmark step. The gate is
skipped when `KELP_GC_STRESS` is set, which changes collection counts on
purpose.

**Changing the baseline.** If a change legitimately moves counters (the
engine does more work for a reason, a generator or script was edited, a
benchmark was added), run `cs-bench record`, read the diff of
`bench/baseline.json`, and commit it with the change, naming the reason in
the commit message. A rise nobody expected is a finding, not a baseline to
update: counters rise when something does more work than before.

## Results

Measured with `cs-bench run` (10 samples, release build) on a 4-core Linux container; times in milliseconds. Your times will differ; the counters will not.

| Benchmark | min ms | median ms | MAD ms | Counters |
|---|---:|---:|---:|---|
| `js/arrays` | 303.90 | 308.14 | 2.23 | js.gc_cycles=0, js.peak_objects=6894, js.steps=6600604 |
| `js/closures` | 85.39 | 86.61 | 1.09 | js.gc_cycles=1, js.peak_objects=50000, js.steps=624451 |
| `js/json` | 91.68 | 94.04 | 1.66 | js.gc_cycles=1, js.peak_objects=67708, js.steps=372798 |
| `js/regex` | 74.14 | 75.13 | 0.78 | js.gc_cycles=0, js.peak_objects=13220, js.steps=224197 |
| `js/scheduler` | 178.10 | 183.60 | 2.86 | js.gc_cycles=4, js.peak_objects=58013, js.steps=557916 |
| `js/strings` | 127.96 | 130.79 | 1.14 | js.gc_cycles=0, js.peak_objects=26752, js.steps=746160 |
| `js/tree` | 88.50 | 89.21 | 0.69 | js.gc_cycles=3, js.peak_objects=70093, js.steps=288914 |
| `html/parse` | 12.60 | 12.78 | 0.10 | html.nodes=41036, html.tokens=58763 |
| `css/cascade` | 63.50 | 66.11 | 2.03 | css.elements_styled=4875, css.selectors_tried=214902 |
| `layout/table` | 45.66 | 48.18 | 0.50 | layout.boxes=23686, layout.fragments=47214 |
| `layout/nested-floats` | 12.05 | 12.26 | 0.14 | layout.boxes=2162, layout.fragments=8962 |
| `layout/flex-grid` | 41.19 | 42.50 | 0.66 | layout.boxes=20402, layout.fragments=47385 |
| `layout/text` | 78.37 | 80.33 | 1.01 | layout.boxes=29602, layout.fragments=95824 |
| `page/dom-forms` | 7.28 | 7.61 | 0.16 | css.elements_styled=13, css.selectors_tried=219, html.tokens=31, js.gc_cycles=0, js.peak_objects=9285, js.steps=8875, layout.boxes=11, layout.fragments=9 |
| `page/dom-innerhtml` | 7.25 | 7.52 | 0.20 | css.elements_styled=10, css.selectors_tried=89, html.tokens=74, js.gc_cycles=0, js.peak_objects=9310, js.steps=8953, layout.boxes=11, layout.fragments=9 |
| `page/js-json` | 6.94 | 7.15 | 0.08 | css.elements_styled=3, css.selectors_tried=19, html.tokens=11, js.gc_cycles=0, js.peak_objects=9308, js.steps=8912, layout.boxes=2, layout.fragments=2 |
| `page/js-regexp` | 6.86 | 7.18 | 0.18 | css.elements_styled=3, css.selectors_tried=19, html.tokens=11, js.gc_cycles=0, js.peak_objects=9311, js.steps=8939, layout.boxes=2, layout.fragments=2 |
| `page/layout-floats` | 7.15 | 7.49 | 0.29 | css.elements_styled=10, css.selectors_tried=101, html.tokens=33, js.gc_cycles=0, js.peak_objects=9271, js.steps=8781, layout.boxes=13, layout.fragments=30 |
| `page/layout-table` | 7.20 | 7.73 | 0.35 | css.elements_styled=23, css.selectors_tried=227, html.tokens=62, js.gc_cycles=0, js.peak_objects=9271, js.steps=8781, layout.boxes=33, layout.fragments=34 |

## Budgets

[`crates/cellsurf/tests/budget.rs`](crates/cellsurf/tests/budget.rs) runs the
release binary in a pseudo terminal and measures what a user notices: start-up,
page load, one wheel notch, idle CPU, peak memory, bytes sent to the terminal,
and the size of the program. Each number has a ceiling in that file, and
`cargo test --release` fails above it. Bytes, memory and size have 15% to 40%
of slack (fonts differ between machines); times have about 4x, so that a busy
machine passes and only a real regression fails.

```bash
cargo test --release -p cellsurf --no-default-features --test budget -- --nocapture
```

With the native engine on Linux, processor time and memory are those of
cellsurf and its page process together, the program's pages that both use
counted once.

When a number goes down for good, lower its ceiling in the same change.

## Caveats

- **Counters are not time.** A counter can stay flat while a benchmark gets
  slower (a slower algorithm doing the same number of steps, a cache
  miss), and rise while it gets faster. They catch "does more work", not
  "is slower"; look at the wall times for that.
- **`js.steps` is coarse.** It counts loop back-edges, calls and native
  loop steps, not every instruction, so a change inside a straight run of
  bytecode does not move it.
- **`js.peak_objects` is quantised by the collector.** It is sampled when a
  collection starts, which is when the heap holds at least 50,000 objects
  allocated since the last one: `js/closures` reports exactly 50,000.
- **The page benchmarks are tiny** (the differential pages), so they mostly
  detect changes to start-up (`dom.js`, the standard library) and to the
  loading loop. A page that sets timers or loads subresources would make
  the counters depend on scheduling; these do not, and the check was run
  under three times oversubscription of the CPUs without a difference.
- **Grid is laid out as blocks** (README, "Not yet"), so `layout/flex-grid`
  measures that, not a grid algorithm.
- **Wall times are from one container**, with other work on the host. Compare
  runs from the same machine, with the same load, and look at the MAD.
- **Generated input is part of the contract.** Changing a generator in
  `crates/cs-bench/src/gen.rs`, a script in `bench/js`, or the benchmark
  font changes the counters: re-record the baseline.
- **Not covered yet:** painting, image decoding, the network stack, memory
  use (bytes), and the Chromium engine.
