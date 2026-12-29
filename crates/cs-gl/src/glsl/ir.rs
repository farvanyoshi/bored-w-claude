//! A shader between its source and [`exec::Code`]: values that are written
//! once, with one number each (a vector is several), in the order they are
//! computed.
//!
//! The builder folds constants, shares equal computations, and moves what
//! depends only on uniforms to `before`, which runs once a drawing.
//! [`Ir::finish`] drops what no output needs and gives out registers.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

use super::{err, Error};
use crate::exec::{self, Code, Env, Ins, Op, Regs, Stop, TRUE};
use crate::texture::TexCall;

/// A value: its place in `Ir::nodes`.
pub type Val = u32;

/// The most values of a shader (hostile ones would grow without end).
pub const MAX_NODES: usize = 400_000;
/// The most registers (256 bytes each, for every thread).
const MAX_REGS: usize = 8192;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Node {
    pub op: Op,
    pub a: u32,
    pub b: u32,
    pub c: u32,
    /// The same for all vertices or pixels of a drawing.
    pub uniform: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum Step {
    Def(Val),
    /// a variable of a loop gets a value
    Set(Val, Val),
    Tex(u32),
    JumpNone(Val, u32),
    JumpAny(Val, u32),
    Label(u32),
}

/// A texture call, whose operands are values.
#[derive(Clone, Debug)]
pub struct TexNode {
    pub call: TexCall,
    pub args: Vec<Val>,
    pub out: [Val; 4],
}

#[derive(Default)]
pub struct Ir {
    pub nodes: Vec<Node>,
    pub before: Vec<Val>,
    pub steps: Vec<Step>,
    pub tex: Vec<TexNode>,
    shared: HashMap<Node, Val>,
    /// Entries of `shared` made since, for leaving a region.
    log: Vec<Node>,
    labels: u32,
    scratch: Regs,
}

/// Where a trial can go back to.
pub struct Mark {
    steps: usize,
    before: usize,
    tex: usize,
    log: usize,
    shared_before: usize,
}

/// How many operands of an operation are values.
fn operands(op: Op) -> usize {
    use Op::*;
    match op {
        Input | Phi | TexOut | Const | Uni | Tex => 0,
        Sel | FMad | FMsub | FNmsub => 3,
        UniAt | Mov | FNeg | FAbs | FFloor | FFract | FTrunc | FRound | FSign | FSqrt
        | FInvSqrt | FSin | FCos | FAsin | FAcos | FAtan | FExp2 | FLog2 | F2I | F2U | I2F
        | U2F | UnpackHalfLo | UnpackHalfHi | Dx | Dy | JumpNone | JumpAny => 1,
        _ => 2,
    }
}

impl Ir {
    pub fn constant(&mut self, bits: u32) -> Val {
        self.node(Op::Const, bits, 0, 0, true)
    }

    pub fn float(&mut self, v: f32) -> Val {
        self.constant(v.to_bits())
    }

    pub fn truth(&mut self, v: bool) -> Val {
        self.constant(if v { TRUE } else { 0 })
    }

    /// The bits of a constant.
    pub fn known(&self, v: Val) -> Option<u32> {
        let n = &self.nodes[v as usize];
        (n.op == Op::Const).then_some(n.a)
    }

    pub fn fresh(&mut self, op: Op, a: u32, b: u32) -> Val {
        self.nodes.push(Node {
            op,
            a,
            b,
            c: 0,
            uniform: false,
        });
        self.nodes.len() as u32 - 1
    }

    fn node(&mut self, op: Op, a: u32, b: u32, c: u32, uniform: bool) -> Val {
        let n = Node {
            op,
            a,
            b,
            c,
            uniform,
        };
        if let Some(v) = self.shared.get(&n) {
            return *v;
        }
        self.nodes.push(n);
        let v = self.nodes.len() as u32 - 1;
        self.shared.insert(n, v);
        if uniform {
            self.before.push(v);
        } else {
            self.log.push(n);
            self.steps.push(Step::Def(v));
        }
        v
    }

    pub fn uniform(&mut self, slot: u32) -> Val {
        self.node(Op::Uni, slot, 0, 0, true)
    }

    pub fn uniform_at(&mut self, at: Val, base: u32) -> Val {
        let u = self.nodes[at as usize].uniform;
        self.node(Op::UniAt, at, base, 0, u)
    }

    pub fn un(&mut self, op: Op, a: Val) -> Val {
        self.emit(op, a, 0, 0)
    }

    pub fn bin(&mut self, op: Op, a: Val, b: Val) -> Val {
        self.emit(op, a, b, 0)
    }

    pub fn not(&mut self, a: Val) -> Val {
        let t = self.truth(true);
        self.bin(Op::Xor, a, t)
    }

    pub fn sel(&mut self, c: Val, a: Val, b: Val) -> Val {
        self.emit(Op::Sel, c, a, b)
    }

    pub fn emit(&mut self, op: Op, a: Val, b: Val, c: Val) -> Val {
        let n = operands(op);
        let args = [a, b, c];
        let known = args[..n].iter().map(|v| self.known(*v));
        let known: Option<Vec<u32>> = known.collect();
        if let Some(k) = known {
            if !matches!(op, Op::Dx | Op::Dy) {
                return self.fold(op, &k);
            }
        }
        if let Some(v) = self.simpler(op, a, b, c) {
            return v;
        }
        let (a, b) = match op {
            // one order for what has none
            Op::FAdd
            | Op::FMul
            | Op::IAdd
            | Op::IMul
            | Op::And
            | Op::Or
            | Op::Xor
            | Op::FEq
            | Op::IEq
                if a > b =>
            {
                (b, a)
            }
            _ => (a, b),
        };
        let uniform = args[..n].iter().all(|v| self.nodes[*v as usize].uniform);
        self.node(op, a, b, c, uniform)
    }

    /// Let the interpreter compute it, so that both always agree.
    fn fold(&mut self, op: Op, k: &[u32]) -> Val {
        self.scratch.fit(4);
        for (i, v) in k.iter().enumerate() {
            self.scratch.get_mut(i as u16).fill(f32::from_bits(*v));
        }
        let code = [Ins {
            op,
            d: 3,
            a: 0,
            b: 1,
            c: 2,
        }];
        let env = Env {
            uniforms: &[],
            textures: &[],
            stop: &Stop::default(),
        };
        exec::run(&code, &[], &mut self.scratch, &env);
        let bits = self.scratch.get(3)[0].to_bits();
        self.constant(bits)
    }

    /// `x * 1` and its kin. (A product with 0 is 0, as shading languages
    /// allow, even for infinities.)
    fn simpler(&mut self, op: Op, a: Val, b: Val, c: Val) -> Option<Val> {
        const ONE: u32 = 0x3f80_0000;
        const MINUS: u32 = 0x8000_0000;
        let (ka, kb) = (self.known(a), self.known(b));
        let is = |k: Option<u32>, v: u32| k == Some(v);
        let zero = |k: Option<u32>| k == Some(0) || k == Some(MINUS);
        Some(match op {
            Op::Mov => a,
            Op::FMul if is(ka, ONE) => b,
            Op::FMul if is(kb, ONE) => a,
            Op::FMul if zero(ka) || zero(kb) => self.constant(0),
            Op::FDiv if is(kb, ONE) => a,
            Op::FAdd if zero(ka) => b,
            Op::FAdd | Op::FSub if zero(kb) => a,
            Op::FSub if zero(ka) => self.un(Op::FNeg, b),
            Op::FNeg if self.nodes[a as usize].op == Op::FNeg => self.nodes[a as usize].a,
            Op::FMin | Op::FMax | Op::And | Op::Or if a == b => a,
            Op::And if is(ka, 0) || is(kb, 0) => self.constant(0),
            Op::And if is(ka, TRUE) => b,
            Op::And if is(kb, TRUE) => a,
            Op::Or if is(ka, TRUE) || is(kb, TRUE) => self.constant(TRUE),
            Op::Or | Op::Xor | Op::IAdd if is(ka, 0) => b,
            Op::Or | Op::Xor | Op::IAdd | Op::ISub | Op::Shl | Op::Shr | Op::UShr if is(kb, 0) => a,
            Op::IMul if is(ka, 1) => b,
            Op::IMul if is(kb, 1) => a,
            Op::IMul if is(ka, 0) || is(kb, 0) => self.constant(0),
            // not (not x)
            Op::Xor if is(kb, TRUE) => {
                let n = self.nodes[a as usize];
                if n.op == Op::Xor && self.known(n.b) == Some(TRUE) {
                    n.a
                } else if n.op == Op::Xor && self.known(n.a) == Some(TRUE) {
                    n.b
                } else {
                    return None;
                }
            }
            Op::Sel => {
                let (kb, kc) = (self.known(b), self.known(c));
                if ka.is_some() {
                    if is(ka, TRUE) {
                        b
                    } else {
                        c
                    }
                } else if b == c {
                    b
                } else if c == a || is(kc, 0) {
                    self.bin(Op::And, a, b)
                } else if is(kb, TRUE) {
                    self.bin(Op::Or, a, c)
                } else if is(kb, 0) {
                    let n = self.not(a);
                    self.bin(Op::And, n, c)
                } else if is(kc, TRUE) {
                    let n = self.not(a);
                    self.bin(Op::Or, n, b)
                } else {
                    return None;
                }
            }
            // a product and a sum are one step; the product goes if
            // nothing else needs it
            Op::FAdd | Op::FSub => {
                let product = |v: Val| Some(self.nodes[v as usize]).filter(|n| n.op == Op::FMul);
                if let Some(m) = product(a) {
                    let op = if op == Op::FAdd { Op::FMad } else { Op::FMsub };
                    self.emit(op, m.a, m.b, b)
                } else {
                    let m = product(b)?;
                    let op = if op == Op::FAdd { Op::FMad } else { Op::FNmsub };
                    self.emit(op, m.a, m.b, a)
                }
            }
            _ => return None,
        })
    }

    pub fn texture(&mut self, call: TexCall, args: Vec<Val>) -> [Val; 4] {
        let i = self.tex.len() as u32;
        let out = [0, 1, 2, 3].map(|k| self.fresh(Op::TexOut, i, k));
        self.tex.push(TexNode { call, args, out });
        self.steps.push(Step::Tex(i));
        out
    }

    pub fn label(&mut self) -> u32 {
        self.labels += 1;
        self.labels - 1
    }

    pub fn mark(&self) -> Mark {
        Mark {
            steps: self.steps.len(),
            before: self.before.len(),
            tex: self.tex.len(),
            log: self.log.len(),
            shared_before: self.before.len(),
        }
    }

    /// Values made since `m` can't be shared any more: they may not have
    /// been computed.
    pub fn leave(&mut self, m: &Mark) {
        for n in self.log.drain(m.log..) {
            self.shared.remove(&n);
        }
    }

    /// Take back everything since `m`.
    pub fn undo(&mut self, m: &Mark) {
        self.leave(m);
        for v in self.before.drain(m.shared_before..) {
            self.shared.remove(&self.nodes[v as usize]);
        }
        self.steps.truncate(m.steps);
        self.before.truncate(m.before);
        self.tex.truncate(m.tex);
    }

    /// The program that computes `outputs`, the registers of `inputs`
    /// (`None`: not used) and those of `outputs`.
    pub fn finish(
        &self,
        inputs: &[Val],
        outputs: &[Val],
    ) -> Result<(Code, Vec<Option<u16>>, Vec<u16>), Error> {
        // what is needed, from the outputs back
        let mut sets: HashMap<Val, Vec<Val>> = HashMap::new();
        let mut live = vec![false; self.nodes.len()];
        let mut todo: Vec<Val> = outputs.to_vec();
        for s in &self.steps {
            match s {
                Step::Set(p, v) => sets.entry(*p).or_default().push(*v),
                Step::JumpAny(v, _) | Step::JumpNone(v, _) => todo.push(*v),
                _ => {}
            }
        }
        while let Some(v) = todo.pop() {
            if std::mem::replace(&mut live[v as usize], true) {
                continue;
            }
            let n = &self.nodes[v as usize];
            todo.extend(&[n.a, n.b, n.c][..operands(n.op)]);
            match n.op {
                Op::Phi => todo.extend(sets.get(&v).into_iter().flatten()),
                Op::TexOut => todo.extend(&self.tex[n.a as usize].args),
                _ => {}
            }
        }
        let live_tex = |i: u32| self.tex[i as usize].out.iter().any(|o| live[*o as usize]);
        let mut steps: Vec<Step> = Vec::new();
        for s in &self.steps {
            let keep = match s {
                Step::Def(v) => live[*v as usize],
                Step::Set(p, v) => live[*p as usize] && p != v,
                Step::Tex(i) => live_tex(*i),
                // skipping very little costs more than doing it
                Step::Label(l) => {
                    let near = steps.len().saturating_sub(3)..steps.len();
                    let from = near
                        .rev()
                        .find(|i| matches!(&steps[*i], Step::JumpNone(_, m) if m == l));
                    if let Some(i) = from {
                        let only = steps[i + 1..].iter().all(|s| matches!(s, Step::Def(_)));
                        if only {
                            steps.remove(i);
                            continue;
                        }
                    }
                    true
                }
                _ => true,
            };
            if keep {
                steps.push(*s);
            }
        }
        // from where to where each value is needed
        let start = self.before.len();
        let end = start + steps.len() + 1;
        let mut last = vec![0usize; self.nodes.len()];
        let mut first = vec![usize::MAX; self.nodes.len()];
        for (i, v) in self.before.iter().enumerate() {
            if live[*v as usize] {
                first[*v as usize] = i;
                self.reads(&Step::Def(*v), &mut |v| last[v as usize] = i);
            }
        }
        let mut loops = Vec::new();
        let mut labels: HashMap<u32, usize> = HashMap::new();
        for (i, s) in steps.iter().enumerate() {
            let at = start + i;
            self.reads(s, &mut |v| last[v as usize] = at);
            let mut def = |v: Val| {
                let f = &mut first[v as usize];
                *f = (*f).min(at);
                last[v as usize] = last[v as usize].max(at);
            };
            match s {
                Step::Def(v) => def(*v),
                Step::Set(p, _) => def(*p),
                Step::Tex(t) => self.tex[*t as usize].out.iter().for_each(|o| def(*o)),
                Step::Label(l) => {
                    labels.insert(*l, at);
                }
                Step::JumpAny(_, l) => loops.push((labels[l], at)),
                Step::JumpNone(..) => {}
            }
        }
        for v in inputs {
            first[*v as usize] = 0;
        }
        for v in outputs {
            last[*v as usize] = end;
        }
        // (inner loops end first)
        for (from, to) in loops {
            for v in 0..last.len() {
                if first[v] < from && last[v] >= from && last[v] < to {
                    last[v] = to;
                }
            }
        }
        // what `before` leaves for the program stays for all its runs
        for v in &self.before {
            if last[*v as usize] >= start {
                last[*v as usize] = end;
            }
        }

        let mut out = Code::default();
        let mut reg: Vec<Option<u16>> = vec![None; self.nodes.len()];
        let mut free: BinaryHeap<Reverse<u16>> = BinaryHeap::new();
        let mut ends: BinaryHeap<Reverse<(usize, u16)>> = BinaryHeap::new();
        let mut regs = 0usize;
        let mut take = |v: Val,
                        at: usize,
                        reg: &mut Vec<Option<u16>>,
                        free: &mut BinaryHeap<Reverse<u16>>|
         -> Result<u16, Error> {
            if let Some(r) = reg[v as usize] {
                return Ok(r);
            }
            // (a register is free from the step after its last use)
            while let Some(Reverse((e, r))) = ends.peek().copied() {
                if e >= at {
                    break;
                }
                ends.pop();
                free.push(Reverse(r));
            }
            let r = match free.pop() {
                Some(Reverse(r)) => r,
                None if regs < MAX_REGS => {
                    regs += 1;
                    regs as u16 - 1
                }
                None => return err(0, "the shader is too complex"),
            };
            reg[v as usize] = Some(r);
            ends.push(Reverse((last[v as usize], r)));
            Ok(r)
        };
        for v in inputs {
            if live[*v as usize] {
                // (written before `main`, so not to be taken by `before`)
                take(*v, 0, &mut reg, &mut free)?;
            }
        }
        let small = |v: u32| u16::try_from(v).or_else(|_| err(0, "the shader is too complex"));
        let ins = |v: Val, d: u16, reg: &[Option<u16>]| -> Result<Ins, Error> {
            let n = &self.nodes[v as usize];
            let r = |v: Val| reg[v as usize].unwrap_or(0);
            let (a, b, c) = match (n.op, operands(n.op)) {
                (Op::Const, _) => (n.a as u16, (n.a >> 16) as u16, 0),
                (Op::Uni, _) => (small(n.a)?, 0, 0),
                (Op::UniAt, _) => (r(n.a), small(n.b)?, 0),
                (_, 1) => (r(n.a), 0, 0),
                (_, 2) => (r(n.a), r(n.b), 0),
                _ => (r(n.a), r(n.b), r(n.c)),
            };
            Ok(Ins {
                op: n.op,
                d,
                a,
                b,
                c,
            })
        };
        for (i, v) in self.before.iter().enumerate() {
            if live[*v as usize] {
                let d = take(*v, i, &mut reg, &mut free)?;
                out.before.push(ins(*v, d, &reg)?);
            }
        }
        let mut places: HashMap<u32, u16> = HashMap::new();
        for (i, s) in steps.iter().enumerate() {
            let at = start + i;
            let jump = |op, a: u16| Ins {
                op,
                d: 0,
                a,
                b: 0,
                c: 0,
            };
            match s {
                Step::Def(v) => {
                    let d = take(*v, at, &mut reg, &mut free)?;
                    out.main.push(ins(*v, d, &reg)?);
                }
                Step::Set(p, v) => {
                    let d = take(*p, at, &mut reg, &mut free)?;
                    let a = reg[*v as usize].unwrap_or(0);
                    out.main.push(Ins {
                        d,
                        ..jump(Op::Mov, a)
                    });
                }
                Step::Tex(t) => {
                    let t = &self.tex[*t as usize];
                    let mut call = t.call.clone();
                    for (o, v) in call.out.iter_mut().zip(t.out) {
                        *o = take(v, at, &mut reg, &mut free)?;
                    }
                    let arg = |v: &Val| reg[*v as usize].unwrap_or(0);
                    call.args = t.args.iter().map(arg).collect();
                    out.main.push(jump(Op::Tex, small(out.tex.len() as u32)?));
                    out.tex.push(call);
                }
                Step::JumpNone(v, l) => {
                    out.main.push(Ins {
                        b: small(*l)?,
                        ..jump(Op::JumpNone, reg[*v as usize].unwrap_or(0))
                    });
                }
                Step::JumpAny(v, l) => {
                    out.main.push(Ins {
                        b: small(*l)?,
                        ..jump(Op::JumpAny, reg[*v as usize].unwrap_or(0))
                    });
                }
                Step::Label(l) => {
                    places.insert(*l, small(out.main.len() as u32)?);
                }
            }
        }
        for i in &mut out.main {
            if matches!(i.op, Op::JumpNone | Op::JumpAny) {
                i.b = places[&(i.b as u32)];
            }
        }
        let ins = inputs.iter().map(|v| reg[*v as usize]).collect();
        let outs = outputs.iter().map(|v| reg[*v as usize].unwrap_or(0));
        let outs = outs.collect();
        out.regs = regs.max(1);
        Ok((out, ins, outs))
    }

    /// Call `f` with each value a step reads.
    fn reads(&self, s: &Step, f: &mut dyn FnMut(Val)) {
        match s {
            Step::Def(v) => {
                let n = &self.nodes[*v as usize];
                [n.a, n.b, n.c][..operands(n.op)].iter().for_each(|v| f(*v));
            }
            Step::Set(_, v) | Step::JumpNone(v, _) | Step::JumpAny(v, _) => f(*v),
            Step::Tex(t) => self.tex[*t as usize].args.iter().for_each(|v| f(*v)),
            Step::Label(_) => {}
        }
    }
}
