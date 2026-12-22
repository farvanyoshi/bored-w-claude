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
