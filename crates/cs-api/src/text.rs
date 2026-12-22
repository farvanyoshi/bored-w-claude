//! Page text as text, for terminals that cannot show images.
//!
//! With [`crate::Tab::set_text_cells`] an engine lays every character out on
//! the terminal's cell grid, leaves the glyphs out of its frame and reports
//! them as [`TextRun`]s, which the shell draws as real characters.

use crate::geom::Rect;

/// The character grid of a terminal, as an engine needs it.
#[derive(Clone, Copy, Debug)]
pub struct TextCells {
    /// Device pixels per cell.
    pub width: u32,
    pub height: u32,
    /// How many cells the terminal gives a character (0, 1 or 2).
    pub char_width: fn(char) -> usize,
}

impl PartialEq for TextCells {
    fn eq(&self, o: &TextCells) -> bool {
        // the width function is the same one for the life of the process
        (self.width, self.height) == (o.width, o.height)
    }
}

/// Characters on one line, one cell (or two, if wide) after another.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextRun {
    /// Top left of the first character, in viewport device pixels. The run
    /// is one cell high.
    pub x: f32,
    pub y: f32,
    pub text: String,
    /// The width the page gives the text, in device pixels, if that is not
    /// exactly its cells; else 0.
    pub width: f32,
    /// Only characters whose middle is in here are shown.
    pub clip: Rect,
    /// Straight-alpha colour, drawn over the frame.
    pub color: [u8; 4],
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    /// Swap the colours (the text cursor).
    pub reverse: bool,
}
