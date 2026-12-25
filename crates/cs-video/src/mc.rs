//! Motion compensation: a block of an earlier picture, moved by a fraction
//! of a pixel with 8-tap filters. VP8's 6-tap and bilinear filters are the
//! same thing with zeros at the ends.

use super::Plane;

pub type Filter = [i16; 8];

/// The largest block, and the rows the vertical filter needs around it.
const MAX: usize = 64;
const TAPS: usize = 8;

/// `a[3]` and `a[4]` are the big taps: added last, saturating, the total
/// is right wherever it fits a pixel.
#[inline(always)]
fn apply(p: [i16; 8], f: &Filter) -> u8 {
    let outer = 64i16
        .wrapping_add(p[0].wrapping_mul(f[0]))
        .wrapping_add(p[1].wrapping_mul(f[1]))
        .wrapping_add(p[2].wrapping_mul(f[2]))
        .wrapping_add(p[5].wrapping_mul(f[5]))
        .wrapping_add(p[6].wrapping_mul(f[6]))
        .wrapping_add(p[7].wrapping_mul(f[7]));
    let (a, b) = (p[3].wrapping_mul(f[3]), p[4].wrapping_mul(f[4]));
    let sum = outer.saturating_add(a.min(b)).saturating_add(a.max(b));
    (sum >> 7).clamp(0, 255) as u8
}

#[inline(always)]
fn store<const AVG: bool>(d: &mut u8, v: u8) {
    *d = if AVG {
        ((*d as u16 + v as u16 + 1) >> 1) as u8
    } else {
        v
    };
}

#[inline(always)]
fn row_h<const AVG: bool>(src: &[u8], f: &Filter, dst: &mut [u8]) {
    let w = dst.len();
    let s = &src[..w + TAPS - 1];
    let t: [&[u8]; 8] = std::array::from_fn(|i| &s[i..i + w]);
    for i in 0..w {
        let p = std::array::from_fn(|k| t[k][i] as i16);
        store::<AVG>(&mut dst[i], apply(p, f));
    }
}

#[inline(always)]
fn row_v<const AVG: bool>(src: &[u8], stride: usize, f: &Filter, dst: &mut [u8]) {
    let w = dst.len();
    let t: [&[u8]; 8] = std::array::from_fn(|i| &src[i * stride..i * stride + w]);
    for i in 0..w {
        let p = std::array::from_fn(|k| t[k][i] as i16);
        store::<AVG>(&mut dst[i], apply(p, f));
    }
}

/// Where a block comes from: its top left pixel, and its size.
#[derive(Clone, Copy)]
pub struct Block {
    pub x: isize,
    pub y: isize,
    pub w: usize,
    pub h: usize,
}

/// Copy `b` out of `src`, repeating the picture's edge pixels outside it.
pub fn copy_clamped(src: &Plane, b: Block, out: &mut [u8]) {
    let (maxx, maxy) = (src.width as isize - 1, src.height as isize - 1);
    // the columns that lie inside the picture
    let left = (-b.x).clamp(0, b.w as isize) as usize;
    let right = (maxx + 1 - b.x).clamp(left as isize, b.w as isize) as usize;
    for (j, row) in out.chunks_exact_mut(b.w).take(b.h).enumerate() {
        let y = (b.y + j as isize).clamp(0, maxy) as usize * src.stride;
        let line = &src.data[y..y + src.width];
        row[..left].fill(line[0]);
        if left < right {
            let s = (b.x + left as isize) as usize;
            row[left..right].copy_from_slice(&line[s..s + right - left]);
        }
        row[right..].fill(line[maxx as usize]);
    }
}

/// Predict block `b` into `dst`. `fx` and `fy` are `None` for whole pixels.
/// With `AVG`, the result is averaged with what `dst` holds. The width is
/// 4, 8, 16, 32 or 64.
pub fn predict<const AVG: bool>(
    src: &Plane,
    b: Block,
    fx: Option<&Filter>,
    fy: Option<&Filter>,
    dst: &mut [u8],
    stride: usize,
) {
    // vectors far outside the picture all read its edge
    let around = Block {
        x: b.x.clamp(-1024, src.width as isize + 1024) - BEFORE as isize,
        y: b.y.clamp(-1024, src.height as isize + 1024) - BEFORE as isize,
        w: b.w + TAPS - 1,
        h: b.h + TAPS - 1,
    };
    let inside = around.x >= 0
        && around.y >= 0
        && around.x as usize + around.w <= src.width
        && around.y as usize + around.h <= src.height;
    if inside {
        let at = around.y as usize * src.stride + around.x as usize;
        filter::<AVG>(&src.data[at..], src.stride, b, fx, fy, dst, stride);
    } else {
        let mut edge = [0u8; (MAX + TAPS) * (MAX + TAPS)];
        copy_clamped(src, around, &mut edge);
        filter::<AVG>(&edge, around.w, b, fx, fy, dst, stride);
    }
}

/// How far `s` starts above and left of the block in `filter`.
const BEFORE: usize = TAPS / 2 - 1;

fn filter<const AVG: bool>(
    s: &[u8],
    ss: usize,
    b: Block,
    fx: Option<&Filter>,
    fy: Option<&Filter>,
    dst: &mut [u8],
    stride: usize,
) {
    match b.w {
        4 => filter_width::<AVG, 4>(s, ss, b.h, fx, fy, dst, stride),
        8 => filter_width::<AVG, 8>(s, ss, b.h, fx, fy, dst, stride),
        w => {
            for x in (0..w).step_by(16) {
                filter_width::<AVG, 16>(&s[x..], ss, b.h, fx, fy, &mut dst[x..], stride);
            }
        }
    }
}

fn filter_width<const AVG: bool, const W: usize>(
    s: &[u8],
    ss: usize,
    h: usize,
    fx: Option<&Filter>,
    fy: Option<&Filter>,
    dst: &mut [u8],
    stride: usize,
) {
    let rows = dst.chunks_mut(stride).take(h).map(|r| {
        let r: &mut [u8; W] = r.first_chunk_mut().unwrap();
        r
    });
    match (fx, fy) {
        (None, None) => {
            for (j, d) in rows.enumerate() {
                let s: &[u8; W] = s[(j + BEFORE) * ss + BEFORE..].first_chunk().unwrap();
                if AVG {
                    for (d, &v) in d.iter_mut().zip(s) {
                        store::<true>(d, v);
                    }
                } else {
                    *d = *s;
                }
            }
        }
        (Some(f), None) => {
            for (j, d) in rows.enumerate() {
                row_h::<AVG>(&s[(j + BEFORE) * ss..], f, d);
            }
        }
        (None, Some(f)) => {
            for (j, d) in rows.enumerate() {
                row_v::<AVG>(&s[j * ss + BEFORE..], ss, f, d);
            }
        }
        (Some(fx), Some(fy)) => {
            let mut mid = [[0u8; W]; MAX + TAPS];
            for (j, m) in mid[..h + TAPS - 1].iter_mut().enumerate() {
                row_h::<false>(&s[j * ss..], fx, m);
            }
            for (j, d) in rows.enumerate() {
                row_v::<AVG>(&mid.as_flattened()[j * W..], W, fy, d);
            }
        }
    }
}
