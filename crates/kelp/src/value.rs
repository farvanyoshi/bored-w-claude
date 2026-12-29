//! Values: UTF-16 strings, symbols, property keys.

use std::cell::{OnceCell, RefCell};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

/// A JavaScript string: immutable UTF-16 code units.
///
/// Long concatenations build a rope (a binary tree of pieces) that is
/// flattened the first time its units are read, so `s += x` in a loop is
/// linear instead of quadratic. Both representations are one pointer wide
/// plus a length, so a `JsStr` stays 16 bytes.
#[derive(Clone)]
pub struct JsStr(Repr);

#[derive(Clone)]
enum Repr {
    Flat(Rc<[u16]>),
    Rope(Rc<Rope>),
}

struct Rope {
    len: usize,
    /// The flattened units, filled on first read.
    flat: OnceCell<Rc<[u16]>>,
    /// The two halves, until flattened.
    kids: RefCell<Option<(JsStr, JsStr)>>,
}

/// Concatenations shorter than this are copied instead of making a rope.
const ROPE_MIN: usize = 256;

/// The longest string a script can make, in code units (512 MiB; V8 allows
/// about 2^29). Going past it throws `RangeError: Invalid string length`.
/// Without a limit, `s += s` builds a rope whose length overflows, and
/// reading a rope of 2^40 units asks for an allocation that aborts the
/// process. Flattening a rope briefly needs twice its size.
pub const MAX_STRING_LEN: usize = 1 << 28;

impl Rope {
    fn flatten(&self) -> Rc<[u16]> {
        let mut out: Vec<u16> = Vec::with_capacity(self.len);
        let kids = self.kids.borrow_mut().take();
        let mut stack: Vec<JsStr> = Vec::new();
        if let Some((l, r)) = kids {
            stack.push(r);
            stack.push(l);
        }
        while let Some(s) = stack.pop() {
            match &s.0 {
                Repr::Flat(u) => out.extend_from_slice(u),
                Repr::Rope(r) => match r.flat.get() {
                    Some(u) => out.extend_from_slice(u),
                    None => {
                        if let Some((l, rr)) = &*r.kids.borrow() {
                            stack.push(rr.clone());
                            stack.push(l.clone());
                        }
                    }
                },
            }
        }
        out.into()
    }
}

impl Drop for Rope {
    /// Take deep ropes apart iteratively (the default recursive drop
    /// would overflow the stack on a long chain of concatenations).
    fn drop(&mut self) {
        let mut stack: Vec<JsStr> = Vec::new();
        if let Some((l, r)) = self.kids.get_mut().take() {
            stack.push(l);
            stack.push(r);
        }
        while let Some(s) = stack.pop() {
            if let Repr::Rope(rc) = s.0 {
                if let Ok(mut rope) = Rc::try_unwrap(rc) {
                    if let Some((l, r)) = rope.kids.get_mut().take() {
                        stack.push(l);
                        stack.push(r);
                    }
                }
            }
        }
    }
}

impl JsStr {
    pub fn new(s: &str) -> JsStr {
        JsStr(Repr::Flat(s.encode_utf16().collect::<Vec<_>>().into()))
    }
    pub fn from_units(v: Vec<u16>) -> JsStr {
        JsStr(Repr::Flat(v.into()))
    }
    pub fn from_rc(v: Rc<[u16]>) -> JsStr {
        JsStr(Repr::Flat(v))
    }
    pub fn empty() -> JsStr {
        JsStr(Repr::Flat(Rc::from(&[][..])))
    }
    pub fn units(&self) -> &[u16] {
        match &self.0 {
            Repr::Flat(u) => u,
            Repr::Rope(r) => r.flat.get_or_init(|| r.flatten()),
        }
    }
    pub fn len(&self) -> usize {
        match &self.0 {
            Repr::Flat(u) => u.len(),
            Repr::Rope(r) => r.len,
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn to_rust(&self) -> String {
        String::from_utf16_lossy(self.units())
    }
    pub fn concat(&self, o: &JsStr) -> JsStr {
        if o.is_empty() {
            return self.clone();
        }
        if self.is_empty() {
            return o.clone();
        }
        let len = self.len() + o.len();
        if len < ROPE_MIN {
            let mut v = Vec::with_capacity(len);
            v.extend_from_slice(self.units());
            v.extend_from_slice(o.units());
            return JsStr(Repr::Flat(v.into()));
        }
        JsStr(Repr::Rope(Rc::new(Rope {
            len,
            flat: OnceCell::new(),
            kids: RefCell::new(Some((self.clone(), o.clone()))),
        })))
    }
    pub fn slice(&self, a: usize, b: usize) -> JsStr {
        let b = b.min(self.len());
        let a = a.min(b);
        if a == 0 && b == self.len() {
            return self.clone();
        }
        JsStr(Repr::Flat(self.units()[a..b].into()))
    }
    pub fn eq_str(&self, s: &str) -> bool {
        let mut it = s.encode_utf16();
        for &u in self.units().iter() {
            if it.next() != Some(u) {
                return false;
            }
        }
        it.next().is_none()
    }
    fn same_ptr(&self, o: &JsStr) -> bool {
        match (&self.0, &o.0) {
            (Repr::Flat(a), Repr::Flat(b)) => Rc::ptr_eq(a, b),
            (Repr::Rope(a), Repr::Rope(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }
    /// A canonical array index ("0", "17", not "01" or "4294967295").
    pub fn as_index(&self) -> Option<u32> {
        if self.is_empty() || self.len() > 10 {
            return None;
        }
        let u = self.units();
        if u[0] == b'0' as u16 {
            return if u.len() == 1 { Some(0) } else { None };
        }
        let mut v: u64 = 0;
        for &c in u.iter() {
            if !(b'0' as u16..=b'9' as u16).contains(&c) {
                return None;
            }
            v = v * 10 + (c - b'0' as u16) as u64;
        }
        if v < u32::MAX as u64 {
            Some(v as u32)
        } else {
            None
        }
    }
    pub fn index_of(&self, needle: &JsStr, from: usize) -> Option<usize> {
        let (h, n) = (self.units(), needle.units());
        if n.is_empty() {
            return if from <= h.len() { Some(from) } else { None };
        }
        if n.len() > h.len() {
            return None;
        }
        (from..=h.len() - n.len()).find(|&i| &h[i..i + n.len()] == n)
    }
    pub fn last_index_of(&self, needle: &JsStr, from: usize) -> Option<usize> {
        let (h, n) = (self.units(), needle.units());
        if n.len() > h.len() {
            return None;
        }
        let start = from.min(h.len() - n.len());
        (0..=start).rev().find(|&i| &h[i..i + n.len()] == n)
    }
}

impl From<&str> for JsStr {
    fn from(s: &str) -> JsStr {
        JsStr::new(s)
    }
}

impl From<String> for JsStr {
    fn from(s: String) -> JsStr {
        JsStr::new(&s)
    }
}

impl PartialEq for JsStr {
    fn eq(&self, o: &JsStr) -> bool {
        self.same_ptr(o) || (self.len() == o.len() && self.units() == o.units())
    }
}
impl Eq for JsStr {}

impl Hash for JsStr {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.units().hash(h)
    }
}

impl PartialOrd for JsStr {
    fn partial_cmp(&self, o: &JsStr) -> Option<std::cmp::Ordering> {
        Some(self.units().cmp(o.units()))
    }
}

impl fmt::Debug for JsStr {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{:?}", self.to_rust())
    }
}

impl fmt::Display for JsStr {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}", self.to_rust())
    }
}

pub struct SymData {
    pub desc: Option<JsStr>,
    /// Private names (`#x`) are symbols hidden from reflection.
    pub private: bool,
    /// Key for Symbol.for().
    pub registered: Option<JsStr>,
}

/// A symbol (identity = pointer).
#[derive(Clone)]
pub struct Sym(pub Rc<SymData>);

impl Sym {
    pub fn new(desc: Option<JsStr>) -> Sym {
        Sym(Rc::new(SymData {
            desc,
            private: false,
            registered: None,
        }))
    }
    pub fn private(desc: JsStr) -> Sym {
        Sym(Rc::new(SymData {
            desc: Some(desc),
            private: true,
            registered: None,
        }))
    }
    pub fn is_private(&self) -> bool {
        self.0.private
    }
    pub fn desc(&self) -> Option<&JsStr> {
        self.0.desc.as_ref()
    }
}

impl PartialEq for Sym {
    fn eq(&self, o: &Sym) -> bool {
        Rc::ptr_eq(&self.0, &o.0)
    }
}
impl Eq for Sym {}
impl Hash for Sym {
    fn hash<H: Hasher>(&self, h: &mut H) {
        (Rc::as_ptr(&self.0) as usize).hash(h)
    }
}
impl fmt::Debug for Sym {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "Symbol({})",
            self.0
                .desc
                .as_ref()
                .map(|d| d.to_rust())
                .unwrap_or_default()
        )
    }
}

/// Index of an object in the heap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjRef(pub u32);

#[derive(Clone, Debug)]
pub enum Value {
    Undefined,
    Null,
    Bool(bool),
    Num(f64),
    Str(JsStr),
    Sym(Sym),
    Obj(ObjRef),
    /// An arbitrary-precision integer (immutable, shared).
    BigInt(Rc<crate::bigint::BigInt>),
    /// Internal: array hole / uninitialized binding. Never visible to scripts.
    Empty,
}

impl Value {
    pub fn str(s: &str) -> Value {
        Value::Str(JsStr::new(s))
    }
    pub fn is_undefined(&self) -> bool {
        matches!(self, Value::Undefined)
    }
    pub fn is_nullish(&self) -> bool {
        matches!(self, Value::Undefined | Value::Null)
    }
    pub fn as_obj(&self) -> Option<ObjRef> {
        match self {
            Value::Obj(o) => Some(*o),
            _ => None,
        }
    }
    pub fn as_num(&self) -> Option<f64> {
        match self {
            Value::Num(n) => Some(*n),
            _ => None,
        }
    }
    pub fn type_name(&self) -> &'static str {
        match self {
            Value::Undefined | Value::Empty => "undefined",
            Value::Null => "object",
            Value::Bool(_) => "boolean",
            Value::Num(_) => "number",
            Value::Str(_) => "string",
            Value::Sym(_) => "symbol",
            Value::Obj(_) => "object",
            Value::BigInt(_) => "bigint",
        }
    }
    /// SameValue (Object.is).
    pub fn same_value(&self, o: &Value) -> bool {
        match (self, o) {
            (Value::Num(a), Value::Num(b)) => {
                (a.is_nan() && b.is_nan())
                    || (a == b && a.is_sign_negative() == b.is_sign_negative())
            }
            _ => self.strict_eq(o),
        }
    }
    /// SameValueZero.
    pub fn same_value_zero(&self, o: &Value) -> bool {
        match (self, o) {
            (Value::Num(a), Value::Num(b)) => (a.is_nan() && b.is_nan()) || a == b,
            _ => self.strict_eq(o),
        }
    }
    /// IsStrictlyEqual (===).
    pub fn strict_eq(&self, o: &Value) -> bool {
        match (self, o) {
            (Value::Undefined, Value::Undefined) | (Value::Null, Value::Null) => true,
            (Value::Empty, Value::Empty) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Num(a), Value::Num(b)) => a == b,
            (Value::Str(a), Value::Str(b)) => a == b,
            (Value::Sym(a), Value::Sym(b)) => a == b,
            (Value::Obj(a), Value::Obj(b)) => a == b,
            (Value::BigInt(a), Value::BigInt(b)) => a == b,
            _ => false,
        }
    }
}

impl From<crate::bigint::BigInt> for Value {
    fn from(n: crate::bigint::BigInt) -> Value {
        Value::BigInt(Rc::new(n))
    }
}
impl From<f64> for Value {
    fn from(n: f64) -> Value {
        Value::Num(n)
    }
}
impl From<bool> for Value {
    fn from(b: bool) -> Value {
        Value::Bool(b)
    }
}
impl From<JsStr> for Value {
    fn from(s: JsStr) -> Value {
        Value::Str(s)
    }
}
impl From<ObjRef> for Value {
    fn from(o: ObjRef) -> Value {
        Value::Obj(o)
    }
}
impl From<&str> for Value {
    fn from(s: &str) -> Value {
        Value::Str(JsStr::new(s))
    }
}

/// The string for a name in a script. The same name gives the same string
/// while it is in use, which makes comparing keys fast.
pub fn shared_name(n: &str) -> JsStr {
    #[derive(Default)]
    struct Names {
        all: crate::fxhash::FxHashMap<Box<str>, std::rc::Weak<[u16]>>,
        /// Look for unused names after this many more.
        prune_in: usize,
    }
    thread_local!(static NAMES: RefCell<Names> = RefCell::default());
    NAMES.with(|names| {
        let mut names = names.borrow_mut();
        if let Some(s) = names.all.get(n).and_then(|s| s.upgrade()) {
            return JsStr(Repr::Flat(s));
        }
        if names.prune_in == 0 {
            names.all.retain(|_, s| s.strong_count() > 0);
            names.prune_in = names.all.len().max(1024);
        }
        names.prune_in -= 1;
        let s: Rc<[u16]> = n.encode_utf16().collect();
        names.all.insert(n.into(), Rc::downgrade(&s));
        JsStr(Repr::Flat(s))
    })
}

/// A property key: string or symbol.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum PropKey {
    Str(JsStr),
    Sym(Sym),
}

impl PropKey {
    pub fn as_index(&self) -> Option<u32> {
        match self {
            PropKey::Str(s) => s.as_index(),
            PropKey::Sym(_) => None,
        }
    }
    pub fn as_str(&self) -> Option<&JsStr> {
        match self {
            PropKey::Str(s) => Some(s),
            PropKey::Sym(_) => None,
        }
    }
    pub fn to_value(&self) -> Value {
        match self {
            PropKey::Str(s) => Value::Str(s.clone()),
            PropKey::Sym(s) => Value::Sym(s.clone()),
        }
    }
    pub fn index(i: u32) -> PropKey {
        fn make(mut n: u32) -> JsStr {
            let (mut digits, mut at) = ([0u16; 10], 10);
            loop {
                at -= 1;
                digits[at] = b'0' as u16 + (n % 10) as u16;
                n /= 10;
                if n == 0 {
                    return JsStr(Repr::Flat(digits[at..].into()));
                }
            }
        }
        if i < 128 {
            thread_local! {
                static SMALL: Vec<JsStr> = (0..128).map(make).collect();
            }
            return SMALL.with(|t| PropKey::Str(t[i as usize].clone()));
        }
        PropKey::Str(make(i))
    }
}

impl From<&str> for PropKey {
    fn from(s: &str) -> PropKey {
        PropKey::Str(JsStr::new(s))
    }
}

impl From<JsStr> for PropKey {
    fn from(s: JsStr) -> PropKey {
        PropKey::Str(s)
    }
}
