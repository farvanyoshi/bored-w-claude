//! Operators, constructors and the built-in functions.

use super::compile::{Comp, Res, Stage, Value};
use super::ir::Val;
use super::types::*;
use crate::exec::Op;
use crate::texture::{Pick, TexCall};

impl Comp {
    /// `op` on each number.
    pub(super) fn each(&mut self, op: Op, a: &Value) -> Value {
        Value {
            ty: a.ty.clone(),
            v: a.v.iter().map(|v| self.ir.un(op, *v)).collect(),
        }
    }

    pub(super) fn unary(&mut self, op: &str, a: Value) -> Res<Value> {
        Ok(match (op, &a.ty) {
            ("+", Ty::Num(b, ..)) if *b != Base::Bool => a,
            ("-", Ty::Num(Base::Float, ..)) => self.each(Op::FNeg, &a),
            ("-", Ty::Num(Base::Int | Base::Uint, ..)) => {
                let zero = self.ir.constant(0);
                let v = a.v.iter().map(|v| self.ir.bin(Op::ISub, zero, *v));
                Value {
                    v: v.collect(),
                    ty: a.ty,
                }
            }
            ("!", t) if *t == BOOL => {
                let v = vec![self.ir.not(a.v[0])];
                Value { ty: BOOL, v }
            }
            ("~", Ty::Num(Base::Int | Base::Uint, ..)) => Value {
                v: a.v.iter().map(|v| self.ir.not(*v)).collect(),
                ty: a.ty,
            },
            (_, t) => return self.fail(format!("wrong operand: {op} '{}'", t.name())),
        })
    }

    fn sum(&mut self, pairs: &[(Val, Val)]) -> Val {
        let mut s = self.ir.bin(Op::FMul, pairs[0].0, pairs[0].1);
        for (a, b) in &pairs[1..] {
            let p = self.ir.bin(Op::FMul, *a, *b);
            s = self.ir.bin(Op::FAdd, s, p);
        }
        s
    }

    pub(super) fn dot(&mut self, a: &[Val], b: &[Val]) -> Val {
        let pairs: Vec<(Val, Val)> = a.iter().copied().zip(b.iter().copied()).collect();
        self.sum(&pairs)
    }

    /// Matrices: `a` has `n` rows and as many columns as `b` rows.
    fn mat_mul(&mut self, a: &[Val], n: usize, b: &[Val]) -> Vec<Val> {
        let inner = a.len() / n;
        let mut out = Vec::new();
        for col in b.chunks(inner) {
            for r in 0..n {
                let row: Vec<Val> = (0..inner).map(|k| a[k * n + r]).collect();
                out.push(self.dot(&row, col));
            }
        }
        out
    }

    /// Equal in every part?
    fn same(&mut self, ty: &Ty, a: &[Val], b: &[Val]) -> Val {
        let mut all = self.ir.truth(true);
        let mut at = 0;
        match ty {
            Ty::Struct(s) => {
                for (_, t) in &s.fields {
                    let n = t.size();
                    let e = self.same(t, &a[at..at + n], &b[at..at + n]);
                    all = self.ir.bin(Op::And, all, e);
                    at += n;
                }
            }
            Ty::Array(t, n) => {
                for _ in 0..*n {
                    let n = t.size();
                    let e = self.same(t, &a[at..at + n], &b[at..at + n]);
                    all = self.ir.bin(Op::And, all, e);
                    at += n;
                }
            }
            _ => {
                let op = match ty {
                    Ty::Num(Base::Float, ..) => Op::FEq,
                    _ => Op::IEq,
                };
                for (a, b) in a.iter().zip(b) {
                    let e = self.ir.bin(op, *a, *b);
                    all = self.ir.bin(Op::And, all, e);
                }
            }
        }
        all
    }

    pub(super) fn binary(&mut self, op: &str, a: Value, b: Value) -> Res<Value> {
        let wrong = |c: &Self, a: &Ty, b: &Ty| {
            c.fail(format!(
                "wrong operands: '{}' {op} '{}'",
                a.name(),
                b.name()
            ))
        };
        if matches!(op, "==" | "!=") {
            if a.ty != b.ty || a.ty.has_sampler() {
                return wrong(self, &a.ty, &b.ty);
            }
            let mut v = self.same(&a.ty, &a.v, &b.v);
            if op == "!=" {
                v = self.ir.not(v);
            }
            return Ok(Value {
                ty: BOOL,
                v: vec![v],
            });
        }
        let (Ty::Num(ba, ca, ra), Ty::Num(bb, cb, rb)) = (&a.ty, &b.ty) else {
            return wrong(self, &a.ty, &b.ty);
        };
        let shift = matches!(op, "<<" | ">>");
        if *ba == Base::Bool || *bb == Base::Bool || (ba != bb && !shift) {
            return wrong(self, &a.ty, &b.ty);
        }
        let float = *ba == Base::Float;
        // products of matrices and vectors
        if op == "*" && (*ca > 1 || *cb > 1) && a.v.len() > 1 && b.v.len() > 1 {
            // a vector on the left is a row
            let (rows, inner) = match ca {
                1 => (1, *ra),
                c => (*ra, *c),
            };
            if inner != *rb {
                return wrong(self, &a.ty, &b.ty);
            }
            let v = self.mat_mul(&a.v, rows as usize, &b.v);
            let ty = match (ca, cb) {
                (1, c) => Ty::Num(Base::Float, 1, *c),
                (_, c) => Ty::Num(Base::Float, *c, *ra),
            };
            return Ok(Value { ty, v });
        }
        let unsigned = *ba == Base::Uint;
        let test = matches!(op, "<" | ">" | "<=" | ">=");
        let (o, swap) = match (op, float, unsigned) {
            ("+", true, _) => (Op::FAdd, false),
            ("-", true, _) => (Op::FSub, false),
            ("*", true, _) => (Op::FMul, false),
            ("/", true, _) => (Op::FDiv, false),
            ("<", true, _) => (Op::FLt, false),
            (">", true, _) => (Op::FLt, true),
            ("<=", true, _) => (Op::FLe, false),
            (">=", true, _) => (Op::FLe, true),
            (_, true, _) => return wrong(self, &a.ty, &b.ty),
            ("+", ..) => (Op::IAdd, false),
            ("-", ..) => (Op::ISub, false),
            ("*", ..) => (Op::IMul, false),
            ("/", _, u) => (if u { Op::UDiv } else { Op::IDiv }, false),
            ("%", _, u) => (if u { Op::URem } else { Op::IRem }, false),
            ("<" | ">", _, u) => (if u { Op::ULt } else { Op::ILt }, op == ">"),
            ("<=" | ">=", _, u) => (if u { Op::ULe } else { Op::ILe }, op == ">="),
            ("&", ..) => (Op::And, false),
            ("|", ..) => (Op::Or, false),
            ("^", ..) => (Op::Xor, false),
            ("<<", ..) => (Op::Shl, false),
            (">>", _, u) => (if u { Op::UShr } else { Op::Shr }, false),
            _ => return wrong(self, &a.ty, &b.ty),
        };
        let one = (a.v.len() == 1, b.v.len() == 1);
        let fits = a.ty == b.ty || one.0 && !shift || one.1 || (shift && ra == rb);
        if !fits || (test && one != (true, true)) {
            return wrong(self, &a.ty, &b.ty);
        }
        let n = a.v.len().max(b.v.len());
        let ty = match (test, one.0) {
            (true, _) => BOOL,
            (_, true) if !shift => b.ty.clone(),
            _ => a.ty.clone(),
        };
        let v = self.zip(o, &a.v, &b.v, n, swap);
        Ok(Value { ty, v })
    }

    /// `op` on pairs; a single number goes with all.
    fn zip(&mut self, op: Op, a: &[Val], b: &[Val], n: usize, swap: bool) -> Vec<Val> {
        let at = |v: &[Val], i: usize| if v.len() == 1 { v[0] } else { v[i] };
        (0..n)
            .map(|i| match swap {
                false => self.ir.bin(op, at(a, i), at(b, i)),
                true => self.ir.bin(op, at(b, i), at(a, i)),
            })
            .collect()
    }

    fn convert(&mut self, v: Val, from: Base, to: Base) -> Val {
        use Base::*;
        match (from, to) {
            (Float, Int) => self.ir.un(Op::F2I, v),
            (Float, Uint) => self.ir.un(Op::F2U, v),
            (Int, Float) => self.ir.un(Op::I2F, v),
            (Uint, Float) => self.ir.un(Op::U2F, v),
            (Bool, Float) => {
                let one = self.ir.float(1.0);
                self.ir.bin(Op::And, v, one)
            }
            (Bool, Int | Uint) => {
                let one = self.ir.constant(1);
                self.ir.bin(Op::And, v, one)
            }
            (Float, Bool) => {
                let zero = self.ir.constant(0);
                self.ir.bin(Op::FNe, v, zero)
            }
            (Int | Uint, Bool) => {
                let zero = self.ir.constant(0);
                self.ir.bin(Op::INe, v, zero)
            }
            _ => v,
        }
    }

    pub(super) fn make(&mut self, ty: Ty, args: Vec<Value>) -> Res<Value> {
        let whole: Option<Vec<Ty>> = match &ty {
            Ty::Struct(s) => Some(s.fields.iter().map(|f| f.1.clone()).collect()),
            Ty::Array(t, n) => Some(vec![(**t).clone(); *n as usize]),
            _ => None,
        };
        if let Some(parts) = whole {
            if !parts.iter().eq(args.iter().map(|a| &a.ty)) {
                return self.fail(format!("wrong arguments for '{}'", ty.name()));
            }
            let v = args.into_iter().flat_map(|a| a.v).collect();
            return Ok(Value { ty, v });
        }
        let Ty::Num(base, cols, rows) = ty else {
            return self.fail(format!("'{}' can't be made", ty.name()));
        };
        let n = ty.size();
        let mut all = Vec::new();
        for (i, a) in args.iter().enumerate() {
            let Ty::Num(b, c, r) = a.ty else {
                return self.fail(format!("wrong arguments for '{}'", ty.name()));
            };
            // a matrix from a matrix: the corner, the rest from identity
            if cols > 1 && c > 1 && args.len() == 1 {
                let (zero, one) = (self.ir.constant(0), self.ir.float(1.0));
                let mut v = Vec::new();
                for i in 0..cols {
                    for j in 0..rows {
                        v.push(if i < c && j < r {
                            a.v[i as usize * r as usize + j as usize]
                        } else if i == j {
                            one
                        } else {
                            zero
                        });
                    }
                }
                return Ok(Value { ty, v });
            }
            if all.len() >= n && i > 0 {
                return self.fail(format!("too many arguments for '{}'", ty.name()));
            }
            for v in &a.v {
                all.push(self.convert(*v, b, base));
            }
        }
        if all.len() == 1 && n > 1 {
            // one number: the diagonal, or everywhere
            let zero = self.ir.constant(0);
            let v = (0..n).map(|i| match cols > 1 {
                true if i / rows as usize != i % rows as usize => zero,
                _ => all[0],
            });
            let v = v.collect();
            return Ok(Value { ty, v });
        }
        if all.len() < n {
            return self.fail(format!("not enough arguments for '{}'", ty.name()));
        }
        all.truncate(n);
        Ok(Value { ty, v: all })
    }

    fn scale(&mut self, v: &[Val], k: Val) -> Vec<Val> {
        v.iter().map(|v| self.ir.bin(Op::FMul, *v, k)).collect()
    }

    fn det(&mut self, m: &[Val], n: usize) -> Val {
        if n == 1 {
            return m[0];
        }
        let mut sum = self.ir.constant(0);
        for c in 0..n {
            let minor = self.minor(m, n, c, 0);
            let p = self.ir.bin(Op::FMul, m[c * n], minor);
            let op = if c % 2 == 0 { Op::FAdd } else { Op::FSub };
            sum = self.ir.bin(op, sum, p);
        }
        sum
    }

    fn minor(&mut self, m: &[Val], n: usize, c: usize, r: usize) -> Val {
        let rest = (0..n * n).filter(|i| i / n != c && i % n != r);
        let rest: Vec<Val> = rest.map(|i| m[i]).collect();
        self.det(&rest, n - 1)
    }

    pub(super) fn builtin(&mut self, name: &str, args: Vec<Value>) -> Res<Value> {
        if name.starts_with("texture") || name.starts_with("texel") {
            return self.texture(name, args);
        }
        let no = |c: &Self| {
            let t: Vec<String> = args.iter().map(|a| a.ty.name()).collect();
            c.fail(format!("no function '{name}' for ({})", t.join(", ")))
        };
        let Some(Ty::Num(base, cols, rows)) = args.first().map(|a| a.ty.clone()) else {
            return no(self);
        };
        let float = base == Base::Float;
        let ty = args[0].ty.clone();
        let x = args[0].v.clone();
        let of = |v| Ok(Value { ty: ty.clone(), v });
        let scalar = |b, v| {
            Ok(Value {
                ty: Ty::vec(b, 1),
                v: vec![v],
            })
        };
        // all arguments of one kind, single numbers for vectors allowed
        // after the first
        let n = args.iter().map(|a| a.v.len()).max().unwrap_or(1);
        let alike = args.iter().all(|a| match a.ty {
            Ty::Num(b, c, _) => b == base && c == cols && (a.v.len() == n || a.v.len() == 1),
            _ => false,
        });
        match args.len() {
            1 if float && cols == 1 => {
                let k = |c: &mut Self, op, by: f32| {
                    let by = c.ir.float(by);
                    let v = c.scale(&x, by);
                    Value {
                        ty: ty.clone(),
                        v: v.iter().map(|v| c.ir.un(op, *v)).collect(),
                    }
                };
                let op = match name {
                    "sin" => Op::FSin,
                    "cos" => Op::FCos,
                    "asin" => Op::FAsin,
                    "acos" => Op::FAcos,
                    "atan" => Op::FAtan,
                    "exp2" => Op::FExp2,
                    "log2" => Op::FLog2,
                    "sqrt" => Op::FSqrt,
                    "inversesqrt" => Op::FInvSqrt,
                    "abs" => Op::FAbs,
                    "sign" => Op::FSign,
                    "floor" => Op::FFloor,
                    "fract" => Op::FFract,
                    "trunc" => Op::FTrunc,
                    "round" | "roundEven" => Op::FRound,
                    "dFdx" | "dFdxFine" => Op::Dx,
                    "dFdy" | "dFdyFine" => Op::Dy,
                    "radians" => {
                        let k = self.ir.float(std::f32::consts::PI / 180.0);
                        return of(self.scale(&x, k));
                    }
                    "degrees" => {
                        let k = self.ir.float(180.0 / std::f32::consts::PI);
                        return of(self.scale(&x, k));
                    }
                    "exp" => return Ok(k(self, Op::FExp2, std::f32::consts::LOG2_E)),
                    "log" => {
                        let l = self.each(Op::FLog2, &args[0]);
                        let k = self.ir.float(std::f32::consts::LN_2);
                        return of(self.scale(&l.v, k));
                    }
                    "tan" => {
                        let (s, c) = (self.each(Op::FSin, &args[0]), self.each(Op::FCos, &args[0]));
                        return self.binary("/", s, c);
                    }
                    "ceil" => {
                        let m = self.each(Op::FNeg, &args[0]);
                        let f = self.each(Op::FFloor, &m);
                        return Ok(self.each(Op::FNeg, &f));
                    }
                    "sinh" | "cosh" | "tanh" => {
                        let a = k(self, Op::FExp2, std::f32::consts::LOG2_E);
                        let b = k(self, Op::FExp2, -std::f32::consts::LOG2_E);
                        let half = self.ir.float(0.5);
                        let half = Value {
                            ty: FLOAT,
                            v: vec![half],
                        };
                        let s = self.binary("-", a.clone(), b.clone())?;
                        let c = self.binary("+", a, b)?;
                        return match name {
                            "sinh" => self.binary("*", s, half),
                            "cosh" => self.binary("*", c, half),
                            _ => self.binary("/", s, c),
                        };
                    }
                    "fwidth" => {
                        let mut v = Vec::new();
                        for a in &x {
                            let (dx, dy) = (self.ir.un(Op::Dx, *a), self.ir.un(Op::Dy, *a));
                            let (dx, dy) = (self.ir.un(Op::FAbs, dx), self.ir.un(Op::FAbs, dy));
                            v.push(self.ir.bin(Op::FAdd, dx, dy));
                        }
                        return of(v);
                    }
                    "isnan" | "isinf" => {
                        let v = x.iter().map(|a| {
                            if name == "isnan" {
                                return self.ir.bin(Op::FNe, *a, *a);
                            }
                            let inf = self.ir.float(f32::INFINITY);
                            let a = self.ir.un(Op::FAbs, *a);
                            self.ir.bin(Op::FEq, a, inf)
                        });
                        let v = v.collect();
                        return Ok(Value {
                            ty: Ty::vec(Base::Bool, n),
                            v,
                        });
                    }
                    "floatBitsToInt" => {
                        return Ok(Value {
                            ty: Ty::vec(Base::Int, n),
                            v: x,
                        })
                    }
                    "floatBitsToUint" => {
                        return Ok(Value {
                            ty: Ty::vec(Base::Uint, n),
                            v: x,
                        })
                    }
                    "length" => {
                        let d = self.dot(&x, &x);
                        return scalar(Base::Float, self.ir.un(Op::FSqrt, d));
                    }
                    "normalize" => {
                        let d = self.dot(&x, &x);
                        let k = self.ir.un(Op::FInvSqrt, d);
                        return of(self.scale(&x, k));
                    }
                    "packHalf2x16" if n == 2 => {
                        return scalar(Base::Uint, self.ir.bin(Op::PackHalf, x[0], x[1]));
                    }
                    _ => return no(self),
                };
                Ok(self.each(op, &args[0]))
            }
            1 if float => {
                let (c, r) = (cols as usize, rows as usize);
                match name {
                    "transpose" => {
                        let v = (0..c * r).map(|i| x[i % c * r + i / c]).collect();
                        Ok(Value {
                            ty: Ty::Num(base, rows, cols),
                            v,
                        })
                    }
                    "determinant" if c == r => {
                        let d = self.det(&x, c);
                        scalar(Base::Float, d)
                    }
                    "inverse" if c == r => {
                        let d = self.det(&x, c);
                        let one = self.ir.float(1.0);
                        let k = self.ir.bin(Op::FDiv, one, d);
                        let mut v = Vec::new();
                        for i in 0..c * c {
                            // the minor of the transposed place
                            let m = self.minor(&x, c, i % c, i / c);
                            let m = self.ir.bin(Op::FMul, m, k);
                            v.push(match (i / c + i % c) % 2 {
                                0 => m,
                                _ => self.ir.un(Op::FNeg, m),
                            });
                        }
                        of(v)
                    }
                    _ => no(self),
                }
            }
            1 => match name {
                "any" | "all" if base == Base::Bool => {
                    let op = if name == "any" { Op::Or } else { Op::And };
                    let mut v = x[0];
                    for b in &x[1..] {
                        v = self.ir.bin(op, v, *b);
                    }
                    scalar(Base::Bool, v)
                }
                "not" if base == Base::Bool => of(x.iter().map(|v| self.ir.not(*v)).collect()),
                "abs" if base == Base::Int => {
                    let m = self.unary("-", args[0].clone())?;
                    let zero = self.ir.constant(0);
                    let v = x.iter().zip(m.v).map(|(a, m)| {
                        let neg = self.ir.bin(Op::ILt, *a, zero);
                        self.ir.sel(neg, m, *a)
                    });
                    of(v.collect())
                }
                "sign" if base == Base::Int => {
                    let f = x.iter().map(|v| {
                        let f = self.ir.un(Op::I2F, *v);
                        let s = self.ir.un(Op::FSign, f);
                        self.ir.un(Op::F2I, s)
                    });
                    of(f.collect())
                }
                "intBitsToFloat" | "uintBitsToFloat" => Ok(Value {
                    ty: Ty::vec(Base::Float, n),
                    v: x,
                }),
                "unpackHalf2x16" if base == Base::Uint && n == 1 => {
                    let v = vec![
                        self.ir.un(Op::UnpackHalfLo, x[0]),
                        self.ir.un(Op::UnpackHalfHi, x[0]),
                    ];
                    Ok(Value {
                        ty: Ty::vec(Base::Float, 2),
                        v,
                    })
                }
                _ => no(self),
            },
            2 if name == "outerProduct" && float && cols == 1 => {
                let y = &args[1].v;
                let v = y.iter().flat_map(|k| self.scale(&x, *k)).collect();
                let ty = Ty::Num(Base::Float, y.len() as u8, rows);
                Ok(Value { ty, v })
            }
            2 if name == "refract" => no(self),
            2 if alike => {
                let y = args[1].v.clone();
                let wide = args
                    .iter()
                    .find(|a| a.v.len() == n)
                    .expect("one is")
                    .ty
                    .clone();
                let of = |v| Ok(Value { ty: wide, v });
                let unsigned = base == Base::Uint;
                let op = match name {
                    "min" | "max" if !float && base != Base::Bool => {
                        let lt = if unsigned { Op::ULt } else { Op::ILt };
                        let less = self.zip(lt, &x, &y, n, name == "max");
                        let at = |v: &[Val], i: usize| if v.len() == 1 { v[0] } else { v[i] };
                        let v = (0..n).map(|i| self.ir.sel(less[i], at(&x, i), at(&y, i)));
                        return of(v.collect());
                    }
                    "lessThan" | "lessThanEqual" | "greaterThan" | "greaterThanEqual" | "equal"
                    | "notEqual" => {
                        let op = match (name, base) {
                            ("equal", Base::Float) => Op::FEq,
                            ("notEqual", Base::Float) => Op::FNe,
                            ("equal", _) => Op::IEq,
                            ("notEqual", _) => Op::INe,
                            ("lessThan" | "greaterThan", Base::Float) => Op::FLt,
                            (_, Base::Float) => Op::FLe,
                            ("lessThan" | "greaterThan", Base::Uint) => Op::ULt,
                            ("lessThan" | "greaterThan", _) => Op::ILt,
                            (_, Base::Uint) => Op::ULe,
                            _ => Op::ILe,
                        };
                        let v = self.zip(op, &x, &y, n, name.starts_with("greater"));
                        return Ok(Value {
                            ty: Ty::vec(Base::Bool, n),
                            v,
                        });
                    }
                    _ if !float => return no(self),
                    "matrixCompMult" => Op::FMul,
                    "atan" => Op::FAtan2,
                    "pow" => Op::FPow,
                    "mod" => Op::FMod,
                    "min" => Op::FMin,
                    "max" => Op::FMax,
                    "step" => {
                        let t = self.zip(Op::FLe, &x, &y, n, false);
                        let one = self.ir.float(1.0);
                        return of(t.iter().map(|t| self.ir.bin(Op::And, *t, one)).collect());
                    }
                    "dot" => {
                        let d = self.dot(&x, &y);
                        return scalar(Base::Float, d);
                    }
                    "distance" => {
                        let d = self.zip(Op::FSub, &x, &y, n, false);
                        let d = self.dot(&d, &d);
                        return scalar(Base::Float, self.ir.un(Op::FSqrt, d));
                    }
                    "cross" if n == 3 => {
                        let v = [(1, 2), (2, 0), (0, 1)].map(|(i, j)| {
                            let a = self.ir.bin(Op::FMul, x[i], y[j]);
                            let b = self.ir.bin(Op::FMul, x[j], y[i]);
                            self.ir.bin(Op::FSub, a, b)
                        });
                        return of(v.to_vec());
                    }
                    "reflect" => {
                        let d = self.dot(&y, &x);
                        let d = self.ir.bin(Op::FAdd, d, d);
                        let s = self.scale(&y, d);
                        return of(self.zip(Op::FSub, &x, &s, n, false));
                    }
                    _ => return no(self),
                };
                of(self.zip(op, &x, &y, n, false))
            }
            3 if name == "mix" && matches!(args[2].ty, Ty::Num(Base::Bool, ..)) => {
                let (y, t) = (&args[1].v, &args[2].v);
                if args[1].ty != ty || t.len() != x.len() {
                    return no(self);
                }
                let v = (0..n).map(|i| self.ir.sel(t[i], y[i], x[i]));
                of(v.collect())
            }
            3 if alike => {
                let wide = args
                    .iter()
                    .find(|a| a.v.len() == n)
                    .expect("one is")
                    .ty
                    .clone();
                let (y, z) = (args[1].v.clone(), args[2].v.clone());
                let of = |v| {
                    Ok(Value {
                        ty: wide.clone(),
                        v,
                    })
                };
                match name {
                    "clamp" => {
                        let low = self.builtin("max", args[..2].to_vec())?;
                        self.builtin("min", vec![low, args[2].clone()])
                    }
                    _ if !float => no(self),
                    "mix" => {
                        let d = self.zip(Op::FSub, &y, &x, n, false);
                        let p = self.zip(Op::FMul, &d, &z, n, false);
                        of(self.zip(Op::FAdd, &p, &x, n, false))
                    }
                    "smoothstep" => {
                        let a = self.zip(Op::FSub, &z, &x, n, false);
                        let b = self.zip(Op::FSub, &y, &x, n, false);
                        let (zero, one) = (self.ir.constant(0), self.ir.float(1.0));
                        let (two, three) = (self.ir.float(2.0), self.ir.float(3.0));
                        let mut v = Vec::new();
                        for (a, b) in a.iter().zip(&b) {
                            let t = self.ir.bin(Op::FDiv, *a, *b);
                            let t = self.ir.bin(Op::FMax, t, zero);
                            let t = self.ir.bin(Op::FMin, t, one);
                            let k = self.ir.bin(Op::FMul, two, t);
                            let k = self.ir.bin(Op::FSub, three, k);
                            let q = self.ir.bin(Op::FMul, t, t);
                            v.push(self.ir.bin(Op::FMul, q, k));
                        }
                        of(v)
                    }
                    "faceforward" => {
                        let d = self.dot(&y, &z);
                        let zero = self.ir.constant(0);
                        let front = self.ir.bin(Op::FLt, d, zero);
                        let v = x.iter().map(|x| {
                            let m = self.ir.un(Op::FNeg, *x);
                            self.ir.sel(front, *x, m)
                        });
                        of(v.collect())
                    }
                    "refract" => {
                        // k = 1 - eta² (1 - (n·i)²)
                        let (eta, one) = (z[0], self.ir.float(1.0));
                        let d = self.dot(&y, &x);
                        let q = self.ir.bin(Op::FMul, d, d);
                        let q = self.ir.bin(Op::FSub, one, q);
                        let e = self.ir.bin(Op::FMul, eta, eta);
                        let q = self.ir.bin(Op::FMul, e, q);
                        let k = self.ir.bin(Op::FSub, one, q);
                        let zero = self.ir.constant(0);
                        let none = self.ir.bin(Op::FLt, k, zero);
                        let root = self.ir.un(Op::FSqrt, k);
                        let m = self.ir.bin(Op::FMul, eta, d);
                        let m = self.ir.bin(Op::FAdd, m, root);
                        let mut v = Vec::new();
                        for (i, n) in x.iter().zip(&y) {
                            let a = self.ir.bin(Op::FMul, eta, *i);
                            let b = self.ir.bin(Op::FMul, m, *n);
                            let r = self.ir.bin(Op::FSub, a, b);
                            v.push(self.ir.sel(none, zero, r));
                        }
                        of(v)
                    }
                    _ => no(self),
                }
            }
            _ => no(self),
        }
    }

    /// `texture2D`, `textureLodOffset` and the rest: the name says what
    /// the arguments are.
    fn texture(&mut self, name: &str, mut args: Vec<Value>) -> Res<Value> {
        let bad = format!("wrong arguments for '{name}'");
        let Some(Ty::Sampler(kind)) = args.first().map(|a| a.ty.clone()) else {
            return self.fail(bad);
        };
        let sampler = args.remove(0).v[0];
        let has = |w: &str| name.contains(w);
        let pick = if has("Size") {
            Pick::Size
        } else if has("texel") {
            Pick::Fetch
        } else if has("Lod") {
            Pick::Level
        } else if has("Grad") {
            Pick::Slopes
        } else {
            Pick::Near
        };
        let zero = self.ir.constant(0);
        let sides = if kind.shape == Shape::D2 { 2 } else { 3 };
        let mut place = [zero; 4];
        let mut rest = args.into_iter();
        if pick != Pick::Size {
            let Some(p) = rest.next() else {
                return self.fail(bad);
            };
            let mut p = p.v;
            if has("Proj") {
                if p.len() < 3 {
                    return self.fail(bad);
                }
                let w = *p.last().expect("three at least");
                p.truncate(if p.len() == 4 { 3 } else { 2 });
                p = p.iter().map(|v| self.ir.bin(Op::FDiv, *v, w)).collect();
            }
            if p.len() < sides {
                return self.fail(bad);
            }
            place[..sides].copy_from_slice(&p[..sides]);
            if kind.shadow {
                place[3] = match (p.get(sides), kind.shape) {
                    (Some(r), _) => *r,
                    _ => return self.fail(bad),
                };
            }
        }
        let mut more = Vec::new();
        match pick {
            Pick::Level | Pick::Fetch | Pick::Size => match rest.next() {
                Some(l) if l.v.len() == 1 => more.push(l.v[0]),
                _ => return self.fail(bad),
            },
            Pick::Slopes => {
                for _ in 0..2 {
                    match rest.next() {
                        Some(d) if d.v.len() >= 2 => {
                            more.extend(&d.v[..2]);
                            more.push(d.v.get(2).copied().unwrap_or(zero));
                        }
                        _ => return self.fail(bad),
                    }
                }
            }
            Pick::Near => {}
        }
        let mut offset = [0i8; 3];
        if has("Offset") {
            let Some(o) = rest.next() else {
                return self.fail(bad);
            };
            for (to, v) in offset.iter_mut().zip(&o.v) {
                match self.ir.known(*v) {
                    Some(k) => *to = (k as i32).clamp(-8, 7) as i8,
                    None => return self.fail("an offset must be a constant"),
                }
            }
        }
        if pick == Pick::Near {
            // only fragment shaders have neighbours, and a bias
            let bias = rest.next().map_or(zero, |b| b.v[0]);
            more.push(bias);
        }
        if rest.next().is_some() {
            return self.fail(bad);
        }
        let pick = match (pick, self.stage) {
            (Pick::Near, Stage::Vertex) => Pick::Level,
            (p, _) => p,
        };
        let mut all = place.to_vec();
        all.extend(more);
        // a sampler chosen by an index that varies: read each
        let which: Vec<u32> = match self.ir.known(sampler) {
            Some(k) => vec![k],
            None => {
                let mut u: Vec<u32> = self.used.iter().copied().collect();
                u.sort_unstable();
                u.truncate(4096);
                u.retain(|s| self.is_sampler(*s, kind));
                u
            }
        };
        let mut out: Option<[Val; 4]> = None;
        for s in which {
            let call = TexCall {
                sampler: s,
                kind,
                pick,
                offset,
                args: Vec::new(),
                out: [0; 4],
            };
            let got = self.ir.texture(call, all.clone());
            out = Some(match out {
                None => got,
                Some(old) => {
                    let k = self.ir.constant(s);
                    let hit = self.ir.bin(Op::IEq, sampler, k);
                    let mut i = 0;
                    got.map(|g| {
                        i += 1;
                        self.ir.sel(hit, g, old[i - 1])
                    })
                }
            });
        }
        let out = out.unwrap_or([zero; 4]);
        let (ty, n) = match (pick, kind.shadow) {
            (Pick::Size, _) => {
                let n = if matches!(kind.shape, Shape::D3 | Shape::Array) {
                    3
                } else {
                    2
                };
                (Ty::vec(Base::Int, n), n)
            }
            (_, true) => (FLOAT, 1),
            _ => (Ty::vec(kind.base, 4), 4),
        };
        Ok(Value {
            ty,
            v: out[..n].to_vec(),
        })
    }
}
