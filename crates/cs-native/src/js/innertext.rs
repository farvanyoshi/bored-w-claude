//! `innerText`: the HTML specification's "rendered text collection steps",
//! run on the DOM with the computed styles of the last style pass (no line
//! boxes: collapsible white space at the edge of a line is dropped by
//! looking at what came before and after it in the same block).

use cs_css::cascade::StyleMap;
use cs_css::style::{ComputedStyle, Display, TextTransform};
use cs_dom::{Document, NodeData, NodeId};

enum Item {
    /// Text; `soft_tail`: it ends with a collapsible space, which goes if
    /// the line ends there.
    Text { s: String, soft_tail: bool },
    /// A "required line break count" (1 around blocks, 2 around `<p>`).
    Lines(u32),
    /// `<br>`, a table row break or a cell tab.
    Str(&'static str),
    /// An atomic inline: white space next to it is not at a line edge.
    Barrier,
}

struct Collector<'a> {
    doc: &'a Document,
    styles: &'a StyleMap,
    items: Vec<Item>,
    /// Per open table: has it had a row yet?
    tables: Vec<bool>,
}

fn is_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0C')
}

/// Elements whose box is one atomic inline (their text, if any, is not
/// part of the surrounding line).
fn is_atomic(doc: &Document, el: NodeId, cs: &ComputedStyle) -> bool {
    matches!(cs.display, Display::InlineBlock | Display::InlineFlex)
        || matches!(
            doc.tag(el),
            Some("img" | "input" | "button" | "select" | "textarea" | "canvas" | "video")
        )
}

fn block_level(d: Display) -> bool {
    matches!(
        d,
        Display::Block
            | Display::ListItem
            | Display::Flex
            | Display::Grid
            | Display::FlowRoot
            | Display::Table
            | Display::TableCaption
    )
}

impl Collector<'_> {
    fn line_start(&self) -> bool {
        matches!(
            self.items.last(),
            None | Some(Item::Lines(_) | Item::Str(_))
        )
    }

    /// The line ends here: a collapsible space at its end is not rendered.
    fn end_line(&mut self) {
        if let Some(Item::Text { s, soft_tail }) = self.items.last_mut() {
            if *soft_tail {
                s.pop();
                *soft_tail = false;
            }
        }
    }

    fn text(&mut self, t: &str, cs: &ComputedStyle) {
        let ws = cs.white_space;
        let mut out = String::with_capacity(t.len());
        if ws.collapses_spaces() {
            let keep_nl = ws.preserves_newlines();
            let mut pending_space = false;
            for c in t.chars() {
                if c == '\n' && keep_nl {
                    // spaces around a preserved newline go
                    if out.ends_with(' ') {
                        out.pop();
                    }
                    pending_space = false;
                    out.push('\n');
                } else if is_ws(c) {
                    pending_space = true;
                } else {
                    if pending_space && !out.ends_with('\n') {
                        out.push(' ');
                    }
                    pending_space = false;
                    out.push(c);
                }
            }
            if pending_space && !out.ends_with('\n') {
                out.push(' ');
            }
        } else {
            out.push_str(&t.replace("\r\n", "\n").replace('\r', "\n"));
        }
        let collapsing = ws.collapses_spaces();
        // a space at the start of a line (or after a space) is dropped
        if collapsing && out.starts_with(' ') {
            let after_space = matches!(
                self.items.last(),
                Some(Item::Text {
                    soft_tail: true,
                    ..
                })
            );
            if self.line_start() || after_space {
                out.remove(0);
            }
        }
        if out.is_empty() {
            return;
        }
        let out = self.transform(out, cs.text_transform);
        let soft_tail = collapsing && out.ends_with(' ');
        self.items.push(Item::Text { s: out, soft_tail });
    }

    fn transform(&self, s: String, tt: TextTransform) -> String {
        match tt {
            TextTransform::None => s,
            TextTransform::Uppercase => s.to_uppercase(),
            TextTransform::Lowercase => s.to_lowercase(),
            TextTransform::Capitalize => {
                let mut word_start = match self.items.last() {
                    Some(Item::Text { s, .. }) => {
                        !s.chars().last().is_some_and(|c| c.is_alphanumeric())
                    }
                    _ => true,
                };
                let mut out = String::with_capacity(s.len());
                for c in s.chars() {
                    if word_start && c.is_alphanumeric() {
                        out.extend(c.to_uppercase());
                        word_start = false;
                    } else {
                        if c.is_whitespace() || matches!(c, '-' | '(' | '"' | '\u{201C}') {
                            word_start = true;
                        } else if c.is_alphanumeric() {
                            word_start = false;
                        }
                        out.push(c);
                    }
                }
                out
            }
        }
    }

    fn lines(&mut self, n: u32) {
        self.end_line();
        self.items.push(Item::Lines(n));
    }

    fn node(&mut self, n: NodeId, parent: &ComputedStyle) {
        match &self.doc.node(n).data {
            NodeData::Text(t) => {
                if parent.visible {
                    self.text(t, parent);
                }
            }
            NodeData::Element(_) => {
                match self.styles.get(n).cloned() {
                    Some(cs) if cs.display != Display::None => self.element(n, &cs),
                    _ => {} // not being rendered
                }
            }
            _ => {}
        }
    }

    fn element(&mut self, n: NodeId, cs: &ComputedStyle) {
        let doc = self.doc;
        if cs.visible && doc.is(n, "br") {
            self.end_line();
            self.items.push(Item::Str("\n"));
            return;
        }
        let block = block_level(cs.display);
        let p = doc.is(n, "p");
        let table = matches!(cs.display, Display::Table | Display::InlineTable);
        if cs.display == Display::TableRow {
            if let Some(seen) = self.tables.last().copied() {
                if seen {
                    self.end_line();
                    self.items.push(Item::Str("\n"));
                }
                self.tables.pop();
                self.tables.push(true);
            }
        }
        if table {
            self.tables.push(false);
        }
        let atomic = is_atomic(doc, n, cs);
        if block {
            self.lines(if p { 2 } else { 1 });
        } else if p {
            self.lines(2);
        }
        if atomic {
            self.items.push(Item::Barrier);
        }
        // atomic inlines with their own text (inline-block) are laid out
        // inside; form controls' text is not part of the page's text
        if !matches!(
            doc.tag(n),
            Some("input" | "select" | "textarea" | "img" | "canvas" | "video")
        ) {
            let kids: Vec<NodeId> = doc.children(n).collect();
            for k in kids {
                self.node(k, cs);
            }
        }
        if atomic {
            self.items.push(Item::Barrier);
        }
        if block {
            self.lines(if p { 2 } else { 1 });
        } else if p {
            self.lines(2);
        }
        if table {
            self.tables.pop();
        }
        if cs.display == Display::TableCell && cs.visible {
            let more =
                std::iter::successors(doc.node(n).next_sibling, |&s| doc.node(s).next_sibling).any(
                    |s| {
                        self.styles
                            .get(s)
                            .is_some_and(|c| c.display == Display::TableCell)
                    },
                );
            if more {
                self.end_line();
                self.items.push(Item::Str("\t"));
            }
        }
    }
}

/// The rendered text of the element `el`, or `None` when it is not being
/// rendered (the caller then uses its text content).
pub fn inner_text(doc: &Document, styles: &StyleMap, el: NodeId) -> Option<String> {
    let cs = styles.get(el)?.clone();
    if cs.display == Display::None {
        return None;
    }
    let mut c = Collector {
        doc,
        styles,
        items: Vec::new(),
        tables: Vec::new(),
    };
    let kids: Vec<NodeId> = doc.children(el).collect();
    for k in kids {
        c.node(k, &cs);
    }
    c.end_line();
    // runs of required line breaks at either end go; the others become
    // that many newlines, the largest of the run
    let mut out = String::new();
    let items = c.items;
    let first = items.iter().position(|i| !matches!(i, Item::Lines(_)));
    let last = items.iter().rposition(|i| !matches!(i, Item::Lines(_)));
    let (Some(first), Some(last)) = (first, last) else {
        return Some(out);
    };
    let mut run = 0;
    for it in &items[first..=last] {
        if let Item::Lines(n) = it {
            run = run.max(*n);
            continue;
        }
        for _ in 0..run {
            out.push('\n');
        }
        run = 0;
        match it {
            Item::Text { s, .. } => out.push_str(s),
            Item::Str(s) => out.push_str(s),
            _ => {}
        }
    }
    Some(out)
}
