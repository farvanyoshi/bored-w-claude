//! Zstandard decoder (RFC 8878): raw, RLE and compressed blocks, Huffman
//! and FSE entropy coding, repeat offsets, content checksums, skippable
//! and concatenated frames. No dictionaries (a page's `Content-Encoding:
//! zstd` never uses one) and no encoder.

use std::sync::OnceLock;

use crate::{CodecError, Result};

const MAGIC: u32 = 0xFD2F_B528;
/// No block, compressed or not, holds more than this.
const MAX_BLOCK: usize = 128 << 10;
const MAX_HUFFMAN_BITS: u32 = 11;

const fn bad<T>(what: &'static str) -> Result<T> {
    Err(CodecError::Invalid(what))
}

/// Does `data` start with a Zstandard frame?
pub fn is_zstd(data: &[u8]) -> bool {
    data.starts_with(&MAGIC.to_le_bytes())
}

pub fn decompress(data: &[u8]) -> Result<Vec<u8>> {
    decompress_limit(data, crate::inflate::DEFAULT_LIMIT)
}

/// Decompress every frame in `data`; more than `limit` bytes of output is
/// [`CodecError::TooLarge`].
pub fn decompress_limit(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut r = Bytes(data);
    loop {
        let magic = r.le(4)? as u32;
        if magic & 0xFFFF_FFF0 == 0x184D_2A50 {
            let n = r.le(4)? as usize;
            r.take(n)?;
        } else if magic == MAGIC {
            frame(&mut r, &mut out, limit)?;
        } else {
            return bad("zstd magic");
        }
        if r.0.is_empty() {
            return Ok(out);
        }
    }
}

/// A forward byte reader.
struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.0.len() {
            return Err(CodecError::Truncated);
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    /// A little-endian integer of `n` (<= 8) bytes.
    fn le(&mut self, n: usize) -> Result<u64> {
        Ok(self
            .take(n)?
            .iter()
            .rev()
            .fold(0, |v, b| v << 8 | *b as u64))
    }
}

/// What one block leaves for the next ones of its frame.
struct State {
    huffman: Option<Huffman>,
    ll: Option<Fse>,
    of: Option<Fse>,
    ml: Option<Fse>,
    reps: [usize; 3],
    literals: Vec<u8>,
}

fn frame(r: &mut Bytes, out: &mut Vec<u8>, limit: usize) -> Result<()> {
    let desc = r.byte()?;
    if desc & 0x08 != 0 {
        return bad("zstd frame header");
    }
    let single = desc & 0x20 != 0;
    if !single {
        r.byte()?; // window size: the whole output is kept, so any will do
    }
    if r.le([0, 1, 2, 4][desc as usize & 3])? != 0 {
        return Err(CodecError::Unsupported("zstd dictionary"));
    }
    let size = match desc >> 6 {
        0 if single => Some(r.le(1)?),
        0 => None,
        1 => Some(r.le(2)? + 256),
        2 => Some(r.le(4)?),
        _ => Some(r.le(8)?),
    };
    let start = out.len();
    if let Some(n) = size {
        if n > (limit - start) as u64 {
            return Err(CodecError::TooLarge);
        }
        // a header can claim anything: trust it only so far
        out.reserve((n as usize).min(r.0.len().saturating_mul(8)));
    }
    let mut st = State {
        huffman: None,
        ll: None,
        of: None,
        ml: None,
        reps: [1, 4, 8],
        literals: Vec::new(),
    };
    loop {
        let head = r.le(3)? as usize;
        let n = head >> 3;
        if n > MAX_BLOCK {
            return bad("zstd block size");
        }
        match head >> 1 & 3 {
            0 => {
                let raw = r.take(n)?;
                room(out, n, limit)?;
                out.extend_from_slice(raw);
            }
            1 => {
                let b = r.byte()?;
                room(out, n, limit)?;
                out.resize(out.len() + n, b);
            }
            2 => block(r.take(n)?, &mut st, out, start, limit)?,
            _ => return bad("zstd block type"),
        }
        if head & 1 != 0 {
            break;
        }
    }
    if size.is_some_and(|n| n != (out.len() - start) as u64) {
        return bad("zstd content size");
    }
    if desc & 0x04 != 0 && r.le(4)? as u32 != xxh64(&out[start..]) as u32 {
        return bad("zstd checksum mismatch");
    }
    Ok(())
}

fn room(out: &[u8], n: usize, limit: usize) -> Result<()> {
    if n > limit - out.len() {
        return Err(CodecError::TooLarge);
    }
    Ok(())
}

// ----------------------------------------------------------------- blocks

const LL_BASE: [u32; 36] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 18, 20, 22, 24, 28, 32, 40, 48, 64,
    128, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768, 65536,
];
const LL_BITS: [u8; 36] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 4, 6, 7, 8, 9, 10, 11,
    12, 13, 14, 15, 16,
];
const ML_BASE: [u32; 53] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27,
    28, 29, 30, 31, 32, 33, 34, 35, 37, 39, 41, 43, 47, 51, 59, 67, 83, 99, 131, 259, 515, 1027,
    2051, 4099, 8195, 16387, 32771, 65539,
];
const ML_BITS: [u8; 53] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    1, 1, 1, 1, 2, 2, 3, 3, 4, 4, 5, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
];
const LL_DEFAULT: [i16; 36] = [
    4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1,
    -1, -1, -1, -1,
];
const ML_DEFAULT: [i16; 53] = [
    1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
];
const OF_DEFAULT: [i16; 29] = [
    1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1,
];

fn block(data: &[u8], st: &mut State, out: &mut Vec<u8>, start: usize, limit: usize) -> Result<()> {
    let mut r = Bytes(data);
    literals(&mut r, st)?;
    let count = match r.byte()? as usize {
        n @ 0..=127 => n,
        255 => r.le(2)? as usize + 0x7F00,
        n => (n - 128) << 8 | r.byte()? as usize,
    };
    if count == 0 {
        if !r.0.is_empty() {
            return bad("zstd sequences");
        }
        room(out, st.literals.len(), limit)?;
        out.extend_from_slice(&st.literals);
        return Ok(());
    }
    static DEFAULTS: OnceLock<[Fse; 3]> = OnceLock::new();
    let defaults = DEFAULTS.get_or_init(|| {
        [
            Fse::new(&LL_DEFAULT, 6),
            Fse::new(&OF_DEFAULT, 5),
            Fse::new(&ML_DEFAULT, 6),
        ]
    });
    let modes = r.byte()?;
    if modes & 3 != 0 {
        return bad("zstd sequence modes");
    }
    table(&mut r, modes >> 6, &mut st.ll, &defaults[0], 9, 35)?;
    table(&mut r, modes >> 4 & 3, &mut st.of, &defaults[1], 8, 31)?;
    table(&mut r, modes >> 2 & 3, &mut st.ml, &defaults[2], 9, 52)?;
    let (Some(ll), Some(of), Some(ml)) = (&st.ll, &st.of, &st.ml) else {
        return bad("zstd repeated table");
    };

    let mut bits = RevBits::new(r.0)?;
    let mut ls = bits.read(ll.log) as usize;
    let mut os = bits.read(of.log) as usize;
    let mut ms = bits.read(ml.log) as usize;
    let mut lits = &st.literals[..];
    let block_start = out.len();
    for i in 0..count {
        let (l, o, m) = (ll.table[ls], of.table[os], ml.table[ms]);
        let value = (1usize << o.symbol) + bits.read(o.symbol as u32) as usize;
        let mlen = ML_BASE[m.symbol as usize] as usize
            + bits.read(ML_BITS[m.symbol as usize] as u32) as usize;
        let llen = LL_BASE[l.symbol as usize] as usize
            + bits.read(LL_BITS[l.symbol as usize] as u32) as usize;
        if i + 1 < count {
            ls = l.next as usize + bits.read(l.bits as u32) as usize;
            ms = m.next as usize + bits.read(m.bits as u32) as usize;
            os = o.next as usize + bits.read(o.bits as u32) as usize;
        }
        if bits.left < 0 {
            return Err(CodecError::Truncated);
        }

        let reps = &mut st.reps;
        let offset = if value > 3 {
            *reps = [value - 3, reps[0], reps[1]];
            reps[0]
        } else {
            // with no literals before the match, repeating the last offset
            // is pointless, so the codes mean the next ones
            let which = value - 1 + (llen == 0) as usize;
            let offset = match which {
                3 => reps[0] - 1,
                n => reps[n],
            };
            match which {
                0 => {}
                1 => reps.swap(0, 1),
                _ => *reps = [offset, reps[0], reps[1]],
            }
            offset
        };
        if llen > lits.len() {
            return bad("zstd literal length");
        }
        if out.len() - block_start + llen + mlen > MAX_BLOCK {
            return bad("zstd block too large");
        }
        room(out, llen + mlen, limit)?;
        let (now, rest) = lits.split_at(llen);
        out.extend_from_slice(now);
        lits = rest;
        // a zero offset (a repeat offset of 1, less 1) is invalid too
        if offset == 0 || offset > out.len() - start {
            return bad("zstd match offset");
        }
        copy_match(out, offset, mlen);
    }
    if bits.left != 0 {
        return bad("zstd sequence bits");
    }
    if out.len() - block_start + lits.len() > MAX_BLOCK {
        return bad("zstd block too large");
    }
    room(out, lits.len(), limit)?;
    out.extend_from_slice(lits);
    Ok(())
}

/// Append `n` bytes starting `offset` back; they may overlap.
fn copy_match(out: &mut Vec<u8>, offset: usize, n: usize) {
    let from = out.len() - offset;
    let mut left = n;
    while left > 0 {
        // the bytes from `from` on repeat with period `offset`, so each
        // round may copy all that is there: it doubles every time
        let take = left.min(out.len() - from);
        out.extend_from_within(from..from + take);
        left -= take;
    }
}

/// Read the table for one kind of sequence code.
fn table(
    r: &mut Bytes,
    mode: u8,
    slot: &mut Option<Fse>,
    default: &Fse,
    max_log: u32,
    max_symbol: u8,
) -> Result<()> {
    match mode {
        0 => *slot = Some(default.clone()),
        1 => {
            let symbol = r.byte()?;
            if symbol > max_symbol {
                return bad("zstd RLE code");
            }
            *slot = Some(Fse {
                log: 0,
                table: vec![Entry {
                    next: 0,
                    symbol,
                    bits: 0,
                }],
            });
        }
        2 => *slot = Some(Fse::read(r, max_log, max_symbol)?),
        _ => {} // the last block's
    }
    Ok(())
}

fn literals(r: &mut Bytes, st: &mut State) -> Result<()> {
    let b = *r.0.first().ok_or(CodecError::Truncated)?;
    let (kind, format) = (b & 3, b >> 2 & 3);
    st.literals.clear();
    if kind < 2 {
        let n = match format {
            0 | 2 => r.le(1)? >> 3,
            1 => r.le(2)? >> 4,
            _ => r.le(3)? >> 4,
        } as usize;
        if n > MAX_BLOCK {
            return bad("zstd literals size");
        }
        if kind == 0 {
            st.literals.extend_from_slice(r.take(n)?);
        } else {
            let b = r.byte()?;
            st.literals.resize(n, b);
        }
        return Ok(());
    }
    let (bytes, width) = [(3, 10), (3, 10), (4, 14), (5, 18)][format as usize];
    let head = r.le(bytes)? >> 4;
    let mask = (1u64 << width) - 1;
    let (n, packed) = ((head & mask) as usize, (head >> width & mask) as usize);
    if n > MAX_BLOCK {
        return bad("zstd literals size");
    }
    let mut src = Bytes(r.take(packed)?);
    if kind == 2 {
        st.huffman = Some(Huffman::read(&mut src)?);
    }
    let Some(h) = &st.huffman else {
        return bad("zstd repeated Huffman table");
    };
    let out = &mut st.literals;
    if format == 0 {
        return h.decode(src.0, n, out);
    }
    let mut sizes = [0; 3];
    for s in &mut sizes {
        *s = src.le(2)? as usize;
    }
    let each = n.div_ceil(4);
    if each * 3 > n {
        return bad("zstd literals size");
    }
    for s in sizes {
        h.decode(src.take(s)?, each, out)?;
    }
    h.decode(src.0, n - each * 3, out)
}

// --------------------------------------------------------------- bit input

/// Reads bits from the end of a slice backwards. The last byte's highest
/// set bit marks where the stream starts. Reading past the front gives
/// zeros and makes `left` negative.
struct RevBits<'a> {
    data: &'a [u8],
    left: isize,
}

impl<'a> RevBits<'a> {
    fn new(data: &'a [u8]) -> Result<RevBits<'a>> {
        match data.last() {
            None => Err(CodecError::Truncated),
            Some(0) => bad("zstd bit stream"),
            Some(b) => Ok(RevBits {
                data,
                left: data.len() as isize * 8 - 1 - b.leading_zeros() as isize,
            }),
        }
    }

    /// The 56 bits (or more) from bit `at` of the slice on.
    #[inline]
    fn word(&self, at: usize) -> u64 {
        let i = at / 8;
        let w = match self.data.get(i..i + 8) {
            Some(b) => u64::from_le_bytes(b.try_into().expect("8 bytes")),
            None => {
                let rest = self.data.get(i..).unwrap_or(&[]);
                rest.iter().rev().fold(0, |v, b| v << 8 | *b as u64)
            }
        };
        w >> (at % 8)
    }

    /// The next `n` (<= 32) bits, without consuming them.
    #[inline]
    fn peek(&self, n: u32) -> u64 {
        let at = self.left - n as isize;
        if at >= 0 {
            self.word(at as usize) & ((1 << n) - 1)
        } else if self.left > 0 {
            (self.word(0) & ((1 << self.left) - 1)) << -at
        } else {
            0
        }
    }

    #[inline]
    fn read(&mut self, n: u32) -> u64 {
        let v = self.peek(n);
        self.left -= n as isize;
        v
    }
}

// --------------------------------------------------------------------- FSE

#[derive(Clone, Copy, Default)]
struct Entry {
    /// The next state, before the `bits` bits read are added.
    next: u16,
    symbol: u8,
    bits: u8,
}

#[derive(Clone)]
struct Fse {
    log: u32,
    table: Vec<Entry>,
}

impl Fse {
    /// Build a table from symbol counts that add up to `1 << log` (-1: "less
    /// than one", which takes one state).
    fn new(counts: &[i16], log: u32) -> Fse {
        let size = 1usize << log;
        let mut table = vec![Entry::default(); size];
        let mut high = size;
        for (s, _) in counts.iter().enumerate().filter(|(_, c)| **c == -1) {
            high -= 1;
            table[high].symbol = s as u8;
        }
        let step = (size >> 1) + (size >> 3) + 3;
        let mut at = 0;
        for (s, c) in counts.iter().enumerate() {
            for _ in 0..(*c).max(0) {
                table[at].symbol = s as u8;
                at = (at + step) & (size - 1);
                while at >= high {
                    at = (at + step) & (size - 1);
                }
            }
        }
        let mut next: Vec<u32> = counts.iter().map(|c| c.unsigned_abs() as u32).collect();
        for e in &mut table {
            let n = &mut next[e.symbol as usize];
            e.bits = (log - n.ilog2()) as u8;
            e.next = ((*n << e.bits) - size as u32) as u16;
            *n += 1;
        }
        Fse { log, table }
    }

    fn read(r: &mut Bytes, max_log: u32, max_symbol: u8) -> Result<Fse> {
        let data = r.0;
        // bits are read forwards here, least significant first
        let mut at = 0usize;
        let peek = |at: usize, n: u32| -> u32 {
            let rest = data.get(at / 8..).unwrap_or(&[]);
            let w = rest
                .iter()
                .take(4)
                .rev()
                .fold(0u32, |v, b| v << 8 | *b as u32);
            // `n` is at most 10
            w >> (at % 8) & ((1 << n) - 1)
        };
        let log = peek(at, 4) + 5;
        at += 4;
        if log > max_log {
            return bad("zstd FSE accuracy");
        }
        let mut left = 1i32 << log;
        let mut counts: Vec<i16> = Vec::new();
        while left > 0 {
            if counts.len() > max_symbol as usize {
                return bad("zstd FSE symbols");
            }
            // a value of 0..=left+1; the smallest ones take a bit less
            let width = (left as u32 + 1).ilog2() + 1;
            let low = (1u32 << (width - 1)) - 1;
            let short = (1u32 << width) - 1 - (left as u32 + 1);
            let mut v = peek(at, width);
            if v & low < short {
                v &= low;
                at += width as usize - 1;
            } else {
                if v > low {
                    v -= short;
                }
                at += width as usize;
            }
            let count = v as i32 - 1;
            left -= count.abs();
            counts.push(count as i16);
            if count == 0 {
                loop {
                    let more = peek(at, 2);
                    at += 2;
                    counts.extend((0..more).map(|_| 0));
                    if counts.len() > max_symbol as usize + 1 {
                        return bad("zstd FSE symbols");
                    }
                    if more != 3 {
                        break;
                    }
                }
            }
        }
        if left < 0 {
            return bad("zstd FSE counts");
        }
        r.take(at.div_ceil(8))?;
        Ok(Fse::new(&counts, log))
    }
}

// ----------------------------------------------------------------- Huffman

struct Huffman {
    bits: u32,
    /// For the next `bits` bits: the symbol, and how many bits it takes.
    table: Vec<(u8, u8)>,
}

impl Huffman {
    fn read(r: &mut Bytes) -> Result<Huffman> {
        let head = r.byte()? as usize;
        let mut weights: Vec<u8> = Vec::with_capacity(256);
        if head >= 128 {
            let n = head - 127;
            for b in r.take(n.div_ceil(2))? {
                weights.extend([b >> 4, b & 15]);
            }
            weights.truncate(n);
        } else {
            let mut src = Bytes(r.take(head)?);
            let fse = Fse::read(&mut src, 6, 255)?;
            let mut bits = RevBits::new(src.0)?;
            let mut a = bits.read(fse.log) as usize;
            let mut b = bits.read(fse.log) as usize;
            if bits.left < 0 {
                return Err(CodecError::Truncated);
            }
            // two states take turns until the bits run out; the other
            // one's symbol is then the last
            loop {
                let e = fse.table[a];
                weights.push(e.symbol);
                a = e.next as usize + bits.read(e.bits as u32) as usize;
                if bits.left < 0 {
                    weights.push(fse.table[b].symbol);
                    break;
                }
                if weights.len() > 254 {
                    return bad("zstd Huffman weights");
                }
                std::mem::swap(&mut a, &mut b);
            }
        }
        if weights.len() > 255 || weights.iter().any(|w| *w as u32 > MAX_HUFFMAN_BITS) {
            return bad("zstd Huffman weights");
        }
        // the last symbol's weight fills the total up to a power of two
        let sum: u32 = weights.iter().map(|w| (1u32 << w) >> 1).sum();
        if sum == 0 {
            return bad("zstd Huffman weights");
        }
        let bits = sum.ilog2() + 1;
        let rest = (1u32 << bits) - sum;
        if bits > MAX_HUFFMAN_BITS || !rest.is_power_of_two() {
            return bad("zstd Huffman weights");
        }
        weights.push(rest.ilog2() as u8 + 1);
        let mut table = Vec::with_capacity(1 << bits);
        for w in 1..=bits as u8 {
            for (s, _) in weights.iter().enumerate().filter(|(_, x)| **x == w) {
                let entry = (s as u8, bits as u8 + 1 - w);
                table.extend((0..1usize << (w - 1)).map(|_| entry));
            }
        }
        debug_assert_eq!(table.len(), 1 << bits);
        Ok(Huffman { bits, table })
    }

    /// Decode exactly `n` symbols, which must use up `data`.
    fn decode(&self, data: &[u8], n: usize, out: &mut Vec<u8>) -> Result<()> {
        let mut bits = RevBits::new(data)?;
        let mask = (1usize << self.bits) - 1;
        let mut n = n;
        // five symbols (55 bits at most) per 56-bit word
        while n >= 5 && bits.left >= 56 {
            let w = bits.word(bits.left as usize - 56);
            let mut at = 56;
            let mut five = [0; 5];
            for s in &mut five {
                let (symbol, len) = self.table[(w >> (at - self.bits)) as usize & mask];
                *s = symbol;
                at -= len as u32;
            }
            out.extend_from_slice(&five);
            bits.left -= 56 - at as isize;
            n -= 5;
        }
        for _ in 0..n {
            let (symbol, len) = self.table[bits.peek(self.bits) as usize];
            out.push(symbol);
            bits.left -= len as isize;
        }
        if bits.left != 0 {
            return bad("zstd Huffman stream");
        }
        Ok(())
    }
}

// ------------------------------------------------------------------- xxh64

/// XXH64 with seed 0: the content checksum is its low 32 bits.
fn xxh64(data: &[u8]) -> u64 {
    const P1: u64 = 0x9E37_79B1_85EB_CA87;
    const P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
    const P3: u64 = 0x1656_67B1_9E37_79F9;
    const P4: u64 = 0x85EB_CA77_C2B2_AE63;
    const P5: u64 = 0x27D4_EB2F_1656_67C5;
    let round = |a: u64, v: u64| {
        a.wrapping_add(v.wrapping_mul(P2))
            .rotate_left(31)
            .wrapping_mul(P1)
    };
    let word = |b: &[u8]| u64::from_le_bytes(b.try_into().expect("8 bytes"));
    let mut h;
    let mut stripes = data.chunks_exact(32);
    if data.len() >= 32 {
        let mut v = [P1.wrapping_add(P2), P2, 0, 0u64.wrapping_sub(P1)];
        for s in &mut stripes {
            for (v, b) in v.iter_mut().zip(s.chunks_exact(8)) {
                *v = round(*v, word(b));
            }
        }
        h = v[0]
            .rotate_left(1)
            .wrapping_add(v[1].rotate_left(7))
            .wrapping_add(v[2].rotate_left(12))
            .wrapping_add(v[3].rotate_left(18));
        for v in v {
            h = (h ^ round(0, v)).wrapping_mul(P1).wrapping_add(P4);
        }
    } else {
        h = P5;
    }
    h = h.wrapping_add(data.len() as u64);
    let mut words = stripes.remainder().chunks_exact(8);
    for b in &mut words {
        h = (h ^ round(0, word(b)))
            .rotate_left(27)
            .wrapping_mul(P1)
            .wrapping_add(P4);
    }
    let mut rest = words.remainder();
    if let Some((b, r)) = rest.split_first_chunk::<4>() {
        h = (h ^ (u32::from_le_bytes(*b) as u64).wrapping_mul(P1))
            .rotate_left(23)
            .wrapping_mul(P2)
            .wrapping_add(P3);
        rest = r;
    }
    for b in rest {
        h = (h ^ (*b as u64).wrapping_mul(P5))
            .rotate_left(11)
            .wrapping_mul(P1);
    }
    h = (h ^ h >> 33).wrapping_mul(P2);
    h = (h ^ h >> 29).wrapping_mul(P3);
    h ^ h >> 32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame of one block: `kind` 0 raw, 1 RLE, 2 compressed.
    fn one_block(kind: usize, size: usize, body: &[u8]) -> Vec<u8> {
        let mut f = MAGIC.to_le_bytes().to_vec();
        f.extend([0, 0]); // no content size, 1 KiB window
        f.extend_from_slice(&(size << 3 | kind << 1 | 1).to_le_bytes()[..3]);
        f.extend_from_slice(body);
        f
    }

    #[test]
    fn checksum() {
        assert_eq!(xxh64(b""), 0xEF46_DB37_51D8_E999);
        assert_eq!(xxh64(b"abc"), 0x44BC_2CF5_AD77_0999);
    }

    #[test]
    fn simple_blocks_and_frames() {
        let raw = one_block(0, 5, b"hello");
        let rle = one_block(1, 4, b"!");
        assert_eq!(decompress(&raw).unwrap(), b"hello");
        let mut all = raw.clone();
        all.extend(0x184D_2A53u32.to_le_bytes()); // a skippable frame
        all.extend([3, 0, 0, 0, 9, 9, 9]);
        all.extend(&rle);
        assert_eq!(decompress(&all).unwrap(), b"hello!!!!");
        for n in 0..all.len() {
            // every cut fails, except one between frames
            assert_eq!(decompress(&all[..n]).is_ok(), n == 14 || n == 25, "{n}");
        }
        assert_eq!(decompress(b"plain text"), bad("zstd magic"));
    }

    #[test]
    fn output_is_limited() {
        let rle = one_block(1, MAX_BLOCK, b"x");
        assert_eq!(decompress_limit(&rle, MAX_BLOCK).unwrap().len(), MAX_BLOCK);
        assert_eq!(
            decompress_limit(&rle, MAX_BLOCK - 1),
            Err(CodecError::TooLarge)
        );
        // a header's claim is refused before anything is allocated for it
        let mut huge = MAGIC.to_le_bytes().to_vec();
        huge.push(0xE0);
        huge.extend(u64::MAX.to_le_bytes());
        assert_eq!(decompress(&huge), Err(CodecError::TooLarge));
        let big = one_block(0, MAX_BLOCK + 1, &vec![0; MAX_BLOCK + 1]);
        assert_eq!(decompress(&big), bad("zstd block size"));
    }

    #[test]
    fn bad_references() {
        // treeless literals and repeated tables with nothing before them
        let treeless = one_block(2, 4, &[0x13, 0x40, 0, 1]);
        assert!(decompress(&treeless).is_err());
        let repeat = one_block(2, 5, &[0x08, b'a', 1, 0xFC, 1]);
        assert_eq!(decompress(&repeat), bad("zstd repeated table"));
        // a match that reaches back before the first byte: offset code 4
        // (at least 13 back) after one literal, all RLE tables
        let far = one_block(2, 7, &[0x08, b'a', 1, 0x54, 1, 4, 0]);
        assert!(decompress(&far).is_err());
    }
}
