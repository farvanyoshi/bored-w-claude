//! An Opus encoder for music and sound in general: the CELT layer alone, in
//! frames of 20 ms at the full bandwidth. No pitch filter, and no search
//! for the best way to split time and frequency, so it needs a little more
//! bits than libopus for the same quality.

use super::bands::{self, Budget, Frame, BANDS};
use super::celt::{BETA, BETA_INTRA, OVERLAP, PREDICTION, SHORT, SILENT};
use super::range::{Coder, Encoder};
use super::tables::*;
use crate::audio::mdct::Imdct;

/// Samples per channel in a packet.
const N: usize = 960;
/// `N` is `SHORT << LM`.
const LM: usize = 3;
type PerBand = [f32; BANDS];

struct Channel {
    /// The end of the last frame, then this one, with the treble raised.
    s: Vec<f32>,
    last: f32,
    /// What the decoder knows of the energies.
    energy: PerBand,
}

pub struct OpusEncoder {
    channels: Vec<Channel>,
    /// Bytes of a usual packet.
    bytes: usize,
    first: bool,
    long: Imdct,
    short: Imdct,
}

impl OpusEncoder {
    /// Samples per channel each packet takes, at 48 kHz.
    pub const FRAME: usize = N;
    /// Samples the decoder must drop at the start.
    pub const DELAY: usize = OVERLAP;

    /// For one or two channels.
    pub fn new(channels: usize, bits_per_second: u32) -> OpusEncoder {
        let channel = || Channel {
            s: vec![0.0; OVERLAP + N],
            last: 0.0,
            energy: [0.0; BANDS],
        };
        OpusEncoder {
            channels: (0..channels.clamp(1, 2)).map(|_| channel()).collect(),
            bytes: (bits_per_second as usize / 8 / 50).clamp(20, 1000),
            first: true,
            long: Imdct::new(N),
            short: Imdct::new(SHORT),
        }
    }

    /// The set-up data for a file (an `OpusHead`).
    pub fn head(&self) -> Vec<u8> {
        let mut h = b"OpusHead\x01".to_vec();
        h.push(self.channels.len() as u8);
        h.extend((Self::DELAY as u16).to_le_bytes());
        h.extend(48000u32.to_le_bytes());
        h.extend([0; 3]);
        h
    }

    /// Encode [`Self::FRAME`] samples of each channel, interleaved. What is
    /// missing is silence.
    pub fn encode(&mut self, pcm: &[f32]) -> Vec<u8> {
        let count = self.channels.len();
        let mut silent = true;
        for (c, ch) in self.channels.iter_mut().enumerate() {
            ch.s.copy_within(N.., 0);
            let input = pcm.iter().skip(c).step_by(count).copied();
            let input = input.chain(std::iter::repeat(0.0));
            for (s, x) in ch.s[OVERLAP..].iter_mut().zip(input) {
                let x = if x.is_finite() {
                    x.clamp(-2.0, 2.0) * 32768.0
                } else {
                    0.0
                };
                *s = x - 0.850_006_1 * ch.last;
                ch.last = x;
            }
            silent &= ch.s.iter().all(|s| s.abs() < 0.1);
        }
        let toc = 31 << 3 | ((count == 2) as u8) << 2;
        let mut packet = vec![toc];
        if silent {
            let mut e = Encoder::new(2);
            e.bit_logp(true, 15);
            packet.extend(e.finish());
            for c in &mut self.channels {
                c.energy = [SILENT; BANDS];
            }
            return packet;
        }
        let transient = self.channels.iter().any(|c| is_transient(&c.s));
        // a sudden sound needs more
        let bytes = self.bytes * if transient { 3 } else { 2 } / 2;
        packet.extend(self.frame(Encoder::new(bytes.min(1275)), transient));
        packet
    }

    fn frame(&mut self, mut e: Encoder, transient: bool) -> Vec<u8> {
        let count = self.channels.len();
        let total = e.len() as i32 * 8;

        // the spectrum, as energies and shapes
        let mut x = vec![0.0f32; count * N];
        let mut amplitude = vec![0.0f32; count * BANDS];
        let mut want = [[0.0f32; BANDS]; 2];
        for (c, x) in x.chunks_exact_mut(N).enumerate() {
            let s = &self.channels[c].s;
            if transient {
                for b in 0..1 << LM {
                    forward(&mut self.short, &s[b * SHORT..], |k, v| {
                        x[(k << LM) + b] = v
                    });
                }
            } else {
                forward(&mut self.long, s, |k, v| x[k] = v);
            }
            for i in 0..BANDS {
                let band = &mut x[(EBANDS[i] as usize) << LM..(EBANDS[i + 1] as usize) << LM];
                let a = (1e-27 + band.iter().map(|v| v * v).sum::<f32>()).sqrt();
                amplitude[c * BANDS + i] = a;
                want[c][i] = a.log2() - E_MEANS[i];
                bands::renormalise(band, 1.0);
            }
        }

        e.bit_logp(false, 15); // it isn't silent
        e.bit_logp(false, 1); // no pitch filter
        e.bit_logp(transient, 3);
        let intra = std::mem::take(&mut self.first);
        e.bit_logp(intra, 3);
        self.coarse_energy(&mut e, &want, intra);

        // short blocks stay as they are
        let mut logp = if transient { 2 } else { 4 };
        for i in 0..BANDS {
            e.bit_logp(transient && i == 0, logp);
            logp = if transient { 4 } else { 5 };
        }
        let row = &TF_SELECT[LM][4 * transient as usize..];
        if row[transient as usize] != row[2 + transient as usize] {
            e.bit_logp(false, 1);
        }
        let tf = [row[transient as usize] as i32; BANDS];
        const SPREAD: usize = 2;
        e.icdf(SPREAD, &[25, 23, 2, 0], 5);
        let caps = bands::caps(LM, count as i32);
        for cap in caps {
            // no band gets more than usual
            if e.tell_frac() + (6 << 3) < total << 3 && cap > 0 {
                e.bit_logp(false, 6);
            }
        }
        const TRIM: usize = 5;
        if e.tell_frac() + (6 << 3) <= total << 3 {
            e.icdf(TRIM, &[126, 124, 119, 109, 87, 41, 19, 9, 4, 2, 0], 7);
        }
        let mut bits = (total << 3) - e.tell_frac() - 1;
        let reserved = if transient && bits >= (LM as i32 + 2) << 3 {
            1 << 3
        } else {
            0
        };
        bits -= reserved;
        // At low rates the treble is the same on both sides.
        let intensity = match e.len() / count {
            ..50 => 12,
            50..80 => 16,
            80..110 => 19,
            _ => BANDS,
        };
        let alloc = bands::allocate(
            &Budget {
                start: 0,
                end: BANDS,
                boosts: &[0; BANDS],
                caps: &caps,
                trim: TRIM as i32,
                total: bits,
                channels: count as i32,
                lm: LM,
                intensity,
                dual_stereo: false,
            },
            &mut e,
        );
        for i in 0..BANDS {
            let fine = alloc.fine[i];
            if fine > 0 {
                for (ch, want) in self.channels.iter_mut().zip(&want) {
                    let steps = (1 << fine) as f32;
                    let q = (want[i] - ch.energy[i] + 0.5) * steps;
                    let q = q.floor().clamp(0.0, steps - 1.0);
                    e.bits(q as u32, fine as u32);
                    ch.energy[i] += (q + 0.5) / steps - 0.5;
                }
            }
        }
        let frame = Frame {
            start: 0,
            end: BANDS,
            lm: LM,
            transient,
            spread: SPREAD as i32,
            tf: &tf,
            alloc: &alloc,
            total: (total << 3) - reserved,
            energy: &amplitude,
        };
        bands::quant_all(&frame, &mut x, count, &mut e, &mut 0);
        if reserved > 0 {
            e.bits(1, 1);
        }
        let mut left = total - e.tell();
        for priority in [false, true] {
            for i in 0..BANDS {
                if left < count as i32 || alloc.fine[i] >= 8 || alloc.fine_priority[i] != priority {
                    continue;
                }
                for (ch, want) in self.channels.iter_mut().zip(&want) {
                    let q = want[i] >= ch.energy[i];
                    e.bits(q as u32, 1);
                    ch.energy[i] += (q as u32 as f32 - 0.5) / (2 << alloc.fine[i]) as f32;
                    left -= 1;
                }
            }
        }
        e.finish()
    }

    /// The counterpart of `Celt::coarse_energy`.
    fn coarse_energy(&mut self, e: &mut Encoder, want: &[PerBand; 2], intra: bool) {
        let model = &E_PROB_MODEL[LM][intra as usize];
        let (coef, beta) = if intra {
            (0.0, BETA_INTRA)
        } else {
            (PREDICTION[LM], BETA[LM])
        };
        let budget = e.len() as i32 * 8;
        let count = self.channels.len() as i32;
        let mut prev = [0.0f32; 2];
        for i in 0..BANDS {
            for (c, ch) in self.channels.iter_mut().enumerate() {
                let old = ch.energy[i].max(-9.0);
                let mut q = (want[c][i] - coef * old - prev[c]).round() as i32;
                // something must be left for the bands to come
                let left = budget - e.tell();
                let spare = left - 3 * count * (BANDS - i) as i32;
                if i > 0 && spare < 24 {
                    q = q.min(1);
                }
                if i > 0 && spare < 16 {
                    q = q.max(-1);
                }
                if left >= 15 {
                    let p = 2 * i.min(20);
                    q = e.laplace(q, (model[p] as u32) << 7, (model[p + 1] as u32) << 6);
                } else if left >= 2 {
                    q = q.clamp(-1, 1);
                    let s = [1, 0, 2][(q + 1) as usize];
                    e.icdf(s, &[2, 1, 0], 2);
                } else if left >= 1 {
                    q = q.clamp(-1, 0);
                    e.bit_logp(q < 0, 1);
                } else {
                    q = -1;
                }
                let q = q as f32;
                ch.energy[i] = coef * old + prev[c] + q;
                prev[c] += q - beta * q;
            }
        }
    }
}

/// The MDCT whose inverse is in `Celt::synthesize`, of the block that
/// starts at `s[0]` with the end of the one before.
fn forward(dct: &mut Imdct, s: &[f32], mut put: impl FnMut(usize, f32)) {
    let m = dct.len();
    let half = OVERLAP / 2;
    let mut u = vec![0.0f32; m];
    u[half..m - half].copy_from_slice(&s[OVERLAP..m]);
    let next = &s[m..m + OVERLAP];
    for i in 0..half {
        let j = OVERLAP - 1 - i;
        let (w1, w2) = (WINDOW[i], WINDOW[j]);
        u[half - 1 - i] = w2 * s[j] - w1 * s[i];
        u[m - half + i] = w2 * next[i] + w1 * next[j];
    }
    let mut x = vec![0.0f32; m];
    dct.dct4(|k| -u[m - 1 - k], &mut x);
    for (k, x) in x.iter().enumerate() {
        put(k, x * 2.0 / m as f32);
    }
}

/// Whether something loud begins inside this frame, which long blocks
/// would smear over all of it.
fn is_transient(s: &[f32]) -> bool {
    let mut before = f32::MAX;
    s.chunks_exact(SHORT / 2).any(|b| {
        let e = b.iter().map(|v| v * v).sum::<f32>() + 1e4;
        let sudden = e > 12.0 * before;
        // what was heard hides what follows for a while
        before = if before == f32::MAX {
            e
        } else {
            e.max(0.7 * before)
        };
        sudden
    })
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::*;
    use crate::audio::Decoder;

    /// Encode and decode; returns the packets' bytes and the sound, in time.
    fn there_and_back(channels: usize, rate: u32, pcm: &[f32]) -> (usize, Vec<f32>) {
        let mut enc = OpusEncoder::new(channels, rate);
        let mut dec = OpusDecoder::new(&enc.head(), channels as u32).unwrap();
        let (mut bytes, mut out) = (0, Vec::new());
        for frame in pcm.chunks(N * channels).chain([&[][..]]) {
            let p = enc.encode(frame);
            bytes += p.len();
            assert_eq!(duration(&p), N);
            dec.decode(&p, &mut out).unwrap();
        }
        out.drain(..OpusEncoder::DELAY * channels);
        out.truncate(pcm.len());
        (bytes, out)
    }

    fn snr(a: &[f32], b: &[f32]) -> f64 {
        let e: f64 = a.iter().map(|&a| (a as f64).powi(2)).sum();
        let d: f64 = a
            .iter()
            .zip(b)
            .map(|(&a, &b)| (a as f64 - b as f64).powi(2))
            .sum();
        10.0 * (e / d.max(1e-12)).log10()
    }

    fn chord(channels: usize, frames: usize) -> Vec<f32> {
        let mut out = Vec::new();
        for t in 0..frames {
            let t = t as f32 / 48000.0;
            for c in 0..channels {
                let tone = |hz: f32| (std::f32::consts::TAU * hz * t).sin();
                let v = tone(220.0) + tone(277.2 + 60.0 * c as f32) + 0.3 * tone(3520.0);
                out.push(0.2 * v);
            }
        }
        out
    }

    #[test]
    fn music_comes_back() {
        for (channels, rate, least) in [(1, 96_000, 25.0), (2, 160_000, 22.0), (2, 64_000, 10.0)] {
            let pcm = chord(channels, 48000);
            let (bytes, out) = there_and_back(channels, rate, &pcm);
            let got = snr(&pcm[9600..], &out[9600..]);
            assert!(got > least, "{channels} channels at {rate}: {got} dB");
            assert!(bytes * 8 < rate as usize * 11 / 10, "{bytes}");
        }
    }

    #[test]
    fn a_click_stays_short() {
        let mut pcm = vec![0.0f32; 48000];
        for i in 0..100 {
            pcm[20_000 + i] = if i % 7 < 3 { 0.7 } else { -0.7 };
        }
        let (_, out) = there_and_back(1, 96_000, &pcm);
        let loud = |r: std::ops::Range<usize>| out[r].iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(loud(20_000..20_100) > 0.4);
        assert!(loud(0..19_700) < 0.03, "{}", loud(0..19_700));
        assert!(loud(21_000..48_000) < 0.03, "{}", loud(21_000..48_000));
    }

    #[test]
    fn silence_and_nonsense() {
        let (bytes, out) = there_and_back(2, 128_000, &vec![0.0; 96_000]);
        assert!(bytes < 200);
        assert!(out.iter().all(|v| v.abs() < 1e-4));
        let mut odd = vec![f32::NAN; 5000];
        odd.extend([f32::INFINITY; 3000]);
        odd.extend((0..40_000).map(|i| if i % 2 == 0 { 9.0 } else { -9.0 }));
        for rate in [1000, 24_000, 510_000, u32::MAX] {
            there_and_back(2, rate, &odd);
            there_and_back(1, rate, &odd);
        }
    }
}
