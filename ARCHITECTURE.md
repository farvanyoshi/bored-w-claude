# cellsurf architecture

> Each crate's own `README.md` has a file map (start at
> [`crates/README.md`](crates/README.md)). The plan for the remaining work
> and the development setup are in [`HANDOFF.md`](HANDOFF.md).

cellsurf is a web browser that runs **inside a terminal**. Web pages are drawn
as real pixels using the terminal's image protocols (the **Kitty graphics
protocol**, **Sixel** or the **iTerm2 inline image** protocol, with a Unicode
half-block fallback), and the
**mouse works directly**: hover, click, middle-click, wheel, mouse
back/forward buttons.

It has **two interchangeable page engines** behind one Rust trait:

| Engine | What renders the page | JavaScript |
|---|---|---|
| `cef` | Chromium, embedded through CEF (Chromium Embedded Framework) in off-screen rendering mode | V8 (full modern JS) |
| `native` | Our own engine written from scratch: HTML parser, DOM, CSS, layout, paint, fonts, image codecs, HTTP | **kelp**, our own JS engine |

Everything between the engine's pixel buffer and your terminal (tiling,
change detection, the Kitty and Sixel encoders, the iTerm2/PNG/DEFLATE
encoder, mouse and keyboard decoding, the browser UI) is written from scratch
and shared by both engines.

## How a page reaches the screen

```
 terminal keyboard/mouse bytes
        │
        ▼
 [cs-term] input parser (UTF-8, CSI/SS3 keys, SGR mouse 1006/1016, paste, focus)
        │
        ▼
 [cellsurf] shell: modes (NORMAL/INSERT/HINT/…), tabs, URL bar, status line, dialogs, console
        │   speaks only the [cs-api] Engine/Tab trait
        ├──────────────────────────────────────┬─────────────────────────────────────────┐
        ▼                                      ▼                                         │
 [cs-cef]  CEF 156 via `cef` crate        [cs-native]  our engine                        │
   Chromium: network, HTML, CSS,             cs-net → cs-html → cs-dom ⇄ kelp (JS)       │
   Blink layout, V8 JS, Skia paint           cs-css → cs-layout → cs-paint               │
   OnPaint(BGRA, dirty rects)                (cs-font, cs-gfx, cs-codec)                 │
        └──────────────► RGBA viewport frame + damage rects ◄────────────────────────────┘
                                   │  + shell overlays (hint labels, menus)
                                   ▼
 [cs-term] tile diff (cell-aligned, hashed) → encoders in parallel:
             Kitty APC G (24-bit RGB, [cs-codec] zlib; one image id per tile;
                          Unicode placeholders inside tmux)
             Sixel (fixed 256-color palette, ordered dither, RLE)
             iTerm2 OSC 1337 (PNG via [cs-codec] deflate)
             Unicode ▀ half-blocks (24-bit color fallback)
        → one buffered write per frame, wrapped in synchronized output → the terminal
```

In words:

1. **Input.** The terminal sends bytes for every key press and mouse event.
   `cs-term` decodes them (e.g. `ESC [ < 0 ; 120 ; 33 M` is "left button
   pressed at column 120, row 33", or at pixel 120,33 in SGR-Pixels mode).
2. **Shell.** `cellsurf` decides what an event means: a vim-style key
   command, a click on the URL bar, or input for the web page.
3. **Engine.** Page input is forwarded to the active tab's engine, which
   updates the page and repaints the parts that changed into an RGBA frame.
4. **Output.** `cs-term` splits the frame into tiles aligned to terminal
   cells, re-encodes only tiles whose pixels changed, and writes them to the
   terminal in one burst, at most 30 times per second. The protocol is
   picked at startup: Kitty if the terminal answers Kitty's graphics query,
   else iTerm2, Sixel or half-blocks.

## Crates

### Shared front-end

| Crate | Role |
|---|---|
| `cs-api` | The `Engine`/`Tab` traits and shared types (`Frame`, `Viewport`, `MouseInput`, `KeyInput`, `TabEvent`, …). |
| `cs-codec` | base64, CRC-32, Adler-32, DEFLATE encoder + decoder, zlib, gzip, PNG encoder + decoder, JPEG, GIF, BMP and WebP (VP8, VP8L, alpha, animation) decoders. |
| `cs-term` | Raw terminal mode, capability probing, input/mouse parsing, Kitty / Sixel / iTerm2 / half-block encoders, tmux passthrough, tile diffing, frame pacing; `VirtualScreen`, a model terminal for tests. |
| `cellsurf` | The executable: browser shell, CLI, config, bookmarks, history, headless dump modes. |

### CEF engine

| Crate | Role |
|---|---|
| `cs-cef` | Implements `Engine`/`Tab` on CEF off-screen rendering via the [`cef`](https://crates.io/crates/cef) crate. |

### Native engine (from scratch)

| Crate | Role |
|---|---|
| `kelp` | JavaScript engine: lexer, parser, compiler to bytecode, VM, garbage collector, built-ins, regex engine, ES modules. Its `test262` binary runs the official conformance suite in crash-isolated worker processes and publishes per-directory pass rates (`crates/kelp/test262/RESULTS.md`) and a regression baseline (`baseline.tsv`). |
| `cs-net` | URL parsing, HTTP/1.1 client, cookies, gzip, proxies; TLS via `rustls`. |
| `cs-html` | HTML tokenizer + tree builder; a small XML parser for SVG files. |
| `cs-dom` | Arena-allocated DOM tree. |
| `cs-css` | CSS Syntax 3 parser (with nesting), selectors, `@media`/`@supports`, cascade, `var()`/`calc()`, computed values, UA stylesheet. |
| `cs-layout` | Box tree; block, inline, flex, table, float and positioned layout; hit testing; inline `<svg>` turned into scenes of polygons with paints and clip paths (`svg/`). |
| `cs-paint` | Paints fragment trees in CSS painting order (stacking contexts, floats, positioned layers) with `cs-gfx`; SVG files used as images (`SvgImage`: parsed with `cs-html`'s XML parser, rendered at the size they are drawn at). |
| `cs-font` | TrueType parser and anti-aliased glyph rasterizer. |
| `cs-gfx` | 2D drawing primitives (blending, clipping, scaling, anti-aliased polygon fill with shaders and clip masks). |
| `cs-remote` | Linux: `Engine`/`Tab` over messages to a second cellsurf, in which `cs-native` runs with no rights of its own; see below. |
| `cs-native` | The `Engine`/`Tab` implementation: page loading (render-blocking stylesheets, images decoded on worker threads (SVG images parsed and styled on the main thread), incremental parsing around scripts), history, input as DOM events, forms, find, hints, and the Web APIs exposed to kelp (`js/`: a VM per document, the DOM self-hosted in `dom.js`). |

## The page process (Linux)

With the native engine, cellsurf starts itself a second time
(`cellsurf --page-process`). That process locks itself up and then runs
`cs-native`; the first one keeps the terminal, the shell and the rights.

- **Messages** go over a socket: input and commands one way, events, the text
  of the page and pictures the other. A picture is sent only once the shell
  has taken the last one, so a slow terminal doesn't fill memory.
- **Requests** go over a second socket, each with a socket of its own for the
  answer: a connection, a file, a download, sound, whether an address is on a
  block list. The first process does DNS, connects, and passes the file
  descriptor back. TLS, HTTP and cookies stay in the page process.
- **If it dies,** every native tab says so, and loading a page starts a new
  one.

macOS runs the engine in the first process, over the same traits.
[`crates/cs-remote/README.md`](crates/cs-remote/README.md) has the details.

## ES modules in kelp

kelp compiles a module body as a function (an async one when it uses
top-level `await`) whose top-level bindings all live in one heap
environment, the same kind of `Env` closures use for captured variables.
An export is therefore just a slot `(module, index)` in that environment.

- **Parse** (`parser.rs`, `parse_module`): always strict. It collects the
  module's import entries, export entries and requested specifiers, and
  reports the module's early errors (duplicate exports, exporting an
  undeclared name, import attributes other than `type: "json"`).
- **Load** (`module.rs`): the host supplies a loader,
  `(specifier, referrer) → (url, source)`, and kelp keeps a module map keyed
  by URL, so each module is compiled once. A JSON module becomes a
  synthetic record with a single `default` slot.
- **Link:** every import is resolved to a slot of the exporting module, or
  to a namespace object, following re-exports and `export *`. A name
  exported by two different stars is ambiguous and dropped, and `default`
  never travels through a star. A missing or ambiguous name is a
  `SyntaxError`, as the spec wants. Resolution is iterative or
  stack-guarded, so cyclic graphs terminate.
- **Live bindings:** an imported name compiles to `GetImport(i)`, which
  reads the current value of the exporter's slot at every access, so
  `count++` in one module is visible in another. Assigning to an import is
  a `TypeError`. A namespace object (`import * as ns`) is a special object
  kind with a null prototype, sorted keys and `@@toStringTag "Module"`;
  its property reads go to the same slots, and writes fail.
- **Evaluate:** a post-order walk of the graph (cycles allowed: a module
  already evaluating is skipped) produces the list of module bodies. A
  small self-hosted async driver runs them in order and awaits the ones
  that return a promise, so top-level `await` reuses the existing async
  machinery. The result is a promise. Errors are cached on the failing
  record, so importing a broken module again rejects with the same error.
- **`import()` and `import.meta`:** `import()` works in scripts and
  modules. It loads, links and evaluates through the same path and settles
  its promise with the namespace. An embedder that fetches asynchronously
  (the browser) takes the request through a host hook and calls
  `finish_dynamic_import` later. `import.meta` is a null-prototype object
  with `url`, which the host can extend (`resolve` in the browser).

## JavaScript in the native engine

Each document gets its own kelp VM (`crates/cs-native/src/js`).

**Lending.** kelp's native functions only receive `&mut Vm`. So for every
entry into JavaScript (a script, an event, a timer callback) the tab moves
its `Page` (document, styles, layout) into the VM's host data, then takes it
back when the call returns. Natives therefore read and change the document
directly. Things beyond the page, such as navigation, focus, dialogs, new
tabs and script fetches, are queued as actions that the tab applies
afterwards.

**Wrappers.** Each DOM node gets exactly one JavaScript object, a kelp host
object holding the node id. Its prototype comes from the class `dom.js`
registered for that node type or tag (`HTMLInputElement`, `Text`, …).
Wrappers stay rooted for the page's lifetime, so expando properties and
listeners survive.

**The DOM in JavaScript.** The DOM itself is written in JavaScript
(`dom.js`), like kelp's own `prelude.js`. It receives about 110 primitives
(`parent`, `attr`, `insert`, `query`, `rects`, …) as an argument, so pages
can't reach them. Listeners live in JavaScript too, which makes GC rooting
free, and event dispatch is the DOM spec's capture → target → bubble walk.

**Input.** The tab turns terminal input into events (`mousedown`, `click`,
`keydown`, `input`, …). It runs the default action (follow a link, submit a
form, edit text) only when no listener prevented it. Clicks go through the
same `dom.js` path as `el.click()`, so activation works the same either way:
checkbox toggling, label forwarding, implicit submission.

**Scripts and parsing.** The HTML parser pauses at every `</script>`.
Parser-blocking scripts are fetched while the parser waits; `defer` scripts
run after parsing, `async` ones whenever they load. `document.write`
inserts into the parser at the current position. `DOMContentLoaded` and
`load` fire once their conditions hold.

**Module scripts.** kelp compiles, links and evaluates modules; the engine
only decides what to fetch.
- Each module script, and each `import()`, is a *graph* that waits until
  every file reachable from its root has been compiled.
- The VM lists the files a graph still misses. The tab fetches them through
  the page, so they count toward `load`, and hands the responses back.
- Specifiers resolve through the document's import map.
- A finished module script waits for its turn: after parsing and in
  document order, or as soon as it's ready when `async` or
  script-inserted. A finished `import()` is evaluated at once.

**Network policy.** Requests that pages make themselves go through one set
of rules (`cs-native/src/cors.rs`), modelled on the Fetch standard:
- an https page can't load plain http, except from loopback hosts;
- a `file:` page can read only its own directory tree;
- a cross-origin response is readable only with a matching
  `Access-Control-Allow-Origin`, checked on the final URL after redirects;
- cookies go only to the page's own origin unless the script asks for
  credentials.

Module scripts add a required JavaScript MIME type on top.

A script's own request (`fetch`) runs as a small state machine
(`cs-native/src/fetch.rs`) that does no I/O itself: it answers "send this
next" or "done". That makes the rules testable without a network.
- **Preflight:** a cross-origin request with an unusual method or header
  first asks the server with `OPTIONS`.
- **Redirects** are followed hop by hop by the state machine, never inside
  the HTTP client, so each URL on the way gets the same checks, and a
  custom header can't ride a redirect to a site that didn't agree to it.
- **Request headers:** scripts can't set the ones the browser owns
  (`Cookie`, `Host`, `Origin`, `User-Agent`, …).
- **Response headers:** from another origin a script sees only the
  safelisted ones plus those the server exposes; never `Set-Cookie`.
- **Failures:** the reason goes to the console. The script only learns
  that it failed.

The API objects are JavaScript (`js/net.js`): `fetch`, `XMLHttpRequest`,
`FormData`, `Blob` and the rest. Bodies cross into Rust as strings with one
character per byte, because kelp has no typed arrays yet.

A synchronous `XMLHttpRequest` runs the same state machine, but blocks: each
HTTP exchange happens on a helper thread, the page waits at most 10 s, and
the wait isn't charged to the script's 3 s task budget.

**Storage.** `localStorage` lives in the engine (`cs-native/src/storage.rs`):
one ordered area per origin behind a mutex, shared by every tab and saved
to a file per origin (at most every 500 ms, atomically, and when the engine
shuts down). Each change is also kept in a short log; a tab showing the
same origin picks up the entries other tabs wrote and fires `storage`
events. `sessionStorage` is the same structure owned by one tab. Documents
without an origin (`data:`) get a `SecurityError`.

**MutationObserver.** While a script observes something, the six mutating
primitives record what they do. A record is kept only if it happens in a
watched subtree, and it carries the watched nodes it concerned *at that
moment* (its target and the target's ancestors), so later moves don't
change who hears about it. After each task's microtasks, `dom.js` sorts the
records into the observers' queues and calls them; that repeats while
callbacks cause more records.

**End of a task.** In order: microtasks, MutationObserver callbacks, then
promises that were rejected and still have no handler: `unhandledrejection` fires, and unless a listener prevents it the
error is logged. A module script that fails is logged as a plain uncaught
error.

**Named properties.** `dataset`, `localStorage`/`sessionStorage` and the
WindowProperties object (between `Window.prototype` and
`EventTarget.prototype`, so `window.someId` finds an element) are kelp
Proxies whose traps call natives, so they are live in both directions with
no end-of-task sync. The window's names are cached per document version
(`natives::WindowNames`), so a global that misses doesn't walk the tree.

**Containment.** A hostile or broken page must not take the browser down:
- **Deadline:** each task is stopped after 3 s. kelp checks the deadline
  every 1,024 backward jumps, calls and steps inside natives.
- **Stack guard:** the parser, compiler, RegExp engine and recursive
  builtins check the remaining native stack (`kelp::stack`, which compares
  the address of a local with one recorded at the outermost entry). Deep
  nesting becomes a JavaScript error, not an abort.
- **Panics:** every entry into JavaScript runs under `catch_unwind`, and
  so does every other entry point of the engine (`TabCore::contained`:
  parsing, style, layout, paint, input) and every fetch and image-decoding
  job. A kelp panic turns JavaScript off for that page; any other panic
  replaces the page with an error page. cs-term's panic hook leaves the
  terminal alone for such contained panics.
- **Tree depth:** the HTML parser flattens nesting past 512 elements, as
  Chromium does. The cascade gives no style to anything deeper that a
  script builds, so the recursive layout and paint stay bounded. Cloning
  and serializing are iterative.
- **Sizes:** strings, CSS nesting, images, glyphs, HTTP responses, cookies
  and terminal input have limits (the README's "Hostile pages" paragraph
  lists them).
- **Not yet:** memory. Nothing limits a document's size, the DOM or the
  script heap, and a failed allocation aborts the process, which no
  `catch_unwind` can contain (F9 in `VERIFICATION.md`).

## Third-party code

Only these crates are used:

* `libc` — raw operating-system bindings (terminal modes, `poll`, signals).
* `cef` — Rust bindings to CEF; CEF engine only, optional cargo feature
  `cef`. cs-cef downloads and loads the Chromium binaries itself.
* `rustls` — TLS for the native engine's HTTPS (writing cryptography by hand
  would be unsafe).

Everything else — compression, PNG, Sixel, the HTML/CSS engine, the JS
engine, fonts — is implemented in this repository.

## Terminal protocols in one paragraph each

**Kitty graphics** (kitty, Ghostty, WezTerm, Konsole, …): an image is sent as
`ESC _ G <keys> ; <base64> ESC \`, split into chunks of at most 4096 bytes
(`m=1` on all but the last). cellsurf sends each tile as raw RGB (`f=24`),
zlib-compressed (`o=z`), placed at the cursor (`a=T`) and scaled to the tile's
cells (`c`, `r`) without moving the cursor (`C=1`). Every tile slot has its
own image id; re-sending an id replaces that image, so the terminal holds at
most one image per tile. Kitty draws images on a layer separate from text,
so tiles use a z-index below INT32_MIN/2, which puts them under any cell with
a non-default background. cellsurf's menus, dialogs and hint labels all have
backgrounds, so they cover the page as with Sixel. When one closes, the
renderer only erases those cells (`CSI n X`) instead of re-sending the
pixels, because the image is still there underneath. (WezTerm stores images
in the text cells, so there the tile is sent again.) Ids stay below 2^31,
the most Konsole reads. Inside tmux, images are
created as *virtual placements* (`U=1`) through tmux's passthrough. The
tiles are then written as text: U+10EEEE cells whose foreground colour holds
the image id and whose combining diacritics hold the row, column and id high
byte (in every cell, so that a menu over some of them leaves the rest
intact). tmux stores and redraws that text like any other, and the outer
terminal shows the image. Support is detected with Kitty's `a=q` query, or
inside tmux by asking tmux about the attached client. Images are deleted
when a renderer is replaced and when cellsurf exits (`a=d,d=Z` at our
z-index, or `d=I` per id for virtual placements).

**Sixel** (DEC, 1980s; supported by xterm, foot, WezTerm, mlterm, contour,
Windows Terminal, …): an image is sent as `ESC P q … ESC \`. Pixels are
grouped in horizontal bands six pixels tall; each character `?`..`~` encodes
a vertical column of six on/off pixels for the currently selected color.
`#n` selects palette color *n*, `!k` repeats the next character *k* times,
`$` returns to the start of the band (to paint the next color), `-` moves to
the next band. cellsurf uses a fixed 256-color palette plus ordered
dithering so colors are identical across tiles and frames. Tiles are whole
bands tall, because Konsole rounds the height up and scrolls. Inside tmux,
Sixel and iTerm2 images go through the passthrough with an absolute cursor
position, the pane's offset included, because tmux doesn't move the outer
cursor for it.

**iTerm2 inline images** (iTerm2, WezTerm, mintty, Konsole, VS Code …):
`ESC ] 1337 ; File=inline=1;width=…;height=… : <base64 PNG> BEL`. The image
is a normal PNG file, so cellsurf encodes each changed tile with its own
PNG + DEFLATE encoder.

**Half-blocks** (any truecolor terminal): each character cell shows two
vertical pixels using `▀` with the foreground color as the top pixel and the
background color as the bottom pixel.

**Mouse**: `CSI ? 1003 h` (report all motion) + `CSI ? 1006 h` (SGR
encoding: `CSI < b ; x ; y M/m`) and, where supported, `CSI ? 1016 h`
(SGR-Pixels: x and y in pixels instead of cells).
