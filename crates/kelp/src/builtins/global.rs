//! Global functions, constants and `console`.

use std::cell::RefCell;
use std::collections::HashMap;

use crate::value::*;
use crate::vm::{truthy, Call, ErrKind, Job, JsResult, Vm};

fn is_nan(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Bool(vm.to_number(&c.arg(0))?.is_nan()))
}

fn is_finite(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Bool(vm.to_number(&c.arg(0))?.is_finite()))
}

const URI_UNRESERVED: &str = "-_.!~*'()";
const URI_RESERVED: &str = ";/?:@&=+$,#";

fn encode(vm: &mut Vm, c: &Call, keep: &str) -> JsResult {
    let s = vm.to_string(&c.arg(0))?;
    let mut out = String::new();
    for r in char::decode_utf16(s.units().iter().copied()) {
        let Ok(ch) = r else {
            return vm.throw(ErrKind::Uri, "URI malformed");
        };
        if ch.is_ascii_alphanumeric() || keep.contains(ch) {
            out.push(ch);
        } else {
            let mut buf = [0u8; 4];
            for b in ch.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        // ASCII only, so bytes are code units
        vm.check_string_len(out.len())?;
    }
    Ok(Value::str(&out))
}

fn encode_uri_component(vm: &mut Vm, c: &Call) -> JsResult {
    encode(vm, c, URI_UNRESERVED)
}

fn encode_uri(vm: &mut Vm, c: &Call) -> JsResult {
    encode(vm, c, &format!("{URI_UNRESERVED}{URI_RESERVED}"))
}

fn decode(vm: &mut Vm, c: &Call, keep_reserved: bool) -> JsResult {
    let s = vm.to_string(&c.arg(0))?;
    let u = s.units();
    let mut out: Vec<u16> = Vec::with_capacity(u.len());
    let hex = |x: u16| char::from_u32(x as u32).and_then(|c| c.to_digit(16));
    let mut i = 0;
    while i < u.len() {
        if u[i] != b'%' as u16 {
            out.push(u[i]);
            i += 1;
            continue;
        }
        let byte_at = |j: usize| -> Option<u8> {
            if j + 2 < u.len() && u[j] == b'%' as u16 {
                Some((hex(*u.get(j + 1)?)? * 16 + hex(*u.get(j + 2)?)?) as u8)
            } else {
                None
            }
        };
        let Some(b0) = byte_at(i) else {
            return vm.throw(ErrKind::Uri, "URI malformed");
        };
        let n = if b0 < 0x80 {
            1
        } else if b0 & 0xE0 == 0xC0 {
            2
        } else if b0 & 0xF0 == 0xE0 {
            3
        } else if b0 & 0xF8 == 0xF0 {
            4
        } else {
            return vm.throw(ErrKind::Uri, "URI malformed");
        };
        let mut bytes = vec![b0];
        for k in 1..n {
            match byte_at(i + 3 * k) {
                Some(b) if b & 0xC0 == 0x80 => bytes.push(b),
                _ => return vm.throw(ErrKind::Uri, "URI malformed"),
            }
        }
        let Ok(st) = std::str::from_utf8(&bytes) else {
            return vm.throw(ErrKind::Uri, "URI malformed");
        };
        let ch = st.chars().next().unwrap();
        if keep_reserved && n == 1 && URI_RESERVED.contains(ch) {
            out.extend_from_slice(&u[i..i + 3]);
        } else {
            crate::lexer::push_utf16(&mut out, ch);
        }
        i += 3 * n;
    }
    Ok(Value::Str(JsStr::from_units(out)))
}

fn decode_uri_component(vm: &mut Vm, c: &Call) -> JsResult {
    decode(vm, c, false)
}

fn decode_uri(vm: &mut Vm, c: &Call) -> JsResult {
    decode(vm, c, true)
}

fn escape(vm: &mut Vm, c: &Call) -> JsResult {
    let s = vm.to_string(&c.arg(0))?;
    let mut out = String::new();
    for &u in s.units() {
        let ch = char::from_u32(u as u32).unwrap_or('\0');
        if u < 128 && (ch.is_ascii_alphanumeric() || "@*_+-./".contains(ch)) {
            out.push(ch);
        } else if u < 256 {
            out.push_str(&format!("%{u:02X}"));
        } else {
            out.push_str(&format!("%u{u:04X}"));
        }
        // ASCII only, so bytes are code units
        vm.check_string_len(out.len())?;
    }
    Ok(Value::str(&out))
}

fn unescape(vm: &mut Vm, c: &Call) -> JsResult {
    let s = vm.to_string(&c.arg(0))?;
    let u = s.units();
    let mut out = Vec::with_capacity(u.len());
    let hexn = |sl: &[u16]| -> Option<u16> {
        let mut v = 0u16;
        for &x in sl {
            v = v * 16 + char::from_u32(x as u32)?.to_digit(16)? as u16;
        }
        Some(v)
    };
    let mut i = 0;
    while i < u.len() {
        if u[i] == b'%' as u16 {
            if i + 6 <= u.len() && u[i + 1] == b'u' as u16 {
                if let Some(v) = hexn(&u[i + 2..i + 6]) {
                    out.push(v);
                    i += 6;
                    continue;
                }
            }
            if i + 3 <= u.len() {
                if let Some(v) = hexn(&u[i + 1..i + 3]) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(u[i]);
        i += 1;
    }
    Ok(Value::Str(JsStr::from_units(out)))
}

fn eval(vm: &mut Vm, c: &Call) -> JsResult {
    let Value::Str(s) = c.arg(0) else {
        return Ok(c.arg(0));
    };
    vm.indirect_eval(&s.to_rust())
}

fn queue_microtask(vm: &mut Vm, c: &Call) -> JsResult {
    let f = c.arg(0);
    if !vm.is_callable(&f) {
        return vm.type_error("queueMicrotask: argument is not a function");
    }
    vm.jobs.push_back(Job::Callback {
        f,
        args: Vec::new(),
    });
    Ok(Value::Undefined)
}

/// Format console arguments (with %s %d %i %f %o %O %c in the first string).
pub fn format_args(vm: &mut Vm, args: &[Value]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut rest = args;
    if let Some(Value::Str(f)) = args.first() {
        if args.len() > 1 && f.to_rust().contains('%') {
            let fs = f.to_rust();
            let mut out = String::new();
            let mut it = fs.chars().peekable();
            let mut k = 1;
            while let Some(ch) = it.next() {
                if ch == '%' {
                    match it.peek().copied() {
                        Some(spec @ ('s' | 'd' | 'i' | 'f' | 'o' | 'O' | 'j' | 'c')) => {
                            it.next();
                            let a = args.get(k).cloned();
                            k += 1;
                            match (spec, a) {
                                (_, None) => {
                                    out.push('%');
                                    out.push(spec);
                                }
                                ('c', _) => {}
                                ('d' | 'i', Some(v)) => {
                                    let n = vm.to_number(&v).unwrap_or(f64::NAN);
                                    out.push_str(&crate::numfmt::to_js_string(n.trunc()));
                                }
                                ('f', Some(v)) => {
                                    let n = vm.to_number(&v).unwrap_or(f64::NAN);
                                    out.push_str(&crate::numfmt::to_js_string(n));
                                }
                                ('s', Some(v)) => {
                                    let s = if let Value::Str(s) = &v {
                                        s.to_rust()
                                    } else {
                                        vm.inspect(&v, 1)
                                    };
                                    out.push_str(&s);
                                }
                                (_, Some(v)) => out.push_str(&vm.inspect(&v, 1)),
                            }
                            continue;
                        }
                        Some('%') => {
                            it.next();
                            out.push('%');
                            continue;
                        }
                        _ => {}
                    }
                }
                out.push(ch);
            }
            parts.push(out);
            rest = &args[k.min(args.len())..];
        }
    }
    for a in rest {
        parts.push(vm.inspect(a, 0));
    }
    parts.join(" ")
}

fn console_level(vm: &mut Vm, c: &Call) -> &'static str {
    match &vm.heap.get(c.callee).kind {
        crate::object::Kind::Native(n) => match &n.data {
            Value::Str(s) if s.eq_str("warn") => "warn",
            Value::Str(s) if s.eq_str("error") => "error",
            Value::Str(s) if s.eq_str("debug") => "debug",
            Value::Str(s) if s.eq_str("info") => "info",
            _ => "log",
        },
        _ => "log",
    }
}

fn console_log(vm: &mut Vm, c: &Call) -> JsResult {
    let level = console_level(vm, c);
    let s = format_args(vm, c.args);
    (vm.host.console)(level, &s);
    Ok(Value::Undefined)
}

fn console_trace(vm: &mut Vm, c: &Call) -> JsResult {
    let s = format_args(vm, c.args);
    let t = vm.stack_trace();
    (vm.host.console)("debug", &format!("Trace: {s}{t}"));
    Ok(Value::Undefined)
}

fn console_assert(vm: &mut Vm, c: &Call) -> JsResult {
    if !truthy(&c.arg(0)) {
        let s = format_args(vm, c.args.get(1..).unwrap_or(&[]));
        (vm.host.console)(
            "error",
            &format!(
                "Assertion failed{}{s}",
                if s.is_empty() { "" } else { ": " }
            ),
        );
    }
    Ok(Value::Undefined)
}

thread_local! {
    static TIMERS: RefCell<HashMap<String, f64>> = RefCell::new(HashMap::new());
    static COUNTS: RefCell<HashMap<String, u64>> = RefCell::new(HashMap::new());
}

fn label(vm: &mut Vm, c: &Call) -> String {
    if c.arg(0).is_undefined() {
        "default".into()
    } else {
        vm.display(&c.arg(0))
    }
}

fn console_time(vm: &mut Vm, c: &Call) -> JsResult {
    let l = label(vm, c);
    let now = (vm.host.now)();
    TIMERS.with(|t| t.borrow_mut().insert(l, now));
    Ok(Value::Undefined)
}

fn console_time_end(vm: &mut Vm, c: &Call) -> JsResult {
    let l = label(vm, c);
    let now = (vm.host.now)();
    let start = TIMERS.with(|t| t.borrow_mut().remove(&l));
    if let Some(s) = start {
        (vm.host.console)("log", &format!("{l}: {:.3}ms", now - s));
    }
    Ok(Value::Undefined)
}

fn console_count(vm: &mut Vm, c: &Call) -> JsResult {
    let l = label(vm, c);
    let n = COUNTS.with(|t| {
        let mut m = t.borrow_mut();
        let e = m.entry(l.clone()).or_insert(0);
        *e += 1;
        *e
    });
    (vm.host.console)("log", &format!("{l}: {n}"));
    Ok(Value::Undefined)
}

fn noop(_vm: &mut Vm, _c: &Call) -> JsResult {
    Ok(Value::Undefined)
}

pub fn install(vm: &mut Vm) {
    let g = vm.global;
    vm.constant(g, "NaN", Value::Num(f64::NAN));
    vm.constant(g, "Infinity", Value::Num(f64::INFINITY));
    vm.constant(g, "undefined", Value::Undefined);
    let fns: [(&str, u32, crate::vm::NativeFn); 11] = [
        ("isNaN", 1, is_nan),
        ("isFinite", 1, is_finite),
        ("encodeURIComponent", 1, encode_uri_component),
        ("encodeURI", 1, encode_uri),
        ("decodeURIComponent", 1, decode_uri_component),
        ("decodeURI", 1, decode_uri),
        ("escape", 1, escape),
        ("unescape", 1, unescape),
        ("eval", 1, eval),
        ("queueMicrotask", 1, queue_microtask),
        ("print", 1, console_log),
    ];
    for (n, l, f) in fns {
        let m = vm.method(g, n, l, f);
        if n == "eval" {
            vm.realm.eval_fn = m;
        }
    }
    let con = vm.new_object();
    for lvl in [
        "log", "info", "warn", "error", "debug", "dir", "dirxml", "table",
    ] {
        let data = Value::str(match lvl {
            "dir" | "dirxml" | "table" => "log",
            l => l,
        });
        let f = vm.native_with_data(lvl, 0, console_log, data);
        vm.hidden(con, lvl, Value::Obj(f));
    }
    vm.method(con, "trace", 0, console_trace);
    vm.method(con, "assert", 0, console_assert);
    vm.method(con, "time", 0, console_time);
    vm.method(con, "timeEnd", 0, console_time_end);
    vm.method(con, "timeLog", 0, console_time_end);
    vm.method(con, "count", 0, console_count);
    for n in [
        "group",
        "groupCollapsed",
        "groupEnd",
        "clear",
        "profile",
        "profileEnd",
        "timeStamp",
        "countReset",
    ] {
        vm.method(con, n, 0, noop);
    }
    vm.to_string_tag(con, "console");
    vm.hidden(g, "console", Value::Obj(con));
}
