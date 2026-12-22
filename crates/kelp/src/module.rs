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
//! and its own `Host::dynamic_import` hook (the browser). Evaluation runs
//! the graph in post-order inside a small async driver, so top-level
//! `await` reuses the async-function machinery.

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
    /// The evaluation promise of the batch this module ran in.
    pub promise: Option<ObjRef>,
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

const DRIVER: &str = "(async function (fs, fail, result) { for (let i = 0; i < fs.length; i++) { try { const f = fs[i]; const r = f(); if (r !== undefined) await r; } catch (e) { fail(i, e); throw e; } } return result; })";

fn fail_native(vm: &mut Vm, c: &Call) -> JsResult {
    let i = vm.to_number(&c.arg(0))? as usize;
    let ids = match &vm.heap.get(c.callee).kind {
        Kind::Native(n) => n.data.clone(),
        _ => Value::Undefined,
    };
    let n = vm.length_of(&ids)?;
    for k in i..n {
        if let Value::Num(id) = vm.get_elem(&ids, &Value::Num(k as f64))? {
            if let Some(m) = vm.modules.get_mut(id as usize) {
                m.status = Status::Errored(c.arg(1));
            }
        }
    }
    Ok(Value::Undefined)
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

    fn module_driver(&mut self) -> Result<Value, Value> {
        if let Some(d) = self.module_driver {
            return Ok(Value::Obj(d));
        }
        let d = self.eval_script(DRIVER, "<module driver>", true)?;
        if let Value::Obj(o) = d {
            self.persist(d.clone());
            self.module_driver = Some(o);
        }
        Ok(d)
    }

    /// Evaluate a linked graph; returns a promise that settles when the
    /// graph has run (fulfilled with `result`).
    pub fn module_evaluate(&mut self, id: ModuleId, result: Value) -> JsResult {
        match self.modules[id as usize].status.clone() {
            Status::Errored(e) => {
                let p = self.new_promise();
                self.reject_promise(p, e);
                return Ok(Value::Obj(p));
            }
            Status::Evaluated if self.modules[id as usize].promise.is_none() => {
                let p = self.promise_resolve(result)?;
                return Ok(Value::Obj(p));
            }
            Status::Evaluated | Status::Evaluating => {
                // settle with `result` once the earlier evaluation has
                let batch = self.modules[id as usize].promise.unwrap();
                let p = self.new_promise();
                let ok_data =
                    Value::Obj(self.new_array(vec![Value::Obj(p), result, Value::Bool(false)]));
                let err_data = Value::Obj(self.new_array(vec![
                    Value::Obj(p),
                    Value::Undefined,
                    Value::Bool(true),
                ]));
                let ok = self.native_with_data("", 1, settle_native, ok_data);
                let err = self.native_with_data("", 1, settle_native, err_data);
                self.perform_then(batch, Some(Value::Obj(ok)), Some(Value::Obj(err)), None);
                return Ok(Value::Obj(p));
            }
            Status::New => self.module_link(id)?,
            Status::Linked => {}
        }
        let order: Vec<ModuleId> = self
            .post_order(id)
            .into_iter()
            .filter(|&m| matches!(self.modules[m as usize].status, Status::Linked))
            .collect();
        // instantiate every module of the batch before any body runs
        for &m in &order {
            if self.modules[m as usize].env.is_some() {
                continue;
            }
            if let Some(init) = self.modules[m as usize].init.clone() {
                let f = self.heap.alloc(Object::new(
                    Some(self.realm.function_proto),
                    Kind::Closure(Box::new(Closure {
                        code: init,
                        env: None,
                        home: None,
                        fields: None,
                        this_val: None,
                        new_target: None,
                    })),
                ));
                let mark = self.temp_roots.len();
                self.temp_roots.push(Value::Obj(f));
                let r = self.call(&Value::Obj(f), Value::Undefined, &[]);
                self.temp_roots.truncate(mark);
                r?;
            }
        }
        let mut bodies = Vec::new();
        let mut ids = Vec::new();
        for &m in &order {
            self.modules[m as usize].status = Status::Evaluating;
            if let Some(code) = self.modules[m as usize].code.clone() {
                let proto = if code.is_async {
                    self.realm.async_function_proto
                } else {
                    self.realm.function_proto
                };
                let f = self.heap.alloc(Object::new(
                    Some(proto),
                    Kind::Closure(Box::new(Closure {
                        code,
                        env: None,
                        home: None,
                        fields: None,
                        this_val: None,
                        new_target: None,
                    })),
                ));
                bodies.push(Value::Obj(f));
                ids.push(Value::Num(m as f64));
            }
        }
        let fs = Value::Obj(self.new_array(bodies));
        let mark = self.temp_roots.len();
        self.temp_roots.push(fs.clone());
        self.temp_roots.push(result.clone());
        let ids = Value::Obj(self.new_array(ids));
        self.temp_roots.push(ids.clone());
        let fail = Value::Obj(self.native_with_data("", 2, fail_native, ids));
        self.temp_roots.push(fail.clone());
        let driver = self.module_driver();
        let r = match driver {
            Ok(d) => self.call(&d, Value::Undefined, &[fs, fail, result]),
            Err(e) => Err(e),
        };
        self.temp_roots.truncate(mark);
        let p = r?;
        let Value::Obj(po) = p else { return Ok(p) };
        for &m in &order {
            let r = &mut self.modules[m as usize];
            if matches!(r.status, Status::Evaluating) {
                r.status = Status::Evaluated;
            }
            r.promise = Some(po);
        }
        Ok(p)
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
