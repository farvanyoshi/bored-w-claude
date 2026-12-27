//! Module scripts for one document: the import map, module graphs waiting
//! for their files, dynamic `import()` and `import.meta`.
//!
//! kelp compiles, links and evaluates modules; this file decides what has
//! to be fetched. Fetching is the tab's job (through the page, so module
//! files count in the load progress): graphs list the URLs they miss in
//! [`ModState`], the tab submits them, and the responses come back through
//! [`Js::modules_pump`], which compiles them and moves every graph forward.
//! A graph is complete when every module reachable from its root is
//! compiled; then a module script waits for its turn (deferred or async
//! order, decided by the tab) and a dynamic import is evaluated at once.
//!
//! The tab's side is `TabCore::pump_modules` and `prepare_script` in
//! `tab/scripting.rs`.

use cs_mem::LeanSort;
use std::collections::{HashMap, HashSet};

use cs_dom::NodeId;
use cs_net::url::Url;
use kelp::module::ModuleId;
use kelp::{Call, ErrKind, JsResult, ObjRef, PropKey, Value, Vm};

use super::{host, natives, Js};
use crate::page::ModuleFile;

/// Marks the module-map key of an inline module script:
/// `<document base URL>#inline-module-<node>`.
pub(crate) const INLINE: &str = "#inline-module-";

/// Why a module graph can't run.
#[derive(Clone, Debug)]
pub(crate) enum ModError {
    /// A file failed to load (its URL); the reason was logged already.
    Fetch(String),
    /// A module failed to parse (the error text).
    Syntax(String),
    /// A specifier didn't resolve (the message).
    Resolve(String),
}

/// A settled module script graph.
pub(crate) enum GraphState {
    Ready(ModuleId),
    Failed(ModError),
}

enum Root {
    /// A URL and its type (`""` or `"json"`).
    Url(String, String),
    Module(ModuleId),
    Failed(ModError),
}

enum Owner {
    Script(NodeId),
    Dynamic { promise: ObjRef, pid: u32 },
}

struct Graph {
    root: Root,
    owner: Owner,
}

/// Keys → addresses (None: a blocked or invalid entry), longest key first.
type Entries = Vec<(String, Option<String>)>;

/// `<script type=importmap>`: `imports` and `scopes`.
#[derive(Default)]
pub(crate) struct ImportMap {
    imports: Entries,
    scopes: Vec<(String, Entries)>,
}

/// Module state in the VM's host data.
#[derive(Default)]
pub(crate) struct ModState {
    pub import_map: ImportMap,
    /// Files that failed to load or parse, by URL.
    failed: HashMap<String, ModError>,
    /// Where files really came from, by URL, if they were redirected:
    /// relative URLs in them start there.
    moved: HashMap<String, String>,
    /// Requested and not answered yet.
    in_flight: HashSet<String>,
    /// To be fetched by the tab: (URL, type).
    to_fetch: Vec<(String, String)>,
    graphs: Vec<Graph>,
    /// Module scripts whose graph settled, waiting for their turn.
    scripts: HashMap<NodeId, GraphState>,
    /// Graphs were added since the last pump.
    dirty: bool,
    /// A module load started: import maps added later are ignored.
    started: bool,
    /// `importMeta(meta, url, base)` from dom.js.
    pub meta_hook: Option<ObjRef>,
    /// Evaluation promises of module scripts not settled yet, with the
    /// handles that keep them alive (so a failure is reported as an
    /// uncaught error, not as a promise rejection).
    evaluations: Vec<(ObjRef, u32)>,
}

// ------------------------------------------------------------ resolution

/// A specifier that is a URL or a relative reference (`/`, `./`, `../`).
fn url_like(spec: &str, base: &Url) -> Option<Url> {
    if spec.starts_with('/') || spec.starts_with("./") || spec.starts_with("../") {
        base.join(spec).ok()
    } else {
        Url::parse(spec).ok()
    }
}

fn blocked(spec: &str) -> String {
    format!("Failed to resolve module specifier \"{spec}\": the import map blocks it")
}

fn lookup(entries: &Entries, spec: &str) -> Result<Option<String>, String> {
    for (k, v) in entries {
        if k == spec {
            return v.clone().map(Some).ok_or_else(|| blocked(spec));
        }
        if k.ends_with('/') && spec.starts_with(k.as_str()) {
            let Some(addr) = v else {
                return Err(blocked(spec));
            };
            let rest = &spec[k.len()..];
            let u = Url::parse(addr)
                .and_then(|a| a.join(rest))
                .map(|u| u.to_string())
                .map_err(|_| blocked(spec))?;
            // "../" in the rest must not climb out of the mapped prefix
            if !u.starts_with(addr.as_str()) {
                return Err(blocked(spec));
            }
            return Ok(Some(u));
        }
    }
    Ok(None)
}

/// Resolve `spec` imported from the module (or script) at `base`, through
/// the import map.
pub(crate) fn resolve(map: &ImportMap, spec: &str, base: &str) -> Result<String, String> {
    let base = Url::parse(base).map_err(|e| format!("bad base URL {base}: {e}"))?;
    let as_url = url_like(spec, &base);
    let normalized = as_url
        .as_ref()
        .map(|u| u.to_string())
        .unwrap_or_else(|| spec.to_string());
    let referrer = base.without_fragment().to_string();
    for (scope, entries) in &map.scopes {
        if *scope == referrer || (scope.ends_with('/') && referrer.starts_with(scope.as_str())) {
            if let Some(u) = lookup(entries, &normalized)? {
                return Ok(u);
            }
        }
    }
    if let Some(u) = lookup(&map.imports, &normalized)? {
        return Ok(u);
    }
    match as_url {
        Some(u) => Ok(u.to_string()),
        None => Err(format!(
            "Failed to resolve module specifier \"{spec}\". Relative references must start with either \"/\", \"./\", or \"../\"."
        )),
    }
}

/// `import.meta.resolve(spec)` (dom.js passes the module's base).
pub(crate) fn n_resolve_module(vm: &mut Vm, c: &Call) -> JsResult {
    let spec = vm.to_string(&c.arg(0))?.to_rust();
    let base = vm.to_string(&c.arg(1))?.to_rust();
    match resolve(&host(vm).modules.import_map, &spec, &base) {
        Ok(u) => Ok(Value::str(&u)),
        Err(m) => vm.throw(ErrKind::Type, m),
    }
}

/// The URL an `import()` resolves against: the importing module or
/// external script, or the document base for inline scripts and the
/// console.
fn import_base(vm: &mut Vm, referrer: &str) -> String {
    if referrer.ends_with("#inline") || Url::parse(referrer).is_err() {
        host(vm)
            .page
            .as_ref()
            .map(|p| p.base.to_string())
            .unwrap_or_default()
    } else {
        host(vm).modules.address(referrer)
    }
}

/// kelp's `import()` hook: resolve now, load later (see [`Js::modules_pump`]).
pub(crate) fn dynamic_import_hook(vm: &mut Vm, spec: &str, referrer: &str, promise: ObjRef) {
    let base = import_base(vm, referrer);
    match resolve(&host(vm).modules.import_map, spec, &base) {
        Ok(url) => {
            let pid = natives::retain(vm, promise);
            let m = &mut host(vm).modules;
            m.started = true;
            m.dirty = true;
            m.graphs.push(Graph {
                root: Root::Url(url, String::new()),
                owner: Owner::Dynamic { promise, pid },
            });
        }
        Err(msg) => {
            let e = vm.error(ErrKind::Type, msg);
            vm.finish_dynamic_import(promise, Err(e));
        }
    }
}

/// kelp's `import.meta` hook: the module's URL (inline modules report the
/// document base) and `resolve`.
pub(crate) fn import_meta_hook(vm: &mut Vm, meta: ObjRef, key: &str) {
    let url = match key.find(INLINE) {
        Some(i) => key[..i].to_string(),
        None => host(vm).modules.address(key),
    };
    if let Some(h) = host(vm).modules.meta_hook {
        let args = [Value::Obj(meta), Value::str(&url), Value::str(&url)];
        let _ = vm.call(&Value::Obj(h), Value::Undefined, &args);
    }
}

// ------------------------------------------------------------ the loader

/// Stop tracking module evaluation promises that have settled.
pub(crate) fn forget_settled(vm: &mut Vm) {
    let list = std::mem::take(&mut host(vm).modules.evaluations);
    let mut pending = Vec::new();
    for (p, pin) in list {
        if vm.promise_result(p).is_some() {
            natives::release(vm, pin);
        } else {
            pending.push((p, pin));
        }
    }
    host(vm).modules.evaluations = pending;
}

impl ModState {
    /// Is `p` the evaluation promise of a module script?
    pub fn is_evaluation(&self, p: ObjRef) -> bool {
        self.evaluations.iter().any(|(q, _)| *q == p)
    }

    /// Graphs were added since the last pump.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// The final address of the module known as `url`.
    pub fn address(&self, url: &str) -> String {
        self.moved.get(url).map_or(url, |to| to).to_string()
    }

    fn request(&mut self, url: &str, kind: &str) {
        if self.in_flight.insert(url.to_string()) {
            self.to_fetch.push((url.to_string(), kind.to_string()));
        }
    }
}

fn error_message(e: &ModError) -> (ErrKind, String) {
    match e {
        ModError::Fetch(url) => (
            ErrKind::Type,
            format!("Failed to fetch dynamically imported module: {url}"),
        ),
        ModError::Syntax(m) => (
            ErrKind::Syntax,
            m.strip_prefix("SyntaxError: ").unwrap_or(m).to_string(),
        ),
        ModError::Resolve(m) => (ErrKind::Type, m.clone()),
    }
}

impl std::fmt::Display for ModError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&error_message(self).1)
    }
}

impl Js {
    /// Read an import map's entries object (`imports` or one scope).
    fn import_entries(&mut self, v: &Value, base: &Url) -> Result<Entries, Value> {
        let Value::Obj(o) = v else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for k in self.vm.own_keys(*o)? {
            let PropKey::Str(name) = &k else { continue };
            let name = name.to_rust();
            let addr = self.vm.get(v, &k)?;
            let key = url_like(&name, base)
                .map(|u| u.to_string())
                .unwrap_or_else(|| name.clone());
            let addr = match addr {
                Value::Str(s) => url_like(&s.to_rust(), base)
                    .map(|u| u.to_string())
                    .filter(|a| !key.ends_with('/') || a.ends_with('/')),
                _ => None,
            };
            if addr.is_none() {
                self.log(
                    cs_api::LogLevel::Warn,
                    format!("Ignored an invalid import map entry for \"{name}\""),
                );
            }
            out.push((key, addr));
        }
        Ok(out)
    }

    /// `<script type=importmap>`: merge its rules (earlier rules win).
    pub fn add_import_map(&mut self, text: &str, base: &Url) {
        if host(&mut self.vm).modules.started {
            self.log(
                cs_api::LogLevel::Error,
                "An import map was added after module loading started; it is ignored".into(),
            );
            return;
        }
        let parsed = (|| -> Result<(Entries, Vec<(String, Entries)>), Value> {
            let g = Value::Obj(self.vm.global);
            let json = self.vm.get_str(&g, "JSON")?;
            let parse = self.vm.get_str(&json, "parse")?;
            let m = self.vm.call(&parse, json, &[Value::str(text)])?;
            if !matches!(m, Value::Obj(_)) {
                return Err(self
                    .vm
                    .error(ErrKind::Type, "An import map must be a JSON object"));
            }
            let imports = self.vm.get_str(&m, "imports")?;
            let imports = self.import_entries(&imports, base)?;
            let mut scopes = Vec::new();
            let sv = self.vm.get_str(&m, "scopes")?;
            if let Value::Obj(so) = sv {
                for k in self.vm.own_keys(so)? {
                    let PropKey::Str(name) = &k else { continue };
                    let Ok(scope) = base.join(&name.to_rust()) else {
                        continue;
                    };
                    let v = self.vm.get(&sv, &k)?;
                    let entries = self.import_entries(&v, base)?;
                    scopes.push((scope.to_string(), entries));
                }
            }
            Ok((imports, scopes))
        })();
        match parsed {
            Ok((imports, scopes)) => {
                let map = &mut host(&mut self.vm).modules.import_map;
                for (k, v) in imports {
                    if !map.imports.iter().any(|(x, _)| *x == k) {
                        map.imports.push((k, v));
                    }
                }
                for (s, entries) in scopes {
                    match map.scopes.iter_mut().find(|(x, _)| *x == s) {
                        Some((_, e)) => {
                            for (k, v) in entries {
                                if !e.iter().any(|(x, _)| *x == k) {
                                    e.push((k, v));
                                }
                            }
                        }
                        None => map.scopes.push((s, entries)),
                    }
                }
                // longest prefixes first
                map.imports.lean_sort_by(|a, b| b.0.len().cmp(&a.0.len()));
                for (_, e) in map.scopes.iter_mut() {
                    e.lean_sort_by(|a, b| b.0.len().cmp(&a.0.len()));
                }
                map.scopes.lean_sort_by(|a, b| b.0.len().cmp(&a.0.len()));
            }
            Err(e) => {
                let t = self.vm.error_text(&e);
                self.log(cs_api::LogLevel::Error, format!("Uncaught {t}"));
            }
        }
    }

    /// A `<script type=module>`: external (`src`) or inline (compiled now).
    pub fn prepare_module_script(&mut self, n: NodeId, src: Option<&Url>, text: &str, base: &Url) {
        let root = match src {
            Some(u) => Root::Url(u.to_string(), String::new()),
            None => {
                let key = format!("{}{INLINE}{}", base.without_fragment(), n.0);
                match self.vm.module_compile(text, &key) {
                    Ok(id) => Root::Module(id),
                    Err(e) => Root::Failed(ModError::Syntax(self.vm.error_text(&e))),
                }
            }
        };
        let m = &mut host(&mut self.vm).modules;
        m.started = true;
        m.dirty = true;
        m.graphs.push(Graph {
            root,
            owner: Owner::Script(n),
        });
    }

    /// Module files the graphs need, for the tab to fetch.
    pub fn take_module_fetches(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut host(&mut self.vm).modules.to_fetch)
    }

    /// Has module script `n`'s graph settled?
    pub fn module_script_settled(&mut self, n: NodeId) -> bool {
        host(&mut self.vm).modules.scripts.contains_key(&n)
    }

    pub fn take_module_script(&mut self, n: NodeId) -> Option<GraphState> {
        host(&mut self.vm).modules.scripts.remove(&n)
    }

    /// Is the graph rooted at `root` complete (Some), or still loading?
    /// Records each module's dependencies on the way and requests what's
    /// missing.
    fn graph_state(&mut self, root: &Root) -> Option<GraphState> {
        let root_id = match root {
            Root::Failed(e) => return Some(GraphState::Failed(e.clone())),
            Root::Module(id) => *id,
            Root::Url(url, kind) => match self.vm.module_by_url(url) {
                Some(id) => id,
                None => {
                    let m = &mut host(&mut self.vm).modules;
                    if let Some(e) = m.failed.get(url) {
                        return Some(GraphState::Failed(e.clone()));
                    }
                    m.request(url, kind);
                    return None;
                }
            },
        };
        let mut stack = vec![root_id];
        let mut seen = HashSet::from([root_id]);
        let mut waiting = false;
        while let Some(m) = stack.pop() {
            let base = self.vm.module_url(m).to_string();
            let base = host(&mut self.vm).modules.address(&base);
            for req in self.vm.module_requests(m) {
                let url = match resolve(
                    &host(&mut self.vm).modules.import_map,
                    &req.specifier,
                    &base,
                ) {
                    Ok(u) => u,
                    Err(msg) => return Some(GraphState::Failed(ModError::Resolve(msg))),
                };
                match self.vm.module_by_url(&url) {
                    Some(d) => {
                        self.vm.module_set_dep(m, &req.specifier, d);
                        if seen.insert(d) {
                            stack.push(d);
                        }
                    }
                    None => {
                        let st = &mut host(&mut self.vm).modules;
                        if let Some(e) = st.failed.get(&url) {
                            return Some(GraphState::Failed(e.clone()));
                        }
                        st.request(&url, &req.kind);
                        waiting = true;
                    }
                }
            }
        }
        (!waiting).then_some(GraphState::Ready(root_id))
    }

    /// Compile module files that arrived (URL, type, text or failure),
    /// then move every waiting graph forward: settled module scripts wait
    /// for the tab, settled dynamic imports are evaluated now.
    pub fn modules_pump(&mut self, arrived: Vec<ModuleFile>) {
        for (url, kind, r) in arrived {
            host(&mut self.vm).modules.in_flight.remove(&url);
            if self.vm.module_by_url(&url).is_some() {
                continue;
            }
            let err = match r {
                Ok((text, address)) => {
                    if address != url {
                        let m = &mut host(&mut self.vm).modules;
                        m.moved.insert(url.clone(), address);
                    }
                    let c = if kind == "json" {
                        self.vm.module_json(&text, &url)
                    } else {
                        self.vm.module_compile(&text, &url)
                    };
                    c.err().map(|e| ModError::Syntax(self.vm.error_text(&e)))
                }
                Err(_) => Some(ModError::Fetch(url.clone())),
            };
            if let Some(e) = err {
                host(&mut self.vm).modules.failed.insert(url, e);
            }
        }
        // evaluating an import can start more imports: a few rounds
        for _ in 0..64 {
            host(&mut self.vm).modules.dirty = false;
            let graphs = std::mem::take(&mut host(&mut self.vm).modules.graphs);
            let mut waiting = Vec::new();
            let mut settled = Vec::new();
            for g in graphs {
                match self.graph_state(&g.root) {
                    None => waiting.push(g),
                    Some(s) => settled.push((g.owner, s)),
                }
            }
            host(&mut self.vm).modules.graphs.extend(waiting);
            if settled.is_empty() {
                break;
            }
            for (owner, s) in settled {
                match owner {
                    Owner::Script(n) => {
                        host(&mut self.vm).modules.scripts.insert(n, s);
                    }
                    Owner::Dynamic { promise, pid } => {
                        self.start_task();
                        let r = match s {
                            GraphState::Ready(id) => Ok(id),
                            GraphState::Failed(e) => {
                                let (kind, msg) = error_message(&e);
                                Err(self.vm.error(kind, msg))
                            }
                        };
                        self.vm.finish_dynamic_import(promise, r);
                        natives::release(&mut self.vm, pid);
                        self.end_task();
                    }
                }
            }
            if !host(&mut self.vm).modules.dirty {
                break;
            }
        }
    }

    /// Run a module script whose graph is complete: link, evaluate (top-
    /// level `await` continues in later microtasks) and report errors.
    pub fn run_module(&mut self, id: ModuleId, what: &str) {
        self.start_task();
        host(&mut self.vm).current_script = None;
        let r = self
            .vm
            .module_link(id)
            .and_then(|_| self.vm.module_evaluate(id, Value::Undefined));
        match r {
            // a rejection, now or after a top-level await, is reported at
            // the end of the task it happens in (`Js::report_rejections`)
            Ok(Value::Obj(p)) => {
                let pin = natives::retain(&mut self.vm, p);
                host(&mut self.vm).modules.evaluations.push((p, pin));
            }
            Ok(_) => {}
            Err(e) => self.report(&e, what),
        }
        self.end_task();
    }
}
