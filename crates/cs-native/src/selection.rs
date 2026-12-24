//! Selecting text: what the text of a page is and where a caret can go
//! ([`Flow`]), where that is on the screen ([`Places`]), moving a caret by
//! characters, words and lines, and what a selection copies and shows.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use cs_css::style::{ComputedStyle, Display, TextTransform, UserSelect};
use cs_css::transform::Mat;
use cs_css::StyleMap;
use cs_dom::{byte_at, Document, NodeData, NodeId, Point};
use cs_layout::{FragKind, Fragment, LayoutResult, Rect, Xf};

use crate::page::Page;

// ------------------------------------------------------------ editing hosts

/// Is `n` in content the user may edit (`contenteditable`)?
pub(crate) fn is_editable(doc: &Document, n: NodeId) -> bool {
    for x in std::iter::once(n).chain(doc.ancestors(n)) {
        match doc.attr(x, "contenteditable") {
            Some(v) if v.eq_ignore_ascii_case("false") => return false,
            Some(v)
                if v.is_empty()
                    || v.eq_ignore_ascii_case("true")
                    || v.eq_ignore_ascii_case("plaintext-only") =>
            {
                return true
            }
            _ => {}
        }
    }
    doc.design_mode && doc.is_connected(n)
}

/// The outermost element of the editable content `n` is in.
pub(crate) fn editing_host(doc: &Document, n: NodeId) -> Option<NodeId> {
    if !is_editable(doc, n) {
        return None;
    }
    std::iter::once(n)
        .chain(doc.ancestors(n))
        .filter(|&x| doc.is_element(x))
        .take_while(|&x| is_editable(doc, x))
        .last()
}

// ------------------------------------------------------------ the text

/// One thing in the text of a page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum What {
    /// A character as it is shown: white space collapsed, the case changed
    /// by `text-transform`.
    Char(char),
    /// `<br>`, or a newline that shows.
    Break,
    /// An image, a control or another box a caret can't go into.
    Atomic,
    /// The start or end of a block, with how many newlines it is worth.
    Edge(u8),
    /// Between two table cells.
    Cell,
}

/// The place of an item in the document: `len` units of the text `node`
/// from `off`, or one child of the element `node`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Item {
    pub what: What,
    /// Not `user-select: none`.
    on: bool,
    node: NodeId,
    off: u32,
    len: u32,
}

impl Item {
    fn at(&self) -> Point {
        Point::new(self.node, self.off as usize)
    }
    fn after(&self) -> Point {
        Point::new(self.node, (self.off + self.len) as usize)
    }
    /// Something on a line.
    fn is_content(&self) -> bool {
        matches!(self.what, What::Char(_) | What::Atomic)
    }
    fn is_edge(&self) -> bool {
        matches!(self.what, What::Edge(_) | What::Cell)
    }
}

/// The text under an element in document order. A place in it is an index:
/// before the item with that number.
pub(crate) struct Flow {
    pub items: Vec<Item>,
    root: NodeId,
    /// Where the points asked for are.
    pub marks: Vec<usize>,
}

fn is_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0C')
}

/// Does `c` belong to the character before it?
fn extends(c: char) -> bool {
    matches!(u32::from(c),
        0x300..=0x36f | 0x483..=0x489 | 0x591..=0x5bd | 0x610..=0x61a | 0x64b..=0x65f
        | 0x93c | 0x941..=0x948 | 0x94d | 0xe31 | 0xe34..=0xe3a | 0xe47..=0xe4e
        | 0x1ab0..=0x1aff | 0x1dc0..=0x1dff | 0x200d | 0x20d0..=0x20ff | 0x3099 | 0x309a
        | 0xfe00..=0xfe0f | 0xfe20..=0xfe2f | 0x1f3fb..=0x1f3ff | 0xe0020..=0xe007f)
}

fn is_block(d: Display) -> bool {
    matches!(
        d,
        Display::Block
            | Display::ListItem
            | Display::Flex
            | Display::Grid
            | Display::FlowRoot
            | Display::Table
            | Display::TableCaption
            | Display::TableRow
            | Display::BlockMath
    )
}

/// Elements that are one box to a caret.
fn is_atomic(doc: &Document, n: NodeId) -> bool {
    matches!(
        doc.tag(n),
        Some(
            "img"
                | "input"
                | "select"
                | "textarea"
                | "canvas"
                | "video"
                | "audio"
                | "iframe"
                | "object"
                | "embed"
                | "svg"
                | "math"
                | "progress"
                | "meter"
                | "hr"
        )
    )
}

struct Builder<'a> {
    doc: &'a Document,
    styles: &'a StyleMap,
    /// In an editing host: content that isn't editable is one box.
    editing: bool,
    want: &'a [Point],
    flow: Flow,
    /// Which `want` were found.
    found: Vec<bool>,
    /// White space that shows only if something follows on the line.
    pending: Option<Item>,
    /// Marks that go after `pending` if it stays.
    after_pending: Vec<usize>,
    word_start: bool,
}

impl Builder<'_> {
    fn mark(&mut self, node: NodeId, upto: usize) {
        for i in 0..self.want.len() {
            let w = self.want[i];
            if w.node == node && w.offset <= upto && !self.found[i] {
                self.found[i] = true;
                self.flow.marks[i] = self.flow.items.len();
                if self.pending.is_some() {
                    self.after_pending.push(i);
                }
            }
        }
    }

    fn push(&mut self, i: Item) {
        cs_mem::check_push(&self.flow.items);
        self.flow.items.push(i);
    }

    fn content(&mut self, i: Item) {
        if let Some(p) = self.pending.take() {
            self.push(p);
            for m in self.after_pending.drain(..) {
                self.flow.marks[m] += 1;
            }
        }
        self.push(i);
    }

    fn line_ends(&mut self) {
        self.pending = None;
        self.after_pending.clear();
        self.word_start = true;
    }

    fn at_line_start(&self) -> bool {
        self.flow.items.last().is_none_or(|i| !i.is_content())
    }

    fn edge(&mut self, n: u8, node: NodeId) {
        self.line_ends();
        if let Some(Item {
            what: What::Edge(m),
            ..
        }) = self.flow.items.last_mut()
        {
            *m = n.max(*m);
        } else {
            self.push(Item {
                what: What::Edge(n),
                on: true,
                node,
                off: 0,
                len: 0,
            });
        }
    }

    fn text(&mut self, n: NodeId, t: &str, cs: &ComputedStyle) {
        let ws = cs.white_space;
        let (collapse, newlines) = (ws.collapses_spaces(), ws.preserves_newlines());
        let on = cs.user_select != UserSelect::None;
        let marked = self.want.iter().any(|w| w.node == n);
        let mut off = 0u32;
        for c in t.chars() {
            if marked {
                self.mark(n, off as usize);
            }
            let len = c.len_utf16() as u32;
            let item = |what| Item {
                what,
                on,
                node: n,
                off,
                len,
            };
            if !cs.visible {
            } else if c == '\n' && newlines {
                self.line_ends();
                self.push(item(What::Break));
            } else if collapse && is_ws(c) {
                let last = self.flow.items.last().map(|i| i.what);
                if let Some(p) = &mut self.pending {
                    if p.node == n {
                        p.len = off + len - p.off;
                    }
                } else if !self.at_line_start() && last != Some(What::Char(' ')) {
                    self.pending = Some(item(What::Char(' ')));
                }
            } else if c != '\r' {
                let c = self.transform(c, cs.text_transform);
                self.content(item(What::Char(c)));
            }
            if c.is_whitespace() || matches!(c, '-' | '(' | '"' | '“') {
                self.word_start = true;
            } else if c.is_alphanumeric() {
                self.word_start = false;
            }
            off += len;
        }
        if marked {
            self.mark(n, usize::MAX);
        }
    }

    fn transform(&self, c: char, t: TextTransform) -> char {
        fn only(c: char, mut i: impl Iterator<Item = char>) -> char {
            match (i.next(), i.next()) {
                (Some(x), None) => x,
                _ => c,
            }
        }
        match t {
            TextTransform::Uppercase => only(c, c.to_uppercase()),
            TextTransform::Lowercase => only(c, c.to_lowercase()),
            TextTransform::Capitalize if self.word_start => only(c, c.to_uppercase()),
            _ => c,
        }
    }

    fn node(&mut self, n: NodeId, parent: &ComputedStyle, i: usize) {
        match &self.doc.node(n).data {
            NodeData::Text(t) => self.text(n, t, parent),
            NodeData::Element(_) => {
                if let Some(cs) = self.styles.get(n).cloned() {
                    if cs.display != Display::None {
                        return self.element(n, &cs, i);
                    }
                }
                self.mark_under(n);
            }
            _ => self.mark(n, usize::MAX),
        }
    }

    /// Points in what isn't shown are where it would be.
    fn mark_under(&mut self, n: NodeId) {
        for i in 0..self.want.len() {
            let w = self.want[i];
            if w.node == n || self.doc.is_ancestor(n, w.node) {
                self.mark(w.node, usize::MAX);
            }
        }
    }

    /// `n` is the child number `i` of its parent.
    fn element(&mut self, n: NodeId, cs: &ComputedStyle, i: usize) {
        let doc = self.doc;
        let whole = |what| Item {
            what,
            on: cs.user_select != UserSelect::None,
            node: doc.parent(n).unwrap_or(n),
            off: i as u32,
            len: 1,
        };
        if doc.is(n, "br") {
            self.line_ends();
            self.push(whole(What::Break));
            return self.mark_under(n);
        }
        let block = is_block(cs.display) || doc.is(n, "hr");
        let lines = if doc.is(n, "p") { 2 } else { 1 };
        if block {
            self.edge(lines, n);
        }
        let island = self.editing
            && doc
                .attr(n, "contenteditable")
                .is_some_and(|v| v.eq_ignore_ascii_case("false"));
        if is_atomic(doc, n) || island {
            self.content(whole(What::Atomic));
            self.mark_under(n);
        } else {
            self.children(n, cs);
        }
        if block {
            self.edge(lines, n);
        }
        if cs.display == Display::TableCell {
            let next = |s: &NodeId| doc.node(*s).next_sibling;
            let is_cell = |s: NodeId| {
                self.styles
                    .get(s)
                    .is_some_and(|c| c.display == Display::TableCell)
            };
            if std::iter::successors(next(&n), next).any(is_cell) {
                // (what a block in the cell ends with is not a line)
                self.line_ends();
                if let Some(What::Edge(_)) = self.flow.items.last().map(|i| i.what) {
                    self.flow.items.pop();
                    let len = self.flow.items.len();
                    self.flow.marks.iter_mut().for_each(|m| *m = len.min(*m));
                }
                self.push(whole(What::Cell));
            }
        }
    }

    fn children(&mut self, n: NodeId, cs: &ComputedStyle) {
        let marked = self.want.iter().any(|w| w.node == n);
        // what is shown: a host's shadow tree, a slot's assigned nodes
        let doc = self.doc;
        for (i, k) in doc.flat_children(n).enumerate() {
            if marked {
                self.mark(n, i);
            }
            self.node(k, cs, i);
        }
        if marked {
            self.mark(n, usize::MAX);
        }
    }
}

/// How characters group into words.
#[derive(Clone, Copy, PartialEq)]
enum Class {
    Word,
    Space,
    Other,
}

fn class(c: char) -> Class {
    if c.is_alphanumeric() || c == '_' || extends(c) {
        Class::Word
    } else if c.is_whitespace() {
        Class::Space
    } else {
        Class::Other
    }
}

impl Flow {
    /// The text under `root`, and where `marks` are in it.
    pub fn new(doc: &Document, styles: &StyleMap, root: NodeId, marks: &[Point]) -> Flow {
        // (a point in text next to nothing has its parent for a root)
        let root = if doc.is_element(root) {
            root
        } else {
            doc.ancestors(root)
                .find(|&a| doc.is_element(a))
                .or(doc.document_element())
                .unwrap_or(root)
        };
        let mut b = Builder {
            doc,
            styles,
            editing: is_editable(doc, root),
            want: marks,
            flow: Flow {
                items: Vec::new(),
                root,
                marks: vec![usize::MAX; marks.len()],
            },
            found: vec![false; marks.len()],
            pending: None,
            after_pending: Vec::new(),
            word_start: true,
        };
        if let Some(cs) = styles.get(root).cloned() {
            b.children(root, &cs);
        }
        let mut f = b.flow;
        let n = f.items.len();
        for (m, w) in f.marks.iter_mut().zip(marks) {
            // outside the root: before or after everything
            if *m == usize::MAX {
                let start = Point::new(root, 0);
                let before = doc.cmp_points(*w, start) == Some(std::cmp::Ordering::Less);
                *m = if before { 0 } else { n };
            }
        }
        f
    }

    fn get(&self, i: usize) -> Option<&Item> {
        self.items.get(i)
    }

    fn prev(&self, i: usize) -> Option<&Item> {
        self.items.get(i.checked_sub(1)?)
    }

    /// Can a caret be at `i`?
    fn is_stop(&self, i: usize) -> bool {
        let (p, n) = (self.prev(i), self.get(i));
        if let (Some(a), Some(b)) = (p, n) {
            if let (What::Char(a), What::Char(b)) = (a.what, b.what) {
                return !extends(b) && a != '\u{200d}';
            }
        }
        // the end of a line, the start of one, or an empty line
        p.is_some_and(Item::is_content) || n.is_some_and(|n| !n.is_edge())
    }

    /// The document's point for `i`: after the character before it, as
    /// typing there goes on in that text.
    pub fn point(&self, i: usize) -> Point {
        match (self.prev(i), self.get(i)) {
            (Some(p), _) if p.is_content() => p.after(),
            (_, Some(n)) if !n.is_edge() => n.at(),
            (Some(p), _) if !p.is_edge() => p.after(),
            _ => Point::new(self.root, 0),
        }
    }

    /// The document's point for `i`: before the character after it, where
    /// a selection starts.
    pub fn point_after(&self, i: usize) -> Point {
        match self.items.get(i) {
            Some(it) if it.is_content() => it.at(),
            _ => self.point(i),
        }
    }

    pub fn first_stop(&self) -> usize {
        self.settle(0)
    }

    /// The next place for a caret after `i`.
    fn next_stop(&self, i: usize) -> Option<usize> {
        (i + 1..=self.items.len()).find(|&j| self.is_stop(j))
    }

    fn prev_stop(&self, i: usize) -> Option<usize> {
        (0..i.min(self.items.len() + 1))
            .rev()
            .find(|&j| self.is_stop(j))
    }

    /// The place for a caret nearest to `i`.
    fn settle(&self, i: usize) -> usize {
        if self.is_stop(i) {
            return i;
        }
        self.next_stop(i).or_else(|| self.prev_stop(i)).unwrap_or(i)
    }

    /// Is the character before `i` a space?
    fn is_space(&self, i: usize) -> bool {
        self.prev(i).is_some_and(|p| p.what == What::Char(' '))
    }

    fn class_at(&self, i: usize) -> Option<Class> {
        let What::Char(c) = self.get(i)?.what else {
            return None;
        };
        let k = class(c);
        if k == Class::Other && i > 0 {
            // don't, 3.14
            let near = |j: usize| match self.get(j)?.what {
                What::Char(c) => Some(c),
                _ => None,
            };
            if let (Some(a), Some(b)) = (near(i - 1), near(i + 1)) {
                let joins = match c {
                    '\'' | '’' => a.is_alphabetic() && b.is_alphabetic(),
                    '.' | ',' => a.is_numeric() && b.is_numeric(),
                    _ => false,
                };
                if joins {
                    return Some(Class::Word);
                }
            }
        }
        Some(k)
    }

    /// The word (or the spaces, or the sign) around `i`.
    pub fn word(&self, i: usize) -> (usize, usize) {
        let on = |j: usize| self.class_at(j);
        // at the end of a line: the word before
        let i = match on(i) {
            None if i > 0 && on(i - 1).is_some() => i - 1,
            _ => i,
        };
        let Some(k) = on(i) else { return (i, i) };
        if k == Class::Other {
            return (i, i + 1);
        }
        let a = (0..i).rev().take_while(|&j| on(j) == Some(k)).last();
        let b = (i..self.items.len())
            .take_while(|&j| on(j) == Some(k))
            .last();
        (a.unwrap_or(i), b.map_or(i, |b| b + 1))
    }

    /// The paragraph around `i`: up to the breaks on both sides.
    pub fn paragraph(&self, i: usize) -> (usize, usize) {
        let n = self.items.len();
        let a = (0..i.min(n))
            .rev()
            .take_while(|&j| self.items[j].is_content())
            .last();
        let b = (i..n).take_while(|&j| self.items[j].is_content()).last();
        (a.unwrap_or(i), b.map_or(i, |b| b + 1))
    }

    /// What is on both sides of `i`: "" for the edge of the block, "\n",
    /// "box", or a character.
    pub fn around(&self, i: usize) -> (String, String) {
        let name = |i: Option<&Item>| match i.map(|i| i.what) {
            Some(What::Char(c)) => c.to_string(),
            Some(What::Break) => "\n".into(),
            Some(What::Atomic) => "box".into(),
            _ => String::new(),
        };
        (name(self.prev(i)), name(self.get(i)))
    }

    fn step_word(&self, i: usize, forward: bool) -> usize {
        let n = self.items.len();
        let word = |j: usize| self.class_at(j) == Some(Class::Word);
        // a sign or a box alone counts as a word, spaces and breaks don't
        let gap = |j: usize| match self.items[j].what {
            What::Char(_) => self.class_at(j) == Some(Class::Space),
            What::Atomic => false,
            _ => true,
        };
        if forward {
            let mut j = i;
            while j < n && gap(j) {
                j += 1;
            }
            let start = j;
            while j < n && word(j) {
                j += 1;
            }
            if j == start && j < n {
                j += 1;
            }
            self.settle(j)
        } else {
            let mut j = i;
            while j > 0 && gap(j - 1) {
                j -= 1;
            }
            let start = j;
            while j > 0 && word(j - 1) {
                j -= 1;
            }
            if j == start && j > 0 {
                j -= 1;
            }
            self.settle(j)
        }
    }

    /// What copying from `a` to `b` gives.
    pub fn text(&self, a: usize, b: usize) -> String {
        let mut out = String::new();
        let (mut lines, mut any) = (0, false);
        for i in self.items.get(a..b.min(self.items.len())).unwrap_or(&[]) {
            if let What::Edge(n) = i.what {
                lines = n.max(lines);
                continue;
            }
            if !i.on {
                continue;
            }
            if any {
                (0..lines).for_each(|_| out.push('\n'));
            }
            (lines, any) = (0, true);
            match i.what {
                What::Char(c) => out.push(c),
                What::Break => out.push('\n'),
                What::Cell => out.push('\t'),
                What::Atomic | What::Edge(_) => {}
            }
        }
        out
    }
}

// ------------------------------------------------------------ on the screen

/// A piece of text or a box as it was laid out.
struct Piece<'a> {
    f: &'a Fragment,
    /// Fragment coordinates to document ones (viewport ones if `fixed`).
    m: Option<Mat>,
    fixed: bool,
    /// The part of the document scrolled boxes let through.
    clip: Option<Rect>,
}

impl Piece<'_> {
    fn out(&self, r: Rect) -> Rect {
        match &self.m {
            None => r,
            Some(m) => {
                let (x0, y0, x1, y1) = m.bounds(r.x, r.y, r.w, r.h);
                Rect::new(x0, y0, x1 - x0, y1 - y0)
            }
        }
    }
}

/// Each character of a text fragment: its byte in the fragment's text and
/// its place in the document's text, then the end of both.
type Offsets = Vec<(usize, usize)>;

/// Where the text and the boxes of a page are.
pub(crate) struct Places<'a> {
    doc: &'a Document,
    styles: &'a StyleMap,
    scroll: (f32, f32),
    layout: &'a LayoutResult,
    pieces: Vec<Piece<'a>>,
    /// Which pieces show a text or an atomic element.
    of: HashMap<NodeId, Vec<usize>>,
    offsets: RefCell<HashMap<NodeId, Rc<Vec<Offsets>>>>,
}

fn intersect(a: Option<Rect>, b: Rect) -> Rect {
    let Some(a) = a else { return b };
    let (x, y) = (a.x.max(b.x), a.y.max(b.y));
    let (r, m) = (a.right().min(b.right()), a.bottom().min(b.bottom()));
    Rect::new(x, y, (r - x).max(0.0), (m - y).max(0.0))
}

/// Does the text of `f` run from right to left?
fn is_rtl(f: &Fragment) -> bool {
    matches!(&f.kind, FragKind::Text { run, .. } if run.rtl)
}

/// The box of the character at byte `at` of a text fragment, as its left
/// and right edges from the fragment's; past the end, where it ends.
fn char_x(f: &Fragment, at: usize) -> (f32, f32) {
    let FragKind::Text { run, text, .. } = &f.kind else {
        return (0.0, f.rect.w);
    };
    let base = run.glyphs.iter().map(|g| g.cluster).min().unwrap_or(0);
    if at >= text.len() {
        let end = if run.rtl { 0.0 } else { run.width };
        return (end, end);
    }
    // the glyphs of the cluster `at` is in, which can be several characters
    let start = run
        .glyphs
        .iter()
        .map(|g| g.cluster - base)
        .filter(|&c| c <= at)
        .max()
        .unwrap_or(0);
    let end = run
        .glyphs
        .iter()
        .map(|g| g.cluster - base)
        .filter(|&c| c > start)
        .min()
        .unwrap_or(text.len())
        .min(text.len());
    let (mut x0, mut x1) = (f32::MAX, f32::MIN);
    for g in run.glyphs.iter().filter(|g| g.cluster - base == start) {
        x0 = x0.min(g.x);
        x1 = x1.max(g.x + g.advance);
    }
    if x0 > x1 {
        return (0.0, 0.0);
    }
    let count = |r: std::ops::Range<usize>| text.get(r).map_or(1, |s| s.chars().count());
    let w = (x1 - x0) / count(start..end).max(1) as f32;
    let mut i = count(start..at) as f32;
    if run.rtl {
        i = count(start..end) as f32 - 1.0 - i;
    }
    (x0 + w * i, x0 + w * (i + 1.0))
}

/// Match the characters of a text's fragments with the text: layout drops
/// and joins white space, widens tabs and changes the case.
fn align(src: &str, cs: &ComputedStyle, frags: &[&Fragment]) -> Vec<Offsets> {
    let ws = cs.white_space;
    let (collapse, newlines) = (ws.collapses_spaces(), ws.preserves_newlines());
    let mut chars = src.chars().peekable();
    let (mut off, mut col) = (0, 0);
    // characters of the fragments that come from one of the text, `last`
    let (mut owed, mut last) = (0, 0);
    let mut out = Vec::with_capacity(frags.len());
    for f in frags {
        let FragKind::Text { text, .. } = &f.kind else {
            out.push(Vec::new());
            continue;
        };
        let mut v = Vec::with_capacity(text.len() + 1);
        for (at, c) in text.char_indices() {
            if owed > 0 {
                owed -= 1;
                v.push((at, last));
                continue;
            }
            // what the line dropped before it
            while let Some(s) =
                chars.next_if(|&s| s == '\r' || is_ws(s) && (c != ' ' || newlines && s == '\n'))
            {
                off += 1;
                if s == '\n' {
                    col = 0;
                }
            }
            last = off;
            v.push((at, off));
            let Some(s) = chars.next_if(|&s| c != ' ' || is_ws(s)) else {
                continue;
            };
            off += s.len_utf16();
            if collapse && is_ws(s) {
                while chars
                    .next_if(|&s| is_ws(s) && !(newlines && s == '\n'))
                    .is_some()
                {
                    off += 1;
                }
            } else if s == '\t' {
                owed = 7 - col % 8;
                col += owed;
            } else if s != c && s.to_uppercase().next() == Some(c) {
                owed = s.to_uppercase().count() - 1;
            }
            col += 1;
        }
        v.push((text.len(), off));
        out.push(v);
    }
    out
}

/// How far to move a caret.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Step {
    Character,
    Word,
    /// Up or down.
    Line,
    /// To the start or the end of the line.
    LineEdge,
    Paragraph,
    ParagraphEdge,
    Document,
}

/// What of a page's text fragments and boxes is selected: by the address of
/// the fragment, from where to where (from its left edge).
pub(crate) type Shown = HashMap<usize, (f32, f32)>;

pub(crate) fn key(f: &Fragment) -> usize {
    std::ptr::from_ref(f) as usize
}

/// The texts and childless nodes from `a` to `b`, with the part of each
/// text that is between them.
fn nodes_between(doc: &Document, a: Point, b: Point) -> Vec<(NodeId, usize, usize)> {
    let mut out = Vec::new();
    if doc.cmp_points(a, b) != Some(std::cmp::Ordering::Less) {
        return out;
    }
    let following = |n: NodeId| {
        std::iter::once(n)
            .chain(doc.ancestors(n))
            .find_map(|x| doc.node(x).next_sibling)
    };
    let next = |n: NodeId| doc.node(n).first_child.or_else(|| following(n));
    let from = |p: Point| match doc.node(p.node).first_child {
        Some(_) => doc.child_at(p.node, p.offset).or_else(|| following(p.node)),
        None => Some(p.node),
    };
    let stop = match doc.node(b.node).first_child {
        Some(_) => from(b),
        None => following(b.node),
    };
    let mut at = from(a);
    while let Some(n) = at.filter(|_| at != stop) {
        let lo = if n == a.node { a.offset } else { 0 };
        let hi = if n == b.node { b.offset } else { usize::MAX };
        if doc.node(n).first_child.is_none() || is_atomic(doc, n) {
            out.push((n, lo, hi));
        }
        at = next(n);
    }
    out
}

impl<'a> Places<'a> {
    pub fn new(page: &'a Page) -> Option<Places<'a>> {
        let mut p = Places {
            doc: &page.doc,
            styles: page.styles.as_ref()?,
            scroll: (page.scroll_x, page.scroll_y),
            layout: &page.layout,
            pieces: Vec::new(),
            of: HashMap::new(),
            offsets: RefCell::default(),
        };
        if let Some(root) = &page.layout.root {
            p.add(root, None, false, None);
        }
        Some(p)
    }

    fn add(&mut self, f: &'a Fragment, m: Option<Mat>, fixed: bool, clip: Option<Rect>) {
        let (fixed, clip) = match f.fixed {
            true => (true, None),
            false => (fixed, clip),
        };
        let m = match f.transform() {
            Xf::None => m,
            Xf::Degenerate => return,
            Xf::M(t) => Some(m.map_or(t, |a| a.mul(&t))),
        };
        let node = match &f.kind {
            FragKind::Text { text_node, .. } => *text_node,
            FragKind::Marker { .. } | FragKind::InlineBox | FragKind::SvgShape => None,
            _ => f.node.filter(|&n| is_atomic(self.doc, n)),
        };
        let piece = Piece { f, m, fixed, clip };
        if let Some(n) = node.filter(|_| f.style.visible) {
            self.of.entry(n).or_default().push(self.pieces.len());
            self.pieces.push(piece);
            return;
        }
        let clip = match f.clip {
            true => Some(intersect(clip, piece.out(f.padding_box()))),
            false => clip,
        };
        let inner = match f.scroll {
            (0.0, 0.0) => m,
            (x, y) => {
                let t = Mat::translate(-x, -y);
                Some(m.map_or(t, |a| a.mul(&t)))
            }
        };
        for c in &f.children {
            self.add(c, if c.fixed { m } else { inner }, fixed, clip);
        }
    }

    /// The text or element a piece shows.
    fn node(&self, p: &Piece) -> NodeId {
        match &p.f.kind {
            FragKind::Text { text_node, .. } => *text_node,
            _ => p.f.node,
        }
        .expect("pieces have nodes")
    }

    fn offsets(&self, n: NodeId) -> Rc<Vec<Offsets>> {
        if let Some(o) = self.offsets.borrow().get(&n) {
            return o.clone();
        }
        let frags: Vec<&Fragment> = self.of[&n].iter().map(|&i| self.pieces[i].f).collect();
        let v = match self.doc.text(n) {
            Some(t) => align(t, &frags[0].style, &frags),
            None => Vec::new(),
        };
        let v = Rc::new(v);
        self.offsets.borrow_mut().insert(n, v.clone());
        v
    }

    /// The box of an item in the document (as if scrolled there, for what
    /// is fixed), if it shows.
    fn rect(&self, i: &Item) -> Option<Rect> {
        let (mut r, fixed) = match i.what {
            What::Char(_) => {
                let list = self.of.get(&i.node)?;
                let offs = self.offsets(i.node);
                let off = i.off as usize;
                // the last fragment that starts at or before it
                let k = offs.partition_point(|o| o[0].1 <= off).checked_sub(1)?;
                let o = &offs[k];
                let c = o[o.partition_point(|c| c.1 < off)..].first()?.0;
                let p = &self.pieces[list[k]];
                if off >= o[o.len() - 1].1 {
                    return None; // the line dropped it
                }
                let (x0, x1) = char_x(p.f, c);
                let b = p.f.rect;
                (p.out(Rect::new(b.x + x0, b.y, x1 - x0, b.h)), p.fixed)
            }
            What::Atomic => {
                let n = self.doc.child_at(i.node, i.off as usize)?;
                return self.element_box(n);
            }
            _ => return None,
        };
        if fixed {
            r.translate(self.scroll.0, self.scroll.1);
        }
        Some(r)
    }

    /// The union of what an element shows.
    fn element_box(&self, n: NodeId) -> Option<Rect> {
        let mut all: Option<Rect> = None;
        for p in &self.pieces {
            let x = self.node(p);
            if x == n || self.doc.is_ancestor(n, x) {
                let mut r = p.out(p.f.rect);
                if p.fixed {
                    r.translate(self.scroll.0, self.scroll.1);
                }
                all = Some(all.map_or(r, |a| a.union(&r)));
            }
        }
        all
    }

    /// The point of the text nearest to (`x`, `y`) in the document, looking
    /// first in the box of the element `hit`, and under `root` only.
    pub fn nearest(&self, x: f32, y: f32, hit: Option<NodeId>, root: NodeId) -> Option<Point> {
        let mut best: Option<((f32, f32), usize, f32)> = None;
        let mut scope = hit.filter(|&h| h == root || self.doc.is_ancestor(root, h));
        scope = scope.or(Some(root));
        while let (Some(s), None) = (scope, best) {
            for (i, p) in self.pieces.iter().enumerate() {
                let n = self.node(p);
                if s != n && !self.doc.is_ancestor(s, n) || p.f.rect.w <= 0.0 {
                    continue;
                }
                let (px, py) = match p.fixed {
                    true => (x - self.scroll.0, y - self.scroll.1),
                    false => (x, y),
                };
                let b = p.out(p.f.rect);
                if p.clip.is_some_and(|c| !c.intersects(&b)) {
                    continue;
                }
                let out = |v: f32, lo: f32, hi: f32| (lo - v).max(v - hi).max(0.0);
                let d = (out(py, b.y, b.bottom()), out(px, b.x, b.right()));
                if best.as_ref().is_none_or(|b| d < b.0) {
                    let lx = match &p.m {
                        None => px,
                        Some(m) => m.inverse().map_or(px, |m| m.apply(px, py).0),
                    };
                    best = Some((d, i, lx - p.f.rect.x));
                }
            }
            scope = match s == root {
                true => None,
                false => self.doc.parent(s),
            };
        }
        let (_, i, lx) = best?;
        let p = &self.pieces[i];
        let n = self.node(p);
        if !matches!(p.f.kind, FragKind::Text { .. }) {
            let at = self.doc.point_before(n)?;
            let after = usize::from(lx > p.f.rect.w / 2.0);
            return Some(Point::new(at.node, at.offset + after));
        }
        let k = self.of[&n].iter().position(|&j| j == i)?;
        let offs = self.offsets(n);
        let list = &offs[k];
        let text = self.doc.text(n)?;
        let mut at = list.last()?.1;
        for w in list.windows(2) {
            let (x0, x1) = char_x(p.f, w[0].0);
            if (lx < (x0 + x1) / 2.0) != is_rtl(p.f) {
                at = w[0].1;
                break;
            }
            // (spaces the line dropped are not after its last character)
            let end = byte_at(text, w[0].1);
            let len = text[end..].chars().next().map_or(0, char::len_utf16);
            at = w[0].1 + len;
        }
        // not inside a character made of several
        let next = |at: usize| text[byte_at(text, at)..].chars().next();
        while let Some(c) = next(at).filter(|&c| extends(c)) {
            at += c.len_utf16();
        }
        Some(Point::new(n, at))
    }

    /// Where a caret at `i` is: its left edge and height. `flow` is what
    /// `i` counts in.
    fn caret(&self, flow: &Flow, i: usize) -> Option<Rect> {
        let content = |i: Option<&Item>| i.filter(|i| i.is_content()).and_then(|i| self.rect(i));
        let before = content(flow.prev(i));
        let after = content(flow.get(i));
        let left = |r: Rect| Rect::new(r.x, r.y, 0.0, r.h);
        let right = |r: Rect| Rect::new(r.right(), r.y, 0.0, r.h);
        match (before, after) {
            // the line wrapped here, after a space
            (Some(b), Some(a)) if a.y >= b.bottom() - 1.0 && flow.is_space(i) => {
                return Some(left(a))
            }
            (Some(b), _) => return Some(right(b)),
            (None, Some(a)) => return Some(left(a)),
            _ => {}
        }
        // a space at the end of a line that isn't shown
        if flow.prev(i).is_some_and(Item::is_content) {
            if let Some(r) = content(flow.prev(i - 1)) {
                return Some(right(r));
            }
        }
        // an empty line: count from the last one with something on it
        let node = flow.point(i).node;
        let block = self.block(node);
        let cs = self.styles.get(block)?;
        let h = line_height(cs);
        let mut lines = 0;
        for j in (0..i).rev() {
            let it = &flow.items[j];
            if it.is_edge() {
                break;
            }
            if let Some(r) = content(Some(it)) {
                let x = self.corner(block).map_or(r.x, |c| c.0);
                let y = r.y + r.h / 2.0 + lines as f32 * h - h / 2.0;
                return Some(Rect::new(x, y, 0.0, h));
            }
            lines += usize::from(it.what == What::Break);
        }
        let (x, y) = self.corner(block)?;
        Some(Rect::new(x, y + lines as f32 * h, 0.0, h))
    }

    /// The top left corner of an element's content in the document.
    fn corner(&self, n: NodeId) -> Option<(f32, f32)> {
        corner(self.layout, self.scroll, n)
    }

    /// Move a caret at `i` of `flow`. `goal` keeps the column of a caret
    /// that goes up and down.
    pub fn step(
        &self,
        flow: &Flow,
        i: usize,
        by: Step,
        forward: bool,
        goal: &mut Option<f32>,
    ) -> usize {
        let i = flow.settle(i);
        let next = |j: usize| match forward {
            true => flow.next_stop(j),
            false => flow.prev_stop(j),
        };
        if by != Step::Line {
            *goal = None;
        }
        match by {
            Step::Character => next(i).unwrap_or(i),
            Step::Word => flow.step_word(i, forward),
            Step::ParagraphEdge => {
                let (a, b) = flow.paragraph(i);
                if forward {
                    b
                } else {
                    a
                }
            }
            Step::Paragraph => {
                let edge = |j: usize| self.step(flow, j, Step::ParagraphEdge, forward, &mut None);
                match (edge(i), next(i)) {
                    (e, Some(j)) if e == i => edge(j),
                    (e, _) => e,
                }
            }
            Step::Document => {
                let end = if forward { flow.items.len() } else { 0 };
                match flow.is_stop(end) {
                    true => end,
                    false if forward => flow.prev_stop(end).unwrap_or(i),
                    false => flow.next_stop(end).unwrap_or(i),
                }
            }
            Step::LineEdge => {
                let Some(line) = self.caret(flow, i) else {
                    return i;
                };
                let mut at = i;
                while let Some(j) = next(at) {
                    let between = if forward { at } else { j };
                    let same = flow.items[between].is_content()
                        && self.caret(flow, j).is_some_and(|r| same_line(&r, &line));
                    if !same {
                        break;
                    }
                    at = j;
                }
                at
            }
            Step::Line => {
                let Some(line) = self.caret(flow, i) else {
                    return i;
                };
                let x = *goal.get_or_insert(line.x);
                let mut best: Option<(f32, usize, Rect)> = None;
                let mut at = i;
                while let Some(j) = next(at) {
                    at = j;
                    let Some(r) = self.caret(flow, j) else {
                        continue;
                    };
                    let d = (r.x - x).abs();
                    match &best {
                        None => {
                            let mid = r.y + r.h / 2.0;
                            let past = match forward {
                                true => mid > line.bottom(),
                                false => mid < line.y,
                            };
                            if past {
                                best = Some((d, j, r));
                            }
                        }
                        Some((_, _, on)) if !same_line(&r, on) => break,
                        Some((b, ..)) if d < *b => best = Some((d, j, r)),
                        _ => {}
                    }
                }
                best.map_or(i, |b| b.1)
            }
        }
    }

    /// The part of each piece that is selected from `a` to `b`.
    fn parts(&self, a: Point, b: Point) -> Vec<(&Piece<'a>, f32, f32)> {
        let mut out = Vec::new();
        for (n, lo, hi) in nodes_between(self.doc, a, b) {
            let Some(list) = self.of.get(&n) else {
                continue;
            };
            let whole = lo == 0 && hi == usize::MAX || self.doc.text(n).is_none();
            let offs = (!whole).then(|| self.offsets(n));
            for (k, &i) in list.iter().enumerate() {
                let p = &self.pieces[i];
                if p.f.style.user_select == UserSelect::None {
                    continue;
                }
                let Some(offs) = &offs else {
                    out.push((p, 0.0, p.f.rect.w));
                    continue;
                };
                let o = &offs[k];
                let chars = &o[..o.len() - 1];
                let (mut x0, mut x1) = (f32::MAX, f32::MIN);
                for c in chars.iter().filter(|c| c.1 >= lo && c.1 < hi) {
                    let (l, r) = char_x(p.f, c.0);
                    x0 = x0.min(l);
                    x1 = x1.max(r);
                }
                if x0 < x1 {
                    out.push((p, x0, x1));
                }
            }
        }
        out
    }

    /// What to paint as selected from `a` to `b`.
    pub fn shown(&self, a: Point, b: Point) -> Shown {
        let parts = self.parts(a, b);
        parts.iter().map(|p| (key(p.0.f), (p.1, p.2))).collect()
    }

    /// The rectangles of what is from `a` to `b`, in the viewport.
    pub fn rects(&self, a: Point, b: Point) -> Vec<Rect> {
        let one = |p: &(&Piece, f32, f32)| {
            let r = p.0.f.rect;
            let mut r = p.0.out(Rect::new(r.x + p.1, r.y, p.2 - p.1, r.h));
            if !p.0.fixed {
                r.translate(-self.scroll.0, -self.scroll.1);
            }
            r
        };
        self.parts(a, b).iter().map(one).collect()
    }

    /// The caret at a point, in the document.
    pub fn caret_at(&self, p: Point) -> Option<Rect> {
        let root = editing_host(self.doc, p.node).unwrap_or_else(|| self.block(p.node));
        let flow = Flow::new(self.doc, self.styles, root, &[p]);
        self.caret(&flow, flow.settle(flow.marks[0]))
    }

    /// The block `n` is in.
    pub fn block(&self, n: NodeId) -> NodeId {
        block_of(self.doc, self.styles, n)
    }

    /// Like [`Places::nearest`] in the editing host `host`, whose empty
    /// lines count too.
    pub fn nearest_in_host(&self, x: f32, y: f32, hit: Option<NodeId>, host: NodeId) -> Point {
        let flow = Flow::new(self.doc, self.styles, host, &[]);
        let empty = |&i: &usize| {
            let next = flow.get(i).map(|i| i.what);
            next == Some(What::Break) && !flow.prev(i).is_some_and(Item::is_content)
        };
        let lines = (0..flow.items.len()).filter(empty);
        for i in lines {
            if self
                .caret(&flow, i)
                .is_some_and(|r| r.y <= y && y < r.bottom())
            {
                return flow.point(i);
            }
        }
        self.nearest(x, y, hit, host)
            .unwrap_or_else(|| Point::new(host, 0))
    }
}

fn same_line(a: &Rect, b: &Rect) -> bool {
    let mid = |r: &Rect| r.y + r.h / 2.0;
    let on = |r: &Rect, y: f32| r.y <= y && y <= r.bottom();
    on(a, mid(b)) || on(b, mid(a))
}

/// The nearest block around `n`.
pub(crate) fn block_of(doc: &Document, styles: &StyleMap, n: NodeId) -> NodeId {
    std::iter::once(n)
        .chain(doc.ancestors(n))
        .find(|&x| {
            styles
                .get(x)
                .is_some_and(|s| is_block(s.display) || s.display == Display::TableCell)
        })
        .or(doc.body())
        .unwrap_or(n)
}

/// The top left corner of the content of `n` in the document scrolled by
/// `scroll`.
pub(crate) fn corner(layout: &LayoutResult, scroll: (f32, f32), n: NodeId) -> Option<(f32, f32)> {
    let mut at = None;
    find_corner(layout.root.as_ref()?, n, None, false, &mut at);
    let (x, y, fixed) = at?;
    let (sx, sy) = if fixed { scroll } else { (0.0, 0.0) };
    Some((x + sx, y + sy))
}

fn find_corner(
    f: &Fragment,
    n: NodeId,
    m: Option<Mat>,
    fixed: bool,
    out: &mut Option<(f32, f32, bool)>,
) {
    if out.is_some() {
        return;
    }
    let fixed = fixed || f.fixed;
    let m = match f.transform() {
        Xf::None => m,
        Xf::Degenerate => return,
        Xf::M(t) => Some(m.map_or(t, |a| a.mul(&t))),
    };
    if f.node == Some(n) && matches!(f.kind, FragKind::Box | FragKind::Control(_)) {
        let b = f.content_box();
        let (x, y) = m.map_or((b.x, b.y), |m| m.apply(b.x, b.y));
        *out = Some((x, y, fixed));
        return;
    }
    let inner = match f.scroll {
        (0.0, 0.0) => m,
        (x, y) => {
            let t = Mat::translate(-x, -y);
            Some(m.map_or(t, |a| a.mul(&t)))
        }
    };
    for c in &f.children {
        find_corner(c, n, if c.fixed { m } else { inner }, fixed, out);
    }
}

/// The point of the page's text nearest to (`x`, `y`) in the document.
pub(crate) fn point_at(page: &Page, x: f32, y: f32) -> Option<Point> {
    let places = Places::new(page)?;
    let hit = page.layout.hit_test(x, y, page.scroll_y);
    if let Some(host) = hit.and_then(|h| editing_host(&page.doc, h)) {
        return Some(places.nearest_in_host(x, y, hit, host));
    }
    places.nearest(x, y, hit, page.doc.body()?)
}

/// Where the first text that shows in a viewport of `size` starts.
pub(crate) fn first_shown(page: &Page, size: (f32, f32)) -> Option<Point> {
    let places = Places::new(page)?;
    let view = Rect::new(page.scroll_x, page.scroll_y, size.0, size.1);
    let shows = |p: &&Piece| {
        let r = p.out(p.f.rect);
        let clipped = p.clip.is_some_and(|c| !c.intersects(&r));
        matches!(p.f.kind, FragKind::Text { .. })
            && !clipped
            && (p.fixed || r.y >= view.y - 1.0 && r.bottom() <= view.bottom() + 1.0)
            && p.f.style.user_select != UserSelect::None
    };
    let first = places.pieces.iter().find(shows)?;
    let r = first.out(first.f.rect);
    let hit = places.node(first);
    places.nearest(r.x + 0.5, r.y + r.h / 2.0, Some(hit), hit)
}

/// Move a caret from `p` (see [`Places::step`]); in editable content it
/// stays there.
pub(crate) fn step_from(
    page: &Page,
    p: Point,
    by: Step,
    forward: bool,
    goal: &mut Option<f32>,
) -> Option<Point> {
    let places = Places::new(page)?;
    let root = editing_host(&page.doc, p.node).or(page.doc.body())?;
    let flow = Flow::new(&page.doc, places.styles, root, &[p]);
    let i = places.step(&flow, flow.marks[0], by, forward, goal);
    Some(flow.point(i))
}

/// The text of the page from `a` to `b`, as copying it gives.
pub(crate) fn text_between(page: &Page, a: Point, b: Point) -> String {
    let Some(styles) = page.styles.as_ref() else {
        return String::new();
    };
    let doc = &page.doc;
    let common = std::iter::once(a.node)
        .chain(doc.composed_ancestors(a.node))
        .find(|&x| x == b.node || doc.composed_ancestors(b.node).any(|y| y == x));
    let Some(root) = common else {
        return String::new();
    };
    let flow = Flow::new(doc, styles, root, &[a, b]);
    flow.text(flow.marks[0], flow.marks[1])
}

fn line_height(cs: &ComputedStyle) -> f32 {
    use cs_css::style::LineHeight;
    match cs.line_height {
        LineHeight::Px(v) => v,
        LineHeight::Number(v) => v * cs.font_size,
        _ => cs.font_size * 1.2,
    }
}
