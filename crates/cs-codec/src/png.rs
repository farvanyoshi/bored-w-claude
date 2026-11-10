//! PNG decoder and encoder (ISO/IEC 15948).
//!
//! The decoder handles every color type (gray, RGB, palette, gray+alpha,
//! RGBA), bit depths 1–16, `tRNS` transparency and Adam7 interlacing, and
//! always produces RGBA8. The encoder writes 8-bit RGB or RGBA with per-row
//! adaptive filtering.

use crate::crc32::Crc32;
use crate::{zlib, CodecError, Result, RgbaImage};

const SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
const MAX_PIXELS: u64 = 1 << 28;

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// Image dimensions without decoding pixels.
pub fn dimensions(data: &[u8]) -> Result<(u32, u32)> {
    if data.len() < 24 || data[..8] != SIGNATURE || &data[12..16] != b"IHDR" {
        return Err(CodecError::Invalid("not a PNG"));
    }
    Ok((be32(&data[16..20]), be32(&data[20..24])))
}

pub fn is_png(data: &[u8]) -> bool {
    data.len() >= 8 && data[..8] == SIGNATURE
}

struct Header {
    width: u32,
    height: u32,
    depth: u8,
    color: u8,
    interlace: u8,
}

impl Header {
    fn channels(&self) -> usize {
        match self.color {
            0 | 3 => 1,
            2 => 3,
            4 => 2,
            6 => 4,
            _ => 0,
        }
    }
    fn bits_per_pixel(&self) -> usize {
        self.channels() * self.depth as usize
    }
}

pub fn decode(data: &[u8]) -> Result<RgbaImage> {
    if !is_png(data) {
        return Err(CodecError::Invalid("not a PNG"));
    }
    let mut pos = 8;
    let mut header: Option<Header> = None;
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut trns: Vec<u8> = Vec::new();
    let mut idat: Vec<u8> = Vec::new();
    while pos + 8 <= data.len() {
        let len = be32(&data[pos..]) as usize;
        let ty = &data[pos + 4..pos + 8];
        let body_start = pos + 8;
        if body_start + len > data.len() {
            // Tolerate a truncated final IDAT like browsers do.
            if ty == b"IDAT" {
                idat.extend_from_slice(&data[body_start..]);
            }
            break;
        }
        let body = &data[body_start..body_start + len];
        match ty {
            b"IHDR" => {
                if len < 13 {
                    return Err(CodecError::Invalid("IHDR"));
                }
                let h = Header {
                    width: be32(&body[0..]),
                    height: be32(&body[4..]),
                    depth: body[8],
                    color: body[9],
                    interlace: body[12],
                };
                if h.channels() == 0 {
                    return Err(CodecError::Invalid("color type"));
                }
                let ok_depth = match h.color {
                    0 => matches!(h.depth, 1 | 2 | 4 | 8 | 16),
                    3 => matches!(h.depth, 1 | 2 | 4 | 8),
                    _ => matches!(h.depth, 8 | 16),
                };
                if !ok_depth {
                    return Err(CodecError::Invalid("bit depth"));
                }
                if h.width == 0 || h.height == 0 || (h.width as u64 * h.height as u64) > MAX_PIXELS
                {
                    return Err(CodecError::TooLarge);
                }
                if body[10] != 0 || body[11] != 0 || h.interlace > 1 {
                    return Err(CodecError::Unsupported(
                        "PNG compression/filter/interlace method",
                    ));
                }
                header = Some(h);
            }
            b"PLTE" => {
                palette = body.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect();
            }
            b"tRNS" => trns = body.to_vec(),
            b"IDAT" => idat.extend_from_slice(body),
            b"IEND" => break,
            _ => {}
        }
        pos = body_start + len + 4; // skip CRC (not verified: be lenient)
    }
    let h = header.ok_or(CodecError::Invalid("missing IHDR"))?;
    if h.color == 3 && palette.is_empty() {
        return Err(CodecError::Invalid("missing PLTE"));
    }
    let expected = raw_size(&h);
    let raw = zlib::decompress_limit(&idat, expected + 1024).or_else(|e| match e {
        // Accept streams whose checksum/trailer is damaged if data is all there.
        CodecError::Truncated | CodecError::Invalid(_) => {
            crate::inflate::decompress_partial(idat.get(2..).unwrap_or(&[]), expected + 1024)
                .map(|(v, _)| v)
        }
        other => Err(other),
    })?;
    let mut out = RgbaImage {
        width: h.width,
        height: h.height,
        data: vec![0; (h.width * h.height * 4) as usize],
    };
    let passes: &[(u32, u32, u32, u32)] = if h.interlace == 1 {
        &[
            (0, 0, 8, 8),
            (4, 0, 8, 8),
            (0, 4, 4, 8),
            (2, 0, 4, 4),
            (0, 2, 2, 4),
            (1, 0, 2, 2),
            (0, 1, 1, 2),
        ]
    } else {
        &[(0, 0, 1, 1)]
    };
    let bpp = h.bits_per_pixel();
    let fbpp = bpp.div_ceil(8).max(1);
    let mut offset = 0usize;
    for &(x0, y0, dx, dy) in passes {
        if x0 >= h.width || y0 >= h.height {
            continue;
        }
        let pw = (h.width - x0).div_ceil(dx);
        let ph = (h.height - y0).div_ceil(dy);
        let row_bytes = (pw as usize * bpp).div_ceil(8);
        let mut prev = vec![0u8; row_bytes];
        let mut cur = vec![0u8; row_bytes];
        for py in 0..ph {
            if offset + 1 + row_bytes > raw.len() {
                return Ok(out); // truncated image data: keep what we have
            }
            let ft = raw[offset];
            cur.copy_from_slice(&raw[offset + 1..offset + 1 + row_bytes]);
            offset += 1 + row_bytes;
            unfilter(ft, &mut cur, &prev, fbpp)?;
            let y = y0 + py * dy;
            for px in 0..pw {
                let x = x0 + px * dx;
                let rgba = pixel(&h, &cur, px as usize, &palette, &trns);
                let i = ((y * h.width + x) * 4) as usize;
                out.data[i..i + 4].copy_from_slice(&rgba);
            }
            std::mem::swap(&mut prev, &mut cur);
        }
    }
    Ok(out)
}

fn raw_size(h: &Header) -> usize {
    let bpp = h.bits_per_pixel();
    if h.interlace == 0 {
        h.height as usize * (1 + (h.width as usize * bpp).div_ceil(8))
    } else {
        let mut total = 0;
        for &(x0, y0, dx, dy) in &[
            (0, 0, 8, 8),
            (4, 0, 8, 8),
            (0, 4, 4, 8),
            (2, 0, 4, 4),
            (0, 2, 2, 4),
            (1, 0, 2, 2),
            (0, 1, 1, 2),
        ] {
            if x0 >= h.width || y0 >= h.height {
                continue;
            }
            let pw = (h.width - x0).div_ceil(dx) as usize;
            let ph = (h.height - y0).div_ceil(dy) as usize;
            total += ph * (1 + (pw * bpp).div_ceil(8));
        }
        total
    }
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = a as i16 + b as i16 - c as i16;
    let pa = (p - a as i16).abs();
    let pb = (p - b as i16).abs();
    let pc = (p - c as i16).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

fn unfilter(ft: u8, cur: &mut [u8], prev: &[u8], bpp: usize) -> Result<()> {
    match ft {
        0 => {}
        1 => {
            for i in bpp..cur.len() {
                cur[i] = cur[i].wrapping_add(cur[i - bpp]);
            }
        }
        2 => {
            for i in 0..cur.len() {
                cur[i] = cur[i].wrapping_add(prev[i]);
            }
        }
        3 => {
            for i in 0..cur.len() {
                let left = if i >= bpp { cur[i - bpp] as u16 } else { 0 };
                cur[i] = cur[i].wrapping_add(((left + prev[i] as u16) / 2) as u8);
            }
        }
        4 => {
            for i in 0..cur.len() {
                let (a, c) = if i >= bpp {
                    (cur[i - bpp], prev[i - bpp])
                } else {
                    (0, 0)
                };
                cur[i] = cur[i].wrapping_add(paeth(a, prev[i], c));
            }
        }
        _ => return Err(CodecError::Invalid("filter type")),
    }
    Ok(())
}

#[inline]
fn sample(row: &[u8], index: usize, depth: u8) -> u16 {
    match depth {
        8 => row[index] as u16,
        16 => u16::from_be_bytes([row[index * 2], row[index * 2 + 1]]),
        d => {
            let bit = index * d as usize;
            let byte = row[bit / 8];
            let shift = 8 - d as usize - (bit % 8);
            ((byte >> shift) & ((1u8 << d) - 1)) as u16
        }
    }
}

fn to8(v: u16, depth: u8) -> u8 {
    match depth {
        8 => v as u8,
        16 => (v >> 8) as u8,
        d => (v as u32 * 255 / ((1u32 << d) - 1)) as u8,
    }
}

fn pixel(h: &Header, row: &[u8], x: usize, palette: &[[u8; 3]], trns: &[u8]) -> [u8; 4] {
    let d = h.depth;
    match h.color {
        0 => {
            let v = sample(row, x, d);
            let g = to8(v, d);
            let a = if trns.len() >= 2 && u16::from_be_bytes([trns[0], trns[1]]) == v {
                0
            } else {
                255
            };
            [g, g, g, a]
        }
        2 => {
            let (r, g, b) = (
                sample(row, x * 3, d),
                sample(row, x * 3 + 1, d),
                sample(row, x * 3 + 2, d),
            );
            let a = if trns.len() >= 6
                && u16::from_be_bytes([trns[0], trns[1]]) == r
                && u16::from_be_bytes([trns[2], trns[3]]) == g
                && u16::from_be_bytes([trns[4], trns[5]]) == b
            {
                0
            } else {
                255
            };
            [to8(r, d), to8(g, d), to8(b, d), a]
        }
        3 => {
            let i = sample(row, x, d) as usize;
            let c = palette.get(i).copied().unwrap_or([0, 0, 0]);
            [c[0], c[1], c[2], trns.get(i).copied().unwrap_or(255)]
        }
        4 => {
            let g = to8(sample(row, x * 2, d), d);
            [g, g, g, to8(sample(row, x * 2 + 1, d), d)]
        }
        _ => {
            let s = |k| to8(sample(row, x * 4 + k, d), d);
            [s(0), s(1), s(2), s(3)]
        }
    }
}

/// Row filter selection for the encoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterStrategy {
    /// No filtering (fastest, worst compression for photos).
    None,
    /// Try Sub and Up per row.
    Fast,
    /// Try all five filters per row (minimum sum of absolute differences).
    Adaptive,
}

#[derive(Clone, Copy, Debug)]
pub struct EncodeOptions {
    /// DEFLATE level 0–9.
    pub level: u8,
    pub filter: FilterStrategy,
    /// Keep the alpha channel (color type 6); otherwise write RGB.
    pub alpha: bool,
}

impl Default for EncodeOptions {
    fn default() -> Self {
        EncodeOptions {
            level: 6,
            filter: FilterStrategy::Adaptive,
            alpha: true,
        }
    }
}

fn write_chunk(out: &mut Vec<u8>, ty: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(ty);
    out.extend_from_slice(body);
    let mut crc = Crc32::new();
    crc.update(ty);
    crc.update(body);
    out.extend_from_slice(&crc.finish().to_be_bytes());
}

/// Encode tightly packed RGBA8 pixels as a PNG file.
pub fn encode_rgba(width: u32, height: u32, rgba: &[u8], opts: EncodeOptions) -> Vec<u8> {
    assert_eq!(
        rgba.len(),
        width as usize * height as usize * 4,
        "pixel buffer size"
    );
    let ch = if opts.alpha { 4 } else { 3 };
    let row_len = width as usize * ch;
    let mut filtered = Vec::with_capacity((row_len + 1) * height as usize);
    let mut prev = vec![0u8; row_len];
    let mut cur = vec![0u8; row_len];
    let mut cand = vec![0u8; row_len];
    let mut best = vec![0u8; row_len];
    for y in 0..height as usize {
        let src = &rgba[y * width as usize * 4..][..width as usize * 4];
        if opts.alpha {
            cur.copy_from_slice(src);
        } else {
            for (d, s) in cur.chunks_exact_mut(3).zip(src.chunks_exact(4)) {
                d.copy_from_slice(&s[..3]);
            }
        }
        let filters: &[u8] = match opts.filter {
            FilterStrategy::None => &[0],
            FilterStrategy::Fast => &[1, 2],
            FilterStrategy::Adaptive => &[0, 1, 2, 3, 4],
        };
        let mut best_score = u64::MAX;
        let mut best_ft = 0u8;
        for &ft in filters {
            apply_filter(ft, &cur, &prev, ch, &mut cand);
            let score: u64 = if filters.len() == 1 {
                0
            } else {
                cand.iter().map(|&b| (b as i8).unsigned_abs() as u64).sum()
            };
            if score < best_score {
                best_score = score;
                best_ft = ft;
                std::mem::swap(&mut best, &mut cand);
            }
        }
        filtered.push(best_ft);
        filtered.extend_from_slice(&best);
        std::mem::swap(&mut prev, &mut cur);
    }
    let mut out = Vec::with_capacity(filtered.len() / 2 + 64);
    out.extend_from_slice(&SIGNATURE);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, if opts.alpha { 6 } else { 2 }, 0, 0, 0]);
    write_chunk(&mut out, b"IHDR", &ihdr);
    write_chunk(&mut out, b"IDAT", &zlib::compress(&filtered, opts.level));
    write_chunk(&mut out, b"IEND", &[]);
    out
}

fn apply_filter(ft: u8, cur: &[u8], prev: &[u8], bpp: usize, out: &mut [u8]) {
    match ft {
        0 => out.copy_from_slice(cur),
        1 => {
            out[..bpp].copy_from_slice(&cur[..bpp]);
            for i in bpp..cur.len() {
                out[i] = cur[i].wrapping_sub(cur[i - bpp]);
            }
        }
        2 => {
            for i in 0..cur.len() {
                out[i] = cur[i].wrapping_sub(prev[i]);
            }
        }
        3 => {
            for i in 0..cur.len() {
                let left = if i >= bpp { cur[i - bpp] as u16 } else { 0 };
                out[i] = cur[i].wrapping_sub(((left + prev[i] as u16) / 2) as u8);
            }
        }
        _ => {
            for i in 0..cur.len() {
                let (a, c) = if i >= bpp {
                    (cur[i - bpp], prev[i - bpp])
                } else {
                    (0, 0)
                };
                out[i] = cur[i].wrapping_sub(paeth(a, prev[i], c));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient(w: u32, h: u32) -> Vec<u8> {
        let mut v = Vec::new();
        for y in 0..h {
            for x in 0..w {
                v.extend_from_slice(&[
                    (x * 255 / w.max(1)) as u8,
                    (y * 255 / h.max(1)) as u8,
                    ((x ^ y) & 255) as u8,
                    255,
                ]);
            }
        }
        v
    }

    #[test]
    fn roundtrip_rgb_and_rgba() {
        for (w, h) in [(1, 1), (7, 3), (64, 33), (300, 20)] {
            let px = gradient(w, h);
            for filter in [
                FilterStrategy::None,
                FilterStrategy::Fast,
                FilterStrategy::Adaptive,
            ] {
                for alpha in [false, true] {
                    let png = encode_rgba(
                        w,
                        h,
                        &px,
                        EncodeOptions {
                            level: 6,
                            filter,
                            alpha,
                        },
                    );
                    assert_eq!(dimensions(&png).unwrap(), (w, h));
                    let img = decode(&png).unwrap();
                    assert_eq!(img.data, px);
                }
            }
        }
    }
}
