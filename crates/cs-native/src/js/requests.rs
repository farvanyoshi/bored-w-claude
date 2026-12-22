//! The requests of one page or worker (`fetch`, XHR, EventSource): each runs
//! on a thread of its own, which follows the [`FetchPlan`] and then reads
//! the response body piece by piece.
//!
//! What a thread has for the script waits in an [`Inbox`] until the script
//! wants it; a thread whose inbox is full stops reading, which holds the
//! server back. Dropping [`Requests`] ends every request.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use cs_net::http::Client;
use cs_net::lock;
use cs_net::stream::{Body, Cancel};
use cs_net::url::Url;

use crate::fetch::{FetchOutcome, FetchPlan, FetchSpec, Step, MAX_BODY};

/// Requests that may be in flight at once; more wait for their turn.
const MAX_RUNNING: usize = 64;
/// Requests whose answer the script may be waiting for; more are refused.
const MAX_OPEN: usize = 1024;
/// Connections to one origin at once, as in other browsers.
const MAX_PER_ORIGIN: usize = 6;
/// Bytes read ahead of a script that isn't reading.
const READ_AHEAD: usize = 1 << 20;

/// Something to tell the script about request `.0`.
pub(crate) enum Event {
    /// The head of the response, or everything ([`Wanted::Whole`]), or why
    /// the request failed.
    Done(u64, FetchOutcome),
    /// The next bytes of the body.
    Data(u64, Vec<u8>),
    /// The end of the body, with all of it if it was collected.
    End(u64, Vec<u8>),
    /// Reading the body failed.
    Failed(u64, String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Wanted {
    /// One event when everything is there.
    Whole,
    Nothing,
    /// The next bytes, whatever their number.
    Piece,
    /// The rest of the body in one event.
    Rest,
}

struct Inbox {
    wanted: Wanted,
    head: Option<FetchOutcome>,
    /// `head` was there (it is taken when the script is told).
    headed: bool,
    bytes: Vec<u8>,
    end: Option<Result<(), String>>,
    /// Goes on when the page ends (`keepalive`).
    keepalive: bool,
    cancel: Cancel,
}

impl Inbox {
    fn ready(&self) -> bool {
        match (&self.head, self.wanted) {
            (Some(Err(_)), _) => true,
            (Some(_), Wanted::Whole) => self.end.is_some(),
            (Some(_), _) => true,
            (None, Wanted::Piece) => !self.bytes.is_empty() || self.end.is_some(),
            (None, Wanted::Rest) => self.end.is_some(),
            (None, _) => false,
        }
    }
}

#[derive(Default)]
struct Inboxes {
    map: Mutex<BTreeMap<u64, Inbox>>,
    /// Signaled when an inbox has room again or is gone.
    room: Condvar,
    queue: Mutex<Queue>,
}

#[derive(Default)]
struct Queue {
    waiting: VecDeque<(Job, FetchPlan, Step)>,
    threads: usize,
}

/// Requests under way by origin: more than [`MAX_PER_ORIGIN`] wait.
#[derive(Default)]
struct Gate {
    busy: Mutex<HashMap<String, usize>>,
    changed: Condvar,
}

struct Slot<'a>(&'a Gate, String);

impl Gate {
    fn enter(&self, url: &Url, cancel: &Cancel) -> Option<Slot<'_>> {
        let origin = url.origin();
        let mut busy = lock(&self.busy);
        loop {
            if cancel.is_canceled() {
                return None;
            }
            let n = busy.entry(origin.clone()).or_default();
            if *n < MAX_PER_ORIGIN || origin == "null" {
                *n += 1;
                return Some(Slot(self, origin));
            }
            busy = self
                .changed
                .wait_timeout(busy, Duration::from_secs(1))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut busy = lock(&self.0.busy);
        if let Some(n) = busy.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                busy.remove(&self.1);
            }
        }
        self.0.changed.notify_all();
    }
}

pub(crate) struct Requests {
    client: Arc<Client>,
    waker: cs_api::Waker,
    inboxes: Arc<Inboxes>,
    gate: Arc<Gate>,
    next: u64,
}

impl Requests {
    pub fn new(client: Arc<Client>, waker: cs_api::Waker) -> Requests {
        Requests {
            client,
            waker,
            inboxes: Arc::default(),
            gate: Arc::default(),
            next: 0,
        }
    }

    /// Start a request for the page or worker at `page`; returns its id.
    /// What the policy refuses fails at once (the event still comes later).
    pub fn start(&mut self, spec: FetchSpec, page: &Url, whole: bool, keepalive: bool) -> u64 {
        self.next += 1;
        let id = self.next;
        let cancel = Cancel::default();
        let mut inbox = Inbox {
            wanted: if whole {
                Wanted::Whole
            } else {
                Wanted::Nothing
            },
            head: None,
            headed: false,
            bytes: Vec::new(),
            end: None,
            keepalive,
            cancel: cancel.clone(),
        };
        let mut map = lock(&self.inboxes.map);
        let open = |i: &&Inbox| i.head.is_some() || !i.headed;
        if map.values().filter(open).count() >= MAX_OPEN {
            inbox.fail(format!(
                "More than {MAX_OPEN} requests at once; this one was refused"
            ));
            map.insert(id, inbox);
            return id;
        }
        drop(map);
        // (a blob: URL may be revoked before the request's thread runs)
        let get = spec.method == "GET";
        if spec.url.scheme == "blob" && !(get && self.client.blobs.is_live(&spec.url)) {
            inbox.fail(format!("{} {}: no such blob", spec.method, spec.url));
            lock(&self.inboxes.map).insert(id, inbox);
            return id;
        }
        match FetchPlan::start(spec, page) {
            (_, Step::Done(outcome)) => {
                inbox.end = Some(Ok(()));
                inbox.arrived(*outcome);
                lock(&self.inboxes.map).insert(id, inbox);
            }
            (plan, step) => {
                lock(&self.inboxes.map).insert(id, inbox);
                let job = Job {
                    id,
                    client: self.client.clone(),
                    waker: self.waker.clone(),
                    inboxes: self.inboxes.clone(),
                    gate: self.gate.clone(),
                    cancel,
                };
                self.launch(job, plan, step);
            }
        }
        id
    }

    fn launch(&self, job: Job, plan: FetchPlan, step: Step) {
        let mut q = lock(&self.inboxes.queue);
        if q.threads >= MAX_RUNNING {
            q.waiting.push_back((job, plan, step));
            return;
        }
        let (id, inboxes) = (job.id, self.inboxes.clone());
        let spawned = std::thread::Builder::new()
            .name("request".into())
            .stack_size(1 << 20)
            .spawn(move || {
                let mut next = Some((job, plan, step));
                while let Some((job, plan, step)) = next {
                    let inboxes = job.inboxes.clone();
                    job.run(plan, step);
                    let mut q = lock(&inboxes.queue);
                    next = q.waiting.pop_front();
                    if next.is_none() {
                        q.threads -= 1;
                    }
                }
            });
        match spawned {
            Ok(_) => q.threads += 1,
            Err(e) => {
                drop(q);
                if let Some(i) = lock(&inboxes.map).get_mut(&id) {
                    i.fail(format!("couldn't start the request: {e}"));
                }
            }
        }
    }

    /// The script no longer wants to hear of request `id`.
    pub fn cancel(&mut self, id: u64) {
        if let Some(i) = lock(&self.inboxes.map).remove(&id) {
            i.cancel.cancel();
        }
        self.inboxes.room.notify_all();
        self.gate.changed.notify_all();
    }

    pub fn cancel_all(&mut self) {
        for (_, i) in std::mem::take(&mut *lock(&self.inboxes.map)) {
            if !i.keepalive {
                i.cancel.cancel();
            }
        }
        self.inboxes.room.notify_all();
        self.gate.changed.notify_all();
    }

    /// The user stopped the page: what is under way fails.
    pub fn stop(&mut self) {
        for i in lock(&self.inboxes.map).values_mut() {
            if i.end.is_none() {
                i.cancel.cancel();
            }
        }
        self.gate.changed.notify_all();
    }

    /// The script wants the next piece of the body of `id`.
    pub fn pull(&mut self, id: u64) {
        self.want(id, Wanted::Piece);
    }

    /// The script wants all that is left of the body of `id`.
    pub fn collect(&mut self, id: u64) {
        self.want(id, Wanted::Rest);
    }

    fn want(&mut self, id: u64, wanted: Wanted) {
        if let Some(i) = lock(&self.inboxes.map).get_mut(&id) {
            i.wanted = wanted;
        }
        self.inboxes.room.notify_all();
    }

    /// Is there anything for the script?
    pub fn ready(&self) -> bool {
        lock(&self.inboxes.map).values().any(Inbox::ready)
    }

    pub fn take(&mut self) -> Vec<Event> {
        let mut out = Vec::new();
        let mut map = lock(&self.inboxes.map);
        let ids: Vec<u64> = map
            .iter()
            .filter(|(_, i)| i.ready())
            .map(|(&id, _)| id)
            .collect();
        for id in ids {
            let Some(i) = map.get_mut(&id) else { continue };
            let whole = i.wanted == Wanted::Whole;
            match i.head.take() {
                Some(Ok(mut r)) if whole => {
                    r.body = std::mem::take(&mut i.bytes);
                    let failed = i.end.take().and_then(Result::err);
                    out.push(Event::Done(id, failed.map_or(Ok(r), Err)));
                    map.remove(&id);
                }
                Some(Err(e)) => {
                    out.push(Event::Done(id, Err(e)));
                    map.remove(&id);
                }
                Some(head) => out.push(Event::Done(id, head)),
                None if i.wanted == Wanted::Piece && !i.bytes.is_empty() => {
                    i.wanted = Wanted::Nothing;
                    out.push(Event::Data(id, std::mem::take(&mut i.bytes)));
                }
                None => {
                    out.push(match i.end.take() {
                        Some(Err(e)) => Event::Failed(id, e),
                        _ => Event::End(id, std::mem::take(&mut i.bytes)),
                    });
                    map.remove(&id);
                }
            }
        }
        self.inboxes.room.notify_all();
        out
    }
}

impl Drop for Requests {
    fn drop(&mut self) {
        self.cancel_all();
    }
}

impl Inbox {
    fn fail(&mut self, why: String) {
        if self.headed {
            self.end = Some(Err(why));
        } else {
            self.arrived(Err(why));
            self.end = Some(Ok(()));
        }
    }

    fn arrived(&mut self, head: FetchOutcome) {
        self.head = Some(head);
        self.headed = true;
    }
}

/// One request on its thread.
struct Job {
    id: u64,
    client: Arc<Client>,
    waker: cs_api::Waker,
    inboxes: Arc<Inboxes>,
    gate: Arc<Gate>,
    cancel: Cancel,
}

impl Job {
    fn run(self, plan: FetchPlan, step: Step) {
        // what a server sends must never end more than this request
        let r = cs_net::fetch::contained(|| self.exchange(plan, step));
        if let Err(why) = r {
            self.post(|i| i.fail(why));
        }
    }

    /// Change this request's inbox; false when it is gone.
    fn post(&self, f: impl FnOnce(&mut Inbox)) -> bool {
        let mut map = lock(&self.inboxes.map);
        let Some(i) = map.get_mut(&self.id) else {
            return false;
        };
        f(i);
        let ready = i.ready();
        drop(map);
        if ready {
            (self.waker)();
        }
        true
    }

    fn exchange(&self, mut plan: FetchPlan, mut step: Step) {
        let mut open: Option<(Slot<'_>, Body)> = None;
        loop {
            match step {
                Step::Send(req) => {
                    if let Some((_slot, body)) = open.take() {
                        body.discard();
                    }
                    let Some(slot) = self.gate.enter(&req.url, &self.cancel) else {
                        self.post(|i| i.fail("the request was stopped".into()));
                        return;
                    };
                    step = match self.client.open(&req, &self.cancel) {
                        Ok((head, body)) => {
                            open = Some((slot, body));
                            plan.on_response(Ok(head))
                        }
                        Err(e) => plan.on_response(Err(e)),
                    };
                }
                Step::Done(outcome) => {
                    let readable = matches!(&*outcome, Ok(r) if !r.kind.starts_with("opaque"));
                    if !self.post(|i| i.arrived(*outcome)) {
                        return;
                    }
                    let end = match open {
                        Some((_slot, body)) if readable => self.read(body),
                        _ => Ok(()),
                    };
                    self.post(|i| i.end = Some(end));
                    return;
                }
            }
        }
    }

    fn read(&self, mut body: Body) -> Result<(), String> {
        while let Some(piece) = body.read().map_err(|e| e.to_string())? {
            let mut map = lock(&self.inboxes.map);
            loop {
                let Some(i) = map.get(&self.id) else {
                    return Ok(());
                };
                let whole = matches!(i.wanted, Wanted::Whole | Wanted::Rest);
                if whole && i.bytes.len() + piece.len() > MAX_BODY {
                    return Err("the response is too large".into());
                }
                if whole || i.bytes.len() < READ_AHEAD {
                    break;
                }
                map = self
                    .inboxes
                    .room
                    .wait(map)
                    .unwrap_or_else(|e| e.into_inner());
            }
            drop(map);
            if cs_mem::would_exceed(piece.len()) {
                return Err(cs_mem::OOM.into());
            }
            self.post(|i| i.bytes.extend_from_slice(&piece));
        }
        Ok(())
    }
}
