# cellsurf architecture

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
| `cs-codec` | base64, CRC-32, Adler-32, DEFLATE encoder + decoder, zlib, gzip, PNG encoder + decoder (later JPEG, GIF, BMP). |
| `cs-term` | Raw terminal mode, capability probing, input/mouse parsing, Kitty / Sixel / iTerm2 / half-block encoders, tmux passthrough, tile diffing, frame pacing; `VirtualScreen`, a model terminal for tests. |
| `cellsurf` | The executable: browser shell, CLI, config, bookmarks, history, headless dump modes. |

### CEF engine

| Crate | Role |
|---|---|
| `cs-cef` | Implements `Engine`/`Tab` on CEF off-screen rendering via the [`cef`](https://crates.io/crates/cef) crate. |

### Native engine (from scratch)

| Crate | Role |
|---|---|
| `kelp` | JavaScript engine: lexer, parser, compiler to bytecode, VM, garbage collector, built-ins, regex engine. Its `test262` binary runs the official conformance suite in crash-isolated worker processes and publishes per-directory pass rates (`crates/kelp/test262/RESULTS.md`) and a regression baseline (`baseline.tsv`). |
| `cs-net` | URL parsing, HTTP/1.1 client, cookies, gzip, proxies; TLS via `rustls`. |
| `cs-html` | HTML tokenizer + tree builder. |
| `cs-dom` | Arena-allocated DOM tree. |
| `cs-css` | CSS Syntax 3 parser (with nesting), selectors, `@media`/`@supports`, cascade, `var()`/`calc()`, computed values, UA stylesheet. |
| `cs-layout` | Box tree; block, inline, flex, table, float and positioned layout; hit testing. |
| `cs-paint` | Paints fragment trees in CSS painting order (stacking contexts, floats, positioned layers) with `cs-gfx`. |
| `cs-font` | TrueType parser and anti-aliased glyph rasterizer. |
| `cs-gfx` | 2D drawing primitives (blending, clipping, scaling). |
| `cs-native` | The `Engine`/`Tab` implementation: page loading (render-blocking stylesheets, images decoded on worker threads), history, input, forms, find, hints; later the Web APIs exposed to kelp. |

## Third-party code

Only these crates are used:

* `libc` — raw operating-system bindings (terminal modes, `poll`, signals).
* `cef` — Rust bindings to CEF; its build script downloads the Chromium
  binaries (CEF engine only, optional cargo feature `cef`).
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
pixels, because the image is still there underneath. Inside tmux, images are
created as *virtual placements* (`U=1`) through tmux's passthrough. The
tiles are then written as text: U+10EEEE cells whose foreground colour holds
the image id and whose combining diacritics hold the row, column and id high
byte. tmux stores and redraws that text like any other, and the outer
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
dithering so colors are identical across tiles and frames.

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
