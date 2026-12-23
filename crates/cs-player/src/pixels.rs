//! Pictures from the decoder's planes to RGBA, made smaller on the way when
//! they are shown smaller.

use cs_media::video::{Frame, Matrix, Plane};

/// A picture to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// Opaque RGBA.
    pub rgba: Vec<u8>,
}

/// Fixed-point bits of the colour coefficients.
const BITS: i32 = 14;

struct Coeffs {
    black: i32,
    y: i32,
    rv: i32,
    gu: i32,
    gv: i32,
    bu: i32,
}

fn coeffs(f: &Frame) -> Coeffs {
    let (kr, kb) = match f.matrix {
        Matrix::Bt709 => (0.2126, 0.0722),
        Matrix::Bt2020 => (0.2627, 0.0593),
        _ => (0.299, 0.114),
    };
    let kg = 1.0 - kr - kb;
    let (black, ys, cs) = if f.full_range {
        (0, 1.0, 1.0)
    } else {
        (16, 255.0 / 219.0, 255.0 / 224.0)
    };
    let fix = |v: f64| (v * (1 << BITS) as f64).round() as i32;
    Coeffs {
        black,
        y: fix(ys),
        rv: fix(2.0 * (1.0 - kr) * cs),
        gu: fix(-2.0 * (1.0 - kb) * kb / kg * cs),
        gv: fix(-2.0 * (1.0 - kr) * kr / kg * cs),
        bu: fix(2.0 * (1.0 - kb) * cs),
    }
}

/// One row of `p` with every value the mean of `kx` by `ky` source values.
/// `x` and `y` are in the smaller picture.
fn shrink_row(p: &Plane, y: usize, kx: usize, ky: usize, out: &mut [u8], sums: &mut Vec<u32>) {
    let rows = y * ky..((y + 1) * ky).min(p.height).max(y * ky + 1);
    let row = |j: usize| &p.data[j.min(p.height - 1) * p.stride..][..p.width];
    if kx == 1 && ky == 1 {
        let r = row(y);
        let n = out.len().min(r.len());
        out[..n].copy_from_slice(&r[..n]);
        out[n..].fill(r[r.len() - 1]);
        return;
    }
    sums.clear();
    sums.resize(out.len(), 0);
    let count = (kx * rows.len()) as u32;
    for j in rows {
        let r = row(j);
        for (i, s) in sums.iter_mut().enumerate() {
            let from = (i * kx).min(r.len() - 1);
            let part = &r[from..(from + kx).min(r.len())];
            let sum: u32 = part.iter().map(|&v| v as u32).sum();
            *s += sum + (kx - part.len()) as u32 * r[r.len() - 1] as u32;
        }
    }
    for (o, s) in out.iter_mut().zip(sums) {
        *o = ((*s + count / 2) / count) as u8;
    }
}

/// `f` as RGBA. If it is at least twice as large as `target` (width and
/// height in pixels), it is made smaller by a whole factor, but never
/// smaller than `target`.
pub(crate) fn convert(f: &Frame, target: Option<(u32, u32)>) -> Picture {
    let k = match target {
        Some((w, h)) if w > 0 && h > 0 => (f.width / w as usize)
            .min(f.height / h as usize)
            .clamp(1, 16),
        _ => 1,
    };
    let (w, h) = ((f.width / k).max(1), (f.height / k).max(1));
    let mut rgba = vec![255u8; w * h * 4];
    let c = coeffs(f);
    let (sx, sy) = (f.subsample.0 as usize, f.subsample.1 as usize);
    // source values per output pixel in the chroma planes; below one, a
    // value serves two pixels
    let half = |k: usize, s: usize| {
        if s == 0 {
            (k, 0)
        } else if k == 1 {
            (1, 1)
        } else {
            (k / 2, 0)
        }
    };
    let ((ckx, dx), (cky, dy)) = (half(k, sx), half(k, sy));
    // (an odd factor over halved planes drifts by less than a pixel in k)
    let exact = |k: usize, s: usize| s == 0 || k == 1 || k % 2 == 0;
    let cw = w.div_ceil(1 << dx);
    let (mut ys, mut us, mut vs) = (vec![0u8; w], vec![0u8; cw], vec![0u8; cw]);
    let mut sums = Vec::new();
    let mut last = usize::MAX;
    for (y, out) in rgba.chunks_exact_mut(w * 4).enumerate() {
        shrink_row(&f.planes[0], y, k, k, &mut ys, &mut sums);
        let cy = y >> dy;
        if cy != last {
            last = cy;
            for (p, row) in [(1, &mut us), (2, &mut vs)] {
                if exact(k, sx) && exact(k, sy) {
                    shrink_row(&f.planes[p], cy, ckx, cky, row, &mut sums);
                } else {
                    // one value from the middle of each block
                    let p = &f.planes[p];
                    let j = (((2 * y + 1) * k / 2) >> sy).min(p.height - 1);
                    let r = &p.data[j * p.stride..][..p.width];
                    for (x, v) in row.iter_mut().enumerate() {
                        *v = r[(((2 * x + 1) * k / 2) >> sx).min(r.len() - 1)];
                    }
                }
            }
        }
        if f.matrix == Matrix::Rgb {
            for (x, o) in out.chunks_exact_mut(4).enumerate() {
                (o[0], o[1], o[2]) = (vs[x >> dx], ys[x], us[x >> dx]);
            }
            continue;
        }
        let pixel = |o: &mut [u8], y: u8, u: u8, v: u8| {
            let y = (y as i32 - c.black) * c.y + (1 << (BITS - 1));
            let (u, v) = (u as i32 - 128, v as i32 - 128);
            let to = |v: i32| (v >> BITS).clamp(0, 255) as u8;
            o[0] = to(y + c.rv * v);
            o[1] = to(y + c.gu * u + c.gv * v);
            o[2] = to(y + c.bu * u);
        };
        if dx == 1 {
            for (((o, y), &u), &v) in out.chunks_mut(8).zip(ys.chunks(2)).zip(&us).zip(&vs) {
                pixel(&mut o[..4], y[0], u, v);
                if let (Some(o), Some(&y)) = (o.get_mut(4..8), y.get(1)) {
                    pixel(o, y, u, v);
                }
            }
        } else {
            for (((o, &y), &u), &v) in out.chunks_exact_mut(4).zip(&ys).zip(&us).zip(&vs) {
                pixel(o, y, u, v);
            }
        }
    }
    Picture {
        width: w as u32,
        height: h as u32,
        rgba,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plane(w: usize, h: usize, f: impl Fn(usize, usize) -> u8) -> Plane {
        Plane {
            data: (0..w * h).map(|i| f(i % w, i / w)).collect(),
            stride: w,
            width: w,
            height: h,
        }
    }

    fn frame(w: usize, h: usize, sub: (bool, bool), yuv: [u8; 3]) -> Frame {
        let half = |v: usize, s: bool| if s { v.div_ceil(2) } else { v };
        let (cw, ch) = (half(w, sub.0), half(h, sub.1));
        Frame {
            width: w,
            height: h,
            planes: [
                plane(w, h, |_, _| yuv[0]),
                plane(cw, ch, |_, _| yuv[1]),
                plane(cw, ch, |_, _| yuv[2]),
            ],
            subsample: sub,
            ..Frame::default()
        }
    }

    #[test]
    fn colours() {
        for (yuv, rgb) in [
            ([16, 128, 128], [0, 0, 0]),
            ([235, 128, 128], [255, 255, 255]),
            ([81, 90, 240], [255, 0, 0]),
            ([145, 54, 34], [0, 255, 0]),
            ([41, 240, 110], [0, 0, 255]),
        ] {
            for sub in [(true, true), (false, false), (true, false), (false, true)] {
                for target in [None, Some((3, 3)), Some((2, 2)), Some((1, 1))] {
                    let p = convert(&frame(7, 7, sub, yuv), target);
                    assert_eq!(p.rgba.len(), (p.width * p.height * 4) as usize);
                    for px in p.rgba.chunks(4) {
                        for i in 0..3 {
                            let d = px[i].abs_diff(rgb[i]);
                            assert!(d <= 2, "{yuv:?} {sub:?} {target:?}: {px:?}");
                        }
                        assert_eq!(px[3], 255);
                    }
                }
            }
        }
        // the same numbers mean another green in HD video
        let mut f = frame(2, 2, (true, true), [173, 42, 26]);
        f.matrix = Matrix::Bt709;
        let px = &convert(&f, None).rgba[..3];
        assert!(px[0] <= 2 && px[1] >= 253 && px[2] <= 2, "{px:?}");
    }

    #[test]
    fn shrinking_takes_the_mean() {
        let mut f = frame(8, 8, (true, true), [0, 128, 128]);
        f.full_range = true;
        f.planes[0] = plane(8, 8, |x, y| if (x + y) % 2 == 0 { 0 } else { 200 });
        let p = convert(&f, Some((4, 4)));
        assert_eq!((p.width, p.height), (4, 4));
        assert!(p.rgba.chunks(4).all(|p| p == [100, 100, 100, 255]));
        // not smaller than what is asked for
        assert_eq!(convert(&f, Some((5, 5))).width, 8);
    }
}
