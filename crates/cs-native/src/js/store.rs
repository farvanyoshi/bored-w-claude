//! The natives behind `localStorage` and `sessionStorage` (see
//! [`crate::storage`]). `kind` is `"local"` or `"session"`.

use kelp::{Call, JsResult, Value, Vm};

use super::{host, natives};
use crate::storage::{storage_origin, Area, Change};

/// The page's storage origin and whether `kind` is `localStorage`; a
/// `SecurityError` for documents without an origin.
fn target(vm: &mut Vm, c: &Call) -> Result<(String, bool), Value> {
    let kind = vm.to_string(&c.arg(0))?.to_rust();
    let origin = host(vm).page.as_ref().and_then(|p| storage_origin(&p.url));
    match origin {
        Some(o) => Ok((o, kind == "local")),
        None => Err(natives::dom_err(
            vm,
            "SecurityError",
            "Storage is disabled for this document: it has no origin.",
        )),
    }
}

/// Run `f` on the area.
fn with_area<R>(
    vm: &mut Vm,
    origin: &str,
    local: bool,
    f: impl FnOnce(&mut Area) -> R,
) -> Option<R> {
    let env = host(vm).env.as_ref()?;
    if local {
        let mut store = env.storage.lock().unwrap_or_else(|e| e.into_inner());
        Some(f(store.area(origin)))
    } else {
        let mut areas = env.session.borrow_mut();
        Some(f(areas.entry(origin.to_string()).or_default()))
    }
}

/// `localStorage` changed: save it later and tell the other tabs.
fn changed(vm: &mut Vm, origin: &str, key: Option<&str>, old: Option<String>, new: Option<&str>) {
    let st = host(vm);
    let (Some(env), Some(page)) = (st.env.as_ref(), st.page.as_ref()) else {
        return;
    };
    let change = Change {
        origin: origin.to_string(),
        tab: env.tab_id,
        key: key.map(str::to_string),
        old,
        new: new.map(str::to_string),
        url: page.url.to_string(),
    };
    env.storage
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .changed(change);
    (env.waker)();
}

fn opt(v: Option<&str>) -> Value {
    v.map(Value::str).unwrap_or(Value::Null)
}

/// `storageLength(kind)`
pub(crate) fn n_length(vm: &mut Vm, c: &Call) -> JsResult {
    let (origin, local) = target(vm, c)?;
    let n = with_area(vm, &origin, local, |a| a.len()).unwrap_or(0);
    Ok(Value::Num(n as f64))
}

/// `storageKey(kind, index) -> string | null`
pub(crate) fn n_key(vm: &mut Vm, c: &Call) -> JsResult {
    let (origin, local) = target(vm, c)?;
    let i = vm.to_number(&c.arg(1))?;
    let k = with_area(vm, &origin, local, |a| {
        (i >= 0.0)
            .then(|| a.key(i as usize).map(str::to_string))
            .flatten()
    });
    Ok(opt(k.flatten().as_deref()))
}

/// `storageKeys(kind) -> [key, …]`
pub(crate) fn n_keys(vm: &mut Vm, c: &Call) -> JsResult {
    let (origin, local) = target(vm, c)?;
    let keys: Vec<Value> =
        with_area(vm, &origin, local, |a| a.keys().map(Value::str).collect()).unwrap_or_default();
    Ok(Value::Obj(vm.new_array(keys)))
}

/// `storageGet(kind, key) -> string | null`
pub(crate) fn n_get(vm: &mut Vm, c: &Call) -> JsResult {
    let (origin, local) = target(vm, c)?;
    let key = vm.to_string(&c.arg(1))?.to_rust();
    let v = with_area(vm, &origin, local, |a| a.get(&key).map(str::to_string));
    Ok(opt(v.flatten().as_deref()))
}

/// `storageSet(kind, key, value)`: a `QuotaExceededError` when it doesn't fit.
pub(crate) fn n_set(vm: &mut Vm, c: &Call) -> JsResult {
    let (origin, local) = target(vm, c)?;
    let key = vm.to_string(&c.arg(1))?.to_rust();
    let value = vm.to_string(&c.arg(2))?.to_rust();
    match with_area(vm, &origin, local, |a| a.set(&key, &value)) {
        Some(Err(())) => Err(natives::dom_err(
            vm,
            "QuotaExceededError",
            &format!("Failed to execute 'setItem' on 'Storage': Setting the value of '{key}' exceeded the quota."),
        )),
        Some(Ok(old)) => {
            if local && old.as_deref() != Some(value.as_str()) {
                changed(vm, &origin, Some(&key), old, Some(&value));
            }
            Ok(Value::Undefined)
        }
        None => Ok(Value::Undefined),
    }
}

/// `storageRemove(kind, key)`
pub(crate) fn n_remove(vm: &mut Vm, c: &Call) -> JsResult {
    let (origin, local) = target(vm, c)?;
    let key = vm.to_string(&c.arg(1))?.to_rust();
    if let Some(Some(old)) = with_area(vm, &origin, local, |a| a.remove(&key)) {
        if local {
            changed(vm, &origin, Some(&key), Some(old), None);
        }
    }
    Ok(Value::Undefined)
}

/// `storageClear(kind)`
pub(crate) fn n_clear(vm: &mut Vm, c: &Call) -> JsResult {
    let (origin, local) = target(vm, c)?;
    if with_area(vm, &origin, local, |a| a.clear()) == Some(true) && local {
        changed(vm, &origin, None, None, None);
    }
    Ok(Value::Undefined)
}
