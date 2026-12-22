//! BigInt: the constructor, `asIntN`/`asUintN` and the prototype. The
//! arithmetic is in `bigint.rs`, the operators in `conv.rs`.

use std::rc::Rc;

use crate::bigint::BigInt;
use crate::conv::Hint;
use crate::numfmt;
use crate::object::*;
use crate::value::*;
use crate::vm::{Call, ErrKind, JsResult, Vm};

/// NumberToBigInt: an integral Number, else RangeError.
pub fn number_to_bigint(vm: &mut Vm, n: f64) -> Result<BigInt, Value> {
    match BigInt::from_f64(n) {
        Some(b) => Ok(b),
        None => vm.throw(
            ErrKind::Range,
            format!(
                "The number {} cannot be converted to a BigInt because it is not an integer",
                numfmt::to_js_string(n)
            ),
        ),
    }
}

fn bigint_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    if c.new_target.is_some() {
        return vm.type_error("BigInt is not a constructor");
    }
    let p = vm.to_primitive(&c.arg(0), Hint::Number)?;
    if let Value::Num(n) = p {
        return Ok(Value::from(number_to_bigint(vm, n)?));
    }
    Ok(Value::BigInt(vm.to_bigint(&p)?))
}

fn as_n(vm: &mut Vm, c: &Call, signed: bool) -> JsResult {
    let bits = super::arraybuffer::to_index(vm, &c.arg(0))? as u64;
    let b = vm.to_bigint(&c.arg(1))?;
    let r = if signed {
        b.as_int_n(bits)
    } else {
        b.as_uint_n(bits)
    };
    match r {
        Some(r) => Ok(Value::from(r)),
        None => vm.bigint_too_big(),
    }
}

fn as_int_n(vm: &mut Vm, c: &Call) -> JsResult {
    as_n(vm, c, true)
}

fn as_uint_n(vm: &mut Vm, c: &Call) -> JsResult {
    as_n(vm, c, false)
}

/// thisBigIntValue.
fn this_bigint(vm: &mut Vm, v: &Value, method: &str) -> Result<Rc<BigInt>, Value> {
    match v {
        Value::BigInt(b) => return Ok(b.clone()),
        Value::Obj(o) => {
            if let Kind::BigInt(b) = &vm.heap.get(*o).kind {
                return Ok(b.clone());
            }
        }
        _ => {}
    }
    vm.type_error(format!(
        "BigInt.prototype.{method} requires that 'this' be a BigInt"
    ))
}

fn to_string(vm: &mut Vm, c: &Call) -> JsResult {
    let b = this_bigint(vm, &c.this, "toString")?;
    let r = c.arg(0);
    let radix = if r.is_undefined() {
        10.0
    } else {
        vm.to_integer(&r)?
    };
    if !(2.0..=36.0).contains(&radix) {
        return vm.throw(ErrKind::Range, "toString() radix must be between 2 and 36");
    }
    Ok(Value::str(&b.to_string_radix(radix as u32)))
}

fn to_locale_string(vm: &mut Vm, c: &Call) -> JsResult {
    let b = this_bigint(vm, &c.this, "toLocaleString")?;
    if !c.arg(0).is_undefined() || !c.arg(1).is_undefined() {
        let args = [Value::BigInt(b), c.arg(0), c.arg(1)];
        return super::intl::delegate(vm, "number", &args);
    }
    Ok(Value::str(&b.to_string_radix(10)))
}

fn value_of(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::BigInt(this_bigint(vm, &c.this, "valueOf")?))
}

pub fn install(vm: &mut Vm) {
    let bp = vm.realm.bigint_proto;
    let ctor = vm.make_ctor("BigInt", 1, bigint_ctor, bp);
    vm.method(ctor, "asIntN", 2, as_int_n);
    vm.method(ctor, "asUintN", 2, as_uint_n);
    vm.method(bp, "toString", 0, to_string);
    vm.method(bp, "toLocaleString", 0, to_locale_string);
    vm.method(bp, "valueOf", 0, value_of);
    vm.to_string_tag(bp, "BigInt");
    let g = vm.global;
    vm.hidden(g, "BigInt", Value::Obj(ctor));
}
