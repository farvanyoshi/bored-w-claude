//! Byte and bit readers. The larger functions are kept from being copied
//! into their many callers, which would double what those take.

use crate::{Error, Result};

/// A cursor over bytes that fails at the end instead of panicking.
#[derive(Clone)]
pub(crate) struct Bytes<'a> {
    pub data: &'a [u8],
}

macro_rules! ints {
    ($($name:ident $t:ty, $f:ident;)*) => {$(
        #[allow(dead_code)]
        pub fn $name(&mut self) -> Result<$t> {
            const N: usize = std::mem::size_of::<$t>();
            let mut b = [0u8; N];
            b.copy_from_slice(self.take(N)?);
            Ok(<$t>::$f(b))
        }
    )*};
}

impl<'a> Bytes<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Bytes { data }
    }
    #[inline(never)]
    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.data.len() {
            return Err(Error::Eof);
        }
        let (a, b) = self.data.split_at(n);
        self.data = b;
        Ok(a)
    }
    pub fn skip(&mut self, n: usize) -> Result<()> {
        self.take(n).map(|_| ())
    }
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
    ints! {
        u8 u8, from_be_bytes;
        be16 u16, from_be_bytes;
        be32 u32, from_be_bytes;
        be64 u64, from_be_bytes;
        le16 u16, from_le_bytes;
        le32 u32, from_le_bytes;
        le64 u64, from_le_bytes;
    }
}

/// Bits, most significant first (FLAC, MP3, VP9 headers). Past the end it
/// reads zeros; [`BitsMsb::overrun`] tells.
#[derive(Clone)]
pub(crate) struct BitsMsb<'a> {
    data: &'a [u8],
    /// Position in bits.
    pub pos: usize,
}

impl<'a> BitsMsb<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        BitsMsb { data, pos: 0 }
    }
    /// The next 32 bits without consuming them.
    #[inline]
    pub fn peek32(&self) -> u32 {
        let i = self.pos >> 3;
        let v = match self.data.get(i..i + 8) {
            Some(b) => u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
            None => (0..8).fold(0u64, |v, k| {
                v << 8 | self.data.get(i + k).copied().unwrap_or(0) as u64
            }),
        };
        ((v << (self.pos & 7)) >> 32) as u32
    }
    /// Up to 32 bits.
    #[inline(never)]
    pub fn get(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        let v = self.peek32() >> (32 - n);
        self.pos += n as usize;
        v
    }
    #[inline]
    pub fn flag(&mut self) -> bool {
        self.get(1) != 0
    }
    /// A two's complement number of `n` bits.
    pub fn signed(&mut self, n: u32) -> i32 {
        if n == 0 {
            return 0;
        }
        let v = self.get(n) << (32 - n);
        v as i32 >> (32 - n)
    }
    pub fn len_bits(&self) -> usize {
        self.data.len() * 8
    }
    pub fn overrun(&self) -> bool {
        self.pos > self.len_bits()
    }
}

/// Bits, least significant first (Vorbis).
pub(crate) struct BitsLsb<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BitsLsb<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        BitsLsb { data, pos: 0 }
    }
    #[inline]
    pub fn peek32(&self) -> u32 {
        let i = self.pos >> 3;
        let v = match self.data.get(i..i + 8) {
            Some(b) => u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
            None => (0..8).rev().fold(0u64, |v, k| {
                v << 8 | self.data.get(i + k).copied().unwrap_or(0) as u64
            }),
        };
        (v >> (self.pos & 7)) as u32
    }
    #[inline(never)]
    pub fn get(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        let v = self.peek32() & (u32::MAX >> (32 - n));
        self.pos += n as usize;
        v
    }
    #[inline]
    pub fn flag(&mut self) -> bool {
        self.get(1) != 0
    }
    #[inline]
    pub fn skip(&mut self, n: u32) {
        self.pos += n as usize;
    }
    #[inline]
    pub fn overrun(&self) -> bool {
        self.pos > self.data.len() * 8
    }
}

/// `value * num / den` for times, to the nearest and without overflow.
pub(crate) fn scale(value: i64, num: i64, den: i64) -> i64 {
    if den <= 0 {
        return 0;
    }
    let den = den as i128;
    let v = (value as i128 * num as i128 + den / 2).div_euclid(den);
    v.clamp(i64::MIN as i128 / 4, i64::MAX as i128 / 4) as i64
}
