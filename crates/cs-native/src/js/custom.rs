//! Custom elements: which definitions a page registered, which elements
//! are upgraded, and the reactions (upgrades, callbacks) its changes to
//! the tree cause. The mutating primitives in [`super::natives`] report
//! what they do here and [`flush`] when done; `dom.js` runs the reactions
//! in the DOM standard's order.

use std::collections::{HashMap, HashSet};

use cs_dom::{Document, Namespace, NodeData, NodeId, ROOT};
use kelp::{Call, JsResult, ObjRef, Value, Vm};

use super::host;
use super::natives::{arg_node, arg_num, arg_str, array_of, doc, opt_s, s, wrap};

/// A `customElements.define()` definition.
struct Def {
    /// The element's local name: the definition's own name, or the
    /// built-in it extends.
    local: String,
    observed: HashSet<String>,
}

enum Reaction {
    Upgrade(NodeId, String),
    Connected(NodeId),
    Disconnected(NodeId),
    Attribute {
        node: NodeId,
        name: String,
        old: Option<String>,
        new: Option<String>,
    },
    Adopted(NodeId, NodeId, NodeId),
    /// The form owner or the disabled state may be another.
    Form(NodeId),
}

#[derive(Default)]
pub(crate) struct CustomElements {
    defs: HashMap<String, Def>,
    /// Upgraded elements and the name of their definition.
    custom: HashMap<NodeId, String>,
    /// `is` values given to `createElement` (elsewhere it is the attribute).
    is: HashMap<NodeId, String>,
    queue: Vec<Reaction>,
    /// While above 0 reactions wait: one DOM method made of several
    /// primitives runs them once, at its end.
    hold: usize,
    /// Nodes before this index have been looked at for upgrades.
    scanned: usize,
    /// dom.js's `runReactions`.
    run: Option<ObjRef>,
}

impl CustomElements {
    pub fn active(&self) -> bool {
        !self.defs.is_empty()
    }

    /// A terminated task may have left a hold or reactions behind.
    pub fn reset(&mut self) {
        self.hold = 0;
        self.queue.clear();
    }

    /// The definition that fits element `n`.
    fn definition(&self, d: &Document, n: NodeId) -> Option<&str> {
        let e = d.element(n).filter(|e| e.ns == Namespace::Html)?;
        let fits = |name: &str| {
            self.defs
                .get_key_value(name)
                .filter(|(_, def)| def.local == e.name)
                .map(|(k, _)| k.as_str())
        };
        if e.name.contains('-') {
            return fits(&e.name);
        }
        fits(self.is.get(&n).map(String::as_str).or(e.attr("is"))?)
    }

    fn try_upgrade(&mut self, d: &Document, n: NodeId) {
        if self.custom.contains_key(&n) {
            return;
        }
        if let Some(name) = self.definition(d, n) {
            let name = name.to_string();
            self.queue.push(Reaction::Upgrade(n, name));
        }
    }
}

/// The top of `n`'s tree, out of any shadow trees it is in.
fn root(d: &Document, n: NodeId) -> NodeId {
    d.composed_ancestors(n).last().unwrap_or(n)
}

/// In a document: the page's, or one made by a script (`DOMParser`).
pub(super) fn connected(d: &Document, n: NodeId) -> bool {
    matches!(d.node(root(d, n)).data, NodeData::Document)
}

/// The document `n` is in (a detached node belongs to the page's).
fn owner(d: &Document, n: NodeId) -> NodeId {
    let r = root(d, n);
    match d.node(r).data {
        NodeData::Document => r,
        _ => ROOT,
    }
}

/// Elements made for `n`'s tree aren't upgraded: it is a template's
/// contents or another document.
fn inert(d: &Document, n: NodeId) -> bool {
    let r = root(d, n);
    owner(d, n) != ROOT || d.template_contents.values().any(|&f| f == r)
}

/// The definitions and the document, when there is anything to do.
fn parts(vm: &mut Vm) -> Option<(&mut CustomElements, &Document)> {
    let st = host(vm);
    if !st.custom.active() {
        return None;
    }
    Some((&mut st.custom, &st.page.as_ref()?.doc))
}

/// `roots` were inserted (they are in their new place now).
pub(super) fn inserted(vm: &mut Vm, roots: &[NodeId]) {
    let Some((ce, d)) = parts(vm) else { return };
    let Some(&first) = roots.first().filter(|&&r| connected(d, r)) else {
        return;
    };
    let upgrade = owner(d, first) == ROOT;
    for n in roots
        .iter()
        .flat_map(|&r| d.shadow_including_descendants(r))
    {
        if ce.custom.contains_key(&n) {
            ce.queue.push(Reaction::Connected(n));
        } else if upgrade {
            ce.try_upgrade(d, n);
        }
    }
}

/// `roots` are about to be removed from where they are, to be inserted
/// into `to` (when they are moved).
pub(super) fn removing(vm: &mut Vm, roots: &[NodeId], to: Option<NodeId>) {
    let Some((ce, d)) = parts(vm) else { return };
    let Some(&first) = roots.first() else { return };
    if ce.custom.is_empty() {
        return;
    }
    let was = connected(d, first);
    let docs = to
        .map(|t| (owner(d, first), owner(d, t)))
        .filter(|(a, b)| a != b);
    if !was && docs.is_none() {
        return;
    }
    for n in roots
        .iter()
        .flat_map(|&r| d.shadow_including_descendants(r))
    {
        if ce.custom.contains_key(&n) {
            if was {
                ce.queue.push(Reaction::Disconnected(n));
            }
            if let Some((from, to)) = docs {
                ce.queue.push(Reaction::Adopted(n, from, to));
            }
        }
    }
}

/// The attribute `name` of `n` changed: form-associated elements there or
/// in that field set look at their form and whether they are disabled.
pub(super) fn form_attribute(vm: &mut Vm, n: NodeId, name: &str) {
    if !matches!(name, "form" | "disabled") {
        return;
    }
    let Some((ce, d)) = parts(vm) else { return };
    if !d.is(n, "fieldset") {
        if ce.custom.contains_key(&n) {
            ce.queue.push(Reaction::Form(n));
        }
        return;
    }
    for c in d.descendants(n).filter(|c| ce.custom.contains_key(c)) {
        ce.queue.push(Reaction::Form(c));
    }
}

/// Does `n` have an `attributeChangedCallback` for `name`?
pub(super) fn observes(vm: &mut Vm, n: NodeId, name: &str) -> bool {
    let ce = &host(vm).custom;
    ce.custom
        .get(&n)
        .and_then(|d| ce.defs.get(d))
        .is_some_and(|d| d.observed.contains(name))
}

/// Attribute `name` of `node` changed (ask [`observes`] first).
pub(super) fn attribute(
    vm: &mut Vm,
    node: NodeId,
    name: String,
    old: Option<String>,
    new: Option<String>,
) {
    host(vm).custom.queue.push(Reaction::Attribute {
        node,
        name,
        old,
        new,
    });
}

/// `pairs` of (original, copy) were cloned. Copies made for the page's
/// document are upgraded at once; those of a template's contents or of a
/// detached document when they are inserted.
pub(super) fn cloned(vm: &mut Vm, pairs: &[(NodeId, NodeId)], import: bool) {
    let st = host(vm);
    let ce = &mut st.custom;
    if !ce.is.is_empty() {
        for (from, to) in pairs {
            if let Some(v) = ce.is.get(from).cloned() {
                ce.is.insert(*to, v);
            }
        }
    }
    let Some((ce, d)) = parts(vm) else { return };
    let before = ce.queue.len();
    for &(_, n) in pairs {
        ce.try_upgrade(d, n);
    }
    if ce.queue.len() > before && !import && inert(d, pairs[0].0) {
        ce.queue.truncate(before);
    }
}

/// `roots` were parsed from markup for `context` (`innerHTML`).
pub(super) fn parsed(vm: &mut Vm, roots: &[NodeId], context: NodeId) {
    let Some((ce, d)) = parts(vm) else { return };
    let before = ce.queue.len();
    for n in roots
        .iter()
        .flat_map(|&r| d.shadow_including_descendants(r))
    {
        ce.try_upgrade(d, n);
    }
    if ce.queue.len() > before && inert(d, context) {
        ce.queue.truncate(before);
    }
}

/// Run the reactions that are due (at the end of every primitive).
pub(super) fn flush(vm: &mut Vm) -> Result<(), Value> {
    super::shadow::slots_changed(vm);
    let ce = &host(vm).custom;
    match ce.run {
        Some(f) if ce.hold == 0 && !ce.queue.is_empty() => {
            vm.call(&Value::Obj(f), Value::Undefined, &[]).map(|_| ())
        }
        _ => Ok(()),
    }
}

/// Run `f` (an inserted script) with the reactions so far set aside: they
/// belong to the DOM method that is still running.
pub(super) fn aside(vm: &mut Vm, f: impl FnOnce(&mut Vm)) {
    let ce = &mut host(vm).custom;
    let saved = (std::mem::take(&mut ce.queue), std::mem::take(&mut ce.hold));
    f(vm);
    let ce = &mut host(vm).custom;
    (ce.queue, ce.hold) = saved;
}

impl super::Js {
    /// The parser added nodes: upgrade the custom elements among them.
    pub fn upgrade_parsed(&mut self) {
        super::shadow::slots_changed(&mut self.vm);
        let Some((ce, d)) = parts(&mut self.vm) else {
            return;
        };
        for i in ce.scanned..d.nodes.len() {
            let n = NodeId(i as u32);
            if ce.definition(d, n).is_some() && connected(d, n) {
                ce.try_upgrade(d, n);
            }
        }
        ce.scanned = d.nodes.len();
        if ce.queue.is_empty() {
            return;
        }
        if let Some(f) = ce.run {
            self.call_hook(Value::Obj(f), &[], "custom element");
        }
    }
}

// ------------------------------------------------------------ primitives

/// `ceInit(runReactions)`
pub(super) fn n_init(vm: &mut Vm, c: &Call) -> JsResult {
    if let Value::Obj(f) = c.arg(0) {
        vm.persist(Value::Obj(f));
        host(vm).custom.run = Some(f);
    }
    Ok(Value::Undefined)
}

/// `ceDefine(name, localName, observedAttributes)`: also upgrades the
/// elements already in the document.
pub(super) fn n_define(vm: &mut Vm, c: &Call) -> JsResult {
    let name = arg_str(vm, c, 0)?;
    let local = arg_str(vm, c, 1)?;
    let list = c.arg(2);
    let mut observed = HashSet::new();
    for i in 0..vm.length_of(&list)? {
        let v = vm.get_elem(&list, &Value::Num(i as f64))?;
        observed.insert(vm.to_string(&v)?.to_rust());
    }
    let def = Def { local, observed };
    host(vm).custom.defs.insert(name.clone(), def);
    if let Some((ce, d)) = parts(vm) {
        for n in d.shadow_including_descendants(ROOT) {
            if ce.definition(d, n) == Some(name.as_str()) {
                ce.try_upgrade(d, n);
            }
        }
    }
    flush(vm)?;
    Ok(Value::Undefined)
}

/// `ceUpgrade(root)`: `customElements.upgrade()`.
pub(super) fn n_upgrade(vm: &mut Vm, c: &Call) -> JsResult {
    let root = arg_node(vm, c, 0)?;
    if let Some((ce, d)) = parts(vm) {
        for n in d.shadow_including_descendants(root) {
            ce.try_upgrade(d, n);
        }
    }
    flush(vm)?;
    Ok(Value::Undefined)
}

/// `ceMark(element, name)`: it is custom now (`:defined`, callbacks).
/// Without a name only `:defined` matches.
pub(super) fn n_mark(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    if !c.arg(1).is_nullish() {
        let name = arg_str(vm, c, 1)?;
        host(vm).custom.custom.insert(n, name);
    }
    doc(vm).set_defined(n);
    Ok(Value::Undefined)
}

/// `ceIs(element, value)`: its `is` value.
pub(super) fn n_is(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let v = arg_str(vm, c, 1)?;
    host(vm).custom.is.insert(n, v);
    Ok(Value::Undefined)
}

/// `ceHold(+1 | -1)`: collect reactions; run them when the last hold ends.
pub(super) fn n_hold(vm: &mut Vm, c: &Call) -> JsResult {
    let on = arg_num(vm, c, 0)? > 0.0;
    let hold = &mut host(vm).custom.hold;
    *hold = if on {
        *hold + 1
    } else {
        hold.saturating_sub(1)
    };
    flush(vm)?;
    Ok(Value::Undefined)
}

/// `ceTake()`: the queued reactions, each `[kind, element, ...]`: 0 upgrade
/// `name`, 1 connected, 2 disconnected, 3 attribute `name, old, new`,
/// 4 adopted `oldDocument, newDocument`, 5 form owner or disabled.
pub(super) fn n_take(vm: &mut Vm, _c: &Call) -> JsResult {
    let list = std::mem::take(&mut host(vm).custom.queue);
    let mut out = Vec::with_capacity(list.len());
    for r in list {
        let (kind, n, rest) = match r {
            Reaction::Upgrade(n, name) => (0.0, n, vec![s(&name)]),
            Reaction::Connected(n) => (1.0, n, vec![]),
            Reaction::Disconnected(n) => (2.0, n, vec![]),
            Reaction::Attribute {
                node,
                name,
                old,
                new,
            } => {
                let v = vec![s(&name), opt_s(old.as_deref()), opt_s(new.as_deref())];
                (3.0, node, v)
            }
            Reaction::Adopted(n, a, b) => (4.0, n, vec![wrap(vm, a), wrap(vm, b)]),
            Reaction::Form(n) => (5.0, n, vec![]),
        };
        let mut v = vec![Value::Num(kind), wrap(vm, n)];
        v.extend(rest);
        out.push(array_of(vm, v));
    }
    Ok(array_of(vm, out))
}
