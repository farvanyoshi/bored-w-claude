//! JSON.parse and JSON.stringify.

use crate::object::*;
use crate::value::*;
use crate::vm::{Call, ErrKind, JsResult, Vm};

struct P<'a> {
    s: &'a [u16],
    i: usize,
}

impl<'a> P<'a> {
    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], 0x20 | 0x09 | 0x0A | 0x0D) {
            self.i += 1;
        }
    }
    fn peek(&self) -> Option<u16> {
        self.s.get(self.i).copied()
    }
}

fn syntax(vm: &mut Vm, p: &P) -> Value {
    let what = match p.peek() {
        None => "Unexpected end of JSON input".to_string(),
        Some(c) => format!(
            "Unexpected token '{}', JSON at position {}",
            char::from_u32(c as u32).unwrap_or('?'),
            p.i
        ),
    };
    vm.error(ErrKind::Syntax, what)
}

fn parse_value(vm: &mut Vm, p: &mut P, depth: u32) -> Result<Value, Value> {
    if depth > 5000 {
        return vm.throw(ErrKind::Range, "JSON nesting too deep");
    }
    p.ws();
    match p.peek() {
        Some(0x7B) => {
            p.i += 1;
            let o = vm.new_object();
            p.ws();
            if p.peek() == Some(0x7D) {
                p.i += 1;
                return Ok(Value::Obj(o));
            }
            loop {
                p.ws();
                if p.peek() != Some(0x22) {
                    return Err(syntax(vm, p));
                }
                let k = parse_string(vm, p)?;
                p.ws();
                if p.peek() != Some(0x3A) {
                    return Err(syntax(vm, p));
                }
                p.i += 1;
                let v = parse_value(vm, p, depth + 1)?;
                vm.define_data(o, PropKey::Str(k), v);
                p.ws();
                match p.peek() {
                    Some(0x2C) => p.i += 1,
                    Some(0x7D) => {
                        p.i += 1;
                        return Ok(Value::Obj(o));
                    }
                    _ => return Err(syntax(vm, p)),
                }
            }
        }
        Some(0x5B) => {
            p.i += 1;
            let mut items = Vec::new();
            p.ws();
            if p.peek() == Some(0x5D) {
                p.i += 1;
                return Ok(Value::Obj(vm.new_array(items)));
            }
            loop {
                items.push(parse_value(vm, p, depth + 1)?);
                p.ws();
                match p.peek() {
                    Some(0x2C) => p.i += 1,
                    Some(0x5D) => {
                        p.i += 1;
                        return Ok(Value::Obj(vm.new_array(items)));
                    }
                    _ => return Err(syntax(vm, p)),
                }
            }
        }
        Some(0x22) => Ok(Value::Str(parse_string(vm, p)?)),
        Some(c) if c == b'-' as u16 || (b'0' as u16..=b'9' as u16).contains(&c) => {
            let start = p.i;
            if p.peek() == Some(b'-' as u16) {
                p.i += 1;
            }
            let digits = |p: &mut P| {
                let s = p.i;
                while p
                    .peek()
                    .map(|c| (b'0' as u16..=b'9' as u16).contains(&c))
                    .unwrap_or(false)
                {
                    p.i += 1;
                }
                p.i - s
            };
            if p.peek() == Some(b'0' as u16) {
                p.i += 1;
            } else if digits(p) == 0 {
                return Err(syntax(vm, p));
            }
            if p.peek() == Some(b'.' as u16) {
                p.i += 1;
                if digits(p) == 0 {
                    return Err(syntax(vm, p));
                }
            }
            if matches!(p.peek(), Some(0x65) | Some(0x45)) {
                p.i += 1;
                if matches!(p.peek(), Some(0x2B) | Some(0x2D)) {
                    p.i += 1;
                }
                if digits(p) == 0 {
                    return Err(syntax(vm, p));
                }
            }
            let txt = String::from_utf16_lossy(&p.s[start..p.i]);
            Ok(Value::Num(txt.parse::<f64>().unwrap_or(f64::NAN)))
        }
        Some(0x74) if p.s[p.i..].starts_with(&[0x74, 0x72, 0x75, 0x65]) => {
            p.i += 4;
            Ok(Value::Bool(true))
        }
        Some(0x66) if p.s[p.i..].starts_with(&[0x66, 0x61, 0x6C, 0x73, 0x65]) => {
            p.i += 5;
            Ok(Value::Bool(false))
        }
        Some(0x6E) if p.s[p.i..].starts_with(&[0x6E, 0x75, 0x6C, 0x6C]) => {
            p.i += 4;
            Ok(Value::Null)
        }
        _ => Err(syntax(vm, p)),
    }
}

fn parse_string(vm: &mut Vm, p: &mut P) -> Result<JsStr, Value> {
    p.i += 1;
    let mut out = Vec::new();
    loop {
        let Some(c) = p.peek() else {
            return Err(syntax(vm, p));
        };
        p.i += 1;
        match c {
            0x22 => return Ok(JsStr::from_units(out)),
            0x5C => {
                let Some(e) = p.peek() else {
                    return Err(syntax(vm, p));
                };
                p.i += 1;
                match e {
                    0x22 | 0x5C | 0x2F => out.push(e),
                    0x62 => out.push(8),
                    0x66 => out.push(12),
                    0x6E => out.push(10),
                    0x72 => out.push(13),
                    0x74 => out.push(9),
                    0x75 => {
                        let mut v = 0u32;
                        for _ in 0..4 {
                            let d = p
                                .peek()
                                .and_then(|c| char::from_u32(c as u32))
                                .and_then(|c| c.to_digit(16));
                            match d {
                                Some(d) => {
                                    v = v * 16 + d;
                                    p.i += 1;
                                }
                                None => return Err(syntax(vm, p)),
                            }
                        }
                        out.push(v as u16);
                    }
                    _ => {
                        p.i -= 1;
                        return Err(syntax(vm, p));
                    }
                }
            }
            c if c < 0x20 => {
                p.i -= 1;
                return Err(syntax(vm, p));
            }
            c => out.push(c),
        }
    }
}

/// EnumerableOwnProperties(o, key): own string keys that are enumerable.
fn enumerable_string_keys(vm: &mut Vm, o: ObjRef) -> Result<Vec<PropKey>, Value> {
    if let Some(props) = vm.plain_props(o) {
        return Ok(props
            .iter()
            .filter(|(_, p)| p.enumerable())
            .map(|(k, _)| k.clone())
            .collect());
    }
    let mut out = Vec::new();
    for k in vm.own_keys(o)? {
        if matches!(k, PropKey::Str(_))
            && vm.get_own_checked(o, &k)?.is_some_and(|p| p.enumerable())
        {
            out.push(k);
        }
    }
    Ok(out)
}

fn internalize(vm: &mut Vm, holder: ObjRef, key: PropKey, reviver: &Value) -> JsResult {
    let val = vm.get_prop(holder, &key, &Value::Obj(holder))?;
    if let Value::Obj(o) = val {
        let keys: Vec<PropKey> = if vm.is_array(&val)? {
            let n = vm.length_of(&val)?;
            (0..n as u32).map(PropKey::index).collect()
        } else {
            enumerable_string_keys(vm, o)?
        };
        for k in keys {
            let nv = internalize(vm, o, k.clone(), reviver)?;
            if nv.is_undefined() {
                vm.delete_prop(o, &k)?;
            } else {
                let unchanged = {
                    let obj = vm.heap.get(o);
                    match &obj.kind {
                        Kind::Ordinary if !obj.lazy => obj.props.get(&k).is_some_and(|p| {
                            p.flags == WEC
                                && matches!(&p.slot, Slot::Data(cur) if cur.same_value(&nv))
                        }),
                        Kind::Array(el) if obj.elem_flags == WEC => k
                            .as_index()
                            .and_then(|i| el.get(i as usize))
                            .is_some_and(|cur| {
                                !matches!(cur, Value::Empty)
                                    && cur.same_value(&nv)
                                    && !obj.props.contains(&k)
                            }),
                        _ => false,
                    }
                };
                if !unchanged {
                    vm.create_data_property(o, k, nv)?;
                }
            }
        }
    }
    vm.call(reviver, Value::Obj(holder), &[key.to_value(), val])
}

fn parse(vm: &mut Vm, c: &Call) -> JsResult {
    let text = vm.to_string(&c.arg(0))?;
    let mut p = P {
        s: text.units(),
        i: 0,
    };
    let v = parse_value(vm, &mut p, 0)?;
    p.ws();
    if p.i != p.s.len() {
        return Err(syntax(vm, &p));
    }
    let reviver = c.arg(1);
    if vm.is_callable(&reviver) {
        let root = vm.new_object();
        vm.define_data(root, PropKey::Str(JsStr::empty()), v);
        return internalize(vm, root, PropKey::Str(JsStr::empty()), &reviver);
    }
    Ok(v)
}

pub fn quote(s: &JsStr, out: &mut Vec<u16>) {
    out.push(0x22);
    let u = s.units();
    let mut i = 0;
    while i < u.len() {
        let c = u[i];
        match c {
            0x22 => out.extend_from_slice(&[0x5C, 0x22]),
            0x5C => out.extend_from_slice(&[0x5C, 0x5C]),
            0x08 => out.extend_from_slice(&[0x5C, b'b' as u16]),
            0x0C => out.extend_from_slice(&[0x5C, b'f' as u16]),
            0x0A => out.extend_from_slice(&[0x5C, b'n' as u16]),
            0x0D => out.extend_from_slice(&[0x5C, b'r' as u16]),
            0x09 => out.extend_from_slice(&[0x5C, b't' as u16]),
            c if c < 0x20 => out.extend(format!("\\u{c:04x}").encode_utf16()),
            0xD800..=0xDBFF if i + 1 < u.len() && (0xDC00..0xE000).contains(&u[i + 1]) => {
                out.push(c);
                out.push(u[i + 1]);
                i += 1;
            }
            0xD800..=0xDFFF => out.extend(format!("\\u{c:04x}").encode_utf16()),
            c => out.push(c),
        }
        i += 1;
    }
    out.push(0x22);
}

/// Length of `quote(s)`, in code units.
fn quoted_len(u: &[u16]) -> usize {
    let mut n = 2usize;
    let mut i = 0;
    while i < u.len() {
        n += match u[i] {
            0x22 | 0x5C | 0x08 | 0x0C | 0x0A | 0x0D | 0x09 => 2,
            c if c < 0x20 => 6,
            0xD800..=0xDBFF if i + 1 < u.len() && (0xDC00..0xE000).contains(&u[i + 1]) => {
                i += 1;
                2
            }
            0xD800..=0xDFFF => 6,
            _ => 1,
        };
        i += 1;
    }
    n
}

/// [`quote`] within the string length limit, checked before writing: from
/// the string's length alone when that settles it (each unit takes 1 to 6),
/// otherwise by counting its escapes.
fn quote_within(vm: &mut Vm, s: &JsStr, out: &mut Vec<u16>) -> Result<(), Value> {
    let room = vm.max_string_len.saturating_sub(out.len());
    if s.len().saturating_add(2) > room
        || (s.len().saturating_mul(6).saturating_add(2) > room && quoted_len(s.units()) > room)
    {
        return vm.throw(ErrKind::Range, "Invalid string length");
    }
    quote(s, out);
    Ok(())
}

struct Ser {
    replacer: Option<Value>,
    keys: Option<Vec<PropKey>>,
    gap: Vec<u16>,
    indent: Vec<u16>,
    stack: Vec<ObjRef>,
}

const NULL_U16: [u16; 4] = [0x6e, 0x75, 0x6c, 0x6c];
const TRUE_U16: [u16; 4] = [0x74, 0x72, 0x75, 0x65];
const FALSE_U16: [u16; 5] = [0x66, 0x61, 0x6c, 0x73, 0x65];

fn push_i32(out: &mut Vec<u16>, n: i32) {
    if n == 0 {
        out.push(0x30);
        return;
    }
    let mut v = if n < 0 {
        out.push(0x2d);
        (n as i64).unsigned_abs()
    } else {
        n as u64
    };
    let mut buf = [0u16; 11];
    let mut i = buf.len();
    while v > 0 {
        i -= 1;
        buf[i] = 0x30 + (v % 10) as u16;
        v /= 10;
    }
    out.extend_from_slice(&buf[i..]);
}

fn serialize(
    vm: &mut Vm,
    st: &mut Ser,
    holder: ObjRef,
    key: PropKey,
    out: &mut Vec<u16>,
) -> Result<bool, Value> {
    if !crate::stack::ok() {
        return vm.throw(ErrKind::Range, crate::stack::MESSAGE);
    }
    // what was written since the last check (brackets, indentation) counts
    vm.check_string_len(out.len())?;
    vm.tick()?;
    let mut v = vm.get_prop(holder, &key, &Value::Obj(holder))?;
    if let Value::Obj(_) | Value::BigInt(_) = v {
        let tj = vm.names.to_json.clone();
        let f = vm.get(&v, &tj)?;
        if vm.is_callable(&f) {
            v = vm.call(&f, v.clone(), &[key.to_value()])?;
        }
    }
    if let Some(r) = &st.replacer {
        let r = r.clone();
        v = vm.call(&r, Value::Obj(holder), &[key.to_value(), v])?;
    }
    if let Value::Obj(o) = &v {
        match &vm.heap.get(*o).kind {
            Kind::Number(_) => v = Value::Num(vm.to_number(&v)?),
            Kind::String(_) => v = Value::Str(vm.to_string(&v)?),
            Kind::Boolean(b) => v = Value::Bool(*b),
            Kind::BigInt(b) => v = Value::BigInt(b.clone()),
            _ => {}
        }
    }
    if let Value::BigInt(_) = v {
        return vm.type_error("Do not know how to serialize a BigInt");
    }
    match &v {
        Value::Null => out.extend_from_slice(&NULL_U16),
        Value::Bool(b) => out.extend_from_slice(if *b { &TRUE_U16[..] } else { &FALSE_U16[..] }),
        Value::Str(s) => quote_within(vm, s, out)?,
        Value::Num(n) => {
            if n.is_finite() {
                if n.fract() == 0.0 && *n >= i32::MIN as f64 && *n <= i32::MAX as f64 {
                    push_i32(out, *n as i32);
                } else {
                    out.extend(crate::numfmt::to_js_string(*n).encode_utf16());
                }
            } else {
                out.extend_from_slice(&NULL_U16);
            }
        }
        Value::Obj(o) if !vm.is_callable(&v) => {
            let o = *o;
            if st.stack.contains(&o) {
                return vm.type_error("Converting circular structure to JSON");
            }
            st.stack.push(o);
            let prev_indent = st.indent.len();
            if !st.gap.is_empty() {
                let g = st.gap.len();
                st.indent.reserve(g);
                for i in 0..g {
                    let u = st.gap[i];
                    st.indent.push(u);
                }
            }
            let is_arr = vm.is_array(&v)?;
            let r = if is_arr {
                ser_array(vm, st, o, out)
            } else {
                ser_object(vm, st, o, out)
            };
            st.indent.truncate(prev_indent);
            st.stack.pop();
            r?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn newline_indent(st: &Ser, out: &mut Vec<u16>) {
    if !st.gap.is_empty() {
        out.push(10);
        out.extend_from_slice(&st.indent);
    }
}

fn ser_object(vm: &mut Vm, st: &mut Ser, o: ObjRef, out: &mut Vec<u16>) -> Result<(), Value> {
    let keys = match &st.keys {
        Some(k) => k.clone(),
        None => enumerable_string_keys(vm, o)?,
    };
    out.push(0x7B);
    let mut first = true;
    for k in keys {
        let mark = out.len();
        if !first {
            out.push(0x2C);
        }
        newline_indent(st, out);
        if let PropKey::Str(s) = &k {
            quote_within(vm, s, out)?;
        }
        out.push(0x3A);
        if !st.gap.is_empty() {
            out.push(0x20);
        }
        if serialize(vm, st, o, k, out)? {
            first = false;
        } else {
            out.truncate(mark);
        }
    }
    if !first && !st.gap.is_empty() {
        out.push(10);
        let n = st.indent.len() - st.gap.len().min(st.indent.len());
        out.extend_from_slice(&st.indent[..n]);
    }
    out.push(0x7D);
    Ok(())
}

fn ser_array(vm: &mut Vm, st: &mut Ser, o: ObjRef, out: &mut Vec<u16>) -> Result<(), Value> {
    let n = vm.length_of(&Value::Obj(o))?;
    out.push(0x5B);
    for i in 0..n {
        if i > 0 {
            out.push(0x2C);
        }
        newline_indent(st, out);
        if !serialize(vm, st, o, PropKey::index(i as u32), out)? {
            out.extend_from_slice(&NULL_U16);
        }
    }
    if n > 0 && !st.gap.is_empty() {
        out.push(10);
        let k = st.indent.len() - st.gap.len().min(st.indent.len());
        out.extend_from_slice(&st.indent[..k]);
    }
    out.push(0x5D);
    Ok(())
}

pub fn stringify_value(vm: &mut Vm, value: Value, replacer: Value, space: Value) -> JsResult {
    let mut st = Ser {
        replacer: None,
        keys: None,
        gap: Vec::new(),
        indent: Vec::new(),
        stack: Vec::new(),
    };
    if vm.is_callable(&replacer) {
        st.replacer = Some(replacer);
    } else if vm.is_array(&replacer)? {
        let n = vm.length_of(&replacer)?;
        let mut items = Vec::new();
        for i in 0..n {
            vm.tick()?;
            items.push(vm.get_elem(&replacer, &Value::Num(i as f64))?);
        }
        let mut keys: Vec<PropKey> = Vec::new();
        for it in items {
            let k = match &it {
                Value::Str(s) => Some(PropKey::Str(s.clone())),
                Value::Num(_) => Some(vm.to_property_key(&it)?),
                Value::Obj(o)
                    if matches!(vm.heap.get(*o).kind, Kind::String(_) | Kind::Number(_)) =>
                {
                    Some(PropKey::Str(vm.to_string(&it)?))
                }
                _ => None,
            };
            if let Some(k) = k {
                if !keys.contains(&k) {
                    keys.push(k);
                }
            }
        }
        st.keys = Some(keys);
    }
    let space = match &space {
        Value::Obj(o) => match &vm.heap.get(*o).kind {
            Kind::Number(_) => Value::Num(vm.to_number(&space)?),
            Kind::String(_) => Value::Str(vm.to_string(&space)?),
            _ => space,
        },
        _ => space,
    };
    match space {
        Value::Num(n) => st.gap = vec![0x20; n.clamp(0.0, 10.0) as usize],
        Value::Str(s) => st.gap = s.units()[..s.len().min(10)].to_vec(),
        _ => {}
    }
    let wrapper = vm.new_object();
    vm.define_data(wrapper, PropKey::Str(JsStr::empty()), value);
    let mut out = Vec::new();
    if serialize(vm, &mut st, wrapper, PropKey::Str(JsStr::empty()), &mut out)? {
        vm.check_string_len(out.len())?;
        Ok(Value::Str(JsStr::from_units(out)))
    } else {
        Ok(Value::Undefined)
    }
}

fn stringify(vm: &mut Vm, c: &Call) -> JsResult {
    stringify_value(vm, c.arg(0), c.arg(1), c.arg(2))
}

pub fn install(vm: &mut Vm) {
    let j = vm.new_object();
    vm.method(j, "parse", 2, parse);
    vm.method(j, "stringify", 3, stringify);
    vm.to_string_tag(j, "JSON");
    let g = vm.global;
    vm.hidden(g, "JSON", Value::Obj(j));
}
