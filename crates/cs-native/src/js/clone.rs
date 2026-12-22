//! The structured clone algorithm: a script value written out as a
//! [`Message`] that another realm, maybe on another thread, can read.
//!
//! A message is a flat list of [`Node`]s in depth-first order, so values
//! nested however deep need no recursion here or when they are dropped.
//! Objects are numbered as they appear; [`Node::Seen`] refers back to one.
//! What only dom.js knows (Blob, DOMException, ports) goes through the two
//! functions it registers with `cloneHooks`.

use std::collections::HashMap;

use kelp::bigint::BigInt;
use kelp::binary::{Buffer, DataView, TaKind, TypedArray};
use kelp::object::{Prop, Slot, WC, WEC};
use kelp::{ErrKind, JsStr, Kind, ObjRef, Object, PropKey, Value, Vm};

use super::host;
use super::messaging::Port;
use super::natives::{dom_err, release, retain};

type Units = Box<[u16]>;

#[derive(Clone)]
enum Node {
    Undefined,
    Null,
    Bool(bool),
    Num(f64),
    Str(Units),
    BigInt(BigInt),
    /// The object with this number.
    Seen(u32),
    // Objects from here on; each takes the next number.
    BoolObj(bool),
    NumObj(f64),
    StrObj(Units),
    BigIntObj(BigInt),
    Date(f64),
    RegExp(Units, Units),
    /// A cause follows like a property, up to `End`.
    Error {
        name: &'static str,
        message: Option<Units>,
        stack: Option<Units>,
        cause: bool,
    },
    /// The bytes and the maximum length of a resizable buffer.
    Buffer(Vec<u8>, Option<usize>),
    /// A typed array, or with `None` a DataView: offset and length
    /// (`None` follows the buffer). Its buffer comes next.
    View(Option<TaKind>, usize, Option<usize>),
    /// An object of dom.js: this many primitives describe it.
    Platform(u32),
    // Containers: their contents up to `End`.
    Object,
    Array(u32),
    Map,
    Set,
    /// The name of the property whose value comes next.
    Key(Units),
    Index(u32),
    End,
}

/// Something moved rather than copied.
enum Transfer {
    Buffer(Vec<u8>, Option<usize>),
    Port(Port),
}

/// A serialized value and what was transferred with it.
#[derive(Default)]
pub(crate) struct Message {
    nodes: Vec<Node>,
    transfers: Vec<Transfer>,
}

impl Message {
    /// The same value once more (without what was transferred).
    pub fn copy(&self) -> Message {
        Message {
            nodes: self.nodes.clone(),
            transfers: Vec::new(),
        }
    }

    /// About how much memory it takes.
    pub fn bytes(&self) -> usize {
        let nodes = self.nodes.iter().map(|n| match n {
            Node::Str(u) | Node::StrObj(u) | Node::Key(u) => 2 * u.len(),
            Node::RegExp(a, b) => 2 * (a.len() + b.len()),
            Node::Buffer(b, _) => b.len(),
            Node::BigInt(b) | Node::BigIntObj(b) => b.bit_len() as usize / 8,
            Node::Error { message, stack, .. } => {
                2 * [message, stack]
                    .into_iter()
                    .flatten()
                    .map(|u| u.len())
                    .sum::<usize>()
            }
            _ => 0,
        });
        let moved = self.transfers.iter().map(|t| match t {
            Transfer::Buffer(b, _) => b.len(),
            Transfer::Port(_) => 0,
        });
        nodes.chain(moved).sum::<usize>() + std::mem::size_of_val(&self.nodes[..])
    }

    #[cfg(test)]
    pub fn carry(&mut self, p: Port) {
        self.transfers.push(Transfer::Port(p));
    }
}

/// The functions of dom.js behind [`Node::Platform`] and ports.
#[derive(Clone, Copy)]
pub(crate) struct Hooks {
    /// `(object) -> undefined | [tag, ...primitives]`, or throws; a port
    /// gives its id (a number).
    pub describe: ObjRef,
    /// `(tag, ...primitives) -> object`; `("MessagePort", id)` for a port.
    pub revive: ObjRef,
}

fn no_clone(vm: &mut Vm, v: &Value) -> Value {
    let what = match v {
        Value::Sym(_) => "a Symbol".into(),
        v => vm.describe(v),
    };
    dom_err(
        vm,
        "DataCloneError",
        &format!("{what} could not be cloned."),
    )
}

fn units(s: &JsStr) -> Units {
    s.units().into()
}

fn js_str(u: Units) -> JsStr {
    JsStr::from_units(u.into_vec())
}

/// An array that keeps the objects of one clone alive.
struct Roots(ObjRef, u32);

impl Roots {
    fn new(vm: &mut Vm) -> Roots {
        let a = vm.new_array(Vec::new());
        Roots(a, retain(vm, a))
    }

    fn items(self_: ObjRef, vm: &mut Vm) -> &mut Vec<Value> {
        match &mut vm.heap.get_mut(self_).kind {
            Kind::Array(v) => v,
            _ => unreachable!("no script sees this array"),
        }
    }

    fn push(&self, vm: &mut Vm, v: Value) {
        Self::items(self.0, vm).push(v);
    }
}

/// A container being written.
enum Frame {
    /// The elements of a plain dense array.
    Items(ObjRef, u32, u32),
    Props(ObjRef, std::vec::IntoIter<PropKey>),
    /// Keys and values of a Map, or members of a Set, copied to an array
    /// first (reading them may run getters that change the collection).
    Entries(ObjRef, usize),
}

struct Writer {
    seen: HashMap<ObjRef, u32>,
    roots: Roots,
    frames: Vec<Frame>,
    nodes: Vec<Node>,
    hooks: Option<Hooks>,
}

/// Serialize `v`, moving the objects in `transfer` (StructuredSerialize-
/// WithTransfer). `through`: the port the message goes through.
pub(crate) fn serialize(
    vm: &mut Vm,
    v: &Value,
    transfer: &[Value],
    through: Option<u32>,
) -> Result<Message, Value> {
    let roots = Roots::new(vm);
    let pid = roots.1;
    let hooks = host(vm).clone_hooks;
    let mut w = Writer {
        seen: HashMap::new(),
        roots,
        frames: Vec::new(),
        nodes: Vec::new(),
        hooks,
    };
    let r = w.run(vm, v, transfer, through);
    release(vm, pid);
    r
}

impl Writer {
    fn number(&mut self, vm: &mut Vm, o: ObjRef) {
        self.seen.insert(o, self.seen.len() as u32);
        self.roots.push(vm, Value::Obj(o));
    }

    fn run(
        &mut self,
        vm: &mut Vm,
        v: &Value,
        transfer: &[Value],
        through: Option<u32>,
    ) -> Result<Message, Value> {
        let mut ports = Vec::new();
        for t in transfer {
            let o = match t {
                Value::Obj(o) if !self.seen.contains_key(o) => *o,
                Value::Obj(_) => {
                    return Err(dom_err(
                        vm,
                        "DataCloneError",
                        "An object appears twice in the transfer list.",
                    ))
                }
                _ => return vm.type_error("A value in the transfer list is not an object."),
            };
            let ok = match &vm.heap.get(o).kind {
                Kind::ArrayBuffer(b) => !b.detached,
                _ => match self.describe(vm, t)? {
                    Value::Num(id) => {
                        let id = id as u32;
                        ports.push(id);
                        through != Some(id) && host(vm).messaging.has(id)
                    }
                    _ => false,
                },
            };
            if !ok {
                return Err(dom_err(
                    vm,
                    "DataCloneError",
                    "A value in the transfer list can't be transferred.",
                ));
            }
            self.number(vm, o);
        }
        self.value(vm, v)?;
        while let Some(frame) = self.frames.last_mut() {
            vm.tick()?;
            let next = match frame {
                Frame::Items(o, i, n) => {
                    let (o, k) = (*o, *i);
                    *i += 1;
                    if k >= *n {
                        None
                    } else {
                        let item = match &vm.heap.get(o).kind {
                            Kind::Array(v) => v.get(k as usize).cloned(),
                            _ => None,
                        };
                        let item = match item {
                            Some(Value::Empty) | None => {
                                let key = PropKey::index(k);
                                if !vm.has_own(o, &key) {
                                    continue;
                                }
                                vm.get_prop(o, &key, &Value::Obj(o))?
                            }
                            Some(v) => v,
                        };
                        self.nodes.push(Node::Index(k));
                        Some(item)
                    }
                }
                Frame::Props(o, keys) => match keys.next() {
                    None => None,
                    Some(key) => {
                        let o = *o;
                        if !vm.has_own(o, &key) {
                            continue;
                        }
                        let item = vm.get_prop(o, &key, &Value::Obj(o))?;
                        self.nodes.push(match (key.as_index(), key.as_str()) {
                            (Some(i), _) => Node::Index(i),
                            (None, Some(s)) => Node::Key(units(s)),
                            (None, None) => continue,
                        });
                        Some(item)
                    }
                },
                Frame::Entries(list, i) => {
                    *i += 1;
                    Roots::items(*list, vm).get(*i - 1).cloned()
                }
            };
            match next {
                Some(v) => self.value(vm, &v)?,
                None => {
                    self.nodes.push(Node::End);
                    self.frames.pop();
                }
            }
        }
        // nothing moves unless everything can
        for t in transfer {
            if vm.is_array_buffer(t).is_some_and(|b| vm.buf(b).detached) {
                return Err(dom_err(vm, "DataCloneError", "An ArrayBuffer is detached."));
            }
        }
        let mut ports = ports.into_iter();
        let mut transfers = Vec::new();
        for t in transfer {
            if let Some(b) = vm.is_array_buffer(t) {
                let buf = vm.buf_mut(b);
                buf.detached = true;
                transfers.push(Transfer::Buffer(std::mem::take(&mut buf.data), buf.max_len));
            } else if let Some(port) = ports.next().and_then(|id| host(vm).messaging.take(id)) {
                transfers.push(Transfer::Port(port));
            }
        }
        Ok(Message {
            nodes: std::mem::take(&mut self.nodes),
            transfers,
        })
    }

    fn describe(&self, vm: &mut Vm, v: &Value) -> Result<Value, Value> {
        match self.hooks {
            Some(h) => vm.call(
                &Value::Obj(h.describe),
                Value::Undefined,
                std::slice::from_ref(v),
            ),
            None => Ok(Value::Undefined),
        }
    }

    /// Write `v`; a container's contents follow in a frame.
    fn value(&mut self, vm: &mut Vm, v: &Value) -> Result<(), Value> {
        let o = match v {
            Value::Undefined | Value::Empty => return self.push(Node::Undefined),
            Value::Null => return self.push(Node::Null),
            Value::Bool(b) => return self.push(Node::Bool(*b)),
            Value::Num(n) => return self.push(Node::Num(*n)),
            Value::Str(s) => return self.push(Node::Str(units(s))),
            Value::BigInt(b) => return self.push(Node::BigInt((**b).clone())),
            Value::Sym(_) => return Err(no_clone(vm, v)),
            Value::Obj(o) => *o,
        };
        if let Some(&n) = self.seen.get(&o) {
            return self.push(Node::Seen(n));
        }
        self.number(vm, o);
        let mut frame = None;
        let node = match &vm.heap.get(o).kind {
            Kind::Boolean(b) => Node::BoolObj(*b),
            Kind::Number(n) => Node::NumObj(*n),
            Kind::String(s) => Node::StrObj(units(s)),
            Kind::BigInt(b) => Node::BigIntObj((**b).clone()),
            Kind::Date(t) => Node::Date(*t),
            Kind::RegExp(r) => Node::RegExp(units(&r.source), units(&r.flags)),
            Kind::ArrayBuffer(b) if !b.detached => {
                let (n, max) = (b.data.len(), b.max_len);
                vm.check_buffer_alloc(n)?;
                Node::Buffer(vm.buf(o).data.clone(), max)
            }
            Kind::TypedArray(t) => {
                let t = TypedArray { ..**t };
                if vm.ta_len(&t).is_none() {
                    return Err(no_clone(vm, v));
                }
                return self.view(vm, Some(t.kind), t.buffer, t.byte_offset, t.length);
            }
            Kind::DataView(d) => {
                let d = DataView { ..**d };
                if vm.dv_len(&d).is_none() {
                    return Err(no_clone(vm, v));
                }
                return self.view(vm, None, d.buffer, d.byte_offset, d.byte_length);
            }
            Kind::Map(m) | Kind::Set(m) => {
                let map = matches!(&vm.heap.get(o).kind, Kind::Map(_));
                let mut list = Vec::new();
                for (k, v) in m.entries.iter().flatten() {
                    list.push(k.clone());
                    if map {
                        list.push(v.clone());
                    }
                }
                let list = vm.new_array(list);
                self.roots.push(vm, Value::Obj(list));
                frame = Some(Frame::Entries(list, 0));
                if map {
                    Node::Map
                } else {
                    Node::Set
                }
            }
            Kind::Array(items) => {
                let n = items.len() as u32;
                let len = vm.names.length.clone();
                let len = match vm.get_prop(o, &len, v)? {
                    Value::Num(l) => l as u32,
                    _ => n,
                };
                frame = Some(if len == n && vm.heap.get(o).props.is_empty() {
                    Frame::Items(o, 0, n)
                } else {
                    self.props(vm, o)?
                });
                Node::Array(len)
            }
            Kind::Ordinary | Kind::Arguments(_) | Kind::Error => {
                let error = matches!(vm.heap.get(o).kind, Kind::Error);
                let proto = vm.heap.get(o).proto;
                if proto.is_some() && proto != Some(vm.realm.object_proto) {
                    let d = self.describe(vm, v)?;
                    match d {
                        Value::Undefined => {}
                        Value::Obj(_) => return self.platform(vm, &d),
                        // (a port that isn't transferred)
                        _ => return Err(no_clone(vm, v)),
                    }
                }
                if error {
                    let (node, cause) = self.error(vm, o)?;
                    frame = cause;
                    node
                } else {
                    frame = Some(self.props(vm, o)?);
                    Node::Object
                }
            }
            _ => return Err(no_clone(vm, v)),
        };
        self.nodes.push(node);
        self.frames.extend(frame);
        Ok(())
    }

    fn push(&mut self, n: Node) -> Result<(), Value> {
        self.nodes.push(n);
        Ok(())
    }

    fn props(&self, vm: &mut Vm, o: ObjRef) -> Result<Frame, Value> {
        let mut keys = vm.own_keys(o)?;
        keys.retain(|k| {
            matches!(k, PropKey::Str(_)) && vm.get_own(o, k).is_some_and(|p| p.enumerable())
        });
        Ok(Frame::Props(o, keys.into_iter()))
    }

    fn view(
        &mut self,
        vm: &mut Vm,
        kind: Option<TaKind>,
        buffer: ObjRef,
        offset: usize,
        length: Option<usize>,
    ) -> Result<(), Value> {
        self.nodes.push(Node::View(kind, offset, length));
        self.value(vm, &Value::Obj(buffer))
    }

    fn platform(&mut self, vm: &mut Vm, d: &Value) -> Result<(), Value> {
        let parts = vm.array_items(d);
        self.nodes.push(Node::Platform(parts.len() as u32));
        for p in &parts {
            // (objects can't nest here, but for the pixels of an ImageData)
            if let Value::Obj(o) = p {
                if !matches!(vm.heap.get(*o).kind, Kind::TypedArray(_)) {
                    return Err(no_clone(vm, p));
                }
            }
            self.value(vm, p)?;
        }
        Ok(())
    }

    fn error(&mut self, vm: &mut Vm, o: ObjRef) -> Result<(Node, Option<Frame>), Value> {
        const NAMES: [&str; 7] = [
            "Error",
            "EvalError",
            "RangeError",
            "ReferenceError",
            "SyntaxError",
            "TypeError",
            "URIError",
        ];
        let v = Value::Obj(o);
        let name = vm.get_str(&v, "name")?;
        let name = vm.to_string(&name)?.to_rust();
        let own = |vm: &mut Vm, key: PropKey| match vm.get_own(o, &key) {
            Some(Prop {
                slot: Slot::Data(v),
                ..
            }) => Some(v),
            _ => None,
        };
        let key = vm.names.message.clone();
        let message = match own(vm, key) {
            Some(m) => Some(units(&vm.to_string(&m)?)),
            None => None,
        };
        let key = vm.names.stack.clone();
        let stack = match own(vm, key) {
            Some(Value::Str(s)) => Some(units(&s)),
            _ => None,
        };
        let key = vm.names.cause.clone();
        let cause = own(vm, key.clone()).map(|_| Frame::Props(o, vec![key].into_iter()));
        let node = Node::Error {
            name: NAMES
                .iter()
                .find(|n| **n == name)
                .copied()
                .unwrap_or("Error"),
            message,
            stack,
            cause: cause.is_some(),
        };
        Ok((node, cause))
    }
}

/// A container being read, with the key whose value comes next.
enum Open {
    /// (and the attributes of its properties)
    Object(ObjRef, Option<PropKey>, u8),
    Map(ObjRef, Option<Value>),
    Set(ObjRef),
    /// Primitives still to come and those already there.
    Platform(u32, Vec<Value>),
    View(ObjRef, Option<TaKind>, usize, Option<usize>),
}

/// Read a message in this realm: the value, and the ports that came with
/// it. Runs no script of the page.
pub(crate) fn deserialize(vm: &mut Vm, m: Message) -> Result<(Value, Vec<Value>), Value> {
    let roots = Roots::new(vm);
    let pid = roots.1;
    let r = read(vm, m, &roots);
    release(vm, pid);
    r
}

fn read(vm: &mut Vm, m: Message, roots: &Roots) -> Result<(Value, Vec<Value>), Value> {
    let hooks = host(vm).clone_hooks;
    let revive = |vm: &mut Vm, args: &[Value]| match hooks {
        Some(h) => vm.call(&Value::Obj(h.revive), Value::Undefined, args),
        None => vm.type_error("This realm has no platform objects"),
    };
    let mut ports = Vec::new();
    for t in m.transfers {
        let v = match t {
            Transfer::Buffer(data, max_len) => new_buffer(vm, data, max_len)?,
            Transfer::Port(p) => {
                let id = host(vm).messaging.insert(p);
                let port = revive(vm, &[Value::str("MessagePort"), Value::Num(id as f64)])?;
                ports.push(port.clone());
                port
            }
        };
        roots.push(vm, v);
    }
    let mut open: Vec<Open> = Vec::new();
    let mut result = Value::Undefined;
    for node in m.nodes {
        vm.tick()?;
        let mut container = None;
        let plain = |vm: &mut Vm, proto: ObjRef, kind: Kind| {
            Value::Obj(vm.alloc(Object::new(Some(proto), kind)))
        };
        let v = match node {
            Node::Undefined => Value::Undefined,
            Node::Null => Value::Null,
            Node::Bool(b) => Value::Bool(b),
            Node::Num(n) => Value::Num(n),
            Node::Str(s) => Value::Str(js_str(s)),
            Node::BigInt(b) => Value::BigInt(b.into()),
            Node::Seen(n) => Roots::items(roots.0, vm)
                .get(n as usize)
                .cloned()
                .unwrap_or(Value::Undefined),
            Node::Key(k) => {
                if let Some(Open::Object(_, key, _)) = open.last_mut() {
                    *key = Some(PropKey::Str(js_str(k)));
                }
                continue;
            }
            Node::Index(i) => {
                if let Some(Open::Object(_, key, _)) = open.last_mut() {
                    *key = Some(PropKey::index(i));
                }
                continue;
            }
            Node::End => {
                open.pop();
                continue;
            }
            Node::Platform(n) => {
                // its place among the numbers until it is made
                roots.push(vm, Value::Undefined);
                open.push(Open::Platform(n, Vec::new()));
                continue;
            }
            Node::View(kind, offset, length) => {
                let o = vm.new_object();
                roots.push(vm, Value::Obj(o));
                open.push(Open::View(o, kind, offset, length));
                continue;
            }
            object => {
                let v = match object {
                    Node::BoolObj(b) => plain(vm, vm.realm.boolean_proto, Kind::Boolean(b)),
                    Node::NumObj(n) => plain(vm, vm.realm.number_proto, Kind::Number(n)),
                    Node::StrObj(s) => plain(vm, vm.realm.string_proto, Kind::String(js_str(s))),
                    Node::BigIntObj(b) => plain(vm, vm.realm.bigint_proto, Kind::BigInt(b.into())),
                    Node::Date(t) => plain(vm, vm.realm.date_proto, Kind::Date(t)),
                    Node::RegExp(source, flags) => Value::Obj(kelp::regexp::new_regexp(
                        vm,
                        js_str(source),
                        js_str(flags),
                        None,
                    )?),
                    Node::Error {
                        name,
                        message,
                        stack,
                        cause,
                    } => {
                        let e = new_error(vm, name, message, stack);
                        if cause {
                            container = e.as_obj().map(|o| Open::Object(o, None, WC));
                        }
                        e
                    }
                    Node::Buffer(data, max_len) => new_buffer(vm, data, max_len)?,
                    Node::Array(len) => {
                        let a = vm.new_array(Vec::new());
                        let length = vm.names.length.clone();
                        vm.put(&Value::Obj(a), length, Value::Num(len as f64), true)?;
                        container = Some(Open::Object(a, None, WEC));
                        Value::Obj(a)
                    }
                    Node::Map => {
                        let v = plain(vm, vm.realm.map_proto, Kind::Map(Box::default()));
                        container = v.as_obj().map(|o| Open::Map(o, None));
                        v
                    }
                    Node::Set => {
                        let v = plain(vm, vm.realm.set_proto, Kind::Set(Box::default()));
                        container = v.as_obj().map(Open::Set);
                        v
                    }
                    _ => {
                        let o = vm.new_object();
                        container = Some(Open::Object(o, None, WEC));
                        Value::Obj(o)
                    }
                };
                roots.push(vm, v.clone());
                v
            }
        };
        let mut v = Some(v);
        // a view or platform object is a value once its last part is there
        while let Some(value) = v.take() {
            match open.last_mut() {
                None => result = value,
                Some(Open::Object(o, key, flags)) => {
                    if let Some(k) = key.take() {
                        let (o, flags) = (*o, *flags);
                        vm.define_own(o, k, Prop::data(value, flags));
                    }
                }
                Some(Open::Map(o, key)) => match key.take() {
                    None => *key = Some(value),
                    Some(k) => {
                        if let Kind::Map(m) = &mut vm.heap.get_mut(*o).kind {
                            m.set(k, value);
                        }
                    }
                },
                Some(Open::Set(o)) => {
                    if let Kind::Set(m) = &mut vm.heap.get_mut(*o).kind {
                        m.set(value, Value::Undefined);
                    }
                }
                Some(Open::Platform(n, parts)) => {
                    parts.push(value);
                    if parts.len() == *n as usize {
                        let parts = std::mem::take(parts);
                        // (the last number given: the parts have none)
                        let at = Roots::items(roots.0, vm).len() - 1;
                        let made = revive(vm, &parts)?;
                        Roots::items(roots.0, vm)[at] = made.clone();
                        open.pop();
                        v = Some(made);
                    }
                }
                Some(Open::View(o, kind, offset, length)) => {
                    let (o, kind, offset, length) = (*o, *kind, *offset, *length);
                    let Some(buffer) = vm.is_array_buffer(&value) else {
                        return vm.throw(ErrKind::Type, "The buffer of a view is missing");
                    };
                    let (proto, kind) = match kind {
                        Some(kind) => (
                            vm.ta_proto(kind),
                            Kind::TypedArray(Box::new(TypedArray {
                                kind,
                                buffer,
                                byte_offset: offset,
                                length,
                            })),
                        ),
                        None => (
                            vm.realm.dataview_proto,
                            Kind::DataView(Box::new(DataView {
                                buffer,
                                byte_offset: offset,
                                byte_length: length,
                            })),
                        ),
                    };
                    *vm.heap.get_mut(o) = Object::new(Some(proto), kind);
                    open.pop();
                    v = Some(Value::Obj(o));
                }
            }
        }
        open.extend(container);
    }
    Ok((result, ports))
}

fn new_buffer(vm: &mut Vm, data: Vec<u8>, max_len: Option<usize>) -> Result<Value, Value> {
    vm.check_buffer_alloc(max_len.unwrap_or(0))?;
    let proto = vm.realm.arraybuffer_proto;
    let kind = Kind::ArrayBuffer(Box::new(Buffer {
        data,
        detached: false,
        max_len,
    }));
    Ok(Value::Obj(vm.alloc(Object::new(Some(proto), kind))))
}

fn new_error(vm: &mut Vm, name: &str, message: Option<Units>, stack: Option<Units>) -> Value {
    let proto = match name {
        "EvalError" => vm.realm.eval_error_proto,
        "RangeError" => vm.realm.range_error_proto,
        "ReferenceError" => vm.realm.reference_error_proto,
        "SyntaxError" => vm.realm.syntax_error_proto,
        "TypeError" => vm.realm.type_error_proto,
        "URIError" => vm.realm.uri_error_proto,
        _ => vm.realm.error_proto,
    };
    let mut e = Object::new(Some(proto), Kind::Error);
    let names = [vm.names.message.clone(), vm.names.stack.clone()];
    for (key, text) in names.into_iter().zip([message, stack]) {
        if let Some(t) = text {
            e.props.insert(key, Prop::data(Value::Str(js_str(t)), WC));
        }
    }
    Value::Obj(vm.alloc(e))
}
