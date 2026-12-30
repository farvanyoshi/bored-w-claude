//! A small XML parser for XHTML pages, SVG documents (an SVG file used as an
//! image) and `DOMParser`.
//!
//! It reads elements, attributes (quoted with `"` or `'`), text, CDATA
//! sections and character and entity references (the HTML named
//! references, a superset of XML's five), comments and the doctype's name
//! (entities declared in its internal subset are not expanded, so entity
//! expansion attacks do nothing), and skips the XML declaration.
//!
//! For `DOMParser` ([`parse_strict`]) names get the namespaces declared for
//! them, processing instructions are kept, and a document that isn't
//! well-formed says so in a `parsererror` element. Pages and pictures are
//! not always well-formed, so for them the parser is lenient: it skips
//! processing instructions, and elements go in the SVG namespace (in XHTML
//! pages: the HTML one), except where a default namespace declaration says
//! otherwise (`foreignObject` content). A `svg:` prefix is dropped; other
//! prefixed names (`xlink:href`) are kept as written.
//!
//! In both a mismatched end tag closes up to the matching open element (or
//! is ignored), and on a syntax error the parser stops, keeping what it has
//! built.
//! Nesting past [`MAX_DEPTH`] puts deeper elements at that depth, and at
//! most [`MAX_NODES`] nodes are created.

use cs_dom::{Attr, Document, Namespace, NodeId, ROOT, XHTML, XML, XMLNS};

use crate::tokenizer::decode_entities;

/// Open elements kept, at most.
pub const MAX_DEPTH: usize = 256;
/// Nodes one document may get.
pub const MAX_NODES: usize = 200_000;
/// Prefixes declared at once, at most.
const MAX_DECLARED: usize = 256;
/// Attributes kept per element.
const MAX_ATTRS: usize = 256;

struct P<'a> {
    s: &'a str,
    b: &'a [u8],
    i: usize,
}

impl P<'_> {
    fn starts(&self, t: &str) -> bool {
        self.b[self.i..].starts_with(t.as_bytes())
    }

    /// Move past the next `t`; false (at the end) when there is none.
    fn skip_past(&mut self, t: &str) -> bool {
        match self.s[self.i..].find(t) {
            Some(k) => {
                self.i += k + t.len();
                true
            }
            None => {
                self.i = self.b.len();
                false
            }
        }
    }

    fn ws(&mut self) {
        while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn name(&mut self) -> &str {
        let start = self.i;
        while self.i < self.b.len() {
            let c = self.b[self.i];
            if c.is_ascii_whitespace() || matches!(c, b'/' | b'>' | b'=' | b'<' | b'"' | b'\'') {
                break;
            }
            self.i += 1;
        }
        &self.s[start..self.i]
    }

    /// Skip a doctype, internal subset included.
    fn doctype(&mut self) {
        let mut depth = 0i32;
        while self.i < self.b.len() {
            match self.b[self.i] {
                b'[' => depth += 1,
                b']' => depth -= 1,
                b'>' if depth <= 0 => {
                    self.i += 1;
                    return;
                }
                q @ (b'"' | b'\'') => {
                    self.i += 1;
                    while self.i < self.b.len() && self.b[self.i] != q {
                        self.i += 1;
                    }
                }
                _ => {}
            }
            self.i += 1;
        }
        self.i = self.b.len();
    }
}

/// The local name an element gets, and its namespace.
fn element_name(raw: &str, parent_ns: Namespace, attrs: &[Attr]) -> (String, Namespace) {
    let ns = match attrs.iter().find(|a| a.name == "xmlns") {
        Some(a) if a.value == XHTML => Namespace::Html,
        Some(_) => Namespace::Svg,
        None => parent_ns,
    };
    let name = raw.strip_prefix("svg:").unwrap_or(raw);
    match ns {
        Namespace::Html => (name.to_ascii_lowercase(), ns),
        _ => (name.to_string(), ns),
    }
}

/// Parse the XML document `src` into a new document.
pub fn parse(src: &str) -> Document {
    let mut doc = Document::new();
    let mut p = Parser::new(src, Namespace::Svg);
    while p.run(&mut doc).is_some() {}
    doc
}

/// Parse `src` for a script.
pub fn parse_strict(src: &str) -> Document {
    let mut doc = Document::new();
    let mut p = Parser::new(src, Namespace::Other);
    p.strict = true;
    while p.run(&mut doc).is_some() {}
    let root = doc.document_element();
    if p.bad || root.is_none() {
        let e = doc.create_element("parsererror", Namespace::Html, vec![]);
        let t = doc.create_text("The document is not well-formed XML.");
        doc.append_child(e, t);
        let at = root.unwrap_or(ROOT);
        let first = doc.node(at).first_child;
        doc.insert_before(at, e, first.filter(|_| root.is_some()));
    }
    doc
}

/// The parser, which stops after each script so that it can run.
pub(crate) struct Parser {
    src: String,
    at: usize,
    /// The open elements and their namespaces.
    open: Vec<(NodeId, Namespace)>,
    nodes: usize,
    strict: bool,
    /// It isn't well-formed.
    bad: bool,
    /// The prefixes (empty: none) declared by the open element of an index,
    /// and their namespaces.
    declared: Vec<(usize, String, String)>,
}

impl Parser {
    /// `ns` is what elements get that no `xmlns` speaks for.
    pub fn new(src: &str, ns: Namespace) -> Parser {
        Parser {
            src: src.to_string(),
            // a byte order mark
            at: if src.starts_with('\u{feff}') { 3 } else { 0 },
            open: vec![(ROOT, ns)],
            nodes: 0,
            strict: false,
            bad: false,
            declared: Vec::new(),
        }
    }

    fn uri_of(&self, prefix: &str) -> Option<&str> {
        match prefix {
            "xml" => Some(XML),
            "xmlns" => Some(XMLNS),
            _ => {
                let d = self.declared.iter().rfind(|d| d.1 == prefix)?;
                Some(d.2.as_str()).filter(|u| !u.is_empty())
            }
        }
    }

    /// The element `raw`, about to be opened, with what is declared for its
    /// names.
    fn named(&mut self, doc: &mut Document, raw: &str, attrs: Vec<Attr>) -> NodeId {
        let at = self.open.len();
        for a in &attrs {
            let prefix = match a.name.split_once(':') {
                Some(("xmlns", p)) => p,
                None if a.name == "xmlns" => "",
                _ => continue,
            };
            if self.declared.len() == MAX_DECLARED {
                self.bad = true;
                break;
            }
            self.declared
                .push((at, prefix.to_string(), a.value.clone()));
        }
        let mut uris = Vec::new();
        for a in &attrs {
            let prefix = match a.name.split_once(':') {
                Some((p, _)) => p,
                None if a.name == "xmlns" => "xmlns",
                None => continue,
            };
            match self.uri_of(prefix) {
                Some(u) => uris.push((a.name.clone(), u.to_string())),
                None => self.bad = true,
            }
        }
        let (prefix, name) = match raw.split_once(':') {
            Some((p, n)) => (Some(p), n),
            None => (None, raw),
        };
        let uri = self.uri_of(prefix.unwrap_or("")).map(str::to_string);
        self.bad |= prefix.is_some() && uri.is_none();
        doc.create_element_ns(uri.as_deref(), prefix, name, attrs, uris)
    }

    /// Close the open elements from the index `k` on.
    fn close(&mut self, k: usize) {
        self.open.truncate(k);
        while self.declared.last().is_some_and(|d| d.0 >= k) {
            self.declared.pop();
        }
    }

    /// What is not parsed yet.
    pub fn rest(&self) -> &str {
        &self.src[self.at..]
    }

    /// Parse up to the end of the next XHTML script, or (None) of the input.
    pub fn run(&mut self, doc: &mut Document) -> Option<NodeId> {
        let src = std::mem::take(&mut self.src);
        let mut p = P {
            s: &src,
            b: src.as_bytes(),
            i: self.at,
        };
        let script = self.step(&mut p, doc);
        self.at = p.i;
        self.src = src;
        script
    }

    /// (what is inside a template does not run)
    fn is_script(&self, doc: &Document, n: NodeId) -> bool {
        doc.is(n, "script") && !self.open.iter().any(|&(o, _)| doc.is(o, "template"))
    }

    fn step(&mut self, p: &mut P, doc: &mut Document) -> Option<NodeId> {
        while p.i < p.b.len() && self.nodes < MAX_NODES {
            if self.nodes & 0xFFF == 0xFFF {
                cs_mem::check(); // the memory budget (F9)
            }
            let parent = self.open.last().map(|o| o.0).unwrap_or(ROOT);
            // what is inside a template goes to its contents
            let parent = doc.ensure_template_content(parent).unwrap_or(parent);
            if p.b[p.i] != b'<' {
                let start = p.i;
                while p.i < p.b.len() && p.b[p.i] != b'<' {
                    p.i += 1;
                }
                // text outside the root element is not content
                if parent != ROOT {
                    let t = decode_entities(&p.s[start..p.i], false);
                    append_text(doc, parent, &t);
                    self.nodes += 1;
                } else if !p.s[start..p.i].trim_ascii().is_empty() {
                    self.bad = true;
                }
                continue;
            }
            if p.starts("<!--") {
                p.i += 4;
                let start = p.i;
                let end = if p.skip_past("-->") { p.i - 3 } else { p.i };
                let c = doc.create_comment(&p.s[start..end]);
                doc.append_child(parent, c);
                self.nodes += 1;
            } else if p.starts("<![CDATA[") {
                p.i += 9;
                let start = p.i;
                let end = match p.s[start..].find("]]>") {
                    Some(k) => start + k,
                    None => p.b.len(),
                };
                if parent != ROOT {
                    append_text(doc, parent, &p.s[start..end]);
                    self.nodes += 1;
                }
                p.i = (end + 3).min(p.b.len());
            } else if p.starts("<?") {
                p.i += 2;
                let target = p.name().trim_end_matches('?').to_string();
                p.ws();
                let start = p.i;
                let end = if p.skip_past("?>") { p.i - 2 } else { p.i };
                if self.strict && !target.eq_ignore_ascii_case("xml") {
                    let pi = doc.create_pi(&target, &p.s[start..end]);
                    doc.append_child(parent, pi);
                    self.nodes += 1;
                }
            } else if p.starts("<!") {
                p.i += 2;
                p.name(); // `DOCTYPE`
                p.ws();
                let name = p.name().to_string();
                let start = p.i;
                p.doctype();
                if parent == ROOT && doc.document_element().is_none() {
                    let ids = p.s[start..p.i].trim_end_matches('>');
                    let (public, system) = crate::doctype::ids(ids).unwrap_or_default();
                    let d = doc.create_doctype(&name, public.unwrap_or(""), system.unwrap_or(""));
                    doc.append_child(ROOT, d);
                }
            } else if p.starts("</") {
                p.i += 2;
                let name = p.name().to_string();
                self.bad |= !p.skip_past(">");
                let name = match self.strict {
                    true => &name,
                    false => name.strip_prefix("svg:").unwrap_or(&name),
                };
                // close up to the matching open element; ignore a stray end tag
                let same = |n| {
                    doc.element(n).is_some_and(|e| match self.strict {
                        true => e.qualified() == name,
                        false => e.name.eq_ignore_ascii_case(name),
                    })
                };
                self.bad |= !self.open.last().is_some_and(|&(n, _)| same(n));
                if let Some(k) = self.open.iter().rposition(|&(n, _)| n != ROOT && same(n)) {
                    let closed = self.open[k].0;
                    self.close(k);
                    if self.is_script(doc, closed) {
                        return Some(closed);
                    }
                }
            } else {
                p.i += 1;
                let raw = p.name().to_string();
                if raw.is_empty() {
                    break; // `<` that starts nothing: a syntax error
                }
                let mut attrs: Vec<Attr> = Vec::new();
                let mut self_closing = false;
                loop {
                    p.ws();
                    if p.i >= p.b.len() {
                        break;
                    }
                    match p.b[p.i] {
                        b'>' => {
                            p.i += 1;
                            break;
                        }
                        b'/' => {
                            self_closing = true;
                            p.i += 1;
                        }
                        _ => {
                            let an = p.name().to_string();
                            if an.is_empty() {
                                // junk: skip one byte
                                p.i += 1;
                                continue;
                            }
                            p.ws();
                            let mut value = String::new();
                            if p.b.get(p.i) == Some(&b'=') {
                                p.i += 1;
                                p.ws();
                                match p.b.get(p.i) {
                                    Some(&q @ (b'"' | b'\'')) => {
                                        p.i += 1;
                                        let start = p.i;
                                        while p.i < p.b.len() && p.b[p.i] != q {
                                            p.i += 1;
                                        }
                                        value = decode_entities(&p.s[start..p.i], true);
                                        p.i = (p.i + 1).min(p.b.len());
                                    }
                                    _ => {
                                        self.bad = true;
                                        // unquoted (not XML, but seen)
                                        let v = p.name().to_string();
                                        value = decode_entities(&v, true);
                                    }
                                }
                            } else {
                                self.bad = true;
                            }
                            // attribute value whitespace is normalized
                            let value = value.replace(['\n', '\r', '\t'], " ");
                            if attrs.len() < MAX_ATTRS && !attrs.iter().any(|a| a.name == an) {
                                attrs.push(Attr { name: an, value });
                            }
                        }
                    }
                }
                let parent_ns = self.open.last().map(|o| o.1).unwrap_or(Namespace::Svg);
                let (el, ns) = if self.strict {
                    // only one element can be the root
                    self.bad |= parent == ROOT && doc.document_element().is_some();
                    (self.named(doc, &raw, attrs), parent_ns)
                } else {
                    let (name, ns) = element_name(&raw, parent_ns, &attrs);
                    (doc.create_element(&name, ns, attrs), ns)
                };
                doc.append_child(parent, el);
                self.nodes += 1;
                if self_closing {
                    if self.is_script(doc, el) {
                        return Some(el);
                    }
                } else if self.open.len() < MAX_DEPTH {
                    self.open.push((el, ns));
                    continue;
                }
                self.close(self.open.len());
            }
        }
        // the end, a syntax error or too many nodes
        self.bad |= p.i < p.b.len() || self.open.len() > 1;
        p.i = p.b.len();
        None
    }
}

/// Append text to `parent`, merging with a text node it ends with.
fn append_text(doc: &mut Document, parent: NodeId, t: &str) {
    if t.is_empty() {
        return;
    }
    if let Some(last) = doc.node(parent).last_child {
        if doc.text(last).is_some() {
            doc.append_text(last, t);
            return;
        }
    }
    let n = doc.create_text(t);
    doc.append_child(parent, n);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dump(doc: &Document, n: NodeId, out: &mut String) {
        for c in doc.children(n) {
            if let Some(e) = doc.element(c) {
                out.push('<');
                out.push_str(&e.name);
                if e.ns == Namespace::Html {
                    out.push_str("(html)");
                }
                for a in &e.attrs {
                    out.push_str(&format!(" {}={:?}", a.name, a.value));
                }
                out.push('>');
                dump(doc, c, out);
                out.push_str("</>");
            } else if let Some(t) = doc.text(c) {
                out.push_str(t);
            }
        }
    }

    fn p(s: &str) -> String {
        let doc = parse(s);
        let mut out = String::new();
        dump(&doc, ROOT, &mut out);
        out
    }

    #[test]
    fn elements_attributes_and_text() {
        assert_eq!(
            p("<?xml version='1.0'?>\n<!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"x.dtd\">\n\
               <svg xmlns='http://www.w3.org/2000/svg' viewBox=\"0 0 10 10\"><!-- c -->\
               <rect width='5' height=\"5\"/><text>a &amp; b &#65;&#x42;</text></svg>"),
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\">\
             <rect width=\"5\" height=\"5\"></><text>a & b AB</></>"
        );
    }

    #[test]
    fn case_prefixes_and_namespaces() {
        assert_eq!(
            p("<svg:svg xmlns:svg='http://www.w3.org/2000/svg'><svg:linearGradient \
               xlink:href='#a' gradientUnits='userSpaceOnUse'/>\
               <foreignObject><div xmlns='http://www.w3.org/1999/xhtml'><B>x</B></div></foreignObject></svg:svg>"),
            "<svg xmlns:svg=\"http://www.w3.org/2000/svg\"><linearGradient xlink:href=\"#a\" \
             gradientUnits=\"userSpaceOnUse\"></><foreignObject><div(html) \
             xmlns=\"http://www.w3.org/1999/xhtml\"><b(html)>x</></></></>"
        );
    }

    #[test]
    fn cdata_doctype_subsets_and_entities_not_expanded() {
        assert_eq!(
            p(
                "<!DOCTYPE svg [<!ENTITY a \"aaaa\"> <!ENTITY b \"&a;&a;\">]>\
               <svg><style><![CDATA[rect { fill: red } a > b]]></style><text>&b;</text></svg>"
            ),
            "<svg><style>rect { fill: red } a > b</><text>&b;</></>"
        );
    }

    #[test]
    fn xhtml_stops_after_each_script() {
        let mut doc = Document::new();
        let mut p = Parser::new(
            "<!DOCTYPE html><html xmlns='http://www.w3.org/1999/xhtml'><script>a &lt; b</script>\
             <template><p/><script/></template><script src='x'/><p>end</p></html>",
            Namespace::Html,
        );
        let first = p.run(&mut doc).expect("the first script");
        assert_eq!(doc.text_content(first), "a < b");
        assert!(p.rest().starts_with("<template>"));
        let second = p.run(&mut doc).expect("the second script");
        assert_eq!(doc.attr(second, "src"), Some("x"));
        assert_eq!(p.run(&mut doc), None);
        assert!(p.rest().is_empty());
        let mut out = String::new();
        dump(&doc, ROOT, &mut out);
        assert!(
            out.ends_with("<template(html)></><script(html) src=\"x\"></><p(html)>end</></>"),
            "{out}"
        );
        let first = doc.node(ROOT).first_child.unwrap();
        assert!(
            matches!(&doc.node(first).data, cs_dom::NodeData::Doctype { name, .. } if name == "html")
        );
    }

    #[test]
    fn lenient_recovery() {
        // a stray end tag is ignored; a mismatched one closes up to its
        // element; an unclosed document keeps what it has
        assert_eq!(
            p("<svg></g><g><rect></g><circle/>"),
            "<svg><g><rect></></><circle></></>"
        );
        // a lone `<` stops parsing
        assert_eq!(p("<svg><rect/>< x"), "<svg><rect></></>");
        // newlines in attribute values become spaces
        assert_eq!(p("<svg d='M0\n0'/>"), "<svg d=\"M0 0\"></>");
    }

    #[test]
    fn strict_documents() {
        let s = "<?xml version='1.0'?><?é ü?><!DOCTYPE a:é PUBLIC 'p' 's' [<!ENTITY x 'y'>]>\
                 <a:é xmlns:a='urn:a' xmlns='urn:d' a:b='1' c='2'><d xmlns=''/><a:e/><!-- é -->\
                 <![CDATA[<é>]]></a:é>";
        let doc = parse_strict(s);
        let root = doc.document_element().unwrap();
        let e = doc.element(root).unwrap();
        assert_eq!((e.uri(), e.prefix()), (Some("urn:a"), Some("a")));
        assert_eq!((e.attr_uri("a:b"), e.attr_uri("c")), (Some("urn:a"), None));
        let kids: Vec<_> = doc.element_children(root).collect();
        assert_eq!(doc.element(kids[0]).unwrap().uri(), None);
        assert_eq!(doc.element(kids[1]).unwrap().uri(), Some("urn:a"));
        assert_eq!(doc.text_content(root), "<é>");
        // a document that ends anywhere else isn't well-formed
        let bad = |s: &str| {
            let d = parse_strict(s);
            let all: Vec<_> = d.descendants(ROOT).collect();
            all.iter().any(|&n| d.is(n, "parsererror"))
        };
        assert!(!bad(s));
        for (i, _) in s.char_indices() {
            assert!(bad(&s[..i]), "{}", &s[..i]);
        }
    }

    #[test]
    fn deep_nesting_is_bounded() {
        let s = "<g>".repeat(100_000);
        let doc = parse(&format!("<svg>{s}"));
        let mut depth = 0;
        let mut n = ROOT;
        while let Some(c) = doc.element_children(n).next() {
            depth += 1;
            n = c;
        }
        assert!(depth <= MAX_DEPTH, "{depth}");
        assert!(doc.nodes.len() <= MAX_NODES + 1);
    }
}
