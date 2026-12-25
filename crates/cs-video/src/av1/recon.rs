//! What is left after prediction (sections 5.11.34 to 5.11.47 and 7.12 of the
//! specification): the coefficients of transforms, and the blocks out of the
//! picture itself, which are predicted one transform at a time.

use super::block::*;
use super::intra::{Ask, FIRST};
use super::size::*;
use super::tables::{AC_Q, DC_Q, QUANT_MATRICES};
use super::transform::{Residual, DCT_DCT, IDTX};
use super::{Block, Cur, Tile};
use crate::Result;
use std::sync::OnceLock;

/// The order of coefficients: diagonally, or by columns.
struct Scans {
    diagonal: [Vec<u16>; 19],
    columns: [Vec<u16>; 19],
    rows: Vec<u16>,
}

fn scans() -> &'static Scans {
    static SCANS: OnceLock<Scans> = OnceLock::new();
    SCANS.get_or_init(|| {
        let size = |tx: usize| (4 << tx_wide(tx as u8).min(3), 4 << tx_high(tx as u8).min(3));
        Scans {
            diagonal: std::array::from_fn(|tx| {
                let (w, h): (usize, usize) = size(tx);
                let mut scan = Vec::with_capacity(w * h);
                for d in 0..w + h - 1 {
                    let rows = d.saturating_sub(w - 1)..=d.min(h - 1);
                    let at = |r: usize| (r * w + d - r) as u16;
                    if w > h || (w == h && d % 2 == 0) {
                        scan.extend(rows.rev().map(at));
                    } else {
                        scan.extend(rows.map(at));
                    }
                }
                scan
            }),
            columns: std::array::from_fn(|tx| {
                let (w, h): (usize, usize) = size(tx);
                let all = (0..w).flat_map(|c| (0..h).map(move |r| (r * w + c) as u16));
                all.collect()
            }),
            rows: (0..256).collect(),
        }
    })
}

/// How a transform type is told: which of the sets, and the types of each.
const INTRA_SETS: [&[u8]; 3] = [&[0], &[9, 0, 10, 11, 3, 1, 2], &[9, 0, 3, 1, 2]];
const INTER_SETS: [&[u8]; 4] = [
    &[0],
    &[9, 10, 11, 12, 13, 14, 15, 0, 1, 2, 4, 5, 3, 6, 7, 8],
    &[9, 10, 11, 0, 1, 2, 4, 5, 3, 6, 7, 8],
    &[9, 0],
];

/// What to add to the context of a coefficient by its place, for transforms
/// as wide as high, higher, and wider.
const PLACES: [[u8; 25]; 3] = {
    let mut p = [[21; 25]; 3];
    let mut i = 0;
    while i < 25 {
        let (r, c) = (i / 5, i % 5);
        if r + c < 4 {
            p[0][i] = if r + c < 2 { 1 } else { 6 };
            p[1][i] = 6;
            p[2][i] = 6;
        }
        if r < 2 {
            p[1][i] = 11;
        }
        if c < 2 {
            p[2][i] = 16;
        }
        i += 1;
    }
    (p[0][0], p[1][0], p[2][0]) = (0, 0, 0);
    p
};

/// Memory for work on one block.
pub struct Scratch {
    coefs: [i32; 1024],
    levels: [u8; 36 * 36],
    residual: [i32; 4096],
    /// Types of transforms of the block, by place in the superblock.
    tx_types: [u8; 1024],
    /// The brightness that a colour is predicted from.
    luma: [i16; 1024],
}

impl Default for Scratch {
    fn default() -> Scratch {
        Scratch {
            coefs: [0; 1024],
            levels: [0; 36 * 36],
            residual: [0; 4096],
            tx_types: [0; 1024],
            luma: [0; 1024],
        }
    }
}

/// The quantizers of a plane in a block.
#[derive(Clone, Copy, Default)]
struct Quantizer {
    dc: u32,
    ac: u32,
    matrix: Option<u8>,
}

impl Tile<'_> {
    fn sub(&self, plane: usize) -> (usize, usize) {
        match plane {
            0 => (0, 0),
            _ => (self.s.sub.0 as usize, self.s.sub.1 as usize),
        }
    }

    /// The size of a plane of a block, in units of 4 pixels.
    pub fn plane_size(&self, b: &Cur, plane: usize) -> (usize, usize) {
        let (sx, sy) = self.sub(plane);
        ((b.w >> sx).max(1), (b.h >> sy).max(1))
    }

    pub fn reset_contexts(&mut self, b: &Cur) {
        for plane in 0..if b.chroma { 3 } else { 1 } {
            let (sx, sy) = self.sub(plane);
            let (w, h) = self.plane_size(b, plane);
            self.above[plane][b.c >> sx..][..w].fill(0);
            self.left[plane][(b.r & 31) >> sy..][..h].fill(0);
        }
    }

    /// Forget which parts of a superblock were drawn.
    pub fn clear_drawn(&mut self, r: usize, c: usize, size: usize) {
        for plane in 0..self.s.planes() {
            let (sx, sy) = self.sub(plane);
            let w = (self.cols.1 - c) >> sx;
            let h = (self.rows.1 - r) >> sy;
            let d = &mut self.drawn[plane];
            *d = [0; 34];
            // (place -1 is bit 0)
            d[0] = (1u64 << (w + 1).min((size >> sx) + 2)) - 1;
            d[1..][..h.min(size >> sy)].fill(1);
        }
    }

    fn mark_drawn(&mut self, plane: usize, x4: usize, y4: usize, w: usize, h: usize) {
        let (sx, sy) = self.sub(plane);
        let mask = if self.s.sb128 { 31 } else { 15 };
        let (x, y) = (x4 & (mask >> sx), y4 & (mask >> sy));
        for row in &mut self.drawn[plane][y + 1..][..h] {
            *row |= ((1u64 << w) - 1) << (x + 1);
        }
    }

    /// Whether there is something above to the right, and below to the left.
    pub fn corners(&self, plane: usize, x4: usize, y4: usize, w: usize, h: usize) -> (bool, bool) {
        let (sx, sy) = self.sub(plane);
        let mask = if self.s.sb128 { 31 } else { 15 };
        let (x, y) = (x4 & (mask >> sx), y4 & (mask >> sy));
        let d = &self.drawn[plane];
        (d[y] >> (x + w + 1) & 1 == 1, d[y + h + 1] >> x & 1 == 1)
    }

    fn is_smooth(&self, b: &Cur, plane: usize) -> bool {
        let smooth = |n: &Block| {
            let mode = match plane {
                0 => n.mode,
                _ if n.refs[0] > 0 => return false,
                _ => n.uv_mode,
            };
            (SMOOTH..=SMOOTH_H).contains(&mode)
        };
        if plane == 0 {
            return b.above.is_some_and(|n| smooth(&n)) || b.before.is_some_and(|n| smooth(&n));
        }
        let (sx, sy) = self.s.sub;
        let (r, c) = (b.r, b.c);
        let above = b.up_uv && {
            let c = c + (sx && c & 1 == 0) as usize;
            smooth(self.at(r - 1 - (sy && r & 1 == 1) as usize, c))
        };
        above
            || b.left_uv && {
                let r = r + (sy && r & 1 == 0) as usize;
                smooth(self.at(r, c - 1 - (sx && c & 1 == 1) as usize))
            }
    }

    /// Look at the pixels around a block, for a prediction from them.
    pub fn intra(
        &mut self,
        b: &Cur,
        plane: usize,
        at: (usize, usize),
        size: (usize, usize),
    ) -> Ask {
        let ((x, y), (w, h)) = (at, size);
        let (sx, sy) = self.sub(plane);
        let (x0, y0) = (b.c >> sx << 2, b.r >> sy << 2);
        let (up, left) = match plane {
            0 => (b.up, b.left),
            _ => (b.up_uv, b.left_uv),
        };
        let have_left = left || x > x0;
        let have_above = up || y > y0;
        let (right, below) = self.corners(plane, x >> 2, y >> 2, w >> 2, h >> 2);
        let (max_x, max_y) = ((self.h.mi_cols * 4) >> sx, (self.h.mi_rows * 4) >> sy);
        let p = &self.pic.planes[plane];
        let e = &mut *self.edges;
        let n = w + h;
        let half = 1u16 << (self.s.depth - 1);
        let pixel = |x: usize, y: usize| p.data[y * p.stride + x];
        let above = &mut e.above[FIRST..][..n];
        if have_above {
            let seen = (if right { 2 * w } else { w }).min(max_x - x).min(n);
            above[..seen].copy_from_slice(&p.data[(y - 1) * p.stride + x..][..seen]);
            let last = above[seen - 1];
            above[seen..].fill(last);
        } else {
            above.fill(if have_left { pixel(x - 1, y) } else { half - 1 });
        }
        let col = &mut e.left[FIRST..][..n];
        if have_left {
            let seen = (if below { 2 * h } else { h }).min(max_y - y).min(n);
            let rows = p.data[y * p.stride + x - 1..].chunks(p.stride);
            for (l, row) in col[..seen].iter_mut().zip(rows) {
                *l = row[0];
            }
            let last = col[seen - 1];
            col[seen..].fill(last);
        } else {
            col.fill(if have_above {
                pixel(x, y - 1)
            } else {
                half + 1
            });
        }
        let corner = match (have_above, have_left) {
            (true, true) => pixel(x - 1, y - 1),
            (true, false) => pixel(x, y - 1),
            (false, true) => pixel(x - 1, y),
            _ => half,
        };
        (e.above[FIRST - 1], e.left[FIRST - 1]) = (corner, corner);
        Ask {
            mode: DC,
            angle: 0,
            recursive: None,
            filter: self.s.intra_edge,
            smooth: false,
            have_left,
            have_above,
            w,
            h,
            rest: (max_x - x, max_y - y),
            depth: self.s.depth,
        }
    }

    pub fn residual(&mut self, b: &Cur) -> Result<()> {
        let q = match self.h.delta_q {
            Some(_) => self.q,
            None => self.h.q,
        };
        let q = self.h.qindex(b.b.segment as usize, q) as i32;
        let depth = (self.s.depth as usize - 8) / 2;
        let quantizers: [Quantizer; 3] = std::array::from_fn(|i| {
            let (dc, ac) = self.h.q_delta[i];
            let at = |d: i32| (q + d).clamp(0, 255) as usize;
            Quantizer {
                dc: DC_Q[depth][at(dc)] as u32,
                ac: AC_Q[depth][at(ac)] as u32,
                matrix: self.h.qm.map(|m| m[i]).filter(|&m| m < 15 && !b.lossless),
            }
        });
        let planes = if b.chroma { 3 } else { 1 };
        for cy in (0..b.h).step_by(16) {
            for cx in (0..b.w).step_by(16) {
                for (plane, q) in quantizers.iter().enumerate().take(planes) {
                    let (sx, sy) = self.sub(plane);
                    let (r, c) = (b.r + cy, b.c + cx);
                    let (x, y) = (c >> sx, r >> sy);
                    let (w, h) = self.plane_size(b, plane);
                    let (w, h) = (w.min(16 >> sx), h.min(16 >> sy));
                    if b.b.is_inter && !b.lossless && plane == 0 {
                        self.tree(b, q, x, y, w, h);
                        continue;
                    }
                    let tx = if plane == 0 { b.tx } else { b.b.tx_uv };
                    for y in (y..y + h).step_by(1 << tx_high(tx)) {
                        for x in (x..x + w).step_by(1 << tx_wide(tx)) {
                            self.transform(b, q, plane, x, y, tx);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// The transforms in a part of a block, which can be of many sizes.
    fn tree(&mut self, b: &Cur, q: &Quantizer, x: usize, y: usize, w: usize, h: usize) {
        if x >= self.h.mi_cols || y >= self.h.mi_rows {
            return;
        }
        let tx = self.info.tx[y * self.h.mi_cols + x];
        if w <= 1 << tx_wide(tx) && h <= 1 << tx_high(tx) {
            let tx = tx_size(w.ilog2(), h.ilog2());
            return self.transform(b, q, 0, x, y, tx);
        }
        let half_w = if w >= h { w / 2 } else { w };
        let half_h = if h >= w { h / 2 } else { h };
        for y in (y..y + h).step_by(half_h) {
            for x in (x..x + w).step_by(half_w) {
                self.tree(b, q, x, y, half_w, half_h);
            }
        }
    }

    /// One transform, at a place in units of 4 pixels.
    fn transform(&mut self, b: &Cur, q: &Quantizer, plane: usize, x4: usize, y4: usize, tx: u8) {
        let (sx, sy) = self.sub(plane);
        if x4 >= self.h.mi_cols >> sx || y4 >= self.h.mi_rows >> sy {
            return;
        }
        let (x, y) = (x4 * 4, y4 * 4);
        let (w4, h4) = (1 << tx_wide(tx), 1 << tx_high(tx));
        let (w, h) = (w4 * 4, h4 * 4);
        if !b.b.is_inter {
            let uv = (plane > 0) as usize;
            if b.b.palette[uv] > 0 {
                let map = &self.color_maps[uv];
                let (x0, y0) = (x - (b.c >> sx << 2), y - (b.r >> sy << 2));
                let p = &mut self.pic.planes[plane];
                let rows = p.data[y * p.stride + x..].chunks_mut(p.stride);
                for (row, map) in rows.zip(map.chunks_exact(64).skip(y0)).take(h) {
                    for (o, &i) in row.iter_mut().zip(&map[x0..][..w]) {
                        *o = b.colors[plane][i as usize & 7];
                    }
                }
            } else {
                let mut ask = self.intra(b, plane, (x, y), (w, h));
                let mode = if plane == 0 { b.b.mode } else { b.b.uv_mode };
                ask.mode = if mode == CFL { DC } else { mode };
                ask.angle = b.angle[uv];
                ask.recursive = b.filter_intra.filter(|_| plane == 0);
                ask.smooth = (V..=D67).contains(&mode) && self.is_smooth(b, plane);
                let p = &mut self.pic.planes[plane];
                let out = &mut p.data[y * p.stride + x..];
                ask.predict(self.edges, out, p.stride);
                if mode == CFL {
                    self.add_luma(plane, x, y, w, h, b.cfl[plane - 1]);
                }
            }
            if plane == 0 {
                self.luma_end = (x + w, y + h);
            }
        }
        if !b.b.skip {
            self.coefs(b, q, plane, x4, y4, tx);
        }
        self.mark_drawn(plane, x4, y4, w4, h4);
    }

    fn add_luma(&mut self, plane: usize, x: usize, y: usize, w: usize, h: usize, alpha: i32) {
        let (sx, sy) = self.sub(plane);
        let top = (1 << self.s.depth) - 1;
        let [luma, colors @ ..] = &mut self.pic.planes;
        let ac = &mut self.scratch.luma[..w * h];
        let (end_x, end_y) = (self.luma_end.0 - (1 << sx), self.luma_end.1 - (1 << sy));
        let mut sum = 0;
        for (i, ac) in ac.chunks_exact_mut(w).enumerate() {
            let ly = ((y + i) << sy).min(end_y);
            let row = &luma.data[ly * luma.stride..][..luma.stride];
            let below = &luma.data[(ly + sy) * luma.stride..][..luma.stride];
            for (j, v) in ac.iter_mut().enumerate() {
                let lx = ((x + j) << sx).min(end_x);
                let mut t = row[lx] + row[lx + sx];
                if sy == 1 {
                    t += below[lx] + below[lx + sx];
                }
                // (a pixel alone was counted twice)
                *v = (t << (2 - sy)) as i16;
                sum += *v as i32;
            }
        }
        let average = (sum + (w * h / 2) as i32) >> (w * h).ilog2();
        let p = &mut colors[plane - 1];
        let rows = p.data[y * p.stride + x..].chunks_mut(p.stride);
        for (row, ac) in rows.zip(ac.chunks_exact(w)) {
            for (o, &v) in row.iter_mut().zip(ac) {
                let v = alpha * (v as i32 - average);
                // (halves away from zero)
                let v = (v + 32 - (v < 0) as i32) >> 6;
                *o = (*o as i32 + v).clamp(0, top) as u16;
            }
        }
    }

    /// Read what kind of transform it is.
    fn tx_type(&mut self, b: &Cur, plane: usize, x4: usize, y4: usize, tx: u8) -> u8 {
        let (small, large) = (tx_wide(tx).min(tx_high(tx)), tx_wide(tx).max(tx_high(tx)));
        let place = |x: usize, y: usize| (y & 31) * 32 + (x & 31);
        let inter = b.b.is_inter;
        let reduced = self.h.reduced_tx;
        let set = match (large, small) {
            (4, _) => 0,
            (3, _) if !inter => 0,
            (3, _) => 3,
            _ if reduced => 2 + inter as usize,
            (_, 2) => 2,
            _ => 1,
        };
        let types = if inter {
            INTER_SETS[set]
        } else {
            INTRA_SETS[set]
        };
        if plane > 0 {
            if b.lossless || large > 3 {
                return DCT_DCT;
            }
            let t = if inter {
                let (sx, sy) = self.sub(plane);
                self.scratch.tx_types[place((x4 << sx).max(b.c), (y4 << sy).max(b.r))]
            } else {
                [0, 1, 2, 0, 3, 1, 2, 2, 1, 3, 1, 2, 3, 0][b.b.uv_mode as usize]
            };
            return if types.contains(&t) { t } else { DCT_DCT };
        }
        let mut t = DCT_DCT;
        if set > 0 && self.h.qindex(b.b.segment as usize, self.h.q) > 0 {
            let (m, sym) = (&mut self.cdf.m, &mut self.sym);
            let small = small as usize;
            let i = if inter {
                match set {
                    1 => sym.symbol(&mut m.inter_tx1[small]),
                    2 => sym.symbol(&mut m.inter_tx2),
                    _ => sym.symbol(&mut m.inter_tx3[small]),
                }
            } else {
                let mode = match b.filter_intra {
                    Some(f) => [0, 1, 2, 6, 0][f as usize],
                    None => b.b.mode as usize,
                };
                match set {
                    1 => sym.symbol(&mut m.intra_tx1[small][mode]),
                    _ => sym.symbol(&mut m.intra_tx2[small][mode]),
                }
            };
            t = types[i];
        }
        self.set_tx_type(x4, y4, tx, t);
        t
    }

    fn set_tx_type(&mut self, x4: usize, y4: usize, tx: u8, t: u8) {
        let rows = self.scratch.tx_types.chunks_exact_mut(32).skip(y4 & 31);
        for row in rows.take(1 << tx_high(tx)) {
            row[x4 & 31..][..1 << tx_wide(tx)].fill(t);
        }
    }

    /// Read the coefficients of a transform and add it to the picture.
    fn coefs(&mut self, b: &Cur, q: &Quantizer, plane: usize, x4: usize, y4: usize, tx: u8) {
        let (sx, sy) = self.sub(plane);
        let (wl, hl) = (tx_wide(tx), tx_high(tx));
        let (w4, h4) = (1usize << wl, 1usize << hl);
        let (y_in_sb, uv) = (y4 & (31 >> sy), (plane > 0) as usize);
        let size = ((wl.min(hl) + wl.max(hl) + 1) >> 1) as usize;
        let above = &self.above[plane][x4..][..w4];
        let left = &self.left[plane][y_in_sb..][..h4];
        // places are 0 past the end of the picture
        let or = |v: &[u8]| v.iter().fold(0, |a, &b| a | b);
        let ctx = if plane == 0 {
            let most = |v: &[u8]| v.iter().map(|&v| v & 63).max().unwrap_or(0);
            let (a, l) = (most(above), most(left));
            if (b.w, b.h) == (w4, h4) {
                0
            } else {
                match (a.min(l), a.max(l)) {
                    (0, 0) => 1,
                    (0, m) => 2 + (m > 3) as usize,
                    (_, ..=3) => 4,
                    (..=3, _) => 5,
                    _ => 6,
                }
            }
        } else {
            let (w, h) = self.plane_size(b, plane);
            let more = if w * h > w4 * h4 { 10 } else { 7 };
            more + (or(above) != 0) as usize + (or(left) != 0) as usize
        };
        let signs = |v: &[u8]| -> i32 { v.iter().map(|&v| [0, -1, 1, 0][v as usize >> 6]).sum() };
        let sign_ctx = match signs(above) + signs(left) {
            0 => 0,
            ..=-1 => 1,
            _ => 2,
        };
        let mut told = 0;
        if self.sym.bool(&mut self.cdf.c.skip[size][ctx]) {
            if plane == 0 {
                self.set_tx_type(x4, y4, tx, DCT_DCT);
            }
        } else {
            let tx_type = self.tx_type(b, plane, x4, y4, tx);
            told = self.read_coefs(q, uv, tx, tx_type, size, sign_ctx);
            let p = &mut self.pic.planes[plane];
            Residual {
                coefs: &mut self.scratch.coefs,
                tx,
                tx_type,
                lossless: b.lossless,
                rows: told as usize >> 9,
                only_dc: told >> 8 & 1 == 1,
                depth: self.s.depth,
            }
            .add(
                &mut p.data[y4 * 4 * p.stride + x4 * 4..],
                p.stride,
                &mut self.scratch.residual,
            );
        }
        let (cols, rows) = (self.h.mi_cols >> sx, self.h.mi_rows >> sy);
        let put = |v: &mut [u8], rest: usize| {
            let n = v.len().min(rest);
            v[..n].fill(told as u8);
            v[n..].fill(0);
        };
        put(&mut self.above[plane][x4..][..w4], cols - x4);
        put(&mut self.left[plane][y_in_sb..][..h4], rows - y4);
    }

    /// Returns what to remember for blocks near (in 8 bits), whether there is
    /// only the first coefficient, and how many rows have some.
    fn read_coefs(
        &mut self,
        q: &Quantizer,
        uv: usize,
        tx: u8,
        tx_type: u8,
        size: usize,
        sign_ctx: usize,
    ) -> u32 {
        let (wl, hl) = (tx_wide(tx), tx_high(tx));
        let (tw, th) = (4usize << wl.min(3), 4usize << hl.min(3));
        let (sym, cdf) = (&mut self.sym, &mut self.cdf.c);
        // 0: both ways, 1: only rows, 2: only columns are transformed
        let class = match tx_type {
            11 | 13 | 15 => 1,
            10 | 12 | 14 => 2,
            _ => 0,
        };
        let scans = scans();
        let scan = match class {
            0 => &scans.diagonal[tx as usize],
            1 => &scans.columns[tx as usize],
            _ => &scans.rows,
        };
        let bits = (wl.min(3) + hl.min(3)) as usize;
        let one_way = (class > 0) as usize;
        let ctx = if bits > 4 { 0 } else { one_way };
        let t = sym.some(&mut cdf.eob[bits][uv][ctx], 5 + bits) as u32 + 1;
        let mut eob = t as usize;
        if t >= 3 {
            let cdf = &mut cdf.eob_extra[size][uv][t as usize - 3];
            let first = sym.bool(cdf) as usize;
            eob = (2 | first) << (t - 3) | sym.literal(t - 3) as usize;
            eob += 1;
        }
        let stride = tw + 4;
        let levels = &mut self.scratch.levels[..stride * (th + 4)];
        let places = &PLACES[match wl.cmp(&hl) {
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Less => 1,
            std::cmp::Ordering::Greater => 2,
        }];
        let scan = &scan[..eob.min(tw * th).min(scan.len())];
        let base = &mut cdf.base[size][uv];
        let more = &mut cdf.more[size.min(3)][uv];
        let shift = tw.ilog2();
        for (c, &pos) in scan.iter().enumerate().rev() {
            let pos = pos as usize;
            let (r, col) = (pos >> shift, pos & (tw - 1));
            let near = &mut levels[r * stride + col..];
            let near = &mut near[..4 * stride + 1];
            let l = |i: usize| near[i] as usize;
            let mut level = if c + 1 == scan.len() {
                let ctx = match c {
                    0 => 0,
                    c if c <= tw * th / 8 => 1,
                    c if c <= tw * th / 4 => 2,
                    _ => 3,
                };
                sym.symbol(&mut cdf.base_eob[size][uv][ctx]) + 1
            } else {
                let l = |i: usize| near[i].min(3) as usize;
                let sides = l(1) + l(stride);
                let sum = sides
                    + match class {
                        0 => l(stride + 1) + l(2) + l(2 * stride),
                        1 => l(2) + l(3) + l(4),
                        _ => l(2 * stride) + l(3 * stride) + l(4 * stride),
                    };
                let ctx = ((sum + 1) >> 1).min(4);
                let place = match class {
                    0 => places[r.min(4) * 5 + col.min(4)] as usize,
                    1 => 26 + 5 * col.min(2),
                    _ => 26 + 5 * r.min(2),
                };
                let ctx = if class == 0 && pos == 0 {
                    0
                } else {
                    ctx + place
                };
                sym.fast(&mut base[ctx])
            };
            if level > 2 {
                let sum = l(1)
                    + l(stride)
                    + match class {
                        0 => l(stride + 1),
                        1 => l(2),
                        _ => l(2 * stride),
                    };
                let first = match class {
                    0 => r < 2 && col < 2,
                    1 => col == 0,
                    _ => r == 0,
                };
                let ctx = ((sum + 1) >> 1).min(6)
                    + match (pos, first) {
                        (0, _) => 0,
                        (_, true) => 7,
                        _ => 14,
                    };
                for _ in 0..4 {
                    let v = sym.fast(&mut more[ctx]);
                    level += v;
                    if v < 3 {
                        break;
                    }
                }
            }
            near[0] = level as u8;
        }
        let denominator = match wl + hl {
            0..=4 => 0,
            5 | 6 => 1,
            _ => 2,
        };
        let matrix = q.matrix.filter(|_| tx_type < IDTX);
        let top = 1i32 << (7 + self.s.depth);
        let (mut sum, mut rows, mut dc) = (0u32, 0, 0);
        for (c, &pos) in scan.iter().enumerate() {
            let pos = pos as usize;
            let (r, col) = (pos >> shift, pos & (tw - 1));
            let mut level = levels[r * stride + col] as u32;
            if level == 0 {
                continue;
            }
            let negative = match c {
                0 => sym.bool(&mut cdf.dc_sign[uv][sign_ctx]),
                _ => sym.literal(1) == 1,
            };
            if level > 14 {
                let mut n = 0;
                while n < 20 && sym.literal(1) == 0 {
                    n += 1;
                }
                level = ((1 << n | sym.literal(n)) + 14) & 0xfffff;
            }
            if pos == 0 && level > 0 {
                dc = if negative { 1 } else { 2 };
            }
            sum += level;
            rows = rows.max(r + 1);
            let mut k = if pos == 0 { q.dc } else { q.ac };
            if let Some(m) = matrix {
                k = (k * matrix_at(m, uv, (tw, th), r, col) + 16) >> 5;
            }
            let v = ((level as u64 * k as u64) & 0xffffff) as i32 >> denominator;
            self.scratch.coefs[pos] = if negative {
                (-v).max(-top)
            } else {
                v.min(top - 1)
            };
        }
        for row in levels.chunks_exact_mut(stride).take(rows) {
            row.fill(0);
        }
        let only_dc = (scan.len() == 1) as u32;
        (rows as u32) << 9 | only_dc << 8 | dc << 6 | sum.min(63)
    }
}

/// How much coarser a coefficient is, in 32nds.
fn matrix_at(level: u8, uv: usize, (w, h): (usize, usize), r: usize, c: usize) -> u32 {
    let m = &QUANT_MATRICES[(level as usize * 2 + uv) * 1040..][..1040];
    // where it is in a matrix that is larger
    let at = |i: usize, size: usize, whole: usize| {
        let ratio = whole / size;
        ratio * i + ratio.div_ceil(2) - 1
    };
    let v = match w.cmp(&h) {
        std::cmp::Ordering::Equal => {
            let (r, c) = (at(r, h, 32), at(c, w, 32));
            let (low, high) = (r.min(c), r.max(c));
            m[high * (high + 1) / 2 + low]
        }
        std::cmp::Ordering::Greater => m[528 + at(r, h, 16) * 32 + at(c, w, 32)],
        std::cmp::Ordering::Less => m[528 + at(c, w, 16) * 32 + at(r, h, 32)],
    };
    v as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders() {
        let s = scans();
        assert_eq!(s.diagonal[0][..7], [0, 1, 4, 8, 5, 2, 3]);
        assert_eq!(s.diagonal[5][..6], [0, 1, 4, 2, 5, 8]);
        assert_eq!(s.diagonal[6][..6], [0, 8, 1, 16, 9, 2]);
        assert_eq!(s.columns[6][..5], [0, 8, 16, 24, 1]);
        assert_eq!(s.diagonal[4].len(), 1024);
    }
}
