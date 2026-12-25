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
    let n = c.args.len();
    let a = if vm.is_constructor(&c.this) {
        vm.construct(&c.this, &[idx(n)], None)?
    } else {
        check_array_len(vm, n)?;
        Value::Obj(vm.new_array(vec![Value::Empty; n]))
    };
    for (i, v) in c.args.iter().enumerate() {
        cdp(vm, &a, i, v.clone())?;
    }
    set_len(vm, &a, n)?;
    Ok(a)
}

/// A dense, writable, extensible array we can edit directly: its prototype
/// chain is the intrinsic one and has no indexed properties.
fn fast(vm: &Vm, v: &Value) -> Option<ObjRef> {
    let o = v.as_obj()?;
    let ob = vm.heap.get(o);
    (matches!(ob.kind, Kind::Array(_))
        && ob.elem_flags == WEC
        && !ob.len_ro
        && ob.extensible
        && plain_chain(vm, ob))
    .then_some(o)
}

/// Two distinct fast arrays (a species constructor may return the source).
fn fast_pair(vm: &Vm, a: &Value, b: &Value) -> Option<(ObjRef, ObjRef)> {
    let (x, y) = (fast(vm, a)?, fast(vm, b)?);
    (x != y).then_some((x, y))
}

fn plain_chain(vm: &Vm, ob: &Object) -> bool {
    // no element lives in `props` (those have their own attributes)
    (ob.props.is_empty() || ob.props.keys().iter().all(|k| k.as_index().is_none()))
        && !vm.proto_indexed
        && ob.proto == Some(vm.realm.array_proto)
        && vm.heap.get(vm.realm.array_proto).proto == Some(vm.realm.object_proto)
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

/// CreateDataPropertyOrThrow(a, i, v).
fn cdp(vm: &mut Vm, a: &Value, i: usize, v: Value) -> Result<(), Value> {
    let ao = a.as_obj().expect("object");
    if !vm.create_data_property(ao, key(i), v)? {
        return vm.type_error("Cannot add property to the result array");
    }
    Ok(())
}

/// ArraySpeciesCreate, then the common finish: Set(a, "length", n, true).
fn species(vm: &mut Vm, o: &Value, n: usize) -> JsResult {
    crate::prelude::species_create(vm, o, n as f64)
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
    check_safe_len(vm, n + c.args.len())?;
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
    let count = e.saturating_sub(s);
    let a = species(vm, &o, count)?;
    if let Some((src, dst)) = fast_pair(vm, &o, &a) {
        if let Kind::Array(el) = &vm.heap.get(src).kind {
            let mut v = if s < e {
                el[s.min(el.len())..e.min(el.len())].to_vec()
            } else {
                Vec::new()
            };
            v.resize(count, Value::Empty);
            *elems(vm, dst) = v;
            return Ok(a);
        }
    }
    let ob = o.as_obj().unwrap();
    for (j, i) in (s..s + count).enumerate() {
        vm.tick()?;
        if vm.has_property(ob, &key(i))? {
            let v = vm.get_elem(&o, &idx(i))?;
            cdp(vm, &a, j, v)?;
        }
    }
    set_len(vm, &a, count)?;
    Ok(a)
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
    let a = species(vm, &o, del)?;
    if let Some((src, dst)) = fast_pair(vm, &o, &a) {
        let removed: Vec<Value> = elems(vm, src).splice(start..start + del, items).collect();
        *elems(vm, dst) = removed;
        return Ok(a);
    }
    // the spec's algorithm: copy out the deleted run, then move the tail
    // only as far as needed (nothing moves when count == del)
    let ob = o.as_obj().unwrap();
    for k in 0..del {
        vm.tick()?;
        if vm.has_property(ob, &key(start + k))? {
            let v = vm.get_elem(&o, &idx(start + k))?;
            cdp(vm, &a, k, v)?;
        }
    }
    set_len(vm, &a, del)?;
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
    Ok(a)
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
    let a = species(vm, &this, 0)?;
    let mut n = 0usize;
    for item in std::iter::once(&this).chain(c.args.iter()) {
        if is_spreadable(vm, item)? {
            let len = vm.length_of(item)?;
            if n + len > MAX_SAFE_LEN {
                return vm.type_error("Invalid array length");
            }
            if let Some((src, dst)) = fast_pair(vm, item, &a) {
                if elems(vm, src).len() == len && elems(vm, dst).len() == n {
                    let v = elems(vm, src).clone();
                    elems(vm, dst).extend(v);
                    n += len;
                    continue;
                }
            }
            let ob = item.as_obj().unwrap();
            for i in 0..len {
                vm.tick()?;
                if vm.has_property(ob, &key(i))? {
                    let v = vm.get_elem(item, &idx(i))?;
                    cdp(vm, &a, n, v)?;
                }
                n += 1;
            }
        } else {
            if n >= MAX_SAFE_LEN {
                return vm.type_error("Invalid array length");
            }
            cdp(vm, &a, n, item.clone())?;
            n += 1;
        }
    }
    set_len(vm, &a, n)?;
    Ok(a)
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
            let s = vm.call(&f, v, c.args)?;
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
    let ob = o.as_obj().unwrap();
    let n = vm.length_of(&o)?;
    for lo in 0..n / 2 {
        vm.tick()?;
        let up = n - 1 - lo;
        let lo_v = if vm.has_property(ob, &key(lo))? {
            Some(vm.get_elem(&o, &idx(lo))?)
        } else {
            None
        };
        let up_v = if vm.has_property(ob, &key(up))? {
            Some(vm.get_elem(&o, &idx(up))?)
        } else {
            None
        };
        match (lo_v, up_v) {
            (Some(l), Some(u)) => {
                vm.set_elem(&o, &idx(lo), u, true)?;
                vm.set_elem(&o, &idx(up), l, true)?;
            }
            (None, Some(u)) => {
                vm.set_elem(&o, &idx(lo), u, true)?;
                vm.delete_value(&o, &key(up), true)?;
            }
            (Some(l), None) => {
                vm.delete_value(&o, &key(lo), true)?;
                vm.set_elem(&o, &idx(up), l, true)?;
            }
            (None, None) => {}
        }
    }
    Ok(o)
}

/// Scan `a` starting at `i` for `x` using `eq`, returning `Some(found_idx)`
/// when matched or `None` when not found. Dense `Kind::Array` segments are
/// scanned without cloning elements or per-element heap lookups; holes,
/// accessors (`Value::Empty`), indices past `el.len()`, and non-arrays fall
/// back to `get_elem` (and `has_property` when `skip_holes` is true).
fn search_array(
    vm: &mut Vm,
    o: &Value,
    a: ObjRef,
    n: usize,
    mut i: usize,
    x: &Value,
    skip_holes: bool,
    eq: fn(&Value, &Value) -> bool,
) -> Result<Option<usize>, Value> {
    let num_nan = matches!(x, Value::Num(v) if v.is_nan());
    let num_eq = match x {
        Value::Num(v) => Some(*v),
        _ => None,
    };
    let str_eq = match x {
        Value::Str(s) => Some(s.units()),
        _ => None,
    };
    while i < n {
        let hit = match &vm.heap.get(a).kind {
            Kind::Array(el) if i < el.len() => {
                let end = n.min(el.len()).min(i + 1024);
                let mut j = i;
                let mut found = None;
                if let Some(needle) = num_eq {
                    if num_nan {
                        while j < end {
                            match el[j] {
                                Value::Empty => break,
                                Value::Num(v) if v.is_nan() && eq(&el[j], x) => {
                                    found = Some(j);
                                    break;
                                }
                                _ => {}
                            }
                            j += 1;
                        }
                    } else {
                        while j < end {
                            match el[j] {
                                Value::Empty => break,
                                Value::Num(v) if v == needle => {
                                    found = Some(j);
                                    break;
                                }
                                _ => {}
                            }
                            j += 1;
                        }
                    }
                } else if let Some(needle) = str_eq {
                    let nlen = needle.len();
                    while j < end {
                        match &el[j] {
                            Value::Empty => break,
                            Value::Str(s) if s.len() == nlen && s.units() == needle => {
                                found = Some(j);
                                break;
                            }
                            _ => {}
                        }
                        j += 1;
                    }
                } else {
                    while j < end {
                        let v = &el[j];
                        if matches!(v, Value::Empty) {
                            break;
                        }
                        if eq(v, x) {
                            found = Some(j);
                            break;
                        }
                        j += 1;
                    }
                }
                let scanned = j - i + usize::from(found.is_some());
                Some((found, scanned, j, j < end))
            }
            _ => None,
        };
        if let Some((found, scanned, next_i, hit_empty)) = hit {
            vm.tick_n(scanned as u32)?;
            if let Some(pos) = found {
                return Ok(Some(pos));
            }
            i = next_i;
            if !hit_empty {
                continue;
            }
        }
        if i >= n {
            break;
        }
        vm.tick()?;
        if skip_holes && !vm.has_property(a, &key(i))? {
            i += 1;
            continue;
        }
        let v = vm.get_elem(o, &idx(i))?;
        if eq(&v, x) {
            return Ok(Some(i));
        }
        i += 1;
    }
    Ok(None)
}

fn index_of(vm: &mut Vm, c: &Call) -> JsResult {
    let o = Value::Obj(vm.to_object(&c.this)?);
    let n = vm.length_of(&o)?;
    if n == 0 {
        return Ok(Value::Num(-1.0));
    }
    let x = c.arg(0);
    let mut from = if c.args.len() > 1 {
        vm.to_integer(&c.arg(1))?
    } else {
        0.0
    };
    if from < 0.0 {
        from = (n as f64 + from).max(0.0);
    }
    if from >= n as f64 {
        return Ok(Value::Num(-1.0));
    }
    let a = o.as_obj().unwrap();
    Ok(
        match search_array(vm, &o, a, n, from as usize, &x, true, Value::strict_eq)? {
            Some(i) => Value::Num(i as f64),
            None => Value::Num(-1.0),
        },
    )
}

fn last_index_of(vm: &mut Vm, c: &Call) -> JsResult {
    let o = Value::Obj(vm.to_object(&c.this)?);
    let n = vm.length_of(&o)? as i64;
    if n == 0 {
        return Ok(Value::Num(-1.0));
    }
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
    if n == 0 {
        return Ok(Value::Bool(false));
    }
    let x = c.arg(0);
    let mut from = if c.args.len() > 1 {
        vm.to_integer(&c.arg(1))?
    } else {
        0.0
    };
    if from < 0.0 {
        from = (n as f64 + from).max(0.0);
    }
    if from >= n as f64 {
        return Ok(Value::Bool(false));
    }
    let a = o.as_obj().unwrap();
    Ok(Value::Bool(
        search_array(
            vm,
            &o,
            a,
            n,
            from as usize,
            &x,
            false,
            Value::same_value_zero,
        )?
        .is_some(),
    ))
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
    let ob = o.as_obj().unwrap();
    let n = vm.length_of(&o)?;
    let t = vm.relative_index(&c.arg(0), n, 0)?;
    let s = vm.relative_index(&c.arg(1), n, 0)?;
    let e = vm.relative_index(&c.arg(2), n, n)?;
    let count = e.saturating_sub(s).min(n - t);
    // copy backwards when the ranges overlap with the target ahead
    let back = s < t && t < s + count;
    for k in 0..count {
        vm.tick()?;
        let k = if back { count - 1 - k } else { k };
        let (from, to) = (s + k, t + k);
        if vm.has_property(ob, &key(from))? {
            let v = vm.get_elem(&o, &idx(from))?;
            vm.set_elem(&o, &idx(to), v, true)?;
        } else {
            vm.delete_value(&o, &key(to), true)?;
        }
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

/// Returns `Ok(Some(v))` if element `i` exists on `a`, `Ok(None)` if it is a
/// hole. Fast-paths dense `Kind::Array` slots without `has_property` or key
/// conversion.
fn elem_if_present(vm: &mut Vm, o: &Value, a: ObjRef, i: usize) -> Result<Option<Value>, Value> {
    if let Kind::Array(el) = &vm.heap.get(a).kind {
        if let Some(v) = el.get(i) {
            if !matches!(v, Value::Empty) {
                return Ok(Some(v.clone()));
            }
        }
    }
    if vm.has_property(a, &key(i))? {
        Ok(Some(vm.get_elem(o, &idx(i))?))
    } else {
        Ok(None)
    }
}

fn reduce_impl(vm: &mut Vm, c: &Call, right: bool) -> JsResult {
    let o = Value::Obj(vm.to_object(&c.this)?);
    let a = o.as_obj().unwrap();
    let len = vm.length_of(&o)?;
    let cb = c.arg(0);
    if !vm.is_callable(&cb) {
        let d = vm.describe(&cb);
        return vm.type_error(format!("{d} is not a function"));
    }
    let has_init = c.args.len() > 1;
    let mut k = len;
    let mut acc = if has_init {
        c.arg(1)
    } else {
        let mut init = None;
        if right {
            while k > 0 {
                vm.tick()?;
                k -= 1;
                if let Some(v) = elem_if_present(vm, &o, a, k)? {
                    init = Some(v);
                    break;
                }
            }
        } else {
            k = 0;
            while k < len {
                vm.tick()?;
                if let Some(v) = elem_if_present(vm, &o, a, k)? {
                    init = Some(v);
                    k += 1;
                    break;
                }
                k += 1;
            }
        }
        match init {
            Some(v) => v,
            None => return vm.type_error("Reduce of empty array with no initial value"),
        }
    };
    if !has_init {
        // `k` already points to the next index to process.
    } else if right {
        k = len;
    } else {
        k = 0;
    }
    let wants_meta = !matches!(
        cb.as_obj().map(|r| &vm.heap.get(r).kind),
        Some(Kind::Closure(c)) if !c.code.needs_args && c.code.nparams <= 2
    );
    if right {
        while k > 0 {
            vm.tick()?;
            k -= 1;
            if let Some(v) = elem_if_present(vm, &o, a, k)? {
                acc = if wants_meta {
                    let args = [acc, v, Value::Num(k as f64), o.clone()];
                    vm.call(&cb, Value::Undefined, &args)?
                } else {
                    let args = [acc, v];
                    vm.call(&cb, Value::Undefined, &args)?
                };
            }
        }
    } else {
        while k < len {
            vm.tick()?;
            if let Some(v) = elem_if_present(vm, &o, a, k)? {
                acc = if wants_meta {
                    let args = [acc, v, Value::Num(k as f64), o.clone()];
                    vm.call(&cb, Value::Undefined, &args)?
                } else {
                    let args = [acc, v];
                    vm.call(&cb, Value::Undefined, &args)?
                };
            }
            k += 1;
        }
    }
    Ok(acc)
}

fn reduce(vm: &mut Vm, c: &Call) -> JsResult {
    reduce_impl(vm, c, false)
}

fn reduce_right(vm: &mut Vm, c: &Call) -> JsResult {
    reduce_impl(vm, c, true)
}

fn check_comparator(vm: &mut Vm, cmp: &Value) -> Result<(), Value> {
    if !matches!(cmp, Value::Undefined) && !vm.is_callable(cmp) {
        return vm.type_error("The comparison function must be either a function or undefined");
    }
    Ok(())
}

fn cmp_gt(vm: &mut Vm, cmp: &Value, a: &Value, b: &Value) -> Result<bool, Value> {
    let args = [a.clone(), b.clone()];
    let r = vm.call(cmp, Value::Undefined, &args)?;
    match r {
        Value::Num(n) => Ok(n > 0.0),
        other => Ok(vm.to_number(&other)? > 0.0),
    }
}

/// Stable bottom-up merge sort using only `cmp(earlier, later) > 0` (so
/// boolean and NaN-returning comparators match spec). Also used by
/// `TypedArray.prototype.sort` via `prelude::merge_sort`.
pub(crate) fn merge_sort_slice(vm: &mut Vm, vals: &mut [Value], cmp: &Value) -> Result<(), Value> {
    let n = vals.len();
    if n <= 1 {
        return Ok(());
    }
    const RUN: usize = 32;
    let mut lo = 0;
    while lo < n {
        let hi = (lo + RUN).min(n);
        for i in (lo + 1)..hi {
            let x = vals[i].clone();
            let mut l = lo;
            let mut r = i;
            while l < r {
                let m = l + (r - l) / 2;
                if cmp_gt(vm, cmp, &vals[m], &x)? {
                    r = m;
                } else {
                    l = m + 1;
                }
            }
            if l < i {
                vals[l..=i].rotate_right(1);
            }
        }
        lo += RUN;
    }
    if n <= RUN {
        return Ok(());
    }
    let mut dst = vec![Value::Undefined; n];
    let mut in_dst = false;
    let mut w = RUN;
    while w < n {
        let (src, out): (&[Value], &mut [Value]) = if in_dst {
            (&dst, vals)
        } else {
            (vals, &mut dst)
        };
        let mut lo = 0;
        while lo < n {
            let mid = (lo + w).min(n);
            let hi = (lo + 2 * w).min(n);
            if mid >= hi || !cmp_gt(vm, cmp, &src[mid - 1], &src[mid])? {
                out[lo..hi].clone_from_slice(&src[lo..hi]);
                lo += 2 * w;
                continue;
            }
            let (mut i, mut j, mut k) = (lo, mid, lo);
            while i < mid && j < hi {
                if cmp_gt(vm, cmp, &src[i], &src[j])? {
                    out[k] = src[j].clone();
                    j += 1;
                } else {
                    out[k] = src[i].clone();
                    i += 1;
                }
                k += 1;
            }
            if i < mid {
                out[k..k + (mid - i)].clone_from_slice(&src[i..mid]);
            } else if j < hi {
                out[k..k + (hi - j)].clone_from_slice(&src[j..hi]);
            }
            lo += 2 * w;
        }
        in_dst = !in_dst;
        w *= 2;
    }
    if in_dst {
        vals.clone_from_slice(&dst);
    }
    Ok(())
}

fn sort_default_vec(vm: &mut Vm, vals: &mut Vec<Value>) -> Result<(), Value> {
    let mut keyed = Vec::with_capacity(vals.len());
    for v in vals.drain(..) {
        let k = vm.to_string(&v)?;
        keyed.push((k, v));
    }
    keyed.sort_by(|a, b| a.0.units().cmp(b.0.units()));
    vals.extend(keyed.into_iter().map(|(_, v)| v));
    Ok(())
}

fn sort(vm: &mut Vm, c: &Call) -> JsResult {
    let cmp = c.arg(0);
    check_comparator(vm, &cmp)?;
    let o = Value::Obj(vm.to_object(&c.this)?);
    let a = o.as_obj().unwrap();
    let len = vm.length_of(&o)?;
    let mut vals: Vec<Value> = Vec::new();
    let mut undefs: usize = 0;
    let fast_in = match &vm.heap.get(a).kind {
        Kind::Array(el) if el.len() == len && el.iter().all(|v| !matches!(v, Value::Empty)) => {
            vals.reserve(len);
            for v in el {
                if matches!(v, Value::Undefined) {
                    undefs += 1;
                } else {
                    vals.push(v.clone());
                }
            }
            true
        }
        _ => false,
    };
    if !fast_in {
        for k in 0..len {
            vm.tick()?;
            if let Some(v) = elem_if_present(vm, &o, a, k)? {
                if matches!(v, Value::Undefined) {
                    undefs += 1;
                } else {
                    vals.push(v);
                }
            }
        }
    }
    if matches!(cmp, Value::Undefined) {
        sort_default_vec(vm, &mut vals)?;
    } else {
        merge_sort_slice(vm, &mut vals, &cmp)?;
    }
    let n = vals.len();
    let total_present = n + undefs;
    if fast_in && total_present == len {
        let obj = vm.heap.get_mut(a);
        if obj.elem_flags == WEC && obj.extensible && !obj.len_ro {
            if let Kind::Array(el) = &mut obj.kind {
                if el.len() == len && el.iter().all(|v| !matches!(v, Value::Empty)) {
                    vals.resize(len, Value::Undefined);
                    *el = vals;
                    return Ok(o);
                }
            }
        }
    }
    let mut k = 0;
    for v in vals {
        vm.tick()?;
        vm.set_elem(&o, &idx(k), v, true)?;
        k += 1;
    }
    for _ in 0..undefs {
        vm.tick()?;
        vm.set_elem(&o, &idx(k), Value::Undefined, true)?;
        k += 1;
    }
    while k < len {
        vm.tick()?;
        if vm.has_property(a, &key(k))? {
            vm.delete_value(&o, &key(k), true)?;
        }
        k += 1;
    }
    Ok(o)
}

fn to_sorted(vm: &mut Vm, c: &Call) -> JsResult {
    let cmp = c.arg(0);
    check_comparator(vm, &cmp)?;
    let o = Value::Obj(vm.to_object(&c.this)?);
    let a = o.as_obj().unwrap();
    let len = vm.length_of(&o)?;
    check_array_len(vm, len)?;
    let mut vals: Vec<Value> = Vec::new();
    let mut undefs: usize = 0;
    let fast_in = match &vm.heap.get(a).kind {
        Kind::Array(el) if el.len() == len && el.iter().all(|v| !matches!(v, Value::Empty)) => {
            vals.reserve(len);
            for v in el {
                if matches!(v, Value::Undefined) {
                    undefs += 1;
                } else {
                    vals.push(v.clone());
                }
            }
            true
        }
        _ => false,
    };
    if !fast_in {
        for k in 0..len {
            vm.tick()?;
            let v = vm.get_elem(&o, &idx(k))?;
            if matches!(v, Value::Undefined) {
                undefs += 1;
            } else {
                vals.push(v);
            }
        }
    }
    if matches!(cmp, Value::Undefined) {
        sort_default_vec(vm, &mut vals)?;
    } else {
        merge_sort_slice(vm, &mut vals, &cmp)?;
    }
    vals.resize(vals.len() + undefs, Value::Undefined);
    Ok(Value::Obj(vm.new_array(vals)))
}

fn check_callable(vm: &mut Vm, cb: &Value) -> Result<(), Value> {
    if !vm.is_callable(cb) {
        let d = vm.describe(cb);
        return vm.type_error(format!("{d} is not a function"));
    }
    Ok(())
}

fn for_each(vm: &mut Vm, c: &Call) -> JsResult {
    let o = Value::Obj(vm.to_object(&c.this)?);
    let a = o.as_obj().unwrap();
    let len = vm.length_of(&o)?;
    let cb = c.arg(0);
    check_callable(vm, &cb)?;
    let this_arg = c.arg(1);
    for k in 0..len {
        vm.tick()?;
        if let Some(v) = elem_if_present(vm, &o, a, k)? {
            let args = [v, Value::Num(k as f64), o.clone()];
            vm.call(&cb, this_arg.clone(), &args)?;
        }
    }
    Ok(Value::Undefined)
}

fn map(vm: &mut Vm, c: &Call) -> JsResult {
    let o = Value::Obj(vm.to_object(&c.this)?);
    let a = o.as_obj().unwrap();
    let len = vm.length_of(&o)?;
    let cb = c.arg(0);
    check_callable(vm, &cb)?;
    let this_arg = c.arg(1);
    let target = species(vm, &o, len)?;
    let to = target.as_obj().unwrap();
    for k in 0..len {
        vm.tick()?;
        if let Some(v) = elem_if_present(vm, &o, a, k)? {
            let args = [v, Value::Num(k as f64), o.clone()];
            let r = vm.call(&cb, this_arg.clone(), &args)?;
            if fast(vm, &target).is_some() {
                if let Kind::Array(el) = &mut vm.heap.get_mut(to).kind {
                    if k < el.len() {
                        el[k] = r;
                        continue;
                    }
                }
            }
            cdp(vm, &target, k, r)?;
        }
    }
    Ok(target)
}

fn filter(vm: &mut Vm, c: &Call) -> JsResult {
    let o = Value::Obj(vm.to_object(&c.this)?);
    let a = o.as_obj().unwrap();
    let len = vm.length_of(&o)?;
    let cb = c.arg(0);
    check_callable(vm, &cb)?;
    let this_arg = c.arg(1);
    let target = species(vm, &o, 0)?;
    let to = target.as_obj().unwrap();
    let mut pos = 0;
    for k in 0..len {
        vm.tick()?;
        if let Some(v) = elem_if_present(vm, &o, a, k)? {
            let args = [v.clone(), Value::Num(k as f64), o.clone()];
            if truthy(&vm.call(&cb, this_arg.clone(), &args)?) {
                if fast(vm, &target).is_some() {
                    if let Kind::Array(el) = &mut vm.heap.get_mut(to).kind {
                        if pos == el.len() {
                            el.push(v);
                            pos += 1;
                            continue;
                        }
                    }
                }
                cdp(vm, &target, pos, v)?;
                pos += 1;
            }
        }
    }
    Ok(target)
}

pub(crate) fn from_like(vm: &mut Vm, c: &Call) -> JsResult {
    let ctor = c.arg(0);
    let array_like = Value::Obj(vm.to_object(&c.arg(1))?);
    let ao = array_like.as_obj().unwrap();
    let len = vm.length_of(&array_like)?;
    let mapfn = c.arg(2);
    let mapping = !matches!(mapfn, Value::Undefined);
    let this_arg = c.arg(3);
    let a = if ctor.as_obj() == Some(vm.realm.array_ctor) || !vm.is_constructor(&ctor) {
        check_array_len(vm, len)?;
        Value::Obj(vm.new_array(vec![Value::Empty; len]))
    } else {
        vm.construct(&ctor, &[idx(len)], None)?
    };
    let ato = a.as_obj();
    for k in 0..len {
        vm.tick()?;
        let v = {
            let ob = vm.heap.get(ao);
            match &ob.kind {
                Kind::Array(el) if k < el.len() && !matches!(el[k], Value::Empty) => {
                    Some(el[k].clone())
                }
                Kind::Ordinary
                    if !vm.proto_indexed
                        && ob.proto == Some(vm.realm.object_proto)
                        && ob.props.len() <= 8
                        && ob.props.keys().iter().all(|pk| pk.as_index().is_none()) =>
                {
                    Some(Value::Undefined)
                }
                _ => None,
            }
        };
        let mut v = match v {
            Some(v) => v,
            None => vm.get_elem(&array_like, &idx(k))?,
        };
        if mapping {
            let args = [v, idx(k)];
            v = vm.call(&mapfn, this_arg.clone(), &args)?;
        }
        if let Some(to) = ato {
            if fast(vm, &a).is_some() {
                if let Kind::Array(el) = &mut vm.heap.get_mut(to).kind {
                    if k < el.len() {
                        el[k] = v;
                        continue;
                    }
                }
            }
        }
        cdp(vm, &a, k, v)?;
    }
    let len_ok = ato.is_some_and(|to| {
        fast(vm, &a).is_some()
            && matches!(&vm.heap.get(to).kind, Kind::Array(el) if el.len() == len)
    });
    if !len_ok {
        set_len(vm, &a, len)?;
    }
    Ok(a)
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
    vm.method(ap, "forEach", 1, for_each);
    vm.method(ap, "map", 1, map);
    vm.method(ap, "filter", 1, filter);
    vm.method(ap, "reduce", 1, reduce);
    vm.method(ap, "reduceRight", 1, reduce_right);
    vm.method(ap, "sort", 1, sort);
    vm.method(ap, "toSorted", 1, to_sorted);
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
