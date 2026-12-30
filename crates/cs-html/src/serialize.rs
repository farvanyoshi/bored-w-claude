//! HTML serialization (`innerHTML` / `outerHTML`), the XML one of
//! `XMLSerializer` and XML documents, and a debug tree dump.

use cs_dom::{Document, ElementData, Namespace, NodeData, NodeId, XML, XMLNS};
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

fn escape(s: &str, attr: bool, xml: bool, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '\t' if xml && attr => out.push_str("&#9;"),
            '\n' if xml && attr => out.push_str("&#xA;"),
            '\r' if xml => out.push_str("&#xD;"),
            '\u{A0}' if !xml => out.push_str("&nbsp;"),
            '"' if attr => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
}

/// What is written with each name in XML: the namespaces declared so far.
#[derive(Default)]
struct Declared(Vec<(String, Option<String>)>);

impl Declared {
    fn uri(&self, prefix: &str) -> Option<&str> {
        match prefix {
            "xml" => Some(XML),
            "xmlns" => Some(XMLNS),
            _ => self.0.iter().rfind(|d| d.0 == prefix)?.1.as_deref(),
        }
    }

    /// Declare `prefix` in the open tag if it isn't what it has to be.
    fn declare(&mut self, prefix: &str, uri: Option<&str>, out: &mut String) {
        if self.uri(prefix) == uri || (uri.is_none() && !prefix.is_empty()) {
            return;
        }
        self.0.push((prefix.to_string(), uri.map(str::to_string)));
        out.push_str(" xmlns");
        if !prefix.is_empty() {
            out.push(':');
            out.push_str(prefix);
        }
        out.push_str("=\"");
        escape(uri.unwrap_or(""), true, true, out);
        out.push('"');
    }

    /// The namespaces for the open tag of `e` itself.
    fn open(&mut self, e: &ElementData, out: &mut String) {
        for a in &e.attrs {
            let prefix = match a.name.split_once(':') {
                Some(("xmlns", p)) => p,
                None if a.name == "xmlns" => "",
                _ => continue,
            };
            let uri = Some(a.value.clone()).filter(|u| !u.is_empty());
            self.0.push((prefix.to_string(), uri));
        }
        if !e.attrs.iter().any(|a| a.name == "xmlns") || e.prefix().is_some() {
            self.declare(e.prefix().unwrap_or(""), e.uri(), out);
        }
    }
}

/// Serialize `id` (iteratively: script-built trees can be arbitrarily deep).
fn write_node(doc: &Document, id: NodeId, xml: bool, out: &mut String) {
    enum Step {
        Open(NodeId),
        /// (and how many namespaces were declared before it)
        Close(NodeId, usize),
    }
    let mut names = Declared::default();
    let mut stack = vec![Step::Open(id)];
    while let Some(step) = stack.pop() {
        let id = match step {
            Step::Close(id, declared) => {
                names.0.truncate(declared);
                if let Some(e) = doc.element(id) {
                    out.push_str("</");
                    out.push_str(&e.qualified());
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
                out.push_str(&e.qualified());
                let declared = names.0.len();
                if xml {
                    names.open(e, out);
                }
                for a in &e.attrs {
                    if let (true, Some((p, _))) = (xml, a.name.split_once(':')) {
                        names.declare(p, e.attr_uri(&a.name), out);
                    }
                    out.push(' ');
                    out.push_str(&a.name);
                    out.push_str("=\"");
                    escape(&a.value, true, xml, out);
                    out.push('"');
                }
                let html = e.ns == Namespace::Html;
                let void = html && VOID.contains(&e.name.as_str());
                if xml && (void || !html) && doc.serial_children(id).is_empty() {
                    out.push_str(if html { " />" } else { "/>" });
                    names.0.truncate(declared);
                    continue;
                }
                out.push('>');
                if void && !xml {
                    continue;
                }
                stack.push(Step::Close(id, declared));
                push_children(&mut stack);
            }
            NodeData::Text(t) => {
                // noscript text is raw only when scripting is enabled
                let raw = !xml
                    && doc.parent(id).is_some_and(|p| {
                        doc.element(p).is_some_and(|e| {
                            e.ns == Namespace::Html
                                && (RAW.contains(&e.name.as_str())
                                    || e.name == "noscript" && doc.scripting && !doc.is_inert(p))
                        })
                    });
                if raw {
                    out.push_str(t);
                } else {
                    escape(t, false, xml, out);
                }
            }
            NodeData::Comment(c) => {
                out.push_str("<!--");
                out.push_str(c);
                out.push_str("-->");
            }
            NodeData::Pi { target, data } => {
                out.push_str("<?");
                out.push_str(target);
                out.push(' ');
                out.push_str(data);
                out.push_str("?>");
            }
            NodeData::Doctype {
                name,
                public,
                system,
            } => {
                out.push_str("<!DOCTYPE ");
                out.push_str(name);
                if xml && !public.is_empty() {
                    out.push_str(&format!(" PUBLIC \"{public}\""));
                } else if xml && !system.is_empty() {
                    out.push_str(" SYSTEM");
                }
                if xml && !system.is_empty() {
                    out.push_str(&format!(" \"{system}\""));
                }
                out.push('>');
            }
            NodeData::Document | NodeData::Fragment => push_children(&mut stack),
        }
    }
}

/// `innerHTML`: the serialization of `id`'s children.
pub fn inner_html(doc: &Document, id: NodeId) -> String {
    let mut s = String::new();
    let xml = doc.in_xml(id);
    for c in doc.serial_children(id) {
        write_node(doc, c, xml, &mut s);
    }
    s
}

/// `outerHTML`: the serialization of `id` itself.
pub fn outer_html(doc: &Document, id: NodeId) -> String {
    let mut s = String::new();
    write_node(doc, id, doc.in_xml(id), &mut s);
    s
}

/// `XMLSerializer`.
pub fn xml(doc: &Document, id: NodeId) -> String {
    let mut s = String::new();
    write_node(doc, id, true, &mut s);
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
            NodeData::Pi { target, data } => out.push_str(&format!("| {pad}<?{target} {data}>\n")),
            NodeData::Doctype { name, .. } => out.push_str(&format!("| {pad}<!DOCTYPE {name}>\n")),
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
