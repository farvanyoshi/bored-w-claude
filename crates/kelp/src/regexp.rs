//! RegExp objects and their builtins: the constructor, `exec`/`test`, the
//! flag getters, and the `Symbol.match`/`matchAll`/`replace`/`search`/
//! `split` protocol that the String methods delegate to. Matching itself
//! is in [`crate::regex`].

use std::rc::Rc;

use crate::builtins::string::substitution;
use crate::object::*;
use crate::regex::{advance, Flags, Regex};
use crate::value::*;
use crate::vm::{truthy, Call, ErrKind, JsResult, NativeFn, StrBuilder, Vm};

#[derive(Debug)]
pub struct RegExpObj {
    pub source: JsStr,
    pub flags: JsStr,
    pub re: Rc<Regex>,
    /// False for instances of subclasses: their matches leave the statics alone.
    pub legacy: bool,
}

/// The input and captures of the last successful match (`RegExp.$1` etc).
pub struct Statics {
    input: JsStr,
    caps: Caps,
}

impl Default for Statics {
    fn default() -> Self {
        Statics {
            input: JsStr::empty(),
            caps: Vec::new(),
        }
    }
}

const CACHE_MAX: usize = 512;

/// Compile (or reuse) the matcher for `source`/`flags`.
fn compile(vm: &mut Vm, source: &JsStr, flags: &JsStr) -> Result<Rc<Regex>, Value> {
    let key = (source.clone(), flags.clone());
    if let Some(r) = vm.regex_cache.get(&key) {
        return Ok(r.clone());
    }
    let Some(f) = Flags::parse(flags.units()) else {
        return vm.throw(
            ErrKind::Syntax,
            format!("Invalid flags supplied to RegExp constructor '{flags}'"),
        );
    };
    match Regex::new(source.units(), f) {
        Ok(re) => {
            let re = Rc::new(re);
            if vm.regex_cache.len() >= CACHE_MAX {
                vm.regex_cache.clear();
            }
            vm.regex_cache.insert(key, re.clone());
            Ok(re)
        }
        Err(msg) => vm.throw(
            ErrKind::Syntax,
            format!("Invalid regular expression: /{source}/{flags}: {msg}"),
        ),
    }
}

pub fn new_regexp(
    vm: &mut Vm,
    source: JsStr,
    flags: JsStr,
    proto: Option<ObjRef>,
) -> Result<ObjRef, Value> {
    let re = compile(vm, &source, &flags)?;
    let p = proto.unwrap_or(vm.realm.regexp_proto);
    let o = vm.alloc(Object::new(
        Some(p),
        Kind::RegExp(Box::new(RegExpObj {
            source,
            flags,
            re,
            legacy: true,
        })),
    ));
    let k = vm.names.last_index.clone();
    vm.heap
        .get_mut(o)
        .props
        .insert(k, Prop::data(Value::Num(0.0), WRITABLE));
    Ok(o)
}

fn this_regexp(vm: &mut Vm, v: &Value, what: &str) -> Result<ObjRef, Value> {
    match v {
        Value::Obj(o) if matches!(vm.heap.get(*o).kind, Kind::RegExp(_)) => Ok(*o),
        _ => {
            let d = vm.describe(v);
            vm.type_error(format!(
                "RegExp.prototype.{what} requires that 'this' be a RegExp object, got {d}"
            ))
        }
    }
}

fn this_object(vm: &mut Vm, v: &Value, what: &str) -> Result<(), Value> {
    if !matches!(v, Value::Obj(_)) {
        let d = vm.describe(v);
        return vm.type_error(format!("RegExp.prototype.{what} called on non-object {d}"));
    }
    Ok(())
}

fn matcher(vm: &Vm, r: ObjRef) -> Rc<Regex> {
    match &vm.heap.get(r).kind {
        Kind::RegExp(x) => x.re.clone(),
        _ => unreachable!(),
    }
}

fn set_last_index(vm: &mut Vm, r: &Value, n: usize) -> Result<(), Value> {
    let k = vm.names.last_index.clone();
    vm.put(r, k, Value::Num(n as f64), true)
}

fn get_last_index(vm: &mut Vm, r: &Value) -> Result<f64, Value> {
    let k = vm.names.last_index.clone();
    let v = vm.get(r, &k)?;
    vm.to_length(&v)
}

type Caps = Vec<Option<(usize, usize)>>;

fn legacy_enabled(vm: &Vm, r: ObjRef) -> bool {
    matches!(&vm.heap.get(r).kind, Kind::RegExp(x) if x.legacy)
}

/// Make `caps` of `s` the legacy statics' match.
fn record_match(vm: &mut Vm, s: &JsStr, caps: &Caps) {
    vm.regexp_statics = Statics {
        input: s.clone(),
        caps: caps.clone(),
    };
}

/// Run the matcher the way RegExpBuiltinExec does, updating lastIndex.
fn builtin_match(vm: &mut Vm, r: ObjRef, s: &JsStr) -> Result<Option<Caps>, Value> {
    let re = matcher(vm, r);
    let rv = Value::Obj(r);
    let li = get_last_index(vm, &rv)?;
    let (global, sticky) = (re.flags.global, re.flags.sticky);
    let start = if global || sticky { li } else { 0.0 };
    if start > s.len() as f64 {
        if global || sticky {
            set_last_index(vm, &rv, 0)?;
        }
        return Ok(None);
    }
    let caps = match re.exec(s.units(), start as usize) {
        Ok(c) => c,
        Err(_) => {
            return vm.throw(
                ErrKind::Range,
                "Maximum regular expression backtracking exceeded",
            )
        }
    };
    match caps {
        None => {
            if global || sticky {
                set_last_index(vm, &rv, 0)?;
            }
            Ok(None)
        }
        Some(c) => {
            if global || sticky {
                set_last_index(vm, &rv, c[0].unwrap().1)?;
            }
            if legacy_enabled(vm, r) {
                record_match(vm, s, &c);
            }
            Ok(Some(c))
        }
    }
}

fn cap_value(s: &JsStr, c: Option<(usize, usize)>) -> Value {
    match c {
        Some((a, b)) => Value::Str(s.slice(a, b)),
        None => Value::Undefined,
    }
}

/// The match result array for `caps`.
fn match_result(vm: &mut Vm, re: &Regex, s: &JsStr, caps: &Caps) -> Value {
    let items: Vec<Value> = caps.iter().map(|c| cap_value(s, *c)).collect();
    let a = vm.new_array(items);
    let (start, _) = caps[0].unwrap();
    let groups = if re.names.is_empty() {
        Value::Undefined
    } else {
        let g = vm.new_object_with_proto(None);
        for (name, idx) in &re.names {
            let v = cap_value(s, caps[*idx as usize]);
            vm.heap
                .get_mut(g)
                .props
                .insert(PropKey::Str(JsStr::new(name)), Prop::data(v, WEC));
        }
        Value::Obj(g)
    };
    let ik = vm.names.index.clone();
    let inp = vm.names.input.clone();
    let gk = vm.names.groups.clone();
    {
        let o = vm.heap.get_mut(a);
        o.props
            .insert(ik, Prop::data(Value::Num(start as f64), WEC));
        o.props.insert(inp, Prop::data(Value::Str(s.clone()), WEC));
        o.props.insert(gk.clone(), Prop::data(groups, WEC));
    }
    if re.flags.has_indices {
        let pairs: Vec<Value> = caps
            .iter()
            .map(|c| match c {
                Some((x, y)) => {
                    Value::Obj(vm.new_array(vec![Value::Num(*x as f64), Value::Num(*y as f64)]))
                }
                None => Value::Undefined,
            })
            .collect();
        let ind = vm.new_array(pairs.clone());
        let igroups = if re.names.is_empty() {
            Value::Undefined
        } else {
            let g = vm.new_object_with_proto(None);
            for (name, idx) in &re.names {
                let v = pairs[*idx as usize].clone();
                vm.heap
                    .get_mut(g)
                    .props
                    .insert(PropKey::Str(JsStr::new(name)), Prop::data(v, WEC));
            }
            Value::Obj(g)
        };
        vm.heap
            .get_mut(ind)
            .props
            .insert(gk, Prop::data(igroups, WEC));
        vm.heap.get_mut(a).props.insert(
            PropKey::Str(JsStr::new("indices")),
            Prop::data(Value::Obj(ind), WEC),
        );
    }
    Value::Obj(a)
}

/// RegExpBuiltinExec.
pub fn builtin_exec(vm: &mut Vm, r: ObjRef, s: &JsStr) -> JsResult {
    match builtin_match(vm, r, s)? {
        None => Ok(Value::Null),
        Some(caps) => {
            let re = matcher(vm, r);
            Ok(match_result(vm, &re, s, &caps))
        }
    }
}

/// Whether `r` uses the built-in `exec` (so the fast paths may skip
/// building result arrays).
fn is_pristine(vm: &mut Vm, r: &Value) -> bool {
    let Value::Obj(o) = r else { return false };
    let obj = vm.heap.get(*o);
    if !matches!(obj.kind, Kind::RegExp(_)) || obj.proto != Some(vm.realm.regexp_proto) {
        return false;
    }
    let ek = PropKey::Str(JsStr::new("exec"));
    if obj.props.contains(&ek) {
        return false;
    }
    matches!(vm.heap.get(vm.realm.regexp_proto).props.get(&ek).map(|p| &p.slot), Some(Slot::Data(Value::Obj(f))) if *f == vm.realm.regexp_exec)
}

/// RegExpExec: a user-defined `exec` if there is one.
pub fn regexp_exec(vm: &mut Vm, r: &Value, s: &JsStr) -> JsResult {
    let exec = vm.get_str(r, "exec")?;
    if let Value::Obj(f) = &exec {
        if *f != vm.realm.regexp_exec && vm.is_callable(&exec) {
            let res = vm.call(&exec, r.clone(), &[Value::Str(s.clone())])?;
            if !matches!(res, Value::Obj(_) | Value::Null) {
                return vm.type_error("exec result must be an object or null");
            }
            return Ok(res);
        }
    }
    let o = this_regexp(vm, r, "exec")?;
    builtin_exec(vm, o, s)
}

fn exec(vm: &mut Vm, c: &Call) -> JsResult {
    let r = this_regexp(vm, &c.this, "exec")?;
    let s = vm.to_string(&c.arg(0))?;
    builtin_exec(vm, r, &s)
}

fn test(vm: &mut Vm, c: &Call) -> JsResult {
    this_object(vm, &c.this, "test")?;
    let s = vm.to_string(&c.arg(0))?;
    if is_pristine(vm, &c.this) {
        let r = c.this.as_obj().unwrap();
        return Ok(Value::Bool(builtin_match(vm, r, &s)?.is_some()));
    }
    let m = regexp_exec(vm, &c.this, &s)?;
    Ok(Value::Bool(!m.is_nullish()))
}

/// EscapeRegExpPattern for `source`.
fn escape_source(src: &JsStr) -> JsStr {
    if src.is_empty() {
        return JsStr::new("(?:)");
    }
    let u = src.units();
    let mut out = Vec::with_capacity(u.len());
    let mut in_class = false;
    let mut i = 0;
    while i < u.len() {
        let c = u[i];
        match c {
            0x5c => {
                out.push(c);
                if let Some(&n) = u.get(i + 1) {
                    out.push(n);
                }
                i += 2;
                continue;
            }
            0x5b => in_class = true,
            0x5d => in_class = false,
            0x2f if !in_class => {
                out.extend_from_slice(&[0x5c, 0x2f]);
                i += 1;
                continue;
            }
            0x0a => {
                out.extend("\\n".encode_utf16());
                i += 1;
                continue;
            }
            0x0d => {
                out.extend("\\r".encode_utf16());
                i += 1;
                continue;
            }
            0x2028 => {
                out.extend("\\u2028".encode_utf16());
                i += 1;
                continue;
            }
            0x2029 => {
                out.extend("\\u2029".encode_utf16());
                i += 1;
                continue;
            }
            _ => {}
        }
        out.push(c);
        i += 1;
    }
    JsStr::from_units(out)
}

fn source(vm: &mut Vm, c: &Call) -> JsResult {
    if let Value::Obj(o) = &c.this {
        if let Kind::RegExp(r) = &vm.heap.get(*o).kind {
            return Ok(Value::Str(escape_source(&r.source)));
        }
        if *o == vm.realm.regexp_proto {
            return Ok(Value::str("(?:)"));
        }
    }
    let d = vm.describe(&c.this);
    vm.type_error(format!(
        "RegExp.prototype.source getter called on non-RegExp {d}"
    ))
}

fn flags_getter(vm: &mut Vm, c: &Call) -> JsResult {
    this_object(vm, &c.this, "flags")?;
    let mut s = String::new();
    for (name, ch) in [
        ("hasIndices", 'd'),
        ("global", 'g'),
        ("ignoreCase", 'i'),
        ("multiline", 'm'),
        ("dotAll", 's'),
        ("unicode", 'u'),
        ("unicodeSets", 'v'),
        ("sticky", 'y'),
    ] {
        if truthy(&vm.get_str(&c.this, name)?) {
            s.push(ch);
        }
    }
    Ok(Value::str(&s))
}

fn flag(vm: &mut Vm, c: &Call) -> JsResult {
    let which = match &vm.heap.get(c.callee).kind {
        Kind::Native(n) => match &n.data {
            Value::Num(x) => *x as u8,
            _ => 0,
        },
        _ => 0,
    };
    if let Value::Obj(o) = &c.this {
        if let Kind::RegExp(r) = &vm.heap.get(*o).kind {
            let f = r.re.flags;
            return Ok(Value::Bool(match which {
                0 => f.has_indices,
                1 => f.global,
                2 => f.ignore_case,
                3 => f.multiline,
                4 => f.dot_all,
                5 => f.unicode,
                6 => f.unicode_sets,
                _ => f.sticky,
            }));
        }
        if *o == vm.realm.regexp_proto {
            return Ok(Value::Undefined);
        }
    }
    vm.type_error("RegExp flag getter called on a non-RegExp")
}

fn to_string(vm: &mut Vm, c: &Call) -> JsResult {
    this_object(vm, &c.this, "toString")?;
    let src = vm.get_str(&c.this, "source")?;
    let src = vm.to_string(&src)?;
    let fl = vm.get_str(&c.this, "flags")?;
    let fl = vm.to_string(&fl)?;
    Ok(Value::str(&format!("/{src}/{fl}")))
}

fn compile_method(vm: &mut Vm, c: &Call) -> JsResult {
    let r = this_regexp(vm, &c.this, "compile")?;
    if !legacy_enabled(vm, r) {
        return vm.type_error("RegExp.prototype.compile called on a subclass instance");
    }
    let (src, fl) = match (&c.arg(0), &c.arg(1)) {
        (Value::Obj(p), f) if matches!(vm.heap.get(*p).kind, Kind::RegExp(_)) => {
            if !f.is_undefined() {
                return vm
                    .type_error("Cannot supply flags when constructing one RegExp from another");
            }
            match &vm.heap.get(*p).kind {
                Kind::RegExp(x) => (x.source.clone(), x.flags.clone()),
                _ => unreachable!(),
            }
        }
        (p, f) => {
            let s = if p.is_undefined() {
                JsStr::empty()
            } else {
                vm.to_string(p)?
            };
            let f = if f.is_undefined() {
                JsStr::empty()
            } else {
                vm.to_string(f)?
            };
            (s, f)
        }
    };
    let re = compile(vm, &src, &fl)?;
    if let Kind::RegExp(x) = &mut vm.heap.get_mut(r).kind {
        x.source = src;
        x.flags = fl;
        x.re = re;
    }
    set_last_index(vm, &c.this, 0)?;
    Ok(c.this.clone())
}

/// IsRegExp.
fn is_regexp(vm: &mut Vm, v: &Value) -> Result<bool, Value> {
    if !matches!(v, Value::Obj(_)) {
        return Ok(false);
    }
    let mk = PropKey::Sym(vm.sym.match_.clone());
    let m = vm.get(v, &mk)?;
    if !m.is_undefined() {
        return Ok(truthy(&m));
    }
    Ok(matches!(v, Value::Obj(o) if matches!(vm.heap.get(*o).kind, Kind::RegExp(_))))
}

fn regexp_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    let pattern = c.arg(0);
    let flags = c.arg(1);
    let pattern_is_regexp = is_regexp(vm, &pattern)?;
    if c.new_target.is_none() && pattern_is_regexp && flags.is_undefined() {
        let ck = vm.names.constructor.clone();
        let pc = vm.get(&pattern, &ck)?;
        if matches!(pc, Value::Obj(o) if o == c.callee) {
            return Ok(pattern);
        }
    }
    let (p, f) = match &pattern {
        Value::Obj(o) if matches!(vm.heap.get(*o).kind, Kind::RegExp(_)) => {
            let (s, fl) = match &vm.heap.get(*o).kind {
                Kind::RegExp(x) => (x.source.clone(), x.flags.clone()),
                _ => unreachable!(),
            };
            (
                Value::Str(s),
                if flags.is_undefined() {
                    Value::Str(fl)
                } else {
                    flags.clone()
                },
            )
        }
        _ if pattern_is_regexp => {
            let s = vm.get_str(&pattern, "source")?;
            let fl = if flags.is_undefined() {
                vm.get_str(&pattern, "flags")?
            } else {
                flags.clone()
            };
            (s, fl)
        }
        _ => (pattern.clone(), flags.clone()),
    };
    let p = if p.is_undefined() {
        JsStr::empty()
    } else {
        vm.to_string(&p)?
    };
    let f = if f.is_undefined() {
        JsStr::empty()
    } else {
        vm.to_string(&f)?
    };
    let rp = vm.realm.regexp_proto;
    let proto = match c.new_target {
        Some(nt) => vm.proto_from_ctor(nt, rp)?,
        None => rp,
    };
    let o = new_regexp(vm, p, f, Some(proto))?;
    if c.new_target.is_some_and(|nt| nt != vm.realm.regexp_ctor) {
        if let Kind::RegExp(x) = &mut vm.heap.get_mut(o).kind {
            x.legacy = false;
        }
    }
    Ok(Value::Obj(o))
}

/// The legacy statics, by the number in their getter's data: `$1`-`$9`
/// are 0-8, then `input`, `lastMatch`, `lastParen`, `leftContext`,
/// `rightContext`.
const INPUT: usize = 9;

fn legacy_receiver(vm: &mut Vm, c: &Call) -> Result<(), Value> {
    if matches!(c.this, Value::Obj(o) if o == vm.realm.regexp_ctor) {
        Ok(())
    } else {
        vm.type_error("RegExp legacy static called on an incompatible receiver")
    }
}

fn legacy_data(vm: &Vm, f: ObjRef) -> usize {
    match &vm.heap.get(f).kind {
        Kind::Native(n) => match n.data {
            Value::Num(x) => x as usize,
            _ => 0,
        },
        _ => 0,
    }
}

fn legacy_get(vm: &mut Vm, c: &Call) -> JsResult {
    legacy_receiver(vm, c)?;
    let which = legacy_data(vm, c.callee);
    let st = &vm.regexp_statics;
    let input = st.input.clone();
    if which == INPUT {
        return Ok(Value::Str(input));
    }
    // A span of the input: group `g` of the last match (0 is the whole
    // match). Groups that did not take part are empty.
    let span = |g: usize| match st.caps.get(g).copied().flatten() {
        Some((a, b)) => input.slice(a, b),
        None => JsStr::empty(),
    };
    let whole = st.caps.first().copied().flatten().unwrap_or((0, 0));
    let (a, b) = whole;
    Ok(Value::Str(match which {
        0..=8 => span(which + 1),
        10 => span(0),
        11 if st.caps.len() > 1 => span(st.caps.len() - 1),
        11 => JsStr::empty(),
        12 => input.slice(0, a),
        _ => input.slice(b, input.len()),
    }))
}

fn legacy_set(vm: &mut Vm, c: &Call) -> JsResult {
    legacy_receiver(vm, c)?;
    vm.regexp_statics.input = vm.to_string(&c.arg(0))?;
    Ok(Value::Undefined)
}

pub fn install_legacy(vm: &mut Vm, ctor: ObjRef) {
    let names: [&[&str]; 14] = [
        &["$1"],
        &["$2"],
        &["$3"],
        &["$4"],
        &["$5"],
        &["$6"],
        &["$7"],
        &["$8"],
        &["$9"],
        &["input", "$_"],
        &["lastMatch", "$&"],
        &["lastParen", "$+"],
        &["leftContext", "$`"],
        &["rightContext", "$'"],
    ];
    for (i, aliases) in names.into_iter().enumerate() {
        for name in aliases {
            let g =
                vm.native_with_data(&format!("get {name}"), 0, legacy_get, Value::Num(i as f64));
            let set = (i == INPUT).then(|| {
                vm.native_with_data(&format!("set {name}"), 1, legacy_set, Value::Num(i as f64))
            });
            vm.heap.get_mut(ctor).props.insert(
                PropKey::Str(JsStr::new(name)),
                Prop {
                    slot: Slot::Accessor(Some(g), set),
                    flags: CONFIGURABLE,
                },
            );
        }
    }
}

fn regexp_escape(vm: &mut Vm, c: &Call) -> JsResult {
    let Value::Str(s) = c.arg(0) else {
        return vm.type_error("RegExp.escape requires a string");
    };
    let mut out: Vec<u16> = Vec::new();
    let units = s.units();
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        let first = i == 0;
        i += 1;
        let ch = char::from_u32(u as u32);
        let mut put = |t: &str| out.extend(t.encode_utf16());
        match ch {
            None => {
                // a lone surrogate, or the first half of a pair
                if (0xd800..0xdc00).contains(&u)
                    && units.get(i).is_some_and(|l| (0xdc00..0xe000).contains(l))
                {
                    out.push(u);
                    out.push(units[i]);
                    i += 1;
                } else {
                    put(&format!("\\u{:04x}", u));
                }
            }
            Some(ch) if first && ch.is_ascii_alphanumeric() => put(&format!("\\x{:02x}", u)),
            Some(
                ch @ ('^' | '$' | '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}'
                | '|' | '/'),
            ) => {
                put("\\");
                put(&ch.to_string());
            }
            Some(
                ',' | '-' | '=' | '<' | '>' | '#' | '&' | '!' | '%' | ':' | ';' | '@' | '~' | '\''
                | '`' | '"',
            ) => put(&format!("\\x{:02x}", u)),
            Some('\t') => put("\\t"),
            Some('\n') => put("\\n"),
            Some('\u{b}') => put("\\v"),
            Some('\u{c}') => put("\\f"),
            Some('\r') => put("\\r"),
            Some(ch) if ch.is_whitespace() || ch == '\u{feff}' => {
                if u <= 0xff {
                    put(&format!("\\x{:02x}", u));
                } else {
                    put(&format!("\\u{:04x}", u));
                }
            }
            Some(_) => out.push(u),
        }
    }
    Ok(Value::Str(JsStr::from_units(out)))
}

// ------------------------------------------------------------ @@match etc.

/// Whether `Get(r, "flags")` has no side effects: `r` is an ordinary
/// RegExp with no own flag properties, and the prototype's `flags` and
/// flag accessors are the built-in ones.
fn flags_pristine(vm: &mut Vm, r: &Value) -> bool {
    const NAMES: [&str; 9] = [
        "flags",
        "hasIndices",
        "global",
        "ignoreCase",
        "multiline",
        "dotAll",
        "unicode",
        "unicodeSets",
        "sticky",
    ];
    let Value::Obj(o) = r else { return false };
    let obj = vm.heap.get(*o);
    if !matches!(obj.kind, Kind::RegExp(_)) || obj.proto != Some(vm.realm.regexp_proto) {
        return false;
    }
    let proto = vm.heap.get(vm.realm.regexp_proto);
    NAMES.iter().enumerate().all(|(i, n)| {
        let k = PropKey::Str(JsStr::new(n));
        if obj.props.contains(&k) {
            return false;
        }
        let Some(Slot::Accessor(Some(g), _)) = proto.props.get(&k).map(|p| &p.slot) else {
            return false;
        };
        let Kind::Native(nat) = &vm.heap.get(*g).kind else {
            return false;
        };
        let want: NativeFn = if i == 0 { flags_getter } else { flag };
        std::ptr::fn_addr_eq(nat.f, want)
    })
}

fn flags_of(vm: &mut Vm, r: &Value) -> Result<String, Value> {
    // the fast path is only valid while nothing can observe the reads:
    // no own flag property, and the built-in getters on the prototype
    if flags_pristine(vm, r) {
        let o = r.as_obj().unwrap();
        return Ok(matcher(vm, o).flags.to_string_canonical());
    }
    let f = vm.get_str(r, "flags")?;
    Ok(vm.to_string(&f)?.to_rust())
}

fn symbol_match(vm: &mut Vm, c: &Call) -> JsResult {
    this_object(vm, &c.this, "[Symbol.match]")?;
    let rx = c.this.clone();
    let s = vm.to_string(&c.arg(0))?;
    let flags = flags_of(vm, &rx)?;
    if !flags.contains('g') {
        return regexp_exec(vm, &rx, &s);
    }
    let unicode = flags.contains('u') || flags.contains('v');
    set_last_index(vm, &rx, 0)?;
    let mut out: Vec<Value> = Vec::new();
    let pristine = is_pristine(vm, &rx);
    loop {
        let matched: JsStr = if pristine {
            let o = rx.as_obj().unwrap();
            match builtin_match(vm, o, &s)? {
                None => break,
                Some(caps) => {
                    let (a, b) = caps[0].unwrap();
                    s.slice(a, b)
                }
            }
        } else {
            let r = regexp_exec(vm, &rx, &s)?;
            if r.is_nullish() {
                break;
            }
            let m = vm.get_elem(&r, &Value::Num(0.0))?;
            vm.to_string(&m)?
        };
        if matched.is_empty() {
            let li = get_last_index(vm, &rx)?;
            set_last_index(vm, &rx, advance(s.units(), li as usize, unicode))?;
        }
        out.push(Value::Str(matched));
    }
    if out.is_empty() {
        return Ok(Value::Null);
    }
    Ok(Value::Obj(vm.new_array(out)))
}

pub(crate) fn species_ctor(vm: &mut Vm, o: &Value, dflt: ObjRef) -> JsResult {
    let ck = vm.names.constructor.clone();
    let ctor = vm.get(o, &ck)?;
    if ctor.is_undefined() {
        return Ok(Value::Obj(dflt));
    }
    if !matches!(ctor, Value::Obj(_)) {
        return vm.type_error("object.constructor is not an object");
    }
    let sk = PropKey::Sym(vm.sym.species.clone());
    let s = vm.get(&ctor, &sk)?;
    if s.is_nullish() {
        return Ok(Value::Obj(dflt));
    }
    if vm.is_constructor(&s) {
        return Ok(s);
    }
    vm.type_error("object.constructor[Symbol.species] is not a constructor")
}

fn symbol_match_all(vm: &mut Vm, c: &Call) -> JsResult {
    this_object(vm, &c.this, "[Symbol.matchAll]")?;
    let s = vm.to_string(&c.arg(0))?;
    let rc = vm.realm.regexp_ctor;
    let ctor = species_ctor(vm, &c.this, rc)?;
    let flags = flags_of(vm, &c.this)?;
    let matcher = vm.construct(&ctor, &[c.this.clone(), Value::str(&flags)], None)?;
    let li = get_last_index(vm, &c.this)?;
    set_last_index(vm, &matcher, li as usize)?;
    let Value::Obj(m) = matcher else {
        return vm.type_error("matcher is not an object");
    };
    let st = IterState::RegExpStr {
        re: m,
        s,
        global: flags.contains('g'),
        unicode: flags.contains('u') || flags.contains('v'),
        done: false,
    };
    let p = vm.realm.regexp_string_iter_proto;
    Ok(Value::Obj(vm.new_iterator(st, p)))
}

/// %RegExpStringIteratorPrototype%.next
fn string_iter_next(vm: &mut Vm, c: &Call) -> JsResult {
    let Some(it) = c.this.as_obj() else {
        return vm.type_error("next called on incompatible receiver");
    };
    let (re, s, global, unicode, done) = match &vm.heap.get(it).kind {
        Kind::Iter(st) => match &**st {
            IterState::RegExpStr {
                re,
                s,
                global,
                unicode,
                done,
            } => (*re, s.clone(), *global, *unicode, *done),
            _ => return vm.type_error("next called on incompatible receiver"),
        },
        _ => return vm.type_error("next called on incompatible receiver"),
    };
    if done {
        return Ok(vm.iter_result(Value::Undefined, true));
    }
    let set_done = |vm: &mut Vm| {
        if let Kind::Iter(st) = &mut vm.heap.get_mut(it).kind {
            if let IterState::RegExpStr { done, .. } = &mut **st {
                *done = true;
            }
        }
    };
    let rv = Value::Obj(re);
    let m = regexp_exec(vm, &rv, &s)?;
    if matches!(m, Value::Null) {
        set_done(vm);
        return Ok(vm.iter_result(Value::Undefined, true));
    }
    if !global {
        set_done(vm);
        return Ok(vm.iter_result(m, false));
    }
    let first = vm.get_elem(&m, &Value::Num(0.0))?;
    if vm.to_string(&first)?.is_empty() {
        let li = get_last_index(vm, &rv)?;
        set_last_index(vm, &rv, advance(s.units(), li as usize, unicode))?;
    }
    Ok(vm.iter_result(m, false))
}

fn symbol_search(vm: &mut Vm, c: &Call) -> JsResult {
    this_object(vm, &c.this, "[Symbol.search]")?;
    let rx = c.this.clone();
    let s = vm.to_string(&c.arg(0))?;
    let lk = vm.names.last_index.clone();
    let prev = vm.get(&rx, &lk)?;
    if !prev.same_value(&Value::Num(0.0)) {
        vm.put(&rx, lk.clone(), Value::Num(0.0), true)?;
    }
    let r = regexp_exec(vm, &rx, &s)?;
    let cur = vm.get(&rx, &lk)?;
    if !cur.same_value(&prev) {
        vm.put(&rx, lk, prev, true)?;
    }
    if matches!(r, Value::Null) {
        return Ok(Value::Num(-1.0));
    }
    let ik = vm.names.index.clone();
    vm.get(&r, &ik)
}

/// One match for @@replace: (position, matched, captures, groups).
struct Found {
    pos: usize,
    matched: JsStr,
    captures: Vec<Value>,
    groups: Value,
}

fn symbol_replace(vm: &mut Vm, c: &Call) -> JsResult {
    this_object(vm, &c.this, "[Symbol.replace]")?;
    let rx = c.this.clone();
    let s = vm.to_string(&c.arg(0))?;
    let mut replace_value = c.arg(1);
    let functional = vm.is_callable(&replace_value);
    if !functional {
        replace_value = Value::Str(vm.to_string(&replace_value)?);
    }
    let flags = flags_of(vm, &rx)?;
    let global = flags.contains('g');
    let unicode = flags.contains('u') || flags.contains('v');
    if global {
        set_last_index(vm, &rx, 0)?;
    }
    let pristine = is_pristine(vm, &rx);
    let mut found: Vec<Found> = Vec::new();
    loop {
        let f = if pristine {
            let o = rx.as_obj().unwrap();
            let Some(caps) = builtin_match(vm, o, &s)? else {
                break;
            };
            let re = matcher(vm, o);
            let (a, b) = caps[0].unwrap();
            let groups = if re.names.is_empty() {
                Value::Undefined
            } else {
                let g = vm.new_object_with_proto(None);
                for (name, idx) in &re.names {
                    let v = cap_value(&s, caps[*idx as usize]);
                    vm.heap
                        .get_mut(g)
                        .props
                        .insert(PropKey::Str(JsStr::new(name)), Prop::data(v, WEC));
                }
                Value::Obj(g)
            };
            Found {
                pos: a,
                matched: s.slice(a, b),
                captures: caps[1..].iter().map(|c| cap_value(&s, *c)).collect(),
                groups,
            }
        } else {
            let r = regexp_exec(vm, &rx, &s)?;
            if matches!(r, Value::Null) {
                break;
            }
            let n = vm.length_of(&r)?;
            let m0 = vm.get_elem(&r, &Value::Num(0.0))?;
            let matched = vm.to_string(&m0)?;
            let ik = vm.names.index.clone();
            let pv = vm.get(&r, &ik)?;
            let pos = vm.to_integer(&pv)?.clamp(0.0, s.len() as f64) as usize;
            let mut captures = Vec::new();
            for i in 1..n.max(1) {
                vm.tick()?;
                let v = vm.get_elem(&r, &Value::Num(i as f64))?;
                captures.push(if v.is_undefined() {
                    v
                } else {
                    Value::Str(vm.to_string(&v)?)
                });
            }
            let gk = vm.names.groups.clone();
            let groups = vm.get(&r, &gk)?;
            Found {
                pos,
                matched,
                captures,
                groups,
            }
        };
        let empty = f.matched.is_empty();
        found.push(f);
        if !global {
            break;
        }
        if empty {
            let li = get_last_index(vm, &rx)?;
            set_last_index(vm, &rx, advance(s.units(), li as usize, unicode))?;
        }
    }
    let mut out = StrBuilder::new();
    let mut next = 0usize;
    let su = s.units().to_vec();
    for f in found {
        let replacement: JsStr = if functional {
            let mut args = Vec::with_capacity(f.captures.len() + 4);
            args.push(Value::Str(f.matched.clone()));
            args.extend(f.captures.iter().cloned());
            args.push(Value::Num(f.pos as f64));
            args.push(Value::Str(s.clone()));
            if !f.groups.is_undefined() {
                args.push(f.groups.clone());
            }
            let r = vm.call(&replace_value, Value::Undefined, &args)?;
            vm.to_string(&r)?
        } else {
            let Value::Str(tpl) = &replace_value else {
                unreachable!()
            };
            // resolve $<name> through the groups object
            let mut named: Vec<(String, Option<JsStr>)> = Vec::new();
            if !f.groups.is_undefined() {
                let go = Value::Obj(vm.to_object(&f.groups)?);
                let t = tpl.units();
                let mut i = 0;
                while i + 1 < t.len() {
                    if t[i] == 0x24 && t[i + 1] == 0x3c {
                        if let Some(end) = t[i + 2..].iter().position(|&x| x == 0x3e) {
                            let name = String::from_utf16_lossy(&t[i + 2..i + 2 + end]);
                            let v = vm.get_str(&go, &name)?;
                            let sv = if v.is_undefined() {
                                None
                            } else {
                                Some(vm.to_string(&v)?)
                            };
                            named.push((name, sv));
                            i += 3 + end;
                            continue;
                        }
                    }
                    i += 1;
                }
            }
            let lookup = |n: &str| {
                named
                    .iter()
                    .find(|(k, _)| k == n)
                    .and_then(|(_, v)| v.clone())
            };
            let nf: Option<&dyn Fn(&str) -> Option<JsStr>> = if f.groups.is_undefined() {
                None
            } else {
                Some(&lookup)
            };
            let before = out.len().saturating_add(f.pos.saturating_sub(next));
            let room = vm.max_string_len.saturating_sub(before);
            match substitution(&f.matched, &s, f.pos, &f.captures, nf, tpl, room) {
                Some(u) => JsStr::from_units(u),
                None => return vm.throw(ErrKind::Range, "Invalid string length"),
            }
        };
        if f.pos >= next {
            out.push_units(vm, &su[next..f.pos])?;
            out.push(vm, &replacement)?;
            next = f.pos + f.matched.len();
        }
    }
    if next < su.len() {
        out.push_units(vm, &su[next..])?;
    }
    Ok(Value::Str(out.finish()))
}

fn match_pristine(vm: &Vm, o: ObjRef) -> bool {
    let mk = PropKey::Sym(vm.sym.match_.clone());
    if vm.heap.get(o).props.contains(&mk) {
        return false;
    }
    let Some(Slot::Data(Value::Obj(f))) = vm
        .heap
        .get(vm.realm.regexp_proto)
        .props
        .get(&mk)
        .map(|p| &p.slot)
    else {
        return false;
    };
    matches!(&vm.heap.get(*f).kind, Kind::Native(n) if std::ptr::fn_addr_eq(n.f, symbol_match as NativeFn))
}

fn symbol_split(vm: &mut Vm, c: &Call) -> JsResult {
    this_object(vm, &c.this, "[Symbol.split]")?;
    let rx = c.this.clone();
    let s = vm.to_string(&c.arg(0))?;
    let rc = vm.realm.regexp_ctor;
    let ctor = species_ctor(vm, &rx, rc)?;
    let flags = flags_of(vm, &rx)?;
    let unicode = flags.contains('u') || flags.contains('v');
    let direct = matches!(ctor, Value::Obj(o) if o == rc)
        && is_pristine(vm, &rx)
        && flags_pristine(vm, &rx)
        && match_pristine(vm, rx.as_obj().unwrap());
    let splitter = if direct {
        rx.clone()
    } else {
        let new_flags = if flags.contains('y') {
            flags.clone()
        } else {
            format!("{flags}y")
        };
        vm.construct(&ctor, &[rx.clone(), Value::str(&new_flags)], None)?
    };
    let lim = if c.arg(1).is_undefined() {
        u32::MAX
    } else {
        vm.to_uint32(&c.arg(1))?
    };
    let mut out: Vec<Value> = Vec::new();
    // (natives never see a collection, so the values here need no rooting)
    let finish = |vm: &mut Vm, out: Vec<Value>| Ok(Value::Obj(vm.new_array(out)));
    if lim == 0 {
        return finish(vm, out);
    }
    let size = s.len();
    let pristine = direct || is_pristine(vm, &splitter);
    if size == 0 {
        let z = if direct {
            let o = rx.as_obj().unwrap();
            let re = matcher(vm, o);
            let caps = match re.exec(s.units(), 0) {
                Ok(c) => c,
                Err(_) => {
                    return vm.throw(
                        ErrKind::Range,
                        "Maximum regular expression backtracking exceeded",
                    )
                }
            };
            if let Some(c) = caps {
                if legacy_enabled(vm, o) {
                    record_match(vm, &s, &c);
                }
                false
            } else {
                true
            }
        } else {
            matches!(regexp_exec(vm, &splitter, &s)?, Value::Null)
        };
        if z {
            out.push(Value::Str(s));
        }
        return finish(vm, out);
    }
    let mut p = 0usize;
    let mut q = 0usize;
    if pristine {
        // Searching forward finds the same split points as trying a sticky
        // match at every position, without the per-position attempts.
        let o = splitter.as_obj().unwrap();
        let re = match &vm.heap.get(o).kind {
            Kind::RegExp(x) if !x.re.flags.sticky => x.re.clone(),
            Kind::RegExp(x) => {
                let (src, fl) = (x.source.clone(), x.flags.to_rust().replace('y', ""));
                compile(vm, &src, &JsStr::new(&fl))?
            }
            _ => unreachable!(),
        };
        let legacy = legacy_enabled(vm, o);
        let u = s.units();
        let mut sc = crate::regex::Scratch::default();
        while q < size {
            let matched = match re.exec_into(u, q, &mut sc) {
                Ok(m) => m,
                Err(_) => {
                    return vm.throw(
                        ErrKind::Range,
                        "Maximum regular expression backtracking exceeded",
                    )
                }
            };
            if !matched {
                break;
            }
            let (ms, e) = sc.cap(0).unwrap();
            if ms >= size {
                break;
            }
            if legacy {
                let caps = sc.caps(re.ncaps);
                record_match(vm, &s, &caps);
            }
            let e = e.min(size);
            if e == p {
                q = advance(u, ms, unicode);
                continue;
            }
            out.push(Value::Str(s.slice(p, ms)));
            if out.len() as u32 == lim {
                return finish(vm, out);
            }
            p = e;
            for i in 1..re.ncaps {
                out.push(cap_value(&s, sc.cap(i)));
                if out.len() as u32 == lim {
                    return finish(vm, out);
                }
            }
            q = p;
        }
        out.push(Value::Str(s.slice(p, size)));
        return finish(vm, out);
    }
    while q < size {
        set_last_index(vm, &splitter, q)?;
        let z = regexp_exec(vm, &splitter, &s)?;
        let z: Option<(usize, Vec<Value>)> = if matches!(z, Value::Null) {
            None
        } else {
            let e = get_last_index(vm, &splitter)?;
            let n = vm.length_of(&z)?;
            let mut caps = Vec::new();
            for i in 1..n.max(1) {
                vm.tick()?;
                caps.push(vm.get_elem(&z, &Value::Num(i as f64))?);
            }
            Some(((e as usize).min(size), caps))
        };
        match z {
            None => q = advance(s.units(), q, unicode),
            Some((e, caps)) => {
                let e = e.min(size);
                if e == p {
                    q = advance(s.units(), q, unicode);
                } else {
                    out.push(Value::Str(s.slice(p, q)));
                    if out.len() as u32 == lim {
                        return finish(vm, out);
                    }
                    p = e;
                    for cv in caps {
                        out.push(cv);
                        if out.len() as u32 == lim {
                            return finish(vm, out);
                        }
                    }
                    q = p;
                }
            }
        }
    }
    out.push(Value::Str(s.slice(p, size)));
    finish(vm, out)
}

fn species(_vm: &mut Vm, c: &Call) -> JsResult {
    Ok(c.this.clone())
}

pub fn install(vm: &mut Vm) {
    let rp = vm.realm.regexp_proto;
    let ctor = vm.make_ctor("RegExp", 2, regexp_ctor, rp);
    vm.realm.regexp_ctor = ctor;
    install_legacy(vm, ctor);
    vm.realm.regexp_exec = vm.method(rp, "exec", 1, exec);
    vm.method(rp, "test", 1, test);
    vm.method(rp, "toString", 0, to_string);
    vm.method(rp, "compile", 2, compile_method);
    vm.getter(rp, "source", source, None);
    vm.getter(rp, "flags", flags_getter, None);
    for (i, name) in [
        "hasIndices",
        "global",
        "ignoreCase",
        "multiline",
        "dotAll",
        "unicode",
        "unicodeSets",
        "sticky",
    ]
    .iter()
    .enumerate()
    {
        let g = vm.native_with_data(&format!("get {name}"), 0, flag, Value::Num(i as f64));
        vm.heap.get_mut(rp).props.insert(
            PropKey::Str(JsStr::new(name)),
            Prop {
                slot: Slot::Accessor(Some(g), None),
                flags: CONFIGURABLE,
            },
        );
    }
    let syms = [
        (
            vm.sym.match_.clone(),
            "[Symbol.match]",
            1,
            symbol_match as crate::vm::NativeFn,
        ),
        (
            vm.sym.match_all.clone(),
            "[Symbol.matchAll]",
            1,
            symbol_match_all,
        ),
        (
            vm.sym.replace.clone(),
            "[Symbol.replace]",
            2,
            symbol_replace,
        ),
        (vm.sym.search.clone(), "[Symbol.search]", 1, symbol_search),
        (vm.sym.split.clone(), "[Symbol.split]", 2, symbol_split),
    ];
    for (s, n, l, f) in syms {
        vm.method_sym(rp, s, n, l, f);
    }
    let sp = vm.sym.species.clone();
    let g = vm.native("get [Symbol.species]", 0, species);
    vm.heap.get_mut(ctor).props.insert(
        PropKey::Sym(sp),
        Prop {
            slot: Slot::Accessor(Some(g), None),
            flags: CONFIGURABLE,
        },
    );
    vm.method(ctor, "escape", 1, regexp_escape);
    let ip = vm.realm.regexp_string_iter_proto;
    vm.method(ip, "next", 0, string_iter_next);
    let g = vm.global;
    vm.hidden(g, "RegExp", Value::Obj(ctor));
}
