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

mod asking;
pub(crate) mod canvas;
pub(crate) mod clone;
mod custom;
mod forms;
mod frames;
pub(crate) mod geometry;
mod idb;
mod innertext;
mod lists;
mod media;
mod messaging;
pub(crate) mod modules;
mod motion;
mod natives;
pub(crate) mod net;
mod ranges;
mod requests;
mod shadow;
mod sockets;
mod store;
mod svg_dom;
pub(crate) mod worker;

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
/// No further timer starts once those of this turn took this long.
const TIMERS_PER_PUMP: Duration = Duration::from_millis(16);
/// Promise jobs that start later than this wait until input was handled.
const JOBS_PER_TURN: Duration = Duration::from_millis(100);
/// Promise jobs that lead to each other may take this many task budgets.
const JOBS_BUDGETS: u32 = 5;

const DOM_JS: &str = include_str!("dom.js");
const NET_JS: &str = include_str!("net.js");
const CANVAS_JS: &str = include_str!("canvas.js");
const MEDIA_JS: &str = include_str!("media.js");
const MEDIA_SOURCE_JS: &str = include_str!("media-source.js");
const RECORD_JS: &str = include_str!("record.js");
const STREAMS_JS: &str = include_str!("streams.js");
const FRAMES_JS: &str = include_str!("frames.js");
const ASKING_JS: &str = include_str!("asking.js");
const CRYPTO_JS: &str = include_str!("crypto.js");
const RANGE_JS: &str = include_str!("range.js");
const EDIT_JS: &str = include_str!("edit.js");
const ANIMATE_JS: &str = include_str!("animate.js");
const IDB_JS: &str = include_str!("idb.js");
const MESSAGING_JS: &str = include_str!("messaging.js");
const WEBSOCKET_JS: &str = include_str!("websocket.js");
const EVENTSOURCE_JS: &str = include_str!("eventsource.js");
const WORKER_JS: &str = include_str!("worker.js");
const SHADOW_JS: &str = include_str!("shadow.js");

thread_local! {
    static BUDGET: std::cell::Cell<Duration> = const { std::cell::Cell::new(TASK_BUDGET) };
}

/// The message for a task that was terminated with `error`: also where it
/// was, innermost function first.
fn stopped(what: &str, error: &str) -> String {
    if error.contains("Out of memory") {
        return format!("{what} was stopped: {}", cs_mem::OOM);
    }
    let took = task_budget().as_secs_f64();
    let at = error.split_once('\n').map_or("", |(_, at)| at);
    let at = at.lines().take(12).map(|l| format!("\n{l}"));
    let at: String = at.collect();
    format!("{what} was stopped after {took:.1} s: it ran too long{at}")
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
    /// The windows of the tab, which one this page is in, and whether it
    /// has the keyboard.
    pub tree: Rc<RefCell<crate::frame::Tree>>,
    pub win: crate::frame::WinId,
    pub has_focus: bool,
    pub asking: Rc<crate::tab::Asking>,
    /// `localStorage` of every site (shared by the tabs), this tab's
    /// `sessionStorage` by origin, and the tab's id for storage events.
    pub storage: Arc<std::sync::Mutex<crate::storage::Store>>,
    pub session: Rc<RefCell<HashMap<String, crate::storage::Area>>>,
    pub tab_id: u64,
    /// Wakes the engine (another tab may have something to do).
    pub waker: cs_api::Waker,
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
    /// Tell the user what is wrong with a control.
    Invalid(NodeId),
    /// The default action of a click that wasn't prevented (follow a link,
    /// open a picker), with the click's modifier bits.
    Activate(NodeId, u8),
    Submit {
        form: NodeId,
        submitter: Option<NodeId>,
    },
    Alert(String),
    /// Put text on the clipboard.
    Copy(String),
    /// Ask the user for it; the answer goes to the hook.
    Permission(cs_api::Permission),
    Notify {
        title: String,
        body: String,
    },
    /// The page wants a camera or a microphone.
    NoDevices,
    OpenTab(String),
    /// Navigate another window of the tab.
    Window {
        win: crate::frame::WinId,
        url: String,
        replace: bool,
    },
    Close,
    /// A script element inserted by JS with a `src` to fetch.
    LoadScript(NodeId, String),
    /// A module script or import map inserted by JS.
    PrepareScript(NodeId),
}

/// What a mutating primitive did, for MutationObserver (recorded only
/// inside watched subtrees; `dom.js` turns these into MutationRecords).
pub(crate) enum RawMutation {
    ChildList {
        target: NodeId,
        added: Vec<NodeId>,
        removed: Vec<NodeId>,
        prev: Option<NodeId>,
        next: Option<NodeId>,
    },
    Attributes {
        target: NodeId,
        name: String,
        old: Option<String>,
    },
    CharacterData {
        target: NodeId,
        old: String,
    },
}

/// Mutations kept for one delivery; a page that makes more loses the rest.
pub(crate) const MAX_MUTATIONS: usize = 100_000;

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
    /// The requests scripts started (`fetch`, XHR).
    pub requests: requests::Requests,
    pub client: Arc<Client>,
    /// Message ports, and what dom.js adds to the clone algorithm.
    pub messaging: messaging::Messaging,
    pub sockets: sockets::Sockets,
    pub workers: worker::Workers,
    /// In a worker: what it needs to talk to its owner.
    pub own: Option<worker::Own>,
    pub clone_hooks: Option<clone::Hooks>,
    /// `blob:` URLs made here, revoked when the page ends.
    pub blob_urls: HashSet<String>,
    /// Nodes MutationObservers watch (with how many registrations), and
    /// what happened in or under them since the last delivery. Each record
    /// comes with the watched nodes it concerned when it happened: its
    /// target and the target's ancestors at that moment.
    pub observed: HashMap<NodeId, usize>,
    pub mutations: Vec<(Vec<NodeId>, RawMutation)>,
    pub mutations_lost: bool,
    /// shadow.js's function that fires `slotchange`, and whether a
    /// microtask to call it is queued.
    pub slot_hook: Option<ObjRef>,
    pub slots_queued: bool,
    /// dom.js's `deliverMutations`, and whether a microtask to call it is
    /// queued: the first record of a batch queues one, as the DOM standard
    /// does, so observers hear before later promise jobs run.
    pub deliver_mutations: Option<ObjRef>,
    pub mutations_queued: bool,
    pub custom: custom::CustomElements,
    /// Boxes measured for IntersectionObserver and ResizeObserver.
    pub geometry: geometry::Geometry,
    /// The named properties of `window`, rebuilt when the document changes.
    pub window_names: natives::WindowNames,
    /// This page's open IndexedDB transactions.
    pub idb_txns: Vec<u64>,
}

impl Drop for HostState {
    fn drop(&mut self) {
        for url in &self.blob_urls {
            self.client.blobs.remove(url);
        }
        if let Some(env) = &self.env {
            let mut s = env.storage.lock().unwrap_or_else(|e| e.into_inner());
            for &t in &self.idb_txns {
                s.idb.abort(t);
            }
        }
    }
}

/// Functions exported by `dom.js` that the tab calls.
struct Hooks {
    /// `(target, type, clientX, clientY, button, buttons, mods, detail, related) -> notCanceled`
    mouse: ObjRef,
    /// `(target, type, key, code, mods, repeat) -> notCanceled`
    key: ObjRef,
    /// `(target, type, related) -> notCanceled`
    focus: ObjRef,
    /// `(element, type)`
    media: ObjRef,
    /// `(element, type, name, seconds, pseudo)`: an animation or a
    /// transition started or ended
    motion: ObjRef,
    /// `(id)`: an `element.animate()` animation reached its end
    animation_done: ObjRef,
    /// `(target, type, bubbles, cancelable) -> notCanceled`; `target`
    /// null means window
    simple: ObjRef,
    /// `(target, dx, dy, clientX, clientY, mods) -> notCanceled`
    wheel: ObjRef,
    /// `(target, data, inputType, before) -> notCanceled`
    input: ObjRef,
    /// `(target, type, data) -> done` a change to editable content: with
    /// its `beforeinput` and `input`
    edit: ObjRef,
    /// `(target, type, text) -> text | null` a `copy`, `cut` or `paste`
    /// event; null unless a listener canceled it
    clipboard: ObjRef,
    /// `(form, submitter) -> notCanceled`
    submit: ObjRef,
    /// `(form, submitter) -> [[name, value], …]`, after `formdata`
    form_data: ObjRef,
    /// `(code) -> value` for `javascript:` URLs
    js_url: ObjRef,
    /// `(hashChanged)` popstate/hashchange after history moves
    popstate: ObjRef,
    /// `()` settles `document.fonts.ready`
    fonts_ready: ObjRef,
    /// `(old, new, clientX, clientY, mods)` over/out/enter/leave
    hover: ObjRef,
    /// `(id, ok, status, statusText, url, redirected, type, headers, body)`:
    /// a script's request finished
    fetch_done: ObjRef,
    /// `(id, kind, data)`: more of the body of a script's request
    fetch_body: ObjRef,
    /// `(port id, data, ports)`: a message arrived
    message: ObjRef,
    /// `(socket id, kind, …)`: news about a WebSocket
    socket: ObjRef,
    /// `(worker id, …)`: news about a worker of this page
    worker: ObjRef,
    /// `(port, name, isModule, secure)` make this global a worker's, then
    /// `()` let messages in
    enter_worker: ObjRef,
    /// `(error)`: nobody caught it
    report_error: ObjRef,
    /// `()` hand recorded mutations to MutationObservers
    deliver_mutations: ObjRef,
    /// `(depth) -> depth`: queue ResizeObserver entries for targets deeper
    /// than `depth`; the shallowest depth queued, -1 for none, -2 when
    /// only shallower ones changed
    gather_resizes: ObjRef,
    /// `()` queue IntersectionObserver entries
    gather_intersections: ObjRef,
    /// `() -> more`: call one observer that has entries
    notify_observer: ObjRef,
    /// `()` the ResizeObserver loop was cut short
    resize_loop_error: ObjRef,
    /// `(key, oldValue, newValue, url)` another tab changed localStorage
    storage_event: ObjRef,
    /// `(from, origin, data, ports)`: `postMessage` to this page
    window_message: ObjRef,
    /// `()` the viewport changed: `change` on media query lists
    media_changed: ObjRef,
    /// `(name, allowed)` the user answered `askPermission`
    permission_answered: ObjRef,
    /// `()` the user's decisions changed
    permissions_changed: ObjRef,
    /// `(promise, reason) -> handled` a rejection nobody handles
    unhandled_rejection: ObjRef,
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
    /// Promise jobs are left for the next turn ([`Js::resume_jobs`]).
    pub jobs_left: bool,
    /// How long promise jobs have run without coming to an end.
    jobs_took: Duration,
    pub frames_pending: bool,
    /// Module graphs were added (an `import()`, a module script) and need
    /// the tab's `pump_modules`.
    pub modules_pending: bool,
    /// Tasks may take as long as they like (in a worker).
    pub endless: bool,
    /// The page defined custom elements (the parser's must be upgraded).
    pub custom_elements: bool,
    /// When IntersectionObservers and ResizeObservers are due.
    pub observers: geometry::Schedule,
}

// `dom.js` compiled once per thread (the code is shared by every VM).
type CodeCell = RefCell<Option<Rc<kelp::bytecode::Code>>>;

thread_local! {
    static DOM_CODE: CodeCell = const { RefCell::new(None) };
    static EDIT_CODE: CodeCell = const { RefCell::new(None) };
    static ANIMATE_CODE: CodeCell = const { RefCell::new(None) };
}

fn compiled(source: &str, name: &str) -> Result<Rc<kelp::bytecode::Code>, String> {
    let prog = kelp::parser::parse(source)
        .map_err(|e| format!("{name}:{}:{}: {}", e.line, e.col, e.msg))?;
    kelp::compiler::compile_program(&prog, name, true)
        .map_err(|e| format!("{name}:{}: {}", e.line, e.msg))
}

/// `installEdit` of edit.js. Apart from dom.js, as few pages edit rich text
/// and compiling it takes memory.
fn edit_code() -> Result<Rc<kelp::bytecode::Code>, String> {
    EDIT_CODE.with(|c| {
        if let Some(code) = c.borrow().as_ref() {
            return Ok(code.clone());
        }
        let source = format!("(function () {{ {EDIT_JS}\nreturn installEdit; }})()");
        let code = compiled(&source, "edit.js")?;
        *c.borrow_mut() = Some(code.clone());
        Ok(code)
    })
}

/// `installAnimations` of animate.js, apart from dom.js like edit.js.
fn animate_code() -> Result<Rc<kelp::bytecode::Code>, String> {
    ANIMATE_CODE.with(|c| {
        if let Some(code) = c.borrow().as_ref() {
            return Ok(code.clone());
        }
        let source = format!("(function () {{ {ANIMATE_JS}\nreturn installAnimations; }})()");
        let code = compiled(&source, "animate.js")?;
        *c.borrow_mut() = Some(code.clone());
        Ok(code)
    })
}

fn dom_code() -> Result<Rc<kelp::bytecode::Code>, String> {
    DOM_CODE.with(|c| {
        if let Some(code) = c.borrow().as_ref() {
            return Ok(code.clone());
        }
        // dom.js is one function expression and the other files are one
        // function declaration each; wrapped together, dom.js can call them
        // and nothing becomes a global of the page. The prefix shares
        // dom.js's first line (a comment), so its line numbers stay exact;
        // the lines of the others follow after dom.js's.
        let source = format!(
            "(function () {{ const dom = {DOM_JS}\n{NET_JS}\n{CANVAS_JS}\n{MEDIA_JS}\n{MEDIA_SOURCE_JS}\n{RECORD_JS}\n{STREAMS_JS}\n{CRYPTO_JS}\n{IDB_JS}\n{FRAMES_JS}\n{ASKING_JS}\n{RANGE_JS}\n{MESSAGING_JS}\n{WEBSOCKET_JS}\n{EVENTSOURCE_JS}\n{WORKER_JS}\n{SHADOW_JS}\nreturn dom; }})()"
        );
        let code = compiled(&source, "dom.js")?;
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
    pub fn new(client: Arc<Client>, waker: cs_api::Waker) -> Result<Js, String> {
        if std::thread::current().name() == Some("main") {
            // the main thread has an 8 MiB stack; keep room for the shell
            kelp::stack::set_limit(4 << 20);
        }
        let mut vm = Vm::new();
        vm.over_memory = Some(cs_mem::over_budget);
        vm.would_exceed = Some(cs_mem::would_exceed);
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
            idb_txns: Vec::new(),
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
            requests: requests::Requests::new(client.clone(), waker.clone()),
            messaging: messaging::Messaging::new(waker.clone()),
            sockets: sockets::Sockets::new(client.clone(), waker.clone()),
            workers: worker::Workers::new(waker),
            own: None,
            clone_hooks: None,
            client,
            blob_urls: HashSet::new(),
            observed: HashMap::new(),
            mutations: Vec::new(),
            mutations_lost: false,
            slot_hook: None,
            slots_queued: false,
            deliver_mutations: None,
            mutations_queued: false,
            custom: Default::default(),
            geometry: Default::default(),
            window_names: Default::default(),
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
            media: get("media")?,
            motion: get("motion")?,
            animation_done: get("animationDone")?,
            wheel: get("wheel")?,
            input: get("input")?,
            edit: get("edit")?,
            clipboard: get("clipboard")?,
            submit: get("submit")?,
            form_data: get("formData")?,
            js_url: get("jsUrl")?,
            popstate: get("popstate")?,
            fonts_ready: get("fontsReady")?,
            hover: get("hover")?,
            fetch_done: get("fetchDone")?,
            fetch_body: get("fetchBody")?,
            message: get("message")?,
            socket: get("socket")?,
            worker: get("worker")?,
            enter_worker: get("enterWorker")?,
            report_error: get("reportError")?,
            deliver_mutations: get("deliverMutations")?,
            gather_resizes: get("gatherResizes")?,
            gather_intersections: get("gatherIntersections")?,
            notify_observer: get("notifyObserver")?,
            resize_loop_error: get("resizeLoopError")?,
            storage_event: get("storageEvent")?,
            window_message: get("windowMessage")?,
            media_changed: get("mediaChanged")?,
            permission_answered: get("permissionAnswered")?,
            permissions_changed: get("permissionsChanged")?,
            unhandled_rejection: get("unhandledRejection")?,
        };
        // modules: the tab fetches, kelp links and evaluates
        host(&mut vm).modules.meta_hook = Some(meta_hook);
        host(&mut vm).deliver_mutations = Some(hooks.deliver_mutations);
        vm.host.dynamic_import = Some(modules::dynamic_import_hook);
        vm.host.import_meta = Some(modules::import_meta_hook);
        vm.run_jobs();
        Ok(Js {
            vm,
            hooks,
            console,
            last_frame: Instant::now(),
            next_due: None,
            jobs_left: false,
            jobs_took: Duration::ZERO,
            frames_pending: false,
            modules_pending: false,
            endless: false,
            custom_elements: false,
            observers: Default::default(),
        })
    }

    /// Recompute the cached schedule (after a task).
    pub fn refresh_schedule(&mut self) {
        let st = host(&mut self.vm);
        self.next_due = st.timers.iter().map(|t| t.due).min();
        self.frames_pending = !st.rafs.is_empty();
        self.modules_pending = st.modules.is_dirty();
        self.custom_elements = st.custom.active();
        (self.observers.active, self.observers.dirty) = st.geometry.wanted();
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
        self.vm.deadline = (!self.endless).then(|| Instant::now() + task_budget());
        self.vm.terminating = false;
    }

    /// Report an uncaught error (or a timeout) from a task.
    fn report(&mut self, e: &Value, what: &str) {
        if self.vm.terminating {
            self.vm.terminating = false;
            let e = self.vm.error_text(e);
            self.log(LogLevel::Error, stopped(what, &e));
            return;
        }
        self.uncaught(e);
    }

    /// Nobody caught `e`: scripts hear of it (`window.onerror`), and the
    /// console unless they prevent it.
    fn uncaught(&mut self, e: &Value) {
        // (only a Rust local holds it while the handlers run)
        let pin = self.vm.persist(e.clone());
        let f = Value::Obj(self.hooks.report_error);
        let r = self.vm.call(&f, Value::Undefined, std::slice::from_ref(e));
        if r.is_err() {
            let text = self.vm.error_text(e);
            self.log(LogLevel::Error, format!("Uncaught {text}"));
        }
        self.vm.unpersist(pin);
    }

    /// Finish a task: microtasks (promise jobs), MutationObserver
    /// callbacks, and rejections that nobody handled. When the promise
    /// jobs take long, the rest wait for [`Js::resume_jobs`].
    fn end_task(&mut self) {
        let mut done = self.run_jobs();
        // observers may change the document again and queue microtasks
        for _ in 0..16 {
            if !done || host(&mut self.vm).mutations.is_empty() {
                break;
            }
            let f = Value::Obj(self.hooks.deliver_mutations);
            let _ = self.vm.call(&f, Value::Undefined, &[]);
            done = self.run_jobs();
        }
        if done {
            host(&mut self.vm).mutations.clear();
            host(&mut self.vm).custom.reset();
            self.report_rejections();
            self.jobs_took = Duration::ZERO;
        }
        self.jobs_left = !done;
        if self.vm.terminating {
            // an observer or a rejection handler
            self.vm.terminating = false;
            self.log(LogLevel::Error, stopped("a callback", ""));
        }
        self.vm.deadline = None;
    }

    /// Run promise jobs, each with a task's budget, for one turn. False
    /// when some are left for the next one.
    fn run_jobs(&mut self) -> bool {
        let start = Instant::now();
        let limit = (start + JOBS_PER_TURN, task_budget());
        while !self.vm.jobs.is_empty() && Instant::now() <= limit.0 {
            self.vm.run_jobs_until(Some(limit));
            if self.vm.terminating {
                self.vm.terminating = false;
                let e = self.vm.stopped_job.take().unwrap_or_default();
                self.log(LogLevel::Error, stopped("promise job", &e));
            }
        }
        self.jobs_took += start.elapsed();
        if !self.vm.jobs.is_empty() && self.jobs_took > task_budget() * JOBS_BUDGETS {
            self.vm.jobs.clear();
            let msg = "promise jobs were stopped: they kept adding more";
            self.log(LogLevel::Error, msg.into());
        }
        // what comes after them has a budget of its own
        self.vm.deadline = Some(Instant::now() + task_budget());
        self.vm.jobs.is_empty()
    }

    /// Go on with the promise jobs a task left.
    pub fn resume_jobs(&mut self) {
        self.start_task();
        self.end_task();
    }

    /// Promises rejected in this task that still have no handler: fire
    /// `unhandledrejection` and, unless a listener prevents it, log them.
    fn report_rejections(&mut self) {
        for _ in 0..4 {
            let list = std::mem::take(&mut self.vm.unhandled);
            if list.is_empty() {
                break;
            }
            // off the VM's own list, they are only ours now: keep them alive
            let pins: Vec<u32> = list
                .iter()
                .map(|&p| self.vm.persist(Value::Obj(p)))
                .collect();
            for &p in list.iter().take(100) {
                let Some(Err(reason)) = self.vm.promise_result(p) else {
                    continue;
                };
                // a module script that failed is an ordinary uncaught error
                if host(&mut self.vm).modules.is_evaluation(p) {
                    self.uncaught(&reason);
                    continue;
                }
                let f = Value::Obj(self.hooks.unhandled_rejection);
                let handled = self
                    .vm
                    .call(&f, Value::Undefined, &[Value::Obj(p), reason.clone()]);
                if !matches!(handled, Ok(Value::Bool(true))) {
                    let text = self.vm.error_text(&reason);
                    self.log(LogLevel::Error, format!("Uncaught (in promise) {text}"));
                }
            }
            for pin in pins {
                self.vm.unpersist(pin);
            }
            self.vm.run_jobs();
        }
        modules::forget_settled(&mut self.vm);
    }

    /// Another tab changed this site's `localStorage`.
    pub fn storage_event(&mut self, c: &crate::storage::Change) {
        let opt = |v: &Option<String>| v.as_deref().map(Value::str).unwrap_or(Value::Null);
        let args = [opt(&c.key), opt(&c.old), opt(&c.new), Value::str(&c.url)];
        let f = Value::Obj(self.hooks.storage_event);
        self.call_hook(f, &args, "storage");
    }

    /// The viewport or zoom changed: media queries may answer differently.
    pub fn media_changed(&mut self) {
        let f = Value::Obj(self.hooks.media_changed);
        self.call_hook(f, &[], "change");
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
                    let oom = self.vm.error_text(&e).contains("Out of memory");
                    Err(if oom {
                        format!("stopped: {}", cs_mem::OOM)
                    } else {
                        "stopped: it ran too long".into()
                    })
                } else {
                    Err(self.vm.error_text(&e))
                }
            }
        };
        self.end_task();
        out
    }

    /// From now on `eval` and its like throw an error that says `why`.
    pub fn forbid_eval(&mut self, why: Option<String>) {
        self.vm.no_eval = why;
    }

    /// Run a `javascript:` URL.
    pub fn run_js_url(&mut self, code: &str) {
        let f = Value::Obj(self.hooks.js_url);
        // (that the page may run it was decided before)
        let no_eval = self.vm.no_eval.take();
        self.call_hook(f, &[Value::str(code)], "javascript: URL");
        self.vm.no_eval = no_eval;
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

    /// A CSS animation or transition on `n` started, repeated or ended.
    pub fn motion_event(&mut self, n: NodeId, ty: &str, name: &str, seconds: f64, pseudo: &str) {
        let t = self.node(Some(n));
        let f = Value::Obj(self.hooks.motion);
        let args = [
            t,
            Value::str(ty),
            Value::str(name),
            Value::Num(seconds),
            Value::str(pseudo),
        ];
        self.call_hook(f, &args, ty);
    }

    /// The `element.animate()` animation `id` reached its end.
    pub fn animation_finished(&mut self, id: u32) {
        let f = Value::Obj(self.hooks.animation_done);
        self.call_hook(f, &[Value::Num(id as f64)], "finish");
    }

    /// Something happened to a media element: an event for its listeners,
    /// or for `media.js` alone if the name starts with a NUL.
    pub fn media_event(&mut self, n: NodeId, ty: &str) {
        let t = self.node(Some(n));
        let f = Value::Obj(self.hooks.media);
        self.call_hook(f, &[t, Value::str(ty)], ty);
    }

    pub fn input(&mut self, target: NodeId, data: Option<&str>, input_type: &str) {
        let t = self.node(Some(target));
        let d = data.map(Value::str).unwrap_or(Value::Null);
        let f = Value::Obj(self.hooks.input);
        self.call_hook(f, &[t, d, Value::str(input_type)], "input");
    }

    /// The `beforeinput` event of a text field; false when canceled.
    pub fn before_input(&mut self, target: NodeId, data: Option<&str>, input_type: &str) -> bool {
        let t = self.node(Some(target));
        let d = data.map(Value::str).unwrap_or(Value::Null);
        let f = Value::Obj(self.hooks.input);
        let args = [t, d, Value::str(input_type), Value::Bool(true)];
        !matches!(
            self.call_hook(f, &args, "beforeinput"),
            Some(Value::Bool(false))
        )
    }

    /// Change editable content as the user asked; false when a listener
    /// prevented it.
    pub fn edit(&mut self, target: NodeId, input_type: &str, data: Option<&str>) -> bool {
        let t = self.node(Some(target));
        let d = data.map(Value::str).unwrap_or(Value::Null);
        let f = Value::Obj(self.hooks.edit);
        !matches!(
            self.call_hook(f, &[t, Value::str(input_type), d], "input"),
            Some(Value::Bool(false))
        )
    }

    /// The `copy`, `cut` or `paste` event `ty` on `target` with `text`. None
    /// when no listener canceled it; else the text a listener put there.
    pub fn clipboard(&mut self, target: Option<NodeId>, ty: &str, text: &str) -> Option<String> {
        let t = self.node(target);
        let f = Value::Obj(self.hooks.clipboard);
        match self.call_hook(f, &[t, Value::str(ty), Value::str(text)], ty) {
            Some(Value::Str(s)) => Some(s.to_rust()),
            _ => None,
        }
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

    /// What `form` sends after its `formdata` listeners; None if a script
    /// failed.
    pub fn form_data(
        &mut self,
        form: NodeId,
        submitter: Option<NodeId>,
    ) -> Option<Vec<(String, cs_dom::Entry)>> {
        let t = self.node(Some(form));
        let s = self.node(submitter);
        let f = Value::Obj(self.hooks.form_data);
        let list = self.call_hook(f, &[t, s], "formdata")?;
        forms::entries_of(&mut self.vm, &list).ok()
    }

    pub fn popstate(&mut self, hash_changed: bool) {
        let f = Value::Obj(self.hooks.popstate);
        self.call_hook(f, &[Value::Bool(hash_changed)], "popstate");
    }

    /// `document.fonts.ready` is due.
    pub fn fonts_ready(&mut self) {
        let f = Value::Obj(self.hooks.fonts_ready);
        self.call_hook(f, &[], "document.fonts.ready");
    }

    /// Fire due timers (a few at a time, so a busy page can't starve input).
    pub fn fire_timers(&mut self, now: Instant) -> usize {
        let mut fired = 0;
        let start = Instant::now();
        while fired < MAX_TIMERS_PER_PUMP && (fired == 0 || start.elapsed() < TIMERS_PER_PUMP) {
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
