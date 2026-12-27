//! Brotli decoder (RFC 7932): the `br` content encoding and WOFF2.

use std::sync::LazyLock;

use crate::bits::BitReader;
use crate::huffman::reverse_bits;
use crate::{CodecError, Result};

/// Default output cap (protects against decompression bombs).
pub const DEFAULT_LIMIT: usize = 1 << 30;

/// RFC 7932 Appendix A: the static dictionary, words grouped by length.
static DICTIONARY: LazyLock<Vec<u8>> = LazyLock::new(|| {
    crate::zlib::decompress(include_bytes!("brotli_dictionary.bin.z")).expect("our own file")
});
/// log2 of the number of dictionary words of each length (0 = none).
const WORD_BITS: [u8; 25] = [
    0, 0, 0, 0, 10, 10, 11, 11, 10, 10, 10, 10, 10, 9, 9, 8, 7, 7, 8, 7, 7, 6, 6, 5, 5,
];

/// (first value, extra bits) of the block count codes.
const BLOCK_COUNT: [(u32, u8); 26] = [
    (1, 2),
    (5, 2),
    (9, 2),
    (13, 2),
    (17, 3),
    (25, 3),
    (33, 3),
    (41, 3),
    (49, 4),
    (65, 4),
    (81, 4),
    (97, 4),
    (113, 5),
    (145, 5),
    (177, 5),
    (209, 5),
    (241, 6),
    (305, 6),
    (369, 7),
    (497, 8),
    (753, 9),
    (1265, 10),
    (2289, 11),
    (4337, 12),
    (8433, 13),
    (16625, 24),
];
const INSERT_EXTRA: [u8; 24] = [
    0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 10, 12, 14, 24,
];
const INSERT_BASE: [u32; 24] = [
    0, 1, 2, 3, 4, 5, 6, 8, 10, 14, 18, 26, 34, 50, 66, 98, 130, 194, 322, 578, 1090, 2114, 6210,
    22594,
];
const COPY_EXTRA: [u8; 24] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 10, 24,
];
const COPY_BASE: [u32; 24] = [
    2, 3, 4, 5, 6, 7, 8, 9, 10, 12, 14, 18, 22, 30, 38, 54, 70, 102, 134, 198, 326, 582, 1094, 2118,
];
/// First insert and copy length code of each block of 64 command codes.
const COMMAND_CELLS: [(usize, usize); 11] = [
    (0, 0),
    (0, 8),
    (0, 0),
    (0, 8),
    (8, 0),
    (8, 8),
    (0, 16),
    (16, 0),
    (8, 16),
    (16, 8),
    (16, 16),
];

/// UTF-8 context of the last byte, ASCII range.
#[rustfmt::skip]
const UTF8_LAST: [u8; 128] = [
     0,  0,  0,  0,  0,  0,  0,  0,  0,  4,  4,  0,  0,  4,  0,  0,
     0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,  0,
     8, 12, 16, 12, 12, 20, 12, 16, 24, 28, 12, 12, 32, 12, 36, 12,
    44, 44, 44, 44, 44, 44, 44, 44, 44, 44, 32, 32, 24, 40, 28, 12,
    12, 48, 52, 52, 52, 48, 52, 52, 52, 48, 52, 52, 52, 52, 52, 48,
    52, 52, 52, 52, 52, 48, 52, 52, 52, 52, 52, 24, 12, 28, 12, 12,
    12, 56, 60, 60, 60, 56, 60, 60, 60, 56, 60, 60, 60, 60, 60, 56,
    60, 60, 60, 60, 60, 56, 60, 60, 60, 60, 60, 24, 12, 28, 12,  0,
];

/// What a dictionary transform does to the word between prefix and suffix.
#[derive(Clone, Copy)]
enum Op {
    OmitFirst(u8),
    OmitLast(u8),
    UpperFirst,
    UpperAll,
}
use Op::*;

/// RFC 7932 Appendix B.
#[rustfmt::skip]
static TRANSFORMS: [(&[u8], Op, &[u8]); 121] = [
    (b"", OmitLast(0), b""),
    (b"", OmitLast(0), b" "),
    (b" ", OmitLast(0), b" "),
    (b"", OmitFirst(1), b""),
    (b"", UpperFirst, b" "),
    (b"", OmitLast(0), b" the "),
    (b" ", OmitLast(0), b""),
    (b"s ", OmitLast(0), b" "),
    (b"", OmitLast(0), b" of "),
    (b"", UpperFirst, b""),
    (b"", OmitLast(0), b" and "),
    (b"", OmitFirst(2), b""),
    (b"", OmitLast(1), b""),
    (b", ", OmitLast(0), b" "),
    (b"", OmitLast(0), b", "),
    (b" ", UpperFirst, b" "),
    (b"", OmitLast(0), b" in "),
    (b"", OmitLast(0), b" to "),
    (b"e ", OmitLast(0), b" "),
    (b"", OmitLast(0), b"\""),
    (b"", OmitLast(0), b"."),
    (b"", OmitLast(0), b"\">"),
    (b"", OmitLast(0), b"\n"),
    (b"", OmitLast(3), b""),
    (b"", OmitLast(0), b"]"),
    (b"", OmitLast(0), b" for "),
    (b"", OmitFirst(3), b""),
    (b"", OmitLast(2), b""),
    (b"", OmitLast(0), b" a "),
    (b"", OmitLast(0), b" that "),
    (b" ", UpperFirst, b""),
    (b"", OmitLast(0), b". "),
    (b".", OmitLast(0), b""),
    (b" ", OmitLast(0), b", "),
    (b"", OmitFirst(4), b""),
    (b"", OmitLast(0), b" with "),
    (b"", OmitLast(0), b"'"),
    (b"", OmitLast(0), b" from "),
    (b"", OmitLast(0), b" by "),
    (b"", OmitFirst(5), b""),
    (b"", OmitFirst(6), b""),
    (b" the ", OmitLast(0), b""),
    (b"", OmitLast(4), b""),
    (b"", OmitLast(0), b". The "),
    (b"", UpperAll, b""),
    (b"", OmitLast(0), b" on "),
    (b"", OmitLast(0), b" as "),
    (b"", OmitLast(0), b" is "),
    (b"", OmitLast(7), b""),
    (b"", OmitLast(1), b"ing "),
    (b"", OmitLast(0), b"\n\t"),
    (b"", OmitLast(0), b":"),
    (b" ", OmitLast(0), b". "),
    (b"", OmitLast(0), b"ed "),
    (b"", OmitFirst(9), b""),
    (b"", OmitFirst(7), b""),
    (b"", OmitLast(6), b""),
    (b"", OmitLast(0), b"("),
    (b"", UpperFirst, b", "),
    (b"", OmitLast(8), b""),
    (b"", OmitLast(0), b" at "),
    (b"", OmitLast(0), b"ly "),
    (b" the ", OmitLast(0), b" of "),
    (b"", OmitLast(5), b""),
    (b"", OmitLast(9), b""),
    (b" ", UpperFirst, b", "),
    (b"", UpperFirst, b"\""),
    (b".", OmitLast(0), b"("),
    (b"", UpperAll, b" "),
    (b"", UpperFirst, b"\">"),
    (b"", OmitLast(0), b"=\""),
    (b" ", OmitLast(0), b"."),
    (b".com/", OmitLast(0), b""),
    (b" the ", OmitLast(0), b" of the "),
    (b"", UpperFirst, b"'"),
    (b"", OmitLast(0), b". This "),
    (b"", OmitLast(0), b","),
    (b".", OmitLast(0), b" "),
    (b"", UpperFirst, b"("),
    (b"", UpperFirst, b"."),
    (b"", OmitLast(0), b" not "),
    (b" ", OmitLast(0), b"=\""),
    (b"", OmitLast(0), b"er "),
    (b" ", UpperAll, b" "),
    (b"", OmitLast(0), b"al "),
    (b" ", UpperAll, b""),
    (b"", OmitLast(0), b"='"),
    (b"", UpperAll, b"\""),
    (b"", UpperFirst, b". "),
    (b" ", OmitLast(0), b"("),
    (b"", OmitLast(0), b"ful "),
    (b" ", UpperFirst, b". "),
    (b"", OmitLast(0), b"ive "),
    (b"", OmitLast(0), b"less "),
    (b"", UpperAll, b"'"),
    (b"", OmitLast(0), b"est "),
    (b" ", UpperFirst, b"."),
    (b"", UpperAll, b"\">"),
    (b" ", OmitLast(0), b"='"),
    (b"", UpperFirst, b","),
    (b"", OmitLast(0), b"ize "),
    (b"", UpperAll, b"."),
    (b"\xc2\xa0", OmitLast(0), b""),
    (b" ", OmitLast(0), b","),
    (b"", UpperFirst, b"=\""),
    (b"", UpperAll, b"=\""),
    (b"", OmitLast(0), b"ous "),
    (b"", UpperAll, b", "),
    (b"", UpperFirst, b"='"),
    (b" ", UpperFirst, b","),
    (b" ", UpperAll, b"=\""),
    (b" ", UpperAll, b", "),
    (b"", UpperAll, b","),
    (b"", UpperAll, b"("),
    (b"", UpperAll, b". "),
    (b" ", UpperAll, b"."),
    (b"", UpperAll, b"='"),
    (b" ", UpperAll, b". "),
    (b" ", UpperFirst, b"=\""),
    (b" ", UpperAll, b"='"),
    (b" ", UpperFirst, b"='"),
];

fn context(mode: u8, p1: u8, p2: u8) -> usize {
    let signed = |b: u8| match b {
        0 => 0,
        1..=15 => 1,
        16..=63 => 2,
        64..=127 => 3,
        128..=191 => 4,
        192..=239 => 5,
        240..=254 => 6,
        255 => 7,
    };
    let c = match mode {
        0 => p1 & 0x3F,
        1 => p1 >> 2,
        2 => {
            let last = match p1 {
                0..=127 => UTF8_LAST[p1 as usize],
                128..=191 => p1 & 1,
                _ => 2 | (p1 & 1),
            };
            last | match p2 {
                b'0'..=b'9' | b'A'..=b'Z' | 224.. => 2,
                b'a'..=b'z' => 3,
                b'!'..=b'~' => 1,
                _ => 0,
            }
        }
        _ => signed(p1) << 3 | signed(p2),
    };
    c as usize
}

const MAX_LEN: usize = 15;
const FAST_BITS: u32 = 8;

/// A prefix code: a table for codes of up to 8 bits, a canonical walk for
/// longer ones.
struct Code {
    /// `symbol << 4 | length`; length 15 marks "walk".
    fast: [u16; 1 << FAST_BITS],
    counts: [u16; MAX_LEN + 1],
    symbols: Vec<u16>,
}

impl Code {
    /// `lengths` must be complete (Kraft sum 1), or name a single symbol,
    /// which then takes no bits.
    fn new(lengths: &[u8]) -> Code {
        let mut counts = [0u16; MAX_LEN + 1];
        for &l in lengths {
            counts[l as usize] += 1;
        }
        counts[0] = 0;
        let mut symbols = Vec::with_capacity(counts.iter().map(|&c| c as usize).sum());
        for len in 1..=MAX_LEN {
            if counts[len] > 0 {
                let of_len = lengths
                    .iter()
                    .enumerate()
                    .filter(|(_, &l)| l as usize == len);
                symbols.extend(of_len.map(|(s, _)| s as u16));
            }
        }
        if symbols.len() == 1 {
            return Code {
                fast: [symbols[0] << 4; 1 << FAST_BITS],
                counts,
                symbols,
            };
        }
        let mut fast = [MAX_LEN as u16; 1 << FAST_BITS];
        let (mut code, mut idx) = (0u32, 0);
        for len in 1..=FAST_BITS {
            for _ in 0..counts[len as usize] {
                let start = reverse_bits(code as u16, len) as usize;
                for e in fast[start..].iter_mut().step_by(1 << len) {
                    *e = symbols[idx] << 4 | len as u16;
                }
                code += 1;
                idx += 1;
            }
            code <<= 1;
        }
        Code {
            fast,
            counts,
            symbols,
        }
    }

    #[inline]
    fn decode(&self, br: &mut BitReader) -> usize {
        br.refill();
        let e = self.fast[br.peek(FAST_BITS) as usize];
        let len = (e & 15) as u32;
        if len != MAX_LEN as u32 {
            br.consume(len);
            return (e >> 4) as usize;
        }
        let bits = br.peek(MAX_LEN as u32);
        let (mut code, mut first, mut index) = (0usize, 0usize, 0usize);
        for len in 1..=MAX_LEN {
            code |= (bits >> (len - 1)) as usize & 1;
            let count = self.counts[len] as usize;
            if code < first + count {
                br.consume(len as u32);
                return self.symbols[index + code - first] as usize;
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        unreachable!("the code is complete")
    }

    /// Read a prefix code over `alphabet` symbols (section 3.4 and 3.5).
    fn read(br: &mut BitReader, alphabet: usize) -> Result<Code> {
        const BAD: CodecError = CodecError::Invalid("brotli prefix code");
        let mut lengths = vec![0u8; alphabet];
        let skip = br.bits(2) as usize;
        if skip == 1 {
            let n = br.bits(2) as usize + 1;
            let width = usize::BITS - (alphabet - 1).leading_zeros();
            let mut syms = [0; 4];
            for s in &mut syms[..n] {
                *s = br.bits(width) as usize;
            }
            let lens: &[u8] = match n {
                1 => &[1],
                2 => &[1, 1],
                3 => &[1, 2, 2],
                _ if br.bits(1) == 0 => &[2, 2, 2, 2],
                _ => &[1, 2, 3, 3],
            };
            for (&s, &l) in syms.iter().zip(lens) {
                match lengths.get_mut(s) {
                    Some(e) if *e == 0 => *e = l,
                    _ => return Err(BAD),
                }
            }
            br.check()?;
            return Ok(Code::new(&lengths));
        }
        const ORDER: [usize; 18] = [1, 2, 3, 4, 0, 5, 17, 6, 16, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        // (length, bits) of the fixed code for code length code lengths
        const FIXED: [(u8, u32); 16] = [
            (0, 2),
            (4, 2),
            (3, 2),
            (2, 3),
            (0, 2),
            (4, 2),
            (3, 2),
            (1, 4),
            (0, 2),
            (4, 2),
            (3, 2),
            (2, 3),
            (0, 2),
            (4, 2),
            (3, 2),
            (5, 4),
        ];
        let mut cl = [0u8; 18];
        let (mut space, mut used) = (32i32, 0);
        for &i in &ORDER[skip..] {
            br.refill();
            let (len, bits) = FIXED[br.peek(4) as usize];
            br.consume(bits);
            cl[i] = len;
            if len != 0 {
                space -= 32 >> len;
                used += 1;
                if space <= 0 {
                    break;
                }
            }
        }
        if space != 0 && used != 1 {
            return Err(BAD);
        }
        let cl = Code::new(&cl);
        let mut space = 1i32 << MAX_LEN;
        let (mut i, mut prev) = (0, 8u8);
        let (mut repeat, mut repeat_len) = (0usize, 0u8);
        while i < alphabet && space > 0 {
            let sym = cl.decode(br) as u8;
            if sym < 16 {
                repeat = 0;
                lengths[i] = sym;
                i += 1;
                if sym != 0 {
                    prev = sym;
                    space -= 1 << (MAX_LEN - sym as usize);
                }
                continue;
            }
            let (extra, len) = if sym == 16 { (2, prev) } else { (3, 0) };
            if repeat_len != len {
                repeat = 0;
                repeat_len = len;
            }
            let old = repeat;
            // a repeat right after a repeat extends its count
            repeat = (repeat.saturating_sub(2) << extra) + br.bits(extra) as usize + 3;
            let n = repeat - old;
            if n > alphabet - i {
                return Err(BAD);
            }
            lengths[i..i + n].fill(len);
            i += n;
            if len != 0 {
                space -= (n as i32) << (MAX_LEN - len as usize);
            }
        }
        br.check()?;
        if space != 0 {
            return Err(BAD);
        }
        Ok(Code::new(&lengths))
    }
}

/// A count from 1 to 256 (block types, prefix trees).
fn read_count(br: &mut BitReader) -> usize {
    if br.bits(1) == 0 {
        return 1;
    }
    let n = br.bits(3);
    (1 << n) + 1 + br.bits(n) as usize
}

/// The block-switch state of one category (literals, commands, distances).
struct Blocks {
    types: usize,
    codes: Option<(Code, Code)>,
    current: usize,
    previous: usize,
    left: u32,
}

impl Blocks {
    fn read(br: &mut BitReader) -> Result<Blocks> {
        let types = read_count(br);
        let mut b = Blocks {
            types,
            codes: None,
            current: 0,
            previous: 1,
            left: 1 << 24,
        };
        if types > 1 {
            let codes = (Code::read(br, types + 2)?, Code::read(br, 26)?);
            b.left = Self::count(&codes.1, br);
            b.codes = Some(codes);
        }
        Ok(b)
    }

    fn count(code: &Code, br: &mut BitReader) -> u32 {
        let (base, extra) = BLOCK_COUNT[code.decode(br)];
        base + br.bits(extra as u32)
    }

    /// Start the next element; true when that switched to a new block.
    #[inline]
    fn advance(&mut self, br: &mut BitReader) -> bool {
        let switch = self.left == 0;
        if switch {
            let Some((types, counts)) = &self.codes else {
                // one block type: its 2^24 count never runs out, as a
                // meta-block is at most that long
                return false;
            };
            let next = match types.decode(br) {
                0 => self.previous,
                1 => (self.current + 1) % self.types,
                t => t - 2,
            };
            self.previous = std::mem::replace(&mut self.current, next);
            self.left = Self::count(counts, br);
        }
        self.left -= 1;
        switch
    }
}

/// A context map of `size` entries and the number of trees it names.
fn read_context_map(br: &mut BitReader, size: usize) -> Result<(Vec<u8>, usize)> {
    let trees = read_count(br);
    let mut map = vec![0u8; size];
    if trees == 1 {
        return Ok((map, 1));
    }
    let max_run = if br.bits(1) == 0 { 0 } else { br.bits(4) + 1 };
    let code = Code::read(br, trees + max_run as usize)?;
    let mut i = 0;
    while i < size {
        let sym = code.decode(br);
        if sym == 0 || sym > max_run as usize {
            map[i] = sym.saturating_sub(max_run as usize) as u8;
            i += 1;
        } else {
            i += (1 << sym) + br.bits(sym as u32) as usize;
        }
    }
    if i > size {
        return Err(CodecError::Invalid("brotli context map"));
    }
    if br.bits(1) == 1 {
        // inverse move-to-front
        let mut mtf: [u8; 256] = std::array::from_fn(|i| i as u8);
        for e in &mut map {
            let k = *e as usize;
            *e = mtf[k];
            mtf.copy_within(..k, 1);
            mtf[0] = *e;
        }
    }
    br.check()?;
    Ok((map, trees))
}

/// Append dictionary word `id` of length `len`, transformed.
fn push_word(out: &mut Vec<u8>, len: usize, id: usize) -> Result<()> {
    const BAD: CodecError = CodecError::Invalid("brotli distance");
    let bits = *WORD_BITS.get(len).filter(|&&b| b > 0).ok_or(BAD)?;
    let &(prefix, op, suffix) = TRANSFORMS.get(id >> bits).ok_or(BAD)?;
    let group: usize = (4..len).map(|l| l << WORD_BITS[l]).sum();
    let start = group + (id & ((1 << bits) - 1)) * len;
    let word = &DICTIONARY[start..start + len];
    out.extend_from_slice(prefix);
    let at = out.len();
    out.extend_from_slice(match op {
        OmitFirst(n) => word.get(n as usize..).unwrap_or(&[]),
        OmitLast(n) => &word[..len.saturating_sub(n as usize)],
        _ => word,
    });
    if matches!(op, UpperFirst | UpperAll) {
        let mut w = &mut out[at..];
        while let Some(&b) = w.first() {
            let (n, flip) = match b {
                b'a'..=b'z' => (1, 32),
                0..=0xBF => (1, 0),
                0xC0..=0xDF => (2, 32),
                _ => (3, 5),
            };
            if let Some(c) = w.get_mut(n - 1) {
                *c ^= flip;
            }
            if matches!(op, UpperFirst) {
                break;
            }
            w = w.get_mut(n..).unwrap_or_default();
        }
    }
    out.extend_from_slice(suffix);
    Ok(())
}

/// Decompress a Brotli stream.
pub fn decompress(data: &[u8]) -> Result<Vec<u8>> {
    decompress_limited(data, DEFAULT_LIMIT)
}

/// Decompress a Brotli stream to at most `limit` bytes. Bytes after the end
/// of the stream are ignored.
pub fn decompress_limited(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    let br = &mut BitReader::new(data);
    let mut out = Vec::with_capacity(data.len().saturating_mul(4).min(limit).min(64 << 20));
    let window_bits = if br.bits(1) == 0 {
        16
    } else {
        match br.bits(3) {
            0 => match br.bits(3) {
                0 => 17,
                1 => return Err(CodecError::Invalid("brotli window size")),
                n => 8 + n,
            },
            n => 17 + n,
        }
    };
    let window = (1usize << window_bits) - 16;
    let mut distances = [4usize, 11, 15, 16]; // latest first
    loop {
        let last = br.bits(1) == 1;
        if last && br.bits(1) == 1 {
            break;
        }
        let nibbles = br.bits(2) + 4;
        if nibbles == 7 {
            // metadata: skipped
            if br.bits(1) != 0 {
                return Err(CodecError::Invalid("brotli reserved bit"));
            }
            let bytes = br.bits(2);
            let len = br.bits(8 * bytes) as usize + (bytes > 0) as usize;
            if bytes > 1 && (len - 1) >> (8 * (bytes - 1)) == 0 {
                return Err(CodecError::Invalid("brotli metadata length"));
            }
            align(br)?;
            br.check()?;
            br.read_aligned_bytes(len, &mut Vec::new())?;
        } else {
            let len = br.bits(4 * nibbles) as usize;
            if nibbles > 4 && len >> (4 * (nibbles - 1)) == 0 {
                return Err(CodecError::Invalid("brotli meta-block length"));
            }
            let len = len + 1;
            br.check()?;
            if len > limit - out.len() {
                return Err(CodecError::TooLarge);
            }
            if !last && br.bits(1) == 1 {
                align(br)?;
                br.check()?;
                br.read_aligned_bytes(len, &mut out)?;
            } else {
                meta_block(br, &mut out, len, window, &mut distances)?;
            }
        }
        if last {
            break;
        }
    }
    br.check()?;
    Ok(out)
}

/// Skip to a byte boundary; the skipped bits must be zero.
fn align(br: &mut BitReader) -> Result<()> {
    let n = (8 - br.bit_position() % 8) % 8;
    if br.bits(n as u32) != 0 {
        return Err(CodecError::Invalid("brotli padding"));
    }
    Ok(())
}

fn read_codes(br: &mut BitReader, n: usize, alphabet: usize) -> Result<Vec<Code>> {
    (0..n).map(|_| Code::read(br, alphabet)).collect()
}

fn meta_block(
    br: &mut BitReader,
    out: &mut Vec<u8>,
    len: usize,
    window: usize,
    distances: &mut [usize; 4],
) -> Result<()> {
    let end = out.len() + len;
    let mut literals = Blocks::read(br)?;
    let mut commands = Blocks::read(br)?;
    let mut dists = Blocks::read(br)?;
    let postfix = br.bits(2);
    let direct = (br.bits(4) as usize) << postfix;
    let modes: Vec<u8> = (0..literals.types).map(|_| br.bits(2) as u8).collect();
    let (lit_map, lit_trees) = read_context_map(br, literals.types * 64)?;
    let (dist_map, dist_trees) = read_context_map(br, dists.types * 4)?;
    let lit_codes = read_codes(br, lit_trees, 256)?;
    let cmd_codes = read_codes(br, commands.types, 704)?;
    let dist_codes = read_codes(br, dist_trees, 16 + direct + (48 << postfix))?;

    // the mode and context map row of the current literal block type; with
    // one tree for all contexts, the context need not be computed
    let lit_block = |t: usize| {
        let row = &lit_map[t * 64..][..64];
        (modes[t], row, row.iter().all(|&x| x == row[0]))
    };
    let (mut mode, mut row, mut trivial) = lit_block(0);
    while out.len() < end {
        br.check()?;
        commands.advance(br);
        let cmd = cmd_codes[commands.current].decode(br);
        let (ins, copy) = COMMAND_CELLS[cmd >> 6];
        let (ins, copy) = (ins + (cmd >> 3 & 7), copy + (cmd & 7));
        let insert = INSERT_BASE[ins] + br.bits(INSERT_EXTRA[ins] as u32);
        let copy = (COPY_BASE[copy] + br.bits(COPY_EXTRA[copy] as u32)) as usize;
        if insert as usize > end - out.len() {
            return Err(CodecError::Invalid("brotli insert length"));
        }
        for i in 0..insert {
            if i & 0xFFF == 0xFFF {
                br.check()?;
            }
            if literals.advance(br) {
                (mode, row, trivial) = lit_block(literals.current);
            }
            let ctx = match out[..] {
                _ if trivial => 0,
                [.., p2, p1] => context(mode, p1, p2),
                [p1] => context(mode, p1, 0),
                [] => context(mode, 0, 0),
            };
            let byte = lit_codes[row[ctx] as usize].decode(br);
            out.push(byte as u8);
        }
        if out.len() == end {
            break; // the last command's copy is not performed
        }

        let mut code = 0;
        if cmd >= 128 {
            dists.advance(br);
            let ctx = dists.current * 4 + (copy - 2).min(3);
            code = dist_codes[dist_map[ctx] as usize].decode(br);
        }
        const BAD: CodecError = CodecError::Invalid("brotli distance");
        let distance = match code {
            0..=3 => distances[code],
            4..=15 => {
                // last (4–9) or second-to-last (10–15), ∓1, ∓2, ∓3
                let (base, k) = if code < 10 {
                    (distances[0], code - 4)
                } else {
                    (distances[1], code - 10)
                };
                let delta = k / 2 + 1;
                if k % 2 == 1 {
                    base + delta
                } else {
                    base.checked_sub(delta).filter(|&d| d > 0).ok_or(BAD)?
                }
            }
            _ if code < 16 + direct => code - 15,
            _ => {
                let c = code - direct - 16;
                let bits = 1 + (c >> (postfix + 1)) as u32;
                let offset = ((2 + (c >> postfix & 1)) << bits) - 4;
                ((offset + br.bits(bits) as usize) << postfix)
                    + (c & ((1 << postfix) - 1))
                    + direct
                    + 1
            }
        };
        let reach = window.min(out.len());
        if distance > reach {
            push_word(out, copy, distance - reach - 1)?;
            if out.len() > end {
                return Err(BAD);
            }
            continue;
        }
        if code != 0 {
            distances.copy_within(..3, 1);
            distances[0] = distance;
        }
        if copy > end - out.len() {
            return Err(CodecError::Invalid("brotli copy length"));
        }
        let from = out.len() - distance;
        if distance >= copy {
            out.extend_from_within(from..from + copy);
        } else {
            for i in from..from + copy {
                out.push(out[i]);
            }
        }
    }
    br.check()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crc32::crc32;

    /// The checksums RFC 7932 gives for its appendices.
    #[test]
    fn tables_match_the_rfc() {
        assert_eq!(crc32(&DICTIONARY), 0x5136_CB04);
        let size: usize = (4..25).map(|l| l << WORD_BITS[l]).sum();
        assert_eq!(size, DICTIONARY.len());
        let mut t = Vec::new();
        for (prefix, op, suffix) in &TRANSFORMS {
            t.extend_from_slice(prefix);
            t.push(0);
            t.push(match op {
                OmitLast(0) => 0,
                UpperFirst => 1,
                UpperAll => 2,
                OmitFirst(n) => 2 + n,
                OmitLast(n) => 11 + n,
            });
            t.extend_from_slice(suffix);
            t.push(0);
        }
        assert_eq!(crc32(&t), 0x3D96_5F81);
    }

    #[test]
    fn small_streams() {
        assert_eq!(decompress(&[0x06]).unwrap(), b"");
        // brotli.compress(b"hello")
        let hello = [0x0B, 0x02, 0x80, b'h', b'e', b'l', b'l', b'o', 0x03];
        assert_eq!(decompress(&hello).unwrap(), b"hello");
        assert_eq!(decompress_limited(&hello, 4), Err(CodecError::TooLarge));
        for n in 0..hello.len() {
            assert!(decompress(&hello[..n]).is_err(), "{n} bytes");
        }
    }
}
