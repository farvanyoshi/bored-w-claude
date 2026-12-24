//! Showing pictures: with 8 bits, and with the film grain that the encoder
//! took out (section 7.18 of the specification).

use super::header::Grain;
use super::tables::GAUSSIAN;
use super::Matrix;
use super::{Pic, Plane};
use crate::{Frame, Plane as Shown};

/// Pseudo-random numbers.
struct Random(u16);

impl Random {
    fn next(&mut self, bits: u32) -> usize {
        let r = self.0;
        let bit = (r ^ r >> 1 ^ r >> 3 ^ r >> 12) & 1;
        self.0 = r >> 1 | bit << 15;
        (self.0 >> (16 - bits)) as usize
    }
}

fn round(v: i32, bits: u32) -> i32 {
    (v + (1 << bits >> 1)) >> bits
}

/// The size of the noise that is made once and used all over a picture.
const NOISE: (usize, usize) = (82, 73);

/// Noise for each plane, with rows of 82.
fn noise(g: &Grain, pic: &Pic) -> [Vec<i32>; 3] {
    let depth = pic.depth;
    let half = 128 << (depth - 8);
    let clamp = |v: i32| v.clamp(-half, half - 1);
    let (stride, _) = NOISE;
    let lag = g.lag as isize;
    let mut all: [Vec<i32>; 3] = Default::default();
    for plane in 0..if pic.mono { 1 } else { 3 } {
        let (sx, sy) = sub(pic, plane);
        let (w, h) = (
            if sx == 1 { 44 } else { NOISE.0 },
            if sy == 1 { 38 } else { NOISE.1 },
        );
        let mut data = vec![0; stride * NOISE.1];
        if g.points[plane].is_empty() && !(plane > 0 && g.from_luma) {
            all[plane] = data;
            continue;
        }
        let mut random = Random(g.seed ^ [0, 0xb524, 0x49d8][plane]);
        for row in data.chunks_exact_mut(stride).take(h) {
            for v in &mut row[..w] {
                *v = round(
                    GAUSSIAN[random.next(11)] as i32 * 4,
                    12 - depth + g.scale_shift,
                );
            }
        }
        // each pixel depends on some before it
        let near = (-lag..=0).flat_map(|r| (-lag..=lag).map(move |c| (r, c)));
        let near = near.take_while(|&n| n != (0, 0));
        let near: Vec<_> = near.map(|(r, c)| r * stride as isize + c).collect();
        let coeffs = &g.coeffs[plane];
        for y in 3..h {
            for x in 3..w - 3 {
                let at = y * stride + x;
                let pairs = near.iter().zip(coeffs);
                let mut sum: i32 = pairs
                    .map(|(&n, c)| data[at.wrapping_add_signed(n)] * c)
                    .sum();
                if let Some(c) = coeffs.get(near.len()).filter(|_| plane > 0) {
                    let luma = (((y - 3) << sy) + 3) * stride + ((x - 3) << sx) + 3;
                    let rows = (0..=sy).flat_map(|i| (0..=sx).map(move |j| i * stride + j));
                    let luma: i32 = rows.map(|i| all[0][luma + i]).sum();
                    sum += round(luma, (sx + sy) as u32) * c;
                }
                data[at] = clamp(data[at] + round(sum, g.coeff_shift));
            }
        }
        all[plane] = data;
    }
    all
}

fn sub(pic: &Pic, plane: usize) -> (usize, usize) {
    match plane {
        0 => (0, 0),
        _ => (pic.sub.0 as usize, pic.sub.1 as usize),
    }
}

/// How much noise there is for each value of 8 bits, and one more.
fn scaling(points: &[(u8, u8)]) -> [i32; 257] {
    let mut all = [0; 257];
    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return all;
    };
    all[..first.0 as usize].fill(first.1 as i32);
    all[last.0 as usize..].fill(last.1 as i32);
    for p in points.windows(2) {
        let (from, to) = (p[0].0 as i32, p[1].0 as i32);
        let long = (to - from).max(1);
        let slope = (p[1].1 as i32 - p[0].1 as i32) * ((65536 + (long >> 1)) / long);
        for x in 0..long {
            let v = p[0].1 as i32 + ((x * slope + 32768) >> 16);
            all[(from + x) as usize] = v;
        }
    }
    all
}

/// Mix the end of one piece of noise with the start of the next.
fn blend(old: i32, new: i32, i: usize, sub: usize, half: i32) -> i32 {
    let (a, b) = match (sub, i) {
        (0, 0) => (27, 17),
        (0, _) => (17, 27),
        _ => (23, 22),
    };
    round(old * a + new * b, 5).clamp(-half, half - 1)
}

/// The noise of a stripe of 32 rows, and two more, of brightness.
fn stripe(g: &Grain, pic: &Pic, plane: usize, noise: &[i32], n: usize, out: &mut [i32]) {
    let (sx, sy) = sub(pic, plane);
    let half = 128 << (pic.depth - 8);
    let stride = out.len() / (34 >> sy);
    let w = (pic.width + sx) >> sx;
    let seeds = ((n * 37 + 178) & 255) << 8 | ((n * 173 + 105) & 255);
    let mut random = Random(g.seed ^ seeds as u16);
    for x in (0..pic.width.div_ceil(2)).step_by(16) {
        let v = random.next(8);
        let place = |v: usize, sub: usize| if sub == 1 { 6 + v } else { 9 + v * 2 };
        let (from_x, from_y) = (place(v >> 4, sx), place(v & 15, sy));
        let x = (x * 2) >> sx;
        for (i, row) in out.chunks_exact_mut(stride).enumerate() {
            let noise = &noise[(from_y + i) * NOISE.0 + from_x..][..34 >> sx];
            for (j, (o, &v)) in row[x..w.max(x)].iter_mut().zip(noise).enumerate() {
                *o = match g.overlap && x > 0 && j < 2 >> sx {
                    true => blend(*o, v, j, sx, half),
                    false => v,
                };
            }
        }
    }
}

/// Add noise to a plane.
fn add(g: &Grain, pic: &Pic, plane: usize, noise: &[i32], out: &mut Plane) {
    let points = match plane > 0 && g.from_luma {
        true => &g.points[0],
        false => &g.points[plane],
    };
    if points.is_empty() {
        return;
    }
    let scaling = scaling(points);
    let more = pic.depth - 8;
    let (sx, sy) = sub(pic, plane);
    let half = 128 << more;
    let top = (256 << more) - 1;
    let (low, high) = match (g.clip, plane, pic.matrix) {
        (false, ..) => (0, top),
        (_, 0, _) | (_, _, Matrix::Rgb) => (16 << more, 235 << more),
        _ => (16 << more, 240 << more),
    };
    let amount = |v: i32| {
        let (at, rest) = ((v >> more) as usize, v & ((1 << more) - 1));
        scaling[at] + round((scaling[at + 1] - scaling[at]) * rest, more)
    };
    let (w, tall) = (out.width, 34 >> sy);
    let mut now = vec![0; w * tall];
    let mut last = now.clone();
    for (y, row) in out.data.chunks_mut(out.stride).take(out.height).enumerate() {
        let i = y & ((32 >> sy) - 1);
        let n = y / (32 >> sy);
        if i == 0 {
            std::mem::swap(&mut now, &mut last);
            stripe(g, pic, plane, noise, n, &mut now);
        }
        let noise = &now[i * w..][..w];
        let end = match n > 0 && g.overlap && i < 2 >> sy {
            true => Some(&last[(i + (32 >> sy)) * w..][..w]),
            false => None,
        };
        let luma = &pic.planes[0];
        let luma_row = &luma.data[(y << sy).min(luma.height - 1) * luma.stride..][..luma.width];
        for x in 0..w {
            let own = row[x] as i32;
            let mut v = noise[x];
            if let Some(end) = end {
                v = blend(end[x], v, i, sy, half);
            }
            let by = if plane == 0 {
                own
            } else {
                let at = x << sx;
                let mut light = luma_row[at.min(luma.width - 1)] as i32;
                if sx == 1 {
                    light = (light + luma_row[(at + 1).min(luma.width - 1)] as i32 + 1) >> 1;
                }
                if g.from_luma {
                    light
                } else {
                    let (own_part, luma_part, offset) = g.mults[plane - 1];
                    let sum = light * luma_part + own * own_part;
                    ((sum >> 6) + (offset << more)).clamp(0, top)
                }
            };
            let v = own + round(amount(by) * v, g.scaling_shift);
            row[x] = v.clamp(low, high) as u16;
        }
    }
}

/// The picture as it is meant to be seen.
pub fn show(pic: &Pic, grain: Option<&Grain>) -> Frame {
    let planes = if pic.mono { 1 } else { 3 };
    let mut out: [Shown; 3] = Default::default();
    let noise = grain.map(|g| (g, noise(g, pic)));
    for (i, out) in out.iter_mut().enumerate() {
        let (sx, sy) = sub(pic, i);
        *out = Shown::new((pic.width + sx) >> sx, (pic.height + sy) >> sy);
        if i >= planes {
            out.data.fill(128);
            continue;
        }
        let mut with_noise = None;
        if let Some((g, noise)) = &noise {
            let mut p = pic.planes[i].clone();
            add(g, pic, i, &noise[i], &mut p);
            with_noise = Some(p);
        }
        let p = with_noise.as_ref().unwrap_or(&pic.planes[i]);
        let rows = out.data.chunks_exact_mut(out.stride);
        for (out, row) in rows.zip(p.data.chunks(p.stride)) {
            for (o, &v) in out.iter_mut().zip(row) {
                *o = match pic.depth {
                    8 => v as u8,
                    _ => ((v + 2) >> 2).min(255) as u8,
                };
            }
        }
    }
    Frame {
        width: pic.width,
        height: pic.height,
        planes: out,
        subsample: pic.sub,
        matrix: pic.matrix,
        full_range: pic.full_range,
    }
}
