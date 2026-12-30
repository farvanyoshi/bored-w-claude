//! From the syntax tree to values ([`super::ir`]).
//!
//! Every single number of a variable is a *slot*, which holds the value it
//! has at this point of the program. An assignment only puts another value
//! in the slot; after an `if`, each slot that differs becomes `cond ? a :
//! b`. Statements after a `return`, `break` or `discard` that only some
//! pixels ran become an `if` of their own (`Comp::alive` says for whom).
//! So code is always written as if all pixels run it.
//!
//! Loops with a known number of turns are unrolled. In others, what the
//! body assigns lives in variables (`Phi`) that are set at its end.
//!
//! **Limits.** A shader has at most `MAX_NODES` values and `MAX_WORK`
//! expressions once its functions and loops are written out, and
//! `MAX_SLOTS` slots.

use std::collections::{HashMap, HashSet};
use std::sync::Arc as Rc;

use super::ir::{Ir, Val, MAX_NODES};
use super::lex::preprocess;
use super::parse::*;
use super::types::*;
use super::{err, Error};
use crate::exec::Op;

const MAX_WORK: usize = 1_000_000;
const MAX_SLOTS: usize = 1 << 16;
/// A uniform array can be this large: 1024 vectors, and the blocks.
const MAX_UNIFORMS: usize = 60_000;
/// Turns and values up to which a loop is unrolled.
const MAX_TURNS: usize = 256;
const MAX_UNROLLED: usize = 12_000;
/// Functions calling functions.
const MAX_CALLS: usize = 64;

pub(super) type Res<T> = Result<T, Error>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage {
    Vertex,
    Fragment,
}

/// A value of any type, as its single numbers.
#[derive(Clone, Debug)]
pub struct Value {
    pub ty: Ty,
    pub v: Vec<Val>,
}

/// Something that can be read and perhaps written.
#[derive(Clone)]
struct Place {
    ty: Ty,
    at: At,
}

#[derive(Clone)]
enum At {
    /// The slots, under each condition that chooses them.
    Slots(Vec<(Option<Val>, Vec<u32>)>, bool),
    /// Uniforms, moved by a value.
    Uniform(Vec<u32>, Option<Val>),
    Value(Vec<Val>),
}

#[derive(Clone)]
enum Symbol {
    /// first slot, may be written
    Var(Ty, u32, bool),
    Uniform(Ty, u32),
    Struct(Ty),
}

/// An attribute, varying or output of the shader.
#[derive(Debug, Clone)]
pub struct Slot {
    pub name: String,
    pub ty: Ty,
    pub location: Option<u32>,
    pub flat: bool,
    pub values: Vec<Val>,
}

#[derive(Debug, Clone)]
pub struct Uniform {
    pub name: String,
    pub ty: Ty,
    pub base: u32,
}

#[derive(Debug, Clone)]
pub struct UniformBlock {
    pub name: String,
    /// How many, for an array of blocks.
    pub count: Option<u32>,
    pub fields: Vec<(Uniform, bool)>,
    /// Slots of one block.
    pub size: u32,
}

/// A compiled shader, not linked yet.
pub struct Shader {
    pub ir: Ir,
    pub stage: Stage,
    pub version: u32,
    /// What the pipeline gives: attributes or varyings.
    pub inputs: Vec<Slot>,
    /// Varyings of a vertex shader, colours of a fragment shader.
    pub outputs: Vec<Slot>,
    /// `gl_Position`, `gl_PointSize`; or the depth.
    pub position: Vec<Val>,
    pub writes_depth: bool,
    /// False for a pixel that was discarded (`None`: none ever is).
    pub kept: Option<Val>,
    pub uniforms: Vec<Uniform>,
    pub blocks: Vec<UniformBlock>,
    pub uniform_slots: u32,
    pub used: HashSet<u32>,
}

/// A breakable statement around the one being compiled.
struct Scope {
    /// Slot: still in the loop (or `switch`).
    stay: u32,
    /// Slot: not past a `continue` in this turn; `None` for a `switch`.
    turn: Option<u32>,
    /// The function call it is in.
    call: usize,
}

pub(super) struct Comp {
    pub ir: Ir,
    pub stage: Stage,
    pub version: u32,
    env: Vec<Val>,
    log: Vec<(u32, Val)>,
    scopes: Vec<HashMap<Name, Symbol>>,
    funcs: HashMap<Name, Vec<Rc<Func>>>,
    calls: Vec<*const Func>,
    /// Slots of the call: not returned yet, the result.
    ret: (u32, u32),
    ret_ty: Ty,
    loops: Vec<Scope>,
    /// Slots of variables that are declared under a `case`: the next ones
    /// see them too.
    early: HashMap<*const Var, u32>,
    /// Slot: this statement runs.
    alive: u32,
    kept: u32,
    discards: bool,
    work: usize,
    pub line: u32,
    uniforms: Vec<Uniform>,
    blocks: Vec<UniformBlock>,
    uniform_slots: u32,
    pub used: HashSet<u32>,
    writes_depth: bool,
    /// Pictures it can draw on.
    buffers: u32,
}

/// Compile a shader. `extensions` are the macros to define.
pub fn compile(stage: Stage, src: &str, extensions: &[&str]) -> Res<Shader> {
    let src = preprocess(src, extensions)?;
    let items = parse(&src)?;
    let mut c = Comp {
        ir: Ir::default(),
        stage,
        version: src.version,
        env: Vec::new(),
        log: Vec::new(),
        scopes: vec![HashMap::new()],
        funcs: HashMap::new(),
        calls: Vec::new(),
        ret: (0, 0),
        ret_ty: Ty::Void,
        loops: Vec::new(),
        early: HashMap::new(),
        alive: 0,
        kept: 0,
        discards: false,
        work: 0,
        line: 0,
        uniforms: Vec::new(),
        blocks: Vec::new(),
        uniform_slots: 0,
        used: HashSet::new(),
        writes_depth: false,
        buffers: match src.version {
            100 if !extensions.contains(&"GL_EXT_draw_buffers") => 1,
            _ => 4,
        },
    };
    c.shader(&items).map_err(|mut e| {
        if e.line == 0 {
            e.line = c.line;
        }
        e
    })
}

impl Comp {
    fn shader(&mut self, items: &[Item]) -> Res<Shader> {
        let yes = self.ir.truth(true);
        self.alive = self.slots(&[yes])?;
        self.kept = self.slots(&[yes])?;
        let mut inputs = Vec::new();
        let mut outputs: Vec<Slot> = Vec::new();
        let vertex = self.stage == Stage::Vertex;
        // the built-in variables
        let given: &[(&str, Ty)] = if vertex {
            &[("gl_VertexID", INT), ("gl_InstanceID", INT)]
        } else {
            &[
                ("gl_FragCoord", Ty::Num(Base::Float, 1, 4)),
                ("gl_FrontFacing", BOOL),
                ("gl_PointCoord", Ty::Num(Base::Float, 1, 2)),
            ]
        };
        for (name, ty) in given {
            self.input(name, ty.clone(), None, true, &mut inputs)?;
        }
        let set: &[(&str, Ty)] = if vertex {
            &[
                ("gl_Position", Ty::Num(Base::Float, 1, 4)),
                ("gl_PointSize", FLOAT),
            ]
        } else if self.version == 300 {
            &[("gl_FragDepth", FLOAT)]
        } else {
            &[
                ("gl_FragDepthEXT", FLOAT),
                ("gl_FragColor", Ty::Num(Base::Float, 1, 4)),
            ]
        };
        for (name, ty) in set {
            self.blank(name, ty.clone(), true)?;
        }
        if !vertex && self.version == 100 {
            let ty = Ty::Array(Rc::new(Ty::vec(Base::Float, 4)), self.buffers);
            self.blank("gl_FragData", ty, true)?;
        }
        for (name, v) in [
            ("gl_MaxVertexAttribs", 16),
            ("gl_MaxVertexUniformVectors", 1024),
            ("gl_MaxFragmentUniformVectors", 1024),
            ("gl_MaxVaryingVectors", 16),
            ("gl_MaxVertexOutputVectors", 16),
            ("gl_MaxFragmentInputVectors", 16),
            ("gl_MaxVertexTextureImageUnits", 16),
            ("gl_MaxCombinedTextureImageUnits", 32),
            ("gl_MaxTextureImageUnits", 16),
            ("gl_MaxDrawBuffers", self.buffers),
        ] {
            let v = self.ir.constant(v);
            let at = self.slots(&[v])?;
            self.name(name.into(), Symbol::Var(INT, at, false));
        }
        self.scopes.push(HashMap::new());
        for item in items {
            match item {
                Item::Struct(s) => self.declare_struct(s)?,
                Item::Func(f) => self.function(f)?,
                Item::Block(b) => self.block_decl(b)?,
                Item::Vars(q, vars) => {
                    for v in vars {
                        self.global(q, v, &mut inputs, &mut outputs)?;
                    }
                }
            }
        }
        let main = self.funcs.get("main").and_then(|f| f.first()).cloned();
        let Some(main) = main.filter(|m| m.body.is_some() && m.params.is_empty()) else {
            return err(1, "the shader has no main()");
        };
        self.call(&main, Vec::new())?;
        // functions nobody calls still have to be right
        let unused: Vec<Rc<Func>> = self.funcs.values().flatten().cloned().collect();
        for f in unused {
            if f.body.is_some() && !Rc::ptr_eq(&f, &main) {
                self.check(&f)?;
            }
        }

        let read = |c: &Comp, name: &str| match c.find(name) {
            Some(Symbol::Var(ty, at, _)) => {
                let n = ty.size();
                c.env[at as usize..at as usize + n].to_vec()
            }
            _ => Vec::new(),
        };
        for o in &mut outputs {
            o.values = read(self, &o.name);
        }
        let mut position = Vec::new();
        if vertex {
            position = read(self, "gl_Position");
            position.extend(read(self, "gl_PointSize"));
        } else {
            if self.writes_depth {
                position = read(self, "gl_FragDepth");
                position.extend(read(self, "gl_FragDepthEXT"));
            }
            if self.version == 100 {
                let color = read(self, "gl_FragColor");
                let data = read(self, "gl_FragData");
                // whichever was written; `gl_FragColor` goes everywhere
                let zero = self.ir.constant(0);
                let uses_data = data.iter().any(|v| *v != zero);
                for i in 0..self.buffers as usize {
                    let values = match uses_data {
                        true => data[i * 4..][..4].to_vec(),
                        false => color.clone(),
                    };
                    outputs.push(Slot {
                        name: format!("gl_FragData[{i}]"),
                        ty: Ty::vec(Base::Float, 4),
                        location: Some(i as u32),
                        flat: false,
                        values,
                    });
                }
            }
        }
        let kept = self.discards.then(|| self.env[self.kept as usize]);
        Ok(Shader {
            ir: std::mem::take(&mut self.ir),
            stage: self.stage,
            version: self.version,
            inputs,
            outputs,
            position,
            writes_depth: self.writes_depth,
            kept,
            uniforms: std::mem::take(&mut self.uniforms),
            blocks: std::mem::take(&mut self.blocks),
            uniform_slots: self.uniform_slots,
            used: std::mem::take(&mut self.used),
        })
    }

    // -------------------------------------------------------- names

    pub fn fail<T>(&self, text: impl Into<String>) -> Res<T> {
        err(self.line, text)
    }

    fn find(&self, name: &str) -> Option<Symbol> {
        self.scopes.iter().rev().find_map(|s| s.get(name)).cloned()
    }

    fn name(&mut self, name: Name, s: Symbol) {
        self.scopes.last_mut().expect("a scope").insert(name, s);
    }

    /// New slots with these values.
    fn slots(&mut self, v: &[Val]) -> Res<u32> {
        if self.env.len() + v.len() > MAX_SLOTS {
            return self.fail("too many variables");
        }
        self.env.extend(v);
        Ok((self.env.len() - v.len()) as u32)
    }

    fn set(&mut self, slot: u32, v: Val) {
        let old = std::mem::replace(&mut self.env[slot as usize], v);
        self.log.push((slot, old));
    }

    fn size(&self, ty: &Ty) -> Res<usize> {
        let n = ty.size();
        if n > MAX_SLOTS {
            return self.fail("too large a type");
        }
        Ok(n)
    }

    fn blank(&mut self, name: &str, ty: Ty, write: bool) -> Res<u32> {
        let zero = self.ir.constant(0);
        let at = self.slots(&vec![zero; self.size(&ty)?])?;
        self.name(name.into(), Symbol::Var(ty, at, write));
        Ok(at)
    }

    fn input(
        &mut self,
        name: &str,
        ty: Ty,
        location: Option<u32>,
        flat: bool,
        to: &mut Vec<Slot>,
    ) -> Res<()> {
        let n = self.size(&ty)?;
        if n > 256 {
            return self.fail(format!("'{name}' is too large"));
        }
        let values: Vec<Val> = (0..n).map(|_| self.ir.fresh(Op::Input, 0, 0)).collect();
        let at = self.slots(&values)?;
        self.name(name.into(), Symbol::Var(ty.clone(), at, false));
        to.push(Slot {
            name: name.into(),
            ty,
            location,
            flat,
            values,
        });
        Ok(())
    }

    /// The type a [`TypeSpec`] means. `auto`: the size for `[]`.
    fn ty(&mut self, t: &TypeSpec, auto: Option<u32>) -> Res<Ty> {
        let mut ty = match &t.name {
            TyName::Plain(t) => t.clone(),
            TyName::Struct(n) => match self.find(n) {
                Some(Symbol::Struct(t)) => t,
                _ => return self.fail(format!("'{n}' is not a type here")),
            },
        };
        for (i, d) in t.dims.iter().enumerate().rev() {
            let n = match d {
                Some(e) => {
                    let v = self.expr(e)?;
                    match (&v.ty, self.ir.known(v.v.first().copied().unwrap_or(0))) {
                        (Ty::Num(Base::Int | Base::Uint, 1, 1), Some(n)) => n,
                        _ => return self.fail("the size of an array must be a constant"),
                    }
                }
                None => match auto.filter(|_| i == 0) {
                    Some(n) => n,
                    None => return self.fail("an array needs a size"),
                },
            };
            if n == 0 || n > MAX_SLOTS as u32 {
                return self.fail("bad size of an array");
            }
            ty = Ty::Array(Rc::new(ty), n);
        }
        self.size(&ty)?;
        Ok(ty)
    }

    fn declare_struct(&mut self, s: &Fields) -> Res<()> {
        let mut fields = Vec::new();
        for f in &s.fields {
            self.line = f.line;
            fields.push((f.name.clone(), self.ty(&f.ty, None)?));
        }
        let ty = Ty::Struct(Rc::new(Struct {
            name: s.name.clone(),
            fields,
        }));
        self.size(&ty)?;
        self.name(s.name.clone(), Symbol::Struct(ty));
        Ok(())
    }

    fn uniform_space(&mut self, n: usize) -> Res<u32> {
        let at = self.uniform_slots;
        if at as usize + n > MAX_UNIFORMS {
            return self.fail("too many uniforms");
        }
        self.uniform_slots += n as u32;
        Ok(at)
    }

    fn block_decl(&mut self, b: &Block) -> Res<()> {
        self.line = b.line;
        let mut fields = Vec::new();
        let mut size = 0;
        for (f, row) in &b.fields {
            let ty = self.ty(&f.ty, None)?;
            let base = size as u32;
            size += self.size(&ty)?;
            let u = Uniform {
                name: f.name.to_string(),
                ty,
                base,
            };
            let row = row.or(b.quals.row_major).unwrap_or(false);
            fields.push((u, row));
        }
        let ty = Ty::Struct(Rc::new(Struct {
            name: b.name.clone(),
            fields: fields
                .iter()
                .map(|(u, _)| (Name::from(&*u.name), u.ty.clone()))
                .collect(),
        }));
        let (ty, count) = match &b.instance {
            Some((_, Some(d))) => {
                let name = TyName::Plain(ty);
                let dims = vec![d.clone()];
                let t = self.ty(&TypeSpec { name, dims }, None)?;
                let n = match &t {
                    Ty::Array(_, n) => *n,
                    _ => 1,
                };
                (t, Some(n))
            }
            _ => (ty, None),
        };
        let base = self.uniform_space(self.size(&ty)?)?;
        match &b.instance {
            Some((n, _)) => self.name(n.clone(), Symbol::Uniform(ty, base)),
            None => {
                for (u, _) in &fields {
                    let s = Symbol::Uniform(u.ty.clone(), base + u.base);
                    self.name(u.name.as_str().into(), s);
                }
            }
        }
        for (u, _) in &mut fields {
            u.base += base;
        }
        self.blocks.push(UniformBlock {
            name: b.name.to_string(),
            count,
            fields,
            size: size as u32,
        });
        Ok(())
    }

    fn global(
        &mut self,
        q: &Quals,
        v: &Var,
        inputs: &mut Vec<Slot>,
        outputs: &mut Vec<Slot>,
    ) -> Res<()> {
        self.line = v.line;
        let vertex = self.stage == Stage::Vertex;
        match (q.storage, vertex) {
            ("" | "const", _) => self.var(v, q.storage == "const"),
            ("uniform", _) => {
                let ty = self.ty(&v.ty, None)?;
                let base = self.uniform_space(self.size(&ty)?)?;
                self.name(v.name.clone(), Symbol::Uniform(ty.clone(), base));
                self.uniforms.push(Uniform {
                    name: v.name.to_string(),
                    ty,
                    base,
                });
                Ok(())
            }
            ("attribute" | "in", true) | ("varying" | "in", false) => {
                let ty = self.ty(&v.ty, None)?;
                self.input(&v.name, ty, q.location, q.flat, inputs)
            }
            ("varying" | "out", _) => {
                let ty = self.ty(&v.ty, None)?;
                self.blank(&v.name, ty.clone(), true)?;
                outputs.push(Slot {
                    name: v.name.to_string(),
                    ty,
                    location: q.location,
                    flat: q.flat,
                    values: Vec::new(),
                });
                Ok(())
            }
            (s, _) => self.fail(format!("'{s}' is not allowed here")),
        }
    }

    /// A variable of the program itself.
    fn var(&mut self, v: &Var, constant: bool) -> Res<()> {
        self.line = v.line;
        let init = match &v.init {
            Some(e) => Some(self.expr(e)?),
            None if constant => return self.fail(format!("'{}' needs a value", v.name)),
            None => None,
        };
        let auto = match init.as_ref().map(|v| &v.ty) {
            Some(Ty::Array(_, n)) => Some(*n),
            _ => None,
        };
        let ty = self.ty(&v.ty, auto)?;
        if ty == Ty::Void || ty.has_sampler() {
            return self.fail(format!("'{}' can't have this type", v.name));
        }
        let at = match init {
            Some(i) if i.ty == ty => self.slots(&i.v)?,
            Some(i) => {
                let (a, b) = (i.ty.name(), ty.name());
                return self.fail(format!("cannot convert from '{a}' to '{b}'"));
            }
            None => {
                let zero = self.ir.constant(0);
                self.slots(&vec![zero; ty.size()])?
            }
        };
        let at = match self.early.get(&(v as *const Var)).copied() {
            Some(early) => {
                for i in 0..ty.size() as u32 {
                    self.set(early + i, self.env[(at + i) as usize]);
                }
                early
            }
            None => at,
        };
        self.name(v.name.clone(), Symbol::Var(ty, at, !constant));
        Ok(())
    }

    // -------------------------------------------------------- functions

    fn function(&mut self, f: &Rc<Func>) -> Res<()> {
        self.line = f.line;
        let all = self.funcs.entry(f.name.clone()).or_default();
        // the body takes the place of the declaration
        let same = |a: &TypeSpec, b: &TypeSpec| {
            a.dims.len() == b.dims.len()
                && match (&a.name, &b.name) {
                    (TyName::Plain(a), TyName::Plain(b)) => a == b,
                    (TyName::Struct(a), TyName::Struct(b)) => a == b,
                    _ => false,
                }
        };
        let old = all.iter_mut().find(|g| {
            let mut pairs = g.params.iter().zip(&f.params);
            g.params.len() == f.params.len() && pairs.all(|(a, b)| same(&a.ty, &b.ty))
        });
        match old {
            Some(g) if g.body.is_none() => *g = f.clone(),
            Some(_) if f.body.is_some() => {
                return self.fail(format!("function '{}' is defined twice", f.name));
            }
            Some(_) => {}
            None => all.push(f.clone()),
        }
        Ok(())
    }

    /// Compile a function only for its errors.
    fn check(&mut self, f: &Rc<Func>) -> Res<()> {
        let mark = self.ir.mark();
        let (env, log, used) = (self.env.clone(), self.log.len(), self.used.clone());
        let (discards, depth) = (self.discards, self.writes_depth);
        let mut args = Vec::new();
        for p in &f.params {
            let ty = self.ty(&p.ty, None)?;
            let fresh = |_| self.ir.fresh(Op::Input, 0, 0);
            let mut v: Vec<Val> = (0..ty.size()).map(fresh).collect();
            if ty.has_sampler() {
                // any will do
                v.fill(self.ir.constant(0));
            }
            args.push((Value { ty, v }, None));
        }
        let r = self.call(f, args);
        self.ir.undo(&mark);
        self.env = env;
        self.log.truncate(log);
        self.used = used;
        (self.discards, self.writes_depth) = (discards, depth);
        r.map(|_| ())
    }

    /// Write `f` out here. Each argument has the place an `out` one goes to.
    fn call(&mut self, f: &Rc<Func>, args: Vec<(Value, Option<Place>)>) -> Res<Value> {
        let Some(body) = &f.body else {
            return self.fail(format!("function '{}' has no body", f.name));
        };
        if self.calls.contains(&Rc::as_ptr(f)) {
            return self.fail(format!("function '{}' calls itself", f.name));
        }
        if self.calls.len() >= MAX_CALLS {
            return self.fail("functions nested too deep");
        }
        let line = self.line;
        let top = self.env.len();
        let ret_ty = self.ty(&f.ret, None)?;
        let (yes, zero) = (self.ir.truth(true), self.ir.constant(0));
        let alive = self.slots(&[yes])?;
        let result = self.slots(&vec![zero; ret_ty.size()])?;
        // the function sees globals and its parameters
        let globals = self.scopes.iter().take(2).cloned().collect();
        let scopes = std::mem::replace(&mut self.scopes, globals);
        self.scopes.push(HashMap::new());
        let mut outs = Vec::new();
        for (p, (v, to)) in f.params.iter().zip(args) {
            let v = if p.read { v.v } else { vec![zero; v.v.len()] };
            let ty = self.ty(&p.ty, None)?;
            let at = self.slots(&v)?;
            self.name(
                p.name.clone(),
                Symbol::Var(ty.clone(), at, !ty.has_sampler()),
            );
            if let Some(to) = to {
                outs.push((at, to));
            }
        }
        let ret = std::mem::replace(&mut self.ret, (alive, result));
        let old_ty = std::mem::replace(&mut self.ret_ty, ret_ty.clone());
        self.calls.push(Rc::as_ptr(f));
        // (the body shares a scope with the parameters)
        self.stmts(body)?;
        self.calls.pop();
        (self.ret, self.ret_ty, self.scopes) = (ret, old_ty, scopes);
        self.set(self.alive, yes);
        self.line = line;
        for (at, to) in outs {
            let n = to.ty.size();
            let v = self.env[at as usize..at as usize + n].to_vec();
            self.store(&to, &v)?;
        }
        let v = self.env[result as usize..][..ret_ty.size()].to_vec();
        self.drop_slots(top);
        Ok(Value { ty: ret_ty, v })
    }

    /// Forget the slots past `top` (and what the log says of them).
    fn drop_slots(&mut self, top: usize) {
        self.env.truncate(top);
    }

    // -------------------------------------------------------- statements

    /// Run `f` for the pixels where `cond` holds. The slots it changed and
    /// their new values; the slots themselves are as before.
    fn region(
        &mut self,
        cond: Val,
        f: &mut dyn FnMut(&mut Self) -> Res<()>,
    ) -> Res<Vec<(u32, Val)>> {
        let mark = self.ir.mark();
        let (log, top) = (self.log.len(), self.env.len());
        let end = self.ir.label();
        self.ir.steps.push(super::ir::Step::JumpNone(cond, end));
        f(self)?;
        self.ir.steps.push(super::ir::Step::Label(end));
        self.ir.leave(&mark);
        let mut changed: Vec<(u32, Val)> = Vec::new();
        let mut seen = HashSet::new();
        for (slot, old) in self.log.split_off(log).into_iter().rev() {
            if (slot as usize) < top {
                let now = std::mem::replace(&mut self.env[slot as usize], old);
                if seen.insert(slot) {
                    changed.push((slot, now));
                }
            }
        }
        self.drop_slots(top);
        // what was declared here isn't there any more
        let names = self.scopes.last_mut().expect("a scope");
        names.retain(|_, s| !matches!(s, Symbol::Var(_, at, _) if *at as usize >= top));
        changed.sort_unstable();
        Ok(changed)
    }

    /// `if (cond) then else other`, for anything.
    fn branch(
        &mut self,
        cond: Val,
        then: &mut dyn FnMut(&mut Self) -> Res<()>,
        other: Option<&mut dyn FnMut(&mut Self) -> Res<()>>,
    ) -> Res<()> {
        if let Some(k) = self.ir.known(cond) {
            return match (k != 0, other) {
                (true, _) => then(self),
                (false, Some(f)) => f(self),
                _ => Ok(()),
            };
        }
        let mut a: HashMap<u32, Val> = self.region(cond, then)?.into_iter().collect();
        let mut b = Vec::new();
        if let Some(f) = other {
            let not = self.ir.not(cond);
            b = self.region(not, f)?;
        }
        for (slot, vb) in b {
            let va = a.remove(&slot).unwrap_or(self.env[slot as usize]);
            let v = self.ir.sel(cond, va, vb);
            self.set(slot, v);
        }
        let mut a: Vec<(u32, Val)> = a.into_iter().collect();
        a.sort_unstable();
        for (slot, va) in a {
            let v = self.ir.sel(cond, va, self.env[slot as usize]);
            self.set(slot, v);
        }
        Ok(())
    }

    fn effort(&mut self) -> Res<()> {
        self.work += 1;
        if self.work > MAX_WORK || self.ir.nodes.len() > MAX_NODES {
            return self.fail("the shader is too complex");
        }
        Ok(())
    }

    fn scoped(&mut self, f: &mut dyn FnMut(&mut Self) -> Res<()>) -> Res<()> {
        self.scopes.push(HashMap::new());
        f(self)?;
        self.scopes.pop();
        Ok(())
    }

    /// Statements in the scope there is.
    fn stmts(&mut self, list: &[Stmt]) -> Res<()> {
        for (i, s) in list.iter().enumerate() {
            self.stmt(s)?;
            let a = self.env[self.alive as usize];
            match self.ir.known(a) {
                Some(0) => return Ok(()),
                Some(_) => {}
                None => {
                    let rest = &list[i + 1..];
                    if rest.is_empty() {
                        return Ok(());
                    }
                    let yes = self.ir.truth(true);
                    return self.branch(
                        a,
                        &mut |c| {
                            c.set(c.alive, yes);
                            c.stmts(rest)
                        },
                        None,
                    );
                }
            }
        }
        Ok(())
    }

    fn stmt(&mut self, s: &Stmt) -> Res<()> {
        self.line = s.line;
        self.effort()?;
        match &s.st {
            St::Empty => Ok(()),
            St::Block(list) => {
                // a structure and variables of it are one declaration
                if matches!(list.first().map(|s| &s.st), Some(St::Struct(_))) && list.len() == 2 {
                    return self.stmts(list);
                }
                self.scoped(&mut |c| c.stmts(list))
            }
            St::Vars(constant, vars) => vars.iter().try_for_each(|v| self.var(v, *constant)),
            St::Struct(f) => self.declare_struct(f),
            St::Ex(e) => self.expr(e).map(|_| ()),
            St::If(c, a, b) => {
                let c = self.truth(c)?;
                let mut other = b
                    .as_ref()
                    .map(|b| move |s: &mut Self| s.scoped(&mut |s| s.stmt(b)));
                self.branch(
                    c,
                    &mut |s| s.scoped(&mut |s| s.stmt(a)),
                    other
                        .as_mut()
                        .map(|f| f as &mut dyn FnMut(&mut Self) -> Res<()>),
                )
            }
            St::Loop(start, cond, step, body, after) => self.scoped(&mut |c| {
                c.stmt(start)?;
                if !after && c.unroll(cond.as_ref(), step.as_ref(), body)? {
                    return Ok(());
                }
                c.real_loop(cond.as_ref(), step.as_ref(), body, *after)
            }),
            St::Switch(v, cases) => self.scoped(&mut |c| c.switch(v, cases)),
            St::Return(v) => {
                let v = match v {
                    Some(e) => self.expr(e)?,
                    None => Value {
                        ty: Ty::Void,
                        v: Vec::new(),
                    },
                };
                if v.ty != self.ret_ty {
                    return self.fail("return with the wrong type");
                }
                for (i, v) in v.v.iter().enumerate() {
                    self.set(self.ret.1 + i as u32, *v);
                }
                let no = self.ir.truth(false);
                self.set(self.ret.0, no);
                self.leave_loops(self.calls.len());
                Ok(())
            }
            St::Discard => {
                if self.stage != Stage::Fragment {
                    return self.fail("discard is for fragment shaders");
                }
                self.discards = true;
                let no = self.ir.truth(false);
                self.set(self.kept, no);
                self.set(self.ret.0, no);
                self.leave_loops(0);
                Ok(())
            }
            St::Break | St::Continue => {
                let here = self.calls.len();
                let brk = matches!(s.st, St::Break);
                let no = self.ir.truth(false);
                let mut found = false;
                let mut set = Vec::new();
                for l in self.loops.iter().rev().take_while(|l| l.call == here) {
                    // `continue` leaves the switches in its loop
                    set.push(match (brk, l.turn) {
                        (false, Some(t)) => t,
                        _ => l.stay,
                    });
                    if brk || l.turn.is_some() {
                        found = true;
                        break;
                    }
                }
                if !found {
                    return self.fail("break or continue outside a loop");
                }
                set.push(self.alive);
                set.into_iter().for_each(|s| self.set(s, no));
                Ok(())
            }
        }
    }

    /// This pixel is done with the loops of the calls from `call` on.
    fn leave_loops(&mut self, call: usize) {
        let no = self.ir.truth(false);
        let stay: Vec<u32> = self
            .loops
            .iter()
            .filter(|l| l.call >= call)
            .map(|l| l.stay)
            .collect();
        stay.into_iter().for_each(|s| self.set(s, no));
        self.set(self.alive, no);
    }

    /// After a loop or `switch`: who still runs.
    fn revive(&mut self) {
        let mut a = self.env[self.ret.0 as usize];
        let here = self.calls.len();
        let around = self.loops.iter().rev().take_while(|l| l.call == here);
        // out of any switches, to the loop
        let mut slots = Vec::new();
        for l in around {
            if let Some(t) = l.turn {
                slots.push(t);
                break;
            }
            slots.push(l.stay);
        }
        for s in slots {
            a = self.ir.bin(Op::And, a, self.env[s as usize]);
        }
        self.set(self.alive, a);
    }

    fn switch(&mut self, v: &Ex, cases: &[(Option<Ex>, Vec<Stmt>)]) -> Res<()> {
        let v = self.expr(v)?;
        if !matches!(v.ty, Ty::Num(Base::Int | Base::Uint, 1, 1)) {
            return self.fail("switch needs a whole number");
        }
        let (yes, no) = (self.ir.truth(true), self.ir.truth(false));
        let mut hits = Vec::new();
        let mut any = no;
        for (label, _) in cases {
            hits.push(match label {
                Some(l) => {
                    let l = self.expr(l)?;
                    if l.ty != v.ty || self.ir.known(l.v[0]).is_none() {
                        return self.fail("a case needs a constant of the same type");
                    }
                    let h = self.ir.bin(Op::IEq, v.v[0], l.v[0]);
                    any = self.ir.bin(Op::Or, any, h);
                    Some(h)
                }
                None => None,
            });
        }
        let other = self.ir.not(any);
        for s in cases.iter().flat_map(|c| &c.1) {
            let St::Vars(_, vars) = &s.st else { continue };
            for v in vars {
                if let Ok(ty) = self.ty(&v.ty, None) {
                    let zero = self.ir.constant(0);
                    let at = self.slots(&vec![zero; ty.size()])?;
                    self.early.insert(v, at);
                }
            }
        }
        let stay = self.slots(&[yes])?;
        let call = self.calls.len();
        self.loops.push(Scope {
            stay,
            turn: None,
            call,
        });
        let mut on = no;
        for ((_, body), hit) in cases.iter().zip(hits) {
            on = self.ir.bin(Op::Or, on, hit.unwrap_or(other));
            let run = self.ir.bin(Op::And, on, self.env[stay as usize]);
            self.branch(
                run,
                &mut |c| {
                    c.set(c.alive, yes);
                    c.stmts(body)
                },
                None,
            )?;
            // the next case knows them, even if this one never got there
            for s in body {
                let St::Vars(constant, vars) = &s.st else {
                    continue;
                };
                for v in vars {
                    if let Some(at) = self.early.get(&(v as *const Var)).copied() {
                        let ty = self.ty(&v.ty, None)?;
                        self.name(v.name.clone(), Symbol::Var(ty, at, !constant));
                    }
                }
            }
        }
        self.loops.pop();
        self.revive();
        Ok(())
    }

    /// Write out a loop whose turns are known. False (and nothing done) if
    /// they aren't.
    fn unroll(&mut self, cond: Option<&Ex>, step: Option<&Ex>, body: &Stmt) -> Res<bool> {
        let Some(cond) = cond else { return Ok(false) };
        let mark = self.ir.mark();
        let (log, top) = (self.log.len(), self.env.len());
        let flags = (self.discards, self.writes_depth);
        let from = self.ir.nodes.len();
        let yes = self.ir.truth(true);
        let stay = self.slots(&[yes])?;
        let turn = self.slots(&[yes])?;
        let call = self.calls.len();
        self.loops.push(Scope {
            stay,
            turn: Some(turn),
            call,
        });
        let mut done = false;
        for _ in 0..MAX_TURNS {
            let c = self.truth(cond)?;
            match self.ir.known(c) {
                None => break,
                Some(0) => {
                    done = true;
                    break;
                }
                _ => {}
            }
            self.set(turn, yes);
            self.scoped(&mut |c| c.stmt(body))?;
            match self.ir.known(self.env[stay as usize]) {
                None => break,
                Some(0) => {
                    done = true;
                    break;
                }
                _ => {}
            }
            self.set(self.alive, yes);
            if let Some(s) = step {
                self.expr(s)?;
            }
            if self.ir.nodes.len() - from > MAX_UNROLLED {
                break;
            }
        }
        self.loops.pop();
        if done {
            self.revive();
            return Ok(true);
        }
        for (slot, old) in self.log.split_off(log).into_iter().rev() {
            if let Some(v) = self.env.get_mut(slot as usize) {
                *v = old;
            }
        }
        self.drop_slots(top);
        self.ir.undo(&mark);
        (self.discards, self.writes_depth) = flags;
        Ok(false)
    }

    fn real_loop(
        &mut self,
        cond: Option<&Ex>,
        step: Option<&Ex>,
        body: &Stmt,
        after: bool,
    ) -> Res<()> {
        use super::ir::Step;
        let (yes, no) = (self.ir.truth(true), self.ir.truth(false));
        let stay = self.slots(&[yes])?;
        let turn = self.slots(&[yes])?;
        // what the loop may assign
        let mut w = Written::default();
        cond.iter().chain(&step).for_each(|e| w.ex(e, &self.funcs));
        w.stmt(body, &self.funcs);
        let mut slots = vec![stay];
        for n in &w.names {
            // (a name can mean another variable further in, or outside)
            for s in &self.scopes {
                if let Some(Symbol::Var(ty, at, true)) = s.get(n) {
                    slots.extend(*at..*at + ty.size() as u32);
                }
            }
        }
        if w.leaves {
            slots.push(self.kept);
            slots.push(self.ret.0);
            slots.extend(self.ret.1..self.ret.1 + self.ret_ty.size() as u32);
            slots.extend(self.loops.iter().map(|l| l.stay));
        }
        slots.sort_unstable();
        slots.dedup();
        let mut phis = Vec::new();
        for s in &slots {
            let p = self.ir.fresh(Op::Phi, 0, 0);
            self.ir.steps.push(Step::Set(p, self.env[*s as usize]));
            self.set(*s, p);
            phis.push(p);
        }
        let top = self.ir.label();
        self.ir.steps.push(Step::Label(top));
        let mark = self.ir.mark();
        let call = self.calls.len();
        self.loops.push(Scope {
            stay,
            turn: Some(turn),
            call,
        });
        // once around, for those still in the loop
        self.branch(
            self.env[stay as usize],
            &mut |c| {
                c.set(stay, yes);
                c.set(turn, yes);
                c.set(c.alive, yes);
                let test = |c: &mut Self| -> Res<()> {
                    if let Some(e) = cond {
                        let v = c.truth(e)?;
                        let s = c.ir.bin(Op::And, v, c.env[stay as usize]);
                        c.set(stay, s);
                    }
                    Ok(())
                };
                if !after {
                    test(c)?;
                }
                let on = c.env[stay as usize];
                c.branch(
                    on,
                    &mut |c| {
                        c.set(stay, yes);
                        c.scoped(&mut |c| c.stmt(body))
                    },
                    None,
                )?;
                let on = c.env[stay as usize];
                c.branch(
                    on,
                    &mut |c| {
                        c.set(stay, yes);
                        c.set(c.alive, yes);
                        if let Some(s) = step {
                            c.expr(s)?;
                        }
                        if after {
                            test(c)?;
                        }
                        Ok(())
                    },
                    None,
                )
            },
            None,
        )?;
        self.loops.pop();
        // all at once: one may be the old value of another
        let new: Vec<Val> = slots.iter().map(|s| self.env[*s as usize]).collect();
        let all: HashSet<Val> = phis.iter().copied().collect();
        let mut sets = Vec::new();
        for (p, v) in phis.iter().zip(&new) {
            if p == v {
                continue;
            }
            let v = if all.contains(v) {
                let t = self.ir.fresh(Op::Phi, 0, 0);
                self.ir.steps.push(Step::Set(t, *v));
                t
            } else {
                *v
            };
            sets.push((*p, v));
        }
        for (p, v) in sets {
            self.ir.steps.push(Step::Set(p, v));
        }
        let k = slots.iter().position(|s| *s == stay).expect("put there");
        self.ir.steps.push(Step::JumpAny(phis[k], top));
        self.ir.leave(&mark);
        for (s, p) in slots.iter().zip(&phis) {
            self.set(*s, *p);
        }
        self.set(turn, no);
        self.revive();
        Ok(())
    }

    /// Does the uniform slot `s` hold a sampler of this kind?
    pub(super) fn is_sampler(&self, s: u32, kind: Sampler) -> bool {
        fn leaf(ty: &Ty, at: u32) -> Option<Sampler> {
            match ty {
                Ty::Sampler(k) => Some(*k),
                Ty::Array(t, _) => leaf(t, at % (t.size() as u32).max(1)),
                Ty::Struct(f) => {
                    let mut at = at;
                    for (_, t) in &f.fields {
                        let n = t.size() as u32;
                        if at < n {
                            return leaf(t, at);
                        }
                        at -= n;
                    }
                    None
                }
                _ => None,
            }
        }
        let all = self.uniforms.iter();
        let mut of = all.filter(|u| (u.base..u.base + u.ty.size() as u32).contains(&s));
        of.any(|u| leaf(&u.ty, s - u.base) == Some(kind))
    }

    // -------------------------------------------------------- expressions

    /// An expression that is a truth value.
    fn truth(&mut self, e: &Ex) -> Res<Val> {
        let v = self.expr(e)?;
        if v.ty != BOOL {
            return self.fail("a condition must be bool");
        }
        Ok(v.v[0])
    }

    fn load(&mut self, p: &Place) -> Res<Value> {
        let v = match &p.at {
            At::Value(v) => v.clone(),
            At::Slots(alts, _) => {
                let read = |c: &Self, s: &[u32]| -> Vec<Val> {
                    s.iter().map(|s| c.env[*s as usize]).collect()
                };
                let mut all = alts.iter().rev();
                let last = all.next().map(|a| read(self, &a.1));
                let mut v = last.unwrap_or_default();
                for (cond, slots) in all {
                    self.effort()?;
                    let now = read(self, slots);
                    let c = cond.unwrap_or(0);
                    for (v, n) in v.iter_mut().zip(now) {
                        *v = self.ir.sel(c, n, *v);
                    }
                }
                v
            }
            At::Uniform(at, by) => {
                self.used.extend(at);
                let one = |u: &u32| match by {
                    None => self.ir.uniform(*u),
                    Some(by) => self.ir.uniform_at(*by, *u),
                };
                at.iter().map(one).collect()
            }
        };
        Ok(Value {
            ty: p.ty.clone(),
            v,
        })
    }

    fn store(&mut self, p: &Place, v: &[Val]) -> Res<()> {
        let At::Slots(alts, true) = &p.at else {
            return self.fail("this can't be assigned to");
        };
        for (cond, slots) in alts {
            self.effort()?;
            for (s, v) in slots.iter().zip(v) {
                let v = match cond {
                    Some(c) => self.ir.sel(*c, *v, self.env[*s as usize]),
                    None => *v,
                };
                self.set(*s, v);
            }
        }
        Ok(())
    }

    /// The part `from..from + n` of each alternative.
    fn part(at: &At, from: usize, n: usize) -> At {
        let cut = |v: &Vec<u32>| v[from..from + n].to_vec();
        match at {
            At::Slots(a, w) => At::Slots(a.iter().map(|(c, s)| (*c, cut(s))).collect(), *w),
            At::Uniform(u, by) => At::Uniform(cut(u), *by),
            At::Value(v) => At::Value(cut(v)),
        }
    }

    /// The swizzle `f` of a vector of `n`.
    fn swizzle(&self, f: &str, n: usize) -> Res<Vec<usize>> {
        for set in ["xyzw", "rgba", "stpq"] {
            let at: Option<Vec<usize>> = f.chars().map(|c| set.find(c)).collect();
            if let Some(at) = at.filter(|a| a.len() <= 4 && a.iter().all(|i| *i < n)) {
                return Ok(at);
            }
        }
        self.fail(format!("no field '{f}'"))
    }

    fn place(&mut self, e: &Ex) -> Res<Place> {
        self.line = e.line;
        match &e.kind {
            ExKind::Var(n) => match self.find(n) {
                Some(Symbol::Var(ty, at, write)) => {
                    if n.starts_with("gl_FragDepth") {
                        self.writes_depth = true;
                    }
                    let slots = (at..at + ty.size() as u32).collect();
                    let at = At::Slots(vec![(None, slots)], write);
                    Ok(Place { ty, at })
                }
                Some(Symbol::Uniform(ty, base)) => {
                    let n = ty.size() as u32;
                    if ty.has_sampler() && matches!(ty, Ty::Sampler(_) | Ty::Array(..)) {
                        // a sampler is the number of its slot
                        self.used.extend(base..base + n);
                        let v = (base..base + n).map(|s| self.ir.constant(s)).collect();
                        let at = At::Value(v);
                        return Ok(Place { ty, at });
                    }
                    let at = At::Uniform((base..base + n).collect(), None);
                    Ok(Place { ty, at })
                }
                _ => self.fail(format!("'{n}' is not declared")),
            },
            ExKind::Field(a, f) => {
                let p = self.place(a)?;
                match &p.ty {
                    Ty::Struct(s) => {
                        let mut from = 0;
                        for (name, ty) in &s.fields {
                            let n = ty.size();
                            if name == f {
                                let at = Self::part(&p.at, from, n);
                                let ty = ty.clone();
                                return self.sampler_field(Place { ty, at });
                            }
                            from += n;
                        }
                        self.fail(format!("no field '{f}' in '{}'", s.name))
                    }
                    Ty::Num(b, 1, n) => {
                        let at = self.swizzle(f, *n as usize)?;
                        let pick = |v: &Vec<u32>| at.iter().map(|i| v[*i]).collect();
                        let twice = at.iter().enumerate().any(|(i, k)| at[..i].contains(k));
                        let ty = Ty::vec(*b, at.len());
                        let at = match &p.at {
                            At::Slots(a, w) => {
                                let a = a.iter().map(|(c, s)| (*c, pick(s))).collect();
                                At::Slots(a, *w && !twice)
                            }
                            At::Uniform(u, by) => At::Uniform(pick(u), *by),
                            At::Value(v) => At::Value(pick(v)),
                        };
                        Ok(Place { ty, at })
                    }
                    t => self.fail(format!("no field '{f}' in '{}'", t.name())),
                }
            }
            ExKind::Index(a, i) => {
                let p = self.place(a)?;
                let i = self.expr(i)?;
                if !matches!(i.ty, Ty::Num(Base::Int | Base::Uint, 1, 1)) {
                    return self.fail("an index must be a whole number");
                }
                let i = i.v[0];
                let (ty, n) = match &p.ty {
                    Ty::Array(t, n) => ((**t).clone(), *n as usize),
                    Ty::Num(b, 1, n) if *n > 1 => (Ty::vec(*b, 1), *n as usize),
                    Ty::Num(b, c, r) if *c > 1 => (Ty::vec(*b, *r as usize), *c as usize),
                    t => return self.fail(format!("'{}' has no elements", t.name())),
                };
                let each = ty.size();
                if let Some(k) = self.ir.known(i) {
                    if k as usize >= n {
                        return self.fail("index out of range");
                    }
                    let at = Self::part(&p.at, k as usize * each, each);
                    return self.sampler_field(Place { ty, at });
                }
                // out of range: the nearest that there is
                let (zero, end) = (self.ir.constant(0), self.ir.constant(n as u32 - 1));
                let low = self.ir.bin(Op::ILt, i, zero);
                let i = self.ir.sel(low, zero, i);
                let high = self.ir.bin(Op::ILt, end, i);
                let i = self.ir.sel(high, end, i);
                let at = match &p.at {
                    At::Uniform(u, by) => {
                        self.used.extend(u);
                        let step = self.ir.constant(each as u32);
                        let mut to = self.ir.bin(Op::IMul, i, step);
                        if let Some(by) = by {
                            to = self.ir.bin(Op::IAdd, to, *by);
                        }
                        At::Uniform(u[..each].to_vec(), Some(to))
                    }
                    At::Slots(alts, w) => {
                        if alts.len() * n > 4096 {
                            return self.fail("too large an array for an index that varies");
                        }
                        let mut out = Vec::new();
                        for (c, s) in alts {
                            for k in 0..n {
                                let k1 = self.ir.constant(k as u32);
                                let mut hit = self.ir.bin(Op::IEq, i, k1);
                                if let Some(c) = c {
                                    hit = self.ir.bin(Op::And, hit, *c);
                                }
                                out.push((Some(hit), s[k * each..][..each].to_vec()));
                            }
                        }
                        At::Slots(out, *w)
                    }
                    At::Value(v) => {
                        let mut out = v[(n - 1) * each..].to_vec();
                        for k in (0..n - 1).rev() {
                            self.effort()?;
                            let k1 = self.ir.constant(k as u32);
                            let hit = self.ir.bin(Op::IEq, i, k1);
                            for (o, v) in out.iter_mut().zip(&v[k * each..]) {
                                *o = self.ir.sel(hit, *v, *o);
                            }
                        }
                        At::Value(out)
                    }
                };
                Ok(Place { ty, at })
            }
            _ => {
                let v = self.expr(e)?;
                Ok(Place {
                    ty: v.ty,
                    at: At::Value(v.v),
                })
            }
        }
    }

    /// Samplers in a structure of uniforms are numbers too.
    fn sampler_field(&mut self, p: Place) -> Res<Place> {
        if let (true, At::Uniform(u, None)) = (matches!(p.ty, Ty::Sampler(_)), &p.at) {
            self.used.extend(u);
            let v = u.iter().map(|s| self.ir.constant(*s)).collect();
            return Ok(Place {
                ty: p.ty,
                at: At::Value(v),
            });
        }
        Ok(p)
    }

    pub fn expr(&mut self, e: &Ex) -> Res<Value> {
        self.effort()?;
        self.line = e.line;
        match &e.kind {
            ExKind::Lit(b, bits) => {
                let v = vec![self.ir.constant(*bits)];
                let ty = Ty::Num(*b, 1, 1);
                Ok(Value { ty, v })
            }
            ExKind::Var(_) | ExKind::Index(..) | ExKind::Field(..) => {
                let p = self.place(e)?;
                self.load(&p)
            }
            ExKind::Comma(a, b) => {
                self.expr(a)?;
                self.expr(b)
            }
            ExKind::Length(a) => {
                let p = self.place(a)?;
                let Ty::Array(_, n) = p.ty else {
                    return self.fail("only arrays have a length");
                };
                let v = vec![self.ir.constant(n)];
                Ok(Value { ty: INT, v })
            }
            ExKind::Un(op, a) => {
                let a = self.expr(a)?;
                self.unary(op, a)
            }
            ExKind::Bin(op @ ("&&" | "||" | "^^"), a, b) => {
                let a = self.truth(a)?;
                let v = if *op == "^^" {
                    let b = self.truth(b)?;
                    self.ir.bin(Op::Xor, a, b)
                } else {
                    // the second runs only if the first doesn't decide
                    let run = if *op == "&&" { a } else { self.ir.not(a) };
                    let end = self.ir.truth(*op == "||");
                    self.either(run, &mut |c| Ok(vec![c.truth(b)?]), vec![end], heavy(b))?[0]
                };
                Ok(Value {
                    ty: BOOL,
                    v: vec![v],
                })
            }
            ExKind::Bin(op, a, b) => {
                let a = self.expr(a)?;
                let b = self.expr(b)?;
                self.binary(op, a, b)
            }
            ExKind::Cond(c, a, b) => {
                let c = self.truth(c)?;
                let mut ty = Ty::Void;
                let not = self.ir.not(c);
                let run = |e: &Ex, s: &mut Self, ty: &mut Ty| {
                    let v = s.expr(e)?;
                    if *ty != Ty::Void && *ty != v.ty {
                        return s.fail("?: with two types");
                    }
                    *ty = v.ty;
                    Ok(v.v)
                };
                let zero = self.ir.constant(0);
                let other = match self.ir.known(not) {
                    Some(0) => Vec::new(),
                    _ => self.either(not, &mut |s| run(b, s, &mut ty), Vec::new(), heavy(b))?,
                };
                let other = match other.is_empty() {
                    true => vec![zero; MAX_SLOTS.min(4096)],
                    false => other,
                };
                let v = self.either(c, &mut |s| run(a, s, &mut ty), other, heavy(a))?;
                let n = ty.size().min(v.len());
                Ok(Value {
                    v: v[..n].to_vec(),
                    ty,
                })
            }
            ExKind::Assign(op, a, b) => {
                let v = self.expr(b)?;
                let p = self.place(a)?;
                let v = if op.is_empty() {
                    v
                } else {
                    let old = self.load(&p)?;
                    self.binary(op, old, v)?
                };
                if v.ty != p.ty {
                    let (a, b) = (v.ty.name(), p.ty.name());
                    return self.fail(format!("cannot convert from '{a}' to '{b}'"));
                }
                self.store(&p, &v.v)?;
                Ok(v)
            }
            ExKind::Step(up, post, a) => {
                let p = self.place(a)?;
                let old = self.load(&p)?;
                let Ty::Num(b, ..) = old.ty else {
                    return self.fail("++ and -- need numbers");
                };
                let one = match b {
                    Base::Float => self.ir.float(1.0),
                    _ => self.ir.constant(1),
                };
                let one = Value {
                    ty: Ty::vec(b, 1),
                    v: vec![one],
                };
                let new = self.binary(if *up { "+" } else { "-" }, old.clone(), one)?;
                self.store(&p, &new.v)?;
                Ok(if *post { old } else { new })
            }
            ExKind::Make(t, args) => {
                let args = self.exprs(args)?;
                let auto = Some(args.len() as u32);
                let ty = self.ty(t, auto)?;
                self.make(ty, args)
            }
            ExKind::Call(name, args) => self.call_named(name, args),
        }
    }

    /// `cond ? f() : other`; `skip`: don't even run `f` when no pixel
    /// needs it.
    fn either(
        &mut self,
        cond: Val,
        f: &mut dyn FnMut(&mut Self) -> Res<Vec<Val>>,
        other: Vec<Val>,
        skip: bool,
    ) -> Res<Vec<Val>> {
        let known = self.ir.known(cond);
        if known == Some(0) {
            return Ok(other);
        }
        let mut got = Vec::new();
        if known.is_some() || !skip {
            got = f(self)?;
        } else {
            let run = &mut |c: &mut Self| {
                got = f(c)?;
                Ok(())
            };
            self.branch(cond, run, None)?;
        }
        if other.is_empty() || known.is_some() {
            return Ok(got);
        }
        let pairs = got.iter().zip(&other);
        Ok(pairs.map(|(a, b)| self.ir.sel(cond, *a, *b)).collect())
    }

    fn exprs(&mut self, args: &[Ex]) -> Res<Vec<Value>> {
        args.iter().map(|a| self.expr(a)).collect()
    }

    fn call_named(&mut self, name: &Name, args: &[Ex]) -> Res<Value> {
        let line = self.line;
        let all = self.funcs.get(name).cloned().unwrap_or_default();
        let mut vals = self.exprs(args)?;
        self.line = line;
        for f in all {
            if f.params.len() != vals.len() {
                continue;
            }
            let mut fits = true;
            for (p, v) in f.params.iter().zip(&vals) {
                fits &= self.ty(&p.ty, None)? == v.ty;
            }
            if !fits {
                continue;
            }
            let mut full = Vec::new();
            for ((p, v), e) in f.params.iter().zip(vals).zip(args) {
                let to = match p.write {
                    true => Some(self.place(e)?),
                    false => None,
                };
                full.push((v, to));
            }
            self.line = line;
            return self.call(&f, full);
        }
        // `modf` and `frexp` are the built-in ones that write
        if &**name == "modf" && vals.len() == 2 {
            let to = self.place(&args[1])?;
            let x = vals.swap_remove(0);
            let whole = self.each(Op::FTrunc, &x);
            self.store(&to, &whole.v)?;
            return self.binary("-", x, whole);
        }
        self.builtin(name, vals)
    }
}

/// Is an expression worth a jump, or does it change something?
fn heavy(e: &Ex) -> bool {
    match &e.kind {
        ExKind::Lit(..) | ExKind::Var(_) => false,
        ExKind::Assign(..) | ExKind::Step(..) => true,
        ExKind::Un(_, a) | ExKind::Field(a, _) | ExKind::Length(a) => heavy(a),
        ExKind::Bin(_, a, b) | ExKind::Index(a, b) | ExKind::Comma(a, b) => heavy(a) || heavy(b),
        ExKind::Cond(a, b, c) => heavy(a) || heavy(b) || heavy(c),
        ExKind::Make(_, a) => a.iter().any(heavy),
        // (user functions, and textures)
        ExKind::Call(..) => true,
    }
}

/// The names that code may assign to, too many rather than too few.
#[derive(Default)]
struct Written {
    names: HashSet<Name>,
    /// A `return` or `discard`.
    leaves: bool,
    funcs: HashSet<Name>,
}

impl Written {
    fn target(&mut self, e: &Ex) {
        match &e.kind {
            ExKind::Var(n) => {
                self.names.insert(n.clone());
            }
            ExKind::Index(a, _) | ExKind::Field(a, _) => self.target(a),
            _ => {}
        }
    }

    fn ex(&mut self, e: &Ex, f: &HashMap<Name, Vec<Rc<Func>>>) {
        match &e.kind {
            ExKind::Lit(..) | ExKind::Var(_) => {}
            ExKind::Assign(_, a, b) => {
                self.target(a);
                self.ex(a, f);
                self.ex(b, f);
            }
            ExKind::Step(_, _, a) => {
                self.target(a);
                self.ex(a, f);
            }
            ExKind::Un(_, a) | ExKind::Field(a, _) | ExKind::Length(a) => self.ex(a, f),
            ExKind::Bin(_, a, b) | ExKind::Index(a, b) | ExKind::Comma(a, b) => {
                self.ex(a, f);
                self.ex(b, f);
            }
            ExKind::Cond(a, b, c) => [a, b, c].iter().for_each(|e| self.ex(e, f)),
            ExKind::Make(_, a) => a.iter().for_each(|e| self.ex(e, f)),
            ExKind::Call(n, a) => {
                a.iter().for_each(|e| {
                    self.target(e);
                    self.ex(e, f);
                });
                if self.funcs.insert(n.clone()) {
                    for g in f.get(n).into_iter().flatten() {
                        g.body.iter().flatten().for_each(|s| self.stmt(s, f));
                    }
                }
            }
        }
    }

    fn stmt(&mut self, s: &Stmt, f: &HashMap<Name, Vec<Rc<Func>>>) {
        match &s.st {
            St::Empty | St::Struct(_) | St::Break | St::Continue => {}
            St::Discard => self.leaves = true,
            St::Return(e) => {
                self.leaves = true;
                e.iter().for_each(|e| self.ex(e, f));
            }
            St::Block(l) => l.iter().for_each(|s| self.stmt(s, f)),
            St::Vars(_, v) => v.iter().flat_map(|v| &v.init).for_each(|e| self.ex(e, f)),
            St::Ex(e) => self.ex(e, f),
            St::If(c, a, b) => {
                self.ex(c, f);
                self.stmt(a, f);
                b.iter().for_each(|b| self.stmt(b, f));
            }
            St::Loop(a, c, s, b, _) => {
                self.stmt(a, f);
                c.iter().chain(s).for_each(|e| self.ex(e, f));
                self.stmt(b, f);
            }
            St::Switch(e, cases) => {
                self.ex(e, f);
                for (c, l) in cases {
                    c.iter().for_each(|e| self.ex(e, f));
                    l.iter().for_each(|s| self.stmt(s, f));
                }
            }
        }
    }
}
