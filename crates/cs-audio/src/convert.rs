//! Sample rate, channel count and speed.

use crate::{CHANNELS, RATE};

/// Input samples each output sample is made of, per side.
const HALF: usize = 16;
/// Positions between two samples that have their own filter; between those
/// the filters are blended.
const PHASES: usize = 128;

/// Turns sound of any rate and channel count into stereo at [`RATE`].
pub struct Convert {
    channels: usize,
    rate: u32,
    stretch: Stretch,
    /// `PHASES + 1` filters of `2 * HALF` taps; empty if the rate fits.
    filters: Vec<[f32; 2 * HALF]>,
    /// Stereo input not used up yet.
    input: Vec<[f32; 2]>,
    /// Where in `input` the next output sample is.
    at: f64,
    out: Vec<f32>,
}

impl Convert {
    /// `rate` frames a second of `channels` samples, in the usual order
    /// (left, right, centre, low, back, side).
    pub fn new(rate: u32, channels: usize) -> Convert {
        let rate = rate.clamp(1_000, 1_000_000);
        let mut c = Convert {
            channels: channels.max(1),
            rate,
            stretch: Stretch::new(),
            filters: Vec::new(),
            input: Vec::new(),
            at: 0.0,
            out: Vec::new(),
        };
        if rate != RATE {
            c.filters = filters(rate);
        }
        c.reset();
        c
    }

    /// 2 is twice as fast. The pitch stays.
    pub fn set_speed(&mut self, speed: f64) {
        self.stretch.speed = speed.clamp(0.0625, 16.0);
    }

    /// Forget the past (after a seek).
    pub fn reset(&mut self) {
        self.input.clear();
        // the filter starts centred on the first sample
        self.input.resize(HALF - 1, [0.0; 2]);
        self.at = 0.0;
        self.stretch.reset();
    }

    /// Convert interleaved samples, appending stereo ones to `out`. A few
    /// are kept back until the next call.
    pub fn process(&mut self, pcm: &[f32], out: &mut Vec<f32>) {
        let frames = pcm.chunks_exact(self.channels);
        if self.rate == RATE {
            self.out.clear();
            self.out.extend(frames.flat_map(stereo));
        } else {
            self.input.extend(frames.map(stereo));
            self.resample();
        }
        self.stretch.process(&self.out, out);
    }

    fn resample(&mut self) {
        self.out.clear();
        let step = self.rate as f64 / RATE as f64;
        while self.at as usize + 2 * HALF <= self.input.len() {
            let i = self.at as usize;
            let phase = (self.at - i as f64) * PHASES as f64;
            let (p, t) = (phase as usize, phase.fract() as f32);
            let (a, b) = (&self.filters[p], &self.filters[p + 1]);
            let mut sum = [0f32; 2];
            for ((s, a), b) in self.input[i..i + 2 * HALF].iter().zip(a).zip(b) {
                let w = a + (b - a) * t;
                sum[0] += s[0] * w;
                sum[1] += s[1] * w;
            }
            self.out.extend(sum);
            self.at += step;
        }
        let used = (self.at as usize).min(self.input.len());
        self.input.drain(..used);
        self.at -= used as f64;
    }
}

/// Mix a frame down to two channels, as Web Audio does.
fn stereo(f: &[f32]) -> [f32; 2] {
    const S: f32 = std::f32::consts::FRAC_1_SQRT_2;
    match *f {
        [m] => [m, m],
        [l, r] => [l, r],
        [l, r, c] => [l + S * c, r + S * c],
        [l, r, bl, br] => [0.5 * (l + bl), 0.5 * (r + br)],
        [l, r, c, bl, br] | [l, r, c, _, bl, br] => [l + S * (c + bl), r + S * (c + br)],
        [l, r, c, _, b, sl, sr] => [l + S * (c + sl) + 0.5 * b, r + S * (c + sr) + 0.5 * b],
        [l, r, c, _, bl, br, sl, sr] => [l + S * (c + bl + sl), r + S * (c + br + sr)],
        _ => [0.0; 2],
    }
}

/// A windowed sinc for every position between two samples.
fn filters(rate: u32) -> Vec<[f32; 2 * HALF]> {
    use std::f64::consts::PI;
    // the lower of the two rates sets how high the sound may go
    let cut = (RATE as f64 / rate as f64).min(1.0) * 0.96;
    (0..=PHASES)
        .map(|p| {
            let mut taps = [0f64; 2 * HALF];
            for (i, t) in taps.iter_mut().enumerate() {
                let x = i as f64 - (HALF - 1) as f64 - p as f64 / PHASES as f64;
                let sinc = if x == 0.0 {
                    1.0
                } else {
                    (PI * x * cut).sin() / (PI * x * cut)
                };
                // Blackman-Harris
                let w = (x / HALF as f64 + 1.0) * PI;
                let window = 0.35875 - 0.48829 * w.cos() + 0.14128 * (2.0 * w).cos()
                    - 0.01168 * (3.0 * w).cos();
                *t = if x.abs() < HALF as f64 {
                    sinc * window
                } else {
                    0.0
                };
            }
            let sum: f64 = taps.iter().sum();
            taps.map(|t| (t / sum) as f32)
        })
        .collect()
}

/// Changes the speed but not the pitch: overlapping pieces are laid closer
/// together or further apart, each moved a little to where it fits best
/// (WSOLA).
struct Stretch {
    speed: f64,
    input: Vec<[f32; 2]>,
    /// Where in `input` the next piece would ideally start.
    at: f64,
    /// The second half of the last piece, faded out; empty at the start.
    tail: Vec<[f32; 2]>,
}

/// Half a piece: 10 ms.
const HOP: usize = RATE as usize / 100;
/// How far a piece may move.
const SEEK: usize = RATE as usize / 100;

impl Stretch {
    fn new() -> Stretch {
        Stretch {
            speed: 1.0,
            input: Vec::new(),
            at: 0.0,
            tail: Vec::new(),
        }
    }

    fn reset(&mut self) {
        self.input.clear();
        self.at = 0.0;
        self.tail.clear();
    }

    fn process(&mut self, pcm: &[f32], out: &mut Vec<f32>) {
        if self.speed == 1.0 && self.tail.is_empty() {
            out.extend_from_slice(pcm);
            return;
        }
        self.input
            .extend(pcm.chunks_exact(CHANNELS).map(|f| [f[0], f[1]]));
        while self.at as usize + 2 * HOP + SEEK <= self.input.len() {
            let ideal = self.at as usize;
            let start = if self.tail.is_empty() {
                ideal
            } else {
                ideal + self.best_offset(ideal)
            };
            for i in 0..HOP {
                let s = self.input[start + i];
                let up = i as f32 / HOP as f32;
                let old = self.tail.get(i).copied();
                for c in 0..2 {
                    out.push(match old {
                        Some(t) => s[c] * up + t[c] * (1.0 - up),
                        None => s[c],
                    });
                }
            }
            self.tail.clear();
            self.tail
                .extend_from_slice(&self.input[start + HOP..start + 2 * HOP]);
            self.at += HOP as f64 * self.speed;
        }
        let used = (self.at as usize).min(self.input.len());
        self.input.drain(..used);
        self.at -= used as f64;
    }

    /// Where near `from` the sound goes on most like the tail does.
    fn best_offset(&self, from: usize) -> usize {
        let score = |o: usize, step: usize| {
            let (mut dot, mut energy) = (0f32, 1e-9f32);
            let s = &self.input[from + o..];
            for i in (0..HOP).step_by(step) {
                let (a, b) = (s[i], self.tail[i]);
                let (a, b) = (a[0] + a[1], b[0] + b[1]);
                dot += a * b;
                energy += a * a;
            }
            dot / energy.sqrt()
        };
        let best = |range: &mut dyn Iterator<Item = usize>, step| {
            let mut best = (f32::MIN, 0);
            for o in range {
                let s = score(o, step);
                if s > best.0 {
                    best = (s, o);
                }
            }
            best.1
        };
        // roughly, then exactly
        let near = best(&mut (0..SEEK).step_by(8), 4);
        best(&mut (near.saturating_sub(7)..(near + 8).min(SEEK)), 2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(hz: f64, rate: u32, frames: usize) -> Vec<f32> {
        let w = 2.0 * std::f64::consts::PI * hz / rate as f64;
        (0..frames)
            .map(|i| ((i as f64 * w).sin() * 0.5) as f32)
            .collect()
    }

    #[test]
    fn resampling_keeps_a_tone() {
        for rate in [8_000, 22_050, 44_100, 96_000] {
            let mut c = Convert::new(rate, 1);
            let mut out = Vec::new();
            for part in sine(1000.0, rate, rate as usize / 2).chunks(777) {
                c.process(part, &mut out);
            }
            let want = sine(1000.0, RATE, out.len() / 2);
            assert!((out.len() / 2).abs_diff(RATE as usize / 2) < 200, "{rate}");
            let mut worst = 0f32;
            for (i, w) in want.iter().enumerate().skip(200) {
                assert_eq!(out[2 * i], out[2 * i + 1]);
                worst = worst.max((out[2 * i] - w).abs());
            }
            assert!(worst < 2e-3, "{rate}: off by {worst}");
        }
    }

    #[test]
    fn what_does_not_fit_is_removed() {
        // 30 kHz cannot be heard at 48 kHz, and must not fold down
        let mut c = Convert::new(96_000, 1);
        let mut out = Vec::new();
        c.process(&sine(30_000.0, 96_000, 9_600), &mut out);
        let loudest = out[400..].iter().fold(0f32, |m, s| m.max(s.abs()));
        assert!(loudest < 0.01, "{loudest}");
    }

    #[test]
    fn speed_changes_the_length_but_not_the_pitch() {
        for speed in [0.5, 1.5, 2.0] {
            let mut c = Convert::new(RATE, 1);
            c.set_speed(speed);
            let mut out = Vec::new();
            for part in sine(440.0, RATE, RATE as usize).chunks(960) {
                c.process(part, &mut out);
            }
            let left: Vec<f32> = out.chunks(2).map(|f| f[0]).collect();
            let seconds = left.len() as f64 / RATE as f64;
            assert!((seconds - 1.0 / speed).abs() < 0.07, "{speed}: {seconds} s");
            let ups = left.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0);
            let hz = ups.count() as f64 / seconds;
            assert!((hz - 440.0).abs() < 8.0, "{speed}: {hz} Hz");
        }
    }

    #[test]
    fn surround_keeps_every_channel() {
        let mut c = Convert::new(RATE, 6);
        let mut out = Vec::new();
        c.process(&[0.1, 0.2, 0.3, 0.9, 0.05, 0.06], &mut out);
        let s = std::f32::consts::FRAC_1_SQRT_2;
        assert!((out[0] - (0.1 + s * 0.35)).abs() < 1e-6);
        assert!((out[1] - (0.2 + s * 0.36)).abs() < 1e-6);
    }
}
