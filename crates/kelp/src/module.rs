//! ES modules: records, linking, namespaces, evaluation, `import()` and
//! `import.meta`.
//!
//! A module body compiles to a function whose environment holds every
//! top-level binding ([`crate::compiler::compile_module`]); its first
//! instruction (`BindModule`) publishes that environment on the record. An
//! import is resolved at link time to a cell `(module, slot)` and read
//! through the record on each access (`GetImport`), so bindings are live.
//!
//! The embedder loads sources: either synchronously through
//! `Host::load_module` (the CLI, test262) with [`Vm::load_module_graph`],
//! or asynchronously with [`Vm::module_compile`] / [`Vm::module_set_dep`]
//! and its own `Host::dynamic_import` hook (the browser). Evaluation
//! follows the specification's async module graph: a module body with
//! top-level `await` is an async function, and only its importers wait.

use std::collections::HashMap;
use std::rc::Rc;

use crate::ast::{ExportEntry, ImportEntry, ImportName, ModuleRequest};
use crate::bytecode::Code;
use crate::object::*;
use crate::value::*;
use crate::vm::{Call, ErrKind, JsResult, Vm};

pub type ModuleId = u32;

/// Where an import or export leads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolved {
    Slot(ModuleId, u16),
    Namespace(ModuleId),
}

#[derive(Clone, Debug)]
pub enum Status {
    New,
    Linked,
    Evaluating,
    /// Waiting for a top-level `await`, its own or a dependency's.
    EvaluatingAsync,
    Evaluated,
    Errored(Value),
}

pub struct ModuleRecord {
    pub url: String,
    pub code: Option<Rc<Code>>,
    /// Instantiation: creates `env`, with the dead zones and the hoisted
    /// functions (run once, before any module body of the graph).
    pub init: Option<Rc<Code>>,
    pub imports: Vec<ImportEntry>,
    pub exports: Vec<ExportEntry>,
    pub requests: Vec<ModuleRequest>,
    /// Environment slot of each top-level binding.
    pub slots: HashMap<String, u16>,
    pub deps: HashMap<String, ModuleId>,
    pub resolved: Vec<Resolved>,
    pub env: Option<ObjRef>,
    pub namespace: Option<ObjRef>,
    /// Export name → binding, for the namespace object.
    pub ns_bindings: HashMap<JsStr, Resolved>,
    pub meta: Option<ObjRef>,
    pub status: Status,
    /// The evaluation promise, for the modules evaluation was asked for.
    pub promise: Option<ObjRef>,
    pub eval: Evaluation,
}

/// The bookkeeping of Evaluate (§16.2.1.5.3).
#[derive(Default)]
pub struct Evaluation {
    index: u32,
    ancestor: u32,
    /// The first module reached of this one's import cycle.
    root: ModuleId,
    /// Position in the order of async evaluation, while it is pending.
    order: Option<u64>,
    /// Dependencies still to finish, and the modules waiting for this one.
    pending: usize,
    parents: Vec<ModuleId>,
}

/// A synchronous module source loader: `(specifier, referrer url) ->
/// (url, source)`.
pub type ModuleLoader = Box<dyn FnMut(&str, &str) -> Result<LoadedSource, String>>;

/// Source handed back by [`crate::vm::Host::load_module`].
pub struct LoadedSource {
    /// Canonical URL (the module map key and `import.meta.url`).
    pub url: String,
    pub source: String,
}

enum Res {
    Found(Resolved),
    NotFound,
    Ambiguous,
}

/// Resolves the promise in `data[0]` with `data[1]` (or rejects with the
/// argument when `data[2]` is true).
fn settle_native(vm: &mut Vm, c: &Call) -> JsResult {
    let data = match &vm.heap.get(c.callee).kind {
        Kind::Native(n) => n.data.clone(),
        _ => Value::Undefined,
    };
    let p = vm.get_elem(&data, &Value::Num(0.0))?;
    let v = vm.get_elem(&data, &Value::Num(1.0))?;
    let reject = vm.get_elem(&data, &Value::Num(2.0))?;
    if let Value::Obj(p) = p {
        if matches!(reject, Value::Bool(true)) {
            vm.reject_promise(p, c.arg(0));
        } else {
            vm.resolve_promise(p, v);
        }
    }
    Ok(Value::Undefined)
}

fn module_of(vm: &Vm, c: &Call) -> ModuleId {
    match &vm.heap.get(c.callee).kind {
        Kind::Native(n) => match n.data {
            Value::Num(m) => m as ModuleId,
            _ => 0,
        },
        _ => 0,
    }
}

fn async_module_fulfilled(vm: &mut Vm, c: &Call) -> JsResult {
    vm.async_module_done(module_of(vm, c));
    Ok(Value::Undefined)
}

fn async_module_rejected(vm: &mut Vm, c: &Call) -> JsResult {
    vm.async_module_failed(module_of(vm, c), c.arg(0));
    Ok(Value::Undefined)
}

/// A queued `import()`: data = [specifier, referrer, promise, type].
fn dynamic_import_job(vm: &mut Vm, c: &Call) -> JsResult {
    let data = match &vm.heap.get(c.callee).kind {
        Kind::Native(n) => n.data.clone(),
        _ => Value::Undefined,
    };
    let spec = vm.get_elem(&data, &Value::Num(0.0))?;
    let referrer = vm.get_elem(&data, &Value::Num(1.0))?;
    let Value::Obj(p) = vm.get_elem(&data, &Value::Num(2.0))? else {
        return Ok(Value::Undefined);
    };
    let kind = vm.get_elem(&data, &Value::Num(3.0))?;
    let spec = vm.to_string(&spec)?.to_rust();
    let referrer = vm.to_string(&referrer)?.to_rust();
    let kind = vm.to_string(&kind)?.to_rust();
    let r = vm.load_graph(&spec, &referrer, &kind);
    vm.finish_dynamic_import(p, r);
    Ok(Value::Undefined)
}

impl Vm {
    fn new_record(&mut self, url: &str) -> ModuleId {
        self.modules.push(ModuleRecord {
            url: url.to_string(),
            code: None,
            init: None,
            imports: Vec::new(),
            exports: Vec::new(),
            requests: Vec::new(),
            slots: HashMap::new(),
            deps: HashMap::new(),
            resolved: Vec::new(),
            env: None,
            namespace: None,
            ns_bindings: HashMap::new(),
            meta: None,
            status: Status::New,
            promise: None,
            eval: Evaluation {
                root: self.modules.len() as ModuleId,
                ..Evaluation::default()
            },
        });
        let id = self.modules.len() as ModuleId - 1;
        self.module_map.insert(url.to_string(), id);
        id
    }

    /// Parse and compile a module; `url` names it (module map key,
    /// `import.meta.url`). Errors are SyntaxError objects.
    pub fn module_compile(&mut self, src: &str, url: &str) -> Result<ModuleId, Value> {
        let m = match crate::parser::parse_module(src) {
            Ok(m) => m,
            Err(e) => {
                return Err(self.error(
                    ErrKind::Syntax,
                    format!("{} ({}:{}:{})", e.msg, url, e.line, e.col),
                ))
            }
        };
        let id = self.modules.len() as ModuleId;
        let (code, init, slots) = match crate::compiler::compile_module(&m, url, id) {
            Ok(c) => c,
            Err(e) => {
                return Err(self.error(ErrKind::Syntax, format!("{} ({}:{})", e.msg, url, e.line)))
            }
        };
        let id = self.new_record(url);
        let r = &mut self.modules[id as usize];
        r.code = Some(code);
        r.init = Some(init);
        r.slots = slots;
        r.imports = m.imports;
        r.exports = m.exports;
        r.requests = m.requests;
        Ok(id)
    }

    /// A JSON module (`with { type: "json" }`): its default export is the
    /// parsed value.
    pub fn module_json(&mut self, text: &str, url: &str) -> Result<ModuleId, Value> {
        let g = Value::Obj(self.global);
        let json = self.get_str(&g, "JSON")?;
        let parse = self.get_str(&json, "parse")?;
        let v = self.call(&parse, json, &[Value::str(text)])?;
        let env = self.heap.alloc(Object::new(
            None,
            Kind::Env(Box::new(Env {
                slots: vec![v],
                parent: None,
            })),
        ));
        let id = self.new_record(url);
        let r = &mut self.modules[id as usize];
        r.env = Some(env);
        r.slots.insert("*default*".into(), 0);
        r.exports.push(ExportEntry::Local {
            local: "*default*".into(),
            exported: "default".into(),
        });
        r.status = Status::Evaluated;
        Ok(id)
    }

    pub fn module_by_url(&self, url: &str) -> Option<ModuleId> {
        self.module_map.get(url).copied()
    }

    pub fn module_url(&self, id: ModuleId) -> &str {
        &self.modules[id as usize].url
    }

    pub fn module_requests(&self, id: ModuleId) -> Vec<ModuleRequest> {
        self.modules[id as usize].requests.clone()
    }

    pub fn module_set_dep(&mut self, id: ModuleId, specifier: &str, dep: ModuleId) {
        self.modules[id as usize]
            .deps
            .insert(specifier.to_string(), dep);
    }

    /// Modules reachable from `id` (including it), dependencies first.
    fn post_order(&self, id: ModuleId) -> Vec<ModuleId> {
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut stack: Vec<(ModuleId, bool)> = vec![(id, false)];
        while let Some((m, done)) = stack.pop() {
            if done {
                out.push(m);
                continue;
            }
            if !seen.insert(m) {
                continue;
            }
            stack.push((m, true));
            let r = &self.modules[m as usize];
            for req in r.requests.iter().rev() {
                if let Some(&d) = r.deps.get(&req.specifier) {
                    if !seen.contains(&d) {
                        stack.push((d, false));
                    }
                }
            }
        }
        out
    }

    fn resolve_export(
        &self,
        m: ModuleId,
        name: &str,
        visited: &mut Vec<(ModuleId, String)>,
    ) -> Res {
        if visited.iter().any(|(x, n)| *x == m && n == name)
            || !crate::stack::ok()
            || visited.len() > 10_000
        {
            return Res::NotFound;
        }
        visited.push((m, name.to_string()));
        let r = &self.modules[m as usize];
        for e in &r.exports {
            match e {
                ExportEntry::Local { local, exported } if exported == name => {
                    if let Some(&k) = r.slots.get(&**local) {
                        return Res::Found(Resolved::Slot(m, k));
                    }
                    // re-export of an import binding
                    if let Some(i) = r.imports.iter().find(|i| i.local == *local) {
                        let Some(&dep) = r.deps.get(&i.specifier) else {
                            return Res::NotFound;
                        };
                        return match &i.name {
                            ImportName::Namespace => Res::Found(Resolved::Namespace(dep)),
                            ImportName::Name(n) => self.resolve_export(dep, n, visited),
                        };
                    }
                    return Res::NotFound;
                }
                ExportEntry::Indirect {
                    specifier,
                    name: imported,
                    exported,
                } if exported == name => {
                    let Some(&dep) = r.deps.get(specifier) else {
                        return Res::NotFound;
                    };
                    return match imported {
                        ImportName::Namespace => Res::Found(Resolved::Namespace(dep)),
                        ImportName::Name(n) => self.resolve_export(dep, n, visited),
                    };
                }
                _ => {}
            }
        }
        if name == "default" {
            return Res::NotFound;
        }
        let mut star: Option<Resolved> = None;
        for e in &r.exports {
            if let ExportEntry::Star { specifier } = e {
                let Some(&dep) = r.deps.get(specifier) else {
                    continue;
                };
                match self.resolve_export(dep, name, visited) {
                    Res::NotFound => {}
                    Res::Ambiguous => return Res::Ambiguous,
                    Res::Found(x) => match star {
                        None => star = Some(x),
                        Some(y) if y != x => return Res::Ambiguous,
                        _ => {}
                    },
                }
            }
        }
        match star {
            Some(x) => Res::Found(x),
            None => Res::NotFound,
        }
    }

    fn export_names(&self, m: ModuleId, visited: &mut Vec<ModuleId>) -> Vec<String> {
        if visited.contains(&m) || !crate::stack::ok() {
            return Vec::new();
        }
        visited.push(m);
        let r = &self.modules[m as usize];
        let mut out: Vec<String> = Vec::new();
        for e in &r.exports {
            match e {
                ExportEntry::Local { exported, .. } | ExportEntry::Indirect { exported, .. } => {
                    out.push(exported.clone())
                }
                ExportEntry::Star { specifier } => {
                    if let Some(&dep) = r.deps.get(specifier) {
                        for n in self.export_names(dep, visited) {
                            if n != "default" && !out.contains(&n) {
                                out.push(n);
                            }
                        }
                    }
                }
            }
        }
        out
    }

    /// Resolve every import of the graph under `id`. Errors (a missing or
    /// ambiguous export, a missing dependency) are SyntaxErrors.
    pub fn module_link(&mut self, id: ModuleId) -> Result<(), Value> {
        for m in self.post_order(id) {
            if !matches!(self.modules[m as usize].status, Status::New) {
                continue;
            }
            let r = &self.modules[m as usize];
            for req in &r.requests {
                if !r.deps.contains_key(&req.specifier) {
                    let msg = format!(
                        "Cannot find module '{}' imported from {}",
                        req.specifier, r.url
                    );
                    return Err(self.error(ErrKind::Syntax, msg));
                }
            }
            let mut resolved = Vec::new();
            let imports = self.modules[m as usize].imports.clone();
            for imp in &imports {
                let dep = self.modules[m as usize].deps[&imp.specifier];
                match &imp.name {
                    ImportName::Namespace => resolved.push(Resolved::Namespace(dep)),
                    ImportName::Name(n) => match self.resolve_export(dep, n, &mut Vec::new()) {
                        Res::Found(x) => resolved.push(x),
                        Res::NotFound => return Err(self.error(ErrKind::Syntax, format!("The requested module '{}' does not provide an export named '{}'", imp.specifier, n))),
                        Res::Ambiguous => return Err(self.error(ErrKind::Syntax, format!("The requested module '{}' contains conflicting star exports for name '{}'", imp.specifier, n))),
                    },
                }
            }
            // indirect exports must resolve too
            let exports = self.modules[m as usize].exports.clone();
            for e in &exports {
                if let ExportEntry::Indirect { exported, .. } = e {
                    if let Res::NotFound | Res::Ambiguous =
                        self.resolve_export(m, exported, &mut Vec::new())
                    {
                        return Err(self.error(
                            ErrKind::Syntax,
                            format!(
                                "The module {} re-exports '{}', which can't be resolved",
                                self.modules[m as usize].url, exported
                            ),
                        ));
                    }
                }
            }
            let r = &mut self.modules[m as usize];
            r.resolved = resolved;
            r.status = Status::Linked;
        }
        Ok(())
    }

    /// The current value of import `i` of module `m`.
    pub(crate) fn import_value(&mut self, m: ModuleId, i: u32) -> Value {
        match self
            .modules
            .get(m as usize)
            .and_then(|r| r.resolved.get(i as usize))
            .copied()
        {
            Some(Resolved::Slot(t, k)) => self.slot_value(t, k),
            Some(Resolved::Namespace(t)) => Value::Obj(self.module_namespace(t)),
            None => Value::Undefined,
        }
    }

    fn slot_value(&self, t: ModuleId, k: u16) -> Value {
        match self.modules[t as usize].env {
            Some(e) => match &self.heap.get(e).kind {
                Kind::Env(env) => env
                    .slots
                    .get(k as usize)
                    .cloned()
                    .unwrap_or(Value::Undefined),
                _ => Value::Undefined,
            },
            None => Value::Undefined,
        }
    }

    /// The live value of export `key` on a namespace object.
    pub(crate) fn namespace_value(&mut self, m: ModuleId, key: &JsStr) -> Option<Value> {
        let b = *self.modules[m as usize].ns_bindings.get(key)?;
        Some(match b {
            Resolved::Slot(t, k) => self.slot_value(t, k),
            Resolved::Namespace(t) => Value::Obj(self.module_namespace(t)),
        })
    }

    /// The module namespace object (created on first use).
    pub fn module_namespace(&mut self, m: ModuleId) -> ObjRef {
        if let Some(ns) = self.modules[m as usize].namespace {
            return ns;
        }
        let mut names = self.export_names(m, &mut Vec::new());
        let mut bindings = HashMap::new();
        names.retain(|n| match self.resolve_export(m, n, &mut Vec::new()) {
            Res::Found(x) => {
                bindings.insert(JsStr::new(n), x);
                true
            }
            _ => false,
        });
        let mut keys: Vec<JsStr> = names.iter().map(|n| JsStr::new(n)).collect();
        keys.sort_by(|a, b| a.units().cmp(b.units()));
        let mut o = Object::new(None, Kind::Namespace(m));
        for k in keys {
            o.props.insert(
                PropKey::Str(k),
                Prop::data(Value::Undefined, WRITABLE | ENUMERABLE),
            );
        }
        o.props.insert(
            PropKey::Sym(self.sym.to_string_tag.clone()),
            Prop::data(Value::str("Module"), 0),
        );
        o.extensible = false;
        let ns = self.heap.alloc(o);
        let r = &mut self.modules[m as usize];
        r.ns_bindings = bindings;
        r.namespace = Some(ns);
        ns
    }

    /// `import.meta` of module `m`.
    pub(crate) fn module_meta(&mut self, m: ModuleId) -> ObjRef {
        if let Some(o) = self.modules[m as usize].meta {
            return o;
        }
        let o = self.new_object_with_proto(None);
        let url = self.modules[m as usize].url.clone();
        self.define_data(o, PropKey::Str(JsStr::new("url")), Value::str(&url));
        self.modules[m as usize].meta = Some(o);
        if let Some(hook) = self.host.import_meta {
            hook(self, o, &url);
        }
        o
    }

    /// Evaluate a linked graph; returns a promise that settles when the
    /// graph has run (fulfilled with `result`).
    pub fn module_evaluate(&mut self, id: ModuleId, result: Value) -> JsResult {
        if matches!(self.modules[id as usize].status, Status::New) {
            self.module_link(id)?;
        }
        // instantiate every new module of the graph before any body runs
        for m in self.post_order(id) {
            let r = &self.modules[m as usize];
            if !matches!(r.status, Status::Linked) || r.env.is_some() {
                continue;
            }
            if let Some(init) = r.init.clone() {
                self.run_module_code(init)?;
            }
        }
        let (done, settled) = self.evaluate_graph(id);
        let outcome = self.promise_result(done);
        // the caller of an already settled evaluation gets a fresh promise
        if matches!(result, Value::Undefined) && !(settled && outcome.is_some()) {
            return Ok(Value::Obj(done));
        }
        let p = self.new_promise();
        match outcome {
            Some(Ok(_)) => self.resolve_promise(p, result),
            Some(Err(e)) => {
                self.unhandled.retain(|&u| u != done);
                self.reject_promise(p, e);
            }
            None => {
                let data = |vm: &mut Vm, v: Value, reject| {
                    let a = vm.new_array(vec![Value::Obj(p), v, Value::Bool(reject)]);
                    Value::Obj(vm.native_with_data("", 1, settle_native, Value::Obj(a)))
                };
                let ok = data(self, result, false);
                let err = data(self, Value::Undefined, true);
                self.perform_then(done, Some(ok), Some(err), None);
            }
        }
        Ok(Value::Obj(p))
    }

    /// Call the body or the instantiation code of a module.
    fn run_module_code(&mut self, code: Rc<Code>) -> JsResult {
        let proto = if code.is_async {
            self.realm.async_function_proto
        } else {
            self.realm.function_proto
        };
        let f = Value::Obj(self.heap.alloc(Object::new(
            Some(proto),
            Kind::Closure(Box::new(Closure {
                code,
                env: None,
                home: None,
                fields: None,
                this_val: None,
                new_target: None,
            })),
        )));
        let mark = self.temp_roots.len();
        self.temp_roots.push(f.clone());
        let r = self.call(&f, Value::Undefined, &[]);
        self.temp_roots.truncate(mark);
        r
    }

    fn execute_module(&mut self, m: ModuleId) -> JsResult {
        match self.modules[m as usize].code.clone() {
            Some(code) => self.run_module_code(code),
            None => Ok(Value::Undefined),
        }
    }

    fn has_tla(&self, m: ModuleId) -> bool {
        (self.modules[m as usize].code.as_ref()).is_some_and(|c| c.is_async)
    }

    /// Start a module with top-level `await` (or one that waited for
    /// such a module).
    fn execute_async_module(&mut self, m: ModuleId) -> Result<(), Value> {
        let r = self.execute_module(m)?;
        let done = match r {
            Value::Obj(p) if self.has_tla(m) => p,
            _ => {
                let p = self.new_promise();
                self.resolve_promise(p, Value::Undefined);
                p
            }
        };
        let id = Value::Num(m as f64);
        let ok = self.native_with_data("", 1, async_module_fulfilled, id.clone());
        let err = self.native_with_data("", 1, async_module_rejected, id);
        self.perform_then(done, Some(Value::Obj(ok)), Some(Value::Obj(err)), None);
        Ok(())
    }

    /// Evaluate() (§16.2.1.5.3): run what can run now of the graph under
    /// `id`. Returns the promise of `id`'s cycle and whether it existed
    /// already.
    fn evaluate_graph(&mut self, id: ModuleId) -> (ObjRef, bool) {
        let r = &self.modules[id as usize];
        let root = match r.status {
            Status::New | Status::Linked | Status::Evaluating => id,
            _ => r.eval.root,
        };
        if let Some(p) = self.modules[root as usize].promise {
            return (p, true);
        }
        let p = self.new_promise();
        self.modules[root as usize].promise = Some(p);
        let mut stack = Vec::new();
        match self.inner_evaluate(root, &mut stack, 0) {
            Err(e) => {
                for m in stack {
                    let r = &mut self.modules[m as usize];
                    r.status = Status::Errored(e.clone());
                    r.eval.root = m;
                    r.eval.order = None;
                }
                self.reject_promise(p, e);
            }
            Ok(_) => {
                if matches!(self.modules[root as usize].status, Status::Evaluated) {
                    self.resolve_promise(p, Value::Undefined);
                }
            }
        }
        (p, false)
    }

    /// InnerModuleEvaluation: a depth-first walk that finds the cycles.
    fn inner_evaluate(
        &mut self,
        m: ModuleId,
        stack: &mut Vec<ModuleId>,
        mut index: u32,
    ) -> Result<u32, Value> {
        match &self.modules[m as usize].status {
            Status::Linked => {}
            Status::Errored(e) => return Err(e.clone()),
            _ => return Ok(index),
        }
        if !crate::stack::ok() {
            return self.throw(ErrKind::Range, crate::stack::MESSAGE);
        }
        let own = index;
        let r = &mut self.modules[m as usize];
        r.status = Status::Evaluating;
        r.eval.index = own;
        r.eval.ancestor = own;
        r.eval.pending = 0;
        index += 1;
        stack.push(m);
        let deps: Vec<ModuleId> = (r.requests.iter())
            .filter_map(|q| r.deps.get(&q.specifier).copied())
            .collect();
        for mut d in deps {
            index = self.inner_evaluate(d, stack, index)?;
            if matches!(self.modules[d as usize].status, Status::Evaluating) {
                let a = self.modules[d as usize].eval.ancestor;
                let e = &mut self.modules[m as usize].eval;
                e.ancestor = e.ancestor.min(a);
            } else {
                d = self.modules[d as usize].eval.root;
                if let Status::Errored(e) = &self.modules[d as usize].status {
                    return Err(e.clone());
                }
            }
            if self.modules[d as usize].eval.order.is_some() {
                self.modules[m as usize].eval.pending += 1;
                self.modules[d as usize].eval.parents.push(m);
            }
        }
        if self.modules[m as usize].eval.pending > 0 || self.has_tla(m) {
            self.module_async_count += 1;
            self.modules[m as usize].eval.order = Some(self.module_async_count);
            if self.modules[m as usize].eval.pending == 0 {
                self.execute_async_module(m)?;
            }
        } else {
            self.execute_module(m)?;
        }
        if self.modules[m as usize].eval.ancestor == own {
            while let Some(w) = stack.pop() {
                let r = &mut self.modules[w as usize];
                r.status = if r.eval.order.is_some() {
                    Status::EvaluatingAsync
                } else {
                    Status::Evaluated
                };
                r.eval.root = m;
                if w == m {
                    break;
                }
            }
        }
        Ok(index)
    }

    fn finish_module(&mut self, m: ModuleId) {
        let r = &mut self.modules[m as usize];
        r.status = Status::Evaluated;
        r.eval.order = None;
        if let Some(p) = r.promise {
            self.resolve_promise(p, Value::Undefined);
        }
    }

    /// The modules that waited for `m` and have nothing left to wait for.
    fn ready_ancestors(&mut self, m: ModuleId, out: &mut Vec<ModuleId>) {
        for p in self.modules[m as usize].eval.parents.clone() {
            let root = self.modules[p as usize].eval.root;
            if out.contains(&p)
                || matches!(self.modules[root as usize].status, Status::Errored(_))
            {
                continue;
            }
            let e = &mut self.modules[p as usize].eval;
            e.pending -= 1;
            if e.pending == 0 {
                out.push(p);
                if !self.has_tla(p) {
                    self.ready_ancestors(p, out);
                }
            }
        }
    }

    fn async_module_done(&mut self, m: ModuleId) {
        if !matches!(self.modules[m as usize].status, Status::EvaluatingAsync) {
            return;
        }
        self.finish_module(m);
        let mut ready = Vec::new();
        self.ready_ancestors(m, &mut ready);
        ready.sort_by_key(|&x| self.modules[x as usize].eval.order);
        for x in ready {
            if matches!(self.modules[x as usize].status, Status::Errored(_)) {
                continue;
            }
            let r = if self.has_tla(x) {
                self.execute_async_module(x)
            } else {
                self.execute_module(x).map(|_| self.finish_module(x))
            };
            if let Err(e) = r {
                self.async_module_failed(x, e);
            }
        }
    }

    fn async_module_failed(&mut self, m: ModuleId, e: Value) {
        let r = &mut self.modules[m as usize];
        if !matches!(r.status, Status::EvaluatingAsync) {
            return;
        }
        r.status = Status::Errored(e.clone());
        r.eval.order = None;
        let parents = r.eval.parents.clone();
        if let Some(p) = r.promise {
            self.reject_promise(p, e.clone());
        }
        for p in parents {
            self.async_module_failed(p, e.clone());
        }
    }

    /// Load (through `Host::load_module`), compile and wire up the graph
    /// of `specifier` imported from `referrer`; returns its root.
    pub fn load_module_graph(
        &mut self,
        specifier: &str,
        referrer: &str,
    ) -> Result<ModuleId, Value> {
        self.load_graph(specifier, referrer, "")
    }

    fn load_graph(
        &mut self,
        specifier: &str,
        referrer: &str,
        kind: &str,
    ) -> Result<ModuleId, Value> {
        let root = self.load_one(specifier, referrer, kind)?;
        let mut queue = vec![root];
        let mut seen = std::collections::HashSet::new();
        while let Some(m) = queue.pop() {
            if !seen.insert(m) {
                continue;
            }
            let url = self.modules[m as usize].url.clone();
            for req in self.module_requests(m) {
                if self.modules[m as usize].deps.contains_key(&req.specifier) {
                    continue;
                }
                let d = self.load_one(&req.specifier, &url, &req.kind)?;
                self.module_set_dep(m, &req.specifier, d);
                queue.push(d);
            }
        }
        Ok(root)
    }

    fn load_one(&mut self, specifier: &str, referrer: &str, kind: &str) -> Result<ModuleId, Value> {
        let Some(mut loader) = self.host.load_module.take() else {
            return Err(self.error(
                ErrKind::Type,
                format!("Cannot load module '{specifier}': no module loader"),
            ));
        };
        let r = loader(specifier, referrer);
        self.host.load_module = Some(loader);
        let src = match r {
            Ok(s) => s,
            Err(e) => {
                return Err(self.error(
                    ErrKind::Type,
                    format!("Cannot load module '{specifier}': {e}"),
                ))
            }
        };
        if let Some(id) = self.module_by_url(&src.url) {
            return Ok(id);
        }
        if kind == "json" {
            self.module_json(&src.source, &src.url)
        } else {
            self.module_compile(&src.source, &src.url)
        }
    }

    /// `import()`: hand the request to the host, or queue a load through
    /// `Host::load_module`; returns the promise.
    pub(crate) fn dynamic_import(
        &mut self,
        specifier: Value,
        options: Value,
        referrer: String,
    ) -> ObjRef {
        let p = self.new_promise();
        let request = self
            .to_string(&specifier)
            .and_then(|s| Ok((s.to_rust(), self.import_type(&options)?)));
        let (spec, kind) = match request {
            Ok(r) => r,
            Err(e) => {
                self.reject_promise(p, e);
                return p;
            }
        };
        if let Some(hook) = self.host.dynamic_import {
            hook(self, &spec, &referrer, p);
        } else if self.host.load_module.is_some() {
            let data = Value::Obj(self.new_array(vec![
                Value::str(&spec),
                Value::str(&referrer),
                Value::Obj(p),
                Value::str(&kind),
            ]));
            let f = self.native_with_data("", 0, dynamic_import_job, data);
            self.jobs.push_back(crate::vm::Job::Callback {
                f: Value::Obj(f),
                args: Vec::new(),
            });
        } else {
            let e = self.error(
                ErrKind::Type,
                format!("Failed to import '{spec}': modules are not supported here"),
            );
            self.reject_promise(p, e);
        }
        p
    }

    /// The `type` attribute in the second argument of `import()` (""
    /// without one). Attributes must be strings, and `type` is the only
    /// one supported.
    fn import_type(&mut self, options: &Value) -> Result<String, Value> {
        if matches!(options, Value::Undefined) {
            return Ok(String::new());
        }
        if !matches!(options, Value::Obj(_)) {
            return self.type_error("The second argument to import() must be an object");
        }
        let with = self.get_str(options, "with")?;
        let o = match with {
            Value::Undefined => return Ok(String::new()),
            Value::Obj(o) => o,
            _ => return self.type_error("The 'with' option of import() must be an object"),
        };
        let mut entries = Vec::new();
        for k in self.own_keys(o)? {
            let PropKey::Str(name) = &k else { continue };
            if self.get_own_checked(o, &k)?.is_some_and(|p| p.enumerable()) {
                entries.push((name.to_rust(), self.get_prop(o, &k, &Value::Obj(o))?));
            }
        }
        let mut kind = String::new();
        for (name, value) in entries {
            let Value::Str(value) = value else {
                return self.type_error(format!("Import attribute '{name}' must be a string"));
            };
            if name != "type" {
                return self.type_error(format!("Unsupported import attribute '{name}'"));
            }
            kind = value.to_rust();
        }
        Ok(kind)
    }

    /// Settle an `import()` promise once the host has loaded the graph:
    /// link, evaluate, then fulfil with the namespace.
    pub fn finish_dynamic_import(&mut self, p: ObjRef, loaded: Result<ModuleId, Value>) {
        let r = loaded.and_then(|id| {
            self.module_link(id)?;
            let ns = Value::Obj(self.module_namespace(id));
            self.module_evaluate(id, ns)
        });
        match r {
            Ok(v) => self.resolve_promise(p, v),
            Err(e) => self.reject_promise(p, e),
        }
    }

    /// GC roots held by module records.
    pub(crate) fn module_roots(&self, out: &mut Vec<ObjRef>) {
        for r in &self.modules {
            out.extend(r.env);
            out.extend(r.namespace);
            out.extend(r.meta);
            out.extend(r.promise);
            if let Status::Errored(Value::Obj(o)) = &r.status {
                out.push(*o);
            }
        }
    }
}

/// A loader for files: specifiers starting with `./`, `../` or `/` are
/// paths relative to the referrer's directory (or the working directory).
pub fn file_loader() -> ModuleLoader {
    Box::new(|spec: &str, referrer: &str| {
        let rel = spec.starts_with("./") || spec.starts_with("../") || spec.starts_with('/');
        if !rel {
            return Err(format!(
                "bare specifier '{spec}' (only relative paths are supported)"
            ));
        }
        let base = std::path::Path::new(referrer)
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_default();
        let path = if spec.starts_with('/') {
            std::path::PathBuf::from(spec)
        } else {
            base.join(spec)
        };
        let path = std::fs::canonicalize(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let source =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(LoadedSource {
            url: path.to_string_lossy().into_owned(),
            source,
        })
    })
}

impl Vm {
    /// A settled promise's outcome (None while pending).
    pub fn promise_result(&self, p: ObjRef) -> Option<Result<Value, Value>> {
        match &self.heap.get(p).kind {
            Kind::Promise(d) => match d.state {
                PromiseState::Pending => None,
                PromiseState::Fulfilled => Some(Ok(d.value.clone())),
                PromiseState::Rejected => Some(Err(d.value.clone())),
            },
            _ => None,
        }
    }

    /// Run a module file (and its imports) to completion, including
    /// promise jobs. Errors are the thrown values.
    pub fn run_module_file(&mut self, path: &str) -> JsResult {
        if self.host.load_module.is_none() {
            self.host.load_module = Some(file_loader());
        }
        let spec = if path.starts_with('/') || path.starts_with("./") || path.starts_with("../") {
            path.to_string()
        } else {
            format!("./{path}")
        };
        let cwd = std::env::current_dir()
            .map(|d| d.join("x").to_string_lossy().into_owned())
            .unwrap_or_default();
        let id = self.load_module_graph(&spec, &cwd)?;
        let p = self.module_evaluate(id, Value::Undefined)?;
        self.run_jobs();
        match p {
            Value::Obj(o) => match self.promise_result(o) {
                Some(Err(e)) => {
                    // reported here, not as an unhandled rejection
                    self.unhandled.retain(|&u| u != o);
                    Err(e)
                }
                _ => Ok(Value::Undefined),
            },
            v => Ok(v),
        }
    }
}
