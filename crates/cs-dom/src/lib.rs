//! # cs-dom — the document tree
//!
//! Nodes live in a `Vec` and refer to each other by [`NodeId`]; removed
//! nodes stay allocated (they may still be referenced from JavaScript) but
//! are detached. Every mutation bumps [`Document::version`] so the engine
//! knows when to restyle and relayout.

use std::collections::{HashMap, HashSet};

pub mod forms;
mod range;
mod shadow;
pub use forms::{Entry, FormState};
pub use range::{byte_at, utf16_len, LiveIter, LiveRange, Point, Selection};
pub use shadow::{FlatChildren, ShadowIncluding, ShadowInit, ShadowRootInfo};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub u32);

impl NodeId {
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Namespace {
    Html,
    Svg,
    MathMl,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Attr {
    pub name: String,
    pub value: String,
}

#[derive(Clone, Debug)]
pub struct ElementData {
    /// Lower-case local name for HTML; case-preserved for SVG.
    pub name: String,
    pub ns: Namespace,
    pub attrs: Vec<Attr>,
    pub classes: Vec<String>,
}

impl ElementData {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|a| a.name == name)
            .map(|a| a.value.as_str())
    }
    pub fn has_class(&self, c: &str) -> bool {
        self.classes.iter().any(|x| x == c)
    }
    pub fn id(&self) -> Option<&str> {
        self.attr("id")
    }
    pub fn is(&self, name: &str) -> bool {
        self.ns == Namespace::Html && self.name == name
    }
}

#[derive(Clone, Debug)]
pub enum NodeData {
    Document,
    Doctype { name: String },
    Element(ElementData),
    Text(String),
    Comment(String),
    Fragment,
}

#[derive(Clone, Debug)]
pub struct Node {
    pub parent: Option<NodeId>,
    pub first_child: Option<NodeId>,
    pub last_child: Option<NodeId>,
    pub prev_sibling: Option<NodeId>,
    pub next_sibling: Option<NodeId>,
    pub data: NodeData,
}

/// One mutation, as far as styles and layout care.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// An attribute was set or removed. `old` is only kept for `class` and
    /// `id`.
    Attr {
        node: NodeId,
        name: String,
        old: Option<String>,
    },
    /// `child`, which is not text, came to or went from `parent`, where it
    /// was the last element or not.
    Child {
        parent: NodeId,
        child: NodeId,
        last: bool,
    },
    /// Text below `parent` changed; `empties`: between some and none.
    Text { parent: NodeId, empties: bool },
    /// A custom element was upgraded.
    Defined(NodeId),
    /// The element got a shadow root, or its slots were assigned by hand.
    Shadow(NodeId),
}

/// The mutations since the last [`Document::take_changes`].
#[derive(Clone, Debug, Default)]
pub struct Changes {
    pub list: Vec<Change>,
    /// There were more than are kept.
    pub overflow: bool,
}

/// Most mutations kept in [`Changes`]: past it, looking at the whole
/// document is as good.
pub const MAX_CHANGES: usize = 4096;

pub struct Document {
    pub nodes: Vec<Node>,
    /// Incremented on every mutation.
    pub version: u64,
    /// Incremented like `version`, except when only text changed that
    /// neither a selector (but `:empty`) nor a style sheet can see.
    pub structure: u64,
    changes: Changes,
    /// Quirks mode: the page has no doctype, or one from before the
    /// standards.
    pub quirks: bool,
    /// Limited-quirks mode ("almost standards"): only the line height quirk.
    pub limited_quirks: bool,
    /// Whether the parser ran with scripting enabled (the `noscript`
    /// serialization rule depends on it).
    pub scripting: bool,
    /// Form control state that is not reflected in attributes.
    pub values: HashMap<NodeId, String>,
    pub checked: HashMap<NodeId, bool>,
    /// What the user gave `<input type=file>`.
    pub files: HashMap<NodeId, Vec<File>>,
    /// More state of form controls (see [`forms`]).
    pub form: FormState,
    /// `<template>` element -> its contents (a detached fragment: it is
    /// not a child of the template, so the template renders nothing and
    /// selectors and queries of the document never see inside it).
    pub template_contents: HashMap<NodeId, NodeId>,
    shadows: shadow::Shadows,
    /// Custom elements that have been upgraded (see [`Document::is_defined`]).
    defined: HashSet<NodeId>,
    ranges: range::Ranges,
    /// What is selected, by the user or a script.
    pub selection: Option<Selection>,
    /// `document.designMode`: all of it can be edited.
    pub design_mode: bool,
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

/// A file the user gave the page.
#[derive(Clone, Debug, PartialEq)]
pub struct File {
    /// No other file has it.
    pub id: u64,
    pub name: String,
    /// `webkitRelativePath`: where it is in the folder that was chosen.
    pub path: String,
    pub mime: String,
    /// Milliseconds since 1970.
    pub modified: f64,
    pub bytes: std::sync::Arc<[u8]>,
}

pub const ROOT: NodeId = NodeId(0);

/// Most nodes one document may hold (F9). Removed nodes stay allocated
/// (see the README), so this counts every node ever created. A page that
/// goes past it is stopped like one over the memory budget.
pub const MAX_NODES: usize = 1_000_000;

impl Document {
    pub fn new() -> Document {
        Document {
            nodes: vec![Node {
                parent: None,
                first_child: None,
                last_child: None,
                prev_sibling: None,
                next_sibling: None,
                data: NodeData::Document,
            }],
            version: 0,
            structure: 0,
            changes: Changes::default(),
            quirks: false,
            limited_quirks: false,
            scripting: false,
            values: HashMap::new(),
            checked: HashMap::new(),
            files: HashMap::new(),
            form: FormState::default(),
            template_contents: HashMap::new(),
            shadows: Default::default(),
            defined: HashSet::new(),
            ranges: Default::default(),
            selection: None,
            design_mode: false,
        }
    }

    /// The contents fragment of an HTML `<template>` element, if it has one.
    pub fn template_content(&self, id: NodeId) -> Option<NodeId> {
        self.template_contents.get(&id).copied()
    }

    /// The contents fragment of the HTML `<template>` element `id`, made
    /// on first use. `None` for any other node.
    pub fn ensure_template_content(&mut self, id: NodeId) -> Option<NodeId> {
        if !self.is(id, "template") {
            return None;
        }
        if let Some(c) = self.template_content(id) {
            return Some(c);
        }
        let f = self.create_fragment();
        self.template_contents.insert(id, f);
        Some(f)
    }

    /// What `innerHTML` and the serializer walk: a template's contents,
    /// otherwise the children.
    pub fn serial_children(&self, id: NodeId) -> Vec<NodeId> {
        match self.template_content(id) {
            Some(c) => self.children(c).collect(),
            None => self.children(id).collect(),
        }
    }

    /// `:defined`: a built-in element, or a custom element (a name with a
    /// hyphen, or an `is` attribute) that has been upgraded.
    pub fn is_defined(&self, id: NodeId) -> bool {
        self.element(id).is_some_and(|e| {
            e.ns != Namespace::Html
                || !(e.name.contains('-') || e.attr("is").is_some())
                || self.defined.contains(&id)
        })
    }

    /// The custom element `id` was upgraded.
    pub fn set_defined(&mut self, id: NodeId) {
        if self.defined.insert(id) {
            self.changed(Change::Defined(id));
        }
    }

    pub fn root(&self) -> NodeId {
        ROOT
    }

    pub fn node(&self, id: NodeId) -> &Node {
        &self.nodes[id.index()]
    }

    fn alloc(&mut self, data: NodeData) -> NodeId {
        if self.nodes.len() >= MAX_NODES {
            panic!("{} (more than {MAX_NODES} nodes)", cs_mem::OOM);
        }
        cs_mem::check_push(&self.nodes);
        let id = NodeId(self.nodes.len() as u32);
        self.nodes.push(Node {
            parent: None,
            first_child: None,
            last_child: None,
            prev_sibling: None,
            next_sibling: None,
            data,
        });
        id
    }

    pub fn create_element(&mut self, name: &str, ns: Namespace, attrs: Vec<Attr>) -> NodeId {
        let classes = attrs
            .iter()
            .find(|a| a.name == "class")
            .map(|a| a.value.split_ascii_whitespace().map(String::from).collect())
            .unwrap_or_default();
        self.alloc(NodeData::Element(ElementData {
            name: name.to_string(),
            ns,
            attrs,
            classes,
        }))
    }

    pub fn create_text(&mut self, text: &str) -> NodeId {
        self.alloc(NodeData::Text(text.to_string()))
    }

    pub fn create_comment(&mut self, text: &str) -> NodeId {
        self.alloc(NodeData::Comment(text.to_string()))
    }

    pub fn create_fragment(&mut self) -> NodeId {
        self.alloc(NodeData::Fragment)
    }

    pub fn create_doctype(&mut self, name: &str) -> NodeId {
        self.alloc(NodeData::Doctype {
            name: name.to_string(),
        })
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.node(id).parent
    }

    pub fn element(&self, id: NodeId) -> Option<&ElementData> {
        match &self.node(id).data {
            NodeData::Element(e) => Some(e),
            _ => None,
        }
    }

    pub fn element_mut(&mut self, id: NodeId) -> Option<&mut ElementData> {
        match &mut self.nodes[id.index()].data {
            NodeData::Element(e) => Some(e),
            _ => None,
        }
    }

    pub fn is_element(&self, id: NodeId) -> bool {
        matches!(self.node(id).data, NodeData::Element(_))
    }

    /// Is `id` an HTML element named `name`?
    pub fn is(&self, id: NodeId, name: &str) -> bool {
        self.element(id).map(|e| e.is(name)).unwrap_or(false)
    }

    pub fn tag(&self, id: NodeId) -> Option<&str> {
        self.element(id).map(|e| e.name.as_str())
    }

    pub fn attr(&self, id: NodeId, name: &str) -> Option<&str> {
        self.element(id).and_then(|e| e.attr(name))
    }

    pub fn set_attr(&mut self, id: NodeId, name: &str, value: &str) {
        self.attr_changing(id, name);
        if let Some(e) = self.element_mut(id) {
            let old = match e.attrs.iter_mut().find(|a| a.name == name) {
                // (setting `src` again loads an image again)
                Some(a) if a.value == value && matches!(name, "class" | "style") => return,
                Some(a) => Some(std::mem::replace(&mut a.value, value.to_string())),
                None => {
                    e.attrs.push(Attr {
                        name: name.to_string(),
                        value: value.to_string(),
                    });
                    None
                }
            };
            if name == "class" {
                e.classes = value.split_ascii_whitespace().map(String::from).collect();
            }
            self.attr_changed(id, name, old);
        }
    }

    pub fn remove_attr(&mut self, id: NodeId, name: &str) {
        self.attr_changing(id, name);
        if let Some(e) = self.element_mut(id) {
            let old = e.attr(name).map(String::from);
            if old.is_none() {
                return;
            }
            e.attrs.retain(|a| a.name != name);
            if name == "class" {
                e.classes.clear();
            }
            self.attr_changed(id, name, old);
        }
    }

    pub fn text(&self, id: NodeId) -> Option<&str> {
        match &self.node(id).data {
            NodeData::Text(t) => Some(t),
            _ => None,
        }
    }

    pub fn set_text(&mut self, id: NodeId, text: &str) {
        if let NodeData::Text(t) | NodeData::Comment(t) = &mut self.nodes[id.index()].data {
            let empties = t.is_empty() != text.is_empty();
            let old = std::mem::replace(t, text.to_string());
            self.text_changed(self.parent(id), empties);
            if self.ranges.any() {
                self.ranges_replaced(id, 0, utf16_len(&old), utf16_len(text));
            }
        }
    }

    /// The mutations since the last [`take_changes`](Self::take_changes).
    pub fn changes(&self) -> &Changes {
        &self.changes
    }

    /// The mutations since the last call.
    pub fn take_changes(&mut self) -> Changes {
        std::mem::take(&mut self.changes)
    }

    fn log(&mut self, c: Change) {
        let l = &mut self.changes;
        if l.list.len() >= MAX_CHANGES {
            l.overflow = true;
        } else if matches!(c, Change::Child { .. }) || l.list.last() != Some(&c) {
            // (a child that went and came back at once is there twice)
            l.list.push(c);
        }
    }

    fn changed(&mut self, c: Change) {
        self.version += 1;
        self.structure += 1;
        self.log(c);
    }

    fn attr_changed(&mut self, node: NodeId, name: &str, old: Option<String>) {
        self.changed(Change::Attr {
            node,
            name: name.to_string(),
            old: old.filter(|_| matches!(name, "class" | "id")),
        });
    }

    /// Text below `parent` changed; `empties`: between some and none.
    pub(crate) fn text_changed(&mut self, parent: Option<NodeId>, empties: bool) {
        self.version += 1;
        let Some(parent) = parent else { return };
        // the text of a style sheet
        if self.tag(parent) == Some("style") {
            self.structure += 1;
        }
        self.log(Change::Text { parent, empties });
    }

    /// `child` came to or went from `parent`.
    /// `next` was or is behind it.
    fn child_changed(&mut self, parent: NodeId, child: NodeId, next: Option<NodeId>) {
        if self.text(child).is_none() {
            let mut behind = std::iter::successors(next, |&n| self.node(n).next_sibling);
            let last = !behind.any(|n| self.is_element(n));
            return self.changed(Change::Child {
                parent,
                child,
                last,
            });
        }
        // is there anything else to make it non-empty?
        let others = |k: &NodeId| match &self.node(*k).data {
            NodeData::Comment(_) => false,
            NodeData::Text(t) => *k != child && !t.is_empty(),
            _ => true,
        };
        let empties = !self.children(parent).any(|k| others(&k));
        self.text_changed(Some(parent), empties);
    }

    /// Does `:empty` match the element?
    pub fn is_empty(&self, id: NodeId) -> bool {
        self.children(id).all(|k| match &self.node(k).data {
            NodeData::Comment(_) => true,
            NodeData::Text(t) => t.is_empty(),
            _ => false,
        })
    }

    /// Append to an existing text node's data.
    pub fn append_text(&mut self, id: NodeId, text: &str) {
        if let NodeData::Text(t) = &mut self.nodes[id.index()].data {
            if t.len() + text.len() > t.capacity() {
                cs_mem::check_grow((t.len() + text.len()).max(2 * t.capacity()));
            }
            let empties = t.is_empty();
            t.push_str(text);
            self.text_changed(self.parent(id), empties);
        }
    }

    /// Detach `id` from its parent (no-op if detached).
    pub fn detach(&mut self, id: NodeId) {
        let (parent, prev, next) = {
            let n = self.node(id);
            (n.parent, n.prev_sibling, n.next_sibling)
        };
        let Some(p) = parent else { return };
        self.tree_changing(p, id);
        self.ranges_removing(p, id);
        self.iters_removing(id);
        match prev {
            Some(pv) => self.nodes[pv.index()].next_sibling = next,
            None => self.nodes[p.index()].first_child = next,
        }
        match next {
            Some(nx) => self.nodes[nx.index()].prev_sibling = prev,
            None => self.nodes[p.index()].last_child = prev,
        }
        let n = &mut self.nodes[id.index()];
        n.parent = None;
        n.prev_sibling = None;
        n.next_sibling = None;
        self.child_changed(p, id, next);
    }

    /// Insert `child` into `parent` before `reference` (append if None).
    /// Fragments insert their children.
    pub fn insert_before(&mut self, parent: NodeId, child: NodeId, reference: Option<NodeId>) {
        if matches!(self.node(child).data, NodeData::Fragment) {
            let kids: Vec<NodeId> = self.children(child).collect();
            for k in kids {
                self.insert_before(parent, k, reference);
            }
            return;
        }
        // a cycle needs `child` to contain `parent`; a leaf can't (and the
        // ancestor walk would make building deep trees quadratic). A host
        // contains its shadow tree.
        let holds = self.node(child).first_child.is_some() || self.shadow_root(child).is_some();
        if child == parent
            || (holds && self.is_ancestor(child, parent))
            || (holds && self.has_shadows() && self.composed_ancestors(parent).any(|a| a == child))
        {
            return;
        }
        self.detach(child);
        let reference = reference.filter(|r| self.node(*r).parent == Some(parent));
        match reference {
            None => {
                let last = self.node(parent).last_child;
                {
                    let c = &mut self.nodes[child.index()];
                    c.parent = Some(parent);
                    c.prev_sibling = last;
                    c.next_sibling = None;
                }
                match last {
                    Some(l) => self.nodes[l.index()].next_sibling = Some(child),
                    None => self.nodes[parent.index()].first_child = Some(child),
                }
                self.nodes[parent.index()].last_child = Some(child);
            }
            Some(r) => {
                let prev = self.node(r).prev_sibling;
                {
                    let c = &mut self.nodes[child.index()];
                    c.parent = Some(parent);
                    c.prev_sibling = prev;
                    c.next_sibling = Some(r);
                }
                self.nodes[r.index()].prev_sibling = Some(child);
                match prev {
                    Some(p) => self.nodes[p.index()].next_sibling = Some(child),
                    None => self.nodes[parent.index()].first_child = Some(child),
                }
            }
        }
        self.tree_changing(parent, child);
        self.child_changed(parent, child, self.node(child).next_sibling);
        self.ranges_inserted(parent, child);
    }

    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        self.insert_before(parent, child, None);
    }

    /// Is `a` an ancestor of `b`?
    pub fn is_ancestor(&self, a: NodeId, b: NodeId) -> bool {
        let mut cur = self.node(b).parent;
        while let Some(c) = cur {
            if c == a {
                return true;
            }
            cur = self.node(c).parent;
        }
        false
    }

    pub fn children(&self, id: NodeId) -> Children<'_> {
        Children {
            doc: self,
            next: self.node(id).first_child,
        }
    }

    pub fn element_children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.children(id).filter(move |&c| self.is_element(c))
    }

    /// Pre-order traversal of `id`'s subtree (including `id`).
    pub fn descendants(&self, id: NodeId) -> Descendants<'_> {
        Descendants {
            doc: self,
            root: id,
            next: Some(id),
        }
    }

    pub fn ancestors(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let mut cur = self.node(id).parent;
        std::iter::from_fn(move || {
            let c = cur?;
            cur = self.node(c).parent;
            Some(c)
        })
    }

    /// Concatenated text of all descendant text nodes.
    pub fn text_content(&self, id: NodeId) -> String {
        let mut s = String::new();
        for d in self.descendants(id) {
            if let NodeData::Text(t) = &self.node(d).data {
                s.push_str(t);
            }
        }
        s
    }

    /// Replace all children with a single text node.
    pub fn set_text_content(&mut self, id: NodeId, text: &str) {
        let kids: Vec<NodeId> = self.children(id).collect();
        for k in kids {
            self.detach(k);
        }
        if !text.is_empty() {
            let t = self.create_text(text);
            self.append_child(id, t);
        }
    }

    pub fn document_element(&self) -> Option<NodeId> {
        self.element_children(ROOT).next()
    }

    fn find_child(&self, parent: Option<NodeId>, name: &str) -> Option<NodeId> {
        parent.and_then(|p| self.element_children(p).find(|&c| self.is(c, name)))
    }

    pub fn head(&self) -> Option<NodeId> {
        self.find_child(self.document_element(), "head")
    }

    pub fn body(&self) -> Option<NodeId> {
        self.find_child(self.document_element(), "body")
    }

    pub fn get_element_by_id(&self, id: &str) -> Option<NodeId> {
        self.descendants(ROOT)
            .find(|&n| self.element(n).and_then(|e| e.id()) == Some(id))
    }

    pub fn elements_by_tag(&self, root: NodeId, tag: &str) -> Vec<NodeId> {
        self.descendants(root)
            .filter(|&n| n != root && self.is(n, tag))
            .collect()
    }

    pub fn title(&self) -> String {
        let t = self
            .descendants(ROOT)
            .find(|&n| self.is(n, "title"))
            .map(|n| self.text_content(n))
            .unwrap_or_default();
        t.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Index of `id` among its element siblings, plus the count.
    pub fn element_index(&self, id: NodeId) -> (usize, usize) {
        let Some(p) = self.parent(id) else {
            return (0, 1);
        };
        let mut idx = 0;
        let mut n = 0;
        for c in self.element_children(p) {
            if c == id {
                idx = n;
            }
            n += 1;
        }
        (idx, n)
    }

    /// Copy `id` and its subtree (iteratively: trees can be deep).
    pub fn deep_clone(&mut self, id: NodeId) -> NodeId {
        let root = self.alloc(self.node(id).data.clone());
        let mut stack = vec![(id, root)];
        while let Some((src, dst)) = stack.pop() {
            stack.extend(self.clone_shadow(src, dst));
            let kids: Vec<NodeId> = self.children(src).collect();
            for k in kids {
                let c = self.alloc(self.node(k).data.clone());
                self.append_child(dst, c);
                stack.push((k, c));
            }
            if let Some(tc) = self.template_content(src) {
                let f = self.create_fragment();
                self.template_contents.insert(dst, f);
                stack.push((tc, f));
            }
        }
        root
    }

    /// A detached document node (`document.implementation.createHTMLDocument`,
    /// `DOMParser`): its subtree lives in this arena but is never rendered.
    pub fn create_document_node(&mut self) -> NodeId {
        self.alloc(NodeData::Document)
    }

    /// Is `id` in a document of [`create_document_node`](Self::create_document_node)?
    /// Nothing runs or loads there.
    pub fn is_inert(&self, id: NodeId) -> bool {
        let root = self.ancestors(id).last().unwrap_or(id);
        root != ROOT && matches!(self.node(root).data, NodeData::Document)
    }

    /// Copy `id`'s subtree from another document into this one (detached).
    pub fn import(&mut self, src: &Document, id: NodeId) -> NodeId {
        let root = self.alloc(src.node(id).data.clone());
        let mut stack = vec![(id, root)];
        while let Some((s, d)) = stack.pop() {
            if let Some(from) = src.shadow_root(s) {
                let init = src.shadow_info(from).map(|i| i.init).unwrap_or_default();
                if let Some(to) = self.attach_shadow(d, init) {
                    stack.push((from, to));
                }
            }
            for k in src.children(s) {
                let c = self.alloc(src.node(k).data.clone());
                self.append_child(d, c);
                stack.push((k, c));
            }
            if let Some(tc) = src.template_content(s) {
                let f = self.create_fragment();
                self.template_contents.insert(d, f);
                stack.push((tc, f));
            }
        }
        root
    }
}

pub struct Children<'a> {
    doc: &'a Document,
    next: Option<NodeId>,
}

impl Iterator for Children<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        let n = self.next?;
        self.next = self.doc.node(n).next_sibling;
        Some(n)
    }
}

pub struct Descendants<'a> {
    doc: &'a Document,
    root: NodeId,
    next: Option<NodeId>,
}

impl Iterator for Descendants<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        let cur = self.next?;
        let node = self.doc.node(cur);
        self.next = if let Some(c) = node.first_child {
            Some(c)
        } else {
            let mut n = cur;
            loop {
                if n == self.root {
                    break None;
                }
                let nd = self.doc.node(n);
                if let Some(s) = nd.next_sibling {
                    break Some(s);
                }
                match nd.parent {
                    Some(p) => n = p,
                    None => break None,
                }
            }
        };
        Some(cur)
    }
}

#[cfg(test)]
mod tests {

    /// F9: a document holds at most MAX_NODES nodes; past that the page is
    /// stopped (a panic its tab contains), and the document stays whole.
    #[test]
    fn node_cap() {
        let mut d = Document::new();
        while d.nodes.len() < MAX_NODES {
            d.create_comment("");
        }
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| d.create_text("x")));
        let msg = r.expect_err("past the cap").downcast::<String>().unwrap();
        assert!(cs_mem::is_oom(&msg), "{msg}");
        assert_eq!(d.nodes.len(), MAX_NODES);
    }

    use super::*;
    /// Text changes count apart from those that styles depend on.
    #[test]
    fn mutations_are_recorded() {
        let mut d = Document::new();
        let p = d.create_element("p", Namespace::Html, vec![]);
        let style = d.create_element("style", Namespace::Html, vec![]);
        d.append_child(ROOT, p);
        d.append_child(ROOT, style);
        let (a, b) = (d.create_text("a"), d.create_text("b"));
        d.take_changes();
        // whether a step changed the structure, and what it recorded
        let mut step = |f: &dyn Fn(&mut Document)| {
            let was = (d.version, d.structure);
            f(&mut d);
            let mut c = d.take_changes();
            assert_eq!(d.version > was.0, !c.list.is_empty());
            assert!(c.list.len() < 2);
            (d.structure > was.1, c.list.pop())
        };
        let text = |parent, empties| Some(Change::Text { parent, empties });
        let class = |old: Option<&str>| {
            Some(Change::Attr {
                node: p,
                name: "class".into(),
                old: old.map(String::from),
            })
        };
        assert_eq!(step(&|d| d.append_child(p, a)), (false, text(p, true)));
        assert_eq!(step(&|d| d.append_child(p, b)), (false, text(p, false)));
        assert_eq!(step(&|d| d.set_text(a, "c")), (false, text(p, false)));
        assert_eq!(step(&|d| d.append_text(a, "d")), (false, text(p, false)));
        assert_eq!(step(&|d| d.set_text(a, "")), (false, text(p, true)));
        assert_eq!(step(&|d| d.detach(b)), (false, text(p, true)));
        assert_eq!(step(&|d| d.set_attr(p, "class", "x")), (true, class(None)));
        assert_eq!(step(&|d| d.set_attr(p, "class", "x")), (false, None));
        assert_eq!(
            step(&|d| d.remove_attr(p, "class")),
            (true, class(Some("x")))
        );
        assert_eq!(step(&|d| d.remove_attr(p, "class")), (false, None));
        assert_eq!(
            step(&|d| d.append_child(style, b)),
            (true, text(style, true))
        );
        assert_eq!(step(&|d| d.set_text(b, "p{}")), (true, text(style, false)));
        let gone = |child, last| Change::Child {
            parent: ROOT,
            child,
            last,
        };
        assert_eq!(step(&|d| d.detach(p)), (true, Some(gone(p, false))));
        assert_eq!(step(&|d| d.detach(style)), (true, Some(gone(style, true))));
        for i in 0..=MAX_CHANGES {
            d.set_attr(p, "id", &i.to_string());
        }
        assert!(d.take_changes().overflow);
        assert!(d.take_changes().list.is_empty());
    }

    #[test]
    fn tree_ops() {
        let mut d = Document::new();
        let html = d.create_element("html", Namespace::Html, vec![]);
        d.append_child(ROOT, html);
        let body = d.create_element("body", Namespace::Html, vec![]);
        d.append_child(html, body);
        let a = d.create_text("a");
        let b = d.create_element(
            "b",
            Namespace::Html,
            vec![Attr {
                name: "class".into(),
                value: "x y".into(),
            }],
        );
        let c = d.create_text("c");
        d.append_child(body, a);
        d.append_child(body, c);
        d.insert_before(body, b, Some(c));
        let t = d.create_text("B");
        d.append_child(b, t);
        assert_eq!(d.text_content(body), "aBc");
        assert_eq!(d.children(body).count(), 3);
        assert!(d.element(b).unwrap().has_class("y"));
        d.detach(b);
        assert_eq!(d.text_content(body), "ac");
        assert_eq!(d.body(), Some(body));
        d.append_child(body, b);
        assert_eq!(d.text_content(body), "acB");
        // no cycles
        d.append_child(b, body);
        assert_eq!(d.parent(body), Some(html));
        assert_eq!(d.descendants(ROOT).count(), 7);
    }
}
