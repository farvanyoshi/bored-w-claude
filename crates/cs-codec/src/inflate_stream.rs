//! Incremental decoder for DEFLATE data that arrives in pieces: raw, zlib
//! or gzip. Output comes out as soon as the input so far allows it, and at
//! most as much as the caller asks for at a time.
//!
//! The decoder works symbol by symbol on the buffered input; a symbol cut
//! off by the end of the input is decoded again once more has arrived.

use crate::adler32::Adler32;
use crate::bits::BitReader;
use crate::crc32::Crc32;
use crate::huffman::Decoder;
use crate::inflate::{
    fixed_decoders, read_dynamic_tables, DIST_BASE, DIST_EXTRA, LENGTH_BASE, LENGTH_EXTRA,
};
use crate::{CodecError, Result};

/// How far back a match may reach.
const WINDOW: usize = 32 * 1024;
/// An error this close to the end of the input (in bits) may only mean
/// that the rest hasn't arrived: more than the longest symbol needs.
const LOOKAHEAD: usize = 64;
/// Longest gzip header accepted (it may hold a file name and a comment).
const MAX_HEADER: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Raw,
    Zlib,
    Gzip,
    /// zlib or raw, whichever the first bytes look like (HTTP's `deflate`).
    ZlibOrRaw,
}

enum Tables {
    Fixed,
    Dynamic(Box<(Decoder, Decoder)>),
}

enum State {
    Header,
    Block,
    Stored(usize),
    Symbols(Tables),
    Trailer,
    Done,
}

pub struct InflateStream {
    format: Format,
    state: State,
    last: bool,
    input: Vec<u8>,
    /// Position in `input`, in bits.
    pos: usize,
    /// The window, then the output not yet returned (from `start` on).
    out: Vec<u8>,
    start: usize,
    crc: Crc32,
    adler: Adler32,
    size: u32,
    /// A whole gzip member has been decoded.
    member: bool,
}

/// `Ok(None)`: the input ends before the item does.
type Step<T> = Result<Option<T>>;

impl InflateStream {
    pub fn new(format: Format) -> InflateStream {
        InflateStream {
            format,
            state: State::Header,
            last: false,
            input: Vec::new(),
            pos: 0,
            out: Vec::new(),
            start: 0,
            crc: Crc32::new(),
            adler: Adler32::new(),
            size: 0,
            member: false,
        }
    }

    /// Add input. Call [`InflateStream::read`] until it returns nothing.
    pub fn feed(&mut self, data: &[u8]) {
        let used = self.pos / 8;
        self.input.drain(..used);
        self.pos -= used * 8;
        self.input.extend_from_slice(data);
    }

    /// The next output, about `max` bytes at most; empty when more input is
    /// needed (or the data has ended).
    pub fn read(&mut self, max: usize) -> Result<Vec<u8>> {
        loop {
            let chunk = self.read_member(max)?;
            // the checksums come after all of the output
            if !chunk.is_empty() || !matches!(self.state, State::Trailer) || !self.trailer()? {
                return Ok(chunk);
            }
        }
    }

    fn read_member(&mut self, max: usize) -> Result<Vec<u8>> {
        while self.out.len() - self.start < max {
            if !self.step(max)? {
                break;
            }
        }
        let chunk = self.out[self.start..].to_vec();
        match self.format {
            Format::Gzip => self.crc.update(&chunk),
            Format::Zlib => self.adler.update(&chunk),
            _ => {}
        }
        self.size = self.size.wrapping_add(chunk.len() as u32);
        if self.out.len() > 4 * WINDOW {
            self.out.drain(..self.out.len() - WINDOW);
        }
        self.start = self.out.len();
        Ok(chunk)
    }

    /// Is the data complete? Call it when the input has ended and
    /// [`InflateStream::read`] returned nothing.
    pub fn finish(&self) -> Result<()> {
        let between_members = self.member && matches!(self.state, State::Header);
        if between_members || matches!(self.state, State::Done) {
            Ok(())
        } else {
            Err(CodecError::Truncated)
        }
    }

    /// No input at all so far (an empty body needs no gzip wrapping).
    pub fn is_empty(&self) -> bool {
        self.input.is_empty() && matches!(self.state, State::Header) && !self.member
    }

    fn rest(&self) -> &[u8] {
        &self.input[self.pos.div_ceil(8)..]
    }

    fn skip(&mut self, bytes: usize) {
        self.pos = (self.pos.div_ceil(8) + bytes) * 8;
    }

    /// Move on by one item; false when that needs more input or the caller
    /// (the trailer waits until all output was returned).
    fn step(&mut self, max: usize) -> Result<bool> {
        match &self.state {
            State::Header => self.header(),
            State::Block => self.block(),
            State::Stored(left) => {
                let left = *left;
                let room = max - (self.out.len() - self.start);
                let n = left.min(room).min(self.rest().len());
                let at = self.pos.div_ceil(8);
                self.out.extend_from_slice(&self.input[at..at + n]);
                self.skip(n);
                if left == n {
                    self.end_block();
                    return Ok(true);
                }
                self.state = State::Stored(left - n);
                Ok(n > 0)
            }
            State::Symbols(_) => self.symbols(max),
            State::Trailer | State::Done => Ok(false),
        }
    }

    fn end_block(&mut self) {
        self.state = if self.last {
            State::Trailer
        } else {
            State::Block
        };
    }

    fn header(&mut self) -> Result<bool> {
        let rest = self.rest();
        let used = match self.format {
            Format::Raw => Some(0),
            Format::Zlib => zlib_header(rest)?,
            Format::ZlibOrRaw if rest.len() < 2 => None,
            Format::ZlibOrRaw => {
                let zlib = crate::zlib::looks_like_zlib(rest);
                self.format = if zlib { Format::Zlib } else { Format::Raw };
                return Ok(true);
            }
            Format::Gzip => {
                if self.member && !rest.is_empty() && !b"\x1f\x8b".starts_with(&rest[..1]) {
                    // padding after the last member
                    self.state = State::Done;
                    return Ok(false);
                }
                gzip_header(rest)?
            }
        };
        let Some(used) = used else { return Ok(false) };
        self.skip(used);
        self.state = State::Block;
        Ok(true)
    }

    fn reader(&self) -> BitReader<'_> {
        let mut br = BitReader::new(&self.input[self.pos / 8..]);
        br.bits((self.pos % 8) as u32);
        br
    }

    /// The outcome of decoding one item: needing more input isn't an error.
    fn settle<T>(&self, r: Result<T>, br: &BitReader) -> Step<T> {
        let have = (self.input.len() - self.pos / 8) * 8;
        match r {
            Ok(v) if br.check().is_ok() => Ok(Some(v)),
            Ok(_) => Ok(None),
            Err(_) if br.bit_position() + LOOKAHEAD > have => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn block(&mut self) -> Result<bool> {
        let mut br = self.reader();
        let last = br.bits(1) == 1;
        let r = match br.bits(2) {
            0 => {
                br.align();
                let (len, nlen) = (br.bits(16), br.bits(16));
                if br.check().is_ok() && len != !nlen & 0xFFFF {
                    return Err(CodecError::Invalid("stored block length"));
                }
                Ok(State::Stored(len as usize))
            }
            1 => Ok(State::Symbols(Tables::Fixed)),
            2 => read_dynamic_tables(&mut br).map(|t| State::Symbols(Tables::Dynamic(Box::new(t)))),
            _ => Err(CodecError::Invalid("block type 3")),
        };
        let Some(state) = self.settle(r, &br)? else {
            return Ok(false);
        };
        self.pos = self.pos / 8 * 8 + br.bit_position();
        self.last = last;
        self.state = state;
        Ok(true)
    }

    fn symbols(&mut self, max: usize) -> Result<bool> {
        let State::Symbols(tables) = std::mem::replace(&mut self.state, State::Done) else {
            return Ok(false);
        };
        let (lit, dist) = match &tables {
            Tables::Fixed => fixed_decoders(),
            Tables::Dynamic(t) => (&t.0, &t.1),
        };
        let base = self.pos / 8 * 8;
        let mut out = std::mem::take(&mut self.out);
        let mut done = false;
        let mut stuck = Ok(false);
        let mut pos = self.pos;
        {
            let mut br = self.reader();
            while out.len() - self.start < max {
                match self.settle(symbol(&mut br, lit, dist, &mut out), &br) {
                    Ok(Some(end)) => {
                        pos = base + br.bit_position();
                        if end {
                            done = true;
                            break;
                        }
                    }
                    r => {
                        stuck = r.map(|_| true);
                        break;
                    }
                }
            }
        }
        self.out = out;
        self.pos = pos;
        self.state = State::Symbols(tables);
        if done {
            self.end_block();
        }
        stuck.map(|s| !s)
    }

    /// Check the trailer; true when another gzip member may follow.
    fn trailer(&mut self) -> Result<bool> {
        let rest = self.rest();
        match self.format {
            Format::Gzip if rest.len() >= 8 => {
                let word =
                    |i: usize| u32::from_le_bytes([rest[i], rest[i + 1], rest[i + 2], rest[i + 3]]);
                if word(0) != self.crc.finish() || word(4) != self.size {
                    return Err(CodecError::Invalid("gzip checksum mismatch"));
                }
                self.skip(8);
                self.member = true;
                self.crc = Crc32::new();
                self.size = 0;
                self.out.clear();
                self.start = 0;
                self.state = State::Header;
                Ok(true)
            }
            Format::Zlib if rest.len() >= 4 => {
                if u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]) != self.adler.finish() {
                    return Err(CodecError::Invalid("zlib adler32 mismatch"));
                }
                self.skip(4);
                self.state = State::Done;
                Ok(false)
            }
            Format::Gzip | Format::Zlib => Ok(false),
            Format::Raw | Format::ZlibOrRaw => {
                self.state = State::Done;
                Ok(false)
            }
        }
    }
}

/// Decode one literal, match or end-of-block (true) into `out`; nothing is
/// written when the input ends within it.
#[inline]
fn symbol(br: &mut BitReader, lit: &Decoder, dist: &Decoder, out: &mut Vec<u8>) -> Result<bool> {
    let sym = lit.decode(br)? as usize;
    if br.check().is_err() {
        return Ok(false);
    }
    if sym < 256 {
        out.push(sym as u8);
        return Ok(false);
    }
    if sym == 256 {
        return Ok(true);
    }
    let li = sym - 257;
    if li >= 29 {
        return Err(CodecError::Invalid("length symbol"));
    }
    let len = LENGTH_BASE[li] as usize + br.bits(LENGTH_EXTRA[li] as u32) as usize;
    let ds = dist.decode(br)? as usize;
    if ds >= 30 {
        return Err(CodecError::Invalid("distance symbol"));
    }
    let d = DIST_BASE[ds] as usize + br.bits(DIST_EXTRA[ds] as u32) as usize;
    if br.check().is_err() {
        return Ok(false);
    }
    if d > out.len() {
        return Err(CodecError::Invalid("distance too far back"));
    }
    let start = out.len() - d;
    if d >= len {
        out.extend_from_within(start..start + len);
    } else {
        for k in start..start + len {
            out.push(out[k]);
        }
    }
    Ok(false)
}

fn zlib_header(d: &[u8]) -> Step<usize> {
    if d.len() < 2 {
        return Ok(None);
    }
    if !crate::zlib::looks_like_zlib(d) {
        return Err(CodecError::Invalid("zlib header"));
    }
    if d[1] & 0x20 != 0 {
        return Err(CodecError::Unsupported("zlib preset dictionary"));
    }
    Ok(Some(2))
}

/// The length of the gzip header at the start of `d`.
fn gzip_header(d: &[u8]) -> Step<usize> {
    let magic = &[0x1f, 0x8b][..d.len().min(2)];
    if !d.starts_with(magic) {
        return Err(CodecError::Invalid("gzip magic"));
    }
    if d.len() > 2 && d[2] != 8 {
        return Err(CodecError::Unsupported("gzip compression method"));
    }
    let used = (|| {
        let flags = *d.get(3)?;
        let mut p = 10;
        if flags & 4 != 0 {
            p += 2 + u16::from_le_bytes([*d.get(p)?, *d.get(p + 1)?]) as usize;
        }
        for flag in [8, 16] {
            if flags & flag != 0 {
                p += d.get(p..)?.iter().position(|&b| b == 0)? + 1;
            }
        }
        if flags & 2 != 0 {
            p += 2;
        }
        (p <= d.len()).then_some(p)
    })();
    if used.is_none() && d.len() > MAX_HEADER {
        return Err(CodecError::Invalid("gzip header too long"));
    }
    Ok(used)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{deflate, gzip, zlib};

    fn sample() -> Vec<u8> {
        let mut x = 7u32;
        (0..200_000u32)
            .map(|i| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                if i % 5000 < 4000 {
                    b"the quick brown fox "[(i % 20) as usize]
                } else {
                    (x >> 16) as u8
                }
            })
            .collect()
    }

    fn run(format: Format, data: &[u8], piece: usize, max: usize) -> Result<Vec<u8>> {
        let mut s = InflateStream::new(format);
        let mut out = Vec::new();
        for c in data.chunks(piece) {
            s.feed(c);
            loop {
                let v = s.read(max)?;
                if v.is_empty() {
                    break;
                }
                assert!(v.len() < max + 258, "{} bytes at once", v.len());
                out.extend(v);
            }
        }
        s.finish()?;
        Ok(out)
    }

    #[test]
    fn pieces_of_any_size_give_the_same_output() {
        let data = sample();
        for level in [0, 1, 6, 9] {
            let raw = deflate::compress(&data, level);
            let z = zlib::compress(&data, level);
            let gz = gzip::compress(&data, level);
            for (piece, max) in [(1, 100), (7, 1000), (1000, 65536), (1 << 20, 4096)] {
                for (f, d) in [
                    (Format::Raw, &raw),
                    (Format::Zlib, &z),
                    (Format::Gzip, &gz),
                    (Format::ZlibOrRaw, &z),
                    (Format::ZlibOrRaw, &raw),
                ] {
                    let got = run(f, d, piece, max);
                    assert!(
                        got.as_ref() == Ok(&data),
                        "{f:?} level {level} in {piece}: {:?}",
                        got.map(|v| v.len())
                    );
                }
            }
        }
    }

    #[test]
    fn output_comes_before_the_end() {
        let gz = gzip::compress(&sample(), 6);
        let mut s = InflateStream::new(Format::Gzip);
        s.feed(&gz[..gz.len() / 2]);
        let first = s.read(1 << 20).unwrap();
        assert!(first.len() > 50_000 && sample().starts_with(&first));
        assert_eq!(s.finish(), Err(CodecError::Truncated));
    }

    #[test]
    fn members_padding_and_damage() {
        let mut two = gzip::compress(b"one,", 6);
        two.extend(gzip::compress(b"two", 6));
        for piece in [1, 100] {
            assert_eq!(run(Format::Gzip, &two, piece, 100).unwrap(), b"one,two");
        }
        let empty: Vec<u8> = gzip::compress(b"", 6).repeat(100_000);
        assert_eq!(run(Format::Gzip, &empty, 1 << 20, 100).unwrap(), b"");
        two.extend([0; 20]);
        assert_eq!(run(Format::Gzip, &two, 100, 100).unwrap(), b"one,two");

        let good = gzip::compress(&sample(), 6);
        let mut bad = good.clone();
        let n = bad.len();
        bad[n - 6] ^= 1;
        assert!(run(Format::Gzip, &bad, 1000, 4096).is_err());
        assert!(run(Format::Gzip, &good[..n - 1], 1000, 4096).is_err());
        // damage anywhere ends in an error or some output, never a panic
        for i in (0..n).step_by(97) {
            let mut bad = good.clone();
            bad[i] ^= 0x55;
            let _ = run(Format::Gzip, &bad, 777, 4096);
        }
    }
}
