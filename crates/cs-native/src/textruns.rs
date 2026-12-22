//! Text mode (terminals without graphics): text is laid out on the
//! terminal's cell grid and reported to the shell instead of being painted.

use std::sync::Arc;

use cs_api::{TextCells, TextRun};
use cs_css::style::Display;
use cs_css::values::Lp;
use cs_css::StyleMap;
use cs_font::FontDb;

pub(crate) struct TextMode {
    pub cells: TextCells,
    /// Measures text in cells (see [`FontDb::on_grid`]).
    pub fonts: Arc<FontDb>,
    /// What the last paint showed.
    pub runs: Arc<Vec<TextRun>>,
}

impl TextMode {
    /// `scale`: device pixels per CSS px; `fonts`: the real fonts.
    pub fn new(cells: TextCells, scale: f32, fonts: &Arc<FontDb>) -> TextMode {
        let (w, h) = (cells.width as f32 / scale, cells.height as f32 / scale);
        TextMode {
            cells,
            fonts: Arc::new(FontDb::on_grid(w, h, cells.char_width, fonts.clone())),
            runs: Arc::default(),
        }
    }
}

/// Keep the text of neighbouring table cells at least a character (`w`)
/// apart: the usual 1 px of padding would disappear between two characters.
pub(crate) fn space_table_cells(styles: &mut StyleMap, w: f32) {
    for s in styles.styles.iter_mut().flatten() {
        if s.display == Display::TableCell && s.padding[1].resolve(0.0) < w {
            Arc::make_mut(s).padding[1] = Lp::Px(w);
        }
    }
}
