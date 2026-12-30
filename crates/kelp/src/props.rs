//! Property access: `[[GetOwnProperty]]`, `[[Get]]`, `[[Set]]`,
//! `[[DefineOwnProperty]]`, `[[Delete]]`, `[[HasProperty]]` and
//! `[[OwnPropertyKeys]]`, including array, string and (lazy) function
//! exotics.

use crate::binary::canonical_numeric;
use crate::builtins::object::Desc;
use crate::builtins::proxy::is_private;
use crate::object::*;
use crate::value::*;
use crate::vm::{ErrKind, JsResult, Vm};

/// Largest index kept in an array's dense element vector.
const MAX_DENSE: usize = 50_000_000;

impl Vm {
    fn is_lazy_key(key: &PropKey) -> bool {
        matches!(key, PropKey::Str(s) if s.eq_str("name") || s.eq_str("length") || s.eq_str("prototype"))
    }

    pub fn get_own(&mut self, o: ObjRef, key: &PropKey) -> Option<Prop> {
        if matches!(self.heap.get(o).kind, Kind::Host(_)) {
            if let Some(i) = key.as_index() {
                if let Some(v) = self.list_item(o, i as usize) {
                    return Some(Prop::data(v, ENUMERABLE | CONFIGURABLE));
                }
            }
        }
        if self.heap.get(o).lazy && Self::is_lazy_key(key) {
            self.materialize(o);
        }
        let obj = self.heap.get(o);
        match &obj.kind {
            Kind::Arguments(Some(_)) => {
                if let Some((env, slot)) = self.mapped_argument(o, key) {
                    let Kind::Env(e) = &self.heap.get(env).kind else {
                        unreachable!("argument map")
                    };
                    let v = e.slots[slot].clone();
                    let flags = self.heap.get(o).props.get(key)?.flags;
                    return Some(Prop::data(v, flags));
                }
            }
            Kind::Array(el) => {
                if let Some(i) = key.as_index() {
                    if let Some(v) = el.get(i as usize) {
                        if !matches!(v, Value::Empty) {
                            return Some(Prop::data(v.clone(), obj.elem_flags));
                        }
                    }
                } else if *key == self.names.length {
                    let w = if obj.len_ro { 0 } else { WRITABLE };
                    return Some(Prop::data(Value::Num(el.len() as f64), w));
                }
            }
            Kind::String(s) => {
                if let Some(i) = key.as_index() {
                    if (i as usize) < s.len() {
                        return Some(Prop::data(
                            Value::Str(s.slice(i as usize, i as usize + 1)),
                            ENUMERABLE,
                        ));
                    }
                } else if *key == self.names.length {
                    return Some(Prop::data(Value::Num(s.len() as f64), 0));
                }
            }
            Kind::TypedArray(_) => {
                if let Some(n) = canonical_numeric(key) {
                    return match self.ta_get_numeric(o, n) {
                        Value::Undefined => None,
                        v => Some(Prop::data(v, WEC)),
                    };
                }
            }
            Kind::Namespace(m) => {
                let m = *m;
                if let PropKey::Str(k) = key {
                    if obj.props.get(key).is_some() {
                        // an export still in its dead zone reads as undefined
                        // here; `get_prop` throws for it
                        let v = match self.namespace_value(m, k) {
                            Some(Value::Empty) | None => Value::Undefined,
                            Some(v) => v,
                        };
                        return Some(Prop::data(v, WRITABLE | ENUMERABLE));
                    }
                }
            }
            _ => {}
        }
        obj.props.get(key).map(|p| p.cloned())
    }

    /// `[[GetOwnProperty]]` as the specification has it: a module
    /// namespace throws a ReferenceError for an export that is still
    /// uninitialised (`get_own` shows it as `undefined`).
    pub fn get_own_checked(&mut self, o: ObjRef, key: &PropKey) -> Result<Option<Prop>, Value> {
        if matches!(self.heap.get(o).kind, Kind::Proxy(_)) && !is_private(key) {
            return self.proxy_get_own(o, key);
        }
        if let (Kind::Namespace(m), PropKey::Str(k)) = (&self.heap.get(o).kind, key) {
            let m = *m;
            if let Some(Value::Empty) = self.namespace_value(m, k) {
                return self.throw(
                    ErrKind::Reference,
                    format!("Cannot access '{k}' before initialization"),
                );
            }
        }
        Ok(self.get_own(o, key))
    }

    /// PrivateGet: only the object itself has the element.
    fn private_get(&mut self, o: ObjRef, key: &PropKey, receiver: &Value) -> JsResult {
        match self.heap.get(o).props.get(key).map(|p| p.slot.clone()) {
            Some(Slot::Data(v)) => Ok(v),
            Some(Slot::Accessor(Some(g), _)) => self.call(&Value::Obj(g), receiver.clone(), &[]),
            Some(Slot::Accessor(None, _)) => self.type_error("Private accessor has no getter"),
            None => self.private_missing("read", "from", key),
        }
    }

    fn private_set(
        &mut self,
        o: ObjRef,
        key: PropKey,
        val: Value,
        receiver: &Value,
    ) -> Result<bool, Value> {
        match self.heap.get(o).props.get(&key).map(|p| p.cloned()) {
            Some(p) => match p.slot {
                Slot::Data(_) if !p.writable() => self.type_error("Private method is not writable"),
                Slot::Data(_) => {
                    if let Some(q) = self.heap.get_mut(o).props.get_slot_mut(&key) {
                        *q = Slot::Data(val);
                    }
                    Ok(true)
                }
                Slot::Accessor(_, Some(s)) => {
                    self.call(&Value::Obj(s), receiver.clone(), &[val])?;
                    Ok(true)
                }
                Slot::Accessor(_, None) => self.type_error("Private accessor has no setter"),
            },
            None => self.private_missing("write", "to", &key),
        }
    }

    fn private_missing<T>(&mut self, verb: &str, prep: &str, key: &PropKey) -> Result<T, Value> {
        let d = match key {
            PropKey::Sym(s) => s.desc().map(|d| d.to_rust()).unwrap_or_default(),
            _ => String::new(),
        };
        self.type_error(format!(
            "Cannot {verb} private member {d} {prep} an object whose class did not declare it"
        ))
    }

    /// `[[Get]]` on an object with `receiver` for accessors.
    pub fn get_prop(&mut self, o: ObjRef, key: &PropKey, receiver: &Value) -> JsResult {
        if is_private(key) {
            return self.private_get(o, key, receiver);
        }
        let mut cur = Some(o);
        let mut depth = 0;
        while let Some(c) = cur {
            // fast path: ordinary own data property
            {
                let obj = self.heap.get(c);
                if !obj.lazy
                    && matches!(
                        obj.kind,
                        Kind::Ordinary | Kind::Closure(_) | Kind::Native(_) | Kind::Error
                    )
                {
                    if let Some(p) = obj.props.get(key) {
                        return match &p.slot {
                            Slot::Data(v) => Ok(v.clone()),
                            Slot::Accessor(Some(g), _) => {
                                let g = *g;
                                self.call(&Value::Obj(g), receiver.clone(), &[])
                            }
                            Slot::Accessor(None, _) => Ok(Value::Undefined),
                        };
                    }
                    cur = obj.proto;
                    depth += 1;
                    if depth > 10_000 {
                        break;
                    }
                    continue;
                }
            }
            if matches!(self.heap.get(c).kind, Kind::Proxy(_)) && !is_private(key) {
                return self.proxy_get(c, key, receiver);
            }
            if let (Kind::Namespace(m), PropKey::Str(k)) = (&self.heap.get(c).kind, key) {
                let m = *m;
                if let Some(Value::Empty) = self.namespace_value(m, k) {
                    return self.throw(
                        ErrKind::Reference,
                        format!("Cannot access '{k}' before initialization"),
                    );
                }
            }
            if matches!(self.heap.get(c).kind, Kind::TypedArray(_)) {
                // integer-indexed exotic [[Get]]: no prototype lookup
                if let Some(n) = canonical_numeric(key) {
                    return Ok(self.ta_get_numeric(c, n));
                }
            }
            if let Some(p) = self.get_own(c, key) {
                return match p.slot {
                    Slot::Data(v) => Ok(v),
                    Slot::Accessor(Some(g), _) => self.call(&Value::Obj(g), receiver.clone(), &[]),
                    Slot::Accessor(None, _) => Ok(Value::Undefined),
                };
            }
            if c == o && self.named_get.is_some() {
                if let (Kind::Host(h), PropKey::Str(k)) = (&self.heap.get(c).kind, key) {
                    if h.legacy_named() {
                        let (f, k) = (self.named_get.unwrap(), k.clone());
                        let v = self.call(
                            &Value::Obj(f),
                            Value::Undefined,
                            &[Value::Obj(c), Value::Str(k)],
                        )?;
                        if !matches!(v, Value::Undefined) {
                            return Ok(v);
                        }
                    }
                }
            }
            cur = self.heap.get(c).proto;
            depth += 1;
            if depth > 10_000 {
                break;
            }
        }
        Ok(Value::Undefined)
    }

    pub fn proto_of_primitive(&self, v: &Value) -> Option<ObjRef> {
        match v {
            Value::Str(_) => Some(self.realm.string_proto),
            Value::Num(_) => Some(self.realm.number_proto),
            Value::Bool(_) => Some(self.realm.boolean_proto),
            Value::Sym(_) => Some(self.realm.symbol_proto),
            Value::BigInt(_) => Some(self.realm.bigint_proto),
            _ => None,
        }
    }

    fn key_desc(key: &PropKey) -> String {
        match key {
            PropKey::Str(s) => s.to_rust(),
            PropKey::Sym(s) => format!(
                "Symbol({})",
                s.desc().map(|d| d.to_rust()).unwrap_or_default()
            ),
        }
    }

    /// `[[Get]]` on any value.
    pub fn get(&mut self, v: &Value, key: &PropKey) -> JsResult {
        match v {
            Value::Obj(o) => self.get_prop(*o, key, v),
            Value::Str(s) => {
                if *key == self.names.length {
                    return Ok(Value::Num(s.len() as f64));
                }
                if let Some(i) = key.as_index() {
                    if (i as usize) < s.len() {
                        return Ok(Value::Str(s.slice(i as usize, i as usize + 1)));
                    }
                }
                let p = self.realm.string_proto;
                self.get_prop(p, key, v)
            }
            Value::Num(_) | Value::Bool(_) | Value::Sym(_) | Value::BigInt(_) => {
                let p = self.proto_of_primitive(v).unwrap();
                self.get_prop(p, key, v)
            }
            Value::Undefined | Value::Null | Value::Empty => {
                let what = if let Value::Null = v {
                    "null"
                } else {
                    "undefined"
                };
                self.type_error(format!(
                    "Cannot read properties of {what} (reading '{}')",
                    Self::key_desc(key)
                ))
            }
        }
    }

    pub fn get_str(&mut self, v: &Value, key: &str) -> JsResult {
        self.get(v, &PropKey::Str(JsStr::new(key)))
    }

    /// `obj[key]` with fast paths for arrays and strings.
    /// The number keys of a host list can't be written.
    pub(crate) fn is_list_index(&self, o: ObjRef, key: &PropKey) -> bool {
        matches!(&self.heap.get(o).kind, Kind::Host(h) if h.items().is_some())
            && key.as_index().is_some()
    }

    /// The elements of host list `o`, up to date.
    pub fn list_items(&mut self, o: ObjRef) -> Option<&[Value]> {
        let Kind::Host(h) = &self.heap.get(o).kind else {
            return None;
        };
        h.items()?;
        if let Some(f) = self.fresh_list {
            f(self, o);
        }
        match &self.heap.get(o).kind {
            Kind::Host(h) => h.items(),
            _ => None,
        }
    }

    fn list_item(&mut self, o: ObjRef, i: usize) -> Option<Value> {
        self.list_items(o)?.get(i).cloned()
    }

    pub fn get_elem(&mut self, v: &Value, k: &Value) -> JsResult {
        if let Value::Num(n) = k {
            let i = *n as usize;
            if i as f64 == *n {
                match v {
                    Value::Obj(o) => {
                        if let Kind::Array(el) = &self.heap.get(*o).kind {
                            if let Some(x) = el.get(i) {
                                if !matches!(x, Value::Empty) {
                                    return Ok(x.clone());
                                }
                            }
                        } else if let Some(x) = self.ta_fast_get(*o, i) {
                            return Ok(x);
                        } else if let Some(x) = self.list_item(*o, i) {
                            return Ok(x);
                        }
                    }
                    Value::Str(s) if i < s.len() => {
                        return Ok(Value::Str(s.slice(i, i + 1)));
                    }
                    _ => {}
                }
            }
        }
        if v.is_nullish() || matches!(v, Value::Empty) {
            let kd = match k {
                Value::Str(s) => s.to_rust(),
                other => self.describe(other),
            };
            let what = if let Value::Null = v {
                "null"
            } else {
                "undefined"
            };
            return self.type_error(format!("Cannot read properties of {what} (reading '{kd}')"));
        }
        let pk = self.to_property_key(k)?;
        self.get(v, &pk)
    }

    /// OrdinarySet. Ok(false) when the assignment is refused.
    pub fn set_prop(
        &mut self,
        o: ObjRef,
        key: PropKey,
        val: Value,
        receiver: &Value,
    ) -> Result<bool, Value> {
        if matches!(self.heap.get(o).kind, Kind::Namespace(_)) {
            // module namespaces are read-only views
            return Ok(false);
        }
        if is_private(&key) {
            return self.private_set(o, key, val, receiver);
        }
        let recv = receiver.as_obj();
        let mut val = val;
        let mut cur = Some(o);
        let mut depth = 0;
        while let Some(c) = cur {
            let obj = self.heap.get(c);
            if c != o && matches!(obj.kind, Kind::Namespace(_)) {
                return Ok(false);
            }
            if matches!(obj.kind, Kind::Proxy(_)) {
                return self.proxy_set(c, key, val, receiver);
            }
            if matches!(obj.kind, Kind::Ordinary) && !obj.lazy && !obj.props.contains(&key) {
                cur = obj.proto;
                depth += 1;
                if depth > 10_000 {
                    break;
                }
                continue;
            }
            if matches!(self.heap.get(c).kind, Kind::TypedArray(_)) {
                if let Some(n) = canonical_numeric(&key) {
                    if Some(c) == recv {
                        self.ta_set_numeric(c, n, &val)?;
                        return Ok(true);
                    }
                    if !self.ta_is_valid(c, n) {
                        return Ok(true);
                    }
                }
            }
            if let Some(p) = self.get_own(c, &key) {
                match p.slot {
                    Slot::Data(_) => {
                        if !p.writable() {
                            return Ok(false);
                        }
                        if Some(c) == recv {
                            if key == self.names.length
                                && matches!(self.heap.get(c).kind, Kind::Array(_))
                            {
                                val = Value::Num(self.array_length_value(&val)?);
                            }
                            return Ok(self.define_own(
                                c,
                                key,
                                Prop {
                                    slot: Slot::Data(val),
                                    flags: p.flags,
                                },
                            ));
                        }
                        break;
                    }
                    Slot::Accessor(_, Some(s)) => {
                        self.call(&Value::Obj(s), receiver.clone(), &[val])?;
                        return Ok(true);
                    }
                    Slot::Accessor(_, None) => return Ok(false),
                }
            }
            cur = self.heap.get(c).proto;
            depth += 1;
            if depth > 10_000 {
                break;
            }
        }
        let Some(r) = recv else { return Ok(false) };
        if matches!(self.heap.get(r).kind, Kind::Proxy(_)) {
            // the receiver is a proxy: its [[GetOwnProperty]] and
            // [[DefineOwnProperty]] traps decide
            return match self.get_own_checked(r, &key)? {
                Some(p) => match p.slot {
                    Slot::Accessor(..) => Ok(false),
                    Slot::Data(_) if !p.writable() => Ok(false),
                    Slot::Data(_) => {
                        let d = Desc {
                            value: Some(val),
                            ..Desc::default()
                        };
                        self.proxy_define(r, key, d)
                    }
                },
                None => self.create_data_property(r, key, val),
            };
        }
        if let Some(p) = self.get_own_checked(r, &key)? {
            if matches!(self.heap.get(r).kind, Kind::Namespace(_)) {
                return Ok(false);
            }
            return match p.slot {
                Slot::Accessor(..) => Ok(false),
                Slot::Data(_) => {
                    if !p.writable() {
                        return Ok(false);
                    }
                    Ok(self.define_own(
                        r,
                        key,
                        Prop {
                            slot: Slot::Data(val),
                            flags: p.flags,
                        },
                    ))
                }
            };
        }
        if matches!(self.heap.get(r).kind, Kind::Namespace(_)) || !self.heap.get(r).extensible {
            return Ok(false);
        }
        Ok(self.define_own(r, key, Prop::data(val, WEC)))
    }

    /// ArraySetLength's coercion: the value is coerced twice (observable),
    /// and a RangeError unless it is a uint32.
    pub fn array_length_value(&mut self, v: &Value) -> Result<f64, Value> {
        let n = self.to_uint32(v)? as f64;
        if n != self.to_number(v)? {
            return self.throw(ErrKind::Range, "Invalid array length");
        }
        Ok(n)
    }

    /// `v.key = val` (PutValue).
    pub fn put(&mut self, v: &Value, key: PropKey, val: Value, strict: bool) -> Result<(), Value> {
        let ok = match v {
            Value::Obj(o) => self.set_prop(*o, key.clone(), val, v)?,
            Value::Undefined | Value::Null | Value::Empty => {
                let what = if let Value::Null = v {
                    "null"
                } else {
                    "undefined"
                };
                return self.type_error(format!(
                    "Cannot set properties of {what} (setting '{}')",
                    Self::key_desc(&key)
                ));
            }
            prim => {
                let p = self.proto_of_primitive(prim).unwrap();
                self.set_prop(p, key.clone(), val, v)?
            }
        };
        if !ok && strict {
            let d = self.describe(v);
            return self.type_error(format!(
                "Cannot assign to read only property '{}' of {d}",
                Self::key_desc(&key)
            ));
        }
        Ok(())
    }

    /// `obj[key] = val` with a fast path for dense arrays.
    pub fn set_elem(
        &mut self,
        v: &Value,
        k: &Value,
        val: Value,
        strict: bool,
    ) -> Result<(), Value> {
        if let (Value::Obj(o), Value::Num(n)) = (v, k) {
            let i = *n as usize;
            if i as f64 == *n {
                if let (Kind::TypedArray(t), Value::Num(_)) = (&self.heap.get(*o).kind, &val) {
                    if !t.kind.is_bigint() {
                        self.ta_write(*o, i, &val);
                        return Ok(());
                    }
                }
                let (ap, pi) = (self.realm.array_proto, self.proto_indexed);
                let obj = self.heap.get_mut(*o);
                if obj.elem_flags == WEC {
                    // growing or filling a hole must consult the prototypes
                    let plain = !pi && !obj.len_ro && obj.proto == Some(ap);
                    let ext = obj.extensible;
                    if let Kind::Array(el) = &mut obj.kind {
                        if i < el.len() && !matches!(el[i], Value::Empty) {
                            el[i] = val;
                            return Ok(());
                        }
                        if i == el.len() && ext && plain {
                            el.push(val);
                            return Ok(());
                        }
                    }
                }
            }
        }
        if v.is_nullish() {
            return self.type_error("Cannot set properties of null or undefined");
        }
        let pk = self.to_property_key(k)?;
        self.put(v, pk, val, strict)
    }

    /// The parameter `arguments[key]` aliases, if it still does.
    fn mapped_argument(&self, o: ObjRef, key: &PropKey) -> Option<(ObjRef, usize)> {
        let Kind::Arguments(Some(m)) = &self.heap.get(o).kind else {
            return None;
        };
        let slot = (*m.slots.get(key.as_index()? as usize)?)?;
        Some((m.env, slot as usize))
    }

    fn unmap_argument(&mut self, o: ObjRef, key: &PropKey) {
        if let Kind::Arguments(Some(m)) = &mut self.heap.get_mut(o).kind {
            if let Some(s) = key.as_index().and_then(|i| m.slots.get_mut(i as usize)) {
                *s = None;
            }
        }
    }

    /// `[[DefineOwnProperty]]` (descriptor already complete).
    pub fn define_own(&mut self, o: ObjRef, key: PropKey, p: Prop) -> bool {
        if self.is_list_index(o, &key) {
            return false;
        }
        // a mapped argument writes through to its parameter, and stops being
        // mapped once it is no longer a writable data property
        if let Some((env, slot)) = self.mapped_argument(o, &key) {
            let allowed = self.heap.get(o).props.get(&key).is_some_and(|old| {
                old.configurable() || (!p.configurable() && p.enumerable() == old.enumerable())
            });
            if allowed {
                // the stored value may be stale: the parameter holds it
                if let Kind::Env(e) = &mut self.heap.get_mut(env).kind {
                    let current = e.slots[slot].clone();
                    if let Slot::Data(v) = &p.slot {
                        e.slots[slot] = v.clone();
                    }
                    if let Some(old) = self.heap.get_mut(o).props.get_slot_mut(&key) {
                        *old = Slot::Data(current);
                    }
                }
                if !matches!(p.slot, Slot::Data(_)) || !p.writable() {
                    self.unmap_argument(o, &key);
                }
            }
        }
        // any new key must follow the lazily-created name/length/prototype
        if self.heap.get(o).lazy {
            self.materialize(o);
        }
        if (o == self.realm.array_proto || o == self.realm.object_proto) && key.as_index().is_some()
        {
            self.proto_indexed = true;
        }
        if matches!(self.heap.get(o).kind, Kind::TypedArray(_)) {
            if let Some(n) = canonical_numeric(&key) {
                // integer-indexed exotic [[DefineOwnProperty]] (a complete
                // descriptor; partial ones go through define_from_desc)
                if !self.ta_is_valid(o, n) || p.flags != WEC {
                    return false;
                }
                let Slot::Data(v) = p.slot else { return false };
                return self.ta_set_numeric(o, n, &v).is_ok();
            }
        }
        let is_length = key == self.names.length;
        let obj = self.heap.get_mut(o);
        let ext = obj.extensible;
        let elem_flags = obj.elem_flags;
        let len_ro = obj.len_ro;
        if let Kind::Array(el) = &mut obj.kind {
            if let Some(i) = key.as_index() {
                let i = i as usize;
                if i < MAX_DENSE {
                    if i >= el.len() && (!ext || len_ro) {
                        return false;
                    }
                    match p.slot {
                        Slot::Data(v) if p.flags == elem_flags && !obj.props.contains(&key) => {
                            if elem_flags & WRITABLE == 0
                                && i < el.len()
                                && !matches!(el[i], Value::Empty)
                            {
                                return false;
                            }
                            if i >= el.len() {
                                el.resize(i, Value::Empty);
                                el.push(v);
                            } else {
                                el[i] = v;
                            }
                            return true;
                        }
                        slot => {
                            // an element with its own attributes lives in props
                            if i >= el.len() {
                                el.resize(i + 1, Value::Empty);
                            } else {
                                el[i] = Value::Empty;
                            }
                            obj.props.insert(
                                key,
                                Prop {
                                    slot,
                                    flags: p.flags,
                                },
                            );
                            return true;
                        }
                    }
                }
            } else if is_length {
                if let Slot::Data(Value::Num(n)) = &p.slot {
                    let n = *n;
                    if n >= 0.0 && n.fract() == 0.0 && n <= u32::MAX as f64 {
                        if len_ro && n as usize != el.len() {
                            return false;
                        }
                        let mut n = n as usize;
                        let mut blocked = false;
                        if n < el.len() {
                            // deletion stops at the last non-configurable element
                            let stale: Vec<(PropKey, usize, bool)> = obj
                                .props
                                .keys()
                                .iter()
                                .filter_map(|k| {
                                    let i = k.as_index()? as usize;
                                    (i >= n).then(|| {
                                        (
                                            k.clone(),
                                            i,
                                            obj.props.get(k).is_some_and(|p| !p.configurable()),
                                        )
                                    })
                                })
                                .collect();
                            if let Some(m) = stale.iter().filter(|s| s.2).map(|s| s.1).max() {
                                n = m + 1;
                                blocked = true;
                            }
                            el.truncate(n);
                            for (k, i, _) in stale {
                                if i >= n {
                                    obj.props.remove(&k);
                                }
                            }
                        } else if n <= MAX_DENSE {
                            el.resize(n, Value::Empty);
                        }
                        if p.flags & WRITABLE == 0 {
                            obj.len_ro = true;
                        }
                        return !blocked;
                    }
                }
                return false;
            }
        }
        if let Kind::String(s) = &obj.kind {
            if key
                .as_index()
                .map(|i| (i as usize) < s.len())
                .unwrap_or(false)
                || is_length
            {
                return false;
            }
        }
        if let Some(i) = obj.props.position(&key) {
            let ex_flags = obj.props.flags_at(i);
            let ex_slot = obj.props.at(i);
            if ex_flags & CONFIGURABLE == 0 {
                // a complete descriptor may not flip configurable or enumerable
                if p.configurable() || p.enumerable() != (ex_flags & ENUMERABLE != 0) {
                    return false;
                }
                return match (ex_slot, &p.slot) {
                    (Slot::Data(_), Slot::Data(_)) if ex_flags & WRITABLE != 0 => {
                        let nf = (ex_flags & !WRITABLE) | (p.flags & WRITABLE);
                        obj.props.set_at(
                            i,
                            Prop {
                                slot: p.slot,
                                flags: nf,
                            },
                        );
                        true
                    }
                    (Slot::Data(a), Slot::Data(b)) => a.same_value(b) && p.flags & WRITABLE == 0,
                    _ => false,
                };
            }
            obj.props.set_at(i, p);
            return true;
        }
        if !ext {
            return false;
        }
        obj.props.insert(key, p);
        true
    }

    pub fn define_data(&mut self, o: ObjRef, key: PropKey, v: Value) -> bool {
        self.define_own(o, key, Prop::data(v, WEC))
    }

    /// Add a getter or setter, keeping the other half of an accessor.
    pub fn define_accessor(
        &mut self,
        o: ObjRef,
        key: PropKey,
        f: Option<ObjRef>,
        is_get: bool,
        enumerable: bool,
    ) {
        let existing = self.get_own(o, &key);
        let (mut g, mut s) = match existing.map(|p| p.slot) {
            Some(Slot::Accessor(g, s)) => (g, s),
            _ => (None, None),
        };
        if is_get {
            g = f;
        } else {
            s = f;
        }
        let flags = CONFIGURABLE | if enumerable { ENUMERABLE } else { 0 };
        let props = &mut self.heap.get_mut(o).props;
        if let Some(i) = props.position(&key) {
            props.set_at(
                i,
                Prop {
                    slot: Slot::Accessor(g, s),
                    flags,
                },
            );
            return;
        }
        self.define_own(
            o,
            key,
            Prop {
                slot: Slot::Accessor(g, s),
                flags,
            },
        );
    }

    /// `[[Delete]]`.
    pub fn delete_prop(&mut self, o: ObjRef, key: &PropKey) -> Result<bool, Value> {
        if matches!(self.heap.get(o).kind, Kind::Proxy(_)) && !is_private(key) {
            return self.proxy_delete(o, key);
        }
        let deleted = self.ordinary_delete(o, key);
        if deleted {
            self.unmap_argument(o, key);
        }
        Ok(deleted)
    }

    fn ordinary_delete(&mut self, o: ObjRef, key: &PropKey) -> bool {
        if self.is_list_index(o, key) && self.has_own(o, key) {
            return false;
        }
        if self.heap.get(o).lazy && Self::is_lazy_key(key) {
            self.materialize(o);
        }
        if matches!(self.heap.get(o).kind, Kind::TypedArray(_)) {
            if let Some(n) = canonical_numeric(key) {
                return !self.ta_is_valid(o, n);
            }
        }
        let is_length = *key == self.names.length;
        let obj = self.heap.get_mut(o);
        let ef = obj.elem_flags;
        match &mut obj.kind {
            Kind::Array(el) => {
                if let Some(i) = key.as_index() {
                    if (i as usize) < el.len() && !matches!(el[i as usize], Value::Empty) {
                        if ef & CONFIGURABLE == 0 {
                            return false;
                        }
                        el[i as usize] = Value::Empty;
                        return true;
                    }
                } else if is_length {
                    return false;
                }
            }
            Kind::String(s)
                if (key
                    .as_index()
                    .map(|i| (i as usize) < s.len())
                    .unwrap_or(false)
                    || is_length) =>
            {
                return false;
            }
            _ => {}
        }
        match obj.props.get(key) {
            Some(p) if !p.configurable() => false,
            Some(_) => {
                obj.props.remove(key);
                obj.args_dense = 0;
                true
            }
            None => true,
        }
    }

    pub fn delete_value(&mut self, v: &Value, key: &PropKey, strict: bool) -> Result<bool, Value> {
        match v {
            Value::Obj(o) => {
                let r = self.delete_prop(*o, key)?;
                if !r && strict {
                    let d = self.describe(v);
                    return self.type_error(format!(
                        "Cannot delete property '{}' of {d}",
                        Self::key_desc(key)
                    ));
                }
                Ok(r)
            }
            Value::Undefined | Value::Null | Value::Empty => {
                self.type_error("Cannot convert undefined or null to object")
            }
            Value::Str(s) => Ok(!(key
                .as_index()
                .map(|i| (i as usize) < s.len())
                .unwrap_or(false)
                || *key == self.names.length)),
            _ => Ok(true),
        }
    }

    /// Is `k` the number of an element of the array `o`?
    pub(crate) fn has_element(&self, o: ObjRef, k: &Value) -> bool {
        let (Kind::Array(el), Value::Num(n)) = (&self.heap.get(o).kind, k) else {
            return false;
        };
        let i = *n as usize;
        i as f64 == *n && !matches!(el.get(i), None | Some(Value::Empty))
    }

    /// Define element `k` of the array `o` at once, if that needs no more
    /// than writing or appending it.
    pub(crate) fn define_element(&mut self, o: ObjRef, k: &Value, v: &Value) -> bool {
        let obj = self.heap.get_mut(o);
        let plain = obj.elem_flags == WEC && obj.extensible && !obj.len_ro;
        let (true, Kind::Array(el), Value::Num(n)) = (plain, &mut obj.kind, k) else {
            return false;
        };
        let i = *n as usize;
        if i as f64 != *n || i > el.len() || i >= MAX_DENSE {
            return false;
        }
        match el.get_mut(i) {
            None => el.push(v.clone()),
            Some(Value::Empty) => return false,
            Some(e) => *e = v.clone(),
        }
        true
    }

    pub fn has_own(&mut self, o: ObjRef, key: &PropKey) -> bool {
        self.get_own(o, key).is_some()
    }

    /// `[[HasProperty]]`.
    pub fn has_property(&mut self, o: ObjRef, key: &PropKey) -> Result<bool, Value> {
        if is_private(key) {
            return Ok(self.heap.get(o).props.contains(key));
        }
        let mut cur = Some(o);
        let mut depth = 0;
        while let Some(c) = cur {
            if matches!(self.heap.get(c).kind, Kind::Proxy(_)) {
                return self.proxy_has(c, key);
            }
            if matches!(self.heap.get(c).kind, Kind::TypedArray(_)) {
                if let Some(n) = canonical_numeric(key) {
                    return Ok(self.ta_is_valid(c, n));
                }
            }
            if self.get_own(c, key).is_some() {
                return Ok(true);
            }
            cur = self.heap.get(c).proto;
            depth += 1;
            if depth > 10_000 {
                break;
            }
        }
        Ok(false)
    }

    /// `[[OwnPropertyKeys]]`: integer keys ascending, then strings, then
    /// symbols, each in insertion order. Private names are hidden.
    pub fn own_keys(&mut self, o: ObjRef) -> Result<Vec<PropKey>, Value> {
        if matches!(self.heap.get(o).kind, Kind::Proxy(_)) {
            return self.proxy_own_keys(o);
        }
        let (idx, named) = self.own_key_parts(o);
        let mut out = Vec::with_capacity(idx.len() + named.len());
        for i in idx {
            // a page controls how many keys there are (F53)
            self.tick()?;
            out.push(PropKey::index(i));
        }
        out.extend(named);
        Ok(out)
    }

    pub(crate) fn ordinary_own_keys(&mut self, o: ObjRef) -> Vec<PropKey> {
        let (idx, named) = self.own_key_parts(o);
        idx.into_iter().map(PropKey::index).chain(named).collect()
    }

    /// The integer keys, sorted, and then the other keys in order.
    fn own_key_parts(&mut self, o: ObjRef) -> (Vec<u32>, Vec<PropKey>) {
        if self.heap.get(o).lazy {
            self.materialize(o);
        }
        let mut idx: Vec<u32> = match self.list_items(o) {
            Some(l) => (0..l.len() as u32).collect(),
            None => Vec::new(),
        };
        let obj = self.heap.get(o);
        let mut strs: Vec<PropKey> = Vec::new();
        let mut syms: Vec<PropKey> = Vec::new();
        match &obj.kind {
            Kind::Array(el) => {
                for (i, v) in el.iter().enumerate() {
                    if !matches!(v, Value::Empty) {
                        idx.push(i as u32);
                    }
                }
                strs.push(self.names.length.clone());
            }
            Kind::String(s) => {
                idx.extend(0..s.len() as u32);
                strs.push(self.names.length.clone());
            }
            Kind::TypedArray(t) => {
                let n = self.ta_len(t).unwrap_or(0);
                idx.extend(0..n as u32);
            }
            _ => {}
        }
        for k in obj.props.keys() {
            match k {
                PropKey::Str(s) => match s.as_index() {
                    Some(i) => idx.push(i),
                    None => strs.push(k.clone()),
                },
                PropKey::Sym(s) => {
                    if !s.is_private() {
                        syms.push(k.clone());
                    }
                }
            }
        }
        idx.sort_unstable();
        idx.dedup();
        strs.extend(syms);
        (idx, strs)
    }

    /// The properties of an object that has no others, in their order: a
    /// plain object without number-like or symbol keys.
    pub fn plain_props(&self, o: ObjRef) -> Option<&PropMap> {
        let obj = self.heap.get(o);
        let plain = matches!(obj.kind, Kind::Ordinary)
            && !obj.lazy
            && (obj.props.keys().iter())
                .all(|k| matches!(k, PropKey::Str(s) if s.as_index().is_none()));
        plain.then_some(&obj.props)
    }

    /// Copy own enumerable properties of `src` onto `target` (object spread).
    pub fn copy_data_props(
        &mut self,
        target: ObjRef,
        src: &Value,
        excluded: &[PropKey],
    ) -> Result<(), Value> {
        match src {
            Value::Obj(s) => {
                let s = *s;
                let plain = self.plain_props(s).filter(|ps| {
                    let mut all = ps.iter();
                    all.all(|(_, p)| p.flags == WEC && matches!(p.slot, Slot::Data(_)))
                });
                if let Some(ps) = plain {
                    let to = self.heap.get(target);
                    if excluded.is_empty() && self.is_plain(target) && to.props.is_empty() {
                        let ps = ps.clone();
                        for _ in 0..ps.len() {
                            self.tick()?;
                        }
                        self.heap.get_mut(target).props = ps;
                        return Ok(());
                    }
                    let ps: Vec<(PropKey, Value)> = (ps.iter())
                        .filter(|(k, _)| !excluded.contains(k))
                        .filter_map(|(k, p)| match &p.slot {
                            Slot::Data(v) => Some((k.clone(), v.clone())),
                            _ => None,
                        })
                        .collect();
                    for (k, v) in ps {
                        self.tick()?;
                        self.define_data(target, k, v);
                    }
                    return Ok(());
                }
                for k in self.own_keys(s)? {
                    // a page controls how many keys there are (F53)
                    self.tick()?;
                    if excluded.contains(&k) {
                        continue;
                    }
                    let Some(p) = self.get_own_checked(s, &k)? else {
                        continue;
                    };
                    if !p.enumerable() {
                        continue;
                    }
                    let v = match p.slot {
                        Slot::Data(v) if !self.is_proxy(s) => v,
                        _ => self.get_prop(s, &k, src)?,
                    };
                    self.define_data(target, k, v);
                }
            }
            Value::Str(st) => {
                for i in 0..st.len() {
                    let k = PropKey::index(i as u32);
                    if !excluded.contains(&k) {
                        self.define_data(target, k, Value::Str(st.slice(i, i + 1)));
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Length of an array-like (`ToLength(obj.length)`).
    pub fn length_of(&mut self, v: &Value) -> Result<usize, Value> {
        if let Value::Obj(o) = v {
            if let Kind::Array(el) = &self.heap.get(*o).kind {
                return Ok(el.len());
            }
        }
        let lk = self.names.length.clone();
        let l = self.get(v, &lk)?;
        Ok(self.to_length(&l)? as usize)
    }

    /// Convenience: define a non-enumerable data property by name.
    pub fn hidden(&mut self, o: ObjRef, key: &str, v: Value) {
        self.define_own(o, PropKey::Str(JsStr::new(key)), Prop::data(v, WC));
    }

    pub fn throw_frozen(&mut self, key: &PropKey) -> Result<(), Value> {
        self.throw(
            ErrKind::Type,
            format!(
                "Cannot assign to read only property '{}'",
                Self::key_desc(key)
            ),
        )
    }
}
