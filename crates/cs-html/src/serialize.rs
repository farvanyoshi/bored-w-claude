//! HTML serialization (`innerHTML` / `outerHTML`) and a debug tree dump.

use cs_dom::{Document, Namespace, NodeData, NodeId};
use cs_mem::LeanSort;

const VOID: &[&str] = &[
    "area", "base", "basefont", "bgsound", "br", "col", "embed", "frame", "hr", "img", "input",
    "keygen", "link", "meta", "param", "source", "track", "wbr",
];
const RAW: &[&str] = &[
    "style",
    "script",
    "xmp",
    "iframe",
    "noembed",
    "noframes",
    "plaintext",
];

fn escape(s: &str, attr: bool, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '\u{A0}' => out.push_str("&nbsp;"),
            '"' if attr => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
}

/// Serialize `id` (iteratively: script-built trees can be arbitrarily deep).
fn write_node(doc: &Document, id: NodeId, out: &mut String) {
    enum Step {
        Open(NodeId),
        Close(NodeId),
    }
    let mut stack = vec![Step::Open(id)];
    while let Some(step) = stack.pop() {
        let id = match step {
            Step::Close(id) => {
                if let Some(e) = doc.element(id) {
                    out.push_str("</");
                    out.push_str(&e.name);
                    out.push('>');
                }
                continue;
            }
            Step::Open(id) => id,
        };
        let push_children = |stack: &mut Vec<Step>| {
            let kids = doc.serial_children(id);
            stack.extend(kids.into_iter().rev().map(Step::Open));
        };
        match &doc.node(id).data {
            NodeData::Element(e) => {
                out.push('<');
                out.push_str(&e.name);
                for a in &e.attrs {
                    out.push(' ');
                    out.push_str(&a.name);
                    out.push_str("=\"");
                    escape(&a.value, true, out);
                    out.push('"');
                }
                out.push('>');
                if e.ns == Namespace::Html && VOID.contains(&e.name.as_str()) {
                    continue;
                }
                stack.push(Step::Close(id));
                push_children(&mut stack);
            }
            NodeData::Text(t) => {
                // noscript text is raw only when scripting is enabled
                let raw = doc.parent(id).is_some_and(|p| {
                    doc.element(p).is_some_and(|e| {
                        e.ns == Namespace::Html
                            && (RAW.contains(&e.name.as_str())
                                || e.name == "noscript" && doc.scripting && !doc.is_inert(p))
                    })
                });
                if raw {
                    out.push_str(t);
                } else {
                    escape(t, false, out);
                }
            }
            NodeData::Comment(c) => {
                out.push_str("<!--");
                out.push_str(c);
                out.push_str("-->");
            }
            NodeData::Doctype { name } => {
                out.push_str("<!DOCTYPE ");
                out.push_str(name);
                out.push('>');
            }
            NodeData::Document | NodeData::Fragment => push_children(&mut stack),
        }
    }
}

/// `innerHTML`: the serialization of `id`'s children.
pub fn inner_html(doc: &Document, id: NodeId) -> String {
    let mut s = String::new();
    for c in doc.serial_children(id) {
        write_node(doc, c, &mut s);
    }
    s
}

/// `outerHTML`: the serialization of `id` itself.
pub fn outer_html(doc: &Document, id: NodeId) -> String {
    let mut s = String::new();
    write_node(doc, id, &mut s);
    s
}

/// An html5lib-style indented dump of the tree, for tests and debugging.
pub fn dump(doc: &Document, root: NodeId) -> String {
    fn rec(doc: &Document, id: NodeId, depth: usize, out: &mut String) {
        let pad = "  ".repeat(depth);
        match &doc.node(id).data {
            NodeData::Element(e) => {
                out.push_str(&format!("| {pad}<{}>\n", e.name));
                let mut attrs = e.attrs.clone();
                attrs.lean_sort_by(|a, b| a.name.cmp(&b.name));
                for a in attrs {
                    out.push_str(&format!("| {pad}  {}=\"{}\"\n", a.name, a.value));
                }
            }
            NodeData::Text(t) => out.push_str(&format!("| {pad}\"{t}\"\n")),
            NodeData::Comment(c) => out.push_str(&format!("| {pad}<!-- {c} -->\n")),
            NodeData::Doctype { name } => out.push_str(&format!("| {pad}<!DOCTYPE {name}>\n")),
            NodeData::Document | NodeData::Fragment => {
                for c in doc.children(id) {
                    rec(doc, c, depth, out);
                }
                return;
            }
        }
        for c in doc.serial_children(id) {
            rec(doc, c, depth + 1, out);
        }
    }
    let mut s = String::new();
    rec(doc, root, 0, &mut s);
    s
}
