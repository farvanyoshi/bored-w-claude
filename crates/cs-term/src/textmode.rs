//! Text mode: the page as a grid of characters, for terminals without a
//! graphics protocol. Text from the engine ([`TextRun`]s) is drawn as real
//! characters; everything else as half blocks (`▀`, two colours a cell).

use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::Instant;

use cs_api::{Frame, Rect, TextCells, TextRun};

use crate::blocks::average;
use crate::color::{luma, readable_on, ColorDepth, Rgb};
use crate::render::{Moves, RenderConfig, RenderStats};
use crate::scroll;
use crate::text::safe_text;
use crate::width::{char_width, str_width};

/// The most combining characters kept with one character.
const MAX_MARKS: usize = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Hash)]
struct Attrs {
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Hash)]
struct Cell {
    /// The character; `None` in the right half of a wide one.
    c: Option<char>,
    /// Characters combined with it.
    marks: [Option<char>; MAX_MARKS],
    fg: Rgb,
    bg: Rgb,
    attrs: Attrs,
}

impl Cell {
    fn pixels(top: Rgb, bottom: Rgb) -> Cell {
        Cell {
            // one colour: a space, which copies as nothing
            c: Some(if top == bottom { ' ' } else { '▀' }),
            marks: [None; MAX_MARKS],
            fg: top,
            bg: bottom,
            attrs: Attrs::default(),
        }
    }
}

pub struct TextRenderer {
    cfg: RenderConfig,
    depth: ColorDepth,
    /// The page without its text.
    pixels: Vec<Cell>,
    /// What the terminal shows (`None`: unknown).
    shown: Vec<Option<Cell>>,
    /// For cells with text, where on the page the middle of it is.
    spots: Vec<Option<(f32, f32)>>,
    /// See [`crate::Renderer::overlaid`].
    pub overlaid: bool,
}

impl TextRenderer {
    pub fn new(cfg: RenderConfig, depth: ColorDepth) -> TextRenderer {
        let n = (cfg.cols * cfg.rows) as usize;
        TextRenderer {
            pixels: vec![Cell::pixels([255; 3], [255; 3]); n],
            shown: vec![None; n],
            spots: vec![None; n],
            overlaid: false,
            cfg,
            depth,
        }
    }

    /// The grid to give [`cs_api::Tab::set_text_cells`].
    pub fn cells(cfg: &RenderConfig) -> TextCells {
        TextCells {
            width: cfg.cell_w,
            height: cfg.cell_h,
            char_width,
        }
    }

    /// The page's point for a pointer at pixel (`x`, `y`) of the grid: text
    /// can be drawn up to half a cell from where the page has it, so on text
    /// this is the middle of the character, elsewhere that of the cell. (Just
    /// left of it, so that a selection starts or ends before the character
    /// pointed at, not by chance on either side of it.)
    pub fn page_point(&self, x: f32, y: f32) -> (f32, f32) {
        let (cw, ch) = (self.cfg.cell_w as f32, self.cfg.cell_h as f32);
        let (col, row) = ((x / cw).floor(), (y / ch).floor());
        let inside =
            col >= 0.0 && row >= 0.0 && col < self.cfg.cols as f32 && row < self.cfg.rows as f32;
        inside
            .then(|| self.spots[row as usize * self.cfg.cols as usize + col as usize])
            .flatten()
            .map(|(x, y)| (x - cw / 8.0, y))
            .unwrap_or(((col + 0.375) * cw, (row + 0.5) * ch))
    }

    /// Forget what the terminal shows; everything is redrawn next frame.
    pub fn invalidate_all(&mut self) {
        self.shown.fill(None);
    }

    /// Absolute terminal cells were overwritten (e.g. by a text overlay).
    pub fn invalidate_cells(&mut self, col: u32, row: u32, cols: u32, rows: u32) {
        let (oc, or) = (self.cfg.origin_col, self.cfg.origin_row);
        for y in row.max(or)..(row + rows).min(or + self.cfg.rows) {
            for x in col.max(oc)..(col + cols).min(oc + self.cfg.cols) {
                self.shown[((y - or) * self.cfg.cols + x - oc) as usize] = None;
            }
        }
    }

    /// Draw `frame` with `runs` over it, appending the cells that differ
    /// from what the terminal shows to `out`. `damage` is where `frame` may
    /// have changed since the last call.
    pub fn render(
        &mut self,
        frame: &Frame,
        runs: &[TextRun],
        damage: &[Rect],
        out: &mut Vec<u8>,
    ) -> RenderStats {
        let start = Instant::now();
        let before = out.len();
        let checked = self.sample(frame, damage);
        let mut cells = self.pixels.clone();
        let mut ends = vec![(i32::MIN, f32::MIN); self.cfg.rows as usize];
        let mut spots = std::mem::take(&mut self.spots);
        spots.fill(None);
        for r in runs {
            self.place(frame, r, &mut cells, &mut spots, &mut ends);
        }
        self.spots = spots;
        let moved = self.scroll(&cells, out);
        let changed = self.write(cells, out);
        RenderStats {
            tiles_total: self.shown.len(),
            tiles_checked: checked,
            tiles_encoded: changed,
            tiles_restored: 0,
            moved,
            bytes: out.len() - before,
            micros: start.elapsed().as_micros(),
        }
    }

    /// Move what the terminal shows if that leaves less to write for it to
    /// show `cells`. Returns by how many rows.
    fn scroll(&mut self, cells: &[Cell], out: &mut Vec<u8>) -> i32 {
        if self.cfg.moves != Moves::Lines || self.overlaid {
            return 0;
        }
        // compare hashes of a few cells each
        const FEW: usize = 16;
        fn hashes<T: Hash>(cells: &[T], cols: usize) -> Vec<u64> {
            let few = cells.chunks(cols).flat_map(|row| row.chunks(FEW));
            few.map(|c| {
                let mut h = DefaultHasher::new();
                c.hash(&mut h);
                h.finish()
            })
            .collect()
        }
        let cols = self.cfg.cols as usize;
        let want: Vec<Option<Cell>> = cells.iter().copied().map(Some).collect();
        let (new, old) = (hashes(&want, cols), hashes(&self.shown, cols));
        let n = cols.div_ceil(FEW);
        let same = |r: usize, o: usize, c: usize| new[r * n + c] == old[o * n + c];
        let Some(by) = scroll::find(self.cfg.rows as usize, n, 2, same) else {
            return 0;
        };
        scroll::grid(&mut self.shown, cols, by, None);
        scroll::lines(self.cfg.origin_row, self.cfg.rows, by, out);
        by
    }

    /// Update the half blocks under `damage`.
    fn sample(&mut self, frame: &Frame, damage: &[Rect]) -> usize {
        let (cw, ch) = (self.cfg.cell_w as i32, self.cfg.cell_h as i32);
        let mut n = 0;
        for (i, cell) in self.pixels.iter_mut().enumerate() {
            let (col, row) = (i as u32 % self.cfg.cols, i as u32 / self.cfg.cols);
            let r = Rect::new(col as i32 * cw, row as i32 * ch, cw, ch);
            if damage.iter().any(|d| d.intersects(&r)) {
                let half = (ch / 2).max(1);
                *cell = Cell::pixels(
                    average(frame, Rect::new(r.x, r.y, cw, half)),
                    average(frame, Rect::new(r.x, r.y + half, cw, (ch - half).max(1))),
                );
                n += 1;
            }
        }
        n
    }

    /// Put a run on the grid. `ends`: for each row, the column after the
    /// last character put there and the pixel it ended at.
    fn place(
        &self,
        frame: &Frame,
        run: &TextRun,
        cells: &mut [Cell],
        spots: &mut [Option<(f32, f32)>],
        ends: &mut [(i32, f32)],
    ) {
        let (cw, ch) = (self.cfg.cell_w as f32, self.cfg.cell_h as f32);
        let mid = run.y + ch / 2.0;
        // pages often put things exactly between two cells: off by a hair
        // either way, they must still go to the same one
        const HAIR: f32 = 0.02;
        let row = (mid / ch + HAIR).floor();
        let in_clip = mid >= run.clip.y as f32 && mid < run.clip.bottom() as f32;
        if !in_clip || !(row >= 0.0 && row < self.cfg.rows as f32) || !run.x.is_finite() {
            return;
        }
        let row = row as usize;
        let cols = self.cfg.cols as i32;
        let cells = &mut cells[row * cols as usize..][..cols as usize];
        let spots = &mut spots[row * cols as usize..][..cols as usize];
        let mut col = (run.x / cw + 0.5 - HAIR).floor() as i32;
        // characters wider in the terminal than on the page (the engine's
        // font did not fit the grid) push the next ones along
        let text = safe_text(&run.text);
        // page pixels per cell
        let step = if run.width > 0.0 {
            run.width / str_width(&text).max(1) as f32
        } else {
            cw
        };
        let (end_col, end_x) = ends[row];
        if col < end_col && run.x >= end_x - 1.0 {
            col = end_col;
        }
        let mut x = run.x;
        // the cell the last character went to, for combining characters
        let mut last: Option<usize> = None;
        for c in text.chars() {
            // private-use characters are icons of fonts the terminal lacks
            let c = if matches!(c as u32, 0xe000..=0xf8ff | 0xf0000..) {
                ' '
            } else {
                c
            };
            let w = char_width(c) as i32;
            if w == 0 {
                let joins =
                    !matches!(c, '\u{200b}'..='\u{200f}' | '\u{2060}'..='\u{2064}' | '\u{feff}');
                if let Some(cell) = last.filter(|_| joins).map(|i| &mut cells[i]) {
                    if let Some(free) = cell.marks.iter_mut().find(|m| m.is_none()) {
                        *free = Some(c);
                    }
                }
                continue;
            }
            let mx = x + w as f32 * step / 2.0;
            let shown = mx >= run.clip.x as f32
                && mx < run.clip.right() as f32
                && col >= 0
                && col + w <= cols;
            last = shown.then_some(col as usize);
            if shown {
                let area = Rect::new(
                    (col as f32 * cw) as i32,
                    run.y as i32,
                    (w as f32 * cw) as i32,
                    ch as i32,
                );
                self.put(cells, col as usize, c, average(frame, area), run);
                spots[col as usize..(col + w) as usize].fill(Some((mx, mid)));
            }
            col += w;
            x += w as f32 * step;
        }
        ends[row] = (col, x);
    }

    fn put(&self, cells: &mut [Cell], col: usize, c: char, bg: Rgb, run: &TextRun) {
        let w = char_width(c);
        // half of a wide character that is overwritten: blank the other
        if col > 0 && cells[col].c.is_none() {
            cells[col - 1].c = Some(' ');
        }
        if let Some(next) = cells.get_mut(col + w) {
            if next.c.is_none() {
                next.c = Some(' ');
            }
        }
        let a = run.color[3] as u32;
        let mut fg: Rgb = std::array::from_fn(|i| {
            ((run.color[i] as u32 * a + bg[i] as u32 * (255 - a) + 127) / 255) as u8
        });
        let mut bg = bg;
        // few colours: keep text apart from its background
        let (f, b) = (self.depth.shown(fg), self.depth.shown(bg));
        if (luma(f) - luma(b)).abs() < 40 && (luma(fg) - luma(bg)).abs() >= 40 {
            fg = readable_on(b);
        }
        if run.reverse {
            std::mem::swap(&mut fg, &mut bg);
        }
        let cell = Cell {
            c: Some(c),
            marks: [None; MAX_MARKS],
            fg,
            bg,
            attrs: Attrs {
                bold: run.bold,
                italic: run.italic,
                underline: run.underline,
                strike: run.strike,
            },
        };
        cells[col] = cell;
        if w == 2 {
            cells[col + 1] = Cell { c: None, ..cell };
        }
    }

    /// Write the cells that changed; returns how many.
    fn write(&mut self, cells: Vec<Cell>, out: &mut Vec<u8>) -> usize {
        let cols = self.cfg.cols as usize;
        let mut n = 0;
        // where the cursor is, and the style in effect
        let mut at = usize::MAX;
        let mut style: Option<(Rgb, Rgb, Attrs)> = None;
        for (i, cell) in cells.iter().enumerate() {
            let Some(c) = cell.c else { continue };
            let w = 1 + usize::from(cells.get(i + 1).is_some_and(|n| n.c.is_none()));
            let same =
                self.shown[i] == Some(*cell) && (w == 1 || self.shown[i + 1] == Some(cells[i + 1]));
            if same {
                continue;
            }
            if at != i || i % cols == 0 {
                let (row, col) = (i / cols, i % cols);
                crate::text::move_to(
                    out,
                    self.cfg.origin_row + row as u32,
                    self.cfg.origin_col + col as u32,
                );
            }
            self.style(cell, &mut style, out);
            let mut buf = [0; 4];
            for c in std::iter::once(c).chain(cell.marks.iter().flatten().copied()) {
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
            // the terminal may think otherwise about the width of these
            let usual = matches!(c, ..'\u{58F}' | '\u{1E00}'..'\u{2600}');
            let sure = cell.marks[0].is_none() && w == 1 && usual;
            at = if sure { i + w } else { usize::MAX };
            n += w;
        }
        if n > 0 {
            crate::text::reset(out);
        }
        self.shown = cells.into_iter().map(Some).collect();
        n
    }

    fn style(&self, c: &Cell, now: &mut Option<(Rgb, Rgb, Attrs)>, out: &mut Vec<u8>) {
        let blank = c.c == Some(' ') && c.attrs == Attrs::default();
        let mut sgr = Vec::new();
        let (mut fg, mut bg) = (None, None);
        match *now {
            Some((f, b, a)) if a == c.attrs => {
                fg = Some(f);
                bg = Some(b);
            }
            _ => {
                let a = c.attrs;
                sgr.extend_from_slice(b"0;");
                for (on, s) in [
                    (a.bold, "1;"),
                    (a.italic, "3;"),
                    (a.underline, "4;"),
                    (a.strike, "9;"),
                ] {
                    if on {
                        sgr.extend_from_slice(s.as_bytes());
                    }
                }
            }
        }
        // a blank's text colour does not matter
        let want = if blank { fg.unwrap_or(c.fg) } else { c.fg };
        if fg != Some(want) {
            self.depth.sgr(want, false, &mut sgr);
            sgr.push(b';');
        }
        if bg != Some(c.bg) {
            self.depth.sgr(c.bg, true, &mut sgr);
            sgr.push(b';');
        }
        *now = Some((want, c.bg, c.attrs));
        if sgr.pop().is_some() {
            out.extend_from_slice(b"\x1b[");
            out.extend_from_slice(&sgr);
            out.push(b'm');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::VirtualScreen;
    use crate::probe::Protocol;

    const COLS: u32 = 20;
    const ROWS: u32 = 4;

    fn cfg() -> RenderConfig {
        RenderConfig {
            protocol: Protocol::Blocks,
            cell_w: 10,
            cell_h: 20,
            origin_col: 0,
            origin_row: 1,
            cols: COLS,
            rows: ROWS,
            dither: false,
            color_registers: 256,
            threads: 1,
            tmux: None,
            moves: Moves::Lines,
            kitty_keeps_covered: false,
            kitty_placeholders: false,
            low_data: false,
        }
    }

    fn frame() -> Frame {
        Frame::filled(COLS * 10, ROWS * 20, [255; 4])
    }

    fn run(x: f32, y: f32, text: &str) -> TextRun {
        TextRun {
            x,
            y,
            text: text.into(),
            clip: Rect::new(0, 0, 10_000, 10_000),
            color: [0, 0, 0, 255],
            ..TextRun::default()
        }
    }

    struct T {
        r: TextRenderer,
        vs: VirtualScreen,
        out: Vec<u8>,
    }

    impl T {
        fn new(depth: ColorDepth) -> T {
            T {
                r: TextRenderer::new(cfg(), depth),
                vs: VirtualScreen::new(COLS as usize, ROWS as usize + 2, 10, 20),
                out: Vec::new(),
            }
        }
        fn draw(&mut self, f: &Frame, runs: &[TextRun]) -> usize {
            self.out.clear();
            let s = self.r.render(f, runs, &[f.bounds()], &mut self.out);
            self.vs.feed(&self.out);
            s.tiles_encoded
        }
        fn row(&self, r: usize) -> String {
            self.vs.row_text(r + 1).trim_end().to_string()
        }
        fn raw(&self) -> String {
            String::from_utf8_lossy(&self.out).into_owned()
        }
    }

    #[test]
    fn text_is_characters_on_the_page_background() {
        let mut t = T::new(ColorDepth::Full);
        let mut f = frame();
        f.fill_rect(Rect::new(0, 20, 200, 20), [0, 0, 200, 255]);
        // between two rows and columns: goes to the nearer ones
        let mut link = run(23.0, 17.0, "a link");
        link.underline = true;
        link.color = [255, 255, 0, 255];
        t.draw(&f, &[run(0.0, 0.0, "Title"), link]);
        assert_eq!(t.row(0), "Title");
        assert_eq!(t.row(1), "  a link");
        assert!(
            t.raw().contains("\x1b[0;4;38;2;255;255;0;48;2;"),
            "{:?}",
            t.raw()
        );
        assert_eq!(t.vs.pixel(5, 45), [0, 0, 200, 255]);
    }

    #[test]
    fn scrolling_writes_only_new_rows() {
        let mut t = T::new(ColorDepth::Full);
        let page = |t: &mut T, top: usize| {
            let line = |i: usize| {
                run(
                    0.0,
                    i as f32 * 20.0,
                    &format!("line {} is all of it", top + i),
                )
            };
            let runs: Vec<TextRun> = (0..ROWS as usize).map(line).collect();
            t.draw(&frame(), &runs);
            for i in 0..ROWS as usize {
                assert_eq!(t.row(i), format!("line {} is all of it", top + i));
            }
            t.out.len()
        };
        let all = page(&mut t, 10);
        assert!(page(&mut t, 11) < all);
        assert!(t.raw().contains("\x1b[1M"));
        assert!(page(&mut t, 10) < all);
        assert!(t.raw().contains("\x1b[1L"));
        t.r.overlaid = true;
        page(&mut t, 11);
        assert!(!t.raw().contains("\x1b[1M"), "a menu would move along");
    }

    #[test]
    fn a_pointer_on_text_points_at_it_on_the_page() {
        let mut t = T::new(ColorDepth::Full);
        // drawn in row 1 (y 20 to 40), columns 2 to 7
        t.draw(&frame(), &[run(23.0, 11.0, "a link")]);
        assert_eq!(t.row(1), "  a link");
        assert_eq!(t.r.page_point(21.0, 38.0), (26.75, 21.0));
        // elsewhere: near the middle of the cell
        assert_eq!(t.r.page_point(12.0, 38.0), (13.75, 30.0));
        assert_eq!(t.r.page_point(-3.0, 500.0), (-6.25, 510.0));
        t.draw(&frame(), &[]);
        assert_eq!(t.r.page_point(21.0, 38.0), (23.75, 30.0));
    }

    #[test]
    fn pictures_are_half_blocks() {
        let mut t = T::new(ColorDepth::Full);
        let mut f = frame();
        f.fill_rect(Rect::new(0, 0, 20, 10), [255, 0, 0, 255]);
        t.draw(&f, &[]);
        assert_eq!(t.row(0), "▀▀");
        assert!(t.raw().contains("38;2;255;0;0;48;2;255;255;255"));
    }

    #[test]
    fn only_changed_cells_are_written() {
        let mut t = T::new(ColorDepth::Full);
        let f = frame();
        assert_eq!(t.draw(&f, &[run(0.0, 0.0, "one")]), (COLS * ROWS) as usize);
        assert_eq!(t.draw(&f, &[run(0.0, 0.0, "one")]), 0);
        assert!(t.out.is_empty());
        assert_eq!(t.draw(&f, &[run(0.0, 0.0, "onto")]), 2);
        assert_eq!(t.row(0), "onto");
        // text that goes away uncovers the page
        assert_eq!(t.draw(&f, &[]), 4);
        assert_eq!(t.row(0), "");
        // a menu was drawn over two cells of the page and one above it
        t.r.invalidate_cells(3, 0, 1, 3);
        assert_eq!(t.draw(&f, &[]), 2);
    }

    #[test]
    fn wide_and_combining_characters() {
        let mut t = T::new(ColorDepth::Full);
        let f = frame();
        t.draw(&f, &[run(0.0, 0.0, "日本e\u{301}!")]);
        assert!(t.raw().contains("e\u{301}"), "{:?}", t.raw());
        assert_eq!(t.r.shown[5].unwrap().c, Some('!'));
        // overwriting half of a wide character blanks the other half
        t.draw(&f, &[run(0.0, 0.0, "日本"), run(10.0, 0.0, "x")]);
        let c: Vec<_> = t.r.shown[..4].iter().map(|c| c.unwrap().c).collect();
        assert_eq!(c, [Some(' '), Some('x'), Some('本'), None]);
        // no room for a wide character in the last column
        t.draw(&f, &[run(190.0, 0.0, "日")]);
        assert_eq!(t.row(0), "");
        // narrower on the page (13 px) than in the terminal (20 px)
        let narrow = |x: f32, s: &str| TextRun {
            width: 13.0,
            ..run(x, 0.0, s)
        };
        t.draw(
            &f,
            &[narrow(0.0, "日"), narrow(13.0, "本"), narrow(26.0, "語")],
        );
        assert_eq!(t.r.shown[2].unwrap().c, Some('本'));
        assert_eq!(t.r.shown[4].unwrap().c, Some('語'));
    }

    #[test]
    fn clipped_and_unsafe_text() {
        let mut t = T::new(ColorDepth::Full);
        let f = frame();
        let mut r = run(0.0, 0.0, "abcdef");
        r.clip = Rect::new(20, 0, 20, 20);
        let mut under = run(0.0, 20.0, "gone");
        under.clip = Rect::new(0, 0, 200, 25);
        t.draw(
            &f,
            &[
                r,
                under,
                run(0.0, 40.0, "x\x1b[2J\u{e001}y"),
                run(-20.0, 60.0, "left"),
            ],
        );
        assert_eq!(t.row(0), "  cd");
        assert_eq!(t.row(1), "");
        assert_eq!(t.row(2), "x [2J y");
        assert_eq!(t.row(3), "ft");
        // halfway between cells, give or take
        t.draw(&f, &[run(14.99, 9.99, "ab"), run(35.01, 10.01, "c")]);
        assert_eq!(t.row(1), " ab c".replace("ab c", "abc"));
        t.draw(
            &f,
            &[run(f32::NAN, 0.0, "no"), run(0.0, f32::INFINITY, "no")],
        );
        assert_eq!(t.row(0), "");
    }

    #[test]
    fn few_colors_stay_readable() {
        for depth in [ColorDepth::Palette256, ColorDepth::Ansi16] {
            let mut t = T::new(depth);
            let mut f = frame();
            f.fill([60, 60, 60, 255]);
            let mut r = run(0.0, 0.0, "grey");
            r.color = [170, 170, 170, 255];
            t.draw(&f, &[r]);
            assert_eq!(t.row(0), "grey");
            assert!(!t.raw().contains(";2;"), "{depth:?}: {:?}", t.raw());
            let c = t.r.shown[0].unwrap();
            let gap = luma(depth.shown(c.fg)) - luma(depth.shown(c.bg));
            assert!(gap.abs() >= 40, "{depth:?}: {c:?}");
        }
    }
}
