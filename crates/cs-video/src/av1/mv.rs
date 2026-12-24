//! Which motion vectors are likely (sections 7.9 and 7.10 of the
//! specification): those of the blocks near, and of an earlier picture.

use super::block::*;
use super::header::*;
use super::size::*;
use super::{Block, Cur, Motion, Mv, Slot, Tile};

#[derive(Default)]
pub struct Stack {
    pub mvs: [[Mv; 2]; 10],
    weights: [u32; 10],
    pub count: usize,
    pub global: [Mv; 2],
    pub new_ctx: usize,
    pub ref_ctx: usize,
    pub zero_ctx: usize,
    pub drl_ctx: [usize; 10],
    /// Whether the last scans found something, and something new.
    found: bool,
    new: bool,
}

impl Stack {
    fn add(&mut self, mv: [Mv; 2], weight: u32) {
        match self.mvs[..self.count].iter().position(|&m| m == mv) {
            Some(i) => self.weights[i] += weight,
            None if self.count < 8 => {
                self.mvs[self.count] = mv;
                self.weights[self.count] = weight;
                self.count += 1;
            }
            None => {}
        }
    }

    /// Order some by weight, those of the same as they are.
    fn sort(&mut self, start: usize, end: usize) {
        for i in start + 1..end {
            for j in (start + 1..=i).rev() {
                if self.weights[j - 1] >= self.weights[j] {
                    break;
                }
                self.weights.swap(j - 1, j);
                self.mvs.swap(j - 1, j);
            }
        }
    }
}

pub fn round_signed(v: i64, bits: u32) -> i64 {
    let r = (v.abs() + (1 << bits >> 1)) >> bits;
    if v < 0 {
        -r
    } else {
        r
    }
}

impl Mv {
    fn less_precise(self, h: &Frame) -> Mv {
        if h.precise_mv {
            return self;
        }
        let f = |v: i16| {
            if h.integer_mv {
                let a = (v.abs() + 3) >> 3 << 3;
                if v > 0 {
                    a
                } else {
                    -a
                }
            } else {
                v - (v & 1) * v.signum()
            }
        };
        Mv {
            y: f(self.y),
            x: f(self.x),
        }
    }

    fn project(self, to: i32, from: i32) -> Mv {
        const DIV: [i32; 32] = [
            0, 16384, 8192, 5461, 4096, 3276, 2730, 2340, 2048, 1820, 1638, 1489, 1365, 1260, 1170,
            1092, 1024, 963, 910, 862, 819, 780, 744, 712, 682, 655, 630, 606, 585, 564, 546, 528,
        ];
        let k = to.clamp(-31, 31) * DIV[from.clamp(0, 31) as usize];
        let f = |v: i16| {
            let v = round_signed(v as i64 * k as i64, 14);
            v.clamp(-(1 << 14) + 1, (1 << 14) - 1) as i16
        };
        Mv {
            y: f(self.y),
            x: f(self.x),
        }
    }

    fn turned(self, turn: bool) -> Mv {
        match turn {
            true => Mv {
                y: -self.y,
                x: -self.x,
            },
            false => self,
        }
    }
}

fn is_new(mode: u8) -> bool {
    matches!(
        mode,
        NEW | NEW_NEW | NEAR_NEW | NEW_NEAR | NEAREST_NEW | NEW_NEAREST
    )
}

impl Tile<'_> {
    fn global_vector(&self, b: &Cur, r: i8) -> Mv {
        if r <= 0 {
            return Mv::default();
        }
        let g = &self.h.global[r as usize];
        let m = g.m.map(|m| m as i64);
        let (y, x) = match g.kind {
            Warp::Identity => (0, 0),
            Warp::Translation => (m[0] >> 13, m[1] >> 13),
            _ => {
                let x = (b.c * 4 + b.w * 2) as i64 - 1;
                let y = (b.r * 4 + b.h * 2) as i64 - 1;
                let xc = (m[2] - (1 << 16)) * x + m[3] * y + m[0];
                let yc = m[4] * x + (m[5] - (1 << 16)) * y + m[1];
                match self.h.precise_mv {
                    true => (round_signed(yc, 13), round_signed(xc, 13)),
                    false => (round_signed(yc, 14) * 2, round_signed(xc, 14) * 2),
                }
            }
        };
        let f = |v: i64| v.clamp(-(1 << 15) + 1, (1 << 15) - 1) as i16;
        Mv { y: f(y), x: f(x) }.less_precise(self.h)
    }

    pub fn find_vectors(&self, b: &Cur) -> Stack {
        let h = self.h;
        let two = b.b.refs[1] > 0;
        let mut s = Stack::default();
        for i in 0..1 + two as usize {
            s.global[i] = self.global_vector(b, b.b.refs[i]);
        }
        self.scan_row(&mut s, b, -1);
        let mut above = std::mem::take(&mut s.found);
        self.scan_col(&mut s, b, -1);
        let mut left = std::mem::take(&mut s.found);
        if b.w.max(b.h) <= 16 {
            self.scan_point(&mut s, b, b.w as i32);
        }
        above |= s.found;
        let close = above as usize + left as usize;
        let (nearest, new) = (s.count, s.new);
        s.weights[..nearest].iter_mut().for_each(|w| *w += 640);
        if h.ref_mvs {
            self.scan_motion(&mut s, b);
        }
        s.found = false;
        self.scan_point(&mut s, b, -1);
        above |= std::mem::take(&mut s.found);
        self.scan_row(&mut s, b, -3);
        above |= std::mem::take(&mut s.found);
        self.scan_col(&mut s, b, -3);
        left |= std::mem::take(&mut s.found);
        if b.h > 1 {
            self.scan_row(&mut s, b, -5);
        }
        above |= std::mem::take(&mut s.found);
        if b.w > 1 {
            self.scan_col(&mut s, b, -5);
        }
        left |= s.found;
        let total = above as usize + left as usize;
        s.sort(0, nearest);
        s.sort(nearest, s.count);
        if s.count < 2 {
            self.scan_extra(&mut s, b, two);
        }
        for i in 0..s.count {
            s.drl_ctx[i] = match s.weights[i + 1] {
                _ if i + 1 >= s.count => 0,
                next if s.weights[i] >= 640 => (next < 640) as usize,
                _ => 2,
            };
        }
        // not much further out than the picture
        let limit = |v: i16, at: usize, size: usize, whole: usize| {
            let border = 128 + size as i32 * 32;
            let low = -(at as i32 * 32) - border;
            let high = (whole as i32 - size as i32 - at as i32) * 32 + border;
            (v as i32).max(low).min(high) as i16
        };
        for mvs in &mut s.mvs[..s.count] {
            for mv in &mut mvs[..1 + two as usize] {
                mv.y = limit(mv.y, b.r, b.h, h.mi_rows);
                mv.x = limit(mv.x, b.c, b.w, h.mi_cols);
            }
        }
        (s.new_ctx, s.ref_ctx) = match close {
            0 => (total.min(1), total),
            1 => (3 - new as usize, 2 + total),
            _ => (5 - new as usize, 5),
        };
        s
    }

    fn scan_row(&self, s: &mut Stack, b: &Cur, mut dr: i32) {
        let end = b.w.min(self.h.mi_cols - b.c).min(16);
        let mut dc = 0;
        let far = dr < -1;
        if far {
            dr += (b.r & 1) as i32;
            dc = 1 - (b.c & 1) as i32;
        }
        let mut i = 0;
        while i < end {
            let (r, c) = (b.r as i32 + dr, b.c as i32 + dc + i as i32);
            if !self.inside(r, c) {
                break;
            }
            let near = self.at(r as usize, c as usize);
            let mut len = b.w.min(1 << wide(near.size));
            len = len.max(if b.w >= 16 { 4 } else { 1 + far as usize });
            self.add_near(s, b, near, len as u32 * 2);
            i += len;
        }
    }

    fn scan_col(&self, s: &mut Stack, b: &Cur, mut dc: i32) {
        let end = b.h.min(self.h.mi_rows - b.r).min(16);
        let mut dr = 0;
        let far = dc < -1;
        if far {
            dr = 1 - (b.r & 1) as i32;
            dc += (b.c & 1) as i32;
        }
        let mut i = 0;
        while i < end {
            let (r, c) = (b.r as i32 + dr + i as i32, b.c as i32 + dc);
            if !self.inside(r, c) {
                break;
            }
            let near = self.at(r as usize, c as usize);
            let mut len = b.h.min(1 << high(near.size));
            len = len.max(if b.h >= 16 { 4 } else { 1 + far as usize });
            self.add_near(s, b, near, len as u32 * 2);
            i += len;
        }
    }

    /// The block at a corner above, if it was already read.
    fn corner(&self, b: &Cur, dc: i32) -> Option<&Block> {
        let (r, c) = (b.r as i32 - 1, b.c as i32 + dc);
        match self.inside(r, c) {
            true => self.known(r as usize, c as usize),
            false => None,
        }
    }

    fn scan_point(&self, s: &mut Stack, b: &Cur, dc: i32) {
        if let Some(near) = self.corner(b, dc) {
            self.add_near(s, b, near, 4);
        }
    }

    fn add_near(&self, s: &mut Stack, b: &Cur, near: &Block, weight: u32) {
        if !near.is_inter {
            return;
        }
        let moves = |i: usize| self.h.global[b.b.refs[i].max(0) as usize].kind > Warp::Translation;
        if b.b.refs[1] > 0 {
            if near.refs != b.b.refs {
                return;
            }
            let mut mvs = near.mv;
            for (i, mv) in mvs.iter_mut().enumerate() {
                if near.mode == GLOBAL_GLOBAL && moves(i) {
                    *mv = s.global[i];
                }
                *mv = mv.less_precise(self.h);
            }
            s.add(mvs, weight);
            s.found = true;
            s.new |= is_new(near.mode);
            return;
        }
        let large = wide(near.size).min(high(near.size)) >= 1;
        let global = matches!(near.mode, GLOBAL | GLOBAL_GLOBAL) && large && moves(0);
        for i in 0..2 {
            if near.refs[i] == b.b.refs[0] {
                let mv = if global { s.global[0] } else { near.mv[i] };
                s.add([mv.less_precise(self.h), Mv::default()], weight);
                s.found = true;
                s.new |= is_new(near.mode);
            }
        }
    }

    fn scan_motion(&self, s: &mut Stack, b: &Cur) {
        let step = |v: usize| if v >= 16 { 4 } else { 2 };
        for dr in (0..b.h.min(16)).step_by(step(b.h)) {
            for dc in (0..b.w.min(16)).step_by(step(b.w)) {
                self.add_motion(s, b, dr as i32, dc as i32);
            }
        }
        if (2..16).contains(&b.h) && (2..16).contains(&b.w) {
            let (w, h) = (b.w as i32, b.h as i32);
            for (dr, dc) in [(h, -2), (h, w), (h - 2, w)] {
                let (r, c) = ((b.r & 15) as i32 + dr, (b.c & 15) as i32 + dc);
                if r < 16 && (0..16).contains(&c) {
                    self.add_motion(s, b, dr, dc);
                }
            }
        }
    }

    fn add_motion(&self, s: &mut Stack, b: &Cur, dr: i32, dc: i32) {
        let (r, c) = ((b.r as i32 + dr) | 1, (b.c as i32 + dc) | 1);
        if !self.inside(r, c) {
            return;
        }
        let first = dr == 0 && dc == 0;
        if first {
            s.zero_ctx = 1;
        }
        let (mv, over) = self.motion[(r as usize >> 1) * (self.h.mi_cols >> 1) + (c as usize >> 1)];
        if over == 0 {
            return;
        }
        let mut mvs = [Mv::default(); 2];
        let mut far = false;
        for i in 0..1 + (b.b.refs[1] > 0) as usize {
            let hint = self.h.order_hints[b.b.refs[i] as usize];
            let to = self.s.distance(self.h.order, hint);
            mvs[i] = mv.project(to, over as i32).less_precise(self.h);
            let off = |a: i16, b: i16| (a as i32 - b as i32).abs() >= 16;
            far |= off(mvs[i].y, s.global[i].y) || off(mvs[i].x, s.global[i].x);
        }
        if first {
            s.zero_ctx = far as usize;
        }
        s.add(mvs, 2);
    }

    /// Vectors for other references, turned if those are on the other side.
    fn scan_extra(&self, s: &mut Stack, b: &Cur, two: bool) {
        let bias = |r: i8| self.h.sign_bias[r.max(0) as usize];
        let mut same: [Vec<Mv>; 2] = Default::default();
        let mut other: [Vec<Mv>; 2] = Default::default();
        let end = b.w.min(self.h.mi_cols - b.c);
        let end = end.min(b.h.min(self.h.mi_rows - b.r)).min(16);
        for left in [false, true] {
            let mut i = 0;
            while i < end && s.count < 2 {
                let near = match left {
                    false if b.up => self.at(b.r - 1, b.c + i),
                    true if b.left => self.at(b.r + i, b.c - 1),
                    _ => break,
                };
                for (&r, &mv) in near.refs.iter().zip(&near.mv) {
                    if r <= 0 {
                        continue;
                    }
                    if !two {
                        let mv = mv.turned(bias(r) != bias(b.b.refs[0]));
                        let mv = [mv, Mv::default()];
                        if !s.mvs[..s.count].contains(&mv) {
                            s.add(mv, 2);
                        }
                        continue;
                    }
                    for list in 0..2 {
                        if r == b.b.refs[list] && same[list].len() < 2 {
                            same[list].push(mv);
                        } else if other[list].len() < 2 {
                            other[list].push(mv.turned(bias(r) != bias(b.b.refs[list])));
                        }
                    }
                }
                i += 1
                    << if left {
                        high(near.size)
                    } else {
                        wide(near.size)
                    };
            }
        }
        if !two {
            for i in s.count..2 {
                s.mvs[i][0] = s.global[0];
            }
            return;
        }
        let mut both = [s.global; 2];
        for list in 0..2 {
            let all = same[list].iter().chain(&other[list]);
            for (to, &mv) in both.iter_mut().zip(all) {
                to[list] = mv;
            }
        }
        let fresh = match s.count == 1 {
            true if both[0] == s.mvs[0] => &both[1..],
            true => &both[..1],
            false => &both[..],
        };
        for &mv in fresh {
            s.mvs[s.count] = mv;
            s.weights[s.count] = 2;
            s.count += 1;
        }
    }

    pub fn has_overlap(&self, b: &Cur) -> bool {
        let (rows, cols) = (self.h.mi_rows, self.h.mi_cols);
        let above = |c: usize| self.at(b.r - 1, c | 1).refs[0] > 0;
        let left = |r: usize| self.at(r | 1, b.c - 1).refs[0] > 0;
        (b.up && (b.c..cols.min(b.c + b.w)).step_by(2).any(above))
            || (b.left && (b.r..rows.min(b.r + b.h)).step_by(2).any(left))
    }

    /// How blocks near move that use the same reference.
    pub fn warp_samples(&self, b: &mut Cur) {
        let (mut corner, mut right) = (true, true);
        let mut scanned = 0;
        let mut count = 0;
        let mut list = [[0; 4]; 8];
        let limit = (b.w.max(b.h) as i32 * 4).clamp(16, 112);
        let mut add = |r: usize, c: usize, near: &Block| {
            if scanned >= 8 || near.refs != [b.b.refs[0], super::NONE] {
                return;
            }
            let (w, h) = (1usize << wide(near.size), 1usize << high(near.size));
            let y = ((r & !(h - 1)) * 4 + h * 2) as i32 - 1;
            let x = ((c & !(w - 1)) * 4 + w * 2) as i32 - 1;
            let mv = [near.mv[0].y as i32, near.mv[0].x as i32];
            let off = (mv[0] - b.b.mv[0].y as i32).abs() + (mv[1] - b.b.mv[0].x as i32).abs();
            scanned += 1;
            let valid = off <= limit;
            if valid || scanned == 1 {
                list[count] = [y * 8, x * 8, y * 8 + mv[0], x * 8 + mv[1]];
                count += valid as usize;
            }
        };
        if b.up {
            let near = self.at(b.r - 1, b.c);
            let w = 1 << wide(near.size);
            if b.w <= w {
                let off = b.c & (w - 1);
                corner &= off == 0;
                right = w - off <= b.w;
                add(b.r - 1, b.c, near);
            } else {
                let mut i = 0;
                while i < b.w.min(self.h.mi_cols - b.c) {
                    let near = self.at(b.r - 1, b.c + i);
                    add(b.r - 1, b.c + i, near);
                    i += b.w.min(1 << wide(near.size));
                }
            }
        }
        if b.left {
            let near = self.at(b.r, b.c - 1);
            let h = 1 << high(near.size);
            if b.h <= h {
                corner &= b.r & (h - 1) == 0;
                add(b.r, b.c - 1, near);
            } else {
                let mut i = 0;
                while i < b.h.min(self.h.mi_rows - b.r) {
                    let near = self.at(b.r + i, b.c - 1);
                    add(b.r + i, b.c - 1, near);
                    i += b.h.min(1 << high(near.size));
                }
            }
        }
        if let Some(near) = self.corner(b, -1).filter(|_| corner) {
            add(b.r - 1, b.c - 1, near);
        }
        if right && b.w.max(b.h) <= 16 {
            if let Some(near) = self.corner(b, b.w as i32) {
                add(b.r - 1, b.c + b.w, near);
            }
        }
        if count == 0 && scanned > 0 {
            count = 1;
        }
        b.samples = list[..count].to_vec();
    }
}

/// Where things moved in earlier pictures, carried on to this one: for each
/// 8x8 pixels a vector and over how many pictures it goes, or 0.
pub fn motion_field(h: &Frame, s: &Sequence, slots: &[Option<Slot>; 8]) -> Vec<(Mv, i8)> {
    let (rows, cols) = (h.mi_rows >> 1, h.mi_cols >> 1);
    let mut field = vec![(Mv::default(), 0i8); rows * cols];
    let mut project = |name: usize, sign: i32| -> bool {
        let Some(slot) = &slots[h.refs[name - 1]] else {
            return false;
        };
        let m: &Motion = &slot.state.motion;
        if (m.rows, m.cols) != (rows, cols) || m.vectors.is_empty() {
            return false;
        }
        let to = s.distance(h.order_hints[name], h.order);
        let hints = slot.state.order_hints;
        for (y, row) in m.vectors.chunks_exact(cols).enumerate() {
            for (x, &(mv, r)) in row.iter().enumerate() {
                if r <= 0 {
                    continue;
                }
                let over = s.distance(h.order_hints[name], hints[r as usize]);
                if to.abs() > 31 || !(1..=31).contains(&over) {
                    continue;
                }
                let p = mv.project(to * sign, over);
                let at = |v: usize, d: i16, max: usize, far: i32| {
                    let base = v as i32 & !7;
                    let off = (d.unsigned_abs() >> 6) as i32 * d.signum() as i32;
                    let v = v as i32 + sign * off;
                    let ok = v >= 0 && v < max as i32 && v >= base - far && v < base + 8 + far;
                    ok.then_some(v as usize)
                };
                if let (Some(y), Some(x)) = (at(y, p.y, rows, 0), at(x, p.x, cols, 8)) {
                    field[y * cols + x] = (mv, over as i8);
                }
            }
        }
        true
    };
    let later = |name: usize| s.distance(h.order_hints[name], h.order) > 0;
    let last = slots[h.refs[0]].as_ref();
    if last.is_some_and(|l| l.state.order_hints[ALTREF] != h.order_hints[GOLDEN]) {
        project(LAST, -1);
    }
    let mut left = 1;
    for name in [BWDREF, ALTREF2] {
        if later(name) && project(name, 1) {
            left -= 1;
        }
    }
    if later(ALTREF) && left >= 0 && project(ALTREF, 1) {
        left -= 1;
    }
    if left >= 0 {
        project(LAST2, -1);
    }
    field
}

/// What to keep of the vectors of a block for later pictures.
pub fn keep_motion(b: &Block, h: &Frame, s: &Sequence) -> (Mv, i8) {
    let mut kept = (Mv::default(), super::NONE);
    for (&r, &mv) in b.refs.iter().zip(&b.mv) {
        let near = mv.y.unsigned_abs().max(mv.x.unsigned_abs()) < 1 << 12;
        if r > 0 && near && s.distance(h.order_hints[r as usize], h.order) < 0 {
            kept = (mv, r);
        }
    }
    kept
}
