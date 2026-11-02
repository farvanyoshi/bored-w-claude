//! CSS tokenizer (CSS Syntax Module Level 3, §4).

#[derive(Clone, Debug, PartialEq)]
pub enum Token {
    Ident(String),
    Function(String),
    AtKeyword(String),
    /// `#name`; the flag is true when it is a valid ID ("id" type).
    Hash(String, bool),
    Str(String),
    BadString,
    Url(String),
    BadUrl,
    Delim(char),
    /// value, is_integer
    Number(f64, bool),
    Percentage(f64),
    Dimension(f64, String),
    Whitespace,
    Cdo,
    Cdc,
    Colon,
    Semicolon,
    Comma,
    LBracket,
    RBracket,
    LParen,
    RParen,
    LBrace,
    RBrace,
}

fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || !c.is_ascii()
}
fn is_name(c: char) -> bool {
    is_name_start(c) || c.is_ascii_digit() || c == '-'
}

pub struct Tokenizer<'a> {
    s: &'a [char],
    i: usize,
}

pub fn tokenize(input: &str) -> Vec<Token> {
    let chars: Vec<char> = input
        .chars()
        .map(|c| if c == '\0' { '\u{FFFD}' } else { c })
        .collect();
    let mut t = Tokenizer { s: &chars, i: 0 };
    let mut out = Vec::new();
    while let Some(tok) = t.next() {
        out.push(tok);
    }
    out
}

impl<'a> Tokenizer<'a> {
    fn peek(&self, k: usize) -> Option<char> {
        self.s.get(self.i + k).copied()
    }

    fn valid_escape(&self, k: usize) -> bool {
        self.peek(k) == Some('\\')
            && !matches!(
                self.peek(k + 1),
                None | Some('\n') | Some('\r') | Some('\x0C')
            )
    }

    fn starts_ident(&self, k: usize) -> bool {
        match self.peek(k) {
            Some('-') => {
                matches!(self.peek(k + 1), Some(c) if is_name_start(c) || c == '-')
                    || self.valid_escape(k + 1)
            }
            Some('\\') => self.valid_escape(k),
            Some(c) => is_name_start(c),
            None => false,
        }
    }

    fn starts_number(&self) -> bool {
        match self.peek(0) {
            Some('+') | Some('-') => {
                matches!(self.peek(1), Some(c) if c.is_ascii_digit())
                    || (self.peek(1) == Some('.')
                        && matches!(self.peek(2), Some(c) if c.is_ascii_digit()))
            }
            Some('.') => matches!(self.peek(1), Some(c) if c.is_ascii_digit()),
            Some(c) => c.is_ascii_digit(),
            None => false,
        }
    }

    fn escape(&mut self) -> char {
        // after the backslash
        let mut hex = String::new();
        while hex.len() < 6 {
            match self.peek(0) {
                Some(c) if c.is_ascii_hexdigit() => {
                    hex.push(c);
                    self.i += 1;
                }
                _ => break,
            }
        }
        if !hex.is_empty() {
            if matches!(self.peek(0), Some(' ' | '\t' | '\n')) {
                self.i += 1;
            }
            let v = u32::from_str_radix(&hex, 16).unwrap_or(0xFFFD);
            return if v == 0 || v > 0x10FFFF || (0xD800..=0xDFFF).contains(&v) {
                '\u{FFFD}'
            } else {
                char::from_u32(v).unwrap_or('\u{FFFD}')
            };
        }
        match self.peek(0) {
            Some(c) => {
                self.i += 1;
                c
            }
            None => '\u{FFFD}',
        }
    }

    fn name(&mut self) -> String {
        let mut s = String::new();
        loop {
            match self.peek(0) {
                Some(c) if is_name(c) => {
                    s.push(c);
                    self.i += 1;
                }
                Some('\\') if self.valid_escape(0) => {
                    self.i += 1;
                    s.push(self.escape());
                }
                _ => return s,
            }
        }
    }

    fn number(&mut self) -> (f64, bool) {
        let start = self.i;
        let mut int = true;
        if matches!(self.peek(0), Some('+' | '-')) {
            self.i += 1;
        }
        while matches!(self.peek(0), Some(c) if c.is_ascii_digit()) {
            self.i += 1;
        }
        if self.peek(0) == Some('.') && matches!(self.peek(1), Some(c) if c.is_ascii_digit()) {
            int = false;
            self.i += 2;
            while matches!(self.peek(0), Some(c) if c.is_ascii_digit()) {
                self.i += 1;
            }
        }
        if matches!(self.peek(0), Some('e' | 'E')) {
            let k = if matches!(self.peek(1), Some('+' | '-')) {
                2
            } else {
                1
            };
            if matches!(self.peek(k), Some(c) if c.is_ascii_digit()) {
                int = false;
                self.i += k;
                while matches!(self.peek(0), Some(c) if c.is_ascii_digit()) {
                    self.i += 1;
                }
            }
        }
        let text: String = self.s[start..self.i].iter().collect();
        (text.parse().unwrap_or(0.0), int)
    }

    fn numeric(&mut self) -> Token {
        let (v, int) = self.number();
        if self.starts_ident(0) {
            let unit = self.name();
            Token::Dimension(v, unit.to_ascii_lowercase())
        } else if self.peek(0) == Some('%') {
            self.i += 1;
            Token::Percentage(v)
        } else {
            Token::Number(v, int)
        }
    }

    fn string(&mut self, quote: char) -> Token {
        self.i += 1;
        let mut s = String::new();
        loop {
            match self.peek(0) {
                None => return Token::Str(s),
                Some(c) if c == quote => {
                    self.i += 1;
                    return Token::Str(s);
                }
                Some('\n') => return Token::BadString,
                Some('\\') => match self.peek(1) {
                    None => self.i += 1,
                    Some('\n') => self.i += 2,
                    _ => {
                        self.i += 1;
                        s.push(self.escape());
                    }
                },
                Some(c) => {
                    s.push(c);
                    self.i += 1;
                }
            }
        }
    }

    fn ident_like(&mut self) -> Token {
        let name = self.name();
        if name.eq_ignore_ascii_case("url") && self.peek(0) == Some('(') {
            self.i += 1;
            while matches!(self.peek(0), Some(c) if c.is_whitespace())
                && matches!(self.peek(1), Some(c) if c.is_whitespace())
            {
                self.i += 1;
            }
            let k = if matches!(self.peek(0), Some(c) if c.is_whitespace()) {
                1
            } else {
                0
            };
            if matches!(self.peek(k), Some('"' | '\'')) {
                return Token::Function(name.to_ascii_lowercase());
            }
            return self.url();
        }
        if self.peek(0) == Some('(') {
            self.i += 1;
            return Token::Function(name.to_ascii_lowercase());
        }
        Token::Ident(name)
    }

    fn url(&mut self) -> Token {
        let mut s = String::new();
        while matches!(self.peek(0), Some(c) if c.is_whitespace()) {
            self.i += 1;
        }
        loop {
            match self.peek(0) {
                None => return Token::Url(s),
                Some(')') => {
                    self.i += 1;
                    return Token::Url(s);
                }
                Some(c) if c.is_whitespace() => {
                    while matches!(self.peek(0), Some(c) if c.is_whitespace()) {
                        self.i += 1;
                    }
                    if matches!(self.peek(0), Some(')') | None) {
                        self.i += 1;
                        return Token::Url(s);
                    }
                    return self.bad_url();
                }
                Some('"' | '\'' | '(') => return self.bad_url(),
                Some('\\') => {
                    if self.valid_escape(0) {
                        self.i += 1;
                        s.push(self.escape());
                    } else {
                        return self.bad_url();
                    }
                }
                Some(c) => {
                    s.push(c);
                    self.i += 1;
                }
            }
        }
    }

    fn bad_url(&mut self) -> Token {
        loop {
            match self.peek(0) {
                None => return Token::BadUrl,
                Some(')') => {
                    self.i += 1;
                    return Token::BadUrl;
                }
                Some('\\') if self.valid_escape(0) => {
                    self.i += 1;
                    self.escape();
                }
                _ => self.i += 1,
            }
        }
    }

    fn next(&mut self) -> Option<Token> {
        let c = self.peek(0)?;
        // comments
        if c == '/' && self.peek(1) == Some('*') {
            self.i += 2;
            while self.i < self.s.len() && !(self.peek(0) == Some('*') && self.peek(1) == Some('/'))
            {
                self.i += 1;
            }
            self.i = (self.i + 2).min(self.s.len());
            return self.next();
        }
        if c.is_whitespace() {
            while matches!(self.peek(0), Some(c) if c.is_whitespace()) {
                self.i += 1;
            }
            return Some(Token::Whitespace);
        }
        Some(match c {
            '"' | '\'' => self.string(c),
            '#' => {
                if matches!(self.peek(1), Some(c) if is_name(c)) || self.valid_escape(1) {
                    self.i += 1;
                    let is_id = self.starts_ident(0);
                    Token::Hash(self.name(), is_id)
                } else {
                    self.i += 1;
                    Token::Delim('#')
                }
            }
            '(' => {
                self.i += 1;
                Token::LParen
            }
            ')' => {
                self.i += 1;
                Token::RParen
            }
            '[' => {
                self.i += 1;
                Token::LBracket
            }
            ']' => {
                self.i += 1;
                Token::RBracket
            }
            '{' => {
                self.i += 1;
                Token::LBrace
            }
            '}' => {
                self.i += 1;
                Token::RBrace
            }
            ',' => {
                self.i += 1;
                Token::Comma
            }
            ':' => {
                self.i += 1;
                Token::Colon
            }
            ';' => {
                self.i += 1;
                Token::Semicolon
            }
            '+' | '.' if self.starts_number() => self.numeric(),
            '-' => {
                if self.starts_number() {
                    self.numeric()
                } else if self.peek(1) == Some('-') && self.peek(2) == Some('>') {
                    self.i += 3;
                    Token::Cdc
                } else if self.starts_ident(0) {
                    self.ident_like()
                } else {
                    self.i += 1;
                    Token::Delim('-')
                }
            }
            '<' if self.peek(1) == Some('!')
                && self.peek(2) == Some('-')
                && self.peek(3) == Some('-') =>
            {
                self.i += 4;
                Token::Cdo
            }
            '@' => {
                self.i += 1;
                if self.starts_ident(0) {
                    Token::AtKeyword(self.name().to_ascii_lowercase())
                } else {
                    Token::Delim('@')
                }
            }
            '\\' => {
                if self.valid_escape(0) {
                    self.ident_like()
                } else {
                    self.i += 1;
                    Token::Delim('\\')
                }
            }
            c if c.is_ascii_digit() => self.numeric(),
            c if is_name_start(c) => self.ident_like(),
            c => {
                self.i += 1;
                Token::Delim(c)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn basics() {
        let t = tokenize("a.b > #id[href^='x'] { margin: -1.5em 10% calc(100% - 2px); background: url( img.png ) } /* c */ @media");
        assert!(t.contains(&Token::Hash("id".into(), true)));
        assert!(t.contains(&Token::Dimension(-1.5, "em".into())));
        assert!(t.contains(&Token::Percentage(10.0)));
        assert!(t.contains(&Token::Function("calc".into())));
        assert!(t.contains(&Token::Url("img.png".into())));
        assert!(t.contains(&Token::Str("x".into())));
        assert!(t.contains(&Token::AtKeyword("media".into())));
        assert_eq!(tokenize("\\31 23"), vec![Token::Ident("123".into())]);
        assert_eq!(tokenize("--my-var"), vec![Token::Ident("--my-var".into())]);
    }
}
