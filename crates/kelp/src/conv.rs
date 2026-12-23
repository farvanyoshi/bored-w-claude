//! Abstract operations: type conversions and the generic operators.

use crate::bigint::BigInt;
use crate::bytecode::Op;
use crate::numfmt;
use crate::object::*;
use crate::value::*;
use crate::vm::{ErrKind, JsResult, Vm};
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hint {
    Default,
    Number,
    String,
}

pub fn f64_to_int32(n: f64) -> i32 {
    let i = n as i32;
    if i as f64 == n {
        return i;
    }
    if !n.is_finite() {
        return 0;
    }
    let m = n.trunc().rem_euclid(4294967296.0);
    (if m >= 2147483648.0 {
        m - 4294967296.0
    } else {
        m
    }) as i32
}

impl Vm {
    pub fn type_of(&self, v: &Value) -> &'static str {
        match v {
            Value::Obj(o) if self.heap.get(*o).is_callable() => "function",
            _ => v.type_name(),
        }
    }

    pub fn to_primitive(&mut self, v: &Value, hint: Hint) -> JsResult {
        let Value::Obj(o) = v else {
            return Ok(v.clone());
        };
        let o = *o;
        let tpk = PropKey::Sym(self.sym.to_primitive.clone());
        let tp = self.get_prop(o, &tpk, v)?;
        if !tp.is_nullish() {
            if !self.is_callable(&tp) {
                return self.type_error("Symbol.toPrimitive is not a function");
            }
            let h = match hint {
                Hint::Default => "default",
                Hint::Number => "number",
                Hint::String => "string",
            };
            let r = self.call(&tp, v.clone(), &[Value::str(h)])?;
            if let Value::Obj(_) = r {
                return self.type_error("Cannot convert object to primitive value");
            }
            return Ok(r);
        }
        let order = if hint == Hint::String {
            [self.names.to_string.clone(), self.names.value_of.clone()]
        } else {
            [self.names.value_of.clone(), self.names.to_string.clone()]
        };
        for k in order {
            let f = self.get_prop(o, &k, v)?;
            if self.is_callable(&f) {
                let r = self.call(&f, v.clone(), &[])?;
                if !matches!(r, Value::Obj(_)) {
                    return Ok(r);
                }
            }
        }
        self.type_error("Cannot convert object to primitive value")
    }

    pub fn to_number(&mut self, v: &Value) -> Result<f64, Value> {
        Ok(match v {
            Value::Undefined | Value::Empty => f64::NAN,
            Value::Null => 0.0,
            Value::Bool(b) => *b as u8 as f64,
            Value::Num(n) => *n,
            Value::Str(s) => numfmt::string_to_number(&s.to_rust()),
            Value::Sym(_) => return self.type_error("Cannot convert a Symbol value to a number"),
            Value::BigInt(_) => {
                return self.type_error("Cannot convert a BigInt value to a number")
            }
            Value::Obj(_) => {
                let p = self.to_primitive(v, Hint::Number)?;
                return self.to_number(&p);
            }
        })
    }

    pub fn to_string(&mut self, v: &Value) -> Result<JsStr, Value> {
        Ok(match v {
            Value::Undefined | Value::Empty => JsStr::new("undefined"),
            Value::Null => JsStr::new("null"),
            Value::Bool(b) => JsStr::new(if *b { "true" } else { "false" }),
            Value::Num(n) => JsStr::new(&numfmt::to_js_string(*n)),
            Value::Str(s) => s.clone(),
            Value::Sym(_) => return self.type_error("Cannot convert a Symbol value to a string"),
            Value::BigInt(b) => JsStr::new(&b.to_string_radix(10)),
            Value::Obj(_) => {
                let p = self.to_primitive(v, Hint::String)?;
                return self.to_string(&p);
            }
        })
    }

    /// ToString for display (never throws; symbols allowed).
    pub fn display(&mut self, v: &Value) -> String {
        match v {
            Value::Sym(s) => format!(
                "Symbol({})",
                s.desc().map(|d| d.to_rust()).unwrap_or_default()
            ),
            _ => self
                .to_string(v)
                .map(|s| s.to_rust())
                .unwrap_or_else(|_| self.describe(v)),
        }
    }

    pub fn to_object(&mut self, v: &Value) -> Result<ObjRef, Value> {
        let (proto, kind) = match v {
            Value::Obj(o) => return Ok(*o),
            Value::Undefined | Value::Null | Value::Empty => {
                return self.type_error("Cannot convert undefined or null to object")
            }
            Value::Bool(b) => (self.realm.boolean_proto, Kind::Boolean(*b)),
            Value::Num(n) => (self.realm.number_proto, Kind::Number(*n)),
            Value::Str(s) => (self.realm.string_proto, Kind::String(s.clone())),
            Value::Sym(s) => (self.realm.symbol_proto, Kind::Symbol(s.clone())),
            Value::BigInt(b) => (self.realm.bigint_proto, Kind::BigInt(b.clone())),
        };
        Ok(self.heap.alloc(Object::new(Some(proto), kind)))
    }

    pub fn to_property_key(&mut self, v: &Value) -> Result<PropKey, Value> {
        match v {
            Value::Str(s) => Ok(PropKey::Str(s.clone())),
            Value::Sym(s) => Ok(PropKey::Sym(s.clone())),
            Value::Num(n) => {
                if *n >= 0.0 && n.fract() == 0.0 && *n < 4294967295.0 {
                    Ok(PropKey::index(*n as u32))
                } else {
                    Ok(PropKey::Str(JsStr::new(&numfmt::to_js_string(*n))))
                }
            }
            Value::Obj(_) => {
                let p = self.to_primitive(v, Hint::String)?;
                self.to_property_key(&p)
            }
            _ => Ok(PropKey::Str(self.to_string(v)?)),
        }
    }

    pub fn to_int32(&mut self, v: &Value) -> Result<i32, Value> {
        let n = match v {
            Value::Num(n) => *n,
            _ => self.to_number(v)?,
        };
        Ok(f64_to_int32(n))
    }

    pub fn to_uint32(&mut self, v: &Value) -> Result<u32, Value> {
        Ok(self.to_int32(v)? as u32)
    }

    /// ToIntegerOrInfinity.
    pub fn to_integer(&mut self, v: &Value) -> Result<f64, Value> {
        let n = self.to_number(v)?;
        Ok(if n.is_nan() {
            0.0
        } else if n.is_infinite() {
            n
        } else {
            n.trunc() + 0.0
        })
    }

    pub fn to_length(&mut self, v: &Value) -> Result<f64, Value> {
        let n = self.to_integer(v)?;
        Ok(n.clamp(0.0, 9007199254740991.0))
    }

    /// Relative index argument (`slice`, `at`, …) clamped to [0, len].
    pub fn relative_index(
        &mut self,
        v: &Value,
        len: usize,
        default: usize,
    ) -> Result<usize, Value> {
        if v.is_undefined() {
            return Ok(default);
        }
        let n = self.to_integer(v)?;
        let len = len as f64;
        Ok(if n < 0.0 {
            (len + n).max(0.0)
        } else {
            n.min(len)
        } as usize)
    }

    /// The `+` operator.
    pub fn add(&mut self, a: Value, b: Value) -> JsResult {
        let pa = self.to_primitive(&a, Hint::Default)?;
        let pb = self.to_primitive(&b, Hint::Default)?;
        if matches!(pa, Value::Str(_)) || matches!(pb, Value::Str(_)) {
            let x = self.to_string(&pa)?;
            let y = self.to_string(&pb)?;
            return self.concat_strings(&x, &y);
        }
        let x = self.to_numeric(&pa)?;
        let y = self.to_numeric(&pb)?;
        self.numeric_op(Op::Add, x, y)
    }

    /// ToNumeric: a Number or a BigInt.
    pub fn to_numeric(&mut self, v: &Value) -> JsResult {
        let p = match v {
            Value::Num(_) | Value::BigInt(_) => return Ok(v.clone()),
            Value::Obj(_) => self.to_primitive(v, Hint::Number)?,
            _ => v.clone(),
        };
        match p {
            Value::BigInt(_) => Ok(p),
            p => Ok(Value::Num(self.to_number(&p)?)),
        }
    }

    /// ToBigInt.
    pub fn to_bigint(&mut self, v: &Value) -> Result<Rc<BigInt>, Value> {
        let p = self.to_primitive(v, Hint::Number)?;
        match p {
            Value::BigInt(b) => Ok(b),
            Value::Bool(b) => Ok(Rc::new(BigInt::from_u64(b as u64))),
            Value::Str(s) => match BigInt::parse_js_checked(&s.to_rust()) {
                Ok(b) => Ok(Rc::new(b)),
                Err(crate::bigint::ParseError::TooBig) => self.bigint_too_big(),
                Err(_) => self.throw(
                    ErrKind::Syntax,
                    format!("Cannot convert {} to a BigInt", s.to_rust()),
                ),
            },
            Value::Num(n) => self.type_error(format!(
                "Cannot convert {} to a BigInt",
                numfmt::to_js_string(n)
            )),
            Value::Sym(_) => self.type_error("Cannot convert a Symbol value to a BigInt"),
            _ => {
                let d = self.describe(&p);
                self.type_error(format!("Cannot convert {d} to a BigInt"))
            }
        }
    }

    /// `RangeError: Maximum BigInt size exceeded`.
    pub fn bigint_too_big<T>(&mut self) -> Result<T, Value> {
        self.throw(ErrKind::Range, "Maximum BigInt size exceeded")
    }

    /// A binary arithmetic, bitwise or shift operator on two values that
    /// are already numeric (Number or BigInt).
    pub fn numeric_op(&mut self, op: Op, a: Value, b: Value) -> JsResult {
        match (&a, &b) {
            (Value::Num(x), Value::Num(y)) => {
                let (x, y) = (*x, *y);
                let i = |n: f64| f64_to_int32(n);
                Ok(Value::Num(match op {
                    Op::Add => x + y,
                    Op::Sub => x - y,
                    Op::Mul => x * y,
                    Op::Div => x / y,
                    Op::Mod => crate::vm::js_mod(x, y),
                    Op::Exp => crate::vm::js_pow(x, y),
                    Op::BitAnd => (i(x) & i(y)) as f64,
                    Op::BitOr => (i(x) | i(y)) as f64,
                    Op::BitXor => (i(x) ^ i(y)) as f64,
                    Op::Shl => i(x).wrapping_shl(i(y) as u32 & 31) as f64,
                    Op::Shr => (i(x) >> (i(y) as u32 & 31)) as f64,
                    Op::UShr => ((i(x) as u32) >> (i(y) as u32 & 31)) as f64,
                    _ => unreachable!("kelp: not a numeric operator"),
                }))
            }
            (Value::BigInt(x), Value::BigInt(y)) => {
                let r = match op {
                    Op::Add => x.add(y),
                    Op::Sub => x.sub(y),
                    Op::Mul => x.mul(y),
                    Op::Div | Op::Mod => {
                        if y.is_zero() {
                            return self.throw(ErrKind::Range, "Division by zero");
                        }
                        let (q, r) = x.div_rem(y).unwrap_or_default();
                        Some(if op == Op::Div { q } else { r })
                    }
                    Op::Exp => {
                        if y.is_negative() {
                            return self.throw(ErrKind::Range, "Exponent must be non-negative");
                        }
                        x.pow(y)
                    }
                    Op::BitAnd => Some(x.and(y)),
                    Op::BitOr => Some(x.or(y)),
                    Op::BitXor => Some(x.xor(y)),
                    Op::Shl | Op::Shr => {
                        let left = op == Op::Shl;
                        match y.to_i64() {
                            Some(n) => {
                                let n = if left { n } else { n.saturating_neg() };
                                x.shl(n)
                            }
                            // a count past 2^63: everything shifts out, or
                            // the result is far too big
                            None if y.is_negative() == left => Some(if x.is_negative() {
                                BigInt::from_i64(-1)
                            } else {
                                BigInt::zero()
                            }),
                            None if x.is_zero() => Some(BigInt::zero()),
                            None => None,
                        }
                    }
                    Op::UShr => {
                        return self
                            .type_error("BigInts have no unsigned right shift, use >> instead")
                    }
                    _ => unreachable!("kelp: not a numeric operator"),
                };
                match r {
                    Some(r) => Ok(Value::from(r)),
                    None => self.bigint_too_big(),
                }
            }
            _ => self.type_error("Cannot mix BigInt and other types, use explicit conversions"),
        }
    }

    /// A binary numeric operator on any two values: ToNumeric on each,
    /// left first, then [`Vm::numeric_op`].
    pub fn binary_numeric(&mut self, op: Op, a: Value, b: Value) -> JsResult {
        let x = self.to_numeric(&a)?;
        let y = self.to_numeric(&b)?;
        self.numeric_op(op, x, y)
    }

    /// IsLooselyEqual (`==`).
    pub fn loose_eq(&mut self, a: &Value, b: &Value) -> Result<bool, Value> {
        use Value::*;
        Ok(match (a, b) {
            (Undefined | Null | Empty, Undefined | Null | Empty) => true,
            (Undefined | Null | Empty, _) | (_, Undefined | Null | Empty) => false,
            (Num(x), Num(y)) => x == y,
            (Str(x), Str(y)) => x == y,
            (Bool(x), Bool(y)) => x == y,
            (Sym(x), Sym(y)) => x == y,
            (Obj(x), Obj(y)) => x == y,
            (BigInt(x), BigInt(y)) => x == y,
            (BigInt(x), Num(y)) | (Num(y), BigInt(x)) => {
                x.cmp_f64(*y) == Some(std::cmp::Ordering::Equal)
            }
            (BigInt(x), Str(s)) | (Str(s), BigInt(x)) => {
                crate::bigint::BigInt::parse_js(&s.to_rust()).as_ref() == Some(&**x)
            }
            (Num(x), Str(_)) => *x == self.to_number(b)?,
            (Str(_), Num(y)) => self.to_number(a)? == *y,
            (Bool(_), _) => {
                let n = Num(self.to_number(a)?);
                return self.loose_eq(&n, b);
            }
            (_, Bool(_)) => {
                let n = Num(self.to_number(b)?);
                return self.loose_eq(a, &n);
            }
            (Num(_) | Str(_) | Sym(_) | BigInt(_), Obj(_)) => {
                let p = self.to_primitive(b, crate::conv::Hint::Default)?;
                return self.loose_eq(a, &p);
            }
            (Obj(_), Num(_) | Str(_) | Sym(_) | BigInt(_)) => {
                let p = self.to_primitive(a, crate::conv::Hint::Default)?;
                return self.loose_eq(&p, b);
            }
            _ => false,
        })
    }

    /// IsLessThan: Some(a < b), or None when either side is NaN.
    pub fn less_than(
        &mut self,
        a: Value,
        b: Value,
        left_first: bool,
    ) -> Result<Option<bool>, Value> {
        let (pa, pb) = if left_first {
            let x = self.to_primitive(&a, Hint::Number)?;
            let y = self.to_primitive(&b, Hint::Number)?;
            (x, y)
        } else {
            let y = self.to_primitive(&b, Hint::Number)?;
            let x = self.to_primitive(&a, Hint::Number)?;
            (x, y)
        };
        use std::cmp::Ordering::Less;
        match (&pa, &pb) {
            (Value::Str(x), Value::Str(y)) => return Ok(Some(x.units() < y.units())),
            (Value::BigInt(x), Value::Str(y)) => {
                return Ok(BigInt::parse_js(&y.to_rust()).map(|y| **x < y))
            }
            (Value::Str(x), Value::BigInt(y)) => {
                return Ok(BigInt::parse_js(&x.to_rust()).map(|x| x < **y))
            }
            _ => {}
        }
        let x = self.to_numeric(&pa)?;
        let y = self.to_numeric(&pb)?;
        Ok(match (&x, &y) {
            (Value::BigInt(x), Value::BigInt(y)) => Some(x < y),
            (Value::BigInt(x), Value::Num(y)) => x.cmp_f64(*y).map(|o| o == Less),
            (Value::Num(x), Value::BigInt(y)) => y.cmp_f64(*x).map(|o| o == Less.reverse()),
            (Value::Num(x), Value::Num(y)) => {
                if x.is_nan() || y.is_nan() {
                    None
                } else {
                    Some(x < y)
                }
            }
            _ => None,
        })
    }

    pub fn instance_of(&mut self, v: &Value, c: &Value) -> Result<bool, Value> {
        let Value::Obj(_) = c else {
            return self.type_error("Right-hand side of 'instanceof' is not an object");
        };
        let hk = PropKey::Sym(self.sym.has_instance.clone());
        let hi = self.get(c, &hk)?;
        if !hi.is_nullish() {
            let r = self.call(&hi, c.clone(), std::slice::from_ref(v))?;
            return Ok(crate::vm::truthy(&r));
        }
        if !self.is_callable(c) {
            return self.type_error("Right-hand side of 'instanceof' is not callable");
        }
        self.ordinary_has_instance(c, v)
    }

    pub fn ordinary_has_instance(&mut self, c: &Value, v: &Value) -> Result<bool, Value> {
        let Value::Obj(co) = c else { return Ok(false) };
        if let Kind::Bound(b) = &self.heap.get(*co).kind {
            let t = Value::Obj(b.target);
            return self.instance_of(v, &t);
        }
        let Value::Obj(o) = v else { return Ok(false) };
        let pk = self.names.prototype.clone();
        let proto = self.get(c, &pk)?;
        let Value::Obj(p) = proto else {
            return self.type_error("Function has non-object prototype in instanceof check");
        };
        let mut cur = self.get_prototype_of(*o)?;
        let mut depth = 0;
        while let Some(x) = cur {
            if x == p {
                return Ok(true);
            }
            cur = self.get_prototype_of(x)?;
            depth += 1;
            if depth > 10_000 {
                break;
            }
        }
        Ok(false)
    }

    /// Strings of values for error messages and console output.
    pub fn inspect(&mut self, v: &Value, depth: usize) -> String {
        match v {
            Value::Str(s) => {
                if depth == 0 {
                    s.to_rust()
                } else {
                    format!("'{}'", s.to_rust())
                }
            }
            Value::Obj(o) => {
                let o = *o;
                // a proxy is shown as its target; no trap runs
                if let Kind::Proxy(p) = &self.heap.get(o).kind {
                    // a chain of 100k nested proxies must not overflow the stack
                    if !crate::stack::ok() {
                        return "[Proxy]".into();
                    }
                    return match p.target {
                        Some(t) => self.inspect(&Value::Obj(t), depth),
                        None => "<Revoked Proxy>".into(),
                    };
                }
                if depth > 2 {
                    return match &self.heap.get(o).kind {
                        Kind::Array(_) => "[Array]".into(),
                        _ => "[Object]".into(),
                    };
                }
                match &self.heap.get(o).kind {
                    Kind::Array(el) => {
                        let items: Vec<Value> = el.iter().take(100).cloned().collect();
                        let n = el.len();
                        let mut parts: Vec<String> = items
                            .iter()
                            .map(|x| {
                                if let Value::Empty = x {
                                    "<empty>".to_string()
                                } else {
                                    self.inspect(x, depth + 1)
                                }
                            })
                            .collect();
                        if n > 100 {
                            parts.push(format!("... {} more items", n - 100));
                        }
                        format!("[ {} ]", parts.join(", ")).replace("[  ]", "[]")
                    }
                    Kind::Closure(c) => {
                        let n = c.code.name.to_rust();
                        if matches!(
                            c.code.kind,
                            crate::ast::FnKind::ClassCtor | crate::ast::FnKind::DerivedCtor
                        ) {
                            format!("[class {n}]")
                        } else if n.is_empty() {
                            "[Function (anonymous)]".into()
                        } else {
                            format!("[Function: {n}]")
                        }
                    }
                    Kind::Native(_) | Kind::Bound(_) => {
                        let n = self
                            .get(v, &self.names.name.clone())
                            .ok()
                            .map(|n| self.display(&n))
                            .unwrap_or_default();
                        format!("[Function: {n}]")
                    }
                    Kind::Error => {
                        let sk = self.names.stack.clone();
                        match self.get(v, &sk) {
                            Ok(Value::Str(s)) => s.to_rust(),
                            _ => self.display(v),
                        }
                    }
                    Kind::Date(t) => {
                        if t.is_nan() {
                            "Invalid Date".into()
                        } else {
                            crate::builtins::date::iso_string(*t)
                        }
                    }
                    Kind::Map(m) | Kind::Set(m) => {
                        let is_map = matches!(self.heap.get(o).kind, Kind::Map(_));
                        let entries: Vec<(Value, Value)> =
                            m.entries.iter().flatten().cloned().collect();
                        let n = entries.len();
                        if depth > 2 {
                            return format!("[{}]", if is_map { "Map" } else { "Set" });
                        }
                        let parts: Vec<String> = entries
                            .iter()
                            .take(100)
                            .map(|(k, val)| {
                                if is_map {
                                    format!(
                                        "{} => {}",
                                        self.inspect(k, depth + 1),
                                        self.inspect(val, depth + 1)
                                    )
                                } else {
                                    self.inspect(k, depth + 1)
                                }
                            })
                            .collect();
                        let name = if is_map { "Map" } else { "Set" };
                        if parts.is_empty() {
                            format!("{name}(0) {{}}")
                        } else {
                            format!("{name}({n}) {{ {} }}", parts.join(", "))
                        }
                    }
                    Kind::TypedArray(t) => {
                        let (name, n) = (t.kind.name(), self.ta_len(t).unwrap_or(0));
                        let parts: Vec<String> = (0..n.min(100))
                            .map(|i| match self.ta_read(o, i) {
                                Some(Value::BigInt(b)) => format!("{}n", b.to_string_radix(10)),
                                Some(Value::Num(n)) => crate::numfmt::to_js_string(n),
                                _ => String::new(),
                            })
                            .collect();
                        let more = if n > 100 {
                            format!(", ... {} more items", n - 100)
                        } else {
                            String::new()
                        };
                        if parts.is_empty() {
                            format!("{name}(0) []")
                        } else {
                            format!("{name}({n}) [ {}{more} ]", parts.join(", "))
                        }
                    }
                    Kind::ArrayBuffer(b) => {
                        format!("ArrayBuffer {{ byteLength: {} }}", b.data.len())
                    }
                    Kind::Boolean(_)
                    | Kind::Number(_)
                    | Kind::String(_)
                    | Kind::RegExp(_)
                    | Kind::Symbol(_) => self.display(v),
                    Kind::Promise(p) => {
                        let st = match p.state {
                            PromiseState::Pending => "<pending>".to_string(),
                            PromiseState::Fulfilled => {
                                let pv = p.value.clone();
                                self.inspect(&pv, depth + 1)
                            }
                            PromiseState::Rejected => {
                                let pv = p.value.clone();
                                format!("<rejected> {}", self.inspect(&pv, depth + 1))
                            }
                        };
                        format!("Promise {{ {st} }}")
                    }
                    _ => {
                        let keys = self.ordinary_own_keys(o);
                        let mut parts = Vec::new();
                        for k in keys.into_iter().take(50) {
                            let Some(p) = self.get_own(o, &k) else {
                                continue;
                            };
                            if !p.enumerable() {
                                continue;
                            }
                            let ks = match &k {
                                PropKey::Str(s) => {
                                    let r = s.to_rust();
                                    if r.chars()
                                        .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
                                        && !r.is_empty()
                                    {
                                        r
                                    } else {
                                        format!("'{r}'")
                                    }
                                }
                                PropKey::Sym(s) => {
                                    format!("[{}]", Value::Sym(s.clone()).type_name())
                                }
                            };
                            let uninit = match (&self.heap.get(o).kind, &k) {
                                (Kind::Namespace(m), PropKey::Str(name)) => {
                                    let m = *m;
                                    matches!(self.namespace_value(m, name), Some(Value::Empty))
                                }
                                _ => false,
                            };
                            let vs = match p.slot {
                                _ if uninit => "<uninitialized>".into(),
                                Slot::Data(x) => self.inspect(&x, depth + 1),
                                Slot::Accessor(..) => "[Getter/Setter]".into(),
                            };
                            parts.push(format!("{ks}: {vs}"));
                        }
                        if parts.is_empty() {
                            "{}".into()
                        } else {
                            format!("{{ {} }}", parts.join(", "))
                        }
                    }
                }
            }
            Value::Sym(_) => self.display(v),
            Value::BigInt(b) => format!("{}n", b.to_string_radix(10)),
            other => self.display(other),
        }
    }
}
