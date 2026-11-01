//! Regular expressions. (The backtracking matcher arrives with M7; for now
//! RegExp objects carry their source and flags.)

use crate::object::*;
use crate::value::*;
use crate::vm::{ErrKind, Vm};

#[derive(Debug)]
pub struct RegExpObj {
    pub source: JsStr,
    pub flags: JsStr,
}

pub fn new_regexp(
    vm: &mut Vm,
    source: JsStr,
    flags: JsStr,
    proto: Option<ObjRef>,
) -> Result<ObjRef, Value> {
    let fl = flags.to_rust();
    let mut seen = String::new();
    for c in fl.chars() {
        if !"dgimsuyv".contains(c) || seen.contains(c) {
            return vm.throw(
                ErrKind::Syntax,
                format!("Invalid regular expression flags '{fl}'"),
            );
        }
        seen.push(c);
    }
    let p = proto.unwrap_or(vm.realm.regexp_proto);
    let o = vm.alloc(Object::new(
        Some(p),
        Kind::RegExp(Box::new(RegExpObj { source, flags })),
    ));
    let k = vm.names.last_index.clone();
    vm.heap
        .get_mut(o)
        .props
        .insert(k, Prop::data(Value::Num(0.0), WRITABLE));
    Ok(o)
}
