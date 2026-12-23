//! VP8, the lossy WebP bitstream (RFC 6386, key frames only): the boolean
//! entropy decoder, frame and segment headers, intra prediction (16×16,
//! 4×4 and chroma), coefficient tokens, the inverse DCT and WHT, the normal
//! and simple loop filters, and YUV 4:2:0 → RGB with the same "fancy"
//! (bilinear) chroma upsampling libwebp uses, so output matches `dwebp`.
//!
//! The parts VP8 video shares (the boolean decoder, tokens, transforms and
//! intra prediction) are public for `cs-media`.

use super::tables::{AC_QUANT, BMODE_PROBS, COEFF_PROBS, COEFF_UPDATE_PROBS, DC_QUANT};
use crate::{CodecError, Result};

// Prediction modes, numbered as in libwebp (which the 4×4 mode probability
// table is indexed by). The 16×16 and chroma modes reuse the first four.
const B_DC: u8 = 0;
const B_TM: u8 = 1;
const B_VE: u8 = 2;
const B_HE: u8 = 3;
const B_RD: u8 = 4;
const B_VR: u8 = 5;
const B_LD: u8 = 6;
const B_VL: u8 = 7;
const B_HD: u8 = 8;
const B_HU: u8 = 9;

pub const BANDS: [usize; 17] = [0, 1, 2, 3, 6, 4, 5, 6, 6, 6, 6, 6, 6, 6, 6, 7, 0];
pub const ZIGZAG: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];
pub const CAT3: &[u8] = &[173, 148, 140];
pub const CAT4: &[u8] = &[176, 155, 140, 135];
pub const CAT5: &[u8] = &[180, 157, 141, 134, 130];
pub const CAT6: &[u8] = &[254, 254, 243, 230, 196, 177, 153, 140, 133, 130, 129];

// ---------------------------------------------------------------------------
// Boolean decoder (RFC 6386 §7)

pub struct BoolDecoder<'a> {
    data: &'a [u8],
    pos: usize,
    /// The next bits of the stream, most significant first.
    value: u64,
    /// Bits in `value` past the 8 being compared; negative: refill.
    count: i32,
    range: u32,
}

impl<'a> BoolDecoder<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        let mut d = BoolDecoder {
            data,
            pos: 0,
            value: 0,
            count: -8,
            range: 255,
        };
        d.fill();
        d
    }

    fn fill(&mut self) {
        let mut shift = 64 - 8 - (self.count + 8);
        if let Some(next) = self.data.get(self.pos..).and_then(|d| d.first_chunk::<8>()) {
            let bits = (shift & !7) + 8;
            let v = u64::from_be_bytes(*next) >> (64 - bits);
            self.value |= v << (shift & 7);
            self.count += bits;
            self.pos += (bits >> 3) as usize;
            return;
        }
        while shift >= 0 {
            let Some(&b) = self.data.get(self.pos) else {
                // past the end the stream reads as zeros
                self.count += 0x4000;
                return;
            };
            self.count += 8;
            self.value |= (b as u64) << shift;
            self.pos += 1;
            shift -= 8;
        }
    }

    /// Whether more was read than there is.
    pub fn overrun(&self) -> bool {
        self.count > 64 && self.count < 0x4000
    }

    #[inline]
    pub fn bool(&mut self, prob: u8) -> bool {
        let split = 1 + (((self.range - 1) * prob as u32) >> 8);
        if self.count < 0 {
            self.fill();
        }
        let big = (split as u64) << 56;
        let bit = if self.value >= big {
            self.range -= split;
            self.value -= big;
            true
        } else {
            self.range = split;
            false
        };
        let shift = (self.range as u8).leading_zeros();
        self.range <<= shift;
        self.value <<= shift;
        self.count -= shift as i32;
        bit
    }

    pub fn literal(&mut self, n: u32) -> u32 {
        let mut v = 0;
        for _ in 0..n {
            v = v << 1 | self.bool(128) as u32;
        }
        v
    }

    pub fn signed(&mut self, n: u32) -> i32 {
        let v = self.literal(n) as i32;
        if self.bool(128) {
            -v
        } else {
            v
        }
    }

    pub fn flag_then_signed(&mut self, n: u32) -> i32 {
        if self.bool(128) {
            self.signed(n)
        } else {
            0
        }
    }
}

// ---------------------------------------------------------------------------
// Headers

/// Width and height from a VP8 key frame header.
pub fn dimensions(data: &[u8]) -> Result<(u32, u32)> {
    if data.len() < 10 {
        return Err(CodecError::Truncated);
    }
    let tag = data[0] as u32 | (data[1] as u32) << 8 | (data[2] as u32) << 16;
    if tag & 1 != 0 {
        return Err(CodecError::Unsupported("VP8 inter frame"));
    }
    if (tag >> 1) & 7 > 3 {
        return Err(CodecError::Invalid("VP8 profile"));
    }
    if (tag >> 4) & 1 == 0 {
        return Err(CodecError::Unsupported("VP8 frame not shown"));
    }
    if data[3..6] != [0x9d, 0x01, 0x2a] {
        return Err(CodecError::Invalid("VP8 start code"));
    }
    let w = (u16::from_le_bytes([data[6], data[7]]) & 0x3fff) as u32;
    let h = (u16::from_le_bytes([data[8], data[9]]) & 0x3fff) as u32;
    Ok((w, h))
}

#[derive(Clone, Copy, Default)]
struct Quant {
    y1: [i32; 2],
    y2: [i32; 2],
    uv: [i32; 2],
}

#[derive(Clone, Copy, Default)]
struct FilterParams {
    limit: i32,
    ilevel: i32,
    hev_thresh: i32,
}

/// What each macroblock leaves for the loop filter.
#[derive(Clone, Copy, Default)]
struct MbInfo {
    segment: u8,
    i4x4: bool,
    nonzero: bool,
}

/// A decoded frame: Y, U and V planes padded to whole macroblocks.
pub struct Yuv {
    pub width: u32,
    pub height: u32,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    y_stride: usize,
    uv_stride: usize,
}

/// Non-zero flags of the blocks next to the current macroblock.
#[derive(Clone, Copy, Default)]
struct Nz {
    y: [bool; 4],
    u: [bool; 2],
    v: [bool; 2],
    dc: bool,
}

/// Decode a VP8 key frame (the payload of a `VP8 ` chunk).
pub fn decode(data: &[u8]) -> Result<Yuv> {
    let (w, h) = dimensions(data)?;
    if w == 0 || h == 0 {
        return Err(CodecError::Invalid("VP8 empty frame"));
    }
    super::check_size(w, h)?;
    let tag = data[0] as usize | (data[1] as usize) << 8 | (data[2] as usize) << 16;
    let first_len = tag >> 5;
    let rest = &data[10..];
    if first_len > rest.len() {
        return Err(CodecError::Truncated);
    }
    let mut br = BoolDecoder::new(&rest[..first_len]);
    let after = &rest[first_len..];

    let _colorspace = br.bool(128);
    let _clamp = br.bool(128);
    // segments (§9.3)
    let use_segment = br.bool(128);
    let mut update_map = false;
    let mut absolute = true;
    let mut seg_quant = [0i32; 4];
    let mut seg_filter = [0i32; 4];
    let mut seg_probs = [255u8; 3];
    if use_segment {
        update_map = br.bool(128);
        if br.bool(128) {
            absolute = br.bool(128);
            for q in seg_quant.iter_mut() {
                *q = br.flag_then_signed(7);
            }
            for f in seg_filter.iter_mut() {
                *f = br.flag_then_signed(6);
            }
        }
        if update_map {
            for p in seg_probs.iter_mut() {
                *p = if br.bool(128) {
                    br.literal(8) as u8
                } else {
                    255
                };
            }
        }
    }
    // loop filter (§9.4)
    let simple = br.bool(128);
    let level = br.literal(6) as i32;
    let sharpness = br.literal(3) as i32;
    let mut ref_delta = [0i32; 4];
    let mut mode_delta = [0i32; 4];
    let use_lf_delta = br.bool(128);
    if use_lf_delta && br.bool(128) {
        for d in ref_delta.iter_mut().chain(mode_delta.iter_mut()) {
            if br.bool(128) {
                *d = br.signed(6);
            }
        }
    }
    // partitions (§9.5)
    let num_parts = 1usize << br.literal(2);
    let sizes_len = 3 * (num_parts - 1);
    if after.len() < sizes_len {
        return Err(CodecError::Truncated);
    }
    let mut parts = Vec::with_capacity(num_parts);
    let mut start = sizes_len;
    for p in 0..num_parts {
        let end = if p + 1 < num_parts {
            let s = &after[3 * p..3 * p + 3];
            let size = s[0] as usize | (s[1] as usize) << 8 | (s[2] as usize) << 16;
            (start + size).min(after.len())
        } else {
            after.len()
        };
        parts.push(BoolDecoder::new(&after[start..end]));
        start = end;
    }
    // quantizers (§9.6)
    let base_q = br.literal(7) as i32;
    let dy1_dc = br.flag_then_signed(4);
    let dy2_dc = br.flag_then_signed(4);
    let dy2_ac = br.flag_then_signed(4);
    let duv_dc = br.flag_then_signed(4);
    let duv_ac = br.flag_then_signed(4);
    let mut quant = [Quant::default(); 4];
    for (s, m) in quant.iter_mut().enumerate() {
        let q = if use_segment {
            seg_quant[s] + if absolute { 0 } else { base_q }
        } else {
            base_q
        };
        let at = |d: i32, max: i32| (q + d).clamp(0, max) as usize;
        m.y1 = [
            DC_QUANT[at(dy1_dc, 127)] as i32,
            AC_QUANT[at(0, 127)] as i32,
        ];
        m.y2 = [
            DC_QUANT[at(dy2_dc, 127)] as i32 * 2,
            ((AC_QUANT[at(dy2_ac, 127)] as i32 * 101581) >> 16).max(8),
        ];
        m.uv = [
            DC_QUANT[at(duv_dc, 117)] as i32,
            AC_QUANT[at(duv_ac, 127)] as i32,
        ];
    }
    let _refresh_probs = br.bool(128);
    // coefficient probabilities (§13.4)
    let mut probs = COEFF_PROBS;
    for (p, &u) in probs.iter_mut().zip(COEFF_UPDATE_PROBS.iter()) {
        if br.bool(u) {
            *p = br.literal(8) as u8;
        }
    }
    let skip_prob = if br.bool(128) {
        Some(br.literal(8) as u8)
    } else {
        None
    };

    // filter strength per segment and mode (as libwebp computes it)
    let filter_type = if level == 0 {
        0
    } else if simple {
        1
    } else {
        2
    };
    let mut fparams = [[FilterParams::default(); 2]; 4];
    for (s, row) in fparams.iter_mut().enumerate() {
        let mut base = level;
        if use_segment {
            base = seg_filter[s] + if absolute { 0 } else { level };
        }
        for (i4x4, f) in row.iter_mut().enumerate() {
            let mut l = base;
            if use_lf_delta {
                l += ref_delta[0];
                if i4x4 == 1 {
                    l += mode_delta[0];
                }
            }
            let l = l.clamp(0, 63);
            if l > 0 {
                let mut il = l;
                if sharpness > 0 {
                    il >>= if sharpness > 4 { 2 } else { 1 };
                    il = il.min(9 - sharpness);
                }
                let il = il.max(1);
                *f = FilterParams {
                    limit: 2 * l + il,
                    ilevel: il,
                    hev_thresh: if l >= 40 {
                        2
                    } else if l >= 15 {
                        1
                    } else {
                        0
                    },
                };
            }
        }
    }

    let mb_w = (w as usize).div_ceil(16);
    let mb_h = (h as usize).div_ceil(16);
    let y_stride = mb_w * 16;
    let uv_stride = mb_w * 8;
    let mut out = Yuv {
        width: w,
        height: h,
        y: vec![0; y_stride * mb_h * 16],
        u: vec![0; uv_stride * mb_h * 8],
        v: vec![0; uv_stride * mb_h * 8],
        y_stride,
        uv_stride,
    };
    let mut info = vec![MbInfo::default(); mb_w * mb_h];
    let mut intra_t = vec![B_DC; 4 * mb_w];
    let mut top_nz = vec![Nz::default(); mb_w];
    let mut ws = Workspace::new();
    let mut coeffs = [0i16; 384];

    for mb_y in 0..mb_h {
        let mut intra_l = [B_DC; 4];
        let mut left_nz = Nz::default();
        let tokens = &mut parts[mb_y & (num_parts - 1)];
        for mb_x in 0..mb_w {
            // modes, from the first partition (§11)
            let segment = if update_map {
                if !br.bool(seg_probs[0]) {
                    br.bool(seg_probs[1]) as u8
                } else {
                    2 + br.bool(seg_probs[2]) as u8
                }
            } else {
                0
            };
            let skip = match skip_prob {
                Some(p) => br.bool(p),
                None => false,
            };
            let i4x4 = !br.bool(145);
            let mut imodes = [B_DC; 16];
            let top = &mut intra_t[4 * mb_x..4 * mb_x + 4];
            if !i4x4 {
                let ymode = if br.bool(156) {
                    if br.bool(128) {
                        B_TM
                    } else {
                        B_HE
                    }
                } else if br.bool(163) {
                    B_VE
                } else {
                    B_DC
                };
                imodes[0] = ymode;
                top.fill(ymode);
                intra_l.fill(ymode);
            } else {
                for y in 0..4 {
                    let mut ymode = intra_l[y];
                    for x in 0..4 {
                        let base = (top[x] as usize * 10 + ymode as usize) * 9;
                        ymode = read_bmode(&mut br, &BMODE_PROBS[base..base + 9]);
                        top[x] = ymode;
                    }
                    imodes[4 * y..4 * y + 4].copy_from_slice(top);
                    intra_l[y] = ymode;
                }
            }
            let uvmode = if !br.bool(142) {
                B_DC
            } else if !br.bool(114) {
                B_VE
            } else if br.bool(183) {
                B_TM
            } else {
                B_HE
            };

            // residuals, from this row's token partition (§13)
            coeffs.fill(0);
            let mut nonzero = [false; 24];
            let tn = &mut top_nz[mb_x];
            let mut any = false;
            if skip {
                tn.y = [false; 4];
                tn.u = [false; 2];
                tn.v = [false; 2];
                left_nz.y = [false; 4];
                left_nz.u = [false; 2];
                left_nz.v = [false; 2];
                if !i4x4 {
                    tn.dc = false;
                    left_nz.dc = false;
                }
            } else {
                let q = &quant[segment as usize];
                let (first, ytype) = if !i4x4 {
                    let mut dc = [0i16; 16];
                    let ctx = tn.dc as usize + left_nz.dc as usize;
                    let nz = coeffs_block(tokens, &probs, 1, ctx, q.y2, 0, &mut dc);
                    tn.dc = nz > 0;
                    left_nz.dc = nz > 0;
                    inverse_wht(&dc, &mut coeffs);
                    (1, 0)
                } else {
                    (0, 3)
                };
                for y in 0..4 {
                    for x in 0..4 {
                        let ctx = left_nz.y[y] as usize + tn.y[x] as usize;
                        let b = &mut coeffs[(4 * y + x) * 16..(4 * y + x) * 16 + 16];
                        let nz = coeffs_block(tokens, &probs, ytype, ctx, q.y1, first, b);
                        let flag = nz > first;
                        left_nz.y[y] = flag;
                        tn.y[x] = flag;
                        nonzero[4 * y + x] = nz > 1 || b[0] != 0;
                    }
                }
                for (plane, base) in [(0usize, 16usize), (1, 20)] {
                    for y in 0..2 {
                        for x in 0..2 {
                            let (l, t) = if plane == 0 {
                                (&mut left_nz.u[y], &mut tn.u[x])
                            } else {
                                (&mut left_nz.v[y], &mut tn.v[x])
                            };
                            let ctx = *l as usize + *t as usize;
                            let i = base + 2 * y + x;
                            let b = &mut coeffs[i * 16..i * 16 + 16];
                            let nz = coeffs_block(tokens, &probs, 2, ctx, q.uv, 0, b);
                            *l = nz > 0;
                            *t = nz > 0;
                            nonzero[i] = nz > 1 || b[0] != 0;
                        }
                    }
                }
                any = nonzero.iter().any(|&n| n);
            }
            info[mb_y * mb_w + mb_x] = MbInfo {
                segment,
                i4x4,
                nonzero: any,
            };
            ws.reconstruct(
                &mut out, mb_x, mb_y, mb_w, i4x4, &imodes, uvmode, &coeffs, &nonzero,
            );
        }
    }

    if filter_type > 0 {
        for mb_y in 0..mb_h {
            for mb_x in 0..mb_w {
                let i = info[mb_y * mb_w + mb_x];
                let f = fparams[i.segment as usize][i.i4x4 as usize];
                let inner = i.i4x4 || i.nonzero;
                filter_mb(&mut out, mb_x, mb_y, f, inner, filter_type == 1);
            }
        }
    }
    Ok(out)
}

pub fn read_bmode(br: &mut BoolDecoder, p: &[u8]) -> u8 {
    if !br.bool(p[0]) {
        B_DC
    } else if !br.bool(p[1]) {
        B_TM
    } else if !br.bool(p[2]) {
        B_VE
    } else if !br.bool(p[3]) {
        if !br.bool(p[4]) {
            B_HE
        } else if !br.bool(p[5]) {
            B_RD
        } else {
            B_VR
        }
    } else if !br.bool(p[6]) {
        B_LD
    } else if !br.bool(p[7]) {
        B_VL
    } else if !br.bool(p[8]) {
        B_HD
    } else {
        B_HU
    }
}

// ---------------------------------------------------------------------------
// Coefficients (§13)

fn large_value(br: &mut BoolDecoder, p: &[u8]) -> i32 {
    if !br.bool(p[3]) {
        if !br.bool(p[4]) {
            2
        } else {
            3 + br.bool(p[5]) as i32
        }
    } else if !br.bool(p[6]) {
        if !br.bool(p[7]) {
            5 + br.bool(159) as i32
        } else {
            7 + 2 * br.bool(165) as i32 + br.bool(145) as i32
        }
    } else {
        let bit1 = br.bool(p[8]) as usize;
        let bit0 = br.bool(p[9 + bit1]) as usize;
        let cat = 2 * bit1 + bit0;
        let tab = [CAT3, CAT4, CAT5, CAT6][cat];
        let mut v = 0i32;
        for &prob in tab {
            v = 2 * v + br.bool(prob) as i32;
        }
        v + 3 + (8 << cat)
    }
}

/// Read one block's tokens from position `first`; returns the index after
/// the last token read (libwebp's convention, used for the contexts).
pub fn coeffs_block(
    br: &mut BoolDecoder,
    probs: &[u8; 1056],
    typ: usize,
    ctx: usize,
    dq: [i32; 2],
    first: usize,
    out: &mut [i16],
) -> usize {
    let at = |n: usize, ctx: usize| ((typ * 8 + BANDS[n]) * 3 + ctx) * 11;
    let mut n = first;
    let mut p = at(n, ctx);
    while n < 16 {
        if !br.bool(probs[p]) {
            return n;
        }
        while !br.bool(probs[p + 1]) {
            n += 1;
            if n == 16 {
                return 16;
            }
            p = at(n, 0);
        }
        let (v, next) = if !br.bool(probs[p + 2]) {
            (1, 1)
        } else {
            (large_value(br, &probs[p..p + 11]), 2)
        };
        let v = if br.bool(128) { -v } else { v };
        out[ZIGZAG[n]] = v.wrapping_mul(dq[(n > 0) as usize]) as i16;
        n += 1;
        p = at(n, next);
    }
    16
}

/// Inverse Walsh–Hadamard transform of the Y2 block into the DC of each of
/// the 16 luma blocks (§14.3).
pub fn inverse_wht(input: &[i16; 16], out: &mut [i16; 384]) {
    let mut tmp = [0i32; 16];
    for i in 0..4 {
        let a0 = input[i] as i32 + input[12 + i] as i32;
        let a1 = input[4 + i] as i32 + input[8 + i] as i32;
        let a2 = input[4 + i] as i32 - input[8 + i] as i32;
        let a3 = input[i] as i32 - input[12 + i] as i32;
        tmp[i] = a0 + a1;
        tmp[8 + i] = a0 - a1;
        tmp[4 + i] = a3 + a2;
        tmp[12 + i] = a3 - a2;
    }
    for i in 0..4 {
        let dc = tmp[i * 4] + 3;
        let a0 = dc + tmp[3 + i * 4];
        let a1 = tmp[1 + i * 4] + tmp[2 + i * 4];
        let a2 = tmp[1 + i * 4] - tmp[2 + i * 4];
        let a3 = dc - tmp[3 + i * 4];
        let o = i * 64;
        out[o] = ((a0 + a1) >> 3) as i16;
        out[o + 16] = ((a3 + a2) >> 3) as i16;
        out[o + 32] = ((a0 - a1) >> 3) as i16;
        out[o + 48] = ((a3 - a2) >> 3) as i16;
    }
}

#[inline]
fn mul1(a: i32) -> i32 {
    (a.wrapping_mul(20091) >> 16).wrapping_add(a)
}

#[inline]
fn mul2(a: i32) -> i32 {
    a.wrapping_mul(35468) >> 16
}

#[inline]
fn clip8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

/// Inverse DCT of one 4×4 block, added to the prediction at `dst` (§14.4).
pub fn idct_add(input: &[i16], buf: &mut [u8], dst: usize) {
    let mut tmp = [0i32; 16];
    for i in 0..4 {
        let a = input[i] as i32 + input[8 + i] as i32;
        let b = input[i] as i32 - input[8 + i] as i32;
        let c = mul2(input[4 + i] as i32).wrapping_sub(mul1(input[12 + i] as i32));
        let d = mul1(input[4 + i] as i32).wrapping_add(mul2(input[12 + i] as i32));
        tmp[4 * i] = a.wrapping_add(d);
        tmp[4 * i + 1] = b.wrapping_add(c);
        tmp[4 * i + 2] = b.wrapping_sub(c);
        tmp[4 * i + 3] = a.wrapping_sub(d);
    }
    for i in 0..4 {
        let dc = tmp[i].wrapping_add(4);
        let a = dc.wrapping_add(tmp[8 + i]);
        let b = dc.wrapping_sub(tmp[8 + i]);
        let c = mul2(tmp[4 + i]).wrapping_sub(mul1(tmp[12 + i]));
        let d = mul1(tmp[4 + i]).wrapping_add(mul2(tmp[12 + i]));
        let row = dst + i * BPS;
        for (k, v) in [
            a.wrapping_add(d),
            b.wrapping_add(c),
            b.wrapping_sub(c),
            a.wrapping_sub(d),
        ]
        .into_iter()
        .enumerate()
        {
            buf[row + k] = clip8(buf[row + k] as i32 + (v >> 3));
        }
    }
}

// ---------------------------------------------------------------------------
// Prediction (§12), in a scratch area laid out as libwebp's: stride 32, the
// block at row 1 column 8, so the row above, the column to the left and the
// four pixels above-right fit around it.

pub const BPS: usize = 32;
pub const OFF: usize = BPS + 8;

struct Workspace {
    y: [u8; BPS * 17],
    u: [u8; BPS * 9],
    v: [u8; BPS * 9],
}

impl Workspace {
    fn new() -> Self {
        Workspace {
            y: [0; BPS * 17],
            u: [0; BPS * 9],
            v: [0; BPS * 9],
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn reconstruct(
        &mut self,
        f: &mut Yuv,
        mb_x: usize,
        mb_y: usize,
        mb_w: usize,
        i4x4: bool,
        imodes: &[u8; 16],
        uvmode: u8,
        coeffs: &[i16; 384],
        nonzero: &[bool; 24],
    ) {
        // Edges come from the unfiltered planes: the loop filter runs once
        // the whole frame is reconstructed.
        load_edges(&mut self.y, &f.y, f.y_stride, mb_x, mb_y, 16);
        load_edges(&mut self.u, &f.u, f.uv_stride, mb_x, mb_y, 8);
        load_edges(&mut self.v, &f.v, f.uv_stride, mb_x, mb_y, 8);
        let ys = f.y_stride;
        let tr = OFF - BPS + 16;
        if mb_y == 0 {
            self.y[tr..tr + 4].fill(127);
        } else if mb_x + 1 == mb_w {
            let p = f.y[(mb_y * 16 - 1) * ys + mb_x * 16 + 15];
            self.y[tr..tr + 4].fill(p);
        } else {
            let s = (mb_y * 16 - 1) * ys + mb_x * 16 + 16;
            self.y[tr..tr + 4].copy_from_slice(&f.y[s..s + 4]);
        }
        // the 4×4 blocks on the right edge see the macroblock's above-right
        for r in [4, 8, 12] {
            let (a, b) = self.y.split_at_mut(tr + r * BPS);
            b[..4].copy_from_slice(&a[tr..tr + 4]);
        }
        if i4x4 {
            for n in 0..16 {
                let d = OFF + (n / 4) * 4 * BPS + (n % 4) * 4;
                predict4(&mut self.y, d, imodes[n]);
                if nonzero[n] {
                    idct_add(&coeffs[n * 16..n * 16 + 16], &mut self.y, d);
                }
            }
        } else {
            predict_square(&mut self.y, 16, imodes[0], mb_x, mb_y);
            for n in 0..16 {
                if nonzero[n] {
                    let d = OFF + (n / 4) * 4 * BPS + (n % 4) * 4;
                    idct_add(&coeffs[n * 16..n * 16 + 16], &mut self.y, d);
                }
            }
        }
        predict_square(&mut self.u, 8, uvmode, mb_x, mb_y);
        predict_square(&mut self.v, 8, uvmode, mb_x, mb_y);
        for n in 0..4 {
            let d = OFF + (n / 2) * 4 * BPS + (n % 2) * 4;
            if nonzero[16 + n] {
                idct_add(&coeffs[(16 + n) * 16..(17 + n) * 16], &mut self.u, d);
            }
            if nonzero[20 + n] {
                idct_add(&coeffs[(20 + n) * 16..(21 + n) * 16], &mut self.v, d);
            }
        }
        store(&self.y, &mut f.y, ys, mb_x, mb_y, 16);
        store(&self.u, &mut f.u, f.uv_stride, mb_x, mb_y, 8);
        store(&self.v, &mut f.v, f.uv_stride, mb_x, mb_y, 8);
    }
}

/// Fill the row above (127 on the top edge), the column to the left (129
/// on the left edge) and the corner of a `size`-pixel block.
pub fn load_edges(
    ws: &mut [u8],
    plane: &[u8],
    stride: usize,
    mb_x: usize,
    mb_y: usize,
    size: usize,
) {
    let (x0, y0) = (mb_x * size, mb_y * size);
    for j in 0..size {
        ws[OFF + j * BPS - 1] = if mb_x > 0 {
            plane[(y0 + j) * stride + x0 - 1]
        } else {
            129
        };
    }
    if mb_y > 0 {
        let s = (y0 - 1) * stride + x0;
        ws[OFF - BPS..OFF - BPS + size].copy_from_slice(&plane[s..s + size]);
        ws[OFF - BPS - 1] = if mb_x > 0 { plane[s - 1] } else { 129 };
    } else {
        ws[OFF - BPS - 1..OFF - BPS + size].fill(127);
    }
}

pub fn store(ws: &[u8], plane: &mut [u8], stride: usize, mb_x: usize, mb_y: usize, size: usize) {
    for j in 0..size {
        let d = (mb_y * size + j) * stride + mb_x * size;
        plane[d..d + size].copy_from_slice(&ws[OFF + j * BPS..OFF + j * BPS + size]);
    }
}

/// 16×16 luma or 8×8 chroma prediction.
pub fn predict_square(b: &mut [u8], size: usize, mode: u8, mb_x: usize, mb_y: usize) {
    let top = OFF - BPS;
    match mode {
        B_DC => {
            let shift = size.trailing_zeros();
            let sum_top: u32 = (0..size).map(|i| b[top + i] as u32).sum();
            let sum_left: u32 = (0..size).map(|j| b[OFF + j * BPS - 1] as u32).sum();
            let dc = match (mb_x > 0, mb_y > 0) {
                (true, true) => (sum_top + sum_left + size as u32) >> (shift + 1),
                (false, true) => (sum_top + (size as u32 >> 1)) >> shift,
                (true, false) => (sum_left + (size as u32 >> 1)) >> shift,
                (false, false) => 128,
            } as u8;
            for j in 0..size {
                b[OFF + j * BPS..OFF + j * BPS + size].fill(dc);
            }
        }
        B_TM => true_motion(b, OFF, size),
        B_VE => {
            for j in 0..size {
                b.copy_within(top..top + size, OFF + j * BPS);
            }
        }
        _ => {
            for j in 0..size {
                let l = b[OFF + j * BPS - 1];
                b[OFF + j * BPS..OFF + j * BPS + size].fill(l);
            }
        }
    }
}

fn true_motion(b: &mut [u8], d: usize, size: usize) {
    let tl = b[d - BPS - 1] as i32;
    for j in 0..size {
        let l = b[d + j * BPS - 1] as i32;
        for i in 0..size {
            let t = b[d - BPS + i] as i32;
            b[d + j * BPS + i] = clip8(l + t - tl);
        }
    }
}

pub fn predict4(b: &mut [u8], d: usize, mode: u8) {
    let at = |x: isize, y: isize| (d as isize + x + y * BPS as isize) as usize;
    let p = |b: &[u8], x: isize, y: isize| b[at(x, y)] as i32;
    let avg3 = |a: i32, b: i32, c: i32| ((a + 2 * b + c + 2) >> 2) as u8;
    let avg2 = |a: i32, b: i32| ((a + b + 1) >> 1) as u8;
    // edge pixels: A..H above (and above-right), I..L left, X corner
    let x_ = p(b, -1, -1);
    let [a, bb, c, dd, e, f, g, h] = std::array::from_fn(|i| p(b, i as isize, -1));
    let [i, j, k, l] = std::array::from_fn(|n| p(b, -1, n as isize));
    let mut out = [[0u8; 4]; 4]; // out[y][x]
    match mode {
        B_DC => {
            let s = a + bb + c + dd + i + j + k + l + 4;
            out = [[(s >> 3) as u8; 4]; 4];
        }
        B_TM => {
            true_motion(b, d, 4);
            return;
        }
        B_VE => {
            let v = [
                avg3(x_, a, bb),
                avg3(a, bb, c),
                avg3(bb, c, dd),
                avg3(c, dd, e),
            ];
            out = [v; 4];
        }
        B_HE => {
            out[0] = [avg3(x_, i, j); 4];
            out[1] = [avg3(i, j, k); 4];
            out[2] = [avg3(j, k, l); 4];
            out[3] = [avg3(k, l, l); 4];
        }
        B_RD => {
            let v = [
                avg3(j, k, l),
                avg3(i, j, k),
                avg3(x_, i, j),
                avg3(a, x_, i),
                avg3(bb, a, x_),
                avg3(c, bb, a),
                avg3(dd, c, bb),
            ];
            for (y, row) in out.iter_mut().enumerate() {
                for (x, o) in row.iter_mut().enumerate() {
                    *o = v[3 - y + x];
                }
            }
        }
        B_LD => {
            let v = [
                avg3(a, bb, c),
                avg3(bb, c, dd),
                avg3(c, dd, e),
                avg3(dd, e, f),
                avg3(e, f, g),
                avg3(f, g, h),
                avg3(g, h, h),
            ];
            for (y, row) in out.iter_mut().enumerate() {
                for (x, o) in row.iter_mut().enumerate() {
                    *o = v[x + y];
                }
            }
        }
        B_VR => {
            out[0] = [avg2(x_, a), avg2(a, bb), avg2(bb, c), avg2(c, dd)];
            let r0 = out[0];
            out[2][1..].copy_from_slice(&r0[..3]);
            out[3][0] = avg3(k, j, i);
            out[2][0] = avg3(j, i, x_);
            out[1][0] = avg3(i, x_, a);
            out[3][1] = out[1][0];
            out[1][1] = avg3(x_, a, bb);
            out[3][2] = out[1][1];
            out[1][2] = avg3(a, bb, c);
            out[3][3] = out[1][2];
            out[1][3] = avg3(bb, c, dd);
        }
        B_VL => {
            out[0] = [avg2(a, bb), avg2(bb, c), avg2(c, dd), avg2(dd, e)];
            out[2] = [out[0][1], out[0][2], out[0][3], avg3(e, f, g)];
            out[1] = [
                avg3(a, bb, c),
                avg3(bb, c, dd),
                avg3(c, dd, e),
                avg3(dd, e, f),
            ];
            out[3] = [out[1][1], out[1][2], out[1][3], avg3(f, g, h)];
        }
        B_HU => {
            out[0] = [avg2(i, j), avg3(i, j, k), avg2(j, k), avg3(j, k, l)];
            out[1] = [avg2(j, k), avg3(j, k, l), avg2(k, l), avg3(k, l, l)];
            out[2] = [avg2(k, l), avg3(k, l, l), l as u8, l as u8];
            out[3] = [l as u8; 4];
        }
        _ => {
            // B_HD
            out[0] = [avg2(i, x_), avg3(i, x_, a), avg3(x_, a, bb), avg3(a, bb, c)];
            out[1] = [avg2(j, i), avg3(j, i, x_), avg2(i, x_), avg3(i, x_, a)];
            out[2] = [avg2(k, j), avg3(k, j, i), avg2(j, i), avg3(j, i, x_)];
            out[3] = [avg2(l, k), avg3(l, k, j), avg2(k, j), avg3(k, j, i)];
        }
    }
    for (y, row) in out.iter().enumerate() {
        b[d + y * BPS..d + y * BPS + 4].copy_from_slice(row);
    }
}

// ---------------------------------------------------------------------------
// Loop filter (§15), in libwebp's order per macroblock: the left edge, the
// inner vertical edges, the top edge, the inner horizontal edges.

#[inline]
fn sclamp(v: i32, lo: i32, hi: i32) -> i32 {
    v.clamp(lo, hi)
}

/// One filter site: `p` indexes q0 and `step` the distance between taps.
struct Site<'a> {
    b: &'a mut [u8],
    p: usize,
    step: usize,
}

impl Site<'_> {
    #[inline]
    fn get(&self, k: isize) -> i32 {
        self.b[(self.p as isize + k * self.step as isize) as usize] as i32
    }
    #[inline]
    fn set(&mut self, k: isize, v: i32) {
        self.b[(self.p as isize + k * self.step as isize) as usize] = clip8(v);
    }
    fn needs_simple(&self, t: i32) -> bool {
        4 * (self.get(-1) - self.get(0)).abs() + (self.get(-2) - self.get(1)).abs() <= t
    }
    fn needs(&self, t: i32, it: i32) -> bool {
        if !self.needs_simple(t) {
            return false;
        }
        let g = |k| self.get(k);
        (g(-4) - g(-3)).abs() <= it
            && (g(-3) - g(-2)).abs() <= it
            && (g(-2) - g(-1)).abs() <= it
            && (g(3) - g(2)).abs() <= it
            && (g(2) - g(1)).abs() <= it
            && (g(1) - g(0)).abs() <= it
    }
    fn hev(&self, thresh: i32) -> bool {
        (self.get(-2) - self.get(-1)).abs() > thresh || (self.get(1) - self.get(0)).abs() > thresh
    }
    /// 4 taps in, 2 out (the simple filter, and high edge variance).
    fn filter2(&mut self) {
        let (p1, p0, q0, q1) = (self.get(-2), self.get(-1), self.get(0), self.get(1));
        let a = 3 * (q0 - p0) + sclamp(p1 - q1, -128, 127);
        let a1 = sclamp((a + 4) >> 3, -16, 15);
        let a2 = sclamp((a + 3) >> 3, -16, 15);
        self.set(-1, p0 + a2);
        self.set(0, q0 - a1);
    }
    /// 4 taps in, 4 out (inner edges).
    fn filter4(&mut self) {
        let (p1, p0, q0, q1) = (self.get(-2), self.get(-1), self.get(0), self.get(1));
        let a = 3 * (q0 - p0);
        let a1 = sclamp((a + 4) >> 3, -16, 15);
        let a2 = sclamp((a + 3) >> 3, -16, 15);
        let a3 = (a1 + 1) >> 1;
        self.set(-2, p1 + a3);
        self.set(-1, p0 + a2);
        self.set(0, q0 - a1);
        self.set(1, q1 - a3);
    }
    /// 6 taps in, 6 out (macroblock edges).
    fn filter6(&mut self) {
        let (p2, p1, p0) = (self.get(-3), self.get(-2), self.get(-1));
        let (q0, q1, q2) = (self.get(0), self.get(1), self.get(2));
        let a = sclamp(3 * (q0 - p0) + sclamp(p1 - q1, -128, 127), -128, 127);
        let a1 = (27 * a + 63) >> 7;
        let a2 = (18 * a + 63) >> 7;
        let a3 = (9 * a + 63) >> 7;
        self.set(-3, p2 + a3);
        self.set(-2, p1 + a2);
        self.set(-1, p0 + a1);
        self.set(0, q0 - a1);
        self.set(1, q1 - a2);
        self.set(2, q2 - a3);
    }
}

/// Filter `n` sites along an edge; `step` crosses the edge, `along` moves
/// along it.
#[allow(clippy::too_many_arguments)]
fn edge(
    mut b: &mut [u8],
    start: usize,
    step: usize,
    along: usize,
    n: usize,
    f: FilterParams,
    limit: i32,
    mb_edge: bool,
) {
    let t = 2 * limit + 1;
    for k in 0..n {
        let mut s = Site {
            b,
            p: start + k * along,
            step,
        };
        if s.needs(t, f.ilevel) {
            if s.hev(f.hev_thresh) {
                s.filter2();
            } else if mb_edge {
                s.filter6();
            } else {
                s.filter4();
            }
        }
        b = s.b;
    }
}

fn simple_edge(mut b: &mut [u8], start: usize, step: usize, along: usize, limit: i32) {
    let t = 2 * limit + 1;
    for k in 0..16 {
        let mut s = Site {
            b,
            p: start + k * along,
            step,
        };
        if s.needs_simple(t) {
            s.filter2();
        }
        b = s.b;
    }
}

fn filter_mb(f: &mut Yuv, mb_x: usize, mb_y: usize, p: FilterParams, inner: bool, simple: bool) {
    if p.limit == 0 {
        return;
    }
    let ys = f.y_stride;
    let y0 = mb_y * 16 * ys + mb_x * 16;
    if simple {
        if mb_x > 0 {
            simple_edge(&mut f.y, y0, 1, ys, p.limit + 4);
        }
        if inner {
            for k in [4, 8, 12] {
                simple_edge(&mut f.y, y0 + k, 1, ys, p.limit);
            }
        }
        if mb_y > 0 {
            simple_edge(&mut f.y, y0, ys, 1, p.limit + 4);
        }
        if inner {
            for k in [4, 8, 12] {
                simple_edge(&mut f.y, y0 + k * ys, ys, 1, p.limit);
            }
        }
        return;
    }
    let us = f.uv_stride;
    let c0 = mb_y * 8 * us + mb_x * 8;
    if mb_x > 0 {
        edge(&mut f.y, y0, 1, ys, 16, p, p.limit + 4, true);
        edge(&mut f.u, c0, 1, us, 8, p, p.limit + 4, true);
        edge(&mut f.v, c0, 1, us, 8, p, p.limit + 4, true);
    }
    if inner {
        for k in [4, 8, 12] {
            edge(&mut f.y, y0 + k, 1, ys, 16, p, p.limit, false);
        }
        edge(&mut f.u, c0 + 4, 1, us, 8, p, p.limit, false);
        edge(&mut f.v, c0 + 4, 1, us, 8, p, p.limit, false);
    }
    if mb_y > 0 {
        edge(&mut f.y, y0, ys, 1, 16, p, p.limit + 4, true);
        edge(&mut f.u, c0, us, 1, 8, p, p.limit + 4, true);
        edge(&mut f.v, c0, us, 1, 8, p, p.limit + 4, true);
    }
    if inner {
        for k in [4, 8, 12] {
            edge(&mut f.y, y0 + k * ys, ys, 1, 16, p, p.limit, false);
        }
        edge(&mut f.u, c0 + 4 * us, us, 1, 8, p, p.limit, false);
        edge(&mut f.v, c0 + 4 * us, us, 1, 8, p, p.limit, false);
    }
}

// ---------------------------------------------------------------------------
// YUV → RGB (libwebp's fixed-point BT.601 with 14-bit intermediates)

#[inline]
fn mult_hi(v: i32, c: i32) -> i32 {
    (v * c) >> 8
}

#[inline]
fn clip_yuv(v: i32) -> u8 {
    if v & !16383 == 0 {
        (v >> 6) as u8
    } else if v < 0 {
        0
    } else {
        255
    }
}

#[inline]
fn put_rgb(out: &mut [u8], y: u8, u: i32, v: i32) {
    let y = mult_hi(y as i32, 19077);
    out[0] = clip_yuv(y + mult_hi(v, 26149) - 14234);
    out[1] = clip_yuv(y - mult_hi(u, 6419) - mult_hi(v, 13320) + 8708);
    out[2] = clip_yuv(y + mult_hi(u, 33050) - 17685);
}

/// Convert two output rows at once from luma rows `top_y`/`bot_y` and the
/// chroma rows above (`tu`, `tv`) and below (`cu`, `cv`) them.
#[allow(clippy::too_many_arguments)]
fn upsample_pair(
    top_y: &[u8],
    bot_y: Option<&[u8]>,
    tu: &[u8],
    tv: &[u8],
    cu: &[u8],
    cv: &[u8],
    top: &mut [u8],
    mut bot: Option<&mut [u8]>,
    w: usize,
) {
    let px = |x: usize| x * 4..x * 4 + 4;
    let mut tl = [tu[0] as i32, tv[0] as i32];
    let mut l = [cu[0] as i32, cv[0] as i32];
    let edge = |a: [i32; 2], b: [i32; 2]| [(3 * a[0] + b[0] + 2) >> 2, (3 * a[1] + b[1] + 2) >> 2];
    let e = edge(tl, l);
    put_rgb(&mut top[px(0)], top_y[0], e[0], e[1]);
    if let (Some(by), Some(bd)) = (bot_y, bot.as_deref_mut()) {
        let e = edge(l, tl);
        put_rgb(&mut bd[px(0)], by[0], e[0], e[1]);
    }
    for x in 1..=(w - 1) >> 1 {
        let t = [tu[x] as i32, tv[x] as i32];
        let c = [cu[x] as i32, cv[x] as i32];
        let mut d12 = [0; 2];
        let mut d03 = [0; 2];
        for k in 0..2 {
            let avg = tl[k] + t[k] + l[k] + c[k] + 8;
            d12[k] = (avg + 2 * (t[k] + l[k])) >> 3;
            d03[k] = (avg + 2 * (tl[k] + c[k])) >> 3;
        }
        put_rgb(
            &mut top[px(2 * x - 1)],
            top_y[2 * x - 1],
            (d12[0] + tl[0]) >> 1,
            (d12[1] + tl[1]) >> 1,
        );
        put_rgb(
            &mut top[px(2 * x)],
            top_y[2 * x],
            (d03[0] + t[0]) >> 1,
            (d03[1] + t[1]) >> 1,
        );
        if let (Some(by), Some(bd)) = (bot_y, bot.as_deref_mut()) {
            put_rgb(
                &mut bd[px(2 * x - 1)],
                by[2 * x - 1],
                (d03[0] + l[0]) >> 1,
                (d03[1] + l[1]) >> 1,
            );
            put_rgb(
                &mut bd[px(2 * x)],
                by[2 * x],
                (d12[0] + c[0]) >> 1,
                (d12[1] + c[1]) >> 1,
            );
        }
        tl = t;
        l = c;
    }
    if w & 1 == 0 {
        let e = edge(tl, l);
        put_rgb(&mut top[px(w - 1)], top_y[w - 1], e[0], e[1]);
        if let (Some(by), Some(bd)) = (bot_y, bot) {
            let e = edge(l, tl);
            put_rgb(&mut bd[px(w - 1)], by[w - 1], e[0], e[1]);
        }
    }
}

impl Yuv {
    /// RGBA with opaque alpha.
    pub fn to_rgba(&self) -> Vec<u8> {
        let (w, h) = (self.width as usize, self.height as usize);
        let mut out = vec![255u8; w * h * 4];
        let row = w * 4;
        let yr = |y: usize| &self.y[y * self.y_stride..y * self.y_stride + w];
        let ur = |j: usize| &self.u[j * self.uv_stride..];
        let vr = |j: usize| &self.v[j * self.uv_stride..];
        upsample_pair(
            yr(0),
            None,
            ur(0),
            vr(0),
            ur(0),
            vr(0),
            &mut out[..row],
            None,
            w,
        );
        let mut y = 0;
        while y + 2 < h {
            let j = y / 2;
            let (a, b) = out[(y + 1) * row..(y + 3) * row].split_at_mut(row);
            upsample_pair(
                yr(y + 1),
                Some(yr(y + 2)),
                ur(j),
                vr(j),
                ur(j + 1),
                vr(j + 1),
                a,
                Some(b),
                w,
            );
            y += 2;
        }
        if h & 1 == 0 {
            let j = (h - 1) / 2;
            upsample_pair(
                yr(h - 1),
                None,
                ur(j),
                vr(j),
                ur(j),
                vr(j),
                &mut out[(h - 1) * row..h * row],
                None,
                w,
            );
        }
        out
    }
}
