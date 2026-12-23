//! The SILK layer: speech up to 16 kHz, by linear prediction. The
//! arithmetic is fixed point, as the format defines it.

use super::range::{Coder, Decoder};
use super::tables::*;

const MAX_ORDER: usize = 16;
/// Samples in 20 ms at 16 kHz.
const MAX_FRAME: usize = 320;
const NO_VOICE: usize = 0;
const VOICED: usize = 2;

fn smulwb(a: i32, b: i32) -> i32 {
    ((a as i64 * b as i16 as i64) >> 16) as i32
}
fn smlawb(sum: i32, a: i32, b: i32) -> i32 {
    sum.wrapping_add(smulwb(a, b))
}
fn smulww(a: i32, b: i32) -> i32 {
    ((a as i64 * b as i64) >> 16) as i32
}
fn smmul(a: i32, b: i32) -> i32 {
    ((a as i64 * b as i64) >> 32) as i32
}
fn round(a: i32, shift: u32) -> i32 {
    if shift == 1 {
        (a >> 1) + (a & 1)
    } else {
        ((a >> (shift - 1)).wrapping_add(1)) >> 1
    }
}
fn round64(a: i64, shift: u32) -> i64 {
    ((a >> (shift - 1)) + 1) >> 1
}
fn sat16(a: i32) -> i16 {
    a.clamp(-32768, 32767) as i16
}
fn shl_sat(a: i32, shift: u32) -> i32 {
    a.clamp(i32::MIN >> shift, i32::MAX >> shift) << shift
}
fn rand(seed: i32) -> i32 {
    seed.wrapping_mul(196314165).wrapping_add(907633515)
}

/// `a / b` in Q`q`, as the reference approximates it.
fn div_varq(a: i32, b: i32, q: i32) -> i32 {
    let a_shift = a.unsigned_abs().leading_zeros() as i32 - 1;
    let mut a_nrm = a << a_shift;
    let b_shift = b.unsigned_abs().leading_zeros() as i32 - 1;
    let b_nrm = b << b_shift;
    let b_inv = (i32::MAX >> 2) / (b_nrm >> 16);
    let mut result = smulwb(a_nrm, b_inv);
    a_nrm = a_nrm.wrapping_sub(smmul(b_nrm, result).wrapping_shl(3));
    result = smlawb(result, a_nrm, b_inv);
    let shift = 29 + a_shift - b_shift - q;
    if shift < 0 {
        shl_sat(result, -shift as u32)
    } else if shift < 32 {
        result >> shift
    } else {
        0
    }
}

/// `1 / b` in Q`q`.
fn inverse_varq(b: i32, q: i32) -> i32 {
    let b_shift = b.unsigned_abs().leading_zeros() as i32 - 1;
    let b_nrm = b << b_shift;
    let b_inv = (i32::MAX >> 2) / (b_nrm >> 16);
    let mut result = b_inv << 16;
    let err = ((1 << 29) - smulwb(b_nrm, b_inv)) << 3;
    result = result.wrapping_add(smulww(err, b_inv));
    let shift = 61 - b_shift - q;
    if shift <= 0 {
        shl_sat(result, -shift as u32)
    } else if shift < 32 {
        result >> shift
    } else {
        0
    }
}

fn log2lin(log_q7: i32) -> i32 {
    if log_q7 < 0 {
        return 0;
    }
    if log_q7 >= 3967 {
        return i32::MAX;
    }
    let out = 1 << (log_q7 >> 7);
    let frac = log_q7 & 127;
    let curve = smlawb(frac, frac * (128 - frac), -174);
    if log_q7 < 2048 {
        out + (out * curve >> 7)
    } else {
        out + (out >> 7) * curve
    }
}

// ----- Prediction filters ------------------------------------------------------

struct Codebook {
    order: usize,
    step_q16: i32,
    nlsf_q8: &'static [u8],
    weight_q9: &'static [i16],
    icdf: &'static [u8],
    prediction_q8: &'static [u8],
    select: &'static [u8],
    residual_icdf: &'static [u8],
    delta_min_q15: &'static [i16],
}

static NARROW: Codebook = Codebook {
    order: 10,
    step_q16: 11796,
    nlsf_q8: &NLSF_CB1_NB_MB_Q8,
    weight_q9: &NLSF_WGHT_NB_MB_Q9,
    icdf: &NLSF_CB1_NB_MB,
    prediction_q8: &NLSF_PRED_NB_MB_Q8,
    select: &NLSF_SELECT_NB_MB,
    residual_icdf: &NLSF_CB2_NB_MB,
    delta_min_q15: &NLSF_DELTA_MIN_NB_MB_Q15,
};
static WIDE: Codebook = Codebook {
    order: 16,
    step_q16: 9830,
    nlsf_q8: &NLSF_CB1_WB_Q8,
    weight_q9: &NLSF_WGHT_WB_Q9,
    icdf: &NLSF_CB1_WB,
    prediction_q8: &NLSF_PRED_WB_Q8,
    select: &NLSF_SELECT_WB,
    residual_icdf: &NLSF_CB2_WB,
    delta_min_q15: &NLSF_DELTA_MIN_WB_Q15,
};

type Lsf = [i32; MAX_ORDER];

impl Codebook {
    /// Read line spectral frequencies (Q15, increasing).
    fn read(&self, dec: &mut Decoder, voiced: bool) -> Lsf {
        let first = dec.icdf(&self.icdf[32 * voiced as usize..], 8) as usize;
        let select = &self.select[first * self.order / 2..];
        let mut prediction = [0i32; MAX_ORDER];
        let mut index = [0i32; MAX_ORDER];
        for i in 0..self.order {
            let s = select[i / 2] >> (4 * (i & 1));
            prediction[i] = self.prediction_q8[i + (s & 1) as usize * (self.order - 1)] as i32;
            let table = &self.residual_icdf[(s >> 1 & 7) as usize * 9..];
            let mut v = dec.icdf(table, 8);
            if v == 0 {
                v -= dec.icdf(&NLSF_EXT, 8);
            } else if v == 8 {
                v += dec.icdf(&NLSF_EXT, 8);
            }
            index[i] = v - 4;
        }
        let mut lsf = [0; MAX_ORDER];
        let mut out = 0i32;
        for i in (0..self.order).rev() {
            let pred = out * prediction[i] >> 8;
            out = (index[i] << 10) - index[i].signum() * 102;
            out = pred + ((out as i64 * self.step_q16 as i64) >> 16) as i32;
            let at = first * self.order + i;
            let v = (out << 14) / self.weight_q9[at] as i32 + ((self.nlsf_q8[at] as i32) << 7);
            lsf[i] = v.clamp(0, 32767);
        }
        self.stabilize(&mut lsf[..self.order]);
        lsf
    }

    /// Keep the frequencies in order and a minimum distance apart.
    fn stabilize(&self, f: &mut [i32]) {
        let n = f.len();
        let min = |i: usize| self.delta_min_q15[i] as i32;
        for _ in 0..20 {
            let mut worst = (f[0] - min(0), 0);
            for i in 1..n {
                worst = worst.min((f[i] - (f[i - 1] + min(i)), i));
            }
            worst = worst.min((32768 - (f[n - 1] + min(n)), n));
            let (gap, i) = worst;
            if gap >= 0 {
                return;
            }
            if i == 0 {
                f[0] = min(0);
            } else if i == n {
                f[n - 1] = 32768 - min(n);
            } else {
                let half = min(i) >> 1;
                let low = (0..i).map(min).sum::<i32>() + half;
                let high = 32768 - (i + 1..=n).map(min).sum::<i32>() - half;
                let mid = round(f[i - 1] + f[i], 1);
                let mid = if low > high {
                    mid.clamp(high, low)
                } else {
                    mid.clamp(low, high)
                };
                f[i - 1] = mid - half;
                f[i] = f[i - 1] + min(i);
            }
        }
        f.sort_unstable();
        f[0] = f[0].max(min(0));
        for i in 1..n {
            f[i] = f[i].max((f[i - 1] + min(i)).min(32767));
        }
        f[n - 1] = f[n - 1].min(32768 - min(n));
        for i in (0..n - 1).rev() {
            f[i] = f[i].min(f[i + 1] - min(i + 1));
        }
    }
}

type Lpc = [i16; MAX_ORDER];

fn expand_bandwidth(a: &mut [i32], mut chirp: i32) {
    let less = chirp - 65536;
    for a in a {
        *a = smulww(chirp, *a);
        chirp += round(chirp.wrapping_mul(less), 16);
    }
}

/// Line spectral frequencies to a stable prediction filter (Q12).
fn lsf_to_lpc(lsf: &[i32]) -> Lpc {
    const ORDER16: [u8; 16] = [0, 15, 8, 7, 4, 11, 12, 3, 2, 13, 10, 5, 6, 9, 14, 1];
    const ORDER10: [u8; 10] = [0, 9, 6, 3, 4, 5, 8, 1, 2, 7];
    let d = lsf.len();
    let order: &[u8] = if d == 16 { &ORDER16 } else { &ORDER10 };
    let mut cos = [0i32; MAX_ORDER];
    for (&f, &at) in lsf.iter().zip(order) {
        let i = (f >> 8) as usize;
        let c = LSF_COS_Q12[i] as i32;
        let delta = LSF_COS_Q12[i + 1] as i32 - c;
        cos[at as usize] = round((c << 8) + delta * (f & 255), 4);
    }
    let half = d / 2;
    let poly = |from: usize| {
        let mut p = [0i32; MAX_ORDER / 2 + 1];
        p[0] = 1 << 16;
        p[1] = -cos[from];
        for k in 1..half {
            let c = cos[from + 2 * k] as i64;
            let times = |v: i32| round64(c * v as i64, 16) as i32;
            p[k + 1] = (p[k - 1] << 1).wrapping_sub(times(p[k]));
            for n in (2..=k).rev() {
                p[n] = p[n].wrapping_add(p[n - 2].wrapping_sub(times(p[n - 1])));
            }
            p[1] -= c as i32;
        }
        p
    };
    let (p, q) = (poly(0), poly(1));
    let mut a = [0i32; MAX_ORDER];
    for k in 0..half {
        let pt = p[k + 1].wrapping_add(p[k]);
        let qt = q[k + 1].wrapping_sub(q[k]);
        a[k] = 0i32.wrapping_sub(qt).wrapping_sub(pt);
        a[d - k - 1] = qt.wrapping_sub(pt);
    }
    let a = &mut a[..d];
    // Make it fit 16 bits.
    let mut fits = false;
    for _ in 0..10 {
        let (mut max, mut at) = (0, 0);
        for (k, a) in a.iter().enumerate() {
            if a.saturating_abs() > max {
                (max, at) = (a.saturating_abs(), k as i32);
            }
        }
        let max = round(max, 5);
        if max <= 32767 {
            fits = true;
            break;
        }
        let max = max.min(163838);
        expand_bandwidth(a, 65470 - ((max - 32767) << 14) / (max * (at + 1) >> 2));
    }
    let mut out: Lpc = [0; MAX_ORDER];
    for (o, a) in out.iter_mut().zip(a.iter_mut()) {
        *o = sat16(round(*a, 5));
        if !fits {
            *a = (*o as i32) << 5;
        }
    }
    for i in 0..16 {
        if is_stable(&out[..d]) {
            break;
        }
        expand_bandwidth(a, 65536 - (2 << i));
        for (o, a) in out.iter_mut().zip(a.iter()) {
            *o = round(*a, 5) as i16;
        }
    }
    out
}

/// Whether the filter's gain is finite and moderate.
fn is_stable(a_q12: &[i16]) -> bool {
    const LIMIT: i32 = 16_773_022;
    const MIN_INVERSE_GAIN: i32 = 107_374;
    if a_q12.iter().map(|&a| a as i32).sum::<i32>() >= 4096 {
        return false;
    }
    let mut a = [0i32; MAX_ORDER];
    for (a, &q) in a.iter_mut().zip(a_q12) {
        *a = (q as i32) << 12;
    }
    let mut inv_gain = 1 << 30;
    for k in (0..a_q12.len()).rev() {
        if a[k].abs() > LIMIT {
            return false;
        }
        let rc = -(a[k] << 7);
        let mult1 = (1 << 30) - smmul(rc, rc);
        inv_gain = smmul(inv_gain, mult1) << 2;
        if inv_gain < MIN_INVERSE_GAIN {
            return false;
        }
        if k == 0 {
            break;
        }
        let mult2q = 32 - mult1.unsigned_abs().leading_zeros();
        let mult2 = inverse_varq(mult1, mult2q as i32 + 30) as i64;
        let frac = |x: i32| round64(x as i64 * rc as i64, 31) as i32;
        for n in 0..(k + 1) >> 1 {
            let (t1, t2) = (a[n], a[k - n - 1]);
            for (at, x, y) in [(n, t1, t2), (k - n - 1, t2, t1)] {
                let v = round64(x.saturating_sub(frac(y)) as i64 * mult2, mult2q);
                match i32::try_from(v) {
                    Ok(v) => a[at] = v,
                    Err(_) => return false,
                }
            }
        }
    }
    true
}

// ----- One channel ---------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Coding {
    Independent,
    IndependentNoScaling,
    Conditional,
}

/// What a frame says, as opposed to what is remembered between frames.
struct Indices {
    signal: usize,
    offset: usize,
    gains: [i32; 4],
    lsf: Lsf,
    interpolation: i32,
    lags: [i32; 4],
    taps_q14: [[i32; 5]; 4],
    ltp_scale_q14: i32,
    seed: i32,
}

struct Channel {
    khz: usize,
    subframes: usize,
    vad: [bool; 3],
    lbrr: [bool; 3],
    /// 20 ms of output.
    out: [i16; MAX_FRAME],
    lpc_state_q14: [i32; MAX_ORDER],
    lsf: Lsf,
    lpc_q12: Lpc,
    gain_index: i32,
    gain_q16: i32,
    coded_signal: usize,
    coded_lag: i32,
    first: bool,
    resampler: Resampler,
}

impl Channel {
    fn new() -> Channel {
        Channel {
            khz: 0,
            subframes: 0,
            vad: [false; 3],
            lbrr: [false; 3],
            out: [0; MAX_FRAME],
            lpc_state_q14: [0; MAX_ORDER],
            lsf: [0; MAX_ORDER],
            lpc_q12: [0; MAX_ORDER],
            gain_index: 10,
            gain_q16: 65536,
            coded_signal: NO_VOICE,
            coded_lag: 0,
            first: true,
            resampler: Resampler::new(16),
        }
    }

    fn restart(&mut self) {
        self.out = [0; MAX_FRAME];
        self.lpc_state_q14 = [0; MAX_ORDER];
        self.gain_index = 10;
        self.first = true;
    }

    fn configure(&mut self, khz: usize, subframes: usize) {
        self.subframes = subframes;
        if self.khz != khz {
            self.khz = khz;
            self.resampler = Resampler::new(khz);
            self.restart();
        }
    }

    fn codebook(&self) -> &'static Codebook {
        if self.khz == 16 {
            &WIDE
        } else {
            &NARROW
        }
    }

    fn read_indices(&mut self, dec: &mut Decoder, active: bool, coding: Coding) -> Indices {
        let kind = if active {
            dec.icdf(&TYPE_OFFSET_VAD, 8) + 2
        } else {
            dec.icdf(&TYPE_OFFSET_NO_VAD, 8)
        } as usize;
        let signal = kind >> 1;
        let mut gains = [0; 4];
        gains[0] = if coding == Coding::Conditional {
            dec.icdf(&DELTA_GAIN, 8)
        } else {
            (dec.icdf(&GAIN[signal], 8) << 3) + dec.icdf(&UNIFORM8, 8)
        };
        for g in &mut gains[1..self.subframes] {
            *g = dec.icdf(&DELTA_GAIN, 8);
        }
        let lsf = self.codebook().read(dec, signal == VOICED);
        let mut interpolation = 4;
        if self.subframes == 4 {
            interpolation = dec.icdf(&NLSF_INTERPOLATION, 8);
        }
        let mut lags = [0; 4];
        let mut taps_q14 = [[0; 5]; 4];
        let mut ltp_scale_q14 = 0;
        if signal == VOICED {
            let mut delta = 0;
            if coding == Coding::Conditional && self.coded_signal == VOICED {
                delta = dec.icdf(&PITCH_DELTA, 8);
            }
            let lag = if delta > 0 {
                self.coded_lag + delta - 9
            } else {
                let low: &[u8] = match self.khz {
                    16 => &UNIFORM8,
                    12 => &UNIFORM6,
                    _ => &UNIFORM4,
                };
                dec.icdf(&PITCH_LAG, 8) * (self.khz as i32 >> 1) + dec.icdf(low, 8)
            };
            self.coded_lag = lag;
            let contours: &[u8] = match (self.khz, self.subframes) {
                (8, 4) => &PITCH_CONTOUR_NB,
                (8, _) => &PITCH_CONTOUR_10_NB,
                (_, 4) => &PITCH_CONTOUR,
                _ => &PITCH_CONTOUR_10,
            };
            let contour = dec.icdf(contours, 8) as usize;
            let (min, max) = (2 * self.khz as i32, 18 * self.khz as i32);
            for (k, l) in lags[..self.subframes].iter_mut().enumerate() {
                let step = match (self.khz, self.subframes) {
                    (8, 4) => LAGS_STAGE2[k][contour],
                    (8, _) => LAGS_STAGE2_10[k][contour],
                    (_, 4) => LAGS_STAGE3[k][contour],
                    _ => LAGS_STAGE3_10[k][contour],
                };
                *l = (min + lag + step as i32).clamp(min, max);
            }
            let period = dec.icdf(&LTP_PER_INDEX, 8);
            for taps in &mut taps_q14[..self.subframes] {
                let q7 = match period {
                    0 => LTP_VQ0[dec.icdf(&LTP_GAIN0, 8) as usize],
                    1 => LTP_VQ1[dec.icdf(&LTP_GAIN1, 8) as usize],
                    _ => LTP_VQ2[dec.icdf(&LTP_GAIN2, 8) as usize],
                };
                *taps = q7.map(|t| (t as i32) << 7);
            }
            let mut scale = 0;
            if coding == Coding::Independent {
                scale = dec.icdf(&LTP_SCALE, 8);
            }
            ltp_scale_q14 = LTP_SCALES_Q14[scale as usize] as i32;
        }
        self.coded_signal = signal;
        Indices {
            signal,
            offset: kind & 1,
            gains,
            lsf,
            interpolation,
            lags,
            taps_q14,
            ltp_scale_q14,
            seed: dec.icdf(&UNIFORM4, 8),
        }
    }

    /// Decode one 10 or 20 ms frame into `out`.
    fn decode(&mut self, dec: &mut Decoder, active: bool, coding: Coding, out: &mut [i16]) {
        let ix = self.read_indices(dec, active, coding);
        let mut pulses = [0i32; MAX_FRAME + 16];
        read_pulses(dec, ix.signal, ix.offset, out.len(), &mut pulses);

        let mut gains = [0; 4];
        for (k, g) in gains[..self.subframes].iter_mut().enumerate() {
            let i = ix.gains[k];
            if k == 0 && coding != Coding::Conditional {
                self.gain_index = i.max(self.gain_index - 16);
            } else {
                let step = i - 4;
                let double = 8 + self.gain_index;
                self.gain_index += if step > double {
                    2 * step - double
                } else {
                    step
                };
            }
            self.gain_index = self.gain_index.clamp(0, 63);
            // 2 to 88 dB in 64 steps, as a Q7 logarithm.
            const STEP_Q16: i32 = 65536 * (86 * 128 / 6) / 63;
            *g = log2lin((smulwb(STEP_Q16, self.gain_index) + 2090).min(3967));
        }

        let order = self.codebook().order;
        let last = lsf_to_lpc(&ix.lsf[..order]);
        let interpolate = ix.interpolation < 4 && !self.first;
        let first = if interpolate {
            let mid: Lsf = std::array::from_fn(|i| {
                self.lsf[i] + (ix.interpolation * (ix.lsf[i] - self.lsf[i]) >> 2)
            });
            lsf_to_lpc(&mid[..order])
        } else {
            last
        };
        self.lsf = ix.lsf;
        self.lpc_q12 = last;
        self.first = false;
        self.synthesize(&ix, &gains, &[first, last], interpolate, &pulses, out);

        self.remember(out);
    }

    fn remember(&mut self, out: &[i16]) {
        let keep = 20 * self.khz;
        self.out.copy_within(out.len()..keep, 0);
        self.out[keep - out.len()..keep].copy_from_slice(out);
    }

    fn synthesize(
        &mut self,
        ix: &Indices,
        gains: &[i32; 4],
        lpc: &[Lpc; 2],
        interpolated: bool,
        pulses: &[i32],
        out: &mut [i16],
    ) {
        let sub = 5 * self.khz;
        let past = 20 * self.khz;
        let order = self.codebook().order;
        let offset = QUANT_OFFSETS_Q10[ix.signal >> 1][ix.offset] as i32;
        let mut excitation = [0i32; MAX_FRAME];
        let mut seed = ix.seed;
        for (e, &p) in excitation[..out.len()].iter_mut().zip(pulses) {
            seed = rand(seed);
            let v = (p << 14) - p.signum() * (80 << 4) + (offset << 4);
            *e = if seed < 0 { -v } else { v };
            seed = seed.wrapping_add(p);
        }
        // Past residual (Q15), as the pitch predictor sees it.
        let mut history = [0i32; 2 * MAX_FRAME];
        let mut state = [0i32; MAX_ORDER + 80];
        state[..MAX_ORDER].copy_from_slice(&self.lpc_state_q14);
        for k in 0..self.subframes {
            let a = &lpc[k >> 1];
            let gain = gains[k];
            let mut inv_gain = inverse_varq(gain, 47);
            let mut adjust = 1 << 16;
            if gain != self.gain_q16 {
                adjust = div_varq(self.gain_q16, gain, 16);
                for s in &mut state[..MAX_ORDER] {
                    *s = smulww(adjust, *s);
                }
            }
            self.gain_q16 = gain;
            let at = k * sub;
            let mut residual = [0i32; 80];
            let residual = &mut residual[..sub];
            residual.copy_from_slice(&excitation[at..at + sub]);
            if ix.signal == VOICED {
                let lag = ix.lags[k] as usize;
                let end = past + at;
                if k == 0 || (k == 2 && interpolated) {
                    if k == 0 {
                        inv_gain = smulwb(inv_gain, ix.ltp_scale_q14) << 2;
                    }
                    // Whiten the output so far with the new filter.
                    let sample = |i: usize| {
                        let i = i + at;
                        if i < past {
                            self.out[i] as i32
                        } else {
                            out[i - past] as i32
                        }
                    };
                    for i in past - lag - 2..past {
                        let mut sum = 0i32;
                        for (j, &a) in a[..order].iter().enumerate() {
                            sum = sum.wrapping_add(sample(i - 1 - j) * a as i32);
                        }
                        let r = sat16(round((sample(i) << 12).wrapping_sub(sum), 12));
                        history[i + at] = smulwb(inv_gain, r as i32);
                    }
                } else if adjust != 1 << 16 {
                    for h in &mut history[end - lag - 2..end] {
                        *h = smulww(adjust, *h);
                    }
                }
                let taps = &ix.taps_q14[k];
                for (i, r) in residual.iter_mut().enumerate() {
                    let mut p = 2;
                    for (j, &t) in taps.iter().enumerate() {
                        p = smlawb(p, history[end + i - lag + 2 - j], t);
                    }
                    *r = r.wrapping_add(p << 1);
                    history[end + i] = r.wrapping_shl(1);
                }
            }
            let gain_q10 = gain >> 6;
            for (i, r) in residual.iter().enumerate() {
                let mut p = order as i32 >> 1;
                for (j, &a) in a[..order].iter().enumerate() {
                    p = smlawb(p, state[MAX_ORDER + i - 1 - j], a as i32);
                }
                let v = r.saturating_add(shl_sat(p, 4));
                state[MAX_ORDER + i] = v;
                out[at + i] = sat16(round(smulww(v, gain_q10), 8));
            }
            state.copy_within(sub..sub + MAX_ORDER, 0);
        }
        self.lpc_state_q14.copy_from_slice(&state[..MAX_ORDER]);
    }

    /// Let the last sound ring out where a frame is missing.
    fn conceal(&mut self, out: &mut [i16]) {
        let order = self.codebook().order;
        let gain_q10 = self.gain_q16 >> 6;
        let s = &mut self.lpc_state_q14;
        for o in out.iter_mut() {
            let mut p = order as i32 >> 1;
            for j in 0..order {
                p = smlawb(p, s[MAX_ORDER - 1 - j], self.lpc_q12[j] as i32);
            }
            s.copy_within(1.., 0);
            s[MAX_ORDER - 1] = shl_sat(p, 4);
            *o = sat16(round(smulww(s[MAX_ORDER - 1], gain_q10), 8));
        }
        self.gain_index = 10;
        self.remember(out);
    }
}

/// The excitation: 16-sample blocks split in halves again and again.
fn read_pulses(dec: &mut Decoder, signal: usize, offset: usize, len: usize, out: &mut [i32]) {
    let level = dec.icdf(&RATE_LEVELS[signal >> 1], 8) as usize;
    let blocks = len.div_ceil(16);
    let mut sums = [0i32; MAX_FRAME / 16];
    let mut shifts = [0u32; MAX_FRAME / 16];
    for (sum, shift) in sums.iter_mut().zip(&mut shifts).take(blocks) {
        *sum = dec.icdf(&PULSES_PER_BLOCK[level], 8);
        while *sum == 17 {
            *shift += 1;
            *sum = dec.icdf(&PULSES_PER_BLOCK[9][(*shift == 10) as usize..], 8);
        }
    }
    let mut split = |sum: i32, table: &[u8]| {
        if sum == 0 {
            return (0, 0);
        }
        let first = dec.icdf(&table[SHELL_OFFSETS[sum as usize] as usize..], 8);
        (first, sum - first)
    };
    for (block, &sum) in out.chunks_exact_mut(16).zip(&sums[..blocks]) {
        let (a, b) = split(sum, &SHELL3);
        for (block, sum) in block.chunks_exact_mut(8).zip([a, b]) {
            let (a, b) = split(sum, &SHELL2);
            for (block, sum) in block.chunks_exact_mut(4).zip([a, b]) {
                let (a, b) = split(sum, &SHELL1);
                for (block, sum) in block.chunks_exact_mut(2).zip([a, b]) {
                    (block[0], block[1]) = split(sum, &SHELL0);
                }
            }
        }
    }
    for (block, &shift) in out.chunks_exact_mut(16).zip(&shifts[..blocks]) {
        for _ in 0..shift {
            // At most ten: the values stay small.
            for v in &mut *block {
                *v <<= 1;
            }
        }
        if shift > 0 {
            for v in block {
                let mut low = 0;
                for _ in 0..shift {
                    low = low << 1 | dec.icdf(&LSB, 8);
                }
                *v |= low;
            }
        }
    }
    let signs = &SIGN[7 * (offset + 2 * signal)..];
    for (i, block) in out.chunks_exact_mut(16).take(blocks).enumerate() {
        if sums[i] == 0 && shifts[i] == 0 {
            continue;
        }
        let icdf = [signs[sums[i].min(6) as usize], 0];
        for v in block {
            if *v > 0 && dec.icdf(&icdf, 8) == 0 {
                *v = -*v;
            }
        }
    }
}

// ----- Resampling to 48 kHz --------------------------------------------------------

struct Resampler {
    khz: usize,
    delay: [i16; 16],
    iir: [i32; 6],
    fir: [i16; 8],
}

impl Resampler {
    fn new(khz: usize) -> Resampler {
        Resampler {
            khz,
            delay: [0; 16],
            iir: [0; 6],
            fir: [0; 8],
        }
    }

    /// `out` holds 48 samples for each millisecond of `input`.
    fn run(&mut self, input: &[i16], out: &mut [i16]) {
        let delay = match self.khz {
            8 => 0,
            12 => 4,
            _ => 7,
        };
        let head = self.khz - delay;
        let mut first = [0; 16];
        first[..delay].copy_from_slice(&self.delay[..delay]);
        first[delay..self.khz].copy_from_slice(&input[..head]);
        let (o1, o2) = out.split_at_mut(48);
        self.stretch(&first[..self.khz], o1);
        let end = input.len() - delay;
        for (i, o) in input[head..end]
            .chunks(10 * self.khz)
            .zip(o2.chunks_mut(480))
        {
            self.stretch(i, o);
        }
        self.delay[..delay].copy_from_slice(&input[end..]);
    }

    fn stretch(&mut self, input: &[i16], out: &mut [i16]) {
        let mut buf = [0i16; 8 + 2 * 160];
        buf[..8].copy_from_slice(&self.fir);
        for (o, &x) in buf[8..].chunks_exact_mut(2).zip(input) {
            let x = (x as i32) << 10;
            for (half, coefs) in [&UP2_HQ0, &UP2_HQ1].into_iter().enumerate() {
                let s = &mut self.iir[3 * half..];
                let mut v = x;
                for (i, &c) in coefs.iter().enumerate() {
                    let y = v.wrapping_sub(s[i]);
                    // The last coefficient stands for itself less one.
                    let mut t = smulwb(y, c as i32);
                    if i == 2 {
                        t = t.wrapping_add(y);
                    }
                    let next = s[i].wrapping_add(t);
                    s[i] = v.wrapping_add(t);
                    v = next;
                }
                o[half] = sat16(round(v, 10));
            }
        }
        let step = self.step();
        for (n, o) in out.iter_mut().enumerate() {
            let at = n * step;
            let phase = ((at & 0xffff) * 12) >> 16;
            let x = &buf[at >> 16..];
            let (a, b) = (&FRAC_FIR_12[phase], &FRAC_FIR_12[11 - phase]);
            let sum: i32 = (0..4)
                .map(|i| x[i] as i32 * a[i] as i32 + x[7 - i] as i32 * b[i] as i32)
                .sum();
            *o = sat16(round(sum, 15));
        }
        let used = 2 * input.len();
        self.fir.copy_from_slice(&buf[used..used + 8]);
    }

    /// Input samples (after doubling) per output sample, Q16.
    fn step(&self) -> usize {
        let hz = self.khz * 1000;
        let mut step = ((hz << 15) / 48000) << 2;
        while (step * 48000) >> 16 < hz << 1 {
            step += 1;
        }
        step
    }
}

// ----- Both channels -----------------------------------------------------------------

pub(super) struct Silk {
    channels: [Channel; 2],
    outputs: usize,
    coded: usize,
    /// Two samples of each of mid and side, carried over.
    carry: [[i16; 2]; 2],
    prediction_q13: [i32; 2],
    only_mid: bool,
}

impl Silk {
    pub fn new(outputs: usize) -> Silk {
        Silk {
            channels: [Channel::new(), Channel::new()],
            outputs,
            coded: 0,
            carry: [[0; 2]; 2],
            prediction_q13: [0; 2],
            only_mid: false,
        }
    }

    /// Decode a packet of `ms` (10, 20, 40 or 60) milliseconds at `khz`
    /// into `pcm`, interleaved at 48 kHz.
    pub fn decode(
        &mut self,
        dec: &mut Decoder,
        khz: usize,
        ms: usize,
        coded: usize,
        pcm: &mut [i16],
    ) {
        let frames = ms.div_ceil(20);
        let subframes = if ms == 10 { 2 } else { 4 };
        if coded == 2 && self.coded == 1 {
            self.channels[1] = Channel::new();
        }
        let to_mono = coded == 1 && self.coded == 2 && self.channels[0].khz == khz;
        for c in &mut self.channels[..coded] {
            c.configure(khz, subframes);
        }
        if self.outputs == 2 && coded == 2 && self.coded == 1 {
            self.prediction_q13 = [0; 2];
            self.carry[1] = [0; 2];
            self.channels[1].resampler = Resampler {
                ..self.channels[0].resampler
            };
        }
        self.coded = coded;

        for c in &mut self.channels[..coded] {
            for v in &mut c.vad[..frames] {
                *v = dec.bit_logp(false, 1);
            }
            c.lbrr = [false; 3];
            c.lbrr[0] = dec.bit_logp(false, 1);
        }
        for c in &mut self.channels[..coded] {
            if c.lbrr[0] && frames > 1 {
                let table: &[u8] = if frames == 2 { &LBRR_2 } else { &LBRR_3 };
                let bits = dec.icdf(table, 8) + 1;
                c.lbrr = std::array::from_fn(|i| bits >> i & 1 != 0);
            }
        }
        // Copies of earlier frames, for lost packets: skip them.
        for i in 0..frames {
            for n in 0..coded {
                if !self.channels[n].lbrr[i] {
                    continue;
                }
                if coded == 2 && n == 0 {
                    read_prediction(dec);
                    if !self.channels[1].lbrr[i] {
                        dec.icdf(&STEREO_ONLY_MID, 8);
                    }
                }
                let c = &mut self.channels[n];
                let coding = if i > 0 && c.lbrr[i - 1] {
                    Coding::Conditional
                } else {
                    Coding::Independent
                };
                let ix = c.read_indices(dec, true, coding);
                let mut pulses = [0; MAX_FRAME + 16];
                read_pulses(dec, ix.signal, ix.offset, 5 * subframes * khz, &mut pulses);
            }
        }

        let len = 5 * subframes * khz;
        let out_len = 240 * subframes * self.outputs;
        for (i, pcm) in pcm.chunks_exact_mut(out_len).take(frames).enumerate() {
            let mut prediction = [0; 2];
            let mut only_mid = false;
            if coded == 2 {
                prediction = read_prediction(dec);
                if !self.channels[1].vad[i] {
                    only_mid = dec.icdf(&STEREO_ONLY_MID, 8) != 0;
                }
                if !only_mid && self.only_mid {
                    self.channels[1].restart();
                }
            }
            let mut buf = [[0i16; MAX_FRAME + 2]; 2];
            for (n, buf) in buf[..coded].iter_mut().enumerate() {
                if n == 1 && only_mid {
                    continue;
                }
                let coding = if i == 0 {
                    Coding::Independent
                } else if n == 1 && self.only_mid {
                    Coding::IndependentNoScaling
                } else {
                    Coding::Conditional
                };
                let c = &mut self.channels[n];
                let active = c.vad[i];
                c.decode(dec, active, coding, &mut buf[2..2 + len]);
            }
            self.only_mid = only_mid;
            self.finish(&mut buf, len, coded, prediction, to_mono, pcm);
        }
    }

    pub fn conceal(&mut self, pcm: &mut [i16]) {
        if self.coded == 0 {
            pcm.fill(0);
            return;
        }
        let khz = self.channels[0].khz;
        let coded = self.coded;
        for pcm in pcm.chunks_mut(960 * self.outputs) {
            let len = pcm.len() / self.outputs / 48 * khz;
            let mut buf = [[0i16; MAX_FRAME + 2]; 2];
            for (c, buf) in self.channels[..coded].iter_mut().zip(&mut buf) {
                c.conceal(&mut buf[2..2 + len]);
            }
            let prediction = self.prediction_q13;
            self.finish(&mut buf, len, coded, prediction, false, pcm);
        }
    }

    /// Mid and side to left and right, then to 48 kHz.
    fn finish(
        &mut self,
        buf: &mut [[i16; MAX_FRAME + 2]; 2],
        len: usize,
        coded: usize,
        prediction: [i32; 2],
        to_mono: bool,
        pcm: &mut [i16],
    ) {
        for (buf, carry) in buf.iter_mut().zip(&mut self.carry).take(coded) {
            buf[..2].copy_from_slice(carry);
            carry.copy_from_slice(&buf[len..len + 2]);
        }
        if coded == 2 && self.outputs == 2 {
            let [mid, side] = buf;
            let fade = 8 * self.channels[0].khz;
            let old = std::mem::replace(&mut self.prediction_q13, prediction);
            let delta: [i32; 2] = std::array::from_fn(|i| {
                round((prediction[i] - old[i]) * (65536 / fade as i32), 16)
            });
            let mut p = old;
            for n in 0..len {
                if n < fade {
                    p[0] += delta[0];
                    p[1] += delta[1];
                } else {
                    p = prediction;
                }
                let m = |i: usize| mid[n + i] as i32;
                let sum = (m(0) + m(2) + (m(1) << 1)) << 9;
                let s = smlawb((side[n + 1] as i32) << 8, sum, p[0]);
                let s = smlawb(s, m(1) << 11, p[1]);
                side[n + 1] = sat16(round(s, 8));
            }
            for (m, s) in mid[1..=len].iter_mut().zip(&mut side[1..=len]) {
                let (a, b) = (*m as i32, *s as i32);
                *m = sat16(a + b);
                *s = sat16(a - b);
            }
        }
        let mut wide = [0i16; 960];
        let wide = &mut wide[..pcm.len() / self.outputs];
        for n in 0..self.outputs {
            if n < coded {
                self.channels[n].resampler.run(&buf[n][1..=len], wide);
            } else if to_mono {
                self.channels[1].resampler.run(&buf[0][1..=len], wide);
            }
            for (p, w) in pcm[n..].iter_mut().step_by(self.outputs).zip(&*wide) {
                *p = *w;
            }
        }
    }
}

/// How the side channel follows from the middle one (Q13).
fn read_prediction(dec: &mut Decoder) -> [i32; 2] {
    let joint = dec.icdf(&STEREO_PRED_JOINT, 8);
    let mut p = [0; 2];
    let parts = [(); 2].map(|_| (dec.icdf(&UNIFORM3, 8), dec.icdf(&UNIFORM5, 8)));
    for (n, (p, (a, b))) in p.iter_mut().zip(parts).enumerate() {
        let i = (a + 3 * if n == 0 { joint / 5 } else { joint % 5 }) as usize;
        let low = STEREO_PRED_QUANT_Q13[i] as i32;
        let step = smulwb(STEREO_PRED_QUANT_Q13[i + 1] as i32 - low, 6554);
        *p = low + step * (2 * b + 1);
    }
    p[0] -= p[1];
    p
}
