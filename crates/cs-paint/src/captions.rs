//! Subtitles and captions over a video, placed as WebVTT says: lines of
//! white text on dark ground that keep out of each other's way.

use cs_font::{linebreak, FontSpec};
use cs_gfx::{Color, RectF};

use crate::text_mode::Look;
use crate::Painter;

/// Something written over a video.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Caption {
    pub lines: Vec<Vec<CaptionRun>>,
    /// Its left edge and its width, as parts of the picture's.
    pub left: f32,
    pub width: f32,
    /// Where the lines are in it: 0 at the left, 1 at the right.
    pub align: f32,
    pub line: CaptionLine,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CaptionLine {
    /// The first line of text goes there, counted from 0 at the top or -1
    /// at the bottom.
    Row(i32),
    /// So far down the picture (0 to 1) is this part of the caption (0 its
    /// top, 1 its bottom).
    At(f32, f32),
}

impl Default for CaptionLine {
    fn default() -> CaptionLine {
        CaptionLine::Row(-1)
    }
}

/// Text that looks the same.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CaptionRun {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

/// Lines no wider than `room`, broken between words if possible, and their
/// widths. `measure` says how wide a text is.
fn wrap(
    lines: &[Vec<CaptionRun>],
    room: f32,
    mut measure: impl FnMut(&CaptionRun, &str) -> f32,
) -> Vec<(Vec<CaptionRun>, f32)> {
    let mut out = Vec::new();
    for line in lines {
        let (mut now, mut width): (Vec<CaptionRun>, f32) = (Vec::new(), 0.0);
        for run in line {
            let ends = linebreak::breaks(&run.text, Default::default());
            let mut from = 0;
            for to in ends.into_iter().chain([run.text.len()]) {
                let word = &run.text[from..to];
                from = to;
                let bare = measure(run, word.trim_end());
                let mut pieces = vec![word];
                if width + bare > room {
                    if !now.is_empty() {
                        out.push(std::mem::take(&mut now));
                        width = 0.0;
                    }
                    if bare > room {
                        pieces = word.split_inclusive(|_| true).collect();
                    }
                }
                for piece in pieces {
                    let w = measure(run, piece);
                    let bare = measure(run, piece.trim_end());
                    if width + bare > room && !now.is_empty() && !piece.trim_end().is_empty() {
                        out.push(std::mem::take(&mut now));
                        width = 0.0;
                    }
                    width += w;
                    match now.last_mut() {
                        Some(r)
                            if (r.bold, r.italic, r.underline)
                                == (run.bold, run.italic, run.underline) =>
                        {
                            r.text += piece
                        }
                        _ => now.push(CaptionRun {
                            text: piece.to_string(),
                            ..run.clone()
                        }),
                    }
                }
            }
        }
        if !now.is_empty() {
            out.push(now);
        }
    }
    let mut measured = |mut line: Vec<CaptionRun>| {
        if let Some(last) = line.last_mut() {
            last.text.truncate(last.text.trim_end().len());
        }
        let width = line.iter().map(|r| measure(r, &r.text)).sum();
        (line, width)
    };
    out.into_iter().map(&mut measured).collect()
}

/// The top of a caption `h` high with lines `row` high in a picture
/// `whole` high, out of the way of the others (top, bottom).
fn top(line: CaptionLine, h: f32, row: f32, whole: f32, others: &[(f32, f32)]) -> f32 {
    let (mut y, up) = match line {
        CaptionLine::Row(n) if n < 0 => (whole + n as f32 * row, true),
        CaptionLine::Row(n) => (n as f32 * row, false),
        CaptionLine::At(at, part) => (at * whole - part * h, at > 0.5),
    };
    y = y.min(whole - h).max(0.0);
    // (each step passes one of them)
    for _ in others {
        let Some(o) = others.iter().find(|o| y < o.1 - 0.5 && y + h > o.0 + 0.5) else {
            break;
        };
        let next = if up { o.0 - h } else { o.1 };
        if next < 0.0 || next + h > whole {
            break; // no room: over it
        }
        y = next;
    }
    y
}

impl Painter<'_, '_> {
    /// Write `captions` over the picture in `r`.
    pub(crate) fn captions(&mut self, captions: &[Caption], r: RectF, alpha: f32) {
        let ink = |r, g, b, a: f32| Color::rgba(r, g, b, (a * alpha) as u8);
        let (ground, white) = (ink(8, 8, 8, 190.0), ink(255, 255, 255, 255.0));
        let cell = self.cell();
        let sc = self.o.scale;
        let spec = |run: &CaptionRun| FontSpec {
            families: vec!["sans-serif".into()],
            size: (r.h * 0.05).clamp(12.0 * sc, 48.0 * sc),
            weight: if run.bold { 700 } else { 400 },
            italic: run.italic,
            ..FontSpec::default()
        };
        let m = self.o.fonts.metrics(&spec(&CaptionRun::default()));
        let row = cell.map_or((m.ascent + m.descent).ceil(), |(_, h)| h);
        let pad = cell.map_or(row * 0.25, |(w, _)| w);
        let mut taken: Vec<(f32, f32)> = Vec::new();
        for c in captions {
            let room = (r.w * c.width.clamp(0.1, 1.0) - 2.0 * pad).max(row);
            let fonts = self.o.fonts;
            let lines = wrap(&c.lines, room, |run, s| match cell {
                Some((w, _)) => self.columns(s) as f32 * w,
                None => fonts.measure(s, &spec(run)),
            });
            if lines.is_empty() {
                continue;
            }
            let h = row * lines.len() as f32;
            let y = top(c.line, h, row, r.h, &taken);
            taken.push((y, y + h));
            for (i, (runs, w)) in lines.iter().enumerate() {
                let free = room - w;
                let mut x = r.x + r.w * c.left + pad + (free * c.align).max(0.0);
                x = x.min(r.right() - pad - w).max(r.x + pad);
                let y = (r.y + y).round() + i as f32 * row;
                if let Some((cw, _)) = cell {
                    x = (x / cw).round() * cw;
                }
                let back = RectF::new(x - pad, y, w + 2.0 * pad, row);
                self.canvas.fill_rect(back, ground);
                // a line of Hebrew, say, goes on to the left
                let text = runs.iter().flat_map(|r| r.text.chars());
                let leftwards = first_direction(text) == Some(true);
                let mut order: Vec<&CaptionRun> = runs.iter().collect();
                if leftwards {
                    order.reverse();
                }
                for run in order {
                    if let Some((cw, _)) = cell {
                        let look = Look {
                            bold: run.bold,
                            italic: run.italic,
                            underline: run.underline,
                            ..Look::default()
                        };
                        self.put_text(&run.text, x, y, white, look);
                        x += self.columns(&run.text) as f32 * cw;
                        continue;
                    }
                    let spec = spec(run);
                    let base = y + m.ascent;
                    let glyphs = fonts.shape_line(&run.text, &spec, leftwards);
                    let w = glyphs.width;
                    self.canvas.draw_run(fonts, &glyphs, &spec, x, base, white);
                    if run.underline {
                        let thin = (row * 0.06).max(1.0);
                        let line = RectF::new(x, base + 2.0 * thin, w, thin);
                        self.canvas.fill_rect(line, white);
                    }
                    x += w;
                }
            }
        }
    }
}

/// Is the first letter of a script that goes to the left?
fn first_direction(mut text: impl Iterator<Item = char>) -> Option<bool> {
    let c = text.find(|c| c.is_alphabetic())?;
    Some(matches!(c, '\u{590}'..='\u{8ff}' | '\u{fb1d}'..='\u{fdff}' | '\u{fe70}'..='\u{feff}'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(text: &str, bold: bool) -> CaptionRun {
        CaptionRun {
            text: text.into(),
            bold,
            ..CaptionRun::default()
        }
    }

    #[test]
    fn long_lines_are_broken() {
        let broken = |lines: &[Vec<CaptionRun>], room| -> Vec<String> {
            let lines = wrap(lines, room, |_, s| s.chars().count() as f32);
            let text = |l: Vec<CaptionRun>| l.into_iter().map(|r| r.text).collect::<String>();
            lines.into_iter().map(|l| text(l.0)).collect()
        };
        let two = [vec![run("one two three", false)], vec![run("four", false)]];
        assert_eq!(broken(&two, 100.0), ["one two three", "four"]);
        assert_eq!(broken(&two, 7.0), ["one two", "three", "four"]);
        let mixed = [vec![run("one ", false), run("two", true), run(" x", false)]];
        assert_eq!(broken(&mixed, 7.0), ["one two", "x"]);
        assert_eq!(
            broken(&[vec![run("abcdefgh ij", false)]], 3.0),
            ["abc", "def", "gh", "ij"]
        );
        assert_eq!(broken(&[vec![], vec![run("a", false)]], 0.0), ["a"]);
    }

    #[test]
    fn they_make_way() {
        use CaptionLine::*;
        assert_eq!(top(Row(-1), 20.0, 10.0, 100.0, &[]), 80.0);
        assert_eq!(top(Row(-1), 10.0, 10.0, 100.0, &[(80.0, 100.0)]), 70.0);
        assert_eq!(top(Row(0), 10.0, 10.0, 100.0, &[(0.0, 20.0)]), 20.0);
        assert_eq!(top(At(0.5, 0.5), 20.0, 10.0, 100.0, &[]), 40.0);
        assert_eq!(top(Row(i32::MIN), 500.0, 10.0, 100.0, &[(0.0, 9.0)]), 0.0);
    }
}
