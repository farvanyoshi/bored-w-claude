//! `Uint8Array` base64 and hex: `fromBase64`, `fromHex`, `toBase64`, `toHex`,
//! `setFromBase64`, `setFromHex` (the `uint8array-base64` proposal).

use crate::binary::TaKind;
use crate::value::*;
use crate::vm::{truthy, Call, ErrKind, JsResult, Vm};

const STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

#[derive(Clone, Copy, PartialEq)]
enum Last {
    Loose,
    Strict,
    Stop,
}

/// What a decoder produced: the bytes, the units read, and whether it hit a
/// syntax error (the bytes before the error are still valid).
struct Decoded {
    bytes: Vec<u8>,
    read: usize,
    err: bool,
}

fn is_ws(u: u16) -> bool {
    matches!(u, 0x09 | 0x0a | 0x0c | 0x0d | 0x20)
}

fn skip_ws(s: &[u16], mut i: usize) -> usize {
    while i < s.len() && is_ws(s[i]) {
        i += 1;
    }
    i
}

/// Decode a 2 or 3 character chunk (the final, unpadded group).
fn decode_partial(chunk: &[u8], strict: bool, out: &mut Vec<u8>) -> bool {
    let n = chunk.len();
    let v = chunk.iter().fold(0u32, |a, &c| a << 6 | c as u32) << (6 * (4 - n));
    if strict && v & ((1 << (8 * (4 - n))) - 1) != 0 {
        return false;
    }
    out.extend_from_slice(&v.to_be_bytes()[1..n]);
    true
}

fn from_base64(s: &[u16], url: bool, last: Last, max: usize) -> Decoded {
    let mut d = Decoded {
        bytes: Vec::new(),
        read: 0,
        err: false,
    };
    if max == 0 {
        return d;
    }
    let table = if url { URL } else { STD };
    let mut chunk: Vec<u8> = Vec::with_capacity(4);
    let mut i = 0;
    let fail = |mut d: Decoded| {
        d.err = true;
        d
    };
    loop {
        i = skip_ws(s, i);
        if i == s.len() {
            if !chunk.is_empty() {
                if last == Last::Stop {
                    return d;
                }
                if last == Last::Strict || chunk.len() == 1 {
                    return fail(d);
                }
                decode_partial(&chunk, false, &mut d.bytes);
            }
            d.read = s.len();
            return d;
        }
        let u = s[i];
        i += 1;
        if u == b'=' as u16 {
            if chunk.len() < 2 {
                return fail(d);
            }
            i = skip_ws(s, i);
            if chunk.len() == 2 {
                if i == s.len() {
                    if last == Last::Stop {
                        return d;
                    }
                    return fail(d);
                }
                if s[i] == b'=' as u16 {
                    i = skip_ws(s, i + 1);
                }
            }
            if i < s.len() || !decode_partial(&chunk, last == Last::Strict, &mut d.bytes) {
                return fail(d);
            }
            d.read = s.len();
            return d;
        }
        let Some(v) = (u < 128)
            .then(|| table.iter().position(|&c| c as u16 == u))
            .flatten()
        else {
            return fail(d);
        };
        let remaining = max - d.bytes.len();
        if (remaining == 1 && chunk.len() == 2) || (remaining == 2 && chunk.len() == 3) {
            return d;
        }
        chunk.push(v as u8);
        if chunk.len() == 4 {
            let n = chunk.iter().fold(0u32, |a, &c| a << 6 | c as u32);
            d.bytes.extend_from_slice(&n.to_be_bytes()[1..]);
            chunk.clear();
            d.read = i;
            if d.bytes.len() == max {
                return d;
            }
        }
    }
}

fn from_hex(s: &[u16], max: usize) -> Decoded {
    let mut d = Decoded {
        bytes: Vec::new(),
        read: 0,
        err: false,
    };
    if s.len() % 2 == 1 {
        d.err = true;
        return d;
    }
    let hex = |u: u16| char::from_u32(u as u32).and_then(|c| c.to_digit(16));
    for pair in s.chunks(2) {
        if d.bytes.len() == max {
            break;
        }
        let (Some(a), Some(b)) = (hex(pair[0]), hex(pair[1])) else {
            d.err = true;
            break;
        };
        d.bytes.push((a << 4 | b) as u8);
        d.read += 2;
    }
    d
}

// ------------------------------------------------------------ arguments

/// The string argument (a String value, never coerced).
fn string_arg(vm: &mut Vm, v: &Value) -> Result<JsStr, Value> {
    match v {
        Value::Str(s) => Ok(s.clone()),
        _ => vm.type_error("argument must be a string"),
    }
}

/// GetOptionsObject.
fn options_arg(vm: &mut Vm, v: &Value) -> Result<Option<Value>, Value> {
    match v {
        Value::Undefined => Ok(None),
        Value::Obj(_) => Ok(Some(v.clone())),
        _ => vm.type_error("options must be an object"),
    }
}

/// An option that must be undefined or one of `allowed`; its index.
fn choice(vm: &mut Vm, opts: &Option<Value>, name: &str, allowed: &[&str]) -> Result<usize, Value> {
    let Some(o) = opts else { return Ok(0) };
    match vm.get(o, &PropKey::from(name))? {
        Value::Undefined => Ok(0),
        Value::Str(s) => match allowed.iter().position(|a| s.to_rust() == *a) {
            Some(i) => Ok(i),
            None => vm.type_error(format!("invalid {name} option")),
        },
        _ => vm.type_error(format!("{name} option must be a string")),
    }
}

fn decode_options(vm: &mut Vm, c: &Call, at: usize) -> Result<(bool, Last), Value> {
    let opts = options_arg(vm, &c.arg(at))?;
    let url = choice(vm, &opts, "alphabet", &["base64", "base64url"])? == 1;
    let last = match choice(
        vm,
        &opts,
        "lastChunkHandling",
        &["loose", "strict", "stop-before-partial"],
    )? {
        0 => Last::Loose,
        1 => Last::Strict,
        _ => Last::Stop,
    };
    Ok((url, last))
}

/// `this` as a Uint8Array (not Uint8Clamped).
fn this_u8(vm: &mut Vm, c: &Call) -> Result<ObjRef, Value> {
    if let Value::Obj(o) = &c.this {
        if matches!(vm.ta_info(*o), Some(t) if t.kind == TaKind::Uint8) {
            return Ok(*o);
        }
    }
    vm.type_error("this is not a Uint8Array")
}

/// The current length of a Uint8Array, or a TypeError when detached/out of bounds.
fn live_len(vm: &mut Vm, o: ObjRef) -> Result<usize, Value> {
    let t = vm.ta_info(o).expect("typed array");
    match vm.ta_len(&t) {
        Some(n) => Ok(n),
        None => vm
            .type_error("Cannot perform this operation on a detached or out-of-bounds typed array"),
    }
}

fn syntax(vm: &mut Vm) -> JsResult {
    vm.throw(ErrKind::Syntax, "invalid base64 or hex input")
}

// ------------------------------------------------------------ natives

fn static_from_base64(vm: &mut Vm, c: &Call) -> JsResult {
    let s = string_arg(vm, &c.arg(0))?;
    let (url, last) = decode_options(vm, c, 1)?;
    let d = from_base64(s.units(), url, last, usize::MAX);
    if d.err {
        return syntax(vm);
    }
    Ok(Value::Obj(vm.new_uint8_array(d.bytes)?))
}

fn static_from_hex(vm: &mut Vm, c: &Call) -> JsResult {
    let s = string_arg(vm, &c.arg(0))?;
    let d = from_hex(s.units(), usize::MAX);
    if d.err {
        return syntax(vm);
    }
    Ok(Value::Obj(vm.new_uint8_array(d.bytes)?))
}

/// Write `d.bytes` into `o` and answer `{ read, written }` (or throw).
fn store(vm: &mut Vm, o: ObjRef, d: Decoded) -> JsResult {
    let t = vm.ta_info(o).expect("typed array");
    let start = t.byte_offset;
    let n = d.bytes.len();
    vm.buf_mut(t.buffer).data[start..start + n].copy_from_slice(&d.bytes);
    if d.err {
        return syntax(vm);
    }
    let r = vm.new_object();
    vm.define_data(r, "read".into(), Value::Num(d.read as f64));
    vm.define_data(r, "written".into(), Value::Num(n as f64));
    Ok(Value::Obj(r))
}

fn set_from_base64(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_u8(vm, c)?;
    let s = string_arg(vm, &c.arg(0))?;
    let (url, last) = decode_options(vm, c, 1)?;
    let len = live_len(vm, o)?;
    let d = from_base64(s.units(), url, last, len);
    store(vm, o, d)
}

fn set_from_hex(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_u8(vm, c)?;
    let s = string_arg(vm, &c.arg(0))?;
    let len = live_len(vm, o)?;
    let d = from_hex(s.units(), len);
    store(vm, o, d)
}

/// The bytes of a validated Uint8Array.
fn bytes_of(vm: &mut Vm, o: ObjRef) -> Result<Vec<u8>, Value> {
    let n = live_len(vm, o)?;
    let t = vm.ta_info(o).expect("typed array");
    Ok(vm.buf(t.buffer).data[t.byte_offset..t.byte_offset + n].to_vec())
}

fn check_len(vm: &mut Vm, n: usize) -> Result<(), Value> {
    if n > MAX_STRING_LEN {
        return vm.throw(ErrKind::Range, "Invalid string length");
    }
    Ok(())
}

fn to_base64(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_u8(vm, c)?;
    let opts = options_arg(vm, &c.arg(0))?;
    let url = choice(vm, &opts, "alphabet", &["base64", "base64url"])? == 1;
    let omit = match &opts {
        Some(v) => truthy(&vm.get(v, &PropKey::from("omitPadding"))?),
        None => false,
    };
    let bytes = bytes_of(vm, o)?;
    check_len(vm, bytes.len() / 3 * 4 + 4)?;
    let table = if url { URL } else { STD };
    let mut out = String::with_capacity(bytes.len() / 3 * 4 + 4);
    for ch in bytes.chunks(3) {
        let n = (ch[0] as u32) << 16
            | (*ch.get(1).unwrap_or(&0) as u32) << 8
            | *ch.get(2).unwrap_or(&0) as u32;
        for k in 0..=ch.len() {
            out.push(table[(n >> (18 - 6 * k) & 63) as usize] as char);
        }
        if !omit {
            for _ in ch.len()..3 {
                out.push('=');
            }
        }
    }
    Ok(Value::str(&out))
}

fn to_hex(vm: &mut Vm, c: &Call) -> JsResult {
    let o = this_u8(vm, c)?;
    let bytes = bytes_of(vm, o)?;
    check_len(vm, bytes.len() * 2)?;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    Ok(Value::str(&out))
}

pub fn install(vm: &mut Vm) {
    let ctor = vm.realm.ta_uint8;
    let proto = vm.ta_proto(TaKind::Uint8);
    vm.method(ctor, "fromBase64", 1, static_from_base64);
    vm.method(ctor, "fromHex", 1, static_from_hex);
    vm.method(proto, "setFromBase64", 1, set_from_base64);
    vm.method(proto, "setFromHex", 1, set_from_hex);
    vm.method(proto, "toBase64", 0, to_base64);
    vm.method(proto, "toHex", 0, to_hex);
}
