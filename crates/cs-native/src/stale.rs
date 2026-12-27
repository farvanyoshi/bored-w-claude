//! Which elements have to be laid out again after a change (the input of
//! [`cs_layout::relayout`]).

use std::collections::HashSet;
use std::sync::Arc;

use cs_css::style::Display;
use cs_css::{ComputedStyle, StyleMap};
use cs_dom::{Change, Changes, Document, Namespace, NodeId};

/// What `changes` mean to the layout, besides the styles they change: adds
/// to `stale` the elements to lay out again. `known`: it has the elements
/// with boxes that came or went. False if everything is to be laid out.
pub(crate) fn add_changes(
    doc: &Document,
    styles: &StyleMap,
    changes: &Changes,
    known: bool,
    stale: &mut HashSet<NodeId>,
) -> bool {
    if changes.overflow {
        return false;
    }
    let shown = |n: NodeId| styles.get(n).is_some_and(|s| s.display != Display::None);
    // layout looks at these elements' content itself, boxes or not
    let special = |n: NodeId| {
        doc.element(n).is_some_and(|e| {
            e.ns != Namespace::Html
                || matches!(
                    e.name.as_str(),
                    "select"
                        | "optgroup"
                        | "option"
                        | "datalist"
                        | "textarea"
                        | "picture"
                        | "source"
                )
        })
    };
    // what a host's children look like is up to the slots they are in
    let slots_of = |p: NodeId, stale: &mut HashSet<NodeId>| {
        stale.extend(doc.slots_of(p));
    };
    for c in &changes.list {
        let (n, seen) = match c {
            Change::Child { parent, child, .. } => {
                slots_of(*parent, stale);
                let parent = doc.shadow_host(*parent).unwrap_or(*parent);
                (parent, special(parent) || !known || stale.contains(child))
            }
            Change::Text { parent, .. } => {
                slots_of(*parent, stale);
                let parent = doc.shadow_host(*parent).unwrap_or(*parent);
                (parent, shown(parent) || special(parent))
            }
            Change::Shadow(host) => (*host, true),
            Change::Defined(_) => continue,
            Change::Attr { node, name, .. } => {
                if name == "slot" {
                    if let Some(host) = doc.parent(*node) {
                        slots_of(host, stale);
                    }
                }
                let inert = matches!(name.as_str(), "class" | "style" | "id" | "role" | "title")
                    || name.starts_with("data-")
                    || name.starts_with("aria-")
                    // (the control itself is laid out again by who changed it)
                    || name == cs_dom::forms::STATE;
                (*node, special(*node) || (!inert && shown(*node)))
            }
        };
        if seen {
            stale.insert(n);
        }
    }
    // an <svg> may use what is in another one
    let in_svg = |n: &NodeId| doc.element(*n).is_some_and(|e| e.ns == Namespace::Svg);
    if stale.iter().any(in_svg) {
        let all = (0..doc.nodes.len()).map(|i| NodeId(i as u32));
        stale.extend(all.filter(|&n| doc.is(n, "svg")));
    }
    true
}

/// The elements whose styles are not the same in both.
pub(crate) fn differing(a: &StyleMap, b: &StyleMap) -> HashSet<NodeId> {
    let same = |a: Option<&Arc<ComputedStyle>>, b: Option<&Arc<ComputedStyle>>| match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
        (a, b) => a.is_none() && b.is_none(),
    };
    let shown = |m: &StyleMap, n| m.get(n).is_some_and(|s| s.display != Display::None);
    let mut out = HashSet::new();
    for i in 0..a.styles.len().max(b.styles.len()) {
        let n = NodeId(i as u32);
        if !same(a.get(n), b.get(n)) && (shown(a, n) || shown(b, n)) {
            out.insert(n);
        }
    }
    let maps = [
        (&a.before, &b.before),
        (&a.after, &b.after),
        (&a.svg_hidden, &b.svg_hidden),
    ];
    for (a, b) in maps {
        out.extend(
            a.keys()
                .chain(b.keys())
                .filter(|n| !same(a.get(n), b.get(n))),
        );
    }
    out
}
