//! The preprocessor and the tokens of GLSL ES.

use std::collections::HashMap;
use std::sync::Arc as Rc;

use super::{err, Error};

/// Tokens after macros are replaced: a few lines can ask for billions.
const MAX_TOKENS: usize = 1 << 19;
/// Macros in macros, and `#if`s in `#if`s.
const MAX_DEPTH: usize = 64;

#[derive(Clone, PartialEq, Debug)]
pub enum Tok {
    Id(Rc<str>),
    /// (a number that is too large for `int` keeps its low bits)
    Int(u32),
    Uint(u32),
    Float(f32),
    P(&'static str),
    End,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub line: u32,
}

/// Longest first.
const PUNCT: &[&str] = &[
    "<<=", ">>=", "++", "--", "<<", ">>", "<=", ">=", "==", "!=", "&&", "||", "^^", "+=", "-=",
    "*=", "/=", "%=", "&=", "|=", "^=", "(", ")", "[", "]", "{", "}", ".", ",", ";", ":", "?", "+",
    "-", "*", "/", "%", "<", ">", "=", "!", "&", "|", "^", "~", "#",
];

struct Macro {
    params: Option<Vec<Rc<str>>>,
    body: Vec<Token>,
}

pub struct Source {
    pub tokens: Vec<Token>,
    /// 100 or 300.
    pub version: u32,
}

/// Comments become a space (and keep their line ends); a backslash joins
/// two lines.
fn strip(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = String::with_capacity(b.len());
    let mut i = 0;
    let mut owed = 0;
    while i < b.len() {
        match b[i] {
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    // (a joined line is still the comment)
                    let joined = b[i..].starts_with(b"\\\n") || b[i..].starts_with(b"\\\r\n");
                    if joined {
                        owed += 1;
                        i += if b[i + 1] == b'\r' { 2 } else { 1 };
                    }
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i < b.len() && !b[i..].starts_with(b"*/") {
                    if b[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
                i += 2;
                out.push(' ');
            }
            b'\\' if b.get(i + 1) == Some(&b'\n') => {
                i += 2;
                owed += 1;
            }
            b'\\' if b[i..].starts_with(b"\\\r\n") => {
                i += 3;
                owed += 1;
            }
            b'\n' => {
                out.push('\n');
                // keep the numbers of the lines after joined ones
                for _ in 0..std::mem::take(&mut owed) {
                    out.push('\n');
                }
                i += 1;
            }
            c => {
                out.push(if c.is_ascii() { c as char } else { '?' });
                i += 1;
            }
        }
    }
    out
}

fn tokens(text: &str, line: u32, out: &mut Vec<Token>) -> Result<(), Error> {
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let from = i;
        let tok = if c.is_ascii_alphabetic() || c == b'_' {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            Tok::Id(text[from..i].into())
        } else if c.is_ascii_digit() || (c == b'.' && b.get(i + 1).is_some_and(u8::is_ascii_digit))
        {
            number(text, &mut i).ok_or_else(|| Error::new(line, "bad number"))?
        } else {
            let p = PUNCT.iter().find(|p| text[i..].starts_with(**p));
            let Some(p) = p else {
                return err(line, format!("unexpected character '{}'", c as char));
            };
            i += p.len();
            Tok::P(p)
        };
        out.push(Token { tok, line });
        if out.len() > MAX_TOKENS {
            return err(line, "the shader is too long");
        }
    }
    Ok(())
}

fn number(text: &str, i: &mut usize) -> Option<Tok> {
    let b = text.as_bytes();
    let from = *i;
    let digits = |i: &mut usize| {
        while b.get(*i).is_some_and(u8::is_ascii_digit) {
            *i += 1;
        }
    };
    let whole = if b[from] == b'0' && matches!(b.get(from + 1), Some(b'x' | b'X')) {
        *i += 2;
        while b.get(*i).is_some_and(u8::is_ascii_hexdigit) {
            *i += 1;
        }
        u32::from_str_radix(&text[from + 2..*i], 16).ok()?
    } else {
        digits(i);
        let mut float = false;
        let end = *i;
        if b.get(*i) == Some(&b'.') {
            float = true;
            *i += 1;
            digits(i);
        }
        if matches!(b.get(*i), Some(b'e' | b'E')) {
            float = true;
            *i += 1;
            if matches!(b.get(*i), Some(b'+' | b'-')) {
                *i += 1;
            }
            digits(i);
        }
        if float || matches!(b.get(*i), Some(b'f' | b'F')) {
            let v = text[from..*i].parse().ok()?;
            if matches!(b.get(*i), Some(b'f' | b'F')) {
                *i += 1;
            }
            return Some(Tok::Float(v));
        }
        let t = &text[from..end];
        let radix = if t.len() > 1 && t.starts_with('0') {
            8
        } else {
            10
        };
        u64::from_str_radix(t, radix).ok()? as u32
    };
    if matches!(b.get(*i), Some(b'u' | b'U')) {
        *i += 1;
        return Some(Tok::Uint(whole));
    }
    Some(Tok::Int(whole))
}

struct Pre {
    macros: HashMap<Rc<str>, Macro>,
    out: Vec<Token>,
    work: usize,
}

/// Run the preprocessor. `extensions` are the macros of those on offer.
pub fn preprocess(src: &str, extensions: &[&str]) -> Result<Source, Error> {
    let text = strip(src);
    let mut p = Pre {
        macros: HashMap::new(),
        out: Vec::new(),
        work: 0,
    };
    let mut version = 100;
    let first = text.trim_start();
    if let Some(v) = first.strip_prefix("#version") {
        let v = v.lines().next().unwrap_or_default().trim();
        version = match v {
            "100" => 100,
            "300 es" if text.starts_with("#version") => 300,
            _ => return err(1, format!("version '{v}' is not supported")),
        };
    }
    let one = |v: u32| Macro {
        params: None,
        body: vec![Token {
            tok: Tok::Int(v),
            line: 0,
        }],
    };
    p.macros.insert("GL_ES".into(), one(1));
    p.macros.insert("__VERSION__".into(), one(version));
    p.macros.insert("GL_FRAGMENT_PRECISION_HIGH".into(), one(1));
    for e in extensions {
        p.macros.insert((*e).into(), one(1));
    }
    // (this branch runs, one of this #if ran, #else was seen)
    let mut ifs: Vec<(bool, bool, bool)> = Vec::new();
    // tokens between directives, so that a macro's arguments can span lines
    let mut run: Vec<Token> = Vec::new();
    let mut on: Vec<String> = Vec::new();
    for (n, line) in text.split('\n').enumerate() {
        let n = n as u32 + 1;
        let live = ifs.iter().all(|i| i.0);
        let Some(d) = line.trim_start().strip_prefix('#') else {
            if live {
                tokens(line, n, &mut run)?;
            }
            continue;
        };
        p.flush(&mut run)?;
        let d = d.trim();
        let end = d
            .find(|c: char| !c.is_ascii_alphanumeric())
            .unwrap_or(d.len());
        let (name, rest) = d.split_at(end);
        match name {
            "if" | "ifdef" | "ifndef" => {
                if ifs.len() >= MAX_DEPTH {
                    return err(n, "too many nested #if");
                }
                let yes = live
                    && match name {
                        "if" => p.condition(rest, n)?,
                        _ => p.macros.contains_key(rest.trim()) == (name == "ifdef"),
                    };
                ifs.push((yes, yes, false));
            }
            "elif" => {
                let Some(top) = ifs.pop() else {
                    return err(n, "#elif without #if");
                };
                let outer = ifs.iter().all(|i| i.0);
                let yes = outer && !top.1 && p.condition(rest, n)?;
                ifs.push((yes, top.1 || yes, top.2));
            }
            "else" => match ifs.last_mut() {
                Some(top) if !top.2 => *top = (!top.1, true, true),
                _ => return err(n, "#else without #if"),
            },
            "endif" => {
                if ifs.pop().is_none() {
                    return err(n, "#endif without #if");
                }
            }
            _ if !live => {}
            "define" => p.define(rest, n)?,
            "undef" => {
                p.macros.remove(rest.trim());
            }
            "error" => return err(n, format!("#error{rest}")),
            "extension" => {
                let (e, how) = rest.split_once(':').unwrap_or((rest, ""));
                let e = e.trim();
                if how.trim() == "require" && !extensions.contains(&e) {
                    return err(n, format!("extension '{e}' is not supported"));
                }
                match how.trim() {
                    "disable" => on.retain(|o| o != e && e != "all"),
                    _ => on.push(e.into()),
                }
            }
            "" | "version" | "pragma" | "line" => {}
            _ => return err(n, format!("unknown directive #{name}")),
        }
    }
    if !ifs.is_empty() {
        return err(0, "#if without #endif");
    }
    p.flush(&mut run)?;
    // what an extension has must be turned on first
    if version == 100 {
        for (i, t) in p.out.iter().enumerate() {
            let Tok::Id(name) = &t.tok else { continue };
            let from = match &**name {
                "dFdx" | "dFdy" | "fwidth" => "GL_OES_standard_derivatives",
                "gl_FragDepthEXT" => "GL_EXT_frag_depth",
                n if n.starts_with("texture") && n.ends_with("EXT") => "GL_EXT_shader_texture_lod",
                _ => continue,
            };
            // (a function of its own by this name is fine)
            let own = i > 0 && matches!(&p.out[i - 1].tok, Tok::Id(n) if &**n != "return");
            if own {
                break;
            }
            if !on.iter().any(|o| o == from) || !extensions.contains(&from) {
                return err(t.line, format!("'{name}' needs #extension {from}"));
            }
        }
    }
    let line = p.out.last().map_or(1, |t| t.line);
    p.out.push(Token {
        tok: Tok::End,
        line,
    });
    Ok(Source {
        tokens: p.out,
        version,
    })
}

impl Pre {
    fn flush(&mut self, run: &mut Vec<Token>) -> Result<(), Error> {
        let mut out = std::mem::take(&mut self.out);
        self.expand(run, &mut Vec::new(), &mut out)?;
        run.clear();
        self.out = out;
        Ok(())
    }

    fn define(&mut self, rest: &str, line: u32) -> Result<(), Error> {
        let rest = rest.trim_start();
        let end = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(rest.len());
        let (name, rest) = rest.split_at(end);
        if name.is_empty() {
            return err(line, "#define needs a name");
        }
        let (params, body) = match rest.strip_prefix('(') {
            Some(r) => {
                let Some((list, body)) = r.split_once(')') else {
                    return err(line, "#define: missing ')'");
                };
                let names = list.split(',').map(|p| Rc::from(p.trim()));
                (
                    Some(names.filter(|p: &Rc<str>| !p.is_empty()).collect()),
                    body,
                )
            }
            None => (None, rest),
        };
        let mut toks = Vec::new();
        tokens(body, line, &mut toks)?;
        let m = Macro { params, body: toks };
        self.macros.insert(name.into(), m);
        Ok(())
    }

    /// Replace macros; `busy` are those being replaced.
    fn expand(
        &mut self,
        toks: &[Token],
        busy: &mut Vec<Rc<str>>,
        out: &mut Vec<Token>,
    ) -> Result<(), Error> {
        let mut i = 0;
        while i < toks.len() {
            let t = &toks[i];
            i += 1;
            self.work += 1;
            if self.work > MAX_TOKENS || out.len() > MAX_TOKENS {
                return err(t.line, "the shader is too long");
            }
            let Tok::Id(name) = &t.tok else {
                out.push(t.clone());
                continue;
            };
            if &**name == "__LINE__" {
                let tok = Tok::Int(t.line);
                out.push(Token { tok, line: t.line });
                continue;
            }
            let Some(m) = self.macros.get(name).filter(|_| !busy.contains(name)) else {
                out.push(t.clone());
                continue;
            };
            if busy.len() >= MAX_DEPTH {
                return err(t.line, "macros nested too deep");
            }
            let mut body: Vec<Token>;
            if let Some(params) = &m.params {
                if toks.get(i).map(|t| &t.tok) != Some(&Tok::P("(")) {
                    out.push(t.clone());
                    continue;
                }
                // the arguments, split at commas outside parentheses
                let mut args = vec![Vec::new()];
                let mut depth = 0;
                loop {
                    let Some(a) = toks.get(i) else {
                        return err(t.line, format!("macro {name}: missing ')'"));
                    };
                    i += 1;
                    match a.tok {
                        Tok::P("(") => depth += 1,
                        Tok::P(")") => depth -= 1,
                        _ => {}
                    }
                    if depth == 0 {
                        break;
                    }
                    if depth == 1 && a.tok == Tok::P(",") {
                        args.push(Vec::new());
                    } else if depth > 1 || a.tok != Tok::P("(") {
                        args.last_mut().expect("one").push(a.clone());
                    }
                }
                if params.is_empty() && args[0].is_empty() {
                    args.clear();
                }
                if args.len() != params.len() {
                    return err(t.line, format!("macro {name}: wrong number of arguments"));
                }
                let (params, from) = (params.clone(), m.body.clone());
                let mut ready = Vec::new();
                for a in &args {
                    let mut o = Vec::new();
                    self.expand(a, busy, &mut o)?;
                    ready.push(o);
                }
                body = Vec::new();
                for b in from {
                    match &b.tok {
                        Tok::Id(n) if params.contains(n) => {
                            let k = params.iter().position(|p| p == n).expect("found");
                            body.extend(ready[k].iter().cloned());
                        }
                        _ => body.push(b),
                    }
                    if body.len() > MAX_TOKENS {
                        return err(t.line, "the shader is too long");
                    }
                }
            } else {
                body = m.body.clone();
            }
            for b in &mut body {
                b.line = t.line;
            }
            busy.push(name.clone());
            self.expand(&body, busy, out)?;
            busy.pop();
        }
        Ok(())
    }

    /// The value of an `#if`.
    fn condition(&mut self, text: &str, line: u32) -> Result<bool, Error> {
        let mut raw = Vec::new();
        tokens(text, line, &mut raw)?;
        // `defined` comes before macros are replaced
        let mut toks: Vec<Token> = Vec::new();
        let mut i = 0;
        while i < raw.len() {
            if raw[i].tok == Tok::Id("defined".into()) {
                let paren = raw.get(i + 1).map(|t| &t.tok) == Some(&Tok::P("("));
                let at = i + 1 + paren as usize;
                let Some(Tok::Id(n)) = raw.get(at).map(|t| &t.tok) else {
                    return err(line, "defined needs a name");
                };
                let tok = Tok::Int(self.macros.contains_key(n) as u32);
                toks.push(Token { tok, line });
                i = at + 1 + paren as usize;
            } else {
                toks.push(raw[i].clone());
                i += 1;
            }
        }
        let mut out = Vec::new();
        self.expand(&toks, &mut Vec::new(), &mut out)?;
        let mut e = Eval {
            t: &out,
            i: 0,
            line,
            depth: 0,
        };
        let v = e.binary(0)?;
        if e.i != out.len() {
            return err(line, "#if: unexpected text");
        }
        Ok(v != 0)
    }
}

struct Eval<'a> {
    t: &'a [Token],
    i: usize,
    line: u32,
    depth: usize,
}

impl Eval<'_> {
    fn unary(&mut self) -> Result<i32, Error> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return err(self.line, "#if: nested too deep");
        }
        let t = self.t.get(self.i).map(|t| t.tok.clone());
        self.i += 1;
        let v = match t {
            Some(Tok::Int(v) | Tok::Uint(v)) => v as i32,
            Some(Tok::P("!")) => (self.unary()? == 0) as i32,
            Some(Tok::P("-")) => self.unary()?.wrapping_neg(),
            Some(Tok::P("+")) => self.unary()?,
            Some(Tok::P("~")) => !self.unary()?,
            Some(Tok::P("(")) => {
                let v = self.binary(0)?;
                if self.t.get(self.i).map(|t| &t.tok) != Some(&Tok::P(")")) {
                    return err(self.line, "#if: missing ')'");
                }
                self.i += 1;
                v
            }
            // an unknown name counts as 0, as desktop compilers have it
            Some(Tok::Id(_)) => 0,
            _ => return err(self.line, "#if: missing value"),
        };
        self.depth -= 1;
        Ok(v)
    }

    fn binary(&mut self, min: u8) -> Result<i32, Error> {
        let mut a = self.unary()?;
        while let Some(Tok::P(p)) = self.t.get(self.i).map(|t| &t.tok) {
            let p = *p;
            let Some(level) = super::parse::level(p).filter(|l| *l >= min) else {
                break;
            };
            self.i += 1;
            let b = self.binary(level + 1)?;
            a = match p {
                "||" => (a != 0 || b != 0) as i32,
                "&&" => (a != 0 && b != 0) as i32,
                "|" => a | b,
                "^" => a ^ b,
                "&" => a & b,
                "==" => (a == b) as i32,
                "!=" => (a != b) as i32,
                "<" => (a < b) as i32,
                ">" => (a > b) as i32,
                "<=" => (a <= b) as i32,
                ">=" => (a >= b) as i32,
                "<<" => a.wrapping_shl(b as u32),
                ">>" => a.wrapping_shr(b as u32),
                "+" => a.wrapping_add(b),
                "-" => a.wrapping_sub(b),
                "*" => a.wrapping_mul(b),
                "/" | "%" if b == 0 => return err(self.line, "#if: division by zero"),
                "/" => a.wrapping_div(b),
                "%" => a.wrapping_rem(b),
                _ => return err(self.line, "#if: unknown operator"),
            };
        }
        Ok(a)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pre(s: &str) -> String {
        match preprocess(s, &["GL_OES_x"]) {
            Err(e) => e.to_string(),
            Ok(s) => {
                let show = |t: &Token| match &t.tok {
                    Tok::Id(s) => s.to_string(),
                    Tok::Int(v) => v.to_string(),
                    Tok::Uint(v) => format!("{v}u"),
                    Tok::Float(v) => format!("{v:?}"),
                    Tok::P(p) => p.to_string(),
                    Tok::End => String::new(),
                };
                let all: Vec<String> = s.tokens.iter().map(show).collect();
                all.join(" ").trim_end().to_string()
            }
        }
    }

    #[test]
    fn preprocessor() {
        for (src, want) in [
            ("a /* b\n */ c // d", "a c"),
            (
                "1.5 .5 2. 1e3 0x1F 7u 010 3.f",
                "1.5 0.5 2.0 1000.0 31 7u 8 3.0",
            ),
            ("#define A 1\n#define B A + A\nB", "1 + 1"),
            (
                "#define F(x, y) (x * y)\nF(a + 1,\n F(b, c)) F",
                "( a + 1 * ( b * c ) ) F",
            ),
            ("#define A B\n#define B A\nA", "A"),
            (
                "#if defined(GL_ES) && __VERSION__ == 100\nyes\n#else\nno\n#endif",
                "yes",
            ),
            ("#ifdef X\na\n#elif 1 + 1 == 2\nb\n#else\nc\n#endif", "b"),
            ("#if 0\n#if 1\na\n#endif\n#else\nb\n#endif", "b"),
            ("#extension GL_OES_x : enable\nx", "x"),
            (
                "#extension GL_no : require\n",
                "1: extension 'GL_no' is not supported",
            ),
            ("a\n#error no\n", "2: #error no"),
            ("#if 1", "0: #if without #endif"),
        ] {
            assert_eq!(pre(src), want, "{src}");
        }
        // each macro is twice the one before
        let mut s = String::from("#define M0 x x\n");
        for i in 1..60 {
            s += &format!("#define M{i} M{} M{}\n", i - 1, i - 1);
        }
        assert!(pre(&(s + "M59")).contains("too long"));
    }
}
