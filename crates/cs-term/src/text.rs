//! Plain-text drawing helpers for the browser chrome (URL bar, status
//! line, menus, dialogs) — drawn as terminal text on top of the graphics.

use crate::width::{char_width, truncate};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub fg: Option<[u8; 3]>,
    pub bg: Option<[u8; 3]>,
    pub bold: bool,
    pub underline: bool,
    pub reverse: bool,
}

impl Style {
    pub fn new(fg: [u8; 3], bg: [u8; 3]) -> Style {
        Style {
            fg: Some(fg),
            bg: Some(bg),
            ..Style::default()
        }
    }
    pub fn bold(mut self) -> Style {
        self.bold = true;
        self
    }
    pub fn underline(mut self) -> Style {
        self.underline = true;
        self
    }
}

/// Move the cursor (0-based row/col).
pub fn move_to(out: &mut Vec<u8>, row: u32, col: u32) {
    out.extend_from_slice(format!("\x1b[{};{}H", row + 1, col + 1).as_bytes());
}

pub fn set_style(out: &mut Vec<u8>, s: Style) {
    out.extend_from_slice(b"\x1b[0");
    if s.bold {
        out.extend_from_slice(b";1");
    }
    if s.underline {
        out.extend_from_slice(b";4");
    }
    if s.reverse {
        out.extend_from_slice(b";7");
    }
    if let Some(c) = s.fg {
        out.extend_from_slice(format!(";38;2;{};{};{}", c[0], c[1], c[2]).as_bytes());
    }
    if let Some(c) = s.bg {
        out.extend_from_slice(format!(";48;2;{};{};{}", c[0], c[1], c[2]).as_bytes());
    }
    out.push(b'm');
}

pub fn reset(out: &mut Vec<u8>) {
    out.extend_from_slice(b"\x1b[0m");
}

/// Write `text` at (row, col), truncated with `…` / padded with spaces to
/// exactly `width` cells. Control characters are replaced.
pub fn write_field(out: &mut Vec<u8>, row: u32, col: u32, width: u32, text: &str, style: Style) {
    move_to(out, row, col);
    set_style(out, style);
    let clean: String = text
        .chars()
        .map(|c| {
            if (c as u32) < 0x20 || c == '\u{7f}' {
                ' '
            } else {
                c
            }
        })
        .collect();
    let t = truncate(&clean, width as usize);
    let used: usize = t.chars().map(char_width).sum();
    out.extend_from_slice(t.as_bytes());
    for _ in used..width as usize {
        out.push(b' ');
    }
    reset(out);
}

/// A run of styled spans written left to right, padded to `width`.
pub fn write_spans(
    out: &mut Vec<u8>,
    row: u32,
    col: u32,
    width: u32,
    spans: &[(&str, Style)],
    fill: Style,
) {
    move_to(out, row, col);
    let mut used = 0usize;
    for (text, style) in spans {
        if used >= width as usize {
            break;
        }
        set_style(out, *style);
        let t = truncate(text, width as usize - used);
        used += t.chars().map(char_width).sum::<usize>();
        out.extend_from_slice(t.as_bytes());
    }
    set_style(out, fill);
    for _ in used..width as usize {
        out.push(b' ');
    }
    reset(out);
}

/// Set the mouse pointer shape (xterm `OSC 22`, also kitty/foot/WezTerm).
pub fn pointer_shape(out: &mut Vec<u8>, name: &str) {
    out.extend_from_slice(format!("\x1b]22;{name}\x1b\\").as_bytes());
}

/// Copy text to the system clipboard (`OSC 52`).
pub fn clipboard(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(b"\x1b]52;c;");
    cs_codec::base64::encode_into(text.as_bytes(), out);
    out.extend_from_slice(b"\x1b\\");
}

/// Set the terminal window title (`OSC 2`).
pub fn window_title(out: &mut Vec<u8>, title: &str) {
    let clean: String = title
        .chars()
        .filter(|&c| c >= ' ' && c != '\u{7f}')
        .take(200)
        .collect();
    out.extend_from_slice(format!("\x1b]2;{clean}\x1b\\").as_bytes());
}
