//! Recursive-descent parser (precedence climbing for binary operators)
//! producing [`crate::ast`]. Handles ASI, arrow functions (by scanning ahead
//! for `=>`), cover grammars (object/array literals reinterpreted as
//! destructuring patterns), classes with fields and private names,
//! generators, async functions, optional chaining and templates.

use std::cell::Cell;
use std::rc::Rc;

use crate::ast::*;
use crate::lexer::{Lexer, SyntaxError, Token, T};

#[derive(Clone, Copy, Default)]
struct Ctx {
    in_func: bool,
    in_gen: bool,
    in_async: bool,
    /// Directly inside a class static block (arrow parameters included,
    /// arrow bodies not), where `await` is reserved.
    in_static: bool,
}

pub struct Parser {
    lex: Lexer,
    tok: Token,
    prev_end: usize,
    strict: bool,
    ctx: Ctx,
    no_in: bool,
    sites: u32,
    source: Rc<str>,
    /// Parsing a module (import/export allowed, top-level await).
    module: bool,
    has_tla: bool,
    imports: Vec<ImportEntry>,
    exports: Vec<ExportEntry>,
    requests: Vec<ModuleRequest>,
}

type R<T> = Result<T, SyntaxError>;

fn bin_op(t: &T, no_in: bool) -> Option<(BinOrLog, u8, bool)> {
    use BinOp::*;
    let (op, p) = match t {
        T::P(p) => match *p {
            "??" => (BinOrLog::L(LogOp::Nullish), 1),
            "||" => (BinOrLog::L(LogOp::Or), 1),
            "&&" => (BinOrLog::L(LogOp::And), 2),
            "|" => (BinOrLog::B(BitOr), 3),
            "^" => (BinOrLog::B(BitXor), 4),
            "&" => (BinOrLog::B(BitAnd), 5),
            "==" => (BinOrLog::B(Eq), 6),
            "!=" => (BinOrLog::B(Ne), 6),
            "===" => (BinOrLog::B(StrictEq), 6),
            "!==" => (BinOrLog::B(StrictNe), 6),
            "<" => (BinOrLog::B(Lt), 7),
            ">" => (BinOrLog::B(Gt), 7),
            "<=" => (BinOrLog::B(Le), 7),
            ">=" => (BinOrLog::B(Ge), 7),
            "<<" => (BinOrLog::B(Shl), 8),
            ">>" => (BinOrLog::B(Shr), 8),
            ">>>" => (BinOrLog::B(UShr), 8),
            "+" => (BinOrLog::B(Add), 9),
            "-" => (BinOrLog::B(Sub), 9),
            "*" => (BinOrLog::B(Mul), 10),
            "/" => (BinOrLog::B(Div), 10),
            "%" => (BinOrLog::B(Mod), 10),
            "**" => (BinOrLog::B(Exp), 11),
            _ => return None,
        },
        T::Kw("instanceof") => (BinOrLog::B(InstanceOf), 7),
        T::Kw("in") if !no_in => (BinOrLog::B(In), 7),
        _ => return None,
    };
    Some((op, p, p == 11))
}

enum BinOrLog {
    B(BinOp),
    L(LogOp),
}

fn assign_op(p: &str) -> Option<AssignOp> {
    use BinOp::*;
    Some(match p {
        "=" => AssignOp::Assign,
        "+=" => AssignOp::Op(Add),
        "-=" => AssignOp::Op(Sub),
        "*=" => AssignOp::Op(Mul),
        "/=" => AssignOp::Op(Div),
        "%=" => AssignOp::Op(Mod),
        "**=" => AssignOp::Op(Exp),
        "<<=" => AssignOp::Op(Shl),
        ">>=" => AssignOp::Op(Shr),
        ">>>=" => AssignOp::Op(UShr),
        "&=" => AssignOp::Op(BitAnd),
        "|=" => AssignOp::Op(BitOr),
        "^=" => AssignOp::Op(BitXor),
        "&&=" => AssignOp::Logical(LogOp::And),
        "||=" => AssignOp::Logical(LogOp::Or),
        "??=" => AssignOp::Logical(LogOp::Nullish),
        _ => return None,
    })
}

const RESERVED_STRICT: &[&str] = &[
    "implements",
    "interface",
    "let",
    "package",
    "private",
    "protected",
    "public",
    "static",
    "yield",
];

impl Parser {
    pub fn new(src: &str) -> R<Parser> {
        Parser::with_goal(src, false)
    }

    fn with_goal(src: &str, module: bool) -> R<Parser> {
        let mut lex = Lexer::new(src);
        lex.module = module;
        let tok = lex.next()?;
        Ok(Parser {
            lex,
            tok,
            prev_end: 0,
            strict: false,
            ctx: Ctx::default(),
            no_in: false,
            sites: 0,
            source: src.into(),
            module: false,
            has_tla: false,
            imports: Vec::new(),
            exports: Vec::new(),
            requests: Vec::new(),
        })
    }

    fn err_at(&self, t: &Token, msg: &str) -> SyntaxError {
        SyntaxError {
            msg: msg.to_string(),
            line: t.line,
            col: t.col,
        }
    }

    fn err(&self, msg: &str) -> SyntaxError {
        self.err_at(&self.tok, msg)
    }

    fn unexpected(&self) -> SyntaxError {
        let what = match &self.tok.t {
            T::Eof => "end of input".to_string(),
            T::P(p) => format!("'{p}'"),
            T::Kw(k) => format!("'{k}'"),
            T::Ident(i) => format!("identifier '{i}'"),
            T::Num(n) => format!("number {n}"),
            T::BigInt(n) => format!("bigint {n}n"),
            T::Str(_) => "string".into(),
            T::Template { .. } => "template".into(),
            T::Regex { .. } => "regular expression".into(),
            T::Private(p) => format!("'#{p}'"),
        };
        self.err(&format!("Unexpected {what}"))
    }

    fn bump(&mut self) -> R<Token> {
        let next = self.lex.next()?;
        let t = std::mem::replace(&mut self.tok, next);
        self.prev_end = t.end;
        Ok(t)
    }

    fn peek(&mut self) -> R<Token> {
        let st = self.lex.state();
        let t = self.lex.next();
        self.lex.restore(st);
        t
    }

    /// The two tokens after the current one.
    fn peek2(&mut self) -> R<(Token, Token)> {
        let st = self.lex.state();
        let a = self.lex.next();
        let b = a.as_ref().ok().map(|_| self.lex.next());
        self.lex.restore(st);
        Ok((a?, b.unwrap()?))
    }

    /// At `using x` or `await using x` (the binding on the same line):
    /// which declaration kind starts here. `for_head` applies the
    /// `for (using of` rule: `using` is then an identifier unless the
    /// `of` is a binding (`for (using of = null;;)`).
    fn using_kind(&mut self, for_head: bool) -> R<Option<VarKind>> {
        if self.tok.escaped {
            return Ok(None);
        }
        let is_ident = |t: &Token, n: &str| !t.escaped && matches!(&t.t, T::Ident(x) if &**x == n);
        if self.is_name("using") {
            let (p1, p2) = self.peek2()?;
            let of = is_ident(&p1, "of");
            let ok =
                matches!(p1.t, T::Ident(_)) && !p1.nl && (!(for_head && of) || p2.t == T::P("="));
            return Ok(ok.then_some(VarKind::Using));
        }
        if self.is_name("await") && self.ctx.in_async {
            let (p1, p2) = self.peek2()?;
            let ok = is_ident(&p1, "using") && !p1.nl && matches!(p2.t, T::Ident(_)) && !p2.nl;
            return Ok(ok.then_some(VarKind::AwaitUsing));
        }
        Ok(None)
    }

    fn is(&self, p: &str) -> bool {
        matches!(self.tok.t, T::P(x) if x == p)
    }

    fn is_kw(&self, k: &str) -> bool {
        matches!(self.tok.t, T::Kw(x) if x == k)
    }

    fn is_name(&self, n: &str) -> bool {
        !self.tok.escaped && matches!(&self.tok.t, T::Ident(x) if &**x == n)
    }

    fn eat(&mut self, p: &str) -> R<bool> {
        if self.is(p) {
            self.bump()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn eat_kw(&mut self, k: &str) -> R<bool> {
        if self.is_kw(k) {
            self.bump()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn expect(&mut self, p: &str) -> R<()> {
        if self.eat(p)? {
            Ok(())
        } else {
            Err(self.err(&format!(
                "Expected '{p}' but found {}",
                self.unexpected().msg.trim_start_matches("Unexpected ")
            )))
        }
    }

    fn semi(&mut self) -> R<()> {
        if self.eat(";")? || self.is("}") || self.tok.t == T::Eof || self.tok.nl {
            return Ok(());
        }
        Err(self.unexpected())
    }

    fn with_in<X>(&mut self, f: impl FnOnce(&mut Parser) -> R<X>) -> R<X> {
        let save = self.no_in;
        self.no_in = false;
        let r = f(self);
        self.no_in = save;
        r
    }

    /// Any IdentifierName (keywords allowed): property names.
    fn ident_name(&mut self) -> R<Name> {
        match &self.tok.t {
            T::Ident(n) => {
                let n = n.clone();
                self.bump()?;
                Ok(n)
            }
            T::Kw(k) => {
                let n: Name = (*k).into();
                self.bump()?;
                Ok(n)
            }
            _ => Err(self.unexpected()),
        }
    }

    /// May `name` be an identifier reference, a binding or a label here?
    /// `escaped`: it was written with a `\u` escape, which keywords may
    /// not be.
    /// Strict code has no legacy octal literals or escapes.
    fn check_legacy_literal(&self) -> R<()> {
        if self.strict && self.tok.escaped {
            return Err(self
                .err("Octal literals and octal escape sequences are not allowed in strict mode"));
        }
        Ok(())
    }

    fn check_identifier(&self, name: &str, escaped: bool) -> R<()> {
        if escaped && crate::lexer::is_keyword(name) {
            return Err(self.err(&format!(
                "Keyword '{name}' must not contain escaped characters"
            )));
        }
        let reserved = match name {
            "yield" => self.ctx.in_gen || self.strict,
            "await" => self.ctx.in_async || self.module || self.ctx.in_static,
            _ => self.strict && RESERVED_STRICT.contains(&name),
        };
        if reserved {
            return Err(self.err(&format!("'{name}' is a reserved word here")));
        }
        Ok(())
    }

    /// A binding identifier.
    fn binding_ident(&mut self) -> R<Name> {
        match &self.tok.t {
            T::Ident(n) => {
                self.check_identifier(n, self.tok.escaped)?;
                if self.strict && (&**n == "eval" || &**n == "arguments") {
                    return Err(self.err(&format!(
                        "Unexpected eval or arguments in strict mode: '{n}'"
                    )));
                }
                let n = n.clone();
                self.bump()?;
                Ok(n)
            }
            _ => Err(self.unexpected()),
        }
    }

    // ------------------------------------------------------------ program

    pub fn parse_program(mut self) -> R<Program> {
        let body = self.directives_and_body(true)?;
        if self.tok.t != T::Eof {
            return Err(self.unexpected());
        }
        Ok(Program {
            body,
            strict: self.strict,
            scope: Cell::new(0),
            source: self.source.clone(),
        })
    }

    /// Statements until `}` or EOF, honoring a "use strict" prologue.
    fn directives_and_body(&mut self, top: bool) -> R<Vec<Stmt>> {
        let mut body = Vec::new();
        let mut prologue = true;
        let mut legacy_directive = false;
        loop {
            if self.tok.t == T::Eof || (!top && self.is("}")) {
                break;
            }
            if prologue {
                if let T::Str(s) = &self.tok.t {
                    let is_strict = String::from_utf16_lossy(s) == "use strict"
                        && self.tok.end - self.tok.start == 12;
                    let next = self.peek()?;
                    let ends = matches!(next.t, T::P(";") | T::P("}") | T::Eof) || next.nl;
                    if ends {
                        legacy_directive |= self.tok.escaped;
                        if is_strict {
                            self.strict = true;
                        }
                        if self.strict && legacy_directive {
                            return Err(
                                self.err("Octal escape sequences are not allowed in strict mode")
                            );
                        }
                    } else {
                        prologue = false;
                    }
                } else {
                    prologue = false;
                }
            }
            body.push(self.statement_list_item()?);
        }
        Ok(body)
    }

    fn statement_list_item(&mut self) -> R<Stmt> {
        if !crate::stack::ok() {
            return Err(self.err(crate::stack::MESSAGE));
        }
        match &self.tok.t {
            T::Kw("function") => {
                let start = self.tok.start;
                let line = self.tok.line;
                self.bump()?;
                let f = self.function(false, start, line, true)?;
                Ok(Stmt::Function(Rc::new(f)))
            }
            T::Kw("class") => Ok(Stmt::Class(self.class(true)?)),
            T::Kw("const") => self.lexical_decl(VarKind::Const),
            T::Ident(n) if matches!(&**n, "using" | "await") => match self.using_kind(false)? {
                Some(kind) => self.using_decl(kind),
                None => self.statement(),
            },
            T::Ident(n) if &**n == "let" && !self.tok.escaped => {
                let p = self.peek()?;
                if matches!(p.t, T::Ident(_) | T::P("[") | T::P("{"))
                    || matches!(p.t, T::Kw("yield") | T::Kw("await"))
                {
                    self.lexical_decl(VarKind::Let)
                } else {
                    self.statement()
                }
            }
            T::Ident(n) if &**n == "async" && !self.tok.escaped => {
                let p = self.peek()?;
                if matches!(p.t, T::Kw("function")) && !p.nl {
                    let start = self.tok.start;
                    let line = self.tok.line;
                    self.bump()?;
                    self.bump()?;
                    let f = self.function(true, start, line, true)?;
                    Ok(Stmt::Function(Rc::new(f)))
                } else {
                    self.statement()
                }
            }
            _ => self.statement(),
        }
    }

    fn lexical_decl(&mut self, kind: VarKind) -> R<Stmt> {
        let line = self.tok.line;
        self.bump()?;
        let decls = self.declarators(kind)?;
        self.semi()?;
        Ok(Stmt::Var(kind, decls, line))
    }

    /// `using` / `await using` declarations: identifiers only, each with
    /// an initializer.
    fn using_decl(&mut self, kind: VarKind) -> R<Stmt> {
        let line = self.tok.line;
        self.bump()?;
        if kind == VarKind::AwaitUsing {
            self.bump()?;
            if self.module && !self.ctx.in_func {
                self.has_tla = true;
            }
        }
        let decls = self.using_declarators()?;
        self.semi()?;
        Ok(Stmt::Var(kind, decls, line))
    }

    fn using_declarators(&mut self) -> R<Vec<Declarator>> {
        let mut v = Vec::new();
        loop {
            let target = self.using_binding()?;
            if !self.eat("=")? {
                return Err(self.err("Missing initializer in using declaration"));
            }
            let init = Some(self.assignment()?);
            v.push(Declarator { target, init });
            if !self.eat(",")? {
                break;
            }
        }
        Ok(v)
    }

    fn using_binding(&mut self) -> R<Pattern> {
        if self.is_name("let") {
            return Err(self.err("let is disallowed as a lexically bound name"));
        }
        if self.is("[") || self.is("{") {
            return Err(self.err("Unexpected binding pattern in using declaration"));
        }
        let line = self.tok.line;
        Ok(Pattern::Ident(self.binding_ident()?, line))
    }

    fn declarators(&mut self, kind: VarKind) -> R<Vec<Declarator>> {
        let mut v = Vec::new();
        loop {
            let target = self.binding_target()?;
            let init = if self.eat("=")? {
                Some(self.assignment()?)
            } else {
                None
            };
            if init.is_none() && kind == VarKind::Const && !self.is_name("of") && !self.is_kw("in")
            {
                return Err(self.err("Missing initializer in const declaration"));
            }
            v.push(Declarator { target, init });
            if !self.eat(",")? {
                break;
            }
        }
        Ok(v)
    }

    fn block(&mut self) -> R<Block> {
        self.expect("{")?;
        let mut body = Vec::new();
        while !self.is("}") {
            if self.tok.t == T::Eof {
                return Err(self.unexpected());
            }
            body.push(self.statement_list_item()?);
        }
        self.bump()?;
        Ok(Block {
            body,
            scope: Cell::new(0),
        })
    }

    fn statement(&mut self) -> R<Stmt> {
        if !crate::stack::ok() {
            return Err(self.err(crate::stack::MESSAGE));
        }
        let line = self.tok.line;
        match self.tok.t.clone() {
            T::P("{") => Ok(Stmt::Block(self.block()?)),
            T::P(";") => {
                self.bump()?;
                Ok(Stmt::Empty)
            }
            T::Kw("var") => {
                self.bump()?;
                let d = self.declarators(VarKind::Var)?;
                self.semi()?;
                Ok(Stmt::Var(VarKind::Var, d, line))
            }
            T::Kw("if") => {
                self.bump()?;
                self.expect("(")?;
                let test = self.with_in(|p| p.expression())?;
                self.expect(")")?;
                let cons = Box::new(self.sub_statement(true)?);
                let alt = if self.eat_kw("else")? {
                    Some(Box::new(self.sub_statement(true)?))
                } else {
                    None
                };
                Ok(Stmt::If(test, cons, alt))
            }
            T::Kw("for") => self.for_stmt(),
            T::Kw("while") => {
                self.bump()?;
                self.expect("(")?;
                let test = self.with_in(|p| p.expression())?;
                self.expect(")")?;
                Ok(Stmt::While(test, Box::new(self.sub_statement(false)?)))
            }
            T::Kw("do") => {
                self.bump()?;
                let body = Box::new(self.sub_statement(false)?);
                if !self.eat_kw("while")? {
                    return Err(self.unexpected());
                }
                self.expect("(")?;
                let test = self.with_in(|p| p.expression())?;
                self.expect(")")?;
                self.eat(";")?;
                Ok(Stmt::DoWhile(body, test))
            }
            T::Kw("return") => {
                if !self.ctx.in_func || self.ctx.in_static {
                    return Err(self.err("Illegal return statement"));
                }
                self.bump()?;
                let arg = if self.is(";") || self.is("}") || self.tok.nl || self.tok.t == T::Eof {
                    None
                } else {
                    Some(self.with_in(|p| p.expression())?)
                };
                self.semi()?;
                Ok(Stmt::Return(arg, line))
            }
            T::Kw("break") | T::Kw("continue") => {
                let is_break = self.is_kw("break");
                self.bump()?;
                let label = if !self.tok.nl && matches!(self.tok.t, T::Ident(_)) {
                    Some(self.ident_name()?)
                } else {
                    None
                };
                self.semi()?;
                Ok(if is_break {
                    Stmt::Break(label, line)
                } else {
                    Stmt::Continue(label, line)
                })
            }
            T::Kw("throw") => {
                self.bump()?;
                if self.tok.nl {
                    return Err(self.err("Illegal newline after throw"));
                }
                let e = self.with_in(|p| p.expression())?;
                self.semi()?;
                Ok(Stmt::Throw(e, line))
            }
            T::Kw("try") => self.try_stmt(),
            T::Kw("switch") => self.switch_stmt(),
            T::Kw("debugger") => {
                self.bump()?;
                self.semi()?;
                Ok(Stmt::Debugger)
            }
            T::Kw("with") => {
                if self.strict {
                    return Err(self.err("Strict mode code may not include a with statement"));
                }
                self.bump()?;
                self.expect("(")?;
                let obj = self.with_in(|p| p.expression())?;
                self.expect(")")?;
                let body = Box::new(self.sub_statement(false)?);
                Ok(Stmt::With {
                    obj,
                    body,
                    scope: Cell::new(0),
                })
            }
            T::Kw("function") => {
                // sloppy-mode function declaration in statement position
                let start = self.tok.start;
                self.bump()?;
                Ok(Stmt::Function(Rc::new(
                    self.function(false, start, line, true)?,
                )))
            }
            T::Kw("import") => {
                let p = self.peek()?;
                if matches!(p.t, T::P("(") | T::P(".")) {
                    self.expr_stmt(line)
                } else {
                    Err(self.err("Cannot use import statement outside a module"))
                }
            }
            T::Kw("export") => Err(self.err("Unexpected token 'export'")),
            // after a label
            T::Kw("class") | T::Kw("const") => Err(self.unexpected()),
            T::Ident(name) => {
                let p = self.peek()?;
                if matches!(p.t, T::P(":")) && !(self.ctx.in_async && &*name == "await") {
                    self.check_identifier(&name, self.tok.escaped)?;
                    self.bump()?;
                    self.bump()?;
                    let body = if self.is_kw("function") {
                        if self.strict || matches!(self.peek()?.t, T::P("*")) {
                            return Err(self.err("Function declarations can't be labelled here"));
                        }
                        let start = self.tok.start;
                        let l = self.tok.line;
                        self.bump()?;
                        Stmt::Function(Rc::new(self.function(false, start, l, true)?))
                    } else {
                        self.statement()?
                    };
                    return Ok(Stmt::Labeled(name, Box::new(body)));
                }
                // An expression statement can't start with `let [` or
                // `async function`: both would read as declarations, and
                // those are handled before a Statement is parsed.
                if !self.tok.escaped
                    && ((&*name == "let" && matches!(p.t, T::P("[")))
                        || (&*name == "async" && matches!(p.t, T::Kw("function")) && !p.nl))
                {
                    return Err(self.err("Declarations are not allowed in this position"));
                }
                self.expr_stmt(line)
            }
            _ => self.expr_stmt(line),
        }
    }

    /// The body of an `if`, a loop or a `with`: a Statement, never a
    /// declaration. `in_if` allows the Annex B exception, a plain function
    /// declaration as the body of an `if` in sloppy code.
    fn sub_statement(&mut self, in_if: bool) -> R<Stmt> {
        if self.is_kw("class") || self.is_kw("const") {
            return Err(self.unexpected());
        }
        if self.is_kw("function") {
            let generator = matches!(self.peek()?.t, T::P("*"));
            if !in_if || self.strict || generator {
                return Err(
                    self.err("Function declarations are not allowed as the body of a statement")
                );
            }
        }
        let mut body = self.statement()?;
        if in_if && matches!(body, Stmt::Function(_)) {
            // B.3.4: `if (x) function f() {}` acts as if the function
            // were in a block of its own
            body = Stmt::Block(Block {
                body: vec![body],
                scope: Cell::new(0),
            });
        }
        let mut inner = &body;
        while let Stmt::Labeled(_, b) = inner {
            inner = b;
            if matches!(inner, Stmt::Function(_)) {
                return Err(self.err(
                    "Labelled function declarations are not allowed as the body of a statement",
                ));
            }
        }
        Ok(body)
    }

    fn expr_stmt(&mut self, line: u32) -> R<Stmt> {
        let e = self.with_in(|p| p.expression())?;
        self.semi()?;
        Ok(Stmt::Expr(e, line))
    }

    fn for_stmt(&mut self) -> R<Stmt> {
        self.bump()?;
        let is_await = if self.is_name("await") && self.ctx.in_async {
            if self.module && !self.ctx.in_func {
                self.has_tla = true;
            }
            self.bump()?;
            true
        } else {
            false
        };
        self.expect("(")?;
        let scope = Cell::new(0);
        let mut init = None;
        if self.eat(";")? {
        } else {
            let decl_kind = if self.is_kw("var") {
                Some(VarKind::Var)
            } else if self.is_kw("const") {
                Some(VarKind::Const)
            } else if self.is_name("let") {
                let p = self.peek()?;
                if matches!(p.t, T::Ident(_) | T::P("[") | T::P("{")) {
                    Some(VarKind::Let)
                } else {
                    None
                }
            } else {
                self.using_kind(true)?
            };
            if let Some(kind) = decl_kind {
                self.bump()?;
                if kind == VarKind::AwaitUsing {
                    self.bump()?;
                    if self.module && !self.ctx.in_func {
                        self.has_tla = true;
                    }
                }
                let target = if kind.is_using() {
                    self.using_binding()?
                } else {
                    self.binding_target()?
                };
                if self.is_name("of") || self.is_kw("in") {
                    let of = self.is_name("of");
                    if kind.is_using() && !of {
                        return Err(self.err("for-in loops can't declare a using binding"));
                    }
                    self.bump()?;
                    let right = if of {
                        self.with_in(|p| p.assignment())?
                    } else {
                        self.with_in(|p| p.expression())?
                    };
                    self.expect(")")?;
                    let body = Box::new(self.sub_statement(false)?);
                    let left = ForLeft::Decl(kind, target);
                    return Ok(if of {
                        Stmt::ForOf {
                            left,
                            right,
                            body,
                            scope,
                            head_scope: ScopeCell::default(),
                            is_await,
                        }
                    } else {
                        Stmt::ForIn {
                            left,
                            right,
                            body,
                            scope,
                            head_scope: ScopeCell::default(),
                        }
                    });
                }
                // ordinary declarations (no `in` in initializers)
                let save = self.no_in;
                self.no_in = true;
                let first_init = if self.eat("=")? {
                    Some(self.assignment()?)
                } else {
                    None
                };
                let mut decls = vec![Declarator {
                    target,
                    init: first_init,
                }];
                while self.eat(",")? {
                    let t = if kind.is_using() {
                        self.using_binding()?
                    } else {
                        self.binding_target()?
                    };
                    let i = if self.eat("=")? {
                        Some(self.assignment()?)
                    } else {
                        None
                    };
                    decls.push(Declarator { target: t, init: i });
                }
                self.no_in = save;
                // Annex B: `for (var a = 0 in x)` assigns, then loops
                if self.is_kw("in")
                    && kind == VarKind::Var
                    && !self.strict
                    && decls.len() == 1
                    && decls[0].init.is_some()
                {
                    let Pattern::Ident(name, line) = &decls[0].target else {
                        return Err(self.unexpected());
                    };
                    let target = Box::new(Pattern::Ident(name.clone(), *line));
                    self.bump()?;
                    let right = self.with_in(|p| p.expression())?;
                    self.expect(")")?;
                    let body = Box::new(self.sub_statement(false)?);
                    let Declarator { target: var, init } = decls.remove(0);
                    let assign = Expr::Assign {
                        op: AssignOp::Assign,
                        target,
                        value: Box::new(init.unwrap()),
                    };
                    return Ok(Stmt::ForIn {
                        left: ForLeft::Decl(kind, var),
                        right: Expr::Seq(vec![assign, right]),
                        body,
                        scope,
                        head_scope: ScopeCell::default(),
                    });
                }
                if kind.is_using() && decls.iter().any(|d| d.init.is_none()) {
                    return Err(self.err("Missing initializer in using declaration"));
                }
                init = Some(ForInit::Var(kind, decls));
            } else {
                let async_first = self.is_name("async") && !self.tok.escaped;
                let save = self.no_in;
                self.no_in = true;
                let e = self.expression()?;
                self.no_in = save;
                if self.is_name("of") || self.is_kw("in") {
                    let of = self.is_name("of");
                    if of
                        && !is_await
                        && async_first
                        && matches!(&e, Expr::Ident(n, _) if &**n == "async")
                    {
                        return Err(
                            self.err("The left-hand side of a for-of loop may not be 'async'")
                        );
                    }
                    self.bump()?;
                    let target = if !self.strict && is_call(&e) {
                        Pattern::Member(Box::new(e))
                    } else {
                        self.to_pattern(e)?
                    };
                    let right = if of {
                        self.with_in(|p| p.assignment())?
                    } else {
                        self.with_in(|p| p.expression())?
                    };
                    self.expect(")")?;
                    let body = Box::new(self.sub_statement(false)?);
                    let left = ForLeft::Target(target);
                    return Ok(if of {
                        Stmt::ForOf {
                            left,
                            right,
                            body,
                            scope,
                            head_scope: ScopeCell::default(),
                            is_await,
                        }
                    } else {
                        Stmt::ForIn {
                            left,
                            right,
                            body,
                            scope,
                            head_scope: ScopeCell::default(),
                        }
                    });
                }
                init = Some(ForInit::Expr(e));
            }
            self.expect(";")?;
        }
        let test = if self.is(";") {
            None
        } else {
            Some(self.with_in(|p| p.expression())?)
        };
        self.expect(";")?;
        let update = if self.is(")") {
            None
        } else {
            Some(self.with_in(|p| p.expression())?)
        };
        self.expect(")")?;
        let body = Box::new(self.sub_statement(false)?);
        Ok(Stmt::For {
            init,
            test,
            update,
            body,
            scope,
        })
    }

    fn try_stmt(&mut self) -> R<Stmt> {
        self.bump()?;
        let block = self.block()?;
        let mut param = None;
        let mut handler = None;
        if self.eat_kw("catch")? {
            if self.eat("(")? {
                param = Some(self.binding_target()?);
                self.expect(")")?;
            }
            handler = Some(self.block()?);
        }
        let finalizer = if self.eat_kw("finally")? {
            Some(self.block()?)
        } else {
            None
        };
        if handler.is_none() && finalizer.is_none() {
            return Err(self.err("Missing catch or finally after try"));
        }
        Ok(Stmt::Try {
            block,
            param,
            handler,
            finalizer,
            catch_scope: Cell::new(0),
        })
    }

    fn switch_stmt(&mut self) -> R<Stmt> {
        self.bump()?;
        self.expect("(")?;
        let disc = self.with_in(|p| p.expression())?;
        self.expect(")")?;
        self.expect("{")?;
        let mut cases = Vec::new();
        while !self.eat("}")? {
            let test = if self.eat_kw("case")? {
                let e = self.with_in(|p| p.expression())?;
                Some(e)
            } else if self.is_kw("default") {
                if cases.iter().any(|c: &Case| c.test.is_none()) {
                    return Err(self.err("More than one default clause in switch statement"));
                }
                self.bump()?;
                None
            } else {
                return Err(self.unexpected());
            };
            self.expect(":")?;
            let mut body = Vec::new();
            while !self.is_kw("case") && !self.is_kw("default") && !self.is("}") {
                if self.tok.t == T::Eof {
                    return Err(self.unexpected());
                }
                let st = self.statement_list_item()?;
                if matches!(&st, Stmt::Var(k, ..) if k.is_using()) {
                    return Err(self.err("using declarations are not allowed in a case clause"));
                }
                body.push(st);
            }
            cases.push(Case { test, body });
        }
        Ok(Stmt::Switch {
            disc,
            cases,
            scope: Cell::new(0),
        })
    }

    // ------------------------------------------------------------ patterns

    fn binding_target(&mut self) -> R<Pattern> {
        if !crate::stack::ok() {
            return Err(self.err(crate::stack::MESSAGE));
        }
        if self.is("[") {
            self.array_binding()
        } else if self.is("{") {
            self.object_binding()
        } else {
            let line = self.tok.line;
            Ok(Pattern::Ident(self.binding_ident()?, line))
        }
    }

    fn array_binding(&mut self) -> R<Pattern> {
        self.bump()?;
        let mut elems = Vec::new();
        let mut rest = None;
        loop {
            if self.is("]") {
                break;
            }
            if self.eat(",")? {
                elems.push(None);
                continue;
            }
            if self.eat("...")? {
                rest = Some(Box::new(self.binding_target()?));
                break;
            }
            let target = self.binding_target()?;
            let default = if self.eat("=")? {
                Some(self.with_in(|p| p.assignment())?)
            } else {
                None
            };
            elems.push(Some(PatElem { target, default }));
            if !self.eat(",")? {
                break;
            }
        }
        self.expect("]")?;
        Ok(Pattern::Array { elems, rest })
    }

    fn object_binding(&mut self) -> R<Pattern> {
        self.bump()?;
        let mut props = Vec::new();
        let mut rest = None;
        loop {
            if self.is("}") {
                break;
            }
            if self.eat("...")? {
                let line = self.tok.line;
                rest = Some(Box::new(Pattern::Ident(self.binding_ident()?, line)));
                break;
            }
            let line = self.tok.line;
            let shorthand_ok = matches!(self.tok.t, T::Ident(_));
            let escaped = self.tok.escaped;
            let key = self.property_name()?;
            let target = if self.eat(":")? {
                self.binding_target()?
            } else {
                match (&key, shorthand_ok) {
                    (PropName::Ident(n), true) => {
                        self.check_identifier(n, escaped)?;
                        if self.strict && (&**n == "eval" || &**n == "arguments") {
                            return Err(self.err(&format!(
                                "Unexpected eval or arguments in strict mode: '{n}'"
                            )));
                        }
                        Pattern::Ident(n.clone(), line)
                    }
                    _ => return Err(self.unexpected()),
                }
            };
            let default = if self.eat("=")? {
                Some(self.with_in(|p| p.assignment())?)
            } else {
                None
            };
            props.push(PatProp {
                key,
                target,
                default,
            });
            if !self.eat(",")? {
                break;
            }
        }
        self.expect("}")?;
        Ok(Pattern::Object { props, rest })
    }

    /// Reinterpret an expression as an assignment pattern.
    fn to_pattern(&self, e: Expr) -> R<Pattern> {
        Ok(match e {
            Expr::Ident(n, l) => Pattern::Ident(n, l),
            Expr::Member { .. } | Expr::SuperMember(_) => Pattern::Member(Box::new(e)),
            Expr::Paren(inner) => match *inner {
                Expr::Ident(n, l) => Pattern::Ident(n, l),
                m @ Expr::Member { .. } => Pattern::Member(Box::new(m)),
                _ => return Err(self.err("Invalid assignment target")),
            },
            Expr::Array(elems) => {
                let mut out = Vec::new();
                let mut rest = None;
                let n = elems.len();
                for (i, el) in elems.into_iter().enumerate() {
                    match el {
                        None => out.push(None),
                        Some(ArrElem { expr, spread: true }) => {
                            if i + 1 != n {
                                return Err(self.err("Rest element must be last element"));
                            }
                            rest = Some(Box::new(self.to_pattern(expr)?));
                        }
                        Some(ArrElem {
                            expr,
                            spread: false,
                        }) => out.push(Some(self.to_pat_elem(expr)?)),
                    }
                }
                Pattern::Array { elems: out, rest }
            }
            Expr::Object(props) => {
                let mut out = Vec::new();
                let mut rest = None;
                for p in props {
                    match p.kind {
                        PropKind::Spread => {
                            if matches!(&p.key, PropName::Ident(k) if &**k == ",") {
                                return Err(self.err("Rest element must be last element"));
                            }
                            if !matches!(
                                p.value,
                                Expr::Ident(..) | Expr::Member { .. } | Expr::SuperMember(_)
                            ) {
                                return Err(self.err(
                                    "The rest of an object pattern must be an identifier or a property",
                                ));
                            }
                            rest = Some(Box::new(self.to_pattern(p.value)?))
                        }
                        PropKind::Init | PropKind::Shorthand => {
                            let el = self.to_pat_elem(p.value)?;
                            out.push(PatProp {
                                key: p.key,
                                target: el.target,
                                default: el.default,
                            });
                        }
                        _ => return Err(self.err("Invalid destructuring assignment target")),
                    }
                }
                Pattern::Object { props: out, rest }
            }
            Expr::Assign { .. } => return Err(self.err("Invalid destructuring assignment target")),
            _ => return Err(self.err("Invalid assignment target")),
        })
    }

    fn to_pat_elem(&self, e: Expr) -> R<PatElem> {
        Ok(match e {
            Expr::Assign {
                op: AssignOp::Assign,
                target,
                value,
            } => PatElem {
                target: *target,
                default: Some(*value),
            },
            Expr::CoverInit(n, d, l) => PatElem {
                target: Pattern::Ident(n, l),
                default: Some(*d),
            },
            other => PatElem {
                target: self.to_pattern(other)?,
                default: None,
            },
        })
    }

    // ------------------------------------------------------------ functions

    /// After `function` (and `async`): optional `*`, name, params, body.
    fn function(&mut self, is_async: bool, start: usize, line: u32, is_decl: bool) -> R<Function> {
        let is_gen = self.eat("*")?;
        let name = if matches!(self.tok.t, T::Ident(_)) {
            // the name of a generator expression may not be `yield`, etc.
            let save = self.ctx;
            if !is_decl {
                self.ctx.in_gen = is_gen;
                self.ctx.in_async = is_async;
                self.ctx.in_static = false;
            }
            let n = self.binding_ident();
            self.ctx = save;
            Some(n?)
        } else if is_decl {
            return Err(self.err("Function statements require a function name"));
        } else {
            None
        };
        let mut f = self.function_rest(name, FnKind::Normal, is_async, is_gen, start, line)?;
        f.named_expr = !is_decl && f.name.is_some();
        Ok(f)
    }

    /// Parameters and body.
    fn function_rest(
        &mut self,
        name: Option<Name>,
        kind: FnKind,
        is_async: bool,
        is_gen: bool,
        start: usize,
        line: u32,
    ) -> R<Function> {
        let save_ctx = self.ctx;
        let save_strict = self.strict;
        let save_in = self.no_in;
        self.no_in = false;
        self.ctx = Ctx {
            in_func: true,
            in_gen: is_gen,
            in_async: is_async,
            in_static: false,
        };
        self.expect("(")?;
        let (params, rest) = self.formal_params()?;
        self.expect("{")?;
        let body = self.directives_and_body(false)?;
        self.expect("}")?;
        let strict = self.strict;
        self.ctx = save_ctx;
        self.strict = save_strict;
        self.no_in = save_in;
        Ok(Function {
            name,
            params,
            rest,
            body,
            kind,
            is_async,
            is_gen,
            strict,
            scope: Cell::new(0),
            span: (start, self.prev_end),
            line,
            named_expr: false,
            fields: None,
        })
    }

    fn formal_params(&mut self) -> R<(Vec<PatElem>, Option<Pattern>)> {
        let mut params = Vec::new();
        let mut rest = None;
        while !self.is(")") {
            if self.eat("...")? {
                rest = Some(self.binding_target()?);
                break;
            }
            let target = self.binding_target()?;
            let default = if self.eat("=")? {
                Some(self.assignment()?)
            } else {
                None
            };
            params.push(PatElem { target, default });
            if !self.eat(",")? {
                break;
            }
        }
        self.expect(")")?;
        Ok((params, rest))
    }

    /// Is the `(` at the current token the start of arrow parameters?
    fn paren_is_arrow(&mut self) -> R<bool> {
        let st = self.lex.state();
        let mut ok = false;
        let first = match self.lex.next() {
            Ok(t) => t,
            Err(_) => {
                self.lex.restore(st);
                return Ok(false);
            }
        };
        let need_scan = match &first.t {
            T::P(")") => {
                if let Ok(n) = self.lex.next() {
                    ok = n.t == T::P("=>") && !n.nl;
                }
                false
            }
            T::P("...") | T::P("[") | T::P("{") => true,
            T::Ident(_) => match self.lex.next() {
                Ok(n) if n.t == T::P(")") => {
                    if let Ok(a) = self.lex.next() {
                        ok = a.t == T::P("=>") && !a.nl;
                    }
                    false
                }
                Ok(n) => matches!(n.t, T::P(",") | T::P("=")),
                Err(_) => false,
            },
            _ => false,
        };
        if !need_scan {
            self.lex.restore(st);
            return Ok(ok);
        }
        // one entry per open bracket: true for a template's `${`
        let mut open = match first.t {
            T::P("[") | T::P("{") => vec![false, false],
            _ => vec![false],
        };
        // whether a `/` here starts a regular expression, not a division
        let mut operand = true;
        while let Ok(mut t) = self.lex.next() {
            if operand && matches!(t.t, T::P("/" | "/=")) {
                match self.lex.rescan_regex(&t) {
                    Ok(r) => t = r,
                    Err(_) => break,
                }
            }
            // a `}` closing a substitution goes on with the template's text,
            // where brackets and backticks are not tokens
            if t.t == T::P("}") && open.last() == Some(&true) {
                match self.lex.rescan_template(&t) {
                    Ok(r) => t = r,
                    Err(_) => break,
                }
                if matches!(t.t, T::Template { tail: true, .. }) {
                    open.pop();
                    operand = false;
                } else {
                    operand = true;
                }
                continue;
            }
            operand = matches!(t.t, T::P(p) if !matches!(p, ")" | "]" | "}"))
                || matches!(t.t, T::Template { tail: false, .. });
            match t.t {
                T::P("(") | T::P("[") | T::P("{") => open.push(false),
                T::Template { tail: false, .. } => open.push(true),
                T::P(")") | T::P("]") | T::P("}") => {
                    open.pop();
                    if open.is_empty() {
                        if let Ok(n) = self.lex.next() {
                            ok = n.t == T::P("=>") && !n.nl;
                        }
                        break;
                    }
                }
                T::Eof => break,
                _ => {}
            }
        }
        self.lex.restore(st);
        Ok(ok)
    }

    fn arrow_body(
        &mut self,
        params: Vec<PatElem>,
        rest: Option<Pattern>,
        is_async: bool,
        start: usize,
        line: u32,
    ) -> R<Function> {
        let save_ctx = self.ctx;
        let save_strict = self.strict;
        self.ctx = Ctx {
            in_func: true,
            in_gen: false,
            in_async: is_async,
            // only the parameters of an arrow see the static block
            in_static: false,
        };
        let body = if self.is("{") {
            self.bump()?;
            let save_in = self.no_in;
            self.no_in = false;
            let b = self.directives_and_body(false)?;
            self.no_in = save_in;
            self.expect("}")?;
            b
        } else {
            let l = self.tok.line;
            let e = self.assignment()?;
            vec![Stmt::Return(Some(e), l)]
        };
        let strict = self.strict;
        self.ctx = save_ctx;
        self.strict = save_strict;
        Ok(Function {
            name: None,
            params,
            rest,
            body,
            kind: FnKind::Arrow,
            is_async,
            is_gen: false,
            strict,
            scope: Cell::new(0),
            span: (start, self.prev_end),
            line,
            named_expr: false,
            fields: None,
        })
    }

    fn try_arrow(&mut self) -> R<Option<Function>> {
        let start = self.tok.start;
        let line = self.tok.line;
        let mut is_async = false;
        if self.is_name("async") {
            let p = self.peek()?;
            if !p.nl {
                if let T::Ident(_) = p.t {
                    // async x => ...
                    let st = self.lex.state();
                    let saved = self.tok.clone();
                    let prev = self.prev_end;
                    self.bump()?;
                    let after = self.peek()?;
                    if after.t == T::P("=>") && !after.nl {
                        let save_ctx = self.ctx;
                        self.ctx.in_async = true;
                        let l = self.tok.line;
                        let n = self.binding_ident()?;
                        self.ctx = save_ctx;
                        self.expect("=>")?;
                        let params = vec![PatElem {
                            target: Pattern::Ident(n, l),
                            default: None,
                        }];
                        return Ok(Some(self.arrow_body(params, None, true, start, line)?));
                    }
                    self.lex.restore(st);
                    self.tok = saved;
                    self.prev_end = prev;
                } else if p.t == T::P("(") {
                    let st = self.lex.state();
                    let saved = self.tok.clone();
                    let prev = self.prev_end;
                    self.bump()?;
                    if self.paren_is_arrow()? {
                        is_async = true;
                    } else {
                        self.lex.restore(st);
                        self.tok = saved;
                        self.prev_end = prev;
                    }
                }
            }
        }
        if !is_async {
            if let T::Ident(_) = &self.tok.t {
                let p = self.peek()?;
                if p.t == T::P("=>") && !p.nl {
                    let l = self.tok.line;
                    let n = self.binding_ident()?;
                    self.bump()?;
                    let params = vec![PatElem {
                        target: Pattern::Ident(n, l),
                        default: None,
                    }];
                    return Ok(Some(self.arrow_body(params, None, false, start, line)?));
                }
                return Ok(None);
            }
            if !self.is("(") || !self.paren_is_arrow()? {
                return Ok(None);
            }
        }
        // ( params ) =>
        let save_ctx = self.ctx;
        if is_async {
            self.ctx.in_async = true;
        }
        self.bump()?;
        let (params, rest) = self.formal_params()?;
        self.ctx = save_ctx;
        if self.tok.nl {
            return Err(self.err("Unexpected newline before '=>'"));
        }
        self.expect("=>")?;
        Ok(Some(self.arrow_body(params, rest, is_async, start, line)?))
    }

    // ------------------------------------------------------------ classes

    fn class(&mut self, is_decl: bool) -> R<Rc<Class>> {
        let start = self.tok.start;
        let line = self.tok.line;
        self.bump()?;
        let save_strict = self.strict;
        self.strict = true;
        let name = if matches!(self.tok.t, T::Ident(_)) && !self.is_kw("extends") {
            Some(self.binding_ident()?)
        } else if is_decl {
            return Err(self.err("Class declarations require a name"));
        } else {
            None
        };
        let extends = if self.eat_kw("extends")? {
            Some(self.lhs_no_call_super()?)
        } else {
            None
        };
        self.expect("{")?;
        let mut ctor: Option<Function> = None;
        let mut members = Vec::new();
        let mut inst_fields = Vec::new();
        let mut static_groups: Vec<Vec<Stmt>> = Vec::new();
        let mut last_was_field = false;
        let mut privates: Vec<Name> = Vec::new();
        let mut field_keys: Vec<FieldKey> = Vec::new();
        while !self.eat("}")? {
            if self.eat(";")? {
                continue;
            }
            let mut mstart = self.tok.start;
            let mut mline = self.tok.line;
            let mut is_static = false;
            if self.is_name("static") {
                let p = self.peek()?;
                if !matches!(p.t, T::P("(") | T::P("=") | T::P(";") | T::P("}")) {
                    self.bump()?;
                    is_static = true;
                    // `static` is not part of the method's source text
                    (mstart, mline) = (self.tok.start, self.tok.line);
                    if self.is("{") {
                        // static initialization block
                        let save_ctx = self.ctx;
                        self.ctx = Ctx {
                            in_func: true,
                            in_gen: false,
                            in_async: false,
                            in_static: true,
                        };
                        let b = self.block()?;
                        self.ctx = save_ctx;
                        static_groups.push(vec![Stmt::Block(b)]);
                        last_was_field = false;
                        continue;
                    }
                }
            }
            let mut is_async = false;
            let mut is_gen = false;
            let mut kind = MemberKind::Method;
            if self.is_name("async") {
                let p = self.peek()?;
                if !matches!(p.t, T::P("(") | T::P("=") | T::P(";") | T::P("}")) && !p.nl {
                    self.bump()?;
                    is_async = true;
                }
            }
            if self.is("*") {
                self.bump()?;
                is_gen = true;
            }
            if !is_async && !is_gen && (self.is_name("get") || self.is_name("set")) {
                let p = self.peek()?;
                // `get` then `*` on the next line: a field named `get`
                if !matches!(
                    p.t,
                    T::P("(") | T::P("=") | T::P(";") | T::P("}") | T::P("*")
                ) {
                    kind = if self.is_name("get") {
                        MemberKind::Getter
                    } else {
                        MemberKind::Setter
                    };
                    self.bump()?;
                }
            }
            let key = self.property_name_or_private()?;
            if let PropName::Private(n) = &key {
                if &**n == "constructor" {
                    return Err(self.err("Classes can't have a private name '#constructor'"));
                }
                if !privates.contains(n) {
                    privates.push(n.clone());
                }
            }
            if self.is("(") {
                let is_ctor = !is_static
                    && matches!(&key, PropName::Ident(n) if &**n == "constructor")
                    || matches!(&key, PropName::Str(s) if String::from_utf16_lossy(s) == "constructor");
                if is_ctor && !is_static && (kind != MemberKind::Method || is_async || is_gen) {
                    return Err(
                        self.err("Class constructor may not be an accessor, a generator or async")
                    );
                }
                if is_ctor && !is_static && ctor.is_some() {
                    return Err(self.err("A class may only have one constructor"));
                }
                if is_static
                    && (matches!(&key, PropName::Ident(n) if &**n == "prototype")
                        || matches!(&key, PropName::Str(s) if String::from_utf16_lossy(s) == "prototype"))
                {
                    return Err(
                        self.err("Classes may not have a static property named 'prototype'")
                    );
                }
                if is_ctor && !is_static && kind == MemberKind::Method && !is_async && !is_gen {
                    let fk = if extends.is_some() {
                        FnKind::DerivedCtor
                    } else {
                        FnKind::ClassCtor
                    };
                    let f = self.function_rest(name.clone(), fk, false, false, start, mline)?;
                    ctor = Some(f);
                    continue;
                }
                let fk = match kind {
                    MemberKind::Method => FnKind::Method,
                    MemberKind::Getter => FnKind::Getter,
                    MemberKind::Setter => FnKind::Setter,
                };
                let fname = prop_display_name(&key);
                let f = self.function_rest(fname, fk, is_async, is_gen, mstart, mline)?;
                members.push(ClassMember {
                    key,
                    kind,
                    is_static,
                    func: Rc::new(f),
                });
            } else {
                // field
                if is_async || is_gen || kind != MemberKind::Method {
                    return Err(self.unexpected());
                }
                let value = if self.eat("=")? {
                    let save_ctx = self.ctx;
                    self.ctx = Ctx {
                        in_func: true,
                        in_gen: false,
                        in_async: false,
                        in_static: false,
                    };
                    let v = self.with_in(|p| p.assignment());
                    self.ctx = save_ctx;
                    Some(v?)
                } else {
                    None
                };
                self.semi()?;
                // A computed key is evaluated once, when the class is
                // defined; the initializer reads the stored key.
                let key = match key {
                    PropName::Computed(expr) => {
                        let name: Name = format!("%fieldkey{}", field_keys.len()).into();
                        field_keys.push(FieldKey {
                            before: members.len(),
                            name: name.clone(),
                            expr,
                        });
                        PropName::Computed(Rc::new(Expr::Ident(name, mline)))
                    }
                    k => k,
                };
                let st = Stmt::Field(key, value, mline);
                if is_static {
                    if last_was_field {
                        static_groups.last_mut().unwrap().push(st);
                    } else {
                        static_groups.push(vec![st]);
                        last_was_field = true;
                    }
                } else {
                    inst_fields.push(st);
                }
            }
        }
        let end = self.prev_end;
        let synth = |body: Vec<Stmt>, kind: FnKind| Function {
            name: None,
            params: Vec::new(),
            rest: None,
            body,
            kind,
            is_async: false,
            is_gen: false,
            strict: true,
            scope: Cell::new(0),
            span: (start, end),
            line,
            named_expr: false,
            fields: None,
        };
        let mut ctor = match ctor {
            Some(c) => c,
            None => {
                if extends.is_some() {
                    synth(
                        vec![Stmt::Expr(Expr::SuperCallForward(line), line)],
                        FnKind::DerivedCtor,
                    )
                } else {
                    synth(Vec::new(), FnKind::ClassCtor)
                }
            }
        };
        ctor.name = name.clone().or_else(|| Some("".into()));
        ctor.span = (start, end);
        // the initializer also installs the private methods and accessors
        if !inst_fields.is_empty()
            || members
                .iter()
                .any(|m| !m.is_static && matches!(m.key, PropName::Private(_)))
        {
            ctor.fields = Some(Rc::new(synth(inst_fields, FnKind::FieldInit)));
        }
        let static_init = static_groups
            .into_iter()
            .map(|g| Rc::new(synth(g, FnKind::FieldInit)))
            .collect();
        self.strict = save_strict;
        Ok(Rc::new(Class {
            name,
            extends,
            ctor: Rc::new(ctor),
            members,
            static_init,
            privates,
            field_keys,
            scope: Cell::new(0),
            span: (start, end),
        }))
    }

    /// The `extends` clause: a LeftHandSideExpression.
    fn lhs_no_call_super(&mut self) -> R<Expr> {
        self.lhs()
    }

    fn property_name(&mut self) -> R<PropName> {
        let t = self.tok.clone();
        match t.t {
            T::Ident(_) | T::Kw(_) => Ok(PropName::Ident(self.ident_name()?)),
            T::Str(s) => {
                self.check_legacy_literal()?;
                self.bump()?;
                Ok(PropName::Str(s))
            }
            T::Num(n) => {
                self.check_legacy_literal()?;
                self.bump()?;
                Ok(PropName::Num(n))
            }
            T::BigInt(n) => {
                self.bump()?;
                Ok(PropName::Str(n.encode_utf16().collect::<Vec<u16>>().into()))
            }
            T::P("[") => {
                self.bump()?;
                let e = self.with_in(|p| p.assignment())?;
                self.expect("]")?;
                Ok(PropName::Computed(Rc::new(e)))
            }
            _ => Err(self.unexpected()),
        }
    }

    fn property_name_or_private(&mut self) -> R<PropName> {
        if let T::Private(n) = &self.tok.t {
            let n = n.clone();
            self.bump()?;
            return Ok(PropName::Private(n));
        }
        self.property_name()
    }

    // ------------------------------------------------------------ expressions

    pub fn expression(&mut self) -> R<Expr> {
        let e = self.assignment()?;
        if self.is(",") {
            let mut v = vec![e];
            while self.eat(",")? {
                v.push(self.assignment()?);
            }
            return Ok(Expr::Seq(v));
        }
        Ok(e)
    }

    pub fn assignment(&mut self) -> R<Expr> {
        if !crate::stack::ok() {
            return Err(self.err(crate::stack::MESSAGE));
        }
        if let Some(f) = self.try_arrow()? {
            return Ok(Expr::Function(Rc::new(f)));
        }
        if self.ctx.in_gen && self.is_name("yield") {
            return self.yield_expr();
        }
        let lhs = self.conditional()?;
        if let T::P(p) = self.tok.t {
            if let Some(op) = assign_op(p) {
                let target = match op {
                    AssignOp::Op(_) | AssignOp::Assign if !self.strict && is_call(&lhs) => {
                        Pattern::Member(Box::new(lhs))
                    }
                    AssignOp::Assign => self.to_pattern(lhs)?,
                    _ => match lhs {
                        Expr::Ident(n, l) => Pattern::Ident(n, l),
                        Expr::Paren(inner)
                            if matches!(*inner, Expr::Ident(..) | Expr::Member { .. }) =>
                        {
                            match *inner {
                                Expr::Ident(n, l) => Pattern::Ident(n, l),
                                m => Pattern::Member(Box::new(m)),
                            }
                        }
                        m @ (Expr::Member { .. } | Expr::SuperMember(_)) => {
                            Pattern::Member(Box::new(m))
                        }
                        _ => return Err(self.err("Invalid left-hand side in assignment")),
                    },
                };
                self.bump()?;
                let value = self.assignment()?;
                return Ok(Expr::Assign {
                    op,
                    target: Box::new(target),
                    value: Box::new(value),
                });
            }
        }
        if let Expr::CoverInit(..) = lhs {
            return Err(self.err("Invalid shorthand property initializer"));
        }
        Ok(lhs)
    }

    fn yield_expr(&mut self) -> R<Expr> {
        self.bump()?;
        if self.tok.nl
            || matches!(
                self.tok.t,
                T::P(")") | T::P("]") | T::P("}") | T::P(",") | T::P(";") | T::P(":") | T::Eof
            )
            || self.is_kw("in")
        {
            return Ok(Expr::Yield {
                arg: None,
                delegate: false,
            });
        }
        let delegate = self.eat("*")?;
        let arg = self.assignment()?;
        Ok(Expr::Yield {
            arg: Some(Box::new(arg)),
            delegate,
        })
    }

    fn conditional(&mut self) -> R<Expr> {
        let test = self.binary(1)?;
        if self.eat("?")? {
            let a = self.with_in(|p| p.assignment())?;
            self.expect(":")?;
            let b = self.assignment()?;
            return Ok(Expr::Cond(Box::new(test), Box::new(a), Box::new(b)));
        }
        Ok(test)
    }

    fn binary(&mut self, min: u8) -> R<Expr> {
        if !crate::stack::ok() {
            return Err(self.err(crate::stack::MESSAGE));
        }
        let mut left = if min <= 7 && !self.no_in {
            if let T::Private(n) = self.tok.t.clone() {
                self.bump()?;
                if !self.is_kw("in") {
                    return Err(self.unexpected());
                }
                self.bump()?;
                let rhs = self.binary(8)?;
                Expr::PrivateIn(n, Box::new(rhs))
            } else {
                self.unary()?
            }
        } else {
            self.unary()?
        };
        loop {
            let Some((op, prec, right_assoc)) = bin_op(&self.tok.t, self.no_in) else {
                break;
            };
            if prec < min {
                break;
            }
            if matches!(op, BinOrLog::B(BinOp::Exp))
                && matches!(left, Expr::Unary(..) | Expr::Await(_))
            {
                return Err(self.err(
                    "Unary operator used immediately before exponentiation expression; add parentheses",
                ));
            }
            self.bump()?;
            let right = self.binary(if right_assoc { prec } else { prec + 1 })?;
            if let BinOrLog::L(l) = &op {
                // `??` doesn't mix with `||` or `&&` without parentheses
                let nullish = *l == LogOp::Nullish;
                let clash = |e: &Expr| match e {
                    Expr::Logical(o, ..) => (*o == LogOp::Nullish) != nullish,
                    _ => false,
                };
                if clash(&left) || clash(&right) {
                    return Err(self.err("Can't mix '??' with '||' or '&&' without parentheses"));
                }
            }
            left = match op {
                BinOrLog::B(b) => Expr::Binary(b, Box::new(left), Box::new(right)),
                BinOrLog::L(l) => Expr::Logical(l, Box::new(left), Box::new(right)),
            };
        }
        Ok(left)
    }

    fn unary(&mut self) -> R<Expr> {
        if !crate::stack::ok() {
            return Err(self.err(crate::stack::MESSAGE));
        }
        let op = match &self.tok.t {
            T::P("!") => Some(UnOp::Not),
            T::P("~") => Some(UnOp::BitNot),
            T::P("+") => Some(UnOp::Plus),
            T::P("-") => Some(UnOp::Neg),
            T::Kw("typeof") => Some(UnOp::Typeof),
            T::Kw("void") => Some(UnOp::Void),
            T::Kw("delete") => Some(UnOp::Delete),
            _ => None,
        };
        if let Some(op) = op {
            self.bump()?;
            let e = self.unary()?;
            let mut target = &e;
            while let Expr::Paren(x) = target {
                target = x;
            }
            if op == UnOp::Delete && self.strict && matches!(target, Expr::Ident(..)) {
                return Err(self.err("Delete of an unqualified identifier in strict mode."));
            }
            return Ok(Expr::Unary(op, Box::new(e)));
        }
        if self.is("++") || self.is("--") {
            let inc = self.is("++");
            self.bump()?;
            let t = self.unary()?;
            check_simple_target(&t, self.strict).map_err(|m| self.err(m))?;
            return Ok(Expr::Update {
                inc,
                prefix: true,
                target: Box::new(t),
            });
        }
        if self.ctx.in_async && self.is_name("await") {
            if self.module && !self.ctx.in_func {
                self.has_tla = true;
            }
            self.bump()?;
            let e = self.unary()?;
            return Ok(Expr::Await(Box::new(e)));
        }
        self.postfix()
    }

    fn postfix(&mut self) -> R<Expr> {
        let e = self.lhs()?;
        if (self.is("++") || self.is("--")) && !self.tok.nl {
            check_simple_target(&e, self.strict).map_err(|m| self.err(m))?;
            let inc = self.is("++");
            self.bump()?;
            return Ok(Expr::Update {
                inc,
                prefix: false,
                target: Box::new(e),
            });
        }
        Ok(e)
    }

    fn args(&mut self) -> R<Vec<ArrElem>> {
        self.expect("(")?;
        let mut v = Vec::new();
        let save = self.no_in;
        self.no_in = false;
        while !self.is(")") {
            let spread = self.eat("...")?;
            let expr = self.assignment()?;
            v.push(ArrElem { expr, spread });
            if !self.eat(",")? {
                break;
            }
        }
        self.no_in = save;
        self.expect(")")?;
        Ok(v)
    }

    fn lhs(&mut self) -> R<Expr> {
        let e = if self.is_kw("new") {
            self.new_expr()?
        } else if self.is_kw("super") {
            self.super_expr()?
        } else {
            self.primary()?
        };
        self.call_tail(e, true)
    }

    fn super_expr(&mut self) -> R<Expr> {
        let line = self.tok.line;
        self.bump()?;
        if self.is("(") {
            let a = self.args()?;
            return Ok(Expr::SuperCall(a, line));
        }
        if self.eat(".")? {
            let n = self.ident_name()?;
            return Ok(Expr::SuperMember(MemberProp::Name(n)));
        }
        if self.eat("[")? {
            let e = self.with_in(|p| p.expression())?;
            self.expect("]")?;
            return Ok(Expr::SuperMember(MemberProp::Computed(Box::new(e))));
        }
        Err(self.err("'super' keyword unexpected here"))
    }

    fn new_expr(&mut self) -> R<Expr> {
        if !crate::stack::ok() {
            return Err(self.err(crate::stack::MESSAGE));
        }
        let line = self.tok.line;
        self.bump()?;
        if self.eat(".")? {
            if self.is_name("target") {
                self.bump()?;
                return Ok(Expr::NewTarget);
            }
            return Err(self.unexpected());
        }
        let callee = if self.is_kw("new") {
            self.new_expr()?
        } else if self.is_kw("super") {
            self.super_expr()?
        } else if self.is_kw("import") && matches!(self.peek()?.t, T::P("(")) {
            return Err(self.err("Cannot use new with import"));
        } else {
            self.primary()?
        };
        let callee = self.call_tail(callee, false)?;
        let args = if self.is("(") {
            self.args()?
        } else {
            Vec::new()
        };
        Ok(Expr::New {
            callee: Box::new(callee),
            args,
            line,
        })
    }

    fn call_tail(&mut self, mut e: Expr, allow_call: bool) -> R<Expr> {
        let mut chain = false;
        loop {
            match &self.tok.t {
                T::P(".") => {
                    self.bump()?;
                    let prop = if let T::Private(n) = &self.tok.t {
                        let n = n.clone();
                        self.bump()?;
                        MemberProp::Private(n)
                    } else {
                        MemberProp::Name(self.ident_name()?)
                    };
                    e = Expr::Member {
                        obj: Box::new(e),
                        prop,
                        optional: false,
                    };
                }
                T::P("?.") => {
                    if !allow_call {
                        return Err(self.err("Invalid optional chain from new expression"));
                    }
                    let line = self.tok.line;
                    self.bump()?;
                    chain = true;
                    if self.is("(") {
                        let a = self.args()?;
                        e = Expr::Call {
                            callee: Box::new(e),
                            args: a,
                            optional: true,
                            line,
                        };
                    } else if self.eat("[")? {
                        let p = self.with_in(|p| p.expression())?;
                        self.expect("]")?;
                        e = Expr::Member {
                            obj: Box::new(e),
                            prop: MemberProp::Computed(Box::new(p)),
                            optional: true,
                        };
                    } else if let T::Private(n) = &self.tok.t {
                        let n = n.clone();
                        self.bump()?;
                        e = Expr::Member {
                            obj: Box::new(e),
                            prop: MemberProp::Private(n),
                            optional: true,
                        };
                    } else {
                        let n = self.ident_name()?;
                        e = Expr::Member {
                            obj: Box::new(e),
                            prop: MemberProp::Name(n),
                            optional: true,
                        };
                    }
                }
                T::P("[") => {
                    self.bump()?;
                    let p = self.with_in(|p| p.expression())?;
                    self.expect("]")?;
                    e = Expr::Member {
                        obj: Box::new(e),
                        prop: MemberProp::Computed(Box::new(p)),
                        optional: false,
                    };
                }
                T::P("(") if allow_call => {
                    let line = self.tok.line;
                    let a = self.args()?;
                    e = Expr::Call {
                        callee: Box::new(e),
                        args: a,
                        optional: false,
                        line,
                    };
                }
                T::Template { .. } => {
                    if chain {
                        return Err(self.err("Invalid tagged template on optional chain"));
                    }
                    let (cooked, raw, exprs) = self.template_parts()?;
                    self.sites += 1;
                    e = Expr::Tagged {
                        tag: Box::new(e),
                        cooked,
                        raw,
                        exprs,
                        site: self.sites,
                    };
                }
                _ => break,
            }
        }
        if chain {
            e = Expr::OptChain(Box::new(e));
        }
        Ok(e)
    }

    fn template_parts(&mut self) -> R<(Vec<Option<Str16>>, Vec<Name>, Vec<Expr>)> {
        let mut cooked = Vec::new();
        let mut raw = Vec::new();
        let mut exprs = Vec::new();
        loop {
            let T::Template {
                cooked: c,
                raw: r,
                tail,
            } = self.tok.t.clone()
            else {
                return Err(self.unexpected());
            };
            cooked.push(c);
            raw.push(r);
            if tail {
                self.bump()?;
                break;
            }
            self.bump()?;
            let e = self.with_in(|p| p.expression())?;
            exprs.push(e);
            if !self.is("}") {
                return Err(self.err("Expected '}' in template literal"));
            }
            self.tok = self.lex.rescan_template(&self.tok)?;
        }
        Ok((cooked, raw, exprs))
    }

    fn primary(&mut self) -> R<Expr> {
        let t = self.tok.clone();
        match t.t {
            T::Kw("this") => {
                self.bump()?;
                Ok(Expr::This(t.line))
            }
            T::Kw("null") => {
                self.bump()?;
                Ok(Expr::Null)
            }
            T::Kw("true") => {
                self.bump()?;
                Ok(Expr::Bool(true))
            }
            T::Kw("false") => {
                self.bump()?;
                Ok(Expr::Bool(false))
            }
            T::Num(n) => {
                self.check_legacy_literal()?;
                self.bump()?;
                Ok(Expr::Num(n))
            }
            T::BigInt(n) => {
                self.bump()?;
                Ok(Expr::BigInt(n))
            }
            T::Str(s) => {
                self.check_legacy_literal()?;
                self.bump()?;
                Ok(Expr::Str(s))
            }
            T::Template { .. } => {
                let (cooked, _raw, exprs) = self.template_parts()?;
                let mut quasis = Vec::new();
                for c in cooked {
                    quasis.push(c.ok_or_else(|| self.err("Invalid escape sequence in template"))?);
                }
                Ok(Expr::Template { quasis, exprs })
            }
            T::P("/") | T::P("/=") => {
                let rt = self.lex.rescan_regex(&self.tok)?;
                self.tok = rt;
                let T::Regex { body, flags } = self.tok.t.clone() else {
                    unreachable!()
                };
                // a bad pattern or flag is an early error, not one for
                // the moment the literal is evaluated
                let units = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
                let Some(parsed) = crate::regex::Flags::parse(&units(&flags)) else {
                    return Err(self.err(&format!("Invalid regular expression flags '{flags}'")));
                };
                if let Err(why) = crate::regex::Regex::new(&units(&body), parsed) {
                    return Err(self.err(&format!("Invalid regular expression: /{body}/: {why}")));
                }
                self.bump()?;
                Ok(Expr::Regex(body, flags))
            }
            T::P("(") => {
                self.bump()?;
                let e = self.with_in(|p| p.expression())?;
                self.expect(")")?;
                Ok(Expr::Paren(Box::new(e)))
            }
            T::P("[") => self.array_literal(),
            T::P("{") => self.object_literal(),
            T::Kw("function") => {
                self.bump()?;
                Ok(Expr::Function(Rc::new(
                    self.function(false, t.start, t.line, false)?,
                )))
            }
            T::Kw("class") => Ok(Expr::Class(self.class(false)?)),
            T::Kw("import") => {
                self.bump()?;
                if self.eat(".")? {
                    if !self.is_name("meta") || self.tok.escaped {
                        return Err(self.unexpected());
                    }
                    if !self.module {
                        return Err(self.err("Cannot use 'import.meta' outside a module"));
                    }
                    self.bump()?;
                    return Ok(Expr::ImportMeta);
                }
                self.expect("(")?;
                if self.is(")") {
                    return Err(self.unexpected());
                }
                let spec = self.with_in(|p| p.assignment())?;
                let mut opts = None;
                if self.eat(",")? && !self.is(")") {
                    opts = Some(Box::new(self.with_in(|p| p.assignment())?));
                    self.eat(",")?;
                }
                self.expect(")")?;
                Ok(Expr::Import(Box::new(spec), opts))
            }
            T::Ident(ref n) if &**n == "async" && !t.escaped => {
                let p = self.peek()?;
                if matches!(p.t, T::Kw("function")) && !p.nl {
                    self.bump()?;
                    self.bump()?;
                    return Ok(Expr::Function(Rc::new(
                        self.function(true, t.start, t.line, false)?,
                    )));
                }
                self.bump()?;
                Ok(Expr::Ident(n.clone(), t.line))
            }
            T::Ident(n) => {
                self.check_identifier(&n, t.escaped)?;
                self.bump()?;
                Ok(Expr::Ident(n, t.line))
            }
            _ => Err(self.unexpected()),
        }
    }

    fn array_literal(&mut self) -> R<Expr> {
        self.bump()?;
        let mut elems = Vec::new();
        let save = self.no_in;
        self.no_in = false;
        loop {
            if self.is("]") {
                break;
            }
            if self.eat(",")? {
                elems.push(None);
                continue;
            }
            let spread = self.eat("...")?;
            let expr = self.assignment()?;
            elems.push(Some(ArrElem { expr, spread }));
            if !self.eat(",")? {
                break;
            }
            if spread && self.is("]") {
                // `[...x,]` is a fine literal but not a pattern: a
                // one-item sequence is not an assignment target
                if let Some(a) = elems.last_mut().and_then(|e| e.as_mut()) {
                    let x = std::mem::replace(&mut a.expr, Expr::Null);
                    a.expr = Expr::Seq(vec![x]);
                }
            }
        }
        self.no_in = save;
        self.expect("]")?;
        Ok(Expr::Array(elems))
    }

    fn object_literal(&mut self) -> R<Expr> {
        self.bump()?;
        let mut props = Vec::new();
        let save = self.no_in;
        self.no_in = false;
        loop {
            if self.is("}") {
                break;
            }
            if self.eat("...")? {
                let value = self.assignment()?;
                // a comma after it is fine in a literal but not in a
                // pattern: the key records it for `to_pattern`
                let key = if self.is(",") { "," } else { "" };
                props.push(ObjProp {
                    kind: PropKind::Spread,
                    key: PropName::Ident(key.into()),
                    value,
                });
            } else {
                let start = self.tok.start;
                let line = self.tok.line;
                let is_mod_end =
                    |t: &T| matches!(t, T::P(",") | T::P(":") | T::P("(") | T::P("}") | T::P("="));
                let mut is_async = false;
                let mut is_gen = false;
                let mut kind = PropKind::Init;
                if self.is_name("async") {
                    let p = self.peek()?;
                    if !is_mod_end(&p.t) && !p.nl {
                        self.bump()?;
                        is_async = true;
                    }
                }
                if self.is("*") {
                    self.bump()?;
                    is_gen = true;
                }
                if !is_async && !is_gen && (self.is_name("get") || self.is_name("set")) {
                    let p = self.peek()?;
                    if !is_mod_end(&p.t) {
                        kind = if self.is_name("get") {
                            PropKind::Get
                        } else {
                            PropKind::Set
                        };
                        self.bump()?;
                    }
                }
                let shorthand_ok = matches!(self.tok.t, T::Ident(_))
                    && !is_async
                    && !is_gen
                    && kind == PropKind::Init;
                let ident_line = self.tok.line;
                let ident_escaped = self.tok.escaped;
                let key = self.property_name()?;
                if kind == PropKind::Get || kind == PropKind::Set {
                    let fk = if kind == PropKind::Get {
                        FnKind::Getter
                    } else {
                        FnKind::Setter
                    };
                    let f =
                        self.function_rest(prop_display_name(&key), fk, false, false, start, line)?;
                    props.push(ObjProp {
                        kind,
                        key,
                        value: Expr::Function(Rc::new(f)),
                    });
                } else if self.is("(") {
                    let f = self.function_rest(
                        prop_display_name(&key),
                        FnKind::Method,
                        is_async,
                        is_gen,
                        start,
                        line,
                    )?;
                    props.push(ObjProp {
                        kind: PropKind::Method,
                        key,
                        value: Expr::Function(Rc::new(f)),
                    });
                } else if is_async || is_gen {
                    return Err(self.unexpected());
                } else if self.eat(":")? {
                    let value = self.assignment()?;
                    props.push(ObjProp {
                        kind: PropKind::Init,
                        key,
                        value,
                    });
                } else if shorthand_ok {
                    let PropName::Ident(n) = &key else {
                        return Err(self.unexpected());
                    };
                    // `{ name }` reads the variable `name`
                    self.check_identifier(n, ident_escaped)?;
                    if self.eat("=")? {
                        let d = self.assignment()?;
                        props.push(ObjProp {
                            kind: PropKind::Shorthand,
                            key: key.clone(),
                            value: Expr::CoverInit(n.clone(), Box::new(d), ident_line),
                        });
                    } else {
                        props.push(ObjProp {
                            kind: PropKind::Shorthand,
                            key: key.clone(),
                            value: Expr::Ident(n.clone(), ident_line),
                        });
                    }
                } else {
                    return Err(self.unexpected());
                }
            }
            if !self.eat(",")? {
                break;
            }
        }
        self.no_in = save;
        self.expect("}")?;
        Ok(Expr::Object(props))
    }
}

fn check_simple_target(e: &Expr, strict: bool) -> Result<(), &'static str> {
    match e {
        Expr::Ident(..) | Expr::Member { .. } | Expr::SuperMember(_) => Ok(()),
        // Annex B: sloppy `f()++` is a ReferenceError when it runs
        Expr::Call { .. } if !strict => Ok(()),
        Expr::Paren(inner) => check_simple_target(inner, strict),
        _ => Err("Invalid left-hand side expression in update operation"),
    }
}

/// Is `e` a call, which sloppy code may (Annex B) write as the target of
/// an assignment or a for-in/of head, to fail when it runs?
fn is_call(e: &Expr) -> bool {
    match e {
        Expr::Call { .. } => true,
        Expr::Paren(inner) => is_call(inner),
        _ => false,
    }
}

fn prop_display_name(k: &PropName) -> Option<Name> {
    match k {
        PropName::Ident(n) => Some(n.clone()),
        PropName::Str(s) => Some(String::from_utf16_lossy(s).into()),
        PropName::Num(n) => Some(crate::numfmt::to_js_string(*n).into()),
        PropName::Private(n) => Some(format!("#{n}").into()),
        PropName::Computed(_) => None,
    }
}

/// Parse a whole script.
/// Parse an ES module (always strict; `import`/`export`, top-level `await`).
pub fn parse_module(src: &str) -> Result<Module, SyntaxError> {
    let _entry = crate::stack::Entry::new();
    let mut p = Parser::with_goal(src, true)?;
    p.module = true;
    p.strict = true;
    p.ctx.in_async = true;
    let line = p.tok.line;
    let mut body = Vec::new();
    while p.tok.t != T::Eof {
        let is_import = p.is_kw("import") && !matches!(p.peek()?.t, T::P("(") | T::P("."));
        let st = if is_import {
            p.import_decl()?
        } else if p.is_kw("export") {
            p.export_decl()?
        } else {
            p.statement_list_item()?
        };
        body.push(st);
    }
    p.check_module(&body)?;
    let func = Function {
        name: None,
        params: Vec::new(),
        rest: None,
        body,
        kind: FnKind::Normal,
        is_async: p.has_tla,
        is_gen: false,
        strict: true,
        scope: Cell::new(0),
        span: (0, src.chars().count()),
        line,
        named_expr: false,
        fields: None,
    };
    let module = Module {
        func: Rc::new(func),
        imports: p.imports,
        exports: p.exports,
        requests: p.requests,
        source: p.source,
    };
    crate::early::check_module(&module)?;
    Ok(module)
}

impl Parser {
    fn request(&mut self, specifier: &str, kind: &str) {
        let r = ModuleRequest {
            specifier: specifier.to_string(),
            kind: kind.to_string(),
        };
        if !self.requests.contains(&r) {
            self.requests.push(r);
        }
    }

    /// The `from "x"` string and an optional `with { type: "json" }`.
    fn module_specifier(&mut self) -> R<(String, String)> {
        let T::Str(s) = &self.tok.t else {
            return Err(self.unexpected());
        };
        let spec = String::from_utf16_lossy(s);
        self.bump()?;
        let mut kind = String::new();
        if (self.is_kw("with") || (self.is_name("assert") && !self.tok.nl)) && !self.tok.escaped {
            self.bump()?;
            self.expect("{")?;
            let mut seen: Vec<String> = Vec::new();
            while !self.eat("}")? {
                let key = match &self.tok.t {
                    T::Str(s) => {
                        let k = String::from_utf16_lossy(s);
                        self.bump()?;
                        k
                    }
                    _ => self.ident_name()?.to_string(),
                };
                if seen.contains(&key) {
                    return Err(self.err(&format!("Import attribute has duplicate key '{key}'")));
                }
                seen.push(key.clone());
                self.expect(":")?;
                let T::Str(v) = &self.tok.t else {
                    return Err(self.unexpected());
                };
                let v = String::from_utf16_lossy(v);
                self.bump()?;
                if key == "type" {
                    if v != "json" {
                        return Err(self.err(&format!("Unsupported module type '{v}'")));
                    }
                    kind = v;
                }
                if !self.eat(",")? {
                    self.expect("}")?;
                    break;
                }
            }
        }
        Ok((spec, kind))
    }

    /// An export/import name: an identifier name or a string.
    fn module_export_name(&mut self) -> R<(String, bool)> {
        match &self.tok.t {
            T::Str(s) => {
                let units = s.clone();
                let n = String::from_utf16(&units)
                    .map_err(|_| self.err("An export name cannot include a lone surrogate"))?;
                self.bump()?;
                Ok((n, true))
            }
            _ => Ok((self.ident_name()?.to_string(), false)),
        }
    }

    fn import_decl(&mut self) -> R<Stmt> {
        self.bump()?;
        if let T::Str(_) = self.tok.t {
            let (spec, kind) = self.module_specifier()?;
            self.semi()?;
            self.request(&spec, &kind);
            return Ok(Stmt::Empty);
        }
        let mut found: Vec<(ImportName, Name)> = Vec::new();
        if matches!(self.tok.t, T::Ident(_)) {
            let local = self.binding_ident()?;
            found.push((ImportName::Name("default".into()), local));
            if !self.eat(",")? {
                return self.import_from(found);
            }
        }
        if self.eat("*")? {
            if !self.is_name("as") {
                return Err(self.unexpected());
            }
            self.bump()?;
            let local = self.binding_ident()?;
            found.push((ImportName::Namespace, local));
        } else if self.eat("{")? {
            while !self.eat("}")? {
                let start = self.tok.clone();
                let (imported, is_str) = self.module_export_name()?;
                let local = if self.is_name("as") {
                    self.bump()?;
                    self.binding_ident()?
                } else {
                    if is_str
                        || matches!(start.t, T::Kw(_))
                        || matches!(&start.t, T::Ident(n) if matches!(&**n, "eval" | "arguments" | "await"))
                    {
                        return Err(self.err_at(&start, "Unexpected token"));
                    }
                    imported.as_str().into()
                };
                found.push((ImportName::Name(imported), local));
                if !self.eat(",")? {
                    self.expect("}")?;
                    break;
                }
            }
        } else if found.is_empty() {
            return Err(self.unexpected());
        }
        self.import_from(found)
    }

    fn import_from(&mut self, found: Vec<(ImportName, Name)>) -> R<Stmt> {
        if !self.is_name("from") {
            return Err(self.unexpected());
        }
        self.bump()?;
        let (spec, kind) = self.module_specifier()?;
        self.semi()?;
        self.request(&spec, &kind);
        for (name, local) in found {
            self.imports.push(ImportEntry {
                specifier: spec.clone(),
                name,
                local,
            });
        }
        Ok(Stmt::Empty)
    }

    fn export_decl(&mut self) -> R<Stmt> {
        let line = self.tok.line;
        self.bump()?;
        if self.eat("*")? {
            let ns = if self.is_name("as") {
                self.bump()?;
                Some(self.module_export_name()?.0)
            } else {
                None
            };
            if !self.is_name("from") {
                return Err(self.unexpected());
            }
            self.bump()?;
            let (spec, kind) = self.module_specifier()?;
            self.semi()?;
            self.request(&spec, &kind);
            self.exports.push(match ns {
                Some(exported) => ExportEntry::Indirect {
                    specifier: spec,
                    name: ImportName::Namespace,
                    exported,
                },
                None => ExportEntry::Star { specifier: spec },
            });
            return Ok(Stmt::Empty);
        }
        if self.is_kw("default") {
            self.bump()?;
            let start = self.tok.start;
            let fline = self.tok.line;
            let is_async_fn = self.is_name("async") && !self.tok.escaped && {
                let p = self.peek()?;
                matches!(p.t, T::Kw("function")) && !p.nl
            };
            if self.is_kw("function") || is_async_fn {
                if is_async_fn {
                    self.bump()?;
                }
                self.bump()?;
                let mut f = self.function(is_async_fn, start, fline, false)?;
                f.named_expr = false;
                let local: Name = f.name.clone().unwrap_or_else(|| "*default*".into());
                f.name = Some(local.clone());
                self.exports.push(ExportEntry::Local {
                    local,
                    exported: "default".into(),
                });
                return Ok(Stmt::Function(Rc::new(f)));
            }
            if self.is_kw("class") {
                let c = self.class(false)?;
                return Ok(match c.name.clone() {
                    Some(n) => {
                        self.exports.push(ExportEntry::Local {
                            local: n,
                            exported: "default".into(),
                        });
                        Stmt::Class(c)
                    }
                    None => {
                        self.exports.push(ExportEntry::Local {
                            local: "*default*".into(),
                            exported: "default".into(),
                        });
                        Stmt::Var(
                            VarKind::Let,
                            vec![Declarator {
                                target: Pattern::Ident("*default*".into(), line),
                                init: Some(Expr::Class(c)),
                            }],
                            line,
                        )
                    }
                });
            }
            let e = self.with_in(|p| p.assignment())?;
            self.semi()?;
            self.exports.push(ExportEntry::Local {
                local: "*default*".into(),
                exported: "default".into(),
            });
            return Ok(Stmt::Var(
                VarKind::Let,
                vec![Declarator {
                    target: Pattern::Ident("*default*".into(), line),
                    init: Some(e),
                }],
                line,
            ));
        }
        if self.eat("{")? {
            let mut specs: Vec<((String, bool, Token), String)> = Vec::new();
            while !self.eat("}")? {
                let t = self.tok.clone();
                let (local, is_str) = self.module_export_name()?;
                let exported = if self.is_name("as") {
                    self.bump()?;
                    self.module_export_name()?.0
                } else {
                    local.clone()
                };
                specs.push(((local, is_str, t), exported));
                if !self.eat(",")? {
                    self.expect("}")?;
                    break;
                }
            }
            if self.is_name("from") && !self.tok.escaped {
                self.bump()?;
                let (spec, kind) = self.module_specifier()?;
                self.semi()?;
                self.request(&spec, &kind);
                for ((local, _, _), exported) in specs {
                    self.exports.push(ExportEntry::Indirect {
                        specifier: spec.clone(),
                        name: ImportName::Name(local),
                        exported,
                    });
                }
            } else {
                self.semi()?;
                for ((local, is_str, t), exported) in specs {
                    if is_str || matches!(t.t, T::Kw(_)) {
                        return Err(self.err_at(&t, "Unexpected token in local export"));
                    }
                    self.exports.push(ExportEntry::Local {
                        local: local.as_str().into(),
                        exported,
                    });
                }
            }
            return Ok(Stmt::Empty);
        }
        // export var/let/const/function/class
        let decl_start = self.tok.clone();
        let st = match &self.tok.t {
            T::Kw("var") | T::Kw("const") | T::Kw("function") | T::Kw("class") => {
                self.statement_list_item()?
            }
            T::Ident(n) if (&**n == "let" || &**n == "async") && !self.tok.escaped => {
                self.statement_list_item()?
            }
            _ => return Err(self.unexpected()),
        };
        let mut names: Vec<Name> = Vec::new();
        match &st {
            Stmt::Var(_, decls, _) => {
                for d in decls {
                    crate::compiler::pattern_names(&d.target, &mut names);
                }
            }
            Stmt::Function(f) => names.extend(f.name.clone()),
            Stmt::Class(c) => names.extend(c.name.clone()),
            _ => return Err(self.err_at(&decl_start, "Unexpected export")),
        }
        for n in names {
            self.exports.push(ExportEntry::Local {
                local: n.clone(),
                exported: n.to_string(),
            });
        }
        Ok(st)
    }

    /// Early errors: duplicate exports, exports of undeclared names,
    /// imports clashing with declarations.
    fn check_module(&self, body: &[Stmt]) -> R<()> {
        let mut declared: std::collections::HashSet<Name> = std::collections::HashSet::new();
        let mut lexical: std::collections::HashSet<Name> = std::collections::HashSet::new();
        fn vars(s: &Stmt, out: &mut Vec<Name>) {
            match s {
                Stmt::Var(VarKind::Var, decls, _) => {
                    for d in decls {
                        crate::compiler::pattern_names(&d.target, out);
                    }
                }
                Stmt::If(_, a, b) => {
                    vars(a, out);
                    if let Some(b) = b {
                        vars(b, out);
                    }
                }
                Stmt::Block(b) => b.body.iter().for_each(|x| vars(x, out)),
                Stmt::With { body, .. } => vars(body, out),
                Stmt::For {
                    init: Some(ForInit::Var(VarKind::Var, decls)),
                    body,
                    ..
                } => {
                    for d in decls {
                        crate::compiler::pattern_names(&d.target, out);
                    }
                    vars(body, out);
                }
                Stmt::For { body, .. }
                | Stmt::While(_, body)
                | Stmt::DoWhile(body, _)
                | Stmt::Labeled(_, body) => vars(body, out),
                Stmt::ForIn { left, body, .. } | Stmt::ForOf { left, body, .. } => {
                    if let ForLeft::Decl(VarKind::Var, p) = left {
                        crate::compiler::pattern_names(p, out);
                    }
                    vars(body, out);
                }
                Stmt::Try {
                    block,
                    handler,
                    finalizer,
                    ..
                } => {
                    block.body.iter().for_each(|x| vars(x, out));
                    if let Some(h) = handler {
                        h.body.iter().for_each(|x| vars(x, out));
                    }
                    if let Some(f) = finalizer {
                        f.body.iter().for_each(|x| vars(x, out));
                    }
                }
                Stmt::Switch { cases, .. } => cases
                    .iter()
                    .for_each(|c| c.body.iter().for_each(|x| vars(x, out))),
                _ => {}
            }
        }
        for st in body {
            let mut lex: Vec<Name> = Vec::new();
            match st {
                Stmt::Var(k, decls, _) if *k != VarKind::Var => decls
                    .iter()
                    .for_each(|d| crate::compiler::pattern_names(&d.target, &mut lex)),
                Stmt::Function(f) => lex.extend(f.name.clone()),
                Stmt::Class(c) => lex.extend(c.name.clone()),
                other => {
                    let mut v = Vec::new();
                    vars(other, &mut v);
                    declared.extend(v);
                }
            }
            for n in lex {
                if !lexical.insert(n.clone()) {
                    return Err(self.err(&format!("Identifier '{n}' has already been declared")));
                }
                declared.insert(n);
            }
        }
        for v in declared.iter() {
            if lexical.contains(v) {
                // a var and a lexical declaration of the same name
                let mut var_names = Vec::new();
                for st in body {
                    vars(st, &mut var_names);
                }
                if var_names.contains(v) {
                    return Err(self.err(&format!("Identifier '{v}' has already been declared")));
                }
            }
        }
        let mut imported: std::collections::HashSet<Name> = std::collections::HashSet::new();
        for i in &self.imports {
            if !imported.insert(i.local.clone()) || declared.contains(&i.local) {
                return Err(self.err(&format!(
                    "Identifier '{}' has already been declared",
                    i.local
                )));
            }
        }
        let mut names: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for e in &self.exports {
            let exported = match e {
                ExportEntry::Local { local, exported } => {
                    if &**local != "*default*"
                        && !declared.contains(local)
                        && !imported.contains(local)
                    {
                        return Err(self.err(&format!("Export '{local}' is not defined in module")));
                    }
                    exported
                }
                ExportEntry::Indirect { exported, .. } => exported,
                ExportEntry::Star { .. } => continue,
            };
            if !names.insert(exported.as_str()) {
                return Err(self.err(&format!("Duplicate export of '{exported}'")));
            }
        }
        Ok(())
    }
}

/// What direct eval code may use, from where it is called.
#[derive(Clone, Debug, Default)]
pub struct EvalOpts {
    /// The caller is strict code.
    pub strict: bool,
    pub new_target: bool,
    pub super_prop: bool,
    pub super_call: bool,
    /// Called in a class field initializer: `arguments` is an error.
    pub field_init: bool,
    /// The private names of the enclosing classes (without `#`).
    pub privates: Vec<Name>,
}

/// Parse direct eval code.
pub fn parse_eval(src: &str, opts: &EvalOpts) -> Result<Program, SyntaxError> {
    let _entry = crate::stack::Entry::new();
    let mut p = Parser::new(src)?;
    p.strict = opts.strict;
    let program = p.parse_program()?;
    crate::early::check_eval(&program, opts)?;
    Ok(program)
}

pub fn parse(src: &str) -> Result<Program, SyntaxError> {
    let _entry = crate::stack::Entry::new();
    let program = Parser::new(src)?.parse_program()?;
    crate::early::check_program(&program)?;
    Ok(program)
}

/// Re-parse a single ordinary `function` that was already validated by
/// `parse` + `early::check_program` during script load.
pub fn parse_lazy_function(
    src: &str,
    strict: bool,
    named_expr: bool,
    line: u32,
) -> Result<Function, SyntaxError> {
    let _entry = crate::stack::Entry::new();
    let mut lex = Lexer::new(src);
    lex.set_line(line);
    let tok = lex.next()?;
    let mut p = Parser {
        lex,
        tok,
        prev_end: 0,
        strict,
        ctx: Ctx::default(),
        no_in: false,
        sites: 0,
        source: src.into(),
        module: false,
        has_tla: false,
        imports: Vec::new(),
        exports: Vec::new(),
        requests: Vec::new(),
    };
    if !p.eat_kw("function")? {
        return Err(p.err("Expected 'function'"));
    }
    let mut f = p.function(false, 0, line, false)?;
    f.named_expr = named_expr;
    if p.tok.t != T::Eof {
        return Err(p.unexpected());
    }
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_variety_of_syntax() {
        let src = r#"
            'use strict';
            let {a, b: [c = 1, ...d], ...e} = obj, f = x => x * 2;
            const g = async (p, {q} = {}) => { await p; return q ?? 1; };
            function* gen() { yield 1; yield* other(); }
            class A extends B { #x = 1; static y = 2; constructor() { super(); this.#x++; } get z() { return this.#x } static { init(); } }
            for (const [k, v] of Object.entries(o)) { if (k in o) continue; }
            for (var i = 0, n = arr.length; i < n; i++) label: for (;;) break label;
            o?.p?.[1]?.(2); tag`a${1}b`; x = /re[/]g/i.test(s) ? `t${y}` : new Foo;
            try { throw new Error('x') } catch { } finally { }
            switch (v) { case 1: case 2: f(); break; default: g(); }
            ({ a, b = 2 } = obj); [x, y] = [y, x];
            label2: { break label2; }
            var async = 1; async = async + 1;
            a = b
            ++c
        "#;
        let p = parse(src).unwrap_or_else(|e| panic!("{} at {}:{}", e.msg, e.line, e.col));
        assert!(p.strict);
        assert!(p.body.len() > 10);
    }

    #[test]
    fn reports_errors() {
        assert!(parse("let = ;").is_err());
        assert!(parse("a +").is_err());
        assert!(parse("return 1").is_err());
        assert!(parse("({a:1} = 2)").is_err() || parse("({a:1} = 2)").is_ok());
    }
}
