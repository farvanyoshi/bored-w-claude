//! CSS `filter` functions over a premultiplied RGBA frame (an offscreen
//! [`crate::Layer`]): colour matrices, Gaussian blur (three box passes,
//! on a smaller copy when the blur is wide) and `drop-shadow()`.

use cs_api::Frame;

use crate::shadow::box_sizes;
use crate::Color;

/// The widest blur drawn, as a standard deviation in device pixels: what a
/// page asks beyond this looks the same and only costs more.
pub const MAX_SIGMA: f32 = 100.0;

/// One filter function; lengths are device pixels, amounts as in CSS.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Filter {
    /// The standard deviation.
    Blur(f32),
    Brightness(f32),
    Contrast(f32),
    Grayscale(f32),
    /// Degrees.
    HueRotate(f32),
    Invert(f32),
    Opacity(f32),
    Saturate(f32),
    Sepia(f32),
    DropShadow {
        dx: i32,
        dy: i32,
        sigma: f32,
        color: Color,
    },
}

/// What a blur reads past the edge of its frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    /// Nothing (`filter`).
    Transparent,
    /// The frame's own pixels reflected (`backdrop-filter`).
    Mirror,
}

fn sigma_of(s: f32) -> f32 {
    if s.is_finite() {
        s.clamp(0.0, MAX_SIGMA)
    } else {
        0.0
    }
}

/// How far (device pixels) a pixel can move or spread through `filters`.
pub fn reach(filters: &[Filter]) -> i32 {
    let mut r = 0.0f32;
    for f in filters {
        match *f {
            Filter::Blur(s) => r += 3.0 * sigma_of(s),
            Filter::DropShadow { dx, dy, sigma, .. } => {
                r += dx.unsigned_abs().max(dy.unsigned_abs()) as f32 + 3.0 * sigma_of(sigma);
            }
            _ => {}
        }
    }
    r.min(4096.0).ceil() as i32
}

/// Apply `filters` in order to `frame`.
pub fn apply(frame: &mut Frame, filters: &[Filter], edge: Edge) {
    for f in filters {
        match *f {
            Filter::Blur(s) => blur(frame, sigma_of(s), edge),
            Filter::Opacity(a) => {
                let k = (a.clamp(0.0, 1.0) * 255.0).round() as u32;
                for v in &mut frame.pixels {
                    *v = ((*v as u32 * k + 127) / 255) as u8;
                }
            }
            Filter::DropShadow {
                dx,
                dy,
                sigma,
                color,
            } => drop_shadow(frame, dx, dy, sigma_of(sigma), color),
            _ => {
                if let Some(m) = matrix(f) {
                    recolour(frame, &m);
                }
            }
        }
    }
}

/// A colour function as rows of `[r, g, b, bias]` over values in 0..=1
/// (Filter Effects Level 1).
fn matrix(f: &Filter) -> Option<[[f32; 4]; 3]> {
    let diag = |k: f32, b: f32| [[k, 0.0, 0.0, b], [0.0, k, 0.0, b], [0.0, 0.0, k, b]];
    let rows = |m: [[f32; 3]; 3]| m.map(|r| [r[0], r[1], r[2], 0.0]);
    Some(match *f {
        Filter::Brightness(a) => diag(a, 0.0),
        Filter::Contrast(a) => diag(a, 0.5 - 0.5 * a),
        Filter::Invert(a) => {
            let a = a.clamp(0.0, 1.0);
            diag(1.0 - 2.0 * a, a)
        }
        Filter::Grayscale(a) => {
            let g = 1.0 - a.clamp(0.0, 1.0);
            rows([
                [
                    0.2126 + 0.7874 * g,
                    0.7152 - 0.7152 * g,
                    0.0722 - 0.0722 * g,
                ],
                [
                    0.2126 - 0.2126 * g,
                    0.7152 + 0.2848 * g,
                    0.0722 - 0.0722 * g,
                ],
                [
                    0.2126 - 0.2126 * g,
                    0.7152 - 0.7152 * g,
                    0.0722 + 0.9278 * g,
                ],
            ])
        }
        Filter::Sepia(a) => {
            let g = 1.0 - a.clamp(0.0, 1.0);
            rows([
                [0.393 + 0.607 * g, 0.769 - 0.769 * g, 0.189 - 0.189 * g],
                [0.349 - 0.349 * g, 0.686 + 0.314 * g, 0.168 - 0.168 * g],
                [0.272 - 0.272 * g, 0.534 - 0.534 * g, 0.131 + 0.869 * g],
            ])
        }
        Filter::Saturate(s) => rows([
            [0.213 + 0.787 * s, 0.715 - 0.715 * s, 0.072 - 0.072 * s],
            [0.213 - 0.213 * s, 0.715 + 0.285 * s, 0.072 - 0.072 * s],
            [0.213 - 0.213 * s, 0.715 - 0.715 * s, 0.072 + 0.928 * s],
        ]),
        Filter::HueRotate(deg) => {
            let (s, c) = deg.to_radians().sin_cos();
            rows([
                [
                    0.213 + 0.787 * c - 0.213 * s,
                    0.715 - 0.715 * c - 0.715 * s,
                    0.072 - 0.072 * c + 0.928 * s,
                ],
                [
                    0.213 - 0.213 * c + 0.143 * s,
                    0.715 + 0.285 * c + 0.140 * s,
                    0.072 - 0.072 * c - 0.283 * s,
                ],
                [
                    0.213 - 0.213 * c - 0.787 * s,
                    0.715 - 0.715 * c + 0.715 * s,
                    0.072 + 0.928 * c + 0.072 * s,
                ],
            ])
        }
        Filter::Blur(_) | Filter::Opacity(_) | Filter::DropShadow { .. } => return None,
    })
}

/// Run a colour matrix over the straight colour of every pixel.
fn recolour(frame: &mut Frame, m: &[[f32; 4]; 3]) {
    // pages are mostly runs of one colour: remember the last answer
    let (mut from, mut to) = ([0u8; 4], [0u8; 4]);
    for p in frame.pixels.chunks_exact_mut(4) {
        let now = [p[0], p[1], p[2], p[3]];
        if now[3] == 0 {
            continue;
        }
        if now != from {
            let a = now[3] as f32;
            let c = [0, 1, 2].map(|i| (now[i] as f32 / a).min(1.0));
            let out = m.map(|r| {
                let v = r[0] * c[0] + r[1] * c[1] + r[2] * c[2] + r[3];
                (v.clamp(0.0, 1.0) * a + 0.5) as u8
            });
            from = now;
            to = [out[0], out[1], out[2], now[3]];
        }
        p.copy_from_slice(&to);
    }
}

/// Blur a premultiplied frame by a Gaussian of deviation `sigma`.
pub fn blur(frame: &mut Frame, sigma: f32, edge: Edge) {
    let (w, h) = (frame.width as usize, frame.height as usize);
    if sigma < 0.3 || w == 0 || h == 0 {
        return;
    }
    // a wide blur has no detail left: do it on a smaller copy
    let k = ((sigma / 4.0) as usize).clamp(1, 8);
    if k > 1 && w >= 2 * k && h >= 2 * k {
        let (mut small, sw, sh) = shrink(&frame.pixels, w, h, k);
        boxes(&mut small, sw, sh, sigma / k as f32, edge);
        grow(&small, sw, sh, k, &mut frame.pixels, w, h);
    } else {
        boxes(&mut frame.pixels, w, h, sigma, edge);
    }
}

/// Average `k` by `k` blocks. A block cut off by the right or bottom edge
/// counts the missing pixels as transparent.
fn shrink(src: &[u8], w: usize, h: usize, k: usize) -> (Vec<u8>, usize, usize) {
    let (sw, sh) = (w.div_ceil(k), h.div_ceil(k));
    let mut sum = vec![0u32; sw * sh * 4];
    for y in 0..h {
        let row = &mut sum[y / k * sw * 4..][..sw * 4];
        for (x, p) in src[y * w * 4..][..w * 4].chunks_exact(4).enumerate() {
            for (s, &v) in row[x / k * 4..][..4].iter_mut().zip(p) {
                *s += v as u32;
            }
        }
    }
    let n = (k * k) as u32;
    let out = sum.iter().map(|&s| ((s + n / 2) / n) as u8).collect();
    (out, sw, sh)
}

/// Scale a shrunk frame back up, bilinearly.
fn grow(src: &[u8], sw: usize, sh: usize, k: usize, dst: &mut [u8], w: usize, h: usize) {
    // for each output column or row: the two source ones and the weight of
    // the second, out of 256
    let taps = |n: usize, sn: usize| -> Vec<(usize, usize, u32)> {
        (0..n)
            .map(|i| {
                let u = ((i as f32 + 0.5) / k as f32 - 0.5).max(0.0);
                let a = (u as usize).min(sn - 1);
                (
                    a,
                    (a + 1).min(sn - 1),
                    ((u - a as f32) * 256.0).min(256.0) as u32,
                )
            })
            .collect()
    };
    let (xs, ys) = (taps(w, sw), taps(h, sh));
    for (y, &(y0, y1, ty)) in ys.iter().enumerate() {
        let (r0, r1) = (&src[y0 * sw * 4..], &src[y1 * sw * 4..]);
        let row = &mut dst[y * w * 4..][..w * 4];
        for (p, &(x0, x1, tx)) in row.chunks_exact_mut(4).zip(&xs) {
            for c in 0..4 {
                let a = r0[x0 * 4 + c] as u32 * (256 - tx) + r0[x1 * 4 + c] as u32 * tx;
                let b = r1[x0 * 4 + c] as u32 * (256 - tx) + r1[x1 * 4 + c] as u32 * tx;
                p[c] = ((a * (256 - ty) + b * ty + 32768) >> 16) as u8;
            }
        }
    }
}

/// The sample a blur reads at `i` of `n`; `None` for transparent.
#[inline]
fn at(i: isize, n: usize, edge: Edge) -> Option<usize> {
    let n = n as isize;
    if (0..n).contains(&i) {
        return Some(i as usize);
    }
    match edge {
        Edge::Transparent => None,
        Edge::Mirror => {
            let m = i.rem_euclid(2 * n);
            Some(if m < n { m } else { 2 * n - 1 - m } as usize)
        }
    }
}

/// Three box passes each way, close to a Gaussian.
fn boxes(px: &mut [u8], w: usize, h: usize, sigma: f32, edge: Edge) {
    let mut other = vec![0u8; px.len()];
    let mut sums = vec![0u32; w * 4];
    for size in box_sizes(sigma) {
        let r = (size / 2) as isize;
        // sum * inv >> 24 divides by size; 255 * size * inv stays in u32
        let inv = (1u32 << 24) / size as u32;
        let div = |s: u32| ((s * inv + (1 << 23)) >> 24) as u8;
        // along the rows: px to other
        for (src, dst) in px.chunks_exact(w * 4).zip(other.chunks_exact_mut(w * 4)) {
            let mut sum = [0u32; 4];
            for i in -r..=r {
                if let Some(i) = at(i, w, edge) {
                    for c in 0..4 {
                        sum[c] += src[i * 4 + c] as u32;
                    }
                }
            }
            for x in 0..w as isize {
                for c in 0..4 {
                    dst[x as usize * 4 + c] = div(sum[c]);
                }
                if let Some(i) = at(x + r + 1, w, edge) {
                    for c in 0..4 {
                        sum[c] += src[i * 4 + c] as u32;
                    }
                }
                if let Some(i) = at(x - r, w, edge) {
                    for c in 0..4 {
                        sum[c] -= src[i * 4 + c] as u32;
                    }
                }
            }
        }
        // down the columns, a row of running sums at a time: other to px
        sums.fill(0);
        let row = |i: usize| &other[i * w * 4..][..w * 4];
        for i in -r..=r {
            if let Some(i) = at(i, h, edge) {
                for (s, &v) in sums.iter_mut().zip(row(i)) {
                    *s += v as u32;
                }
            }
        }
        for y in 0..h as isize {
            for (d, &s) in px[y as usize * w * 4..][..w * 4].iter_mut().zip(&sums) {
                *d = div(s);
            }
            if let Some(i) = at(y + r + 1, h, edge) {
                for (s, &v) in sums.iter_mut().zip(row(i)) {
                    *s += v as u32;
                }
            }
            if let Some(i) = at(y - r, h, edge) {
                for (s, &v) in sums.iter_mut().zip(row(i)) {
                    *s -= v as u32;
                }
            }
        }
    }
}

/// Put a blurred, offset, one-colour copy of the frame's shape under it.
fn drop_shadow(frame: &mut Frame, dx: i32, dy: i32, sigma: f32, color: Color) {
    if color.a == 0 {
        return;
    }
    let (w, h) = (frame.width as i64, frame.height as i64);
    let mut shadow = Frame::filled(frame.width, frame.height, [0, 0, 0, 0]);
    for y in (dy as i64).max(0)..(h + dy as i64).min(h) {
        for x in (dx as i64).max(0)..(w + dx as i64).min(w) {
            let from = ((y - dy as i64) * w + x - dx as i64) as usize * 4;
            let a = (frame.pixels[from + 3] as u32 * color.a as u32 + 127) / 255;
            if a == 0 {
                continue;
            }
            let to = (y * w + x) as usize * 4;
            let mul = |c: u8| ((c as u32 * a + 127) / 255) as u8;
            shadow.pixels[to..to + 4].copy_from_slice(&[
                mul(color.r),
                mul(color.g),
                mul(color.b),
                a as u8,
            ]);
        }
    }
    blur(&mut shadow, sigma, Edge::Transparent);
    for (p, s) in frame
        .pixels
        .chunks_exact_mut(4)
        .zip(shadow.pixels.chunks_exact(4))
    {
        let ia = 255 - p[3] as u32;
        for c in 0..4 {
            p[c] = (p[c] as u32 + (s[c] as u32 * ia + 127) / 255).min(255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dot(w: u32, x: u32, y: u32) -> Frame {
        let mut f = Frame::filled(w, w, [0, 0, 0, 0]);
        let i = ((y * w + x) * 4) as usize;
        f.pixels[i..i + 4].copy_from_slice(&[255, 0, 0, 255]);
        f
    }

    fn px(f: &Frame, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * f.width + x) * 4) as usize;
        [0, 1, 2, 3].map(|c| f.pixels[i + c])
    }

    #[test]
    fn colour_functions_keep_alpha() {
        let run = |f: Filter| {
            let mut fr = Frame::filled(1, 1, [128, 64, 0, 128]);
            apply(&mut fr, &[f], Edge::Transparent);
            px(&fr, 0, 0)
        };
        assert_eq!(run(Filter::Invert(1.0)), [0, 64, 128, 128]);
        assert_eq!(run(Filter::Brightness(0.0)), [0, 0, 0, 128]);
        let [r, g, b, a] = run(Filter::Grayscale(1.0));
        assert_eq!((r, g, a), (g, b, 128));
        assert_eq!(run(Filter::HueRotate(0.0)), [128, 64, 0, 128]);
        assert_eq!(run(Filter::Opacity(0.5)), [64, 32, 0, 64]);
    }

    #[test]
    fn a_blur_spreads_and_keeps_the_total() {
        let total = |f: &Frame| f.pixels.chunks(4).map(|p| p[3] as u32).sum::<u32>();
        // narrow (full size) and wide (on a smaller copy)
        for sigma in [1.0f32, 9.0] {
            let mut f = Frame::filled(80, 80, [0, 0, 0, 0]);
            for y in 30..50 {
                for x in 30..50 {
                    f.pixels[(y * 80 + x) * 4 + 3] = 255;
                }
            }
            let before = total(&f);
            apply(&mut f, &[Filter::Blur(sigma)], Edge::Transparent);
            assert!(before.abs_diff(total(&f)) < before / 20, "{sigma}");
            assert!(px(&f, 29, 40)[3] > 0 && px(&f, 30, 40)[3] < 200, "{sigma}");
        }
    }

    #[test]
    fn mirrored_edges_do_not_fade() {
        let mut f = Frame::filled(20, 20, [10, 20, 30, 255]);
        apply(&mut f, &[Filter::Blur(3.0)], Edge::Mirror);
        assert_eq!(px(&f, 0, 0), [10, 20, 30, 255]);
        let mut f = Frame::filled(20, 20, [10, 20, 30, 255]);
        apply(&mut f, &[Filter::Blur(3.0)], Edge::Transparent);
        assert!(px(&f, 0, 0)[3] < 128);
    }

    #[test]
    fn a_drop_shadow_goes_under_the_shape() {
        let mut f = dot(8, 1, 1);
        let shadow = Filter::DropShadow {
            dx: 3,
            dy: 2,
            sigma: 0.0,
            color: Color::rgb(0, 0, 255),
        };
        apply(&mut f, &[shadow], Edge::Transparent);
        assert_eq!(px(&f, 1, 1), [255, 0, 0, 255]);
        assert_eq!(px(&f, 4, 3), [0, 0, 255, 255]);
        assert_eq!(px(&f, 2, 2)[3], 0);
        assert_eq!(reach(&[shadow, Filter::Blur(2.0)]), 9);
    }
}
