//! Objects, properties and the garbage-collected heap.
//!
//! Objects live in an arena (`Vec<Option<Object>>`) and refer to each
//! other by index ([`ObjRef`]), so there is no `unsafe` and no reference
//! counting cycles. Collection is mark-and-sweep from an explicit root set,
//! run only at VM safepoints.

use crate::fxhash::FxHashMap;
use std::any::Any;
use std::rc::Rc;

use crate::bytecode::Code;
use crate::value::{JsStr, ObjRef, PropKey, Sym, Value};
use crate::vm::{NativeFn, SavedFrame};

pub const WRITABLE: u8 = 1;
pub const ENUMERABLE: u8 = 2;
pub const CONFIGURABLE: u8 = 4;
/// Ordinary data property created by assignment.
pub const WEC: u8 = 7;
/// Built-in methods: writable, configurable, not enumerable.
pub const WC: u8 = 5;

#[derive(Clone, Debug)]
pub enum Slot {
    Data(Value),
    Accessor(Option<ObjRef>, Option<ObjRef>),
}

#[derive(Clone, Debug)]
pub struct Prop {
    pub slot: Slot,
    pub flags: u8,
}

impl Prop {
    pub fn data(v: Value, flags: u8) -> Prop {
        Prop {
            slot: Slot::Data(v),
            flags,
        }
    }
    pub fn writable(&self) -> bool {
        self.flags & WRITABLE != 0
    }
    pub fn enumerable(&self) -> bool {
        self.flags & ENUMERABLE != 0
    }
    pub fn configurable(&self) -> bool {
        self.flags & CONFIGURABLE != 0
    }
}

/// Insertion-ordered property storage.
#[derive(Default, Debug)]
pub struct PropMap {
    keys: Vec<PropKey>,
    vals: Vec<Prop>,
    index: Option<FxHashMap<PropKey, u32>>,
}

const INDEX_AT: usize = 12;

impl PropMap {
    pub fn len(&self) -> usize {
        self.keys.len()
    }
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
    fn find(&self, k: &PropKey) -> Option<usize> {
        match &self.index {
            Some(ix) => ix.get(k).map(|i| *i as usize),
            None => self.keys.iter().position(|x| x == k),
        }
    }
    pub fn get(&self, k: &PropKey) -> Option<&Prop> {
        self.find(k).map(|i| &self.vals[i])
    }
    pub fn position(&self, k: &PropKey) -> Option<usize> {
        self.find(k)
    }
    pub fn key_at(&self, i: usize) -> Option<&PropKey> {
        self.keys.get(i)
    }
    pub fn at_mut(&mut self, i: usize) -> &mut Prop {
        &mut self.vals[i]
    }
    pub fn at(&self, i: usize) -> &Prop {
        &self.vals[i]
    }
    pub fn get_mut(&mut self, k: &PropKey) -> Option<&mut Prop> {
        self.find(k).map(move |i| &mut self.vals[i])
    }
    pub fn contains(&self, k: &PropKey) -> bool {
        self.find(k).is_some()
    }
    pub fn insert(&mut self, k: PropKey, p: Prop) {
        if let Some(i) = self.find(&k) {
            self.vals[i] = p;
            return;
        }
        if let Some(ix) = &mut self.index {
            ix.insert(k.clone(), self.keys.len() as u32);
        } else if self.keys.len() + 1 >= INDEX_AT {
            let mut ix: FxHashMap<PropKey, u32> = self
                .keys
                .iter()
                .enumerate()
                .map(|(i, k)| (k.clone(), i as u32))
                .collect();
            ix.insert(k.clone(), self.keys.len() as u32);
            self.index = Some(ix);
        }
        self.keys.push(k);
        self.vals.push(p);
    }
    pub fn remove(&mut self, k: &PropKey) -> Option<Prop> {
        let i = self.find(k)?;
        self.keys.remove(i);
        let p = self.vals.remove(i);
        if self.index.is_some() {
            self.index = Some(
                self.keys
                    .iter()
                    .enumerate()
                    .map(|(i, k)| (k.clone(), i as u32))
                    .collect(),
            );
        }
        Some(p)
    }
    pub fn iter(&self) -> impl Iterator<Item = (&PropKey, &Prop)> {
        self.keys.iter().zip(self.vals.iter())
    }
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&PropKey, &mut Prop)> {
        self.keys.iter().zip(self.vals.iter_mut())
    }
    pub fn keys(&self) -> &[PropKey] {
        &self.keys
    }
}

/// A function object's compiled code and captured environment.
#[derive(Debug)]
pub struct Closure {
    pub code: Rc<Code>,
    pub env: Option<ObjRef>,
    /// `[[HomeObject]]` for `super` lookups.
    pub home: Option<ObjRef>,
    /// Class constructors: the instance field initializer. On that
    /// initializer: the object holding the class's private methods.
    pub fields: Option<ObjRef>,
    /// Arrow functions: lexical `this` and `new.target`.
    pub this_val: Option<Value>,
    pub new_target: Option<Value>,
}

pub struct Native {
    pub f: NativeFn,
    pub ctor: bool,
    pub data: Value,
}

impl std::fmt::Debug for Native {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Native")
    }
}

#[derive(Debug)]
pub struct Bound {
    pub target: ObjRef,
    pub this: Value,
    pub args: Vec<Value>,
}

/// Mapped `arguments`: index `i` is slot `slots[i]` of `env`.
#[derive(Debug)]
pub struct ArgMap {
    pub env: ObjRef,
    pub slots: Vec<Option<u16>>,
}

#[derive(Debug)]
pub struct Env {
    pub slots: Vec<Value>,
    pub parent: Option<ObjRef>,
}

/// Key for Map/Set (SameValueZero).
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum MapKey {
    Undefined,
    Null,
    Bool(bool),
    Num(u64),
    Str(JsStr),
    Sym(Sym),
    Obj(ObjRef),
    BigInt(std::rc::Rc<crate::bigint::BigInt>),
}

impl MapKey {
    pub fn of(v: &Value) -> MapKey {
        match v {
            Value::Undefined | Value::Empty => MapKey::Undefined,
            Value::Null => MapKey::Null,
            Value::Bool(b) => MapKey::Bool(*b),
            Value::Num(n) => {
                let n = if *n == 0.0 { 0.0 } else { *n };
                MapKey::Num(if n.is_nan() {
                    f64::NAN.to_bits()
                } else {
                    n.to_bits()
                })
            }
            Value::Str(s) => MapKey::Str(s.clone()),
            Value::Sym(s) => MapKey::Sym(s.clone()),
            Value::Obj(o) => MapKey::Obj(*o),
            Value::BigInt(b) => MapKey::BigInt(b.clone()),
        }
    }
}

/// Insertion-ordered hash map with stable positions (for live iterators).
#[derive(Default, Debug)]
pub struct OrderedMap {
    pub entries: Vec<Option<(Value, Value)>>,
    pub index: FxHashMap<MapKey, usize>,
    pub size: usize,
}

impl OrderedMap {
    pub fn get(&self, k: &Value) -> Option<&Value> {
        self.index
            .get(&MapKey::of(k))
            .and_then(|&i| self.entries[i].as_ref().map(|e| &e.1))
    }
    pub fn has(&self, k: &Value) -> bool {
        self.index.contains_key(&MapKey::of(k))
    }
    pub fn set(&mut self, k: Value, v: Value) {
        let mk = MapKey::of(&k);
        if let Some(&i) = self.index.get(&mk) {
            if let Some(e) = &mut self.entries[i] {
                e.1 = v;
            }
            return;
        }
        let k = if let Value::Num(n) = k {
            Value::Num(if n == 0.0 { 0.0 } else { n })
        } else {
            k
        };
        self.index.insert(mk, self.entries.len());
        self.entries.push(Some((k, v)));
        self.size += 1;
    }
    pub fn delete(&mut self, k: &Value) -> bool {
        match self.index.remove(&MapKey::of(k)) {
            Some(i) => {
                self.entries[i] = None;
                self.size -= 1;
                true
            }
            None => false,
        }
    }
    pub fn clear(&mut self) {
        for e in self.entries.iter_mut() {
            *e = None;
        }
        self.index.clear();
        self.size = 0;
    }
    /// Deleted entries leave holes (live iterators index into `entries`).
    pub fn holes(&self) -> usize {
        self.entries.len() - self.size
    }
    /// Remove the holes. Only valid when no iterator is positioned in it.
    pub fn compact(&mut self) {
        self.entries.retain(|e| e.is_some());
        self.index.clear();
        for (i, e) in self.entries.iter().enumerate() {
            if let Some((k, _)) = e {
                self.index.insert(MapKey::of(k), i);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromiseState {
    Pending,
    Fulfilled,
    Rejected,
}

#[derive(Clone, Debug)]
pub enum ReactionKind {
    /// then(onFulfilled, onRejected) with a derived promise capability.
    Then {
        handler: Option<Value>,
        capability: Option<(ObjRef, Value, Value)>,
    },
    /// Resume a suspended async function / await.
    Resume { coroutine: ObjRef },
    /// An async generator's `return(v)` awaiting `v`: a fulfilled `v`
    /// returns it (resuming the generator when `suspended` at a `yield`),
    /// a rejection throws it.
    ReturnAwait { coroutine: ObjRef, suspended: bool },
}

#[derive(Clone, Debug)]
pub struct Reaction {
    pub kind: ReactionKind,
}

#[derive(Debug)]
pub struct PromiseData {
    pub state: PromiseState,
    pub value: Value,
    pub on_fulfill: Vec<Reaction>,
    pub on_reject: Vec<Reaction>,
    pub handled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GenState {
    Start,
    Suspended,
    Running,
    Done,
}

#[derive(Debug)]
pub struct Generator {
    pub state: GenState,
    /// Async generators: suspended at an `await` (not a `yield`).
    pub awaiting: bool,
    pub frame: Option<SavedFrame>,
    /// Async functions/generators: the promise they settle.
    pub promise: Option<ObjRef>,
    pub is_async: bool,
    /// Async generators: queued requests (kind, value, capability).
    pub queue: std::collections::VecDeque<(u8, Value, ObjRef)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IterKind {
    Keys,
    Values,
    Entries,
}

#[derive(Debug)]
pub enum IterState {
    Array {
        obj: Value,
        idx: u32,
        kind: IterKind,
    },
    Str {
        s: JsStr,
        idx: usize,
    },
    Map {
        obj: ObjRef,
        idx: usize,
        kind: IterKind,
    },
    Set {
        obj: ObjRef,
        idx: usize,
        kind: IterKind,
    },
    ForIn {
        obj: ObjRef,
        keys: Vec<JsStr>,
        idx: usize,
    },
    /// An iterator record for the iteration protocol.
    Record {
        iter: Value,
        next: Value,
        done: bool,
    },
    /// An async iterator record (`for await`, async `yield*`).
    AsyncRecord {
        iter: Value,
        next: Value,
        done: bool,
    },
    RegExpStr {
        re: ObjRef,
        s: JsStr,
        global: bool,
        unicode: bool,
        done: bool,
    },
    Done,
}

/// Host-defined object data (DOM wrappers etc.).
pub trait HostData: Any {
    fn trace(&self, _out: &mut Vec<ObjRef>) {}
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
    fn class_name(&self) -> &'static str {
        "Object"
    }
    /// Named properties that override the prototype's (but not own
    /// properties), served by `Vm::named_get`.
    fn legacy_named(&self) -> bool {
        false
    }
}

/// A Proxy exotic object. Revoking clears `target` and `handler`;
/// `callable` and `ctor` are fixed when the proxy is made.
#[derive(Debug)]
pub struct ProxyData {
    pub target: Option<ObjRef>,
    pub handler: Option<ObjRef>,
    pub callable: bool,
    pub ctor: bool,
}

pub enum Kind {
    Ordinary,
    Array(Vec<Value>),
    Closure(Box<Closure>),
    Native(Box<Native>),
    Bound(Box<Bound>),
    Error,
    Boolean(bool),
    Number(f64),
    String(JsStr),
    Symbol(Sym),
    /// A BigInt wrapper (`Object(1n)`).
    BigInt(std::rc::Rc<crate::bigint::BigInt>),
    /// Sloppy functions with plain parameters alias them (`ArgMap`).
    Arguments(Option<Box<ArgMap>>),
    Env(Box<Env>),
    Date(f64),
    RegExp(Box<crate::regexp::RegExpObj>),
    Map(Box<OrderedMap>),
    Set(Box<OrderedMap>),
    WeakMap(Box<OrderedMap>),
    WeakSet(Box<OrderedMap>),
    Promise(Box<PromiseData>),
    Generator(Box<Generator>),
    Iter(Box<IterState>),
    ArrayBuffer(Box<crate::binary::Buffer>),
    /// An integer-indexed exotic object over an ArrayBuffer.
    TypedArray(Box<crate::binary::TypedArray>),
    DataView(Box<crate::binary::DataView>),
    /// WeakRef: the target, cleared when it is collected.
    WeakRef(Option<ObjRef>),
    Host(Box<dyn HostData>),
    /// A module namespace object (exports read live from the module).
    Namespace(u32),
    Proxy(Box<ProxyData>),
}

impl std::fmt::Debug for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", self.name())
    }
}

impl Kind {
    pub fn name(&self) -> &'static str {
        match self {
            Kind::Ordinary => "Object",
            Kind::Array(_) => "Array",
            Kind::Closure(_) | Kind::Native(_) | Kind::Bound(_) => "Function",
            Kind::Error => "Error",
            Kind::Boolean(_) => "Boolean",
            Kind::Number(_) => "Number",
            Kind::String(_) => "String",
            Kind::Symbol(_) => "Symbol",
            Kind::BigInt(_) => "BigInt",
            Kind::Arguments(_) => "Arguments",
            Kind::Env(_) => "Env",
            Kind::Date(_) => "Date",
            Kind::RegExp(_) => "RegExp",
            Kind::Map(_) => "Map",
            Kind::Set(_) => "Set",
            Kind::WeakMap(_) => "WeakMap",
            Kind::WeakSet(_) => "WeakSet",
            Kind::Promise(_) => "Promise",
            Kind::Generator(_) => "Generator",
            Kind::Iter(_) => "Iterator",
            Kind::ArrayBuffer(_) => "ArrayBuffer",
            Kind::TypedArray(t) => t.kind.name(),
            Kind::DataView(_) => "DataView",
            Kind::WeakRef(_) => "WeakRef",
            Kind::Host(h) => h.class_name(),
            Kind::Namespace(_) => "Module",
            Kind::Proxy(_) => "Object",
        }
    }
}

pub struct Object {
    pub proto: Option<ObjRef>,
    pub props: PropMap,
    pub kind: Kind,
    pub extensible: bool,
    /// Attribute flags of array elements (frozen/sealed arrays).
    pub elem_flags: u8,
    /// Arrays: `length` is not writable.
    pub len_ro: bool,
    /// Functions: `name`/`length`/`prototype` not yet materialized.
    pub lazy: bool,
}

impl Object {
    pub fn new(proto: Option<ObjRef>, kind: Kind) -> Object {
        Object {
            proto,
            props: PropMap::default(),
            kind,
            extensible: true,
            elem_flags: WEC,
            len_ro: false,
            lazy: false,
        }
    }

    pub fn is_callable(&self) -> bool {
        match &self.kind {
            Kind::Closure(_) | Kind::Native(_) | Kind::Bound(_) => true,
            Kind::Proxy(p) => p.callable,
            _ => false,
        }
    }

    fn trace(&self, out: &mut Vec<ObjRef>) {
        fn v(x: &Value, out: &mut Vec<ObjRef>) {
            if let Value::Obj(o) = x {
                out.push(*o);
            }
        }
        if let Some(p) = self.proto {
            out.push(p);
        }
        for (_, p) in self.props.iter() {
            match &p.slot {
                Slot::Data(x) => v(x, out),
                Slot::Accessor(g, s) => {
                    out.extend(g.iter().copied());
                    out.extend(s.iter().copied());
                }
            }
        }
        match &self.kind {
            Kind::Array(a) => a.iter().for_each(|x| v(x, out)),
            Kind::Closure(c) => {
                out.extend(c.env);
                out.extend(c.home);
                out.extend(c.fields);
                if let Some(t) = &c.this_val {
                    v(t, out);
                }
                if let Some(t) = &c.new_target {
                    v(t, out);
                }
            }
            Kind::Native(n) => v(&n.data, out),
            Kind::Bound(b) => {
                out.push(b.target);
                v(&b.this, out);
                b.args.iter().for_each(|x| v(x, out));
            }
            Kind::Arguments(m) => out.extend(m.as_ref().map(|m| m.env)),
            Kind::Env(e) => {
                e.slots.iter().for_each(|x| v(x, out));
                out.extend(e.parent);
            }
            // weak containers are handled by Heap::collect (ephemerons)
            Kind::WeakMap(_) | Kind::WeakSet(_) | Kind::WeakRef(_) => {}
            Kind::Map(m) | Kind::Set(m) => {
                for (k, val) in m.entries.iter().flatten() {
                    v(k, out);
                    v(val, out);
                }
            }
            Kind::Promise(p) => {
                v(&p.value, out);
                for r in p.on_fulfill.iter().chain(p.on_reject.iter()) {
                    match &r.kind {
                        ReactionKind::Then {
                            handler,
                            capability,
                        } => {
                            if let Some(h) = handler {
                                v(h, out);
                            }
                            if let Some((p, a, b)) = capability {
                                out.push(*p);
                                v(a, out);
                                v(b, out);
                            }
                        }
                        ReactionKind::Resume { coroutine }
                        | ReactionKind::ReturnAwait { coroutine, .. } => out.push(*coroutine),
                    }
                }
            }
            Kind::Generator(g) => {
                if let Some(f) = &g.frame {
                    f.trace(out);
                }
                out.extend(g.promise);
                for (_, val, cap) in &g.queue {
                    v(val, out);
                    out.push(*cap);
                }
            }
            Kind::Iter(it) => match &**it {
                IterState::Array { obj, .. } => v(obj, out),
                IterState::Map { obj, .. }
                | IterState::Set { obj, .. }
                | IterState::ForIn { obj, .. } => out.push(*obj),
                IterState::Record { iter, next, .. }
                | IterState::AsyncRecord { iter, next, .. } => {
                    v(iter, out);
                    v(next, out);
                }
                IterState::RegExpStr { re, .. } => out.push(*re),
                IterState::Str { .. } | IterState::Done => {}
            },
            Kind::TypedArray(t) => out.push(t.buffer),
            Kind::DataView(d) => out.push(d.buffer),
            Kind::Host(h) => h.trace(out),
            Kind::Proxy(p) => {
                out.extend(p.target);
                out.extend(p.handler);
            }
            _ => {}
        }
    }
}

pub struct Heap {
    slots: Vec<Option<Object>>,
    free: Vec<u32>,
    pub since_gc: usize,
    pub live: usize,
    pub threshold: usize,
    /// Lower bound for `threshold`.
    pub min_threshold: usize,
    /// Stress mode: collect every this many allocations, however big the
    /// heap is (finds objects the collector can't see).
    stress: Option<usize>,
}

impl Default for Heap {
    fn default() -> Self {
        Heap {
            slots: Vec::new(),
            free: Vec::new(),
            since_gc: 0,
            live: 0,
            threshold: 50_000,
            min_threshold: 50_000,
            stress: None,
        }
    }
}

impl Heap {
    pub fn alloc(&mut self, o: Object) -> ObjRef {
        self.since_gc += 1;
        self.live += 1;
        if let Some(i) = self.free.pop() {
            self.slots[i as usize] = Some(o);
            ObjRef(i)
        } else {
            self.slots.push(Some(o));
            ObjRef(self.slots.len() as u32 - 1)
        }
    }

    #[inline]
    pub fn get(&self, r: ObjRef) -> &Object {
        self.slots[r.0 as usize]
            .as_ref()
            .expect("kelp: reference to a collected object")
    }

    #[inline]
    pub fn get_mut(&mut self, r: ObjRef) -> &mut Object {
        self.slots[r.0 as usize]
            .as_mut()
            .expect("kelp: reference to a collected object")
    }

    pub fn try_get(&self, r: ObjRef) -> Option<&Object> {
        self.slots.get(r.0 as usize).and_then(|o| o.as_ref())
    }

    pub fn should_collect(&self) -> bool {
        self.since_gc >= self.threshold
    }

    /// Collect after every `n` allocations (for testing the GC). Without
    /// this the threshold grows with the live heap.
    pub fn set_stress(&mut self, n: usize) {
        let n = n.max(1);
        self.stress = Some(n);
        self.min_threshold = n;
        self.threshold = n;
    }

    /// Mark from `roots`, free everything unreachable. Returns objects freed.
    pub fn collect(&mut self, roots: Vec<ObjRef>) -> usize {
        let n = self.slots.len();
        let mut marks = vec![false; n];
        let mut stack = roots;
        // weak containers reached while marking
        let mut weak: Vec<usize> = Vec::new();
        loop {
            while let Some(r) = stack.pop() {
                let i = r.0 as usize;
                if i >= n || marks[i] {
                    continue;
                }
                marks[i] = true;
                if let Some(o) = &self.slots[i] {
                    o.trace(&mut stack);
                    if matches!(
                        o.kind,
                        Kind::WeakMap(_) | Kind::WeakSet(_) | Kind::WeakRef(_)
                    ) {
                        weak.push(i);
                    }
                }
            }
            // ephemerons: a WeakMap value is reachable once its key is
            for &w in &weak {
                if let Some(Object {
                    kind: Kind::WeakMap(m),
                    ..
                }) = &self.slots[w]
                {
                    for (k, v) in m.entries.iter().flatten() {
                        let key_live = match k {
                            Value::Obj(o) => marks.get(o.0 as usize).copied().unwrap_or(false),
                            _ => true,
                        };
                        if key_live {
                            if let Value::Obj(o) = v {
                                if !marks.get(o.0 as usize).copied().unwrap_or(true) {
                                    stack.push(*o);
                                }
                            }
                        }
                    }
                }
            }
            if stack.is_empty() {
                break;
            }
        }
        // compact Maps and Sets that no live iterator is walking
        let mut walked: Vec<usize> = Vec::new();
        let mut holey: Vec<usize> = Vec::new();
        for (i, slot) in self.slots.iter().enumerate() {
            if !marks[i] {
                continue;
            }
            match slot {
                Some(Object {
                    kind: Kind::Iter(st),
                    ..
                }) => {
                    if let IterState::Map { obj, .. } | IterState::Set { obj, .. } = &**st {
                        walked.push(obj.0 as usize);
                    }
                }
                Some(Object {
                    kind: Kind::Map(m) | Kind::Set(m),
                    ..
                }) if m.holes() > 32 && m.holes() > m.size => holey.push(i),
                _ => {}
            }
        }
        for i in holey {
            if !walked.contains(&i) {
                if let Some(Object {
                    kind: Kind::Map(m) | Kind::Set(m),
                    ..
                }) = &mut self.slots[i]
                {
                    m.compact();
                }
            }
        }
        // drop entries whose keys die, before their slots are reused
        for &w in &weak {
            let dead = |v: &Value| matches!(v, Value::Obj(o) if !marks.get(o.0 as usize).copied().unwrap_or(false));
            match &mut self.slots[w] {
                Some(Object {
                    kind: Kind::WeakMap(m) | Kind::WeakSet(m),
                    ..
                }) => {
                    let gone: Vec<Value> = m
                        .entries
                        .iter()
                        .flatten()
                        .filter(|(k, _)| dead(k))
                        .map(|(k, _)| k.clone())
                        .collect();
                    for k in gone {
                        m.delete(&k);
                    }
                    // weak collections can't be iterated, so always compact
                    if m.holes() > 16 {
                        m.compact();
                    }
                }
                Some(Object {
                    kind: Kind::WeakRef(t),
                    ..
                }) => {
                    if let Some(o) = *t {
                        if dead(&Value::Obj(o)) {
                            *t = None;
                        }
                    }
                }
                _ => {}
            }
        }
        let mut freed = 0;
        for (i, m) in marks.iter().enumerate() {
            if !m && self.slots[i].is_some() {
                self.slots[i] = None;
                self.free.push(i as u32);
                freed += 1;
            }
        }
        self.live -= freed;
        self.since_gc = 0;
        self.threshold = match self.stress {
            Some(n) => n,
            None => (self.live * 2).max(self.min_threshold),
        };
        freed
    }

    pub fn len(&self) -> usize {
        self.live
    }

    pub fn is_empty(&self) -> bool {
        self.live == 0
    }
}
