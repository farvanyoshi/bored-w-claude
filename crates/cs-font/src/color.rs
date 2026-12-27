//! Colour glyphs: `COLR` (versions 0 and 1) with `CPAL`, and pictures in
//! `CBDT`/`CBLC` and `sbix` (as PNG).
//!
//! Pixels have five premultiplied channels: red, green, blue, alpha, and
//! "ink", how much of the text's own colour is in the pixel.

use cs_mem::LeanSort;
use std::borrow::Cow;

use crate::bytes::{i16_at, u16_at, u32_at, u8_at};
use crate::raster;
use crate::ttf::{Font, Outline, Point};

/// A `COLR` glyph is drawn at most this big (px per em), and pictures
/// have at most so many pixels a side; bigger ones are scaled up.
const MAX_SIZE: f32 = 512.0;
const MAX_SIDE: u32 = 1024;
/// Pixels that drawing one `COLR` glyph may visit: so many, and more for
/// each pixel it has.
const MIN_WORK: usize = 1 << 22;
const WORK_PER_PIXEL: usize = 256;
const MAX_PAINTS: usize = 4096;
const MAX_DEPTH: u32 = 32;
/// Work charged for each paint besides its pixels.
const PAINT_WORK: usize = 256;

type Px = [f32; 5];
/// `x' = a x + c y + e`, `y' = b x + d y + f`.
type Affine = [f32; 6];

/// An image of a glyph. `left` and `top` place it relative to the pen
/// position on the baseline, in its pixels (y up).
struct Picture {
    w: usize,
    h: usize,
    left: f32,
    top: f32,
    px: Vec<Px>,
    /// Its size in pixels per em.
    size: f32,
}

/// The colour part of a [`crate::GlyphBitmap`]: premultiplied RGB for each
/// pixel, and the ink (empty when there is none).
#[derive(Clone, Debug, Default)]
pub struct Colors {
    pub rgb: Vec<[u8; 3]>,
    pub ink: Vec<u8>,
}

/// A colour glyph at the size asked for.
pub(crate) struct Painted {
    pub width: u32,
    pub height: u32,
    pub left: i32,
    pub top: i32,
    pub alpha: Vec<u8>,
    pub colors: Colors,
}

fn u24_at(d: &[u8], o: usize) -> Option<usize> {
    Some((u16_at(d, o)? as usize) << 8 | u8_at(d, o + 2)? as usize)
}

fn f2dot14(d: &[u8], o: usize) -> Option<f32> {
    i16_at(d, o).map(|v| v as f32 / 16384.0)
}

fn then(inner: Affine, outer: Affine) -> Affine {
    let [a, b, c, d, e, f] = inner;
    let [m, n, o, p, q, r] = outer;
    [
        m * a + o * b,
        n * a + p * b,
        m * c + o * d,
        n * c + p * d,
        m * e + o * f + q,
        n * e + p * f + r,
    ]
}

fn invert([a, b, c, d, e, f]: Affine) -> Option<Affine> {
    let det = a * d - b * c;
    let k = 1.0 / det;
    k.is_finite().then(|| {
        [
            d * k,
            -b * k,
            -c * k,
            a * k,
            (c * f - d * e) * k,
            (b * e - a * f) * k,
        ]
    })
}

impl Font {
    /// Does the font have colour glyphs?
    pub fn is_color(&self) -> bool {
        [b"COLR", b"CBDT", b"sbix"]
            .iter()
            .any(|t| self.table_range(t).is_some())
    }

    /// Part of a table of pictures, which may still be on disk.
    fn pictures(&self, tag: &[u8; 4], at: usize, len: usize) -> Option<Cow<'_, [u8]>> {
        match &self.on_disk {
            Some(p) if p.tag == *tag => p.read(at, len).map(Cow::Owned),
            _ => (self.table(tag)?.get(at..at.checked_add(len)?)).map(Cow::Borrowed),
        }
    }

    /// Glyph `gid` in colour at `size` px per em; `None` when it has none.
    pub(crate) fn color_glyph(&self, gid: u16, size: f32) -> Option<Painted> {
        let pic = self
            .colr(gid, size.min(MAX_SIZE))
            .or_else(|| self.sbix(gid, size))
            .or_else(|| self.cbdt(gid, size))?;
        pic.at(size)
    }

    fn colr(&self, gid: u16, size: f32) -> Option<Picture> {
        let t = self.table(b"COLR")?;
        let palette = self.table(b"CPAL").unwrap_or_default();
        let scale = size / self.units_per_em as f32;
        let em = self.units_per_em as f32;
        let start = Start::find(t, gid)?;
        // in font units, y up
        let (x0, y0, x1, y1) = match &start {
            Start::Paint(_) => clip_box(t, gid).unwrap_or((
                -0.25 * em,
                -0.5 * em,
                self.advance(gid) as f32 + 0.25 * em,
                1.25 * em,
            )),
            Start::Layers(first, n) => {
                let mut b: Option<(f32, f32, f32, f32)> = None;
                for i in 0..*n {
                    let Some(o) = u16_at(t, first + 4 * i).and_then(|g| self.outline(g)) else {
                        continue;
                    };
                    if !o.contours.is_empty() {
                        let r = (o.x_min, o.y_min, o.x_max, o.y_max);
                        b = Some(b.map_or(r, |b| {
                            (b.0.min(r.0), b.1.min(r.1), b.2.max(r.2), b.3.max(r.3))
                        }));
                    }
                }
                b?
            }
        };
        let (left, top) = ((x0 * scale).floor(), (y1 * scale).ceil());
        let (w, h) = ((x1 * scale).ceil() - left, top - (y0 * scale).floor());
        if !(w >= 1.0 && h >= 1.0 && w * h <= (4 * MAX_SIDE * MAX_SIDE) as f32) {
            return None;
        }
        let (w, h) = (w as usize, h as usize);
        let mut p = Painter {
            font: self,
            t,
            palette,
            w,
            h,
            work: MIN_WORK + WORK_PER_PIXEL * w * h,
            paints: MAX_PAINTS,
            open: vec![gid],
        };
        let mut px = vec![Px::default(); w * h];
        let m = [scale, 0.0, 0.0, -scale, -left, top];
        match start {
            Start::Layers(first, n) => {
                for i in 0..n {
                    let layer = (u16_at(t, first + 4 * i)?, u16_at(t, first + 4 * i + 2)?);
                    let Some(cover) = p.cover(layer.0, m, None) else {
                        continue;
                    };
                    let c = p.color(layer.1, 1.0);
                    p.fill(&mut px, Some(&cover), |_, _| c)?;
                }
            }
            Start::Paint(o) => p.paint(&mut px, o, m, None, 0)?,
        }
        Some(Picture {
            w,
            h,
            left,
            top,
            px,
            size,
        })
    }

    /// The picture for `gid` in the smallest strike that is big enough.
    fn sbix(&self, gid: u16, size: f32) -> Option<Picture> {
        let part = |at: usize, len: usize| self.pictures(b"sbix", at, len);
        // where a strike has a glyph
        let place = |s: usize, g: u16| {
            let d = part(s.checked_add(4 + 4 * g as usize)?, 8)?;
            Some((u32_at(&d, 0)? as usize, u32_at(&d, 4)? as usize))
        };
        let n = u32_at(&part(4, 4)?, 0)?.min(64) as usize;
        let strikes = (0..n).filter_map(|i| {
            let s = u32_at(&part(8 + 4 * i, 4)?, 0)? as usize;
            let ppem = u16_at(&part(s, 2)?, 0)?;
            let (a, b) = place(s, gid)?;
            (a < b).then_some((ppem, s))
        });
        let (ppem, s) = best_strike(strikes, size)?;
        let mut g = gid;
        for _ in 0..2 {
            if g >= self.num_glyphs {
                return None;
            }
            let (a, b) = place(s, g)?;
            let d = part(s + a, b.checked_sub(a)?)?;
            match d.get(4..8)? {
                b"dupe" => g = u16_at(&d, 8)?,
                b"png " => {
                    let mut p = Picture::png(d.get(8..)?, ppem as f32)?;
                    p.left = i16_at(&d, 0)? as f32;
                    p.top = i16_at(&d, 2)? as f32 + p.h as f32;
                    return Some(p);
                }
                _ => return None,
            }
        }
        None
    }

    fn cbdt(&self, gid: u16, size: f32) -> Option<Picture> {
        let loc = self.table(b"CBLC")?;
        let part = |at: usize, len: usize| self.pictures(b"CBDT", at, len);
        let strikes = (0..u32_at(loc, 4)?.min(64) as usize).filter_map(|i| {
            let s = 8 + 48 * i;
            let has = (u16_at(loc, s + 40)?..=u16_at(loc, s + 42)?).contains(&gid);
            has.then_some((u8_at(loc, s + 45)? as u16, s))
        });
        let (ppem, s) = best_strike(strikes, size)?;
        let array = u32_at(loc, s)? as usize;
        let (sub, first) = (0..u32_at(loc, s + 8)?.min(1 << 16) as usize).find_map(|i| {
            let r = array + 8 * i;
            let (a, b) = (u16_at(loc, r)?, u16_at(loc, r + 2)?);
            (a..=b)
                .contains(&gid)
                .then(|| Some((array + u32_at(loc, r + 4)? as usize, a)))?
        })?;
        let i = (gid - first) as usize;
        let start = u32_at(loc, sub + 4)? as usize;
        let at = start
            + match u16_at(loc, sub)? {
                1 => u32_at(loc, sub + 8 + 4 * i)? as usize,
                2 => u32_at(loc, sub + 8)? as usize * i,
                3 => u16_at(loc, sub + 8 + 2 * i)? as usize,
                4 | 5 => {
                    let sparse = u16_at(loc, sub)? == 4;
                    let (list, step) = if sparse { (sub + 12, 4) } else { (sub + 24, 2) };
                    let n = u32_at(loc, list - 4)?.min(1 << 16) as usize;
                    let k = (0..n).find(|k| u16_at(loc, list + step * k) == Some(gid))?;
                    if sparse {
                        u16_at(loc, list + 4 * k + 2)? as usize
                    } else {
                        u32_at(loc, sub + 8)? as usize * k
                    }
                }
                _ => return None,
            };
        // the metrics: height, width, left, top, ...
        let format = u16_at(loc, sub + 2)?;
        let (metrics, head) = match format {
            17 => (Some(at), 5),
            18 => (Some(at), 8),
            19 => (None, 0),
            _ => return None,
        };
        let bearing = match metrics {
            Some(m) => {
                let d = part(m + 2, 2)?;
                (u8_at(&d, 0)?, u8_at(&d, 1)?)
            }
            None => (u8_at(loc, sub + 14)?, u8_at(loc, sub + 15)?),
        };
        let n = u32_at(&part(at + head, 4)?, 0)? as usize;
        let mut p = Picture::png(&part(at + head + 4, n)?, ppem as f32)?;
        p.left = bearing.0 as i8 as f32;
        p.top = bearing.1 as i8 as f32;
        Some(p)
    }
}

/// The smallest strike of at least `size` pixels per em, else the biggest.
fn best_strike(all: impl Iterator<Item = (u16, usize)>, size: f32) -> Option<(u16, usize)> {
    all.filter(|s| s.0 > 0).min_by_key(|&(ppem, _)| {
        let small = (ppem as f32) < size;
        (small, if small { u16::MAX - ppem } else { ppem })
    })
}

impl Picture {
    fn png(data: &[u8], size: f32) -> Option<Picture> {
        let (w, h) = cs_codec::png::dimensions(data).ok()?;
        if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
            return None;
        }
        let img = cs_codec::png::decode(data).ok()?;
        let premultiplied = |p: &[u8]| {
            let a = p[3] as f32 / 255.0;
            let c = |v: u8| v as f32 / 255.0 * a;
            [c(p[0]), c(p[1]), c(p[2]), a, 0.0]
        };
        Some(Picture {
            w: w as usize,
            h: h as usize,
            left: 0.0,
            top: 0.0,
            px: img.data.chunks_exact(4).map(premultiplied).collect(),
            size,
        })
    }

    /// The picture scaled to `size` px per em.
    fn at(self, size: f32) -> Option<Painted> {
        let k = size / self.size;
        let left = (self.left * k).floor();
        let top = (self.top * k).ceil();
        let right = ((self.left + self.w as f32) * k).ceil();
        let bottom = ((self.top - self.h as f32) * k).floor();
        let (w, h) = (right - left, top - bottom);
        if !(w >= 1.0 && h >= 1.0 && w * h <= crate::MAX_GLYPH_PIXELS as f32) {
            return None;
        }
        let (w, h) = (w as usize, h as usize);
        let px = if k == 1.0 && (w, h) == (self.w, self.h) {
            self.px
        } else {
            let columns = weights(self.w, w, k, self.left * k - left);
            let rows = weights(self.h, h, k, top - self.top * k);
            // rows first: each output row adds up a few input rows
            let mut out = Vec::with_capacity(w * h);
            let mut line = vec![Px::default(); self.w];
            for (y0, ws) in &rows {
                line.fill(Px::default());
                for (y, k) in (*y0..).zip(ws) {
                    for (o, p) in line.iter_mut().zip(&self.px[y * self.w..][..self.w]) {
                        add(o, p, *k);
                    }
                }
                for (x0, ws) in &columns {
                    let mut o = Px::default();
                    for (p, k) in line[*x0..].iter().zip(ws) {
                        add(&mut o, p, *k);
                    }
                    out.push(o);
                }
            }
            out
        };
        let byte = |v: f32| (v * 255.0 + 0.5) as u8; // saturates
        let any_ink = px.iter().any(|p| p[4] > 0.0);
        Some(Painted {
            width: w as u32,
            height: h as u32,
            left: left as i32,
            top: top as i32,
            alpha: px.iter().map(|p| byte(p[3])).collect(),
            colors: Colors {
                rgb: px.iter().map(|p| [0, 1, 2].map(|i| byte(p[i]))).collect(),
                ink: if any_ink {
                    px.iter().map(|p| byte(p[4])).collect()
                } else {
                    Vec::new()
                },
            },
        })
    }
}

fn add(o: &mut Px, p: &Px, k: f32) {
    for (o, p) in o.iter_mut().zip(p) {
        *o += p * k;
    }
}

/// For each of `to` pixels, which of `from` pixels it is made of (the first
/// one, and their weights) when scaled by `k` and moved by `shift`.
fn weights(from: usize, to: usize, k: f32, shift: f32) -> Vec<(usize, Vec<f32>)> {
    let reach = (1.0 / k).max(1.0);
    (0..to)
        .map(|i| {
            let at = (i as f32 + 0.5 - shift) / k - 0.5;
            let first = (at - reach).ceil().max(0.0) as usize;
            let last = ((at + reach).floor().max(0.0) as usize).min(from - 1);
            let first = first.min(last);
            let mut ws: Vec<f32> = (first..=last)
                .map(|j| (1.0 - (j as f32 - at).abs() / reach).max(0.0))
                .collect();
            // what falls outside the picture is empty
            let all: f32 = {
                let (a, b) = ((at - reach).ceil() as i64, (at + reach).floor() as i64);
                (a..=b)
                    .map(|j| (1.0 - (j as f32 - at).abs() / reach).max(0.0))
                    .sum()
            };
            ws.iter_mut().for_each(|w| *w /= all.max(1e-6));
            (first, ws)
        })
        .collect()
}

/// How a `COLR` glyph starts.
enum Start {
    /// Version 0: where its layers are, and how many.
    Layers(usize, usize),
    /// Version 1: the offset of its paint.
    Paint(usize),
}

impl Start {
    fn find(t: &[u8], gid: u16) -> Option<Start> {
        let search = |at: usize, n: usize, size: usize| {
            let (mut lo, mut hi) = (0, n);
            while lo < hi {
                let mid = (lo + hi) / 2;
                match u16_at(t, at + mid * size)?.cmp(&gid) {
                    std::cmp::Ordering::Less => lo = mid + 1,
                    std::cmp::Ordering::Greater => hi = mid,
                    std::cmp::Ordering::Equal => return Some(at + mid * size),
                }
            }
            None
        };
        if u16_at(t, 0)? >= 1 {
            if let Some(list) = u32_at(t, 14).filter(|&o| o != 0) {
                let list = list as usize;
                if let Some(r) = search(list + 4, u32_at(t, list)?.min(1 << 16) as usize, 6) {
                    return Some(Start::Paint(list + u32_at(t, r + 2)? as usize));
                }
            }
        }
        let r = search(u32_at(t, 4)? as usize, u16_at(t, 2)? as usize, 6)?;
        let (first, n) = (u16_at(t, r + 2)? as usize, u16_at(t, r + 4)? as usize);
        if first + n > u16_at(t, 12)? as usize || n > MAX_PAINTS {
            return None;
        }
        Some(Start::Layers(u32_at(t, 8)? as usize + 4 * first, n))
    }
}

/// The box a version 1 glyph says it stays in.
fn clip_box(t: &[u8], gid: u16) -> Option<(f32, f32, f32, f32)> {
    let list = u32_at(t, 22).filter(|&o| o != 0)? as usize;
    let (mut lo, mut hi) = (0, u32_at(t, list + 1)?.min(1 << 16) as usize);
    while lo < hi {
        let mid = (lo + hi) / 2;
        let r = list + 5 + 7 * mid;
        if gid < u16_at(t, r)? {
            hi = mid;
        } else if gid > u16_at(t, r + 2)? {
            lo = mid + 1;
        } else {
            let b = list + u24_at(t, r + 4)?;
            let v = |i: usize| i16_at(t, b + 1 + 2 * i).map(f32::from);
            return Some((v(0)?, v(1)?, v(2)?, v(3)?));
        }
    }
    None
}

struct Painter<'a> {
    font: &'a Font,
    t: &'a [u8],
    palette: &'a [u8],
    w: usize,
    h: usize,
    work: usize,
    paints: usize,
    /// The glyphs being drawn: none may contain itself.
    open: Vec<u16>,
}

impl Painter<'_> {
    /// Entry `i` of the first palette, times `alpha`.
    fn color(&self, i: u16, alpha: f32) -> Px {
        let alpha = alpha.clamp(0.0, 1.0);
        if i == 0xFFFF {
            return [0.0, 0.0, 0.0, alpha, alpha];
        }
        let find = || {
            let p = self.palette;
            if i >= u16_at(p, 2)? {
                return None;
            }
            let at = u32_at(p, 8)? as usize + 4 * (u16_at(p, 12)? as usize + i as usize);
            let c: [u8; 4] = p.get(at..at + 4)?.try_into().ok()?;
            let [b, g, r, a] = c.map(|v| v as f32 / 255.0);
            let a = a * alpha;
            Some([r * a, g * a, b * a, a, 0.0])
        };
        find().unwrap_or_default()
    }

    fn charge(&mut self, n: usize) -> Option<()> {
        self.work = self.work.checked_sub(n)?;
        Some(())
    }

    /// The pixels of glyph `gid` under `m`, inside `clip`.
    fn cover(&mut self, gid: u16, m: Affine, clip: Option<&[u8]>) -> Option<Vec<u8>> {
        self.charge(PAINT_WORK + 2 * self.w * self.h)?;
        let o = self.font.outline(gid)?;
        let points: usize = o.contours.iter().map(Vec::len).sum();
        self.charge(points * 64)?;
        let map = |p: &Point| {
            let far = |v: f32| v.clamp(-16384.0, 16384.0);
            Point {
                x: far(m[0] * p.x + m[2] * p.y + m[4]),
                y: -far(m[1] * p.x + m[3] * p.y + m[5]),
                on: p.on,
            }
        };
        let o = Outline {
            contours: (o.contours.iter())
                .map(|c| c.iter().map(map).collect())
                .collect(),
            ..Outline::default()
        };
        let mut cover = raster::rasterize(&o, 1.0, 0.0, 0.0, self.w, self.h, 0.0);
        if let Some(clip) = clip {
            for (c, k) in cover.iter_mut().zip(clip) {
                *c = ((*c as u32 * *k as u32 + 127) / 255) as u8;
            }
        }
        Some(cover)
    }

    /// Paint `color` of each pixel's centre over `px`, inside `clip`.
    fn fill(
        &mut self,
        px: &mut [Px],
        clip: Option<&[u8]>,
        color: impl Fn(f32, f32) -> Px,
    ) -> Option<()> {
        self.charge(PAINT_WORK + self.w * self.h)?;
        for (i, d) in px.iter_mut().enumerate() {
            let k = clip.map_or(255, |c| c[i]);
            if k != 0 {
                let (x, y) = (i % self.w, i / self.w);
                let s = color(x as f32 + 0.5, y as f32 + 0.5).map(|v| v * k as f32 / 255.0);
                *d = over(s, *d);
            }
        }
        Some(())
    }

    /// Paint what is at offset `o` onto `px`. `m` takes font units to
    /// pixels. `None`: too much work, or a damaged font.
    fn paint(
        &mut self,
        px: &mut Vec<Px>,
        o: usize,
        m: Affine,
        clip: Option<&[u8]>,
        depth: u32,
    ) -> Option<()> {
        self.paints = self.paints.checked_sub(1)?;
        if depth > MAX_DEPTH {
            return None;
        }
        let t = self.t;
        let int = |i: usize| i16_at(t, o + i).map(f32::from);
        let fixed = |i: usize| f2dot14(t, o + i);
        let child = || Some(o + u24_at(t, o + 1)?);
        let format = u8_at(t, o)?;
        // the odd ones of a pair vary with the font's axes; their default
        // values are used
        let transform: Affine = match format {
            1 => {
                let list = u32_at(t, 18).filter(|&v| v != 0)? as usize;
                let (n, first) = (u8_at(t, o + 1)? as usize, u32_at(t, o + 2)? as usize);
                for i in first..first.checked_add(n)? {
                    if i >= u32_at(t, list)? as usize {
                        return None;
                    }
                    let layer = list + u32_at(t, list + 4 + 4 * i)? as usize;
                    self.paint(px, layer, m, clip, depth + 1)?;
                }
                return Some(());
            }
            2 | 3 => {
                let c = self.color(u16_at(t, o + 1)?, fixed(3)?);
                return self.fill(px, clip, |_, _| c);
            }
            4..=9 => return self.gradient(px, o, format, m, clip),
            10 => {
                let gid = u16_at(t, o + 4)?;
                let Some(cover) = self.cover(gid, m, clip) else {
                    return (self.work > 0).then_some(());
                };
                return self.paint(px, child()?, m, Some(&cover), depth + 1);
            }
            11 => {
                let gid = u16_at(t, o + 1)?;
                if self.open.contains(&gid) {
                    return None;
                }
                let Some(Start::Paint(o)) = Start::find(t, gid) else {
                    return Some(());
                };
                self.open.push(gid);
                let done = self.paint(px, o, m, clip, depth + 1);
                self.open.pop();
                return done;
            }
            12 | 13 => {
                let at = o + u24_at(t, o + 4)?;
                let v = |i: usize| Some(u32_at(t, at + 4 * i)? as i32 as f32 / 65536.0);
                [v(0)?, v(1)?, v(2)?, v(3)?, v(4)?, v(5)?]
            }
            14 | 15 => [1.0, 0.0, 0.0, 1.0, int(4)?, int(6)?],
            16 | 17 => [fixed(4)?, 0.0, 0.0, fixed(6)?, 0.0, 0.0],
            18 | 19 => around(
                [fixed(4)?, 0.0, 0.0, fixed(6)?, 0.0, 0.0],
                int(8)?,
                int(10)?,
            ),
            20 | 21 => [fixed(4)?, 0.0, 0.0, fixed(4)?, 0.0, 0.0],
            22 | 23 => around([fixed(4)?, 0.0, 0.0, fixed(4)?, 0.0, 0.0], int(6)?, int(8)?),
            24..=27 => {
                let (s, c) = (fixed(4)? * std::f32::consts::PI).sin_cos();
                let r = [c, s, -s, c, 0.0, 0.0];
                if format < 26 {
                    r
                } else {
                    around(r, int(6)?, int(8)?)
                }
            }
            28..=31 => {
                let tan = |v: f32| (v * std::f32::consts::PI).tan();
                let r = [1.0, tan(fixed(6)?), -tan(fixed(4)?), 1.0, 0.0, 0.0];
                if format < 30 {
                    r
                } else {
                    around(r, int(8)?, int(10)?)
                }
            }
            32 => {
                self.charge(PAINT_WORK + 4 * self.w * self.h)?;
                let mut back = vec![Px::default(); px.len()];
                let mut front = back.clone();
                self.paint(&mut back, o + u24_at(t, o + 5)?, m, clip, depth + 1)?;
                self.paint(&mut front, child()?, m, clip, depth + 1)?;
                let mode = u8_at(t, o + 4)?;
                for ((d, b), f) in px.iter_mut().zip(back).zip(front) {
                    *d = over(blend(mode, f, b), *d);
                }
                return Some(());
            }
            _ => return Some(()),
        };
        self.paint(px, child()?, then(transform, m), clip, depth + 1)
    }

    fn gradient(
        &mut self,
        px: &mut [Px],
        o: usize,
        format: u8,
        m: Affine,
        clip: Option<&[u8]>,
    ) -> Option<()> {
        let t = self.t;
        let line = o + u24_at(t, o + 1)?;
        let step = if format & 1 == 0 { 6 } else { 10 };
        let extend = u8_at(t, line)?;
        let n = (u16_at(t, line + 1)? as usize).min(256);
        let mut stops = Vec::with_capacity(n);
        for i in 0..n {
            let s = line + 3 + step * i;
            let c = self.color(u16_at(t, s + 2)?, f2dot14(t, s + 4)?);
            stops.push((f2dot14(t, s)?, c));
        }
        stops.lean_sort_by(|a, b| a.0.total_cmp(&b.0));
        let (Some(first), Some(last)) = (stops.first().copied(), stops.last().copied()) else {
            return Some(());
        };
        let Some(back) = invert(m) else {
            return Some(());
        };
        let span = last.0 - first.0;
        let at = |v: f32| -> Px {
            let mut v = v;
            if span > 0.0 && extend != 0 {
                let u = (v - first.0) / span;
                let turn = u.floor();
                let u = u - turn;
                let flip = extend == 2 && turn.rem_euclid(2.0) == 1.0;
                v = first.0 + span * if flip { 1.0 - u } else { u };
            }
            let i = stops.partition_point(|s| s.0 <= v);
            if i == 0 {
                return first.1;
            }
            let Some(b) = stops.get(i) else {
                return last.1;
            };
            let a = stops[i - 1];
            let k = (v - a.0) / (b.0 - a.0);
            std::array::from_fn(|c| a.1[c] + (b.1[c] - a.1[c]) * k)
        };
        let int = |i: usize| i16_at(t, o + 4 + 2 * i).map(f32::from);
        let radius = |i: usize| u16_at(t, o + 4 + 2 * i).map(f32::from);
        let local = |x: f32, y: f32| {
            (
                back[0] * x + back[2] * y + back[4],
                back[1] * x + back[3] * y + back[5],
            )
        };
        self.charge(stops.len() * 16)?;
        match format {
            4 | 5 => {
                let (x0, y0) = (int(0)?, int(1)?);
                let (dx, dy) = (int(2)? - x0, int(3)? - y0);
                // the third point turns the lines of equal colour
                let (qx, qy) = (int(4)? - x0, int(5)? - y0);
                let q = qx * qx + qy * qy;
                let k = if q > 0.0 {
                    (dx * qx + dy * qy) / q
                } else {
                    0.0
                };
                let (dx, dy) = (dx - k * qx, dy - k * qy);
                let d = dx * dx + dy * dy;
                if d == 0.0 {
                    return Some(());
                }
                self.fill(px, clip, |x, y| {
                    let (x, y) = local(x, y);
                    at(((x - x0) * dx + (y - y0) * dy) / d)
                })
            }
            6 | 7 => {
                let (x0, y0, r0) = (int(0)?, int(1)?, radius(2)?);
                let (dx, dy, dr) = (int(3)? - x0, int(4)? - y0, radius(5)? - r0);
                let a = dx * dx + dy * dy - dr * dr;
                self.fill(px, clip, |x, y| {
                    let (x, y) = local(x, y);
                    let (px, py) = (x - x0, y - y0);
                    let b = px * dx + py * dy + r0 * dr;
                    let c = px * px + py * py - r0 * r0;
                    // the biggest circle through the point
                    let fits = |t: &f32| t.is_finite() && r0 + t * dr >= 0.0;
                    let v = if a.abs() < 1e-3 {
                        Some(c / (2.0 * b)).filter(fits)
                    } else {
                        let root = (b * b - a * c).sqrt();
                        let (p, q) = ((b + root) / a, (b - root) / a);
                        [p.max(q), p.min(q)].into_iter().find(fits)
                    };
                    v.map_or(Px::default(), &at)
                })
            }
            _ => {
                let (cx, cy) = (int(0)?, int(1)?);
                let turn = |i: usize| Some((f2dot14(t, o + 4 + 2 * i)? + 1.0) / 2.0);
                let (a, b) = (turn(2)?, turn(3)?);
                if a == b {
                    return Some(());
                }
                self.fill(px, clip, |x, y| {
                    let (x, y) = local(x, y);
                    let v = ((y - cy).atan2(x - cx) / std::f32::consts::TAU).rem_euclid(1.0);
                    at((v - a) / (b - a))
                })
            }
        }
    }
}

/// `m` about the point (`x`, `y`).
fn around(m: Affine, x: f32, y: f32) -> Affine {
    then(
        then([1.0, 0.0, 0.0, 1.0, -x, -y], m),
        [1.0, 0.0, 0.0, 1.0, x, y],
    )
}

fn over(s: Px, d: Px) -> Px {
    let k = 1.0 - s[3];
    std::array::from_fn(|i| s[i] + d[i] * k)
}

/// The composite mode `mode` of `COLR`, premultiplied.
fn blend(mode: u8, s: Px, d: Px) -> Px {
    let (sa, da) = (s[3], d[3]);
    // the Porter-Duff ones: how much of each
    let (fs, fd) = match mode {
        0 => (0.0, 0.0),
        1 => (1.0, 0.0),
        2 => (0.0, 1.0),
        4 => (1.0 - da, 1.0),
        5 => (da, 0.0),
        6 => (0.0, sa),
        7 => (1.0 - da, 0.0),
        8 => (0.0, 1.0 - sa),
        9 => (da, 1.0 - sa),
        10 => (1.0 - da, sa),
        11 => (1.0 - da, 1.0 - sa),
        12 => (1.0, 1.0),
        _ => (1.0, 1.0 - sa),
    };
    let mut out: Px = std::array::from_fn(|i| (s[i] * fs + d[i] * fd).min(1.0));
    if (13..=27).contains(&mode) && sa > 0.0 && da > 0.0 {
        let (front, back) = ([0, 1, 2].map(|i| s[i] / sa), [0, 1, 2].map(|i| d[i] / da));
        let hsl = match mode {
            24 => with_lum(with_sat(front, sat(back)), lum(back)),
            25 => with_lum(with_sat(back, sat(front)), lum(back)),
            26 => with_lum(front, lum(back)),
            _ => with_lum(back, lum(front)),
        };
        for i in 0..3 {
            let (a, b) = (front[i], back[i]);
            let hard = |a: f32, b: f32| {
                if a <= 0.5 {
                    2.0 * a * b
                } else {
                    1.0 - 2.0 * (1.0 - a) * (1.0 - b)
                }
            };
            let v = match mode {
                13 => a + b - a * b,
                14 => hard(b, a),
                15 => a.min(b),
                16 => a.max(b),
                17 if b == 0.0 => 0.0,
                17 => (b / (1.0 - a).max(1e-6)).min(1.0),
                18 if b >= 1.0 => 1.0,
                18 => 1.0 - ((1.0 - b) / a.max(1e-6)).min(1.0),
                19 => hard(a, b),
                20 if a <= 0.5 => b - (1.0 - 2.0 * a) * b * (1.0 - b),
                20 => {
                    let root = if b <= 0.25 {
                        ((16.0 * b - 12.0) * b + 4.0) * b
                    } else {
                        b.sqrt()
                    };
                    b + (2.0 * a - 1.0) * (root - b)
                }
                21 => (a - b).abs(),
                22 => a + b - 2.0 * a * b,
                23 => a * b,
                _ => hsl[i],
            };
            out[i] = s[i] * (1.0 - da) + d[i] * (1.0 - sa) + sa * da * v;
        }
    }
    out
}

fn lum(c: [f32; 3]) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

fn sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

fn with_sat(c: [f32; 3], s: f32) -> [f32; 3] {
    let low = c[0].min(c[1]).min(c[2]);
    let k = if sat(c) > 0.0 { s / sat(c) } else { 0.0 };
    c.map(|v| (v - low) * k)
}

fn with_lum(c: [f32; 3], l: f32) -> [f32; 3] {
    let c = c.map(|v| v + l - lum(c));
    let (low, high) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
    // towards grey until every channel fits
    let k = (l / (l - low).max(1e-6)).min((1.0 - l) / (high - l).max(1e-6));
    c.map(|v| l + (v - l) * k.clamp(0.0, 1.0))
}
