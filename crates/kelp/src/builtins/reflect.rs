//! Reflect: the object internal methods as functions.

use super::object::{define_from_desc, from_desc, to_desc};
use crate::value::*;
use crate::vm::{Call, JsResult, Vm};

fn target(vm: &mut Vm, c: &Call, name: &str) -> Result<ObjRef, Value> {
    match c.arg(0) {
        Value::Obj(o) => Ok(o),
        v => {
            let d = vm.describe(&v);
            vm.type_error(format!("Reflect.{name} called on non-object {d}"))
        }
    }
}

fn apply(vm: &mut Vm, c: &Call) -> JsResult {
    let f = c.arg(0);
    if !vm.is_callable(&f) {
        let d = vm.describe(&f);
        return vm.type_error(format!(
            "Function.prototype.apply was called on {d}, which is not a function"
        ));
    }
    if !matches!(c.arg(2), Value::Obj(_)) {
        return vm.type_error("CreateListFromArrayLike called on non-object");
    }
    let args = super::function::list_from_array_like(vm, &c.arg(2))?;
    vm.call(&f, c.arg(1), &args)
}

fn construct(vm: &mut Vm, c: &Call) -> JsResult {
    let f = c.arg(0);
    if !vm.is_constructor(&f) {
        let d = vm.describe(&f);
        return vm.type_error(format!("{d} is not a constructor"));
    }
    let nt = if c.args.len() > 2 {
        c.arg(2)
    } else {
        f.clone()
    };
    if !vm.is_constructor(&nt) {
        let d = vm.describe(&nt);
        return vm.type_error(format!("{d} is not a constructor"));
    }
    if !matches!(c.arg(1), Value::Obj(_)) {
        return vm.type_error("CreateListFromArrayLike called on non-object");
    }
    let args = super::function::list_from_array_like(vm, &c.arg(1))?;
    vm.construct(&f, &args, nt.as_obj())
}

fn define_property(vm: &mut Vm, c: &Call) -> JsResult {
    let o = target(vm, c, "defineProperty")?;
    let k = vm.to_property_key(&c.arg(1))?;
    let d = to_desc(vm, &c.arg(2))?;
    Ok(Value::Bool(define_from_desc(vm, o, k, d)?))
}

fn delete_property(vm: &mut Vm, c: &Call) -> JsResult {
    let o = target(vm, c, "deleteProperty")?;
    let k = vm.to_property_key(&c.arg(1))?;
    Ok(Value::Bool(vm.delete_prop(o, &k)))
}

fn get(vm: &mut Vm, c: &Call) -> JsResult {
    let o = target(vm, c, "get")?;
    let k = vm.to_property_key(&c.arg(1))?;
    let recv = if c.args.len() > 2 {
        c.arg(2)
    } else {
        Value::Obj(o)
    };
    vm.get_prop(o, &k, &recv)
}

fn set(vm: &mut Vm, c: &Call) -> JsResult {
    let o = target(vm, c, "set")?;
    let k = vm.to_property_key(&c.arg(1))?;
    let recv = if c.args.len() > 3 {
        c.arg(3)
    } else {
        Value::Obj(o)
    };
    Ok(Value::Bool(vm.set_prop(o, k, c.arg(2), &recv)?))
}

fn get_own_property_descriptor(vm: &mut Vm, c: &Call) -> JsResult {
    let o = target(vm, c, "getOwnPropertyDescriptor")?;
    let k = vm.to_property_key(&c.arg(1))?;
    match vm.get_own_checked(o, &k)? {
        Some(p) => Ok(from_desc(vm, &p)),
        None => Ok(Value::Undefined),
    }
}

fn get_prototype_of(vm: &mut Vm, c: &Call) -> JsResult {
    let o = target(vm, c, "getPrototypeOf")?;
    Ok(vm.heap.get(o).proto.map(Value::Obj).unwrap_or(Value::Null))
}

fn set_prototype_of(vm: &mut Vm, c: &Call) -> JsResult {
    let o = target(vm, c, "setPrototypeOf")?;
    let proto = match c.arg(1) {
        Value::Obj(p) => Some(p),
        Value::Null => None,
        _ => return vm.type_error("Object prototype may only be an Object or null"),
    };
    if vm.heap.get(o).proto == proto {
        return Ok(Value::Bool(true));
    }
    if !vm.heap.get(o).extensible {
        return Ok(Value::Bool(false));
    }
    let mut cur = proto;
    while let Some(x) = cur {
        if x == o {
            return Ok(Value::Bool(false));
        }
        cur = vm.heap.get(x).proto;
    }
    vm.heap.get_mut(o).proto = proto;
    Ok(Value::Bool(true))
}

fn has(vm: &mut Vm, c: &Call) -> JsResult {
    let o = target(vm, c, "has")?;
    let k = vm.to_property_key(&c.arg(1))?;
    Ok(Value::Bool(vm.has_property(o, &k)))
}

fn is_extensible(vm: &mut Vm, c: &Call) -> JsResult {
    let o = target(vm, c, "isExtensible")?;
    Ok(Value::Bool(vm.heap.get(o).extensible))
}

fn own_keys(vm: &mut Vm, c: &Call) -> JsResult {
    let o = target(vm, c, "ownKeys")?;
    let keys: Vec<Value> = vm.own_keys(o).into_iter().map(|k| k.to_value()).collect();
    Ok(Value::Obj(vm.new_array(keys)))
}

fn prevent_extensions(vm: &mut Vm, c: &Call) -> JsResult {
    let o = target(vm, c, "preventExtensions")?;
    vm.heap.get_mut(o).extensible = false;
    Ok(Value::Bool(true))
}

pub fn install(vm: &mut Vm) {
    let r = vm.new_object();
    let fns: [(&str, u32, crate::vm::NativeFn); 13] = [
        ("apply", 3, apply),
        ("construct", 2, construct),
        ("defineProperty", 3, define_property),
        ("deleteProperty", 2, delete_property),
        ("get", 2, get),
        ("getOwnPropertyDescriptor", 2, get_own_property_descriptor),
        ("getPrototypeOf", 1, get_prototype_of),
        ("has", 2, has),
        ("isExtensible", 1, is_extensible),
        ("ownKeys", 1, own_keys),
        ("preventExtensions", 1, prevent_extensions),
        ("set", 3, set),
        ("setPrototypeOf", 2, set_prototype_of),
    ];
    for (n, l, f) in fns {
        vm.method(r, n, l, f);
    }
    vm.to_string_tag(r, "Reflect");
    let g = vm.global;
    vm.hidden(g, "Reflect", Value::Obj(r));
}
