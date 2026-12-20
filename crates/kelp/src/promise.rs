//! Promises: states, reactions, the microtask jobs, thenable adoption,
//! `await` support, and the Promise constructor and prototype methods.

use crate::object::*;
use crate::value::*;
use crate::vm::{Call, ErrKind, Job, JsResult, Vm};

impl Vm {
    pub fn new_promise(&mut self) -> ObjRef {
        let p = self.realm.promise_proto;
        self.new_promise_with_proto(p)
    }

    pub fn new_promise_with_proto(&mut self, proto: ObjRef) -> ObjRef {
        self.heap.alloc(Object::new(
            Some(proto),
            Kind::Promise(Box::new(PromiseData {
                state: PromiseState::Pending,
                value: Value::Undefined,
                on_fulfill: Vec::new(),
                on_reject: Vec::new(),
                handled: false,
            })),
        ))
    }

    pub fn is_promise(&self, v: &Value) -> Option<ObjRef> {
        match v {
            Value::Obj(o) if matches!(self.heap.get(*o).kind, Kind::Promise(_)) => Some(*o),
            _ => None,
        }
    }

    /// The promise "resolve" function: adopt thenables, else fulfill.
    pub fn resolve_promise(&mut self, p: ObjRef, v: Value) {
        if let Value::Obj(o) = &v {
            if *o == p {
                let e = self.error(ErrKind::Type, "Chaining cycle detected for promise");
                self.reject_promise(p, e);
                return;
            }
            let tk = self.names.then.clone();
            let then = match self.get(&v, &tk) {
                Ok(t) => t,
                Err(e) => {
                    self.reject_promise(p, e);
                    return;
                }
            };
            if self.is_callable(&then) {
                self.jobs.push_back(Job::Thenable {
                    promise: p,
                    thenable: v,
                    then,
                });
                return;
            }
        }
        self.settle(p, PromiseState::Fulfilled, v);
    }

    pub fn reject_promise(&mut self, p: ObjRef, e: Value) {
        let unhandled = match &self.heap.get(p).kind {
            Kind::Promise(pd) => pd.state == PromiseState::Pending && !pd.handled,
            _ => false,
        };
        self.settle(p, PromiseState::Rejected, e);
        if unhandled {
            self.unhandled.push(p);
        }
    }

    fn settle(&mut self, p: ObjRef, state: PromiseState, v: Value) {
        let reactions = match &mut self.heap.get_mut(p).kind {
            Kind::Promise(pd) => {
                if pd.state != PromiseState::Pending {
                    return;
                }
                pd.state = state;
                pd.value = v.clone();
                let f = std::mem::take(&mut pd.on_fulfill);
                let r = std::mem::take(&mut pd.on_reject);
                if state == PromiseState::Fulfilled {
                    f
                } else {
                    r
                }
            }
            _ => return,
        };
        let rejected = state == PromiseState::Rejected;
        for reaction in reactions {
            self.jobs.push_back(Job::Reaction {
                reaction,
                arg: v.clone(),
                rejected,
            });
        }
    }

    /// PerformPromiseThen.
    pub fn perform_then(
        &mut self,
        p: ObjRef,
        on_fulfill: Option<Value>,
        on_reject: Option<Value>,
        capability: Option<(ObjRef, Value, Value)>,
    ) {
        let fr = Reaction {
            kind: ReactionKind::Then {
                handler: on_fulfill,
                capability: capability.clone(),
            },
        };
        let rr = Reaction {
            kind: ReactionKind::Then {
                handler: on_reject,
                capability,
            },
        };
        self.add_reactions(p, fr, rr);
    }

    pub(crate) fn add_reactions(&mut self, p: ObjRef, fr: Reaction, rr: Reaction) {
        let (state, value) = match &mut self.heap.get_mut(p).kind {
            Kind::Promise(pd) => {
                pd.handled = true;
                match pd.state {
                    PromiseState::Pending => {
                        pd.on_fulfill.push(fr);
                        pd.on_reject.push(rr);
                        return;
                    }
                    s => (s, pd.value.clone()),
                }
            }
            _ => return,
        };
        self.unhandled.retain(|x| *x != p);
        match state {
            PromiseState::Fulfilled => self.jobs.push_back(Job::Reaction {
                reaction: fr,
                arg: value,
                rejected: false,
            }),
            PromiseState::Rejected => self.jobs.push_back(Job::Reaction {
                reaction: rr,
                arg: value,
                rejected: true,
            }),
            PromiseState::Pending => {}
        }
    }

    /// Resume `coroutine` when `p` settles.
    pub fn await_promise(&mut self, p: ObjRef, coroutine: ObjRef) {
        let r = Reaction {
            kind: ReactionKind::Resume { coroutine },
        };
        self.add_reactions(p, r.clone(), r);
    }

    /// PromiseResolve(%Promise%, v).
    pub fn promise_resolve(&mut self, v: Value) -> Result<ObjRef, Value> {
        if let Some(p) = self.is_promise(&v) {
            let ck = self.names.constructor.clone();
            let ctor = self.get(&v, &ck)?;
            if matches!(ctor, Value::Obj(c) if c == self.realm.promise_ctor) {
                return Ok(p);
            }
        }
        let p = self.new_promise();
        self.resolve_promise(p, v);
        Ok(p)
    }

    pub(crate) fn run_reaction(
        &mut self,
        r: Reaction,
        arg: Value,
        rejected: bool,
    ) -> Result<(), Value> {
        match r.kind {
            ReactionKind::ReturnAwait {
                coroutine,
                suspended,
            } => {
                self.async_gen_return_settled(coroutine, suspended, arg, rejected);
                Ok(())
            }
            ReactionKind::Then {
                handler,
                capability,
            } => {
                let result = match handler {
                    Some(h) if self.is_callable(&h) => self.call(&h, Value::Undefined, &[arg]),
                    _ => {
                        if rejected {
                            Err(arg)
                        } else {
                            Ok(arg)
                        }
                    }
                };
                if let Some((p, res, rej)) = capability {
                    match result {
                        Ok(v) => {
                            if res.is_undefined() {
                                self.resolve_promise(p, v);
                            } else {
                                self.call(&res, Value::Undefined, &[v])?;
                            }
                        }
                        Err(e) => {
                            if self.terminating {
                                return Err(e);
                            }
                            if rej.is_undefined() {
                                self.reject_promise(p, e);
                            } else {
                                self.call(&rej, Value::Undefined, &[e])?;
                            }
                        }
                    }
                } else {
                    result?;
                }
                Ok(())
            }
            ReactionKind::Resume { coroutine } => {
                let mode = if rejected {
                    crate::vm::ResumeMode::Throw
                } else {
                    crate::vm::ResumeMode::Next
                };
                let is_async_gen = matches!(&self.heap.get(coroutine).kind, Kind::Generator(g) if g.is_async && g.promise.is_none());
                if is_async_gen {
                    self.async_gen_resume(coroutine, arg, mode);
                } else {
                    let _ = self.resume(coroutine, arg, mode);
                }
                Ok(())
            }
        }
    }

    pub(crate) fn run_thenable(
        &mut self,
        p: ObjRef,
        thenable: Value,
        then: Value,
    ) -> Result<(), Value> {
        let (res, rej) = self.resolving_functions(p);
        if let Err(e) = self.call(&then, thenable, &[res, rej.clone()]) {
            if self.terminating {
                return Err(e);
            }
            self.call(&rej, Value::Undefined, &[e])?;
        }
        Ok(())
    }

    /// CreateResolvingFunctions: (resolve, reject) sharing an "already
    /// resolved" flag.
    pub fn resolving_functions(&mut self, p: ObjRef) -> (Value, Value) {
        let rec = self.new_array(vec![Value::Obj(p), Value::Bool(false)]);
        let res = self.native_with_data("", 1, resolve_fn, Value::Obj(rec));
        let rej = self.native_with_data("", 1, reject_fn, Value::Obj(rec));
        (Value::Obj(res), Value::Obj(rej))
    }
}

fn resolver_record(vm: &mut Vm, c: &Call) -> Option<ObjRef> {
    let rec = match &vm.heap.get(c.callee).kind {
        Kind::Native(n) => n.data.as_obj()?,
        _ => return None,
    };
    let el = match &mut vm.heap.get_mut(rec).kind {
        Kind::Array(el) => el,
        _ => return None,
    };
    if let Value::Bool(true) = el[1] {
        return None;
    }
    el[1] = Value::Bool(true);
    el[0].as_obj()
}

fn resolve_fn(vm: &mut Vm, c: &Call) -> JsResult {
    if let Some(p) = resolver_record(vm, c) {
        vm.resolve_promise(p, c.arg(0));
    }
    Ok(Value::Undefined)
}

fn reject_fn(vm: &mut Vm, c: &Call) -> JsResult {
    if let Some(p) = resolver_record(vm, c) {
        vm.reject_promise(p, c.arg(0));
    }
    Ok(Value::Undefined)
}

fn promise_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    let Some(nt) = c.new_target else {
        return vm.type_error("Promise constructor cannot be invoked without 'new'");
    };
    let executor = c.arg(0);
    if !vm.is_callable(&executor) {
        let d = vm.describe(&executor);
        return vm.type_error(format!("Promise resolver {d} is not a function"));
    }
    let pp = vm.realm.promise_proto;
    let proto = vm.proto_from_ctor(nt, pp)?;
    let p = vm.new_promise_with_proto(proto);
    let (res, rej) = vm.resolving_functions(p);
    if let Err(e) = vm.call(&executor, Value::Undefined, &[res, rej.clone()]) {
        if vm.terminating {
            return Err(e);
        }
        vm.call(&rej, Value::Undefined, &[e])?;
    }
    Ok(Value::Obj(p))
}

fn this_promise(vm: &mut Vm, c: &Call, method: &str) -> Result<ObjRef, Value> {
    match vm.is_promise(&c.this) {
        Some(p) => Ok(p),
        None => vm.type_error(format!(
            "Method Promise.prototype.{method} called on incompatible receiver"
        )),
    }
}

fn promise_then(vm: &mut Vm, c: &Call) -> JsResult {
    let p = this_promise(vm, c, "then")?;
    let derived = vm.new_promise();
    let f = c.arg(0);
    let r = c.arg(1);
    let f = vm.is_callable(&f).then_some(f);
    let r = vm.is_callable(&r).then_some(r);
    vm.perform_then(p, f, r, Some((derived, Value::Undefined, Value::Undefined)));
    Ok(Value::Obj(derived))
}

fn promise_catch(vm: &mut Vm, c: &Call) -> JsResult {
    let tk = vm.names.then.clone();
    let then = vm.get(&c.this, &tk)?;
    vm.call(&then, c.this.clone(), &[Value::Undefined, c.arg(0)])
}

fn promise_resolve_static(vm: &mut Vm, c: &Call) -> JsResult {
    let v = c.arg(0);
    if let Some(p) = vm.is_promise(&v) {
        let ck = vm.names.constructor.clone();
        let ctor = vm.get(&v, &ck)?;
        if ctor.strict_eq(&c.this) {
            return Ok(Value::Obj(p));
        }
    }
    let p = vm.new_promise();
    vm.resolve_promise(p, v);
    Ok(Value::Obj(p))
}

fn promise_reject_static(vm: &mut Vm, c: &Call) -> JsResult {
    let p = vm.new_promise();
    vm.reject_promise(p, c.arg(0));
    Ok(Value::Obj(p))
}

fn promise_with_resolvers(vm: &mut Vm, _c: &Call) -> JsResult {
    let p = vm.new_promise();
    let (res, rej) = vm.resolving_functions(p);
    let o = vm.new_object();
    vm.define_data(o, "promise".into(), Value::Obj(p));
    vm.define_data(o, "resolve".into(), res);
    vm.define_data(o, "reject".into(), rej);
    Ok(Value::Obj(o))
}

pub fn install(vm: &mut Vm) {
    let proto = vm.realm.promise_proto;
    let ctor = vm.make_ctor("Promise", 1, promise_ctor, proto);
    vm.realm.promise_ctor = ctor;
    vm.method(proto, "then", 2, promise_then);
    vm.method(proto, "catch", 1, promise_catch);
    vm.method(ctor, "resolve", 1, promise_resolve_static);
    vm.method(ctor, "reject", 1, promise_reject_static);
    vm.method(ctor, "withResolvers", 0, promise_with_resolvers);
    vm.to_string_tag(proto, "Promise");
    let g = vm.global;
    vm.hidden(g, "Promise", Value::Obj(ctor));
}
