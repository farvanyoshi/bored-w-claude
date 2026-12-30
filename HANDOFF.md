# cellsurf — handoff: state of the project, environment, and everything left to do

This document is for whoever continues the project. Read it top to bottom
once. It covers:
- what exists;
- how to rebuild the original development environment exactly;
- the rules the codebase follows;
- a step-by-step plan for every remaining piece of work, detailed enough to
  start without asking anyone.

Companion documents:
- [`README.md`](README.md): user-facing usage, keys, terminals and the
  feature list.
- [`ARCHITECTURE.md`](ARCHITECTURE.md): how the pieces fit together.
- [`crates/kelp/test262/RESULTS.md`](crates/kelp/test262/RESULTS.md):
  JavaScript conformance numbers.
- [`CONTRIBUTING.md`](CONTRIBUTING.md): the rules in short.
- [`crates/README.md`](crates/README.md): an index of the crates. **Every
  crate has its own `README.md`** with a file map, its status and how to
  test it, and so do `tools/`, `tests/`, `crates/kelp/tests/` and
  `crates/kelp/test262/`.

The `TODO(handoff)` markers that used to show where M8 part 2 plugs in are
all resolved; the remaining work is described in §4.

---

## 0. Where things stand (2026-11-29)

**Project.** cellsurf is a mouse-aware terminal web browser that draws pages
as pixels (Kitty graphics, Sixel or iTerm2 images, with a half-block
fallback). It has two interchangeable page engines behind one Rust trait
(`cs_api::Engine`/`Tab`):
- **CEF:** Chromium Embedded Framework 156, off-screen rendering.
- **native:** everything written from scratch. That includes HTML, CSS,
  layout, paint, fonts, image codecs, HTTP/1.1 (TLS via rustls), and our own
  JavaScript engine, **kelp**.

**Repository:** `farvanyoshi/bored-w-claude`. Feature work is on the
branch **`claude/friendly-dirac-656yjf`**, merged into `main` through pull
requests (PR #1 brought in everything up to the handoff); the verification
pass also used `claude/verification-part-2`. After a merge, restart the
work branch from `main` and open a new PR for the next stage.

**Commits so far** (oldest first):

| Commit | What |
|---|---|
| `ccd7a05` | M0+M1: workspace, `cs-api` contract, codecs (deflate/inflate/zlib/gzip/PNG) |
| `210f3e8` | M2: terminal layer `cs-term` (probing, input/SGR mouse, Sixel/iTerm2/blocks, tile diff) + `--demo` |
| `6417bdf`, `f2684dd` | M3: CEF engine + the interactive shell; pty end-to-end tests |
| `47502e9` | M4: `cs-net` (URL, HTTP/1.1, rustls, proxy, cookies), `cs-font`, `cs-gfx`, JPEG/GIF/BMP |
| `4072a6e`, `3d0eaa3` | M5: `cs-dom`, `cs-html`, `cs-css`, `cs-layout`, `cs-paint`, `cs-native` (no JS) |
| `08ae080` | M6: kelp core (parser, compiler, VM, GC, builtins) |
| `20281f1` | M7 part 1: kelp RegExp engine, Map/Set/Weak*, Date, Reflect, async iteration |
| `d7e0144` | Kitty graphics protocol (direct placements; Unicode placeholders in tmux) |
| `6aab201`, `2ade6d0` | M7 part 2: test262 runner + published baseline |
| `a821094` | kelp stack guards (deep nesting → JS error, never a Rust stack overflow) |
| `8e20051` | rustfmt of the native-engine crates (formatting only) |
| `f3d3752` | M8 part 1: JavaScript in the native engine (DOM, events, timers, script loading) |
| `ff522ca` | kelp: ES modules (import/export, live bindings, TLA, `import()`, `import.meta`, JSON modules) |
| `7ba0d2f`, `67cbb5e` | the handoff: this document, a README per crate, `tools/xdrive.py`, `TODO(handoff)` markers (PR #1) |
| PR #2 | stage 0: CI, the workspace lint policy, rustfmt everywhere, pinned toolchain |
| PR #3 | stage 1: module scripts in the native engine; GC stress mode made real |
| PR #4 | stage 2a: the request policy engine and `fetch` |
| PR #5 | stage 2b: XMLHttpRequest, `FormData`, `Blob`, text codecs |
| PR #6 | stage 3: storage, MutationObserver, `matchMedia` changes, unhandled rejections (M8 complete) |
| PR #7 | stage 4: kelp conformance round 1 (early-error pass `early.rs`, reserved words, strict-mode literal rules; test262 82.5% → 89.6%) and the first audit fixes (failure report, generator start-up, generated Unicode tables; 92.9%) |
| `claude/kelp-bigint-stacked` | kelp: BigInt (own arbitrary-precision integers in `bigint.rs`), BigInt64Array/BigUint64Array, DataView BigInt methods, on top of Proxy, `with` and direct eval; test262 97.4% → 97.9% (§4.7) |
| `claude/kelp-completion-values` | kelp: statement completion values (UpdateEmpty) in eval and script code; test262 97.9% → 98.1%, +57 files (§4.7) |
| `claude/w1-using` | kelp: explicit resource management: `using`/`await using`, `Symbol.dispose`/`asyncDispose`, `DisposableStack`, `AsyncDisposableStack`, `SuppressedError`; test262 +423 files (§4.7) |
| `claude/stage6-webp` | stage 6, WebP: a from-scratch decoder in `cs-codec/src/webp/` (VP8 lossy, VP8L lossless, `ALPH`, `VP8X`, `ANMF` animation), byte-identical to `dwebp`; `image/webp` in the image `Accept` header; `<picture>` source selection by `type`; the cs-fuzz `webp` target (§4.6) |
| `claude/stage6-svg` | stage 6, SVG: gradients, clip paths, `use`/`symbol` (sprite sheets), dashes, text from glyph outlines; SVG as an image (`<img>`, CSS backgrounds, `data:` URLs) through a small XML parser and `cs_paint::SvgImage`, drawn at the size it is shown (§4.6) |
| PR #8 to #11, and part 4 | the verification pass: everything above checked again, findings F1 to F94, most fixed ([`VERIFICATION.md`](VERIFICATION.md)); the open ones are in §4.10 |

**M8 (JavaScript and Web APIs in the native engine), stage 4 (kelp
conformance round 1) and the verification pass are complete. Next up:
stage 5 (stage E, §4.7: TDZ, `with` and direct `eval`, is done). The audit
follow-ups (§4.9) are all done: A1 the test262 failure report, A2 the
fuzzer, A3 the benchmarks, A4 the differential suite against Chromium. The findings the verification pass left open are in §4.10.
Stage 6 is done: SVG (§4.6 item 4) and WebP (item 5).**

**Tests:** `cargo test --release --workspace --exclude cs-cef
--no-default-features` (what CI runs) passes 620 tests, one of them a doc
test; with Chromium, `cargo test --workspace --release` adds cs-cef's one
unit test. §1.10 has the per-crate counts.

**test262** (test262 `91c70759`): **99.9%** of 42,345 runnable files, 50
failing, 0 crashes, 0 timeouts (2026-12-22). Every failing file and its
cause: `crates/kelp/test262/FAILURES.md`. Skipped features, by how much
real sites use them:

1. `regexp-duplicate-named-groups`: a syntax error kills the whole script.
2. `json-parse-with-source`, `iterator-includes`, `Iterator.prototype.join`,
   `iterator-chunking`, `joint-iteration`, `await-dictionary`: new library
   methods that pages still feature-test.
3. `SharedArrayBuffer`/`Atomics`: needs cross-origin isolation; rare.
4. `Temporal`: new; most sites still use `Date`.
5. `caller`, `IsHTMLDDA` (`document.all`), `cross-realm`: old pages and
   iframes.
6. `tail-call-optimization`, `decorators`, `ShadowRealm`, `import defer`,
   source-phase imports, `import` text/bytes, immutable ArrayBuffer:
   little or no use.

`Intl` is partial (en-US only; no `Locale`, `DisplayNames`,
`DurationFormat`), which matters more to real pages than any of the above.

---

## 1. Rebuilding the development environment

The original work ran in a disposable cloud container. Everything below
reproduces it. Versions are what was installed; newer ones are very likely
fine.

### 1.1 Machine

- Ubuntu **24.04.5 LTS** (noble), x86_64, 4 cores, 15 GB RAM.
- About 25 GB free disk is comfortable: `target/` grows to ~10 GB with
  release and debug builds and CEF.
- macOS should work for the native engine (termios), but the CEF engine and
  all tests were only run on Linux.

### 1.2 System packages

```bash
sudo apt-get update
sudo apt-get install -y build-essential git curl python3 python3-pil webp \
  xvfb xterm imagemagick tmux \
  libnss3 libatk1.0-0t64 libatk-bridge2.0-0t64 libcups2t64 libdrm2 libgbm1 libxkbcommon0 \
  libxcomposite1 libxdamage1 libxrandr2 libpango-1.0-0 libasound2t64 libgtk-3-0t64 \
  fonts-dejavu-core fonts-liberation fonts-liberation2 fonts-noto-color-emoji fonts-freefont-ttf
# optional, for tools/xdrive.py (driving a real terminal under Xvfb):
sudo apt-get install -y python3-xlib
```

What each group is for:
- **`build-essential`:** the C compiler that `ring` (TLS) needs. `cmake`
  and `ninja` are no longer used.
- **`libnss3` … `libgtk-3-0t64`:** Chromium's runtime libraries (the CEF
  engine only).
- **`python3-pil`:** `tools/gen_fixtures.py` regenerates the codec fixtures
  with PIL, and the opt-in `CS_CODEC_INTEROP=1` test uses it. Version 12.3
  was used: in the container, `python3` was Python 3.13 under `/usr/local`
  with Pillow from pip. The apt package is Pillow 10.2, for Ubuntu's own
  Python 3.12.
- **`webp`:** `cwebp`, `dwebp`, `img2webp` and `webpmux`, which
  `tools/gen_fixtures.py` uses for the WebP fixtures (version 1.3.2 was
  used). Only needed to regenerate them.
- **`xvfb`, `xterm`, `imagemagick`, `tmux`:** manual checks in real
  terminals (§1.7). The automated tests don't need them.
- **Fonts:** cs-font does its own font discovery (no fontconfig) under
  `/usr/share/fonts`. Layout tests and the e2e pixel checks were tuned with
  DejaVu and Liberation installed. The original machine also had Noto,
  FreeFont, WenQuanYi, IPA Gothic, JetBrains Mono, Inter and Unifont.

### 1.3 Rust

- The version is **pinned to 1.97.0** in `rust-toolchain.toml`, with the
  `clippy` and `rustfmt` components. rustup installs it automatically the
  first time you run `cargo` in the repo.
- Why pinned: CI treats clippy warnings as errors, and clippy gains lints
  with every release. To move to a newer Rust, change the file in its own
  commit and fix what the newer clippy reports (1.99 already flags
  `chunks_exact` with a constant size in `cs-codec`).
- Minimum is roughly 1.82: the code uses `Option::is_none_or`.
- The workspace uses edition 2021 and resolver 2.

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
```

**rust-analyzer** (optional; the pinned toolchain leaves it out). Once per
machine, inside the repository so that it goes to the pinned toolchain:

```bash
rustup component add rust-analyzer rust-src
```

Without it, `rust-analyzer` (and Claude Code's `rust-analyzer-lsp` plugin)
fails with "Unknown binary". On a 4-core cloud machine it takes about a
minute to index the workspace and uses about 2 GB of memory. It is worth it
to find the uses of a common name (`new`, `decompress`); for a unique name
`grep` finds the same.

### 1.4 The repository

```bash
git clone https://github.com/farvanyoshi/bored-w-claude
cd bored-w-claude
git checkout claude/friendly-dirac-656yjf
```

### 1.5 CEF (Chromium) binaries

- The `cef` cargo feature is on by default. Building needs no Chromium:
  cellsurf opens the library at run time (`crates/cs-cef/src/loader.rs`)
  and downloads it when asked (`--install-chromium`; `crates/cs-cef/src/install.rs`),
  CEF **156.0.35**, 262 MB on Linux x86-64.
- `.cargo/config.toml` sets `CELLSURF_CHROMIUM=.cache/chromium` for
  `cargo run` and `cargo test`; `.cache/` is git-ignored. Get it ahead of
  time with `cargo run --release -- --install-chromium`.
- The download honours `HTTPS_PROXY` and the system's certificates.
- To build the native engine only, with no Chromium at all:
  `cargo build --release --no-default-features`.
- The CEF engine runs in Chromium's sandbox, which root can't have: as root
  in a container pass `--no-sandbox` (the e2e tests do). It is documented in `crates/cs-cef/README.md`.

### 1.6 test262 (JavaScript conformance suite)

Not committed. Clone it next to the repo and pin the commit the baseline
was made with:

```bash
mkdir -p ~/tc39 && cd ~/tc39
GIT_LFS_SKIP_SMUDGE=1 git clone --depth 1 https://github.com/tc39/test262
cd test262
git fetch --depth 1 origin 91c70759363c46557b694792bf34a2551a7af5ba
git checkout 91c70759363c46557b694792bf34a2551a7af5ba
```

- The original machine had it at `/home/user/tc39/test262` (275 MB).
- Point the runner at it with `--root DIR` or `KELP_TEST262=DIR`.
- On a different test262 commit the numbers shift, so regenerate the
  baseline before using `--baseline`.

### 1.7 Real-terminal rig (optional, manual)

The automated e2e tests emulate a terminal in a pseudo-terminal (pty). To
look at the real thing:

```bash
Xvfb :91 -screen 0 1280x900x24 &
DISPLAY=:91 xterm -ti vt340 -xrm 'XTerm*numColorRegisters:256' -geometry 120x40 \
  -e ./target/release/cellsurf --engine native https://example.com &
python3 tools/xdrive.py 'sleep 3 ; move 300 200 ; click ; sleep 1 ; shot /tmp/shot.png'
```

- `-ti vt340` turns on xterm's Sixel support. Seen in the verification
  pass: without a UTF-8 locale xterm shows cellsurf's UTF-8 as Latin-1, so
  add `-u8` (or set a UTF-8 `LANG`); and xterm's default `fixed` font has
  no glyphs for the toolbar's symbols (`◀ ▶ ⟳ ⌂`), which show as boxes (a
  fuller font, `-fa 'DejaVu Sans Mono'`, should help; not tried).
- `tools/xdrive.py` moves and clicks the mouse, types, and takes
  screenshots through XTest; its docstring lists the commands. Open the PNG
  to check the result.
- xterm doesn't answer `CSI 14/16/18 t`, so cellsurf gets the cell size from
  `TIOCGWINSZ` and XTSMGRAPHICS.
- **Checked in real terminals on 2026-12-22**, all from Ubuntu's archive
  (`apt-get install kitty konsole mlterm foot sway grim`), under Xvfb with
  `LIBGL_ALWAYS_SOFTWARE=1` (foot under `WLR_BACKENDS=headless sway`):
  xterm 390 (Sixel), kitty 0.32.2 (Kitty, half-blocks), Konsole 23.08 (Kitty,
  Sixel, iTerm2), mlterm 3.9.3 (Sixel, half-blocks), foot 1.16 (Sixel;
  picture and resize only, its headless compositor gave it no pointer), and
  tmux 3.4 in xterm and kitty, also in a split pane.
  Never run: iTerm2, WezTerm, Ghostty, mintty, contour, Windows Terminal,
  VS Code. What the code does for them comes from their source or documents.
- mlterm shows the toolbar's colours wrong (the page's are right).

### 1.8 Network notes

- The original container reached the internet only through an HTTPS proxy
  (`HTTPS_PROXY`, with a custom CA bundle). Plain-HTTP egress was blocked
  (HTTP 503), so live network tests are opt-in:
  `CELLSURF_NET_TESTS=1 cargo test -p cs-net`.
- cs-net honours `HTTPS_PROXY`/`HTTP_PROXY`/`NO_PROXY` (CONNECT tunnelling)
  and loads root CAs from the system PEM bundle with its own base64 decoder.
  If your TLS is intercepted, install the proxy CA into the system store.
  Never add an option to skip certificate verification.
- Local tests use `127.0.0.1` servers (`TcpListener` on port 0), so they
  need no network.

### 1.9 Environment variables

| Variable | Effect |
|---|---|
| `CELLSURF_CHROMIUM` | where Chromium is installed (default `~/.cellsurf/chromium`; `.cache/chromium` under cargo, via `.cargo/config.toml`) |
| `CELLSURF_HOME` | data directory instead of `~/.cellsurf` (config, bookmarks, history, logs, profiles) |
| `CELLSURF_E2E_CEF=1` | also run the Chromium e2e test (`cargo test -p cellsurf --test e2e`) |
| `CELLSURF_NET_TESTS=1` | run live-network tests in cs-net |
| `CELLSURF_KITTY_PLACEHOLDERS=1` | force Kitty Unicode-placeholder mode (tmux-style) |
| `KELP_GC_STRESS=N` | kelp collects every N allocations, at its next safepoint, however big the heap is (finds missing GC roots). Works for the `kelp` CLI and for cs-native pages. `1` is the strictest |
| `KELP_TEST262=DIR` | default `--root` for the test262 runner |
| `KELP_MODULE=1` | `kelp FILE` runs FILE as a module (same as `--module`/`-m`, or a `.mjs` name) |
| `CELLSURF_TIMING=1` | the native engine prints its restyle, layout and paint times to stderr |
| `CELLSURF_FONT_DIRS` | more font directories for cs-font, `:`-separated |
| `SSL_CERT_FILE` | a CA bundle that cs-net reads instead of the system's |
| `CAMPAIGN`, `ONLY` | rounds per seed and the one target of `crates/cs-native/tests/campaign.rs` |
| `CORRUPT_ROUNDS` | rounds of `crates/cs-codec/tests/corrupt.rs` and `crates/cs-net/tests/corrupt.rs` |
| `HTTP_ROUNDS`, `INPUT_ROUNDS` | rounds of cs-net's mutated-response test and of `crates/cs-term/tests/input_campaign.rs` |
| `CS_CODEC_INTEROP=1`, `CS_CODEC_INTEROP_PNGS=DIR` | turn on `crates/cs-codec/tests/interop.rs` (CPython and PIL), and check every PNG in DIR too |

### 1.10 Check the setup

```bash
cargo build --release                       # builds everything incl. cs-cef
cargo test --workspace --release            # expect all ok
cargo test --release --workspace --exclude cs-cef --no-default-features   # without CEF: 620 tests
cargo test --release -p kelp                # JS engine suites (also under GC stress)
cargo run --release -p kelp --bin test262 -- --root ~/tc39/test262 \
    --baseline crates/kelp/test262/baseline.tsv     # ~100 s; must print "no regressions"
./target/release/cellsurf --demo            # terminal self-test (box follows the mouse)
./target/release/cellsurf --engine native https://example.com
```

Per-crate test counts (after stage 6, SVG and WebP, 2026-12-20, from the native
command above; cs-cef's from its source):

| Crate | Tests |
|---|---|
| cellsurf | 3 unit + 33 e2e (7 drive Chromium and return early without `CELLSURF_E2E_CEF=1`) |
| cs-api | 2 |
| cs-cef | 8 |
| cs-codec | 22 + 1 corrupt + 7 fixtures + 5 interop (they do nothing without `CS_CODEC_INTEROP=1`) |
| cs-css | 42 |
| cs-dom | 2 |
| cs-font | 4 |
| cs-gfx | 12 |
| cs-html | 34 |
| cs-layout | 148 |
| cs-mem | 2 |
| cs-native | 102 + 1 campaign + 1 https |
| cs-net | 22 + 3 corrupt + 8 server |
| cs-paint | 56 |
| cs-term | 36 + 3 input campaign |
| cs-bench | 5 unit + 2 (counter gate, determinism) |
| cs-fuzz | 7 unit + 3 (same seed same log, corpus replay, worker isolation) |
| cs-xdiff | 6 + 1 differential suite (52 pages) + 1 golden suite (42 pages) |
| kelp | 44 unit (+1 ignored) + 5 runner + 31 in `js.rs` (the JS files and more) + 6 modules + 1 doc test |

The e2e tests spawn the real binary in a pty. Once built they take about
10 s, and they need nothing graphical.

---

## 2. Rules of the road (keep these)

### Scope and dependencies

- **From scratch.** The only third-party crates allowed:
  - `libc` (raw OS calls);
  - `rustls` (TLS; `ring`, `std`, `tls12` features);
  - `cef` (Chromium bindings, CEF engine only).
- Everything else is written here: compression, PNG/JPEG/GIF/BMP, Sixel and
  Kitty encoders, HTML/CSS/layout/paint, fonts, HTTP, JS. Don't add crates
  without the owner's agreement.
- kelp is `#![forbid(unsafe_code)]`. Keep `unsafe` out of the native engine
  generally; existing `unsafe` is limited to libc calls in cs-term and
  cellsurf (and its e2e harness), and to reading the paint buffer Chromium
  hands over in cs-cef.

### Honest networking

- The native engine sends an honest User-Agent
  (`cs_net::http::DEFAULT_USER_AGENT`, which names cellsurf and links the
  repo).
- **Never** spoof browser UAs or otherwise try to get past bot checks or
  robot policies. For example, Wikimedia rejects some automated traffic, and
  that is accepted.
- Never disable TLS verification or work around proxies' access denials.

### Containment

A hostile page must not take the browser down. Every new JS-facing
feature has to keep these invariants:
- **Memory budget (F9):** a failed allocation aborts the process, so a
  page is stopped before that (`cs-mem`). Anything a page can grow without
  bound (a new collection, a buffer sized by the page) must call
  `cs_mem::check()` at a safe point, or `cs_mem::check_grow(bytes)` before
  one large allocation; input caps are `cs_html::tokenizer::MAX_INPUT` and
  `cs_dom::MAX_NODES`.
- **Task budget:** each task (script, event, timer, module evaluation) runs
  under `Js::start_task`/`end_task` with a 3 s budget (`TASK_BUDGET`). A
  blocking native (sync XHR) must **extend `vm.deadline` by the time it
  blocked**.
- **Contained panics:** all JS entry goes through `TabCore::js_task`, which
  wraps it in `catch_unwind`. A panic there turns JS off for that page.
  Every other entry point (parsing, style, layout, paint, input) runs in
  `TabCore::contained`, where a panic replaces the page with an error page;
  fetch and image-decoding jobs run under `catch_unwind` too.
- **Stack guard:** recursion on the Rust stack calls `kelp::stack::ok()`
  (see `crates/kelp/src/stack.rs`).
- **Depth caps:** the HTML parser flattens nesting past depth 512, and the
  cascade/render has its own cap (`MAX_RENDER_DEPTH`, 512). CSS blocks and
  functions nest at most 128 levels (`MAX_NESTING`). Cloning and
  serializing are iterative.
- **Bounded growth:** anything driven by page input must be bounded: queues,
  record lists, storage quotas, the number of fetches in flight, string
  lengths (`kelp::value::MAX_STRING_LEN`), image and glyph sizes
  (`cs_codec::MAX_PIXELS`, `cs_font::MAX_GLYPH_PIXELS`). The README's
  "Hostile pages" paragraph lists every limit with its value.

### kelp GC rooting

- The collector runs only at VM safepoints with `native_depth <= 1`.
- Rust code that holds an `ObjRef` across a call back into JS at depth 0
  must root it:
  - `vm.persist(v)` / `vm.unpersist(id)`;
  - `natives::retain`/`release` in cs-native;
  - or `vm.temp_roots`.
- Pending promises held by Rust (dynamic imports, fetches) **must be
  retained** until settled.
- Every new feature needs a GC-stress run: kelp suites do this
  automatically; for cs-native run `KELP_GC_STRESS=7 cargo test -p cs-native`.

### test262 gate

- Any kelp change must pass `--baseline crates/kelp/test262/baseline.tsv`:
  no directory may lose passes.
- When results improve, regenerate `RESULTS.md` and `baseline.tsv` (§5) and
  commit them with the change.

### Formatting and lints

- The whole workspace is rustfmt-formatted: run `cargo fmt --all`.
- Clippy is clean with `-D warnings`. The lint policy (which stylistic
  lints are allowed, and why) is `[workspace.lints.clippy]` in the root
  `Cargo.toml`; every crate opts in with `[lints] workspace = true`.

### CI

`.github/workflows/ci.yml` runs on every pull request and on pushes to
`main`:
- **check:** `cargo fmt --check`, clippy with `-D warnings`, the tests,
  `cargo doc` with `RUSTDOCFLAGS=-D warnings`, and the cs-native tests
  under `KELP_GC_STRESS=7`.
- **test262:** fetches test262 at the pinned commit and runs the
  `--baseline` gate.
- **chromium:** downloads CEF (~260 MB, cached), then runs clippy and the
  tests of `cs-cef` and the end-to-end tests with `CELLSURF_E2E_CEF=1`.

The other jobs leave out `cs-cef` and build with `--no-default-features`.
Without the CEF download, `cargo clippy -p cs-cef --features cef/dox`
still type-checks the crate; `tools/gate.sh` runs that.

### Git

- Work on `claude/friendly-dirac-656yjf` and push with
  `git push -u origin claude/friendly-dirac-656yjf`.
- **Subjects:** prefix with the milestone, e.g. `M8 (part 2): …`, or name
  the area, e.g. `kelp: …`.
- **Bodies:** a bullet list of what changed and how it was tested.
- One milestone (or engine piece) per commit; push after each.
- One pull request per stage into `main`; CI must be green.

### Docs move with the code

- README (user-facing feature lists, "Not yet" lists, test commands).
- ARCHITECTURE.md (design).
- This file: tick off steps or delete finished sections.

---

## 3. Orientation: where the remaining work plugs in

### 3.1 The native engine's loop (`crates/cs-native`)

**Engine and tabs.**
- `NativeEngine` (`src/lib.rs`) owns:
  - `Shared` (an `Arc`): the HTTP `Client`, the `FontDb`, the waker and
    `NativeOptions`;
  - weak references to every `TabCore`.
- `Engine::pump` calls `TabCore::process()` on each tab, and
  `Engine::next_wakeup` asks each tab when it needs to run next.
- The shell calls `pump` when woken, or at the earliest wakeup.

**`TabCore` (`src/tab.rs`).** It owns:
- the `Fetcher` (worker threads; `submit(Request) -> id`, `take_results()`);
- the image `Decoder`;
- history and focus;
- `page: Option<Page>`;
- `js: Option<Js>`: one kelp VM per document, recreated on every
  navigation in `finish_nav`.

**What `process()` does, in order:**
1. Hands fetch results to `Page::on_fetch`, or to `finish_nav` for the
   navigation itself.
2. Hands decoded images to `Page::on_decoded`.
3. `pump_scripts()`: parses, runs scripts and fires readiness events.
4. `pump_timers()`, then restyle, `pump_frames()`, `render()`, and
   `update_loading()`.

**`Page` (`src/page.rs`).**
- Holds the document (`doc`), stylesheets, images, layout, scroll position
  and the incremental parser.
- Holds script bookkeeping:
  - `script_src`: fetched classic scripts by node;
  - `deferred`: a FIFO of nodes;
  - `async_scripts`: run when ready.
- Requests go through `Page::submit(fetcher, req, Res::…)`. That records
  `reqs[id] = Res` and counts toward `total`/`done`, which drives load
  progress and the `load` event (`Page::loading()`).
- `on_fetch` routes each response by its `Res` variant.

**The script pipeline (`src/tab/scripting.rs`).**
- `pump_scripts` runs the incremental parser (`cs_html::Parser::run`). It
  stops at every `</script>` (`Step::Script(n)`), and `parser_script(n)`
  decides:
  - inline: run now;
  - `src`: fetch, then block the parser, or queue as `defer`/`async`.
- `run_ready_scripts()` runs async scripts that have arrived, then
  `deferred` scripts in order once parsing is done.
- `check_ready_states()` fires `DOMContentLoaded` (parsing done and
  `deferred` empty). It fires `load` once nothing is loading and
  `async_scripts` is empty.

**Running JS: `TabCore::js_task(|js| …)`.**
1. Lends the `Page` and an `Env` into the VM (`Js::lend`).
2. Runs the closure under `catch_unwind`.
3. Takes the page back (`Js::reclaim`) with the queued `Action`s:
   navigate, focus, alert, open a tab, `LoadScript`, ….
4. Calls `after_js`, which syncs resources and applies the actions.

Natives reach the page through `host(vm).page`.

**`Js` (`src/js/mod.rs`).**
- `Js::new` builds the VM:
  1. installs the natives (`natives::install`);
  2. runs `dom.js` (compiled once per thread);
  3. keeps the hook functions dom.js returns (`Hooks`: mouse, key, focus,
     simple, wheel, input, submit, jsUrl, popstate, hover, endTask, and now
     importMeta).
- Every task:
  1. `start_task` sets the deadline;
  2. the work runs (`eval_script`, `call_hook`, …);
  3. `end_task` runs microtasks (`vm.run_jobs()`), then dom.js's `endTask`
     hook, then clears the deadline.
- `report` turns uncaught errors into console lines.
- `HostState` (`vm.host.data`) holds:
  - `page` and `env` (only while lent);
  - node wrappers;
  - timers and rAFs;
  - queued actions;
  - which scripts have started;
  - `current_script`;
  - the event types somebody listens for;
  - the console buffer;
  - and now `modules`.

**`dom.js`.**
- The whole DOM, written in JavaScript on top of about 110 natives `N.*`
  that only it can reach.
- It ends with the window globals table (`Object.defineProperties(G, …)`)
  and the hooks object.
- Add new Web APIs as JS classes here, backed by new natives in
  `natives.rs`, registered in `natives::install`'s table.

**Tests.**
- `src/tests.rs` drives a headless `TabCore` through the `H` harness:
  - `H::open(files)` writes fixture files to a temp dir and navigates to the
    first one as a `file://` URL;
  - `H::js(code)` evaluates in the page through the console path;
  - `H::click(selector)` sends real mouse events;
  - `H::console()` returns the console lines;
  - `H::wait(what, cond)` pumps until `cond` holds (10 s timeout).
- `crates/cellsurf/tests/e2e.rs` runs the real binary in a pty. Its
  `serve()` is a tiny HTTP server, and `native_engine_runs_page_javascript`
  is the JS e2e test.

### 3.2 kelp's module API (`crates/kelp/src/module.rs`)

kelp compiles, links and evaluates modules; the embedder only decides what
to fetch.

| Call | Purpose |
|---|---|
| `vm.module_compile(src, url) -> Result<ModuleId, Value>` | parse + compile. The URL is the module-map key, the base for relative imports and `import.meta.url`. Errors are SyntaxError values |
| `vm.module_json(text, url)` | a JSON module (one `default` export) |
| `vm.module_by_url(url)`, `vm.module_url(id)` | module-map lookups |
| `vm.module_requests(id) -> Vec<ModuleRequest { specifier, kind }>` | `kind` is `""` or `"json"` |
| `vm.module_set_dep(id, specifier, dep_id)` | must be called for every request before linking |
| `vm.module_link(id)` | resolves imports and exports. Fails with a SyntaxError for a missing or ambiguous export |
| `vm.module_evaluate(id, result) -> promise` | evaluates the graph in post-order (TLA continues in microtasks). Errors are cached per record |
| `vm.module_namespace(id)` | the namespace object |
| `vm.finish_dynamic_import(promise, Result<ModuleId, Value>)` | links + evaluates + resolves `promise` with the namespace (or rejects) |
| `vm.promise_result(p) -> Option<Result<Value, Value>>` | inspect a settled promise |
| `vm.host.dynamic_import: Option<fn(&mut Vm, spec, referrer, promise)>` | asynchronous `import()` hook (the browser sets it) |
| `vm.host.import_meta: Option<fn(&mut Vm, meta, url)>` | extend `import.meta` |
| `vm.host.load_module: Option<ModuleLoader>` | synchronous loader (CLI, test262; **not** for the browser) |

**Referrers.** For `import()`, kelp passes the module URL as the referrer in
modules, and the script's `file` name in classic scripts. In cs-native that
name is:
- `<url>#inline` for inline scripts;
- the script URL for external ones;
- `"console"` for the REPL.

---

## 4. The remaining work, in order

**Order of work (one pull request per stage):**

| # | Stage | Section | Size |
|---|---|---|---|
| 0 | Hygiene and CI | done | S |
| 1 | Module scripts | done (§4.B) | S–M |
| 2 | fetch / XHR / CORS | done (§4.C) | L |
| 3 | Storage, MutationObserver, small APIs; close M8 | done (§4.D) | M |
| 4 | kelp round 1: early errors, identifier escapes, reserved words, literal rules | done (§4.7) | M |
| A1–A4 | Audit follow-ups: test262 failure report (A1, done), fuzzing (A2, done), benchmarks (A3, done), differential suite against Chromium (A4, done) | §4.9 | L |
| V | Verification pass | done ([`VERIFICATION.md`](VERIFICATION.md)); open findings in §4.10 | L |
| E | kelp: direct `eval`, `with`, TDZ (one change each) | done (§4.7). TDZ: test262 35,135 → 35,263 files (+128, 93.5% → 93.8%). `with` and direct `eval`: 37,845 → 38,211 files (+366, 96.1% → 97.0%), `language` 96.6% → 98.0%, `annexB` 95.6% → 98.7%, no file regressed | L |
| 5 | Inner scrolling and CSS grid (done) | §4.6 (1–2) | L |
| 6 | SVG and WebP (transforms, SVG and WebP done) | §4.6 (3–5) | L |
| 7 | kelp round 2: ArrayBuffer and typed arrays, then Proxy (replaces the end-of-task sync for `dataset`, `style` and Storage in `dom.js`) | done: §4.7; `dataset`, Storage and the WindowProperties object are Proxies and the end-of-task sync and `endTask` hook are gone (W2). `style` needed no Proxy: CSSOM defines its properties as attributes, which are accessors on `CSSStyleDeclaration.prototype`, and it never had an end-of-task sync | L |
| 8 | Golden tests, performance, final docs | §4.8 | M |

M8 part 2 is complete (B: module scripts, C: fetch/XHR/CORS, D: storage,
MutationObserver and small APIs, E: closing docs). After the audit
follow-ups come the kelp conformance work (§4.7), M9 (layout depth) and
M10 (polish).

### 4.B Module scripts in the native engine (done)

**What works:**
- `<script type=module>`, inline or `src`: deferred by default, in document
  order with `defer` scripts and before `DOMContentLoaded`; `async` ones
  and script-inserted ones run when their graph has loaded.
- `<script type=importmap>` (`imports` and `scopes`), `import()` from
  scripts, modules and the console, `import.meta.url` and
  `import.meta.resolve()`, JSON modules.
- `nomodule` classic scripts no longer run.
- Module files count toward load progress, so `load` waits for them.
- Cross-origin modules need CORS and a JavaScript MIME type, and get no
  cookies; a `file:` page may import from its own directory tree only.
- A graph whose file fails to load fires `error` on the `<script>`; parse
  and resolution errors are logged as `Uncaught …`.

**How it is built:**
- `js/modules.rs` owns the import map and the graphs that wait for files.
  `Js::modules_pump` compiles arrivals and moves every graph forward.
- `TabCore::pump_modules` (`tab/scripting.rs`) passes arrived files to the
  VM and fetches what it asks for, through `Page::fetch_module` and
  `Res::Module` in `page.rs`. `prepare_script` queues module scripts, and
  `run_ready_scripts` runs a queued script when its source arrived or its
  graph settled.
- `Js::modules_pending` makes the tab wake up for an `import()` made inside
  an event handler.

**Known gaps:**
- `integrity` attributes (SRI) and CSP are ignored.
- External import maps (`src`) are refused, as the spec says.
- A URL imported both as JavaScript and as JSON keeps whichever came first.

### 4.C `fetch`, `XMLHttpRequest`, and the network policy (done)

**What works:**
- `fetch`, `Headers`, `Request`, `Response` (`text`, `json`, `blob`,
  `formData`, `clone`, statics), `AbortSignal`, `navigator.sendBeacon`.
- `XMLHttpRequest`: asynchronous and synchronous, events in spec order,
  `responseType` `""`/`text`/`json`/`document`/`blob`, charset-aware
  `responseText`, `timeout`, `withCredentials`, `overrideMimeType`,
  `abort`.
- `Blob`, `File`, `FormData` (also from a `<form>`, multipart encoding and
  parsing), `FileReader`, `TextEncoder`/`TextDecoder`.

**How it is built:**
- `fetch.rs`: `FetchPlan`, one request as a state machine without I/O.
  It covers the policy per hop, preflights, redirects hop by hop (never
  inside the HTTP client), credentials and response filtering.
- `cors.rs`: the rule tables (forbidden and safelisted headers, preflight
  check, exposed response headers, header validation).
- `page.rs`: `Res::JsFetch`, not counted toward `load`; 64 requests in
  flight per page; 64 MiB per body.
- `js/net.rs`: the natives. `fetchSync` drives the same plan with
  `Client::fetch` on a helper thread, capped at 10 s, and extends
  `vm.deadline` by the time it blocked.
- `js/net.js`: the API. Bodies are binary strings (one UTF-16 unit per
  byte). `TabCore::pump_fetches` delivers results, each in its own task.
- Failure reasons go to the console; scripts see `TypeError: Failed to
  fetch` or XHR's `error` event.

**Known gaps and deviations:**
- No `ArrayBuffer`: `arrayBuffer()`, `bytes()`, `readAsArrayBuffer` and
  `responseType = 'arraybuffer'` fail with `NotSupportedError`, and
  `TextEncoder.encode` returns a plain array. Stage 7 (typed arrays) lifts
  this.
- No streams (`Response.body` is null), no `blob:` URLs, no upload
  progress events, no WebSocket/EventSource.
- Preflight results aren't cached.
- `sendBeacon` sends no cookies to other sites.
- A user name and password given to `XMLHttpRequest.open` are not sent.
- XML responses are parsed with the HTML parser (as `DOMParser` does).

### 4.E Animated GIF and WebP (done)

`crates/cs-native/src/anim.rs`: the decoder worker keeps all frames of a
GIF/WebP that fit a 64 MiB per-page budget (else the first frame, still).
`Page::anims` holds one `Player` per URL, so repeated uses share one decode
and one position; a player swaps `Page::images[url]` for its current frame,
so layout and cs-paint are unchanged. Delays of 10 ms or less become 100 ms;
loop counts come from NETSCAPE2.0 (repeats after the first play, none = once)
and WebP `ANIM` (plays, 0 = forever). Players run only for `<img>`s inside the
viewport of the active tab; otherwise they freeze (their time left is kept)
and `next_wakeup` asks for nothing. Time is a `FrameClock` (`TabCore::clock`;
tests use `ManualClock`). Not done: CSS background images stay on frame 1.

### 4.D Storage, MutationObserver, and small APIs (done)

**What works:**
- `localStorage`: per origin, shared by the engine's tabs, saved under
  `NativeOptions::storage_dir` (cellsurf passes
  `~/.cellsurf/native/storage`, or `None` with `--temp-profile`), 5 MiB
  per origin with `QuotaExceededError`, `storage` events in the other tabs
  of the origin. All `file:` pages share one area. Documents without an
  origin get `SecurityError`.
- `sessionStorage`: per tab and origin, kept across navigations.
- `MutationObserver`: `childList`, `attributes`, `characterData`,
  `subtree`, old values, `attributeFilter`, `takeRecords`, `disconnect`.
- `matchMedia` lists fire `change` on resize and zoom; `addListener` works.
- Unhandled promise rejections: `unhandledrejection` on `window`, then
  `Uncaught (in promise) …` in the console unless prevented. A module
  script that fails, also after a top-level `await`, is logged as
  `Uncaught …`.

**How it is built:**
- `storage.rs`: `Area` (ordered pairs + byte count), `Store` (areas by
  origin, dirty set, a log of the last 1,000 changes with sequence numbers,
  files written atomically at most every 500 ms and on drop).
  `Shared.storage` holds it; `TabCore::pump_storage` flushes and turns
  other tabs' changes into `storage` events; `next_wakeup` covers a
  pending flush.
- `js/store.rs`: the natives. `dom.js`'s `Storage` calls them.
- MutationObserver: `HostState.observed` holds the watched nodes. `record`
  in `natives.rs` keeps a mutation only if its target or an ancestor is
  watched, and stores those watched nodes with it. `dom.js` sorts records
  into queues (`distributeMutations`) and `Js::end_task` delivers them
  after microtasks, up to 16 rounds.
- `Js::report_rejections` drains `vm.unhandled` at the end of each task.
  Module evaluation promises are tracked in `ModState.evaluations`.

**Known gaps:**
- (fixed in W2) `localStorage.name = v`, `delete localStorage.name` and
  new `dataset` keys used to be carried over at the end of the task; the
  Storage objects are Proxies now (named getter, setter and deleter, no
  `[LegacyOverrideBuiltIns]`, so `storage.key`/`storage.length` stay the
  built-ins and `storage.length = 1` stores an item, as in browsers).
- The HTML parser's insertions while a page loads are not reported to
  observers.
- A node removed from a watched subtree stops being reported to subtree
  observers at once (browsers keep reporting until the end of the task).
- `storage` events are dropped for a tab that falls more than 1,000 changes
  behind.

### 4.6 M9: native layout depth

These are independent; take them in this order. Pages that need them work
in the CEF engine meanwhile (`E` toggles engines).

**1. Inner scrolling (done).** Layout: `Fragment::scroll`,
`max_scroll`, `scrollable_overflow`, `LayoutResult::apply_scroll` and
`scroll_info`; `hit_test` and `element_boxes` follow the offsets. Page:
`scroll_offsets` (re-applied after each relayout), `scroll_element`, and
`scrolled_elements` for the element `scroll` events. Paint: the children of
a scrolled box are moved (layers carry their offset) and thin overlay
thumbs are drawn. Input: the wheel and keys scroll the innermost
scrollable container that can still move, then the page. JS:
`scrollTop`/`scrollLeft` get and set, `scrollTo`/`scrollBy`/`scroll` on
elements, `scrollWidth`/`scrollHeight`, the non-bubbling element `scroll`
event, scroll-aware `getBoundingClientRect` and `elementFromPoint`.
Still missing: dragging the thumbs, `scrollIntoView` inside containers,
scrollbar gutters (layout space), `scroll-behavior: smooth`, and
`position: sticky`.

**2. CSS grid (done).** `cs-css/src/grid.rs` parses the grid properties
and shorthands; `cs-layout/src/grid.rs` places items (line placement with
named lines and areas, then the auto-placement algorithm, sparse or dense,
row or column flow) and runs the track sizing algorithm of CSS Grid 1 §12
(intrinsic contributions, spanning items, maximize, `fr`, stretch), then
aligns items and tracks. Tests: `cs-layout/src/grid_tests.rs`, parser
tests in `cs-css/src/grid.rs`. Still missing: subgrid, baseline alignment,
grid-area containing blocks for absolutely positioned children, `auto-fill`
counts from `min-width`/`max-width` when the size is indefinite, and
masonry.

**3. Transforms (done).** `cs-css/src/transform.rs` parses `transform`
(2D functions; 3D ones reduced to their 2D projection), `transform-origin`
and `translate`/`rotate`/`scale` into an affine matrix. Layout exposes it
per fragment (`Fragment::transform`) and uses it for overflow, hit testing
and `element_boxes`/`getBoundingClientRect`; cs-paint offsets translated
subtrees and resamples everything else from an offscreen buffer (see the
cs-paint README). Still missing: 3D transforms, `perspective`,
`transform-box`, transitions/animations of transforms.

**4. SVG (done).** Inline `<svg>` and SVG used as an image (`<img
src=x.svg>`, CSS `background-image`, `data:image/svg+xml` URLs, percent-
or base64-encoded).
- **Layout** (`cs-layout/src/svg/`, see its README): the subtree becomes a
  scene of polygons, each with a paint (a colour or a gradient) and the
  clip paths that apply. `viewBox` + `preserveAspectRatio`; `rect` (rx/ry),
  `circle`, `ellipse`, `line`, `polyline`, `polygon`, `path` (the full `d`
  grammar, arcs flattened through the centre parameterization); `g`, `a`,
  `switch`, nested `svg`; `transform`; `use` of any element, `symbol`
  (with the `use`'s size), `defs`; the copy drawn by a `use` re-inherits
  the SVG properties from the `use` (`reinherit`: a property equal to the
  original parent's counts as inherited). Fill and stroke: colours,
  `currentColor`, opacities, `fill-rule`, `stroke-width`, joins, caps,
  miter limit, `stroke-dasharray`/`-dashoffset` (`stroke::dash` cuts the
  flattened subpaths, then each dash is stroked). `linearGradient`/
  `radialGradient`: `href` templates, both unit systems,
  `gradientTransform`, `spreadMethod`, focal point (`svg/server.rs`).
  `clipPath`: units, its transform, `clip-rule` per child, `use` and
  `text` children, nested `clip-path` (intersected). `text`/`tspan`
  (`svg/text.rs`): SVG white space, `x`/`y`/`dx`/`dy` lists, `text-anchor`
  per chunk, letter and word spacing, glyph outlines from cs-font's
  `Font::outline` (quadratic contours) filled and stroked like paths, so
  transforms, gradients and clips apply to text too.
- **Styles** (cs-css): `SvgPaint::Url` with its fallback, the new
  properties (`stroke-dasharray`, `-dashoffset`, `stop-color`,
  `stop-opacity`, `clip-path` (url), `clip-rule`, `text-anchor`) and more
  presentation attributes. SVG content of a `display: none` SVG element
  (the common sprite sheet `<svg style="display:none"><symbol id=…>`) is
  styled into `StyleMap::svg_hidden`, read with `StyleMap::get_svg`.
- **Raster** (cs-gfx): `Canvas::fill_path` fills with the existing
  coverage rasteriser, coloured by a `Shader` (a colour or a per-pixel
  function: gradients), times each clip path's coverage; it keeps the
  frame's alpha so SVG images render onto a transparent frame.
- **SVG images:** `cs_html::xml` parses the file (lenient; the doctype's
  entities are not expanded); `cs_paint::SvgImage` styles it with its
  `<style>` elements and knows its intrinsic size (`width`/`height`, else
  the viewBox ratio at 300px wide, else 300x150). cs-native recognises an
  SVG response by `Content-Type` or by sniffing and stores a `Raster` whose
  `svg` is set and whose size is the intrinsic one; cs-paint renders it at
  the device size it is drawn at (cached, at most 16M pixels), so it is
  sharp at any zoom. `Accept` for images now lists `image/svg+xml`.
- **Tests:** scene tests with hand-worked values (`svg/tests.rs`: gradient
  maps and stops, templates, focal points, spread, fallbacks, `use`
  inheritance and boxes, symbols, sprite sheets, cycles and a 10^10 `use`
  bomb, clip paths, dashes, text placement and anchors), stroke and dash
  unit tests, the XML parser's, cs-css property tests, pixel tests in
  cs-paint (gradients, spread, clips, dashes, SVG `<img>` at two scales,
  translucency, backgrounds) and an engine test loading a file, two `data:`
  URLs and a background (`svg_images_from_files_data_urls_and_backgrounds`).
  The `svg` fuzz target generates all of the above and also renders each
  document as an SVG image. Campaign: seed 1 (900 `svg` inputs), seed 7
  (1,800 `svg`, 1,200 `layout`, 6,000 `css`, 6,000 `html`) and seed 12
  (3,000 `svg`). One finding, a hang: a 15 KB document took 15 s to
  render as a 5000x5000 image (500,000 points of dashes, screen-sized
  layers, clip masks recomputed per item). Fixed by a raster work budget
  in `draw_scene` (area plus edge rows, `MAX_SCENE_WORK`), clip masks
  computed once per draw, a 4M-pixel rendering cap, a per-build geometry
  cache for `use` copies and a point budget that, once spent, stops all
  further work; the input is in `corpus/svg/svg-image-raster-work.in`
  (70 ms now). The reruns of seed 7 and seed 12 found nothing.
- **Part 2 (done; plan in `docs/svg2-plan.md`, built as four parallel
  packages on a shared skeleton):** the scene gained `SvgFill::Pattern`
  and `SvgFill::Image` paints and `SvgScene::layers` (ranges of items
  composited as a group); cs-gfx gained offscreen `Layer`s and
  `Canvas::composite`; cs-paint's `SceneDraw` walks nested layers.
  - *Patterns* (`svg/pattern.rs`, `cs-paint/src/svg_paint.rs`): `href`
    templates, both unit systems, `patternContentUnits`, `viewBox`,
    `patternTransform`, nested patterns, fill and stroke; the tile is
    rendered at device resolution (at most 4M pixels, else scaled down)
    and sampled repeated. An empty pattern paints nothing, not its
    fallback.
  - *`<image>`* (`svg/image.rs`): `href`/`xlink:href`, fetched by
    cs-native like an `<img>`; `auto` sizes, `preserveAspectRatio`,
    `image-rendering`.
  - *Group opacity and masks* (`svg/group.rs`, `cs-paint/src/svg_layer.rs`):
    opacity below 1 on an element that draws more than one item is an
    offscreen group (one item: folded into its colour); `mask` with
    `maskUnits`, `maskContentUnits`, the region and `mask-type`
    (luminance in sRGB, as browsers do). CSS `mask: url(#id)` and
    `mask-type` are new properties.
  - *Markers* (`svg/marker.rs`): `marker-start`/`-mid`/`-end` and the
    `marker` shorthand (inherited, new properties), vertices and `auto`
    angles with the bisector rule, `orient` incl. `auto-start-reverse`,
    `markerUnits`, `refX`/`refY`, `viewBox`, clipped to the viewport
    unless `overflow` is visible (UA `marker { overflow: hidden }`;
    `overflow` is now an SVG presentation attribute).
  - *SVG DOM* (`svg/dom.rs`, `cs-native/src/js/svg_dom.rs`, `dom.js`):
    `getBBox` (user space; an element that draws nothing gives a zero
    rect), `getCTM`, `getScreenCTM`, `createSVGPoint` and
    `matrixTransform`, `getTotalLength`, `getPointAtLength`, the length
    `.baseVal` properties (`x.baseVal.value`, settable), `viewBox.baseVal`,
    `transform.baseVal.consolidate()`.
  - *Fuzzing:* the `svg` generator makes patterns (templates, units,
    nesting, cycles), masks (units, regions, `mask-type`,
    self-references), markers (units, `orient`, viewBoxes, overflow,
    self-references), group opacity and `<image>`. Campaign: seed 31
    (900 `svg`, 600 `layout`), seeds 32 and 33 (6,000 `svg` and 4,000
    `layout` each): no findings.
  - *Known gaps:* `userSpaceOnUse` percentages in patterns resolve against
    100 and in masks against the nearest `svg`'s viewBox or size; a mask's
    own `mask` and `transform` are ignored, a self-referencing mask hides
    the element, a layer over 16M pixels falls back to folded opacity
    without its mask, and masks and pattern tiles are rebuilt for each
    use; pattern downscaling is bilinear only and anisotropic pattern
    transforms are resampled; an SVG file as an `<image>` draws nothing;
    a lone trailing moveto gets no marker, a marker's own `opacity` is
    ignored, percentage marker sizes are invalid; `getScreenCTM` ignores
    CSS transforms on ancestors, a CSS-sized outer `svg` is not resolved
    for its viewBox, the text bbox comes from outline points, `animVal`
    is `baseVal` and the `baseVal` lists cannot be changed.
- **Still missing:** filters, `foreignObject`, `textPath`, `textLength`,
  per-glyph `rotate`, `dominant-baseline`, vertical and bidirectional
  text, synthesized bold in SVG text, `clip-path` on a child of a clip
  path, CSS basic shapes in `clip-path`, external references
  (`use href=other.svg#id`), scripts, animation (SMIL) and `:hover`
  inside SVG images.

**5. WebP (done)** (`cs-codec/src/webp/`).
- `mod.rs`: the RIFF container (simple `VP8 `/`VP8L` files and extended
  `VP8X` ones), `ALPH` (raw or VP8L-compressed, with the horizontal,
  vertical and gradient filters), and animation: `ANMF` frames composited
  onto the canvas with libwebp's non-premultiplied blending and
  dispose-to-background. `webp::decode` (and so `decode_image`) gives the
  first frame; `webp::decode_frames(data, max)` every frame with its
  delay, like `gif::decode_frames`.
- `lossy.rs`: VP8 key frames: the boolean decoder, segment/filter/
  quantizer headers, up to 8 token partitions, coefficient tokens, 16×16,
  4×4 and chroma intra prediction (in a scratch block laid out like
  libwebp's, so the above-right pixels of 4×4 blocks follow the spec's
  quirk), inverse DCT/WHT, the normal and simple loop filters (run over
  the whole frame once it is reconstructed, since prediction uses
  unfiltered pixels), and YUV→RGB with libwebp's fixed-point coefficients
  and "fancy" bilinear chroma upsampling. Prediction modes are numbered as
  in libwebp, which the 4×4 mode probability table is indexed by.
- `lossless.rs`: VP8L: the four transforms, the colour cache, LZ77 with
  the 2D distance codes, and Huffman codes in two-level tables. The meta
  prefix codes can name 65,536 groups whatever the image size: all are
  read (to skip their bits) but only those the entropy image uses keep
  tables, and all tables together are capped at 32 Mi entries (128 MiB).
  65,536 groups in 160 KB parse in about 50 ms.
- `tables.rs`: the coefficient, mode and quantizer tables.
- Output is byte-identical to `dwebp -pam` on every fixture and on a sweep
  of 156 cases (every lossless effort, near-lossless, lossy at qualities
  5 to 100 with both filters, sharpness, segments, alpha methods and
  filters; sizes from 1×1 to 517×33). Speed is about half of libwebp's
  (no SIMD): a 3000×2000 lossy file decodes in 0.27 s against dwebp's
  0.13 s.
- The page: `image_request` advertises `image/webp`; `<picture>` picks the
  first `<source>` whose `type` cs-codec decodes (`picture_source` in
  `page.rs`). Sources with a `media` condition are skipped, because images
  are requested before layout without a viewport (`sync_resources` has no
  `MediaContext`); width descriptors pick the narrowest candidate at least
  640 CSS px wide at the device pixel ratio.
- Fixtures: `tools/gen_fixtures.py`'s `webp_fixtures()` (needs
  `apt-get install webp` and Pillow) writes 13 still files and two
  animations with `cwebp`, `img2webp` and `webpmux`, and their `dwebp`
  references; animation references are `dwebp`'s decode of each stored
  rectangle composited in Python the way libwebp does. Run just that part
  with `python3 tools/gen_fixtures.py webp`.
- Fuzzing: the cs-fuzz `webp` target (mutation inside valid containers,
  payload mutation with the sizes fixed up, random reassembly into
  `VP8X`/`ANMF` files); the `image` target and `tests/corrupt.rs` take the
  WebP fixtures as seeds too.
- Not done: playing animations (same page-side work as GIF, below), `ICCP`
  colour profiles (ignored, as are `EXIF`/`XMP`), the `ANIM` background
  colour (transparent is used, as Chrome does), alpha dithering and
  `media` on `<source>`. VP8 inter frames don't occur in WebP.

**Smaller items:**
- CFF/OpenType-CFF fonts (`cs-font` reads only TrueType `glyf`);
- animated GIF and WebP playback: `cs-codec`'s `gif::decode_frames` and
  `webp::decode_frames` already give every frame composited, with its
  delay, so only the page side is missing: keep the frames, advance them on a timer, mark paint
  dirty;
- `<canvas>` 2D context (stretch);
- `<iframe>` (an empty box today; a nested `Page` + VM would be needed);
- incremental restyle: today any DOM change triggers a full restyle, which
  is throttled. The M8 plan listed incremental restyle/relayout as a
  follow-up; profile on a big page first.

### 4.7 kelp conformance (pick by impact; each change gated by the baseline)

**Round 1 is done (stage 4, 82.5% → 89.6%).** What it added:
- `crates/kelp/src/early.rs`: a pass over the AST after parsing that
  reports early errors (redeclarations, labels, duplicate parameters and
  private names, `super`/`new.target` placement, accessor arity, class
  member rules, duplicate `__proto__`, strict-mode targets). Its unit
  tests list one rejected and one accepted program per rule; add to them
  when you add a rule.
- `parser.rs`: `check_identifier` (reserved words by context, escaped
  keywords), `sub_statement` (declarations can't be statement bodies),
  `check_legacy_literal` (strict-mode octal forms), `??` mixing, unary
  before `**`, object-rest rules, `new import()`, regex literals validated
  at parse time. `Ctx.in_static` makes `await` reserved in static blocks.
- `lexer.rs`: numeric-separator placement, more identifier characters.

"Expected SyntaxError in the parse phase" is down from ~2,989 runs to
about 90 (RegExp `v` flag, a comma after an array rest element, a few
identifier characters).

The remaining failure groups, in files (`crates/kelp/test262/FAILURES.md`
has every cause):
- **Annex B.3.3 function declarations in blocks (done, +~340 files;
  `annexB/language` 63% -> 95%).** In sloppy code a block-level
  function declaration is a block binding (`DeclKind::Function` in the
  block scope, created at block entry) plus a `var` of the enclosing
  function or script that is assigned when the declaration is evaluated
  (`Gen::annexb_assign`). `Resolver::annexb_hoist` decides, in
  `declare_lexical`, whether the `var` exists: it is skipped when a
  lexical `F` sits in an enclosing block, a `for (let ...)`, `switch`,
  the function body (`let`/`const`/`class`), an outer block function
  or a destructuring catch parameter (`DeclKind::CatchPat`; a simple
  `catch (f)` doesn't block it, B.3.4), when `F` is a parameter, when it
  is `arguments`, and for generators and async functions. `Resolver::annexb`
  maps each hoisting `Function` node to the scope that holds the `var`.
  `if (x) function f() {}` is wrapped in a block by the parser (B.3.4);
  labelled functions (B.3.2) go through `unlabel`. At the top level of a
  script the `var` is declared by `DeclareVarAnnexB` (skipped when a
  global lexical binding of that name exists or the global object is
  not extensible) and assigned by `SetVarAnnexB` (skipped when it was
  not declared). Tests: `tests/js/annexb.js`. The eval-code variants
  pass too (see direct eval below).
- **258, over seven causes:** missing abrupt-completion checks and
  observable details in builtins ("Expected a TypeError to be thrown but no
  exception was thrown"): array `length` and index rules, property access
  order and holes in Array and Object methods, `Symbol.species`, argument
  coercion order.
- **ArrayBuffer, DataView and typed arrays: done** (93.5% -> 94.2% overall
  after the typed-array change; `built-ins` is at 95.4%). Int8 to Float64,
  Uint8Clamped and Float16 are in (`builtins/typedarray.rs`, `binary.rs`,
  `prelude.js` for the %TypedArray% methods); BigInt64/BigUint64 came with
  BigInt (below). SharedArrayBuffer and Atomics are not in.
- **BigInt: done** (97.4% -> 97.9% overall on top of Proxy, `with` and direct eval;
  1,150 of the 1,154 files tagged `BigInt` pass, `built-ins/BigInt` 100%). Design:
  - `bigint.rs` is the arithmetic, written here: sign plus 32-bit limbs,
    normalised so derived `Eq`/`Hash` are value equality (Map keys,
    `SameValue`). Schoolbook multiplication, Knuth division (truncating),
    two's complement `& | ^ ~`, floor `>>`, `asIntN`/`asUintN`, Number
    conversion rounded to nearest-even through a sticky bit, and
    divide-and-conquer radix formatting. Unit tests include a randomized
    `q * d + r == n` check and big round trips.
  - size cap `MAX_BITS` = 2^20 bits, checked *before* the work (sum of
    bit lengths for `*`, `(bits - 1) * e` for `**`, digit count for
    parsing): `RangeError: Maximum BigInt size exceeded`, a SyntaxError
    for a literal. One operation can't be interrupted by the deadline, so
    the cap keeps each under ~0.5 s (formatting 2^20 bits in decimal is
    the slowest).
  - `Value::BigInt(Rc<BigInt>)`, `Kind::BigInt` for wrappers,
    `realm.bigint_proto`. Literals: `T::BigInt`/`Expr::BigInt` carry the
    decimal text; the compiler puts the value in the constant pool.
  - operators: the interpreter keeps its Number fast paths and falls back
    to `Vm::binary_numeric` (ToNumeric on both, then `numeric_op`), which
    has the mixed-type TypeError, `/ 0n` and negative `**` RangeErrors and
    the `>>>` TypeError. `Inc`/`Dec`/`Neg`/`BitNot`/`ToNumeric` handle
    BigInts; `+x` throws (ToNumber). `loose_eq` and `less_than` compare
    BigInts with Numbers and strings exactly.
  - typed arrays: `TaKind::BigInt64`/`BigUint64`; element reads and writes
    are `Value`s, `Vm::ta_convert` does ToBigInt or ToNumber before a
    store, and constructing from, `set` from and species-creating an array
    of the other content type is a TypeError.
  - left: 4 files: a cross-realm test that fails the same way
    without BigInt (1), and `import()` not validating its options argument
    (3: the tests use `1n` as one of the bad values). BigInts work as
    `with` object properties, through Proxy traps and in direct eval
    (`tests/js/bigint.js`).
- **Small builtins (done, +533 files; 98.4% -> 98.5%).** The features
  `regexp-modifiers`, `Array.fromAsync`, `promise-try`, `Error.isError`,
  `Math.sumPrecise`, `uint8array-base64` and `upsert` are off the
  runner's skip list. Where they live:
  - `(?ims-ims:…)`: `Node::Mod` in `regex.rs` (parsed by
    `Parser::modifier_group`, which also switches the parse-time
    `ignore_case`; the compiler swaps `ignore_case`/`multiline`/`dot_all`
    around the inner node). Matching no longer reads the regex-wide
    `ignore_case`: `Class`, `BackRef`, `WordB` and string tries carry it
    per instruction. Early errors: repeated letter, a letter in both
    lists, both lists empty (`(?-:`), other letters, a missing `:`.
  - `Math.sumPrecise` (`math.rs`): exact sum in 2^-1074 units on 32-bit
    limbs (not Shewchuk partials, which overflow on `[1e308, 1e308,
    -1e308]`), rounded to nearest-even once.
  - `Uint8Array` base64/hex: `builtins/base64.rs`, a direct port of the
    proposal's FromBase64/FromHex (`setFrom*` writes the bytes decoded
    before a SyntaxError).
  - `Error.isError` (`error.rs`), `Promise.try`, `Array.fromAsync`,
    `Map`/`WeakMap` `getOrInsert[Computed]` and subclass-aware
    `Promise.resolve`/`reject`/`withResolvers` in `prelude.js`. The
    prelude's `createDataProperty` now goes through the Proxy-aware
    `create_data_property` for non-arrays (fromAsync needs the
    non-configurable-element failure).
  - tests: `tests/js/small_builtins.js`, `regex::tests::modifiers`.
- **Statement completion values (done, +57 files; 97.9% -> 98.1%).**
  What `eval` (direct and indirect) returns, as the spec's UpdateEmpty
  defines it. Only code that tracks completions (eval code, and scripts
  compiled with `completion`) emits any of this: `Gen::completion` is the
  register, a temp local. An expression statement stores into it; `if`,
  loops, `switch`, `try`, `catch` and `with` reset it to `undefined` on
  entry (`completion_reset`), which is equivalent to UpdateEmpty(C,
  undefined) at the end, because a non-empty value of their own
  overwrites it later and a `break`/`continue` leaves whatever the
  register holds when it jumps. Blocks and labels leave it alone. Every
  copy of a `finally` block (`finally_block`, also on the paths
  `unwind_to` inlines) saves the register, resets it, and restores it on
  a normal exit, so an abrupt exit from the `finally` carries its own
  value or `undefined`. Function code has no register and is unchanged.
  Tests: `tests/js/completion.js`. Nothing of this cause is left.
- **Common failure causes (done, +253 files; 98.4% -> 99.0%, 675 -> 422
  failing files).** No new features, only spec behaviour the failure list
  showed most often:
  - `for-of`/`iter_step`: an abrupt `next()`, `done` or `value` marks the
    iterator done, so it is not closed (this was the "no close" Promise
    combinator failures); a throw completion closes with `IterCloseThrow`,
    which ignores errors from `return()`; a non-callable `return` is a
    TypeError on `break`.
  - Promise: `then`, `resolve`, `reject` and `withResolvers` build their
    result through NewPromiseCapability on the receiver (`promise.rs`,
    species constructor included; the intrinsic constructor keeps the
    fast path); combinators use CreateDataProperty for their result array.
  - `Object.fromEntries` streams the iterator and closes it on a bad entry.
  - Arrays: the natives' fast paths now require a plain prototype chain
    (`Vm::proto_indexed`: an index key was defined on Array.prototype or
    Object.prototype) and no indexed `props` entries; `slice`, `splice`,
    `concat` and `Array.of` follow ArraySpeciesCreate and
    CreateDataPropertyOrThrow; `copyWithin` and `reverse` use the spec's
    HasProperty/delete steps; `push` checks 2^53 - 1; `indexOf` and friends
    check the length first. `length` has its own `Object::len_ro` bit (a
    non-writable length no longer freezes the elements), is coerced twice
    and RangeErrors before the TypeError, and shrinking stops at a
    non-configurable element. `define_own` refuses to flip `configurable`
    or `enumerable` of a non-configurable property.
  - `Object.prototype` has an immutable prototype.
  - Tests: `tests/js/spec_edges.js`. Left: arrays are dense (length past
    50,000,000 isn't supported, ~10 files), `sort` with holes and prototype
    accessors (2), mapped `arguments`, and the class-element failures.
- **Direct `eval` (done; `language/eval-code` 100%, `annexB/language`
  100%).** `eval(...)` and `(eval)(...)` (spread allowed, not `eval?.()`)
  compile to `CallEval(argc, site)`. The site (`compiler::EvalSite`) is a
  copy of the caller's scope chain taken by the code generator at the
  call, with every binding's slot, plus what the caller allows
  (`parser::EvalOpts`: strictness, `new.target`, `super.x`, `super()`,
  field-initializer `arguments` rule, private names). The resolver
  (`prepare_evals`) moves every binding in scope of a direct eval into
  environments, always checks their dead zones and creates `arguments`
  in the nearest non-arrow function. At run time, when the callee is
  %eval% (`realm.eval_fn`), the string is parsed (`parse_eval`, checked
  by `early::check_eval`) and compiled by `compile_eval`: the caller's
  scopes are frozen scopes `0..frozen` of a new resolver (no slots are
  reassigned) and the eval code is a function-kind scope on top,
  transparent for `this` and `arguments` like an arrow. It runs in a
  frame of its own (no Rust recursion) whose environment, `this`,
  function and `new.target` are the caller's; `super()` in it binds
  the caller's `this` too.
  - sloppy eval code: its `var`s and functions are removed from its own
    scope and declared in the caller's variable scope: an existing
    binding there is reused, a new one goes on the function's
    `%evalvars` object (a null-prototype object created at entry of
    every function with a sloppy direct eval, looked up like a `with`
    object by every name that passes through that scope), or at the top
    level becomes a deletable global property (`EvalCheckGlobal`,
    `EvalDeclareGlobal`). A lexical binding between the call and the
    variable scope is a SyntaxError (catch parameters are allowed,
    B.3.4); so is a `var` naming a parameter (or `arguments`) when the
    eval is in a parameter expression. Annex B.3.3 block functions hoist
    unless a binding is in the way.
  - strict eval code keeps its declarations in its own scope.
  - indirect eval (`builtins/global.rs`) goes through the same
    `compile_eval` with `EvalSite::global()`: its let/const stay local,
    its vars and functions are configurable globals.
  - left: a parameter-expression eval shares the body's variable
    environment (the spec gives it its own when the body redeclares the
    name); a `var` with the name of a named function expression reuses
    the immutable self-binding; `arguments` in an eval run from an arrow
    function created before `super()` returns still sees the old `this`
    (same as the arrow itself). Tests: `tests/js/eval_code.js`.
- **`with` (done; `language/statements/with` 98.9%).** A `with` scope
  holds the object in a hidden binding (`%with`, `Scope::dyn_obj`). The
  code generator emits, for every reference that passes through such
  scopes before its static binding (`with_scopes`), a dynamic check per
  object (`WithBase`: HasProperty, then `@@unscopables`) and then
  `WithGetBase`/`WithGetBaseThis` (calls get the object as `this`),
  `WithPut` or `WithDelete`, falling back to the static binding or the
  global. Compound assignment and `++` resolve the reference once.
  `Array.prototype[@@unscopables]` is in `prelude.js`. Tests:
  `tests/js/with_stmt.js`. Its completion value is done too (below).
- **TDZ (done, +128 files):** reading or writing a `let`, `const` or `class`
  binding (or a parameter that is bound later in a list with default
  values) before its declaration has run throws `ReferenceError: Cannot
  access 'x' before initialization`; so do `typeof x`, `let x = x`, the
  class heritage and computed keys, `for (let x of x)`, switch cases, and
  closures that run too early. Design (`compiler.rs`, `vm.rs`):
  - the sentinel is `Value::Empty`. A TDZ-able binding that something can
    read early is filled with it on scope entry (`TdzLocal`/`TdzEnv`,
    after `PushEnv`; function scopes in the prologue).
  - the resolver decides which bindings those are: it ticks a clock over
    references, declarations and closure creations in source order; a
    reference is safe if the declaration's tick is lower, and for a
    reference inside a closure, lower than the closure's creation tick.
    Hoisted function declarations count as created at scope entry. A
    binding with no unsafe reference (`Var::tdz` false) costs nothing: no
    fill, no check. `switch` scopes are always checked (a jump can skip a
    declaration), and exported module bindings are always filled.
  - the code generator then checks only references that the resolver
    could not prove safe *and* that come before the declaration was
    emitted (`Var::inited`, reset on every scope entry, so `finally`
    blocks that are compiled several times work): `GetLocalChk`,
    `GetEnvChk`, `SetLocalChk`, `SetEnvChk` carry the name for the
    message. Assigning to a `const` in its dead zone is a ReferenceError,
    not a TypeError.
  - classes: the inner name binding is initialised after the heritage and
    the computed keys, before static elements; the class's own functions
    are compiled as if it were initialised (they cannot run earlier).
  - `for (let x of rhs)`: `rhs` is compiled in a head scope
    (`head_scope` in the AST) where the loop's names are uninitialised.
  - parameters: in a list with a default or pattern, the parameters from
    the first such one on get slots of their own and are TDZ-able
    (`function f(a = b, b) {}` throws).
  - `super.x` / `super[k]` before `super()` throw (`this` is checked first,
    before `k` is evaluated).
  - modules: each module is instantiated before any body of its batch
    runs (`compile_module_init`, run from `module_evaluate`): it makes the
    environment, fills the exported `let`/`const`/`class` slots with the
    marker and creates the hoisted functions, so a cyclic importer sees a
    ReferenceError for `a`/`ns.a` and can already call exported
    functions. The body starts with `ModuleEnv` (adopt that
    environment). `GetImport` throws for an uninitialised export, and so
    do the namespace object's `[[Get]]`, `[[GetOwnProperty]]`
    (`get_own_checked`: `Object.getOwnPropertyDescriptor(s)`, `keys`,
    `entries`, spread, `assign`, `hasOwnProperty`,
    `propertyIsEnumerable`, `for-in`) and `[[DefineOwnProperty]]`
    (`namespace_define`); `console.log(ns)` shows `<uninitialized>`.
  - parameter scope: a parameter default (and any closure made in one)
    does not see the body's `let`/`const`/`class`/`var`/function
    declarations; those names fall through to the outer scope, while the
    parameters, `arguments` and the function's own name stay visible
    (`Scope::param_ctx`, `param_visible`, `Gen::in_params`). The body and
    the parameters are still one scope for early errors and for a `var`
    with a parameter's name.
  - bench: no `js.steps` counter changed (the programs have no reads in a
    dead zone, and the resolver proves them safe).
  - left over (14 files, still in `causes.tsv` as TDZ): a body `let`
    that redeclares a parameter is not an early error
    (`scope-body-lex-distinct`); an arrow function created before
    `super()` returns still sees the old `this`
    (`constructor-this-tdz-during-initializers`); a few `super` and
    namespace corners (`super-access-to-tdz-binding`).
- **RegExp** (`regex.rs`, `regexp.rs`): the `v` flag is done: class set
  operations (`&&`, `--`, nested classes), `\q{…}` string literals and
  properties of strings (`\p{RGI_Emoji}` and the other six, generated from
  `emoji-sequences.txt` and `emoji-zwj-sequences.txt` by
  `tools/gen_unicode.py`, matched through a trie, longest string first),
  the reserved double punctuators and escaped syntax characters, and simple
  case folding (`CaseFolding.txt`, now also used for `/iu`). `flags_of`
  reads `flags` observably unless the object is an unmodified RegExp. One
  failing file is left: a repeat count too large to unroll
  (`b{9007199254740991}`).
- **Modules (`language/module-code` is at 98.9%; the namespace directory at 94.7%):**
  - the namespace object's `[[DefineOwnProperty]]`/`[[Delete]]`/
    `[[OwnPropertyKeys]]` details (`props.rs` handles get/set only);
  - early errors with escaped keywords;
  - `export default` naming corner cases.
- **Proxy and Reflect: done** (`builtins/proxy.rs`; `built-ins/Proxy` 96.7%,
  the 9 failures use `with`; `built-ins/Reflect` 100%; the 37 skipped
  Proxy files need `$262.createRealm`). Design:
  - `Kind::Proxy(ProxyData { target, handler, callable, ctor })`; revoking
    clears target and handler. `Object::is_callable`, `Vm::is_constructor`,
    `call`/`construct`/`call_at`/`construct_at` handle it.
  - the generic, fallible internal methods live in `props.rs` and
    `builtins/proxy.rs`: `get_prototype_of`, `set_prototype_of`,
    `is_extensible`, `prevent_extensions`, `get_own_checked`
    (`[[GetOwnProperty]]`), `define_from_desc` (`[[DefineOwnProperty]]`),
    `has_property`, `get_prop`, `set_prop`, `delete_prop`, `own_keys`,
    `is_array` (sees through proxies). They all return `Result`, with the
    invariant checks of ECMA-262 10.5 in the `proxy_*` methods. Builtins
    must call these and never read `Object::proto` or `extensible` of an
    object that might be a proxy. The infallible `get_own`, `define_own`
    and `define_data` are ordinary-object only.
  - private names never reach a trap (a proxy keeps them in its own props).
  - `console.log` of a proxy prints its target without running a trap.
  - left: class field initialisation and private methods on a proxy
    returned from a base constructor go through the compiler's ordinary
    define (4 files); several Array methods (`copyWithin`, `reverse`,
    `of`, species `create-proxy`) differ from the spec's step order;
    `with` is rejected, so the `*-using-with` files fail.
- **Iterator helpers and `Iterator.concat`: done** (+450 files, 98.4% overall,
  `built-ins/Iterator` 451 of 451 runnable). Self-hosted in `prelude.js`:
  the `Iterator` constructor (abstract; `prototype` is the existing
  %IteratorPrototype%, with the spec's accessor `constructor` and
  `@@toStringTag`), `Iterator.from` (a private wrapper class for iterators
  that don't inherit from it), `Iterator.concat`, and `map`, `filter`,
  `take`, `drop`, `flatMap`, `reduce`, `toArray`, `forEach`, `some`,
  `every`, `find`. Helpers are one private `IteratorHelper` class whose
  `step`/`close` closures hold the state; argument validation closes the
  receiver as the spec says. Tests: `tests/js/iterator_helpers.js`. Still
  skipped: `iterator-chunking`, `iterator-includes`,
  `Iterator.prototype.join`.
- **Explicit resource management (done, +423 files, `statements/using` and
  `await-using` 100%).** Design (details in `crates/kelp/README.md`):
  - parser: `VarKind::Using`/`AwaitUsing` (`is_const`, `is_using`); `using x`
    and `await using x` need the binding on the same line (`using_kind`; in a
    `for` head `using of` is an identifier unless `=` follows); identifiers
    only, initializer required. `early.rs` rejects them at the top level of
    scripts and eval code; the parser rejects them in `switch` clauses and
    `for-in`. An `await using` at the top level of a module makes it async.
  - compiler: a statement list with a `using` declaration, and a `for` or
    `for-of` head with one, get a hidden local holding the resource list and
    a `Ctl::Using` entry (`using_begin`/`using_end`, `unwind_to`), so
    `break`, `continue`, `return` and throws all dispose, in reverse order.
    Ops: `UsingAdd`, `Dispose`, `DisposeErr`, `DisposeAsync`,
    `DisposeAsyncErr` (the last two push a promise for the compiler to
    `Await`, or jump past the await when nothing is async). A generator's
    return marker leaves through `DisposeErr` as a normal exit.
  - library (`prelude.js`): `addResource`, `disposeSync`, `disposeLoop` (the
    spec's DisposeResources with its needsAwait/hasAwaited rule), the two
    stacks (private fields as the internal slots), and
    `%IteratorPrototype%[@@dispose]`, `%AsyncIteratorPrototype%[@@asyncDispose]`.
    `SuppressedError` is native (`builtins/error.rs`); the helpers reach the
    VM through `Intrinsics::using_*`.
  - left: the 7 cross-realm files stay skipped; each `await using` scope
    costs a few extra microtask ticks over the spec (the async helper's own
    promise is awaited), which no test262 file observes.
- **Bigger features**, skipped by the runner via `UNSUPPORTED_FEATURES` in
  `crates/kelp/src/bin/test262.rs` (ranked in section 0). Remove a feature
  from that list when you implement it.

After each round, regenerate and commit the results:

```bash
cargo run --release -p kelp --bin test262 -- --root ~/tc39/test262 \
  --baseline crates/kelp/test262/baseline.tsv \
  --summary crates/kelp/test262/RESULTS.md --write-baseline crates/kelp/test262/baseline.tsv
```

Then update the README kelp table.

### 4.8 M10: polish

- **README:** a final pass (usage, keys, terminals table, limitations), and
  extend `crates/kelp/README.md` (it has the file map, the deviations and
  the embedding rules) with the engine design and the embedding API.
- **Golden tests** (done): `tests/golden/` has 42 self-contained pages
  (box and text shadows, outlines, decoration styles, `object-fit`, text, inline layout, floats, flex, grid, tables, transforms, gradients,
  borders, SVG, PNG/JPEG/GIF/WebP, forms, MathML, overflow, a JS-built DOM)
  and a committed PNG for each, rendered at 400x300 with
  `cs_font::FontDb::reference()`. `crates/cs-xdiff/src/golden.rs` and
  `tests/golden.rs` re-render each page twice (the renders must be
  identical), then compare: a pixel differs above 8 in some channel, and a
  page fails above 0.1% differing pixels. A failure writes
  `target/golden/NAME.{diff,actual}.png`. `CELLSURF_BLESS=1 cargo test
  --release -p cs-xdiff --test golden` (or `cs-xdiff golden --bless`)
  re-records on purpose; look at each changed PNG first. See
  `tests/golden/README.md`. The pages leave out what the native engine gets
  wrong. Rounded corners (done): outlines follow `border-radius`, grown
  by `outline-offset`; rounded borders of every style and colour mix follow
  the curve (`cs-gfx/src/rounded.rs`); `overflow` other than `visible` and
  `<img>` clip to the padding/content radius. Gap still open: outlines of
  descendants are not clipped by an ancestor's curve.
  Not done: the optional script that scores both engines side by side.
- **Performance pass:** profile Wikipedia-sized pages (`--dump-layout`
  timing), the kelp hot paths (`fib`, string building, property access),
  and the tile encoder.

---

### 4.9 Audit follow-ups (A1–A4)

An independent audit of the repository recommended four things. Each is
one pull request. The constraints are the usual ones: no outside crates
(so the harnesses are ours: no criterion or proptest), and no
CEF download in CI (so Chromium's results are recorded locally and
committed as reference files). The one exception, added 2026-12-29 at the
owner's request, is coverage-guided fuzzing with cargo-fuzz in
[`fuzz/`](fuzz/README.md): a workspace of its own that runs cs-fuzz's
targets, is not built by the main workspace or CI, and adds nothing to the
program or its `Cargo.lock`.

| # | What | Where it lives | Gate |
|---|---|---|---|
| A1 | **test262 failure report** (done in PR #7). `test262 --failures FILE` groups every failing file by directory and normalised message and joins a hand-kept `causes.tsv` (pattern → root cause → fix now / later / won't fix). | `crates/kelp/src/bin/test262.rs`, `crates/kelp/test262/{FAILURES.md,causes.tsv}` | report shows 0 unclassified files |
| A2 | **Fuzzing** (done). `cs-fuzz`: a deterministic fuzzer (own PRNG, byte mutators, grammar generators for JavaScript, HTML and CSS, the repository's own test files as seeds) for 17 targets: `js-parse`, `js-run`, `js-gc` (runs each program normally and with a collection every 7 allocations, and compares console output and final variable values: finds missing GC roots), `regex`, `json`, `html`, `css`, `layout`, `svg` (added with W6: random SVG documents laid out and painted; 6,300 inputs on seeds 61 to 63 found two bugs, a viewBox ratio of 1e308 giving an infinite width and a transform overflowing to non-finite polygon points, both fixed with corpus inputs; extended in stage 6 with gradients, clip paths, `use`, dashes, text and SVG images, see §4.6 4), `page`, `image`, `inflate`, `font`, `url`, `cookie`, `http`, `term`. Each input runs in a worker process with the test262 runner's isolation (stack, address-space and memory limits, timeout); a finding is a panic, a dead or hung worker, or a failed oracle (round trips, sizes, finite boxes). `cs-fuzz min` minimises, and `crates/cs-fuzz/corpus/<target>/` keeps the minimised input of every fixed finding; `cargo test` replays it. `corpus/known.tsv` lists unfixed findings with a reason. The log has no times, so one seed gives one log. Campaigns so far: about 60,000 inputs over all targets (seed 11); 222,000 over the non-html targets (seed 21, 20,000 iterations); 21,000 on `js-parse`, `js-run` and `page` after the JS generator was fixed (it made code that did not parse; about 95% of unmutated output parses now); 9,000 `html` inputs on each of seeds 1 to 3; `js-gc`: 9,000 inputs (seed 42) with no output difference; one long program took minutes under constant collection, so only programs under 200,000 steps are compared. All findings were in `html`, five bugs in `cs-html` (F95 to F99 in VERIFICATION.md), each fixed with a unit test and a corpus input; the other targets had none. The `html` oracle (serialize, parse, serialize again must agree) skips two kinds of document the specification says cannot round-trip: those with `<plaintext>`, and a form nested in a form. | `crates/cs-fuzz/`, `crates/cs-fuzz/corpus/` | same seed gives the same log; every finding fixed or listed with a reason |
| A3 | **Benchmarks** (done). Deterministic counters (kelp steps, GC cycles, peak heap objects; HTML tokens; elements styled, selectors tried; boxes and fragments) next to wall-time statistics (min, median, MAD over N samples) for 19 benchmarks: 7 kelp scripts under `bench/js`, HTML parsing, the cascade, 4 layout pages, 6 whole pages through the native engine. `cs-bench check` fails when a counter rises more than 2% over `bench/baseline.json` (or a benchmark or counter is missing or extra) and runs in `cargo test`; layout and page benchmarks use a font built in code, so counters don't depend on the machine's fonts. | `crates/cs-bench/`, `BENCHMARKS.md`, `bench/baseline.json`, `bench/js/` | two runs give identical counters; a counter 2% over the baseline fails |
| A4 | **Differential suite against Chromium** (done). `cellsurf --dump-console` / `--dump-boxes` next to `--dump-png`, for both engines; 52 pages under `tests/differential/{js,dom,layout,paint}`; `cs-xdiff check` compares console text exactly, boxes within 1px and pixels by mean difference, against Chromium's committed references; known differences in `expected-differences.tsv`. Runs in `cargo test`. | `crates/cs-xdiff/`, `tests/differential/` | fails on an unlisted difference and on a listed one that now matches |

The full design (targets, oracles, file formats, verification) is in the
approved plan; each PR moves its part of that design into the README of
the crate it adds.

The verification pass added seeded mutation campaigns as ordinary tests
(CONTRIBUTING.md lists them); they stay next to `cs-fuzz`, which is the
larger and longer-running version of the same idea.

**A4's worklist.** The suite's first run found 138 differences; five
engine bugs fixed with it (see `crates/cs-xdiff/README.md`) and F92 took
that to 84, each listed in `expected-differences.tsv` under one of these
causes. Fixing one: remove its lines from the TSV, and the check confirms
the pages now match.

| # | Difference from Chromium | Pages | Stage |
|---|---|---|---|
| W1 | ~~form controls: intrinsic sizes, baselines, `option` block, `<progress>`~~ fixed (text input `avg*size + (max-avg)`, textarea `cols`/`rows`, select widest option, checkbox/radio on the baseline, `<progress>` drawn; later `<input type=color>` 50x27 swatch, `type=range` 129x16 track and thumb, `<meter>` 5em x 1em bar coloured by its low/high/optimum region, no Chromium reference page for these three) | dom/forms, paint/form-controls, layout/display-misc, layout/fieldset | done |
| W2 | **Fixed**: form controls on the form (`form.a`, `form[0]`) and in `form.elements`/`document.forms`, with `RadioNodeList`, via kelp's `Vm::named_get` hook (`HostData::legacy_named`, set on form wrappers; overrides the prototype like `LegacyOverrideBuiltIns`). `element.dataset` is a Proxy DOMStringMap (`[LegacyOverrideBuiltIns]`; get, set, delete, `in`, keys and descriptors map names to `data-*` attributes with HTML's rules in the natives `dataAttr`/`dataGet`/`dataKeys`; a `-` followed by a lowercase letter throws SyntaxError on set), live both ways. Named access on `window`: a Proxy WindowProperties object between `Window.prototype` and `EventTarget.prototype` (ids of HTML elements, names of embed/form/iframe/img/object; the visibility algorithm lets real properties and variables win; several matches give an HTMLCollection snapshot, like the engine's other collections; a named iframe gives the element, as there are no nested browsing contexts), its names cached per `doc.version` (`natives::WindowNames`). Storage moved to Proxy too; the end-of-task sync is gone. Costs (release, 100k iterations): a `dataset` read 0.9 µs (`getAttribute` 0.6 µs), a missed global 3 µs on a 10,000-element page with the cache (200 µs without); the page benchmarks' `js.steps` rose 0.7%. The dom/attributes lines are gone from the TSV | dom/attributes | done |
| ~~W3~~ | ~~`border-collapse`: rows and cells are not inset by half the collapsed border~~ fixed: conflict resolution at box build (`table::collapse_borders`), half borders in layout, lines painted once | layout/table | 5 |
| ~~W4~~ | ~~the `<caption>` is inside the table's border box~~ fixed: captions sit outside the grid box (`Fragment::caps`) | layout/table-caption | 5 |
| W5 | ~~the `<legend>` is inside the fieldset~~ fixed (rendered legend over the top border, `Fragment::border_top_inset`/`border_gap`) | layout/fieldset | done |
| W6 | ~~no SVG geometry~~ **fixed**: a minimal SVG renderer (`cs-layout/src/svg/`, `cs-gfx/src/raster.rs`): viewBox/`preserveAspectRatio`, rect/circle/ellipse/line/polyline/polygon/path (all commands), `g`/`a`/nested `svg`, `transform`, fill/stroke and their opacities from attributes or CSS, strokes as polygons; every shape's box is its transformed fill bounding box, as Chromium's `getBoundingClientRect` reports; both W6 lines are removed from the TSV and the boxes match exactly. Stage 6 added text, `use`/`defs`/`symbol`, gradients, clipPath, dashes and SVG images (§4.6 4); part 2 added patterns, `<image>`, masks, group opacity, markers and the SVG DOM (§4.6 4); left: filters | dom/innerhtml, paint/images | done |
| W7 | ~~no MathML display types or layout~~ **fixed** (MathML Core basics: `display: math` / `block math` and single-char `mi` italic from the UA sheet (`ua.css`, a cascade hint), `BoxKind::Math` laid out by `cs-layout/src/math.rs`: tokens from glyph ink extents, `mrow`, `mfrac` with a rule, `msup`/`msub`/`msubsup`, `msqrt` with a drawn radical, `mspace`, `mo` spacing from `lspace`/`rspace` or a small operator table; anything else is an `mrow`; heuristics from ascent/x-height, no OpenType MATH table; the W7 line is gone from the TSV and `<math><mi>x</mi></math>` matches Chromium's 8.92x8 within 0.1px). mroot and vertically stretchy fences added later (fences drawn as strokes, no MATH-table variants). `mtable`/`mtr`/`mtd` (grid, widest-cell columns, centred cells, axis-aligned) and `munder`/`mover`/`munderover` (centred scripts, `accent`) added later. `movablelimits` (inline under/over become scripts) and table `rowalign`/`columnalign`/solid `columnlines`/`rowlines`/`frame` added later. Left: large operators, horizontal stretching, dashed table lines, `mmultiscripts`, `menclose`, `mpadded`/`mphantom` effects, `mathvariant`, margins | dom/innerhtml | done |
| W8 | **Fixed** (fixed: `template.content` is a detached fragment (`Document::template_contents`), the tree builder has an "in template" mode). Was: `<template>` children are parsed into the element, not `.content` | dom/innerhtml | 5 |
| W9 | **Fixed** (fixed: `innerText` runs the rendered-text collection steps on the computed styles (`cs-native/src/js/innertext.rs`); the setter writes text and `<br>`). Was: `innerText` is `textContent` (no rendered-text algorithm) | dom/text | 5 |
| W10 | **Fixed** (fixed: `:has()` with relative selectors in cs-css). Was: no `:has()` | dom/selectors | 5 |
| ~~W11~~ | ~~`String.prototype.normalize` doesn't decompose (NFD/NFKD tables)~~ fixed (NFC, NFD, NFKC, NFKD from the UCD: `tools/gen_normalize.py` writes `normalize_data.rs`, `normalize.rs` runs UAX #15; the NormalizationTest conformance test passes all lines) | js/strings | done |
| W12 | **fixed**: BigInt and Proxy are both in; the js/numbers and js/proxy-reflect lines are gone (ArrayBuffer, DataView and typed arrays exist too) | — | 7 |
| W13 | fixed: `1ex` is the font's x-height (OS/2 `sxHeight`, else the 'x' glyph) | layout/units | done |
| W14 | fixed: sub/super shifts are size/5+1 and size/3+1; ascent and descent are whole pixels, half-leading floored above | layout/line-height | done |
| W15 | fixed (same whole-pixel font metrics and floored half-leading as W14) | paint/backgrounds, paint/borders | done |
| W16 | ~~gradients, content-box backgrounds, `ridge`/`groove`, dotted and dashed patterns~~ fixed: radial gradients, `to <corner>` angles, premultiplied stops, `background-clip`/`-origin`, Blink's dark/light shades and two-half ridge/groove, dotted dots and dashes with Blink's gap fitting; pixel lines removed (mean 2.59 → 0.48 and 2.02 → 0.64); conic, repeating and px-stop gradients added later; mitred corners between differently coloured solid sides added later | paint/backgrounds, paint/borders | done |
| W17 | ~~broken image with alt text keeps its size~~ fixed (shrink-to-fit inline-block with the text and 16px for the icon); ~~the broken-image icon is not drawn~~ fixed (a procedural 16×16 icon in cs-paint). ~~the pixelated 2×2 image is blurred~~ fixed (`image-rendering` parsed and inherited in cs-css; `pixelated`/`crisp-edges` sample nearest-neighbour in cs-gfx). The teal svg is drawn now (W6): 0.12% of pixels differ, mean 0.06, where it was 0.80%; the pixels line was already removed | paint/images | done |
| W18 | **Fixed** (fixed: `el.style` keeps longhands (shorthands expand and compose again), `cssText` is re-serialized with `;`). Was: CSSOM: longhands are not read back from shorthands; `cssText` lacks the final `;` | dom/cssom | 5 |
| W19 | not a bug: the native engine logs a failed image load to the console; CEF doesn't pass network errors on | paint/images | — |

After A1–A4 (all done): stage E (TDZ, `with` and direct `eval` in kelp, §4.7) is done too. Stage 5 round 1 fixed most of the worklist above; W2 and W12 are fixed since (as are W6 and W7).

### 4.10 Open findings from the verification pass

The verification pass ([`VERIFICATION.md`](VERIFICATION.md)) fixed most of
what it found. These are left; each is described there under its number.
F9 (memory limits) is fixed: see [F9](VERIFICATION.md#f9-no-resource-limits-fixed). F92 was fixed with audit A4.

| # | Open | Where |
|---|---|---|
| F3 | a full test262 run takes about 100 s instead of 17 s: `built-ins/RegExp/property-escapes` now runs (about 0.4 s per file and mode) | [F3](VERIFICATION.md#f3-test262-run-time) |
| F11 | 10,000 `setInterval(f, 0)` timers or 100,000 `pushState` calls take about 30 s to settle (the browser stays alive) | [F11](VERIFICATION.md#f11-slow-storms) |
| F43 | `--dump-layout` ignores `--no-js` and `-v` | [F40 to F47](VERIFICATION.md#f40-to-f47-terminal-and-shell-part-2) |
| F47 | after the 30 ms escape timeout, a terminal reply split by a slow link is typed as keys | [F40 to F47](VERIFICATION.md#f40-to-f47-terminal-and-shell-part-2) |
| F77 | **Reduced, not open** (the report counts it apart from the open ones): Chromium still makes two requests at start-up (`update.googleapis.com`, `www.google.com`); the README says so | [F77](VERIFICATION.md#f77-chromiums-background-traffic) |

Recorded, not numbered ([list](VERIFICATION.md#recorded-not-numbered)):
- **Referrer policies:** only the default (strict-origin-when-cross-origin);
  `<meta name=referrer>`, the `Referrer-Policy` header and
  `rel=noreferrer` are ignored, so a page that asks for no Referer still
  sends its origin.
- **Public suffixes:** the cookie jar has no public-suffix list
  (`Domain=co.uk` is accepted; the README says so).
- **Character sets:** `charset::decode` doesn't let a BOM override the
  given encoding (XHR `responseText` with a `charset=`); the
  `<meta charset>` prescan doesn't skip comments; `TextDecoder`
  (`js/net.js`) has its own label table, without Latin-9.
- **URLs:** IDNA has no UTS #46 mapping, so full-width digits become
  punycode labels instead of an IPv4 address (stricter, not a bypass).
- **Rendering differences from Chromium:** now measured and listed by the
  differential suite (§4.9, A4-W1 to W19); disabled buttons keeping black
  text is the one it doesn't catch yet (form controls are compared by
  boxes, and W1 covers that page).

---

## 5. Command reference

```bash
# build
cargo build --release                         # cellsurf with both engines
cargo build --release --no-default-features   # native engine only

# run
./target/release/cellsurf [--engine cef|native] [--protocol kitty|sixel|iterm2|blocks] [--no-js] [URL]
./target/release/cellsurf --dump-png out.png --size 1280x800 --scale 1 --engine native URL
./target/release/cellsurf --dump-layout out.txt URL
./target/release/cellsurf --demo

# kelp
cargo run --release -p kelp --bin kelp -- file.js | -e 'code' | main.mjs | --module file.js | --dump-bytecode file.js
KELP_GC_STRESS=1 cargo run -p kelp --bin kelp -- file.js

# tests
cargo test --workspace --release
cargo test --release --workspace --exclude cs-cef --no-default-features   # without CEF, as CI runs it
cargo test --release -p cs-native                     # headless JS/DOM tests
KELP_GC_STRESS=7 cargo test --release -p cs-native     # same, collecting every 7 allocations
cargo test --release -p cellsurf --test e2e           # pty end-to-end (CELLSURF_E2E_CEF=1 for the Chromium tests)
cargo run --release -p cs-bench -- run                  # benchmarks: wall time and counters (BENCHMARKS.md)
cargo run --release -p cs-bench -- check                # counters against bench/baseline.json (also in cargo test)
cargo run --release -p cs-fuzz -- run --iters 2000     # fuzz campaign; exit 1 on a finding (crates/cs-fuzz/README.md)
cargo run --release -p cs-fuzz -- replay                # the regression corpus (also in cargo test)
cargo run --release -p cs-fuzz -- min TARGET FILE       # minimise a failing input
cargo test --release -p kelp                          # tests/js/*.js, tests/modules, runner unit tests
python3 tools/gen_fixtures.py                         # regenerate codec fixtures (PIL)

# test262
cargo run --release -p kelp --bin test262 -- --root ~/tc39/test262 [FILTER…] [-v] [--jobs N] [--timeout S]
cargo run --release -p kelp --bin test262 -- --root ~/tc39/test262 --baseline crates/kelp/test262/baseline.tsv
```

**Note on test262 timing.** The runner spawns worker processes of its own
binary. If you rebuild kelp from a different working-tree state, for
example after a `git stash`, rebuild again before running the suite.
Otherwise the run measures a stale binary; this happened once during
development.

---

## 6. Facts learned along the way

- **CEF in containers:**
  - Chromium needs `--no-sandbox` as root (cellsurf's option of that name);
  - without a display it runs with `ozone-platform=headless`;
  - its child processes inherit stdout/stderr, so cellsurf redirects both
    to the log before starting CEF, to keep the screen clean.
- **Kitty graphics:**
  - images are placed at `z = -1073741825`, under cells with non-default
    backgrounds, so text overlays (menus, console) cover them without
    deleting them;
  - in tmux, cellsurf uses Unicode placeholders (needs `allow-passthrough
    on`);
  - teardown deletes by id.
- **Sixel tiles** are aligned to multiples of 6 pixel rows; the tile height
  is a multiple of `6/gcd(cell_h, 6)` cells.
- **kelp performance** (release): `fib(27)` 84 ms; 1M string appends 0.2 s;
  2.8 MB of JS parsed and compiled in about 0.4 s. 5,000 nested divs lay
  out in about 80 ms after the empty-block memo, 5,000 sibling divs in
  about 20 ms (measured again in the verification pass, 2026-11-29).
- **Wikipedia** renders natively and runs its JS (jQuery, ResourceLoader)
  without console errors. It needs grid and SVG to look right.
- **In the test262 runner,** `$262.gc` only *requests* a collection at the
  next safepoint (it sets `heap.since_gc = heap.threshold`). Collecting
  synchronously inside a native could free values held in Rust locals.
- **Module evaluation driver bug** (fixed in `ff522ca`): calling module
  bodies as `fs[i]()` made top-level `this` the array. Always call through
  a local, `const f = fs[i]; f()`, when `this` must be `undefined`.
- **GC stress used to be weak** (fixed in stage 1): after the first
  collection the threshold grew back to twice the live heap, so
  `KELP_GC_STRESS=N` collected often only once. `Heap::set_stress` now
  keeps the threshold fixed. The tests pass at `N=1` too.
