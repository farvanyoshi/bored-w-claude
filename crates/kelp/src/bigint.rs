//! Arbitrary-precision integers: the values behind BigInt.
//!
//! A [`BigInt`] is a sign and a magnitude of 32-bit limbs, least
//! significant first, with no high zero limbs (zero is the empty
//! magnitude and is never negative), so derived equality and hashing
//! are value equality. Multiplication is schoolbook, division is Knuth's
//! algorithm D, and the bitwise operators work on the infinite two's
//! complement form the specification describes.
//!
//! Every operation that can make a number grow checks the result's size
//! against [`MAX_BITS`] *before* doing the work and returns `None` past
//! it; the VM turns that into `RangeError: Maximum BigInt size exceeded`
//! (V8's message), so a script can't ask for an allocation that aborts
//! the process or a multiplication that runs for minutes.

use std::cmp::Ordering;

/// The largest BigInt a script can make, in bits (1 Mi bits = 128 KiB;
/// V8 allows 2^30). Formatting a number this size in decimal takes about
/// a second.
pub const MAX_BITS: u64 = 1 << 20;

/// Why text didn't parse as a BigInt.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ParseError {
    /// Not an integer in the expected syntax.
    Invalid,
    /// An integer, but bigger than [`MAX_BITS`].
    TooBig,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct BigInt {
    neg: bool,
    mag: Vec<u32>,
}

fn trim(v: &mut Vec<u32>) {
    while v.last() == Some(&0) {
        v.pop();
    }
}

fn cmp_mag(a: &[u32], b: &[u32]) -> Ordering {
    if a.len() != b.len() {
        return a.len().cmp(&b.len());
    }
    for i in (0..a.len()).rev() {
        if a[i] != b[i] {
            return a[i].cmp(&b[i]);
        }
    }
    Ordering::Equal
}

fn add_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
    let (a, b) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    let mut out = Vec::with_capacity(a.len() + 1);
    let mut carry = 0u64;
    for i in 0..a.len() {
        let s = a[i] as u64 + *b.get(i).unwrap_or(&0) as u64 + carry;
        out.push(s as u32);
        carry = s >> 32;
    }
    if carry != 0 {
        out.push(carry as u32);
    }
    out
}

/// `a - b` for `a >= b`.
fn sub_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len());
    let mut borrow = 0i64;
    for i in 0..a.len() {
        let mut d = a[i] as i64 - *b.get(i).unwrap_or(&0) as i64 - borrow;
        if d < 0 {
            d += 1 << 32;
            borrow = 1;
        } else {
            borrow = 0;
        }
        out.push(d as u32);
    }
    trim(&mut out);
    out
}

fn mul_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
    if a.is_empty() || b.is_empty() {
        return Vec::new();
    }
    let mut out = vec![0u32; a.len() + b.len()];
    for (i, &x) in a.iter().enumerate() {
        if x == 0 {
            continue;
        }
        let mut carry = 0u64;
        for (j, &y) in b.iter().enumerate() {
            let t = x as u64 * y as u64 + out[i + j] as u64 + carry;
            out[i + j] = t as u32;
            carry = t >> 32;
        }
        let mut k = i + b.len();
        while carry != 0 {
            let t = out[k] as u64 + carry;
            out[k] = t as u32;
            carry = t >> 32;
            k += 1;
        }
    }
    trim(&mut out);
    out
}

/// Divide by one limb: (quotient, remainder).
fn divrem_small(a: &[u32], d: u32) -> (Vec<u32>, u32) {
    let mut q = vec![0u32; a.len()];
    let mut r = 0u64;
    for i in (0..a.len()).rev() {
        let cur = (r << 32) | a[i] as u64;
        q[i] = (cur / d as u64) as u32;
        r = cur % d as u64;
    }
    trim(&mut q);
    (q, r as u32)
}

/// Shift left by fewer than 32 bits, keeping `extra` more limbs.
fn shl_bits(a: &[u32], s: u32, extra: usize) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len() + extra);
    let mut carry = 0u32;
    for &x in a {
        if s == 0 {
            out.push(x);
        } else {
            out.push((x << s) | carry);
            carry = x >> (32 - s);
        }
    }
    out.push(carry);
    while out.len() < a.len() + extra {
        out.push(0);
    }
    out.truncate(a.len() + extra.max(1));
    out
}

/// Knuth's algorithm D: (quotient, remainder) of magnitudes, `v` nonzero.
fn divrem_mag(u: &[u32], v: &[u32]) -> (Vec<u32>, Vec<u32>) {
    if cmp_mag(u, v) == Ordering::Less {
        return (Vec::new(), u.to_vec());
    }
    if v.len() == 1 {
        let (q, r) = divrem_small(u, v[0]);
        return (q, if r == 0 { Vec::new() } else { vec![r] });
    }
    let n = v.len();
    let m = u.len() - n;
    let s = v[n - 1].leading_zeros();
    let mut vn = shl_bits(v, s, 1);
    vn.truncate(n);
    let mut un = shl_bits(u, s, 1);
    let mut q = vec![0u32; m + 1];
    let b: u64 = 1 << 32;
    for j in (0..=m).rev() {
        let num = ((un[j + n] as u64) << 32) | un[j + n - 1] as u64;
        let mut qhat = num / vn[n - 1] as u64;
        let mut rhat = num % vn[n - 1] as u64;
        while qhat >= b || qhat * vn[n - 2] as u64 > ((rhat << 32) | un[j + n - 2] as u64) {
            qhat -= 1;
            rhat += vn[n - 1] as u64;
            if rhat >= b {
                break;
            }
        }
        let mut borrow = 0i64;
        let mut carry = 0u64;
        for i in 0..n {
            let p = qhat * vn[i] as u64 + carry;
            carry = p >> 32;
            let t = un[i + j] as i64 - borrow - (p & 0xffff_ffff) as i64;
            un[i + j] = t as u32;
            borrow = (t < 0) as i64;
        }
        let t = un[j + n] as i64 - borrow - carry as i64;
        un[j + n] = t as u32;
        if t < 0 {
            qhat -= 1;
            let mut c = 0u64;
            for i in 0..n {
                let s = un[i + j] as u64 + vn[i] as u64 + c;
                un[i + j] = s as u32;
                c = s >> 32;
            }
            un[j + n] = un[j + n].wrapping_add(c as u32);
        }
        q[j] = qhat as u32;
    }
    trim(&mut q);
    let mut r: Vec<u32> = Vec::with_capacity(n);
    for i in 0..n {
        let lo = un[i] >> s;
        let hi = if s == 0 || i + 1 >= un.len() {
            0
        } else {
            un[i + 1] << (32 - s)
        };
        r.push(lo | hi);
    }
    trim(&mut r);
    (q, r)
}

fn bit_len_mag(a: &[u32]) -> u64 {
    match a.last() {
        None => 0,
        Some(&top) => (a.len() as u64 - 1) * 32 + (32 - top.leading_zeros() as u64),
    }
}

/// Magnitude shifted left by `s` bits.
fn shl_mag(a: &[u32], s: u64) -> Vec<u32> {
    if a.is_empty() {
        return Vec::new();
    }
    let limbs = (s / 32) as usize;
    let mut out = vec![0u32; limbs];
    out.extend(shl_bits(a, (s % 32) as u32, 1));
    trim(&mut out);
    out
}

/// Magnitude shifted right by `s` bits, and whether a 1 bit fell off.
fn shr_mag(a: &[u32], s: u64) -> (Vec<u32>, bool) {
    let limbs = (s / 32).min(a.len() as u64) as usize;
    let bits = (s % 32) as u32;
    let mut lost = a[..limbs].iter().any(|&x| x != 0);
    if s / 32 >= a.len() as u64 {
        return (Vec::new(), lost || !a.is_empty());
    }
    let rest = &a[limbs..];
    let mut out = Vec::with_capacity(rest.len());
    if bits == 0 {
        out.extend_from_slice(rest);
    } else {
        lost |= rest[0] & ((1 << bits) - 1) != 0;
        for i in 0..rest.len() {
            let hi = rest.get(i + 1).map(|&x| x << (32 - bits)).unwrap_or(0);
            out.push((rest[i] >> bits) | hi);
        }
    }
    trim(&mut out);
    (out, lost)
}

/// Digits of `mag` (below `pows[k]`^2) into `out`, left-padded with zeros
/// to `pad` digits when it is a lower half.
#[allow(clippy::too_many_arguments)]
fn format_rec(
    mag: &[u32],
    k: usize,
    pad: Option<usize>,
    pows: &[Vec<u32>],
    chunk: usize,
    radix: u32,
    pow: u32,
    out: &mut Vec<u8>,
) {
    if mag.len() <= 24 || k == 0 {
        let mut digits: Vec<u8> = Vec::new();
        let mut cur = mag.to_vec();
        while !cur.is_empty() {
            let (q, mut r) = divrem_small(&cur, pow);
            cur = q;
            for _ in 0..chunk {
                if cur.is_empty() && r == 0 {
                    break;
                }
                let d = (r % radix) as u8;
                r /= radix;
                digits.push(if d < 10 { b'0' + d } else { b'a' + d - 10 });
            }
        }
        if let Some(w) = pad {
            while digits.len() < w {
                digits.push(b'0');
            }
        }
        digits.reverse();
        out.extend_from_slice(&digits);
        return;
    }
    let width = chunk << k;
    if cmp_mag(mag, &pows[k]) == Ordering::Less {
        format_rec(mag, k - 1, pad, pows, chunk, radix, pow, out);
        return;
    }
    let (q, r) = divrem_mag(mag, &pows[k]);
    format_rec(
        &q,
        k - 1,
        pad.map(|w| w - width),
        pows,
        chunk,
        radix,
        pow,
        out,
    );
    format_rec(&r, k - 1, Some(width), pows, chunk, radix, pow, out);
}

fn digit_val(c: u8) -> Option<u32> {
    match c {
        b'0'..=b'9' => Some((c - b'0') as u32),
        b'a'..=b'z' => Some((c - b'a') as u32 + 10),
        b'A'..=b'Z' => Some((c - b'A') as u32 + 10),
        _ => None,
    }
}

impl BigInt {
    pub fn zero() -> BigInt {
        BigInt::default()
    }

    fn make(neg: bool, mut mag: Vec<u32>) -> BigInt {
        trim(&mut mag);
        let neg = neg && !mag.is_empty();
        BigInt { neg, mag }
    }

    pub fn from_u64(n: u64) -> BigInt {
        BigInt::make(false, vec![n as u32, (n >> 32) as u32])
    }

    pub fn from_i64(n: i64) -> BigInt {
        let mut b = BigInt::from_u64(n.unsigned_abs());
        b.neg = n < 0;
        b
    }

    pub fn is_zero(&self) -> bool {
        self.mag.is_empty()
    }

    pub fn is_negative(&self) -> bool {
        self.neg
    }

    /// The number of bits of the magnitude.
    pub fn bit_len(&self) -> u64 {
        bit_len_mag(&self.mag)
    }

    /// An integral finite Number as a BigInt (None for fractions, NaN and
    /// infinities).
    pub fn from_f64(f: f64) -> Option<BigInt> {
        if !f.is_finite() || f.fract() != 0.0 {
            return None;
        }
        if f == 0.0 {
            return Some(BigInt::zero());
        }
        let bits = f.to_bits();
        let exp = ((bits >> 52) & 0x7ff) as i64;
        let mant = (bits & ((1 << 52) - 1)) | (1 << 52);
        // f = mant * 2^(exp - 1075); integral, so a negative shift drops zeros
        let sh = exp - 1075;
        let m = BigInt::from_u64(mant);
        let mut r = if sh >= 0 {
            BigInt::make(false, shl_mag(&m.mag, sh as u64))
        } else {
            BigInt::make(false, shr_mag(&m.mag, (-sh) as u64).0)
        };
        r.neg = f < 0.0;
        Some(r)
    }

    /// The Number nearest to this value (ties to even), as `Number(x)`.
    pub fn to_f64(&self) -> f64 {
        let len = self.bit_len();
        let mag = if len <= 64 {
            let lo = *self.mag.first().unwrap_or(&0) as u64;
            let hi = *self.mag.get(1).unwrap_or(&0) as u64;
            ((hi << 32) | lo) as f64
        } else if len > 1025 {
            f64::INFINITY
        } else {
            // the top 64 bits, with a sticky bit for anything below them
            let (top, lost) = shr_mag(&self.mag, len - 64);
            let lo = *top.first().unwrap_or(&0) as u64;
            let hi = *top.get(1).unwrap_or(&0) as u64;
            let m = ((hi << 32) | lo) | lost as u64;
            let e = (len - 64) as i32;
            (m as f64) * 2f64.powi(e.min(1000)) * 2f64.powi((e - 1000).max(0))
        };
        if self.neg {
            -mag
        } else {
            mag
        }
    }

    /// The low 64 bits of the two's complement form (`BigInt.asUintN(64, x)`).
    pub fn to_u64_wrapping(&self) -> u64 {
        let lo = *self.mag.first().unwrap_or(&0) as u64;
        let hi = *self.mag.get(1).unwrap_or(&0) as u64;
        let m = (hi << 32) | lo;
        if self.neg {
            m.wrapping_neg()
        } else {
            m
        }
    }

    /// The value as an i64, if it fits.
    pub fn to_i64(&self) -> Option<i64> {
        if self.bit_len() > 64 {
            return None;
        }
        let m = self.to_u64_wrapping();
        let v = m as i64;
        // in range when the sign of the wrapped value matches
        if self.is_zero() || (v < 0) == self.neg {
            Some(v)
        } else {
            None
        }
    }

    /// Digits in `radix` (2 to 36) with no sign or prefix; None if a
    /// character isn't a digit, there are none, or the number would be
    /// bigger than [`MAX_BITS`].
    pub fn parse_digits(s: &[u8], radix: u32) -> Option<BigInt> {
        BigInt::parse_digits_checked(s, radix).ok()
    }

    /// [`BigInt::parse_digits`], telling a number that is too big
    /// (checked before any work) from text that isn't one.
    pub fn parse_digits_checked(s: &[u8], radix: u32) -> Result<BigInt, ParseError> {
        if s.is_empty() || s.iter().any(|&c| digit_val(c).is_none_or(|d| d >= radix)) {
            return Err(ParseError::Invalid);
        }
        let first = s.iter().position(|&c| c != b'0').unwrap_or(s.len());
        let s = &s[first..];
        // each digit after the first adds at least floor(log2(radix)) bits
        let per = 31 - radix.leading_zeros() as u64;
        if (s.len() as u64).saturating_sub(1) * per >= MAX_BITS {
            return Err(ParseError::TooBig);
        }
        // as many digits per step as fit in a limb
        let mut chunk = 1usize;
        let mut pow = radix as u64;
        while pow * radix as u64 <= u32::MAX as u64 {
            pow *= radix as u64;
            chunk += 1;
        }
        let mut mag: Vec<u32> = Vec::new();
        for part in s.chunks(chunk) {
            let mut v = 0u64;
            for &c in part {
                v = v * radix as u64 + digit_val(c).unwrap_or(0) as u64;
            }
            let mul = (radix as u64).pow(part.len() as u32);
            // mag = mag * mul + v
            let mut carry = v;
            for x in mag.iter_mut() {
                let t = *x as u64 * mul + carry;
                *x = t as u32;
                carry = t >> 32;
            }
            while carry != 0 {
                mag.push(carry as u32);
                carry >>= 32;
            }
        }
        let bi = BigInt::make(false, mag);
        if bi.bit_len() > MAX_BITS {
            return Err(ParseError::TooBig);
        }
        Ok(bi)
    }

    /// StringToBigInt: whitespace around, then a decimal integer with an
    /// optional sign, or a `0x`/`0o`/`0b` integer. The empty string is
    /// 0n. None when the text isn't one (`BigInt("1.5")` is a SyntaxError).
    pub fn parse_js(text: &str) -> Option<BigInt> {
        BigInt::parse_js_checked(text).ok()
    }

    /// [`BigInt::parse_js`], telling a number that is too big from text
    /// that isn't one.
    pub fn parse_js_checked(text: &str) -> Result<BigInt, ParseError> {
        let t = text.trim_matches(crate::numfmt::is_js_whitespace);
        if t.is_empty() {
            return Ok(BigInt::zero());
        }
        let b = t.as_bytes();
        if b.len() > 2 && b[0] == b'0' {
            let radix = match b[1] {
                b'x' | b'X' => 16,
                b'o' | b'O' => 8,
                b'b' | b'B' => 2,
                _ => 0,
            };
            if radix != 0 {
                return BigInt::parse_digits_checked(&b[2..], radix);
            }
        }
        let (neg, digits) = match b[0] {
            b'-' => (true, &b[1..]),
            b'+' => (false, &b[1..]),
            _ => (false, b),
        };
        let mut r = BigInt::parse_digits_checked(digits, 10)?;
        r.neg = neg && !r.is_zero();
        Ok(r)
    }

    /// The digits in `radix` (2 to 36), lowercase, with a `-` sign.
    ///
    /// Divide and conquer: split by radix^(c·2^k) (c digits fit in a
    /// limb) and format both halves, so most of the work is Knuth
    /// division's multiply-adds rather than one hardware division per
    /// limb per output chunk; a number of [`MAX_BITS`] formats in a
    /// fraction of a second.
    pub fn to_string_radix(&self, radix: u32) -> String {
        if self.is_zero() {
            return "0".into();
        }
        let mut chunk = 1usize;
        let mut pow = radix as u64;
        while pow * radix as u64 <= u32::MAX as u64 {
            pow *= radix as u64;
            chunk += 1;
        }
        // pows[k] = radix^(chunk * 2^k), up to the first whose square
        // exceeds the number
        let mut pows: Vec<Vec<u32>> = vec![vec![pow as u32]];
        while bit_len_mag(pows.last().unwrap()) * 2 <= self.bit_len() + 1 {
            let p = pows.last().unwrap();
            let sq = mul_mag(p, p);
            pows.push(sq);
        }
        let mut out: Vec<u8> = Vec::new();
        if self.neg {
            out.push(b'-');
        }
        format_rec(
            &self.mag,
            pows.len() - 1,
            None,
            &pows,
            chunk,
            radix,
            pow as u32,
            &mut out,
        );
        String::from_utf8(out).unwrap_or_default()
    }

    pub fn neg(&self) -> BigInt {
        BigInt::make(!self.neg, self.mag.clone())
    }

    pub fn abs_cmp(&self, o: &BigInt) -> Ordering {
        cmp_mag(&self.mag, &o.mag)
    }

    pub fn add(&self, o: &BigInt) -> Option<BigInt> {
        if self.bit_len().max(o.bit_len()) >= MAX_BITS {
            return None;
        }
        Some(if self.neg == o.neg {
            BigInt::make(self.neg, add_mag(&self.mag, &o.mag))
        } else if cmp_mag(&self.mag, &o.mag) != Ordering::Less {
            BigInt::make(self.neg, sub_mag(&self.mag, &o.mag))
        } else {
            BigInt::make(o.neg, sub_mag(&o.mag, &self.mag))
        })
    }

    pub fn sub(&self, o: &BigInt) -> Option<BigInt> {
        self.add(&o.neg())
    }

    pub fn mul(&self, o: &BigInt) -> Option<BigInt> {
        if self.is_zero() || o.is_zero() {
            return Some(BigInt::zero());
        }
        if self.bit_len() + o.bit_len() > MAX_BITS + 1 {
            return None;
        }
        Some(BigInt::make(self.neg != o.neg, mul_mag(&self.mag, &o.mag)))
    }

    /// Truncating division and remainder (the remainder takes the
    /// dividend's sign); None for a zero divisor.
    pub fn div_rem(&self, o: &BigInt) -> Option<(BigInt, BigInt)> {
        if o.is_zero() {
            return None;
        }
        let (q, r) = divrem_mag(&self.mag, &o.mag);
        Some((
            BigInt::make(self.neg != o.neg, q),
            BigInt::make(self.neg, r),
        ))
    }

    /// `self ** e` for `e >= 0`; None when the result is too big.
    pub fn pow(&self, e: &BigInt) -> Option<BigInt> {
        if e.is_zero() {
            return Some(BigInt::from_u64(1));
        }
        if self.is_zero() || (self.mag.len() == 1 && self.mag[0] == 1) {
            let odd = e.mag[0] & 1 == 1;
            return Some(BigInt::make(self.neg && odd, self.mag.clone()));
        }
        let ee = e.to_i64()? as u64;
        let bl = self.bit_len();
        // |self| >= 2^(bl-1), so the result has at least (bl-1)*e+1 bits
        if (bl - 1).checked_mul(ee)? >= MAX_BITS {
            return None;
        }
        let odd = ee & 1 == 1;
        if self.mag.len() == 1 && self.mag[0].is_power_of_two() {
            let sh = (bl - 1) * ee;
            return Some(BigInt::make(self.neg && odd, shl_mag(&[1], sh)));
        }
        let mut base = BigInt::make(false, self.mag.clone());
        let mut acc = BigInt::from_u64(1);
        let mut k = ee;
        loop {
            if k & 1 == 1 {
                acc = acc.mul(&base)?;
            }
            k >>= 1;
            if k == 0 {
                break;
            }
            base = base.mul(&base)?;
        }
        acc.neg = self.neg && odd;
        Some(acc)
    }

    /// `self << n` (a negative `n` shifts right); None when too big.
    pub fn shl(&self, n: i64) -> Option<BigInt> {
        if n < 0 {
            return Some(self.shr(n.unsigned_abs()));
        }
        if self.is_zero() {
            return Some(BigInt::zero());
        }
        if self.bit_len() + n as u64 > MAX_BITS {
            return None;
        }
        Some(BigInt::make(self.neg, shl_mag(&self.mag, n as u64)))
    }

    /// `self >> n`: floor division by 2^n.
    pub fn shr(&self, n: u64) -> BigInt {
        let (m, lost) = shr_mag(&self.mag, n);
        if self.neg && lost {
            BigInt::make(true, add_mag(&m, &[1]))
        } else {
            BigInt::make(self.neg, m)
        }
    }

    /// The two's complement form in `len` limbs (sign-extended).
    fn twos(&self, len: usize) -> Vec<u32> {
        let mut v = self.mag.clone();
        v.resize(len, 0);
        if self.neg {
            let mut carry = 1u64;
            for x in v.iter_mut() {
                let t = (!*x) as u64 + carry;
                *x = t as u32;
                carry = t >> 32;
            }
        }
        v
    }

    fn from_twos(mut v: Vec<u32>) -> BigInt {
        let neg = v.last().is_some_and(|&t| t >> 31 == 1);
        if neg {
            let mut carry = 1u64;
            for x in v.iter_mut() {
                let t = (!*x) as u64 + carry;
                *x = t as u32;
                carry = t >> 32;
            }
        }
        BigInt::make(neg, v)
    }

    fn bitwise(&self, o: &BigInt, f: impl Fn(u32, u32) -> u32) -> BigInt {
        let len = self.mag.len().max(o.mag.len()) + 1;
        let (a, b) = (self.twos(len), o.twos(len));
        BigInt::from_twos(a.iter().zip(&b).map(|(&x, &y)| f(x, y)).collect())
    }

    pub fn and(&self, o: &BigInt) -> BigInt {
        self.bitwise(o, |x, y| x & y)
    }

    pub fn or(&self, o: &BigInt) -> BigInt {
        self.bitwise(o, |x, y| x | y)
    }

    pub fn xor(&self, o: &BigInt) -> BigInt {
        self.bitwise(o, |x, y| x ^ y)
    }

    /// `~self`, which is `-self - 1`.
    pub fn not(&self) -> BigInt {
        if self.neg {
            BigInt::make(false, sub_mag(&self.mag, &[1]))
        } else {
            BigInt::make(true, add_mag(&self.mag, &[1]))
        }
    }

    /// `BigInt.asUintN(bits, self)`: the value modulo 2^bits.
    pub fn as_uint_n(&self, bits: u64) -> Option<BigInt> {
        if bits == 0 {
            return Some(BigInt::zero());
        }
        if !self.neg && self.bit_len() <= bits {
            return Some(self.clone());
        }
        // |self| mod 2^bits
        let limbs = bits.div_ceil(32).min(self.mag.len() as u64) as usize;
        let mut low = self.mag[..limbs].to_vec();
        if bits / 32 < low.len() as u64 && bits % 32 != 0 {
            let i = (bits / 32) as usize;
            low[i] &= (1u32 << (bits % 32)) - 1;
        }
        trim(&mut low);
        if !self.neg || low.is_empty() {
            return Some(BigInt::make(false, low));
        }
        if bits > MAX_BITS {
            return None;
        }
        Some(BigInt::make(false, sub_mag(&shl_mag(&[1], bits), &low)))
    }

    /// `BigInt.asIntN(bits, self)`: the value as a signed `bits`-bit
    /// integer.
    pub fn as_int_n(&self, bits: u64) -> Option<BigInt> {
        if bits == 0 {
            return Some(BigInt::zero());
        }
        if self.bit_len() < bits {
            return Some(self.clone());
        }
        let r = self.as_uint_n(bits)?;
        if r.bit_len() == bits {
            Some(BigInt::make(true, sub_mag(&shl_mag(&[1], bits), &r.mag)))
        } else {
            Some(r)
        }
    }

    /// Compare with a Number; None when it is NaN.
    pub fn cmp_f64(&self, f: f64) -> Option<Ordering> {
        if f.is_nan() {
            return None;
        }
        if f.is_infinite() {
            return Some(if f > 0.0 {
                Ordering::Less
            } else {
                Ordering::Greater
            });
        }
        let fl = f.floor();
        let b = BigInt::from_f64(fl)?;
        Some(match self.cmp(&b) {
            Ordering::Equal if fl != f => Ordering::Less,
            o => o,
        })
    }
}

impl PartialOrd for BigInt {
    fn partial_cmp(&self, o: &BigInt) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for BigInt {
    fn cmp(&self, o: &BigInt) -> Ordering {
        match (self.neg, o.neg) {
            (false, true) => Ordering::Greater,
            (true, false) => Ordering::Less,
            (false, false) => cmp_mag(&self.mag, &o.mag),
            (true, true) => cmp_mag(&o.mag, &self.mag),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(s: &str) -> BigInt {
        BigInt::parse_js(s).unwrap()
    }

    #[test]
    fn parse_and_format() {
        for s in [
            "0",
            "1",
            "-1",
            "4294967295",
            "4294967296",
            "-18446744073709551616",
            "123456789012345678901234567890123456789",
        ] {
            assert_eq!(b(s).to_string_radix(10), s);
        }
        assert_eq!(b("0xff").to_string_radix(10), "255");
        assert_eq!(b("0b101").to_string_radix(10), "5");
        assert_eq!(b("0o777").to_string_radix(8), "777");
        assert_eq!(b("  12  ").to_string_radix(10), "12");
        assert_eq!(b("").to_string_radix(10), "0");
        assert_eq!(b("-0").to_string_radix(10), "0");
        assert!(BigInt::parse_js("1.5").is_none());
        assert!(BigInt::parse_js("-0x1").is_none());
        assert!(BigInt::parse_js("1n").is_none());
        assert!(BigInt::parse_js("0x").is_none());
        assert_eq!(b("-255").to_string_radix(16), "-ff");
        assert_eq!(
            b("340282366920938463463374607431768211455").to_string_radix(36),
            "f5lxx1zz5pnorynqglhzmsp33"
        );
    }

    #[test]
    fn arithmetic() {
        let x = b("123456789012345678901234567890");
        let y = b("-987654321098765432109876543210");
        assert_eq!(
            x.add(&y).unwrap().to_string_radix(10),
            "-864197532086419753208641975320"
        );
        assert_eq!(
            x.mul(&y).unwrap().to_string_radix(10),
            "-121932631137021795226185032733622923332237463801111263526900"
        );
        let (q, r) = y.div_rem(&x).unwrap();
        assert_eq!(q.to_string_radix(10), "-8");
        assert_eq!(r.to_string_radix(10), "-9000000000900000000090");
        let (q, r) = b("-7").div_rem(&b("2")).unwrap();
        assert_eq!((q, r), (b("-3"), b("-1")));
        let big = b("2").pow(&b("200")).unwrap();
        let (q, r) = big
            .div_rem(&b("340282366920938463463374607431768211457"))
            .unwrap();
        assert_eq!(
            q.mul(&b("340282366920938463463374607431768211457"))
                .unwrap()
                .add(&r)
                .unwrap(),
            big
        );
        assert_eq!(b("3").pow(&b("40")).unwrap(), b("12157665459056928801"));
        assert_eq!(b("-2").pow(&b("3")).unwrap(), b("-8"));
        assert!(b("3").pow(&b("100000000")).is_none());
    }

    #[test]
    fn bits() {
        assert_eq!(b("-5").and(&b("3")), b("3"));
        assert_eq!(b("-5").or(&b("3")), b("-5"));
        assert_eq!(b("-5").xor(&b("3")), b("-8"));
        assert_eq!(b("5").not(), b("-6"));
        assert_eq!(b("-1").not(), b("0"));
        assert_eq!(b("-5").shr(1), b("-3"));
        assert_eq!(b("-4").shr(1), b("-2"));
        assert_eq!(b("-1").shr(100), b("-1"));
        assert_eq!(b("1").shl(64).unwrap(), b("18446744073709551616"));
        assert_eq!(b("-1").as_uint_n(64).unwrap(), b("18446744073709551615"));
        assert_eq!(b("18446744073709551615").as_int_n(64).unwrap(), b("-1"));
        assert_eq!(
            b("9223372036854775808").as_int_n(64).unwrap(),
            b("-9223372036854775808")
        );
        assert_eq!(
            b("-9223372036854775808").as_int_n(64).unwrap(),
            b("-9223372036854775808")
        );
        assert_eq!(b("255").as_int_n(8).unwrap(), b("-1"));
        assert_eq!(b("-129").as_int_n(8).unwrap(), b("127"));
        assert_eq!(b("-1").to_u64_wrapping(), u64::MAX);
    }

    #[test]
    fn numbers() {
        assert_eq!(BigInt::from_f64(1e21).unwrap(), b("1000000000000000000000"));
        assert_eq!(BigInt::from_f64(-0.0).unwrap(), b("0"));
        assert!(BigInt::from_f64(0.5).is_none());
        assert_eq!(b("9007199254740993").to_f64(), 9007199254740992.0);
        assert_eq!(b("9007199254740995").to_f64(), 9007199254740996.0);
        assert_eq!(b("-18446744073709551617").to_f64(), -18446744073709551616.0);
        assert_eq!(b("1").shl(1024).unwrap().to_f64(), f64::INFINITY);
        assert_eq!(b("1").shl(1023).unwrap().to_f64(), 2f64.powi(1023));
        assert_eq!(b("5").cmp_f64(5.5), Some(Ordering::Less));
        assert_eq!(b("-5").cmp_f64(-5.5), Some(Ordering::Greater));
        assert_eq!(b("5").cmp_f64(f64::NAN), None);
    }

    #[test]
    fn big_round_trips() {
        // the divide-and-conquer formatter against the digit parser, with
        // runs of zeros inside the lower halves
        for (base, e) in [("3", 5000), ("10", 3000), ("-7", 2001), ("2", 4099)] {
            let x = b(base).pow(&BigInt::from_u64(e)).unwrap();
            let y = x.add(&b("1")).unwrap();
            for v in [x, y] {
                for radix in [2, 10, 16, 36] {
                    let s = v.to_string_radix(radix);
                    let back = BigInt::parse_digits(s.trim_start_matches('-').as_bytes(), radix);
                    let back = back.unwrap();
                    assert_eq!(if v.is_negative() { back.neg() } else { back }, v);
                }
            }
        }
        assert_eq!(
            b("10").pow(&b("100")).unwrap().to_string_radix(10).len(),
            101
        );
        let huge = "9".repeat(400_000);
        assert_eq!(BigInt::parse_js_checked(&huge), Err(ParseError::TooBig));
        assert_eq!(
            BigInt::parse_js_checked(&format!("{huge}x")),
            Err(ParseError::Invalid)
        );
        let ok = format!("{}1", "0".repeat(2_000_000));
        assert_eq!(BigInt::parse_js(&ok), Some(b("1")));
    }

    #[test]
    fn division_identity() {
        // q * d + r == n and |r| < |d| over pseudo-random operands
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..2000 {
            let mut gen = |limbs: u64| {
                let n = (next() % limbs) as usize + 1;
                let mut mag: Vec<u32> = (0..n).map(|_| next() as u32).collect();
                if next() % 4 == 0 {
                    mag[n - 1] = u32::MAX;
                }
                BigInt::make(next() & 1 == 1, mag)
            };
            let n = gen(12);
            let d = gen(6);
            if d.is_zero() {
                continue;
            }
            let (q, r) = n.div_rem(&d).unwrap();
            assert_eq!(q.mul(&d).unwrap().add(&r).unwrap(), n);
            assert_eq!(r.abs_cmp(&d), Ordering::Less);
            assert!(r.is_zero() || r.is_negative() == n.is_negative());
            let s = n.to_string_radix(7);
            let back = BigInt::parse_digits(s.trim_start_matches('-').as_bytes(), 7).unwrap();
            assert_eq!(if n.is_negative() { back.neg() } else { back }, n);
        }
    }
}
