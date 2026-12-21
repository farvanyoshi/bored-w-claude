//! Proxy exotic objects: the constructor, `Proxy.revocable`, and the
//! generic internal methods (`get_prototype_of`, `is_extensible`, …) that
//! dispatch to a proxy's traps and check the invariants of the
//! specification (ECMA-262 10.5). Ordinary objects take the same entry
//! points, so builtins call these and never look at `Object::proto` or
//! `Object::extensible` of an object that might be a proxy.

use super::object::{define_from_desc, to_desc, Desc};
use crate::fxhash::FxHashSet;
use crate::object::*;
use crate::value::*;
use crate::vm::{truthy, Call, ErrKind, JsResult, Vm};

/// FromPropertyDescriptor for a possibly partial descriptor.
fn desc_to_object(vm: &mut Vm, d: &Desc) -> Value {
    let o = vm.new_object();
    let fields: [(&str, Option<Value>); 6] = [
        ("value", d.value.clone()),
        ("writable", d.writable.map(Value::Bool)),
        ("get", d.get.clone()),
        ("set", d.set.clone()),
        ("enumerable", d.enumerable.map(Value::Bool)),
        ("configurable", d.configurable.map(Value::Bool)),
    ];
    for (n, v) in fields {
        if let Some(v) = v {
            vm.define_data(o, PropKey::Str(JsStr::new(n)), v);
        }
    }
    Value::Obj(o)
}

/// IsCompatiblePropertyDescriptor.
fn is_compatible(ext: bool, d: &Desc, cur: Option<&Prop>) -> bool {
    let Some(cur) = cur else { return ext };
    if !cur.configurable() {
        if d.configurable == Some(true) {
            return false;
        }
        if d.enumerable.is_some_and(|e| e != cur.enumerable()) {
            return false;
        }
        let is_acc = d.get.is_some() || d.set.is_some();
        let is_data = d.value.is_some() || d.writable.is_some();
        match &cur.slot {
            Slot::Data(v) => {
                if is_acc {
                    return false;
                }
                if !cur.writable() {
                    if d.writable == Some(true) {
                        return false;
                    }
                    if d.value.as_ref().is_some_and(|nv| !nv.same_value(v)) {
                        return false;
                    }
                }
            }
            Slot::Accessor(g, s) => {
                if is_data {
                    return false;
                }
                let same = |a: &Option<Value>, b: &Option<ObjRef>| match a {
                    None => true,
                    Some(v) => v.as_obj() == *b,
                };
                if !same(&d.get, g) || !same(&d.set, s) {
                    return false;
                }
            }
        }
    }
    true
}

/// The key as a property key, if it is one (list elements of `ownKeys`).
fn key_of(v: &Value) -> Option<PropKey> {
    match v {
        Value::Str(s) => Some(PropKey::Str(s.clone())),
        Value::Sym(s) => Some(PropKey::Sym(s.clone())),
        _ => None,
    }
}

pub fn is_private(k: &PropKey) -> bool {
    matches!(k, PropKey::Sym(s) if s.is_private())
}

impl Vm {
    fn proxy_guard(&mut self) -> Result<crate::stack::Entry, Value> {
        let e = crate::stack::Entry::new();
        if !crate::stack::ok() {
            return self.throw(ErrKind::Range, crate::stack::MESSAGE);
        }
        Ok(e)
    }

    /// The target, handler and (when there is one) the trap `name`.
    fn proxy_trap(
        &mut self,
        p: ObjRef,
        name: &str,
    ) -> Result<(ObjRef, ObjRef, Option<Value>), Value> {
        let Kind::Proxy(d) = &self.heap.get(p).kind else {
            unreachable!("kelp: not a proxy")
        };
        let (Some(t), Some(h)) = (d.target, d.handler) else {
            return self.type_error(format!(
                "Cannot perform '{name}' on a proxy that has been revoked"
            ));
        };
        let f = self.get_prop(h, &PropKey::Str(JsStr::new(name)), &Value::Obj(h))?;
        if f.is_nullish() {
            return Ok((t, h, None));
        }
        if !self.is_callable(&f) {
            let d = self.describe(&f);
            return self.type_error(format!("{d} is not a function (proxy trap '{name}')"));
        }
        Ok((t, h, Some(f)))
    }

    pub fn is_proxy(&self, o: ObjRef) -> bool {
        matches!(self.heap.get(o).kind, Kind::Proxy(_))
    }

    /// `[[GetPrototypeOf]]`.
    pub fn get_prototype_of(&mut self, o: ObjRef) -> Result<Option<ObjRef>, Value> {
        if !self.is_proxy(o) {
            return Ok(self.heap.get(o).proto);
        }
        let _g = self.proxy_guard()?;
        let (t, h, trap) = self.proxy_trap(o, "getPrototypeOf")?;
        let Some(trap) = trap else {
            return self.get_prototype_of(t);
        };
        let r = self.call(&trap, Value::Obj(h), &[Value::Obj(t)])?;
        let proto = match r {
            Value::Obj(p) => Some(p),
            Value::Null => None,
            _ => {
                return self
                    .type_error("'getPrototypeOf' on proxy: trap returned neither object nor null")
            }
        };
        if self.is_extensible(t)? {
            return Ok(proto);
        }
        if self.get_prototype_of(t)? != proto {
            return self.type_error(
                "'getPrototypeOf' on proxy: proxy target is non-extensible but the trap did not return its actual prototype",
            );
        }
        Ok(proto)
    }

    /// `[[SetPrototypeOf]]`.
    pub fn set_prototype_of(&mut self, o: ObjRef, proto: Option<ObjRef>) -> Result<bool, Value> {
        if !self.is_proxy(o) {
            if self.heap.get(o).proto == proto {
                return Ok(true);
            }
            if !self.heap.get(o).extensible || o == self.realm.object_proto {
                return Ok(false);
            }
            let mut cur = proto;
            while let Some(x) = cur {
                if x == o {
                    return Ok(false);
                }
                if self.is_proxy(x) {
                    break;
                }
                cur = self.heap.get(x).proto;
            }
            self.heap.get_mut(o).proto = proto;
            return Ok(true);
        }
        let _g = self.proxy_guard()?;
        let (t, h, trap) = self.proxy_trap(o, "setPrototypeOf")?;
        let Some(trap) = trap else {
            return self.set_prototype_of(t, proto);
        };
        let pv = proto.map(Value::Obj).unwrap_or(Value::Null);
        let r = self.call(&trap, Value::Obj(h), &[Value::Obj(t), pv])?;
        if !truthy(&r) {
            return Ok(false);
        }
        if self.is_extensible(t)? {
            return Ok(true);
        }
        if self.get_prototype_of(t)? != proto {
            return self.type_error(
                "'setPrototypeOf' on proxy: trap returned truish for setting a new prototype on the non-extensible proxy target",
            );
        }
        Ok(true)
    }

    /// `[[IsExtensible]]`.
    pub fn is_extensible(&mut self, o: ObjRef) -> Result<bool, Value> {
        if !self.is_proxy(o) {
            return Ok(self.heap.get(o).extensible);
        }
        let _g = self.proxy_guard()?;
        let (t, h, trap) = self.proxy_trap(o, "isExtensible")?;
        let Some(trap) = trap else {
            return self.is_extensible(t);
        };
        let r = truthy(&self.call(&trap, Value::Obj(h), &[Value::Obj(t)])?);
        if r != self.is_extensible(t)? {
            return self.type_error(format!(
                "'isExtensible' on proxy: trap result does not reflect extensibility of proxy target (which is '{}')",
                !r
            ));
        }
        Ok(r)
    }

    /// `[[PreventExtensions]]`.
    pub fn prevent_extensions(&mut self, o: ObjRef) -> Result<bool, Value> {
        if !self.is_proxy(o) {
            if let Some(t) = self.ta_info(o) {
                // a view over a resizable buffer can change length
                let fixed = t.length.is_some() && self.buf(t.buffer).max_len.is_none();
                if !fixed {
                    return Ok(false);
                }
            }
            self.heap.get_mut(o).extensible = false;
            return Ok(true);
        }
        let _g = self.proxy_guard()?;
        let (t, h, trap) = self.proxy_trap(o, "preventExtensions")?;
        let Some(trap) = trap else {
            return self.prevent_extensions(t);
        };
        let r = truthy(&self.call(&trap, Value::Obj(h), &[Value::Obj(t)])?);
        if r && self.is_extensible(t)? {
            return self.type_error(
                "'preventExtensions' on proxy: trap returned truish but the proxy target is extensible",
            );
        }
        Ok(r)
    }

    /// `[[GetOwnProperty]]` of a proxy.
    pub fn proxy_get_own(&mut self, o: ObjRef, key: &PropKey) -> Result<Option<Prop>, Value> {
        let _g = self.proxy_guard()?;
        let (t, h, trap) = self.proxy_trap(o, "getOwnPropertyDescriptor")?;
        let Some(trap) = trap else {
            return self.get_own_checked(t, key);
        };
        let r = self.call(&trap, Value::Obj(h), &[Value::Obj(t), key.to_value()])?;
        if !matches!(r, Value::Obj(_) | Value::Undefined) {
            return self.type_error(
                "'getOwnPropertyDescriptor' on proxy: trap returned neither object nor undefined",
            );
        }
        let target_desc = self.get_own_checked(t, key)?;
        if r.is_undefined() {
            let Some(td) = target_desc else {
                return Ok(None);
            };
            if !td.configurable() {
                return self.type_error(
                    "'getOwnPropertyDescriptor' on proxy: trap returned undefined for a non-configurable property",
                );
            }
            if !self.is_extensible(t)? {
                return self.type_error(
                    "'getOwnPropertyDescriptor' on proxy: trap returned undefined for a property of a non-extensible target",
                );
            }
            return Ok(None);
        }
        let ext = self.is_extensible(t)?;
        let d = to_desc(self, &r)?;
        // CompletePropertyDescriptor
        let is_acc = d.get.is_some() || d.set.is_some();
        let mut flags = 0;
        if d.enumerable == Some(true) {
            flags |= ENUMERABLE;
        }
        if d.configurable == Some(true) {
            flags |= CONFIGURABLE;
        }
        let fobj = |v: &Option<Value>| v.as_ref().and_then(|x| x.as_obj());
        let result = if is_acc {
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
        };
        if !is_compatible(ext, &d, target_desc.as_ref()) {
            return self.type_error(
                "'getOwnPropertyDescriptor' on proxy: trap returned a descriptor incompatible with the target property",
            );
        }
        if !result.configurable() {
            match &target_desc {
                Some(td) if !td.configurable() => {}
                _ => {
                    return self.type_error(
                        "'getOwnPropertyDescriptor' on proxy: trap reported non-configurability for a property that is configurable or missing on the target",
                    )
                }
            }
            if matches!(result.slot, Slot::Data(_)) && !result.writable() {
                if let Some(td) = &target_desc {
                    if td.writable() {
                        return self.type_error(
                            "'getOwnPropertyDescriptor' on proxy: trap reported non-writable for a property that is writable on the target",
                        );
                    }
                }
            }
        }
        Ok(Some(result))
    }

    /// `[[DefineOwnProperty]]` of a proxy.
    pub fn proxy_define(&mut self, o: ObjRef, key: PropKey, d: Desc) -> Result<bool, Value> {
        let _g = self.proxy_guard()?;
        let (t, h, trap) = self.proxy_trap(o, "defineProperty")?;
        let Some(trap) = trap else {
            return define_from_desc(self, t, key, d);
        };
        let dobj = desc_to_object(self, &d);
        let r = self.call(&trap, Value::Obj(h), &[Value::Obj(t), key.to_value(), dobj])?;
        if !truthy(&r) {
            return Ok(false);
        }
        let td = self.get_own_checked(t, &key)?;
        let ext = self.is_extensible(t)?;
        let setting_non_config = d.configurable == Some(false);
        match &td {
            None => {
                if !ext {
                    return self.type_error(
                        "'defineProperty' on proxy: trap returned truish for adding a property to the non-extensible proxy target",
                    );
                }
                if setting_non_config {
                    return self.type_error(
                        "'defineProperty' on proxy: trap returned truish for defining non-configurable property which is not an own property of the proxy target",
                    );
                }
            }
            Some(td) => {
                if !is_compatible(ext, &d, Some(td)) {
                    return self.type_error(
                        "'defineProperty' on proxy: trap returned truish for adding a property that is incompatible with the existing property in the proxy target",
                    );
                }
                if setting_non_config && td.configurable() {
                    return self.type_error(
                        "'defineProperty' on proxy: trap returned truish for defining non-configurable property which is configurable in the proxy target",
                    );
                }
                if matches!(td.slot, Slot::Data(_))
                    && !td.configurable()
                    && td.writable()
                    && d.writable == Some(false)
                {
                    return self.type_error(
                        "'defineProperty' on proxy: trap returned truish for defining non-configurable property which cannot be non-writable",
                    );
                }
            }
        }
        Ok(true)
    }

    /// `[[HasProperty]]` of a proxy.
    pub fn proxy_has(&mut self, o: ObjRef, key: &PropKey) -> Result<bool, Value> {
        let _g = self.proxy_guard()?;
        let (t, h, trap) = self.proxy_trap(o, "has")?;
        let Some(trap) = trap else {
            return self.has_property(t, key);
        };
        let r = truthy(&self.call(&trap, Value::Obj(h), &[Value::Obj(t), key.to_value()])?);
        if !r {
            if let Some(td) = self.get_own_checked(t, key)? {
                if !td.configurable() {
                    return self.type_error(
                        "'has' on proxy: trap returned falsish for a non-configurable property of the proxy target",
                    );
                }
                if !self.is_extensible(t)? {
                    return self.type_error(
                        "'has' on proxy: trap returned falsish for a property of a non-extensible proxy target",
                    );
                }
            }
        }
        Ok(r)
    }

    /// `[[Get]]` of a proxy.
    pub fn proxy_get(&mut self, o: ObjRef, key: &PropKey, receiver: &Value) -> JsResult {
        let _g = self.proxy_guard()?;
        let (t, h, trap) = self.proxy_trap(o, "get")?;
        let Some(trap) = trap else {
            return self.get_prop(t, key, receiver);
        };
        let r = self.call(
            &trap,
            Value::Obj(h),
            &[Value::Obj(t), key.to_value(), receiver.clone()],
        )?;
        if let Some(td) = self.get_own_checked(t, key)? {
            if !td.configurable() {
                match &td.slot {
                    Slot::Data(v) if !td.writable() && !r.same_value(v) => {
                        return self.type_error(
                            "'get' on proxy: property is a read-only and non-configurable data property on the proxy target but the proxy did not return its actual value",
                        );
                    }
                    Slot::Accessor(None, _) if !r.is_undefined() => {
                        return self.type_error(
                            "'get' on proxy: property is a non-configurable accessor property on the proxy target and does not have a getter function, but the trap did not return 'undefined'",
                        );
                    }
                    _ => {}
                }
            }
        }
        Ok(r)
    }

    /// `[[Set]]` of a proxy.
    pub fn proxy_set(
        &mut self,
        o: ObjRef,
        key: PropKey,
        val: Value,
        receiver: &Value,
    ) -> Result<bool, Value> {
        let _g = self.proxy_guard()?;
        let (t, h, trap) = self.proxy_trap(o, "set")?;
        let Some(trap) = trap else {
            return self.set_prop(t, key, val, receiver);
        };
        let r = self.call(
            &trap,
            Value::Obj(h),
            &[Value::Obj(t), key.to_value(), val.clone(), receiver.clone()],
        )?;
        if !truthy(&r) {
            return Ok(false);
        }
        if let Some(td) = self.get_own_checked(t, &key)? {
            if !td.configurable() {
                match &td.slot {
                    Slot::Data(v) if !td.writable() && !val.same_value(v) => {
                        return self.type_error(
                            "'set' on proxy: trap returned truish for property which exists in the proxy target as a non-configurable and non-writable data property with a different value",
                        );
                    }
                    Slot::Accessor(_, None) => {
                        return self.type_error(
                            "'set' on proxy: trap returned truish for property which exists in the proxy target as a non-configurable and non-writable accessor property without a setter",
                        );
                    }
                    _ => {}
                }
            }
        }
        Ok(true)
    }

    /// `[[Delete]]` of a proxy.
    pub fn proxy_delete(&mut self, o: ObjRef, key: &PropKey) -> Result<bool, Value> {
        let _g = self.proxy_guard()?;
        let (t, h, trap) = self.proxy_trap(o, "deleteProperty")?;
        let Some(trap) = trap else {
            return self.delete_prop(t, key);
        };
        let r = truthy(&self.call(&trap, Value::Obj(h), &[Value::Obj(t), key.to_value()])?);
        if !r {
            return Ok(false);
        }
        let Some(td) = self.get_own_checked(t, key)? else {
            return Ok(true);
        };
        if !td.configurable() {
            return self.type_error(
                "'deleteProperty' on proxy: trap returned truish for property which is non-configurable in the proxy target",
            );
        }
        if !self.is_extensible(t)? {
            return self.type_error(
                "'deleteProperty' on proxy: trap returned truish for property but the proxy target is non-extensible",
            );
        }
        Ok(true)
    }

    /// `[[OwnPropertyKeys]]` of a proxy.
    pub fn proxy_own_keys(&mut self, o: ObjRef) -> Result<Vec<PropKey>, Value> {
        let _g = self.proxy_guard()?;
        let (t, h, trap) = self.proxy_trap(o, "ownKeys")?;
        let Some(trap) = trap else {
            return self.own_keys(t);
        };
        let r = self.call(&trap, Value::Obj(h), &[Value::Obj(t)])?;
        if !matches!(r, Value::Obj(_)) {
            return self.type_error("CreateListFromArrayLike called on non-object");
        }
        let n = self.length_of(&r)?;
        let mut keys: Vec<PropKey> = Vec::new();
        let mut seen: FxHashSet<PropKey> = crate::fxhash::set();
        for i in 0..n {
            self.tick()?;
            let v = self.get_elem(&r, &Value::Num(i as f64))?;
            let Some(k) = key_of(&v) else {
                let d = self.describe(&v);
                return self.type_error(format!("{d} is not a valid property name"));
            };
            if !seen.insert(k.clone()) {
                return self.type_error("'ownKeys' on proxy: trap returned duplicate entries");
            }
            keys.push(k);
        }
        let ext = self.is_extensible(t)?;
        let target_keys = self.own_keys(t)?;
        let mut configurable = Vec::new();
        let mut nonconfigurable = Vec::new();
        for k in target_keys {
            match self.get_own_checked(t, &k)? {
                Some(p) if !p.configurable() => nonconfigurable.push(k),
                _ => configurable.push(k),
            }
        }
        if ext && nonconfigurable.is_empty() {
            return Ok(keys);
        }
        let mut unchecked = seen;
        for k in &nonconfigurable {
            if !unchecked.remove(k) {
                return self.type_error(
                    "'ownKeys' on proxy: trap result did not include a non-configurable key of the target",
                );
            }
        }
        if ext {
            return Ok(keys);
        }
        for k in &configurable {
            if !unchecked.remove(k) {
                return self.type_error(
                    "'ownKeys' on proxy: trap result did not include all keys of the non-extensible target",
                );
            }
        }
        if !unchecked.is_empty() {
            return self.type_error(
                "'ownKeys' on proxy: trap returned extra keys but proxy target is non-extensible",
            );
        }
        Ok(keys)
    }

    /// `[[Call]]` of a proxy.
    pub fn proxy_call(&mut self, o: ObjRef, this: Value, args: &[Value]) -> JsResult {
        let _g = self.proxy_guard()?;
        let (t, h, trap) = self.proxy_trap(o, "apply")?;
        let Some(trap) = trap else {
            return self.call(&Value::Obj(t), this, args);
        };
        let arr = self.new_array(args.to_vec());
        self.call(
            &trap,
            Value::Obj(h),
            &[Value::Obj(t), this, Value::Obj(arr)],
        )
    }

    /// `[[Construct]]` of a proxy.
    pub fn proxy_construct(&mut self, o: ObjRef, args: &[Value], nt: ObjRef) -> JsResult {
        let _g = self.proxy_guard()?;
        let (t, h, trap) = self.proxy_trap(o, "construct")?;
        let Some(trap) = trap else {
            return self.construct(&Value::Obj(t), args, Some(nt));
        };
        let arr = self.new_array(args.to_vec());
        let r = self.call(
            &trap,
            Value::Obj(h),
            &[Value::Obj(t), Value::Obj(arr), Value::Obj(nt)],
        )?;
        if !matches!(r, Value::Obj(_)) {
            return self.type_error("proxy [[Construct]] must return an object");
        }
        Ok(r)
    }

    /// IsArray: sees through proxies (a revoked one throws).
    pub fn is_array(&mut self, v: &Value) -> Result<bool, Value> {
        let mut cur = v.clone();
        loop {
            let Value::Obj(o) = &cur else {
                return Ok(false);
            };
            match &self.heap.get(*o).kind {
                Kind::Array(_) => return Ok(true),
                Kind::Proxy(p) => match p.target {
                    Some(t) => cur = Value::Obj(t),
                    None => {
                        return self.type_error(
                            "Cannot perform 'IsArray' on a proxy that has been revoked",
                        )
                    }
                },
                _ => return Ok(false),
            }
        }
    }

    /// `[[DefineOwnProperty]]` as `CreateDataProperty` on any object.
    pub fn create_data_property(
        &mut self,
        o: ObjRef,
        key: PropKey,
        v: Value,
    ) -> Result<bool, Value> {
        let d = Desc {
            value: Some(v),
            writable: Some(true),
            enumerable: Some(true),
            configurable: Some(true),
            ..Desc::default()
        };
        define_from_desc(self, o, key, d)
    }
}

fn proxy_create(vm: &mut Vm, target: &Value, handler: &Value) -> Result<ObjRef, Value> {
    let (Value::Obj(t), Value::Obj(h)) = (target, handler) else {
        return vm.type_error("Cannot create proxy with a non-object as target or handler");
    };
    let (callable, ctor) = (vm.is_callable(target), vm.is_constructor(target));
    Ok(vm.heap.alloc(Object::new(
        None,
        Kind::Proxy(Box::new(ProxyData {
            target: Some(*t),
            handler: Some(*h),
            callable,
            ctor,
        })),
    )))
}

fn proxy_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    if c.new_target.is_none() {
        return vm.type_error("Constructor Proxy requires 'new'");
    }
    Ok(Value::Obj(proxy_create(vm, &c.arg(0), &c.arg(1))?))
}

fn revoke(vm: &mut Vm, c: &Call) -> JsResult {
    let Kind::Native(n) = &mut vm.heap.get_mut(c.callee).kind else {
        return Ok(Value::Undefined);
    };
    let data = std::mem::replace(&mut n.data, Value::Null);
    if let Value::Obj(p) = data {
        if let Kind::Proxy(d) = &mut vm.heap.get_mut(p).kind {
            d.target = None;
            d.handler = None;
        }
    }
    Ok(Value::Undefined)
}

fn revocable(vm: &mut Vm, c: &Call) -> JsResult {
    let p = proxy_create(vm, &c.arg(0), &c.arg(1))?;
    let r = vm.native_with_data("", 0, revoke, Value::Obj(p));
    let out = vm.new_object();
    vm.define_data(out, PropKey::Str(JsStr::new("proxy")), Value::Obj(p));
    vm.define_data(out, PropKey::Str(JsStr::new("revoke")), Value::Obj(r));
    Ok(Value::Obj(out))
}

pub fn install(vm: &mut Vm) {
    let ctor = vm.native("Proxy", 2, proxy_ctor);
    if let Kind::Native(n) = &mut vm.heap.get_mut(ctor).kind {
        n.ctor = true;
    }
    vm.method(ctor, "revocable", 2, revocable);
    let g = vm.global;
    vm.hidden(g, "Proxy", Value::Obj(ctor));
}
