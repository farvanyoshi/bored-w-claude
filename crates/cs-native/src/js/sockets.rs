//! The WebSocket connections of one page or worker: each has a thread that
//! connects and then reads (cs-net has another one write). What they
//! receive waits here for the script; when too much waits, the threads stop
//! reading, which holds the servers back.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};

use cs_api::LogLevel;
use cs_net::http::{Client, Request};
use cs_net::lock;
use cs_net::stream::Cancel;
use cs_net::url::Url;
use cs_net::ws::{Closed, Handshake, Message, WebSocket};
use kelp::{Call, JsResult, Value, Vm};

use super::{host, HostState, Js};
use crate::cors;
use crate::csp::Use;
use crate::page::Page;

/// Connections one page may have.
const MAX_SOCKETS: usize = 100;
/// Largest message to accept.
const MAX_MESSAGE: usize = 64 << 20;
/// Bytes that may wait for a script before the threads stop reading.
const READ_AHEAD: usize = 1 << 20;

enum Event {
    Open(Arc<WebSocket>, String),
    Message(Message),
    Closed(Closed),
}

impl Event {
    /// What it counts toward [`READ_AHEAD`].
    fn weight(&self) -> usize {
        256 + match self {
            Event::Message(Message::Text(s)) => s.len(),
            Event::Message(Message::Binary(b)) => b.len(),
            _ => 0,
        }
    }
}

#[derive(Default)]
struct Waiting {
    events: VecDeque<(u32, Event)>,
    weight: usize,
    /// The page is gone.
    gone: bool,
}

#[derive(Default)]
struct Shared {
    waiting: Mutex<Waiting>,
    /// Signaled when there is room again, or nobody to wait for.
    room: Condvar,
}

struct Entry {
    url: Url,
    cancel: Cancel,
    /// Once the script knows that it is open.
    socket: Option<Arc<WebSocket>>,
    /// Bytes sent, as of the beginning of this task: `bufferedAmount`
    /// doesn't change while a script runs.
    written: u64,
}

pub(crate) struct Sockets {
    client: Arc<Client>,
    waker: cs_api::Waker,
    shared: Arc<Shared>,
    open: HashMap<u32, Entry>,
    next: u32,
}

impl Sockets {
    pub fn new(client: Arc<Client>, waker: cs_api::Waker) -> Sockets {
        Sockets {
            client,
            waker,
            shared: Arc::default(),
            open: HashMap::new(),
            next: 0,
        }
    }

    /// Start to connect; what comes of it is told later.
    fn start(&mut self, url: Url, page: &Page, protocols: Vec<String>) -> u32 {
        self.next += 1;
        let id = self.next;
        let mut request = Request::get(url.clone());
        if page.csp.upgrades() && url.scheme == "ws" {
            request.url.scheme = "wss".into();
        }
        let origin = &page.origin;
        request.headers.set("Origin", &origin.serialized());
        origin.sign(&mut request);
        let allowed = page.csp.allows(Use::Connect, origin, &request.url, false);
        let job = Job {
            id,
            cancel: Cancel::default(),
            request,
            protocols,
            client: self.client.clone(),
            waker: self.waker.clone(),
            shared: self.shared.clone(),
        };
        let cancel = job.cancel.clone();
        let refused = if self.open.len() >= MAX_SOCKETS {
            Err(format!("a page may have {MAX_SOCKETS} at once"))
        } else {
            allowed
        };
        let entry = Entry {
            url,
            cancel,
            socket: None,
            written: 0,
        };
        self.open.insert(id, entry);
        let started = refused.and_then(|()| {
            std::thread::Builder::new()
                .name("websocket".into())
                .stack_size(512 << 10)
                .spawn(move || job.run())
                .map_err(|e| e.to_string())
        });
        if let Err(why) = started {
            let mut w = lock(&self.shared.waiting);
            w.events.push_back((id, Event::Closed(failed(why))));
            drop(w);
            (self.waker)();
        }
        id
    }

    fn close(&mut self, id: u32, code: Option<u16>, reason: &str) {
        match self.open.get(&id) {
            Some(Entry {
                socket: Some(s), ..
            }) => s.close(code, reason),
            Some(e) => e.cancel.cancel(),
            None => {}
        }
    }

    fn ready(&self) -> bool {
        !lock(&self.shared.waiting).events.is_empty()
    }

    fn next(&mut self) -> Option<(u32, Event)> {
        for e in self.open.values_mut() {
            if let Some(s) = &e.socket {
                e.written = s.written();
            }
        }
        let mut w = lock(&self.shared.waiting);
        while let Some((id, event)) = w.events.pop_front() {
            w.weight = w.weight.saturating_sub(event.weight());
            self.shared.room.notify_all();
            let Some(entry) = self.open.get_mut(&id) else {
                continue;
            };
            match &event {
                // the script changed its mind meanwhile: "closed" follows
                Event::Open(..) if entry.cancel.is_canceled() => continue,
                Event::Open(s, _) => entry.socket = Some(s.clone()),
                _ => {}
            }
            return Some((id, event));
        }
        None
    }
}

impl Drop for Sockets {
    fn drop(&mut self) {
        let events = {
            let mut w = lock(&self.shared.waiting);
            w.gone = true;
            std::mem::take(&mut w.events)
        };
        self.shared.room.notify_all();
        for (_, e) in events {
            if let Event::Open(s, _) = e {
                s.leave();
            }
        }
        for e in self.open.values() {
            match &e.socket {
                Some(s) => s.leave(),
                None => e.cancel.cancel(),
            }
        }
    }
}

fn failed(why: String) -> Closed {
    Closed {
        code: 1006,
        reason: String::new(),
        clean: false,
        error: Some(why),
    }
}

/// One connection on its thread.
struct Job {
    id: u32,
    request: Request,
    protocols: Vec<String>,
    client: Arc<Client>,
    cancel: Cancel,
    waker: cs_api::Waker,
    shared: Arc<Shared>,
}

impl Job {
    fn run(self) {
        // what a server sends must never end more than this connection
        let end = cs_net::fetch::contained(|| self.converse()).unwrap_or_else(failed);
        self.post(Event::Closed(end));
    }

    /// Hand `event` to the script; false when the page is gone.
    fn post(&self, event: Event) -> bool {
        let mut w = self
            .shared
            .room
            .wait_while(lock(&self.shared.waiting), |w| {
                w.weight > READ_AHEAD && !w.gone
            })
            .unwrap_or_else(|e| e.into_inner());
        if w.gone {
            drop(w);
            if let Event::Open(s, _) = event {
                s.leave();
            }
            return false;
        }
        w.weight += event.weight();
        let first = w.events.is_empty();
        w.events.push_back((self.id, event));
        drop(w);
        if first {
            (self.waker)();
        }
        true
    }

    fn converse(&self) -> Closed {
        let ask = Handshake {
            request: &self.request,
            protocols: &self.protocols,
            max_message: MAX_MESSAGE,
            fits: |more| !cs_mem::would_exceed(more),
        };
        let mut opened = match self.client.websocket(&ask, &self.cancel) {
            Ok(o) => o,
            Err(e) => return failed(e.message),
        };
        let mut wanted = self.post(Event::Open(opened.socket, opened.protocol));
        loop {
            match opened.incoming.next() {
                Ok(m) => wanted = wanted && self.post(Event::Message(m)),
                Err(end) => return end,
            }
        }
    }
}

/// `socketOpen(url, [protocol, …]) -> id`
pub(crate) fn n_open(vm: &mut Vm, c: &Call) -> JsResult {
    let url = vm.to_string(&c.arg(0))?.to_rust();
    let Ok(url) = Url::parse(&url) else {
        return vm.type_error("not a URL");
    };
    let mut protocols = Vec::new();
    let len = vm.get_str(&c.arg(1), "length")?;
    for i in 0..vm.to_number(&len)? as usize {
        let p = vm.get_elem(&c.arg(1), &Value::Num(i as f64))?;
        protocols.push(vm.to_string(&p)?.to_rust());
    }
    if !protocols.iter().all(|p| cors::is_token(p)) {
        return vm.type_error("not a subprotocol");
    }
    let st = host(vm);
    let Some(page) = st.page.as_ref() else {
        return vm.type_error("no page to connect for");
    };
    let id = st.sockets.start(url, page, protocols);
    Ok(Value::Num(id.into()))
}

/// `socketSend(id, BufferSource | string) -> bytes`; with no such connection
/// it only counts.
pub(crate) fn n_send(vm: &mut Vm, c: &Call) -> JsResult {
    let id = vm.to_number(&c.arg(0))? as u32;
    let m = match vm.buffer_source_bytes(&c.arg(1)) {
        Some(bytes) => Message::Binary(bytes),
        None => Message::Text(vm.to_string(&c.arg(1))?.to_rust()),
    };
    let size = match &m {
        Message::Text(s) => s.len(),
        Message::Binary(b) => b.len(),
    };
    if let Some(Entry {
        socket: Some(s), ..
    }) = host(vm).sockets.open.get(&id)
    {
        s.send(m);
    }
    Ok(Value::Num(size as f64))
}

/// `socketWritten(id)`: bytes sent before this task.
pub(crate) fn n_written(vm: &mut Vm, c: &Call) -> JsResult {
    let id = vm.to_number(&c.arg(0))? as u32;
    let written = host(vm).sockets.open.get(&id).map_or(0, |e| e.written);
    Ok(Value::Num(written as f64))
}

/// `socketClose(id, code | undefined, reason)`
pub(crate) fn n_close(vm: &mut Vm, c: &Call) -> JsResult {
    let id = vm.to_number(&c.arg(0))? as u32;
    let code = match c.arg(1) {
        Value::Undefined => None,
        v => Some(vm.to_number(&v)? as u16),
    };
    let reason = vm.to_string(&c.arg(2))?.to_rust();
    host(vm).sockets.close(id, code, &reason);
    Ok(Value::Undefined)
}

impl Js {
    pub fn sockets_ready(&self) -> bool {
        let st = self.vm.host.data.as_ref();
        st.and_then(|d| d.downcast_ref::<HostState>())
            .is_some_and(|st| st.sockets.ready())
    }

    /// Tell the script one thing about its connections; false if there was
    /// none.
    pub fn socket_event(&mut self) -> bool {
        let Some((id, event)) = host(&mut self.vm).sockets.next() else {
            return false;
        };
        self.start_task();
        let (kind, rest) = match event {
            Event::Open(_, protocol) => ("open", vec![Value::str(&protocol)]),
            Event::Message(Message::Text(s)) => ("text", vec![Value::str(&s)]),
            Event::Message(Message::Binary(b)) => match self.vm.new_array_buffer_from(b) {
                Ok(b) => ("binary", vec![Value::Obj(b)]),
                Err(_) => {
                    host(&mut self.vm).sockets.close(id, Some(1009), "");
                    return true;
                }
            },
            Event::Closed(c) => {
                let entry = host(&mut self.vm).sockets.open.get(&id);
                if let (Some(why), Some(e)) = (&c.error, entry) {
                    let why = format!("WebSocket connection to '{}' failed: {why}", e.url);
                    self.log(LogLevel::Error, why);
                }
                let rest = vec![
                    Value::Num(c.code.into()),
                    Value::str(&c.reason),
                    Value::Bool(c.clean),
                    Value::Bool(c.error.is_some()),
                ];
                ("close", rest)
            }
        };
        let mut args = vec![Value::Num(id.into()), Value::str(kind)];
        args.extend(rest);
        let f = Value::Obj(self.hooks.socket);
        self.call_hook(f, &args, "WebSocket");
        if kind == "close" {
            host(&mut self.vm).sockets.open.remove(&id);
        }
        true
    }
}
