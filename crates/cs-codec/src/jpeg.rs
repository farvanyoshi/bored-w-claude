//! JPEG decoder (ITU T.81): baseline and progressive Huffman-coded
//! DCT images, 8-bit precision, any chroma subsampling, restart markers,
//! grayscale / YCbCr / RGB / CMYK / YCCK (Adobe), with smooth chroma
//! upsampling. Arithmetic coding and 12-bit precision are not supported.

use crate::{CodecError, Result, RgbaImage};

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

use crate::MAX_PIXELS;

#[derive(Clone)]
struct Huffman {
    /// (length, symbol) by 9-bit prefix; length 0 = use slow path.
    fast: Vec<(u8, u8)>,
    maxcode: [i32; 18],
    valptr: [i32; 17],
    mincode: [i32; 17],
    values: Vec<u8>,
}

impl Huffman {
    fn new(counts: &[u8; 16], values: Vec<u8>) -> Result<Huffman> {
        let mut h = Huffman {
            fast: vec![(0, 0); 512],
            maxcode: [-1; 18],
            valptr: [0; 17],
            mincode: [0; 17],
            values,
        };
        let mut code: i32 = 0;
        let mut k: i32 = 0;
        for len in 1..=16 {
            let n = counts[len - 1] as i32;
            h.valptr[len] = k;
            h.mincode[len] = code;
            // more codes of this length than the code space has left: a
            // corrupt table, which would index past the lookup table below
            if code + n > 1 << len {
                return Err(CodecError::Invalid("huffman table"));
            }
            if n > 0 {
                for i in 0..n {
                    if len <= 9 {
                        let c = (code + i) << (9 - len);
                        let span = 1 << (9 - len);
                        let sym = *h
                            .values
                            .get((k + i) as usize)
                            .ok_or(CodecError::Invalid("huffman table"))?;
                        for j in 0..span {
                            h.fast[(c + j) as usize] = (len as u8, sym);
                        }
                    }
                }
                code += n;
                k += n;
                h.maxcode[len] = code - 1;
            }
            code <<= 1;
        }
        h.maxcode[17] = i32::MAX;
        Ok(h)
    }
}

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    acc: u32,
    n: u32,
    /// A marker was hit; we feed zeros from now on.
    marker: bool,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Bits {
            data,
            pos,
            acc: 0,
            n: 0,
            marker: false,
        }
    }

    fn fill(&mut self) {
        while self.n <= 24 {
            let mut b = 0u32;
            if !self.marker && self.pos < self.data.len() {
                let x = self.data[self.pos];
                if x == 0xFF {
                    let nx = self.data.get(self.pos + 1).copied().unwrap_or(0);
                    if nx == 0x00 {
                        self.pos += 2;
                        b = 0xFF;
                    } else {
                        self.marker = true;
                    }
                } else {
                    self.pos += 1;
                    b = x as u32;
                }
            }
            self.acc |= b << (24 - self.n);
            self.n += 8;
        }
    }

    fn bits(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        if self.n < n {
            self.fill();
        }
        let v = self.acc >> (32 - n);
        self.acc <<= n;
        self.n -= n;
        v
    }

    fn bit(&mut self) -> bool {
        self.bits(1) == 1
    }

    /// Read an `s`-bit coefficient. `s` comes from a Huffman table, so a
    /// corrupt file can make it anything up to 255; JPEG never needs more
    /// than 16 (and `bits` can't give more than the 25 it buffers).
    fn receive_extend(&mut self, s: u32) -> Result<i32> {
        if s == 0 {
            return Ok(0);
        }
        if s > 16 {
            return Err(CodecError::Invalid("coefficient size out of range"));
        }
        let v = self.bits(s) as i32;
        Ok(if v < (1 << (s - 1)) {
            v - (1 << s) + 1
        } else {
            v
        })
    }

    fn decode(&mut self, h: &Huffman) -> Result<u8> {
        if self.n < 16 {
            self.fill();
        }
        let peek = (self.acc >> 23) as usize;
        let (len, sym) = h.fast[peek];
        if len > 0 {
            self.acc <<= len;
            self.n -= len as u32;
            return Ok(sym);
        }
        let mut code: i32 = 0;
        for len in 1..=16 {
            code = (code << 1) | self.bits(1) as i32;
            if code <= h.maxcode[len] {
                let idx = h.valptr[len] + code - h.mincode[len];
                return h
                    .values
                    .get(idx as usize)
                    .copied()
                    .ok_or(CodecError::Invalid("huffman code"));
            }
        }
        Err(CodecError::Invalid("bad huffman code"))
    }

    /// Skip to the byte after an RSTn marker (or stay if there is none).
    fn restart(&mut self) {
        self.acc = 0;
        self.n = 0;
        self.marker = false;
        while self.pos + 1 < self.data.len() {
            if self.data[self.pos] == 0xFF && (0xD0..=0xD7).contains(&self.data[self.pos + 1]) {
                self.pos += 2;
                return;
            }
            if self.data[self.pos] == 0xFF
                && self.data[self.pos + 1] != 0
                && self.data[self.pos + 1] != 0xFF
            {
                return; // some other marker: let the caller see it
            }
            self.pos += 1;
        }
    }
}

#[derive(Clone)]
struct Component {
    id: u8,
    h: usize,
    v: usize,
    tq: usize,
    /// Blocks per line/column covering the padded MCU area.
    bw: usize,
    bh: usize,
    coefs: Vec<i16>,
    dc_pred: i32,
}

struct Frame {
    width: usize,
    height: usize,
    progressive: bool,
    comps: Vec<Component>,
    hmax: usize,
    vmax: usize,
    mcux: usize,
    mcuy: usize,
}

fn be16(d: &[u8], o: usize) -> Result<usize> {
    Ok(u16::from_be_bytes([
        *d.get(o).ok_or(CodecError::Truncated)?,
        *d.get(o + 1).ok_or(CodecError::Truncated)?,
    ]) as usize)
}

/// How a camera was held, from the Exif data in `seg` (an APP1 segment):
/// 1 to 8, 1 for upright.
fn orientation(seg: &[u8]) -> u8 {
    let find = || {
        let t = seg.strip_prefix(b"Exif\0\0")?;
        let big = t.starts_with(b"MM");
        let num = |at: usize, n: usize| {
            let b = t.get(at..at.checked_add(n)?)?;
            let add = |v: usize, b: &u8| v << 8 | *b as usize;
            Some(match big {
                true => b.iter().fold(0, add),
                false => b.iter().rev().fold(0, add),
            })
        };
        let list = num(4, 4)?;
        let one = (0..num(list, 2)?)
            .map(|i| list + 2 + i * 12)
            .find(|at| num(*at, 2).is_none_or(|tag| tag == 0x112))?;
        num(one + 8, 2).filter(|v| (1..=8).contains(v))
    };
    find().unwrap_or(1) as u8
}

/// Turn a picture upright.
fn upright(img: RgbaImage, orientation: u8) -> RgbaImage {
    if orientation < 2 {
        return img;
    }
    let (w, h) = (img.width as usize, img.height as usize);
    let sideways = orientation > 4;
    let (nw, nh) = if sideways { (h, w) } else { (w, h) };
    let mut data = Vec::with_capacity(img.data.len());
    for y in 0..nh {
        for x in 0..nw {
            let (sx, sy) = match orientation {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (y, h - 1 - x),
                7 => (w - 1 - y, h - 1 - x),
                _ => (w - 1 - y, x),
            };
            let at = (sy * w + sx) * 4;
            data.extend_from_slice(&img.data[at..at + 4]);
        }
    }
    RgbaImage {
        width: nw as u32,
        height: nh as u32,
        data,
    }
}

/// Image dimensions from the frame header, upright.
pub fn dimensions(data: &[u8]) -> Result<(u32, u32)> {
    let mut pos = 2;
    let mut held = 1;
    while pos + 4 <= data.len() {
        if data[pos] != 0xFF {
            pos += 1;
            continue;
        }
        let m = data[pos + 1];
        if m == 0xFF || m == 0x00 || (0xD0..=0xD9).contains(&m) || m == 0x01 {
            pos += 2;
            continue;
        }
        let len = be16(data, pos + 2)?;
        if matches!(m, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
            let (w, h) = (be16(data, pos + 7)? as u32, be16(data, pos + 5)? as u32);
            return Ok(if held > 4 { (h, w) } else { (w, h) });
        }
        if m == 0xE1 && held == 1 {
            held = orientation(data.get(pos + 4..pos + 2 + len).unwrap_or_default());
        }
        pos += 2 + len;
    }
    Err(CodecError::Invalid("no JPEG frame header"))
}

pub fn is_jpeg(data: &[u8]) -> bool {
    data.len() > 3 && data[0] == 0xFF && data[1] == 0xD8 && data[2] == 0xFF
}

pub fn decode(data: &[u8]) -> Result<RgbaImage> {
    if !is_jpeg(data) {
        return Err(CodecError::Invalid("not a JPEG"));
    }
    let mut qt = [[1u16; 64]; 4];
    let mut dc_tables: [Option<Huffman>; 4] = [None, None, None, None];
    let mut ac_tables: [Option<Huffman>; 4] = [None, None, None, None];
    let mut frame: Option<Frame> = None;
    let mut restart_interval = 0usize;
    let mut adobe_transform: Option<u8> = None;
    let mut jfif = false;
    let mut held = 1;
    let mut pos = 2;
    loop {
        // find next marker
        while pos < data.len() && data[pos] != 0xFF {
            pos += 1;
        }
        while pos < data.len() && data[pos] == 0xFF {
            pos += 1;
        }
        if pos >= data.len() {
            break;
        }
        let marker = data[pos];
        pos += 1;
        match marker {
            0xD8 | 0x01 | 0xD0..=0xD7 => continue,
            0xD9 => break,
            _ => {}
        }
        let len = be16(data, pos)?;
        let seg = data.get(pos + 2..pos + len).ok_or(CodecError::Truncated)?;
        match marker {
            0xDB => {
                let mut p = 0;
                while p < seg.len() {
                    let pq = seg[p] >> 4;
                    let tq = (seg[p] & 15) as usize & 3;
                    p += 1;
                    for k in 0..64 {
                        let v = if pq == 0 {
                            *seg.get(p + k).ok_or(CodecError::Truncated)? as u16
                        } else {
                            be16(seg, p + 2 * k)? as u16
                        };
                        qt[tq][ZIGZAG[k]] = v.max(1);
                    }
                    p += if pq == 0 { 64 } else { 128 };
                }
            }
            0xC4 => {
                let mut p = 0;
                while p + 17 <= seg.len() {
                    let tc = seg[p] >> 4;
                    let th = (seg[p] & 15) as usize & 3;
                    let mut counts = [0u8; 16];
                    counts.copy_from_slice(&seg[p + 1..p + 17]);
                    let total: usize = counts.iter().map(|&c| c as usize).sum();
                    let values = seg
                        .get(p + 17..p + 17 + total)
                        .ok_or(CodecError::Truncated)?
                        .to_vec();
                    let h = Huffman::new(&counts, values)?;
                    if tc == 0 {
                        dc_tables[th] = Some(h);
                    } else {
                        ac_tables[th] = Some(h);
                    }
                    p += 17 + total;
                }
            }
            0xDD => restart_interval = be16(seg, 0)?,
            0xE1 if held == 1 => held = orientation(seg),
            0xE0 => jfif = seg.starts_with(b"JFIF"),
            0xEE => {
                if seg.starts_with(b"Adobe") && seg.len() >= 12 {
                    adobe_transform = Some(seg[11]);
                }
            }
            0xC0..=0xC2 => {
                if seg.first() != Some(&8) {
                    return Err(CodecError::Unsupported("JPEG precision other than 8 bits"));
                }
                let height = be16(seg, 1)?;
                let width = be16(seg, 3)?;
                let nc = *seg.get(5).ok_or(CodecError::Truncated)? as usize;
                if width == 0 || height == 0 || (width as u64 * height as u64) > MAX_PIXELS {
                    return Err(CodecError::TooLarge);
                }
                if !(1..=4).contains(&nc) {
                    return Err(CodecError::Unsupported("JPEG component count"));
                }
                let mut comps = Vec::new();
                for i in 0..nc {
                    let c = seg.get(6 + 3 * i..9 + 3 * i).ok_or(CodecError::Truncated)?;
                    let (h, v) = ((c[1] >> 4) as usize, (c[1] & 15) as usize);
                    if !(1..=4).contains(&h) || !(1..=4).contains(&v) {
                        return Err(CodecError::Invalid("sampling factors"));
                    }
                    comps.push(Component {
                        id: c[0],
                        h,
                        v,
                        tq: (c[2] & 3) as usize,
                        bw: 0,
                        bh: 0,
                        coefs: Vec::new(),
                        dc_pred: 0,
                    });
                }
                let hmax = comps.iter().map(|c| c.h).max().unwrap();
                let vmax = comps.iter().map(|c| c.v).max().unwrap();
                let mcux = width.div_ceil(8 * hmax);
                let mcuy = height.div_ceil(8 * vmax);
                for c in comps.iter_mut() {
                    c.bw = mcux * c.h;
                    c.bh = mcuy * c.v;
                    c.coefs = vec![0; c.bw * c.bh * 64];
                }
                frame = Some(Frame {
                    width,
                    height,
                    progressive: marker == 0xC2,
                    comps,
                    hmax,
                    vmax,
                    mcux,
                    mcuy,
                });
            }
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                return Err(CodecError::Unsupported(
                    "lossless/hierarchical/arithmetic JPEG",
                ));
            }
            0xDA => {
                let f = frame
                    .as_mut()
                    .ok_or(CodecError::Invalid("scan before frame"))?;
                let ns = *seg.first().ok_or(CodecError::Truncated)? as usize;
                let mut scomps = Vec::new();
                for i in 0..ns {
                    let cid = *seg.get(1 + 2 * i).ok_or(CodecError::Truncated)?;
                    let t = *seg.get(2 + 2 * i).ok_or(CodecError::Truncated)?;
                    let ci = f
                        .comps
                        .iter()
                        .position(|c| c.id == cid)
                        .ok_or(CodecError::Invalid("scan component"))?;
                    scomps.push((ci, (t >> 4) as usize & 3, (t & 15) as usize & 3));
                }
                let p = 1 + 2 * ns;
                let ss = *seg.get(p).ok_or(CodecError::Truncated)? as usize;
                let se = *seg.get(p + 1).ok_or(CodecError::Truncated)? as usize;
                let a = *seg.get(p + 2).ok_or(CodecError::Truncated)?;
                let (ah, al) = ((a >> 4) as u32, (a & 15) as u32);
                // successive approximation shifts coefficients by up to 13
                // bits; more would overflow them
                if ah > 13 || al > 13 {
                    return Err(CodecError::Invalid("successive approximation out of range"));
                }
                let scan_start = pos + len;
                let end = decode_scan(
                    f,
                    data,
                    scan_start,
                    &scomps,
                    ss,
                    se.min(63),
                    ah,
                    al,
                    restart_interval,
                    &dc_tables,
                    &ac_tables,
                )?;
                pos = end;
                continue;
            }
            _ => {}
        }
        pos += len;
    }
    let f = frame.ok_or(CodecError::Invalid("no JPEG frame"))?;
    let planes: Vec<Vec<u8>> = f.comps.iter().map(|c| idct_plane(c, &qt[c.tq])).collect();
    let img = color_convert(&f, &planes, adobe_transform, jfif);
    Ok(upright(img, held))
}

#[allow(clippy::too_many_arguments)]
fn decode_scan(
    f: &mut Frame,
    data: &[u8],
    start: usize,
    scomps: &[(usize, usize, usize)],
    ss: usize,
    se: usize,
    ah: u32,
    al: u32,
    restart_interval: usize,
    dc_tables: &[Option<Huffman>; 4],
    ac_tables: &[Option<Huffman>; 4],
) -> Result<usize> {
    let mut bits = Bits::new(data, start);
    for c in f.comps.iter_mut() {
        c.dc_pred = 0;
    }
    let mut eobrun: u32 = 0;
    let progressive = f.progressive;
    let decode_block = |bits: &mut Bits,
                        comp: &mut Component,
                        blk: usize,
                        dct: usize,
                        act: usize,
                        eobrun: &mut u32|
     -> Result<()> {
        let coefs = &mut comp.coefs[blk * 64..blk * 64 + 64];
        if !progressive {
            let dc = dc_tables[dct]
                .as_ref()
                .ok_or(CodecError::Invalid("missing DC table"))?;
            let ac = ac_tables[act]
                .as_ref()
                .ok_or(CodecError::Invalid("missing AC table"))?;
            let t = bits.decode(dc)? as u32;
            comp.dc_pred += bits.receive_extend(t)?;
            coefs[0] = comp.dc_pred as i16;
            let mut k = 1;
            while k < 64 {
                let rs = bits.decode(ac)?;
                let (r, s) = ((rs >> 4) as usize, (rs & 15) as u32);
                if s == 0 {
                    if r == 15 {
                        k += 16;
                        continue;
                    }
                    break;
                }
                k += r;
                if k > 63 {
                    break;
                }
                coefs[ZIGZAG[k]] = bits.receive_extend(s)? as i16;
                k += 1;
            }
            return Ok(());
        }
        if ss == 0 {
            // DC scan
            if ah == 0 {
                let dc = dc_tables[dct]
                    .as_ref()
                    .ok_or(CodecError::Invalid("missing DC table"))?;
                let t = bits.decode(dc)? as u32;
                comp.dc_pred += bits.receive_extend(t)?;
                coefs[0] = (comp.dc_pred << al) as i16;
            } else if bits.bit() {
                coefs[0] |= (1 << al) as i16;
            }
            return Ok(());
        }
        let ac = ac_tables[act]
            .as_ref()
            .ok_or(CodecError::Invalid("missing AC table"))?;
        if ah == 0 {
            if *eobrun > 0 {
                *eobrun -= 1;
                return Ok(());
            }
            let mut k = ss;
            while k <= se {
                let rs = bits.decode(ac)?;
                let (r, s) = ((rs >> 4) as u32, (rs & 15) as u32);
                if s == 0 {
                    if r < 15 {
                        *eobrun = (1 << r) - 1;
                        if r > 0 {
                            *eobrun += bits.bits(r);
                        }
                        break;
                    }
                    k += 16;
                } else {
                    k += r as usize;
                    if k > 63 {
                        break;
                    }
                    coefs[ZIGZAG[k]] = (bits.receive_extend(s)? << al) as i16;
                    k += 1;
                }
            }
            return Ok(());
        }
        // AC refinement
        let p1 = 1i16 << al;
        let refine = |bits: &mut Bits, c: &mut i16| {
            if bits.bit() && (*c & p1) == 0 {
                if *c > 0 {
                    *c += p1;
                } else {
                    *c -= p1;
                }
            }
        };
        let mut k = ss;
        if *eobrun > 0 {
            *eobrun -= 1;
            while k <= se {
                let z = ZIGZAG[k];
                if coefs[z] != 0 {
                    refine(bits, &mut coefs[z]);
                }
                k += 1;
            }
            return Ok(());
        }
        while k <= se {
            let rs = bits.decode(ac)?;
            let (mut r, s) = ((rs >> 4) as i32, (rs & 15) as u32);
            let mut val: i16 = 0;
            if s == 0 {
                if r < 15 {
                    *eobrun = (1u32 << r) - 1;
                    if r > 0 {
                        *eobrun += bits.bits(r as u32);
                    }
                    r = 64;
                }
            } else {
                val = if bits.bit() { p1 } else { -p1 };
            }
            while k <= se {
                let z = ZIGZAG[k];
                k += 1;
                if coefs[z] != 0 {
                    refine(bits, &mut coefs[z]);
                } else {
                    if r == 0 {
                        if val != 0 {
                            coefs[z] = val;
                        }
                        break;
                    }
                    r -= 1;
                }
            }
        }
        Ok(())
    };

    let mut count = 0usize;
    if scomps.len() == 1 {
        // non-interleaved: blocks covering the component's real size
        let (ci, dct, act) = scomps[0];
        let (hmax, vmax, width, height) = (f.hmax, f.vmax, f.width, f.height);
        let comp = &mut f.comps[ci];
        let cw = (width * comp.h).div_ceil(hmax).div_ceil(8);
        let chh = (height * comp.v).div_ceil(vmax).div_ceil(8);
        for by in 0..chh {
            for bx in 0..cw {
                if restart_interval > 0 && count > 0 && count % restart_interval == 0 {
                    bits.restart();
                    comp.dc_pred = 0;
                    eobrun = 0;
                }
                decode_block(&mut bits, comp, by * comp.bw + bx, dct, act, &mut eobrun)?;
                count += 1;
            }
        }
    } else {
        for my in 0..f.mcuy {
            for mx in 0..f.mcux {
                if restart_interval > 0 && count > 0 && count % restart_interval == 0 {
                    bits.restart();
                    for c in f.comps.iter_mut() {
                        c.dc_pred = 0;
                    }
                    eobrun = 0;
                }
                for &(ci, dct, act) in scomps {
                    let comp = &mut f.comps[ci];
                    for v in 0..comp.v {
                        for h in 0..comp.h {
                            let blk = (my * comp.v + v) * comp.bw + mx * comp.h + h;
                            decode_block(&mut bits, comp, blk, dct, act, &mut eobrun)?;
                        }
                    }
                }
                count += 1;
            }
        }
    }
    // position after the entropy-coded data (at the next marker)
    let mut p = bits.pos;
    while p + 1 < data.len()
        && !(data[p] == 0xFF && data[p + 1] != 0 && !(0xD0..=0xD7).contains(&data[p + 1]))
    {
        p += 1;
    }
    Ok(p)
}

/// Dequantize + inverse DCT every block into a component plane.
fn idct_plane(c: &Component, q: &[u16; 64]) -> Vec<u8> {
    use std::sync::OnceLock;
    static COS: OnceLock<[[f32; 8]; 8]> = OnceLock::new();
    let cos = COS.get_or_init(|| {
        let mut t = [[0f32; 8]; 8];
        for (x, row) in t.iter_mut().enumerate() {
            for (u, v) in row.iter_mut().enumerate() {
                let cu = if u == 0 {
                    std::f32::consts::FRAC_1_SQRT_2
                } else {
                    1.0
                };
                *v = cu * (((2 * x + 1) as f32 * u as f32 * std::f32::consts::PI) / 16.0).cos()
                    / 2.0;
            }
        }
        t
    });
    let w = c.bw * 8;
    let mut out = vec![0u8; w * c.bh * 8];
    let mut tmp = [0f32; 64];
    for by in 0..c.bh {
        for bx in 0..c.bw {
            let blk = &c.coefs[(by * c.bw + bx) * 64..][..64];
            // rows: tmp[y][x] = sum_u cos[x][u] * F[v=y][u]
            for v in 0..8 {
                let row = &blk[v * 8..v * 8 + 8];
                if row.iter().all(|&x| x == 0) {
                    tmp[v * 8..v * 8 + 8].fill(0.0);
                    continue;
                }
                let deq: [f32; 8] = std::array::from_fn(|u| row[u] as f32 * q[v * 8 + u] as f32);
                for x in 0..8 {
                    let mut s = 0.0;
                    for u in 0..8 {
                        s += cos[x][u] * deq[u];
                    }
                    tmp[v * 8 + x] = s;
                }
            }
            for x in 0..8 {
                for y in 0..8 {
                    let mut s = 0.0;
                    for v in 0..8 {
                        s += cos[y][v] * tmp[v * 8 + x];
                    }
                    let px = (s + 128.0).round().clamp(0.0, 255.0) as u8;
                    out[(by * 8 + y) * w + bx * 8 + x] = px;
                }
            }
        }
    }
    out
}

fn color_convert(f: &Frame, planes: &[Vec<u8>], adobe: Option<u8>, jfif: bool) -> RgbaImage {
    let (w, h) = (f.width, f.height);
    let mut out = vec![255u8; w * h * 4];
    // sample component `ci` at image pixel (x, y) with bilinear upsampling
    let sample = |ci: usize, x: usize, y: usize| -> f32 {
        let c = &f.comps[ci];
        let pw = c.bw * 8;
        let ph = c.bh * 8;
        let plane = &planes[ci];
        if c.h == f.hmax && c.v == f.vmax {
            return plane[y * pw + x] as f32;
        }
        let sx = ((x as f32 + 0.5) * c.h as f32 / f.hmax as f32 - 0.5).max(0.0);
        let sy = ((y as f32 + 0.5) * c.v as f32 / f.vmax as f32 - 0.5).max(0.0);
        let (x0, y0) = (sx as usize, sy as usize);
        let (x1, y1) = ((x0 + 1).min(pw - 1), (y0 + 1).min(ph - 1));
        let (tx, ty) = (sx - x0 as f32, sy - y0 as f32);
        let p = |xx: usize, yy: usize| plane[yy * pw + xx] as f32;
        (p(x0, y0) * (1.0 - tx) + p(x1, y0) * tx) * (1.0 - ty)
            + (p(x0, y1) * (1.0 - tx) + p(x1, y1) * tx) * ty
    };
    let n = f.comps.len();
    // 3 components are YCbCr unless an Adobe marker says RGB (transform 0)
    // or the component ids spell "RGB".
    let rgb_ids = n == 3 && f.comps[0].id == b'R' && f.comps[1].id == b'G' && f.comps[2].id == b'B';
    let ycc = n == 3 && !rgb_ids && (jfif || adobe != Some(0));
    for y in 0..h {
        for x in 0..w {
            let o = (y * w + x) * 4;
            let px: [u8; 3] = match n {
                1 | 2 => {
                    let g = sample(0, x, y) as u8;
                    [g, g, g]
                }
                3 => {
                    let (a, b, c) = (sample(0, x, y), sample(1, x, y), sample(2, x, y));
                    if ycc {
                        ycc_to_rgb(a, b, c)
                    } else {
                        [a as u8, b as u8, c as u8]
                    }
                }
                _ => {
                    let (mut c, mut m, mut yy, k) = (
                        sample(0, x, y),
                        sample(1, x, y),
                        sample(2, x, y),
                        sample(3, x, y),
                    );
                    if adobe == Some(2) {
                        let rgb = ycc_to_rgb(c, m, yy);
                        c = rgb[0] as f32;
                        m = rgb[1] as f32;
                        yy = rgb[2] as f32;
                    }
                    // Adobe CMYK JPEGs store inverted values
                    let conv = |v: f32| (v * k / 255.0).round().clamp(0.0, 255.0) as u8;
                    [conv(c), conv(m), conv(yy)]
                }
            };
            out[o..o + 3].copy_from_slice(&px);
        }
    }
    RgbaImage {
        width: w as u32,
        height: h as u32,
        data: out,
    }
}

fn ycc_to_rgb(y: f32, cb: f32, cr: f32) -> [u8; 3] {
    let cb = cb - 128.0;
    let cr = cr - 128.0;
    let r = y + 1.402 * cr;
    let g = y - 0.344_136 * cb - 0.714_136 * cr;
    let b = y + 1.772 * cb;
    [
        r.round().clamp(0.0, 255.0) as u8,
        g.round().clamp(0.0, 255.0) as u8,
        b.round().clamp(0.0, 255.0) as u8,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_are_turned_upright() {
        // 2 by 3 pixels, numbered along the rows
        let img = |w, h, list: [u8; 6]| RgbaImage {
            width: w,
            height: h,
            data: list.iter().flat_map(|v| [*v; 4]).collect(),
        };
        let numbers = |i: RgbaImage| {
            let list: Vec<u8> = i.data.chunks(4).map(|p| p[0]).collect();
            (i.width, list)
        };
        let from = [1, 2, 3, 4, 5, 6];
        for (o, w, to) in [
            (1, 2, from),
            (2, 2, [2, 1, 4, 3, 6, 5]),
            (3, 2, [6, 5, 4, 3, 2, 1]),
            (4, 2, [5, 6, 3, 4, 1, 2]),
            (5, 3, [1, 3, 5, 2, 4, 6]),
            (6, 3, [5, 3, 1, 6, 4, 2]),
            (7, 3, [6, 4, 2, 5, 3, 1]),
            (8, 3, [2, 4, 6, 1, 3, 5]),
        ] {
            let got = numbers(upright(img(2, 3, from), o));
            assert_eq!(got, (w, to.to_vec()), "{o}");
        }
        let exif = |big: bool, tag: u16, v: u16| {
            let two = |v: u16| {
                if big {
                    v.to_be_bytes()
                } else {
                    v.to_le_bytes()
                }
            };
            let mut b = b"Exif\0\0".to_vec();
            b.extend(if big {
                b"MM\0*\0\0\0\x08"
            } else {
                b"II*\0\x08\0\0\0"
            });
            b.extend(two(1));
            b.extend(two(tag));
            b.extend(two(3));
            b.extend([0; 4]);
            b.extend(two(v));
            b
        };
        assert_eq!(orientation(&exif(true, 0x112, 6)), 6);
        assert_eq!(orientation(&exif(false, 0x112, 8)), 8);
        assert_eq!(orientation(&exif(false, 0x112, 9)), 1);
        assert_eq!(orientation(&exif(false, 0x110, 3)), 1);
        assert_eq!(orientation(&exif(false, 0x112, 8)[..20]), 1);
        assert_eq!(orientation(b"http"), 1);
    }
}
