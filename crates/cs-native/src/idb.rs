//! IndexedDB's data: per origin, databases of object stores and their
//! indexes. The API (requests, transactions, events) is in `js/idb.js`,
//! which hands over keys already encoded so that they sort as IndexedDB
//! keys do (code unit order), and values serialized to strings.
//!
//! Like `localStorage`, an origin's databases are saved to one file in
//! `NativeOptions::storage_dir`, or kept in memory only when that is `None`
//! (`--temp-profile`). One origin may hold at most [`QUOTA`] bytes. An
//! origin with a transaction still open is not saved until it ends, so the
//! file never holds half a transaction.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// A key or a serialized value: UTF-16 code units, as the script has them.
pub(crate) type Units = Vec<u16>;

/// Bytes one origin may hold (keys and values, two per code unit).
pub(crate) const QUOTA: usize = 50 << 20;
const MAX_DATABASES: usize = 64;
const MAX_STORES: usize = 256;
const MAX_INDEXES: usize = 64;
/// What a record or index entry costs beyond its text.
const OVERHEAD: usize = 64;
const FLUSH_EVERY: Duration = Duration::from_secs(1);
const MAGIC: &[u8] = b"CSIDB1\n";

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum Error {
    Constraint,
    Quota,
    NotFound,
    Inactive,
}

#[derive(Clone, Default)]
struct Record {
    value: Units,
    /// What this record put into each index.
    index_keys: Vec<(String, Vec<Units>)>,
}

impl Record {
    fn cost(&self, key: &[u16]) -> usize {
        let index: usize = self
            .index_keys
            .iter()
            .flat_map(|(_, ks)| ks)
            .map(|k| 2 * (k.len() + key.len()) + OVERHEAD)
            .sum();
        2 * (key.len() + self.value.len()) + OVERHEAD + index
    }
}

#[derive(Clone)]
pub(crate) struct Index {
    /// The key path as `js/idb.js` wrote it (JSON).
    pub key_path: String,
    pub unique: bool,
    pub multi: bool,
    entries: BTreeMap<Units, BTreeSet<Units>>,
}

#[derive(Clone)]
pub(crate) struct ObjectStore {
    pub key_path: String,
    pub auto: bool,
    /// The key generator's next number.
    next: f64,
    records: BTreeMap<Units, Record>,
    pub indexes: BTreeMap<String, Index>,
}

impl ObjectStore {
    fn cost(&self) -> usize {
        self.records.iter().map(|(k, r)| r.cost(k)).sum()
    }

    fn unindex(&mut self, key: &[u16], record: &Record) {
        for (name, keys) in &record.index_keys {
            let Some(index) = self.indexes.get_mut(name) else {
                continue;
            };
            for k in keys {
                if let Some(set) = index.entries.get_mut(k) {
                    set.remove(key);
                    if set.is_empty() {
                        index.entries.remove(k);
                    }
                }
            }
        }
    }

    fn index(&mut self, key: &[u16], record: &Record) {
        for (name, keys) in &record.index_keys {
            let Some(index) = self.indexes.get_mut(name) else {
                continue;
            };
            for k in keys {
                index
                    .entries
                    .entry(k.clone())
                    .or_default()
                    .insert(key.to_vec());
            }
        }
    }

    /// Take the record at `key` out, with its index entries.
    fn take(&mut self, key: &[u16]) -> Option<Record> {
        let record = self.records.remove(key)?;
        self.unindex(key, &record);
        Some(record)
    }

    fn insert(&mut self, key: Units, record: Record) {
        self.index(&key, &record);
        self.records.insert(key, record);
    }
}

#[derive(Clone, Default)]
pub(crate) struct Database {
    pub version: u64,
    pub stores: BTreeMap<String, ObjectStore>,
}

#[derive(Default)]
struct Origin {
    databases: BTreeMap<String, Database>,
    bytes: usize,
}

impl Origin {
    fn recount(&mut self) {
        self.bytes = self
            .databases
            .values()
            .flat_map(|d| d.stores.values())
            .map(ObjectStore::cost)
            .sum();
    }
}

/// How to take one change of a transaction back.
enum Undo {
    Record {
        store: String,
        key: Units,
        old: Option<Record>,
    },
    Next {
        store: String,
        next: f64,
    },
    Store {
        store: String,
        old: Box<ObjectStore>,
    },
    /// The whole database as a version change found it.
    Database(Option<Box<Database>>),
}

struct Transaction {
    origin: String,
    database: String,
    undo: Vec<Undo>,
}

/// Bounds on keys; `None` is unbounded.
#[derive(Default, Clone)]
pub(crate) struct Range {
    pub lower: Option<Units>,
    pub upper: Option<Units>,
    pub lower_open: bool,
    pub upper_open: bool,
}

impl Range {
    /// None for a range that holds nothing (`BTreeMap::range` panics on an
    /// inverted or doubly excluded one).
    fn bounds(&self) -> Option<(Bound<&Units>, Bound<&Units>)> {
        fn side(key: &Option<Units>, open: bool) -> Bound<&Units> {
            match key {
                None => Bound::Unbounded,
                Some(k) if open => Bound::Excluded(k),
                Some(k) => Bound::Included(k),
            }
        }
        if let (Some(l), Some(u)) = (&self.lower, &self.upper) {
            if l > u || (l == u && (self.lower_open || self.upper_open)) {
                return None;
            }
        }
        Some((
            side(&self.lower, self.lower_open),
            side(&self.upper, self.upper_open),
        ))
    }
}

/// Where a cursor stands: it goes on from the key (and primary key).
pub(crate) struct Position {
    pub key: Units,
    pub primary: Option<Units>,
    pub inclusive: bool,
}

/// A record found: its key in what was searched, its primary key, its value.
pub(crate) type Found = (Units, Units, Units);

/// Every origin's databases.
#[derive(Default)]
pub(crate) struct Store {
    dir: Option<PathBuf>,
    origins: HashMap<String, Origin>,
    open: HashMap<u64, Transaction>,
    last_txn: u64,
    dirty: HashSet<String>,
    last_flush: Option<Instant>,
}

impl Store {
    pub fn new(dir: Option<PathBuf>) -> Store {
        let mut store = Store::default();
        store.dir = dir;
        store
    }

    fn origin(&mut self, name: &str) -> &mut Origin {
        if !self.origins.contains_key(name) {
            let loaded = self
                .dir
                .as_ref()
                .and_then(|d| std::fs::read(path(d, name)).ok())
                .and_then(|b| parse(&b))
                .unwrap_or_default();
            self.origins.insert(name.to_string(), loaded);
        }
        self.origins.get_mut(name).expect("just inserted")
    }

    pub fn database(&mut self, origin: &str, name: &str) -> Option<&Database> {
        self.origin(origin).databases.get(name)
    }

    pub fn databases(&mut self, origin: &str) -> Vec<(String, u64)> {
        let o = self.origin(origin);
        o.databases
            .iter()
            .map(|(n, d)| (n.clone(), d.version))
            .collect()
    }

    pub fn delete_database(&mut self, origin: &str, name: &str) {
        let o = self.origin(origin);
        if o.databases.remove(name).is_some() {
            o.recount();
            self.dirty.insert(origin.to_string());
        }
    }

    pub fn begin(&mut self, origin: &str, database: &str) -> u64 {
        self.last_txn += 1;
        self.open.insert(
            self.last_txn,
            Transaction {
                origin: origin.to_string(),
                database: database.to_string(),
                undo: Vec::new(),
            },
        );
        self.last_txn
    }

    pub fn commit(&mut self, txn: u64) {
        if let Some(t) = self.open.remove(&txn) {
            if !t.undo.is_empty() {
                self.dirty.insert(t.origin);
            }
        }
    }

    pub fn abort(&mut self, txn: u64) {
        let Some(t) = self.open.remove(&txn) else {
            return;
        };
        let o = self.origin(&t.origin);
        for u in t.undo.into_iter().rev() {
            if let Undo::Database(old) = u {
                match old {
                    Some(d) => o.databases.insert(t.database.clone(), *d),
                    None => o.databases.remove(&t.database),
                };
                continue;
            }
            let Some(db) = o.databases.get_mut(&t.database) else {
                continue;
            };
            match u {
                Undo::Record { store, key, old } => {
                    if let Some(s) = db.stores.get_mut(&store) {
                        s.take(&key);
                        if let Some(r) = old {
                            s.insert(key, r);
                        }
                    }
                }
                Undo::Next { store, next } => {
                    if let Some(s) = db.stores.get_mut(&store) {
                        s.next = next;
                    }
                }
                Undo::Store { store, old } => {
                    db.stores.insert(store, *old);
                }
                Undo::Database(_) => {}
            }
        }
        o.recount();
    }

    /// The transaction, its origin's totals and its database's entry.
    fn parts(&mut self, txn: u64) -> Result<(&mut Transaction, &mut Origin), Error> {
        let t = self.open.get_mut(&txn).ok_or(Error::Inactive)?;
        let o = self.origins.get_mut(&t.origin).ok_or(Error::Inactive)?;
        Ok((t, o))
    }

    fn object_store<'a>(
        o: &'a mut Origin,
        database: &str,
        store: &str,
    ) -> Result<&'a mut ObjectStore, Error> {
        o.databases
            .get_mut(database)
            .and_then(|d| d.stores.get_mut(store))
            .ok_or(Error::NotFound)
    }

    /// Start a version change: the database gets `version` (and exists from
    /// now on); aborting puts back what was there.
    pub fn set_version(&mut self, txn: u64, version: u64) -> Result<(), Error> {
        let (t, o) = self.parts(txn)?;
        let old = o.databases.get(&t.database).cloned().map(Box::new);
        if old.is_none() && o.databases.len() >= MAX_DATABASES {
            return Err(Error::Quota);
        }
        o.databases.entry(t.database.clone()).or_default().version = version;
        t.undo.push(Undo::Database(old));
        Ok(())
    }

    /// Only in a version change: its undo entry covers the schema.
    pub fn create_store(
        &mut self,
        txn: u64,
        name: &str,
        key_path: &str,
        auto: bool,
    ) -> Result<(), Error> {
        let (t, o) = self.parts(txn)?;
        let db = o.databases.get_mut(&t.database).ok_or(Error::NotFound)?;
        if db.stores.contains_key(name) {
            return Err(Error::Constraint);
        }
        if db.stores.len() >= MAX_STORES {
            return Err(Error::Quota);
        }
        db.stores.insert(
            name.to_string(),
            ObjectStore {
                key_path: key_path.to_string(),
                auto,
                next: 1.0,
                records: BTreeMap::new(),
                indexes: BTreeMap::new(),
            },
        );
        Ok(())
    }

    pub fn delete_store(&mut self, txn: u64, name: &str) -> Result<(), Error> {
        let (t, o) = self.parts(txn)?;
        let db = o.databases.get_mut(&t.database).ok_or(Error::NotFound)?;
        db.stores.remove(name).ok_or(Error::NotFound)?;
        o.recount();
        Ok(())
    }

    pub fn create_index(
        &mut self,
        txn: u64,
        store: &str,
        name: &str,
        key_path: &str,
        unique: bool,
        multi: bool,
    ) -> Result<(), Error> {
        let (t, o) = self.parts(txn)?;
        let s = Self::object_store(o, &t.database, store)?;
        if s.indexes.contains_key(name) {
            return Err(Error::Constraint);
        }
        if s.indexes.len() >= MAX_INDEXES {
            return Err(Error::Quota);
        }
        s.indexes.insert(
            name.to_string(),
            Index {
                key_path: key_path.to_string(),
                unique,
                multi,
                entries: BTreeMap::new(),
            },
        );
        Ok(())
    }

    pub fn delete_index(&mut self, txn: u64, store: &str, name: &str) -> Result<(), Error> {
        let (t, o) = self.parts(txn)?;
        let s = Self::object_store(o, &t.database, store)?;
        s.indexes.remove(name).ok_or(Error::NotFound)?;
        for r in s.records.values_mut() {
            r.index_keys.retain(|(n, _)| n != name);
        }
        o.recount();
        Ok(())
    }

    /// Enter the record at `primary` into an index made after it.
    pub fn index_add(
        &mut self,
        txn: u64,
        store: &str,
        index: &str,
        primary: &[u16],
        keys: Vec<Units>,
    ) -> Result<(), Error> {
        let (t, o) = self.parts(txn)?;
        let s = Self::object_store(o, &t.database, store)?;
        let i = s.indexes.get_mut(index).ok_or(Error::NotFound)?;
        if i.unique && keys.iter().any(|k| i.entries.contains_key(k)) {
            return Err(Error::Constraint);
        }
        let cost: usize = keys
            .iter()
            .map(|k| 2 * (k.len() + primary.len()) + OVERHEAD)
            .sum();
        if o.bytes + cost > QUOTA {
            return Err(Error::Quota);
        }
        let s = Self::object_store(o, &t.database, store)?;
        let Some(r) = s.records.get_mut(primary) else {
            return Err(Error::NotFound);
        };
        r.index_keys.push((index.to_string(), keys.clone()));
        let i = s.indexes.get_mut(index).ok_or(Error::NotFound)?;
        for k in keys {
            i.entries.entry(k).or_default().insert(primary.to_vec());
        }
        o.bytes += cost;
        Ok(())
    }

    /// The key generator's next number, which it then moves past.
    pub fn generate(&mut self, txn: u64, store: &str) -> Result<f64, Error> {
        let (t, o) = self.parts(txn)?;
        let s = Self::object_store(o, &t.database, store)?;
        let n = s.next;
        if n > 9_007_199_254_740_992.0 {
            return Err(Error::Constraint);
        }
        s.next = n + 1.0;
        t.undo.push(Undo::Next {
            store: store.to_string(),
            next: n,
        });
        Ok(n)
    }

    /// A number used as a key moves the generator past it.
    pub fn bump(&mut self, txn: u64, store: &str, used: f64) -> Result<(), Error> {
        let (t, o) = self.parts(txn)?;
        let s = Self::object_store(o, &t.database, store)?;
        let next = used.min(9_007_199_254_740_992.0).floor() + 1.0;
        if next > s.next {
            t.undo.push(Undo::Next {
                store: store.to_string(),
                next: s.next,
            });
            s.next = next;
        }
        Ok(())
    }

    pub fn put(
        &mut self,
        txn: u64,
        store: &str,
        key: Units,
        value: Units,
        index_keys: Vec<(String, Vec<Units>)>,
        no_overwrite: bool,
    ) -> Result<(), Error> {
        let (t, o) = self.parts(txn)?;
        let s = Self::object_store(o, &t.database, store)?;
        let old = s.records.get(&key);
        if no_overwrite && old.is_some() {
            return Err(Error::Constraint);
        }
        for (name, keys) in &index_keys {
            let Some(i) = s.indexes.get(name).filter(|i| i.unique) else {
                continue;
            };
            let taken = |k| {
                i.entries
                    .get(k)
                    .is_some_and(|set| set.iter().any(|p| *p != key))
            };
            if keys.iter().any(taken) {
                return Err(Error::Constraint);
            }
        }
        let old_cost = old.map_or(0, |r| r.cost(&key));
        let record = Record { value, index_keys };
        let new_cost = record.cost(&key);
        if o.bytes - old_cost + new_cost > QUOTA {
            return Err(Error::Quota);
        }
        o.bytes = o.bytes - old_cost + new_cost;
        let s = Self::object_store(o, &t.database, store)?;
        let old = s.take(&key);
        t.undo.push(Undo::Record {
            store: store.to_string(),
            key: key.clone(),
            old,
        });
        s.insert(key, record);
        Ok(())
    }

    pub fn delete(&mut self, txn: u64, store: &str, range: &Range) -> Result<(), Error> {
        let (t, o) = self.parts(txn)?;
        let s = Self::object_store(o, &t.database, store)?;
        let keys: Vec<Units> = match range.bounds() {
            Some(b) => s
                .records
                .range::<Units, _>(b)
                .map(|(k, _)| k.clone())
                .collect(),
            None => return Ok(()),
        };
        let mut freed = 0;
        for key in keys {
            let old = s.take(&key);
            freed += old.as_ref().map_or(0, |r| r.cost(&key));
            t.undo.push(Undo::Record {
                store: store.to_string(),
                key,
                old,
            });
        }
        o.bytes -= freed;
        Ok(())
    }

    pub fn clear(&mut self, txn: u64, store: &str) -> Result<(), Error> {
        let (t, o) = self.parts(txn)?;
        let s = Self::object_store(o, &t.database, store)?;
        let old = Box::new(s.clone());
        let freed = s.cost();
        s.records.clear();
        for i in s.indexes.values_mut() {
            i.entries.clear();
        }
        o.bytes -= freed;
        t.undo.push(Undo::Store {
            store: store.to_string(),
            old,
        });
        Ok(())
    }

    /// Up to `limit` records of the store, or of one of its indexes, in
    /// `range`, in key order (backwards with `reverse`), going on from
    /// `from`. With `unique`, one record per key of an index: the one with
    /// the lowest primary key.
    #[allow(clippy::too_many_arguments)]
    pub fn scan(
        &mut self,
        txn: u64,
        store: &str,
        index: Option<&str>,
        range: &Range,
        reverse: bool,
        unique: bool,
        from: Option<&Position>,
        limit: usize,
    ) -> Result<Vec<Found>, Error> {
        let (t, o) = self.parts(txn)?;
        let s = Self::object_store(o, &t.database, store)?;
        let index = match index {
            Some(n) => Some(s.indexes.get(n).ok_or(Error::NotFound)?),
            None => None,
        };
        let mut out = Vec::new();
        // nothing before the cursor's key need be walked
        let mut range = range.clone();
        if let Some(f) = from {
            let (bound, open) = if reverse {
                (&mut range.upper, &mut range.upper_open)
            } else {
                (&mut range.lower, &mut range.lower_open)
            };
            let tighter = bound
                .as_ref()
                .is_none_or(|b| if reverse { f.key < *b } else { f.key > *b });
            if tighter {
                *bound = Some(f.key.clone());
                *open = false;
            }
        }
        let Some(bounds) = range.bounds() else {
            return Ok(out);
        };
        // is (key, primary) past where the cursor stands?
        let past = |key: &[u16], primary: &[u16]| {
            let Some(f) = from else { return true };
            let mut order = key.cmp(&f.key);
            if let Some(p) = &f.primary {
                order = order.then_with(|| primary.cmp(p));
            }
            if reverse {
                order = order.reverse();
            }
            order.is_gt() || (f.inclusive && order.is_eq())
        };
        match index {
            None => {
                let it = s.records.range::<Units, _>(bounds);
                let mut push = |(k, r): (&Units, &Record)| {
                    if past(k, k) {
                        out.push((k.clone(), k.clone(), r.value.clone()));
                    }
                    out.len() < limit
                };
                if limit > 0 {
                    if reverse {
                        let _ = it.rev().all(&mut push);
                    } else {
                        let _ = it.into_iter().all(&mut push);
                    }
                }
            }
            Some(index) => {
                let it = index.entries.range::<Units, _>(bounds);
                let mut push = |(k, set): (&Units, &BTreeSet<Units>)| {
                    let mut add = |p: &Units| {
                        if out.len() < limit && past(k, p) {
                            let value = s.records.get(p).map(|r| r.value.clone());
                            out.push((k.clone(), p.clone(), value.unwrap_or_default()));
                            return !unique && out.len() < limit;
                        }
                        out.len() < limit
                    };
                    // within the cursor's key, go on from its primary key
                    let at = from
                        .filter(|f| f.key == *k)
                        .and_then(|f| f.primary.as_ref());
                    let rest = match at {
                        Some(p) if reverse => (Bound::Unbounded, Bound::Included(p)),
                        Some(p) => (Bound::Included(p), Bound::Unbounded),
                        None => (Bound::Unbounded, Bound::Unbounded),
                    };
                    let mut rest = set.range::<Units, _>(rest);
                    if unique {
                        // the lowest primary key stands for its key
                        if let Some(p) = set.first() {
                            add(p);
                        }
                    } else if reverse {
                        let _ = rest.rev().all(&mut add);
                    } else {
                        let _ = rest.all(&mut add);
                    }
                    out.len() < limit
                };
                if limit > 0 {
                    if reverse {
                        let _ = it.rev().all(&mut push);
                    } else {
                        let _ = it.into_iter().all(&mut push);
                    }
                }
            }
        }
        Ok(out)
    }

    pub fn count(
        &mut self,
        txn: u64,
        store: &str,
        index: Option<&str>,
        range: &Range,
    ) -> Result<usize, Error> {
        let (t, o) = self.parts(txn)?;
        let s = Self::object_store(o, &t.database, store)?;
        let Some(bounds) = range.bounds() else {
            return Ok(0);
        };
        Ok(match index {
            None => s.records.range::<Units, _>(bounds).count(),
            Some(n) => {
                let i = s.indexes.get(n).ok_or(Error::NotFound)?;
                i.entries
                    .range::<Units, _>(bounds)
                    .map(|(_, set)| set.len())
                    .sum()
            }
        })
    }

    /// Is there something to save, and may it be saved now?
    pub fn flush_due(&self) -> Option<Instant> {
        let ready = self.dir.is_some() && self.dirty.iter().any(|o| !self.busy(o));
        ready.then(|| {
            self.last_flush
                .map_or_else(Instant::now, |t| t + FLUSH_EVERY)
        })
    }

    fn busy(&self, origin: &str) -> bool {
        self.open
            .values()
            .any(|t| t.origin == origin && !t.undo.is_empty())
    }

    /// Write changed origins to their files (atomically: a temporary file,
    /// then a rename).
    pub fn flush(&mut self) -> Vec<String> {
        let mut errors = Vec::new();
        self.last_flush = Some(Instant::now());
        let Some(dir) = self.dir.clone() else {
            self.dirty.clear();
            return errors;
        };
        let ready: Vec<String> = self
            .dirty
            .iter()
            .filter(|o| !self.busy(o))
            .cloned()
            .collect();
        for name in ready {
            self.dirty.remove(&name);
            let Some(o) = self.origins.get(&name) else {
                continue;
            };
            let file = path(&dir, &name);
            let result = if o.databases.is_empty() {
                match std::fs::remove_file(&file) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                    _ => Ok(()),
                }
            } else {
                let tmp = file.with_extension("idbtmp");
                std::fs::create_dir_all(&dir)
                    .and_then(|_| std::fs::write(&tmp, serialize(o)))
                    .and_then(|_| std::fs::rename(&tmp, &file))
            };
            if let Err(e) = result {
                errors.push(format!("IndexedDB: can't save {}: {e}", file.display()));
            }
        }
        errors
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let open: Vec<u64> = self.open.keys().copied().collect();
        for t in open {
            self.abort(t);
        }
        for e in self.flush() {
            eprintln!("{e}");
        }
    }
}

fn path(dir: &Path, origin: &str) -> PathBuf {
    dir.join(crate::storage::file_name(origin))
        .with_extension("idb")
}

// The file: the magic, then counted lists, numbers little-endian.

fn put_len(out: &mut Vec<u8>, n: usize) {
    out.extend_from_slice(&(n as u32).to_le_bytes());
}

fn put_units(out: &mut Vec<u8>, u: &[u16]) {
    put_len(out, u.len());
    out.extend(u.iter().flat_map(|c| c.to_le_bytes()));
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    put_len(out, s.len());
    out.extend_from_slice(s.as_bytes());
}

fn serialize(o: &Origin) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    put_len(&mut out, o.databases.len());
    for (name, db) in &o.databases {
        put_str(&mut out, name);
        out.extend_from_slice(&db.version.to_le_bytes());
        put_len(&mut out, db.stores.len());
        for (name, s) in &db.stores {
            put_str(&mut out, name);
            put_str(&mut out, &s.key_path);
            out.push(s.auto as u8);
            out.extend_from_slice(&s.next.to_le_bytes());
            put_len(&mut out, s.indexes.len());
            for (name, i) in &s.indexes {
                put_str(&mut out, name);
                put_str(&mut out, &i.key_path);
                out.push(i.unique as u8 | (i.multi as u8) << 1);
            }
            put_len(&mut out, s.records.len());
            for (key, r) in &s.records {
                put_units(&mut out, key);
                put_units(&mut out, &r.value);
                put_len(&mut out, r.index_keys.len());
                for (name, keys) in &r.index_keys {
                    put_str(&mut out, name);
                    put_len(&mut out, keys.len());
                    for k in keys {
                        put_units(&mut out, k);
                    }
                }
            }
        }
    }
    out
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }
    fn byte(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn len(&mut self) -> Option<usize> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?) as usize)
    }
    fn eight(&mut self) -> Option<[u8; 8]> {
        self.take(8)?.try_into().ok()
    }
    fn string(&mut self) -> Option<String> {
        let n = self.len()?;
        String::from_utf8(self.take(n)?.to_vec()).ok()
    }
    fn units(&mut self) -> Option<Units> {
        let n = self.len()?;
        let bytes = self.take(n.checked_mul(2)?)?;
        Some(
            bytes
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect(),
        )
    }
}

/// None for a file that is cut off or not ours. (Counts are not trusted
/// for allocation: each item must really be there.)
fn parse(bytes: &[u8]) -> Option<Origin> {
    let mut r = Reader(bytes.strip_prefix(MAGIC)?);
    let mut o = Origin::default();
    for _ in 0..r.len()? {
        let name = r.string()?;
        let mut db = Database {
            version: u64::from_le_bytes(r.eight()?),
            stores: BTreeMap::new(),
        };
        for _ in 0..r.len()? {
            let name = r.string()?;
            let mut s = ObjectStore {
                key_path: r.string()?,
                auto: r.byte()? != 0,
                next: f64::from_le_bytes(r.eight()?),
                records: BTreeMap::new(),
                indexes: BTreeMap::new(),
            };
            for _ in 0..r.len()? {
                let name = r.string()?;
                let key_path = r.string()?;
                let flags = r.byte()?;
                let index = Index {
                    key_path,
                    unique: flags & 1 != 0,
                    multi: flags & 2 != 0,
                    entries: BTreeMap::new(),
                };
                s.indexes.insert(name, index);
            }
            for _ in 0..r.len()? {
                let key = r.units()?;
                let mut record = Record {
                    value: r.units()?,
                    index_keys: Vec::new(),
                };
                for _ in 0..r.len()? {
                    let name = r.string()?;
                    let mut keys = Vec::new();
                    for _ in 0..r.len()? {
                        keys.push(r.units()?);
                    }
                    record.index_keys.push((name, keys));
                }
                s.insert(key, record);
            }
            db.stores.insert(name, s);
        }
        o.databases.insert(name, db);
    }
    o.recount();
    Some(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Units {
        s.encode_utf16().collect()
    }

    /// A store "s" with a unique index "i" holding `records`.
    fn filled(st: &mut Store, records: &[(&str, &str)]) -> u64 {
        st.origin("o");
        let t = st.begin("o", "db");
        st.set_version(t, 1).unwrap();
        st.create_store(t, "s", "null", false).unwrap();
        st.create_index(t, "s", "i", "\"x\"", true, false).unwrap();
        for (k, i) in records {
            let index = vec![("i".to_string(), vec![u(i)])];
            st.put(t, "s", u(k), u("v"), index, false).unwrap();
        }
        t
    }

    fn keys(st: &mut Store, t: u64, index: Option<&str>, reverse: bool) -> Vec<String> {
        st.scan(
            t,
            "s",
            index,
            &Range::default(),
            reverse,
            false,
            None,
            usize::MAX,
        )
        .unwrap()
        .iter()
        .map(|f| String::from_utf16_lossy(&f.1))
        .collect()
    }

    #[test]
    fn abort_takes_everything_back() {
        let mut st = Store::new(None);
        let t = filled(&mut st, &[("a", "2"), ("b", "1")]);
        st.commit(t);
        let bytes = st.origin("o").bytes;
        let t = st.begin("o", "db");
        let index = vec![("i".to_string(), vec![u("3")])];
        st.put(t, "s", u("a"), u("new"), index, false).unwrap();
        st.clear(t, "s").unwrap();
        st.put(t, "s", u("c"), u("v"), Vec::new(), false).unwrap();
        st.abort(t);
        let t = st.begin("o", "db");
        assert_eq!(keys(&mut st, t, None, false), ["a", "b"]);
        assert_eq!(keys(&mut st, t, Some("i"), false), ["b", "a"]);
        assert_eq!(keys(&mut st, t, Some("i"), true), ["a", "b"]);
        assert_eq!(st.origin("o").bytes, bytes);
    }

    #[test]
    fn limits_and_constraints() {
        let mut st = Store::new(None);
        let t = filled(&mut st, &[("a", "1")]);
        let same = vec![("i".to_string(), vec![u("1")])];
        assert_eq!(
            st.put(t, "s", u("b"), u("v"), same, false),
            Err(Error::Constraint)
        );
        assert_eq!(
            st.put(t, "s", u("a"), u("v"), Vec::new(), true),
            Err(Error::Constraint)
        );
        let big = vec![0; QUOTA / 2];
        assert_eq!(
            st.put(t, "s", u("b"), big, Vec::new(), false),
            Err(Error::Quota)
        );
    }

    #[test]
    fn saves_and_loads() {
        let dir = std::env::temp_dir().join(format!("cs-idb-{}", std::process::id()));
        {
            let mut st = Store::new(Some(dir.clone()));
            let t = filled(&mut st, &[("a", "1")]);
            assert!(st.flush_due().is_none(), "not with a transaction open");
            st.commit(t);
            assert!(st.flush().is_empty());
        }
        let mut st = Store::new(Some(dir.clone()));
        assert_eq!(st.databases("o"), [("db".to_string(), 1)]);
        let t = st.begin("o", "db");
        assert_eq!(keys(&mut st, t, Some("i"), false), ["a"]);
        // a damaged file is an empty origin, not a crash
        let file = path(&dir, "o");
        let bytes = std::fs::read(&file).unwrap();
        for cut in 0..bytes.len() {
            assert!(parse(&bytes[..cut]).is_none_or(|o| o.databases.len() <= 1));
        }
        drop(st);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
