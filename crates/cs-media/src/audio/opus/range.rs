//! The range coder. Both directions implement [`Coder`], so that the code
//! that splits bands and shares out bits is written once.

const TOP: u32 = 1 << 31;
const BOTTOM: u32 = TOP >> 8;

fn ilog(x: u32) -> u32 {
    32 - x.leading_zeros()
}

/// `r` leading bits in eighths, as both sides must compute it.
fn tell_frac(total: i32, rng: u32) -> i32 {
    const CORRECTION: [u32; 8] = [35733, 38967, 42495, 46340, 50535, 55109, 60097, 65535];
    let l = ilog(rng);
    let r = rng >> (l - 16);
    let mut b = (r >> 12) - 8;
    b += (r > CORRECTION[b as usize]) as u32;
    (total << 3) - (l * 8 + b) as i32
}

/// Coding symbols in either direction: an encoder writes the value it is
/// given and returns it, a decoder ignores it and returns what it read.
pub(super) trait Coder {
    const ENCODES: bool;
    /// Bits used so far, rounded up.
    fn tell(&self) -> i32;
    /// Eighths of a bit used so far.
    fn tell_frac(&self) -> i32;
    /// Where the value is among `ft`, to be followed by [`Coder::range`].
    fn find(&mut self, ft: u32) -> u32;
    /// The symbol that covers `fl..fh` of `ft`.
    fn range(&mut self, fl: u32, fh: u32, ft: u32);
    /// A bit that is set with probability `1 / (1 << logp)`.
    fn bit_logp(&mut self, bit: bool, logp: u32) -> bool;
    /// Raw bits.
    fn bits(&mut self, value: u32, n: u32) -> u32;

    /// A value below `ft`, all equally likely.
    fn uint(&mut self, value: u32, ft: u32) -> u32 {
        let top = ft - 1;
        let n = ilog(top);
        if n > 8 {
            let n = n - 8;
            let ft = (top >> n) + 1;
            let s = if Self::ENCODES {
                value >> n
            } else {
                self.find(ft)
            };
            self.range(s, s + 1, ft);
            let low = self.bits(value & ((1 << n) - 1), n);
            (s << n | low).min(top)
        } else {
            let s = if Self::ENCODES { value } else { self.find(ft) };
            self.range(s, s + 1, ft);
            s
        }
    }
}

pub(super) struct Decoder<'a> {
    buf: &'a [u8],
    offs: usize,
    end_offs: usize,
    window: u32,
    window_bits: u32,
    total: i32,
    pub rng: u32,
    val: u32,
    ext: u32,
    rem: u32,
}

impl<'a> Decoder<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        let mut d = Decoder {
            buf,
            offs: 0,
            end_offs: 0,
            window: 0,
            window_bits: 0,
            total: 33 - 24,
            rng: 1 << 7,
            val: 0,
            ext: 0,
            rem: 0,
        };
        d.rem = d.byte();
        d.val = d.rng - 1 - (d.rem >> 1);
        d.normalize();
        d
    }

    /// Bytes of the packet that belong to this coder.
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    /// Give up the last `n` bytes, which hold something else.
    pub fn cut(&mut self, n: usize) {
        self.buf = &self.buf[..self.buf.len() - n];
    }

    /// Pretend that everything has been read.
    pub fn skip_to_end(&mut self) {
        self.total += self.len() as i32 * 8 - self.tell();
    }

    fn byte(&mut self) -> u32 {
        let b = self.buf.get(self.offs).copied();
        self.offs += b.is_some() as usize;
        b.unwrap_or(0) as u32
    }

    #[inline(never)]
    fn normalize(&mut self) {
        while self.rng <= BOTTOM {
            self.total += 8;
            self.rng <<= 8;
            let last = self.rem;
            self.rem = self.byte();
            let sym = (last << 8 | self.rem) >> 1;
            self.val = ((self.val << 8) + (255 & !sym)) & (TOP - 1);
        }
    }

    /// A symbol from an inverse cumulative table that ends in 0.
    #[inline(never)]
    pub fn icdf(&mut self, table: &[u8], ftb: u32) -> i32 {
        let r = self.rng >> ftb;
        let mut s = self.rng;
        let mut i = 0;
        loop {
            let t = s;
            s = r * table[i] as u32;
            if self.val >= s {
                self.val -= s;
                self.rng = t - s;
                self.normalize();
                return i as i32;
            }
            i += 1;
        }
    }

    #[inline(never)]
    fn update(&mut self, fl: u32, fh: u32, ft: u32) {
        let s = self.ext.wrapping_mul(ft - fh);
        self.val = self.val.wrapping_sub(s);
        self.rng = if fl > 0 {
            self.ext * (fh - fl)
        } else {
            self.rng - s
        };
        self.normalize();
    }

    /// An energy change, Laplace distributed.
    #[inline(never)]
    pub fn laplace(&mut self, fs: u32, decay: u32) -> i32 {
        self.ext = self.rng >> 15;
        let fm = 32768 - (self.val / self.ext + 1).min(32768);
        let (mut val, mut fl, mut fs) = (0, 0, fs);
        if fm >= fs {
            val = 1;
            fl = fs;
            fs = laplace_first(fs, decay) + 1;
            while fs > 1 && fm >= fl + 2 * fs {
                fs *= 2;
                fl += fs;
                fs = (((fs - 2) * decay) >> 15) + 1;
                val += 1;
            }
            if fs <= 1 {
                let di = (fm - fl) >> 1;
                val += di as i32;
                fl += 2 * di;
            }
            if fm < fl + fs {
                val = -val;
            } else {
                fl += fs;
            }
        }
        self.update(fl, (fl + fs).min(32768), 32768);
        val
    }
}

fn laplace_first(fs0: u32, decay: u32) -> u32 {
    (32768 - 32 - fs0) * (16384 - decay) >> 15
}

impl Coder for Decoder<'_> {
    const ENCODES: bool = false;

    fn tell(&self) -> i32 {
        self.total - ilog(self.rng) as i32
    }
    fn tell_frac(&self) -> i32 {
        tell_frac(self.total, self.rng)
    }
    fn find(&mut self, ft: u32) -> u32 {
        self.ext = self.rng / ft;
        ft - (self.val / self.ext + 1).min(ft)
    }
    fn range(&mut self, fl: u32, fh: u32, ft: u32) {
        self.update(fl, fh, ft);
    }
    #[inline(never)]
    fn bit_logp(&mut self, _: bool, logp: u32) -> bool {
        let s = self.rng >> logp;
        let bit = self.val < s;
        if bit {
            self.rng = s;
        } else {
            self.val -= s;
            self.rng -= s;
        }
        self.normalize();
        bit
    }
    #[inline(never)]
    fn bits(&mut self, _: u32, n: u32) -> u32 {
        if self.window_bits < n {
            while self.window_bits <= 24 {
                let at = self.buf.len().checked_sub(self.end_offs + 1);
                let b = at.map_or(0, |i| self.buf[i]);
                self.end_offs += at.is_some() as usize;
                self.window |= (b as u32) << self.window_bits;
                self.window_bits += 8;
            }
        }
        let v = self.window & ((1u32 << n) - 1);
        self.window >>= n;
        self.window_bits -= n;
        self.total += n as i32;
        v
    }
}

/// Writes into a packet of a size that is known from the start: symbols
/// from the front, raw bits from the back.
pub(super) struct Encoder {
    buf: Vec<u8>,
    offs: usize,
    end_offs: usize,
    window: u32,
    window_bits: u32,
    total: i32,
    pub rng: u32,
    val: u32,
    /// Bytes of ones that a carry could still change, and the one before.
    ext: u32,
    rem: Option<u8>,
}

impl Encoder {
    pub fn new(bytes: usize) -> Encoder {
        Encoder {
            buf: vec![0; bytes],
            offs: 0,
            end_offs: 0,
            window: 0,
            window_bits: 0,
            total: 33,
            rng: TOP,
            val: 0,
            ext: 0,
            rem: None,
        }
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    fn put(&mut self, b: u8) {
        if self.offs + self.end_offs < self.buf.len() {
            self.buf[self.offs] = b;
            self.offs += 1;
        }
    }

    fn put_end(&mut self) {
        if self.offs + self.end_offs < self.buf.len() {
            self.end_offs += 1;
            let at = self.buf.len() - self.end_offs;
            self.buf[at] = self.window as u8;
        }
        self.window >>= 8;
        self.window_bits = self.window_bits.saturating_sub(8);
    }

    fn carry(&mut self, c: u32) {
        if c == 255 {
            self.ext += 1;
            return;
        }
        let carry = (c >> 8) as u8;
        if let Some(b) = self.rem {
            self.put(b.wrapping_add(carry));
        }
        for _ in 0..std::mem::take(&mut self.ext) {
            self.put(255u8.wrapping_add(carry));
        }
        self.rem = Some(c as u8);
    }

    #[inline(never)]
    fn normalize(&mut self) {
        while self.rng <= BOTTOM {
            self.carry(self.val >> 23);
            self.val = (self.val << 8) & (TOP - 1);
            self.rng <<= 8;
            self.total += 8;
        }
    }

    /// Symbol `s` of an inverse cumulative table that ends in 0.
    #[inline(never)]
    pub fn icdf(&mut self, s: usize, table: &[u8], ftb: u32) {
        let r = self.rng >> ftb;
        if s > 0 {
            self.val += self.rng - r * table[s - 1] as u32;
            self.rng = r * (table[s - 1] - table[s]) as u32;
        } else {
            self.rng -= r * table[s] as u32;
        }
        self.normalize();
    }

    /// An energy change, Laplace distributed. Returns the one that was
    /// written, which is smaller if there is no code for it.
    #[inline(never)]
    pub fn laplace(&mut self, value: i32, fs: u32, decay: u32) -> i32 {
        let (negative, size) = (value < 0, value.unsigned_abs());
        let (mut fl, mut fs, mut value) = (0, fs, value);
        if size > 0 {
            fl = fs;
            fs = laplace_first(fs, decay);
            let mut i = 1;
            while fs > 0 && i < size {
                fs *= 2;
                fl += fs + 2;
                fs = (fs * decay) >> 15;
                i += 1;
            }
            if fs == 0 {
                let most = (32768 - fl + negative as u32) >> 1;
                let more = (size - i).min(most - 1);
                fl += 2 * more + !negative as u32;
                fs = 1.min(32768 - fl);
                let size = (i + more) as i32;
                value = if negative { -size } else { size };
            } else {
                fs += 1;
                fl += if negative { 0 } else { fs };
            }
        }
        self.range(fl, fl + fs, 32768);
        value
    }

    /// The packet.
    pub fn finish(mut self) -> Vec<u8> {
        // as few bits as tell the range
        let mut l = 32 - ilog(self.rng) as i32;
        let mut mask = (TOP - 1) >> l;
        let mut end = (self.val + mask) & !mask;
        if (end | mask) >= self.val + self.rng {
            l += 1;
            mask >>= 1;
            end = (self.val + mask) & !mask;
        }
        while l > 0 {
            self.carry(end >> 23);
            end = (end << 8) & (TOP - 1);
            l -= 8;
        }
        if self.rem.is_some() || self.ext > 0 {
            self.carry(0);
        }
        while self.window_bits >= 8 {
            self.put_end();
        }
        if self.window_bits > 0 && self.end_offs < self.buf.len() {
            let at = self.buf.len() - self.end_offs - 1;
            // the last byte may be shared with the range coder's
            if self.offs > at {
                self.window &= (1 << -l) - 1;
            }
            self.buf[at] |= self.window as u8;
        }
        self.buf
    }
}

impl Coder for Encoder {
    const ENCODES: bool = true;

    fn tell(&self) -> i32 {
        self.total - ilog(self.rng) as i32
    }
    fn tell_frac(&self) -> i32 {
        tell_frac(self.total, self.rng)
    }
    fn find(&mut self, _: u32) -> u32 {
        0
    }
    fn range(&mut self, fl: u32, fh: u32, ft: u32) {
        let r = self.rng / ft;
        if fl > 0 {
            self.val += self.rng - r * (ft - fl);
            self.rng = r * (fh - fl);
        } else {
            self.rng -= r * (ft - fh);
        }
        self.normalize();
    }
    #[inline(never)]
    fn bit_logp(&mut self, bit: bool, logp: u32) -> bool {
        let s = self.rng >> logp;
        if bit {
            self.val += self.rng - s;
            self.rng = s;
        } else {
            self.rng -= s;
        }
        self.normalize();
        bit
    }
    #[inline(never)]
    fn bits(&mut self, value: u32, n: u32) -> u32 {
        while self.window_bits + n > 32 {
            self.put_end();
        }
        self.window |= value << self.window_bits;
        self.window_bits += n;
        self.total += n as i32;
        while self.window_bits >= 8 {
            self.put_end();
        }
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_is_read() {
        let mut seed = 7u32;
        let mut rand = |n: u32| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) % n
        };
        for _ in 0..300 {
            let ops: Vec<[u32; 3]> = (0..rand(60) + 1)
                .map(|_| [rand(5), rand(1 << 24), rand(1 << 24)])
                .collect();
            let table = [200, 130, 9, 0];
            let mut e = Encoder::new(300);
            let mut want = Vec::new();
            let mut tells = Vec::new();
            for &[op, a, b] in &ops {
                want.push(match op {
                    0 => e.uint(a % (b + 2), b + 2) as i32,
                    1 => e.bits(a & 0x3ff, 10) as i32,
                    2 => e.bit_logp(a % 8 == 0, 3) as i32,
                    3 => {
                        e.icdf(a as usize % 4, &table, 8);
                        a as i32 % 4
                    }
                    _ => e.laplace(a as i32 % 41 - 20, 72 << 7, 127 << 6),
                });
                tells.push(e.tell_frac());
            }
            let data = e.finish();
            let mut d = Decoder::new(&data);
            for ((&[op, _, b], want), tell) in ops.iter().zip(want).zip(tells) {
                let got = match op {
                    0 => d.uint(0, b + 2) as i32,
                    1 => d.bits(0, 10) as i32,
                    2 => d.bit_logp(false, 3) as i32,
                    3 => d.icdf(&table, 8),
                    _ => d.laplace(72 << 7, 127 << 6),
                };
                assert_eq!((got, d.tell_frac()), (want, tell));
            }
        }
    }
}
