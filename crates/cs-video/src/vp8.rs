//! VP8 video (RFC 6386). Key frames share their tokens, transforms and
//! intra prediction with the lossy WebP decoder in `cs-codec`; this adds
//! motion, the three reference pictures and what is kept between frames.

use super::edge::{self, Limits};
use super::mc::{self, Block, Filter};
use super::{check_size, Decoder, Frame, Matrix, Plane};
use crate::{Error, Result};
use cs_codec::webp::lossy::{
    coeffs_block, idct_add, inverse_wht, load_edges, predict4, predict_square, read_bmode, store,
    BoolDecoder, BPS, OFF,
};
use cs_codec::webp::tables::{AC_QUANT, BMODE_PROBS, COEFF_PROBS, COEFF_UPDATE_PROBS, DC_QUANT};
use std::sync::Arc;

mod encode;
pub use encode::Vp8Encoder;

/// `SIXTAP[eighths]`.
const SIXTAP: [Filter; 8] = [
    [0, 0, 0, 128, 0, 0, 0, 0],
    [0, 0, -6, 123, 12, -1, 0, 0],
    [0, 2, -11, 108, 36, -8, 1, 0],
    [0, 0, -9, 93, 50, -6, 0, 0],
    [0, 3, -16, 77, 77, -16, 3, 0],
    [0, 0, -6, 50, 93, -9, 0, 0],
    [0, 1, -8, 36, 108, -11, 2, 0],
    [0, 0, -1, 12, 123, -6, 0, 0],
];
const BILINEAR: [Filter; 8] = [
    [0, 0, 0, 128, 0, 0, 0, 0],
    [0, 0, 0, 112, 16, 0, 0, 0],
    [0, 0, 0, 96, 32, 0, 0, 0],
    [0, 0, 0, 80, 48, 0, 0, 0],
    [0, 0, 0, 64, 64, 0, 0, 0],
    [0, 0, 0, 48, 80, 0, 0, 0],
    [0, 0, 0, 32, 96, 0, 0, 0],
    [0, 0, 0, 16, 112, 0, 0, 0],
];

const MV_UPDATE: [[u8; 19]; 2] = [
    [
        237, 246, 253, 253, 254, 254, 254, 254, 254, 254, 254, 254, 254, 254, 250, 250, 252, 254,
        254,
    ],
    [
        231, 243, 245, 253, 254, 254, 254, 254, 254, 254, 254, 254, 254, 254, 251, 251, 254, 254,
        254,
    ],
];
const MV_DEFAULT: [[u8; 19]; 2] = [
    [
        162, 128, 225, 146, 172, 147, 214, 39, 156, 128, 129, 132, 75, 145, 178, 206, 239, 254, 254,
    ],
    [
        164, 128, 204, 170, 119, 235, 140, 230, 228, 128, 130, 130, 74, 148, 180, 203, 236, 254,
        254,
    ],
];
/// How likely each kind of vector is, by what the neighbours did.
const MODE_CONTEXTS: [[u8; 4]; 6] = [
    [7, 1, 1, 143],
    [14, 18, 14, 107],
    [135, 64, 57, 68],
    [60, 56, 128, 65],
    [159, 134, 128, 34],
    [234, 188, 128, 28],
];
/// Indexed by above is zero, left is zero, left equals above.
const SPLIT_PROBS: [[u8; 3]; 8] = [
    [147, 136, 18],
    [223, 1, 34],
    [106, 145, 1],
    [208, 1, 1],
    [179, 121, 1],
    [223, 1, 34],
    [179, 121, 1],
    [208, 1, 1],
];
/// Which part each 4×4 block belongs to, for the four ways to split.
const SPLITS: [[u8; 16]; 4] = [
    [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1],
    [0, 0, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1],
    [0, 0, 1, 1, 0, 0, 1, 1, 2, 2, 3, 3, 2, 2, 3, 3],
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
];
const BMODE_INTER: [u8; 9] = [120, 90, 79, 133, 87, 85, 80, 111, 151];

// Intra modes, as cs-codec numbers them.
const DC: u8 = 0;
const TM: u8 = 1;
const VERTICAL: u8 = 2;
const HORIZONTAL: u8 = 3;

/// A motion vector in eighths of a pixel (always even for luma).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Mv {
    x: i16,
    y: i16,
}

impl Mv {
    const ZERO: Mv = Mv { x: 0, y: 0 };

    fn plus(self, o: Mv) -> Mv {
        Mv {
            x: self.x.wrapping_add(o.x),
            y: self.y.wrapping_add(o.y),
        }
    }
}

/// How a macroblock was predicted. The order matters to the loop filter.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Mode {
    /// 4×4 intra blocks.
    Blocks,
    #[default]
    Whole,
    Zero,
    /// Nearest, near or new vector.
    Moved,
    Split,
}

/// What is kept of a macroblock for its neighbours and the loop filter.
#[derive(Clone, Copy, Default)]
struct Mb {
    mode: Mode,
    /// 0 for intra, or the reference: 1 last, 2 golden, 3 alternate.
    reference: u8,
    mv: Mv,
    segment: u8,
    /// Whether it has coefficients.
    coded: bool,
}

/// Which blocks above and to the left have coefficients: 4 of Y, 2 of U,
/// 2 of V and the Y2 block.
type Coded = [bool; 9];

/// The probabilities a frame can change for later ones.
#[derive(Clone)]
struct Probs {
    coeff: [u8; 1056],
    mv: [[u8; 19]; 2],
    y: [u8; 4],
    uv: [u8; 3],
}

impl Default for Probs {
    fn default() -> Self {
        Probs {
            coeff: COEFF_PROBS,
            mv: MV_DEFAULT,
            y: [112, 86, 140, 37],
            uv: [162, 101, 204],
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Segments {
    enabled: bool,
    absolute: bool,
    quant: [i32; 4],
    filter: [i32; 4],
}

#[derive(Clone, Copy, Default)]
struct Quant {
    y1: [i32; 2],
    y2: [i32; 2],
    uv: [i32; 2],
}

impl Quant {
    /// `delta`: of the DC of Y, of the DC and AC of Y2, and of chroma's.
    fn new(q: i32, delta: [i32; 5]) -> Quant {
        let dc = |d: i32| DC_QUANT[(q + d).clamp(0, 127) as usize] as i32;
        let ac = |d: i32| AC_QUANT[(q + d).clamp(0, 127) as usize] as i32;
        let [y1_dc, y2_dc, y2_ac, uv_dc, uv_ac] = delta;
        Quant {
            y1: [dc(y1_dc), ac(0)],
            y2: [dc(y2_dc) * 2, ((ac(y2_ac) * 101581) >> 16).max(8)],
            uv: [dc(uv_dc).min(132), ac(uv_ac)],
        }
    }
}

#[derive(Default)]
pub struct Vp8Decoder {
    /// Last, golden and alternate pictures; empty before the first key frame.
    refs: Option<[Arc<Frame>; 3]>,
    probs: Probs,
    segments: Segments,
    ref_delta: [i32; 4],
    mode_delta: [i32; 4],
    /// For golden and alternate: vectors point the other way.
    sign_bias: [bool; 4],
    width: usize,
    height: usize,
    /// One entry per macroblock, with an empty column before and a row above.
    mbs: Vec<Mb>,
}

/// What one frame's header says, apart from the state above.
struct Header {
    key: bool,
    /// Sub-pixel filters, and whether chroma vectors are whole pixels.
    filters: &'static [Filter; 8],
    whole_chroma: bool,
    segment_probs: Option<[u8; 3]>,
    skip: Option<u8>,
    intra: u8,
    last: u8,
    golden: u8,
}

fn mv_component(br: &mut BoolDecoder, p: &[u8; 19]) -> i16 {
    let mut v = 0i16;
    if br.bool(p[0]) {
        for i in [0, 1, 2, 9, 8, 7, 6, 5, 4] {
            v += (br.bool(p[9 + i]) as i16) << i;
        }
        if v & 0xfff0u16 as i16 == 0 || br.bool(p[12]) {
            v += 8;
        }
    } else {
        let b2 = br.bool(p[2]) as usize;
        let b1 = br.bool(p[3 + 3 * b2]) as usize;
        let b0 = br.bool(p[4 + 3 * b2 + b1]) as usize;
        v = (b2 * 4 + b1 * 2 + b0) as i16;
    }
    if v != 0 && br.bool(p[1]) {
        v = -v;
    }
    v * 2
}

fn read_mv(br: &mut BoolDecoder, p: &[[u8; 19]; 2]) -> Mv {
    let y = mv_component(br, &p[0]);
    let x = mv_component(br, &p[1]);
    Mv { x, y }
}

/// How far (in eighths of a pixel) a macroblock is from the picture's
/// edges: left, top (both zero or less), right, bottom.
#[derive(Clone, Copy)]
struct Room {
    x: (i32, i32),
    y: (i32, i32),
}

impl Room {
    fn new(x: usize, y: usize, w: usize, h: usize) -> Room {
        let span = |p: usize, n: usize| (-(p as i32 * 128), (n - 1 - p) as i32 * 128);
        Room {
            x: span(x, w),
            y: span(y, h),
        }
    }

    /// A predicted vector may point at most 16 pixels outside.
    fn clamp(self, mv: Mv) -> Mv {
        let c = |v: i16, r: (i32, i32)| (v as i32).clamp(r.0 - 128, r.1 + 128) as i16;
        Mv {
            x: c(mv.x, self.x),
            y: c(mv.y, self.y),
        }
    }

    /// The vector really used: one that ends more than 18 or 19 pixels
    /// outside becomes 16.
    fn limit(self, mv: Mv, scale: i32) -> Mv {
        let c = |v: i16, r: (i32, i32)| {
            let far = v as i32 * scale;
            if far < r.0 - 152 {
                ((r.0 - 128) / scale) as i16
            } else if far > r.1 + 144 {
                ((r.1 + 128) / scale) as i16
            } else {
                v
            }
        };
        Mv {
            x: c(mv.x, self.x),
            y: c(mv.y, self.y),
        }
    }
}

impl Decoder for Vp8Decoder {
    fn reset(&mut self) {
        self.refs = None;
    }

    fn decode(&mut self, data: &[u8], out: &mut Vec<Arc<Frame>>) -> Result<()> {
        if data.is_empty() {
            // a dropped frame: the last picture again
            out.extend(self.refs.as_ref().map(|r| r[0].clone()));
            return Ok(());
        }
        let &[a, b, c, ..] = data else {
            return Err(Error::Invalid("VP8 frame header"));
        };
        let tag = a as usize | (b as usize) << 8 | (c as usize) << 16;
        let key = tag & 1 == 0;
        let version = (tag >> 1) & 7;
        let show = (tag >> 4) & 1 == 1;
        let mut rest = &data[3..];
        if key {
            let Some((head, body)) = rest.split_first_chunk::<7>() else {
                return Err(Error::Invalid("VP8 key frame header"));
            };
            if head[..3] != [0x9d, 0x01, 0x2a] {
                return Err(Error::Invalid("VP8 start code"));
            }
            let side = |i: usize| u16::from_le_bytes([head[i], head[i + 1]]) as u32 & 0x3fff;
            let (w, h) = (side(3), side(5));
            check_size(w, h)?;
            self.start(w as usize, h as usize);
            rest = body;
        } else if self.refs.is_none() {
            return Err(Error::Invalid("VP8 without a key frame"));
        }
        let Some((first, after)) = rest.split_at_checked(tag >> 5) else {
            return Err(Error::Invalid("VP8 partition size"));
        };
        let frame = self.frame(key, version, first, after)?;
        if show {
            out.push(frame);
        }
        Ok(())
    }
}

impl Vp8Decoder {
    /// Back to the defaults, for a key frame.
    fn start(&mut self, width: usize, height: usize) {
        let mut mbs = std::mem::take(&mut self.mbs);
        let n = (width.div_ceil(16) + 1) * (height.div_ceil(16) + 1);
        mbs.clear();
        mbs.resize(n, Mb::default());
        *self = Vp8Decoder {
            width,
            height,
            mbs,
            ..Default::default()
        };
    }

    /// Decode a frame and make it a reference as its header asks.
    fn frame(
        &mut self,
        key: bool,
        version: usize,
        first: &[u8],
        after: &[u8],
    ) -> Result<Arc<Frame>> {
        let mut br = BoolDecoder::new(first);
        let br = &mut br;
        if key {
            br.literal(2); // colour space, clamping
        }
        let segment_probs = self.read_segments(br);
        let simple = br.bool(128);
        let level = br.literal(6) as i32;
        let sharpness = br.literal(3) as i32;
        let deltas = br.bool(128);
        if deltas && br.bool(128) {
            for d in self.ref_delta.iter_mut().chain(&mut self.mode_delta) {
                if br.bool(128) {
                    *d = br.signed(6);
                }
            }
        }
        let mut parts = partitions(after, 1 << br.literal(2))?;
        let quant = self.read_quant(br);
        // what becomes golden and alternate: 0 nothing, 1 last, 2 the other,
        // 3 this frame
        let (mut golden, mut alternate) = (3, 3);
        if !key {
            let (g, a) = (br.bool(128), br.bool(128));
            if !g {
                golden = br.literal(2);
            }
            if !a {
                alternate = br.literal(2);
            }
            if (!g && golden == 3) || (!a && alternate == 3) {
                return Err(Error::Invalid("VP8 reference update"));
            }
            self.sign_bias[2] = br.bool(128);
            self.sign_bias[3] = br.bool(128);
        }
        let saved = (!br.bool(128)).then(|| self.probs.clone());
        let refresh_last = key || br.bool(128);
        for (p, &u) in self.probs.coeff.iter_mut().zip(&COEFF_UPDATE_PROBS) {
            if br.bool(u) {
                *p = br.literal(8) as u8;
            }
        }
        let head = self.read_mode_probs(br, key, version, segment_probs);

        let (mw, mh) = (self.width.div_ceil(16), self.height.div_ceil(16));
        let mut frame = Frame {
            width: self.width,
            height: self.height,
            planes: [
                Plane::new(mw * 16, mh * 16),
                Plane::new(mw * 8, mh * 8),
                Plane::new(mw * 8, mh * 8),
            ],
            subsample: (true, true),
            matrix: Matrix::Bt601,
            full_range: false,
        };
        let filter = LoopFilter {
            simple,
            key,
            sharpness,
            levels: self.filter_levels(level, deltas),
        };
        let mut above = Above {
            modes: vec![[DC; 4]; mw],
            mvs: vec![[Mv::ZERO; 4]; mw],
            coded: vec![[false; 9]; mw],
        };
        let n = parts.len();
        for y in 0..mh {
            self.row(
                &head,
                &quant,
                br,
                &mut parts[y % n],
                &mut above,
                &mut frame,
                y,
            );
            // a row behind, because prediction reads unfiltered pixels
            if level > 0 && y > 0 {
                filter.row(&mut frame, self.mb_row(y - 1), y - 1);
            }
        }
        if level > 0 {
            filter.row(&mut frame, self.mb_row(mh - 1), mh - 1);
        }
        if let Some(p) = saved {
            self.probs = p;
        }

        let frame = Arc::new(frame);
        let refs = self
            .refs
            .get_or_insert_with(|| [frame.clone(), frame.clone(), frame.clone()]);
        match alternate {
            1 => refs[2] = refs[0].clone(),
            2 => refs[2] = refs[1].clone(),
            _ => {}
        }
        match golden {
            1 => refs[1] = refs[0].clone(),
            2 => refs[1] = refs[2].clone(),
            3 => refs[1] = frame.clone(),
            _ => {}
        }
        if alternate == 3 {
            refs[2] = frame.clone();
        }
        if refresh_last {
            refs[0] = frame.clone();
        }
        Ok(frame)
    }
}

/// The coefficient partitions; macroblock rows take turns reading them.
fn partitions(data: &[u8], n: usize) -> Result<Vec<BoolDecoder<'_>>> {
    let (sizes, mut data) = data
        .split_at_checked(3 * (n - 1))
        .ok_or(Error::Invalid("VP8 partitions"))?;
    let mut parts = Vec::with_capacity(n);
    for s in sizes.chunks_exact(3) {
        let size = s[0] as usize | (s[1] as usize) << 8 | (s[2] as usize) << 16;
        let (part, rest) = data.split_at(size.min(data.len()));
        parts.push(BoolDecoder::new(part));
        data = rest;
    }
    parts.push(BoolDecoder::new(data));
    Ok(parts)
}

impl Vp8Decoder {
    /// Segment settings; returns the tree when the frame has a new map.
    fn read_segments(&mut self, br: &mut BoolDecoder) -> Option<[u8; 3]> {
        let s = &mut self.segments;
        s.enabled = br.bool(128);
        if !s.enabled {
            return None;
        }
        let map = br.bool(128);
        if br.bool(128) {
            s.absolute = br.bool(128);
            s.quant = std::array::from_fn(|_| br.flag_then_signed(7));
            s.filter = std::array::from_fn(|_| br.flag_then_signed(6));
        }
        map.then(|| {
            std::array::from_fn(|_| {
                if br.bool(128) {
                    br.literal(8) as u8
                } else {
                    255
                }
            })
        })
    }

    fn read_quant(&self, br: &mut BoolDecoder) -> [Quant; 4] {
        let base = br.literal(7) as i32;
        let delta = std::array::from_fn(|_| br.flag_then_signed(4));
        std::array::from_fn(|s| {
            let q = match self.segments {
                Segments { enabled: false, .. } => base,
                Segments { absolute: true, .. } => self.segments.quant[s],
                _ => base + self.segments.quant[s],
            }
            .clamp(0, 127);
            Quant::new(q, delta)
        })
    }

    /// The rest of the header, from the skip probability on.
    fn read_mode_probs(
        &mut self,
        br: &mut BoolDecoder,
        key: bool,
        version: usize,
        segment_probs: Option<[u8; 3]>,
    ) -> Header {
        let byte = |br: &mut BoolDecoder| br.literal(8) as u8;
        let mut h = Header {
            key,
            filters: if (1..4).contains(&version) {
                &BILINEAR
            } else {
                &SIXTAP
            },
            whole_chroma: version == 3,
            segment_probs,
            skip: br.bool(128).then(|| byte(br)),
            intra: 0,
            last: 0,
            golden: 0,
        };
        if key {
            return h;
        }
        h.intra = byte(br);
        h.last = byte(br);
        h.golden = byte(br);
        if br.bool(128) {
            self.probs.y = std::array::from_fn(|_| byte(br));
        }
        if br.bool(128) {
            self.probs.uv = std::array::from_fn(|_| byte(br));
        }
        let mvs = self.probs.mv.as_flattened_mut();
        for (p, &u) in mvs.iter_mut().zip(MV_UPDATE.as_flattened()) {
            if br.bool(u) {
                *p = (br.literal(7) as u8 * 2).max(1);
            }
        }
        h
    }

    /// Filter levels by segment, reference and [`Mode`].
    fn filter_levels(&self, level: i32, deltas: bool) -> [[[u8; 5]; 4]; 4] {
        let s = &self.segments;
        std::array::from_fn(|seg| {
            let base = match s {
                Segments { enabled: false, .. } => level,
                Segments { absolute: true, .. } => s.filter[seg],
                _ => level + s.filter[seg],
            }
            .clamp(0, 63);
            std::array::from_fn(|reference| {
                std::array::from_fn(|mode| {
                    let mut l = base;
                    if deltas {
                        l += self.ref_delta[reference];
                        l += match mode {
                            0 => self.mode_delta[0],
                            1 => 0,
                            m => self.mode_delta[m - 1],
                        };
                    }
                    l.clamp(0, 63) as u8
                })
            })
        })
    }

    /// The macroblocks of a row, without the border one.
    fn mb_row(&self, y: usize) -> &[Mb] {
        let n = self.width.div_ceil(16);
        &self.mbs[(y + 1) * (n + 1) + 1..][..n]
    }

    /// Read and reconstruct a row of macroblocks.
    #[allow(clippy::too_many_arguments)]
    fn row(
        &mut self,
        head: &Header,
        quant: &[Quant; 4],
        br: &mut BoolDecoder,
        tokens: &mut BoolDecoder,
        above: &mut Above,
        frame: &mut Frame,
        y: usize,
    ) {
        let (mw, mh) = (self.width.div_ceil(16), self.height.div_ceil(16));
        let mut left = Left {
            modes: [DC; 4],
            mvs: [Mv::ZERO; 4],
            coded: [false; 9],
        };
        let mut coeffs = [0i16; 384];
        for x in 0..mw {
            let at = (y + 1) * (mw + 1) + x + 1;
            let mut mb = Mb {
                segment: self.mbs[at].segment,
                ..Default::default()
            };
            if let Some(p) = head.segment_probs {
                let high = br.bool(p[0]) as usize;
                mb.segment = (2 * high) as u8 + br.bool(p[1 + high]) as u8;
            }
            let skip = head.skip.is_some_and(|p| br.bool(p));
            let mut modes = Modes {
                y: DC,
                uv: DC,
                blocks: [DC; 16],
                mvs: [Mv::ZERO; 16],
                split: 0,
            };
            let room = Room::new(x, y, mw, mh);
            if head.key {
                read_key_modes(
                    br,
                    &mut mb,
                    &mut modes,
                    &mut above.modes[x],
                    &mut left.modes,
                );
            } else if br.bool(head.intra) {
                self.read_vectors(
                    br,
                    head,
                    at,
                    room,
                    &mut mb,
                    &mut modes,
                    &above.mvs[x],
                    &left,
                );
            } else {
                read_intra_modes(br, &self.probs, &mut mb, &mut modes);
            }
            above.mvs[x].copy_from_slice(&modes.mvs[12..]);
            left.mvs = [3, 7, 11, 15].map(|i| modes.mvs[i]);

            let whole = !matches!(mb.mode, Mode::Blocks | Mode::Split);
            let mut nonzero = [false; 24];
            if skip {
                for c in [&mut above.coded[x], &mut left.coded] {
                    let y2 = c[8];
                    *c = [false; 9];
                    c[8] = y2 && !whole;
                }
            } else {
                coeffs.fill(0);
                mb.coded = read_coeffs(
                    tokens,
                    &self.probs.coeff,
                    &quant[mb.segment as usize],
                    whole,
                    (&mut above.coded[x], &mut left.coded),
                    &mut coeffs,
                    &mut nonzero,
                );
            }
            self.mbs[at] = mb;
            self.reconstruct(head, frame, (x, y), &mb, &modes, room, &coeffs, &nonzero);
        }
    }

    /// The modes of a macroblock predicted from another picture.
    #[allow(clippy::too_many_arguments)]
    fn read_vectors(
        &self,
        br: &mut BoolDecoder,
        head: &Header,
        at: usize,
        room: Room,
        mb: &mut Mb,
        modes: &mut Modes,
        above: &[Mv; 4],
        left: &Left,
    ) {
        mb.reference = if br.bool(head.last) {
            2 + br.bool(head.golden) as u8
        } else {
            1
        };
        let near = self.near(at, room, mb.reference);
        let p = |i: usize| MODE_CONTEXTS[near.count[i] as usize][i];
        if !br.bool(p(0)) {
            mb.mode = Mode::Zero;
            return;
        }
        mb.mode = Mode::Moved;
        if !br.bool(p(1)) {
            mb.mv = near.mv[1];
        } else if !br.bool(p(2)) {
            mb.mv = near.mv[2];
        } else {
            let best = near.mv[0];
            if br.bool(p(3)) {
                mb.mode = Mode::Split;
                self.read_split(br, best, modes, above, left);
                mb.mv = modes.mvs[15];
                return;
            }
            mb.mv = best.plus(read_mv(br, &self.probs.mv));
        }
        modes.mvs = [mb.mv; 16];
    }

    /// What the macroblocks above and to the left moved by.
    fn near(&self, at: usize, room: Room, reference: u8) -> Near {
        // most common first; `count[0]` is for zero
        let stride = self.width.div_ceil(16) + 1;
        let around = [at - stride, at - 1, at - stride - 1].map(|i| &self.mbs[i]);
        let mut near = [Mv::ZERO; 4];
        let mut count = [0u8; 4];
        let mut n = 0;
        for (m, weight) in around.iter().zip([2, 2, 1]) {
            if m.reference == 0 {
                continue;
            }
            if m.mv == Mv::ZERO {
                count[0] += weight;
                continue;
            }
            let mut mv = m.mv;
            if self.sign_bias[m.reference as usize] != self.sign_bias[reference as usize] {
                mv = Mv {
                    x: mv.x.wrapping_neg(),
                    y: mv.y.wrapping_neg(),
                };
            }
            if n == 0 || mv != near[n] {
                n += 1;
                near[n] = mv;
            }
            count[n] += weight;
        }
        if count[3] > 0 && near[n] == near[1] {
            count[1] += 1;
        }
        if count[2] > count[1] {
            count.swap(1, 2);
            near.swap(1, 2);
        }
        let split = |m: &Mb| (m.mode == Mode::Split) as u8;
        count[3] = (split(around[0]) + split(around[1])) * 2 + split(around[2]);
        near[0] = near[(count[1] >= count[0]) as usize];
        Near {
            mv: [near[0], near[1], near[2]].map(|mv| room.clamp(mv)),
            count,
        }
    }

    fn read_split(
        &self,
        br: &mut BoolDecoder,
        best: Mv,
        modes: &mut Modes,
        above: &[Mv; 4],
        left: &Left,
    ) {
        modes.split = if !br.bool(110) {
            3
        } else if !br.bool(111) {
            2
        } else {
            br.bool(150) as usize
        };
        let parts = &SPLITS[modes.split];
        for part in 0..[2, 2, 4, 16][modes.split] {
            let first = parts.iter().position(|&p| p == part).unwrap_or(0);
            let l = if first % 4 == 0 {
                left.mvs[first / 4]
            } else {
                modes.mvs[first - 1]
            };
            let a = if first < 4 {
                above[first]
            } else {
                modes.mvs[first - 4]
            };
            let ctx =
                (a == Mv::ZERO) as usize * 4 + (l == Mv::ZERO) as usize * 2 + (l == a) as usize;
            let p = &SPLIT_PROBS[ctx];
            let mv = if !br.bool(p[0]) {
                l
            } else if !br.bool(p[1]) {
                a
            } else if !br.bool(p[2]) {
                Mv::ZERO
            } else {
                best.plus(read_mv(br, &self.probs.mv))
            };
            for (m, &p) in modes.mvs.iter_mut().zip(parts) {
                if p == part {
                    *m = mv;
                }
            }
        }
    }

    /// Predict a macroblock and add its coefficients.
    #[allow(clippy::too_many_arguments)]
    fn reconstruct(
        &self,
        head: &Header,
        frame: &mut Frame,
        (x, y): (usize, usize),
        mb: &Mb,
        modes: &Modes,
        room: Room,
        coeffs: &[i16; 384],
        nonzero: &[bool; 24],
    ) {
        let mut ws = self.predict(head, frame, (x, y), mb, modes, room);
        let block = |n: usize| &coeffs[n * 16..n * 16 + 16];
        let [wy, wu, wv] = &mut ws;
        if mb.mode == Mode::Blocks {
            above_right(wy, &frame.planes[0], x, y);
        }
        for n in 0..16 {
            let d = OFF + (n / 4) * 4 * BPS + (n % 4) * 4;
            if mb.mode == Mode::Blocks {
                predict4(wy, d, modes.blocks[n]);
            }
            if nonzero[n] {
                idct_add(block(n), wy, d);
            }
        }
        for (w, base) in [(wu, 16), (wv, 20)] {
            for n in 0..4 {
                if nonzero[base + n] {
                    idct_add(block(base + n), w, OFF + (n / 2) * 4 * BPS + (n % 2) * 4);
                }
            }
        }
        for (i, (w, p)) in ws.iter().zip(&mut frame.planes).enumerate() {
            store(w, &mut p.data, p.stride, x, y, if i == 0 { 16 } else { 8 });
        }
    }

    /// The prediction of a macroblock, without 4×4 intra blocks.
    fn predict(
        &self,
        head: &Header,
        frame: &Frame,
        (x, y): (usize, usize),
        mb: &Mb,
        modes: &Modes,
        room: Room,
    ) -> [[u8; BPS * 17]; 3] {
        let mut ws = [[0u8; BPS * 17]; 3];
        let reference = match (&self.refs, mb.reference) {
            (Some(r), n @ 1..) => Some(&r[n as usize - 1]),
            _ => None,
        };
        if let Some(r) = reference {
            motion(head, r, (x, y), mb, modes, room, &mut ws);
        } else {
            for (i, (w, p)) in ws.iter_mut().zip(&frame.planes).enumerate() {
                let size = if i == 0 { 16 } else { 8 };
                load_edges(w, &p.data, p.stride, x, y, size);
                if i > 0 {
                    predict_square(w, size, modes.uv, x, y);
                } else if mb.mode != Mode::Blocks {
                    predict_square(w, size, modes.y, x, y);
                }
            }
        }
        ws
    }
}

/// What the macroblocks above leave, by column.
struct Above {
    modes: Vec<[u8; 4]>,
    mvs: Vec<[Mv; 4]>,
    coded: Vec<Coded>,
}

/// What the macroblock to the left leaves.
struct Left {
    modes: [u8; 4],
    mvs: [Mv; 4],
    coded: Coded,
}

/// The vectors a macroblock can take over.
struct Near {
    /// What a new vector is relative to, the nearest and the next.
    mv: [Mv; 3],
    /// Contexts for the four choices.
    count: [u8; 4],
}

/// The prediction of one macroblock in detail.
struct Modes {
    y: u8,
    uv: u8,
    blocks: [u8; 16],
    mvs: [Mv; 16],
    split: usize,
}

fn read_key_modes(
    br: &mut BoolDecoder,
    mb: &mut Mb,
    m: &mut Modes,
    above: &mut [u8; 4],
    left: &mut [u8; 4],
) {
    if br.bool(145) {
        m.y = if br.bool(156) {
            [HORIZONTAL, TM][br.bool(128) as usize]
        } else {
            [DC, VERTICAL][br.bool(163) as usize]
        };
        *above = [m.y; 4];
        *left = [m.y; 4];
    } else {
        mb.mode = Mode::Blocks;
        for (n, b) in m.blocks.iter_mut().enumerate() {
            let (a, l) = (&mut above[n % 4], &mut left[n / 4]);
            let base = (*a as usize * 10 + *l as usize) * 9;
            *b = read_bmode(br, &BMODE_PROBS[base..base + 9]);
            (*a, *l) = (*b, *b);
        }
    }
    m.uv = read_chroma_mode(br, &[142, 114, 183]);
}

fn read_intra_modes(br: &mut BoolDecoder, p: &Probs, mb: &mut Mb, m: &mut Modes) {
    if !br.bool(p.y[0]) {
        m.y = DC;
    } else if !br.bool(p.y[1]) {
        m.y = [VERTICAL, HORIZONTAL][br.bool(p.y[2]) as usize];
    } else if !br.bool(p.y[3]) {
        m.y = TM;
    } else {
        mb.mode = Mode::Blocks;
        m.blocks = std::array::from_fn(|_| read_bmode(br, &BMODE_INTER));
    }
    m.uv = read_chroma_mode(br, &p.uv);
}

fn read_chroma_mode(br: &mut BoolDecoder, p: &[u8; 3]) -> u8 {
    if !br.bool(p[0]) {
        DC
    } else if !br.bool(p[1]) {
        VERTICAL
    } else if !br.bool(p[2]) {
        HORIZONTAL
    } else {
        TM
    }
}

/// Read a macroblock's coefficients. Returns whether there are any.
fn read_coeffs(
    br: &mut BoolDecoder,
    probs: &[u8; 1056],
    q: &Quant,
    whole: bool,
    (above, left): (&mut Coded, &mut Coded),
    coeffs: &mut [i16; 384],
    nonzero: &mut [bool; 24],
) -> bool {
    let mut any = false;
    let (mut first, mut kind) = (0, 3);
    if whole {
        let mut dc = [0i16; 16];
        let ctx = above[8] as usize + left[8] as usize;
        let coded = coeffs_block(br, probs, 1, ctx, q.y2, 0, &mut dc) > 0;
        (above[8], left[8]) = (coded, coded);
        if coded {
            inverse_wht(&dc, coeffs);
        }
        any = coded;
        (first, kind) = (1, 0);
    }
    for n in 0..24 {
        // where the flags of this block's column and row are
        let (a, l) = match n {
            0..16 => (n % 4, n / 4),
            _ => (
                4 + (n - 16) / 4 * 2 + n % 2,
                4 + (n - 16) / 4 * 2 + n / 2 % 2,
            ),
        };
        if n == 16 {
            (first, kind) = (0, 2);
        }
        let q = if n < 16 { q.y1 } else { q.uv };
        let ctx = above[a] as usize + left[l] as usize;
        let b = &mut coeffs[n * 16..n * 16 + 16];
        let end = coeffs_block(br, probs, kind, ctx, q, first, b);
        let coded = end > first;
        (above[a], left[l]) = (coded, coded);
        any |= coded;
        nonzero[n] = coded || b[0] != 0;
    }
    any
}

/// The four pixels above and to the right of the macroblock, which all the
/// 4×4 blocks on its right side see.
fn above_right(ws: &mut [u8], p: &Plane, x: usize, y: usize) {
    let mut v = [127; 4];
    if y > 0 {
        let row = &p.data[(y * 16 - 1) * p.stride..][..p.stride];
        v = match row.get(x * 16 + 16..x * 16 + 20) {
            Some(r) => [r[0], r[1], r[2], r[3]],
            None => [row[x * 16 + 15]; 4],
        };
    }
    for r in [0, 4, 8, 12] {
        ws[OFF + 16 + r * BPS - BPS..][..4].copy_from_slice(&v);
    }
}

/// Predict a macroblock from the picture `r`.
fn motion(
    head: &Header,
    r: &Frame,
    (x, y): (usize, usize),
    mb: &Mb,
    modes: &Modes,
    room: Room,
    ws: &mut [[u8; BPS * 17]; 3],
) {
    let mut one = |plane: usize, dx: usize, dy: usize, size: usize, mv: Mv| {
        let mb_size = if plane == 0 { 16 } else { 8 };
        let f = |v: i16| (v & 7 != 0).then(|| &head.filters[(v & 7) as usize]);
        let b = Block {
            x: (x * mb_size + dx) as isize + (mv.x >> 3) as isize,
            y: (y * mb_size + dy) as isize + (mv.y >> 3) as isize,
            w: size,
            h: size,
        };
        let dst = &mut ws[plane][OFF + dy * BPS + dx..];
        mc::predict::<false>(&r.planes[plane], b, f(mv.x), f(mv.y), dst, BPS);
    };
    let whole = |v: i32| if head.whole_chroma { v & !7 } else { v } as i16;
    if mb.mode != Mode::Split {
        let mv = room.limit(mb.mv, 1);
        one(0, 0, 0, 16, mv);
        // half, rounded away from zero
        let half = |v: i16| whole((v as i32 + if v < 0 { -1 } else { 1 }) / 2);
        let mv = Mv {
            x: half(mv.x),
            y: half(mv.y),
        };
        one(1, 0, 0, 8, mv);
        one(2, 0, 0, 8, mv);
        return;
    }
    let step = if modes.split < 3 { 2 } else { 1 };
    for by in (0..4).step_by(step) {
        for bx in (0..4).step_by(step) {
            let mv = room.limit(modes.mvs[by * 4 + bx], 1);
            one(0, bx * 4, by * 4, step * 4, mv);
        }
    }
    for by in 0..2 {
        for bx in 0..2 {
            let four = [0, 1, 4, 5].map(|i| modes.mvs[by * 8 + bx * 2 + i]);
            let mean = |f: fn(&Mv) -> i16| {
                let sum: i32 = four.iter().map(|m| f(m) as i32).sum();
                whole((sum + if sum < 0 { -4 } else { 4 }) / 8)
            };
            let mv = Mv {
                x: mean(|m| m.x),
                y: mean(|m| m.y),
            };
            let mv = room.limit(mv, 2);
            one(1, bx * 4, by * 4, 4, mv);
            one(2, bx * 4, by * 4, 4, mv);
        }
    }
}

struct LoopFilter {
    simple: bool,
    key: bool,
    sharpness: i32,
    levels: [[[u8; 5]; 4]; 4],
}

impl LoopFilter {
    fn row(&self, f: &mut Frame, mbs: &[Mb], y: usize) {
        for (x, mb) in mbs.iter().enumerate() {
            let level = self.levels[mb.segment as usize][mb.reference as usize][mb.mode as usize];
            if level > 0 {
                let inside = mb.coded || matches!(mb.mode, Mode::Blocks | Mode::Split);
                self.macroblock(f, x, y, level as i16, inside);
            }
        }
    }

    fn macroblock(&self, f: &mut Frame, x: usize, y: usize, level: i16, inside: bool) {
        let s = self.sharpness as i16;
        let mut inner = level >> (s > 0) as i16 >> (s > 4) as i16;
        if s > 0 {
            inner = inner.min(9 - s);
        }
        let inner = inner.max(1);
        let high = match (level, self.key) {
            (40.., true) => 2,
            (15.., true) => 1,
            (40.., false) => 3,
            (20.., false) => 2,
            (15.., false) => 1,
            _ => 0,
        };
        let inside_limits = Limits {
            edge: 2 * level + inner,
            inner,
            high,
        };
        let outside = Limits {
            edge: inside_limits.edge + 4,
            ..inside_limits
        };
        let planes = if self.simple { 1 } else { 3 };
        for (i, p) in f.planes.iter_mut().take(planes).enumerate() {
            let size = if i == 0 { 16 } else { 8 };
            let stride = p.stride;
            let at = y * size * stride + x * size;
            // left and inner vertical edges, then top and inner horizontal
            for (across, along, first) in [(1, stride, x > 0), (stride, 1, y > 0)] {
                for e in (0..size).step_by(4) {
                    // chroma has one inner edge
                    if (e == 0 && !first) || (e > 0 && !inside) || (size == 8 && e > 4) {
                        continue;
                    }
                    for k in (0..size).step_by(8) {
                        let at = at + e * across + k * along;
                        let l = if e == 0 { outside } else { inside_limits };
                        let d = &mut p.data;
                        if self.simple {
                            edge::vp8_simple(d, at, across, along, l.edge);
                        } else if e == 0 {
                            edge::vp8_macroblock(d, at, across, along, l);
                        } else {
                            edge::filter4(d, at, across, along, l);
                        }
                    }
                }
            }
        }
    }
}
