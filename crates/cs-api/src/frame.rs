//! RGBA8 framebuffer shared between engines, the shell and the encoders.

use crate::geom::Rect;

/// Tightly packed RGBA8 image (stride = width * 4).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl Frame {
    pub fn new(width: u32, height: u32) -> Self {
        Frame {
            width,
            height,
            pixels: vec![255; (width as usize) * (height as usize) * 4],
        }
    }

    pub fn filled(width: u32, height: u32, rgba: [u8; 4]) -> Self {
        let mut f = Frame {
            width,
            height,
            pixels: vec![0; (width as usize) * (height as usize) * 4],
        };
        if rgba != [0; 4] {
            f.fill(rgba);
        }
        f
    }

    pub fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.width as i32, self.height as i32)
    }

    pub fn stride(&self) -> usize {
        self.width as usize * 4
    }

    /// Resize, keeping the overlapping top-left content.
    pub fn resize(&mut self, width: u32, height: u32) {
        if width == self.width && height == self.height {
            return;
        }
        let mut next = Frame::new(width, height);
        next.blit(self, 0, 0);
        *self = next;
    }

    pub fn fill(&mut self, rgba: [u8; 4]) {
        for px in self.pixels.chunks_exact_mut(4) {
            px.copy_from_slice(&rgba);
        }
    }

    pub fn fill_rect(&mut self, r: Rect, rgba: [u8; 4]) {
        let r = r.intersect(&self.bounds());
        if r.is_empty() {
            return;
        }
        let stride = self.stride();
        for y in r.y..r.bottom() {
            let row = &mut self.pixels[y as usize * stride..][..stride];
            for x in r.x..r.right() {
                row[x as usize * 4..][..4].copy_from_slice(&rgba);
            }
        }
    }

    /// Alpha-blend a solid color over a rectangle (`rgba[3]` is coverage).
    pub fn blend_rect(&mut self, r: Rect, rgba: [u8; 4]) {
        let r = r.intersect(&self.bounds());
        let a = rgba[3] as u32;
        if r.is_empty() || a == 0 {
            return;
        }
        let stride = self.stride();
        for y in r.y..r.bottom() {
            let row = &mut self.pixels[y as usize * stride..][..stride];
            for x in r.x..r.right() {
                let p = &mut row[x as usize * 4..][..4];
                for c in 0..3 {
                    p[c] = ((rgba[c] as u32 * a + p[c] as u32 * (255 - a) + 127) / 255) as u8;
                }
                p[3] = 255;
            }
        }
    }

    #[inline]
    pub fn get(&self, x: u32, y: u32) -> [u8; 4] {
        let i = (y as usize * self.width as usize + x as usize) * 4;
        [
            self.pixels[i],
            self.pixels[i + 1],
            self.pixels[i + 2],
            self.pixels[i + 3],
        ]
    }

    #[inline]
    pub fn put(&mut self, x: u32, y: u32, rgba: [u8; 4]) {
        let i = (y as usize * self.width as usize + x as usize) * 4;
        self.pixels[i..i + 4].copy_from_slice(&rgba);
    }

    /// Copy `src` into self with its top-left at (dx, dy), clipped.
    pub fn blit(&mut self, src: &Frame, dx: i32, dy: i32) {
        let dst_r =
            Rect::new(dx, dy, src.width as i32, src.height as i32).intersect(&self.bounds());
        if dst_r.is_empty() {
            return;
        }
        let (ds, ss) = (self.stride(), src.stride());
        let n = dst_r.w as usize * 4;
        for y in dst_r.y..dst_r.bottom() {
            let sy = (y - dy) as usize;
            let sx = (dst_r.x - dx) as usize;
            let s = &src.pixels[sy * ss + sx * 4..][..n];
            self.pixels[y as usize * ds + dst_r.x as usize * 4..][..n].copy_from_slice(s);
        }
    }

    /// Copy a sub-rectangle of this frame into a new frame.
    pub fn crop(&self, r: Rect) -> Frame {
        let r = r.intersect(&self.bounds());
        let mut out = Frame {
            width: r.w.max(0) as u32,
            height: r.h.max(0) as u32,
            pixels: Vec::new(),
        };
        out.pixels
            .reserve(out.width as usize * out.height as usize * 4);
        let stride = self.stride();
        for y in r.y..r.bottom() {
            out.pixels.extend_from_slice(
                &self.pixels[y as usize * stride + r.x as usize * 4..][..r.w as usize * 4],
            );
        }
        out
    }

    /// Copy pixels from a BGRA buffer (e.g. CEF's OnPaint) for the given rect.
    /// `src` must be `src_w * src_h * 4` bytes; `r` is clipped to both.
    pub fn copy_from_bgra(&mut self, src: &[u8], src_w: u32, src_h: u32, r: Rect) {
        let r = r
            .intersect(&self.bounds())
            .intersect(&Rect::new(0, 0, src_w as i32, src_h as i32));
        if r.is_empty() {
            return;
        }
        let ds = self.stride();
        let ss = src_w as usize * 4;
        for y in r.y as usize..r.bottom() as usize {
            let s = &src[y * ss + r.x as usize * 4..][..r.w as usize * 4];
            let d = &mut self.pixels[y * ds + r.x as usize * 4..][..r.w as usize * 4];
            for (dp, sp) in d.chunks_exact_mut(4).zip(s.chunks_exact(4)) {
                dp[0] = sp[2];
                dp[1] = sp[1];
                dp[2] = sp[0];
                dp[3] = 255;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn blit_crop_bgra() {
        let mut f = Frame::filled(4, 4, [0, 0, 0, 255]);
        let red = Frame::filled(2, 2, [255, 0, 0, 255]);
        f.blit(&red, 3, 3);
        assert_eq!(f.get(3, 3), [255, 0, 0, 255]);
        assert_eq!(f.get(2, 2), [0, 0, 0, 255]);
        let c = f.crop(Rect::new(2, 2, 5, 5));
        assert_eq!((c.width, c.height), (2, 2));
        assert_eq!(c.get(1, 1), [255, 0, 0, 255]);
        let bgra = vec![10, 20, 30, 255, 1, 2, 3, 255];
        let mut g = Frame::new(2, 1);
        g.copy_from_bgra(&bgra, 2, 1, Rect::new(0, 0, 2, 1));
        assert_eq!(g.get(0, 0), [30, 20, 10, 255]);
        assert_eq!(g.get(1, 0), [3, 2, 1, 255]);
    }
}
