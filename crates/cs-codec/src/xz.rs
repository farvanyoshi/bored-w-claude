//! xz decoder (LZMA2, the filter that `xz` uses unless told otherwise).
//! Blocks don't depend on each other, so [`Reader`] decodes several at once
//! when their headers say how long they are.

use std::collections::VecDeque;
use std::io;

use crate::crc32::crc32;
use crate::{CodecError, Result};

const MAGIC: &[u8] = b"\xfd7zXZ\0";
/// The largest dictionary accepted, which bounds the memory used. `xz -9`
/// makes 64 MiB.
const MAX_DICT: usize = 64 << 20;
/// A block longer than this is decoded a piece at a time.
const MAX_WHOLE: usize = 64 << 20;
/// Bytes decoded at a time from a long block.
const PIECE: usize = 8 << 20;

const CRC64: [u64; 256] = {
    let mut t = [0u64; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u64;
        let mut k = 0;
        while k < 8 {
            c = (c >> 1) ^ (0xc96c_5795_d787_0f42 & 0u64.wrapping_sub(c & 1));
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

fn invalid<T>(why: &'static str) -> Result<T> {
    Err(CodecError::Invalid(why))
}

/// What follows every block to check its contents.
#[derive(Clone, Copy)]
enum Check {
    None,
    Crc32(crate::crc32::Crc32),
    Crc64(u64),
}

impl Check {
    fn new(id: u8) -> Result<Check> {
        match id {
            0 => Ok(Check::None),
            1 => Ok(Check::Crc32(crate::crc32::Crc32::new())),
            4 => Ok(Check::Crc64(!0)),
            _ => Err(CodecError::Unsupported("xz check")),
        }
    }
    fn len(&self) -> usize {
        match self {
            Check::None => 0,
            Check::Crc32(_) => 4,
            Check::Crc64(_) => 8,
        }
    }
    fn update(&mut self, data: &[u8]) {
        match self {
            Check::None => {}
            Check::Crc32(c) => c.update(data),
            Check::Crc64(c) => {
                *c = data
                    .iter()
                    .fold(*c, |c, b| c >> 8 ^ CRC64[usize::from(c as u8 ^ b)]);
            }
        }
    }
    fn is(&self, want: &[u8]) -> bool {
        match self {
            Check::None => true,
            Check::Crc32(c) => c.finish().to_le_bytes() == want,
            Check::Crc64(c) => (!c).to_le_bytes() == want,
        }
    }
}

/// Bytes `pos..pos + n`, moving `pos` past them.
fn take<'a>(data: &'a [u8], pos: &mut usize, n: usize) -> Result<&'a [u8]> {
    let end = pos.checked_add(n).ok_or(CodecError::Truncated)?;
    let bytes = data.get(*pos..end).ok_or(CodecError::Truncated)?;
    *pos = end;
    Ok(bytes)
}

fn byte(data: &[u8], pos: &mut usize) -> Result<u8> {
    take(data, pos, 1).map(|b| b[0])
}

/// A number in 7-bit groups, lowest first.
fn number(data: &[u8], pos: &mut usize) -> Result<u64> {
    let mut v = 0;
    for shift in (0..63).step_by(7) {
        let b = byte(data, pos)?;
        v |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return if b == 0 && shift > 0 {
                invalid("xz number")
            } else {
                Ok(v)
            };
        }
    }
    invalid("xz number")
}

/// `data` ends with the CRC-32 of what comes before.
fn checked(data: &[u8]) -> Result<&[u8]> {
    let (body, crc) = data.split_at(data.len() - 4);
    if crc32(body).to_le_bytes() != crc {
        return invalid("xz header checksum");
    }
    Ok(body)
}

fn zeros(data: &[u8]) -> Result<()> {
    if data.iter().any(|b| *b != 0) {
        return invalid("xz padding");
    }
    Ok(())
}

/// The header of a block.
#[derive(Clone, Copy)]
struct Header {
    start: usize,
    /// Where the compressed data starts.
    body: usize,
    dict: usize,
    /// Lengths of the compressed and of the decompressed data, if given.
    packed: Option<u64>,
    unpacked: Option<u64>,
}

impl Header {
    fn read(data: &[u8], start: usize) -> Result<Header> {
        let mut at = start;
        let len = (usize::from(byte(data, &mut at)?) + 1) * 4;
        let header = checked(take(data, &mut { start }, len)?)?;
        at = 1;
        let flags = byte(header, &mut at)?;
        if flags & 0x3f != 0 {
            return Err(CodecError::Unsupported("xz filter chain"));
        }
        let mut size = |bit| match flags & bit {
            0 => Ok(None),
            _ => number(header, &mut at).map(Some),
        };
        let (packed, unpacked) = (size(0x40)?, size(0x80)?);
        if number(header, &mut at)? != 0x21 || number(header, &mut at)? != 1 {
            return Err(CodecError::Unsupported("xz filter"));
        }
        let bits = u32::from(byte(header, &mut at)?);
        zeros(&header[at..])?;
        // 2^n or 3 * 2^n
        let dict = match bits {
            0..=39 => (2 | u64::from(bits & 1)) << (bits / 2 + 11),
            _ => return Err(CodecError::Unsupported("xz dictionary size")),
        };
        if dict > MAX_DICT as u64 {
            return Err(CodecError::Unsupported("xz dictionary size"));
        }
        Ok(Header {
            start,
            body: start + len,
            dict: dict as usize,
            packed,
            unpacked,
        })
    }

    /// The decompressed length and where the next block starts, for a block
    /// that can be decoded without the ones before it.
    fn whole(&self, check: &Check) -> Option<(usize, usize)> {
        let unpacked = usize::try_from(self.unpacked?).ok()?;
        let packed = usize::try_from(self.packed?).ok()?;
        let end = self.start.checked_add(
            (self.body - self.start)
                .checked_add(packed)?
                .checked_next_multiple_of(4)?,
        )?;
        (unpacked <= MAX_WHOLE).then_some((unpacked, end.checked_add(check.len())?))
    }
}

/// A block being decoded.
struct Block<'a> {
    data: &'a [u8],
    header: Header,
    pos: usize,
    check: Check,
    lzma: Box<Lzma>,
    /// What has been decoded, or the end of it: at least a dictionary's
    /// length.
    out: Vec<u8>,
    total: u64,
    /// At the end: the lengths that the index must give.
    record: (u64, u64),
    need_dict: bool,
    need_props: bool,
}

impl<'a> Block<'a> {
    fn new(data: &'a [u8], header: Header, check: Check) -> Block<'a> {
        Block {
            data,
            header,
            pos: header.body,
            check,
            lzma: Box::new(Lzma::new(header.dict)),
            out: Vec::new(),
            total: 0,
            record: (0, 0),
            need_dict: true,
            need_props: true,
        }
    }

    /// Add at least `want` bytes to `out`, or what is left of the block.
    /// True at its end.
    fn run(&mut self, want: usize) -> Result<bool> {
        let old = self.out.len();
        let mut end = false;
        let limit = self.header.unpacked.unwrap_or(u64::MAX);
        while !end && self.out.len() - old < want {
            end = !self.chunk()?;
            if self.total + (self.out.len() - old) as u64 > limit {
                return invalid("xz block size");
            }
        }
        let new = &self.out[old..];
        self.check.update(new);
        self.total += new.len() as u64;
        let h = &self.header;
        if end {
            let packed = (self.pos - h.body) as u64;
            if h.packed.is_some_and(|n| n != packed) || h.unpacked.is_some_and(|n| n != self.total)
            {
                return invalid("xz block size");
            }
            let whole = self.pos - h.start + self.check.len();
            self.record = (whole as u64, self.total);
            // streams, and so blocks, start at a multiple of 4
            let padding = h.start.wrapping_sub(self.pos) & 3;
            zeros(take(self.data, &mut self.pos, padding)?)?;
            if !self
                .check
                .is(take(self.data, &mut self.pos, self.check.len())?)
            {
                return invalid("xz block checksum");
            }
        }
        Ok(end)
    }

    /// Decode the next LZMA2 chunk, at most 2 MiB. False at the end marker.
    fn chunk(&mut self) -> Result<bool> {
        let (data, pos) = (self.data, &mut self.pos);
        let control = byte(data, pos)?;
        if control == 0 {
            return Ok(false);
        }
        if control == 1 || control >= 0xe0 {
            self.need_dict = false;
            self.need_props = true;
            self.lzma.start = self.out.len();
        } else if self.need_dict {
            return invalid("LZMA2 chunk without a dictionary");
        }
        let mut size = || take(data, pos, 2).map(|b| usize::from(b[0]) << 8 | usize::from(b[1]));
        let unpacked = size()? + 1;
        if control < 0x80 {
            if control > 2 {
                return invalid("LZMA2 chunk");
            }
            self.out.extend_from_slice(take(data, pos, unpacked)?);
            return Ok(true);
        }
        let unpacked = unpacked + (usize::from(control & 0x1f) << 16);
        let packed = size()? + 1;
        if control >= 0xc0 {
            self.lzma.set_props(byte(data, pos)?)?;
            self.need_props = false;
        } else if self.need_props {
            return invalid("LZMA2 chunk without properties");
        }
        if control >= 0xa0 {
            self.lzma.reset();
        }
        let input = take(data, pos, packed)?;
        let at = self.out.len();
        self.out.resize(at + unpacked, 0);
        self.lzma.decode(input, &mut self.out, at)?;
        Ok(true)
    }

    /// Forget what no later chunk can refer to.
    fn trim(&mut self) {
        let old = self.out.len().saturating_sub(self.header.dict);
        self.out.drain(..old);
        self.lzma.start = self.lzma.start.wrapping_sub(old);
    }
}

/// Decodes bits whose probabilities adapt.
struct Range<'a> {
    range: u32,
    code: u32,
    input: &'a [u8],
    pos: usize,
}

impl<'a> Range<'a> {
    fn new(input: &'a [u8]) -> Result<Range<'a>> {
        match *input {
            [0, a, b, c, d, ..] => Ok(Range {
                range: !0,
                code: u32::from_be_bytes([a, b, c, d]),
                input,
                pos: 5,
            }),
            _ => invalid("LZMA chunk"),
        }
    }

    /// Bytes past the end are zero; `finish` reports having used any.
    #[inline(always)]
    fn normalize(&mut self) {
        if self.range < 1 << 24 {
            let next = self.input.get(self.pos).copied().unwrap_or(0);
            self.range <<= 8;
            self.code = self.code << 8 | u32::from(next);
            self.pos += 1;
        }
    }

    #[inline(always)]
    fn bit(&mut self, p: &mut u16) -> usize {
        self.normalize();
        let v = u32::from(*p);
        let bound = (self.range >> 11) * v;
        if self.code < bound {
            self.range = bound;
            *p = (v + ((2048 - v) >> 5)) as u16;
            0
        } else {
            self.range -= bound;
            self.code -= bound;
            *p = (v - (v >> 5)) as u16;
            1
        }
    }

    /// log2(`N`) bits, highest first.
    #[inline(always)]
    fn tree<const N: usize>(&mut self, p: &mut [u16; N]) -> usize {
        let mut m = 1;
        while m < N {
            m = m << 1 | self.bit(&mut p[m & (N - 1)]);
        }
        m - N
    }

    /// `n` bits, lowest first.
    #[inline(always)]
    fn reverse(&mut self, p: &mut [u16], n: u32) -> u32 {
        let (mut m, mut v) = (1, 0);
        for i in 0..n {
            let b = self.bit(&mut p[m]);
            m = m << 1 | b;
            v |= (b as u32) << i;
        }
        v
    }

    /// `n` bits that are as often 0 as 1, highest first.
    #[inline(always)]
    fn direct(&mut self, n: u32) -> u32 {
        let mut v = 0;
        for _ in 0..n {
            self.normalize();
            self.range >>= 1;
            let one = u32::from(self.code >= self.range);
            self.code -= self.range * one;
            v = v << 1 | one;
        }
        v
    }

    fn finish(mut self) -> Result<()> {
        self.normalize();
        if self.pos != self.input.len() || self.code != 0 {
            return invalid("LZMA chunk size");
        }
        Ok(())
    }
}

const HALF: u16 = 1024;

struct Lengths {
    choice: [u16; 2],
    low: [[u16; 8]; 16],
    mid: [[u16; 8]; 16],
    high: [u16; 256],
}

impl Lengths {
    const NEW: Lengths = Lengths {
        choice: [HALF; 2],
        low: [[HALF; 8]; 16],
        mid: [[HALF; 8]; 16],
        high: [HALF; 256],
    };

    #[inline(always)]
    fn read(&mut self, r: &mut Range, pos_state: usize) -> usize {
        if r.bit(&mut self.choice[0]) == 0 {
            2 + r.tree(&mut self.low[pos_state])
        } else if r.bit(&mut self.choice[1]) == 0 {
            10 + r.tree(&mut self.mid[pos_state])
        } else {
            18 + r.tree(&mut self.high)
        }
    }
}

/// The probabilities other than those of literals.
struct Probs {
    is_match: [[u16; 16]; 12],
    is_rep: [u16; 12],
    /// Whether a repeated distance is not the last one, the one before, ...
    older: [[u16; 12]; 3],
    long: [[u16; 16]; 12],
    slot: [[u16; 64]; 4],
    special: [u16; 128],
    align: [u16; 16],
    len: Lengths,
    rep_len: Lengths,
}

const PROBS: Probs = Probs {
    is_match: [[HALF; 16]; 12],
    is_rep: [HALF; 12],
    older: [[HALF; 12]; 3],
    long: [[HALF; 16]; 12],
    slot: [[HALF; 64]; 4],
    special: [HALF; 128],
    align: [HALF; 16],
    len: Lengths::NEW,
    rep_len: Lengths::NEW,
};

struct Lzma {
    dict: usize,
    /// Where in the output the dictionary was last emptied. Wraps around
    /// when that part of the output is gone.
    start: usize,
    lc: u32,
    lp_mask: usize,
    pb_mask: usize,
    state: usize,
    reps: [usize; 4],
    p: Probs,
    literals: Vec<[u16; 0x300]>,
}

impl Lzma {
    fn new(dict: usize) -> Lzma {
        Lzma {
            dict,
            start: 0,
            lc: 0,
            lp_mask: 0,
            pb_mask: 0,
            state: 0,
            reps: [0; 4],
            p: PROBS,
            literals: Vec::new(),
        }
    }

    fn set_props(&mut self, props: u8) -> Result<()> {
        let (lc, lp, pb) = (props % 9, props / 9 % 5, props / 45);
        if pb > 4 || lc + lp > 4 {
            return invalid("LZMA properties");
        }
        self.lc = lc.into();
        self.lp_mask = (1 << lp) - 1;
        self.pb_mask = (1 << pb) - 1;
        self.literals.resize(1 << (lc + lp), [HALF; 0x300]);
        Ok(())
    }

    fn reset(&mut self) {
        self.state = 0;
        self.reps = [0; 4];
        self.p = PROBS;
        self.literals.fill([HALF; 0x300]);
    }

    /// Fill `out[at..]` from `input`.
    fn decode(&mut self, input: &[u8], out: &mut [u8], mut at: usize) -> Result<()> {
        let mut r = Range::new(input)?;
        let p = &mut self.p;
        let mut state = self.state;
        let [mut rep0, mut rep1, mut rep2, mut rep3] = self.reps;
        while at < out.len() {
            let count = at.wrapping_sub(self.start);
            let pos_state = count & self.pb_mask;
            if r.bit(&mut p.is_match[state][pos_state]) == 0 {
                let before = if count == 0 { 0 } else { out[at - 1] };
                let context =
                    (count & self.lp_mask) << self.lc | usize::from(before) >> (8 - self.lc);
                let probs = &mut self.literals[context];
                let mut m = 1;
                if state >= 7 {
                    let mut like = usize::from(out[at - rep0 - 1]);
                    let mut offs = 0x100;
                    while m < 0x100 {
                        like <<= 1;
                        let bit = r.bit(&mut probs[offs + (like & offs) + m]);
                        m = m << 1 | bit;
                        offs &= if bit == 1 { like } else { !like };
                    }
                } else {
                    while m < 0x100 {
                        m = m << 1 | r.bit(&mut probs[m]);
                    }
                }
                out[at] = m as u8;
                at += 1;
                state = match state {
                    0..=3 => 0,
                    4..=9 => state - 3,
                    _ => state - 6,
                };
                continue;
            }
            // the state after a match, by what came before it
            let after = |literal, other| if state < 7 { literal } else { other };
            let len;
            if r.bit(&mut p.is_rep[state]) == 0 {
                (rep3, rep2, rep1) = (rep2, rep1, rep0);
                len = p.len.read(&mut r, pos_state);
                let slot = r.tree(&mut p.slot[(len - 2).min(3)]) as u32;
                let mut dist = slot;
                if slot >= 4 {
                    let bits = (slot >> 1) - 1;
                    dist = (2 | slot & 1) << bits;
                    if slot < 14 {
                        dist += r.reverse(&mut p.special[(dist - slot) as usize..], bits);
                    } else {
                        dist += r.direct(bits - 4) << 4;
                        dist += r.reverse(&mut p.align, 4);
                    }
                }
                rep0 = dist as usize;
                state = after(7, 10);
            } else {
                let mut short = false;
                if r.bit(&mut p.older[0][state]) == 0 {
                    short = r.bit(&mut p.long[state][pos_state]) == 0;
                } else if r.bit(&mut p.older[1][state]) == 0 {
                    (rep0, rep1) = (rep1, rep0);
                } else if r.bit(&mut p.older[2][state]) == 0 {
                    (rep0, rep1, rep2) = (rep2, rep0, rep1);
                } else {
                    (rep0, rep1, rep2, rep3) = (rep3, rep0, rep1, rep2);
                }
                if short {
                    len = 1;
                    state = after(9, 11);
                } else {
                    len = p.rep_len.read(&mut r, pos_state);
                    state = after(8, 11);
                }
            }
            if rep0 >= count.min(self.dict) {
                return invalid("LZMA distance");
            }
            if len > out.len() - at {
                return invalid("LZMA length");
            }
            let from = at - rep0 - 1;
            if rep0 >= len {
                out.copy_within(from..from + len, at);
            } else {
                for i in 0..len {
                    out[at + i] = out[from + i];
                }
            }
            at += len;
        }
        self.state = state;
        self.reps = [rep0, rep1, rep2, rep3];
        r.finish()
    }
}

/// Decompresses an xz file held in memory.
pub struct Reader<'a> {
    data: &'a [u8],
    threads: usize,
    pos: usize,
    /// The check used by the current stream, or `None` before its header.
    check: Option<Check>,
    /// The blocks decoded, as the stream's index must list them.
    records: Vec<(u64, u64)>,
    /// A long block, decoded in part.
    long: Option<Block<'a>>,
    ready: VecDeque<Vec<u8>>,
    /// Bytes of `ready[0]` already handed out.
    used: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8], threads: usize) -> Reader<'a> {
        Reader {
            data,
            threads: threads.max(1),
            pos: 0,
            check: None,
            records: Vec::new(),
            long: None,
            ready: VecDeque::new(),
            used: 0,
        }
    }

    /// Decode the next blocks into `ready`. False at the end of the file.
    fn fill(&mut self) -> Result<bool> {
        if let Some(block) = &mut self.long {
            block.trim();
            let old = block.out.len();
            let end = block.run(PIECE)?;
            self.ready.push_back(block.out[old..].to_vec());
            if end {
                self.pos = block.pos;
                self.records.push(block.record);
                self.long = None;
            }
            return Ok(true);
        }
        let data = self.data;
        let Some(check) = self.check else {
            return self.stream_header();
        };
        if data.get(self.pos) == Some(&0) {
            self.index()?;
            return Ok(true);
        }
        let first = Header::read(data, self.pos)?;
        let mut blocks = Vec::new();
        let mut next = Some(first);
        while let Some((header, (len, end))) = next.and_then(|h| Some((h, h.whole(&check)?))) {
            blocks.push((header, len));
            next = (blocks.len() < self.threads && data.get(end).is_some_and(|b| *b != 0))
                .then(|| Header::read(data, end).ok())
                .flatten();
        }
        if blocks.is_empty() {
            self.long = Some(Block::new(data, first, check));
            return Ok(true);
        }
        let done: Vec<Result<Block>> = std::thread::scope(|s| {
            let jobs: Vec<_> = blocks
                .into_iter()
                .map(|(header, len)| {
                    s.spawn(move || {
                        let mut block = Block::new(data, header, check);
                        block.out.reserve_exact(len);
                        block.run(usize::MAX)?;
                        Ok(block)
                    })
                })
                .collect();
            jobs.into_iter()
                .map(|j| j.join().unwrap_or(invalid("xz decoder")))
                .collect()
        });
        for block in done {
            let block = block?;
            self.pos = block.pos;
            self.records.push(block.record);
            self.ready.push_back(block.out);
        }
        Ok(true)
    }

    /// False if there is no further stream.
    fn stream_header(&mut self) -> Result<bool> {
        let data = self.data;
        if self.pos > 0 {
            // between streams there may be zeros, four at a time
            while data[self.pos..].starts_with(&[0; 4]) {
                self.pos += 4;
            }
            if self.pos == data.len() {
                return Ok(false);
            }
        }
        if !data[self.pos..].starts_with(MAGIC) {
            return invalid("not an xz file");
        }
        self.pos += MAGIC.len();
        let flags = checked(take(data, &mut self.pos, 6)?)?;
        if flags[0] != 0 {
            return Err(CodecError::Unsupported("xz stream flags"));
        }
        self.check = Some(Check::new(flags[1])?);
        self.records.clear();
        Ok(true)
    }

    /// The index and the footer, which end a stream.
    fn index(&mut self) -> Result<()> {
        let (data, start) = (self.data, self.pos);
        let pos = &mut self.pos;
        *pos += 1;
        let count = number(data, pos)?;
        if count != self.records.len() as u64 {
            return invalid("xz index");
        }
        for record in &self.records {
            if (number(data, pos)?, number(data, pos)?) != *record {
                return invalid("xz index");
            }
        }
        let padding = (start.wrapping_sub(*pos)) & 3;
        zeros(take(data, pos, padding)?)?;
        *pos += 4;
        let index = data.get(start..*pos).ok_or(CodecError::Truncated)?;
        checked(index)?;
        let footer = take(data, pos, 12)?;
        let size = u32::from_le_bytes([footer[4], footer[5], footer[6], footer[7]]);
        if crc32(&footer[4..10]).to_le_bytes() != footer[..4]
            || (u64::from(size) + 1) * 4 != index.len() as u64
            || &footer[10..] != b"YZ"
        {
            return invalid("xz footer");
        }
        self.check = None;
        Ok(())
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
