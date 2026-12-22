//! Tokenizer. Regular-expression literals and template continuations are
//! context dependent, so the parser asks for them explicitly with
//! [`Lexer::rescan_regex`] and [`Lexer::rescan_template`].

use std::rc::Rc;

#[derive(Clone, Debug, PartialEq)]
pub enum T {
    /// Identifier or contextual keyword (`let`, `async`, `of`, ...).
    Ident(Rc<str>),
    /// Reserved word.
    Kw(&'static str),
    Num(f64),
    /// A BigInt literal: its value in decimal, without the `n`.
    BigInt(Rc<str>),
    Str(Rc<[u16]>),
    /// A template chunk; `tail` when it ends with a backquote.
    Template {
        cooked: Option<Rc<[u16]>>,
        raw: Rc<str>,
        tail: bool,
    },
    Regex {
        body: Rc<str>,
        flags: Rc<str>,
    },
    /// `#name`
    Private(Rc<str>),
    P(&'static str),
    Eof,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub t: T,
    pub start: usize,
    pub end: usize,
    pub line: u32,
    pub col: u32,
    /// A line terminator precedes this token.
    pub nl: bool,
    /// Identifier written with escapes (never a keyword). For a number or
    /// a string: written in a legacy form that strict code rejects (leading
    /// zero, octal escape, `\8`, `\9`).
    pub escaped: bool,
}

#[derive(Clone, Debug)]
pub struct SyntaxError {
    pub msg: String,
    pub line: u32,
    pub col: u32,
}

const KEYWORDS: &[&str] = &[
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "import",
    "in",
    "instanceof",
    "new",
    "null",
    "return",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "var",
    "void",
    "while",
    "with",
];

/// Is `name` always a keyword (so it can't be written with escapes, nor
/// used as an identifier)?
pub fn is_keyword(name: &str) -> bool {
    KEYWORDS.contains(&name)
}

const PUNCTS: &[&str] = &[
    ">>>=", "...", "===", "!==", "**=", "<<=", ">>=", ">>>", "&&=", "||=", "??=", "=>", "==", "!=",
    "<=", ">=", "&&", "||", "??", "?.", "++", "--", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=",
    "<<", ">>", "**", "{", "}", "(", ")", "[", "]", ";", ",", "<", ">", "+", "-", "*", "/", "%",
    "&", "|", "^", "!", "~", "?", ":", "=", ".", "@",
];

/// Unicode's Other_ID_Start: not letters, but allowed to start identifiers.
fn other_id_start(c: char) -> bool {
    matches!(
        c as u32,
        0x1885 | 0x1886 | 0x2118 | 0x212E | 0x309B | 0x309C
    )
}

/// Other_ID_Continue and connector punctuation (Pc).
fn other_id_continue(c: char) -> bool {
    matches!(
        c as u32,
        0x00B7 | 0x0387 | 0x1369..=0x1371 | 0x19DA | 0x30FB | 0xFF65
            | 0x203F | 0x2040 | 0x2054 | 0xFE33 | 0xFE34 | 0xFE4D..=0xFE4F | 0xFF3F
    )
}

pub fn is_id_start(c: char) -> bool {
    c == '$'
        || c == '_'
        || c.is_ascii_alphabetic()
        || (!c.is_ascii() && (c.is_alphabetic() || other_id_start(c)))
}

pub fn is_id_part(c: char) -> bool {
    c == '$'
        || c == '_'
        || c.is_ascii_alphanumeric()
        || c == '\u{200C}'
        || c == '\u{200D}'
        || (!c.is_ascii()
            && (c.is_alphanumeric()
                || is_combining(c)
                || other_id_start(c)
                || other_id_continue(c)))
}

fn is_combining(c: char) -> bool {
    matches!(c as u32, 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F | 0x0E31 | 0x0E34..=0x0E3A | 0x0E47..=0x0E4E)
}

fn is_line_term(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn is_ws(c: char) -> bool {
    matches!(c, '\t' | '\u{0B}' | '\u{0C}' | ' ' | '\u{A0}' | '\u{FEFF}')
        || (!c.is_ascii() && c.is_whitespace() && !is_line_term(c))
}

pub fn push_utf16(out: &mut Vec<u16>, c: char) {
    let mut b = [0u16; 2];
    out.extend_from_slice(c.encode_utf16(&mut b));
}

pub struct Lexer {
    src: Vec<char>,
    pos: usize,
    line: u32,
    line_start: usize,
    /// The number or string being read uses a form strict code rejects:
    /// a leading zero, an octal escape, `\8` or `\9`.
    legacy: bool,
    /// Lexing a module, which has no HTML-like comments.
    pub module: bool,
}

impl Lexer {
    pub fn new(src: &str) -> Lexer {
        let mut l = Lexer {
            src: src.chars().collect(),
            pos: 0,
            line: 1,
            line_start: 0,
            legacy: false,
            module: false,
        };
        // hashbang comment
        if l.src.starts_with(&['#', '!']) {
            while l.pos < l.src.len() && !is_line_term(l.src[l.pos]) {
                l.pos += 1;
            }
        }
        l
    }

    pub fn source_slice(&self, start: usize, end: usize) -> String {
        self.src[start.min(self.src.len())..end.min(self.src.len())]
            .iter()
            .collect()
    }

    fn peek(&self, k: usize) -> char {
        self.src.get(self.pos + k).copied().unwrap_or('\0')
    }

    fn at_end(&self) -> bool {
        self.pos >= self.src.len()
    }

    fn err(&self, msg: impl Into<String>) -> SyntaxError {
        SyntaxError {
            msg: msg.into(),
            line: self.line,
            col: (self.pos - self.line_start) as u32 + 1,
        }
    }

    fn newline(&mut self) {
        // pos is just past the terminator
        self.line += 1;
        self.line_start = self.pos;
    }

    /// Skip whitespace and comments; returns whether a line terminator was seen.
    fn skip_trivia(&mut self) -> Result<bool, SyntaxError> {
        let mut nl = false;
        let first = self.pos == 0;
        loop {
            if self.at_end() {
                return Ok(nl);
            }
            let c = self.src[self.pos];
            if is_ws(c) {
                self.pos += 1;
            } else if is_line_term(c) {
                self.pos += 1;
                if c == '\r' && self.peek(0) == '\n' {
                    self.pos += 1;
                }
                self.newline();
                nl = true;
            } else if c == '/' && self.peek(1) == '/' {
                while !self.at_end() && !is_line_term(self.src[self.pos]) {
                    self.pos += 1;
                }
            } else if c == '/' && self.peek(1) == '*' {
                self.pos += 2;
                loop {
                    if self.at_end() {
                        return Err(self.err("unterminated comment"));
                    }
                    let d = self.src[self.pos];
                    if d == '*' && self.peek(1) == '/' {
                        self.pos += 2;
                        break;
                    }
                    self.pos += 1;
                    if is_line_term(d) {
                        if d == '\r' && self.peek(0) == '\n' {
                            self.pos += 1;
                        }
                        self.newline();
                        nl = true;
                    }
                }
            } else if !self.module
                && c == '<'
                && self.peek(1) == '!'
                && self.peek(2) == '-'
                && self.peek(3) == '-'
            {
                // Annex B HTML-like comment
                while !self.at_end() && !is_line_term(self.src[self.pos]) {
                    self.pos += 1;
                }
            } else if !self.module
                && c == '-'
                && self.peek(1) == '-'
                && self.peek(2) == '>'
                && (nl || first)
            {
                while !self.at_end() && !is_line_term(self.src[self.pos]) {
                    self.pos += 1;
                }
            } else {
                return Ok(nl);
            }
        }
    }

    pub fn next(&mut self) -> Result<Token, SyntaxError> {
        let nl = self.skip_trivia()?;
        let start = self.pos;
        let line = self.line;
        let col = (self.pos - self.line_start) as u32 + 1;
        let mk = |t: T, end: usize, escaped: bool| Token {
            t,
            start,
            end,
            line,
            col,
            nl,
            escaped,
        };
        if self.at_end() {
            return Ok(mk(T::Eof, start, false));
        }
        let c = self.src[self.pos];
        if is_id_start(c) || c == '\\' {
            let (name, escaped) = self.ident_name()?;
            let t = if !escaped && KEYWORDS.contains(&name.as_str()) {
                T::Kw(KEYWORDS.iter().find(|k| **k == name).unwrap())
            } else {
                T::Ident(name.into())
            };
            return Ok(mk(t, self.pos, escaped));
        }
        if c == '#' && (is_id_start(self.peek(1)) || self.peek(1) == '\\') {
            self.pos += 1;
            let (name, _) = self.ident_name()?;
            return Ok(mk(T::Private(name.into()), self.pos, false));
        }
        if c.is_ascii_digit() || (c == '.' && self.peek(1).is_ascii_digit()) {
            self.legacy = false;
            let t = self.number()?;
            return Ok(mk(t, self.pos, self.legacy));
        }
        if c == '"' || c == '\'' {
            self.legacy = false;
            let s = self.string(c)?;
            return Ok(mk(T::Str(s.into()), self.pos, self.legacy));
        }
        if c == '`' {
            self.pos += 1;
            let t = self.template_chunk()?;
            return Ok(mk(t, self.pos, false));
        }
        for p in PUNCTS {
            if p.chars().enumerate().all(|(i, ch)| self.peek(i) == ch) {
                if *p == "?." && self.peek(2).is_ascii_digit() {
                    continue;
                }
                self.pos += p.len();
                return Ok(mk(T::P(p), self.pos, false));
            }
        }
        Err(self.err(format!("unexpected character '{c}'")))
    }

    fn ident_name(&mut self) -> Result<(String, bool), SyntaxError> {
        let mut s = String::new();
        let mut escaped = false;
        let mut first = true;
        while !self.at_end() {
            let c = self.src[self.pos];
            if c == '\\' {
                if self.peek(1) != 'u' {
                    return Err(self.err("bad escape in identifier"));
                }
                self.pos += 2;
                let cp = self.unicode_escape_body()?;
                let ch = char::from_u32(cp).ok_or_else(|| self.err("bad identifier escape"))?;
                if (first && !is_id_start(ch)) || (!first && !is_id_part(ch)) {
                    return Err(self.err("invalid identifier escape"));
                }
                s.push(ch);
                escaped = true;
            } else if (first && is_id_start(c)) || (!first && is_id_part(c)) {
                s.push(c);
                self.pos += 1;
            } else {
                break;
            }
            first = false;
        }
        Ok((s, escaped))
    }

    /// After `\u`: XXXX or {X...}.
    fn unicode_escape_body(&mut self) -> Result<u32, SyntaxError> {
        if self.peek(0) == '{' {
            self.pos += 1;
            let mut v: u32 = 0;
            let mut n = 0;
            while self.peek(0) != '}' {
                let d = self
                    .peek(0)
                    .to_digit(16)
                    .ok_or_else(|| self.err("bad unicode escape"))?;
                v = v.saturating_mul(16).saturating_add(d);
                self.pos += 1;
                n += 1;
            }
            self.pos += 1;
            if n == 0 || v > 0x10FFFF {
                return Err(self.err("bad unicode escape"));
            }
            Ok(v)
        } else {
            let mut v = 0;
            for _ in 0..4 {
                let d = self
                    .peek(0)
                    .to_digit(16)
                    .ok_or_else(|| self.err("bad unicode escape"))?;
                v = v * 16 + d;
                self.pos += 1;
            }
            Ok(v)
        }
    }

    /// Digits in `radix` appended to `out`. A numeric separator has to sit
    /// between two digits.
    fn digits(&mut self, radix: u32, out: &mut String) -> Result<(), SyntaxError> {
        let mut after_digit = false;
        loop {
            let ch = self.peek(0);
            if ch == '_' {
                if !after_digit || !self.peek(1).is_digit(radix) {
                    return Err(self.err("Numeric separators are not allowed here"));
                }
                after_digit = false;
            } else if ch.is_digit(radix) {
                out.push(ch);
                after_digit = true;
            } else {
                return Ok(());
            }
            self.pos += 1;
        }
    }

    fn number(&mut self) -> Result<T, SyntaxError> {
        let c = self.peek(0);
        let radix = if c == '0' {
            match self.peek(1) {
                'x' | 'X' => 16,
                'o' | 'O' => 8,
                'b' | 'B' => 2,
                _ => 10,
            }
        } else {
            10
        };
        if radix != 10 {
            self.pos += 2;
            let mut s = String::new();
            self.digits(radix, &mut s)?;
            if s.is_empty() {
                return Err(self.err("missing digits"));
            }
            let v = s.chars().fold(0f64, |v, ch| {
                v * radix as f64 + ch.to_digit(radix).unwrap_or(0) as f64
            });
            let big = self.peek(0) == 'n';
            if big {
                self.pos += 1;
            }
            if is_id_start(self.peek(0)) || self.peek(0).is_ascii_digit() {
                return Err(self.err("identifier directly after number"));
            }
            if big {
                let Ok(b) = crate::bigint::BigInt::parse_digits_checked(s.as_bytes(), radix) else {
                    return Err(self.err("Maximum BigInt size exceeded"));
                };
                return Ok(T::BigInt(b.to_string_radix(10).into()));
            }
            return Ok(T::Num(v));
        }
        // legacy octal 0777 / decimal with leading zero
        let mut leading_zero = false;
        if c == '0' && self.peek(1) == '_' {
            return Err(self.err("Numeric separators are not allowed here"));
        }
        if c == '0' && self.peek(1).is_ascii_digit() {
            self.legacy = true;
            leading_zero = true;
            let start = self.pos;
            let mut octal = true;
            self.pos += 1;
            while self.peek(0).is_ascii_digit() {
                if self.peek(0) > '7' {
                    octal = false;
                }
                self.pos += 1;
            }
            let digits: String = self.src[start..self.pos].iter().collect();
            if octal {
                if is_id_start(self.peek(0)) {
                    return Err(self.err("identifier directly after number"));
                }
                return Ok(T::Num(i64::from_str_radix(&digits, 8).unwrap_or(0) as f64));
            }
            if self.peek(0) == '_' || self.peek(0) == 'n' {
                return Err(self.err("Invalid number with a leading zero"));
            }
            self.pos = start;
        }
        let mut s = String::new();
        self.digits(10, &mut s)?;
        if self.peek(0) == 'n' && !leading_zero {
            self.pos += 1;
            if is_id_start(self.peek(0)) || self.peek(0).is_ascii_digit() {
                return Err(self.err("identifier directly after number"));
            }
            let Ok(b) = crate::bigint::BigInt::parse_digits_checked(s.as_bytes(), 10) else {
                return Err(self.err("Maximum BigInt size exceeded"));
            };
            return Ok(T::BigInt(b.to_string_radix(10).into()));
        }
        if self.peek(0) == '.' {
            s.push('.');
            self.pos += 1;
            self.digits(10, &mut s)?;
        }
        if matches!(self.peek(0), 'e' | 'E')
            && (self.peek(1).is_ascii_digit()
                || (matches!(self.peek(1), '+' | '-') && self.peek(2).is_ascii_digit()))
        {
            s.push('e');
            self.pos += 1;
            if matches!(self.peek(0), '+' | '-') {
                s.push(self.peek(0));
                self.pos += 1;
            }
            self.digits(10, &mut s)?;
        }
        if is_id_start(self.peek(0)) {
            return Err(self.err("identifier directly after number"));
        }
        if s.starts_with('.') {
            s.insert(0, '0');
        }
        if s.ends_with('.') {
            s.push('0');
        }
        s.parse::<f64>()
            .map(T::Num)
            .map_err(|_| self.err("bad number"))
    }

    /// An escape after a backslash in a string or template. Returns None
    /// for a line continuation.
    fn escape(&mut self, out: &mut Vec<u16>, template: bool) -> Result<bool, SyntaxError> {
        let c = self.peek(0);
        self.pos += 1;
        match c {
            'n' => out.push(10),
            't' => out.push(9),
            'r' => out.push(13),
            'b' => out.push(8),
            'f' => out.push(12),
            'v' => out.push(11),
            '0' if !self.peek(0).is_ascii_digit() => out.push(0),
            'x' => {
                let h = self.peek(0).to_digit(16);
                let l = self.peek(1).to_digit(16);
                match (h, l) {
                    (Some(h), Some(l)) => {
                        out.push((h * 16 + l) as u16);
                        self.pos += 2;
                    }
                    _ => return Err(self.err("bad \\x escape")),
                }
            }
            'u' => {
                let cp = self.unicode_escape_body()?;
                if cp <= 0xFFFF {
                    out.push(cp as u16);
                } else {
                    push_utf16(out, char::from_u32(cp).unwrap_or('\u{FFFD}'));
                }
            }
            '\r' => {
                if self.peek(0) == '\n' {
                    self.pos += 1;
                }
                self.newline();
            }
            '\n' | '\u{2028}' | '\u{2029}' => self.newline(),
            '0'..='7' if !template => {
                // legacy octal escape
                self.legacy = true;
                let mut v = c.to_digit(8).unwrap();
                for _ in 0..2 {
                    match self.peek(0).to_digit(8) {
                        Some(d) if v * 8 + d < 256 => {
                            v = v * 8 + d;
                            self.pos += 1;
                        }
                        _ => break,
                    }
                }
                out.push(v as u16);
            }
            '0'..='9' if template => return Ok(false),
            '8' | '9' => {
                self.legacy = true;
                push_utf16(out, c);
            }
            c => push_utf16(out, c),
        }
        Ok(true)
    }

    fn string(&mut self, q: char) -> Result<Vec<u16>, SyntaxError> {
        self.pos += 1;
        let mut out = Vec::new();
        loop {
            if self.at_end() {
                return Err(self.err("unterminated string"));
            }
            let c = self.src[self.pos];
            if c == q {
                self.pos += 1;
                return Ok(out);
            }
            if c == '\\' {
                self.pos += 1;
                self.escape(&mut out, false)?;
                continue;
            }
            if c == '\n' || c == '\r' {
                return Err(self.err("unterminated string"));
            }
            push_utf16(&mut out, c);
            self.pos += 1;
        }
    }

    /// Scan a template chunk after '`' or '}'.
    fn template_chunk(&mut self) -> Result<T, SyntaxError> {
        let mut cooked = Vec::new();
        let mut valid = true;
        let raw_start = self.pos;
        loop {
            if self.at_end() {
                return Err(self.err("unterminated template"));
            }
            let c = self.src[self.pos];
            if c == '`' {
                let raw: String = self.src[raw_start..self.pos].iter().collect();
                self.pos += 1;
                return Ok(T::Template {
                    cooked: valid.then(|| cooked.into()),
                    raw: raw.replace("\r\n", "\n").into(),
                    tail: true,
                });
            }
            if c == '$' && self.peek(1) == '{' {
                let raw: String = self.src[raw_start..self.pos].iter().collect();
                self.pos += 2;
                return Ok(T::Template {
                    cooked: valid.then(|| cooked.into()),
                    raw: raw.replace("\r\n", "\n").into(),
                    tail: false,
                });
            }
            if c == '\\' {
                self.pos += 1;
                let save = self.pos;
                match self.escape(&mut cooked, true) {
                    Ok(true) => {}
                    _ => {
                        valid = false;
                        self.pos = save + 1;
                    }
                }
                continue;
            }
            if c == '\r' {
                cooked.push(10);
                self.pos += 1;
                if self.peek(0) == '\n' {
                    self.pos += 1;
                }
                self.newline();
                continue;
            }
            if is_line_term(c) {
                push_utf16(&mut cooked, c);
                self.pos += 1;
                self.newline();
                continue;
            }
            push_utf16(&mut cooked, c);
            self.pos += 1;
        }
    }

    /// Re-read the token starting at `tok` (a `/` or `/=`) as a regex.
    pub fn rescan_regex(&mut self, tok: &Token) -> Result<Token, SyntaxError> {
        self.pos = tok.start + 1;
        let mut body = String::new();
        let mut in_class = false;
        loop {
            if self.at_end() {
                return Err(self.err("unterminated regular expression"));
            }
            let c = self.src[self.pos];
            if is_line_term(c) {
                return Err(self.err("unterminated regular expression"));
            }
            self.pos += 1;
            if c == '\\' {
                body.push(c);
                let d = self.peek(0);
                if is_line_term(d) || self.at_end() {
                    return Err(self.err("unterminated regular expression"));
                }
                body.push(d);
                self.pos += 1;
                continue;
            }
            if c == '[' {
                in_class = true;
            } else if c == ']' {
                in_class = false;
            } else if c == '/' && !in_class {
                break;
            }
            body.push(c);
        }
        let mut flags = String::new();
        while !self.at_end() && is_id_part(self.src[self.pos]) {
            flags.push(self.src[self.pos]);
            self.pos += 1;
        }
        Ok(Token {
            t: T::Regex {
                body: body.into(),
                flags: flags.into(),
            },
            start: tok.start,
            end: self.pos,
            line: tok.line,
            col: tok.col,
            nl: tok.nl,
            escaped: false,
        })
    }

    /// Re-read from a `}` token as the continuation of a template.
    pub fn rescan_template(&mut self, tok: &Token) -> Result<Token, SyntaxError> {
        self.pos = tok.start + 1;
        let t = self.template_chunk()?;
        Ok(Token {
            t,
            start: tok.start,
            end: self.pos,
            line: tok.line,
            col: tok.col,
            nl: tok.nl,
            escaped: false,
        })
    }

    /// Save/restore for parser backtracking.
    pub fn state(&self) -> (usize, u32, usize) {
        (self.pos, self.line, self.line_start)
    }
    pub fn restore(&mut self, s: (usize, u32, usize)) {
        self.pos = s.0;
        self.line = s.1;
        self.line_start = s.2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(s: &str) -> Vec<T> {
        let mut l = Lexer::new(s);
        let mut v = Vec::new();
        loop {
            let t = l.next().unwrap();
            if t.t == T::Eof {
                break;
            }
            v.push(t.t);
        }
        v
    }

    #[test]
    fn basics() {
        let t = toks("let x = 0x1F + .5e1 >>>= 'a\\u0041\\x42' // c\n `t${");
        assert_eq!(t[0], T::Ident("let".into()));
        assert_eq!(t[3], T::Num(31.0));
        assert_eq!(t[5], T::Num(5.0));
        assert_eq!(t[6], T::P(">>>="));
        assert_eq!(
            t[7],
            T::Str("aAB".encode_utf16().collect::<Vec<_>>().into())
        );
        assert!(matches!(&t[8], T::Template { tail: false, .. }));
        assert_eq!(toks("a?.5:1")[1], T::P("?"));
        assert_eq!(
            toks("0o17 0b101 017 1_000")[..4],
            [T::Num(15.0), T::Num(5.0), T::Num(15.0), T::Num(1000.0)]
        );
    }
}
