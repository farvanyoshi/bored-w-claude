//! `Intl` (en-US only) is written in `intl.js`, which is compiled and run
//! on first use: `Vm::new` only pays for a lazy global accessor. The
//! collation shared with `localeCompare` is here.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::rc::Rc;

use crate::bytecode::Code;
use crate::normalize::{normalize, Form};
use crate::object::*;
use crate::value::*;
use crate::vm::{Call, JsResult, Vm};

thread_local! {
    /// Compiled once per thread and shared by every Vm on it.
    static CODE: RefCell<Option<Rc<Code>>> = const { RefCell::new(None) };
}

fn compiled() -> Rc<Code> {
    CODE.with(|c| {
        c.borrow_mut()
            .get_or_insert_with(|| {
                let prog = crate::parser::parse(include_str!("../intl.js"))
                    .unwrap_or_else(|e| panic!("kelp intl: {}:{}: {}", e.line, e.col, e.msg));
                // The prelude's file name: these print as native code.
                crate::compiler::compile_program(&prog, crate::prelude::FILE, true)
                    .unwrap_or_else(|e| panic!("kelp intl: line {}: {}", e.line, e.msg))
            })
            .clone()
    })
}

/// The object `intl.js` returns, made on first use.
fn hooks(vm: &mut Vm) -> Result<Value, Value> {
    // Object 0 is one of the first intrinsics: never the hooks.
    if vm.realm.intl_hooks.0 != 0 {
        return Ok(Value::Obj(vm.realm.intl_hooks));
    }
    let f = vm.run_code(compiled())?;
    let h = vm.new_object();
    vm.method(h, "collate", 6, collate_native);
    vm.method(h, "zone", 2, zone_native);
    let r = vm.call(&f, Value::Undefined, &[Value::Obj(h)])?;
    if let Value::Obj(o) = r {
        vm.realm.intl_hooks = o;
    }
    Ok(r)
}

/// Call one of the functions `intl.js` provides to other builtins.
pub fn delegate(vm: &mut Vm, name: &str, args: &[Value]) -> JsResult {
    let h = hooks(vm)?;
    let f = vm.get_str(&h, name)?;
    vm.call(&f, Value::Undefined, args)
}

fn define_global(vm: &mut Vm, v: Value) {
    let g = vm.global;
    vm.heap
        .get_mut(g)
        .props
        .insert(PropKey::Str(JsStr::new("Intl")), Prop::data(v, WC));
}

fn get_intl(vm: &mut Vm, _c: &Call) -> JsResult {
    let h = hooks(vm)?;
    let intl = vm.get_str(&h, "intl")?;
    define_global(vm, intl.clone());
    Ok(intl)
}

fn set_intl(vm: &mut Vm, c: &Call) -> JsResult {
    define_global(vm, c.arg(0));
    Ok(Value::Undefined)
}

pub fn install(vm: &mut Vm) {
    let g = vm.global;
    vm.getter(g, "Intl", get_intl, Some(set_intl));
}

/// Primary weights (group, number length, letter), accents by position
/// (later ones weigh less) and case.
#[derive(Default)]
struct Keys {
    primary: Vec<(u8, usize, char)>,
    accents: Vec<(usize, char)>,
    upper: Vec<bool>,
}

fn keys(s: &[u16], numeric: bool, ignore_punctuation: bool) -> Keys {
    let mut k = Keys::default();
    let mut chars = char::decode_utf16(normalize(s, Form::Nfd))
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .peekable();
    while let Some(c) = chars.next() {
        if ('\u{300}'..='\u{36f}').contains(&c) {
            k.accents.push((usize::MAX - k.primary.len(), c));
        } else if numeric && c.is_ascii_digit() {
            let mut n = String::from(c);
            while let Some(d) = chars.next_if(char::is_ascii_digit) {
                n.push(d);
            }
            let n = n.trim_start_matches('0');
            k.primary.push((1, n.len(), '0'));
            k.primary.extend(n.chars().map(|d| (1, 0, d)));
        } else {
            // Punctuation and space, then digits, then letters.
            let group = if c.is_alphabetic() {
                2
            } else {
                u8::from(c.is_numeric())
            };
            if group == 0 && ignore_punctuation {
                continue;
            }
            k.upper.push(c.is_uppercase());
            k.primary.extend(c.to_lowercase().map(|l| (group, 0, l)));
        }
    }
    k
}

/// Approximate root collation. `level` is the sensitivity: 0 base,
/// 1 accent, 2 case, 3 variant.
pub fn collate(
    a: &[u16],
    b: &[u16],
    numeric: bool,
    level: u8,
    ignore_punctuation: bool,
    upper_first: bool,
) -> Ordering {
    let a = keys(a, numeric, ignore_punctuation);
    let b = keys(b, numeric, ignore_punctuation);
    let mut ord = a.primary.cmp(&b.primary);
    if level == 1 || level == 3 {
        ord = ord.then_with(|| a.accents.cmp(&b.accents));
    }
    if level >= 2 {
        let case = a.upper.cmp(&b.upper);
        ord = ord.then(if upper_first { case.reverse() } else { case });
    }
    ord
}

fn collate_native(vm: &mut Vm, c: &Call) -> JsResult {
    let a = vm.to_string(&c.arg(0))?;
    let b = vm.to_string(&c.arg(1))?;
    let ord = collate(
        a.units(),
        b.units(),
        matches!(c.arg(2), Value::Bool(true)),
        vm.to_integer(&c.arg(3))? as u8,
        matches!(c.arg(4), Value::Bool(true)),
        matches!(c.arg(5), Value::Bool(true)),
    );
    Ok(Value::Num(f64::from(ord as i8)))
}

/// The minutes east of UTC of an IANA zone at a time, or undefined.
fn zone_native(vm: &mut Vm, c: &Call) -> JsResult {
    let name = vm.to_string(&c.arg(0))?.to_rust();
    let ms = vm.to_number(&c.arg(1))?;
    Ok(match crate::tzif::offset_minutes(&name, ms) {
        Some(m) => Value::Num(m as f64),
        None => Value::Undefined,
    })
}
