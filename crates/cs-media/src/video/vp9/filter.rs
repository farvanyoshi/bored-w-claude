//! The loop filter: smooths the edges of blocks and transforms, more
//! widely the larger the transform.

use super::super::edge::{self, Limits};
use super::super::Frame;
use super::block::{shifts, Cell};

/// How wide to filter an edge.
#[derive(Clone, Copy)]
enum Width {
    Four,
    Eight,
    Sixteen,
}

/// The edges to filter in one row of 8×8 squares, one bit for each.
#[derive(Clone, Copy, Default)]
struct Row {
    sixteen: u8,
    eight: u8,
    four: u8,
    /// Edges in the middle of the squares.
    inner: u8,
}

impl Row {
    fn set(&mut self, w: Width, bit: u8) {
        *match w {
            Width::Four => &mut self.four,
            Width::Eight => &mut self.eight,
            Width::Sixteen => &mut self.sixteen,
        } |= bit;
    }
}

/// The filter's strength at each level.
pub fn limits(sharpness: i32) -> [Limits; 64] {
    std::array::from_fn(|level| {
        let level = level as i16;
        let mut inner = level >> ((sharpness > 0) as i16 + (sharpness > 4) as i16);
        if sharpness > 0 {
            inner = inner.min(9 - sharpness as i16);
        }
        let inner = inner.max(1);
        Limits {
            edge: 2 * (level + 2) + inner,
            inner,
            high: level >> 4,
        }
    })
}

/// Filter the 64×64 square at `(row, col)`, in cells, of plane `p`.
pub fn superblock(
    frame: &mut Frame,
    cells: &[Cell],
    (rows, cols): (usize, usize),
    (row, col): (usize, usize),
    p: usize,
    limits: &[Limits; 64],
) {
    let sub = frame.subsample;
    let (sx, sy) = shifts(sub, p);
    let plane = &mut frame.planes[p];
    let stride = plane.stride;
    let start = ((row * 8) >> sy) * stride + ((col * 8) >> sx);
    let mut across = [Row::default(); 8];
    let mut levels = [[0u8; 8]; 8];
    let mut lines = 0;
    // edges between columns first, noting those between rows
    for r in (0..8.min(rows - row)).step_by(1 << sy) {
        let mut up = Row::default();
        let line = r >> sy;
        lines = line + 1;
        for c in (0..8.min(cols - col)).step_by(1 << sx) {
            let cell = &cells[(row + r) * cols + col + c];
            let square = c >> sx;
            let bit = 1 << square;
            levels[line][square] = cell.level;
            if cell.level == 0 {
                continue;
            }
            let (w, h) = cell.log2_size();
            let skip = cell.skip && cell.inter();
            let inside = |at: usize, log2: u8| at & ((1 << log2) / 2usize).saturating_sub(1) != 0;
            let skip_up = skip && inside(c, w);
            let skip_across = skip && inside(r, h);
            let tx = if p == 0 { cell.tx } else { cell.uv_tx(sub) };
            // chroma squares that are half outside the picture
            let cut_x = sx > 0 && col + c == cols - 1;
            let cut_y = sy > 0 && row + r == rows - 1;
            let edge = |at: usize, cut: bool| match tx {
                2 | 3 if at & ((1 << (tx - 1)) - 1) != 0 => None,
                2 | 3 if cut => Some(Width::Eight),
                2 | 3 => Some(Width::Sixteen),
                0 if at & 3 != 0 => Some(Width::Four),
                _ => Some(Width::Eight),
            };
            if let Some(w) = edge(square, cut_x).filter(|_| !skip_up && col + c > 0) {
                up.set(w, bit);
            }
            if let Some(w) = edge(line, cut_y).filter(|_| !skip_across && row + r > 0) {
                across[line].set(w, bit);
            }
            if !skip && tx == 0 && !cut_x {
                up.inner |= bit;
                if !cut_y {
                    across[line].inner |= bit;
                }
            }
        }
        let start = start + line * 8 * stride;
        filter_row(&mut plane.data, start, 1, stride, up, &levels[line], limits);
    }
    for line in 0..lines {
        let start = start + line * 8 * stride;
        let (row, levels) = (across[line], &levels[line]);
        filter_row(&mut plane.data, start, stride, 1, row, levels, limits);
    }
}

/// Filter the edges of a row of squares. `across` steps over an edge.
fn filter_row(
    b: &mut [u8],
    start: usize,
    across: usize,
    along: usize,
    row: Row,
    levels: &[u8; 8],
    limits: &[Limits; 64],
) {
    let mut left = row.sixteen | row.eight | row.four | row.inner;
    while left != 0 {
        let i = left.trailing_zeros() as usize;
        let bit = 1 << i;
        left &= !bit;
        let at = start + i * 8;
        let l = limits[levels[i] as usize & 63];
        if row.sixteen & bit != 0 {
            edge::filter16(b, at, across, along, l);
        } else if row.eight & bit != 0 {
            edge::filter8(b, at, across, along, l);
        } else if row.four & bit != 0 {
            edge::filter4(b, at, across, along, l);
        }
        if row.inner & bit != 0 {
            edge::filter4(b, at + 4 * across, across, along, l);
        }
    }
}
