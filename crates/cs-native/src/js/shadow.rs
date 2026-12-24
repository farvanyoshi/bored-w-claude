//! The primitives of shadow trees, behind `shadow.js`.

use cs_dom::{Document, NodeData, NodeId, ShadowInit, ROOT};
use kelp::{Call, JsResult, ObjRef, Value, Vm};

use super::natives::{
    arg_node, arg_str, array_of, doc, dom_err, node_of, observed, page_mut, record, wrap, wrap_all,
    wrap_opt,
};
use super::{custom, host, RawMutation};

/// Texts of `adoptedStyleSheets` taken from one array.
const MAX_SHEETS: u32 = 256;

pub(super) fn install(vm: &mut Vm, o: ObjRef) {
    let fns: &[(&str, u32, kelp::NativeFn)] = &[
        ("attachShadow", 6, n_attach),
        ("shadowRootOf", 1, n_root_of),
        ("shadowInfo", 1, n_info),
        ("hasShadows", 0, n_has_shadows),
        ("assignedSlot", 1, n_assigned_slot),
        ("assignedNodes", 2, n_assigned_nodes),
        ("assignSlot", 2, n_assign),
        ("composedRoot", 1, n_composed_root),
        ("flatParent", 1, n_flat_parent),
        ("retarget", 2, n_retarget),
        ("closedTo", 2, n_closed_to),
        ("eventPath", 3, n_event_path),
        ("focusDelegate", 1, n_focus_delegate),
        ("slotHook", 1, n_slot_hook),
        ("takeSlotChanges", 0, n_take_slot_changes),
        ("adoptSheets", 2, n_adopt),
        ("setHTMLUnsafe", 2, n_set_html_unsafe),
    ];
    for &(name, len, f) in fns {
        vm.method(o, name, len, f);
    }
}

fn flag(c: &Call, i: usize) -> bool {
    kelp::vm::truthy(&c.arg(i))
}

/// `attachShadow(host, open, delegatesFocus, manual, clonable, serializable)`.
fn n_attach(vm: &mut Vm, c: &Call) -> JsResult {
    let element = arg_node(vm, c, 0)?;
    let init = ShadowInit {
        open: flag(c, 1),
        delegates_focus: flag(c, 2),
        manual: flag(c, 3),
        clonable: flag(c, 4),
        serializable: flag(c, 5),
        declarative: false,
    };
    if !doc(vm).may_host_shadow(element) {
        return Err(dom_err(
            vm,
            "NotSupportedError",
            "Failed to execute 'attachShadow' on 'Element': This element does not support attachShadow",
        ));
    }
    let d = doc(vm);
    if let Some(root) = d.shadow_root(element) {
        // the page's script takes over what the parser made
        let info = d.shadow_info(root).map(|i| i.init);
        if info.is_some_and(|i| i.declarative && i.open == init.open) {
            let kids: Vec<NodeId> = d.children(root).collect();
            custom::removing(vm, &kids, None);
            let d = doc(vm);
            for &k in &kids {
                d.detach(k);
            }
            d.take_over_declarative(root);
            if observed(vm) && !kids.is_empty() {
                record(
                    vm,
                    root,
                    RawMutation::ChildList {
                        target: root,
                        added: Vec::new(),
                        removed: kids,
                        prev: None,
                        next: None,
                    },
                );
            }
            custom::flush(vm)?;
            return Ok(wrap(vm, root));
        }
        return Err(dom_err(
            vm,
            "NotSupportedError",
            "Failed to execute 'attachShadow' on 'Element': Shadow root cannot be created on a host which already hosts a shadow tree.",
        ));
    }
    let root = d.attach_shadow(element, init);
    custom::flush(vm)?;
    Ok(wrap_opt(vm, root))
}

fn n_root_of(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let r = doc(vm).shadow_root(n);
    Ok(wrap_opt(vm, r))
}

/// `[host, open, delegatesFocus, manual, clonable, serializable]`, or null
/// for a node that is no shadow root.
fn n_info(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let Some(info) = doc(vm).shadow_info(n).cloned() else {
        return Ok(Value::Null);
    };
    let i = info.init;
    let mut v = vec![wrap(vm, info.host)];
    v.extend(
        [
            i.open,
            i.delegates_focus,
            i.manual,
            i.clonable,
            i.serializable,
        ]
        .map(Value::Bool),
    );
    Ok(array_of(vm, v))
}

fn n_has_shadows(vm: &mut Vm, _c: &Call) -> JsResult {
    Ok(Value::Bool(doc(vm).has_shadows()))
}

fn n_assigned_slot(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let s = doc(vm).assigned_slot(n);
    Ok(wrap_opt(vm, s))
}

/// What `slot` shows, following slots assigned to slots (`flatten`).
fn flattened(d: &Document, slot: NodeId) -> Vec<NodeId> {
    let is_shadow_slot =
        |n: NodeId| d.tag(n) == Some("slot") && d.containing_shadow_root(n).is_some();
    let mut out = Vec::new();
    let mut stack = vec![slot];
    let mut first = true;
    while let Some(n) = stack.pop() {
        if !is_shadow_slot(n) {
            if !first {
                out.push(n);
            }
            continue;
        }
        first = false;
        let assigned = d.assigned_nodes(n);
        let kids: Vec<NodeId> = if assigned.is_empty() {
            d.children(n)
                .filter(|&k| matches!(d.node(k).data, NodeData::Element(_) | NodeData::Text(_)))
                .collect()
        } else {
            assigned.to_vec()
        };
        stack.extend(kids.into_iter().rev());
    }
    out
}

fn n_assigned_nodes(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let flatten = flag(c, 1);
    let d = doc(vm);
    let v = if flatten {
        flattened(d, n)
    } else {
        d.assigned_nodes(n).to_vec()
    };
    Ok(wrap_all(vm, v))
}

fn n_assign(vm: &mut Vm, c: &Call) -> JsResult {
    let slot = arg_node(vm, c, 0)?;
    let list = c.arg(1);
    let len = vm.length_of(&list)?.min(cs_dom::MAX_NODES);
    let mut nodes = Vec::new();
    for i in 0..len {
        let v = vm.get_elem(&list, &Value::Num(i as f64))?;
        match node_of(vm, &v) {
            Some(n) => nodes.push(n),
            None => return vm.type_error("parameter is not of type 'Element' or 'Text'"),
        }
    }
    doc(vm).assign_slot(slot, nodes);
    custom::flush(vm)?;
    Ok(Value::Undefined)
}

fn composed_root(d: &Document, n: NodeId) -> NodeId {
    d.composed_ancestors(n).last().unwrap_or(n)
}

fn n_composed_root(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let r = composed_root(doc(vm), n);
    Ok(wrap(vm, r))
}

/// The parent in the tree that is shown.
fn n_flat_parent(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let d = doc(vm);
    let p = d.flat_parent(n).or_else(|| d.composed_parent(n));
    Ok(wrap_opt(vm, p))
}

/// Is `a` a shadow-including inclusive ancestor of `b`?
fn holds(d: &Document, a: NodeId, b: NodeId) -> bool {
    a == b || d.composed_ancestors(b).any(|x| x == a)
}

/// `a` as `b` may see it: the DOM's retargeting. `None` for `b` is something
/// outside every tree (the window).
fn retarget(d: &Document, mut a: NodeId, b: Option<NodeId>) -> NodeId {
    while let Some(root) = d.containing_shadow_root(a) {
        if b.is_some_and(|b| holds(d, root, b)) {
            break;
        }
        match d.shadow_host(root) {
            Some(h) => a = h,
            None => break,
        }
    }
    a
}

/// Is `a` in a closed shadow tree that `b` is outside of?
fn closed_to(d: &Document, mut a: NodeId, b: Option<NodeId>) -> bool {
    while let Some(root) = d.containing_shadow_root(a) {
        let Some(info) = d.shadow_info(root) else {
            break;
        };
        if !info.init.open && !b.is_some_and(|b| holds(d, root, b)) {
            return true;
        }
        a = info.host;
    }
    false
}

fn n_retarget(vm: &mut Vm, c: &Call) -> JsResult {
    let a = arg_node(vm, c, 0)?;
    let b = node_of(vm, &c.arg(1));
    let r = retarget(doc(vm), a, b);
    Ok(wrap(vm, r))
}

fn n_closed_to(vm: &mut Vm, c: &Call) -> JsResult {
    let Some(a) = node_of(vm, &c.arg(0)) else {
        return Ok(Value::Bool(false));
    };
    let b = node_of(vm, &c.arg(1));
    Ok(Value::Bool(closed_to(doc(vm), a, b)))
}

/// `eventPath(target, composed, relatedTarget)`: the nodes an event goes
/// through, and what each of them sees as its target and related target:
/// `[nodes, targets, relateds or null, any closed tree, forget the target]`.
fn n_event_path(vm: &mut Vm, c: &Call) -> JsResult {
    let target = arg_node(vm, c, 0)?;
    let composed = flag(c, 1);
    let related = node_of(vm, &c.arg(2));
    let d = doc(vm);
    let own_root = d.tree_root(target);
    let mut nodes = Vec::new();
    let mut targets = Vec::new();
    let mut relateds = Vec::new();
    let mut closed = false;
    let mut next = Some(target);
    while let Some(n) = next {
        let t = retarget(d, target, Some(n));
        if let Some(r) = related {
            let r = retarget(d, r, Some(n));
            // both ends look the same from here on: nothing happened
            if r == t && related != Some(target) {
                break;
            }
            relateds.push(r);
        }
        closed |= closed_to(d, n, None);
        nodes.push(n);
        targets.push(t);
        next = d.event_parent(n);
        if d.shadow_info(n).is_some() && !composed && n == own_root {
            next = None;
        }
    }
    let inside = |n: Option<&NodeId>| n.is_some_and(|&n| d.containing_shadow_root(n).is_some());
    let forget = inside(targets.last()) || inside(relateds.last());
    let nodes = wrap_all(vm, nodes);
    let targets = wrap_all(vm, targets);
    let relateds = match related {
        Some(_) => wrap_all(vm, relateds),
        None => Value::Null,
    };
    let out = vec![
        nodes,
        targets,
        relateds,
        Value::Bool(closed),
        Value::Bool(forget),
    ];
    Ok(array_of(vm, out))
}

/// The element that gets the focus when `element` is asked to take it
/// (`delegatesFocus`).
fn n_focus_delegate(vm: &mut Vm, c: &Call) -> JsResult {
    let element = arg_node(vm, c, 0)?;
    let d = doc(vm);
    let delegate = d
        .shadow_root(element)
        .filter(|&r| d.shadow_info(r).is_some_and(|i| i.init.delegates_focus))
        .filter(|_| !crate::page::is_focusable(d, element))
        .and_then(|r| {
            d.shadow_including_descendants(r)
                .find(|&n| crate::page::is_focusable(d, n))
        });
    Ok(wrap(vm, delegate.unwrap_or(element)))
}

/// `slotHook(f)`: the function that fires `slotchange`.
fn n_slot_hook(vm: &mut Vm, c: &Call) -> JsResult {
    if let Value::Obj(f) = c.arg(0) {
        vm.persist(Value::Obj(f));
        host(vm).slot_hook = Some(f);
    }
    Ok(Value::Undefined)
}

fn n_take_slot_changes(vm: &mut Vm, _c: &Call) -> JsResult {
    host(vm).slots_queued = false;
    let slots = doc(vm).take_slot_changes();
    Ok(wrap_all(vm, slots))
}

/// Queue the `slotchange` events, if slots may show something else now.
pub(super) fn slots_changed(vm: &mut Vm) {
    let st = host(vm);
    if st.slots_queued || !st.page.as_ref().is_some_and(|p| p.doc.has_slot_changes()) {
        return;
    }
    let Some(f) = st.slot_hook else { return };
    st.slots_queued = true;
    vm.jobs.push_back(kelp::vm::Job::Callback {
        f: Value::Obj(f),
        args: Vec::new(),
    });
}

/// `adoptSheets(root, texts)`: the adopted style sheets of the document or
/// of a shadow root.
fn n_adopt(vm: &mut Vm, c: &Call) -> JsResult {
    let root = arg_node(vm, c, 0)?;
    let list = c.arg(1);
    let len = (vm.length_of(&list)? as u64).min(MAX_SHEETS as u64);
    let mut texts = Vec::new();
    for i in 0..len {
        let v = vm.get_elem(&list, &Value::Num(i as f64))?;
        texts.push(vm.to_string(&v)?.to_rust());
    }
    if root == ROOT || doc(vm).shadow_info(root).is_some() {
        page_mut(vm).adopt_sheets(root, texts);
    }
    Ok(Value::Undefined)
}

/// `setHTMLUnsafe(node, markup)`: `innerHTML` that may make shadow roots.
fn n_set_html_unsafe(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let html = arg_str(vm, c, 1)?;
    super::natives::replace_html(vm, n, &html, true)
}
