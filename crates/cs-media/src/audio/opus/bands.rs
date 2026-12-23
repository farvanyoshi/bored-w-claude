//! What a CELT encoder and decoder share: how the bits of a frame are
//! divided between the bands, and how each band's shape is coded.

use super::range::Coder;
use super::tables::*;

pub(super) const BANDS: usize = 21;
/// Eighths of a bit in a bit.
const BITRES: i32 = 3;
const MAX_FINE_BITS: i32 = 8;
/// Coefficients in the widest band of a 20 ms frame.
const MAX_BAND: usize = 176;

pub(super) const SPREAD_AGGRESSIVE: i32 = 3;

fn width(band: usize) -> i32 {
    (EBANDS[band + 1] - EBANDS[band]) as i32
}

/// The most bits each band can use.
pub(super) fn caps(lm: usize, channels: i32) -> [i32; BANDS] {
    std::array::from_fn(|i| {
        let n = width(i) << lm;
        (CACHE_CAPS[BANDS * (2 * lm + channels as usize - 1) + i] as i32 + 64) * channels * n >> 2
    })
}

/// How the bits of a frame are shared out.
pub(super) struct Allocation {
    pub coded_bands: usize,
    pub intensity: usize,
    pub dual_stereo: bool,
    pub balance: i32,
    /// Eighths of bits for the shape of each band.
    pub pulses: [i32; BANDS],
    /// Bits per channel for its fine energy.
    pub fine: [i32; BANDS],
    pub fine_priority: [bool; BANDS],
}

/// The bands, bits and side information that decide an [`Allocation`].
pub(super) struct Budget<'a> {
    pub start: usize,
    pub end: usize,
    pub boosts: &'a [i32; BANDS],
    pub caps: &'a [i32; BANDS],
    pub trim: i32,
    /// Eighths of bits.
    pub total: i32,
    pub channels: i32,
    pub lm: usize,
    /// What an encoder wants; a decoder reads these.
    pub intensity: usize,
    pub dual_stereo: bool,
}

pub(super) fn allocate<R: Coder>(b: &Budget, ec: &mut R) -> Allocation {
    let (start, end, c, lm) = (b.start, b.end, b.channels, b.lm as i32);
    let one = 1 << BITRES;
    let mut total = b.total.max(0);
    let mut skip_start = start;
    let skip_rsv = if total >= one { one } else { 0 };
    total -= skip_rsv;
    let (mut intensity_rsv, mut dual_rsv) = (0, 0);
    if c == 2 {
        intensity_rsv = LOG2_FRAC[end - start] as i32;
        if intensity_rsv > total {
            intensity_rsv = 0;
        } else {
            total -= intensity_rsv;
            dual_rsv = if total >= one { one } else { 0 };
            total -= dual_rsv;
        }
    }
    let mut thresh = [0; BANDS];
    let mut trim = [0; BANDS];
    for j in start..end {
        let w = width(j);
        thresh[j] = (c << BITRES).max((3 * w << lm << BITRES) >> 4);
        trim[j] = c * w * (b.trim - 5 - lm) * (end - j - 1) as i32 * (1 << (lm + BITRES)) >> 6;
        if w << lm == 1 {
            trim[j] -= c << BITRES;
        }
    }
    let from_table = |row: usize, j: usize| {
        let bits = c * width(j) * (BAND_ALLOCATION[row * BANDS + j] as i32) << lm >> 2;
        if bits > 0 {
            (bits + trim[j]).max(0)
        } else {
            0
        }
    };
    // The total if every band got `bits(band)`.
    let sum = |bits: &dyn Fn(usize) -> i32| {
        let (mut done, mut sum) = (false, 0);
        for j in (start..end).rev() {
            let t = bits(j);
            if t >= thresh[j] || done {
                done = true;
                sum += t.min(b.caps[j]);
            } else if t >= c << BITRES {
                sum += c << BITRES;
            }
        }
        sum
    };
    let rows = BAND_ALLOCATION.len() / BANDS;
    let (mut lo, mut hi) = (1, rows as i32 - 1);
    while lo <= hi {
        let mid = (lo + hi) >> 1;
        if sum(&|j| from_table(mid as usize, j) + b.boosts[j]) > total {
            hi = mid - 1;
        } else {
            lo = mid + 1;
        }
    }
    let hi = lo as usize;
    let lo = hi - 1;
    let mut bits1 = [0; BANDS];
    let mut bits2 = [0; BANDS];
    for j in start..end {
        bits1[j] = from_table(lo, j);
        let mut top = if hi >= rows {
            let t = b.caps[j];
            if t > 0 {
                (t + trim[j]).max(0)
            } else {
                0
            }
        } else {
            from_table(hi, j)
        };
        if lo > 0 {
            bits1[j] += b.boosts[j];
        }
        top += b.boosts[j];
        if b.boosts[j] > 0 {
            skip_start = j;
        }
        bits2[j] = (top - bits1[j]).max(0);
    }

    // Interpolate between the two rows.
    let floor = c << BITRES;
    let stereo = (c > 1) as i32;
    let (mut lo, mut hi) = (0, 1 << 6);
    for _ in 0..6 {
        let mid = (lo + hi) >> 1;
        if sum(&|j| bits1[j] + (mid * bits2[j] >> 6)) > total {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let mut bits = [0; BANDS];
    let mut psum = 0;
    let mut done = false;
    for j in (start..end).rev() {
        let mut t = bits1[j] + (lo * bits2[j] >> 6);
        if t < thresh[j] && !done {
            t = if t >= floor { floor } else { 0 };
        } else {
            done = true;
        }
        bits[j] = t.min(b.caps[j]);
        psum += bits[j];
    }
    let span = |from: usize, to: usize| (EBANDS[to] - EBANDS[from]) as i32;
    let mut coded = end;
    loop {
        let j = coded - 1;
        if j <= skip_start {
            total += skip_rsv;
            break;
        }
        let left = total - psum;
        let per = left.max(0) / span(start, coded);
        let left = left - span(start, coded) * per;
        let rem = (left - span(start, j)).max(0);
        let mut band_bits = bits[j] + per * width(j) + rem;
        if band_bits >= thresh[j].max(floor + one) {
            // An encoder keeps a band that is worth its bits.
            let keep = coded <= start + 2
                || band_bits > ((if coded > 17 { 9 } else { 0 }) * width(j) << lm << BITRES) >> 4;
            if ec.bit_logp(keep, 1) {
                break;
            }
            psum += one;
            band_bits -= one;
        }
        psum -= bits[j] + intensity_rsv;
        if intensity_rsv > 0 {
            intensity_rsv = LOG2_FRAC[j - start] as i32;
        }
        psum += intensity_rsv;
        if band_bits >= floor {
            psum += floor;
            bits[j] = floor;
        } else {
            bits[j] = 0;
        }
        coded -= 1;
    }
    let mut intensity = 0;
    if intensity_rsv > 0 {
        let want = b.intensity.clamp(start, coded) - start;
        intensity = start + ec.uint(want as u32, (coded + 1 - start) as u32) as usize;
    }
    if intensity <= start {
        total += dual_rsv;
        dual_rsv = 0;
    }
    let dual_stereo = dual_rsv > 0 && ec.bit_logp(b.dual_stereo, 1);

    let mut left = total - psum;
    let per = left.max(0) / span(start, coded);
    left -= span(start, coded) * per;
    for (j, bits) in bits.iter_mut().enumerate().take(coded).skip(start) {
        let extra = left.min(width(j));
        *bits += per * width(j) + extra;
        left -= extra;
    }
    let mut balance = 0;
    let mut fine = [0; BANDS];
    let mut fine_priority = [false; BANDS];
    for j in start..coded {
        let n = width(j) << lm;
        let bit = bits[j] + balance;
        let mut excess;
        if n > 1 {
            excess = (bit - b.caps[j]).max(0);
            bits[j] = bit - excess;
            let den = c * n + (c == 2 && n > 2 && !dual_stereo && j < intensity) as i32;
            let nc_log_n = den * (LOG_N[j] as i32 + (lm << BITRES));
            let mut offset = (nc_log_n >> 1) - den * 21;
            if n == 2 {
                offset += den << BITRES >> 2;
            }
            if bits[j] + offset < den * 2 << BITRES {
                offset += nc_log_n >> 2;
            } else if bits[j] + offset < den * 3 << BITRES {
                offset += nc_log_n >> 3;
            }
            let mut e = (bits[j] + offset + (den << (BITRES - 1))).max(0) / den >> BITRES;
            if c * e > bits[j] >> BITRES {
                e = bits[j] >> stereo >> BITRES;
            }
            e = e.min(MAX_FINE_BITS);
            fine[j] = e;
            fine_priority[j] = e * (den << BITRES) >= bits[j] + offset;
            bits[j] -= c * e << BITRES;
        } else {
            excess = (bit - (c << BITRES)).max(0);
            bits[j] = bit - excess;
            fine_priority[j] = true;
        }
        if excess > 0 {
            let extra = (excess >> (stereo + BITRES)).min(MAX_FINE_BITS - fine[j]);
            fine[j] += extra;
            let used = extra * c << BITRES;
            fine_priority[j] = used >= excess - balance;
            excess -= used;
        }
        balance = excess;
    }
    for j in coded..end {
        fine[j] = bits[j] >> stereo >> BITRES;
        bits[j] = 0;
        fine_priority[j] = fine[j] < 1;
    }
    Allocation {
        coded_bands: coded,
        intensity,
        dual_stereo,
        balance,
        pulses: bits,
        fine,
        fine_priority,
    }
}

// ----- Pulses ----------------------------------------------------------------

/// Where row `n` of `U(n, k)` starts in [`PVQ_U`] (offset by `n`).
const PVQ_ROW: [usize; 15] = [
    0, 176, 351, 525, 698, 870, 1041, 1131, 1178, 1207, 1226, 1240, 1248, 1254, 1257,
];

fn pvq_u(n: usize, k: usize) -> u32 {
    PVQ_U[PVQ_ROW[n.min(k)] + n.max(k)]
}

fn pvq_v(n: usize, k: usize) -> u32 {
    pvq_u(n, k).wrapping_add(pvq_u(n, k + 1))
}

/// The vector of `y.len()` integers with `k` pulses that has index `i`.
/// Returns its squared length.
fn pulses_from_index(mut k: usize, mut i: u32, y: &mut [i32]) -> i32 {
    let mut yy = 0;
    let len = y.len();
    for (at, y) in y[..len - 2].iter_mut().enumerate() {
        let n = len - at;
        let p = pvq_u(n, k + 1);
        let negative = i >= p;
        if negative {
            i -= p;
        }
        let k0 = k;
        while pvq_u(n, k) > i {
            k -= 1;
        }
        i -= pvq_u(n, k);
        let v = (k0 - k) as i32;
        *y = if negative { -v } else { v };
        yy += v * v;
    }
    let p = 2 * k as u32 + 1;
    let negative = i >= p;
    if negative {
        i -= p;
    }
    let k0 = k;
    k = (i as usize + 1) >> 1;
    if k > 0 {
        i -= 2 * k as u32 - 1;
    }
    let v = (k0 - k) as i32;
    y[len - 2] = if negative { -v } else { v };
    y[len - 1] = if i > 0 { -(k as i32) } else { k as i32 };
    yy + v * v + (k * k) as i32
}

/// The index of `y` among the vectors with as many pulses.
fn index_of_pulses(y: &[i32]) -> u32 {
    let n = y.len();
    let mut i = (y[n - 1] < 0) as u32;
    let mut k = y[n - 1].unsigned_abs() as usize;
    for j in (0..n - 1).rev() {
        i = i.wrapping_add(pvq_u(n - j, k));
        k += y[j].unsigned_abs() as usize;
        if y[j] < 0 {
            i = i.wrapping_add(pvq_u(n - j, k + 1));
        }
    }
    i
}

fn rotate(x: &mut [f32], stride: usize, c: f32, s: f32) {
    let n = x.len();
    let mut turn = |i: usize| {
        let (a, b) = (x[i], x[i + stride]);
        x[i + stride] = c * b + s * a;
        x[i] = c * a - s * b;
    };
    (0..n - stride).for_each(&mut turn);
    (0..n.saturating_sub(2 * stride)).rev().for_each(&mut turn);
}

/// Spread the pulses of a sparse band out (`dir < 0`), or undo that.
fn exp_rotation(x: &mut [f32], dir: i32, stride: usize, k: usize, spread: i32) {
    let len = x.len();
    if 2 * k >= len || spread == 0 {
        return;
    }
    let factor = [15, 10, 5][spread as usize - 1];
    let gain = len as f32 / (len + factor * k) as f32;
    let theta = 0.5 * gain * gain * std::f32::consts::FRAC_PI_2;
    let (s, c) = theta.sin_cos();
    let mut stride2 = 0;
    if len >= 8 * stride {
        stride2 = 1;
        while (stride2 * stride2 + stride2) * stride + (stride >> 2) < len {
            stride2 += 1;
        }
    }
    for x in x.chunks_exact_mut(len / stride) {
        if dir < 0 {
            if stride2 > 0 {
                rotate(x, stride2, s, c);
            }
            rotate(x, 1, c, s);
        } else {
            rotate(x, 1, c, -s);
            if stride2 > 0 {
                rotate(x, stride2, s, -c);
            }
        }
    }
}

/// Which of the `b` short blocks got any pulses.
fn collapse_mask(y: &[i32], b: usize) -> u32 {
    if b <= 1 {
        return 1;
    }
    y.chunks_exact(y.len() / b)
        .enumerate()
        .fold(0, |m, (i, y)| m | (y.iter().any(|&v| v != 0) as u32) << i)
}

pub(super) fn renormalise(x: &mut [f32], gain: f32) {
    let e = 1e-15 + x.iter().map(|v| v * v).sum::<f32>();
    let g = gain / e.sqrt();
    x.iter_mut().for_each(|v| *v *= g);
}

/// The nearest vector of `k` pulses to `x`.
fn search_pulses(x: &[f32], mut k: i32, y: &mut [i32]) -> i32 {
    y.fill(0);
    let total: f32 = x.iter().map(|v| v.abs()).sum();
    let (mut xy, mut yy) = (0.0f32, 0.0f32);
    if total > 1e-15 && k as usize > x.len() / 2 {
        let scale = (k as f32 - 0.5).max(0.5) / total;
        for (y, x) in y.iter_mut().zip(x) {
            *y = (x.abs() * scale) as i32;
            k -= *y;
            xy += x.abs() * *y as f32;
            yy += (*y * *y) as f32;
        }
    }
    for _ in 0..k {
        let (mut best, mut num, mut den) = (0, -1.0f32, 1.0f32);
        yy += 1.0;
        for (i, (y, x)) in y.iter().zip(x).enumerate() {
            let r = xy + x.abs();
            let d = yy + 2.0 * *y as f32;
            if r * r * den > num * d {
                (best, num, den) = (i, r * r, d);
            }
        }
        xy += x[best].abs();
        yy += 2.0 * y[best] as f32;
        y[best] += 1;
    }
    for (y, x) in y.iter_mut().zip(x) {
        if *x < 0.0 {
            *y = -*y;
        }
    }
    y.iter().map(|y| y * y).sum()
}

// ----- Bands -----------------------------------------------------------------

fn frac_mul16(a: i32, b: i32) -> i32 {
    (16384 + a as i16 as i32 * b as i16 as i32) >> 15
}

fn bitexact_cos(x: i32) -> i32 {
    let x2 = (4096 + x * x) >> 13;
    1 + (32767 - x2) + frac_mul16(x2, -7651 + frac_mul16(x2, 8277 + frac_mul16(-626, x2)))
}

fn bitexact_log2tan(isin: i32, icos: i32) -> i32 {
    let log = |v: i32| 32 - v.leading_zeros() as i32;
    let (lc, ls) = (log(icos), log(isin));
    let part = |v: i32| frac_mul16(v, frac_mul16(v, -2597) + 7932);
    (ls - lc) * (1 << 11) + part(isin << (15 - ls)) - part(icos << (15 - lc))
}

pub(super) fn lcg_rand(seed: u32) -> u32 {
    seed.wrapping_mul(1664525).wrapping_add(1013904223)
}

fn cache(band: usize, lm: i32) -> &'static [u8] {
    &CACHE_BITS[CACHE_INDEX[(lm + 1) as usize * BANDS + band] as usize..]
}

fn pulses_to_bits(cache: &[u8], q: usize) -> i32 {
    if q == 0 {
        0
    } else {
        cache[q] as i32 + 1
    }
}

fn bits_to_pulses(cache: &[u8], bits: i32) -> usize {
    let bits = bits - 1;
    let (mut lo, mut hi) = (0, cache[0] as usize);
    for _ in 0..6 {
        let mid = (lo + hi + 1) >> 1;
        if cache[mid] as i32 >= bits {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let low = if lo == 0 { -1 } else { cache[lo] as i32 };
    if bits - low <= cache[hi] as i32 - bits {
        lo
    } else {
        hi
    }
}

fn haar(x: &mut [f32], n: usize, stride: usize) {
    let h = std::f32::consts::FRAC_1_SQRT_2;
    for i in 0..stride {
        for j in 0..n / 2 {
            let (p, q) = (stride * 2 * j + i, stride * (2 * j + 1) + i);
            let (a, b) = (h * x[p], h * x[q]);
            x[p] = a + b;
            x[q] = a - b;
        }
    }
}

/// Reorder a band of `stride` interleaved blocks into one block after the
/// other, or back.
fn hadamard(x: &mut [f32], n: usize, stride: usize, natural: bool, interleave: bool) {
    let mut t = [0.0; MAX_BAND];
    for i in 0..stride {
        let at = if natural {
            ORDERY[stride - 2 + i] as usize
        } else {
            i
        };
        for j in 0..n {
            if interleave {
                t[j * stride + i] = x[at * n + j];
            } else {
                t[at * n + j] = x[j * stride + i];
            }
        }
    }
    let len = n * stride;
    x[..len].copy_from_slice(&t[..len]);
}

fn split_steps(n: i32, b: i32, offset: i32, pulse_cap: i32, stereo: bool) -> i32 {
    let n2 = 2 * n - 1 - (stereo && n == 2) as i32;
    let qb = ((b + n2 * offset) / n2)
        .min(b - pulse_cap - (4 << BITRES))
        .min(8 << BITRES);
    if qb < 1 << BITRES >> 1 {
        1
    } else {
        ((EXP2_TABLE8[(qb & 7) as usize] as i32 >> (14 - (qb >> BITRES))) + 1) >> 1 << 1
    }
}

struct Split {
    inv: bool,
    mid: f32,
    side: f32,
    delta: i32,
    itheta: i32,
    used: i32,
}

/// The state of coding the shapes of one frame.
struct Shapes<'a, R> {
    ec: &'a mut R,
    band: usize,
    intensity: usize,
    spread: i32,
    tf_change: i32,
    remaining: i32,
    seed: u32,
    /// Energies of the bands of both channels (encoder only).
    energy: &'a [f32],
}

impl<R: Coder> Shapes<'_, R> {
    /// The angle between two halves of a band, or between two channels.
    #[allow(clippy::too_many_arguments)]
    fn split(
        &mut self,
        x: &mut [f32],
        y: &mut [f32],
        b: &mut i32,
        blocks: u32,
        blocks0: u32,
        lm: i32,
        stereo: bool,
        fill: &mut u32,
    ) -> Split {
        let n = x.len() as i32;
        let i = self.band;
        let pulse_cap = LOG_N[i] as i32 + lm * (1 << BITRES);
        let offset = (pulse_cap >> 1) - if stereo && n == 2 { 16 } else { 4 };
        let mut qn = split_steps(n, *b, offset, pulse_cap, stereo);
        if stereo && i >= self.intensity {
            qn = 1;
        }
        let mut theta = 0;
        if R::ENCODES {
            theta = angle(x, y, stereo);
        }
        let mut inv = false;
        let tell = self.ec.tell_frac();
        if qn != 1 {
            let half = qn >> 1;
            let mut q = (theta * qn + 8192) >> 14;
            if stereo && n > 2 {
                let ft = 3 * (half + 1) + half;
                if !R::ENCODES {
                    let fs = self.ec.find(ft as u32) as i32;
                    q = if fs < (half + 1) * 3 {
                        fs / 3
                    } else {
                        half + 1 + (fs - (half + 1) * 3)
                    };
                }
                let (fl, fh) = if q <= half {
                    (3 * q, 3 * (q + 1))
                } else {
                    let base = (half + 1) * 3;
                    (q - 1 - half + base, q - half + base)
                };
                self.ec.range(fl as u32, fh as u32, ft as u32);
            } else if blocks0 > 1 || stereo {
                q = self.ec.uint(q as u32, qn as u32 + 1) as i32;
            } else {
                let ft = (half + 1) * (half + 1);
                if !R::ENCODES {
                    let fm = self.ec.find(ft as u32) as i32;
                    q = if fm < half * (half + 1) >> 1 {
                        ((8 * fm as u32 + 1).isqrt() as i32 - 1) >> 1
                    } else {
                        (2 * (qn + 1) - (8 * (ft - fm - 1) as u32 + 1).isqrt() as i32) >> 1
                    };
                }
                let (fs, fl) = if q <= half {
                    (q + 1, q * (q + 1) >> 1)
                } else {
                    (qn + 1 - q, ft - ((qn + 1 - q) * (qn + 2 - q) >> 1))
                };
                self.ec.range(fl as u32, (fl + fs) as u32, ft as u32);
            }
            theta = q * 16384 / qn;
            if R::ENCODES && stereo {
                if theta == 0 {
                    self.merge_intensity(x, y);
                } else {
                    let h = std::f32::consts::FRAC_1_SQRT_2;
                    for (x, y) in x.iter_mut().zip(y.iter_mut()) {
                        let (l, r) = (h * *x, h * *y);
                        *x = l + r;
                        *y = r - l;
                    }
                }
            }
        } else if stereo {
            if R::ENCODES {
                inv = theta > 8192;
                if inv {
                    y.iter_mut().for_each(|y| *y = -*y);
                }
                self.merge_intensity(x, y);
            }
            inv = *b > 2 << BITRES && self.remaining > 2 << BITRES && self.ec.bit_logp(inv, 2);
            theta = 0;
        }
        let used = self.ec.tell_frac() - tell;
        *b -= used;
        let mask = (1 << blocks) - 1;
        let (mid, side, delta);
        if theta == 0 {
            (mid, side, delta) = (32767, 0, -16384);
            *fill &= mask;
        } else if theta == 16384 {
            (mid, side, delta) = (0, 32767, 16384);
            *fill &= mask << blocks;
        } else {
            mid = bitexact_cos(theta);
            side = bitexact_cos(16384 - theta);
            delta = frac_mul16((n - 1) << 7, bitexact_log2tan(side, mid));
        }
        Split {
            inv,
            mid: mid as f32 / 32768.0,
            side: side as f32 / 32768.0,
            delta,
            itheta: theta,
            used,
        }
    }

    /// Mix both channels into `x`, weighted by their energy.
    fn merge_intensity(&self, x: &mut [f32], y: &[f32]) {
        let (l, r) = (self.energy[self.band], self.energy[BANDS + self.band]);
        let norm = 1e-15 + (1e-15 + l * l + r * r).sqrt();
        for (x, y) in x.iter_mut().zip(y) {
            *x = (l * *x + r * y) / norm;
        }
    }

    fn single(&mut self, x: &mut f32) {
        let mut negative = *x < 0.0;
        if self.remaining >= 1 << BITRES {
            negative = self.ec.bits(negative as u32, 1) != 0;
            self.remaining -= 1 << BITRES;
        } else {
            negative = false;
        }
        *x = if negative { -1.0 } else { 1.0 };
    }

    #[allow(clippy::too_many_arguments)]
    fn partition(
        &mut self,
        x: &mut [f32],
        mut b: i32,
        mut blocks: u32,
        lowband: Option<&[f32]>,
        lm: i32,
        gain: f32,
        mut fill: u32,
    ) -> u32 {
        let cache = cache(self.band, lm);
        let mut n = x.len();
        if lm != -1 && b > cache[cache[0] as usize] as i32 + 12 && n > 2 {
            n >>= 1;
            let (x, y) = x.split_at_mut(n);
            let lm = lm - 1;
            let blocks0 = blocks;
            if blocks == 1 {
                fill = (fill & 1) | (fill << 1);
            }
            blocks = (blocks + 1) >> 1;
            let s = self.split(x, y, &mut b, blocks, blocks0, lm, false, &mut fill);
            let mut delta = s.delta;
            if blocks0 > 1 && s.itheta & 0x3fff != 0 {
                if s.itheta > 8192 {
                    delta -= delta >> (4 - lm);
                } else {
                    delta = (delta + ((n as i32) << BITRES >> (5 - lm))).min(0);
                }
            }
            let mut mbits = ((b - delta) / 2).min(b).max(0);
            let mut sbits = b - mbits;
            self.remaining -= s.used;
            let (low1, low2) = match lowband {
                Some(l) => (Some(&l[..n]), Some(&l[n..])),
                None => (None, None),
            };
            let before = self.remaining;
            let (gm, gs) = (gain * s.mid, gain * s.side);
            let mut cm;
            if mbits >= sbits {
                cm = self.partition(x, mbits, blocks, low1, lm, gm, fill);
                let spare = mbits - (before - self.remaining);
                if spare > 3 << BITRES && s.itheta != 0 {
                    sbits += spare - (3 << BITRES);
                }
                cm |= self.partition(y, sbits, blocks, low2, lm, gs, fill >> blocks)
                    << (blocks0 >> 1);
            } else {
                cm = self.partition(y, sbits, blocks, low2, lm, gs, fill >> blocks)
                    << (blocks0 >> 1);
                let spare = sbits - (before - self.remaining);
                if spare > 3 << BITRES && s.itheta != 16384 {
                    mbits += spare - (3 << BITRES);
                }
                cm |= self.partition(x, mbits, blocks, low1, lm, gm, fill);
            }
            return cm;
        }
        let mut q = bits_to_pulses(cache, b);
        let mut cost = pulses_to_bits(cache, q);
        self.remaining -= cost;
        while self.remaining < 0 && q > 0 {
            self.remaining += cost;
            q -= 1;
            cost = pulses_to_bits(cache, q);
            self.remaining -= cost;
        }
        if q != 0 {
            let k = if q < 8 {
                q
            } else {
                (8 + (q & 7)) << ((q >> 3) - 1)
            };
            let mut y = [0i32; MAX_BAND];
            let y = &mut y[..n];
            let count = pvq_v(n, k);
            let yy = if R::ENCODES {
                exp_rotation(x, 1, blocks as usize, k, self.spread);
                let yy = search_pulses(x, k as i32, y);
                self.ec.uint(index_of_pulses(y), count);
                yy
            } else {
                let i = self.ec.uint(0, count);
                pulses_from_index(k, i, y)
            };
            let g = gain / (yy as f32).sqrt();
            for (x, y) in x.iter_mut().zip(&*y) {
                *x = g * *y as f32;
            }
            exp_rotation(x, -1, blocks as usize, k, self.spread);
            return collapse_mask(y, blocks as usize);
        }
        let mask = (1 << blocks) - 1;
        fill &= mask;
        if fill == 0 {
            x.fill(0.0);
            return 0;
        }
        for (j, x) in x.iter_mut().enumerate() {
            self.seed = lcg_rand(self.seed);
            *x = match lowband {
                None => (self.seed as i32 >> 20) as f32,
                Some(l) if self.seed & 0x8000 != 0 => l[j] + 1.0 / 256.0,
                Some(l) => l[j] - 1.0 / 256.0,
            };
        }
        renormalise(x, gain);
        if lowband.is_none() {
            mask
        } else {
            fill
        }
    }

    /// One channel's shape in a band. `lowband` is a decoded lower band to
    /// fold up where there are no pulses; `out` keeps this one for that.
    #[allow(clippy::too_many_arguments)]
    fn quant(
        &mut self,
        x: &mut [f32],
        b: i32,
        blocks: u32,
        lowband: Option<&[f32]>,
        lm: i32,
        out: Option<&mut [f32]>,
        gain: f32,
        mut fill: u32,
    ) -> u32 {
        let n0 = x.len();
        if n0 == 1 {
            self.single(&mut x[0]);
            if let Some(out) = out {
                out[0] = x[0];
            }
            return 1;
        }
        let long = blocks == 1;
        let mut tf = self.tf_change;
        let recombine = tf.max(0) as usize;
        let mut scratch = [0.0; MAX_BAND];
        let mut low = lowband.map(|l| {
            scratch[..n0].copy_from_slice(l);
            &mut scratch[..n0]
        });
        let mut b_ = blocks as usize;
        let mut nb = n0 / b_;
        for k in 0..recombine {
            const INTERLEAVE: [u8; 16] = [0, 1, 1, 1, 2, 3, 3, 3, 2, 3, 3, 3, 2, 3, 3, 3];
            if R::ENCODES {
                haar(x, n0 >> k, 1 << k);
            }
            if let Some(l) = &mut low {
                haar(l, n0 >> k, 1 << k);
            }
            fill = (INTERLEAVE[(fill & 15) as usize] | INTERLEAVE[(fill >> 4 & 15) as usize] << 2)
                as u32;
        }
        b_ >>= recombine;
        nb <<= recombine;
        let mut divided = 0;
        while nb & 1 == 0 && tf < 0 {
            if R::ENCODES {
                haar(x, nb, b_);
            }
            if let Some(l) = &mut low {
                haar(l, nb, b_);
            }
            fill |= fill << b_;
            b_ <<= 1;
            nb >>= 1;
            divided += 1;
            tf += 1;
        }
        let (n_h, s_h) = (nb >> recombine, b_ << recombine);
        if b_ > 1 {
            if R::ENCODES {
                hadamard(x, n_h, s_h, long, false);
            }
            if let Some(l) = &mut low {
                hadamard(l, n_h, s_h, long, false);
            }
        }
        let mut cm = self.partition(x, b, b_ as u32, low.as_deref(), lm, gain, fill);
        if b_ > 1 {
            hadamard(x, n_h, s_h, long, true);
        }
        for _ in 0..divided {
            b_ >>= 1;
            nb <<= 1;
            cm |= cm >> b_;
            haar(x, nb, b_);
        }
        for k in 0..recombine {
            // Each bit becomes two.
            cm = (0..4).fold(0, |m, i| m | (cm >> i & 1) * 3 << (2 * i));
            haar(x, n0 >> k, 1 << k);
        }
        b_ <<= recombine;
        if let Some(out) = out {
            let g = (n0 as f32).sqrt();
            for (o, x) in out.iter_mut().zip(&*x) {
                *o = g * x;
            }
        }
        cm & ((1 << b_) - 1)
    }

    #[allow(clippy::too_many_arguments)]
    fn quant_stereo(
        &mut self,
        x: &mut [f32],
        y: &mut [f32],
        mut b: i32,
        blocks: u32,
        lowband: Option<&[f32]>,
        lm: i32,
        out: Option<&mut [f32]>,
        mut fill: u32,
    ) -> u32 {
        let n = x.len();
        if n == 1 {
            self.single(&mut x[0]);
            self.single(&mut y[0]);
            if let Some(out) = out {
                out[0] = x[0];
            }
            return 1;
        }
        let orig_fill = fill;
        let s = self.split(x, y, &mut b, blocks, blocks, lm, true, &mut fill);
        let mut cm;
        if n == 2 {
            let sbits = if s.itheta != 0 && s.itheta != 16384 {
                1 << BITRES
            } else {
                0
            };
            self.remaining -= s.used + sbits;
            let swap = s.itheta > 8192;
            let (x2, y2) = if swap {
                (&mut *y, &mut *x)
            } else {
                (&mut *x, &mut *y)
            };
            let mut sign = 1.0;
            if sbits > 0 {
                let negative = x2[0] * y2[1] - x2[1] * y2[0] < 0.0;
                if self.ec.bits(negative as u32, 1) != 0 {
                    sign = -1.0;
                }
            }
            cm = self.quant(x2, b - sbits, blocks, lowband, lm, out, 1.0, orig_fill);
            y2[0] = -sign * x2[1];
            y2[1] = sign * x2[0];
            for (x, y) in x.iter_mut().zip(y.iter_mut()) {
                let (m, d) = (s.mid * *x, s.side * *y);
                *x = m - d;
                *y = m + d;
            }
        } else {
            let mut mbits = ((b - s.delta) / 2).min(b).max(0);
            let mut sbits = b - mbits;
            self.remaining -= s.used;
            let before = self.remaining;
            if mbits >= sbits {
                cm = self.quant(x, mbits, blocks, lowband, lm, out, 1.0, fill);
                let spare = mbits - (before - self.remaining);
                if spare > 3 << BITRES && s.itheta != 0 {
                    sbits += spare - (3 << BITRES);
                }
                cm |= self.quant(y, sbits, blocks, None, lm, None, s.side, fill >> blocks);
            } else {
                cm = self.quant(y, sbits, blocks, None, lm, None, s.side, fill >> blocks);
                let spare = sbits - (before - self.remaining);
                if spare > 3 << BITRES && s.itheta != 16384 {
                    mbits += spare - (3 << BITRES);
                }
                cm |= self.quant(x, mbits, blocks, lowband, lm, out, 1.0, fill);
            }
            merge_stereo(x, y, s.mid);
        }
        if s.inv {
            y.iter_mut().for_each(|y| *y = -*y);
        }
        cm
    }
}

/// The angle (0 to 16384) between two vectors, or between their sum and
/// difference.
fn angle(x: &[f32], y: &[f32], stereo: bool) -> i32 {
    let (mut a, mut b) = (1e-15f32, 1e-15f32);
    for (x, y) in x.iter().zip(y) {
        let (m, s) = if stereo {
            (0.5 * (x + y), 0.5 * (x - y))
        } else {
            (*x, *y)
        };
        a += m * m;
        b += s * s;
    }
    let t = b.sqrt().atan2(a.sqrt()) * std::f32::consts::FRAC_2_PI;
    ((0.5 + 16384.0 * t) as i32).min(16384)
}

/// Middle and side back into left and right.
fn merge_stereo(x: &mut [f32], y: &mut [f32], mid: f32) {
    let (mut xp, mut side) = (0.0f32, 0.0f32);
    for (x, y) in x.iter().zip(y.iter()) {
        xp += x * y;
        side += y * y;
    }
    xp *= mid;
    let el = mid * mid + side - 2.0 * xp;
    let er = mid * mid + side + 2.0 * xp;
    if er < 6e-4 || el < 6e-4 {
        y.copy_from_slice(x);
        return;
    }
    let (gl, gr) = (1.0 / el.sqrt(), 1.0 / er.sqrt());
    for (x, y) in x.iter_mut().zip(y) {
        let (l, r) = (mid * *x, *y);
        *x = gl * (l - r);
        *y = gr * (l + r);
    }
}

/// How the shapes of a frame are coded.
pub(super) struct Frame<'a> {
    pub start: usize,
    pub end: usize,
    pub lm: usize,
    pub transient: bool,
    pub spread: i32,
    pub tf: &'a [i32; BANDS],
    pub alloc: &'a Allocation,
    /// Eighths of bits.
    pub total: i32,
    pub energy: &'a [f32],
}

/// Code the unit-length shapes of all bands. `x` holds one or two channels
/// of `n` coefficients each. Returns which short blocks of which bands got
/// something, per channel.
pub(super) fn quant_all<R: Coder>(
    f: &Frame,
    x: &mut [f32],
    channels: usize,
    ec: &mut R,
    seed: &mut u32,
) -> [[u8; 2]; BANDS] {
    let m = 1usize << f.lm;
    let blocks = if f.transient { m as u32 } else { 1 };
    let at = |band: usize| m * EBANDS[band] as usize;
    let base = at(f.start);
    let mut norm = [[0.0f32; 8 * 78]; 2];
    let half = x.len() / channels;
    let (left, right) = x.split_at_mut(half);
    let mut masks = [[0u8; 2]; BANDS];
    let mut balance = f.alloc.balance;
    let mut dual = f.alloc.dual_stereo;
    let mut low_band = 0;
    let mut update_low = true;
    let mut s = Shapes {
        ec,
        band: 0,
        intensity: f.alloc.intensity,
        spread: f.spread,
        tf_change: 0,
        remaining: 0,
        seed: *seed,
        energy: f.energy,
    };
    for i in f.start..f.end {
        s.band = i;
        let last = i == f.end - 1;
        let n = at(i + 1) - at(i);
        let tell = s.ec.tell_frac();
        if i != f.start {
            balance -= tell;
        }
        s.remaining = f.total - tell - 1;
        let pulses = f.alloc.pulses[i];
        let mut b = 0;
        if i < f.alloc.coded_bands {
            let share = balance / (f.alloc.coded_bands - i).min(3) as i32;
            b = (pulses + share).min(s.remaining + 1).clamp(0, 16383);
        }
        if (at(i) >= base + n || i == f.start + 1) && (update_low || low_band == 0) {
            low_band = i;
        }
        if i == f.start + 1 {
            // The second band of a hybrid frame may be wider than the first.
            let n1 = at(f.start + 1) - at(f.start);
            let n2 = at(f.start + 2) - at(f.start + 1);
            if n2 > n1 {
                for norm in &mut norm[..1 + dual as usize] {
                    norm.copy_within(2 * n1 - n2..n1, n1);
                }
            }
        }
        s.tf_change = f.tf[i];
        let mut fold = None;
        let (mut xm, mut ym) = ((1u32 << blocks) - 1, (1u32 << blocks) - 1);
        if low_band != 0 && (f.spread != SPREAD_AGGRESSIVE || blocks > 1 || s.tf_change < 0) {
            let from = (at(low_band) - base).saturating_sub(n);
            fold = Some(from);
            let mut first = low_band - 1;
            while at(first) > from + base {
                first -= 1;
            }
            let mut end = low_band;
            while end < i && at(end) < from + base + n {
                end += 1;
            }
            (xm, ym) = (0, 0);
            for mask in &masks[first..end] {
                xm |= mask[0] as u32;
                ym |= mask[channels - 1] as u32;
            }
        }
        let here = at(i) - base;
        if dual && i == s.intensity {
            dual = false;
            let (a, b) = norm.split_at_mut(1);
            for (a, b) in a[0][..here].iter_mut().zip(&b[0]) {
                *a = 0.5 * (*a + b);
            }
        }
        let mut low = [[0.0; MAX_BAND]; 2];
        if let Some(from) = fold {
            for (low, norm) in low.iter_mut().zip(&norm).take(1 + dual as usize) {
                low[..n].copy_from_slice(&norm[from..from + n]);
            }
        }
        let low1 = fold.map(|_| &low[0][..n]);
        let low2 = fold.map(|_| &low[1][..n]);
        let [norm1, norm2] = &mut norm;
        let out1 = (!last).then(|| &mut norm1[here..here + n]);
        let out2 = (!last).then(|| &mut norm2[here..here + n]);
        let x = &mut left[at(i)..at(i) + n];
        let lm = f.lm as i32;
        if dual {
            let y = &mut right[at(i)..at(i) + n];
            xm = s.quant(x, b / 2, blocks, low1, lm, out1, 1.0, xm);
            ym = s.quant(y, b / 2, blocks, low2, lm, out2, 1.0, ym);
        } else {
            xm = if channels == 2 {
                let y = &mut right[at(i)..at(i) + n];
                s.quant_stereo(x, y, b, blocks, low1, lm, out1, xm | ym)
            } else {
                s.quant(x, b, blocks, low1, lm, out1, 1.0, xm | ym)
            };
            ym = xm;
        }
        masks[i] = [xm as u8, ym as u8];
        balance += pulses + tell;
        update_low = b > (n as i32) << BITRES;
    }
    *seed = s.seed;
    masks
}
