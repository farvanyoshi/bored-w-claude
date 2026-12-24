//! What a canvas would draw, by tile: two traces of a frame tell where it
//! changed, so that only that needs painting.

use cs_api::{Frame, Rect};

use crate::raster::Poly;
use crate::{Canvas, Color, RectF};

/// The side of a tile in pixels.
const TILE: i32 = 32;
/// Rectangles that [`Trace::changes`] gives at most.
const MAX_RECTS: usize = 4;
/// Layers with more pixels than this are not drawn only to compare them.
const MAX_LAYER: usize = 64 << 10;

/// A checksum of drawing operations.
#[derive(Clone, Copy)]
pub struct Key(u64);

impl Key {
    #[inline]
    pub fn n(&mut self, v: u64) -> &mut Key {
        let m = ((self.0 ^ v) as u128).wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835);
        self.0 = (m as u64 ^ (m >> 64) as u64)
            .rotate_left(23)
            .wrapping_add(v);
        self
    }

    pub fn f(&mut self, v: &[f32]) -> &mut Key {
        for v in v {
            self.n(v.to_bits() as u64);
        }
        self
    }

    pub fn rect(&mut self, r: &RectF) -> &mut Key {
        self.f(&[r.x, r.y, r.w, r.h])
    }

    pub fn color(&mut self, c: Color) -> &mut Key {
        self.n(u32::from_le_bytes([c.r, c.g, c.b, c.a]) as u64)
    }

    pub fn bytes(&mut self, b: &[u8]) -> &mut Key {
        self.n(b.len() as u64);
        let (words, rest) = b.as_chunks::<8>();
        for w in words {
            self.n(u64::from_le_bytes(*w));
        }
        for v in rest {
            self.n(*v as u64);
        }
        self
    }
}

/// The checksum of everything drawn on each tile, in order.
pub struct Trace {
    width: u32,
    height: u32,
    cols: i32,
    tiles: Vec<u64>,
    /// Something was drawn that can't be traced.
    lost: bool,
}

impl Trace {
    pub fn new(width: u32, height: u32) -> Trace {
        let tiles = |v: u32| v.div_ceil(TILE as u32) as usize;
        Trace {
            width,
            height,
            cols: tiles(width) as i32,
            tiles: vec![0; tiles(width) * tiles(height)],
            lost: false,
        }
    }

    fn add(&mut self, r: Rect, key: u64) {
        for y in r.y / TILE..=(r.bottom() - 1) / TILE {
            for x in r.x / TILE..=(r.right() - 1) / TILE {
                let t = &mut self.tiles[(y * self.cols + x) as usize];
                *t = Key(*t).n(key).0;
            }
        }
    }

    /// Where a frame drawn as `self` says differs from one drawn as `old`
    /// says: a few rectangles that don't overlap. `None`: anywhere.
    pub fn changes(&self, old: &Trace) -> Option<Vec<Rect>> {
        if self.lost || old.lost || (self.width, self.height) != (old.width, old.height) {
            return None;
        }
        let mut found: Vec<Rect> = Vec::new();
        for (i, (a, b)) in self.tiles.iter().zip(&old.tiles).enumerate() {
            if a == b {
                continue;
            }
            let (x, y) = (i as i32 % self.cols, i as i32 / self.cols);
            let mut r = Rect::new(x, y, 1, 1);
            // join it with what is near, and that with what it then touches
            while let Some(j) = found.iter().position(|f| near(f, &r)) {
                r = r.union(&found.swap_remove(j));
            }
            found.push(r);
            if found.len() > MAX_RECTS {
                let all = found.drain(..).reduce(|a, b| a.union(&b));
                found.extend(all);
            }
        }
        let frame = Rect::new(0, 0, self.width as i32, self.height as i32);
        let px = |r: Rect| Rect::new(r.x * TILE, r.y * TILE, r.w * TILE, r.h * TILE);
        Some(found.into_iter().map(|r| px(r).intersect(&frame)).collect())
    }
}

/// Are there less than two tiles between them?
fn near(a: &Rect, b: &Rect) -> bool {
    Rect::new(a.x - 2, a.y - 2, a.w + 4, a.h + 4).intersects(b)
}

impl<'a> Canvas<'a> {
    /// A canvas that writes what it would draw on `frame` to `trace`, which
    /// is of the frame's size, and draws nothing.
    pub fn tracing(frame: &'a mut Frame, trace: &'a mut Trace) -> Canvas<'a> {
        Canvas {
            trace: Some(trace),
            ..Canvas::new(frame)
        }
    }

    /// A canvas that draws only within `r`.
    pub fn within(frame: &'a mut Frame, r: Rect) -> Canvas<'a> {
        Canvas {
            clips: vec![r.intersect(&frame.bounds())],
            part: r,
            ..Canvas::new(frame)
        }
    }

    /// Before drawing in `area`: on a canvas that traces, add the checksum
    /// that `key` makes of everything the drawing depends on, and return
    /// true. There is nothing to draw then.
    #[inline]
    pub fn note(&mut self, area: Rect, key: impl FnOnce(&mut Key)) -> bool {
        let clip = self.clip();
        let Some(trace) = &mut self.trace else {
            return false;
        };
        let r = area.intersect(&clip);
        if !r.is_empty() && !trace.lost {
            let mut k = Key(0);
            for v in [r.x, r.y, r.w, r.h] {
                k.n(v as u64);
            }
            key(&mut k);
            trace.add(r, k.0);
        }
        true
    }

    /// On a canvas that traces: this can't be traced, so what is drawn now
    /// is all new. Returns whether the canvas traces.
    pub fn lose(&mut self) -> bool {
        if let Some(t) = &mut self.trace {
            t.lost = true;
        }
        self.trace.is_some()
    }

    /// [`Self::lose`], if a layer of so many `pixels` takes too long to draw
    /// only to compare it.
    pub fn lose_layer(&mut self, pixels: usize) -> bool {
        pixels > MAX_LAYER && self.lose()
    }

    /// Is there no point in drawing more?
    pub fn is_lost(&self) -> bool {
        self.trace.as_ref().is_some_and(|t| t.lost)
    }
}

/// The pixels that `polys` can touch.
pub(crate) fn reach(polys: &[Poly]) -> Rect {
    let mut b = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for &(x, y) in polys.iter().flatten() {
        b = (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y));
    }
    let edge = |v: f32| v.clamp(-1.0e6, 1.0e6) as i32;
    let (x, y) = (edge(b.0.floor()) - 1, edge(b.1.floor()) - 1);
    Rect::new(x, y, edge(b.2.ceil()) + 1 - x, edge(b.3.ceil()) + 1 - y)
}

impl Key {
    pub(crate) fn polys(&mut self, polys: &[Poly]) -> &mut Key {
        for p in polys {
            self.n(p.len() as u64);
            for (x, y) in p {
                self.n((x.to_bits() as u64) << 32 | y.to_bits() as u64);
            }
        }
        self
    }

    pub(crate) fn stops(&mut self, stops: &[(f32, Color)], repeating: bool) -> &mut Key {
        self.n(stops.len() as u64 * 2 + repeating as u64);
        for (at, c) in stops {
            self.f(&[*at]).color(*c);
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Color = Color::rgba(255, 0, 0, 255);

    fn trace(boxes: &[(f32, f32)]) -> Trace {
        let mut frame = Frame::new(400, 300);
        let mut t = Trace::new(400, 300);
        let mut c = Canvas::tracing(&mut frame, &mut t);
        c.clear(Color::rgba(9, 9, 9, 255));
        for (x, y) in boxes {
            c.fill_rect(RectF::new(*x, *y, 10.0, 10.0), RED);
        }
        assert_eq!(frame, Frame::new(400, 300), "nothing was drawn");
        t
    }

    #[test]
    fn traces_tell_what_changed() {
        let old = trace(&[(5.0, 5.0), (200.0, 100.0)]);
        let changes = |boxes: &[(f32, f32)]| trace(boxes).changes(&old).unwrap();
        assert_eq!(changes(&[(5.0, 5.0), (200.0, 100.0)]), []);
        // it left one tile for the next
        assert_eq!(
            changes(&[(5.0, 5.0), (230.0, 100.0)]),
            [Rect::new(192, 96, 64, 32)]
        );
        // far apart
        assert_eq!(
            changes(&[(6.0, 5.0), (200.0, 101.0)]),
            [Rect::new(0, 0, 32, 32), Rect::new(192, 96, 32, 32)]
        );
        // at the edge of the frame
        assert_eq!(
            changes(&[(5.0, 5.0), (200.0, 100.0), (395.0, 295.0)]),
            [Rect::new(384, 288, 16, 12)]
        );
        let mut lost = trace(&[]);
        lost.lost = true;
        assert!(lost.changes(&old).is_none());
        assert!(Trace::new(400, 299).changes(&old).is_none());
    }
}
