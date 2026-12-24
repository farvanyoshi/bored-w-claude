//! TrueType / OpenType parser: table directory, `.ttc` collections, cmap
//! (formats 0/4/6/12), metrics (head/hhea/OS2/hmtx), simple and composite
//! `glyf` outlines (CFF ones are in `cff.rs`), `kern` format 0 pairs, and
//! instances of variable fonts (`variation.rs`).
//! Every read is bounds-checked: malformed fonts yield `None`, not panics.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::bytes::{i16_at, u16_at, u32_at, u8_at};
use crate::cff::Cff;
use crate::shape::Shaping;
use crate::variation::{self, Axis};

/// Points, plus components of composites, that one glyph may have. Real
/// glyphs stay far below; a hostile font could nest components for ever.
const MAX_GLYPH_POINTS: usize = 100_000;
/// A table of pictures bigger than this stays on disk.
const MAX_PICTURES: usize = 1 << 20;
/// The most that is read of it at once.
const MAX_PICTURE: usize = 4 << 20;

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
pub(crate) enum Cmap {
    Format4(usize),
    Format12(usize),
    Format6(usize),
    Format0(usize),
}

/// A parsed font face. Cloning is cheap: the data is shared.
#[derive(Clone)]
pub struct Font {
    data: Arc<[u8]>,
    /// Pictures left out of `data`.
    pub(crate) on_disk: Option<Arc<OnDisk>>,
    tables: Arc<HashMap<[u8; 4], (usize, usize)>>,
    cff: Option<Arc<Cff>>,
    /// The axes of a variable font.
    pub axes: Arc<Vec<Axis>>,
    /// Which instance this is (see [`Font::instance`]).
    coords: Vec<f32>,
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
    kern: Arc<HashMap<(u16, u16), i16>>,
    pub(crate) shaping: Shaping,
    pub family: String,
    pub subfamily: String,
    pub weight: u16,
    pub italic: bool,
    pub monospace: bool,
    pub underline_position: i16,
    pub underline_thickness: i16,
}

/// A table of pictures (`CBDT` or `sbix`) that is read as needed: emoji
/// fonts are big, 190 MB on a Mac, and pages use few of them.
pub(crate) struct OnDisk {
    pub tag: [u8; 4],
    file: Mutex<File>,
    at: u64,
    len: usize,
}

impl OnDisk {
    pub fn read(&self, at: usize, len: usize) -> Option<Vec<u8>> {
        if at.checked_add(len)? > self.len || len > MAX_PICTURE {
            return None;
        }
        read_at(&mut self.file.lock().unwrap(), self.at + at as u64, len)
    }
}

pub(crate) fn read_at(f: &mut File, off: u64, len: usize) -> Option<Vec<u8>> {
    f.seek(SeekFrom::Start(off)).ok()?;
    let mut v = vec![0; len];
    f.read_exact(&mut v).ok()?;
    Some(v)
}

impl Cmap {
    /// The best subtable of the `cmap` table `t`.
    pub(crate) fn find(t: &[u8]) -> Option<Cmap> {
        let n = u16_at(t, 2)? as usize;
        let mut best: Option<(u8, Cmap)> = None;
        for i in 0..n {
            let rec = 4 + 8 * i;
            let (pid, eid) = (u16_at(t, rec)?, u16_at(t, rec + 2)?);
            let off = u32_at(t, rec + 4)? as usize;
            let fmt = u16_at(t, off)?;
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
                12 => Cmap::Format12(off),
                4 => Cmap::Format4(off),
                6 => Cmap::Format6(off),
                _ => Cmap::Format0(off),
            };
            if best.as_ref().map(|b| score > b.0).unwrap_or(true) {
                best = Some((score, c));
            }
        }
        best.map(|b| b.1)
    }

    /// The glyph for a character (0: none), given the `cmap` table `d`.
    pub(crate) fn lookup(self, d: &[u8], cp: u32) -> Option<u16> {
        match self {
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
                        return Some(u32_at(d, g + 8)?.wrapping_add(cp - s) as u16);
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

    /// Parse face `index` of a font file. A variable font starts as its
    /// default instance.
    /// Font `index` of a file. A big table of pictures stays on disk.
    pub(crate) fn open(path: &Path, index: u32) -> Option<Font> {
        let mut f = File::open(path).ok()?;
        let size = usize::try_from(f.metadata().ok()?.len()).ok()?;
        if size > MAX_PICTURES {
            if let Some(font) = Font::open_partly(&mut f, size, index) {
                return Some(font);
            }
        }
        f.rewind().ok()?;
        let mut data: Arc<[u8]> = std::iter::repeat_n(0, size).collect();
        f.read_exact(Arc::get_mut(&mut data)?).ok()?;
        Font::parse(data, index)
    }

    fn open_partly(f: &mut File, size: usize, index: u32) -> Option<Font> {
        let mut start = 0;
        if read_at(f, 0, 4)? == *b"ttcf" {
            if index >= u32_at(&read_at(f, 8, 4)?, 0)? {
                return None;
            }
            start = u32_at(&read_at(f, 12 + 4 * index as u64, 4)?, 0)? as u64;
        }
        // the font again, without the pictures
        let mut data = read_at(f, start, 12)?;
        let n = u16_at(&data, 4)? as usize;
        let list = read_at(f, start + 12, 16 * n)?;
        data.extend(&list);
        let mut pictures = None;
        for (i, rec) in list.chunks_exact(16).enumerate() {
            let tag: [u8; 4] = rec[..4].try_into().ok()?;
            let (at, len) = (u32_at(rec, 8)? as usize, u32_at(rec, 12)? as usize);
            if at.checked_add(len)? > size {
                return None;
            }
            let to = 12 + 16 * i + 8;
            if matches!(&tag, b"CBDT" | b"sbix") && len > MAX_PICTURES {
                pictures = Some((tag, at as u64, len));
                data[to..to + 8].fill(0); // there, but empty
                continue;
            }
            if data.len() + len > size + (16 * n + 12) {
                return None; // tables that overlap
            }
            let offset = u32::try_from(data.len()).ok()?;
            data[to..to + 4].copy_from_slice(&offset.to_be_bytes());
            data.extend(read_at(f, at as u64, len)?);
        }
        let (tag, at, len) = pictures?;
        let mut font = Font::parse(data.into(), 0)?;
        font.on_disk = Some(Arc::new(OnDisk {
            tag,
            file: Mutex::new(f.try_clone().ok()?),
            at,
            len,
        }));
        Some(font)
    }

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
        for t in [b"head", b"hhea", b"maxp", b"hmtx", b"cmap"] {
            if !tables.contains_key(t) {
                return None;
            }
        }
        let mut cff = None;
        if !(tables.contains_key(b"glyf") && tables.contains_key(b"loca")) {
            let (t, wide) = match (tables.get(b"CFF "), tables.get(b"CFF2")) {
                (Some(t), _) => (t, false),
                (_, Some(t)) => (t, true),
                // a font of pictures
                _ if tables.contains_key(b"CBDT") || tables.contains_key(b"sbix") => {
                    (&(0, 0), false)
                }
                _ => return None,
            };
            if t.1 > 0 {
                cff = Some(Arc::new(Cff::parse(data.clone(), t.0..t.0 + t.1, wide)?));
            }
        }
        let head = tables[b"head"].0;
        let hhea = tables[b"hhea"].0;
        let maxp = tables[b"maxp"].0;
        let mut f = Font {
            on_disk: None,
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
            kern: Arc::default(),
            shaping: Shaping::default(),
            family: String::new(),
            subfamily: String::new(),
            weight: 400,
            italic: false,
            monospace: false,
            underline_position: 0,
            underline_thickness: 0,
            axes: Arc::default(),
            coords: Vec::new(),
            cff,
            tables: Arc::new(tables),
            data: data.clone(),
        };
        if let Some(axes) = f.table(b"fvar").and_then(variation::axes) {
            f.axes = Arc::new(axes);
        }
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

    /// The instance of a variable font at `settings`, axis values such as
    /// `(*b"wght", 700.0)`, clamped to what the font has. Axes that are not
    /// named, and all of a font that is not variable, stay as they are.
    pub fn instance(&self, settings: &[([u8; 4], f32)]) -> Font {
        let mut f = self.clone();
        f.coords = variation::normalize(&self.axes, self.table(b"avar"), settings);
        f.shaping = self.shaping.instance();
        f
    }

    /// Apply `@font-face` metric overrides, which are shares of the font
    /// size: `size` scales the whole font, the others replace a metric.
    pub fn adjust(
        &mut self,
        size: f32,
        ascent: Option<f32>,
        descent: Option<f32>,
        line_gap: Option<f32>,
    ) {
        let em = self.units_per_em as f32;
        let units = |v: f32| (v * em).round() as i16;
        self.ascender = ascent.map_or(self.ascender, units);
        self.descender = descent.map_or(self.descender, |v| units(-v));
        self.line_gap = line_gap.map_or(self.line_gap, units);
        self.units_per_em = (em / size.clamp(0.01, 100.0)).round().max(1.0) as u16;
    }

    /// Size of the font file.
    pub fn byte_len(&self) -> usize {
        self.data.len()
    }

    pub fn axis(&self, tag: &[u8; 4]) -> Option<&Axis> {
        self.axes.iter().find(|a| a.tag == *tag)
    }

    pub(crate) fn table(&self, tag: &[u8; 4]) -> Option<&[u8]> {
        let &(o, l) = self.tables.get(tag)?;
        self.data.get(o..o + l)
    }

    pub(crate) fn table_range(&self, tag: &[u8; 4]) -> Option<Range<usize>> {
        let &(o, l) = self.tables.get(tag)?;
        Some(o..o + l)
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.data
    }

    pub(crate) fn coords(&self) -> &[f32] {
        &self.coords
    }

    pub(crate) fn has_kerning(&self) -> bool {
        !self.kern.is_empty()
    }

    fn find_cmap(&self) -> Option<Cmap> {
        Cmap::find(self.table(b"cmap")?)
    }

    /// Glyph id for a character (0 = .notdef / missing).
    pub fn glyph_index(&self, c: char) -> u16 {
        self.lookup(c as u32).unwrap_or(0)
    }

    pub fn has_glyph(&self, c: char) -> bool {
        self.glyph_index(c) != 0
    }

    fn lookup(&self, cp: u32) -> Option<u16> {
        // to the end of the file: some fonts give the table too short a length
        let table = self.data.get(self.tables.get(b"cmap")?.0..)?;
        self.cmap?.lookup(table, cp)
    }

    /// Horizontal advance in font units.
    pub fn advance(&self, gid: u16) -> u16 {
        let Some(&(o, _)) = self.tables.get(b"hmtx") else {
            return 0;
        };
        let i = (gid.min(self.num_hmetrics.saturating_sub(1))) as usize;
        let advance = u16_at(&self.data, o + 4 * i).unwrap_or(0);
        if self.coords.is_empty() {
            return advance;
        }
        let varied = match self.table(b"HVAR") {
            Some(t) => variation::advance_delta(t, gid, &self.coords).map(|d| advance as f32 + d),
            None => self.glyph(gid).map(|g| advance as f32 + g.widened),
        };
        varied.map_or(advance, |v| v.round().clamp(0.0, 65535.0) as u16)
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
        self.kern = Arc::new(pairs);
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
        let mut out = match &self.cff {
            Some(cff) => cff.outline(gid, &self.coords, self.units_per_em as f32 / 4000.0)?,
            None => {
                let mut out = Outline::default();
                let mut budget = MAX_GLYPH_POINTS;
                self.outline_into(
                    gid,
                    [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                    &mut out,
                    0,
                    &mut budget,
                )?;
                out
            }
        };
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

    /// Read a glyph record, and move its points to the instance's places.
    fn glyph(&self, gid: u16) -> Option<Glyph> {
        let (start, end) = self.glyph_range(gid)?;
        let mut g = Glyph::default();
        if start < end {
            let d = &self.data[start..end];
            match i16_at(d, 0)? {
                n @ 0.. => g.read_simple(d, n as usize)?,
                _ => g.read_composite(d)?,
            }
        }
        if !self.coords.is_empty() {
            if let Some(gvar) = self.table(b"gvar") {
                let n = g.points.len();
                g.points.extend([(0.0, 0.0); 4]); // the phantom points
                let _ = variation::vary_glyph(gvar, gid, &self.coords, &mut g.points, &g.ends);
                g.widened = g.points[n + 1].0 - g.points[n].0;
                g.points.truncate(n);
            }
        }
        Some(g)
    }

    fn outline_into(
        &self,
        gid: u16,
        m: [f32; 6],
        out: &mut Outline,
        depth: u32,
        budget: &mut usize,
    ) -> Option<()> {
        if depth > 8 {
            return None;
        }
        let g = self.glyph(gid)?;
        *budget = budget.checked_sub(1 + g.points.len())?;
        let tf = |(x, y): (f32, f32)| (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]);
        if g.parts.is_empty() {
            let mut start = 0;
            for &end in &g.ends {
                if end > start {
                    let contour = (start..=end).map(|i| {
                        let (x, y) = tf(g.points[i]);
                        Point { x, y, on: g.on[i] }
                    });
                    out.contours.push(contour.collect());
                }
                start = end + 1;
            }
        }
        for (&(child, [a, b, c, d]), &offset) in g.parts.iter().zip(&g.points) {
            // the child's transform, then the parent's
            let (x, y) = tf(offset);
            let m = [
                m[0] * a + m[2] * b,
                m[1] * a + m[3] * b,
                m[0] * c + m[2] * d,
                m[1] * c + m[3] * d,
                x,
                y,
            ];
            self.outline_into(child, m, out, depth + 1, budget)?;
        }
        Some(())
    }
}

/// A `glyf` record: a simple glyph's points, or a composite's components.
#[derive(Default)]
struct Glyph {
    /// Of a composite, the offset of each component.
    points: Vec<(f32, f32)>,
    on: Vec<bool>,
    /// The last point of each contour.
    ends: Vec<usize>,
    /// Child glyph and scale matrix of each component.
    parts: Vec<(u16, [f32; 4])>,
    /// How much the instance's advance differs from the default's.
    widened: f32,
}

impl Glyph {
    fn read_simple(&mut self, d: &[u8], contours: usize) -> Option<()> {
        for i in 0..contours {
            let end = u16_at(d, 10 + 2 * i)? as usize;
            if self.ends.last().is_some_and(|&e| end <= e) {
                return None;
            }
            self.ends.push(end);
        }
        let count = self.ends.last().map_or(0, |e| e + 1);
        let program = u16_at(d, 10 + 2 * contours)? as usize;
        let mut p = 12 + 2 * contours + program;
        let mut flags = Vec::with_capacity(count);
        while flags.len() < count {
            let f = u8_at(d, p)?;
            p += 1;
            flags.push(f);
            if f & 8 != 0 {
                let repeat = u8_at(d, p)? as usize;
                p += 1;
                flags.resize(flags.len() + repeat, f);
            }
        }
        flags.truncate(count);
        // one axis: bytes when `short` is set, then `same` is the sign;
        // else words, or nothing when `same` is set
        let mut axis = |short: u8, same: u8| -> Option<Vec<f32>> {
            let mut v = 0i32;
            let mut out = Vec::with_capacity(count);
            for f in &flags {
                if f & short != 0 {
                    let step = u8_at(d, p)? as i32;
                    p += 1;
                    v += if f & same != 0 { step } else { -step };
                } else if f & same == 0 {
                    v += i16_at(d, p)? as i32;
                    p += 2;
                }
                out.push(v as f32);
            }
            Some(out)
        };
        let (xs, ys) = (axis(2, 16)?, axis(4, 32)?);
        self.points = xs.into_iter().zip(ys).collect();
        self.on = flags.iter().map(|f| f & 1 != 0).collect();
        Some(())
    }

    fn read_composite(&mut self, d: &[u8]) -> Option<()> {
        let mut p = 10;
        loop {
            let flags = u16_at(d, p)?;
            let child = u16_at(d, p + 2)?;
            p += 4;
            let offset = if flags & 1 != 0 {
                p += 4;
                (i16_at(d, p - 4)? as f32, i16_at(d, p - 2)? as f32)
            } else {
                p += 2;
                (u8_at(d, p - 2)? as i8 as f32, u8_at(d, p - 1)? as i8 as f32)
            };
            let mut scale = || {
                p += 2;
                i16_at(d, p - 2).map(|v| v as f32 / 16384.0)
            };
            let matrix = if flags & 8 != 0 {
                let s = scale()?;
                [s, 0.0, 0.0, s]
            } else if flags & 0x40 != 0 {
                [scale()?, 0.0, 0.0, scale()?]
            } else if flags & 0x80 != 0 {
                [scale()?, scale()?, scale()?, scale()?]
            } else {
                [1.0, 0.0, 0.0, 1.0]
            };
            // else the arguments are point numbers: not supported
            let by_offset = flags & 2 != 0;
            self.points
                .push(if by_offset { offset } else { (0.0, 0.0) });
            self.parts.push((child, matrix));
            if flags & 0x20 == 0 {
                return Some(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A font whose pictures stay on disk is like the whole one.
    #[test]
    fn pictures_can_stay_on_disk() {
        let golden = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/golden/fonts");
        let path = std::env::temp_dir().join(format!("cs-font-{}", std::process::id()));
        for name in ["emoji-cbdt", "emoji-sbix"] {
            let packed = std::fs::read(format!("{golden}/{name}.woff2")).unwrap();
            let mut data = crate::woff::unpack(packed).unwrap();
            // make the table of pictures too big to read
            let n = u16_at(&data, 4).unwrap() as usize;
            let rec = (0..n)
                .map(|i| 12 + 16 * i)
                .find(|&r| [b"CBDT", b"sbix"].iter().any(|t| data[r..].starts_with(*t)))
                .unwrap();
            let (at, len) = (u32_at(&data, rec + 8), u32_at(&data, rec + 12));
            let pictures = at.unwrap() as usize..(at.unwrap() + len.unwrap()) as usize;
            let end = data.len() as u32;
            data.extend_from_within(pictures);
            data.resize(data.len() + MAX_PICTURES, 0);
            let len = data.len() as u32 - end;
            data[rec + 8..rec + 12].copy_from_slice(&end.to_be_bytes());
            data[rec + 12..rec + 16].copy_from_slice(&len.to_be_bytes());
            std::fs::write(&path, &data).unwrap();
            let part = Font::open(&path, 0).unwrap();
            let whole = Font::parse(data.into(), 0).unwrap();
            assert!(part.on_disk.is_some() && part.is_color());
            assert!(part.byte_len() < MAX_PICTURES);
            let mut drawn = 0;
            for gid in 0..whole.num_glyphs {
                let (a, b) = (part.color_glyph(gid, 20.0), whole.color_glyph(gid, 20.0));
                assert_eq!(a.is_some(), b.is_some(), "{name} {gid}");
                if let (Some(a), Some(b)) = (a, b) {
                    assert_eq!((a.width, a.height, a.left), (b.width, b.height, b.left));
                    assert!(a.alpha == b.alpha);
                    drawn += 1;
                }
            }
            assert!(drawn > 1, "{name}");
        }
        std::fs::remove_file(&path).unwrap();
    }
}
