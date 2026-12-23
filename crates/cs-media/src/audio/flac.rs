//! FLAC (RFC 9639).

use super::Decoder;
use crate::util::BitsMsb;
use crate::{Error, Result};

#[derive(Clone, Copy, Debug)]
pub struct StreamInfo {
    pub rate: u32,
    pub channels: u32,
    pub bits: u32,
    /// Total samples; 0 if unknown.
    pub samples: u64,
    /// Samples per frame, when all frames but the last have the same.
    pub fixed_block: Option<u32>,
    pub min_frame: usize,
}

impl StreamInfo {
    pub fn parse(d: &[u8]) -> Result<StreamInfo> {
        if d.len() < 34 {
            return Err(Error::Eof);
        }
        let mut b = BitsMsb::new(d);
        let min = b.get(16);
        let max = b.get(16);
        let min_frame = b.get(24) as usize;
        b.get(24);
        let rate = b.get(20);
        let channels = b.get(3) + 1;
        let bits = b.get(5) + 1;
        let samples = (b.get(4) as u64) << 32 | b.get(32) as u64;
        if rate == 0 || bits < 4 {
            return Err(Error::Invalid("FLAC STREAMINFO"));
        }
        Ok(StreamInfo {
            rate,
            channels,
            bits,
            samples,
            fixed_block: (min == max && min > 0).then_some(min),
            min_frame: min_frame.min(1 << 16),
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FrameHeader {
    /// Number of the first sample.
    pub sample: u64,
    pub block: u32,
    pub size: usize,
    channels: u32,
    /// 0: independent, 1: left/side, 2: side/right, 3: mid/side.
    stereo: u32,
    bits: u32,
}

/// Parse a frame header and check its CRC.
pub fn frame_header(d: &[u8], info: &StreamInfo) -> Result<FrameHeader> {
    const BAD: Error = Error::Invalid("FLAC frame header");
    let mut b = BitsMsb::new(d);
    if b.get(15) != 0x7ffc {
        return Err(BAD);
    }
    let variable = b.flag();
    let block = b.get(4);
    let rate = b.get(4);
    let assignment = b.get(4);
    let bits = b.get(3);
    if b.flag() || block == 0 || rate == 15 || assignment > 10 {
        return Err(BAD);
    }
    // the frame or sample number, coded like UTF-8 up to 36 bits
    let first = b.get(8);
    let extra = match (first as u8).leading_ones() {
        0 => 0,
        n @ 2..=7 => n - 1,
        _ => return Err(BAD),
    };
    let mut number = if extra == 0 {
        first as u64
    } else {
        first as u64 & (0x3f >> extra)
    };
    for _ in 0..extra {
        let x = b.get(8);
        if x & 0xc0 != 0x80 {
            return Err(BAD);
        }
        number = number << 6 | (x & 0x3f) as u64;
    }
    let block = match block {
        1 => 192,
        2..=5 => 576 << (block - 2),
        6 => b.get(8) + 1,
        7 => b.get(16) + 1,
        n => 256 << (n - 8),
    };
    match rate {
        12 => {
            b.get(8);
        }
        13 | 14 => {
            b.get(16);
        }
        _ => {}
    }
    let end = b.pos / 8;
    if end >= d.len() {
        return Err(Error::Eof);
    }
    let crc = d[..end].iter().fold(0u8, |mut c, &x| {
        c ^= x;
        for _ in 0..8 {
            c = c << 1 ^ if c & 0x80 != 0 { 7 } else { 0 };
        }
        c
    });
    if crc != d[end] {
        return Err(BAD);
    }
    let bits = match bits {
        0 => info.bits,
        1 => 8,
        2 => 12,
        4 => 16,
        5 => 20,
        6 => 24,
        7 => 32,
        _ => return Err(BAD),
    };
    Ok(FrameHeader {
        sample: if variable {
            number
        } else {
            number * info.fixed_block.unwrap_or(block) as u64
        },
        block,
        size: end + 1,
        channels: if assignment < 8 { assignment + 1 } else { 2 },
        stereo: assignment.saturating_sub(7),
        bits,
    })
}

pub(super) struct FlacDecoder {
    info: StreamInfo,
    channels: usize,
    work: Vec<Vec<i64>>,
}

impl FlacDecoder {
    pub fn new(extra: &[u8], channels: u32) -> Result<FlacDecoder> {
        Ok(FlacDecoder {
            info: StreamInfo::parse(extra)?,
            channels: channels as usize,
            work: Vec::new(),
        })
    }
}

impl Decoder for FlacDecoder {
    fn decode(&mut self, d: &[u8], out: &mut Vec<f32>) -> Result<()> {
        let h = frame_header(d, &self.info)?;
        let mut b = BitsMsb::new(d);
        b.pos = h.size * 8;
        let n = h.block as usize;
        self.work.resize(h.channels as usize, Vec::new());
        for (c, w) in self.work.iter_mut().enumerate() {
            let side = matches!((h.stereo, c), (1, 1) | (2, 0) | (3, 1));
            subframe(&mut b, h.bits + side as u32, n, w)?;
        }
        if b.overrun() {
            return Err(Error::Eof);
        }
        if let [x, y] = &mut self.work[..] {
            for (x, y) in x.iter_mut().zip(y) {
                (*x, *y) = match h.stereo {
                    0 => (*x, *y),
                    1 => (*x, *x - *y),
                    2 => (*x + *y, *y),
                    _ => {
                        let m = *x << 1 | (*y & 1);
                        ((m + *y) >> 1, (m - *y) >> 1)
                    }
                };
            }
        }
        let k = 1.0 / (1u64 << (h.bits - 1)) as f32;
        let from = self.work.len();
        out.reserve(n * self.channels);
        for i in 0..n {
            for c in 0..self.channels {
                out.push((self.work[c.min(from - 1)][i] as f32 * k).clamp(-1.0, 1.0));
            }
        }
        Ok(())
    }
    fn reset(&mut self) {}
}

fn unary(b: &mut BitsMsb) -> Result<u32> {
    let mut n = 0;
    loop {
        let z = b.peek32().leading_zeros();
        if z < 32 {
            b.pos += z as usize + 1;
            return Ok(n + z);
        }
        b.pos += 32;
        n += 32;
        if b.overrun() {
            return Err(Error::Eof);
        }
    }
}

fn wide(b: &mut BitsMsb, bits: u32) -> i64 {
    if bits <= 32 {
        b.signed(bits) as i64
    } else {
        // 33 bits: the side channel of 32-bit audio
        let hi = b.signed(bits - 16) as i64;
        hi << 16 | b.get(16) as i64
    }
}

fn subframe(b: &mut BitsMsb, bits: u32, n: usize, out: &mut Vec<i64>) -> Result<()> {
    const BAD: Error = Error::Invalid("FLAC subframe");
    if b.flag() {
        return Err(BAD);
    }
    let kind = b.get(6);
    let wasted = if b.flag() { unary(b)? + 1 } else { 0 };
    if wasted >= bits {
        return Err(BAD);
    }
    let bits = bits - wasted;
    out.clear();
    match kind {
        0 => {
            let v = wide(b, bits);
            out.resize(n, v);
        }
        1 => {
            if b.pos + n * bits as usize > b.len_bits() {
                return Err(Error::Eof);
            }
            out.extend((0..n).map(|_| wide(b, bits)));
        }
        8..=12 => {
            let order = kind as usize - 8;
            if order > n {
                return Err(BAD);
            }
            out.extend((0..order).map(|_| wide(b, bits)));
            residual(b, n, order, out)?;
            const FIXED: [&[i64]; 5] = [&[], &[1], &[2, -1], &[3, -3, 1], &[4, -6, 4, -1]];
            predict(out, FIXED[order], 0);
        }
        32.. => {
            let order = kind as usize - 31;
            if order > n {
                return Err(BAD);
            }
            out.extend((0..order).map(|_| wide(b, bits)));
            let precision = b.get(4) + 1;
            let shift = b.signed(5);
            if precision == 16 || shift < 0 {
                return Err(BAD);
            }
            let mut coef = [0i64; 32];
            for c in &mut coef[..order] {
                *c = b.signed(precision) as i64;
            }
            residual(b, n, order, out)?;
            predict(out, &coef[..order], shift as u32);
        }
        _ => return Err(BAD),
    }
    if wasted > 0 {
        for v in out.iter_mut() {
            *v <<= wasted;
        }
    }
    Ok(())
}

/// Turn residuals into samples, in place.
fn predict(s: &mut [i64], coef: &[i64], shift: u32) {
    let order = coef.len();
    for i in order..s.len() {
        let (past, now) = s.split_at_mut(i);
        let sum = past[i - order..]
            .iter()
            .rev()
            .zip(coef)
            .fold(0i64, |a, (x, c)| a.wrapping_add(x.wrapping_mul(*c)));
        // valid files stay within 33 bits; the wrap keeps others in range
        let v = now[0].wrapping_add(sum >> shift);
        now[0] = v << 30 >> 30;
    }
}

fn residual(b: &mut BitsMsb, n: usize, order: usize, out: &mut Vec<i64>) -> Result<()> {
    const BAD: Error = Error::Invalid("FLAC residual");
    let width = match b.get(2) {
        0 => 4,
        1 => 5,
        _ => return Err(BAD),
    };
    let parts = 1usize << b.get(4);
    if n % parts != 0 || n / parts < order {
        return Err(BAD);
    }
    for p in 0..parts {
        let count = n / parts - if p == 0 { order } else { 0 };
        let k = b.get(width);
        if k == (1 << width) - 1 {
            let raw = b.get(5);
            if b.pos + count * raw as usize > b.len_bits() {
                return Err(Error::Eof);
            }
            out.extend((0..count).map(|_| b.signed(raw) as i64));
        } else {
            if b.pos + count * (k as usize + 1) > b.len_bits() {
                return Err(Error::Eof);
            }
            for _ in 0..count {
                let q = unary(b)?;
                let v = (q as u64) << k | b.get(k) as u64;
                out.push((v >> 1) as i64 ^ -((v & 1) as i64));
            }
        }
    }
    Ok(())
}
