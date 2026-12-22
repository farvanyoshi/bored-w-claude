//! Where the text of a text field is: its lines, the caret and what is
//! selected. The painter draws from it and the engine finds what is under
//! the pointer with it.

use std::ops::Range;

use cs_css::style::{ComputedStyle, LineHeight, WhiteSpace};
use cs_font::{FontDb, FontSpec, ShapedRun};
use cs_layout::Control;

/// The selection of a text field, as byte offsets into its value, and how
/// far its text is scrolled (CSS px).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FieldMark {
    pub anchor: usize,
    pub caret: usize,
    pub scroll: (f32, f32),
}

impl FieldMark {
    pub fn range(&self) -> Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }
}

struct Line {
    bytes: Range<usize>,
    run: ShapedRun,
}

/// The text of a field as it is laid out, in CSS px from the corner of the
/// field's content box (before scrolling).
pub struct FieldText {
    /// What it shows: the value, or a bullet for each character of it.
    pub shown: String,
    password: Option<Vec<usize>>,
    lines: Vec<Line>,
    pub line_height: f32,
    /// From the top of a line to its baseline.
    pub baseline: f32,
    /// The top of the first line.
    pub top: f32,
    size: (f32, f32),
}

impl FieldText {
    /// None for controls without text to edit. `size` is the content box's.
    pub fn new(
        fonts: &FontDb,
        style: &ComputedStyle,
        control: &Control,
        size: (f32, f32),
    ) -> Option<FieldText> {
        let (value, multiline, hide) = match control {
            Control::Text {
                value,
                password,
                placeholder,
            } => (value, false, *password && !*placeholder),
            Control::TextArea(value) => (value, true, false),
            _ => return None,
        };
        let password = hide.then(|| {
            let ends = std::iter::once(value.len());
            value.char_indices().map(|c| c.0).chain(ends).collect()
        });
        let shown = match hide {
            true => "•".repeat(value.chars().count()),
            false => value.clone(),
        };
        let spec = FontSpec {
            families: (*style.font_family).clone(),
            size: style.font_size,
            weight: style.font_weight,
            italic: style.italic,
        };
        let m = fonts.metrics(&spec);
        let own = m.ascent + m.descent;
        let line_height = match (fonts.grid_line(), style.line_height) {
            (Some(row), _) => row,
            (_, LineHeight::Normal) => (own + m.line_gap).max(style.font_size),
            _ => style.line_height_px(),
        };
        let mut t = FieldText {
            shown,
            password,
            lines: Vec::new(),
            line_height,
            baseline: (line_height - own) / 2.0 + m.ascent,
            top: match multiline {
                true => 0.0,
                false => ((size.1 - line_height) / 2.0).max(0.0),
            },
            size,
        };
        let wrap = multiline && !matches!(style.white_space, WhiteSpace::Pre | WhiteSpace::Nowrap);
        let mut at = 0;
        for line in t.shown.split('\n') {
            let run = fonts.shape(line, &spec);
            if !wrap || run.width <= size.0 {
                t.lines.push(Line {
                    bytes: at..at + line.len(),
                    run,
                });
            } else {
                for part in wrapped(line, &run, size.0) {
                    t.lines.push(Line {
                        run: fonts.shape(&line[part.clone()], &spec),
                        bytes: at + part.start..at + part.end,
                    });
                }
            }
            at += line.len() + 1;
            if !multiline {
                break;
            }
        }
        Some(t)
    }

    /// The lines: their bytes in `shown` and the top of each.
    pub fn lines(&self) -> impl Iterator<Item = (Range<usize>, f32)> + '_ {
        let at = |(i, l): (usize, &Line)| (l.bytes.clone(), self.top + i as f32 * self.line_height);
        self.lines.iter().enumerate().map(at)
    }

    /// A place in the value as one in `shown`, and the other way round.
    pub fn to_shown(&self, at: usize) -> usize {
        match &self.password {
            Some(p) => p.partition_point(|&i| i < at) * '•'.len_utf8(),
            None => at.min(self.shown.len()),
        }
    }

    fn to_value(&self, at: usize) -> usize {
        match &self.password {
            Some(p) => p[(at / '•'.len_utf8()).min(p.len() - 1)],
            None => at,
        }
    }

    /// The line a caret at `at` in `shown` is on: the later one where a line
    /// wraps.
    fn line_of(&self, at: usize) -> usize {
        let after = self.lines.partition_point(|l| l.bytes.start <= at);
        after.saturating_sub(1)
    }

    fn x_in(&self, line: &Line, at: usize) -> f32 {
        let i = at.saturating_sub(line.bytes.start);
        let g = line.run.glyphs.iter().find(|g| g.cluster >= i);
        g.map_or(line.run.width, |g| g.x)
    }

    /// The top left of a caret at `at` in the value.
    pub fn caret(&self, at: usize) -> (f32, f32) {
        let at = self.to_shown(at);
        let i = self.line_of(at);
        let x = self.lines.get(i).map_or(0.0, |l| self.x_in(l, at));
        (x, self.top + i as f32 * self.line_height)
    }

    /// The selected part of the line with bytes `line`, from left to right;
    /// a selected line end is as wide as a space.
    pub fn selected(&self, line: &Range<usize>, sel: &Range<usize>) -> Option<(f32, f32)> {
        let (a, b) = (self.to_shown(sel.start), self.to_shown(sel.end));
        let l = self.lines.iter().find(|l| l.bytes.start == line.start)?;
        if a >= b || b <= line.start && !line.is_empty() || a > line.end || b < line.start {
            return None;
        }
        let x0 = self.x_in(l, a.max(line.start));
        let x1 = self.x_in(l, b.min(line.end));
        let over = b > line.end && self.shown.as_bytes().get(line.end) == Some(&b'\n');
        let x1 = x1 + if over { self.line_height / 4.0 } else { 0.0 };
        (x1 > x0).then_some((x0, x1))
    }

    /// The place in the value under (`x`, `y`).
    pub fn at(&self, x: f32, y: f32) -> usize {
        let i = ((y - self.top) / self.line_height).floor().max(0.0) as usize;
        let i = i.min(self.lines.len().saturating_sub(1));
        self.to_value(self.near(i, x))
    }

    fn near(&self, i: usize, x: f32) -> usize {
        let Some(l) = self.lines.get(i) else { return 0 };
        let g = l.run.glyphs.iter().find(|g| x < g.x + g.advance / 2.0);
        match g {
            Some(g) => l.bytes.start + g.cluster,
            // a caret can't be after the space a wrapped line ends with
            None if self.lines.get(i + 1).map(|n| n.bytes.start) == Some(l.bytes.end) => {
                let last = self.shown[l.bytes.clone()].char_indices().last();
                l.bytes.start + last.map_or(0, |c| c.0)
            }
            None => l.bytes.end,
        }
    }

    /// Where a caret at `at` goes one line up or down, to the column `x`;
    /// None from the first or the last line.
    pub fn line_step(&self, at: usize, down: bool, x: f32) -> Option<usize> {
        let i = self.line_of(self.to_shown(at));
        let to = if down { i + 1 } else { i.checked_sub(1)? };
        self.lines.get(to)?;
        Some(self.to_value(self.near(to, x)))
    }

    /// The start or the end of the line of a caret at `at`.
    pub fn line_edge(&self, at: usize, end: bool) -> usize {
        let i = self.line_of(self.to_shown(at));
        let x = if end { f32::MAX } else { f32::MIN };
        self.to_value(self.near(i, x))
    }

    /// How far to scroll so that a caret at `at` shows, from `from`.
    pub fn reveal(&self, at: usize, from: (f32, f32)) -> (f32, f32) {
        let (x, y) = self.caret(at);
        let (w, h) = self.size;
        let axis =
            |v: f32, len: f32, size: f32, from: f32| from.clamp((v + len - size).clamp(0.0, v), v);
        // (the first line is centred in a field with one line)
        let y = axis(
            y - self.top,
            self.line_height,
            h.max(self.line_height),
            from.1,
        );
        self.limit((axis(x, 2.0, w, from.0), y))
    }

    /// The nearest scroll position to `to` there is.
    pub fn limit(&self, to: (f32, f32)) -> (f32, f32) {
        let widest = self.lines.iter().fold(0.0f32, |w, l| w.max(l.run.width));
        let tall = self.lines.len() as f32 * self.line_height;
        let (w, h) = self.size;
        let max = |need: f32, size: f32| (need - size).max(0.0);
        let x = to.0.clamp(0.0, max(widest + 2.0, w));
        let y = to.1.clamp(0.0, max(tall, h.max(self.line_height)));
        (x, y)
    }
}

/// Break a line that is wider than `width` after its spaces, or anywhere if
/// it has none.
fn wrapped(line: &str, run: &ShapedRun, width: f32) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let (mut start, mut x0) = (0, 0.0);
    let mut space: Option<(usize, f32)> = None;
    for g in &run.glyphs {
        let is_space = line[g.cluster..].starts_with([' ', '\t']);
        if !is_space && g.x + g.advance - x0 > width && g.cluster > start {
            let (at, x) = space.take().unwrap_or((g.cluster, g.x));
            out.push(start..at);
            (start, x0) = (at, x);
            // what goes to the next line can be too wide for it as well
            if g.x + g.advance - x0 > width && g.cluster > start {
                out.push(start..g.cluster);
                (start, x0) = (g.cluster, g.x);
            }
        }
        if is_space {
            space = Some((g.cluster + 1, g.x + g.advance));
        }
    }
    out.push(start..line.len());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// Cells of 10 by 20 px.
    fn field(value: &str, w: f32, h: f32, password: bool) -> FieldText {
        let real = Arc::new(FontDb::from_dirs(&[]));
        let fonts = FontDb::on_grid(10.0, 20.0, |_| 1, real);
        let c = match password {
            true => Control::Text {
                value: value.into(),
                placeholder: false,
                password,
            },
            false => Control::TextArea(value.into()),
        };
        FieldText::new(&fonts, &ComputedStyle::default(), &c, (w, h)).unwrap()
    }

    fn lines(f: &FieldText) -> Vec<&str> {
        f.lines().map(|l| &f.shown[l.0]).collect()
    }

    #[test]
    fn lines_wrap_and_carets_follow() {
        let f = field("one two three\n\nabcdefghijk", 80.0, 40.0, false);
        assert_eq!(lines(&f), ["one two ", "three", "", "abcdefgh", "ijk"]);
        assert_eq!(f.caret(7), (70.0, 0.0));
        assert_eq!(f.caret(8), (0.0, 20.0));
        assert_eq!(f.caret(13), (50.0, 20.0));
        assert_eq!(f.caret(14), (0.0, 40.0));
        assert_eq!(f.at(24.0, 25.0), 10);
        assert_eq!(f.at(500.0, 5.0), 7);
        assert_eq!(f.at(500.0, 500.0), 26);
        assert_eq!(f.line_step(10, false, 20.0), Some(2));
        assert_eq!(f.line_step(2, false, 20.0), None);
        assert_eq!(f.line_step(10, true, 20.0), Some(14));
        assert_eq!((f.line_edge(10, false), f.line_edge(10, true)), (8, 13));
        assert_eq!(f.selected(&(0..8), &(4..10)), Some((40.0, 80.0)));
        assert_eq!(f.selected(&(8..13), &(4..10)), Some((0.0, 20.0)));
        assert_eq!(f.selected(&(14..14), &(4..20)), Some((0.0, 5.0)));
        assert_eq!(f.selected(&(15..23), &(4..10)), None);
        // two of the five lines show
        assert_eq!(f.reveal(26, (0.0, 0.0)), (0.0, 60.0));
        assert_eq!(f.reveal(14, (0.0, 60.0)), (0.0, 40.0));
        assert_eq!(f.reveal(14, (0.0, 30.0)), (0.0, 30.0));
        assert_eq!(f.reveal(0, (0.0, 60.0)), (0.0, 0.0));
    }

    #[test]
    fn passwords_show_bullets() {
        let f = field("pässword", 50.0, 20.0, true);
        assert_eq!(f.shown, "••••••••");
        assert_eq!(f.caret(3), (20.0, 0.0));
        assert_eq!(f.at(21.0, 0.0), 3);
        assert_eq!(f.reveal(9, (0.0, 0.0)), (32.0, 0.0));
        assert_eq!(f.reveal(4, (32.0, 0.0)), (30.0, 0.0));
    }
}
