//! Vorbis I. Floor type 0, which no encoder has used since 2002, is not
//! supported.

use super::mdct::Imdct;
use super::{remix, Decoder};
use crate::util::{BitsLsb, Bytes};
use crate::{Error, Result};
use cs_mem::LeanSort;

const BAD: Error = Error::Invalid("Vorbis headers");
/// Most scalars all codebooks may expand to.
const MAX_LOOKUP: usize = 4 << 20;

/// The three header packets as one blob, laced like Matroska's
/// `CodecPrivate`.
pub(crate) fn pack_headers(id: &[u8], comment: &[u8], setup: &[u8]) -> Vec<u8> {
    let _ = comment;
    let mut v = vec![2];
    for n in [id.len(), 0] {
        v.extend(std::iter::repeat_n(255, n / 255));
        v.push((n % 255) as u8);
    }
    v.extend_from_slice(id);
    v.extend_from_slice(setup);
    v
}

fn unpack_headers(d: &[u8]) -> Result<(&[u8], &[u8])> {
    let mut b = Bytes::new(d);
    if b.u8()? != 2 {
        return Err(BAD);
    }
    let mut sizes = [0usize; 2];
    for s in &mut sizes {
        loop {
            let x = b.u8()?;
            *s += x as usize;
            if x < 255 {
                break;
            }
        }
    }
    let id = b.take(sizes[0])?;
    b.skip(sizes[1])?;
    Ok((id, b.data))
}

/// Direct table size, in bits.
const FAST: u32 = 10;

#[derive(Default)]
struct Codebook {
    dims: usize,
    /// (entry, length), by the next `FAST` bits; length 0: longer code.
    fast: Vec<(u32, u8)>,
    /// (left-aligned code, length, entry), sorted.
    codes: Vec<(u32, u8, u32)>,
    /// `dims` values per entry; empty: scalar book.
    values: Vec<f32>,
}

impl Codebook {
    fn parse(b: &mut BitsLsb, budget: &mut usize) -> Result<Codebook> {
        if b.get(24) != 0x564342 {
            return Err(BAD);
        }
        let dims = b.get(16) as usize;
        let entries = b.get(24) as usize;
        if dims == 0 || entries == 0 || entries > 1 << 20 {
            return Err(BAD);
        }
        let mut lengths = vec![0u8; entries];
        if b.flag() {
            let mut len = b.get(5) + 1;
            let mut at = 0;
            while at < entries {
                let n = b.get(32 - ((entries - at) as u32).leading_zeros()) as usize;
                if n > entries - at || len > 32 {
                    return Err(BAD);
                }
                lengths[at..at + n].fill(len as u8);
                at += n;
                len += 1;
            }
        } else {
            let sparse = b.flag();
            for l in &mut lengths {
                if !sparse || b.flag() {
                    *l = b.get(5) as u8 + 1;
                }
            }
            if b.overrun() {
                return Err(Error::Eof);
            }
        }
        let mut book = Codebook {
            dims,
            ..Default::default()
        };
        book.assign(&lengths)?;
        match b.get(4) {
            0 => {}
            kind @ (1 | 2) => {
                let min = float32(b.get(32));
                let delta = float32(b.get(32));
                let bits = b.get(4) + 1;
                let sequence = b.flag();
                let count = if kind == 1 {
                    // the largest n with n^dims <= entries
                    let mut n = (entries as f64).powf(1.0 / dims as f64) as usize + 1;
                    while (n as f64).powi(dims.min(1000) as i32) > entries as f64 + 0.5 {
                        n -= 1;
                    }
                    n.max(1)
                } else {
                    entries.saturating_mul(dims)
                };
                let total = entries.saturating_mul(dims);
                *budget = budget.checked_sub(total).ok_or(BAD)?;
                let mult: Vec<f32> = (0..count).map(|_| b.get(bits) as f32).collect();
                if b.overrun() {
                    return Err(Error::Eof);
                }
                book.values.reserve_exact(total);
                for e in 0..entries {
                    let mut last = 0.0;
                    let mut div = 1usize;
                    for d in 0..dims {
                        let i = if kind == 1 {
                            let i = e / div % count;
                            div = div.saturating_mul(count);
                            i
                        } else {
                            e * dims + d
                        };
                        let v = mult[i] * delta + min + last;
                        if sequence {
                            last = v;
                        }
                        book.values.push(v);
                    }
                }
            }
            _ => return Err(BAD),
        }
        Ok(book)
    }

    /// Give every entry its code word: the lowest free one of its length.
    fn assign(&mut self, lengths: &[u8]) -> Result<()> {
        let used = lengths.iter().filter(|&&l| l > 0).count();
        // free[l]: a free node at depth l, left-aligned; 0 is none
        let mut free = [0u32; 33];
        let mut first = true;
        for (e, &l) in lengths.iter().enumerate() {
            if l == 0 {
                continue;
            }
            let l = l as usize;
            let code;
            if first {
                first = false;
                code = 0;
                for (i, f) in free.iter_mut().enumerate().take(l + 1).skip(1) {
                    *f = 1 << (32 - i);
                }
            } else {
                let Some(z) = (1..=l).rev().find(|&z| free[z] != 0) else {
                    return Err(Error::Invalid("Vorbis codebook"));
                };
                code = free[z];
                free[z] = 0;
                for i in z + 1..=l {
                    free[i] = code + (1 << (32 - i));
                }
            }
            // a book with one entry reads one bit, whichever it is
            self.codes
                .push((code, if used == 1 { 1 } else { l as u8 }, e as u32));
        }
        self.codes.sort_unstable();
        self.fast = vec![(0, 0); 1 << FAST];
        for &(code, l, e) in &self.codes {
            if l as u32 <= FAST {
                let base = code.reverse_bits() as usize;
                for i in (base..1 << FAST).step_by(1 << l) {
                    self.fast[i] = (e, l);
                }
            }
        }
        if used == 1 {
            self.fast.fill((self.codes[0].2, 1));
        }
        Ok(())
    }

    fn scalar(&self, b: &mut BitsLsb) -> Option<usize> {
        let bits = b.peek32();
        let (e, l) = self.fast[bits as usize & ((1 << FAST) - 1)];
        let (e, l) = if l > 0 {
            (e, l)
        } else {
            let key = bits.reverse_bits();
            let i = self.codes.partition_point(|c| c.0 <= key).checked_sub(1)?;
            let (code, l, e) = self.codes[i];
            if l < 32 && (key ^ code) >> (32 - l) != 0 {
                return None;
            }
            (e, l)
        };
        b.skip(l as u32);
        (!b.overrun()).then_some(e as usize)
    }

    fn vector(&self, b: &mut BitsLsb) -> Option<&[f32]> {
        let e = self.scalar(b)?;
        self.values.get(e * self.dims..(e + 1) * self.dims)
    }
}

fn float32(x: u32) -> f32 {
    let mantissa = (x & 0x1f_ffff) as f64;
    let exp = (x >> 21 & 0x3ff) as i32;
    let v = mantissa * 2f64.powi(exp - 788);
    (if x >> 31 != 0 { -v } else { v }) as f32
}

struct Floor {
    /// Class of each partition.
    partitions: Vec<usize>,
    classes: Vec<Class>,
    multiplier: usize,
    /// Position of every point, and the points in order of position.
    xs: Vec<u32>,
    order: Vec<usize>,
    /// Neighbours below and above among the points before it.
    around: Vec<(usize, usize)>,
}

#[derive(Default, Clone)]
struct Class {
    dims: usize,
    sub: u32,
    master: usize,
    /// -1: none
    books: Vec<i32>,
}

impl Floor {
    fn parse(b: &mut BitsLsb, books: usize) -> Result<Floor> {
        match b.get(16) {
            1 => {}
            0 => return Err(Error::Unsupported("Vorbis floor 0".into())),
            _ => return Err(BAD),
        }
        let n = b.get(5) as usize;
        let partitions: Vec<usize> = (0..n).map(|_| b.get(4) as usize).collect();
        let count = partitions.iter().max().map_or(0, |m| m + 1);
        let mut classes = Vec::new();
        for _ in 0..count {
            let mut c = Class {
                dims: b.get(3) as usize + 1,
                sub: b.get(2),
                ..Default::default()
            };
            if c.sub > 0 {
                c.master = b.get(8) as usize;
                if c.master >= books {
                    return Err(BAD);
                }
            }
            for _ in 0..1 << c.sub {
                let i = b.get(8) as i32 - 1;
                if i >= books as i32 {
                    return Err(BAD);
                }
                c.books.push(i);
            }
            classes.push(c);
        }
        let multiplier = b.get(2) as usize + 1;
        let range_bits = b.get(4);
        let mut xs = vec![0, 1 << range_bits];
        for &p in &partitions {
            for _ in 0..classes[p].dims {
                xs.push(b.get(range_bits));
            }
        }
        if xs.len() > 65 {
            return Err(BAD);
        }
        let mut order: Vec<usize> = (0..xs.len()).collect();
        order.lean_sort_by_key(|&i| xs[i]);
        if order.windows(2).any(|w| xs[w[0]] == xs[w[1]]) {
            return Err(BAD);
        }
        let around = (0..xs.len())
            .map(|i| {
                let below = (0..i.max(1)).filter(|&j| xs[j] < xs[i]);
                let above = (0..i.max(2)).filter(|&j| xs[j] > xs[i]);
                (
                    below.max_by_key(|&j| xs[j]).unwrap_or(0),
                    above.min_by_key(|&j| xs[j]).unwrap_or(1),
                )
            })
            .collect();
        Ok(Floor {
            partitions,
            classes,
            multiplier,
            xs,
            order,
            around,
        })
    }

    /// The curve's points, or `None` for a silent channel.
    fn read(&self, b: &mut BitsLsb, books: &[Codebook]) -> Option<Vec<i32>> {
        if !b.flag() {
            return None;
        }
        let range = [256, 128, 86, 64][self.multiplier - 1];
        let bits = 32 - (range as u32 - 1).leading_zeros();
        let mut y = vec![b.get(bits) as i32, b.get(bits) as i32];
        for &p in &self.partitions {
            let c = &self.classes[p];
            let mut select = 0;
            if c.sub > 0 {
                select = books[c.master].scalar(b)?;
            }
            for _ in 0..c.dims {
                let book = c.books[select & ((1 << c.sub) - 1)];
                select >>= c.sub;
                y.push(if book >= 0 {
                    books[book as usize].scalar(b)? as i32
                } else {
                    0
                });
            }
        }
        // differences to the line between the neighbours; -1: not used
        let mut used = vec![true; y.len()];
        for i in 2..y.len() {
            let (lo, hi) = self.around[i];
            let predicted = line(
                self.xs[lo] as i32,
                y[lo],
                self.xs[hi] as i32,
                y[hi],
                self.xs[i] as i32,
            );
            let v = y[i];
            let high = range - predicted;
            let low = predicted;
            let room = 2 * high.min(low);
            if v != 0 {
                used[lo] = true;
                used[hi] = true;
                y[i] = if v >= room {
                    if high > low {
                        v - low + predicted
                    } else {
                        predicted - v + high - 1
                    }
                } else if v & 1 != 0 {
                    predicted - (v + 1) / 2
                } else {
                    predicted + v / 2
                };
                y[i] = y[i].clamp(0, range - 1);
            } else {
                used[i] = false;
                y[i] = predicted;
            }
        }
        for (y, used) in y.iter_mut().zip(used) {
            if !used {
                *y = -1;
            }
        }
        Some(y)
    }

    /// Multiply the curve into the residue.
    fn apply(&self, y: &[i32], out: &mut [f32]) {
        let table = from_db();
        let m = self.multiplier as i32;
        let (mut x0, mut y0) = (0i32, y[0] * m);
        for &i in &self.order[1..] {
            if y[i] < 0 {
                continue;
            }
            let (x1, y1) = (self.xs[i] as i32, y[i] * m);
            let dx = x1 - x0;
            let dy = y1 - y0;
            let base = dy / dx;
            let step = if dy < 0 { base - 1 } else { base + 1 };
            let rem = dy.abs() - base.abs() * dx;
            let (mut v, mut err) = (y0, 0);
            for x in x0..x1.min(out.len() as i32) {
                if x > x0 {
                    err += rem;
                    if err >= dx {
                        err -= dx;
                        v += step;
                    } else {
                        v += base;
                    }
                }
                out[x as usize] *= table[(v & 255) as usize];
            }
            (x0, y0) = (x1, y1);
        }
        if (x0 as usize) < out.len() {
            let k = table[(y0 & 255) as usize];
            for v in &mut out[x0 as usize..] {
                *v *= k;
            }
        }
    }
}

fn line(x0: i32, y0: i32, x1: i32, y1: i32, x: i32) -> i32 {
    let dy = y1 - y0;
    let off = dy.abs() * (x - x0) / (x1 - x0);
    if dy < 0 {
        y0 - off
    } else {
        y0 + off
    }
}

/// `floor1_inverse_dB_table`: 256 steps from -140 dB to 0.
fn from_db() -> &'static [f32; 256] {
    static T: std::sync::OnceLock<[f32; 256]> = std::sync::OnceLock::new();
    T.get_or_init(|| std::array::from_fn(|i| 1.0649863e-7f64.powf((255 - i) as f64 / 255.0) as f32))
}

struct Residue {
    kind: u32,
    begin: usize,
    end: usize,
    part: usize,
    class_book: usize,
    /// Per classification and pass; -1: none.
    books: Vec<[i32; 8]>,
}

impl Residue {
    fn parse(b: &mut BitsLsb, books: &[Codebook]) -> Result<Residue> {
        let kind = b.get(16);
        let begin = b.get(24) as usize;
        let end = b.get(24) as usize;
        let part = b.get(24) as usize + 1;
        let classes = b.get(6) as usize + 1;
        let class_book = b.get(8) as usize;
        if kind > 2 || begin > end || class_book >= books.len() {
            return Err(BAD);
        }
        let cascade: Vec<u32> = (0..classes)
            .map(|_| {
                let low = b.get(3);
                low | if b.flag() { b.get(5) << 3 } else { 0 }
            })
            .collect();
        let mut out = Vec::new();
        for c in cascade {
            let mut row = [-1; 8];
            for (i, r) in row.iter_mut().enumerate() {
                if c >> i & 1 != 0 {
                    *r = b.get(8) as i32;
                    let ok = books
                        .get(*r as usize)
                        .is_some_and(|k| !k.values.is_empty() && part % k.dims == 0);
                    if !ok {
                        return Err(BAD);
                    }
                }
            }
            out.push(row);
        }
        Ok(Residue {
            kind,
            begin,
            end,
            part,
            class_book,
            books: out,
        })
    }

    /// Add the residue to `vectors`; `skip` marks the ones without any.
    fn read(&self, b: &mut BitsLsb, books: &[Codebook], vectors: &mut [&mut [f32]], skip: &[bool]) {
        if skip.iter().all(|&s| s) || vectors.is_empty() {
            return;
        }
        // type 2 is type 1 on one interleaved vector
        let ch = vectors.len();
        let lanes = if self.kind == 2 { 1 } else { ch };
        let size = vectors[0].len() * if self.kind == 2 { ch } else { 1 };
        let begin = self.begin.min(size);
        let end = self.end.min(size);
        let parts = (end - begin) / self.part;
        if parts == 0 {
            return;
        }
        let per = books[self.class_book].dims;
        let mut classes = vec![0usize; lanes * (parts + per)];
        for pass in 0..8 {
            let mut p = 0;
            while p < parts {
                if pass == 0 {
                    for l in 0..lanes {
                        if lanes > 1 && skip[l] {
                            continue;
                        }
                        let Some(mut c) = books[self.class_book].scalar(b) else {
                            return;
                        };
                        for i in (0..per).rev() {
                            classes[l * (parts + per) + p + i] = c % self.books.len();
                            c /= self.books.len();
                        }
                    }
                }
                for q in p..(p + per).min(parts) {
                    for l in 0..lanes {
                        if lanes > 1 && skip[l] {
                            continue;
                        }
                        let book = self.books[classes[l * (parts + per) + q]][pass];
                        if book < 0 {
                            continue;
                        }
                        let book = &books[book as usize];
                        let at = begin + q * self.part;
                        let ok = match self.kind {
                            0 => part0(b, book, &mut vectors[l][at..at + self.part]),
                            1 => part1(b, book, &mut vectors[l][at..at + self.part]),
                            _ => part2(b, book, vectors, at, self.part),
                        };
                        if ok.is_none() {
                            return;
                        }
                    }
                }
                p += per;
            }
        }
    }
}

fn part0(b: &mut BitsLsb, book: &Codebook, out: &mut [f32]) -> Option<()> {
    let step = out.len() / book.dims;
    for i in 0..step {
        for (j, v) in book.vector(b)?.iter().enumerate() {
            out[i + j * step] += v;
        }
    }
    Some(())
}

fn part1(b: &mut BitsLsb, book: &Codebook, out: &mut [f32]) -> Option<()> {
    for o in out.chunks_exact_mut(book.dims) {
        for (o, v) in o.iter_mut().zip(book.vector(b)?) {
            *o += v;
        }
    }
    Some(())
}

fn part2(
    b: &mut BitsLsb,
    book: &Codebook,
    out: &mut [&mut [f32]],
    at: usize,
    n: usize,
) -> Option<()> {
    let ch = out.len();
    let (mut c, mut i) = (at % ch, at / ch);
    for _ in 0..n / book.dims {
        for v in book.vector(b)? {
            out[c][i] += v;
            c += 1;
            if c == ch {
                c = 0;
                i += 1;
            }
        }
    }
    Some(())
}

struct Mapping {
    /// (magnitude, angle) channels
    coupling: Vec<(usize, usize)>,
    /// Submap of each channel.
    mux: Vec<usize>,
    /// (floor, residue)
    submaps: Vec<(usize, usize)>,
}

pub(super) struct VorbisDecoder {
    channels: usize,
    out_channels: usize,
    books: Vec<Codebook>,
    floors: Vec<Floor>,
    residues: Vec<Residue>,
    mappings: Vec<Mapping>,
    /// (long block, mapping)
    modes: Vec<(bool, usize)>,
    mode_bits: u32,
    sizes: [usize; 2],
    imdct: [Imdct; 2],
    windows: [Vec<f32>; 2],
    /// The second half of the block before, per channel; empty at first.
    overlap: Vec<Vec<f32>>,
}

impl VorbisDecoder {
    pub fn new(extra: &[u8], out_channels: u32) -> Result<VorbisDecoder> {
        let (id, setup) = unpack_headers(extra)?;
        let mut b = Bytes::new(id);
        if b.take(7)? != b"\x01vorbis" || b.le32()? != 0 {
            return Err(BAD);
        }
        let channels = b.u8()? as usize;
        b.skip(16)?;
        let sizes = b.u8()?;
        let (s0, s1) = (1usize << (sizes & 15), 1usize << (sizes >> 4));
        if channels == 0
            || channels > crate::MAX_CHANNELS as usize
            || !(64..=8192).contains(&s0)
            || !(64..=8192).contains(&s1)
            || s0 > s1
        {
            return Err(BAD);
        }
        if setup.get(..7) != Some(b"\x05vorbis") {
            return Err(BAD);
        }
        let mut b = BitsLsb::new(&setup[7..]);
        let mut budget = MAX_LOOKUP;
        let books = (0..b.get(8) + 1)
            .map(|_| Codebook::parse(&mut b, &mut budget))
            .collect::<Result<Vec<_>>>()?;
        for _ in 0..b.get(6) + 1 {
            if b.get(16) != 0 {
                return Err(BAD);
            }
        }
        let floors = (0..b.get(6) + 1)
            .map(|_| Floor::parse(&mut b, books.len()))
            .collect::<Result<Vec<_>>>()?;
        let residues = (0..b.get(6) + 1)
            .map(|_| Residue::parse(&mut b, &books))
            .collect::<Result<Vec<_>>>()?;
        let mut mappings = Vec::new();
        for _ in 0..b.get(6) + 1 {
            if b.get(16) != 0 {
                return Err(BAD);
            }
            let submaps = if b.flag() { b.get(4) as usize + 1 } else { 1 };
            let mut coupling = Vec::new();
            if b.flag() {
                let bits = 32 - (channels as u32 - 1).leading_zeros();
                for _ in 0..b.get(8) + 1 {
                    let (m, a) = (b.get(bits) as usize, b.get(bits) as usize);
                    if m == a || m >= channels || a >= channels {
                        return Err(BAD);
                    }
                    coupling.push((m, a));
                }
            }
            if b.get(2) != 0 {
                return Err(BAD);
            }
            let mut mux = vec![0; channels];
            if submaps > 1 {
                for m in &mut mux {
                    *m = b.get(4) as usize;
                    if *m >= submaps {
                        return Err(BAD);
                    }
                }
            }
            let submaps = (0..submaps)
                .map(|_| {
                    b.get(8);
                    (b.get(8) as usize, b.get(8) as usize)
                })
                .collect::<Vec<_>>();
            if submaps
                .iter()
                .any(|s| s.0 >= floors.len() || s.1 >= residues.len())
            {
                return Err(BAD);
            }
            mappings.push(Mapping {
                coupling,
                mux,
                submaps,
            });
        }
        let mut modes = Vec::new();
        for _ in 0..b.get(6) + 1 {
            let long = b.flag();
            let kind = b.get(32);
            let mapping = b.get(8) as usize;
            if kind != 0 || mapping >= mappings.len() {
                return Err(BAD);
            }
            modes.push((long, mapping));
        }
        if !b.flag() || b.overrun() {
            return Err(BAD);
        }
        let window = |n: usize| {
            (0..n / 2)
                .map(|i| {
                    let s = ((i as f64 + 0.5) / n as f64 * std::f64::consts::PI).sin();
                    (std::f64::consts::FRAC_PI_2 * s * s).sin() as f32
                })
                .collect::<Vec<f32>>()
        };
        Ok(VorbisDecoder {
            channels,
            out_channels: out_channels as usize,
            books,
            floors,
            residues,
            mappings,
            mode_bits: 32 - (modes.len() as u32 - 1).leading_zeros(),
            modes,
            sizes: [s0, s1],
            imdct: [Imdct::new(s0 / 2), Imdct::new(s1 / 2)],
            windows: [window(s0), window(s1)],
            overlap: Vec::new(),
        })
    }
}

impl Decoder for VorbisDecoder {
    fn decode(&mut self, d: &[u8], out: &mut Vec<f32>) -> Result<()> {
        let mut b = BitsLsb::new(d);
        if d.is_empty() || b.flag() {
            return Ok(()); // a header packet
        }
        let &(long, mapping) = self
            .modes
            .get(b.get(self.mode_bits) as usize)
            .ok_or(Error::Invalid("Vorbis mode"))?;
        if long {
            b.get(2); // the neighbours' sizes; the overlap knows them
        }
        if b.overrun() {
            return Err(Error::Eof);
        }
        let half = self.sizes[long as usize] / 2;
        let map = &self.mappings[mapping];
        let mut spectrum = vec![vec![0f32; half]; self.channels];
        let floors: Vec<Option<Vec<i32>>> = map
            .mux
            .iter()
            .map(|&s| self.floors[map.submaps[s].0].read(&mut b, &self.books))
            .collect();
        let mut silent: Vec<bool> = floors.iter().map(Option::is_none).collect();
        for &(m, a) in &map.coupling {
            if !silent[m] || !silent[a] {
                (silent[m], silent[a]) = (false, false);
            }
        }
        for (s, &(_, residue)) in map.submaps.iter().enumerate() {
            let mut lanes = Vec::new();
            let mut skip = Vec::new();
            for (c, v) in spectrum.iter_mut().enumerate() {
                if map.mux[c] == s {
                    lanes.push(&mut v[..]);
                    skip.push(silent[c]);
                }
            }
            self.residues[residue].read(&mut b, &self.books, &mut lanes, &skip);
        }
        for &(m, a) in map.coupling.iter().rev() {
            let mut angle = std::mem::take(&mut spectrum[a]);
            for (m, a) in spectrum[m].iter_mut().zip(&mut angle) {
                let (x, y) = (*m, *a);
                (*m, *a) = match (x > 0.0, y > 0.0) {
                    (true, true) => (x, x - y),
                    (true, false) => (x + y, x),
                    (false, true) => (x, x + y),
                    (false, false) => (x - y, x),
                };
            }
            spectrum[a] = angle;
        }
        // blocks overlap around the middle of the shorter one's window
        let before = self.overlap.first().map_or(0, Vec::len);
        let count = if before > 0 { (before + half) / 2 } else { 0 };
        let mut pcm = vec![0f32; count * self.channels];
        self.overlap.resize(self.channels, Vec::new());
        for (c, x) in spectrum.iter_mut().enumerate() {
            match &floors[c] {
                Some(y) => self.floors[map.submaps[map.mux[c]].0].apply(y, x),
                None => x.fill(0.0),
            }
            let mut t = vec![0f32; half];
            self.imdct[long as usize].dct4(|i| x[i], &mut t);
            // the first half of the block is t[half/2..], then its mirror
            let first = |i: usize| {
                if i < half / 2 {
                    t[half / 2 + i]
                } else {
                    -t[half + half / 2 - 1 - i]
                }
            };
            let old = &self.overlap[c];
            let short = before.min(half);
            let w = &self.windows[(short * 2 == self.sizes[1]) as usize];
            for i in 0..count {
                let flat = (before - short) / 2;
                let v = if i < flat {
                    old[i]
                } else if i < flat + short {
                    let k = i - flat;
                    let n = (half - short) / 2 + k;
                    old[i] * w[short - 1 - k] + first(n) * w[k]
                } else {
                    first(i - flat - short + (half + short) / 2)
                };
                pcm[i * self.channels + c] = v.clamp(-8.0, 8.0);
            }
            // the second half: -t reversed down to 0, then -t up
            self.overlap[c] = (0..half)
                .map(|i| {
                    if i < half / 2 {
                        -t[half / 2 - 1 - i]
                    } else {
                        -t[i - half / 2]
                    }
                })
                .collect();
        }
        super::reorder(&mut pcm, self.channels);
        remix(&pcm, self.channels, self.out_channels, out);
        Ok(())
    }
    fn reset(&mut self) {
        self.overlap.clear();
    }
}
