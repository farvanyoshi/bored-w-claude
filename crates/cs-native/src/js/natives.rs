//! The native primitives `dom.js` builds the DOM on. They take node
//! wrappers, never raw ids, and reach the document through the page lent
//! to the VM ([`super::HostState::page`]).

use std::any::Any;
use std::collections::HashMap;

use cs_css::style::Position;
use cs_dom::{Document, Namespace, NodeData, NodeId, ROOT};
use cs_net::cookies::Access;
use cs_net::url::Url;
use kelp::builtins::function::dynamic_function;
use kelp::builtins::object::{define_from_desc, Desc};
use kelp::{Call, HostData, JsResult, Kind, ObjRef, Object, Value, Vm};

use super::{asking, computed, custom, geometry, host, Action, RawMutation, MAX_MUTATIONS};
use crate::csp::Inline;
use crate::page::{self, Page, ScriptKind};

/// The host data of a node wrapper.
pub(crate) struct NodeRef(pub NodeId, pub bool);

impl HostData for NodeRef {
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn class_name(&self) -> &'static str {
        "Node"
    }
    fn legacy_named(&self) -> bool {
        self.1
    }
}

/// Prototypes for wrappers, registered by `dom.js`.
pub(crate) struct Protos {
    element: ObjRef,
    foreign: ObjRef,
    text: ObjRef,
    comment: ObjRef,
    document: ObjRef,
    fragment: ObjRef,
    doctype: ObjRef,
    tags: HashMap<String, ObjRef>,
    /// `(name, message) -> DOMException`
    dom_error: ObjRef,
    shadow: ObjRef,
    /// XML documents.
    xml: ObjRef,
    /// Elements of other namespaces.
    any: ObjRef,
    pi: ObjRef,
}

// ------------------------------------------------------------ helpers

pub(super) fn page_mut(vm: &mut Vm) -> &mut Page {
    host(vm).page.as_mut().expect("page lent to the VM")
}

pub(super) fn doc(vm: &mut Vm) -> &mut Document {
    &mut page_mut(vm).doc
}

pub(crate) fn node_of(vm: &Vm, v: &Value) -> Option<NodeId> {
    let Value::Obj(o) = v else { return None };
    match &vm.heap.get(*o).kind {
        Kind::Host(h) => h.as_any().downcast_ref::<NodeRef>().map(|n| n.0),
        _ => None,
    }
}

pub(super) fn arg_node(vm: &mut Vm, c: &Call, i: usize) -> Result<NodeId, Value> {
    match node_of(vm, &c.arg(i)) {
        Some(n) => Ok(n),
        None => vm.type_error("parameter is not of type 'Node'"),
    }
}

fn opt_node(vm: &Vm, v: &Value) -> Option<NodeId> {
    node_of(vm, v)
}

pub(super) fn arg_str(vm: &mut Vm, c: &Call, i: usize) -> Result<String, Value> {
    let v = c.arg(i);
    Ok(vm.to_string(&v)?.to_rust())
}

pub(super) fn arg_num(vm: &mut Vm, c: &Call, i: usize) -> Result<f64, Value> {
    let v = c.arg(i);
    vm.to_number(&v)
}

fn truthy(v: &Value) -> bool {
    kelp::vm::truthy(v)
}

pub(super) fn s(v: &str) -> Value {
    Value::str(v)
}

pub(super) fn opt_s(v: Option<&str>) -> Value {
    v.map(Value::str).unwrap_or(Value::Null)
}

/// Keep `o` alive until [`release`]; returns the handle.
pub(crate) fn retain(vm: &mut Vm, o: ObjRef) -> u32 {
    vm.persist(Value::Obj(o))
}

pub(crate) fn release(vm: &mut Vm, pid: u32) {
    vm.unpersist(pid);
}

/// The wrapper of node `id` (created on first use).
pub(crate) fn wrap(vm: &mut Vm, id: NodeId) -> Value {
    let proto = {
        let st = host(vm);
        if let Some(&o) = st.wrappers.get(&id) {
            return Value::Obj(o);
        }
        let (Some(p), Some(page)) = (st.protos.as_ref(), st.page.as_ref()) else {
            return Value::Null;
        };
        if id.index() >= page.doc.nodes.len() {
            return Value::Null;
        }
        match &page.doc.node(id).data {
            NodeData::Document if page.doc.kind(id) != "text/html" => p.xml,
            NodeData::Document => p.document,
            NodeData::Element(e) if e.ns == Namespace::Html => {
                p.tags.get(&e.name).copied().unwrap_or(p.element)
            }
            NodeData::Element(e) if e.ns == Namespace::Other => p.any,
            NodeData::Element(_) => p.foreign,
            NodeData::Text(_) => p.text,
            NodeData::Comment(_) => p.comment,
            NodeData::Pi { .. } => p.pi,
            NodeData::Fragment if page.doc.shadow_info(id).is_some() => p.shadow,
            NodeData::Fragment => p.fragment,
            NodeData::Doctype { .. } => p.doctype,
        }
    };
    // forms and the document serve named properties (`form.a`, `document.x`)
    let named = matches!(&doc(vm).node(id).data, NodeData::Element(e) if e.ns == Namespace::Html && e.name == "form");
    let o = vm.alloc(Object::new(
        Some(proto),
        Kind::Host(Box::new(NodeRef(id, named))),
    ));
    vm.persist(Value::Obj(o));
    host(vm).wrappers.insert(id, o);
    Value::Obj(o)
}

pub(super) fn wrap_opt(vm: &mut Vm, id: Option<NodeId>) -> Value {
    match id {
        Some(n) => wrap(vm, n),
        None => Value::Null,
    }
}

pub(super) fn wrap_all(vm: &mut Vm, ids: Vec<NodeId>) -> Value {
    let v: Vec<Value> = ids.into_iter().map(|n| wrap(vm, n)).collect();
    Value::Obj(vm.new_array(v))
}

/// A DOMException with `name`.
pub(crate) fn dom_err(vm: &mut Vm, name: &str, msg: &str) -> Value {
    let f = host(vm).protos.as_ref().map(|p| p.dom_error);
    match f {
        Some(f) => match vm.call(&Value::Obj(f), Value::Undefined, &[s(name), s(msg)]) {
            Ok(e) | Err(e) => e,
        },
        None => vm.error(kelp::ErrKind::Error, format!("{name}: {msg}")),
    }
}

/// Markup a script hands to the parser (`innerHTML`, `DOMParser`, ...) is
/// held to the same size as a document (F9).
fn markup_fits(vm: &mut Vm, html: &str) -> Result<(), Value> {
    if html.len() > cs_html::tokenizer::MAX_INPUT {
        let msg = format!(
            "markup of {} bytes is over the limit of {} MiB",
            html.len(),
            cs_html::tokenizer::MAX_INPUT >> 20
        );
        return Err(dom_err(vm, "QuotaExceededError", &msg));
    }
    Ok(())
}

pub(super) fn array_of(vm: &mut Vm, v: Vec<Value>) -> Value {
    Value::Obj(vm.new_array(v))
}

pub(super) fn nums(vm: &mut Vm, v: &[f64]) -> Value {
    let v: Vec<Value> = v.iter().map(|&x| Value::Num(x)).collect();
    array_of(vm, v)
}

/// Is any MutationObserver registered (so mutations must be recorded)?
pub(super) fn observed(vm: &mut Vm) -> bool {
    !host(vm).observed.is_empty()
}

/// Record a mutation of `target` for the observers, if it happened in a
/// watched subtree: the watched nodes among the target and its ancestors
/// right now decide who hears about it (a node changed before it is
/// inserted somewhere watched is nobody's business).
pub(super) fn record(vm: &mut Vm, target: NodeId, m: RawMutation) {
    let st = host(vm);
    let Some(page) = st.page.as_ref() else { return };
    let d = &page.doc;
    let scope: Vec<NodeId> = std::iter::once(target)
        .chain(d.ancestors(target))
        .filter(|n| st.observed.contains_key(n))
        .collect();
    if scope.is_empty() {
        return;
    }
    if st.mutations.len() < MAX_MUTATIONS {
        st.mutations.push((scope, m));
        if !st.mutations_queued {
            if let Some(f) = st.deliver_mutations {
                st.mutations_queued = true;
                vm.jobs.push_back(kelp::vm::Job::Callback {
                    f: Value::Obj(f),
                    args: Vec::new(),
                });
            }
        }
    } else if !st.mutations_lost {
        st.mutations_lost = true;
        log(
            vm,
            cs_api::LogLevel::Warn,
            format!("MutationObserver: more than {MAX_MUTATIONS} changes in one task; the rest are not reported"),
        );
    }
}

/// `observing(node, delta)`: MutationObserver registrations on `node`
/// were added or removed.
fn n_observing(vm: &mut Vm, c: &Call) -> JsResult {
    let node = arg_node(vm, c, 0)?;
    let delta = arg_num(vm, c, 1)? as i64;
    let st = host(vm);
    let count = st.observed.get(&node).copied().unwrap_or(0) as i64 + delta;
    if count > 0 {
        st.observed.insert(node, count as usize);
    } else {
        st.observed.remove(&node);
    }
    if st.observed.is_empty() {
        st.mutations.clear();
    }
    Ok(Value::Undefined)
}

/// `takeMutations()`: what happened since the last call. Each entry starts
/// with `kind, target, scope` (the watched nodes it concerned), then
/// `added, removed, prev, next` (kind 0, child list), `name, old` (kind 1,
/// attribute) or `old` (kind 2, text).
fn n_take_mutations(vm: &mut Vm, _c: &Call) -> JsResult {
    let list = std::mem::take(&mut host(vm).mutations);
    host(vm).mutations_lost = false;
    host(vm).mutations_queued = false;
    let mut out = Vec::with_capacity(list.len());
    for (scope, m) in list {
        let scope = wrap_all(vm, scope);
        let fields = match m {
            RawMutation::ChildList {
                target,
                added,
                removed,
                prev,
                next,
            } => {
                let t = wrap(vm, target);
                let a = wrap_all(vm, added);
                let r = wrap_all(vm, removed);
                let p = prev.map(|n| wrap(vm, n)).unwrap_or(Value::Null);
                let n = next.map(|n| wrap(vm, n)).unwrap_or(Value::Null);
                vec![Value::Num(0.0), t, scope, a, r, p, n]
            }
            RawMutation::Attributes { target, name, old } => {
                vec![
                    Value::Num(1.0),
                    wrap(vm, target),
                    scope,
                    s(&name),
                    opt_s(old.as_deref()),
                ]
            }
            RawMutation::CharacterData { target, old } => {
                vec![Value::Num(2.0), wrap(vm, target), scope, s(&old)]
            }
        };
        out.push(array_of(vm, fields));
    }
    Ok(array_of(vm, out))
}

pub(super) fn push_action(vm: &mut Vm, a: Action) {
    host(vm).actions.push(a);
}

fn log(vm: &mut Vm, level: cs_api::LogLevel, msg: String) {
    host(vm).console.borrow_mut().push((level, msg));
}

/// Style and layout up to date (for geometry).
pub(super) fn flush(vm: &mut Vm) {
    flush_as_far(vm, true);
}

/// Styles up to date, and the layout if `layout` or if styles depend on it.
fn flush_as_far(vm: &mut Vm, layout: bool) {
    let st = host(vm);
    let (Some(page), Some(env)) = (st.page.as_mut(), st.env.as_ref()) else {
        return;
    };
    page.sync_styles(&env.fetcher, env.scale);
    page.note_dom_changes();
    if page.needs_style() {
        page.restyle(&env.state, &env.media, &env.fetcher);
    }
    let queried = |s: &cs_css::StyleMap| !s.containers.is_empty();
    if page.needs_layout() && (layout || page.styles.as_ref().is_some_and(queried)) {
        page.relayout_settled(
            &env.state,
            &env.media,
            &env.fetcher,
            &env.fonts,
            env.vw,
            env.vh,
        );
    }
}

// ------------------------------------------------------------ registration

fn n_register(vm: &mut Vm, c: &Call) -> JsResult {
    let obj = |i: usize| -> Option<ObjRef> { c.args.get(i).and_then(|v| v.as_obj()) };
    let (
        Some(element),
        Some(foreign),
        Some(text),
        Some(comment),
        Some(document),
        Some(fragment),
        Some(doctype),
        Some(dom_error),
        Some(shadow),
        Some(xml),
        Some(any),
        Some(pi),
    ) = (
        obj(0),
        obj(1),
        obj(2),
        obj(3),
        obj(4),
        obj(5),
        obj(6),
        obj(8),
        obj(9),
        obj(10),
        obj(11),
        obj(12),
    )
    else {
        return vm.type_error("registerProtos: bad arguments");
    };
    let mut tags = HashMap::new();
    let pairs = c.arg(7);
    let n = vm.length_of(&pairs)?;
    for i in 0..n {
        let pair = vm.get_elem(&pairs, &Value::Num(i as f64))?;
        let name = vm.get_elem(&pair, &Value::Num(0.0))?;
        let proto = vm.get_elem(&pair, &Value::Num(1.0))?;
        if let (Value::Str(name), Value::Obj(p)) = (name, proto) {
            tags.insert(name.to_rust(), p);
        }
    }
    for o in [
        element, foreign, text, comment, document, fragment, doctype, dom_error, shadow, xml, any,
        pi,
    ]
    .into_iter()
    .chain(tags.values().copied())
    {
        vm.persist(Value::Obj(o));
    }
    host(vm).protos = Some(Protos {
        element,
        foreign,
        text,
        comment,
        document,
        fragment,
        doctype,
        tags,
        dom_error,
        shadow,
        xml,
        any,
        pi,
    });
    Ok(Value::Undefined)
}

/// `N.namedGetter(fn)`: the function behind named properties of forms.
fn n_named_getter(vm: &mut Vm, c: &Call) -> JsResult {
    if let Value::Obj(f) = c.arg(0) {
        vm.persist(Value::Obj(f));
        vm.named_get = Some(f);
    }
    Ok(Value::Undefined)
}

// ------------------------------------------------------------ tree

fn n_document(vm: &mut Vm, _c: &Call) -> JsResult {
    Ok(wrap(vm, ROOT))
}

/// `nodeType`
pub(super) fn node_type(data: &NodeData) -> u8 {
    match data {
        NodeData::Element(_) => 1,
        NodeData::Text(_) => 3,
        NodeData::Pi { .. } => 7,
        NodeData::Comment(_) => 8,
        NodeData::Document => 9,
        NodeData::Doctype { .. } => 10,
        NodeData::Fragment => 11,
    }
}

fn n_type(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    Ok(Value::Num(node_type(&doc(vm).node(n).data).into()))
}

fn n_name(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let d = doc(vm);
    Ok(s(&match &d.node(n).data {
        NodeData::Element(e) if e.ns == Namespace::Html && !d.in_xml(n) => {
            e.qualified().to_ascii_uppercase()
        }
        NodeData::Element(e) => e.qualified().into_owned(),
        NodeData::Pi { target, .. } => target.clone(),
        NodeData::Text(_) => "#text".into(),
        NodeData::Comment(_) => "#comment".into(),
        NodeData::Document => "#document".into(),
        NodeData::Doctype { name, .. } => name.clone(),
        NodeData::Fragment => "#document-fragment".into(),
    }))
}

fn n_local(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    Ok(opt_s(doc(vm).element(n).map(|e| e.name.as_str())))
}

fn n_ns(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    Ok(opt_s(doc(vm).element(n).and_then(|e| e.uri())))
}

fn n_prefix(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    Ok(opt_s(doc(vm).element(n).and_then(|e| e.prefix())))
}

/// `N.kind(node)`: the content type of the document it is, or is in.
fn n_kind(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let d = doc(vm);
    Ok(s(d.kind(d.owner_document(n))))
}

/// The document `node` is in, or belongs to.
fn n_owner(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let o = doc(vm).owner_document(n);
    Ok(wrap(vm, o))
}

/// `N.own(node, document)`: the tree of `node`, which has no document, now
/// belongs to `document`.
fn n_own(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let owner = arg_node(vm, c, 1)?;
    doc(vm).set_owner(n, owner);
    Ok(c.arg(0))
}

/// `N.doctypeIds(node)`: the public and system identifiers.
fn n_doctype_ids(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let ids = match &doc(vm).node(n).data {
        NodeData::Doctype { public, system, .. } => vec![s(public), s(system)],
        _ => Vec::new(),
    };
    Ok(array_of(vm, ids))
}

fn rel(vm: &mut Vm, c: &Call, f: fn(&cs_dom::Node) -> Option<NodeId>) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let r = f(doc(vm).node(n));
    Ok(wrap_opt(vm, r))
}

fn n_parent(vm: &mut Vm, c: &Call) -> JsResult {
    rel(vm, c, |n| n.parent)
}
fn n_first(vm: &mut Vm, c: &Call) -> JsResult {
    rel(vm, c, |n| n.first_child)
}
fn n_last(vm: &mut Vm, c: &Call) -> JsResult {
    rel(vm, c, |n| n.last_child)
}
fn n_next(vm: &mut Vm, c: &Call) -> JsResult {
    rel(vm, c, |n| n.next_sibling)
}
fn n_prev(vm: &mut Vm, c: &Call) -> JsResult {
    rel(vm, c, |n| n.prev_sibling)
}

fn n_kids(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let elements_only = truthy(&c.arg(1));
    let d = doc(vm);
    let kids: Vec<NodeId> = if elements_only {
        d.element_children(n).collect()
    } else {
        d.children(n).collect()
    };
    Ok(wrap_all(vm, kids))
}

/// `kid(n, tag)`: the first child element (called `tag`, if given), or null.
fn n_kid(vm: &mut Vm, c: &Call) -> JsResult {
    let Some(n) = opt_node(vm, &c.arg(0)) else {
        return Ok(Value::Null);
    };
    let tag = match c.arg(1) {
        Value::Undefined => None,
        _ => Some(arg_str(vm, c, 1)?),
    };
    let d = doc(vm);
    let named = |k: NodeId| {
        d.element(k)
            .is_some_and(|e| Some(e.name.as_str()) == tag.as_deref())
    };
    let kid = d.element_children(n).find(|&k| tag.is_none() || named(k));
    Ok(wrap_opt(vm, kid))
}

/// `isRootScroller(el)`: is `el` the page's root element or `<body>`?
fn n_is_root_scroller(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let d = doc(vm);
    Ok(Value::Bool(
        d.document_element() == Some(n) || d.body() == Some(n),
    ))
}

fn n_text(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let d = doc(vm);
    Ok(match &d.node(n).data {
        NodeData::Text(t) | NodeData::Comment(t) | NodeData::Pi { data: t, .. } => s(t),
        NodeData::Element(_) | NodeData::Fragment => s(&d.text_content(n)),
        _ => Value::Null,
    })
}

/// `innerText`: the rendered text (needs current style), or null when the
/// element is not being rendered.
fn n_inner_text(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    flush(vm);
    let p = page_mut(vm);
    let Some(styles) = p.styles.as_ref() else {
        return Ok(Value::Null);
    };
    Ok(match super::innertext::inner_text(&p.doc, styles, n) {
        Some(t) => s(&t),
        None => Value::Null,
    })
}

fn n_set_text(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let t = if c.arg(1).is_nullish() {
        String::new()
    } else {
        arg_str(vm, c, 1)?
    };
    let watch = observed(vm);
    let d = doc(vm);
    let change = match &d.node(n).data {
        NodeData::Text(old) | NodeData::Comment(old) | NodeData::Pi { data: old, .. } => {
            let old = watch.then(|| old.clone());
            d.set_text(n, &t);
            old.map(|old| RawMutation::CharacterData { target: n, old })
        }
        NodeData::Element(_) | NodeData::Fragment => {
            let removed: Vec<NodeId> = d.children(n).collect();
            custom::removing(vm, &removed, None);
            let d = doc(vm);
            d.set_text_content(n, &t);
            watch.then(|| RawMutation::ChildList {
                target: n,
                added: d.children(n).collect(),
                removed,
                prev: None,
                next: None,
            })
        }
        _ => None,
    };
    if let Some(m) = change {
        record(vm, n, m);
    }
    custom::flush(vm)?;
    Ok(Value::Undefined)
}

fn n_contains(vm: &mut Vm, c: &Call) -> JsResult {
    let a = arg_node(vm, c, 0)?;
    let Some(b) = opt_node(vm, &c.arg(1)) else {
        return Ok(Value::Bool(false));
    };
    Ok(Value::Bool(a == b || doc(vm).is_ancestor(a, b)))
}

fn n_connected(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    Ok(Value::Bool(custom::connected(doc(vm), n)))
}

fn n_root(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let r = doc(vm).ancestors(n).last().unwrap_or(n);
    Ok(wrap(vm, r))
}

/// Pre-order index comparison for compareDocumentPosition: -1, 0, 1, or
/// NaN when the nodes are in different trees.
fn n_order(vm: &mut Vm, c: &Call) -> JsResult {
    let a = arg_node(vm, c, 0)?;
    let b = arg_node(vm, c, 1)?;
    let d = doc(vm);
    let root_a = d.ancestors(a).last().unwrap_or(a);
    let root_b = d.ancestors(b).last().unwrap_or(b);
    if root_a != root_b {
        // any order will do, if it is always the same
        let first = root_a.index() < root_b.index();
        return Ok(Value::Num(if first { -2.0 } else { 2.0 }));
    }
    for x in d.descendants(root_a) {
        if x == a {
            return Ok(Value::Num(if a == b { 0.0 } else { -1.0 }));
        }
        if x == b {
            return Ok(Value::Num(1.0));
        }
    }
    Ok(Value::Num(f64::NAN))
}

// ------------------------------------------------------------ attributes

/// The argument `i` as the name of an attribute of `n`. Those of HTML
/// elements are in lower case, but not where a truthy argument `exact`
/// says so, nor in XML.
fn arg_attr(vm: &mut Vm, c: &Call, n: NodeId, i: usize, exact: usize) -> Result<String, Value> {
    let name = arg_str(vm, c, i)?;
    let d = doc(vm);
    Ok(match d.element(n) {
        Some(e) if e.ns == Namespace::Html && !truthy(&c.arg(exact)) && !d.in_xml(n) => {
            name.to_ascii_lowercase()
        }
        _ => name,
    })
}

/// `N.attrNS(node, namespace, name)`: the attribute's whole name.
fn n_attr_ns(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let uri = opt_str(vm, c, 1)?;
    let name = arg_str(vm, c, 2)?;
    let e = doc(vm).element(n);
    let a = e.and_then(|e| e.attr_ns(uri.as_deref(), &name));
    Ok(opt_s(a.map(|a| a.name.as_str())))
}

/// `N.setAttrNS(node, name, value, namespace)`
fn n_set_attr_ns(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let name = arg_str(vm, c, 1)?;
    let uri = opt_str(vm, c, 3)?;
    if let Some(e) = doc(vm).element_mut(n) {
        if uri.is_some() || e.names.is_some() {
            let names = e.names.get_or_insert_default();
            names.attrs.retain(|a| a.0 != name);
            names.attrs.extend(uri.map(|u| (name.clone(), u)));
        }
    }
    set_attr(vm, c, n, name)
}

fn opt_str(vm: &mut Vm, c: &Call, i: usize) -> Result<Option<String>, Value> {
    match c.arg(i).is_nullish() {
        true => Ok(None),
        false => arg_str(vm, c, i).map(Some),
    }
}

/// `CSS.supports(property, value)`, and the check `el.style` makes before
/// it takes a value.
fn n_css_supports(vm: &mut Vm, c: &Call) -> JsResult {
    let name = arg_str(vm, c, 0)?;
    let value = arg_str(vm, c, 1)?;
    Ok(Value::Bool(cs_css::cascade::supports_declaration(
        &name, &value,
    )))
}

/// hide(object, key, value): a property that doesn't enumerate. For what the
/// DOM keeps on its objects, so there is one for every node a script sees.
fn n_hide(vm: &mut Vm, c: &Call) -> JsResult {
    let Value::Obj(o) = c.arg(0) else {
        return vm.type_error("not an object");
    };
    let key = vm.to_property_key(&c.arg(1))?;
    let d = Desc {
        value: Some(c.arg(2)),
        writable: Some(true),
        configurable: Some(true),
        ..Desc::default()
    };
    if !define_from_desc(vm, o, key, d)? {
        return vm.type_error("Cannot define property, object is not extensible");
    }
    Ok(Value::Undefined)
}

/// The declarations of a `style` attribute, as [name, value, important,
/// name, …].
fn n_parse_style(vm: &mut Vm, c: &Call) -> JsResult {
    let text = arg_str(vm, c, 0)?;
    let mut flat = Vec::new();
    let mut declare = |d: &str| {
        let Some((name, value)) = d.split_once(':') else {
            return;
        };
        let (name, mut value) = (name.trim(), value.trim());
        let bang = value.rfind('!');
        let important = bang.filter(|&i| value[i + 1..].trim().eq_ignore_ascii_case("important"));
        if let Some(i) = important {
            value = value[..i].trim_end();
        }
        if !name.is_empty() && !value.is_empty() {
            flat.push(match name.starts_with("--") {
                true => s(name),
                false => s(&name.to_lowercase()),
            });
            flat.push(s(value));
            flat.push(Value::Bool(important.is_some()));
        }
    };
    let (mut depth, mut quote, mut start) = (0, None, 0);
    for (i, b) in text.bytes().enumerate() {
        match b {
            _ if quote.is_some() => quote = quote.filter(|&q| q != b),
            b'"' | b'\'' => quote = Some(b),
            b'(' => depth += 1,
            b')' => depth -= 1,
            b';' if depth <= 0 => {
                declare(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if quote.is_none() {
        declare(&text[start..]);
    }
    Ok(Value::Obj(vm.new_array(flat)))
}

fn n_attr(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let name = arg_attr(vm, c, n, 1, 2)?;
    Ok(opt_s(doc(vm).attr(n, &name)))
}

/// What elements do when a script sets or removes an attribute.
fn attr_changed(vm: &mut Vm, n: NodeId, name: &str) {
    super::canvas::attr_changed(vm, n, name);
    custom::form_attribute(vm, n, name);
    page_mut(vm).media_attr_changed(n, name);
    if name == "src" && doc(vm).is(n, "track") {
        page_mut(vm).track_changed(n);
    }
    if matches!(name, "src" | "srcset" | "crossorigin") {
        page_mut(vm).image_source_set(n);
    }
    if matches!(name, "src" | "srcdoc") {
        page_mut(vm).frame_source_set(n);
    }
}

fn n_set_attr(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let name = arg_attr(vm, c, n, 1, 3)?;
    set_attr(vm, c, n, name)
}

/// Set the attribute `name` to argument 2.
fn set_attr(vm: &mut Vm, c: &Call, n: NodeId, name: String) -> JsResult {
    let value = arg_str(vm, c, 2)?;
    if name.is_empty() || name.contains(|ch| not_in_names(ch) || ch == '=') {
        return Err(dom_err(
            vm,
            "InvalidCharacterError",
            &format!("'{name}' is not a valid attribute name"),
        ));
    }
    if let Some(ev) = name.strip_prefix("on") {
        if doc(vm).attr(n, &name).is_none() {
            *host(vm).wanted.entry(ev.to_string()).or_default() += 1;
        }
    }
    let reacts = custom::observes(vm, n, &name);
    let old = (observed(vm) || reacts).then(|| doc(vm).attr(n, &name).map(str::to_string));
    doc(vm).set_attr(n, &name, &value);
    if name == "type" {
        page::resanitize_input(doc(vm), n);
    }
    if reacts {
        let old = old.clone().flatten();
        custom::attribute(vm, n, name.clone(), old, Some(value));
    }
    attr_changed(vm, n, &name);
    if let Some(old) = old {
        record(
            vm,
            n,
            RawMutation::Attributes {
                target: n,
                name,
                old,
            },
        );
    }
    custom::flush(vm)?;
    Ok(Value::Undefined)
}

fn n_remove_attr(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let name = arg_attr(vm, c, n, 1, 2)?;
    if let Some(old) = doc(vm).attr(n, &name).map(str::to_string) {
        doc(vm).remove_attr(n, &name);
        if name == "type" {
            page::resanitize_input(doc(vm), n);
        }
        if custom::observes(vm, n, &name) {
            custom::attribute(vm, n, name.clone(), Some(old.clone()), None);
        }
        attr_changed(vm, n, &name);
        if observed(vm) {
            record(
                vm,
                n,
                RawMutation::Attributes {
                    target: n,
                    name,
                    old: Some(old),
                },
            );
        }
        custom::flush(vm)?;
    }
    Ok(Value::Undefined)
}

fn n_attrs(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let all: Vec<_> = doc(vm)
        .element(n)
        .map(|e| {
            let one = |a: &cs_dom::Attr| vec![s(&a.name), s(&a.value), opt_s(e.attr_uri(&a.name))];
            e.attrs.iter().map(one).collect()
        })
        .unwrap_or_default();
    let mut out = Vec::new();
    for a in all {
        out.push(array_of(vm, a));
    }
    Ok(array_of(vm, out))
}

// ------------------------------------------------------------ creation

/// What can't be in a name.
fn not_in_names(ch: char) -> bool {
    ch.is_ascii_whitespace() || matches!(ch, '\0' | '/' | '>')
}

/// DOM, "valid element local name"
fn is_element_name(name: &str) -> bool {
    match name.chars().next() {
        Some(c) if c.is_ascii_alphabetic() => !name.contains(not_in_names),
        Some(':' | '_' | '\u{80}'..) => name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | ':' | '_' | '\u{80}'..)),
        _ => false,
    }
}

/// `N.create(tag)`; `N.create(tag, xhtml)`: for an XML document
fn n_create(vm: &mut Vm, c: &Call) -> JsResult {
    let mut tag = arg_str(vm, c, 0)?;
    if !is_element_name(&tag) {
        return Err(dom_err(
            vm,
            "InvalidCharacterError",
            &format!("'{tag}' is not a valid tag name"),
        ));
    }
    let mut ns = Namespace::Html;
    match c.arg(1) {
        Value::Bool(false) => ns = Namespace::Other,
        Value::Bool(true) => {}
        _ => tag.make_ascii_lowercase(),
    }
    let n = doc(vm).create_element(&tag, ns, Vec::new());
    Ok(wrap(vm, n))
}

/// `N.createNS(namespace, prefix, name)`
fn n_create_ns(vm: &mut Vm, c: &Call) -> JsResult {
    let ns = opt_str(vm, c, 0)?;
    let prefix = opt_str(vm, c, 1)?;
    let name = arg_str(vm, c, 2)?;
    let (ns, prefix) = (ns.as_deref(), prefix.as_deref());
    let n = doc(vm).create_element_ns(ns, prefix, &name, Vec::new(), Vec::new());
    Ok(wrap(vm, n))
}

/// `N.validName(name)`: 1 for an element, 2 for an attribute, 3 for a
/// prefix or a doctype (when it has any use).
fn n_valid_name(vm: &mut Vm, c: &Call) -> JsResult {
    let name = arg_str(vm, c, 0)?;
    Ok(Value::Bool(match arg_num(vm, c, 1)? as u8 {
        1 => is_element_name(&name),
        2 => !name.is_empty() && !name.contains(|c| not_in_names(c) || c == '='),
        _ => !name.is_empty() && !name.contains(not_in_names),
    }))
}

fn n_create_pi(vm: &mut Vm, c: &Call) -> JsResult {
    let target = arg_str(vm, c, 0)?;
    let data = arg_str(vm, c, 1)?;
    let n = doc(vm).create_pi(&target, &data);
    Ok(wrap(vm, n))
}

fn n_create_text(vm: &mut Vm, c: &Call) -> JsResult {
    let t = arg_str(vm, c, 0)?;
    let n = doc(vm).create_text(&t);
    Ok(wrap(vm, n))
}

fn n_create_comment(vm: &mut Vm, c: &Call) -> JsResult {
    let t = arg_str(vm, c, 0)?;
    let n = doc(vm).create_comment(&t);
    Ok(wrap(vm, n))
}

fn n_create_fragment(vm: &mut Vm, _c: &Call) -> JsResult {
    let n = doc(vm).create_fragment();
    Ok(wrap(vm, n))
}

/// A detached document node (never rendered; its scripts never run).
fn n_create_document(vm: &mut Vm, c: &Call) -> JsResult {
    let kind = arg_str(vm, c, 0)?;
    let n = doc(vm).create_document_node(&kind);
    Ok(wrap(vm, n))
}

/// `DOMParser`: parse a whole document of a content type into a detached one.
fn n_parse_document(vm: &mut Vm, c: &Call) -> JsResult {
    let html = arg_str(vm, c, 0)?;
    markup_fits(vm, &html)?;
    let kind = arg_str(vm, c, 1)?;
    let parsed = match kind.as_str() {
        "text/html" => cs_html::parse_inert_document(&html),
        _ => cs_html::xml::parse_strict(&html),
    };
    let root = doc(vm).import(&parsed, ROOT);
    doc(vm).set_kind(root, &kind);
    mark_scripts(vm, &[root]);
    Ok(wrap(vm, root))
}

fn n_create_doctype(vm: &mut Vm, c: &Call) -> JsResult {
    let name = arg_str(vm, c, 0)?;
    let public = arg_str(vm, c, 1)?;
    let system = arg_str(vm, c, 2)?;
    let n = doc(vm).create_doctype(&name, &public, &system);
    Ok(wrap(vm, n))
}

// ------------------------------------------------------------ mutation

/// Mark scripts in the subtrees as started without running them
/// (innerHTML-inserted scripts never run).
fn mark_scripts(vm: &mut Vm, roots: &[NodeId]) {
    let d = doc(vm);
    let scripts: Vec<NodeId> = roots
        .iter()
        .flat_map(|&r| {
            d.descendants(r)
                .filter(|&x| d.is(x, "script"))
                .collect::<Vec<_>>()
        })
        .collect();
    host(vm).started.extend(scripts);
}

/// Run scripts that just became connected (inline at once, external
/// after loading), as browsers do for scripts inserted by JS.
fn run_inserted_scripts(vm: &mut Vm, roots: &[NodeId]) {
    let found: Vec<NodeId> = {
        let st = host(vm);
        let Some(page) = st.page.as_ref() else { return };
        let d = &page.doc;
        let mut v = Vec::new();
        for &r in roots {
            if !(r == ROOT || d.is_ancestor(ROOT, r)) {
                continue;
            }
            for x in d.descendants(r) {
                if d.is(x, "script") && !st.started.contains(&x) {
                    v.push(x);
                }
            }
        }
        v
    };
    for sc in found {
        let (kind, src, text, base) = {
            let p = page_mut(vm);
            (
                page::script_kind(&p.doc, sc),
                p.doc.attr(sc, "src").map(str::to_string),
                p.doc.text_content(sc),
                p.base.clone(),
            )
        };
        if kind == ScriptKind::Other {
            continue;
        }
        if src.is_none() && text.trim().is_empty() {
            continue; // an empty script stays unstarted until it gets content
        }
        host(vm).started.insert(sc);
        if kind != ScriptKind::Classic {
            // module scripts and import maps: the tab prepares them after
            // this task (inserted modules run like `async` ones)
            push_action(vm, Action::PrepareScript(sc));
            continue;
        }
        match src {
            Some(src) => {
                if let Ok(u) = base.join(src.trim()) {
                    push_action(vm, Action::LoadScript(sc, u.to_string()));
                }
            }
            None => {
                if !page_mut(vm).may_inline(sc, Inline::Script, &text) {
                    continue;
                }
                let prev = host(vm).current_script.replace(sc);
                let file = format!("{}#inline", page_mut(vm).url);
                custom::aside(vm, |vm| {
                    if let Err(e) = vm.eval_script(&text, &file, false) {
                        if !vm.terminating {
                            let t = vm.error_text(&e);
                            log(vm, cs_api::LogLevel::Error, format!("Uncaught {t}"));
                        }
                    }
                });
                host(vm).current_script = prev;
            }
        }
    }
}

/// May `child` go into `parent`, before `at` or (`replace`) in its place?
fn fits(d: &Document, parent: NodeId, child: NodeId, at: Option<NodeId>, replace: bool) -> bool {
    let doctype = |n: &NodeId| matches!(d.node(*n).data, NodeData::Doctype { .. });
    let element = |n: &NodeId| d.element(*n).is_some();
    if !matches!(d.node(parent).data, NodeData::Document) {
        return !doctype(&child);
    }
    let there: Vec<NodeId> = d.children(parent).collect();
    let split = at.and_then(|r| there.iter().position(|&n| n == r));
    let (before, after) = there.split_at(split.unwrap_or(there.len()));
    let after = &after[usize::from(replace && !after.is_empty())..];
    let any = |f: &dyn Fn(&NodeId) -> bool| before.iter().chain(after).any(f);
    match &d.node(child).data {
        NodeData::Text(_) => false,
        NodeData::Doctype { .. } => !any(&doctype) && !before.iter().any(element),
        NodeData::Element(_) => !any(&element) && !after.iter().any(doctype),
        NodeData::Fragment => {
            let kids = || d.children(child);
            match kids().filter(element).count() {
                _ if kids().any(|k| d.text(k).is_some()) => false,
                0 => true,
                1 => !any(&element) && !after.iter().any(doctype),
                _ => false,
            }
        }
        _ => true,
    }
}

/// `insert(parent, child, reference, replace)`: with `replace` the child
/// takes the place of the reference.
fn n_insert(vm: &mut Vm, c: &Call) -> JsResult {
    let parent = arg_node(vm, c, 0)?;
    let child = arg_node(vm, c, 1)?;
    let mut reference = opt_node(vm, &c.arg(2));
    let replaced = reference.filter(|_| truthy(&c.arg(3)));
    let err = {
        let d = doc(vm);
        let parent_ok = matches!(
            d.node(parent).data,
            NodeData::Document | NodeData::Element(_) | NodeData::Fragment
        );
        if !parent_ok
            || matches!(d.node(child).data, NodeData::Document)
            || child == parent
            || d.is_ancestor(child, parent)
            || d.composed_ancestors(parent).any(|a| a == child)
        {
            Some((
                "HierarchyRequestError",
                "The new child element contains the parent.",
            ))
        } else if reference.is_some_and(|r| d.parent(r) != Some(parent)) {
            Some((
                "NotFoundError",
                "The node before which the new node is to be inserted is not a child of this node.",
            ))
        } else if !fits(d, parent, child, reference, replaced.is_some()) {
            Some((
                "HierarchyRequestError",
                "The new child can't be there: a document has one element, after its one doctype, and no text.",
            ))
        } else {
            None
        }
    };
    if let Some((name, msg)) = err {
        return Err(dom_err(vm, name, msg));
    }
    let moved: Vec<NodeId> = {
        let d = doc(vm);
        if matches!(d.node(child).data, NodeData::Fragment) {
            d.children(child).collect()
        } else {
            vec![child]
        }
    };
    if reference == Some(child) {
        return Ok(c.arg(1));
    }
    if let Some(old) = replaced {
        reference = doc(vm).node(old).next_sibling;
        if reference == Some(child) {
            reference = doc(vm).node(child).next_sibling;
        }
    }
    let watch = observed(vm);
    // moving a node takes it out of where it was
    if watch {
        if let Some((from, m)) = removal_of(doc(vm), child) {
            record(vm, from, m);
        }
    }
    if let Some(old) = replaced {
        custom::removing(vm, &[old], None);
        doc(vm).detach(old);
    }
    custom::removing(vm, &moved, Some(parent));
    doc(vm).insert_before(parent, child, reference);
    custom::inserted(vm, &moved);
    if watch {
        let prev = match moved.first() {
            Some(&first) => doc(vm).node(first).prev_sibling,
            None => match reference {
                Some(r) => doc(vm).node(r).prev_sibling,
                None => doc(vm).node(parent).last_child,
            },
        };
        if replaced.is_some() || !moved.is_empty() {
            record(
                vm,
                parent,
                RawMutation::ChildList {
                    target: parent,
                    added: moved.clone(),
                    removed: replaced.into_iter().collect(),
                    prev,
                    next: reference,
                },
            );
        }
    }
    run_inserted_scripts(vm, &moved);
    custom::flush(vm)?;
    Ok(c.arg(1))
}

/// The parent `n` is about to leave and the record for it (None for a
/// node without a parent, and for fragments, whose children move instead).
fn removal_of(d: &Document, n: NodeId) -> Option<(NodeId, RawMutation)> {
    if matches!(d.node(n).data, NodeData::Fragment) {
        return None;
    }
    let parent = d.parent(n)?;
    let m = RawMutation::ChildList {
        target: parent,
        added: Vec::new(),
        removed: vec![n],
        prev: d.node(n).prev_sibling,
        next: d.node(n).next_sibling,
    };
    Some((parent, m))
}

fn n_remove(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    // recorded first: afterwards the node has no watched ancestors
    if observed(vm) {
        if let Some((from, m)) = removal_of(doc(vm), n) {
            record(vm, from, m);
        }
    }
    custom::removing(vm, &[n], None);
    doc(vm).detach(n);
    custom::flush(vm)?;
    Ok(Value::Undefined)
}

fn n_clone(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let deep = truthy(&c.arg(1));
    let import = truthy(&c.arg(2));
    let d = doc(vm);
    let copy = if deep {
        d.deep_clone(n)
    } else {
        d.clone_node(n)
    };
    let owner = d.owner_document(n);
    if matches!(d.node(n).data, NodeData::Document) {
        let kind = d.kind(n).to_string();
        d.set_kind(copy, &kind);
    } else if owner != ROOT && !import {
        d.set_owner(copy, owner);
    }
    // HTML's cloning steps, for every node copied (both walks are in tree
    // order): form controls keep their state, and a script that has started
    // stays started, so a copy of a script that ran never runs again.
    let pairs: Vec<(NodeId, NodeId)> = if deep {
        d.descendants(n).zip(d.descendants(copy)).collect()
    } else {
        vec![(n, copy)]
    };
    for &(from, to) in &pairs {
        if let Some(v) = d.values.get(&from).cloned() {
            d.values.insert(to, v);
        }
        if let Some(v) = d.checked.get(&from).copied() {
            d.checked.insert(to, v);
        }
        if let Some(v) = d.files.get(&from).cloned() {
            d.files.insert(to, v);
        }
    }
    let st = host(vm);
    let started: Vec<NodeId> = pairs
        .iter()
        .filter(|(from, _)| st.started.contains(from))
        .map(|&(_, to)| to)
        .collect();
    st.started.extend(started);
    custom::cloned(vm, &pairs, import);
    custom::flush(vm)?;
    Ok(wrap(vm, copy))
}

// ------------------------------------------------------------ HTML

fn n_inner_html(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    Ok(s(&cs_html::serialize::inner_html(doc(vm), n)))
}

fn n_outer_html(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    Ok(s(&cs_html::serialize::outer_html(doc(vm), n)))
}

fn n_xml(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    Ok(s(&cs_html::serialize::xml(doc(vm), n)))
}

/// `template.content`: the contents fragment (made on first use).
fn n_template_content(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    match doc(vm).ensure_template_content(n) {
        Some(f) => Ok(wrap(vm, f)),
        None => Ok(Value::Null),
    }
}

fn n_set_inner_html(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let html = arg_str(vm, c, 1)?;
    replace_html(vm, n, &html, false)
}

/// Replace the children of `n` with what `html` parses to; with `shadows`
/// the markup may make shadow roots.
pub(super) fn replace_html(vm: &mut Vm, mut n: NodeId, html: &str, shadows: bool) -> JsResult {
    markup_fits(vm, html)?;
    let d = doc(vm);
    // on a template, the contents are replaced; the context is the template
    let mut template = None;
    if let Some(f) = d.ensure_template_content(n) {
        template = Some(n);
        n = f;
    }
    let removed: Vec<NodeId> = d.children(n).collect();
    custom::removing(vm, &removed, None);
    let d = doc(vm);
    for &k in &removed {
        d.detach(k);
    }
    let context = match template {
        Some(t) => t,
        None if matches!(d.node(n).data, NodeData::Element(_)) => n,
        None => d.shadow_host(n).or_else(|| d.body()).unwrap_or(n),
    };
    let nodes = if shadows {
        cs_html::parse_fragment_unsafe(d, context, html)
    } else {
        cs_html::parse_fragment(d, context, html)
    };
    for &k in &nodes {
        d.append_child(n, k);
    }
    mark_scripts(vm, &nodes);
    custom::parsed(vm, &nodes, n);
    if observed(vm) && !(removed.is_empty() && nodes.is_empty()) {
        record(
            vm,
            n,
            RawMutation::ChildList {
                target: n,
                added: nodes,
                removed,
                prev: None,
                next: None,
            },
        );
    }
    custom::flush(vm)?;
    Ok(Value::Undefined)
}

/// Parse `html` as if inside `context`; returns a DocumentFragment.
fn n_fragment_html(vm: &mut Vm, c: &Call) -> JsResult {
    let context = arg_node(vm, c, 0)?;
    let html = arg_str(vm, c, 1)?;
    markup_fits(vm, &html)?;
    let d = doc(vm);
    let context = if matches!(d.node(context).data, NodeData::Element(_)) {
        context
    } else {
        d.body().unwrap_or(context)
    };
    let nodes = cs_html::parse_fragment(d, context, &html);
    let f = d.create_fragment();
    for &k in &nodes {
        d.append_child(f, k);
    }
    mark_scripts(vm, &nodes);
    custom::parsed(vm, &nodes, context);
    custom::flush(vm)?;
    Ok(wrap(vm, f))
}

// ------------------------------------------------------------ queries

fn selectors(vm: &mut Vm, sel: &str) -> Result<Vec<cs_css::selector::Selector>, Value> {
    match cs_css::selector::parse_selector_list(&cs_css::parser::parse_component_values(sel)) {
        Some(l) => Ok(l),
        None => Err(dom_err(
            vm,
            "SyntaxError",
            &format!("'{sel}' is not a valid selector"),
        )),
    }
}

fn state(vm: &mut Vm) -> cs_css::ElementState {
    host(vm)
        .env
        .as_ref()
        .map(|e| e.state.clone())
        .unwrap_or_default()
}

fn n_query(vm: &mut Vm, c: &Call) -> JsResult {
    let root = arg_node(vm, c, 0)?;
    let sel = arg_str(vm, c, 1)?;
    let all = truthy(&c.arg(2));
    let list = selectors(vm, &sel)?;
    cs_css::selector::reset_has_budget();
    let st = state(vm);
    let d = doc(vm);
    st.scope.set(Some(root).filter(|&n| d.is_element(n)));
    let mut found = Vec::new();
    for n in d.descendants(root).skip(1) {
        if d.is_element(n) && cs_css::selector::matches_any(&list, d, n, &st) {
            found.push(n);
            if !all {
                break;
            }
        }
    }
    if all {
        Ok(wrap_all(vm, found))
    } else {
        let f = found.first().copied();
        Ok(wrap_opt(vm, f))
    }
}

fn n_matches(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let sel = arg_str(vm, c, 1)?;
    let list = selectors(vm, &sel)?;
    cs_css::selector::reset_has_budget();
    let st = state(vm);
    let d = doc(vm);
    st.scope.set(Some(n).filter(|&n| d.is_element(n)));
    Ok(Value::Bool(
        d.is_element(n) && cs_css::selector::matches_any(&list, d, n, &st),
    ))
}

fn n_closest(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let sel = arg_str(vm, c, 1)?;
    let list = selectors(vm, &sel)?;
    cs_css::selector::reset_has_budget();
    let st = state(vm);
    let d = doc(vm);
    st.scope.set(Some(n).filter(|&n| d.is_element(n)));
    let found = std::iter::once(n)
        .chain(d.ancestors(n))
        .find(|&x| d.is_element(x) && cs_css::selector::matches_any(&list, d, x, &st));
    Ok(wrap_opt(vm, found))
}

fn n_by_id(vm: &mut Vm, c: &Call) -> JsResult {
    let id = arg_str(vm, c, 0)?;
    let root = opt_node(vm, &c.arg(1)).unwrap_or(ROOT);
    let d = doc(vm);
    let found = d
        .descendants(root)
        .skip(1)
        .find(|&n| !id.is_empty() && d.element(n).and_then(|e| e.id()) == Some(id.as_str()));
    Ok(wrap_opt(vm, found))
}

fn n_by_tag(vm: &mut Vm, c: &Call) -> JsResult {
    let root = arg_node(vm, c, 0)?;
    let tag = arg_str(vm, c, 1)?;
    let lower = tag.to_ascii_lowercase();
    let d = doc(vm);
    // (in HTML, elements of HTML have their name in lower case)
    let html = !d.in_xml(root);
    let found: Vec<NodeId> = d
        .descendants(root)
        .skip(1)
        .filter(|&n| match d.element(n) {
            Some(e) => {
                tag == "*"
                    || e.qualified()
                        == if html && e.ns == Namespace::Html {
                            &lower
                        } else {
                            &tag
                        }
                        .as_str()
            }
            None => false,
        })
        .collect();
    Ok(wrap_all(vm, found))
}

/// `N.byTagNS(root, namespace, name)`; `*` is any.
fn n_by_tag_ns(vm: &mut Vm, c: &Call) -> JsResult {
    let root = arg_node(vm, c, 0)?;
    let uri = opt_str(vm, c, 1)?;
    let name = arg_str(vm, c, 2)?;
    let d = doc(vm);
    let is = |e: &cs_dom::ElementData| {
        (name == "*" || e.name == name)
            && (uri.as_deref() == Some("*") || e.uri() == uri.as_deref())
    };
    let found: Vec<NodeId> = d
        .descendants(root)
        .skip(1)
        .filter(|&n| d.element(n).is_some_and(is))
        .collect();
    Ok(wrap_all(vm, found))
}

fn n_equal(vm: &mut Vm, c: &Call) -> JsResult {
    let a = arg_node(vm, c, 0)?;
    let b = arg_node(vm, c, 1)?;
    Ok(Value::Bool(doc(vm).equal(a, b)))
}

/// `N.attrUri(node, name)`: the namespace of an attribute written `name`.
fn n_attr_uri(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let name = arg_str(vm, c, 1)?;
    Ok(opt_s(doc(vm).element(n).and_then(|e| e.attr_uri(&name))))
}

fn n_by_class(vm: &mut Vm, c: &Call) -> JsResult {
    let root = arg_node(vm, c, 0)?;
    let names = arg_str(vm, c, 1)?;
    let want: Vec<&str> = names.split_ascii_whitespace().collect();
    if want.is_empty() {
        return Ok(array_of(vm, Vec::new()));
    }
    let d = doc(vm);
    let found: Vec<NodeId> = d
        .descendants(root)
        .skip(1)
        .filter(|&n| {
            d.element(n)
                .map(|e| want.iter().all(|w| e.has_class(w)))
                .unwrap_or(false)
        })
        .collect();
    Ok(wrap_all(vm, found))
}

fn n_by_name(vm: &mut Vm, c: &Call) -> JsResult {
    let name = arg_str(vm, c, 0)?;
    let d = doc(vm);
    let found: Vec<NodeId> = d
        .descendants(ROOT)
        .filter(|&n| d.attr(n, "name") == Some(name.as_str()))
        .collect();
    Ok(wrap_all(vm, found))
}

/// `controls(form, name)`: the controls `form` owns in tree order, as
/// `form.elements` lists them; with `name`, those with that id or name.
fn n_controls(vm: &mut Vm, c: &Call) -> JsResult {
    let form = arg_node(vm, c, 0)?;
    let name = match c.arg(1) {
        Value::Undefined => None,
        _ => Some(arg_str(vm, c, 1)?),
    };
    let st = host(vm);
    let d = &st.page.as_ref().expect("page lent to the VM").doc;
    let kept = &mut st.form_controls;
    let key = (d.version, d.nodes.len(), d.form.associated.len());
    if kept.key != Some(key) {
        kept.key = Some(key);
        kept.forms.clear();
    }
    let all = kept
        .forms
        .entry(form)
        .or_insert_with(|| d.form_controls(form, false));
    let named = |n: &NodeId| match name.as_deref() {
        Some(k) => !k.is_empty() && ["id", "name"].iter().any(|a| d.attr(*n, a) == Some(k)),
        None => true,
    };
    let found = all.iter().copied().filter(named).collect();
    Ok(wrap_all(vm, found))
}

/// The controls of each form asked about, kept until the document changes.
/// A form's named controls come before its own properties, so reading even
/// `form.nodeType` asks for them: without this, a walk of the document each
/// time.
#[derive(Default)]
pub(crate) struct FormControls {
    /// `doc.version`, node count and form-associated element count when
    /// filled.
    key: Option<(u64, usize, usize)>,
    forms: HashMap<NodeId, Vec<NodeId>>,
}

/// The named properties of the Window object: HTML elements with an `id`,
/// and `embed`, `form`, `iframe`, `img` and `object` elements with a
/// `name`, in tree order. One walk of the document fills it; it is kept
/// until the document changes, so a script that misses many globals (a
/// miss reaches the WindowProperties proxy) doesn't walk the tree each time.
#[derive(Default)]
pub(crate) struct WindowNames {
    /// `doc.version` and node count when built.
    key: Option<(u64, usize)>,
    /// Supported property names in order, each once.
    order: Vec<String>,
    elements: HashMap<String, Vec<NodeId>>,
}

const WINDOW_NAMED_TAGS: [&str; 5] = ["embed", "form", "iframe", "img", "object"];

fn window_names(vm: &mut Vm) -> &WindowNames {
    let st = host(vm);
    let d = &st.page.as_ref().expect("page lent to the VM").doc;
    let key = (d.version, d.nodes.len());
    let w = &mut st.window_names;
    if w.key != Some(key) {
        w.key = Some(key);
        w.order.clear();
        w.elements.clear();
        let add = |w: &mut WindowNames, v: &str, n: NodeId| {
            if v.is_empty() {
                return;
            }
            match w.elements.get_mut(v) {
                Some(list) => {
                    if list.last() != Some(&n) {
                        list.push(n);
                    }
                }
                None => {
                    w.order.push(v.to_string());
                    w.elements.insert(v.to_string(), vec![n]);
                }
            }
        };
        for n in d.descendants(ROOT) {
            let Some(e) = d.element(n) else { continue };
            if e.ns == Namespace::Html && WINDOW_NAMED_TAGS.contains(&e.name.as_str()) {
                if let Some(v) = e.attr("name") {
                    add(w, v, n);
                }
            }
            if let Some(v) = e.id() {
                add(w, v, n);
            }
        }
    }
    &st.window_names
}

/// `N.windowNamed(name)`: `undefined`, the number of the window of a frame
/// with that name (or at that place), the one element, or an array of them
/// (dom.js makes that an HTMLCollection).
fn n_window_named(vm: &mut Vm, c: &Call) -> JsResult {
    let name = arg_str(vm, c, 0)?;
    if name.bytes().all(|b| b.is_ascii_digit()) {
        let d = doc(vm);
        let n = name.parse::<usize>().ok().and_then(|i| {
            let mut all = d.descendants(ROOT).filter(|&n| d.is(n, "iframe"));
            all.nth(i)
        });
        let win = n.and_then(|n| super::frames::window_of(vm, n));
        return Ok(win.map_or(Value::Undefined, |w| Value::Num(w as f64)));
    }
    let found = window_names(vm)
        .elements
        .get(&name)
        .cloned()
        .unwrap_or_default();
    let d = doc(vm);
    let frame = found
        .iter()
        .find(|&&n| d.is(n, "iframe") && d.attr(n, "name") == Some(name.as_str()));
    if let Some(w) = frame.and_then(|&n| super::frames::window_of(vm, n)) {
        return Ok(Value::Num(w as f64));
    }
    Ok(match found.len() {
        0 => Value::Undefined,
        1 => wrap_opt(vm, found.first().copied()),
        _ => wrap_all(vm, found),
    })
}

/// `N.windowNames()`: the supported property names of the Window object.
fn n_window_names(vm: &mut Vm, _c: &Call) -> JsResult {
    let vals: Vec<Value> = window_names(vm).order.iter().map(|x| s(x)).collect();
    Ok(Value::Obj(vm.new_array(vals)))
}

// ------------------------------------------------------------ dataset

/// The `data-*` attribute for a DOMStringMap property name, or `None` when
/// the name has a `-` followed by an ASCII lowercase letter (HTML's rules:
/// the setter throws SyntaxError, the getter and deleter find nothing).
fn data_attr_name(key: &str) -> Option<String> {
    let b = key.as_bytes();
    if b.windows(2)
        .any(|w| w[0] == b'-' && w[1].is_ascii_lowercase())
    {
        return None;
    }
    let mut out = String::with_capacity(key.len() + 8);
    out.push_str("data-");
    for ch in key.chars() {
        if ch.is_ascii_uppercase() {
            out.push('-');
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

/// `N.dataAttr(key)`: the attribute name, or null.
fn n_data_attr(vm: &mut Vm, c: &Call) -> JsResult {
    let key = arg_str(vm, c, 0)?;
    Ok(data_attr_name(&key).map_or(Value::Null, |a| s(&a)))
}

/// `N.dataGet(el, key)`: the value of a supported property name, or null.
fn n_data_get(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let key = arg_str(vm, c, 1)?;
    let Some(a) = data_attr_name(&key) else {
        return Ok(Value::Null);
    };
    Ok(doc(vm).attr(n, &a).map_or(Value::Null, s))
}

/// `N.dataKeys(el)`: the supported property names, in attribute order.
fn n_data_keys(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let keys: Vec<Value> = match doc(vm).element(n) {
        Some(e) => e
            .attrs
            .iter()
            .filter_map(|a| a.name.strip_prefix("data-"))
            .filter(|rest| !rest.bytes().any(|b| b.is_ascii_uppercase()))
            .map(|rest| {
                let mut k = String::with_capacity(rest.len());
                let mut it = rest.chars().peekable();
                while let Some(ch) = it.next() {
                    match it.peek() {
                        Some(&nx) if ch == '-' && nx.is_ascii_lowercase() => {
                            k.push(nx.to_ascii_uppercase());
                            it.next();
                        }
                        _ => k.push(ch),
                    }
                }
                s(&k)
            })
            .collect(),
        None => Vec::new(),
    };
    Ok(Value::Obj(vm.new_array(keys)))
}

// ------------------------------------------------------------ layout

/// Viewport-relative rects of `n`'s fragments.
fn fragment_rects(page: &mut Page, n: NodeId) -> Vec<[f64; 4]> {
    let (sx, sy) = (page.scroll_x, page.scroll_y);
    let mut out = Vec::new();
    let mut kinds = Vec::new();
    for r in page.geometry().0.rects(n) {
        let (dx, dy) = if r.fixed { (0.0, 0.0) } else { (sx, sy) };
        let [x, y, w, h] = r.rect;
        out.push([(x - dx) as f64, (y - dy) as f64, w as f64, h as f64]);
        kinds.push(r.kind == crate::geometry::Kind::Text);
    }
    // an element's text fragments carry its node too; its rectangles are
    // its own boxes, not the text that may overflow them (a fixed-height
    // or fixed-width block), so text counts only for an element without
    // boxes of its own
    let boxes: Vec<[f64; 4]> = out
        .iter()
        .zip(&kinds)
        .filter(|(_, t)| !**t)
        .map(|(r, _)| *r)
        .collect();
    if boxes.is_empty() {
        out
    } else {
        boxes
    }
}

fn n_rects(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    flush(vm);
    let rects = fragment_rects(page_mut(vm), n);
    let mut out = Vec::new();
    for r in rects {
        let v = nums(vm, &r);
        out.push(v);
    }
    Ok(array_of(vm, out))
}

/// `[docX, docY, w, h, clientW, clientH, scrollW, scrollH, borderL, borderT]`
/// of the first fragment, or null.
fn n_box(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    flush(vm);
    let (geometry, layout) = page_mut(vm).geometry();
    let found = geometry.first(layout, n).map(|f| {
        let pb = f.padding_box();
        // a scroll container's scroll size is what it can scroll over
        let (sw, sh) = if f.is_scroll_container() {
            let (mx, my) = f.max_scroll();
            (pb.w + mx, pb.h + my)
        } else {
            let ov = f.overflow_rect();
            (ov.w.max(pb.w), ov.h.max(pb.h))
        };
        [
            f.rect.x as f64,
            f.rect.y as f64,
            f.rect.w as f64,
            f.rect.h as f64,
            pb.w as f64,
            pb.h as f64,
            sw as f64,
            sh as f64,
            f.border[3] as f64,
            f.border[0] as f64,
        ]
    });
    Ok(match found {
        Some(b) => nums(vm, &b),
        None => Value::Null,
    })
}

/// `offsetParent`, for an element with a box and up-to-date style.
fn offset_parent(p: &Page, n: NodeId) -> Option<NodeId> {
    let styles = p.styles.as_ref()?;
    let body = p.doc.body();
    if Some(n) == body || Some(n) == p.doc.document_element() {
        return None;
    }
    let position = styles.get(n)?.position;
    p.doc.ancestors(n).find(|&a| {
        let Some(s) = styles.get(a) else {
            return false;
        };
        let holds = s.transform.is_set();
        match position {
            // the viewport holds a fixed box, unless a transform does
            Position::Fixed => holds,
            _ if holds || s.position != Position::Static || Some(a) == body => true,
            Position::Static => ["td", "th", "table"].iter().any(|t| p.doc.is(a, t)),
            _ => false,
        }
    })
}

fn n_offset_parent(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    flush(vm);
    let p = page_mut(vm);
    let (g, layout) = p.geometry();
    let boxed = g.first(layout, n).is_some();
    let parent = boxed.then(|| offset_parent(p, n)).flatten();
    Ok(wrap_opt(vm, parent))
}

/// `offset(el)`: `[offsetLeft, offsetTop]`.
fn n_offset(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    flush(vm);
    let p = page_mut(vm);
    let from = offset_parent(p, n);
    // a static body is not where its content's offsets start: the page is
    let from = from.filter(|&f| {
        let s = p.styles.as_ref().and_then(|s| s.get(f));
        Some(f) != p.doc.body()
            || s.is_some_and(|s| s.position != Position::Static || s.transform.is_set())
    });
    let is_body = p.doc.body() == Some(n);
    let (g, layout) = p.geometry();
    let at = match g.first(layout, n) {
        Some(f) if !is_body => {
            let o = from
                .and_then(|p| g.first(layout, p))
                .map(|p| p.padding_box());
            let (x, y) = o.map_or((0.0, 0.0), |b| (b.x, b.y));
            [(f.rect.x - x) as f64, (f.rect.y - y) as f64]
        }
        _ => [0.0; 2],
    };
    Ok(nums(vm, &at))
}

/// `[innerWidth, innerHeight, devicePixelRatio, scrollX, scrollY, docW, docH]`
fn n_viewport(vm: &mut Vm, _c: &Call) -> JsResult {
    flush(vm);
    let st = host(vm);
    let (vw, vh, dpr) = st
        .env
        .as_ref()
        .map(|e| (e.vw, e.vh, e.scale))
        .unwrap_or((800.0, 600.0, 1.0));
    let p = st.page.as_ref().expect("page");
    let v = [
        vw as f64,
        vh as f64,
        dpr as f64,
        p.scroll_x as f64,
        p.scroll_y as f64,
        p.layout.width.max(vw) as f64,
        p.layout.height.max(vh) as f64,
    ];
    Ok(nums(vm, &v))
}

fn n_scroll_to(vm: &mut Vm, c: &Call) -> JsResult {
    let x = arg_num(vm, c, 0)?;
    let y = arg_num(vm, c, 1)?;
    flush(vm);
    let st = host(vm);
    let (vw, vh) = st
        .env
        .as_ref()
        .map(|e| (e.vw, e.vh))
        .unwrap_or((800.0, 600.0));
    let p = st.page.as_mut().expect("page");
    if x.is_finite() {
        p.scroll_x = x as f32;
    }
    if y.is_finite() {
        p.scroll_y = y as f32;
    }
    p.clamp_scroll(vw, vh);
    p.paint_dirty = true;
    Ok(Value::Undefined)
}

/// `[scrollLeft, scrollTop, maxLeft, maxTop]` of a scroll container, or
/// null for any other element.
fn n_el_scroll(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    flush(vm);
    let (geometry, layout) = page_mut(vm).geometry();
    // most elements have no fragment or are not scroll containers
    let info = match geometry.first(layout, n) {
        Some(f) if f.is_scroll_container() => layout.scroll_info(n),
        _ => None,
    };
    Ok(match info {
        Some(i) => {
            let v = [
                i.offset.0 as f64,
                i.offset.1 as f64,
                i.max.0 as f64,
                i.max.1 as f64,
            ];
            nums(vm, &v)
        }
        None => Value::Null,
    })
}

/// Scroll a scroll container to (x, y); NaN keeps that coordinate.
fn n_el_scroll_to(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let x = arg_num(vm, c, 1)?;
    let y = arg_num(vm, c, 2)?;
    flush(vm);
    let moved = page_mut(vm).scroll_element(n, x, y);
    Ok(Value::Bool(moved))
}

fn n_hit(vm: &mut Vm, c: &Call) -> JsResult {
    let x = arg_num(vm, c, 0)? as f32;
    let y = arg_num(vm, c, 1)? as f32;
    flush(vm);
    let p = page_mut(vm);
    let hit = p
        .layout
        .hit_test(x + p.scroll_x, y + p.scroll_y, p.scroll_y);
    let hit = hit.map(|h| {
        if p.doc.is_element(h) {
            h
        } else {
            p.doc.parent(h).unwrap_or(h)
        }
    });
    Ok(wrap_opt(vm, hit))
}

fn n_computed(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let prop = arg_str(vm, c, 1)?;
    let pseudo = if c.arg(2).is_nullish() {
        String::new()
    } else {
        arg_str(vm, c, 2)?
    };
    let own = pseudo.is_empty();
    flush_as_far(vm, false);
    let of = |p: &Page| {
        let styles = p.styles.as_ref()?;
        match pseudo.trim_start_matches(':') {
            "before" => styles.before.get(&n),
            "after" => styles.after.get(&n),
            _ => styles.get(n),
        }
        .cloned()
    };
    let Some(cs) = of(page_mut(vm)) else {
        // not rendered (display: none or detached)
        let p = page_mut(vm);
        return Ok(s(if prop == "display" && p.doc.is_element(n) {
            "none"
        } else {
            ""
        }));
    };
    let placed = own && computed::needs_layout(&cs, &prop);
    let mut cs = cs;
    if placed {
        flush_as_far(vm, true);
        // (container queries can restyle it)
        cs = of(page_mut(vm)).unwrap_or(cs);
    }
    let view = host(vm).env.as_ref().map_or((0.0, 0.0), |e| (e.vw, e.vh));
    let p = page_mut(vm);
    if placed {
        p.geometry();
    }
    let p = &*p;
    let source = computed::Source {
        page: p,
        cs: &cs,
        node: n,
        frag: if placed { p.known_box(n) } else { None },
        view,
    };
    Ok(s(&source.get(&prop)))
}

// ------------------------------------------------------------ document & window

fn n_title(vm: &mut Vm, _c: &Call) -> JsResult {
    Ok(s(&page_mut(vm).title()))
}

fn n_set_title(vm: &mut Vm, c: &Call) -> JsResult {
    let t = arg_str(vm, c, 0)?;
    let d = doc(vm);
    let existing = d.descendants(ROOT).find(|&n| d.is(n, "title"));
    let el = match existing {
        Some(e) => e,
        None => {
            let Some(head) = d.head() else {
                return Ok(Value::Undefined);
            };
            let e = d.create_element("title", Namespace::Html, Vec::new());
            d.append_child(head, e);
            e
        }
    };
    d.set_text_content(el, &t);
    Ok(Value::Undefined)
}

fn n_url(vm: &mut Vm, _c: &Call) -> JsResult {
    Ok(s(&page_mut(vm).url.to_string()))
}

/// `sameOrigin(url)`: is it of this page's origin?
fn n_same_origin(vm: &mut Vm, c: &Call) -> JsResult {
    let u = arg_str(vm, c, 0)?;
    let page = &page_mut(vm).origin;
    let same = cs_net::Url::parse(&u).is_ok_and(|u| crate::cors::same_origin(page, &u));
    Ok(Value::Bool(same))
}

fn n_base(vm: &mut Vm, _c: &Call) -> JsResult {
    Ok(s(&page_mut(vm).base.to_string()))
}

/// Resolve against the document base; the input when it doesn't parse.
fn n_resolve(vm: &mut Vm, c: &Call) -> JsResult {
    let u = arg_str(vm, c, 0)?;
    let p = page_mut(vm);
    Ok(s(&p
        .base
        .join(u.trim())
        .map(|x| x.to_string())
        .unwrap_or(u)))
}

fn n_referrer(vm: &mut Vm, _c: &Call) -> JsResult {
    let r = host(vm)
        .env
        .as_ref()
        .map(|e| e.referrer.clone())
        .unwrap_or_default();
    Ok(s(&r))
}

fn n_ready_state(vm: &mut Vm, _c: &Call) -> JsResult {
    Ok(s(page_mut(vm).ready.name()))
}

fn n_write(vm: &mut Vm, c: &Call) -> JsResult {
    let text = arg_str(vm, c, 0)?;
    let p = page_mut(vm);
    match p.parser.as_mut() {
        Some(parser) if !parser.is_done() || p.ready == page::Ready::Loading => {
            let was = parser.input_clipped();
            parser.write(&text);
            if !was && parser.input_clipped() {
                log(
                    vm,
                    cs_api::LogLevel::Warn,
                    format!(
                        "document.write(): the document reached {} MiB; further writes are ignored",
                        cs_html::tokenizer::MAX_INPUT >> 20
                    ),
                );
            }
        }
        _ => log(
            vm,
            cs_api::LogLevel::Warn,
            "document.write() after the page has loaded is ignored by the native engine".into(),
        ),
    }
    Ok(Value::Undefined)
}

fn n_navigate(vm: &mut Vm, c: &Call) -> JsResult {
    let u = arg_str(vm, c, 0)?;
    let replace = truthy(&c.arg(1));
    let target = page_mut(vm).base.join(u.trim()).map(|x| x.to_string());
    match target {
        Ok(url) => push_action(vm, Action::Navigate { url, replace }),
        Err(_) => {
            return Err(dom_err(
                vm,
                "SyntaxError",
                &format!("'{u}' is not a valid URL"),
            ))
        }
    }
    Ok(Value::Undefined)
}

fn n_reload(vm: &mut Vm, _c: &Call) -> JsResult {
    push_action(vm, Action::Reload);
    Ok(Value::Undefined)
}

fn n_history_go(vm: &mut Vm, c: &Call) -> JsResult {
    let d = arg_num(vm, c, 0)?;
    push_action(
        vm,
        Action::HistoryGo(if d.is_finite() { d as i32 } else { 0 }),
    );
    Ok(Value::Undefined)
}

fn n_history_length(vm: &mut Vm, _c: &Call) -> JsResult {
    Ok(Value::Num(
        host(vm)
            .env
            .as_ref()
            .map(|e| e.tree.borrow().history_len.max(1))
            .unwrap_or(1) as f64,
    ))
}

/// `pushState`/`replaceState` URL change, within what
/// [`crate::cors::can_rewrite_url`] allows.
fn n_push_state(vm: &mut Vm, c: &Call) -> JsResult {
    let replace = truthy(&c.arg(1));
    let cur = page_mut(vm).url.clone();
    let target = if c.arg(0).is_nullish() {
        cur.clone()
    } else {
        let u = arg_str(vm, c, 0)?;
        match page_mut(vm).base.join(u.trim()) {
            Ok(t) => t,
            Err(_) => {
                return Err(dom_err(
                    vm,
                    "SecurityError",
                    &format!("'{u}' is not a valid URL"),
                ))
            }
        }
    };
    if !crate::cors::can_rewrite_url(&cur, &target) {
        return Err(dom_err(
            vm,
            "SecurityError",
            &format!(
                "A history state object with URL '{target}' cannot be created in a document with URL '{cur}'"
            ),
        ));
    }
    page_mut(vm).set_url(target.clone());
    push_action(
        vm,
        Action::PushState {
            url: target.to_string(),
            replace,
        },
    );
    Ok(Value::Undefined)
}

fn n_focus(vm: &mut Vm, c: &Call) -> JsResult {
    let n = opt_node(vm, &c.arg(0));
    if let Some(n) = n {
        if !page::is_focusable(doc(vm), n) {
            return Ok(Value::Bool(false));
        }
    }
    if let Some(e) = host(vm).env.as_mut() {
        e.focus = n;
    }
    push_action(vm, Action::Focus(n));
    Ok(Value::Bool(true))
}

fn n_active(vm: &mut Vm, _c: &Call) -> JsResult {
    let f = host(vm).env.as_ref().and_then(|e| e.focus);
    Ok(wrap_opt(vm, f))
}

fn n_focusable(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    Ok(Value::Bool(page::is_focusable(doc(vm), n)))
}

fn n_close(vm: &mut Vm, _c: &Call) -> JsResult {
    push_action(vm, Action::Close);
    Ok(Value::Undefined)
}

fn n_log(vm: &mut Vm, c: &Call) -> JsResult {
    let level = arg_str(vm, c, 0)?;
    let msg = arg_str(vm, c, 1)?;
    log(vm, super::level_of(&level), msg);
    Ok(Value::Undefined)
}

fn n_now(vm: &mut Vm, _c: &Call) -> JsResult {
    Ok(Value::Num(host(vm).origin.elapsed().as_secs_f64() * 1000.0))
}

fn n_set_timer(vm: &mut Vm, c: &Call) -> JsResult {
    let Some(f) = c.arg(0).as_obj().filter(|_| vm.is_callable(&c.arg(0))) else {
        return vm.type_error("timer callback is not a function");
    };
    let ms = arg_num(vm, c, 1)?;
    let ms = if ms.is_finite() {
        ms.clamp(0.0, 2_147_483_647.0)
    } else {
        0.0
    };
    let repeat = truthy(&c.arg(2));
    let pid = retain(vm, f);
    let st = host(vm);
    let id = st.next_timer;
    st.next_timer += 1;
    let delay = std::time::Duration::from_secs_f64(ms / 1000.0);
    let interval = repeat.then(|| delay.max(std::time::Duration::from_millis(10)));
    st.timers.push(super::Timer {
        id,
        due: std::time::Instant::now() + delay,
        interval,
        func: f,
        pid,
    });
    Ok(Value::Num(id as f64))
}

fn n_clear_timer(vm: &mut Vm, c: &Call) -> JsResult {
    let id = arg_num(vm, c, 0)?;
    let st = host(vm);
    if let Some(i) = st.timers.iter().position(|t| t.id as f64 == id) {
        let t = st.timers.remove(i);
        release(vm, t.pid);
    }
    Ok(Value::Undefined)
}

/// Must `document.fonts.ready` wait? Then its hook runs when it is due.
fn n_await_fonts(vm: &mut Vm, _: &Call) -> JsResult {
    let p = page_mut(vm);
    p.note_dom_changes();
    p.fonts_awaited = !p.fonts_settled();
    Ok(Value::Bool(p.fonts_awaited))
}

fn n_raf(vm: &mut Vm, c: &Call) -> JsResult {
    let Some(f) = c.arg(0).as_obj().filter(|_| vm.is_callable(&c.arg(0))) else {
        return vm.type_error("requestAnimationFrame callback is not a function");
    };
    let pid = retain(vm, f);
    let st = host(vm);
    let id = st.next_timer;
    st.next_timer += 1;
    st.rafs.push((id, f, pid));
    Ok(Value::Num(id as f64))
}

fn n_cancel_raf(vm: &mut Vm, c: &Call) -> JsResult {
    let id = arg_num(vm, c, 0)?;
    let st = host(vm);
    if let Some(i) = st.rafs.iter().position(|r| r.0 as f64 == id) {
        let (_, _, pid) = st.rafs.remove(i);
        release(vm, pid);
    }
    Ok(Value::Undefined)
}

fn n_want(vm: &mut Vm, c: &Call) -> JsResult {
    let ty = arg_str(vm, c, 0)?;
    let delta = arg_num(vm, c, 1)?;
    let e = host(vm).wanted.entry(ty).or_default();
    *e = (*e as f64 + delta).max(0.0) as usize;
    Ok(Value::Undefined)
}

fn n_ua(vm: &mut Vm, _c: &Call) -> JsResult {
    let ua = host(vm)
        .env
        .as_ref()
        .map(|e| e.client.user_agent.clone())
        .unwrap_or_default();
    Ok(s(&ua))
}

fn n_current_script(vm: &mut Vm, _c: &Call) -> JsResult {
    let n = host(vm).current_script;
    Ok(wrap_opt(vm, n))
}

fn n_activate(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let bits = arg_num(vm, c, 1).unwrap_or(0.0);
    push_action(
        vm,
        Action::Activate(n, if bits.is_finite() { bits as u8 } else { 0 }),
    );
    Ok(Value::Undefined)
}

fn n_submit(vm: &mut Vm, c: &Call) -> JsResult {
    let form = arg_node(vm, c, 0)?;
    let submitter = opt_node(vm, &c.arg(1));
    push_action(vm, Action::Submit { form, submitter });
    Ok(Value::Undefined)
}

fn n_reset(vm: &mut Vm, c: &Call) -> JsResult {
    let form = arg_node(vm, c, 0)?;
    let p = page_mut(vm);
    p.doc.reset_form(form);
    p.style_dirty = true;
    p.layout_dirty = true;
    p.paint_dirty = true;
    Ok(Value::Undefined)
}

fn n_media(vm: &mut Vm, c: &Call) -> JsResult {
    let q = arg_str(vm, c, 0)?;
    let ctx = host(vm).env.as_ref().map(|e| e.media);
    Ok(Value::Bool(match ctx {
        Some(ctx) => page::media_matches(&Some(q), &ctx),
        None => false,
    }))
}

/// `[href, protocol, username, password, host, hostname, port, pathname,
/// search, hash, origin]`, or null when `href` doesn't parse.
fn n_url_parse(vm: &mut Vm, c: &Call) -> JsResult {
    let href = arg_str(vm, c, 0)?;
    let base = if c.arg(1).is_nullish() {
        None
    } else {
        let b = arg_str(vm, c, 1)?;
        match Url::parse(&b) {
            Ok(u) => Some(u),
            Err(_) => return Ok(Value::Null),
        }
    };
    // the parser strips C0 controls and spaces around the input, as the
    // URL Standard says; other white space is part of the URL
    let Ok(u) = Url::parse_with_base(&href, base.as_ref()) else {
        return Ok(Value::Null);
    };
    let host_s = u.host.clone().unwrap_or_default();
    let port = u.port.map(|p| p.to_string()).unwrap_or_default();
    let host_port = if port.is_empty() {
        host_s.clone()
    } else {
        format!("{host_s}:{port}")
    };
    let parts = [
        u.to_string(),
        format!("{}:", u.scheme),
        u.username.clone(),
        u.password.clone(),
        host_port,
        host_s,
        port,
        u.path.clone(),
        u.query
            .as_ref()
            .filter(|q| !q.is_empty())
            .map(|q| format!("?{q}"))
            .unwrap_or_default(),
        u.fragment
            .as_ref()
            .filter(|f| !f.is_empty())
            .map(|f| format!("#{f}"))
            .unwrap_or_default(),
        u.origin(),
    ];
    let v: Vec<Value> = parts.iter().map(|p| s(p)).collect();
    Ok(array_of(vm, v))
}

/// `handler(source)`: the function of an `on…` attribute, null if the
/// page's policy doesn't allow such.
fn n_handler(vm: &mut Vm, c: &Call) -> JsResult {
    let src = arg_str(vm, c, 0)?;
    let p = page_mut(vm);
    let ok = p.csp.allows_inline(Inline::Handler, &src, None);
    if !p.noted(ok) {
        return Ok(Value::Null);
    }
    let no_eval = vm.no_eval.take();
    let proto = vm.realm.function_proto;
    let mut compile = |args: &[Value]| {
        let call = Call {
            this: Value::Undefined,
            args,
            new_target: None,
            callee: c.callee,
        };
        dynamic_function(vm, &call, "function", proto)
    };
    // The attribute must be a function body by itself before it goes into
    // the one that puts its scope around it.
    let f = compile(&[s("event"), s(&src)]).and_then(|_| {
        compile(&[s(&format!(
            "with (arguments[0]) with (arguments[1]) with (arguments[2])\n\
             return function (event) {{\n{src}\n}};"
        ))])
    });
    vm.no_eval = no_eval;
    f
}

/// Whose cookies the page's scripts see, and how: it may be in a frame
/// of another site; None where there are none, an error for documents that
/// aren't their own origin.
fn cookie_url(vm: &mut Vm) -> Result<Option<(Url, Access)>, Value> {
    let o = &page_mut(vm).origin;
    if !matches!(o.url.scheme.as_str(), "http" | "https" | "data") {
        return Ok(None);
    }
    if !o.opaque {
        let by = match o.cross_site() {
            true => Access::FrameScript,
            false => Access::Script,
        };
        return Ok(Some((o.url.clone(), by)));
    }
    Err(dom_err(
        vm,
        "SecurityError",
        "Cookies are disabled for this document: it has no origin.",
    ))
}

fn n_cookie(vm: &mut Vm, _c: &Call) -> JsResult {
    let Some((url, by)) = cookie_url(vm)? else {
        return Ok(s(""));
    };
    let v = host(vm)
        .env
        .as_ref()
        .and_then(|e| cs_net::lock(&e.client.cookies).get(&url, by))
        .unwrap_or_default();
    Ok(s(&v))
}

fn n_set_cookie(vm: &mut Vm, c: &Call) -> JsResult {
    let v = arg_str(vm, c, 0)?;
    let Some((url, by)) = cookie_url(vm)? else {
        return Ok(Value::Undefined);
    };
    if let Some(e) = host(vm).env.as_ref() {
        cs_net::lock(&e.client.cookies).set(&url, &v, by);
    }
    Ok(Value::Undefined)
}

fn n_natural(vm: &mut Vm, c: &Call) -> JsResult {
    let n = arg_node(vm, c, 0)?;
    let p = page_mut(vm);
    let size = p
        .img_nodes
        .get(&n)
        .and_then(|(u, density)| match p.images.get(u) {
            Some(crate::page::Img::Loaded(r)) => {
                let side = |v: u32| (v as f64 / *density as f64).round();
                Some([side(r.width), side(r.height), 1.0])
            }
            Some(crate::page::Img::Failed) => Some([0.0, 0.0, 1.0]),
            _ => None,
        });
    let v = size.unwrap_or([0.0, 0.0, 0.0]);
    Ok(nums(vm, &v))
}

/// Install the primitives on a fresh object (passed to `dom.js`).
pub(crate) fn install(vm: &mut Vm) -> ObjRef {
    let o = vm.new_object();
    let fns: &[(&str, u32, kelp::NativeFn)] = &[
        ("registerProtos", 10, n_register),
        ("namedGetter", 1, n_named_getter),
        ("windowNamed", 1, n_window_named),
        ("windowNames", 0, n_window_names),
        ("dataAttr", 1, n_data_attr),
        ("dataGet", 2, n_data_get),
        ("dataKeys", 1, n_data_keys),
        ("document", 0, n_document),
        ("type", 1, n_type),
        ("name", 1, n_name),
        ("local", 1, n_local),
        ("ns", 1, n_ns),
        ("prefix", 1, n_prefix),
        ("kind", 1, n_kind),
        ("owner", 1, n_owner),
        ("own", 2, n_own),
        ("doctypeIds", 1, n_doctype_ids),
        ("validName", 2, n_valid_name),
        ("attrNS", 3, n_attr_ns),
        ("setAttrNS", 4, n_set_attr_ns),
        ("xml", 1, n_xml),
        ("parent", 1, n_parent),
        ("first", 1, n_first),
        ("last", 1, n_last),
        ("next", 1, n_next),
        ("prev", 1, n_prev),
        ("kids", 2, n_kids),
        ("text", 1, n_text),
        ("innerText", 1, n_inner_text),
        ("setText", 2, n_set_text),
        ("contains", 2, n_contains),
        ("connected", 1, n_connected),
        ("root", 1, n_root),
        ("order", 2, n_order),
        ("attr", 2, n_attr),
        ("handler", 1, n_handler),
        ("cssSupports", 2, n_css_supports),
        ("parseStyle", 1, n_parse_style),
        ("hide", 3, n_hide),
        ("setAttr", 3, n_set_attr),
        ("removeAttr", 2, n_remove_attr),
        ("attrs", 1, n_attrs),
        ("create", 1, n_create),
        ("createNS", 3, n_create_ns),
        ("createText", 1, n_create_text),
        ("createComment", 1, n_create_comment),
        ("createFragment", 0, n_create_fragment),
        ("createDocument", 1, n_create_document),
        ("parseDocument", 2, n_parse_document),
        ("createDoctype", 3, n_create_doctype),
        ("createPi", 2, n_create_pi),
        ("insert", 4, n_insert),
        ("remove", 1, n_remove),
        ("clone", 3, n_clone),
        ("innerHTML", 1, n_inner_html),
        ("outerHTML", 1, n_outer_html),
        ("setInnerHTML", 2, n_set_inner_html),
        ("templateContent", 1, n_template_content),
        ("fragmentHTML", 2, n_fragment_html),
        ("query", 3, n_query),
        ("matches", 2, n_matches),
        ("closest", 2, n_closest),
        ("byId", 2, n_by_id),
        ("byTag", 2, n_by_tag),
        ("byTagNS", 3, n_by_tag_ns),
        ("equal", 2, n_equal),
        ("attrUri", 2, n_attr_uri),
        ("byClass", 2, n_by_class),
        ("byName", 1, n_by_name),
        ("value", 1, super::forms::n_value),
        ("setValue", 2, super::forms::n_set_value),
        ("checked", 1, super::forms::n_checked),
        ("setChecked", 2, super::forms::n_set_checked),
        ("disabled", 1, super::forms::n_disabled),
        ("optionSelected", 1, super::forms::n_option_selected),
        ("setOptionSelected", 2, super::forms::n_set_option_selected),
        ("selectedOptions", 1, super::forms::n_selected_options),
        ("validity", 1, super::forms::n_validity),
        ("willValidate", 1, super::forms::n_will_validate),
        ("validationMessage", 1, super::forms::n_validation_message),
        ("setCustomValidity", 2, super::forms::n_set_custom_validity),
        ("invalidControls", 1, super::forms::n_invalid_controls),
        ("touchForm", 1, super::forms::n_touch_form),
        ("reportInvalid", 1, super::forms::n_report_invalid),
        ("formAssociate", 1, super::forms::n_form_associate),
        ("setFormValue", 2, super::forms::n_set_form_value),
        (
            "setInternalValidity",
            3,
            super::forms::n_set_internal_validity,
        ),
        ("valueAsNumber", 1, super::forms::n_value_as_number),
        ("fromNumber", 2, super::forms::n_from_number),
        ("stepped", 2, super::forms::n_stepped),
        ("selIndex", 1, super::forms::n_sel_index),
        ("setSelIndex", 2, super::forms::n_set_sel_index),
        ("ceInit", 1, custom::n_init),
        ("ceDefine", 3, custom::n_define),
        ("ceUpgrade", 1, custom::n_upgrade),
        ("ceMark", 2, custom::n_mark),
        ("ceIs", 2, custom::n_is),
        ("ceHold", 1, custom::n_hold),
        ("ceTake", 0, custom::n_take),
        ("watchGeometry", 2, geometry::n_watch),
        ("measure", 2, geometry::n_measure),
        ("boxSize", 1, geometry::n_box_size),
        ("intersect", 4, geometry::n_intersect),
        ("rects", 1, n_rects),
        ("box", 1, n_box),
        ("offset", 1, n_offset),
        ("offsetParent", 1, n_offset_parent),
        ("kid", 2, n_kid),
        ("controls", 2, n_controls),
        ("isRootScroller", 1, n_is_root_scroller),
        ("viewport", 0, n_viewport),
        ("scrollTo", 2, n_scroll_to),
        ("elScroll", 1, n_el_scroll),
        ("elScrollTo", 3, n_el_scroll_to),
        ("hit", 2, n_hit),
        ("computed", 3, n_computed),
        ("title", 0, n_title),
        ("setTitle", 1, n_set_title),
        ("url", 0, n_url),
        ("base", 0, n_base),
        ("resolve", 1, n_resolve),
        ("referrer", 0, n_referrer),
        ("readyState", 0, n_ready_state),
        ("write", 1, n_write),
        ("navigate", 2, n_navigate),
        ("reload", 0, n_reload),
        ("historyGo", 1, n_history_go),
        ("historyLength", 0, n_history_length),
        ("pushState", 2, n_push_state),
        ("focus", 1, n_focus),
        ("active", 0, n_active),
        ("focusable", 1, n_focusable),
        ("dialog", 3, asking::n_dialog),
        ("permission", 1, asking::n_permission),
        ("askPermission", 1, asking::n_ask_permission),
        ("activated", 0, asking::n_activated),
        ("position", 0, asking::n_position),
        ("notify", 2, asking::n_notify),
        ("noDevices", 0, asking::n_no_devices),
        ("secure", 0, asking::n_secure),
        ("filesKey", 1, asking::n_files_key),
        ("files", 1, asking::n_files),
        ("clearFiles", 1, asking::n_clear_files),
        ("close", 0, n_close),
        ("log", 2, n_log),
        ("now", 0, n_now),
        ("resolveModule", 2, super::modules::n_resolve_module),
        ("svgBBox", 1, super::svg_dom::n_svg_bbox),
        ("svgCTM", 2, super::svg_dom::n_svg_ctm),
        ("svgLength", 1, super::svg_dom::n_svg_length),
        ("svgPointAt", 2, super::svg_dom::n_svg_point_at),
        ("observing", 2, n_observing),
        ("takeMutations", 0, n_take_mutations),
        ("storageLength", 1, super::store::n_length),
        ("storageKey", 2, super::store::n_key),
        ("storageKeys", 1, super::store::n_keys),
        ("storageGet", 2, super::store::n_get),
        ("storageSet", 3, super::store::n_set),
        ("storageRemove", 2, super::store::n_remove),
        ("storageClear", 1, super::store::n_clear),
        ("idb", 2, super::idb::n_idb),
        ("fetchStart", 2, super::net::n_fetch_start),
        ("fetchPull", 1, super::net::n_fetch_pull),
        ("fetchCollect", 1, super::net::n_fetch_collect),
        ("blobUrl", 2, super::net::n_blob_url),
        ("blobRevoke", 1, super::net::n_blob_revoke),
        ("randomBytes", 1, super::net::n_random_bytes),
        ("decodeChunk", 5, super::net::n_decode_chunk),
        ("cloneHooks", 2, super::messaging::n_clone_hooks),
        ("structuredClone", 2, super::messaging::n_clone),
        ("portPair", 0, super::messaging::n_port_pair),
        ("portPost", 3, super::messaging::n_port_post),
        ("portStart", 1, super::messaging::n_port_start),
        ("portClose", 1, super::messaging::n_port_close),
        ("broadcastOpen", 1, super::messaging::n_broadcast_open),
        ("broadcastPost", 3, super::messaging::n_broadcast_post),
        ("sameOrigin", 1, n_same_origin),
        ("workerStart", 4, super::worker::n_start),
        ("workerStop", 1, super::worker::n_stop),
        ("workerClose", 0, super::worker::n_close),
        ("workerError", 4, super::worker::n_error),
        ("importScript", 1, super::worker::n_import_script),
        ("socketOpen", 2, super::sockets::n_open),
        ("socketSend", 2, super::sockets::n_send),
        ("socketWritten", 1, super::sockets::n_written),
        ("socketClose", 3, super::sockets::n_close),
        ("fetchCancel", 1, super::net::n_fetch_cancel),
        ("fetchSync", 1, super::net::n_fetch_sync),
        ("formEntries", 2, super::net::n_form_entries),
        ("utf8Encode", 1, super::net::n_utf8_encode),
        ("utf8Decode", 1, super::net::n_utf8_decode),
        ("binaryToBuffer", 1, super::net::n_binary_to_buffer),
        ("binaryToBytes", 1, super::net::n_binary_to_bytes),
        ("bufferToBinary", 1, super::net::n_buffer_to_binary),
        ("decodeText", 2, super::net::n_decode_text),
        ("setTimer", 3, n_set_timer),
        ("clearTimer", 1, n_clear_timer),
        ("raf", 1, n_raf),
        ("awaitFonts", 0, n_await_fonts),
        ("cancelRaf", 1, n_cancel_raf),
        ("want", 2, n_want),
        ("ua", 0, n_ua),
        ("currentScript", 0, n_current_script),
        ("activate", 2, n_activate),
        ("submit", 2, n_submit),
        ("reset", 1, n_reset),
        ("media", 1, n_media),
        ("urlParse", 2, n_url_parse),
        ("cookie", 0, n_cookie),
        ("setCookie", 1, n_set_cookie),
        ("natural", 1, n_natural),
    ];
    for &(name, len, f) in fns {
        vm.method(o, name, len, f);
    }
    super::canvas::install(vm, o);
    super::media::install(vm, o);
    super::motion::install(vm, o);
    super::frames::install(vm, o);
    super::lists::install(vm, o);
    super::ranges::install(vm, o);
    super::shadow::install(vm, o);
    o
}
