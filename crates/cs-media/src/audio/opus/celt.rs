//! The CELT layer: music and everything above 8 kHz, coded in the MDCT
//! domain. Always 48 kHz.

use super::bands::{self, Allocation, Budget, Frame, BANDS};
use super::range::{Coder, Decoder};
use super::tables::*;
use crate::audio::mdct::Imdct;
use crate::{Error, Result};

const HISTORY: usize = 2048;
pub(super) const OVERLAP: usize = 120;
pub(super) const SHORT: usize = 120;
pub(super) const SILENT: f32 = -28.0;

/// How much of a band's energy comes from the frame before, and from the
/// band below, by the length of the frame.
pub(super) const PREDICTION: [f32; 4] = [0.898_437_5, 0.796_875, 0.648_437_5, 0.5];
pub(super) const BETA: [f32; 4] = [
    30147.0 / 32768.0,
    22282.0 / 32768.0,
    12124.0 / 32768.0,
    6554.0 / 32768.0,
];
pub(super) const BETA_INTRA: f32 = 4915.0 / 32768.0;

type PerBand = [f32; BANDS];

#[derive(Clone, Copy, Default)]
struct Comb {
    period: usize,
    gain: f32,
    taps: usize,
}

struct Channel {
    /// The last output, then the half-finished overlap of the last block.
    mem: Vec<f32>,
    energy: PerBand,
    energy1: PerBand,
    energy2: PerBand,
    background: PerBand,
    deemphasis: f32,
}

pub(super) struct Celt {
    channels: [Channel; 2],
    outputs: usize,
    comb: Comb,
    comb_old: Comb,
    seed: u32,
    lost: u32,
    imdct: [Imdct; 4],
    x: Vec<f32>,
    time: Vec<f32>,
}

/// Which part of the spectrum a frame codes, and in how many channels.
#[derive(Clone, Copy)]
pub(super) struct Shape {
    pub start: usize,
    pub end: usize,
    pub channels: usize,
}

impl Celt {
    pub fn new(outputs: usize) -> Celt {
        let channel = || Channel {
            mem: vec![0.0; HISTORY + OVERLAP],
            energy: [0.0; BANDS],
            energy1: [SILENT; BANDS],
            energy2: [SILENT; BANDS],
            background: [0.0; BANDS],
            deemphasis: 0.0,
        };
        Celt {
            channels: [channel(), channel()],
            outputs,
            comb: Comb::default(),
            comb_old: Comb::default(),
            seed: 0,
            lost: 0,
            imdct: [120, 240, 480, 960].map(Imdct::new),
            x: Vec::new(),
            time: Vec::new(),
        }
    }

    pub fn reset(&mut self) {
        for c in &mut self.channels {
            c.mem.fill(0.0);
            c.energy = [0.0; BANDS];
            c.energy1 = [SILENT; BANDS];
            c.energy2 = [SILENT; BANDS];
            c.background = [0.0; BANDS];
            c.deemphasis = 0.0;
        }
        self.comb = Comb::default();
        self.comb_old = Comb::default();
        self.seed = 0;
        self.lost = 0;
    }

    /// Make up `n` frames of noise shaped like what came before.
    pub fn conceal(&mut self, shape: Shape, pcm: &mut [f32]) {
        let n = pcm.len() / self.outputs;
        let lm = (n / SHORT).trailing_zeros() as usize;
        let outputs = self.outputs;
        let mut x = std::mem::take(&mut self.x);
        x.clear();
        x.resize(n * outputs, 0.0);
        let decay = if self.lost == 0 { 1.5 } else { 0.5 };
        for (c, x) in self.channels.iter_mut().zip(x.chunks_exact_mut(n)) {
            c.mem.copy_within(n..HISTORY + OVERLAP / 2, 0);
            for i in shape.start..shape.end {
                c.energy[i] = c.background[i].max(c.energy[i] - decay);
                let band = &mut x[(EBANDS[i] as usize) << lm..(EBANDS[i + 1] as usize) << lm];
                for x in &mut *band {
                    self.seed = bands::lcg_rand(self.seed);
                    *x = (self.seed as i32 >> 20) as f32;
                }
                bands::renormalise(band, 1.0);
            }
        }
        self.synthesize(&x, n, shape, outputs, false, lm);
        self.x = x;
        self.output(n, pcm);
        self.lost += 1 << lm;
    }

    /// Decode a frame into `pcm` (interleaved, 2.5 to 20 ms long).
    pub fn decode(&mut self, dec: &mut Decoder, shape: Shape, pcm: &mut [f32]) -> Result<()> {
        let n = pcm.len() / self.outputs;
        let lm = (n / SHORT).trailing_zeros() as usize;
        let bytes = dec.len() as i32;
        if bytes <= 1 {
            self.conceal(shape, pcm);
            return Ok(());
        }
        let Shape {
            start,
            end,
            channels,
        } = shape;
        if channels == 1 {
            let [a, b] = &mut self.channels;
            for (a, b) in a.energy.iter_mut().zip(&b.energy) {
                *a = a.max(*b);
            }
        }
        let total = bytes * 8;
        let mut tell = dec.tell();
        let silence = tell >= total || (tell == 1 && dec.bit_logp(false, 15));
        if silence {
            dec.skip_to_end();
            tell = total;
        }
        let mut comb = Comb::default();
        if start == 0 && tell + 16 <= total {
            if dec.bit_logp(false, 1) {
                let octave = dec.uint(0, 6);
                comb.period = ((16 << octave) + dec.bits(0, 4 + octave) - 1) as usize;
                let gain = dec.bits(0, 3);
                if dec.tell() + 2 <= total {
                    comb.taps = dec.icdf(&[2, 1, 0], 2) as usize;
                }
                comb.gain = 0.09375 * (gain + 1) as f32;
            }
            tell = dec.tell();
        }
        let transient = lm > 0 && tell + 3 <= total && dec.bit_logp(false, 3);
        let intra = dec.tell() + 3 <= total && dec.bit_logp(false, 3);
        self.coarse_energy(dec, shape, intra, lm);
        let tf = time_resolution(dec, start, end, transient, lm);
        let mut spread = 2;
        if dec.tell() + 4 <= total {
            spread = dec.icdf(&[25, 23, 2, 0], 5);
        }
        let caps = bands::caps(lm, channels as i32);
        let mut boosts = [0; BANDS];
        let mut left = total << 3;
        let mut logp = 6;
        for i in start..end {
            let width = (channels as i32 * (EBANDS[i + 1] - EBANDS[i]) as i32) << lm;
            let quanta = (width << 3).min(width.max(6 << 3));
            let mut p = logp;
            while dec.tell_frac() + (p << 3) < left && boosts[i] < caps[i] {
                if !dec.bit_logp(false, p as u32) {
                    break;
                }
                boosts[i] += quanta;
                left -= quanta;
                p = 1;
            }
            if boosts[i] > 0 {
                logp = (logp - 1).max(2);
            }
        }
        let mut trim = 5;
        if dec.tell_frac() + (6 << 3) <= left {
            trim = dec.icdf(&[126, 124, 119, 109, 87, 41, 19, 9, 4, 2, 0], 7);
        }
        let mut bits = (total << 3) - dec.tell_frac() - 1;
        let mut reserved = 0;
        if transient && lm >= 2 && bits >= (lm as i32 + 2) << 3 {
            reserved = 1 << 3;
        }
        bits -= reserved;
        let alloc = bands::allocate(
            &Budget {
                start,
                end,
                boosts: &boosts,
                caps: &caps,
                trim,
                total: bits,
                channels: channels as i32,
                lm,
                intensity: 0,
                dual_stereo: false,
            },
            dec,
        );
        for i in start..end {
            let fine = alloc.fine[i];
            if fine > 0 {
                for c in &mut self.channels[..channels] {
                    let q = dec.bits(0, fine as u32) as f32;
                    c.energy[i] += (q + 0.5) / (1 << fine) as f32 - 0.5;
                }
            }
        }
        for c in &mut self.channels[..self.outputs] {
            c.mem.copy_within(n..HISTORY + OVERLAP / 2, 0);
        }
        let mut x = std::mem::take(&mut self.x);
        x.clear();
        x.resize(channels * n, 0.0);
        let frame = Frame {
            start,
            end,
            lm,
            transient,
            spread,
            tf: &tf,
            alloc: &alloc,
            total: (total << 3) - reserved,
            energy: &[],
        };
        let masks = bands::quant_all(&frame, &mut x, channels, dec, &mut self.seed);
        let anti_collapse = reserved > 0 && dec.bits(0, 1) != 0;
        self.last_energy_bits(dec, shape, &alloc, total);
        if anti_collapse {
            self.anti_collapse(&mut x, &masks, shape, lm, &alloc);
        }
        if silence {
            for c in &mut self.channels[..channels] {
                c.energy = [SILENT; BANDS];
            }
            x.fill(0.0);
        }
        self.synthesize(&x, n, shape, channels, transient, lm);
        self.x = x;

        for c in &mut self.channels[..self.outputs] {
            let out = HISTORY - n;
            comb_filter(&mut c.mem, out, SHORT, self.comb_old, self.comb);
            if lm != 0 {
                comb_filter(&mut c.mem, out + SHORT, n - SHORT, self.comb, comb);
            }
        }
        self.comb_old = if lm != 0 { comb } else { self.comb };
        self.comb = comb;

        if channels == 1 {
            self.channels[1].energy = self.channels[0].energy;
        }
        let rise = (self.lost + (1 << lm)).min(160) as f32 * 0.001;
        for c in &mut self.channels {
            for i in 0..BANDS {
                if transient {
                    c.energy1[i] = c.energy1[i].min(c.energy[i]);
                } else {
                    c.energy2[i] = c.energy1[i];
                    c.energy1[i] = c.energy[i];
                }
                c.background[i] = (c.background[i] + rise).min(c.energy[i]);
                if !(start..end).contains(&i) {
                    c.energy[i] = 0.0;
                    c.energy1[i] = SILENT;
                    c.energy2[i] = SILENT;
                }
            }
        }
        self.seed = dec.rng;
        self.output(n, pcm);
        self.lost = 0;
        if dec.tell() > total {
            return Err(Error::Invalid("Opus frame too short"));
        }
        Ok(())
    }

    fn coarse_energy(&mut self, dec: &mut Decoder, shape: Shape, intra: bool, lm: usize) {
        let model = &E_PROB_MODEL[lm][intra as usize];
        let (coef, beta) = if intra {
            (0.0, BETA_INTRA)
        } else {
            (PREDICTION[lm], BETA[lm])
        };
        let budget = dec.len() as i32 * 8;
        let mut prev = [0.0f32; 2];
        for i in shape.start..shape.end {
            for (c, prev) in self.channels[..shape.channels].iter_mut().zip(&mut prev) {
                let left = budget - dec.tell();
                let q = if left >= 15 {
                    let p = 2 * i.min(20);
                    dec.laplace((model[p] as u32) << 7, (model[p + 1] as u32) << 6)
                } else if left >= 2 {
                    let q = dec.icdf(&[2, 1, 0], 2);
                    (q >> 1) ^ -(q & 1)
                } else if left >= 1 {
                    -(dec.bit_logp(false, 1) as i32)
                } else {
                    -1
                } as f32;
                c.energy[i] = coef * c.energy[i].max(-9.0) + *prev + q;
                *prev += q - beta * q;
            }
        }
    }

    /// Spend what is left on one more bit of energy here and there.
    fn last_energy_bits(
        &mut self,
        dec: &mut Decoder,
        shape: Shape,
        alloc: &Allocation,
        total: i32,
    ) {
        let mut left = total - dec.tell();
        for priority in [false, true] {
            for i in shape.start..shape.end {
                if left < shape.channels as i32 {
                    return;
                }
                if alloc.fine[i] >= 8 || alloc.fine_priority[i] != priority {
                    continue;
                }
                for c in &mut self.channels[..shape.channels] {
                    let q = dec.bits(0, 1) as f32;
                    c.energy[i] += (q - 0.5) / (2 << alloc.fine[i]) as f32;
                    left -= 1;
                }
            }
        }
    }

    /// Fill short blocks that got no pulses with a little noise.
    fn anti_collapse(
        &mut self,
        x: &mut [f32],
        masks: &[[u8; 2]; BANDS],
        shape: Shape,
        lm: usize,
        alloc: &Allocation,
    ) {
        let n = x.len() / shape.channels;
        let mut seed = self.seed;
        for i in shape.start..shape.end {
            let width = (EBANDS[i + 1] - EBANDS[i]) as usize;
            let depth = (1 + alloc.pulses[i]) / width as i32 >> lm;
            let thresh = 0.5 * (-0.125 * depth as f32).exp2();
            let scale = 1.0 / ((width << lm) as f32).sqrt();
            for c in 0..shape.channels {
                let ch = &self.channels[c];
                let (mut e1, mut e2) = (ch.energy1[i], ch.energy2[i]);
                if shape.channels == 1 {
                    e1 = e1.max(self.channels[1].energy1[i]);
                    e2 = e2.max(self.channels[1].energy2[i]);
                }
                let drop = (ch.energy[i] - e1.min(e2)).max(0.0);
                let mut r = 2.0 * (-drop).exp2();
                if lm == 3 {
                    r *= std::f32::consts::SQRT_2;
                }
                let r = r.min(thresh) * scale;
                let from = c * n + ((EBANDS[i] as usize) << lm);
                let band = &mut x[from..from + (width << lm)];
                let mut filled = false;
                for k in 0..1 << lm {
                    if masks[i][c] & 1 << k == 0 {
                        for j in 0..width {
                            seed = bands::lcg_rand(seed);
                            band[(j << lm) + k] = if seed & 0x8000 != 0 { r } else { -r };
                        }
                        filled = true;
                    }
                }
                if filled {
                    bands::renormalise(band, 1.0);
                }
            }
        }
    }

    /// Shapes and energies back into time, at the end of each `mem`.
    fn synthesize(
        &mut self,
        x: &[f32],
        n: usize,
        shape: Shape,
        coded: usize,
        transient: bool,
        lm: usize,
    ) {
        let blocks = if transient { 1 << lm } else { 1 };
        let len = n / blocks;
        let mut freq = [vec![0.0f32; n], Vec::new()];
        if coded == 2 {
            freq[1] = vec![0.0f32; n];
        }
        for (c, freq) in freq[..coded].iter_mut().enumerate() {
            for i in shape.start..shape.end {
                let g = (self.channels[c].energy[i] + E_MEANS[i]).min(32.0).exp2();
                let band = (EBANDS[i] as usize) << lm..(EBANDS[i + 1] as usize) << lm;
                for (f, x) in freq[band.clone()].iter_mut().zip(&x[c * n..][band]) {
                    *f = g * x;
                }
            }
        }
        if coded == 2 && self.outputs == 1 {
            let [a, b] = &mut freq;
            for (a, b) in a.iter_mut().zip(b) {
                *a = 0.5 * (*a + *b);
            }
        }
        let imdct = &mut self.imdct[if transient { 0 } else { lm }];
        self.time.resize(len, 0.0);
        for (c, ch) in self.channels[..self.outputs].iter_mut().enumerate() {
            let freq = &freq[c.min(coded - 1)];
            for b in 0..blocks {
                imdct.dct4(|k| freq[k * blocks + b], &mut self.time);
                let out = &mut ch.mem[HISTORY - n + b * len..];
                // The DCT-IV holds the block back to front, and negated.
                for (o, t) in out[OVERLAP / 2..].iter_mut().zip(self.time.iter().rev()) {
                    *o = -*t;
                }
                for i in 0..OVERLAP / 2 {
                    let j = OVERLAP - 1 - i;
                    let (old, new) = (out[i], out[j]);
                    let (w1, w2) = (WINDOW[i], WINDOW[j]);
                    out[i] = w2 * old - w1 * new;
                    out[j] = w1 * old + w2 * new;
                }
            }
        }
    }

    fn output(&mut self, n: usize, pcm: &mut [f32]) {
        for (c, ch) in self.channels[..self.outputs].iter_mut().enumerate() {
            let mut m = ch.deemphasis;
            let from = &ch.mem[HISTORY - n..HISTORY];
            for (p, x) in pcm[c..].iter_mut().step_by(self.outputs).zip(from) {
                let t = x + m;
                // Keep a broken stream from blowing up, and denormals out.
                m = if t.abs() < 1e-15 {
                    0.0
                } else {
                    0.850_006_1 * t.clamp(-1e9, 1e9)
                };
                *p = t / 32768.0;
            }
            ch.deemphasis = m;
        }
    }
}

/// Whether each band trades frequency for time resolution, and how much.
fn time_resolution(
    dec: &mut Decoder,
    start: usize,
    end: usize,
    transient: bool,
    lm: usize,
) -> [i32; BANDS] {
    let mut budget = dec.len() as i32 * 8;
    let mut logp = if transient { 2 } else { 4 };
    let select = lm > 0 && dec.tell() + logp < budget;
    budget -= select as i32;
    let mut tf = [0; BANDS];
    let (mut now, mut changed) = (false, false);
    for tf in &mut tf[start..end] {
        if dec.tell() + logp <= budget {
            now ^= dec.bit_logp(false, logp as u32);
            changed |= now;
        }
        *tf = now as i32;
        logp = if transient { 4 } else { 5 };
    }
    let row = &TF_SELECT[lm][4 * transient as usize..];
    let which =
        select && row[changed as usize] != row[2 + changed as usize] && dec.bit_logp(false, 1);
    for tf in &mut tf[start..end] {
        *tf = row[2 * which as usize + *tf as usize] as i32;
    }
    tf
}

/// Strengthen the pitch in `mem[at..at + n]`, fading from one filter to
/// another over the first samples.
fn comb_filter(mem: &mut [f32], at: usize, n: usize, old: Comb, new: Comb) {
    const GAINS: [[f32; 3]; 3] = [
        [0.306_640_63, 0.217_041_02, 0.129_638_67],
        [0.463_867_2, 0.268_066_4, 0.0],
        [0.799_804_7, 0.100_097_656, 0.0],
    ];
    if old.gain == 0.0 && new.gain == 0.0 {
        return;
    }
    let tap = |mem: &[f32], i: usize, c: Comb| {
        let g = GAINS[c.taps];
        let p = i - c.period.max(15);
        c.gain
            * (g[0] * mem[p] + g[1] * (mem[p + 1] + mem[p - 1]) + g[2] * (mem[p + 2] + mem[p - 2]))
    };
    let same = old.gain == new.gain && old.period == new.period && old.taps == new.taps;
    let fade = if same { 0 } else { OVERLAP.min(n) };
    for i in 0..fade {
        let f = WINDOW[i] * WINDOW[i];
        let p = at + i;
        mem[p] += (1.0 - f) * tap(mem, p, old) + f * tap(mem, p, new);
    }
    if new.gain != 0.0 {
        for p in at + fade..at + n {
            mem[p] += tap(mem, p, new);
        }
    }
}
