//! AV1 video, 8 and 10 bits. Written from the bitstream specification of the
//! Alliance for Open Media (see the README), and checked bit for bit against
//! libdav1d.

mod block;
mod cdef;
mod filter;
mod grain;
mod header;
mod inter;
mod intra;
mod mv;
mod recon;
mod restore;
mod size;
mod symbol;
mod tables;
mod transform;

use super::{Decoder, Matrix};
use crate::{Error, Result};
use header::{Bits, Deltas, Frame, Global, Grain, Sequence, KEY};
use inter::{Buffers, Reference};
use intra::Edges;
use recon::Scratch;
use restore::Unit;
use size::{high, tx_size, wide, TX_4X4};
use std::sync::{Arc, Mutex, OnceLock};
use symbol::{Cdfs, Symbols};

/// Most pictures in a packet, and most of them that are shown. (Only one is
/// meant to be, or one for each layer.)
const PICTURES: usize = 32;
const SHOWN: usize = 8;

/// Instead of a second reference.
const NONE: i8 = -1;

/// A motion vector, in eighths of a pixel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Mv {
    y: i16,
    x: i16,
}

/// How two predictions make one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Compound {
    #[default]
    Average,
    /// By how far away the pictures are.
    Distance,
    Wedge,
    /// By how different they are.
    Difference,
    /// The second is out of the picture itself.
    Intra,
}

/// What is remembered of a block.
#[derive(Clone, Copy, Debug, Default)]
struct Block {
    size: u8,
    /// See the constants of [`block`].
    mode: u8,
    uv_mode: u8,
    tx_uv: u8,
    refs: [i8; 2],
    /// Down, then across.
    filters: [u8; 2],
    mv: [Mv; 2],
    skip: bool,
    is_inter: bool,
    skip_mode: bool,
    intrabc: bool,
    average: bool,
    segment: u8,
    group: u8,
    /// How many colours it has, for brightness and for colour.
    palette: [u8; 2],
    /// Where in [`Info::palettes`] they are.
    colors: u32,
    delta_lf: [i8; 4],
}

/// The block being decoded.
#[derive(Clone, Default)]
struct Cur {
    /// Place and size, in units of 4 pixels.
    r: usize,
    c: usize,
    w: usize,
    h: usize,
    /// Whether there is something above and to the left, for brightness and
    /// for colour, and whether it has colour at all.
    up: bool,
    left: bool,
    chroma: bool,
    up_uv: bool,
    left_uv: bool,
    /// The blocks above and to the left.
    above: Option<Block>,
    before: Option<Block>,
    b: Block,
    lossless: bool,
    angle: [i32; 2],
    cfl: [i32; 2],
    filter_intra: Option<u8>,
    interintra: Option<u8>,
    compound: Compound,
    wedge: usize,
    flip: bool,
    overlap: bool,
    local_warp: bool,
    /// For the warp: places here and in the reference.
    samples: Vec<[i32; 4]>,
    colors: [[u16; 8]; 3],
    tx: u8,
}

/// A plane of a picture that is being decoded.
#[derive(Clone, Default)]
struct Plane {
    data: Vec<u16>,
    stride: usize,
    /// Of the picture; there is room for whole superblocks.
    width: usize,
    height: usize,
}

/// A picture that later ones can refer to.
#[derive(Clone, Default)]
struct Pic {
    planes: [Plane; 3],
    width: usize,
    height: usize,
    render: (usize, usize),
    order: u32,
    kind: u8,
    showable: bool,
    depth: u32,
    mono: bool,
    sub: (bool, bool),
    matrix: Matrix,
    full_range: bool,
}

/// Motion vectors of each 8x8 pixels, and their references.
#[derive(Default)]
struct Motion {
    rows: usize,
    cols: usize,
    vectors: Vec<(Mv, i8)>,
}

/// What else later pictures use of an earlier one.
struct State {
    cdfs: Cdfs,
    lf_deltas: Deltas,
    features: [[Option<i16>; 8]; 8],
    global: [Global; 8],
    grain: Option<Grain>,
    /// `None`: all are 0.
    segments: Option<Arc<Vec<u8>>>,
    motion: Motion,
    order_hints: [u32; 8],
}

#[derive(Clone)]
struct Slot {
    pic: Arc<Pic>,
    state: Arc<State>,
}

/// What is known of the blocks of a picture.
#[derive(Default)]
struct Info {
    /// For each 4x4 pixels, which block it is in; `u32::MAX`: not yet known.
    cells: Vec<u32>,
    blocks: Vec<Block>,
    /// The sizes of transforms of brightness.
    tx: Vec<u8>,
    palettes: Vec<[[u16; 8]; 2]>,
    cols: usize,
}

impl Info {
    fn at(&self, r: usize, c: usize) -> &Block {
        let i = self.cells[r * self.cols + c];
        // (what is asked for was read before; if not, any will do)
        self.blocks.get(i as usize).unwrap_or(&self.blocks[0])
    }
}

/// Memory for the work on tiles, kept between pictures.
#[derive(Default)]
struct Work {
    info: Info,
    cdef: Vec<i8>,
    above_seg: Vec<u8>,
    above: [Vec<u8>; 3],
    units: [Vec<Unit>; 3],
    edges: Box<Edges>,
    scratch: Box<Scratch>,
    buffers: Box<Buffers>,
    color_maps: Vec<[u8; 4096]>,
    copies: [Vec<i16>; 3],
    /// The pixels of a picture that is no longer needed.
    spare: [Vec<u16>; 3],
}

/// Do the work on parts of a picture, in a few threads if it is large.
fn share<T>(pixels: usize, parts: impl Iterator<Item = T> + Send, work: impl Fn(T) + Sync) {
    static CORES: OnceLock<usize> = OnceLock::new();
    let threads = match pixels {
        0..500_000 => 1,
        _ => *CORES.get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get())),
    };
    let parts = Mutex::new(parts);
    let next = || parts.lock().ok()?.next();
    let run = || std::iter::from_fn(next).for_each(&work);
    std::thread::scope(|s| {
        for _ in 1..threads.min(4) {
            // (what threads there are do it all)
            let _ = std::thread::Builder::new().spawn_scoped(s, run);
        }
        run();
    });
}

/// One tile.
struct Tile<'a> {
    h: &'a Frame,
    s: &'a Sequence,
    sym: Symbols<'a>,
    cdf: Cdfs,
    rows: (usize, usize),
    cols: (usize, usize),
    q: u8,
    read_deltas: bool,
    delta_lf: [i8; 4],
    /// For each 64x64 pixels; -1: none.
    cdef: &'a mut [i8],
    cdef_stride: usize,
    above_seg: &'a mut [u8],
    left_seg: [u8; 32],
    old_segments: Option<&'a [u8]>,
    info: &'a mut Info,
    /// Of the coefficients near: how much there is (6 bits), and the sign of
    /// the first.
    above: &'a mut [Vec<u8>; 3],
    left: [[u8; 32]; 3],
    /// Which parts of the superblock were drawn, and of those around it.
    drawn: [[u64; 34]; 3],
    pic: &'a mut Pic,
    refs: &'a [Option<Reference>; 8],
    motion: &'a [(Mv, i8)],
    units: &'a mut [Vec<Unit>; 3],
    last_unit: [Unit; 3],
    edges: &'a mut Edges,
    scratch: &'a mut Scratch,
    buffers: &'a mut Buffers,
    color_maps: &'a mut [[u8; 4096]],
    /// Where the brightness of the block ends that is known.
    luma_end: (usize, usize),
}

impl Tile<'_> {
    /// The block at a place, in units of 4 pixels.
    #[inline(always)]
    fn at(&self, r: usize, c: usize) -> &Block {
        self.info.at(r, c)
    }

    /// The same, if it was read already.
    fn known(&self, r: usize, c: usize) -> Option<&Block> {
        let i = self.info.cells[r * self.info.cols + c];
        self.info.blocks.get(i as usize)
    }

    /// Whether, and how much, a reference is larger than the picture.
    fn scale(&self, r: i8) -> Option<(i32, i32)> {
        self.refs[r.max(0) as usize].as_ref()?.scale
    }

    /// Remember a block.
    fn store(&mut self, b: &mut Cur) {
        let (sx, sy) = self.s.sub;
        if b.b.palette != [0; 2] {
            b.b.colors = self.info.palettes.len() as u32;
            self.info.palettes.push([b.colors[0], b.colors[1]]);
        }
        b.b.tx_uv = if b.lossless {
            TX_4X4
        } else {
            let less = |v: u32, s: bool| v.saturating_sub(s as u32).min(3);
            tx_size(less(wide(b.b.size), sx), less(high(b.b.size), sy))
        };
        let i = self.info.blocks.len() as u32;
        self.info.blocks.push(b.b);
        let cols = self.info.cols;
        let w = b.w.min(cols - b.c);
        for row in self.info.cells.chunks_exact_mut(cols).skip(b.r).take(b.h) {
            row[b.c..][..w].fill(i);
        }
    }

    fn decode(&mut self) -> Result<()> {
        let (size, n) = if self.s.sb128 { (32, 5) } else { (16, 4) };
        for r in (self.rows.0..self.rows.1).step_by(size) {
            self.left = [[0; 32]; 3];
            self.left_seg = [0; 32];
            for c in (self.cols.0..self.cols.1).step_by(size) {
                self.read_deltas = self.h.delta_q.is_some();
                self.clear_drawn(r, c, size);
                self.read_units(r, c, size);
                self.partition(r, c, n)?;
            }
        }
        Ok(())
    }
}

/// A picture of which not all tiles were read.
struct Current {
    h: Frame,
    s: Arc<Sequence>,
    pic: Pic,
    refs: [Option<Reference>; 8],
    motion: Vec<(Mv, i8)>,
    cdfs: Cdfs,
    saved: Option<Cdfs>,
    old_segments: Option<Arc<Vec<u8>>>,
    /// The tile that has to come next.
    next: usize,
}

#[derive(Default)]
pub struct Av1Decoder {
    sequence: Option<Arc<Sequence>>,
    slots: [Option<Slot>; 8],
    current: Option<Box<Current>>,
    work: Work,
    /// After an error, wait for a picture that needs no others.
    lost: bool,
}

impl Decoder for Av1Decoder {
    fn decode(&mut self, packet: &[u8], out: &mut Vec<Arc<super::Frame>>) -> Result<()> {
        let start = out.len();
        let result = self.units(packet, out);
        if result.is_err() {
            self.current = None;
            self.lost = true;
        }
        // of layers of the same picture, only the best is meant to be seen
        let layers = self.sequence.as_ref().map_or(0, |s| s.layers() >> 8);
        if layers.count_ones() > 1 && out.len() > start + 1 {
            out.drain(start..out.len() - 1);
        }
        result
    }

    fn reset(&mut self) {
        let sequence = self.sequence.take();
        *self = Av1Decoder {
            sequence,
            ..Default::default()
        };
    }
}

impl Av1Decoder {
    /// `config` is what a file says of the whole track (`av1C`).
    pub fn new(config: &[u8]) -> Result<Av1Decoder> {
        let mut new = Av1Decoder::default();
        // (it can have the sequence header, after 4 bytes of its own)
        match new.units(config.get(4..).unwrap_or(&[]), &mut Vec::new()) {
            Err(Error::Unsupported(what)) => Err(Error::Unsupported(what)),
            _ => Ok(new),
        }
    }

    /// Read the units (OBUs) of a packet.
    fn units(&mut self, mut data: &[u8], out: &mut Vec<Arc<super::Frame>>) -> Result<()> {
        const SHORT: Error = Error::Invalid("AV1 unit too short");
        let (mut pictures, start) = (0, out.len());
        while let Some((&head, rest)) = data.split_first() {
            data = rest;
            let (kind, extended, sized) = (head >> 3 & 15, head & 4 != 0, head & 2 != 0);
            let mut layer = (0, 0);
            if extended {
                let (&e, rest) = data.split_first().ok_or(SHORT)?;
                layer = (e as u32 >> 5, e as u32 >> 3 & 3);
                data = rest;
            }
            let mut size = data.len();
            if sized {
                let mut v = 0u64;
                for i in 0.. {
                    let (&b, rest) = data.split_first().ok_or(SHORT)?;
                    data = rest;
                    v |= (b as u64 & 127) << (7 * i);
                    if b & 128 == 0 {
                        break;
                    }
                    if i == 7 {
                        return Err(Error::Invalid("AV1 unit"));
                    }
                }
                size = usize::try_from(v).map_err(|_| SHORT)?;
            }
            let (unit, rest) = data.split_at_checked(size).ok_or(SHORT)?;
            data = rest;
            if kind == 1 {
                let s = Sequence::read(&mut Bits::new(unit))?;
                if self.sequence.as_deref() != Some(&s) {
                    self.current = None;
                    self.sequence = Some(Arc::new(s));
                }
                continue;
            }
            let Some(s) = self.sequence.clone() else {
                // (nothing can be done with pictures before it)
                if matches!(kind, 3 | 4 | 6 | 7) {
                    return Err(Error::Invalid("AV1 sequence is missing"));
                }
                continue;
            };
            let layers = s.layers();
            if extended && layers != 0 {
                let wanted = layers >> layer.0 & 1 == 1 && layers >> (layer.1 + 8) & 1 == 1;
                if !wanted {
                    continue;
                }
            }
            pictures += matches!(kind, 3 | 6) as usize;
            if pictures > PICTURES || out.len() - start >= SHOWN {
                return Err(Error::Invalid("AV1 packet with too many pictures"));
            }
            match kind {
                2 => self.current = None,
                3 | 7 if self.current.is_none() => {
                    self.header(&s, unit, layer, out)?;
                }
                4 => self.tiles(unit, out)?,
                6 => {
                    let n = self.header(&s, unit, layer, out)?;
                    self.tiles(unit.get(n..).ok_or(SHORT)?, out)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Read the header of a picture. Returns its length.
    fn header(
        &mut self,
        s: &Arc<Sequence>,
        data: &[u8],
        layer: (u32, u32),
        out: &mut Vec<Arc<super::Frame>>,
    ) -> Result<usize> {
        let mut bits = Bits::new(data);
        let h = Frame::read(&mut bits, s, &self.slots, layer)?;
        if let Some(i) = h.existing {
            self.show_again(i, out)?;
            return Ok(bits.bytes());
        }
        if self.lost {
            if h.kind != KEY || !h.show {
                return Err(Error::Invalid("waiting for a key frame"));
            }
            self.lost = false;
            self.slots = Default::default();
        }
        let mut refs: [Option<Reference>; 8] = Default::default();
        if !h.intra {
            for (i, &slot) in h.refs.iter().enumerate() {
                let slot = self.slots[slot].as_ref();
                let pic = &slot.ok_or(Error::Invalid("missing picture"))?.pic;
                if (pic.depth, pic.sub, pic.mono) != (s.depth, s.sub, s.mono) {
                    return Err(Error::Invalid("picture of another format"));
                }
                refs[i + 1] = Some(Reference::new(pic, &h)?);
            }
        }
        let prev = h.primary.and_then(|p| self.slots[h.refs[p]].as_ref());
        let prev = prev.map(|p| &p.state);
        let same_size =
            |p: &&Arc<State>| (p.motion.rows, p.motion.cols) == (h.mi_rows >> 1, h.mi_cols >> 1);
        let old_segments = prev
            .filter(|_| h.seg.enabled)
            .filter(same_size)
            .and_then(|p| p.segments.clone());
        let mut cdfs = prev.map_or_else(|| Cdfs::new(h.q), |p| p.cdfs.clone());
        cdfs.restart();
        let motion = match h.ref_mvs {
            true => mv::motion_field(&h, s, &self.slots),
            false => Vec::new(),
        };
        let mut pic = Pic {
            planes: Default::default(),
            width: h.upscaled,
            height: h.height,
            render: h.render,
            order: h.order,
            kind: h.kind,
            showable: h.showable,
            depth: s.depth,
            mono: s.mono,
            sub: s.sub,
            matrix: match s.matrix {
                0 => Matrix::Rgb,
                1 => Matrix::Bt709,
                9 | 10 => Matrix::Bt2020,
                2 if h.upscaled >= 1280 || h.height > 576 => Matrix::Bt709,
                _ => Matrix::Bt601,
            },
            full_range: s.full_range,
        };
        let w = &mut self.work;
        for i in 0..s.planes() {
            let (sx, sy) = if i > 0 { s.sub } else { (false, false) };
            let stride = h.width.next_multiple_of(128) >> sx as u32;
            let rows = h.height.next_multiple_of(128) >> sy as u32;
            let mut data = std::mem::take(&mut w.spare[i]);
            data.resize(stride * rows, 0);
            pic.planes[i] = Plane {
                data,
                stride,
                width: (h.width + sx as usize) >> sx as u32,
                height: (h.height + sy as usize) >> sy as u32,
            };
            w.units[i].clear();
            let (cols, rows) = restore::units(&h, s, i);
            w.units[i].resize(cols * rows, Unit::default());
        }
        let cells = h.mi_cols * h.mi_rows;
        w.info.cols = h.mi_cols;
        w.info.cells.clear();
        w.info.cells.resize(cells, u32::MAX);
        w.info.tx.clear();
        w.info.tx.resize(cells, TX_4X4);
        w.info.blocks.clear();
        w.info.palettes.clear();
        w.cdef.clear();
        w.cdef
            .resize(h.mi_cols.div_ceil(16) * h.mi_rows.div_ceil(16), -1);
        w.color_maps.resize(2, [0; 4096]);
        self.current = Some(Box::new(Current {
            h,
            s: s.clone(),
            pic,
            refs,
            motion,
            cdfs,
            saved: None,
            old_segments,
            next: 0,
        }));
        Ok(bits.bytes())
    }

    /// Decode a group of tiles.
    fn tiles(&mut self, data: &[u8], out: &mut Vec<Arc<super::Frame>>) -> Result<()> {
        const SHORT: Error = Error::Invalid("AV1 tile too short");
        let Some(cur) = self.current.as_deref_mut() else {
            return Err(Error::Invalid("AV1 tile without a header"));
        };
        let h = &cur.h;
        let cols = h.col_starts.len() - 1;
        let count = cols * (h.row_starts.len() - 1);
        let mut bits = Bits::new(data);
        let (mut first, mut last) = (0, count - 1);
        if count > 1 && bits.flag() {
            first = bits.f(h.tile_bits) as usize;
            last = bits.f(h.tile_bits) as usize;
        }
        if first != cur.next || last < first || last >= count {
            return Err(Error::Invalid("AV1 tiles out of order"));
        }
        let mut data = data.get(bits.bytes()..).ok_or(SHORT)?;
        for i in first..=last {
            let mut size = data.len();
            if i < last {
                let (n, rest) = data.split_at_checked(h.tile_size_bytes).ok_or(SHORT)?;
                size = 1 + n.iter().rev().fold(0, |v, &b| v << 8 | b as usize);
                data = rest;
            }
            let (tile, rest) = data.split_at_checked(size).ok_or(SHORT)?;
            data = rest;
            let w = &mut self.work;
            w.above_seg.clear();
            w.above_seg.resize(h.mi_cols + 32, 0);
            for above in &mut w.above {
                above.clear();
                above.resize(h.mi_cols + 32, 0);
            }
            let mut tile = Tile {
                h,
                s: &cur.s,
                sym: Symbols::new(tile, h.update_cdf),
                cdf: cur.cdfs.clone(),
                rows: (h.row_starts[i / cols], h.row_starts[i / cols + 1]),
                cols: (h.col_starts[i % cols], h.col_starts[i % cols + 1]),
                q: h.q,
                read_deltas: false,
                delta_lf: [0; 4],
                cdef: &mut w.cdef,
                cdef_stride: h.mi_cols.div_ceil(16),
                above_seg: &mut w.above_seg,
                left_seg: [0; 32],
                old_segments: cur.old_segments.as_deref().map(|s| &s[..]),
                info: &mut w.info,
                above: &mut w.above,
                left: [[0; 32]; 3],
                drawn: [[0; 34]; 3],
                pic: &mut cur.pic,
                refs: &cur.refs,
                motion: &cur.motion,
                units: &mut w.units,
                last_unit: [Unit::default(); 3],
                edges: &mut w.edges,
                scratch: &mut w.scratch,
                buffers: &mut w.buffers,
                color_maps: &mut w.color_maps,
                luma_end: (0, 0),
            };
            tile.decode()?;
            if h.end_update_cdf && i == h.context_tile {
                cur.saved = Some(tile.cdf);
            }
        }
        cur.next = last + 1;
        if cur.next == count {
            self.finish(out)?;
        }
        Ok(())
    }

    /// All tiles are there: filter the picture, keep it and show it.
    fn finish(&mut self, out: &mut Vec<Arc<super::Frame>>) -> Result<()> {
        let Some(cur) = self.current.take() else {
            return Ok(());
        };
        let Current {
            h,
            s,
            mut pic,
            cdfs,
            saved,
            old_segments,
            ..
        } = *cur;
        let w = &mut self.work;
        filter::picture(&mut pic, &h, &w.info);
        // (what comes after works on parts of what this left)
        let filtered = h.restore.iter().any(|&r| r != header::Restore::None);
        let mut before = filtered.then(|| restore::borders(&pic, &h));
        if s.cdef && !h.coded_lossless && !h.intrabc {
            cdef::picture(&mut pic, &h, &w.info, &w.cdef, &mut w.copies);
        }
        if h.upscaled != h.width {
            restore::widen(&mut pic, &h);
            if let Some(before) = &mut before {
                restore::widen(before, &h);
            }
        }
        if let Some(before) = before {
            restore::picture(&mut pic, &before, &h, &w.units);
        }
        let (rows, cols) = (h.mi_rows, h.mi_cols);
        let segments = if !h.seg.enabled {
            None
        } else if !h.seg.update_map {
            old_segments
        } else {
            let all = w.info.cells.iter().map(|&i| {
                let b = w.info.blocks.get(i as usize);
                b.map_or(0, |b| b.segment)
            });
            Some(Arc::new(all.collect()))
        };
        let mut motion = Motion {
            rows: rows >> 1,
            cols: cols >> 1,
            vectors: Vec::new(),
        };
        if !h.intra {
            motion.vectors.reserve(motion.rows * motion.cols);
            for r in (1..rows).step_by(2) {
                for c in (1..cols).step_by(2) {
                    let b = w.info.at(r, c);
                    motion.vectors.push(mv::keep_motion(b, &h, &s));
                }
            }
        }
        let mut cdfs = saved.unwrap_or(cdfs);
        cdfs.restart();
        let slot = Slot {
            pic: Arc::new(pic),
            state: Arc::new(State {
                cdfs,
                lf_deltas: h.lf_deltas,
                features: h.seg.features,
                global: h.global,
                grain: h.grain.clone(),
                segments,
                motion,
                order_hints: h.order_hints,
            }),
        };
        if h.show {
            out.push(Arc::new(grain::show(&slot.pic, h.grain.as_ref())));
        }
        let new = |i: usize| h.refresh >> i & 1 == 1;
        for (_, s) in self.slots.iter_mut().enumerate().filter(|(i, _)| new(*i)) {
            let old = s.replace(slot.clone());
            if let Some(pic) = old.and_then(|s| Arc::into_inner(s.pic)) {
                self.work.spare = pic.planes.map(|p| p.data);
            }
        }
        Ok(())
    }

    /// Show a picture that was decoded before.
    fn show_again(&mut self, i: usize, out: &mut Vec<Arc<super::Frame>>) -> Result<()> {
        let slot = self.slots[i].clone().filter(|s| s.pic.showable);
        let slot = slot.ok_or(Error::Invalid("missing picture"))?;
        out.push(Arc::new(grain::show(&slot.pic, slot.state.grain.as_ref())));
        if slot.pic.kind == KEY {
            self.slots = std::array::from_fn(|_| Some(slot.clone()));
        }
        Ok(())
    }
}
