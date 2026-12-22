//! String constructor and String.prototype (UTF-16 semantics).

use crate::normalize::Form;
use crate::numfmt::is_js_whitespace;
use crate::object::*;
use crate::value::*;
use crate::vm::{Call, ErrKind, JsResult, StrBuilder, Vm};

fn string_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    let s = match c.args.first() {
        None => JsStr::empty(),
        Some(Value::Sym(sym)) if c.new_target.is_none() => JsStr::new(&format!(
            "Symbol({})",
            sym.desc().map(|d| d.to_rust()).unwrap_or_default()
        )),
        Some(v) => vm.to_string(v)?,
    };
    match c.new_target {
        None => Ok(Value::Str(s)),
        Some(nt) => {
            let sp = vm.realm.string_proto;
            let p = vm.proto_from_ctor(nt, sp)?;
            Ok(Value::Obj(vm.alloc(Object::new(Some(p), Kind::String(s)))))
        }
    }
}

fn from_char_code(vm: &mut Vm, c: &Call) -> JsResult {
    let mut v = Vec::with_capacity(c.args.len());
    for a in c.args {
        v.push(vm.to_uint32(a)? as u16);
    }
    Ok(Value::Str(JsStr::from_units(v)))
}

fn from_code_point(vm: &mut Vm, c: &Call) -> JsResult {
    let mut v = Vec::new();
    for a in c.args {
        let n = vm.to_number(a)?;
        if n.fract() != 0.0 || !(0.0..=1114111.0).contains(&n) {
            let d = vm.describe(a);
            return vm.throw(ErrKind::Range, format!("Invalid code point {d}"));
        }
        let cp = n as u32;
        if cp < 0x10000 {
            v.push(cp as u16);
        } else {
            let c = cp - 0x10000;
            v.push(0xD800 + (c >> 10) as u16);
            v.push(0xDC00 + (c & 0x3FF) as u16);
        }
    }
    Ok(Value::Str(JsStr::from_units(v)))
}

fn raw(vm: &mut Vm, c: &Call) -> JsResult {
    let strs = c.arg(0);
    let rk = vm.names.raw.clone();
    let r = vm.get(&strs, &rk)?;
    let n = vm.length_of(&r)?;
    let mut out = StrBuilder::new();
    for i in 0..n {
        vm.tick()?;
        let seg = vm.get_elem(&r, &Value::Num(i as f64))?;
        let seg = vm.to_string(&seg)?;
        out.push(vm, &seg)?;
        if i + 1 < n {
            if let Some(sub) = c.args.get(i + 1) {
                let sub = vm.to_string(sub)?;
                out.push(vm, &sub)?;
            }
        }
    }
    Ok(Value::Str(out.finish()))
}

pub fn this_str(vm: &mut Vm, c: &Call, name: &str) -> Result<JsStr, Value> {
    match &c.this {
        Value::Str(s) => Ok(s.clone()),
        Value::Undefined | Value::Null | Value::Empty => vm.type_error(format!(
            "String.prototype.{name} called on null or undefined"
        )),
        v => vm.to_string(v),
    }
}

fn this_string_value(vm: &mut Vm, c: &Call) -> JsResult {
    match &c.this {
        Value::Str(s) => Ok(Value::Str(s.clone())),
        Value::Obj(o) => match &vm.heap.get(*o).kind {
            Kind::String(s) => Ok(Value::Str(s.clone())),
            _ => vm.type_error("String.prototype.toString requires that 'this' be a String"),
        },
        _ => vm.type_error("String.prototype.toString requires that 'this' be a String"),
    }
}

fn char_at(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_str(vm, c, "charAt")?;
    let i = vm.to_integer(&c.arg(0))?;
    if i < 0.0 || i >= s.len() as f64 {
        return Ok(Value::str(""));
    }
    Ok(Value::Str(s.slice(i as usize, i as usize + 1)))
}

fn char_code_at(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_str(vm, c, "charCodeAt")?;
    let i = vm.to_integer(&c.arg(0))?;
    if i < 0.0 || i >= s.len() as f64 {
        return Ok(Value::Num(f64::NAN));
    }
    Ok(Value::Num(s.units()[i as usize] as f64))
}

fn code_point_at(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_str(vm, c, "codePointAt")?;
    let i = vm.to_integer(&c.arg(0))?;
    if i < 0.0 || i >= s.len() as f64 {
        return Ok(Value::Undefined);
    }
    let u = s.units();
    let i = i as usize;
    let a = u[i];
    if (0xD800..0xDC00).contains(&a) && i + 1 < u.len() && (0xDC00..0xE000).contains(&u[i + 1]) {
        let cp = 0x10000 + (((a as u32) - 0xD800) << 10) + (u[i + 1] as u32 - 0xDC00);
        return Ok(Value::Num(cp as f64));
    }
    Ok(Value::Num(a as f64))
}

fn at(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_str(vm, c, "at")?;
    let mut i = vm.to_integer(&c.arg(0))?;
    if i < 0.0 {
        i += s.len() as f64;
    }
    if i < 0.0 || i >= s.len() as f64 {
        return Ok(Value::Undefined);
    }
    Ok(Value::Str(s.slice(i as usize, i as usize + 1)))
}

fn index_of(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_str(vm, c, "indexOf")?;
    let n = vm.to_string(&c.arg(0))?;
    let from = vm.to_integer(&c.arg(1))?.clamp(0.0, s.len() as f64) as usize;
    Ok(Value::Num(
        s.index_of(&n, from).map(|i| i as f64).unwrap_or(-1.0),
    ))
}

fn last_index_of(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_str(vm, c, "lastIndexOf")?;
    let n = vm.to_string(&c.arg(0))?;
    let p = vm.to_number(&c.arg(1))?;
    let from = if p.is_nan() {
        s.len()
    } else {
        p.max(0.0).min(s.len() as f64) as usize
    };
    Ok(Value::Num(
        s.last_index_of(&n, from).map(|i| i as f64).unwrap_or(-1.0),
    ))
}

/// IsRegExp (7.2.8): a `Symbol.match` property wins over the internal slot.
fn is_regexp(vm: &mut Vm, v: &Value) -> Result<bool, Value> {
    let Value::Obj(o) = v else {
        return Ok(false);
    };
    let m = vm.get(v, &PropKey::Sym(vm.sym.match_.clone()))?;
    if !m.is_undefined() {
        return Ok(crate::vm::truthy(&m));
    }
    Ok(matches!(vm.heap.get(*o).kind, Kind::RegExp(_)))
}

fn reject_regexp(vm: &mut Vm, v: &Value, name: &str) -> Result<(), Value> {
    if is_regexp(vm, v)? {
        return vm.type_error(format!(
            "First argument to String.prototype.{name} must not be a regular expression"
        ));
    }
    Ok(())
}

fn includes(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_str(vm, c, "includes")?;
    reject_regexp(vm, &c.arg(0), "includes")?;
    let n = vm.to_string(&c.arg(0))?;
    let from = vm.to_integer(&c.arg(1))?.clamp(0.0, s.len() as f64) as usize;
    Ok(Value::Bool(s.index_of(&n, from).is_some()))
}

fn starts_with(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_str(vm, c, "startsWith")?;
    reject_regexp(vm, &c.arg(0), "startsWith")?;
    let n = vm.to_string(&c.arg(0))?;
    let from = vm.to_integer(&c.arg(1))?.clamp(0.0, s.len() as f64) as usize;
    Ok(Value::Bool(s.units()[from..].starts_with(n.units())))
}

fn ends_with(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_str(vm, c, "endsWith")?;
    reject_regexp(vm, &c.arg(0), "endsWith")?;
    let n = vm.to_string(&c.arg(0))?;
    let end = if c.arg(1).is_undefined() {
        s.len()
    } else {
        vm.to_integer(&c.arg(1))?.clamp(0.0, s.len() as f64) as usize
    };
    Ok(Value::Bool(s.units()[..end].ends_with(n.units())))
}

fn slice(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_str(vm, c, "slice")?;
    let n = s.len();
    let a = vm.relative_index(&c.arg(0), n, 0)?;
    let b = vm.relative_index(&c.arg(1), n, n)?;
    Ok(Value::Str(if a < b {
        s.slice(a, b)
    } else {
        JsStr::empty()
    }))
}

fn substring(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_str(vm, c, "substring")?;
    let n = s.len() as f64;
    let a = vm.to_integer(&c.arg(0))?.clamp(0.0, n) as usize;
    let b = if c.arg(1).is_undefined() {
        n as usize
    } else {
        vm.to_integer(&c.arg(1))?.clamp(0.0, n) as usize
    };
    Ok(Value::Str(s.slice(a.min(b), a.max(b))))
}

fn substr(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_str(vm, c, "substr")?;
    let n = s.len();
    let a = vm.relative_index(&c.arg(0), n, 0)?;
    let l = if c.arg(1).is_undefined() {
        (n - a) as f64
    } else {
        vm.to_integer(&c.arg(1))?.clamp(0.0, (n - a) as f64)
    };
    Ok(Value::Str(s.slice(a, a + l as usize)))
}

fn map_rust(s: &JsStr, f: impl Fn(&str) -> String) -> Value {
    Value::Str(JsStr::new(&f(&s.to_rust())))
}

fn to_upper(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_str(vm, c, "toUpperCase")?;
    if s.units().iter().all(|&u| u < 128) {
        return Ok(Value::Str(JsStr::from_units(
            s.units()
                .iter()
                .map(|&u| (u as u8).to_ascii_uppercase() as u16)
                .collect(),
        )));
    }
    Ok(map_rust(&s, |x| x.to_uppercase()))
}

fn to_lower(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_str(vm, c, "toLowerCase")?;
    if s.units().iter().all(|&u| u < 128) {
        return Ok(Value::Str(JsStr::from_units(
            s.units()
                .iter()
                .map(|&u| (u as u8).to_ascii_lowercase() as u16)
                .collect(),
        )));
    }
    Ok(map_rust(&s, |x| x.to_lowercase()))
}

fn is_ws_unit(u: u16) -> bool {
    char::from_u32(u as u32)
        .map(is_js_whitespace)
        .unwrap_or(false)
}

fn trim_impl(s: &JsStr, start: bool, end: bool) -> JsStr {
    let u = s.units();
    let mut a = 0;
    let mut b = u.len();
    if start {
        while a < b && is_ws_unit(u[a]) {
            a += 1;
        }
    }
    if end {
        while b > a && is_ws_unit(u[b - 1]) {
            b -= 1;
        }
    }
    s.slice(a, b)
}

fn trim(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_str(vm, c, "trim")?;
    Ok(Value::Str(trim_impl(&s, true, true)))
}

fn trim_start(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_str(vm, c, "trimStart")?;
    Ok(Value::Str(trim_impl(&s, true, false)))
}

fn trim_end(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_str(vm, c, "trimEnd")?;
    Ok(Value::Str(trim_impl(&s, false, true)))
}

fn pad(vm: &mut Vm, c: &Call, start: bool) -> JsResult {
    let s = this_str(vm, c, "padStart")?;
    let max = vm.to_length(&c.arg(0))? as usize;
    if max <= s.len() {
        return Ok(Value::Str(s));
    }
    let filler = if c.arg(1).is_undefined() {
        JsStr::new(" ")
    } else {
        vm.to_string(&c.arg(1))?
    };
    if filler.is_empty() {
        return Ok(Value::Str(s));
    }
    vm.check_string_len(max)?;
    let need = max - s.len();
    let mut fill: Vec<u16> = Vec::with_capacity(need);
    // doubling: a short filler needs about 28 copies, not one per unit
    fill.extend_from_slice(filler.units());
    while fill.len() < need {
        let n = fill.len().min(need - fill.len());
        fill.extend_from_within(..n);
    }
    fill.truncate(need);
    let mut out = Vec::with_capacity(max);
    if start {
        out.extend(fill);
        out.extend_from_slice(s.units());
    } else {
        out.extend_from_slice(s.units());
        out.extend(fill);
    }
    Ok(Value::Str(JsStr::from_units(out)))
}

fn pad_start(vm: &mut Vm, c: &Call) -> JsResult {
    pad(vm, c, true)
}

fn pad_end(vm: &mut Vm, c: &Call) -> JsResult {
    pad(vm, c, false)
}

fn repeat(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_str(vm, c, "repeat")?;
    let n = vm.to_integer(&c.arg(0))?;
    if n < 0.0 || n.is_infinite() {
        return vm.throw(
            ErrKind::Range,
            format!("Invalid count value: {}", crate::numfmt::to_js_string(n)),
        );
    }
    if (s.len() as f64) * n > vm.max_string_len as f64 {
        return vm.throw(ErrKind::Range, "Invalid string length");
    }
    Ok(Value::Str(JsStr::from_units(s.units().repeat(n as usize))))
}

fn concat(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_str(vm, c, "concat")?;
    let mut out = StrBuilder::new();
    out.push(vm, &s)?;
    for a in c.args {
        let a = vm.to_string(a)?;
        out.push(vm, &a)?;
    }
    Ok(Value::Str(out.finish()))
}

/// Delegate to a RegExp-like's @@method when the argument has one.
fn delegate(
    vm: &mut Vm,
    pattern: &Value,
    sym: Sym,
    this: &Value,
    rest: &[Value],
) -> Result<Option<Value>, Value> {
    if let Value::Obj(_) = pattern {
        let m = vm.get(pattern, &PropKey::Sym(sym))?;
        if !m.is_nullish() {
            let mut args = vec![this.clone()];
            args.extend_from_slice(rest);
            return Ok(Some(vm.call(&m, pattern.clone(), &args)?));
        }
    }
    Ok(None)
}

fn split(vm: &mut Vm, c: &Call) -> JsResult {
    if c.this.is_nullish() {
        return vm.type_error("String.prototype.split called on null or undefined");
    }
    let sym = vm.sym.split.clone();
    if let Some(r) = delegate(vm, &c.arg(0), sym, &c.this, &[c.arg(1)])? {
        return Ok(r);
    }
    let s = vm.to_string(&c.this)?;
    let lim = if c.arg(1).is_undefined() {
        u32::MAX
    } else {
        vm.to_uint32(&c.arg(1))?
    };
    let sepv = c.arg(0);
    let mut out: Vec<Value> = Vec::new();
    if sepv.is_undefined() {
        if lim != 0 {
            out.push(Value::Str(s));
        }
        return Ok(Value::Obj(vm.new_array(out)));
    }
    // ToString(separator) happens before the limit-zero early exit.
    let sep = vm.to_string(&sepv)?;
    if lim == 0 {
        return Ok(Value::Obj(vm.new_array(out)));
    }
    let u = s.units();
    if sep.is_empty() {
        for i in 0..u.len().min(lim as usize) {
            out.push(Value::Str(s.slice(i, i + 1)));
        }
        return Ok(Value::Obj(vm.new_array(out)));
    }
    let mut start = 0;
    while let Some(i) = s.index_of(&sep, start) {
        out.push(Value::Str(s.slice(start, i)));
        if out.len() as u32 >= lim {
            return Ok(Value::Obj(vm.new_array(out)));
        }
        start = i + sep.len();
    }
    out.push(Value::Str(s.slice(start, u.len())));
    Ok(Value::Obj(vm.new_array(out)))
}

/// GetSubstitution: `$&`, `$1`…`$99`, `` $` ``, `$'`, `$<name>`, `$$`.
pub fn substitution(
    matched: &JsStr,
    s: &JsStr,
    pos: usize,
    captures: &[Value],
    named: Option<&dyn Fn(&str) -> Option<JsStr>>,
    repl: &JsStr,
    room: usize,
) -> Option<Vec<u16>> {
    let r = repl.units();
    let mut out = Vec::new();
    // every write checks the room left, so a template can't expand past it
    macro_rules! put {
        ($u:expr) => {{
            let u: &[u16] = $u;
            if out.len() + u.len() > room {
                return None;
            }
            out.extend_from_slice(u);
        }};
    }
    let mut i = 0;
    let m = captures.len();
    while i < r.len() {
        let c = r[i];
        if c == b'$' as u16 && i + 1 < r.len() {
            let d = r[i + 1];
            match d {
                0x24 => {
                    put!(&[0x24]);
                    i += 2;
                    continue;
                }
                0x26 => {
                    put!(matched.units());
                    i += 2;
                    continue;
                }
                0x60 => {
                    put!(&s.units()[..pos]);
                    i += 2;
                    continue;
                }
                0x27 => {
                    let end = (pos + matched.len()).min(s.len());
                    put!(&s.units()[end..]);
                    i += 2;
                    continue;
                }
                0x30..=0x39 => {
                    let d1 = (d - 0x30) as usize;
                    let two = if i + 2 < r.len() && (0x30..=0x39).contains(&r[i + 2]) {
                        Some(d1 * 10 + (r[i + 2] - 0x30) as usize)
                    } else {
                        None
                    };
                    if let Some(n) = two.filter(|n| *n >= 1 && *n <= m) {
                        if let Value::Str(cs) = &captures[n - 1] {
                            put!(cs.units());
                        }
                        i += 3;
                        continue;
                    }
                    if d1 >= 1 && d1 <= m {
                        if let Value::Str(cs) = &captures[d1 - 1] {
                            put!(cs.units());
                        }
                        i += 2;
                        continue;
                    }
                }
                0x3C => {
                    if let Some(f) = named {
                        if let Some(end) = r[i + 2..].iter().position(|&x| x == 0x3E) {
                            let name = String::from_utf16_lossy(&r[i + 2..i + 2 + end]);
                            if let Some(v) = f(&name) {
                                put!(v.units());
                            }
                            i += 3 + end;
                            continue;
                        }
                    }
                }
                _ => {}
            }
        }
        put!(&[c]);
        i += 1;
    }
    Some(out)
}

fn replace_impl(vm: &mut Vm, c: &Call, all: bool) -> JsResult {
    if c.this.is_nullish() {
        return vm.type_error("String.prototype.replace called on null or undefined");
    }
    let pat = c.arg(0);
    if all && is_regexp(vm, &pat)? {
        let flags = vm.get_str(&pat, "flags")?;
        if flags.is_nullish() {
            return vm.type_error("replaceAll: searchValue flags must not be null or undefined");
        }
        let flags = vm.to_string(&flags)?;
        if !flags.units().contains(&(b'g' as u16)) {
            return vm.type_error("replaceAll must be called with a global RegExp");
        }
    }
    let sym = vm.sym.replace.clone();
    if let Some(r) = delegate(vm, &pat, sym, &c.this, &[c.arg(1)])? {
        return Ok(r);
    }
    let s = vm.to_string(&c.this)?;
    let needle = vm.to_string(&pat)?;
    let repl = c.arg(1);
    let func = vm.is_callable(&repl);
    let repl_s = if func {
        JsStr::empty()
    } else {
        vm.to_string(&repl)?
    };
    let mut positions = Vec::new();
    let mut from = 0;
    while let Some(i) = s.index_of(&needle, from) {
        positions.push(i);
        if !all {
            break;
        }
        from = i + needle.len().max(1);
        if from > s.len() {
            break;
        }
    }
    let mut out = StrBuilder::new();
    let mut last = 0;
    for p in positions {
        out.push_units(vm, &s.units()[last..p])?;
        if func {
            let r = vm.call(
                &repl,
                Value::Undefined,
                &[
                    Value::Str(needle.clone()),
                    Value::Num(p as f64),
                    Value::Str(s.clone()),
                ],
            )?;
            let r = vm.to_string(&r)?;
            out.push(vm, &r)?;
        } else {
            let room = vm.max_string_len.saturating_sub(out.len());
            match substitution(&needle, &s, p, &[], None, &repl_s, room) {
                Some(sub) => out.push_units(vm, &sub)?,
                None => return vm.throw(ErrKind::Range, "Invalid string length"),
            }
        }
        last = p + needle.len();
    }
    out.push_units(vm, &s.units()[last.min(s.len())..])?;
    Ok(Value::Str(out.finish()))
}

fn replace(vm: &mut Vm, c: &Call) -> JsResult {
    replace_impl(vm, c, false)
}

fn replace_all(vm: &mut Vm, c: &Call) -> JsResult {
    replace_impl(vm, c, true)
}

fn regexp_delegate(vm: &mut Vm, c: &Call, sym: Sym, name: &str, flags: &str) -> JsResult {
    if c.this.is_nullish() {
        return vm.type_error(format!(
            "String.prototype.{name} called on null or undefined"
        ));
    }
    if let Some(r) = delegate(vm, &c.arg(0), sym.clone(), &c.this, &[])? {
        return Ok(r);
    }
    let s = vm.to_string(&c.this)?;
    let src = if c.arg(0).is_undefined() {
        JsStr::new("(?:)")
    } else {
        vm.to_string(&c.arg(0))?
    };
    let re = crate::regexp::new_regexp(vm, src, JsStr::new(flags), None)?;
    let m = vm.get(&Value::Obj(re), &PropKey::Sym(sym))?;
    if !vm.is_callable(&m) {
        return vm.type_error(format!(
            "String.prototype.{name} needs regular expression support"
        ));
    }
    vm.call(&m, Value::Obj(re), &[Value::Str(s)])
}

fn match_(vm: &mut Vm, c: &Call) -> JsResult {
    let s = vm.sym.match_.clone();
    regexp_delegate(vm, c, s, "match", "")
}

fn match_all(vm: &mut Vm, c: &Call) -> JsResult {
    let r = c.arg(0);
    if !r.is_nullish() {
        let is_re = match &r {
            Value::Obj(o) => {
                let mk = PropKey::Sym(vm.sym.match_.clone());
                let m = vm.get(&r, &mk)?;
                if m.is_undefined() {
                    matches!(vm.heap.get(*o).kind, Kind::RegExp(_))
                } else {
                    crate::vm::truthy(&m)
                }
            }
            _ => false,
        };
        if is_re {
            let f = vm.get_str(&r, "flags")?;
            if f.is_nullish() {
                return vm.type_error(
                    "String.prototype.matchAll called with a non-global RegExp argument",
                );
            }
            if !vm.to_string(&f)?.units().contains(&(b'g' as u16)) {
                return vm.type_error(
                    "String.prototype.matchAll called with a non-global RegExp argument",
                );
            }
        }
    }
    let s = vm.sym.match_all.clone();
    regexp_delegate(vm, c, s, "matchAll", "g")
}

fn search(vm: &mut Vm, c: &Call) -> JsResult {
    let s = vm.sym.search.clone();
    regexp_delegate(vm, c, s, "search", "")
}

fn collation_key(c: char) -> (String, u8) {
    let base: String = c.to_lowercase().collect();
    (base, if c.is_uppercase() { 1 } else { 0 })
}

fn locale_compare(vm: &mut Vm, c: &Call) -> JsResult {
    let a = this_str(vm, c, "localeCompare")?.to_rust();
    let b = vm.to_string(&c.arg(0))?.to_rust();
    let ka: Vec<(String, u8)> = a.chars().map(collation_key).collect();
    let kb: Vec<(String, u8)> = b.chars().map(collation_key).collect();
    let base_a: Vec<&String> = ka.iter().map(|k| &k.0).collect();
    let base_b: Vec<&String> = kb.iter().map(|k| &k.0).collect();
    let ord = base_a
        .cmp(&base_b)
        .then_with(|| ka.iter().map(|k| k.1).cmp(kb.iter().map(|k| k.1)));
    Ok(Value::Num(match ord {
        std::cmp::Ordering::Less => -1.0,
        std::cmp::Ordering::Equal => 0.0,
        std::cmp::Ordering::Greater => 1.0,
    }))
}

fn normalize(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_str(vm, c, "normalize")?;
    let form = if c.arg(0).is_undefined() {
        Form::Nfc
    } else {
        let name = vm.to_string(&c.arg(0))?.to_rust();
        match Form::parse(&name) {
            Some(form) => form,
            None => {
                return vm.throw(
                    ErrKind::Range,
                    "The normalization form should be one of NFC, NFD, NFKC, NFKD.",
                )
            }
        }
    };
    Ok(Value::Str(JsStr::from_units(crate::normalize::normalize(
        s.units(),
        form,
    ))))
}

fn is_well_formed(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_str(vm, c, "isWellFormed")?;
    Ok(Value::Bool(
        char::decode_utf16(s.units().iter().copied()).all(|r| r.is_ok()),
    ))
}

fn to_well_formed(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_str(vm, c, "toWellFormed")?;
    let mut out = Vec::with_capacity(s.len());
    for r in char::decode_utf16(s.units().iter().copied()) {
        crate::lexer::push_utf16(&mut out, r.unwrap_or('\u{FFFD}'));
    }
    Ok(Value::Str(JsStr::from_units(out)))
}

fn iterator(vm: &mut Vm, c: &Call) -> JsResult {
    let s = this_str(vm, c, "[Symbol.iterator]")?;
    let p = vm.realm.string_iter_proto;
    Ok(Value::Obj(vm.new_iterator(IterState::Str { s, idx: 0 }, p)))
}

pub fn install(vm: &mut Vm) {
    let sp = vm.realm.string_proto;
    let ctor = vm.make_ctor("String", 1, string_ctor, sp);
    vm.method(ctor, "fromCharCode", 1, from_char_code);
    vm.method(ctor, "fromCodePoint", 1, from_code_point);
    vm.method(ctor, "raw", 1, raw);
    vm.method(sp, "toString", 0, this_string_value);
    vm.method(sp, "valueOf", 0, this_string_value);
    vm.method(sp, "charAt", 1, char_at);
    vm.method(sp, "charCodeAt", 1, char_code_at);
    vm.method(sp, "codePointAt", 1, code_point_at);
    vm.method(sp, "at", 1, at);
    vm.method(sp, "indexOf", 1, index_of);
    vm.method(sp, "lastIndexOf", 1, last_index_of);
    vm.method(sp, "includes", 1, includes);
    vm.method(sp, "startsWith", 1, starts_with);
    vm.method(sp, "endsWith", 1, ends_with);
    vm.method(sp, "slice", 2, slice);
    vm.method(sp, "substring", 2, substring);
    vm.method(sp, "substr", 2, substr);
    vm.method(sp, "toUpperCase", 0, to_upper);
    vm.method(sp, "toLowerCase", 0, to_lower);
    vm.method(sp, "toLocaleUpperCase", 0, to_upper);
    vm.method(sp, "toLocaleLowerCase", 0, to_lower);
    vm.method(sp, "trim", 0, trim);
    let ts = vm.method(sp, "trimStart", 0, trim_start);
    let te = vm.method(sp, "trimEnd", 0, trim_end);
    vm.hidden(sp, "trimLeft", Value::Obj(ts));
    vm.hidden(sp, "trimRight", Value::Obj(te));
    vm.method(sp, "padStart", 1, pad_start);
    vm.method(sp, "padEnd", 1, pad_end);
    vm.method(sp, "repeat", 1, repeat);
    vm.method(sp, "concat", 1, concat);
    vm.method(sp, "split", 2, split);
    vm.method(sp, "replace", 2, replace);
    vm.method(sp, "replaceAll", 2, replace_all);
    vm.method(sp, "match", 1, match_);
    vm.method(sp, "matchAll", 1, match_all);
    vm.method(sp, "search", 1, search);
    vm.method(sp, "localeCompare", 1, locale_compare);
    vm.method(sp, "normalize", 0, normalize);
    vm.method(sp, "isWellFormed", 0, is_well_formed);
    vm.method(sp, "toWellFormed", 0, to_well_formed);
    let it = vm.sym.iterator.clone();
    let f = vm.method_sym(sp, it, "[Symbol.iterator]", 0, iterator);
    vm.realm.string_iter_fn = f;
    let g = vm.global;
    vm.hidden(g, "String", Value::Obj(ctor));
}
