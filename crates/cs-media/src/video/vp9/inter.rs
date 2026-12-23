//! Prediction from pictures of another size than the current one. Those of
//! the same size use `mc`.

use super::super::mc::{self, Block, Filter};
use super::super::Plane;

/// How positions map to a picture of another size, in 14-bit fractions.
#[derive(Clone, Copy)]
pub struct Scale {
    x: i64,
    y: i64,
}

impl Scale {
    /// `None` if a picture `from` can't predict one of size `to`.
    pub fn new(from: (usize, usize), to: (usize, usize)) -> Option<Scale> {
        let valid = |from: usize, to: usize| 2 * to >= from && to <= 16 * from;
        (valid(from.0, to.0) && valid(from.1, to.1)).then(|| Scale {
            x: ((from.0 << 14) / to.0) as i64,
            y: ((from.1 << 14) / to.1) as i64,
        })
    }

    pub fn same(self) -> bool {
        self.x == 1 << 14 && self.y == 1 << 14
    }
}

/// Room for the pixels a scaled block needs: up to twice its size and the
/// filter's reach.
const MAX: usize = 64 * 2 + 16;

/// Predict `b` of plane `src`, where `at` is its place in the luma plane
/// (as libvpx counts it) and `mv` its vector (x, y) in sixteenths.
#[allow(clippy::too_many_arguments)]
pub fn scaled<const AVG: bool>(
    src: &Plane,
    s: Scale,
    b: Block,
    at: (i64, i64),
    mv: (i64, i64),
    filters: &[Filter; 16],
    dst: &mut [u8],
    stride: usize,
) {
    let axis = |scale: i64, start: isize, at: i64, mv: i64| {
        let by = |v: i64| (v * scale) >> 14;
        // the start is rounded to a pixel, its fraction comes from `at`
        let mv = by(mv) + (by(at << 4) & 15);
        (
            by(start as i64) + (mv >> 4),
            (mv & 15) as usize,
            by(16) as usize,
        )
    };
    let (x, fx, dx) = axis(s.x, b.x, at.0, mv.0);
    let (y, fy, dy) = axis(s.y, b.y, at.1, mv.1);
    let need = |n: usize, f: usize, d: usize| (((n - 1) * d + f) >> 4) + 8;
    let (w, h) = (need(b.w, fx, dx).min(MAX), need(b.h, fy, dy).min(MAX));
    let mut around = [0; MAX * MAX];
    let from = Block {
        x: (x as isize).clamp(-1024, src.width as isize + 1024) - 3,
        y: (y as isize).clamp(-1024, src.height as isize + 1024) - 3,
        w,
        h,
    };
    mc::copy_clamped(src, from, &mut around);
    // the columns first
    let mut mid = [0u8; 64 * MAX];
    for (row, m) in around
        .chunks_exact(w)
        .zip(mid.chunks_exact_mut(b.w))
        .take(h)
    {
        for (i, m) in m.iter_mut().enumerate() {
            let p = fx + i * dx;
            *m = taps(|k| row[(p >> 4) + k], &filters[p & 15]);
        }
    }
    for (j, d) in dst.chunks_mut(stride).take(b.h).enumerate() {
        let p = fy + j * dy;
        let rows = &mid[(p >> 4) * b.w..];
        for (i, d) in d[..b.w].iter_mut().enumerate() {
            let v = taps(|k| rows[k * b.w + i], &filters[p & 15]);
            *d = if AVG {
                ((*d as u16 + v as u16 + 1) >> 1) as u8
            } else {
                v
            };
        }
    }
}

#[inline(always)]
fn taps(p: impl Fn(usize) -> u8, f: &Filter) -> u8 {
    let sum: i32 = (0..8).map(|k| p(k) as i32 * f[k] as i32).sum();
    ((sum + 64) >> 7).clamp(0, 255) as u8
}
