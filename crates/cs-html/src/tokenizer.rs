//! HTML tokenizer (after the WHATWG states, simplified where real pages
//! don't care): tags and attributes, comments, doctypes, CDATA, raw text
//! (`script`, `style`, ...), RCDATA (`title`, `textarea`) and character
//! references.

use cs_dom::Attr;

use crate::doctype::Mode;

#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    Doctype {
        name: String,
        /// The public and system identifiers.
        ids: [String; 2],
        mode: Mode,
    },
    StartTag {
        name: String,
        attrs: Vec<Attr>,
        self_closing: bool,
    },
    EndTag {
        name: String,
    },
    Text(String),
    Comment(String),
    Eof,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawKind {
    /// No character references (script, style, xmp, iframe, noembed, noframes, noscript).
    RawText,
    /// Character references decoded (title, textarea).
    RcData,
    /// Everything until EOF.
    PlainText,
}

/// Most input one document (or one `innerHTML` value) may have, in bytes
/// of text, `document.write` included (F9). Text past it is dropped.
pub const MAX_INPUT: usize = 64 << 20;

/// `s` cut to at most `max` bytes, at a character boundary.
pub fn clip(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

pub struct Tokenizer {
    input: String,
    /// Input was dropped at [`MAX_INPUT`].
    pub clipped: bool,
    pos: usize,
    raw: Option<(String, RawKind)>,
    pending: Vec<Token>,
    /// Inside SVG/MathML (CDATA sections allowed).
    pub foreign: bool,
}

fn is_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0C' | '\r')
}

/// Normalize newlines and remove NULs (input stream preprocessing).
pub fn preprocess(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\0' => out.push('\u{FFFD}'),
            c => out.push(c),
        }
    }
    out
}

/// Decode character references in `s` (attribute values when `in_attr`).
pub fn decode_entities(s: &str, in_attr: bool) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    while i < s.len() {
        if b[i] != b'&' {
            let ch = s[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        match decode_one(&s[i + 1..], in_attr) {
            Some((text, used)) => {
                out.push_str(&text);
                i += 1 + used;
            }
            None => {
                out.push('&');
                i += 1;
            }
        }
    }
    out
}

/// Decode a reference at the start of `s` (after '&'). Returns the text
/// and the number of bytes consumed.
fn decode_one(s: &str, in_attr: bool) -> Option<(String, usize)> {
    let b = s.as_bytes();
    if b.first() == Some(&b'#') {
        let (hex, start) = if matches!(b.get(1), Some(b'x' | b'X')) {
            (true, 2)
        } else {
            (false, 1)
        };
        let mut end = start;
        while end < b.len()
            && (if hex {
                b[end].is_ascii_hexdigit()
            } else {
                b[end].is_ascii_digit()
            })
        {
            end += 1;
        }
        if end == start {
            return None;
        }
        let digits = &s[start..end];
        let mut v = u32::from_str_radix(digits, if hex { 16 } else { 10 }).unwrap_or(0x110000);
        // Windows-1252 remapping for C1 controls, per the spec
        const C1: [u32; 32] = [
            0x20AC, 0x81, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160,
            0x2039, 0x0152, 0x8D, 0x017D, 0x8F, 0x90, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022,
            0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x9D, 0x017E, 0x0178,
        ];
        if (0x80..0xA0).contains(&v) {
            v = C1[(v - 0x80) as usize];
        }
        let c = if v == 0 || v > 0x10FFFF || (0xD800..=0xDFFF).contains(&v) {
            '\u{FFFD}'
        } else {
            char::from_u32(v).unwrap_or('\u{FFFD}')
        };
        let used = if b.get(end) == Some(&b';') {
            end + 1
        } else {
            end
        };
        return Some((c.to_string(), used));
    }
    // named: longest match among alphanumerics
    let mut end = 0;
    while end < b.len() && end < 40 && b[end].is_ascii_alphanumeric() {
        end += 1;
    }
    if end == 0 {
        return None;
    }
    if b.get(end) == Some(&b';') {
        if let Some((cp, _)) = crate::entities::lookup(&s[..end]) {
            return Some((
                char::from_u32(cp).unwrap_or('\u{FFFD}').to_string(),
                end + 1,
            ));
        }
    }
    // legacy references without ';' (longest prefix)
    for len in (2..=end).rev() {
        if let Some((cp, legacy)) = crate::entities::lookup(&s[..len]) {
            if !legacy {
                continue;
            }
            if in_attr {
                if let Some(&next) = b.get(len) {
                    if next.is_ascii_alphanumeric() || next == b'=' {
                        return None;
                    }
                }
            }
            return Some((char::from_u32(cp).unwrap_or('\u{FFFD}').to_string(), len));
        }
    }
    None
}

impl Tokenizer {
    pub fn new(input: &str) -> Tokenizer {
        let clipped = input.len() > MAX_INPUT;
        Tokenizer {
            input: preprocess(clip(input, MAX_INPUT)),
            clipped,
            pos: 0,
            raw: None,
            pending: Vec::new(),
            foreign: false,
        }
    }

    /// Switch to raw-text mode until `</name>`.
    pub fn set_raw(&mut self, name: &str, kind: RawKind) {
        self.raw = Some((name.to_string(), kind));
    }

    /// Insert text at the current position (document.write).
    pub fn insert(&mut self, s: &str) {
        self.insert_at(self.pos, s);
    }

    /// Insert `s` at byte offset `at` (≥ the read position); returns the
    /// offset just after it.
    pub fn insert_at(&mut self, at: usize, s: &str) -> usize {
        let room = MAX_INPUT.saturating_sub(self.input.len());
        if s.len() > room {
            self.clipped = true;
        }
        let s = preprocess(clip(s, room));
        let at = at.clamp(self.pos, self.input.len());
        self.input.insert_str(at, &s);
        at + s.len()
    }

    /// Byte offset of the next character to read.
    pub fn position(&self) -> usize {
        self.pos
    }

    pub fn at_eof(&self) -> bool {
        self.pos >= self.input.len() && self.pending.is_empty()
    }

    pub(crate) fn rest(&self) -> &str {
        &self.input[self.pos..]
    }

    /// Skip a single leading newline (after `<pre>`, `<textarea>`, `<listing>`).
    pub fn skip_newline(&mut self) {
        if self.rest().starts_with('\n') {
            self.pos += 1;
        }
    }

    pub fn next_token(&mut self) -> Token {
        if !self.pending.is_empty() {
            return self.pending.remove(0);
        }
        if self.pos >= self.input.len() {
            return Token::Eof;
        }
        if let Some((name, kind)) = self.raw.clone() {
            return self.raw_text(&name, kind);
        }
        let rest = self.rest();
        if rest.starts_with('<') {
            if let Some(t) = self.markup() {
                return t;
            }
            // not markup: '<' is literal text
            self.pos += 1;
            let mut text = String::from("<");
            text.push_str(&self.text_run());
            return Token::Text(text);
        }
        Token::Text(self.text_run())
    }

    fn text_run(&mut self) -> String {
        let rest = self.rest();
        let end = rest.find('<').unwrap_or(rest.len());
        let raw = &rest[..end];
        let s = decode_entities(raw, false);
        self.pos += end;
        s
    }

    fn raw_text(&mut self, name: &str, kind: RawKind) -> Token {
        let rest = &self.input[self.pos..];
        if kind == RawKind::PlainText {
            let t = rest.to_string();
            self.pos = self.input.len();
            return Token::Text(t);
        }
        // find "</name" followed by whitespace, '/' or '>'
        let lower_name = name.to_ascii_lowercase();
        let bytes = rest.as_bytes();
        let mut i = 0;
        let mut end = rest.len();
        while let Some(off) = rest[i..].find("</") {
            let j = i + off;
            let after = j + 2;
            if rest.len() >= after + lower_name.len()
                && bytes[after..after + lower_name.len()]
                    .eq_ignore_ascii_case(lower_name.as_bytes())
                && matches!(
                    bytes.get(after + lower_name.len()),
                    None | Some(b' ' | b'\t' | b'\n' | b'\x0C' | b'/' | b'>')
                )
            {
                end = j;
                break;
            }
            i = j + 2;
        }
        let text = &rest[..end];
        let t = if kind == RawKind::RcData {
            decode_entities(text, false)
        } else {
            text.to_string()
        };
        self.pos += end;
        self.raw = None;
        if end < rest.len() {
            // consume the end tag
            let close = self.input[self.pos..]
                .find('>')
                .map(|p| self.pos + p + 1)
                .unwrap_or(self.input.len());
            self.pos = close;
            self.pending.push(Token::EndTag { name: lower_name });
        } else {
            self.pending.push(Token::EndTag { name: lower_name });
        }
        if t.is_empty() {
            return self.pending.remove(0);
        }
        Token::Text(t)
    }

    /// Try to read markup at '<'. Returns None if it is literal text.
    fn markup(&mut self) -> Option<Token> {
        let rest = self.rest();
        let b = rest.as_bytes();
        let c1 = *b.get(1)?;
        if c1.is_ascii_alphabetic() {
            return Some(self.start_tag());
        }
        if c1 == b'/' {
            let c2 = *b.get(2).unwrap_or(&b'>');
            if c2.is_ascii_alphabetic() {
                return Some(self.end_tag());
            }
            if c2 == b'>' {
                self.pos += 3; // "</>" is ignored
                return Some(Token::Text(String::new()));
            }
            return Some(self.bogus_comment(2));
        }
        if c1 == b'!' {
            if rest.starts_with("<!--") {
                let body_start = self.pos + 4;
                let body = &self.input[body_start..];
                // "<!-->" and "<!--->" are empty comments
                if body.starts_with('>') {
                    self.pos = body_start + 1;
                    return Some(Token::Comment(String::new()));
                }
                if body.starts_with("->") {
                    self.pos = body_start + 2;
                    return Some(Token::Comment(String::new()));
                }
                let end = body.find("-->").or_else(|| body.find("--!>"));
                let (text, used) = match end {
                    Some(e) => (
                        body[..e].to_string(),
                        e + if body[e..].starts_with("--!>") { 4 } else { 3 },
                    ),
                    None => (body.to_string(), body.len()),
                };
                self.pos = body_start + used;
                return Some(Token::Comment(text));
            }
            if rest.len() >= 9 && rest.as_bytes()[2..9].eq_ignore_ascii_case(b"doctype") {
                let end = rest.find('>').unwrap_or(rest.len());
                let (name, ids, mode) = crate::doctype::parse(&rest[9..end], end < rest.len());
                self.pos += (end + 1).min(rest.len());
                return Some(Token::Doctype { name, ids, mode });
            }
            if let Some(body) = rest.strip_prefix("<![CDATA[") {
                if self.foreign {
                    let end = body.find("]]>").unwrap_or(body.len());
                    let t = body[..end].to_string();
                    self.pos += 9 + (end + 3).min(body.len());
                    return Some(Token::Text(t));
                }
                return Some(self.bogus_comment(2));
            }
            return Some(self.bogus_comment(2));
        }
        if c1 == b'?' {
            return Some(self.bogus_comment(1));
        }
        None
    }

    fn bogus_comment(&mut self, skip: usize) -> Token {
        let rest = self.rest();
        let end = rest.find('>').unwrap_or(rest.len());
        let text = rest[skip.min(end)..end].to_string();
        self.pos += (end + 1).min(rest.len());
        Token::Comment(text)
    }

    fn end_tag(&mut self) -> Token {
        let rest = self.rest();
        let name_end = rest[2..]
            .find(|c: char| is_ws(c) || c == '/' || c == '>')
            .map(|p| p + 2)
            .unwrap_or(rest.len());
        let name = rest[2..name_end].to_ascii_lowercase();
        let close = rest[name_end..]
            .find('>')
            .map(|p| name_end + p + 1)
            .unwrap_or(rest.len());
        self.pos += close;
        Token::EndTag { name }
    }

    fn start_tag(&mut self) -> Token {
        let s = &self.input;
        let mut i = self.pos + 1;
        let start = i;
        while i < s.len() {
            let c = s[i..].chars().next().unwrap();
            if is_ws(c) || c == '/' || c == '>' {
                break;
            }
            i += c.len_utf8();
        }
        let name = if self.foreign {
            s[start..i].to_string()
        } else {
            s[start..i].to_ascii_lowercase()
        };
        let mut attrs: Vec<Attr> = Vec::new();
        // names seen so far, once a tag has enough attributes that scanning
        // the list for each new one would be quadratic
        let mut seen: Option<std::collections::HashSet<String>> = None;
        let mut self_closing = false;
        loop {
            // skip whitespace
            while i < s.len() && is_ws(s.as_bytes()[i] as char) {
                i += 1;
            }
            if i >= s.len() {
                break;
            }
            let c = s.as_bytes()[i];
            if c == b'>' {
                i += 1;
                break;
            }
            if c == b'/' {
                i += 1;
                if s.as_bytes().get(i) == Some(&b'>') {
                    self_closing = true;
                    i += 1;
                    break;
                }
                continue;
            }
            // attribute name (first char may be '=', or longer than a byte)
            let an_start = i;
            i += s[i..].chars().next().map_or(1, char::len_utf8);
            while i < s.len() {
                let ch = s[i..].chars().next().unwrap();
                if is_ws(ch) || ch == '/' || ch == '>' || ch == '=' {
                    break;
                }
                i += ch.len_utf8();
            }
            let raw_name = &s[an_start..i];
            let aname = if self.foreign {
                raw_name.to_string()
            } else {
                raw_name.to_ascii_lowercase()
            };
            while i < s.len() && is_ws(s.as_bytes()[i] as char) {
                i += 1;
            }
            let mut value = String::new();
            if s.as_bytes().get(i) == Some(&b'=') {
                i += 1;
                while i < s.len() && is_ws(s.as_bytes()[i] as char) {
                    i += 1;
                }
                match s.as_bytes().get(i) {
                    Some(&q @ (b'"' | b'\'')) => {
                        let vstart = i + 1;
                        let vend = s[vstart..]
                            .find(q as char)
                            .map(|p| vstart + p)
                            .unwrap_or(s.len());
                        value = decode_entities(&s[vstart..vend], true);
                        i = (vend + 1).min(s.len());
                    }
                    Some(_) => {
                        let vstart = i;
                        while i < s.len() {
                            let ch = s[i..].chars().next().unwrap();
                            if is_ws(ch) || ch == '>' {
                                break;
                            }
                            i += ch.len_utf8();
                        }
                        value = decode_entities(&s[vstart..i], true);
                    }
                    None => {}
                }
            }
            if attrs.len() == 32 && seen.is_none() {
                seen = Some(attrs.iter().map(|a| a.name.clone()).collect());
            }
            let duplicate = match &mut seen {
                Some(set) => !set.insert(aname.clone()),
                None => attrs.iter().any(|a| a.name == aname),
            };
            if !duplicate {
                attrs.push(Attr { name: aname, value });
            }
        }
        self.pos = i;
        Token::StartTag {
            name,
            attrs,
            self_closing,
        }
    }
}

#[cfg(test)]
mod tests {

    /// F9: input is held to MAX_INPUT, `document.write` included, and is
    /// cut at a character boundary.
    #[test]
    fn input_is_clipped() {
        assert_eq!(clip("aé", 2), "a");
        assert_eq!(clip("aé", 3), "aé");
        let mut t = Tokenizer::new("<p>");
        assert!(!t.clipped);
        let big = "x".repeat(MAX_INPUT);
        let end = t.insert_at(3, &big);
        assert!(t.clipped);
        assert_eq!(end, MAX_INPUT);
        assert_eq!(t.insert_at(end, "more"), end, "nothing more is taken");
    }

    use super::*;

    fn all(s: &str) -> Vec<Token> {
        let mut t = Tokenizer::new(s);
        let mut v = Vec::new();
        loop {
            let tok = t.next_token();
            if tok == Token::Eof {
                break;
            }
            if let Token::StartTag { name, .. } = &tok {
                if name == "script" || name == "style" {
                    t.set_raw(name, RawKind::RawText);
                } else if name == "title" {
                    t.set_raw(name, RawKind::RcData);
                }
            }
            v.push(tok);
        }
        v
    }

    #[test]
    fn tags_attrs_entities() {
        let v = all("<A HREF=x.html title='a &amp; b' disabled data-x=\"1\">Fish &amp; chips &copy 2024 &#x41;&#65;&notanentity;</a>");
        match &v[0] {
            Token::StartTag { name, attrs, .. } => {
                assert_eq!(name, "a");
                assert_eq!(attrs.len(), 4);
                assert_eq!(attrs[1].value, "a & b");
                assert_eq!(attrs[2].name, "disabled");
            }
            t => panic!("{t:?}"),
        }
        // legacy references decode even when followed by letters in text (spec: "&notit;" → "¬it;")
        assert_eq!(v[1], Token::Text("Fish & chips © 2024 AA¬anentity;".into()));
        assert_eq!(v[2], Token::EndTag { name: "a".into() });
        assert_eq!(decode_entities("?a=1&copy=2", true), "?a=1&copy=2");
        assert_eq!(decode_entities("&#x80;&lt", false), "€<");
    }

    #[test]
    fn raw_text_and_comments() {
        let v = all("<script>if (a < b && c) { x = '</div>'; }</script><!-- hi --><title>A &amp; B</title><!DOCTYPE html>");
        assert_eq!(
            v[1],
            Token::Text("if (a < b && c) { x = '</div>'; }".into())
        );
        assert_eq!(
            v[2],
            Token::EndTag {
                name: "script".into()
            }
        );
        assert_eq!(v[3], Token::Comment(" hi ".into()));
        assert_eq!(v[5], Token::Text("A & B".into()));
        assert_eq!(
            v[7],
            Token::Doctype {
                name: "html".into(),
                ids: Default::default(),
                mode: Mode::NoQuirks,
            }
        );
        let v = all("a < b <3");
        assert_eq!(
            v.iter()
                .map(|t| if let Token::Text(s) = t {
                    s.as_str()
                } else {
                    ""
                })
                .collect::<String>(),
            "a < b <3"
        );
    }
}
