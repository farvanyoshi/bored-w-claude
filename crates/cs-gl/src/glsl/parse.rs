//! The syntax tree of GLSL ES and its parser.

use std::collections::HashSet;
use std::sync::Arc as Rc;

use super::lex::{Source, Tok, Token};
use super::types::{Base, Ty};
use super::{err, Error};

/// Expressions and statements in each other. The compiler recurses over
/// them, so this also bounds its stack.
const MAX_DEPTH: usize = 128;

pub type Name = Rc<str>;

#[derive(Debug, Clone)]
pub struct Ex {
    pub kind: ExKind,
    pub line: u32,
}

#[derive(Debug, Clone)]
pub enum ExKind {
    Lit(Base, u32),
    Var(Name),
    Un(&'static str, Box<Ex>),
    Bin(&'static str, Box<Ex>, Box<Ex>),
    /// `a op= b`; `""` for a plain one
    Assign(&'static str, Box<Ex>, Box<Ex>),
    /// (add one, the value is the old one)
    Step(bool, bool, Box<Ex>),
    Cond(Box<Ex>, Box<Ex>, Box<Ex>),
    Call(Name, Vec<Ex>),
    Make(TypeSpec, Vec<Ex>),
    Index(Box<Ex>, Box<Ex>),
    Field(Box<Ex>, Name),
    Length(Box<Ex>),
    Comma(Box<Ex>, Box<Ex>),
}

#[derive(Debug, Clone)]
pub enum TyName {
    Plain(Ty),
    Struct(Name),
}

/// A type as it is written; array sizes from the outermost in.
#[derive(Debug, Clone)]
pub struct TypeSpec {
    pub name: TyName,
    pub dims: Vec<Option<Ex>>,
}

#[derive(Debug, Clone)]
pub struct Var {
    pub ty: TypeSpec,
    pub name: Name,
    pub init: Option<Ex>,
    pub line: u32,
}

#[derive(Debug)]
pub enum St {
    Empty,
    Block(Vec<Stmt>),
    Vars(bool, Vec<Var>),
    Struct(Rc<Fields>),
    Ex(Ex),
    If(Ex, Box<Stmt>, Option<Box<Stmt>>),
    /// start, condition, step, body, body before condition
    Loop(Box<Stmt>, Option<Ex>, Option<Ex>, Box<Stmt>, bool),
    /// each `case` (`None`: default) and what follows it
    Switch(Ex, Vec<(Option<Ex>, Vec<Stmt>)>),
    Return(Option<Ex>),
    Break,
    Continue,
    Discard,
}

#[derive(Debug)]
pub struct Stmt {
    pub st: St,
    pub line: u32,
}

#[derive(Debug)]
pub struct Fields {
    pub name: Name,
    pub fields: Vec<Var>,
}

#[derive(Debug)]
pub struct Param {
    pub ty: TypeSpec,
    pub name: Name,
    pub read: bool,
    pub write: bool,
}

#[derive(Debug)]
pub struct Func {
    pub name: Name,
    pub ret: TypeSpec,
    pub params: Vec<Param>,
    pub body: Option<Vec<Stmt>>,
    pub line: u32,
}

/// What stands before a declaration.
#[derive(Debug, Default, Clone)]
pub struct Quals {
    /// `const`, `uniform`, `attribute`, `varying`, `in` or `out`.
    pub storage: &'static str,
    pub flat: bool,
    pub location: Option<u32>,
    pub std140: bool,
    pub row_major: Option<bool>,
}

#[derive(Debug)]
pub struct Block {
    pub name: Name,
    pub quals: Quals,
    /// With `row_major` of the member, if it says.
    pub fields: Vec<(Var, Option<bool>)>,
    pub instance: Option<(Name, Option<Option<Ex>>)>,
    pub line: u32,
}

#[derive(Debug)]
pub enum Item {
    Vars(Quals, Vec<Var>),
    Struct(Rc<Fields>),
    Func(Rc<Func>),
    Block(Block),
}

/// How tightly a binary operator binds.
pub fn level(p: &str) -> Option<u8> {
    Some(match p {
        "||" => 0,
        "^^" => 1,
        "&&" => 2,
        "|" => 3,
        "^" => 4,
        "&" => 5,
        "==" | "!=" => 6,
        "<" | ">" | "<=" | ">=" => 7,
        "<<" | ">>" => 8,
        "+" | "-" => 9,
        "*" | "/" | "%" => 10,
        _ => return None,
    })
}

struct Parser<'a> {
    t: &'a [Token],
    i: usize,
    structs: HashSet<Name>,
    depth: usize,
    /// Numbers for structures without a name.
    unnamed: u32,
    /// 100 or 300.
    version: u32,
}

/// Words that version 100 keeps for later (a shader can't use them).
const RESERVED: &[&str] = &[
    "asm",
    "class",
    "union",
    "enum",
    "typedef",
    "template",
    "this",
    "packed",
    "goto",
    "switch",
    "default",
    "inline",
    "noinline",
    "volatile",
    "public",
    "static",
    "extern",
    "external",
    "interface",
    "flat",
    "long",
    "short",
    "double",
    "half",
    "fixed",
    "unsigned",
    "superp",
    "input",
    "output",
    "sizeof",
    "cast",
    "namespace",
    "using",
];

/// Names that belong to the language and to WebGL.
fn taken(n: &str) -> bool {
    n.starts_with("gl_") || n.starts_with("webgl_") || n.starts_with("_webgl_")
}

/// The type of a name. Version 100 has fewer of them.
fn named(version: u32, n: &str) -> Option<Ty> {
    let new = || {
        n.starts_with('u')
            || n.starts_with("isampler")
            || n.contains("Shadow")
            || n.contains("3D")
            || n.contains("Array")
            || (n.starts_with("mat") && n.contains('x'))
    };
    Ty::named(n).filter(|_| version != 100 || !new())
}

type Res<T> = Result<T, Error>;

pub fn parse(src: &Source) -> Res<Vec<Item>> {
    let mut p = Parser {
        t: &src.tokens,
        i: 0,
        structs: HashSet::new(),
        depth: 0,
        unnamed: 0,
        version: src.version,
    };
    let mut items = Vec::new();
    while *p.peek() != Tok::End {
        p.item(&mut items)?;
    }
    Ok(items)
}

impl Parser<'_> {
    fn peek(&self) -> &Tok {
        &self.t[self.i.min(self.t.len() - 1)].tok
    }

    fn at(&self, n: usize) -> &Tok {
        &self.t[(self.i + n).min(self.t.len() - 1)].tok
    }

    fn line(&self) -> u32 {
        self.t[self.i.min(self.t.len() - 1)].line
    }

    fn fail<T>(&self) -> Res<T> {
        let what = match self.peek() {
            Tok::Id(s) => s.to_string(),
            Tok::P(p) => p.to_string(),
            Tok::End => "end of the shader".into(),
            _ => "number".into(),
        };
        err(self.line(), format!("syntax error at '{what}'"))
    }

    fn eat(&mut self, p: &str) -> bool {
        let yes = matches!(self.peek(), Tok::P(q) if *q == p);
        self.i += yes as usize;
        yes
    }

    fn word(&mut self, w: &str) -> bool {
        let yes = matches!(self.peek(), Tok::Id(q) if &**q == w);
        self.i += yes as usize;
        yes
    }

    fn need(&mut self, p: &str) -> Res<()> {
        if self.eat(p) {
            Ok(())
        } else {
            self.fail()
        }
    }

    fn name(&mut self) -> Res<Name> {
        match self.peek().clone() {
            Tok::Id(n) => {
                self.i += 1;
                Ok(n)
            }
            _ => self.fail(),
        }
    }

    /// The name of something new.
    fn new_name(&mut self) -> Res<Name> {
        let n = self.name()?;
        let long = if self.version == 100 { 256 } else { 1024 };
        if taken(&n) || (self.version == 100 && RESERVED.contains(&&*n)) || n.len() > long {
            self.i -= 1;
            return self.fail();
        }
        Ok(n)
    }

    fn deeper<T>(&mut self, f: impl FnOnce(&mut Self) -> Res<T>) -> Res<T> {
        if self.depth >= MAX_DEPTH {
            return err(self.line(), "nested too deep");
        }
        self.depth += 1;
        let r = f(self);
        self.depth -= 1;
        r
    }

    /// `(void)` is an empty list.
    fn no_void(&mut self) {
        if matches!(self.at(1), Tok::P(")")) {
            self.word("void");
        }
    }

    fn precision(&mut self) -> bool {
        let yes = matches!(self.peek(), Tok::Id(q) if matches!(&**q, "highp" | "mediump" | "lowp"));
        self.i += yes as usize;
        yes
    }

    /// Is the next token the name of a type?
    fn is_type(&self) -> bool {
        match self.peek() {
            Tok::Id(n) => {
                named(self.version, n).is_some() || self.structs.contains(n) || &**n == "struct"
            }
            _ => false,
        }
    }

    /// The `[n]`s after a type or name.
    fn dims(&mut self) -> Res<Vec<Option<Ex>>> {
        let mut dims = Vec::new();
        while self.eat("[") {
            if self.eat("]") {
                dims.push(None);
            } else {
                dims.push(Some(self.assign()?));
                self.need("]")?;
            }
        }
        Ok(dims)
    }

    fn type_name(&mut self) -> Res<TyName> {
        let n = self.name()?;
        if let Some(t) = named(self.version, &n) {
            return Ok(TyName::Plain(t));
        }
        if self.structs.contains(&n) {
            return Ok(TyName::Struct(n));
        }
        self.i -= 1;
        self.fail()
    }

    /// A type; a structure defined in place goes to `new`.
    fn type_spec(&mut self, new: &mut Option<Rc<Fields>>) -> Res<TypeSpec> {
        self.precision();
        let name = if self.word("struct") {
            let name = match self.peek() {
                Tok::P(_) => {
                    self.unnamed += 1;
                    format!("struct {}", self.unnamed).into()
                }
                _ => self.new_name()?,
            };
            self.need("{")?;
            let fields = self.deeper(|p| {
                let mut fields = Vec::new();
                while !p.eat("}") {
                    fields.extend(p.members()?);
                }
                Ok(fields)
            })?;
            self.structs.insert(name.clone());
            *new = Some(Rc::new(Fields {
                name: name.clone(),
                fields,
            }));
            TyName::Struct(name)
        } else {
            self.type_name()?
        };
        let dims = self.dims()?;
        Ok(TypeSpec { name, dims })
    }

    /// `type a, b[2];` in a structure or block.
    fn members(&mut self) -> Res<Vec<Var>> {
        let ty = self.type_spec(&mut None)?;
        let vars = self.declarators(ty, false)?;
        self.need(";")?;
        Ok(vars)
    }

    fn declarators(&mut self, ty: TypeSpec, init: bool) -> Res<Vec<Var>> {
        let mut vars = Vec::new();
        loop {
            let line = self.line();
            if vars.is_empty() && self.eat(",") {
                // `int, a;`
                continue;
            }
            let name = self.new_name()?;
            let mut t = ty.clone();
            let mut dims = self.dims()?;
            dims.append(&mut t.dims);
            t.dims = dims;
            let init = match init && self.eat("=") {
                true => Some(self.assign()?),
                false => None,
            };
            vars.push(Var {
                ty: t,
                name,
                init,
                line,
            });
            if !self.eat(",") {
                return Ok(vars);
            }
        }
    }

    fn quals(&mut self) -> Res<Quals> {
        let mut q = Quals::default();
        loop {
            let Tok::Id(n) = self.peek().clone() else {
                return Ok(q);
            };
            let new = matches!(&*n, "flat" | "centroid" | "smooth" | "layout");
            if new && self.version == 100 {
                return Ok(q);
            }
            match &*n {
                "const" => q.storage = "const",
                "uniform" => q.storage = "uniform",
                "attribute" => q.storage = "attribute",
                "varying" => q.storage = "varying",
                "in" => q.storage = "in",
                "out" => q.storage = "out",
                "inout" => q.storage = "inout",
                "flat" => q.flat = true,
                "invariant" | "centroid" | "smooth" | "highp" | "mediump" | "lowp" => {}
                "layout" => {
                    self.i += 1;
                    self.need("(")?;
                    while !self.eat(")") {
                        match &*self.name()? {
                            "location" => {
                                self.need("=")?;
                                let (Tok::Int(v) | Tok::Uint(v)) = *self.peek() else {
                                    return self.fail();
                                };
                                self.i += 1;
                                q.location = Some(v);
                            }
                            "std140" => q.std140 = true,
                            "row_major" => q.row_major = Some(true),
                            "column_major" => q.row_major = Some(false),
                            "shared" | "packed" => {}
                            _ => return self.fail(),
                        }
                        self.eat(",");
                    }
                    continue;
                }
                _ => return Ok(q),
            }
            self.i += 1;
        }
    }

    fn item(&mut self, items: &mut Vec<Item>) -> Res<()> {
        if self.eat(";") {
            return Ok(());
        }
        if self.word("precision") {
            self.precision();
            self.type_name()?;
            return self.need(";");
        }
        let line = self.line();
        let quals = self.quals()?;
        if self.eat(";") {
            // `layout(std140) uniform;`
            return Ok(());
        }
        // `invariant gl_Position;`
        if let (Tok::Id(_), Tok::P(";" | ",")) = (self.peek(), self.at(1)) {
            if !self.is_type() {
                while !self.eat(";") {
                    if *self.peek() == Tok::End {
                        return self.fail();
                    }
                    self.i += 1;
                }
                return Ok(());
            }
        }
        if quals.storage == "uniform" && matches!(self.at(1), Tok::P("{")) {
            items.push(Item::Block(self.block(quals, line)?));
            return Ok(());
        }
        let mut new = None;
        let ty = self.type_spec(&mut new)?;
        if let Some(s) = new {
            items.push(Item::Struct(s));
        }
        if self.eat(";") {
            return Ok(());
        }
        let old = matches!(quals.storage, "attribute" | "varying");
        let new = matches!(quals.storage, "in" | "out" | "inout");
        if (new && self.version == 100) || (old && self.version != 100) {
            return err(line, format!("'{}' is not of this version", quals.storage));
        }
        if matches!(self.at(1), Tok::P("(")) {
            let name = self.new_name()?;
            let f = self.function(name, ty, line)?;
            items.push(Item::Func(Rc::new(f)));
            return Ok(());
        }
        let vars = self.declarators(ty, true)?;
        self.need(";")?;
        items.push(Item::Vars(quals, vars));
        Ok(())
    }

    fn block(&mut self, quals: Quals, line: u32) -> Res<Block> {
        let name = self.name()?;
        self.need("{")?;
        if taken(&name) {
            return err(line, format!("the name '{name}' is reserved"));
        }
        let mut fields = Vec::new();
        while !self.eat("}") {
            let q = self.quals()?;
            fields.extend(self.members()?.into_iter().map(|v| (v, q.row_major)));
        }
        let instance = match self.eat(";") {
            true => None,
            false => {
                let n = self.name()?;
                let mut dims = self.dims()?;
                self.need(";")?;
                if dims.len() > 1 {
                    return err(line, "blocks can't be arrays of arrays");
                }
                Some((n, dims.pop()))
            }
        };
        Ok(Block {
            name,
            quals,
            fields,
            instance,
            line,
        })
    }

    fn function(&mut self, name: Name, ret: TypeSpec, line: u32) -> Res<Func> {
        self.need("(")?;
        let mut params = Vec::new();
        self.no_void();
        while !self.eat(")") {
            if !params.is_empty() {
                self.need(",")?;
            }
            let q = self.quals()?;
            let mut ty = self.type_spec(&mut None)?;
            let name = match self.peek() {
                Tok::Id(_) => self.new_name()?,
                _ => "".into(),
            };
            let mut dims = self.dims()?;
            dims.append(&mut ty.dims);
            ty.dims = dims;
            params.push(Param {
                ty,
                name,
                read: q.storage != "out",
                write: matches!(q.storage, "out" | "inout"),
            });
        }
        let body = if self.eat(";") {
            None
        } else {
            self.need("{")?;
            Some(self.stmts()?)
        };
        Ok(Func {
            name,
            ret,
            params,
            body,
            line,
        })
    }

    /// Statements up to the closing brace.
    fn stmts(&mut self) -> Res<Vec<Stmt>> {
        let mut out = Vec::new();
        while !self.eat("}") {
            out.push(self.stmt()?);
        }
        Ok(out)
    }

    fn stmt(&mut self) -> Res<Stmt> {
        let line = self.line();
        let st = self.deeper(|p| p.st())?;
        Ok(Stmt { st, line })
    }

    /// `( expression )`
    fn paren(&mut self) -> Res<Ex> {
        self.need("(")?;
        let e = self.expr()?;
        self.need(")")?;
        Ok(e)
    }

    /// A declaration or an expression, with its semicolon.
    fn simple(&mut self) -> Res<St> {
        if self.eat(";") {
            return Ok(St::Empty);
        }
        if self.word("precision") {
            self.precision();
            self.type_name()?;
            self.need(";")?;
            return Ok(St::Empty);
        }
        let from = self.i;
        let q = self.quals()?;
        let declares = self.is_type() && !matches!(self.at(1), Tok::P("(" | "["));
        // `vec2[2] a` declares, `vec2[2](…)` doesn't
        let array = self.is_type() && matches!(self.at(1), Tok::P("[")) && {
            let mut k = 1;
            let mut open = 0;
            loop {
                match self.at(k) {
                    Tok::P("[") => open += 1,
                    Tok::P("]") => open -= 1,
                    Tok::End => break,
                    _ => {}
                }
                k += 1;
                if open == 0 && !matches!(self.at(k), Tok::P("[")) {
                    break;
                }
            }
            matches!(self.at(k), Tok::Id(_))
        };
        if self.i > from || declares || array {
            let mut new = None;
            let ty = self.type_spec(&mut new)?;
            if let Some(s) = new {
                if self.eat(";") {
                    return Ok(St::Struct(s));
                }
                let vars = self.declarators(ty, true)?;
                self.need(";")?;
                let line = self.line();
                let st = |st| Stmt { st, line };
                // (a scope of its own would hide the variables)
                return Ok(St::Block(vec![
                    st(St::Struct(s)),
                    st(St::Vars(q.storage == "const", vars)),
                ]));
            }
            if self.eat(";") {
                return Ok(St::Empty);
            }
            let vars = self.declarators(ty, true)?;
            self.need(";")?;
            return Ok(St::Vars(q.storage == "const", vars));
        }
        let e = self.expr()?;
        self.need(";")?;
        Ok(St::Ex(e))
    }

    fn st(&mut self) -> Res<St> {
        if self.eat("{") {
            return Ok(St::Block(self.stmts()?));
        }
        let Tok::Id(w) = self.peek().clone() else {
            return self.simple();
        };
        let from = self.i;
        self.i += 1;
        let st = match &*w {
            "if" => {
                let c = self.paren()?;
                let a = Box::new(self.stmt()?);
                let b = match self.word("else") {
                    true => Some(Box::new(self.stmt()?)),
                    false => None,
                };
                return Ok(St::If(c, a, b));
            }
            "for" => {
                self.need("(")?;
                let line = self.line();
                let start = Stmt {
                    st: self.simple()?,
                    line,
                };
                let cond = match self.eat(";") {
                    true => None,
                    false => {
                        let e = self.expr()?;
                        self.need(";")?;
                        Some(e)
                    }
                };
                let step = match self.eat(")") {
                    true => None,
                    false => {
                        let e = self.expr()?;
                        self.need(")")?;
                        Some(e)
                    }
                };
                let body = Box::new(self.stmt()?);
                return Ok(St::Loop(Box::new(start), cond, step, body, false));
            }
            "while" | "do" => {
                let after = &*w == "do";
                let start = Box::new(Stmt {
                    st: St::Empty,
                    line: self.line(),
                });
                let (cond, body);
                if after {
                    body = Box::new(self.stmt()?);
                    if !self.word("while") {
                        return self.fail();
                    }
                    cond = self.paren()?;
                    self.need(";")?;
                } else {
                    cond = self.paren()?;
                    body = Box::new(self.stmt()?);
                }
                return Ok(St::Loop(start, Some(cond), None, body, after));
            }
            "switch" => {
                let v = self.paren()?;
                self.need("{")?;
                let mut cases: Vec<(Option<Ex>, Vec<Stmt>)> = Vec::new();
                while !self.eat("}") {
                    if self.word("case") {
                        let e = self.expr()?;
                        self.need(":")?;
                        cases.push((Some(e), Vec::new()));
                    } else if self.word("default") {
                        self.need(":")?;
                        cases.push((None, Vec::new()));
                    } else {
                        let s = self.stmt()?;
                        match cases.last_mut() {
                            Some(c) => c.1.push(s),
                            None => return err(s.line, "a statement before the first case"),
                        }
                    }
                }
                return Ok(St::Switch(v, cases));
            }
            "return" => St::Return(match self.peek() {
                Tok::P(";") => None,
                _ => Some(self.expr()?),
            }),
            "break" => St::Break,
            "continue" => St::Continue,
            "discard" => St::Discard,
            _ => {
                self.i = from;
                return self.simple();
            }
        };
        self.need(";")?;
        Ok(st)
    }

    fn expr(&mut self) -> Res<Ex> {
        let mut a = self.assign()?;
        let mut n = 0;
        while self.eat(",") {
            let line = self.line();
            let b = self.assign()?;
            n += 1;
            if n > MAX_DEPTH {
                return err(line, "nested too deep");
            }
            a = Ex {
                kind: ExKind::Comma(Box::new(a), Box::new(b)),
                line,
            };
        }
        Ok(a)
    }

    fn assign(&mut self) -> Res<Ex> {
        self.deeper(|p| {
            let line = p.line();
            let a = p.binary(0)?;
            if p.eat("?") {
                let b = p.assign()?;
                p.need(":")?;
                let c = p.assign()?;
                let kind = ExKind::Cond(Box::new(a), Box::new(b), Box::new(c));
                return Ok(Ex { kind, line });
            }
            let op = match p.peek() {
                Tok::P("=") => "",
                Tok::P("+=") => "+",
                Tok::P("-=") => "-",
                Tok::P("*=") => "*",
                Tok::P("/=") => "/",
                Tok::P("%=") => "%",
                Tok::P("&=") => "&",
                Tok::P("|=") => "|",
                Tok::P("^=") => "^",
                Tok::P("<<=") => "<<",
                Tok::P(">>=") => ">>",
                _ => return Ok(a),
            };
            p.i += 1;
            let b = p.assign()?;
            let kind = ExKind::Assign(op, Box::new(a), Box::new(b));
            Ok(Ex { kind, line })
        })
    }

    fn binary(&mut self, min: u8) -> Res<Ex> {
        let mut a = self.unary()?;
        let mut n = 0;
        while let Tok::P(p) = *self.peek() {
            let Some(l) = level(p).filter(|l| *l >= min) else {
                break;
            };
            let line = self.line();
            self.i += 1;
            let b = self.binary(l + 1)?;
            // a long chain is as deep as it is long
            n += 1;
            if n > 4 * MAX_DEPTH {
                return err(line, "nested too deep");
            }
            a = Ex {
                kind: ExKind::Bin(p, Box::new(a), Box::new(b)),
                line,
            };
        }
        Ok(a)
    }

    fn unary(&mut self) -> Res<Ex> {
        let line = self.line();
        if let Tok::P(p @ ("+" | "-" | "!" | "~" | "++" | "--")) = *self.peek() {
            self.i += 1;
            let a = Box::new(self.deeper(|p| p.unary())?);
            let kind = match p {
                "++" => ExKind::Step(true, false, a),
                "--" => ExKind::Step(false, false, a),
                _ => ExKind::Un(p, a),
            };
            return Ok(Ex { kind, line });
        }
        let mut e = self.primary()?;
        let mut n = 0;
        loop {
            let line = self.line();
            n += 1;
            if n > MAX_DEPTH {
                return err(line, "nested too deep");
            }
            let kind = if self.eat("[") {
                let i = self.expr()?;
                self.need("]")?;
                ExKind::Index(Box::new(e), Box::new(i))
            } else if self.eat(".") {
                let f = self.name()?;
                if &*f == "length" && self.eat("(") {
                    self.need(")")?;
                    ExKind::Length(Box::new(e))
                } else {
                    ExKind::Field(Box::new(e), f)
                }
            } else if self.eat("++") {
                ExKind::Step(true, true, Box::new(e))
            } else if self.eat("--") {
                ExKind::Step(false, true, Box::new(e))
            } else {
                return Ok(e);
            };
            e = Ex { kind, line };
        }
    }

    fn args(&mut self) -> Res<Vec<Ex>> {
        self.need("(")?;
        let mut args = Vec::new();
        self.no_void();
        while !self.eat(")") {
            if !args.is_empty() {
                self.need(",")?;
            }
            args.push(self.assign()?);
        }
        Ok(args)
    }

    fn primary(&mut self) -> Res<Ex> {
        let line = self.line();
        let ex = |kind| Ok(Ex { kind, line });
        match self.peek().clone() {
            Tok::Int(v) => {
                self.i += 1;
                ex(ExKind::Lit(Base::Int, v))
            }
            Tok::Uint(v) => {
                self.i += 1;
                ex(ExKind::Lit(Base::Uint, v))
            }
            Tok::Float(v) => {
                self.i += 1;
                ex(ExKind::Lit(Base::Float, v.to_bits()))
            }
            Tok::P("(") => self.paren(),
            Tok::Id(n) => {
                if self.is_type() {
                    let ty = self.type_spec(&mut None)?;
                    return ex(ExKind::Make(ty, self.args()?));
                }
                self.i += 1;
                match &*n {
                    "true" => return ex(ExKind::Lit(Base::Bool, !0)),
                    "false" => return ex(ExKind::Lit(Base::Bool, 0)),
                    _ => {}
                }
                if matches!(self.peek(), Tok::P("(")) {
                    return ex(ExKind::Call(n, self.args()?));
                }
                ex(ExKind::Var(n))
            }
            _ => self.fail(),
        }
    }
}
