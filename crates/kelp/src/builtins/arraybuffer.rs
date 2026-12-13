//! ArrayBuffer (with `resize`, `transfer` and friends) and DataView.
//!
//! The storage and conversions are in `binary.rs`; typed arrays are in
//! `typedarray.rs`.

use crate::binary::*;
use crate::object::*;
use crate::value::*;
use crate::vm::{truthy, Call, ErrKind, JsResult, Vm};

/// ToIndex: an integer in 0..=2^53-1, else RangeError.
pub fn to_index(vm: &mut Vm, v: &Value) -> Result<usize, Value> {
    if v.is_undefined() {
        return Ok(0);
    }
    let n = vm.to_integer(v)?;
    if !(0.0..=9007199254740991.0).contains(&n) {
        return vm.throw(ErrKind::Range, "Invalid index: out of range");
    }
    Ok(n as usize)
}

fn this_buffer(vm: &mut Vm, c: &Call, method: &str) -> Result<ObjRef, Value> {
    match vm.is_array_buffer(&c.this) {
        Some(o) => Ok(o),
        None => {
            let d = vm.describe(&c.this);
            vm.type_error(format!(
                "Method ArrayBuffer.prototype.{method} called on incompatible receiver {d}"
            ))
        }
    }
}

fn ab_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    let Some(nt) = c.new_target else {
        return vm.type_error("Constructor ArrayBuffer requires 'new'");
    };
    let len = to_index(vm, &c.arg(0))?;
    let mut max = None;
    if let Value::Obj(_) = c.arg(1) {
        let k = PropKey::Str(JsStr::new("maxByteLength"));
        let m = vm.get(&c.arg(1), &k)?;
        if !m.is_undefined() {
            max = Some(to_index(vm, &m)?);
        }
    }
    if let Some(m) = max {
        if len > m {
            return vm.throw(
                ErrKind::Range,
                "Invalid array buffer max length: byteLength exceeds maxByteLength",
            );
        }
    }
    let dflt = vm.realm.arraybuffer_proto;
    let proto = vm.proto_from_ctor(nt, dflt)?;
    Ok(Value::Obj(vm.new_array_buffer(proto, len, max)?))
}

fn ab_is_view(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Bool(match c.arg(0) {
        Value::Obj(o) => matches!(vm.heap.get(o).kind, Kind::TypedArray(_) | Kind::DataView(_)),
        _ => false,
    }))
}

fn species(_vm: &mut Vm, c: &Call) -> JsResult {
    Ok(c.this.clone())
}

fn ab_byte_length(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_buffer(vm, c, "byteLength")?;
    Ok(Value::Num(vm.buf(o).data.len() as f64))
}

fn ab_max_byte_length(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_buffer(vm, c, "maxByteLength")?;
    let b = vm.buf(o);
    Ok(Value::Num(if b.detached {
        0.0
    } else {
        b.max_len.unwrap_or(b.data.len()) as f64
    }))
}

fn ab_resizable(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_buffer(vm, c, "resizable")?;
    Ok(Value::Bool(vm.buf(o).max_len.is_some()))
}

fn ab_detached(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_buffer(vm, c, "detached")?;
    Ok(Value::Bool(vm.buf(o).detached))
}

fn ab_slice(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_buffer(vm, c, "slice")?;
    if vm.buf(o).detached {
        return vm
            .type_error("Cannot perform ArrayBuffer.prototype.slice on a detached ArrayBuffer");
    }
    let len = vm.buf(o).data.len();
    let first = vm.relative_index(&c.arg(0), len, 0)?;
    let fin = vm.relative_index(&c.arg(1), len, len)?;
    let new_len = fin.saturating_sub(first);
    let dflt = vm.realm.arraybuffer_ctor;
    let ctor = crate::regexp::species_ctor(vm, &c.this, dflt)?;
    let new = vm.construct(&ctor, &[Value::Num(new_len as f64)], None)?;
    let Some(n) = vm.is_array_buffer(&new) else {
        return vm.type_error("Species constructor did not return an ArrayBuffer");
    };
    if vm.buf(n).detached {
        return vm.type_error("Species constructor returned a detached ArrayBuffer");
    }
    if n == o {
        return vm.type_error("Species constructor returned the same ArrayBuffer");
    }
    if vm.buf(n).data.len() < new_len {
        return vm.type_error("Species constructor returned a too small ArrayBuffer");
    }
    if vm.buf(o).detached {
        return vm
            .type_error("Cannot perform ArrayBuffer.prototype.slice on a detached ArrayBuffer");
    }
    let cur = vm.buf(o).data.len();
    if first < cur {
        let end = (first + new_len).min(cur);
        let bytes = vm.buf(o).data[first..end].to_vec();
        vm.buf_mut(n).data[..bytes.len()].copy_from_slice(&bytes);
    }
    Ok(new)
}

fn ab_resize(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_buffer(vm, c, "resize")?;
    let Some(max) = vm.buf(o).max_len else {
        return vm.type_error(
            "Method ArrayBuffer.prototype.resize called on a fixed-length ArrayBuffer",
        );
    };
    let n = to_index(vm, &c.arg(0))?;
    if vm.buf(o).detached {
        return vm.type_error("Cannot resize a detached ArrayBuffer");
    }
    if n > max {
        return vm.throw(
            ErrKind::Range,
            "ArrayBuffer.prototype.resize: Invalid length parameter",
        );
    }
    if n > vm.buf(o).data.len() {
        vm.check_buffer_alloc(n)?;
    }
    vm.buf_mut(o).data.resize(n, 0);
    Ok(Value::Undefined)
}

/// ArrayBufferCopyAndDetach.
fn copy_and_detach(vm: &mut Vm, c: &Call, preserve: bool, name: &str) -> JsResult {
    let o = this_buffer(vm, c, name)?;
    let new_len = if c.arg(0).is_undefined() {
        vm.buf(o).data.len()
    } else {
        to_index(vm, &c.arg(0))?
    };
    if vm.buf(o).detached {
        return vm.type_error(format!(
            "Cannot perform ArrayBuffer.prototype.{name} on a detached ArrayBuffer"
        ));
    }
    let max = if preserve { vm.buf(o).max_len } else { None };
    if let Some(m) = max {
        if new_len > m {
            return vm.throw(ErrKind::Range, "Invalid array buffer length");
        }
    }
    let proto = vm.realm.arraybuffer_proto;
    let nb = vm.new_array_buffer(proto, new_len, max)?;
    let bytes = std::mem::take(&mut vm.buf_mut(o).data);
    let m = bytes.len().min(new_len);
    vm.buf_mut(nb).data[..m].copy_from_slice(&bytes[..m]);
    vm.buf_mut(o).detached = true;
    Ok(Value::Obj(nb))
}

fn ab_transfer(vm: &mut Vm, c: &Call) -> JsResult {
    copy_and_detach(vm, c, true, "transfer")
}

fn ab_transfer_fixed(vm: &mut Vm, c: &Call) -> JsResult {
    copy_and_detach(vm, c, false, "transferToFixedLength")
}

// ---------------------------------------------------------------- DataView

fn dv_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    let Some(nt) = c.new_target else {
        return vm.type_error("Constructor DataView requires 'new'");
    };
    let Some(buf) = vm.is_array_buffer(&c.arg(0)) else {
        return vm.type_error("First argument to DataView constructor must be an ArrayBuffer");
    };
    let offset = to_index(vm, &c.arg(1))?;
    if vm.buf(buf).detached {
        return vm.type_error("Cannot construct a DataView on a detached ArrayBuffer");
    }
    let blen = vm.buf(buf).data.len();
    if offset > blen {
        return vm.throw(
            ErrKind::Range,
            "Start offset is outside the bounds of the buffer",
        );
    }
    let fixed = vm.buf(buf).max_len.is_none();
    let mut view_len = if c.arg(2).is_undefined() {
        if fixed {
            Some(blen - offset)
        } else {
            None
        }
    } else {
        let l = to_index(vm, &c.arg(2))?;
        if offset.checked_add(l).map(|e| e > blen).unwrap_or(true) {
            return vm.throw(ErrKind::Range, "Invalid DataView length");
        }
        Some(l)
    };
    let dflt = vm.realm.dataview_proto;
    let proto = vm.proto_from_ctor(nt, dflt)?;
    if vm.buf(buf).detached {
        return vm.type_error("Cannot construct a DataView on a detached ArrayBuffer");
    }
    let blen = vm.buf(buf).data.len();
    if offset > blen {
        return vm.throw(
            ErrKind::Range,
            "Start offset is outside the bounds of the buffer",
        );
    }
    if !c.arg(2).is_undefined() {
        if let Some(l) = view_len {
            if offset + l > blen {
                return vm.throw(ErrKind::Range, "Invalid DataView length");
            }
        }
    } else if fixed {
        view_len = Some(blen - offset);
    }
    let o = vm.alloc(Object::new(
        Some(proto),
        Kind::DataView(Box::new(DataView {
            buffer: buf,
            byte_offset: offset,
            byte_length: view_len,
        })),
    ));
    Ok(Value::Obj(o))
}

fn this_view(vm: &mut Vm, c: &Call, name: &str) -> Result<DataView, Value> {
    if let Value::Obj(o) = &c.this {
        if let Kind::DataView(d) = &vm.heap.get(*o).kind {
            return Ok(**d);
        }
    }
    let d = vm.describe(&c.this);
    vm.type_error(format!(
        "Method DataView.prototype.{name} called on incompatible receiver {d}"
    ))
}

fn dv_buffer(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Obj(this_view(vm, c, "buffer")?.buffer))
}

fn dv_byte_length(vm: &mut Vm, c: &Call) -> JsResult {
    let d = this_view(vm, c, "byteLength")?;
    Ok(Value::Num(vm.dv_len(&d).unwrap_or(0) as f64))
}

fn dv_byte_offset(vm: &mut Vm, c: &Call) -> JsResult {
    let d = this_view(vm, c, "byteOffset")?;
    Ok(Value::Num(match vm.dv_len(&d) {
        Some(_) => d.byte_offset as f64,
        None => 0.0,
    }))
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

/// The byte index of an access of `size` bytes, checked against the view.
fn view_range(vm: &mut Vm, d: &DataView, index: usize, size: usize) -> Result<usize, Value> {
    let Some(len) = vm.dv_len(d) else {
        return vm.type_error("DataView is detached or out of bounds");
    };
    if index.checked_add(size).map(|e| e > len).unwrap_or(true) {
        return vm.throw(
            ErrKind::Range,
            "Offset is outside the bounds of the DataView",
        );
    }
    Ok(d.byte_offset + index)
}

fn dv_get(vm: &mut Vm, c: &Call) -> JsResult {
    let kind = native_kind(vm, c);
    let d = this_view(vm, c, "get")?;
    let index = to_index(vm, &c.arg(0))?;
    let little = truthy(&c.arg(1));
    let at = view_range(vm, &d, index, kind.size())?;
    let v = kind.read(&vm.buf(d.buffer).data[at..at + kind.size()], little);
    Ok(Value::Num(v))
}

fn dv_set(vm: &mut Vm, c: &Call) -> JsResult {
    let kind = native_kind(vm, c);
    let d = this_view(vm, c, "set")?;
    let index = to_index(vm, &c.arg(0))?;
    let v = vm.to_number(&c.arg(1))?;
    let little = truthy(&c.arg(2));
    let at = view_range(vm, &d, index, kind.size())?;
    let n = kind.size();
    kind.write(&mut vm.buf_mut(d.buffer).data[at..at + n], v, little);
    Ok(Value::Undefined)
}

pub fn install(vm: &mut Vm) {
    let g = vm.global;
    // ArrayBuffer
    let proto = vm.realm.arraybuffer_proto;
    let ctor = vm.make_ctor("ArrayBuffer", 1, ab_ctor, proto);
    vm.realm.arraybuffer_ctor = ctor;
    vm.hidden(g, "ArrayBuffer", Value::Obj(ctor));
    vm.method(ctor, "isView", 1, ab_is_view);
    let sp = vm.sym.species.clone();
    let sg = vm.native("get [Symbol.species]", 0, species);
    vm.heap.get_mut(ctor).props.insert(
        PropKey::Sym(sp),
        Prop {
            slot: Slot::Accessor(Some(sg), None),
            flags: CONFIGURABLE,
        },
    );
    vm.getter(proto, "byteLength", ab_byte_length, None);
    vm.getter(proto, "maxByteLength", ab_max_byte_length, None);
    vm.getter(proto, "resizable", ab_resizable, None);
    vm.getter(proto, "detached", ab_detached, None);
    vm.method(proto, "slice", 2, ab_slice);
    vm.method(proto, "resize", 1, ab_resize);
    vm.method(proto, "transfer", 0, ab_transfer);
    vm.method(proto, "transferToFixedLength", 0, ab_transfer_fixed);
    vm.to_string_tag(proto, "ArrayBuffer");

    // DataView
    let dproto = vm.new_object();
    vm.realm.dataview_proto = dproto;
    let dctor = vm.make_ctor("DataView", 1, dv_ctor, dproto);
    vm.hidden(g, "DataView", Value::Obj(dctor));
    vm.getter(dproto, "buffer", dv_buffer, None);
    vm.getter(dproto, "byteLength", dv_byte_length, None);
    vm.getter(dproto, "byteOffset", dv_byte_offset, None);
    for (i, k) in TaKind::ALL.iter().enumerate() {
        if *k == TaKind::Uint8Clamped {
            continue;
        }
        let base = k.name().trim_end_matches("Array");
        for (prefix, len, f) in [
            ("get", 1, dv_get as crate::vm::NativeFn),
            ("set", 2, dv_set as crate::vm::NativeFn),
        ] {
            let name = format!("{prefix}{base}");
            let m = vm.native_with_data(&name, len, f, Value::Num(i as f64));
            vm.heap.get_mut(dproto).props.insert(
                PropKey::Str(JsStr::new(&name)),
                Prop::data(Value::Obj(m), WC),
            );
        }
    }
    vm.to_string_tag(dproto, "DataView");
}
