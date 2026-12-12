//! A font made in code. Line breaking depends on glyph widths, so layout
//! counters measured with a machine's own fonts would differ from machine
//! to machine. Every layout and page benchmark uses this one instead: all
//! of Latin-1, a box for each glyph, widths from 300 to 580 units in an
//! em of 1000.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use cs_font::FontDb;

const FIRST: u32 = 0x20;
const LAST: u32 = 0xFF;
const GLYPHS: u16 = (LAST - FIRST + 2) as u16;

fn be16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn be32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn advance(gid: u16) -> u16 {
    let cp = gid as u32 + FIRST - 1;
    if gid == 0 || cp == 0x20 || cp == 0xA0 {
        300
    } else {
        400 + (cp * 37 % 4) as u16 * 60
    }
}

/// One glyph: a box from (50, 0) to (450, 700), as a simple outline.
fn box_glyph() -> Vec<u8> {
    let mut g = Vec::new();
    be16(&mut g, 1); // contours
    for v in [50u16, 0, 450, 700] {
        be16(&mut g, v); // bounding box
    }
    be16(&mut g, 3); // last point of the contour
    be16(&mut g, 0); // no instructions
    g.extend_from_slice(&[1, 1, 1, 1]); // on-curve, 16-bit deltas
    for dx in [50i16, 0, 400, 0] {
        be16(&mut g, dx as u16);
    }
    for dy in [0i16, 700, 0, -700] {
        be16(&mut g, dy as u16);
    }
    g
}

/// The TrueType file's bytes.
pub fn build() -> Vec<u8> {
    let (mut glyf, mut loca, mut hmtx) = (Vec::new(), Vec::new(), Vec::new());
    for gid in 0..GLYPHS {
        be32(&mut loca, glyf.len() as u32);
        // the space has no outline
        if gid != 1 {
            glyf.extend_from_slice(&box_glyph());
        }
        be16(&mut hmtx, advance(gid));
        be16(&mut hmtx, 50);
    }
    be32(&mut loca, glyf.len() as u32);

    let mut head = Vec::new();
    be32(&mut head, 0x0001_0000);
    be32(&mut head, 0x0001_0000);
    be32(&mut head, 0);
    be32(&mut head, 0x5F0F_3CF5);
    be16(&mut head, 0);
    be16(&mut head, 1000); // units per em
    head.extend_from_slice(&[0; 16]); // dates
    for v in [0u16, 0, 600, 900] {
        be16(&mut head, v);
    }
    be16(&mut head, 0); // mac style
    be16(&mut head, 8);
    be16(&mut head, 2);
    be16(&mut head, 1); // 32-bit loca
    be16(&mut head, 0);

    let mut hhea = Vec::new();
    be32(&mut hhea, 0x0001_0000);
    for v in [900i16, -200, 0, 600, 0, 0, 600, 1, 0, 0] {
        be16(&mut hhea, v as u16);
    }
    hhea.extend_from_slice(&[0; 8]);
    be16(&mut hhea, 0);
    be16(&mut hhea, GLYPHS);

    let mut maxp = Vec::new();
    be32(&mut maxp, 0x0001_0000);
    be16(&mut maxp, GLYPHS);
    for v in [4u16, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0] {
        be16(&mut maxp, v);
    }

    let mut cmap = Vec::new();
    be16(&mut cmap, 0);
    be16(&mut cmap, 1);
    be16(&mut cmap, 3);
    be16(&mut cmap, 1);
    be32(&mut cmap, 12);
    let count = (LAST - FIRST + 1) as u16;
    be16(&mut cmap, 6);
    be16(&mut cmap, 10 + 2 * count);
    be16(&mut cmap, 0);
    be16(&mut cmap, FIRST as u16);
    be16(&mut cmap, count);
    for i in 0..count {
        be16(&mut cmap, i + 1);
    }

    let family: Vec<u8> = "Bench Sans"
        .encode_utf16()
        .flat_map(|u| u.to_be_bytes())
        .collect();
    let mut name = Vec::new();
    for v in [0u16, 1, 18, 3, 1, 0x409, 1, family.len() as u16, 0] {
        be16(&mut name, v);
    }
    name.extend_from_slice(&family);

    let tables: [(&[u8; 4], Vec<u8>); 8] = [
        (b"cmap", cmap),
        (b"glyf", glyf),
        (b"head", head),
        (b"hhea", hhea),
        (b"hmtx", hmtx),
        (b"loca", loca),
        (b"maxp", maxp),
        (b"name", name),
    ];
    let mut out = Vec::new();
    be32(&mut out, 0x0001_0000);
    be16(&mut out, tables.len() as u16);
    be16(&mut out, 128);
    be16(&mut out, 3);
    be16(&mut out, 0);
    let mut offset = 12 + 16 * tables.len();
    let mut body = Vec::new();
    for (tag, data) in &tables {
        out.extend_from_slice(*tag);
        be32(&mut out, 0);
        be32(&mut out, offset as u32);
        be32(&mut out, data.len() as u32);
        body.extend_from_slice(data);
        while body.len() % 4 != 0 {
            body.push(0);
        }
        offset = 12 + 16 * tables.len() + body.len();
    }
    out.extend_from_slice(&body);
    out
}

/// A directory holding the font (written once per run, shared by runs).
fn font_dir() -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join("cs-bench-font");
    let file = dir.join("bench-sans.ttf");
    let bytes = build();
    if std::fs::read(&file).ok().as_deref() != Some(&bytes[..]) {
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        // write beside it and rename, so parallel runs never read half a file
        let tmp = dir.join(format!("bench-sans.{}.tmp", std::process::id()));
        std::fs::write(&tmp, &bytes).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &file).map_err(|e| format!("{}: {e}", file.display()))?;
    }
    Ok(dir)
}

/// A font database holding only the benchmark font.
pub fn db() -> Result<Arc<FontDb>, String> {
    static DB: OnceLock<Result<Arc<FontDb>, String>> = OnceLock::new();
    DB.get_or_init(|| {
        let db = FontDb::from_dirs(&[font_dir()?]);
        if db.faces.len() != 1 {
            return Err("the benchmark font did not load".into());
        }
        Ok(Arc::new(db))
    })
    .clone()
}
