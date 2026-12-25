# crates/

The Cargo workspace. Each crate has its own `README.md` with a file map,
its status and how to test it.

**The big picture:** see [`../ARCHITECTURE.md`](../ARCHITECTURE.md).
**Continuing the work** (environment setup, rules, plan): see
[`../HANDOFF.md`](../HANDOFF.md).

```
terminal ⇄ cs-term ⇄ cellsurf (shell) ⇄ cs-api traits ⇄ cs-cef     (Chromium)
                                                      ⇄ cs-remote ⇄ cs-native  (from scratch:
                                                           cs-net → cs-html → cs-dom ⇄ kelp
                                                           cs-css → cs-layout → cs-paint
                                                           cs-font, cs-gfx, cs-codec, cs-media, cs-video,
                                                           cs-audio, cs-player)
```

## Shared

| Crate | What it is |
|---|---|
| [`cellsurf`](cellsurf/) | the binary: browser shell (tabs, URL bar, modes, overlays), CLI, config, headless dumps, `--demo`, pty e2e tests |
| [`cs-api`](cs-api/) | the `Engine`/`Tab` traits and shared types (frames, input, events) |
| [`cs-block`](cs-block/) | ad and tracker blocking: filter lists, the per-site switch; both engines ask it |
| [`cs-term`](cs-term/) | terminal I/O: raw mode, capability probing, input/mouse parsing, Kitty/Sixel/iTerm2/half-block encoders, tile diffing |
| [`cs-codec`](cs-codec/) | base64, checksums, DEFLATE, zlib/gzip, PNG, JPEG, GIF, BMP, WebP |
| [`cs-media`](cs-media/) | WebM, MP4, Ogg, FLAC, MP3 and WAV files; PCM, FLAC, MP3, Vorbis and Opus decoders |
| [`cs-video`](cs-video/) | VP8, VP9 and AV1 decoders, and a VP8 encoder |
| [`cs-audio`](cs-audio/) | sound output: a mixer over ALSA or AudioToolbox, resampling, speed without a change of pitch |
| [`cs-player`](cs-player/) | plays one media file: downloading, decoding ahead, sound and picture in time |
| [`cs-bench`](cs-bench/) | benchmarks: deterministic work counters (gated in `cargo test`) next to wall-time statistics; `bench/baseline.json` |
| [`cs-fuzz`](cs-fuzz/) | the deterministic fuzzer: 35 targets (kelp, HTML, CSS, layout, SVG, whole pages, codecs, media, fonts, URL, cookies, HTTP, terminal input), worker isolation, a minimiser and a regression corpus replayed by `cargo test` |
| [`cs-xdiff`](cs-xdiff/) | headless dumps (pixels, console, element boxes) for both engines, and the differential suite comparing the native engine with Chromium's recorded references |

## Engines

| Crate | What it is |
|---|---|
| [`cs-cef`](cs-cef/) | the Chromium engine (CEF 156, off-screen rendering); cargo feature `cef` |
| [`cs-remote`](cs-remote/) | runs the native engine in a locked-up process of its own (Linux) |
| [`cs-native`](cs-native/) | our own engine: page loading, scripts, input → DOM events, the Web APIs for kelp |

## Native engine stack

| Crate | What it is |
|---|---|
| [`kelp`](kelp/) | the JavaScript engine (parser, bytecode compiler, VM, GC, builtins, RegExp, ES modules) and its test262 runner |
| [`cs-net`](cs-net/) | URLs, HTTP/1.1 and HTTP/2, HTTP cache, TLS (rustls), cookies, proxies, charsets, fetch worker pool |
| [`cs-html`](cs-html/) | HTML tokenizer, tree builder (resumable at `</script>`), serializer; an XML parser for SVG files |
| [`cs-dom`](cs-dom/) | the arena DOM |
| [`cs-mem`](cs-mem/) | heap accounting (the binary's counting allocator) and the per-page memory budget |
| [`cs-css`](cs-css/) | CSS tokenizer, parser, selectors, values, media queries, cascade |
| [`cs-layout`](cs-layout/) | block, inline, float, positioning, flex, table layout → fragments |
| [`cs-paint`](cs-paint/) | paints fragments in stacking order; SVG images |
| [`cs-font`](cs-font/) | TrueType, CFF and WOFF parsing, variable fonts, glyph rasterizing, font discovery and `@font-face` matching |
| [`cs-gfx`](cs-gfx/) | 2D drawing on RGBA frames |

**Dependency rule:** only `libc`, `rustls` and `cef` come from outside.
Everything else is in these crates.

**Formatting and lints:** the whole workspace is rustfmt-formatted and
clippy-clean; CI enforces both. The lint policy is `[workspace.lints.clippy]`
in the root `Cargo.toml`.
