//! Fast transforms for Vorbis and Opus: a mixed-radix complex FFT and the
//! inverse MDCT built on it.

use std::f64::consts::PI;

/// A complex number.
pub(super) type C = [f32; 2];

fn mul(a: C, b: C) -> C {
    [a[0] * b[0] - a[1] * b[1], a[0] * b[1] + a[1] * b[0]]
}
fn add(a: C, b: C) -> C {
    [a[0] + b[0], a[1] + b[1]]
}
fn sub(a: C, b: C) -> C {
    [a[0] - b[0], a[1] - b[1]]
}
fn turn(angle: f64) -> C {
    [angle.cos() as f32, angle.sin() as f32]
}

/// Forward FFT of a size made of 2, 3 and 5 (Stockham's self-sorting form).
struct Fft {
    n: usize,
    radices: Vec<usize>,
    twiddles: Vec<C>,
}

impl Fft {
    fn new(n: usize) -> Fft {
        let mut radices = Vec::new();
        let mut left = n;
        for r in [4, 2, 3, 5] {
            while left % r == 0 {
                radices.push(r);
                left /= r;
            }
        }
        assert_eq!(left, 1, "FFT size");
        let mut twiddles = Vec::new();
        let mut len = n;
        for &r in &radices {
            let m = len / r;
            for p in 0..m {
                for k in 1..r {
                    twiddles.push(turn(-2.0 * PI * (p * k) as f64 / len as f64));
                }
            }
            len = m;
        }
        Fft {
            n,
            radices,
            twiddles,
        }
    }

    /// Transforms `x`, using `y` as scratch.
    fn run(&self, x: &mut Vec<C>, y: &mut Vec<C>) {
        y.resize(self.n, [0.0; 2]);
        let mut stride = 1;
        let mut len = self.n;
        let mut tw = &self.twiddles[..];
        for &r in &self.radices {
            let m = len / r;
            for p in 0..m {
                let w = &tw[p * (r - 1)..(p + 1) * (r - 1)];
                for q in 0..stride {
                    let at = |k: usize| x[q + stride * (p + m * k)];
                    let to = |k: usize| q + stride * (r * p + k);
                    match r {
                        2 => {
                            let (a, b) = (at(0), at(1));
                            y[to(0)] = add(a, b);
                            y[to(1)] = mul(sub(a, b), w[0]);
                        }
                        4 => {
                            let (a, b, c, d) = (at(0), at(1), at(2), at(3));
                            let (s, t) = (add(a, c), sub(a, c));
                            let (u, v) = (add(b, d), sub(b, d));
                            let v = [v[1], -v[0]]; // times -i
                            y[to(0)] = add(s, u);
                            y[to(1)] = mul(add(t, v), w[0]);
                            y[to(2)] = mul(sub(s, u), w[1]);
                            y[to(3)] = mul(sub(t, v), w[2]);
                        }
                        3 => {
                            const S: f32 = 0.866_025_4;
                            let (a, b, c) = (at(0), at(1), at(2));
                            let s = add(b, c);
                            let d = sub(b, c);
                            let m = [a[0] - 0.5 * s[0], a[1] - 0.5 * s[1]];
                            let j = [S * d[1], -S * d[0]];
                            y[to(0)] = add(a, s);
                            y[to(1)] = mul(add(m, j), w[0]);
                            y[to(2)] = mul(sub(m, j), w[1]);
                        }
                        _ => {
                            const C1: f32 = 0.309_017;
                            const C2: f32 = -0.809_017;
                            const S1: f32 = 0.951_056_54;
                            const S2: f32 = 0.587_785_24;
                            let (a, b, c, d, e) = (at(0), at(1), at(2), at(3), at(4));
                            let (p1, m1) = (add(b, e), sub(b, e));
                            let (p2, m2) = (add(c, d), sub(c, d));
                            let re = |x: f32, y: f32| {
                                [a[0] + x * p1[0] + y * p2[0], a[1] + x * p1[1] + y * p2[1]]
                            };
                            let im =
                                |x: f32, y: f32| [x * m1[1] + y * m2[1], -(x * m1[0] + y * m2[0])];
                            let (r1, i1) = (re(C1, C2), im(S1, S2));
                            let (r2, i2) = (re(C2, C1), im(S2, -S1));
                            y[to(0)] = add(a, add(p1, p2));
                            y[to(1)] = mul(add(r1, i1), w[0]);
                            y[to(2)] = mul(add(r2, i2), w[1]);
                            y[to(3)] = mul(sub(r2, i2), w[2]);
                            y[to(4)] = mul(sub(r1, i1), w[3]);
                        }
                    }
                }
            }
            tw = &tw[m * (r - 1)..];
            std::mem::swap(x, y);
            stride *= r;
            len = m;
        }
    }
}

/// Inverse MDCT of `m` coefficients, unscaled:
/// `y[n] = Σ x[k] cos(π/m (n + 1/2 + m/2)(k + 1/2))`.
pub(super) struct Imdct {
    m: usize,
    fft: Fft,
    twiddles: Vec<C>,
    a: Vec<C>,
    b: Vec<C>,
}

impl Imdct {
    pub fn new(m: usize) -> Imdct {
        Imdct {
            m,
            fft: Fft::new(m / 2),
            twiddles: (0..m / 2)
                .map(|n| turn(-PI * (8 * n + 1) as f64 / (8 * m) as f64))
                .collect(),
            a: Vec::new(),
            b: Vec::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.m
    }

    /// The DCT-IV of `x(0), x(1), …`, which holds everything the inverse
    /// MDCT does: its output is `c[m/2..]`, then `-c` reversed, then
    /// `-c[..m/2]`.
    pub fn dct4(&mut self, x: impl Fn(usize) -> f32, c: &mut [f32]) {
        let m = self.m;
        self.a.clear();
        self.a.extend(
            self.twiddles
                .iter()
                .enumerate()
                .map(|(n, &w)| mul([x(2 * n), x(m - 1 - 2 * n)], w)),
        );
        self.fft.run(&mut self.a, &mut self.b);
        for (k, (&t, &w)) in self.a.iter().zip(&self.twiddles).enumerate() {
            let u = mul(t, w);
            c[2 * k] = u[0];
            c[m - 1 - 2 * k] = -u[1];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dct4_matches_its_definition() {
        for m in [8, 64, 120, 128, 240, 480, 960, 1024, 2048] {
            let x: Vec<f32> = (0..m).map(|i| ((i * 37 + 11) % 23) as f32 - 11.0).collect();
            let mut c = vec![0.0; m];
            Imdct::new(m).dct4(|i| x[i], &mut c);
            for (n, c) in c.iter().enumerate() {
                let want: f64 = (0..m)
                    .map(|k| {
                        let a = (2 * n + 1) as f64 * (2 * k + 1) as f64;
                        x[k] as f64 * (PI / m as f64 * a / 4.0).cos()
                    })
                    .sum();
                assert!((want as f32 - c).abs() < 0.01, "{m} {n}: {want} {c}");
            }
        }
    }
}
