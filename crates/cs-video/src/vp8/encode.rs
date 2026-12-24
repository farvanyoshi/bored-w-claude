//! The VP8 encoder: one pass, one reference picture, 16×16 blocks. It keeps
//! a decoder, whose pictures and vectors are what the real decoder will
//! have, and shares its prediction and filters.

use super::*;
use cs_codec::webp::lossy::{BANDS, CAT3, CAT4, CAT5, CAT6, ZIGZAG};

/// Never finer than this: the rest is noise.
const MIN_Q: i32 = 4;
/// Seconds between key frames, which players can seek to.
const KEY_EVERY: f64 = 5.0;
/// Vectors further from what the neighbours suggest can't be written.
const FAR: i16 = 2000;

pub struct Vp8Encoder {
    state: Vp8Decoder,
    /// Bits per second.
    rate: f64,
    /// Bits spent over the plan (or under it, if negative).
    debt: f64,
    /// Bits × quantiser step of the last key frame and the last other one.
    weight: [f64; 2],
    q: i32,
    since_key: f64,
}

/// An encoded picture.
pub struct Encoded {
    pub data: Vec<u8>,
    pub key: bool,
}

impl Vp8Encoder {
    pub fn new(bits_per_second: u32) -> Vp8Encoder {
        Vp8Encoder {
            state: Vp8Decoder::default(),
            rate: bits_per_second.max(10_000) as f64,
            debt: 0.0,
            weight: [0.0; 2],
            q: 40,
            since_key: 0.0,
        }
    }

    /// The last picture as a decoder shows it.
    pub fn shown(&self) -> Option<&Arc<Frame>> {
        self.state.refs.as_ref().map(|r| &r[0])
    }

    /// Encode a 4:2:0 picture that is shown for `seconds`. The first one,
    /// one of a new size and one every few seconds is a key frame.
    pub fn encode(&mut self, src: &Frame, seconds: f64, key: bool) -> Result<Encoded> {
        check_size(src.width as u32, src.height as u32)?;
        let blocks = (src.width.div_ceil(16), src.height.div_ceil(16));
        if src.subsample != (true, true)
            || (0..3).any(|i| {
                let size = if i == 0 { 16 } else { 8 };
                let p = &src.planes[i];
                p.width < blocks.0 * size || p.height < blocks.1 * size
            })
        {
            return Err(Error::Invalid("picture format"));
        }
        let seconds = seconds.clamp(0.001, 1.0);
        let same_size = (self.state.width, self.state.height) == (src.width, src.height);
        self.since_key += seconds;
        let key = key || !same_size || self.state.refs.is_none() || self.since_key > KEY_EVERY;
        if key {
            self.since_key = 0.0;
            self.state.start(src.width, src.height);
        }

        let plan = self.rate * seconds;
        let most = if key { self.rate * 0.4 } else { plan * 4.0 };
        let wanted = match key {
            true => most,
            false => plan * (1.0 - self.debt / (self.rate * 0.5)).clamp(0.2, 3.0),
        };
        let kind = !key as usize;
        if self.weight[kind] == 0.0 {
            // a guess, for the first time
            let pixels = (src.width * src.height) as f64;
            self.weight[kind] = pixels * [16.0, 3.0][kind];
        }
        let mut q = self.quantiser(wanted, kind);
        if !key {
            q = q.clamp(self.q - 12, self.q + 24).min(127);
        }
        let mut work = Work::new(&self.state, src, key, q);
        work.analyse();
        let bits = work.size();
        if bits > most * 1.5 && q < 127 {
            // much more than thought (a new scene, say): once again
            self.weight[kind] = bits * step(q);
            let q = self.quantiser(most, kind).max(q + 1);
            work = Work::new(&self.state, src, key, q);
            work.analyse();
        }
        let done = work.finish();
        self.q = done.q;
        let bits = done.data.len() as f64 * 8.0;
        self.weight[kind] = if key {
            bits * step(done.q)
        } else {
            0.5 * self.weight[kind] + 0.5 * bits * step(done.q)
        };
        self.debt = (self.debt + bits - plan).clamp(-0.25 * self.rate, self.rate);
        self.state
            .commit(done.frame, done.mbs, done.coeff, done.deltas, key);
        Ok(Encoded {
            data: done.data,
            key,
        })
    }

    /// The finest quantiser that should fit `bits`.
    fn quantiser(&self, bits: f64, kind: usize) -> i32 {
        (MIN_Q..127)
            .find(|&q| self.weight[kind] / step(q) <= bits)
            .unwrap_or(127)
    }
}

fn step(q: i32) -> f64 {
    AC_QUANT[q as usize] as f64
}

impl Vp8Decoder {
    /// Take over what the decoder will have after this frame.
    fn commit(
        &mut self,
        frame: Frame,
        mbs: Vec<Mb>,
        coeff: [u8; 1056],
        deltas: ([i32; 4], [i32; 4]),
        key: bool,
    ) {
        let frame = Arc::new(frame);
        match &mut self.refs {
            Some(r) if !key => r[0] = frame,
            r => *r = Some([frame.clone(), frame.clone(), frame]),
        }
        self.mbs = mbs;
        self.probs.coeff = coeff;
        (self.ref_delta, self.mode_delta) = deltas;
    }
}

/// How a macroblock is written.
struct Choice {
    y: u8,
    uv: u8,
    near: Near,
}

/// A bit to write: with the probability of this number, or, from `FIXED`
/// on, with a probability itself.
type Token = (u16, bool);
const FIXED: u16 = 2000;

/// One try at one frame.
struct Work<'a> {
    state: Vp8Decoder,
    src: &'a Frame,
    head: Header,
    q: i32,
    quant: Quant,
    /// What a bit is worth in differences of pixels.
    lambda: u32,
    /// Without the filter, for now.
    frame: Frame,
    choices: Vec<Choice>,
    tokens: Vec<Token>,
}

struct Done {
    data: Vec<u8>,
    frame: Frame,
    mbs: Vec<Mb>,
    coeff: [u8; 1056],
    deltas: ([i32; 4], [i32; 4]),
    q: i32,
}

impl<'a> Work<'a> {
    fn new(state: &Vp8Decoder, src: &'a Frame, key: bool, q: i32) -> Work<'a> {
        let (mw, mh) = (src.width.div_ceil(16), src.height.div_ceil(16));
        Work {
            state: Vp8Decoder {
                refs: state.refs.clone(),
                probs: state.probs.clone(),
                mbs: state.mbs.clone(),
                ..*state
            },
            src,
            head: Header {
                key,
                filters: &SIXTAP,
                whole_chroma: false,
                segment_probs: None,
                skip: None,
                intra: 0,
                last: 0,
                golden: 0,
            },
            q,
            quant: Quant::new(q, [0; 5]),
            lambda: 2 + step(q) as u32 / 10,
            frame: Frame {
                width: src.width,
                height: src.height,
                planes: [
                    Plane::new(mw * 16, mh * 16),
                    Plane::new(mw * 8, mh * 8),
                    Plane::new(mw * 8, mh * 8),
                ],
                subsample: (true, true),
                ..Default::default()
            },
            choices: Vec::with_capacity(mw * mh),
            tokens: Vec::new(),
        }
    }

    /// Choose how to predict each macroblock, and make its tokens.
    fn analyse(&mut self) {
        let (mw, mh) = (self.src.width.div_ceil(16), self.src.height.div_ceil(16));
        let mut above = vec![[false; 9]; mw];
        for y in 0..mh {
            let mut left = [false; 9];
            for x in 0..mw {
                let at = (y + 1) * (mw + 1) + x + 1;
                let room = Room::new(x, y, mw, mh);
                let (mut mb, choice) = self.choose((x, y), at, room);
                let modes = Modes {
                    y: choice.y,
                    uv: choice.uv,
                    blocks: [DC; 16],
                    mvs: [mb.mv; 16],
                    split: 0,
                };
                let ws = self
                    .state
                    .predict(&self.head, &self.frame, (x, y), &mb, &modes, room);
                let levels = match mb.reference > 0 && self.is_close(&ws, (x, y)) {
                    true => [[0; 16]; 25],
                    false => self.transform(&ws, (x, y)),
                };
                let (coeffs, nonzero) = self.restore(&levels);
                mb.coded = levels.as_flattened().iter().any(|&l| l != 0);
                if mb.coded {
                    self.tokenise(&levels, &mut above[x], &mut left);
                } else {
                    (above[x], left) = ([false; 9], [false; 9]);
                }
                self.state.mbs[at] = mb;
                self.state.reconstruct(
                    &self.head,
                    &mut self.frame,
                    (x, y),
                    &mb,
                    &modes,
                    room,
                    &coeffs,
                    &nonzero,
                );
                self.choices.push(choice);
            }
        }
    }

    /// The best prediction by the sum of absolute differences.
    fn choose(&self, (x, y): (usize, usize), at: usize, room: Room) -> (Mb, Choice) {
        let near = self.state.near(at, room, 1);
        let mut mb = Mb::default();
        let src = &self.src.planes[0];
        let src = &src.data[y * 16 * src.stride + x * 16..];
        let stride = self.src.planes[0].stride;
        let mut best = u32::MAX;
        if !self.head.key {
            let mut s = Search {
                src: (src, stride),
                old: &self.state.refs.as_ref().expect("a key frame came first")[0].planes[0],
                at: (x * 16, y * 16),
                room,
                near: &near,
                lambda: self.lambda,
                best: (Mv::ZERO, u32::MAX),
            };
            // where it was last time, too
            s.run([Mv::ZERO, near.mv[1], near.mv[2], self.state.mbs[at].mv]);
            best = s.best.1;
            mb.reference = 1;
            mb.mv = s.best.0;
            mb.mode = if mb.mv == Mv::ZERO {
                Mode::Zero
            } else {
                Mode::Moved
            };
        }
        let mut choice = Choice {
            y: DC,
            uv: DC,
            near,
        };
        // no need to look further when little is left
        if best > 256 * 2 {
            let extra = if self.head.key { 0 } else { 40 * self.lambda };
            let (y_mode, cost) = self.intra(0, (x, y));
            if cost.saturating_add(extra) < best {
                mb = Mb::default();
                choice.y = y_mode;
            }
        }
        if mb.reference == 0 {
            choice.uv = self.intra(1, (x, y)).0;
        }
        (mb, choice)
    }

    /// The best intra mode for luma or for both chroma planes.
    fn intra(&self, plane: usize, (x, y): (usize, usize)) -> (u8, u32) {
        let mut costs = [2 * self.lambda; 4];
        let size = if plane == 0 { 16 } else { 8 };
        for i in if plane == 0 { 0..1 } else { 1..3 } {
            let (p, s) = (&self.frame.planes[i], &self.src.planes[i]);
            let mut ws = [0u8; BPS * 17];
            load_edges(&mut ws, &p.data, p.stride, x, y, size);
            let src = &s.data[y * size * s.stride + x * size..];
            for mode in [DC, TM, VERTICAL, HORIZONTAL] {
                predict_square(&mut ws, size, mode, x, y);
                costs[mode as usize] += sad((src, s.stride), (&ws[OFF..], BPS), size, size);
            }
        }
        let best = (0..4).min_by_key(|&m| costs[m]).unwrap_or(0);
        (best as u8, costs[best])
    }

    /// Whether nobody would see a difference to the prediction.
    fn is_close(&self, ws: &[[u8; BPS * 17]; 3], (x, y): (usize, usize)) -> bool {
        let squares = self
            .src
            .planes
            .iter()
            .zip(ws)
            .enumerate()
            .map(|(i, (p, w))| {
                let size = if i == 0 { 16 } else { 8 };
                let rows = p.data[y * size * p.stride + x * size..].chunks(p.stride);
                let rows = rows.zip(w[OFF..].chunks(BPS)).take(size);
                rows.map(|(a, b)| {
                    let row = a[..size].iter().zip(&b[..size]);
                    row.map(|(&a, &b)| (a.abs_diff(b) as u32).pow(2))
                        .sum::<u32>()
                })
                .sum::<u32>()
            });
        squares.sum::<u32>() < 384 * 3 / 2
    }

    /// The quantised differences to the prediction: 16 blocks of Y, 4 of U,
    /// 4 of V and Y2, in the order they are written.
    fn transform(&self, ws: &[[u8; BPS * 17]; 3], (x, y): (usize, usize)) -> [[i16; 16]; 25] {
        let mut out = [[0i16; 16]; 25];
        let mut dc = [0i32; 16];
        // rounding down more where nothing else hides it saves bits
        let round = if self.head.key { 3 } else { 2 };
        let quantise = |c: i32, q: i32| {
            let v = (c.abs() + q * round / 8) / q;
            (if c < 0 { -v } else { v }).clamp(-2048, 2048) as i16
        };
        for n in 0..24 {
            let (plane, bx, by, size) = match n {
                0..16 => (0, n % 4, n / 4, 16),
                _ => (1 + (n - 16) / 4, n % 2, (n - 16) % 4 / 2, 8),
            };
            let s = &self.src.planes[plane];
            let from = (y * size + by * 4) * s.stride + x * size + bx * 4;
            let mut d = [0i32; 16];
            for j in 0..4 {
                let a = &s.data[from + j * s.stride..][..4];
                let b = &ws[plane][OFF + (by * 4 + j) * BPS + bx * 4..][..4];
                for i in 0..4 {
                    d[j * 4 + i] = a[i] as i32 - b[i] as i32;
                }
            }
            let c = dct(&d);
            let q = if n < 16 { self.quant.y1 } else { self.quant.uv };
            for (k, &z) in ZIGZAG.iter().enumerate() {
                out[n][k] = quantise(c[z], q[(k > 0) as usize]);
            }
            if n < 16 {
                dc[n] = c[0];
                out[n][0] = 0;
            }
        }
        let c = walsh(&dc);
        for (k, &z) in ZIGZAG.iter().enumerate() {
            out[24][k] = quantise(c[z], self.quant.y2[(k > 0) as usize]);
        }
        out
    }

    /// The coefficients as the decoder will have them.
    fn restore(&self, levels: &[[i16; 16]; 25]) -> ([i16; 384], [bool; 24]) {
        let mut coeffs = [0i16; 384];
        let put = |out: &mut [i16], l: &[i16; 16], q: [i32; 2]| {
            for (k, &z) in ZIGZAG.iter().enumerate() {
                if l[k] != 0 {
                    out[z] = (l[k] as i32).wrapping_mul(q[(k > 0) as usize]) as i16;
                }
            }
        };
        for (n, l) in levels[..24].iter().enumerate() {
            let q = if n < 16 { self.quant.y1 } else { self.quant.uv };
            put(&mut coeffs[n * 16..][..16], l, q);
        }
        if levels[24] != [0; 16] {
            let mut dc = [0i16; 16];
            put(&mut dc, &levels[24], self.quant.y2);
            inverse_wht(&dc, &mut coeffs);
        }
        let nonzero = std::array::from_fn(|n| coeffs[n * 16] != 0 || levels[n] != [0; 16]);
        (coeffs, nonzero)
    }

    /// The counterpart of `read_coeffs`.
    fn tokenise(&mut self, levels: &[[i16; 16]; 25], above: &mut Coded, left: &mut Coded) {
        let ctx = above[8] as usize + left[8] as usize;
        let coded = block_tokens(&mut self.tokens, 1, ctx, 0, &levels[24]);
        (above[8], left[8]) = (coded, coded);
        for (n, l) in levels[..24].iter().enumerate() {
            let (a, b, kind) = match n {
                0..16 => (n % 4, n / 4, 0),
                _ => {
                    let plane = 4 + (n - 16) / 4 * 2;
                    (plane + n % 2, plane + n / 2 % 2, 2)
                }
            };
            let ctx = above[a] as usize + left[b] as usize;
            let first = (kind == 0) as usize;
            let coded = block_tokens(&mut self.tokens, kind, ctx, first, l);
            (above[a], left[b]) = (coded, coded);
        }
    }

    /// About how many bits it takes.
    fn size(&self) -> f64 {
        let bit = |&(p, bit): &Token| {
            let p = match p {
                FIXED.. => (p - FIXED) as u8,
                _ => self.state.probs.coeff[p as usize],
            };
            cost(p, bit)
        };
        self.tokens.iter().map(bit).sum::<f64>() + self.choices.len() as f64
    }

    /// Filter the picture and write the frame.
    fn finish(mut self) -> Done {
        let (mw, mh) = (self.src.width.div_ceil(16), self.src.height.div_ceil(16));
        let mbs = |y: usize| &self.state.mbs[(y + 1) * (mw + 1) + 1..][..mw];
        let count = |f: fn(&Mb) -> bool| -> u32 {
            (0..mh)
                .map(|y| mbs(y).iter().filter(|m| f(m)).count() as u32)
                .sum()
        };
        let all = (mw * mh) as u32;
        let still = count(|m| m.mode == Mode::Zero && !m.coded);
        let coded = count(|m| m.coded);
        let moved = count(|m| m.reference > 0);
        let level = if still == all { 0 } else { self.q * 3 / 8 };
        // What doesn't move isn't filtered again and again.
        let zero = if still * 2 > all { -63 } else { -2 };
        let old = (self.state.ref_delta, self.state.mode_delta);
        self.state.ref_delta = [2, 0, -2, -2];
        self.state.mode_delta = [4, zero, 2, 4];
        let filter = LoopFilter {
            simple: false,
            key: self.head.key,
            sharpness: 0,
            levels: self.state.filter_levels(level, true),
        };

        let coeff = self.best_probs();
        let mut b = BoolEncoder::default();
        if self.head.key {
            b.literal(0, 2);
        }
        b.flag(false); // segments
        b.flag(false); // the simple filter
        b.literal(level as u32, 6);
        b.literal(0, 3);
        b.flag(true);
        b.flag(true);
        let new = (self.state.ref_delta, self.state.mode_delta);
        for (o, n) in old.0.iter().chain(&old.1).zip(new.0.iter().chain(&new.1)) {
            b.flag(o != n);
            if o != n {
                b.literal(n.unsigned_abs(), 6);
                b.flag(*n < 0);
            }
        }
        b.literal(0, 2); // one partition of tokens
        b.literal(self.q as u32, 7);
        b.literal(0, 5);
        if !self.head.key {
            // golden and alternate stay, with the same sign
            b.literal(0, 2);
            b.literal(0, 4);
            b.literal(0, 2);
        }
        b.flag(true); // keep the probabilities
        if !self.head.key {
            b.flag(true); // this is the new last picture
        }
        for ((&new, &old), &u) in coeff
            .iter()
            .zip(&self.state.probs.coeff)
            .zip(&COEFF_UPDATE_PROBS)
        {
            b.bool(new != old, u);
            if new != old {
                b.literal(new as u32, 8);
            }
        }
        let share = |n: u32, of: u32| ((n * 256 + of / 2) / of.max(1)).clamp(1, 255) as u8;
        let skip = share(coded, all);
        b.flag(true);
        b.literal(skip as u32, 8);
        let intra = share(all - moved, all);
        if !self.head.key {
            b.literal(intra as u32, 8);
            b.literal(255, 8); // always the last picture
            b.literal(128, 8);
            b.flag(false);
            b.flag(false);
            for &u in MV_UPDATE.as_flattened() {
                b.bool(false, u);
            }
        }
        for (i, c) in self.choices.iter().enumerate() {
            let mb = &mbs(i / mw)[i % mw];
            b.bool(!mb.coded, skip);
            if self.head.key {
                key_modes(&mut b, c);
            } else if mb.reference == 0 {
                b.bool(false, intra);
                intra_modes(&mut b, &self.state.probs, c);
            } else {
                b.bool(true, intra);
                b.bool(false, 255);
                vector(&mut b, &self.state.probs.mv, mb, &c.near);
            }
        }
        let first = b.finish();
        let mut t = BoolEncoder::default();
        for &(p, bit) in &self.tokens {
            let p = match p {
                FIXED.. => (p - FIXED) as u8,
                _ => coeff[p as usize],
            };
            t.bool(bit, p);
        }
        let second = t.finish();

        let tag = !self.head.key as u32 | 1 << 4 | (first.len() as u32) << 5;
        let mut data = tag.to_le_bytes()[..3].to_vec();
        if self.head.key {
            data.extend([0x9d, 0x01, 0x2a]);
            data.extend((self.src.width as u16).to_le_bytes());
            data.extend((self.src.height as u16).to_le_bytes());
        }
        data.extend(first);
        data.extend(second);

        if level > 0 {
            for y in 0..mh {
                filter.row(&mut self.frame, self.state.mb_row(y), y);
            }
        }
        Done {
            data,
            frame: self.frame,
            mbs: self.state.mbs,
            coeff,
            deltas: new,
            q: self.q,
        }
    }

    /// The probabilities that are worth telling.
    fn best_probs(&self) -> [u8; 1056] {
        let mut seen = vec![[0u32; 2]; 1056];
        for &(p, bit) in &self.tokens {
            if p < FIXED {
                seen[p as usize][bit as usize] += 1;
            }
        }
        std::array::from_fn(|i| {
            let (old, u) = (self.state.probs.coeff[i], COEFF_UPDATE_PROBS[i]);
            let [no, yes] = seen[i].map(|n| n as f64);
            if no + yes == 0.0 {
                return old;
            }
            let new = (256.0 * no / (no + yes)).round().clamp(1.0, 255.0) as u8;
            let bits = |p: u8| no * cost(p, false) + yes * cost(p, true);
            let price = 8.0 + cost(u, true) - cost(u, false);
            if bits(new) + price < bits(old) {
                new
            } else {
                old
            }
        })
    }
}

/// Bits that writing `bit` takes.
fn cost(p: u8, bit: bool) -> f64 {
    static COSTS: std::sync::OnceLock<[f64; 257]> = std::sync::OnceLock::new();
    let c = COSTS.get_or_init(|| std::array::from_fn(|p| -(p.max(1) as f64 / 256.0).log2()));
    c[if bit { 256 - p as usize } else { p as usize }]
}

/// The tokens of one block from position `first` on. Returns whether there
/// was a value. The counterpart of `coeffs_block`.
fn block_tokens(
    out: &mut Vec<Token>,
    kind: usize,
    ctx: usize,
    first: usize,
    levels: &[i16; 16],
) -> bool {
    let at = |n: usize, ctx: usize| (((kind * 8 + BANDS[n]) * 3 + ctx) * 11) as u16;
    let end = levels
        .iter()
        .rposition(|&l| l != 0)
        .map_or(first, |n| n + 1);
    let mut p = at(first, ctx);
    let mut n = first;
    while n < end {
        out.push((p, true));
        while levels[n] == 0 {
            out.push((p + 1, false));
            n += 1;
            p = at(n, 0);
        }
        out.push((p + 1, true));
        let v = levels[n].unsigned_abs();
        out.push((p + 2, v > 1));
        if v > 1 {
            large_value(out, p, v);
        }
        out.push((FIXED + 128, levels[n] < 0));
        n += 1;
        p = at(n, 1 + (v > 1) as usize);
    }
    if n < 16 {
        out.push((p, false));
    }
    end > first
}

fn large_value(out: &mut Vec<Token>, p: u16, v: u16) {
    out.push((p + 3, v > 4));
    if v <= 4 {
        out.push((p + 4, v > 2));
        if v > 2 {
            out.push((p + 5, v == 4));
        }
        return;
    }
    out.push((p + 6, v > 10));
    if v <= 10 {
        out.push((p + 7, v > 6));
        if v <= 6 {
            out.push((FIXED + 159, v == 6));
        } else {
            out.push((FIXED + 165, v > 8));
            out.push((FIXED + 145, v % 2 == 0));
        }
        return;
    }
    let (cat, base, extra) = match v {
        11..19 => (0, 11, CAT3),
        19..35 => (1, 19, CAT4),
        35..67 => (2, 35, CAT5),
        _ => (3, 67, CAT6),
    };
    out.push((p + 8, cat > 1));
    out.push((p + 9 + cat / 2, cat % 2 == 1));
    for (i, &prob) in extra.iter().enumerate() {
        let bit = (v - base) >> (extra.len() - 1 - i) & 1 == 1;
        out.push((FIXED + prob as u16, bit));
    }
}

fn key_modes(b: &mut BoolEncoder, c: &Choice) {
    b.bool(true, 145);
    let second = matches!(c.y, HORIZONTAL | TM);
    b.bool(second, 156);
    if second {
        b.bool(c.y == TM, 128);
    } else {
        b.bool(c.y == VERTICAL, 163);
    }
    chroma_mode(b, &[142, 114, 183], c.uv);
}

fn intra_modes(b: &mut BoolEncoder, p: &Probs, c: &Choice) {
    b.bool(c.y != DC, p.y[0]);
    if c.y != DC {
        b.bool(c.y == TM, p.y[1]);
        if c.y == TM {
            b.bool(false, p.y[3]);
        } else {
            b.bool(c.y == HORIZONTAL, p.y[2]);
        }
    }
    chroma_mode(b, &p.uv, c.uv);
}

fn chroma_mode(b: &mut BoolEncoder, p: &[u8; 3], mode: u8) {
    for (&p, m) in p.iter().zip([DC, VERTICAL, HORIZONTAL]) {
        b.bool(mode != m, p);
        if mode == m {
            return;
        }
    }
}

/// The counterpart of `read_vectors`.
fn vector(b: &mut BoolEncoder, probs: &[[u8; 19]; 2], mb: &Mb, near: &Near) {
    let p = |i: usize| MODE_CONTEXTS[near.count[i] as usize][i];
    b.bool(mb.mode != Mode::Zero, p(0));
    if mb.mode == Mode::Zero {
        return;
    }
    b.bool(mb.mv != near.mv[1], p(1));
    if mb.mv == near.mv[1] {
        return;
    }
    b.bool(mb.mv != near.mv[2], p(2));
    if mb.mv == near.mv[2] {
        return;
    }
    b.bool(false, p(3));
    component(b, &probs[0], mb.mv.y - near.mv[0].y);
    component(b, &probs[1], mb.mv.x - near.mv[0].x);
}

fn component(b: &mut BoolEncoder, p: &[u8; 19], v: i16) {
    let n = v.unsigned_abs() / 2;
    b.bool(n > 7, p[0]);
    if n > 7 {
        for i in [0, 1, 2, 9, 8, 7, 6, 5, 4] {
            b.bool(n >> i & 1 == 1, p[9 + i]);
        }
        if n > 15 {
            b.bool(n >> 3 & 1 == 1, p[12]);
        }
    } else {
        let (b2, b1) = ((n >> 2) as usize, (n >> 1 & 1) as usize);
        b.bool(b2 == 1, p[2]);
        b.bool(b1 == 1, p[3 + 3 * b2]);
        b.bool(n & 1 == 1, p[4 + 3 * b2 + b1]);
    }
    if n != 0 {
        b.bool(v < 0, p[1]);
    }
}

/// Looks for where a macroblock came from.
struct Search<'a> {
    src: (&'a [u8], usize),
    old: &'a Plane,
    at: (usize, usize),
    room: Room,
    near: &'a Near,
    lambda: u32,
    best: (Mv, u32),
}

impl Search<'_> {
    fn run(&mut self, starts: [Mv; 4]) {
        for mv in starts {
            self.look(mv);
        }
        if self.best.1 < 256 {
            return;
        }
        // whole pixels, in smaller and smaller steps; then parts of one
        let whole = |v: i16| (v + 4) & !7;
        self.look(Mv {
            x: whole(self.best.0.x),
            y: whole(self.best.0.y),
        });
        for step in [128, 64, 32, 16, 8, 4, 2] {
            for _ in 0..if step == 8 { 8 } else { 2 } {
                let from = self.best.0;
                for (dx, dy) in [(-step, 0), (step, 0), (0, -step), (0, step)] {
                    self.look(from.plus(Mv { x: dx, y: dy }));
                }
                if self.best.0 == from {
                    break;
                }
            }
        }
    }

    fn look(&mut self, mv: Mv) {
        let from = self.near.mv[0];
        let (dx, dy) = (mv.x as i32 - from.x as i32, mv.y as i32 - from.y as i32);
        if mv == self.best.0 && self.best.1 != u32::MAX
            || self.room.clamp(mv) != mv
            || dx.abs().max(dy.abs()) > FAR as i32
        {
            return;
        }
        let bits = if mv == Mv::ZERO {
            1
        } else if mv == self.near.mv[1] || mv == self.near.mv[2] {
            3
        } else {
            let size = |d: i32| 2 * (32 - (d.unsigned_abs() / 2).leading_zeros());
            6 + size(dx) + size(dy)
        };
        let f = |v: i16| (v & 7 != 0).then(|| &SIXTAP[(v & 7) as usize]);
        let b = Block {
            x: self.at.0 as isize + (mv.x >> 3) as isize,
            y: self.at.1 as isize + (mv.y >> 3) as isize,
            w: 16,
            h: 16,
        };
        let inside = b.x >= 0
            && b.y >= 0
            && b.x as usize + 16 <= self.old.width
            && b.y as usize + 16 <= self.old.height;
        let sum = if inside && (mv.x | mv.y) & 7 == 0 {
            let from = b.y as usize * self.old.stride + b.x as usize;
            sad(self.src, (&self.old.data[from..], self.old.stride), 16, 16)
        } else {
            let mut there = [0u8; 256];
            mc::predict::<false>(self.old, b, f(mv.x), f(mv.y), &mut there, 16);
            sad(self.src, (&there, 16), 16, 16)
        };
        let cost = sum + bits * self.lambda;
        if cost < self.best.1 {
            self.best = (mv, cost);
        }
    }
}

/// The sum of absolute differences of two blocks (pixels, stride).
fn sad(a: (&[u8], usize), b: (&[u8], usize), w: usize, h: usize) -> u32 {
    let rows = a.0.chunks(a.1).zip(b.0.chunks(b.1)).take(h);
    rows.map(|(a, b)| {
        let row = a[..w].iter().zip(&b[..w]);
        row.map(|(&a, &b)| a.abs_diff(b) as u32).sum::<u32>()
    })
    .sum()
}

/// The transform `idct_add` undoes (libvpx's).
fn dct(d: &[i32; 16]) -> [i32; 16] {
    let mut t = [0i32; 16];
    for i in 0..4 {
        let r = &d[i * 4..i * 4 + 4];
        let (a, b) = ((r[0] + r[3]) * 8, (r[1] + r[2]) * 8);
        let (c, d) = ((r[1] - r[2]) * 8, (r[0] - r[3]) * 8);
        t[i * 4] = a + b;
        t[i * 4 + 2] = a - b;
        t[i * 4 + 1] = (c * 2217 + d * 5352 + 14500) >> 12;
        t[i * 4 + 3] = (d * 2217 - c * 5352 + 7500) >> 12;
    }
    let mut out = [0i32; 16];
    for i in 0..4 {
        let (a, b) = (t[i] + t[12 + i], t[4 + i] + t[8 + i]);
        let (c, d) = (t[4 + i] - t[8 + i], t[i] - t[12 + i]);
        out[i] = (a + b + 7) >> 4;
        out[8 + i] = (a - b + 7) >> 4;
        out[4 + i] = ((c * 2217 + d * 5352 + 12000) >> 16) + (d != 0) as i32;
        out[12 + i] = (d * 2217 - c * 5352 + 51000) >> 16;
    }
    out
}

/// The transform `inverse_wht` undoes (libvpx's).
fn walsh(d: &[i32; 16]) -> [i32; 16] {
    let mut t = [0i32; 16];
    for i in 0..4 {
        let r = &d[i * 4..i * 4 + 4];
        let (a, d) = ((r[0] + r[2]) * 4, (r[1] + r[3]) * 4);
        let (b, c) = ((r[0] - r[2]) * 4, (r[1] - r[3]) * 4);
        t[i * 4] = a + d + (a != 0) as i32;
        t[i * 4 + 1] = b + c;
        t[i * 4 + 2] = b - c;
        t[i * 4 + 3] = a - d;
    }
    let mut out = [0i32; 16];
    for i in 0..4 {
        let (a, d) = (t[i] + t[8 + i], t[4 + i] + t[12 + i]);
        let (b, c) = (t[i] - t[8 + i], t[4 + i] - t[12 + i]);
        for (k, v) in [a + d, b + c, b - c, a - d].into_iter().enumerate() {
            out[k * 4 + i] = (v + (v < 0) as i32 + 3) >> 3;
        }
    }
    out
}

/// The counterpart of `BoolDecoder` (RFC 6386 §7.3).
struct BoolEncoder {
    out: Vec<u8>,
    range: u32,
    bottom: u32,
    /// Bits until the next whole byte.
    left: u32,
}

impl Default for BoolEncoder {
    fn default() -> Self {
        BoolEncoder {
            out: Vec::new(),
            range: 255,
            bottom: 0,
            left: 24,
        }
    }
}

impl BoolEncoder {
    fn bool(&mut self, bit: bool, prob: u8) {
        let split = 1 + (((self.range - 1) * prob as u32) >> 8);
        if bit {
            let (bottom, carry) = self.bottom.overflowing_add(split);
            self.bottom = bottom;
            self.range -= split;
            if carry {
                self.carry();
            }
        } else {
            self.range = split;
        }
        while self.range < 128 {
            self.range <<= 1;
            if self.bottom >> 31 == 1 {
                self.carry();
            }
            self.bottom <<= 1;
            self.left -= 1;
            if self.left == 0 {
                self.out.push((self.bottom >> 24) as u8);
                self.bottom &= 0xff_ffff;
                self.left = 8;
            }
        }
    }

    fn carry(&mut self) {
        for b in self.out.iter_mut().rev() {
            *b = b.wrapping_add(1);
            if *b != 0 {
                break;
            }
        }
    }

    fn flag(&mut self, bit: bool) {
        self.bool(bit, 128);
    }

    fn literal(&mut self, v: u32, bits: u32) {
        for i in (0..bits).rev() {
            self.flag(v >> i & 1 == 1);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        self.literal(0, 32);
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A textured picture with a square that moves over it.
    fn picture(w: usize, h: usize, t: usize) -> Frame {
        let mut rgba = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let (sx, sy) = (20 + 3 * t, 10 + t);
                let c = if (sx..sx + 40).contains(&x) && (sy..sy + 30).contains(&y) {
                    [220, ((x - sx) * 6) as u8, ((y - sy) * 8) as u8]
                } else {
                    let wave = ((x as f32 / 9.0).sin() + (y as f32 / 7.0).cos()) * 50.0;
                    [
                        (128.0 + wave) as u8,
                        (x * 255 / w) as u8,
                        (y * 255 / h) as u8,
                    ]
                };
                rgba.extend([c[0], c[1], c[2], 255]);
            }
        }
        Frame::from_rgba(w, h, &rgba)
    }

    fn psnr(a: &Frame, b: &Frame) -> f64 {
        let (a, b) = (a.packed(), b.packed());
        let e: f64 = a
            .iter()
            .zip(&b)
            .map(|(&a, &b)| (a as f64 - b as f64).powi(2))
            .sum();
        10.0 * (255.0 * 255.0 / (e / a.len() as f64).max(1e-9)).log10()
    }

    #[test]
    fn the_decoder_sees_what_the_encoder_thinks() {
        for (w, h) in [(176, 144), (97, 51)] {
            let mut enc = Vp8Encoder::new(400_000);
            let mut dec = Vp8Decoder::default();
            let mut bytes = 0;
            let mut worst = f64::MAX;
            for t in 0..60 {
                let src = picture(w, h, t % 40);
                let e = enc.encode(&src, 1.0 / 30.0, false).unwrap();
                assert_eq!(e.key, t == 0);
                bytes += e.data.len();
                let mut out = Vec::new();
                dec.decode(&e.data, &mut out).unwrap();
                let shown = enc.shown().unwrap();
                assert!(out[0].packed() == shown.packed(), "frame {t} of {w}x{h}");
                worst = worst.min(psnr(&src, shown));
            }
            assert!(worst > 30.0, "{worst} dB");
            assert!(bytes * 8 / 2 < 600_000, "{bytes} bytes in 2 s");
        }
    }

    #[test]
    fn a_still_picture_costs_nothing() {
        let src = picture(320, 240, 0);
        let mut enc = Vp8Encoder::new(1_000_000);
        for _ in 0..40 {
            enc.encode(&src, 1.0 / 30.0, false).unwrap();
        }
        let e = enc.encode(&src, 1.0 / 30.0, false).unwrap();
        assert!(e.data.len() < 100, "{}", e.data.len());
        assert!(psnr(&src, enc.shown().unwrap()) > 40.0);
    }

    #[test]
    fn noise_keeps_to_the_rate() {
        let mut seed = 1u32;
        let mut enc = Vp8Encoder::new(300_000);
        let mut dec = Vp8Decoder::default();
        let mut bytes = 0;
        for _ in 0..60 {
            let rgba: Vec<u8> = (0..160 * 120 * 4)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    seed as u8
                })
                .collect();
            let src = Frame::from_rgba(160, 120, &rgba);
            let e = enc.encode(&src, 1.0 / 15.0, false).unwrap();
            bytes += e.data.len();
            let mut out = Vec::new();
            dec.decode(&e.data, &mut out).unwrap();
            assert!(out[0].packed() == enc.shown().unwrap().packed());
        }
        assert!(bytes * 8 / 4 < 700_000, "{bytes} bytes in 4 s");
    }

    #[test]
    fn wrong_pictures_are_refused() {
        let mut enc = Vp8Encoder::new(300_000);
        assert!(enc.encode(&Frame::default(), 0.1, false).is_err());
        let mut f = Frame::from_rgba(16, 16, &[0; 1024]);
        f.width = 17;
        assert!(enc.encode(&f, 0.1, false).is_err());
    }
}
