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

Places in the code where the next steps plug in are marked
**`TODO(handoff)`**. Find them all with `grep -rn "TODO(handoff)" crates`.

---

## 0. Where things stand (2026-11-02)

**Project.** cellsurf is a mouse-aware terminal web browser that draws pages
as pixels (Kitty graphics, Sixel or iTerm2 images, with a half-block
fallback). It has two interchangeable page engines behind one Rust trait
(`cs_api::Engine`/`Tab`):
- **CEF:** Chromium Embedded Framework 156, off-screen rendering.
- **native:** everything written from scratch. That includes HTML, CSS,
  layout, paint, fonts, image codecs, HTTP/1.1 (TLS via rustls), and our own
  JavaScript engine, **kelp**.

**Repository:** `farvanyoshi/bored-w-claude`. All work is on the branch
**`claude/friendly-dirac-656yjf`**, merged into `main` through pull
requests (PR #1 brought in everything up to the handoff). After a merge,
restart the work branch from `main` and open a new PR for the next stage.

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
| *(the handoff commit)* | this document, `tools/xdrive.py`, `TODO(handoff)` markers, and the in-progress loader below |

**In progress when handed off: M8 part 2, step B (module scripts in the
native engine).** These pieces are written and compile, but are deliberately
**not wired up**, so behaviour is unchanged from `ff522ca`:
- `crates/cs-native/src/cors.rs`: same-origin/CORS/mixed-content/`file:`
  rules, module request/response helpers, unit tests (passing). It is
  declared `#[allow(dead_code)]` until used.
- `crates/cs-native/src/js/modules.rs`: the document's module loader:
  - the import map and its resolution;
  - module graphs waiting for files;
  - hooks for dynamic `import()` and `import.meta`;
  - `Js::modules_pump`, `Js::run_module`, …
  - It is declared `#[allow(dead_code)]` until used.
- `crates/cs-native/src/js/mod.rs`: `HostState.modules: ModState`.
- `crates/cs-native/src/js/natives.rs`: native `resolveModule` registered.
- `crates/cs-native/src/js/dom.js`: an `importMeta(meta, url, base)` hook in
  the object dom.js returns.
- `crates/cs-net/src/http.rs`: `Request.cookie_origin` and
  `Request::cookies_allowed()`. Cookies are sent and stored only while the
  URL (after redirects) has that origin, which is fetch's
  `credentials: "same-origin"`.

**Tests at handoff:** `cargo test --workspace --release` passes 165 tests.
§1.10 has the per-crate counts.

**test262 at handoff** (test262 `91c70759`): **82.5%** of 37,587 runnable
files, 0 crashes, 0 timeouts.
- built-ins 88.6%, language 79.9%, annexB 54.9%;
- module-code 87.7%, top-level-await 97.6%, dynamic-import 91.2%.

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
sudo apt-get install -y build-essential pkg-config cmake ninja-build git curl python3 python3-pil \
  xvfb xterm imagemagick tmux \
  libnss3 libatk1.0-0t64 libatk-bridge2.0-0t64 libcups2t64 libdrm2 libgbm1 libxkbcommon0 \
  libxcomposite1 libxdamage1 libxrandr2 libpango-1.0-0 libasound2t64 libgtk-3-0t64 \
  fonts-dejavu-core fonts-liberation fonts-liberation2 fonts-noto-color-emoji fonts-freefont-ttf
# optional, for tools/xdrive.py (driving a real terminal under Xvfb):
sudo apt-get install -y python3-xlib
```

What each group is for:
- **`build-essential`, `cmake`, `ninja-build`:** the `cef-dll-sys` build
  script. The versions used were gcc 13.3, cmake 3.28 and ninja 1.11.
- **`libnss3` … `libgtk-3-0t64`:** Chromium's runtime libraries (the CEF
  engine only).
- **`python3-pil`:** `tools/gen_fixtures.py` regenerates the codec fixtures
  with PIL. Version 12.3 was used.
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

### 1.4 The repository

```bash
git clone https://github.com/farvanyoshi/bored-w-claude
cd bored-w-claude
git checkout claude/friendly-dirac-656yjf
```

### 1.5 CEF (Chromium) binaries

- The `cef` cargo feature is on by default. `cargo build`, and
  `cargo test --workspace`, compile `cs-cef`, which needs CEF **156.0.15**
  (~330 MB).
- `.cargo/config.toml` sets `CEF_PATH=.cache/cef` relative to the repo, and
  `.cache/` is git-ignored.

```bash
./tools/fetch-cef.sh            # curl-based download; honours HTTPS_PROXY and the system CA store
```

- Without the script, the first build downloads CEF by itself. That fails
  behind TLS-intercepting proxies, which is why the script exists.
- To build the native engine only, with no Chromium at all:
  `cargo build --release --no-default-features`. Some tests still build the
  `cellsurf` crate, so for those run `cargo test -p <crate>` per crate.
- The CEF engine runs with `--no-sandbox` (required as root in containers);
  this is documented in the README.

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

- `-ti vt340` turns on xterm's Sixel support.
- `tools/xdrive.py` moves and clicks the mouse, types, and takes
  screenshots through XTest; its docstring lists the commands. Open the PNG
  to check the result.
- xterm doesn't answer `CSI 14/16/18 t`, so cellsurf gets the cell size from
  `TIOCGWINSZ` and XTSMGRAPHICS.
- A real kitty binary was never run. Executing a downloaded kitty was
  refused in the original sandbox, and Kitty support is verified by the
  VirtualScreen tests instead. If you have kitty or Ghostty locally, try
  `cellsurf --protocol kitty`.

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
| `CEF_PATH` | where CEF lives (default `.cache/cef` via `.cargo/config.toml`) |
| `CELLSURF_HOME` | data directory instead of `~/.cellsurf` (config, bookmarks, history, logs, profiles) |
| `CELLSURF_E2E_CEF=1` | also run the Chromium e2e test (`cargo test -p cellsurf --test e2e`) |
| `CELLSURF_NET_TESTS=1` | run live-network tests in cs-net |
| `CELLSURF_KITTY_PLACEHOLDERS=1` | force Kitty Unicode-placeholder mode (tmux-style) |
| `KELP_GC_STRESS=N` | kelp collects every N allocations (finds missing GC roots). Works for the `kelp` CLI and for cs-native pages |
| `KELP_TEST262=DIR` | default `--root` for the test262 runner |
| `KELP_MODULE=1` | `kelp FILE` runs FILE as a module (same as `--module`/`-m`, or a `.mjs` name) |

### 1.10 Check the setup

```bash
cargo build --release                       # builds everything incl. cs-cef (needs CEF)
cargo test --workspace --release            # expect: all ok, 165 tests
cargo test --release -p kelp                # JS engine suites (also under GC stress)
cargo run --release -p kelp --bin test262 -- --root ~/tc39/test262 \
    --baseline crates/kelp/test262/baseline.tsv     # ~20 s; must print "no regressions"
./target/release/cellsurf --demo            # terminal self-test (box follows the mouse)
./target/release/cellsurf --engine native https://example.com
```

Per-crate test counts at handoff:

| Crate | Tests |
|---|---|
| cellsurf | 3 unit + 7 e2e |
| cs-api | 2 |
| cs-cef | 1 |
| cs-codec | 15 + 4 fixtures |
| cs-css | 9 |
| cs-dom | 1 |
| cs-font | 2 |
| cs-gfx | 1 |
| cs-html | 11 |
| cs-layout | 14 |
| cs-native | 13 (10 JS + 3 CORS) |
| cs-net | 7 + 2 server |
| cs-paint | 1 |
| cs-term | 26 |
| kelp | 18 unit + 4 runner + 17 JS files + 6 modules |

The e2e tests spawn the real binary in a pty. They take ~1–2 minutes and
need nothing graphical.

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
  generally; existing `unsafe` is limited to libc calls in cs-term, cellsurf
  and cs-cef.

### Honest networking

- The native engine sends an honest User-Agent
  (`cs_net::http::DEFAULT_USER_AGENT`, which names cellsurf and links the
  repo).
- **Never** spoof browser UAs or otherwise try to get past bot checks or
  robot policies. For example, Wikimedia rejects some automated traffic, and
  that is accepted.
- Never disable TLS verification or work around proxies' access denials.

### Containment

A hostile page must not take the browser down. Every new JS-facing feature
has to keep these invariants:
- **Task budget:** each task (script, event, timer, module evaluation) runs
  under `Js::start_task`/`end_task` with a 3 s budget (`TASK_BUDGET`). A
  blocking native (sync XHR) must **extend `vm.deadline` by the time it
  blocked**.
- **Contained panics:** all JS entry goes through `TabCore::js_task`, which
  wraps it in `catch_unwind`. A panic there turns JS off for that page.
- **Stack guard:** recursion on the Rust stack calls `kelp::stack::ok()`
  (see `crates/kelp/src/stack.rs`).
- **Depth caps:** the HTML parser flattens nesting past depth 512, and the
  cascade/render has its own cap (`MAX_RENDER_DEPTH`). Cloning and
  serializing are iterative.
- **Bounded growth:** anything driven by page input must be bounded: queues,
  record lists, storage quotas, the number of fetches in flight.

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
- **check:** `cargo fmt --check`, clippy with `-D warnings`, the tests, and
  the cs-native tests under `KELP_GC_STRESS=7`.
- **test262:** fetches test262 at the pinned commit and runs the
  `--baseline` gate.

CI leaves out `cs-cef` (the CEF download is ~330 MB) and builds everything
else with `--no-default-features`. Run the CEF tests locally.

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
- The whole DOM, written in JavaScript on top of ~80 natives `N.*` that
  only it can reach.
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
| 1 | Module scripts | §4.B | S–M |
| 2 | fetch / XHR / CORS | §4.C | L |
| 3 | Storage, MutationObserver, small APIs; close M8 | §4.D, §4.E | M |
| 4 | kelp round 1: early errors, identifier escapes, private names, TDZ, namespace internals | §4.7 | M |
| 5 | Inner scrolling, then CSS grid | §4.6 (1–2) | L |
| 6 | Transforms, SVG, WebP | §4.6 (3–5) | L |
| 7 | kelp round 2: ArrayBuffer and typed arrays, then Proxy (replaces the end-of-task sync for `dataset`, `style` and Storage in `dom.js`) | §4.7 | L |
| 8 | Golden tests, performance, final docs | §4.8 | M |

The current milestone is **M8 part 2**, approved scope:
- **B:** module scripts;
- **C:** fetch/XHR/CORS;
- **D:** storage, MutationObserver and small APIs;
- **E:** tests, docs, commit.

It is one commit, **"M8 (part 2): module scripts, fetch/XHR with CORS,
storage, MutationObserver"**. Splitting it into several commits is fine too.
After that come M9 (layout depth), M10 (polish) and the kelp conformance
work (§4.7).

### 4.B Module scripts in the native engine (started)

**Goal (browser behaviour):**
- **Ordering:**
  - `<script type=module>`, inline or `src`, is **deferred by default**: it
    runs after parsing, in document order with `defer` scripts;
  - with `async`, it runs as soon as its whole graph is loaded;
  - `nomodule` classic scripts stop running.
- **Import maps:** `<script type=importmap>` works.
- **Dynamic `import()`** works from classic scripts, modules and the
  console.
- **`import.meta`:** `{ url, resolve() }`.
- **Load accounting:** module fetches count toward load progress, and the
  `load` event waits for them.
- **Cross-origin modules** need CORS; `file:` pages may import from their
  own directory tree.
- **Errors:**
  - fetch failures fire `error` on the `<script>`;
  - parse and resolution errors are logged as `Uncaught SyntaxError/TypeError …`;
  - evaluation errors are logged as uncaught.

**Already written** (see §0): `cors.rs` and `js/modules.rs`. Read
`js/modules.rs` first; its doc comment explains the flow. Key types and
calls:
- **`ModError`:**
  - `Fetch(url, why)`: the reason was already logged;
  - `Syntax(text)`;
  - `Resolve(msg)`.
- **`GraphState`:** `Ready(ModuleId)` | `Failed(ModError)`.
- **`Js::add_import_map(text, base)`**
  - Merges rules; earlier ones win. Keys and addresses are normalised the
    spec way (URL-like keys become URLs). Entries are sorted longest-first.
  - Maps that arrive after module loading started are ignored with a
    console error.
- **`Js::prepare_module_script(n, src: Option<&Url>, text, base)`**
  - Registers a graph owned by script node `n`.
  - Inline modules are compiled at once under the key
    `<base without fragment>#inline-module-<node id>`. `import_meta_hook`
    strips that suffix, so `import.meta.url` is the document base.
- **`Js::modules_dirty()`:** a graph was added and needs a pass.
- **`Js::take_module_fetches() -> Vec<(url, kind)>`:** files the graphs
  need, each requested at most once.
- **`Js::modules_pump(arrived: Vec<(url, kind, Result<text, why>)>)`**
  1. Compiles the arrivals; failures are remembered per URL.
  2. Walks every waiting graph (`graph_state`): resolves each specifier
     through the import map, calls `module_set_dep`, and requests what's
     missing.
  3. Settles finished graphs:
     - script graphs go to `ModState.scripts` (polled by the tab);
     - dynamic imports are evaluated right away (`finish_dynamic_import`,
       inside `start_task`/`end_task`), then their retained promise is
       released.
  4. Loops while evaluation queued new imports, at most 64 rounds.
- **`Js::module_script_settled(n)` / `take_module_script(n)`:** what the
  tab's ordering logic uses.
- **`Js::run_module(id, what)`:** links and evaluates, then reports a
  synchronous error or a rejected evaluation promise as `Uncaught …`. A
  rejection after top-level `await` surfaces later as an unhandled rejection
  (step D adds that reporting).
- **`modules::dynamic_import_hook` / `import_meta_hook`:** the kelp hooks
  to install.
- **`cors::module_request(page_url, url, kind) -> Result<Request, String>`**
  - Applies the policy (mixed content, `file:` rule).
  - Sets `Accept`, `cookie_origin = page origin` (credentials same-origin),
    and `Origin` when cross-origin.
- **`cors::module_response(page_url, &Response, kind) -> Result<String, String>`**
  - Re-checks the policy on the final URL and runs CORS on cross-origin
    responses.
  - Requires HTTP 2xx and a JavaScript MIME type (JSON for
    `kind == "json"`; no MIME check for `file:`).
  - Decodes UTF-8.

**Wiring, step by step:**

1. **`page.rs`**
   - Add `Res::Module(String /*url*/, String /*kind*/)`.
   - Add `pub module_src: Vec<(String, String, Result<String, String>)>` to
     `Page`, initialised empty in `Page::new`.
   - Add the method:
     ```rust
     /// Fetch a module file for the page (counted in load progress).
     pub fn fetch_module(&mut self, fetcher: &Fetcher, url: String, kind: String) {
         let req = Url::parse(&url)
             .map_err(|e| e.to_string())
             .and_then(|u| crate::cors::module_request(&self.url, &u, &kind));
         match req {
             Ok(r) => self.submit(fetcher, r, Res::Module(url, kind)),
             Err(why) => self.module_src.push((url, kind, Err(why))),
         }
     }
     ```
     A policy error should also be logged. Return it, or push a warning the
     tab can log: "Failed to load module script {url}: {why}".
   - In `on_fetch`, add `Res::Module(url, kind)`:
     - `Ok(resp)` → `cors::module_response(&self.url, &resp, &kind)`;
     - `Err(e)` → `Err(e.message)`.
     - When the result is `Err(why)` and `warn` is still `None`, set
       `warn = Some(format!("Failed to load module script {url}: {why}"))`.
     - Push the result onto `module_src`.
     - The `warn` match that names the failing resource also needs a
       `Res::Module(u, _) => u.clone()` arm.
   - `script_kind`:
     - add `ScriptKind::ImportMap` for `type="importmap"`;
     - return `Other` for a classic script with a `nomodule` attribute,
       since modules are supported now.
     - Script-inserted scripts use the same function, so that covers them
       too.

2. **`js/mod.rs`, in `Js::new`**
   - After building `Hooks`, store dom.js's `importMeta` hook:
     `host(&mut vm).modules.meta_hook = Some(get("importMeta")?)`. `get`
     already persists it.
   - Set `vm.host.dynamic_import = Some(modules::dynamic_import_hook)` and
     `vm.host.import_meta = Some(modules::import_meta_hook)`.
   - Remove the `#[allow(dead_code)]` on `mod modules;` and fix whatever is
     really unused.

3. **`tab/scripting.rs`**
   - **`parser_script(n)`:**
     - **`ScriptKind::ImportMap`:** if `mark_started(n)`, run
       `js_task(|js| js.add_import_map(&text, &base))`. Inline only:
       `src` on an import map is an error per spec, so log and ignore it.
     - **`ScriptKind::Module`:**
       1. `mark_started(n)`.
       2. Resolve `src` against `p.base`. On a bad URL, log a warning and
          fire `error`.
       3. `js_task(|js| js.prepare_module_script(n, url.as_ref(), &text, &base))`.
       4. Push `n` onto `p.async_scripts` if the element has `async`,
          otherwise onto `p.deferred`.
       5. Call `self.pump_modules()` so fetching starts at once.
       6. Remove the "doesn't run yet" warning and the
          `TabCore.module_warned` field.
   - **New `pump_modules()`:**
     ```rust
     pub(super) fn pump_modules(&mut self) {
         for _ in 0..16 {
             let Some(js) = self.js.as_mut() else { return };
             let arrived = self.page.as_mut().map(|p| std::mem::take(&mut p.module_src)).unwrap_or_default();
             if arrived.is_empty() && !js.modules_dirty() { return; }
             self.js_task(|js| js.modules_pump(arrived));
             let want = self.js.as_mut().map(|j| j.take_module_fetches()).unwrap_or_default();
             let Some(p) = self.page.as_mut() else { return };
             for (url, kind) in want { p.fetch_module(&self.fetcher, url, kind); }
         }
     }
     ```
     Call it from `pump_scripts()` after the parse loop, before
     `run_ready_scripts()`.
   - **`js_wakeup()`:** return `Some(Instant::now())` while
     `js.modules_dirty()`, because an `import()` inside an event handler must
     be serviced without waiting for input.
   - **`run_ready_scripts()`:** generalise "ready" and "run":
     ```rust
     fn script_ready(&mut self, n: NodeId) -> bool {
         self.page.as_ref().is_some_and(|p| p.script_src.contains_key(&n))
             || match self.js.as_mut() { Some(j) => j.module_script_settled(n), None => true /* JS died: don't block */ }
     }
     fn run_queued_script(&mut self, n: NodeId) {
         if let Some(res) = self.page.as_mut().and_then(|p| p.script_src.remove(&n)) {
             return self.exec_external(n, res);
         }
         match self.js.as_mut().and_then(|j| j.take_module_script(n)) {
             Some(GraphState::Ready(id)) => {
                 let external = /* n has a src attribute */;
                 self.js_task(|js| {
                     js.run_module(id, "module script");
                     if external { js.simple(Some(n), "load", false, false); }
                 });
             }
             Some(GraphState::Failed(ModError::Fetch(..))) => { self.js_task(|js| js.simple(Some(n), "error", false, false)); }
             Some(GraphState::Failed(ModError::Syntax(t))) => self.log(LogLevel::Error, format!("Uncaught {t}")),
             Some(GraphState::Failed(ModError::Resolve(m))) => self.log(LogLevel::Error, format!("Uncaught TypeError: {m}")),
             None => {}
         }
     }
     ```
     Use these in both loops: async (first ready) and deferred (front,
     only when ready).
   - **`apply_action`:** handle a new `Action::PrepareScript(n)` (below) by
     running the same Module/ImportMap preparation. Inserted modules always
     go to `async_scripts`.

4. **`js/natives.rs`, `run_inserted_scripts`.**
   - For `ScriptKind::Module` and `ScriptKind::ImportMap`, mark the script
     started and push `Action::PrepareScript(sc)`; add the variant to
     `Action` in `js/mod.rs`. Inline modules need non-empty text, as with
     classic scripts.

5. **Edge cases to handle or document:**
   - `document.currentScript` is `null` in modules (`run_module` already
     clears it).
   - The same module URL used by two `<script>`s is evaluated once; the
     second `run_module` gets an already-settled promise.
   - **JSON modules:** `import x from './a.json' with { type: 'json' }`
     arrives as kind `"json"`. A URL imported both as JS and JSON is an edge
     case to ignore: the first wins.
   - **`<base href>` changes after preparation** don't affect modules
     already prepared.
   - **CSP and SRI** (`integrity` attributes) are not implemented, so
     document `integrity` as ignored.

6. **Tests (`src/tests.rs`):**
   - **`module_scripts_order_and_import_maps`** (file fixtures):
     - a classic inline script, a module with `src`, an inline module, a
       `defer` classic and an `async` module each push to `window.order`;
     - the deferred ones must come in document order, after parsing and
       before `DOMContentLoaded`;
     - an import map maps `"lib"` to `./lib/index.js` (in a subdirectory);
     - an inline module uses `import.meta.url` and
       `import.meta.resolve('lib')`;
     - JSON modules work;
     - a `nomodule` script doesn't run.
   - **`dynamic_import`:**
     - `import('./m.js')` from a click handler resolves to the namespace;
     - a bare specifier rejects with TypeError;
     - a missing file rejects with TypeError and fires no unhandled error;
     - a module that throws rejects with that error.
   - **`module_cors`** (needs HTTP; see §4.E):
     - a page on server A imports from server B without
       `Access-Control-Allow-Origin`: blocked, the script gets `error`, and
       the console shows the CORS message;
     - with `ACAO: *` it works;
     - a JS file served as `text/plain` is blocked (MIME);
     - cookies are not sent cross-origin (B records the `Cookie` header).
   - Run once with `KELP_GC_STRESS=7`.

### 4.C `fetch`, `XMLHttpRequest`, and the network policy

**Goal:** scripts can make HTTP requests with browser semantics and the
same-origin policy.

**API surface (in `dom.js`):**
- **`Headers`:** case-insensitive, ordered, iterable; `append`, `set`,
  `get` (comma-joined), `has`, `delete`, `forEach`, `entries`/`keys`/
  `values`, `getSetCookie`.
- **`Request(input, init)`:** `method` (normalised; CONNECT/TRACE/TRACK
  throw), `url`, `headers`, `body`, `mode` (`cors` default; `same-origin`,
  `no-cors`), `credentials` (`same-origin` default; `include`, `omit`),
  `redirect` (`follow`/`error`/`manual`), `signal`, `cache` (ignored),
  `referrer`/`referrerPolicy` (ignored), `clone()`.
- **`Response`:** `status`, `ok`, `statusText`, `url`, `redirected`,
  `type` (`basic`/`cors`/`opaque`), `headers`, `body` (null: no streams),
  `bodyUsed`, plus:
  - `text()`, `json()`, `blob()`, `formData()` (urlencoded and multipart
    parsing);
  - `arrayBuffer()` rejects with `NotSupportedError`, since kelp has no
    typed arrays;
  - `clone()`;
  - statics `Response.error()`, `Response.json()`, `Response.redirect()`.
- **`fetch(input, init) -> Promise<Response>`.**
- **`XMLHttpRequest`:**
  - `open(method, url, async = true, user, password)`;
  - `setRequestHeader`, `send(body)`, `abort()`;
  - `readyState` 0–4 and `status`/`statusText`;
  - `getResponseHeader`/`getAllResponseHeaders` (cross-origin: safelisted
    plus `Access-Control-Expose-Headers` only);
  - `responseType` `""`/`text`/`json`/`document` (`DOMParser`)/`blob`
    (`arraybuffer` → NotSupportedError);
  - `response`, `responseText`, `responseURL`, `responseXML`;
  - `timeout`, `withCredentials`, `overrideMimeType`;
  - events: `readystatechange`, `loadstart`, `progress` (one, at the end),
    `load`, `error`, `abort`, `timeout`, `loadend`, plus `on*` handlers;
  - `upload` as an inert `XMLHttpRequestEventTarget`.
- **`Blob(parts, {type})`, `File(parts, name, {type, lastModified})`:**
  - Store bytes as a JS "binary string": one char per byte, `0x00–0xFF`.
  - Strings are UTF-8 encoded through a native, `N.utf8Encode(str)` →
    binary string.
  - Methods: `size`, `type`, `slice()`, `text()` (`N.utf8Decode`), and
    `arrayBuffer()` rejecting.
- **`FormData(form?)`:** `append`/`set`/`get`/`getAll`/`has`/`delete`/
  iteration. Built from a `<form>`, it reuses the submission code's list of
  successful controls; expose that through a native, e.g.
  `N.formEntries(form)` → `[[name, value], …]`.
- **`URLSearchParams`** already exists.
- **`TextEncoder`/`TextDecoder`:** add them too. TextEncoder can return a
  plain Array of bytes, since there's no Uint8Array; document that.
- **`AbortController`** already exists. Wire `signal` into fetch and XHR:
  abort → reject with `AbortError`, and `N.fetchCancel(id)`.

**The request path (Rust):**
1. dom.js validates and builds a descriptor:
   `{method, url, headers: [[k, v]…], body: binaryString | null, mode, credentials, redirect}`.
   It then calls `N.fetchStart(desc)`, which returns a numeric `id`, and
   keeps `pending.set(id, {resolve, reject, …})`.
2. The native `fetchStart`, in a new `src/js/net.rs` (keep `natives.rs`
   from growing further), does the following:
   1. **Resolve** the URL against the document base. It must parse, and the
      scheme must be http(s)/data/blob/file.
   2. **Policy:** apply `cors::may_request(page.url, url)` (mixed content,
      `file:` rule). Policy errors reject at once with `TypeError`
      ("Failed to fetch"), and the console logs the reason.
   3. **Headers:** drop **forbidden request headers** silently. These are
      Accept-Charset, Accept-Encoding, Access-Control-Request-Headers,
      Access-Control-Request-Method, Connection, Content-Length, Cookie,
      Cookie2, Date, DNT, Expect, Host, Keep-Alive, Origin, Referer, Set-Cookie,
      TE, Trailer, Transfer-Encoding, Upgrade and Via, plus anything starting
      with `proxy-` or `sec-`. Add a `forbidden_request_header(name)` helper to
      `cors.rs`.
   4. **Same-origin requests:** cookies follow `credentials`
      (`same-origin`/`include` → `cookie_origin = page origin` or no
      restriction; `omit` → `with_cookies = false`).
   5. **Cross-origin requests:**
      - add `Origin: <page origin>`;
      - cookies only with `credentials: "include"`;
      - **simple request** if the method is GET/HEAD/POST and every header
        is CORS-safelisted. That means Accept, Accept-Language,
        Content-Language, or Content-Type of
        `application/x-www-form-urlencoded`, `multipart/form-data` or
        `text/plain`, with values ≤128 bytes and no unsafe bytes; add a
        `cors_safelisted_request_header(name, value)` helper;
      - otherwise **preflight**: an `OPTIONS` request with
        `Access-Control-Request-Method` and
        `Access-Control-Request-Headers` (sorted, lower-case), and no
        cookies;
      - the preflight response must pass `cors_check`. Its
        `Access-Control-Allow-Methods` must include the method (or `*`
        without credentials), and `Access-Control-Allow-Headers` must cover
        the headers (or `*` without credentials). Then the real request is
        sent;
      - preflight results can be cached per (origin, URL) for
        `Access-Control-Max-Age` seconds (optional).
   6. **`mode: "same-origin"`** with a cross-origin URL → TypeError.
      **`mode: "no-cors"`** → only simple methods; the response is
      **opaque**: status 0, no headers, empty body, `type: "opaque"`.
   7. **`redirect: "error"`/`"manual"`:** set
      `Request.follow_redirects = false`. For `manual`, resolve with an
      `opaqueredirect`-type response (status 0).
   8. **Submit without counting toward page load:** browsers' `load` event
      doesn't wait for fetch/XHR. Add a
      `Page::submit_uncounted(fetcher, req, Res::JsFetch(id))` that records
      `reqs` but leaves `total`/`done` alone, and make `on_fetch` not
      increment `done` for `JsFetch`.
   9. **Bound the work:** at most ~64 fetches in flight per page; more
      reject with TypeError.
3. When the response arrives, `on_fetch(Res::JsFetch(id))` stores the result
   in `page.js_fetch_done`. `TabCore::process`, or `pump_scripts`, then
   drains it:
   - **Waiting on a preflight:** check it. On success, submit the real
     request; on failure, settle with a network error.
   - **Otherwise:**
     - if cross-origin and `mode == "cors"`, run
       `cors_check(resp, origin, credentials == include)` **on the final
       URL**. Because cs-net follows redirects internally, a redirect from
       same-origin to cross-origin is caught here;
     - filter response headers. `Set-Cookie`/`Set-Cookie2` are never
       exposed. Cross-origin, only CORS-safelisted response headers
       (Cache-Control, Content-Language, Content-Length, Content-Type,
       Expires, Last-Modified, Pragma) and those listed in
       `Access-Control-Expose-Headers` are visible;
     - call dom.js's new hook
       `fetchDone(id, ok, status, statusText, url, redirected, type, headersFlat, bodyBinaryString, errorMessage)`
       inside `js_task`;
     - the hook settles the fetch promise or advances the XHR.
4. The pending state lives in a page-side table
   `js_fetches: HashMap<u64, FetchPlan>`. A `FetchPlan` holds:
   - the request;
   - the stage (`Preflight`/`Main`);
   - the credentials and mode;
   - whether it's cross-origin;
   - the page origin.
5. Navigation drops the page and VM. In-flight results for a dead page are
   ignored (`reqs` is gone), so nothing else is needed.

**Synchronous XHR** (`open(…, false)`): the native `N.fetchSync(desc)` does
policy, headers, preflight and CORS exactly as above, but blocks:
1. Spawn a thread that runs `env.client.fetch(req)` (the `Arc<Client>`).
2. Wait on a channel with `recv_timeout(10 s)`. On timeout, return a
   network error and leave the thread running.
3. **Extend the task deadline by the time spent blocked:**
   `vm.deadline = vm.deadline.map(|d| d + waited)`.
4. Log the deprecation warning browsers print: "Synchronous
   XMLHttpRequest on the main thread is deprecated…".

**Bodies:**
- Request bodies: string → UTF-8; `URLSearchParams` →
  `application/x-www-form-urlencoded;charset=UTF-8`; `FormData` → multipart
  with a random boundary; `Blob` → its bytes and type.
- Response text decodes as UTF-8, except XHR `responseText`, which honours
  the response charset (`cs_net::charset`).

**`document.cookie`:** already reads and writes the client jar, and hides
`HttpOnly` cookies (`header_for(url, true)` in `natives.rs`). Leave it as
is.

**Tests** (HTTP fixtures; see §4.E):
- same-origin text/json/headers/POST bodies;
- a cross-origin request blocked without ACAO (TypeError + console);
- allowed with ACAO;
- credentials `include` needs `ACAO: <origin>` +
  `Access-Control-Allow-Credentials: true`, and cookies flow only then;
- a preflight for a `PUT` with a custom header (the server records the
  OPTIONS request), and preflight failure;
- forbidden headers dropped (the server records request headers);
- exposed headers filtered;
- a redirect from same-origin to cross-origin re-checks CORS;
- mixed content blocked (an https page can't fetch http; test with a fake
  page URL through the policy unit tests rather than real TLS);
- `file:` pages reading siblings vs `../`;
- `AbortController` aborts;
- XHR async events in order, sync XHR returns inline, XHR `timeout`;
- a GC-stress run.

### 4.D Storage, MutationObserver, and small APIs

**`localStorage`** (persistent, per origin, shared by all tabs of the
engine):
- **Store:** new `src/storage.rs` with
  `Store { dir: Option<PathBuf>, areas: HashMap<String /*origin*/, Area>, dirty: HashSet<String>, events: Vec<StorageEvent> }`,
  where `Area` is an ordered `Vec<(String, String)>` plus a byte count.
- **Sharing:** put it in `Shared` as `Mutex<Store>`.
- **Options:**
  - add `NativeOptions.storage_dir: Option<PathBuf>`;
  - cellsurf `main.rs` passes `paths::data_dir().join("native-storage")`,
    or `None` with `--temp-profile` (`args.temp_profile`);
  - tests pass a temp dir.
- **Files:** one per origin:
  - name: percent-encode the origin, e.g. `https%3A%2F%2Fexample.com.tsv`;
  - lines: `key<TAB>value`, with `\\`, `\t`, `\n` escaped;
  - loaded lazily on first access;
  - written atomically (`.tmp` + rename) at the end of any task that
    changed the area (`Js::end_task` → a flag → the tab flushes after
    `js_task`).
- **Origins:**
  - `http(s)` → the usual origin;
  - `file:` → one shared `file://` area (as Chrome does);
  - opaque origins (`data:`, `about:blank`, sandboxed) → throw
    `SecurityError` on access.
- **Quota:** 5 MiB per origin, counted as UTF-16 code units of keys plus
  values, ×2 bytes. `setItem` past the quota throws a `QuotaExceededError`
  DOMException and changes nothing.
- **Natives:** `storageLength(kind)`, `storageKey(kind, i)`,
  `storageGet(kind, key)`, `storageSet(kind, key, value)`,
  `storageRemove(kind, key)`, `storageClear(kind)`, where `kind` is
  `"local"` or `"session"`. Rewrite dom.js's `Storage` class on top of
  them. Today it's an in-memory `Map` per VM.
- **Named properties** (`localStorage.foo = "x"`, `localStorage.foo`) need
  a Proxy, which kelp lacks. Either document the limitation, or mirror
  dataset's trick:
  - define accessors for existing keys when the object is created;
  - sync plain expando writes at the end of each task;
  - see `touchedDatasets`/`flushDatasets` in dom.js.

**`sessionStorage`:**
- per tab and origin, surviving navigations within the tab;
- `TabCore` owns `Rc<RefCell<HashMap<String, Area>>>`, passed to the
  natives through `Env` (add a field);
- the same natives with `kind = "session"`;
- same quota; not persisted.

**`storage` event:**
- When tab A changes `localStorage`, every *other* tab whose document has
  the same origin gets a `StorageEvent` on `window` with `key`, `oldValue`,
  `newValue`, `url` (A's URL) and `storageArea`. `clear()` sends a single
  event with `key: null`.
- Give each `TabCore` an id (a counter in `Shared`). Changes append
  `(origin, source_tab, key, old, new, url)` to `Store.events`.
- Each tab, in `process()`, takes the events for its origin that came from
  other tabs. Use per-tab cursors, or move them into per-tab queues at
  write time. Dispatch them through a dom.js hook `storageEvent(...)`.
- `StorageEvent` doesn't exist in dom.js yet; add it next to the other
  event classes. `PromiseRejectionEvent` and `MediaQueryListEvent`, used
  below, are missing too.

**`MutationObserver`** (dom.js has a no-op stub today):
1. **Recording (Rust).**
   - `HostState` gets `observers: usize` (a count of active
     registrations, kept by dom.js through `N.observing(delta)`) and
     `mutations: Vec<RawMutation>`.
   - `RawMutation` is one of:
     - `ChildList { target, added, removed, prev, next }`;
     - `Attributes { target, name, namespace, old }`;
     - `CharacterData { target, old }`.
   - While `observers > 0`, every mutating native appends records:
     `n_insert`, `n_remove`, `n_set_attr`, `n_remove_attr`, `n_set_text`
     (textContent and data), `n_set_inner_html` (one childList record:
     removed old kids, added new ones), and any outerHTML/
     insertAdjacentHTML/replaceChild/normalize paths in `natives.rs`.
   - Cap the list, e.g. 100,000 records; past that, drop and log once.
2. **Delivery (dom.js).**
   - `Js::end_task` runs microtasks and then calls a new dom.js hook,
     `deliverMutations()`.
   - The hook pulls raw records with `N.takeMutations()` (node wrappers
     included) and matches them against registrations:
     - `observe(target, {childList, attributes, characterData, subtree, attributeOldValue, characterDataOldValue, attributeFilter})`
       with the spec's defaults and validation TypeErrors;
     - subtree matching walks the target's ancestors at delivery time
       (simplified: no transient registrations for removed subtrees;
       document this).
   - It builds `MutationRecord`s (`type`, `target`, `addedNodes`,
     `removedNodes`, `previousSibling`, `nextSibling`, `attributeName`,
     `attributeNamespace`, `oldValue`, with old values only when
     requested).
   - It queues them per observer and calls each callback as
     `cb(records, observer)` in a try/catch that reports errors.
   - It repeats while callbacks cause new records (at most ~16 rounds),
     then runs microtasks again.
   - `takeRecords()` returns and clears the observer's queue;
     `disconnect()` removes its registrations and calls
     `N.observing(-n)`.
3. **Not recorded:** insertions made by the HTML parser while loading,
   because the parser writes to `cs_dom` directly. Browsers do report
   those, so document the gap.
   - To close it later: have `Page` record parser insertions while
     `observers > 0` by diffing child lists of open elements after each
     parser step. Low priority.

**`matchMedia` change events:**
- dom.js keeps the `MediaQueryList`s that have `change` listeners (or
  `onchange`), with their last `matches` value. `addListener`/
  `removeListener` should map to `change` listeners.
- A new hook, `mediaChanged()`, re-evaluates them (`N.media(q)`) and fires
  `MediaQueryListEvent('change', {media, matches})` on those that flipped.
- Call it after the `resize` event in `tab.rs` (the `TODO(handoff)` there)
  and after zoom changes.

**Unhandled promise rejections:**
- In `Js::end_task`, after `run_jobs`, drain `vm.unhandled`. Each entry is
  a rejected promise with no handler.
- Log each one as `Uncaught (in promise) <error_text(reason)>`. Fire
  `unhandledrejection` (a `PromiseRejectionEvent` with `promise` and
  `reason`, cancelable) on `window` first, and skip the log when it was
  canceled.
- Watch for double reporting with `Js::run_module`, which already removes
  its own promise.

**Tests:**
- localStorage persists across two `NativeEngine`s sharing a `storage_dir`:
  write in one, read in a new engine;
- quota exceeded throws `QuotaExceededError`;
- sessionStorage is per tab and survives navigation in the tab;
- a storage event reaches a second tab on the same origin but not the
  writer;
- MutationObserver: childList (append/remove/innerHTML), attributes with
  `attributeOldValue` and `attributeFilter`, characterData, `subtree`,
  `takeRecords`, `disconnect`, records delivered after microtasks in one
  batch;
- `matchMedia('(max-width: 500px)')` change on a viewport resize: the
  harness needs a `resize` helper that calls `Tab::resize`;
- an unhandled rejection logs once;
- a GC-stress run.

### 4.E Tests infrastructure, docs, commit for M8 part 2

**HTTP fixtures for cs-native tests.**
- Add a small server to `src/tests.rs`, modelled on
  `crates/cs-net/tests/server.rs` and `crates/cellsurf/tests/e2e.rs::serve`:
  `fn server(routes: fn(&ReqInfo) -> Resp) -> (port, Arc<Mutex<Vec<ReqInfo>>>)`.
  It records every request (method, path, headers) so tests can assert on
  `Origin`/`Cookie`/preflights.
- Start **two** servers to get two origins: `127.0.0.1:A` and
  `127.0.0.1:B`. Loopback counts as potentially trustworthy, so mixed
  content doesn't interfere.
- Add `H::open_url(url, opts)` next to `H::open`.

**e2e.** Extend `native_engine_runs_page_javascript`, or add a test: a
button whose click handler does
`fetch('/data.json').then(r => r.json()).then(d => { document.title = d.title; })`.
The `serve()` helper needs per-path content types for that.

**Gates before committing:**
- `cargo test --workspace --release`;
- `KELP_GC_STRESS=7 cargo test --release -p cs-native`;
- the test262 `--baseline` run (only if kelp changed);
- `cargo clippy --workspace --all-targets -- -D warnings` and
  `cargo fmt --all -- --check` (CI runs these too).

**Docs:**
- **README, "JavaScript in the native engine":**
  - add modules, import maps, fetch/XHR, CORS, storage (and where it
    lives: `~/.cellsurf/native-storage`), MutationObserver and matchMedia
    events;
  - rewrite the "Not yet" list to: Proxy, typed arrays/ArrayBuffer,
    WebSocket, Workers, `blob:` URLs, IndexedDB, Service Workers,
    streams;
  - add `--temp-profile`'s effect on storage.
- **ARCHITECTURE:**
  - a "Module scripts" paragraph under "JavaScript in the native engine"
    (the loader flow above);
  - a "Network policy" paragraph summarising `cors.rs` (the rules in its
    doc comment).
- **This file:** mark B–E done or delete them.
- Remove the `TODO(handoff)` markers you resolved.

**Commit:** "M8 (part 2): module scripts, fetch/XHR with CORS, storage,
MutationObserver". Body: a bullet list plus the test summary. Then push.

### 4.6 M9: native layout depth

These are independent; take them in this order. Pages that need them work
in the CEF engine meanwhile (`E` toggles engines).

**1. Inner scrolling** (`overflow: auto|scroll` elements). Highest value:
real sites put content in scroll containers.
- **Layout.**
  - Fragments for scroll containers already clip
    (`crates/cs-layout/src/fragment.rs`, "Clips descendants to the padding
    box").
  - Record each container's scrollable overflow size, which is the union of
    descendant fragment rects.
- **Page.** Add `scroll_offsets: HashMap<NodeId, (f32, f32)>`.
- **Paint** (`crates/cs-paint`): translate children of scrolled containers
  by the negative offset, and draw thin scrollbars.
- **Hit testing:** account for the offsets: `TabCore::hit` in `tab.rs`
  calls `cs_layout`'s `hit_test(x, y, scroll_y)` (`fragment.rs`), which
  needs per-container offsets.
- **Wheel and keys** scroll the innermost scrollable ancestor under the
  pointer that can still move in that direction, then the page.
- **JS:**
  - `scrollTop`/`scrollLeft` get/set, `scrollTo`/`scrollBy` on elements;
  - `scrollWidth`/`scrollHeight` (natives exist for page-level scroll; add
    per-element ones);
  - a `scroll` event on the element (not bubbling).
- **Tests:** a layout test for overflow size; a cs-native test that wheels
  inside a scroll box and checks `scrollTop` and the pixels.

**2. CSS grid.**
- **Parsing.** cs-css already parses `display: grid|inline-grid` and the
  gaps (`crates/cs-css/src/style.rs`). Add:
  - `grid-template-columns`/`rows` track lists: `px`/`%`/`fr`/`auto`/
    `min-content`/`max-content`/`minmax()`/`repeat(n | auto-fill |
    auto-fit, …)`, and named lines;
  - `grid-template-areas`, `grid-template`/`grid` shorthands (the common
    forms);
  - `grid-auto-rows`/`columns`, `grid-auto-flow` (row/column/dense);
  - `grid-row`/`grid-column`/`grid-area` (line numbers, negative lines,
    `span n`, area names);
  - `justify-items`/`align-items`/`justify-self`/`align-self`/
    `justify-content`/`align-content` (some may exist for flex).
- **Layout:** a new `crates/cs-layout/src/grid.rs`, modelled on `flex.rs`.
  Today `block.rs` (~line 135) treats grid like block; dispatch to grid
  there. Algorithm (simplified spec):
  1. explicit grid from the templates;
  2. place items: explicit placements first, then the auto-placement
     cursor;
  3. size tracks: fixed sizes; intrinsic tracks from item min/max-content
     contributions (`intrinsic.rs`); then distribute free space to `fr`
     tracks; `auto` tracks stretch;
  4. lay out each item in its area with the alignment rules;
  5. the grid container's height comes from the row tracks.
- **Tests:** in `crates/cs-layout/src/tests.rs`, with numeric fragment
  assertions like the flex tests.

**3. Transforms.**
- Parse `transform` (`translate[X|Y]`, `scale[X|Y]`, `rotate`, `skew[X|Y]`,
  `matrix`; 2D only) and `transform-origin` into a computed 2D affine
  matrix. `cascade.rs` currently lists `transform` as "parsed but no-op".
- **Paint:**
  - translation-only transforms just offset the subtree;
  - general matrices render the subtree into an offscreen `Frame` (a
    layer), then resample it with the inverse matrix and bilinear
    filtering (extend `cs-gfx`).
- A transformed element creates a stacking context.
- **Hit testing:** apply the inverse matrix.
- **`getBoundingClientRect`:** returns the transformed bounding box.
- Skip 3D transforms and `perspective`.

**4. SVG** (inline `<svg>` and `<img src=…svg>`; today both are empty
boxes, see `crates/cs-layout/src/boxes.rs` ~line 504).
- **A vector rasteriser in `cs-gfx`:**
  - paths (move/line/quadratic/cubic, flattened to line segments);
  - non-zero and even-odd anti-aliased fill;
  - strokes turned into polygons (miter/round/bevel joins, butt/round/
    square caps, dashes optional);
  - `cs-font`'s glyph coverage rasteriser (quadratic outlines) is a
    starting point.
- **An SVG renderer:**
  - `viewBox` + `preserveAspectRatio`, `g` with `transform`;
  - `rect` (rx/ry), `circle`, `ellipse`, `line`, `polyline`, `polygon`,
    `path` (the full `d` grammar incl. arcs → cubic Béziers);
  - `fill`/`stroke`/`stroke-width`/`opacity`/`fill-opacity`/
    `stroke-opacity`/`fill-rule`, `currentColor`, presentation attributes
    and the `style` attribute;
  - `use`/`defs`/`symbol`;
  - `linearGradient`/`radialGradient` (stretch);
  - `text` (stretch: `cs-font` glyphs).
- Inline SVG comes from the cs-dom tree (foreign elements). `<img>` SVG
  needs an XML parser: a small strict XML tokenizer is enough. Note that
  `page.rs` (~line 498) skips SVG subtrees when scanning resources.
- **Tests:** pixel tests on small SVGs, compared with PIL-generated
  references or hand-checked.

**5. WebP** (`cs-codec`).
- Today it returns `Unsupported("WebP")`, and image requests avoid WebP via
  `Accept`.
- Implement VP8L (lossless) first, which is smaller, then VP8 (lossy):
  boolean entropy decoder, intra prediction, DCT/WHT, loop filter, alpha
  (ALPH chunk).
- Then advertise `image/webp` in `image_request`'s `Accept` header
  (`page.rs`).
- Add fixtures (generated with PIL, which can write WebP) to
  `tests/fixtures/codec` via `tools/gen_fixtures.py`.

**Smaller items:**
- CFF/OpenType-CFF fonts (`cs-font` reads only TrueType `glyf`);
- animated GIF playback: `cs-codec/src/gif.rs` already decodes every
  frame with its delay and disposal (`decode_frames`), so only the page
  side is missing: keep the frames, advance them on a timer, mark paint
  dirty;
- `<canvas>` 2D context (stretch);
- `<iframe>` (an empty box today; a nested `Page` + VM would be needed);
- incremental restyle: today any DOM change triggers a full restyle, which
  is throttled. The M8 plan listed incremental restyle/relayout as a
  follow-up; profile on a big page first.

### 4.7 kelp conformance (pick by impact; each change gated by the baseline)

The top failure groups from `crates/kelp/test262/RESULTS.md` (runs, not
files):
- **~2,989:** "expected SyntaxError in the parse phase, but the test
  compiled". These are **missing early errors**:
  - duplicate `__proto__`;
  - `let` redeclarations across scopes;
  - invalid assignment targets;
  - `yield`/`await` in parameters;
  - octal escapes in templates and strict mode;
  - label rules;
  - `new.target` outside functions;
  - `super` misuse;
  - class body rules;
  - duplicate private names;
  - and more.
  
  Work through `test/language/**/early-errors` and the `*-negative`
  tests. Cheap, and it is the biggest win.
- **~1,104:** identifier escapes (`a`, `\u{61}`) in identifiers and
  keywords, in the lexer (`crates/kelp/src/lexer.rs`). Escaped keywords
  must be errors where a keyword is required.
- **~896:** private-name syntax gaps, e.g. `#x in obj` and private names in
  some class-element positions (`parser.rs`).
- **~920 + ~797:** missing abrupt-completion checks in builtins: "Expected
  a Test262Error/TypeError to be thrown but no exception was thrown". These
  are mostly `Symbol.species` and observable property access order in Array
  and Object methods.
- **~436 + ~174:** `ArrayBuffer`/`DataView` missing. Typed arrays (and
  ArrayBuffer, DataView) are a larger project, but unlock about 3,000 tests
  and `Response.arrayBuffer`.
- **~332:** direct `eval` semantics. Direct eval currently behaves as
  indirect eval (global scope). Implementing real direct eval means
  compiling against the caller's scope chain, which is hard with the
  resolver's static slots; it is a documented deviation.
- **~255:** `with` statements are rejected by design. Implementing them
  needs dynamic scope lookups.
- **TDZ:** kelp gives `undefined` for `let`/`const` read before
  initialisation. A sentinel `Value::Empty` check on loads of TDZ-able
  slots would fix many `language/` failures. It costs a branch per load,
  so only emit it when the resolver can't prove initialisation.
- **RegExp is at 57.8%:**
  - Unicode property escapes need fuller data;
  - the `v` flag (set notation);
  - case-folding tables;
  - named-group duplicates (skipped);
  - `lastIndex` edge cases.
- **Modules (remaining ~12%):**
  - the namespace object's `[[DefineOwnProperty]]`/`[[Delete]]`/
    `[[OwnPropertyKeys]]` details (`props.rs` handles get/set only);
  - TDZ for imports of uninitialised `let`/`class`;
  - early errors with escaped keywords;
  - `export default` naming corner cases.
- **Bigger features**, skipped by the runner via `UNSUPPORTED_FEATURES` in
  `crates/kelp/src/bin/test262.rs`: Proxy, BigInt, typed arrays,
  iterator helpers, explicit resource management, Temporal, Intl. Remove a
  feature from that list when you implement it.

After each round, regenerate and commit the results:

```bash
cargo run --release -p kelp --bin test262 -- --root ~/tc39/test262 \
  --baseline crates/kelp/test262/baseline.tsv \
  --summary crates/kelp/test262/RESULTS.md --write-baseline crates/kelp/test262/baseline.tsv
```

Then update the README kelp table.

### 4.8 M10: polish

- **README:** a final pass (usage, keys, terminals table, limitations), and
  a `crates/kelp/README.md` covering the engine design, the embedding API,
  modules and deviations.
- **Golden tests:**
  - a `tests/golden/` directory of fixture pages (layout features, text,
    images, forms, flex/grid/tables);
  - stored PNGs from `cellsurf --engine native --dump-png … --size 800x600 --scale 1`;
  - a test that re-renders and compares with a tolerance (mean
    per-channel diff ≤ ~1.5/255, like the M5 Chromium comparison).
  - Optionally a script that renders each page with both engines and
    prints a pixel-diff score, to track how close native is to Chromium.
- **Performance pass:** profile Wikipedia-sized pages (`--dump-layout`
  timing), the kelp hot paths (`fib`, string building, property access),
  and the tile encoder.
- **Packaging notes:** macOS CEF app bundles (stretch); native-only builds
  for macOS.

---

## 5. Command reference

```bash
# build
cargo build --release                         # cellsurf with both engines (needs CEF)
cargo build --release --no-default-features   # native engine only

# run
./target/release/cellsurf [--engine cef|native] [--protocol kitty|sixel|iterm2|blocks] [--no-js] [URL]
./target/release/cellsurf --dump-png out.png --size 1280x800 --scale 1 --engine native URL
./target/release/cellsurf --dump-layout out.txt URL
./target/release/cellsurf --demo

# kelp
cargo run --release -p kelp -- file.js | -e 'code' | main.mjs | --module file.js | --dump-bytecode file.js
KELP_GC_STRESS=1 cargo run -p kelp -- file.js

# tests
cargo test --workspace --release
cargo test --release -p cs-native                     # headless JS/DOM tests
KELP_GC_STRESS=7 cargo test --release -p cs-native     # same, collecting every 7 allocations
cargo test --release -p cellsurf --test e2e           # pty end-to-end (add CELLSURF_E2E_CEF=1 for Chromium)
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
  - Chromium needs `--no-sandbox` as root;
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
  2.8 MB of JS parsed and compiled in 0.36 s. A 5,000-div page lays out in
  ~50 ms after the empty-block memo.
- **Wikipedia** renders natively and runs its JS (jQuery, ResourceLoader)
  without console errors. It needs grid and SVG to look right.
- **In the test262 runner,** `$262.gc` only *requests* a collection at the
  next safepoint (it sets `heap.since_gc = heap.threshold`). Collecting
  synchronously inside a native could free values held in Rust locals.
- **Module evaluation driver bug** (fixed in `ff522ca`): calling module
  bodies as `fs[i]()` made top-level `this` the array. Always call through
  a local, `const f = fs[i]; f()`, when `this` must be `undefined`.
