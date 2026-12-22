# cs-font: fonts from scratch

| File | Contents |
|---|---|
| `src/ttf.rs` | TrueType/OpenType parsing: `cmap` 4/12, `glyf` simple and composite, `hmtx`, `kern`, `name`, `OS/2`, `.ttc` collections; `Font::instance` for variable fonts |
| `src/cff.rs` | `CFF ` and `CFF2` outlines: the Type 2 charstring interpreter, cubics turned into quadratics |
| `src/variation.rs` | `fvar`, `avar`, `gvar`, `HVAR` and item variation stores |
| `src/woff.rs` | WOFF and WOFF2 (with its `glyf`/`loca`/`hmtx` transforms) unpacked to a plain font file |
| `src/web.rs` | `@font-face` fonts on top of the system's: face matching, `unicode-range`, metric overrides, and the list of fonts that text needed but lacked |
| `src/raster.rs` | anti-aliased coverage rasterizer for quadratic outlines |
| `src/db.rs` | `FontDb`: our own system font discovery (no fontconfig; scans the usual font directories, plus `CELLSURF_FONT_DIRS`, a `:`-separated list), CSS family matching, per-character fallback, glyph caches; `FontDb::on_grid` stands in for real fonts in text mode (every character is one or two terminal cells) |
| `src/lib.rs` | `FontSpec`, `shape()` (text → `ShapedRun` of positioned glyphs), line metrics |

**Limits:** a glyph whose bitmap would exceed `MAX_GLYPH_PIXELS` (2048 × 2048
pixels) is not drawn, whatever `font-size` asks for, and the glyph cache
starts over past 20,000 glyphs or `GLYPH_CACHE_BYTES` (64 MiB).

A glyph may have at most 100,000 points, a font file 64 MiB unpacked, and a
database 512 instances of variable fonts.

**Variable fonts** get `wght` from the text's weight, `opsz` from its size,
`ital`/`slnt` from its style, and any axis from the `@font-face` rule's
`font-variation-settings`.

**Missing:**
- `GSUB`/`GPOS`: ligatures (icon fonts that use them), `GPOS` kerning and
  complex shaping;
- the `font-variation-settings` and `font-stretch` properties of elements;
- `MVAR` (line metrics that vary), `avar` version 2, colour glyphs;
- hinting;
- bidi.

Results depend on the installed fonts. The original environment's font set
is listed in HANDOFF.md §1.2.

`cargo test -p cs-font`. `tests/fonts.rs` checks the fonts in
`/tests/golden/fonts` against fontTools' numbers (`tools/gen_fonts.py`
regenerates both) and damages them with a fixed seed (`CORRUPT_ROUNDS=n` for
a longer campaign).
