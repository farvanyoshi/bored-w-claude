//! From vertices to pixels.
//!
//! A drawing is cut into chunks of primitives. For each, the vertices run
//! in batches of [`N`] (one that several primitives share runs once), then
//! triangles are clipped and set up, and rows of pixels are filled. Which
//! pixels of a row a triangle covers comes from exact arithmetic, one
//! division for each edge, so triangles that touch share no pixel and
//! leave no gap. Pixels go to the shader in groups of 2 by 2, many
//! triangles in one batch. Large chunks are shared out to threads by bands
//! of rows, so no two write the same pixel and the order stays.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Mutex;

use crate::exec::{run, Env, Lane, Op, Regs, Stop, N};
use crate::link::Program;
use crate::texture::{compare, light, to_u8, unlight, Store, View};

/// Primitives of a chunk.
const CHUNK: usize = 8192;
/// Pixel instructions that are worth another thread.
const WORTH: u64 = 4_000_000;
const MAX_THREADS: usize = 8;
/// Positions have this many steps a pixel.
const SUB: i64 = 256;
/// How far outside the picture (in its halves) triangles aren't cut.
const GUARD: f32 = 4.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shape {
    Points,
    Lines,
    Triangles,
}

/// Where an attribute comes from.
#[derive(Clone, Copy)]
pub enum Attr<'a> {
    /// The same for all: bits.
    Fixed([u32; 4]),
    Array {
        data: &'a [u8],
        offset: usize,
        stride: usize,
        size: usize,
        ty: u32,
        normalized: bool,
        /// Whole numbers stay whole.
        int: bool,
        divisor: u32,
    },
}

/// Bytes of a number of an attribute.
pub fn type_size(ty: u32) -> usize {
    match ty {
        0x1400 | 0x1401 => 1,
        0x1402 | 0x1403 | 0x140b => 2,
        _ => 4,
    }
}

impl Attr<'_> {
    fn read(&self, vertex: u32, instance: u32, k: usize) -> f32 {
        match self {
            Attr::Fixed(v) => f32::from_bits(v[k]),
            Attr::Array {
                data,
                offset,
                stride,
                size,
                ty,
                normalized,
                int,
                divisor,
            } => {
                if k >= *size {
                    let one = if *int { f32::from_bits(1) } else { 1.0 };
                    return if k == 3 { one } else { 0.0 };
                }
                let i = instance.checked_div(*divisor).unwrap_or(vertex);
                let packed = matches!(ty, 0x8368 | 0x8d9f);
                let n = type_size(*ty);
                let at = offset + i as usize * stride + if packed { 0 } else { k * n };
                let Some(b) = data.get(at..at + n) else {
                    return 0.0;
                };
                let whole = |v: i64, max: f32| {
                    if *int {
                        f32::from_bits(v as u32)
                    } else if *normalized {
                        (v as f32 / max).max(-1.0)
                    } else {
                        v as f32
                    }
                };
                match ty {
                    0x1406 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                    0x1400 => whole(b[0] as i8 as i64, 127.0),
                    0x1401 => whole(b[0] as i64, 255.0),
                    0x1402 => whole(i16::from_le_bytes([b[0], b[1]]) as i64, 32767.0),
                    0x1403 => whole(u16::from_le_bytes([b[0], b[1]]) as i64, 65535.0),
                    0x140b => crate::exec::from_half(u16::from_le_bytes([b[0], b[1]])),
                    0x1404 => whole(
                        i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as i64,
                        i32::MAX as f32,
                    ),
                    0x1405 => whole(
                        u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as i64,
                        u32::MAX as f32,
                    ),
                    _ => {
                        let w = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                        let bits = if k == 3 { 2 } else { 10 };
                        let up = w << (32 - bits - 10 * k as u32);
                        let max = (1 << bits) - 1;
                        match ty {
                            0x8368 => whole((up >> (32 - bits)) as i64, max as f32),
                            _ => whole((up as i32 >> (32 - bits)) as i64, (max >> 1) as f32),
                        }
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stencil {
    pub func: u32,
    pub value: i32,
    pub mask: u32,
    pub write: u32,
    /// stencil fails, depth fails, both pass
    pub ops: [u32; 3],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Blend {
    /// colour and alpha
    pub eq: [u32; 2],
    /// source and target, colour and alpha
    pub src: [u32; 2],
    pub dst: [u32; 2],
    pub color: [f32; 4],
}

/// The fixed part of the pipeline.
#[derive(Clone, Debug)]
pub struct Fixed {
    pub viewport: [i32; 4],
    pub range: [f32; 2],
    /// `x0, y0, x1, y1` that may be written.
    pub clip: [i32; 4],
    /// The sides that are left out: front, back.
    pub cull: [bool; 2],
    pub clockwise: bool,
    pub offset: Option<[f32; 2]>,
    pub depth: Option<u32>,
    pub depth_write: bool,
    pub stencil: Option<[Stencil; 2]>,
    pub blend: Option<Blend>,
    pub mask: [bool; 4],
}

/// A picture that is drawn on, bottom row first.
pub struct Plane<'a> {
    pub store: &'a mut Store,
    pub has: [bool; 4],
    pub srgb: bool,
    /// Pixels before it (a layer of a texture).
    pub from: usize,
}

pub struct Target<'a> {
    pub width: usize,
    pub height: usize,
    /// By the number of the shader's output.
    pub colors: Vec<Option<Plane<'a>>>,
    pub depth: Option<&'a mut [f32]>,
    pub stencil: Option<&'a mut [u8]>,
}

pub struct Drawing<'a> {
    pub program: &'a Program,
    pub fixed: &'a Fixed,
    pub attrs: &'a [Attr<'a>],
    pub uniforms: [&'a [u32]; 2],
    pub views: [&'a [View<'a>]; 2],
    pub stop: &'a Stop,
    pub shape: Shape,
}

// ------------------------------------------------------------ vertices

#[derive(Default)]
struct Verts {
    pos: Vec<[f32; 4]>,
    size: Vec<f32>,
    vary: Vec<f32>,
}

/// Primitives collected until there are enough.
#[derive(Default)]
struct Chunk {
    /// vertex and instance
    keys: Vec<(u32, u32)>,
    prims: Vec<[u32; 3]>,
    /// where a vertex was put lately
    seen: Vec<u32>,
}

impl Chunk {
    fn vertex(&mut self, key: (u32, u32)) -> u32 {
        if self.seen.is_empty() {
            self.seen = vec![u32::MAX; 4096];
        }
        let h = key.0.wrapping_add(key.1.wrapping_mul(1031)) as usize % 4096;
        let at = self.seen[h];
        if self.keys.get(at as usize) == Some(&key) {
            return at;
        }
        self.keys.push(key);
        self.seen[h] = self.keys.len() as u32 - 1;
        self.seen[h]
    }
}

/// Draw the primitives `next` gives (their vertices, and the instance).
/// How many pixels passed; `None` when the time ran out.
pub fn draw(
    d: &Drawing,
    t: &mut Target,
    next: &mut dyn FnMut() -> Option<([u32; 3], u32)>,
) -> Option<u64> {
    let mut regs = Regs::default();
    regs.fit(d.program.vs.regs);
    let env = Env {
        uniforms: d.uniforms[0],
        textures: d.views[0],
        stop: d.stop,
    };
    run(&d.program.vs.before, &d.program.vs.tex, &mut regs, &env);
    let mut c = Chunk::default();
    let mut pool = Vec::new();
    let mut passed = 0;
    let corners = match d.shape {
        Shape::Points => 1,
        Shape::Lines => 2,
        Shape::Triangles => 3,
    };
    loop {
        let p = next();
        if let Some((v, inst)) = p {
            let mut at = [0; 3];
            for k in 0..corners {
                at[k] = c.vertex((v[k], inst));
            }
            c.prims.push(at);
        }
        if c.prims.len() >= CHUNK || p.is_none() {
            if !c.prims.is_empty() {
                let nv = d.program.varyings.len();
                let v = vertices(d, &c.keys, &mut regs, &env, 5, nv)?;
                let set = setup(d, &c.prims, v);
                passed += fill(d, t, &set, &mut pool)?;
                c.keys.clear();
                c.prims.clear();
            }
            if p.is_none() {
                return Some(passed);
            }
        }
    }
}

/// Run the vertices of the primitives `next` gives, each for itself, and
/// give what is captured to `out`. `None` when the time ran out.
pub fn capture(
    d: &Drawing,
    next: &mut dyn FnMut() -> Option<([u32; 3], u32)>,
    out: &mut dyn FnMut(&[f32]),
) -> Option<()> {
    let mut regs = Regs::default();
    regs.fit(d.program.vs.regs);
    let env = Env {
        uniforms: d.uniforms[0],
        textures: d.views[0],
        stop: d.stop,
    };
    run(&d.program.vs.before, &d.program.vs.tex, &mut regs, &env);
    let from = 5 + d.program.varyings.len();
    let n: usize = d.program.taken.iter().map(|t| t.size).sum();
    let corners = match d.shape {
        Shape::Points => 1,
        Shape::Lines => 2,
        Shape::Triangles => 3,
    };
    let mut keys = Vec::new();
    loop {
        let p = next();
        if let Some((v, inst)) = p {
            keys.extend(v[..corners].iter().map(|v| (*v, inst)));
        }
        if keys.len() >= CHUNK || p.is_none() {
            let v = vertices(d, &keys, &mut regs, &env, from, n)?;
            v.vary.chunks_exact(n.max(1)).for_each(&mut *out);
            keys.clear();
        }
        if p.is_none() {
            return Some(());
        }
    }
}

/// `nv` of the outputs from `from` on are kept beside the place and size.
fn vertices(
    d: &Drawing,
    keys: &[(u32, u32)],
    r: &mut Regs,
    env: &Env,
    from: usize,
    nv: usize,
) -> Option<Verts> {
    let p = d.program;
    let mut v = Verts::default();
    for keys in keys.chunks(N) {
        for a in &p.attribs {
            let rows = a.ty.size() / a.columns();
            for (i, reg) in a.regs.iter().enumerate() {
                let Some(reg) = reg else { continue };
                let from = &d.attrs[a.location as usize + i / rows];
                let to = r.get_mut(*reg);
                for (to, (vertex, inst)) in to.iter_mut().zip(keys) {
                    *to = from.read(*vertex, *inst, i % rows);
                }
            }
        }
        for (reg, second) in [(p.vertex_id, false), (p.instance_id, true)] {
            if let Some(reg) = reg {
                for (to, k) in r.get_mut(reg).iter_mut().zip(keys) {
                    *to = f32::from_bits(if second { k.1 } else { k.0 });
                }
            }
        }
        if d.stop.check() || !run(&p.vs.main, &p.vs.tex, r, env) {
            return None;
        }
        for i in 0..keys.len() {
            v.pos.push([0, 1, 2, 3].map(|k| r.get(p.outs[k])[i]));
            v.size.push(r.get(p.outs[4])[i]);
            v.vary.extend((0..nv).map(|k| r.get(p.outs[from + k])[i]));
        }
    }
    Some(v)
}

// ------------------------------------------------------------ setup

/// A value over the screen: at the origin of the primitive, and what a
/// pixel to the right and up adds.
type Slope = [f32; 3];

struct Tri {
    /// `x0, y0, x1, y1`
    bounds: [i32; 4],
    /// inside: `a x + b y + c >= 0` for each, in steps
    edges: [[i64; 3]; 3],
    /// (a point has none)
    count: usize,
    origin: [f32; 2],
    z: Slope,
    /// 1 / w
    w: Slope,
    front: bool,
    /// The first of its varyings in `Set::slopes`; then the place in a
    /// point.
    slopes: usize,
}

#[derive(Default)]
struct Set {
    tris: Vec<Tri>,
    slopes: Vec<Slope>,
}

/// A corner on the screen.
#[derive(Clone, Copy)]
struct Corner {
    x: i64,
    y: i64,
    z: f32,
    w: f32,
    vary: usize,
}

fn setup(d: &Drawing, prims: &[[u32; 3]], mut v: Verts) -> Set {
    let nv = d.program.varyings.len();
    let mut s = Set::default();
    let vp = d.fixed.viewport.map(|v| v as f32);
    let [near, far] = d.fixed.range;
    let corner = |v: &Verts, i: usize| {
        let p = v.pos[i];
        let w = 1.0 / p[3];
        let x = (p[0] * w * 0.5 + 0.5) * vp[2] + vp[0];
        let y = (p[1] * w * 0.5 + 0.5) * vp[3] + vp[1];
        let step = |v: f32| (v as f64 * SUB as f64).round().clamp(-1e9, 1e9) as i64;
        Corner {
            x: step(x),
            y: step(y),
            z: (p[2] * w * 0.5 + 0.5) * (far - near) + near,
            w,
            vary: i * nv,
        }
    };
    let count = v.pos.len();
    for p in prims {
        // corners made by clipping go, once they are used
        v.pos.truncate(count);
        v.vary.truncate(count * nv);
        match d.shape {
            Shape::Triangles => {
                let poly = clip(&mut v, &p.map(|i| i as usize), nv);
                for k in 2..poly.len() {
                    let c = [poly[0], poly[k - 1], poly[k]].map(|i| corner(&v, i));
                    let last = p[2] as usize * nv;
                    s.triangle(d, &v.vary, c, last, None);
                }
            }
            Shape::Lines => {
                let poly = clip(&mut v, &[p[0] as usize, p[1] as usize], nv);
                if poly.len() < 2 {
                    continue;
                }
                // a pixel wide across the direction it goes less in
                let [a, b] = [poly[0], poly[1]].map(|i| corner(&v, i));
                let half = SUB / 2;
                let flat = (b.x - a.x).abs() >= (b.y - a.y).abs();
                let (dx, dy) = if flat { (0, half) } else { (half, 0) };
                let off = |c: Corner, k: i64| Corner {
                    x: c.x + k * dx,
                    y: c.y + k * dy,
                    ..c
                };
                let last = p[1] as usize * nv;
                let q = [off(a, 1), off(b, 1), off(b, -1), off(a, -1)];
                s.triangle(d, &v.vary, [q[0], q[1], q[2]], last, Some(true));
                s.triangle(d, &v.vary, [q[0], q[2], q[3]], last, Some(true));
            }
            Shape::Points => {
                let i = p[0] as usize;
                let [x, y, z, w] = v.pos[i];
                // (what is left of a wide one shows, though its middle doesn't)
                if !(w > 0.0 && z.abs() <= w && x.abs() < 1e6 * w && y.abs() < 1e6 * w) {
                    continue;
                }
                let c = corner(&v, i);
                let size = v.size[i].clamp(1.0, 1024.0);
                let half = (size * SUB as f32 * 0.5) as i64;
                // pixels whose middle is inside
                let first = |v: i64| (v + SUB / 2 - 1).div_euclid(SUB) as i32;
                let bounds = [
                    first(c.x - half),
                    first(c.y - half),
                    first(c.x + half),
                    first(c.y + half),
                ];
                let origin = [c.x as f32 / SUB as f32, c.y as f32 / SUB as f32];
                let slopes = s.slopes.len();
                for k in 0..nv {
                    let a = v.vary[c.vary + k];
                    let flat = d.program.varyings[k].1;
                    s.slopes.push([if flat { a } else { a * c.w }, 0.0, 0.0]);
                }
                s.slopes.push([0.5, 1.0 / size, 0.0]);
                s.slopes.push([0.5, 0.0, -1.0 / size]);
                s.push(
                    d,
                    Tri {
                        bounds,
                        edges: [[0; 3]; 3],
                        count: 0,
                        origin,
                        z: [c.z, 0.0, 0.0],
                        w: [c.w, 0.0, 0.0],
                        front: true,
                        slopes,
                    },
                );
            }
        }
    }
    s
}

/// Cut off what is outside the near and far planes, and what is so far to
/// the sides that arithmetic would suffer. New corners go to `v`.
fn clip(v: &mut Verts, poly: &[usize], nv: usize) -> Vec<usize> {
    let line = poly.len() == 2;
    let planes: [&dyn Fn(&[f32; 4]) -> f32; 7] = [
        &|p| p[3] - 1e-7,
        &|p| p[3] + p[2],
        &|p| p[3] - p[2],
        &|p| GUARD * p[3] + p[0],
        &|p| GUARD * p[3] - p[0],
        &|p| GUARD * p[3] + p[1],
        &|p| GUARD * p[3] - p[1],
    ];
    let mut poly = poly.to_vec();
    for f in planes {
        let far: Vec<f32> = poly.iter().map(|i| f(&v.pos[*i])).collect();
        // (a corner that is no number is outside)
        if far.iter().all(|d| *d >= 0.0) {
            continue;
        }
        let mut out = Vec::new();
        for i in 0..poly.len() {
            let j = (i + 1) % poly.len();
            if far[i] >= 0.0 {
                out.push(poly[i]);
            }
            if (far[i] >= 0.0) != (far[j] >= 0.0) && !(line && i == 1) {
                let t = far[i] / (far[i] - far[j]);
                let (a, b) = (poly[i], poly[j]);
                let (pa, pb) = (v.pos[a], v.pos[b]);
                v.pos
                    .push(std::array::from_fn(|k| pa[k] + (pb[k] - pa[k]) * t));
                for k in 0..nv {
                    let (x, y) = (v.vary[a * nv + k], v.vary[b * nv + k]);
                    v.vary.push(x + (y - x) * t);
                }
                out.push(v.pos.len() - 1);
            }
        }
        if out.iter().any(|i| v.pos[*i].iter().any(|c| !c.is_finite())) {
            return Vec::new();
        }
        poly = out;
        if poly.len() < 2 {
            break;
        }
    }
    poly
}

impl Set {
    fn push(&mut self, d: &Drawing, mut t: Tri) {
        let c = d.fixed.clip;
        let b = &mut t.bounds;
        *b = [
            b[0].max(c[0]),
            b[1].max(c[1]),
            b[2].min(c[2]),
            b[3].min(c[3]),
        ];
        if b[0] < b[2] && b[1] < b[3] {
            self.tris.push(t);
        } else {
            self.slopes.truncate(t.slopes);
        }
    }

    /// `last`: the varyings of the corner that flat ones come from;
    /// `front`: known, for lines.
    fn triangle(
        &mut self,
        d: &Drawing,
        vary: &[f32],
        c: [Corner; 3],
        last: usize,
        front: Option<bool>,
    ) {
        let area = (c[1].x - c[0].x) * (c[2].y - c[0].y) - (c[2].x - c[0].x) * (c[1].y - c[0].y);
        if area == 0 {
            return;
        }
        let is_front = front.unwrap_or((area > 0) != d.fixed.clockwise);
        if front.is_none() && d.fixed.cull[!is_front as usize] {
            return;
        }
        let sign = area.signum();
        let mut edges = [[0; 3]; 3];
        for (i, e) in edges.iter_mut().enumerate() {
            let (p, q) = (c[i], c[(i + 1) % 3]);
            let (a, b) = (sign * (p.y - q.y), sign * (q.x - p.x));
            let k = -(a * p.x + b * p.y);
            // a pixel just on the edge belongs to one side only
            let mine = a > 0 || (a == 0 && b < 0);
            *e = [a, b, if mine { k } else { k - 1 }];
        }
        let x = c.map(|c| c.x);
        let y = c.map(|c| c.y);
        let low = |v: [i64; 3]| (v[0].min(v[1]).min(v[2]) - SUB / 2).div_euclid(SUB) as i32;
        let high = |v: [i64; 3]| (v[0].max(v[1]).max(v[2]) + SUB / 2).div_euclid(SUB) as i32 + 1;
        let bounds = [low(x), low(y), high(x), high(y)];

        let f = |v: i64| v as f64 / SUB as f64;
        let (x1, y1) = (f(x[1] - x[0]), f(y[1] - y[0]));
        let (x2, y2) = (f(x[2] - x[0]), f(y[2] - y[0]));
        let det = 1.0 / (x1 * y2 - x2 * y1);
        let slope = |v: [f32; 3]| {
            let (a, b) = ((v[1] - v[0]) as f64, (v[2] - v[0]) as f64);
            [
                v[0],
                ((a * y2 - b * y1) * det) as f32,
                ((b * x1 - a * x2) * det) as f32,
            ]
        };
        let slopes = self.slopes.len();
        for (k, (_, flat)) in d.program.varyings.iter().enumerate() {
            self.slopes.push(match flat {
                true => [vary[last + k], 0.0, 0.0],
                false => slope(c.map(|c| vary[c.vary + k] * c.w)),
            });
        }
        self.slopes.extend([[0.0; 3]; 2]);
        let mut z = slope(c.map(|c| c.z));
        if let Some([factor, units]) = d.fixed.offset {
            z[0] += z[1].abs().max(z[2].abs()) * factor + units * (1.0 / 16_777_216.0);
        }
        self.push(
            d,
            Tri {
                bounds,
                edges,
                count: 3,
                origin: [f(x[0]) as f32, f(y[0]) as f32],
                z,
                w: slope(c.map(|c| c.w)),
                front: is_front,
                slopes,
            },
        );
    }
}

// ------------------------------------------------------------ rows

/// The pixels of row `y` inside `t`.
fn span(t: &Tri, y: i32) -> (i32, i32) {
    let [mut x0, y0, mut x1, y1] = t.bounds;
    if y < y0 || y >= y1 {
        return (0, 0);
    }
    for [a, b, c] in &t.edges[..t.count] {
        // a (SUB x + SUB / 2) + k >= 0
        let k = b * (y as i64 * SUB + SUB / 2) + c + a * (SUB / 2);
        let step = a * SUB;
        if *a > 0 {
            x0 = x0.max(
                (-k).div_euclid(step)
                    .saturating_add(((-k).rem_euclid(step) > 0) as i64)
                    .clamp(-(1 << 30), 1 << 30) as i32,
            );
        } else if *a < 0 {
            let last = k.div_euclid(-step).clamp(-(1 << 30), 1 << 30) as i32;
            x1 = x1.min(last + 1);
        } else if k < 0 {
            return (0, 0);
        }
    }
    (x0, x1.max(x0))
}

enum Pixels<'a> {
    U8(&'a mut [[u8; 4]]),
    F32(&'a mut [[f32; 4]]),
    U32(&'a mut [[u32; 4]]),
}

/// Some rows of the target, for one thread.
struct Band<'a> {
    y0: usize,
    y1: usize,
    colors: Vec<Option<(Pixels<'a>, [bool; 4], bool)>>,
    depth: Option<&'a mut [f32]>,
    stencil: Option<&'a mut [u8]>,
}

/// Cut `t` into bands of `rows` rows.
fn bands<'a>(t: &'a mut Target, y0: usize, y1: usize, rows: usize) -> Vec<Band<'a>> {
    let w = t.width;
    let mut out: Vec<Band> = (y0..y1)
        .step_by(rows)
        .map(|y| Band {
            y0: y,
            y1: (y + rows).min(y1),
            colors: Vec::new(),
            depth: None,
            stencil: None,
        })
        .collect();
    let part = y0 * w..y1 * w;
    for c in &mut t.colors {
        let Some(c) = c else {
            out.iter_mut().for_each(|b| b.colors.push(None));
            continue;
        };
        let part = c.from + part.start..c.from + part.end;
        let (has, srgb) = (c.has, c.srgb);
        let all: Vec<Pixels> = match &mut *c.store {
            Store::U8(v) => v[part].chunks_mut(rows * w).map(Pixels::U8).collect(),
            Store::F32(v) => v[part].chunks_mut(rows * w).map(Pixels::F32).collect(),
            Store::U32(v) => v[part].chunks_mut(rows * w).map(Pixels::U32).collect(),
            Store::Depth(_) => Vec::new(),
        };
        for (b, p) in out.iter_mut().zip(all) {
            b.colors.push(Some((p, has, srgb)));
        }
    }
    if let Some(d) = &mut t.depth {
        for (b, d) in out.iter_mut().zip(d[part.clone()].chunks_mut(rows * w)) {
            b.depth = Some(d);
        }
    }
    if let Some(d) = &mut t.stencil {
        for (b, d) in out.iter_mut().zip(d[part].chunks_mut(rows * w)) {
            b.stencil = Some(d);
        }
    }
    out
}

/// Pixels waiting for the shader, in groups of four.
struct Batch<'a> {
    d: &'a Drawing<'a>,
    set: &'a Set,
    regs: Regs,
    /// Which triangle, and the lower left pixel.
    quads: Vec<(u32, i32, i32)>,
    /// Which lanes are really covered.
    cover: [bool; N],
    width: usize,
    passed: u64,
    /// Depth and stencil are decided before the shader runs.
    early: bool,
}

fn threads() -> usize {
    static T: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *T.get_or_init(|| {
        let n = std::thread::available_parallelism().map_or(1, |n| n.get());
        n.min(MAX_THREADS)
    })
}

/// Draw all of `set` in the bands `next` gives.
fn work<'b>(
    d: &Drawing,
    set: &Set,
    width: usize,
    regs: Regs,
    next: &mut dyn FnMut() -> Option<Band<'b>>,
) -> (Regs, u64) {
    let p = d.program;
    let mut b = Batch {
        d,
        set,
        regs,
        quads: Vec::with_capacity(N / 4),
        cover: [false; N],
        width,
        passed: 0,
        early: p.kept.is_none() && p.depth.is_none() && d.fixed.stencil.is_none(),
    };
    while let Some(mut band) = next() {
        b.band(&mut band);
        if d.stop.check() {
            break;
        }
    }
    (b.regs, b.passed)
}

fn fill(d: &Drawing, t: &mut Target, set: &Set, pool: &mut Vec<Regs>) -> Option<u64> {
    let y0 = set.tris.iter().map(|t| t.bounds[1]).min();
    let y1 = set.tris.iter().map(|t| t.bounds[3]).max();
    let (Some(y0), Some(y1)) = (y0, y1) else {
        // (nothing of it is in the picture)
        return Some(0);
    };
    let (y0, y1) = (y0 as usize & !1, y1 as usize);
    let area = |t: &Tri| (t.bounds[2] - t.bounds[0]) as u64 * (t.bounds[3] - t.bounds[1]) as u64;
    let each = d.program.fs.main.len() as u64 + 40 * d.program.fs.tex.len() as u64 + 20;
    // (how often loops turn isn't known: many times)
    let loops = d.program.fs.main.iter().any(|i| i.op == Op::JumpAny);
    let each = if loops { each * 32 } else { each };
    let effort = set.tris.iter().map(area).sum::<u64>() / 2 * each;
    let n = threads().min((effort / WORTH) as usize + 1);
    let width = t.width;
    // registers with what the drawing has in common already in them
    if pool.is_empty() {
        for _ in 0..threads() {
            pool.push(Regs::default());
        }
    }
    let env = Env {
        uniforms: d.uniforms[1],
        textures: d.views[1],
        stop: d.stop,
    };
    for r in &mut pool[..n] {
        if r.is_empty() {
            r.fit(d.program.fs.regs);
            run(&d.program.fs.before, &d.program.fs.tex, r, &env);
        }
    }
    let mut passed = 0;
    if n == 1 {
        let mut all = bands(t, y0, y1, y1 - y0).into_iter();
        let (r, k) = work(d, set, width, std::mem::take(&mut pool[0]), &mut || {
            all.next()
        });
        pool[0] = r;
        passed = k;
    } else {
        let rows = ((y1 - y0) / (n * 4)).next_multiple_of(2).max(2);
        let all: Vec<Mutex<Option<Band>>> = bands(t, y0, y1, rows)
            .into_iter()
            .map(|b| Mutex::new(Some(b)))
            .collect();
        let next = AtomicUsize::new(0);
        let sum = AtomicU64::new(0);
        std::thread::scope(|s| {
            for r in &mut pool[..n] {
                let (all, next, sum) = (&all, &next, &sum);
                s.spawn(move || {
                    let mut take = || {
                        let b = all.get(next.fetch_add(1, Relaxed))?;
                        b.lock().ok()?.take()
                    };
                    let (regs, k) = work(d, set, width, std::mem::take(r), &mut take);
                    *r = regs;
                    sum.fetch_add(k, Relaxed);
                });
            }
        });
        passed += sum.load(Relaxed);
    }
    (!d.stop.check()).then_some(passed)
}

impl Batch<'_> {
    fn band(&mut self, band: &mut Band) {
        let set = self.set;
        for (i, t) in set.tris.iter().enumerate() {
            let y0 = (t.bounds[1].max(band.y0 as i32)) & !1;
            let y1 = t.bounds[3].min(band.y1 as i32);
            let mut y = y0;
            while y < y1 {
                let inside = |y: i32| {
                    if y >= band.y0 as i32 && y < band.y1 as i32 {
                        span(t, y)
                    } else {
                        (0, 0)
                    }
                };
                let rows = [inside(y), inside(y + 1)];
                let some = rows.iter().filter(|r| r.0 < r.1);
                let from = some.clone().map(|r| r.0).min().unwrap_or(0) & !1;
                let to = some.map(|r| r.1).max().unwrap_or(0);
                let mut x = from;
                while x < to {
                    let mut any = false;
                    let at = self.quads.len() * 4;
                    for l in 0..4 {
                        let (px, r) = (x + (l & 1), rows[(l >> 1) as usize]);
                        let mut c = px >= r.0 && px < r.1;
                        if c && self.early {
                            c = self.depth(band, t, px, y + (l >> 1));
                        }
                        self.cover[at + l as usize] = c;
                        any |= c;
                    }
                    if any {
                        self.quads.push((i as u32, x, y));
                        if self.quads.len() == N / 4 {
                            self.flush(band);
                        }
                    }
                    x += 2;
                }
                y += 2;
            }
            if i & 255 == 0 && self.d.stop.check() {
                return;
            }
        }
        self.flush(band);
    }

    /// The depth test of a pixel, and its write.
    #[inline(always)]
    fn depth(&self, band: &mut Band, t: &Tri, x: i32, y: i32) -> bool {
        let f = self.d.fixed;
        let (Some(func), Some(depth)) = (f.depth, &mut band.depth) else {
            return true;
        };
        let z = t.z[0]
            + (x as f32 + 0.5 - t.origin[0]) * t.z[1]
            + (y as f32 + 0.5 - t.origin[1]) * t.z[2];
        let z = z.clamp(0.0, 1.0);
        let old = &mut depth[(y as usize - band.y0) * self.width + x as usize];
        let pass = compare(func, z, *old);
        if pass && f.depth_write {
            *old = z;
        }
        pass
    }

    fn flush(&mut self, band: &mut Band) {
        let n = self.quads.len();
        if n == 0 {
            return;
        }
        let p = self.d.program;
        let (mut px, mut py): (Lane, Lane) = ([0.0; N], [0.0; N]);
        let mut w = [1.0f32; N];
        let mut z = [0.0f32; N];
        // pixels of one triangle, together
        let mut runs: Vec<(usize, usize, &Tri)> = Vec::new();
        for (q, (i, x, y)) in self.quads.iter().enumerate() {
            let t = &self.set.tris[*i as usize];
            match runs.last_mut() {
                Some(r) if std::ptr::eq(r.2, t) => r.1 = q * 4 + 4,
                _ => runs.push((q * 4, q * 4 + 4, t)),
            }
            for l in 0..4 {
                px[q * 4 + l] = (x + (l as i32 & 1)) as f32 + 0.5 - t.origin[0];
                py[q * 4 + l] = (y + (l as i32 >> 1)) as f32 + 0.5 - t.origin[1];
            }
        }
        let over = |s: &Slope, i: usize| s[0] + px[i] * s[1] + py[i] * s[2];
        for (a, b, t) in &runs {
            for i in *a..*b {
                w[i] = over(&t.w, i);
                z[i] = over(&t.z, i).clamp(0.0, 1.0);
            }
        }
        for (k, (reg, flat)) in p.varyings.iter().enumerate() {
            let Some(reg) = reg else { continue };
            let to = self.regs.get_mut(*reg);
            for (a, b, t) in &runs {
                let s = &self.set.slopes[t.slopes + k];
                if *flat {
                    to[*a..*b].fill(s[0]);
                } else {
                    for i in *a..*b {
                        to[i] = over(s, i) / w[i];
                    }
                }
            }
        }
        for (k, reg) in p.point.iter().enumerate() {
            let Some(reg) = reg else { continue };
            for (a, b, t) in &runs {
                let s = &self.set.slopes[t.slopes + p.varyings.len() + k];
                for i in *a..*b {
                    self.regs.get_mut(*reg)[i] = over(s, i);
                }
            }
        }
        for (k, reg) in p.coord.iter().enumerate() {
            let Some(reg) = reg else { continue };
            let to = self.regs.get_mut(*reg);
            for (a, b, t) in &runs {
                for i in *a..*b {
                    to[i] = match k {
                        0 => px[i] + t.origin[0],
                        1 => py[i] + t.origin[1],
                        2 => z[i],
                        _ => w[i],
                    };
                }
            }
        }
        if let Some(reg) = p.front {
            for (a, b, t) in &runs {
                let v = f32::from_bits(if t.front { !0 } else { 0 });
                self.regs.get_mut(reg)[*a..*b].fill(v);
            }
        }
        self.cover[n * 4..].fill(false);
        let env = Env {
            uniforms: self.d.uniforms[1],
            textures: self.d.views[1],
            stop: self.d.stop,
        };
        if !run(&p.fs.main, &p.fs.tex, &mut self.regs, &env) {
            self.quads.clear();
            return;
        }
        if !self.early {
            for i in 0..n * 4 {
                if !self.cover[i] {
                    continue;
                }
                if p.kept.is_some_and(|r| self.regs.get(r)[i].to_bits() == 0) {
                    self.cover[i] = false;
                    continue;
                }
                let (t, x, y) = self.quads[i / 4];
                let t = &self.set.tris[t as usize];
                let at = (y as usize + (i >> 1 & 1) - band.y0) * self.width + x as usize + (i & 1);
                let z = match p.depth {
                    Some(r) => self.regs.get(r)[i].clamp(0.0, 1.0),
                    None => z[i],
                };
                self.cover[i] = late(self.d.fixed, band, at, z, t.front);
            }
        }
        self.passed += self.cover.iter().filter(|c| **c).count() as u64;
        for (place, regs) in &p.colors {
            if let Some(Some(c)) = band.colors.get_mut(*place as usize) {
                self.write(c, regs, band.y0);
            }
        }
        self.quads.clear();
    }

    fn write(&self, to: &mut (Pixels, [bool; 4], bool), regs: &[u16], y0: usize) {
        let f = self.d.fixed;
        let (pixels, has, srgb) = to;
        let mask: [bool; 4] = std::array::from_fn(|k| has[k] && f.mask[k]);
        let src: [Lane; 4] = std::array::from_fn(|k| match regs.get(k) {
            Some(r) => *self.regs.get(*r),
            None => [if k == 3 { 1.0 } else { 0.0 }; N],
        });
        let all = mask == [true; 4];
        // (where numbers end at 1, so does the constant colour)
        let low = f.blend.map(|b| Blend {
            color: b.color.map(|v| v.clamp(0.0, 1.0)),
            ..b
        });
        for (q, (_, x, y)) in self.quads.iter().enumerate() {
            for l in 0..4 {
                let i = q * 4 + l;
                if !self.cover[i] {
                    continue;
                }
                let at = (*y as usize + (l >> 1) - y0) * self.width + *x as usize + (l & 1);
                let s = [src[0][i], src[1][i], src[2][i], src[3][i]];
                match pixels {
                    Pixels::U8(p) => {
                        let old = p[at];
                        let mut c = s.map(|v| v.clamp(0.0, 1.0));
                        if let Some(b) = &low {
                            let mut d = old.map(|v| v as f32 * (1.0 / 255.0));
                            if *srgb {
                                let t = light();
                                for k in 0..3 {
                                    d[k] = t[old[k] as usize];
                                }
                            }
                            if !has[3] {
                                d[3] = 1.0;
                            }
                            c = blend(b, c, d).map(|v| v.clamp(0.0, 1.0));
                        }
                        if *srgb {
                            for c in &mut c[..3] {
                                *c = unlight(*c);
                            }
                        }
                        let c = c.map(to_u8);
                        p[at] = match all {
                            true => c,
                            false => std::array::from_fn(|k| if mask[k] { c[k] } else { old[k] }),
                        };
                    }
                    Pixels::F32(p) => {
                        let old = p[at];
                        let c = match &f.blend {
                            Some(b) => blend(b, s, old),
                            None => s,
                        };
                        p[at] = std::array::from_fn(|k| if mask[k] { c[k] } else { old[k] });
                    }
                    Pixels::U32(p) => {
                        let old = p[at];
                        p[at] =
                            std::array::from_fn(|k| if mask[k] { s[k].to_bits() } else { old[k] });
                    }
                }
            }
        }
    }
}

/// Stencil and depth, after the shader.
fn late(f: &Fixed, band: &mut Band, at: usize, z: f32, front: bool) -> bool {
    let depth = |band: &mut Band| match (f.depth, &mut band.depth) {
        (Some(func), Some(d)) => {
            let pass = compare(func, z, d[at]);
            if pass && f.depth_write {
                d[at] = z;
            }
            pass
        }
        _ => true,
    };
    let (Some(st), true) = (&f.stencil, band.stencil.is_some()) else {
        return depth(band);
    };
    let st = &st[!front as usize];
    let old = band.stencil.as_ref().map_or(0, |s| s[at]);
    let value = st.value.clamp(0, 255) as u32;
    let pass = compare(
        st.func,
        (value & st.mask & 255) as f32,
        (old as u32 & st.mask) as f32,
    );
    let (op, pass) = match pass {
        false => (st.ops[0], false),
        true => match depth(band) {
            false => (st.ops[1], false),
            true => (st.ops[2], true),
        },
    };
    let new = match op {
        0 => 0,
        0x1e01 => value as u8,
        0x1e02 => old.saturating_add(1),
        0x1e03 => old.saturating_sub(1),
        0x150a => !old,
        0x8507 => old.wrapping_add(1),
        0x8508 => old.wrapping_sub(1),
        _ => old,
    };
    if let Some(s) = &mut band.stencil {
        let w = st.write as u8;
        s[at] = (old & !w) | (new & w);
    }
    pass
}

#[inline]
fn blend(b: &Blend, s: [f32; 4], d: [f32; 4]) -> [f32; 4] {
    let factor = |f: u32, k: usize| match f {
        0 => 0.0,
        1 => 1.0,
        0x300 => s[k],
        0x301 => 1.0 - s[k],
        0x302 => s[3],
        0x303 => 1.0 - s[3],
        0x304 => d[3],
        0x305 => 1.0 - d[3],
        0x306 => d[k],
        0x307 => 1.0 - d[k],
        0x308 if k == 3 => 1.0,
        0x308 => s[3].min(1.0 - d[3]),
        0x8001 => b.color[k],
        0x8002 => 1.0 - b.color[k],
        0x8003 => b.color[3],
        _ => 1.0 - b.color[3],
    };
    std::array::from_fn(|k| {
        let a = (k == 3) as usize;
        let (x, y) = (s[k] * factor(b.src[a], k), d[k] * factor(b.dst[a], k));
        match b.eq[a] {
            0x800a => x - y,
            0x800b => y - x,
            0x8007 => s[k].min(d[k]),
            0x8008 => s[k].max(d[k]),
            _ => x + y,
        }
    })
}
