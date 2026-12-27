//! WOFF 1 and WOFF 2 containers: unpacked into a plain TrueType/OpenType
//! file for [`crate::ttf`]. Glyph programs (hints) are left out.

use cs_mem::LeanSort;
use std::ops::Range;

use cs_codec::{brotli, zlib};

use crate::bytes::Reader;

/// The largest font file, unpacked: the biggest CJK faces are about 30 MB.
pub const MAX_FONT_BYTES: usize = 64 << 20;

/// A web font file as a plain font file: WOFF files are unpacked, others
/// returned as they are. `None` when it is corrupt or too large.
pub fn unpack(data: Vec<u8>) -> Option<Vec<u8>> {
    match data.get(..4)? {
        b"wOFF" => woff1(&data),
        b"wOF2" => woff2(&data),
        _ => Some(data).filter(|d| d.len() <= MAX_FONT_BYTES),
    }
}

type Tag = [u8; 4];

/// Assemble a font file. Checksums are left zero: nothing here reads them.
fn build(flavor: u32, tables: &[(Tag, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&flavor.to_be_bytes());
    out.extend_from_slice(&(tables.len() as u16).to_be_bytes());
    out.extend_from_slice(&[0; 6]);
    let mut at = 12 + 16 * tables.len();
    for (tag, data) in tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&(at as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        at += data.len().next_multiple_of(4);
    }
    for (_, data) in tables {
        out.extend_from_slice(data);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    out
}

fn woff1(data: &[u8]) -> Option<Vec<u8>> {
    let mut r = Reader::at(data, 4);
    let flavor = r.u32()?;
    r.take(4)?;
    let count = r.u16()?;
    r.pos = 44;
    let mut tables = Vec::new();
    let mut total = 0usize;
    for _ in 0..count {
        let tag: Tag = r.take(4)?.try_into().ok()?;
        let (at, packed, size) = (r.u32()? as usize, r.u32()? as usize, r.u32()? as usize);
        r.take(4)?;
        total = total.checked_add(size).filter(|&t| t <= MAX_FONT_BYTES)?;
        let body = data.get(at..at.checked_add(packed)?)?;
        let table = if packed < size {
            zlib::decompress_limit(body, size).ok()?
        } else {
            body.to_vec()
        };
        if table.len() != size {
            return None;
        }
        tables.push((tag, table));
    }
    Some(build(flavor, &tables))
}

/// The tags a WOFF2 directory names by number.
const KNOWN: &[u8; 63 * 4] = b"cmapheadhheahmtxmaxpnameOS/2postcvt \
fpgmglyflocaprepCFF VORGEBDTEBLCgasphdmxkernLTSHPCLTVDMXvheavmtxBASEGDEFGPOSGSUB\
EBSCJSTFMATHCBDTCBLCCOLRCPALSVG sbixacntavarbdatblocbslncvarfdscfeatfmtxfvargvar\
hstyjustlcarmortmorxopbdproptrakZapfSilfGlatGlocFeatSill";

fn base128(r: &mut Reader) -> Option<usize> {
    let mut v = 0u32;
    for i in 0..5 {
        let b = r.u8()?;
        if (i == 0 && b == 0x80) || v >> 25 != 0 {
            return None;
        }
        v = v << 7 | (b & 0x7F) as u32;
        if b & 0x80 == 0 {
            return Some(v as usize);
        }
    }
    None
}

fn u255(r: &mut Reader) -> Option<usize> {
    Some(match r.u8()? {
        253 => r.u16()? as usize,
        254 => 506 + r.u8()? as usize,
        255 => 253 + r.u8()? as usize,
        b => b as usize,
    })
}

struct Entry {
    tag: Tag,
    transformed: bool,
    /// Where it lies in the decompressed stream.
    range: Range<usize>,
}

fn woff2(data: &[u8]) -> Option<Vec<u8>> {
    let mut r = Reader::at(data, 4);
    let mut flavor = r.u32()?;
    r.take(4)?;
    let count = r.u16()?;
    r.take(6)?;
    let compressed = r.u32()? as usize;
    r.pos = 48;
    let mut entries = Vec::new();
    let mut at = 0usize;
    for _ in 0..count {
        let flags = r.u8()?;
        let tag: Tag = match (flags & 63) as usize {
            63 => r.take(4)?.try_into().ok()?,
            i => KNOWN[4 * i..4 * i + 4].try_into().ok()?,
        };
        let mut size = base128(&mut r)?;
        // glyf and loca are transformed by version 0, others by not 0
        let transformed = match &tag {
            b"glyf" | b"loca" => flags >> 6 == 0,
            _ => flags >> 6 != 0,
        };
        if transformed {
            size = base128(&mut r)?;
        }
        let end = at.checked_add(size).filter(|&e| e <= MAX_FONT_BYTES)?;
        entries.push(Entry {
            tag,
            transformed,
            range: at..end,
        });
        at = end;
    }
    // of a collection, the first font
    let mut members: Vec<usize> = (0..entries.len()).collect();
    if &flavor.to_be_bytes() == b"ttcf" {
        r.take(4)?;
        for font in 0..u255(&mut r)? {
            let n = u255(&mut r)?;
            let kind = r.u32()?;
            let list = (0..n).map(|_| u255(&mut r)).collect::<Option<_>>()?;
            if font == 0 {
                (flavor, members) = (kind, list);
            }
        }
    }
    let body = brotli::decompress_limited(r.take(compressed)?, at).ok()?;
    let table = |tag: &Tag| -> Option<(&Entry, &[u8])> {
        let mut found = members.iter().filter_map(|&i| entries.get(i));
        let e = found.find(|e| e.tag == *tag)?;
        Some((e, body.get(e.range.clone())?))
    };
    let mut glyphs = match table(b"glyf") {
        Some((e, d)) if e.transformed => Some(rebuild_glyphs(d)?),
        _ => None,
    };
    let mut out = Vec::with_capacity(members.len());
    for &i in &members {
        let e = entries.get(i)?;
        let raw = body.get(e.range.clone())?;
        let t = match (&e.tag, &mut glyphs) {
            (b"glyf", Some(g)) => std::mem::take(&mut g.glyf),
            (b"loca", Some(g)) => std::mem::take(&mut g.loca),
            (b"head", Some(_)) => {
                let mut head = raw.to_vec();
                // indexToLocFormat: long offsets
                head.get_mut(50..52)?.copy_from_slice(&[0, 1]);
                head
            }
            (b"hmtx", g) if e.transformed => {
                let metrics = Reader::at(table(b"hhea")?.1, 34).u16()? as usize;
                rebuild_hmtx(raw, metrics, &g.as_ref()?.x_min)?
            }
            _ if e.transformed => return None,
            _ => raw.to_vec(),
        };
        out.push((e.tag, t));
    }
    out.lean_sort_by_key(|t| t.0);
    Some(build(flavor, &out))
}

struct Glyphs {
    glyf: Vec<u8>,
    loca: Vec<u8>,
    x_min: Vec<i16>,
}

/// Undo the `glyf` transform: seven streams, by kind of data, become glyph
/// records again, with long `loca` offsets.
fn rebuild_glyphs(d: &[u8]) -> Option<Glyphs> {
    let mut r = Reader::at(d, 4);
    let count = r.u16()? as usize;
    r.take(2)?;
    let sizes: Vec<usize> = (0..7)
        .map(|_| r.u32().map(|v| v as usize))
        .collect::<Option<_>>()?;
    let mut stream = |i: usize| r.take(sizes[i]).map(Reader::new);
    let mut contours = stream(0)?;
    let mut point_counts = stream(1)?;
    let mut flags = stream(2)?;
    let mut coords = stream(3)?;
    let mut composites = stream(4)?;
    let mut boxes = stream(5)?;
    let has_box = boxes.take(count.div_ceil(32) * 4)?;

    let mut out = Glyphs {
        glyf: Vec::with_capacity(d.len() * 2),
        loca: Vec::with_capacity(4 * count + 4),
        x_min: Vec::with_capacity(count),
    };
    let glyf = &mut out.glyf;
    for i in 0..count {
        out.loca
            .extend_from_slice(&(glyf.len() as u32).to_be_bytes());
        if glyf.len() > MAX_FONT_BYTES {
            return None;
        }
        let n = contours.u16()?;
        let start = glyf.len();
        let boxed = has_box[i / 8] & (0x80 >> (i % 8)) != 0;
        if n == 0 {
            out.x_min.push(0);
            continue;
        }
        glyf.extend_from_slice(&n.to_be_bytes());
        if boxed {
            glyf.extend_from_slice(boxes.take(8)?);
        } else {
            glyf.extend_from_slice(&[0; 8]);
        }
        if n == 0xFFFF {
            if !boxed {
                return None;
            }
            let mut programs = false;
            loop {
                let f = composites.u16()?;
                let args = if f & 1 != 0 { 4 } else { 2 };
                let scale = match f {
                    _ if f & 0x08 != 0 => 2,
                    _ if f & 0x40 != 0 => 4,
                    _ if f & 0x80 != 0 => 8,
                    _ => 0,
                };
                programs |= f & 0x100 != 0;
                glyf.extend_from_slice(&(f & !0x100).to_be_bytes());
                glyf.extend_from_slice(composites.take(2 + args + scale)?);
                if f & 0x20 == 0 {
                    break;
                }
            }
            if programs {
                u255(&mut coords)?;
            }
        } else {
            let mut total = 0usize;
            for _ in 0..n {
                total += u255(&mut point_counts)?;
                let end = u16::try_from(total.checked_sub(1)?).ok()?;
                glyf.extend_from_slice(&end.to_be_bytes());
            }
            glyf.extend_from_slice(&[0, 0]); // no program
            let (mut xs, mut ys) = (Vec::new(), Vec::new());
            let (mut x, mut y) = (0i32, 0i32);
            let mut bounds = [i32::MAX, i32::MAX, i32::MIN, i32::MIN];
            for f in flags.take(total)? {
                let (dx, dy) = triplet(*f, &mut coords)?;
                x += dx;
                y += dy;
                bounds = [
                    bounds[0].min(x),
                    bounds[1].min(y),
                    bounds[2].max(x),
                    bounds[3].max(y),
                ];
                let on = (f >> 7) ^ 1;
                let (short_x, short_y) = (put(&mut xs, dx), put(&mut ys, dy));
                glyf.push(on | short_x << 1 | short_y << 2);
            }
            glyf.append(&mut xs);
            glyf.append(&mut ys);
            u255(&mut coords)?; // program length
            if !boxed {
                for (k, v) in bounds.iter().enumerate() {
                    let at = start + 2 + 2 * k;
                    glyf[at..at + 2].copy_from_slice(&(*v as i16).to_be_bytes());
                }
            }
        }
        out.x_min
            .push(i16::from_be_bytes([glyf[start + 2], glyf[start + 3]]));
        glyf.resize(glyf.len().next_multiple_of(4), 0);
    }
    out.loca
        .extend_from_slice(&(glyf.len() as u32).to_be_bytes());
    Some(out)
}

/// Append a coordinate step. Returns the glyph flag bits it needs, "short"
/// in bit 0 and "same or positive" in bit 3.
fn put(out: &mut Vec<u8>, d: i32) -> u8 {
    match d {
        0 => 8,
        1..=255 => {
            out.push(d as u8);
            9
        }
        -255..=-1 => {
            out.push(-d as u8);
            1
        }
        _ => {
            out.extend_from_slice(&(d as i16).to_be_bytes());
            0
        }
    }
}

/// One point's step: a flag and one to four bytes.
fn triplet(flag: u8, r: &mut Reader) -> Option<(i32, i32)> {
    let f = (flag & 0x7F) as i32;
    let mut b = || r.u8().map(|b| b as i32);
    let (x, y) = match f {
        0..=9 => (0, ((f & 14) << 7) + b()?),
        10..=19 => ((((f - 10) & 14) << 7) + b()?, 0),
        20..=83 => {
            let (k, v) = (f - 20, b()?);
            (1 + (k & 0x30) + (v >> 4), 1 + ((k & 0x0C) << 2) + (v & 15))
        }
        84..=119 => {
            let k = f - 84;
            (
                1 + ((k / 12) << 8) + b()?,
                1 + (((k % 12) >> 2) << 8) + b()?,
            )
        }
        120..=123 => {
            let (v0, v1, v2) = (b()?, b()?, b()?);
            ((v0 << 4) + (v1 >> 4), ((v1 & 15) << 8) + v2)
        }
        _ => ((b()? << 8) + b()?, (b()? << 8) + b()?),
    };
    let sign = |bit: i32, v: i32| if f >> bit & 1 != 0 { v } else { -v };
    Some(match f {
        0..=9 => (0, sign(0, y)),
        10..=19 => (sign(0, x), 0),
        _ => (sign(0, x), sign(1, y)),
    })
}

/// Undo the `hmtx` transform: side bearings equal to the glyph's `xMin`
/// were left out.
fn rebuild_hmtx(d: &[u8], metrics: usize, x_min: &[i16]) -> Option<Vec<u8>> {
    let mut r = Reader::new(d);
    let flags = r.u8()?;
    if metrics == 0 || metrics > x_min.len() {
        return None;
    }
    let mut advances = Reader::new(r.take(2 * metrics)?);
    let mut out = Vec::with_capacity(2 * (metrics + x_min.len()));
    for (i, x) in x_min.iter().enumerate() {
        let left_out = if i < metrics {
            out.extend_from_slice(advances.take(2)?);
            flags & 1 != 0
        } else {
            flags & 2 != 0
        };
        let lsb = if left_out { *x } else { r.i16()? };
        out.extend_from_slice(&lsb.to_be_bytes());
    }
    Some(out)
}
