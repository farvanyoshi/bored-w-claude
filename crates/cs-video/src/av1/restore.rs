//! What comes after the other filters: making pictures wider (section 7.16
//! of the specification), and loop restoration (section 7.17), whose filters
//! the stream describes for each part of the picture.

use super::header::{inverse_recenter, Frame, Restore, Sequence};
use super::symbol::Symbols;
use super::tables::UPSCALE;
use super::{Pic, Plane, Tile};

/// How a part of a plane is restored.
#[derive(Clone, Copy)]
pub struct Unit {
    kind: Restore,
    /// Down, then across.
    taps: [[i8; 3]; 2],
    set: u8,
    mix: [i8; 2],
}

impl Default for Unit {
    fn default() -> Unit {
        Unit {
            kind: Restore::None,
            taps: [[3, -7, 15]; 2],
            set: 0,
            mix: [-32, 31],
        }
    }
}

/// Radius and strength of the two box filters.
const SETS: [[(usize, u32); 2]; 16] = [
    [(2, 12), (1, 4)],
    [(2, 15), (1, 6)],
    [(2, 18), (1, 8)],
    [(2, 21), (1, 9)],
    [(2, 24), (1, 10)],
    [(2, 29), (1, 11)],
    [(2, 36), (1, 12)],
    [(2, 45), (1, 13)],
    [(2, 56), (1, 14)],
    [(2, 68), (1, 15)],
    [(0, 0), (1, 5)],
    [(0, 0), (1, 8)],
    [(0, 0), (1, 11)],
    [(0, 0), (1, 14)],
    [(2, 30), (0, 0)],
    [(2, 75), (0, 0)],
];

fn shifts(sub: (bool, bool), plane: usize) -> (usize, usize) {
    match plane {
        0 => (0, 0),
        _ => (sub.0 as usize, sub.1 as usize),
    }
}

/// How many units a plane has across and down; none if it is not restored.
pub fn units(h: &Frame, s: &Sequence, plane: usize) -> (usize, usize) {
    if h.restore[plane] == Restore::None {
        return (0, 0);
    }
    let (sx, sy) = shifts(s.sub, plane);
    let size = h.restore_size[plane];
    let count = |v: usize| ((v + (size >> 1)) / size).max(1);
    (count((h.upscaled + sx) >> sx), count((h.height + sy) >> sy))
}

impl Tile<'_> {
    /// Read the units that start in a superblock.
    pub fn read_units(&mut self, r: usize, c: usize, size: usize) {
        for plane in 0..self.s.planes() {
            let (cols, rows) = units(self.h, self.s, plane);
            if cols == 0 {
                continue;
            }
            let (sx, sy) = shifts(self.s.sub, plane);
            let unit = self.h.restore_size[plane];
            let (mut top, mut bottom) = (4 >> sx, unit);
            if self.h.upscaled != self.h.width {
                (top, bottom) = (top * self.h.superres, bottom * 8);
            }
            let row = |r: usize| (r * (4 >> sy)).div_ceil(unit).min(rows);
            let col = |c: usize| (c * top).div_ceil(bottom).min(cols);
            for y in row(r)..row(r + size) {
                for x in col(c)..col(c + size) {
                    let u = self.read_unit(plane);
                    self.units[plane][y * cols + x] = u;
                }
            }
        }
    }

    fn read_unit(&mut self, plane: usize) -> Unit {
        let (m, sym) = (&mut self.cdf.m, &mut self.sym);
        let kind = match self.h.restore[plane] {
            Restore::Wiener if sym.bool(&mut m.wiener) => Restore::Wiener,
            Restore::SelfGuided if sym.bool(&mut m.self_guided) => Restore::SelfGuided,
            Restore::Switchable => match sym.symbol(&mut m.restoration) {
                0 => Restore::None,
                1 => Restore::Wiener,
                _ => Restore::SelfGuided,
            },
            _ => Restore::None,
        };
        // what is told is the difference to the unit before
        let last = &mut self.last_unit[plane];
        match kind {
            Restore::Wiener => {
                for taps in &mut last.taps {
                    let limits = [(-5, 11, 1), (-23, 9, 2), (-17, 47, 3)];
                    let all = taps.iter_mut().zip(limits);
                    for (t, (low, high, k)) in all.skip((plane > 0) as usize) {
                        *t = number(sym, low, high, k, *t);
                    }
                }
            }
            Restore::SelfGuided => {
                last.set = sym.literal(4) as u8;
                let [first, second] = SETS[last.set as usize & 15].map(|s| s.0 > 0);
                last.mix[0] = match first {
                    true => number(sym, -96, 32, 4, last.mix[0]),
                    false => 0,
                };
                last.mix[1] = match second {
                    true => number(sym, -32, 96, 4, last.mix[1]),
                    false => (128 - last.mix[0] as i32).clamp(-32, 95) as i8,
                };
            }
            _ => {}
        }
        let mut u = *last;
        u.kind = kind;
        if plane > 0 {
            u.taps[0][0] = 0;
            u.taps[1][0] = 0;
        }
        u
    }
}

/// A number from `low` up to below `high`, likely near `r`.
fn number(sym: &mut Symbols, low: i32, high: i32, mut bits: u32, r: i8) -> i8 {
    let (n, near) = (high - low, r as i32 - low);
    let mut sum = 0;
    let mut first = true;
    let v = loop {
        let part = 1 << bits;
        if n <= sum + 3 * part {
            // the rest are all about equally likely
            let rest = (n - sum) as u32;
            let w = 32 - rest.leading_zeros();
            let m = (1 << w) - rest;
            let mut v = sym.literal(w - 1);
            if v >= m {
                v = (v << 1) - m + sym.literal(1);
            }
            break v as i32 + sum;
        }
        if sym.literal(1) == 0 {
            break sym.literal(bits) as i32 + sum;
        }
        sum += part;
        bits += !std::mem::take(&mut first) as u32;
    };
    let v = match near * 2 <= n {
        true => inverse_recenter(near, v),
        false => n - 1 - inverse_recenter(n - 1 - near, v),
    };
    (v + low).clamp(-128, 127) as i8
}

/// Make a picture as wide as it is meant to be.
pub fn widen(pic: &mut Pic, h: &Frame) {
    let top = (1 << pic.depth) - 1;
    let planes = if pic.mono { 1 } else { 3 };
    for plane in 0..planes {
        let (sx, _) = shifts(pic.sub, plane);
        let p = &mut pic.planes[plane];
        if p.data.is_empty() {
            continue;
        }
        let (own, width) = (p.width as i32, (h.upscaled + sx) as i32 >> sx);
        let step = ((own << 14) + width / 2) / width;
        let error = width * step - (own << 14);
        let start = (-((width - own) << 13) + width / 2) / width + 128 - error / 2;
        let start = (start & 0x3fff) - (1 << 14);
        let last = ((h.mi_cols * 4) >> sx) as i32 - 1;
        let stride = (width as usize).next_multiple_of(16);
        let mut data = vec![0; stride * p.height];
        for (out, row) in data
            .chunks_exact_mut(stride)
            .zip(p.data.chunks_exact(p.stride))
        {
            for (x, o) in out[..width as usize].iter_mut().enumerate() {
                let at = start + x as i32 * step;
                let f = &UPSCALE[(at & 0x3fff) as usize >> 8];
                let mut sum = 64;
                for (k, &f) in f.iter().enumerate() {
                    let x = ((at >> 14) + k as i32 - 3).clamp(0, last);
                    sum += row[x as usize] as i32 * f as i32;
                }
                *o = (sum >> 7).clamp(0, top) as u16;
            }
        }
        *p = Plane {
            data,
            stride,
            width: width as usize,
            height: p.height,
        };
    }
}

/// Pixels around a unit that its filters need.
const AROUND: usize = 3;

/// The rows around where the filter starts anew every 64 pixels, two above and
/// two below, as they are before CDEF.
pub fn borders(pic: &Pic, h: &Frame) -> Pic {
    let planes = [0, 1, 2].map(|plane| {
        let p = &pic.planes[plane];
        if h.restore[plane] == Restore::None {
            return Plane::default();
        }
        let (_, sy) = shifts(pic.sub, plane);
        let starts = (1..).map(|i| ((i * 64 - 8) >> sy) - 2);
        let mut data = Vec::new();
        for y in starts.take_while(|y| y + 2 < p.height) {
            for y in y..y + 4 {
                data.extend_from_slice(&p.data[y.min(p.height - 1) * p.stride..][..p.stride]);
            }
        }
        Plane {
            height: data.len() / p.stride,
            data,
            ..*p
        }
    });
    Pic { planes, ..*pic }
}

/// `pic` was filtered with CDEF. `borders` are of before that.
pub fn picture(pic: &mut Pic, borders: &Pic, h: &Frame, units: &[Vec<Unit>; 3]) {
    let mut parts = Vec::new();
    for (i, p) in pic.planes.iter_mut().enumerate() {
        if h.restore[i] == Restore::None || units[i].is_empty() {
            continue;
        }
        let (_, sy) = shifts(pic.sub, i);
        let size = h.restore_size[i];
        let cols = ((p.width + (size >> 1)) / size).max(1);
        let rows = units[i].len() / cols;
        let (stride, mut rest) = (p.stride, &mut p.data[..p.height * p.stride]);
        // the first stripe is less high
        for stripe in 0.. {
            let tall = if stripe == 0 { 56 } else { 64 } >> sy;
            let data;
            (data, rest) = rest.split_at_mut((tall * stride).min(rest.len()));
            if data.is_empty() {
                break;
            }
            let row = (((stripe * 64) >> sy) / size).min(rows - 1);
            parts.push(Stripe {
                units: &units[i][row * cols..][..cols],
                size,
                // (4 rows are kept between two stripes)
                around: &borders.planes[i].data[(stripe * 4).saturating_sub(4) * stride..],
                first: stripe == 0,
                data,
                stride,
                width: p.width,
            });
        }
    }
    let pixels = pic.width * pic.height;
    super::share(pixels, parts.into_iter(), |s: Stripe| s.run(pic.depth));
}

/// Rows of a plane that are filtered without others.
struct Stripe<'a> {
    units: &'a [Unit],
    size: usize,
    /// Rows above, if it is not the first, and below, if it is not the last.
    around: &'a [u16],
    first: bool,
    data: &'a mut [u16],
    stride: usize,
    width: usize,
}

impl Stripe<'_> {
    fn run(self, depth: u32) {
        if self.units.iter().all(|u| u.kind == Restore::None) {
            return;
        }
        let mut work = Work::default();
        let width = self.width;
        let tall = self.data.len() / self.stride;
        // the stripe with what is around it
        let stride = width + 2 * AROUND;
        work.src.resize(stride * (tall + 2 * AROUND), 0);
        for (i, to) in work.src.chunks_exact_mut(stride).enumerate() {
            let around = |i: usize| self.around.get(i * self.stride..);
            let own = |i: usize| &self.data[i * self.stride..];
            let row = match i {
                0..AROUND if self.first => own(0),
                0..AROUND => around(i.saturating_sub(1)).unwrap_or(own(0)),
                _ if i - AROUND < tall => own(i - AROUND),
                _ => {
                    let below = (i - AROUND - tall).min(1) + 2 + 4 * !self.first as usize;
                    around(below)
                        .filter(|r| !r.is_empty())
                        .unwrap_or(own(tall - 1))
                }
            };
            let row = &row[..width];
            to[..AROUND].fill(row[0]);
            to[AROUND..][..width].copy_from_slice(row);
            to[AROUND + width..].fill(row[width - 1]);
        }
        for (i, u) in self.units.iter().enumerate() {
            let x = i * self.size;
            let last = i + 1 == self.units.len();
            let size = (if last { width - x } else { self.size }, tall);
            let out = &mut self.data[x..];
            match u.kind {
                Restore::Wiener => work.wiener(u, x, size, stride, out, self.stride, depth),
                Restore::SelfGuided => work.guided(u, x, size, stride, out, self.stride, depth),
                _ => {}
            }
        }
    }
}

#[derive(Default)]
struct Work {
    src: Vec<u16>,
    half: Vec<i16>,
    /// Sums of columns of pixels, and of their squares.
    columns: Vec<(u32, u32)>,
    /// For each pixel how much of it stays, and what is added.
    parts: Vec<(u32, u32)>,
    smooth: [Vec<i32>; 2],
}

impl Work {
    #[allow(clippy::too_many_arguments)]
    fn wiener(
        &mut self,
        u: &Unit,
        x: usize,
        (w, h): (usize, usize),
        stride: usize,
        out: &mut [u16],
        out_stride: usize,
        depth: u32,
    ) {
        let [down, across] = u.taps.map(|t| {
            let t = t.map(|t| t as i32);
            [t[0], t[1], t[2], 128 - 2 * (t[0] + t[1] + t[2])]
        });
        let low = -(1 << (depth + 3));
        let high = (1 << (depth + 5)) - 1 + low;
        let top = (1 << depth) - 1;
        self.half.resize(w * (h + 6), 0);
        let rows = self.src.chunks_exact(stride);
        for (half, row) in self.half.chunks_exact_mut(w).zip(rows) {
            let row = &row[x..][..w + 6];
            for (i, o) in half.iter_mut().enumerate() {
                let s = &row[i..i + 7];
                let mut sum = s[3] as i32 * across[3];
                for k in 0..3 {
                    sum += (s[k] as i32 + s[6 - k] as i32) * across[k];
                }
                *o = ((sum + 4) >> 3).clamp(low, high) as i16;
            }
        }
        for (y, out) in out.chunks_mut(out_stride).take(h).enumerate() {
            let rows: [&[i16]; 7] = std::array::from_fn(|k| &self.half[(y + k) * w..][..w]);
            for (i, o) in out[..w].iter_mut().enumerate() {
                let mut sum = rows[3][i] as i32 * down[3];
                for k in 0..3 {
                    sum += (rows[k][i] as i32 + rows[6 - k][i] as i32) * down[k];
                }
                *o = ((sum + 1024) >> 11).clamp(0, top) as u16;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn guided(
        &mut self,
        u: &Unit,
        x: usize,
        (w, h): (usize, usize),
        stride: usize,
        out: &mut [u16],
        out_stride: usize,
        depth: u32,
    ) {
        let set = SETS[u.set as usize & 15];
        for (pass, (radius, strength)) in set.into_iter().enumerate() {
            if radius > 0 {
                self.boxes(pass, radius, strength, x, (w, h), stride, depth);
            }
        }
        let mix = u.mix.map(|m| m as i32);
        let rest = 128 - mix[0] - mix[1];
        let top = (1 << depth) - 1;
        for (y, out) in out.chunks_mut(out_stride).take(h).enumerate() {
            let src = &self.src[(y + AROUND) * stride + AROUND + x..][..w];
            let row = |pass: usize| self.smooth[pass].get(y * w..(y + 1) * w).unwrap_or(&[]);
            let (first, second) = (row(0), row(1));
            for (i, (o, &v)) in out[..w].iter_mut().zip(src).enumerate() {
                let own = (v as i32) << 4;
                let a = if set[0].0 > 0 { first[i] } else { own };
                let b = if set[1].0 > 0 { second[i] } else { own };
                let v = mix[1] * own + mix[0] * a + rest * b;
                *o = ((v + 1024) >> 11).clamp(0, top) as u16;
            }
        }
    }

    /// Smooth pixels by how even squares around them are.
    #[allow(clippy::too_many_arguments)]
    fn boxes(
        &mut self,
        pass: usize,
        r: usize,
        strength: u32,
        x: usize,
        (w, h): (usize, usize),
        stride: usize,
        depth: u32,
    ) {
        let side = 2 * r + 1;
        let n = (side * side) as u32;
        let scale = ((1 << 20) + n * n * strength / 2) / (n * n * strength);
        let share = ((1 << 12) + n / 2) / n;
        let more = depth - 8;
        let wide = w + 2;
        self.parts.resize(wide * (h + 2), (0, 0));
        for (i, parts) in self.parts.chunks_exact_mut(wide).enumerate() {
            // (of the first filter only every second row is used)
            if pass == 0 && i % 2 == 1 {
                continue;
            }
            let first = AROUND - 1 + i - r;
            self.columns.clear();
            self.columns.resize(w + 2 + 2 * r, (0, 0));
            for row in first..first + side {
                let row = &self.src[row * stride + x + AROUND - 1 - r..];
                for (sum, &v) in self.columns.iter_mut().zip(row) {
                    sum.0 += v as u32;
                    sum.1 += v as u32 * v as u32;
                }
            }
            for (part, columns) in parts.iter_mut().zip(self.columns.windows(side)) {
                let (mut b, mut a) = (0, 0);
                for c in columns {
                    b += c.0;
                    a += c.1;
                }
                let a = (a + (1 << (2 * more) >> 1)) >> (2 * more);
                let d = (b + (1 << more >> 1)) >> more;
                let p = (a * n).saturating_sub(d * d);
                let z = (p as u64 * scale as u64 + (1 << 19)) >> 20;
                let keep = match z {
                    0 => 1,
                    255.. => 256,
                    z => (((z << 8) + z / 2) / (z + 1)) as u32,
                };
                *part = (keep, ((256 - keep) * b * share + (1 << 11)) >> 12);
            }
        }
        let out = &mut self.smooth[pass];
        out.resize(w * h, 0);
        for (y, out) in out.chunks_exact_mut(w).enumerate() {
            let src = &self.src[(y + AROUND) * stride + AROUND + x..][..w];
            let rows: [&[(u32, u32)]; 3] =
                std::array::from_fn(|k| &self.parts[(y + k) * wide..][..wide]);
            for (i, (o, &v)) in out.iter_mut().zip(src).enumerate() {
                let sum = |weights: [[u32; 3]; 3]| {
                    let mut all = (0, 0);
                    for (row, weights) in rows.iter().zip(weights) {
                        for (part, weight) in row[i..i + 3].iter().zip(weights) {
                            all.0 += part.0 * weight;
                            all.1 += part.1 * weight;
                        }
                    }
                    all
                };
                let ((a, b), shift) = match (pass, y % 2) {
                    (0, 0) => (sum([[5, 6, 5], [0; 3], [5, 6, 5]]), 9),
                    (0, _) => (sum([[0; 3], [5, 6, 5], [0; 3]]), 8),
                    _ => (sum([[3, 4, 3], [4, 4, 4], [3, 4, 3]]), 9),
                };
                *o = ((a * v as u32 + b + (1 << (shift - 1))) >> shift) as i32;
            }
        }
    }
}
