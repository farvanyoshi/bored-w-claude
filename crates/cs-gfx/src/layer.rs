//! Offscreen layers: draw into a transparent [`Layer`], then composite it
//! onto a canvas with an opacity and a coverage mask. SVG group opacity,
//! `<mask>` and pattern tiles use them (cs-paint).
//!
//! A layer's pixels are premultiplied RGBA: it starts transparent, and the
//! `Canvas` calls that draw into it keep its alpha. CSS `filter`, clip
//! paths, masks and blend modes paint a subtree into one (cs-paint).

use cs_api::{Frame, Rect};

use crate::canvas2d::{mul, BlendOp};
use crate::raster::Mask;
use crate::{rrect_cov, Canvas, RectF, Trace};

/// Pixels one layer may have.
pub const MAX_LAYER_PIXELS: u64 = 16 << 20;

/// A transparent offscreen frame over a rectangle of device pixels.
pub struct Layer {
    /// Where the layer sits, in the device pixels of the canvas it will be
    /// composited onto.
    pub rect: Rect,
    /// `rect.w` by `rect.h`, premultiplied; pixel (0, 0) is device
    /// (`rect.x`, `rect.y`).
    pub frame: Frame,
}

impl Layer {
    /// A transparent layer over `r`; `None` when `r` is empty or larger
    /// than [`MAX_LAYER_PIXELS`].
    pub fn new(r: Rect) -> Option<Layer> {
        if r.is_empty() || r.w as u64 * r.h as u64 > MAX_LAYER_PIXELS {
            return None;
        }
        Some(Layer {
            rect: r,
            frame: Frame::filled(r.w as u32, r.h as u32, [0, 0, 0, 0]),
        })
    }

    /// A canvas drawing into the layer. Its coordinates are the layer's:
    /// subtract `rect.x`/`rect.y` from device coordinates.
    pub fn canvas(&mut self) -> Canvas<'_> {
        Canvas::new(&mut self.frame)
    }

    /// An empty trace of the layer's size.
    pub fn trace(&self) -> Trace {
        Trace::new(self.frame.width, self.frame.height)
    }

    /// A mask over `rect` (device pixels) with one value per pixel computed
    /// by `f` from the premultiplied RGBA pixel: a luminance or alpha mask.
    pub fn to_mask(&self, f: impl Fn([u8; 4]) -> u8) -> Mask {
        let cov = self
            .frame
            .pixels
            .chunks_exact(4)
            .map(|p| f([p[0], p[1], p[2], p[3]]))
            .collect();
        Mask {
            rect: self.rect,
            cov,
        }
    }
}

/// The coverage of a rounded rectangle over `area`.
pub fn rounded_mask(area: Rect, r: RectF, rx: [f32; 4], ry: [f32; 4]) -> Mask {
    let mut cov = Vec::with_capacity(area.w.max(0) as usize * area.h.max(0) as usize);
    for y in area.y..area.bottom() {
        cov.extend((area.x..area.right()).map(|x| rrect_cov(r, &rx, &ry, x, y) as u8));
    }
    Mask { rect: area, cov }
}

impl Canvas<'_> {
    /// A layer holding a copy of the canvas's pixels under `r` (inside the
    /// clip): the backdrop of a `backdrop-filter`.
    pub fn snapshot(&mut self, r: Rect) -> Option<Layer> {
        if self.lose() {
            return None;
        }
        let mut l = Layer::new(r.intersect(&self.clip()))?;
        let stride = self.frame.width as usize * 4;
        let w = l.rect.w as usize * 4;
        for (row, y) in l.frame.pixels.chunks_exact_mut(w).zip(l.rect.y..) {
            row.copy_from_slice(
                &self.frame.pixels[y as usize * stride + l.rect.x as usize * 4..][..w],
            );
        }
        Some(l)
    }

    /// Move the canvas towards `layer` by `opacity` times the coverage of
    /// `mask`: a filtered backdrop taking the place of what was there.
    pub fn replace_with(&mut self, layer: &Layer, opacity: f32, mask: &Mask) {
        self.weigh(layer, opacity, Some(mask), |s, d, w| {
            std::array::from_fn(|i| mul(s[i], w).saturating_add(mul(d[i], 255 - w)))
        });
    }

    /// [`Canvas::composite`] with a blend mode (`mix-blend-mode`).
    pub fn composite_blend(
        &mut self,
        layer: &Layer,
        opacity: f32,
        mask: Option<&Mask>,
        op: BlendOp,
    ) {
        if op == BlendOp::SourceOver {
            return self.composite(layer, opacity, mask);
        }
        if self.note_pixels(layer, opacity, mask, op as u64 + 1) {
            return;
        }
        self.weigh(layer, opacity, mask, |s, d, w| {
            op.apply(s.map(|c| mul(c, w)), d)
        });
    }

    /// Compositing `layer` some way on a canvas that traces.
    fn note_pixels(&mut self, layer: &Layer, opacity: f32, mask: Option<&Mask>, way: u64) -> bool {
        self.note(layer.rect, |k| {
            k.n(23).n(way).f(&[opacity]).bytes(&layer.frame.pixels);
            if let Some(m) = mask {
                k.n((m.rect.x as u64) << 32 | m.rect.y as u32 as u64);
                k.n(m.rect.w as u64).bytes(&m.cov);
            }
        })
    }

    /// Set each pixel under `layer` to `f(layer, canvas, weight)`, the
    /// weight being `opacity` times the mask's coverage.
    fn weigh(
        &mut self,
        layer: &Layer,
        opacity: f32,
        mask: Option<&Mask>,
        f: impl Fn([u8; 4], [u8; 4], u8) -> [u8; 4],
    ) {
        let k = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        let mut area = layer.rect.intersect(&self.clip());
        if let Some(m) = mask {
            area = area.intersect(&m.rect);
        }
        if area.is_empty() || k == 0 || self.lose() {
            return;
        }
        let stride = self.frame.width as usize * 4;
        let lstride = layer.rect.w as usize * 4;
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                let w = mask.map_or(k, |m| mul(k, m.get(x, y)));
                if w == 0 {
                    continue;
                }
                let li = (y - layer.rect.y) as usize * lstride + (x - layer.rect.x) as usize * 4;
                let i = y as usize * stride + x as usize * 4;
                let s = &layer.frame.pixels[li..li + 4];
                let d = &mut self.frame.pixels[i..i + 4];
                let out = f([s[0], s[1], s[2], s[3]], [d[0], d[1], d[2], d[3]], w);
                d.copy_from_slice(&out);
            }
        }
    }

    /// Composite `layer` onto the canvas (source over), each pixel's weight
    /// `opacity` times the coverage of `mask` there (none outside the
    /// mask's rectangle), inside the current clip. The canvas keeps its
    /// alpha as [`Canvas::fill_path`] does.
    pub fn composite(&mut self, layer: &Layer, opacity: f32, mask: Option<&Mask>) {
        let k = (opacity.clamp(0.0, 1.0) * 255.0).round() as u32;
        if k == 0 || self.note_pixels(layer, opacity, mask, 0) {
            return;
        }
        let mut area = layer.rect.intersect(&self.clip());
        if let Some(m) = mask {
            area = area.intersect(&m.rect);
        }
        if area.is_empty() {
            return;
        }
        let stride = self.frame.width as usize * 4;
        let lstride = layer.rect.w as usize * 4;
        for y in area.y..area.bottom() {
            let row = &mut self.frame.pixels[y as usize * stride..][..stride];
            let lrow = &layer.frame.pixels[(y - layer.rect.y) as usize * lstride..][..lstride];
            for x in area.x..area.right() {
                let w = match mask {
                    Some(m) => (k * m.get(x, y) as u32 + 127) / 255,
                    None => k,
                };
                if w == 0 {
                    continue;
                }
                let lx = (x - layer.rect.x) as usize * 4;
                let s = &lrow[lx..lx + 4];
                let sa = (s[3] as u32 * w + 127) / 255;
                if sa == 0 && s[..3] == [0, 0, 0] {
                    continue;
                }
                let d = &mut row[x as usize * 4..x as usize * 4 + 4];
                for i in 0..3 {
                    let v = (s[i] as u32 * w + 127) / 255 + (d[i] as u32 * (255 - sa) + 127) / 255;
                    d[i] = v.min(255) as u8;
                }
                d[3] = (sa + (d[3] as u32 * (255 - sa) + 127) / 255).min(255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Color, FillRule, Shader};

    fn square(x: f32, y: f32, s: f32) -> Vec<(f32, f32)> {
        vec![(x, y), (x + s, y), (x + s, y + s), (x, y + s)]
    }

    #[test]
    fn a_layer_composites_with_opacity_and_a_mask() {
        // a red 2x2 square in a layer over device (1, 1)-(3, 3)
        let mut l = Layer::new(Rect::new(1, 1, 2, 2)).unwrap();
        l.canvas().fill_path(
            &[square(0.0, 0.0, 2.0)],
            FillRule::NonZero,
            &Shader::Solid(Color::rgb(255, 0, 0)),
            &[],
        );
        assert_eq!(&l.frame.pixels[..4], &[255, 0, 0, 255], "premultiplied");
        let mut f = Frame::filled(4, 4, [255, 255, 255, 255]);
        // the mask covers device column 1 only
        let mask = Mask {
            rect: Rect::new(1, 0, 1, 4),
            cov: vec![255; 4],
        };
        Canvas::new(&mut f).composite(&l, 0.5, Some(&mask));
        let px = |x: usize, y: usize| f.pixels[(y * 4 + x) * 4..][..4].to_vec();
        // weight 128: red 255*128/255 = 128 + 255*127/255 = 127 -> 255;
        // green and blue 0 + 127
        assert_eq!(px(1, 1), [255, 127, 127, 255]);
        assert_eq!(px(2, 1), [255, 255, 255, 255], "outside the mask");
        assert_eq!(px(0, 0), [255, 255, 255, 255], "outside the layer");
        // the alpha mask of the layer: 255 inside
        let m = l.to_mask(|p| p[3]);
        assert_eq!((m.rect, m.get(2, 2), m.get(0, 0)), (l.rect, 255, 0));
    }

    #[test]
    fn layers_have_a_size_limit() {
        assert!(Layer::new(Rect::new(0, 0, 0, 5)).is_none());
        assert!(Layer::new(Rect::new(0, 0, 8192, 8192)).is_none());
    }
}
