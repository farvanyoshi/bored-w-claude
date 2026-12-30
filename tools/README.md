# tools/

| Script | What it does |
|---|---|
| `fetch-cef.sh` | downloads Chromium into `.cache/chromium`, where `cargo run` and `cargo test` look for it (the same as `cargo run --release -- --install-chromium`) |
| `clean-check.sh` | checks a cellsurf program on a machine without Chromium: a page in the native engine, then the download and the page in Chromium. The "Clean install" workflow runs it on Linux and macOS |
| `gen_unicode.py` | regenerates `crates/kelp/src/unicode_data.rs` (the property tables behind `\p{…}` in regular expressions) from the Unicode Character Database files, which it expects in a directory you download first; the commands are in its header |
| `gen_normalize.py` | regenerates `crates/kelp/src/normalize_data.rs` (the decomposition, combining-class and composition tables behind `String.prototype.normalize`) from UnicodeData.txt and DerivedNormalizationProps.txt; the commands are in its header |
| `gen_fixtures.py` | regenerates `tests/fixtures/codec/` (PNG/BMP/… plus raw RGBA references) with PIL, and WebP files with libwebp's tools (`cwebp`, `img2webp`, `webpmux`, `dwebp` for the references; `apt-get install webp`), for cs-codec's fixture tests |
| `gen_media.sh` | regenerates the clips in `tests/fixtures/media/` with ffmpeg, for cs-media and cs-fuzz |
| `gen_fonts.py` | regenerates `tests/golden/fonts/` (small web font subsets and fontTools' numbers for their glyphs) with fontTools; which source fonts it needs is in its header |
| `gen_shaping.py` | regenerates the ligature, kerning and script fonts of `tests/golden/fonts/` and `shaping.tsv` (how HarfBuzz shapes sample texts); can also shape any list of texts |
| `gen_color_fonts.py` | regenerates the colour fonts of `tests/golden/fonts/` from Noto Color Emoji and from scratch |
| `gen_text.py` | regenerates `crates/cs-font/src/ucd.rs` (character properties for shaping and line breaking) and `crates/cs-term/src/width_table.rs` (terminal cells per character) from the Unicode data files; the download commands are in its header |
| `xdrive.py` | drives an X server through XTest (move, click, wheel, keys, typing, screenshots) to check cellsurf in a real terminal under Xvfb. Needs python-xlib and ImageMagick; setup in HANDOFF.md §1.7 |
| `hostile-memory.sh` | renders five pages that try to use up memory (F9 in VERIFICATION.md) headlessly under a 4 GiB address-space limit; each must exit 0 with an image. Run by CI after the tests; takes the binary path as its argument (default `target/release/cellsurf`) |
| `gate.sh` | runs what CI runs (fmt, clippy `-D warnings`, workspace tests, docs, GC stress, test262 `--baseline`) and, with `--push BRANCH`, pushes only if all pass. `TEST262` names the test262 checkout (default `~/tc39/test262`) |
| `package.sh` | packs a built cellsurf as a release archive (`package.sh TARGET OUTDIR`), for `.github/workflows/release.yml` |
| `test-install.sh` | tests `install.sh` against the archive in a directory, without the network: install, upgrade, private-repository fallback, the Chromium choice, tampered and missing checksums |
| `on-tty.py` | runs a command with a terminal (or none) and types one line, for `test-install.sh` |
| `sites.py` | loads the 25 popular sites of `sites.tsv` headlessly in either engine and reports which are usable, with screenshots and page text in `target/sites/`. Live network, so it is not part of the gate or CI |
| `replay.py` | saves real pages and times loading the copies, so that two builds can be compared without ads, the network or changed content in the way: `record PAGES --bin CELLSURF NAME=URL…`, then `time PAGES --bin OLD --bin NEW`. Needs `openssl`; keep `PAGES` out of the repository |
| `js-bench/` | harness and timing/RSS helpers (`measure_rss.c`, `run_kelp_skipped.py`, `run_t262_d8_fast.py`, `gen_qjs_shards.py`) for reproducing `docs/quickjs-comparison.md` |
