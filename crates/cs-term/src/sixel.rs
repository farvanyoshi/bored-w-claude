//! Sixel encoder.
//!
//! A Sixel image is `ESC P p1;p2;p3 q <data> ESC \`. The data is drawn in
//! horizontal *bands* six pixels tall. Inside a band, `#n` selects color
//! register *n*, then every character from `?` (0x3F) to `~` (0x7E) paints
//! one column: its value minus 0x3F is a 6-bit mask of which of the six
//! pixels in that column take the current color. `!k c` repeats `c` k
//! times, `$` returns to the left edge of the band (to paint another
//! color over it) and `-` moves down to the next band.
//!
//! We quantize to a **fixed palette** (a 6×6×6 color cube plus a 40-step
//! gray ramp) with 4×4 ordered (Bayer) dithering keyed to absolute frame
//! coordinates. A fixed palette means every tile and every frame uses the
//! same colors, so tiles join seamlessly and unchanged regions never
//! flicker; exact palette colors (pure white, black, the cube) are never
//! dithered, which keeps text crisp.

use cs_api::{Frame, Rect};

const BAYER4: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];

/// A fixed quantization palette: `n`-level RGB cube + gray ramp.
#[derive(Clone, Debug)]
pub struct Palette {
    /// Levels per channel in the color cube.
    pub cube: u32,
    /// Total gray levels (including black and white).
    pub grays: u32,
    pub colors: Vec<[u8; 3]>,
    gray_index: Vec<u8>,
}

impl Palette {
    /// 6×6×6 cube + 40 extra grays = 256 colors.
    pub fn standard256() -> Palette {
        Palette::build(6, 46)
    }

    /// Smallest sensible palette that fits `registers` color registers.
    pub fn for_registers(registers: u32) -> Palette {
        if registers >= 256 {
            Palette::standard256()
        } else if registers >= 64 {
            // 4-level cube + gray ramp (88 colors), shrunk further if needed
            Palette::build(4, 28).fit(registers)
        } else {
            Palette::build(2, 8).fit(registers)
        }
    }

    fn fit(self, registers: u32) -> Palette {
        if self.colors.len() as u32 <= registers {
            self
        } else if self.cube > 2 {
            Palette::build(self.cube - 1, (self.cube - 1) * 3).fit(registers)
        } else {
            Palette::build(2, 2)
        }
    }

    /// `cube` levels per channel; `grays` levels in the gray ramp. The ramp
    /// must contain the cube's gray levels: (grays-1) must be a multiple of
    /// (cube-1).
    pub fn build(cube: u32, grays: u32) -> Palette {
        assert!(cube >= 2 && grays >= 2 && (grays - 1) % (cube - 1) == 0);
        let mut colors = Vec::new();
        let level = |i: u32, n: u32| ((i * 255 + (n - 1) / 2) / (n - 1)) as u8;
        for r in 0..cube {
            for g in 0..cube {
                for b in 0..cube {
                    colors.push([level(r, cube), level(g, cube), level(b, cube)]);
                }
            }
        }
        let ratio = (grays - 1) / (cube - 1);
        let mut gray_index = Vec::with_capacity(grays as usize);
        for i in 0..grays {
            if i % ratio == 0 {
                let k = i / ratio;
                gray_index.push((k * cube * cube + k * cube + k) as u8);
            } else {
                let v = level(i, grays);
                gray_index.push(colors.len() as u8);
                colors.push([v, v, v]);
            }
        }
        Palette {
            cube,
            grays,
            colors,
            gray_index,
        }
    }

    /// Quantize one pixel; `t` is the dither threshold in [-0.5, 0.5).
    #[inline]
    pub fn quantize(&self, r: u8, g: u8, b: u8, t: f32) -> u8 {
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        if max - min <= 3 {
            let v = (r as u32 + g as u32 + b as u32) as f32 / 3.0;
            let n = (self.grays - 1) as f32;
            let i = (v * n / 255.0 + 0.5 + t).floor().clamp(0.0, n) as usize;
            return self.gray_index[i];
        }
        let n = (self.cube - 1) as f32;
        let q = |v: u8| (v as f32 * n / 255.0 + 0.5 + t).floor().clamp(0.0, n) as u32;
        (q(r) * self.cube * self.cube + q(g) * self.cube + q(b)) as u8
    }
}

#[inline]
pub fn bayer(x: u32, y: u32) -> f32 {
    (BAYER4[(y & 3) as usize][(x & 3) as usize] as f32 + 0.5) / 16.0 - 0.5
}

/// Reusable buffers for encoding (one per worker thread).
#[derive(Default)]
pub struct Scratch {
    idx: Vec<u8>,
    bits: Vec<u8>,
    minx: Vec<u32>,
    maxx: Vec<u32>,
}

pub struct SixelEncoder {
    pub palette: Palette,
    pub dither: bool,
}

impl SixelEncoder {
    pub fn new(registers: u32, dither: bool) -> Self {
        SixelEncoder {
            palette: Palette::for_registers(registers),
            dither,
        }
    }

    /// Encode `rect` of `frame` as one Sixel image appended to `out`.
    pub fn encode(&self, frame: &Frame, rect: Rect, scratch: &mut Scratch, out: &mut Vec<u8>) {
        let rect = rect.intersect(&frame.bounds());
        if rect.is_empty() {
            return;
        }
        let (w, h) = (rect.w as usize, rect.h as usize);
        let ncolors = self.palette.colors.len();
        scratch.idx.resize(w * h, 0);
        let mut used = [false; 256];
        let stride = frame.width as usize * 4;
        for y in 0..h {
            let fy = rect.y as usize + y;
            let row = &frame.pixels[fy * stride + rect.x as usize * 4..][..w * 4];
            let dst = &mut scratch.idx[y * w..][..w];
            for x in 0..w {
                let p = &row[x * 4..x * 4 + 4];
                let t = if self.dither {
                    bayer(rect.x as u32 + x as u32, fy as u32)
                } else {
                    0.0
                };
                let c = self.palette.quantize(p[0], p[1], p[2], t);
                dst[x] = c;
                used[c as usize] = true;
            }
        }

        out.extend_from_slice(format!("\x1bP0;1;0q\"1;1;{w};{h}").as_bytes());
        for (i, c) in self.palette.colors.iter().enumerate() {
            if used[i] {
                let pct = |v: u8| (v as u32 * 100 + 127) / 255;
                out.extend_from_slice(
                    format!("#{i};2;{};{};{}", pct(c[0]), pct(c[1]), pct(c[2])).as_bytes(),
                );
            }
        }

        scratch.bits.clear();
        scratch.bits.resize(ncolors * w, 0);
        scratch.minx.clear();
        scratch.minx.resize(ncolors, u32::MAX);
        scratch.maxx.clear();
        scratch.maxx.resize(ncolors, 0);
        let mut band_colors: Vec<u8> = Vec::with_capacity(64);
        let mut band_y = 0;
        while band_y < h {
            let rows = (h - band_y).min(6);
            band_colors.clear();
            for r in 0..rows {
                let line = &scratch.idx[(band_y + r) * w..][..w];
                for (x, &c) in line.iter().enumerate() {
                    let ci = c as usize;
                    if scratch.minx[ci] == u32::MAX {
                        band_colors.push(c);
                        scratch.minx[ci] = x as u32;
                        scratch.maxx[ci] = x as u32;
                    } else {
                        scratch.minx[ci] = scratch.minx[ci].min(x as u32);
                        scratch.maxx[ci] = scratch.maxx[ci].max(x as u32);
                    }
                    scratch.bits[ci * w + x] |= 1 << r;
                }
            }
            for (k, &c) in band_colors.iter().enumerate() {
                let ci = c as usize;
                let (x0, x1) = (scratch.minx[ci] as usize, scratch.maxx[ci] as usize);
                out.push(b'#');
                push_num(out, ci as u32);
                if x0 > 0 {
                    push_run(out, b'?', x0);
                }
                let line = &mut scratch.bits[ci * w..][..w];
                let mut run_ch = 0u8;
                let mut run_len = 0usize;
                for v in line[x0..=x1].iter_mut() {
                    let ch = 0x3F + *v;
                    *v = 0;
                    if ch == run_ch {
                        run_len += 1;
                    } else {
                        if run_len > 0 {
                            push_run(out, run_ch, run_len);
                        }
                        run_ch = ch;
                        run_len = 1;
                    }
                }
                if run_len > 0 {
                    push_run(out, run_ch, run_len);
                }
                scratch.minx[ci] = u32::MAX;
                if k + 1 < band_colors.len() {
                    out.push(b'$');
                }
            }
            band_y += 6;
            if band_y < h {
                out.push(b'-');
            }
        }
        out.extend_from_slice(b"\x1b\\");
    }
}

#[inline]
fn push_num(out: &mut Vec<u8>, mut n: u32) {
    let mut buf = [0u8; 10];
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    out.extend_from_slice(&buf[i..]);
}

#[inline]
fn push_run(out: &mut Vec<u8>, ch: u8, n: usize) {
    if n > 3 {
        out.push(b'!');
        push_num(out, n as u32);
        out.push(ch);
    } else {
        for _ in 0..n {
            out.push(ch);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::decode_sixel;

    #[test]
    fn palette_shapes() {
        let p = Palette::standard256();
        assert_eq!(p.colors.len(), 256);
        assert_eq!(p.quantize(255, 255, 255, 0.0) as usize, 215);
        assert_eq!(p.quantize(0, 0, 0, 0.3), 0);
        assert_eq!(p.colors[p.quantize(255, 0, 0, 0.0) as usize], [255, 0, 0]);
        // exact palette colors are stable under any dither threshold
        for t in [-0.5, -0.2, 0.0, 0.2, 0.49] {
            assert_eq!(
                p.colors[p.quantize(51, 102, 204, t) as usize],
                [51, 102, 204]
            );
        }
        for regs in [16, 64, 128] {
            assert!(
                Palette::for_registers(regs).colors.len() as u32 <= regs,
                "{regs}"
            );
        }
    }

    #[test]
    fn roundtrip_through_decoder() {
        let (w, h) = (37u32, 23u32);
        let mut f = Frame::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let c = match (x / 8 + y / 6) % 4 {
                    0 => [255, 255, 255, 255],
                    1 => [0, 0, 0, 255],
                    2 => [255, 0, 0, 255],
                    _ => [102, 153, 51, 255],
                };
                f.put(x, y, c);
            }
        }
        let enc = SixelEncoder::new(256, true);
        let mut out = Vec::new();
        enc.encode(&f, f.bounds(), &mut Scratch::default(), &mut out);
        let (dw, dh, px) = decode_sixel(&out).expect("decodes");
        assert_eq!((dw, dh), (w, h));
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                let want = f.get(x, y);
                // palette percent rounding: allow +-3
                for c in 0..3 {
                    assert!(
                        (px[i + c] as i32 - want[c] as i32).abs() <= 3,
                        "({x},{y}) {:?} vs {:?}",
                        &px[i..i + 4],
                        want
                    );
                }
            }
        }
    }
}
