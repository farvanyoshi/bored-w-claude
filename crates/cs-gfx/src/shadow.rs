//! Blurred masks for shadows: a coverage mask is drawn with the normal
//! canvas calls, blurred (three box passes, close to a Gaussian), and
//! used to fill a colour.

use crate::{blend, Canvas, Color};
use cs_api::{Frame, Rect};

/// Largest mask (in pixels) the shadow code asks for.
pub const MAX_MASK_PIXELS: usize = 64 << 20;

/// A coverage mask: draw white shapes with `draw` on black; the result is
/// the red channel (one byte per pixel, `w * h`).
pub fn shape_mask(w: usize, h: usize, draw: impl FnOnce(&mut Canvas)) -> Vec<u8> {
    if w == 0 || h == 0 || w.saturating_mul(h) > MAX_MASK_PIXELS {
        return Vec::new();
    }
    let mut f = Frame::filled(w as u32, h as u32, [0, 0, 0, 255]);
    draw(&mut Canvas::new(&mut f));
    f.pixels.chunks_exact(4).map(|p| p[0]).collect()
}

/// Box sizes of three passes that approximate a Gaussian of `sigma`.
pub(crate) fn box_sizes(sigma: f32) -> [usize; 3] {
    let n = 3.0f32;
    let ideal = (12.0 * sigma * sigma / n + 1.0).sqrt();
    let mut wl = ideal.floor() as usize;
    if wl % 2 == 0 {
        wl -= 1;
    }
    let wl = wl.max(1);
    let wu = wl + 2;
    let (a, b) = (wl as f32, sigma * sigma);
    let m = ((12.0 * b - n * a * a - 4.0 * n * a - 3.0 * n) / (-4.0 * a - 4.0)).round();
    let m = m.clamp(0.0, 3.0) as usize;
    [0, 1, 2].map(|i| if i < m { wl } else { wu })
}

/// One box blur pass along a line of samples (zero outside the line).
fn box_line(src: &[f32], dst: &mut [f32], size: usize) {
    let r = (size / 2) as isize;
    let inv = 1.0 / size as f32;
    let at = |i: isize| -> f32 { usize::try_from(i).map_or(0.0, |i| *src.get(i).unwrap_or(&0.0)) };
    let mut sum: f32 = (-r..=r).map(at).sum();
    for (i, d) in dst.iter_mut().enumerate() {
        *d = sum * inv;
        sum += at(i as isize + r + 1) - at(i as isize - r);
    }
}

/// The same pass down all columns of rows of `w` samples, a row at a time.
fn box_columns(src: &[f32], dst: &mut [f32], w: usize, size: usize) {
    let r = (size / 2) as isize;
    let inv = 1.0 / size as f32;
    let zeros = vec![0.0; w];
    let row = |i: isize| match usize::try_from(i) {
        Ok(i) if i * w < src.len() => &src[i * w..][..w],
        _ => &zeros[..],
    };
    let mut sums = vec![0.0f32; w];
    for i in -r..=r {
        for (s, v) in sums.iter_mut().zip(row(i)) {
            *s += v;
        }
    }
    for (i, d) in dst.chunks_exact_mut(w).enumerate() {
        let (next, last) = (row(i as isize + r + 1), row(i as isize - r));
        for (((d, s), n), l) in d.iter_mut().zip(&mut sums).zip(next).zip(last) {
            *d = *s * inv;
            *s += n - l;
        }
    }
}

/// Blur an 8-bit mask of `w * h` pixels by a Gaussian of deviation `sigma`
/// (about half the CSS blur radius); the mask must have room for the tail.
pub fn blur_mask(m: &mut [u8], w: usize, h: usize, sigma: f32) {
    if sigma < 0.3 || w == 0 || h == 0 || m.len() != w * h {
        return;
    }
    let mut a: Vec<f32> = m.iter().map(|&v| v as f32).collect();
    let mut b = vec![0.0f32; a.len()];
    for size in box_sizes(sigma.min(1000.0)) {
        for (a, b) in a.chunks_exact(w).zip(b.chunks_exact_mut(w)) {
            box_line(a, b, size);
        }
        box_columns(&b, &mut a, w, size);
    }
    for (o, v) in m.iter_mut().zip(&a) {
        *o = (v + 0.5).clamp(0.0, 255.0) as u8;
    }
}

impl Canvas<'_> {
    /// Fill `c` through a `w * h` coverage mask whose top left is at device
    /// pixel (`x`, `y`), clipped like everything else.
    pub fn fill_mask(&mut self, x: i32, y: i32, w: usize, h: usize, mask: &[u8], c: Color) {
        let area = Rect::new(x, y, w as i32, h as i32);
        if mask.len() != w * h
            || c.a == 0
            || self.note(area, |k| {
                k.n(22).color(c).bytes(mask);
            })
        {
            return;
        }
        let clip = self.clip();
        let stride = self.frame.width as usize * 4;
        let (x0, x1) = (clip.x.max(x), clip.right().min(x + w as i32));
        for py in clip.y.max(y)..clip.bottom().min(y + h as i32) {
            let row = &mut self.frame.pixels[py as usize * stride..][..stride];
            let m = &mask[(py - y) as usize * w..][..w];
            for px in x0..x1 {
                let cov = m[(px - x) as usize] as u32;
                if cov != 0 {
                    blend(&mut row[px as usize * 4..][..4], c, cov);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RectF;

    #[test]
    fn blur_keeps_the_total_and_spreads_an_edge() {
        let (w, h) = (80, 80);
        let mut m = shape_mask(w, h, |c| {
            c.fill_rect(
                RectF::new(30.0, 30.0, 20.0, 20.0),
                Color::rgba(255, 255, 255, 255),
            )
        });
        let before: u32 = m.iter().map(|&v| v as u32).sum();
        blur_mask(&mut m, w, h, 4.0);
        let after: u32 = m.iter().map(|&v| v as u32).sum();
        assert!(before.abs_diff(after) < before / 50, "{before} {after}");
        // the edge is now about half strength, the centre still full
        let edge = m[40 * w + 30] as i32;
        assert!((edge - 128).abs() < 30, "edge {edge}");
        assert!(m[40 * w + 40] > 235);
        assert!(m[40 * w + 20] > 0 && m[40 * w + 20] < 60);
    }

    #[test]
    fn zero_sigma_is_the_identity() {
        let mut m = vec![0, 255, 0, 0];
        blur_mask(&mut m, 2, 2, 0.0);
        assert_eq!(m, vec![0, 255, 0, 0]);
    }
}
