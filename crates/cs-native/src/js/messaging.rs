//! Message ports: the channels behind `MessageChannel`, `BroadcastChannel`
//! and workers.
//!
//! A [`Port`] is one end of a channel and can move to another realm or
//! thread, together with the messages still waiting for it. A realm (page
//! or worker) keeps its ports in [`Messaging`]; its [`Inbox`] says which of
//! them have messages, in the order they were sent.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, Weak};

use cs_net::lock;
use kelp::{Call, JsResult, Value, Vm};

use super::clone::{deserialize, serialize, Hooks, Message};
use super::{host, Js};
use crate::origin::Origin;

/// Ports one realm may have.
const MAX_PORTS: usize = 10_000;

/// Ports with a message to deliver, once per message.
pub(crate) struct Inbox {
    ready: Mutex<VecDeque<u32>>,
    waker: cs_api::Waker,
}

impl Inbox {
    fn notify(&self, id: u32, times: usize) {
        let mut ready = lock(&self.ready);
        let idle = ready.is_empty() && times > 0;
        ready.extend(std::iter::repeat_n(id, times));
        drop(ready);
        if idle {
            (self.waker)();
        }
    }
}

#[derive(Default)]
struct Side {
    /// Messages for this side.
    queue: VecDeque<Message>,
    /// Who takes them, once the port is started.
    reader: Option<(Arc<Inbox>, u32)>,
    gone: bool,
}

#[derive(Default)]
struct Channel(Mutex<[Side; 2]>);

impl Channel {
    fn empty(&self) {
        let queues = {
            let mut sides = lock(&self.0);
            [0, 1].map(|i| std::mem::take(&mut sides[i].queue))
        };
        discard(queues.into_iter().flatten());
    }
}

pub(crate) struct Port {
    channel: Arc<Channel>,
    side: usize,
}

impl Port {
    fn pair() -> (Port, Port) {
        let channel = Arc::<Channel>::default();
        let one = Port {
            channel: channel.clone(),
            side: 0,
        };
        (one, Port { channel, side: 1 })
    }

    /// Send to the other end; false when that is closed.
    fn post(&self, m: Message) -> bool {
        let mut sides = lock(&self.channel.0);
        let other = &mut sides[1 - self.side];
        if other.gone {
            drop(sides);
            discard([m]);
            return false;
        }
        other.queue.push_back(m);
        if let Some((inbox, id)) = &other.reader {
            inbox.notify(*id, 1);
        }
        true
    }

    fn start(&self, inbox: &Arc<Inbox>, id: u32) {
        let side = &mut lock(&self.channel.0)[self.side];
        if side.reader.is_none() {
            side.reader = Some((inbox.clone(), id));
            inbox.notify(id, side.queue.len());
        }
    }

    fn take(&self) -> Option<Message> {
        lock(&self.channel.0)[self.side].queue.pop_front()
    }
}

impl Drop for Port {
    fn drop(&mut self) {
        let queue = {
            let side = &mut lock(&self.channel.0)[self.side];
            side.gone = true;
            side.reader = None;
            std::mem::take(&mut side.queue)
        };
        discard(queue);
    }
}

/// Drop messages. One may hold a port whose messages hold ports and so on,
/// to any depth, so this never nests.
fn discard(messages: impl IntoIterator<Item = Message>) {
    thread_local! {
        static WAITING: RefCell<Option<Vec<Message>>> = const { RefCell::new(None) };
    }
    let nested = WAITING.with(|w| {
        let mut w = w.borrow_mut();
        let nested = w.is_some();
        w.get_or_insert_default().extend(messages);
        nested
    });
    if nested {
        return;
    }
    while WAITING
        .with(|w| w.borrow_mut().as_mut().and_then(Vec::pop))
        .is_some()
    {}
    WAITING.with(|w| *w.borrow_mut() = None);
}

/// The ports of one realm.
pub(crate) struct Messaging {
    ports: HashMap<u32, Port>,
    next: u32,
    pub inbox: Arc<Inbox>,
    /// Channels made here. They end with this realm: a port waiting in the
    /// queue of a port that waits in its own queue would never be dropped.
    channels: Vec<Weak<Channel>>,
}

impl Messaging {
    pub fn new(waker: cs_api::Waker) -> Messaging {
        Messaging {
            ports: HashMap::new(),
            next: 0,
            inbox: Arc::new(Inbox {
                ready: Mutex::default(),
                waker,
            }),
            channels: Vec::new(),
        }
    }

    pub fn has(&self, id: u32) -> bool {
        self.ports.contains_key(&id)
    }

    /// The port leaves this realm.
    pub fn take(&mut self, id: u32) -> Option<Port> {
        let port = self.ports.remove(&id)?;
        lock(&port.channel.0)[port.side].reader = None;
        Some(port)
    }

    pub fn insert(&mut self, p: Port) -> u32 {
        self.next += 1;
        self.ports.insert(self.next, p);
        self.next
    }

    pub fn pair(&mut self) -> (Port, Port) {
        if self.channels.len() >= 2 * self.ports.len() + 16 {
            self.channels.retain(|c| c.strong_count() > 0);
        }
        let (a, b) = Port::pair();
        self.channels.push(Arc::downgrade(&a.channel));
        (a, b)
    }

    pub fn ready(&self) -> bool {
        !lock(&self.inbox.ready).is_empty()
    }

    fn next_message(&mut self) -> Option<(u32, Message)> {
        loop {
            let id = lock(&self.inbox.ready).pop_front()?;
            // (nothing if the port was closed or moved since)
            if let Some(m) = self.ports.get(&id).and_then(Port::take) {
                return Some((id, m));
            }
        }
    }
}

impl Drop for Messaging {
    fn drop(&mut self) {
        for c in self.channels.iter().filter_map(Weak::upgrade) {
            c.empty();
        }
    }
}

// ------------------------------------------------------------ BroadcastChannel

type Listeners = HashMap<String, Vec<(u64, Port)>>;

/// Every open BroadcastChannel by origin and name: a number of its own and
/// the port that leads to it.
static BROADCAST: Mutex<Option<Listeners>> = Mutex::new(None);

fn with_listeners<R>(key: &str, f: impl FnOnce(&mut Vec<(u64, Port)>) -> R) -> R {
    let mut map = lock(&BROADCAST);
    let map = map.get_or_insert_default();
    let list = map.entry(key.to_string()).or_default();
    list.retain(|(_, p)| !lock(&p.channel.0)[1 - p.side].gone);
    let r = f(list);
    if list.is_empty() {
        map.remove(key);
    }
    r
}

// ------------------------------------------------------------ natives

fn port_id(vm: &mut Vm, v: &Value) -> Result<u32, Value> {
    Ok(vm.to_number(v)? as u32)
}

/// `cloneHooks(describe, revive)`: see [`Hooks`].
pub(crate) fn n_clone_hooks(vm: &mut Vm, c: &Call) -> JsResult {
    if let (Value::Obj(describe), Value::Obj(revive)) = (c.arg(0), c.arg(1)) {
        vm.persist(c.arg(0));
        vm.persist(c.arg(1));
        host(vm).clone_hooks = Some(Hooks { describe, revive });
    }
    Ok(Value::Undefined)
}

/// `clone(value, transfer) -> value`
pub(crate) fn n_clone(vm: &mut Vm, c: &Call) -> JsResult {
    let transfer = vm.array_items(&c.arg(1));
    let m = serialize(vm, &c.arg(0), &transfer, None)?;
    Ok(deserialize(vm, m)?.0)
}

/// `portPair() -> [id, id]`: the two ends of a new channel.
pub(crate) fn n_port_pair(vm: &mut Vm, _: &Call) -> JsResult {
    let m = &mut host(vm).messaging;
    if m.ports.len() + 2 > MAX_PORTS {
        return vm.throw(kelp::ErrKind::Range, "Too many message ports");
    }
    let (a, b) = m.pair();
    let ids = [m.insert(a), m.insert(b)].map(|id| Value::Num(id as f64));
    Ok(Value::Obj(vm.new_array(ids.to_vec())))
}

/// `portPost(id, value, transfer)`
pub(crate) fn n_port_post(vm: &mut Vm, c: &Call) -> JsResult {
    let id = port_id(vm, &c.arg(0))?;
    let transfer = vm.array_items(&c.arg(2));
    let m = serialize(vm, &c.arg(1), &transfer, Some(id))?;
    if cs_mem::over_budget() {
        discard([m]);
        return vm.throw(
            kelp::ErrKind::Range,
            "Out of memory: too many messages wait",
        );
    }
    if let Some(p) = host(vm).messaging.ports.get(&id) {
        p.post(m);
    }
    Ok(Value::Undefined)
}

/// `portStart(id)`: deliver what arrives.
pub(crate) fn n_port_start(vm: &mut Vm, c: &Call) -> JsResult {
    let id = port_id(vm, &c.arg(0))?;
    let m = &host(vm).messaging;
    if let Some(p) = m.ports.get(&id) {
        p.start(&m.inbox, id);
    }
    Ok(Value::Undefined)
}

/// `portClose(id)`
pub(crate) fn n_port_close(vm: &mut Vm, c: &Call) -> JsResult {
    let id = port_id(vm, &c.arg(0))?;
    host(vm).messaging.ports.remove(&id);
    Ok(Value::Undefined)
}

/// The key of channel `name` for this page's origin. (Private tabs have
/// storage of their own, and channels of their own with it.)
fn broadcast_key(vm: &mut Vm, name: &Value) -> Result<String, Value> {
    let name = vm.to_string(name)?.to_rust();
    let st = host(vm);
    let apart = st
        .env
        .as_ref()
        .map_or(0, |e| Arc::as_ptr(&e.storage) as usize);
    let page = st.page.as_ref().map(|p| &p.origin);
    match page.and_then(Origin::storage_key) {
        Some(o) if !o.starts_with("file:") => Ok(format!("{apart:x} {o} {name}")),
        // an opaque origin is alone with itself
        _ => Ok(format!(
            "null {:p} {name}",
            Arc::as_ptr(&host(vm).messaging.inbox)
        )),
    }
}

/// `broadcastOpen(name) -> [number, id]`: join a channel; messages come to
/// port `id`.
pub(crate) fn n_broadcast_open(vm: &mut Vm, c: &Call) -> JsResult {
    let key = broadcast_key(vm, &c.arg(0))?;
    let m = &mut host(vm).messaging;
    if m.ports.len() >= MAX_PORTS {
        return vm.throw(kelp::ErrKind::Range, "Too many message ports");
    }
    let (mine, theirs) = m.pair();
    let id = m.insert(mine);
    let number = with_listeners(&key, |list| {
        let n = list.last().map_or(1, |l| l.0 + 1);
        list.push((n, theirs));
        n
    });
    let out = vec![Value::Num(number as f64), Value::Num(id as f64)];
    Ok(Value::Obj(vm.new_array(out)))
}

/// `broadcastPost(name, number, value)`: to everyone else on the channel.
pub(crate) fn n_broadcast_post(vm: &mut Vm, c: &Call) -> JsResult {
    let key = broadcast_key(vm, &c.arg(0))?;
    let number = vm.to_number(&c.arg(1))? as u64;
    let m = serialize(vm, &c.arg(2), &[], None)?;
    with_listeners(&key, |list| {
        for (_, p) in list.iter().filter(|l| l.0 != number) {
            if cs_mem::over_budget() {
                break;
            }
            p.post(m.copy());
        }
    });
    Ok(Value::Undefined)
}

// ------------------------------------------------------------ delivery

impl Js {
    pub fn messages_ready(&self) -> bool {
        self.vm
            .host
            .data
            .as_ref()
            .and_then(|d| d.downcast_ref::<super::HostState>())
            .is_some_and(|st| st.messaging.ready())
    }

    /// The value and the ports of a message; undefined and null if it can't
    /// be read (`messageerror`).
    pub(super) fn read_message(&mut self, m: Message) -> [Value; 2] {
        match deserialize(&mut self.vm, m) {
            Ok((v, ports)) => [v, Value::Obj(self.vm.new_array(ports))],
            Err(_) => [Value::Undefined, Value::Null],
        }
    }

    /// Deliver one message, as a task of its own; false if there was none.
    pub fn deliver_message(&mut self) -> bool {
        let Some((id, m)) = host(&mut self.vm).messaging.next_message() else {
            return false;
        };
        self.start_task();
        let [data, ports] = self.read_message(m);
        let args = [Value::Num(id as f64), data, ports];
        let f = Value::Obj(self.hooks.message);
        self.call_hook(f, &args, "message");
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A chain of ports, each waiting in the queue of the next.
    #[test]
    fn long_chains_of_ports_drop_without_recursion() {
        for keep in [false, true] {
            let mut ends = Vec::new();
            let mut last = Port::pair().0;
            for _ in 0..100_000 {
                let (a, b) = Port::pair();
                let mut m = Message::default();
                m.carry(last);
                assert!(a.post(m));
                last = b;
                if keep {
                    ends.push(a);
                }
            }
            drop(last);
        }
    }
}
