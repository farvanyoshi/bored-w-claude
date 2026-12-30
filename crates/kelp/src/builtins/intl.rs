//! `Intl` is written in `intl.js`, which is compiled and run on first use:
//! `Vm::new` only pays for a lazy global accessor. Each locale's table is one
//! line of `intl_data.txt` (`tools/gen_intl.js`), parsed when first asked
//! for. The collation shared with `localeCompare` is here.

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
                let bytes = cs_codec::zlib::decompress_limit(
                    include_bytes!(concat!(env!("OUT_DIR"), "/intl_js.z")),
                    1 << 20,
                )
                .expect("intl.js zlib");
                let text = std::str::from_utf8(&bytes).expect("intl.js utf-8");
                let prog = crate::parser::parse(text)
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
    vm.method(h, "data", 1, data_native);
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

/// Primary weights (group, number length, letter, place after that letter),
/// accents by position (later ones weigh less) and case.
#[derive(Default)]
struct Keys {
    primary: Vec<(u8, usize, char, u8)>,
    accents: Vec<(usize, char)>,
    upper: Vec<bool>,
}

/// The letters a language sorts as letters of their own:
/// (lower case, the letter they follow, their place after it).
fn tailoring(lang: &str) -> &'static [(char, char, u8)] {
    match lang {
        "sv" | "fi" => &[
            ('å', 'z', 1),
            ('ä', 'z', 2),
            ('æ', 'z', 3),
            ('ö', 'z', 4),
            ('ø', 'z', 5),
        ],
        "da" | "nb" | "no" => &[('æ', 'z', 1), ('ø', 'z', 2), ('å', 'z', 3)],
        "es" => &[('ñ', 'n', 1)],
        "pl" => &[
            ('ą', 'a', 1),
            ('ć', 'c', 1),
            ('ę', 'e', 1),
            ('ł', 'l', 1),
            ('ń', 'n', 1),
            ('ó', 'o', 1),
            ('ś', 's', 1),
            ('ź', 'z', 1),
            ('ż', 'z', 2),
        ],
        "tr" => &[
            ('ç', 'c', 1),
            ('ğ', 'g', 1),
            ('ı', 'h', 1),
            ('ö', 'o', 1),
            ('ş', 's', 1),
            ('ü', 'u', 1),
        ],
        _ => &[],
    }
}

/// Letters without a decomposition that sort with their relatives.
fn expansion(c: char) -> Option<&'static str> {
    Some(match c {
        'ß' => "ss",
        'æ' => "ae",
        'œ' => "oe",
        'ø' => "o",
        'ł' => "l",
        'đ' => "d",
        _ => return None,
    })
}

fn keys(s: &[u16], numeric: bool, ignore_punctuation: bool, lang: &str) -> Keys {
    let mut k = Keys::default();
    let own = tailoring(lang);
    let form = if own.is_empty() { Form::Nfd } else { Form::Nfc };
    let text = normalize(s, form);
    let mut chars = char::decode_utf16(text)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .peekable();
    // What a composed letter that isn't tailored decomposes to.
    let mut rest = std::collections::VecDeque::new();
    loop {
        let c = match rest.pop_front() {
            Some(c) => c,
            None => {
                let Some(c) = chars.next() else { break };
                // Turkish has a dotted and a dotless i.
                let lower = match (lang, c) {
                    ("tr", 'I') => 'ı',
                    ("tr", 'İ') => 'i',
                    _ => c.to_lowercase().next().unwrap_or(c),
                };
                if let Some(&(_, after, place)) = own.iter().find(|t| t.0 == lower) {
                    k.upper.push(c.is_uppercase());
                    k.primary.push((2, 0, after, place));
                    continue;
                }
                if c == 'ı' {
                    // Its own letter, just after i.
                    k.upper.push(false);
                    k.primary.push((2, 0, 'i', 1));
                    continue;
                }
                if own.is_empty() {
                    c
                } else {
                    let mut buf = [0; 2];
                    let parts = normalize(c.encode_utf16(&mut buf), Form::Nfd);
                    rest.extend(char::decode_utf16(parts).filter_map(Result::ok));
                    rest.pop_front().unwrap_or(c)
                }
            }
        };
        if ('\u{300}'..='\u{36f}').contains(&c) {
            k.accents.push((usize::MAX - k.primary.len(), c));
        } else if numeric && c.is_ascii_digit() {
            let mut n = String::from(c);
            while let Some(d) = chars.next_if(char::is_ascii_digit) {
                n.push(d);
            }
            let n = n.trim_start_matches('0');
            k.primary.push((1, n.len(), '0', 0));
            k.primary.extend(n.chars().map(|d| (1, 0, d, 0)));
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
            for l in c.to_lowercase() {
                match expansion(l) {
                    Some(e) => {
                        // Weighs as an accent, so "ss" comes before "ß".
                        k.accents.push((usize::MAX - k.primary.len(), l));
                        k.primary.extend(e.chars().map(|x| (group, 0, x, 0)));
                    }
                    None => k.primary.push((group, 0, l, 0)),
                }
            }
        }
    }
    k
}

#[inline]
fn ascii_weight(u: u16) -> (u8, u8, bool) {
    let b = u as u8;
    if b.is_ascii_alphabetic() {
        (2, b.to_ascii_lowercase(), b.is_ascii_uppercase())
    } else if b.is_ascii_digit() {
        (1, b, false)
    } else {
        (0, b, false)
    }
}

/// Zero-allocation fast path for ASCII strings (and early exit on an ASCII
/// primary difference when `lang` has no tailoring). Returns `None` if a
/// non-ASCII unit appears before the order is determined.
fn collate_ascii(
    a: &[u16],
    b: &[u16],
    level: u8,
    ignore_punctuation: bool,
    upper_first: bool,
    has_tailoring: bool,
) -> Option<Ordering> {
    let (mut ia, mut ib) = (0, 0);
    let mut case_diff: Option<Ordering> = None;
    loop {
        while ia < a.len() && a[ia] < 128 && ignore_punctuation && ascii_weight(a[ia]).0 == 0 {
            ia += 1;
        }
        while ib < b.len() && b[ib] < 128 && ignore_punctuation && ascii_weight(b[ib]).0 == 0 {
            ib += 1;
        }
        match (a.get(ia), b.get(ib)) {
            (Some(&ua), Some(&ub)) if ua < 128 && ub < 128 => {
                let (ga, la, up_a) = ascii_weight(ua);
                let (gb, lb, up_b) = ascii_weight(ub);
                let p = (ga, la).cmp(&(gb, lb));
                if p != Ordering::Equal {
                    if has_tailoring
                        && !(a[ia + 1..].iter().all(|&u| u < 128)
                            && b[ib + 1..].iter().all(|&u| u < 128))
                    {
                        return None;
                    }
                    return Some(p);
                }
                if case_diff.is_none() && up_a != up_b {
                    case_diff = Some(up_a.cmp(&up_b));
                }
                ia += 1;
                ib += 1;
            }
            (None, None) => {
                if level >= 2 {
                    let c = case_diff.unwrap_or(Ordering::Equal);
                    return Some(if upper_first { c.reverse() } else { c });
                }
                return Some(Ordering::Equal);
            }
            (Some(&ua), None) if ua < 128 => {
                if has_tailoring && !a[ia + 1..].iter().all(|&u| u < 128) {
                    return None;
                }
                return Some(Ordering::Greater);
            }
            (None, Some(&ub)) if ub < 128 => {
                if has_tailoring && !b[ib + 1..].iter().all(|&u| u < 128) {
                    return None;
                }
                return Some(Ordering::Less);
            }
            _ => return None,
        }
    }
}

/// Approximate collation: root order plus `lang`'s own letters. `level` is
/// the sensitivity: 0 base, 1 accent, 2 case, 3 variant.
pub fn collate(
    a: &[u16],
    b: &[u16],
    numeric: bool,
    level: u8,
    ignore_punctuation: bool,
    upper_first: bool,
    lang: &str,
) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    if !numeric && lang != "tr" {
        if let Some(ord) = collate_ascii(
            a,
            b,
            level,
            ignore_punctuation,
            upper_first,
            !tailoring(lang).is_empty(),
        ) {
            return ord;
        }
    }
    collate_slow(a, b, numeric, level, ignore_punctuation, upper_first, lang)
}

fn collate_slow(
    a: &[u16],
    b: &[u16],
    numeric: bool,
    level: u8,
    ignore_punctuation: bool,
    upper_first: bool,
    lang: &str,
) -> Ordering {
    let a = keys(a, numeric, ignore_punctuation, lang);
    let b = keys(b, numeric, ignore_punctuation, lang);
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
    let lang = vm.to_string(&c.arg(6))?.to_rust();
    let ord = collate(
        a.units(),
        b.units(),
        matches!(c.arg(2), Value::Bool(true)),
        vm.to_integer(&c.arg(3))? as u8,
        matches!(c.arg(4), Value::Bool(true)),
        matches!(c.arg(5), Value::Bool(true)),
        &lang,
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

/// A locale's line of `intl_data.txt`: JSON, or undefined.
fn data_native(vm: &mut Vm, c: &Call) -> JsResult {
    let bytes = cs_codec::zlib::decompress_limit(
        include_bytes!(concat!(env!("OUT_DIR"), "/intl_data.z")),
        1 << 20,
    )
    .expect("intl_data zlib");
    let data = std::str::from_utf8(&bytes).expect("intl_data utf-8");
    let tag = vm.to_string(&c.arg(0))?.to_rust();
    let line = data
        .lines()
        .find_map(|l| l.strip_prefix(tag.as_str())?.strip_prefix('\t'));
    Ok(line.map_or(Value::Undefined, |l| Value::Str(JsStr::new(l))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_fast_path_matches_slow_path() {
        let samples = [
            "",
            "a",
            "A",
            "b",
            "ab",
            "aB",
            "Ab",
            "0",
            "9",
            "10",
            "2",
            "a-b",
            "ab",
            "a_b",
            "a b",
            "!",
            "~",
            "Hello, World!",
            "hello, world!",
            "a\u{0300}b",
            "a\u{030a}b",
            "ab\u{00e9}",
            "ac\u{00e9}",
            "caf\u{00e9}",
            "cafe\u{0301}",
            "I",
            "i",
            "\u{0131}",
        ];
        let u16s: Vec<Vec<u16>> = samples.iter().map(|s| s.encode_utf16().collect()).collect();
        for lang in ["", "en", "sv", "da", "es", "pl", "tr"] {
            for &ignore_p in &[false, true] {
                for &upper_f in &[false, true] {
                    for level in 0..=3 {
                        for (i, a) in u16s.iter().enumerate() {
                            for (j, b) in u16s.iter().enumerate() {
                                let fast = collate(a, b, false, level, ignore_p, upper_f, lang);
                                let slow =
                                    collate_slow(a, b, false, level, ignore_p, upper_f, lang);
                                assert_eq!(
                                    fast, slow,
                                    "mismatch for {:?} vs {:?} (lang={lang}, level={level}, ignore_p={ignore_p}, upper_f={upper_f})",
                                    samples[i], samples[j]
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}
