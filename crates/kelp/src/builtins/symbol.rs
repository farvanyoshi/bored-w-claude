//! Symbol.

use crate::object::*;
use crate::value::*;
use crate::vm::{Call, JsResult, Vm};

fn symbol_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    if c.new_target.is_some() {
        return vm.type_error("Symbol is not a constructor");
    }
    let d = c.arg(0);
    let desc = if d.is_undefined() {
        None
    } else {
        Some(vm.to_string(&d)?)
    };
    Ok(Value::Sym(Sym::new(desc)))
}

fn this_sym(vm: &mut Vm, v: &Value) -> Result<Sym, Value> {
    match v {
        Value::Sym(s) => Ok(s.clone()),
        Value::Obj(o) => match &vm.heap.get(*o).kind {
            Kind::Symbol(s) => Ok(s.clone()),
            _ => vm.type_error("Symbol.prototype method called on incompatible receiver"),
        },
        _ => vm.type_error("Symbol.prototype method called on incompatible receiver"),
    }
}

fn to_string(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_sym(vm, &c.this)?;
    Ok(Value::str(&format!(
        "Symbol({})",
        s.desc().map(|d| d.to_rust()).unwrap_or_default()
    )))
}

fn value_of(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Sym(this_sym(vm, &c.this)?))
}

fn description(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_sym(vm, &c.this)?;
    Ok(s.desc()
        .map(|d| Value::Str(d.clone()))
        .unwrap_or(Value::Undefined))
}

fn sym_for(vm: &mut Vm, c: &Call) -> JsResult {
    let k = vm.to_string(&c.arg(0))?;
    if let Some(s) = vm.symbol_registry.get(&k) {
        return Ok(Value::Sym(s.clone()));
    }
    let s = Sym(std::rc::Rc::new(SymData {
        desc: Some(k.clone()),
        private: false,
        registered: Some(k.clone()),
    }));
    vm.symbol_registry.insert(k, s.clone());
    Ok(Value::Sym(s))
}

fn key_for(vm: &mut Vm, c: &Call) -> JsResult {
    match c.arg(0) {
        Value::Sym(s) => Ok(s
            .0
            .registered
            .clone()
            .map(Value::Str)
            .unwrap_or(Value::Undefined)),
        _ => vm.type_error("Symbol.keyFor: not a symbol"),
    }
}

pub fn install(vm: &mut Vm) {
    let sp = vm.realm.symbol_proto;
    let ctor = vm.make_ctor("Symbol", 0, symbol_ctor, sp);
    vm.method(sp, "toString", 0, to_string);
    vm.method(sp, "valueOf", 0, value_of);
    vm.getter(sp, "description", description, None);
    let tp = vm.sym.to_primitive.clone();
    // { writable: false, configurable: true } per 20.4.3.5
    let tp_fn = vm.method_sym(sp, tp.clone(), "[Symbol.toPrimitive]", 1, value_of);
    vm.heap.get_mut(sp).props.insert(
        PropKey::Sym(tp),
        Prop::data(Value::Obj(tp_fn), CONFIGURABLE),
    );
    vm.to_string_tag(sp, "Symbol");
    vm.method(ctor, "for", 1, sym_for);
    vm.method(ctor, "keyFor", 1, key_for);
    let wk = [
        ("iterator", vm.sym.iterator.clone()),
        ("asyncIterator", vm.sym.async_iterator.clone()),
        ("hasInstance", vm.sym.has_instance.clone()),
        ("toPrimitive", vm.sym.to_primitive.clone()),
        ("toStringTag", vm.sym.to_string_tag.clone()),
        ("species", vm.sym.species.clone()),
        ("isConcatSpreadable", vm.sym.is_concat_spreadable.clone()),
        ("unscopables", vm.sym.unscopables.clone()),
        ("match", vm.sym.match_.clone()),
        ("matchAll", vm.sym.match_all.clone()),
        ("replace", vm.sym.replace.clone()),
        ("search", vm.sym.search.clone()),
        ("split", vm.sym.split.clone()),
        ("dispose", vm.sym.dispose.clone()),
        ("asyncDispose", vm.sym.async_dispose.clone()),
    ];
    for (n, s) in wk {
        vm.constant(ctor, n, Value::Sym(s));
    }
    let g = vm.global;
    vm.hidden(g, "Symbol", Value::Obj(ctor));
}
