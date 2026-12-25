//! Blocks out of earlier pictures (section 7.11.3 of the specification):
//! moved by parts of a pixel, scaled, or warped, and mixed with others.

use super::block::{GLOBAL, GLOBAL_GLOBAL};
use super::header::{Frame, Warp};
use super::mv::round_signed;
use super::size::{has_wedge, high, wide};
use super::tables::{DIV, SUBPEL, WARPED};
use super::{Block, Compound, Cur, Mv, Pic, Tile};
use crate::{Error, Result};
use std::sync::{Arc, OnceLock};

/// Pixels a filter needs before and after.
const BEFORE: usize = 3;
const AROUND: usize = 7;
/// The longest side of a block.
const MAX: usize = 128;

/// A picture to predict from.
pub struct Reference {
    pic: Arc<Pic>,
    /// How much larger it is, in 16384ths, if it has another size.
    pub scale: Option<(i32, i32)>,
}

impl Reference {
    pub fn new(pic: &Arc<Pic>, h: &Frame) -> Result<Reference> {
        let (w, tall) = (h.width, h.height);
        let fits = |own: usize, other: usize| 2 * own >= other && own <= 16 * other;
        if !fits(w, pic.width) || !fits(tall, pic.height) {
            return Err(Error::Invalid("AV1 reference size"));
        }
        let scale = |other: usize, own: usize| (((other << 14) + own / 2) / own) as i32;
        let scaled = (w, tall) != (pic.width, pic.height);
        Ok(Reference {
            pic: pic.clone(),
            scale: scaled.then(|| (scale(pic.width, w), scale(pic.height, tall))),
        })
    }
}

pub struct Buffers {
    /// Pixels of a reference around a block, with its edges carried on.
    around: Vec<u16>,
    /// Between the two filters.
    half: Vec<i16>,
    /// Predictions that are mixed: with 4 bits more, and as pixels.
    deep: [Vec<i16>; 2],
    plain: Vec<u16>,
    mask: Vec<u8>,
}

impl Default for Buffers {
    fn default() -> Buffers {
        // a picture twice as large needs twice as much
        let side = 2 * MAX + AROUND + 2;
        Buffers {
            around: vec![0; side * side],
            half: vec![0; MAX * side],
            deep: [vec![0; MAX * MAX], vec![0; MAX * MAX]],
            plain: vec![0; MAX * MAX],
            mask: vec![0; MAX * MAX],
        }
    }
}

/// What predictions are made of: pixels, or numbers with 4 more bits.
trait Target: Copy + Send + 'static {
    /// How far to shift after both filters.
    const SHIFT: u32;
    fn new(v: i32, top: i32) -> Self;
    /// The same with 8 bits.
    fn short(v: i16) -> Self;
    /// Pixels as they are.
    fn copy(from: &[u16], to: &mut [Self]);
}

impl Target for u16 {
    const SHIFT: u32 = 11;
    #[inline(always)]
    fn new(v: i32, top: i32) -> u16 {
        v.clamp(0, top) as u16
    }
    #[inline(always)]
    fn short(v: i16) -> u16 {
        v.clamp(0, 255) as u16
    }
    #[inline(always)]
    fn copy(from: &[u16], to: &mut [u16]) {
        to.copy_from_slice(from);
    }
}

impl Target for i16 {
    const SHIFT: u32 = 7;
    #[inline(always)]
    fn new(v: i32, _: i32) -> i16 {
        v as i16
    }
    #[inline(always)]
    fn short(v: i16) -> i16 {
        v
    }
    #[inline(always)]
    fn copy(from: &[u16], to: &mut [i16]) {
        for (o, &v) in to.iter_mut().zip(from) {
            *o = (v << 4) as i16;
        }
    }
}

type Taps = [i16; 8];

#[inline(always)]
fn round(v: i32, bits: u32) -> i32 {
    (v + (1 << bits >> 1)) >> bits
}

/// How many pixels are worked on at once. Blocks less wide are widened.
const LANES: usize = 8;

#[inline(always)]
fn load<S: Copy>(s: &[S], at: usize) -> [S; LANES] {
    *s[at..].first_chunk().expect("rows as long as whole lanes")
}

/// The sum of eight pixels, and those `step` further each, through the `N`
/// middle ones of a filter.
#[inline(always)]
fn sums<const N: usize, S: Copy>(
    src: &[S],
    step: usize,
    f: &Taps,
    get: impl Fn(S) -> i16,
) -> [i32; LANES] {
    let mut sum = [0; LANES];
    for (k, &f) in f.iter().enumerate().skip((8 - N) / 2).take(N) {
        let s = load(src, k * step);
        for i in 0..LANES {
            sum[i] += get(s[i]) as i32 * f as i32;
        }
    }
    sum
}

/// The same for pixels of 8 bits, but half of it: all numbers of the filters
/// are even, and of half of them the sum fits 16 bits.
#[inline(always)]
fn short_sums<const N: usize>(src: &[u16], step: usize, f: &Taps) -> [i16; LANES] {
    let mut sum = [0i16; LANES];
    for (k, &f) in f.iter().enumerate().skip((8 - N) / 2).take(N) {
        let s = load(src, k * step);
        for i in 0..LANES {
            sum[i] = sum[i].wrapping_add((s[i] as i16).wrapping_mul(f >> 1));
        }
    }
    sum
}

/// One row through a filter that lies across it.
#[inline(always)]
fn across<const N: usize, const LOW: bool>(src: &[u16], f: &Taps, out: &mut [i16]) {
    for (x, out) in out.chunks_exact_mut(LANES).enumerate() {
        let src = &src[x * LANES..];
        if LOW {
            let sum = short_sums::<N>(src, 1, f);
            for i in 0..LANES {
                out[i] = (sum[i] + 2) >> 2;
            }
        } else {
            let sum = sums::<N, _>(src, 1, f, |v| v as i16);
            for i in 0..LANES {
                out[i] = round(sum[i], 3) as i16;
            }
        }
    }
}

/// One row through a filter that lies along columns.
#[inline(always)]
fn down<const N: usize, S: Copy, T: Target>(
    src: &[S],
    stride: usize,
    f: &Taps,
    shift: u32,
    top: i32,
    out: &mut [T],
    get: impl Fn(S) -> i16 + Copy,
) {
    for (x, out) in out.chunks_mut(LANES).enumerate() {
        let sum = sums::<N, _>(&src[x * LANES..], stride, f, get);
        put(out, sum.map(|v| T::new(round(v, shift), top)));
    }
}

/// The same for pixels of 8 bits.
#[inline(always)]
fn short_down<const N: usize, T: Target>(src: &[u16], stride: usize, f: &Taps, out: &mut [T]) {
    let shift = T::SHIFT - 5;
    for (x, out) in out.chunks_mut(LANES).enumerate() {
        let sum = short_sums::<N>(&src[x * LANES..], stride, f);
        put(out, sum.map(|v| T::short((v + (1 << shift >> 1)) >> shift)));
    }
}

/// Store as many as there is room for.
#[inline(always)]
fn put<T: Copy>(out: &mut [T], v: [T; LANES]) {
    match out.first_chunk_mut() {
        Some(out) => *out = v,
        None => out.copy_from_slice(&v[..out.len()]),
    }
}

/// A block moved by sixteenths of a pixel. `src` starts 3 pixels before it
/// and above it, and has room for whole lanes.
fn moved<T: Target>(
    src: &[u16],
    stride: usize,
    (w, h): (usize, usize),
    fx: Option<&Taps>,
    fy: Option<&Taps>,
    half: &mut [i16],
    top: i32,
    out: &mut [T],
    out_stride: usize,
) {
    let wide = w.next_multiple_of(LANES);
    let six = |f: &Taps| f[0] == 0 && f[7] == 0;
    let low = top == 255;
    let across = |s: &[u16], f: &Taps, half: &mut [i16]| match (six(f), low) {
        (true, true) => across::<6, true>(s, f, half),
        (true, false) => across::<6, false>(s, f, half),
        (false, true) => across::<8, true>(s, f, half),
        (false, false) => across::<8, false>(s, f, half),
    };
    let rows = out.chunks_mut(out_stride).take(h).map(|o| &mut o[..w]);
    match (fx, fy) {
        (None, None) => {
            for (o, s) in rows.zip(src.chunks(stride).skip(BEFORE)) {
                T::copy(&s[BEFORE..][..w], o);
            }
        }
        (Some(f), None) => {
            let shift = T::SHIFT - 7;
            let half = &mut half[..wide];
            for (o, s) in rows.zip(src.chunks(stride).skip(BEFORE)) {
                across(s, f, half);
                for (o, half) in o.chunks_mut(LANES).zip(half.chunks_exact(LANES)) {
                    let v = load(half, 0);
                    put(
                        o,
                        v.map(|v| T::new((v + (1 << shift >> 1)) as i32 >> shift, top)),
                    );
                }
            }
        }
        (None, Some(f)) => {
            let shift = T::SHIFT - 4;
            for (y, o) in rows.enumerate() {
                let s = &src[y * stride + BEFORE..];
                match (six(f), low) {
                    (true, true) => short_down::<6, _>(s, stride, f, o),
                    (false, true) => short_down::<8, _>(s, stride, f, o),
                    (true, _) => down::<6, _, _>(s, stride, f, shift, top, o, |v| v as i16),
                    _ => down::<8, _, _>(s, stride, f, shift, top, o, |v| v as i16),
                }
            }
        }
        (Some(fx), Some(fy)) => {
            let lines = half.chunks_exact_mut(wide).zip(src.chunks(stride));
            for (half, s) in lines.take(h + AROUND) {
                across(s, fx, half);
            }
            for (y, o) in rows.enumerate() {
                let s = &half[y * wide..];
                match six(fy) {
                    true => down::<6, _, _>(s, wide, fy, T::SHIFT, top, o, |v| v),
                    false => down::<8, _, _>(s, wide, fy, T::SHIFT, top, o, |v| v),
                }
            }
        }
    }
}

/// The part of a plane where predictions may read: its edges are carried on.
#[derive(Clone, Copy)]
struct View<'a> {
    data: &'a [u16],
    stride: usize,
    width: usize,
    height: usize,
}

impl<'a> View<'a> {
    /// `w` by `h` pixels from a place, and how far apart its rows are.
    fn get<'b>(
        &self,
        (x, y): (i32, i32),
        (w, h): (usize, usize),
        around: &'b mut [u16],
    ) -> (&'b [u16], usize)
    where
        'a: 'b,
    {
        let inside =
            x >= 0 && y >= 0 && x as usize + w <= self.width && y as usize + h <= self.height;
        if inside {
            return (
                &self.data[y as usize * self.stride + x as usize..],
                self.stride,
            );
        }
        self.copy((x, y), (w, h), around);
        (around, w)
    }

    fn copy(&self, (x, y): (i32, i32), (w, h): (usize, usize), out: &mut [u16]) {
        // how much is left of the plane, how much in it
        let left = (-x).clamp(0, w as i32) as usize;
        let from = x.clamp(0, self.width as i32 - 1) as usize;
        let n = (self.width - from).min(w - left);
        for (i, out) in out.chunks_exact_mut(w).take(h).enumerate() {
            let row = (y + i as i32).clamp(0, self.height as i32 - 1) as usize;
            let row = &self.data[row * self.stride..][..self.width];
            out[..left].fill(row[0]);
            out[left..left + n].copy_from_slice(&row[from..from + n]);
            out[left + n..].fill(row[self.width - 1]);
        }
    }
}

/// The filter for a part of a pixel: `None` where it does nothing.
fn taps(kind: u8, size: usize, part: i32) -> &'static Taps {
    let kind = match kind {
        0 | 2 if size <= 4 => 4,
        1 if size <= 4 => 5,
        k => k as usize,
    };
    &SUBPEL[kind.min(5)][part as usize & 15]
}

/// Where the block is, and how it is made.
#[derive(Clone, Copy)]
struct Part {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    mv: Mv,
    filters: [u8; 2],
}

impl Part {
    #[allow(clippy::too_many_arguments)]
    fn predict<T: Target>(
        &self,
        view: View,
        scale: Option<(i32, i32)>,
        (sx, sy): (usize, usize),
        around: &mut [u16],
        half: &mut [i16],
        top: i32,
        out: &mut [T],
        stride: usize,
    ) {
        let Part { x, y, w, h, .. } = *self;
        let at_x = ((x as i32) << 4) + ((2 * self.mv.x as i32) >> sx);
        let at_y = ((y as i32) << 4) + ((2 * self.mv.y as i32) >> sy);
        let Some((scale_x, scale_y)) = scale else {
            let from = ((at_x >> 4) - BEFORE as i32, (at_y >> 4) - BEFORE as i32);
            let size = (w.next_multiple_of(LANES) + AROUND, h + AROUND);
            let (src, src_stride) = view.get(from, size, around);
            let fx = (at_x & 15 != 0).then(|| taps(self.filters[1], w, at_x));
            let fy = (at_y & 15 != 0).then(|| taps(self.filters[0], h, at_y));
            return moved(src, src_stride, (w, h), fx, fy, half, top, out, stride);
        };
        let start = |at: i32, scale: i32| {
            let base = (at as i64 + 8) * scale as i64 - (8 << 14);
            round_signed(base, 8) as i32 + 32
        };
        let (at_x, at_y) = (start(at_x, scale_x), start(at_y, scale_y));
        let step = |scale: i32| round(scale, 4);
        let (step_x, step_y) = (step(scale_x), step(scale_y));
        let whole = |at: i32, step: i32, n: usize| {
            (((at & 1023) + (n as i32 - 1) * step) >> 10) as usize + 1 + AROUND
        };
        let size = (whole(at_x, step_x, w), whole(at_y, step_y, h));
        let from = ((at_x >> 10) - BEFORE as i32, (at_y >> 10) - BEFORE as i32);
        let (src, src_stride) = view.get(from, size, around);
        let wide = w.next_multiple_of(LANES);
        let lines = half.chunks_exact_mut(wide).zip(src.chunks(src_stride));
        for (half, src) in lines.take(size.1) {
            for (i, o) in half[..w].iter_mut().enumerate() {
                let p = (at_x & 1023) + i as i32 * step_x;
                let f = taps(self.filters[1], w, p >> 6);
                let s = &src[(p >> 10) as usize..][..8];
                let sum: i32 = s.iter().zip(f).map(|(&s, &f)| s as i32 * f as i32).sum();
                *o = round(sum, 3) as i16;
            }
        }
        for (i, out) in out.chunks_mut(stride).take(h).enumerate() {
            let p = (at_y & 1023) + i as i32 * step_y;
            let f = taps(self.filters[0], h, p >> 6);
            let src = &half[(p >> 10) as usize * wide..];
            down::<8, _, _>(src, wide, f, T::SHIFT, top, &mut out[..w], |v| v);
        }
    }

    /// The same, but turned and stretched, in blocks of 8 by 8.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn warp<T: Target>(
        &self,
        view: View,
        m: &[i32; 6],
        shear: [i32; 4],
        (sx, sy): (usize, usize),
        around: &mut [u16],
        top: i32,
        out: &mut [T],
        stride: usize,
    ) {
        let [alpha, beta, gamma, delta] = shear;
        for by in (0..self.h).step_by(8) {
            for bx in (0..self.w).step_by(8) {
                let x = ((self.x + bx + 4) << sx) as i64;
                let y = ((self.y + by + 4) << sy) as i64;
                let m = m.map(|m| m as i64);
                let x4 = (m[2] * x + m[3] * y + m[0]) >> sx;
                let y4 = (m[4] * x + m[5] * y + m[1]) >> sy;
                let part = |v: i64| (v & 0xffff) as i32;
                let (part_x, part_y) = (part(x4), part(y4));
                // (far outside every pixel is the same)
                let whole = |v: i64| (v >> 16).clamp(-(1 << 20), 1 << 20) as i32;
                let from = (whole(x4) - 7, whole(y4) - 7);
                let (src, src_stride) = view.get(from, (15, 15), around);
                let mut half = [[0i16; 8]; 15];
                for (i, (half, src)) in half.iter_mut().zip(src.chunks(src_stride)).enumerate() {
                    for (j, o) in half.iter_mut().enumerate() {
                        let at = part_x + alpha * (j as i32 - 4) + beta * (i as i32 - 7);
                        let f = &WARPED[(round(at, 10) + 64).clamp(0, 192) as usize];
                        let s = &src[j..j + 8];
                        let mut sum = 0;
                        for k in 0..8 {
                            sum += s[k] as i32 * f[k] as i32;
                        }
                        *o = round(sum, 3) as i16;
                    }
                }
                let out = out[by * stride..].chunks_mut(stride);
                for (i, out) in out.take(8).enumerate() {
                    for (j, o) in out[bx..bx + 8].iter_mut().enumerate() {
                        let at = part_y + gamma * (j as i32 - 4) + delta * (i as i32 - 4);
                        let f = &WARPED[(round(at, 10) + 64).clamp(0, 192) as usize];
                        let mut sum = 0;
                        for k in 0..8 {
                            sum += half[i + k][j] as i32 * f[k] as i32;
                        }
                        *o = T::new(round(sum, T::SHIFT), top);
                    }
                }
            }
        }
    }
}

/// `1 / d` as a factor and a shift.
fn divisor(d: i64) -> (i64, u32) {
    let a = d.unsigned_abs().max(1);
    let n = a.ilog2();
    let e = a - (1 << n);
    let f = match n > 8 {
        true => (e + (1 << (n - 8) >> 1)) >> (n - 8),
        false => e << (8 - n),
    };
    let factor = DIV[(f as usize).min(256)] as i64;
    (if d < 0 { -factor } else { factor }, n + 14)
}

fn round_far(v: i128, bits: u32) -> i64 {
    let r = (v.abs() + (1 << bits >> 1)) >> bits;
    (if v < 0 { -r } else { r }).clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

/// The two steps that make a warp, if it is one that can be done.
fn shear(m: &[i32; 6]) -> Option<[i32; 4]> {
    let clamp = |v: i64| v.clamp(-32768, 32767);
    let (factor, shift) = divisor(m[2] as i64);
    let m = m.map(|m| m as i64);
    let gamma = round_far(((m[4] << 16) as i128) * factor as i128, shift);
    let part = round_far((m[3] * m[4]) as i128 * factor as i128, shift);
    let all = [m[2] - (1 << 16), m[3], gamma, m[5] - part - (1 << 16)];
    let all = all.map(|v| (round_signed(clamp(v), 6) << 6) as i32);
    let [a, b, c, d] = all.map(i32::abs);
    (m[2] > 0 && 4 * a + 7 * b < 1 << 16 && 4 * c + 4 * d < 1 << 16).then_some(all)
}

/// The warp that fits how blocks near move best.
fn estimate(b: &Cur) -> Option<[i32; 6]> {
    let mut a = [[0i64; 2]; 2];
    let (mut bx, mut by) = ([0i64; 2], [0i64; 2]);
    let mid_y = (b.r * 4 + b.h * 2) as i64 - 1;
    let mid_x = (b.c * 4 + b.w * 2) as i64 - 1;
    let mv = (b.b.mv[0].y as i64, b.b.mv[0].x as i64);
    for s in &b.samples {
        let s = s.map(|v| v as i64);
        let (sy, sx) = (s[0] - mid_y * 8, s[1] - mid_x * 8);
        let (dy, dx) = (s[2] - mid_y * 8 - mv.0, s[3] - mid_x * 8 - mv.1);
        if (sx - dx).abs() >= 256 || (sy - dy).abs() >= 256 {
            continue;
        }
        let product = |a: i64, b: i64| ((a * b) >> 2) + (a + b);
        a[0][0] += product(sx, sx) + 8;
        a[0][1] += product(sx, sy) + 4;
        a[1][1] += product(sy, sy) + 8;
        bx[0] += product(sx, dx) + 8;
        bx[1] += product(sy, dx) + 4;
        by[0] += product(sx, dy) + 4;
        by[1] += product(sy, dy) + 8;
    }
    let det = a[0][0] * a[1][1] - a[0][1] * a[0][1];
    if det == 0 {
        return None;
    }
    let (mut factor, shift) = divisor(det);
    let shift = shift as i32 - 16;
    if shift < 0 {
        factor <<= -shift;
    }
    let divide = |v: i64, middle: i64| {
        let v = round_far(v as i128 * factor as i128, shift.max(0) as u32);
        v.clamp(middle - (1 << 13) + 1, middle + (1 << 13) - 1)
    };
    let one = 1 << 16;
    let m2 = divide(a[1][1] * bx[0] - a[0][1] * bx[1], one);
    let m3 = divide(-a[0][1] * bx[0] + a[0][0] * bx[1], 0);
    let m4 = divide(a[1][1] * by[0] - a[0][1] * by[1], 0);
    let m5 = divide(-a[0][1] * by[0] + a[0][0] * by[1], one);
    let vx = mv.1 * (1 << 13) - (mid_x * (m2 - one) + mid_y * m3);
    let vy = mv.0 * (1 << 13) - (mid_x * m4 + mid_y * (m5 - one));
    let clamp = |v: i64| v.clamp(-(1 << 23), (1 << 23) - 1);
    Some([clamp(vx), clamp(vy), m2, m3, m4, m5].map(|v| v as i32))
}

/// How much of the block above or to the left is left, by the distance.
const OVERLAPS: [&[i32]; 5] = [
    &[45, 64],
    &[39, 50, 59, 64],
    &[36, 42, 48, 53, 57, 61, 64, 64],
    &[
        34, 37, 40, 43, 46, 49, 52, 54, 56, 58, 60, 61, 64, 64, 64, 64,
    ],
    &[
        33, 35, 36, 38, 40, 41, 43, 44, 45, 47, 48, 50, 51, 52, 53, 55, 56, 57, 58, 59, 60, 60, 61,
        62, 64, 64, 64, 64, 64, 64, 64, 64,
    ],
];

/// How much a pixel out of the picture itself counts, by the distance.
#[rustfmt::skip]
const FADE: [u8; 128] = [
    60, 58, 56, 54, 52, 50, 48, 47, 45, 44, 42, 41, 39, 38, 37, 35, 34, 33, 32, 31, 30, 29, 28, 27,
    26, 25, 24, 23, 22, 22, 21, 20, 19, 19, 18, 18, 17, 16, 16, 15, 15, 14, 14, 13, 13, 12, 12, 12,
    11, 11, 10, 10, 10, 9, 9, 9, 8, 8, 8, 8, 7, 7, 7, 7, 6, 6, 6, 6, 6, 5, 5, 5, 5, 5, 4, 4, 4, 4,
    4, 4, 4, 4, 3, 3, 3, 3, 3, 3, 3, 3, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
];

/// Masks that split a block along a line, by its size, which side comes
/// first, and which of 16 lines it is.
struct Wedges([[Vec<Vec<u8>>; 2]; 22]);

fn wedges() -> &'static Wedges {
    static WEDGES: OnceLock<Wedges> = OnceLock::new();
    WEDGES.get_or_init(|| {
        // the middle of the edge; before it 0 and after it 64
        let edge = |middle: [u8; 8]| {
            move |x: i32| match x - 28 {
                ..=-1 => 0,
                x @ 0..8 => middle[x as usize],
                _ => 64,
            }
        };
        let odd = edge([1, 2, 6, 18, 37, 53, 60, 63]);
        let even = edge([1, 4, 11, 27, 46, 58, 62, 63]);
        let straight = edge([0, 2, 7, 21, 43, 57, 62, 64]);
        let steep = |y: i32, x: i32| match y & 1 {
            0 => even((x - 16 + y / 2).clamp(0, 63)),
            _ => odd((x - 15 + y / 2).clamp(0, 63)),
        };
        // directions: across, down, and at 27, 63, 117 and 153 degrees
        let pixel = |dir: u8, y: i32, x: i32| match dir {
            0 => straight(y),
            1 => straight(x),
            2 => steep(x, y),
            3 => steep(y, x),
            4 => 64 - steep(y, 63 - x),
            _ => 64 - steep(x, 63 - y),
        };
        let line = |shape: usize, i: usize| -> (u8, i32, i32) {
            const LAST: [(u8, i32, i32); 8] = [
                (2, 4, 2),
                (2, 4, 6),
                (5, 4, 2),
                (5, 4, 6),
                (3, 2, 4),
                (3, 6, 4),
                (4, 2, 4),
                (4, 6, 4),
            ];
            const MIDDLE: [[(u8, i32, i32); 4]; 3] = [
                [(0, 4, 2), (0, 4, 4), (0, 4, 6), (1, 4, 4)],
                [(1, 2, 4), (1, 4, 4), (1, 6, 4), (0, 4, 4)],
                [(0, 4, 2), (0, 4, 6), (1, 2, 4), (1, 6, 4)],
            ];
            match i {
                0..4 => (i as u8 + 2, 4, 4),
                4..8 => MIDDLE[shape][i - 4],
                _ => LAST[i - 8],
            }
        };
        let make = |size: u8, second: bool, i: usize| {
            let (w, h) = (4 << wide(size), 4 << high(size));
            let shape = match h.cmp(&w) {
                std::cmp::Ordering::Greater => 0,
                std::cmp::Ordering::Less => 1,
                std::cmp::Ordering::Equal => 2,
            };
            let (dir, x, y) = line(shape, i);
            let (x, y) = (32 - ((x * w) >> 3), 32 - ((y * h) >> 3));
            let at = |i: i32, j: i32| pixel(dir, y + i, x + j) as i32;
            let sum = (0..w).map(|j| at(0, j)).sum::<i32>() + (1..h).map(|i| at(i, 0)).sum::<i32>();
            let flip = (sum + (w + h - 1) / 2) / (w + h - 1) < 32;
            let all = (0..h).flat_map(|i| (0..w).map(move |j| (i, j)));
            all.map(|(i, j)| match flip == second {
                true => at(i, j) as u8,
                false => 64 - at(i, j) as u8,
            })
            .collect()
        };
        Wedges(std::array::from_fn(|size| {
            [false, true].map(|second| match has_wedge(size as u8) {
                true => (0..16).map(|i| make(size as u8, second, i)).collect(),
                false => Vec::new(),
            })
        }))
    })
}

impl Tile<'_> {
    /// Predict all planes of a block that comes from other pictures (or from
    /// another place of this one).
    pub fn predict(&mut self, b: &Cur) -> Result<()> {
        if !b.b.is_inter {
            return Ok(());
        }
        let warp = match b.local_warp {
            true => estimate(b).and_then(|m| shear(&m).map(|s| (m, s))),
            false => None,
        };
        let (sx, sy) = self.s.sub;
        for plane in 0..if b.chroma { 3 } else { 1 } {
            let (w, h) = self.plane_size(b, plane);
            let (w, h) = (w * 4, h * 4);
            let (sx, sy) = match plane {
                0 => (0, 0),
                _ => (sx as usize, sy as usize),
            };
            let (x, y) = (b.c >> sx << 2, b.r >> sy << 2);
            let whole = Place { plane, x, y, w, h };
            // the colours of small blocks come from all of them
            let (first_r, first_c) = (b.r >> sy << sy, b.c >> sx << sx);
            let many = plane > 0 && ((b.w * 4) >> sx < w || (b.h * 4) >> sy < h) && {
                let rows = first_r..first_r + (h >> 2 << sy);
                let all = |r: usize| (first_c..first_c + (w >> 2 << sx)).map(move |c| (r, c));
                let (cols, end) = (self.h.mi_cols, self.h.mi_rows);
                let inside = |&(r, c): &(usize, usize)| r < end && c < cols;
                let mut all = rows.flat_map(all).filter(inside);
                all.all(|(r, c)| self.at(r, c).refs[0] > 0)
            };
            if many {
                let (pw, ph) = ((b.w * 4) >> sx, (b.h * 4) >> sy);
                for (i, y) in (y..y + h).step_by(ph).enumerate() {
                    for (j, x) in (x..x + w).step_by(pw).enumerate() {
                        let near = *self.at(first_r + i, first_c + j);
                        let (w, h) = (pw, ph);
                        self.block_part(b, &near, Place { plane, x, y, w, h }, None)?;
                    }
                }
                continue;
            }
            if let Some(mode) = b.interintra {
                let mut ask = self.intra(b, plane, (x, y), (w, h));
                ask.mode = mode;
                let p = &mut self.pic.planes[plane];
                ask.predict(self.edges, &mut p.data[y * p.stride + x..], p.stride);
            }
            self.block_part(b, &b.b, whole, warp)?;
            if b.overlap {
                self.overlaps(b, whole)?;
            }
        }
        Ok(())
    }

    /// One prediction, moved or warped, into `deep[list]` or `plain`.
    fn one(
        &mut self,
        from: &Block,
        list: usize,
        place: Place,
        warp: Option<([i32; 6], [i32; 4])>,
        out: Out,
    ) -> Result<()> {
        let Place { plane, x, y, w, h } = place;
        let sub = match plane {
            0 => (0, 0),
            _ => (self.s.sub.0 as usize, self.s.sub.1 as usize),
        };
        let top = (1 << self.s.depth) - 1;
        let part = Part {
            x,
            y,
            w,
            h,
            mv: from.mv[list],
            filters: from.filters,
        };
        let buf = &mut *self.buffers;
        if from.intrabc {
            let p = &mut self.pic.planes[plane];
            let view = View {
                data: &p.data,
                stride: p.stride,
                width: (self.h.mi_cols * 4) >> sub.0,
                height: (self.h.mi_rows * 4) >> sub.1,
            };
            let (around, half) = (&mut buf.around, &mut buf.half);
            part.predict(view, None, sub, around, half, top, &mut buf.plain, w);
            let rows = p.data[y * p.stride + x..].chunks_mut(p.stride);
            for (o, s) in rows.zip(buf.plain.chunks_exact(w)).take(h) {
                o[..w].copy_from_slice(s);
            }
            return Ok(());
        }
        let r = from.refs[list].max(0) as usize;
        let refs = self.refs;
        let r = refs[r].as_ref().ok_or(Error::Invalid("AV1 reference"))?;
        let p = &r.pic.planes[plane];
        let view = View {
            data: &p.data,
            stride: p.stride,
            width: p.width,
            height: p.height,
        };
        let (around, half) = (&mut buf.around, &mut buf.half);
        macro_rules! into {
            ($out:expr, $stride:expr) => {
                match &warp {
                    Some((m, s)) => part.warp(view, m, *s, sub, around, top, $out, $stride),
                    None => part.predict(view, r.scale, sub, around, half, top, $out, $stride),
                }
            };
        }
        match out {
            Out::Picture => {
                let p = &mut self.pic.planes[plane];
                into!(&mut p.data[y * p.stride + x..], p.stride);
            }
            Out::Plain => into!(&mut buf.plain, w),
            Out::Deep => into!(&mut buf.deep[list], w),
        }
        Ok(())
    }

    /// Predict with the vectors of a block, and mix what it has.
    fn block_part(
        &mut self,
        b: &Cur,
        from: &Block,
        place: Place,
        local: Option<([i32; 6], [i32; 4])>,
    ) -> Result<()> {
        let Place { plane, x, y, w, h } = place;
        let two = from.refs[1] > 0;
        let out = match (two, b.interintra) {
            (true, _) => Out::Deep,
            (_, Some(_)) => Out::Plain,
            _ => Out::Picture,
        };
        for list in 0..1 + two as usize {
            let r = from.refs[list];
            let global = &self.h.global[r.max(0) as usize];
            let warp = if w < 8 || h < 8 || self.h.integer_mv || from.intrabc {
                None
            } else if local.is_some() {
                local
            } else if matches!(b.b.mode, GLOBAL | GLOBAL_GLOBAL)
                && global.kind > Warp::Translation
                && self.scale(r).is_none()
            {
                shear(&global.m).map(|s| (global.m, s))
            } else {
                None
            };
            self.one(from, list, place, warp, out)?;
        }
        let (sx, sy) = match plane {
            0 => (0, 0),
            _ => (self.s.sub.0 as usize, self.s.sub.1 as usize),
        };
        let depth = self.s.depth;
        let top = (1 << depth) - 1;
        let distance = match two && b.compound == Compound::Distance {
            true => self.distance_weights(from),
            false => (8, 8),
        };
        let p = &mut self.pic.planes[plane];
        let stride = p.stride;
        let rows = p.data[y * stride + x..].chunks_mut(stride).take(h);
        let buf = &mut *self.buffers;
        let luma_w = b.w * 4;
        // the mask of a pixel, out of the one for brightness
        let less = |mask: &[u8], i: usize, j: usize| {
            let at = (i << sy) * luma_w + (j << sx);
            let mut sum = mask[at] as u32 + mask[at + sx] as u32;
            if sy == 1 {
                sum += mask[at + luma_w] as u32 + mask[at + luma_w + sx] as u32;
            }
            // (a pixel alone was counted twice)
            let bits = 1 + sy as u32;
            ((sum + bits) >> bits) as i32
        };
        if let Some(mode) = b.interintra {
            let scale = MAX / w.max(h);
            let wedge = match b.compound == Compound::Wedge {
                true => Some(&wedges().0[b.b.size as usize][0][b.wedge]),
                false => None,
            };
            for (i, (row, plain)) in rows.zip(buf.plain.chunks_exact(w)).enumerate() {
                for (j, (o, &v)) in row.iter_mut().zip(plain).enumerate() {
                    let m = match (wedge, mode) {
                        (Some(mask), _) => less(mask, i, j),
                        (_, super::block::V) => FADE[i * scale] as i32,
                        (_, super::block::H) => FADE[j * scale] as i32,
                        (_, super::block::SMOOTH) => FADE[i.min(j) * scale] as i32,
                        _ => 32,
                    };
                    *o = round(m * *o as i32 + (64 - m) * v as i32, 6) as u16;
                }
            }
            return Ok(());
        }
        if !two {
            return Ok(());
        }
        let [d0, d1] = &buf.deep;
        let deep = d0.chunks_exact(w).zip(d1.chunks_exact(w));
        let rows = rows.zip(deep);
        let weights = match b.compound {
            Compound::Average | Compound::Intra | Compound::Distance => distance,
            Compound::Wedge | Compound::Difference => {
                if b.compound == Compound::Difference && plane == 0 {
                    let mask = buf.mask.chunks_exact_mut(w).zip(d0.chunks_exact(w));
                    for ((mask, a), b1) in mask.zip(d1.chunks_exact(w)).take(h) {
                        for ((m, &a), &b1) in mask.iter_mut().zip(a).zip(b1) {
                            let d = (a as i32 - b1 as i32).abs();
                            let v = (38 + round(d, depth - 4) / 16).min(64) as u8;
                            *m = if b.flip { 64 - v } else { v };
                        }
                    }
                }
                let mask: &[u8] = match b.compound {
                    Compound::Wedge => &wedges().0[b.b.size as usize][b.flip as usize][b.wedge],
                    _ => &buf.mask,
                };
                for (i, (row, (a, b))) in rows.enumerate() {
                    for (j, ((o, &a), &b)) in row.iter_mut().zip(a).zip(b).enumerate() {
                        let m = less(mask, i, j);
                        let v = round(m * a as i32 + (64 - m) * b as i32, 10);
                        *o = v.clamp(0, top) as u16;
                    }
                }
                return Ok(());
            }
        };
        for (row, (a, b)) in rows {
            for ((o, &a), &b) in row.iter_mut().zip(a).zip(b) {
                let v = weights.0 * a as i32 + weights.1 * b as i32;
                *o = round(v, 8).clamp(0, top) as u16;
            }
        }
        Ok(())
    }

    fn distance_weights(&self, b: &Block) -> (i32, i32) {
        let far = |r: i8| {
            let hint = self.h.order_hints[r.max(0) as usize];
            self.s.distance(hint, self.h.order).abs().min(31)
        };
        let (d0, d1) = (far(b.refs[1]), far(b.refs[0]));
        let order = d0 <= d1;
        const WEIGHTS: [(i32, i32); 4] = [(9, 7), (11, 5), (12, 4), (13, 3)];
        let i = match d0 == 0 || d1 == 0 {
            true => 3,
            false => [(2, 3), (2, 5), (2, 7)]
                .iter()
                .position(|&(a, b)| match order {
                    true => d0 * b > d1 * a,
                    false => d0 * a < d1 * b,
                })
                .unwrap_or(3),
        };
        let (a, b) = WEIGHTS[i];
        match order {
            true => (b, a),
            false => (a, b),
        }
    }

    /// Mix in predictions with the vectors of the blocks above and to the
    /// left.
    fn overlaps(&mut self, b: &Cur, whole: Place) -> Result<()> {
        let Place { plane, w, h, .. } = whole;
        let (sx, sy) = match plane {
            0 => (0, 0),
            _ => (self.s.sub.0 as usize, self.s.sub.1 as usize),
        };
        for left in [false, true] {
            if (!left && (!b.up || w + h < 16)) || (left && !b.left) {
                continue;
            }
            let (start, size, whole) = match left {
                false => (b.c, b.w, self.h.mi_cols),
                true => (b.r, b.h, self.h.mi_rows),
            };
            let mut left_to_do = size.ilog2().min(4);
            let mut at = start;
            while left_to_do > 0 && at < whole.min(start + size) {
                let near = *match left {
                    false => self.at(b.r - 1, at | 1),
                    true => self.at(at | 1, b.c - 1),
                };
                let long = if left {
                    high(near.size)
                } else {
                    wide(near.size)
                };
                let step = (1usize << long).clamp(2, 16);
                if near.refs[0] > 0 {
                    left_to_do -= 1;
                    let place = match left {
                        false => Place {
                            plane,
                            x: (at * 4) >> sx,
                            y: (b.r * 4) >> sy,
                            w: w.min((step * 4) >> sx),
                            h: (h >> 1).min(32 >> sy),
                        },
                        true => Place {
                            plane,
                            x: (b.c * 4) >> sx,
                            y: (at * 4) >> sy,
                            w: (w >> 1).min(32 >> sx),
                            h: h.min((step * 4) >> sy),
                        },
                    };
                    self.one(&near, 0, place, None, Out::Plain)?;
                    let Place { x, y, w, h, .. } = place;
                    let mask = OVERLAPS[(if left { w } else { h }).ilog2() as usize - 1];
                    let p = &mut self.pic.planes[plane];
                    let rows = p.data[y * p.stride + x..].chunks_mut(p.stride);
                    let rows = rows.zip(self.buffers.plain.chunks_exact(w));
                    for (i, (row, plain)) in rows.take(h).enumerate() {
                        for (j, (o, &v)) in row.iter_mut().zip(plain).enumerate() {
                            let m = mask[if left { j } else { i }];
                            *o = round(m * *o as i32 + (64 - m) * v as i32, 6) as u16;
                        }
                    }
                }
                at += step;
            }
        }
        Ok(())
    }
}

/// A block of a plane, in pixels.
#[derive(Clone, Copy)]
struct Place {
    plane: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

/// Where a prediction goes.
#[derive(Clone, Copy)]
enum Out {
    Picture,
    Plain,
    Deep,
}
