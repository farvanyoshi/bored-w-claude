//! TrueType / OpenType (glyf flavour) parser: table directory, `.ttc`
//! collections, cmap (formats 0/4/6/12), metrics (head/hhea/OS2/hmtx),
//! glyph outlines (simple + composite) and `kern` format 0 pairs.
//! Every read is bounds-checked: malformed fonts yield `None`, not panics.

use std::collections::HashMap;
use std::sync::Arc;

fn u8_at(d: &[u8], o: usize) -> Option<u8> {
    d.get(o).copied()
}
fn u16_at(d: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*d.get(o)?, *d.get(o + 1)?]))
}
fn i16_at(d: &[u8], o: usize) -> Option<i16> {
    u16_at(d, o).map(|v| v as i16)
}
fn u32_at(d: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_be_bytes([
        *d.get(o)?,
        *d.get(o + 1)?,
        *d.get(o + 2)?,
        *d.get(o + 3)?,
    ]))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
    pub on: bool,
}

/// A glyph outline: contours of quadratic B-spline points (font units,
/// y up).
#[derive(Clone, Debug, Default)]
pub struct Outline {
    pub contours: Vec<Vec<Point>>,
    pub x_min: f32,
    pub y_min: f32,
    pub x_max: f32,
    pub y_max: f32,
}

#[derive(Clone, Copy, Debug)]
enum Cmap {
    Format4(usize),
    Format12(usize),
    Format6(usize),
    Format0(usize),
}

/// A parsed font face.
pub struct Font {
    data: Arc<[u8]>,
    tables: HashMap<[u8; 4], (usize, usize)>,
    pub units_per_em: u16,
    pub ascender: i16,
    pub descender: i16,
    pub line_gap: i16,
    /// The OS/2 table's `sTypoAscender` and `sTypoDescender` (the ascender
    /// and descender when absent): the em box, for canvas baselines.
    pub typo: (i16, i16),
    pub x_height: i16,
    pub cap_height: i16,
    /// `xAvgCharWidth` of the OS/2 table (0 when absent), in font units.
    pub avg_char_width: i16,
    /// Width of the font's bounding box (head `xMax - xMin`), in font units.
    pub max_char_width: i32,
    pub num_glyphs: u16,
    num_hmetrics: u16,
    long_loca: bool,
    cmap: Option<Cmap>,
    kern: HashMap<(u16, u16), i16>,
    pub family: String,
    pub subfamily: String,
    pub weight: u16,
    pub italic: bool,
    pub monospace: bool,
    pub underline_position: i16,
    pub underline_thickness: i16,
}

impl Font {
    /// Number of faces in a font file (1 for plain TTF, n for TTC).
    pub fn face_count(data: &[u8]) -> u32 {
        if data.get(0..4) == Some(b"ttcf") {
            u32_at(data, 8).unwrap_or(0)
        } else {
            1
        }
    }

    /// Parse face `index` of a font file. Only TrueType-outline fonts
    /// (with a `glyf` table) are supported.
    pub fn parse(data: Arc<[u8]>, index: u32) -> Option<Font> {
        let d = &data[..];
        let offset = if d.get(0..4) == Some(b"ttcf") {
            if index >= u32_at(d, 8)? {
                return None;
            }
            u32_at(d, 12 + 4 * index as usize)? as usize
        } else {
            0
        };
        let num_tables = u16_at(d, offset + 4)? as usize;
        let mut tables = HashMap::new();
        for i in 0..num_tables {
            let rec = offset + 12 + 16 * i;
            let tag: [u8; 4] = d.get(rec..rec + 4)?.try_into().ok()?;
            let off = u32_at(d, rec + 8)? as usize;
            let len = u32_at(d, rec + 12)? as usize;
            if off.checked_add(len)? <= d.len() {
                tables.insert(tag, (off, len));
            }
        }
        for t in [
            b"head", b"hhea", b"maxp", b"hmtx", b"loca", b"glyf", b"cmap",
        ] {
            if !tables.contains_key(t) {
                return None;
            }
        }
        let head = tables[b"head"].0;
        let hhea = tables[b"hhea"].0;
        let maxp = tables[b"maxp"].0;
        let mut f = Font {
            units_per_em: u16_at(d, head + 18)?.max(16),
            long_loca: i16_at(d, head + 50)? != 0,
            ascender: i16_at(d, hhea + 4)?,
            descender: i16_at(d, hhea + 6)?,
            line_gap: i16_at(d, hhea + 8)?,
            typo: (i16_at(d, hhea + 4)?, i16_at(d, hhea + 6)?),
            num_hmetrics: u16_at(d, hhea + 34)?,
            num_glyphs: u16_at(d, maxp + 4)?,
            x_height: 0,
            cap_height: 0,
            avg_char_width: 0,
            max_char_width: i16_at(d, head + 40)? as i32 - i16_at(d, head + 36)? as i32,
            cmap: None,
            kern: HashMap::new(),
            family: String::new(),
            subfamily: String::new(),
            weight: 400,
            italic: false,
            monospace: false,
            underline_position: 0,
            underline_thickness: 0,
            tables,
            data: data.clone(),
        };
        let mac_style = u16_at(d, head + 44).unwrap_or(0);
        f.italic = mac_style & 2 != 0;
        if mac_style & 1 != 0 {
            f.weight = 700;
        }
        if let Some(&(os2, len)) = f.tables.get(b"OS/2") {
            f.weight = u16_at(d, os2 + 4).unwrap_or(f.weight);
            f.avg_char_width = i16_at(d, os2 + 2).unwrap_or(0);
            let fs_sel = u16_at(d, os2 + 62).unwrap_or(0);
            f.italic = f.italic || fs_sel & 1 != 0 || fs_sel & 0x200 != 0;
            if let (Some(a), Some(b)) = (i16_at(d, os2 + 68), i16_at(d, os2 + 70)) {
                f.typo = (a, b);
            }
            // prefer typographic metrics when USE_TYPO_METRICS is set
            if fs_sel & 0x80 != 0 && len >= 78 {
                f.ascender = i16_at(d, os2 + 68).unwrap_or(f.ascender);
                f.descender = i16_at(d, os2 + 70).unwrap_or(f.descender);
                f.line_gap = i16_at(d, os2 + 72).unwrap_or(f.line_gap);
            }
            if len >= 90 && u16_at(d, os2).unwrap_or(0) >= 2 {
                f.x_height = i16_at(d, os2 + 86).unwrap_or(0);
                f.cap_height = i16_at(d, os2 + 88).unwrap_or(0);
            }
            // panose proportion 9 = monospaced (family kind 2 = latin text)
            if u8_at(d, os2 + 32) == Some(2) && u8_at(d, os2 + 35) == Some(9) {
                f.monospace = true;
            }
        }
        if let Some(&(post, _)) = f.tables.get(b"post") {
            f.underline_position = i16_at(d, post + 8).unwrap_or(0);
            f.underline_thickness = i16_at(d, post + 10).unwrap_or(0);
            if u32_at(d, post + 12).unwrap_or(0) != 0 {
                f.monospace = true;
            }
        }
        if f.underline_thickness <= 0 {
            f.underline_thickness = (f.units_per_em / 14) as i16;
            f.underline_position = -(f.units_per_em as i16 / 10);
        }
        if f.cap_height <= 0 {
            f.cap_height = (f.units_per_em as f32 * 0.7) as i16;
        }
        f.cmap = f.find_cmap();
        f.read_names();
        f.read_kern();
        if f.x_height <= 0 {
            // no OS/2 value: the height of the 'x' glyph, else half an em
            let gid = f.glyph_index('x');
            let h = if gid != 0 {
                f.outline(gid).map(|o| o.y_max).unwrap_or(0.0)
            } else {
                0.0
            };
            f.x_height = if h > 0.0 {
                h as i16
            } else {
                (f.units_per_em as f32 * 0.5) as i16
            };
        }
        Some(f)
    }

    fn table(&self, tag: &[u8; 4]) -> Option<&[u8]> {
        let &(o, l) = self.tables.get(tag)?;
        self.data.get(o..o + l)
    }

    fn find_cmap(&self) -> Option<Cmap> {
        let t = self.table(b"cmap")?;
        let n = u16_at(t, 2)? as usize;
        let mut best: Option<(u8, Cmap)> = None;
        for i in 0..n {
            let rec = 4 + 8 * i;
            let (pid, eid) = (u16_at(t, rec)?, u16_at(t, rec + 2)?);
            let off = u32_at(t, rec + 4)? as usize;
            let fmt = u16_at(t, off)?;
            let base = self.tables[b"cmap"].0 + off;
            let score = match (pid, eid, fmt) {
                (3, 10, 12) | (0, 4, 12) | (0, 6, 12) => 5,
                (3, 1, 4) | (0, 3, 4) | (0, _, 4) => 4,
                (_, _, 12) => 3,
                (_, _, 6) => 2,
                (1, 0, 0) | (_, _, 0) => 1,
                _ => 0,
            };
            if score == 0 {
                continue;
            }
            let c = match fmt {
                12 => Cmap::Format12(base),
                4 => Cmap::Format4(base),
                6 => Cmap::Format6(base),
                _ => Cmap::Format0(base),
            };
            if best.as_ref().map(|b| score > b.0).unwrap_or(true) {
                best = Some((score, c));
            }
        }
        best.map(|b| b.1)
    }

    /// Glyph id for a character (0 = .notdef / missing).
    pub fn glyph_index(&self, c: char) -> u16 {
        self.lookup(c as u32).unwrap_or(0)
    }

    pub fn has_glyph(&self, c: char) -> bool {
        self.glyph_index(c) != 0
    }

    fn lookup(&self, cp: u32) -> Option<u16> {
        let d = &self.data[..];
        match self.cmap? {
            Cmap::Format4(o) => {
                if cp > 0xFFFF {
                    return Some(0);
                }
                let segx2 = u16_at(d, o + 6)? as usize;
                let ends = o + 14;
                let starts = ends + segx2 + 2;
                let deltas = starts + segx2;
                let ranges = deltas + segx2;
                // binary search on end codes
                let (mut lo, mut hi) = (0usize, segx2 / 2);
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    let end = u16_at(d, ends + mid * 2)? as u32;
                    if end < cp {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                let i = lo;
                if i >= segx2 / 2 {
                    return Some(0);
                }
                let start = u16_at(d, starts + i * 2)? as u32;
                if cp < start {
                    return Some(0);
                }
                let delta = u16_at(d, deltas + i * 2)?;
                let ro = u16_at(d, ranges + i * 2)? as usize;
                if ro == 0 {
                    return Some((cp as u16).wrapping_add(delta));
                }
                let addr = ranges + i * 2 + ro + (cp - start) as usize * 2;
                let g = u16_at(d, addr)?;
                Some(if g == 0 { 0 } else { g.wrapping_add(delta) })
            }
            Cmap::Format12(o) => {
                let n = u32_at(d, o + 12)? as usize;
                let (mut lo, mut hi) = (0usize, n);
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    let g = o + 16 + mid * 12;
                    let (s, e) = (u32_at(d, g)?, u32_at(d, g + 4)?);
                    if cp < s {
                        hi = mid;
                    } else if cp > e {
                        lo = mid + 1;
                    } else {
                        return Some((u32_at(d, g + 8)? + (cp - s)) as u16);
                    }
                }
                Some(0)
            }
            Cmap::Format6(o) => {
                let first = u16_at(d, o + 6)? as u32;
                let count = u16_at(d, o + 8)? as u32;
                if cp >= first && cp < first + count {
                    u16_at(d, o + 10 + (cp - first) as usize * 2)
                } else {
                    Some(0)
                }
            }
            Cmap::Format0(o) => {
                if cp < 256 {
                    u8_at(d, o + 6 + cp as usize).map(|g| g as u16)
                } else {
                    Some(0)
                }
            }
        }
    }

    /// Horizontal advance in font units.
    pub fn advance(&self, gid: u16) -> u16 {
        let Some(&(o, _)) = self.tables.get(b"hmtx") else {
            return 0;
        };
        let i = (gid.min(self.num_hmetrics.saturating_sub(1))) as usize;
        u16_at(&self.data, o + 4 * i).unwrap_or(0)
    }

    pub fn left_side_bearing(&self, gid: u16) -> i16 {
        let Some(&(o, _)) = self.tables.get(b"hmtx") else {
            return 0;
        };
        let nh = self.num_hmetrics as usize;
        let g = gid as usize;
        if g < nh {
            i16_at(&self.data, o + 4 * g + 2).unwrap_or(0)
        } else {
            i16_at(&self.data, o + 4 * nh + 2 * (g - nh)).unwrap_or(0)
        }
    }

    /// Kerning adjustment (font units) between two glyphs.
    pub fn kerning(&self, a: u16, b: u16) -> i16 {
        if self.kern.is_empty() {
            0
        } else {
            self.kern.get(&(a, b)).copied().unwrap_or(0)
        }
    }

    fn read_kern(&mut self) {
        let Some(t) = self.table(b"kern") else { return };
        let mut pairs = HashMap::new();
        let n = u16_at(t, 2).unwrap_or(0) as usize;
        let mut off = 4;
        for _ in 0..n {
            let (Some(len), Some(cov)) = (u16_at(t, off + 2), u16_at(t, off + 4)) else {
                break;
            };
            // format 0, horizontal
            if cov >> 8 == 0 && cov & 1 != 0 {
                let np = u16_at(t, off + 6).unwrap_or(0) as usize;
                for i in 0..np {
                    let p = off + 14 + i * 6;
                    if let (Some(l), Some(r), Some(v)) =
                        (u16_at(t, p), u16_at(t, p + 2), i16_at(t, p + 4))
                    {
                        pairs.insert((l, r), v);
                    }
                }
            }
            off += len.max(6) as usize;
        }
        self.kern = pairs;
    }

    fn read_names(&mut self) {
        let Some(t) = self.table(b"name") else { return };
        let count = u16_at(t, 2).unwrap_or(0) as usize;
        let storage = u16_at(t, 4).unwrap_or(0) as usize;
        let mut best: HashMap<u16, (u8, String)> = HashMap::new();
        for i in 0..count {
            let r = 6 + 12 * i;
            let (Some(pid), Some(eid), Some(lang), Some(nid), Some(len), Some(off)) = (
                u16_at(t, r),
                u16_at(t, r + 2),
                u16_at(t, r + 4),
                u16_at(t, r + 6),
                u16_at(t, r + 8),
                u16_at(t, r + 10),
            ) else {
                break;
            };
            if !matches!(nid, 1 | 2 | 16 | 17) {
                continue;
            }
            let Some(bytes) = t.get(storage + off as usize..storage + off as usize + len as usize)
            else {
                continue;
            };
            let (score, s) = match (pid, eid) {
                (3, 1) | (3, 10) | (0, _) => {
                    let units: Vec<u16> = bytes
                        .chunks_exact(2)
                        .map(|c| u16::from_be_bytes([c[0], c[1]]))
                        .collect();
                    (
                        if lang == 0x409 { 3 } else { 2 },
                        String::from_utf16_lossy(&units),
                    )
                }
                (1, 0) => (1, bytes.iter().map(|&b| b as char).collect()),
                _ => continue,
            };
            if best.get(&nid).map(|b| score > b.0).unwrap_or(true) {
                best.insert(nid, (score, s));
            }
        }
        let get = |id| best.get(&id).map(|b| b.1.clone());
        self.family = get(16).or_else(|| get(1)).unwrap_or_default();
        self.subfamily = get(17).or_else(|| get(2)).unwrap_or_default();
    }

    fn glyph_range(&self, gid: u16) -> Option<(usize, usize)> {
        if gid >= self.num_glyphs {
            return None;
        }
        let (loca, _) = *self.tables.get(b"loca")?;
        let (glyf, glen) = *self.tables.get(b"glyf")?;
        let d = &self.data[..];
        let (a, b) = if self.long_loca {
            (
                u32_at(d, loca + 4 * gid as usize)? as usize,
                u32_at(d, loca + 4 * gid as usize + 4)? as usize,
            )
        } else {
            (
                u16_at(d, loca + 2 * gid as usize)? as usize * 2,
                u16_at(d, loca + 2 * gid as usize + 2)? as usize * 2,
            )
        };
        if b <= a || b > glen {
            return Some((0, 0)); // empty glyph (e.g. space)
        }
        Some((glyf + a, glyf + b))
    }

    /// The glyph's outline in font units (composites resolved).
    pub fn outline(&self, gid: u16) -> Option<Outline> {
        let mut out = Outline::default();
        self.outline_into(gid, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0], &mut out, 0)?;
        let mut first = true;
        for c in &out.contours {
            for p in c {
                if first {
                    out.x_min = p.x;
                    out.x_max = p.x;
                    out.y_min = p.y;
                    out.y_max = p.y;
                    first = false;
                } else {
                    out.x_min = out.x_min.min(p.x);
                    out.x_max = out.x_max.max(p.x);
                    out.y_min = out.y_min.min(p.y);
                    out.y_max = out.y_max.max(p.y);
                }
            }
        }
        Some(out)
    }

    fn outline_into(&self, gid: u16, m: [f32; 6], out: &mut Outline, depth: u32) -> Option<()> {
        if depth > 8 {
            return None;
        }
        let (start, end) = self.glyph_range(gid)?;
        if start == end {
            return Some(());
        }
        let d = &self.data[start..end];
        let ncont = i16_at(d, 0)?;
        let tf = |x: f32, y: f32| (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]);
        if ncont >= 0 {
            let nc = ncont as usize;
            let mut ends = Vec::with_capacity(nc);
            for i in 0..nc {
                ends.push(u16_at(d, 10 + 2 * i)? as usize);
            }
            let npts = ends.last().map(|e| e + 1).unwrap_or(0);
            let ilen = u16_at(d, 10 + 2 * nc)? as usize;
            let mut p = 12 + 2 * nc + ilen;
            let mut flags = Vec::with_capacity(npts);
            while flags.len() < npts {
                let f = u8_at(d, p)?;
                p += 1;
                flags.push(f);
                if f & 8 != 0 {
                    let r = u8_at(d, p)?;
                    p += 1;
                    for _ in 0..r {
                        flags.push(f);
                    }
                }
            }
            flags.truncate(npts);
            let mut xs = Vec::with_capacity(npts);
            let mut v: i32 = 0;
            for &f in &flags {
                if f & 2 != 0 {
                    let dx = u8_at(d, p)? as i32;
                    p += 1;
                    v += if f & 16 != 0 { dx } else { -dx };
                } else if f & 16 == 0 {
                    v += i16_at(d, p)? as i32;
                    p += 2;
                }
                xs.push(v);
            }
            let mut ys = Vec::with_capacity(npts);
            v = 0;
            for &f in &flags {
                if f & 4 != 0 {
                    let dy = u8_at(d, p)? as i32;
                    p += 1;
                    v += if f & 32 != 0 { dy } else { -dy };
                } else if f & 32 == 0 {
                    v += i16_at(d, p)? as i32;
                    p += 2;
                }
                ys.push(v);
            }
            let mut s = 0;
            for &e in &ends {
                if e < s || e >= npts {
                    return None;
                }
                let contour: Vec<Point> = (s..=e)
                    .map(|i| {
                        let (x, y) = tf(xs[i] as f32, ys[i] as f32);
                        Point {
                            x,
                            y,
                            on: flags[i] & 1 != 0,
                        }
                    })
                    .collect();
                if contour.len() >= 2 {
                    out.contours.push(contour);
                }
                s = e + 1;
            }
            Some(())
        } else {
            // composite glyph
            let mut p = 10;
            loop {
                let flags = u16_at(d, p)?;
                let child = u16_at(d, p + 2)?;
                p += 4;
                let (dx, dy) = if flags & 1 != 0 {
                    let v = (i16_at(d, p)? as f32, i16_at(d, p + 2)? as f32);
                    p += 4;
                    v
                } else {
                    let v = (
                        d.get(p).map(|&b| b as i8 as f32)?,
                        d.get(p + 1).map(|&b| b as i8 as f32)?,
                    );
                    p += 2;
                    v
                };
                let f2 = |o: usize| i16_at(d, o).map(|v| v as f32 / 16384.0);
                let (mut a, mut b, mut c, mut dd) = (1.0, 0.0, 0.0, 1.0);
                if flags & 8 != 0 {
                    a = f2(p)?;
                    dd = a;
                    p += 2;
                } else if flags & 0x40 != 0 {
                    a = f2(p)?;
                    dd = f2(p + 2)?;
                    p += 4;
                } else if flags & 0x80 != 0 {
                    a = f2(p)?;
                    b = f2(p + 2)?;
                    c = f2(p + 4)?;
                    dd = f2(p + 6)?;
                    p += 8;
                }
                // child transform, then the parent's
                let (ox, oy) = if flags & 2 != 0 { (dx, dy) } else { (0.0, 0.0) };
                let cm = [a, b, c, dd, ox, oy];
                let comb = [
                    m[0] * cm[0] + m[2] * cm[1],
                    m[1] * cm[0] + m[3] * cm[1],
                    m[0] * cm[2] + m[2] * cm[3],
                    m[1] * cm[2] + m[3] * cm[3],
                    m[0] * cm[4] + m[2] * cm[5] + m[4],
                    m[1] * cm[4] + m[3] * cm[5] + m[5],
                ];
                self.outline_into(child, comb, out, depth + 1)?;
                if flags & 0x20 == 0 {
                    break;
                }
            }
            Some(())
        }
    }
}
