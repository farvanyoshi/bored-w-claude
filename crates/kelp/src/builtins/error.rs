//! Error, the native error types and AggregateError.

use crate::object::*;
use crate::value::*;
use crate::vm::{Call, ErrKind, JsResult, Vm};

fn make(vm: &mut Vm, c: &Call, default_proto: ObjRef) -> Result<ObjRef, Value> {
    let nt = c.new_target.unwrap_or(c.callee);
    let proto = vm.proto_from_ctor(nt, default_proto)?;
    let msg = c.arg(0);
    let m = if msg.is_undefined() {
        String::new()
    } else {
        vm.to_string(&msg)?.to_rust()
    };
    let e = vm.make_error(proto, &m);
    if msg.is_undefined() {
        let mk = vm.names.message.clone();
        vm.heap.get_mut(e).props.remove(&mk);
    }
    // options.cause
    if let Value::Obj(opts) = c.arg(1) {
        let ck = vm.names.cause.clone();
        if vm.has_property(opts, &ck)? {
            let cause = vm.get_prop(opts, &ck, &Value::Obj(opts))?;
            vm.heap.get_mut(e).props.insert(ck, Prop::data(cause, WC));
        }
    }
    Ok(e)
}

macro_rules! err_ctor {
    ($name:ident, $proto:ident) => {
        fn $name(vm: &mut Vm, c: &Call) -> JsResult {
            let p = vm.realm.$proto;
            Ok(Value::Obj(make(vm, c, p)?))
        }
    };
}

err_ctor!(error_ctor, error_proto);
err_ctor!(type_error_ctor, type_error_proto);
err_ctor!(range_error_ctor, range_error_proto);
err_ctor!(syntax_error_ctor, syntax_error_proto);
err_ctor!(reference_error_ctor, reference_error_proto);
err_ctor!(eval_error_ctor, eval_error_proto);
err_ctor!(uri_error_ctor, uri_error_proto);

fn aggregate_error_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    let p = vm.realm.aggregate_error_proto;
    let shifted: Vec<Value> = c.args.iter().skip(1).cloned().collect();
    let inner = Call {
        this: c.this.clone(),
        args: &shifted,
        new_target: c.new_target,
        callee: c.callee,
    };
    let e = make(vm, &inner, p)?;
    let errors = vm.iterate_to_vec(&c.arg(0))?;
    let arr = vm.new_array(errors);
    let ek = vm.names.errors.clone();
    vm.heap
        .get_mut(e)
        .props
        .insert(ek, Prop::data(Value::Obj(arr), WC));
    Ok(Value::Obj(e))
}

/// SuppressedError(error, suppressed, message): `message`, `error` and
/// `suppressed` are own, non-enumerable, in that order.
fn suppressed_error_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    let nt = c.new_target.unwrap_or(c.callee);
    let default = vm.realm.suppressed_error_proto;
    let proto = vm.proto_from_ctor(nt, default)?;
    let msg = c.arg(2);
    let m = if msg.is_undefined() {
        None
    } else {
        Some(vm.to_string(&msg)?)
    };
    let e = vm.make_error(proto, "");
    if let Some(m) = m {
        let k = vm.names.message.clone();
        vm.heap
            .get_mut(e)
            .props
            .insert(k, Prop::data(Value::Str(m), WC));
    }
    for (name, v) in [("error", c.arg(0)), ("suppressed", c.arg(1))] {
        let k = PropKey::Str(JsStr::new(name));
        vm.heap.get_mut(e).props.insert(k, Prop::data(v, WC));
    }
    Ok(Value::Obj(e))
}

fn to_string(vm: &mut Vm, c: &Call) -> JsResult {
    let Value::Obj(_) = &c.this else {
        return vm.type_error("Error.prototype.toString called on non-object");
    };
    let nk = vm.names.name.clone();
    let mk = vm.names.message.clone();
    let n = vm.get(&c.this, &nk)?;
    let n = if n.is_undefined() {
        "Error".to_string()
    } else {
        vm.to_string(&n)?.to_rust()
    };
    let m = vm.get(&c.this, &mk)?;
    let m = if m.is_undefined() {
        String::new()
    } else {
        vm.to_string(&m)?.to_rust()
    };
    Ok(Value::str(&if n.is_empty() {
        m
    } else if m.is_empty() {
        n
    } else {
        format!("{n}: {m}")
    }))
}

fn capture_stack_trace(vm: &mut Vm, c: &Call) -> JsResult {
    if let Value::Obj(o) = c.arg(0) {
        let head = match to_string(
            vm,
            &Call {
                this: Value::Obj(o),
                args: &[],
                new_target: None,
                callee: c.callee,
            },
        ) {
            Ok(Value::Str(s)) => s.to_rust(),
            _ => "Error".into(),
        };
        let st = format!("{head}{}", vm.stack_trace());
        let sk = vm.names.stack.clone();
        vm.define_own(o, sk, Prop::data(Value::str(&st), WC));
    }
    Ok(Value::Undefined)
}

fn is_error(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Bool(
        matches!(c.arg(0), Value::Obj(o) if matches!(vm.heap.get(o).kind, Kind::Error)),
    ))
}

pub fn install(vm: &mut Vm) {
    let g = vm.global;
    let ep = vm.realm.error_proto;
    let ctor = vm.make_ctor("Error", 1, error_ctor, ep);
    vm.hidden(ep, "name", Value::str("Error"));
    vm.hidden(ep, "message", Value::str(""));
    vm.method(ep, "toString", 0, to_string);
    vm.method(ctor, "captureStackTrace", 1, capture_stack_trace);
    vm.method(ctor, "isError", 1, is_error);
    vm.hidden(ctor, "stackTraceLimit", Value::Num(10.0));
    vm.hidden(g, "Error", Value::Obj(ctor));
    let subs: [(&str, fn(&mut Vm, &Call) -> JsResult, ErrKind); 7] = [
        ("TypeError", type_error_ctor, ErrKind::Type),
        ("RangeError", range_error_ctor, ErrKind::Range),
        ("SyntaxError", syntax_error_ctor, ErrKind::Syntax),
        ("ReferenceError", reference_error_ctor, ErrKind::Reference),
        ("EvalError", eval_error_ctor, ErrKind::Eval),
        ("URIError", uri_error_ctor, ErrKind::Uri),
        ("AggregateError", aggregate_error_ctor, ErrKind::Aggregate),
    ];
    let sp = vm.realm.suppressed_error_proto;
    let sc = vm.make_ctor("SuppressedError", 3, suppressed_error_ctor, sp);
    vm.heap.get_mut(sc).proto = Some(ctor);
    vm.hidden(sp, "name", Value::str("SuppressedError"));
    vm.hidden(sp, "message", Value::str(""));
    vm.hidden(g, "SuppressedError", Value::Obj(sc));
    for (name, f, kind) in subs {
        let p = match kind {
            ErrKind::Type => vm.realm.type_error_proto,
            ErrKind::Range => vm.realm.range_error_proto,
            ErrKind::Syntax => vm.realm.syntax_error_proto,
            ErrKind::Reference => vm.realm.reference_error_proto,
            ErrKind::Eval => vm.realm.eval_error_proto,
            ErrKind::Uri => vm.realm.uri_error_proto,
            _ => vm.realm.aggregate_error_proto,
        };
        let c = vm.make_ctor(name, if kind == ErrKind::Aggregate { 2 } else { 1 }, f, p);
        vm.heap.get_mut(c).proto = Some(ctor);
        vm.hidden(p, "name", Value::str(name));
        vm.hidden(p, "message", Value::str(""));
        vm.hidden(g, name, Value::Obj(c));
    }
}
