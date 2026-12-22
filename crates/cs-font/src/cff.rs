//! Compact Font Format outlines: the `CFF ` and `CFF2` tables and the
//! Type 2 charstring interpreter. Hints are skipped. Cubic curves become
//! runs of quadratics, which is what [`Outline`] holds.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use crate::bytes::Reader;
use crate::ttf::{Outline, Point};
use crate::variation::region_scalars;

/// Operators one glyph may run, subroutines included.
const MAX_OPS: usize = 200_000;
const MAX_POINTS: usize = 100_000;
const MAX_STACK: usize = 513;

/// Where the items of an INDEX lie.
#[derive(Default)]
struct Index(Vec<Range<usize>>);

impl Index {
    /// Read an INDEX; `wide` is CFF2's 32-bit count.
    fn read(r: &mut Reader, wide: bool) -> Option<Index> {
        let count = if wide {
            r.u32()? as usize
        } else {
            r.u16()? as usize
        };
        if count == 0 {
            return Some(Index::default());
        }
        let size = r.u8()? as usize;
        if !(1..=4).contains(&size) {
            return None;
        }
        let offsets = r.take((count + 1).checked_mul(size)?)?;
        let offsets = offsets
            .chunks(size)
            .map(|c| c.iter().fold(0usize, |v, &b| v << 8 | b as usize));
        let base = r.pos.checked_sub(1)?;
        let mut items = Vec::with_capacity(count);
        let mut prev = None;
        for o in offsets {
            if let Some(p) = prev.replace(o) {
                if o < p || base + o > r.data.len() {
                    return None;
                }
                items.push(base + p..base + o);
            }
        }
        r.pos = base + prev?;
        Some(Index(items))
    }

    /// Subroutine `n`, a biased number.
    fn subr<'a>(&self, data: &'a [u8], n: f32) -> Option<&'a [u8]> {
        let bias = match self.0.len() {
            0..=1239 => 107,
            1240..=33899 => 1131,
            _ => 32768,
        };
        let i = usize::try_from(n as i64 + bias).ok()?;
        data.get(self.0.get(i)?.clone())
    }
}

type Dict = HashMap<u16, Vec<f64>>;

/// Parse a DICT; two-byte operators (`12 n`) get the key `0xC00 | n`.
fn dict(data: &[u8]) -> Option<Dict> {
    let mut r = Reader::new(data);
    let mut out = Dict::new();
    let mut args = Vec::new();
    while r.pos < data.len() {
        let b = r.u8()?;
        match b {
            12 => {
                let op = 0xC00 | r.u8()? as u16;
                out.insert(op, std::mem::take(&mut args));
            }
            0..=27 => {
                out.insert(b as u16, std::mem::take(&mut args));
            }
            28 => args.push(r.i16()? as f64),
            29 => args.push(r.u32()? as i32 as f64),
            30 => {
                let mut s = String::new();
                'real: loop {
                    let b = r.u8()?;
                    for n in [b >> 4, b & 15] {
                        match n {
                            0..=9 => s.push((b'0' + n) as char),
                            10 => s.push('.'),
                            11 => s.push('e'),
                            12 => s.push_str("e-"),
                            14 => s.push('-'),
                            _ => break 'real,
                        }
                    }
                }
                args.push(s.parse().unwrap_or(0.0));
            }
            31 | 255 => {}
            _ => args.push(small_int(b, &mut r)? as f64),
        }
    }
    Some(out)
}

/// Operand bytes 32 to 254, the same in DICTs and charstrings.
fn small_int(b: u8, r: &mut Reader) -> Option<i32> {
    let b = b as i32;
    Some(match b {
        32..=246 => b - 139,
        247..=250 => (b - 247) * 256 + r.u8()? as i32 + 108,
        _ => -(b - 251) * 256 - r.u8()? as i32 - 108,
    })
}

const CHARSTRINGS: u16 = 17;
const PRIVATE: u16 = 18;
const SUBRS: u16 = 19;
const VSINDEX: u16 = 22;
const VSTORE: u16 = 24;
const FD_ARRAY: u16 = 0xC00 | 36;
const FD_SELECT: u16 = 0xC00 | 37;

/// What a font DICT's Private DICT says about its glyphs.
#[derive(Default)]
struct Private {
    subrs: Index,
    vsindex: usize,
}

pub(crate) struct Cff {
    data: Arc<[u8]>,
    /// The table within `data`.
    table: Range<usize>,
    wide: bool,
    charstrings: Index,
    global: Index,
    privates: Vec<Private>,
    fd_select: Option<usize>,
    /// Offset of the item variation store (CFF2).
    store: Option<usize>,
}

impl Cff {
    /// Parse the table at `table` of the font file `data`; `wide` for CFF2.
    pub fn parse(data: Arc<[u8]>, table: Range<usize>, wide: bool) -> Option<Cff> {
        let t = data.get(table.clone())?;
        let mut r = Reader::at(t, 2);
        let header = r.u8()? as usize;
        let top;
        if wide {
            let len = r.u16()? as usize;
            r.pos = header;
            top = dict(r.take(len)?)?;
        } else {
            r.pos = header;
            Index::read(&mut r, false)?; // names
            let tops = Index::read(&mut r, false)?;
            top = dict(t.get(tops.0.first()?.clone())?)?;
            Index::read(&mut r, false)?; // strings
        }
        let global = Index::read(&mut r, wide)?;
        let offset = |d: &Dict, k| Some(*d.get(&k)?.last()? as usize);
        let index = |at| Index::read(&mut Reader::at(t, at), wide);
        let private = |d: &Dict| -> Option<Private> {
            let [size, at] = d.get(&PRIVATE)?[..] else {
                return None;
            };
            let at = at as usize;
            let p = dict(Reader::at(t, at).take(size as usize)?)?;
            Some(Private {
                subrs: match offset(&p, SUBRS) {
                    Some(o) => index(at.checked_add(o)?)?,
                    None => Index::default(),
                },
                vsindex: offset(&p, VSINDEX).unwrap_or(0),
            })
        };
        let privates = match offset(&top, FD_ARRAY) {
            Some(at) => index(at)?
                .0
                .into_iter()
                .take(256)
                .map(|f| private(&dict(&t[f])?).or(Some(Private::default())))
                .collect::<Option<Vec<_>>>()?,
            None => vec![private(&top).unwrap_or_default()],
        };
        Some(Cff {
            charstrings: index(offset(&top, CHARSTRINGS)?)?,
            global,
            privates,
            fd_select: offset(&top, FD_SELECT),
            // the store is preceded by its length
            store: offset(&top, VSTORE).map(|o| o.saturating_add(2)),
            wide,
            table,
            data,
        })
    }

    fn table(&self) -> &[u8] {
        &self.data[self.table.clone()]
    }

    /// The Private DICT of a glyph.
    fn private(&self, gid: u16) -> Option<&Private> {
        let fd = match self.fd_select {
            Some(at) => {
                let mut r = Reader::at(self.table(), at);
                match r.u8()? {
                    0 => Reader::at(self.table(), at + 1 + gid as usize).u8()? as usize,
                    3 => {
                        let n = r.u16()?;
                        let mut fd = 0;
                        for _ in 0..n {
                            if r.u16()? > gid {
                                break;
                            }
                            fd = r.u8()? as usize;
                        }
                        fd
                    }
                    _ => return None,
                }
            }
            None => 0,
        };
        self.privates.get(fd)
    }

    /// The outline of a glyph (without its bounds); `tolerance` is how far,
    /// in font units, the quadratics may stray from the cubics.
    pub fn outline(&self, gid: u16, coords: &[f32], tolerance: f32) -> Option<Outline> {
        let private = self.private(gid)?;
        let code = self
            .table()
            .get(self.charstrings.0.get(gid as usize)?.clone())?;
        let mut m = Machine {
            cff: self,
            private,
            coords,
            tolerance,
            stack: Vec::with_capacity(48),
            scalars: None,
            vsindex: private.vsindex,
            hints: 0,
            width_seen: self.wide,
            ops: 0,
            points: 0,
            x: 0.0,
            y: 0.0,
            out: Outline::default(),
        };
        m.run(code, 0)?;
        m.out.contours.retain(|c| c.len() > 1);
        Some(m.out)
    }
}

struct Machine<'a> {
    cff: &'a Cff,
    private: &'a Private,
    coords: &'a [f32],
    tolerance: f32,
    stack: Vec<f32>,
    /// Region scalars of `vsindex`, computed at the first `blend`.
    scalars: Option<Vec<f32>>,
    vsindex: usize,
    hints: usize,
    /// The optional width before the first stack-clearing operator is gone.
    width_seen: bool,
    ops: usize,
    points: usize,
    x: f32,
    y: f32,
    out: Outline,
}

impl Machine<'_> {
    /// Run a charstring; true once `endchar` was met.
    fn run(&mut self, code: &[u8], depth: u32) -> Option<bool> {
        if depth > 10 {
            return None;
        }
        let mut r = Reader::new(code);
        while r.pos < code.len() {
            let b = r.u8()?;
            let value = match b {
                28 => r.i16()? as f32,
                32..=254 => small_int(b, &mut r)? as f32,
                255 => r.u32()? as i32 as f32 / 65536.0,
                _ => {
                    self.ops += 1;
                    if self.ops > MAX_OPS || self.points > MAX_POINTS {
                        return None;
                    }
                    if self.op(b, &mut r, depth)? {
                        return Some(b != 11);
                    }
                    continue;
                }
            };
            if self.stack.len() >= MAX_STACK {
                return None;
            }
            self.stack.push(value);
        }
        Some(false)
    }

    /// Drop the width, if this first stack-clearing operator has one more
    /// operand than it takes.
    fn width(&mut self, has: bool) {
        if !self.width_seen && has {
            self.stack.remove(0);
        }
        self.width_seen = true;
    }

    /// Run one operator; true when the charstring ends here.
    fn op(&mut self, op: u8, r: &mut Reader, depth: u32) -> Option<bool> {
        let n = self.stack.len();
        match op {
            // stem hints
            1 | 3 | 18 | 23 => {
                self.width(n % 2 == 1);
                self.hints += n / 2;
            }
            // hintmask, cntrmask: operands are an implied vstem
            19 | 20 => {
                self.width(n % 2 == 1);
                self.hints += n / 2;
                r.take(self.hints.div_ceil(8))?;
            }
            4 | 21 | 22 => {
                self.width(n > if op == 21 { 2 } else { 1 });
                let (dx, dy) = match (op, &self.stack[..]) {
                    (4, [dy, ..]) => (0.0, *dy),
                    (22, [dx, ..]) => (*dx, 0.0),
                    (_, [dx, dy, ..]) => (*dx, *dy),
                    _ => return None,
                };
                self.x += dx;
                self.y += dy;
                self.out.contours.push(Vec::new());
                self.push(self.x, self.y, true);
            }
            10 | 29 => {
                let i = self.stack.pop()?;
                let (index, data) = if op == 10 {
                    (&self.private.subrs, self.cff.table())
                } else {
                    (&self.cff.global, self.cff.table())
                };
                return self.run(index.subr(data, i)?, depth + 1);
            }
            11 => return Some(true),
            14 => {
                self.width(n == 1 || n == 5);
                return Some(true);
            }
            15 => {
                self.vsindex = self.stack.pop()? as usize;
                self.scalars = None;
            }
            16 => {
                self.blend()?;
                return Some(false); // keeps the stack
            }
            _ => self.draw(op, r)?,
        }
        self.stack.clear();
        Some(false)
    }

    /// CFF2 `blend`: n default values, then n sets of region deltas, n.
    fn blend(&mut self) -> Option<()> {
        let n = self.stack.pop()? as usize;
        if self.scalars.is_none() {
            let store = self.cff.table().get(self.cff.store?..)?;
            let coords = self.coords;
            self.scalars = Some(if coords.is_empty() {
                // the default instance: only the number of regions matters
                let data = Reader::at(store, 8 + 4 * self.vsindex).u32()? as usize;
                vec![0.0; Reader::at(store, data + 4).u16()? as usize]
            } else {
                region_scalars(store, self.vsindex, coords)?
            });
        }
        let scalars = self.scalars.as_ref()?;
        let k = scalars.len();
        let base = self.stack.len().checked_sub(n.checked_mul(k + 1)?)?;
        for i in 0..n {
            let deltas = &self.stack[base + n + i * k..][..k];
            let d: f32 = deltas.iter().zip(scalars).map(|(d, s)| d * s).sum();
            self.stack[base + i] += d;
        }
        self.stack.truncate(base + n);
        Some(())
    }

    fn draw(&mut self, op: u8, r: &mut Reader) -> Option<()> {
        let s = std::mem::take(&mut self.stack);
        match op {
            5 => self.lines(&s),
            // lines alternating between horizontal and vertical
            6 | 7 => {
                for (i, &d) in s.iter().enumerate() {
                    if (i % 2 == 0) == (op == 6) {
                        self.line(d, 0.0);
                    } else {
                        self.line(0.0, d);
                    }
                }
            }
            8 => self.curves(&s),
            // curves, then a line
            24 if s.len() >= 2 => {
                let (curves, line) = s.split_at(s.len() - 2);
                self.curves(curves);
                self.lines(line);
            }
            // lines, then a curve
            25 if s.len() >= 6 => {
                let (lines, curve) = s.split_at(s.len() - 6);
                self.lines(lines);
                self.curves(curve);
            }
            // vvcurveto, hhcurveto: curves that start and end along one axis
            26 | 27 => {
                let (mut side, rest) = if s.len() % 4 == 1 {
                    (s[0], &s[1..])
                } else {
                    (0.0, &s[..])
                };
                for c in rest.chunks_exact(4) {
                    if op == 26 {
                        self.curve([side, c[0], c[1], c[2], 0.0, c[3]]);
                    } else {
                        self.curve([c[0], side, c[1], c[2], c[3], 0.0]);
                    }
                    side = 0.0;
                }
            }
            // vhcurveto, hvcurveto: curves that turn from one axis to the other
            30 | 31 => {
                let mut horizontal = op == 31;
                let count = s.len() / 4;
                for (i, c) in s.chunks_exact(4).enumerate() {
                    // a fifth operand on the last curve bends its end
                    let last = if i + 1 == count && s.len() % 4 == 1 {
                        s[s.len() - 1]
                    } else {
                        0.0
                    };
                    if horizontal {
                        self.curve([c[0], 0.0, c[1], c[2], last, c[3]]);
                    } else {
                        self.curve([0.0, c[0], c[1], c[2], c[3], last]);
                    }
                    horizontal = !horizontal;
                }
            }
            12 => match (r.u8()?, &s[..]) {
                (34, &[x1, x2, y2, x3, x4, x5, x6, ..]) => {
                    self.curve([x1, 0.0, x2, y2, x3, 0.0]);
                    self.curve([x4, 0.0, x5, -y2, x6, 0.0]);
                }
                (35, c) if c.len() >= 12 => self.curves(&c[..12]),
                (36, &[x1, y1, x2, y2, x3, x4, x5, y5, x6, ..]) => {
                    self.curve([x1, y1, x2, y2, x3, 0.0]);
                    self.curve([x4, 0.0, x5, y5, x6, -(y1 + y2 + y5)]);
                }
                (37, c) if c.len() >= 11 => {
                    let sum = |k: usize| -> f32 { (0..5).map(|i| c[2 * i + k]).sum() };
                    let (dx, dy) = (sum(0), sum(1));
                    self.curves(&c[..6]);
                    let (x6, y6) = if dx.abs() > dy.abs() {
                        (c[10], -dy)
                    } else {
                        (-dx, c[10])
                    };
                    self.curve([c[6], c[7], c[8], c[9], x6, y6]);
                }
                // arithmetic and storage operators, deprecated and unused
                _ => {}
            },
            _ => {}
        }
        Some(())
    }

    fn push(&mut self, x: f32, y: f32, on: bool) {
        self.points += 1;
        if let Some(c) = self.out.contours.last_mut() {
            c.push(Point { x, y, on });
        }
    }

    fn line(&mut self, dx: f32, dy: f32) {
        self.x += dx;
        self.y += dy;
        self.push(self.x, self.y, true);
    }

    fn lines(&mut self, s: &[f32]) {
        for d in s.chunks_exact(2) {
            self.line(d[0], d[1]);
        }
    }

    fn curves(&mut self, s: &[f32]) {
        for c in s.chunks_exact(6) {
            self.curve([c[0], c[1], c[2], c[3], c[4], c[5]]);
        }
    }

    /// A cubic given by the steps between its points, as quadratics.
    fn curve(&mut self, d: [f32; 6]) {
        let p0 = (self.x, self.y);
        let p1 = (p0.0 + d[0], p0.1 + d[1]);
        let p2 = (p1.0 + d[2], p1.1 + d[3]);
        let p3 = (p2.0 + d[4], p2.1 + d[5]);
        // one quadratic is off by at most |p3 - 3 p2 + 3 p1 - p0| * sqrt(3) / 36,
        // and splitting in n divides that by n^3
        let ex = p3.0 - 3.0 * (p2.0 - p1.0) - p0.0;
        let ey = p3.1 - 3.0 * (p2.1 - p1.1) - p0.1;
        let error = ex.hypot(ey) * 0.048_112_5;
        let n = (error / self.tolerance).cbrt().ceil().clamp(1.0, 32.0);
        let at = |t: f32| {
            let u = 1.0 - t;
            let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            (
                a * p0.0 + b * p1.0 + c * p2.0 + d * p3.0,
                a * p0.1 + b * p1.1 + c * p2.1 + d * p3.1,
            )
        };
        let slope = |t: f32| {
            let u = 1.0 - t;
            let (a, b, c) = (3.0 * u * u, 6.0 * u * t, 3.0 * t * t);
            (
                a * (p1.0 - p0.0) + b * (p2.0 - p1.0) + c * (p3.0 - p2.0),
                a * (p1.1 - p0.1) + b * (p2.1 - p1.1) + c * (p3.1 - p2.1),
            )
        };
        let mut from = p0;
        for i in 0..n as usize {
            let (t0, t1) = (i as f32 / n, (i + 1) as f32 / n);
            let to = if t1 >= 1.0 { p3 } else { at(t1) };
            // the control point halfway between what the two ends ask for
            let (s0, s1, h) = (slope(t0), slope(t1), (t1 - t0) / 4.0);
            let cx = (from.0 + to.0) / 2.0 + (s0.0 - s1.0) * h;
            let cy = (from.1 + to.1) / 2.0 + (s0.1 - s1.1) * h;
            self.push(cx, cy, false);
            self.push(to.0, to.1, true);
            from = to;
        }
        (self.x, self.y) = p3;
    }
}
