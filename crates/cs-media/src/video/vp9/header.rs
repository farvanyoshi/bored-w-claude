//! Frame headers: the plain bits at the start of a frame.

use super::super::{check_size, Matrix};
use crate::{Error, Result};

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    /// Past the end the stream reads as zeros; `header` checks for that.
    fn bit(&mut self) -> bool {
        let b = self.data.get(self.pos / 8).copied().unwrap_or(0);
        let v = b >> (7 - self.pos % 8) & 1;
        self.pos += 1;
        v == 1
    }

    fn bits(&mut self, n: u32) -> u32 {
        (0..n).fold(0, |v, _| v << 1 | self.bit() as u32)
    }

    fn signed(&mut self, n: u32) -> i32 {
        let v = self.bits(n) as i32;
        if self.bit() {
            -v
        } else {
            v
        }
    }

    fn delta(&mut self) -> i32 {
        if self.bit() {
            self.signed(4)
        } else {
            0
        }
    }

    fn prob(&mut self) -> u8 {
        if self.bit() {
            self.bits(8) as u8
        } else {
            255
        }
    }
}

/// What a segment can change.
#[derive(Clone, Copy)]
pub enum Feature {
    Quant,
    Filter,
    Ref,
    Skip,
}

/// Parts of a picture with settings of their own. Kept between frames.
#[derive(Clone, Default)]
pub struct Segments {
    pub enabled: bool,
    pub update_map: bool,
    pub temporal: bool,
    absolute: bool,
    pub tree: [u8; 7],
    pub predicted: [u8; 3],
    features: [[Option<i16>; 4]; 8],
}

impl Segments {
    pub fn feature(&self, segment: u8, f: Feature) -> Option<i16> {
        self.features[segment as usize & 7][f as usize].filter(|_| self.enabled)
    }

    /// `base` with the segment's change of `f`, at most `max`.
    pub fn level(&self, segment: u8, f: Feature, base: i32, max: i32) -> i32 {
        match self.feature(segment, f) {
            Some(v) if self.absolute => (v as i32).clamp(0, max),
            Some(v) => (base + v as i32).clamp(0, max),
            None => base,
        }
    }

    fn reset(&mut self) {
        self.features = Default::default();
        self.absolute = false;
    }

    fn read(&mut self, r: &mut Bits) {
        self.update_map = false;
        self.enabled = r.bit();
        if !self.enabled {
            return;
        }
        self.update_map = r.bit();
        if self.update_map {
            self.tree = std::array::from_fn(|_| r.prob());
            self.temporal = r.bit();
            self.predicted = [255; 3];
            if self.temporal {
                self.predicted = std::array::from_fn(|_| r.prob());
            }
        }
        if r.bit() {
            self.absolute = r.bit();
            for segment in &mut self.features {
                for (f, (bits, max, signed)) in segment.iter_mut().zip([
                    (8, 255, true),
                    (6, 63, true),
                    (2, 3, false),
                    (0, 0, false),
                ]) {
                    *f = r.bit().then(|| {
                        let v = r.bits(bits).min(max) as i16;
                        if signed && r.bit() {
                            -v
                        } else {
                            v
                        }
                    });
                }
            }
        }
    }
}

/// Changes of the loop filter's level. Kept between frames.
#[derive(Clone, Default)]
pub struct Deltas {
    pub enabled: bool,
    /// By reference picture (0 is intra prediction).
    pub refs: [i32; 4],
    /// For blocks that didn't move, and others.
    pub modes: [i32; 2],
}

/// What is kept from one frame header to the next.
#[derive(Clone, Default)]
pub struct Kept {
    pub segments: Segments,
    pub deltas: Deltas,
    /// Of each reference picture (0 is unused): its motion points back in
    /// time.
    pub sign: [bool; 4],
    pub format: Format,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Format {
    pub subsample: (bool, bool),
    pub matrix: Matrix,
    pub full_range: bool,
}

pub const SWITCHABLE: u8 = 4;

#[derive(Clone, Default)]
pub struct Header {
    /// Show this earlier picture; there is nothing else.
    pub show_existing: Option<usize>,
    pub show: bool,
    pub key: bool,
    pub intra_only: bool,
    pub error_resilient: bool,
    pub width: usize,
    pub height: usize,
    /// The picture slots this frame goes to.
    pub refresh: u8,
    pub refs: [usize; 3],
    pub fine_vectors: bool,
    pub filter: u8,
    pub save_probs: bool,
    pub adapt: bool,
    /// Which saved probabilities to start from.
    pub context: usize,
    /// Saved probabilities to put back to the defaults, one bit each.
    pub reset: u8,
    pub filter_level: i32,
    pub sharpness: i32,
    pub quant: i32,
    pub y_dc: i32,
    pub uv_dc: i32,
    pub uv_ac: i32,
    pub log2_cols: u32,
    pub log2_rows: u32,
    /// Bytes of this header and of the compressed one after it.
    pub size: usize,
    pub compressed: usize,
}

impl Header {
    pub fn intra(&self) -> bool {
        self.key || self.intra_only
    }

    pub fn lossless(&self) -> bool {
        self.quant == 0 && self.y_dc == 0 && self.uv_dc == 0 && self.uv_ac == 0
    }

    /// Read a header. `size_of` gives the size of the picture in a slot.
    pub fn read(
        data: &[u8],
        kept: &mut Kept,
        size_of: impl Fn(usize) -> Option<(usize, usize)>,
    ) -> Result<Header> {
        let mut r = Bits { data, pos: 0 };
        let mut h = Header::default();
        if r.bits(2) != 2 {
            return Err(Error::Invalid("VP9 frame marker"));
        }
        let profile = r.bit() as u32 | (r.bit() as u32) << 1;
        if profile > 1 {
            return Err(Error::Unsupported("VP9 with more than 8 bits".into()));
        }
        if r.bit() {
            h.show_existing = Some(r.bits(3) as usize);
            return Ok(h);
        }
        h.key = !r.bit();
        h.show = r.bit();
        h.error_resilient = r.bit();
        let mut reset = 0;
        if h.key {
            sync(&mut r)?;
            kept.format = format(&mut r, profile)?;
            h.refresh = 0xff;
            h.read_size(&mut r)?;
        } else {
            h.intra_only = !h.show && r.bit();
            if !h.error_resilient {
                reset = r.bits(2);
            }
            if h.intra_only {
                sync(&mut r)?;
                kept.format = if profile > 0 {
                    format(&mut r, profile)?
                } else {
                    Format {
                        subsample: (true, true),
                        ..Default::default()
                    }
                };
                h.refresh = r.bits(8) as u8;
                h.read_size(&mut r)?;
            } else {
                h.refresh = r.bits(8) as u8;
                for i in 0..3 {
                    h.refs[i] = r.bits(3) as usize;
                    kept.sign[i + 1] = r.bit();
                }
                match (0..3).find(|_| r.bit()) {
                    Some(i) => {
                        let size = size_of(h.refs[i]);
                        (h.width, h.height) = size.ok_or(Error::Invalid("missing picture"))?;
                        r.skip_render_size();
                    }
                    None => h.read_size(&mut r)?,
                }
                h.fine_vectors = r.bit();
                h.filter = if r.bit() {
                    SWITCHABLE
                } else {
                    [1, 0, 2, 3][r.bits(2) as usize]
                };
            }
        }
        if !h.error_resilient {
            h.save_probs = r.bit();
            h.adapt = !r.bit();
        }
        h.context = r.bits(2) as usize;
        if h.intra() || h.error_resilient {
            kept.segments.reset();
            kept.deltas = Deltas {
                enabled: true,
                refs: [1, 0, -1, -1],
                modes: [0; 2],
            };
            kept.sign = [false; 4];
            h.reset = if h.key || h.error_resilient || reset == 3 {
                15
            } else if reset == 2 {
                1 << h.context
            } else {
                0
            };
            h.context = 0;
        }
        h.filter_level = r.bits(6) as i32;
        h.sharpness = r.bits(3) as i32;
        let d = &mut kept.deltas;
        d.enabled = r.bit();
        if d.enabled && r.bit() {
            for v in d.refs.iter_mut().chain(&mut d.modes) {
                if r.bit() {
                    *v = r.signed(6);
                }
            }
        }
        h.quant = r.bits(8) as i32;
        h.y_dc = r.delta();
        h.uv_dc = r.delta();
        h.uv_ac = r.delta();
        kept.segments.read(&mut r);
        let blocks = h.width.div_ceil(64);
        while 64 << h.log2_cols < blocks {
            h.log2_cols += 1;
        }
        while blocks >> (h.log2_cols + 1) >= 4 && r.bit() {
            h.log2_cols += 1;
        }
        h.log2_rows = r.bit() as u32;
        if h.log2_rows > 0 {
            h.log2_rows += r.bit() as u32;
        }
        h.compressed = r.bits(16) as usize;
        h.size = r.pos.div_ceil(8);
        if h.compressed == 0 || h.size + h.compressed > data.len() {
            return Err(Error::Invalid("VP9 header size"));
        }
        Ok(h)
    }

    fn read_size(&mut self, r: &mut Bits) -> Result<()> {
        let (w, h) = (r.bits(16) + 1, r.bits(16) + 1);
        check_size(w, h)?;
        (self.width, self.height) = (w as usize, h as usize);
        r.skip_render_size();
        Ok(())
    }
}

impl Bits<'_> {
    /// The size the picture is meant to be shown at. The page decides that.
    fn skip_render_size(&mut self) {
        if self.bit() {
            self.bits(32);
        }
    }
}

fn sync(r: &mut Bits) -> Result<()> {
    if r.bits(24) != 0x498342 {
        return Err(Error::Invalid("VP9 sync code"));
    }
    Ok(())
}

fn format(r: &mut Bits, profile: u32) -> Result<Format> {
    let space = r.bits(3);
    let mut f = Format {
        subsample: (true, true),
        matrix: match space {
            2 => Matrix::Bt709,
            5 => Matrix::Bt2020,
            7 => Matrix::Rgb,
            _ => Matrix::Bt601,
        },
        full_range: true,
    };
    if space != 7 {
        f.full_range = r.bit();
        if profile == 1 {
            f.subsample = (r.bit(), r.bit());
        }
    } else if profile == 1 {
        f.subsample = (false, false);
    }
    if profile == 1 && (f.subsample == (true, true) || r.bit())
        || profile == 0 && f.subsample != (true, true)
        || profile == 0 && space == 7
    {
        return Err(Error::Invalid("VP9 colour format"));
    }
    Ok(f)
}
