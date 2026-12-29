//! Map, Set, WeakMap, WeakSet, WeakRef and FinalizationRegistry.
//!
//! Weak collections really are weak: the collector treats WeakMap entries
//! as ephemerons and drops entries (and WeakRef targets) whose keys die.
//! `forEach`, `groupBy` and the set-algebra methods are in the prelude.

use crate::object::*;
use crate::value::*;
use crate::vm::{Call, ErrKind, JsResult, Vm};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Coll {
    Map,
    Set,
    WeakMap,
    WeakSet,
}

impl Coll {
    fn name(self) -> &'static str {
        match self {
            Coll::Map => "Map",
            Coll::Set => "Set",
            Coll::WeakMap => "WeakMap",
            Coll::WeakSet => "WeakSet",
        }
    }
}

fn kind_of(k: &Kind) -> Option<Coll> {
    Some(match k {
        Kind::Map(_) => Coll::Map,
        Kind::Set(_) => Coll::Set,
        Kind::WeakMap(_) => Coll::WeakMap,
        Kind::WeakSet(_) => Coll::WeakSet,
        _ => return None,
    })
}

fn this_coll(vm: &mut Vm, c: &Call, want: Coll, method: &str) -> Result<ObjRef, Value> {
    if let Value::Obj(o) = &c.this {
        if kind_of(&vm.heap.get(*o).kind) == Some(want) {
            return Ok(*o);
        }
    }
    let d = vm.describe(&c.this);
    vm.type_error(format!(
        "Method {}.prototype.{method} called on incompatible receiver {d}",
        want.name()
    ))
}

fn table(vm: &mut Vm, o: ObjRef) -> &mut OrderedMap {
    match &mut vm.heap.get_mut(o).kind {
        Kind::Map(m) | Kind::Set(m) | Kind::WeakMap(m) | Kind::WeakSet(m) => m,
        _ => unreachable!(),
    }
}

/// CanBeHeldWeakly: objects and symbols that aren't from Symbol.for().
pub fn can_be_held_weakly(v: &Value) -> bool {
    match v {
        Value::Obj(_) => true,
        Value::Sym(s) => s.0.registered.is_none(),
        _ => false,
    }
}

fn construct(vm: &mut Vm, c: &Call, which: Coll) -> JsResult {
    let Some(nt) = c.new_target else {
        return vm.type_error(format!("Constructor {} requires 'new'", which.name()));
    };
    let dflt = match which {
        Coll::Map => vm.realm.map_proto,
        Coll::Set => vm.realm.set_proto,
        Coll::WeakMap => vm.realm.weakmap_proto,
        Coll::WeakSet => vm.realm.weakset_proto,
    };
    let proto = vm.proto_from_ctor(nt, dflt)?;
    let t = Box::default();
    let kind = match which {
        Coll::Map => Kind::Map(t),
        Coll::Set => Kind::Set(t),
        Coll::WeakMap => Kind::WeakMap(t),
        Coll::WeakSet => Kind::WeakSet(t),
    };
    let o = vm.alloc(Object::new(Some(proto), kind));
    let ov = Value::Obj(o);
    let iterable = c.arg(0);
    if iterable.is_nullish() {
        return Ok(ov);
    }
    let pair = matches!(which, Coll::Map | Coll::WeakMap);
    let adder = vm.get_str(&ov, if pair { "set" } else { "add" })?;
    if !vm.is_callable(&adder) {
        return vm.type_error(format!(
            "'{}' returned for property '{}' of object '#<{}>' is not a function",
            vm.describe(&adder),
            if pair { "set" } else { "add" },
            which.name()
        ));
    }
    let it = vm.get_iterator(&iterable)?;
    while let Some(item) = vm.iter_step(it)? {
        let r = if pair {
            if !matches!(item, Value::Obj(_)) {
                let d = vm.describe(&item);
                Err(vm.error(
                    ErrKind::Type,
                    format!("Iterator value {d} is not an entry object"),
                ))
            } else {
                vm.get_elem(&item, &Value::Num(0.0))
                    .and_then(|k| vm.get_elem(&item, &Value::Num(1.0)).map(|v| (k, v)))
                    .and_then(|(k, v)| vm.call(&adder, ov.clone(), &[k, v]))
            }
        } else {
            vm.call(&adder, ov.clone(), &[item])
        };
        if let Err(e) = r {
            let _ = vm.iter_close(it);
            return Err(e);
        }
    }
    Ok(ov)
}

fn map_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    construct(vm, c, Coll::Map)
}
fn set_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    construct(vm, c, Coll::Set)
}
fn weakmap_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    construct(vm, c, Coll::WeakMap)
}
fn weakset_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    construct(vm, c, Coll::WeakSet)
}

fn map_get(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_coll(vm, c, Coll::Map, "get")?;
    Ok(table(vm, o)
        .get(&c.arg(0))
        .cloned()
        .unwrap_or(Value::Undefined))
}
fn map_set(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_coll(vm, c, Coll::Map, "set")?;
    table(vm, o).set(c.arg(0), c.arg(1));
    Ok(c.this.clone())
}
fn map_has(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_coll(vm, c, Coll::Map, "has")?;
    Ok(Value::Bool(table(vm, o).has(&c.arg(0))))
}
fn map_delete(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_coll(vm, c, Coll::Map, "delete")?;
    Ok(Value::Bool(table(vm, o).delete(&c.arg(0))))
}
fn map_clear(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_coll(vm, c, Coll::Map, "clear")?;
    table(vm, o).clear();
    Ok(Value::Undefined)
}
fn map_size(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_coll(vm, c, Coll::Map, "size")?;
    Ok(Value::Num(table(vm, o).size as f64))
}

fn iter_of(vm: &mut Vm, c: &Call, which: Coll, kind: IterKind, name: &str) -> JsResult {
    let o = this_coll(vm, c, which, name)?;
    let (st, proto) = if which == Coll::Map {
        (
            IterState::Map {
                obj: o,
                idx: 0,
                kind,
            },
            vm.realm.map_iter_proto,
        )
    } else {
        (
            IterState::Set {
                obj: o,
                idx: 0,
                kind,
            },
            vm.realm.set_iter_proto,
        )
    };
    Ok(Value::Obj(vm.new_iterator(st, proto)))
}

fn map_keys(vm: &mut Vm, c: &Call) -> JsResult {
    iter_of(vm, c, Coll::Map, IterKind::Keys, "keys")
}
fn map_values(vm: &mut Vm, c: &Call) -> JsResult {
    iter_of(vm, c, Coll::Map, IterKind::Values, "values")
}
fn map_entries(vm: &mut Vm, c: &Call) -> JsResult {
    iter_of(vm, c, Coll::Map, IterKind::Entries, "entries")
}

fn set_add(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_coll(vm, c, Coll::Set, "add")?;
    let v = c.arg(0);
    let t = table(vm, o);
    if !t.has(&v) {
        t.set(v.clone(), v);
    }
    Ok(c.this.clone())
}
fn set_has(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_coll(vm, c, Coll::Set, "has")?;
    Ok(Value::Bool(table(vm, o).has(&c.arg(0))))
}
fn set_delete(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_coll(vm, c, Coll::Set, "delete")?;
    Ok(Value::Bool(table(vm, o).delete(&c.arg(0))))
}
fn set_clear(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_coll(vm, c, Coll::Set, "clear")?;
    table(vm, o).clear();
    Ok(Value::Undefined)
}
fn set_size(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_coll(vm, c, Coll::Set, "size")?;
    Ok(Value::Num(table(vm, o).size as f64))
}
fn set_values(vm: &mut Vm, c: &Call) -> JsResult {
    iter_of(vm, c, Coll::Set, IterKind::Values, "values")
}
fn set_entries(vm: &mut Vm, c: &Call) -> JsResult {
    iter_of(vm, c, Coll::Set, IterKind::Entries, "entries")
}

fn weakmap_get(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_coll(vm, c, Coll::WeakMap, "get")?;
    if !can_be_held_weakly(&c.arg(0)) {
        return Ok(Value::Undefined);
    }
    Ok(table(vm, o)
        .get(&c.arg(0))
        .cloned()
        .unwrap_or(Value::Undefined))
}
fn weakmap_set(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_coll(vm, c, Coll::WeakMap, "set")?;
    if !can_be_held_weakly(&c.arg(0)) {
        let d = vm.describe(&c.arg(0));
        return vm.type_error(format!("Invalid value used as weak map key: {d}"));
    }
    table(vm, o).set(c.arg(0), c.arg(1));
    Ok(c.this.clone())
}
fn weakmap_has(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_coll(vm, c, Coll::WeakMap, "has")?;
    Ok(Value::Bool(
        can_be_held_weakly(&c.arg(0)) && table(vm, o).has(&c.arg(0)),
    ))
}
fn weakmap_delete(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_coll(vm, c, Coll::WeakMap, "delete")?;
    Ok(Value::Bool(
        can_be_held_weakly(&c.arg(0)) && table(vm, o).delete(&c.arg(0)),
    ))
}

fn weakset_add(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_coll(vm, c, Coll::WeakSet, "add")?;
    if !can_be_held_weakly(&c.arg(0)) {
        let d = vm.describe(&c.arg(0));
        return vm.type_error(format!("Invalid value used in weak set: {d}"));
    }
    let v = c.arg(0);
    let t = table(vm, o);
    if !t.has(&v) {
        t.set(v, Value::Undefined);
    }
    Ok(c.this.clone())
}
fn weakset_has(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_coll(vm, c, Coll::WeakSet, "has")?;
    Ok(Value::Bool(
        can_be_held_weakly(&c.arg(0)) && table(vm, o).has(&c.arg(0)),
    ))
}
fn weakset_delete(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_coll(vm, c, Coll::WeakSet, "delete")?;
    Ok(Value::Bool(
        can_be_held_weakly(&c.arg(0)) && table(vm, o).delete(&c.arg(0)),
    ))
}

fn weakref_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    let Some(nt) = c.new_target else {
        return vm.type_error("Constructor WeakRef requires 'new'");
    };
    let t = c.arg(0);
    if !can_be_held_weakly(&t) {
        return vm.type_error("WeakRef: invalid target");
    }
    let dflt = vm.realm.weakref_proto;
    let proto = vm.proto_from_ctor(nt, dflt)?;
    // symbols are never collected; keep them in a property instead
    let target = t.as_obj();
    let o = vm.alloc(Object::new(Some(proto), Kind::WeakRef(target)));
    if let Value::Sym(_) = &t {
        let k = vm.names.weakref_target.clone();
        vm.heap.get_mut(o).props.insert(k, Prop::data(t, 0));
    }
    Ok(Value::Obj(o))
}

fn weakref_deref(vm: &mut Vm, c: &Call) -> JsResult {
    if let Value::Obj(o) = &c.this {
        if let Kind::WeakRef(t) = &vm.heap.get(*o).kind {
            if let Some(t) = t {
                return Ok(Value::Obj(*t));
            }
            let k = vm.names.weakref_target.clone();
            return Ok(vm
                .heap
                .get(*o)
                .props
                .get(&k)
                .map(|p| match &p.slot {
                    Slot::Data(v) => v.clone(),
                    _ => Value::Undefined,
                })
                .unwrap_or(Value::Undefined));
        }
    }
    vm.type_error("WeakRef.prototype.deref called on incompatible receiver")
}

fn registry_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    let Some(nt) = c.new_target else {
        return vm.type_error("Constructor FinalizationRegistry requires 'new'");
    };
    if !vm.is_callable(&c.arg(0)) {
        return vm.type_error("FinalizationRegistry: cleanup must be callable");
    }
    let dflt = vm.realm.finalization_registry_proto;
    let proto = vm.proto_from_ctor(nt, dflt)?;
    let o = vm.new_object_with_proto(Some(proto));
    // [[Cells]]: unregister tokens, held weakly. Cleanup callbacks are never
    // called (allowed by the specification), so only tokens are tracked.
    let cells = vm.alloc(Object::new(None, Kind::WeakSet(Box::default())));
    let k = vm.names.fr_cells.clone();
    vm.heap
        .get_mut(o)
        .props
        .insert(k, Prop::data(Value::Obj(cells), 0));
    Ok(Value::Obj(o))
}

/// The [[Cells]] of a FinalizationRegistry receiver.
fn registry_cells(vm: &mut Vm, this: &Value, method: &str) -> Result<ObjRef, Value> {
    if let Value::Obj(o) = this {
        let k = vm.names.fr_cells.clone();
        if let Some(crate::props_map::PropRef {
            slot: Slot::Data(Value::Obj(c)),
            ..
        }) = vm.heap.get(*o).props.get(&k)
        {
            return Ok(*c);
        }
    }
    let d = vm.describe(this);
    vm.type_error(format!(
        "FinalizationRegistry.prototype.{method} called on incompatible receiver {d}"
    ))
}

fn registry_register(vm: &mut Vm, c: &Call) -> JsResult {
    let cells = registry_cells(vm, &c.this, "register")?;
    if !can_be_held_weakly(&c.arg(0)) {
        return vm.type_error("FinalizationRegistry.prototype.register: invalid target");
    }
    if c.arg(0).same_value(&c.arg(1)) {
        return vm.type_error(
            "FinalizationRegistry.prototype.register: target and holdings must not be same",
        );
    }
    let token = c.arg(2);
    if !token.is_undefined() && !can_be_held_weakly(&token) {
        return vm.type_error("FinalizationRegistry.prototype.register: invalid unregister token");
    }
    if !token.is_undefined() && !table(vm, cells).has(&token) {
        table(vm, cells).set(token, Value::Undefined);
    }
    Ok(Value::Undefined)
}

fn registry_unregister(vm: &mut Vm, c: &Call) -> JsResult {
    let cells = registry_cells(vm, &c.this, "unregister")?;
    let token = c.arg(0);
    if !can_be_held_weakly(&token) {
        return vm
            .type_error("FinalizationRegistry.prototype.unregister: invalid unregister token");
    }
    Ok(Value::Bool(table(vm, cells).delete(&token)))
}

fn species(_vm: &mut Vm, c: &Call) -> JsResult {
    Ok(c.this.clone())
}

pub fn install(vm: &mut Vm) {
    let g = vm.global;
    let it = vm.sym.iterator.clone();
    let sp = vm.sym.species.clone();

    // Map
    let mp = vm.realm.map_proto;
    let map = vm.make_ctor("Map", 0, map_ctor, mp);
    vm.method(mp, "get", 1, map_get);
    vm.method(mp, "set", 2, map_set);
    vm.method(mp, "has", 1, map_has);
    vm.method(mp, "delete", 1, map_delete);
    vm.method(mp, "clear", 0, map_clear);
    vm.method(mp, "keys", 0, map_keys);
    vm.method(mp, "values", 0, map_values);
    let entries = vm.method(mp, "entries", 0, map_entries);
    vm.heap.get_mut(mp).props.insert(
        PropKey::Sym(it.clone()),
        Prop::data(Value::Obj(entries), WC),
    );
    vm.getter(mp, "size", map_size, None);
    vm.to_string_tag(mp, "Map");
    let sg = vm.native("get [Symbol.species]", 0, species);
    vm.heap.get_mut(map).props.insert(
        PropKey::Sym(sp.clone()),
        Prop {
            slot: Slot::Accessor(Some(sg), None),
            flags: CONFIGURABLE,
        },
    );
    vm.hidden(g, "Map", Value::Obj(map));

    // Set
    let setp = vm.realm.set_proto;
    let set = vm.make_ctor("Set", 0, set_ctor, setp);
    vm.method(setp, "add", 1, set_add);
    vm.method(setp, "has", 1, set_has);
    vm.method(setp, "delete", 1, set_delete);
    vm.method(setp, "clear", 0, set_clear);
    vm.method(setp, "entries", 0, set_entries);
    let values = vm.method(setp, "values", 0, set_values);
    let (kk, ik) = (PropKey::Str(JsStr::new("keys")), PropKey::Sym(it));
    vm.heap
        .get_mut(setp)
        .props
        .insert(kk, Prop::data(Value::Obj(values), WC));
    vm.heap
        .get_mut(setp)
        .props
        .insert(ik, Prop::data(Value::Obj(values), WC));
    vm.getter(setp, "size", set_size, None);
    vm.to_string_tag(setp, "Set");
    let sg = vm.native("get [Symbol.species]", 0, species);
    vm.heap.get_mut(set).props.insert(
        PropKey::Sym(sp),
        Prop {
            slot: Slot::Accessor(Some(sg), None),
            flags: CONFIGURABLE,
        },
    );
    vm.hidden(g, "Set", Value::Obj(set));

    // WeakMap / WeakSet
    let wmp = vm.realm.weakmap_proto;
    let wm = vm.make_ctor("WeakMap", 0, weakmap_ctor, wmp);
    vm.method(wmp, "get", 1, weakmap_get);
    vm.method(wmp, "set", 2, weakmap_set);
    vm.method(wmp, "has", 1, weakmap_has);
    vm.method(wmp, "delete", 1, weakmap_delete);
    vm.to_string_tag(wmp, "WeakMap");
    vm.hidden(g, "WeakMap", Value::Obj(wm));
    let wsp = vm.realm.weakset_proto;
    let ws = vm.make_ctor("WeakSet", 0, weakset_ctor, wsp);
    vm.method(wsp, "add", 1, weakset_add);
    vm.method(wsp, "has", 1, weakset_has);
    vm.method(wsp, "delete", 1, weakset_delete);
    vm.to_string_tag(wsp, "WeakSet");
    vm.hidden(g, "WeakSet", Value::Obj(ws));

    // WeakRef / FinalizationRegistry
    let wrp = vm.realm.weakref_proto;
    let wr = vm.make_ctor("WeakRef", 1, weakref_ctor, wrp);
    vm.method(wrp, "deref", 0, weakref_deref);
    vm.to_string_tag(wrp, "WeakRef");
    vm.hidden(g, "WeakRef", Value::Obj(wr));
    let frp = vm.realm.finalization_registry_proto;
    let fr = vm.make_ctor("FinalizationRegistry", 1, registry_ctor, frp);
    vm.method(frp, "register", 2, registry_register);
    vm.method(frp, "unregister", 1, registry_unregister);
    vm.to_string_tag(frp, "FinalizationRegistry");
    vm.hidden(g, "FinalizationRegistry", Value::Obj(fr));
}
