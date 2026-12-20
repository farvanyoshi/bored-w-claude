//! VP8L, the lossless WebP bitstream (RFC 9649 §3–§5): transforms
//! (predictor, cross-colour, subtract-green, colour indexing), the colour
//! cache, and LZ77 backward references coded with up to five Huffman codes
//! per group, groups chosen per block by an entropy image.
//!
//! Pixels are `u32` ARGB, as in the specification.

use crate::bits::BitReader;
use crate::{CodecError, Result};

/// Most entries all the Huffman tables of one image may hold together
/// (4 bytes each, so 128 MiB). A legitimate image needs a tiny fraction of
/// this; a hostile one could otherwise describe tens of thousands of groups
/// in a few kilobytes.
const MAX_TABLE_ENTRIES: usize = 32 << 20;

const NUM_LITERAL_CODES: usize = 256;
const NUM_LENGTH_CODES: usize = 24;
const NUM_DISTANCE_CODES: usize = 40;
const CODE_LENGTH_CODES: usize = 19;
const CODE_LENGTH_ORDER: [usize; CODE_LENGTH_CODES] = [
    17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
];

/// Distance codes 1..=120 map to a (dy, dx) neighbourhood; each entry is
/// `dy << 4 | (8 - dx)` (RFC 9649 §4.2.2).
const CODE_TO_PLANE: [u8; 120] = [
    0x18, 0x07, 0x17, 0x19, 0x28, 0x06, 0x27, 0x29, 0x16, 0x1a, 0x26, 0x2a, 0x38, 0x05, 0x37, 0x39,
    0x15, 0x1b, 0x36, 0x3a, 0x25, 0x2b, 0x48, 0x04, 0x47, 0x49, 0x14, 0x1c, 0x35, 0x3b, 0x46, 0x4a,
    0x24, 0x2c, 0x58, 0x45, 0x4b, 0x34, 0x3c, 0x03, 0x57, 0x59, 0x13, 0x1d, 0x56, 0x5a, 0x23, 0x2d,
    0x44, 0x4c, 0x55, 0x5b, 0x33, 0x3d, 0x68, 0x02, 0x67, 0x69, 0x12, 0x1e, 0x66, 0x6a, 0x22, 0x2e,
    0x54, 0x5c, 0x43, 0x4d, 0x65, 0x6b, 0x32, 0x3e, 0x78, 0x01, 0x77, 0x79, 0x53, 0x5d, 0x11, 0x1f,
    0x64, 0x6c, 0x42, 0x4e, 0x76, 0x7a, 0x21, 0x2f, 0x75, 0x7b, 0x31, 0x3f, 0x63, 0x6d, 0x52, 0x5e,
    0x00, 0x74, 0x7c, 0x41, 0x4f, 0x10, 0x20, 0x62, 0x6e, 0x30, 0x73, 0x7d, 0x51, 0x5f, 0x40, 0x72,
    0x7e, 0x61, 0x6f, 0x50, 0x71, 0x7f, 0x60, 0x70,
];

/// The VP8L signature byte.
pub const SIGNATURE: u8 = 0x2f;

/// Width and height from a VP8L header (signature included).
pub fn dimensions(data: &[u8]) -> Result<(u32, u32)> {
    if data.len() < 5 {
        return Err(CodecError::Truncated);
    }
    if data[0] != SIGNATURE {
        return Err(CodecError::Invalid("VP8L signature"));
    }
    let v = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
    if v >> 29 != 0 {
        return Err(CodecError::Unsupported("VP8L version"));
    }
    Ok(((v & 0x3fff) + 1, ((v >> 14) & 0x3fff) + 1))
}

/// Decode a whole VP8L bitstream (header included) to ARGB pixels.
pub fn decode_argb(data: &[u8]) -> Result<(u32, u32, Vec<u32>)> {
    let (w, h) = dimensions(data)?;
    crate::webp::check_size(w, h)?;
    let mut br = BitReader::new(&data[5..]);
    let px = decode_image_stream(&mut br, w as usize, h as usize, true)?;
    Ok((w, h, px))
}

/// Decode the headerless VP8L stream of an `ALPH` chunk; the alpha values
/// are the green channel.
pub fn decode_alpha(data: &[u8], w: u32, h: u32) -> Result<Vec<u8>> {
    let mut br = BitReader::new(data);
    let px = decode_image_stream(&mut br, w as usize, h as usize, true)?;
    Ok(px.iter().map(|&p| (p >> 8) as u8).collect())
}

// ---------------------------------------------------------------------------
// Huffman codes

/// A table-driven prefix code, read least-significant bit first. Entries
/// are `len << 16 | symbol`; root entries for codes longer than `root_bits`
/// are `SUB | sub_bits << 16 | offset` and point into a second-level table.
struct Huffman {
    root_bits: u32,
    table: Vec<u32>,
}

const SUB: u32 = 1 << 31;
const ROOT_BITS: u32 = 8;

fn reverse(code: u32, len: u32) -> u32 {
    code.reverse_bits() >> (32 - len)
}

impl Huffman {
    /// Build from code lengths (0 = unused). Exactly one used symbol gives a
    /// code of zero bits; otherwise the code must be complete.
    fn new(lengths: &[u8]) -> Result<Huffman> {
        let mut counts = [0u32; 16];
        let mut single = None;
        for (s, &l) in lengths.iter().enumerate() {
            if l > 15 {
                return Err(CodecError::Invalid("VP8L code length"));
            }
            if l > 0 {
                counts[l as usize] += 1;
                single = Some(s);
            }
        }
        let used: u32 = counts.iter().sum();
        if used == 0 {
            return Err(CodecError::Invalid("VP8L empty Huffman code"));
        }
        if used == 1 {
            let s = single.unwrap_or(0) as u32;
            return Ok(Huffman {
                root_bits: 0,
                table: vec![s],
            });
        }
        let mut left: i64 = 1;
        for &c in &counts[1..] {
            left = 2 * left - c as i64;
            if left < 0 {
                return Err(CodecError::Invalid("over-subscribed VP8L Huffman code"));
            }
        }
        if left != 0 {
            return Err(CodecError::Invalid("incomplete VP8L Huffman code"));
        }
        let max_len = (1..16).rev().find(|&l| counts[l] > 0).unwrap_or(1) as u32;
        // canonical codes, in symbol order within each length
        let mut next = [0u32; 16];
        let mut code = 0u32;
        for len in 1..16usize {
            next[len] = code;
            code = (code + counts[len]) << 1;
        }
        let codes: Vec<(u32, u32, u32)> = lengths
            .iter()
            .enumerate()
            .filter(|(_, &l)| l > 0)
            .map(|(s, &l)| {
                let c = next[l as usize];
                next[l as usize] += 1;
                (s as u32, l as u32, reverse(c, l as u32))
            })
            .collect();
        let root_bits = max_len.min(ROOT_BITS);
        let mut table = vec![0u32; 1 << root_bits];
        if max_len > ROOT_BITS {
            // the longest code behind each root prefix sizes its subtable
            let mut sub_len = [0u32; 1 << ROOT_BITS];
            for &(_, l, r) in &codes {
                if l > ROOT_BITS {
                    let p = (r & 0xff) as usize;
                    sub_len[p] = sub_len[p].max(l - ROOT_BITS);
                }
            }
            for (p, &sl) in sub_len.iter().enumerate() {
                if sl > 0 {
                    table[p] = SUB | sl << 16 | table.len() as u32;
                    let n = table.len() + (1 << sl);
                    table.resize(n, 0);
                }
            }
        }
        for &(s, l, r) in &codes {
            let entry = l << 16 | s;
            if l <= root_bits {
                let mut i = r as usize;
                while i < 1 << root_bits {
                    table[i] = entry;
                    i += 1 << l;
                }
            } else {
                let root = table[(r & 0xff) as usize];
                let off = (root & 0xffff) as usize;
                let sl = (root >> 16) & 0x7fff;
                let mut i = (r >> ROOT_BITS) as usize;
                while i < 1 << sl {
                    table[off + i] = entry;
                    i += 1 << (l - ROOT_BITS);
                }
            }
        }
        Ok(Huffman { root_bits, table })
    }

    #[inline]
    fn read(&self, br: &mut BitReader) -> u32 {
        br.refill();
        let e = self.table[br.peek(self.root_bits) as usize];
        if e & SUB == 0 {
            br.consume(e >> 16);
            return e & 0xffff;
        }
        let sl = (e >> 16) & 0x7fff;
        let i = (br.peek(ROOT_BITS + sl) >> ROOT_BITS) as usize;
        let e2 = self.table[(e & 0xffff) as usize + i];
        br.consume(e2 >> 16);
        e2 & 0xffff
    }
}

/// Read one Huffman code over an alphabet of `size` symbols (§3.7.2.1).
fn read_code(br: &mut BitReader, size: usize, lengths: &mut Vec<u8>) -> Result<Huffman> {
    lengths.clear();
    lengths.resize(size, 0);
    if br.bits(1) == 1 {
        // simple code: one or two symbols
        let two = br.bits(1) == 1;
        let first_bits = if br.bits(1) == 1 { 8 } else { 1 };
        let s = br.bits(first_bits) as usize;
        if s < size {
            lengths[s] = 1;
        }
        if two {
            let s = br.bits(8) as usize;
            if s < size {
                lengths[s] = 1;
            }
        }
    } else {
        let n = br.bits(4) as usize + 4;
        let mut cl = [0u8; CODE_LENGTH_CODES];
        for &i in &CODE_LENGTH_ORDER[..n] {
            cl[i] = br.bits(3) as u8;
        }
        let cl_code = Huffman::new(&cl)?;
        let mut max_symbol = size;
        if br.bits(1) == 1 {
            let nbits = 2 + 2 * br.bits(3);
            max_symbol = 2 + br.bits(nbits) as usize;
            if max_symbol > size {
                return Err(CodecError::Invalid("VP8L max_symbol"));
            }
        }
        let mut prev = 8u8;
        let mut s = 0;
        while s < size {
            if max_symbol == 0 {
                break;
            }
            max_symbol -= 1;
            let c = cl_code.read(br);
            if c < 16 {
                lengths[s] = c as u8;
                s += 1;
                if c != 0 {
                    prev = c as u8;
                }
            } else {
                let (extra, offset, value) = match c {
                    16 => (2, 3, prev),
                    17 => (3, 3, 0),
                    _ => (7, 11, 0),
                };
                let repeat = br.bits(extra) as usize + offset;
                if s + repeat > size {
                    return Err(CodecError::Invalid("VP8L code length repeat"));
                }
                lengths[s..s + repeat].fill(value);
                s += repeat;
            }
        }
    }
    br.check()?;
    Huffman::new(lengths)
}

/// The five codes of one group: green + length prefixes + cache indices,
/// red, blue, alpha, distance prefixes.
struct Group {
    codes: [Huffman; 5],
}

fn read_group(br: &mut BitReader, cache_size: usize, lengths: &mut Vec<u8>) -> Result<Group> {
    let green = read_code(
        br,
        NUM_LITERAL_CODES + NUM_LENGTH_CODES + cache_size,
        lengths,
    )?;
    let red = read_code(br, NUM_LITERAL_CODES, lengths)?;
    let blue = read_code(br, NUM_LITERAL_CODES, lengths)?;
    let alpha = read_code(br, NUM_LITERAL_CODES, lengths)?;
    let dist = read_code(br, NUM_DISTANCE_CODES, lengths)?;
    Ok(Group {
        codes: [green, red, blue, alpha, dist],
    })
}

// ---------------------------------------------------------------------------
// Image streams

fn sub_size(size: usize, bits: u32) -> usize {
    (size + (1 << bits) - 1) >> bits
}

enum Transform {
    Predictor {
        bits: u32,
        data: Vec<u32>,
        w: usize,
    },
    CrossColor {
        bits: u32,
        data: Vec<u32>,
        w: usize,
    },
    SubtractGreen,
    ColorIndexing {
        bits: u32,
        palette: Vec<u32>,
        w: usize,
    },
}

/// Decode an image stream (§5): with `main`, transforms and a meta prefix
/// code image may come first; sub-images (transform data, the entropy
/// image) have neither.
fn decode_image_stream(br: &mut BitReader, w: usize, h: usize, main: bool) -> Result<Vec<u32>> {
    let mut transforms = Vec::new();
    let mut xsize = w;
    if main {
        let mut seen = 0u8;
        while br.bits(1) == 1 {
            let kind = br.bits(2);
            if seen & (1 << kind) != 0 {
                return Err(CodecError::Invalid("VP8L transform repeated"));
            }
            seen |= 1 << kind;
            let t = match kind {
                0 | 1 => {
                    let bits = br.bits(3) + 2;
                    let data =
                        decode_image_stream(br, sub_size(xsize, bits), sub_size(h, bits), false)?;
                    if kind == 0 {
                        Transform::Predictor {
                            bits,
                            data,
                            w: xsize,
                        }
                    } else {
                        Transform::CrossColor {
                            bits,
                            data,
                            w: xsize,
                        }
                    }
                }
                2 => Transform::SubtractGreen,
                _ => {
                    let n = br.bits(8) as usize + 1;
                    let bits = match n {
                        0..=2 => 3,
                        3..=4 => 2,
                        5..=16 => 1,
                        _ => 0,
                    };
                    let mut palette = decode_image_stream(br, n, 1, false)?;
                    for i in 1..n {
                        palette[i] = add_pixels(palette[i], palette[i - 1]);
                    }
                    palette.resize(256, 0);
                    let t = Transform::ColorIndexing {
                        bits,
                        palette,
                        w: xsize,
                    };
                    xsize = sub_size(xsize, bits);
                    t
                }
            };
            transforms.push(t);
        }
    }
    // colour cache
    let cache_bits = if br.bits(1) == 1 {
        let b = br.bits(4);
        if !(1..=11).contains(&b) {
            return Err(CodecError::Invalid("VP8L colour cache bits"));
        }
        b
    } else {
        0
    };
    let cache_size = if cache_bits > 0 {
        1usize << cache_bits
    } else {
        0
    };
    // meta prefix codes: an entropy image picks a group per block
    let mut meta = None;
    let mut groups = Vec::new();
    let mut lengths = Vec::new();
    if main && br.bits(1) == 1 {
        let bits = br.bits(3) + 2;
        let mw = sub_size(xsize, bits);
        let mut img = decode_image_stream(br, mw, sub_size(h, bits), false)?;
        // Groups are numbered up to 65535 whatever the image's size; only
        // the ones the entropy image uses keep their tables, renumbered
        // densely. The others are still read, to skip their bits.
        let mut map = vec![u32::MAX; 1 << 16];
        let mut used = 0u32;
        let mut max = 0usize;
        for p in img.iter_mut() {
            let g = ((*p >> 8) & 0xffff) as usize;
            max = max.max(g);
            if map[g] == u32::MAX {
                map[g] = used;
                used += 1;
            }
            *p = map[g];
        }
        let mut slots: Vec<Option<Group>> = (0..used).map(|_| None).collect();
        let mut entries = 0usize;
        for &m in &map[..=max] {
            let group = read_group(br, cache_size, &mut lengths)?;
            if m != u32::MAX {
                entries += group.codes.iter().map(|c| c.table.len()).sum::<usize>();
                if entries > MAX_TABLE_ENTRIES {
                    return Err(CodecError::TooLarge);
                }
                slots[m as usize] = Some(group);
            }
        }
        groups = slots.into_iter().flatten().collect();
        meta = Some((bits, mw, img));
    } else {
        groups.push(read_group(br, cache_size, &mut lengths)?);
    }
    let px = decode_pixels(br, xsize, h, &groups, meta.as_ref(), cache_bits)?;
    Ok(apply_transforms(px, h, transforms))
}

/// Length or distance from a prefix symbol plus extra bits (§4.2.2).
#[inline]
fn prefix_value(br: &mut BitReader, sym: u32) -> usize {
    if sym < 4 {
        return sym as usize + 1;
    }
    let extra = (sym - 2) >> 1;
    let offset = (2 + (sym & 1)) << extra;
    (offset + br.bits(extra)) as usize + 1
}

fn plane_distance(w: usize, code: usize) -> usize {
    if code > 120 {
        return code - 120;
    }
    let c = CODE_TO_PLANE[code - 1] as isize;
    let d = (c >> 4) * w as isize + (8 - (c & 0xf));
    d.max(1) as usize
}

fn decode_pixels(
    br: &mut BitReader,
    w: usize,
    h: usize,
    groups: &[Group],
    meta: Option<&(u32, usize, Vec<u32>)>,
    cache_bits: u32,
) -> Result<Vec<u32>> {
    let total = w * h;
    let mut px = vec![0u32; total];
    let mut cache = vec![0u32; if cache_bits > 0 { 1 << cache_bits } else { 0 }];
    let shift = 32 - cache_bits;
    let insert = |cache: &mut [u32], p: u32| {
        if !cache.is_empty() {
            cache[(0x1e35a7bdu32.wrapping_mul(p) >> shift) as usize] = p;
        }
    };
    let (mut x, mut y) = (0usize, 0usize);
    let mut pos = 0usize;
    while pos < total {
        let g = match meta {
            Some((bits, mw, img)) => &groups[img[(y >> bits) * mw + (x >> bits)] as usize],
            None => &groups[0],
        };
        let code = g.codes[0].read(br);
        if code < 256 {
            let r = g.codes[1].read(br);
            let b = g.codes[2].read(br);
            let a = g.codes[3].read(br);
            let p = a << 24 | r << 16 | code << 8 | b;
            px[pos] = p;
            insert(&mut cache, p);
            pos += 1;
            x += 1;
        } else if code < 280 {
            let len = prefix_value(br, code - 256);
            let dsym = g.codes[4].read(br);
            let dist = plane_distance(w, prefix_value(br, dsym));
            if dist > pos || len > total - pos {
                return Err(CodecError::Invalid("VP8L backward reference"));
            }
            for i in pos..pos + len {
                let p = px[i - dist];
                px[i] = p;
                insert(&mut cache, p);
            }
            pos += len;
            x += len;
        } else {
            let key = (code - 280) as usize;
            let p = *cache
                .get(key)
                .ok_or(CodecError::Invalid("VP8L colour cache index"))?;
            px[pos] = p;
            insert(&mut cache, p);
            pos += 1;
            x += 1;
        }
        if x >= w {
            y += x / w;
            x %= w;
            br.check()?;
        }
    }
    br.check()?;
    Ok(px)
}

// ---------------------------------------------------------------------------
// Inverse transforms

#[inline]
fn add_pixels(a: u32, b: u32) -> u32 {
    let ag = (a & 0xff00ff00).wrapping_add(b & 0xff00ff00) & 0xff00ff00;
    let rb = (a & 0x00ff00ff).wrapping_add(b & 0x00ff00ff) & 0x00ff00ff;
    ag | rb
}

#[inline]
fn average2(a: u32, b: u32) -> u32 {
    (((a ^ b) & 0xfefefefe) >> 1) + (a & b)
}

#[inline]
fn channels(p: u32) -> [i32; 4] {
    [
        (p >> 24) as i32,
        ((p >> 16) & 0xff) as i32,
        ((p >> 8) & 0xff) as i32,
        (p & 0xff) as i32,
    ]
}

#[inline]
fn pack(c: [i32; 4]) -> u32 {
    (c[0] as u32) << 24 | (c[1] as u32) << 16 | (c[2] as u32) << 8 | c[3] as u32
}

fn select(t: u32, l: u32, tl: u32) -> u32 {
    let (a, b, c) = (channels(t), channels(l), channels(tl));
    let mut d = 0;
    for i in 0..4 {
        d += (b[i] - c[i]).abs() - (a[i] - c[i]).abs();
    }
    if d <= 0 {
        t
    } else {
        l
    }
}

fn clamp_add_sub_full(a: u32, b: u32, c: u32) -> u32 {
    let (a, b, c) = (channels(a), channels(b), channels(c));
    let mut o = [0; 4];
    for i in 0..4 {
        o[i] = (a[i] + b[i] - c[i]).clamp(0, 255);
    }
    pack(o)
}

fn clamp_add_sub_half(a: u32, b: u32) -> u32 {
    let (a, b) = (channels(a), channels(b));
    let mut o = [0; 4];
    for i in 0..4 {
        // integer division truncates toward zero, as in C
        o[i] = (a[i] + (a[i] - b[i]) / 2).clamp(0, 255);
    }
    pack(o)
}

#[inline]
fn predict(mode: u32, l: u32, t: u32, tr: u32, tl: u32) -> u32 {
    match mode {
        1 => l,
        2 => t,
        3 => tr,
        4 => tl,
        5 => average2(average2(l, tr), t),
        6 => average2(l, tl),
        7 => average2(l, t),
        8 => average2(tl, t),
        9 => average2(t, tr),
        10 => average2(average2(l, tl), average2(t, tr)),
        11 => select(t, l, tl),
        12 => clamp_add_sub_full(l, t, tl),
        13 => clamp_add_sub_half(average2(l, t), tl),
        _ => 0xff000000,
    }
}

fn apply_transforms(mut px: Vec<u32>, h: usize, transforms: Vec<Transform>) -> Vec<u32> {
    for t in transforms.into_iter().rev() {
        match t {
            Transform::Predictor { bits, data, w } => {
                let bw = sub_size(w, bits);
                for y in 0..h {
                    for x in 0..w {
                        let i = y * w + x;
                        let pred = if y == 0 {
                            if x == 0 {
                                0xff000000
                            } else {
                                px[i - 1]
                            }
                        } else if x == 0 {
                            px[i - w]
                        } else {
                            let mode = (data[(y >> bits) * bw + (x >> bits)] >> 8) & 0xf;
                            predict(mode, px[i - 1], px[i - w], px[i - w + 1], px[i - w - 1])
                        };
                        px[i] = add_pixels(px[i], pred);
                    }
                }
            }
            Transform::CrossColor { bits, data, w } => {
                let bw = sub_size(w, bits);
                for y in 0..h {
                    for x in 0..w {
                        let m = data[(y >> bits) * bw + (x >> bits)];
                        let (g2r, g2b, r2b) =
                            (m as u8 as i8, (m >> 8) as u8 as i8, (m >> 16) as u8 as i8);
                        let p = px[y * w + x];
                        let g = (p >> 8) as u8 as i8;
                        let delta = |t: i8, c: i8| ((t as i32 * c as i32) >> 5) as u32;
                        let r = ((p >> 16) & 0xff).wrapping_add(delta(g2r, g)) & 0xff;
                        let b = (p & 0xff)
                            .wrapping_add(delta(g2b, g))
                            .wrapping_add(delta(r2b, r as u8 as i8))
                            & 0xff;
                        px[y * w + x] = (p & 0xff00ff00) | r << 16 | b;
                    }
                }
            }
            Transform::SubtractGreen => {
                for p in px.iter_mut() {
                    let g = (*p >> 8) & 0xff;
                    *p = (*p & 0xff00ff00) | (((*p >> 16) + g) & 0xff) << 16 | ((*p + g) & 0xff);
                }
            }
            Transform::ColorIndexing { bits, palette, w } => {
                let pw = sub_size(w, bits);
                let bpp = 8 >> bits;
                let mask = (1u32 << bpp) - 1;
                let xmask = (1usize << bits) - 1;
                let mut out = vec![0u32; w * h];
                for y in 0..h {
                    for x in 0..w {
                        let packed = (px[y * pw + (x >> bits)] >> 8) & 0xff;
                        let idx = (packed >> ((x & xmask) as u32 * bpp)) & mask;
                        out[y * w + x] = palette[idx as usize];
                    }
                }
                px = out;
            }
        }
    }
    px
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn huffman_tables_decode_canonical_codes() {
        // lengths 1,2,3,3: codes 0, 10, 110, 111 (MSB first)
        let h = Huffman::new(&[1, 2, 3, 3]).unwrap();
        // LSB-first stream: symbol 3 (111), symbol 0 (0), symbol 2 (110 -> bits 1,1,0)
        let bits: u32 = 0b111 | 0b0 << 3 | 0b011 << 4;
        let data = bits.to_le_bytes();
        let mut br = BitReader::new(&data);
        assert_eq!(h.read(&mut br), 3);
        assert_eq!(h.read(&mut br), 0);
        assert_eq!(h.read(&mut br), 2);
        assert!(Huffman::new(&[1, 2, 3]).is_err(), "incomplete");
        assert!(Huffman::new(&[1, 1, 1]).is_err(), "over-subscribed");
        assert!(Huffman::new(&[0, 0]).is_err(), "empty");
        let one = Huffman::new(&[0, 0, 5]).unwrap();
        let mut br = BitReader::new(&[]);
        assert_eq!(one.read(&mut br), 2);
    }

    /// A one-symbol simple code: 4 bits, or 11 for an 8-bit symbol.
    fn simple(w: &mut crate::bits::BitWriter, sym: u32) {
        w.write(1, 1);
        w.write(0, 1);
        if sym < 2 {
            w.write(0, 1);
            w.write(sym, 1);
        } else {
            w.write(1, 1);
            w.write(sym, 8);
        }
    }

    fn header(w: &mut crate::bits::BitWriter, width: u32, height: u32) {
        w.write(SIGNATURE as u32, 8);
        w.write(width - 1, 14);
        w.write(height - 1, 14);
        w.write(1, 1);
        w.write(0, 3);
    }

    #[test]
    fn hand_written_streams() {
        // 2x1, no transforms, no cache, one group: every code has one
        // symbol, so the pixels take no bits: ARGB 0x40302010
        let mut w = crate::bits::BitWriter::new();
        header(&mut w, 2, 1);
        w.write(0, 1); // no transform
        w.write(0, 1); // no cache
        w.write(0, 1); // no meta codes
        for s in [0x20, 0x30, 0x10, 0x40, 0] {
            simple(&mut w, s);
        }
        let (_, _, px) = decode_argb(&w.finish()).unwrap();
        assert_eq!(px, vec![0x40302010; 2]);
    }

    #[test]
    fn unused_groups_are_read_but_not_kept() {
        // The entropy image's single pixel names group 65535, so 65536
        // groups follow (20 bits each); only the last keeps tables.
        let mut w = crate::bits::BitWriter::new();
        header(&mut w, 1, 1);
        w.write(0, 1); // no transform
        w.write(0, 1); // no cache
        w.write(1, 1); // meta codes
        w.write(0, 3); // block bits 2
        w.write(0, 1); // entropy image: no cache
        for s in [0xff, 0xff, 0, 0, 0] {
            simple(&mut w, s); // green 0xff, red 0xff: group 0xffff
        }
        for g in 0..=0xffffu32 {
            let green = if g == 0xffff { 7 } else { 0 };
            for s in [green, 0, 0, 0, 0] {
                simple(&mut w, s);
            }
        }
        let data = w.finish();
        let t = std::time::Instant::now();
        let (_, _, px) = decode_argb(&data).unwrap();
        assert_eq!(px, vec![0x0000_0700]);
        eprintln!("{} bytes, 65536 groups: {:?}", data.len(), t.elapsed());
        // cut short, it fails cleanly
        assert!(decode_argb(&data[..data.len() / 2]).is_err());
    }

    #[test]
    fn long_codes_use_second_level_tables() {
        // 2^k symbols of growing length: 1, 2, ..., 14, 15, 15
        let mut lengths: Vec<u8> = (1..=15).collect();
        lengths.push(15);
        let h = Huffman::new(&lengths).unwrap();
        // symbol 15 is all ones, 15 bits
        let data = 0x7fffu32.to_le_bytes();
        let mut br = BitReader::new(&data);
        assert_eq!(h.read(&mut br), 15);
        // symbol 9: nine 1-bits then a 0
        let data = 0x1ffu32.to_le_bytes();
        let mut br = BitReader::new(&data);
        assert_eq!(h.read(&mut br), 9);
    }
}
