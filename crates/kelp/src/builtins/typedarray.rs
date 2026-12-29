//! %TypedArray%, the ten typed array constructors and the prototype
//! methods that don't call back into script.
//!
//! `map`, `filter`, `forEach`, `sort` with a comparator, `from`, `of` and
//! the other callback methods are self-hosted in `prelude.js` on top of
//! the helpers at the end of this file. The integer-indexed exotic object
//! behaviour (`ta[i]`, `i in ta`, defineProperty on an index…) is in
//! `props.rs` and `binary.rs`.

use crate::binary::*;
use crate::builtins::arraybuffer::to_index;
use crate::object::*;
use crate::value::*;
use crate::vm::{Call, ErrKind, JsResult, NativeFn, Vm};

// ---------------------------------------------------------------- helpers

/// The typed array `v` is, without any bounds check.
fn as_ta(vm: &mut Vm, v: &Value) -> Result<(ObjRef, TypedArray), Value> {
    if let Value::Obj(o) = v {
        if let Some(t) = vm.ta_info(*o) {
            return Ok((*o, t));
        }
    }
    let d = vm.describe(v);
    vm.type_error(format!("{d} is not a typed array"))
}

/// ValidateTypedArray: a typed array that is in bounds, and its length.
fn validate(vm: &mut Vm, v: &Value) -> Result<(ObjRef, TypedArray, usize), Value> {
    let (o, t) = as_ta(vm, v)?;
    match vm.ta_len(&t) {
        Some(n) => Ok((o, t, n)),
        None => vm
            .type_error("Cannot perform this operation on a detached or out-of-bounds typed array"),
    }
}

fn revalidate(vm: &mut Vm, o: ObjRef) -> Result<usize, Value> {
    let t = vm.ta_info(o).expect("typed array");
    match vm.ta_len(&t) {
        Some(n) => Ok(n),
        None => vm
            .type_error("Cannot perform this operation on a detached or out-of-bounds typed array"),
    }
}

fn native_kind(vm: &Vm, c: &Call) -> TaKind {
    match &vm.heap.get(c.callee).kind {
        Kind::Native(n) => match n.data {
            Value::Num(i) => TaKind::ALL[i as usize],
            _ => TaKind::Uint8,
        },
        _ => TaKind::Uint8,
    }
}

/// A new typed array of `kind` with a buffer of its own, `len` elements.
fn allocate(vm: &mut Vm, kind: TaKind, proto: ObjRef, len: usize) -> Result<ObjRef, Value> {
    let Some(bytes) = len.checked_mul(kind.size()) else {
        return vm.throw(ErrKind::Range, "Invalid typed array length");
    };
    let bp = vm.realm.arraybuffer_proto;
    let buf = vm.new_array_buffer(bp, bytes, None)?;
    Ok(vm.new_typed_array(kind, proto, buf, 0, Some(len)))
}

fn create_same_type(vm: &mut Vm, exemplar: TaKind, len: usize) -> Result<ObjRef, Value> {
    let proto = vm.ta_proto(exemplar);
    allocate(vm, exemplar, proto, len)
}

/// TypedArrayCreateFromConstructor.
fn create_from_ctor(vm: &mut Vm, ctor: &Value, args: &[Value]) -> Result<ObjRef, Value> {
    let new = vm.construct(ctor, args, None)?;
    let (o, _, len) = validate(vm, &new)?;
    if let [Value::Num(n)] = args {
        if (len as f64) < *n {
            return vm.type_error("Species constructor returned a typed array that is too small");
        }
    }
    Ok(o)
}

/// TypedArraySpeciesCreate.
fn species_create(vm: &mut Vm, exemplar: ObjRef, args: &[Value]) -> Result<ObjRef, Value> {
    let t = vm.ta_info(exemplar).expect("typed array");
    let dflt = vm.ta_ctor(t.kind);
    let ctor = crate::regexp::species_ctor(vm, &Value::Obj(exemplar), dflt)?;
    let r = create_from_ctor(vm, &ctor, args)?;
    let rk = vm.ta_info(r).expect("typed array").kind;
    if rk.is_bigint() != t.kind.is_bigint() {
        return content_type_error(vm);
    }
    Ok(r)
}

fn content_type_error<T>(vm: &mut Vm) -> Result<T, Value> {
    vm.type_error("Content type of the typed arrays differs (BigInt and Number)")
}

fn bytes_of(vm: &Vm, t: &TypedArray, n: usize) -> Vec<u8> {
    let es = t.kind.size();
    vm.buf(t.buffer).data[t.byte_offset..t.byte_offset + n * es].to_vec()
}

// ---------------------------------------------------------------- constructors

fn abstract_ctor(vm: &mut Vm, _c: &Call) -> JsResult {
    vm.type_error("Abstract class TypedArray not directly constructable")
}

fn construct(vm: &mut Vm, c: &Call) -> JsResult {
    let kind = native_kind(vm, c);
    let Some(nt) = c.new_target else {
        return vm.type_error(format!("Constructor {} requires 'new'", kind.name()));
    };
    let dflt = vm.ta_proto(kind);
    let first = c.arg(0);
    let Value::Obj(src) = first else {
        let len = to_index(vm, &first)?;
        let proto = vm.proto_from_ctor(nt, dflt)?;
        return Ok(Value::Obj(allocate(vm, kind, proto, len)?));
    };
    let proto = vm.proto_from_ctor(nt, dflt)?;
    if let Some(st) = vm.ta_info(src) {
        // InitializeTypedArrayFromTypedArray
        let Some(len) = vm.ta_len(&st) else {
            return vm.type_error("Cannot construct from a detached or out-of-bounds typed array");
        };
        if st.kind.is_bigint() != kind.is_bigint() {
            return content_type_error(vm);
        }
        let o = allocate(vm, kind, proto, len)?;
        if st.kind == kind {
            let bytes = bytes_of(vm, &st, len);
            let t = vm.ta_info(o).unwrap();
            vm.buf_mut(t.buffer).data.copy_from_slice(&bytes);
        } else {
            for i in 0..len {
                let v = vm.ta_read(src, i).unwrap_or(Value::Num(0.0));
                vm.ta_write(o, i, &v);
            }
        }
        return Ok(Value::Obj(o));
    }
    if let Some(buf) = vm.is_array_buffer(&first) {
        return from_buffer(vm, kind, proto, buf, &c.arg(1), &c.arg(2));
    }
    // an iterable or an array-like
    let ik = PropKey::Sym(vm.sym.iterator.clone());
    let m = vm.get(&first, &ik)?;
    if !m.is_nullish() {
        if !vm.is_callable(&m) {
            return vm.type_error("Symbol.iterator is not a function");
        }
        let it = vm.call(&m, first.clone(), &[])?;
        if !matches!(it, Value::Obj(_)) {
            return vm.type_error("Result of the Symbol.iterator method is not an object");
        }
        let nk = vm.names.next.clone();
        let next = vm.get(&it, &nk)?;
        let ip = vm.realm.iterator_proto;
        let rec = vm.new_iterator(
            IterState::Record {
                iter: it,
                next,
                done: false,
            },
            ip,
        );
        let mut values = Vec::new();
        while let Some(v) = vm.iter_step(rec)? {
            vm.tick()?;
            values.push(v);
        }
        let o = allocate(vm, kind, proto, values.len())?;
        for (k, v) in values.iter().enumerate() {
            vm.ta_set_numeric(o, k as f64, v)?;
        }
        return Ok(Value::Obj(o));
    }
    let len = vm.length_of(&first)?;
    let o = allocate(vm, kind, proto, len)?;
    for k in 0..len {
        vm.tick()?;
        let v = vm.get_elem(&first, &Value::Num(k as f64))?;
        vm.ta_set_numeric(o, k as f64, &v)?;
    }
    Ok(Value::Obj(o))
}

/// InitializeTypedArrayFromArrayBuffer.
fn from_buffer(
    vm: &mut Vm,
    kind: TaKind,
    proto: ObjRef,
    buf: ObjRef,
    byte_offset: &Value,
    length: &Value,
) -> JsResult {
    let es = kind.size();
    let offset = to_index(vm, byte_offset)?;
    if offset % es != 0 {
        return vm.throw(
            ErrKind::Range,
            format!(
                "start offset of {} should be a multiple of {es}",
                kind.name()
            ),
        );
    }
    let new_length = if length.is_undefined() {
        None
    } else {
        Some(to_index(vm, length)?)
    };
    if vm.buf(buf).detached {
        return vm.type_error("Cannot construct a typed array on a detached ArrayBuffer");
    }
    let blen = vm.buf(buf).data.len();
    let fixed = vm.buf(buf).max_len.is_none();
    let len = match new_length {
        None if !fixed => {
            if offset > blen {
                return vm.throw(
                    ErrKind::Range,
                    "Start offset is outside the bounds of the buffer",
                );
            }
            None
        }
        None => {
            if blen % es != 0 {
                return vm.throw(
                    ErrKind::Range,
                    format!(
                        "byte length of {} should be a multiple of {es}",
                        kind.name()
                    ),
                );
            }
            if offset > blen {
                return vm.throw(
                    ErrKind::Range,
                    "Start offset is outside the bounds of the buffer",
                );
            }
            Some((blen - offset) / es)
        }
        Some(n) => {
            let end = n
                .checked_mul(es)
                .and_then(|b| b.checked_add(offset))
                .filter(|e| *e <= blen);
            if end.is_none() {
                return vm.throw(ErrKind::Range, "Invalid typed array length");
            }
            Some(n)
        }
    };
    Ok(Value::Obj(
        vm.new_typed_array(kind, proto, buf, offset, len),
    ))
}

fn species(_vm: &mut Vm, c: &Call) -> JsResult {
    Ok(c.this.clone())
}

// ---------------------------------------------------------------- accessors

fn get_buffer(vm: &mut Vm, c: &Call) -> JsResult {
    let (_, t) = as_ta(vm, &c.this)?;
    Ok(Value::Obj(t.buffer))
}

fn get_byte_length(vm: &mut Vm, c: &Call) -> JsResult {
    let (_, t) = as_ta(vm, &c.this)?;
    Ok(Value::Num(
        (vm.ta_len(&t).unwrap_or(0) * t.kind.size()) as f64,
    ))
}

fn get_byte_offset(vm: &mut Vm, c: &Call) -> JsResult {
    let (_, t) = as_ta(vm, &c.this)?;
    Ok(Value::Num(match vm.ta_len(&t) {
        Some(_) => t.byte_offset as f64,
        None => 0.0,
    }))
}

fn get_length(vm: &mut Vm, c: &Call) -> JsResult {
    let (_, t) = as_ta(vm, &c.this)?;
    Ok(Value::Num(vm.ta_len(&t).unwrap_or(0) as f64))
}

fn get_tag(vm: &mut Vm, c: &Call) -> JsResult {
    if let Value::Obj(o) = &c.this {
        if let Some(t) = vm.ta_info(*o) {
            return Ok(Value::str(t.kind.name()));
        }
    }
    Ok(Value::Undefined)
}

// ---------------------------------------------------------------- methods

fn at(vm: &mut Vm, c: &Call) -> JsResult {
    let (o, _, len) = validate(vm, &c.this)?;
    let rel = vm.to_integer(&c.arg(0))?;
    let k = if rel >= 0.0 { rel } else { len as f64 + rel };
    if k < 0.0 || k >= len as f64 {
        return Ok(Value::Undefined);
    }
    Ok(vm.ta_get_numeric(o, k))
}

fn copy_within(vm: &mut Vm, c: &Call) -> JsResult {
    let (o, _, len) = validate(vm, &c.this)?;
    let to = vm.relative_index(&c.arg(0), len, 0)?;
    let from = vm.relative_index(&c.arg(1), len, 0)?;
    let fin = vm.relative_index(&c.arg(2), len, len)?;
    let count = fin.saturating_sub(from).min(len - to);
    if count > 0 {
        let newlen = revalidate(vm, o)?;
        let t = vm.ta_info(o).unwrap();
        let es = t.kind.size();
        let limit = newlen * es + t.byte_offset;
        let to_b = to * es + t.byte_offset;
        let from_b = from * es + t.byte_offset;
        let m = (count * es).min(limit.saturating_sub(from_b.max(to_b)));
        if m > 0 {
            vm.buf_mut(t.buffer)
                .data
                .copy_within(from_b..from_b + m, to_b);
        }
    }
    Ok(c.this.clone())
}

fn iter_of(vm: &mut Vm, c: &Call, kind: IterKind) -> JsResult {
    let (o, _, _) = validate(vm, &c.this)?;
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

fn entries(vm: &mut Vm, c: &Call) -> JsResult {
    iter_of(vm, c, IterKind::Entries)
}
fn keys(vm: &mut Vm, c: &Call) -> JsResult {
    iter_of(vm, c, IterKind::Keys)
}
fn values(vm: &mut Vm, c: &Call) -> JsResult {
    iter_of(vm, c, IterKind::Values)
}

fn fill(vm: &mut Vm, c: &Call) -> JsResult {
    let (o, t, len) = validate(vm, &c.this)?;
    let v = vm.ta_convert(t.kind, &c.arg(0))?;
    let start = vm.relative_index(&c.arg(1), len, 0)?;
    let end = vm.relative_index(&c.arg(2), len, len)?;
    let newlen = revalidate(vm, o)?;
    let end = end.min(newlen);
    for k in start..end {
        vm.ta_write(o, k, &v);
    }
    Ok(c.this.clone())
}

/// The first index for a forward search (`fromIndex`), or None when the
/// search is empty.
fn search_start(vm: &mut Vm, from: &Value, len: usize) -> Result<Option<usize>, Value> {
    let n = vm.to_integer(from)?;
    if n == f64::INFINITY {
        return Ok(None);
    }
    let k = if n >= 0.0 {
        n
    } else {
        (len as f64 + n).max(0.0)
    };
    if k >= len as f64 {
        return Ok(None);
    }
    Ok(Some(k as usize))
}

fn includes(vm: &mut Vm, c: &Call) -> JsResult {
    let (o, _, len) = validate(vm, &c.this)?;
    if len == 0 {
        return Ok(Value::Bool(false));
    }
    let Some(start) = search_start(vm, &c.arg(1), len)? else {
        return Ok(Value::Bool(false));
    };
    let target = c.arg(0);
    for k in start..len {
        let e = vm.ta_get_numeric(o, k as f64);
        if e.same_value_zero(&target) {
            return Ok(Value::Bool(true));
        }
    }
    Ok(Value::Bool(false))
}

fn index_of(vm: &mut Vm, c: &Call) -> JsResult {
    let (o, _, len) = validate(vm, &c.this)?;
    if len == 0 {
        return Ok(Value::Num(-1.0));
    }
    let Some(start) = search_start(vm, &c.arg(1), len)? else {
        return Ok(Value::Num(-1.0));
    };
    let target = c.arg(0);
    for k in start..len {
        if let Some(x) = vm.ta_read(o, k) {
            if x.strict_eq(&target) {
                return Ok(Value::Num(k as f64));
            }
        }
    }
    Ok(Value::Num(-1.0))
}

fn last_index_of(vm: &mut Vm, c: &Call) -> JsResult {
    let (o, _, len) = validate(vm, &c.this)?;
    if len == 0 {
        return Ok(Value::Num(-1.0));
    }
    let n = if c.args.len() > 1 {
        vm.to_integer(&c.arg(1))?
    } else {
        len as f64 - 1.0
    };
    if n == f64::NEG_INFINITY {
        return Ok(Value::Num(-1.0));
    }
    let k = if n >= 0.0 {
        n.min(len as f64 - 1.0)
    } else {
        len as f64 + n
    };
    if k < 0.0 {
        return Ok(Value::Num(-1.0));
    }
    let target = c.arg(0);
    let mut k = k as usize;
    loop {
        if let Some(x) = vm.ta_read(o, k) {
            if x.strict_eq(&target) {
                return Ok(Value::Num(k as f64));
            }
        }
        if k == 0 {
            break;
        }
        k -= 1;
    }
    Ok(Value::Num(-1.0))
}

fn join(vm: &mut Vm, c: &Call) -> JsResult {
    let (o, _, len) = validate(vm, &c.this)?;
    let sep: Vec<u16> = if c.arg(0).is_undefined() {
        vec![b',' as u16]
    } else {
        vm.to_string(&c.arg(0))?.units().to_vec()
    };
    let mut out: Vec<u16> = Vec::new();
    for k in 0..len {
        vm.tick()?;
        if k > 0 {
            out.extend_from_slice(&sep);
        }
        if let Some(x) = vm.ta_read(o, k) {
            out.extend(vm.to_string(&x)?.units());
        }
        vm.check_string_len(out.len())?;
    }
    Ok(Value::Str(JsStr::from_units(out)))
}

fn reverse(vm: &mut Vm, c: &Call) -> JsResult {
    let (_, t, len) = validate(vm, &c.this)?;
    let es = t.kind.size();
    let data = &mut vm.buf_mut(t.buffer).data[t.byte_offset..t.byte_offset + len * es];
    for i in 0..len / 2 {
        let j = len - 1 - i;
        for b in 0..es {
            data.swap(i * es + b, j * es + b);
        }
    }
    Ok(c.this.clone())
}

fn set(vm: &mut Vm, c: &Call) -> JsResult {
    let (target, tt) = as_ta(vm, &c.this)?;
    let offset = vm.to_integer(&c.arg(1))?;
    if offset < 0.0 {
        return vm.throw(ErrKind::Range, "offset is out of bounds");
    }
    let source = c.arg(0);
    if let Value::Obj(so) = &source {
        if let Some(st) = vm.ta_info(*so) {
            let Some(tlen) = vm.ta_len(&tt) else {
                return vm.type_error("Cannot set on a detached or out-of-bounds typed array");
            };
            let Some(slen) = vm.ta_len(&st) else {
                return vm.type_error("Cannot set from a detached or out-of-bounds typed array");
            };
            if st.kind.is_bigint() != tt.kind.is_bigint() {
                return content_type_error(vm);
            }
            if offset == f64::INFINITY || slen as f64 + offset > tlen as f64 {
                return vm.throw(ErrKind::Range, "offset is out of bounds");
            }
            let off = offset as usize;
            if st.kind == tt.kind {
                let bytes = bytes_of(vm, &st, slen);
                let at = tt.byte_offset + off * tt.kind.size();
                vm.buf_mut(tt.buffer).data[at..at + bytes.len()].copy_from_slice(&bytes);
            } else if st.buffer != tt.buffer {
                for i in 0..slen {
                    let v = vm.ta_read(*so, i).unwrap_or(Value::Num(0.0));
                    vm.ta_write(target, off + i, &v);
                }
            } else {
                let vals: Vec<Value> = (0..slen)
                    .map(|i| vm.ta_read(*so, i).unwrap_or(Value::Num(0.0)))
                    .collect();
                for (i, v) in vals.iter().enumerate() {
                    vm.ta_write(target, off + i, v);
                }
            }
            return Ok(Value::Undefined);
        }
    }
    let Some(tlen) = vm.ta_len(&tt) else {
        return vm.type_error("Cannot set on a detached or out-of-bounds typed array");
    };
    let src = vm.to_object(&source)?;
    let sv = Value::Obj(src);
    let slen = vm.length_of(&sv)?;
    if offset == f64::INFINITY || slen as f64 + offset > tlen as f64 {
        return vm.throw(ErrKind::Range, "offset is out of bounds");
    }
    let off = offset as usize;
    for k in 0..slen {
        vm.tick()?;
        let v = vm.get_elem(&sv, &Value::Num(k as f64))?;
        vm.ta_set_numeric(target, (off + k) as f64, &v)?;
    }
    Ok(Value::Undefined)
}

fn slice(vm: &mut Vm, c: &Call) -> JsResult {
    let (o, t, len) = validate(vm, &c.this)?;
    let start = vm.relative_index(&c.arg(0), len, 0)?;
    let end = vm.relative_index(&c.arg(1), len, len)?;
    let count = end.saturating_sub(start);
    let a = species_create(vm, o, &[Value::Num(count as f64)])?;
    if count > 0 {
        let newlen = revalidate(vm, o)?;
        let end = end.min(newlen);
        let count = end.saturating_sub(start);
        let at = vm.ta_info(a).unwrap();
        if at.kind == t.kind {
            let es = t.kind.size();
            let src_start = t.byte_offset + start * es;
            let src_end = src_start + count * es;
            let mut dst = at.byte_offset;
            let dst_limit = at.byte_offset + count * es;
            // byte by byte, as the specification does: the two arrays may
            // share a buffer
            let mut s = src_start;
            while s < src_end && dst < dst_limit {
                let b = vm.buf(t.buffer).data.get(s).copied();
                let Some(b) = b else { break };
                if let Some(slot) = vm.buf_mut(at.buffer).data.get_mut(dst) {
                    *slot = b;
                }
                s += 1;
                dst += 1;
            }
        } else {
            for (n, k) in (start..end).enumerate() {
                let v = vm.ta_get_numeric(o, k as f64);
                vm.ta_set_numeric(a, n as f64, &v)?;
            }
        }
    }
    Ok(Value::Obj(a))
}

fn subarray(vm: &mut Vm, c: &Call) -> JsResult {
    let (o, t) = as_ta(vm, &c.this)?;
    let src_len = vm.ta_len(&t).unwrap_or(0);
    let start = vm.relative_index(&c.arg(0), src_len, 0)?;
    let es = t.kind.size();
    let begin_byte = t.byte_offset + start * es;
    let buf = Value::Obj(t.buffer);
    let args = if t.length.is_none() && c.arg(1).is_undefined() {
        vec![buf, Value::Num(begin_byte as f64)]
    } else {
        let end = vm.relative_index(&c.arg(1), src_len, src_len)?;
        let new_len = end.saturating_sub(start);
        vec![
            buf,
            Value::Num(begin_byte as f64),
            Value::Num(new_len as f64),
        ]
    };
    Ok(Value::Obj(species_create(vm, o, &args)?))
}

fn to_reversed(vm: &mut Vm, c: &Call) -> JsResult {
    let (o, t, len) = validate(vm, &c.this)?;
    let a = create_same_type(vm, t.kind, len)?;
    for k in 0..len {
        let v = vm.ta_read(o, len - 1 - k).unwrap_or(Value::Num(0.0));
        vm.ta_write(a, k, &v);
    }
    Ok(Value::Obj(a))
}

fn with(vm: &mut Vm, c: &Call) -> JsResult {
    let (o, t, len) = validate(vm, &c.this)?;
    let rel = vm.to_integer(&c.arg(0))?;
    let actual = if rel >= 0.0 { rel } else { len as f64 + rel };
    let v = vm.ta_convert(t.kind, &c.arg(1))?;
    if !vm.ta_is_valid(o, actual) {
        return vm.throw(ErrKind::Range, "Invalid typed array index");
    }
    let a = create_same_type(vm, t.kind, len)?;
    for k in 0..len {
        // an element the coercions shrank away reads as undefined, which
        // a BigInt array can't store
        let x = if k as f64 == actual {
            v.clone()
        } else {
            vm.ta_get_numeric(o, k as f64)
        };
        vm.ta_set_numeric(a, k as f64, &x)?;
    }
    Ok(Value::Obj(a))
}

/// Numeric order: -0 before +0, NaN last.
fn compare_numbers(a: f64, b: f64) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    match (a.is_nan(), b.is_nan()) {
        (true, true) => Equal,
        (true, false) => Greater,
        (false, true) => Less,
        _ => {
            if a < b {
                Less
            } else if a > b {
                Greater
            } else if a == 0.0 && b == 0.0 {
                b.is_sign_negative().cmp(&a.is_sign_negative())
            } else {
                Equal
            }
        }
    }
}

// ---------------------------------------------------------------- helpers for prelude.js

/// `taValidate(o)`: ValidateTypedArray; returns the length.
pub fn h_validate(vm: &mut Vm, c: &Call) -> JsResult {
    let (_, _, len) = validate(vm, &c.arg(0))?;
    Ok(Value::Num(len as f64))
}

/// `taSpeciesCreate(o, ...args)`.
pub fn h_species_create(vm: &mut Vm, c: &Call) -> JsResult {
    let (o, _) = as_ta(vm, &c.arg(0))?;
    let a = species_create(vm, o, c.args.get(1..).unwrap_or(&[]))?;
    Ok(Value::Obj(a))
}

/// `taCreateSameType(o, len)`.
pub fn h_create_same_type(vm: &mut Vm, c: &Call) -> JsResult {
    let (_, t) = as_ta(vm, &c.arg(0))?;
    let len = to_index(vm, &c.arg(1))?;
    Ok(Value::Obj(create_same_type(vm, t.kind, len)?))
}

/// `taCreate(C, ...args)`: TypedArrayCreateFromConstructor.
pub fn h_create(vm: &mut Vm, c: &Call) -> JsResult {
    let ctor = c.arg(0);
    let a = create_from_ctor(vm, &ctor, c.args.get(1..).unwrap_or(&[]))?;
    Ok(Value::Obj(a))
}

/// `taSortDefault(o)`: sort in numeric order, in place.
pub fn h_sort_default(vm: &mut Vm, c: &Call) -> JsResult {
    let (o, _, len) = validate(vm, &c.arg(0))?;
    let mut vals: Vec<Value> = (0..len)
        .map(|i| vm.ta_read(o, i).unwrap_or(Value::Num(0.0)))
        .collect();
    vals.sort_by(|a, b| match (a, b) {
        (Value::BigInt(x), Value::BigInt(y)) => x.cmp(y),
        _ => compare_numbers(a.as_num().unwrap_or(0.0), b.as_num().unwrap_or(0.0)),
    });
    for (i, v) in vals.iter().enumerate() {
        vm.ta_write(o, i, v);
    }
    Ok(c.arg(0))
}

// ---------------------------------------------------------------- install

fn sym_getter(vm: &mut Vm, obj: ObjRef, sym: Sym, name: &str, f: NativeFn) {
    let g = vm.native(name, 0, f);
    vm.heap.get_mut(obj).props.insert(
        PropKey::Sym(sym),
        Prop {
            slot: Slot::Accessor(Some(g), None),
            flags: CONFIGURABLE,
        },
    );
}

pub fn install(vm: &mut Vm) {
    let g = vm.global;
    let tproto = vm.new_object();
    vm.realm.typedarray_proto = tproto;
    let tctor = vm.make_ctor("TypedArray", 0, abstract_ctor, tproto);
    vm.realm.typedarray_ctor = tctor;
    let sp = vm.sym.species.clone();
    sym_getter(vm, tctor, sp, "get [Symbol.species]", species);

    vm.getter(tproto, "buffer", get_buffer, None);
    vm.getter(tproto, "byteLength", get_byte_length, None);
    vm.getter(tproto, "byteOffset", get_byte_offset, None);
    vm.getter(tproto, "length", get_length, None);
    let tag = vm.sym.to_string_tag.clone();
    sym_getter(vm, tproto, tag, "get [Symbol.toStringTag]", get_tag);
    let methods: [(&str, u32, NativeFn); 16] = [
        ("at", 1, at),
        ("copyWithin", 2, copy_within),
        ("entries", 0, entries),
        ("fill", 1, fill),
        ("includes", 1, includes),
        ("indexOf", 1, index_of),
        ("join", 1, join),
        ("keys", 0, keys),
        ("lastIndexOf", 1, last_index_of),
        ("reverse", 0, reverse),
        ("set", 1, set),
        ("slice", 2, slice),
        ("subarray", 2, subarray),
        ("toReversed", 0, to_reversed),
        ("with", 2, with),
        ("values", 0, values),
    ];
    for (name, len, f) in methods {
        let m = vm.method(tproto, name, len, f);
        if name == "values" {
            let it = vm.sym.iterator.clone();
            vm.heap
                .get_mut(tproto)
                .props
                .insert(PropKey::Sym(it), Prop::data(Value::Obj(m), WC));
        }
    }
    // toString is Array.prototype.toString
    let ts = vm.names.to_string.clone();
    let ap = vm.realm.array_proto;
    if let Some(p) = vm.heap.get(ap).props.get(&ts).map(|p| p.cloned()) {
        vm.heap.get_mut(tproto).props.insert(ts, p);
    }

    for (i, kind) in TaKind::ALL.iter().enumerate() {
        let proto = vm.new_object_with_proto(Some(tproto));
        let ctor = vm.native_with_data(kind.name(), 3, construct, Value::Num(i as f64));
        if let Kind::Native(n) = &mut vm.heap.get_mut(ctor).kind {
            n.ctor = true;
        }
        let ob = vm.heap.get_mut(ctor);
        ob.proto = Some(tctor);
        let size = Value::Num(kind.size() as f64);
        ob.props
            .insert(vm.names.prototype.clone(), Prop::data(Value::Obj(proto), 0));
        ob.props.insert(
            PropKey::from("BYTES_PER_ELEMENT"),
            Prop::data(size.clone(), 0),
        );
        let pb = vm.heap.get_mut(proto);
        pb.props.insert(
            vm.names.constructor.clone(),
            Prop::data(Value::Obj(ctor), WC),
        );
        pb.props
            .insert(PropKey::from("BYTES_PER_ELEMENT"), Prop::data(size, 0));
        let r = &mut vm.realm;
        match kind {
            TaKind::Int8 => r.ta_int8 = ctor,
            TaKind::Uint8 => r.ta_uint8 = ctor,
            TaKind::Uint8Clamped => r.ta_uint8c = ctor,
            TaKind::Int16 => r.ta_int16 = ctor,
            TaKind::Uint16 => r.ta_uint16 = ctor,
            TaKind::Int32 => r.ta_int32 = ctor,
            TaKind::Uint32 => r.ta_uint32 = ctor,
            TaKind::Float16 => r.ta_float16 = ctor,
            TaKind::Float32 => r.ta_float32 = ctor,
            TaKind::Float64 => r.ta_float64 = ctor,
            TaKind::BigInt64 => r.ta_bigint64 = ctor,
            TaKind::BigUint64 => r.ta_biguint64 = ctor,
        }
        vm.hidden(g, kind.name(), Value::Obj(ctor));
    }
}
