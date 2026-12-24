//! What scripts know of the other windows of their tab: natives over the
//! [`Tree`] for `frames.js`, which makes `parent`, `contentWindow` and
//! `postMessage` out of them. A window is a number here; who
//! may do what to it is checked on this side.

use cs_dom::{NodeId, ROOT};
use kelp::{Call, JsResult, Value, Vm};

use super::clone::{serialize, Message};
use super::natives::{self, arg_node, arg_str, dom_err, page_mut, s};
use super::{host, Action, Js};
use crate::frame::{Dest, Initiator, Mail, Tree, WinId};

fn this_window(vm: &mut Vm) -> WinId {
    host(vm).env.as_ref().map_or(0, |e| e.win)
}

fn with_tree<R>(vm: &mut Vm, f: impl FnOnce(&mut Tree) -> R) -> Option<R> {
    let tree = host(vm).env.as_ref()?.tree.clone();
    let r = f(&mut tree.borrow_mut());
    Some(r)
}

fn arg_id(vm: &mut Vm, c: &Call, i: usize) -> Result<u32, Value> {
    Ok(natives::arg_num(vm, c, i)? as u32)
}

fn id_or_null(id: Option<u32>) -> JsResult {
    Ok(id.map_or(Value::Null, |i| Value::Num(i as f64)))
}

fn security(vm: &mut Vm, msg: &str) -> Value {
    dom_err(vm, "SecurityError", msg)
}

/// The window of the frame element `n`, opened if it is new.
pub(super) fn window_of(vm: &mut Vm, n: NodeId) -> Option<WinId> {
    let win = this_window(vm);
    let d = &page_mut(vm).doc;
    if !d.is(n, "iframe") || d.composed_ancestors(n).last() != Some(ROOT) {
        return None;
    }
    let name = d.attr(n, "name").unwrap_or_default().to_string();
    let sandbox = d.attr(n, "sandbox").map(str::to_string);
    with_tree(vm, |t| t.open(win, n, &name, sandbox.as_deref()).ok())?
}

fn n_frame_window(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    id_or_null(window_of(vm, n))
}

fn n_self(vm: &mut Vm, _c: &Call) -> JsResult {
    Ok(Value::Num(this_window(vm) as f64))
}

/// `winParent(id)`: the window itself if it is the tab's page.
fn n_parent(vm: &mut Vm, c: &Call) -> JsResult {
    let id = arg_id(vm, c, 0)?;
    let p = with_tree(vm, |t| t.is_open(id).then(|| t.parent(id).unwrap_or(id)));
    id_or_null(p.flatten())
}

fn n_is_open(vm: &mut Vm, c: &Call) -> JsResult {
    let id = arg_id(vm, c, 0)?;
    Ok(Value::Bool(
        with_tree(vm, |t| t.is_open(id)).unwrap_or(false),
    ))
}

fn may_reach(vm: &mut Vm, id: WinId) -> bool {
    let win = this_window(vm);
    with_tree(vm, |t| t.same(win, id)).unwrap_or(false)
}

/// `winSame(id)`: may this page look into the window?
fn n_same(vm: &mut Vm, c: &Call) -> JsResult {
    let id = arg_id(vm, c, 0)?;
    Ok(Value::Bool(may_reach(vm, id)))
}

/// The frames in the window `id`; those of this page as its document is now.
fn kids(vm: &mut Vm, id: WinId) -> Vec<WinId> {
    if id != this_window(vm) {
        return with_tree(vm, |t| t.kids(id)).unwrap_or_default();
    }
    let d = &page_mut(vm).doc;
    let nodes: Vec<NodeId> = d.descendants(ROOT).filter(|&n| d.is(n, "iframe")).collect();
    nodes.into_iter().filter_map(|n| window_of(vm, n)).collect()
}

fn n_length(vm: &mut Vm, c: &Call) -> JsResult {
    let id = arg_id(vm, c, 0)?;
    Ok(Value::Num(kids(vm, id).len() as f64))
}

fn n_kid(vm: &mut Vm, c: &Call) -> JsResult {
    let id = arg_id(vm, c, 0)?;
    let i = arg_id(vm, c, 1)? as usize;
    id_or_null(kids(vm, id).get(i).copied())
}

/// `winNamed(id, name)`: the frame of `id` with that name.
fn n_named(vm: &mut Vm, c: &Call) -> JsResult {
    let id = arg_id(vm, c, 0)?;
    let name = arg_str(vm, c, 1)?;
    let all = kids(vm, id);
    let found = with_tree(vm, |t| all.into_iter().find(|&k| t.name(k) == name));
    id_or_null(found.flatten())
}

fn n_name(vm: &mut Vm, c: &Call) -> JsResult {
    let id = arg_id(vm, c, 0)?;
    if !may_reach(vm, id) {
        return Err(security(vm, "The window's page is of another origin."));
    }
    let name = with_tree(vm, |t| t.name(id).to_string());
    Ok(s(&name.unwrap_or_default()))
}

fn n_set_name(vm: &mut Vm, c: &Call) -> JsResult {
    let name = arg_str(vm, c, 0)?;
    let win = this_window(vm);
    cs_mem::check_grow(name.len());
    with_tree(vm, |t| t.set_name(win, &name));
    Ok(Value::Undefined)
}

/// `winUrl(id)`, for pages of the same origin.
fn n_url(vm: &mut Vm, c: &Call) -> JsResult {
    let id = arg_id(vm, c, 0)?;
    if !may_reach(vm, id) {
        return Err(security(vm, "The window's page is of another origin."));
    }
    let url = with_tree(vm, |t| t.url(id).map(|u| u.to_string()));
    Ok(s(&url.flatten().unwrap_or_default()))
}

fn n_origin(vm: &mut Vm, _c: &Call) -> JsResult {
    Ok(s(&page_mut(vm).origin.serialized()))
}

/// `ancestorOrigins()`, from the inside out.
fn n_ancestor_origins(vm: &mut Vm, _c: &Call) -> JsResult {
    let win = this_window(vm);
    let all = with_tree(vm, |t| t.around(win)).unwrap_or_default();
    let vals = all.iter().map(|o| s(&o.serialized())).collect();
    Ok(natives::array_of(vm, vals))
}

fn n_has_focus(vm: &mut Vm, _c: &Call) -> JsResult {
    let on = host(vm).env.as_ref().is_some_and(|e| e.has_focus);
    Ok(Value::Bool(on))
}

fn too_much(vm: &mut Vm) -> Value {
    dom_err(
        vm,
        "QuotaExceededError",
        "Too many messages are waiting in this tab.",
    )
}

/// `winPost(id, targetOrigin, value, transfer)`
fn n_post(vm: &mut Vm, c: &Call) -> JsResult {
    let id = arg_id(vm, c, 0)?;
    let target = arg_str(vm, c, 1)?;
    let win = this_window(vm);
    let Some(Ok(meant)) = with_tree(vm, |t| t.meant_for(win, &target)) else {
        return Err(dom_err(
            vm,
            "SyntaxError",
            &format!("Failed to execute 'postMessage' on 'Window': Invalid target origin '{target}' in a call to 'postMessage'."),
        ));
    };
    let transfer = vm.array_items(&c.arg(3));
    let data = serialize(vm, &c.arg(2), &transfer, None)?;
    match with_tree(vm, |t| t.post(win, id, meant, data)) {
        Some(Err(_)) => Err(too_much(vm)),
        _ => Ok(Value::Undefined),
    }
}

/// `winNavigate(id, url, replace)`: checked by the tab.
fn n_navigate(vm: &mut Vm, c: &Call) -> JsResult {
    let win = arg_id(vm, c, 0)?;
    let u = arg_str(vm, c, 1)?;
    let replace = matches!(c.arg(2), Value::Bool(true));
    let Ok(url) = page_mut(vm).base.join(u.trim()) else {
        return Err(dom_err(
            vm,
            "SyntaxError",
            &format!("'{u}' is not a valid URL"),
        ));
    };
    natives::push_action(
        vm,
        Action::Window {
            win,
            url: url.to_string(),
            replace,
        },
    );
    Ok(Value::Undefined)
}

/// `winWrite(id, html)`: the document of a frame of this page is now `html`.
fn n_write(vm: &mut Vm, c: &Call) -> JsResult {
    let id = arg_id(vm, c, 0)?;
    let html = arg_str(vm, c, 1)?;
    let win = this_window(vm);
    let ok = with_tree(vm, |t| t.parent(id) == Some(win)).unwrap_or(false);
    if !ok || !may_reach(vm, id) {
        return Err(security(vm, "The window's page can't be written to."));
    }
    let p = page_mut(vm);
    let from = Box::new(Initiator {
        origin: p.origin.clone(),
        csp: p.csp.clone(),
        base: p.base.clone(),
    });
    match with_tree(vm, |t| t.send(id, Mail::Write { html, from })) {
        Some(false) => Err(too_much(vm)),
        _ => Ok(Value::Undefined),
    }
}

/// `winFocus(id)`: a page may give the keyboard to its own frames.
fn n_focus(vm: &mut Vm, c: &Call) -> JsResult {
    let id = arg_id(vm, c, 0)?;
    let win = this_window(vm);
    let has = host(vm).env.as_ref().is_some_and(|e| e.has_focus);
    with_tree(vm, |t| {
        if has && t.parent(id) == Some(win) {
            t.send(id, Mail::Focus);
        }
    });
    Ok(Value::Undefined)
}

/// `openWindow(url, name) -> id | null`: `window.open`; the window if it
/// is one of this tab.
fn n_open(vm: &mut Vm, c: &Call) -> JsResult {
    let u = arg_str(vm, c, 0)?;
    let name = arg_str(vm, c, 1)?;
    let Ok(url) = page_mut(vm).base.join(u.trim()) else {
        return Ok(Value::Null);
    };
    let win = this_window(vm);
    let dest = with_tree(vm, |t| t.resolve(win, &name)).unwrap_or(Dest::New);
    let to = match dest {
        Dest::Own => win,
        Dest::Window(w) => w,
        Dest::New => {
            if !u.trim().is_empty() {
                natives::push_action(vm, Action::OpenTab(url.to_string()));
            }
            return Ok(Value::Null);
        }
    };
    if !u.trim().is_empty() {
        natives::push_action(
            vm,
            Action::Window {
                win: to,
                url: url.to_string(),
                replace: false,
            },
        );
    }
    id_or_null(Some(to))
}

pub(super) fn install(vm: &mut Vm, o: kelp::ObjRef) {
    let fns: &[(&str, u32, kelp::NativeFn)] = &[
        ("frameWindow", 1, n_frame_window),
        ("winSelf", 0, n_self),
        ("winParent", 1, n_parent),
        ("winOpen", 1, n_is_open),
        ("winSame", 1, n_same),
        ("winLength", 1, n_length),
        ("winKid", 2, n_kid),
        ("winNamed", 2, n_named),
        ("winName", 1, n_name),
        ("setWinName", 1, n_set_name),
        ("winUrl", 1, n_url),
        ("winPost", 4, n_post),
        ("winNavigate", 3, n_navigate),
        ("winWrite", 2, n_write),
        ("winFocus", 1, n_focus),
        ("openWindow", 2, n_open),
        ("docOrigin", 0, n_origin),
        ("ancestorOrigins", 0, n_ancestor_origins),
        ("hasFocus", 0, n_has_focus),
    ];
    for &(name, len, f) in fns {
        vm.method(o, name, len, f);
    }
}

impl Js {
    /// Another window (or this one) posted a message to this page.
    pub fn window_message(&mut self, from: WinId, origin: &str, m: Message) {
        self.start_task();
        let [data, ports] = self.read_message(m);
        let args = [Value::Num(from as f64), s(origin), data, ports];
        let f = Value::Obj(self.hooks.window_message);
        self.call_hook(f, &args, "message");
    }
}
