//! Array constructor and the native Array.prototype methods (methods that
//! take callbacks are self-hosted in the prelude).

use crate::object::*;
use crate::value::*;
use crate::vm::{truthy, Call, ErrKind, JsResult, StrBuilder, Vm};

fn array_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    let ap = vm.realm.array_proto;
    let proto = match c.new_target {
        Some(nt) => vm.proto_from_ctor(nt, ap)?,
        None => ap,
    };
    let items = if c.args.len() == 1 {
        if let Value::Num(n) = c.args[0] {
            if n < 0.0 || n.fract() != 0.0 || n > u32::MAX as f64 {
                return vm.throw(ErrKind::Range, "Invalid array length");
            }
            if n > 50_000_000.0 {
                return vm.throw(ErrKind::Range, "Invalid array length");
            }
            vec![Value::Empty; n as usize]
        } else {
            vec![c.args[0].clone()]
        }
    } else {
        c.args.to_vec()
    };
    Ok(Value::Obj(
        vm.alloc(Object::new(Some(proto), Kind::Array(items))),
    ))
}

fn is_array(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Bool(vm.is_array(&c.arg(0))?))
}

fn of(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Obj(vm.new_array(c.args.to_vec())))
}

/// A dense, writable, extensible array we can edit directly.
fn fast(vm: &Vm, v: &Value) -> Option<ObjRef> {
    let o = v.as_obj()?;
    let ob = vm.heap.get(o);
    (matches!(ob.kind, Kind::Array(_)) && ob.elem_flags == WEC && ob.extensible).then_some(o)
}

fn elems(vm: &mut Vm, o: ObjRef) -> &mut Vec<Value> {
    match &mut vm.heap.get_mut(o).kind {
        Kind::Array(el) => el,
        _ => unreachable!(),
    }
}

fn set_len(vm: &mut Vm, o: &Value, n: usize) -> Result<(), Value> {
    let lk = vm.names.length.clone();
    vm.put(o, lk, Value::Num(n as f64), true)
}

fn idx(i: usize) -> Value {
    Value::Num(i as f64)
}

/// Largest array length (2^32 - 1).
const MAX_ARRAY_LEN: usize = u32::MAX as usize;
/// Largest array-like length (2^53 - 1).
const MAX_SAFE_LEN: usize = (1 << 53) - 1;

/// Property key of integer index `i` (any size up to 2^53).
fn key(i: usize) -> PropKey {
    PropKey::Str(JsStr::new(&i.to_string()))
}

/// `O[to] = O[from]`, or `delete O[to]` when `O` has no `from` (the move
/// step of `splice`/`unshift`, which keeps holes as holes).
fn move_elem(vm: &mut Vm, o: &Value, from: usize, to: usize) -> Result<(), Value> {
    let ob = o.as_obj().expect("object");
    if vm.has_property(ob, &key(from))? {
        let v = vm.get_elem(o, &idx(from))?;
        vm.set_elem(o, &idx(to), v, true)
    } else {
        vm.delete_value(o, &key(to), true).map(|_| ())
    }
}

/// A new array of `n` elements must fit an array length (ArrayCreate).
fn check_array_len(vm: &mut Vm, n: usize) -> Result<(), Value> {
    if n > MAX_ARRAY_LEN {
        return vm.throw(ErrKind::Range, "Invalid array length");
    }
    Ok(())
}

/// An array-like may not grow past 2^53 - 1 elements.
fn check_safe_len(vm: &mut Vm, n: usize) -> Result<(), Value> {
    if n > MAX_SAFE_LEN {
        return vm.type_error("Array length would exceed 2^53 - 1");
    }
    Ok(())
}

fn push(vm: &mut Vm, c: &Call) -> JsResult {
    if let Some(o) = fast(vm, &c.this) {
        let el = elems(vm, o);
        el.extend_from_slice(c.args);
        return Ok(Value::Num(el.len() as f64));
    }
    let o = Value::Obj(vm.to_object(&c.this)?);
    let mut n = vm.length_of(&o)?;
    for a in c.args {
        vm.set_elem(&o, &idx(n), a.clone(), true)?;
        n += 1;
    }
    set_len(vm, &o, n)?;
    Ok(Value::Num(n as f64))
}

fn pop(vm: &mut Vm, c: &Call) -> JsResult {
    if let Some(o) = fast(vm, &c.this) {
        let v = elems(vm, o).pop();
        return Ok(match v {
            Some(Value::Empty) | None => Value::Undefined,
            Some(v) => v,
        });
    }
    let o = Value::Obj(vm.to_object(&c.this)?);
    let n = vm.length_of(&o)?;
    if n == 0 {
        set_len(vm, &o, 0)?;
        return Ok(Value::Undefined);
    }
    let v = vm.get_elem(&o, &idx(n - 1))?;
    vm.delete_value(&o, &key(n - 1), true)?;
    set_len(vm, &o, n - 1)?;
    Ok(v)
}

fn shift(vm: &mut Vm, c: &Call) -> JsResult {
    if let Some(o) = fast(vm, &c.this) {
        let el = elems(vm, o);
        if el.is_empty() {
            return Ok(Value::Undefined);
        }
        return Ok(match el.remove(0) {
            Value::Empty => Value::Undefined,
            v => v,
        });
    }
    let o = Value::Obj(vm.to_object(&c.this)?);
    let n = vm.length_of(&o)?;
    if n == 0 {
        set_len(vm, &o, 0)?;
        return Ok(Value::Undefined);
    }
    let first = vm.get_elem(&o, &idx(0))?;
    for i in 1..n {
        vm.tick()?;
        let v = vm.get_elem(&o, &idx(i))?;
        vm.set_elem(&o, &idx(i - 1), v, true)?;
    }
    vm.delete_value(&o, &key(n - 1), true)?;
    set_len(vm, &o, n - 1)?;
    Ok(first)
}

fn unshift(vm: &mut Vm, c: &Call) -> JsResult {
    if let Some(o) = fast(vm, &c.this) {
        let el = elems(vm, o);
        let tail = std::mem::take(el);
        el.extend_from_slice(c.args);
        el.extend(tail);
        return Ok(Value::Num(el.len() as f64));
    }
    let o = Value::Obj(vm.to_object(&c.this)?);
    let n = vm.length_of(&o)?;
    let count = c.args.len();
    if count > 0 {
        check_safe_len(vm, n + count)?;
        for k in (0..n).rev() {
            vm.tick()?;
            move_elem(vm, &o, k, k + count)?;
        }
        for (j, a) in c.args.iter().enumerate() {
            vm.set_elem(&o, &idx(j), a.clone(), true)?;
        }
    }
    set_len(vm, &o, n + count)?;
    Ok(Value::Num((n + count) as f64))
}

fn slice(vm: &mut Vm, c: &Call) -> JsResult {
    let o = Value::Obj(vm.to_object(&c.this)?);
    let n = vm.length_of(&o)?;
    let s = vm.relative_index(&c.arg(0), n, 0)?;
    let e = vm.relative_index(&c.arg(1), n, n)?;
    if let Some(a) = o.as_obj() {
        if let Kind::Array(el) = &vm.heap.get(a).kind {
            let v = if s < e {
                el[s.min(el.len())..e.min(el.len())].to_vec()
            } else {
                Vec::new()
            };
            return Ok(Value::Obj(vm.new_array(v)));
        }
    }
    let count = e.saturating_sub(s);
    check_array_len(vm, count)?;
    let mut out = Vec::with_capacity(count.min(1 << 16));
    for i in s..s + count {
        vm.tick()?;
        let has = vm.has_property(o.as_obj().unwrap(), &key(i))?;
        out.push(if has {
            vm.get_elem(&o, &idx(i))?
        } else {
            Value::Empty
        });
    }
    Ok(Value::Obj(vm.new_array(out)))
}

fn splice(vm: &mut Vm, c: &Call) -> JsResult {
    let o = Value::Obj(vm.to_object(&c.this)?);
    let n = vm.length_of(&o)?;
    let start = vm.relative_index(&c.arg(0), n, 0)?;
    let del = match c.args.len() {
        0 => 0,
        1 => n - start,
        _ => vm.to_integer(&c.arg(1))?.clamp(0.0, (n - start) as f64) as usize,
    };
    let items: Vec<Value> = c.args.iter().skip(2).cloned().collect();
    let count = items.len();
    check_safe_len(vm, n + count - del)?;
    check_array_len(vm, del)?;
    if let Some(a) = fast(vm, &o) {
        let el = elems(vm, a);
        let removed: Vec<Value> = el.splice(start..start + del, items).collect();
        return Ok(Value::Obj(vm.new_array(removed)));
    }
    // the spec's algorithm: copy out the deleted run, then move the tail
    // only as far as needed (nothing moves when count == del)
    let ob = o.as_obj().unwrap();
    let mut removed = Vec::with_capacity(del.min(1 << 16));
    for k in start..start + del {
        vm.tick()?;
        removed.push(if vm.has_property(ob, &key(k))? {
            vm.get_elem(&o, &idx(k))?
        } else {
            Value::Empty
        });
    }
    if count < del {
        for k in start..n - del {
            vm.tick()?;
            move_elem(vm, &o, k + del, k + count)?;
        }
        for k in (n - del + count..n).rev() {
            vm.tick()?;
            vm.delete_value(&o, &key(k), true)?;
        }
    } else if count > del {
        for k in (start..n - del).rev() {
            vm.tick()?;
            move_elem(vm, &o, k + del, k + count)?;
        }
    }
    for (j, v) in items.into_iter().enumerate() {
        vm.set_elem(&o, &idx(start + j), v, true)?;
    }
    set_len(vm, &o, n - del + count)?;
    Ok(Value::Obj(vm.new_array(removed)))
}

fn is_spreadable(vm: &mut Vm, v: &Value) -> Result<bool, Value> {
    if let Value::Obj(o) = v {
        let k = PropKey::Sym(vm.sym.is_concat_spreadable.clone());
        let s = vm.get_prop(*o, &k, v)?;
        if !s.is_undefined() {
            return Ok(truthy(&s));
        }
        return vm.is_array(v);
    }
    Ok(false)
}

fn concat(vm: &mut Vm, c: &Call) -> JsResult {
    let this = Value::Obj(vm.to_object(&c.this)?);
    let mut out: Vec<Value> = Vec::new();
    for item in std::iter::once(&this).chain(c.args.iter()) {
        if is_spreadable(vm, item)? {
            let o = item.as_obj().unwrap();
            if let Kind::Array(el) = &vm.heap.get(o).kind {
                out.extend(el.iter().cloned());
                continue;
            }
            let n = vm.length_of(item)?;
            if out.len() as f64 + n as f64 > 9007199254740991.0 {
                return vm.type_error("Invalid array length");
            }
            for i in 0..n {
                vm.tick()?;
                out.push(vm.get_elem(item, &idx(i))?);
            }
        } else {
            out.push(item.clone());
        }
    }
    Ok(Value::Obj(vm.new_array(out)))
}

fn join(vm: &mut Vm, c: &Call) -> JsResult {
    let o = vm.to_object(&c.this)?;
    let ov = Value::Obj(o);
    // the length is read before the separator is converted
    let n = vm.length_of(&ov)?;
    let sep = match c.arg(0) {
        Value::Undefined => JsStr::new(","),
        v => vm.to_string(&v)?,
    };
    if vm.join_stack.contains(&o) {
        return Ok(Value::str(""));
    }
    vm.join_stack.push(o);
    let mut out = StrBuilder::new();
    let r = (|| -> Result<(), Value> {
        for i in 0..n {
            vm.tick()?;
            if i > 0 {
                out.push(vm, &sep)?;
            }
            let v = vm.get_elem(&ov, &idx(i))?;
            if !v.is_nullish() {
                let s = vm.to_string(&v)?;
                out.push(vm, &s)?;
            }
        }
        Ok(())
    })();
    vm.join_stack.pop();
    r?;
    Ok(Value::Str(out.finish()))
}

fn to_string(vm: &mut Vm, c: &Call) -> JsResult {
    let o = vm.to_object(&c.this)?;
    let jk = PropKey::Str(JsStr::new("join"));
    let j = vm.get_prop(o, &jk, &Value::Obj(o))?;
    if vm.is_callable(&j) {
        return vm.call(&j, Value::Obj(o), &[]);
    }
    super::object::object_to_string(vm, c)
}

fn to_locale_string(vm: &mut Vm, c: &Call) -> JsResult {
    let o = Value::Obj(vm.to_object(&c.this)?);
    let n = vm.length_of(&o)?;
    let sep = JsStr::new(",");
    let mut out = StrBuilder::new();
    for i in 0..n {
        vm.tick()?;
        if i > 0 {
            out.push(vm, &sep)?;
        }
        let v = vm.get_elem(&o, &idx(i))?;
        if !v.is_nullish() {
            let f = vm.get_str(&v, "toLocaleString")?;
            let s = vm.call(&f, v, &[])?;
            let s = vm.to_string(&s)?;
            out.push(vm, &s)?;
        }
    }
    Ok(Value::Str(out.finish()))
}

fn reverse(vm: &mut Vm, c: &Call) -> JsResult {
    if let Some(o) = fast(vm, &c.this) {
        elems(vm, o).reverse();
        return Ok(c.this.clone());
    }
    let o = Value::Obj(vm.to_object(&c.this)?);
    let n = vm.length_of(&o)?;
    for i in 0..n / 2 {
        vm.tick()?;
        let a = vm.get_elem(&o, &idx(i))?;
        let b = vm.get_elem(&o, &idx(n - 1 - i))?;
        vm.set_elem(&o, &idx(i), b, true)?;
        vm.set_elem(&o, &idx(n - 1 - i), a, true)?;
    }
    Ok(o)
}

fn index_of(vm: &mut Vm, c: &Call) -> JsResult {
    let o = Value::Obj(vm.to_object(&c.this)?);
    let n = vm.length_of(&o)?;
    let x = c.arg(0);
    let mut from = if c.args.len() > 1 {
        vm.to_integer(&c.arg(1))?
    } else {
        0.0
    };
    if from < 0.0 {
        from = (n as f64 + from).max(0.0);
    }
    let a = o.as_obj().unwrap();
    for i in from as usize..n {
        vm.tick()?;
        let v = match &vm.heap.get(a).kind {
            Kind::Array(el) => el.get(i).cloned().unwrap_or(Value::Empty),
            _ => {
                if !vm.has_property(a, &key(i))? {
                    continue;
                }
                vm.get_elem(&o, &idx(i))?
            }
        };
        if !matches!(v, Value::Empty) && v.strict_eq(&x) {
            return Ok(Value::Num(i as f64));
        }
    }
    Ok(Value::Num(-1.0))
}

fn last_index_of(vm: &mut Vm, c: &Call) -> JsResult {
    let o = Value::Obj(vm.to_object(&c.this)?);
    let n = vm.length_of(&o)? as i64;
    let x = c.arg(0);
    let mut from = if c.args.len() > 1 {
        vm.to_integer(&c.arg(1))? as i64
    } else {
        n - 1
    };
    if from < 0 {
        from += n;
    }
    let mut i = from.min(n - 1);
    while i >= 0 {
        vm.tick()?;
        if vm.has_property(o.as_obj().unwrap(), &key(i as usize))? {
            let v = vm.get_elem(&o, &idx(i as usize))?;
            if v.strict_eq(&x) {
                return Ok(Value::Num(i as f64));
            }
        }
        i -= 1;
    }
    Ok(Value::Num(-1.0))
}

fn includes(vm: &mut Vm, c: &Call) -> JsResult {
    let o = Value::Obj(vm.to_object(&c.this)?);
    let n = vm.length_of(&o)?;
    let x = c.arg(0);
    let mut from = if c.args.len() > 1 {
        vm.to_integer(&c.arg(1))?
    } else {
        0.0
    };
    if from < 0.0 {
        from = (n as f64 + from).max(0.0);
    }
    for i in from as usize..n {
        vm.tick()?;
        let v = vm.get_elem(&o, &idx(i))?;
        if v.same_value_zero(&x) {
            return Ok(Value::Bool(true));
        }
    }
    Ok(Value::Bool(false))
}

fn fill(vm: &mut Vm, c: &Call) -> JsResult {
    let o = Value::Obj(vm.to_object(&c.this)?);
    let n = vm.length_of(&o)?;
    let s = vm.relative_index(&c.arg(1), n, 0)?;
    let e = vm.relative_index(&c.arg(2), n, n)?;
    for i in s..e {
        vm.tick()?;
        vm.set_elem(&o, &idx(i), c.arg(0), true)?;
    }
    Ok(o)
}

fn at(vm: &mut Vm, c: &Call) -> JsResult {
    let o = Value::Obj(vm.to_object(&c.this)?);
    let n = vm.length_of(&o)? as f64;
    let mut i = vm.to_integer(&c.arg(0))?;
    if i < 0.0 {
        i += n;
    }
    if i < 0.0 || i >= n {
        return Ok(Value::Undefined);
    }
    vm.get_elem(&o, &Value::Num(i))
}

fn copy_within(vm: &mut Vm, c: &Call) -> JsResult {
    let o = Value::Obj(vm.to_object(&c.this)?);
    let n = vm.length_of(&o)?;
    let t = vm.relative_index(&c.arg(0), n, 0)?;
    let s = vm.relative_index(&c.arg(1), n, 0)?;
    let e = vm.relative_index(&c.arg(2), n, n)?;
    let count = e.saturating_sub(s).min(n - t);
    let vals: Vec<Value> = (0..count)
        .map(|k| {
            vm.tick()?;
            vm.get_elem(&o, &idx(s + k))
        })
        .collect::<Result<_, _>>()?;
    for (k, v) in vals.into_iter().enumerate() {
        vm.tick()?;
        vm.set_elem(&o, &idx(t + k), v, true)?;
    }
    Ok(o)
}

fn iter_of(vm: &mut Vm, c: &Call, kind: IterKind) -> JsResult {
    let o = vm.to_object(&c.this)?;
    let p = vm.realm.array_iter_proto;
    Ok(Value::Obj(vm.new_iterator(
        IterState::Array {
            obj: Value::Obj(o),
            idx: 0,
            kind,
        },
        p,
    )))
}

fn keys(vm: &mut Vm, c: &Call) -> JsResult {
    iter_of(vm, c, IterKind::Keys)
}

fn values(vm: &mut Vm, c: &Call) -> JsResult {
    iter_of(vm, c, IterKind::Values)
}

fn entries(vm: &mut Vm, c: &Call) -> JsResult {
    iter_of(vm, c, IterKind::Entries)
}

pub fn install(vm: &mut Vm) {
    let ap = vm.realm.array_proto;
    let ctor = vm.make_ctor("Array", 1, array_ctor, ap);
    vm.realm.array_ctor = ctor;
    vm.method(ctor, "isArray", 1, is_array);
    vm.method(ctor, "of", 0, of);
    vm.method(ap, "push", 1, push);
    vm.method(ap, "pop", 0, pop);
    vm.method(ap, "shift", 0, shift);
    vm.method(ap, "unshift", 1, unshift);
    vm.method(ap, "slice", 2, slice);
    vm.method(ap, "splice", 2, splice);
    vm.method(ap, "concat", 1, concat);
    vm.method(ap, "join", 1, join);
    vm.method(ap, "toString", 0, to_string);
    vm.method(ap, "toLocaleString", 0, to_locale_string);
    vm.method(ap, "reverse", 0, reverse);
    vm.method(ap, "indexOf", 1, index_of);
    vm.method(ap, "lastIndexOf", 1, last_index_of);
    vm.method(ap, "includes", 1, includes);
    vm.method(ap, "fill", 1, fill);
    vm.method(ap, "at", 1, at);
    vm.method(ap, "copyWithin", 2, copy_within);
    vm.method(ap, "keys", 0, keys);
    vm.method(ap, "entries", 0, entries);
    let v = vm.method(ap, "values", 0, values);
    vm.realm.array_values = v;
    let ik = PropKey::Sym(vm.sym.iterator.clone());
    vm.heap
        .get_mut(ap)
        .props
        .insert(ik, Prop::data(Value::Obj(v), WC));
    let g = vm.global;
    vm.hidden(g, "Array", Value::Obj(ctor));
}
