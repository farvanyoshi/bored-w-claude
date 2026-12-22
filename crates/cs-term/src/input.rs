//! Terminal input decoder: turns raw bytes into keys, mouse reports, pastes,
//! focus changes and replies to capability queries.

use cs_api::{Key, KeyInput, Modifiers};

use crate::mouse::{decode_sgr, TermMouse};

/// Replies to queries we sent the terminal.
#[derive(Clone, Debug, PartialEq)]
pub enum Response {
    /// Primary Device Attributes (`CSI ? Ps ; ... c`).
    DeviceAttributes(Vec<u32>),
    /// Secondary Device Attributes (`CSI > Ps ; ... c`).
    SecondaryAttributes(Vec<u32>),
    /// XTVERSION (`DCS > | text ST`).
    Version(String),
    /// `CSI 6 ; height ; width t` — cell size in pixels.
    CellSizePx { width: u32, height: u32 },
    /// `CSI 4 ; height ; width t` — text area size in pixels.
    WindowSizePx { width: u32, height: u32 },
    /// `CSI 8 ; rows ; cols t`.
    TextAreaCells { cols: u32, rows: u32 },
    /// XTSMGRAPHICS (`CSI ? Pi ; Ps ; Pv... S`).
    Graphics {
        item: u32,
        status: u32,
        values: Vec<u32>,
    },
    /// DECRPM (`CSI ? mode ; value $ y`): 0 unknown, 1 set, 2 reset, 3/4 permanent.
    Mode { mode: u32, value: u32 },
    /// iTerm2 `OSC 1337 ; ReportCellSize=h;w[;scale] ST` (points).
    ITermCellSize { width: f32, height: f32, scale: f32 },
    /// Cursor position report (`CSI row ; col R`).
    CursorPosition { row: u32, col: u32 },
    /// Kitty graphics reply (`APC G i=id ; message ST`), "OK" or an error.
    KittyGraphics { id: u32, message: String },
    /// Anything else (raw sequence).
    Other(Vec<u8>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Key(KeyInput),
    Mouse(TermMouse),
    Paste(String),
    FocusIn,
    FocusOut,
    Response(Response),
}

/// Incremental decoder. Feed bytes as they arrive; a lone ESC is only
/// reported as the Escape key by [`InputParser::flush_pending`] (call it
/// when no further input arrived within a short timeout, ~25 ms).
///
/// Sequences longer than any terminal sends (a CSI with more than
/// [`MAX_CSI`] bytes, an OSC, DCS, APC or PM with more than [`MAX_STRING`])
/// are dropped whole, however they are split into reads: nothing of them
/// is kept or typed. A bracketed paste keeps its first [`MAX_PASTE`]
/// bytes.
#[derive(Default)]
pub struct InputParser {
    buf: Vec<u8>,
    paste: Option<Vec<u8>>,
    /// Inside an over-long sequence: the rest of it is dropped as it
    /// arrives, up to its end.
    skip: Option<Skip>,
}

/// CSI sequences are short: one with more bytes than this before its final
/// byte is garbage.
pub const MAX_CSI: usize = 64;
/// The same for OSC, DCS, APC and PM strings (bytes before the terminator).
pub const MAX_STRING: usize = 1 << 16;
/// Pasted text beyond this many bytes is dropped; the paste still lasts
/// until its end marker, so none of it is typed.
pub const MAX_PASTE: usize = 1 << 20;

/// An over-long sequence being dropped, and what ends it.
#[derive(Clone, Copy, Debug)]
enum Skip {
    /// CSI: its final byte (`inter`: intermediate bytes have started).
    Csi { inter: bool },
    /// OSC (BEL or ST) or DCS, APC, PM (ST).
    Str { osc: bool },
}

enum Parsed {
    /// Consumed n bytes, maybe producing an event.
    Done(usize, Option<Event>),
    /// Need more bytes.
    Incomplete,
    /// The rest of the buffer, except its last `usize` bytes, opens an
    /// over-long sequence: drop it, and the rest of the sequence.
    TooLong(Skip, usize),
}

fn key(k: Key, mods: Modifiers) -> Option<Event> {
    Some(Event::Key(KeyInput { key: k, mods }))
}

impl InputParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// True if bytes are buffered waiting for the rest of a sequence, or
    /// an over-long sequence is being dropped.
    pub fn has_pending(&self) -> bool {
        !self.buf.is_empty() || self.skip.is_some()
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Event> {
        self.buf.extend_from_slice(bytes);
        let mut events = Vec::new();
        let mut pos = 0;
        while pos < self.buf.len() {
            if let Some(skip) = self.skip {
                match skip_to_end(skip, &self.buf[pos..]) {
                    Ok(n) => {
                        self.skip = None;
                        pos += n;
                        continue;
                    }
                    Err((skip, keep)) => {
                        self.skip = Some(skip);
                        pos = self.buf.len() - keep;
                        break;
                    }
                }
            }
            if let Some(paste) = self.paste.as_mut() {
                // Inside bracketed paste: collect until ESC [ 201 ~
                let rest = &self.buf[pos..];
                if let Some(end) = find(rest, b"\x1b[201~") {
                    add_pasted(paste, &rest[..end]);
                    let text = String::from_utf8_lossy(paste).into_owned();
                    events.push(Event::Paste(text));
                    self.paste = None;
                    pos += end + 6;
                    continue;
                }
                // keep a possible partial terminator in the buffer
                let keep = partial_suffix(rest, b"\x1b[201~");
                add_pasted(paste, &rest[..rest.len() - keep]);
                pos = self.buf.len() - keep;
                break;
            }
            match self.parse_one(pos) {
                Parsed::Done(n, ev) => {
                    if let Some(Event::Paste(_)) = ev {
                        // start of bracketed paste marker
                        self.paste = Some(Vec::new());
                    } else if let Some(e) = ev {
                        events.push(e);
                    }
                    pos += n;
                }
                Parsed::Incomplete => break,
                Parsed::TooLong(skip, keep) => {
                    self.skip = Some(skip);
                    pos = self.buf.len() - keep;
                    break;
                }
            }
        }
        self.buf.drain(..pos);
        events
    }

    /// Resolve an incomplete sequence after a timeout: a buffered lone ESC
    /// becomes the Escape key; ESC + partial sequence becomes Alt-less keys.
    pub fn flush_pending(&mut self) -> Vec<Event> {
        if self.paste.is_some() {
            return Vec::new();
        }
        if self.skip.take().is_some() {
            // an over-long sequence went quiet before its end: give up on it
            self.buf.clear();
            return Vec::new();
        }
        if self.buf.is_empty() {
            return Vec::new();
        }
        let mut events = Vec::new();
        if self.buf[0] == 0x1b {
            events.push(Event::Key(KeyInput::new(Key::Escape)));
            let rest: Vec<u8> = self.buf.drain(..).skip(1).collect();
            events.extend(self.feed(&rest));
            // anything still incomplete is garbage: drop it
            self.buf.clear();
            self.skip = None;
        } else {
            // incomplete UTF-8: drop it
            self.buf.clear();
        }
        events
    }

    fn parse_one(&self, pos: usize) -> Parsed {
        let b = &self.buf[pos..];
        let c = b[0];
        match c {
            0x1b => self.parse_escape(b),
            b'\r' | b'\n' => Parsed::Done(1, key(Key::Enter, Modifiers::NONE)),
            b'\t' => Parsed::Done(1, key(Key::Tab, Modifiers::NONE)),
            0x7f | 0x08 => Parsed::Done(1, key(Key::Backspace, Modifiers::NONE)),
            0x00 => Parsed::Done(1, Some(Event::Key(KeyInput::ctrl(' ')))),
            0x01..=0x1a => {
                Parsed::Done(1, Some(Event::Key(KeyInput::ctrl((b'a' + c - 1) as char))))
            }
            0x1c..=0x1f => Parsed::Done(
                1,
                Some(Event::Key(KeyInput::ctrl((b'\\' + c - 0x1c) as char))),
            ),
            _ => match decode_utf8(b) {
                Some((ch, n)) => Parsed::Done(n, key(Key::Char(ch), Modifiers::NONE)),
                None if b.len() < utf8_len(c) => Parsed::Incomplete,
                None => Parsed::Done(1, None), // invalid byte: skip
            },
        }
    }

    fn parse_escape(&self, b: &[u8]) -> Parsed {
        if b.len() < 2 {
            return Parsed::Incomplete;
        }
        match b[1] {
            b'[' => parse_csi(b),
            b'O' => {
                if b.len() < 3 {
                    return Parsed::Incomplete;
                }
                let k = match b[2] {
                    b'A' => Some(Key::Up),
                    b'B' => Some(Key::Down),
                    b'C' => Some(Key::Right),
                    b'D' => Some(Key::Left),
                    b'H' => Some(Key::Home),
                    b'F' => Some(Key::End),
                    b'P' => Some(Key::F(1)),
                    b'Q' => Some(Key::F(2)),
                    b'R' => Some(Key::F(3)),
                    b'S' => Some(Key::F(4)),
                    b'M' => Some(Key::Enter),
                    _ => None,
                };
                Parsed::Done(3, k.and_then(|k| key(k, Modifiers::NONE)))
            }
            b'P' | b']' | b'_' | b'^' => parse_string_seq(b),
            0x1b => Parsed::Done(1, key(Key::Escape, Modifiers::NONE)),
            _ => {
                // Alt + key
                let alt = Modifiers {
                    alt: true,
                    ..Modifiers::NONE
                };
                let rest = &b[1..];
                let c = rest[0];
                let k = match c {
                    b'\r' | b'\n' => Some(KeyInput {
                        key: Key::Enter,
                        mods: alt,
                    }),
                    0x7f | 0x08 => Some(KeyInput {
                        key: Key::Backspace,
                        mods: alt,
                    }),
                    b'\t' => Some(KeyInput {
                        key: Key::Tab,
                        mods: alt,
                    }),
                    0x01..=0x1a => Some(KeyInput {
                        key: Key::Char((b'a' + c - 1) as char),
                        mods: Modifiers {
                            alt: true,
                            ctrl: true,
                            ..Modifiers::NONE
                        },
                    }),
                    _ => match decode_utf8(rest) {
                        Some((ch, n)) => {
                            return Parsed::Done(
                                1 + n,
                                Some(Event::Key(KeyInput {
                                    key: Key::Char(ch),
                                    mods: alt,
                                })),
                            )
                        }
                        None if rest.len() < utf8_len(c) => return Parsed::Incomplete,
                        None => None,
                    },
                };
                Parsed::Done(2, k.map(Event::Key))
            }
        }
    }
}

fn utf8_len(first: u8) -> usize {
    match first {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 1,
    }
}

fn decode_utf8(b: &[u8]) -> Option<(char, usize)> {
    let n = utf8_len(b[0]);
    if b.len() < n {
        return None;
    }
    let s = std::str::from_utf8(&b[..n]).ok()?;
    s.chars().next().map(|c| (c, n))
}

/// Add pasted bytes, up to [`MAX_PASTE`] in all.
fn add_pasted(paste: &mut Vec<u8>, bytes: &[u8]) {
    let room = MAX_PASTE.saturating_sub(paste.len());
    paste.extend_from_slice(&bytes[..bytes.len().min(room)]);
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Length of the longest suffix of `hay` that is a proper prefix of `needle`.
fn partial_suffix(hay: &[u8], needle: &[u8]) -> usize {
    (1..needle.len())
        .rev()
        .find(|&k| hay.len() >= k && hay[hay.len() - k..] == needle[..k])
        .unwrap_or(0)
}

fn parse_params(s: &[u8]) -> Vec<u32> {
    if s.is_empty() {
        return Vec::new();
    }
    s.split(|&c| c == b';')
        .map(|p| {
            // sub-parameters (colon) -> take the first
            let p = p.split(|&c| c == b':').next().unwrap_or(&[]);
            std::str::from_utf8(p)
                .ok()
                .and_then(|t| t.parse().ok())
                .unwrap_or(0)
        })
        .collect()
}

fn parse_csi(b: &[u8]) -> Parsed {
    // b = ESC [ ...
    let mut i = 2;
    let start = i;
    // a pointer dragged out of the window can have negative SGR-Pixels
    // coordinates: there "-" is part of a number
    let mouse = b.get(2) == Some(&b'<');
    while i < b.len() && ((0x30..=0x3f).contains(&b[i]) || mouse && b[i] == b'-') {
        i += 1;
    }
    let params_end = i;
    while i < b.len() && (0x20..=0x2f).contains(&b[i]) {
        i += 1;
    }
    let inter = &b[params_end..i];
    if i >= b.len() {
        // garbage: CSI sequences are short
        if b.len() > MAX_CSI {
            let inter = !inter.is_empty();
            return Parsed::TooLong(Skip::Csi { inter }, 0);
        }
        return Parsed::Incomplete;
    }
    let fin = b[i];
    let n = i + 1;
    if i > MAX_CSI {
        return Parsed::Done(n, None);
    }
    let raw = &b[start..params_end];
    let (private, params_raw) = match raw.first() {
        Some(&p @ (b'<' | b'=' | b'>' | b'?')) => (Some(p), &raw[1..]),
        _ => (None, raw),
    };
    let params = parse_params(params_raw);
    let p = |k: usize| params.get(k).copied().unwrap_or(0);
    let mods = if params.len() >= 2 {
        Modifiers::from_xterm_param(p(1))
    } else {
        Modifiers::NONE
    };

    let ev = match (private, inter, fin) {
        (Some(b'<'), [], b'M' | b'm') if params.len() >= 3 => {
            decode_sgr(p(0), p(1), p(2), fin == b'M').map(Event::Mouse)
        }
        (Some(b'?'), [], b'c') => Some(Event::Response(Response::DeviceAttributes(params))),
        (Some(b'>'), [], b'c') => Some(Event::Response(Response::SecondaryAttributes(params))),
        (Some(b'?'), [], b'S') => Some(Event::Response(Response::Graphics {
            item: p(0),
            status: p(1),
            values: params.get(2..).map(|v| v.to_vec()).unwrap_or_default(),
        })),
        (Some(b'?'), [b'$'], b'y') => Some(Event::Response(Response::Mode {
            mode: p(0),
            value: p(1),
        })),
        (None, [], b't') => match p(0) {
            4 => Some(Event::Response(Response::WindowSizePx {
                height: p(1),
                width: p(2),
            })),
            6 => Some(Event::Response(Response::CellSizePx {
                height: p(1),
                width: p(2),
            })),
            8 => Some(Event::Response(Response::TextAreaCells {
                rows: p(1),
                cols: p(2),
            })),
            _ => Some(Event::Response(Response::Other(b[..n].to_vec()))),
        },
        (None, [], b'I') if params.is_empty() => Some(Event::FocusIn),
        (None, [], b'O') if params.is_empty() => Some(Event::FocusOut),
        (None, [], b'~') => {
            if p(0) == 200 {
                Some(Event::Paste(String::new())) // marker: start of paste
            } else {
                let k = match p(0) {
                    1 | 7 => Some(Key::Home),
                    2 => Some(Key::Insert),
                    3 => Some(Key::Delete),
                    4 | 8 => Some(Key::End),
                    5 => Some(Key::PageUp),
                    6 => Some(Key::PageDown),
                    11..=15 => Some(Key::F((p(0) - 10) as u8)),
                    17..=21 => Some(Key::F((p(0) - 11) as u8)),
                    23..=24 => Some(Key::F((p(0) - 12) as u8)),
                    _ => None,
                };
                k.map(|k| Event::Key(KeyInput { key: k, mods }))
            }
        }
        (None, [], b'A' | b'B' | b'C' | b'D' | b'H' | b'F' | b'Z' | b'P' | b'Q' | b'S') => {
            let k = match fin {
                b'A' => Key::Up,
                b'B' => Key::Down,
                b'C' => Key::Right,
                b'D' => Key::Left,
                b'H' => Key::Home,
                b'F' => Key::End,
                b'Z' => Key::BackTab,
                b'P' => Key::F(1),
                b'Q' => Key::F(2),
                _ => Key::F(4),
            };
            Some(Event::Key(KeyInput { key: k, mods }))
        }
        (None, [], b'R') => {
            if params.len() == 2 && p(0) == 1 && p(1) > 1 {
                Some(Event::Key(KeyInput {
                    key: Key::F(3),
                    mods,
                }))
            } else {
                Some(Event::Response(Response::CursorPosition {
                    row: p(0),
                    col: p(1),
                }))
            }
        }
        (None, [], b'u') => {
            // CSI unicode ; modifiers u  (kitty / fixterms)
            char::from_u32(p(0)).map(|c| {
                let k = match c as u32 {
                    13 => Key::Enter,
                    9 => Key::Tab,
                    27 => Key::Escape,
                    127 | 8 => Key::Backspace,
                    _ => Key::Char(c),
                };
                Event::Key(KeyInput { key: k, mods })
            })
        }
        _ => Some(Event::Response(Response::Other(b[..n].to_vec()))),
    };
    Parsed::Done(n, ev)
}

/// Where the CSI parameter bytes (0x30–0x3f), then intermediate bytes
/// (0x20–0x2f) of `b` end: `Ok` with the index of the final byte (any other
/// byte), or `Err` with whether intermediates have started.
fn csi_final(b: &[u8], mut inter: bool) -> Result<usize, bool> {
    for (i, &c) in b.iter().enumerate() {
        match c {
            0x30..=0x3f if !inter => {}
            0x20..=0x2f => inter = true,
            _ => return Ok(i),
        }
    }
    Err(inter)
}

/// The end of a string sequence's body `b`.
enum StrEnd {
    /// The terminator starts at the first index and ends before the second.
    At(usize, usize),
    /// `b` ends with an ESC that may start ST.
    Partial,
    /// No terminator yet.
    Open,
}

/// Find the terminator of a string sequence: ST (ESC \) or, for OSC, BEL.
fn string_end(b: &[u8], osc: bool) -> StrEnd {
    for (i, &c) in b.iter().enumerate() {
        match c {
            0x07 if osc => return StrEnd::At(i, i + 1),
            0x1b if i + 1 == b.len() => return StrEnd::Partial,
            0x1b if b[i + 1] == b'\\' => return StrEnd::At(i, i + 2),
            _ => {}
        }
    }
    StrEnd::Open
}

/// Dropping an over-long sequence: `Ok(n)` if it ends with `b[n - 1]`,
/// otherwise the state to go on with and how many bytes at the end of `b`
/// to keep (an ESC that may start ST).
fn skip_to_end(skip: Skip, b: &[u8]) -> Result<usize, (Skip, usize)> {
    match skip {
        Skip::Csi { inter } => match csi_final(b, inter) {
            Ok(i) => Ok(i + 1),
            Err(inter) => Err((Skip::Csi { inter }, 0)),
        },
        Skip::Str { osc } => match string_end(b, osc) {
            StrEnd::At(_, n) => Ok(n),
            StrEnd::Partial => Err((skip, 1)),
            StrEnd::Open => Err((skip, 0)),
        },
    }
}

/// DCS / OSC / APC / PM: terminated by ST (ESC \) or, for OSC, BEL.
fn parse_string_seq(b: &[u8]) -> Parsed {
    let kind = b[1];
    let osc = kind == b']';
    // (the limits count from the ESC that opens the sequence)
    match string_end(&b[2..], osc) {
        // longer than any terminal's reply: garbage
        StrEnd::At(t, n) if 2 + t > MAX_STRING => Parsed::Done(2 + n, None),
        StrEnd::At(t, n) => Parsed::Done(2 + n, string_response(kind, &b[2..2 + t])),
        // the last byte is an ESC that may start ST: keep it
        StrEnd::Partial if b.len() - 1 > MAX_STRING => Parsed::TooLong(Skip::Str { osc }, 1),
        StrEnd::Open if b.len() > MAX_STRING => Parsed::TooLong(Skip::Str { osc }, 0),
        StrEnd::Partial | StrEnd::Open => Parsed::Incomplete,
    }
}

fn string_response(kind: u8, body: &[u8]) -> Option<Event> {
    match kind {
        b'P' if body.starts_with(b">|") => Some(Event::Response(Response::Version(
            String::from_utf8_lossy(&body[2..]).into_owned(),
        ))),
        b']' if body.starts_with(b"1337;ReportCellSize=") => {
            let v: Vec<f32> = std::str::from_utf8(&body[20..])
                .ok()?
                .split(';')
                .filter_map(|s| s.parse().ok())
                .collect();
            Some(Event::Response(Response::ITermCellSize {
                height: *v.first()?,
                width: *v.get(1)?,
                scale: v.get(2).copied().unwrap_or(1.0),
            }))
        }
        b'_' if body.first() == Some(&b'G') => {
            let rest = &body[1..];
            let (keys, msg) = match rest.iter().position(|&b| b == b';') {
                Some(i) => (&rest[..i], &rest[i + 1..]),
                None => (rest, &[][..]),
            };
            let id = keys
                .split(|&b| b == b',')
                .find_map(|kv| kv.strip_prefix(b"i="))
                .and_then(|v| std::str::from_utf8(v).ok()?.parse().ok())
                .unwrap_or(0);
            Some(Event::Response(Response::KittyGraphics {
                id,
                message: String::from_utf8_lossy(msg).into_owned(),
            }))
        }
        _ => Some(Event::Response(Response::Other(body.to_vec()))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mouse::{TermButton, TermMouseKind};

    fn keys(p: &mut InputParser, s: &[u8]) -> Vec<Event> {
        p.feed(s)
    }

    #[test]
    fn plain_and_control_keys() {
        let mut p = InputParser::new();
        let ev = keys(&mut p, b"a\x01\r\x7f\t");
        assert_eq!(
            ev,
            vec![
                Event::Key(KeyInput::new(Key::Char('a'))),
                Event::Key(KeyInput::ctrl('a')),
                Event::Key(KeyInput::new(Key::Enter)),
                Event::Key(KeyInput::new(Key::Backspace)),
                Event::Key(KeyInput::new(Key::Tab)),
            ]
        );
    }

    #[test]
    fn utf8_split_across_reads() {
        let mut p = InputParser::new();
        let s = "é日".as_bytes();
        assert!(p.feed(&s[..1]).is_empty());
        let ev = p.feed(&s[1..4]);
        assert_eq!(ev, vec![Event::Key(KeyInput::new(Key::Char('é')))]);
        let ev = p.feed(&s[4..]);
        assert_eq!(ev, vec![Event::Key(KeyInput::new(Key::Char('日')))]);
    }

    #[test]
    fn escape_needs_timeout() {
        let mut p = InputParser::new();
        assert!(p.feed(b"\x1b").is_empty());
        assert!(p.has_pending());
        assert_eq!(
            p.flush_pending(),
            vec![Event::Key(KeyInput::new(Key::Escape))]
        );
        // ESC followed by char = Alt
        let ev = p.feed(b"\x1bx");
        assert_eq!(
            ev,
            vec![Event::Key(KeyInput {
                key: Key::Char('x'),
                mods: Modifiers {
                    alt: true,
                    ..Modifiers::NONE
                }
            })]
        );
    }

    #[test]
    fn csi_keys_with_modifiers() {
        let mut p = InputParser::new();
        let ev = p.feed(b"\x1b[A\x1b[1;5C\x1b[5~\x1b[3;2~\x1bOP\x1b[15~\x1b[Z");
        let k: Vec<_> = ev
            .into_iter()
            .map(|e| match e {
                Event::Key(k) => k,
                _ => panic!(),
            })
            .collect();
        assert_eq!(k[0], KeyInput::new(Key::Up));
        assert_eq!(
            k[1],
            KeyInput {
                key: Key::Right,
                mods: Modifiers {
                    ctrl: true,
                    ..Modifiers::NONE
                }
            }
        );
        assert_eq!(k[2], KeyInput::new(Key::PageUp));
        assert_eq!(
            k[3],
            KeyInput {
                key: Key::Delete,
                mods: Modifiers {
                    shift: true,
                    ..Modifiers::NONE
                }
            }
        );
        assert_eq!(k[4], KeyInput::new(Key::F(1)));
        assert_eq!(k[5], KeyInput::new(Key::F(5)));
        assert_eq!(k[6], KeyInput::new(Key::BackTab));
    }

    #[test]
    fn sgr_mouse() {
        let mut p = InputParser::new();
        let ev = p.feed(b"\x1b[<0;10;5M\x1b[<0;10;5m\x1b[<35;11;6M\x1b[<65;1;1M\x1b[<20;3;4M");
        let m: Vec<TermMouse> = ev
            .into_iter()
            .map(|e| match e {
                Event::Mouse(m) => m,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(m[0].kind, TermMouseKind::Press(TermButton::Left));
        assert_eq!((m[0].x, m[0].y), (9, 4));
        assert_eq!(m[1].kind, TermMouseKind::Release(TermButton::Left));
        assert_eq!(m[2].kind, TermMouseKind::Motion);
        assert_eq!(m[3].kind, TermMouseKind::Wheel { dx: 0, dy: 1 });
        assert!(m[4].mods.ctrl && m[4].mods.shift);
    }

    #[test]
    fn sgr_mouse_at_the_edges() {
        let mut p = InputParser::new();
        // dragged out to the left and above; kitty's "left the window";
        // a wheel "release", which some terminals send
        let ev = p.feed(b"\x1b[<32;-12;-3M\x1b[<291;5;5M\x1b[<64;5;5m\x1b[<0;-1;7m");
        let m: Vec<_> = ev
            .iter()
            .map(|e| match e {
                Event::Mouse(m) => (m.kind, m.x, m.y),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            m,
            [
                (TermMouseKind::Drag(TermButton::Left), 0, 0),
                (TermMouseKind::Leave, 0, 0),
                (TermMouseKind::Release(TermButton::Left), 0, 6),
            ]
        );
    }

    #[test]
    fn responses() {
        let mut p = InputParser::new();
        let ev = p.feed(b"\x1b[?63;1;2;4;6c\x1bP>|XTerm(390)\x1b\\\x1b[6;20;10t\x1b[?1;0;256S\x1b[?1016;2$y\x1b]1337;ReportCellSize=17.0;8.0;2.0\x07");
        assert_eq!(
            ev[0],
            Event::Response(Response::DeviceAttributes(vec![63, 1, 2, 4, 6]))
        );
        assert_eq!(
            ev[1],
            Event::Response(Response::Version("XTerm(390)".into()))
        );
        assert_eq!(
            ev[2],
            Event::Response(Response::CellSizePx {
                width: 10,
                height: 20
            })
        );
        assert_eq!(
            ev[3],
            Event::Response(Response::Graphics {
                item: 1,
                status: 0,
                values: vec![256]
            })
        );
        assert_eq!(
            ev[4],
            Event::Response(Response::Mode {
                mode: 1016,
                value: 2
            })
        );
        assert_eq!(
            ev[5],
            Event::Response(Response::ITermCellSize {
                width: 8.0,
                height: 17.0,
                scale: 2.0
            })
        );
    }

    #[test]
    fn kitty_graphics_replies() {
        let mut p = InputParser::new();
        // split across reads, followed by a key: the reply never becomes input
        assert!(p.feed(b"\x1b_Gi=31;O").is_empty());
        let ev = p.feed(b"K\x1b\\\x1b_Gi=7,p=1;ENOENT:no such image\x1b\\x");
        assert_eq!(
            ev[0],
            Event::Response(Response::KittyGraphics {
                id: 31,
                message: "OK".into()
            })
        );
        assert_eq!(
            ev[1],
            Event::Response(Response::KittyGraphics {
                id: 7,
                message: "ENOENT:no such image".into()
            })
        );
        assert_eq!(ev[2], Event::Key(KeyInput::new(Key::Char('x'))));
    }

    #[test]
    fn bracketed_paste_split() {
        let mut p = InputParser::new();
        assert!(p.feed(b"\x1b[200~hello \x1b[2").is_empty());
        let ev = p.feed(b"01~x");
        assert_eq!(
            ev,
            vec![
                Event::Paste("hello ".into()),
                Event::Key(KeyInput::new(Key::Char('x')))
            ]
        );
    }

    /// Bytes the parser keeps between reads: an unfinished sequence, or
    /// the text of a paste that has not ended yet.
    fn held(p: &InputParser) -> usize {
        p.buf.len() + p.paste.as_ref().map_or(0, Vec::len)
    }

    /// Feed `open`, then 10 MB of `unit` repeated, 4 KiB at a time as the
    /// session reads the tty, then `end` and a key. Returns what went
    /// wrong, and the text of the paste events.
    fn ten_megabytes(open: &[u8], unit: &[u8], end: &[u8]) -> (Vec<String>, Vec<String>) {
        let keys = |events: &[Event]| events.iter().filter(|e| matches!(e, Event::Key(_))).count();
        let name = String::from_utf8_lossy(open).escape_debug().to_string();
        let mut failures = Vec::new();
        let mut p = InputParser::new();
        let chunk: Vec<u8> = unit.iter().copied().cycle().take(4096).collect();
        let mut typed = keys(&p.feed(open));
        let mut most = 0;
        for _ in 0..(10 << 20) / chunk.len() {
            typed += keys(&p.feed(&chunk));
            most = most.max(held(&p));
        }
        let tail = p.feed(end);
        typed += keys(&tail);
        let pastes: Vec<String> = tail
            .iter()
            .filter_map(|e| match e {
                Event::Paste(t) => Some(t.clone()),
                _ => None,
            })
            .collect();
        if typed > 0 {
            failures.push(format!("{name}: the body came out as {typed} keys"));
        }
        if most > 2 << 20 {
            failures.push(format!("{name}: the parser held {most} bytes"));
        }
        let after = p.feed(b"x");
        if after != [Event::Key(KeyInput::new(Key::Char('x')))] || p.has_pending() {
            failures.push(format!("{name}: 'x' afterwards gave {after:?}"));
        }
        (failures, pastes)
    }

    /// 10 MB inside one OSC, DCS, APC, PM or CSI sequence: the parser's
    /// memory stays bounded, and nothing of the body comes out as keys.
    #[test]
    fn ten_megabyte_sequences_are_dropped_not_typed() {
        let mut failures = Vec::new();
        for (open, unit, end) in [
            (&b"\x1b]52;c;"[..], &b"QUJDREVGR0g="[..], &b"\x07"[..]),
            (b"\x1bP", b"tmux;x", b"\x1b\\"),
            (b"\x1b_Gi=1;", b"OK", b"\x1b\\"),
            (b"\x1b^", b"privacy", b"\x1b\\"),
            (b"\x1b[?", b"1;", b"c"),
        ] {
            failures.extend(ten_megabytes(open, unit, end).0);
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// A 10 MB paste: the parser keeps a bounded part of it, delivers that
    /// as one paste when the end marker comes, and types nothing.
    #[test]
    fn a_ten_megabyte_paste_is_capped() {
        let (mut failures, pastes) = ten_megabytes(b"\x1b[200~", b"pasted ", b"\x1b[201~");
        match pastes.as_slice() {
            [text] if text.len() > 2 << 20 => {
                failures.push(format!("a paste event of {} bytes", text.len()))
            }
            [text] if !text.starts_with("pasted pasted ") => {
                failures.push(format!("paste text {:?}", &text[..text.len().min(40)]))
            }
            // the first MAX_PASTE bytes, and nothing else
            [text] if text.len() != MAX_PASTE => {
                failures.push(format!("a {}-byte paste", text.len()))
            }
            [_] => {}
            other => failures.push(format!("{} paste events", other.len())),
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
