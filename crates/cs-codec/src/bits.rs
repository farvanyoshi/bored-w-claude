//! LSB-first bit I/O as used by DEFLATE.

use crate::{CodecError, Result};

/// Reads bits least-significant-first from a byte slice. Reading past the end
/// yields zero bits; [`BitReader::check`] reports whether that happened.
pub struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    nbits: u32,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        BitReader {
            data,
            pos: 0,
            buf: 0,
            nbits: 0,
        }
    }

    /// Ensure at least 56 bits are buffered (zero-filled past the end).
    #[inline]
    pub fn refill(&mut self) {
        if self.pos + 8 <= self.data.len() {
            let mut b = [0u8; 8];
            b.copy_from_slice(&self.data[self.pos..self.pos + 8]);
            let v = u64::from_le_bytes(b);
            self.buf |= v << self.nbits;
            let take = (63 - self.nbits) / 8;
            self.pos += take as usize;
            self.nbits += take * 8;
        } else {
            while self.nbits <= 56 {
                let byte = if self.pos < self.data.len() {
                    self.data[self.pos]
                } else {
                    0
                };
                self.pos += 1; // may run past the end; tracked by `check`
                self.buf |= (byte as u64) << self.nbits;
                self.nbits += 8;
            }
        }
    }

    /// Peek `n` (<= 32) bits without consuming. Caller must have refilled.
    #[inline]
    pub fn peek(&self, n: u32) -> u32 {
        (self.buf & ((1u64 << n) - 1)) as u32
    }

    #[inline]
    pub fn consume(&mut self, n: u32) {
        debug_assert!(n <= self.nbits);
        self.buf >>= n;
        self.nbits -= n;
    }

    /// Read `n` (<= 32) bits.
    #[inline]
    pub fn bits(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        if self.nbits < n {
            self.refill();
        }
        let v = self.peek(n);
        self.consume(n);
        v
    }

    /// Discard bits up to the next byte boundary.
    pub fn align(&mut self) {
        let r = self.nbits % 8;
        self.consume(r);
    }

    /// Total bits consumed so far.
    pub fn bit_position(&self) -> usize {
        self.pos * 8 - self.nbits as usize
    }

    /// Index of the first byte not (even partially) consumed.
    pub fn byte_position(&self) -> usize {
        self.bit_position().div_ceil(8)
    }

    /// Error if more bits were consumed than the input holds.
    #[inline]
    pub fn check(&self) -> Result<()> {
        if self.bit_position() > self.data.len() * 8 {
            Err(CodecError::Truncated)
        } else {
            Ok(())
        }
    }

    /// Read `n` whole bytes after aligning (used for stored blocks).
    pub fn read_aligned_bytes(&mut self, n: usize, out: &mut Vec<u8>) -> Result<()> {
        debug_assert!(self.nbits % 8 == 0);
        // drain buffered bytes first
        let mut n = n;
        while n > 0 && self.nbits >= 8 {
            out.push(self.buf as u8);
            self.consume(8);
            n -= 1;
        }
        if n == 0 {
            return Ok(());
        }
        // buffer is empty now; pos points at the next byte to read
        let start = self.pos;
        if start + n > self.data.len() {
            return Err(CodecError::Truncated);
        }
        out.extend_from_slice(&self.data[start..start + n]);
        self.pos += n;
        self.buf = 0;
        self.nbits = 0;
        Ok(())
    }
}

/// Writes bits least-significant-first.
#[derive(Default)]
pub struct BitWriter {
    pub out: Vec<u8>,
    buf: u64,
    nbits: u32,
}

impl BitWriter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(n: usize) -> Self {
        BitWriter {
            out: Vec::with_capacity(n),
            buf: 0,
            nbits: 0,
        }
    }

    /// Write the low `n` (<= 32) bits of `v`.
    #[inline]
    pub fn write(&mut self, v: u32, n: u32) {
        debug_assert!(n <= 32);
        debug_assert!(n == 32 || v >> n == 0);
        self.buf |= (v as u64) << self.nbits;
        self.nbits += n;
        if self.nbits >= 32 {
            self.out.extend_from_slice(&(self.buf as u32).to_le_bytes());
            self.buf >>= 32;
            self.nbits -= 32;
        }
    }

    /// Pad with zero bits to a byte boundary.
    pub fn align(&mut self) {
        while self.nbits > 0 {
            self.out.push(self.buf as u8);
            self.buf >>= 8;
            self.nbits = self.nbits.saturating_sub(8);
        }
        self.buf = 0;
    }

    pub fn write_bytes(&mut self, b: &[u8]) {
        debug_assert!(self.nbits == 0);
        self.out.extend_from_slice(b);
    }

    pub fn bit_len(&self) -> usize {
        self.out.len() * 8 + self.nbits as usize
    }

    pub fn finish(mut self) -> Vec<u8> {
        self.align();
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip() {
        let mut w = BitWriter::new();
        let vals: Vec<(u32, u32)> = (0..500u32)
            .map(|i| {
                (
                    i.wrapping_mul(2654435761u32) >> (32 - (i % 17 + 1)),
                    i % 17 + 1,
                )
            })
            .collect();
        for &(v, n) in &vals {
            w.write(v, n);
        }
        let bytes = w.finish();
        let mut r = BitReader::new(&bytes);
        for &(v, n) in &vals {
            assert_eq!(r.bits(n), v);
        }
        r.check().unwrap();
    }
}
