//! Shadow trees. A shadow root is a fragment with no parent, tied to its
//! host element; so the ordinary tree walks ([`Document::descendants`],
//! [`Document::ancestors`]) stay inside one tree. Rendering follows the
//! *flat tree* instead ([`Document::flat_children`]), where a host shows
//! its shadow tree and each `<slot>` in it shows the host's children that
//! are assigned to it.
//!
//! All of it costs one check in a document without shadow roots.

use std::collections::HashMap;
use std::sync::OnceLock;

use crate::{Change, Children, Document, Namespace, NodeData, NodeId};

/// What `attachShadow` (or a `<template shadowrootmode>`) asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShadowInit {
    pub open: bool,
    pub delegates_focus: bool,
    /// `slotAssignment: "manual"`: only [`Document::assign_slot`] assigns.
    pub manual: bool,
    pub clonable: bool,
    pub serializable: bool,
    /// Made by the parser; `attachShadow` may take it over once.
    pub declarative: bool,
}

#[derive(Clone, Debug)]
pub struct ShadowRootInfo {
    pub host: NodeId,
    pub init: ShadowInit,
}

/// Who is assigned where in one host's shadow tree.
#[derive(Clone, Debug, Default)]
struct Assignment {
    /// The shadow tree's slots, in tree order.
    slots: Vec<NodeId>,
    nodes: HashMap<NodeId, Vec<NodeId>>,
    slot_of: HashMap<NodeId, NodeId>,
}

#[derive(Default)]
pub(crate) struct Shadows {
    roots: HashMap<NodeId, ShadowRootInfo>,
    hosts: HashMap<NodeId, NodeId>,
    /// Per host, computed when first asked for after a change.
    assigned: HashMap<NodeId, OnceLock<Assignment>>,
    /// `slot.assign()`, for manual slot assignment.
    manual: HashMap<NodeId, Vec<NodeId>>,
    /// Hosts whose assignment may have changed since
    /// [`Document::take_slot_changes`], with what it was then.
    before: HashMap<NodeId, Vec<(NodeId, Vec<NodeId>)>>,
}

impl Shadows {
    pub(crate) fn is_empty(&self) -> bool {
        self.hosts.is_empty()
    }
}

/// The children of a node in the flat tree.
pub enum FlatChildren<'a> {
    Tree(Children<'a>),
    Assigned(std::slice::Iter<'a, NodeId>),
}

impl Iterator for FlatChildren<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        match self {
            FlatChildren::Tree(c) => c.next(),
            FlatChildren::Assigned(a) => a.next().copied(),
        }
    }
}

/// Pre-order traversal that visits a host's shadow tree (the root
/// included) before the host's children.
pub struct ShadowIncluding<'a> {
    doc: &'a Document,
    stack: Vec<NodeId>,
}

impl Iterator for ShadowIncluding<'_> {
    type Item = NodeId;
    fn next(&mut self) -> Option<NodeId> {
        let n = self.stack.pop()?;
        let first = self.stack.len();
        self.stack.extend(self.doc.shadow_root(n));
        self.stack.extend(self.doc.children(n));
        self.stack[first..].reverse();
        Some(n)
    }
}

impl Document {
    pub fn has_shadows(&self) -> bool {
        !self.shadows.is_empty()
    }

    /// Give the element `host` a shadow root. `None`: it has one, or is no
    /// element. Which elements may have one is up to the caller.
    pub fn attach_shadow(&mut self, host: NodeId, init: ShadowInit) -> Option<NodeId> {
        if !self.is_element(host) || self.shadows.hosts.contains_key(&host) {
            return None;
        }
        let root = self.create_fragment();
        self.shadows.hosts.insert(host, root);
        self.shadows
            .roots
            .insert(root, ShadowRootInfo { host, init });
        self.shadows.assigned.insert(host, OnceLock::new());
        self.changed(Change::Shadow(host));
        Some(root)
    }

    /// May `attachShadow` and `<template shadowrootmode>` give `id` a
    /// shadow root? Custom elements and a few HTML elements.
    pub fn may_host_shadow(&self, id: NodeId) -> bool {
        const RESERVED: [&str; 8] = [
            "annotation-xml",
            "color-profile",
            "font-face",
            "font-face-src",
            "font-face-uri",
            "font-face-format",
            "font-face-name",
            "missing-glyph",
        ];
        const BUILT_IN: [&str; 18] = [
            "article",
            "aside",
            "blockquote",
            "body",
            "div",
            "footer",
            "h1",
            "h2",
            "h3",
            "h4",
            "h5",
            "h6",
            "header",
            "main",
            "nav",
            "p",
            "section",
            "span",
        ];
        self.element(id).is_some_and(|e| {
            let name = e.name.as_str();
            e.ns == Namespace::Html
                && (BUILT_IN.contains(&name)
                    || (name.contains('-')
                        && name.starts_with(|c: char| c.is_ascii_lowercase())
                        && !RESERVED.contains(&name)))
        })
    }

    /// The shadow root of `host`, open or closed.
    pub fn shadow_root(&self, host: NodeId) -> Option<NodeId> {
        if self.shadows.is_empty() {
            return None;
        }
        self.shadows.hosts.get(&host).copied()
    }

    /// The host, if `root` is a shadow root.
    pub fn shadow_host(&self, root: NodeId) -> Option<NodeId> {
        self.shadow_info(root).map(|i| i.host)
    }

    pub fn shadow_info(&self, root: NodeId) -> Option<&ShadowRootInfo> {
        if self.shadows.is_empty() {
            return None;
        }
        self.shadows.roots.get(&root)
    }

    /// `attachShadow` took over a declarative root: it is an ordinary one.
    pub fn take_over_declarative(&mut self, root: NodeId) {
        if let Some(i) = self.shadows.roots.get_mut(&root) {
            i.init.declarative = false;
        }
    }

    /// All shadow roots, in no particular order.
    pub fn shadow_roots(&self) -> impl Iterator<Item = (NodeId, &ShadowRootInfo)> {
        self.shadows.roots.iter().map(|(&r, i)| (r, i))
    }

    /// The top of `n`'s own tree: a document, a shadow root, or a node
    /// that is not in either.
    pub fn tree_root(&self, n: NodeId) -> NodeId {
        self.ancestors(n).last().unwrap_or(n)
    }

    /// The shadow root `n` is in (also when `n` is that root).
    pub fn containing_shadow_root(&self, n: NodeId) -> Option<NodeId> {
        if self.shadows.is_empty() {
            return None;
        }
        Some(self.tree_root(n)).filter(|r| self.shadows.roots.contains_key(r))
    }

    /// The parent, or for a shadow root its host.
    pub fn composed_parent(&self, n: NodeId) -> Option<NodeId> {
        self.parent(n).or_else(|| self.shadow_host(n))
    }

    pub fn composed_ancestors(&self, n: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors(self.composed_parent(n), |&p| self.composed_parent(p))
    }

    pub fn shadow_including_descendants(&self, n: NodeId) -> ShadowIncluding<'_> {
        ShadowIncluding {
            doc: self,
            stack: vec![n],
        }
    }

    fn is_slot(&self, n: NodeId) -> bool {
        self.element(n)
            .is_some_and(|e| e.ns == Namespace::Html && e.name == "slot")
    }

    fn assignment(&self, host: NodeId) -> Option<&Assignment> {
        let cell = self.shadows.assigned.get(&host)?;
        Some(cell.get_or_init(|| self.assign_slots(host)))
    }

    fn assign_slots(&self, host: NodeId) -> Assignment {
        let mut a = Assignment::default();
        let Some(&root) = self.shadows.hosts.get(&host) else {
            return a;
        };
        a.slots = self
            .descendants(root)
            .filter(|&n| self.is_slot(n))
            .collect();
        if a.slots.is_empty() {
            return a;
        }
        let slottable =
            |n: NodeId| matches!(self.node(n).data, NodeData::Element(_) | NodeData::Text(_));
        if self.shadows.roots[&root].init.manual {
            for &slot in &a.slots {
                for &n in self.shadows.manual.get(&slot).into_iter().flatten() {
                    if self.parent(n) == Some(host) && !a.slot_of.contains_key(&n) {
                        a.slot_of.insert(n, slot);
                        a.nodes.entry(slot).or_default().push(n);
                    }
                }
            }
            return a;
        }
        let mut named: HashMap<&str, NodeId> = HashMap::new();
        for &slot in &a.slots {
            named
                .entry(self.attr(slot, "name").unwrap_or(""))
                .or_insert(slot);
        }
        for n in self.children(host).filter(|&n| slottable(n)) {
            if let Some(&slot) = named.get(self.attr(n, "slot").unwrap_or("")) {
                a.slot_of.insert(n, slot);
                a.nodes.entry(slot).or_default().push(n);
            }
        }
        a
    }

    /// The slot `n` is assigned to (`assignedSlot`, closed trees too).
    pub fn assigned_slot(&self, n: NodeId) -> Option<NodeId> {
        if self.shadows.is_empty() {
            return None;
        }
        self.assignment(self.parent(n)?)?.slot_of.get(&n).copied()
    }

    /// The nodes assigned to `slot`; empty when it shows its own children.
    pub fn assigned_nodes(&self, slot: NodeId) -> &[NodeId] {
        if self.shadows.is_empty() || !self.is_slot(slot) {
            return &[];
        }
        self.containing_shadow_root(slot)
            .and_then(|r| self.assignment(self.shadows.roots[&r].host))
            .and_then(|a| a.nodes.get(&slot))
            .map_or(&[], Vec::as_slice)
    }

    /// The slots in `host`'s shadow tree, in tree order.
    pub fn slots_of(&self, host: NodeId) -> &[NodeId] {
        self.assignment(host).map_or(&[], |a| &a.slots)
    }

    /// `slot.assign(...)`.
    pub fn assign_slot(&mut self, slot: NodeId, nodes: Vec<NodeId>) {
        if !self.is_slot(slot) {
            return;
        }
        for (&s, list) in self.shadows.manual.iter_mut() {
            if s != slot {
                list.retain(|n| !nodes.contains(n));
            }
        }
        let root = self.containing_shadow_root(slot);
        if let Some(host) = root.and_then(|r| self.shadow_host(r)) {
            self.slots_changing(host);
            self.shadows.manual.insert(slot, nodes);
            self.changed(Change::Shadow(host));
        } else {
            self.shadows.manual.insert(slot, nodes);
        }
    }

    /// Forget who is assigned where below `host`, remembering it for
    /// [`Self::take_slot_changes`].
    fn slots_changing(&mut self, host: NodeId) {
        let Some(cell) = self.shadows.assigned.get_mut(&host) else {
            return;
        };
        let old = cell.take();
        self.shadows.before.entry(host).or_insert_with(|| {
            let old = old.unwrap_or_default();
            old.nodes.into_iter().collect()
        });
    }

    /// `child` came to or is about to leave `parent`.
    pub(crate) fn tree_changing(&mut self, parent: NodeId, child: NodeId) {
        if self.shadows.is_empty() {
            return;
        }
        if self.shadows.hosts.contains_key(&parent) {
            self.slots_changing(parent);
        }
        if let Some(root) = self.containing_shadow_root(parent) {
            let host = self.shadows.roots[&root].host;
            self.slots_changing(host);
            // slots that come or go change who goes where
            if self.descendants(child).any(|n| self.is_slot(n)) {
                self.log(Change::Shadow(host));
            }
        }
    }

    /// The attribute `name` of `n` is about to change.
    pub(crate) fn attr_changing(&mut self, n: NodeId, name: &str) {
        if self.shadows.is_empty() {
            return;
        }
        let host = match name {
            "slot" => self.parent(n),
            "name" if self.is_slot(n) => self
                .containing_shadow_root(n)
                .and_then(|r| self.shadow_host(r)),
            _ => return,
        };
        if let Some(host) = host {
            self.slots_changing(host);
        }
    }

    /// Is there anything for [`Self::take_slot_changes`] to look at?
    pub fn slots_may_have_changed(&self) -> bool {
        !self.shadows.before.is_empty()
    }

    pub fn has_slot_changes(&self) -> bool {
        !self.shadows.before.is_empty()
    }

    /// The slots whose assigned nodes are not what they were at the last
    /// call: the ones that get a `slotchange` event.
    pub fn take_slot_changes(&mut self) -> Vec<NodeId> {
        let before = std::mem::take(&mut self.shadows.before);
        let mut out = Vec::new();
        for (host, old) in before {
            let old: HashMap<NodeId, Vec<NodeId>> = old.into_iter().collect();
            let now = self.assignment(host);
            for &slot in now.map_or(&[][..], |a| &a.slots) {
                let new = now.and_then(|a| a.nodes.get(&slot));
                if old.get(&slot) != new {
                    out.push(slot);
                }
            }
        }
        // tree order within one host, hosts by age
        out.sort_unstable();
        out
    }

    /// The children of `n` as rendered.
    pub fn flat_children(&self, n: NodeId) -> FlatChildren<'_> {
        if !self.shadows.is_empty() {
            if let Some(&root) = self.shadows.hosts.get(&n) {
                return FlatChildren::Tree(self.children(root));
            }
            let assigned = self.assigned_nodes(n);
            if !assigned.is_empty() {
                return FlatChildren::Assigned(assigned.iter());
            }
        }
        FlatChildren::Tree(self.children(n))
    }

    pub fn flat_element_children(&self, n: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.flat_children(n).filter(move |&c| self.is_element(c))
    }

    /// The parent of `n` as rendered. `None` also for a node that is not
    /// rendered for want of a slot (or as the unused fallback of one).
    pub fn flat_parent(&self, n: NodeId) -> Option<NodeId> {
        let p = self.parent(n);
        if self.shadows.is_empty() {
            return p;
        }
        let Some(p) = p else {
            return self.shadow_host(n);
        };
        if self.shadows.hosts.contains_key(&p) {
            self.assigned_slot(n)
        } else if let Some(host) = self.shadow_host(p) {
            Some(host)
        } else if !self.assigned_nodes(p).is_empty() {
            None
        } else {
            Some(p)
        }
    }

    pub fn flat_ancestors(&self, n: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors(self.flat_parent(n), |&p| self.flat_parent(p))
    }

    /// Pre-order traversal of what is rendered at and below `n`.
    pub fn flat_descendants(&self, n: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let mut stack = vec![n];
        std::iter::from_fn(move || {
            let n = stack.pop()?;
            let first = stack.len();
            stack.extend(self.flat_children(n));
            stack[first..].reverse();
            Some(n)
        })
    }

    /// Where an event at `n` goes next: the slot it is assigned to, its
    /// parent, or for a shadow root the host.
    pub fn event_parent(&self, n: NodeId) -> Option<NodeId> {
        self.assigned_slot(n).or_else(|| self.composed_parent(n))
    }

    /// Give `to` a copy of `from`'s shadow tree, if there is one.
    pub(crate) fn clone_shadow(&mut self, from: NodeId, to: NodeId) -> Option<(NodeId, NodeId)> {
        let root = self.shadow_root(from)?;
        let init = self.shadows.roots[&root].init;
        if !init.clonable {
            return None;
        }
        Some((root, self.attach_shadow(to, init)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Attr, ROOT};

    fn el(d: &mut Document, parent: NodeId, name: &str, attr: Option<(&str, &str)>) -> NodeId {
        let attrs = attr
            .map(|(name, value)| Attr {
                name: name.into(),
                value: value.into(),
            })
            .into_iter()
            .collect();
        let e = d.create_element(name, Namespace::Html, attrs);
        d.append_child(parent, e);
        e
    }

    #[test]
    fn slots_and_the_flat_tree() {
        let mut d = Document::new();
        let host = el(&mut d, ROOT, "div", None);
        let title = el(&mut d, host, "h1", Some(("slot", "title")));
        let text = d.create_text("body");
        d.append_child(host, text);
        let lost = el(&mut d, host, "p", Some(("slot", "nowhere")));
        assert_eq!(d.flat_children(host).count(), 3);
        let root = d.attach_shadow(host, ShadowInit::default()).unwrap();
        assert!(d.attach_shadow(host, ShadowInit::default()).is_none());
        assert_eq!(d.flat_children(host).count(), 0);
        let named = el(&mut d, root, "slot", Some(("name", "title")));
        let wrap = el(&mut d, root, "div", None);
        let default = el(&mut d, wrap, "slot", None);
        let fallback = el(&mut d, default, "span", None);

        assert_eq!(d.assigned_nodes(named), [title]);
        assert_eq!(d.assigned_nodes(default), [text]);
        assert_eq!(d.assigned_slot(lost), None);
        assert_eq!(d.flat_parent(title), Some(named));
        assert_eq!(d.flat_parent(lost), None);
        assert_eq!(d.flat_parent(fallback), None);
        assert_eq!(d.flat_parent(named), Some(host));
        assert_eq!(d.event_parent(named), Some(root));
        assert_eq!(d.event_parent(root), Some(host));
        assert!(d.is_connected(fallback));
        assert!(!d.descendants(ROOT).any(|n| n == wrap));
        assert!(d.shadow_including_descendants(ROOT).any(|n| n == wrap));
        assert_eq!(d.flat_descendants(host).count(), 6);
        assert_eq!(d.take_slot_changes(), [named, default]);

        // the fallback shows once nothing is assigned
        d.detach(text);
        assert_eq!(d.flat_children(default).collect::<Vec<_>>(), [fallback]);
        assert_eq!(d.flat_parent(fallback), Some(default));
        assert_eq!(d.take_slot_changes(), [default]);
        d.set_attr(lost, "slot", "");
        assert_eq!(d.assigned_nodes(default), [lost]);
        d.set_attr(named, "name", "other");
        assert_eq!(d.assigned_slot(title), None);
        d.take_slot_changes();
        d.set_attr(wrap, "class", "x");
        assert!(d.take_slot_changes().is_empty());
        // a host can't go into its own shadow tree
        d.append_child(wrap, host);
        assert_eq!(d.parent(host), Some(ROOT));
    }
}
