//! Early errors that need a view of a whole function, block or class:
//! code that parses but that the language says must be rejected before
//! it runs.
//!
//! The parser reports what it can see locally (reserved words, bad
//! literals, misplaced `yield`). This pass walks the finished syntax tree
//! for the rest:
//!
//! * **declarations:** a name declared twice with `let`/`const`/`class`
//!   (or `function` in a block), or declared both lexically and with
//!   `var` in the same scope, also across `for` heads, `catch`
//!   parameters and function parameters;
//! * **functions:** duplicate parameters where they aren't allowed, a
//!   `"use strict"` directive after non-simple parameters, `eval` and
//!   `arguments` as parameter names in strict functions, `yield`/`await`
//!   expressions in the parameters of generators and async functions;
//! * **classes:** private names that no enclosing class declares or that
//!   one declares twice, `arguments` and `super()` in field initializers,
//!   fields called `constructor` (or static `prototype`);
//! * **strict mode:** assignments to `eval` and `arguments`;
//! * **object literals:** more than one `__proto__: value`;
//! * **labels:** a label nested inside itself.

use std::collections::HashSet;

use crate::ast::*;
use crate::lexer::SyntaxError;

type R = Result<(), SyntaxError>;

/// Check a script.
pub fn check_program(p: &Program) -> R {
    no_top_level_using(&p.body)?;
    let mut c = Checker::new(p.strict);
    c.body(&p.body, &[], true)
}

/// `using` declarations are not allowed at the top level of a script or
/// of eval code (modules and bodies are fine).
fn no_top_level_using(body: &[Stmt]) -> R {
    match body
        .iter()
        .find(|s| matches!(s, Stmt::Var(k, ..) if k.is_using()))
    {
        Some(Stmt::Var(_, _, line)) => Err(fail(
            "using declarations are not allowed at the top level of a script",
            *line,
        )),
        _ => Ok(()),
    }
}

/// Check direct eval code, which may use what its caller allows.
pub fn check_eval(p: &Program, o: &crate::parser::EvalOpts) -> R {
    no_top_level_using(&p.body)?;
    let mut c = Checker::new(p.strict);
    c.home = Home {
        super_prop: o.super_prop,
        super_call: o.super_call,
        new_target: o.new_target,
    };
    c.in_field_init = o.field_init;
    if !o.privates.is_empty() {
        c.privates.push(o.privates.iter().cloned().collect());
    }
    c.body(&p.body, &[], true)
}

/// Check a module's body (its top-level declarations are checked by the
/// parser, together with the imports and exports).
pub fn check_module(m: &Module) -> R {
    let mut c = Checker::new(true);
    c.stmts(&m.func.body)
}

fn fail(msg: impl Into<String>, line: u32) -> SyntaxError {
    SyntaxError {
        msg: msg.into(),
        line,
        col: 0,
    }
}

/// A name declared in a scope: is it a plain function declaration (which
/// sloppy code may repeat in a block)?
struct Decl {
    name: Name,
    plain_function: bool,
}

/// What the enclosing non-arrow function allows.
#[derive(Clone, Copy, Default)]
struct Home {
    super_prop: bool,
    super_call: bool,
    new_target: bool,
}

struct Checker {
    strict: bool,
    /// The private names of the enclosing classes, innermost last.
    privates: Vec<HashSet<Name>>,
    /// Inside a class field initializer or static block, where
    /// `arguments` and `super()` are not allowed.
    in_field_init: bool,
    /// Whether `super.x`, `super()` and `new.target` are allowed here.
    home: Home,
    /// Labels around the statement being checked (within one function).
    labels: Vec<Name>,
    /// The line of the last node that had one, for messages.
    line: u32,
}

/// The names a pattern binds.
fn bound_names(p: &Pattern, out: &mut Vec<Name>) {
    match p {
        Pattern::Ident(n, _) => out.push(n.clone()),
        Pattern::Member(_) => {}
        Pattern::Object { props, rest } => {
            for pr in props {
                bound_names(&pr.target, out);
            }
            if let Some(r) = rest {
                bound_names(r, out);
            }
        }
        Pattern::Array { elems, rest } => {
            for e in elems.iter().flatten() {
                bound_names(&e.target, out);
            }
            if let Some(r) = rest {
                bound_names(r, out);
            }
        }
    }
}

/// The names `var` declares in a statement, nested blocks included
/// (functions and classes are their own scopes).
fn var_names(s: &Stmt, out: &mut Vec<Name>) {
    match s {
        Stmt::Var(VarKind::Var, decls, _) => {
            for d in decls {
                bound_names(&d.target, out);
            }
        }
        Stmt::If(_, a, b) => {
            var_names(a, out);
            if let Some(b) = b {
                var_names(b, out);
            }
        }
        Stmt::Block(b) => b.body.iter().for_each(|s| var_names(s, out)),
        Stmt::For { init, body, .. } => {
            if let Some(ForInit::Var(VarKind::Var, decls)) = init {
                for d in decls {
                    bound_names(&d.target, out);
                }
            }
            var_names(body, out);
        }
        Stmt::ForIn { left, body, .. } | Stmt::ForOf { left, body, .. } => {
            if let ForLeft::Decl(VarKind::Var, p) = left {
                bound_names(p, out);
            }
            var_names(body, out);
        }
        Stmt::While(_, body)
        | Stmt::DoWhile(body, _)
        | Stmt::Labeled(_, body)
        | Stmt::With { body, .. } => var_names(body, out),
        Stmt::Try {
            block,
            handler,
            finalizer,
            ..
        } => {
            for b in [Some(block), handler.as_ref(), finalizer.as_ref()]
                .into_iter()
                .flatten()
            {
                b.body.iter().for_each(|s| var_names(s, out));
            }
        }
        Stmt::Switch { cases, .. } => {
            for c in cases {
                c.body.iter().for_each(|s| var_names(s, out));
            }
        }
        _ => {}
    }
}

/// Does the function body start with a `"use strict"` directive?
fn has_use_strict(body: &[Stmt]) -> bool {
    for s in body {
        match s {
            Stmt::Expr(Expr::Str(text), _) => {
                if String::from_utf16_lossy(text) == "use strict" {
                    return true;
                }
            }
            _ => return false,
        }
    }
    false
}

const STRICT_RESERVED: &[&str] = &[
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

impl Checker {
    fn new(strict: bool) -> Checker {
        Checker {
            strict,
            privates: Vec::new(),
            in_field_init: false,
            home: Home::default(),
            labels: Vec::new(),
            line: 0,
        }
    }

    fn err<T>(&self, msg: impl Into<String>) -> Result<T, SyntaxError> {
        Err(fail(msg, self.line))
    }

    fn redeclared<T>(&self, name: &str) -> Result<T, SyntaxError> {
        self.err(format!("Identifier '{name}' has already been declared"))
    }

    /// The lexical declarations directly in `stmts`. `functions` says
    /// whether function declarations count (they do in blocks, not at the
    /// top of a script or function, where they are `var`-like).
    fn lexical_decls(&self, stmts: &[Stmt], functions: bool) -> Result<Vec<Decl>, SyntaxError> {
        let mut out = Vec::new();
        for s in stmts {
            match s {
                Stmt::Var(k, decls, line) if *k != VarKind::Var => {
                    let mut names = Vec::new();
                    for d in decls {
                        bound_names(&d.target, &mut names);
                    }
                    for name in names {
                        if &*name == "let" {
                            return Err(fail("let is disallowed as a lexically bound name", *line));
                        }
                        out.push(Decl {
                            name,
                            plain_function: false,
                        });
                    }
                }
                Stmt::Class(c) => {
                    if let Some(name) = &c.name {
                        out.push(Decl {
                            name: name.clone(),
                            plain_function: false,
                        });
                    }
                }
                Stmt::Function(f) if functions => {
                    if let Some(name) = &f.name {
                        out.push(Decl {
                            name: name.clone(),
                            plain_function: !f.is_async && !f.is_gen,
                        });
                    }
                }
                _ => {}
            }
        }
        Ok(out)
    }

    /// No lexical name twice (sloppy code may repeat plain function
    /// declarations in a block), and none that is also a `var` name.
    fn check_scope(&self, lex: &[Decl], vars: &[Name]) -> R {
        let mut seen: Vec<&Decl> = Vec::with_capacity(lex.len());
        for d in lex {
            if let Some(first) = seen.iter().find(|x| x.name == d.name) {
                let both_functions = first.plain_function && d.plain_function;
                if self.strict || !both_functions {
                    return self.redeclared(&d.name);
                }
            }
            seen.push(d);
        }
        if !vars.is_empty() {
            let vars: HashSet<&Name> = vars.iter().collect();
            if let Some(d) = lex.iter().find(|d| vars.contains(&d.name)) {
                return self.redeclared(&d.name);
            }
        }
        Ok(())
    }

    /// The body of a script or function with parameters `params`.
    fn body(&mut self, stmts: &[Stmt], params: &[Name], check_top: bool) -> R {
        if check_top {
            let lex = self.lexical_decls(stmts, false)?;
            let mut vars = Vec::new();
            for s in stmts {
                var_names(s, &mut vars);
                if let Stmt::Function(f) = s {
                    vars.extend(f.name.clone());
                }
            }
            self.check_scope(&lex, &vars)?;
            if let Some(d) = lex.iter().find(|d| params.contains(&d.name)) {
                return self.redeclared(&d.name);
            }
        }
        self.stmts(stmts)
    }

    /// A block's own statements (also a switch's cases taken together).
    fn block_scope(&mut self, stmts: &[&Stmt]) -> R {
        let owned: Vec<&Stmt> = stmts.to_vec();
        let mut lex = Vec::new();
        let mut vars = Vec::new();
        for s in &owned {
            lex.extend(self.lexical_decls(std::slice::from_ref(*s), true)?);
            var_names(s, &mut vars);
        }
        self.check_scope(&lex, &vars)
    }

    fn stmts(&mut self, stmts: &[Stmt]) -> R {
        for s in stmts {
            self.stmt(s)?;
        }
        Ok(())
    }

    fn block(&mut self, b: &Block) -> R {
        let refs: Vec<&Stmt> = b.body.iter().collect();
        self.block_scope(&refs)?;
        self.stmts(&b.body)
    }

    /// A `let`/`const` loop head: its names may not repeat, be `let`, or
    /// be redeclared with `var` in the body.
    fn loop_bindings(&self, names: &[Name], body: &Stmt) -> R {
        for (i, n) in names.iter().enumerate() {
            if &**n == "let" {
                return self.err("let is disallowed as a lexically bound name");
            }
            if names[..i].contains(n) {
                return self.redeclared(n);
            }
        }
        let mut vars = Vec::new();
        var_names(body, &mut vars);
        match names.iter().find(|n| vars.contains(n)) {
            Some(n) => self.redeclared(n),
            None => Ok(()),
        }
    }

    fn stmt(&mut self, s: &Stmt) -> R {
        if !crate::stack::ok() {
            return self.err(crate::stack::MESSAGE);
        }
        match s {
            Stmt::Expr(e, line) | Stmt::Throw(e, line) => {
                self.line = *line;
                self.expr(e)
            }
            Stmt::Var(_, decls, line) => {
                self.line = *line;
                for d in decls {
                    self.pattern(&d.target, false)?;
                    if let Some(e) = &d.init {
                        self.expr(e)?;
                    }
                }
                Ok(())
            }
            Stmt::Function(f) => self.function(f),
            Stmt::Class(c) => self.class(c),
            Stmt::Return(e, line) => {
                self.line = *line;
                match e {
                    Some(e) => self.expr(e),
                    None => Ok(()),
                }
            }
            Stmt::If(test, a, b) => {
                self.expr(test)?;
                self.stmt(a)?;
                match b {
                    Some(b) => self.stmt(b),
                    None => Ok(()),
                }
            }
            Stmt::Block(b) => self.block(b),
            Stmt::For {
                init,
                test,
                update,
                body,
                ..
            } => {
                match init {
                    Some(ForInit::Var(kind, decls)) => {
                        let mut names = Vec::new();
                        for d in decls {
                            bound_names(&d.target, &mut names);
                            self.pattern(&d.target, false)?;
                            if let Some(e) = &d.init {
                                self.expr(e)?;
                            }
                        }
                        if *kind != VarKind::Var {
                            self.loop_bindings(&names, body)?;
                        }
                    }
                    Some(ForInit::Expr(e)) => self.expr(e)?,
                    None => {}
                }
                for e in [test, update].into_iter().flatten() {
                    self.expr(e)?;
                }
                self.stmt(body)
            }
            Stmt::ForIn {
                left, right, body, ..
            }
            | Stmt::ForOf {
                left, right, body, ..
            } => {
                match left {
                    ForLeft::Decl(kind, p) => {
                        self.pattern(p, false)?;
                        if *kind != VarKind::Var {
                            let mut names = Vec::new();
                            bound_names(p, &mut names);
                            self.loop_bindings(&names, body)?;
                        }
                    }
                    ForLeft::Target(p) => self.pattern(p, true)?,
                }
                self.expr(right)?;
                self.stmt(body)
            }
            Stmt::While(test, body) | Stmt::DoWhile(body, test) => {
                self.expr(test)?;
                self.stmt(body)
            }
            Stmt::Break(..) | Stmt::Continue(..) | Stmt::Empty | Stmt::Debugger => Ok(()),
            Stmt::Try {
                block,
                param,
                handler,
                finalizer,
                ..
            } => {
                self.block(block)?;
                if let Some(h) = handler {
                    if let Some(p) = param {
                        self.pattern(p, false)?;
                        let mut names = Vec::new();
                        bound_names(p, &mut names);
                        for (i, n) in names.iter().enumerate() {
                            if names[..i].contains(n) {
                                return self.redeclared(n);
                            }
                        }
                        let lex = self.lexical_decls(&h.body, true)?;
                        if let Some(d) = lex.iter().find(|d| names.contains(&d.name)) {
                            return self.redeclared(&d.name);
                        }
                    }
                    self.block(h)?;
                }
                match finalizer {
                    Some(f) => self.block(f),
                    None => Ok(()),
                }
            }
            Stmt::Switch { disc, cases, .. } => {
                self.expr(disc)?;
                let all: Vec<&Stmt> = cases.iter().flat_map(|c| c.body.iter()).collect();
                self.block_scope(&all)?;
                for c in cases {
                    if let Some(t) = &c.test {
                        self.expr(t)?;
                    }
                    self.stmts(&c.body)?;
                }
                Ok(())
            }
            Stmt::With { obj, body, .. } => {
                self.expr(obj)?;
                self.stmt(body)
            }
            Stmt::Labeled(name, body) => {
                if self.labels.contains(name) {
                    return self.err(format!("Label '{name}' has already been declared"));
                }
                self.labels.push(name.clone());
                let r = self.stmt(body);
                self.labels.pop();
                r
            }
            Stmt::Field(key, init, line) => {
                self.line = *line;
                self.prop_name(key)?;
                match init {
                    Some(e) => self.expr(e),
                    None => Ok(()),
                }
            }
        }
    }

    // -------------------------------------------------------- functions

    fn function(&mut self, f: &Function) -> R {
        self.line = f.line;
        let mut names = Vec::new();
        for p in &f.params {
            bound_names(&p.target, &mut names);
        }
        if let Some(r) = &f.rest {
            bound_names(r, &mut names);
        }
        let simple = f.simple_params();
        if !simple && has_use_strict(&f.body) {
            return self
                .err("Illegal 'use strict' directive in function with non-simple parameter list");
        }
        let is_method = matches!(
            f.kind,
            FnKind::Method
                | FnKind::Getter
                | FnKind::Setter
                | FnKind::ClassCtor
                | FnKind::DerivedCtor
        );
        if f.strict || !simple || f.is_arrow() || is_method {
            for (i, n) in names.iter().enumerate() {
                if names[..i].contains(n) {
                    return self.err(format!(
                        "Duplicate parameter name '{n}' not allowed in this context"
                    ));
                }
            }
        }
        if f.strict {
            if let Some(n) = names
                .iter()
                .find(|n| matches!(&***n, "eval" | "arguments") || STRICT_RESERVED.contains(&&***n))
            {
                return self.err(format!(
                    "Unexpected eval or arguments in strict mode: '{n}'"
                ));
            }
        }
        // arrow parameters are parsed in the enclosing context
        if f.is_arrow()
            && f.params.iter().any(|p| {
                pattern_contains(&p.target, true, true)
                    || (p.default.as_ref()).is_some_and(|d| contains_yield_await(d, true, true))
            })
        {
            return self.err("Yield and await expressions are not allowed in arrow parameters");
        }
        // a "use strict" body also constrains the function's own name
        if f.strict && f.kind == FnKind::Normal {
            if let Some(n) = f.name.as_ref().filter(|n| {
                matches!(&***n, "eval" | "arguments") || STRICT_RESERVED.contains(&&***n)
            }) {
                return self.err(format!(
                    "Unexpected '{n}' as a function name in strict mode"
                ));
            }
        }
        if f.is_gen || f.is_async {
            for d in f.params.iter().filter_map(|p| p.default.as_ref()) {
                if contains_yield_await(d, f.is_gen, f.is_async) {
                    return self.err(if f.is_gen {
                        "Yield expression not allowed in formal parameter"
                    } else {
                        "Illegal await-expression in formal parameters of async function"
                    });
                }
            }
        }
        // the body is checked in the function's own mode and context
        match f.kind {
            FnKind::Getter if !f.params.is_empty() || f.rest.is_some() => {
                return self.err("Getter must not have any formal parameters");
            }
            FnKind::Setter if f.params.len() != 1 || f.rest.is_some() => {
                return self.err("Setter must have exactly one formal parameter");
            }
            _ => {}
        }
        let saved = (
            self.strict,
            self.in_field_init,
            std::mem::take(&mut self.labels),
            self.home,
        );
        self.strict = f.strict;
        self.home = match f.kind {
            FnKind::Arrow => self.home,
            FnKind::Normal => Home {
                super_prop: false,
                super_call: false,
                new_target: true,
            },
            FnKind::DerivedCtor => Home {
                super_prop: true,
                super_call: true,
                new_target: true,
            },
            _ => Home {
                super_prop: true,
                super_call: false,
                new_target: true,
            },
        };
        self.in_field_init = match f.kind {
            FnKind::Arrow => self.in_field_init,
            FnKind::FieldInit => true,
            _ => false,
        };
        let mut r = Ok(());
        for p in &f.params {
            r = r.and_then(|_| self.pattern(&p.target, false));
            if let Some(d) = &p.default {
                r = r.and_then(|_| self.expr(d));
            }
        }
        if let Some(rest) = &f.rest {
            r = r.and_then(|_| self.pattern(rest, false));
        }
        // a synthesized field initializer is a list of fields, not a body
        let check_top = f.kind != FnKind::FieldInit;
        r = r.and_then(|_| self.body(&f.body, &names, check_top));
        if let Some(fields) = &f.fields {
            r = r.and_then(|_| self.function(fields));
        }
        (self.strict, self.in_field_init, self.labels, self.home) = saved;
        r
    }

    fn class(&mut self, c: &Class) -> R {
        // the heritage is outside the class's private names
        if let Some(e) = &c.extends {
            let saved = self.strict;
            self.strict = true;
            let r = self.expr(e);
            self.strict = saved;
            r?;
        }
        self.duplicate_privates(c)?;
        self.privates.push(c.privates.iter().cloned().collect());
        let saved = self.strict;
        self.strict = true;
        let r = self.class_body(c);
        self.strict = saved;
        self.privates.pop();
        r
    }

    fn class_body(&mut self, c: &Class) -> R {
        for k in &c.field_keys {
            self.expr(&k.expr)?;
        }
        for m in &c.members {
            self.prop_name(&m.key)?;
            self.function(&m.func)?;
        }
        self.function(&c.ctor)?;
        for (f, is_static) in c
            .ctor
            .fields
            .as_deref()
            .into_iter()
            .map(|f| (f, false))
            .chain(c.static_init.iter().map(|f| (&**f, true)))
        {
            for s in &f.body {
                let Stmt::Field(key, _, line) = s else {
                    continue;
                };
                let name = match key {
                    PropName::Ident(n) => n.to_string(),
                    PropName::Str(s) => String::from_utf16_lossy(s),
                    _ => continue,
                };
                if name == "constructor" || (is_static && name == "prototype") {
                    return Err(fail(
                        format!("Classes may not have a field named '{name}'"),
                        *line,
                    ));
                }
            }
        }
        for f in &c.static_init {
            self.function(f)?;
        }
        Ok(())
    }

    /// A private name may be declared once; a getter and a setter of the
    /// same kind (both static or both not) share one.
    fn duplicate_privates(&self, c: &Class) -> R {
        // name -> (has getter, has setter, has other, static)
        let mut seen: Vec<(Name, bool, bool, bool, bool)> = Vec::new();
        let mut add = |name: &Name, getter: bool, setter: bool, is_static: bool| -> bool {
            match seen.iter_mut().find(|e| e.0 == *name) {
                None => {
                    seen.push((name.clone(), getter, setter, !getter && !setter, is_static));
                    true
                }
                Some(e) => {
                    let pairs = e.4 == is_static
                        && !e.3
                        && ((getter && !e.1 && e.2) || (setter && !e.2 && e.1));
                    e.1 |= getter;
                    e.2 |= setter;
                    pairs
                }
            }
        };
        for m in &c.members {
            if let PropName::Private(n) = &m.key {
                let ok = add(
                    n,
                    m.kind == MemberKind::Getter,
                    m.kind == MemberKind::Setter,
                    m.is_static,
                );
                if !ok {
                    return self.redeclared(&format!("#{n}"));
                }
            }
        }
        for (f, is_static) in c
            .ctor
            .fields
            .as_deref()
            .into_iter()
            .map(|f| (f, false))
            .chain(c.static_init.iter().map(|f| (&**f, true)))
        {
            for s in &f.body {
                if let Stmt::Field(PropName::Private(n), _, line) = s {
                    if !add(n, false, false, is_static) {
                        return Err(fail(
                            format!("Identifier '#{n}' has already been declared"),
                            *line,
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    fn private(&self, name: &Name) -> R {
        if self.privates.iter().any(|set| set.contains(name)) {
            Ok(())
        } else {
            self.err(format!(
                "Private field '#{name}' must be declared in an enclosing class"
            ))
        }
    }

    fn prop_name(&mut self, key: &PropName) -> R {
        match key {
            PropName::Computed(e) => self.expr(e),
            _ => Ok(()),
        }
    }

    // ------------------------------------------------------ expressions

    /// A pattern; `assignment` when it assigns to existing bindings (in
    /// strict code those can't be `eval` or `arguments`).
    fn pattern(&mut self, p: &Pattern, assignment: bool) -> R {
        match p {
            Pattern::Ident(n, line) => {
                if assignment && self.strict && matches!(&**n, "eval" | "arguments") {
                    self.line = *line;
                    return self.err(format!(
                        "Unexpected eval or arguments in strict mode: '{n}'"
                    ));
                }
                Ok(())
            }
            Pattern::Member(e) => self.expr(e),
            Pattern::Object { props, rest } => {
                for pr in props {
                    self.prop_name(&pr.key)?;
                    self.pattern(&pr.target, assignment)?;
                    if let Some(d) = &pr.default {
                        self.expr(d)?;
                    }
                }
                match rest {
                    Some(r) => self.pattern(r, assignment),
                    None => Ok(()),
                }
            }
            Pattern::Array { elems, rest } => {
                for e in elems.iter().flatten() {
                    self.pattern(&e.target, assignment)?;
                    if let Some(d) = &e.default {
                        self.expr(d)?;
                    }
                }
                match rest {
                    Some(r) => self.pattern(r, assignment),
                    None => Ok(()),
                }
            }
        }
    }

    fn args(&mut self, args: &[ArrElem]) -> R {
        for a in args {
            self.expr(&a.expr)?;
        }
        Ok(())
    }

    fn member_prop(&mut self, p: &MemberProp) -> R {
        match p {
            MemberProp::Name(_) => Ok(()),
            MemberProp::Computed(e) => self.expr(e),
            MemberProp::Private(n) => self.private(n),
        }
    }

    fn expr(&mut self, e: &Expr) -> R {
        if !crate::stack::ok() {
            return self.err(crate::stack::MESSAGE);
        }
        match e {
            Expr::Num(_)
            | Expr::BigInt(_)
            | Expr::Str(_)
            | Expr::Regex(..)
            | Expr::This(_)
            | Expr::Null
            | Expr::Bool(_)
            | Expr::ImportMeta => Ok(()),
            Expr::NewTarget => {
                if !self.home.new_target {
                    return self.err("new.target expression is not allowed here");
                }
                Ok(())
            }
            Expr::Ident(n, line) => {
                if self.in_field_init && &**n == "arguments" {
                    self.line = *line;
                    return self.err("'arguments' is not allowed in class field initializer or static initialization block");
                }
                Ok(())
            }
            Expr::Template { exprs, .. } => exprs.iter().try_for_each(|x| self.expr(x)),
            Expr::Tagged { tag, exprs, .. } => {
                self.expr(tag)?;
                exprs.iter().try_for_each(|x| self.expr(x))
            }
            Expr::Array(items) => items.iter().flatten().try_for_each(|a| self.expr(&a.expr)),
            Expr::Object(props) => {
                let mut protos = 0;
                for p in props {
                    let named_proto = match &p.key {
                        PropName::Ident(n) => &**n == "__proto__",
                        PropName::Str(s) => String::from_utf16_lossy(s) == "__proto__",
                        _ => false,
                    };
                    if p.kind == PropKind::Init && named_proto {
                        protos += 1;
                        if protos > 1 {
                            return self.err(
                                "Duplicate __proto__ fields are not allowed in object literals",
                            );
                        }
                    }
                    self.prop_name(&p.key)?;
                    self.expr(&p.value)?;
                }
                Ok(())
            }
            Expr::Function(f) => self.function(f),
            Expr::Class(c) => self.class(c),
            Expr::Unary(_, x) | Expr::Await(x) | Expr::Paren(x) | Expr::OptChain(x) => self.expr(x),
            Expr::Update { target, .. } => {
                if let Expr::Ident(n, line) = &**target {
                    if self.strict && matches!(&**n, "eval" | "arguments") {
                        self.line = *line;
                        return self.err(format!(
                            "Unexpected eval or arguments in strict mode: '{n}'"
                        ));
                    }
                }
                self.expr(target)
            }
            Expr::Binary(_, a, b) | Expr::Logical(_, a, b) => {
                self.expr(a)?;
                self.expr(b)
            }
            Expr::Assign { target, value, .. } => {
                self.pattern(target, true)?;
                self.expr(value)
            }
            Expr::Cond(a, b, c) => {
                self.expr(a)?;
                self.expr(b)?;
                self.expr(c)
            }
            Expr::Call { callee, args, .. } | Expr::New { callee, args, .. } => {
                self.expr(callee)?;
                self.args(args)
            }
            Expr::Member { obj, prop, .. } => {
                self.expr(obj)?;
                self.member_prop(prop)
            }
            Expr::SuperMember(prop) => {
                if !self.home.super_prop {
                    return self.err("'super' keyword unexpected here");
                }
                self.member_prop(prop)
            }
            Expr::SuperCallForward(_) => Ok(()),
            Expr::SuperCall(args, line) => {
                if self.in_field_init || !self.home.super_call {
                    self.line = *line;
                    return self.err("'super' keyword unexpected here");
                }
                self.args(args)
            }
            Expr::Seq(items) => items.iter().try_for_each(|x| self.expr(x)),
            Expr::Yield { arg, .. } => match arg {
                Some(a) => self.expr(a),
                None => Ok(()),
            },
            Expr::Import(spec, opts) => {
                self.expr(spec)?;
                match opts {
                    Some(o) => self.expr(o),
                    None => Ok(()),
                }
            }
            Expr::PrivateIn(name, obj) => {
                self.private(name)?;
                self.expr(obj)
            }
            Expr::CoverInit(_, value, _) => self.expr(value),
        }
    }
}

/// Does `e` contain a `yield` or `await` expression that belongs to the
/// function whose parameters `e` is part of (not to a nested function)?
fn contains_yield_await(e: &Expr, want_yield: bool, want_await: bool) -> bool {
    let rec = |x: &Expr| contains_yield_await(x, want_yield, want_await);
    let pat = |p: &Pattern| pattern_contains(p, want_yield, want_await);
    match e {
        Expr::Yield { .. } if want_yield => true,
        Expr::Await(_) if want_await => true,
        Expr::Yield { arg, .. } => arg.as_deref().is_some_and(rec),
        Expr::Await(x) | Expr::Unary(_, x) | Expr::Paren(x) | Expr::OptChain(x) => rec(x),
        Expr::Update { target, .. } => rec(target),
        Expr::Template { exprs, .. } => exprs.iter().any(rec),
        Expr::Tagged { tag, exprs, .. } => rec(tag) || exprs.iter().any(rec),
        Expr::Array(items) => items.iter().flatten().any(|a| rec(&a.expr)),
        Expr::Object(props) => props.iter().any(|p| {
            matches!(&p.key, PropName::Computed(k) if rec(k))
                || (!matches!(p.value, Expr::Function(_)) && rec(&p.value))
        }),
        Expr::Binary(_, a, b) | Expr::Logical(_, a, b) => rec(a) || rec(b),
        Expr::Assign { target, value, .. } => pat(target) || rec(value),
        Expr::Cond(a, b, c) => rec(a) || rec(b) || rec(c),
        Expr::Call { callee, args, .. } | Expr::New { callee, args, .. } => {
            rec(callee) || args.iter().any(|a| rec(&a.expr))
        }
        Expr::Member { obj, prop, .. } => {
            rec(obj) || matches!(prop, MemberProp::Computed(k) if rec(k))
        }
        Expr::SuperMember(prop) => matches!(prop, MemberProp::Computed(k) if rec(k)),
        Expr::SuperCallForward(_) => false,
        Expr::SuperCall(args, _) => args.iter().any(|a| rec(&a.expr)),
        Expr::Seq(items) => items.iter().any(rec),
        Expr::Import(a, b) => rec(a) || b.as_deref().is_some_and(rec),
        Expr::PrivateIn(_, x) | Expr::CoverInit(_, x, _) => rec(x),
        // nested functions and classes have their own yield and await
        _ => false,
    }
}

fn pattern_contains(p: &Pattern, want_yield: bool, want_await: bool) -> bool {
    let rec = |x: &Expr| contains_yield_await(x, want_yield, want_await);
    let pat = |p: &Pattern| pattern_contains(p, want_yield, want_await);
    match p {
        Pattern::Ident(..) => false,
        Pattern::Member(e) => rec(e),
        Pattern::Object { props, rest } => {
            props.iter().any(|pr| {
                matches!(&pr.key, PropName::Computed(k) if rec(k))
                    || pat(&pr.target)
                    || pr.default.as_ref().is_some_and(rec)
            }) || rest.as_deref().is_some_and(pat)
        }
        Pattern::Array { elems, rest } => {
            elems
                .iter()
                .flatten()
                .any(|e| pat(&e.target) || e.default.as_ref().is_some_and(rec))
                || rest.as_deref().is_some_and(pat)
        }
    }
}

#[cfg(test)]
mod tests {
    fn rejected(src: &str) -> bool {
        crate::parser::parse(src).is_err()
    }

    #[test]
    fn redeclarations() {
        for bad in [
            "let a; let a;",
            "let a; var a;",
            "const a = 1; function a() {}",
            "class A {} let A;",
            "{ let a; let a; }",
            "{ let a; { var a; } }",
            "{ function f() {} let f; }",
            "{ async function f() {} function f() {} }",
            "'use strict'; { function f() {} function f() {} }",
            "switch (0) { case 1: let a; case 2: function a() {} }",
            "switch (0) { case 1: let a; default: { var a; } }",
            "for (let i;;) { var i; }",
            "for (const [a, a] of []) {}",
            "for (let let of []) {}",
            "try {} catch (e) { let e; }",
            "try {} catch ([a, a]) {}",
            "function f(a) { let a; }",
            "(a) => { const a = 1; };",
            "let let = 1;",
            "a: a: ;",
        ] {
            assert!(rejected(bad), "{bad}");
        }
        for good in [
            "var a; var a; function a() {}",
            "{ function f() {} function f() {} }",
            "{ let a; } { let a; }",
            "let a; { let a; var b; }",
            "for (let i;;) { let i; }",
            "switch (0) { case 1: { let a; } case 2: { let a; } }",
            "try {} catch (e) { var e; }",
            "function f(a) { var a; { let a; } }",
            "function f() { let arguments; }",
            "a: { b: ; } a: ;",
            "a: function f() { a: ; }",
        ] {
            assert!(!rejected(good), "{good}");
        }
    }

    #[test]
    fn functions() {
        for bad in [
            "function f(a, a) { 'use strict'; }",
            "'use strict'; function f(a, a) {}",
            "function f(a, [a]) {}",
            "function f(a, a = 1) {}",
            "(a, a) => 1;",
            "({ m(a, a) {} });",
            "class C { m(a, a) {} }",
            "function f(a = 1) { 'use strict'; }",
            "function f(...a) { 'use strict'; }",
            "function f({ a }) { 'use strict'; }",
            "function f(eval) { 'use strict'; }",
            "function f(yield) { 'use strict'; }",
            "function* g(a = yield) {}",
            "async function f(a = await 1) {}",
        ] {
            assert!(rejected(bad), "{bad}");
        }
        for good in [
            "function f(a, a) {}",
            "function f(a) { 'use strict'; }",
            "function f(a = 1) { 'not strict'; }",
            "function* g() { function h(a = function* () { yield; }) {} }",
            "function f(eval, arguments) {}",
        ] {
            assert!(!rejected(good), "{good}");
        }
    }

    #[test]
    fn classes_and_the_rest() {
        for bad in [
            "class C { x = arguments; }",
            "class C { x = () => arguments; }",
            "class C { static { arguments; } }",
            "class C extends D { x = super(); }",
            "class C { m() { this.#x; } }",
            "class C { m() { #x in this; } }",
            "class C { #x; #x; }",
            "class C { #x; get #x() {} }",
            "class C { get #x() {} get #x() {} }",
            "class C { static get #x() {} set #x(v) {} }",
            "class C { constructor = 1; }",
            "class C { 'constructor'; }",
            "class C { static prototype; }",
            "class C extends (class { m() { this.#x; } }) { #x; }",
            "'use strict'; eval = 1;",
            "'use strict'; arguments++;",
            "'use strict'; [eval] = [];",
            "'use strict'; ({ a: arguments } = {});",
            "({ __proto__: 1, __proto__: 2 });",
            "({ '__proto__': 1, __proto__: 2 });",
        ] {
            assert!(rejected(bad), "{bad}");
        }
        for good in [
            "class C { x = function () { return arguments; }; }",
            "class C { #x; m() { return this.#x; } static has(o) { return #x in o; } }",
            "class C { get #x() {} set #x(v) {} }",
            "class C { #x; m() { class D { n(o) { return o.#x; } } } }",
            "class C { static constructor() {} prototype = 1; }",
            "eval = 1; arguments = 2;",
            "({ __proto__: 1, ['__proto__']: 2, __proto__() {} });",
            "({ __proto__: a, __proto__: b } = {});",
            "var __proto__ = 1; ({ __proto__, __proto__: 2 });",
        ] {
            assert!(!rejected(good), "{good}");
        }
    }

    #[test]
    fn super_new_target_and_class_members() {
        for bad in [
            "function f() { super.x; }",
            "function f() { super(); }",
            "() => super.x;",
            "new.target;",
            "() => new.target;",
            "class C { m() { super(); } }",
            "class C { constructor() { super(); } }",
            "class C extends D { m() { super(); } }",
            "({ m() { super(); } });",
            "({ f: function () { super.x; } });",
            "class C { get a(x) {} }",
            "class C { set a(...x) {} }",
            "({ set a(x, y) {} });",
            "class C { constructor() {} constructor() {} }",
            "class C { get constructor() {} }",
            "class C { async constructor() {} }",
            "class C { *constructor() {} }",
            "class C { #constructor; }",
            "class C { static prototype() {} }",
            "class C { static { await; } }",
            "class C { static { var await; } }",
            "class C { static { (x = await) => 0; } }",
        ] {
            assert!(rejected(bad), "{bad}");
        }
        for good in [
            "class C extends D { constructor() { super(); super.x; () => super(); } }",
            "class C { m() { super.x; new.target; } static m() { super.x; } x = super.y; }",
            "({ m() { return () => super.x; }, get a() { return super.a; } });",
            "function f() { new.target; () => new.target; }",
            "class C { static constructor() {} static get constructor() {} prototype() {} }",
            "class C { static { function f() { var await; } } }",
            "class C { static { () => await; () => { var { await } = {}; }; } }",
            "var await; class C { x = await; }",
        ] {
            assert!(!rejected(good), "{good}");
        }
    }

    #[test]
    fn literals_and_operators() {
        for bad in [
            "'use strict'; 010;",
            "'use strict'; 08;",
            "'use strict'; '\\01';",
            "'use strict'; '\\8';",
            "function f() { '\\01'; 'use strict'; }",
            "1_;",
            "1__0;",
            "0_1;",
            "0x_1;",
            "1._0;",
            "1_.0;",
            "08_1;",
            "010n;",
            "-1 ** 2;",
            "typeof 1 ** 2;",
            "a ?? b || c;",
            "a || b ?? c;",
            "a && b ?? c;",
            "a ?? b && c;",
            "({ ...a, b } = {});",
            "({ ...a, } = {});",
            "({ ...{ a } } = {});",
            "new import('x');",
            "var { bre\\u0061k } = {};",
            "'use strict'; var { yield } = {};",
            "'use strict'; var { eval } = {};",
        ] {
            assert!(rejected(bad), "{bad}");
        }
        for good in [
            "010; 08; 08.5; '\\01\\8';",
            "'use strict'; '\\0'; 0; 0.5;",
            "1_000.5_5e1_0 + 0x1_F + 0b1_1 + 1_0n;",
            "(-1) ** 2; 2 ** -1; (a ?? b) || c; a ?? (b && c); a ?? b ?? c;",
            "({ b, ...a } = {}); ({ ...a.b } = {}); x = { ...a, };",
        ] {
            assert!(!rejected(good), "{good}");
        }
    }

    #[test]
    fn declarations_as_statement_bodies() {
        for bad in [
            "while (0) function f() {}",
            "for (;;) function f() {}",
            "do function f() {} while (0);",
            "if (1) function* g() {}",
            "if (1) async function f() {}",
            "if (1) class C {}",
            "if (1) let [a] = [];",
            "if (1) l: function f() {}",
            "while (0) a: b: function f() {}",
            "l: function* g() {}",
            "l: async function f() {}",
            "'use strict'; if (1) function f() {}",
            "'use strict'; l: function f() {}",
        ] {
            assert!(rejected(bad), "{bad}");
        }
        for good in [
            "if (1) function f() {} else function g() {}",
            "l: function f() {}",
            "while (0) { l: function f() {} }",
            "if (1) let\nx;",
            "var async; if (1) async\nfunction f() {}",
        ] {
            assert!(!rejected(good), "{good}");
        }
    }

    #[test]
    fn using_declarations() {
        for bad in [
            "using x = null;",
            "await using x = null;",
            "eval('x'); using x = null;",
            "{ using x; }",
            "{ using x = null, y; }",
            "{ using [] = null; }",
            "{ using {} = null; }",
            "{ using x = null, [] = null; }",
            "{ using let = null; }",
            "{ using x = null; var x; }",
            "{ using x = null; let x; }",
            "{ using x = null; function x() {} }",
            "for (using x in []) ;",
            "for (using x;;) ;",
            "for (using x = null, y;;) ;",
            "switch (0) { case 0: using x = null; }",
            "switch (0) { default: using x = null; }",
            "if (1) using x = null;",
            "l: using x = null;",
            "while (0) using x = null;",
            "function f() { await using x = null; }",
            "async function f() { for (await using x in []) ; }",
            "async function f() { switch (0) { case 0: await using x = null; } }",
            "async function f() { await using x; }",
            "'use strict'; { using f = null; var f; }",
            "class C { static { using await = null; } }",
            "async function f() { using await = null; }",
        ] {
            assert!(rejected(bad), "{bad}");
        }
        for good in [
            "{ using x = null; }",
            "{ using x = null, y = null; }",
            "function f() { using x = null; }",
            "(function* () { using x = null; })",
            "class C { static { using x = null; } }",
            "class C { static { (() => { using await = null; }); } }",
            "async function f() { { await using x = null; } }",
            "async function f() { for (await using of of []) ; }",
            "for (using x = null;;) break;",
            "for (using of = null;;) break;",
            "for (using x of []) ;",
            "var using, of; for (using of of [0]) ;",
            "var using; { using\nx = 1; }",
            "var using = [], x; { using[x] = null; }",
            "var using; using in {};",
            "var using; using instanceof Object;",
            "var await; await\nusing\nx;",
            "var using; { using\nlet = 1; }",
            "async function f() { for await (using x of []) ; }",
        ] {
            assert!(!rejected(good), "{good}");
        }
    }
}
