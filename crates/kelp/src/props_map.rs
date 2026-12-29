//! Property storage: values per object, key lists shared by objects that
//! got the same keys in the same order.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::{Rc, Weak};

use crate::fxhash::FxHashMap;
use crate::object::Prop;
use crate::value::PropKey;

/// From this many keys on, a list has an index.
const INDEX_AT: usize = 12;
/// Longer lists are not shared: each step to one copies what is before it.
const MAX_SHARED: usize = 64;
/// How many lists may continue one list. A script that uses objects as
/// maps makes a new one for each key; past this they are not shared.
const MAX_NEXT: usize = 1024;

/// A key list that objects share. Never changes, so an access site can
/// remember where in it a key is (see [`Site`]).
#[derive(Debug)]
struct Shape {
    /// See [`PropMap::list_id`].
    id: u64,
    keys: Vec<PropKey>,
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
}

/// The lists with one more key.
#[derive(Debug, Default)]
struct Next {
    /// The one used last.
    last: Weak<Shape>,
    all: FxHashMap<PropKey, Weak<Shape>>,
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
    fn find(&mut self, k: &PropKey) -> Option<Rc<Shape>> {
        if let Some(s) = self.last.upgrade() {
            if s.keys.last() == Some(k) {
                return Some(s);
            }
        }
        let s = self.all.get(k)?.upgrade()?;
        self.last = Rc::downgrade(&s);
        Some(s)
    }

    /// The list `parent` and then `k`; None when there are too many.
    fn add(&mut self, parent: Option<&Rc<Shape>>, k: PropKey) -> Option<Rc<Shape>> {
        if self.prune_in == 0 {
            self.all.retain(|_, s| s.strong_count() > 0);
            self.prune_in = self.all.len().max(8);
        }
        self.prune_in -= 1;
        if self.all.len() >= MAX_NEXT {
            return None;
        }
        let before = parent.map_or(&[][..], |p| &p.keys);
        let mut keys = Vec::with_capacity(before.len() + 1);
        keys.extend_from_slice(before);
        keys.push(k.clone());
        let s = Rc::new(Shape {
            id: new_id(),
            keys,
            index: OnceCell::new(),
            parent: parent.cloned(),
            next: RefCell::default(),
        });
        self.last = Rc::downgrade(&s);
        self.all.insert(k, self.last.clone());
        Some(s)
    }
}

#[derive(Clone, Debug)]
struct OwnKeys {
    /// Changes when the keys do.
    id: u64,
    keys: Vec<PropKey>,
    /// From [`INDEX_AT`] keys on.
    index: Option<Index>,
}

impl OwnKeys {
    fn new(keys: Vec<PropKey>) -> Box<OwnKeys> {
        let mut o = Box::new(OwnKeys {
            id: new_id(),
            keys,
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
    vals: Vec<Prop>,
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
    /// The step that led here, if it was one from list `from`.
    pub fn step_from(&self, from: u64, protos: Protos) -> Option<Step> {
        let Keys::Shared(s) = &self.keys else {
            return None;
        };
        (s.parent.as_ref().map_or(NO_KEYS, |p| p.id) == from).then(|| Step {
            from,
            to: Rc::downgrade(s),
            protos,
        })
    }
    /// Take `step` with value `p`, if this has the list it starts from.
    #[inline]
    pub fn take_step(&mut self, step: &Step, p: Prop) -> bool {
        if self.list_id() != step.from {
            return false;
        }
        let Some(to) = step.to.upgrade() else {
            return false;
        };
        self.keys = Keys::Shared(to);
        self.vals.push(p);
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
    pub fn get(&self, k: &PropKey) -> Option<&Prop> {
        self.position(k).map(|i| &self.vals[i])
    }
    pub fn key_at(&self, i: usize) -> Option<&PropKey> {
        self.keys().get(i)
    }
    pub fn at_mut(&mut self, i: usize) -> &mut Prop {
        &mut self.vals[i]
    }
    pub fn at(&self, i: usize) -> &Prop {
        &self.vals[i]
    }
    pub fn get_mut(&mut self, k: &PropKey) -> Option<&mut Prop> {
        self.position(k).map(move |i| &mut self.vals[i])
    }
    pub fn contains(&self, k: &PropKey) -> bool {
        self.position(k).is_some()
    }
    pub fn insert(&mut self, k: PropKey, p: Prop) {
        // a list that some object continued with `k` has no `k` yet
        let next = match &self.keys {
            Keys::None => FIRST.with(|f| f.borrow_mut().find(&k)),
            Keys::Shared(s) => s.next.borrow_mut().find(&k),
            Keys::Own(_) => None,
        };
        if let Some(s) = next {
            self.keys = Keys::Shared(s);
            self.vals.push(p);
            return;
        }
        if let Some(i) = self.position(&k) {
            self.vals[i] = p;
            return;
        }
        self.vals.push(p);
        let longer = match &mut self.keys {
            Keys::None => FIRST.with(|f| f.borrow_mut().add(None, k.clone())),
            Keys::Shared(s) if s.keys.len() < MAX_SHARED => {
                s.next.borrow_mut().add(Some(s), k.clone())
            }
            Keys::Shared(_) => None,
            Keys::Own(o) => {
                if let Some(ix) = &mut o.index {
                    ix.insert(k.clone(), o.keys.len() as u32);
                }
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
                Keys::Own(OwnKeys::new(keys))
            }
        };
    }
    pub fn remove(&mut self, k: &PropKey) -> Option<Prop> {
        let i = self.position(k)?;
        if let Keys::Own(o) = &mut self.keys {
            o.keys.remove(i);
            o.set_index();
        } else {
            let mut keys = self.keys().to_vec();
            keys.remove(i);
            self.keys = Keys::Own(OwnKeys::new(keys));
        }
        Some(self.vals.remove(i))
    }
    pub fn iter(&self) -> impl Iterator<Item = (&PropKey, &Prop)> {
        self.keys().iter().zip(self.vals.iter())
    }
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&PropKey, &mut Prop)> {
        let keys = match &self.keys {
            Keys::None => &[][..],
            Keys::Shared(s) => &s.keys,
            Keys::Own(o) => &o.keys,
        };
        keys.iter().zip(self.vals.iter_mut())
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
}
