//! %IteratorPrototype%, the built-in iterator prototypes and generators.

use crate::object::*;
use crate::value::*;
use crate::builtins::function::dynamic_function;
use crate::vm::{Call, JsResult, NativeFn, ResumeMode, Vm};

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

// ------------------------------------------------------------ async generators
//
// Each call to next/return/throw queues a request with its own promise.
// The driver resumes the generator for the request at the front; a
// `yield` or completion settles that request's promise and the next one
// is served, while an `await` leaves the request pending until the
// awaited promise settles (then `async_gen_resume` runs from that job).

impl Vm {
    fn async_gen(&mut self, g: ObjRef) -> &mut Generator {
        match &mut self.heap.get_mut(g).kind {
            Kind::Generator(gen) => gen,
            _ => unreachable!(),
        }
    }

    fn settle_front(&mut self, g: ObjRef, r: Result<(Value, bool), Value>) {
        let Some((_, _, p)) = self.async_gen(g).queue.pop_front() else {
            return;
        };
        match r {
            Ok((v, done)) => {
                let res = self.iter_result(v, done);
                self.resolve_promise(p, res);
            }
            Err(e) => self.reject_promise(p, e),
        }
    }

    /// Resume an async generator for the request at the front of its queue.
    pub fn async_gen_resume(&mut self, g: ObjRef, v: Value, mode: ResumeMode) {
        self.async_gen(g).awaiting = false;
        let r = self.resume(g, v, mode);
        if self.terminating {
            return;
        }
        if matches!(r, Ok((_, false))) && self.async_gen(g).awaiting {
            return;
        }
        self.settle_front(g, r);
        self.async_gen_drain(g);
    }

    /// The awaited value of a `return(v)` request settled.
    pub fn async_gen_return_settled(
        &mut self,
        g: ObjRef,
        suspended: bool,
        v: Value,
        rejected: bool,
    ) {
        if suspended {
            let mode = if rejected {
                ResumeMode::Throw
            } else {
                ResumeMode::Return
            };
            return self.async_gen_resume(g, v, mode);
        }
        self.async_gen(g).awaiting = false;
        let r = if rejected { Err(v) } else { Ok((v, true)) };
        self.settle_front(g, r);
        self.async_gen_drain(g);
    }

    /// Serve queued requests while the generator isn't running or awaiting.
    pub fn async_gen_drain(&mut self, g: ObjRef) {
        loop {
            let gen = self.async_gen(g);
            if gen.state == GenState::Running || gen.awaiting {
                return;
            }
            let Some(&(kind, ref val, _)) = gen.queue.front() else {
                return;
            };
            let val = val.clone();
            let mode = match kind {
                0 => ResumeMode::Next,
                1 => ResumeMode::Throw,
                _ => ResumeMode::Return,
            };
            if gen.state == GenState::Start && mode != ResumeMode::Next {
                gen.state = GenState::Done;
                gen.frame = None;
            }
            let suspended = gen.state == GenState::Suspended;
            if mode == ResumeMode::Return {
                // the value is awaited before it is returned (or, from a
                // `yield`, thrown at it when the await rejects)
                self.async_gen(g).awaiting = true;
                match self.promise_resolve(val) {
                    Ok(p) => {
                        let r = Reaction {
                            kind: ReactionKind::ReturnAwait {
                                coroutine: g,
                                suspended,
                            },
                        };
                        self.add_reactions(p, r.clone(), r);
                        return;
                    }
                    Err(e) => {
                        self.async_gen(g).awaiting = false;
                        if suspended {
                            return self.async_gen_resume(g, e, ResumeMode::Throw);
                        }
                        self.settle_front(g, Err(e));
                        continue;
                    }
                }
            }
            if gen.state == GenState::Done {
                let r = match mode {
                    ResumeMode::Next => Ok((Value::Undefined, true)),
                    _ => Err(val),
                };
                self.settle_front(g, r);
                continue;
            }
            return self.async_gen_resume(g, val, mode);
        }
    }
}

fn async_gen_request(vm: &mut Vm, c: &Call, kind: u8) -> JsResult {
    let p = vm.new_promise();
    let g = match &c.this {
        Value::Obj(o) if matches!(&vm.heap.get(*o).kind, Kind::Generator(g) if g.is_async && g.promise.is_none()) => {
            *o
        }
        _ => {
            let e = vm.error(
                crate::vm::ErrKind::Type,
                "AsyncGenerator method called on incompatible receiver",
            );
            vm.reject_promise(p, e);
            return Ok(Value::Obj(p));
        }
    };
    vm.async_gen(g).queue.push_back((kind, c.arg(0), p));
    vm.async_gen_drain(g);
    Ok(Value::Obj(p))
}

fn async_gen_next(vm: &mut Vm, c: &Call) -> JsResult {
    async_gen_request(vm, c, 0)
}

fn async_gen_throw(vm: &mut Vm, c: &Call) -> JsResult {
    async_gen_request(vm, c, 1)
}

fn async_gen_return(vm: &mut Vm, c: &Call) -> JsResult {
    async_gen_request(vm, c, 2)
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

    // %AsyncIteratorPrototype% and async generators
    let op = vm.realm.object_proto;
    let aip = vm.new_object_with_proto(Some(op));
    let ai = vm.sym.async_iterator.clone();
    vm.method_sym(aip, ai, "[Symbol.asyncIterator]", 0, return_this);
    let agp = vm.realm.async_generator_proto;
    vm.heap.get_mut(agp).proto = Some(aip);
    vm.method(agp, "next", 1, async_gen_next);
    vm.method(agp, "return", 1, async_gen_return);
    vm.method(agp, "throw", 1, async_gen_throw);
    vm.to_string_tag(agp, "AsyncGenerator");
    let agfp = vm.realm.async_generator_function_proto;
    let pk = vm.names.prototype.clone();
    vm.heap
        .get_mut(agfp)
        .props
        .insert(pk, Prop::data(Value::Obj(agp), CONFIGURABLE));
    vm.to_string_tag(agfp, "AsyncGeneratorFunction");
    // the constructors behind `function*`, `async function` and
    // `async function*`: each one's prototype points back to it, and the
    // two generator prototypes point back to their functions' prototype
    let ck = vm.names.constructor.clone();
    let fc = vm.realm.function_ctor;
    let ctors: [(&str, NativeFn, ObjRef, Option<ObjRef>); 3] = [
        ("GeneratorFunction", generator_function_ctor, gfp, Some(gp)),
        ("AsyncFunction", async_function_ctor, afp, None),
        (
            "AsyncGeneratorFunction",
            async_generator_function_ctor,
            agfp,
            Some(agp),
        ),
    ];
    for (name, f, proto, instances) in ctors {
        let ctor = vm.make_ctor(name, 1, f, proto);
        vm.heap.get_mut(ctor).proto = Some(fc);
        let back = |v| Prop::data(Value::Obj(v), CONFIGURABLE);
        vm.heap
            .get_mut(proto)
            .props
            .insert(ck.clone(), back(ctor));
        if let Some(i) = instances {
            vm.heap.get_mut(i).props.insert(ck.clone(), back(proto));
        }
    }
}

fn generator_function_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    let proto = vm.realm.generator_function_proto;
    dynamic_function(vm, c, "function*", proto)
}

fn async_function_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    let proto = vm.realm.async_function_proto;
    dynamic_function(vm, c, "async function", proto)
}

fn async_generator_function_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    let proto = vm.realm.async_generator_function_proto;
    dynamic_function(vm, c, "async function*", proto)
}
