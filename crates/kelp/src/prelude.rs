//! The self-hosted part of the standard library (`prelude.js`).
//!
//! Builtins that call back into JavaScript (`map`, `sort`, `Array.from`,
//! the Promise combinators…) are written in JavaScript. Running them as
//! bytecode keeps the interpreter loop flat (no Rust recursion per
//! callback) and lets the garbage collector run inside the callbacks.
//!
//! The prelude script evaluates to a function that receives an object of
//! private helper natives, so nothing internal leaks into the global scope.

use std::cell::RefCell;
use std::rc::Rc;

use crate::builtins::typedarray as ta;
use crate::bytecode::Code;
use crate::object::*;
use crate::value::*;
use crate::vm::{Call, JsResult, Vm};

pub const FILE: &str = "<prelude>";

thread_local! {
    /// Compiled once per thread and shared by every Vm on it.
    static CODE: RefCell<Option<Rc<Code>>> = const { RefCell::new(None) };
}

fn compiled() -> Rc<Code> {
    CODE.with(|c| {
        c.borrow_mut()
            .get_or_insert_with(|| {
                let bytes = cs_codec::zlib::decompress_limit(
                    include_bytes!(concat!(env!("OUT_DIR"), "/prelude_js.z")),
                    1 << 20,
                )
                .expect("prelude.js zlib");
                let text = std::str::from_utf8(&bytes).expect("prelude.js utf-8");
                let prog = crate::parser::parse(text)
                    .unwrap_or_else(|e| panic!("kelp prelude: {}:{}: {}", e.line, e.col, e.msg));
                crate::compiler::compile_program(&prog, FILE, true)
                    .unwrap_or_else(|e| panic!("kelp prelude: line {}: {}", e.line, e.msg))
            })
            .clone()
    })
}

fn to_object(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Obj(vm.to_object(&c.arg(0))?))
}

fn to_length(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Num(vm.length_of(&c.arg(0))? as f64))
}

fn to_integer(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Num(vm.to_integer(&c.arg(0))?))
}

fn is_constructor(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Bool(vm.is_constructor(&c.arg(0))))
}

fn is_promise(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Bool(vm.is_promise(&c.arg(0)).is_some()))
}

/// CreateDataPropertyOrThrow(o, key, value).
fn create_data_property(vm: &mut Vm, c: &Call) -> JsResult {
    let Value::Obj(o) = c.arg(0) else {
        return vm.type_error("CreateDataProperty called on non-object");
    };
    if vm.define_element(o, &c.arg(1), &c.arg(2)) {
        return Ok(Value::Bool(true));
    }
    let k = vm.to_property_key(&c.arg(1))?;
    let ok = if !matches!(vm.heap.get(o).kind, Kind::Array(_)) {
        vm.create_data_property(o, k.clone(), c.arg(2))?
    } else {
        vm.define_own(o, k.clone(), Prop::data(c.arg(2), WEC))
    };
    if !ok {
        vm.throw_frozen(&k)?;
    }
    Ok(Value::Bool(true))
}

fn to_property_key(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(vm.to_property_key(&c.arg(0))?.to_value())
}

/// The internal class of an object ("Map", "Set", …), or undefined.
fn class_of(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(match c.arg(0) {
        Value::Obj(o) => Value::str(vm.heap.get(o).kind.name()),
        _ => Value::Undefined,
    })
}

fn describe(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::str(&vm.describe(&c.arg(0))))
}

/// Sort an array of values (no undefined) by their string values: the
/// default `sort` order, done natively since it calls no user callbacks
/// except `toString` conversions.
fn merge_sort(vm: &mut Vm, c: &Call) -> JsResult {
    let mut items = vm.array_items(&c.arg(0));
    let cmp = c.arg(1);
    crate::builtins::array::merge_sort_slice(vm, &mut items, &cmp)?;
    Ok(Value::Obj(vm.new_array(items)))
}

/// The intrinsic Call(f, this, ...args). The interpreter turns calls to
/// this function into direct calls of `f`; this body is only reached
/// from Rust.
pub fn intrinsic_call(vm: &mut Vm, c: &Call) -> JsResult {
    let args = c.args.get(2..).unwrap_or(&[]);
    vm.call(&c.arg(0), c.arg(1), args)
}

fn new_promise(vm: &mut Vm, _c: &Call) -> JsResult {
    Ok(Value::Obj(vm.new_promise()))
}

/// resolvePromise(p, v) / rejectPromise(p, e): the capability's functions
/// for a promise only this file's callers can see.
fn resolve_promise(vm: &mut Vm, c: &Call) -> JsResult {
    if let Value::Obj(p) = c.arg(0) {
        vm.resolve_promise(p, c.arg(1));
    }
    Ok(Value::Undefined)
}

fn reject_promise(vm: &mut Vm, c: &Call) -> JsResult {
    if let Value::Obj(p) = c.arg(0) {
        vm.reject_promise(p, c.arg(1));
    }
    Ok(Value::Undefined)
}

/// PromiseResolve(%Promise%, v).
fn promise_resolve_intrinsic(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Obj(vm.promise_resolve(c.arg(0))?))
}

/// The next [key, value] of a Map or Set iterator over its entries, or
/// undefined at the end.
fn next_entry(vm: &mut Vm, c: &Call) -> JsResult {
    let Value::Obj(it) = c.arg(0) else {
        return Ok(Value::Undefined);
    };
    Ok(vm.iter_step(it)?.unwrap_or(Value::Undefined))
}

/// restOf(next, iterator): an array of what is left in a built-in iterator,
/// or undefined for any other one.
fn rest_of(vm: &mut Vm, c: &Call) -> JsResult {
    let Some(it) = vm.builtin_iter(&c.arg(0), &c.arg(1)) else {
        return Ok(Value::Undefined);
    };
    let a = vm.new_array(Vec::new());
    while let Some(v) = vm.iter_step(it)? {
        vm.tick()?;
        if let Kind::Array(items) = &mut vm.heap.get_mut(a).kind {
            items.push(v);
        }
    }
    Ok(Value::Obj(a))
}

/// PerformPromiseThen(p, onFulfilled, onRejected, capability promise).
fn perform_then(vm: &mut Vm, c: &Call) -> JsResult {
    let (Value::Obj(p), Value::Obj(cap)) = (c.arg(0), c.arg(3)) else {
        return Ok(Value::Undefined);
    };
    let f = vm.is_callable(&c.arg(1)).then(|| c.arg(1));
    let r = vm.is_callable(&c.arg(2)).then(|| c.arg(2));
    vm.perform_then(p, f, r, Some((cap, Value::Undefined, Value::Undefined)));
    Ok(Value::Undefined)
}

/// Registers the function that wraps a sync iterator record into an
/// async-from-sync iterator (used by `for await` and async `yield*`).
fn set_async_from_sync(vm: &mut Vm, c: &Call) -> JsResult {
    if let Value::Obj(f) = c.arg(0) {
        vm.realm.async_from_sync_new = f;
    }
    Ok(Value::Undefined)
}

/// Registers the helpers behind `using` declarations: add a resource,
/// dispose a scope's resources, and the async version.
fn set_using_helpers(vm: &mut Vm, c: &Call) -> JsResult {
    if let (Value::Obj(a), Value::Obj(d), Value::Obj(s)) = (c.arg(0), c.arg(1), c.arg(2)) {
        vm.realm.using_add = a;
        vm.realm.using_dispose = d;
        vm.realm.using_dispose_async = s;
    }
    Ok(Value::Undefined)
}

/// ArraySpeciesCreate(original, length).
fn array_species_create(vm: &mut Vm, c: &Call) -> JsResult {
    let n = vm.to_integer(&c.arg(1))?.max(0.0);
    species_create(vm, &c.arg(0), n)
}

pub fn species_create(vm: &mut Vm, orig: &Value, n: f64) -> JsResult {
    let plain = |vm: &mut Vm| -> JsResult {
        if n > u32::MAX as f64 || n > 50_000_000.0 {
            return vm.throw(crate::vm::ErrKind::Range, "Invalid array length");
        }
        Ok(Value::Obj(vm.new_array(vec![Value::Empty; n as usize])))
    };
    if !vm.is_array(orig)? {
        return plain(vm);
    }
    let ck = vm.names.constructor.clone();
    let mut ctor = vm.get(orig, &ck)?;
    if let Value::Obj(_) = &ctor {
        let sk = PropKey::Sym(vm.sym.species.clone());
        ctor = vm.get(&ctor, &sk)?;
        if ctor.is_nullish() {
            ctor = Value::Undefined;
        }
    }
    match &ctor {
        Value::Undefined => plain(vm),
        Value::Obj(co) if *co == vm.realm.array_ctor => plain(vm),
        _ if vm.is_constructor(&ctor) => vm.construct(&ctor, &[Value::Num(n)], None),
        _ => vm.type_error("object.constructor[Symbol.species] is not a constructor"),
    }
}

/// Run the prelude: called last by `builtins::install`.
pub fn install(vm: &mut Vm) {
    let code = compiled();
    let f = match vm.run_code(code) {
        Ok(f) => f,
        Err(e) => {
            let t = vm.error_text(&e);
            panic!("kelp prelude failed: {t}");
        }
    };
    let h = vm.new_object();
    let fns: [(&str, u32, crate::vm::NativeFn); 27] = [
        ("classOf", 1, class_of),
        ("toObject", 1, to_object),
        ("toLength", 1, to_length),
        ("toIntegerOrInfinity", 1, to_integer),
        ("toPropertyKey", 1, to_property_key),
        ("mergeSort", 2, merge_sort),
        ("fromLike", 4, crate::builtins::array::from_like),
        ("describe", 1, describe),
        ("isConstructor", 1, is_constructor),
        ("isPromise", 1, is_promise),
        ("createDataProperty", 3, create_data_property),
        ("arraySpeciesCreate", 2, array_species_create),
        ("call", 2, intrinsic_call),
        ("newPromise", 0, new_promise),
        ("resolvePromise", 2, resolve_promise),
        ("rejectPromise", 2, reject_promise),
        ("promiseResolve", 1, promise_resolve_intrinsic),
        ("performThen", 4, perform_then),
        ("nextEntry", 1, next_entry),
        ("restOf", 2, rest_of),
        ("setAsyncFromSync", 1, set_async_from_sync),
        ("setUsingHelpers", 3, set_using_helpers),
        ("taValidate", 1, ta::h_validate),
        ("taSpeciesCreate", 2, ta::h_species_create),
        ("taCreateSameType", 2, ta::h_create_same_type),
        ("taCreate", 1, ta::h_create),
        ("taSortDefault", 1, ta::h_sort_default),
    ];
    for (n, l, nf) in fns {
        let m = vm.method(h, n, l, nf);
        if n == "call" {
            vm.realm.intrinsic_call = m;
        }
    }
    if let Err(e) = vm.call(&f, Value::Undefined, &[Value::Obj(h)]) {
        let t = vm.error_text(&e);
        panic!("kelp prelude failed: {t}");
    }
}
