//! HTML tree construction (WHATWG §13.2.6, simplified): insertion modes
//! for head/body/table/select, element scopes, implied end tags, foster
//! parenting and reconstruction of active formatting elements. It never
//! fails: any input produces a tree.

use cs_dom::{Attr, Document, Namespace, NodeId, ShadowInit, ROOT};

use crate::doctype;
use crate::tokenizer::{RawKind, Token, Tokenizer};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Initial,
    BeforeHtml,
    BeforeHead,
    InHead,
    AfterHead,
    InBody,
    InTable,
    InCaption,
    InColumnGroup,
    InTableBody,
    InRow,
    InCell,
    InSelect,
    InTemplate,
    AfterBody,
}

/// What the parser stopped for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// A `<script>` element was completed; run it, then call `run` again.
    Script(NodeId),
    Done,
}

/// Deepest element nesting the parser builds (Chromium uses 512 too).
pub const MAX_TREE_DEPTH: usize = 512;

const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr", "keygen", "basefont", "bgsound", "frame",
];
const FORMATTING: &[&str] = &[
    "a", "b", "big", "code", "em", "font", "i", "nobr", "s", "small", "strike", "strong", "tt", "u",
];
const SPECIAL: &[&str] = &[
    "address",
    "applet",
    "area",
    "article",
    "aside",
    "base",
    "basefont",
    "bgsound",
    "blockquote",
    "body",
    "br",
    "button",
    "caption",
    "center",
    "col",
    "colgroup",
    "dd",
    "details",
    "dir",
    "div",
    "dl",
    "dt",
    "embed",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "frame",
    "frameset",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hgroup",
    "hr",
    "html",
    "iframe",
    "img",
    "input",
    "keygen",
    "li",
    "link",
    "listing",
    "main",
    "marquee",
    "menu",
    "meta",
    "nav",
    "noembed",
    "noframes",
    "noscript",
    "object",
    "ol",
    "p",
    "param",
    "plaintext",
    "pre",
    "script",
    "search",
    "section",
    "select",
    "source",
    "style",
    "summary",
    "table",
    "tbody",
    "td",
    "template",
    "textarea",
    "tfoot",
    "th",
    "thead",
    "title",
    "tr",
    "track",
    "ul",
    "wbr",
    "xmp",
];
const CLOSES_P: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "center",
    "details",
    "dialog",
    "dir",
    "div",
    "dl",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "header",
    "hgroup",
    "main",
    "menu",
    "nav",
    "ol",
    "p",
    "search",
    "section",
    "summary",
    "ul",
];
const IMPLIED_END: &[&str] = &[
    "dd", "dt", "li", "optgroup", "option", "p", "rb", "rp", "rt", "rtc",
];
const HEADINGS: &[&str] = &["h1", "h2", "h3", "h4", "h5", "h6"];

/// Restore the camel-case of SVG/MathML attributes that the HTML
/// tokenizer lower-cased (WHATWG "adjust SVG attributes").
fn adjust_foreign_attr(name: &str) -> &str {
    const TABLE: &[&str] = &[
        "attributeName",
        "attributeType",
        "baseFrequency",
        "baseProfile",
        "calcMode",
        "clipPathUnits",
        "diffuseConstant",
        "edgeMode",
        "filterUnits",
        "glyphRef",
        "gradientTransform",
        "gradientUnits",
        "kernelMatrix",
        "kernelUnitLength",
        "keyPoints",
        "keySplines",
        "keyTimes",
        "lengthAdjust",
        "limitingConeAngle",
        "markerHeight",
        "markerUnits",
        "markerWidth",
        "maskContentUnits",
        "maskUnits",
        "numOctaves",
        "pathLength",
        "patternContentUnits",
        "patternTransform",
        "patternUnits",
        "pointsAtX",
        "pointsAtY",
        "pointsAtZ",
        "preserveAlpha",
        "preserveAspectRatio",
        "primitiveUnits",
        "refX",
        "refY",
        "repeatCount",
        "repeatDur",
        "requiredExtensions",
        "requiredFeatures",
        "specularConstant",
        "specularExponent",
        "spreadMethod",
        "startOffset",
        "stdDeviation",
        "stitchTiles",
        "surfaceScale",
        "systemLanguage",
        "tableValues",
        "targetX",
        "targetY",
        "textLength",
        "viewBox",
        "viewTarget",
        "xChannelSelector",
        "yChannelSelector",
        "zoomAndPan",
        "definitionURL",
    ];
    TABLE
        .iter()
        .find(|t| t.eq_ignore_ascii_case(name))
        .copied()
        .unwrap_or(name)
}

fn is_ws_text(s: &str) -> bool {
    s.chars()
        .all(|c| matches!(c, ' ' | '\t' | '\n' | '\x0C' | '\r'))
}

/// Entry in the list of active formatting elements (None = marker).
type FmtEntry = Option<(NodeId, String, Vec<Attr>)>;

pub struct Parser {
    pub tokenizer: Tokenizer,
    mode: Mode,
    original_mode: Mode,
    open: Vec<NodeId>,
    /// The stack of template insertion modes.
    tmpl_modes: Vec<Mode>,
    formatting: Vec<FmtEntry>,
    head: Option<NodeId>,
    form: Option<NodeId>,
    pending_script: Option<NodeId>,
    reprocess: Option<Token>,
    pub scripting: bool,
    /// XHTML or `srcdoc`: never in quirks mode, whatever the doctype.
    pub standards: bool,
    /// An XHTML page: this parser reads it instead.
    xml: Option<crate::xml::Parser>,
    done: bool,
    /// Fragment parsing context element.
    context: Option<NodeId>,
    foster: bool,
    /// Inside a raw-text element (script/style/title/textarea...).
    mode_raw: bool,
    /// `head` was pushed back onto the stack for a head element seen
    /// after `</head>`; remove it once that element is closed.
    head_pushed: bool,
    /// Where the next `document.write` goes while a script runs (after
    /// the previous write, so several writes keep their order).
    write_point: Option<usize>,
    /// `<template shadowrootmode>` makes a shadow root (documents do,
    /// `innerHTML` and `DOMParser` don't).
    pub declarative_shadows: bool,
    /// Those templates and the roots their content goes to.
    shadow_templates: Vec<(NodeId, NodeId)>,
}

impl Parser {
    pub fn new(html: &str, scripting: bool) -> Parser {
        Parser {
            tokenizer: Tokenizer::new(html),
            mode: Mode::Initial,
            original_mode: Mode::InBody,
            open: Vec::new(),
            tmpl_modes: Vec::new(),
            formatting: Vec::new(),
            head: None,
            form: None,
            pending_script: None,
            reprocess: None,
            scripting,
            standards: false,
            xml: None,
            done: false,
            context: None,
            foster: false,
            mode_raw: false,
            head_pushed: false,
            write_point: None,
            declarative_shadows: true,
            shadow_templates: Vec::new(),
        }
    }

    /// A parser for a page served as XHTML.
    pub fn xhtml(src: &str, scripting: bool) -> Parser {
        Parser {
            xml: Some(crate::xml::Parser::new(src, Namespace::Html)),
            ..Parser::new("", scripting)
        }
    }

    /// Parse until a script completes or the input ends.
    pub fn run(&mut self, doc: &mut Document) -> Step {
        self.write_point = None;
        doc.scripting = self.scripting;
        if let Some(xml) = &mut self.xml {
            doc.set_kind(ROOT, "application/xhtml+xml");
            if let Some(s) = xml.run(doc) {
                return Step::Script(s);
            }
            self.done = true;
        }
        if self.done {
            return Step::Done;
        }
        let mut n = 0u32;
        loop {
            // the memory budget (F9), every few thousand tokens
            n = n.wrapping_add(1);
            crate::stats::token();
            if n & 0xFFF == 0 {
                cs_mem::check();
            }
            let tok = match self.reprocess.take() {
                Some(t) => t,
                None => self.tokenizer.next_token(),
            };
            if tok == Token::Eof && self.open.iter().any(|&n| doc.is(n, "template")) {
                // end of input inside a template: close it as `</template>` does
                self.mode_raw = false;
                self.pop_until(doc, &["template"]);
                self.clear_formatting_to_marker();
                self.tmpl_modes.pop();
                self.reset_mode(doc);
                self.reprocess = Some(Token::Eof);
                continue;
            }
            if tok == Token::Eof {
                // end of input before the body: the document still gets
                // its html, head and body elements, as if `<body>` came
                // here (the "anything else" steps of the modes before
                // the body)
                let before_body = matches!(
                    self.mode,
                    Mode::Initial
                        | Mode::BeforeHtml
                        | Mode::BeforeHead
                        | Mode::InHead
                        | Mode::AfterHead
                );
                if self.context.is_none() && before_body && !self.mode_raw && doc.body().is_none() {
                    self.process(
                        doc,
                        Token::StartTag {
                            name: "body".into(),
                            attrs: Vec::new(),
                            self_closing: false,
                        },
                    );
                    // each mode before the body hands the tag on to the next
                    while let Some(t) = self.reprocess.take() {
                        self.process(doc, t);
                    }
                }
                self.done = true;
                return Step::Done;
            }
            self.process(doc, tok);
            // the tokenizer reads names and CDATA the foreign way exactly
            // while the current node is foreign (a plain end tag can pop
            // an svg or math element without passing the foreign branch)
            self.sync_foreign(doc);
            if let Some(s) = self.pending_script.take() {
                return Step::Script(s);
            }
        }
    }

    pub fn is_done(&self) -> bool {
        self.done
    }

    /// Was input dropped at [`crate::tokenizer::MAX_INPUT`]?
    pub fn input_clipped(&self) -> bool {
        self.tokenizer.clipped
    }

    /// The start tags of the next `<script>`s and `<link>`s, `most` of them,
    /// as far as they can be told before the scripts before them ran.
    pub fn ahead(&self, most: usize) -> Vec<(String, Vec<Attr>)> {
        let rest = match &self.xml {
            Some(x) => x.rest(),
            None => self.tokenizer.rest(),
        };
        crate::ahead::scan(rest, most)
    }

    /// `document.write`: insert markup at the current position (after
    /// earlier writes of the same script).
    pub fn write(&mut self, s: &str) {
        if self.xml.is_some() {
            return; // not for XML
        }
        let at = self
            .write_point
            .unwrap_or_else(|| self.tokenizer.position());
        self.write_point = Some(self.tokenizer.insert_at(at, s));
        self.done = false;
    }

    // ------------------------------------------------------------ helpers

    fn current(&self) -> NodeId {
        *self.open.last().unwrap_or(&ROOT)
    }

    fn cur_is(&self, doc: &Document, name: &str) -> bool {
        self.open.last().map(|&n| doc.is(n, name)).unwrap_or(false)
    }

    /// Is the current node a template (or the root of a fragment parsed
    /// for one)? Table parts go straight into it.
    fn at_template_root(&self, doc: &Document) -> bool {
        self.cur_is(doc, "template")
            || (self.open.len() == 1 && self.context.is_some_and(|c| doc.is(c, "template")))
    }

    /// Is the current node one of these table parts, or the root of a
    /// fragment parsed for one (`tbody.innerHTML = '<tr>…'`)?
    fn in_part(&self, doc: &Document, names: &[&str]) -> bool {
        self.cur_in(doc, names)
            || (self.open.len() == 1
                && self
                    .context
                    .is_some_and(|c| names.iter().any(|n| doc.is(c, n))))
    }

    fn cur_in(&self, doc: &Document, names: &[&str]) -> bool {
        self.open
            .last()
            .and_then(|&n| doc.tag(n))
            .map(|t| names.contains(&t))
            .unwrap_or(false)
    }

    fn insertion_parent(&self, doc: &Document) -> (NodeId, Option<NodeId>) {
        self.insertion_parent_in(doc, self.current())
    }

    /// The appropriate place for inserting a node with `cur` as the target
    /// (foster parenting applies when `cur` is a table part).
    fn insertion_parent_in(&self, doc: &Document, cur: NodeId) -> (NodeId, Option<NodeId>) {
        if self.foster
            && doc
                .tag(cur)
                .map(|t| matches!(t, "table" | "tbody" | "tfoot" | "thead" | "tr"))
                .unwrap_or(false)
        {
            // insert before the last table in the stack
            if let Some(&table) = self.open.iter().rev().find(|&&n| doc.is(n, "table")) {
                if let Some(p) = doc.parent(table) {
                    return (p, Some(table));
                }
                let idx = self.open.iter().position(|&n| n == table).unwrap_or(1);
                return (self.open[idx.saturating_sub(1)], None);
            }
        }
        // the contents of a template are not its children
        let shadow = self.shadow_templates.iter().find(|t| t.0 == cur);
        if let Some(c) = shadow.map(|t| t.1).or_else(|| doc.template_content(cur)) {
            return (c, None);
        }
        (cur, None)
    }

    fn insert_text(&mut self, doc: &mut Document, s: &str) {
        if s.is_empty() {
            return;
        }
        let (parent, before) = self.insertion_parent(doc);
        if parent == ROOT {
            return;
        }
        // merge with a preceding text node
        let prev = match before {
            Some(b) => doc.node(b).prev_sibling,
            None => doc.node(parent).last_child,
        };
        if let Some(p) = prev {
            if doc.text(p).is_some() {
                doc.append_text(p, s);
                return;
            }
        }
        let t = doc.create_text(s);
        doc.insert_before(parent, t, before);
    }

    fn insert_element(
        &mut self,
        doc: &mut Document,
        name: &str,
        attrs: Vec<Attr>,
        ns: Namespace,
    ) -> NodeId {
        let el = doc.create_element(name, ns, attrs);
        if ns == Namespace::Html && name == "template" {
            doc.ensure_template_content(el);
        }
        let (mut parent, mut before) = self.insertion_parent(doc);
        // like browsers, cap the tree depth: past the limit a new element
        // becomes a sibling of the deepest one and takes its place on the
        // stack (an unbounded stack would make scope checks quadratic)
        if self.open.len() >= MAX_TREE_DEPTH {
            // a template's contents hang off the template, not under it
            let host = self
                .open
                .iter()
                .rev()
                .find(|&&n| doc.template_content(n) == Some(parent))
                .copied()
                .unwrap_or(parent);
            if let Some(gp) = doc.parent(host) {
                parent = gp;
                before = None;
                if self.open.pop().is_some_and(|o| doc.is(o, "template")) {
                    self.tmpl_modes.pop();
                }
            }
        }
        doc.insert_before(parent, el, before);
        self.open.push(el);
        el
    }

    /// A `<template shadowrootmode>` in an element that can have a shadow
    /// root: the template stays out of the tree and its content goes there.
    fn declarative_shadow(&mut self, doc: &mut Document, attrs: &[Attr]) -> bool {
        let value = |name: &str| attrs.iter().find(|a| a.name == name).map(|a| &*a.value);
        let has = |name| value(name).is_some();
        let mode = value("shadowrootmode").map(str::to_ascii_lowercase);
        let open = match mode.as_deref() {
            Some("open") => true,
            Some("closed") => false,
            _ => return false,
        };
        // the current node; not the `<html>` element at the bottom
        let Some(&host) = self.open.last().filter(|_| self.open.len() > 1) else {
            return false;
        };
        if !self.declarative_shadows || !doc.may_host_shadow(host) {
            return false;
        }
        let init = ShadowInit {
            open,
            delegates_focus: has("shadowrootdelegatesfocus"),
            manual: false,
            clonable: has("shadowrootclonable"),
            serializable: has("shadowrootserializable"),
            declarative: true,
        };
        let Some(root) = doc.attach_shadow(host, init) else {
            return false;
        };
        let t = doc.create_element("template", Namespace::Html, attrs.to_vec());
        self.shadow_templates.push((t, root));
        self.open.push(t);
        true
    }

    fn insert_void(&mut self, doc: &mut Document, name: &str, attrs: Vec<Attr>) -> NodeId {
        let el = self.insert_element(doc, name, attrs, Namespace::Html);
        self.open.pop();
        el
    }

    fn insert_comment(&mut self, doc: &mut Document, s: &str) {
        let c = doc.create_comment(s);
        let (parent, before) = self.insertion_parent(doc);
        doc.insert_before(parent, c, before);
    }

    fn pop_until(&mut self, doc: &Document, names: &[&str]) {
        while let Some(n) = self.open.pop() {
            if doc.tag(n).map(|t| names.contains(&t)).unwrap_or(false) {
                break;
            }
        }
    }

    fn in_scope_with(&self, doc: &Document, name: &str, extra: &[&str]) -> bool {
        for &n in self.open.iter().rev() {
            let t = doc.tag(n).unwrap_or("");
            if t == name {
                return true;
            }
            if is_scope_boundary(doc, n) || (extra.contains(&t) && is_html(doc, n)) {
                return false;
            }
        }
        false
    }

    /// Pop foreign elements until the current node is an HTML element or an
    /// integration point, then resync the tokenizer's foreign flag.
    fn leave_foreign(&mut self, doc: &Document) {
        while let Some(&n) = self.open.last() {
            if is_html(doc, n) || is_integration_point(doc, n) {
                break;
            }
            self.open.pop();
        }
        self.sync_foreign(doc);
    }

    /// The tokenizer keeps names case-sensitive only while the current node
    /// is foreign content proper (not at an integration point).
    fn sync_foreign(&mut self, doc: &Document) {
        self.tokenizer.foreign = self
            .open
            .last()
            .is_some_and(|&n| !is_html(doc, n) && !is_integration_point(doc, n));
    }

    fn in_scope(&self, doc: &Document, name: &str) -> bool {
        self.in_scope_with(doc, name, &[])
    }

    fn in_button_scope(&self, doc: &Document, name: &str) -> bool {
        self.in_scope_with(doc, name, &["button"])
    }

    fn in_table_scope(&self, doc: &Document, name: &str) -> bool {
        for &n in self.open.iter().rev() {
            let t = doc.tag(n).unwrap_or("");
            if t == name {
                return true;
            }
            if matches!(t, "html" | "table" | "template") {
                return false;
            }
        }
        false
    }

    fn generate_implied_end_tags(&mut self, doc: &Document, except: &str) {
        while let Some(&n) = self.open.last() {
            let t = doc.tag(n).unwrap_or("");
            if t != except && IMPLIED_END.contains(&t) {
                self.open.pop();
            } else {
                break;
            }
        }
    }

    fn close_p(&mut self, doc: &mut Document) {
        if self.in_button_scope(doc, "p") {
            self.generate_implied_end_tags(doc, "p");
            self.pop_until(doc, &["p"]);
        }
    }

    /// Add a formatting element to the list of active ones. At most three
    /// entries with the same name and attributes are kept after the last
    /// marker (the specification's "Noah's Ark clause"); without it, input
    /// like `<b><p><b><p>…` makes every paragraph rebuild every earlier
    /// `<b>`, which is quadratic in time and memory.
    ///
    /// Entries that all differ (`<b id=1><b id=2>…`) escape that clause, and
    /// each new one was compared with all the others: quadratic again. So,
    /// like the tree depth, the entries after the last marker are limited to
    /// [`MAX_TREE_DEPTH`], the earliest going first; more could not be rebuilt
    /// as nesting anyway, the depth limit flattens them.
    fn push_formatting(&mut self, el: NodeId, name: String, attrs: Vec<Attr>) {
        let start = self
            .formatting
            .iter()
            .rposition(|e| e.is_none())
            .map_or(0, |i| i + 1);
        let mut first = None;
        let mut same = 0;
        for i in start..self.formatting.len() {
            if matches!(&self.formatting[i], Some((_, n, a)) if *n == name && *a == attrs) {
                first.get_or_insert(i);
                same += 1;
            }
        }
        match first {
            Some(i) if same >= 3 => {
                self.formatting.remove(i);
            }
            _ if self.formatting.len() - start >= MAX_TREE_DEPTH => {
                self.formatting.remove(start);
            }
            _ => {}
        }
        self.formatting.push(Some((el, name, attrs)));
    }

    fn reconstruct_formatting(&mut self, doc: &mut Document) {
        if self.formatting.is_empty() {
            return;
        }
        // find the first entry after the last marker / open element
        let mut i = self.formatting.len();
        while i > 0 {
            match &self.formatting[i - 1] {
                None => break,
                Some((n, _, _)) if self.open.contains(n) => break,
                _ => i -= 1,
            }
        }
        while i < self.formatting.len() {
            if let Some((_, name, attrs)) = self.formatting[i].clone() {
                let el = self.insert_element(doc, &name, attrs.clone(), Namespace::Html);
                self.formatting[i] = Some((el, name, attrs));
            }
            i += 1;
        }
    }

    fn clear_formatting_to_marker(&mut self) {
        while let Some(e) = self.formatting.pop() {
            if e.is_none() {
                break;
            }
        }
    }

    fn reset_mode(&mut self, doc: &Document) {
        for (i, &n) in self.open.iter().enumerate().rev() {
            let last = i == 0;
            let node = if last { self.context.unwrap_or(n) } else { n };
            let t = doc.tag(node).unwrap_or("");
            self.mode = match t {
                "select" => Mode::InSelect,
                "template" => self.tmpl_modes.last().copied().unwrap_or(Mode::InBody),
                "td" | "th" if !last => Mode::InCell,
                "tr" => Mode::InRow,
                "tbody" | "thead" | "tfoot" => Mode::InTableBody,
                "caption" => Mode::InCaption,
                "colgroup" => Mode::InColumnGroup,
                "table" => Mode::InTable,
                "head" if !last => Mode::InHead,
                "body" => Mode::InBody,
                "html" => {
                    if self.head.is_none() {
                        Mode::BeforeHead
                    } else {
                        Mode::AfterHead
                    }
                }
                _ if last => Mode::InBody,
                _ => continue,
            };
            return;
        }
        self.mode = Mode::InBody;
    }

    fn start_raw(&mut self, doc: &mut Document, name: &str, attrs: Vec<Attr>, kind: RawKind) {
        self.insert_element(doc, name, attrs, Namespace::Html);
        self.tokenizer.set_raw(name, kind);
        self.original_mode = self.mode;
        self.mode_raw = true;
    }

    // ----------------------------------------------------------- dispatch

    fn process(&mut self, doc: &mut Document, mut tok: Token) {
        if self.head_pushed && !self.mode_raw {
            if let Some(h) = self.head {
                if let Some(p) = self.open.iter().position(|&n| n == h) {
                    self.open.remove(p);
                }
            }
            self.head_pushed = false;
        }
        if self.mode_raw {
            // text inside a raw-text element, then its end tag
            match tok {
                Token::Text(t) => {
                    let cur = self.current();
                    if doc.text(doc.node(cur).last_child.unwrap_or(cur)).is_some()
                        && doc.node(cur).last_child.is_some()
                    {
                        doc.append_text(doc.node(cur).last_child.unwrap(), &t);
                    } else {
                        let tn = doc.create_text(&t);
                        doc.append_child(cur, tn);
                    }
                }
                Token::EndTag { .. } => {
                    let el = self.open.pop();
                    self.mode_raw = false;
                    self.mode = self.original_mode;
                    if let Some(e) = el {
                        // a script in a template's contents is inert
                        if doc.is(e, "script") && doc.ancestors(e).last() == Some(ROOT) {
                            self.pending_script = Some(e);
                        }
                    }
                }
                other => {
                    self.mode_raw = false;
                    self.open.pop();
                    self.mode = self.original_mode;
                    self.reprocess = Some(other);
                }
            }
            return;
        }
        // foreign content (svg/math): keep it simple
        if let Some(&cur) = self.open.last() {
            if let Some(e) = doc.element(cur) {
                // start tags and text at an integration point follow the
                // HTML rules
                let html_rules = is_integration_point(doc, cur)
                    && matches!(tok, Token::StartTag { .. } | Token::Text(_));
                if e.ns != Namespace::Html && !html_rules {
                    match tok.clone() {
                        Token::StartTag {
                            name,
                            attrs,
                            self_closing,
                        } => {
                            let breakout = matches!(
                                name.to_ascii_lowercase().as_str(),
                                "b" | "big"
                                    | "blockquote"
                                    | "body"
                                    | "br"
                                    | "center"
                                    | "code"
                                    | "dd"
                                    | "div"
                                    | "dl"
                                    | "dt"
                                    | "em"
                                    | "embed"
                                    | "h1"
                                    | "h2"
                                    | "h3"
                                    | "h4"
                                    | "h5"
                                    | "h6"
                                    | "head"
                                    | "hr"
                                    | "i"
                                    | "img"
                                    | "li"
                                    | "listing"
                                    | "menu"
                                    | "meta"
                                    | "nobr"
                                    | "ol"
                                    | "p"
                                    | "pre"
                                    | "ruby"
                                    | "s"
                                    | "small"
                                    | "span"
                                    | "strong"
                                    | "strike"
                                    | "sub"
                                    | "sup"
                                    | "table"
                                    | "tt"
                                    | "u"
                                    | "ul"
                                    | "var"
                            );
                            if !breakout {
                                let ns = e.ns;
                                self.insert_element(doc, &name, attrs, ns);
                                if self_closing {
                                    self.open.pop();
                                }
                                self.sync_foreign(doc);
                                return;
                            }
                            // pop out of foreign content (stopping at an
                            // integration point); reprocessed as HTML, so
                            // names are lowercased
                            self.leave_foreign(doc);
                            tok = Token::StartTag {
                                name: name.to_ascii_lowercase(),
                                attrs: attrs
                                    .into_iter()
                                    .map(|a| Attr {
                                        name: a.name.to_ascii_lowercase(),
                                        value: a.value,
                                    })
                                    .collect(),
                                self_closing,
                            };
                        }
                        Token::EndTag { name } => {
                            let lname = name.to_ascii_lowercase();
                            if lname == "br" || lname == "p" {
                                // `</br>` and `</p>` leave foreign content
                                // and are handled as in HTML
                                self.leave_foreign(doc);
                                tok = Token::EndTag { name: lname };
                            } else if let Some(pos) = self.open.iter().rposition(|&n| {
                                doc.tag(n)
                                    .map(|t| t.eq_ignore_ascii_case(&lname))
                                    .unwrap_or(false)
                            }) {
                                if doc
                                    .element(self.open[pos])
                                    .map(|e| e.ns != Namespace::Html)
                                    .unwrap_or(false)
                                {
                                    self.open.truncate(pos);
                                    self.sync_foreign(doc);
                                    return;
                                }
                            }
                            if let Token::EndTag { name } = &mut tok {
                                name.make_ascii_lowercase();
                            }
                        }
                        Token::Text(t) => {
                            self.insert_text(doc, &t);
                            return;
                        }
                        _ => {}
                    }
                }
            }
        }
        match self.mode {
            Mode::Initial => match tok {
                Token::Doctype { name, ids, mode } => {
                    let d = doc.create_doctype(&name, &ids[0], &ids[1]);
                    doc.append_child(ROOT, d);
                    doc.quirks = mode == doctype::Mode::Quirks && !self.standards;
                    doc.limited_quirks = mode == doctype::Mode::Limited && !self.standards;
                    self.mode = Mode::BeforeHtml;
                }
                Token::Text(t) if is_ws_text(&t) => {}
                Token::Comment(c) => {
                    let n = doc.create_comment(&c);
                    doc.append_child(ROOT, n);
                }
                other => {
                    doc.quirks = !self.standards;
                    self.mode = Mode::BeforeHtml;
                    self.reprocess = Some(other);
                }
            },
            Mode::BeforeHtml => match tok {
                Token::Doctype { .. } => {}
                Token::Comment(c) => {
                    let n = doc.create_comment(&c);
                    doc.append_child(ROOT, n);
                }
                Token::Text(t) if is_ws_text(&t) => {}
                Token::StartTag { name, attrs, .. } if name == "html" => {
                    self.insert_element(doc, "html", attrs, Namespace::Html);
                    self.mode = Mode::BeforeHead;
                }
                other => {
                    self.insert_element(doc, "html", Vec::new(), Namespace::Html);
                    self.mode = Mode::BeforeHead;
                    self.reprocess = Some(other);
                }
            },
            Mode::BeforeHead => match tok {
                Token::Text(t) if is_ws_text(&t) => {}
                Token::Comment(c) => self.insert_comment(doc, &c),
                Token::StartTag {
                    ref name,
                    ref attrs,
                    ..
                } if name == "html" => self.merge_attrs(doc, 0, attrs.clone()),
                Token::StartTag { name, attrs, .. } if name == "head" => {
                    let h = self.insert_element(doc, "head", attrs, Namespace::Html);
                    self.head = Some(h);
                    self.mode = Mode::InHead;
                }
                Token::EndTag { ref name }
                    if !matches!(name.as_str(), "head" | "body" | "html" | "br") => {}
                other => {
                    let h = self.insert_element(doc, "head", Vec::new(), Namespace::Html);
                    self.head = Some(h);
                    self.mode = Mode::InHead;
                    self.reprocess = Some(other);
                }
            },
            Mode::InHead => self.in_head(doc, tok),
            Mode::AfterHead => match tok {
                Token::Text(t) if is_ws_text(&t) => self.insert_text(doc, &t),
                Token::Comment(c) => self.insert_comment(doc, &c),
                Token::StartTag { name, attrs, .. } if name == "body" || name == "frameset" => {
                    self.insert_element(doc, "body", attrs, Namespace::Html);
                    self.mode = Mode::InBody;
                }
                Token::StartTag { ref name, .. }
                    if matches!(
                        name.as_str(),
                        "base"
                            | "basefont"
                            | "bgsound"
                            | "link"
                            | "meta"
                            | "noframes"
                            | "script"
                            | "style"
                            | "template"
                            | "title"
                    ) =>
                {
                    if let Some(h) = self.head {
                        self.open.push(h);
                        let depth = self.open.len();
                        self.in_head(doc, tok);
                        // remove head from the stack (raw elements remove it on close)
                        if let Some(p) = self.open.iter().position(|&n| n == h) {
                            if self.open.len() == depth {
                                self.open.remove(p);
                            } else if !self.mode_raw {
                                self.open.remove(p);
                            } else {
                                self.head_pushed = true;
                            }
                        }
                    }
                }
                Token::EndTag { ref name } if !matches!(name.as_str(), "body" | "html" | "br") => {}
                other => {
                    self.insert_element(doc, "body", Vec::new(), Namespace::Html);
                    self.mode = Mode::InBody;
                    self.reprocess = Some(other);
                }
            },
            Mode::InBody => self.in_body(doc, tok),
            Mode::InTable
            | Mode::InTableBody
            | Mode::InRow
            | Mode::InCaption
            | Mode::InColumnGroup => self.in_table(doc, tok),
            Mode::InCell => self.in_cell(doc, tok),
            Mode::InSelect => self.in_select(doc, tok),
            Mode::InTemplate => self.in_template(doc, tok),
            Mode::AfterBody => match tok {
                Token::Text(t) if is_ws_text(&t) => self.in_body(doc, Token::Text(t)),
                Token::Comment(c) => {
                    if let Some(html) = doc.document_element() {
                        let n = doc.create_comment(&c);
                        doc.append_child(html, n);
                    }
                }
                Token::EndTag { ref name } if name == "html" => {}
                other => {
                    self.mode = Mode::InBody;
                    self.reprocess = Some(other);
                }
            },
        }
    }

    fn merge_attrs(&mut self, doc: &mut Document, stack_index: usize, attrs: Vec<Attr>) {
        if let Some(&n) = self.open.get(stack_index) {
            for a in attrs {
                if doc.attr(n, &a.name).is_none() {
                    doc.set_attr(n, &a.name, &a.value);
                }
            }
        }
    }

    fn in_head(&mut self, doc: &mut Document, tok: Token) {
        match tok {
            Token::Text(t) => {
                let ws_len = t.len() - t.trim_start_matches([' ', '\t', '\n', '\x0C', '\r']).len();
                if ws_len > 0 {
                    self.insert_text(doc, &t[..ws_len]);
                }
                if ws_len < t.len() {
                    self.leave_head();
                    self.reprocess = Some(Token::Text(t[ws_len..].to_string()));
                }
            }
            Token::Comment(c) => self.insert_comment(doc, &c),
            Token::Doctype { .. } => {}
            Token::StartTag { name, attrs, .. } => match name.as_str() {
                "html" => self.merge_attrs(doc, 0, attrs),
                "base" | "basefont" | "bgsound" | "link" | "meta" => {
                    self.insert_void(doc, &name, attrs);
                }
                "title" => self.start_raw(doc, "title", attrs, RawKind::RcData),
                "noscript" if self.scripting => {
                    self.start_raw(doc, "noscript", attrs, RawKind::RawText)
                }
                "noframes" | "style" => self.start_raw(doc, &name, attrs, RawKind::RawText),
                "script" => self.start_raw(doc, "script", attrs, RawKind::RawText),
                "noscript" => {
                    // scripting disabled: noscript content in head is head
                    // content; anything else ends up in the body.
                    self.insert_element(doc, "noscript", attrs, Namespace::Html);
                }
                "template" => {
                    if !self.declarative_shadow(doc, &attrs) {
                        self.insert_element(doc, "template", attrs, Namespace::Html);
                    }
                    self.formatting.push(None);
                    self.tmpl_modes.push(Mode::InTemplate);
                    self.mode = Mode::InTemplate;
                }
                "head" => {}
                _ => {
                    self.leave_head();
                    self.reprocess = Some(Token::StartTag {
                        name,
                        attrs,
                        self_closing: false,
                    });
                }
            },
            Token::EndTag { name } => match name.as_str() {
                "head" => {
                    self.pop_until(doc, &["head"]);
                    self.mode = Mode::AfterHead;
                }
                "noscript" => {
                    self.pop_until(doc, &[name.as_str()]);
                }
                "template" => {
                    if self.open.iter().any(|&n| doc.is(n, "template")) {
                        self.generate_implied_end_tags(doc, "");
                        self.pop_until(doc, &["template"]);
                        self.clear_formatting_to_marker();
                        self.tmpl_modes.pop();
                        self.reset_mode(doc);
                    }
                }
                "body" | "html" | "br" => {
                    self.leave_head();
                    self.reprocess = Some(Token::EndTag { name });
                }
                _ => {}
            },
            Token::Eof => {}
        }
    }

    fn leave_head(&mut self) {
        // pop everything up to and including head
        if let Some(h) = self.head {
            if let Some(p) = self.open.iter().position(|&n| n == h) {
                self.open.truncate(p);
            }
        }
        self.mode = Mode::AfterHead;
    }

    fn in_body(&mut self, doc: &mut Document, tok: Token) {
        match tok {
            Token::Text(t) => {
                if !is_ws_text(&t) {
                    self.reconstruct_formatting(doc);
                }
                self.insert_text(doc, &t);
            }
            Token::Comment(c) => self.insert_comment(doc, &c),
            Token::Doctype { .. } | Token::Eof => {}
            Token::StartTag {
                name,
                attrs,
                self_closing,
            } => self.body_start(doc, name, attrs, self_closing),
            Token::EndTag { name } => self.body_end(doc, &name),
        }
    }

    fn body_start(
        &mut self,
        doc: &mut Document,
        name: String,
        attrs: Vec<Attr>,
        self_closing: bool,
    ) {
        let n = name.as_str();
        match n {
            "html" => self.merge_attrs(doc, 0, attrs),
            "base" | "basefont" | "bgsound" | "link" | "meta" | "noframes" | "script" | "style"
            | "template" | "title" => self.in_head(
                doc,
                Token::StartTag {
                    name,
                    attrs,
                    self_closing,
                },
            ),
            "body" => self.merge_attrs(doc, 1, attrs),
            "frameset" => {}
            _ if CLOSES_P.contains(&n) => {
                self.close_p(doc);
                self.insert_element(doc, n, attrs, Namespace::Html);
            }
            _ if HEADINGS.contains(&n) => {
                self.close_p(doc);
                if self.cur_in(doc, HEADINGS) {
                    self.open.pop();
                }
                self.insert_element(doc, n, attrs, Namespace::Html);
            }
            "pre" | "listing" => {
                self.close_p(doc);
                self.insert_element(doc, n, attrs, Namespace::Html);
                self.tokenizer.skip_newline();
            }
            "form" => {
                if self.form.is_some() && !self.open.iter().any(|&o| doc.is(o, "template")) {
                    return;
                }
                self.close_p(doc);
                let f = self.insert_element(doc, "form", attrs, Namespace::Html);
                self.form = Some(f);
            }
            "li" | "dd" | "dt" => {
                let closers: &[&str] = if n == "li" { &["li"] } else { &["dd", "dt"] };
                for i in (0..self.open.len()).rev() {
                    let t = doc.tag(self.open[i]).unwrap_or("").to_string();
                    if closers.contains(&t.as_str()) {
                        self.generate_implied_end_tags(doc, &t);
                        self.open.truncate(i);
                        break;
                    }
                    if SPECIAL.contains(&t.as_str())
                        && !matches!(t.as_str(), "address" | "div" | "p")
                    {
                        break;
                    }
                }
                self.close_p(doc);
                self.insert_element(doc, n, attrs, Namespace::Html);
            }
            "plaintext" => {
                self.close_p(doc);
                self.insert_element(doc, n, attrs, Namespace::Html);
                self.tokenizer.set_raw("plaintext", RawKind::PlainText);
            }
            "button" => {
                if self.in_scope(doc, "button") {
                    self.generate_implied_end_tags(doc, "");
                    self.pop_until(doc, &["button"]);
                }
                self.reconstruct_formatting(doc);
                self.insert_element(doc, n, attrs, Namespace::Html);
            }
            "a" => {
                // an open <a> in the formatting list is closed first
                let after_marker = self
                    .formatting
                    .iter()
                    .rev()
                    .take_while(|e| e.is_some())
                    .any(|e| e.as_ref().map(|x| x.1 == "a").unwrap_or(false));
                if after_marker {
                    self.body_end(doc, "a");
                }
                self.reconstruct_formatting(doc);
                let el = self.insert_element(doc, n, attrs.clone(), Namespace::Html);
                self.push_formatting(el, name.clone(), attrs);
            }
            _ if FORMATTING.contains(&n) => {
                self.reconstruct_formatting(doc);
                let el = self.insert_element(doc, n, attrs.clone(), Namespace::Html);
                self.push_formatting(el, name.clone(), attrs);
            }
            "applet" | "marquee" | "object" => {
                self.reconstruct_formatting(doc);
                self.insert_element(doc, n, attrs, Namespace::Html);
                self.formatting.push(None);
            }
            "table" => {
                if !doc.quirks {
                    self.close_p(doc);
                }
                self.insert_element(doc, n, attrs, Namespace::Html);
                self.mode = Mode::InTable;
            }
            "area" | "br" | "embed" | "img" | "keygen" | "wbr" | "input" => {
                self.reconstruct_formatting(doc);
                self.insert_void(doc, n, attrs);
            }
            "image" => self.body_start(doc, "img".into(), attrs, self_closing),
            "param" | "source" | "track" => {
                self.insert_void(doc, n, attrs);
            }
            "hr" => {
                self.close_p(doc);
                self.insert_void(doc, n, attrs);
            }
            "textarea" => {
                self.start_raw(doc, n, attrs, RawKind::RcData);
                self.tokenizer.skip_newline();
            }
            "xmp" => {
                self.close_p(doc);
                self.reconstruct_formatting(doc);
                self.start_raw(doc, n, attrs, RawKind::RawText);
            }
            "iframe" | "noembed" => self.start_raw(doc, n, attrs, RawKind::RawText),
            "noscript" if self.scripting => self.start_raw(doc, n, attrs, RawKind::RawText),
            "select" => {
                self.reconstruct_formatting(doc);
                self.insert_element(doc, n, attrs, Namespace::Html);
                self.mode = Mode::InSelect;
            }
            "optgroup" | "option" => {
                if self.cur_is(doc, "option") {
                    self.open.pop();
                }
                self.reconstruct_formatting(doc);
                self.insert_element(doc, n, attrs, Namespace::Html);
            }
            "rb" | "rtc" | "rp" | "rt" => {
                self.insert_element(doc, n, attrs, Namespace::Html);
            }
            "math" | "svg" => {
                self.reconstruct_formatting(doc);
                let ns = if n == "svg" {
                    Namespace::Svg
                } else {
                    Namespace::MathMl
                };
                // the <svg>/<math> tag itself was tokenized in HTML mode
                let attrs = attrs
                    .into_iter()
                    .map(|a| Attr {
                        name: adjust_foreign_attr(&a.name).to_string(),
                        value: a.value,
                    })
                    .collect();
                self.insert_element(doc, n, attrs, ns);
                if self_closing {
                    self.open.pop();
                } else {
                    self.tokenizer.foreign = true;
                }
            }
            "caption" | "col" | "colgroup" | "frame" | "head" | "tbody" | "td" | "tfoot" | "th"
            | "thead" | "tr" => {}
            _ => {
                self.reconstruct_formatting(doc);
                self.insert_element(doc, n, attrs, Namespace::Html);
                if self_closing && VOID.contains(&n) {
                    self.open.pop();
                }
            }
        }
    }

    fn body_end(&mut self, doc: &mut Document, name: &str) {
        match name {
            "template" => self.in_head(
                doc,
                Token::EndTag {
                    name: name.to_string(),
                },
            ),
            "body" | "html" => {
                if self.in_scope(doc, "body") {
                    self.mode = Mode::AfterBody;
                }
            }
            _ if CLOSES_P.contains(&name) && name != "p"
                || matches!(name, "button" | "listing" | "pre") =>
            {
                if self.in_scope(doc, name) {
                    self.generate_implied_end_tags(doc, "");
                    self.pop_until(doc, &[name]);
                }
            }
            "form" => {
                self.form = None;
                if self.in_scope(doc, "form") {
                    self.generate_implied_end_tags(doc, "");
                    self.pop_until(doc, &["form"]);
                }
            }
            "p" => {
                if !self.in_button_scope(doc, "p") {
                    self.insert_void(doc, "p", Vec::new());
                } else {
                    self.generate_implied_end_tags(doc, "p");
                    self.pop_until(doc, &["p"]);
                }
            }
            "li" => {
                if self.in_scope_with(doc, "li", &["ol", "ul"]) {
                    self.generate_implied_end_tags(doc, "li");
                    self.pop_until(doc, &["li"]);
                }
            }
            "dd" | "dt" => {
                if self.in_scope(doc, name) {
                    self.generate_implied_end_tags(doc, name);
                    self.pop_until(doc, &[name]);
                }
            }
            _ if HEADINGS.contains(&name) => {
                if HEADINGS.iter().any(|h| self.in_scope(doc, h)) {
                    self.generate_implied_end_tags(doc, "");
                    self.pop_until(doc, HEADINGS);
                }
            }
            _ if FORMATTING.contains(&name) => self.adoption_agency(doc, name),
            "applet" | "marquee" | "object" => {
                if self.in_scope(doc, name) {
                    self.generate_implied_end_tags(doc, "");
                    self.pop_until(doc, &[name]);
                    self.clear_formatting_to_marker();
                }
            }
            "br" => {
                self.reconstruct_formatting(doc);
                self.insert_void(doc, "br", Vec::new());
            }
            _ => self.any_other_end(doc, name),
        }
    }

    /// The adoption agency algorithm for an end tag of formatting element
    /// `subject` (WHATWG HTML, "in body" insertion mode).
    fn adoption_agency(&mut self, doc: &mut Document, subject: &str) {
        if let Some(&cur) = self.open.last() {
            if doc.is(cur, subject)
                && !self
                    .formatting
                    .iter()
                    .any(|e| matches!(e, Some((n, _, _)) if *n == cur))
            {
                self.open.pop();
                return;
            }
        }
        for _ in 0..8 {
            // formatting element: last entry after the last marker
            let start = self
                .formatting
                .iter()
                .rposition(|e| e.is_none())
                .map_or(0, |i| i + 1);
            let Some(fl) = self.formatting[start..]
                .iter()
                .rposition(|e| matches!(e, Some((_, n, _)) if n == subject))
                .map(|i| i + start)
            else {
                self.any_other_end(doc, subject);
                return;
            };
            let (fe, fe_name, fe_attrs) = self.formatting[fl].clone().unwrap();
            let Some(fs) = self.open.iter().position(|&n| n == fe) else {
                self.formatting.remove(fl);
                return;
            };
            let mut in_scope = false;
            for &n in self.open[fs..].iter().rev() {
                if n == fe {
                    in_scope = true;
                    break;
                }
                if is_scope_boundary(doc, n) {
                    break;
                }
            }
            if !in_scope {
                return;
            }
            // furthest block: the topmost special element below fe
            let Some(fb_idx) = (fs + 1..self.open.len())
                .find(|&i| SPECIAL.contains(&doc.tag(self.open[i]).unwrap_or("")))
            else {
                self.open.truncate(fs);
                self.formatting.remove(fl);
                return;
            };
            let fb = self.open[fb_idx];
            let ancestor = if fs > 0 { self.open[fs - 1] } else { ROOT };
            // list gap just after fe; the new element goes here
            let mut bookmark = fl + 1;
            let mut node_idx = fb_idx;
            let mut last = fb;
            let mut counter = 0;
            loop {
                counter += 1;
                node_idx -= 1;
                let node = self.open[node_idx];
                if node == fe {
                    break;
                }
                let mut li = self
                    .formatting
                    .iter()
                    .position(|e| matches!(e, Some((n, _, _)) if *n == node));
                if counter > 3 {
                    if let Some(i) = li {
                        self.formatting.remove(i);
                        if i < bookmark {
                            bookmark -= 1;
                        }
                        li = None;
                    }
                }
                let Some(li) = li else {
                    self.open.remove(node_idx);
                    continue;
                };
                let (_, name, attrs) = self.formatting[li].clone().unwrap();
                let clone = doc.create_element(&name, Namespace::Html, attrs.clone());
                self.formatting[li] = Some((clone, name, attrs));
                self.open[node_idx] = clone;
                if last == fb {
                    bookmark = li + 1;
                }
                doc.append_child(clone, last);
                last = clone;
            }
            let (parent, before) = self.insertion_parent_in(doc, ancestor);
            doc.insert_before(parent, last, before);
            let new = doc.create_element(&fe_name, Namespace::Html, fe_attrs.clone());
            let kids: Vec<NodeId> = doc.children(fb).collect();
            for k in kids {
                doc.append_child(new, k);
            }
            doc.append_child(fb, new);
            if let Some(i) = self
                .formatting
                .iter()
                .position(|e| matches!(e, Some((n, _, _)) if *n == fe))
            {
                self.formatting.remove(i);
                if i < bookmark {
                    bookmark -= 1;
                }
            }
            self.formatting
                .insert(bookmark, Some((new, fe_name, fe_attrs)));
            self.open.retain(|&n| n != fe);
            let fb_pos = self.open.iter().position(|&n| n == fb).unwrap();
            self.open.insert(fb_pos + 1, new);
        }
    }

    fn any_other_end(&mut self, doc: &mut Document, name: &str) {
        for i in (0..self.open.len()).rev() {
            let t = doc.tag(self.open[i]).unwrap_or("").to_string();
            if t == name {
                self.generate_implied_end_tags(doc, name);
                self.open.truncate(i);
                return;
            }
            if SPECIAL.contains(&t.as_str()) {
                return;
            }
        }
    }

    fn clear_to(&mut self, doc: &Document, names: &[&str]) {
        while let Some(&n) = self.open.last() {
            let t = doc.tag(n).unwrap_or("html");
            if names.contains(&t) || t == "html" || t == "template" {
                break;
            }
            self.open.pop();
        }
    }

    fn in_table(&mut self, doc: &mut Document, tok: Token) {
        match tok {
            Token::Text(ref t) if self.cur_in(doc, &["table", "tbody", "tfoot", "thead", "tr"]) => {
                if is_ws_text(t) {
                    self.insert_text(doc, t);
                } else {
                    self.foster = true;
                    self.in_body(doc, tok);
                    self.foster = false;
                }
            }
            Token::Comment(c) => self.insert_comment(doc, &c),
            Token::StartTag {
                ref name,
                ref attrs,
                ..
            } => {
                let n = name.as_str();
                match n {
                    "caption" => {
                        self.clear_to(doc, &["table"]);
                        self.formatting.push(None);
                        self.insert_element(doc, n, attrs.clone(), Namespace::Html);
                        self.mode = Mode::InCaption;
                    }
                    "colgroup" => {
                        self.clear_to(doc, &["table"]);
                        self.insert_element(doc, n, attrs.clone(), Namespace::Html);
                        self.mode = Mode::InColumnGroup;
                    }
                    "col" => {
                        if !self.cur_is(doc, "colgroup") && !self.at_template_root(doc) {
                            self.clear_to(doc, &["table"]);
                            self.insert_element(doc, "colgroup", Vec::new(), Namespace::Html);
                        }
                        self.insert_void(doc, n, attrs.clone());
                        self.mode = Mode::InColumnGroup;
                    }
                    "tbody" | "tfoot" | "thead" => {
                        self.clear_to(doc, &["table"]);
                        self.insert_element(doc, n, attrs.clone(), Namespace::Html);
                        self.mode = Mode::InTableBody;
                    }
                    "tr" => {
                        if !self.in_part(doc, &["tbody", "thead", "tfoot"]) {
                            self.clear_to(doc, &["table", "tbody", "thead", "tfoot"]);
                            if !self.in_part(doc, &["tbody", "thead", "tfoot"])
                                && !self.at_template_root(doc)
                            {
                                self.insert_element(doc, "tbody", Vec::new(), Namespace::Html);
                            }
                        }
                        self.insert_element(doc, n, attrs.clone(), Namespace::Html);
                        self.mode = Mode::InRow;
                    }
                    "td" | "th" => {
                        if !self.in_part(doc, &["tr"]) {
                            self.clear_to(doc, &["table", "tbody", "thead", "tfoot", "tr"]);
                            if !self.in_part(doc, &["tbody", "thead", "tfoot", "tr"])
                                && !self.at_template_root(doc)
                            {
                                self.insert_element(doc, "tbody", Vec::new(), Namespace::Html);
                            }
                            if !self.in_part(doc, &["tr"]) && !self.at_template_root(doc) {
                                self.insert_element(doc, "tr", Vec::new(), Namespace::Html);
                            }
                        }
                        self.insert_element(doc, n, attrs.clone(), Namespace::Html);
                        self.formatting.push(None);
                        self.mode = Mode::InCell;
                    }
                    "table" => {
                        if self.in_table_scope(doc, "table") {
                            self.pop_until(doc, &["table"]);
                            self.reset_mode(doc);
                            self.reprocess = Some(tok);
                        }
                    }
                    "style" | "script" | "template" => self.in_head(doc, tok),
                    "input"
                        if attrs.iter().any(|a| {
                            a.name == "type" && a.value.eq_ignore_ascii_case("hidden")
                        }) =>
                    {
                        self.insert_void(doc, n, attrs.clone());
                    }
                    _ => {
                        if self.mode == Mode::InCaption {
                            return self.in_body(doc, tok);
                        }
                        self.foster = true;
                        self.in_body(doc, tok);
                        self.foster = false;
                    }
                }
            }
            Token::EndTag { ref name } => match name.as_str() {
                "table" => {
                    if self.in_table_scope(doc, "table") {
                        self.pop_until(doc, &["table"]);
                        self.reset_mode(doc);
                    }
                }
                "caption" => {
                    if self.in_table_scope(doc, "caption") {
                        self.generate_implied_end_tags(doc, "");
                        self.pop_until(doc, &["caption"]);
                        self.clear_formatting_to_marker();
                        self.mode = Mode::InTable;
                    }
                }
                "colgroup" => {
                    if self.cur_is(doc, "colgroup") {
                        self.open.pop();
                        self.mode = Mode::InTable;
                    }
                }
                "tbody" | "tfoot" | "thead" => {
                    if self.in_table_scope(doc, name) {
                        self.clear_to(doc, &["tbody", "tfoot", "thead"]);
                        self.open.pop();
                        self.mode = Mode::InTable;
                    }
                }
                "tr" => {
                    if self.in_table_scope(doc, "tr") {
                        self.clear_to(doc, &["tr"]);
                        self.open.pop();
                        self.mode = Mode::InTableBody;
                    }
                }
                "body" | "col" | "html" | "td" | "th" => {}
                "template" => self.in_head(doc, tok),
                _ => {
                    self.foster = true;
                    self.in_body(doc, tok);
                    self.foster = false;
                }
            },
            other => {
                if self.mode == Mode::InCaption {
                    return self.in_body(doc, other);
                }
                self.foster = true;
                self.in_body(doc, other);
                self.foster = false;
            }
        }
    }

    /// "In template": the insertion mode follows the first thing inside.
    fn in_template(&mut self, doc: &mut Document, tok: Token) {
        let to = match &tok {
            Token::Text(_) | Token::Comment(_) | Token::Doctype { .. } => {
                return self.in_body(doc, tok)
            }
            Token::Eof => return,
            Token::EndTag { name } => {
                if name == "template" {
                    self.in_head(doc, tok);
                }
                return;
            }
            Token::StartTag { name, .. } => match name.as_str() {
                "base" | "basefont" | "bgsound" | "link" | "meta" | "noframes" | "script"
                | "style" | "template" | "title" => return self.in_head(doc, tok),
                "caption" | "colgroup" | "tbody" | "tfoot" | "thead" => Mode::InTable,
                "col" => Mode::InColumnGroup,
                "tr" => Mode::InTableBody,
                "td" | "th" => Mode::InRow,
                _ => Mode::InBody,
            },
        };
        self.tmpl_modes.pop();
        self.tmpl_modes.push(to);
        self.mode = to;
        self.reprocess = Some(tok);
    }

    fn close_cell(&mut self, doc: &mut Document) {
        self.generate_implied_end_tags(doc, "");
        self.pop_until(doc, &["td", "th"]);
        self.clear_formatting_to_marker();
        self.mode = Mode::InRow;
    }

    fn in_cell(&mut self, doc: &mut Document, tok: Token) {
        match &tok {
            Token::EndTag { name } if name == "td" || name == "th" => {
                if self.in_table_scope(doc, name) {
                    self.close_cell(doc);
                }
            }
            Token::StartTag { name, .. }
                if matches!(
                    name.as_str(),
                    "caption"
                        | "col"
                        | "colgroup"
                        | "tbody"
                        | "td"
                        | "tfoot"
                        | "th"
                        | "thead"
                        | "tr"
                ) =>
            {
                if self.in_table_scope(doc, "td") || self.in_table_scope(doc, "th") {
                    self.close_cell(doc);
                    self.reprocess = Some(tok);
                }
            }
            Token::EndTag { name }
                if matches!(name.as_str(), "table" | "tbody" | "tfoot" | "thead" | "tr") =>
            {
                if self.in_table_scope(doc, name) {
                    self.close_cell(doc);
                    self.reprocess = Some(tok);
                }
            }
            _ => self.in_body(doc, tok),
        }
    }

    fn in_select(&mut self, doc: &mut Document, tok: Token) {
        match tok {
            Token::Text(t) => self.insert_text(doc, &t),
            Token::Comment(c) => self.insert_comment(doc, &c),
            Token::StartTag { name, attrs, .. } => match name.as_str() {
                "option" => {
                    if self.cur_is(doc, "option") {
                        self.open.pop();
                    }
                    self.insert_element(doc, "option", attrs, Namespace::Html);
                }
                "optgroup" => {
                    if self.cur_is(doc, "option") {
                        self.open.pop();
                    }
                    if self.cur_is(doc, "optgroup") {
                        self.open.pop();
                    }
                    self.insert_element(doc, "optgroup", attrs, Namespace::Html);
                }
                "hr" => {
                    self.insert_void(doc, "hr", attrs);
                }
                "select" | "input" | "keygen" | "textarea" => {
                    self.pop_until(doc, &["select"]);
                    self.reset_mode(doc);
                    if name != "select" {
                        self.reprocess = Some(Token::StartTag {
                            name,
                            attrs,
                            self_closing: false,
                        });
                    }
                }
                "script" | "template" => self.in_head(
                    doc,
                    Token::StartTag {
                        name,
                        attrs,
                        self_closing: false,
                    },
                ),
                _ => {}
            },
            Token::EndTag { name } => match name.as_str() {
                "option" => {
                    if self.cur_is(doc, "option") {
                        self.open.pop();
                    }
                }
                "optgroup" => {
                    if self.cur_is(doc, "option") {
                        self.open.pop();
                    }
                    if self.cur_is(doc, "optgroup") {
                        self.open.pop();
                    }
                }
                "select" => {
                    self.pop_until(doc, &["select"]);
                    self.reset_mode(doc);
                }
                _ => {}
            },
            _ => {}
        }
    }
}

// raw-text bookkeeping lives outside the main struct literal for clarity
impl Parser {
    /// Parse `html` as the children of `context` (innerHTML).
    pub fn parse_fragment(
        doc: &mut Document,
        context: NodeId,
        html: &str,
        scripting: bool,
        shadows: bool,
    ) -> Vec<NodeId> {
        let holder = doc.create_element("html", Namespace::Html, Vec::new());
        let mut p = Parser::new(html, scripting);
        p.declarative_shadows = shadows;
        p.open.push(holder);
        p.context = Some(context);
        p.head = Some(holder);
        let ctx_tag = doc.tag(context).unwrap_or("div").to_string();
        match ctx_tag.as_str() {
            "title" | "textarea" => p.tokenizer.set_raw(&ctx_tag, RawKind::RcData),
            "style" | "xmp" | "iframe" | "noembed" | "noframes" | "script" => {
                p.tokenizer.set_raw(&ctx_tag, RawKind::RawText)
            }
            "noscript" if scripting => p.tokenizer.set_raw(&ctx_tag, RawKind::RawText),
            _ => {}
        }
        if ctx_tag == "template" {
            p.tmpl_modes.push(Mode::InTemplate);
        }
        p.reset_mode(doc);
        if p.mode == Mode::AfterHead || p.mode == Mode::BeforeHead {
            p.mode = Mode::InBody;
        }
        if matches!(
            ctx_tag.as_str(),
            "title" | "textarea" | "style" | "xmp" | "iframe" | "noembed" | "noframes" | "script"
        ) || (scripting && ctx_tag == "noscript")
        {
            // raw context: the whole input is text
            let t = doc.create_text(&crate::tokenizer::preprocess(crate::tokenizer::clip(
                html,
                crate::tokenizer::MAX_INPUT,
            )));
            return vec![t];
        }
        loop {
            match p.run(doc) {
                Step::Script(_) => continue, // scripts in innerHTML don't run
                Step::Done => break,
            }
        }
        let kids: Vec<NodeId> = doc.children(holder).collect();
        for &k in &kids {
            doc.detach(k);
        }
        kids
    }
}

fn is_html(doc: &Document, n: NodeId) -> bool {
    doc.element(n).is_some_and(|e| e.ns == Namespace::Html)
}

/// MathML text integration points and HTML integration points.
fn is_integration_point(doc: &Document, n: NodeId) -> bool {
    let Some(e) = doc.element(n) else {
        return false;
    };
    match e.ns {
        Namespace::Html | Namespace::Other => false,
        Namespace::Svg => matches!(e.name.as_str(), "foreignObject" | "desc" | "title"),
        Namespace::MathMl => match e.name.as_str() {
            "mi" | "mo" | "mn" | "ms" | "mtext" => true,
            "annotation-xml" => e.attr("encoding").is_some_and(|v| {
                v.eq_ignore_ascii_case("text/html")
                    || v.eq_ignore_ascii_case("application/xhtml+xml")
            }),
            _ => false,
        },
    }
}

/// The boundary elements of the "has an element in scope" algorithm.
fn is_scope_boundary(doc: &Document, n: NodeId) -> bool {
    let Some(e) = doc.element(n) else {
        return false;
    };
    match e.ns {
        Namespace::Html => matches!(
            e.name.as_str(),
            "applet"
                | "caption"
                | "html"
                | "table"
                | "td"
                | "th"
                | "marquee"
                | "object"
                | "template"
        ),
        Namespace::Svg => matches!(e.name.as_str(), "foreignObject" | "desc" | "title"),
        Namespace::MathMl => matches!(
            e.name.as_str(),
            "mi" | "mo" | "mn" | "ms" | "mtext" | "annotation-xml"
        ),
        Namespace::Other => false,
    }
}
