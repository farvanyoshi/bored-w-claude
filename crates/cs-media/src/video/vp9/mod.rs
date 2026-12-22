//! VP9 video, profiles 0 and 1 (8 bits). Written from the bitstream
//! specification and libvpx (BSD-3-Clause, see the README), whose test
//! vectors it matches bit for bit.

mod block;
mod filter;
mod header;
mod inter;
mod intra;
mod probs;
mod tables;
mod token;
mod transform;

use super::{Decoder, Frame, Plane};
use crate::{Error, Result};
use block::{Cell, Reference, Scratch, Setup, Tile, Work};
use cs_codec::webp::lossy::BoolDecoder;
use header::{Feature, Header, Kept, SWITCHABLE};
use inter::Scale;
use probs::{Counts, Probs, Wanted};
use std::sync::Arc;

#[derive(Default)]
pub struct Vp9Decoder {
    /// The pictures later frames can refer to.
    slots: [Option<Arc<Frame>>; 8],
    kept: Kept,
    /// Saved probabilities.
    contexts: [Option<Box<Probs>>; 4],
    cells: Vec<Cell>,
    /// Cells of the frame before.
    before: Vec<Cell>,
    segments: Vec<u8>,
    old_segments: Vec<u8>,
    last: Last,
    scratch: Box<Scratch>,
    /// After an error, wait for a frame that needs no others.
    lost: bool,
}

/// About the frame before.
#[derive(Default)]
struct Last {
    size: (usize, usize),
    key: bool,
    /// Its vectors help to predict those of the next.
    vectors: bool,
}

impl Decoder for Vp9Decoder {
    fn decode(&mut self, packet: &[u8], out: &mut Vec<Arc<Frame>>) -> Result<()> {
        // of the frames in a packet only the last is meant to be seen
        let mut shown = None;
        let mut result = Ok(());
        for frame in split(packet)? {
            match self.frame(frame) {
                Ok(f) => shown = f.or(shown),
                Err(e) => {
                    self.lost = true;
                    result = Err(e);
                    break;
                }
            }
        }
        out.extend(shown);
        result
    }

    fn reset(&mut self) {
        *self = Vp9Decoder::default();
    }
}

/// The frames of a packet. Packets with more than one end in an index.
fn split(packet: &[u8]) -> Result<Vec<&[u8]>> {
    let Some(&marker) = packet.last() else {
        return Ok(Vec::new());
    };
    if marker & 0xe0 != 0xc0 {
        return Ok(vec![packet]);
    }
    let count = (marker & 7) as usize + 1;
    let bytes = (marker >> 3 & 3) as usize + 1;
    let size = 2 + count * bytes;
    let index = packet.len().checked_sub(size).map(|at| &packet[at..]);
    let index = index
        .filter(|i| i[0] == marker)
        .ok_or(Error::Invalid("VP9 frame index"))?;
    let mut rest = packet;
    let mut frames = Vec::new();
    for size in index[1..size - 1].chunks_exact(bytes) {
        let size = size.iter().rev().fold(0, |v, &b| v << 8 | b as usize);
        let (frame, after) = rest
            .split_at_checked(size)
            .ok_or(Error::Invalid("VP9 frame index"))?;
        rest = after;
        if !frame.is_empty() {
            frames.push(frame);
        }
    }
    Ok(frames)
}

impl Vp9Decoder {
    /// Decode one frame. Returns the picture if it is to be shown.
    fn frame(&mut self, data: &[u8]) -> Result<Option<Arc<Frame>>> {
        let slots = &self.slots;
        let h = Header::read(data, &mut self.kept, |i| {
            slots[i].as_ref().map(|f| (f.width, f.height))
        })?;
        if let Some(i) = h.show_existing {
            let f = self.slots[i].clone();
            return f.map(Some).ok_or(Error::Invalid("missing picture"));
        }
        if self.lost && !h.intra() {
            return Err(Error::Invalid("waiting for a key frame"));
        }
        if std::mem::take(&mut self.lost) {
            self.slots = Default::default();
        }
        for i in (0..4).filter(|i| h.reset >> i & 1 == 1) {
            self.contexts[i] = Some(Box::default());
        }
        let size = (h.width, h.height);
        let (cols, rows) = (h.width.div_ceil(8), h.height.div_ceil(8));
        if size != self.last.size || h.intra() || h.error_resilient {
            self.old_segments.clear();
        }
        self.old_segments.resize(cols * rows, 0);
        self.segments.resize(cols * rows, 0);
        if size != self.last.size {
            self.cells.clear();
            self.before.clear();
        }
        self.cells.resize(cols * rows, Cell::default());
        self.before.resize(cols * rows, Cell::default());

        let refs = if h.intra() {
            Vec::new()
        } else {
            self.references(&h)?
        };
        let saved = self.contexts[h.context].as_ref();
        let saved = saved.ok_or(Error::Invalid("missing probabilities"))?;
        let mut probs = saved.clone();
        let sign = &self.kept.sign;
        let compound = sign[1] != sign[2] || sign[1] != sign[3];
        let (fixed_ref, var_refs) = if sign[1] == sign[2] {
            (3, [1, 2])
        } else if sign[1] == sign[3] {
            (2, [1, 3])
        } else {
            (1, [2, 3])
        };
        let (compressed, tiles) = data[h.size..].split_at(h.compressed);
        let mut r = coder(compressed)?;
        let modes = probs.read(
            &mut r,
            Wanted {
                lossless: h.lossless(),
                intra: h.intra(),
                switchable: h.filter == SWITCHABLE,
                compound,
                fine_vectors: h.fine_vectors,
            },
        );
        if r.overrun() {
            return Err(Error::Invalid("VP9 header too short"));
        }

        let f = self.kept.format;
        let mut frame = Frame {
            width: h.width,
            height: h.height,
            planes: Default::default(),
            subsample: f.subsample,
            matrix: f.matrix,
            full_range: f.full_range,
        };
        for p in 0..3 {
            let (sx, sy) = block::shifts(f.subsample, p);
            let (width, height) = frame.plane_size(p);
            // room for whole superblocks
            let stride = h.width.next_multiple_of(64) >> sx;
            let lines = h.height.next_multiple_of(64) >> sy;
            frame.planes[p] = Plane {
                data: vec![0; stride * lines],
                stride,
                width,
                height,
            };
        }
        let mut counts = h.adapt.then(Box::<Counts>::default);
        let use_vectors = !h.error_resilient && self.last.vectors && size == self.last.size;
        let setup = Setup {
            h: &h,
            kept: &self.kept,
            probs: &probs,
            modes,
            refs: &refs,
            quant: std::array::from_fn(|s| quant(&h, &self.kept, s as u8)),
            levels: std::array::from_fn(|s| levels(&h, &self.kept, s as u8)),
            before: use_vectors.then_some(&self.before),
            old_segments: &self.old_segments,
            cols,
            rows,
            fixed_ref,
            var_refs,
        };
        self.scratch.clear(cols);
        let mut work = Work {
            cells: &mut self.cells,
            segments: &mut self.segments,
            frame: &mut frame,
            counts: counts.as_deref_mut(),
            scratch: &mut self.scratch,
        };
        decode_tiles(&setup, &mut work, tiles)?;
        if h.filter_level > 0 {
            let limits = filter::limits(h.sharpness);
            for row in (0..rows).step_by(8) {
                for col in (0..cols).step_by(8) {
                    for p in 0..3 {
                        let (all, at) = ((rows, cols), (row, col));
                        filter::superblock(&mut frame, &self.cells, all, at, p, &limits);
                    }
                }
            }
        }

        if let Some(counts) = counts {
            let factor = if !h.intra() && self.last.key {
                128
            } else {
                112
            };
            probs.adapt_coefs(saved, &counts, factor);
            if !h.intra() {
                let interp = h.filter == SWITCHABLE;
                probs.adapt_modes(saved, &counts, modes, interp, h.fine_vectors);
            }
        }
        if h.save_probs {
            self.contexts[h.context] = Some(probs);
        }
        if self.kept.segments.enabled {
            std::mem::swap(&mut self.segments, &mut self.old_segments);
        }
        std::mem::swap(&mut self.cells, &mut self.before);
        self.last = Last {
            size,
            key: h.key,
            vectors: !h.intra() && h.show,
        };
        let frame = Arc::new(frame);
        for i in (0..8).filter(|i| h.refresh >> i & 1 == 1) {
            self.slots[i] = Some(frame.clone());
        }
        Ok(h.show.then_some(frame))
    }

    fn references(&self, h: &Header) -> Result<Vec<Reference>> {
        let mut refs = Vec::with_capacity(3);
        for i in h.refs {
            let f = self.slots[i].as_ref();
            let f = f.ok_or(Error::Invalid("missing picture"))?;
            if f.subsample != self.kept.format.subsample {
                return Err(Error::Invalid("picture of another format"));
            }
            refs.push(Reference {
                frame: f.clone(),
                scale: Scale::new((f.width, f.height), (h.width, h.height)),
            });
        }
        if refs.iter().all(|r| r.scale.is_none()) {
            return Err(Error::Invalid("VP9 reference size"));
        }
        Ok(refs)
    }
}

/// An entropy decoder. The first bit has to be zero.
fn coder(data: &[u8]) -> Result<BoolDecoder<'_>> {
    let mut r = BoolDecoder::new(data);
    if data.is_empty() || r.bool(128) {
        return Err(Error::Invalid("VP9 partition"));
    }
    Ok(r)
}

fn decode_tiles(s: &Setup, w: &mut Work, mut data: &[u8]) -> Result<()> {
    let (tile_cols, tile_rows) = (1 << s.h.log2_cols, 1 << s.h.log2_rows);
    // tiles are whole superblocks
    let start = |i: usize, cells: usize, log2: u32| {
        let superblocks = cells.div_ceil(8);
        (((i * superblocks) >> log2) * 8).min(cells)
    };
    for y in 0..tile_rows {
        for x in 0..tile_cols {
            let mut tile = data;
            if (x, y) != (tile_cols - 1, tile_rows - 1) {
                let (size, rest) = data
                    .split_first_chunk()
                    .ok_or(Error::Invalid("VP9 tile size"))?;
                (tile, data) = rest
                    .split_at_checked(u32::from_be_bytes(*size) as usize)
                    .ok_or(Error::Invalid("VP9 tile size"))?;
            }
            let row = |y| start(y, s.rows, s.h.log2_rows);
            let col = |x| start(x, s.cols, s.h.log2_cols);
            Tile {
                s,
                w,
                r: coder(tile)?,
                cols: (col(x), col(x + 1)),
            }
            .run(row(y), row(y + 1))?;
        }
    }
    Ok(())
}

/// The quantizer steps of a segment.
fn quant(h: &Header, kept: &Kept, segment: u8) -> [[i32; 2]; 2] {
    let q = kept.segments.level(segment, Feature::Quant, h.quant, 255);
    let step = |table: &[i16; 256], d: i32| table[(q + d).clamp(0, 255) as usize] as i32;
    let (dc, ac) = (&tables::DC_QUANT, &tables::AC_QUANT);
    [
        [step(dc, h.y_dc), step(ac, 0)],
        [step(dc, h.uv_dc), step(ac, h.uv_ac)],
    ]
}

/// The loop filter levels of a segment, by reference and motion.
fn levels(h: &Header, kept: &Kept, segment: u8) -> [[u8; 2]; 4] {
    if h.filter_level == 0 {
        return Default::default();
    }
    let level = kept
        .segments
        .level(segment, Feature::Filter, h.filter_level, 63);
    let d = &kept.deltas;
    let scale = 1 << (h.filter_level >> 5);
    std::array::from_fn(|r| {
        std::array::from_fn(|moved| {
            let mut v = level;
            if d.enabled {
                v += d.refs[r] * scale;
                if r > 0 {
                    v += d.modes[moved] * scale;
                }
            }
            v.clamp(0, 63) as u8
        })
    })
}
