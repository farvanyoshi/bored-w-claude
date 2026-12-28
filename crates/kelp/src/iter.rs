//! The iteration protocol (with fast paths for arrays and strings) and
//! `for-in` enumeration.

use crate::builtins::iterators::builtin_next;
use crate::object::*;
use crate::value::*;
use crate::vm::{truthy, NativeFn, Vm};

/// Outcome of one `yield*` delegation step.
pub enum YieldStep {
    Done(Value),
    Value(Value),
    Raw(Value),
}

impl Vm {
    fn alloc_iter(&mut self, st: IterState, proto: Option<ObjRef>) -> ObjRef {
        self.heap
            .alloc(Object::new(proto, Kind::Iter(Box::new(st))))
    }

    pub fn new_iterator(&mut self, st: IterState, proto: ObjRef) -> ObjRef {
        self.alloc_iter(st, Some(proto))
    }

    pub(crate) fn array_proto_iter_unmodified(&self) -> bool {
        let ik = PropKey::Sym(self.sym.iterator.clone());
        matches!(self.heap.get(self.realm.array_proto).props.get(&ik).map(|p| &p.slot), Some(Slot::Data(Value::Obj(f))) if *f == self.realm.array_values)
    }

    fn array_iter_unmodified(&mut self, o: ObjRef) -> bool {
        let ik = PropKey::Sym(self.sym.iterator.clone());
        let ap = self.realm.array_proto;
        let obj = self.heap.get(o);
        if !matches!(obj.kind, Kind::Array(_)) || obj.proto != Some(ap) || obj.props.contains(&ik) {
            return false;
        }
        self.array_proto_iter_unmodified()
    }

    fn string_iter_unmodified(&self) -> bool {
        let ik = PropKey::Sym(self.sym.iterator.clone());
        matches!(self.heap.get(self.realm.string_proto).props.get(&ik).map(|p| &p.slot), Some(Slot::Data(Value::Obj(f))) if *f == self.realm.string_iter_fn)
    }

    /// GetIterator: an internal iterator record object.
    pub fn get_iterator(&mut self, v: &Value) -> Result<ObjRef, Value> {
        if let Value::Obj(o) = v {
            if self.array_iter_unmodified(*o) {
                return Ok(self.alloc_iter(
                    IterState::Array {
                        obj: v.clone(),
                        idx: 0,
                        kind: IterKind::Values,
                    },
                    None,
                ));
            }
        }
        if let Value::Str(s) = v {
            if self.string_iter_unmodified() {
                return Ok(self.alloc_iter(
                    IterState::Str {
                        s: s.clone(),
                        idx: 0,
                    },
                    None,
                ));
            }
        }
        let (it, next) = self.sync_iterator_parts(v)?;
        Ok(self.alloc_iter(
            IterState::Record {
                iter: it,
                next,
                done: false,
            },
            None,
        ))
    }

    /// The generic GetIterator(v, sync): (iterator, next method), with no
    /// array or string shortcut.
    fn sync_iterator_parts(&mut self, v: &Value) -> Result<(Value, Value), Value> {
        if v.is_nullish() {
            let d = self.describe(v);
            return self.type_error(format!("{d} is not iterable"));
        }
        let ik = PropKey::Sym(self.sym.iterator.clone());
        let m = self.get(v, &ik)?;
        if !self.is_callable(&m) {
            let d = self.describe(v);
            return self.type_error(format!("{d} is not iterable"));
        }
        let it = self.call(&m, v.clone(), &[])?;
        if !matches!(it, Value::Obj(_)) {
            return self.type_error("Result of the Symbol.iterator method is not an object");
        }
        let nk = self.names.next.clone();
        let next = self.get(&it, &nk)?;
        Ok((it, next))
    }

    /// GetIterator(v, async): the async iterator record, or v's sync
    /// iterator record when it has no Symbol.asyncIterator.
    pub fn get_async_iterator(&mut self, v: &Value) -> Result<ObjRef, Value> {
        if v.is_nullish() {
            let d = self.describe(v);
            return self.type_error(format!("{d} is not async iterable"));
        }
        let ak = PropKey::Sym(self.sym.async_iterator.clone());
        let m = self.get(v, &ak)?;
        if m.is_nullish() {
            // CreateAsyncFromSyncIterator
            let (it, next) = self.sync_iterator_parts(v)?;
            let new = Value::Obj(self.realm.async_from_sync_new);
            let w = self.call(&new, Value::Undefined, &[it, next])?;
            let nk = self.names.next.clone();
            let next = self.get(&w, &nk)?;
            return Ok(self.alloc_iter(
                IterState::AsyncRecord {
                    iter: w,
                    next,
                    done: false,
                },
                None,
            ));
        }
        if !self.is_callable(&m) {
            let d = self.describe(v);
            return self.type_error(format!("{d} is not async iterable"));
        }
        let it = self.call(&m, v.clone(), &[])?;
        if !matches!(it, Value::Obj(_)) {
            return self.type_error("Result of the Symbol.asyncIterator method is not an object");
        }
        let nk = self.names.next.clone();
        let next = self.get(&it, &nk)?;
        Ok(self.alloc_iter(
            IterState::AsyncRecord {
                iter: it,
                next,
                done: false,
            },
            None,
        ))
    }

    /// GetMethod(v, key): None for undefined or null, a TypeError when the
    /// property isn't callable.
    pub fn get_method(&mut self, v: &Value, key: &PropKey) -> Result<Option<Value>, Value> {
        let m = self.get(v, key)?;
        if m.is_nullish() {
            return Ok(None);
        }
        if !self.is_callable(&m) {
            let d = self.describe(&m);
            return self.type_error(format!("{d} is not a function"));
        }
        Ok(Some(m))
    }

    /// (iterator, next) of a live async iterator record.
    pub fn async_record(&self, rec: ObjRef) -> Option<(Value, Value)> {
        match &self.heap.get(rec).kind {
            Kind::Iter(s) => match &**s {
                IterState::AsyncRecord {
                    iter,
                    next,
                    done: false,
                } => Some((iter.clone(), next.clone())),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn is_async_record(&self, rec: ObjRef) -> bool {
        matches!(&self.heap.get(rec).kind, Kind::Iter(s) if matches!(&**s, IterState::AsyncRecord { .. }))
    }

    pub fn mark_async_done(&mut self, rec: ObjRef) {
        self.set_async_done(rec, true);
    }

    pub fn set_async_done(&mut self, rec: ObjRef, v: bool) {
        if let Kind::Iter(s) = &mut self.heap.get_mut(rec).kind {
            if let IterState::AsyncRecord { done, .. } = &mut **s {
                *done = v;
            }
        }
    }

    /// (value, done) of an iterator result object.
    pub fn iter_result_parts(&mut self, r: &Value) -> Result<(Value, bool), Value> {
        if !matches!(r, Value::Obj(_)) {
            let d = self.describe(r);
            return self.type_error(format!("Iterator result {d} is not an object"));
        }
        let dk = self.names.done.clone();
        let vk = self.names.value.clone();
        let done = truthy(&self.get(r, &dk)?);
        let v = self.get(r, &vk)?;
        Ok((v, done))
    }

    /// AsyncIteratorClose without the await: the result of `return()` (to
    /// be awaited by the caller), or undefined. Sync records close
    /// synchronously.
    pub fn async_iter_close(&mut self, rec: ObjRef) -> Result<Value, Value> {
        let Some((iter, _)) = self.async_record(rec) else {
            self.iter_close(rec)?;
            return Ok(Value::Undefined);
        };
        self.mark_async_done(rec);
        let rk = self.names.return_.clone();
        let m = self.get(&iter, &rk)?;
        if m.is_nullish() {
            return Ok(Value::Undefined);
        }
        self.call(&m, iter, &[])
    }

    fn set_iter_state(&mut self, it: ObjRef, st: IterState) {
        if let Kind::Iter(s) = &mut self.heap.get_mut(it).kind {
            **s = st;
        }
    }

    fn elem_at(&mut self, obj: &Value, i: u32) -> Result<Value, Value> {
        if let Value::Obj(o) = obj {
            if let Kind::Array(el) = &self.heap.get(*o).kind {
                return Ok(match el.get(i as usize) {
                    Some(Value::Empty) | None => {
                        // hole: look up the prototype chain
                        let k = PropKey::index(i);
                        return self.get(obj, &k);
                    }
                    Some(v) => v.clone(),
                });
            }
        }
        self.get(obj, &PropKey::index(i))
    }

    /// Advance an iterator (record or built-in); None when done.
    pub fn iter_step(&mut self, it: ObjRef) -> Result<Option<Value>, Value> {
        let st = match &self.heap.get(it).kind {
            Kind::Iter(s) => match &**s {
                IterState::Array { obj, idx, kind } => {
                    (0, obj.clone(), *idx as usize, Some(*kind), None)
                }
                IterState::Str { s, idx } => (1, Value::Str(s.clone()), *idx, None, None),
                IterState::Map { obj, idx, kind } => (2, Value::Obj(*obj), *idx, Some(*kind), None),
                IterState::Set { obj, idx, kind } => (3, Value::Obj(*obj), *idx, Some(*kind), None),
                IterState::Record { iter, next, done } => {
                    if *done {
                        return Ok(None);
                    }
                    (4, iter.clone(), 0, None, Some(next.clone()))
                }
                IterState::Done
                | IterState::ForIn { .. }
                | IterState::RegExpStr { .. }
                | IterState::AsyncRecord { .. } => (9, Value::Undefined, 0, None, None),
            },
            _ => return self.type_error("not an iterator"),
        };
        match st {
            (0, obj, i, Some(kind), _) => {
                let len = self.iter_length(&obj)?;
                if i >= len {
                    self.set_iter_state(it, IterState::Done);
                    return Ok(None);
                }
                if let Kind::Iter(s) = &mut self.heap.get_mut(it).kind {
                    if let IterState::Array { idx, .. } = &mut **s {
                        *idx = i as u32 + 1;
                    }
                }
                Ok(Some(match kind {
                    IterKind::Keys => Value::Num(i as f64),
                    IterKind::Values => self.elem_at(&obj, i as u32)?,
                    IterKind::Entries => {
                        let v = self.elem_at(&obj, i as u32)?;
                        Value::Obj(self.new_array(vec![Value::Num(i as f64), v]))
                    }
                }))
            }
            (1, Value::Str(s), i, _, _) => {
                if i >= s.len() {
                    self.set_iter_state(it, IterState::Done);
                    return Ok(None);
                }
                let u = s.units();
                let n = if (0xD800..0xDC00).contains(&u[i])
                    && i + 1 < u.len()
                    && (0xDC00..0xE000).contains(&u[i + 1])
                {
                    2
                } else {
                    1
                };
                if let Kind::Iter(st) = &mut self.heap.get_mut(it).kind {
                    if let IterState::Str { idx, .. } = &mut **st {
                        *idx = i + n;
                    }
                }
                Ok(Some(Value::Str(s.slice(i, i + n))))
            }
            (2, Value::Obj(m), i, Some(kind), _) | (3, Value::Obj(m), i, Some(kind), _) => {
                let is_map = st_is_map(&st_tag(&self.heap.get(it).kind));
                let found = match &self.heap.get(m).kind {
                    Kind::Map(om) | Kind::Set(om) => {
                        let mut j = i;
                        let mut r = None;
                        while j < om.entries.len() {
                            if let Some(e) = &om.entries[j] {
                                r = Some((j, e.clone()));
                                break;
                            }
                            j += 1;
                        }
                        r
                    }
                    _ => None,
                };
                match found {
                    None => {
                        self.set_iter_state(it, IterState::Done);
                        Ok(None)
                    }
                    Some((j, (k, v))) => {
                        if let Kind::Iter(s) = &mut self.heap.get_mut(it).kind {
                            match &mut **s {
                                IterState::Map { idx, .. } | IterState::Set { idx, .. } => {
                                    *idx = j + 1
                                }
                                _ => {}
                            }
                        }
                        Ok(Some(match (kind, is_map) {
                            (IterKind::Keys, _) | (IterKind::Values, false) => k,
                            (IterKind::Values, true) => v,
                            (IterKind::Entries, true) => Value::Obj(self.new_array(vec![k, v])),
                            (IterKind::Entries, false) => {
                                Value::Obj(self.new_array(vec![k.clone(), k]))
                            }
                        }))
                    }
                }
            }
            (4, iter, _, _, Some(next)) => {
                // an abrupt next()/done/value marks the record done: no close
                let r = self.step_result(&next, iter);
                if !matches!(r, Ok(Some(_))) {
                    if let Kind::Iter(s) = &mut self.heap.get_mut(it).kind {
                        if let IterState::Record { done, .. } = &mut **s {
                            *done = true;
                        }
                    }
                }
                r
            }
            _ => Ok(None),
        }
    }

    /// `iter` if it is an iterator of an array, a string, a Map or a Set and
    /// `next` its own method: nobody can see that `next` isn't called, nor
    /// the result object it would make.
    pub fn builtin_iter(&self, next: &Value, iter: &Value) -> Option<ObjRef> {
        let (Value::Obj(next), Value::Obj(iter)) = (next, iter) else {
            return None;
        };
        let own = matches!(&self.heap.get(*next).kind,
            Kind::Native(n) if std::ptr::fn_addr_eq(n.f, builtin_next as NativeFn));
        (own && matches!(self.heap.get(*iter).kind, Kind::Iter(_))).then_some(*iter)
    }

    /// One `next()` call: the value, or None when done.
    fn step_result(&mut self, next: &Value, iter: Value) -> Result<Option<Value>, Value> {
        if let Some(it) = self.builtin_iter(next, &iter) {
            self.tick()?;
            return self.iter_step(it);
        }
        let r = self.call(next, iter, &[])?;
        if !matches!(r, Value::Obj(_)) {
            let d = self.describe(&r);
            return self.type_error(format!("Iterator result {d} is not an object"));
        }
        let dk = self.names.done.clone();
        if truthy(&self.get(&r, &dk)?) {
            return Ok(None);
        }
        let vk = self.names.value.clone();
        Ok(Some(self.get(&r, &vk)?))
    }

    /// IteratorClose (calls `return` unless the iterator is done).
    pub fn iter_close(&mut self, it: ObjRef) -> Result<(), Value> {
        let rec = match &self.heap.get(it).kind {
            Kind::Iter(s) => match &**s {
                IterState::Record {
                    iter, done: false, ..
                } => Some(iter.clone()),
                _ => None,
            },
            _ => None,
        };
        let Some(iter) = rec else { return Ok(()) };
        if let Kind::Iter(s) = &mut self.heap.get_mut(it).kind {
            if let IterState::Record { done, .. } = &mut **s {
                *done = true;
            }
        }
        let rk = self.names.return_.clone();
        let ret = self.get(&iter, &rk)?;
        if !ret.is_nullish() && !self.is_callable(&ret) {
            return self.type_error("iterator.return is not a function");
        }
        if self.is_callable(&ret) {
            let r = self.call(&ret, iter, &[])?;
            if !matches!(r, Value::Obj(_)) {
                return self.type_error("iterator.return() did not return an object");
            }
        }
        Ok(())
    }

    /// `yield*` forwarding of `throw`/`return` to the inner iterator:
    /// None when the inner iterator has no such method.
    pub fn iter_call_method(
        &mut self,
        it: ObjRef,
        name: &PropKey,
        arg: Value,
    ) -> Result<Option<YieldStep>, Value> {
        let inner = match &self.heap.get(it).kind {
            Kind::Iter(s) => match &**s {
                IterState::Record {
                    iter, done: false, ..
                } => Some(iter.clone()),
                _ => None,
            },
            _ => None,
        };
        // built-in iterators (array, string…) have neither method
        let Some(inner) = inner else { return Ok(None) };
        let m = self.get(&inner, name)?;
        if m.is_nullish() {
            return Ok(None);
        }
        let r = self.call(&m, inner, &[arg])?;
        if !matches!(r, Value::Obj(_)) {
            return self.type_error("Iterator result is not an object");
        }
        let dk = self.names.done.clone();
        let done = truthy(&self.get(&r, &dk)?);
        if done {
            if let Kind::Iter(s) = &mut self.heap.get_mut(it).kind {
                if let IterState::Record { done, .. } = &mut **s {
                    *done = true;
                }
            }
            let vk = self.names.value.clone();
            let v = self.get(&r, &vk)?;
            return Ok(Some(YieldStep::Done(v)));
        }
        Ok(Some(YieldStep::Raw(r)))
    }

    /// `yield*` step: next(sent) → YieldStep.
    pub fn iter_send(&mut self, it: ObjRef, sent: Value) -> Result<YieldStep, Value> {
        let rec = match &self.heap.get(it).kind {
            Kind::Iter(s) => match &**s {
                IterState::Record { iter, next, done } => Some((iter.clone(), next.clone(), *done)),
                _ => None,
            },
            _ => None,
        };
        match rec {
            Some((_, _, true)) => Ok(YieldStep::Done(Value::Undefined)),
            Some((iter, next, false)) => {
                let r = self.call(&next, iter, &[sent])?;
                if !matches!(r, Value::Obj(_)) {
                    return self.type_error("Iterator result is not an object");
                }
                let dk = self.names.done.clone();
                let done = truthy(&self.get(&r, &dk)?);
                if done {
                    let vk = self.names.value.clone();
                    let v = self.get(&r, &vk)?;
                    Ok(YieldStep::Done(v))
                } else {
                    Ok(YieldStep::Raw(r))
                }
            }
            None => match self.iter_step(it)? {
                Some(v) => Ok(YieldStep::Value(v)),
                None => Ok(YieldStep::Done(Value::Undefined)),
            },
        }
    }

    /// Spread: all values of an iterable.
    pub fn iterate_to_vec(&mut self, v: &Value) -> Result<Vec<Value>, Value> {
        if let Value::Obj(o) = v {
            if self.array_iter_unmodified(*o) {
                return Ok(self.array_items(v));
            }
        }
        let it = self.get_iterator(v)?;
        let mut out = Vec::new();
        while let Some(x) = self.iter_step(it)? {
            out.push(x);
        }
        Ok(out)
    }

    pub fn for_in_iterator(&mut self, v: &Value) -> Result<ObjRef, Value> {
        if v.is_nullish() {
            return Ok(self.alloc_iter(IterState::Done, None));
        }
        let o = self.to_object(v)?;
        if let Some(keys) = self.plain_for_in(o) {
            let state = IterState::ForIn {
                obj: o,
                keys,
                idx: 0,
            };
            return Ok(self.alloc_iter(state, None));
        }
        let mut seen: crate::fxhash::FxHashSet<PropKey> = crate::fxhash::set();
        let mut keys = Vec::new();
        let mut cur = Some(o);
        let mut depth = 0;
        while let Some(c) = cur {
            for k in self.own_keys(c)? {
                if let PropKey::Str(s) = &k {
                    if seen.insert(k.clone()) {
                        if let Some(p) = self.get_own_checked(c, &k)? {
                            if p.enumerable() {
                                keys.push(s.clone());
                            }
                        }
                    }
                }
            }
            cur = self.get_prototype_of(c)?;
            depth += 1;
            if depth > 1000 {
                break;
            }
        }
        Ok(self.alloc_iter(
            IterState::ForIn {
                obj: o,
                keys,
                idx: 0,
            },
            None,
        ))
    }

    /// What `for (k in o)` visits, if `o` and all it inherits from are plain
    /// objects and only `o` has enumerable keys.
    fn plain_for_in(&self, o: ObjRef) -> Option<Vec<JsStr>> {
        let keys = (self.plain_props(o)?.iter())
            .filter(|(_, p)| p.enumerable())
            .filter_map(|(k, _)| k.as_str().cloned())
            .collect();
        let mut cur = self.heap.get(o).proto;
        for _ in 0..8 {
            let Some(p) = cur else { return Some(keys) };
            if self.plain_props(p)?.iter().any(|(_, p)| p.enumerable()) {
                return None;
            }
            cur = self.heap.get(p).proto;
        }
        None
    }

    pub fn for_in_next(&mut self, it: ObjRef) -> Result<Option<JsStr>, Value> {
        loop {
            let (obj, key) = match &mut self.heap.get_mut(it).kind {
                Kind::Iter(s) => match &mut **s {
                    IterState::ForIn { obj, keys, idx } => {
                        if *idx >= keys.len() {
                            return Ok(None);
                        }
                        *idx += 1;
                        (*obj, keys[*idx - 1].clone())
                    }
                    _ => return Ok(None),
                },
                _ => return Ok(None),
            };
            // a proxy is not asked again (the enumeration already read it)
            if self.is_proxy(obj) || self.has_property(obj, &PropKey::Str(key.clone()))? {
                return Ok(Some(key));
            }
        }
    }
}

fn st_tag(k: &Kind) -> u8 {
    match k {
        Kind::Iter(s) => match &**s {
            IterState::Map { .. } => 2,
            IterState::Set { .. } => 3,
            _ => 0,
        },
        _ => 0,
    }
}

fn st_is_map(t: &u8) -> bool {
    *t == 2
}
