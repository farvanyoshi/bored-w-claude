//! %IteratorPrototype%, the built-in iterator prototypes and generators.

use crate::object::*;
use crate::value::*;
use crate::vm::{Call, JsResult, ResumeMode, Vm};

impl Vm {
    /// CreateIterResultObject.
    pub fn iter_result(&mut self, value: Value, done: bool) -> Value {
        let o = self.new_object();
        let (vk, dk) = (self.names.value.clone(), self.names.done.clone());
        let ob = self.heap.get_mut(o);
        ob.props.insert(vk, Prop::data(value, WEC));
        ob.props.insert(dk, Prop::data(Value::Bool(done), WEC));
        Value::Obj(o)
    }
}

fn return_this(_vm: &mut Vm, c: &Call) -> JsResult {
    Ok(c.this.clone())
}

/// `next` of array, string, Map and Set iterators.
fn builtin_next(vm: &mut Vm, c: &Call) -> JsResult {
    let Some(o) = c
        .this
        .as_obj()
        .filter(|o| matches!(vm.heap.get(*o).kind, Kind::Iter(_)))
    else {
        return vm.type_error("next method called on incompatible receiver");
    };
    match vm.iter_step(o)? {
        Some(v) => Ok(vm.iter_result(v, false)),
        None => Ok(vm.iter_result(Value::Undefined, true)),
    }
}

fn this_gen(vm: &mut Vm, c: &Call) -> Result<ObjRef, Value> {
    match c.this.as_obj() {
        Some(o) if matches!(&vm.heap.get(o).kind, Kind::Generator(g) if !g.is_async) => Ok(o),
        _ => vm.type_error("next method called on incompatible receiver"),
    }
}

fn gen_next(vm: &mut Vm, c: &Call) -> JsResult {
    let g = this_gen(vm, c)?;
    let (v, done) = vm.resume(g, c.arg(0), ResumeMode::Next)?;
    Ok(vm.iter_result(v, done))
}

fn gen_return(vm: &mut Vm, c: &Call) -> JsResult {
    let g = this_gen(vm, c)?;
    let (v, done) = vm.resume(g, c.arg(0), ResumeMode::Return)?;
    Ok(vm.iter_result(v, done))
}

fn gen_throw(vm: &mut Vm, c: &Call) -> JsResult {
    let g = this_gen(vm, c)?;
    let (v, done) = vm.resume(g, c.arg(0), ResumeMode::Throw)?;
    Ok(vm.iter_result(v, done))
}

pub fn install(vm: &mut Vm) {
    let ip = vm.realm.iterator_proto;
    let it = vm.sym.iterator.clone();
    vm.method_sym(ip, it, "[Symbol.iterator]", 0, return_this);
    for (p, tag) in [
        (vm.realm.array_iter_proto, "Array Iterator"),
        (vm.realm.string_iter_proto, "String Iterator"),
        (vm.realm.map_iter_proto, "Map Iterator"),
        (vm.realm.set_iter_proto, "Set Iterator"),
        (vm.realm.regexp_string_iter_proto, "RegExp String Iterator"),
    ] {
        vm.method(p, "next", 0, builtin_next);
        vm.to_string_tag(p, tag);
    }
    let gp = vm.realm.generator_proto;
    vm.method(gp, "next", 1, gen_next);
    vm.method(gp, "return", 1, gen_return);
    vm.method(gp, "throw", 1, gen_throw);
    vm.to_string_tag(gp, "Generator");
    // GeneratorFunction.prototype.prototype === %GeneratorPrototype%
    let gfp = vm.realm.generator_function_proto;
    let pk = vm.names.prototype.clone();
    vm.heap
        .get_mut(gfp)
        .props
        .insert(pk, Prop::data(Value::Obj(gp), CONFIGURABLE));
    vm.to_string_tag(gfp, "GeneratorFunction");
    let afp = vm.realm.async_function_proto;
    vm.to_string_tag(afp, "AsyncFunction");
}
