//! The natives behind `indexedDB` (see [`crate::idb`] and `idb.js`).

use std::sync::MutexGuard;

use kelp::{Call, JsResult, JsStr, Value, Vm};

use super::{host, natives};
use crate::idb::{Error, Position, Range, Units};
use crate::storage::{storage_origin, Store};

fn origin(vm: &mut Vm) -> Result<String, Value> {
    match host(vm).page.as_ref().and_then(|p| storage_origin(&p.url)) {
        Some(o) => Ok(o),
        None => Err(natives::dom_err(
            vm,
            "SecurityError",
            "IndexedDB is disabled for this document: it has no origin.",
        )),
    }
}

fn units(vm: &mut Vm, v: &Value) -> Result<Units, Value> {
    Ok(vm.to_string(v)?.units().to_vec())
}

fn text(vm: &mut Vm, v: &Value) -> Result<String, Value> {
    Ok(vm.to_string(v)?.to_rust())
}

/// An optional key: `null` and `undefined` are none.
fn key(vm: &mut Vm, v: &Value) -> Result<Option<Units>, Value> {
    if v.is_nullish() {
        Ok(None)
    } else {
        units(vm, v).map(Some)
    }
}

fn keys(vm: &mut Vm, v: &Value) -> Result<Vec<Units>, Value> {
    vm.array_items(v).iter().map(|k| units(vm, k)).collect()
}

/// `[lower, upper, lowerOpen, upperOpen]`
fn range(vm: &mut Vm, v: &Value) -> Result<Range, Value> {
    let a = vm.array_items(v);
    let at = |i: usize| a.get(i).cloned().unwrap_or(Value::Undefined);
    Ok(Range {
        lower: key(vm, &at(0))?,
        upper: key(vm, &at(1))?,
        lower_open: kelp::vm::truthy(&at(2)),
        upper_open: kelp::vm::truthy(&at(3)),
    })
}

fn string(u: Units) -> Value {
    Value::Str(JsStr::from_units(u))
}

/// Run `f` on the shared store.
fn store<R>(vm: &mut Vm, f: impl FnOnce(&mut Store) -> R) -> Result<R, Value> {
    let Some(env) = host(vm).env.as_ref() else {
        return Err(natives::dom_err(
            vm,
            "InvalidStateError",
            "No page to store for.",
        ));
    };
    let shared = env.storage.clone();
    let mut guard: MutexGuard<Store> = shared.lock().unwrap_or_else(|e| e.into_inner());
    Ok(f(&mut guard))
}

fn fail(vm: &mut Vm, e: Error) -> Value {
    let (name, msg) = match e {
        Error::Constraint => (
            "ConstraintError",
            "A constraint was not satisfied (a key already exists).",
        ),
        Error::Quota => ("QuotaExceededError", "IndexedDB is out of space."),
        Error::NotFound => ("NotFoundError", "The object store or index was not found."),
        Error::Inactive => ("TransactionInactiveError", "The transaction has finished."),
    };
    natives::dom_err(vm, name, msg)
}

/// `idb(op, …)`; see the calls in `idb.js`.
pub(crate) fn n_idb(vm: &mut Vm, c: &Call) -> JsResult {
    let op = text(vm, &c.arg(0))?;
    let a = |i: usize| c.arg(i);
    // calls about databases, for the page's origin
    match op.as_str() {
        "databases" => {
            let o = origin(vm)?;
            let list = store(vm, |s| s.idb.databases(&o))?;
            let list = list
                .into_iter()
                .map(|(name, version)| {
                    natives::array_of(vm, vec![Value::str(&name), Value::Num(version as f64)])
                })
                .collect();
            return Ok(natives::array_of(vm, list));
        }
        // version and schema, or null
        "describe" => {
            let o = origin(vm)?;
            let name = text(vm, &a(1))?;
            let found = store(vm, |s| {
                s.idb.database(&o, &name).map(|d| {
                    let stores: Vec<_> = d
                        .stores
                        .iter()
                        .map(|(n, st)| {
                            let indexes: Vec<_> = st
                                .indexes
                                .iter()
                                .map(|(n, i)| (n.clone(), i.key_path.clone(), i.unique, i.multi))
                                .collect();
                            (n.clone(), st.key_path.clone(), st.auto, indexes)
                        })
                        .collect();
                    (d.version, stores)
                })
            })?;
            let Some((version, stores)) = found else {
                return Ok(Value::Null);
            };
            let mut out = Vec::new();
            for (name, key_path, auto, indexes) in stores {
                let indexes = indexes
                    .into_iter()
                    .map(|(n, path, unique, multi)| {
                        let v = vec![
                            Value::str(&n),
                            Value::str(&path),
                            Value::Bool(unique),
                            Value::Bool(multi),
                        ];
                        natives::array_of(vm, v)
                    })
                    .collect();
                let indexes = natives::array_of(vm, indexes);
                let v = vec![
                    Value::str(&name),
                    Value::str(&key_path),
                    Value::Bool(auto),
                    indexes,
                ];
                out.push(natives::array_of(vm, v));
            }
            let out = natives::array_of(vm, out);
            return Ok(natives::array_of(vm, vec![Value::Num(version as f64), out]));
        }
        "deleteDatabase" => {
            let o = origin(vm)?;
            let name = text(vm, &a(1))?;
            store(vm, |s| s.idb.delete_database(&o, &name))?;
            return Ok(Value::Undefined);
        }
        "begin" => {
            let o = origin(vm)?;
            let name = text(vm, &a(1))?;
            let id = store(vm, |s| s.idb.begin(&o, &name))?;
            // to be aborted if the page goes away first
            host(vm).idb_txns.push(id);
            return Ok(Value::Num(id as f64));
        }
        _ => {}
    }
    // calls within a transaction, which belongs to this page
    let txn = vm.to_number(&a(1))? as u64;
    if !host(vm).idb_txns.contains(&txn) {
        return Err(fail(vm, Error::Inactive));
    }
    let result: Result<Value, Error> = match op.as_str() {
        "commit" | "abort" => {
            let commit = op == "commit";
            host(vm).idb_txns.retain(|&t| t != txn);
            store(vm, |s| {
                if commit {
                    s.idb.commit(txn)
                } else {
                    s.idb.abort(txn)
                }
            })?;
            Ok(Value::Undefined)
        }
        "setVersion" => {
            let version = vm.to_number(&a(2))? as u64;
            store(vm, |s| s.idb.set_version(txn, version))?.map(|_| Value::Undefined)
        }
        "createStore" => {
            let (name, path) = (text(vm, &a(2))?, text(vm, &a(3))?);
            let auto = kelp::vm::truthy(&a(4));
            store(vm, |s| s.idb.create_store(txn, &name, &path, auto))?.map(|_| Value::Undefined)
        }
        "deleteStore" => {
            let name = text(vm, &a(2))?;
            store(vm, |s| s.idb.delete_store(txn, &name))?.map(|_| Value::Undefined)
        }
        "createIndex" => {
            let (st, name) = (text(vm, &a(2))?, text(vm, &a(3))?);
            let path = text(vm, &a(4))?;
            let (unique, multi) = (kelp::vm::truthy(&a(5)), kelp::vm::truthy(&a(6)));
            store(vm, |s| {
                s.idb.create_index(txn, &st, &name, &path, unique, multi)
            })?
            .map(|_| Value::Undefined)
        }
        "deleteIndex" => {
            let (st, name) = (text(vm, &a(2))?, text(vm, &a(3))?);
            store(vm, |s| s.idb.delete_index(txn, &st, &name))?.map(|_| Value::Undefined)
        }
        "indexAdd" => {
            let (st, index) = (text(vm, &a(2))?, text(vm, &a(3))?);
            let primary = units(vm, &a(4))?;
            let k = keys(vm, &a(5))?;
            store(vm, |s| s.idb.index_add(txn, &st, &index, &primary, k))?.map(|_| Value::Undefined)
        }
        "generate" => {
            let st = text(vm, &a(2))?;
            store(vm, |s| s.idb.generate(txn, &st))?.map(Value::Num)
        }
        "bump" => {
            let st = text(vm, &a(2))?;
            let used = vm.to_number(&a(3))?;
            store(vm, |s| s.idb.bump(txn, &st, used))?.map(|_| Value::Undefined)
        }
        "put" => {
            let st = text(vm, &a(2))?;
            let k = units(vm, &a(3))?;
            let value = units(vm, &a(4))?;
            // the record and its copy in memory are about to be made
            cs_mem::check_grow(4 * (k.len() + value.len()));
            let mut index_keys = Vec::new();
            for pair in vm.array_items(&a(5)) {
                let pair = vm.array_items(&pair);
                if let [name, list] = pair.as_slice() {
                    index_keys.push((text(vm, name)?, keys(vm, list)?));
                }
            }
            let add = kelp::vm::truthy(&a(6));
            store(vm, |s| s.idb.put(txn, &st, k, value, index_keys, add))?.map(|_| Value::Undefined)
        }
        "delete" => {
            let st = text(vm, &a(2))?;
            let r = range(vm, &a(3))?;
            store(vm, |s| s.idb.delete(txn, &st, &r))?.map(|_| Value::Undefined)
        }
        "clear" => {
            let st = text(vm, &a(2))?;
            store(vm, |s| s.idb.clear(txn, &st))?.map(|_| Value::Undefined)
        }
        "count" => {
            let st = text(vm, &a(2))?;
            let index = key(vm, &a(3))?.map(|u| String::from_utf16_lossy(&u));
            let r = range(vm, &a(4))?;
            store(vm, |s| s.idb.count(txn, &st, index.as_deref(), &r))?
                .map(|n| Value::Num(n as f64))
        }
        // [[key, primaryKey, value], …]
        "scan" => {
            let st = text(vm, &a(2))?;
            let index = key(vm, &a(3))?.map(|u| String::from_utf16_lossy(&u));
            let r = range(vm, &a(4))?;
            let (reverse, unique) = (kelp::vm::truthy(&a(5)), kelp::vm::truthy(&a(6)));
            let from = vm.array_items(&a(7));
            let from = match from.as_slice() {
                [k, p, inclusive] => Some(Position {
                    key: units(vm, k)?,
                    primary: key(vm, p)?,
                    inclusive: kelp::vm::truthy(inclusive),
                }),
                _ => None,
            };
            let limit = vm.to_number(&a(8))? as usize;
            let found = store(vm, |s| {
                let index = index.as_deref();
                s.idb
                    .scan(txn, &st, index, &r, reverse, unique, from.as_ref(), limit)
            })?;
            match found {
                Ok(found) => {
                    let size: usize = found.iter().map(|f| f.0.len() + f.2.len()).sum();
                    cs_mem::check_grow(2 * size);
                    let list = found
                        .into_iter()
                        .map(|(k, p, v)| {
                            natives::array_of(vm, vec![string(k), string(p), string(v)])
                        })
                        .collect();
                    Ok(natives::array_of(vm, list))
                }
                Err(e) => Err(e),
            }
        }
        _ => return vm.type_error("idb: unknown call"),
    };
    result.map_err(|e| fail(vm, e))
}
