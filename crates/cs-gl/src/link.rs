//! Two compiled shaders into a program.

use std::collections::HashMap;

use crate::exec::Code;
use crate::glsl::compile::{Shader, Slot, Stage};
use crate::glsl::ir::Val;
use crate::glsl::types::{Base, Struct, Ty};

/// Numbers that go from the vertices to the pixels: 16 vectors.
pub const MAX_VARYINGS: usize = 64;
pub const MAX_ATTRIBS: usize = 16;

#[derive(Debug, Clone)]
pub struct Attrib {
    pub name: String,
    pub ty: Ty,
    pub location: u32,
    /// A register for each number, if it is used.
    pub regs: Vec<Option<u16>>,
}

impl Attrib {
    /// How many locations it takes.
    pub fn columns(&self) -> usize {
        match self.ty {
            Ty::Num(_, c, _) => c as usize,
            _ => 1,
        }
    }
}

/// A uniform a script can set: a leaf of structures.
#[derive(Debug, Clone)]
pub struct Uniform {
    pub name: String,
    pub ty: Ty,
    /// 0 when it isn't an array.
    pub count: u32,
    /// The first slot in each stage that uses it.
    pub base: [Option<u32>; 2],
}

/// Where a number of a uniform block goes.
#[derive(Debug, Clone, Copy)]
pub struct Copy {
    pub stage: usize,
    pub slot: u32,
    pub at: u32,
}

#[derive(Debug, Clone, Default)]
pub struct Block {
    pub name: String,
    pub size: u32,
    pub binding: u32,
    pub copies: Vec<Copy>,
}

/// A varying that is written to a buffer.
#[derive(Debug, Clone)]
pub struct Captured {
    pub name: String,
    pub ty: Ty,
    pub count: u32,
    /// Numbers it has.
    pub size: usize,
}

#[derive(Debug, Default)]
pub struct Program {
    pub vs: Code,
    pub fs: Code,
    pub attribs: Vec<Attrib>,
    pub vertex_id: Option<u16>,
    pub instance_id: Option<u16>,
    /// Position, size, then the varyings, then what is captured
    /// (registers).
    pub outs: Vec<u16>,
    /// Register of the pixel's program, and if it isn't interpolated.
    pub varyings: Vec<(Option<u16>, bool)>,
    pub coord: [Option<u16>; 4],
    pub front: Option<u16>,
    pub point: [Option<u16>; 2],
    /// Which output, and its registers.
    pub colors: Vec<(u32, Vec<u16>)>,
    /// The kind of numbers of each output.
    pub kinds: Vec<(u32, Base)>,
    /// The outputs' names.
    pub results: Vec<(String, u32)>,
    pub taken: Vec<Captured>,
    pub kept: Option<u16>,
    pub depth: Option<u16>,
    pub uniforms: Vec<Uniform>,
    pub blocks: Vec<Block>,
    /// Slots of the uniforms that are samplers, for each stage in the
    /// order of the calls' numbers.
    pub samplers: [Vec<u32>; 2],
    pub slots: [u32; 2],
}

fn leaves(ty: &Ty, name: &str, base: u32, f: &mut dyn FnMut(&str, &Ty, u32, u32)) {
    match ty {
        Ty::Struct(s) => {
            let mut at = base;
            for (n, t) in &s.fields {
                leaves(t, &format!("{name}.{n}"), at, f);
                at += t.size() as u32;
            }
        }
        Ty::Array(t, n) => match &**t {
            Ty::Struct(_) | Ty::Array(..) => {
                for i in 0..*n {
                    let at = base + i * t.size() as u32;
                    leaves(t, &format!("{name}[{i}]"), at, f);
                }
            }
            t => f(&format!("{name}[0]"), t, *n, base),
        },
        t => f(name, t, 0, base),
    }
}

/// Alignment and size in a `std140` block.
fn layout(ty: &Ty, row: bool) -> (u32, u32) {
    let up = |v: u32, a: u32| v.div_ceil(a) * a;
    match ty {
        Ty::Num(_, 1, r) => {
            let a = match r {
                1 => 4,
                2 => 8,
                _ => 16,
            };
            (a, *r as u32 * 4)
        }
        Ty::Num(_, c, r) => (16, 16 * if row { *r } else { *c } as u32),
        Ty::Array(t, n) => {
            let (_, s) = layout(t, row);
            (16, up(s, 16) * n)
        }
        Ty::Struct(s) => (16, up(struct_size(s, row), 16)),
        _ => (4, 4),
    }
}

fn struct_size(s: &Struct, row: bool) -> u32 {
    let mut at = 0u32;
    for (_, t) in &s.fields {
        let (a, n) = layout(t, row);
        at = at.div_ceil(a) * a + n;
    }
    at
}

fn copies(ty: &Ty, row: bool, at: u32, slot: &mut u32, out: &mut Vec<(u32, u32)>) {
    match ty {
        Ty::Num(_, c, r) => {
            for i in 0..*c as u32 {
                for j in 0..*r as u32 {
                    let o = if row && *c > 1 {
                        j * 16 + i * 4
                    } else {
                        i * 16 + j * 4
                    };
                    out.push((*slot, at + o));
                    *slot += 1;
                }
            }
        }
        Ty::Array(t, n) => {
            let step = layout(ty, row).1 / n.max(&1);
            for i in 0..*n {
                copies(t, row, at + i * step, slot, out);
            }
        }
        Ty::Struct(s) => {
            let mut o = 0u32;
            for (_, t) in &s.fields {
                let (a, n) = layout(t, row);
                o = o.div_ceil(a) * a;
                copies(t, row, at + o, slot, out);
                o += n;
            }
        }
        _ => {}
    }
}

/// Link. `wanted` are the locations a script asked for.
///
/// `capture` are the varyings that go to buffers.
pub fn link(
    vs: &Shader,
    fs: &Shader,
    wanted: &HashMap<String, u32>,
    capture: &[String],
) -> Result<Program, String> {
    if vs.version != fs.version {
        return Err("the shaders have different versions".into());
    }
    let mut p = Program::default();

    // the pixel's program, and which varyings it needs
    let mut ins: Vec<Val> = Vec::new();
    for i in &fs.inputs {
        ins.extend(&i.values);
    }
    let mut outs: Vec<Val> = Vec::new();
    outs.extend(fs.kept);
    outs.extend(fs.position.first().filter(|_| fs.writes_depth));
    for o in &fs.outputs {
        outs.extend(&o.values);
    }
    let (code, at, regs) = fs.ir.finish(&ins, &outs).map_err(|e| e.to_string())?;
    p.fs = code;
    let mut regs = regs.into_iter();
    p.kept = fs.kept.and_then(|_| regs.next());
    if fs.writes_depth {
        p.depth = regs.next();
    }
    for (n, o) in fs.outputs.iter().enumerate() {
        let auto = if fs.outputs.len() == 1 { 0 } else { n as u32 };
        let width = match &o.ty {
            Ty::Array(t, _) => t.size(),
            t => t.size(),
        };
        let r: Vec<u16> = regs.by_ref().take(o.values.len()).collect();
        p.results.push((o.name.clone(), o.location.unwrap_or(auto)));
        for (i, r) in r.chunks(width.max(1)).enumerate() {
            let r = r.to_vec();
            p.kinds
                .push((o.location.unwrap_or(auto) + i as u32, o.ty.base()));
            p.colors.push((o.location.unwrap_or(auto) + i as u32, r));
        }
    }
    if p.colors.iter().any(|c| c.0 >= 4) {
        return Err("an output has too high a location".into());
    }
    let mut at = at.into_iter();
    let mut from: Vec<Val> = Vec::new();
    for i in &fs.inputs {
        let r: Vec<Option<u16>> = at.by_ref().take(i.values.len()).collect();
        match &*i.name {
            "gl_FragCoord" => p.coord.copy_from_slice(&r),
            "gl_FrontFacing" => p.front = r[0],
            "gl_PointCoord" => p.point.copy_from_slice(&r),
            _ if r.iter().all(Option::is_none) => {}
            _ => {
                let Some(o) = vs.outputs.iter().find(|o| o.name == i.name) else {
                    return Err(format!("the vertex shader has no varying '{}'", i.name));
                };
                if o.ty != i.ty {
                    return Err(format!("varying '{}' has two types", i.name));
                }
                let whole = match &i.ty {
                    Ty::Num(b, ..) => *b != Base::Float,
                    _ => false,
                };
                from.extend(&o.values);
                p.varyings.extend(r.iter().map(|r| (*r, i.flat || whole)));
            }
        }
    }
    if p.varyings.len() > MAX_VARYINGS {
        return Err("too many varyings".into());
    }

    // the vertex's program
    let mut ins: Vec<Val> = Vec::new();
    for i in &vs.inputs {
        ins.extend(&i.values);
    }
    let mut outs = vs.position.clone();
    outs.extend(from);
    let mut numbers = 0;
    for name in capture {
        // (one of an array may be meant)
        let (stem, at) = match name.strip_suffix(']').and_then(|n| n.rsplit_once('[')) {
            Some((s, n)) => (s, n.parse::<usize>().ok()),
            None => (&name[..], None),
        };
        if p.taken.iter().any(|t| t.name == *name) {
            return Err(format!("'{name}' is captured twice"));
        }
        let (ty, values) = match (name.as_str(), vs.outputs.iter().find(|o| o.name == stem)) {
            ("gl_Position", _) => (Ty::Num(Base::Float, 1, 4), &vs.position[..4]),
            ("gl_PointSize", _) => (Ty::Num(Base::Float, 1, 1), &vs.position[4..5]),
            (_, Some(o)) => (o.ty.clone(), &o.values[..]),
            _ => return Err(format!("the vertex shader has no varying '{name}'")),
        };
        let (ty, count, values) = match (ty, at) {
            (Ty::Array(t, _), Some(i)) => {
                let n = t.size();
                let part = values.get(i.saturating_mul(n)..i.saturating_mul(n).saturating_add(n));
                let Some(part) = part else {
                    return Err(format!("'{name}' is beyond the array"));
                };
                ((*t).clone(), 1, part)
            }
            (Ty::Array(t, n), None) => ((*t).clone(), n, values),
            (t, None) => (t, 1, values),
            _ => return Err(format!("'{stem}' is no array")),
        };
        numbers += values.len();
        outs.extend(values);
        p.taken.push(Captured {
            name: name.clone(),
            ty,
            count,
            size: values.len(),
        });
    }
    if numbers > MAX_VARYINGS {
        return Err("too many varyings to capture".into());
    }
    let (code, at, regs) = vs.ir.finish(&ins, &outs).map_err(|e| e.to_string())?;
    p.vs = code;
    p.outs = regs;
    let mut at = at.into_iter();
    let mut found: Vec<(&Slot, Vec<Option<u16>>)> = Vec::new();
    for i in &vs.inputs {
        let r: Vec<Option<u16>> = at.by_ref().take(i.values.len()).collect();
        match &*i.name {
            "gl_VertexID" => p.vertex_id = r[0],
            "gl_InstanceID" => p.instance_id = r[0],
            _ if r.iter().any(Option::is_some) => found.push((i, r)),
            _ => {}
        }
    }
    let columns = |t: &Ty| match t {
        Ty::Num(_, c, _) => *c as u32,
        _ => 1,
    };
    // (locations that are asked for go first)
    let ask = |s: &Slot| s.location.or_else(|| wanted.get(&s.name).copied());
    found.sort_by_key(|(s, _)| ask(s).is_none());
    let mut taken = 0u32;
    for (s, regs) in found {
        let n = columns(&s.ty);
        let mask = |l: u32| ((1u32 << n) - 1) << l;
        let free = |l: u32| l + n <= MAX_ATTRIBS as u32 && taken & mask(l) == 0;
        let l = match ask(s) {
            Some(l) if free(l) => l,
            Some(_) => return Err(format!("attribute '{}' has a bad location", s.name)),
            None => match (0..MAX_ATTRIBS as u32).find(|l| free(*l)) {
                Some(l) => l,
                None => return Err("too many attributes".into()),
            },
        };
        taken |= mask(l);
        p.attribs.push(Attrib {
            name: s.name.clone(),
            ty: s.ty.clone(),
            location: l,
            regs,
        });
    }

    // uniforms, one entry for both stages
    for (stage, s) in [vs, fs].into_iter().enumerate() {
        debug_assert_eq!(stage == 0, s.stage == Stage::Vertex);
        p.slots[stage] = s.uniform_slots;
        let mut wrong = None;
        for u in &s.uniforms {
            leaves(&u.ty, &u.name, u.base, &mut |name, ty, count, base| {
                let n = ty.size() as u32 * count.max(1);
                if !(base..base + n).any(|x| s.used.contains(&x)) {
                    return;
                }
                match p.uniforms.iter_mut().find(|u| u.name == name) {
                    Some(old) => {
                        if old.ty != *ty {
                            wrong = Some(format!("uniform '{name}' has two types"));
                        }
                        old.count = old.count.max(count);
                        old.base[stage] = Some(base);
                    }
                    None => {
                        let mut at = [None; 2];
                        at[stage] = Some(base);
                        p.uniforms.push(Uniform {
                            name: name.into(),
                            ty: ty.clone(),
                            count,
                            base: at,
                        });
                    }
                }
            });
        }
        if let Some(w) = wrong {
            return Err(w);
        }
        for b in &s.blocks {
            for i in 0..b.count.unwrap_or(1) {
                let name = match b.count {
                    Some(_) => format!("{}[{i}]", b.name),
                    None => b.name.clone(),
                };
                let k = match p.blocks.iter().position(|b| b.name == name) {
                    Some(k) => k,
                    None => {
                        p.blocks.push(Block {
                            name,
                            ..Block::default()
                        });
                        p.blocks.len() - 1
                    }
                };
                let mut o = 0u32;
                for (u, row) in &b.fields {
                    let (a, n) = layout(&u.ty, *row);
                    o = o.div_ceil(a) * a;
                    let mut slot = u.base + i * b.size;
                    let mut list = Vec::new();
                    copies(&u.ty, *row, o, &mut slot, &mut list);
                    p.blocks[k].copies.extend(
                        list.into_iter()
                            .filter(|(slot, _)| s.used.contains(slot))
                            .map(|(slot, at)| Copy { stage, slot, at }),
                    );
                    o += n;
                }
                p.blocks[k].size = p.blocks[k].size.max(o.div_ceil(16) * 16);
            }
        }
    }
    for (stage, code) in [&mut p.vs, &mut p.fs].into_iter().enumerate() {
        for t in &mut code.tex {
            let all = &mut p.samplers[stage];
            let k = all.iter().position(|s| *s == t.sampler).unwrap_or_else(|| {
                all.push(t.sampler);
                all.len() - 1
            });
            t.sampler = k as u32;
        }
    }
    Ok(p)
}
