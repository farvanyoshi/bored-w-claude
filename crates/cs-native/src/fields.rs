//! The selection in text fields, and undoing what was typed there. Fields
//! are changed by the user (`tab/editing.rs`) and by scripts
//! (`js/ranges.rs`).

use std::collections::HashMap;
use std::ops::Range;

use cs_dom::{byte_at, utf16_len, NodeId};
use cs_font::FontDb;
use cs_layout::{FragKind, Fragment};
use cs_paint::{FieldMark, FieldText};

use crate::page::{value_of, Page};
use crate::selection::corner;

/// How many changes to a field can be undone, and how much text they hold.
const MAX_UNDO: usize = 200;
const MAX_UNDO_BYTES: usize = 1 << 20;

struct State {
    value: String,
    mark: FieldMark,
}

#[derive(Default)]
struct History {
    past: Vec<State>,
    future: Vec<State>,
    /// Where the caret was after the last typed character: typing goes on
    /// there as one change.
    typed: Option<usize>,
}

#[derive(Default)]
pub(crate) struct Fields {
    pub marks: HashMap<NodeId, FieldMark>,
    undo: HashMap<NodeId, History>,
    /// The caret last scrolled into view: field, place, length of the value.
    shown: Option<(NodeId, usize, usize)>,
}

/// The selection in a field, on character boundaries of its value.
pub(crate) fn mark(page: &Page, n: NodeId) -> FieldMark {
    let mut m = page.fields.marks.get(&n).copied().unwrap_or_default();
    if m.anchor != 0 || m.caret != 0 {
        let v = value_of(&page.doc, n);
        m.anchor = floor(&v, m.anchor);
        m.caret = floor(&v, m.caret);
    }
    m
}

fn floor(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Select from `anchor` to `caret` in a field.
pub(crate) fn select(page: &mut Page, n: NodeId, anchor: usize, caret: usize) {
    let m = page.fields.marks.entry(n).or_default();
    (m.anchor, m.caret) = (anchor, caret);
    page.paint_dirty = true;
}

/// The selection as scripts see it: start, end, and is it backward?
pub(crate) fn utf16(page: &Page, n: NodeId) -> (usize, usize, bool) {
    let m = mark(page, n);
    if m.anchor == 0 && m.caret == 0 {
        return (0, 0, false);
    }
    let v = value_of(&page.doc, n);
    let r = m.range();
    let start = utf16_len(&v[..r.start]);
    (start, start + utf16_len(&v[r.clone()]), m.caret < m.anchor)
}

/// Select from `a` to `b` (UTF-16 units); did that change anything?
pub(crate) fn set_utf16(page: &mut Page, n: NodeId, a: usize, b: usize, back: bool) -> bool {
    let v = value_of(&page.doc, n);
    let b = byte_at(&v, b);
    let a = byte_at(&v, a).min(b);
    let (anchor, caret) = if back { (b, a) } else { (a, b) };
    let old = mark(page, n);
    let changed = (old.anchor, old.caret) != (anchor, caret);
    if changed {
        select(page, n, anchor, caret);
    }
    changed
}

/// A script is about to set the value: the caret goes to its end.
pub(crate) fn value_set(page: &mut Page, n: NodeId, new: &str) {
    if value_of(&page.doc, n) != new {
        select(page, n, new.len(), new.len());
        page.fields.undo.remove(&n);
    }
}

/// Remember the state of a field before the user changes it. `typing` ones
/// that go on where the last one stopped are undone together.
pub(crate) fn remember(page: &mut Page, n: NodeId, typing: bool) {
    let state = State {
        value: value_of(&page.doc, n),
        mark: mark(page, n),
    };
    let h = page.fields.undo.entry(n).or_default();
    h.future.clear();
    let goes_on = typing && h.typed == Some(state.mark.caret) && state.mark.range().is_empty();
    if !goes_on {
        h.past.push(state);
        let mut bytes: usize = h.past.iter().map(|s| s.value.len()).sum();
        while h.past.len() > MAX_UNDO || bytes > MAX_UNDO_BYTES && !h.past.is_empty() {
            bytes -= h.past.remove(0).value.len();
        }
    }
    h.typed = None;
}

/// The user typed up to `caret`.
pub(crate) fn typed(page: &mut Page, n: NodeId, caret: usize) {
    if let Some(h) = page.fields.undo.get_mut(&n) {
        h.typed = Some(caret);
    }
}

/// The value and the selection before the last change (or after the one
/// undone last).
pub(crate) fn undo(page: &mut Page, n: NodeId, redo: bool) -> Option<(String, FieldMark)> {
    let now = State {
        value: value_of(&page.doc, n),
        mark: mark(page, n),
    };
    let h = page.fields.undo.get_mut(&n)?;
    h.typed = None;
    let (from, to) = match redo {
        true => (&mut h.future, &mut h.past),
        false => (&mut h.past, &mut h.future),
    };
    let s = from.pop()?;
    to.push(now);
    Some((s.value, s.mark))
}

fn find(f: &Fragment, n: NodeId) -> Option<&Fragment> {
    if f.node == Some(n) && matches!(f.kind, FragKind::Control(_)) {
        return Some(f);
    }
    f.children.iter().find_map(|c| find(c, n))
}

/// The text of a field as it is laid out, and the top left corner of the
/// field's content in the document.
pub(crate) fn text(page: &Page, fonts: &FontDb, n: NodeId) -> Option<(FieldText, f32, f32)> {
    let f = find(page.layout.root.as_ref()?, n)?;
    let FragKind::Control(c) = &f.kind else {
        return None;
    };
    let b = f.content_box();
    let t = FieldText::new(fonts, &f.style, c, (b.w, b.h))?;
    let (x, y) = corner(&page.layout, (page.scroll_x, page.scroll_y), n)?;
    Some((t, x, y))
}

/// Scroll the text of `n` so that its caret shows, if the caret moved.
pub(crate) fn reveal(page: &mut Page, fonts: &FontDb, n: NodeId) {
    let m = mark(page, n);
    let now = (n, m.caret, value_of(&page.doc, n).len());
    if page.fields.shown == Some(now) {
        return;
    }
    if let Some((t, ..)) = text(page, fonts, n) {
        page.fields.shown = Some(now);
        page.fields.marks.entry(n).or_default().scroll = t.reveal(m.caret, m.scroll);
    }
}

/// Scroll the text of a field; false when it can't go that way.
pub(crate) fn scroll(page: &mut Page, fonts: &FontDb, n: NodeId, dx: f32, dy: f32) -> bool {
    let from = mark(page, n).scroll;
    let Some((t, ..)) = text(page, fonts, n) else {
        return false;
    };
    let to = t.limit((from.0 + dx, from.1 + dy));
    if to == t.limit(from) {
        return false;
    }
    page.fields.marks.entry(n).or_default().scroll = to;
    page.paint_dirty = true;
    true
}

/// The word (or spaces, or signs) of `v` around `at`.
pub(crate) fn word(v: &str, at: usize) -> Range<usize> {
    let kind = |c: char| match c {
        '\n' => 0,
        c if c.is_whitespace() => 1,
        c if c.is_alphanumeric() || c == '_' || c == '\'' => 2,
        _ => 3,
    };
    let Some(k) = v[at..].chars().next().map(kind) else {
        return at..at;
    };
    if k == 0 {
        return at..at;
    }
    let back = v[..at].chars().rev().take_while(|&c| kind(c) == k);
    let fore = v[at..].chars().take_while(|&c| kind(c) == k);
    let (a, b): (usize, usize) = (
        back.map(char::len_utf8).sum(),
        fore.map(char::len_utf8).sum(),
    );
    at - a..at + b
}

/// Where a step by a word from `at` ends: at the end of the next word, or
/// at the start of the one before.
pub(crate) fn word_step(v: &str, at: usize, forward: bool) -> usize {
    let part = |c: char| c.is_alphanumeric() || c == '_';
    let len = |s: usize, c: char| s + c.len_utf8();
    if forward {
        let rest = &v[at..];
        let gap = rest.chars().take_while(|&c| !part(c)).fold(0, len);
        let word = rest[gap..].chars().take_while(|&c| part(c)).fold(0, len);
        return at + gap + word;
    }
    let before = &v[..at];
    let gap = before.chars().rev().take_while(|&c| !part(c)).fold(0, len);
    let word = before[..at - gap].chars().rev().take_while(|&c| part(c));
    at - gap - word.fold(0, len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words() {
        let v = "one two-three  é4.\nx";
        assert_eq!(&v[word(v, 5)], "two");
        assert_eq!(&v[word(v, 7)], "-");
        assert_eq!(&v[word(v, 13)], "  ");
        assert_eq!(&v[word(v, 15)], "é4");
        assert_eq!(word(v, 19), 19..19);
        assert_eq!(word(v, v.len()), v.len()..v.len());
        let steps = |mut at: usize, forward: bool| {
            std::iter::from_fn(|| {
                let to = word_step(v, at, forward);
                (to != at).then(|| {
                    at = to;
                    to
                })
            })
            .collect::<Vec<_>>()
        };
        assert_eq!(steps(0, true), [3, 7, 13, 18, 21]);
        assert_eq!(steps(21, false), [20, 15, 8, 4, 0]);
    }
}
