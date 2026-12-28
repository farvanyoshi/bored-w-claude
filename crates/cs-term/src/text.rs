//! Plain-text drawing helpers for the browser chrome (URL bar, status
//! line, menus, dialogs) — drawn as terminal text on top of the graphics.

use cs_font::arabic::visual_line;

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

/// Would a terminal obey `c` rather than show it, or let it reorder the
/// text around it? C0 and C1 controls and DEL; the bidirectional controls
/// and the line and paragraph separators; kitty's image placeholder, which
/// would show a piece of an image of the page elsewhere.
fn is_unsafe(c: char) -> bool {
    let cp = c as u32;
    cp < 0x20
        || (0x7f..=0x9f).contains(&cp)
        || matches!(cp, 0x061c | 0x200e | 0x200f | 0x202a..=0x202e | 0x2066..=0x2069)
        || matches!(cp, 0x2028 | 0x2029 | 0x10eeee)
}

/// Text from outside the program (a page's title, a link, a console
/// message, an alert) made safe to write to the terminal. Control
/// characters become spaces, so a title cannot carry an escape sequence
/// (clear the screen, write the clipboard, ask the terminal to answer);
/// bidirectional controls are dropped, so they cannot disguise an address.
/// xterm obeys C1 controls written as UTF-8, so those count too.
pub fn safe_text(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.chars().any(is_unsafe) {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let cp = c as u32;
        if !is_unsafe(c) {
            out.push(c);
        } else if cp < 0xa0 || matches!(cp, 0x2028 | 0x2029) {
            out.push(' ');
        }
    }
    std::borrow::Cow::Owned(out)
}

/// Like [`safe_text`] for logs and command-line output, where nothing
/// should be lost: control characters are written out as `\n`, `\x1b`,
/// `\u{9b}`.
pub fn escape_controls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\u{7f}' => {
                out.push_str(&format!("\\x{:02x}", c as u32))
            }
            c if is_unsafe(c) => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Text from outside the program as a JSON string, with nothing in it that
/// a terminal would obey: all it would is written as `\u` escapes, so none
/// is lost.
pub fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            // (all of these are below U+10000 but kitty's placeholder)
            c if is_unsafe(c) => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Write `text` at (row, col), truncated with `…` / padded with spaces to
/// exactly `width` cells. The text goes through [`safe_text`], and in the
/// order it shows in: the terminal is told not to turn it round itself.
pub fn write_field(out: &mut Vec<u8>, row: u32, col: u32, width: u32, text: &str, style: Style) {
    move_to(out, row, col);
    set_style(out, style);
    let clean = safe_text(text);
    let t = truncate(&clean, width as usize);
    let t = visual_line(&t, false);
    let used: usize = t.chars().map(char_width).sum();
    out.extend_from_slice(t.as_bytes());
    for _ in used..width as usize {
        out.push(b' ');
    }
    reset(out);
}

/// A run of styled spans written left to right, padded to `width`. Each
/// span's text goes through [`safe_text`]: spans carry page titles, links,
/// console output and dialog text.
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
        let clean = safe_text(text);
        let t = truncate(&clean, width as usize - used);
        let t = visual_line(&t, false);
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

/// Copy text to the system clipboard (`OSC 52`), without control characters
/// other than line breaks and tabs: it gets pasted into shells and editors,
/// which obey them.
pub fn clipboard(out: &mut Vec<u8>, text: &str) {
    let clean: String = text
        .replace("\r\n", "\n")
        .chars()
        .filter(|&c| matches!(c, '\n' | '\t') || !c.is_control())
        .collect();
    out.extend_from_slice(b"\x1b]52;c;");
    cs_codec::base64::encode_into(clean.as_bytes(), out);
    out.extend_from_slice(b"\x1b\\");
}

/// Set the terminal window title (`OSC 2`).
pub fn window_title(out: &mut Vec<u8>, title: &str) {
    let clean: String = safe_text(title).chars().take(200).collect();
    out.extend_from_slice(format!("\x1b]2;{clean}\x1b\\").as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Text a web page could supply (a title, a link, a console message)
    /// with things a terminal would obey instead of showing.
    const HOSTILE: &[&str] = &[
        "A\x1b]52;c;SU5KRUNU\x07B",    // OSC 52: write the clipboard
        "A\x1b[2J\x1b[HB",             // clear the screen, home
        "A\x1bP+q544e\x1b\\B",         // DCS query (the terminal answers)
        "A\x1b[21tB",                  // report the window title
        "A\u{9b}2JB",                  // C1 CSI
        "A\u{9d}52;c;SU5KRUNU\u{9c}B", // C1 OSC … ST
        "A\u{90}+q544e\u{9c}B",        // C1 DCS
        "A\u{85}B",                    // C1 NEL
        "A\x08\x08\x08B",              // backspaces
        "A\r\nB",                      // a new line
        "A\tB",
        "A\x00B",
        "A\x7fB",
        "A\u{202e}B",         // right-to-left override
        "A\u{2066}B\u{2069}", // isolates
        "A\u{200f}B",         // right-to-left mark
        "A\u{2028}B",         // line separator
    ];

    /// Bytes of `out` once the sequences the helpers write themselves
    /// (cursor moves `ESC [ r ; c H`, colours `ESC [ … m`, the OSC 2 frame)
    /// are taken out: what is left is what the text contributed.
    fn payload(out: &[u8]) -> Vec<u8> {
        let mut rest = Vec::new();
        let mut i = 0;
        while i < out.len() {
            if out[i] == 0x1b && out.get(i + 1) == Some(&b'[') {
                let mut j = i + 2;
                while j < out.len() && (out[j].is_ascii_digit() || out[j] == b';') {
                    j += 1;
                }
                if j < out.len() && (out[j] == b'H' || out[j] == b'm') {
                    i = j + 1;
                    continue;
                }
            }
            rest.push(out[i]);
            i += 1;
        }
        rest
    }

    fn assert_harmless(what: &str, text: &str, bytes: &[u8]) {
        let s = String::from_utf8(bytes.to_vec()).expect("valid UTF-8");
        for c in s.chars() {
            let cp = c as u32;
            assert!(
                cp >= 0x20 && !(0x7f..=0x9f).contains(&cp),
                "{what}: control character U+{cp:04X} written for {text:?}"
            );
            assert!(
                !matches!(cp, 0x200e | 0x200f | 0x202a..=0x202e | 0x2066..=0x2069 | 0x2028 | 0x2029),
                "{what}: U+{cp:04X} written for {text:?}"
            );
        }
        assert!(
            s.contains('A') && s.contains('B'),
            "{what}: the text itself is kept for {text:?}: {s:?}"
        );
    }

    #[test]
    fn page_text_cannot_control_the_terminal() {
        let style = Style::new([1, 2, 3], [4, 5, 6]);
        for text in HOSTILE {
            let mut out = Vec::new();
            write_field(&mut out, 0, 0, 40, text, style);
            assert_harmless("write_field", text, &payload(&out));

            let mut out = Vec::new();
            write_spans(
                &mut out,
                1,
                0,
                40,
                &[("x ", style), (text, style.bold())],
                style,
            );
            assert_harmless("write_spans", text, &payload(&out));

            // truncation must not let a sequence through either
            let mut out = Vec::new();
            write_spans(&mut out, 1, 0, 6, &[(text, style)], style);
            let p = payload(&out);
            let s = String::from_utf8(p).unwrap();
            assert!(
                s.chars()
                    .all(|c| (c as u32) >= 0x20 && !(0x7f..=0x9f).contains(&(c as u32))),
                "{text:?}: {s:?}"
            );

            let mut out = Vec::new();
            window_title(&mut out, text);
            let framed = String::from_utf8(out).unwrap();
            let inner = framed
                .strip_prefix("\x1b]2;")
                .and_then(|r| r.strip_suffix("\x1b\\"))
                .expect("an OSC 2 frame");
            assert_harmless("window_title", text, inner.as_bytes());
        }
    }

    #[test]
    fn fields_keep_their_width() {
        let style = Style::default();
        for text in [
            "plain",
            "wide 漢字 text",
            "emoji 👩‍💻 zwj",
            "A\x1b[2JB",
            "A\u{202e}B",
            "",
        ] {
            for width in [0u32, 1, 5, 12, 40] {
                let mut out = Vec::new();
                write_field(&mut out, 0, 0, width, text, style);
                let s = String::from_utf8(payload(&out)).unwrap();
                assert_eq!(
                    crate::width::str_width(&s),
                    width as usize,
                    "write_field {text:?} in {width}"
                );
                let mut out = Vec::new();
                write_spans(&mut out, 0, 0, width, &[(text, style)], style);
                let s = String::from_utf8(payload(&out)).unwrap();
                assert_eq!(
                    crate::width::str_width(&s),
                    width as usize,
                    "write_spans {text:?} in {width}"
                );
            }
        }
        // sanitising leaves ordinary text alone, including joiners in emoji
        assert_eq!(
            safe_text("emoji 👩‍💻 ok — “quotes” é"),
            "emoji 👩‍💻 ok — “quotes” é"
        );
        assert_eq!(safe_text("a\tb\nc"), "a b c");
        assert_eq!(safe_text("a\u{202e}b"), "ab");
        assert_eq!(escape_controls("a\x1b[0m\u{9b}b\n"), "a\\x1b[0m\\u{9b}b\\n");
    }
}
