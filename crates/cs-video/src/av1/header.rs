//! The headers of AV1 (sections 5.5 and 5.9 of the specification): what a
//! sequence and a frame say about themselves before the tiles.

use super::Slot;
use crate::{Error, Result};

/// Bits, the highest of a byte first. Past the end there are zeros, and
/// [`Bits::ok`] tells.
pub struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8]) -> Bits<'a> {
        Bits { data, pos: 0 }
    }

    #[inline(never)]
    pub fn f(&mut self, n: u32) -> u32 {
        let mut v = 0;
        for _ in 0..n {
            let b = self.data.get(self.pos >> 3).copied().unwrap_or(0);
            v = v << 1 | (b >> (7 - (self.pos & 7)) & 1) as u32;
            self.pos += 1;
        }
        v
    }

    pub fn flag(&mut self) -> bool {
        self.f(1) == 1
    }

    /// A signed number of `n` bits.
    fn su(&mut self, n: u32) -> i32 {
        let v = self.f(n) as i32;
        v - ((v >> (n - 1)) << n)
    }

    /// A number below `n`, all about equally long.
    fn ns(&mut self, n: u32) -> u32 {
        let w = 32 - n.leading_zeros();
        let m = (1u32 << w) - n;
        let v = self.f(w - 1);
        if v < m {
            return v;
        }
        (v << 1) - m + self.f(1)
    }

    fn uvlc(&mut self) -> u32 {
        let mut zeros = 0;
        while !self.flag() {
            zeros += 1;
            if zeros >= 32 {
                return u32::MAX;
            }
        }
        self.f(zeros) + ((1u32 << zeros) - 1)
    }

    /// Bytes up to here, whole.
    pub fn bytes(&self) -> usize {
        self.pos.div_ceil(8)
    }

    pub fn ok(&self) -> Result<()> {
        match self.pos <= self.data.len() * 8 {
            true => Ok(()),
            false => Err(Error::Invalid("AV1 header")),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sequence {
    pub profile: u8,
    pub reduced_still: bool,
    /// `None`: no timing. Else whether intervals are equal.
    equal_interval: bool,
    /// Lengths: buffer delay, removal time, presentation time.
    model: Option<(u32, u32, u32)>,
    /// Layers of each operating point, and whether it has a decoder model.
    points: Vec<(u32, bool)>,
    /// Bits of the frame's width and height, and their largest values.
    size_bits: (u32, u32),
    pub max_size: (usize, usize),
    /// Lengths: of the difference of two frame numbers, of a number.
    id_bits: Option<(u32, u32)>,
    pub sb128: bool,
    pub filter_intra: bool,
    pub intra_edge: bool,
    pub interintra: bool,
    pub masked: bool,
    warped: bool,
    pub dual_filter: bool,
    pub order_bits: u32,
    pub jnt_comp: bool,
    ref_mvs: bool,
    /// 2: every frame says.
    screen: u8,
    integer_mv: u8,
    superres: bool,
    pub cdef: bool,
    restoration: bool,
    pub depth: u32,
    pub mono: bool,
    pub primaries: u8,
    pub transfer: u8,
    pub matrix: u8,
    pub full_range: bool,
    /// Whether chroma is half as wide, half as high.
    pub sub: (bool, bool),
    separate_uv: bool,
    grain: bool,
}

impl Sequence {
    pub fn read(b: &mut Bits) -> Result<Sequence> {
        let mut s = Sequence {
            profile: b.f(3) as u8,
            ..Default::default()
        };
        if s.profile > 2 {
            return Err(Error::Unsupported("AV1 profile".into()));
        }
        b.flag(); // a still picture
        s.reduced_still = b.flag();
        if s.reduced_still {
            b.f(5);
            s.points.push((0, false));
        } else {
            if b.flag() {
                b.f(32);
                b.f(32);
                s.equal_interval = b.flag();
                if s.equal_interval {
                    b.uvlc();
                }
                if b.flag() {
                    let delay = b.f(5) + 1;
                    b.f(32);
                    let removal = b.f(5) + 1;
                    s.model = Some((delay, removal, b.f(5) + 1));
                }
            }
            let delays = b.flag();
            for _ in 0..=b.f(5) {
                let layers = b.f(12);
                if b.f(5) > 7 {
                    b.flag();
                }
                let mut model = false;
                if let Some((n, ..)) = s.model {
                    model = b.flag();
                    if model {
                        b.f(n);
                        b.f(n);
                        b.flag();
                    }
                }
                if delays && b.flag() {
                    b.f(4);
                }
                s.points.push((layers, model));
            }
        }
        s.size_bits = (b.f(4) + 1, b.f(4) + 1);
        let w = b.f(s.size_bits.0) as usize + 1;
        s.max_size = (w, b.f(s.size_bits.1) as usize + 1);
        if !s.reduced_still && b.flag() {
            let diff = b.f(4) + 2;
            s.id_bits = Some((diff, diff + b.f(3) + 1));
        }
        s.sb128 = b.flag();
        s.filter_intra = b.flag();
        s.intra_edge = b.flag();
        (s.screen, s.integer_mv) = (2, 2);
        if !s.reduced_still {
            s.interintra = b.flag();
            s.masked = b.flag();
            s.warped = b.flag();
            s.dual_filter = b.flag();
            let order = b.flag();
            if order {
                s.jnt_comp = b.flag();
                s.ref_mvs = b.flag();
            }
            if !b.flag() {
                s.screen = b.f(1) as u8;
            }
            if s.screen > 0 && !b.flag() {
                s.integer_mv = b.f(1) as u8;
            }
            if order {
                s.order_bits = b.f(3) + 1;
            }
        }
        s.superres = b.flag();
        s.cdef = b.flag();
        s.restoration = b.flag();
        s.colors(b);
        if s.depth > 10 {
            return Err(Error::Unsupported("12-bit AV1".into()));
        }
        s.grain = b.flag();
        b.ok()?;
        Ok(s)
    }

    fn colors(&mut self, b: &mut Bits) {
        let high = b.flag();
        self.depth = match high {
            true if self.profile == 2 && b.flag() => 12,
            true => 10,
            false => 8,
        };
        self.mono = self.profile != 1 && b.flag();
        (self.primaries, self.transfer, self.matrix) = (2, 2, 2);
        if b.flag() {
            self.primaries = b.f(8) as u8;
            self.transfer = b.f(8) as u8;
            self.matrix = b.f(8) as u8;
        }
        if self.mono {
            self.full_range = b.flag();
            self.sub = (true, true);
            return;
        }
        if (self.primaries, self.transfer, self.matrix) == (1, 13, 0) {
            self.full_range = true;
        } else {
            self.full_range = b.flag();
            self.sub = match (self.profile, self.depth) {
                (0, _) => (true, true),
                (1, _) => (false, false),
                (_, 12) => {
                    let x = b.flag();
                    (x, x && b.flag())
                }
                _ => (true, false),
            };
            if self.sub == (true, true) {
                b.f(2);
            }
        }
        self.separate_uv = b.flag();
    }

    /// The layers we decode; 0: there are none.
    pub fn layers(&self) -> u32 {
        self.points.first().map_or(0, |p| p.0)
    }

    pub fn planes(&self) -> usize {
        if self.mono {
            1
        } else {
            3
        }
    }

    /// How much later frame number `a` is than `b`.
    pub fn distance(&self, a: u32, b: u32) -> i32 {
        if self.order_bits == 0 {
            return 0;
        }
        let diff = a as i32 - b as i32;
        let m = 1 << (self.order_bits - 1);
        (diff & (m - 1)) - (diff & m)
    }
}

pub const KEY: u8 = 0;
pub const INTRA_ONLY: u8 = 2;
const SWITCH: u8 = 3;

pub const INTRA: usize = 0;
pub const LAST: usize = 1;
pub const LAST2: usize = 2;
pub const LAST3: usize = 3;
pub const GOLDEN: usize = 4;
pub const BWDREF: usize = 5;
pub const ALTREF2: usize = 6;
pub const ALTREF: usize = 7;

// features of a segment (1 to 4 change the loop filter)
pub const SEG_Q: usize = 0;
pub const SEG_LF: usize = 1;
pub const SEG_REF: usize = 5;
pub const SEG_SKIP: usize = 6;
pub const SEG_GLOBALMV: usize = 7;

#[derive(Clone, Debug, Default)]
pub struct Segmentation {
    pub enabled: bool,
    pub update_map: bool,
    pub temporal: bool,
    pub features: [[Option<i16>; 8]; 8],
    /// The segment is read before `skip`.
    pub pre_skip: bool,
    pub last: u8,
}

/// How strong the loop filter is for references and modes.
#[derive(Clone, Copy, Debug)]
pub struct Deltas {
    pub refs: [i8; 8],
    pub modes: [i8; 2],
}

impl Default for Deltas {
    fn default() -> Deltas {
        Deltas {
            refs: [1, 0, 0, 0, -1, 0, -1, -1],
            modes: [0; 2],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Warp {
    #[default]
    Identity,
    Translation,
    RotZoom,
    Affine,
}

/// The motion of the whole picture against one reference.
#[derive(Clone, Copy, Debug)]
pub struct Global {
    pub kind: Warp,
    pub m: [i32; 6],
}

impl Default for Global {
    fn default() -> Global {
        Global {
            kind: Warp::Identity,
            m: [0, 0, 1 << 16, 0, 0, 1 << 16],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Restore {
    #[default]
    None,
    Wiener,
    SelfGuided,
    Switchable,
}

#[derive(Clone, Debug, Default)]
pub struct Grain {
    pub seed: u16,
    /// For brightness, blue and red: (value, how much noise).
    pub points: [Vec<(u8, u8)>; 3],
    pub from_luma: bool,
    pub scaling_shift: u32,
    pub lag: usize,
    pub coeffs: [Vec<i32>; 3],
    pub coeff_shift: u32,
    pub scale_shift: u32,
    /// For blue and red: multiplier, of brightness, offset.
    pub mults: [(i32, i32, i32); 2],
    pub overlap: bool,
    pub clip: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Frame {
    /// Show what is in this slot; nothing else is said.
    pub existing: Option<usize>,
    pub kind: u8,
    pub intra: bool,
    pub show: bool,
    pub showable: bool,
    pub error_resilient: bool,
    pub update_cdf: bool,
    pub screen: bool,
    pub integer_mv: bool,
    pub id: u32,
    pub order: u32,
    pub primary: Option<usize>,
    /// Slots to save the picture in, as bits.
    pub refresh: u8,
    /// Before and after it is made wider.
    pub width: usize,
    pub upscaled: usize,
    pub height: usize,
    pub superres: usize,
    pub render: (usize, usize),
    pub mi_cols: usize,
    pub mi_rows: usize,
    pub intrabc: bool,
    /// The slots of `LAST` to `ALTREF`.
    pub refs: [usize; 7],
    pub order_hints: [u32; 8],
    pub sign_bias: [bool; 8],
    pub precise_mv: bool,
    /// 4: every block says.
    pub filter: u8,
    pub switchable_motion: bool,
    pub ref_mvs: bool,
    pub end_update_cdf: bool,
    pub col_starts: Vec<usize>,
    pub row_starts: Vec<usize>,
    pub tile_bits: u32,
    pub context_tile: usize,
    pub tile_size_bytes: usize,
    pub q: u8,
    /// For Y, U, V: of the first coefficient, of the others.
    pub q_delta: [(i32, i32); 3],
    pub qm: Option<[u8; 3]>,
    pub seg: Segmentation,
    pub delta_q: Option<u32>,
    /// Shift, and whether each filter has its own.
    pub delta_lf: Option<(u32, bool)>,
    pub lossless: [bool; 8],
    pub coded_lossless: bool,
    pub lf_level: [u8; 4],
    pub lf_sharp: u8,
    pub lf_delta_on: bool,
    pub lf_deltas: Deltas,
    pub cdef_damping: u32,
    pub cdef_bits: u32,
    /// For brightness and colour: primary, secondary strength.
    pub cdef: [[(u8, u8); 2]; 8],
    pub restore: [Restore; 3],
    pub restore_size: [usize; 3],
    pub tx_select: bool,
    pub compound: bool,
    pub skip_mode: Option<[usize; 2]>,
    pub warped: bool,
    pub reduced_tx: bool,
    pub global: [Global; 8],
    pub grain: Option<Grain>,
}

pub fn tile_log2(size: usize, target: usize) -> u32 {
    let mut k = 0;
    while (size << k) < target {
        k += 1;
    }
    k
}

type Slots = [Option<Slot>; 8];

impl Frame {
    /// `layer`: temporal and spatial.
    pub fn read(b: &mut Bits, s: &Sequence, slots: &Slots, layer: (u32, u32)) -> Result<Frame> {
        let mut h = Frame::default();
        const ALL: u8 = 0xff;
        let timed = s.model.filter(|_| !s.equal_interval);
        if s.reduced_still {
            h.show = true;
            h.error_resilient = true;
        } else {
            if b.flag() {
                let i = b.f(3) as usize;
                if let Some((.., n)) = timed {
                    b.f(n);
                }
                if let Some((_, n)) = s.id_bits {
                    b.f(n);
                }
                b.ok()?;
                h.existing = Some(i);
                return Ok(h);
            }
            h.kind = b.f(2) as u8;
            h.show = b.flag();
            if let Some((.., n)) = timed.filter(|_| h.show) {
                b.f(n);
            }
            h.showable = if h.show { h.kind != KEY } else { b.flag() };
            h.error_resilient = h.kind == SWITCH || (h.kind == KEY && h.show) || b.flag();
        }
        h.intra = matches!(h.kind, KEY | INTRA_ONLY);
        let fresh = h.kind == KEY && h.show;
        h.update_cdf = !b.flag();
        h.screen = if s.screen == 2 {
            b.flag()
        } else {
            s.screen == 1
        };
        if h.screen {
            h.integer_mv = if s.integer_mv == 2 {
                b.flag()
            } else {
                s.integer_mv == 1
            };
        }
        h.integer_mv |= h.intra;
        if let Some((_, n)) = s.id_bits {
            h.id = b.f(n);
        }
        let sized = h.kind == SWITCH || (!s.reduced_still && b.flag());
        h.order = b.f(s.order_bits);
        if !h.intra && !h.error_resilient {
            h.primary = Some(b.f(3) as usize).filter(|&p| p < 7);
        }
        if let Some((_, n, _)) = s.model {
            if b.flag() {
                for &(point, model) in &s.points {
                    let here = point == 0
                        || (point >> layer.0 & 1 == 1 && point >> (layer.1 + 8) & 1 == 1);
                    if model && here {
                        b.f(n);
                    }
                }
            }
        }
        h.refresh = if h.kind == SWITCH || fresh {
            ALL
        } else {
            b.f(8) as u8
        };
        let mut hints: [Option<u32>; 8] =
            std::array::from_fn(|i| slots[i].as_ref().map(|s| s.pic.order).filter(|_| !fresh));
        if (!h.intra || h.refresh != ALL) && h.error_resilient && s.order_bits > 0 {
            for hint in &mut hints {
                let v = b.f(s.order_bits);
                // (a picture that was lost is missing when it is used)
                *hint = hint.filter(|&h| h == v);
            }
        }
        h.filter = 0;
        if h.intra {
            h.frame_size(b, s, sized);
            h.render_size(b);
            h.intrabc = h.screen && h.upscaled == h.width && b.flag();
        } else {
            let short = s.order_bits > 0 && b.flag();
            if short {
                let (last, gold) = (b.f(3) as usize, b.f(3) as usize);
                h.refs = short_refs(s, h.order, &hints, last, gold)?;
            }
            for r in &mut h.refs {
                if !short {
                    *r = b.f(3) as usize;
                }
                if let Some((n, _)) = s.id_bits {
                    b.f(n);
                }
            }
            if h.refs.iter().any(|&r| hints[r].is_none()) {
                return Err(Error::Invalid("AV1 reference is missing"));
            }
            let mut found = None;
            if sized && !h.error_resilient {
                found = h.refs.iter().find(|_| b.flag());
            }
            match found.and_then(|&r| slots[r].as_ref()) {
                Some(r) => {
                    (h.upscaled, h.height) = (r.pic.width, r.pic.height);
                    h.render = r.pic.render;
                    h.superres(b, s);
                }
                None => {
                    h.frame_size(b, s, sized);
                    h.render_size(b);
                }
            }
            h.precise_mv = !h.integer_mv && b.flag();
            h.filter = if b.flag() { 4 } else { b.f(2) as u8 };
            h.switchable_motion = b.flag();
            h.ref_mvs = !h.error_resilient && s.ref_mvs && b.flag();
            for (i, &r) in h.refs.iter().enumerate() {
                let hint = hints[r].unwrap_or(0);
                h.order_hints[i + 1] = hint;
                h.sign_bias[i + 1] = s.distance(hint, h.order) > 0;
            }
        }
        crate::check_size(h.upscaled as u32, h.height as u32)?;
        h.mi_cols = 2 * ((h.width + 7) >> 3);
        h.mi_rows = 2 * ((h.height + 7) >> 3);
        h.end_update_cdf = h.update_cdf && !s.reduced_still && !b.flag();
        let prev = h.primary.and_then(|p| slots[h.refs[p]].as_ref());
        let prev = prev.map(|p| &*p.state);
        if let Some(p) = prev {
            h.lf_deltas = p.lf_deltas;
            h.seg.features = p.features;
        }
        h.tiles(b, s)?;
        h.quantization(b, s);
        h.segmentation(b);
        h.delta_q = (h.q > 0 && b.flag()).then(|| b.f(2));
        if h.delta_q.is_some() && !h.intrabc && b.flag() {
            h.delta_lf = Some((b.f(2), b.flag()));
        }
        h.coded_lossless = true;
        for i in 0..8 {
            let none = h.q_delta.iter().all(|&d| d == (0, 0));
            h.lossless[i] = h.qindex(i, h.q) == 0 && none;
            h.coded_lossless &= h.lossless[i];
        }
        h.loop_filter(b, s);
        h.read_cdef(b, s);
        h.restoration(b, s);
        h.tx_select = !h.coded_lossless && b.flag();
        h.compound = !h.intra && b.flag();
        if h.compound && s.order_bits > 0 {
            h.skip_mode = h.skip_frames(s).filter(|_| b.flag());
        }
        h.warped = !h.intra && !h.error_resilient && s.warped && b.flag();
        h.reduced_tx = b.flag();
        if !h.intra {
            let prev = prev.map_or([Global::default(); 8], |p| p.global);
            h.global_motion(b, &prev);
        }
        if s.grain && (h.show || h.showable) && b.flag() {
            h.read_grain(b, s, slots)?;
        }
        b.ok()?;
        Ok(h)
    }

    fn superres(&mut self, b: &mut Bits, s: &Sequence) {
        self.superres = 8;
        if s.superres && b.flag() {
            self.superres = b.f(3) as usize + 9;
        }
        self.width = (self.upscaled * 8 + self.superres / 2) / self.superres;
    }

    fn frame_size(&mut self, b: &mut Bits, s: &Sequence, sized: bool) {
        (self.upscaled, self.height) = s.max_size;
        if sized {
            self.upscaled = b.f(s.size_bits.0) as usize + 1;
            self.height = b.f(s.size_bits.1) as usize + 1;
        }
        self.superres(b, s);
    }

    fn render_size(&mut self, b: &mut Bits) {
        self.render = (self.upscaled, self.height);
        if b.flag() {
            self.render = (b.f(16) as usize + 1, b.f(16) as usize + 1);
        }
    }

    fn tiles(&mut self, b: &mut Bits, s: &Sequence) -> Result<()> {
        let shift = if s.sb128 { 5 } else { 4 };
        let sbs = |mi: usize| (mi + (1 << shift) - 1) >> shift;
        let (cols, rows) = (sbs(self.mi_cols), sbs(self.mi_rows));
        let max_width = 4096 >> (shift + 2);
        let max_area = (4096 * 2304) >> (2 * (shift + 2));
        let min_cols = tile_log2(max_width, cols);
        let min_tiles = min_cols.max(tile_log2(max_area, rows * cols));
        let (cols_log2, rows_log2);
        if b.flag() {
            let mut even = |min: u32, sbs: usize, mi: usize, starts: &mut Vec<usize>| {
                let max = tile_log2(1, sbs.min(64));
                let mut log2 = min;
                while log2 < max && b.flag() {
                    log2 += 1;
                }
                let size = (sbs + (1 << log2) - 1) >> log2;
                starts.extend((0..sbs).step_by(size).map(|sb| sb << shift));
                starts.push(mi);
                log2
            };
            cols_log2 = even(min_cols, cols, self.mi_cols, &mut self.col_starts);
            let min_rows = min_tiles.saturating_sub(cols_log2);
            rows_log2 = even(min_rows, rows, self.mi_rows, &mut self.row_starts);
        } else {
            let mut each = |sbs: usize, max: usize, mi: usize, starts: &mut Vec<usize>| {
                let (mut at, mut widest) = (0, 0);
                while at < sbs {
                    starts.push(at << shift);
                    let size = b.ns((sbs - at).min(max) as u32) as usize + 1;
                    widest = widest.max(size);
                    at += size;
                }
                starts.push(mi);
                widest
            };
            let widest = each(cols, max_width, self.mi_cols, &mut self.col_starts);
            cols_log2 = tile_log2(1, self.col_starts.len() - 1);
            let mut area = rows * cols;
            if min_tiles > 0 {
                area >>= min_tiles + 1;
            }
            let high = (area / widest).max(1);
            each(rows, high, self.mi_rows, &mut self.row_starts);
            rows_log2 = tile_log2(1, self.row_starts.len() - 1);
        }
        let (c, r) = (self.col_starts.len() - 1, self.row_starts.len() - 1);
        if c > 64 || r > 64 {
            return Err(Error::Invalid("AV1 tiles"));
        }
        self.tile_bits = cols_log2 + rows_log2;
        if self.tile_bits > 0 {
            self.context_tile = b.f(self.tile_bits) as usize;
            self.tile_size_bytes = b.f(2) as usize + 1;
            if self.context_tile >= c * r {
                return Err(Error::Invalid("AV1 tiles"));
            }
        }
        Ok(())
    }

    fn quantization(&mut self, b: &mut Bits, s: &Sequence) {
        let delta = |b: &mut Bits| if b.flag() { b.su(7) } else { 0 };
        self.q = b.f(8) as u8;
        self.q_delta[0].0 = delta(b);
        if !s.mono {
            let differ = s.separate_uv && b.flag();
            self.q_delta[1] = (delta(b), delta(b));
            self.q_delta[2] = self.q_delta[1];
            if differ {
                self.q_delta[2] = (delta(b), delta(b));
            }
        }
        if b.flag() {
            let (y, u) = (b.f(4) as u8, b.f(4) as u8);
            let v = if s.separate_uv { b.f(4) as u8 } else { u };
            self.qm = Some([y, u, v]);
        }
    }

    fn segmentation(&mut self, b: &mut Bits) {
        const BITS: [(u32, bool, i32); 8] = [
            (8, true, 255),
            (6, true, 63),
            (6, true, 63),
            (6, true, 63),
            (6, true, 63),
            (3, false, 7),
            (0, false, 0),
            (0, false, 0),
        ];
        let seg = &mut self.seg;
        seg.enabled = b.flag();
        if !seg.enabled {
            seg.features = Default::default();
            return;
        }
        let mut update = true;
        seg.update_map = true;
        if self.primary.is_some() {
            seg.update_map = b.flag();
            seg.temporal = seg.update_map && b.flag();
            update = b.flag();
        }
        if update {
            for f in seg.features.iter_mut() {
                for (f, (bits, signed, max)) in f.iter_mut().zip(BITS) {
                    *f = b.flag().then(|| {
                        let v = match signed {
                            true => b.su(bits + 1),
                            false => b.f(bits) as i32,
                        };
                        v.clamp(if signed { -max } else { 0 }, max) as i16
                    });
                }
            }
        }
        for (i, f) in seg.features.iter().enumerate() {
            if f.iter().any(|f| f.is_some()) {
                seg.last = i as u8;
            }
            seg.pre_skip |= f[SEG_REF..].iter().any(|f| f.is_some());
        }
    }

    /// The quantizer of a segment where that of the block is `q`.
    pub fn qindex(&self, segment: usize, q: u8) -> u8 {
        match self.seg.features[segment][SEG_Q] {
            Some(d) if self.seg.enabled => (q as i32 + d as i32).clamp(0, 255) as u8,
            _ => q,
        }
    }

    fn loop_filter(&mut self, b: &mut Bits, s: &Sequence) {
        if self.coded_lossless || self.intrabc {
            self.lf_deltas = Deltas::default();
            return;
        }
        self.lf_level = [b.f(6) as u8, b.f(6) as u8, 0, 0];
        if !s.mono && self.lf_level != [0; 4] {
            self.lf_level[2] = b.f(6) as u8;
            self.lf_level[3] = b.f(6) as u8;
        }
        self.lf_sharp = b.f(3) as u8;
        self.lf_delta_on = b.flag();
        if self.lf_delta_on && b.flag() {
            let Deltas { refs, modes } = &mut self.lf_deltas;
            for d in refs.iter_mut().chain(modes) {
                if b.flag() {
                    *d = b.su(7) as i8;
                }
            }
        }
    }

    fn read_cdef(&mut self, b: &mut Bits, s: &Sequence) {
        self.cdef_damping = 3;
        if self.coded_lossless || self.intrabc || !s.cdef {
            return;
        }
        self.cdef_damping = b.f(2) + 3;
        self.cdef_bits = b.f(2);
        for c in &mut self.cdef[..1 << self.cdef_bits] {
            for c in &mut c[..s.planes().min(2)] {
                *c = (b.f(4) as u8, b.f(2) as u8);
                if c.1 == 3 {
                    c.1 = 4;
                }
            }
        }
    }

    fn restoration(&mut self, b: &mut Bits, s: &Sequence) {
        let all_lossless = self.coded_lossless && self.width == self.upscaled;
        if all_lossless || self.intrabc || !s.restoration {
            return;
        }
        for r in &mut self.restore[..s.planes()] {
            *r = match b.f(2) {
                0 => Restore::None,
                1 => Restore::Switchable,
                2 => Restore::Wiener,
                _ => Restore::SelfGuided,
            };
        }
        if self.restore == [Restore::None; 3] {
            return;
        }
        let mut shift = b.f(1);
        if s.sb128 {
            shift += 1;
        } else if shift == 1 {
            shift += b.f(1);
        }
        let size = 64 << shift;
        let chroma = self.restore[1..] != [Restore::None; 2];
        let less = s.sub == (true, true) && chroma && b.flag();
        self.restore_size = [size, size >> less as u32, size >> less as u32];
    }

    fn skip_frames(&self, s: &Sequence) -> Option<[usize; 2]> {
        let (mut before, mut after): (Option<(usize, u32)>, Option<(usize, u32)>) = (None, None);
        for (i, &hint) in self.order_hints.iter().enumerate().skip(1) {
            let d = s.distance(hint, self.order);
            if d < 0 && before.is_none_or(|b| s.distance(hint, b.1) > 0) {
                before = Some((i, hint));
            }
            if d > 0 && after.is_none_or(|a| s.distance(hint, a.1) < 0) {
                after = Some((i, hint));
            }
        }
        let first = before?;
        if after.is_none() {
            for (i, &hint) in self.order_hints.iter().enumerate().skip(1) {
                if s.distance(hint, first.1) < 0 && after.is_none_or(|a| s.distance(hint, a.1) > 0)
                {
                    after = Some((i, hint));
                }
            }
        }
        let second = after?;
        Some([first.0.min(second.0), first.0.max(second.0)])
    }

    fn global_motion(&mut self, b: &mut Bits, prev: &[Global; 8]) {
        for (g, prev) in self.global.iter_mut().zip(prev).skip(1) {
            g.kind = match b.flag() {
                false => Warp::Identity,
                true if b.flag() => Warp::RotZoom,
                true if b.flag() => Warp::Translation,
                true => Warp::Affine,
            };
            let kind = g.kind;
            let precise = self.precise_mv as u32;
            let mut param = |i: usize| {
                let (abs, prec) = match (i < 2, kind) {
                    (true, Warp::Translation) => (8 + precise, 2 + precise),
                    (true, _) => (12, 6),
                    _ => (12, 15),
                };
                let one = i % 3 == 2;
                let shift = 16 - prec;
                let sub = if one { 1 << prec } else { 0 };
                let r = (prev.m[i] >> shift) - sub;
                let max = 1 << abs;
                let v = signed_subexp(b, -max, max + 1, r);
                (v << shift) + if one { 1 << 16 } else { 0 }
            };
            if kind >= Warp::RotZoom {
                g.m[2] = param(2);
                g.m[3] = param(3);
                if kind == Warp::Affine {
                    g.m[4] = param(4);
                    g.m[5] = param(5);
                } else {
                    g.m[4] = -g.m[3];
                    g.m[5] = g.m[2];
                }
            }
            if kind >= Warp::Translation {
                g.m[0] = param(0);
                g.m[1] = param(1);
            }
        }
    }

    fn read_grain(&mut self, b: &mut Bits, s: &Sequence, slots: &Slots) -> Result<()> {
        let seed = b.f(16) as u16;
        if self.kind == 1 && !b.flag() {
            let i = b.f(3) as usize;
            let old = slots[i].as_ref().filter(|_| self.refs.contains(&i));
            let old = old.ok_or(Error::Invalid("AV1 film grain"))?;
            self.grain = old.state.grain.clone().map(|g| Grain { seed, ..g });
            return Ok(());
        }
        let mut g = Grain {
            seed,
            ..Default::default()
        };
        let points = |b: &mut Bits, max: usize| {
            let n = b.f(4) as usize;
            let p: Vec<_> = (0..n).map(|_| (b.f(8) as u8, b.f(8) as u8)).collect();
            let rising = p.windows(2).all(|w| w[0].0 < w[1].0);
            match n <= max && rising {
                true => Ok(p),
                false => Err(Error::Invalid("AV1 film grain")),
            }
        };
        g.points[0] = points(b, 14)?;
        g.from_luma = !s.mono && b.flag();
        let none = s.mono || g.from_luma || (s.sub == (true, true) && g.points[0].is_empty());
        if !none {
            g.points[1] = points(b, 10)?;
            g.points[2] = points(b, 10)?;
        }
        g.scaling_shift = b.f(2) + 8;
        g.lag = b.f(2) as usize;
        let n = 2 * g.lag * (g.lag + 1);
        let luma = !g.points[0].is_empty();
        for i in 0..3 {
            let used = !g.points[i].is_empty() || (i > 0 && g.from_luma);
            let n = if used {
                n + (i > 0 && luma) as usize
            } else {
                0
            };
            g.coeffs[i] = (0..n).map(|_| b.f(8) as i32 - 128).collect();
        }
        g.coeff_shift = b.f(2) + 6;
        g.scale_shift = b.f(2);
        for i in 0..2 {
            if !g.points[i + 1].is_empty() {
                g.mults[i] = (
                    b.f(8) as i32 - 128,
                    b.f(8) as i32 - 128,
                    b.f(9) as i32 - 256,
                );
            }
        }
        g.overlap = b.flag();
        g.clip = b.flag();
        self.grain = Some(g);
        Ok(())
    }
}

/// The references when only two of them are told.
fn short_refs(
    s: &Sequence,
    order: u32,
    hints: &[Option<u32>; 8],
    last: usize,
    gold: usize,
) -> Result<[usize; 7]> {
    let at = |i: usize| s.distance(hints[i].unwrap_or(0), order);
    if at(last) >= 0 || at(gold) >= 0 {
        return Err(Error::Invalid("AV1 references"));
    }
    let mut refs = [None; 8];
    let mut used = [false; 8];
    (refs[LAST], refs[GOLDEN]) = (Some(last), Some(gold));
    (used[last], used[gold]) = (true, true);
    let take = |used: &mut [bool; 8], r: Option<usize>| {
        if let Some(r) = r {
            used[r] = true;
        }
        r
    };
    // (of equal ones the last for `max_by_key`, the first for `min_by_key`)
    let free = |used: &[bool; 8], later: bool| {
        let used = *used;
        (0..8).filter(move |&i| !used[i] && (at(i) >= 0) == later)
    };
    let r = free(&used, true).max_by_key(|&i| at(i));
    refs[ALTREF] = take(&mut used, r);
    for name in [BWDREF, ALTREF2] {
        let r = free(&used, true).min_by_key(|&i| at(i));
        refs[name] = take(&mut used, r);
    }
    for name in [LAST2, LAST3, BWDREF, ALTREF2, ALTREF] {
        if refs[name].is_none() {
            let r = free(&used, false).max_by_key(|&i| at(i));
            refs[name] = take(&mut used, r);
        }
    }
    let first = (0..8).min_by_key(|&i| at(i)).unwrap_or(0);
    Ok(std::array::from_fn(|i| refs[i + 1].unwrap_or(first)))
}

pub fn inverse_recenter(r: i32, v: i32) -> i32 {
    if v > 2 * r {
        v
    } else if v & 1 == 1 {
        r - ((v + 1) >> 1)
    } else {
        r + (v >> 1)
    }
}

fn signed_subexp(b: &mut Bits, low: i32, high: i32, r: i32) -> i32 {
    let (mx, r) = (high - low, r - low);
    let (mut i, mut mk) = (0, 0);
    let v = loop {
        let bits = if i > 0 { 2 + i } else { 3 };
        let a = 1 << bits;
        if mx <= mk + 3 * a {
            break b.ns((mx - mk) as u32) as i32 + mk;
        }
        if !b.flag() {
            break b.f(bits) as i32 + mk;
        }
        i += 1;
        mk += a;
    };
    let v = match r << 1 <= mx {
        true => inverse_recenter(r, v),
        false => mx - 1 - inverse_recenter(mx - 1 - r, v),
    };
    v + low
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        let mut b = Bits::new(&[0b1010_0110, 0b0111_1111]);
        assert_eq!((b.f(3), b.su(3), b.ns(5)), (5, 1, 2));
        assert_eq!(inverse_recenter(3, 9), 9);
        assert_eq!((inverse_recenter(3, 1), inverse_recenter(3, 2)), (2, 4));
        b.f(30);
        assert!(b.ok().is_err());
    }
}
