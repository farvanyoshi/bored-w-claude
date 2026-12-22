//! bzip2 decoder. Blocks don't depend on each other, so [`Reader`] decodes
//! several at once.

use std::io;

use crate::{CodecError, Result};

const BLOCK: u64 = 0x3141_5926_5359;
const END: u64 = 0x1772_4538_5090;
const GROUP: usize = 50;
const MAX_LEN: usize = 20;
const FAST: u32 = 10;

const CRC: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = (i as u32) << 24;
        let mut k = 0;
        while k < 8 {
            c = (c << 1) ^ (0x04c1_1db7 & 0u32.wrapping_sub(c >> 31));
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

/// Most-significant-bit-first reader. Bits past the end are zero; `check`
/// reports having used any.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    /// The next 32 bits, not consumed.
    #[inline]
    fn peek(&self) -> u32 {
        let i = self.pos / 8;
        let v = match self.data.get(i..i + 8) {
            Some(b) => u64::from_be_bytes(b.try_into().unwrap()),
            None => (0..8).fold(0, |v, k| {
                v << 8 | u64::from(self.data.get(i + k).copied().unwrap_or(0))
            }),
        };
        (v << (self.pos % 8) >> 32) as u32
    }
    #[inline]
    fn take(&mut self, n: u32) -> u32 {
        let v = self.peek() >> (32 - n);
        self.pos += n as usize;
        v
    }
    fn take48(&mut self) -> u64 {
        u64::from(self.take(24)) << 24 | u64::from(self.take(24))
    }
    fn check(&self) -> Result<()> {
        if self.pos > self.data.len() * 8 {
            return Err(CodecError::Truncated);
        }
        Ok(())
    }
}

/// A canonical Huffman code: a direct table for short codes and the usual
/// limit/base search for the rest.
struct Code {
    /// `symbol << 5 | length`, 0 for longer codes.
    fast: Vec<u16>,
    /// First code after those of each length, left-aligned to 32 bits.
    limit: [u64; MAX_LEN + 1],
    /// Index into `symbols` minus the first code, per length.
    base: [i32; MAX_LEN + 1],
    symbols: Vec<u16>,
}

impl Code {
    fn new(lengths: &[u8]) -> Code {
        let mut c = Code {
            fast: vec![0; 1 << FAST],
            limit: [0; MAX_LEN + 1],
            base: [0; MAX_LEN + 1],
            symbols: Vec::with_capacity(lengths.len()),
        };
        let mut code = 0u32;
        for len in 1..=MAX_LEN {
            code <<= 1;
            c.base[len] = c.symbols.len() as i32 - code as i32;
            for (sym, _) in lengths.iter().enumerate().filter(|(_, l)| **l == len as u8) {
                if len as u32 <= FAST {
                    let first = (code as usize) << (FAST as usize - len);
                    let run = first..first + (1 << (FAST as usize - len));
                    // an over-full code runs past the table: its extra
                    // codes can't be reached
                    if let Some(f) = c.fast.get_mut(run) {
                        f.fill((sym as u16) << 5 | len as u16);
                    }
                }
                c.symbols.push(sym as u16);
                code += 1;
            }
            c.limit[len] = u64::from(code) << (32 - len);
        }
        c
    }

    #[inline]
    fn read(&self, b: &mut Bits) -> Result<usize> {
        let v = b.peek();
        let f = self.fast[(v >> (32 - FAST)) as usize];
        if f != 0 {
            b.pos += usize::from(f & 31);
            return Ok(usize::from(f >> 5));
        }
        for len in 1..=MAX_LEN {
            if u64::from(v) < self.limit[len] {
                b.pos += len;
                let i = (v >> (32 - len)) as i32 + self.base[len];
                return self
                    .symbols
                    .get(i as usize)
                    .map(|s| usize::from(*s))
                    .ok_or(CodecError::Invalid("bzip2 code"));
            }
        }
        Err(CodecError::Invalid("bzip2 code"))
    }
}

/// A decoded block.
struct Block {
    data: Vec<u8>,
    crc: u32,
    /// Bit position after the block.
    end: usize,
}

/// Decode the block whose magic number is at bit `pos`. `max` is the block
/// size the stream header allows.
fn block(data: &[u8], pos: usize, max: usize) -> Result<Block> {
    let invalid = |s| Err(CodecError::Invalid(s));
    let mut b = Bits { data, pos };
    if b.take48() != BLOCK {
        return invalid("bzip2 block magic");
    }
    let want_crc = b.take(32);
    if b.take(1) != 0 {
        return Err(CodecError::Unsupported("randomised bzip2 block"));
    }
    let origin = b.take(24) as usize;

    // the bytes in use, as the initial move-to-front list
    let mut mtf = Vec::with_capacity(256);
    let used = b.take(16);
    for hi in 0..16u32 {
        if used >> (15 - hi) & 1 != 0 {
            let row = b.take(16);
            mtf.extend(
                (0..16u32)
                    .filter(|lo| row >> (15 - lo) & 1 != 0)
                    .map(|lo| (hi * 16 + lo) as u8),
            );
        }
    }
    let end_symbol = mtf.len() + 1;
    if mtf.is_empty() {
        return invalid("bzip2 block without symbols");
    }

    let tables = b.take(3) as usize;
    let selector_count = b.take(15) as usize;
    if !(2..=6).contains(&tables) || selector_count == 0 {
        return invalid("bzip2 Huffman table count");
    }
    let mut order = [0u8, 1, 2, 3, 4, 5];
    let mut selectors = Vec::with_capacity(selector_count);
    for _ in 0..selector_count {
        let j = b.peek().leading_ones() as usize;
        if j >= tables {
            return invalid("bzip2 selector");
        }
        b.pos += j + 1;
        order[..=j].rotate_right(1);
        selectors.push(order[0]);
    }
    let mut codes = Vec::with_capacity(tables);
    for _ in 0..tables {
        let mut len = b.take(5);
        let mut lengths = [0u8; 258];
        for l in &mut lengths[..=end_symbol] {
            loop {
                if !(1..=MAX_LEN as u32).contains(&len) {
                    return invalid("bzip2 code length");
                }
                match b.take(1) {
                    0 => break,
                    _ => len = len + 1 - 2 * b.take(1),
                }
            }
            *l = len as u8;
        }
        codes.push(Code::new(&lengths[..=end_symbol]));
        b.check()?;
    }

    // Huffman, zero runs and move-to-front; the byte goes in the low 8 bits
    let mut tt: Vec<u32> = Vec::with_capacity(max);
    let mut counts = [0u32; 256];
    let (mut run, mut weight) = (0usize, 1usize);
    'groups: for s in selectors {
        let code = &codes[usize::from(s)];
        for _ in 0..GROUP {
            let sym = code.read(&mut b)?;
            if sym <= 1 {
                run += weight << sym;
                weight <<= 1;
                if run > max {
                    return invalid("bzip2 run too long");
                }
                continue;
            }
            if run > 0 {
                if tt.len() + run > max {
                    return invalid("bzip2 block too long");
                }
                tt.resize(tt.len() + run, u32::from(mtf[0]));
                counts[usize::from(mtf[0])] += run as u32;
                (run, weight) = (0, 1);
            }
            if sym == end_symbol {
                weight = 0; // reached the end symbol
                break 'groups;
            }
            if tt.len() == max {
                return invalid("bzip2 block too long");
            }
            mtf[..sym].rotate_right(1);
            tt.push(u32::from(mtf[0]));
            counts[usize::from(mtf[0])] += 1;
        }
        b.check()?;
    }
    b.check()?;
    if weight != 0 {
        return invalid("bzip2 block without an end");
    }
    if origin >= tt.len() {
        return invalid("bzip2 origin");
    }

    // inverse Burrows-Wheeler: the next position goes in the high 24 bits
    let mut sum = 0;
    for c in &mut counts {
        sum += std::mem::replace(c, sum);
    }
    for i in 0..tt.len() {
        let c = &mut counts[(tt[i] & 0xff) as usize];
        tt[*c as usize] |= (i as u32) << 8;
        *c += 1;
    }

    // four equal bytes are followed by a count of more
    let mut out = Vec::with_capacity(tt.len() + tt.len() / 8);
    let mut at = tt[origin] >> 8;
    let (mut last, mut same) = (256u32, 0);
    for _ in 0..tt.len() {
        let v = tt[at as usize];
        at = v >> 8;
        let c = v & 0xff;
        if same == 4 {
            out.resize(out.len() + c as usize, last as u8);
            same = 0;
            last = 256;
            continue;
        }
        same = if c == last { same + 1 } else { 1 };
        last = c;
        out.push(c as u8);
    }
    let crc = !out
        .iter()
        .fold(!0u32, |c, b| c << 8 ^ CRC[((c >> 24) as u8 ^ b) as usize]);
    if crc != want_crc {
        return invalid("bzip2 block checksum");
    }
    Ok(Block {
        data: out,
        crc,
        end: b.pos,
    })
}

/// Up to `n` bit positions, from `pos` on, that look like block starts.
fn candidates(data: &[u8], pos: usize, n: usize) -> Vec<usize> {
    let mut found = Vec::new();
    let mut i = pos / 8;
    while found.len() < n && i + 8 <= data.len() {
        // bytes 1 and 2 lie inside the magic number at every bit offset
        let mid = u16::from_be_bytes([data[i + 1], data[i + 2]]);
        for shift in 0..8 {
            if mid == (BLOCK >> (24 + shift)) as u16 {
                let v = u64::from_be_bytes(data[i..i + 8].try_into().unwrap());
                if v << shift >> 16 == BLOCK && i * 8 + shift >= pos {
                    found.push(i * 8 + shift);
                }
            }
        }
        i += 1;
    }
    found
}

/// Decompresses a bzip2 file held in memory.
pub struct Reader<'a> {
    data: &'a [u8],
    threads: usize,
    /// Bit position of the next block, or `None` before a stream header.
    pos: Option<usize>,
    /// Byte position of the next stream header.
    stream: usize,
    max: usize,
    crc: u32,
    ready: std::collections::VecDeque<Vec<u8>>,
    /// Bytes of `ready[0]` already handed out.
    used: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8], threads: usize) -> Reader<'a> {
        Reader {
            data,
            threads: threads.max(1),
            pos: None,
            stream: 0,
            max: 0,
            crc: 0,
            ready: Default::default(),
            used: 0,
        }
    }

    /// Decode the next blocks into `ready`. False at the end of the file.
    fn fill(&mut self) -> Result<bool> {
        let Some(pos) = self.pos else {
            // trailing bytes that don't start a stream are ignored, as
            // bzip2 does
            return match self.data.get(self.stream..self.stream + 4) {
                Some(&[b'B', b'Z', b'h', level @ b'1'..=b'9']) => {
                    self.max = usize::from(level - b'0') * 100_000;
                    self.pos = Some((self.stream + 4) * 8);
                    self.crc = 0;
                    Ok(true)
                }
                _ if self.stream == 0 => Err(CodecError::Invalid("not a bzip2 file")),
                _ => Ok(false),
            };
        };
        let mut b = Bits {
            data: self.data,
            pos,
        };
        if b.take48() == END {
            if b.take(32) != self.crc {
                return Err(CodecError::Invalid("bzip2 stream checksum"));
            }
            b.check()?;
            self.stream = b.pos.div_ceil(8);
            self.pos = None;
            return Ok(true);
        }
        let mut starts = candidates(self.data, pos, self.threads);
        if starts.first() != Some(&pos) {
            // not a block: this reports what is wrong
            starts = vec![pos];
        }
        let (data, max) = (self.data, self.max);
        let blocks: Vec<Result<Block>> = std::thread::scope(|s| {
            let jobs: Vec<_> = starts
                .iter()
                .map(|&p| s.spawn(move || block(data, p, max)))
                .collect();
            jobs.into_iter()
                .map(|j| {
                    j.join()
                        .unwrap_or(Err(CodecError::Invalid("bzip2 decoder")))
                })
                .collect()
        });
        let mut next = pos;
        for (start, result) in starts.into_iter().zip(blocks) {
            // a start inside the previous block was a coincidence; one
            // further on belongs to another stream
            if start != next {
                continue;
            }
            let b = result?;
            self.crc = self.crc.rotate_left(1) ^ b.crc;
            next = b.end;
            self.ready.push_back(b.data);
        }
        self.pos = Some(next);
        Ok(true)
    }
}

impl io::Read for Reader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if let Some(front) = self.ready.front() {
                let left = &front[self.used..];
                if !left.is_empty() {
                    let n = left.len().min(buf.len());
                    buf[..n].copy_from_slice(&left[..n]);
                    self.used += n;
                    return Ok(n);
                }
                self.ready.pop_front();
                self.used = 0;
            } else if !self
                .fill()
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
            {
                return Ok(0);
            }
        }
    }
}

/// Decompress a whole file.
pub fn decompress(data: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    io::Read::read_to_end(&mut Reader::new(data, 1), &mut out)?;
    Ok(out)
}
