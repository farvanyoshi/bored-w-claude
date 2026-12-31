# cellsurf

A **mouse-aware terminal web browser**. Pages are drawn as real pixels with
the **Kitty graphics protocol**, **Sixel** or **iTerm2 inline images** (with a
Unicode half-block fallback for any truecolor terminal), and the mouse works
directly on the page: hover,
click, double-click, drag, wheel, middle-click, right-click menu, and the
back/forward mouse buttons.

Two page engines sit behind one interface:

* **cef** — Chromium via CEF (Chromium Embedded Framework) in off-screen
  rendering mode: the full modern web, V8 JavaScript.
* **native** — a from-scratch engine (HTML, CSS, layout, fonts, image codecs,
  HTTP). It renders and navigates real pages today (see
  [Native engine status](#native-engine-status)). Its JavaScript engine,
  **kelp**, is also written from scratch (see [kelp](#kelp-javascript-engine))
  and runs the pages' scripts.

Everything between the engine's pixels and your terminal — tiling and change
detection, the Kitty and Sixel encoders, the PNG/DEFLATE encoder for iTerm2,
terminal probing, keyboard and SGR mouse decoding, the whole browser UI — is written
from scratch in this repository. See [ARCHITECTURE.md](ARCHITECTURE.md) for
the full software stack. Inspired by
[brow6el](https://codeberg.org/janantos/brow6el).

```
┌ 1:Example Domain ▏ 2:Hacker News ▏ + ───────────────────────────────┐
│ ◀  ▶  ⟳  ⌂  🔒example.com/                                    cef  │
│                                                                     │
│             (the page, as Kitty / Sixel / iTerm2 images)            │
│                                                                     │
│ NORMAL  https://iana.org/help/example-domains       sixel  1/2      │
└─────────────────────────────────────────────────────────────────────┘
```

> **AI agents working on this project:** read [`AGENTS.md`](AGENTS.md) first.

> **Continuing development?** [`HANDOFF.md`](HANDOFF.md) has the project's
> current state, how to set up an identical environment, and a step-by-step
> plan for everything left to do.

## Installing

One command, on Linux and macOS: see [`docs/install.md`](docs/install.md).

## Building

Requirements: Rust (rustup installs the version pinned in
`rust-toolchain.toml`, 1.97.0) and a C compiler.

```bash
cargo build --release
./target/release/cellsurf https://example.com
```

**The Chromium engine is optional and downloaded only when you ask**, with
`cellsurf --install-chromium` or when the installer asks (Linux x86-64
262 MB, Linux arm64 320 MB, macOS about 110 MB; 362 MB on disk on Linux
x86-64). It comes from the CEF project's server and is used only if its SHA-256
is the one built into cellsurf. It goes to `~/.cellsurf/chromium`, or the
directory `CELLSURF_CHROMIUM` names. An interrupted download continues the next
time. With it, plain `cellsurf` uses Chromium; without it, the native engine.

Passkeys don't work yet. In Chromium a request is refused at once, so that a
site can offer a password instead.

When Chromium can't be loaded and you didn't ask for it with `--engine cef`,
cellsurf starts with the native engine. On Linux, Chromium
needs some system libraries (NSS, ATK, libgbm, ALSA, CUPS…): if any is
missing, cellsurf prints the command that installs them.

A native-engine-only build (no Chromium at all):
`cargo build --release --no-default-features`.

**Chromium's own network traffic.** cellsurf turns off what Chromium would
otherwise start by itself: component updates, network-time checks, sync,
domain-reliability reports, hyperlink pings, and DNS-over-HTTPS probing
(which goes around a configured proxy), and Safe Browsing's download check
(which tells Google about every download, and can't answer this build, as it
has no API key). Two requests remain at start-up
that cellsurf has not found a way to turn off in CEF 156: an update check to
`update.googleapis.com` and a connection to `www.google.com`. The Chromium
end-to-end test `chromium_is_quiet_and_keeps_to_itself` fails if anything
else appears.

## Terminals

| Terminal | Protocol picked | Notes |
|---|---|---|
| kitty, Ghostty, WezTerm, Konsole (anything that answers Kitty's graphics query) | Kitty | 24-bit RGB tiles, kept by the terminal; menus and dialogs cover them without re-sending pixels (WezTerm loses covered tiles, so there they are sent again) |
| xterm (`-ti vt340`), foot, mlterm, contour, Windows Terminal, VS Code | Sixel | SGR-Pixels mouse where supported |
| iTerm2, mintty | iTerm2 | PNG tiles, cell-unit placement |
| tmux 3.3+ inside kitty/Ghostty with `set -g allow-passthrough on` | Kitty (Unicode placeholders) | tmux keeps the placeholder text in place |
| the same inside WezTerm, iTerm2, mintty (iTerm2) or a terminal tmux knows has Sixel | iTerm2 / Sixel | drawn around tmux, which wipes them when it repaints the pane (switching windows): add `set -g focus-events on` so that cellsurf redraws |
| tmux without passthrough | half-blocks | tmux's own Sixel support keeps only a few images, too few for a page; `--protocol sixel` tries it anyway |
| anything else with 24-bit color | half-blocks | `▀` with fg/bg colors |

Detection uses DA1, XTVERSION, `CSI 16 t`, XTSMGRAPHICS and DECRQM probes
plus Kitty's graphics query (`ESC _ G i=31,…,a=q`), all answered before a DA1
sentinel. Inside tmux, which keeps such queries to itself, cellsurf asks tmux
for the attached client's terminal, its `allow-passthrough` setting and where
the pane is. After a resize the cell size is asked for again, so changing the
font size works. The name a terminal gives (XTVERSION) beats environment
variables, which other terminals started from it inherit.
Override with `--protocol` or `:protocol kitty|sixel|iterm2|blocks` at
runtime; `CELLSURF_KITTY_PLACEHOLDERS=1` forces Kitty's placeholder mode
outside tmux. For xterm use
`xterm -ti vt340 -xrm 'XTerm*numColorRegisters:256'`.

Without an X11/Wayland display (e.g. over SSH) Chromium runs with its headless
Ozone platform automatically (`--headless` / `--no-headless` to force).

## Keys (NORMAL mode)

| Keys | Action |
|---|---|
| `o` / `O`, `t` | open URL here / in a new tab (`ge` edits the current URL) |
| `f` / `F` | follow a link by hint label (here / new background tab) |
| `j` `k` `h` `l`, arrows | scroll |
| `d` / `u`, `Space` / `PgDn` / `PgUp` | half page / page |
| `gg` / `G` | top / bottom |
| `H` / `L` | back / forward |
| `r` / `R` | reload / reload ignoring cache |
| `J` `K`, `gt` `gT`, `g1`…`g9` | switch tabs |
| `x` / `X` | close tab / reopen closed tab |
| `/`, `n` / `N` | find in page, next / previous match |
| `+` `-` `0` | zoom in / out / reset |
| `B` / `b` | bookmark page / bookmarks list |
| `y` | copy URL (OSC 52) |
| `c` | JavaScript console (evaluate in the page) |
| `gr` | reader view: only the page's article; again for the whole page |
| `e` | the page's text in `$VISUAL` or `$EDITOR` (`vi` without) |
| `gc` | its code blocks there (the one under the pointer, or all) |
| `Ctrl+E` | the focused text box there; what you save goes back into it |
| `gp` | fill in a login from your [password manager](crates/cellsurf/README.md#logins-from-a-password-manager) |
| `E` | open the page in the other engine |
| `i` / `Esc` | INSERT mode (keys go to the page) / back to NORMAL |
| `:` | command: `open URL`, `tabopen URL`, `engine NAME`, `zoom N`, `protocol P`, `js CODE`, `stats`, `q` |
| `?` | help, `q` / `Ctrl-Q` quit |

**In scripts and pipes:** `cellsurf --print md URL` writes a page to stdout
and exits, as `text`, `md` or `json`; add `--reader` for the article alone.
[More](crates/cellsurf/README.md#scripts-and-pipes).

**Watching pages:** `:watch` tells you when the page in front changes, and
`cellsurf --watch URL` waits for a change.
[More](crates/cellsurf/README.md#watching-pages).

The editor gets a temporary copy, and on Linux it is held to the same rule as
cellsurf: it can write only in `~/.cellsurf`, the download folder and `/tmp`.
So it may complain that it can't keep its history, and "save as" elsewhere
fails.

Unbound keys (Enter, Tab, …) go to the page. Clicking a text field switches
to INSERT mode automatically.

**Your own keys:** `:bind gn next-tab` changes a key at once and for good, and
`:keys` lists them all. In the config file it is a line `key gn = next-tab`.
[More on keys](crates/cellsurf/README.md#keys-of-your-own).

**Mouse:** everything in the viewport goes to the page; middle-click opens
links in a new tab; right-click opens cellsurf's menu (Shift+right-click
sends it to the page); click tabs to switch (middle-click closes), the `+`
for a new tab, toolbar buttons, and the URL to edit it.

## Native engine status

`--engine native` (or `E` on any page) uses the from-scratch stack. Working
now: HTML parsing per the WHATWG tree-construction rules; CSS cascade with
`@media`/`@supports`/`@import`, `var()`, `calc()`, nesting; block, inline,
float, flexbox, grid, table and absolute/fixed layout; 2D CSS transforms;
scrolling inside `overflow: auto | scroll` boxes (wheel, keys, scripts);
PNG/JPEG/GIF/BMP/WebP images (WebP lossy, lossless, alpha; an animation
shows its first frame; `<picture>` picks the first `<source>` of a type it
decodes), SVG (inline and as images: shapes, paths, gradients, clip paths,
`use`/`symbol`, dashes, text),
gradients, borders, text decorations, form controls; links, history,
hover/cursor/status, typing into forms and GET/POST submission,
find-in-page, hint mode, and **JavaScript** on our own kelp engine (below).
Not yet: SVG filters and 3D transforms. Pages that
need these work in the Chromium engine — press `E` to compare.

**WebGL** 1 and 2 work in the native engine, drawn in software
([`cs-gl`](crates/cs-gl/README.md)), without antialiasing or compressed
textures. In the Chromium engine they are off unless you start cellsurf with
`--webgl` (Linux only for now; Chromium then runs without a display, as it
does over SSH). Chromium's own sandbox can't hold the process
that then draws, so cellsurf confines it itself; what that does and doesn't
stop is in [docs/SECURITY.md](docs/SECURITY.md).

### JavaScript in the native engine

Each page gets its own kelp VM. Scripts run in document order:
- inline scripts, and external ones (the parser waits for them);
- `defer` and `async` scripts;
- scripts that other scripts insert;
- `document.write` while the page is parsing;
- **module scripts** (`<script type=module>`): they run after parsing, in
  order, with their imports fetched first. Import maps
  (`<script type=importmap>`), `import()` and `import.meta` work, and
  `nomodule` fallback scripts are skipped.

Modules from another site load only if that site allows it (CORS), and a
local `file:` page can import nothing, or with `--file-access` only from its
own folder.

Scripts can make their own requests with **`fetch`** (`Headers`, `Request`,
`Response`, `AbortController`, `navigator.sendBeacon`) and
**`XMLHttpRequest`** (asynchronous and synchronous), with `FormData`,
`Blob`/`File`, `FileReader` and `TextEncoder`/`TextDecoder` for bodies. The
usual browser rules apply:
- a page reads its own site freely, and another site only if that site
  allows it (CORS, including the preflight check for unusual requests);
- cookies go to other sites only when the script asks
  (`credentials: 'include'`) and that site agrees;
- an https page can't fetch plain http, a page from the internet nothing
  on the local network or this computer, and a `file:` page no other file
  (with `--file-access` those in its own folder);
- the site's Content-Security-Policy holds;
- when a request is refused, the reason is in the console (`c`), and the
  script just sees `TypeError: Failed to fetch`.

The DOM is written in JavaScript (`crates/cs-native/src/js/dom.js`), on top
of about 80 primitives in Rust. It covers:
- **Document tree:** nodes, elements and their HTML subclasses, text,
  fragments; queries with CSS selectors; `innerHTML`; `classList`,
  `dataset` and inline `style`; elements by id (and named forms, images,
  embeds, objects and iframes) on `window`.
- **Forms:** values, checkboxes, selects, submission.
- **Layout and style:** layout queries (`getBoundingClientRect`, `offset*`,
  `client*`, scrolling of the page and of scroll containers:
  `scrollTop`/`scrollLeft`, `scrollTo`/`scrollBy`, `scrollWidth`/
  `scrollHeight`, `scroll` events) and `getComputedStyle`.
- **Events:** capture and bubbling, `preventDefault`, inline `on…`
  handlers.
- **Timers:** `setTimeout`, `setInterval`, `requestAnimationFrame`.
- **Window:** `location`, `history.pushState`, URL/URLSearchParams,
  `DOMParser`, `atob`/`btoa`, `matchMedia` (with `change` events when the
  window is resized or zoomed).
- **Storage:** `localStorage` is kept per site, shared by all tabs, and
  saved under `~/.cellsurf/native/storage/` (5 MB per site; other tabs of
  the site get `storage` events). `sessionStorage` belongs to one tab.
  `indexedDB` is kept the same way, up to 50 MiB per site. With
  `--temp-profile` nothing is written to disk.
- **Cookies:** those with an expiry date (which is what keeps you logged
  in) are saved to `~/.cellsurf/native/cookies`, readable by you only, and
  not encrypted. Session cookies are forgotten on exit. Cellsurfs running at
  once share the file without losing each other's logins, though each sees
  the others' only after a restart.
- **Observers:** `MutationObserver` reports changes scripts make to the
  document (child lists, attributes, text).
- **Errors:** uncaught errors and unhandled promise rejections appear in
  the console, and pages can listen for `unhandledrejection`.

**Terminal input becomes DOM events:**
- the mouse gives `mousedown`/`mouseup`/`click`, hover gives
  `mouseover`/`mouseenter`, plus the matching pointer events;
- keys give `keydown`/`keypress`/`keyup`, typing gives `input`/`change`;
- also `focus`/`blur`, `submit`, `wheel`, `scroll` and `resize`.

Following a link, submitting a form or editing text happens only if no
listener cancelled it. The `c` console evaluates in the page and shows its
`console.log` output.

**WebAssembly** 1.0 runs, interpreted, with sign extension, saturating
conversions, bulk memory and multiple results. SIMD, reference types and the
other later additions don't yet.

**Not yet:** Service Workers and the Cache API.

`alert()`, `confirm()` and `prompt()` wait for your answer; in a background
tab `confirm()` and `prompt()` are cancelled at once.

**Hostile pages.** The native engine runs in a process of its own
that can't open your files, connect by itself or start programs; the browser
hands it what it may have ([`docs/SECURITY.md`](docs/SECURITY.md)). A page from
the disk gets web files only (HTML, CSS, scripts, pictures, fonts, sound,
video), and no hidden ones; to see another file, type its address or open its
directory. A failure inside the native engine ends only that page:
a crash in its scripts turns JavaScript off for the page, and a crash
anywhere else (parsing, style, layout, paint, input) replaces the page with
an error page while the other tabs carry on. Page input is bounded:
- **scripts:** each task (a script, an event, a timer) is stopped after
  3 s; a synchronous `XMLHttpRequest` waits at most 10 s; deeply nested
  code or data raises a JavaScript error instead of overflowing the stack;
  concatenation and the built-ins that build strings stop at 2^28 UTF-16
  units with `RangeError: Invalid string length`; a BigInt is at most
  2^20 bits (`RangeError: Maximum BigInt size exceeded`, checked before
  the work, so no single BigInt operation takes more than about half a
  second);
- **HTML:** trees nested deeper than 512 elements are flattened by the
  parser, and anything deeper that scripts build isn't rendered; the list
  of active formatting elements keeps at most three identical entries and
  512 in all;
- **CSS:** blocks and functions nested deeper than 128 levels are skipped;
  lengths are clamped to ±2^25 px;
- **images and text:** images over 64 megapixels aren't decoded, nor
  animation frames past 64 megapixels in all, nor a lossless WebP whose
  Huffman tables would pass 128 MiB; a glyph
  over 2048 × 2048 pixels isn't drawn, and the glyph cache holds at most
  64 MiB;
- **network:** a response may have 256 MiB of body (64 MiB for `fetch`
  and XHR), 128 KiB of head and 8 KiB per chunk-size line, after at most
  32 interim responses; cookies live at most 400 days, hold at most 4,096
  bytes, and number at most 180 per domain and 3,000 in all;
- **terminal:** a bracketed paste keeps its first 1 MiB, and an escape
  sequence that runs on (over 64 bytes of CSI, 64 KiB of OSC, DCS, APC or
  PM) is dropped, never typed.

Memory is bounded too: a page that takes the browser past `memory_limit`
(MiB, or `--memory-limit`; 0 turns it off) is stopped with an error page.
Storms of timers or history entries (10,000 intervals, 100,000 `pushState`
calls) leave the browser alive but take about 30 s to settle
([VERIFICATION.md](VERIFICATION.md), F11).

`--no-js` (or `javascript = false` in the config) turns scripts off.

## kelp (JavaScript engine)

`crates/kelp` is a JavaScript engine written from scratch in safe Rust
(`#![forbid(unsafe_code)]`): lexer → parser → scope analysis and bytecode
compiler → stack VM with heap-allocated frames → mark-and-sweep garbage
collector. Builtins that take callbacks (`map`, `sort`, `Array.from`, the
Promise combinators…) are self-hosted in `src/prelude.js`.

Supported today: the ES2023 language — classes (fields,
private members, static blocks, `super`), destructuring, spread, template
literals, generators, async generators and `for await`, `async`/`await`
with a spec-ordered microtask queue, optional chaining, labeled
statements, `eval`/`Function` (global scope), and **ES modules**:
`import`/`export` in all their forms, live bindings, cyclic graphs,
`export *` and `export * as ns`, namespace objects, top-level `await`,
`import()` (from scripts too), `import.meta` and JSON modules
(`with { type: "json" }`). Builtins: Object,
Function, Array, String, Number, Boolean, Symbol, Error types, Math, JSON,
Promise, Reflect, Map/Set (incl. the ES2025 set methods), WeakMap/WeakSet/
WeakRef (really weak: the collector treats WeakMap entries as ephemerons),
Date (ISO and common human formats), URI functions, `console`, and
**RegExp** on a from-scratch backtracking engine (`src/regex.rs`: lookaround,
named groups, backreferences, `\p{…}`, the `dgimsuvy` flags, Annex B syntax,
a step budget against catastrophic backtracking).

```bash
cargo run --release -p kelp --bin kelp                    # REPL
cargo run --release -p kelp --bin kelp -- file.js         # run a script
cargo run --release -p kelp --bin kelp -- main.mjs        # run a module graph (.mjs, or --module FILE)
cargo run --release -p kelp --bin kelp -- -e '[3,1,2].sort()'
cargo run --release -p kelp --bin kelp -- --dump-bytecode file.js
KELP_GC_STRESS=1 cargo run -p kelp --bin kelp -- file.js  # collect after every allocation
```

### Conformance: test262

The `test262` binary (`crates/kelp/src/bin/test262.rs`) runs
[test262](https://github.com/tc39/test262), the official ECMAScript
conformance suite, against kelp. It runs the `harness`, `built-ins`,
`language` and `annexB` directories:
- each file in sloppy and strict mode, as the suite's rules prescribe;
- each run in a fresh VM;
- each test in a worker process, so a crash costs only that test.

Latest results ([`crates/kelp/test262/RESULTS.md`](crates/kelp/test262/RESULTS.md),
with a per-directory table):

| | files run | pass |
|---|---|---|
| `built-ins` | 17,945 | 99.9% |
| `language` | 23,241 | 99.9% |
| `annexB` | 1,043 | 99.8% |
| `harness` (the suite checking its own helpers) | 116 | 97.4% |
| **total** | **42,345** | **99.9%** (50 files fail) |

**Skipped:** 6,537 more files use features kelp doesn't have yet, mostly
Temporal; also SharedArrayBuffer and Atomics, `import defer`, source-phase
imports, the newer iterator proposals, ShadowRealm and decorators.

`Intl` is en-US only: NumberFormat, DateTimeFormat (IANA time zones),
PluralRules, Collator, RelativeTimeFormat, ListFormat and Segmenter; no
`Intl.Locale`, `DisplayNames` or `DurationFormat`.

**No test crashes or hangs.** The biggest groups of failures
([`FAILURES.md`](crates/kelp/test262/FAILURES.md) gives every failing file
a root cause):
- arrays are dense, so a length past 50,000,000 isn't supported;
- an arrow function can't call `super()` for its constructor;
- lone surrogates in `eval` source;
- `yield*` reads `value` from unfinished inner results.

Early errors (code that must be rejected before it runs) are checked in a
separate pass, `crates/kelp/src/early.rs`.

```bash
git clone --depth 1 https://github.com/tc39/test262 ~/test262
cargo run --release -p kelp --bin test262 -- --root ~/test262                  # everything (~100 s on 4 cores)
cargo run --release -p kelp --bin test262 -- --root ~/test262 built-ins/Array/ # a subset: path substrings
cargo run --release -p kelp --bin test262 -- --root ~/test262 -v language/statements/class/subclass/  # print each run's error
cargo run --release -p kelp --bin test262 -- --root ~/test262 --baseline crates/kelp/test262/baseline.tsv  # exit 1 if any directory lost passes
cargo run --release -p kelp --bin test262 -- --root ~/test262 --summary crates/kelp/test262/RESULTS.md \
    --write-baseline crates/kelp/test262/baseline.tsv                             # refresh the published results
```

`KELP_TEST262=DIR` can stand in for `--root`. `--json FILE` writes every
result, and `--jobs N` and `--timeout SECS` tune the workers.

## Files

`~/.cellsurf/` (or `$CELLSURF_HOME`): `config`, `bookmarks`, `history`,
`cellsurf.log`, `cef.log`, `cef-profile/` (Chromium's profile) and
`native/` (the native engine's: `storage/` with a file per site, and
`cookies`, the persistent ones).
`--temp-profile` uses a throw-away Chromium profile and keeps the native
engine's storage and cookies in memory. Example `config`:

```ini
engine = cef          # or native
protocol = kitty      # force a protocol: kitty, sixel, iterm2 or blocks
javascript = false    # native engine: don't run page scripts
fps = 30
zoom = 1.25
scale = 1.5           # device pixels per CSS pixel (default: cell height / 18)
homepage = https://news.ycombinator.com
dither = true
low_data = auto       # send less over a slow link: auto (on over SSH), on or off
memory_limit = 1024   # native engine: MiB of heap before a page is stopped (0 = none)
key gn = next-tab     # a key of your own (:keys lists them)
```

## Command line

```
cellsurf [--engine cef|native] [--protocol kitty|sixel|iterm2|blocks] [--cell WxH]
         [--fps N] [--zoom F] [--low-data | --no-low-data] [--profile DIR | --temp-profile]
         [--no-js] [--no-sandbox] [--webgl] [--file-access] [URL]
cellsurf --dump-png out.png [--size 1280x800] [--scale 1] URL   # headless screenshot
cellsurf --dump-console log.txt --dump-boxes boxes.tsv URL      # console and element boxes (with or without --dump-png)
cellsurf --dump-layout out.txt URL                               # native fragment tree
cellsurf --demo                                                  # terminal self-test
```

## Tests

```bash
cargo test --workspace                 # unit + pty end-to-end tests
cargo test --workspace --exclude cs-cef --no-default-features   # the same without Chromium, as CI runs it
cargo test -p kelp                     # JS engine: tests/js/*.js and the tests/modules graph (also under GC stress) + the test262 runner's own tests
CELLSURF_E2E_CEF=1 cargo test -p cellsurf --test e2e   # + the four Chromium e2e tests
python3 tools/gen_fixtures.py          # regenerate codec fixtures
```

The end-to-end tests run the real binary in a pseudo-terminal, answer its
probes like a Sixel terminal (xterm) or a Kitty-graphics terminal, inject SGR
mouse/keyboard bytes and decode the emitted Sixel or Kitty images (including
Unicode placeholders) back into a virtual screen.

## Documentation map

| File | For |
|---|---|
| [`README.md`](README.md) | using cellsurf (this file) |
| [`ARCHITECTURE.md`](ARCHITECTURE.md) | how the pieces fit together: the pipeline, crates, kelp's module model, JS in the native engine, terminal protocols |
| [`HANDOFF.md`](HANDOFF.md) | continuing development: current state, rebuilding the environment, the rules, the step-by-step plan |
| [`CONTRIBUTING.md`](CONTRIBUTING.md) | the rules in short |
| [`AGENTS.md`](AGENTS.md) | instructions for AI agents (`CLAUDE.md` and `GEMINI.md` load it) |
| [`VERIFICATION.md`](VERIFICATION.md) | what the verification pass checked, what it found and fixed, and what is still open |
| [`crates/cs-fuzz/README.md`](crates/cs-fuzz/README.md) | the fuzzer: targets, how to run a campaign, how to handle a finding, the regression corpus |
| [`BENCHMARKS.md`](BENCHMARKS.md) | the benchmarks: deterministic work counters (gated in `cargo test`), wall-time results, how to record and check |
| [`crates/README.md`](crates/README.md) | an index of the crates; each crate has its own `README.md` with a file map |
| [`crates/kelp/test262/`](crates/kelp/test262/) | JavaScript conformance results and how to run the suite |
| [`tools/README.md`](tools/README.md), [`tests/README.md`](tests/README.md) | helper scripts and shared test data |
