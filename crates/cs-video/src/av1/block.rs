//! What is said of each block of AV1 before its pixels (sections 5.11.4 to
//! 5.11.33 of the specification): how blocks are split, and their modes.

use super::header::*;
use super::size::*;
use super::{Block, Compound, Cur, Mv, Tile, NONE};
use crate::{Error, Result};

// modes of prediction out of the picture itself (13 to 15: see `Block::mode`)
pub const DC: u8 = 0;
pub const V: u8 = 1;
pub const H: u8 = 2;
pub const D67: u8 = 8;
pub const SMOOTH: u8 = 9;
pub const SMOOTH_H: u8 = 11;
pub const PAETH: u8 = 12;
pub const CFL: u8 = 13;
// modes with a motion vector, and with two
pub const NEAREST: u8 = 14;
pub const NEAR: u8 = 15;
pub const GLOBAL: u8 = 16;
pub const NEW: u8 = 17;
pub const NEAREST_NEAREST: u8 = 18;
pub const NEAR_NEAR: u8 = 19;
pub const NEAREST_NEW: u8 = 20;
pub const NEW_NEAREST: u8 = 21;
pub const NEAR_NEW: u8 = 22;
pub const NEW_NEAR: u8 = 23;
pub const GLOBAL_GLOBAL: u8 = 24;
pub const NEW_NEW: u8 = 25;

const BILINEAR: u8 = 3;

/// The two single modes of a double one.
fn both_modes(mode: u8) -> [u8; 2] {
    match mode {
        NEAREST_NEAREST => [NEAREST, NEAREST],
        NEAR_NEAR => [NEAR, NEAR],
        NEAREST_NEW => [NEAREST, NEW],
        NEW_NEAREST => [NEW, NEAREST],
        NEAR_NEW => [NEAR, NEW],
        NEW_NEAR => [NEW, NEAR],
        GLOBAL_GLOBAL => [GLOBAL, GLOBAL],
        NEW_NEW => [NEW, NEW],
        m => [m, m],
    }
}

fn neg_deinterleave(diff: i32, r: i32, max: i32) -> i32 {
    let near = |d: i32| {
        if d & 1 == 1 {
            r + (d + 1) / 2
        } else {
            r - d / 2
        }
    };
    if r == 0 {
        diff
    } else if r >= max - 1 {
        max - diff - 1
    } else if 2 * r < max {
        if diff <= 2 * r {
            near(diff)
        } else {
            diff
        }
    } else if diff <= 2 * (max - r - 1) {
        near(diff)
    } else {
        max - (diff + 1)
    }
}

fn is_backward(r: i8) -> bool {
    r >= BWDREF as i8
}

/// The context for one count against another.
fn more(a: usize, b: usize) -> usize {
    match a.cmp(&b) {
        std::cmp::Ordering::Less => 0,
        std::cmp::Ordering::Equal => 1,
        std::cmp::Ordering::Greater => 2,
    }
}

impl Tile<'_> {
    pub fn inside(&self, r: i32, c: i32) -> bool {
        c >= self.cols.0 as i32
            && c < self.cols.1 as i32
            && r >= self.rows.0 as i32
            && r < self.rows.1 as i32
    }

    /// A square of `4 << n` pixels.
    pub fn partition(&mut self, r: usize, c: usize, n: u32) -> Result<()> {
        if r >= self.h.mi_rows || c >= self.h.mi_cols {
            return Ok(());
        }
        let half = (1usize << n) >> 1;
        let quarter = half >> 1;
        let (has_rows, has_cols) = (r + half < self.h.mi_rows, c + half < self.h.mi_cols);
        let part = if n == 0 {
            0
        } else if !has_rows && !has_cols {
            3
        } else {
            let above = r > self.rows.0 && wide(self.at(r - 1, c).size) < n;
            let left = c > self.cols.0 && high(self.at(r, c - 1).size) < n;
            let cdf = &mut self.cdf.m.partition[n as usize - 1][left as usize * 2 + above as usize];
            let count = [4, 10, 10, 10, 8][n as usize - 1];
            if has_rows && has_cols {
                self.sym.some(cdf, count)
            } else {
                let p = |i: usize| {
                    let high = if i == 0 { 32768 } else { cdf[i - 1] as u32 };
                    high - if i == count - 1 { 0 } else { cdf[i] as u32 }
                };
                let (parts, single): ([usize; 5], _) = match has_cols {
                    true => ([2, 3, 4, 6, 7], 1),
                    false => ([1, 3, 4, 5, 6], 2),
                };
                let mut sum: u32 = parts.into_iter().map(p).sum();
                if n != 5 {
                    sum += p(if has_cols { 9 } else { 8 });
                }
                match self.sym.chance(sum) {
                    true => 3,
                    false => single,
                }
            }
        };
        let s = n.saturating_sub(1);
        let q = n.saturating_sub(2);
        let (r1, c1) = (r + half, c + half);
        match part {
            0 => self.block(r, c, n, n)?,
            1 => {
                self.block(r, c, n, s)?;
                if has_rows {
                    self.block(r1, c, n, s)?;
                }
            }
            2 => {
                self.block(r, c, s, n)?;
                if has_cols {
                    self.block(r, c1, s, n)?;
                }
            }
            3 => {
                self.partition(r, c, s)?;
                self.partition(r, c1, s)?;
                self.partition(r1, c, s)?;
                self.partition(r1, c1, s)?;
            }
            4 => {
                self.block(r, c, s, s)?;
                self.block(r, c1, s, s)?;
                self.block(r1, c, n, s)?;
            }
            5 => {
                self.block(r, c, n, s)?;
                self.block(r1, c, s, s)?;
                self.block(r1, c1, s, s)?;
            }
            6 => {
                self.block(r, c, s, s)?;
                self.block(r1, c, s, s)?;
                self.block(r, c1, s, n)?;
            }
            7 => {
                self.block(r, c, s, n)?;
                self.block(r, c1, s, s)?;
                self.block(r1, c1, s, s)?;
            }
            8 => {
                for i in (0..4).filter(|i| r + quarter * i < self.h.mi_rows) {
                    self.block(r + quarter * i, c, n, q)?;
                }
            }
            _ => {
                for i in (0..4).filter(|i| c + quarter * i < self.h.mi_cols) {
                    self.block(r, c + quarter * i, q, n)?;
                }
            }
        }
        Ok(())
    }

    /// A block of `4 << wl` by `4 << hl` pixels.
    fn block(&mut self, r: usize, c: usize, wl: u32, hl: u32) -> Result<()> {
        let (sx, sy) = self.s.sub;
        if self.s.planes() > 1 && sx && !sy && wl < hl {
            return Err(Error::Invalid("AV1 block"));
        }
        let (w, h) = (1usize << wl, 1usize << hl);
        let up = r > self.rows.0;
        let left = c > self.cols.0;
        let whole = (h == 1 && sy && r & 1 == 0) || (w == 1 && sx && c & 1 == 0);
        let chroma = self.s.planes() > 1 && !whole;
        let mut b = Cur {
            r,
            c,
            w,
            h,
            up,
            left,
            chroma,
            up_uv: chroma
                && if sy && h == 1 {
                    r >= self.rows.0 + 2
                } else {
                    up
                },
            left_uv: chroma
                && if sx && w == 1 {
                    c >= self.cols.0 + 2
                } else {
                    left
                },
            above: if up { Some(*self.at(r - 1, c)) } else { None },
            before: if left { Some(*self.at(r, c - 1)) } else { None },
            ..Default::default()
        };
        b.b.size = block_size(wl, hl);
        b.b.refs = [INTRA as i8, NONE];
        if self.h.intra {
            self.intra_frame_modes(&mut b)?;
        } else {
            self.inter_frame_modes(&mut b)?;
        }
        b.b.delta_lf = self.delta_lf;
        self.palette_maps(&b);
        self.tx_sizes(&mut b);
        if b.b.skip {
            self.reset_contexts(&b);
        }
        self.store(&mut b);
        self.predict(&b)?;
        self.residual(&b)
    }

    fn is_active(&self, b: &Cur, feature: usize) -> bool {
        self.h.seg.enabled && self.h.seg.features[b.b.segment as usize][feature].is_some()
    }

    fn intra_frame_modes(&mut self, b: &mut Cur) -> Result<()> {
        let seg = &self.h.seg;
        let (enabled, pre) = (seg.enabled, seg.pre_skip);
        if enabled && pre {
            self.read_segment(b);
        }
        self.read_skip(b);
        if enabled && !pre {
            self.read_segment(b);
        }
        b.lossless = self.h.lossless[b.b.segment as usize];
        self.read_deltas(b);
        if self.h.intrabc && self.sym.bool(&mut self.cdf.m.intrabc) {
            b.b.intrabc = true;
            b.b.is_inter = true;
            b.b.filters = [BILINEAR; 2];
            return self.motion_vectors(b);
        }
        const CONTEXT: [usize; 13] = [0, 1, 2, 3, 4, 4, 4, 4, 3, 0, 1, 2, 0];
        let ctx = |n: &Option<Block>| n.map_or(0, |n| CONTEXT[n.mode as usize % 13]);
        let cdf = &mut self.cdf.m.kf_y[ctx(&b.above)][ctx(&b.before)];
        b.b.mode = self.sym.symbol(cdf) as u8;
        self.intra_modes(b);
        Ok(())
    }

    /// Everything of a block out of the picture itself after its mode.
    fn intra_modes(&mut self, b: &mut Cur) {
        let mode = b.b.mode;
        let size = b.b.size as usize;
        let angle = |t: &mut Self, mode: u8| match (V..=D67).contains(&mode) {
            true if size >= BLOCK_8X8 as usize => {
                t.sym.symbol(&mut t.cdf.m.angle[mode as usize - 1]) as i32 - 3
            }
            _ => 0,
        };
        b.angle[0] = angle(self, mode);
        let (sx, sy) = self.s.sub;
        if b.chroma {
            let cfl = match b.lossless {
                true => (b.w == 1 || (b.w == 2 && sx)) && (b.h == 1 || (b.h == 2 && sy)),
                false => b.w.max(b.h) <= 8,
            };
            b.b.uv_mode = match cfl {
                true => self.sym.symbol(&mut self.cdf.m.uv_cfl[mode as usize]),
                false => self.sym.symbol(&mut self.cdf.m.uv[mode as usize]),
            } as u8;
            if b.b.uv_mode == CFL {
                let signs = self.sym.symbol(&mut self.cdf.m.cfl_sign) + 1;
                let (u, v) = (signs / 3, signs % 3);
                let mut alpha = |sign: usize, other: usize| {
                    if sign == 0 {
                        return 0;
                    }
                    let cdf = &mut self.cdf.m.cfl_alpha[(sign - 1) * 3 + other];
                    let a = 1 + self.sym.symbol(cdf) as i32;
                    if sign == 1 {
                        -a
                    } else {
                        a
                    }
                };
                b.cfl = [alpha(u, v), alpha(v, u)];
            }
            b.angle[1] = angle(self, b.b.uv_mode);
        }
        if size >= BLOCK_8X8 as usize && b.w <= 16 && b.h <= 16 && self.h.screen {
            self.palettes(b);
        }
        let may = self.s.filter_intra && mode == DC && b.b.palette[0] == 0;
        if may && b.w.max(b.h) <= 8 && self.sym.bool(&mut self.cdf.m.filter_intra[size]) {
            b.filter_intra = Some(self.sym.symbol(&mut self.cdf.m.filter_intra_mode) as u8);
        }
    }

    fn read_segment(&mut self, b: &mut Cur) {
        let up = b.above.map(|a| a.segment as i32);
        let left = b.before.map(|a| a.segment as i32);
        let corner = match b.up && b.left {
            true => Some(self.at(b.r - 1, b.c - 1).segment as i32),
            false => None,
        };
        let guess = match (up, left) {
            (None, l) => l.unwrap_or(0),
            (Some(u), None) => u,
            (Some(u), Some(l)) => {
                if corner == Some(u) {
                    u
                } else {
                    l
                }
            }
        };
        let last = self.h.seg.last as i32;
        b.b.segment = guess as u8;
        if !b.b.skip {
            let ctx = match corner {
                None => 0,
                Some(_) if corner == up && corner == left => 2,
                Some(_) if corner == up || corner == left || up == left => 1,
                _ => 0,
            };
            let v = self.sym.symbol(&mut self.cdf.m.segment[ctx]) as i32;
            b.b.segment = neg_deinterleave(v, guess, last + 1).clamp(0, last) as u8;
        }
    }

    fn read_skip(&mut self, b: &mut Cur) {
        b.b.skip = if self.h.seg.pre_skip && self.is_active(b, SEG_SKIP) {
            true
        } else {
            let n = |n: &Option<Block>| n.is_some_and(|n| n.skip) as usize;
            let ctx = n(&b.above) + n(&b.before);
            self.sym.bool(&mut self.cdf.m.skip[ctx])
        };
    }

    /// The strength of the CDEF filter, and changes of the quantizer and of
    /// the loop filter.
    fn read_deltas(&mut self, b: &Cur) {
        let h = self.h;
        if !b.b.skip && !h.coded_lossless && self.s.cdef && !h.intrabc {
            let (r, c) = (b.r >> 4, b.c >> 4);
            if self.cdef[r * self.cdef_stride + c] < 0 {
                let v = self.sym.literal(h.cdef_bits) as i8;
                for r in (r..).take(b.h.div_ceil(16)) {
                    for c in (c..).take(b.w.div_ceil(16)) {
                        if let Some(d) = self.cdef.get_mut(r * self.cdef_stride + c) {
                            *d = v;
                        }
                    }
                }
            }
        }
        let sb = if self.s.sb128 { 32 } else { 16 };
        let first = std::mem::take(&mut self.read_deltas);
        if !first || (b.w == sb && b.h == sb && b.b.skip) {
            return;
        }
        let Some(res) = h.delta_q else { return };
        let delta = |t: &mut Self, i: Option<usize>| {
            let cdf = match i {
                None => &mut t.cdf.m.delta_q,
                Some(i) => &mut t.cdf.m.delta_lf[i],
            };
            let mut v = t.sym.symbol(cdf) as i32;
            if v == 3 {
                let n = t.sym.literal(3) + 1;
                v = t.sym.literal(n) as i32 + (1 << n) + 1;
            }
            match v != 0 && t.sym.literal(1) == 1 {
                true => -v,
                false => v,
            }
        };
        let d = delta(self, None);
        if d != 0 {
            self.q = (self.q as i32 + (d << res)).clamp(1, 255) as u8;
        }
        if let Some((res, multi)) = h.delta_lf {
            let count = match multi {
                true if self.s.mono => 2,
                true => 4,
                false => 1,
            };
            for i in 0..count {
                let d = delta(self, Some(if multi { i + 1 } else { 0 }));
                self.delta_lf[i] = (self.delta_lf[i] as i32 + (d << res)).clamp(-63, 63) as i8;
            }
        }
    }

    fn inter_frame_modes(&mut self, b: &mut Cur) -> Result<()> {
        let seg = &self.h.seg;
        let (enabled, pre) = (seg.enabled, seg.pre_skip);
        if enabled {
            self.inter_segment(b, true);
        }
        let small = b.w < 2 || b.h < 2;
        let set = [SEG_SKIP, SEG_REF, SEG_GLOBALMV]
            .iter()
            .any(|&f| self.is_active(b, f));
        if let Some(refs) = self.h.skip_mode.filter(|_| !small && !set) {
            let n = |n: &Option<Block>| n.is_some_and(|n| n.skip_mode) as usize;
            let ctx = n(&b.above) + n(&b.before);
            b.b.skip_mode = self.sym.bool(&mut self.cdf.m.skip_mode[ctx]);
            if b.b.skip_mode {
                b.b.refs = refs.map(|r| r as i8);
            }
        }
        if b.b.skip_mode {
            b.b.skip = true;
        } else {
            self.read_skip(b);
        }
        if enabled && !pre {
            self.inter_segment(b, false);
        }
        b.lossless = self.h.lossless[b.b.segment as usize];
        self.read_deltas(b);
        let fixed = self.h.seg.features[b.b.segment as usize][SEG_REF];
        b.b.is_inter = if b.b.skip_mode {
            true
        } else if let Some(r) = fixed.filter(|_| enabled) {
            r != INTRA as i16
        } else if self.is_active(b, SEG_GLOBALMV) {
            true
        } else {
            let n = |n: &Option<Block>| n.map(|n| n.refs[0] <= INTRA as i8);
            let ctx = match (n(&b.above), n(&b.before)) {
                (Some(true), Some(true)) => 3,
                (Some(a), Some(l)) => (a || l) as usize,
                (Some(a), None) | (None, Some(a)) => 2 * a as usize,
                _ => 0,
            };
            self.sym.bool(&mut self.cdf.m.is_inter[ctx])
        };
        if b.b.is_inter {
            return self.inter_modes(b);
        }
        let cdf = &mut self.cdf.m.y[size_group(b.b.size)];
        b.b.mode = self.sym.symbol(cdf) as u8;
        self.intra_modes(b);
        Ok(())
    }

    fn inter_segment(&mut self, b: &mut Cur, first: bool) {
        let seg = &self.h.seg;
        let guess = self.old_segment(b);
        if !seg.update_map {
            b.b.segment = guess;
            return;
        }
        if first && !seg.pre_skip {
            return;
        }
        let mut same = false;
        if !first && b.b.skip {
            self.read_segment(b);
        } else if seg.temporal {
            let ctx = self.left_seg[b.r & 31] + self.above_seg[b.c];
            same = self.sym.bool(&mut self.cdf.m.segment_same[ctx as usize]);
            if same {
                b.b.segment = guess;
            } else {
                self.read_segment(b);
            }
        } else {
            return self.read_segment(b);
        }
        self.above_seg[b.c..][..b.w].fill(same as u8);
        self.left_seg[b.r & 31..][..b.h].fill(same as u8);
    }

    /// The least segment a block covers in the map of the past.
    fn old_segment(&self, b: &Cur) -> u8 {
        let Some(old) = self.old_segments else {
            return 0;
        };
        let cols = self.h.mi_cols;
        let w = b.w.min(cols - b.c);
        let rows = old.chunks_exact(cols).skip(b.r).take(b.h);
        let least = rows.flat_map(|row| &row[b.c..][..w]).min();
        least.copied().unwrap_or(0)
    }

    fn references(&mut self, b: &mut Cur) {
        if b.b.skip_mode {
            return;
        }
        if let Some(r) = self.h.seg.features[b.b.segment as usize][SEG_REF] {
            if self.h.seg.enabled {
                b.b.refs = [r as i8, NONE];
                return;
            }
        }
        if self.is_active(b, SEG_SKIP) || self.is_active(b, SEG_GLOBALMV) {
            b.b.refs = [LAST as i8, NONE];
            return;
        }
        let mut counts = [0; 8];
        for n in [&b.above, &b.before].into_iter().flatten() {
            for r in n.refs {
                if r >= 0 {
                    counts[r as usize] += 1;
                }
            }
        }
        let n = |r: &[usize]| r.iter().map(|&r| counts[r]).sum::<usize>();
        let last12_34 = more(n(&[LAST, LAST2]), n(&[LAST3, GOLDEN]));
        let last1_2 = more(counts[LAST], counts[LAST2]);
        let last3_4 = more(counts[LAST3], counts[GOLDEN]);
        let bwd = more(n(&[BWDREF, ALTREF2]), counts[ALTREF]);
        let bwd1_2 = more(counts[BWDREF], counts[ALTREF2]);
        let way = more(
            n(&[LAST, LAST2, LAST3, GOLDEN]),
            n(&[BWDREF, ALTREF2, ALTREF]),
        );
        let two = self.h.compound && b.w.min(b.h) >= 2 && {
            let ctx = Self::two_context(b);
            self.sym.bool(&mut self.cdf.m.comp[ctx])
        };
        let (m, sym) = (&mut self.cdf.m, &mut self.sym);
        let refs = if two {
            let ctx = Self::same_way_context(b);
            if !sym.bool(&mut m.comp_ref_type[ctx]) {
                let rest = more(counts[LAST2], n(&[LAST3, GOLDEN]));
                if sym.bool(&mut m.uni_comp_ref[way][0]) {
                    [BWDREF, ALTREF]
                } else if !sym.bool(&mut m.uni_comp_ref[rest][1]) {
                    [LAST, LAST2]
                } else if sym.bool(&mut m.uni_comp_ref[last3_4][2]) {
                    [LAST, GOLDEN]
                } else {
                    [LAST, LAST3]
                }
            } else {
                let first = if !sym.bool(&mut m.comp_ref[last12_34][0]) {
                    LAST + sym.bool(&mut m.comp_ref[last1_2][1]) as usize
                } else {
                    LAST3 + sym.bool(&mut m.comp_ref[last3_4][2]) as usize
                };
                let second = if !sym.bool(&mut m.comp_bwd_ref[bwd][0]) {
                    BWDREF + sym.bool(&mut m.comp_bwd_ref[bwd1_2][1]) as usize
                } else {
                    ALTREF
                };
                [first, second]
            }
        } else {
            let mut bit = |ctx: usize, i: usize| sym.bool(&mut m.single_ref[ctx][i]) as usize;
            let first = if bit(way, 0) == 1 {
                match bit(bwd, 1) {
                    0 => BWDREF + bit(bwd1_2, 5),
                    _ => ALTREF,
                }
            } else {
                match bit(last12_34, 2) {
                    0 => LAST + bit(last1_2, 3),
                    _ => LAST3 + bit(last3_4, 4),
                }
            };
            b.b.refs = [first as i8, NONE];
            return;
        };
        b.b.refs = refs.map(|r| r as i8);
    }

    fn two_context(b: &Cur) -> usize {
        let single = |n: &Block| n.refs[1] <= 0;
        let back = |n: &Block| is_backward(n.refs[0]);
        let intra = |n: &Block| n.refs[0] <= 0;
        match (&b.above, &b.before) {
            (Some(a), Some(l)) => match (single(a), single(l)) {
                (true, true) => (back(a) ^ back(l)) as usize,
                (true, false) => 2 + (back(a) || intra(a)) as usize,
                (false, true) => 2 + (back(l) || intra(l)) as usize,
                _ => 4,
            },
            (Some(n), None) | (None, Some(n)) => match single(n) {
                true => back(n) as usize,
                false => 3,
            },
            _ => 1,
        }
    }

    fn same_way_context(b: &Cur) -> usize {
        let same = |a: i8, b: i8| is_backward(a) == is_backward(b);
        // whether it has two references, and those are to the same side
        let about = |n: &Block| {
            let two = n.refs[0] > 0 && n.refs[1] > 0;
            (two, two && same(n.refs[0], n.refs[1]))
        };
        match (&b.above, &b.before) {
            (Some(a), Some(l)) if a.refs[0] > 0 && l.refs[0] > 0 => {
                let alike = same(a.refs[0], l.refs[0]) as usize;
                match (about(a), about(l)) {
                    ((false, _), (false, _)) => 1 + 2 * alike,
                    ((false, _), (_, uni)) | ((_, uni), (false, _)) => match uni {
                        true => 3 + alike,
                        false => 1,
                    },
                    ((_, false), (_, false)) => 0,
                    ((_, true), (_, true)) => {
                        let bwd = BWDREF as i8;
                        3 + ((a.refs[0] == bwd) == (l.refs[0] == bwd)) as usize
                    }
                    _ => 2,
                }
            }
            (Some(a), Some(l)) => match (about(a), about(l)) {
                ((true, uni), _) | (_, (true, uni)) => 1 + 2 * uni as usize,
                _ => 2,
            },
            (Some(n), None) | (None, Some(n)) => match about(n) {
                (true, uni) => 4 * uni as usize,
                _ => 2,
            },
            _ => 2,
        }
    }

    fn inter_modes(&mut self, b: &mut Cur) -> Result<()> {
        self.references(b);
        self.motion_vectors(b)?;
        self.interintra(b);
        self.motion_mode(b);
        self.compound(b);
        self.filters(b);
        Ok(())
    }

    /// The mode and the motion vectors.
    fn motion_vectors(&mut self, b: &mut Cur) -> Result<()> {
        let two = b.b.refs[1] > 0;
        let stack = self.find_vectors(b);
        let mut index = 0;
        let global = self.is_active(b, SEG_SKIP) || self.is_active(b, SEG_GLOBALMV);
        let (m, sym) = (&mut self.cdf.m, &mut self.sym);
        b.b.mode = if b.b.intrabc {
            DC
        } else if b.b.skip_mode {
            NEAREST_NEAREST
        } else if global {
            GLOBAL
        } else if two {
            const CONTEXT: [[u8; 5]; 3] = [[0, 1, 1, 1, 1], [1, 2, 3, 4, 4], [4, 4, 5, 6, 7]];
            let ctx = CONTEXT[stack.ref_ctx >> 1][stack.new_ctx.min(4)];
            NEAREST_NEAREST + sym.symbol(&mut m.compound_mode[ctx as usize]) as u8
        } else if !sym.bool(&mut m.new_mv[stack.new_ctx]) {
            NEW
        } else if !sym.bool(&mut m.zero_mv[stack.zero_ctx]) {
            GLOBAL
        } else if !sym.bool(&mut m.ref_mv[stack.ref_ctx]) {
            NEAREST
        } else {
            NEAR
        };
        let first = match b.b.mode {
            NEW | NEW_NEW => 0,
            NEAR | NEAR_NEAR | NEAR_NEW | NEW_NEAR => 1,
            _ => 9,
        };
        if first < 2 {
            index = first;
            while index < first + 2 && stack.count > index + 1 {
                if !sym.bool(&mut m.drl[stack.drl_ctx[index]]) {
                    break;
                }
                index += 1;
            }
        }
        let modes = both_modes(b.b.mode);
        for i in 0..1 + two as usize {
            let mut mv = if b.b.intrabc {
                self.copy_guess(b, &stack)
            } else {
                match modes[i] {
                    GLOBAL => stack.global[i],
                    NEAREST => stack.mvs[0][i],
                    NEW if stack.count <= 1 => stack.mvs[0][i],
                    _ => stack.mvs[index][i],
                }
            };
            if b.b.intrabc || modes[i] == NEW {
                mv = self.read_vector(mv, b.b.intrabc)?;
            }
            b.b.mv[i] = mv;
        }
        Ok(())
    }

    fn copy_guess(&self, b: &Cur, stack: &super::mv::Stack) -> Mv {
        for mv in [stack.mvs[0][0], stack.mvs[1][0]] {
            if mv != Mv::default() {
                return mv;
            }
        }
        let sb = if self.s.sb128 { 32 } else { 16 };
        match b.r < self.rows.0 + sb {
            true => Mv {
                y: 0,
                x: -(sb as i16 * 4 + 256) * 8,
            },
            false => Mv {
                y: -(sb as i16 * 4 * 8),
                x: 0,
            },
        }
    }

    fn read_vector(&mut self, guess: Mv, copy: bool) -> Result<Mv> {
        let k = copy as usize;
        let joint = self.sym.symbol(&mut self.cdf.m.mv_joint[k]);
        let y = guess.y as i32 + self.component(k, 0, joint & 2 != 0);
        let x = guess.x as i32 + self.component(k, 1, joint & 1 != 0);
        let large = y.abs().max(x.abs()) >= 1 << 14;
        if large || (copy && (y | x) & 7 != 0) {
            return Err(Error::Invalid("AV1 motion vector"));
        }
        Ok(Mv {
            y: y as i16,
            x: x as i16,
        })
    }

    fn component(&mut self, k: usize, i: usize, any: bool) -> i32 {
        if !any {
            return 0;
        }
        let (m, sym) = (&mut self.cdf.m, &mut self.sym);
        let (whole, precise) = (self.h.integer_mv, self.h.precise_mv);
        let negative = sym.bool(&mut m.mv_sign[k][i]);
        let class = sym.symbol(&mut m.mv_class[k][i]);
        let (mut d, mut fr, mut hp) = (0, 3, 1);
        if class == 0 {
            d = sym.bool(&mut m.mv_class0[k][i]) as i32;
            if !whole {
                fr = sym.symbol(&mut m.mv_class0_fr[k][i][d as usize]) as i32;
                if precise {
                    hp = sym.bool(&mut m.mv_class0_hp[k][i]) as i32;
                }
            }
        } else {
            for (j, cdf) in m.mv_bit[k][i][..class].iter_mut().enumerate() {
                d |= (sym.bool(cdf) as i32) << j;
            }
            if !whole {
                fr = sym.symbol(&mut m.mv_fr[k][i]) as i32;
                if precise {
                    hp = sym.bool(&mut m.mv_hp[k][i]) as i32;
                }
            }
        }
        let mut v = (d << 3 | fr << 1 | hp) + 1;
        if class > 0 {
            v += 2 << (class + 2);
        }
        if negative {
            -v
        } else {
            v
        }
    }

    fn interintra(&mut self, b: &mut Cur) {
        let size = b.b.size as usize;
        let two = b.b.refs[1] > 0;
        let fits = (BLOCK_8X8..=BLOCK_32X32).contains(&b.b.size);
        if b.b.skip_mode || !self.s.interintra || two || !fits {
            return;
        }
        let ctx = size_group(b.b.size) - 1;
        let (m, sym) = (&mut self.cdf.m, &mut self.sym);
        if sym.bool(&mut m.interintra[ctx]) {
            let mode = sym.symbol(&mut m.interintra_mode[ctx]);
            b.interintra = Some([DC, V, H, SMOOTH][mode]);
            b.b.refs[1] = INTRA as i8;
            b.compound = Compound::Intra;
            if sym.bool(&mut m.interintra_wedge[size]) {
                b.compound = Compound::Wedge;
                b.wedge = sym.symbol(&mut m.wedge[size]);
            }
        }
    }

    fn motion_mode(&mut self, b: &mut Cur) {
        let h = self.h;
        if b.b.skip_mode || !h.switchable_motion || b.w.min(b.h) < 2 {
            return;
        }
        let global = matches!(b.b.mode, GLOBAL | GLOBAL_GLOBAL);
        let kind = h.global[b.b.refs[0] as usize].kind;
        if !h.integer_mv && global && kind > Warp::Translation {
            return;
        }
        if b.b.refs[1] >= 0 || !self.has_overlap(b) {
            return;
        }
        self.warp_samples(b);
        let scaled = self.scale(b.b.refs[0]).is_some();
        let size = b.b.size as usize;
        let mode = if h.integer_mv || b.samples.is_empty() || !h.warped || scaled {
            self.sym.bool(&mut self.cdf.m.obmc[size]) as usize
        } else {
            self.sym.symbol(&mut self.cdf.m.motion[size])
        };
        b.overlap = mode == 1;
        b.local_warp = mode == 2;
    }

    fn compound(&mut self, b: &mut Cur) {
        b.b.group = 0;
        b.b.average = true;
        if b.b.skip_mode || b.b.refs[1] <= 0 {
            return;
        }
        let two = |n: &Block| n.refs[1] > 0;
        let far = |n: &Block| n.refs[0] == ALTREF as i8;
        let near = [b.above, b.before];
        let near = near.iter().flatten();
        if self.s.masked {
            let ctx: usize = near
                .clone()
                .map(|n| match two(n) {
                    true => n.group as usize,
                    false => 3 * far(n) as usize,
                })
                .sum();
            let cdf = &mut self.cdf.m.comp_group[ctx.min(5)];
            b.b.group = self.sym.bool(cdf) as u8;
        }
        let size = b.b.size as usize;
        if b.b.group == 0 {
            if self.s.jnt_comp {
                let far_from = |r: i8| {
                    let hint = self.h.order_hints[r as usize];
                    self.s.distance(hint, self.h.order).abs()
                };
                let ctx = 3 * (far_from(b.b.refs[0]) == far_from(b.b.refs[1])) as usize;
                let more = near.map(|n| match two(n) {
                    true => n.average as usize,
                    false => far(n) as usize,
                });
                let ctx = ctx + more.sum::<usize>();
                b.b.average = self.sym.bool(&mut self.cdf.m.compound_idx[ctx]);
                if !b.b.average {
                    b.compound = Compound::Distance;
                }
            }
            return;
        }
        let wedge = has_wedge(b.b.size) && !self.sym.bool(&mut self.cdf.m.compound_type[size]);
        if wedge {
            b.compound = Compound::Wedge;
            b.wedge = self.sym.symbol(&mut self.cdf.m.wedge[size]);
        } else {
            b.compound = Compound::Difference;
        }
        b.flip = self.sym.literal(1) == 1;
    }

    fn filters(&mut self, b: &mut Cur) {
        if self.h.filter != 4 {
            b.b.filters = [self.h.filter; 2];
            return;
        }
        let large = b.w.min(b.h) >= 2;
        let moves = |r: i8| self.h.global[r.max(0) as usize].kind == Warp::Translation;
        let needed = if b.b.skip_mode || b.local_warp {
            false
        } else if large && b.b.mode == GLOBAL {
            moves(b.b.refs[0])
        } else if large && b.b.mode == GLOBAL_GLOBAL {
            moves(b.b.refs[0]) || moves(b.b.refs[1])
        } else {
            true
        };
        if !needed {
            return;
        }
        let dirs = 1 + self.s.dual_filter as usize;
        for dir in 0..dirs {
            let own = b.b.refs[0];
            let kind = |n: &Option<Block>| match n {
                Some(n) if n.refs.contains(&own) => n.filters[dir],
                _ => 3,
            };
            let (l, a) = (kind(&b.before), kind(&b.above));
            let ctx = match (l, a) {
                _ if l == a => l,
                (3, _) => a,
                (_, 3) => l,
                _ => 3,
            };
            let ctx = (dir * 2 + (b.b.refs[1] > 0) as usize) * 4 + ctx as usize;
            b.b.filters[dir] = self.sym.symbol(&mut self.cdf.m.interp[ctx]) as u8;
        }
        if dirs == 1 {
            b.b.filters[1] = b.b.filters[0];
        }
    }
}

/// Palettes: blocks with few colours.
impl Tile<'_> {
    fn palettes(&mut self, b: &mut Cur) {
        let size = (b.w.ilog2() + b.h.ilog2()) as usize - 2;
        let depth = self.s.depth;
        let top = (1i32 << depth) - 1;
        if b.b.mode == DC {
            let n = |n: &Option<Block>| n.is_some_and(|n| n.palette[0] > 0) as usize;
            let ctx = n(&b.above) + n(&b.before);
            if self.sym.bool(&mut self.cdf.m.palette_y[size][ctx]) {
                let n = 2 + self.sym.symbol(&mut self.cdf.m.palette_size[0][size]);
                b.b.palette[0] = n as u8;
                self.colors(b, 0, n);
            }
        }
        if b.chroma && b.b.uv_mode == DC {
            let ctx = (b.b.palette[0] > 0) as usize;
            if self.sym.bool(&mut self.cdf.m.palette_uv[ctx]) {
                let n = 2 + self.sym.symbol(&mut self.cdf.m.palette_size[1][size]);
                b.b.palette[1] = n as u8;
                self.colors(b, 1, n);
                let (sym, v) = (&mut self.sym, &mut b.colors[2]);
                if sym.literal(1) == 0 {
                    v[..n].fill_with(|| sym.literal(depth) as u16);
                    return;
                }
                let bits = depth - 4 + sym.literal(2);
                v[0] = sym.literal(depth) as u16;
                for i in 1..n {
                    let mut d = sym.literal(bits) as i32;
                    if d != 0 && sym.literal(1) == 1 {
                        d = -d;
                    }
                    v[i] = ((v[i - 1] as i32 + d) & top) as u16;
                }
            }
        }
    }

    /// The colours of brightness or blue, in order.
    fn colors(&mut self, b: &mut Cur, plane: usize, n: usize) {
        let mut cache = [0u16; 16];
        let mut cached = 0;
        let above = b.above.filter(|_| b.r & 15 != 0);
        for near in [above, b.before].iter().flatten() {
            let k = near.palette[plane] as usize;
            if k > 0 {
                let colors = &self.info.palettes[near.colors as usize][plane][..k];
                cache[cached..][..k].copy_from_slice(colors);
                cached += k;
            }
        }
        cache[..cached].sort_unstable();
        let depth = self.s.depth;
        let sym = &mut self.sym;
        let colors = &mut b.colors[plane][..n];
        let (mut i, mut last) = (0, None);
        for &c in &cache[..cached] {
            if i < n && last != Some(c) && sym.literal(1) == 1 {
                colors[i] = c;
                i += 1;
            }
            last = Some(c);
        }
        if i < n {
            let mut c = sym.literal(depth) as i32;
            colors[i] = c as u16;
            i += 1;
            if i < n {
                let step = 1 - plane as i32;
                let mut bits = depth - 3 + sym.literal(2);
                for color in &mut colors[i..] {
                    c = (c + sym.literal(bits) as i32 + step).min((1 << depth) - 1);
                    *color = c as u16;
                    let range = (1 << depth) - c - step;
                    let need = if range < 2 {
                        0
                    } else {
                        (range - 1).ilog2() + 1
                    };
                    bits = bits.min(need);
                }
            }
        }
        colors.sort_unstable();
    }

    /// Which colour each pixel has.
    fn palette_maps(&mut self, b: &Cur) {
        let (w, h) = (b.w * 4, b.h * 4);
        let seen_w = w.min((self.h.mi_cols - b.c) * 4);
        let seen_h = h.min((self.h.mi_rows - b.r) * 4);
        if b.b.palette[0] > 0 {
            self.palette_map(0, b.b.palette[0] as usize, (w, h), (seen_w, seen_h));
        }
        if b.b.palette[1] > 0 {
            let (sx, sy) = (self.s.sub.0 as usize, self.s.sub.1 as usize);
            let (mut w, mut h) = (w >> sx, h >> sy);
            let (mut seen_w, mut seen_h) = (seen_w >> sx, seen_h >> sy);
            if w < 4 {
                (w, seen_w) = (w + 2, seen_w + 2);
            }
            if h < 4 {
                (h, seen_h) = (h + 2, seen_h + 2);
            }
            self.palette_map(1, b.b.palette[1] as usize, (w, h), (seen_w, seen_h));
        }
    }

    fn palette_map(
        &mut self,
        plane: usize,
        n: usize,
        (w, h): (usize, usize),
        (seen_w, seen_h): (usize, usize),
    ) {
        let map = &mut self.color_maps[plane];
        let bits = n.ilog2() + 1;
        let spare = (1u32 << bits) - n as u32;
        let mut v = self.sym.literal(bits - 1);
        if v >= spare {
            v = (v << 1) - spare + self.sym.literal(1);
        }
        map[0] = v as u8;
        for i in 1..seen_h + seen_w - 1 {
            for x in ((i + 1).saturating_sub(seen_h)..=i.min(seen_w - 1)).rev() {
                let y = i - x;
                let at = y * 64 + x;
                // the colours near it, the most common first
                let mut order = [0u8; 3];
                let (count, ctx);
                if y == 0 || x == 0 {
                    order[0] = map[if y == 0 { at - 1 } else { at - 64 }];
                    (count, ctx) = (1, 0);
                } else {
                    let (l, c, a) = (map[at - 1], map[at - 65], map[at - 64]);
                    (order, count, ctx) = match (l == a, l == c, a == c) {
                        (true, true, _) => ([l, 0, 0], 1, 4),
                        (true, ..) => ([l, c, 0], 2, 3),
                        (_, true, _) => ([l, a, 0], 2, 2),
                        (_, _, true) => ([a, l, 0], 2, 2),
                        _ => ([l.min(a), l.max(a), c], 3, 1),
                    };
                }
                let cdf = &mut self.cdf.m.palette_color[plane][n - 2][ctx];
                let v = self.sym.some(cdf, n);
                map[at] = if v < count {
                    order[v]
                } else {
                    // the others in order
                    let near = &order[..count];
                    let mut others = (0..n as u8).filter(|c| !near.contains(c));
                    others.nth(v - count).unwrap_or(0)
                };
            }
        }
        for row in map.chunks_exact_mut(64).take(seen_h) {
            let last = row[seen_w - 1];
            row[seen_w..w].fill(last);
        }
        for y in seen_h..h {
            map.copy_within((seen_h - 1) * 64..(seen_h - 1) * 64 + w, y * 64);
        }
    }
}

/// Sizes of transforms.
impl Tile<'_> {
    fn tx_sizes(&mut self, b: &mut Cur) {
        let max = max_tx(b.b.size);
        b.tx = max;
        if b.lossless {
            b.tx = TX_4X4;
        } else if self.h.tx_select && b.b.size > BLOCK_4X4 {
            if b.b.is_inter && !b.b.skip {
                let (w, h) = (1 << tx_wide(max), 1 << tx_high(max));
                for r in (b.r..b.r + b.h).step_by(h) {
                    for c in (b.c..b.c + b.w).step_by(w) {
                        self.tx_tree(b, r, c, max, 0);
                    }
                }
                return;
            }
            if !b.b.is_inter {
                self.tx_depth(b, max);
            }
        }
        self.fill_tx(b.r, b.c, b.w, b.h, b.tx);
    }

    fn fill_tx(&mut self, r: usize, c: usize, w: usize, h: usize, tx: u8) {
        let cols = self.h.mi_cols;
        let w = w.min(cols - c);
        for row in self.info.tx.chunks_exact_mut(cols).skip(r).take(h) {
            row[c..][..w].fill(tx);
        }
    }

    /// Widths of transforms above and heights to the left, as logarithms.
    fn near_tx(&self, b: &Cur, r: usize, c: usize) -> (u32, u32) {
        let cols = self.h.mi_cols;
        let above = match &b.above {
            _ if r > b.r => tx_wide(self.info.tx[(r - 1) * cols + c]),
            None => 4,
            Some(_) => {
                let a = self.at(r - 1, c);
                match a.skip && a.is_inter {
                    true => wide(a.size),
                    false => tx_wide(self.info.tx[(r - 1) * cols + c]),
                }
            }
        };
        let left = match &b.before {
            _ if c > b.c => tx_high(self.info.tx[r * cols + c - 1]),
            None => 4,
            Some(_) => {
                let l = self.at(r, c - 1);
                match l.skip && l.is_inter {
                    true => high(l.size),
                    false => tx_high(self.info.tx[r * cols + c - 1]),
                }
            }
        };
        (above, left)
    }

    fn tx_depth(&mut self, b: &mut Cur, max: u8) {
        let (above, left) = self.near_tx(b, b.r, b.c);
        let above = b.above.is_some_and(|a| match a.is_inter {
            true => wide(a.size) >= tx_wide(max),
            false => above >= tx_wide(max),
        });
        let left = b.before.is_some_and(|l| match l.is_inter {
            true => high(l.size) >= tx_high(max),
            false => left >= tx_high(max),
        });
        // how often it could be split
        let mut depth = 0;
        let mut tx = max;
        while tx != TX_4X4 {
            tx = split_tx(tx);
            depth += 1;
        }
        let cdf = &mut self.cdf.m.tx_depth[depth - 1][above as usize + left as usize];
        for _ in 0..self.sym.some(cdf, if depth > 1 { 3 } else { 2 }) {
            b.tx = split_tx(b.tx);
        }
    }

    fn tx_tree(&mut self, b: &mut Cur, r: usize, c: usize, tx: u8, depth: u32) {
        if r >= self.h.mi_rows || c >= self.h.mi_cols {
            return;
        }
        let (wl, hl) = (tx_wide(tx), tx_high(tx));
        let split = tx != TX_4X4 && depth < 2 && {
            let (above, left) = self.near_tx(b, r, c);
            let near = (above < wl) as usize + (left < hl) as usize;
            let largest = (b.w.max(b.h) as u32).ilog2().min(4);
            let smaller = (wl.max(hl) != largest) as usize;
            let ctx = smaller * 3 + (4 - largest as usize) * 6 + near;
            self.sym.bool(&mut self.cdf.m.tx_split[ctx])
        };
        let (w, h) = (1 << wl, 1 << hl);
        if split {
            let sub = split_tx(tx);
            for i in (0..h).step_by(1 << tx_high(sub)) {
                for j in (0..w).step_by(1 << tx_wide(sub)) {
                    self.tx_tree(b, r + i, c + j, sub, depth + 1);
                }
            }
        } else {
            self.fill_tx(r, c, w, h, tx);
            b.tx = tx;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_near_the_guess_first() {
        let all = |r, max| (0..max).map(move |d| neg_deinterleave(d, r, max));
        assert_eq!(all(2, 8).collect::<Vec<_>>(), [2, 3, 1, 4, 0, 5, 6, 7]);
        assert_eq!(all(6, 8).collect::<Vec<_>>(), [6, 7, 5, 4, 3, 2, 1, 0]);
        assert_eq!(all(7, 8).collect::<Vec<_>>(), [7, 6, 5, 4, 3, 2, 1, 0]);
    }
}
