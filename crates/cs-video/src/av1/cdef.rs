//! The CDEF filter (section 7.15 of the specification): it removes ringing
//! around edges, along the direction they have.

use super::header::Frame;
use super::{Info, Pic};

/// Outside the picture: so far from every pixel that no strength reaches it.
const OUTSIDE: i16 = 1 << 14;
const BORDER: usize = 2;

const DIRECTIONS: [[(isize, isize); 2]; 8] = [
    [(-1, 1), (-2, 2)],
    [(0, 1), (-1, 2)],
    [(0, 1), (0, 2)],
    [(0, 1), (1, 2)],
    [(1, 1), (2, 2)],
    [(1, 0), (2, 1)],
    [(1, 0), (2, 0)],
    [(1, 0), (2, -1)],
];

/// Direction and strength of the lines in 8 by 8 pixels.
fn direction(data: &[i16], stride: usize, depth: u32) -> (usize, i32) {
    #[inline(always)]
    fn add<const N: usize>(to: &mut [i16; 16], at: usize, v: [i16; N]) {
        for (to, v) in to[at..at + N].iter_mut().zip(v) {
            *to += v;
        }
    }
    let mut lines = [[0i16; 16]; 8];
    for (i, row) in data.chunks(stride).take(8).enumerate() {
        let row: [i16; 8] = std::array::from_fn(|j| (row[j] >> (depth - 8)) - 128);
        let back: [i16; 8] = std::array::from_fn(|j| row[7 - j]);
        let pairs: [i16; 4] = std::array::from_fn(|j| row[2 * j] + row[2 * j + 1]);
        let pairs_back: [i16; 4] = std::array::from_fn(|j| pairs[3 - j]);
        add(&mut lines[0], i, row);
        add(&mut lines[1], i, pairs);
        lines[2][i] = pairs.iter().sum();
        add(&mut lines[3], i, pairs_back);
        add(&mut lines[4], i, back);
        add(&mut lines[5], 3 - i / 2, row);
        add(&mut lines[6], 0, row);
        add(&mut lines[7], i / 2, row);
    }
    // 840 divided by how many pixels a line has
    const SHARES: [i32; 9] = [0, 840, 420, 280, 210, 168, 140, 120, 105];
    let square = |v: i16, n: usize| v as i32 * v as i32 * SHARES[n];
    let cost: [i32; 8] = std::array::from_fn(|d| {
        let l = &lines[d];
        match d {
            2 | 6 => (0..8).map(|i| square(l[i], 8)).sum(),
            0 | 4 => {
                let sides = |i: usize| square(l[i], i + 1) + square(l[14 - i], i + 1);
                (0..7).map(sides).sum::<i32>() + square(l[7], 8)
            }
            _ => {
                let sides = |j: usize| square(l[j], 2 * j + 2) + square(l[10 - j], 2 * j + 2);
                let whole = (3..8).map(|j| square(l[j], 8)).sum::<i32>();
                whole + (0..3).map(sides).sum::<i32>()
            }
        }
    });
    let mut best = 0;
    for d in 1..8 {
        if cost[d] > cost[best] {
            best = d;
        }
    }
    (best, (cost[best] - cost[(best + 4) & 7]) >> 10)
}

/// How a block is filtered.
struct Filter {
    primary: i32,
    secondary: i32,
    damping: u32,
    dir: usize,
    depth: u32,
}

/// 8 pixels: a row, or two rows of 4 in a plane half as wide.
#[inline(always)]
fn eight<const HALF: bool>(src: &[i16], stride: usize) -> [i16; 8] {
    let src = &src[..if HALF { stride + 4 } else { 8 }];
    std::array::from_fn(|i| match HALF {
        true if i > 3 => src[stride + i - 4],
        _ => src[i],
    })
}

impl Filter {
    /// `src` has the first pixel of the block at `at`.
    fn run<const HALF: bool>(
        &self,
        src: &[i16],
        at: usize,
        stride: usize,
        out: &mut [u16],
        out_stride: usize,
        rows: usize,
    ) {
        // (offset, strength, how it is damped, weight)
        let mut taps = [(0isize, 0i16, 0u32, 0i16); 12];
        let mut n = 0;
        let damp = |s: i32| self.damping.saturating_sub(s.max(1).ilog2());
        let mut add = |dir: usize, k: usize, strength: i32, weight: i16| {
            let (y, x) = DIRECTIONS[dir & 7][k];
            let off = y * stride as isize + x;
            for off in [off, -off] {
                taps[n] = (off, strength as i16, damp(strength), weight);
                n += 1;
            }
        };
        let odd = self.primary >> (self.depth - 8) & 1 == 1;
        for k in 0..2 {
            if self.primary > 0 {
                let weight = if odd { 3 } else { 4 - 2 * k as i16 };
                add(self.dir, k, self.primary, weight);
            }
            if self.secondary > 0 {
                add(self.dir + 2, k, self.secondary, 2 - k as i16);
                add(self.dir + 6, k, self.secondary, 2 - k as i16);
            }
        }
        for i in (0..rows).step_by(1 + HALF as usize) {
            let at = at + i * stride;
            let own = eight::<HALF>(&src[at..], stride);
            let (mut sum, mut low, mut high) = ([0i16; 8], own, own);
            for &(off, strength, damp, weight) in &taps[..n] {
                let near = eight::<HALF>(&src[at.wrapping_add_signed(off)..], stride);
                for j in 0..8 {
                    let d = near[j] - own[j];
                    let a = d.max(-d);
                    let v = a.min((strength - (a >> (damp & 15))).max(0));
                    let sign = d >> 15;
                    sum[j] += weight * ((v ^ sign) - sign);
                    low[j] = low[j].min(near[j]);
                    // (what is outside counts as 0)
                    high[j] = high[j].max(near[j] & ((near[j] >> 14) - 1));
                }
            }
            let done: [u16; 8] = std::array::from_fn(|j| {
                let v = own[j] + ((8 + sum[j] + (sum[j] >> 15)) >> 4);
                v.max(low[j]).min(high[j]) as u16
            });
            let out = &mut out[i * out_stride..];
            if HALF {
                out[..4].copy_from_slice(&done[..4]);
                out[out_stride..][..4].copy_from_slice(&done[4..]);
            } else {
                out[..8].copy_from_slice(&done);
            }
        }
    }
}

/// `copies` is memory for copies of the planes with a border.
pub fn picture(pic: &mut Pic, h: &Frame, info: &Info, chosen: &[i8], copies: &mut [Vec<i16>; 3]) {
    let used = &h.cdef[..1 << h.cdef_bits];
    if used.iter().all(|c| c.iter().all(|&s| s == (0, 0))) {
        return;
    }
    let (depth, sub, pixels) = (pic.depth, pic.sub, pic.width * pic.height);
    let planes = if pic.mono { 1 } else { 3 };
    let sub = |i: usize| if i > 0 { sub } else { (false, false) };
    // of a plane, and of the part of it that is worked on at once
    let stride = |i: usize| ((h.mi_cols * 4) >> sub(i).0 as u32) + 2 * BORDER;
    let tall = |i: usize| 64 >> sub(i).1 as u32;
    let mut parts = Vec::new();
    for (i, (p, copy)) in pic.planes[..planes].iter().zip(&mut *copies).enumerate() {
        let (tall, stride) = (tall(i), stride(i));
        let rows = (h.mi_rows * 4) >> sub(i).1 as u32;
        copy.resize(stride * (rows + 2 * BORDER), 0);
        let (first, rest) = copy.split_at_mut(stride * BORDER);
        let (to, last) = rest.split_at_mut(stride * rows);
        first.fill(OUTSIDE);
        last.fill(OUTSIDE);
        let from = p.data.chunks(tall * p.stride);
        parts.extend(to.chunks_mut(tall * stride).zip(from).map(|(to, from)| {
            let to = to.chunks_exact_mut(stride);
            to.zip(from.chunks_exact(p.stride))
        }));
    }
    super::share(pixels, parts.into_iter(), |rows| {
        for (to, from) in rows {
            let end = to.len() - BORDER;
            to[..BORDER].fill(OUTSIDE);
            to[end..].fill(OUTSIDE);
            for (to, &from) in to[BORDER..end].iter_mut().zip(from) {
                *to = from as i16;
            }
        }
    });
    let copies = &*copies;
    let strides = [0, 1, 2].map(|i| pic.planes[i].stride);
    let mut i = 0;
    let mut out = pic.planes.each_mut().map(|p| {
        i += 1;
        p.data.chunks_mut((tall(i - 1) * p.stride).max(1))
    });
    let parts = (0..h.mi_rows).step_by(16).map(move |r| {
        let out = out.each_mut().map(|o| o.next().unwrap_or_default());
        (r, out)
    });
    // for 8 by 8 pixels of brightness
    let block = |first: usize, out: &mut [&mut [u16]; 3], r: usize, c: usize| {
        let i = chosen[(r >> 4) * h.mi_cols.div_ceil(16) + (c >> 4)];
        let skip = |r: usize, c: usize| info.at(r, c).skip;
        if i < 0 || skip(r, c) && skip(r + 1, c) && skip(r, c + 1) && skip(r + 1, c + 1) {
            return;
        }
        let strengths = h.cdef[i as usize & 7];
        if strengths == [(0, 0); 2] {
            return;
        }
        let (mut dir, mut lines) = (0, 0);
        if strengths[0].0 > 0 || strengths[1].0 > 0 {
            let at = (r * 4 + BORDER) * stride(0) + c * 4 + BORDER;
            (dir, lines) = direction(&copies[0][at..], stride(0), depth);
        }
        for plane in 0..planes {
            let (sx, sy) = sub(plane);
            let (primary, secondary) = strengths[(plane > 0) as usize];
            let mut f = Filter {
                primary: (primary as i32) << (depth - 8),
                secondary: (secondary as i32) << (depth - 8),
                damping: h.cdef_damping + depth - 8 - (plane > 0) as u32,
                dir: 0,
                depth,
            };
            if primary > 0 {
                f.dir = match (sx, sy) {
                    (true, false) => [7, 0, 2, 4, 5, 6, 6, 6][dir],
                    (false, true) => [1, 2, 2, 2, 3, 4, 6, 0][dir],
                    _ => dir,
                };
            }
            if plane == 0 {
                let more = match lines >> 6 {
                    0 => 0,
                    v => (v.ilog2() as i32).min(12),
                };
                f.primary = match lines {
                    0 => 0,
                    _ => (f.primary * (4 + more) + 8) >> 4,
                };
            }
            if f.primary == 0 && f.secondary == 0 {
                continue;
            }
            let (x, y) = ((c * 4) >> sx as u32, (r * 4) >> sy as u32);
            let (src, stride) = (&copies[plane][..], stride(plane));
            let at = (y + BORDER) * stride + x + BORDER;
            let out_stride = strides[plane];
            let out = &mut out[plane][(((r - first) * 4) >> sy as u32) * out_stride + x..];
            let rows = 8 >> sy as u32;
            match sx {
                false => f.run::<false>(src, at, stride, out, out_stride, rows),
                true => f.run::<true>(src, at, stride, out, out_stride, rows),
            }
        }
    };
    super::share(pixels, parts, |(first, mut out)| {
        for r in (first..h.mi_rows.min(first + 16)).step_by(2) {
            for c in (0..h.mi_cols).step_by(2) {
                block(first, &mut out, r, c);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directions_of_lines() {
        let block = |f: fn(usize, usize) -> bool| -> Vec<i16> {
            let at = |i: usize| if f(i / 8, i % 8) { 200 } else { 50 };
            (0..64).map(at).collect()
        };
        assert_eq!(direction(&block(|y, _| y % 4 < 2), 8, 8).0, 2);
        assert_eq!(direction(&block(|_, x| x % 4 < 2), 8, 8).0, 6);
        assert_eq!(direction(&block(|y, x| (x + y) % 4 < 2), 8, 8).0, 0);
        assert_eq!(direction(&block(|y, x| (8 + x - y) % 4 < 2), 8, 8).0, 4);
        assert_eq!(direction(&block(|_, _| true), 8, 8).1, 0);
    }
}
