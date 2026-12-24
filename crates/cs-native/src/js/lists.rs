//! `NodeList` and `HTMLCollection`. A live list has a function that finds
//! its nodes, called again when the list is read after the document
//! changed; a static one only has its nodes.

use std::any::Any;

use kelp::{Call, HostData, JsResult, Kind, ObjRef, Object, Value, Vm};

use super::natives::doc;

struct List {
    items: Vec<Value>,
    find: Option<ObjRef>,
    /// `Document::version` when `items` were found.
    found_at: Option<u64>,
}

impl HostData for List {
    fn trace(&self, out: &mut Vec<ObjRef>) {
        out.extend(self.items.iter().filter_map(|v| v.as_obj()));
        out.extend(self.find);
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn class_name(&self) -> &'static str {
        "NodeList"
    }
    fn items(&self) -> Option<&[Value]> {
        Some(&self.items)
    }
}

fn list_mut(vm: &mut Vm, o: ObjRef) -> Option<&mut List> {
    match &mut vm.heap.get_mut(o).kind {
        Kind::Host(h) => h.as_any_mut().downcast_mut(),
        _ => None,
    }
}

fn refresh(vm: &mut Vm, o: ObjRef) {
    let now = Some(doc(vm).version);
    let Some(l) = list_mut(vm, o) else { return };
    let Some(find) = l.find.filter(|_| l.found_at != now) else {
        return;
    };
    // also keeps `find` from asking for this list again
    l.found_at = now;
    let found = vm.call(&Value::Obj(find), Value::Undefined, &[]);
    let items = found.map(|v| vm.array_items(&v)).unwrap_or_default();
    if let Some(l) = list_mut(vm, o) {
        l.items = items;
    }
}

/// `list(proto, find)`: a live list of what `find()` returns, or a static
/// one if `find` is an array.
fn n_list(vm: &mut Vm, c: &Call) -> JsResult {
    let is_fn = c.arg(1).as_obj().filter(|&f| vm.heap.get(f).is_callable());
    let list = List {
        items: vm.array_items(&c.arg(1)),
        find: is_fn,
        found_at: None,
    };
    let kind = Kind::Host(Box::new(list));
    Ok(Value::Obj(vm.alloc(Object::new(c.arg(0).as_obj(), kind))))
}

/// `listLen(list)`; undefined for anything else.
fn n_list_len(vm: &mut Vm, c: &Call) -> JsResult {
    let items = c.arg(0).as_obj().and_then(|o| vm.list_items(o));
    Ok(items.map_or(Value::Undefined, |l| Value::Num(l.len() as f64)))
}

pub(super) fn install(vm: &mut Vm, o: ObjRef) {
    vm.fresh_list = Some(refresh);
    vm.method(o, "list", 2, n_list);
    vm.method(o, "listLen", 1, n_list_len);
}
