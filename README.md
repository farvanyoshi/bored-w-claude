# cellsurf

A **mouse-aware terminal web browser** that draws pages as pixels using
**Sixel** or **iTerm2 inline images** (with a half-block fallback), with two
page engines:

* **cef** — Chromium via CEF, for the full modern web (V8 JavaScript).
* **native** — a from-scratch engine (HTML, CSS, layout, fonts, codecs, HTTP)
  with **kelp**, a from-scratch JavaScript engine.

Inspired by [brow6el](https://codeberg.org/janantos/brow6el). See
[ARCHITECTURE.md](ARCHITECTURE.md) for the full software stack.

> Status: under active development. Milestones land in order: codecs →
> terminal layer → CEF engine + browser shell → native engine → kelp.

## Building

Requirements: Rust (stable), a C/C++ toolchain, `cmake` and `ninja` (for the
CEF wrapper), and on Linux the usual Chromium runtime libraries (NSS, GTK/ATK,
libgbm, libxkbcommon, ALSA, CUPS…).

```bash
# Optional: fetch CEF with curl (works behind TLS-intercepting proxies)
./tools/fetch-cef.sh
cargo build --release
```

`CEF_PATH` defaults to `.cache/cef` inside the repository (see
`.cargo/config.toml`). Without running the script, the build downloads CEF
by itself on first build (~330 MB).

## Tests

```bash
cargo test --workspace
python3 tools/gen_fixtures.py   # regenerates codec fixtures (stdlib only)
```
