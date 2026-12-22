# Verification report

**Status: complete.** Started 2026-11-14; finished 2026-11-29. Every
phase is done. What is still open is listed in HANDOFF.md §4.10.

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
| E | each milestone still does what it claims | done | F42 to F47, F70 to F79, F90 to F94 |
| F | hostile pages and corrupt files cannot hurt the browser | done | F4 to F16, F36 to F38, F40, F41, F50 to F56, F9 |
| G | the documents tell the truth | done | F75 and F78 fixed, and every document corrected |
| H | CI and repository history | done | F78 |
| I | a second reading of the riskiest code, each suspicion confirmed by a failing test before any fix | done | F17 to F28, F30, all fixed |

**72 findings: 12 critical, 21 major, 35 minor, 4
documentation (F79 is not counted: it is F50, found twice). 67 are
fixed, 1 is reduced (F77) and 4 are open (F3, F11, F43, F47; F43 and F47 are
recorded with a recommendation).**

Numbering: F1 to F29 were found in part 1. Part 2 used F30 to F38
(network hygiene), F40 to F47 (terminal and shell) and F50 to F56 (the
page pipeline). F70 to F79 come from read-only checks of the running
browser against Chromium and the documents, and F90 to F94 were found
while fixing those. F95 to F99 were found afterwards by the fuzzer (audit A2). F39, F48, F49, F57 to F69 and F80 to F89 are unused.

F95 to F99 are outside the verification pass: they came from audit A2's
first campaigns (`crates/cs-fuzz`), all in the HTML tree builder, tokenizer
and serializer of `cs-html`. Each has a unit test in `cs-html` and its
minimised input in `crates/cs-fuzz/corpus/html/`.

The code review of this pull request found that four fixes were
incomplete (F5, F20, F26, F28), and a debug build of the corrupt-file test
found two more JPEG faults (F12 to F14). Each is completed by a follow-up
commit named under its finding.

The most serious of part 1 fall in four groups:
- **A page or a file could end or freeze the browser:** a tag with a
  non-ASCII attribute name (F15), a script that recursed without loops
  (F4), deeply nested CSS (F8), an oversized GIF frame (F13).
- **A local or remote page could reach files it must not:** a local page
  read any file with `fetch('..%2f…')` (F17) or after `pushState` (F18); a
  server's redirect delivered local files to web pages (F20); web pages
  loaded local scripts, styles and images directly (F21) and could send
  the user to local files (F22).
- **A page could control the terminal:** its title, console output and
  alerts reached the terminal as escape sequences, enough to write the
  clipboard (F23).
- **One response could stop the browser's networking or its workers:** a
  cookie lifetime that overflowed (F24), panics in worker threads (F25),
  and a response reader whose limits could be overrun (F28).

F9, a page ending the browser by using up memory, was the most important
open one; it is fixed by a memory budget (below).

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
| F9 | major | nothing caps document size, DOM size or script memory | fixed (memory budget, `cs-mem`) |
| F10 | minor | unbounded string doubling panics inside the engine | fixed in `eaf18e7`; relatives F52, F53 |
| F11 | minor (speed) | timer and history storms take 30 s to settle | open |
| F12 | major | JPEG: a corrupt Huffman table indexed out of bounds | fixed in `90bf763` |
| F13 | critical | GIF: a frame could claim 65,535 × 65,535 pixels | fixed in `90bf763` |
| F14 | minor | GIF: a file cut after 10 bytes read out of bounds | fixed in `90bf763` |
| F15 | critical | the HTML tokenizer sliced strings inside multi-byte characters | fixed in `f5e6eaa` |
| F16 | minor | some `file:` URLs change when serialized and parsed again | fixed in `0ca7eaf` (F32) |
| F17 | critical | a `file:` page could read outside its directory with an encoded slash | fixed in `176044d` |
| F18 | critical | `pushState` let a `file:` page move to any `file:` address, and then read there | fixed in `6bbe96c` |
| F19 | major | the document base did not follow `pushState` or fragment navigation | fixed in `6bbe96c` |
| F20 | critical | redirects were followed to `file:`, `data:` and other schemes | fixed in `5572192` |
| F21 | major | classic scripts, style sheets and images had no request policy | fixed in `33bd459` |
| F22 | major | page content could navigate the tab to a local file | fixed in `561c716` |
| F23 | critical | page text reached the terminal as escape sequences | fixed in `ba4a77c` |
| F24 | critical | one cookie header with a huge `Max-Age` stopped all networking for the session | fixed in `9570b3a` |
| F25 | major | worker threads had no panic containment, and a poisoned lock spread one failure to every later request | fixed in `c5336c1` |
| F26 | major | a panic anywhere outside JavaScript ended the whole browser | fixed in `826ce72` |
| F27 | major | cookies set by script could add headers to later requests; the cookie jar had no limits | fixed in `6e90dad` |
| F28 | major | the HTTP reader and the local-file loader could exceed their limits or wait for ever | fixed in `00adf64` |
| F29 | minor (test) | the test `xml_http_request` depended on the order requests arrived in | fixed in `64d4d0c` |
| F30 | major (privacy) | the Referer carried credentials and full addresses to other sites | fixed in `b36fc51` |
| F31 | major (privacy) | any host starting with `127.` counted as this computer (proxy and mixed-content rules) | fixed in `ba98cad` |
| F32 | minor | `file:` URLs lost the empty segments at the start of their path (F16) | fixed in `0ca7eaf` |
| F33 | minor | a URL host could keep a `:`; text after `]` and `+port` were accepted | fixed in `6d3e65b` |
| F34 | minor | cookies from IP addresses matched other addresses by suffix | fixed in `9e9494d` |
| F35 | doc | the README did not say the cookie jar has no public-suffix list | fixed in `5410aef` |
| F36 | minor | `data:` URL MIME types and the base64 flag were read differently from Fetch | fixed in `74be4a6` |
| F37 | minor | UTF-16 text dropped an odd trailing byte instead of giving U+FFFD | fixed in `84a2ed9` |
| F38 | minor | ISO-8859-15 was decoded as windows-1252 | fixed in `05ab3c0` |
| F40 | minor | the rest of an over-long escape sequence was typed as keys (browser commands) | fixed in `9eb2e10` |
| F41 | minor | a bracketed paste was collected without limit | fixed in `1856add` |
| F42 | minor | `gg` and `G` scrolled without a `scroll` event | fixed in `4a18e1b` |
| F43 | minor | `--dump-layout` ignores `--no-js` and `-v` | open (recorded) |
| F44 | minor | the starting zoom from `--zoom` or the config was not normalised like `:zoom` | fixed in `2152c01` |
| F45 | minor | the config file's `fps` overrode `--fps` | fixed in `63bbb35` |
| F46 | minor | the window title a page set stayed after exit | fixed in `e2ffe6f` |
| F47 | minor (design) | after the 30 ms escape timeout a partial reply is typed as keys | open (recorded) |
| F50 | critical | a huge `font-size` rasterized one glyph into a multi-gigabyte buffer (abort) or looped for ever; the glyph cache had no byte limit | fixed in `944cad7` |
| F51 | major | a deep clone reset scripts' "already started" flag and form state below the root; a page cloning its body re-ran its scripts until memory ran out | fixed in `84aad5f` |
| F52 | critical | natives that build strings (`concat`, `join`, `JSON.stringify`, `replaceAll`, rope flattening…) had no length limit: multi-gigabyte allocations aborted the process | fixed in `67c7112` |
| F53 | critical | natives never checked the script deadline, so a script looping inside them froze the browser | fixed in `7a1acef` |
| F54 | minor | a rectangle far past the canvas overflowed `i32` (debug builds only) | fixed in `b5fb72b` |
| F55 | major | CharacterData offsets were not WebIDL unsigned longs: `replaceData(undefined, 0, "x")` doubled a node's text, offsets past the end never threw | fixed in `97f5934` |
| F56 | minor (test) | the test `fetch_same_origin` depended on request order | fixed in `b627ff3` |
| F70 | minor | in screenshot mode, Chromium's own diagnostics were printed over the terminal | fixed in `a863e3f` |
| F71 | minor | flex `row-reverse` and `column-reverse` kept source order | fixed in `2a17dc2` |
| F72 | minor | the deprecated system colours were unknown, so fieldsets had no border | fixed in `d2eebfe` |
| F73 | minor | negative `line-height` and `padding` were accepted; infinite lengths reached layout as NaN | fixed in `23c3c24` |
| F74 | major | text inside an element with `opacity` < 1 was never painted | fixed in `8aed13f` |
| F75 | doc | HANDOFF's 5,000-div layout time was out of date | fixed in `cdf1368` |
| F76 | minor | no WHATWG IPv4/IPv6 host parsing; `new URL` trimmed Unicode white space | fixed in `53eecf2`, `65bbe07` |
| F77 | minor (privacy) | the Chromium engine contacted Google services by itself, partly around the proxy | reduced in `a863e3f`: two requests remain, documented |
| F78 | doc | CONTRIBUTING described CI more broadly than it is | fixed in `942c61e` |
| F79 | critical | one glyph at a huge `font-size` aborted the browser | same defect as F50, fixed there |
| F90 | major | positioned or translucent replaced elements (images, form controls) painted no content | fixed in `321589e` |
| F91 | minor | a translucent box's border showed through its background | fixed in `9707692` |
| F92 | minor | an invalid value set through `el.style` replaces the valid one | fixed with audit A4 (`CSS.supports` checks values) |
| F93 | major | find-in-page cannot match a phrase that spans words | fixed |
| F94 | major | Back after an in-page link stayed at the link's target | fixed in `88fc1ff` |
| F95 | minor | `<noscript>` text was escaped when serializing a document parsed with scripting (the specification says raw), so `&amp;` grew every round trip | fixed, found by the fuzzer (A2) |
| F96 | minor | after an end tag popped an svg or math element the tokenizer stayed in foreign mode and kept tag-name case | fixed, found by the fuzzer (A2) |
| F97 | minor | `</br>` and `</p>` did not leave foreign content as the specification says | fixed, found by the fuzzer (A2) |
| F98 | minor | a formatting end tag matched an entry before the last marker: an outer `<b>` was closed from inside a caption, applet or object | fixed, found by the fuzzer (A2) |
| F99 | major | the simplified adoption agency algorithm closed the wrong element; replaced with the specification's | fixed, found by the fuzzer (A2) |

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

Completed after review (`3f0db7d`): the clause merges identical elements
only, and each new formatting element was still compared with every
earlier one, so elements that all differ (`<b id=1><b id=2>…`) stayed
quadratic: 40,000 nested took 12.4 s. The entries after the last marker
are now limited to 512 (the tree depth limit, beyond which elements could
not be rebuilt as nesting anyway). Test:
`distinct_formatting_elements_stay_linear`. A page can still make every
paragraph rebuild up to 512 distinct elements, as the specification
requires; only a cap on document size (F9) bounds that.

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

### F9: no resource limits (fixed)
Four hostile pages ended the process by exhausting memory under a 4 GiB
limit (exit 134, the allocator's abort):
- a 50 MB text node (shaping it took 1.6 GB of glyphs, and laying it out
  copied them: about 117 bytes of memory per byte of text);
- `for (;;) document.write("<p>x</p>")`;
- `innerHTML` set to a 200 MB string (the node array doubled to 4 GB);
- a body that clones and appends itself 40 times (the same).

Rust aborts on allocation failure and nothing can catch that, so the
engine now stops a page *before* memory runs out, and reuses the F26
containment to end it: a panic in page work becomes a failure page, and
dropping the page gives its memory back.
1. **Counting:** the `cellsurf` binary's global allocator is
   `cs_mem::Counting`, which counts live heap bytes (for the process and
   per thread) and never fails on its own account. The limit is 1 GiB of
   heap by default; `--memory-limit MIB` or `memory_limit` in the config
   change it (0 turns it off).
2. **Safe points:** the HTML tree builder (every 4,096 tokens), DOM node
   creation, the layout box builder (every box) and the end of every tab
   step check the count; over the limit, the page is stopped ("the page
   used too much memory"). Scripts check it with their deadline: over the
   limit a collection is asked for, and if the heap is still over a few
   checks later the script is stopped with "Out of memory", which `catch`
   cannot hold, like the time limit.
3. **Single large allocations** whose size the page controls are checked
   before they are made, since one can be larger than all the memory left:
   a growing node array, a growing text node, a text's glyphs and the
   copies line fragments take of them.
4. **Caps:** 64 MiB of input per document, `document.write` included
   (more is dropped, with a console warning); markup given to
   `innerHTML`, `outerHTML`, `insertAdjacentHTML`, `createContextualFragment`
   and `DOMParser` over 64 MiB throws `QuotaExceededError`; at most
   1,000,000 nodes per document. String length was already capped (F10,
   F52), as were images (F13) and glyphs (F50).

The text page is now stopped rather than shown: its cost of about 117
bytes per byte of text (one glyph record per character, copied per line
fragment) is a layout efficiency problem, recorded for later; with the
budget it can no longer end the browser.

Tests: `memory_limits_stop_the_page_not_the_browser` (cs-native: the
text, write, clone and heap pages are stopped under a 256 MiB per-thread
limit, the tab and a second tab go on, and the `innerHTML` page catches
`QuotaExceededError`), `memory_budget_stops_scripts` (kelp), `node_cap`
(cs-dom), `input_is_clipped` (cs-html) and cs-mem's own. End to end,
`tools/hostile-memory.sh` renders the four pages and a growing script
heap under `ulimit -v 4194304`; each exits 0 with an image. CI runs it.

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

Completed later (`25e974e`): the same test in a debug build, with overflow
checks on, found two JPEG faults that release builds hide by wrapping: a
corrupt Huffman symbol used as a coefficient size asked the bit reader for
more bits than it holds, and a successive-approximation shift of 15
overflowed. Sizes over 16 and shifts over 13 are now errors, as the
standard allows no more. `CORRUPT_ROUNDS=20000` is clean in debug.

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

### F17: the `file:` directory rule and encoded slashes
A `file:` page may read files in its own directory tree and nothing else.
The rule looked for `..` segments in the *encoded* path, but the loader
percent-decodes the whole path before opening the file. So
`fetch('..%2fsecret.txt')` was one harmless-looking segment that decoded
into a traversal. Test `file_pages_cannot_escape_their_directory` tries 14
spellings through `fetch`, synchronous `XMLHttpRequest` and `import()`;
before the fix nine attempts returned the file's contents (`..%2f`,
`..%2F`, `%2e%2e%2f` and `data/..%2f..%2f` with fetch and XHR, and
`import('./..%2fsecret.js')`). The rule now compares decoded paths and
refuses encoded separators and NUL outright.

Not changed, and worth deciding later: a symbolic link inside the
directory is followed, and Chrome and current Firefox refuse `file:` to
`file:` reads from scripts altogether, so this rule is more permissive
than theirs even when it works.

### F18 and F19: `pushState`
`history.pushState` compared origins, and every `file:` page has the same
opaque origin (so does every `data:` page). With the real binary on
`main`, a local page ran

```js
history.pushState(null, '', 'file:///etc/x');
fetch('file:///etc/hostname').then(r => r.text())
```

and printed the file: the address bar showed `file:///etc/x`, and the
directory rule (F17) took `/etc/` for the page's own directory.
`pushState` now follows the HTML standard's "can have its URL rewritten":
path, query and fragment on http(s) pages, query and fragment on `file:`
pages, the fragment elsewhere; scheme, credentials, host and port never
change. Tests: `push_state_keeps_a_page_where_it_is`, `cors::url_rewriting`.

The same test showed F19: after a `pushState` the document's base address
stayed at the old URL, so relative links and requests resolved against it
(single-page applications rely on this). The base now follows the address
unless a `<base href>` fixed it.

### F20: redirects to other schemes
The HTTP client followed a `Location` header whatever its scheme. In the
test a server answered `302 Location: file:///tmp/…/secret.txt` and the
client returned `200` with the file's contents; in the engine, a page
served over http had `<script src="/to-js">`, the server redirected to a
local `.js` file, and the script ran in the web page. A navigation through
such a redirect displayed a local page. A redirect to anything but `http`
or `https` is now an error. Tests: `redirects_only_lead_to_http`,
`redirects_cannot_reach_local_files`.

Completed after review (`f60b1b2`): `fetch` and XHR follow redirects
themselves, hop by hop, so the client's rule did not cover them. Each
hop's request policy still refused `file:` for web pages, but a redirect
to `data:` was followed and its body was readable; Fetch makes any
redirect to a non-HTTP(S) scheme a network error, and now it is one.
Test: `fetch::tests::redirects_lead_to_http_only`.

### F21: no policy for ordinary subresources
The request rules were applied to module scripts and to `fetch` and XHR
only. Classic scripts, style sheets, `@import` and images were requested
without any check. In the test a page served over http named `file:///…`
in a `<script src>`, a `<link>`, an `@import`, an `<img>` and a CSS
background; the page's state afterwards was
`string | rgb(1, 2, 3) | rgb(4, 5, 6) | 2`: the local script had run, both
local style sheets were applied and the local image had loaded. An https
page could equally load an http script.

New rule `cors::may_load`, applied before each request and again to the
response's final address: local files for local pages only (from any
directory, as in every browser: this is loading, not reading); http
targets refused on https pages unless loopback; `data:` allowed; other
schemes refused. Each refusal is reported once in the console.
Test: `web_pages_cannot_load_local_subresources`.

Checked and not a defect: when a local page loads a file outside its
directory as a script and it fails to parse, the error text goes to the
user's console only; the page's `window.onerror` is not called.

### F22: page content navigating to local files
Navigation had no notion of who asked for it. A web page moved the tab to
a `file:` address with `location.href` (and `assign`, `replace`), a link, a
GET or POST form, and opened one in a new tab with `window.open`,
`target=_blank` or a middle click. Every navigation and new-tab request
from page content now passes one check that refuses `file:` targets unless
the current page is itself local. The address bar, reload and history are
unchanged. Test: `web_pages_cannot_navigate_to_local_files` (nine routes).

### F23: escape sequences from page text
The shell shows page-supplied text as terminal text: titles in the tab
bar, console output, alerts, bookmark and history lists. One of the two
writers (`write_spans`) wrote it unfiltered and the other removed C0
controls only. In a pseudo-terminal test with the real binary, a page
whose title was `ESC ] 52 ; c ; <base64> BEL` put exactly those bytes on
the terminal, a working "write the clipboard" sequence. Of six routes
tried, five delivered it intact: the `<title>` element, `document.title`,
`console.log` (as ESC and as UTF-8 C1 controls, which xterm obeys) and
`alert()`. Only a link's address was safe, because URLs are
percent-encoded. The bookmarks file stored the raw bytes, so the sequence
was replayed whenever the list was shown, or the file printed.

`cs_term::text::safe_text` now turns C0, DEL and C1 controls and the line
separators into spaces and drops bidirectional controls (which can
disguise an address); all three writers use it; bookmarks and history are
stored clean; and the command-line dump mode (`-v`), which printed console
messages raw, escapes control characters. Tests: `text::tests` (17 hostile
strings) and `page_text_cannot_inject_terminal_sequences`, which also runs
against Chromium when the CEF tests are enabled.

### F24: a cookie lifetime that overflowed
A response header `Set-Cookie: a=b; Max-Age=9223372036854775807` made the
cookie jar add 292 billion years to the current time, which panics. The
panic happened on a fetch worker while it held the jar's lock, so the lock
was poisoned and every later request panicked as well: in the test, 0 of 7
requests completed after the one bad header. `Expires` dates with fields out
of range (year 99999999999, hour 99999999) took similar paths. Lifetimes are
now capped at 400 days (as RFC 6265bis and browsers do), date fields are
checked against RFC 6265's ranges, and the arithmetic is checked.
Tests: `cookies::tests` (lifetimes and dates),
`a_hostile_cookie_does_not_stop_the_network`.

### F25: worker threads and panics
The fetch and image-decoding workers ran their jobs without containment: a
panic killed the worker for the rest of the session, the lock it held
stayed poisoned for everyone else, and the panic hook, meant for a crash of
the whole program, restored the terminal while the browser kept running,
leaving the screen unusable. Each job now runs under `catch_unwind` and a
panic becomes an error result for that job; locks in `cs-net` and
`cs-native` recover from poisoning; and the hook leaves the terminal alone
for a panic that is contained. Test: `workers_survive_a_panic`.

### F26: failures outside JavaScript
Only page scripts ran under containment. A panic in parsing, style, layout,
paint or input handling (F15 was one) ended the whole browser, with every
tab in it. Every entry point of the native engine now runs inside
`TabCore::contained`: a failure ends that page only, which is replaced by
an error page ("This page made the engine fail", with reload and
open-in-Chromium hints), reports `Crashed`, keeps its history, and leaves
other tabs untouched. Test: `engine_failures_are_contained_to_the_page`
(test-only triggers make parsing, rendering and mouse handling fail).
Allocation failures still abort the process; that is F9.

Completed after review (`f67e609`): the error page that replaces a failed
page was itself built outside any containment, so a second failure there
would still have ended the browser. It now has its own boundary, and the
tab stays empty if it fails (a test-only trigger checks this).

### F27: cookies from scripts and header injection
`document.cookie = "a\r\nX-Injected: 1=b"` stored the line break, and the
next request to the site carried a forged header: the test server saw
`x-injected: 1=b`. Cookie names and values with control characters are now
ignored, as RFC 6265bis requires, and the jar has the limits browsers have:
4,096 bytes per cookie, 180 per domain, 3,000 in total, expired cookies
purged. Test: `cookies_set_by_scripts_cannot_add_request_headers`.

### F28: the HTTP reader's and local files' limits
- A chunk size near `u64::MAX` overflowed the body-size check: in release
  builds the 64 KiB limit of the test was skipped and 100 KB more were read;
  debug builds panicked.
- A chunk-size line without an end, or an endless series of `100 Continue`
  responses, was read for ever.
- Local files had no size limit at all: `file:///dev/zero` was read until
  memory ran out, and a named pipe blocked a worker for good.

Now: lines are limited to 8 KiB, at most 32 interim responses are
accepted, sizes are checked without overflow, and local files are checked
first (regular files only) and read up to the limit. Tests:
`broken_responses_fail_cleanly`, `local_files_are_read_with_limits`, and a
seeded campaign of mutated responses (`mutated_responses_never_panic`;
18,000 in release and 3,000 in debug were clean after the fix).

Completed after review (`ce55bd7`): the line limit was checked only while
waiting for a line's end, so a longer line that arrived whole, with its
CRLF, in one read (up to 16 KiB) was accepted. Now any line over the limit
fails.

### F29: a test that depended on request order
`xml_http_request` assumed the first `GET /data.json` the test server saw
was the one carrying a custom header. With three copies of the suite
running at once, another request sometimes arrived first: 6 failures in 36
runs. The test now looks for the matching request: 0 failures in 36 runs.

### F30 to F38 and F76: network hygiene (part 2)
- **F30, the Referer.** Navigations sent the whole previous address,
  including any `user:password@`, to other sites, kept it unchanged across
  redirects, and sent one for typed addresses; `document.referrer` showed
  the same. Now `cs_net::http::referrer_for` applies browsers' default
  policy (strict-origin-when-cross-origin) at the start and at every
  redirect, and typed addresses send none. Page-set policies
  (`Referrer-Policy`, `rel=noreferrer`) are not implemented: recorded.
- **F31, "127." hosts.** Any host starting with `127.` counted as this
  computer, so a page loading `http://127.0.0.1.attacker.example/` made
  cellsurf skip the configured proxy (revealing the user's address) and the
  mixed-content rule. Only real loopback addresses count now.
- **F32 (F16), F33, F76, URLs.** `file:` URLs lost leading empty path
  segments; the host/port split used the last `:`; text after `]` and
  `+port` were accepted; IP hosts were treated as names (`127.1`,
  `0x7f.1`, `[0::0:1]` kept as written, so one host had several origins);
  `new URL` trimmed Unicode white space. Hosts are now parsed and written as
  the URL Standard says, and the parser campaign shows 0 unstable round
  trips in 660,000 and 3.3 million inputs (76 before).
- **F34, cookies on IP hosts.** `Domain=2.3.4` set by 1.2.3.4 reached
  10.2.3.4; IP hosts now match exactly.
- **F35.** The README now says the cookie jar has no public-suffix list
  (`Domain=co.uk` cookies reach every `.co.uk` site); the list itself is
  design work.
- **F36 to F38, text decoding.** `data:` MIME types and `; base64` follow
  Fetch; UTF-16 ending on an odd byte gives U+FFFD; ISO-8859-15 is its own
  encoding. New seeded campaigns (`crates/cs-net/tests/corrupt.rs`) run
  1,000,000 inputs per target clean in release and 200,000 in debug.

### F40 to F47: terminal and shell (part 2)
- **F40.** An escape sequence longer than the guard (64 B for CSI, 64 KiB
  for strings) was dropped only as far as it had arrived; the rest was typed
  as keys, which are browser commands, and the result depended on read
  sizes. The whole sequence is now dropped.
- **F41.** A bracketed paste was held without limit; the first 1 MiB is
  kept.
- **F42.** `gg` and `G` scrolled without a `scroll` event (the other paths
  that move the page are covered by E's fix, see F94).
- **F44 to F46.** The starting zoom is normalised like `:zoom`
  (`zoom = 150` gave 15,000 %); `--fps` wins over the config file; the
  window title is given back on exit.
- **Recorded:** F43 (`--dump-layout` ignores `--no-js` and `-v`) and F47
  (after the 30 ms escape timeout a partial terminal reply is typed as
  keys).
- New pseudo-terminal tests cover the iTerm2 and half-block demos,
  SIGTERM/SIGHUP/SIGINT restoring the terminal, resizing without stale
  tiles, and every key and mouse action in the README (also in builds with
  Chromium, `0c8e6aa`); a 200,000-round input campaign is opt-in.

### F50 to F56 and F10: the page pipeline (parts 2 and 3)
A seeded campaign mutated real pages and ran each through the whole
pipeline: 2,000 in a release build, 300 in a debug build. Six failed; all
are explained below or by F9.
- **F50 (critical).** A glyph was rasterized at whatever size CSS asked:
  `font-size:1e9px` on a form control asked for an exabyte and aborted the
  browser, very large sizes looped in the curve flattener, and the glyph
  cache had no byte limit. Glyphs larger than 2048 × 2048 pixels are not
  drawn, and the cache starts over above 64 MiB. D's independent F79 is the
  same defect.
- **F51 (major).** Cloning applied HTML's cloning steps to the root only.
  A page whose body script appended a clone of the body re-ran that script
  in the clone, doubling the document until memory ran out; form controls
  in a clone lost their state.
- **F10, F52 (critical).** `s += s` past the string limit panicked inside
  the engine (F10). Its relatives were worse: `concat`, `join`,
  `JSON.stringify` of a shared object graph, `replaceAll`, and reading a
  doubled string all asked for gigabytes and aborted the process. Every
  string builder now checks the limit first and throws a catchable
  `RangeError`.
- **F53 (critical).** The 3 s script deadline (F4) was checked only by
  bytecode: a script spending its time inside natives (for example
  `String()` of a deep array graph) ran for minutes and froze the browser.
  Natives now check it too.
- **F54.** A box far past the canvas on both sides overflowed `i32` when
  its bounds were rounded (debug builds only).
- **F55 (major).** Found by the DOM sweep: the offsets of
  `replaceData`, `insertData`, `deleteData`, `substringData` and
  `splitText` were not converted as WebIDL unsigned longs, so `undefined`
  doubled a text node's content and offsets past the end never threw
  `IndexSizeError`.
- **F56.** A test that depended on request order, like F29.
- **Recorded:** `a.length` above 50,000,000 is ignored silently;
  `setTimeout` with a non-function calls it instead of evaluating it as a
  string; CharacterData methods don't throw `TypeError` for missing
  arguments; `toUpperCase`, `toLowerCase` and `Error.prototype.toString`
  can exceed the string limit by up to three times (without aborting); a
  page of 3,000 huge glyphs takes 22 s to paint, with bounded memory.

### F70: Chromium printing over the terminal in screenshot mode
`cellsurf --engine cef --dump-png …` started Chromium with the user's
standard error, so its child processes printed D-Bus and TLS diagnostics
(38 lines for a local page) over the terminal, burying cellsurf's own
messages. Interactive mode already sent them to the log. Dump mode now does
the same before Chromium starts, and cellsurf's own lines still reach the
terminal. Test: `chromium_is_quiet_and_keeps_to_itself` (with
`CELLSURF_E2E_CEF=1`).

### F77: Chromium's background traffic
Behind a logging proxy, a local page made Chromium contact
`clients2.google.com` (network time), `redirector.gvt1.com`,
`www.google.com` and `update.googleapis.com` within a second, and probe
`dns.google` directly, around the proxy (DNS-over-HTTPS in its "automatic"
mode): 5 requests to 4 hosts and about 12 direct connections. The switches
for background networking, domain reliability, pings and sync, and the
Local State preferences for component updates, network time and
DNS-over-HTTPS, bring that to 3 requests to 2 hosts
(`update.googleapis.com`, `www.google.com`) and no direct connections,
repeated three times. Several other switches and disabled features were
tried without effect. The README states the two that remain, and the test
above fails if any other request appears.

### F71 to F75, F78, F79: from the read-only checks against Chromium (part 3)
Agent D compared both engines page by page and rendered each fixture in
both; these are the differences that were defects.
- **F74 (major).** Text inside an element with `opacity` below 1 was
  never painted: the paint code treated each text fragment as a layer of
  its own and then found nothing inside it. example.com hit this live (it
  fades in translated paragraphs). Text and list markers now paint, at the
  right alpha (127 at 0.5, 191 for 0.5 inside 0.5).
- **F73.** Negative `line-height` and `padding` were accepted (CSS forbids
  them), and `calc(1e308px * 10)` reached layout as infinity, so scripts
  read NaN from `getBoundingClientRect`. Lengths are now clamped like
  Chromium's layout units (±2^25 px) and NaN becomes 0.
- **F71.** Flex `row-reverse` and `column-reverse` reversed twice, keeping
  source order. Exact Chromium positions now.
- **F72.** `threedface` and the other deprecated system colours were
  unknown, so the user-agent rule for `<fieldset>` was dropped and
  fieldsets had no border. The values come from Chromium. Related
  differences (legend placement, captions, disabled buttons, ridge
  borders) were recorded only; audit A4's differential suite now
  measures them (HANDOFF.md §4.9, A4-W1 to W19).
- **F75, F78 (doc).** See Phase G.
- **F79.** Same defect as F50, found independently.

### F90 to F94: found while fixing the above (part 3)
- **F90 (major).** Positioned or translucent images and form controls
  painted their frame but not their content.
- **F91.** At opacity below 1, a box's border colour showed through its
  background.
- **F94 (major).** Back after following an in-page link stayed at the
  link's target instead of returning to where the page was.
- **`scroll` events.** Besides F42, hash changes, `scrollTo`,
  `scrollIntoView`, find, Home/End and history moved the page without a
  `scroll` event. The position is now compared once per frame and one event
  fires when it changed.
- **F92, fixed with audit A4:** an invalid value set through `el.style`
  replaced the valid one (Chromium keeps the valid one). `setProperty`
  now asks the CSS parser (`cs_css::cascade::supports_declaration`), as
  `CSS.supports` does. Test: `style_values_and_bounding_boxes`.
- **F93 (major), fixed.** Find-in-page searched each text fragment alone,
  and layout makes one per word, so no phrase matched. It now searches the
  joined text of each block (`cs-native/src/tab/find.rs`); layout records
  the white space a line end drops. Floats and positioned boxes are
  searched on their own. One match may highlight several rectangles.

### F95 to F99: found by the fuzzer (audit A2)
All in `cs-html`; the `html` target serializes a parsed document, parses
that and serializes again, and the two results must be equal.
- **F95.** `<noscript>` text was escaped on output even for a document
  parsed with scripting, where the specification serializes it raw, so
  each round turned `&amp;` into `&amp;amp;`. `Document` now records the
  scripting flag.
- **F96.** After an end tag popped an svg or math element, the tokenizer
  stayed in foreign mode and kept the case of tag names.
- **F97.** `</br>` and `</p>` in foreign content now leave it, as the
  specification says.
- **F98.** A formatting end tag matched an entry before the last marker,
  so an outer `<b>` was closed from inside a caption, applet or object.
- **F99 (major).** The simplified adoption agency algorithm closed the
  wrong element; it is replaced with the specification's algorithm.

The round-trip check leaves out two kinds of document that the
specification says cannot round-trip: those with `<plaintext>`, and a
form nested in a form.

### Recorded, not numbered
Seen during the pass, judged small, and left with a recommendation in
the agents' notes; HANDOFF.md §4.10 lists them as open:
- **Referrer policies:** only the default policy is implemented;
  `<meta name=referrer>`, `Referrer-Policy` and `rel=noreferrer` are
  ignored (F30's section).
- **Public suffixes:** the cookie jar has no public-suffix list (F35: the
  README says so).
- **Character sets:** `charset::decode` doesn't let a BOM override the
  given encoding (XHR `responseText` with a `charset=`); the
  `<meta charset>` prescan doesn't skip comments; `TextDecoder` has its
  own label table, without Latin-9.
- **URLs:** IDNA has no UTS #46 mapping (full-width digits become
  punycode labels, not an IPv4 address: stricter, not a bypass).
- **Rendering:** the `<legend>` is laid out inside its fieldset, a
  `<caption>` inside the table box, disabled buttons keep black text, and
  `ridge`/`groove` borders are drawn like `outset`/`inset` (F72's section).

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
| part 1, on `main` as it was (`a80be1a`): `cargo test --workspace --release`, three times | pass: 198 tests each time, nothing flaky |
| part 1: `cargo test --workspace` in debug (overflow checks and debug assertions on) | pass: 198 |
| part 1: `--test-threads=1` | pass: 198 |
| part 1: `KELP_GC_STRESS=7` and `=1` for kelp and cs-native | pass: 92 each |
| part 1: `CELLSURF_NET_TESTS=1` (live HTTPS through the proxy) | pass: 48, including `live_https_through_proxy` |
| part 1: `CELLSURF_E2E_CEF=1` end-to-end, including Chromium | pass: 7 |
| the final tree, with Chromium: `cargo test --workspace --release`; debug; `KELP_GC_STRESS=1` and `=7`; `CELLSURF_E2E_CEF=1` | pass: 295; 294; 121 each; 21 |
| the final tree (part 4): `cargo test --release --workspace --exclude cs-cef --no-default-features` | pass: 294 (one is a doc test) |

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

### Phase E: each milestone still does what it claims

| Area | Check | Result |
|---|---|---|
| codecs | our deflate, zlib, gzip and PNG output read by CPython and PIL, and theirs by us (0 B to 1 MiB; levels 1, 6, 9); `--dump-png` images verified by PIL | pass: 1,054 comparisons and 27 images; 5 planted faults caught. Kept as an opt-in test: `CS_CODEC_INTEROP=1 cargo test -p cs-codec --test interop` |
| terminal | pseudo-terminal tests of the demo in every protocol, signals, resizing; one real xterm run under Xvfb (demo, a page: hover, click, type, scroll, quit) | pass, except the window title after exit (F46, fixed); real kitty and iTerm2 not run (no downloaded kitty binary may be run; iTerm2 is macOS-only), covered by the VirtualScreen tests |
| shell | every key and mouse action in the README, pressed in the pseudo-terminal; `--help` against the options `args.rs` parses; every option run once; every config key | 78 checks pass, 9 failed and became F40 to F47; `--help` matches `args.rs` exactly |
| Chromium engine | `--dump-png` of the fixture pages; child processes silent | rendering pass (8 pages); interactive mode silent; dump mode printed Chromium's diagnostics (F70, fixed); background traffic (F77, reduced) |
| network | 117 tricky URLs parsed by both engines | 31 differed: F76, fixed (two differences are Chromium's own departures from the standard) |
| TLS | a self-signed certificate; the same one trusted through `SSL_CERT_FILE`; a wrong host; an expired certificate | pass: rejected, accepted, rejected, rejected |
| User-Agent | the header a server receives, and `navigator.userAgent` | pass: both equal `DEFAULT_USER_AGENT` |
| rendering | the fixture page in both engines at 1280 × 800 | pass: 1.37/255 mean difference (the claim is 1.4); other pages 0.18 to 4.32/255, the differences F71 to F74 |
| layout | `--dump-layout` scanned for NaN, infinities and negative sizes | fail: F73, fixed |
| speed | 5,000 nested `div`s under 200 ms | pass (171 ms), but HANDOFF's 50 ms was stale: F75, now about 80 ms |
| live pages | example.com and a Wikipedia article in the native engine | pass; Chromium not run here (it does not trust the sandbox proxy's certificate authority) |
| kelp | fib(27), a million string appends, parsing 2.8 MB, against the README; `tools/gen_unicode.py` rerun | pass: 85.9 ms (+2 %), 190 ms, 394 to 410 ms (+9 to +14 %, within the 15 % rule); `unicode_data.rs` byte-identical |
| scripts, fetch, CORS, storage | every row of the matrix mapped to a test that asserts it | 11 rows had none: tests added (part 3), none hid a defect; 4 planted faults caught (a missing `Access-Control-Allow-Origin`, the credentials check off, import-map scopes ignored, the mixed-content rule off) |
| panics on page input | every `unwrap`, `expect` and index on page data in cs-html, cs-css, cs-layout, cs-codec, cs-font, cs-net | judged safe or contained (cs-net read in full); F9 (memory) remains |

### Phase F: hostile input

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
| URLs (parse, join, percent- and form-decoding) | 660,000 | 0 (76 failed the round trip: F16 and F33; 0 after the fixes, also in 3.3 million) |
| JavaScript (parse, compile, run for 100 ms) | 12,767 | 0 |

The campaign is kept as `crates/cs-native/tests/campaign.rs`; it runs a
small round by default and `CAMPAIGN=n` for more.

**More campaigns (parts 2 and 3).** Each harness was first shown to catch
planted faults.

| Campaign | Inputs | Result |
|---|---|---|
| whole pipeline (HTML, CSS, script, layout, paint), release build | 2,000 mutated pages | 1,994 handled; the six failures were F50 (3), F51 (2) and one more F9 page (a script doubling the body 25 times) |
| whole pipeline, debug build | 300 new mutants | all handled |
| the hostile pages above plus D's glyph and rendering pages, debug build, timeouts × 5 | 56 pages | 52 handled; F54 (now handled); the three F9 pages still abort; the slowest took 31 s |
| the DOM API with awkward arguments (every function called and every property set on `window`, `document` and the element prototypes) | 189 targets, about 2.8 million calls per seed, 3 seeds | F55, then all pass; no engine failure |
| terminal input (random bytes and mutated real sequences, any chunking) | 200,000 rounds | F40 and F41, then clean; the same bytes give the same events however they are split |
| `data:` URLs, character decoders, hosts | 1,000,000 per target in release, 200,000 in debug | no panic; F36 to F38 and F76 found by comparison |

**F9 still stands.** Three pages (a 50 MB text node, unbounded
`document.write`, a growing DOM) and the doubling script above still end
the browser by exhausting memory: an allocation failure aborts the process,
so per-page containment cannot help. Measured costs: about 119 bytes of
memory per byte of text, 2.8 KB per `document.write` call and 438 bytes
per element created through `innerHTML`. The design sketch for limits is
under F9 above.

### Phase G: the documents tell the truth

`README.md`, `HANDOFF.md`, `ARCHITECTURE.md`, `CONTRIBUTING.md`,
`tools/README.md` and every crate README, checked line by line on the
part 3 tree; every correction is its own commit.

| Check | Result |
|---|---|
| every number re-derived | test counts: 198 → 294 natively (CI's command; one doc test), per crate in HANDOFF §1.10; a build with Chromium adds cs-cef's one test (counted from the source, not run). Timings: `fib(27)` 85 to 86 ms and a million appends 197 to 199 ms (kept), parsing 2.8 MB 407 to 418 ms (0.36 → about 0.4 s), 5,000 nested `div`s 81 to 84 ms (F75: about 80 ms; 20 ms for 5,000 siblings), test262 99 and 107 s ("~100 s" kept). Every limit matched against its constant. CEF 156.0.15 and Rust 1.97.0 match |
| test262 numbers | pass: a fresh run reproduces `RESULTS.md` and `baseline.tsv` exactly (apart from the header); `--baseline`: no regressions. The failure groups in the README and HANDOFF §4.7 were stale (`\p{…}` passes now; RegExp is at 92.7 %, not 57.8 %) and were redone from `FAILURES.md` |
| every fenced command | run where it needs no Chromium: all work once the kelp commands say `--bin kelp` (the crate has two binaries and no `default-run`, so `cargo run -p kelp` failed). Commands that need CEF: not run here. Interactive ones: run as `--dump-png`/`--dump-layout`, or covered by the e2e tests |
| links, anchors and paths | 0 broken in 25 documents; external links: 2 answer 200, github.com answers 403 to this sandbox's proxy (the test262 repository behind it is cloned locally at the pinned commit) |
| HANDOFF §1 (rebuild) | packages, tools and versions present (Ubuntu 24.04.5, gcc 13.3, cmake 3.28, ninja 1.11, Pillow 12.3 from pip, test262 at `91c70759`); its advice for testing without CEF was wrong and is replaced; the fresh clone and the CEF download were not run |
| "not yet" lists | 12 entries sampled (grid, SVG, WebP, transforms, inner scrolling, `Proxy`, typed arrays, WebSocket, IndexedDB and workers, `blob:` URLs, `confirm`/`prompt`, the public-suffix list): still true. Stale ones removed: a module rejection after top-level `await` is reported; the DOM's storage and observers are not stubs; kelp runs page scripts |
| limits stated where users look | the README's "Hostile pages" paragraph lists every limit the pass added, with its value; the crate READMEs name the constants |
| the known errors | F75 and F78 fixed; "hostile pages can't take cellsurf down" now says what holds (panics end the page, F9 still aborts); cs-net's file map has ISO-8859-15; the new test files and their variables are in CONTRIBUTING, the crate READMEs and HANDOFF §1.9 |

No code was changed for the documents. Two code comments are slightly
off and were left: `cascade.rs` calls the properties it reports to
`@supports` "parsed" (nothing parses them), and `tools/gen_fixtures.py`
says it needs only the standard library (its JPEG, GIF and BMP fixtures
need PIL).

### Phase H: CI and history

| Check | Result |
|---|---|
| CI on `main` green, both jobs | pass |
| CI runs what CONTRIBUTING says | fail: CONTRIBUTING described more than CI runs (F78, corrected) |
| the test262 commit CI pins equals the local one | pass: `91c70759` |
| history: secrets, files over 1 MB, Chromium binaries | pass: none |
| `.gitignore` covers `target/`, `.cache/` and agent worktrees | pass |

### Phase I: a second reading of the riskiest code

The code where a mistake is a security problem was read again: the
request policy (`cs-native/src/cors.rs`, `fetch.rs`), the HTTP client and
cookie jar (`cs-net`), storage, the shell's terminal output, and the
places where pages hand control to the browser. Each suspicion was turned
into a test that fails on the code as it was; only then was it fixed.

| Suspicion | Outcome |
|---|---|
| the `file:` directory rule can be bypassed with encoded path separators | confirmed: F17 |
| `pushState` on pages without an origin | confirmed: F18 (and F19 found on the way) |
| redirects to non-HTTP schemes | confirmed: F20 |
| no policy on classic scripts, styles and images | confirmed: F21 |
| page content can navigate to local files | confirmed: F22 |
| page text reaches the terminal unfiltered | confirmed: F23 |
| a local page learns a file's contents from script parse errors | checked, not a defect |
| HTML injection into the start page through bookmark titles | checked, not a defect: titles and addresses are escaped |
| cookie lifetimes overflow | confirmed: F24 |
| worker threads die on a panic and poison shared locks | confirmed: F25 |
| a panic outside JavaScript ends the browser | confirmed: F26 |
| cookies carry control characters into request headers; no jar limits | confirmed: F27 |
| the HTTP reader's limits can be overflowed or never reached | confirmed: F28 |
| the `Referer` header leaks credentials and full addresses | confirmed: F30 (fixed in part 2) |
