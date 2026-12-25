//! Prediction out of the picture itself (section 7.11.2 of the
//! specification): from the pixels above and to the left of a block.

use super::block::*;

/// For sizes 4, 8, 16, 32 and 64, one after the other.
const SMOOTH_WEIGHTS: [u8; 124] = [
    255, 149, 85, 64, 255, 197, 146, 105, 73, 50, 37, 32, 255, 225, 196, 170, 145, 123, 102, 84,
    68, 54, 43, 33, 26, 20, 17, 16, 255, 240, 225, 210, 196, 182, 169, 157, 145, 133, 122, 111,
    101, 92, 83, 74, 66, 59, 52, 45, 39, 34, 29, 25, 21, 17, 14, 12, 10, 9, 8, 8, 255, 248, 240,
    233, 225, 218, 210, 203, 196, 189, 182, 176, 169, 163, 156, 150, 144, 138, 133, 127, 121, 116,
    111, 106, 101, 96, 91, 86, 82, 77, 73, 69, 65, 61, 57, 54, 50, 47, 44, 41, 38, 35, 32, 29, 27,
    25, 22, 20, 18, 16, 15, 13, 12, 10, 9, 8, 7, 6, 6, 5, 5, 4, 4, 4,
];

/// How far a line goes to the side, in 64ths, by its angle in steps of a
/// degree; those that cannot be are 0.
const SLOPES: [u16; 90] = [
    0, 0, 0, 1023, 0, 0, 547, 0, 0, 372, 0, 0, 0, 0, 273, 0, 0, 215, 0, 0, 178, 0, 0, 151, 0, 0,
    132, 0, 0, 116, 0, 0, 102, 0, 0, 0, 90, 0, 0, 80, 0, 0, 71, 0, 0, 64, 0, 0, 57, 0, 0, 51, 0, 0,
    45, 0, 0, 0, 40, 0, 0, 35, 0, 0, 31, 0, 0, 27, 0, 0, 23, 0, 0, 19, 0, 0, 15, 0, 0, 0, 0, 11, 0,
    0, 7, 0, 0, 3, 0, 0,
];

#[rustfmt::skip]
const FILTERS: [[[i8; 7]; 8]; 5] = [
    [
        [-6, 10, 0, 0, 0, 12, 0],
        [-5, 2, 10, 0, 0, 9, 0],
        [-3, 1, 1, 10, 0, 7, 0],
        [-3, 1, 1, 2, 10, 5, 0],
        [-4, 6, 0, 0, 0, 2, 12],
        [-3, 2, 6, 0, 0, 2, 9],
        [-3, 2, 2, 6, 0, 2, 7],
        [-3, 1, 2, 2, 6, 3, 5],
    ],
    [
        [-10, 16, 0, 0, 0, 10, 0],
        [-6, 0, 16, 0, 0, 6, 0],
        [-4, 0, 0, 16, 0, 4, 0],
        [-2, 0, 0, 0, 16, 2, 0],
        [-10, 16, 0, 0, 0, 0, 10],
        [-6, 0, 16, 0, 0, 0, 6],
        [-4, 0, 0, 16, 0, 0, 4],
        [-2, 0, 0, 0, 16, 0, 2],
    ],
    [
        [-8, 8, 0, 0, 0, 16, 0],
        [-8, 0, 8, 0, 0, 16, 0],
        [-8, 0, 0, 8, 0, 16, 0],
        [-8, 0, 0, 0, 8, 16, 0],
        [-4, 4, 0, 0, 0, 0, 16],
        [-4, 0, 4, 0, 0, 0, 16],
        [-4, 0, 0, 4, 0, 0, 16],
        [-4, 0, 0, 0, 4, 0, 16],
    ],
    [
        [-2, 8, 0, 0, 0, 10, 0],
        [-1, 3, 8, 0, 0, 6, 0],
        [-1, 2, 3, 8, 0, 4, 0],
        [0, 1, 2, 3, 8, 2, 0],
        [-1, 4, 0, 0, 0, 3, 10],
        [-1, 3, 4, 0, 0, 4, 6],
        [-1, 2, 3, 4, 0, 4, 4],
        [-1, 2, 2, 3, 4, 3, 3],
    ],
    [
        [-12, 14, 0, 0, 0, 14, 0],
        [-10, 0, 14, 0, 0, 12, 0],
        [-9, 0, 0, 14, 0, 11, 0],
        [-8, 0, 0, 0, 14, 10, 0],
        [-10, 12, 0, 0, 0, 0, 14],
        [-9, 1, 12, 0, 0, 0, 12],
        [-8, 0, 0, 12, 0, 1, 11],
        [-7, 0, 0, 1, 12, 1, 9],
    ],
];

const ANGLES: [i32; 9] = [0, 90, 180, 45, 135, 113, 157, 203, 67];

/// Where the first pixel is in [`Edges`].
pub const FIRST: usize = 16;

/// The pixels above and to the left, twice as many as the block has, with
/// the one at the corner before them.
pub struct Edges {
    pub above: [u16; 288],
    pub left: [u16; 288],
}

impl Default for Edges {
    fn default() -> Edges {
        Edges {
            above: [0; 288],
            left: [0; 288],
        }
    }
}

pub struct Ask {
    pub mode: u8,
    /// Steps of 3 degrees from the angle of the mode.
    pub angle: i32,
    pub recursive: Option<u8>,
    /// The edges may be filtered; `smooth` if a block near is so.
    pub filter: bool,
    pub smooth: bool,
    pub have_left: bool,
    pub have_above: bool,
    pub w: usize,
    pub h: usize,
    /// How much of the picture there is from here.
    pub rest: (usize, usize),
    pub depth: u32,
}

impl Ask {
    pub fn predict(&self, e: &mut Edges, out: &mut [u16], stride: usize) {
        let (w, h) = (self.w, self.h);
        let rows = out.chunks_mut(stride).take(h);
        if let Some(mode) = self.recursive {
            return self.recurse(e, out, stride, mode as usize);
        }
        if (V..=D67).contains(&self.mode) {
            return self.directional(e, out, stride);
        }
        let above: &[u16] = &e.above[FIRST..][..w];
        let left: &[u16] = &e.left[FIRST..][..h];
        let weights = |n: usize| &SMOOTH_WEIGHTS[n - 4..][..n];
        let (bottom, right) = (left[h - 1] as u32, above[w - 1] as u32);
        match self.mode {
            DC => {
                let sum = |v: &[u16]| v.iter().map(|&v| v as u32).sum::<u32>();
                let (w32, h32) = (w as u32, h as u32);
                let v = match (self.have_left, self.have_above) {
                    (true, true) => (sum(left) + sum(above) + ((w32 + h32) >> 1)) / (w32 + h32),
                    (true, false) => (sum(left) + (h32 >> 1)) / h32,
                    (false, true) => (sum(above) + (w32 >> 1)) / w32,
                    _ => 1 << (self.depth - 1),
                };
                rows.for_each(|r| r[..w].fill(v as u16));
            }
            SMOOTH => {
                for ((row, &l), &wy) in rows.zip(left).zip(weights(h)) {
                    let wy = wy as u32;
                    let base = (256 - wy) * bottom + 256;
                    for ((o, &a), &wx) in row.iter_mut().zip(above).zip(weights(w)) {
                        let wx = wx as u32;
                        let v = base + wy * a as u32 + wx * l as u32 + (256 - wx) * right;
                        *o = (v >> 9) as u16;
                    }
                }
            }
            SMOOTH_H => {
                for (row, &l) in rows.zip(left) {
                    for (o, &wx) in row.iter_mut().zip(weights(w)) {
                        let wx = wx as u32;
                        *o = ((wx * l as u32 + (256 - wx) * right + 128) >> 8) as u16;
                    }
                }
            }
            PAETH => {
                let c = e.above[FIRST - 1] as i32;
                for (row, &l) in rows.zip(left) {
                    let l = l as i32;
                    for (o, &a) in row.iter_mut().zip(above) {
                        let a = a as i32;
                        let (dl, da) = ((a - c).abs(), (l - c).abs());
                        let dc = (a + l - 2 * c).abs();
                        let v = if da <= dc { a } else { c };
                        *o = if dl <= da && dl <= dc { l } else { v } as u16;
                    }
                }
            }
            // vertically smooth
            _ => {
                for (row, &wy) in rows.zip(weights(h)) {
                    let wy = wy as u32;
                    for (o, &a) in row.iter_mut().zip(above) {
                        *o = ((wy * a as u32 + (256 - wy) * bottom + 128) >> 8) as u16;
                    }
                }
            }
        }
    }

    /// Blocks of 4x2 pixels, each from those before.
    fn recurse(&self, e: &Edges, out: &mut [u16], stride: usize, mode: usize) {
        let top = (1 << self.depth) - 1;
        let taps = &FILTERS[mode.min(4)];
        for y in (0..self.h).step_by(2) {
            for x in (0..self.w).step_by(4) {
                let mut p = [0i32; 7];
                for (i, p) in p[..5].iter_mut().enumerate() {
                    *p = match (y, x + i) {
                        (0, i) => e.above[FIRST + i - 1],
                        (_, 0) => e.left[FIRST + y - 1],
                        (_, i) => out[(y - 1) * stride + i - 1],
                    } as i32;
                }
                for (i, p) in p[5..].iter_mut().enumerate() {
                    *p = match x {
                        0 => e.left[FIRST + y + i],
                        _ => out[(y + i) * stride + x - 1],
                    } as i32;
                }
                for (i, taps) in taps.iter().enumerate() {
                    let v: i32 = taps.iter().zip(p).map(|(&t, p)| t as i32 * p).sum();
                    // (rounded away from zero; below it does not matter)
                    out[(y + i / 4) * stride + x + i % 4] = ((v + 8) >> 4).clamp(0, top) as u16;
                }
            }
        }
    }

    fn directional(&self, e: &mut Edges, out: &mut [u16], stride: usize) {
        let (w, h) = (self.w, self.h);
        let angle = ANGLES[self.mode as usize] + self.angle * 3;
        if angle == 90 {
            for row in out.chunks_mut(stride).take(h) {
                row[..w].copy_from_slice(&e.above[FIRST..][..w]);
            }
            return;
        }
        if angle == 180 {
            for (row, &l) in out.chunks_mut(stride).zip(&e.left[FIRST..]).take(h) {
                row[..w].fill(l);
            }
            return;
        }
        let (mut up_above, mut up_left) = (0, 0);
        if self.filter {
            if angle > 90 && angle < 180 && w + h >= 24 {
                let corner = e.above[FIRST - 1] as u32;
                let s = (e.left[FIRST] as u32 + e.above[FIRST] as u32) * 5 + corner * 6;
                let v = ((s + 8) >> 4) as u16;
                (e.above[FIRST - 1], e.left[FIRST - 1]) = (v, v);
            }
            let more_above = if angle < 90 { h } else { 0 };
            let more_left = if angle > 180 { w } else { 0 };
            if self.have_above {
                let n = w.min(self.rest.0) + more_above + 1;
                filter_edge(&mut e.above[FIRST - 1..][..n], self.strength(angle - 90));
            }
            if self.have_left {
                let n = h.min(self.rest.1) + more_left + 1;
                filter_edge(&mut e.left[FIRST - 1..][..n], self.strength(angle - 180));
            }
            let doubled = |d: i32| {
                let most = if self.smooth { 8 } else { 16 };
                (1..40).contains(&d.abs()) && w + h <= most
            };
            if doubled(angle - 90) {
                up_above = 1;
                double_edge(&mut e.above, w + more_above, self.depth);
            }
            if doubled(angle - 180) {
                up_left = 1;
                double_edge(&mut e.left, h + more_left, self.depth);
            }
        }
        let slope = |a: i32| SLOPES[a.clamp(0, 89) as usize] as i32;
        let last = w + h - 1;
        if angle < 90 {
            let edge = &e.above[FIRST..];
            for (i, row) in out.chunks_mut(stride).take(h).enumerate() {
                let at = (i as i32 + 1) * slope(angle);
                along(edge, at, up_above, last, &mut row[..w]);
            }
        } else if angle > 180 {
            let edge = &e.left[FIRST..];
            let mut col = [0; 64];
            for j in 0..w {
                let at = (j as i32 + 1) * slope(270 - angle);
                along(edge, at, up_left, last, &mut col[..h]);
                for (row, &v) in out.chunks_mut(stride).zip(&col[..h]) {
                    row[j] = v;
                }
            }
        } else {
            let (dx, dy) = (slope(180 - angle), slope(angle - 90));
            let pick = |edge: &[u16; 288], at: i32, up: u32| {
                let i = (FIRST as i32 + (at >> (6 - up))) as usize;
                let part = ((at << up) >> 1 & 31) as u32;
                let v = edge[i] as u32 * (32 - part) + edge[i + 1] as u32 * part;
                ((v + 16) >> 5) as u16
            };
            for (i, row) in out.chunks_mut(stride).take(h).enumerate() {
                let back = (i as i32 + 1) * dx;
                // the first pixel whose line meets the row above
                let first = ((back - 1) >> 6).clamp(0, w as i32) as usize;
                for (j, o) in row[..first].iter_mut().enumerate() {
                    let at = ((i as i32) << 6) - (j as i32 + 1) * dy;
                    *o = pick(&e.left, at, up_left);
                }
                if up_above == 0 && first < w {
                    let at = ((first as i32) << 6) - back;
                    let edge = &e.above[(FIRST as i32 + (at >> 6)) as usize..];
                    let part = (at >> 1 & 31) as u32;
                    let row = &mut row[first..w];
                    let n = row.len();
                    for ((o, &a), &b) in row.iter_mut().zip(&edge[..n]).zip(&edge[1..][..n]) {
                        *o = ((a as u32 * (32 - part) + b as u32 * part + 16) >> 5) as u16;
                    }
                } else {
                    for (j, o) in row[..w].iter_mut().enumerate().skip(first) {
                        *o = pick(&e.above, ((j as i32) << 6) - back, up_above);
                    }
                }
            }
        }
    }

    fn strength(&self, delta: i32) -> usize {
        let d = delta.abs();
        let steps: [i32; 3] = match (self.smooth, self.w + self.h) {
            (false, ..=8) => [56, 99, 99],
            (false, ..=16) => [40, 99, 99],
            (false, ..=24) => [8, 16, 32],
            (false, ..=32) => [0, 4, 32],
            (true, ..=8) => [40, 64, 99],
            (true, ..=16) => [20, 48, 99],
            (true, ..=24) => [4, 4, 4],
            _ => [0, 0, 0],
        };
        steps.iter().filter(|&&s| d >= s).count()
    }
}

/// One line of pixels that look at an edge, each one further than the last.
fn along(edge: &[u16], at: i32, up: u32, last: usize, out: &mut [u16]) {
    let base = (at >> (6 - up)) as usize;
    let part = ((at << up) >> 1 & 31) as u32;
    let last = last << up;
    let mix = |a: u16, b: u16| ((a as u32 * (32 - part) + b as u32 * part + 16) >> 5) as u16;
    // those before the end of the edge
    let n = last.saturating_sub(base).div_ceil(1 << up).min(out.len());
    let (near, far) = out.split_at_mut(n);
    if up == 0 && n > 0 {
        let edge = &edge[base..][..n + 1];
        for ((o, &a), &b) in near.iter_mut().zip(edge).zip(&edge[1..]) {
            *o = mix(a, b);
        }
    } else {
        for (j, o) in near.iter_mut().enumerate() {
            *o = mix(edge[base + 2 * j], edge[base + 2 * j + 1]);
        }
    }
    far.fill(edge[last]);
}

/// Smooth an edge except for its first pixel.
fn filter_edge(edge: &mut [u16], strength: usize) {
    if strength == 0 {
        return;
    }
    let [a, b, c] = [[0, 4, 8], [0, 5, 6], [2, 4, 4]][strength - 1];
    let mut old = [0u32; 160];
    let n = edge.len();
    for (o, &e) in old[2..].iter_mut().zip(&*edge) {
        *o = e as u32;
    }
    (old[0], old[1]) = (old[2], old[2]);
    (old[n + 2], old[n + 3]) = (old[n + 1], old[n + 1]);
    for (e, o) in edge.iter_mut().zip(old.windows(5)).skip(1) {
        *e = ((a * (o[0] + o[4]) + b * (o[1] + o[3]) + c * o[2] + 8) >> 4) as u16;
    }
}

/// Put a pixel between each two of the first `n`.
fn double_edge(edge: &mut [u16; 288], n: usize, depth: u32) {
    let mut old = [0i32; 40];
    for (o, &e) in old[1..n + 2].iter_mut().zip(&edge[FIRST - 1..]) {
        *o = e as i32;
    }
    old[0] = old[1];
    old[n + 2] = old[n + 1];
    edge[FIRST - 2] = old[0] as u16;
    for i in 0..n {
        let s = 9 * (old[i + 1] + old[i + 2]) - old[i] - old[i + 3];
        edge[FIRST + 2 * i - 1] = ((s + 8) >> 4).clamp(0, (1 << depth) - 1) as u16;
        edge[FIRST + 2 * i] = old[i + 2] as u16;
    }
}
