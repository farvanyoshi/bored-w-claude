//! What scripts know of the other windows of their tab: natives over the
//! [`Tree`] for `frames.js`, which makes `parent`, `contentWindow` and the
//! ports of `MessageChannel` out of them. A window is a number here; who
//! may do what to it is checked on this side.

use cs_dom::{NodeId, ROOT};
use kelp::{Call, JsResult, Value, Vm};

use super::natives::{self, arg_node, arg_str, dom_err, page_mut, s};
use super::{host, net, Action, Js};
use crate::frame::{Data, Dest, Initiator, Mail, PostError, Tree, WinId};

/// Ports and buffers one message may carry.
const MAX_PARTS: usize = 10_000;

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
    if !d.is(n, "iframe") || d.ancestors(n).last() != Some(ROOT) {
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

/// The message in the arguments from `i` on: `json, buffers, ports`.
fn data(vm: &mut Vm, c: &Call, i: usize) -> Result<Data, Value> {
    let json = arg_str(vm, c, i)?;
    let len = |vm: &mut Vm, v: &Value| -> Result<usize, Value> {
        let n = vm.get_str(v, "length")?;
        Ok((vm.to_number(&n)? as usize).min(MAX_PARTS))
    };
    let (bufs, list) = (c.arg(i + 1), c.arg(i + 2));
    let mut buffers = Vec::new();
    for k in 0..len(vm, &bufs)? {
        let b = net::elem(vm, &bufs, k)?;
        buffers.push(net::bytes_of(vm, &b)?);
    }
    let mut ports = Vec::new();
    let win = this_window(vm);
    for k in 0..len(vm, &list)? {
        let p = net::elem(vm, &list, k)?;
        let p = vm.to_number(&p)? as u32;
        if with_tree(vm, |t| t.owns_port(win, p)) == Some(true) {
            ports.push(p);
        }
    }
    Ok(Data {
        json,
        buffers,
        ports,
    })
}

fn too_much(vm: &mut Vm) -> Value {
    dom_err(
        vm,
        "QuotaExceededError",
        "Too many messages are waiting in this tab.",
    )
}

/// `winPost(id, targetOrigin, json, buffers, ports)`
fn n_post(vm: &mut Vm, c: &Call) -> JsResult {
    let id = arg_id(vm, c, 0)?;
    let target = arg_str(vm, c, 1)?;
    let d = data(vm, c, 2)?;
    let win = this_window(vm);
    match with_tree(vm, |t| t.post(win, id, &target, d)) {
        Some(Err(PostError::Origin)) => Err(dom_err(
            vm,
            "SyntaxError",
            &format!("Failed to execute 'postMessage' on 'Window': Invalid target origin '{target}' in a call to 'postMessage'."),
        )),
        Some(Err(PostError::Full)) => Err(too_much(vm)),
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

/// `portNew() -> [id, id]`: two connected ports.
fn n_port_new(vm: &mut Vm, _c: &Call) -> JsResult {
    let win = this_window(vm);
    match with_tree(vm, |t| t.channel(win)).flatten() {
        Some((a, b)) => Ok(natives::nums(vm, &[a as f64, b as f64])),
        None => Err(too_much(vm)),
    }
}

/// The port in argument 0, if it is this page's.
fn own_port(vm: &mut Vm, c: &Call) -> Result<Option<u32>, Value> {
    let id = arg_id(vm, c, 0)?;
    let win = this_window(vm);
    let own = with_tree(vm, |t| t.owns_port(win, id)).unwrap_or(false);
    Ok(own.then_some(id))
}

/// `portPost(id, json, buffers, ports)`
fn n_port_post(vm: &mut Vm, c: &Call) -> JsResult {
    let Some(id) = own_port(vm, c)? else {
        return Ok(Value::Undefined);
    };
    let d = data(vm, c, 1)?;
    match with_tree(vm, |t| t.port_send(id, d)) {
        Some(false) => Err(too_much(vm)),
        _ => Ok(Value::Undefined),
    }
}

fn n_port_start(vm: &mut Vm, c: &Call) -> JsResult {
    if let Some(id) = own_port(vm, c)? {
        with_tree(vm, |t| t.port_start(id));
    }
    Ok(Value::Undefined)
}

fn n_port_close(vm: &mut Vm, c: &Call) -> JsResult {
    if let Some(id) = own_port(vm, c)? {
        with_tree(vm, |t| t.close_port(id));
    }
    Ok(Value::Undefined)
}

/// `detach(buffer)`: it was transferred.
fn n_detach(vm: &mut Vm, c: &Call) -> JsResult {
    Ok(Value::Bool(vm.detach_array_buffer(&c.arg(0))))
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
        ("winPost", 5, n_post),
        ("winNavigate", 3, n_navigate),
        ("winWrite", 2, n_write),
        ("winFocus", 1, n_focus),
        ("openWindow", 2, n_open),
        ("docOrigin", 0, n_origin),
        ("ancestorOrigins", 0, n_ancestor_origins),
        ("hasFocus", 0, n_has_focus),
        ("portNew", 0, n_port_new),
        ("portPost", 4, n_port_post),
        ("portStart", 1, n_port_start),
        ("portClose", 1, n_port_close),
        ("detach", 1, n_detach),
    ];
    for &(name, len, f) in fns {
        vm.method(o, name, len, f);
    }
}

impl Js {
    /// `json, buffers, ports` for a hook.
    fn data(&mut self, d: Data) -> [Value; 3] {
        let bufs: Vec<Value> = d.buffers.iter().map(|b| net::binary(b)).collect();
        let bufs = natives::array_of(&mut self.vm, bufs);
        // (only we hold it while the next array is made)
        let pin = self.vm.persist(bufs.clone());
        let ports: Vec<f64> = d.ports.iter().map(|&p| p as f64).collect();
        let ports = natives::nums(&mut self.vm, &ports);
        self.vm.unpersist(pin);
        [s(&d.json), bufs, ports]
    }

    /// Another window (or this one) posted a message to this page.
    pub fn message(&mut self, from: WinId, origin: &str, d: Data) {
        let [json, bufs, ports] = self.data(d);
        let args = [Value::Num(from as f64), s(origin), json, bufs, ports];
        let f = Value::Obj(self.hooks.message);
        self.call_hook(f, &args, "message");
    }

    /// A message came in at the port `id`.
    pub fn port_message(&mut self, id: u32, d: Data) {
        let [json, bufs, ports] = self.data(d);
        let args = [Value::Num(id as f64), json, bufs, ports];
        let f = Value::Obj(self.hooks.port_message);
        self.call_hook(f, &args, "message");
    }
}
