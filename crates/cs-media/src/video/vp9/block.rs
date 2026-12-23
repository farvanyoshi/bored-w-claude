//! Blocks: how a picture is split into them, how each was predicted, and
//! putting the pixels together.

use super::super::mc::{self, Block, Filter};
use super::super::{Frame, Plane};
use super::header::{Feature, Header, Kept, SWITCHABLE};
use super::inter::{self, Scale};
use super::intra::{self, Edges};
use super::probs::*;
use super::tables as t;
use super::token::{self, Coefs, SCANS};
use super::transform::{self, DCT, LOSSLESS};
use crate::{Error, Result};
use cs_codec::webp::lossy::BoolDecoder;
use std::sync::Arc;

/// A motion vector in eighths of a pixel.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Mv {
    y: i16,
    x: i16,
}

impl Mv {
    /// Whether it is short enough for eighths; longer ones have quarters.
    fn short(self) -> bool {
        self.y.unsigned_abs() < 64 && self.x.unsigned_abs() < 64
    }

    fn negated(self) -> Mv {
        Mv {
            y: self.y.wrapping_neg(),
            x: self.x.wrapping_neg(),
        }
    }

    fn coarse(self, fine: bool) -> Mv {
        if fine && self.short() {
            return self;
        }
        let even = |v: i16| v - v % 2;
        Mv {
            y: even(self.y),
            x: even(self.x),
        }
    }
}

const NEAREST: u8 = 10;
const NEAR: u8 = 11;
const ZERO: u8 = 12;
const NEW: u8 = 13;

/// Block sizes, as log2 of their width and height in 4-pixel units.
const SIZES: [(u8, u8); 13] = [
    (0, 0),
    (0, 1),
    (1, 0),
    (1, 1),
    (1, 2),
    (2, 1),
    (2, 2),
    (2, 3),
    (3, 2),
    (3, 3),
    (3, 4),
    (4, 3),
    (4, 4),
];
const SIZE_8X8: u8 = 3;
/// Transform kinds that go with the intra modes.
const KINDS: [usize; 10] = [0, 1, 2, 0, 3, 1, 2, 2, 1, 3];

/// What an 8×8 cell knows of the block it is in.
#[derive(Clone, Copy, Default)]
pub struct Cell {
    /// Index in `SIZES`.
    pub size: u8,
    mode: u8,
    /// The modes of its 4×4 quarters.
    modes: [u8; 4],
    /// Reference pictures: 0 is intra, 1 to 3 are pictures, -1 is none.
    refs: [i8; 2],
    /// Vectors of the quarters.
    mv: [[Mv; 2]; 4],
    filter: u8,
    pub tx: u8,
    segment: u8,
    predicted: bool,
    /// Nothing but prediction.
    pub skip: bool,
    /// Loop filter level.
    pub level: u8,
}

impl Cell {
    pub fn inter(&self) -> bool {
        self.refs[0] > 0
    }

    fn compound(&self) -> bool {
        self.refs[1] > 0
    }

    fn has(&self, picture: i8) -> bool {
        self.refs.contains(&picture)
    }

    pub fn log2_size(&self) -> (u8, u8) {
        SIZES[self.size as usize]
    }

    /// The transform size of the chroma planes.
    pub fn uv_tx(&self, sub: (bool, bool)) -> u8 {
        if self.size < SIZE_8X8 {
            return 0;
        }
        let (w, h) = self.log2_size();
        self.tx.min(w - sub.0 as u8).min(h - sub.1 as u8)
    }
}

/// An earlier picture to predict from.
pub struct Reference {
    pub frame: Arc<Frame>,
    /// `None` if its size is too different.
    pub scale: Option<Scale>,
}

/// What stays the same for a whole frame.
pub struct Setup<'a> {
    pub h: &'a Header,
    pub kept: &'a Kept,
    pub probs: &'a Probs,
    pub modes: Modes,
    pub refs: &'a [Reference],
    /// Steps by segment, luma or chroma, first or other coefficients.
    pub quant: [[[i32; 2]; 2]; 8],
    /// Loop filter levels by segment, reference and whether the block moved.
    pub levels: [[[u8; 2]; 4]; 8],
    /// Cells of the previous frame, if its vectors can be used.
    pub before: Option<&'a [Cell]>,
    /// Segments of the frame before.
    pub old_segments: &'a [u8],
    /// Size in cells.
    pub cols: usize,
    pub rows: usize,
    /// Compound prediction uses the first and one of the other two.
    pub fixed_ref: i8,
    pub var_refs: [i8; 2],
}

/// What decoding a frame changes.
pub struct Work<'a> {
    pub cells: &'a mut [Cell],
    pub segments: &'a mut [u8],
    pub frame: &'a mut Frame,
    pub counts: Option<&'a mut Counts>,
    pub scratch: &'a mut Scratch,
}

/// State along the edges of what is decoded, kept to reuse its memory.
#[derive(Default)]
pub struct Scratch {
    coefs: Coefs,
    /// Whether the 4×4 blocks above, by plane, had coefficients.
    above: [Vec<bool>; 3],
    left: [[bool; 16]; 3],
    /// How the blocks above were split.
    above_split: Vec<u8>,
    left_split: [u8; 8],
}

impl Scratch {
    /// Get ready for a frame.
    pub fn clear(&mut self, cols: usize) {
        let cols = cols.next_multiple_of(8);
        for a in &mut self.above {
            a.clear();
            a.resize(cols * 2, false);
        }
        self.above_split.clear();
        self.above_split.resize(cols, 0);
    }
}

pub struct Tile<'a, 'w> {
    pub s: &'a Setup<'a>,
    pub w: &'a mut Work<'w>,
    pub r: BoolDecoder<'a>,
    /// First and last column.
    pub cols: (usize, usize),
}

/// A block being decoded.
struct At {
    row: usize,
    col: usize,
    /// Size in cells.
    w: usize,
    h: usize,
    cell: Cell,
    above: Option<Cell>,
    left: Option<Cell>,
}

macro_rules! count {
    ($self:ident, $($path:tt)+) => {
        if let Some(c) = &mut $self.w.counts {
            c.$($path)+ += 1;
        }
    };
}

impl Tile<'_, '_> {
    /// Decode the tile's rows `from..to`.
    pub fn run(&mut self, from: usize, to: usize) -> Result<()> {
        for row in (from..to).step_by(8) {
            self.w.scratch.left = Default::default();
            self.w.scratch.left_split = [0; 8];
            for col in (self.cols.0..self.cols.1).step_by(8) {
                self.split(row, col, 3)?;
            }
            if self.r.overrun() {
                return Err(Error::Invalid("VP9 tile too short"));
            }
        }
        Ok(())
    }

    /// Decode a square of `1 << log2` cells.
    fn split(&mut self, row: usize, col: usize, log2: usize) -> Result<()> {
        if row >= self.s.rows || col >= self.s.cols {
            return Ok(());
        }
        let half = (1 << log2) >> 1;
        let scratch = &self.w.scratch;
        let above = scratch.above_split[col] >> log2 & 1;
        let left = scratch.left_split[row & 7] >> log2 & 1;
        let ctx = (left * 2 + above) as usize + log2 * 4;
        let probs = if self.s.h.intra() {
            &t::KF_PARTITION[ctx]
        } else {
            &self.s.probs.partition[ctx]
        };
        let has_rows = row + half < self.s.rows;
        let has_cols = col + half < self.s.cols;
        let part = match (has_rows, has_cols) {
            (true, true) => read_tree(&mut self.r, PARTITION_TREE, probs),
            (false, true) => 1 + 2 * self.r.bool(probs[1]) as usize,
            (true, false) => 2 + self.r.bool(probs[2]) as usize,
            (false, false) => 3,
        };
        count!(self, partition[ctx][part]);
        let size = (log2 * 3 + 3 - part) as u8;
        if log2 == 0 {
            self.block(row, col, size)?;
        } else {
            match part {
                0 => self.block(row, col, size)?,
                1 => {
                    self.block(row, col, size)?;
                    if has_rows {
                        self.block(row + half, col, size)?;
                    }
                }
                2 => {
                    self.block(row, col, size)?;
                    if has_cols {
                        self.block(row, col + half, size)?;
                    }
                }
                _ => {
                    self.split(row, col, log2 - 1)?;
                    self.split(row, col + half, log2 - 1)?;
                    self.split(row + half, col, log2 - 1)?;
                    self.split(row + half, col + half, log2 - 1)?;
                    return Ok(());
                }
            }
        }
        let (w, h) = SIZES[size as usize];
        let scratch = &mut self.w.scratch;
        scratch.above_split[col..][..1 << log2].fill(15 << w & 15);
        scratch.left_split[row & 7..][..1 << log2].fill(15 << h & 15);
        Ok(())
    }

    fn block(&mut self, row: usize, col: usize, size: u8) -> Result<()> {
        let (lw, lh) = SIZES[size as usize];
        let sub = self.w.frame.subsample;
        let (uw, uh) = (lw as i32 - sub.0 as i32, lh as i32 - sub.1 as i32);
        if size >= SIZE_8X8 && (uw - uh).abs() > 1 {
            return Err(Error::Invalid("VP9 block shape"));
        }
        let (rows, cols) = (self.s.rows, self.s.cols);
        let at = row * cols + col;
        let cells = &self.w.cells;
        let mut b = At {
            row,
            col,
            w: (1 << lw) / 2,
            h: (1 << lh) / 2,
            cell: Cell {
                size,
                ..Default::default()
            },
            above: (row > 0).then(|| cells[at - cols]),
            left: (col > self.cols.0).then(|| cells[at - 1]),
        };
        (b.w, b.h) = (b.w.max(1), b.h.max(1));
        self.modes(&mut b)?;
        let c = &b.cell;
        let moved = c.inter() && c.mode != ZERO;
        let level = self.s.levels[c.segment as usize][c.refs[0] as usize][moved as usize];
        b.cell.level = level;
        // the cells must be there before blocks to the right look at them
        let (w, h) = (b.w.min(cols - col), b.h.min(rows - row));
        for line in self.w.cells[at..].chunks_mut(cols).take(h) {
            line[..w].fill(b.cell);
        }
        if b.cell.skip {
            self.clear_context(&b);
        }
        if !b.cell.inter() {
            for plane in 0..3 {
                self.residual(&b, plane, true);
            }
            return Ok(());
        }
        self.predict(&b)?;
        if !b.cell.skip {
            let any = (0..3).fold(false, |any, p| self.residual(&b, p, false) | any);
            if !any && size >= SIZE_8X8 {
                for line in self.w.cells[at..].chunks_mut(cols).take(h) {
                    line[..w].iter_mut().for_each(|c| c.skip = true);
                }
            }
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Modes

    fn modes(&mut self, b: &mut At) -> Result<()> {
        let intra = self.s.h.intra();
        b.cell.segment = self.segment(b, intra);
        let segments = &self.s.kept.segments;
        let segment = b.cell.segment;
        b.cell.skip = if segments.feature(segment, Feature::Skip).is_some() {
            true
        } else {
            let ctx = [&b.above, &b.left];
            let ctx = ctx.iter().filter(|c| c.is_some_and(|c| c.skip)).count();
            let skip = self.r.bool(self.s.probs.skip[ctx]);
            count!(self, skip[ctx][skip as usize]);
            skip
        };
        let inter = !intra
            && match segments.feature(segment, Feature::Ref) {
                Some(r) => r > 0,
                None => {
                    let intra = |c: &Option<Cell>| c.map(|c| !c.inter());
                    let ctx = match (intra(&b.above), intra(&b.left)) {
                        (Some(true), Some(true)) => 3,
                        (Some(a), Some(l)) => (a || l) as usize,
                        (Some(i), None) | (None, Some(i)) => 2 * i as usize,
                        (None, None) => 0,
                    };
                    let inter = self.r.bool(self.s.probs.inter[ctx]);
                    count!(self, inter[ctx][inter as usize]);
                    inter
                }
            };
        b.cell.tx = self.tx_size(b, !b.cell.skip || !inter);
        if inter {
            return self.inter_modes(b);
        }
        b.cell.refs = [0, -1];
        b.cell.filter = 3;
        self.intra_modes(b, intra);
        Ok(())
    }

    fn segment(&mut self, b: &mut At, intra: bool) -> u8 {
        let seg = &self.s.kept.segments;
        if !seg.enabled {
            return 0;
        }
        let cols = self.s.cols;
        let at = b.row * cols + b.col;
        let (w, h) = (b.w.min(cols - b.col), b.h.min(self.s.rows - b.row));
        let old = self.s.old_segments[at..].chunks(cols).take(h);
        let old = old.flat_map(|line| &line[..w]).copied().min();
        let old = old.filter(|_| !intra).unwrap_or(0);
        if !seg.update_map {
            for y in 0..h {
                let line = at + y * cols..at + y * cols + w;
                self.w.segments[line.clone()].copy_from_slice(&self.s.old_segments[line]);
            }
            return old;
        }
        if seg.temporal && !intra {
            let ctx = [&b.above, &b.left];
            let ctx = ctx
                .iter()
                .filter(|c| c.is_some_and(|c| c.predicted))
                .count();
            b.cell.predicted = self.r.bool(seg.predicted[ctx]);
        }
        let id = if b.cell.predicted {
            old
        } else {
            read_tree(&mut self.r, SEGMENT_TREE, &seg.tree) as u8
        };
        for y in 0..h {
            self.w.segments[at + y * cols..][..w].fill(id);
        }
        id
    }

    fn tx_size(&mut self, b: &At, choice: bool) -> u8 {
        let (w, h) = b.cell.log2_size();
        let max = w.min(h).min(3);
        if !choice || self.s.modes.tx != TX_CHOICE || max == 0 {
            return max.min(self.s.modes.tx).min(3);
        }
        let of = |c: &Option<Cell>| c.map(|c| if c.skip { max } else { c.tx });
        let (above, left) = (of(&b.above), of(&b.left));
        let above = above.or(left).unwrap_or(max);
        let ctx = (above + left.unwrap_or(above) > max) as usize;
        let p = self.s.probs;
        let probs: &[u8] = match max {
            1 => &p.tx8[ctx],
            2 => &p.tx16[ctx],
            _ => &p.tx32[ctx],
        };
        let mut size = 0;
        while size < max && self.r.bool(probs[size as usize]) {
            size += 1;
        }
        count!(self, tx[max as usize][ctx][size as usize]);
        size
    }

    fn intra_modes(&mut self, b: &mut At, key: bool) {
        let (w, h) = b.cell.log2_size();
        // step over the quarters that share a mode
        let (dx, dy) = (1 << w.min(1), 1 << h.min(1));
        let group = [0, 0, 0, 1, 1, 1, 2, 2, 2, 3, 3, 3, 3][b.cell.size as usize];
        for y in (0..2).step_by(dy) {
            for x in (0..2).step_by(dx) {
                let mode = if key {
                    let other = |c: &Option<Cell>, i: usize| c.map_or(intra::DC, |c| c.modes[i]);
                    let m = &b.cell.modes;
                    let above = if y > 0 { m[x] } else { other(&b.above, 2 + x) };
                    let left = if x > 0 {
                        m[y * 2]
                    } else {
                        other(&b.left, y * 2 + 1)
                    };
                    let probs = &t::KF_Y_MODE[above as usize][left as usize];
                    read_tree(&mut self.r, INTRA_TREE, probs)
                } else {
                    let m = read_tree(&mut self.r, INTRA_TREE, &self.s.probs.y_mode[group]);
                    count!(self, y_mode[group][m]);
                    m
                };
                for y in y..y + dy {
                    for x in x..x + dx {
                        b.cell.modes[y * 2 + x] = mode as u8;
                    }
                }
            }
        }
        let y_mode = b.cell.modes[3] as usize;
        b.cell.mode = y_mode as u8;
        let uv = if key {
            read_tree(&mut self.r, INTRA_TREE, &t::KF_UV_MODE[y_mode])
        } else {
            let m = read_tree(&mut self.r, INTRA_TREE, &self.s.probs.uv_mode[y_mode]);
            count!(self, uv_mode[y_mode][m]);
            m
        };
        // intra blocks have no vectors; the chroma mode goes there
        b.cell.mv[0][0].x = uv as i16;
    }

    fn inter_modes(&mut self, b: &mut At) -> Result<()> {
        b.cell.refs = self.references(b);
        let near = &t::MV_NEAR[b.cell.size as usize];
        let ctx = {
            // how the two closest blocks were predicted
            let weight = |c: &Cell| match c.mode {
                NEAREST | NEAR => 0,
                NEW => 1,
                ZERO => 3,
                _ => 9,
            };
            let sum: usize = near[..2]
                .iter()
                .filter_map(|&n| self.cell(b, n))
                .map(weight)
                .sum();
            match sum {
                0 => 2,
                1 | 4 => 3,
                2 => 4,
                3 => 1,
                6 => 0,
                18 => 6,
                _ => 5,
            }
        };
        let small = b.cell.size < SIZE_8X8;
        let segments = &self.s.kept.segments;
        let skip = segments.feature(b.cell.segment, Feature::Skip).is_some();
        if skip && small {
            return Err(Error::Invalid("VP9 segment feature"));
        }
        let mut mode = ZERO;
        if !skip && !small {
            mode = self.inter_mode(ctx);
        }
        b.cell.filter = self.s.h.filter;
        if b.cell.filter == SWITCHABLE {
            let of = |c: &Option<Cell>| c.map_or(3, |c| c.filter);
            let ctx = match (of(&b.left), of(&b.above)) {
                (l, a) if l == a => l,
                (3, a) => a,
                (l, 3) => l,
                _ => 3,
            } as usize;
            let f = read_tree(&mut self.r, INTERP_TREE, &self.s.probs.interp[ctx]);
            count!(self, interp[ctx][f]);
            b.cell.filter = f as u8;
        }
        let pair = b.cell.compound() as usize + 1;
        let fine = self.s.h.fine_vectors;
        if !small {
            let mut best = [Mv::default(); 2];
            if mode != ZERO {
                for (i, best) in best.iter_mut().enumerate().take(pair) {
                    let (list, n) = self.candidates(b, mode == NEAR, b.cell.refs[i], None);
                    *best = list[n - 1].coarse(fine);
                }
            }
            if mode == NEW {
                for v in &mut best[..pair] {
                    *v = self.vector(*v)?;
                }
            }
            b.cell.mv = [best; 4];
            b.cell.mode = mode;
            return Ok(());
        }
        let (w, h) = b.cell.log2_size();
        let mut best = None;
        for y in (0..2).step_by(1 << h) {
            for x in (0..2).step_by(1 << w) {
                let i = y * 2 + x;
                mode = self.inter_mode(ctx);
                let mut mv = [Mv::default(); 2];
                match mode {
                    ZERO => {}
                    NEW => {
                        let from = *best.get_or_insert_with(|| {
                            let mut v = [Mv::default(); 2];
                            for (r, v) in v.iter_mut().enumerate().take(pair) {
                                *v = self.candidates(b, false, b.cell.refs[r], None).0[0]
                                    .coarse(fine);
                            }
                            v
                        });
                        for (mv, from) in mv.iter_mut().zip(from).take(pair) {
                            *mv = self.vector(from)?;
                        }
                    }
                    _ => {
                        for (r, mv) in mv.iter_mut().enumerate().take(pair) {
                            *mv = self.quarter(b, mode == NEAR, i, r);
                        }
                    }
                }
                for y in y..(y + (1 << h)).min(2) {
                    for x in x..(x + (1 << w)).min(2) {
                        b.cell.mv[y * 2 + x] = mv;
                    }
                }
            }
        }
        b.cell.mode = mode;
        Ok(())
    }

    fn inter_mode(&mut self, ctx: usize) -> u8 {
        let m = read_tree(&mut self.r, INTER_TREE, &self.s.probs.inter_mode[ctx]);
        count!(self, inter_mode[ctx][m]);
        NEAREST + m as u8
    }

    /// Which pictures a block is predicted from.
    fn references(&mut self, b: &At) -> [i8; 2] {
        let segments = &self.s.kept.segments;
        if let Some(r) = segments.feature(b.cell.segment, Feature::Ref) {
            return [r as i8, -1];
        }
        let fixed = self.s.fixed_ref;
        let mut compound = self.s.modes.references == References::Compound;
        if self.s.modes.references == References::Choice {
            let one = |c: &Cell| c.refs[0] == fixed;
            let ctx = match (&b.above, &b.left) {
                (Some(a), Some(l)) => match (a.compound(), l.compound()) {
                    (false, false) => (one(a) ^ one(l)) as usize,
                    (false, true) => 2 + (one(a) || !a.inter()) as usize,
                    (true, false) => 2 + (one(l) || !l.inter()) as usize,
                    (true, true) => 4,
                },
                (Some(c), None) | (None, Some(c)) if c.compound() => 3,
                (Some(c), None) | (None, Some(c)) => one(c) as usize,
                (None, None) => 1,
            };
            compound = self.r.bool(self.s.probs.compound[ctx]);
            count!(self, compound[ctx][compound as usize]);
        }
        if compound {
            let ctx = self.compound_context(b);
            let bit = self.r.bool(self.s.probs.compound_ref[ctx]) as usize;
            count!(self, compound_ref[ctx][bit]);
            let var = self.s.var_refs[bit];
            return if self.s.kept.sign[fixed as usize] {
                [var, fixed]
            } else {
                [fixed, var]
            };
        }
        let ctx = first_context(&b.above, &b.left);
        let bit = self.r.bool(self.s.probs.single_ref[ctx][0]) as usize;
        count!(self, single_ref[ctx][0][bit]);
        if bit == 0 {
            return [1, -1];
        }
        let ctx = second_context(&b.above, &b.left);
        let bit = self.r.bool(self.s.probs.single_ref[ctx][1]) as usize;
        count!(self, single_ref[ctx][1][bit]);
        [2 + bit as i8, -1]
    }

    fn compound_context(&self, b: &At) -> usize {
        let fixed = self.s.fixed_ref;
        let [var0, var1] = self.s.var_refs;
        let var = !self.s.kept.sign[fixed as usize] as usize;
        // the reference that varies
        let of = |c: &Cell| c.refs[if c.compound() { var } else { 0 }];
        match (&b.above, &b.left) {
            (Some(a), Some(l)) => match (a.inter(), l.inter()) {
                (false, false) => 2,
                (true, false) => 1 + 2 * (of(a) != var1) as usize,
                (false, true) => 1 + 2 * (of(l) != var1) as usize,
                (true, true) => {
                    let (va, vl) = (of(a), of(l));
                    if va == vl && va == var1 {
                        return 0;
                    }
                    match (a.compound(), l.compound()) {
                        (false, false) => {
                            if (va == fixed && vl == var0) || (vl == fixed && va == var0) {
                                4
                            } else if va == vl {
                                3
                            } else {
                                1
                            }
                        }
                        (true, true) => 2 + 2 * (va == vl) as usize,
                        (ac, _) => {
                            let (both, single) = if ac { (va, vl) } else { (vl, va) };
                            if both == var1 && single != var1 {
                                1
                            } else if single == var1 && both != var1 {
                                2
                            } else {
                                4
                            }
                        }
                    }
                }
            },
            (Some(c), None) | (None, Some(c)) => {
                if !c.inter() {
                    2
                } else {
                    (of(c) != var1) as usize * if c.compound() { 4 } else { 3 }
                }
            }
            (None, None) => 2,
        }
    }

    // -----------------------------------------------------------------------
    // Motion vectors

    /// The cell at an offset (row, column) from the block, if it is in the
    /// tile.
    fn cell(&self, b: &At, [dy, dx]: [i8; 2]) -> Option<&Cell> {
        let row = b.row.checked_add_signed(dy as isize)?;
        let col = b.col.checked_add_signed(dx as isize)?;
        let inside = row < self.s.rows && col >= self.cols.0 && col < self.cols.1;
        inside.then(|| &self.w.cells[row * self.s.cols + col])
    }

    /// Up to two vectors that nearby blocks used, and how many to look at.
    /// Only the first is found unless `two`. `quarter` is the 4×4 block that
    /// they are for, in small blocks.
    fn candidates(&self, b: &At, two: bool, r: i8, quarter: Option<usize>) -> ([Mv; 2], usize) {
        let near = &t::MV_NEAR[b.cell.size as usize];
        let mut list = [Mv::default(); 2];
        let mut n = 0;
        let sign = &self.s.kept.sign;
        'done: {
            macro_rules! add {
                ($mv:expr) => {
                    let mv = $mv;
                    if n == 0 {
                        list[0] = mv;
                        n = 1;
                        if !two {
                            break 'done;
                        }
                    } else if mv != list[0] {
                        list[1] = mv;
                        n = 2;
                        break 'done;
                    }
                };
            }
            // blocks that use the same picture
            for (i, &at) in near.iter().enumerate() {
                let Some(c) = self.cell(b, at) else { continue };
                let Some(which) = c.refs.iter().position(|&x| x == r) else {
                    continue;
                };
                let q = match quarter {
                    Some(q) if i < 2 => [[1, 2], [1, 3], [3, 2], [3, 3]][q][(at[1] == 0) as usize],
                    _ => 3,
                };
                add!(c.mv[q][which]);
            }
            let before = self.s.before;
            let before = before.map(|c| &c[b.row * self.s.cols + b.col]);
            if let Some(c) = before {
                if let Some(which) = c.refs.iter().position(|&x| x == r) {
                    add!(c.mv[3][which]);
                }
            }
            // then others, turned around if they point the other way
            let turned = |c: &Cell, i: usize| {
                if sign[c.refs[i] as usize] != sign[r as usize] {
                    c.mv[3][i].negated()
                } else {
                    c.mv[3][i]
                }
            };
            for c in near.iter().filter_map(|&at| self.cell(b, at)).chain(before) {
                if c.inter() && c.refs[0] != r {
                    add!(turned(c, 0));
                }
                if c.compound() && c.refs[1] != r && c.mv[3][0] != c.mv[3][1] {
                    add!(turned(c, 1));
                }
            }
            n = 1 + two as usize;
        }
        for mv in &mut list[..n] {
            *mv = self.clamp(b, *mv);
        }
        (list, n)
    }

    /// Keep a vector from pointing too far outside the picture.
    fn clamp(&self, b: &At, mv: Mv) -> Mv {
        const BORDER: i32 = 16 << 3;
        let clamp = |v: i16, at: usize, size: usize, all: usize| {
            let low = -(at as i32 * 64) - BORDER;
            let high = (all as i32 - size as i32 - at as i32) * 64 + BORDER;
            (v as i32).max(low).min(high) as i16
        };
        Mv {
            y: clamp(mv.y, b.row, b.h, self.s.rows),
            x: clamp(mv.x, b.col, b.w, self.s.cols),
        }
    }

    /// The nearest or near vector of 4×4 block `i`, for reference `r`.
    fn quarter(&self, b: &At, near: bool, i: usize, r: usize) -> Mv {
        let own = |q: usize| b.cell.mv[q][r];
        let first = match i {
            0 => {
                let (list, n) = self.candidates(b, near, b.cell.refs[r], Some(0));
                return list[n - 1];
            }
            1 | 2 => own(0),
            _ => own(2),
        };
        if !near {
            return first;
        }
        let list = self.candidates(b, true, b.cell.refs[r], Some(i)).0;
        let earlier = if i == 3 {
            [Some(own(1)), Some(own(0))]
        } else {
            [None; 2]
        };
        let all = earlier.into_iter().flatten().chain(list);
        all.into_iter().find(|&v| v != first).unwrap_or_default()
    }

    /// Read a new vector, coded as the difference to `from`.
    fn vector(&mut self, from: Mv) -> Result<Mv> {
        let fine = self.s.h.fine_vectors && from.short();
        let joint = read_tree(&mut self.r, JOINT_TREE, &self.s.probs.joints);
        count!(self, joints[joint]);
        let y = if joint & 2 != 0 {
            self.distance(0, fine)
        } else {
            0
        };
        let x = if joint & 1 != 0 {
            self.distance(1, fine)
        } else {
            0
        };
        let mv = Mv {
            y: from.y.wrapping_add(y),
            x: from.x.wrapping_add(x),
        };
        let valid = |v: i16| v.unsigned_abs() < (1 << 14) - 1 || v == 1 - (1 << 14);
        if !valid(mv.y) || !valid(mv.x) {
            return Err(Error::Invalid("VP9 motion vector"));
        }
        Ok(mv)
    }

    fn distance(&mut self, axis: usize, fine: bool) -> i16 {
        let p = &self.s.probs.vectors[axis];
        let r = &mut self.r;
        let negative = r.bool(p.sign);
        let class = read_tree(r, CLASS_TREE, &p.classes);
        let (d, base, fraction, fine_prob);
        if class == 0 {
            d = r.bool(p.class0[0]) as usize;
            base = 0;
            fraction = read_tree(r, FRACTION_TREE, &p.class0_fraction[d]);
            fine_prob = p.class0_fine;
        } else {
            d = (0..class).fold(0, |d, i| d | (r.bool(p.bits[i]) as usize) << i);
            base = 2 << (class + 2);
            fraction = read_tree(r, FRACTION_TREE, &p.fraction);
            fine_prob = p.fine;
        }
        let eighth = !fine || r.bool(fine_prob);
        if let Some(c) = &mut self.w.counts {
            let c = &mut c.vectors[axis];
            c.sign[negative as usize] += 1;
            c.classes[class] += 1;
            if class == 0 {
                c.class0[d] += 1;
                c.class0_fraction[d][fraction] += 1;
                c.class0_fine[eighth as usize] += 1;
            } else {
                for (i, bits) in c.bits[..class].iter_mut().enumerate() {
                    bits[d >> i & 1] += 1;
                }
                c.fraction[fraction] += 1;
                c.fine[eighth as usize] += 1;
            }
        }
        let v = (base + (d << 3 | fraction << 1 | eighth as usize) + 1) as i16;
        if negative {
            -v
        } else {
            v
        }
    }

    // -----------------------------------------------------------------------
    // Pixels

    /// Forget the coefficients next to a block without any.
    fn clear_context(&mut self, b: &At) {
        let sub = self.w.frame.subsample;
        for p in 0..3 {
            let (sx, sy) = shifts(sub, p);
            let s = &mut *self.w.scratch;
            s.above[p][(b.col * 2) >> sx..][..(b.w * 2) >> sx].fill(false);
            s.left[p][((b.row & 7) * 2) >> sy..][..(b.h * 2) >> sy].fill(false);
        }
    }

    /// Read the coefficients of a plane and add them to the prediction,
    /// making that first if it is intra. Returns whether there were any.
    fn residual(&mut self, b: &At, p: usize, intra: bool) -> bool {
        let c = &b.cell;
        let sub = self.w.frame.subsample;
        let (sx, sy) = shifts(sub, p);
        let size = if p == 0 { c.tx } else { c.uv_tx(sub) };
        let step = 1usize << size;
        // in 4×4 blocks: the place, and the size inside the picture
        let (x0, y0) = ((b.col * 2) >> sx, (b.row * 2) >> sy);
        let w = (b.w * 2) >> sx;
        let max_w = (b.w.min(self.s.cols - b.col) * 2) >> sx;
        let max_h = (b.h.min(self.s.rows - b.row) * 2) >> sy;
        let lossless = self.s.h.lossless();
        let probs = &self.s.probs.coef[size as usize][(p > 0) as usize][!intra as usize];
        let quant = self.s.quant[c.segment as usize][(p > 0) as usize];
        let stride = self.w.frame.planes[p].stride;
        let mut any = false;
        for y in (0..max_h).step_by(step) {
            for x in (0..max_w).step_by(step) {
                let at = (y0 + y) * 4 * stride + (x0 + x) * 4;
                let mut kind = DCT;
                if intra {
                    let mode = match p {
                        0 if c.size < SIZE_8X8 => c.modes[y * 2 + x],
                        0 => c.mode,
                        _ => c.mv[0][0].x as u8,
                    };
                    if p == 0 && size < 3 && !lossless {
                        kind = KINDS[mode as usize];
                    }
                    self.intra(b, p, mode, size, (x0 + x, y0 + y), x + step < w, (x, y));
                }
                if c.skip {
                    continue;
                }
                let s = &mut *self.w.scratch;
                let (ax, ly) = (x0 + x, (y0 & (15 >> sy)) + y);
                let above = &mut s.above[p][ax..][..step];
                let left = &mut s.left[p][ly..][..step];
                let any_of = |v: &[bool]| v.iter().fold(false, |a, &v| a | v) as usize;
                let ctx = any_of(above) + any_of(left);
                let (n, last) = token::read(
                    &mut self.r,
                    token::Kind {
                        probs,
                        size,
                        chroma: p > 0,
                        inter: !intra,
                        quant,
                    },
                    SCANS[size as usize][kind],
                    ctx,
                    &mut s.coefs,
                    self.w.counts.as_deref_mut(),
                );
                for (i, a) in above.iter_mut().enumerate() {
                    *a = n > 0 && x + i < max_w;
                }
                for (i, l) in left.iter_mut().enumerate() {
                    *l = n > 0 && y + i < max_h;
                }
                if n > 0 {
                    any = true;
                    let kind = if lossless { LOSSLESS } else { kind };
                    let dst = &mut self.w.frame.planes[p].data[at..];
                    transform::add_block(size, kind, &mut s.coefs.values, last, dst, stride);
                }
            }
        }
        any
    }

    /// Predict a transform block at `(x, y)`, in 4×4 blocks, from the
    /// pixels around it.
    #[allow(clippy::too_many_arguments)]
    fn intra(
        &mut self,
        b: &At,
        p: usize,
        mode: u8,
        size: u8,
        (x, y): (usize, usize),
        has_right: bool,
        (in_x, in_y): (usize, usize),
    ) {
        let f = &mut *self.w.frame;
        let (sx, sy) = shifts(f.subsample, p);
        let width = f.width.next_multiple_of(8) >> sx;
        let height = f.height.next_multiple_of(8) >> sy;
        let plane = &mut f.planes[p];
        let (stride, n) = (plane.stride, 4 << size);
        let (x, y) = (x * 4, y * 4);
        let at = y * stride + x;
        let has_left = in_x > 0 || b.left.is_some();
        let has_above = in_y > 0 || b.above.is_some();
        let mut e = Edges {
            above: [127; 65],
            left: [129; 32],
            has_above,
            has_left,
        };
        if has_above {
            let above = &plane.data[at - stride..];
            // small blocks can use the pixels further right
            let want = if n == 4 && has_right { 8 } else { n };
            let have = want.min(width - x);
            e.above[1..][..have].copy_from_slice(&above[..have]);
            e.above[1 + have..][..2 * n - have].fill(above[have - 1]);
            e.above[0] = if has_left {
                plane.data[at - stride - 1]
            } else {
                129
            };
        }
        if has_left {
            let have = n.min(height - y);
            for (i, l) in e.left[..n].iter_mut().enumerate() {
                *l = plane.data[at - 1 + i.min(have - 1) * stride];
            }
        }
        intra::predict(size, mode, &e, &mut plane.data[at..], stride);
    }

    /// Predict a block from earlier pictures.
    fn predict(&mut self, b: &At) -> Result<()> {
        let c = &b.cell;
        for (i, &r) in c.refs.iter().enumerate().filter(|(_, &r)| r > 0) {
            let r = &self.s.refs[r as usize - 1];
            let scale = r.scale.ok_or(Error::Invalid("VP9 reference size"))?;
            for p in 0..3 {
                let (sx, sy) = shifts(self.w.frame.subsample, p);
                let to = &mut self.w.frame.planes[p];
                let from = &r.frame.planes[p];
                let all = Block {
                    x: ((b.col * 8) >> sx) as isize,
                    y: ((b.row * 8) >> sy) as isize,
                    w: (b.w * 8) >> sx,
                    h: (b.h * 8) >> sy,
                };
                let mut one = |x: usize, y: usize, w: usize, h: usize, mv: Mv| {
                    let part = Block {
                        x: all.x + x as isize,
                        y: all.y + y as isize,
                        w,
                        h,
                    };
                    let m = Motion {
                        mv,
                        scale,
                        filters: &t::FILTERS[c.filter as usize & 3],
                        average: i > 0,
                    };
                    m.predict(self.s, b, (sx, sy), &all, part, from, to);
                };
                if c.size >= SIZE_8X8 {
                    one(0, 0, all.w, all.h, c.mv[0][i]);
                    continue;
                }
                let mut n = 0;
                for y in (0..all.h).step_by(4) {
                    for x in (0..all.w).step_by(4) {
                        let q = |k: usize| c.mv[k & 3][i];
                        // the average of the vectors of a chroma block
                        let mv = match (sx, sy) {
                            (0, 0) => q(n),
                            (0, _) => average(&[q(n), q(n + 2)]),
                            (_, 0) => average(&[q(n), q(n + 1)]),
                            _ => average(&[q(0), q(1), q(2), q(3)]),
                        };
                        one(x, y, 4, 4, mv);
                        n += 1;
                    }
                }
            }
        }
        Ok(())
    }
}

struct Motion<'a> {
    mv: Mv,
    scale: Scale,
    filters: &'a [Filter; 16],
    average: bool,
}

impl Motion<'_> {
    /// Predict `part` of the block that covers `all` of a plane.
    #[allow(clippy::too_many_arguments)]
    fn predict(
        &self,
        s: &Setup,
        b: &At,
        (sx, sy): (u32, u32),
        all: &Block,
        part: Block,
        from: &Plane,
        to: &mut Plane,
    ) {
        let stride = to.stride;
        let dst = &mut to.data[part.y as usize * stride + part.x as usize..];
        // in sixteenths of this plane's pixels
        let x = (self.mv.x as i64) << (1 - sx);
        let y = (self.mv.y as i64) << (1 - sy);
        if self.scale.same() {
            let f = |v: i64| match v & 15 {
                0 => None,
                v => Some(&self.filters[v as usize]),
            };
            let from_block = Block {
                x: part.x + (x >> 4) as isize,
                y: part.y + (y >> 4) as isize,
                ..part
            };
            let predict = if self.average {
                mc::predict::<true>
            } else {
                mc::predict::<false>
            };
            return predict(from, from_block, f(x), f(y), dst, stride);
        }
        let clamp = |v: i64, at: usize, size: usize, cells: usize, n: usize, s: u32| {
            let low = -((at as i64 * 64) << (1 - s)) - ((4 + n as i64) << 4);
            let high = ((cells as i64 - size as i64 - at as i64) * 64) << (1 - s);
            v.max(low).min(high + ((4 + n as i64) << 4) - 16)
        };
        let mv = (
            clamp(x, b.col, b.w, s.cols, all.w, sx),
            clamp(y, b.row, b.h, s.rows, all.h, sy),
        );
        let at = (
            (b.col * 8) as i64 + (part.x - all.x) as i64,
            (b.row * 8) as i64 + (part.y - all.y) as i64,
        );
        let scaled = if self.average {
            inter::scaled::<true>
        } else {
            inter::scaled::<false>
        };
        scaled(from, self.scale, part, at, mv, self.filters, dst, stride);
    }
}

/// The average, rounded away from zero.
fn average(v: &[Mv]) -> Mv {
    let n = v.len() as i32;
    let avg = |sum: i32| ((sum + if sum < 0 { -n / 2 } else { n / 2 }) / n) as i16;
    Mv {
        y: avg(v.iter().map(|v| v.y as i32).sum()),
        x: avg(v.iter().map(|v| v.x as i32).sum()),
    }
}

/// How much smaller plane `p` is, in powers of two.
pub fn shifts(sub: (bool, bool), p: usize) -> (u32, u32) {
    ((p > 0 && sub.0) as u32, (p > 0 && sub.1) as u32)
}

const LAST: i8 = 1;
const GOLDEN: i8 = 2;

/// Whether a block uses the last picture or an older one.
fn first_context(above: &Option<Cell>, left: &Option<Cell>) -> usize {
    let one = |c: &Cell| match (c.inter(), c.compound()) {
        (false, _) => 2,
        (_, false) => 4 * c.has(LAST) as usize,
        _ => 1 + c.has(LAST) as usize,
    };
    match (above, left) {
        (None, None) => 2,
        (Some(c), None) | (None, Some(c)) => one(c),
        (Some(a), Some(l)) => match (a.inter(), l.inter()) {
            (false, false) => 2,
            (false, true) => one(l),
            (true, false) => one(a),
            _ => match (a.compound(), l.compound()) {
                (true, true) => 1 + (a.has(LAST) || l.has(LAST)) as usize,
                (false, false) => 2 * a.has(LAST) as usize + 2 * l.has(LAST) as usize,
                (ac, _) => {
                    let (both, single) = if ac { (a, l) } else { (l, a) };
                    3 * single.has(LAST) as usize + both.has(LAST) as usize
                }
            },
        },
    }
}

/// Which of the two older ones.
fn second_context(above: &Option<Cell>, left: &Option<Cell>) -> usize {
    let golden = |c: &Cell| c.has(GOLDEN) as usize;
    match (above, left) {
        (None, None) => 2,
        (Some(c), None) | (None, Some(c)) => match (c.inter(), c.compound()) {
            (false, _) => 2,
            (_, false) if c.has(LAST) => 2,
            (_, false) => 4 * golden(c),
            _ => 3 * golden(c),
        },
        (Some(a), Some(l)) => match (a.inter(), l.inter()) {
            (false, false) => 2,
            (true, true) => match (a.compound(), l.compound()) {
                (true, true) if a.refs == l.refs => 3 * (golden(a) | golden(l)),
                (true, true) => 2,
                (false, false) => match (a.has(LAST), l.has(LAST)) {
                    (true, true) => 3,
                    (true, false) => 4 * golden(l),
                    (false, true) => 4 * golden(a),
                    _ => 2 * golden(a) + 2 * golden(l),
                },
                (ac, _) => {
                    let (both, single) = if ac { (a, l) } else { (l, a) };
                    match single.refs[0] {
                        GOLDEN => 3 + golden(both),
                        LAST => 1 + 2 * golden(both),
                        _ => golden(both),
                    }
                }
            },
            (ai, _) => {
                let c = if ai { a } else { l };
                match c.compound() {
                    true => 1 + 2 * golden(c),
                    false if c.has(LAST) => 3,
                    false => 4 * golden(c),
                }
            }
        },
    }
}
