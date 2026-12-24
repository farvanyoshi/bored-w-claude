//! The loop filter (section 7.14 of the specification): it smooths the edges
//! between blocks.

use super::block::{GLOBAL, GLOBAL_GLOBAL, NEAREST};
use super::header::{Frame, SEG_LF};
use super::size::{high, tx_high, tx_wide, wide};
use super::{Block, Info, Pic};
use std::ops::Range;

/// How strong the filter is.
#[derive(Clone, Copy)]
struct Strength {
    limit: i16,
    /// Across the edge itself.
    edge: i16,
    /// More than this is a real edge, to be kept.
    high: i16,
}

struct Levels<'a> {
    h: &'a Frame,
    /// Without a delta: by segment, reference, kind of mode and direction.
    known: Vec<u8>,
    strengths: Vec<Strength>,
}

impl Levels<'_> {
    fn new(h: &Frame, depth: u32) -> Levels<'_> {
        let scale = depth - 8;
        let shift = match h.lf_sharp {
            0 => 0,
            1..=4 => 1,
            _ => 2,
        };
        let strength = |level: i16| {
            let mut limit = level >> shift;
            if h.lf_sharp > 0 {
                limit = limit.min(9 - h.lf_sharp as i16);
            }
            let limit = limit.max(1);
            Strength {
                limit: limit << scale,
                edge: (2 * (level + 2) + limit) << scale,
                high: (level >> 4) << scale,
            }
        };
        let mut l = Levels {
            h,
            known: Vec::new(),
            strengths: (0..64).map(strength).collect(),
        };
        let all = (0..8 * 8 * 2 * 4).map(|i| l.level(i >> 6, i >> 3 & 7, i >> 2 & 1, i & 3, 0));
        l.known = all.collect();
        l
    }

    fn level(&self, segment: usize, r: usize, moved: usize, i: usize, delta: i8) -> u8 {
        let h = self.h;
        let mut level = (delta as i32 + h.lf_level[i] as i32).clamp(0, 63);
        if h.seg.enabled {
            if let Some(d) = h.seg.features[segment][SEG_LF + i] {
                level = (level + d as i32).clamp(0, 63);
            }
        }
        if h.lf_delta_on {
            let shift = level >> 5;
            let mut d = h.lf_deltas.refs[r] as i32;
            if r > 0 {
                d += h.lf_deltas.modes[moved] as i32;
            }
            level = (level + (d << shift)).clamp(0, 63);
        }
        level as u8
    }

    fn of(&self, b: &Block, i: usize) -> u8 {
        let segment = b.segment as usize & 7;
        let r = b.refs[0].max(0) as usize & 7;
        let moved = b.mode >= NEAREST && b.mode != GLOBAL && b.mode != GLOBAL_GLOBAL;
        if let Some((_, multi)) = self.h.delta_lf {
            let delta = b.delta_lf[if multi { i } else { 0 }];
            return self.level(segment, r, moved as usize, i, delta);
        }
        self.known[segment << 6 | r << 3 | (moved as usize) << 2 | i]
    }
}

pub fn picture(pic: &mut Pic, h: &Frame, info: &Info) {
    if h.lf_level[0] == 0 && h.lf_level[1] == 0 {
        return;
    }
    let levels = Levels::new(h, pic.depth);
    let planes = if pic.mono { 1 } else { 3 };
    let used = |i: usize| i == 0 || h.lf_level[1 + i] != 0;
    for down in [false, true] {
        // rows of 64 pixels; different edges never change the same pixels
        let mut parts = Vec::new();
        for (i, p) in pic.planes[..planes]
            .iter_mut()
            .enumerate()
            .filter(|p| used(p.0))
        {
            let sub = if i > 0 { pic.sub } else { (false, false) };
            let bands = p.data.chunks_mut((p.stride * 64) >> sub.1 as u32);
            parts.extend(bands.enumerate().map(|(y, data)| Band {
                h,
                info,
                levels: &levels,
                depth: pic.depth,
                plane: i,
                sub: (sub.0 as usize, sub.1 as usize),
                stride: p.stride,
                first: y * 16,
                data,
            }));
        }
        super::share(pic.width * pic.height, parts.into_iter(), |mut b: Band| {
            let rows = b.first + down as usize..b.first + 16;
            b.run(down, rows);
        });
        // the edges between the rows of 64 pixels
        for (i, p) in pic.planes[..planes]
            .iter_mut()
            .enumerate()
            .filter(|p| used(p.0))
        {
            let sub = if i > 0 { pic.sub } else { (false, false) };
            let mut b = Band {
                h,
                info,
                levels: &levels,
                depth: pic.depth,
                plane: i,
                sub: (sub.0 as usize, sub.1 as usize),
                stride: p.stride,
                first: 0,
                data: &mut p.data,
            };
            for r in (16..h.mi_rows).step_by(16).filter(|_| down) {
                b.run(true, r..r + 1);
            }
        }
    }
}

/// Some rows of a plane.
struct Band<'a> {
    h: &'a Frame,
    info: &'a Info,
    levels: &'a Levels<'a>,
    depth: u32,
    plane: usize,
    sub: (usize, usize),
    stride: usize,
    /// The first row, in units of 4 pixels of brightness.
    first: usize,
    data: &'a mut [u16],
}

impl Band<'_> {
    /// Filter the edges in one direction.
    fn run(&mut self, down: bool, rows: Range<usize>) {
        let &mut Band {
            h,
            info,
            levels,
            depth,
            plane,
            sub: (sx, sy),
            stride,
            first,
            ref mut data,
        } = self;
        let which = match plane {
            0 => down as usize,
            _ => plane + 1,
        };
        let tx_at = |r: usize, c: usize, b: &Block| match plane {
            0 => info.tx[r * info.cols + c],
            _ => b.tx_uv,
        };
        let most = if plane == 0 { 2 } else { 1 };
        // (what is right of or below the picture is not filtered)
        let rows = rows.start..rows.end.min(h.mi_rows).min(h.height.div_ceil(4));
        let cols = 0..h.mi_cols.min(h.width.div_ceil(4));
        let (step, along) = if down { (stride, 1) } else { (1, stride) };
        let (edges, lines) = if down { (rows, cols) } else { (cols, rows) };
        let (edge_sub, line_sub) = if down { (sy, sx) } else { (sx, sy) };
        // the filter for 4 pixels: how many taps, and how strong; 0: none
        let filter = |edge: usize, line: usize| -> (u8, u8) {
            let (r, c) = if down { (edge, line) } else { (line, edge) };
            let (row, col) = (r | sy, c | sx);
            let b = info.at(row, col);
            let tx = tx_at(row, col, b);
            let len = |tx: u8| if down { tx_high(tx) } else { tx_wide(tx) };
            let at = edge >> edge_sub;
            if at & ((1 << len(tx)) - 1) != 0 {
                return (0, 0);
            }
            let block = if down { high(b.size) } else { wide(b.size) };
            let block = (1usize << block >> edge_sub).max(1);
            if at & (block - 1) != 0 && b.skip && b.refs[0] > 0 {
                return (0, 0);
            }
            let (prev_row, prev_col) = match down {
                false => (row, col - (1 << sx)),
                true => (row - (1 << sy), col),
            };
            let prev = info.at(prev_row, prev_col);
            let mut level = levels.of(b, which);
            if level == 0 {
                level = levels.of(prev, which);
            }
            if level == 0 {
                return (0, 0);
            }
            let size = len(tx).min(len(tx_at(prev_row, prev_col, prev))).min(most);
            let taps = match (size, plane) {
                (0, _) => 4,
                (_, 1..) => 6,
                (1, _) => 8,
                _ => 14,
            };
            (taps, level)
        };
        let first = if down { (first, 0) } else { (0, first) };
        for e in edges.filter(|&e| e > 0 && e & edge_sub == 0) {
            let mut rest = lines.clone().step_by(1 << line_sub).peekable();
            while let Some(line) = rest.next() {
                let f = filter(e, line);
                if f.0 == 0 {
                    continue;
                }
                // often the next 4 pixels need the same
                let two = rest.peek().map(|&next| filter(e, next)) == Some(f);
                if two {
                    rest.next();
                }
                let at = ((e - first.0) >> edge_sub) * 4 * step
                    + ((line - first.1) >> line_sub) * 4 * along;
                let data = &mut data[at - f.0 as usize / 2 * step..];
                let s = levels.strengths[f.1 as usize & 63];
                match (f.0, two) {
                    (4, _) => edge::<4>(data, step, along, two, s, depth),
                    (6, _) => edge::<6>(data, step, along, two, s, depth),
                    (8, _) => edge::<8>(data, step, along, two, s, depth),
                    _ => edge::<14>(data, step, along, two, s, depth),
                }
            }
        }
    }
}

/// Eight pixels along an edge.
type V = [i16; 8];

#[inline(always)]
fn v(f: impl Fn(usize) -> i16) -> V {
    std::array::from_fn(f)
}

/// How far two are apart.
#[inline(always)]
fn off(a: V, b: V) -> V {
    v(|i| (a[i] - b[i]).max(b[i] - a[i]))
}

#[inline(always)]
fn max(a: V, b: V) -> V {
    v(|i| a[i].max(b[i]))
}

/// -1 where it is so, 0 where it is not.
#[inline(always)]
fn at_most(a: V, limit: i16) -> V {
    v(|i| -((a[i] <= limit) as i16))
}

#[inline(always)]
fn and(a: V, b: V) -> V {
    v(|i| a[i] & b[i])
}

#[inline(always)]
fn any(a: V) -> bool {
    a.iter().fold(0, |all, a| all | a) != 0
}

/// Filter `N` pixels across an edge, in eight lines or only four.
#[inline(always)]
fn edge<const N: usize>(
    data: &mut [u16],
    step: usize,
    along: usize,
    two: bool,
    s: Strength,
    depth: u32,
) {
    let lines = if two { 8 } else { 4 };
    let data = &mut data[..(N - 1) * step + (lines - 1) * along + 1];
    let mid = N / 2;
    let mut px = [[0i16; 8]; N];
    if along == 1 {
        for (k, px) in px.iter_mut().enumerate() {
            let row = &data[k * step..][..lines];
            for (px, &v) in px.iter_mut().zip(row) {
                *px = v as i16;
            }
        }
    } else {
        for i in 0..lines {
            let line = &data[i * along..][..N];
            for (px, &v) in px.iter_mut().zip(line) {
                px[i] = v as i16;
            }
        }
    }
    let (p1, p0, q0, q1) = (px[mid - 2], px[mid - 1], px[mid], px[mid + 1]);
    let (over, beside) = (off(p0, q0), off(p1, q1));
    let across = v(|i| over[i] * 2 + beside[i] / 2);
    // how far pixels are from the next one, how far from the edge
    let step_at = |k: usize| {
        max(
            off(px[mid - 1 - k], px[mid - k]),
            off(px[mid + k], px[mid + k - 1]),
        )
    };
    let far = |k: usize| max(off(px[mid - 1 - k], p0), off(px[mid + k], q0));
    let first = step_at(1);
    let checked = match N {
        4 => 2,
        6 => 3,
        _ => 4,
    };
    let mut most = first;
    for k in 2..checked {
        most = max(most, step_at(k));
    }
    let mut mask = and(at_most(across, s.edge), at_most(most, s.limit));
    if !two {
        mask[4..].fill(0);
    }
    if !any(mask) {
        return;
    }
    let mut out = px;
    let one = 1 << (depth - 8);
    let mut flat = [0; 8];
    if N > 4 {
        let farthest = (2..checked).fold(far(1), |m, k| max(m, far(k)));
        flat = and(at_most(farthest, one), mask);
    }
    if flat != mask {
        let half = 128 << (depth - 8);
        let clamp = |v: i16| v.max(-half).min(half - 1);
        let still = at_most(first, s.high);
        let base = v(|i| {
            let base = clamp(p1[i] - q1[i]) & !still[i];
            clamp(base + 3 * (q0[i] - p0[i]))
        });
        let f1 = v(|i| (clamp(base[i] + 4) >> 3) & mask[i]);
        let f2 = v(|i| (clamp(base[i] + 3) >> 3) & mask[i]);
        let f = v(|i| ((f1[i] + 1) >> 1) & still[i]);
        // (what is not to change has a change of 0)
        let put = |a: V, d: V| v(|i| clamp(a[i] - half + d[i]) + half);
        let f1_back = v(|i| -f1[i]);
        let f_back = v(|i| -f[i]);
        out[mid] = put(q0, f1_back);
        out[mid - 1] = put(p0, f2);
        out[mid + 1] = put(q1, f_back);
        out[mid - 2] = put(p1, f);
    }
    if N > 4 && any(flat) {
        match N {
            6 => smooth::<2>(&px, true, 3, &mut out, flat),
            _ => smooth::<3>(&px[mid - 4..], false, 3, &mut out[mid - 4..], flat),
        }
        if N == 14 {
            let farthest = (5..7).fold(far(4), |m, k| max(m, far(k)));
            let flat = and(at_most(farthest, one), flat);
            if any(flat) {
                smooth::<6>(&px, true, 4, &mut out, flat);
            }
        }
    }
    if along == 1 {
        for (k, out) in out.iter().enumerate() {
            let row = &mut data[k * step..][..lines];
            for (v, &out) in row.iter_mut().zip(out) {
                *v = out as u16;
            }
        }
    } else {
        for i in 0..lines {
            let line = &mut data[i * along..][..N];
            for (v, out) in line.iter_mut().zip(&out) {
                *v = out[i] as u16;
            }
        }
    }
}

/// Averages of `2 * R + 1` pixels around each of `2 * R`, the outermost
/// repeated. The one in the middle counts twice, or the three.
#[inline(always)]
fn smooth<const R: usize>(px: &[V], three: bool, bits: u32, out: &mut [V], mask: V) {
    let r = R as i32;
    let at = |i: i32| px[i.clamp(0, 2 * r + 1) as usize];
    let add = |a: V, b: V| v(|i| a[i] + b[i]);
    // the sum of those around one, then of those around the next
    let mut sum = (-r..=r).fold([1 << bits >> 1; 8], |s, j| add(s, at(1 + j)));
    for i in 1..=2 * r {
        let mut all = add(sum, at(i));
        if three {
            all = add(all, add(at(i - 1), at(i + 1)));
        }
        let to = &mut out[i as usize];
        *to = v(|k| ((all[k] >> bits) & mask[k]) | (to[k] & !mask[k]));
        let (next, last) = (at(i + 1 + r), at(i - r));
        sum = v(|k| sum[k] + next[k] - last[k]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STRONG: Strength = Strength {
        limit: 10,
        edge: 60,
        high: 2,
    };

    /// Four lines that are the same.
    fn filter<const N: usize>(line: [u16; N]) -> [u16; N] {
        let mut data = line.repeat(4);
        edge::<N>(&mut data, 1, N, false, STRONG, 8);
        data[3 * N..].try_into().expect("a line")
    }

    #[test]
    fn small_steps_become_ramps() {
        let line = filter::<14>(std::array::from_fn(|i| 100 + (i > 6) as u16));
        assert!(line.windows(2).all(|w| w[0] <= w[1]));
        let line = filter([100, 100, 100, 108, 108, 108]);
        assert_eq!(line, [100, 101, 103, 105, 107, 108]);
        // not flat: only the two next to the edge change
        let line = filter([100, 100, 104, 112, 116, 116]);
        assert_eq!(line, [100, 100, 105, 111, 116, 116]);
    }

    #[test]
    fn real_edges_stay() {
        let line = [10, 10, 10, 10, 200, 200, 200, 200];
        assert_eq!(filter::<8>(line), line);
    }
}
