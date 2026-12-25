//! Text mode: page text reported as [`TextRun`]s instead of being drawn,
//! for terminals without graphics.
//!
//! What is painted later may cover text or tint it. To know, each character
//! leaves one pixel of its colour in the frame, with [`MARK`] in the alpha
//! channel. Translucent painting blends that pixel like any other and
//! leaves the alpha alone; opaque painting resets the alpha. At the end the
//! marked pixels that remain are the visible characters, in the colours
//! they have, and each is replaced by the background beside it.

use cs_api::{Frame, TextCells, TextRun};
use cs_font::arabic::visual_line;
use cs_gfx::{Color, RectF};
use cs_layout::{Control, FragKind, Fragment};

use crate::{FieldText, Painter, St};

/// The alpha of a pixel that marks a character (all others are 255).
const MARK: u8 = 254;

/// Characters written on one line, and where their marks are.
struct Line {
    /// Position and style; `text` is all the characters.
    run: TextRun,
    marks: Vec<Mark>,
}

struct Mark {
    /// Byte offset in the line's text.
    at: usize,
    /// Cells from the start of the line.
    col: usize,
    /// The marked pixel's byte offset in the frame; `None` if clipped.
    pixel: Option<usize>,
}

pub(crate) struct TextSink {
    cells: TextCells,
    lines: Vec<Line>,
}

impl TextSink {
    pub fn new(cells: TextCells) -> TextSink {
        TextSink {
            cells,
            lines: Vec::new(),
        }
    }

    /// The visible text; takes the marks out of `frame`.
    pub fn finish(self, frame: &mut Frame) -> Vec<TextRun> {
        let clip = frame.bounds();
        let cw = self.cells.width as f32;
        let px = &mut frame.pixels;
        let mut out: Vec<TextRun> = Vec::new();
        for l in &self.lines {
            // does the next visible character continue the last run?
            let mut open = false;
            for (i, m) in l.marks.iter().enumerate() {
                let Some(p) = m.pixel.filter(|&p| px[p + 3] == MARK) else {
                    open = false;
                    continue;
                };
                let color = [px[p], px[p + 1], px[p + 2], 255];
                let end = l.marks.get(i + 1).map_or(l.run.text.len(), |n| n.at);
                let text = &l.run.text[m.at..end];
                match out.last_mut() {
                    Some(r) if open && r.color == color => r.text.push_str(text),
                    _ => out.push(TextRun {
                        x: l.run.x + m.col as f32 * cw,
                        text: text.to_string(),
                        color,
                        clip,
                        ..l.run.clone()
                    }),
                }
                open = true;
            }
        }
        let stride = clip.w as usize * 4;
        for p in self.lines.iter().flat_map(|l| &l.marks) {
            let Some(p) = p.pixel.filter(|&p| px[p + 3] == MARK) else {
                continue;
            };
            let right = p % stride + 4 < stride && px[p + 7] != MARK;
            let from = if right {
                p + 4
            } else {
                p - 4 * usize::from(p % stride >= 4)
            };
            px.copy_within(from..from + 3, p);
            px[p + 3] = 255;
        }
        out
    }
}

/// How to show some text.
#[derive(Clone, Copy, Default)]
pub(crate) struct Look {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub reverse: bool,
}

impl Look {
    pub fn of(f: &Fragment) -> Look {
        Look {
            bold: f.style.font_weight >= 600,
            italic: f.style.italic,
            ..Look::default()
        }
    }
}

/// Does `f` contain text?
pub(crate) fn has_text(f: &Fragment) -> bool {
    matches!(f.kind, FragKind::Text { .. } | FragKind::Marker { .. })
        || f.children.iter().any(has_text)
}

impl Painter<'_, '_> {
    /// In text mode, a cell's size in device pixels.
    pub(crate) fn cell(&self) -> Option<(f32, f32)> {
        self.text
            .as_ref()
            .map(|t| (t.cells.width as f32, t.cells.height as f32))
    }

    /// Text mode: show `text` with its first cell at (`x`, `y`) (device
    /// pixels) in `c`.
    pub(crate) fn put_text(&mut self, text: &str, x: f32, y: f32, c: Color, look: Look) {
        let Some(sink) = &mut self.text else { return };
        if c.a == 0 || !x.is_finite() || !y.is_finite() {
            return;
        }
        let (cw, ch) = (sink.cells.width as f32, sink.cells.height as f32);
        let clip = self.canvas.clip();
        let my = (y + ch / 2.0).floor();
        let row = my >= clip.y as f32 && my < clip.bottom() as f32;
        let mut marks = Vec::new();
        let mut col = 0;
        for (at, chr) in text.char_indices() {
            let w = (sink.cells.char_width)(chr);
            if w == 0 {
                continue; // goes with the character before it
            }
            let mx = (x + (col as f32 + w as f32 / 2.0) * cw).floor();
            let inside = row && mx >= clip.x as f32 && mx < clip.right() as f32;
            let pixel = inside.then(|| {
                self.canvas.fill_rect(RectF::new(mx, my, 1.0, 1.0), c);
                let frame = &mut *self.canvas.frame;
                let p = (my as usize * frame.width as usize + mx as usize) * 4;
                frame.pixels[p + 3] = MARK;
                p
            });
            marks.push(Mark { at, col, pixel });
            col += w;
        }
        if marks.iter().any(|m| m.pixel.is_some()) {
            sink.lines.push(Line {
                run: TextRun {
                    x,
                    y,
                    text: text.to_string(),
                    bold: look.bold,
                    italic: look.italic,
                    underline: look.underline,
                    strike: look.strike,
                    reverse: look.reverse,
                    ..TextRun::default()
                },
                marks,
            });
        }
    }

    /// Text mode: [`Painter::put_text`] with the parts in `sel`, in pixels
    /// from its start, in swapped colours.
    pub(crate) fn put_selected(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        c: Color,
        look: Look,
        sel: &[(f32, f32)],
    ) {
        let Some((cw, _)) = self.cell().filter(|_| !sel.is_empty()) else {
            return self.put_text(text, x, y, c, look);
        };
        let col = |v: f32| (v / cw).round().max(0.0) as usize;
        // where column `to` is, and which one that is
        let cut = |p: &Self, to: usize| {
            let mut at = 0;
            for (i, ch) in text.char_indices() {
                let w = p.columns(ch.encode_utf8(&mut [0; 4]));
                if at + w > to {
                    return (i, at);
                }
                at += w;
            }
            (text.len(), at)
        };
        let on = Look {
            reverse: true,
            ..look
        };
        let ends = (text.len(), 0);
        let mut parts = Vec::with_capacity(sel.len() * 2 + 1);
        let mut from = (0, 0);
        for &(a, b) in sel {
            let (a, b) = (cut(self, col(a)), cut(self, col(b)));
            parts.extend([(from, a, look), (a, b, on)]);
            from = b;
        }
        parts.push((from, ends, look));
        for (from, to, look) in parts {
            if from.0 < to.0 {
                self.put_text(&text[from.0..to.0], x + from.1 as f32 * cw, y, c, look);
            }
        }
    }

    /// The caret over what is in the cell at `x`, `y`.
    pub(crate) fn put_cursor(&mut self, x: f32, y: f32, c: Color) {
        let Some((cw, ch)) = self.cell() else { return };
        let Some(sink) = &self.text else { return };
        let on = sink.lines.iter().rev().find_map(|l| {
            let r = &l.run;
            let i = ((x - r.x) / cw).round();
            let m = l.marks.iter().find(|m| m.col as f32 == i);
            let m = m.filter(|_| r.y <= y && y < r.y + ch)?;
            let c = r.text[m.at..].chars().next()?;
            Some((c, r.x + i * cw, r.y))
        });
        let (under, x, y) = on.unwrap_or((' ', x, y - ch / 2.0));
        let look = Look {
            reverse: true,
            ..Look::default()
        };
        self.put_text(&under.to_string(), x, y, c, look);
    }

    pub(crate) fn columns(&self, s: &str) -> usize {
        let Some(t) = &self.text else { return 0 };
        s.chars().map(t.cells.char_width).sum()
    }

    /// Text mode: a form control made of characters. False for the ones
    /// that are drawn (sliders, meters, colours).
    pub(crate) fn text_control(&mut self, f: &Fragment, c: &Control, cb: RectF, st: St) -> bool {
        let Some((cw, ch)) = self.cell() else {
            return false;
        };
        let color = crate::col(f.style.color, st.alpha);
        let look = Look::of(f);
        let y = cb.y + (cb.h - ch) / 2.0;
        let symbol = |p: &mut Self, s: &str| {
            let r = p.dev(f.rect, st.fixed);
            // on the row of the text beside it: these boxes stand on the
            // baseline, with a margin of 3 px
            let bottom = r.bottom() + 2.0 * p.o.scale;
            let (x, y) = (r.x + (r.w - cw) / 2.0, bottom - ch * 0.75);
            p.put_text(s, x, y, color, look);
        };
        match c {
            Control::Text { placeholder, .. } => {
                let tc = if *placeholder {
                    Color::rgba(117, 117, 117, color.a)
                } else {
                    color
                };
                // underlined, so that an empty field can be seen
                let field = Look {
                    underline: true,
                    ..look
                };
                self.text_field(f, c, cb, (tc, color), field);
            }
            Control::Button(label) => {
                let label = visual_line(label, f.style.rtl);
                let w = self.columns(&label) as f32 * cw;
                self.put_text(&label, cb.x + (cb.w - w) / 2.0, y, color, look);
            }
            Control::List { rows, size } => {
                let row = cb.h / (*size).max(1) as f32;
                self.canvas.push_clip(cb.round_out());
                for (i, (label, on)) in rows.iter().enumerate() {
                    let mark = if *on { "✓ " } else { "  " };
                    let top = cb.y + row * i as f32;
                    self.put_text(&format!("{mark}{label}"), cb.x, top, color, look);
                }
                self.canvas.pop_clip();
            }
            Control::Select(label) => {
                self.canvas.push_clip(cb.round_out());
                let label = visual_line(label, f.style.rtl);
                let (x, arrow) = match f.style.rtl {
                    true => (cb.right() - self.columns(&label) as f32 * cw, cb.x),
                    false => (cb.x, cb.right() - cw),
                };
                self.put_text(&label, x, y, color, look);
                self.put_text("▾", arrow, y, color, look);
                self.canvas.pop_clip();
            }
            Control::TextArea(_) => self.text_field(f, c, cb, (color, color), look),
            Control::Checkbox(on) => symbol(self, if *on { "☑" } else { "☐" }),
            Control::Radio(on) => symbol(self, if *on { "◉" } else { "○" }),
            _ => return false,
        }
        true
    }

    /// Text mode: a text field, with its selection and caret; `colors` are
    /// the text's and the caret's.
    fn text_field(
        &mut self,
        f: &Fragment,
        c: &Control,
        cb: RectF,
        colors: (Color, Color),
        look: Look,
    ) {
        let Some((cw, ch)) = self.cell() else { return };
        let (s, b) = (self.o.scale, f.content_box());
        let Some(t) = FieldText::new(self.o.fonts, &f.style, c, (b.w, b.h)) else {
            return;
        };
        let m = self.field_mark(f, &t);
        let cells = |v: f32| (v * s / cw).ceil() * cw;
        let (x, mut y) = (cb.x - cells(m.scroll.0), cb.y - m.scroll.1 * s);
        let one = matches!(c, Control::Text { .. });
        if one {
            y = cb.y + (cb.h - ch) / 2.0 - t.top * s;
        }
        self.canvas.push_clip(cb.round_out());
        for (line, (left, top)) in t.lines() {
            let top = y + top * s;
            if top > cb.bottom() || top + ch < cb.y {
                continue;
            }
            let sel = t.selected(&line, &m.range());
            // on whole cells, after spaces if it does not start on the left
            let left = (left * s / cw).round();
            let lead = if one { left.clamp(0.0, 1000.0) } else { 0.0 };
            let x = x + (left - lead) * cw;
            let from = (left - lead) * cw;
            let sel: Vec<_> = (sel.iter())
                .map(|p| (p.0 * s - from, p.1 * s - from))
                .collect();
            let mut text = " ".repeat(lead as usize) + &visual_line(&t.shown[line], t.rtl);
            if one {
                let width = ((cb.w + cb.x - x) / cw).round().clamp(1.0, 1000.0) as usize;
                let pad = width.saturating_sub(self.columns(&text));
                text.extend(std::iter::repeat_n(' ', pad));
            }
            self.put_selected(&text, x, top, colors.0, look, &sel);
        }
        if self.o.focus.is_some() && f.node == self.o.focus && m.anchor == m.caret {
            let (cx, top) = t.caret(m.caret);
            self.put_cursor(x + cx * s, y + top * s + ch / 2.0, colors.1);
        }
        self.canvas.pop_clip();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use cs_api::{Frame, TextCells, TextRun};
    use cs_font::FontDb;

    use crate::PaintOptions;

    const CELLS: TextCells = TextCells {
        width: 8,
        height: 16,
        char_width: |c| match c {
            '\u{AD}' => 0,
            '\u{2e81}'.. => 2,
            _ => 1,
        },
    };

    fn runs(html: &str) -> (Vec<TextRun>, Frame) {
        let real = Arc::new(FontDb::from_dirs(&[]));
        let fonts = FontDb::on_grid(8.0, 16.0, CELLS.char_width, real);
        let doc = cs_html::parse_document(html, false);
        let media = cs_css::MediaContext {
            width: 400.0,
            height: 200.0,
            dpr: 1.0,
            dark: false,
        };
        let styles = cs_css::Cascade::new().compute(&doc, &media, &Default::default());
        let layout = cs_layout::layout(
            &doc,
            &styles,
            &fonts,
            &|_| cs_layout::ImageState::Broken,
            400.0,
            200.0,
        );
        let mut frame = Frame::new(400, 200);
        let o = PaintOptions {
            frames: None,
            media: &|_| None,
            fonts: &fonts,
            scale: 1.0,
            scroll_x: 0.0,
            scroll_y: 0.0,
            images: &|_| None,
            backgrounds: &|_| None,
            focus: None,
            marks: crate::Marks::default(),
            highlights: &[],
            current_highlight: &[],
        };
        let r = crate::paint_text_mode(&layout, &mut frame, &o, CELLS);
        (r, frame)
    }

    /// The runs of each row joined, by their y.
    fn rows(runs: &[TextRun]) -> Vec<(f32, String)> {
        let mut out: Vec<(f32, String)> = Vec::new();
        for r in runs {
            match out.iter_mut().find(|o| o.0 == r.y) {
                Some(o) => o.1.push_str(&r.text),
                None => out.push((r.y, r.text.clone())),
            }
        }
        out
    }

    fn texts(html: &str) -> Vec<String> {
        runs(html).0.into_iter().map(|r| r.text).collect()
    }
    #[test]
    fn what_clip_path_and_a_filter_hide_has_no_text() {
        let shown = texts(
            "<body style='margin:0'><p style='filter:blur(2px)'>kept\
             <p style='position:absolute;clip-path:inset(50%);width:1px;height:1px'>a\
             <p style='filter:opacity(0)'>b",
        );
        assert_eq!(shown, ["kept"]);
    }

    #[test]
    fn every_line_of_a_paragraph_is_one_row_of_whole_cells() {
        let (r, f) = runs(
            "<body style='margin:0;font:11px serif;color:#102030'><h1 style='margin:0'>Big</h1>\
             <p style='margin:0;width:88px;line-height:1.5;text-align:justify'>one two <b>three</b> four",
        );
        assert_eq!(
            rows(&r),
            [
                (0.0, "Big".into()),
                (16.0, "one two".into()),
                (32.0, "three four".into()),
            ]
        );
        assert!(r.iter().all(|r| r.x % 8.0 == 0.0), "{r:?}");
        for r in &r {
            assert_eq!(r.bold, ["Big", "three"].contains(&&*r.text), "{r:?}");
        }
        assert_eq!(r[1].color, [0x10, 0x20, 0x30, 255]);
        // nothing of the text is left in the pixels
        assert!(f.pixels.iter().all(|&b| b == 255));
    }

    #[test]
    fn text_under_an_opaque_box_is_gone_and_under_a_tint_is_tinted() {
        let over = |bg: &str| {
            runs(&format!(
                "<body style='margin:0'>below<div style='position:absolute;left:16px;top:0;\
                 width:100px;height:50px;background:{bg}'></div>"
            ))
            .0
        };
        let r = over("#fff");
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].text, "be");
        let r = over("rgba(255,255,255,.5)");
        assert_eq!((&*r[0].text, &*r[1].text), ("be", "low"));
        assert_eq!(r[0].color, [0, 0, 0, 255]);
        assert!((120..136).contains(&r[1].color[0]), "{:?}", r[1].color);
    }

    #[test]
    fn soft_hyphens_show_only_at_the_end_of_a_line() {
        let t = texts("<body style='margin:0'><p style='width:72px'>con&shy;ti&shy;nen&shy;tal");
        assert_eq!(t, ["continen-", "tal"]);
    }

    #[test]
    fn hidden_and_clipped_text_is_not_reported() {
        assert_eq!(
            texts(
                "<body style='margin:0'><p style='visibility:hidden'>a</p><p style='opacity:0'>b</p>\
                 <div style='position:absolute;width:1px;height:1px;overflow:hidden'>reader</div>\
                 <div style='width:24px;overflow:hidden;white-space:nowrap'>abcdef</div>"
            ),
            ["abc"]
        );
    }

    #[test]
    fn wide_characters_take_two_cells() {
        let (r, _) = runs("<body style='margin:0'>日本<i>x</i>");
        assert_eq!(rows(&r), [(0.0, "日本x".into())]);
        let x = r.last().unwrap();
        assert_eq!((x.x, x.italic), (32.0, true));
    }

    #[test]
    fn controls_and_markers_are_characters() {
        let t = texts(
            "<ul><li>item</ul><ol><li>first</ol><input value=typed><input type=checkbox checked>\
             <input type=radio><button>Go</button><select><option>pick</select>",
        );
        for want in ["•", "item", "first", "☑", "○", "Go", "pick", "▾"] {
            assert!(t.iter().any(|x| x.trim() == want), "{want} in {t:?}");
        }
        assert!(t.iter().any(|x| x.starts_with("typed ")), "{t:?}");
        assert!(t.iter().any(|x| x.starts_with("1.")), "{t:?}");
    }

    #[test]
    fn transformed_text_stays_readable() {
        let (r, _) = runs(
            "<body style='margin:0'><div style='width:80px;transform:translate(16px,16px) scale(1.5)'>zoomed",
        );
        assert_eq!((r[0].x, r[0].y, &*r[0].text), (16.0, 16.0, "zoomed"));
    }
}
