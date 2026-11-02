# cs-font: fonts from scratch

| File | Contents |
|---|---|
| `src/ttf.rs` | TrueType parsing: `cmap` 4/12, `glyf` simple and composite, `hmtx`, `kern`, `name`, `OS/2`, `.ttc` collections |
| `src/raster.rs` | anti-aliased coverage rasterizer for quadratic outlines |
| `src/db.rs` | `FontDb`: our own system font discovery (no fontconfig; scans the usual font directories), CSS family matching, per-character fallback, glyph caches, `shape()` |

**Missing:**
- CFF/OpenType-CFF outlines (`.otf` with `CFF `);
- complex shaping;
- bidi.

Results depend on the installed fonts. The original environment's font set
is listed in HANDOFF.md §1.2.

**Formatting:** this crate is not rustfmt-formatted. Don't run `cargo fmt`
on it as part of a feature change.

`cargo test -p cs-font`
