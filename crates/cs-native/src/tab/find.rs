//! The text find-in-page searches: the laid-out fragments of each block
//! joined, so that a phrase matches across elements and line wraps.

use cs_css::style::Float;
use cs_layout::{FragKind, Fragment, Rect};

/// How a character compares: case and the kind of space don't matter.
pub(super) fn fold(c: char) -> impl Iterator<Item = char> {
    if c == '\u{a0}' { ' ' } else { c }.to_lowercase()
}

#[derive(Default)]
pub(super) struct FindText<'a> {
    text: String,
    /// The fragments in `text`: where each starts and ends.
    parts: Vec<(usize, usize, &'a Fragment)>,
}

impl<'a> FindText<'a> {
    /// Add the text under `f`, searching each block as it ends.
    pub fn collect(&mut self, f: &'a Fragment, fixed: bool, q: &str, out: &mut Vec<Vec<Rect>>) {
        let fixed = fixed || f.fixed;
        match &f.kind {
            FragKind::Text { text, before, .. } if !fixed && f.style.visible => {
                cs_mem::check_grow(text.len().saturating_mul(4));
                if let Some(c) = *before {
                    if !self.text.ends_with(c) {
                        self.text.push(c);
                    }
                }
                let start = self.text.len();
                self.text.extend(text.chars().flat_map(fold));
                self.parts.push((start, self.text.len(), f));
            }
            FragKind::Box if f.style.float != Float::None || f.positioned => {
                // out of flow: the surrounding phrase goes on past it
                let mut own = FindText::default();
                for c in &f.children {
                    own.collect(c, fixed, q, out);
                }
                own.search(q, out);
                return;
            }
            FragKind::Box => self.search(q, out),
            _ => {}
        }
        for c in &f.children {
            self.collect(c, fixed, q, out);
        }
        if matches!(f.kind, FragKind::Box) {
            self.search(q, out);
        }
    }

    /// Find `q` in the text so far, then start over.
    pub fn search(&mut self, q: &str, out: &mut Vec<Vec<Rect>>) {
        let mut first = 0;
        for (a, m) in self.text.match_indices(q) {
            let b = a + m.len();
            while self.parts.get(first).is_some_and(|p| p.1 <= a) {
                first += 1;
            }
            let rects: Vec<Rect> = self.parts[first..]
                .iter()
                .take_while(|p| p.0 < b)
                .map(|&(start, end, f)| part_rect(f, a.max(start) - start, b.min(end) - start))
                .collect();
            if !rects.is_empty() {
                out.push(rects);
            }
        }
        self.text.clear();
        self.parts.clear();
    }
}

/// The area of bytes `a..b` of a text fragment's folded text.
fn part_rect(f: &Fragment, a: usize, b: usize) -> Rect {
    let FragKind::Text { run, text, .. } = &f.kind else {
        return f.rect;
    };
    // folding can change a character's length
    let original = |at: usize| {
        let mut folded = 0;
        for (i, c) in text.char_indices() {
            if folded >= at {
                return i;
            }
            folded += fold(c).map(char::len_utf8).sum::<usize>();
        }
        text.len()
    };
    let base = run.glyphs.first().map(|g| g.cluster).unwrap_or(0);
    let x_at = |i: usize| {
        run.glyphs
            .iter()
            .find(|g| g.cluster - base >= i)
            .map(|g| if run.rtl { g.x + g.advance } else { g.x })
            .unwrap_or(if run.rtl { 0.0 } else { run.width })
    };
    let (x0, x1) = (x_at(original(a)), x_at(original(b)));
    let (x0, x1) = (x0.min(x1), x0.max(x1));
    Rect::new(f.rect.x + x0, f.rect.y, (x1 - x0).max(1.0), f.rect.h)
}
