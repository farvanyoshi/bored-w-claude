# Verification report

**Status: in progress.** Started 2026-11-14; last updated 2026-11-15.
Phases A to D are complete, F is partly done, E, G, H and I are open.
This file is updated in the same commit as each fix, so it is accurate at
every commit even while the pass is unfinished.

## What this is

A pause in feature work to check everything built so far: that the project
builds from nothing, that its tests and its published numbers are honest,
that each milestone still does what it claims, that a hostile page or file
cannot take the browser down, and that the documents tell the truth.

Rules of the pass:
- `main` is what gets verified (commit `a80be1a`, pull requests 1 to 7).
- Every result below comes from a command run during the pass.
- A check ends as **pass**, **fail** (with a way to reproduce it) or **not
  run** (with the reason).
- A defect is confirmed by a failing test before it is fixed, and the test
  stays in the suite.
- No features are added.

## Summary

| Phase | What it checks | Status | Result |
|---|---|---|---|
| A | builds from a fresh clone; dependency rule; `unsafe` inventory | done | pass |
| B | formatting, lints, documentation build, leftover markers | done | 1 finding, fixed |
| C | the automated tests, in release and debug, repeated | done | pass |
| D | the test262 numbers are honest | done | 2 findings (1 fixed, 1 noted) |
| E | each milestone still does what it claims | open | |
| F | hostile pages and corrupt files cannot hurt the browser | partly done | 13 findings so far (9 fixed) |
| G | the documents tell the truth | open | |
| H | CI and repository history | partly done | |
| I | a second reading of the riskiest code | started | |

**16 findings so far: 4 critical, 5 major, 6 minor, 1 documentation.
11 are fixed and 5 are open.** The most serious were ways for a web page
or an image to end or freeze the browser: a tag with a non-ASCII attribute
name (F15), a script that recursed without loops (F4), deeply nested CSS
(F8) and an oversized GIF frame (F13). The most important open one is F9:
a page can still end the browser by using up memory.

## Findings

Severity: **critical** = a page or file can end or freeze the browser, or
read what it must not; **major** = a page can degrade the browser badly, or
a published claim is materially wrong; **minor** = wrong but contained.

| # | Severity | Finding | Status |
|---|---|---|---|
| F1 | doc | `cargo doc` reported 26 warnings | fixed in `61c5c3a` |
| F2 | major (process) | the published test262 results on `main` were stale, so the CI gate was looser than intended | fixed in `4b4c432` |
| F3 | minor (speed) | a full test262 run takes 100 s instead of 17 s | open |
| F4 | critical | the script time limit was checked on loops only | fixed in `3a8d00b` |
| F5 | major | the HTML parser did not cap repeated formatting elements | fixed in `66b9cb3` |
| F6 | minor | the duplicate-attribute check was quadratic | fixed in `66b9cb3` |
| F7 | major | the CSS parser cloned every nested block | fixed in `857d091` |
| F8 | critical | the CSS parser had no nesting limit | fixed in `857d091` |
| F9 | major | nothing caps document size, DOM size or script memory | **open** |
| F10 | minor | unbounded string doubling panics inside the engine | open |
| F11 | minor (speed) | timer and history storms take 30 s to settle | open |
| F12 | major | JPEG: a corrupt Huffman table indexed out of bounds | fixed in `90bf763` |
| F13 | critical | GIF: a frame could claim 65,535 × 65,535 pixels | fixed in `90bf763` |
| F14 | minor | GIF: a file cut after 10 bytes read out of bounds | fixed in `90bf763` |
| F15 | critical | the HTML tokenizer sliced strings inside multi-byte characters | fixed in `f5e6eaa` |
| F16 | minor | some `file:` URLs change when serialized and parsed again | open |

### F1: documentation warnings
`RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps` failed with 26
warnings in 6 files: specification names such as `[[Get]]` were read as
links, two links pointed at private items, and three comments held bare
HTML tags. They are code spans now, and CI builds the documentation with
warnings as errors.

### F2: stale published test262 results
`crates/kelp/test262/RESULTS.md`, `baseline.tsv` and `FAILURES.md` on `main`
described the engine before the generator and Unicode fixes: 89.6% and
3,891 failing files, against a real 92.9% and 2,663. Because the CI gate
compares against `baseline.tsv`, a regression of up to 1,228 files would
have passed. The three files were regenerated from two identical runs and
the READMEs and HANDOFF.md updated.

### F3: test262 run time
A full run went from 17 s to 100 s on 4 cores. 83 s of it is
`built-ins/RegExp/property-escapes` (442 files, about 0.4 s per mode):
before the Unicode tables were generated these tests failed at once, and
now they run. Class lookup is a binary search, so the cost is elsewhere
(matching or building the test strings). Left for the benchmark work.

### F4: time limit not checked on calls
`function f() { try { f(); } catch (e) { f(); } } f();` never stopped. The
3 s task budget was checked on backward jumps only, and this code has no
loop: each level catches the stack overflow below it and recurses again.
The browser froze for good. Calls now count towards the same check (every
1,024 calls). `fib(27)` is unchanged at 86 to 88 ms. Test:
`deadline_stops_recursion_without_loops` in `crates/kelp/tests/js.rs`.

### F5: repeated formatting elements
`<b><p>` repeated *n* times made every paragraph rebuild every earlier
`<b>`: 9.1 GB at *n* = 4,000 and an out-of-memory abort at 20,000. The same
cause made `<b><i><span>` × 2,000 use 6.9 GB. The parser now keeps at most
three identical active formatting elements, as the HTML specification
requires ("Noah's Ark clause"). After the fix *n* = 8,000 uses 225 MB.
Test: `hostile_markup_stays_linear` in `crates/cs-html/src/lib.rs`.

### F6: quadratic duplicate-attribute check
Each attribute was compared with all earlier ones: 100,000 attributes on
one tag took 20 s and 200,000 more than 60 s. Past 32 attributes a set is
used; 200,000 now take 0.8 s. Same test as F5.

### F7 and F8: nested CSS blocks
Every level of nested at-rules cloned the block below it, so 8,000 nested
`@media` rules used 8.4 GB. With that fixed (78 MB), deeper nesting reached
a worse failure that the memory use had been hiding: 20,000 levels
overflowed the stack and killed the process. Blocks and functions are now
kept to 128 levels (`MAX_NESTING` in `crates/cs-css/src/parser.rs`);
deeper contents are skipped. That also bounds every later walk of the
parsed values. Test: `deep_nesting_is_bounded`.

### F9: no resource limits (open)
Three hostile pages still end the process by exhausting memory under a
4 GiB limit:
- a 50 MB text node (the engine uses about 117 bytes of memory per byte of
  text: 20 MB of text needs 2.3 GB);
- `for (;;) document.write("<p>x</p>")` (about 2.8 KB per paragraph);
- `innerHTML` set to a 200 MB string.

Rust aborts on allocation failure and nothing can catch that, so this needs
limits decided up front: on document size, on the number of DOM nodes, on
string length and on the script heap. It is a design task, not a patch, and
is recorded here for the work that follows this pass.

### F10: string doubling
`var s = "x"; while (1) s += s;` ends in a Rust panic ("capacity
overflow"). It is contained (the page loses JavaScript and says so), but it
should be a `RangeError: Invalid string length` that the page can catch.

### F11: slow storms
10,000 `setInterval(f, 0)` timers, or 100,000 `history.pushState` calls,
each take about 30 s before a headless render finishes. The browser stays
alive; it is slow.

### F12 to F14: image decoders
A new test, `crates/cs-codec/tests/corrupt.rs`, mutates every image fixture
and a zlib stream with a fixed seed and requires an error or an image,
never a panic. 13,200 inputs by default, `CORRUPT_ROUNDS=n` for more.
It found:
- **F12, JPEG:** a Huffman table with more codes of one length than the
  code space allows indexed past the lookup table (`jpeg.rs`). Decoding
  runs on a worker thread without a catch, so the worker died.
- **F13, GIF:** a frame's size was not checked against anything. A frame
  claiming 65,535 × 65,535 pixels made the decompressor allocate 4 GB even
  on a tiny canvas, which aborts the process.
- **F14, GIF:** a file cut right after the screen size read the flags byte
  out of bounds.

All decoders now share one limit, `cs_codec::MAX_PIXELS` = 64 megapixels
(256 MiB once decoded); PNG, JPEG and BMP allowed four times that before.
880,000 mutated inputs then ran clean under a 3 GB memory limit.

### F15: multi-byte characters in the HTML tokenizer
The tokenizer advanced by one byte in three places where a character can be
longer: the first character of an attribute name, the name after `</` in
raw text, and the name after `<!`. It then sliced a string inside a
character, which panics in Rust. Pages that do this are ordinary:

| Page | `main` | after the fix |
|---|---|---|
| `<p é>x</p>` | exit 101, no image | exit 0, image |
| `<img src="a.png"　alt="b">` (a full-width space, common on CJK pages) | exit 101 | exit 0 |
| `<a href="x" »more»>` | exit 101 | exit 0 |

HTML is parsed on the main thread, where nothing catches a panic, so the
whole browser exited. Found by the mutation campaign (29 of the first 1,200
mutated pages). Test: `multibyte_characters_at_token_edges`; 12,000 mutated
pages now parse cleanly.

### F16: `file:` URLs that change on a round trip (open)
`file:.//C:/x/y` parses to a URL that serializes as `file:////C:/x/y`, and
parsing that gives `file:///C:/x/y`: a different path. The cause is that
`parse_file` drops every leading slash of the path instead of one. 76 of
660,000 mutated URLs showed it. No panic.

## Checks by phase

### Phase A: it builds from nothing

| Check | Result |
|---|---|
| fresh clone of `main`, `cargo build --release --no-default-features` | pass: no warnings |
| toolchain pinned by `rust-toolchain.toml` is the one used | pass: rustc 1.97.0 |
| only allowed dependencies without Chromium | pass: the workspace crates, `libc`, and `rustls` with its own dependencies (`ring`, `rustls-pki-types`, `rustls-webpki`, `subtle`, `untrusted`, `zeroize`, `once_cell`, `getrandom`, `cfg-if`) |
| what the Chromium engine adds | pass: `cef` and `cef-dll-sys` only |
| `unsafe` code | pass: kelp has `#![forbid(unsafe_code)]` and none; elsewhere 21 uses in 3 files: `cs-term/src/tty.rs` (18, termios, ioctl, poll, signals), `cellsurf/src/paths.rs` (2, `kill(pid, 0)` to see whether a Chromium profile is in use, and `dup2` to send standard output and error to the log file), `cs-cef/src/client.rs` (1, the paint buffer Chromium hands over) |

### Phase B: static gates

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --workspace --all-targets --release -- -D warnings`, with and without Chromium | pass |
| `cargo doc` with warnings as errors | **fail: F1**, fixed |
| `TODO`, `FIXME`, `todo!`, `unimplemented!` in `crates/` and `tools/` | pass: none |

### Phase C: the automated tests

| Check | Result |
|---|---|
| `cargo test --workspace --release`, three times | pass: 198 tests each time, nothing flaky |
| `cargo test --workspace` in debug (overflow checks and debug assertions on) | pass: 198 |
| `--test-threads=1` | pass: 198 |
| `KELP_GC_STRESS=7` and `=1` for kelp and cs-native | pass: 92 each |
| `CELLSURF_NET_TESTS=1` (live HTTPS through the proxy) | pass: 48, including `live_https_through_proxy` |
| `CELLSURF_E2E_CEF=1` end-to-end, including Chromium | pass: 7 |

### Phase D: test262 is honest

| Check | Result |
|---|---|
| two full runs give identical results | pass: 82,743 runs over 48,882 files, byte-identical JSON |
| the committed results match a fresh run | **fail: F2**, fixed |
| `--failures`: every failing file has a root cause | pass: 2,663 failing files, 0 unclassified, 0 unused rules |
| the runner cannot pass a broken test | pass: 13 planted tests (a failing assertion, a parse-negative test that parses, a runtime-negative test throwing the wrong type or nothing, an async test that never finishes or reports an error, an infinite loop, a test failing only in strict mode, a raw syntax error) each failed for the right reason |
| skipped tests are skipped for a real reason | pass: every skipped feature probed is absent from kelp (16 globals and methods) |
| skipping hides no crash | pass: 297 random skipped tests run directly, 0 crashes, 0 hangs |
| single runs agree with the full run | pass: 40 passing and 40 failing files re-run one at a time, 0 differences |
| arithmetic of the published tables | pass: 0 wrong rows |
| the suite commit CI pins is the one tested locally | pass: `91c70759` |

### Phase F: hostile input (in progress)

**Hostile pages.** 46 pages rendered headlessly by the native engine under
a 4 GiB memory limit and a 60 s clock; a page is handled when the process
exits 0 with an image.

| Sweep | Handled |
|---|---|
| first run | 38 of 46 |
| after F4 to F8 | 43 of 46 (the three left are F9) |

Handled from the start: an endless loop, plain and caught-then-rethrown
recursion, a 10⁹-element array, array growth without end, catastrophic
regular expressions, 100,000-deep JSON and source nesting, 100,000 `fetch`
calls, a mutation observer that mutates, getter and `toString` recursion,
prototype cycles, generator abuse, 100,000 alerts, storage filled to the
quota, 2,000 synchronous requests, 100,000 nested `div`s, a million
siblings, deep tables, flex containers and floats, 2 million entities,
absurd CSS sizes, 100,000 rules, 10,000-level selectors, `var()` cycles and
a `var()` expansion bomb, a stylesheet importing itself, and a page of
corrupt and oversized images and a random font.

**Corrupt files.** See F12 to F14: 880,000 mutated images and compressed
streams, clean after three fixes.

**Parser campaign.** Seeded mutations of real inputs through the parsers
that read untrusted data:

| Parser | Inputs | Panics |
|---|---|---|
| TrueType fonts (parse, metrics, outlines) | 6,000 | 0 |
| HTML (parse, serialize, parse again) | 12,000 | 0 after F15 (29 in the first 1,200 before) |
| CSS (style sheets, component values, selectors) | 24,000 | 0 |
| URLs (parse, join, percent- and form-decoding) | 660,000 | 0 (76 fail the round trip: F16) |
| JavaScript (parse, compile, run for 100 ms) | 12,767 | 0 |

Still to do in this phase: a campaign through the whole pipeline (style,
layout, paint), the hostile pages against a debug build, the terminal input
parser, `data:` URLs and character sets, and a sweep of the DOM API with
awkward arguments.

### Phases E, G, H, I
Open. Results are added here as each part is done.
