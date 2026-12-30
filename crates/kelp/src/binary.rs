//! Binary data: the storage behind ArrayBuffer, typed arrays and
//! DataView, the element conversions, and the integer-indexed exotic
//! behaviour that `props.rs` calls for typed arrays.
//!
//! An ArrayBuffer is a `Vec<u8>` on the GC heap (`Kind::ArrayBuffer`).
//! A typed array (`Kind::TypedArray`) or a DataView (`Kind::DataView`)
//! is a window onto one: the buffer's `ObjRef`, a byte offset and a
//! length (`None` for a view that tracks a resizable buffer). Nothing
//! caches the buffer's size, so resizing and detaching are seen at once.
//! Elements are stored little-endian.

use crate::bigint::BigInt;
use crate::conv::f64_to_int32;
use crate::numfmt;
use crate::object::*;
use crate::value::*;
use crate::vm::{ErrKind, Vm};

/// The largest ArrayBuffer (and `maxByteLength`) a script can ask for:
/// 1 GiB. Past it the constructor throws `RangeError`, never an
/// allocation that aborts the process. The embedder's budget
/// (`Vm::would_exceed`) can lower it.
pub const MAX_BUFFER_LEN: usize = 1 << 30;

#[derive(Debug)]
pub struct Buffer {
    /// The contents; its length is the buffer's `byteLength`.
    pub data: Vec<u8>,
    pub detached: bool,
    /// `Some` for a resizable buffer: its `maxByteLength`.
    pub max_len: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TaKind {
    Int8,
    Uint8,
    Uint8Clamped,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Float16,
    Float32,
    Float64,
    BigInt64,
    BigUint64,
}

impl TaKind {
    pub const ALL: [TaKind; 12] = [
        TaKind::Int8,
        TaKind::Uint8,
        TaKind::Uint8Clamped,
        TaKind::Int16,
        TaKind::Uint16,
        TaKind::Int32,
        TaKind::Uint32,
        TaKind::Float16,
        TaKind::Float32,
        TaKind::Float64,
        TaKind::BigInt64,
        TaKind::BigUint64,
    ];

    /// The content type is BigInt (elements are BigInts, not Numbers).
    pub fn is_bigint(self) -> bool {
        matches!(self, TaKind::BigInt64 | TaKind::BigUint64)
    }

    pub fn size(self) -> usize {
        match self {
            TaKind::Int8 | TaKind::Uint8 | TaKind::Uint8Clamped => 1,
            TaKind::Int16 | TaKind::Uint16 | TaKind::Float16 => 2,
            TaKind::Int32 | TaKind::Uint32 | TaKind::Float32 => 4,
            TaKind::Float64 | TaKind::BigInt64 | TaKind::BigUint64 => 8,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            TaKind::Int8 => "Int8Array",
            TaKind::Uint8 => "Uint8Array",
            TaKind::Uint8Clamped => "Uint8ClampedArray",
            TaKind::Int16 => "Int16Array",
            TaKind::Uint16 => "Uint16Array",
            TaKind::Int32 => "Int32Array",
            TaKind::Uint32 => "Uint32Array",
            TaKind::Float16 => "Float16Array",
            TaKind::Float32 => "Float32Array",
            TaKind::Float64 => "Float64Array",
            TaKind::BigInt64 => "BigInt64Array",
            TaKind::BigUint64 => "BigUint64Array",
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }

    /// Decode one element from `b` (at least `size()` bytes): a Number,
    /// or a BigInt for the BigInt kinds.
    pub fn read(self, b: &[u8], little: bool) -> Value {
        let n = self.size();
        let mut a = [0u8; 8];
        a[..n].copy_from_slice(&b[..n]);
        if !little {
            a[..n].reverse();
        }
        match self {
            TaKind::BigInt64 => Value::from(BigInt::from_i64(i64::from_le_bytes(a))),
            TaKind::BigUint64 => Value::from(BigInt::from_u64(u64::from_le_bytes(a))),
            _ => Value::Num(self.read_num(b, little)),
        }
    }

    /// Decode one element of a Number kind.
    fn read_num(self, b: &[u8], little: bool) -> f64 {
        let n = self.size();
        let mut a = [0u8; 8];
        a[..n].copy_from_slice(&b[..n]);
        if !little {
            a[..n].reverse();
        }
        match self {
            TaKind::Int8 => a[0] as i8 as f64,
            TaKind::Uint8 | TaKind::Uint8Clamped => a[0] as f64,
            TaKind::Int16 => i16::from_le_bytes([a[0], a[1]]) as f64,
            TaKind::Uint16 => u16::from_le_bytes([a[0], a[1]]) as f64,
            TaKind::Int32 => i32::from_le_bytes([a[0], a[1], a[2], a[3]]) as f64,
            TaKind::Uint32 => u32::from_le_bytes([a[0], a[1], a[2], a[3]]) as f64,
            TaKind::Float16 => f16_to_f64(u16::from_le_bytes([a[0], a[1]])),
            TaKind::Float32 => f32::from_le_bytes([a[0], a[1], a[2], a[3]]) as f64,
            TaKind::Float64 => f64::from_le_bytes(a),
            TaKind::BigInt64 | TaKind::BigUint64 => 0.0,
        }
    }

    /// Encode `v` (already a Number, or a BigInt for the BigInt kinds)
    /// into `b`, converting as the element type requires.
    pub fn write(self, b: &mut [u8], v: &Value, little: bool) {
        let mut a = [0u8; 8];
        if let Value::BigInt(x) = v {
            a = x.to_u64_wrapping().to_le_bytes();
        }
        let v = v.as_num().unwrap_or(0.0);
        match self {
            TaKind::BigInt64 | TaKind::BigUint64 => {}
            TaKind::Int8 | TaKind::Uint8 => a[0] = f64_to_int32(v) as u8,
            TaKind::Uint8Clamped => a[0] = clamp_u8(v),
            TaKind::Int16 | TaKind::Uint16 => {
                a[..2].copy_from_slice(&(f64_to_int32(v) as u16).to_le_bytes())
            }
            TaKind::Int32 | TaKind::Uint32 => {
                a[..4].copy_from_slice(&(f64_to_int32(v) as u32).to_le_bytes())
            }
            TaKind::Float16 => a[..2].copy_from_slice(&f64_to_f16_bits(v).to_le_bytes()),
            TaKind::Float32 => a[..4].copy_from_slice(&(v as f32).to_le_bytes()),
            TaKind::Float64 => a = v.to_le_bytes(),
        }
        let n = self.size();
        if !little {
            a[..n].reverse();
        }
        b[..n].copy_from_slice(&a[..n]);
    }
}

/// ToUint8Clamp: round half to even, saturating.
pub fn clamp_u8(v: f64) -> u8 {
    if v.is_nan() || v <= 0.0 {
        return 0;
    }
    if v >= 255.0 {
        return 255;
    }
    round_half_even(v) as u8
}

fn round_half_even(v: f64) -> f64 {
    let f = v.floor();
    let d = v - f;
    if d > 0.5 || (d == 0.5 && f % 2.0 != 0.0) {
        f + 1.0
    } else {
        f
    }
}

/// The nearest binary16 to `x` (ties to even), as bits.
pub fn f64_to_f16_bits(x: f64) -> u16 {
    let sign: u16 = if x.is_sign_negative() { 0x8000 } else { 0 };
    if x.is_nan() {
        return 0x7e00;
    }
    let a = x.abs();
    if a == 0.0 {
        return sign;
    }
    // 65520 is halfway between the largest finite half and 2^16
    if a >= 65520.0 {
        return sign | 0x7c00;
    }
    if a < 6.103515625e-5 {
        // subnormal: a multiple of 2^-24
        let m = round_half_even(a * 16777216.0) as u16;
        return sign | m;
    }
    let e = ((a.to_bits() >> 52) & 0x7ff) as i32 - 1023;
    let mant = a / 2f64.powi(e);
    let m = round_half_even((mant - 1.0) * 1024.0) as u16;
    sign | ((((e + 15) as u16) << 10) + m)
}

pub fn f16_to_f64(h: u16) -> f64 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let e = ((h >> 10) & 0x1f) as i32;
    let f = (h & 0x3ff) as f64;
    sign * match e {
        0 => f * 2f64.powi(-24),
        31 => {
            if f == 0.0 {
                f64::INFINITY
            } else {
                f64::NAN
            }
        }
        _ => (1.0 + f / 1024.0) * 2f64.powi(e - 15),
    }
}

/// `Math.f16round`.
pub fn f16_round(x: f64) -> f64 {
    f16_to_f64(f64_to_f16_bits(x))
}

#[derive(Clone, Copy, Debug)]
pub struct TypedArray {
    pub kind: TaKind,
    pub buffer: ObjRef,
    pub byte_offset: usize,
    /// Element count; `None` when the array tracks a resizable buffer.
    pub length: Option<usize>,
}

#[derive(Clone, Copy, Debug)]
pub struct DataView {
    pub buffer: ObjRef,
    pub byte_offset: usize,
    /// Byte count; `None` when the view tracks a resizable buffer.
    pub byte_length: Option<usize>,
}

/// CanonicalNumericIndexString: the number a property key stands for, if
/// ToString(ToNumber(key)) gives the key back (or the key is "-0").
pub fn canonical_numeric(key: &PropKey) -> Option<f64> {
    let PropKey::Str(s) = key else { return None };
    if let Some(i) = s.as_index() {
        return Some(i as f64);
    }
    let first = *s.units().first()?;
    let c = char::from_u32(first as u32)?;
    if !(c.is_ascii_digit() || c == '-' || c == 'I' || c == 'N') {
        return None;
    }
    let text = s.to_rust();
    if text == "-0" {
        return Some(-0.0);
    }
    let n = numfmt::string_to_number(&text);
    if numfmt::to_js_string(n) == text {
        Some(n)
    } else {
        None
    }
}

/// IsValidIntegerIndex's arithmetic, given the current length.
fn valid_index(len: Option<usize>, n: f64) -> Option<usize> {
    let len = len?;
    if n.fract() != 0.0 || (n == 0.0 && n.is_sign_negative()) || n < 0.0 || n >= len as f64 {
        return None;
    }
    Some(n as usize)
}

impl Vm {
    pub fn buf(&self, b: ObjRef) -> &Buffer {
        match &self.heap.get(b).kind {
            Kind::ArrayBuffer(x) => x,
            _ => unreachable!("kelp: not an ArrayBuffer"),
        }
    }

    pub fn buf_mut(&mut self, b: ObjRef) -> &mut Buffer {
        match &mut self.heap.get_mut(b).kind {
            Kind::ArrayBuffer(x) => x,
            _ => unreachable!("kelp: not an ArrayBuffer"),
        }
    }

    pub fn is_array_buffer(&self, v: &Value) -> Option<ObjRef> {
        match v {
            Value::Obj(o) if matches!(self.heap.get(*o).kind, Kind::ArrayBuffer(_)) => Some(*o),
            _ => None,
        }
    }

    /// The typed array record of an object, if it is one.
    pub fn ta_info(&self, o: ObjRef) -> Option<TypedArray> {
        match &self.heap.get(o).kind {
            Kind::TypedArray(t) => Some(**t),
            _ => None,
        }
    }

    /// The element count of a typed array, or `None` when it is out of
    /// bounds or its buffer is detached.
    pub fn ta_len(&self, t: &TypedArray) -> Option<usize> {
        let b = self.buf(t.buffer);
        if b.detached {
            return None;
        }
        let blen = b.data.len();
        let es = t.kind.size();
        match t.length {
            Some(n) => {
                if t.byte_offset.checked_add(n.checked_mul(es)?)? <= blen {
                    Some(n)
                } else {
                    None
                }
            }
            None => {
                if t.byte_offset <= blen {
                    Some((blen - t.byte_offset) / es)
                } else {
                    None
                }
            }
        }
    }

    /// The byte length of a DataView, or `None` when it is out of bounds
    /// or its buffer is detached.
    pub fn dv_len(&self, d: &DataView) -> Option<usize> {
        let b = self.buf(d.buffer);
        if b.detached {
            return None;
        }
        let blen = b.data.len();
        match d.byte_length {
            Some(n) => {
                if d.byte_offset.checked_add(n)? <= blen {
                    Some(n)
                } else {
                    None
                }
            }
            None => {
                if d.byte_offset <= blen {
                    Some(blen - d.byte_offset)
                } else {
                    None
                }
            }
        }
    }

    /// Element `i` of a typed array (None when `i` isn't a valid index).
    pub fn ta_read(&self, o: ObjRef, i: usize) -> Option<Value> {
        let t = self.ta_info(o)?;
        let len = self.ta_len(&t)?;
        if i >= len {
            return None;
        }
        let es = t.kind.size();
        let at = t.byte_offset + i * es;
        Some(t.kind.read(&self.buf(t.buffer).data[at..at + es], true))
    }

    /// Store `v` (already converted with [`Vm::ta_convert`]) at element
    /// `i` if it is a valid index.
    pub fn ta_write(&mut self, o: ObjRef, i: usize, v: &Value) -> bool {
        let Some(t) = self.ta_info(o) else {
            return false;
        };
        let Some(len) = self.ta_len(&t) else {
            return false;
        };
        if i >= len {
            return false;
        }
        let es = t.kind.size();
        let at = t.byte_offset + i * es;
        t.kind
            .write(&mut self.buf_mut(t.buffer).data[at..at + es], v, true);
        true
    }

    /// `[[Get]]` for a canonical numeric key: the element or undefined.
    pub fn ta_get_numeric(&self, o: ObjRef, n: f64) -> Value {
        let Some(t) = self.ta_info(o) else {
            return Value::Undefined;
        };
        match valid_index(self.ta_len(&t), n) {
            Some(i) => self.ta_read(o, i).unwrap_or(Value::Undefined),
            None => Value::Undefined,
        }
    }

    /// IsValidIntegerIndex.
    pub fn ta_is_valid(&self, o: ObjRef, n: f64) -> bool {
        match self.ta_info(o) {
            Some(t) => valid_index(self.ta_len(&t), n).is_some(),
            None => false,
        }
    }

    /// TypedArraySetElement: convert, then store if the index is valid
    /// (the conversion may run script that detaches or shrinks the buffer).
    pub fn ta_set_numeric(&mut self, o: ObjRef, n: f64, v: &Value) -> Result<(), Value> {
        let Some(kind) = self.ta_info(o).map(|t| t.kind) else {
            return Ok(());
        };
        let x = self.ta_convert(kind, v)?;
        if let Some(t) = self.ta_info(o) {
            if let Some(i) = valid_index(self.ta_len(&t), n) {
                self.ta_write(o, i, &x);
            }
        }
        Ok(())
    }

    /// The conversion before a store into an element of `kind`: ToBigInt
    /// for the BigInt kinds, ToNumber for the others.
    pub fn ta_convert(&mut self, kind: TaKind, v: &Value) -> Result<Value, Value> {
        if kind.is_bigint() {
            Ok(Value::BigInt(self.to_bigint(v)?))
        } else {
            match v {
                Value::Num(_) => Ok(v.clone()),
                _ => Ok(Value::Num(self.to_number(v)?)),
            }
        }
    }

    /// `ta[i]` for a plain index (the interpreter's fast path).
    #[inline]
    pub fn ta_fast_get(&self, o: ObjRef, i: usize) -> Option<Value> {
        if let Kind::TypedArray(_) = &self.heap.get(o).kind {
            return Some(self.ta_read(o, i).unwrap_or(Value::Undefined));
        }
        None
    }

    /// The length an array iterator sees: a typed array that has gone
    /// out of bounds is a TypeError, not an empty array.
    pub fn iter_length(&mut self, v: &Value) -> Result<usize, Value> {
        if let Value::Obj(o) = v {
            if let Some(t) = self.ta_info(*o) {
                return match self.ta_len(&t) {
                    Some(n) => Ok(n),
                    None => self.type_error("Cannot perform %ArrayIteratorPrototype%.next on a detached or out-of-bounds typed array"),
                };
            }
        }
        self.length_of(v)
    }

    /// Fail unless `n` bytes may be allocated as one buffer.
    pub fn check_buffer_alloc(&mut self, n: usize) -> Result<(), Value> {
        if n > MAX_BUFFER_LEN || self.would_exceed.map(|f| f(n)).unwrap_or(false) {
            return self.throw(ErrKind::Range, "Array buffer allocation failed");
        }
        Ok(())
    }

    /// A new zeroed ArrayBuffer with prototype `proto`.
    pub fn new_array_buffer(
        &mut self,
        proto: ObjRef,
        len: usize,
        max_len: Option<usize>,
    ) -> Result<ObjRef, Value> {
        self.check_buffer_alloc(max_len.unwrap_or(len).max(len))?;
        let data = vec![0u8; len];
        Ok(self.alloc(Object::new(
            Some(proto),
            Kind::ArrayBuffer(Box::new(Buffer {
                data,
                detached: false,
                max_len,
            })),
        )))
    }

    /// A new %ArrayBuffer% holding `bytes`.
    pub fn new_array_buffer_from(&mut self, bytes: Vec<u8>) -> Result<ObjRef, Value> {
        self.check_buffer_alloc(bytes.len())?;
        let proto = self.realm.arraybuffer_proto;
        Ok(self.alloc(Object::new(
            Some(proto),
            Kind::ArrayBuffer(Box::new(Buffer {
                data: bytes,
                detached: false,
                max_len: None,
            })),
        )))
    }

    /// DetachArrayBuffer (`$262.detachArrayBuffer`). False if `v` isn't a
    /// buffer.
    pub fn detach_array_buffer(&mut self, v: &Value) -> bool {
        match self.is_array_buffer(v) {
            Some(b) => {
                let bf = self.buf_mut(b);
                bf.data = Vec::new();
                bf.detached = true;
                true
            }
            None => false,
        }
    }

    /// The bytes of an ArrayBuffer, typed array or DataView (a view out
    /// of bounds has none); `None` for any other value. For hosts that
    /// take a BufferSource.
    pub fn buffer_source_bytes(&self, v: &Value) -> Option<Vec<u8>> {
        let Value::Obj(o) = v else { return None };
        match &self.heap.get(*o).kind {
            Kind::ArrayBuffer(b) => Some(b.data.clone()),
            // (`get`: the offset of a view out of bounds is out of bounds)
            Kind::TypedArray(t) => {
                let n = self.ta_len(t).unwrap_or(0) * t.kind.size();
                let data = &self.buf(t.buffer).data;
                Some(
                    data.get(t.byte_offset..t.byte_offset + n)
                        .unwrap_or_default()
                        .to_vec(),
                )
            }
            Kind::DataView(d) => {
                let n = self.dv_len(d).unwrap_or(0);
                let data = &self.buf(d.buffer).data;
                Some(
                    data.get(d.byte_offset..d.byte_offset + n)
                        .unwrap_or_default()
                        .to_vec(),
                )
            }
            _ => None,
        }
    }

    /// A new `Uint8Array` over a fresh %ArrayBuffer% holding `bytes`.
    pub fn new_uint8_array(&mut self, bytes: Vec<u8>) -> Result<ObjRef, Value> {
        let n = bytes.len();
        let buf = self.new_array_buffer_from(bytes)?;
        let proto = self.ta_proto(TaKind::Uint8);
        Ok(self.new_typed_array(TaKind::Uint8, proto, buf, 0, Some(n)))
    }

    /// A new typed array of `kind` over `buffer`.
    pub fn new_typed_array(
        &mut self,
        kind: TaKind,
        proto: ObjRef,
        buffer: ObjRef,
        byte_offset: usize,
        length: Option<usize>,
    ) -> ObjRef {
        self.alloc(Object::new(
            Some(proto),
            Kind::TypedArray(Box::new(TypedArray {
                kind,
                buffer,
                byte_offset,
                length,
            })),
        ))
    }

    /// The default constructor of a typed array kind.
    pub fn ta_ctor(&self, k: TaKind) -> ObjRef {
        let r = &self.realm;
        match k {
            TaKind::Int8 => r.ta_int8,
            TaKind::Uint8 => r.ta_uint8,
            TaKind::Uint8Clamped => r.ta_uint8c,
            TaKind::Int16 => r.ta_int16,
            TaKind::Uint16 => r.ta_uint16,
            TaKind::Int32 => r.ta_int32,
            TaKind::Uint32 => r.ta_uint32,
            TaKind::Float16 => r.ta_float16,
            TaKind::Float32 => r.ta_float32,
            TaKind::Float64 => r.ta_float64,
            TaKind::BigInt64 => r.ta_bigint64,
            TaKind::BigUint64 => r.ta_biguint64,
        }
    }

    /// The `prototype` of a typed array kind's constructor.
    pub fn ta_proto(&self, k: TaKind) -> ObjRef {
        let c = self.ta_ctor(k);
        match self.heap.get(c).props.get(&self.names.prototype) {
            Some(crate::props_map::PropRef {
                slot: Slot::Data(Value::Obj(p)),
                ..
            }) => *p,
            _ => self.realm.typedarray_proto,
        }
    }
}
