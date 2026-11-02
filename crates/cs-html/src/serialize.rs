//! HTML serialization (`innerHTML` / `outerHTML`) and a debug tree dump.

use cs_dom::{Document, NodeData, NodeId};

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
            '<' if !attr => out.push_str("&lt;"),
            '>' if !attr => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
}

fn write_node(doc: &Document, id: NodeId, out: &mut String) {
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
            if VOID.contains(&e.name.as_str()) {
                return;
            }
            for c in doc.children(id) {
                write_node(doc, c, out);
            }
            out.push_str("</");
            out.push_str(&e.name);
            out.push('>');
        }
        NodeData::Text(t) => {
            let raw = doc
                .parent(id)
                .and_then(|p| doc.tag(p))
                .map(|t| RAW.contains(&t))
                .unwrap_or(false);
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
        NodeData::Document | NodeData::Fragment => {
            for c in doc.children(id) {
                write_node(doc, c, out);
            }
        }
    }
}

/// `innerHTML`: the serialization of `id`'s children.
pub fn inner_html(doc: &Document, id: NodeId) -> String {
    let mut s = String::new();
    for c in doc.children(id) {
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
                attrs.sort_by(|a, b| a.name.cmp(&b.name));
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
        for c in doc.children(id) {
            rec(doc, c, depth + 1, out);
        }
    }
    let mut s = String::new();
    rec(doc, root, 0, &mut s);
    s
}
