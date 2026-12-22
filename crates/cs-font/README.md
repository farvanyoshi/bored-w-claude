# cs-font: fonts from scratch

| File | Contents |
|---|---|
| `src/ttf.rs` | TrueType parsing: `cmap` 4/12, `glyf` simple and composite, `hmtx`, `kern`, `name`, `OS/2`, `.ttc` collections |
| `src/raster.rs` | anti-aliased coverage rasterizer for quadratic outlines |
| `src/db.rs` | `FontDb`: our own system font discovery (no fontconfig; scans the usual font directories, plus `CELLSURF_FONT_DIRS`, a `:`-separated list), CSS family matching, per-character fallback, glyph caches; `FontDb::on_grid` stands in for real fonts in text mode (every character is one or two terminal cells) |
| `src/lib.rs` | `FontSpec`, `shape()` (text → `ShapedRun` of positioned glyphs), line metrics |

**Limits:** a glyph whose bitmap would exceed `MAX_GLYPH_PIXELS` (2048 × 2048
pixels) is not drawn, whatever `font-size` asks for, and the glyph cache
starts over past 20,000 glyphs or `GLYPH_CACHE_BYTES` (64 MiB).

**Missing:**
- CFF/OpenType-CFF outlines (`.otf` with `CFF `);
- complex shaping;
- bidi.

Results depend on the installed fonts. The original environment's font set
is listed in HANDOFF.md §1.2.

`cargo test -p cs-font`
