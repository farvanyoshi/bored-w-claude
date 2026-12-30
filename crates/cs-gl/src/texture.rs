//! Pictures: what formats hold, textures, and reading them from shaders.

use std::sync::OnceLock;

use crate::exec::{floor, from_half, log2, Env, Lane, Regs, N};
use crate::glsl::types::{Base, Sampler, Shape};

/// How a call chooses the mipmap.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pick {
    /// from the pixels next to it, plus a bias
    Near,
    /// as the shader says
    Level,
    /// from the slopes the shader gives
    Slopes,
    /// one texel, by its place
    Fetch,
    /// the size of a level
    Size,
}

/// A call of a texture function.
#[derive(Clone, Debug)]
pub struct TexCall {
    /// The sampler of the program.
    pub sampler: u32,
    pub kind: Sampler,
    pub pick: Pick,
    pub offset: [i8; 3],
    /// Registers: three of the place, the depth to compare with, then the
    /// bias, the level, or three slopes in x and three in y.
    pub args: Vec<u16>,
    pub out: [u16; 4],
}

// ------------------------------------------------------------ pixels

/// Pixels, always four numbers each (missing ones are 0, 0, 0, 1).
#[derive(Clone, Debug)]
pub enum Store {
    U8(Vec<[u8; 4]>),
    F32(Vec<[f32; 4]>),
    /// whole numbers, signed or not
    U32(Vec<[u32; 4]>),
    Depth(Vec<f32>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    U8,
    F32,
    I32,
    U32,
    Depth,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Format {
    pub kind: Kind,
    /// Which of red, green, blue, alpha there are.
    pub has: [bool; 4],
    pub srgb: bool,
    pub stencil: bool,
    /// `LUMINANCE` and its kin spread over the channels.
    pub gray: bool,
}

impl Format {
    /// Bytes a pixel takes here.
    pub fn bytes(&self) -> usize {
        match self.kind {
            Kind::U8 => 4,
            Kind::Depth => 4 + self.stencil as usize,
            _ => 16,
        }
    }

    pub fn is_int(&self) -> bool {
        matches!(self.kind, Kind::I32 | Kind::U32)
    }
}

/// The format `internal` names; an old one takes its kind from `ty`.
pub fn format(internal: u32, ty: u32) -> Option<Format> {
    let f = |kind, n: usize| Format {
        kind,
        has: [0, 1, 2, 3].map(|i| i < n),
        srgb: false,
        stencil: false,
        gray: false,
    };
    let by_type = match ty {
        0x1406 | 0x140b | 0x8d61 => Kind::F32,
        _ => Kind::U8,
    };
    let gray = |has| Format {
        has,
        gray: true,
        ..f(by_type, 4)
    };
    Some(match internal {
        0x1909 => gray([true, true, true, false]),
        0x190a => gray([true; 4]),
        0x1906 => gray([false, false, false, true]),
        0x1907 => f(by_type, 3),
        0x1908 => f(by_type, 4),
        0x8229 => f(Kind::U8, 1),
        0x822b => f(Kind::U8, 2),
        0x8051 | 0x8d62 => f(Kind::U8, 3),
        0x8056..=0x8059 => f(Kind::U8, 4),
        0x8c41 | 0x8c40 => Format {
            srgb: true,
            ..f(Kind::U8, 3)
        },
        0x8c43 | 0x8c42 => Format {
            srgb: true,
            ..f(Kind::U8, 4)
        },
        0x822d | 0x822e | 0x8f94 => f(Kind::F32, 1),
        0x822f | 0x8230 | 0x8f95 => f(Kind::F32, 2),
        0x881b | 0x8815 | 0x8c3a | 0x8c3d | 0x8f96 => f(Kind::F32, 3),
        0x881a | 0x8814 | 0x8f97 => f(Kind::F32, 4),
        0x8231 | 0x8233 | 0x8235 => f(Kind::I32, 1),
        0x8232 | 0x8234 | 0x8236 => f(Kind::U32, 1),
        0x8237 | 0x8239 | 0x823b => f(Kind::I32, 2),
        0x8238 | 0x823a | 0x823c => f(Kind::U32, 2),
        0x8d8f | 0x8d89 | 0x8d83 => f(Kind::I32, 3),
        0x8d7d | 0x8d77 | 0x8d71 => f(Kind::U32, 3),
        0x8d8e | 0x8d88 | 0x8d82 => f(Kind::I32, 4),
        0x8d7c | 0x8d76 | 0x8d70 | 0x906f => f(Kind::U32, 4),
        0x1902 | 0x81a5 | 0x81a6 | 0x8cac => f(Kind::Depth, 1),
        0x84f9 | 0x88f0 | 0x8cad => Format {
            stencil: true,
            ..f(Kind::Depth, 1)
        },
        // (stencil alone)
        0x8d48 => Format {
            stencil: true,
            ..f(Kind::Depth, 0)
        },
        _ => return None,
    })
}

impl Store {
    pub fn new(kind: Kind, n: usize) -> Store {
        match kind {
            Kind::U8 => Store::U8(vec![[0; 4]; n]),
            Kind::F32 => Store::F32(vec![[0.0; 4]; n]),
            Kind::I32 | Kind::U32 => Store::U32(vec![[0; 4]; n]),
            Kind::Depth => Store::Depth(vec![0.0; n]),
        }
    }

    /// Blank pixels of `f`: channels it lacks read as they should.
    pub fn blank(f: &Format, n: usize) -> Store {
        let mut s = Store::new(f.kind, n);
        if !f.has[3] {
            match &mut s {
                Store::U8(v) => v.fill([0, 0, 0, 255]),
                Store::F32(v) => v.fill([0.0, 0.0, 0.0, 1.0]),
                Store::U32(v) => v.fill([0, 0, 0, 1]),
                Store::Depth(_) => {}
            }
        }
        s
    }

    pub fn len(&self) -> usize {
        match self {
            Store::U8(v) => v.len(),
            Store::F32(v) => v.len(),
            Store::U32(v) => v.len(),
            Store::Depth(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Copy pixel `i` of `from` to `at`; both have the same kind.
    pub fn copy(&mut self, at: usize, from: &Store, i: usize, n: usize) {
        match (self, from) {
            (Store::U8(a), Store::U8(b)) => a[at..at + n].copy_from_slice(&b[i..i + n]),
            (Store::F32(a), Store::F32(b)) => a[at..at + n].copy_from_slice(&b[i..i + n]),
            (Store::U32(a), Store::U32(b)) => a[at..at + n].copy_from_slice(&b[i..i + n]),
            (Store::Depth(a), Store::Depth(b)) => a[at..at + n].copy_from_slice(&b[i..i + n]),
            _ => {}
        }
    }
}

/// How many numbers `format` has for a pixel in uploaded data.
fn channels(format: u32) -> Option<usize> {
    Some(match format {
        0x1903 | 0x8d94 | 0x1906 | 0x1909 | 0x1902 => 1,
        0x8227 | 0x8228 | 0x190a => 2,
        0x1907 | 0x8d98 | 0x8c40 => 3,
        0x1908 | 0x8d99 | 0x8c42 => 4,
        0x84f9 => 1,
        _ => return None,
    })
}

/// Bytes of a pixel in uploaded data, and those of its elements.
pub fn pixel_size(format: u32, ty: u32) -> Option<(usize, usize)> {
    let n = channels(format)?;
    Some(match ty {
        0x1400 | 0x1401 => (n, 1),
        0x1402 | 0x1403 | 0x140b | 0x8d61 => (2 * n, 2),
        0x1404..=0x1406 => (4 * n, 4),
        0x8363 | 0x8033 | 0x8034 => (2, 2),
        0x8368 | 0x8c3b | 0x8c3e | 0x84fa => (4, 4),
        0x8dad => (8, 4),
        _ => return None,
    })
}

/// An unsigned float with 5 bits of exponent and `m` of fraction.
fn small_float(v: u32, m: u32) -> f32 {
    let (e, f) = (v >> m & 31, v & ((1 << m) - 1));
    let f = f as f32 / (1 << m) as f32;
    match e {
        0 => f * 2f32.powi(-14),
        31 => f32::INFINITY,
        _ => (1.0 + f) * 2f32.powi(e as i32 - 15),
    }
}

/// One pixel of uploaded data: its numbers, or the bits of whole ones.
fn read_pixel(b: &[u8], format: u32, ty: u32, int: bool) -> [f32; 4] {
    let mut p = [0.0; 4];
    let word = |i: usize| {
        let mut w = [0; 4];
        let part = b.get(i..).unwrap_or_default();
        let n = part.len().min(4);
        w[..n].copy_from_slice(&part[..n]);
        u32::from_le_bytes(w)
    };
    let w = word(0);
    match ty {
        0x8363 => {
            return [
                (w >> 11 & 31) as f32 / 31.0,
                (w >> 5 & 63) as f32 / 63.0,
                (w & 31) as f32 / 31.0,
                1.0,
            ]
        }
        0x8033 => return [12, 8, 4, 0].map(|s| (w >> s & 15) as f32 / 15.0),
        0x8034 => {
            let c = [11, 6, 1].map(|s| (w >> s & 31) as f32 / 31.0);
            return [c[0], c[1], c[2], (w & 1) as f32];
        }
        0x8368 if int => return [0, 10, 20, 30].map(|s| f32::from_bits(w >> s & 1023)),
        0x8368 => {
            let c = [0, 10, 20].map(|s| (w >> s & 1023) as f32 / 1023.0);
            return [c[0], c[1], c[2], (w >> 30) as f32 / 3.0];
        }
        0x8c3b => {
            return [
                small_float(w & 2047, 6),
                small_float(w >> 11 & 2047, 6),
                small_float(w >> 22, 5),
                1.0,
            ]
        }
        0x8c3e => {
            let k = 2f32.powi((w >> 27) as i32 - 24);
            let c = [0, 9, 18].map(|s| (w >> s & 511) as f32 * k);
            return [c[0], c[1], c[2], 1.0];
        }
        0x84fa => return [((w >> 8) as f64 / 16_777_215.0) as f32, 0.0, 0.0, 1.0],
        0x8dad => return [f32::from_bits(w), 0.0, 0.0, 1.0],
        _ => {}
    }
    let n = channels(format).unwrap_or(1);
    for (i, p) in p.iter_mut().enumerate().take(n) {
        *p = match (ty, int) {
            (0x1400, true) => f32::from_bits(b[i] as i8 as i32 as u32),
            (0x1401, true) => f32::from_bits(b[i] as u32),
            (0x1402, true) => f32::from_bits(word(2 * i) as i16 as i32 as u32),
            (0x1403, true) => f32::from_bits(word(2 * i) as u16 as u32),
            (_, true) => f32::from_bits(word(4 * i)),
            (0x1400, _) => (b[i] as i8 as f32 / 127.0).max(-1.0),
            (0x1401, _) => b[i] as f32 / 255.0,
            (0x1403, _) => word(2 * i) as u16 as f32 / 65535.0,
            (0x1402, _) => (word(2 * i) as i16 as f32 / 32767.0).max(-1.0),
            (0x140b | 0x8d61, _) => from_half(word(2 * i) as u16),
            (0x1405, _) => (word(4 * i) as f64 / u32::MAX as f64) as f32,
            _ => f32::from_bits(word(4 * i)),
        };
    }
    let one = if int { f32::from_bits(1) } else { 1.0 };
    match format {
        0x1909 => [p[0], p[0], p[0], one],
        0x190a => [p[0], p[0], p[0], p[1]],
        0x1906 => [0.0, 0.0, 0.0, p[0]],
        _ if n < 4 => {
            p[3] = one;
            p
        }
        _ => p,
    }
}

/// `n` pixels of uploaded data into `to` from pixel `at` on.
pub fn unpack(to: &mut Store, at: usize, n: usize, data: &[u8], format: u32, ty: u32) {
    let Some((size, _)) = pixel_size(format, ty) else {
        return;
    };
    let from = data.chunks_exact(size).take(n);
    match to {
        Store::U8(v) if format == 0x1908 && ty == 0x1401 => {
            for (d, s) in v[at..].iter_mut().zip(from) {
                d.copy_from_slice(s);
            }
        }
        Store::U8(v) => {
            for (d, s) in v[at..].iter_mut().zip(from) {
                *d = read_pixel(s, format, ty, false).map(to_u8);
            }
        }
        Store::F32(v) => {
            for (d, s) in v[at..].iter_mut().zip(from) {
                *d = read_pixel(s, format, ty, false);
            }
        }
        Store::U32(v) => {
            for (d, s) in v[at..].iter_mut().zip(from) {
                *d = read_pixel(s, format, ty, true).map(f32::to_bits);
            }
        }
        Store::Depth(v) => {
            for (d, s) in v[at..].iter_mut().zip(from) {
                *d = read_pixel(s, format, ty, false)[0];
            }
        }
    }
}

#[inline(always)]
pub fn to_u8(v: f32) -> u8 {
    (v * 255.0 + 0.5) as u8
}

/// sRGB bytes as light.
pub fn light() -> &'static [f32; 256] {
    static T: OnceLock<[f32; 256]> = OnceLock::new();
    T.get_or_init(|| {
        std::array::from_fn(|i| {
            let v = i as f32 / 255.0;
            if v <= 0.040_45 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        })
    })
}

/// Light as sRGB.
pub fn unlight(v: f32) -> f32 {
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

// ------------------------------------------------------------ textures

/// One size of a texture: `d` layers of `w` by `h`.
#[derive(Clone, Debug)]
pub struct Level {
    pub w: u32,
    pub h: u32,
    pub d: u32,
    pub format: Format,
    pub internal: u32,
    /// The type of the data it was made with.
    pub ty: u32,
    pub store: Store,
    pub stencil: Vec<u8>,
}

impl Level {
    pub fn new(w: u32, h: u32, d: u32, format: Format, internal: u32, ty: u32) -> Level {
        let n = w as usize * h as usize * d as usize;
        Level {
            w,
            h,
            d,
            format,
            internal,
            ty,
            store: Store::blank(&format, n),
            stencil: vec![0; if format.stencil { n } else { 0 }],
        }
    }

    pub fn bytes(&self) -> usize {
        self.store.len() * self.format.bytes()
    }

    pub fn texel(&self, x: i32, y: i32, z: i32) -> [f32; 4] {
        let i = (z as usize * self.h as usize + y as usize) * self.w as usize + x as usize;
        match &self.store {
            Store::U8(v) => {
                let p = v.get(i).copied().unwrap_or_default();
                if self.format.srgb {
                    let t = light();
                    let c = |k: usize| t[p[k] as usize];
                    return [c(0), c(1), c(2), p[3] as f32 * (1.0 / 255.0)];
                }
                p.map(|c| c as f32 * (1.0 / 255.0))
            }
            Store::F32(v) => v.get(i).copied().unwrap_or_default(),
            Store::U32(v) => v.get(i).copied().unwrap_or_default().map(f32::from_bits),
            Store::Depth(v) => {
                let d = v.get(i).copied().unwrap_or_default();
                [d, 0.0, 0.0, 1.0]
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    pub min: u32,
    pub mag: u32,
    pub wrap: [u32; 3],
    pub lod: [f32; 2],
    pub compare: bool,
    pub func: u32,
    pub levels: [u32; 2],
}

impl Default for Params {
    fn default() -> Params {
        Params {
            min: 0x2702,
            mag: 0x2601,
            wrap: [0x2901; 3],
            lod: [-1000.0, 1000.0],
            compare: false,
            func: 0x203,
            levels: [0, 1000],
        }
    }
}

#[derive(Default, Debug)]
pub struct Texture {
    /// `TEXTURE_2D` and so on; 0 until it is bound.
    pub target: u32,
    /// The mipmaps of each face (one, or six of a cube).
    pub faces: [Vec<Option<Level>>; 6],
    pub params: Params,
    pub fixed: bool,
}

/// A texture as a drawing sees it; no levels: black.
#[derive(Clone, Default)]
pub struct View<'a> {
    faces: Vec<Vec<&'a Level>>,
    params: Params,
    linear: (bool, bool, bool),
}

impl View<'_> {
    /// Is there nothing to read?
    pub fn is_black(&self) -> bool {
        self.faces.is_empty()
    }
}

impl Texture {
    pub fn bytes(&self) -> usize {
        let all = self.faces.iter().flatten().flatten();
        all.map(Level::bytes).sum()
    }

    pub fn level(&self, face: usize, level: usize) -> Option<&Level> {
        self.faces[face].get(level)?.as_ref()
    }

    /// Look at it with these parameters. `old`: WebGL 1, whose textures of
    /// odd sizes can't repeat or have mipmaps.
    pub fn view(&self, p: &Params, old: bool) -> View<'_> {
        let mips = !matches!(p.min, 0x2600 | 0x2601);
        let linear = (
            p.mag == 0x2601,
            matches!(p.min, 0x2601 | 0x2701 | 0x2703),
            matches!(p.min, 0x2702 | 0x2703),
        );
        let none = View::default();
        let base = if old { 0 } else { p.levels[0] as usize };
        let count = if self.target == 0x8513 { 6 } else { 1 };
        let mut faces = Vec::new();
        for f in 0..count {
            let Some(first) = self.level(f, base) else {
                return none;
            };
            if first.store.is_empty() || (count == 6 && first.w != first.h) {
                return none;
            }
            let odd = !first.w.is_power_of_two() || !first.h.is_power_of_two();
            if old && odd && (mips || p.wrap[..2] != [0x812f; 2]) {
                return none;
            }
            if first.format.is_int() && (linear.0 || linear.1 || linear.2) {
                return none;
            }
            let mut levels = vec![first];
            let deep = self.target == 0x806f;
            let side = first.w.max(first.h).max(if deep { first.d } else { 1 });
            let last = (base + side.ilog2() as usize).min(p.levels[1] as usize);
            for l in base + 1..=last {
                if !mips {
                    break;
                }
                let k = (l - base) as u32;
                let Some(m) = self.level(f, l) else {
                    return none;
                };
                if (m.w, m.h) != ((first.w >> k).max(1), (first.h >> k).max(1))
                    || m.format != first.format
                {
                    return none;
                }
                levels.push(m);
            }
            faces.push(levels);
        }
        let first = faces[0][0];
        if faces
            .iter()
            .any(|f| f[0].w != first.w || f[0].format != first.format)
        {
            return none;
        }
        View {
            faces,
            params: *p,
            linear,
        }
    }
}

/// The place of texel `i` of `n`.
#[inline(always)]
fn wrap(i: i32, n: i32, mode: u32) -> i32 {
    if i >= 0 && i < n {
        return i;
    }
    match mode {
        0x2901 => i.rem_euclid(n),
        0x8370 => {
            let k = i.rem_euclid(2 * n);
            k.min(2 * n - 1 - k)
        }
        _ => i.clamp(0, n - 1),
    }
}

/// A whole number, near enough for any texture.
#[inline(always)]
fn whole(v: f32) -> i32 {
    floor(v.clamp(-1e6, 1e6)) as i32
}

struct Look<'a> {
    view: &'a View<'a>,
    kind: Sampler,
    offset: [i32; 3],
}

impl Look<'_> {
    fn one(&self, l: &Level, x: i32, y: i32, z: i32, depth: f32) -> [f32; 4] {
        let t = l.texel(x, y, z);
        if !self.kind.shadow || !self.view.params.compare {
            return t;
        }
        let d = depth.clamp(0.0, 1.0);
        [if compare(self.view.params.func, d, t[0]) {
            1.0
        } else {
            0.0
        }; 4]
    }

    fn filter(&self, l: &Level, linear: bool, p: [f32; 3], depth: f32) -> [f32; 4] {
        let w = &self.view.params.wrap;
        let (nw, nh, nd) = (l.w as i32, l.h as i32, l.d as i32);
        let (u, v) = (p[0] * l.w as f32, p[1] * l.h as f32);
        let deep = self.kind.shape == Shape::D3;
        let layer = match self.kind.shape {
            Shape::Array => whole(p[2] + 0.5).clamp(0, nd - 1),
            _ => 0,
        };
        if !linear {
            let x = wrap(whole(u) + self.offset[0], nw, w[0]);
            let y = wrap(whole(v) + self.offset[1], nh, w[1]);
            let z = match deep {
                true => wrap(whole(p[2] * l.d as f32) + self.offset[2], nd, w[2]),
                false => layer,
            };
            return self.one(l, x, y, z, depth);
        }
        let flat = |z: i32| {
            let (u, v) = (u - 0.5, v - 0.5);
            let (iu, iv) = (whole(u), whole(v));
            let (fu, fv) = (u - iu as f32, v - iv as f32);
            let (iu, iv) = (iu + self.offset[0], iv + self.offset[1]);
            let (x0, x1) = (wrap(iu, nw, w[0]), wrap(iu + 1, nw, w[0]));
            let (y0, y1) = (wrap(iv, nh, w[1]), wrap(iv + 1, nh, w[1]));
            let t = [
                self.one(l, x0, y0, z, depth),
                self.one(l, x1, y0, z, depth),
                self.one(l, x0, y1, z, depth),
                self.one(l, x1, y1, z, depth),
            ];
            let mut o = [0.0; 4];
            for k in 0..4 {
                let a = t[0][k] + (t[1][k] - t[0][k]) * fu;
                let b = t[2][k] + (t[3][k] - t[2][k]) * fu;
                o[k] = a + (b - a) * fv;
            }
            o
        };
        if !deep {
            return flat(layer);
        }
        let r = p[2] * l.d as f32 - 0.5;
        let ir = whole(r);
        let f = r - ir as f32;
        let a = flat(wrap(ir + self.offset[2], nd, w[2]));
        let b = flat(wrap(ir + 1 + self.offset[2], nd, w[2]));
        std::array::from_fn(|k| a[k] + (b[k] - a[k]) * f)
    }

    fn sample(&self, face: usize, p: [f32; 3], depth: f32, lod: f32) -> [f32; 4] {
        let levels = &self.view.faces[face.min(self.view.faces.len() - 1)];
        let pr = &self.view.params;
        let lod = lod.max(pr.lod[0]).min(pr.lod[1]);
        let (mag, min, between) = self.view.linear;
        if lod <= 0.0 || lod.is_nan() {
            return self.filter(levels[0], mag, p, depth);
        }
        let top = levels.len() - 1;
        if !between || lod >= top as f32 {
            let i = (whole(lod + 0.5).max(0) as usize).min(top);
            return self.filter(levels[i], min, p, depth);
        }
        let i = whole(lod) as usize;
        let f = lod - i as f32;
        let a = self.filter(levels[i], min, p, depth);
        let b = self.filter(levels[i + 1], min, p, depth);
        std::array::from_fn(|k| a[k] + (b[k] - a[k]) * f)
    }
}

/// `a func b`, as depth tests and shadow samplers compare.
#[inline(always)]
pub fn compare(func: u32, a: f32, b: f32) -> bool {
    match func {
        0x200 => false,
        0x201 => a < b,
        0x202 => a == b,
        0x203 => a <= b,
        0x204 => a > b,
        0x205 => a != b,
        0x206 => a >= b,
        _ => true,
    }
}

/// The face of a cube that a direction meets, and where.
fn cube(d: [f32; 3]) -> (usize, [f32; 3], f32) {
    let [x, y, z] = d;
    let (ax, ay, az) = (x.abs(), y.abs(), z.abs());
    let (f, s, t, m) = if ax >= ay && ax >= az {
        (0 + (x < 0.0) as usize, if x < 0.0 { z } else { -z }, -y, ax)
    } else if ay >= az {
        (2 + (y < 0.0) as usize, x, if y < 0.0 { -z } else { z }, ay)
    } else {
        (4 + (z < 0.0) as usize, if z < 0.0 { -x } else { x }, -y, az)
    };
    let k = if m > 0.0 { 0.5 / m } else { 0.0 };
    (f, [s * k + 0.5, t * k + 0.5, 0.0], m)
}

/// Run a texture call for all lanes.
pub fn call(t: &TexCall, r: &mut Regs, env: &Env) {
    let mut out: [Lane; 4] = [[0.0; N]; 4];
    let arg = |i: usize| t.args.get(i).map_or([0.0; N], |a| *r.get(*a));
    let int = t.kind.base != Base::Float;
    let view = env.textures.get(t.sampler as usize);
    let view = view.filter(|v| {
        // what the texture holds and what the shader reads must agree
        let f = v.faces.first().map(|f| f[0].format.kind);
        match (t.kind.base, f) {
            (_, None) => false,
            (Base::Float, Some(k)) => !matches!(k, Kind::I32 | Kind::U32),
            (Base::Int, Some(k)) => k == Kind::I32,
            (_, Some(k)) => k == Kind::U32,
        }
    });
    let Some(view) = view else {
        out[3] = [if int { f32::from_bits(1) } else { 1.0 }; N];
        if t.pick == Pick::Size {
            out[3] = [0.0; N];
        }
        for (o, v) in t.out.iter().zip(out) {
            *r.get_mut(*o) = v;
        }
        return;
    };
    let p = [arg(0), arg(1), arg(2)];
    let (depth, more) = (arg(3), arg(4));
    let look = Look {
        view,
        kind: t.kind,
        offset: t.offset.map(i32::from),
    };
    let first = view.faces[0][0];
    let size = [
        first.w as f32,
        first.h as f32,
        if t.kind.shape == Shape::D3 {
            first.d as f32
        } else {
            0.0
        },
    ];
    match t.pick {
        Pick::Size => {
            for i in 0..N {
                let l = (more[i].to_bits() as usize).min(view.faces[0].len() - 1);
                let l = view.faces[0][l];
                for (o, v) in out.iter_mut().zip([l.w, l.h, l.d]) {
                    o[i] = f32::from_bits(v);
                }
            }
        }
        Pick::Fetch => {
            for i in 0..N {
                let l = view.faces[0].get(more[i].to_bits() as usize);
                let at = [0, 1, 2].map(|k| {
                    let o = t.offset[k] as i32;
                    (p[k][i].to_bits() as i32).wrapping_add(o)
                });
                let inside = |l: &&&Level| {
                    let n = [l.w, l.h, l.d];
                    (0..3).all(|k| at[k] >= 0 && (at[k] as u32) < n[k])
                };
                if let Some(l) = l.filter(inside) {
                    let v = l.texel(at[0], at[1], at[2]);
                    for k in 0..4 {
                        out[k][i] = v[k];
                    }
                }
            }
        }
        _ => {
            let slopes: Vec<Lane> = match t.pick {
                Pick::Slopes => (4..10).map(arg).collect(),
                _ => Vec::new(),
            };
            let mips = view.faces[0].len() > 1 || view.linear.0 != view.linear.1;
            for q in (0..N).step_by(4) {
                let mut lod = 0.0;
                if mips && matches!(t.pick, Pick::Near | Pick::Slopes) {
                    let is_cube = t.kind.shape == Shape::Cube;
                    let m = match is_cube {
                        true => p.map(|p| p[q].abs()).into_iter().fold(1e-9, f32::max),
                        false => 1.0,
                    };
                    let (mut dx, mut dy) = (0.0f32, 0.0f32);
                    for k in 0..3 {
                        let s = if is_cube { size[0] * 0.5 / m } else { size[k] };
                        let (a, b) = match t.pick {
                            Pick::Slopes => (slopes[k][q], slopes[k + 3][q]),
                            _ => (p[k][q + 1] - p[k][q], p[k][q + 2] - p[k][q]),
                        };
                        dx += (a * s) * (a * s);
                        dy += (b * s) * (b * s);
                    }
                    lod = 0.5 * log2(dx.max(dy));
                }
                for i in q..q + 4 {
                    let lod = match t.pick {
                        Pick::Level => more[i],
                        Pick::Near => lod + more[i],
                        _ => lod,
                    };
                    // (what isn't a number is nowhere)
                    let at =
                        [p[0][i], p[1][i], p[2][i]].map(|v| if v.abs() < 1e30 { v } else { 0.0 });
                    let (face, at) = match t.kind.shape {
                        Shape::Cube => {
                            let (f, at, _) = cube(at);
                            (f, at)
                        }
                        _ => (0, at),
                    };
                    let v = look.sample(face, at, depth[i], lod);
                    for k in 0..4 {
                        out[k][i] = v[k];
                    }
                }
            }
        }
    }
    for (o, v) in t.out.iter().zip(out) {
        *r.get_mut(*o) = v;
    }
}

/// Make the mipmaps below `base` of one face.
pub fn mipmaps(face: &mut Vec<Option<Level>>, base: usize, deep: bool) {
    let mut i = base;
    while let Some(Some(l)) = face.get(i) {
        let d1 = if deep { (l.d / 2).max(1) } else { l.d };
        if l.w <= 1 && l.h <= 1 && d1 == l.d {
            break;
        }
        let mut m = Level::new(
            (l.w / 2).max(1),
            (l.h / 2).max(1),
            d1,
            l.format,
            l.internal,
            l.ty,
        );
        let two = |v: u32, n: u32| [(2 * v).min(n - 1), (2 * v + 1).min(n - 1)];
        let mut at = 0;
        for z in 0..m.d {
            let zs = if deep { two(z, l.d) } else { [z, z] };
            for y in 0..m.h {
                let ys = two(y, l.h);
                for x in 0..m.w {
                    let xs = two(x, l.w);
                    let mut sum = [0.0f32; 4];
                    for z in zs {
                        for y in ys {
                            for x in xs {
                                let t = l.texel(x as i32, y as i32, z as i32);
                                sum = std::array::from_fn(|k| sum[k] + t[k] * 0.125);
                            }
                        }
                    }
                    match &mut m.store {
                        Store::U8(v) => {
                            if l.format.srgb {
                                for c in &mut sum[..3] {
                                    *c = unlight(*c);
                                }
                            }
                            v[at] = sum.map(to_u8);
                        }
                        Store::F32(v) => v[at] = sum,
                        _ => {}
                    }
                    at += 1;
                }
            }
        }
        i += 1;
        if face.len() <= i {
            face.push(None);
        }
        face[i] = Some(m);
    }
}
