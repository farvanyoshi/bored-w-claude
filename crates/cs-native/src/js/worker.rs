//! Dedicated workers. Each is a thread with a VM of its own, which talks to
//! the page (or worker) that made it through a message port and through
//! [`News`]. The script is never trusted: it stops when its page goes, and
//! a panic or a full heap ends the worker alone.
//!
//! A worker has no document, but the natives behind `fetch` and friends ask
//! for the page they work for: it gets an empty one, whose URL is the one
//! that requests are judged by and whose base is the script's address.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use cs_api::LogLevel;
use cs_dom::ROOT;
use cs_net::fetch::Fetcher;
use cs_net::lock;
use cs_net::url::Url;
use cs_net::{Request, Response};
use kelp::{Call, JsResult, Value, Vm};

use super::messaging::Port;
use super::modules::GraphState;
use super::net::fetch_blocking;
use super::{host, Env, HostState, Js, FRAME};
use crate::cors;
use crate::csp::{Csp, Use};
use crate::fetch::Credentials;
use crate::origin::{Origin, Sandbox};
use crate::page::{DocInit, Page};

/// Workers one page (or worker) may have at once.
const MAX_WORKERS: usize = 32;
/// Workers of the whole browser at once.
const MAX_ALL: usize = 128;
/// Lines for the console that may wait for the page.
const MAX_LINES: usize = 1000;
/// How long a script may take to load.
const LOAD_LIMIT: Duration = Duration::from_secs(60);
const STACK: usize = 8 << 20;
/// What one worker may allocate.
const MEMORY: usize = if cfg!(test) { 64 << 20 } else { 512 << 20 };

static RUNNING: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn running() -> usize {
    RUNNING.load(Ordering::Relaxed)
}

/// What a worker's owner hears besides messages.
enum News {
    Console(LogLevel, String),
    /// The script couldn't be loaded.
    Failed(String),
    /// An error nobody handled: message, file, line and column.
    Error(String, String, u32, u32),
    /// The worker is over.
    Ended,
}

#[derive(Default)]
struct Mailbox(Mutex<VecDeque<(u32, News)>>);

/// A worker's line to its owner.
#[derive(Clone)]
struct Link {
    id: u32,
    news: Arc<Mailbox>,
    waker: cs_api::Waker,
}

impl Link {
    fn tell(&self, n: News) {
        let mut news = lock(&self.news.0);
        if matches!(n, News::Console(..) | News::Error(..)) && news.len() >= MAX_LINES {
            return;
        }
        news.push_back((self.id, n));
        drop(news);
        (self.waker)();
    }
}

/// Ends a worker, and wakes it when it has something to do.
#[derive(Default)]
struct Control {
    /// Checked by the VM while a script runs.
    stop: Arc<AtomicBool>,
    rung: Mutex<bool>,
    bell: Condvar,
}

impl Control {
    fn ring(&self) {
        *lock(&self.rung) = true;
        self.bell.notify_all();
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.ring();
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Sleep until the bell rings or `due`.
    fn wait(&self, due: Option<Instant>) {
        let mut rung = lock(&self.rung);
        while !*rung {
            let left = match due {
                Some(d) => d.saturating_duration_since(Instant::now()),
                None => Duration::from_secs(3600),
            };
            if left.is_zero() {
                break;
            }
            rung = self
                .bell
                .wait_timeout(rung, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        *rung = false;
    }
}

/// The workers of one page or worker. They end with it.
pub(crate) struct Workers {
    running: HashMap<u32, Arc<Control>>,
    next: u32,
    news: Arc<Mailbox>,
    waker: cs_api::Waker,
}

impl Workers {
    pub fn new(waker: cs_api::Waker) -> Workers {
        Workers {
            running: HashMap::new(),
            next: 0,
            news: Arc::default(),
            waker,
        }
    }

    fn next_news(&mut self) -> Option<(u32, News)> {
        lock(&self.news.0).pop_front()
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        for c in self.running.values() {
            c.stop();
        }
    }
}

/// What a worker's own natives need.
pub(crate) struct Own {
    link: Link,
    /// `close()` was called: the current task is the last.
    closing: bool,
}

/// Everything a new thread starts with.
struct Start {
    url: Url,
    /// The page that made it: its origin and its policy.
    owner: Origin,
    csp: Csp,
    module: bool,
    name: String,
    credentials: Credentials,
    port: Port,
    link: Link,
    control: Arc<Control>,
    env: SharedEnv,
}

/// The parts of [`Env`] that threads may share.
struct SharedEnv {
    fonts: Arc<cs_font::FontDb>,
    client: Arc<cs_net::Client>,
    storage: Arc<Mutex<crate::storage::Store>>,
    tab_id: u64,
}

/// Counts running workers.
struct Counted;

impl Counted {
    fn new() -> Option<Counted> {
        let one_more = |n| (n < MAX_ALL).then_some(n + 1);
        RUNNING
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, one_more)
            .ok()
            .map(|_| Counted)
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, Ordering::Relaxed);
    }
}

/// `workerStart(url, module, name, credentials) -> [worker, port]`
pub(crate) fn n_start(vm: &mut Vm, c: &Call) -> JsResult {
    let url = vm.to_string(&c.arg(0))?.to_rust();
    let Ok(url) = Url::parse(&url) else {
        return vm.type_error("not a URL");
    };
    let module = matches!(c.arg(1), Value::Bool(true));
    let name = vm.to_string(&c.arg(2))?.to_rust();
    let credentials = match vm.to_string(&c.arg(3))?.to_rust().as_str() {
        "omit" => Credentials::Omit,
        "include" => Credentials::Include,
        _ => Credentials::SameOrigin,
    };
    let st = host(vm);
    let (Some(page), Some(env)) = (st.page.as_ref(), st.env.as_ref()) else {
        return vm.type_error("no page to start a worker for");
    };
    let url = page.upgraded(url, Use::Worker);
    let (owner, csp) = (page.origin.clone(), page.csp.clone());
    let allowed = match cors::same_origin(&owner, &url) {
        true => may_load(&owner, &csp, Use::Worker, &url, false),
        false => Err("it is of another origin".to_string()),
    };
    let ours = &mut st.workers;
    ours.next += 1;
    let id = ours.next;
    let link = Link {
        id,
        news: ours.news.clone(),
        waker: ours.waker.clone(),
    };
    let control = Arc::new(Control::default());
    let env = SharedEnv {
        fonts: env.fonts.clone(),
        client: env.client.clone(),
        storage: env.storage.clone(),
        tab_id: env.tab_id,
    };
    let refused = if let Err(why) = allowed {
        Err(why)
    } else if url.scheme == "blob" && !env.client.blobs.is_live(&url) {
        Err(format!("{url}: no such blob"))
    } else if ours.running.len() >= MAX_WORKERS {
        Err("too many workers".to_string())
    } else {
        Counted::new().ok_or_else(|| "too many workers".to_string())
    };
    ours.running.insert(id, control.clone());
    let (inner, outer) = st.messaging.pair();
    let outer = st.messaging.insert(outer);
    let start = Start {
        url,
        owner,
        csp,
        module,
        name,
        credentials,
        port: inner,
        link: link.clone(),
        control,
        env,
    };
    let started = match refused {
        Err(why) => Err(why),
        Ok(counted) => std::thread::Builder::new()
            .name("worker".into())
            .stack_size(STACK)
            .spawn(move || {
                start.run();
                drop(counted);
            })
            .map(drop)
            .map_err(|e| e.to_string()),
    };
    if let Err(why) = started {
        link.tell(News::Failed(why));
        link.tell(News::Ended);
    }
    let out = [id, outer].map(|n| Value::Num(n.into()));
    Ok(Value::Obj(vm.new_array(out.to_vec())))
}

/// `workerStop(id)`: at once, whatever it is doing.
pub(crate) fn n_stop(vm: &mut Vm, c: &Call) -> JsResult {
    let id = vm.to_number(&c.arg(0))? as u32;
    if let Some(control) = host(vm).workers.running.remove(&id) {
        control.stop();
    }
    Ok(Value::Undefined)
}

/// `workerClose()`: this worker ends after the current task.
pub(crate) fn n_close(vm: &mut Vm, _: &Call) -> JsResult {
    let st = host(vm);
    if let Some(own) = &mut st.own {
        own.closing = true;
        st.timers.clear();
        st.rafs.clear();
    }
    Ok(Value::Undefined)
}

/// `workerError(message, file, line, column)`: tell the owner.
pub(crate) fn n_error(vm: &mut Vm, c: &Call) -> JsResult {
    let message = vm.to_string(&c.arg(0))?.to_rust();
    let file = vm.to_string(&c.arg(1))?.to_rust();
    let line = vm.to_number(&c.arg(2))? as u32;
    let column = vm.to_number(&c.arg(3))? as u32;
    if let Some(own) = &host(vm).own {
        own.link.tell(News::Error(message, file, line, column));
    }
    Ok(Value::Undefined)
}

/// `importScript(url) -> undefined | why it couldn't be loaded`: load and
/// run a classic script now.
pub(crate) fn n_import_script(vm: &mut Vm, c: &Call) -> JsResult {
    let url = vm.to_string(&c.arg(0))?.to_rust();
    let Ok(url) = Url::parse(&url) else {
        return Ok(Value::str("not a URL"));
    };
    let st = host(vm);
    let (Some(page), Some(env)) = (st.page.as_ref(), st.env.as_ref()) else {
        return Ok(Value::str("no worker"));
    };
    let url = page.upgraded(url, Use::Script);
    let (origin, csp) = (page.origin.clone(), page.csp.clone());
    let client = env.client.clone();
    if url.scheme == "blob" && !client.blobs.is_live(&url) {
        return Ok(Value::str("no such blob"));
    }
    let stop = vm.interrupt.clone();
    let started = Instant::now();
    let loaded = load_script(
        client,
        (&origin, &csp),
        url.clone(),
        Use::Script,
        Credentials::SameOrigin,
        stop,
    );
    if let Some(d) = vm.deadline.as_mut() {
        *d += started.elapsed();
    }
    match loaded {
        Ok((text, _)) => vm
            .eval_script(&text, &url.to_string(), false)
            .map(|_| Value::Undefined),
        Err(why) => Ok(Value::str(&why)),
    }
}

/// May a page of this origin and with this policy run the script at `url`
/// as a worker, or in one?
fn may_load(
    origin: &Origin,
    csp: &Csp,
    what: Use,
    url: &Url,
    redirected: bool,
) -> Result<(), String> {
    cors::may_request(origin, url)?;
    csp.allows_element(what, origin, url, redirected, None, false)
}

/// Load a classic script: a worker's own (`Use::Worker`) for the page that
/// makes it, or what `importScripts` names, which may come from anywhere.
/// Its text and the response.
fn load_script(
    client: Arc<cs_net::Client>,
    (origin, csp): (&Origin, &Csp),
    url: Url,
    what: Use,
    credentials: Credentials,
    stop: Option<Arc<AtomicBool>>,
) -> Result<(String, Response), String> {
    may_load(origin, csp, what, &url, false)?;
    let mut r = Request::get(url);
    r.headers.set("Accept", "*/*");
    origin.sign(&mut r);
    r.vet = cs_block::shared().vet(cs_block::Kind::Script, &origin.url, &origin.page_url());
    r.with_cookies = credentials != Credentials::Omit;
    r.cookie_origin = Some(origin.serialized());
    let until = Instant::now() + LOAD_LIMIT;
    let Some(answer) = fetch_blocking(&client, r, until, stop.as_deref()) else {
        return Err("no answer in time".into());
    };
    let r = answer.map_err(|e| e.message)?;
    // (a redirect may have led somewhere else)
    if r.redirected {
        may_load(origin, csp, what, &r.url, true)?;
    }
    if !r.ok() {
        return Err(format!("HTTP {} {}", r.status, r.status_text));
    }
    // (what a page made itself often has no type, or a wrong one)
    let mime = r.mime();
    let own = what == Use::Worker;
    let strict = r.url.scheme.starts_with("http") || !own && !mime.is_empty();
    if strict && !cors::is_js_mime(&mime) {
        return Err(format!("its MIME type (\"{mime}\") is not a script's"));
    }
    let text = cs_net::charset::decode(&r.body, cs_net::charset::Encoding::Utf8);
    Ok((text, r))
}

impl Start {
    fn run(self) {
        crate::tab::only_js_here();
        cs_mem::set_thread_limit(MEMORY);
        let link = self.link.clone();
        // (dropped in here too: messages, ports, workers of its own)
        let ended = catch_unwind(AssertUnwindSafe(|| self.work()));
        if let Err(p) = ended {
            let why = cs_net::panic_text(p.as_ref());
            let why = format!("The JavaScript engine failed ({why}); a worker ended.");
            link.tell(News::Console(LogLevel::Error, why));
        }
        link.tell(News::Ended);
    }

    fn work(self) {
        let Start { url, link, .. } = self;
        let control = self.control;
        let fail = |why: String| {
            let why = format!("Failed to load the worker script {url}: {why}");
            link.tell(News::Failed(why));
        };
        // modules are loaded further down, with what they import
        let mut address = url.clone();
        let mut text = String::new();
        // a script the page made has the page's rights and its policy;
        // `data:` is nobody's
        let made = !url.scheme.starts_with("http");
        let mut init = DocInit {
            origin: match url.scheme.as_str() {
                "data" => self.owner.framed(&url),
                _ => self.owner.clone(),
            },
            csp: if made {
                self.csp.clone()
            } else {
                Csp::default()
            },
            sandbox: Sandbox::default(),
            base: None,
            standards: true,
            xhtml: false,
        };
        if !self.module {
            let client = self.env.client.clone();
            let stop = Some(control.stop.clone());
            match load_script(
                client,
                (&self.owner, &self.csp),
                url.clone(),
                Use::Worker,
                self.credentials,
                stop,
            ) {
                Ok((_, r)) if !cors::same_origin(&self.owner, &r.url) => {
                    return fail(format!("it was redirected to {}", r.url));
                }
                Ok((t, r)) => {
                    if !made {
                        init.csp = Csp::from_headers(&r.headers);
                        init.origin.space = r.space;
                    }
                    (text, address) = (t, r.url);
                }
                Err(why) => return fail(why),
            }
        }

        let bell = control.clone();
        let waker: cs_api::Waker = Arc::new(move || bell.ring());
        let fetcher = Rc::new(Fetcher::new(self.env.client.clone(), 6, waker.clone()));
        if address.scheme != "blob" {
            init.origin.url = address.clone();
        }
        init.base = Some(address.clone());
        let judged = init.origin.url.clone();
        let secure = judged.is_potentially_trustworthy();
        let mut page = Page::new(judged, init, "", &fetcher, 1.0, false);
        page.worker_script = self.module.then(|| address.to_string());
        page.module_cookies = self.credentials != Credentials::Omit;
        let env = Env {
            vw: 0.0,
            vh: 0.0,
            scale: 1.0,
            fonts: self.env.fonts,
            fetcher: fetcher.clone(),
            client: self.env.client.clone(),
            state: Default::default(),
            media: Default::default(),
            focus: None,
            referrer: String::new(),
            tree: Rc::default(),
            win: crate::frame::TOP,
            has_focus: false,
            storage: self.env.storage,
            session: Rc::new(RefCell::new(HashMap::new())),
            tab_id: self.env.tab_id,
            // a worker can't ask the user anything, and nothing is decided for it
            asking: Rc::default(),
            waker: waker.clone(),
        };
        kelp::stack::set_limit(STACK / 2);
        let mut js = match Js::new(self.env.client, waker) {
            Ok(js) => js,
            Err(why) => return fail(why),
        };
        js.vm.interrupt = Some(control.stop.clone());
        js.endless = true;
        js.lend(page, env);
        host(&mut js.vm).own = Some(Own {
            link: link.clone(),
            closing: false,
        });
        let port = host(&mut js.vm).messaging.insert(self.port);
        js.enter_worker(port, &self.name, self.module, secure);

        let mut w = Running {
            js,
            fetcher,
            link: &link,
        };
        if self.module {
            w.js.prepare_module_script(ROOT, Some(&address), "", &address);
        } else {
            w.obey();
            w.js.run_script(&text, &address.to_string(), None);
            w.js.open_worker_port();
        }
        drop(text);
        let mut loading = self.module;
        loop {
            w.turn();
            if loading {
                match w.js.take_module_script(ROOT) {
                    None => {}
                    Some(GraphState::Failed(e)) => return fail(e.to_string()),
                    Some(GraphState::Ready(id)) => {
                        loading = false;
                        let st = host(&mut w.js.vm);
                        let to = st.modules.address(&address.to_string());
                        if let (Some(p), Ok(to)) = (&mut st.page, Url::parse(&to)) {
                            p.base = to;
                        }
                        w.obey();
                        w.js.run_module(id, "module script");
                        w.js.open_worker_port();
                        w.forward_console();
                    }
                }
            }
            if cs_mem::over_budget() {
                let why = "The worker was stopped: it used too much memory";
                return link.tell(News::Failed(why.into()));
            }
            if control.stopped() || w.closing() {
                return;
            }
            w.js.refresh_schedule();
            if !w.js.worker_busy() {
                control.wait(w.js.worker_due());
            }
        }
    }
}

/// A worker's event loop.
struct Running<'a> {
    js: Js,
    fetcher: Rc<Fetcher>,
    link: &'a Link,
}

impl Running<'_> {
    /// Keep to the policy that came with the script.
    fn obey(&mut self) {
        let page = host(&mut self.js.vm).page.as_ref();
        let why = page.and_then(|p| p.csp.refuses_eval());
        self.js.forbid_eval(why);
    }

    /// Is it to do nothing more?
    fn closing(&mut self) -> bool {
        let own = &host(&mut self.js.vm).own;
        own.as_ref().is_some_and(|o| o.closing) || cs_mem::over_budget()
    }

    /// Do a little of everything there is to do.
    fn turn(&mut self) {
        if self.closing() {
            return self.forward_console();
        }
        self.modules();
        for e in self.js.take_request_events() {
            if !self.closing() {
                self.js.request_event(e);
            }
        }
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(8)
            && !self.closing()
            && (self.js.deliver_message() | self.js.socket_event() | self.js.worker_event())
        {
        }
        self.js.fire_timers(Instant::now());
        self.js.refresh_schedule();
        if self.js.frames_pending && self.js.last_frame.elapsed() >= FRAME {
            self.js.run_frames();
            self.js.refresh_schedule();
        }
        self.forward_console();
    }

    fn forward_console(&mut self) {
        for (level, text) in self.js.take_console() {
            self.link.tell(News::Console(level, text));
        }
    }

    /// Hand over module files that arrived and ask for those still missing.
    fn modules(&mut self) {
        let mut warnings = Vec::new();
        for r in self.fetcher.take_results() {
            if let Some(p) = &mut host(&mut self.js.vm).page {
                warnings.extend(p.on_module(r));
            }
        }
        for _ in 0..16 {
            self.js.refresh_schedule();
            let arrived = host(&mut self.js.vm)
                .page
                .as_mut()
                .map(|p| std::mem::take(&mut p.module_src))
                .unwrap_or_default();
            if arrived.is_empty() && !self.js.modules_pending {
                break;
            }
            self.js.modules_pump(arrived);
            for (url, kind) in self.js.take_module_fetches() {
                if let Some(p) = &mut host(&mut self.js.vm).page {
                    warnings.extend(p.fetch_module(&self.fetcher, url, kind));
                }
            }
        }
        for w in warnings {
            self.link.tell(News::Console(LogLevel::Warn, w));
        }
    }
}

impl Js {
    /// Turn the global object into a worker's (`worker.js`).
    fn enter_worker(&mut self, port: u32, name: &str, module: bool, secure: bool) {
        let args = [
            Value::Num(port.into()),
            Value::str(name),
            Value::Bool(module),
            Value::Bool(secure),
        ];
        let f = Value::Obj(self.hooks.enter_worker);
        self.call_hook(f, &args, "worker");
    }

    /// The script has run: messages may come.
    fn open_worker_port(&mut self) {
        let f = Value::Obj(self.hooks.enter_worker);
        self.call_hook(f, &[], "worker");
    }

    fn worker_busy(&self) -> bool {
        self.modules_pending
            || self.requests_ready()
            || self.messages_ready()
            || self.sockets_ready()
            || self.workers_ready()
    }

    fn worker_due(&self) -> Option<Instant> {
        let frame = self.frames_pending.then(|| self.last_frame + FRAME);
        [self.next_due, frame].into_iter().flatten().min()
    }

    pub fn workers_ready(&self) -> bool {
        let st = self.vm.host.data.as_ref();
        st.and_then(|d| d.downcast_ref::<HostState>())
            .is_some_and(|st| !lock(&st.workers.news.0).is_empty())
    }

    /// Tell the script one thing about its workers; false if there was
    /// none.
    pub fn worker_event(&mut self) -> bool {
        let messages = self.messages_ready();
        let workers = &mut host(&mut self.vm).workers;
        let Some((id, news)) = workers.next_news() else {
            return false;
        };
        if !workers.running.contains_key(&id) {
            return true;
        }
        let mut args = vec![Value::Num(id.into())];
        match news {
            News::Console(level, text) => {
                self.log(level, text);
                return true;
            }
            News::Failed(why) => self.log(LogLevel::Error, why),
            News::Error(message, file, line, column) => args.extend([
                Value::str(&message),
                Value::str(&file),
                Value::Num(line.into()),
                Value::Num(column.into()),
            ]),
            // what it sent before comes first
            News::Ended if messages => {
                lock(&workers.news.0).push_back((id, News::Ended));
                return false;
            }
            News::Ended => {
                workers.running.remove(&id);
                args.push(Value::Null);
            }
        }
        let f = Value::Obj(self.hooks.worker);
        self.call_hook(f, &args, "worker");
        true
    }
}
