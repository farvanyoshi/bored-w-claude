//! Natives for what scripts ask the user: `alert()`, `confirm()` and
//! `prompt()`, which hold the script up until the answer is there; and
//! permissions, whose questions the tab handles (tab/asking.rs).

use std::time::Instant;

use cs_api::{DialogKind, DialogRequest, DialogResponse, LogLevel, Permission};
use cs_dom::NodeId;
use kelp::{Call, JsResult, Value, Vm};

use super::natives::{arg_node, arg_num, arg_str, page_mut, push_action};
use super::{host, net, Action, Js};
use crate::frame::TOP;

/// Alerts of one task that wait for the user to look at the tab, and
/// notifications one task can make.
const MAX_QUEUED: usize = 5;

fn queued(vm: &mut Vm, f: impl Fn(&Action) -> bool) -> usize {
    host(vm).actions.iter().filter(|a| f(a)).count()
}

fn warn(vm: &mut Vm, text: &str) {
    host(vm)
        .console
        .borrow_mut()
        .push((LogLevel::Warn, text.into()));
}

/// `dialog(0 alert | 1 confirm | 2 prompt, message, default)`: true for
/// OK, the text of a prompt, else null.
pub(super) fn n_dialog(vm: &mut Vm, c: &Call) -> JsResult {
    let what = arg_num(vm, c, 0)?;
    let message = arg_str(vm, c, 1)?;
    let default = arg_str(vm, c, 2)?;
    let kind = match what as u8 {
        0 => DialogKind::Alert,
        1 => DialogKind::Confirm,
        _ => DialogKind::Prompt { default },
    };
    let st = host(vm);
    let (Some(page), Some(env)) = (st.page.as_ref(), st.env.as_ref()) else {
        return Ok(Value::Null);
    };
    // not a stranger's: it would look like the tab's own
    let tree = env.tree.borrow();
    let allowed = page.sandbox.modals && tree.same(env.win, TOP);
    // a tab in the background doesn't hold up the one in front
    let ask = env
        .asking
        .ask
        .borrow()
        .clone()
        .filter(|_| tree.front && allowed);
    drop(tree);
    let origin = page.origin.serialized();
    let Some(ask) = ask else {
        if !allowed {
            warn(vm, "Blocked a dialog of a frame.");
        } else if kind != DialogKind::Alert {
            warn(
                vm,
                "A page can ask something only while its tab is shown: confirm() and prompt() were cancelled.",
            );
        } else if queued(vm, |a| matches!(a, Action::Alert(_))) < MAX_QUEUED {
            push_action(vm, Action::Alert(message));
        }
        return Ok(Value::Null);
    };
    let started = Instant::now();
    let answer = ask(DialogRequest {
        id: 0,
        kind,
        message,
        origin,
    });
    // the script wasn't running while it waited: don't charge its budget
    if let Some(d) = vm.deadline.as_mut() {
        *d += started.elapsed();
    }
    Ok(match answer {
        DialogResponse::Accept(Some(text)) => Value::str(&text),
        DialogResponse::Accept(None) => Value::Bool(true),
        _ => Value::Null,
    })
}

/// None: the user has to decide.
fn state(vm: &mut Vm, what: Permission) -> Option<bool> {
    let st = host(vm);
    match (st.page.as_ref(), st.env.as_ref()) {
        (Some(p), Some(e)) => e.asking.state(p, &e.tree.borrow(), e.win, what),
        _ => Some(false),
    }
}

fn arg_permission(vm: &mut Vm, c: &Call) -> Result<Option<Permission>, Value> {
    Ok(Permission::from_name(&arg_str(vm, c, 0)?))
}

/// `permission(name) -> "granted" | "denied" | "prompt"`
pub(super) fn n_permission(vm: &mut Vm, c: &Call) -> JsResult {
    let state = match arg_permission(vm, c)? {
        Some(p) => state(vm, p),
        None => Some(false),
    };
    Ok(Value::str(match state {
        Some(true) => "granted",
        Some(false) => "denied",
        None => "prompt",
    }))
}

/// `askPermission(name)`: the answer comes to the hook `permissionAnswered`.
pub(super) fn n_ask_permission(vm: &mut Vm, c: &Call) -> JsResult {
    if let Some(p) = arg_permission(vm, c)? {
        if state(vm, p).is_none() && !host(vm).actions.contains(&Action::Permission(p)) {
            push_action(vm, Action::Permission(p));
        }
    }
    Ok(Value::Undefined)
}

/// `activated()`: did the user just do something in the page?
pub(super) fn n_activated(vm: &mut Vm, _c: &Call) -> JsResult {
    let env = host(vm).env.as_ref();
    Ok(Value::Bool(
        env.is_some_and(|e| e.tree.borrow().activated(e.win)),
    ))
}

/// `position() -> [latitude, longitude] | null`
pub(super) fn n_position(vm: &mut Vm, _c: &Call) -> JsResult {
    let place = host(vm).env.as_ref().and_then(|e| e.asking.location);
    match place {
        Some((lat, lon)) if state(vm, Permission::Location) == Some(true) => {
            let v = vec![Value::Num(lat), Value::Num(lon)];
            Ok(Value::Obj(vm.new_array(v)))
        }
        _ => Ok(Value::Null),
    }
}

/// `notify(title, body)`
pub(super) fn n_notify(vm: &mut Vm, c: &Call) -> JsResult {
    let cut = |s: String, n: usize| s.chars().take(n).collect::<String>();
    let title = cut(arg_str(vm, c, 0)?, 200);
    let body = cut(arg_str(vm, c, 1)?, 1000);
    if queued(vm, |a| matches!(a, Action::Notify { .. })) < MAX_QUEUED {
        push_action(vm, Action::Notify { title, body });
    }
    Ok(Value::Undefined)
}

/// `noDevices()`: tell the user that the camera won't work here.
pub(super) fn n_no_devices(vm: &mut Vm, _c: &Call) -> JsResult {
    if !host(vm).actions.contains(&Action::NoDevices) {
        push_action(vm, Action::NoDevices);
    }
    Ok(Value::Undefined)
}

/// `secure()`: `isSecureContext`.
pub(super) fn n_secure(vm: &mut Vm, _c: &Call) -> JsResult {
    let st = host(vm);
    let secure = match (st.page.as_ref(), st.env.as_ref()) {
        (Some(p), Some(e)) => {
            let ok = |u: &cs_net::url::Url| u.is_potentially_trustworthy() && u.scheme != "data";
            ok(&p.origin.url) && e.tree.borrow().around(e.win).iter().all(|a| ok(&a.url))
        }
        _ => false,
    };
    Ok(Value::Bool(secure))
}

/// `[name, type, modified, content, path]`, the content as a binary string.
pub(super) fn file_value(vm: &mut Vm, f: &cs_dom::File) -> JsResult {
    if cs_mem::would_exceed(f.bytes.len() * 2) {
        return vm.type_error("the file is too large");
    }
    let v = vec![
        Value::str(&f.name),
        Value::str(&f.mime),
        Value::Num(f.modified),
        net::binary(&f.bytes),
        Value::str(&f.path),
    ];
    Ok(Value::Obj(vm.new_array(v)))
}

fn files_of(vm: &mut Vm, n: NodeId) -> Vec<cs_dom::File> {
    let p = host(vm).page.as_ref();
    p.and_then(|p| p.doc.files.get(&n))
        .cloned()
        .unwrap_or_default()
}

/// `filesKey(input)`: a number that changes with the files (0: none).
pub(super) fn n_files_key(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let first = files_of(vm, n).first().map_or(0, |f| f.id);
    Ok(Value::Num(first as f64))
}

/// `files(input) -> [file, …]` (see [`file_value`])
pub(super) fn n_files(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let files = files_of(vm, n);
    list(vm, &files, |vm, f| file_value(vm, f))
}

/// An array of what `make` makes of `items`.
pub(super) fn list<T>(
    vm: &mut Vm,
    items: &[T],
    make: impl Fn(&mut Vm, &T) -> JsResult,
) -> JsResult {
    let mut values = Vec::with_capacity(items.len());
    let mut pins = Vec::with_capacity(items.len());
    let mut failed = None;
    for i in items {
        match make(vm, i) {
            Ok(v) => {
                // nothing else holds it yet
                pins.push(vm.persist(v.clone()));
                values.push(v);
            }
            Err(e) => {
                failed = Some(e);
                break;
            }
        }
    }
    let out = vm.new_array(values);
    for p in pins {
        vm.unpersist(p);
    }
    failed.map_or(Ok(Value::Obj(out)), Err)
}

/// `clearFiles(input)`
pub(super) fn n_clear_files(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let p = page_mut(vm);
    if p.doc.files.remove(&n).is_some() {
        p.layout_dirty = true;
        p.paint_dirty = true;
    }
    Ok(Value::Undefined)
}

impl Js {
    pub fn permission_answered(&mut self, what: Permission, allowed: bool) {
        let args = [Value::str(what.name()), Value::Bool(allowed)];
        let f = Value::Obj(self.hooks.permission_answered);
        self.call_hook(f, &args, "permission request");
    }

    pub fn permissions_changed(&mut self) {
        let f = Value::Obj(self.hooks.permissions_changed);
        self.call_hook(f, &[], "change");
    }
}
