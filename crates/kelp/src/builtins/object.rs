//! Object constructor, Object.* and Object.prototype.

use crate::object::*;
use crate::value::*;
use crate::vm::{truthy, Call, JsResult, Vm};

/// A property descriptor as given to defineProperty.
#[derive(Default)]
pub struct Desc {
    pub value: Option<Value>,
    pub writable: Option<bool>,
    pub get: Option<Value>,
    pub set: Option<Value>,
    pub enumerable: Option<bool>,
    pub configurable: Option<bool>,
}

pub fn to_desc(vm: &mut Vm, d: &Value) -> Result<Desc, Value> {
    let Value::Obj(o) = d else {
        let s = vm.describe(d);
        return vm.type_error(format!("Property description must be an object: {s}"));
    };
    let o = *o;
    let mut r = Desc::default();
    let field = |vm: &mut Vm, k: &PropKey| -> Result<Option<Value>, Value> {
        if vm.has_property(o, k)? {
            Ok(Some(vm.get_prop(o, k, &Value::Obj(o))?))
        } else {
            Ok(None)
        }
    };
    let n = (
        vm.names.enumerable.clone(),
        vm.names.configurable.clone(),
        vm.names.value.clone(),
        vm.names.writable.clone(),
        vm.names.get.clone(),
        vm.names.set.clone(),
    );
    r.enumerable = field(vm, &n.0)?.map(|v| truthy(&v));
    r.configurable = field(vm, &n.1)?.map(|v| truthy(&v));
    r.value = field(vm, &n.2)?;
    r.writable = field(vm, &n.3)?.map(|v| truthy(&v));
    r.get = field(vm, &n.4)?;
    r.set = field(vm, &n.5)?;
    for f in [&r.get, &r.set].into_iter().flatten() {
        if !f.is_undefined() && !vm.is_callable(f) {
            let s = vm.describe(f);
            return vm.type_error(format!("Getter/setter must be a function: {s}"));
        }
    }
    if (r.get.is_some() || r.set.is_some()) && (r.value.is_some() || r.writable.is_some()) {
        return vm.type_error("Invalid property descriptor. Cannot both specify accessors and a value or writable attribute");
    }
    Ok(r)
}

/// `[[DefineOwnProperty]]` of a module namespace for an export name: true
/// when nothing would change.
fn namespace_define(vm: &mut Vm, o: ObjRef, key: &PropKey, d: &Desc) -> Result<bool, Value> {
    let Some(cur) = vm.get_own_checked(o, key)? else {
        return Ok(false);
    };
    if d.configurable == Some(true) || d.enumerable == Some(false) {
        return Ok(false);
    }
    if d.get.is_some() || d.set.is_some() || d.writable == Some(false) {
        return Ok(false);
    }
    if let (Some(v), Slot::Data(c)) = (&d.value, &cur.slot) {
        return Ok(v.same_value(c));
    }
    Ok(true)
}

/// ValidateAndApplyPropertyDescriptor. Ok(false) when the change is not allowed.
pub fn define_from_desc(vm: &mut Vm, o: ObjRef, key: PropKey, d: Desc) -> Result<bool, Value> {
    if matches!(vm.heap.get(o).kind, Kind::Proxy(_)) && !super::proxy::is_private(&key) {
        return vm.proxy_define(o, key, d);
    }
    if let Kind::Namespace(_) = vm.heap.get(o).kind {
        if let PropKey::Str(_) = key {
            return namespace_define(vm, o, &key, &d);
        }
    }
    if matches!(vm.heap.get(o).kind, Kind::TypedArray(_)) {
        if let Some(n) = crate::binary::canonical_numeric(&key) {
            return typed_array_define(vm, o, n, d);
        }
    }
    // keep lazily-created own keys (name, length, prototype) ahead of new ones
    vm.materialize(o);
    let mut d = d;
    if key == vm.names.length && matches!(vm.heap.get(o).kind, Kind::Array(_)) {
        if let Some(v) = &d.value {
            d.value = Some(Value::Num(vm.array_length_value(v)?));
        }
    }
    let existing = vm.get_own(o, &key);
    let is_accessor = d.get.is_some() || d.set.is_some();
    let fobj = |v: &Option<Value>| v.as_ref().and_then(|x| x.as_obj());
    let new = match &existing {
        None => {
            if !vm.heap.get(o).extensible {
                return Ok(false);
            }
            let mut flags = 0;
            if d.enumerable == Some(true) {
                flags |= ENUMERABLE;
            }
            if d.configurable == Some(true) {
                flags |= CONFIGURABLE;
            }
            if is_accessor {
                Prop {
                    slot: Slot::Accessor(fobj(&d.get), fobj(&d.set)),
                    flags,
                }
            } else {
                if d.writable == Some(true) {
                    flags |= WRITABLE;
                }
                Prop {
                    slot: Slot::Data(d.value.clone().unwrap_or(Value::Undefined)),
                    flags,
                }
            }
        }
        Some(ex) => {
            let ex_accessor = matches!(ex.slot, Slot::Accessor(..));
            let is_data = d.value.is_some() || d.writable.is_some();
            if !ex.configurable() {
                if d.configurable == Some(true)
                    || d.enumerable.map(|e| e != ex.enumerable()).unwrap_or(false)
                {
                    return Ok(false);
                }
                if (is_accessor && !ex_accessor) || (is_data && ex_accessor) {
                    return Ok(false);
                }
                match &ex.slot {
                    Slot::Data(v) => {
                        if !ex.writable() {
                            if d.writable == Some(true) {
                                return Ok(false);
                            }
                            if let Some(nv) = &d.value {
                                if !nv.same_value(v) {
                                    return Ok(false);
                                }
                            }
                        }
                    }
                    Slot::Accessor(g, s) => {
                        if d.get.is_some() && fobj(&d.get) != *g {
                            return Ok(false);
                        }
                        if d.set.is_some() && fobj(&d.set) != *s {
                            return Ok(false);
                        }
                    }
                }
            }
            let mut flags = ex.flags;
            if let Some(e) = d.enumerable {
                flags = if e {
                    flags | ENUMERABLE
                } else {
                    flags & !ENUMERABLE
                };
            }
            if let Some(c) = d.configurable {
                flags = if c {
                    flags | CONFIGURABLE
                } else {
                    flags & !CONFIGURABLE
                };
            }
            if is_accessor {
                let (mut g, mut s) = match &ex.slot {
                    Slot::Accessor(g, s) => (*g, *s),
                    _ => (None, None),
                };
                if d.get.is_some() {
                    g = fobj(&d.get);
                }
                if d.set.is_some() {
                    s = fobj(&d.set);
                }
                Prop {
                    slot: Slot::Accessor(g, s),
                    flags: flags & !WRITABLE,
                }
            } else if is_data {
                let old = match &ex.slot {
                    Slot::Data(v) => v.clone(),
                    _ => Value::Undefined,
                };
                let w = d.writable.unwrap_or(!ex_accessor && ex.writable());
                flags = if w {
                    flags | WRITABLE
                } else {
                    flags & !WRITABLE
                };
                Prop {
                    slot: Slot::Data(d.value.clone().unwrap_or(old)),
                    flags,
                }
            } else {
                Prop {
                    slot: ex.slot.clone(),
                    flags,
                }
            }
        }
    };
    // arrays, strings and mapped arguments go through define_own
    let exotic = match &vm.heap.get(o).kind {
        Kind::Array(_) => key.as_index().is_some() || key == vm.names.length,
        Kind::String(_) | Kind::Arguments(Some(_)) => true,
        Kind::Host(_) => vm.is_list_index(o, &key),
        _ => false,
    };
    if exotic {
        return Ok(vm.define_own(o, key, new));
    }
    let obj = vm.heap.get_mut(o);
    if key.as_index().is_some() {
        obj.args_dense = 0;
    }
    obj.props.insert(key, new);
    Ok(true)
}

/// A typed array's [[DefineOwnProperty]] for a canonical numeric key.
fn typed_array_define(vm: &mut Vm, o: ObjRef, n: f64, d: Desc) -> Result<bool, Value> {
    if !vm.ta_is_valid(o, n)
        || d.configurable == Some(false)
        || d.enumerable == Some(false)
        || d.get.is_some()
        || d.set.is_some()
        || d.writable == Some(false)
    {
        return Ok(false);
    }
    if let Some(v) = &d.value {
        vm.ta_set_numeric(o, n, v)?;
    }
    Ok(true)
}

pub fn from_desc(vm: &mut Vm, p: &Prop) -> Value {
    let o = vm.new_object();
    match &p.slot {
        Slot::Data(v) => {
            vm.define_data(o, vm.names.value.clone(), v.clone());
            vm.define_data(o, vm.names.writable.clone(), Value::Bool(p.writable()));
        }
        Slot::Accessor(g, s) => {
            vm.define_data(
                o,
                vm.names.get.clone(),
                g.map(Value::Obj).unwrap_or(Value::Undefined),
            );
            vm.define_data(
                o,
                vm.names.set.clone(),
                s.map(Value::Obj).unwrap_or(Value::Undefined),
            );
        }
    }
    vm.define_data(o, vm.names.enumerable.clone(), Value::Bool(p.enumerable()));
    vm.define_data(
        o,
        vm.names.configurable.clone(),
        Value::Bool(p.configurable()),
    );
    Value::Obj(o)
}

fn object_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    if let Some(nt) = c.new_target {
        if nt != vm.realm.object_ctor {
            let op = vm.realm.object_proto;
            let p = vm.proto_from_ctor(nt, op)?;
            return Ok(Value::Obj(vm.new_object_with_proto(Some(p))));
        }
    }
    let v = c.arg(0);
    if v.is_nullish() {
        return Ok(Value::Obj(vm.new_object()));
    }
    Ok(Value::Obj(vm.to_object(&v)?))
}

/// Own enumerable string keys.
fn enum_keys(vm: &mut Vm, o: ObjRef) -> Result<Vec<PropKey>, Value> {
    let mut out = Vec::new();
    for k in vm.own_keys(o)? {
        if matches!(k, PropKey::Str(_))
            && vm.get_own_checked(o, &k)?.is_some_and(|p| p.enumerable())
        {
            out.push(k);
        }
    }
    Ok(out)
}

fn keys(vm: &mut Vm, c: &Call) -> JsResult {
    let o = vm.to_object(&c.arg(0))?;
    let ks: Vec<Value> = enum_keys(vm, o)?
        .into_iter()
        .map(|k| k.to_value())
        .collect();
    Ok(Value::Obj(vm.new_array(ks)))
}

fn values(vm: &mut Vm, c: &Call) -> JsResult {
    let ov = c.arg(0);
    let o = vm.to_object(&ov)?;
    let mut out = Vec::new();
    for k in vm.own_keys(o)? {
        if matches!(k, PropKey::Str(_))
            && vm.get_own_checked(o, &k)?.is_some_and(|p| p.enumerable())
        {
            out.push(vm.get_prop(o, &k, &Value::Obj(o))?);
        }
    }
    Ok(Value::Obj(vm.new_array(out)))
}

fn entries(vm: &mut Vm, c: &Call) -> JsResult {
    let o = vm.to_object(&c.arg(0))?;
    let mut out = Vec::new();
    for k in vm.own_keys(o)? {
        if matches!(k, PropKey::Str(_))
            && vm.get_own_checked(o, &k)?.is_some_and(|p| p.enumerable())
        {
            let v = vm.get_prop(o, &k, &Value::Obj(o))?;
            let pair = vm.new_array(vec![k.to_value(), v]);
            out.push(Value::Obj(pair));
        }
    }
    Ok(Value::Obj(vm.new_array(out)))
}

fn assign(vm: &mut Vm, c: &Call) -> JsResult {
    let t = vm.to_object(&c.arg(0))?;
    let obj_proto = vm.realm.object_proto;
    for src in c.args.iter().skip(1) {
        if src.is_nullish() {
            continue;
        }
        let s = vm.to_object(src)?;
        let fast = {
            let to = vm.heap.get(t);
            let t_plain = matches!(to.kind, Kind::Ordinary)
                && !to.lazy
                && to.extensible
                && to.proto == Some(obj_proto);
            if t_plain {
                let op = vm.heap.get(obj_proto);
                let t_empty = to.props.is_empty();
                vm.plain_props(s)
                    .filter(|ps| {
                        ps.iter().all(|(k, p)| {
                            p.flags == WEC
                                && matches!(p.slot, Slot::Data(_))
                                && !op.props.contains(k)
                                && (t_empty
                                    || to.props.get(k).is_none_or(|tp| {
                                        tp.writable() && matches!(tp.slot, Slot::Data(_))
                                    }))
                        })
                    })
                    .map(|ps| (t_empty, ps.clone()))
            } else {
                None
            }
        };
        if let Some((t_empty, ps)) = fast {
            for _ in 0..ps.len() {
                vm.tick()?;
            }
            if t == s {
                continue;
            }
            let tp = &mut vm.heap.get_mut(t).props;
            if t_empty {
                *tp = ps;
            } else {
                for (k, p) in ps.iter() {
                    if let Some(i) = tp.position(k) {
                        *tp.at_mut(i) = p.slot.clone();
                    } else {
                        tp.insert(k.clone(), p.cloned());
                    }
                }
            }
            continue;
        }
        for k in vm.own_keys(s)? {
            // a page controls how many keys there are (F53)
            vm.tick()?;
            let Some(p) = vm.get_own_checked(s, &k)? else {
                continue;
            };
            if !p.enumerable() {
                continue;
            }
            let v = vm.get_prop(s, &k, &Value::Obj(s))?;
            vm.put(&Value::Obj(t), k, v, true)?;
        }
    }
    Ok(Value::Obj(t))
}

fn define_properties_impl(vm: &mut Vm, o: ObjRef, props: &Value) -> Result<(), Value> {
    let p = vm.to_object(props)?;
    let mut descs = Vec::new();
    for k in vm.own_keys(p)? {
        vm.tick()?;
        let Some(pr) = vm.get_own_checked(p, &k)? else {
            continue;
        };
        if !pr.enumerable() {
            continue;
        }
        let dv = vm.get_prop(p, &k, &Value::Obj(p))?;
        descs.push((k, to_desc(vm, &dv)?));
    }
    for (k, d) in descs {
        if !define_from_desc(vm, o, k.clone(), d)? {
            return vm.type_error(format!("Cannot redefine property: {}", key_name(&k)));
        }
    }
    Ok(())
}

fn key_name(k: &PropKey) -> String {
    match k {
        PropKey::Str(s) => s.to_rust(),
        PropKey::Sym(s) => format!(
            "Symbol({})",
            s.desc().map(|d| d.to_rust()).unwrap_or_default()
        ),
    }
}

fn create(vm: &mut Vm, c: &Call) -> JsResult {
    let proto = match c.arg(0) {
        Value::Obj(p) => Some(p),
        Value::Null => None,
        v => {
            let d = vm.describe(&v);
            return vm.type_error(format!(
                "Object prototype may only be an Object or null: {d}"
            ));
        }
    };
    let o = vm.new_object_with_proto(proto);
    let props = c.arg(1);
    if !props.is_undefined() {
        define_properties_impl(vm, o, &props)?;
    }
    Ok(Value::Obj(o))
}

fn define_property(vm: &mut Vm, c: &Call) -> JsResult {
    let Value::Obj(o) = c.arg(0) else {
        return vm.type_error("Object.defineProperty called on non-object");
    };
    let k = vm.to_property_key(&c.arg(1))?;
    let d = to_desc(vm, &c.arg(2))?;
    if !define_from_desc(vm, o, k.clone(), d)? {
        return vm.type_error(format!("Cannot redefine property: {}", key_name(&k)));
    }
    Ok(Value::Obj(o))
}

fn define_properties(vm: &mut Vm, c: &Call) -> JsResult {
    let Value::Obj(o) = c.arg(0) else {
        return vm.type_error("Object.defineProperties called on non-object");
    };
    define_properties_impl(vm, o, &c.arg(1))?;
    Ok(Value::Obj(o))
}

fn get_own_property_names(vm: &mut Vm, c: &Call) -> JsResult {
    let o = vm.to_object(&c.arg(0))?;
    let ks: Vec<Value> = vm
        .own_keys(o)?
        .into_iter()
        .filter(|k| matches!(k, PropKey::Str(_)))
        .map(|k| k.to_value())
        .collect();
    Ok(Value::Obj(vm.new_array(ks)))
}

fn get_own_property_symbols(vm: &mut Vm, c: &Call) -> JsResult {
    let o = vm.to_object(&c.arg(0))?;
    let ks: Vec<Value> = vm
        .own_keys(o)?
        .into_iter()
        .filter(|k| matches!(k, PropKey::Sym(_)))
        .map(|k| k.to_value())
        .collect();
    Ok(Value::Obj(vm.new_array(ks)))
}

fn get_own_property_descriptor(vm: &mut Vm, c: &Call) -> JsResult {
    let o = vm.to_object(&c.arg(0))?;
    let k = vm.to_property_key(&c.arg(1))?;
    match vm.get_own_checked(o, &k)? {
        Some(p) => Ok(from_desc(vm, &p)),
        None => Ok(Value::Undefined),
    }
}

fn get_own_property_descriptors(vm: &mut Vm, c: &Call) -> JsResult {
    let o = vm.to_object(&c.arg(0))?;
    let r = vm.new_object();
    for k in vm.own_keys(o)? {
        if let Some(p) = vm.get_own_checked(o, &k)? {
            let d = from_desc(vm, &p);
            vm.define_data(r, k, d);
        }
    }
    Ok(Value::Obj(r))
}

fn get_prototype_of(vm: &mut Vm, c: &Call) -> JsResult {
    let o = vm.to_object(&c.arg(0))?;
    Ok(vm
        .get_prototype_of(o)?
        .map(Value::Obj)
        .unwrap_or(Value::Null))
}

fn set_prototype_of(vm: &mut Vm, c: &Call) -> JsResult {
    let v = c.arg(0);
    if v.is_nullish() {
        return vm.type_error("Object.setPrototypeOf called on null or undefined");
    }
    let proto = match c.arg(1) {
        Value::Obj(p) => Some(p),
        Value::Null => None,
        _ => return vm.type_error("Object prototype may only be an Object or null"),
    };
    if let Value::Obj(o) = v {
        if !vm.set_prototype_of(o, proto)? {
            return vm.type_error("Cyclic __proto__ value or the object is not extensible");
        }
    }
    Ok(v)
}

/// SetIntegrityLevel through the generic internal methods (proxies).
fn set_integrity_generic(vm: &mut Vm, o: ObjRef, frozen: bool) -> Result<(), Value> {
    if !vm.prevent_extensions(o)? {
        return vm.type_error("Cannot prevent extensions");
    }
    for k in vm.own_keys(o)? {
        let d = if frozen {
            match vm.get_own_checked(o, &k)? {
                None => continue,
                Some(p) => Desc {
                    configurable: Some(false),
                    writable: matches!(p.slot, Slot::Data(_)).then_some(false),
                    ..Desc::default()
                },
            }
        } else {
            Desc {
                configurable: Some(false),
                ..Desc::default()
            }
        };
        if !define_from_desc(vm, o, k.clone(), d)? {
            return vm.type_error(format!("Cannot redefine property: {}", key_name(&k)));
        }
    }
    Ok(())
}

fn set_integrity(vm: &mut Vm, o: ObjRef, frozen: bool) -> Result<(), Value> {
    if vm.is_proxy(o) || matches!(vm.heap.get(o).kind, Kind::Namespace(_)) {
        return set_integrity_generic(vm, o, frozen);
    }
    let keys = vm.own_keys(o)?;
    let is_array = matches!(vm.heap.get(o).kind, Kind::Array(_));
    for k in keys {
        if is_array && (k.as_index().is_some() || k == vm.names.length) {
            continue;
        }
        vm.heap.get_mut(o).props.update_flags(&k, |f, slot| {
            let mut nf = f & !CONFIGURABLE;
            if frozen && matches!(slot, Slot::Data(_)) {
                nf &= !WRITABLE;
            }
            nf
        });
    }
    let ob = vm.heap.get_mut(o);
    ob.extensible = false;
    if is_array {
        ob.len_ro |= frozen;
        ob.elem_flags = if frozen {
            ENUMERABLE
        } else {
            WRITABLE | ENUMERABLE
        };
    }
    Ok(())
}

/// Typed array elements are never configurable-false, so a typed array
/// with elements can't be frozen or sealed; and a frozen view must not be
/// able to change length, so one over a resizable buffer can't be frozen
/// at all (they stay non-extensible).
fn check_typed_array_integrity(vm: &mut Vm, o: ObjRef, frozen: bool) -> Result<(), Value> {
    if let Some(t) = vm.ta_info(o) {
        let fixed = t.length.is_some() && vm.buf(t.buffer).max_len.is_none();
        if vm.ta_len(&t).unwrap_or(0) > 0 || (frozen && !fixed) {
            vm.heap.get_mut(o).extensible = false;
            return vm.type_error("Cannot freeze or seal array buffer views with elements");
        }
    }
    Ok(())
}

fn freeze(vm: &mut Vm, c: &Call) -> JsResult {
    if let Value::Obj(o) = c.arg(0) {
        check_typed_array_integrity(vm, o, true)?;
        set_integrity(vm, o, true)?;
    }
    Ok(c.arg(0))
}

fn seal(vm: &mut Vm, c: &Call) -> JsResult {
    if let Value::Obj(o) = c.arg(0) {
        check_typed_array_integrity(vm, o, false)?;
        set_integrity(vm, o, false)?;
    }
    Ok(c.arg(0))
}

fn test_integrity(vm: &mut Vm, o: ObjRef, frozen: bool) -> Result<bool, Value> {
    if vm.is_extensible(o)? {
        return Ok(false);
    }
    for k in vm.own_keys(o)? {
        if let Some(p) = vm.get_own_checked(o, &k)? {
            if p.configurable() || (frozen && matches!(p.slot, Slot::Data(_)) && p.writable()) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn is_frozen(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Bool(match c.arg(0) {
        Value::Obj(o) => test_integrity(vm, o, true)?,
        _ => true,
    }))
}

fn is_sealed(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Bool(match c.arg(0) {
        Value::Obj(o) => test_integrity(vm, o, false)?,
        _ => true,
    }))
}

fn prevent_extensions(vm: &mut Vm, c: &Call) -> JsResult {
    if let Value::Obj(o) = c.arg(0) {
        if !vm.prevent_extensions(o)? {
            return vm.type_error("Cannot prevent extensions");
        }
    }
    Ok(c.arg(0))
}

fn is_extensible(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Bool(match c.arg(0) {
        Value::Obj(o) => vm.is_extensible(o)?,
        _ => false,
    }))
}

fn is(_vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Bool(c.arg(0).same_value(&c.arg(1))))
}

fn from_entries(vm: &mut Vm, c: &Call) -> JsResult {
    if c.arg(0).is_nullish() {
        return vm.type_error("Object.fromEntries requires an iterable");
    }
    let it = vm.get_iterator(&c.arg(0))?;
    let o = vm.new_object();
    while let Some(e) = vm.iter_step(it)? {
        let r = (|| {
            if !matches!(e, Value::Obj(_)) {
                let d = vm.describe(&e);
                return vm.type_error(format!("Iterator value {d} is not an entry object"));
            }
            let k = vm.get_elem(&e, &Value::Num(0.0))?;
            let v = vm.get_elem(&e, &Value::Num(1.0))?;
            let pk = vm.to_property_key(&k)?;
            vm.define_data(o, pk, v);
            Ok(())
        })();
        if let Err(err) = r {
            let _ = vm.iter_close(it);
            return Err(err);
        }
    }
    Ok(Value::Obj(o))
}

fn has_own(vm: &mut Vm, c: &Call) -> JsResult {
    let o = vm.to_object(&c.arg(0))?;
    let k = vm.to_property_key(&c.arg(1))?;
    Ok(Value::Bool(vm.get_own_checked(o, &k)?.is_some()))
}

fn proto_has_own_property(vm: &mut Vm, c: &Call) -> JsResult {
    let k = vm.to_property_key(&c.arg(0))?;
    let o = vm.to_object(&c.this)?;
    Ok(Value::Bool(vm.get_own_checked(o, &k)?.is_some()))
}

fn proto_is_prototype_of(vm: &mut Vm, c: &Call) -> JsResult {
    let Value::Obj(v) = c.arg(0) else {
        return Ok(Value::Bool(false));
    };
    let o = vm.to_object(&c.this)?;
    let mut cur = vm.get_prototype_of(v)?;
    while let Some(x) = cur {
        if x == o {
            return Ok(Value::Bool(true));
        }
        cur = vm.get_prototype_of(x)?;
    }
    Ok(Value::Bool(false))
}

fn proto_property_is_enumerable(vm: &mut Vm, c: &Call) -> JsResult {
    let k = vm.to_property_key(&c.arg(0))?;
    let o = vm.to_object(&c.this)?;
    Ok(Value::Bool(
        vm.get_own_checked(o, &k)?.is_some_and(|p| p.enumerable()),
    ))
}

/// Object.prototype.toString
pub fn object_to_string(vm: &mut Vm, c: &Call) -> JsResult {
    let tag = match &c.this {
        Value::Undefined | Value::Empty => return Ok(Value::str("[object Undefined]")),
        Value::Null => return Ok(Value::str("[object Null]")),
        v => {
            let o = vm.to_object(v)?;
            let builtin = if vm.is_array(&Value::Obj(o))? {
                "Array"
            } else {
                match &vm.heap.get(o).kind {
                    Kind::Proxy(_) if vm.heap.get(o).is_callable() => "Function",
                    Kind::Closure(_) | Kind::Native(_) | Kind::Bound(_) => "Function",
                    Kind::Error => "Error",
                    Kind::Boolean(_) => "Boolean",
                    Kind::Number(_) => "Number",
                    Kind::String(_) => "String",
                    Kind::Date(_) => "Date",
                    Kind::RegExp(_) => "RegExp",
                    Kind::Arguments(_) => "Arguments",
                    _ => "Object",
                }
            };
            let tk = PropKey::Sym(vm.sym.to_string_tag.clone());
            match vm.get_prop(o, &tk, &Value::Obj(o))? {
                Value::Str(s) => s.to_rust(),
                _ => builtin.to_string(),
            }
        }
    };
    Ok(Value::str(&format!("[object {tag}]")))
}

fn proto_to_locale_string(vm: &mut Vm, c: &Call) -> JsResult {
    let tk = vm.names.to_string.clone();
    let f = vm.get(&c.this, &tk)?;
    vm.call(&f, c.this.clone(), &[])
}

fn proto_value_of(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Obj(vm.to_object(&c.this)?))
}

fn proto_get_proto(vm: &mut Vm, c: &Call) -> JsResult {
    let o = vm.to_object(&c.this)?;
    Ok(vm
        .get_prototype_of(o)?
        .map(Value::Obj)
        .unwrap_or(Value::Null))
}

fn proto_set_proto(vm: &mut Vm, c: &Call) -> JsResult {
    if c.this.is_nullish() {
        return vm.type_error("Object.prototype.__proto__ called on null or undefined");
    }
    let proto = match c.arg(0) {
        Value::Obj(p) => Some(p),
        Value::Null => None,
        _ => return Ok(Value::Undefined),
    };
    if let Value::Obj(o) = &c.this {
        if !vm.set_prototype_of(*o, proto)? {
            return vm.type_error("Cyclic __proto__ value or the object is not extensible");
        }
    }
    Ok(Value::Undefined)
}

pub fn install(vm: &mut Vm) {
    let op = vm.realm.object_proto;
    let ctor = vm.make_ctor("Object", 1, object_ctor, op);
    vm.realm.object_ctor = ctor;
    vm.method(ctor, "keys", 1, keys);
    vm.method(ctor, "values", 1, values);
    vm.method(ctor, "entries", 1, entries);
    vm.method(ctor, "assign", 2, assign);
    vm.method(ctor, "create", 2, create);
    vm.method(ctor, "defineProperty", 3, define_property);
    vm.method(ctor, "defineProperties", 2, define_properties);
    vm.method(ctor, "getOwnPropertyNames", 1, get_own_property_names);
    vm.method(ctor, "getOwnPropertySymbols", 1, get_own_property_symbols);
    vm.method(
        ctor,
        "getOwnPropertyDescriptor",
        2,
        get_own_property_descriptor,
    );
    vm.method(
        ctor,
        "getOwnPropertyDescriptors",
        1,
        get_own_property_descriptors,
    );
    vm.method(ctor, "getPrototypeOf", 1, get_prototype_of);
    vm.method(ctor, "setPrototypeOf", 2, set_prototype_of);
    vm.method(ctor, "freeze", 1, freeze);
    vm.method(ctor, "seal", 1, seal);
    vm.method(ctor, "isFrozen", 1, is_frozen);
    vm.method(ctor, "isSealed", 1, is_sealed);
    vm.method(ctor, "preventExtensions", 1, prevent_extensions);
    vm.method(ctor, "isExtensible", 1, is_extensible);
    vm.method(ctor, "is", 2, is);
    vm.method(ctor, "fromEntries", 1, from_entries);
    vm.method(ctor, "hasOwn", 2, has_own);
    vm.method(op, "hasOwnProperty", 1, proto_has_own_property);
    vm.method(op, "isPrototypeOf", 1, proto_is_prototype_of);
    vm.method(op, "propertyIsEnumerable", 1, proto_property_is_enumerable);
    vm.method(op, "toString", 0, object_to_string);
    vm.method(op, "toLocaleString", 0, proto_to_locale_string);
    vm.method(op, "valueOf", 0, proto_value_of);
    vm.getter(op, "__proto__", proto_get_proto, Some(proto_set_proto));
    let g = vm.global;
    vm.hidden(g, "Object", Value::Obj(ctor));
}
