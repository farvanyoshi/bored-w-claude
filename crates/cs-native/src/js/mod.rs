//! JavaScript in the native engine: one kelp VM per document.
//!
//! * **Lending.** Native functions only receive `&mut Vm`, so for every
//!   entry into JavaScript (a script, an event, a timer) the tab moves its
//!   [`Page`] into the VM's host state ([`HostState::page`]) and takes it
//!   back afterwards. Natives reach the document, styles and layout
//!   through it; nested entries (listeners run by `el.click()`) share it.
//! * **Wrappers.** Each DOM node gets one JS object (`Kind::Host(NodeRef)`)
//!   whose prototype is picked from the classes `dom.js` registers; the
//!   map from node to wrapper is the identity cache, and wrappers stay
//!   rooted for the page's lifetime so expandos and listeners survive.
//! * **Self-hosted DOM.** `dom.js` defines EventTarget, Node, Element,
//!   Document, events, `window` and friends on top of the primitives in
//!   [`natives`], which it receives as an argument (pages can't reach them).
//! * **Effects outside the page** (navigation, focus, dialogs, new tabs,
//!   console output) are queued as [`Action`]s and applied by the tab once
//!   the VM returns.

pub(crate) mod modules;
mod natives;
mod net;

#[cfg(test)]
pub(crate) use net::set_sync_limit;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cs_api::LogLevel;
use cs_css::{ElementState, MediaContext};
use cs_dom::NodeId;
use cs_font::FontDb;
use cs_net::fetch::Fetcher;
use cs_net::http::Client;
use kelp::{ObjRef, Value, Vm};

use crate::page::Page;

/// How long one task (a script, a listener, a timer callback) may run
/// before it is terminated.
pub const TASK_BUDGET: Duration = Duration::from_secs(3);
/// Frames for `requestAnimationFrame`.
pub const FRAME: Duration = Duration::from_millis(33);
/// Timers fired per pump before yielding to input and rendering.
const MAX_TIMERS_PER_PUMP: usize = 64;

const DOM_JS: &str = include_str!("dom.js");
const NET_JS: &str = include_str!("net.js");

thread_local! {
    static BUDGET: std::cell::Cell<Duration> = const { std::cell::Cell::new(TASK_BUDGET) };
}

fn task_budget() -> Duration {
    BUDGET.with(|b| b.get())
}

/// Shorter task budgets for tests.
#[cfg(test)]
pub(crate) fn set_task_budget(d: Duration) {
    BUDGET.with(|b| b.set(d));
}

/// Facts about the tab that natives need, refreshed on every entry.
pub(crate) struct Env {
    /// Viewport in CSS px and device pixels per CSS px.
    pub vw: f32,
    pub vh: f32,
    pub scale: f32,
    pub fonts: Arc<FontDb>,
    pub fetcher: Rc<Fetcher>,
    pub client: Arc<Client>,
    pub state: ElementState,
    pub media: MediaContext,
    pub focus: Option<NodeId>,
    pub referrer: String,
    pub history_len: usize,
}

/// Something JavaScript asked the tab to do.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Action {
    Navigate {
        url: String,
        replace: bool,
    },
    Reload,
    HistoryGo(i32),
    /// `pushState`/`replaceState`: change the URL without loading.
    PushState {
        url: String,
        replace: bool,
    },
    Focus(Option<NodeId>),
    /// The default action of a click that wasn't prevented (follow a link,
    /// cycle a select), with the click's modifier bits.
    Activate(NodeId, u8),
    Submit {
        form: NodeId,
        submitter: Option<NodeId>,
    },
    Reset(NodeId),
    Alert(String),
    OpenTab(String),
    Close,
    /// A script element inserted by JS with a `src` to fetch.
    LoadScript(NodeId, String),
    /// A module script or import map inserted by JS.
    PrepareScript(NodeId),
}

pub(crate) struct Timer {
    pub id: u32,
    pub due: Instant,
    pub interval: Option<Duration>,
    pub func: ObjRef,
    pub pid: u32,
}

/// The kelp host state (`vm.host.data`).
pub(crate) struct HostState {
    pub page: Option<Page>,
    pub env: Option<Env>,
    pub wrappers: HashMap<NodeId, ObjRef>,
    pub protos: Option<natives::Protos>,
    pub timers: Vec<Timer>,
    pub next_timer: u32,
    pub rafs: Vec<(u32, ObjRef, u32)>,
    pub actions: Vec<Action>,
    /// Scripts that have started (never run twice).
    pub started: HashSet<NodeId>,
    pub current_script: Option<NodeId>,
    /// `performance.now()` origin.
    pub origin: Instant,
    /// Event types somebody listens for (from `addEventListener` and `on*`).
    pub wanted: HashMap<String, usize>,
    pub console: Rc<RefCell<Vec<(LogLevel, String)>>>,
    /// Module scripts, the import map and pending `import()`s.
    pub modules: modules::ModState,
    /// Id of the last request a script started (`fetch`, XHR).
    pub next_fetch: u64,
}

/// Functions exported by `dom.js` that the tab calls.
struct Hooks {
    /// `(target, type, clientX, clientY, button, buttons, mods, detail, related) -> notCanceled`
    mouse: ObjRef,
    /// `(target, type, key, code, mods, repeat) -> notCanceled`
    key: ObjRef,
    /// `(target, type, related) -> notCanceled`
    focus: ObjRef,
    /// `(target, type, bubbles, cancelable) -> notCanceled`; `target`
    /// null means window
    simple: ObjRef,
    /// `(target, dx, dy, clientX, clientY, mods) -> notCanceled`
    wheel: ObjRef,
    /// `(target, data, inputType) -> undefined`
    input: ObjRef,
    /// `(form, submitter) -> notCanceled`
    submit: ObjRef,
    /// `(code) -> value` for `javascript:` URLs
    js_url: ObjRef,
    /// `(hashChanged)` popstate/hashchange after history moves
    popstate: ObjRef,
    /// `(old, new, clientX, clientY, mods)` over/out/enter/leave
    hover: ObjRef,
    /// `()` after each task (writes back dataset additions)
    end_task: ObjRef,
    /// `(id, ok, status, statusText, url, redirected, type, headers, body)`:
    /// a script's request finished
    fetch_done: ObjRef,
}

/// Modifier bits passed to the event hooks.
pub(crate) fn mods_bits(m: &cs_api::Modifiers) -> f64 {
    (m.shift as u8 | (m.ctrl as u8) << 1 | (m.alt as u8) << 2 | (m.meta as u8) << 3) as f64
}

pub(crate) struct Js {
    pub vm: Vm,
    hooks: Hooks,
    /// Console output not yet handed to the tab.
    console: Rc<RefCell<Vec<(LogLevel, String)>>>,
    /// Last time animation frames ran.
    pub last_frame: Instant,
    /// The next timer and whether animation frames are pending (cached
    /// after each task for `next_wakeup`).
    pub next_due: Option<Instant>,
    pub frames_pending: bool,
    /// Module graphs were added (an `import()`, a module script) and need
    /// the tab's `pump_modules`.
    pub modules_pending: bool,
}

// `dom.js` compiled once per thread (the code is shared by every VM).
thread_local! {
    static DOM_CODE: RefCell<Option<Rc<kelp::bytecode::Code>>> = const { RefCell::new(None) };
}

fn dom_code() -> Result<Rc<kelp::bytecode::Code>, String> {
    DOM_CODE.with(|c| {
        if let Some(code) = c.borrow().as_ref() {
            return Ok(code.clone());
        }
        // dom.js is one function expression and net.js one function
        // declaration; wrapped together, dom.js can call `installNet` and
        // nothing becomes a global of the page. The prefix shares dom.js's
        // first line (a comment), so its line numbers stay exact; net.js
        // lines follow after dom.js's.
        let source = format!("(function () {{ const dom = {DOM_JS}\n{NET_JS}\nreturn dom; }})()");
        let prog = kelp::parser::parse(&source)
            .map_err(|e| format!("dom.js:{}:{}: {}", e.line, e.col, e.msg))?;
        let code = kelp::compiler::compile_program(&prog, "dom.js", true)
            .map_err(|e| format!("dom.js:{}: {}", e.line, e.msg))?;
        *c.borrow_mut() = Some(code.clone());
        Ok(code)
    })
}

/// `vm.host.data` as our host state.
pub(crate) fn host(vm: &mut Vm) -> &mut HostState {
    vm.host
        .data
        .as_mut()
        .and_then(|d| d.downcast_mut::<HostState>())
        .expect("cs-native host state")
}

fn level_of(l: &str) -> LogLevel {
    match l {
        "error" => LogLevel::Error,
        "warn" => LogLevel::Warn,
        "debug" => LogLevel::Debug,
        _ => LogLevel::Info,
    }
}

impl Js {
    /// A VM with the DOM installed. Fails only if `dom.js` itself fails,
    /// which the tests rule out.
    pub fn new() -> Result<Js, String> {
        if std::thread::current().name() == Some("main") {
            // the main thread has an 8 MiB stack; keep room for the shell
            kelp::stack::set_limit(4 << 20);
        }
        let mut vm = Vm::new();
        // KELP_GC_STRESS=N collects every N allocations (finds missing roots)
        if let Some(n) = std::env::var("KELP_GC_STRESS")
            .ok()
            .and_then(|v| v.parse().ok())
        {
            vm.heap.set_stress(n);
        }
        let console: Rc<RefCell<Vec<(LogLevel, String)>>> = Rc::new(RefCell::new(Vec::new()));
        let sink = console.clone();
        vm.host.console = Box::new(move |level, text| {
            let mut c = sink.borrow_mut();
            if c.len() < 10_000 {
                c.push((level_of(level), text.to_string()));
            }
        });
        vm.host.data = Some(Box::new(HostState {
            page: None,
            env: None,
            wrappers: HashMap::new(),
            protos: None,
            timers: Vec::new(),
            next_timer: 1,
            rafs: Vec::new(),
            actions: Vec::new(),
            started: HashSet::new(),
            current_script: None,
            origin: Instant::now(),
            wanted: HashMap::new(),
            console: console.clone(),
            modules: modules::ModState::default(),
            next_fetch: 0,
        }));
        let n = natives::install(&mut vm);
        // only a Rust local holds the primitives while dom.js runs: root them
        vm.persist(Value::Obj(n));
        let init = vm.run_code(dom_code()?).map_err(|e| vm.error_text(&e))?;
        let g = Value::Obj(vm.global);
        let hooks = vm
            .call(&init, Value::Undefined, &[Value::Obj(n), g])
            .map_err(|e| vm.error_text(&e))?;
        let mut get = |name: &str| -> Result<ObjRef, String> {
            match vm.get_str(&hooks, name) {
                Ok(Value::Obj(o)) => {
                    vm.persist(Value::Obj(o));
                    Ok(o)
                }
                _ => Err(format!("dom.js: missing hook {name}")),
            }
        };
        let meta_hook = get("importMeta")?;
        let hooks = Hooks {
            mouse: get("mouse")?,
            key: get("key")?,
            focus: get("focus")?,
            simple: get("simple")?,
            wheel: get("wheel")?,
            input: get("input")?,
            submit: get("submit")?,
            js_url: get("jsUrl")?,
            popstate: get("popstate")?,
            hover: get("hover")?,
            end_task: get("endTask")?,
            fetch_done: get("fetchDone")?,
        };
        // modules: the tab fetches, kelp links and evaluates
        host(&mut vm).modules.meta_hook = Some(meta_hook);
        vm.host.dynamic_import = Some(modules::dynamic_import_hook);
        vm.host.import_meta = Some(modules::import_meta_hook);
        vm.run_jobs();
        Ok(Js {
            vm,
            hooks,
            console,
            last_frame: Instant::now(),
            next_due: None,
            frames_pending: false,
            modules_pending: false,
        })
    }

    /// Recompute the cached schedule (after a task).
    pub fn refresh_schedule(&mut self) {
        let st = host(&mut self.vm);
        self.next_due = st.timers.iter().map(|t| t.due).min();
        self.frames_pending = !st.rafs.is_empty();
        self.modules_pending = st.modules.is_dirty();
    }

    /// Lend `page` (and the tab facts) to the VM.
    pub fn lend(&mut self, page: Page, env: Env) {
        let st = host(&mut self.vm);
        st.page = Some(page);
        st.env = Some(env);
    }

    /// Take the page back, with the queued actions.
    pub fn reclaim(&mut self) -> (Option<Page>, Vec<Action>) {
        let st = host(&mut self.vm);
        st.env = None;
        (st.page.take(), std::mem::take(&mut st.actions))
    }

    pub fn take_console(&mut self) -> Vec<(LogLevel, String)> {
        std::mem::take(&mut *self.console.borrow_mut())
    }

    fn log(&mut self, level: LogLevel, msg: String) {
        self.console.borrow_mut().push((level, msg));
    }

    fn start_task(&mut self) {
        self.vm.deadline = Some(Instant::now() + task_budget());
        self.vm.terminating = false;
    }

    /// Report an uncaught error (or a timeout) from a task.
    fn report(&mut self, e: &Value, what: &str) {
        if self.vm.terminating {
            self.vm.terminating = false;
            self.log(
                LogLevel::Error,
                format!(
                    "{what} was stopped after {:.1} s: it ran too long",
                    task_budget().as_secs_f64()
                ),
            );
            return;
        }
        let text = self.vm.error_text(e);
        self.log(LogLevel::Error, format!("Uncaught {text}"));
    }

    /// Run microtasks (promise jobs) after a task.
    // TODO(handoff) step D: after run_jobs, report vm.unhandled rejections
    // ("Uncaught (in promise) …") and deliver MutationObserver records.
    fn end_task(&mut self) {
        self.vm.run_jobs();
        let f = Value::Obj(self.hooks.end_task);
        let _ = self.vm.call(&f, Value::Undefined, &[]);
        if self.vm.terminating {
            self.vm.terminating = false;
            self.log(
                LogLevel::Error,
                "promise jobs were stopped: they ran too long".into(),
            );
        }
        self.vm.deadline = None;
    }

    /// Run a classic script (`file` names it in error messages).
    pub fn run_script(&mut self, src: &str, file: &str, node: Option<NodeId>) {
        self.start_task();
        host(&mut self.vm).current_script = node;
        let r = self.vm.eval_script(src, file, false);
        host(&mut self.vm).current_script = None;
        if let Err(e) = r {
            self.report(&e, &format!("script {file}"));
        }
        self.end_task();
    }

    /// Evaluate console input; returns the inspected value or the error.
    pub fn eval_repl(&mut self, code: &str) -> Result<String, String> {
        self.start_task();
        let r = self.vm.eval_script(code, "console", true);
        let out = match r {
            Ok(v) => Ok(self.vm.inspect(&v, 0)),
            Err(e) => {
                if self.vm.terminating {
                    self.vm.terminating = false;
                    Err("stopped: it ran too long".into())
                } else {
                    Err(self.vm.error_text(&e))
                }
            }
        };
        self.end_task();
        out
    }

    /// Run a `javascript:` URL.
    pub fn run_js_url(&mut self, code: &str) {
        let f = Value::Obj(self.hooks.js_url);
        self.call_hook(f, &[Value::str(code)], "javascript: URL");
    }

    fn call_hook(&mut self, f: Value, args: &[Value], what: &str) -> Option<Value> {
        self.start_task();
        let r = self.vm.call(&f, Value::Undefined, args);
        let out = match r {
            Ok(v) => Some(v),
            Err(e) => {
                self.report(&e, what);
                None
            }
        };
        self.end_task();
        out
    }

    fn node(&mut self, n: Option<NodeId>) -> Value {
        match n {
            Some(n) => natives::wrap(&mut self.vm, n),
            None => Value::Null,
        }
    }

    /// Does any listener or handler care about events of `ty`?
    pub fn wants(&mut self, ty: &str) -> bool {
        host(&mut self.vm).wanted.get(ty).copied().unwrap_or(0) > 0
    }

    /// Dispatch a mouse event; returns false when it was canceled.
    #[allow(clippy::too_many_arguments)]
    pub fn mouse(
        &mut self,
        target: NodeId,
        ty: &str,
        x: f32,
        y: f32,
        button: i32,
        buttons: i32,
        mods: f64,
        detail: i32,
        related: Option<NodeId>,
    ) -> bool {
        let t = self.node(Some(target));
        let r = self.node(related);
        let args = [
            t,
            Value::str(ty),
            Value::Num(x as f64),
            Value::Num(y as f64),
            Value::Num(button as f64),
            Value::Num(buttons as f64),
            Value::Num(mods),
            Value::Num(detail as f64),
            r,
        ];
        let f = Value::Obj(self.hooks.mouse);
        !matches!(self.call_hook(f, &args, ty), Some(Value::Bool(false)))
    }

    pub fn wheel(&mut self, target: NodeId, dx: f64, dy: f64, x: f32, y: f32, mods: f64) -> bool {
        let t = self.node(Some(target));
        let args = [
            t,
            Value::Num(dx),
            Value::Num(dy),
            Value::Num(x as f64),
            Value::Num(y as f64),
            Value::Num(mods),
        ];
        let f = Value::Obj(self.hooks.wheel);
        !matches!(self.call_hook(f, &args, "wheel"), Some(Value::Bool(false)))
    }

    pub fn key(
        &mut self,
        target: Option<NodeId>,
        ty: &str,
        key: &str,
        code: &str,
        mods: f64,
    ) -> bool {
        let t = self.node(target);
        let args = [
            t,
            Value::str(ty),
            Value::str(key),
            Value::str(code),
            Value::Num(mods),
            Value::Bool(false),
        ];
        let f = Value::Obj(self.hooks.key);
        !matches!(self.call_hook(f, &args, ty), Some(Value::Bool(false)))
    }

    /// The pointer moved from `old` to `new`: out/leave and over/enter.
    pub fn hover(&mut self, old: Option<NodeId>, new: Option<NodeId>, x: f32, y: f32, mods: f64) {
        let o = self.node(old);
        let n = self.node(new);
        let f = Value::Obj(self.hooks.hover);
        self.call_hook(
            f,
            &[
                o,
                n,
                Value::Num(x as f64),
                Value::Num(y as f64),
                Value::Num(mods),
            ],
            "mouseover",
        );
    }

    pub fn focus_event(&mut self, target: NodeId, ty: &str, related: Option<NodeId>) {
        let t = self.node(Some(target));
        let r = self.node(related);
        let f = Value::Obj(self.hooks.focus);
        self.call_hook(f, &[t, Value::str(ty), r], ty);
    }

    /// A plain event on a node (or window when `target` is None).
    pub fn simple(
        &mut self,
        target: Option<NodeId>,
        ty: &str,
        bubbles: bool,
        cancelable: bool,
    ) -> bool {
        let t = self.node(target);
        let f = Value::Obj(self.hooks.simple);
        !matches!(
            self.call_hook(
                f,
                &[
                    t,
                    Value::str(ty),
                    Value::Bool(bubbles),
                    Value::Bool(cancelable)
                ],
                ty
            ),
            Some(Value::Bool(false))
        )
    }

    pub fn input(&mut self, target: NodeId, data: Option<&str>, input_type: &str) {
        let t = self.node(Some(target));
        let d = data.map(Value::str).unwrap_or(Value::Null);
        let f = Value::Obj(self.hooks.input);
        self.call_hook(f, &[t, d, Value::str(input_type)], "input");
    }

    /// The `submit` event; false when a listener prevented submission.
    pub fn submit(&mut self, form: NodeId, submitter: Option<NodeId>) -> bool {
        let t = self.node(Some(form));
        let s = self.node(submitter);
        let f = Value::Obj(self.hooks.submit);
        !matches!(
            self.call_hook(f, &[t, s], "submit"),
            Some(Value::Bool(false))
        )
    }

    pub fn popstate(&mut self, hash_changed: bool) {
        let f = Value::Obj(self.hooks.popstate);
        self.call_hook(f, &[Value::Bool(hash_changed)], "popstate");
    }

    /// Fire due timers (a few at a time, so a busy page can't starve input).
    pub fn fire_timers(&mut self, now: Instant) -> usize {
        let mut fired = 0;
        while fired < MAX_TIMERS_PER_PUMP {
            let st = host(&mut self.vm);
            let Some(i) = st
                .timers
                .iter()
                .enumerate()
                .filter(|(_, t)| t.due <= now)
                .min_by_key(|(_, t)| (t.due, t.id))
                .map(|(i, _)| i)
            else {
                break;
            };
            let (func, once) = match st.timers[i].interval {
                Some(iv) => {
                    let t = &mut st.timers[i];
                    t.due = now.max(t.due) + iv;
                    (t.func, None)
                }
                None => {
                    // keep it rooted until it has run
                    let t = st.timers.remove(i);
                    (t.func, Some(t.pid))
                }
            };
            fired += 1;
            self.call_hook(Value::Obj(func), &[], "timer");
            if let Some(pid) = once {
                natives::release(&mut self.vm, pid);
            }
        }
        fired
    }

    /// Run `requestAnimationFrame` callbacks.
    pub fn run_frames(&mut self) {
        self.last_frame = Instant::now();
        let cbs = std::mem::take(&mut host(&mut self.vm).rafs);
        let now = host(&mut self.vm).origin.elapsed().as_secs_f64() * 1000.0;
        for (_, f, pid) in cbs {
            self.call_hook(Value::Obj(f), &[Value::Num(now)], "animation frame");
            natives::release(&mut self.vm, pid);
        }
    }

    pub fn mark_started(&mut self, n: NodeId) -> bool {
        host(&mut self.vm).started.insert(n)
    }
}
