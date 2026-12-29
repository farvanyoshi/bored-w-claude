//! The virtual machine: frames, the interpreter loop, calls and
//! construction, exceptions, generators and garbage-collection roots.
//!
//! JS→JS calls push a [`Frame`] and continue in the same loop (no Rust
//! recursion). Calls from Rust (natives, the host) enter a nested loop that
//! returns when the frame they pushed (marked `stop`) returns. Garbage is
//! collected only at safepoints in the loop and only when no native
//! function is running, so Rust code may hold [`ObjRef`]s between calls.

use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::ast::FnKind;
use crate::builtins::proxy::is_private;
use crate::bytecode::{Code, Op};
use crate::conv::f64_to_int32;
use crate::object::*;
use crate::props_map::{Path, Protos};
use crate::value::*;

pub type JsResult = Result<Value, Value>;

/// Arguments of a native function call.
pub struct Call<'a> {
    pub this: Value,
    pub args: &'a [Value],
    pub new_target: Option<ObjRef>,
    pub callee: ObjRef,
}

impl<'a> Call<'a> {
    pub fn arg(&self, i: usize) -> Value {
        self.args.get(i).cloned().unwrap_or(Value::Undefined)
    }
}

pub type NativeFn = fn(&mut Vm, &Call) -> JsResult;

#[derive(Debug, Clone)]
pub struct TryEntry {
    pub handler: u32,
    pub sp: usize,
    pub env: Option<ObjRef>,
}

#[derive(Debug)]
pub struct Frame {
    pub code: Rc<Code>,
    pub pc: usize,
    /// Stack index of local 0 (the callee and `this` sit just below).
    pub base: usize,
    pub env: Option<ObjRef>,
    pub this: Value,
    pub func: Option<ObjRef>,
    pub new_target: Option<ObjRef>,
    /// All actual arguments (only kept when the code needs them).
    pub args: Option<Vec<Value>>,
    pub tries: Vec<TryEntry>,
    pub construct: bool,
    /// Entered from Rust: the nested loop returns when this frame returns.
    pub stop: bool,
    /// Generator / async coroutine owning this frame.
    pub gen: Option<ObjRef>,
}

impl Frame {
    fn trace(&self, out: &mut Vec<ObjRef>) {
        out.extend(self.env);
        out.extend(self.func);
        out.extend(self.new_target);
        out.extend(self.gen);
        if let Value::Obj(o) = &self.this {
            out.push(*o);
        }
        if let Some(a) = &self.args {
            for v in a {
                if let Value::Obj(o) = v {
                    out.push(*o);
                }
            }
        }
        for t in &self.tries {
            out.extend(t.env);
        }
    }
}

/// A suspended frame and its slice of the value stack.
#[derive(Debug)]
pub struct SavedFrame {
    pub frame: Frame,
    pub stack: Vec<Value>,
}

impl SavedFrame {
    pub fn trace(&self, out: &mut Vec<ObjRef>) {
        self.frame.trace(out);
        for v in &self.stack {
            if let Value::Obj(o) = v {
                out.push(*o);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrKind {
    Error,
    Type,
    Range,
    Syntax,
    Reference,
    Eval,
    Uri,
    Aggregate,
}

macro_rules! intrinsics {
    ($($name:ident),* $(,)?) => {
        /// Prototype and constructor objects of the realm.
        pub struct Intrinsics { $(pub $name: ObjRef),* }
        impl Intrinsics {
            fn placeholder() -> Intrinsics { Intrinsics { $($name: ObjRef(0)),* } }
            fn roots(&self, out: &mut Vec<ObjRef>) { $(out.push(self.$name);)* }
        }
    };
}

intrinsics!(
    eval_fn,
    object_proto,
    function_proto,
    array_proto,
    string_proto,
    number_proto,
    boolean_proto,
    symbol_proto,
    bigint_proto,
    error_proto,
    type_error_proto,
    range_error_proto,
    syntax_error_proto,
    reference_error_proto,
    eval_error_proto,
    uri_error_proto,
    aggregate_error_proto,
    iterator_proto,
    array_iter_proto,
    string_iter_proto,
    map_iter_proto,
    set_iter_proto,
    regexp_string_iter_proto,
    generator_proto,
    generator_function_proto,
    async_function_proto,
    async_generator_proto,
    async_generator_function_proto,
    promise_proto,
    map_proto,
    set_proto,
    weakmap_proto,
    weakset_proto,
    regexp_proto,
    date_proto,
    arraybuffer_proto,
    arraybuffer_ctor,
    dataview_proto,
    typedarray_proto,
    typedarray_ctor,
    ta_int8,
    ta_uint8,
    ta_uint8c,
    ta_int16,
    ta_uint16,
    ta_int32,
    ta_uint32,
    ta_float16,
    ta_float32,
    ta_float64,
    ta_bigint64,
    ta_biguint64,
    object_ctor,
    function_ctor,
    array_ctor,
    promise_ctor,
    array_values,
    string_iter_fn,
    throw_type_error,
    fn_call,
    fn_apply,
    intrinsic_call,
    async_from_sync_new,
    intl_hooks,
    regexp_ctor,
    regexp_exec,
    weakref_proto,
    finalization_registry_proto,
    suppressed_error_proto,
    using_add,
    using_dispose,
    using_dispose_async,
);

/// Well-known symbols.
pub struct WellKnown {
    pub iterator: Sym,
    pub async_iterator: Sym,
    pub has_instance: Sym,
    pub to_primitive: Sym,
    pub to_string_tag: Sym,
    pub species: Sym,
    pub is_concat_spreadable: Sym,
    pub unscopables: Sym,
    pub match_: Sym,
    pub match_all: Sym,
    pub replace: Sym,
    pub search: Sym,
    pub split: Sym,
    pub dispose: Sym,
    pub async_dispose: Sym,
}

/// Frequently used property keys.
pub struct Names {
    pub length: PropKey,
    pub prototype: PropKey,
    pub constructor: PropKey,
    pub name: PropKey,
    pub message: PropKey,
    pub stack: PropKey,
    pub value: PropKey,
    pub done: PropKey,
    pub next: PropKey,
    pub get: PropKey,
    pub set: PropKey,
    pub enumerable: PropKey,
    pub configurable: PropKey,
    pub writable: PropKey,
    pub to_string: PropKey,
    pub value_of: PropKey,
    pub return_: PropKey,
    pub throw_: PropKey,
    pub then: PropKey,
    pub raw: PropKey,
    pub last_index: PropKey,
    pub callee: PropKey,
    pub cause: PropKey,
    pub index: PropKey,
    pub input: PropKey,
    pub groups: PropKey,
    pub to_json: PropKey,
    pub errors: PropKey,
    /// Private key of the marker object `return()` throws through a
    /// generator so that its `finally` blocks run.
    pub gen_return: PropKey,
    /// Private key holding a WeakRef's symbol target.
    pub weakref_target: PropKey,
    /// Private key holding a FinalizationRegistry's `[[Cells]]` (a weak token set).
    pub fr_cells: PropKey,
}

/// How a suspended coroutine is resumed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResumeMode {
    Next,
    Throw,
    Return,
}

/// A queued microtask.
pub enum Job {
    Reaction {
        reaction: Reaction,
        arg: Value,
        rejected: bool,
    },
    Thenable {
        promise: ObjRef,
        thenable: Value,
        then: Value,
    },
    Callback {
        f: Value,
        args: Vec<Value>,
    },
}

/// Host hooks.
pub struct Host {
    /// console.* output: (level, text).
    pub console: Box<dyn FnMut(&str, &str)>,
    /// Milliseconds since the epoch.
    pub now: Box<dyn Fn() -> f64>,
    /// Local time zone offset in minutes for a UTC time (ms), e.g. -60 for UTC+1.
    pub tz_offset: Box<dyn Fn(f64) -> f64>,
    /// Name of the local time zone at a UTC time, for Date's toString.
    pub tz_name: Box<dyn Fn(f64) -> String>,
    /// Embedder state, reachable from host native functions.
    pub data: Option<Box<dyn std::any::Any>>,
    /// Synchronous module source loader `(specifier, referrer url) ->
    /// source` (used by `import()` without `dynamic_import`, and by
    /// `Vm::load_module_graph`).
    pub load_module: Option<crate::module::ModuleLoader>,
    /// Asynchronous `import()`: `(specifier, referrer url, promise)`; the
    /// host loads the graph and calls `Vm::finish_dynamic_import`.
    pub dynamic_import: Option<fn(&mut Vm, &str, &str, ObjRef)>,
    /// Adds host properties to `import.meta` objects `(meta, url)`.
    pub import_meta: Option<fn(&mut Vm, ObjRef, &str)>,
}

impl Default for Host {
    fn default() -> Host {
        Host {
            console: Box::new(|level, text| {
                if level == "error" || level == "warn" {
                    eprintln!("{text}");
                } else {
                    println!("{text}");
                }
            }),
            now: Box::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs_f64() * 1000.0)
                    .unwrap_or(0.0)
            }),
            tz_offset: Box::new(|_| 0.0),
            tz_name: Box::new(|_| "Coordinated Universal Time".to_string()),
            data: None,
            load_module: None,
            dynamic_import: None,
            import_meta: None,
        }
    }
}

const MAX_FRAMES: usize = 20_000;

/// Deterministic work counters (read by the benchmarks, `cs-bench`). They
/// depend only on the script and the allocation counts, never on timing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Units of work: loop back-edges, calls and native-loop steps (the
    /// events that also meter the deadline), not every instruction.
    pub steps: u64,
    /// Collections run.
    pub gc_cycles: u64,
    /// The most live heap objects seen (sampled at each collection and by
    /// `Vm::stats`).
    pub peak_objects: u64,
}

const MAX_NATIVE_DEPTH: u32 = 400;

pub struct Vm {
    pub heap: Heap,
    pub stack: Vec<Value>,
    pub frames: Vec<Frame>,
    pub realm: Intrinsics,
    pub sym: WellKnown,
    pub names: Names,
    pub global: ObjRef,
    /// Top-level let/const/class bindings: name → slot in `lex_slots`.
    pub global_lex: crate::fxhash::FxHashMap<JsStr, u32>,
    /// (value, is_const) of each top-level lexical binding.
    pub lex_slots: Vec<(Value, bool)>,
    lex_names: Vec<JsStr>,
    /// Distinguishes VMs sharing compiled code (the prelude) in caches.
    vm_id: u16,
    /// Bumped when a global lexical binding is declared (it may shadow a
    /// cached global object property).
    global_epoch: u16,
    pub jobs: VecDeque<Job>,
    /// The error of the last job that was terminated.
    pub stopped_job: Option<String>,
    pub native_depth: u32,
    pub persistent: HashMap<u32, Value>,
    next_persistent: u32,
    /// Named-property getter for host objects whose `HostData::legacy_named`
    /// is set (`fn(obj, key)`, undefined = no such name). The host roots it
    /// with `persist`.
    pub named_get: Option<ObjRef>,
    /// Brings the [`HostData::items`] of a host object up to date.
    pub fresh_list: Option<fn(&mut Vm, ObjRef)>,
    pub templates: HashMap<(usize, u32), ObjRef>,
    pub symbol_registry: HashMap<JsStr, Sym>,
    pub host: Host,
    /// Instruction budget and deadline for the current task.
    pub budget: Option<u64>,
    pub deadline: Option<Instant>,
    /// Set from another thread: the running script ends as at its deadline.
    pub interrupt: Option<Arc<AtomicBool>>,
    /// The longest string scripts may build, in code units:
    /// [`MAX_STRING_LEN`] unless the embedder lowers it.
    pub max_string_len: usize,
    pub terminating: bool,
    /// Set where strings may not become code (`eval`, `Function`): what the
    /// `EvalError` says.
    pub no_eval: Option<String>,
    /// Array.prototype or Object.prototype has had an index key defined: the
    /// array fast paths (which ignore the prototype chain) are off.
    pub proto_indexed: bool,
    /// The embedder's memory budget: true when the process is over it.
    /// Checked with the deadline: over it, a collection is asked for, and
    /// if that does not help the script is stopped with "Out of memory".
    pub over_memory: Option<fn() -> bool>,
    /// The embedder's budget for one big allocation (an ArrayBuffer):
    /// true when `n` more bytes would take the process over it.
    pub would_exceed: Option<fn(usize) -> bool>,
    /// Checks in a row that found the process over the budget; the first
    /// asks for a collection, and a few more give it time to run.
    memory_pressed: u8,
    /// Calls since the limits were last checked (loops count separately).
    call_ticks: u32,
    /// Work counters; see [`Stats`].
    pub stats: Stats,
    /// Promises rejected without a handler (reported by the host).
    pub unhandled: Vec<ObjRef>,
    /// Native objects that must stay alive while Rust holds them.
    pub temp_roots: Vec<Value>,
    /// Arrays being joined (cycle guard for join/toString).
    pub join_stack: Vec<ObjRef>,
    /// How the coroutine being resumed continues (read by `YieldStar`).
    pub resume_mode: ResumeMode,
    /// True when the last suspended yield returned an iterator result object verbatim (`yield*`).
    pub raw_yield: bool,
    /// Compiled patterns by (source, flags).
    pub regex_cache: crate::fxhash::FxHashMap<(JsStr, JsStr), Rc<crate::regex::Regex>>,
    /// The legacy `RegExp.$1`-style statics: the last successful match.
    pub regexp_statics: crate::regexp::Statics,
    /// Module records (`crate::module`) and the URL → id map.
    pub modules: Vec<crate::module::ModuleRecord>,
    pub module_map: HashMap<String, crate::module::ModuleId>,
    /// Orders pending async module evaluations.
    pub(crate) module_async_count: u64,
}

fn names() -> Names {
    let k = |s: &str| PropKey::Str(JsStr::new(s));
    Names {
        length: k("length"),
        prototype: k("prototype"),
        constructor: k("constructor"),
        name: k("name"),
        message: k("message"),
        stack: k("stack"),
        value: k("value"),
        done: k("done"),
        next: k("next"),
        get: k("get"),
        set: k("set"),
        enumerable: k("enumerable"),
        configurable: k("configurable"),
        writable: k("writable"),
        to_string: k("toString"),
        value_of: k("valueOf"),
        return_: k("return"),
        throw_: k("throw"),
        then: k("then"),
        raw: k("raw"),
        last_index: k("lastIndex"),
        callee: k("callee"),
        cause: k("cause"),
        index: k("index"),
        input: k("input"),
        groups: k("groups"),
        to_json: k("toJSON"),
        errors: k("errors"),
        gen_return: PropKey::Sym(Sym::private(JsStr::new("generator return"))),
        weakref_target: PropKey::Sym(Sym::private(JsStr::new("weakref target"))),
        fr_cells: PropKey::Sym(Sym::private(JsStr::new("finalization registry cells"))),
    }
}

impl Default for Vm {
    fn default() -> Self {
        Vm::new()
    }
}

impl Vm {
    pub fn new() -> Vm {
        let s = |d: &str| Sym::new(Some(JsStr::new(d)));
        let sym = WellKnown {
            iterator: s("Symbol.iterator"),
            async_iterator: s("Symbol.asyncIterator"),
            has_instance: s("Symbol.hasInstance"),
            to_primitive: s("Symbol.toPrimitive"),
            to_string_tag: s("Symbol.toStringTag"),
            species: s("Symbol.species"),
            is_concat_spreadable: s("Symbol.isConcatSpreadable"),
            unscopables: s("Symbol.unscopables"),
            match_: s("Symbol.match"),
            match_all: s("Symbol.matchAll"),
            replace: s("Symbol.replace"),
            search: s("Symbol.search"),
            split: s("Symbol.split"),
            dispose: s("Symbol.dispose"),
            async_dispose: s("Symbol.asyncDispose"),
        };
        let mut vm = Vm {
            heap: Heap::default(),
            stack: Vec::with_capacity(4096),
            frames: Vec::new(),
            realm: Intrinsics::placeholder(),
            sym,
            names: names(),
            global: ObjRef(0),
            global_lex: crate::fxhash::map(),
            lex_slots: Vec::new(),
            lex_names: Vec::new(),
            vm_id: {
                static NEXT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(1);
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            },
            global_epoch: 1,
            jobs: VecDeque::new(),
            stopped_job: None,
            native_depth: 0,
            persistent: HashMap::new(),
            next_persistent: 1,
            named_get: None,
            fresh_list: None,
            templates: HashMap::new(),
            symbol_registry: HashMap::new(),
            host: Host::default(),
            budget: None,
            deadline: None,
            interrupt: None,
            max_string_len: MAX_STRING_LEN,
            terminating: false,
            no_eval: None,
            proto_indexed: false,
            over_memory: None,
            would_exceed: None,
            memory_pressed: 0,
            call_ticks: 0,
            stats: Stats::default(),
            unhandled: Vec::new(),
            temp_roots: Vec::new(),
            join_stack: Vec::new(),
            resume_mode: ResumeMode::Next,
            raw_yield: false,
            regex_cache: crate::fxhash::map(),
            regexp_statics: Default::default(),
            modules: Vec::new(),
            module_map: HashMap::new(),
            module_async_count: 0,
        };
        crate::builtins::install(&mut vm);
        vm
    }

    // ------------------------------------------------------------ allocation

    pub fn alloc(&mut self, o: Object) -> ObjRef {
        self.heap.alloc(o)
    }

    pub fn new_object(&mut self) -> ObjRef {
        let p = self.realm.object_proto;
        self.heap.alloc(Object::new(Some(p), Kind::Ordinary))
    }

    pub fn new_object_with_proto(&mut self, proto: Option<ObjRef>) -> ObjRef {
        self.heap.alloc(Object::new(proto, Kind::Ordinary))
    }

    pub fn new_array(&mut self, v: Vec<Value>) -> ObjRef {
        let p = self.realm.array_proto;
        self.heap.alloc(Object::new(Some(p), Kind::Array(v)))
    }

    pub fn persist(&mut self, v: Value) -> u32 {
        let id = self.next_persistent;
        self.next_persistent += 1;
        self.persistent.insert(id, v);
        id
    }

    pub fn unpersist(&mut self, id: u32) {
        self.persistent.remove(&id);
    }

    // ------------------------------------------------------------ errors

    fn error_proto(&self, kind: ErrKind) -> ObjRef {
        match kind {
            ErrKind::Error => self.realm.error_proto,
            ErrKind::Type => self.realm.type_error_proto,
            ErrKind::Range => self.realm.range_error_proto,
            ErrKind::Syntax => self.realm.syntax_error_proto,
            ErrKind::Reference => self.realm.reference_error_proto,
            ErrKind::Eval => self.realm.eval_error_proto,
            ErrKind::Uri => self.realm.uri_error_proto,
            ErrKind::Aggregate => self.realm.aggregate_error_proto,
        }
    }

    /// The current call stack, formatted like V8's `stack`.
    pub fn stack_trace(&self) -> String {
        let mut s = String::new();
        for f in self.frames.iter().rev().take(30) {
            let name = f.code.name.to_rust();
            let line = f.code.line_at(f.pc.saturating_sub(1));
            let loc = format!("{}:{}", f.code.file, line);
            if f.code.is_script {
                s.push_str(&format!("\n    at {loc}"));
            } else {
                s.push_str(&format!(
                    "\n    at {} ({loc})",
                    if name.is_empty() {
                        "<anonymous>"
                    } else {
                        &name
                    }
                ));
            }
        }
        s
    }

    pub fn make_error(&mut self, proto: ObjRef, msg: &str) -> ObjRef {
        let e = self.heap.alloc(Object::new(Some(proto), Kind::Error));
        if !msg.is_empty() {
            let k = self.names.message.clone();
            self.heap
                .get_mut(e)
                .props
                .insert(k, Prop::data(Value::str(msg), WC));
        }
        // stack: "Name: message\n    at ..."
        let name = match self.get_prop(proto, &self.names.name.clone(), &Value::Obj(proto)) {
            Ok(Value::Str(s)) => s.to_rust(),
            _ => "Error".into(),
        };
        let head = if msg.is_empty() {
            name
        } else {
            format!("{name}: {msg}")
        };
        let st = format!("{head}{}", self.stack_trace());
        let k = self.names.stack.clone();
        self.heap
            .get_mut(e)
            .props
            .insert(k, Prop::data(Value::str(&st), WC));
        e
    }

    pub fn error(&mut self, kind: ErrKind, msg: impl AsRef<str>) -> Value {
        let p = self.error_proto(kind);
        Value::Obj(self.make_error(p, msg.as_ref()))
    }

    pub fn throw<T>(&mut self, kind: ErrKind, msg: impl AsRef<str>) -> Result<T, Value> {
        Err(self.error(kind, msg))
    }

    pub fn type_error<T>(&mut self, msg: impl AsRef<str>) -> Result<T, Value> {
        self.throw(ErrKind::Type, msg)
    }

    /// `x + y` for two strings, within the string length limit.
    pub fn concat_strings(&mut self, x: &JsStr, y: &JsStr) -> JsResult {
        self.check_string_len(x.len().saturating_add(y.len()))?;
        Ok(Value::Str(x.concat(y)))
    }

    /// Throw `RangeError: Invalid string length` unless a string of `len`
    /// code units is within [`Vm::max_string_len`]. Natives that build
    /// strings check before they allocate, so a script can't make one
    /// that doesn't fit in memory (a failed allocation aborts the process).
    pub fn check_string_len(&mut self, len: usize) -> Result<(), Value> {
        if len > self.max_string_len {
            return self.throw(ErrKind::Range, "Invalid string length");
        }
        Ok(())
    }

    /// Describe a value for error messages.
    pub fn describe(&self, v: &Value) -> String {
        match v {
            Value::Undefined | Value::Empty => "undefined".into(),
            Value::Null => "null".into(),
            Value::Bool(b) => b.to_string(),
            Value::Num(n) => crate::numfmt::to_js_string(*n),
            Value::Str(s) => {
                let r = s.to_rust();
                if r.chars().count() > 40 {
                    format!("\"{}…\"", r.chars().take(40).collect::<String>())
                } else {
                    format!("\"{r}\"")
                }
            }
            Value::Sym(s) => format!(
                "Symbol({})",
                s.desc().map(|d| d.to_rust()).unwrap_or_default()
            ),
            Value::BigInt(b) => format!("{}n", b.to_string_radix(10)),
            Value::Obj(o) => match &self.heap.get(*o).kind {
                Kind::Closure(c) => format!("function {}", c.code.name),
                Kind::Native(_) | Kind::Bound(_) => "function".into(),
                Kind::Array(_) => "[object Array]".into(),
                k => format!("#<{}>", k.name()),
            },
        }
    }

    // ------------------------------------------------------------ GC

    pub fn gc(&mut self) -> usize {
        self.stats.gc_cycles += 1;
        self.stats.peak_objects = self.stats.peak_objects.max(self.heap.live as u64);
        let mut roots: Vec<ObjRef> = Vec::with_capacity(1024);
        roots.push(self.global);
        self.realm.roots(&mut roots);
        for v in self
            .stack
            .iter()
            .chain(self.persistent.values())
            .chain(self.temp_roots.iter())
        {
            if let Value::Obj(o) = v {
                roots.push(*o);
            }
        }
        for f in &self.frames {
            f.trace(&mut roots);
        }
        for (v, _) in &self.lex_slots {
            if let Value::Obj(o) = v {
                roots.push(*o);
            }
        }
        roots.extend(self.templates.values().copied());
        roots.extend(self.unhandled.iter().copied());
        self.module_roots(&mut roots);
        for j in &self.jobs {
            let mut push = |v: &Value| {
                if let Value::Obj(o) = v {
                    roots.push(*o);
                }
            };
            match j {
                Job::Reaction { reaction, arg, .. } => {
                    push(arg);
                    match &reaction.kind {
                        ReactionKind::Then {
                            handler,
                            capability,
                        } => {
                            if let Some(h) = handler {
                                push(h);
                            }
                            if let Some((p, a, b)) = capability {
                                push(&Value::Obj(*p));
                                push(a);
                                push(b);
                            }
                        }
                        ReactionKind::Resume { coroutine }
                        | ReactionKind::ReturnAwait { coroutine, .. } => {
                            push(&Value::Obj(*coroutine))
                        }
                    }
                }
                Job::Thenable {
                    promise,
                    thenable,
                    then,
                } => {
                    push(&Value::Obj(*promise));
                    push(thenable);
                    push(then);
                }
                Job::Callback { f, args } => {
                    push(f);
                    args.iter().for_each(&mut push);
                }
            }
        }
        self.heap.collect(roots)
    }

    /// The work counters so far, with `peak_objects` brought up to date.
    pub fn stats(&self) -> Stats {
        let mut s = self.stats;
        s.peak_objects = s.peak_objects.max(self.heap.live as u64);
        s
    }

    // ------------------------------------------------------------ helpers

    pub fn is_callable(&self, v: &Value) -> bool {
        match v {
            Value::Obj(o) => self.heap.get(*o).is_callable(),
            _ => false,
        }
    }

    pub fn is_constructor(&self, v: &Value) -> bool {
        match v {
            Value::Obj(o) => match &self.heap.get(*o).kind {
                Kind::Closure(c) => c.code.is_constructor(),
                Kind::Native(n) => n.ctor,
                Kind::Bound(b) => self.is_constructor(&Value::Obj(b.target)),
                Kind::Proxy(p) => p.ctor,
                _ => false,
            },
            _ => false,
        }
    }

    fn env_at(&self, fi: usize, depth: u16) -> ObjRef {
        let mut e = self.frames[fi].env.expect("kelp: missing environment");
        for _ in 0..depth {
            e = match &self.heap.get(e).kind {
                Kind::Env(env) => env.parent.expect("kelp: environment chain too short"),
                _ => unreachable!("kelp: not an environment"),
            };
        }
        e
    }

    fn this_uninitialised<T>(&mut self) -> Result<T, Value> {
        self.throw(ErrKind::Reference, "Must call super constructor in derived class before accessing 'this' or returning from derived constructor")
    }

    /// ReferenceError for reading a binding in its temporal dead zone.
    fn tdz_error<T>(&mut self, code: &Code, c: u32) -> Result<T, Value> {
        let name = Self::const_str(code, c);
        self.throw(
            ErrKind::Reference,
            format!("Cannot access '{name}' before initialization"),
        )
    }

    fn env_slot(heap: &Heap, e: ObjRef, k: u16) -> &Value {
        match &heap.get(e).kind {
            Kind::Env(env) => &env.slots[k as usize],
            _ => unreachable!(),
        }
    }

    fn env_set(&mut self, e: ObjRef, k: u16, v: Value) {
        if let Kind::Env(env) = &mut self.heap.get_mut(e).kind {
            env.slots[k as usize] = v;
        }
    }

    fn const_key(code: &Code, c: u32) -> PropKey {
        match &code.consts[c as usize] {
            Value::Str(s) => PropKey::Str(s.clone()),
            Value::Num(n) => PropKey::Str(JsStr::new(&crate::numfmt::to_js_string(*n))),
            _ => PropKey::Str(JsStr::empty()),
        }
    }

    /// Is key `k` of any object that `finds_by_list` in its key list, if it
    /// has it? Numbers and the `length` of arrays, for example, are not.
    fn is_listed_name(k: &PropKey) -> bool {
        let PropKey::Str(s) = k else { return false };
        let first = s.units().first().copied().unwrap_or(0);
        let word = (first < 128 && (first as u8).is_ascii_alphabetic())
            || [b'_' as u16, b'$' as u16].contains(&first);
        word && !["length", "NaN", "Infinity"].iter().any(|n| s.eq_str(n))
    }

    fn finds_by_list(obj: &Object) -> bool {
        match &obj.kind {
            Kind::Proxy(_) | Kind::Namespace(_) => false,
            Kind::Host(h) => !h.legacy_named(),
            _ => !obj.lazy,
        }
    }

    /// `o.name` in bytecode, `name` being constant `c`: at once if `o` and
    /// what it inherits from have the same keys as the object before it here.
    #[inline]
    fn get_at(&mut self, o: &Value, code: &Code, c: u32) -> JsResult {
        let up = match o {
            Value::Obj(r) => {
                let obj = self.heap.get(*r);
                if !Self::finds_by_list(obj) {
                    return self.get(o, &Self::const_key(code, c));
                }
                let site = &code.ic().sites[c as usize];
                let at = match obj.props.seen(site.get()) {
                    Some(at) => at,
                    None => {
                        let k = Self::const_key(code, c);
                        let is_len = k == self.names.length;
                        if !is_len && !Self::is_listed_name(&k) {
                            return self.get(o, &k);
                        }
                        if is_len && matches!(obj.kind, Kind::Array(_) | Kind::String(_)) {
                            return self.get(o, &k);
                        }
                        let found = obj.props.site(&k);
                        let at = obj.props.seen(found).flatten();
                        if !is_len || at.is_some() {
                            site.set(found);
                        }
                        at
                    }
                };
                if let Some(i) = at {
                    return self.read_slot(*r, i, o);
                }
                obj.proto
            }
            Value::Str(_) => Some(self.realm.string_proto),
            _ => return self.get(o, &Self::const_key(code, c)),
        };
        // the borrow ends here: a getter may run this read again
        let found = Self::follow(&self.heap, up, &code.ic().paths[c as usize].borrow());
        if let Some((r, i)) = found {
            return self.read_slot(r, i, o);
        }
        let k = Self::const_key(code, c);
        if Self::is_listed_name(&k) {
            if let Some(path) = self.path_to(up, &k) {
                *code.ic().paths[c as usize].borrow_mut() = path;
            }
        }
        match (o, up) {
            (Value::Obj(_), Some(p)) => self.get_prop(p, &k, o),
            (Value::Obj(_), None) => Ok(Value::Undefined),
            _ => self.get(o, &k),
        }
    }

    /// What [`Vm::get_at`] gives when this read has met the object's key
    /// list before and finds a plain value.
    #[inline]
    fn seen_at<'a>(
        heap: &'a Heap,
        string_proto: ObjRef,
        o: &Value,
        code: &Code,
        c: u32,
    ) -> Option<&'a Value> {
        let ic = code.ic();
        let up = match o {
            Value::Obj(r) => {
                let obj = heap.get(*r);
                if !Self::finds_by_list(obj) {
                    return None;
                }
                match obj.props.seen(ic.sites[c as usize].get())? {
                    Some(i) => return obj.props.at(i).data(),
                    None => obj.proto,
                }
            }
            Value::Str(_) => Some(string_proto),
            _ => return None,
        };
        let (r, i) = Self::follow(heap, up, &ic.paths[c as usize].borrow())?;
        heap.get(r).props.at(i).data()
    }

    /// `o.name` when that is the length of an array or a string.
    #[inline]
    fn length_at(heap: &Heap, o: &Value, code: &Code, c: u32) -> Option<f64> {
        let n = match o {
            Value::Obj(r) => match &heap.get(*r).kind {
                Kind::Array(el) => el.len(),
                _ => return None,
            },
            Value::Str(s) => s.len(),
            _ => return None,
        };
        let Value::Str(name) = &code.consts[c as usize] else {
            return None;
        };
        (name.len() == 6 && name.eq_str("length")).then_some(n as f64)
    }

    /// Element `k` of an array or `arguments` object, if it is there.
    #[inline]
    fn item(heap: &Heap, o: ObjRef, k: f64) -> Option<&Value> {
        let i = k as usize;
        if i as f64 != k {
            return None;
        }
        let obj = heap.get(o);
        if let Kind::Array(el) = &obj.kind {
            return el.get(i).filter(|v| !matches!(v, Value::Empty));
        }
        Self::arg_item(heap, obj, i)
    }

    fn arg_item<'a>(heap: &'a Heap, obj: &'a Object, i: usize) -> Option<&'a Value> {
        match &obj.kind {
            Kind::Arguments(None) if i < obj.args_dense as usize => obj.props.at(i).data(),
            Kind::Arguments(Some(m)) => {
                let slot = (*m.slots.get(i)?)? as usize;
                let Kind::Env(e) = &heap.get(m.env).kind else {
                    return None;
                };
                e.slots.get(slot)
            }
            _ => None,
        }
    }

    #[inline]
    fn read_slot(&mut self, holder: ObjRef, i: usize, receiver: &Value) -> JsResult {
        match self.heap.get(holder).props.at(i) {
            Slot::Data(v) => Ok(v.clone()),
            Slot::Accessor(Some(g), _) => self.call(&Value::Obj(*g), receiver.clone(), &[]),
            Slot::Accessor(None, _) => Ok(Value::Undefined),
        }
    }

    /// The object at the end of `path` and where in it the key is, if the
    /// objects from `cur` on have the key lists of the path.
    #[inline]
    fn follow(heap: &Heap, mut cur: Option<ObjRef>, path: &Path) -> Option<(ObjRef, usize)> {
        let (last, before) = path.lists.split_last()?;
        for id in before {
            let obj = heap.get(cur?);
            if obj.props.list_id() != *id || !Self::finds_by_list(obj) {
                return None;
            }
            cur = obj.proto;
        }
        let obj = heap.get(cur?);
        (obj.props.list_id() == *last && Self::finds_by_list(obj)).then_some((cur?, path.at))
    }

    fn path_to(&self, mut cur: Option<ObjRef>, k: &PropKey) -> Option<Path> {
        let mut path = Path::default();
        for _ in 0..8 {
            let obj = self.heap.get(cur?);
            if !Self::finds_by_list(obj) {
                return None;
            }
            path.lists.push(obj.props.list_id());
            if let Some(i) = obj.props.position(k) {
                path.at = i;
                return Some(path);
            }
            cur = obj.proto;
        }
        None
    }

    /// `o.name = v` likewise, if `o` has a writable `name` of its own;
    /// false when it is not done.
    #[inline]
    fn set_at(heap: &mut Heap, o: &Value, code: &Code, c: u32, v: &Value) -> bool {
        let Value::Obj(r) = o else { return false };
        let obj = heap.get_mut(*r);
        if !matches!(obj.kind, Kind::Ordinary) || obj.lazy {
            return false;
        }
        let site = &code.ic().sites[c as usize];
        let at = match obj.props.seen(site.get()) {
            Some(at) => at,
            None => {
                let k = Self::const_key(code, c);
                let is_len = matches!(&k, PropKey::Str(s) if s.len() == 6 && s.eq_str("length"));
                if !is_len && !Self::is_listed_name(&k) {
                    return false;
                }
                let found = obj.props.site(&k);
                let at = obj.props.seen(found).flatten();
                if at.is_some() {
                    site.set(found);
                }
                at
            }
        };
        let Some(i) = at else { return false };
        let writable = obj.props.flags_at(i) & WRITABLE != 0;
        let slot = obj.props.at_mut(i);
        let plain = writable && matches!(slot, Slot::Data(_));
        if plain {
            *slot = Slot::Data(v.clone());
        }
        plain
    }

    /// Is this an object whose keys are all in its key list?
    pub(crate) fn is_plain(&self, o: ObjRef) -> bool {
        let obj = self.heap.get(o);
        matches!(obj.kind, Kind::Ordinary) && !obj.lazy
    }

    /// The key lists of what `o` inherits from, if all of them are plain
    /// objects without `k`.
    fn protos_without(&self, o: ObjRef, k: &PropKey) -> Option<Protos> {
        let (mut ids, mut cur) = (Protos::default(), self.heap.get(o).proto);
        for id in &mut ids {
            let Some(p) = cur else { break };
            let obj = self.heap.get(p);
            if !self.is_plain(p) || obj.props.contains(k) {
                return None;
            }
            *id = obj.props.list_id();
            cur = obj.proto;
        }
        cur.is_none().then_some(ids)
    }

    fn has_protos(&self, o: ObjRef, ids: &Protos) -> bool {
        let mut cur = self.heap.get(o).proto;
        for id in ids {
            let Some(p) = cur else { return *id == 0 };
            let obj = self.heap.get(p);
            if !self.is_plain(p) || obj.props.list_id() != *id {
                return false;
            }
            cur = obj.proto;
        }
        cur.is_none()
    }

    /// `o.name = v` that adds `name`, or in a literal (`own`) defines it,
    /// by the step an object with the same keys took here.
    #[inline]
    fn add_at(&mut self, o: ObjRef, code: &Code, c: u32, v: &Value, own: bool) -> bool {
        let step = code.ic().steps[c as usize].borrow();
        let Some(step) = &*step else { return false };
        if !self.is_plain(o) || !self.heap.get(o).extensible {
            return false;
        }
        (own || self.has_protos(o, &step.protos))
            && (self.heap.get_mut(o).props).take_step(step, Prop::data(v.clone(), WEC))
    }

    /// `o.name = v` the long way, remembering the step if it adds `name`.
    fn put_at(&mut self, o: &Value, code: &Code, c: u32, v: &Value) -> Result<(), Value> {
        let k = Self::const_key(code, c);
        let before = o.as_obj().filter(|&r| self.is_plain(r)).and_then(|r| {
            let from = self.heap.get(r).props.list_id();
            Some((r, from, self.protos_without(r, &k)?))
        });
        self.put(o, k, v.clone(), code.strict)?;
        if let Some((r, from, protos)) = before {
            if let Some(step) = self.heap.get(r).props.step_from(from, protos) {
                *code.ic().steps[c as usize].borrow_mut() = Some(Box::new(step));
            }
        }
        Ok(())
    }

    fn const_str(code: &Code, c: u32) -> JsStr {
        match &code.consts[c as usize] {
            Value::Str(s) => s.clone(),
            _ => JsStr::empty(),
        }
    }

    /// Create a function object for `code` in frame `fi`.
    fn make_closure(&mut self, code: &Rc<Code>, fi: usize) -> Value {
        let f = &self.frames[fi];
        let arrow = code.kind == FnKind::Arrow;
        let (arrow_env, home) = if arrow {
            let home = f.func.and_then(|fo| match &self.heap.get(fo).kind {
                Kind::Closure(c) => c.home,
                _ => None,
            });
            (
                Some(Box::new((
                    f.this.clone(),
                    f.new_target.map(Value::Obj).unwrap_or(Value::Undefined),
                ))),
                home,
            )
        } else {
            (None, None)
        };
        let proto = if code.is_async && code.is_gen {
            self.realm.async_generator_function_proto
        } else if code.is_gen {
            self.realm.generator_function_proto
        } else if code.is_async {
            self.realm.async_function_proto
        } else {
            self.realm.function_proto
        };
        let env = f.env;
        let mut o = Object::new(
            Some(proto),
            Kind::Closure(Box::new(Closure {
                code: code.clone(),
                env,
                home,
                fields: None,
                arrow: arrow_env,
            })),
        );
        o.lazy = true;
        Value::Obj(self.heap.alloc(o))
    }

    /// Create `name`/`length`/`prototype` of a function on first use.
    pub fn materialize(&mut self, o: ObjRef) {
        let obj = self.heap.get_mut(o);
        if !obj.lazy {
            return;
        }
        obj.lazy = false;
        let Kind::Closure(c) = &obj.kind else { return };
        let code = c.code.clone();
        let lk = self.names.length.clone();
        let nk = self.names.name.clone();
        let obj = self.heap.get_mut(o);
        if !obj.props.contains(&lk) {
            obj.props
                .insert(lk, Prop::data(Value::Num(code.length as f64), CONFIGURABLE));
        }
        if !obj.props.contains(&nk) {
            obj.props
                .insert(nk, Prop::data(Value::Str(code.name.clone()), CONFIGURABLE));
        }
        let pk = self.names.prototype.clone();
        if self.heap.get(o).props.contains(&pk) {
            return;
        }
        if code.is_gen {
            let gp = if code.is_async {
                self.realm.async_generator_proto
            } else {
                self.realm.generator_proto
            };
            let p = self.new_object_with_proto(Some(gp));
            self.heap
                .get_mut(o)
                .props
                .insert(pk, Prop::data(Value::Obj(p), WRITABLE));
        } else if code.is_constructor()
            && !matches!(code.kind, FnKind::ClassCtor | FnKind::DerivedCtor)
        {
            let p = self.new_object();
            let ck = self.names.constructor.clone();
            self.heap
                .get_mut(p)
                .props
                .insert(ck, Prop::data(Value::Obj(o), WC));
            self.heap
                .get_mut(o)
                .props
                .insert(pk, Prop::data(Value::Obj(p), WRITABLE));
        }
    }

    // ------------------------------------------------------------ calls

    /// Call `f` from Rust.
    pub fn call(&mut self, f: &Value, this: Value, args: &[Value]) -> JsResult {
        let _entry = crate::stack::Entry::new();
        let Value::Obj(fo) = f else {
            let d = self.describe(f);
            return self.type_error(format!("{d} is not a function"));
        };
        let fo = *fo;
        match &self.heap.get(fo).kind {
            Kind::Closure(c) => {
                let trim = if !c.code.needs_args && args.len() > c.code.nparams as usize {
                    c.code.nparams as usize
                } else {
                    args.len()
                };
                if self.native_depth > MAX_NATIVE_DEPTH || !crate::stack::ok() {
                    return self.throw(ErrKind::Range, "Maximum call stack size exceeded");
                }
                let args = &args[..trim];
                let fpos = self.stack.len();
                self.stack.push(f.clone());
                self.stack.push(this);
                self.stack.extend_from_slice(args);
                self.enter_closure(fo, fpos, args.len(), None, false, true)?;
                self.native_depth += 1;
                let depth_guard = self.native_depth;
                let r = self.run();
                debug_assert!(self.native_depth == depth_guard);
                self.native_depth -= 1;
                r
            }
            Kind::Native(_) => self.call_native(fo, this, args, None),
            Kind::Bound(b) => {
                let (t, bt, mut ba) = (b.target, b.this.clone(), b.args.clone());
                ba.extend_from_slice(args);
                self.call(&Value::Obj(t), bt, &ba)
            }
            Kind::Proxy(p) if p.callable => self.proxy_call(fo, this, args),
            _ => {
                let d = self.describe(f);
                self.type_error(format!("{d} is not a function"))
            }
        }
    }

    /// `new f(...args)` from Rust.
    pub fn construct(&mut self, f: &Value, args: &[Value], new_target: Option<ObjRef>) -> JsResult {
        let _entry = crate::stack::Entry::new();
        if !self.is_constructor(f) {
            let d = self.describe(f);
            return self.type_error(format!("{d} is not a constructor"));
        }
        let fo = f.as_obj().unwrap();
        let nt = new_target.unwrap_or(fo);
        match &self.heap.get(fo).kind {
            Kind::Closure(c) => {
                let derived = c.code.kind == FnKind::DerivedCtor;
                let this = if derived {
                    Value::Empty
                } else {
                    let p = self.proto_from_ctor(nt, self.realm.object_proto)?;
                    Value::Obj(self.new_object_with_proto(Some(p)))
                };
                if self.native_depth > MAX_NATIVE_DEPTH || !crate::stack::ok() {
                    return self.throw(ErrKind::Range, "Maximum call stack size exceeded");
                }
                let fpos = self.stack.len();
                self.stack.push(f.clone());
                self.stack.push(this);
                self.stack.extend_from_slice(args);
                self.enter_closure(fo, fpos, args.len(), Some(nt), true, true)?;
                self.native_depth += 1;
                let r = self.run();
                self.native_depth -= 1;
                r
            }
            Kind::Native(_) => self.call_native(fo, Value::Undefined, args, Some(nt)),
            Kind::Bound(b) => {
                let (t, mut ba) = (b.target, b.args.clone());
                ba.extend_from_slice(args);
                let nt2 = if nt == fo { t } else { nt };
                self.construct(&Value::Obj(t), &ba, Some(nt2))
            }
            Kind::Proxy(_) => self.proxy_construct(fo, args, nt),
            _ => self.type_error("not a constructor"),
        }
    }

    /// ECMA-262 GetFunctionRealm: throws TypeError on a revoked proxy chain.
    fn check_function_realm(&mut self, mut o: ObjRef) -> Result<(), Value> {
        for _ in 0..10_000 {
            match &self.heap.get(o).kind {
                Kind::Bound(b) => o = b.target,
                Kind::Proxy(p) => match p.target {
                    Some(t) => o = t,
                    None => {
                        return self.type_error("Cannot perform 'construct' on a revoked proxy")
                    }
                },
                _ => return Ok(()),
            }
        }
        Ok(())
    }

    /// The prototype for objects created by `new_target` (its `prototype`
    /// property, or `default` when that isn't an object).
    pub fn proto_from_ctor(
        &mut self,
        new_target: ObjRef,
        default: ObjRef,
    ) -> Result<ObjRef, Value> {
        let pk = self.names.prototype.clone();
        match self.get_prop(new_target, &pk, &Value::Obj(new_target))? {
            Value::Obj(p) => Ok(p),
            _ => {
                self.check_function_realm(new_target)?;
                Ok(default)
            }
        }
    }

    fn call_native(
        &mut self,
        fo: ObjRef,
        this: Value,
        args: &[Value],
        new_target: Option<ObjRef>,
    ) -> JsResult {
        let f = match &self.heap.get(fo).kind {
            Kind::Native(n) => n.f,
            _ => unreachable!(),
        };
        if self.native_depth > MAX_NATIVE_DEPTH || !crate::stack::ok() {
            return self.throw(ErrKind::Range, "Maximum call stack size exceeded");
        }
        // natives calling natives (`String()` of nested arrays) never pass
        // through the bytecode's checks
        self.tick()?;
        self.native_depth += 1;
        let r = f(
            self,
            &Call {
                this,
                args,
                new_target,
                callee: fo,
            },
        );
        self.native_depth -= 1;
        r
    }

    /// Push a frame for the closure whose callee sits at `fpos` with
    /// `argc` arguments above `this`.
    fn enter_closure(
        &mut self,
        fo: ObjRef,
        fpos: usize,
        argc: usize,
        new_target: Option<ObjRef>,
        construct: bool,
        stop: bool,
    ) -> Result<(), Value> {
        let Kind::Closure(c) = &self.heap.get(fo).kind else {
            unreachable!()
        };
        let (code, env) = (c.code.clone(), c.env);
        let code = if let Some(lazy) = &code.lazy {
            let real = match lazy.realize() {
                Ok(c) => c,
                Err(e) => {
                    self.stack.truncate(fpos);
                    return self.throw(ErrKind::Syntax, e.msg);
                }
            };
            if let Kind::Closure(c) = &mut self.heap.get_mut(fo).kind {
                c.code = real.clone();
            }
            real
        } else {
            code
        };
        if !construct && matches!(code.kind, FnKind::ClassCtor | FnKind::DerivedCtor) {
            self.stack.truncate(fpos);
            let n = code.name.to_rust();
            return self.type_error(format!(
                "Class constructor {n} cannot be invoked without 'new'"
            ));
        }
        if self.frames.len() >= MAX_FRAMES {
            self.stack.truncate(fpos);
            return self.throw(ErrKind::Range, "Maximum call stack size exceeded");
        }
        // Code without loops still has to meet the deadline: recursion that
        // catches its own stack overflow can run for ever otherwise.
        self.call_ticks = self.call_ticks.wrapping_add(1);
        self.stats.steps += 1;
        if self.call_ticks & 0x3FF == 0 {
            if let Err(e) = self.check_limits() {
                self.stack.truncate(fpos);
                return Err(e);
            }
        }
        let base = fpos + 2;
        let (this, new_target) = if code.kind == FnKind::Arrow {
            let Kind::Closure(c) = &self.heap.get(fo).kind else {
                unreachable!()
            };
            let (this, nt) = match &c.arrow {
                Some(a) => (
                    a.0.clone(),
                    match a.1 {
                        Value::Obj(o) => Some(o),
                        _ => None,
                    },
                ),
                None => (Value::Undefined, None),
            };
            (this, nt)
        } else {
            let t = std::mem::replace(&mut self.stack[fpos + 1], Value::Undefined);
            let t = if !code.strict && !construct {
                match t {
                    Value::Undefined | Value::Null | Value::Empty => Value::Obj(self.global),
                    Value::Obj(_) => t,
                    prim => Value::Obj(self.to_object(&prim)?),
                }
            } else {
                t
            };
            (t, new_target)
        };
        let args = if code.needs_args {
            Some(self.stack[base..base + argc].to_vec())
        } else {
            None
        };
        let np = code.nparams as usize;
        if argc > np {
            self.stack.truncate(base + np);
        } else {
            for _ in argc..np {
                self.stack.push(Value::Undefined);
            }
        }
        for _ in np..code.nlocals as usize {
            self.stack.push(Value::Undefined);
        }
        self.frames.push(Frame {
            code,
            pc: 0,
            base,
            env,
            this,
            func: Some(fo),
            new_target,
            args,
            tries: Vec::new(),
            construct,
            stop,
            gen: None,
        });
        Ok(())
    }

    /// Call the value at `fpos` (callee, this, args…) from the loop.
    /// Returns Some(result) for natives, None when a JS frame was pushed.
    fn call_at(&mut self, fpos: usize, argc: usize) -> Result<Option<Value>, Value> {
        let f = self.stack[fpos].clone();
        let Value::Obj(fo) = f else {
            self.stack.truncate(fpos);
            let d = self.describe(&f);
            return self.type_error(format!("{d} is not a function"));
        };
        match &self.heap.get(fo).kind {
            Kind::Closure(_) => {
                self.enter_closure(fo, fpos, argc, None, false, false)?;
                Ok(None)
            }
            Kind::Native(_) if fo == self.realm.fn_call || fo == self.realm.intrinsic_call => {
                // f.call(t, ...a) is [call f t a…] and the prelude's
                // call(f, t, ...a) is [call undefined f t a…]: drop the
                // front and call f directly, without recursing into Rust.
                let drop = if fo == self.realm.fn_call { 1 } else { 2 };
                self.stack.drain(fpos..(fpos + drop).min(self.stack.len()));
                while self.stack.len() < fpos + 2 {
                    self.stack.push(Value::Undefined);
                }
                let n = self.stack.len() - fpos - 2;
                self.call_at(fpos, n)
            }
            Kind::Native(_) if fo == self.realm.fn_apply => {
                // f.apply(t, list) is [apply f t list]
                let this = self
                    .stack
                    .get(fpos + 2)
                    .cloned()
                    .unwrap_or(Value::Undefined);
                let list = self
                    .stack
                    .get(fpos + 3)
                    .cloned()
                    .unwrap_or(Value::Undefined);
                let f = self.stack[fpos + 1].clone();
                let args = match crate::builtins::function::list_from_array_like(self, &list) {
                    Ok(a) => a,
                    Err(e) => {
                        self.stack.truncate(fpos);
                        return Err(e);
                    }
                };
                self.stack.truncate(fpos);
                let n = args.len();
                self.stack.push(f);
                self.stack.push(this);
                self.stack.extend(args);
                self.call_at(fpos, n)
            }
            Kind::Native(_) => {
                // most calls have few arguments: no need to allocate
                let mut few = [const { Value::Undefined }; 4];
                let many: Vec<Value>;
                let args = if argc <= few.len() {
                    for a in few[..argc].iter_mut().rev() {
                        *a = self.stack.pop().unwrap();
                    }
                    &few[..argc]
                } else {
                    many = self.stack.drain(fpos + 2..).collect();
                    &many
                };
                let this = self.stack.pop().unwrap();
                self.stack.pop();
                self.call_native(fo, this, args, None).map(Some)
            }
            Kind::Bound(b) => {
                let (t, bt, ba) = (b.target, b.this.clone(), b.args.clone());
                self.stack[fpos] = Value::Obj(t);
                self.stack[fpos + 1] = bt;
                let n = ba.len();
                for (i, v) in ba.into_iter().enumerate() {
                    self.stack.insert(fpos + 2 + i, v);
                }
                self.call_at(fpos, argc + n)
            }
            Kind::Proxy(p) if p.callable => {
                let args: Vec<Value> = self.stack.drain(fpos + 2..).collect();
                let this = self.stack.pop().unwrap();
                self.stack.pop();
                self.proxy_call(fo, this, &args).map(Some)
            }
            _ => {
                self.stack.truncate(fpos);
                let d = self.describe(&f);
                self.type_error(format!("{d} is not a function"))
            }
        }
    }

    /// `new` from the loop: callee at `fpos`, placeholder this, args.
    fn construct_at(
        &mut self,
        fpos: usize,
        argc: usize,
        new_target: Option<ObjRef>,
    ) -> Result<Option<Value>, Value> {
        let f = self.stack[fpos].clone();
        if !self.is_constructor(&f) {
            self.stack.truncate(fpos);
            let d = self.describe(&f);
            return self.type_error(format!("{d} is not a constructor"));
        }
        let fo = f.as_obj().unwrap();
        let nt = new_target.unwrap_or(fo);
        match &self.heap.get(fo).kind {
            Kind::Closure(c) => {
                let derived = c.code.kind == FnKind::DerivedCtor;
                let this = if derived {
                    Value::Empty
                } else {
                    let p = match self.proto_from_ctor(nt, self.realm.object_proto) {
                        Ok(p) => p,
                        Err(e) => {
                            self.stack.truncate(fpos);
                            return Err(e);
                        }
                    };
                    Value::Obj(self.new_object_with_proto(Some(p)))
                };
                self.stack[fpos + 1] = this;
                self.enter_closure(fo, fpos, argc, Some(nt), true, false)?;
                Ok(None)
            }
            Kind::Native(_) => {
                let args: Vec<Value> = self.stack.drain(fpos + 2..).collect();
                self.stack.truncate(fpos);
                self.call_native(fo, Value::Undefined, &args, Some(nt))
                    .map(Some)
            }
            Kind::Bound(b) => {
                let (t, ba) = (b.target, b.args.clone());
                self.stack[fpos] = Value::Obj(t);
                let n = ba.len();
                for (i, v) in ba.into_iter().enumerate() {
                    self.stack.insert(fpos + 2 + i, v);
                }
                let nt2 = if nt == fo { t } else { nt };
                self.construct_at(fpos, argc + n, Some(nt2))
            }
            Kind::Proxy(_) => {
                let args: Vec<Value> = self.stack.drain(fpos + 2..).collect();
                self.stack.truncate(fpos);
                self.proxy_construct(fo, &args, nt).map(Some)
            }
            _ => unreachable!(),
        }
    }

    /// Unwind to the nearest handler. Ok: continue in the handler's frame;
    /// Err: the stop frame was left (returns the exception to Rust).
    fn throw_value(&mut self, e: Value) -> Result<(), Value> {
        let mut e = e;
        loop {
            let Some(f) = self.frames.last_mut() else {
                return Err(e);
            };
            if !self.terminating {
                if let Some(t) = f.tries.pop() {
                    f.env = t.env;
                    f.pc = t.handler as usize;
                    self.stack.truncate(t.sp);
                    self.stack.push(e);
                    return Ok(());
                }
            }
            let f = self.frames.pop().unwrap();
            self.stack.truncate(f.base.saturating_sub(2));
            if let Some(g) = f.gen {
                // async functions reject their promise instead of throwing
                if let Some(p) = self.async_promise(g) {
                    self.set_gen_state(g, GenState::Done);
                    if !self.terminating {
                        self.reject_promise(p, e.clone());
                        if f.stop {
                            // the caller (Rust) receives the rejected promise
                            self.stack.push(Value::Obj(p));
                            return Err(Value::Empty);
                        }
                        self.stack.push(Value::Obj(p));
                        // continue the caller after the call
                        return Ok(());
                    }
                } else {
                    self.set_gen_state(g, GenState::Done);
                }
            }
            if f.stop {
                return Err(e);
            }
            e = e.clone();
        }
    }

    fn set_gen_state(&mut self, g: ObjRef, st: GenState) {
        if let Kind::Generator(gen) = &mut self.heap.get_mut(g).kind {
            gen.state = st;
            if st == GenState::Done {
                gen.frame = None;
            }
        }
    }

    fn async_promise(&self, g: ObjRef) -> Option<ObjRef> {
        match &self.heap.get(g).kind {
            Kind::Generator(gen) if gen.is_async => gen.promise,
            _ => None,
        }
    }

    /// Suspend the top frame into its coroutine object.
    fn suspend_top(&mut self, pc: usize) -> Frame {
        let mut f = self.frames.pop().unwrap();
        f.pc = pc;
        let start = f.base - 2;
        let seg: Vec<Value> = self.stack.drain(start..).collect();
        for t in f.tries.iter_mut() {
            t.sp -= start;
        }
        f.base -= start;
        let g = f.gen.expect("kelp: suspending a frame without a coroutine");
        let stop = f.stop;
        let saved = SavedFrame {
            frame: Frame {
                stop: false,
                ..f.clone_shallow()
            },
            stack: seg,
        };
        if let Kind::Generator(gen) = &mut self.heap.get_mut(g).kind {
            gen.frame = Some(saved);
            gen.state = GenState::Suspended;
        }
        Frame { stop, ..f }
    }

    /// The marker thrown through a generator by `return(v)`.
    fn return_marker(&mut self, v: Value) -> Value {
        let k = self.names.gen_return.clone();
        let mut o = Object::new(None, Kind::Ordinary);
        o.props.insert(k, Prop::data(v, 0));
        Value::Obj(self.heap.alloc(o))
    }

    /// The `(hasError, error)` arguments of the dispose helpers for the
    /// completion that leaves a `using` scope: a generator's return
    /// marker is a normal exit, not an error.
    fn completion_error(&self, err: Option<Value>) -> (Value, Value) {
        match err {
            Some(e) if !self.is_return_marker(&e) => (Value::Bool(true), e),
            _ => (Value::Bool(false), Value::Undefined),
        }
    }

    fn is_return_marker(&self, e: &Value) -> bool {
        matches!(e, Value::Obj(o) if self.heap.get(*o).props.contains(&self.names.gen_return))
    }

    /// A generator finished by throwing `e`: a return marker means it
    /// returned the marker's value.
    fn finish_coroutine(&mut self, e: Value) -> Result<(Value, bool), Value> {
        if let Value::Obj(o) = &e {
            if let Some(p) = self.heap.get(*o).props.get(&self.names.gen_return) {
                if let Slot::Data(v) = &p.slot {
                    return Ok((v.clone(), true));
                }
            }
        }
        Err(e)
    }

    /// Resume a suspended coroutine with `v`: as the result of its `yield`
    /// (Next), thrown at it (Throw) or returned from it (Return, which runs
    /// its `finally` blocks). Returns the value it yields or returns, and
    /// whether it completed.
    pub fn resume(
        &mut self,
        g: ObjRef,
        v: Value,
        mode: ResumeMode,
    ) -> Result<(Value, bool), Value> {
        let saved = match &mut self.heap.get_mut(g).kind {
            Kind::Generator(gen) => match gen.state {
                GenState::Running => return self.type_error("Generator is already running"),
                GenState::Done => {
                    return match mode {
                        ResumeMode::Next => Ok((Value::Undefined, true)),
                        ResumeMode::Throw => Err(v),
                        ResumeMode::Return => Ok((v, true)),
                    }
                }
                GenState::Start | GenState::Suspended => {
                    let started = gen.state == GenState::Suspended;
                    gen.state = GenState::Running;
                    (gen.frame.take(), started)
                }
            },
            _ => return self.type_error("not a generator"),
        };
        let (Some(saved), started) = saved else {
            return Ok((Value::Undefined, true));
        };
        if !started && mode != ResumeMode::Next {
            self.set_gen_state(g, GenState::Done);
            return if mode == ResumeMode::Throw {
                Err(v)
            } else {
                Ok((v, true))
            };
        }
        let start = self.stack.len();
        self.stack.extend(saved.stack);
        let mut f = saved.frame;
        f.base += start;
        for t in f.tries.iter_mut() {
            t.sp += start;
        }
        f.stop = true;
        f.gen = Some(g);
        // suspended in a `yield*`: the YieldStar op forwards to the inner iterator
        let delegating = matches!(f.code.ops.get(f.pc), Some(Op::YieldStar));
        // suspended in an async `yield*`: the loop sees how it was resumed
        let async_deleg = f.pc > 0 && matches!(f.code.ops.get(f.pc - 1), Some(Op::YieldDeleg));
        self.frames.push(f);
        if started {
            if async_deleg {
                self.stack.push(v);
                self.stack.push(Value::Num(match mode {
                    ResumeMode::Next => 0.0,
                    ResumeMode::Throw => 1.0,
                    ResumeMode::Return => 2.0,
                }));
            } else if mode == ResumeMode::Next || delegating {
                self.resume_mode = mode;
                self.stack.push(v);
            } else {
                let e = if mode == ResumeMode::Throw {
                    v
                } else {
                    self.return_marker(v)
                };
                if let Err(e) = self.throw_value(e) {
                    self.set_gen_state(g, GenState::Done);
                    return self.finish_coroutine(e);
                }
            }
        }
        self.raw_yield = false;
        self.native_depth += 1;
        let r = self.run();
        self.native_depth -= 1;
        let suspended = matches!(&self.heap.get(g).kind, Kind::Generator(gen) if gen.state == GenState::Suspended);
        match r {
            Ok(v) if suspended => Ok((v, false)),
            Ok(v) => {
                self.set_gen_state(g, GenState::Done);
                Ok((v, true))
            }
            Err(e) => {
                self.set_gen_state(g, GenState::Done);
                self.finish_coroutine(e)
            }
        }
    }

    /// Resume a sync generator and return its iterator result object (passing
    /// through `yield*` inner results verbatim).
    pub fn resume_result(&mut self, g: ObjRef, v: Value, mode: ResumeMode) -> JsResult {
        let r = self.resume(g, v, mode);
        let raw = std::mem::take(&mut self.raw_yield);
        let (v, done) = r?;
        Ok(if raw && !done {
            v
        } else {
            self.iter_result(v, done)
        })
    }

    // ------------------------------------------------------------ the loop

    /// Run until the frame marked `stop` returns.
    pub fn run(&mut self) -> JsResult {
        let mut ticks: u32 = 0;
        'outer: loop {
            if self.native_depth <= 1 && self.heap.should_collect() {
                self.gc();
            }
            let fi = self.frames.len() - 1;
            let code = self.frames[fi].code.clone();
            let base = self.frames[fi].base;
            let mut pc = self.frames[fi].pc;
            macro_rules! tri {
                ($e:expr) => {
                    match $e {
                        Ok(v) => v,
                        Err(e) => {
                            self.frames[fi].pc = pc;
                            match self.throw_value(e) {
                                Ok(()) => continue 'outer,
                                Err(Value::Empty) => {
                                    return Ok(self.stack.pop().unwrap_or(Value::Undefined))
                                }
                                Err(e) => return Err(e),
                            }
                        }
                    }
                };
            }
            macro_rules! pop {
                () => {
                    self.stack.pop().unwrap()
                };
            }
            // Push a value, written where it goes: one put together first and
            // copied after stalls the processor, which can't yet read the
            // parts it just wrote as one.
            macro_rules! put {
                ($v:expr) => {{
                    let n = self.stack.len() + 1;
                    self.stack.resize_with(n, || $v)
                }};
            }
            // Forget the top value, without moving it first.
            macro_rules! drop_top {
                () => {{
                    let n = self.stack.len() - 1;
                    self.stack.truncate(n);
                }};
            }
            // push a copy of the value at `at`
            macro_rules! copy {
                ($at:expr) => {
                    match self.stack[$at] {
                        Value::Num(n) => put!(Value::Num(n)),
                        Value::Obj(o) => put!(Value::Obj(o)),
                        ref v => {
                            let v = v.clone();
                            self.stack.push(v);
                        }
                    }
                };
            }
            macro_rules! top {
                () => {
                    self.stack.last().unwrap()
                };
            }
            macro_rules! num2 {
                ($op:ident, $f:expr) => {{
                    if let [.., Value::Num(x), Value::Num(y)] = &mut self.stack[..] {
                        *x = $f(*x, *y);
                        drop_top!();
                    } else {
                        self.frames[fi].pc = pc;
                        let b = pop!();
                        let a = pop!();
                        let r = tri!(self.binary_numeric($op, a, b));
                        self.stack.push(r);
                    }
                }};
            }
            macro_rules! int2 {
                ($op:ident, $f:expr) => {
                    num2!($op, |x, y| $f(f64_to_int32(x), f64_to_int32(y)) as f64)
                };
            }
            // the result of a comparison: a branch on it is taken at once
            macro_rules! test {
                ($r:expr) => {{
                    let r: bool = $r;
                    match code.ops[pc] {
                        Op::JumpIfFalse(_) if r => pc += 1,
                        Op::JumpIfFalse(t) => pc = t as usize,
                        _ => put!(Value::Bool(r)),
                    }
                }};
            }
            loop {
                let op = code.ops[pc];
                pc += 1;
                match op {
                    Op::Undef => put!(Value::Undefined),
                    Op::Null => put!(Value::Null),
                    Op::True => put!(Value::Bool(true)),
                    Op::False => put!(Value::Bool(false)),
                    Op::Int(i) => put!(Value::Num(i as f64)),
                    Op::Const(c) => put!(code.consts[c as usize].clone()),
                    Op::Pop => {
                        drop_top!();
                    }
                    Op::Dup => {
                        let at = self.stack.len() - 1;
                        copy!(at);
                    }
                    Op::Dup2 => {
                        let n = self.stack.len();
                        copy!(n - 2);
                        copy!(n - 1);
                    }
                    Op::Swap => {
                        let n = self.stack.len();
                        self.stack.swap(n - 1, n - 2);
                    }
                    Op::Over => {
                        let n = self.stack.len();
                        copy!(n - 2);
                    }
                    Op::Rot3 => {
                        let n = self.stack.len();
                        let c = pop!();
                        self.stack.insert(n - 3, c);
                    }
                    Op::Rot4 => {
                        let n = self.stack.len();
                        let d = pop!();
                        self.stack.insert(n - 4, d);
                    }
                    Op::GetLocal(i) => {
                        let at = base + i as usize;
                        copy!(at);
                    }
                    Op::IncLocal(i) => {
                        let at = base + i as usize;
                        if let Value::Num(n) = &mut self.stack[at] {
                            *n += 1.0;
                        } else {
                            self.frames[fi].pc = pc;
                            let v = self.stack[at].clone();
                            let r = match tri!(self.to_numeric(&v)) {
                                Value::BigInt(b) => {
                                    match b.add(&crate::bigint::BigInt::from_i64(1)) {
                                        Some(r) => Value::from(r),
                                        None => tri!(self.bigint_too_big()),
                                    }
                                }
                                n => Value::Num(n.as_num().unwrap_or(f64::NAN) + 1.0),
                            };
                            self.stack[at] = r;
                        }
                    }
                    Op::SetLocal(i) => {
                        let at = base + i as usize;
                        if let (&Value::Num(n), Value::Num(_)) = (top!(), &self.stack[at]) {
                            self.stack[at] = Value::Num(n);
                            drop_top!();
                        } else {
                            let v = pop!();
                            self.stack[at] = v;
                        }
                    }
                    Op::GetLocalChk(i, c) => {
                        let at = base + i as usize;
                        if let Value::Empty = self.stack[at] {
                            self.frames[fi].pc = pc;
                            tri!(self.tdz_error::<()>(&code, c));
                        }
                        copy!(at);
                    }
                    Op::SetLocalChk(i, c) => {
                        if let Value::Empty = self.stack[base + i as usize] {
                            self.frames[fi].pc = pc;
                            tri!(self.tdz_error::<()>(&code, c));
                        }
                        let v = pop!();
                        self.stack[base + i as usize] = v;
                    }
                    Op::GetEnvChk(d, k, c) => {
                        let e = self.env_at(fi, d);
                        if let Value::Empty = Self::env_slot(&self.heap, e, k) {
                            self.frames[fi].pc = pc;
                            tri!(self.tdz_error::<()>(&code, c));
                        }
                        put!(Self::env_slot(&self.heap, e, k).clone());
                    }
                    Op::SetEnvChk(d, k, c) => {
                        let e = self.env_at(fi, d);
                        if let Value::Empty = Self::env_slot(&self.heap, e, k) {
                            self.frames[fi].pc = pc;
                            tri!(self.tdz_error::<()>(&code, c));
                        }
                        let v = pop!();
                        self.env_set(e, k, v);
                    }
                    Op::TdzLocal(i) => {
                        self.stack[base + i as usize] = Value::Empty;
                    }
                    Op::TdzEnv(k) => {
                        let e = self.env_at(fi, 0);
                        self.env_set(e, k, Value::Empty);
                    }
                    Op::GetEnv(d, k) => {
                        let e = self.env_at(fi, d);
                        put!(Self::env_slot(&self.heap, e, k).clone());
                    }
                    Op::SetEnv(d, k) => {
                        let v = pop!();
                        let e = self.env_at(fi, d);
                        self.env_set(e, k, v);
                    }
                    Op::GetGlobal(c) | Op::GetGlobalOrUndef(c) => {
                        let v = match self.global_ic_get(&code, c) {
                            Some(v) => v,
                            None => {
                                self.frames[fi].pc = pc;
                                let name = Self::const_str(&code, c);
                                let v =
                                    tri!(self.get_global(&name, matches!(op, Op::GetGlobal(_))));
                                self.global_ic_fill(&code, c, &name);
                                v
                            }
                        };
                        self.stack.push(v);
                    }
                    Op::SetGlobal(c) => {
                        let v = pop!();
                        if let Some(v) = self.global_ic_set(&code, c, v) {
                            self.frames[fi].pc = pc;
                            let name = Self::const_str(&code, c);
                            tri!(self.set_global(&name, v, code.strict));
                            self.global_ic_fill(&code, c, &name);
                        }
                    }
                    Op::DeclareVar(c) => {
                        let k = Self::const_key(&code, c);
                        let g = self.global;
                        if self.get_own(g, &k).is_none() {
                            self.heap
                                .get_mut(g)
                                .props
                                .insert(k, Prop::data(Value::Undefined, WRITABLE | ENUMERABLE));
                        }
                    }
                    Op::ToObject => {
                        self.frames[fi].pc = pc;
                        let v = pop!();
                        let o = tri!(self.to_object(&v));
                        self.stack.push(Value::Obj(o));
                    }
                    Op::WithBase(c, t) => {
                        if let Value::Obj(o) = pop!() {
                            self.frames[fi].pc = pc;
                            let k = Self::const_key(&code, c);
                            if tri!(self.with_has_binding(o, &k)) {
                                self.stack.push(Value::Obj(o));
                                pc = t as usize;
                            }
                        }
                    }
                    Op::WithGetBase(c, t) | Op::WithGetBaseThis(c, t) => {
                        if let Value::Obj(o) = pop!() {
                            self.frames[fi].pc = pc;
                            let k = Self::const_key(&code, c);
                            let v = tri!(self.with_get_binding(o, &k, code.strict));
                            self.stack.push(v);
                            if matches!(op, Op::WithGetBaseThis(..)) {
                                self.stack.push(Value::Obj(o));
                            }
                            pc = t as usize;
                        }
                    }
                    Op::WithPut(c, t) => {
                        let v = pop!();
                        if let Value::Obj(o) = pop!() {
                            self.frames[fi].pc = pc;
                            let k = Self::const_key(&code, c);
                            tri!(self.with_set_binding(o, k, v, code.strict));
                            pc = t as usize;
                        } else {
                            self.stack.push(v);
                        }
                    }
                    Op::WithDelete(c, t) => {
                        if let Value::Obj(o) = pop!() {
                            self.frames[fi].pc = pc;
                            let k = Self::const_key(&code, c);
                            let r = tri!(self.env_obj_delete(o, &k));
                            self.stack.push(Value::Bool(r));
                            pc = t as usize;
                        }
                    }
                    Op::DeclareVarAnnexB(c) => {
                        let name = Self::const_str(&code, c);
                        let k = Self::const_key(&code, c);
                        let g = self.global;
                        if !self.global_lex.contains_key(&name)
                            && self.get_own(g, &k).is_none()
                            && self.heap.get(g).extensible
                        {
                            self.heap
                                .get_mut(g)
                                .props
                                .insert(k, Prop::data(Value::Undefined, WRITABLE | ENUMERABLE));
                        }
                    }
                    Op::SetVarAnnexB(c) => {
                        let v = pop!();
                        let name = Self::const_str(&code, c);
                        let k = Self::const_key(&code, c);
                        let g = self.global;
                        if !self.global_lex.contains_key(&name) && self.get_own(g, &k).is_some() {
                            self.frames[fi].pc = pc;
                            tri!(self.set_prop(g, k, v, &Value::Obj(g)));
                        }
                    }
                    Op::CheckGlobalLex(c) => {
                        let name = Self::const_str(&code, c);
                        let k = Self::const_key(&code, c);
                        let g = self.global;
                        if self.global_lex.contains_key(&name)
                            || self.get_own(g, &k).is_some_and(|p| !p.configurable())
                        {
                            self.frames[fi].pc = pc;
                            tri!(self.throw::<()>(
                                ErrKind::Syntax,
                                format!("Identifier '{name}' has already been declared")
                            ));
                        }
                    }
                    Op::DeclareFnGlobal(c) => {
                        let k = Self::const_key(&code, c);
                        let g = self.global;
                        if self.get_own(g, &k).is_none_or(|p| p.configurable()) {
                            self.heap
                                .get_mut(g)
                                .props
                                .insert(k, Prop::data(Value::Undefined, WRITABLE | ENUMERABLE));
                        }
                    }
                    Op::DeclareLex(c, is_const) => {
                        let name = Self::const_str(&code, c);
                        let slot = self.lex_slots.len() as u32;
                        self.lex_slots.push((Value::Empty, is_const == 1));
                        self.lex_names.push(name.clone());
                        self.global_lex.insert(name, slot);
                        self.global_epoch = self.global_epoch.wrapping_add(1).max(1);
                    }
                    Op::InitLex(c) => {
                        let v = pop!();
                        let name = Self::const_str(&code, c);
                        if let Some(&s) = self.global_lex.get(&name) {
                            self.lex_slots[s as usize].0 = v;
                        }
                    }
                    Op::DeleteGlobal(c) => {
                        self.frames[fi].pc = pc;
                        let k = Self::const_key(&code, c);
                        let g = self.global;
                        let r = tri!(self.delete_prop(g, &k));
                        self.stack.push(Value::Bool(r));
                    }
                    Op::PushEnv(n) => {
                        let parent = self.frames[fi].env;
                        let e = self.heap.alloc(Object::new(
                            None,
                            Kind::Env(Box::new(Env {
                                slots: vec![Value::Undefined; n as usize],
                                parent,
                            })),
                        ));
                        self.frames[fi].env = Some(e);
                    }
                    Op::PopEnv => {
                        let e = self.frames[fi].env.unwrap();
                        let parent = match &self.heap.get(e).kind {
                            Kind::Env(env) => env.parent,
                            _ => None,
                        };
                        self.frames[fi].env = parent;
                    }
                    Op::CopyEnv => {
                        let e = self.frames[fi].env.unwrap();
                        let (slots, parent) = match &self.heap.get(e).kind {
                            Kind::Env(env) => (env.slots.clone(), env.parent),
                            _ => unreachable!(),
                        };
                        let n = self.heap.alloc(Object::new(
                            None,
                            Kind::Env(Box::new(Env { slots, parent })),
                        ));
                        self.frames[fi].env = Some(n);
                    }
                    Op::This => {
                        let t = self.frames[fi].this.clone();
                        if let Value::Empty = t {
                            self.frames[fi].pc = pc;
                            tri!(self.this_uninitialised::<()>());
                        }
                        self.stack.push(t);
                    }
                    Op::BindModule => {
                        if let Some(m) = code.module {
                            self.modules[m as usize].env = self.frames[fi].env;
                        }
                    }
                    Op::ModuleEnv => {
                        if let Some(m) = code.module {
                            self.frames[fi].env = self.modules[m as usize].env;
                        }
                    }
                    Op::GetImport(i) => {
                        let v = match code.module {
                            Some(m) => self.import_value(m, i),
                            None => Value::Undefined,
                        };
                        if let Value::Empty = v {
                            self.frames[fi].pc = pc;
                            let name = code
                                .module
                                .and_then(|m| self.modules[m as usize].imports.get(i as usize))
                                .map(|e| e.local.to_string())
                                .unwrap_or_default();
                            tri!(self.throw::<()>(
                                ErrKind::Reference,
                                format!("Cannot access '{name}' before initialization")
                            ));
                        }
                        self.stack.push(v);
                    }
                    Op::ImportMeta => {
                        let v = match code.module {
                            Some(m) => Value::Obj(self.module_meta(m)),
                            None => Value::Undefined,
                        };
                        self.stack.push(v);
                    }
                    Op::DynamicImport => {
                        let opts = pop!();
                        let spec = pop!();
                        let referrer = match code.module {
                            Some(m) => self.modules[m as usize].url.clone(),
                            // eval code resolves like the code that called it
                            None => (self.frames[..=fi].iter().rev())
                                .map(|f| &f.code.file)
                                .find(|f| &***f != "eval")
                                .unwrap_or(&code.file)
                                .to_string(),
                        };
                        let p = self.dynamic_import(spec, opts, referrer);
                        self.stack.push(Value::Obj(p));
                    }
                    Op::NewTarget => {
                        let v = self.frames[fi]
                            .new_target
                            .map(Value::Obj)
                            .unwrap_or(Value::Undefined);
                        self.stack.push(v);
                    }
                    Op::Callee => {
                        let v = self.frames[fi]
                            .func
                            .map(Value::Obj)
                            .unwrap_or(Value::Undefined);
                        self.stack.push(v);
                    }
                    Op::CreateArguments(unmapped) => {
                        let args = self.frames[fi].args.take();
                        let callee = self.frames[fi].func;
                        let a = self.make_arguments(
                            args.as_deref().unwrap_or(&[]),
                            if unmapped || code.strict {
                                None
                            } else {
                                callee
                            },
                        );
                        self.frames[fi].args = args;
                        self.stack.push(Value::Obj(a));
                    }
                    Op::MapArgument(i, slot) => {
                        let a = top!().as_obj().unwrap();
                        let n = self.frames[fi].args.as_ref().map_or(0, |a| a.len());
                        let env = self.frames[fi].env;
                        if let (true, Some(env)) = ((i as usize) < n, env) {
                            if let Kind::Arguments(map) = &mut self.heap.get_mut(a).kind {
                                let m = map.get_or_insert_with(|| {
                                    Box::new(ArgMap {
                                        env,
                                        slots: vec![None; n],
                                    })
                                });
                                m.slots[i as usize] = Some(slot);
                            }
                        }
                    }
                    Op::RestArgs(n) => {
                        let args = self.frames[fi]
                            .args
                            .as_ref()
                            .map(|a| a.get(n as usize..).map(|s| s.to_vec()).unwrap_or_default())
                            .unwrap_or_default();
                        let a = self.new_array(args);
                        self.stack.push(Value::Obj(a));
                    }
                    Op::InitFields => {
                        let fields =
                            self.frames[fi]
                                .func
                                .and_then(|f| match &self.heap.get(f).kind {
                                    Kind::Closure(c) => c.fields,
                                    _ => None,
                                });
                        if let Some(ff) = fields {
                            self.frames[fi].pc = pc;
                            let this = self.frames[fi].this.clone();
                            tri!(self.init_instance(ff, this));
                        }
                    }
                    Op::NewObject(cap) => {
                        let o = self.new_object();
                        if cap > 0 {
                            self.heap.get_mut(o).props.reserve_exact(cap as usize);
                        }
                        self.stack.push(Value::Obj(o));
                    }
                    Op::NewArray(cap) => {
                        let o = self.new_array(Vec::with_capacity(cap as usize));
                        self.stack.push(Value::Obj(o));
                    }
                    Op::ArrayPush => {
                        let v = pop!();
                        let a = top!().as_obj().unwrap();
                        if let Kind::Array(el) = &mut self.heap.get_mut(a).kind {
                            el.push(v);
                        }
                    }
                    Op::ArraySpread => {
                        self.frames[fi].pc = pc;
                        let it = pop!();
                        let a = top!().as_obj().unwrap();
                        let items = tri!(self.iterate_to_vec(&it));
                        if let Kind::Array(el) = &mut self.heap.get_mut(a).kind {
                            el.extend(items);
                        }
                    }
                    Op::ArrayHole => {
                        let a = top!().as_obj().unwrap();
                        if let Kind::Array(el) = &mut self.heap.get_mut(a).kind {
                            el.push(Value::Empty);
                        }
                    }
                    Op::GetProp(c) => {
                        let strings = self.realm.string_proto;
                        if let Some(v) = Self::seen_at(&self.heap, strings, top!(), &code, c) {
                            drop_top!();
                            put!(v.clone());
                        } else if let Some(n) = Self::length_at(&self.heap, top!(), &code, c) {
                            drop_top!();
                            put!(Value::Num(n));
                        } else {
                            self.frames[fi].pc = pc;
                            let o = pop!();
                            let v = tri!(self.get_at(&o, &code, c));
                            self.stack.push(v);
                        }
                    }
                    Op::LocalProp(..) | Op::GetPropKeep(_) => {
                        let (at, c) = match op {
                            Op::LocalProp(i, c) => (base + i as usize, c),
                            Op::GetPropKeep(c) => (self.stack.len() - 1, c),
                            _ => unreachable!(),
                        };
                        let (o, strings) = (&self.stack[at], self.realm.string_proto);
                        if let Some(v) = Self::seen_at(&self.heap, strings, o, &code, c) {
                            put!(v.clone());
                        } else if let Some(n) = Self::length_at(&self.heap, o, &code, c) {
                            put!(Value::Num(n));
                        } else {
                            self.frames[fi].pc = pc;
                            let o = o.clone();
                            let v = tri!(self.get_at(&o, &code, c));
                            self.stack.push(v);
                        }
                    }
                    Op::SetProp(c) => {
                        let n = self.stack.len() - 2;
                        let (o, v) = (&self.stack[n], &self.stack[n + 1]);
                        // a statement: nothing reads the value after
                        let unused = code.ops[pc] == Op::Pop;
                        if unused && Self::set_at(&mut self.heap, o, &code, c, v) {
                            pc += 1;
                            self.stack.truncate(n);
                            continue;
                        }
                        let v = pop!();
                        let o = pop!();
                        let done = !unused && Self::set_at(&mut self.heap, &o, &code, c, &v)
                            || (o.as_obj()).is_some_and(|r| self.add_at(r, &code, c, &v, false));
                        if !done {
                            self.frames[fi].pc = pc;
                            tri!(self.put_at(&o, &code, c, &v));
                        }
                        if unused {
                            pc += 1;
                        } else {
                            self.stack.push(v);
                        }
                    }
                    Op::GetElem => {
                        let n = self.stack.len() - 2;
                        if let (Value::Obj(o), Value::Num(k)) = (&self.stack[n], &self.stack[n + 1])
                        {
                            if let Some(v) = Self::item(&self.heap, *o, *k) {
                                self.stack.truncate(n);
                                put!(v.clone());
                                continue;
                            }
                        }
                        self.frames[fi].pc = pc;
                        let k = pop!();
                        let o = pop!();
                        let v = tri!(self.get_elem(&o, &k));
                        self.stack.push(v);
                    }
                    Op::GetElemKeep => {
                        self.frames[fi].pc = pc;
                        let k = pop!();
                        let o = top!().clone();
                        let v = tri!(self.get_elem(&o, &k));
                        self.stack.push(v);
                    }
                    Op::SetElem => {
                        self.frames[fi].pc = pc;
                        let v = pop!();
                        let k = pop!();
                        let o = pop!();
                        if code.ops[pc] == Op::Pop {
                            tri!(self.set_elem(&o, &k, v, code.strict));
                            pc += 1;
                        } else {
                            tri!(self.set_elem(&o, &k, v.clone(), code.strict));
                            self.stack.push(v);
                        }
                    }
                    Op::DeleteProp(c) => {
                        self.frames[fi].pc = pc;
                        let o = pop!();
                        let k = Self::const_key(&code, c);
                        let r = tri!(self.delete_value(&o, &k, code.strict));
                        self.stack.push(Value::Bool(r));
                    }
                    Op::DeleteElem => {
                        self.frames[fi].pc = pc;
                        let kv = pop!();
                        let o = pop!();
                        let k = tri!(self.to_property_key(&kv));
                        let r = tri!(self.delete_value(&o, &k, code.strict));
                        self.stack.push(Value::Bool(r));
                    }
                    Op::DefineProp(c) => {
                        let v = pop!();
                        let o = top!().as_obj().unwrap();
                        if !self.add_at(o, &code, c, &v, true) {
                            let from = self.heap.get(o).props.list_id();
                            self.define_own(o, Self::const_key(&code, c), Prop::data(v, WEC));
                            let props = &self.heap.get(o).props;
                            if let Some(step) = props.step_from(from, Protos::default()) {
                                *code.ic().steps[c as usize].borrow_mut() = Some(Box::new(step));
                            }
                        }
                    }
                    Op::DefineElem => {
                        self.frames[fi].pc = pc;
                        let v = pop!();
                        let kv = pop!();
                        let k = tri!(self.to_property_key(&kv));
                        let o = top!().as_obj().unwrap();
                        if let Value::Obj(f) = &v {
                            self.name_anonymous(*f, &k, "");
                        }
                        self.define_own(o, k, Prop::data(v, WEC));
                    }
                    Op::DefineField => {
                        self.frames[fi].pc = pc;
                        let v = pop!();
                        let kv = pop!();
                        let k = tri!(self.to_property_key(&kv));
                        let o = top!().as_obj().unwrap();
                        if let Value::Obj(f) = &v {
                            self.name_anonymous(*f, &k, "");
                        }
                        tri!(self.define_field(o, k, v));
                    }
                    Op::DefineMethod(c, e) => {
                        let f = pop!();
                        let o = top!().as_obj().unwrap();
                        let k = Self::const_key(&code, c);
                        self.set_home(&f, o);
                        self.define_own(o, k, Prop::data(f, if e == 1 { WEC } else { WC }));
                    }
                    Op::DefineMethodElem(e) => {
                        self.frames[fi].pc = pc;
                        let f = pop!();
                        let kv = pop!();
                        let k = tri!(self.to_property_key(&kv));
                        let o = top!().as_obj().unwrap();
                        self.set_home(&f, o);
                        if let Value::Obj(fo) = &f {
                            self.name_anonymous(*fo, &k, "");
                        }
                        tri!(self.check_static_key(o, &k));
                        let flags = match e {
                            1 => WEC,
                            _ if is_private(&k) => 0,
                            _ => WC,
                        };
                        self.define_own(o, k, Prop::data(f, flags));
                    }
                    Op::DefineGetter(c, e) | Op::DefineSetter(c, e) => {
                        let f = pop!();
                        let o = top!().as_obj().unwrap();
                        let k = Self::const_key(&code, c);
                        self.set_home(&f, o);
                        let is_get = matches!(op, Op::DefineGetter(..));
                        if let Value::Obj(fo) = &f {
                            self.name_anonymous(*fo, &k, if is_get { "get " } else { "set " });
                        }
                        self.define_accessor(o, k, f.as_obj(), is_get, e == 1);
                    }
                    Op::DefineGetterElem(e) | Op::DefineSetterElem(e) => {
                        self.frames[fi].pc = pc;
                        let f = pop!();
                        let kv = pop!();
                        let k = tri!(self.to_property_key(&kv));
                        let o = top!().as_obj().unwrap();
                        tri!(self.check_static_key(o, &k));
                        self.set_home(&f, o);
                        let is_get = matches!(op, Op::DefineGetterElem(_));
                        if let Value::Obj(fo) = &f {
                            self.name_anonymous(*fo, &k, if is_get { "get " } else { "set " });
                        }
                        self.define_accessor(o, k, f.as_obj(), is_get, e == 1);
                    }
                    Op::PrivateMethod(kind) => {
                        self.frames[fi].pc = pc;
                        let f = pop!();
                        let kv = pop!();
                        let k = tri!(self.to_property_key(&kv));
                        let n = self.stack.len();
                        let proto = self.stack[n - 1].as_obj().unwrap();
                        let ctor = self.stack[n - 3].as_obj().unwrap();
                        self.set_home(&f, proto);
                        if let Value::Obj(fo) = &f {
                            self.name_anonymous(*fo, &k, ["", "get ", "set "][kind as usize]);
                        }
                        let t = self.private_methods(ctor);
                        match kind {
                            0 => {
                                self.define_own(t, k, Prop::data(f, 0));
                            }
                            _ => self.define_accessor(t, k, f.as_obj(), kind == 1, false),
                        }
                    }
                    Op::CopyDataProps => {
                        self.frames[fi].pc = pc;
                        let src = pop!();
                        let o = top!().as_obj().unwrap();
                        tri!(self.copy_data_props(o, &src, &[]));
                    }
                    Op::SetProtoLit => {
                        let v = pop!();
                        let o = top!().as_obj().unwrap();
                        match v {
                            Value::Obj(p) => self.heap.get_mut(o).proto = Some(p),
                            Value::Null => self.heap.get_mut(o).proto = None,
                            _ => {}
                        }
                    }
                    Op::ObjectRest(n) => {
                        self.frames[fi].pc = pc;
                        let n = n as usize;
                        let keys: Vec<Value> = self.stack.drain(self.stack.len() - n..).collect();
                        let src = pop!();
                        let mut ex = Vec::new();
                        for k in &keys {
                            ex.push(tri!(self.to_property_key(k)));
                        }
                        let o = self.new_object();
                        tri!(self.copy_data_props(o, &src, &ex));
                        self.stack.push(Value::Obj(o));
                    }
                    Op::RequireObjectCoercible => {
                        if top!().is_nullish() {
                            self.frames[fi].pc = pc;
                            let d = self.describe(top!());
                            tri!(self.type_error::<()>(format!(
                                "Cannot destructure '{d}' as it is {d}."
                            )));
                        }
                    }
                    Op::ToPropKeyBase => {
                        self.frames[fi].pc = pc;
                        let kv = pop!();
                        let o = top!().clone();
                        if o.is_nullish() {
                            tri!(self
                                .type_error::<()>("Cannot read properties of null or undefined"));
                        }
                        let k = tri!(self.to_property_key(&kv));
                        self.stack.push(k.to_value());
                    }
                    Op::ToPropKey => {
                        self.frames[fi].pc = pc;
                        let v = pop!();
                        let k = tri!(self.to_property_key(&v));
                        self.stack.push(k.to_value());
                    }
                    Op::ToStr => {
                        let v = pop!();
                        let s = match v {
                            Value::Str(s) => s,
                            v => {
                                self.frames[fi].pc = pc;
                                tri!(self.to_string(&v))
                            }
                        };
                        self.stack.push(Value::Str(s));
                    }
                    Op::ToNumeric => {
                        let v = pop!();
                        let n = match v {
                            Value::Num(_) | Value::BigInt(_) => v,
                            v => {
                                self.frames[fi].pc = pc;
                                tri!(self.to_numeric(&v))
                            }
                        };
                        self.stack.push(n);
                    }
                    Op::TemplateObject(i) => {
                        let t = self.template_object(&code, i);
                        self.stack.push(Value::Obj(t));
                    }
                    Op::RegExp(b, f) => {
                        self.frames[fi].pc = pc;
                        let src = Self::const_str(&code, b);
                        let fl = Self::const_str(&code, f);
                        let r = tri!(crate::regexp::new_regexp(self, src, fl, None));
                        self.stack.push(Value::Obj(r));
                    }
                    Op::Closure(i) => {
                        let c = code.funcs[i as usize].clone();
                        let v = self.make_closure(&c, fi);
                        self.stack.push(v);
                    }
                    Op::CallEval(argc, i) => {
                        self.frames[fi].pc = pc;
                        let argc = argc as usize;
                        let fpos = self.stack.len() - argc - 2;
                        if matches!(self.stack[fpos], Value::Obj(o) if o == self.realm.eval_fn) {
                            let arg = if argc > 0 {
                                self.stack[fpos + 2].clone()
                            } else {
                                Value::Undefined
                            };
                            self.stack.truncate(fpos);
                            let site = code.evals[i as usize].clone();
                            match tri!(self.direct_eval(fi, arg, &site)) {
                                None => continue 'outer,
                                Some(v) => self.stack.push(v),
                            }
                        } else {
                            match tri!(self.call_at(fpos, argc)) {
                                None => continue 'outer,
                                Some(v) => self.stack.push(v),
                            }
                        }
                    }
                    Op::CallEvalSpread(i) => {
                        self.frames[fi].pc = pc;
                        let arr = pop!();
                        let args = self.array_items(&arr);
                        let n = args.len();
                        let fpos = self.stack.len() - 2;
                        if matches!(self.stack[fpos], Value::Obj(o) if o == self.realm.eval_fn) {
                            let arg = args.into_iter().next().unwrap_or(Value::Undefined);
                            self.stack.truncate(fpos);
                            let site = code.evals[i as usize].clone();
                            match tri!(self.direct_eval(fi, arg, &site)) {
                                None => continue 'outer,
                                Some(v) => self.stack.push(v),
                            }
                        } else {
                            self.stack.extend(args);
                            match tri!(self.call_at(fpos, n)) {
                                None => continue 'outer,
                                Some(v) => self.stack.push(v),
                            }
                        }
                    }
                    Op::NewNullObject => {
                        let o = self.new_object_with_proto(None);
                        self.stack.push(Value::Obj(o));
                    }
                    Op::EvalCheckGlobal(c, is_fn) => {
                        self.frames[fi].pc = pc;
                        let name = Self::const_str(&code, c);
                        if self.global_lex.contains_key(&name) {
                            tri!(self.throw::<()>(
                                ErrKind::Syntax,
                                format!("Identifier '{name}' has already been declared")
                            ));
                        }
                        let k = Self::const_key(&code, c);
                        let g = self.global;
                        let ext = self.heap.get(g).extensible;
                        let ok = match self.get_own(g, &k) {
                            None => ext,
                            Some(p) => {
                                !is_fn
                                    || p.configurable()
                                    || (matches!(p.slot, Slot::Data(_))
                                        && p.writable()
                                        && p.enumerable())
                            }
                        };
                        if !ok {
                            tri!(self.type_error::<()>(format!("Cannot declare global '{name}'")));
                        }
                    }
                    Op::EvalDeclareGlobal(c, is_fn) => {
                        let k = Self::const_key(&code, c);
                        let g = self.global;
                        let own = self.get_own(g, &k);
                        if is_fn {
                            let v = pop!();
                            let flags = match &own {
                                Some(p) if !p.configurable() => p.flags,
                                _ => WRITABLE | ENUMERABLE | CONFIGURABLE,
                            };
                            self.heap.get_mut(g).props.insert(k, Prop::data(v, flags));
                        } else if own.is_none() {
                            self.heap.get_mut(g).props.insert(
                                k,
                                Prop::data(Value::Undefined, WRITABLE | ENUMERABLE | CONFIGURABLE),
                            );
                        }
                    }
                    Op::EvalDeclareAnnexB(c) => {
                        let name = Self::const_str(&code, c);
                        let k = Self::const_key(&code, c);
                        let g = self.global;
                        if !self.global_lex.contains_key(&name)
                            && self.get_own(g, &k).is_none()
                            && self.heap.get(g).extensible
                        {
                            self.heap.get_mut(g).props.insert(
                                k,
                                Prop::data(Value::Undefined, WRITABLE | ENUMERABLE | CONFIGURABLE),
                            );
                        }
                    }
                    Op::EvalDeclareObj(c, is_fn) => {
                        let o = pop!();
                        let k = Self::const_key(&code, c);
                        if let Value::Obj(o) = o {
                            if is_fn {
                                let v = pop!();
                                self.heap.get_mut(o).props.insert(k, Prop::data(v, WEC));
                            } else if self.get_own(o, &k).is_none() {
                                self.heap
                                    .get_mut(o)
                                    .props
                                    .insert(k, Prop::data(Value::Undefined, WEC));
                            }
                        }
                    }
                    Op::Call(argc) => {
                        self.frames[fi].pc = pc;
                        let argc = argc as usize;
                        let fpos = self.stack.len() - argc - 2;
                        match tri!(self.call_at(fpos, argc)) {
                            None => continue 'outer,
                            Some(v) => self.stack.push(v),
                        }
                    }
                    Op::CallSpread => {
                        self.frames[fi].pc = pc;
                        let arr = pop!();
                        let args = self.array_items(&arr);
                        let n = args.len();
                        self.stack.extend(args);
                        let fpos = self.stack.len() - n - 2;
                        match tri!(self.call_at(fpos, n)) {
                            None => continue 'outer,
                            Some(v) => self.stack.push(v),
                        }
                    }
                    Op::New(argc) => {
                        self.frames[fi].pc = pc;
                        let argc = argc as usize;
                        let fpos = self.stack.len() - argc - 2;
                        match tri!(self.construct_at(fpos, argc, None)) {
                            None => continue 'outer,
                            Some(v) => self.stack.push(v),
                        }
                    }
                    Op::NewSpread => {
                        self.frames[fi].pc = pc;
                        let arr = pop!();
                        let args = self.array_items(&arr);
                        let n = args.len();
                        self.stack.extend(args);
                        let fpos = self.stack.len() - n - 2;
                        match tri!(self.construct_at(fpos, n, None)) {
                            None => continue 'outer,
                            Some(v) => self.stack.push(v),
                        }
                    }
                    Op::SuperCall(_) | Op::SuperCallSpread | Op::SuperCallForward => {
                        self.frames[fi].pc = pc;
                        let args: Vec<Value> = match op {
                            Op::SuperCall(n) => {
                                self.stack.drain(self.stack.len() - n as usize..).collect()
                            }
                            Op::SuperCallSpread => {
                                let arr = pop!();
                                self.array_items(&arr)
                            }
                            _ => self.frames[fi].args.clone().unwrap_or_default(),
                        };
                        let func = self.frames[fi].func;
                        let nt = self.frames[fi].new_target;
                        let parent = func.and_then(|f| self.heap.get(f).proto);
                        let Some(sup) = parent else {
                            tri!(self.type_error::<()>("Super constructor is not a constructor"));
                            unreachable!()
                        };
                        let r = tri!(self.construct(&Value::Obj(sup), &args, nt));
                        if !matches!(self.frames[fi].this, Value::Empty) {
                            tri!(self.throw::<()>(
                                ErrKind::Reference,
                                "Super constructor may only be called once"
                            ));
                        }
                        self.frames[fi].this = r.clone();
                        // `super()` in direct eval code binds the caller's `this`
                        let mut j = fi;
                        while j > 0 && self.frames[j].code.is_eval {
                            j -= 1;
                            self.frames[j].this = r.clone();
                        }
                        let fields = func.and_then(|f| match &self.heap.get(f).kind {
                            Kind::Closure(c) => c.fields,
                            _ => None,
                        });
                        if let Some(ff) = fields {
                            tri!(self.init_instance(ff, r.clone()));
                        }
                        self.stack.push(r);
                    }
                    Op::SuperGet(_) | Op::SuperGetElem => {
                        self.frames[fi].pc = pc;
                        if let Value::Empty = self.frames[fi].this {
                            tri!(self.this_uninitialised::<()>());
                        }
                        let kv = match op {
                            Op::SuperGet(c) => Self::const_key(&code, c).to_value(),
                            _ => pop!(),
                        };
                        let home = tri!(self.super_base(fi));
                        let (_, _, v) = tri!(self.super_get(fi, home, &kv));
                        self.stack.push(v);
                    }
                    Op::SuperRef => {
                        self.frames[fi].pc = pc;
                        if let Value::Empty = self.frames[fi].this {
                            tri!(self.this_uninitialised::<()>());
                        }
                        let kv = pop!();
                        let home = tri!(self.super_base(fi));
                        self.stack.push(home);
                        self.stack.push(kv);
                    }
                    Op::SuperRefGet => {
                        self.frames[fi].pc = pc;
                        let kv = pop!();
                        let home = top!().clone();
                        let (_, k, v) = tri!(self.super_get(fi, home, &kv));
                        self.stack.push(k.to_value());
                        self.stack.push(v);
                    }
                    Op::SuperPut => {
                        self.frames[fi].pc = pc;
                        let v = pop!();
                        let kv = pop!();
                        let home = pop!();
                        let Some(p) = home.as_obj() else {
                            tri!(self.type_error::<()>("Cannot set property of null super base"));
                            unreachable!()
                        };
                        let k = tri!(self.to_property_key(&kv));
                        let this = self.frames[fi].this.clone();
                        let ok = tri!(self.set_prop(p, k, v.clone(), &this));
                        if !ok && code.strict {
                            tri!(self.type_error::<()>("Cannot assign to read only property"));
                        }
                        self.stack.push(v);
                    }
                    Op::ThrowDeleteSuper => {
                        self.frames[fi].pc = pc;
                        tri!(self.throw::<()>(ErrKind::Reference, "Cannot delete a super property"));
                    }
                    Op::Return => {
                        let f = &self.frames[fi];
                        if !f.construct && !f.stop && f.gen.is_none() {
                            let at = f.base - 2;
                            self.frames.truncate(fi);
                            match *top!() {
                                Value::Undefined => {
                                    self.stack.truncate(at);
                                    put!(Value::Undefined);
                                }
                                Value::Num(n) => {
                                    self.stack.truncate(at);
                                    put!(Value::Num(n));
                                }
                                Value::Obj(o) => {
                                    self.stack.truncate(at);
                                    put!(Value::Obj(o));
                                }
                                _ => {
                                    let v = pop!();
                                    self.stack.truncate(at);
                                    self.stack.push(v);
                                }
                            }
                            continue 'outer;
                        }
                        let mut v = pop!();
                        let (construct, derived, stop, gen) = {
                            let f = &self.frames[fi];
                            (
                                f.construct,
                                f.code.kind == FnKind::DerivedCtor,
                                f.stop,
                                f.gen,
                            )
                        };
                        if construct && !matches!(v, Value::Obj(_)) {
                            if derived && !v.is_undefined() {
                                self.frames[fi].pc = pc;
                                tri!(self.type_error::<()>(
                                    "Derived constructors may only return object or undefined"
                                ));
                            }
                            v = self.frames[fi].this.clone();
                            if let Value::Empty = v {
                                self.frames[fi].pc = pc;
                                tri!(self.throw::<()>(ErrKind::Reference, "Must call super constructor in derived class before accessing 'this' or returning from derived constructor"));
                            }
                        }
                        let f = self.frames.pop().unwrap();
                        self.stack.truncate(f.base - 2);
                        if let Some(g) = gen {
                            if let Some(p) = self.async_promise(g) {
                                self.set_gen_state(g, GenState::Done);
                                self.resolve_promise(p, v);
                                v = Value::Obj(p);
                                if stop {
                                    return Ok(v);
                                }
                            } else {
                                self.set_gen_state(g, GenState::Done);
                            }
                        }
                        if stop {
                            return Ok(v);
                        }
                        self.stack.push(v);
                        continue 'outer;
                    }
                    Op::Class(ci, has_super) => {
                        let ccode = code.funcs[ci as usize].clone();
                        let (proto_parent, ctor_parent) = if has_super == 1 {
                            self.frames[fi].pc = pc;
                            let sup = pop!();
                            match &sup {
                                Value::Null => (None, self.realm.function_proto),
                                _ if self.is_constructor(&sup) => {
                                    let so = sup.as_obj().unwrap();
                                    let pk = self.names.prototype.clone();
                                    let pp = tri!(self.get_prop(so, &pk, &sup));
                                    match pp {
                                        Value::Obj(p) => (Some(p), so),
                                        Value::Null => (None, so),
                                        _ => {
                                            tri!(self.type_error::<()>("Class extends value does not have valid prototype property"));
                                            unreachable!()
                                        }
                                    }
                                }
                                _ => {
                                    let d = self.describe(&sup);
                                    tri!(self.type_error::<()>(format!(
                                        "Class extends value {d} is not a constructor or null"
                                    )));
                                    unreachable!()
                                }
                            }
                        } else {
                            (Some(self.realm.object_proto), self.realm.function_proto)
                        };
                        let proto = self.new_object_with_proto(proto_parent);
                        let env = self.frames[fi].env;
                        let ctor = self.heap.alloc(Object::new(
                            Some(ctor_parent),
                            Kind::Closure(Box::new(Closure {
                                code: ccode.clone(),
                                env,
                                home: Some(proto),
                                fields: None,
                                arrow: None,
                            })),
                        ));
                        let (lk, nk, pk, ck) = (
                            self.names.length.clone(),
                            self.names.name.clone(),
                            self.names.prototype.clone(),
                            self.names.constructor.clone(),
                        );
                        let c = self.heap.get_mut(ctor);
                        c.props.insert(
                            lk,
                            Prop::data(Value::Num(ccode.length as f64), CONFIGURABLE),
                        );
                        c.props
                            .insert(nk, Prop::data(Value::Str(ccode.name.clone()), CONFIGURABLE));
                        c.props.insert(pk, Prop::data(Value::Obj(proto), 0));
                        self.heap
                            .get_mut(proto)
                            .props
                            .insert(ck, Prop::data(Value::Obj(ctor), WC));
                        self.stack.push(Value::Obj(ctor));
                        self.stack.push(Value::Obj(proto));
                    }
                    Op::SetFields => {
                        let f = pop!();
                        let n = self.stack.len();
                        let proto = self.stack[n - 1].as_obj().unwrap();
                        let ctor = self.stack[n - 2].as_obj().unwrap();
                        let fo = f.as_obj().unwrap();
                        if let Kind::Closure(c) = &mut self.heap.get_mut(fo).kind {
                            c.home = Some(proto);
                        }
                        if let Kind::Closure(c) = &mut self.heap.get_mut(ctor).kind {
                            c.fields = Some(fo);
                        }
                    }
                    Op::RunStaticInit => {
                        self.frames[fi].pc = pc;
                        let f = pop!();
                        let n = self.stack.len();
                        let ctor = self.stack[n - 2].clone();
                        if let (Value::Obj(fo), Value::Obj(co)) = (&f, &ctor) {
                            if let Kind::Closure(c) = &mut self.heap.get_mut(*fo).kind {
                                c.home = Some(*co);
                            }
                        }
                        tri!(self.call(&f, ctor, &[]));
                    }
                    Op::NewPrivate(c) => {
                        let d = Self::const_str(&code, c);
                        self.stack.push(Value::Sym(Sym::private(d)));
                    }
                    Op::Add => {
                        if let [.., Value::Num(x), Value::Num(y)] = &mut self.stack[..] {
                            *x += *y;
                            drop_top!();
                            continue;
                        }
                        self.frames[fi].pc = pc;
                        let b = pop!();
                        let a = pop!();
                        let r = match (&a, &b) {
                            (Value::Str(x), Value::Str(y)) => tri!(self.concat_strings(x, y)),
                            _ => tri!(self.add(a, b)),
                        };
                        self.stack.push(r);
                    }
                    Op::Sub => num2!(op, |a: f64, b: f64| a - b),
                    Op::Mul => num2!(op, |a: f64, b: f64| a * b),
                    Op::Div => num2!(op, |a: f64, b: f64| a / b),
                    Op::Mod => num2!(op, |a: f64, b: f64| js_mod(a, b)),
                    Op::Exp => num2!(op, js_pow),
                    Op::Neg => {
                        let v = pop!();
                        let r = match v {
                            Value::Num(n) => Value::Num(-n),
                            v => {
                                self.frames[fi].pc = pc;
                                match tri!(self.to_numeric(&v)) {
                                    Value::BigInt(b) => Value::from(b.neg()),
                                    n => Value::Num(-n.as_num().unwrap_or(f64::NAN)),
                                }
                            }
                        };
                        self.stack.push(r);
                    }
                    Op::Plus => {
                        let v = pop!();
                        let n = match v {
                            Value::Num(n) => n,
                            v => {
                                self.frames[fi].pc = pc;
                                tri!(self.to_number(&v))
                            }
                        };
                        self.stack.push(Value::Num(n));
                    }
                    Op::Not => {
                        let r = !truthy(top!());
                        drop_top!();
                        test!(r);
                    }
                    Op::BitNot => {
                        self.frames[fi].pc = pc;
                        let v = pop!();
                        let r = match tri!(self.to_numeric(&v)) {
                            Value::BigInt(b) => Value::from(b.not()),
                            n => Value::Num(!f64_to_int32(n.as_num().unwrap_or(0.0)) as f64),
                        };
                        self.stack.push(r);
                    }
                    Op::BitAnd => int2!(op, |a: i32, b: i32| a & b),
                    Op::BitOr => int2!(op, |a: i32, b: i32| a | b),
                    Op::BitXor => int2!(op, |a: i32, b: i32| a ^ b),
                    Op::Shl => int2!(op, |a: i32, b: i32| a.wrapping_shl(b as u32 & 31)),
                    Op::Shr => int2!(op, |a: i32, b: i32| a >> (b as u32 & 31)),
                    Op::UShr => {
                        let b = pop!();
                        let a = pop!();
                        let r = match (&a, &b) {
                            (Value::Num(x), Value::Num(y)) => Value::Num(
                                ((f64_to_int32(*x) as u32) >> (f64_to_int32(*y) as u32 & 31))
                                    as f64,
                            ),
                            _ => {
                                self.frames[fi].pc = pc;
                                tri!(self.binary_numeric(op, a, b))
                            }
                        };
                        self.stack.push(r);
                    }
                    Op::Eq | Op::Ne => {
                        self.frames[fi].pc = pc;
                        let b = pop!();
                        let a = pop!();
                        let r = tri!(self.loose_eq(&a, &b));
                        test!(r == (op == Op::Eq));
                    }
                    Op::StrictEq | Op::StrictNe => {
                        let n = self.stack.len() - 2;
                        let r = self.stack[n].strict_eq(&self.stack[n + 1]);
                        self.stack.truncate(n);
                        test!(r == (op == Op::StrictEq));
                    }
                    Op::Lt | Op::Gt | Op::Le | Op::Ge => {
                        let r = if let [.., Value::Num(x), Value::Num(y)] = &self.stack[..] {
                            let r = match op {
                                Op::Lt => x < y,
                                Op::Gt => x > y,
                                Op::Le => x <= y,
                                _ => x >= y,
                            };
                            self.stack.truncate(self.stack.len() - 2);
                            r
                        } else {
                            self.frames[fi].pc = pc;
                            let b = pop!();
                            let a = pop!();
                            match op {
                                Op::Lt => tri!(self.less_than(a, b, true)) == Some(true),
                                Op::Gt => tri!(self.less_than(b, a, false)) == Some(true),
                                Op::Le => tri!(self.less_than(b, a, false)) == Some(false),
                                _ => tri!(self.less_than(a, b, true)) == Some(false),
                            }
                        };
                        test!(r);
                    }
                    Op::In => {
                        let n = self.stack.len() - 2;
                        if let (Value::Num(k), Value::Obj(o)) = (&self.stack[n], &self.stack[n + 1])
                        {
                            if Self::item(&self.heap, *o, *k).is_some() {
                                self.stack.truncate(n);
                                test!(true);
                                continue;
                            }
                        }
                        self.frames[fi].pc = pc;
                        let o = pop!();
                        let k = pop!();
                        let Value::Obj(oo) = o else {
                            let d = self.describe(&k);
                            tri!(self.type_error::<()>(format!(
                                "Cannot use 'in' operator to search for {d} in {}",
                                self.describe(&o)
                            )));
                            unreachable!()
                        };
                        let r = self.has_element(oo, &k) || {
                            let pk = tri!(self.to_property_key(&k));
                            tri!(self.has_property(oo, &pk))
                        };
                        self.stack.push(Value::Bool(r));
                    }
                    Op::InstanceOf => {
                        self.frames[fi].pc = pc;
                        let c = pop!();
                        let v = pop!();
                        let r = tri!(self.instance_of(&v, &c));
                        self.stack.push(Value::Bool(r));
                    }
                    Op::Typeof => {
                        let v = pop!();
                        let t = self.type_of(&v);
                        self.stack.push(Value::str(t));
                    }
                    Op::Inc | Op::Dec => {
                        if let Some(Value::Num(n)) = self.stack.last_mut() {
                            *n += if op == Op::Inc { 1.0 } else { -1.0 };
                            continue;
                        }
                        let v = pop!();
                        let r = match v {
                            Value::BigInt(b) => {
                                let one = crate::bigint::BigInt::from_i64(if op == Op::Inc {
                                    1
                                } else {
                                    -1
                                });
                                match b.add(&one) {
                                    Some(r) => Value::from(r),
                                    None => {
                                        self.frames[fi].pc = pc;
                                        tri!(self.bigint_too_big())
                                    }
                                }
                            }
                            _ => Value::Num(f64::NAN),
                        };
                        self.stack.push(r);
                    }
                    Op::Jump(t) => {
                        if (t as usize) < pc {
                            ticks = ticks.wrapping_add(1);
                            self.stats.steps += 1;
                            if ticks & 0x3FF == 0 {
                                self.frames[fi].pc = pc;
                                tri!(self.check_limits());
                                if self.native_depth <= 1 && self.heap.should_collect() {
                                    self.frames[fi].pc = t as usize;
                                    continue 'outer;
                                }
                            }
                        }
                        pc = t as usize;
                    }
                    Op::JumpIfFalse(t) => {
                        let r = truthy(top!());
                        drop_top!();
                        if !r {
                            pc = t as usize;
                        }
                    }
                    Op::JumpIfTrue(t) => {
                        let r = truthy(top!());
                        drop_top!();
                        if r {
                            if (t as usize) < pc {
                                ticks = ticks.wrapping_add(1);
                                self.stats.steps += 1;
                                if ticks & 0x3FF == 0 {
                                    self.frames[fi].pc = pc;
                                    tri!(self.check_limits());
                                }
                            }
                            pc = t as usize;
                        }
                    }
                    Op::JumpIfFalseKeep(t) => {
                        if !truthy(top!()) {
                            pc = t as usize;
                        } else {
                            drop_top!();
                        }
                    }
                    Op::JumpIfTrueKeep(t) => {
                        if truthy(top!()) {
                            pc = t as usize;
                        } else {
                            drop_top!();
                        }
                    }
                    Op::JumpIfNotNullishKeep(t) => {
                        if !top!().is_nullish() {
                            pc = t as usize;
                        } else {
                            drop_top!();
                        }
                    }
                    Op::JumpIfNullishPop(t, n) => {
                        if top!().is_nullish() {
                            let len = self.stack.len();
                            self.stack.truncate(len - 1 - n as usize);
                            self.stack.push(Value::Undefined);
                            pc = t as usize;
                        }
                    }
                    Op::JumpIfNotUndefKeep(t) => {
                        if !matches!(top!(), Value::Undefined) {
                            pc = t as usize;
                        } else {
                            drop_top!();
                        }
                    }
                    Op::Throw => {
                        let v = pop!();
                        tri!(Err::<(), Value>(v));
                    }
                    Op::ThrowRef(c) => {
                        self.frames[fi].pc = pc;
                        let n = Self::const_str(&code, c);
                        tri!(self.throw::<()>(ErrKind::Reference, format!("{n} is not defined")));
                    }
                    Op::ThrowAssignCall => {
                        self.frames[fi].pc = pc;
                        tri!(self.throw::<()>(ErrKind::Reference, "Invalid assignment target"));
                    }
                    Op::ThrowConst(_) => {
                        self.frames[fi].pc = pc;
                        tri!(self.type_error::<()>("Assignment to constant variable."));
                    }
                    Op::ThrowTypeError(c) => {
                        self.frames[fi].pc = pc;
                        let n = Self::const_str(&code, c);
                        tri!(self.type_error::<()>(n.to_rust()));
                    }
                    Op::EnterTry(t) => {
                        let env = self.frames[fi].env;
                        let sp = self.stack.len();
                        self.frames[fi].tries.push(TryEntry {
                            handler: t,
                            sp,
                            env,
                        });
                    }
                    Op::LeaveTry => {
                        self.frames[fi].tries.pop();
                    }
                    Op::GetIter => {
                        self.frames[fi].pc = pc;
                        let v = pop!();
                        let r = tri!(self.get_iterator(&v));
                        self.stack.push(Value::Obj(r));
                    }
                    Op::JumpIfNotArrayIter(t) => {
                        if !self.array_proto_iter_unmodified() {
                            pc = t as usize;
                        }
                    }
                    Op::IterNext(t) => {
                        self.frames[fi].pc = pc;
                        let rec = top!().as_obj().unwrap();
                        match tri!(self.iter_step(rec)) {
                            Some(v) => self.stack.push(v),
                            None => pc = t as usize,
                        }
                    }
                    Op::IterValue => {
                        self.frames[fi].pc = pc;
                        let rec = top!().as_obj().unwrap();
                        let v = tri!(self.iter_step(rec)).unwrap_or(Value::Undefined);
                        self.stack.push(v);
                    }
                    Op::IterRest => {
                        self.frames[fi].pc = pc;
                        let rec = top!().as_obj().unwrap();
                        let mut v = Vec::new();
                        while let Some(x) = tri!(self.iter_step(rec)) {
                            v.push(x);
                        }
                        let a = self.new_array(v);
                        self.stack.push(Value::Obj(a));
                    }
                    Op::IterClose => {
                        self.frames[fi].pc = pc;
                        let rec = pop!().as_obj().unwrap();
                        tri!(self.iter_close(rec));
                    }
                    Op::IterCloseThrow => {
                        self.frames[fi].pc = pc;
                        let rec = pop!().as_obj().unwrap();
                        // a generator's return() is not a throw completion
                        if self.is_return_marker(top!()) {
                            tri!(self.iter_close(rec));
                        } else {
                            let _ = self.iter_close(rec);
                        }
                    }
                    Op::IterDrop => {
                        self.stack.pop();
                    }
                    Op::ForInInit => {
                        self.frames[fi].pc = pc;
                        let v = pop!();
                        let it = tri!(self.for_in_iterator(&v));
                        self.stack.push(Value::Obj(it));
                    }
                    Op::ForInNext(t) => {
                        self.frames[fi].pc = pc;
                        let it = top!().as_obj().unwrap();
                        match tri!(self.for_in_next(it)) {
                            Some(k) => self.stack.push(Value::Str(k)),
                            None => pc = t as usize,
                        }
                    }
                    Op::GenStart => {
                        if code.is_gen {
                            self.frames[fi].pc = pc;
                            // create the (async) generator; return it to the caller
                            let func = self.frames[fi].func.unwrap();
                            let pk = self.names.prototype.clone();
                            let dflt = if code.is_async {
                                self.realm.async_generator_proto
                            } else {
                                self.realm.generator_proto
                            };
                            let proto = match tri!(self.get_prop(func, &pk, &Value::Obj(func))) {
                                Value::Obj(p) => p,
                                _ => dflt,
                            };
                            let g = self.heap.alloc(Object::new(
                                Some(proto),
                                Kind::Generator(Box::new(Generator {
                                    awaiting: false,
                                    state: GenState::Start,
                                    frame: None,
                                    promise: None,
                                    is_async: code.is_async,
                                    queue: Default::default(),
                                })),
                            ));
                            self.frames[fi].gen = Some(g);
                            let f = self.suspend_top(pc);
                            if let Kind::Generator(gen) = &mut self.heap.get_mut(g).kind {
                                gen.state = GenState::Start;
                            }
                            if f.stop {
                                return Ok(Value::Obj(g));
                            }
                            self.stack.push(Value::Obj(g));
                            continue 'outer;
                        } else if code.is_async && !code.is_gen {
                            let p = self.new_promise();
                            let g = self.heap.alloc(Object::new(
                                None,
                                Kind::Generator(Box::new(Generator {
                                    awaiting: false,
                                    state: GenState::Running,
                                    frame: None,
                                    promise: Some(p),
                                    is_async: true,
                                    queue: Default::default(),
                                })),
                            ));
                            self.frames[fi].gen = Some(g);
                        }
                    }
                    Op::Yield => {
                        let v = pop!();
                        let f = self.suspend_top(pc);
                        debug_assert!(f.stop);
                        return Ok(v);
                    }
                    Op::YieldStar => {
                        self.frames[fi].pc = pc;
                        // [rec sent] → forward `sent` to the inner iterator as
                        // next/throw/return (how we were resumed); yield its
                        // result object verbatim, or finish with its value
                        use crate::iter::YieldStep;
                        let sent = pop!();
                        let rec = top!().as_obj().unwrap();
                        let mode = std::mem::replace(&mut self.resume_mode, ResumeMode::Next);
                        let step = match mode {
                            ResumeMode::Next => tri!(self.iter_send(rec, sent)),
                            ResumeMode::Throw => {
                                let tk = self.names.throw_.clone();
                                match tri!(self.iter_call_method(rec, &tk, sent)) {
                                    Some(r) => r,
                                    None => {
                                        tri!(self.iter_close(rec));
                                        tri!(self.type_error::<YieldStep>(
                                            "The iterator does not provide a 'throw' method"
                                        ))
                                    }
                                }
                            }
                            ResumeMode::Return => {
                                let rk = self.names.return_.clone();
                                match tri!(self.iter_call_method(rec, &rk, sent.clone())) {
                                    Some(YieldStep::Done(v)) => {
                                        let m = self.return_marker(v);
                                        tri!(Err::<YieldStep, Value>(m))
                                    }
                                    Some(r) => r,
                                    None => {
                                        let m = self.return_marker(sent);
                                        tri!(Err::<YieldStep, Value>(m))
                                    }
                                }
                            }
                        };
                        match step {
                            YieldStep::Done(value) => {
                                self.stack.pop();
                                self.stack.push(value);
                            }
                            YieldStep::Value(value) => {
                                let f = self.suspend_top(pc - 1);
                                debug_assert!(f.stop);
                                return Ok(value);
                            }
                            YieldStep::Raw(result) => {
                                self.raw_yield = true;
                                let f = self.suspend_top(pc - 1);
                                debug_assert!(f.stop);
                                return Ok(result);
                            }
                        }
                    }
                    Op::Await => {
                        self.frames[fi].pc = pc;
                        let v = pop!();
                        let g = self.frames[fi].gen.expect("await outside async function");
                        let p = tri!(self.promise_resolve(v));
                        let f = self.suspend_top(pc);
                        self.await_promise(p, g);
                        let Some(outer) = self.async_promise(g) else {
                            // async generator: its driver resumes it when p settles
                            if let Kind::Generator(gen) = &mut self.heap.get_mut(g).kind {
                                gen.awaiting = true;
                            }
                            debug_assert!(f.stop);
                            return Ok(Value::Undefined);
                        };
                        if f.stop {
                            return Ok(Value::Obj(outer));
                        }
                        self.stack.push(Value::Obj(outer));
                        continue 'outer;
                    }
                    Op::GetAsyncIter => {
                        self.frames[fi].pc = pc;
                        let v = pop!();
                        let r = tri!(self.get_async_iterator(&v));
                        self.stack.push(Value::Obj(r));
                    }
                    Op::AsyncForNext(t) => {
                        self.frames[fi].pc = pc;
                        let rec = top!().as_obj().unwrap();
                        match self.async_record(rec) {
                            Some((iter, next)) => {
                                // a failure of next(), of its promise or of
                                // the result's getters doesn't close the
                                // iterator: it counts as done until the
                                // result is unwrapped
                                self.mark_async_done(rec);
                                let p = tri!(self.call(&next, iter, &[]));
                                self.stack.push(p);
                            }
                            None => match tri!(self.iter_step(rec)) {
                                Some(v) => self.stack.push(v),
                                None => pc = t as usize,
                            },
                        }
                    }
                    Op::AsyncForUnwrap(t) => {
                        self.frames[fi].pc = pc;
                        let rec = self.stack[self.stack.len() - 2].as_obj().unwrap();
                        if self.is_async_record(rec) {
                            let r = pop!();
                            let (v, done) = tri!(self.iter_result_parts(&r));
                            if done {
                                pc = t as usize;
                            } else {
                                self.set_async_done(rec, false);
                                self.stack.push(v);
                            }
                        }
                    }
                    Op::YStarCall => {
                        self.frames[fi].pc = pc;
                        let mode = match pop!() {
                            Value::Num(n) => n as u8,
                            _ => 0,
                        };
                        let recv = pop!();
                        let rec = top!().as_obj().unwrap();
                        let (iter, next) = self.async_record(rec).expect("async yield* record");
                        let (x, kind) = match mode {
                            0 => (tri!(self.call(&next, iter, &[recv])), 0.0),
                            1 => {
                                let tk = self.names.throw_.clone();
                                match tri!(self.get_method(&iter, &tk)) {
                                    Some(m) => (tri!(self.call(&m, iter, &[recv])), 0.0),
                                    None => {
                                        // no throw(): close the iterator, then fail
                                        let rk = self.names.return_.clone();
                                        match tri!(self.get_method(&iter, &rk)) {
                                            Some(m) => (tri!(self.call(&m, iter, &[])), 2.0),
                                            None => tri!(self.type_error(
                                                "The iterator does not provide a 'throw' method"
                                            )),
                                        }
                                    }
                                }
                            }
                            _ => {
                                let rk = self.names.return_.clone();
                                match tri!(self.get_method(&iter, &rk)) {
                                    Some(m) => (tri!(self.call(&m, iter, &[recv])), 1.0),
                                    None => (recv, 4.0),
                                }
                            }
                        };
                        self.stack.push(x);
                        self.stack.push(Value::Num(kind));
                    }
                    Op::YStarCheck(t) => {
                        self.frames[fi].pc = pc;
                        let r = pop!();
                        let kind = match pop!() {
                            Value::Num(n) => n as u8,
                            _ => 0,
                        };
                        match kind {
                            4 => {
                                // no return(): finish with the awaited value
                                let m = self.return_marker(r);
                                tri!(Err::<(), Value>(m));
                            }
                            2 => {
                                tri!(self.type_error::<()>(
                                    "The iterator does not provide a 'throw' method"
                                ));
                            }
                            _ => {
                                let (v, done) = tri!(self.iter_result_parts(&r));
                                if !done {
                                    self.stack.push(v);
                                } else if kind == 1 {
                                    let m = self.return_marker(v);
                                    tri!(Err::<(), Value>(m));
                                } else {
                                    self.stack.push(v);
                                    pc = t as usize;
                                }
                            }
                        }
                    }
                    Op::YieldDeleg => {
                        let v = pop!();
                        let f = self.suspend_top(pc);
                        debug_assert!(f.stop);
                        return Ok(v);
                    }
                    Op::AsyncIterClose(quiet) => {
                        self.frames[fi].pc = pc;
                        let rec = pop!().as_obj().unwrap();
                        let r = self.async_iter_close(rec);
                        if quiet == 0 {
                            let v = tri!(r);
                            self.stack.push(v);
                        }
                    }
                    Op::AsyncIterCloseThrow(t) => {
                        // a throw completion is pending: errors from
                        // return() lose, and an iterator whose own next()
                        // failed (already done) isn't closed at all
                        let rec = pop!().as_obj().unwrap();
                        if self.async_record(rec).is_some() {
                            let r = self.async_iter_close(rec);
                            self.stack.push(r.unwrap_or(Value::Undefined));
                        } else {
                            pc = t as usize;
                        }
                    }
                    Op::CatchGuard => {
                        if self.is_return_marker(top!()) {
                            let m = pop!();
                            tri!(Err::<(), Value>(m));
                        }
                    }
                    Op::UsingAdd(slot, hint) => {
                        self.frames[fi].pc = pc;
                        let v = top!().clone();
                        let list = self.stack[base + slot as usize].clone();
                        let f = Value::Obj(self.realm.using_add);
                        let h = Value::Num(hint as f64);
                        tri!(self.call(&f, Value::Undefined, &[list, v, h]));
                    }
                    Op::Dispose(slot) | Op::DisposeErr(slot) => {
                        self.frames[fi].pc = pc;
                        let err = matches!(op, Op::DisposeErr(_)).then(|| pop!());
                        let list = self.stack[base + slot as usize].clone();
                        let (has_err, err) = self.completion_error(err);
                        let f = Value::Obj(self.realm.using_dispose);
                        tri!(self.call(&f, Value::Undefined, &[list, has_err, err]));
                    }
                    Op::DisposeAsync(slot, t) | Op::DisposeAsyncErr(slot, t) => {
                        self.frames[fi].pc = pc;
                        let err = matches!(op, Op::DisposeAsyncErr(..)).then(|| pop!());
                        let list = self.stack[base + slot as usize].clone();
                        let (has_err, err) = self.completion_error(err);
                        let f = Value::Obj(self.realm.using_dispose_async);
                        match tri!(self.call(&f, Value::Undefined, &[list, has_err, err])) {
                            p @ Value::Obj(_) => self.stack.push(p),
                            _ => pc = t as usize,
                        }
                    }
                    Op::Debugger | Op::Nop => {}
                }
            }
        }
    }

    /// One step of work in a native: a loop iteration over a length the
    /// script chose, a nested native call. Every 1024 steps the budget and
    /// deadline are checked, as bytecode does on loops and calls, so a
    /// script can't run past its deadline inside a native.
    #[inline]
    pub fn tick(&mut self) -> Result<(), Value> {
        self.call_ticks = self.call_ticks.wrapping_add(1);
        self.stats.steps += 1;
        if self.call_ticks & 0x3FF == 0 {
            return self.check_limits();
        }
        Ok(())
    }

    pub(crate) fn tick_n(&mut self, n: u32) -> Result<(), Value> {
        let prev = self.call_ticks;
        let next = prev.wrapping_add(n);
        self.call_ticks = next;
        self.stats.steps += u64::from(n);
        if (prev & !0x3FF) != (next & !0x3FF) {
            return self.check_limits();
        }
        Ok(())
    }

    fn check_limits(&mut self) -> Result<(), Value> {
        if let Some(stop) = &self.interrupt {
            if stop.load(Ordering::Relaxed) {
                self.terminating = true;
                return self.throw(ErrKind::Range, "Script was stopped");
            }
        }
        if let Some(d) = self.deadline {
            if Instant::now() > d {
                self.terminating = true;
                return self.throw(ErrKind::Range, "Script timed out");
            }
        }
        if let Some(b) = &mut self.budget {
            *b = b.saturating_sub(1024);
            if *b == 0 {
                self.terminating = true;
                return self.throw(ErrKind::Range, "Script ran too long");
            }
        }
        if let Some(over) = self.over_memory {
            if !over() {
                self.memory_pressed = 0;
            } else if self.memory_pressed < 4 {
                // over: have the next safe point collect, and look again
                // at the next checks
                self.memory_pressed += 1;
                self.heap.since_gc = self.heap.threshold;
            } else {
                self.terminating = true;
                return self.throw(ErrKind::Range, "Out of memory");
            }
        }
        Ok(())
    }

    /// The object `super.x` reads from: the home object's prototype, or null.
    fn super_base(&mut self, fi: usize) -> Result<Value, Value> {
        let home = self.frames[fi]
            .func
            .and_then(|f| match &self.heap.get(f).kind {
                Kind::Closure(c) => c.home,
                _ => None,
            });
        match home {
            Some(h) => Ok(self.heap.get(h).proto.map_or(Value::Null, Value::Obj)),
            None => self.throw(ErrKind::Syntax, "'super' keyword unexpected here"),
        }
    }

    fn super_get(
        &mut self,
        fi: usize,
        home: Value,
        kv: &Value,
    ) -> Result<(ObjRef, PropKey, Value), Value> {
        let Some(p) = home.as_obj() else {
            return self.type_error("Cannot read property of null super base");
        };
        let k = self.to_property_key(kv)?;
        let this = self.frames[fi].this.clone();
        let v = self.get_prop(p, &k, &this)?;
        Ok((p, k, v))
    }

    /// A computed `static [k]()` may not replace a constructor's `prototype`.
    fn check_static_key(&mut self, o: ObjRef, k: &PropKey) -> Result<(), Value> {
        if *k == self.names.prototype
            && matches!(self.heap.get(o).kind, Kind::Closure(_))
            && self
                .heap
                .get(o)
                .props
                .get(k)
                .is_some_and(|p| !p.configurable())
        {
            return self.type_error("Cannot redefine property: prototype");
        }
        Ok(())
    }

    /// DefineField: private fields are added once; public ones go through
    /// `[[DefineOwnProperty]]`, which may refuse.
    fn define_field(&mut self, o: ObjRef, k: PropKey, v: Value) -> Result<(), Value> {
        if is_private(&k) {
            let obj = self.heap.get(o);
            if obj.props.contains(&k) || !obj.extensible {
                return self.type_error("Cannot add private field to this object");
            }
            self.heap
                .get_mut(o)
                .props
                .insert(k, Prop::data(v, WRITABLE));
        } else if !self.create_data_property(o, k, v)? {
            return self.type_error("Cannot define class field");
        }
        Ok(())
    }

    /// The object collecting a class's private methods.
    fn private_methods(&mut self, ctor: ObjRef) -> ObjRef {
        let ff = match &self.heap.get(ctor).kind {
            Kind::Closure(c) => c.fields.expect("class with private methods"),
            _ => unreachable!("class constructor"),
        };
        if let Kind::Closure(c) = &self.heap.get(ff).kind {
            if let Some(t) = c.fields {
                return t;
            }
        }
        let t = self.new_object();
        if let Kind::Closure(c) = &mut self.heap.get_mut(ff).kind {
            c.fields = Some(t);
        }
        t
    }

    /// InitializeInstanceElements: private methods, then the fields.
    fn init_instance(&mut self, ff: ObjRef, this: Value) -> Result<(), Value> {
        let methods = match &self.heap.get(ff).kind {
            Kind::Closure(c) => c.fields,
            _ => None,
        };
        if let (Some(t), Value::Obj(o)) = (methods, &this) {
            for k in self.heap.get(t).props.keys().to_vec() {
                let p = self.heap.get(t).props.get(&k).map(|p| p.cloned());
                let target = self.heap.get(*o);
                if target.props.contains(&k) || !target.extensible {
                    return self.type_error("Cannot add private methods to this object");
                }
                if let Some(p) = p {
                    self.heap.get_mut(*o).props.insert(k, p);
                }
            }
        }
        self.call(&Value::Obj(ff), this, &[])?;
        Ok(())
    }

    fn set_home(&mut self, f: &Value, home: ObjRef) {
        if let Value::Obj(fo) = f {
            if let Kind::Closure(c) = &mut self.heap.get_mut(*fo).kind {
                c.home = Some(home);
            }
        }
    }

    /// SetFunctionName for anonymous functions defined with computed keys.
    fn name_anonymous(&mut self, fo: ObjRef, key: &PropKey, prefix: &str) {
        let anon = match &self.heap.get(fo).kind {
            Kind::Closure(c) => c.code.name.is_empty() || !prefix.is_empty(),
            _ => false,
        };
        if !anon {
            return;
        }
        self.materialize(fo);
        let base = match key {
            PropKey::Str(s) => s.to_rust(),
            PropKey::Sym(s) => match s.desc() {
                Some(d) => format!("[{d}]"),
                None => String::new(),
            },
        };
        let nk = self.names.name.clone();
        self.heap.get_mut(fo).props.insert(
            nk,
            Prop::data(Value::str(&format!("{prefix}{base}")), CONFIGURABLE),
        );
    }

    fn template_object(&mut self, code: &Rc<Code>, i: u32) -> ObjRef {
        let key = (Rc::as_ptr(code) as usize, i);
        if let Some(&o) = self.templates.get(&key) {
            return o;
        }
        let site = code.templates[i as usize].clone();
        let cooked: Vec<Value> = site
            .cooked
            .iter()
            .map(|c| c.clone().map(Value::Str).unwrap_or(Value::Undefined))
            .collect();
        let raw: Vec<Value> = site.raw.iter().map(|r| Value::Str(r.clone())).collect();
        let raw_arr = self.new_array(raw);
        let arr = self.new_array(cooked);
        let rk = self.names.raw.clone();
        self.heap
            .get_mut(arr)
            .props
            .insert(rk, Prop::data(Value::Obj(raw_arr), 0));
        for o in [arr, raw_arr] {
            let ob = self.heap.get_mut(o);
            ob.extensible = false;
            ob.elem_flags = ENUMERABLE;
            ob.len_ro = true;
        }
        self.templates.insert(key, arr);
        arr
    }

    fn make_arguments(&mut self, args: &[Value], callee: Option<ObjRef>) -> ObjRef {
        let p = self.realm.object_proto;
        let n = args.len();
        let mut obj = Object::new(Some(p), Kind::Arguments(None));
        obj.args_dense = n as u32;
        let o = self.heap.alloc(obj);
        let lk = self.names.length.clone();
        let it = self.realm.array_values;
        let ik = PropKey::Sym(self.sym.iterator.clone());
        let ck = self.names.callee.clone();
        let throw_te = self.realm.throw_type_error;
        let props = &mut self.heap.get_mut(o).props;
        props.reserve(n + 3);
        for (i, v) in args.iter().enumerate() {
            props.insert(PropKey::index(i as u32), Prop::data(v.clone(), WEC));
        }
        props.insert(lk, Prop::data(Value::Num(n as f64), WC));
        props.insert(ik, Prop::data(Value::Obj(it), WC));
        if let Some(c) = callee {
            props.insert(ck, Prop::data(Value::Obj(c), WC));
        } else {
            props.insert(
                ck,
                Prop {
                    slot: crate::object::Slot::Accessor(Some(throw_te), Some(throw_te)),
                    flags: 0,
                },
            );
        }
        o
    }

    /// Elements of an array (for spread calls).
    pub fn array_items(&self, v: &Value) -> Vec<Value> {
        match v {
            Value::Obj(o) => match &self.heap.get(*o).kind {
                Kind::Array(el) => el
                    .iter()
                    .map(|x| {
                        if let Value::Empty = x {
                            Value::Undefined
                        } else {
                            x.clone()
                        }
                    })
                    .collect(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    // ------------------------------------------------------------ globals

    // Global inline cache entries: vm id (16 bits) | epoch (16) | lexical
    // flag (1) | slot or global-object property index (31). An entry is
    // trusted only after checking that the slot still holds that name.

    fn ic_entry(&self, lex: bool, i: usize) -> u64 {
        ((self.vm_id as u64) << 48)
            | ((self.global_epoch as u64) << 32)
            | if lex { 1 << 31 } else { 0 }
            | (i as u64 & 0x7fff_ffff)
    }

    /// The cached slot for global `c` of `code`: (is lexical, index).
    #[inline]
    fn ic_lookup(&self, code: &Code, c: u32) -> Option<(bool, usize)> {
        let e = code.ic().gcache[c as usize].get();
        if (e >> 48) as u16 != self.vm_id || ((e >> 32) & 0xffff) as u16 != self.global_epoch {
            return None;
        }
        let lex = e & (1 << 31) != 0;
        let i = (e & 0x7fff_ffff) as usize;
        let Value::Str(name) = &code.consts[c as usize] else {
            return None;
        };
        let ok = if lex {
            self.lex_names.get(i) == Some(name)
        } else {
            matches!(self.heap.get(self.global).props.key_at(i), Some(PropKey::Str(k)) if k == name)
        };
        ok.then_some((lex, i))
    }

    #[inline]
    fn global_ic_get(&self, code: &Code, c: u32) -> Option<Value> {
        let (lex, i) = self.ic_lookup(code, c)?;
        if lex {
            match &self.lex_slots[i].0 {
                Value::Empty => None,
                v => Some(v.clone()),
            }
        } else {
            match self.heap.get(self.global).props.at(i) {
                Slot::Data(v) => Some(v.clone()),
                Slot::Accessor(..) => None,
            }
        }
    }

    /// Store through the cache; gives the value back when the slow path
    /// is needed.
    #[inline]
    fn global_ic_set(&mut self, code: &Code, c: u32, v: Value) -> Option<Value> {
        let Some((lex, i)) = self.ic_lookup(code, c) else {
            return Some(v);
        };
        if lex {
            let s = &mut self.lex_slots[i];
            if s.1 || matches!(s.0, Value::Empty) {
                return Some(v);
            }
            s.0 = v;
        } else {
            let g = self.global;
            let props = &mut self.heap.get_mut(g).props;
            let writable = props.flags_at(i) & WRITABLE != 0;
            let slot = props.at_mut(i);
            if !matches!(slot, Slot::Data(_)) || !writable {
                return Some(v);
            }
            *slot = Slot::Data(v);
        }
        None
    }

    /// Remember where global `name` lives after a slow-path access.
    fn global_ic_fill(&mut self, code: &Code, c: u32, name: &JsStr) {
        let e = if let Some(&s) = self.global_lex.get(name) {
            self.ic_entry(true, s as usize)
        } else {
            match self
                .heap
                .get(self.global)
                .props
                .position(&PropKey::Str(name.clone()))
            {
                Some(i) if i < 0x7fff_ffff => self.ic_entry(false, i),
                _ => return,
            }
        };
        code.ic().gcache[c as usize].set(e);
    }

    pub fn get_global(&mut self, name: &JsStr, throw: bool) -> JsResult {
        if let Some(&s) = self.global_lex.get(name) {
            let v = &self.lex_slots[s as usize].0;
            if let Value::Empty = v {
                return self.throw(
                    ErrKind::Reference,
                    format!("Cannot access '{name}' before initialization"),
                );
            }
            return Ok(v.clone());
        }
        let g = self.global;
        let k = PropKey::Str(name.clone());
        if self.has_property(g, &k)? {
            return self.get_prop(g, &k, &Value::Obj(g));
        }
        if throw {
            self.throw(ErrKind::Reference, format!("{name} is not defined"))
        } else {
            Ok(Value::Undefined)
        }
    }

    // ------------------------------------------------- object environments
    //
    // `with` statements: every property operation on the binding object
    // goes through these four helpers (the only place to adapt when
    // `[[HasProperty]]`, `[[Get]]`, `[[Set]]` and `[[Delete]]` become
    // observable, as with proxies).

    fn binding_name(k: &PropKey) -> String {
        match k {
            PropKey::Str(s) => s.to_rust(),
            _ => String::new(),
        }
    }

    fn env_obj_has(&mut self, o: ObjRef, k: &PropKey) -> Result<bool, Value> {
        self.has_property(o, k)
    }

    fn env_obj_get(&mut self, o: ObjRef, k: &PropKey) -> JsResult {
        self.get_prop(o, k, &Value::Obj(o))
    }

    fn env_obj_set(&mut self, o: ObjRef, k: PropKey, v: Value) -> Result<bool, Value> {
        self.set_prop(o, k, v, &Value::Obj(o))
    }

    fn env_obj_delete(&mut self, o: ObjRef, k: &PropKey) -> Result<bool, Value> {
        self.delete_prop(o, k)
    }

    /// HasBinding of an object environment record (with `@@unscopables`).
    fn with_has_binding(&mut self, o: ObjRef, k: &PropKey) -> Result<bool, Value> {
        if !self.env_obj_has(o, k)? {
            return Ok(false);
        }
        let uk = PropKey::Sym(self.sym.unscopables.clone());
        if let Value::Obj(u) = self.env_obj_get(o, &uk)? {
            let blocked = self.env_obj_get(u, k)?;
            if truthy(&blocked) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// GetBindingValue.
    fn with_get_binding(&mut self, o: ObjRef, k: &PropKey, strict: bool) -> JsResult {
        if !self.env_obj_has(o, k)? {
            if strict {
                return self.throw(
                    ErrKind::Reference,
                    format!("{} is not defined", Self::binding_name(k)),
                );
            }
            return Ok(Value::Undefined);
        }
        self.env_obj_get(o, k)
    }

    /// SetMutableBinding.
    fn with_set_binding(
        &mut self,
        o: ObjRef,
        k: PropKey,
        v: Value,
        strict: bool,
    ) -> Result<(), Value> {
        let still = self.env_obj_has(o, &k)?;
        if !still && strict {
            return self.throw(
                ErrKind::Reference,
                format!("{} is not defined", Self::binding_name(&k)),
            );
        }
        let desc = Self::binding_name(&k);
        let ok = self.env_obj_set(o, k, v)?;
        if !ok && strict {
            return self.type_error(format!("Cannot assign to read only property '{desc}'"));
        }
        Ok(())
    }

    pub fn set_global(&mut self, name: &JsStr, v: Value, strict: bool) -> Result<(), Value> {
        if let Some(&s) = self.global_lex.get(name) {
            let (cur, is_const) = &mut self.lex_slots[s as usize];
            if let Value::Empty = cur {
                return self.throw(
                    ErrKind::Reference,
                    format!("Cannot access '{name}' before initialization"),
                );
            }
            if *is_const {
                return self.type_error("Assignment to constant variable.");
            }
            *cur = v;
            return Ok(());
        }
        let g = self.global;
        let k = PropKey::Str(name.clone());
        if !self.has_property(g, &k)? {
            if strict {
                return self.throw(ErrKind::Reference, format!("{name} is not defined"));
            }
            self.heap.get_mut(g).props.insert(k, Prop::data(v, WEC));
            return Ok(());
        }
        let ok = self.set_prop(g, k, v, &Value::Obj(g))?;
        if !ok && strict {
            return self.type_error(format!("Cannot assign to read only property '{name}'"));
        }
        Ok(())
    }

    // ------------------------------------------------------------ scripts

    /// Parse, compile and run a script in the global scope. With
    /// `completion`, the result is the value of the last expression
    /// statement (like `eval` and a REPL); otherwise `undefined`.
    pub fn eval_script(&mut self, src: &str, file: &str, completion: bool) -> JsResult {
        let prog = match crate::parser::parse(src) {
            Ok(p) => p,
            Err(e) => {
                return self.throw(
                    ErrKind::Syntax,
                    format!("{} ({}:{}:{})", e.msg, file, e.line, e.col),
                )
            }
        };
        let code = match crate::compiler::compile_program(&prog, file, completion) {
            Ok(c) => c,
            Err(e) => {
                return self.throw(ErrKind::Syntax, format!("{} ({}:{})", e.msg, file, e.line))
            }
        };
        self.run_code(code)
    }

    /// Throw where strings may not become code (HostEnsureCanCompileStrings).
    pub(crate) fn may_eval(&mut self) -> Result<(), Value> {
        match self.no_eval.clone() {
            Some(why) => self.throw(ErrKind::Eval, why),
            None => Ok(()),
        }
    }

    /// Direct eval of `arg` from frame `fi`: push a frame running the
    /// code in the caller's environment, with its `this`, function and
    /// `new.target` (`None`), or return a non-string `arg` as it is.
    fn direct_eval(
        &mut self,
        fi: usize,
        arg: Value,
        site: &Rc<crate::compiler::EvalSite>,
    ) -> Result<Option<Value>, Value> {
        let Value::Str(s) = arg else {
            return Ok(Some(arg));
        };
        self.may_eval()?;
        let src = s.to_rust();
        let prog = match crate::parser::parse_eval(&src, &site.opts) {
            Ok(p) => p,
            Err(e) => {
                return self.throw(
                    ErrKind::Syntax,
                    format!("{} (eval:{}:{})", e.msg, e.line, e.col),
                )
            }
        };
        let code = match crate::compiler::compile_eval(&prog, site, "eval") {
            Ok(c) => c,
            Err(e) => return self.throw(ErrKind::Syntax, format!("{} (eval:{})", e.msg, e.line)),
        };
        let caller = &self.frames[fi];
        let (env, this, func, nt) = (
            caller.env,
            caller.this.clone(),
            caller.func,
            caller.new_target,
        );
        let fpos = self.stack.len();
        self.stack.push(Value::Undefined);
        self.stack.push(this.clone());
        for _ in 0..code.nlocals {
            self.stack.push(Value::Undefined);
        }
        self.frames.push(Frame {
            code,
            pc: 0,
            base: fpos + 2,
            env,
            this,
            func,
            new_target: nt,
            args: None,
            tries: Vec::new(),
            construct: false,
            stop: false,
            gen: None,
        });
        Ok(None)
    }

    /// Indirect eval: `src` as eval code in the global scope.
    pub fn indirect_eval(&mut self, src: &str) -> JsResult {
        self.may_eval()?;
        let site = crate::compiler::EvalSite::global();
        let prog = match crate::parser::parse_eval(src, &site.opts) {
            Ok(p) => p,
            Err(e) => {
                return self.throw(
                    ErrKind::Syntax,
                    format!("{} (eval:{}:{})", e.msg, e.line, e.col),
                )
            }
        };
        let code = match crate::compiler::compile_eval(&prog, &site, "eval") {
            Ok(c) => c,
            Err(e) => return self.throw(ErrKind::Syntax, format!("{} (eval:{})", e.msg, e.line)),
        };
        self.run_code(code)
    }

    /// Run compiled top-level code.
    pub fn run_code(&mut self, code: Rc<Code>) -> JsResult {
        let _entry = crate::stack::Entry::new();
        if self.native_depth > MAX_NATIVE_DEPTH || !crate::stack::ok() {
            return self.throw(ErrKind::Range, "Maximum call stack size exceeded");
        }
        let top = self.native_depth == 0;
        if top {
            self.terminating = false;
        }
        let fpos = self.stack.len();
        let g = Value::Obj(self.global);
        self.stack.push(Value::Undefined);
        self.stack.push(g.clone());
        for _ in 0..code.nlocals {
            self.stack.push(Value::Undefined);
        }
        self.frames.push(Frame {
            code,
            pc: 0,
            base: fpos + 2,
            env: None,
            this: g,
            func: None,
            new_target: None,
            args: None,
            tries: Vec::new(),
            construct: false,
            stop: true,
            gen: None,
        });
        self.native_depth += 1;
        let r = self.run();
        self.native_depth -= 1;
        r
    }

    // ------------------------------------------------------------ jobs

    /// Run all pending microtasks.
    pub fn run_jobs(&mut self) {
        self.run_jobs_until(None);
    }

    /// Run pending microtasks. With a limit, each may take the `Duration`,
    /// and none starts after the `Instant` or after one was terminated: the
    /// rest stay queued, unless memory ran out.
    pub fn run_jobs_until(&mut self, limit: Option<(Instant, Duration)>) {
        let mut guard = 0u64;
        while !self.jobs.is_empty() {
            if let Some((until, each)) = limit {
                let now = Instant::now();
                if now > until {
                    return;
                }
                self.deadline = Some(now + each);
            }
            let Some(job) = self.jobs.pop_front() else {
                return;
            };
            guard += 1;
            if guard > 10_000_000 {
                break;
            }
            // The job's objects are held only here while it calls into
            // JavaScript, which may collect garbage: keep them rooted.
            let mark = self.temp_roots.len();
            match &job {
                Job::Reaction { reaction, arg, .. } => {
                    self.temp_roots.push(arg.clone());
                    match &reaction.kind {
                        ReactionKind::Then {
                            handler,
                            capability,
                        } => {
                            self.temp_roots.extend(handler.iter().cloned());
                            if let Some((p, a, b)) = capability {
                                self.temp_roots
                                    .extend([Value::Obj(*p), a.clone(), b.clone()]);
                            }
                        }
                        ReactionKind::Resume { coroutine }
                        | ReactionKind::ReturnAwait { coroutine, .. } => {
                            self.temp_roots.push(Value::Obj(*coroutine))
                        }
                    }
                }
                Job::Thenable {
                    promise,
                    thenable,
                    then,
                } => self
                    .temp_roots
                    .extend([Value::Obj(*promise), thenable.clone(), then.clone()]),
                Job::Callback { f, args } => {
                    self.temp_roots.push(f.clone());
                    self.temp_roots.extend(args.iter().cloned());
                }
            }
            let r = match job {
                Job::Reaction {
                    reaction,
                    arg,
                    rejected,
                } => self.run_reaction(reaction, arg, rejected),
                Job::Thenable {
                    promise,
                    thenable,
                    then,
                } => self.run_thenable(promise, thenable, then),
                Job::Callback { f, args } => self.call(&f, Value::Undefined, &args).map(|_| ()),
            };
            self.temp_roots.truncate(mark);
            if let Err(e) = r {
                if self.terminating {
                    let why = self.error_text(&e);
                    if limit.is_none() || why.contains("Out of memory") {
                        self.jobs.clear();
                    }
                    self.stopped_job = Some(why);
                    return;
                }
                let msg = self.error_text(&e);
                (self.host.console)("error", &format!("Uncaught (in promise) {msg}"));
            }
        }
    }

    /// Text of a thrown value for reports (`stack` if available).
    pub fn error_text(&mut self, e: &Value) -> String {
        if let Value::Obj(o) = e {
            let sk = self.names.stack.clone();
            if let Some(p) = self.get_own(*o, &sk) {
                if let Slot::Data(Value::Str(s)) = p.slot {
                    return s.to_rust();
                }
            }
        }
        match self.to_string(e) {
            Ok(s) => s.to_rust(),
            Err(_) => "<error>".into(),
        }
    }
}

impl Frame {
    fn clone_shallow(&self) -> Frame {
        Frame {
            code: self.code.clone(),
            pc: self.pc,
            base: self.base,
            env: self.env,
            this: self.this.clone(),
            func: self.func,
            new_target: self.new_target,
            args: self.args.clone(),
            tries: self.tries.clone(),
            construct: self.construct,
            stop: self.stop,
            gen: self.gen,
        }
    }
}

pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Undefined | Value::Null | Value::Empty => false,
        Value::Bool(b) => *b,
        Value::Num(n) => *n != 0.0 && !n.is_nan(),
        Value::Str(s) => !s.is_empty(),
        Value::Sym(_) | Value::Obj(_) => true,
        Value::BigInt(b) => !b.is_zero(),
    }
}

pub fn js_mod(a: f64, b: f64) -> f64 {
    if b == 0.0 || a.is_infinite() || a.is_nan() || b.is_nan() {
        return f64::NAN;
    }
    if b.is_infinite() {
        return a;
    }
    let r = a % b;
    if r == 0.0 {
        if a.is_sign_negative() {
            -0.0
        } else {
            0.0
        }
    } else {
        r
    }
}

pub fn js_pow(a: f64, b: f64) -> f64 {
    if b.is_nan() {
        return f64::NAN;
    }
    if b == 0.0 {
        return 1.0;
    }
    if (a == 1.0 || a == -1.0) && b.is_infinite() {
        return f64::NAN;
    }
    a.powf(b)
}

/// Builds a string from pieces within the VM's string length limit
/// (`join`, `concat`, `replace`, …). Big pieces are kept by reference
/// until [`StrBuilder::finish`], so a result that would be too long is
/// refused before anything big has been copied, and a result that is one
/// big piece isn't copied at all.
#[derive(Default)]
pub struct StrBuilder {
    parts: Vec<Piece>,
    cur: Vec<u16>,
    len: usize,
}

enum Piece {
    Units(Vec<u16>),
    Str(JsStr),
}

/// Pieces at least this long are kept by reference.
const BIG_PIECE: usize = 1024;

impl StrBuilder {
    pub fn new() -> StrBuilder {
        StrBuilder::default()
    }

    /// Length so far, in code units.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Append `s`, or throw `RangeError: Invalid string length`.
    #[inline]
    pub fn push(&mut self, vm: &mut Vm, s: &JsStr) -> Result<(), Value> {
        self.grow(vm, s.len())?;
        if s.len() >= BIG_PIECE {
            if !self.cur.is_empty() {
                self.parts.push(Piece::Units(std::mem::take(&mut self.cur)));
            }
            self.parts.push(Piece::Str(s.clone()));
        } else {
            self.cur.extend_from_slice(s.units());
        }
        Ok(())
    }

    /// Append a copy of `units`, or throw `RangeError: Invalid string length`.
    #[inline]
    pub fn push_units(&mut self, vm: &mut Vm, units: &[u16]) -> Result<(), Value> {
        self.grow(vm, units.len())?;
        self.cur.extend_from_slice(units);
        Ok(())
    }

    #[inline]
    fn grow(&mut self, vm: &mut Vm, n: usize) -> Result<(), Value> {
        let len = self.len.saturating_add(n);
        if len > vm.max_string_len {
            return vm.throw(ErrKind::Range, "Invalid string length");
        }
        self.len = len;
        Ok(())
    }

    pub fn finish(self) -> JsStr {
        if self.parts.is_empty() {
            return JsStr::from_units(self.cur);
        }
        if let ([Piece::Str(s)], true) = (&self.parts[..], self.cur.is_empty()) {
            return s.clone();
        }
        let mut out = Vec::with_capacity(self.len);
        for p in &self.parts {
            match p {
                Piece::Units(u) => out.extend_from_slice(u),
                Piece::Str(s) => out.extend_from_slice(s.units()),
            }
        }
        out.extend_from_slice(&self.cur);
        JsStr::from_units(out)
    }
}
