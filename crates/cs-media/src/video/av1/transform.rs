//! The inverse transforms of AV1 (section 7.13 of the specification),
//! eight rows or columns at a time.

use super::size::*;

/// One place of eight lines.
#[derive(Clone, Copy, Default)]
struct V([i32; 8]);

impl V {
    #[inline(always)]
    fn map(self, f: impl Fn(i32) -> i32) -> V {
        let mut v = self;
        for v in &mut v.0 {
            *v = f(*v);
        }
        v
    }

    #[inline(always)]
    fn zip(self, o: V, f: impl Fn(i32, i32) -> i32) -> V {
        let mut v = self;
        for (v, o) in v.0.iter_mut().zip(o.0) {
            *v = f(*v, o);
        }
        v
    }

    /// Times `k`, of 4096.
    #[inline(always)]
    fn scale(self, k: i32) -> V {
        self.map(|v| v.wrapping_mul(k).wrapping_add(2048) >> 12)
    }
}

const COS: [i32; 65] = [
    4096, 4095, 4091, 4085, 4076, 4065, 4052, 4036, 4017, 3996, 3973, 3948, 3920, 3889, 3857, 3822,
    3784, 3745, 3703, 3659, 3612, 3564, 3513, 3461, 3406, 3349, 3290, 3229, 3166, 3102, 3035, 2967,
    2896, 2824, 2751, 2675, 2598, 2520, 2440, 2359, 2276, 2191, 2106, 2019, 1931, 1842, 1751, 1660,
    1567, 1474, 1380, 1285, 1189, 1092, 995, 897, 799, 700, 601, 501, 401, 301, 201, 101, 0,
];

#[inline(always)]
const fn cos(angle: i32) -> i32 {
    let a = (angle & 255) as usize;
    match a {
        0..=64 => COS[a],
        65..=128 => -COS[128 - a],
        129..=192 => -COS[a - 128],
        _ => COS[256 - a],
    }
}

#[inline(always)]
const fn brev(bits: u32, x: usize) -> usize {
    x.reverse_bits() >> (usize::BITS - bits)
}

/// Lines while they are transformed, and the limits of their values.
struct Lines<'a> {
    t: &'a mut [V; 64],
    low: i32,
    high: i32,
}

impl Lines<'_> {
    /// Turn two values; `swap` them after.
    #[inline(always)]
    fn b(&mut self, a: usize, b: usize, angle: i32, swap: bool) {
        let (c, s) = (cos(angle), cos(angle - 64));
        let (x, y) = (self.t[a & 63], self.t[b & 63]);
        let turn = |x: V, y: V, c: i32, s: i32| {
            x.zip(y, |x, y| {
                let v = x.wrapping_mul(c).wrapping_add(y.wrapping_mul(s));
                v.wrapping_add(2048) >> 12
            })
        };
        let p = turn(x, y, c, -s);
        let q = turn(x, y, s, c);
        (self.t[a & 63], self.t[b & 63]) = if swap { (q, p) } else { (p, q) };
    }

    /// The sum of two and their difference.
    #[inline(always)]
    fn h(&mut self, a: usize, b: usize, swap: bool) {
        let (a, b) = if swap { (b, a) } else { (a, b) };
        let (x, y) = (self.t[a & 63], self.t[b & 63]);
        let (low, high) = (self.low, self.high);
        self.t[a & 63] = x.zip(y, |x, y| x.wrapping_add(y).max(low).min(high));
        self.t[b & 63] = x.zip(y, |x, y| x.wrapping_sub(y).max(low).min(high));
    }

    fn permute(&mut self, n: usize, from: impl Fn(usize) -> usize) {
        let old = *self.t;
        for (i, t) in self.t[..n].iter_mut().enumerate() {
            *t = old[from(i) & 63];
        }
    }

    /// The steps are those of section 7.13.2.3, for `4 << N`.
    fn dct<const N: u32>(&mut self) {
        let (n8, n16, n32, n64) = (N >= 1, N >= 2, N >= 3, N >= 4);
        self.permute(4 << N, |i| brev(N + 2, i));
        if n64 {
            for i in 0..16 {
                self.b(32 + i, 63 - i, 63 - 4 * brev(4, i) as i32, false);
            }
        }
        if n32 {
            for i in 0..8 {
                self.b(16 + i, 31 - i, 6 + ((brev(3, 7 - i) as i32) << 3), false);
            }
        }
        if n64 {
            for i in 0..16 {
                self.h(32 + i * 2, 33 + i * 2, i & 1 == 1);
            }
        }
        if n16 {
            for i in 0..4 {
                self.b(8 + i, 15 - i, 12 + ((brev(2, 3 - i) as i32) << 4), false);
            }
        }
        if n32 {
            for i in 0..8 {
                self.h(16 + 2 * i, 17 + 2 * i, i & 1 == 1);
            }
        }
        if n64 {
            for i in 0..4 {
                for j in 0..2 {
                    let angle = 60 - 16 * brev(2, i) as i32 + 64 * j as i32;
                    self.b(62 - i * 4 - j, 33 + i * 4 + j, angle, true);
                }
            }
        }
        if n8 {
            self.b(4, 7, 56, false);
            self.b(5, 6, 24, false);
        }
        if n16 {
            for i in 0..4 {
                self.h(8 + 2 * i, 9 + 2 * i, i & 1 == 1);
            }
        }
        if n32 {
            for i in 0..2 {
                for j in 0..2 {
                    let angle = 24 + ((j as i32) << 6) + ((1 - i as i32) << 5);
                    self.b(30 - 4 * i - j, 17 + 4 * i + j, angle, true);
                }
            }
        }
        if n64 {
            for i in 0..8 {
                for j in 0..2 {
                    self.h(32 + i * 4 + j, 35 + i * 4 - j, i & 1 == 1);
                }
            }
        }
        self.b(0, 1, 32, true);
        self.b(2, 3, 48, false);
        if n8 {
            self.h(4, 5, false);
            self.h(6, 7, true);
        }
        if n16 {
            self.b(14, 9, 48, true);
            self.b(13, 10, 112, true);
        }
        if n32 {
            for i in 0..4 {
                for j in 0..2 {
                    self.h(16 + 4 * i + j, 19 + 4 * i - j, i & 1 == 1);
                }
            }
        }
        if n64 {
            for i in 0..2 {
                for j in 0..4 {
                    let angle = 56 - i as i32 * 32 + (j as i32 >> 1) * 64;
                    self.b(61 - i * 8 - j, 34 + i * 8 + j, angle, true);
                }
            }
        }
        self.h(0, 3, false);
        self.h(1, 2, false);
        if n8 {
            self.b(6, 5, 32, true);
        }
        if n16 {
            for i in 0..2 {
                for j in 0..2 {
                    self.h(8 + 4 * i + j, 11 + 4 * i - j, i == 1);
                }
            }
        }
        if n32 {
            for i in 0..4 {
                self.b(29 - i, 18 + i, 48 + (i as i32 >> 1) * 64, true);
            }
        }
        if n64 {
            for i in 0..4 {
                for j in 0..4 {
                    self.h(32 + 8 * i + j, 39 + 8 * i - j, i & 1 == 1);
                }
            }
        }
        if n8 {
            for i in 0..4 {
                self.h(i, 7 - i, false);
            }
        }
        if n16 {
            self.b(13, 10, 32, true);
            self.b(12, 11, 32, true);
        }
        if n32 {
            for i in 0..2 {
                for j in 0..4 {
                    self.h(16 + i * 8 + j, 23 + i * 8 - j, i == 1);
                }
            }
        }
        if n64 {
            for i in 0..8 {
                self.b(59 - i, 36 + i, if i < 4 { 48 } else { 112 }, true);
            }
        }
        if n16 {
            for i in 0..8 {
                self.h(i, 15 - i, false);
            }
        }
        if n32 {
            for i in 0..4 {
                self.b(27 - i, 20 + i, 32, true);
            }
        }
        if n64 {
            for i in 0..8 {
                self.h(32 + i, 47 - i, false);
                self.h(48 + i, 63 - i, true);
            }
        }
        if n32 {
            for i in 0..16 {
                self.h(i, 31 - i, false);
            }
        }
        if n64 {
            for i in 0..8 {
                self.b(55 - i, 40 + i, 32, true);
            }
            for i in 0..32 {
                self.h(i, 63 - i, false);
            }
        }
    }

    fn adst4(&mut self) {
        let [a, b, c, d] = [0, 1, 2, 3].map(|i| self.t[i].0);
        for i in 0..8 {
            let sum = |k: [i32; 4]| {
                let v = [a[i], b[i], c[i], d[i]].map(|v| v.max(-(1 << 17)).min(1 << 17));
                (v[0] * k[0] + v[1] * k[1] + v[2] * k[2] + v[3] * k[3] + 2048) >> 12
            };
            self.t[0].0[i] = sum([1321, 3344, 3803, 2482]);
            self.t[1].0[i] = sum([2482, 3344, -1321, -3803]);
            self.t[2].0[i] = sum([3344, 0, -3344, 3344]);
            self.t[3].0[i] = sum([3803, -3344, 2482, -1321]);
        }
    }

    /// The order the results of an ADST come in, with alternating signs.
    fn adst_out(&mut self, bits: u32) {
        self.permute(1 << bits, |i| {
            let bit = |n: usize| i >> n & 1;
            let (a, b) = (bit(3), bit(2) ^ bit(3));
            let (c, d) = (bit(1) ^ bit(2), bit(0) ^ bit(1));
            (d << 3 | c << 2 | b << 1 | a) >> (4 - bits)
        });
        for t in self.t[..1 << bits].iter_mut().skip(1).step_by(2) {
            *t = t.map(|v| -v);
        }
    }

    fn adst8(&mut self) {
        self.permute(8, |i| if i & 1 == 1 { i - 1 } else { 7 - i });
        for i in 0..4 {
            self.b(2 * i, 2 * i + 1, 60 - 16 * i as i32, true);
        }
        for i in 0..4 {
            self.h(i, 4 + i, false);
        }
        self.b(4, 5, 48, true);
        self.b(7, 6, 16, true);
        for i in 0..2 {
            for j in 0..2 {
                self.h(4 * j + i, 2 + 4 * j + i, false);
            }
        }
        self.b(2, 3, 32, true);
        self.b(6, 7, 32, true);
        self.adst_out(3);
    }

    fn adst16(&mut self) {
        self.permute(16, |i| if i & 1 == 1 { i - 1 } else { 15 - i });
        for i in 0..8 {
            self.b(2 * i, 2 * i + 1, 62 - 8 * i as i32, true);
        }
        for i in 0..8 {
            self.h(i, 8 + i, false);
        }
        for i in 0..2 {
            let turn = 32 * i as i32;
            self.b(8 + 2 * i, 9 + 2 * i, 56 - turn, true);
            self.b(13 + 2 * i, 12 + 2 * i, 8 + turn, true);
        }
        for i in 0..4 {
            for j in 0..2 {
                self.h(8 * j + i, 4 + 8 * j + i, false);
            }
        }
        for i in 0..2 {
            for j in 0..2 {
                let angle = 48 - 32 * i as i32;
                self.b(4 + 8 * j + 3 * i, 5 + 8 * j + i, angle, true);
            }
        }
        for i in 0..2 {
            for j in 0..4 {
                self.h(4 * j + i, 2 + 4 * j + i, false);
            }
        }
        for i in 0..4 {
            self.b(2 + 4 * i, 3 + 4 * i, 32, true);
        }
        self.adst_out(4);
    }

    /// A transform of `4 << n` places.
    fn run(&mut self, kind: Kind, n: u32) {
        let all = 4 << n;
        match (kind, n) {
            (Kind::Dct, 0) => self.dct::<0>(),
            (Kind::Dct, 1) => self.dct::<1>(),
            (Kind::Dct, 2) => self.dct::<2>(),
            (Kind::Dct, 3) => self.dct::<3>(),
            (Kind::Dct, _) => self.dct::<4>(),
            (Kind::Adst, 0) => self.adst4(),
            (Kind::Adst, 1) => self.adst8(),
            (Kind::Adst, _) => self.adst16(),
            (Kind::Same, n) => {
                for t in &mut self.t[..all] {
                    *t = match n {
                        0 => t.scale(5793),
                        1 => t.map(|v| v * 2),
                        2 => t.scale(11586),
                        _ => t.map(|v| v * 4),
                    };
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Dct,
    Adst,
    Same,
}

pub const DCT_DCT: u8 = 0;
pub const IDTX: u8 = 9;

/// For columns and for rows: the transform, and whether to turn it around.
fn kinds(tx_type: u8) -> [(Kind, bool); 2] {
    use Kind::*;
    let (d, a, f, s) = ((Dct, false), (Adst, false), (Adst, true), (Same, false));
    match tx_type {
        1 => [a, d],
        2 => [d, a],
        3 => [a, a],
        4 => [f, d],
        5 => [d, f],
        6 => [f, f],
        7 => [a, f],
        8 => [f, a],
        9 => [s, s],
        10 => [d, s],
        11 => [s, d],
        12 => [a, s],
        13 => [s, a],
        14 => [f, s],
        15 => [s, f],
        _ => [d, d],
    }
}

/// Add the transformed coefficients to a picture. They are in rows as wide as
/// the transform, but at most 32, and are cleared. `rows` have some.
pub struct Residual<'a> {
    pub coefs: &'a mut [i32],
    pub tx: u8,
    pub tx_type: u8,
    pub lossless: bool,
    pub rows: usize,
    pub only_dc: bool,
    pub depth: u32,
}

impl Residual<'_> {
    pub fn add(self, out: &mut [u16], stride: usize, buf: &mut [i32]) {
        let (wl, hl) = (tx_wide(self.tx), tx_high(self.tx));
        let (w, h) = (4usize << wl, 4usize << hl);
        let tw = w.min(32);
        let top = (1i32 << self.depth) - 1;
        if self.lossless {
            wht(self.coefs, buf);
            for (out, r) in out.chunks_mut(stride).zip(buf.chunks_exact(4)).take(4) {
                for (o, &r) in out.iter_mut().zip(r) {
                    *o = (*o as i32 + r).clamp(0, top) as u16;
                }
            }
            self.coefs[..16].fill(0);
            return;
        }
        let row_shift = match wl + hl {
            0 | 1 => 0,
            2 | 3 | 5 | 7 => 1,
            _ => 2,
        };
        let slanted = wl.abs_diff(hl) == 1;
        let limits = |bits: u32| (-(1i32 << (bits - 1)), (1i32 << (bits - 1)) - 1);
        let (low, high) = limits(self.depth + 8);
        let (col_low, col_high) = limits((self.depth + 6).max(16));
        let half = 1 << row_shift >> 1;
        if self.only_dc && self.tx_type == DCT_DCT {
            let turn = |v: i32| (v * 2896 + 2048) >> 12;
            let mut v = std::mem::take(&mut self.coefs[0]);
            if slanted {
                v = turn(v);
            }
            v = ((turn(v).clamp(low, high) + half) >> row_shift).clamp(col_low, col_high);
            v = (turn(v).clamp(col_low, col_high) + 8) >> 4;
            for out in out.chunks_mut(stride).take(h) {
                for o in &mut out[..w] {
                    *o = (*o as i32 + v).clamp(0, top) as u16;
                }
            }
            return;
        }
        let [(col_kind, up), (row_kind, left)] = kinds(self.tx_type);
        let mut t = [V::default(); 64];
        let rows = self.rows.min(h.min(32));
        for i in (0..rows).step_by(8) {
            let n = (rows - i).min(8);
            let from = &mut self.coefs[i * tw..][..n * tw];
            for (j, t) in t[..tw].iter_mut().enumerate() {
                *t = V::default();
                for (k, row) in from.chunks_exact(tw).enumerate() {
                    t.0[k] = row[j];
                }
                if slanted {
                    *t = t.scale(2896);
                }
            }
            from.fill(0);
            t[tw..w].fill(V::default());
            Lines {
                t: &mut t,
                low,
                high,
            }
            .run(row_kind, wl);
            for (j, t) in t[..w].iter_mut().enumerate() {
                let j = if left { w - 1 - j } else { j };
                *t = t.map(|v| ((v + half) >> row_shift).max(col_low).min(col_high));
                for (k, row) in buf[i * w..][..n * w].chunks_exact_mut(w).enumerate() {
                    row[j] = t.0[k];
                }
            }
        }
        for j in (0..w).step_by(8) {
            let n = (w - j).min(8);
            for (t, row) in t.iter_mut().zip(buf.chunks_exact(w)).take(rows) {
                t.0[..n].copy_from_slice(&row[j..][..n]);
            }
            t[rows..h].fill(V::default());
            Lines {
                t: &mut t,
                low: col_low,
                high: col_high,
            }
            .run(col_kind, hl);
            for (i, out) in out.chunks_mut(stride).take(h).enumerate() {
                let t = &t[if up { h - 1 - i } else { i }];
                for (o, &v) in out[j..][..n].iter_mut().zip(&t.0) {
                    *o = (*o as i32 + ((v + 8) >> 4)).max(0).min(top) as u16;
                }
            }
        }
    }
}

fn wht(coefs: &[i32], out: &mut [i32]) {
    let line = |t: [i32; 4], shift: u32| {
        let [mut a, mut c, mut d, b] = t.map(|v| v >> shift);
        a += c;
        d -= b;
        let e = (a - d) >> 1;
        let b = e - b;
        c = e - c;
        [a - b, b, c, d + c]
    };
    for (out, r) in out.chunks_exact_mut(4).zip(coefs.chunks_exact(4)).take(4) {
        out.copy_from_slice(&line([r[0], r[1], r[2], r[3]], 2));
    }
    for i in 0..4 {
        let t = line([0, 4, 8, 12].map(|r| out[r + i]), 0);
        for (r, v) in t.into_iter().enumerate() {
            out[r * 4 + i] = v;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shifts_between_rows_and_columns() {
        // Transform_Row_Shift in the specification
        let shifts = [0, 1, 2, 2, 2, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2];
        for (tx, shift) in shifts.into_iter().enumerate() {
            let (w, h) = (4 << tx_wide(tx as u8), 4 << tx_high(tx as u8));
            // the first coefficient alone, both ways
            let add = |only_dc| {
                let mut coefs = vec![0; 1024];
                coefs[0] = 7000;
                let mut out = vec![512; w * h];
                Residual {
                    coefs: &mut coefs,
                    tx: tx as u8,
                    tx_type: DCT_DCT,
                    lossless: false,
                    rows: 1,
                    only_dc,
                    depth: 10,
                }
                .add(&mut out, w, &mut vec![0; 4096]);
                assert!(coefs.iter().all(|&c| c == 0));
                out
            };
            let out = add(false);
            assert_eq!(out, add(true));
            let turns = if w == 2 * h || h == 2 * w { 1.5 } else { 1.0 };
            let v = 7000.0 * 0.5f64.powf(turns) / 16.0 / (1 << shift) as f64;
            assert_eq!(out[0], 512 + v.round() as u16, "{w}x{h}");
        }
    }

    #[test]
    fn a_cosine_gives_a_cosine() {
        for n in 0..5 {
            let size = 4 << n;
            for k in 0..size.min(32) {
                let mut t = [V::default(); 64];
                t[k] = V([4000; 8]);
                let mut lines = Lines {
                    t: &mut t,
                    low: -32768,
                    high: 32767,
                };
                lines.run(Kind::Dct, n);
                for (i, t) in t[..size].iter().enumerate() {
                    let angle = (2 * i + 1) as f64 * k as f64 / (2 * size) as f64;
                    let mut v = 4000.0 * (angle * std::f64::consts::PI).cos();
                    if k == 0 {
                        v *= 0.5f64.sqrt();
                    }
                    assert!((t.0[3] as f64 - v).abs() < 5.0, "{size} {k} {i}");
                }
            }
        }
    }
}
