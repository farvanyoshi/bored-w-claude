//! Property storage: values per object, key lists shared by objects that
//! got the same keys in the same order.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::{Rc, Weak};

use crate::fxhash::FxHashMap;
use crate::object::{Prop, Slot, CONFIGURABLE, ENUMERABLE, WEC, WRITABLE};
use crate::value::PropKey;

/// From this many keys on, a list has an index.
const INDEX_AT: usize = 12;
/// Longer lists are not shared: each step to one copies what is before it.
const MAX_SHARED: usize = 64;
/// How many lists may continue one list. A script that uses objects as
/// maps makes a new one for each key; past this they are not shared.
const MAX_NEXT: usize = 1024;

/// A borrowed property slot paired with its descriptor flags.
#[derive(Clone, Copy, Debug)]
pub struct PropRef<'a> {
    pub slot: &'a Slot,
    pub flags: u8,
}

impl PropRef<'_> {
    #[inline]
    pub fn writable(self) -> bool {
        self.flags & WRITABLE != 0
    }
    #[inline]
    pub fn enumerable(self) -> bool {
        self.flags & ENUMERABLE != 0
    }
    #[inline]
    pub fn configurable(self) -> bool {
        self.flags & CONFIGURABLE != 0
    }
    #[inline]
    pub fn cloned(self) -> Prop {
        Prop {
            slot: self.slot.clone(),
            flags: self.flags,
        }
    }
}

/// A key list that objects share. Never changes, so an access site can
/// remember where in it a key is (see [`Site`]).
#[derive(Debug)]
struct Shape {
    /// See [`PropMap::list_id`].
    id: u64,
    keys: Vec<PropKey>,
    /// Empty when every property has `WEC` flags; otherwise parallel to `keys`.
    flags: Vec<u8>,
    index: OnceCell<Index>,
    /// Keeps the shorter lists, which lead here, from being made again.
    parent: Option<Rc<Shape>>,
    next: RefCell<Next>,
}

type Index = FxHashMap<PropKey, u32>;

fn index_of(keys: &[PropKey]) -> Index {
    let at = keys.iter().enumerate();
    at.map(|(i, k)| (k.clone(), i as u32)).collect()
}

impl Shape {
    fn position(&self, k: &PropKey) -> Option<usize> {
        if self.keys.len() < INDEX_AT {
            return self.keys.iter().position(|x| x == k);
        }
        let ix = self.index.get_or_init(|| index_of(&self.keys));
        ix.get(k).map(|&i| i as usize)
    }
    #[inline]
    fn flags_at(&self, i: usize) -> u8 {
        if self.flags.is_empty() {
            WEC
        } else {
            self.flags[i]
        }
    }
    #[inline]
    fn last_flags(&self) -> u8 {
        self.flags.last().copied().unwrap_or(WEC)
    }
}

/// The lists with one more key.
#[derive(Debug, Default)]
struct Next {
    /// The one used last.
    last: Weak<Shape>,
    /// Transitions adding a `WEC` property (the common case).
    all: FxHashMap<PropKey, Weak<Shape>>,
    /// Transitions adding a property with non-`WEC` flags.
    flagged: Option<Box<FxHashMap<(PropKey, u8), Weak<Shape>>>>,
    /// Look for dead entries after this many more lists.
    prune_in: usize,
}

thread_local! {
    /// What the first key of an object leads to.
    static FIRST: RefCell<Next> = RefCell::default();
    static NEXT_ID: Cell<u64> = const { Cell::new(NO_KEYS + 1) };
}

/// The id of the empty list.
const NO_KEYS: u64 = 1;

fn new_id() -> u64 {
    NEXT_ID.with(|n| n.replace(n.get() + 1))
}

impl Next {
    fn find(&mut self, k: &PropKey, flags: u8) -> Option<Rc<Shape>> {
        if let Some(s) = self.last.upgrade() {
            if s.keys.last() == Some(k) && s.last_flags() == flags {
                return Some(s);
            }
        }
        let s = if flags == WEC {
            self.all.get(k)?.upgrade()?
        } else {
            self.flagged.as_ref()?.get(&(k.clone(), flags))?.upgrade()?
        };
        self.last = Rc::downgrade(&s);
        Some(s)
    }

    /// The list `parent` and then `(k, flags)`; None when there are too many.
    fn add(&mut self, parent: Option<&Rc<Shape>>, k: PropKey, flags: u8) -> Option<Rc<Shape>> {
        if self.prune_in == 0 {
            self.all.retain(|_, s| s.strong_count() > 0);
            if let Some(m) = &mut self.flagged {
                m.retain(|_, s| s.strong_count() > 0);
            }
            let total = self.all.len() + self.flagged.as_ref().map_or(0, |m| m.len());
            self.prune_in = total.max(8);
        }
        self.prune_in -= 1;
        let total = self.all.len() + self.flagged.as_ref().map_or(0, |m| m.len());
        if total >= MAX_NEXT {
            return None;
        }
        let before = parent.map_or(&[][..], |p| &p.keys);
        let mut keys = Vec::with_capacity(before.len() + 1);
        keys.extend_from_slice(before);
        keys.push(k.clone());
        let mut flags_vec = parent.map_or_else(Vec::new, |p| p.flags.clone());
        if flags != WEC || !flags_vec.is_empty() {
            if flags_vec.is_empty() {
                flags_vec.reserve(before.len() + 1);
                flags_vec.resize(before.len(), WEC);
            }
            flags_vec.push(flags);
        }
        let s = Rc::new(Shape {
            id: new_id(),
            keys,
            flags: flags_vec,
            index: OnceCell::new(),
            parent: parent.cloned(),
            next: RefCell::default(),
        });
        self.last = Rc::downgrade(&s);
        if flags == WEC {
            self.all.insert(k, self.last.clone());
        } else {
            self.flagged
                .get_or_insert_with(Default::default)
                .insert((k, flags), self.last.clone());
        }
        Some(s)
    }
}

#[derive(Clone, Debug)]
struct OwnKeys {
    /// Changes when the keys or flags do.
    id: u64,
    keys: Vec<PropKey>,
    /// Empty when every property has `WEC` flags; otherwise parallel to `keys`.
    flags: Vec<u8>,
    /// From [`INDEX_AT`] keys on.
    index: Option<Index>,
}

impl OwnKeys {
    fn new(keys: Vec<PropKey>, flags: Vec<u8>) -> Box<OwnKeys> {
        let mut o = Box::new(OwnKeys {
            id: new_id(),
            keys,
            flags,
            index: None,
        });
        o.set_index();
        o
    }
    /// After a change of the keys.
    fn set_index(&mut self) {
        self.id = new_id();
        self.index = (self.keys.len() >= INDEX_AT).then(|| index_of(&self.keys));
    }
    #[inline]
    fn flags_at(&self, i: usize) -> u8 {
        if self.flags.is_empty() {
            WEC
        } else {
            self.flags[i]
        }
    }
    fn set_flags_at(&mut self, i: usize, f: u8) -> bool {
        if self.flags.is_empty() {
            if f == WEC {
                return false;
            }
            self.flags.resize(self.keys.len(), WEC);
        }
        if self.flags[i] == f {
            return false;
        }
        self.flags[i] = f;
        self.id = new_id();
        true
    }
    fn push_flags(&mut self, f: u8) {
        if f != WEC || !self.flags.is_empty() {
            if self.flags.is_empty() {
                self.flags.resize(self.keys.len(), WEC);
            }
            self.flags.push(f);
        }
    }
}

#[derive(Clone, Debug, Default)]
enum Keys {
    #[default]
    None,
    Shared(Rc<Shape>),
    Own(Box<OwnKeys>),
}

/// Insertion-ordered property storage.
#[derive(Clone, Default, Debug)]
pub struct PropMap {
    keys: Keys,
    vals: Vec<Slot>,
}

/// What an access site saw last: a key list, and where its key is
/// in it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Site {
    shape: u64,
    at: u32,
}

/// [`Site::at`] of a list without the key.
const ABSENT: u32 = u32::MAX;

/// The way from an object without a key to the one it inherits it from:
/// the key lists of all on the way, and where in the last one the key is.
#[derive(Debug, Default)]
pub struct Path {
    pub lists: Vec<u64>,
    pub at: usize,
}

/// How a site last gave a plain object a new key: the key list before and
/// after, and those of the objects it inherits from, none of which has the
/// key. An object with the same lists can take the step at once.
#[derive(Debug)]
pub struct Step {
    from: u64,
    to: Weak<Shape>,
    pub protos: Protos,
}

/// The lists of the objects on a prototype chain.
pub type Protos = [u64; 3];

impl PropMap {
    /// Which key list this is. Never 0, and never used for other keys.
    #[inline]
    pub fn list_id(&self) -> u64 {
        match &self.keys {
            Keys::None => NO_KEYS,
            Keys::Shared(s) => s.id,
            Keys::Own(o) => o.id,
        }
    }
    /// The step that led here, if it was a `WEC` step from list `from`.
    pub fn step_from(&self, from: u64, protos: Protos) -> Option<Step> {
        let Keys::Shared(s) = &self.keys else {
            return None;
        };
        (s.parent.as_ref().map_or(NO_KEYS, |p| p.id) == from && s.last_flags() == WEC).then(|| {
            Step {
                from,
                to: Rc::downgrade(s),
                protos,
            }
        })
    }
    /// Take `step` with value `p` (`WEC`), if this has the list it starts from.
    #[inline]
    pub fn take_step(&mut self, step: &Step, p: Prop) -> bool {
        debug_assert_eq!(p.flags, WEC);
        if self.list_id() != step.from {
            return false;
        }
        let Some(to) = step.to.upgrade() else {
            return false;
        };
        self.keys = Keys::Shared(to);
        self.vals.push(p.slot);
        true
    }
    pub fn len(&self) -> usize {
        self.vals.len()
    }
    pub fn is_empty(&self) -> bool {
        self.vals.is_empty()
    }
    pub fn reserve(&mut self, n: usize) {
        self.vals.reserve(n);
    }
    #[inline]
    pub fn all_wec(&self) -> bool {
        match &self.keys {
            Keys::None => true,
            Keys::Shared(s) => s.flags.is_empty(),
            Keys::Own(o) => o.flags.is_empty(),
        }
    }
    #[inline]
    pub fn flags_at(&self, i: usize) -> u8 {
        match &self.keys {
            Keys::None => WEC,
            Keys::Shared(s) => s.flags_at(i),
            Keys::Own(o) => o.flags_at(i),
        }
    }
    pub fn set_flags_at(&mut self, i: usize, flags: u8) {
        if self.flags_at(i) == flags {
            return;
        }
        if let Keys::Own(o) = &mut self.keys {
            o.set_flags_at(i, flags);
            return;
        }
        let mut flags_vec = self.flags_vec();
        if flags_vec.is_empty() {
            flags_vec.resize(self.vals.len(), WEC);
        }
        flags_vec[i] = flags;
        let keys = self.keys().to_vec();
        self.keys = Keys::Own(OwnKeys::new(keys, flags_vec));
    }
    pub fn update_flags(&mut self, k: &PropKey, f: impl FnOnce(u8, &Slot) -> u8) -> bool {
        let Some(i) = self.position(k) else {
            return false;
        };
        let old = self.flags_at(i);
        let new = f(old, &self.vals[i]);
        if new != old {
            self.set_flags_at(i, new);
        }
        true
    }
    pub fn reserve_exact(&mut self, n: usize) {
        self.vals.reserve_exact(n);
    }
    pub fn position(&self, k: &PropKey) -> Option<usize> {
        match &self.keys {
            Keys::None => None,
            Keys::Shared(s) => s.position(k),
            Keys::Own(o) => match &o.index {
                Some(ix) => ix.get(k).map(|&i| i as usize),
                None => o.keys.iter().position(|x| x == k),
            },
        }
    }
    /// Where the key is, or None, if the site saw this key list last.
    #[inline]
    pub fn seen(&self, site: Site) -> Option<Option<usize>> {
        (site.shape == self.list_id()).then_some(match site.at {
            ABSENT => None,
            i => Some(i as usize),
        })
    }
    /// What a site should remember after it looked for `k` here.
    pub fn site(&self, k: &PropKey) -> Site {
        Site {
            shape: self.list_id(),
            at: self.position(k).map_or(ABSENT, |i| i as u32),
        }
    }
    pub fn get(&self, k: &PropKey) -> Option<PropRef<'_>> {
        let i = self.position(k)?;
        Some(PropRef {
            slot: &self.vals[i],
            flags: self.flags_at(i),
        })
    }
    pub fn key_at(&self, i: usize) -> Option<&PropKey> {
        self.keys().get(i)
    }
    #[inline]
    pub fn at_mut(&mut self, i: usize) -> &mut Slot {
        &mut self.vals[i]
    }
    #[inline]
    pub fn at(&self, i: usize) -> &Slot {
        &self.vals[i]
    }
    pub fn set_at(&mut self, i: usize, p: Prop) {
        self.vals[i] = p.slot;
        self.set_flags_at(i, p.flags);
    }
    pub fn get_slot_mut(&mut self, k: &PropKey) -> Option<&mut Slot> {
        let i = self.position(k)?;
        Some(&mut self.vals[i])
    }
    pub fn contains(&self, k: &PropKey) -> bool {
        self.position(k).is_some()
    }
    fn flags_vec(&self) -> Vec<u8> {
        match &self.keys {
            Keys::None => Vec::new(),
            Keys::Shared(s) => s.flags.clone(),
            Keys::Own(o) => o.flags.clone(),
        }
    }
    pub fn insert(&mut self, k: PropKey, p: Prop) {
        // a list that some object continued with `(k, flags)` has no `k` yet
        let next = match &self.keys {
            Keys::None => FIRST.with(|f| f.borrow_mut().find(&k, p.flags)),
            Keys::Shared(s) => s.next.borrow_mut().find(&k, p.flags),
            Keys::Own(_) => None,
        };
        if let Some(s) = next {
            self.keys = Keys::Shared(s);
            self.vals.push(p.slot);
            return;
        }
        if let Some(i) = self.position(&k) {
            self.vals[i] = p.slot;
            self.set_flags_at(i, p.flags);
            return;
        }
        self.vals.push(p.slot);
        let longer = match &mut self.keys {
            Keys::None => FIRST.with(|f| f.borrow_mut().add(None, k.clone(), p.flags)),
            Keys::Shared(s) if s.keys.len() < MAX_SHARED => {
                s.next.borrow_mut().add(Some(s), k.clone(), p.flags)
            }
            Keys::Shared(_) => None,
            Keys::Own(o) => {
                if let Some(ix) = &mut o.index {
                    ix.insert(k.clone(), o.keys.len() as u32);
                }
                o.push_flags(p.flags);
                o.keys.push(k);
                o.id = new_id();
                if o.index.is_none() && o.keys.len() >= INDEX_AT {
                    o.set_index();
                }
                return;
            }
        };
        self.keys = match longer {
            Some(s) => Keys::Shared(s),
            None => {
                let mut keys = self.keys().to_vec();
                keys.push(k);
                let mut flags = self.flags_vec();
                if p.flags != WEC || !flags.is_empty() {
                    if flags.is_empty() {
                        flags.resize(keys.len() - 1, WEC);
                    }
                    flags.push(p.flags);
                }
                Keys::Own(OwnKeys::new(keys, flags))
            }
        };
    }
    pub fn remove(&mut self, k: &PropKey) -> Option<Prop> {
        let i = self.position(k)?;
        let flags = self.flags_at(i);
        if let Keys::Own(o) = &mut self.keys {
            o.keys.remove(i);
            if !o.flags.is_empty() {
                o.flags.remove(i);
            }
            o.set_index();
        } else {
            let mut keys = self.keys().to_vec();
            keys.remove(i);
            let mut flags_vec = self.flags_vec();
            if !flags_vec.is_empty() {
                flags_vec.remove(i);
            }
            self.keys = Keys::Own(OwnKeys::new(keys, flags_vec));
        }
        Some(Prop {
            slot: self.vals.remove(i),
            flags,
        })
    }
    pub fn iter(&self) -> impl Iterator<Item = (&PropKey, PropRef<'_>)> {
        let (keys, flags): (&[PropKey], &[u8]) = match &self.keys {
            Keys::None => (&[], &[]),
            Keys::Shared(s) => (&s.keys, &s.flags),
            Keys::Own(o) => (&o.keys, &o.flags),
        };
        keys.iter()
            .zip(self.vals.iter())
            .enumerate()
            .map(move |(i, (k, slot))| {
                (
                    k,
                    PropRef {
                        slot,
                        flags: if flags.is_empty() { WEC } else { flags[i] },
                    },
                )
            })
    }
    pub fn keys(&self) -> &[PropKey] {
        match &self.keys {
            Keys::None => &[],
            Keys::Shared(s) => &s.keys,
            Keys::Own(o) => &o.keys,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::WEC;
    use crate::value::Value;

    /// Many maps, filled and emptied at random, against plain lists.
    #[test]
    fn behaves_like_a_list_of_pairs() {
        let mut seed = 7u32;
        let mut rnd = |n: u32| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) % n
        };
        let sites: Vec<Cell<Site>> = (0..20).map(|_| Cell::default()).collect();
        let mut maps: Vec<(PropMap, Vec<(u32, f64)>)> = Vec::new();
        for step in 0..60_000 {
            if maps.len() < 30 {
                maps.push(Default::default());
            }
            let i = rnd(maps.len() as u32) as usize;
            if rnd(40) == 0 {
                maps.swap_remove(i);
                continue;
            }
            let (m, l) = &mut maps[i];
            let n = if rnd(3) == 0 {
                rnd(20)
            } else {
                l.len() as u32 % 20
            };
            let k = PropKey::index(n);
            let old = l.iter().position(|e| e.0 == n);
            if rnd(12) == 0 {
                assert_eq!(m.remove(&k).is_some(), old.is_some());
                l.retain(|e| e.0 != n);
            } else {
                m.insert(k.clone(), Prop::data(Value::Num(step as f64), WEC));
                match old {
                    Some(o) => l[o].1 = step as f64,
                    None => l.push((n, step as f64)),
                }
            }
            let at = l.iter().position(|e| e.0 == n);
            assert_eq!(m.position(&k), at);
            let site = &sites[n as usize];
            if m.seen(site.get()).is_none() {
                site.set(m.site(&k));
            }
            assert_eq!(m.seen(site.get()), Some(at));
            assert_eq!((m.len(), m.keys().len()), (l.len(), l.len()));
            for ((k, p), (n, v)) in m.iter().zip(l.iter()) {
                assert_eq!(*k, PropKey::index(*n));
                assert!(matches!(&p.slot, crate::object::Slot::Data(Value::Num(x)) if x == v));
            }
        }
    }

    #[test]
    fn objects_used_as_maps_do_not_pile_up_lists() {
        let many: Vec<PropMap> = (0..5000)
            .map(|i| {
                let mut m = PropMap::default();
                m.insert(PropKey::index(i), Prop::data(Value::Null, WEC));
                m
            })
            .collect();
        let shared = |m: &&PropMap| matches!(m.keys, Keys::Shared(_));
        assert!(many.iter().filter(shared).count() <= MAX_NEXT);
        drop(many);
        // new ones are shared again once it is noticed that those are gone
        let again = (0..2000).any(|i| {
            let mut m = PropMap::default();
            m.insert(PropKey::index(i), Prop::data(Value::Null, WEC));
            shared(&&m)
        });
        assert!(again);
    }

    #[test]
    fn shape_flags_and_ic_invalidation() {
        let k1 = PropKey::index(1);
        let k2 = PropKey::index(2);
        let k3 = PropKey::index(3);
        let mut a = PropMap::default();
        let mut b = PropMap::default();
        a.insert(k1.clone(), Prop::data(Value::Num(1.0), WEC));
        b.insert(k1.clone(), Prop::data(Value::Num(2.0), WEC));
        assert!(a.all_wec() && b.all_wec());
        assert_eq!(a.list_id(), b.list_id());
        // Different flags produce distinct shapes and invalidate Site ICs.
        let mut c = PropMap::default();
        c.insert(k1.clone(), Prop::data(Value::Num(3.0), CONFIGURABLE));
        assert!(!c.all_wec());
        assert_ne!(a.list_id(), c.list_id());
        let mut d = PropMap::default();
        d.insert(k1.clone(), Prop::data(Value::Num(4.0), CONFIGURABLE));
        assert_eq!(c.list_id(), d.list_id());
        // Changing flags on an existing key updates id and preserves other keys' flags.
        let old_id = a.list_id();
        a.insert(k2.clone(), Prop::data(Value::Num(20.0), ENUMERABLE));
        a.insert(k3.clone(), Prop::data(Value::Num(30.0), 0));
        assert_eq!(a.get(&k1).unwrap().flags, WEC);
        assert_eq!(a.get(&k2).unwrap().flags, ENUMERABLE);
        assert_eq!(a.get(&k3).unwrap().flags, 0);
        let id_before = a.list_id();
        assert_ne!(old_id, id_before);
        a.set_flags_at(0, WRITABLE);
        assert_ne!(a.list_id(), id_before);
        assert_eq!(a.get(&k1).unwrap().flags, WRITABLE);
        assert_eq!(a.get(&k2).unwrap().flags, ENUMERABLE);
        assert_eq!(a.get(&k3).unwrap().flags, 0);
        // Removing middle key keeps remaining flags aligned.
        let rem = a.remove(&k2).unwrap();
        assert_eq!(rem.flags, ENUMERABLE);
        assert_eq!(a.get(&k1).unwrap().flags, WRITABLE);
        assert_eq!(a.get(&k3).unwrap().flags, 0);
        // Overwriting an existing key with new flags updates id and flags.
        let id_pre_ow = a.list_id();
        a.insert(k1.clone(), Prop::data(Value::Num(99.0), 0));
        assert_ne!(a.list_id(), id_pre_ow);
        assert_eq!(a.get(&k1).unwrap().flags, 0);
    }
}
