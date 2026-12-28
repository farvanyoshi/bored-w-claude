//! Number and Boolean.

use crate::numfmt;
use crate::object::*;
use crate::value::*;
use crate::vm::{truthy, Call, ErrKind, JsResult, Vm};

fn number_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    let n = if c.args.is_empty() {
        0.0
    } else {
        match vm.to_numeric(&c.args[0])? {
            Value::BigInt(b) => b.to_f64(),
            n => n.as_num().unwrap_or(f64::NAN),
        }
    };
    match c.new_target {
        None => Ok(Value::Num(n)),
        Some(nt) => {
            let np = vm.realm.number_proto;
            let p = vm.proto_from_ctor(nt, np)?;
            Ok(Value::Obj(vm.alloc(Object::new(Some(p), Kind::Number(n)))))
        }
    }
}

fn this_num(vm: &mut Vm, c: &Call, name: &str) -> Result<f64, Value> {
    match &c.this {
        Value::Num(n) => Ok(*n),
        Value::Obj(o) => match &vm.heap.get(*o).kind {
            Kind::Number(n) => Ok(*n),
            _ => vm.type_error(format!(
                "Number.prototype.{name} requires that 'this' be a Number"
            )),
        },
        _ => vm.type_error(format!(
            "Number.prototype.{name} requires that 'this' be a Number"
        )),
    }
}

fn to_string(vm: &mut Vm, c: &Call) -> JsResult {
    let n = this_num(vm, c, "toString")?;
    let radix = if c.arg(0).is_undefined() {
        10.0
    } else {
        vm.to_integer(&c.arg(0))?
    };
    if !(2.0..=36.0).contains(&radix) {
        return vm.throw(ErrKind::Range, "toString() radix must be between 2 and 36");
    }
    Ok(Value::str(&numfmt::to_radix_string(n, radix as u32)))
}

fn to_locale_string(vm: &mut Vm, c: &Call) -> JsResult {
    let n = this_num(vm, c, "toLocaleString")?;
    if !c.arg(0).is_undefined() || !c.arg(1).is_undefined() {
        let args = [Value::Num(n), c.arg(0), c.arg(1)];
        return super::intl::delegate(vm, "number", &args);
    }
    if !n.is_finite() {
        return Ok(Value::str(&numfmt::to_js_string(n)));
    }
    // en-US: grouping, up to 3 fraction digits
    let s = numfmt::to_fixed(n.abs(), 3);
    if s.contains(['e', 'E']) {
        return Ok(Value::str(&if n < 0.0 { format!("-{s}") } else { s }));
    }
    let (int, frac) = s.split_once('.').unwrap_or((&s, ""));
    let frac = frac.trim_end_matches('0');
    let mut g = String::new();
    for (i, ch) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            g.push(',');
        }
        g.push(ch);
    }
    let mut out = if n < 0.0 { format!("-{g}") } else { g };
    if !frac.is_empty() {
        out.push('.');
        out.push_str(frac);
    }
    Ok(Value::str(&out))
}

fn value_of(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Num(this_num(vm, c, "valueOf")?))
}

fn to_fixed(vm: &mut Vm, c: &Call) -> JsResult {
    let n = this_num(vm, c, "toFixed")?;
    let d = vm.to_integer(&c.arg(0))?;
    if !(0.0..=100.0).contains(&d) {
        return vm.throw(
            ErrKind::Range,
            "toFixed() digits argument must be between 0 and 100",
        );
    }
    Ok(Value::str(&numfmt::to_fixed(n, d as usize)))
}

fn to_precision(vm: &mut Vm, c: &Call) -> JsResult {
    let n = this_num(vm, c, "toPrecision")?;
    if c.arg(0).is_undefined() {
        return Ok(Value::str(&numfmt::to_js_string(n)));
    }
    let p = vm.to_integer(&c.arg(0))?;
    if !n.is_finite() {
        return Ok(Value::str(&numfmt::to_js_string(n)));
    }
    if !(1.0..=100.0).contains(&p) {
        return vm.throw(
            ErrKind::Range,
            "toPrecision() argument must be between 1 and 100",
        );
    }
    Ok(Value::str(&numfmt::to_precision(n, p as usize)))
}

fn to_exponential(vm: &mut Vm, c: &Call) -> JsResult {
    let n = this_num(vm, c, "toExponential")?;
    let f = if c.arg(0).is_undefined() {
        None
    } else {
        Some(vm.to_integer(&c.arg(0))?)
    };
    if let Some(f) = f {
        if !(0.0..=100.0).contains(&f) && n.is_finite() {
            return vm.throw(
                ErrKind::Range,
                "toExponential() argument must be between 0 and 100",
            );
        }
    }
    Ok(Value::str(&numfmt::to_exponential(
        n,
        f.map(|f| f as usize),
    )))
}

fn is_finite(_vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Bool(
        matches!(c.arg(0), Value::Num(n) if n.is_finite()),
    ))
}

fn is_integer(_vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Bool(
        matches!(c.arg(0), Value::Num(n) if n.is_finite() && n.fract() == 0.0),
    ))
}

fn is_safe_integer(_vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Bool(
        matches!(c.arg(0), Value::Num(n) if n.is_finite() && n.fract() == 0.0 && n.abs() <= 9007199254740991.0),
    ))
}

fn is_nan(_vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Bool(matches!(c.arg(0), Value::Num(n) if n.is_nan())))
}

pub fn parse_float(vm: &mut Vm, c: &Call) -> JsResult {
    let s = vm.to_string(&c.arg(0))?;
    Ok(Value::Num(numfmt::parse_float(&s.to_rust())))
}

pub fn parse_int(vm: &mut Vm, c: &Call) -> JsResult {
    let s = vm.to_string(&c.arg(0))?.to_rust();
    let t = s.trim_start_matches(numfmt::is_js_whitespace);
    let (neg, mut t) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let mut radix = vm.to_int32(&c.arg(1))?;
    let mut strip = true;
    if radix != 0 {
        if !(2..=36).contains(&radix) {
            return Ok(Value::Num(f64::NAN));
        }
        if radix != 16 {
            strip = false;
        }
    } else {
        radix = 10;
    }
    if strip && (t.starts_with("0x") || t.starts_with("0X")) {
        t = &t[2..];
        radix = 16;
    }
    let mut v = 0f64;
    let mut any = false;
    for ch in t.chars() {
        match ch.to_digit(radix as u32) {
            Some(d) => {
                v = v * radix as f64 + d as f64;
                any = true;
            }
            None => break,
        }
    }
    if !any {
        return Ok(Value::Num(f64::NAN));
    }
    // exact decimal parse for long inputs
    if radix == 10 && v >= 9007199254740992.0 {
        let digits: String = t.chars().take_while(|c| c.is_ascii_digit()).collect();
        v = digits.parse::<f64>().unwrap_or(v);
    }
    Ok(Value::Num(if neg { -v } else { v }))
}

fn boolean_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    let b = truthy(&c.arg(0));
    match c.new_target {
        None => Ok(Value::Bool(b)),
        Some(nt) => {
            let bp = vm.realm.boolean_proto;
            let p = vm.proto_from_ctor(nt, bp)?;
            Ok(Value::Obj(vm.alloc(Object::new(Some(p), Kind::Boolean(b)))))
        }
    }
}

fn this_bool(vm: &mut Vm, c: &Call) -> Result<bool, Value> {
    match &c.this {
        Value::Bool(b) => Ok(*b),
        Value::Obj(o) => match &vm.heap.get(*o).kind {
            Kind::Boolean(b) => Ok(*b),
            _ => vm.type_error("Boolean.prototype method requires that 'this' be a Boolean"),
        },
        _ => vm.type_error("Boolean.prototype method requires that 'this' be a Boolean"),
    }
}

fn bool_to_string(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::str(if this_bool(vm, c)? { "true" } else { "false" }))
}

fn bool_value_of(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Bool(this_bool(vm, c)?))
}

pub fn install(vm: &mut Vm) {
    let np = vm.realm.number_proto;
    let ctor = vm.make_ctor("Number", 1, number_ctor, np);
    vm.method(np, "toString", 1, to_string);
    vm.method(np, "toLocaleString", 0, to_locale_string);
    vm.method(np, "valueOf", 0, value_of);
    vm.method(np, "toFixed", 1, to_fixed);
    vm.method(np, "toPrecision", 1, to_precision);
    vm.method(np, "toExponential", 1, to_exponential);
    vm.method(ctor, "isFinite", 1, is_finite);
    vm.method(ctor, "isInteger", 1, is_integer);
    vm.method(ctor, "isSafeInteger", 1, is_safe_integer);
    vm.method(ctor, "isNaN", 1, is_nan);
    let pf = vm.method(ctor, "parseFloat", 1, parse_float);
    let pi = vm.method(ctor, "parseInt", 2, parse_int);
    for (n, v) in [
        ("MAX_SAFE_INTEGER", 9007199254740991.0),
        ("MIN_SAFE_INTEGER", -9007199254740991.0),
        ("MAX_VALUE", f64::MAX),
        ("MIN_VALUE", 5e-324),
        ("EPSILON", f64::EPSILON),
        ("POSITIVE_INFINITY", f64::INFINITY),
        ("NEGATIVE_INFINITY", f64::NEG_INFINITY),
        ("NaN", f64::NAN),
    ] {
        vm.constant(ctor, n, Value::Num(v));
    }
    let g = vm.global;
    vm.hidden(g, "Number", Value::Obj(ctor));
    vm.hidden(g, "parseFloat", Value::Obj(pf));
    vm.hidden(g, "parseInt", Value::Obj(pi));
    let bp = vm.realm.boolean_proto;
    let bc = vm.make_ctor("Boolean", 1, boolean_ctor, bp);
    vm.method(bp, "toString", 0, bool_to_string);
    vm.method(bp, "valueOf", 0, bool_value_of);
    vm.hidden(g, "Boolean", Value::Obj(bc));
}
