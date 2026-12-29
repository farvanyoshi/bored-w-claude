//! The standard library. Native functions live in the submodules; methods
//! that call back into JavaScript (forEach, map, sort, Promise.all, …)
//! are self-hosted in `prelude.js`.

pub mod array;
pub mod arraybuffer;
pub mod base64;
pub mod bigint;
pub mod collections;
pub mod date;
pub mod error;
pub mod function;
pub mod global;
pub mod intl;
pub mod iterators;
pub mod json;
pub mod math;
pub mod number;
pub mod object;
pub mod proxy;
pub mod reflect;
pub mod string;
pub mod symbol;
pub mod typedarray;
pub mod wasm;

use crate::object::*;
use crate::value::*;
use crate::vm::{Call, JsResult, NativeFn, Vm};

fn noop(_vm: &mut Vm, _c: &Call) -> JsResult {
    Ok(Value::Undefined)
}

impl Vm {
    /// A native function object.
    pub fn native(&mut self, name: &str, length: u32, f: NativeFn) -> ObjRef {
        self.native_with_data(name, length, f, Value::Undefined)
    }

    pub fn native_with_data(
        &mut self,
        name: &str,
        length: u32,
        f: NativeFn,
        data: Value,
    ) -> ObjRef {
        let fp = self.realm.function_proto;
        let o = self.heap.alloc(Object::new(
            Some(fp),
            Kind::Native(Box::new(Native {
                f,
                ctor: false,
                data,
            })),
        ));
        let (lk, nk) = (self.names.length.clone(), self.names.name.clone());
        let ob = self.heap.get_mut(o);
        ob.props
            .insert(lk, Prop::data(Value::Num(length as f64), CONFIGURABLE));
        ob.props
            .insert(nk, Prop::data(Value::str(name), CONFIGURABLE));
        o
    }

    /// Define a native method (non-enumerable).
    pub fn method(&mut self, obj: ObjRef, name: &str, length: u32, f: NativeFn) -> ObjRef {
        let m = self.native(name, length, f);
        self.heap.get_mut(obj).props.insert(
            PropKey::Str(JsStr::new(name)),
            Prop::data(Value::Obj(m), WC),
        );
        m
    }

    pub fn method_sym(
        &mut self,
        obj: ObjRef,
        sym: Sym,
        name: &str,
        length: u32,
        f: NativeFn,
    ) -> ObjRef {
        let m = self.native(name, length, f);
        self.heap
            .get_mut(obj)
            .props
            .insert(PropKey::Sym(sym), Prop::data(Value::Obj(m), WC));
        m
    }

    /// Define an accessor with a native getter (and optional setter).
    pub fn getter(&mut self, obj: ObjRef, name: &str, get: NativeFn, set: Option<NativeFn>) {
        let g = self.native(&format!("get {name}"), 0, get);
        let s = set.map(|f| self.native(&format!("set {name}"), 1, f));
        self.heap.get_mut(obj).props.insert(
            PropKey::Str(JsStr::new(name)),
            Prop {
                slot: Slot::Accessor(Some(g), s),
                flags: CONFIGURABLE,
            },
        );
    }

    /// A native constructor wired to `proto`.
    pub fn make_ctor(&mut self, name: &str, length: u32, f: NativeFn, proto: ObjRef) -> ObjRef {
        let c = self.native(name, length, f);
        if let Kind::Native(n) = &mut self.heap.get_mut(c).kind {
            n.ctor = true;
        }
        let (pk, ck) = (self.names.prototype.clone(), self.names.constructor.clone());
        self.heap
            .get_mut(c)
            .props
            .insert(pk, Prop::data(Value::Obj(proto), 0));
        self.heap
            .get_mut(proto)
            .props
            .insert(ck, Prop::data(Value::Obj(c), WC));
        c
    }

    pub fn to_string_tag(&mut self, obj: ObjRef, tag: &str) {
        let k = PropKey::Sym(self.sym.to_string_tag.clone());
        self.heap
            .get_mut(obj)
            .props
            .insert(k, Prop::data(Value::str(tag), CONFIGURABLE));
    }

    /// A read-only, non-enumerable, non-configurable property.
    pub fn constant(&mut self, obj: ObjRef, name: &str, v: Value) {
        self.heap
            .get_mut(obj)
            .props
            .insert(PropKey::Str(JsStr::new(name)), Prop::data(v, 0));
    }

    /// `this` as an object of a given kind check.
    pub fn this_obj(&mut self, c: &Call) -> Result<ObjRef, Value> {
        self.to_object(&c.this)
    }
}

/// Allocate the realm's prototype objects, then install every module.
pub fn install(vm: &mut Vm) {
    let op = vm.heap.alloc(Object::new(None, Kind::Ordinary));
    let fp = vm.heap.alloc(Object::new(
        Some(op),
        Kind::Native(Box::new(Native {
            f: noop,
            ctor: false,
            data: Value::Undefined,
        })),
    ));
    vm.realm.object_proto = op;
    vm.realm.function_proto = fp;
    let ord = |vm: &mut Vm, proto: ObjRef| vm.heap.alloc(Object::new(Some(proto), Kind::Ordinary));
    vm.realm.array_proto = vm
        .heap
        .alloc(Object::new(Some(op), Kind::Array(Vec::new())));
    vm.realm.string_proto = vm
        .heap
        .alloc(Object::new(Some(op), Kind::String(JsStr::empty())));
    vm.realm.number_proto = vm.heap.alloc(Object::new(Some(op), Kind::Number(0.0)));
    vm.realm.boolean_proto = vm.heap.alloc(Object::new(Some(op), Kind::Boolean(false)));
    vm.realm.symbol_proto = ord(vm, op);
    vm.realm.bigint_proto = ord(vm, op);
    vm.realm.error_proto = ord(vm, op);
    let ep = vm.realm.error_proto;
    vm.realm.type_error_proto = ord(vm, ep);
    vm.realm.range_error_proto = ord(vm, ep);
    vm.realm.syntax_error_proto = ord(vm, ep);
    vm.realm.reference_error_proto = ord(vm, ep);
    vm.realm.eval_error_proto = ord(vm, ep);
    vm.realm.uri_error_proto = ord(vm, ep);
    vm.realm.aggregate_error_proto = ord(vm, ep);
    vm.realm.suppressed_error_proto = ord(vm, ep);
    vm.realm.iterator_proto = ord(vm, op);
    let ip = vm.realm.iterator_proto;
    vm.realm.array_iter_proto = ord(vm, ip);
    vm.realm.string_iter_proto = ord(vm, ip);
    vm.realm.map_iter_proto = ord(vm, ip);
    vm.realm.set_iter_proto = ord(vm, ip);
    vm.realm.regexp_string_iter_proto = ord(vm, ip);
    vm.realm.generator_proto = ord(vm, ip);
    vm.realm.generator_function_proto = ord(vm, fp);
    vm.realm.async_function_proto = ord(vm, fp);
    vm.realm.async_generator_function_proto = ord(vm, fp);
    vm.realm.async_generator_proto = ord(vm, op);
    vm.realm.promise_proto = ord(vm, op);
    vm.realm.map_proto = ord(vm, op);
    vm.realm.set_proto = ord(vm, op);
    vm.realm.weakmap_proto = ord(vm, op);
    vm.realm.weakset_proto = ord(vm, op);
    vm.realm.regexp_proto = ord(vm, op);
    vm.realm.date_proto = ord(vm, op);
    vm.realm.arraybuffer_proto = ord(vm, op);
    vm.realm.weakref_proto = ord(vm, op);
    vm.realm.finalization_registry_proto = ord(vm, op);
    vm.global = ord(vm, op);
    let g = vm.global;
    vm.hidden(g, "globalThis", Value::Obj(g));

    object::install(vm);
    function::install(vm);
    symbol::install(vm);
    error::install(vm);
    iterators::install(vm);
    array::install(vm);
    string::install(vm);
    crate::regexp::install(vm);
    collections::install(vm);
    date::install(vm);
    reflect::install(vm);
    proxy::install(vm);
    number::install(vm);
    bigint::install(vm);
    math::install(vm);
    json::install(vm);
    crate::promise::install(vm);
    arraybuffer::install(vm);
    typedarray::install(vm);
    base64::install(vm);
    global::install(vm);
    intl::install(vm);
    wasm::install(vm);
    crate::prelude::install(vm);
}
