//! What a canvas would draw, by tile: two traces of a frame tell where it
//! changed, so that only that needs painting.

use cs_api::{Frame, Rect};

use crate::raster::Poly;
use crate::{Canvas, Color, RectF};

/// The side of a tile in pixels.
const TILE: i32 = 32;
/// Rectangles that [`Trace::changes`] gives at most.
const MAX_RECTS: usize = 4;
/// Areas with more pixels than this are not drawn only to compare them.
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
#[derive(Clone)]
pub struct Trace {
    width: u32,
    height: u32,
    cols: i32,
    tiles: Vec<u64>,
    /// Areas to paint wholly or not at all (see [`Canvas::note_backdrop`]).
    whole: Vec<Rect>,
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
            whole: Vec::new(),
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
        let mut found: Vec<Rect> = found.into_iter().map(|r| self.px(r)).collect();
        while let Some(i) = (0..found.len()).find(|i| self.widen(&mut found, *i)) {
            // it may have grown over others
            let mut r = found.swap_remove(i);
            while let Some(j) = found.iter().position(|f| f.intersects(&r)) {
                r = r.union(&found.swap_remove(j));
            }
            found.push(r);
        }
        Some(found)
    }

    /// Make `found[i]` take in the areas that it has only a part of.
    fn widen(&self, found: &mut [Rect], i: usize) -> bool {
        let old = found[i];
        for w in self.whole.iter().filter(|w| w.intersects(&old)) {
            found[i] = found[i].union(w);
        }
        found[i] != old
    }

    /// The pixels of some tiles.
    fn px(&self, r: Rect) -> Rect {
        let frame = Rect::new(0, 0, self.width as i32, self.height as i32);
        Rect::new(r.x * TILE, r.y * TILE, r.w * TILE, r.h * TILE).intersect(&frame)
    }

    /// The tiles that something was drawn on, with their checksums.
    fn drawn(&self) -> impl Iterator<Item = (Rect, u64)> + '_ {
        let tile = |i: i32| self.px(Rect::new(i % self.cols, i / self.cols, 1, 1));
        let tiles = self.tiles.iter().enumerate().filter(|(_, t)| **t != 0);
        tiles.map(move |(i, t)| (tile(i as i32), *t))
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

    /// Does the canvas trace?
    pub fn traces(&self) -> bool {
        self.trace.is_some()
    }

    /// On a canvas that traces: note a layer over `at`, of which `layer` is
    /// the trace. `key` is for what else its look depends on. With `mixed`,
    /// every pixel depends on all of the layer (a blur, say).
    pub fn note_layer(&mut self, at: Rect, layer: &Trace, mixed: bool, key: impl FnOnce(&mut Key)) {
        if layer.lost {
            self.lose();
            return;
        }
        let mut k = Key(0);
        key(&mut k);
        if mixed {
            for (r, t) in layer.drawn() {
                k.n((r.x as u64) << 32 | r.y as u64).n(t);
            }
            self.note(at, |all| {
                all.n(k.0);
            });
            return;
        }
        for (r, t) in layer.drawn() {
            let r = Rect::new(at.x + r.x, at.y + r.y, r.w, r.h).intersect(&at);
            self.note(r, |one| {
                one.n(k.0).n(t);
            });
        }
        if let Some(trace) = &mut self.trace {
            let at = |r: &Rect| Rect::new(at.x + r.x, at.y + r.y, r.w, r.h);
            trace.whole.extend(layer.whole.iter().map(at));
        }
    }

    /// On a canvas that traces: note that what is on it in `area` changes in
    /// a way that depends on all that is there, and on `key`.
    pub fn note_backdrop(&mut self, area: Rect, key: impl FnOnce(&mut Key)) {
        let Some(trace) = &mut self.trace else {
            return;
        };
        let mut k = Key(0);
        for (r, t) in trace.drawn().filter(|(r, _)| r.intersects(&area)) {
            k.n((r.x as u64) << 32 | r.y as u64).n(t);
        }
        trace.whole.push(area);
        self.note(area, |all| key(all.n(k.0)));
    }

    /// On a canvas that traces: this can't be traced, so what is drawn now
    /// is all new. Returns whether the canvas traces.
    pub fn lose(&mut self) -> bool {
        if let Some(t) = &mut self.trace {
            t.lost = true;
        }
        self.trace.is_some()
    }

    /// [`Self::lose`], if so many `pixels` take too long to draw only to
    /// compare them.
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
    pub fn polys(&mut self, polys: &[Poly]) -> &mut Key {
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
        // an area that is painted wholly or not at all
        let mut new = trace(&[(5.0, 5.0), (201.0, 100.0)]);
        new.whole = vec![Rect::new(100, 100, 150, 20), Rect::new(240, 90, 9, 99)];
        let want = Rect::new(100, 90, 150, 99);
        assert_eq!(new.changes(&old).unwrap(), [want]);
        let mut lost = trace(&[]);
        lost.lost = true;
        assert!(lost.changes(&old).is_none());
        assert!(Trace::new(400, 299).changes(&old).is_none());
    }
}
