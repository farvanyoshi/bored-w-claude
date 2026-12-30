//! AST → bytecode.
//!
//! Pass 1 (`Resolver`) builds the scope tree, declares every binding
//! (hoisting `var`s and functions) and resolves references to find the
//! variables captured by inner functions. Captured variables live in heap
//! environments (`PushEnv`/`GetEnv`); the rest live in frame slots.
//! Top-level script bindings are globals, accessed by name.
//!
//! Pass 2 (`Gen`) emits code. A control stack tracks loops, labels, `try`
//! blocks, scopes with environments and iterators, so `break`, `continue`
//! and `return` emit the right cleanup: popping environments, closing
//! iterators and running `finally` blocks (which are inlined at each exit).

use std::rc::Rc;

use crate::ast::*;
use crate::bytecode::{Code, Op, TemplateSite};
use crate::value::{JsStr, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeclKind {
    Var,
    Let,
    Const,
    Function,
    Param,
    Class,
    Catch,
    /// A name bound by a destructuring catch parameter (B.3.4 doesn't
    /// apply: a block function of that name isn't hoisted past it).
    CatchPat,
    FnSelf,
    /// The hidden binding of a `with` scope: the object.
    WithObj,
    Arguments,
    Private,
    /// An import binding (immutable, read through the module record).
    Import,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Loc {
    Unassigned,
    Local(u32),
    Env(u16),
    Global,
    /// Import binding `i` of the module.
    Import(u32),
}

#[derive(Clone, Debug)]
struct Var {
    kind: DeclKind,
    captured: bool,
    loc: Loc,
    param_index: Option<u32>,
    import_index: Option<u32>,
    /// A `let`/`const`/`class` binding that starts in the temporal dead zone.
    tdz_able: bool,
    /// Resolver clock tick at which the declaration has run (`None`: not
    /// provably before any reference).
    init_seq: Option<u32>,
    /// Some reference may run before the declaration: the binding is
    /// filled with the uninitialised marker on scope entry and those
    /// references check for it.
    tdz: bool,
    /// Code generation: the declaration has been emitted already (every
    /// reference compiled from here on runs after it).
    inited: std::cell::Cell<bool>,
    /// Created only by Annex B.3.3 (a function declared in a block): at
    /// the top level of a script it is declared conditionally.
    annexb: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScopeKind {
    Script,
    Function,
    Block,
}

#[derive(Clone, Debug)]
struct Scope {
    kind: ScopeKind,
    parent: Option<usize>,
    func: usize,
    vars: Vec<Var>,
    names: crate::fxhash::FxHashMap<Name, usize>,
    needs_env: bool,
    env_size: u16,
    is_arrow: bool,
    /// Function scopes: number of locals.
    nlocals: u32,
    nparams: u32,
    /// A module body: every top-level binding lives in the environment so
    /// other modules can import it (live).
    is_module: bool,
    /// Resolver clock tick at which the scope is entered.
    entry_seq: u32,
    /// Function scopes: the tick at which the closure is created.
    create_seq: u32,
    /// The functions whose parameter expressions this scope was created
    /// in: those expressions don't see these functions' body declarations.
    param_ctx: Vec<usize>,
    /// `switch` bodies: control can jump past a declaration, so every
    /// reference to a lexical binding is checked.
    always_check: bool,
    /// A scope with an object environment: names looked up through it
    /// check the object (held by this hidden binding) first. The scope of
    /// a `with` statement, or a function whose sloppy direct `eval`s can
    /// add `var`s to it at run time (`%evalvars`).
    dyn_obj: Option<usize>,
    /// The top scope of sloppy direct eval code: its `var`s and functions
    /// belong to the caller's variable environment.
    eval_sloppy: bool,
    /// Function scopes: the kind of function.
    fn_kind: Option<FnKind>,
    /// Function scopes: `arguments` aliases the parameters.
    mapped: bool,
}

pub struct CompileError {
    pub msg: String,
    pub line: u32,
}

/// One shared ancestor scope node in a [`LazyFn`]'s outer scope chain.
#[derive(Debug)]
struct LazyScope {
    /// Distance in `parent` steps from this node to its enclosing function scope.
    func_hops: u32,
    scope: Scope,
    parent: Option<Rc<LazyScope>>,
}

impl LazyScope {
    fn flatten_rc(head: &Rc<LazyScope>) -> (Vec<Scope>, Vec<Rc<LazyScope>>) {
        let mut chain = Vec::new();
        let mut cur = Some(head.clone());
        while let Some(node) = cur {
            cur = node.parent.clone();
            chain.push(node);
        }
        chain.reverse();
        let mut scopes = Vec::with_capacity(chain.len());
        for (new_i, node) in chain.iter().enumerate() {
            let mut sc = node.scope.clone();
            sc.parent = (new_i > 0).then_some(new_i - 1);
            sc.func = new_i.saturating_sub(node.func_hops as usize);
            scopes.push(sc);
        }
        (scopes, chain)
    }
}

/// Deferred ordinary `function`, compiled on its first call from `source`.
#[derive(Debug)]
pub struct LazyFn {
    source: Rc<str>,
    start: usize,
    end: usize,
    line: u32,
    strict: bool,
    named_expr: bool,
    name_hint: Option<JsStr>,
    file: Rc<str>,
    outer: std::cell::RefCell<Option<Rc<LazyScope>>>,
    compiled: std::cell::OnceCell<Rc<Code>>,
}

impl LazyFn {
    pub fn realize(&self) -> R<Rc<Code>> {
        if let Some(c) = self.compiled.get() {
            return Ok(c.clone());
        }
        let _entry = crate::stack::Entry::new();
        let slice = self
            .source
            .get(self.start..self.end)
            .ok_or_else(|| CompileError {
                msg: "Invalid lazy function source span".into(),
                line: self.line,
            })?;
        let f = crate::parser::parse_lazy_function(slice, self.strict, self.named_expr, self.line)
            .map_err(|e| CompileError {
                msg: e.msg,
                line: e.line,
            })?;
        let outer = self.outer.borrow().clone().ok_or_else(|| CompileError {
            msg: "Missing lazy function outer scope".into(),
            line: self.line,
        })?;
        let (scopes, nodes) = LazyScope::flatten_rc(&outer);
        let frozen = scopes.len();
        // Pre-seed outer_cache so nested deferred functions reuse the exact
        // same Rc<LazyScope> chain instead of re-cloning outer bundle scopes.
        let mut seed = crate::fxhash::map();
        for (i, node) in nodes.into_iter().enumerate() {
            seed.insert(i, Some(node));
        }
        let mut r = Resolver {
            scopes,
            refs: Vec::new(),
            param_ctx: Vec::new(),
            seq: 0,
            strict_stack: vec![self.strict],
            too_deep: false,
            module: None,
            annexb: crate::fxhash::map(),
            has_with: false,
            evals: Vec::new(),
            frozen,
            eval_vars: Vec::new(),
            outer_cache: std::cell::RefCell::new(seed),
            ascii: std::cell::OnceCell::from(true),
        };
        r.function(&f, frozen - 1);
        if r.too_deep {
            return Err(CompileError {
                msg: crate::stack::MESSAGE.into(),
                line: self.line,
            });
        }
        r.finish();
        let hint = self.name_hint.as_ref().map(|s| s.to_rust());
        let mut code =
            compile_function(&r, &f, Rc::from(slice), self.file.clone(), hint.as_deref())?;
        if let Some(inner) = Rc::get_mut(&mut code) {
            inner.source = Some((self.source.clone(), self.start, self.end));
        }
        let _ = self.compiled.set(code.clone());
        // Release the outer scope chain once compiled.
        let _ = self.outer.borrow_mut().take();
        Ok(code)
    }
}

struct Resolver {
    scopes: Vec<Scope>,
    refs: Vec<(usize, Name, u32, Vec<usize>)>,
    /// Functions whose parameter expressions are being visited (outermost
    /// first), including the ones enclosing closures created there.
    param_ctx: Vec<usize>,
    /// Clock ordering references, declarations and closure creations in
    /// source order.
    seq: u32,
    strict_stack: Vec<bool>,
    /// The program nests deeper than the stack guard allows.
    too_deep: bool,
    /// Compiling module `id` (stamped on every `Code`).
    module: Option<u32>,
    /// Annex B.3.3: sloppy block functions that also assign a `var` of
    /// the same name when evaluated, and the scope holding that `var`.
    annexb: crate::fxhash::FxHashMap<*const Function, usize>,
    /// The program has a `with` statement or a sloppy direct `eval`
    /// (some scope has an object environment).
    has_with: bool,
    /// Scopes holding a direct `eval(...)` call, and whether it is strict.
    evals: Vec<(usize, bool)>,
    /// Compiling eval code: scopes `0..frozen` are the caller's (already
    /// resolved, with their slots).
    frozen: usize,
    /// Sloppy eval code: the `var` and function names it declares in the
    /// caller's variable environment.
    eval_vars: Vec<(Name, EvalVar)>,
    /// Shared outer scope snapshots keyed by scope index (`None` if ineligible).
    outer_cache: std::cell::RefCell<crate::fxhash::FxHashMap<usize, Option<Rc<LazyScope>>>>,
    /// Cached `source.is_ascii()` so compiling many functions doesn't re-scan the script.
    ascii: std::cell::OnceCell<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EvalVar {
    Var,
    Function,
    /// B.3.3: the `var` of a function declared in a block.
    AnnexB,
}

/// A direct `eval` call site: what code compiled for it can see.
#[derive(Debug)]
pub struct EvalSite {
    /// The caller's scope chain, outermost first.
    scopes: Vec<Scope>,
    /// Scopes whose body declarations are hidden (a call in parameter
    /// expressions).
    hidden: Vec<usize>,
    /// How to parse the code.
    pub opts: crate::parser::EvalOpts,
    module: Option<u32>,
    has_with: bool,
}

pub(crate) fn pattern_names(p: &Pattern, out: &mut Vec<Name>) {
    match p {
        Pattern::Ident(n, _) => out.push(n.clone()),
        Pattern::Member(_) => {}
        Pattern::Object { props, rest } => {
            for pp in props {
                pattern_names(&pp.target, out);
            }
            if let Some(r) = rest {
                pattern_names(r, out);
            }
        }
        Pattern::Array { elems, rest } => {
            for e in elems.iter().flatten() {
                pattern_names(&e.target, out);
            }
            if let Some(r) = rest {
                pattern_names(r, out);
            }
        }
    }
}

impl Resolver {
    fn new_scope(&mut self, kind: ScopeKind, parent: Option<usize>, is_arrow: bool) -> usize {
        let id = self.scopes.len();
        let func = match kind {
            ScopeKind::Script | ScopeKind::Function => id,
            ScopeKind::Block => self.scopes[parent.unwrap()].func,
        };
        self.scopes.push(Scope {
            kind,
            parent,
            func,
            vars: Vec::new(),
            names: crate::fxhash::map(),
            needs_env: false,
            env_size: 0,
            is_arrow,
            nlocals: 0,
            nparams: 0,
            is_module: false,
            entry_seq: self.seq,
            create_seq: 0,
            param_ctx: self.param_ctx.clone(),
            always_check: false,
            dyn_obj: None,
            eval_sloppy: false,
            fn_kind: None,
            mapped: false,
        });
        id
    }

    fn tick(&mut self) -> u32 {
        self.seq += 1;
        self.seq
    }

    /// Mark `names` of scope `s` as let/const/class bindings.
    fn declare_tdz(&mut self, s: usize, name: &Name, kind: DeclKind) {
        let i = self.declare(s, name, kind);
        self.scopes[s].vars[i].tdz_able = true;
    }

    /// The declaration of `name` in scope `s` has run (or is about to,
    /// with nothing in between that can observe the binding).
    fn mark_init(&mut self, s: usize, name: &Name) {
        let t = self.tick();
        if self.scopes[s].always_check {
            return;
        }
        if let Some(&i) = self.scopes[s].names.get(name) {
            let v = &mut self.scopes[s].vars[i];
            if v.tdz_able && v.init_seq.is_none() {
                v.init_seq = Some(t);
            }
        }
    }

    fn mark_init_pattern(&mut self, s: usize, p: &Pattern) {
        let mut names = Vec::new();
        pattern_names(p, &mut names);
        for n in names {
            self.mark_init(s, &n);
        }
    }

    fn declare(&mut self, s: usize, name: &Name, kind: DeclKind) -> usize {
        if let Some(&i) = self.scopes[s].names.get(name) {
            // redeclaration: functions win over vars
            let v = &mut self.scopes[s].vars[i];
            if kind == DeclKind::Function && v.kind == DeclKind::Var {
                v.kind = DeclKind::Function;
            }
            if matches!(kind, DeclKind::Var | DeclKind::Function) {
                v.annexb = false;
            }
            return i;
        }
        let sc = &mut self.scopes[s];
        sc.vars.push(Var {
            kind,
            captured: false,
            loc: Loc::Unassigned,
            param_index: None,
            import_index: None,
            tdz_able: false,
            init_seq: None,
            tdz: false,
            inited: std::cell::Cell::new(false),
            annexb: false,
        });
        sc.names.insert(name.clone(), sc.vars.len() - 1);
        sc.vars.len() - 1
    }

    fn reference(&mut self, s: usize, name: &Name) {
        let t = self.tick();
        self.refs.push((s, name.clone(), t, self.param_ctx.clone()));
    }

    fn strict(&self) -> bool {
        *self.strict_stack.last().unwrap_or(&false)
    }

    /// Declare the lexical (block-scoped) declarations of a statement list.
    fn declare_lexical(&mut self, s: usize, body: &[Stmt], func_level: bool) {
        for st in body {
            let st = unlabel(st);
            match st {
                Stmt::Var(k, decls, _) if *k != VarKind::Var => {
                    let kind = if k.is_const() {
                        DeclKind::Const
                    } else {
                        DeclKind::Let
                    };
                    for d in decls {
                        let mut names = Vec::new();
                        pattern_names(&d.target, &mut names);
                        for n in names {
                            self.declare_tdz(s, &n, kind);
                        }
                    }
                }
                Stmt::Class(c) => {
                    if let Some(n) = &c.name {
                        self.declare_tdz(s, n, DeclKind::Class);
                    }
                }
                Stmt::Function(f) => {
                    if let Some(n) = &f.name {
                        if func_level {
                            self.declare(s, n, DeclKind::Function);
                        } else if self.strict() {
                            self.declare(s, n, DeclKind::Let);
                        } else {
                            // sloppy-mode block function: a binding of the
                            // block, plus (B.3.3) a `var` of the function
                            // that is assigned when the declaration runs
                            self.declare(s, n, DeclKind::Function);
                            if !f.is_gen && !f.is_async {
                                self.annexb_hoist(s, f, n);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// B.3.3: the block function `f` (declared in block scope `s`) also
    /// gets a `var` binding in the enclosing function, unless replacing
    /// it with `var F` would be an early error (a lexical `F` in a
    /// block between, or in the function's body) or `F` is a parameter.
    fn annexb_hoist(&mut self, s: usize, f: &Rc<Function>, n: &Name) {
        if &**n == "arguments" {
            return;
        }
        let fs = self.scopes[s].func;
        let mut cur = self.scopes[s].parent;
        while let Some(c) = cur {
            if let Some(&vi) = self.scopes[c].names.get(n) {
                let k = self.scopes[c].vars[vi].kind;
                let conflict = match k {
                    DeclKind::Let
                    | DeclKind::Const
                    | DeclKind::Class
                    | DeclKind::CatchPat
                    | DeclKind::Param => true,
                    DeclKind::Function => c != fs,
                    _ => false,
                };
                if conflict {
                    return;
                }
            }
            if c == fs {
                break;
            }
            cur = self.scopes[c].parent;
        }
        if !self.scopes[fs].names.contains_key(n) {
            let i = self.declare(fs, n, DeclKind::Var);
            self.scopes[fs].vars[i].annexb = true;
        }
        self.annexb.insert(Rc::as_ptr(f), fs);
    }

    fn module(&mut self, m: &Module) {
        self.strict_stack.push(true);
        let g = self.new_scope(ScopeKind::Script, None, false);
        let f = &m.func;
        let fs = self.new_scope(ScopeKind::Function, Some(g), false);
        f.scope.set(fs as u32);
        self.scopes[fs].is_module = true;
        for (i, imp) in m.imports.iter().enumerate() {
            let vi = self.declare(fs, &imp.local, DeclKind::Import);
            self.scopes[fs].vars[vi].import_index = Some(i as u32);
        }
        if m.exports
            .iter()
            .any(|e| matches!(e, ExportEntry::Local { local, .. } if &**local == "*default*"))
        {
            self.declare_tdz(fs, &"*default*".into(), DeclKind::Let);
        }
        self.declare_lexical(fs, &f.body, true);
        for st in &f.body {
            self.stmt(st, fs);
        }
        // exported locals are read by other modules: keep them in the env
        for e in &m.exports {
            if let ExportEntry::Local { local, .. } = e {
                self.reference(fs, local);
                // other modules (and the namespace object) can read it
                // before the declaration has run
                if let Some(&i) = self.scopes[fs].names.get(local) {
                    let v = &mut self.scopes[fs].vars[i];
                    v.tdz = v.tdz_able;
                }
            }
        }
        self.strict_stack.pop();
    }

    fn program(&mut self, p: &Program) {
        self.strict_stack.push(p.strict);
        let s = self.new_scope(ScopeKind::Script, None, false);
        p.scope.set(s as u32);
        self.declare_lexical(s, &p.body, true);
        for st in &p.body {
            self.stmt(st, s);
        }
        self.strict_stack.pop();
    }

    fn block(&mut self, b: &Block, parent: usize) {
        let s = self.new_scope(ScopeKind::Block, Some(parent), false);
        b.scope.set(s as u32);
        self.declare_lexical(s, &b.body, false);
        for st in &b.body {
            self.stmt(st, s);
        }
    }

    fn var_decl(&mut self, kind: VarKind, decls: &[Declarator], s: usize) {
        for d in decls {
            if kind == VarKind::Var {
                let mut names = Vec::new();
                pattern_names(&d.target, &mut names);
                let fs = self.scopes[s].func;
                for n in names {
                    self.declare(fs, &n, DeclKind::Var);
                }
            }
            self.pattern(&d.target, s, false);
            if let Some(i) = &d.init {
                self.expr(i, s);
            }
            if kind != VarKind::Var {
                self.mark_init_pattern(s, &d.target);
            }
        }
    }

    /// Visit expressions inside a pattern; `assign` records assignment targets.
    fn pattern(&mut self, p: &Pattern, s: usize, assign: bool) {
        if !crate::stack::ok() {
            self.too_deep = true;
            return;
        }
        match p {
            Pattern::Ident(n, _) => {
                if assign {
                    self.reference(s, n);
                }
            }
            Pattern::Member(e) => self.expr(e, s),
            Pattern::Object { props, rest } => {
                for pp in props {
                    if let PropName::Computed(e) = &pp.key {
                        self.expr(e, s);
                    }
                    self.pattern(&pp.target, s, assign);
                    if let Some(d) = &pp.default {
                        self.expr(d, s);
                    }
                }
                if let Some(r) = rest {
                    self.pattern(r, s, assign);
                }
            }
            Pattern::Array { elems, rest } => {
                for e in elems.iter().flatten() {
                    self.pattern(&e.target, s, assign);
                    if let Some(d) = &e.default {
                        self.expr(d, s);
                    }
                }
                if let Some(r) = rest {
                    self.pattern(r, s, assign);
                }
            }
        }
    }

    fn stmt(&mut self, st: &Stmt, s: usize) {
        if !crate::stack::ok() {
            self.too_deep = true;
            return;
        }
        match st {
            Stmt::Expr(e, _) | Stmt::Throw(e, _) => self.expr(e, s),
            Stmt::Var(k, decls, _) => self.var_decl(*k, decls, s),
            Stmt::Function(f) => {
                // hoisted: created when the enclosing scope is entered
                let at = self.scopes[s].entry_seq;
                self.function_at(f, s, Some(at));
            }
            Stmt::Class(c) => {
                self.class(c, s);
                if let Some(n) = &c.name {
                    self.mark_init(s, n);
                }
            }
            Stmt::Return(e, _) => {
                if let Some(e) = e {
                    self.expr(e, s);
                }
            }
            Stmt::If(t, a, b) => {
                self.expr(t, s);
                self.stmt(a, s);
                if let Some(b) = b {
                    self.stmt(b, s);
                }
            }
            Stmt::Block(b) => self.block(b, s),
            Stmt::For {
                init,
                test,
                update,
                body,
                scope,
            } => {
                let ls = self.new_scope(ScopeKind::Block, Some(s), false);
                scope.set(ls as u32);
                match init {
                    Some(ForInit::Var(k, decls)) => {
                        if *k != VarKind::Var {
                            let kind = if k.is_const() {
                                DeclKind::Const
                            } else {
                                DeclKind::Let
                            };
                            for d in decls {
                                let mut names = Vec::new();
                                pattern_names(&d.target, &mut names);
                                for n in names {
                                    self.declare_tdz(ls, &n, kind);
                                }
                            }
                        }
                        self.var_decl(*k, decls, ls);
                    }
                    Some(ForInit::Expr(e)) => self.expr(e, ls),
                    None => {}
                }
                if let Some(t) = test {
                    self.expr(t, ls);
                }
                if let Some(u) = update {
                    self.expr(u, ls);
                }
                self.stmt(body, ls);
            }
            Stmt::ForIn {
                left,
                right,
                body,
                scope,
                head_scope,
            }
            | Stmt::ForOf {
                left,
                right,
                body,
                scope,
                head_scope,
                ..
            } => {
                // `right` sees the loop's lexical names, uninitialised
                match left {
                    ForLeft::Decl(k, p) if *k != VarKind::Var => {
                        let hs = self.new_scope(ScopeKind::Block, Some(s), false);
                        head_scope.set(hs as u32);
                        let mut names = Vec::new();
                        pattern_names(p, &mut names);
                        let kind = if k.is_const() {
                            DeclKind::Const
                        } else {
                            DeclKind::Let
                        };
                        for n in names {
                            self.declare_tdz(hs, &n, kind);
                        }
                        self.expr(right, hs);
                    }
                    _ => self.expr(right, s),
                }
                let ls = self.new_scope(ScopeKind::Block, Some(s), false);
                scope.set(ls as u32);
                match left {
                    ForLeft::Decl(k, p) => {
                        let mut names = Vec::new();
                        pattern_names(p, &mut names);
                        for n in names {
                            match k {
                                VarKind::Var => {
                                    let fs = self.scopes[s].func;
                                    self.declare(fs, &n, DeclKind::Var);
                                }
                                VarKind::Let => {
                                    self.declare_tdz(ls, &n, DeclKind::Let);
                                }
                                VarKind::Const | VarKind::Using | VarKind::AwaitUsing => {
                                    self.declare_tdz(ls, &n, DeclKind::Const);
                                }
                            }
                        }
                        self.pattern(p, ls, false);
                        if *k != VarKind::Var {
                            self.mark_init_pattern(ls, p);
                        }
                    }
                    ForLeft::Target(p) => self.pattern(p, ls, true),
                }
                self.stmt(body, ls);
            }
            Stmt::While(t, b) | Stmt::DoWhile(b, t) => {
                self.expr(t, s);
                self.stmt(b, s);
            }
            Stmt::Try {
                block,
                param,
                handler,
                finalizer,
                catch_scope,
            } => {
                self.block(block, s);
                if let Some(h) = handler {
                    let cs = self.new_scope(ScopeKind::Block, Some(s), false);
                    catch_scope.set(cs as u32);
                    if let Some(p) = param {
                        let mut names = Vec::new();
                        pattern_names(p, &mut names);
                        let simple = matches!(p, Pattern::Ident(..));
                        for n in names {
                            let k = if simple {
                                DeclKind::Catch
                            } else {
                                DeclKind::CatchPat
                            };
                            self.declare(cs, &n, k);
                        }
                        self.pattern(p, cs, false);
                    }
                    self.block(h, cs);
                }
                if let Some(f) = finalizer {
                    self.block(f, s);
                }
            }
            Stmt::Switch { disc, cases, scope } => {
                self.expr(disc, s);
                let ss = self.new_scope(ScopeKind::Block, Some(s), false);
                scope.set(ss as u32);
                self.scopes[ss].always_check = true;
                for c in cases {
                    self.declare_lexical(ss, &c.body, false);
                }
                for c in cases {
                    if let Some(t) = &c.test {
                        self.expr(t, ss);
                    }
                    for st in &c.body {
                        self.stmt(st, ss);
                    }
                }
            }
            Stmt::Labeled(_, b) => self.stmt(b, s),
            Stmt::With { obj, body, scope } => {
                self.expr(obj, s);
                let ws = self.new_scope(ScopeKind::Block, Some(s), false);
                scope.set(ws as u32);
                self.has_with = true;
                let vi = self.declare(ws, &"%with".into(), DeclKind::WithObj);
                self.scopes[ws].dyn_obj = Some(vi);
                self.stmt(body, ws);
            }
            Stmt::Field(k, v, _) => {
                if let PropName::Computed(e) = k {
                    self.expr(e, s);
                }
                if let PropName::Private(n) = k {
                    self.reference(s, &format!("#{n}").into());
                }
                if let Some(v) = v {
                    self.expr(v, s);
                }
            }
            Stmt::Break(..) | Stmt::Continue(..) | Stmt::Empty | Stmt::Debugger => {}
        }
    }

    fn function(&mut self, f: &Function, parent: usize) {
        self.function_at(f, parent, None);
    }

    /// Visit a function. `created`: the clock tick at which its closure
    /// comes into being (default: now).
    fn function_at(&mut self, f: &Function, parent: usize, created: Option<u32>) {
        let created = created.unwrap_or_else(|| self.tick());
        self.strict_stack.push(f.strict);
        let fs = self.new_scope(ScopeKind::Function, Some(parent), f.is_arrow());
        self.scopes[fs].mapped = !f.strict && !f.is_arrow() && f.simple_params();
        self.scopes[fs].create_seq = created;
        self.scopes[fs].fn_kind = Some(f.kind);
        f.scope.set(fs as u32);
        self.scopes[fs].nparams = f.params.len() as u32;
        // With a default value or pattern in the list, the parameters from
        // the first such one on are bound one by one and can be read in
        // their dead zone (`function f(a = b, b) {}`); they need slots of
        // their own. The simple ones before it are bound at entry.
        let first_complex = f
            .params
            .iter()
            .position(|p| p.default.is_some() || !matches!(p.target, Pattern::Ident(..)));
        for (i, p) in f.params.iter().enumerate() {
            let mut names = Vec::new();
            pattern_names(&p.target, &mut names);
            let simple = p.default.is_none() && matches!(p.target, Pattern::Ident(..));
            let in_place = simple && first_complex.is_none_or(|c| i < c);
            let dead_zone = first_complex.is_some_and(|c| i >= c);
            for n in names {
                let vi = self.declare(fs, &n, DeclKind::Param);
                if in_place {
                    self.scopes[fs].vars[vi].param_index = Some(i as u32);
                }
                if dead_zone {
                    self.scopes[fs].vars[vi].tdz_able = true;
                }
            }
        }
        if let Some(r) = &f.rest {
            let mut names = Vec::new();
            pattern_names(r, &mut names);
            for n in names {
                let vi = self.declare(fs, &n, DeclKind::Param);
                self.scopes[fs].vars[vi].tdz_able = first_complex.is_some();
            }
        }
        self.declare_lexical(fs, &f.body, true);
        // parameter expressions (they don't see the body's declarations)
        self.param_ctx.push(fs);
        for p in &f.params {
            self.pattern(&p.target, fs, false);
            if let Some(d) = &p.default {
                self.expr(d, fs);
            }
            self.mark_init_pattern(fs, &p.target);
        }
        if let Some(r) = &f.rest {
            self.pattern(r, fs, false);
            self.mark_init_pattern(fs, r);
        }
        self.param_ctx.pop();
        // functions declared in the body are created after the parameters
        self.scopes[fs].entry_seq = self.tick();
        for st in &f.body {
            self.stmt(st, fs);
        }
        // `var arguments` in the body starts as the arguments object
        if !f.is_arrow() {
            if let Some(&vi) = self.scopes[fs].names.get("arguments") {
                let v = &mut self.scopes[fs].vars[vi];
                if v.kind == DeclKind::Var {
                    v.kind = DeclKind::Arguments;
                }
            }
        }
        if f.named_expr {
            if let Some(n) = &f.name {
                if !self.scopes[fs].names.contains_key(n) {
                    self.declare(fs, n, DeclKind::FnSelf);
                }
            }
        }
        self.strict_stack.pop();
    }

    fn class(&mut self, c: &Class, parent: usize) {
        self.strict_stack.push(true);
        let cs = self.new_scope(ScopeKind::Block, Some(parent), false);
        c.scope.set(cs as u32);
        if let Some(n) = &c.name {
            self.declare_tdz(cs, n, DeclKind::Const);
        }
        for p in &c.privates {
            self.declare(cs, &format!("#{p}").into(), DeclKind::Private);
        }
        for k in &c.field_keys {
            self.declare(cs, &k.name, DeclKind::Const);
        }
        if let Some(e) = &c.extends {
            self.expr(e, cs);
        }
        for k in &c.field_keys {
            self.expr(&k.expr, cs);
        }
        for m in &c.members {
            if let PropName::Computed(e) = &m.key {
                self.expr(e, cs);
            }
            if let PropName::Private(n) = &m.key {
                self.reference(cs, &format!("#{n}").into());
            }
        }
        // The class binding is initialised once the heritage and the
        // computed keys are done; the class's own functions (which only
        // run after that) can use it unchecked.
        if let Some(n) = &c.name {
            self.mark_init(cs, n);
        }
        let after = self.tick();
        self.function_at(&c.ctor, cs, Some(after));
        // The field initializer's closure is created in the class scope (it
        // must not see the constructor's parameters or locals).
        if let Some(fi) = &c.ctor.fields {
            self.function_at(fi, cs, Some(after));
        }
        for m in &c.members {
            self.function_at(&m.func, cs, Some(after));
        }
        for si in &c.static_init {
            self.function_at(si, cs, Some(after));
        }
        self.strict_stack.pop();
    }

    fn member_prop(&mut self, p: &MemberProp, s: usize) {
        match p {
            MemberProp::Name(_) => {}
            MemberProp::Computed(e) => self.expr(e, s),
            MemberProp::Private(n) => self.reference(s, &format!("#{n}").into()),
        }
    }

    fn expr(&mut self, e: &Expr, s: usize) {
        if !crate::stack::ok() {
            self.too_deep = true;
            return;
        }
        match e {
            Expr::Num(_)
            | Expr::BigInt(_)
            | Expr::Str(_)
            | Expr::Regex(..)
            | Expr::This(_)
            | Expr::Null
            | Expr::Bool(_)
            | Expr::NewTarget
            | Expr::ImportMeta => {}
            Expr::Import(a, b) => {
                self.expr(a, s);
                if let Some(b) = b {
                    self.expr(b, s);
                }
            }
            Expr::Template { exprs, .. } => exprs.iter().for_each(|x| self.expr(x, s)),
            Expr::Tagged { tag, exprs, .. } => {
                self.expr(tag, s);
                exprs.iter().for_each(|x| self.expr(x, s));
            }
            Expr::Ident(n, _) => self.reference(s, n),
            Expr::Array(v) => v.iter().flatten().for_each(|x| self.expr(&x.expr, s)),
            Expr::Object(props) => {
                for p in props {
                    if let PropName::Computed(k) = &p.key {
                        self.expr(k, s);
                    }
                    self.expr(&p.value, s);
                }
            }
            Expr::Function(f) => self.function(f, s),
            Expr::Class(c) => self.class(c, s),
            Expr::Unary(_, x) | Expr::Await(x) | Expr::Paren(x) | Expr::OptChain(x) => {
                self.expr(x, s)
            }
            Expr::Update { target, .. } => self.expr(target, s),
            Expr::Binary(_, a, b) | Expr::Logical(_, a, b) => {
                self.expr(a, s);
                self.expr(b, s);
            }
            Expr::Assign { target, value, .. } => {
                self.pattern(target, s, true);
                self.expr(value, s);
            }
            Expr::Cond(a, b, c) => {
                self.expr(a, s);
                self.expr(b, s);
                self.expr(c, s);
            }
            Expr::Call {
                callee,
                optional: false,
                ..
            } if is_eval_callee(callee) => {
                let strict = self.strict();
                self.evals.push((s, strict));
                let Expr::Call { callee, args, .. } = e else {
                    unreachable!()
                };
                self.expr(callee, s);
                args.iter().for_each(|a| self.expr(&a.expr, s));
            }
            Expr::Call { callee, args, .. } | Expr::New { callee, args, .. } => {
                self.expr(callee, s);
                args.iter().for_each(|a| self.expr(&a.expr, s));
            }
            Expr::Member { obj, prop, .. } => {
                self.expr(obj, s);
                self.member_prop(prop, s);
            }
            Expr::SuperMember(p) => self.member_prop(p, s),
            Expr::SuperCallForward(_) => {}
            Expr::SuperCall(args, _) => args.iter().for_each(|a| self.expr(&a.expr, s)),
            Expr::Seq(v) => v.iter().for_each(|x| self.expr(x, s)),
            Expr::Yield { arg, .. } => {
                if let Some(a) = arg {
                    self.expr(a, s);
                }
            }
            Expr::PrivateIn(n, x) => {
                self.reference(s, &format!("#{n}").into());
                self.expr(x, s);
            }
            Expr::CoverInit(_, d, _) => self.expr(d, s),
        }
    }

    /// The scope that receives the `var`s of sloppy eval code run in
    /// scope `s`: the nearest function (not eval code) or the script.
    fn var_scope(&self, s: usize) -> usize {
        let mut c = s;
        loop {
            let sc = &self.scopes[c];
            if (sc.kind == ScopeKind::Function && !sc.eval_sloppy) || sc.kind == ScopeKind::Script {
                return c;
            }
            match sc.parent {
                Some(p) => c = p,
                None => return c,
            }
        }
    }

    /// Compiling eval code: the binding of `name` in the caller's variable
    /// scope `vs`, ignoring its body's declarations when the eval is in its
    /// parameter expressions.
    fn var_scope_binding(&self, vs: usize, name: &str) -> Option<usize> {
        let vi = *self.scopes[vs].names.get(name)?;
        let es = self.frozen;
        let hidden = self
            .scopes
            .get(es)
            .is_some_and(|e| e.param_ctx.contains(&vs));
        if hidden && !param_visible(self.scopes[vs].vars[vi].kind) {
            return None;
        }
        Some(vi)
    }

    /// Direct `eval` can reach every binding in scope where it is called:
    /// they all move to environments, `arguments` exists, dead zones are
    /// always checked, and a sloppy call gets an object environment in
    /// its variable scope for the `var`s it declares.
    fn prepare_evals(&mut self) {
        let evals = std::mem::take(&mut self.evals);
        for &(s, strict) in &evals {
            if !strict {
                let vs = self.var_scope(s);
                if vs >= self.frozen
                    && self.scopes[vs].kind == ScopeKind::Function
                    && self.scopes[vs].dyn_obj.is_none()
                {
                    let vi = self.declare(vs, &"%evalvars".into(), DeclKind::Var);
                    self.scopes[vs].dyn_obj = Some(vi);
                    self.has_with = true;
                }
            }
            // `arguments` of the nearest non-arrow function
            let mut c = Some(s);
            while let Some(i) = c {
                let sc = &self.scopes[i];
                if sc.kind == ScopeKind::Function && !sc.is_arrow {
                    if i >= self.frozen && !sc.is_module && !sc.names.contains_key("arguments") {
                        self.declare(i, &"arguments".into(), DeclKind::Arguments);
                    }
                    break;
                }
                c = sc.parent;
            }
            let mut c = Some(s);
            while let Some(i) = c {
                if i < self.frozen {
                    break;
                }
                for v in &mut self.scopes[i].vars {
                    v.captured = true;
                    v.tdz = v.tdz_able;
                }
                c = self.scopes[i].parent;
            }
        }
        self.evals = evals;
    }

    /// Resolve references, marking captured variables, then assign slots.
    fn finish(&mut self) {
        self.prepare_evals();
        let refs = std::mem::take(&mut self.refs);
        for (s, name, seq, ctx) in refs {
            let ref_func = self.scopes[s].func;
            let mut cur = Some(s);
            // creation tick of the outermost closure between the reference
            // and the declaration
            let mut closure: Option<u32> = None;
            while let Some(c) = cur {
                if let Some(di) = self.scopes[c].dyn_obj {
                    if self.scopes[c].func != ref_func && !name.starts_with(['#', '%']) {
                        self.scopes[c].vars[di].captured = true;
                    }
                }
                let hidden = ctx.contains(&c)
                    && self.scopes[c]
                        .names
                        .get(&name)
                        .is_some_and(|&vi| !param_visible(self.scopes[c].vars[vi].kind));
                if let Some(&vi) = self.scopes[c].names.get(&name).filter(|_| !hidden) {
                    if c >= self.frozen && self.scopes[c].func != ref_func {
                        self.scopes[c].vars[vi].captured = true;
                    }
                    let v = &mut self.scopes[c].vars[vi];
                    if c >= self.frozen && v.tdz_able {
                        let at = closure.unwrap_or(seq);
                        if !matches!(v.init_seq, Some(i) if i < at) {
                            v.tdz = true;
                        }
                    }
                    break;
                }
                if &*name == "arguments"
                    && c >= self.frozen
                    && self.scopes[c].kind == ScopeKind::Function
                    && !self.scopes[c].is_arrow
                    && !self.scopes[c].is_module
                {
                    // a body `let arguments` doesn't hide the object from
                    // parameter expressions: they get their own binding
                    let key = if hidden {
                        "%arguments".into()
                    } else {
                        name.clone()
                    };
                    let vi = self.declare(c, &key, DeclKind::Arguments);
                    if self.scopes[c].func != ref_func {
                        self.scopes[c].vars[vi].captured = true;
                    }
                    break;
                }
                if self.scopes[c].kind == ScopeKind::Function {
                    closure = Some(self.scopes[c].create_seq);
                }
                cur = self.scopes[c].parent;
            }
        }
        // slots
        for s in self.frozen..self.scopes.len() {
            let fs = self.scopes[s].func;
            let global = self.scopes[s].kind == ScopeKind::Script;
            if s == fs {
                let np = self.scopes[s].nparams;
                self.scopes[s].nlocals = self.scopes[s].nlocals.max(np);
            }
            let module = self.scopes[s].is_module;
            let mapped = self.scopes[s].mapped
                && self.scopes[s]
                    .names
                    .get("arguments")
                    .is_some_and(|&a| self.scopes[s].vars[a].kind == DeclKind::Arguments);
            for vi in 0..self.scopes[s].vars.len() {
                let loc = if global {
                    Loc::Global
                } else if let Some(i) = self.scopes[s].vars[vi].import_index {
                    Loc::Import(i)
                } else if self.scopes[s].vars[vi].captured
                    || module
                    || (mapped && self.scopes[s].vars[vi].param_index.is_some())
                {
                    let k = self.scopes[s].env_size;
                    self.scopes[s].env_size += 1;
                    self.scopes[s].needs_env = true;
                    Loc::Env(k)
                } else if let Some(pi) = self.scopes[s].vars[vi].param_index {
                    Loc::Local(pi)
                } else {
                    let l = self.scopes[fs].nlocals;
                    self.scopes[fs].nlocals += 1;
                    Loc::Local(l)
                };
                self.scopes[s].vars[vi].loc = loc;
            }
        }
    }
}

/// What a parameter expression can see of its own function's scope:
/// parameters, the function's name and `arguments`, not the body's
/// declarations.
fn param_visible(k: DeclKind) -> bool {
    matches!(k, DeclKind::Param | DeclKind::FnSelf | DeclKind::Arguments)
}

/// `eval` or `(eval)` as the callee of a call: a direct eval when it
/// evaluates to %eval%.
fn is_eval_callee(e: &Expr) -> bool {
    match e {
        Expr::Ident(n, _) => &**n == "eval",
        Expr::Paren(x) => is_eval_callee(x),
        _ => false,
    }
}

fn is_call_target(e: &Expr) -> bool {
    match e {
        Expr::Call { .. } => true,
        Expr::Paren(x) => is_call_target(x),
        _ => false,
    }
}

fn unlabel(s: &Stmt) -> &Stmt {
    match s {
        Stmt::Labeled(_, b) => unlabel(b),
        s => s,
    }
}

// ---------------------------------------------------------------- codegen

#[derive(Hash, PartialEq, Eq)]
enum ConstKey {
    Num(u64),
    Str(JsStr),
}

enum Ctl<'a> {
    Loop {
        labels: Vec<Name>,
        breaks: Vec<usize>,
        continues: Vec<usize>,
        for_of: bool,
        for_in: bool,
        is_await: bool,
    },
    Breakable {
        labels: Vec<Name>,
        breaks: Vec<usize>,
        switch: bool,
    },
    Try {
        finalizer: Option<&'a Block>,
    },
    /// A scope with `using` declarations: its resource list lives in the
    /// local `slot`.
    Using {
        slot: u32,
        is_async: bool,
    },
    Env,
}

struct Gen<'a> {
    r: &'a Resolver,
    ops: Vec<Op>,
    consts: Vec<Value>,
    const_map: crate::fxhash::FxHashMap<ConstKey, u32>,
    funcs: Vec<Rc<Code>>,
    templates: Vec<TemplateSite>,
    lines: Vec<(u32, u32)>,
    scope: usize,
    nlocals: u32,
    ctl: Vec<Ctl<'a>>,
    opt_end: Option<Vec<usize>>,
    strict: bool,
    source: Rc<str>,
    file: Rc<str>,
    line: u32,
    completion: Option<u32>,
    is_gen: bool,
    is_async: bool,
    /// Compiling the parameter expressions of this function.
    in_params: bool,
    errors: Vec<CompileError>,
    /// The direct `eval` call sites of this code.
    evals: Vec<Rc<EvalSite>>,
    /// Compiling direct eval code.
    is_eval: bool,
    /// Cached `self.source.is_ascii()` so `can_defer` is O(1).
    source_ascii: bool,
    /// Compile immediately-invoked function expressions eagerly.
    eager_fn: bool,
}

type R<T> = Result<T, CompileError>;

impl<'a> Gen<'a> {
    fn new(
        r: &'a Resolver,
        scope: usize,
        strict: bool,
        source: Rc<str>,
        file: Rc<str>,
        _kind: FnKind,
    ) -> Gen<'a> {
        let nlocals = r.scopes[scope].nlocals;
        let source_ascii = *r.ascii.get_or_init(|| source.is_ascii());
        Gen {
            r,
            ops: Vec::new(),
            consts: Vec::new(),
            const_map: crate::fxhash::map(),
            funcs: Vec::new(),
            templates: Vec::new(),
            lines: Vec::new(),
            scope,
            nlocals,
            ctl: Vec::new(),
            opt_end: None,
            strict,
            source,
            file,
            line: 0,
            completion: None,
            is_gen: false,
            is_async: false,
            in_params: false,
            errors: Vec::new(),
            evals: Vec::new(),
            is_eval: false,
            source_ascii,
            eager_fn: false,
        }
    }

    fn emit(&mut self, op: Op) -> usize {
        self.ops.push(op);
        self.ops.len() - 1
    }

    fn here(&self) -> u32 {
        self.ops.len() as u32
    }

    fn patch(&mut self, at: usize) {
        let t = self.here();
        self.patch_to(at, t);
    }

    fn patch_to(&mut self, at: usize, t: u32) {
        self.ops[at] = self.ops[at].with_target(t);
    }

    fn mark_line(&mut self, line: u32) {
        if line != 0 && line != self.line {
            self.line = line;
            self.lines.push((self.here(), line));
        }
    }

    fn konst(&mut self, v: Value) -> u32 {
        let key = match &v {
            Value::Num(n) => Some(ConstKey::Num(n.to_bits())),
            Value::Str(s) => Some(ConstKey::Str(s.clone())),
            _ => None,
        };
        if let Some(k) = key {
            if let Some(&i) = self.const_map.get(&k) {
                return i;
            }
            let i = self.consts.len() as u32;
            self.consts.push(v);
            self.const_map.insert(k, i);
            return i;
        }
        self.consts.push(v);
        self.consts.len() as u32 - 1
    }

    fn name_const(&mut self, n: &str) -> u32 {
        self.konst(Value::Str(crate::value::shared_name(n)))
    }

    fn str_const(&mut self, s: &Str16) -> u32 {
        self.konst(Value::Str(JsStr::from_rc(s.clone())))
    }

    fn num(&mut self, n: f64) {
        if n.fract() == 0.0 && n.abs() < 1e9 && !(n == 0.0 && n.is_sign_negative()) {
            self.emit(Op::Int(n as i32));
        } else {
            let c = self.konst(Value::Num(n));
            self.emit(Op::Const(c));
        }
    }

    fn temp(&mut self) -> u32 {
        let t = self.nlocals;
        self.nlocals += 1;
        t
    }

    /// Completion values (eval and script code only): the completion
    /// register holds the value of the last statement whose completion
    /// was not empty. Statements whose result is `UpdateEmpty(C,
    /// undefined)` (`if`, loops, `switch`, `try`, `catch`, `with`) set it
    /// to `undefined` on entry, which gives the same result: their own
    /// value, if any, overwrites it later, and a `break`/`continue` leaves
    /// whatever the register holds at that point.
    fn completion_reset(&mut self) {
        if let Some(c) = self.completion {
            self.emit(Op::Undef);
            self.emit(Op::SetLocal(c));
        }
    }

    /// A `finally` block: its normal completion keeps the value from
    /// before it; an abrupt one (`break`/`continue` out of it) carries the
    /// block's own value, or `undefined`.
    fn finally_block(&mut self, f: &'a Block) -> R<()> {
        let Some(c) = self.completion else {
            return self.block(f);
        };
        let saved = self.temp();
        self.emit(Op::GetLocal(c));
        self.emit(Op::SetLocal(saved));
        self.emit(Op::Undef);
        self.emit(Op::SetLocal(c));
        self.block(f)?;
        self.emit(Op::GetLocal(saved));
        self.emit(Op::SetLocal(c));
        Ok(())
    }

    fn err(&mut self, msg: &str) {
        self.errors.push(CompileError {
            msg: msg.into(),
            line: self.line,
        });
    }

    // -------------------------------------------------------- scopes & vars

    fn lookup(&self, name: &str) -> Option<(usize, &Var)> {
        let func = self.r.scopes[self.scope].func;
        let ctx = &self.r.scopes[func].param_ctx;
        let mut cur = Some(self.scope);
        while let Some(c) = cur {
            if let Some(&vi) = self.r.scopes[c].names.get(name) {
                let v = &self.r.scopes[c].vars[vi];
                let in_param_expr = (self.in_params && c == func) || ctx.contains(&c);
                if !(in_param_expr && !param_visible(v.kind)) {
                    return Some((c, v));
                }
                if name == "arguments" {
                    if let Some(&vi) = self.r.scopes[c].names.get("%arguments") {
                        return Some((c, &self.r.scopes[c].vars[vi]));
                    }
                }
            }
            cur = self.r.scopes[c].parent;
        }
        None
    }

    /// Number of environments between the current scope and `target`.
    fn env_depth(&self, target: usize) -> u16 {
        let mut d = 0;
        let mut cur = Some(self.scope);
        while let Some(c) = cur {
            if c == target {
                break;
            }
            if self.r.scopes[c].needs_env {
                d += 1;
            }
            cur = self.r.scopes[c].parent;
        }
        d
    }

    /// Where `name` lives, and whether a reference compiled now has to
    /// check for the dead zone.
    fn resolve(&self, name: &str) -> Option<(usize, Loc, DeclKind, bool)> {
        self.lookup(name)
            .map(|(s, v)| (s, v.loc, v.kind, v.tdz && !v.inited.get()))
    }

    /// The `with` scopes a reference to `name` compiled now looks through
    /// before it reaches its static binding (innermost first).
    fn with_scopes(&self, name: &str) -> Vec<usize> {
        if !self.r.has_with || name.starts_with(['#', '%']) {
            return Vec::new();
        }
        let stop = self.lookup(name).map(|(s, _)| s);
        let mut out = Vec::new();
        let mut cur = Some(self.scope);
        while let Some(c) = cur {
            if Some(c) == stop {
                break;
            }
            if self.r.scopes[c].dyn_obj.is_some() {
                out.push(c);
            }
            cur = self.r.scopes[c].parent;
        }
        out
    }

    /// Push the object of with scope `ws`.
    fn load_with_obj(&mut self, ws: usize) {
        let di = self.r.scopes[ws].dyn_obj.unwrap_or(0);
        match self.r.scopes[ws].vars[di].loc {
            Loc::Local(i) => self.emit(Op::GetLocal(i)),
            Loc::Env(k) => {
                let d = self.env_depth(ws);
                self.emit(Op::GetEnv(d, k))
            }
            _ => self.emit(Op::Undef),
        };
    }

    /// Resolve `name` through the with objects: pushes the one that has
    /// it, or undefined.
    fn with_resolve(&mut self, name: &str, ws: &[usize]) {
        let c = self.name_const(name);
        let mut found = Vec::new();
        for &w in ws {
            self.load_with_obj(w);
            found.push(self.emit(Op::WithBase(c, 0)));
        }
        self.emit(Op::Undef);
        for j in found {
            self.patch(j);
        }
    }

    /// Read `name`: from the with object `base` (a temp holding the result
    /// of `with_resolve`, or resolved right here), else statically.
    /// `call`: also pushes the `this` of a call.
    fn with_get(&mut self, name: &Name, ws: &[usize], base: Option<u32>, call: bool, safe: bool) {
        match base {
            Some(t) => {
                self.emit(Op::GetLocal(t));
            }
            None => {
                self.with_resolve(name, ws);
            }
        }
        let c = self.name_const(name);
        let j = self.emit(if call {
            Op::WithGetBaseThis(c, 0)
        } else {
            Op::WithGetBase(c, 0)
        });
        if safe && self.lookup(name).is_none() && &**name != "undefined" {
            self.emit(Op::GetGlobalOrUndef(c));
        } else {
            self.get_var_static(name);
        }
        if call {
            self.emit(Op::Undef);
        }
        self.patch(j);
    }

    /// Store the stack top into `name` through the with objects.
    fn with_store(&mut self, name: &Name, ws: &[usize], base: Option<u32>) {
        match base {
            Some(t) => {
                self.emit(Op::GetLocal(t));
            }
            None => self.with_resolve(name, ws),
        }
        self.emit(Op::Swap);
        let c = self.name_const(name);
        let j = self.emit(Op::WithPut(c, 0));
        self.store_var_static(name, false);
        self.patch(j);
    }

    /// For a read-modify-write of a name inside `with`: resolve it once
    /// into a temp.
    fn with_ref_temp(&mut self, name: &Name, ws: &[usize]) -> u32 {
        self.with_resolve(name, ws);
        let t = self.temp();
        self.emit(Op::SetLocal(t));
        t
    }

    fn get_var(&mut self, name: &Name) {
        let ws = self.with_scopes(name);
        if ws.is_empty() {
            self.get_var_static(name);
        } else {
            self.with_get(name, &ws, None, false, false);
        }
    }

    fn get_var_static(&mut self, name: &Name) {
        match self.resolve(name) {
            Some((_, Loc::Local(i), _, check)) => {
                if check {
                    let c = self.name_const(name);
                    self.emit(Op::GetLocalChk(i, c));
                } else {
                    self.emit(Op::GetLocal(i));
                }
            }
            Some((s, Loc::Env(k), _, check)) => {
                let d = self.env_depth(s);
                if check {
                    let c = self.name_const(name);
                    self.emit(Op::GetEnvChk(d, k, c));
                } else {
                    self.emit(Op::GetEnv(d, k));
                }
            }
            Some((_, Loc::Import(i), _, _)) => {
                self.emit(Op::GetImport(i));
            }
            _ => {
                if &**name == "undefined" {
                    self.emit(Op::Undef);
                } else {
                    let c = self.name_const(name);
                    self.emit(Op::GetGlobal(c));
                }
            }
        }
    }

    /// Store the stack top into `name` (consumes it). `init`: declaration.
    fn store_var(&mut self, name: &Name, init: bool) {
        if !init {
            let ws = self.with_scopes(name);
            if !ws.is_empty() {
                self.with_store(name, &ws, None);
                return;
            }
        }
        self.store_var_static(name, init);
    }

    fn store_var_static(&mut self, name: &Name, init: bool) {
        let found = self.resolve(name);
        match found {
            Some((_, _, DeclKind::Const | DeclKind::Import, check)) if !init => {
                self.emit(Op::Pop);
                if check {
                    // assigning to a const in its dead zone is a ReferenceError first
                    self.get_var(name);
                    self.emit(Op::Pop);
                }
                let c = self.name_const(name);
                self.emit(Op::ThrowConst(c));
            }
            Some((_, _, DeclKind::FnSelf, _)) if !init => {
                if self.strict {
                    self.emit(Op::Pop);
                    let c = self.name_const(name);
                    self.emit(Op::ThrowConst(c));
                } else {
                    self.emit(Op::Pop);
                }
            }
            Some((_, Loc::Local(i), _, check)) => {
                if check && !init {
                    let c = self.name_const(name);
                    self.emit(Op::SetLocalChk(i, c));
                } else {
                    self.emit(Op::SetLocal(i));
                }
                if init {
                    self.mark_inited(name);
                }
            }
            Some((s, Loc::Env(k), _, check)) => {
                let d = self.env_depth(s);
                if check && !init {
                    let c = self.name_const(name);
                    self.emit(Op::SetEnvChk(d, k, c));
                } else {
                    self.emit(Op::SetEnv(d, k));
                }
                if init {
                    self.mark_inited(name);
                }
            }
            Some((_, Loc::Global, DeclKind::Let | DeclKind::Const | DeclKind::Class, _))
                if init =>
            {
                let c = self.name_const(name);
                self.emit(Op::InitLex(c));
            }
            _ => {
                let c = self.name_const(name);
                self.emit(Op::SetGlobal(c));
            }
        }
    }

    /// The declaration of `name` has been emitted: later references (and
    /// closures compiled from here on) need no dead-zone check.
    fn mark_inited(&mut self, name: &str) {
        if let Some((s, v)) = self.lookup(name) {
            if !self.r.scopes[s].always_check {
                v.inited.set(true);
            }
        }
    }

    fn reset_inited(&mut self, s: usize) {
        for v in &self.r.scopes[s].vars {
            v.inited.set(false);
        }
    }

    /// A scope starts: its bindings are not yet initialised. Those that
    /// something may read early start out as the uninitialised marker.
    fn scope_bindings(&mut self, s: usize) {
        let r = self.r;
        for v in &r.scopes[s].vars {
            v.inited.set(false);
            if v.tdz {
                match v.loc {
                    Loc::Local(i) => {
                        self.emit(Op::TdzLocal(i));
                    }
                    Loc::Env(k) => {
                        self.emit(Op::TdzEnv(k));
                    }
                    _ => {}
                }
            }
        }
    }

    fn enter_scope(&mut self, s: usize) {
        self.scope = s;
        if self.r.scopes[s].needs_env {
            self.emit(Op::PushEnv(self.r.scopes[s].env_size));
            self.ctl.push(Ctl::Env);
        }
        self.scope_bindings(s);
    }

    fn exit_scope(&mut self, s: usize) {
        if self.r.scopes[s].needs_env {
            self.emit(Op::PopEnv);
            self.ctl.pop();
        }
        self.scope = self.r.scopes[s].parent.unwrap_or(s);
    }

    /// Initialize block-level function declarations at block entry.
    fn hoist_functions(&mut self, body: &'a [Stmt]) -> R<()> {
        for st in body {
            if let Stmt::Function(f) = unlabel(st) {
                if let Some(n) = &f.name {
                    let idx = self.compile_fn(f, None)?;
                    self.emit(Op::Closure(idx));
                    self.store_var(n, true);
                }
            }
        }
        Ok(())
    }

    fn annexb_assign(&mut self, f: &Function, vs: usize) {
        let n = f.name.as_ref().unwrap();
        if self.r.scopes[vs].eval_sloppy {
            if self.r.eval_vars.iter().any(|(m, _)| m == n) {
                self.get_var(n);
                self.eval_var_store(n, EvalVar::AnnexB);
            }
            return;
        }
        let Some(&vi) = self.r.scopes[vs].names.get(n) else {
            return;
        };
        self.get_var(n);
        match self.r.scopes[vs].vars[vi].loc {
            Loc::Local(i) => {
                self.emit(Op::SetLocal(i));
            }
            Loc::Env(k) => {
                let d = self.env_depth(vs);
                self.emit(Op::SetEnv(d, k));
            }
            _ => {
                let c = self.name_const(n);
                self.emit(Op::SetVarAnnexB(c));
            }
        }
    }

    fn outer_for(&mut self, parent: usize) -> Option<Rc<LazyScope>> {
        let mut cache = self.r.outer_cache.borrow_mut();
        if let Some(cached) = cache.get(&parent) {
            return cached.clone();
        }
        let mut missing = Vec::new();
        let mut cur = Some(parent);
        let mut base = None;
        let mut ok = true;
        while let Some(id) = cur {
            if let Some(cached) = cache.get(&id) {
                match cached {
                    Some(node) => {
                        base = Some(node.clone());
                        break;
                    }
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            let sc = &self.r.scopes[id];
            if sc.dyn_obj.is_some()
                || sc.eval_sloppy
                || !sc.param_ctx.is_empty()
                || sc.vars.iter().any(|v| v.kind == DeclKind::Private)
            {
                ok = false;
                cache.insert(id, None);
                break;
            }
            missing.push(id);
            cur = sc.parent;
        }
        if !ok {
            for id in missing {
                cache.insert(id, None);
            }
            return None;
        }
        let mut acc = base;
        for id in missing.into_iter().rev() {
            let mut sc = self.r.scopes[id].clone();
            let mut hops = 0u32;
            let mut cur_f = id;
            while cur_f != sc.func {
                let Some(p) = self.r.scopes[cur_f].parent else {
                    break;
                };
                cur_f = p;
                hops += 1;
            }
            for v in &mut sc.vars {
                v.inited.set(false);
            }
            let node = Rc::new(LazyScope {
                func_hops: hops,
                scope: sc,
                parent: acc,
            });
            cache.insert(id, Some(node.clone()));
            acc = Some(node);
        }
        acc
    }

    fn try_defer(&mut self, f: &Function) -> Option<Rc<LazyScope>> {
        if self.eager_fn || self.is_eval || self.r.module.is_some() {
            return None;
        }
        if f.kind != FnKind::Normal || f.is_async || f.is_gen {
            return None;
        }
        if f.span.1 <= f.span.0 || f.span.1 - f.span.0 < 40 {
            return None;
        }
        if !self.source_ascii
            || !self
                .source
                .get(f.span.0..f.span.1)
                .is_some_and(|s| s.starts_with("function"))
        {
            return None;
        }
        self.outer_for(self.scope)
    }

    fn compile_fn(&mut self, f: &Function, name_hint: Option<&str>) -> R<u32> {
        let code = if let Some(outer) = self.try_defer(f) {
            let name = f
                .name
                .as_deref()
                .filter(|n| !n.is_empty())
                .or(name_hint)
                .unwrap_or("");
            let name = if name == "*default*" { "default" } else { name };
            let nparams = f.params.len() as u32;
            let length = f.params.iter().take_while(|p| p.default.is_none()).count() as u32;
            let lazy = Box::new(LazyFn {
                source: self.source.clone(),
                start: f.span.0,
                end: f.span.1,
                line: f.line,
                strict: f.strict,
                named_expr: f.named_expr,
                name_hint: name_hint.map(JsStr::new),
                file: self.file.clone(),
                outer: std::cell::RefCell::new(Some(outer)),
                compiled: std::cell::OnceCell::new(),
            });
            Rc::new(Code {
                name: JsStr::new(name),
                ops: Vec::new(),
                consts: Vec::new(),
                funcs: Vec::new(),
                templates: Vec::new(),
                lines: Vec::new(),
                nparams,
                length,
                nlocals: 0,
                kind: FnKind::Normal,
                is_async: false,
                is_gen: false,
                strict: f.strict,
                needs_args: true,
                is_script: false,
                source: Some((self.source.clone(), f.span.0, f.span.1)),
                file: self.file.clone(),
                caches: std::cell::OnceCell::new(),
                module: None,
                evals: Vec::new(),
                is_eval: false,
                lazy: Some(lazy),
            })
        } else {
            compile_function(self.r, f, self.source.clone(), self.file.clone(), name_hint)?
        };
        self.funcs.push(code);
        Ok(self.funcs.len() as u32 - 1)
    }

    // -------------------------------------------------------- statements

    fn stmts(&mut self, body: &'a [Stmt]) -> R<()> {
        let kinds = body.iter().filter_map(|s| match s {
            Stmt::Var(k, ..) if k.is_using() => Some(*k),
            _ => None,
        });
        let is_async = kinds.clone().any(|k| k == VarKind::AwaitUsing);
        let frame = (kinds.count() > 0).then(|| self.using_begin(is_async));
        for s in body {
            self.stmt(s)?;
        }
        if let Some(f) = frame {
            self.using_end(f);
        }
        Ok(())
    }

    /// Start a scope that disposes `using` resources: make the resource
    /// list and guard the rest of the scope. Pair with `using_end`.
    fn using_begin(&mut self, is_async: bool) -> (u32, bool, usize) {
        let slot = self.temp();
        self.emit(Op::NewArray(0));
        self.emit(Op::SetLocal(slot));
        let catch_at = self.emit(Op::EnterTry(0));
        self.ctl.push(Ctl::Using { slot, is_async });
        (slot, is_async, catch_at)
    }

    /// End of a `using` scope: dispose on normal exit, and on a throw
    /// dispose and rethrow. (`break`, `continue` and `return` dispose
    /// through `unwind_to`.)
    fn using_end(&mut self, (slot, is_async, catch_at): (u32, bool, usize)) {
        self.ctl.pop();
        self.emit(Op::LeaveTry);
        self.emit_dispose(slot, is_async, false);
        let end = self.emit(Op::Jump(0));
        self.patch(catch_at);
        let t = self.temp();
        self.emit(Op::SetLocal(t));
        self.emit(Op::GetLocal(t));
        self.emit_dispose(slot, is_async, true);
        self.emit(Op::GetLocal(t));
        self.emit(Op::Throw);
        self.patch(end);
    }

    fn emit_dispose(&mut self, slot: u32, is_async: bool, err: bool) {
        match (is_async, err) {
            (false, false) => {
                self.emit(Op::Dispose(slot));
            }
            (false, true) => {
                self.emit(Op::DisposeErr(slot));
            }
            (true, _) => {
                let j = self.emit(if err {
                    Op::DisposeAsyncErr(slot, 0)
                } else {
                    Op::DisposeAsync(slot, 0)
                });
                self.emit(Op::Await);
                self.emit(Op::Pop);
                self.patch(j);
            }
        }
    }

    /// `[v]` → `[v]`: register the value of a `using` declaration with
    /// the innermost scope that disposes resources.
    fn using_add(&mut self, kind: VarKind) {
        let slot = self.ctl.iter().rev().find_map(|c| match c {
            Ctl::Using { slot, .. } => Some(*slot),
            _ => None,
        });
        if let Some(slot) = slot {
            self.emit(Op::UsingAdd(slot, (kind == VarKind::AwaitUsing) as u8));
        }
    }

    fn block(&mut self, b: &'a Block) -> R<()> {
        let s = b.scope.get() as usize;
        let outer = self.scope;
        self.enter_scope(s);
        self.hoist_functions(&b.body)?;
        self.stmts(&b.body)?;
        self.exit_scope(s);
        self.scope = outer;
        Ok(())
    }

    fn stmt(&mut self, st: &'a Stmt) -> R<()> {
        if !crate::stack::ok() {
            return Err(CompileError {
                msg: crate::stack::MESSAGE.into(),
                line: self.line,
            });
        }
        match st {
            Stmt::Expr(e, line) => {
                self.mark_line(*line);
                if self.completion.is_none() && self.try_array_literal_assign(e)? {
                    return Ok(());
                }
                self.expr(e)?;
                match self.completion {
                    Some(t) => {
                        self.emit(Op::SetLocal(t));
                    }
                    None => {
                        self.emit(Op::Pop);
                    }
                }
            }
            Stmt::Var(kind, decls, line) => {
                self.mark_line(*line);
                for d in decls {
                    match &d.init {
                        Some(init) => {
                            // in `with`, `var x = …` finds `x` before the initializer
                            if let Pattern::Ident(n, _) = &d.target {
                                let ws = self.with_scopes(n);
                                if *kind == VarKind::Var && !ws.is_empty() {
                                    let t = self.with_ref_temp(n, &ws);
                                    self.expr_named(init, n)?;
                                    self.with_store(n, &ws, Some(t));
                                    continue;
                                }
                            }
                            match &d.target {
                                Pattern::Ident(n, _) => self.expr_named(init, n)?,
                                _ => self.expr(init)?,
                            }
                            if kind.is_using() {
                                self.using_add(*kind);
                            }
                            self.bind(&d.target, *kind != VarKind::Var)?;
                        }
                        None => {
                            if *kind != VarKind::Var {
                                self.emit(Op::Undef);
                                self.bind(&d.target, true)?;
                            }
                        }
                    }
                }
            }
            Stmt::Function(f) => {
                // hoisted; B.3.3: evaluating the declaration copies the
                // block's binding to the function's `var`
                if let Some(&vs) = self.r.annexb.get(&Rc::as_ptr(f)) {
                    self.annexb_assign(f, vs);
                }
            }
            Stmt::Class(c) => {
                self.class(c, None)?;
                self.store_var(c.name.as_ref().unwrap(), true);
            }
            Stmt::Return(e, line) => {
                self.mark_line(*line);
                match e {
                    Some(e) => {
                        self.expr(e)?;
                        if self.is_gen && self.is_async {
                            self.emit(Op::Await);
                        }
                    }
                    None => {
                        self.emit(Op::Undef);
                    }
                }
                self.emit_return()?;
            }
            Stmt::If(t, a, b) => {
                self.completion_reset();
                self.expr(t)?;
                let j = self.emit(Op::JumpIfFalse(0));
                self.stmt(a)?;
                if let Some(b) = b {
                    let j2 = self.emit(Op::Jump(0));
                    self.patch(j);
                    self.stmt(b)?;
                    self.patch(j2);
                } else {
                    self.patch(j);
                }
            }
            Stmt::Block(b) => self.block(b)?,
            Stmt::For {
                init,
                test,
                update,
                body,
                scope,
            } => self.for_loop(init, test, update, body, scope.get() as usize, Vec::new())?,
            Stmt::ForIn {
                left,
                right,
                body,
                scope,
                head_scope,
            } => self.for_in(
                left,
                right,
                body,
                (scope.get() as usize, head_scope.get() as usize),
                Vec::new(),
            )?,
            Stmt::ForOf {
                left,
                right,
                body,
                scope,
                head_scope,
                is_await,
            } => self.for_of(
                left,
                right,
                body,
                (scope.get() as usize, head_scope.get() as usize),
                *is_await,
                Vec::new(),
            )?,
            Stmt::While(t, b) => self.while_loop(t, b, Vec::new())?,
            Stmt::DoWhile(b, t) => self.do_while(b, t, Vec::new())?,
            Stmt::Break(l, line) => {
                self.mark_line(*line);
                self.emit_jump_out(l.as_ref(), false)?;
            }
            Stmt::Continue(l, line) => {
                self.mark_line(*line);
                self.emit_jump_out(l.as_ref(), true)?;
            }
            Stmt::Throw(e, line) => {
                self.mark_line(*line);
                self.expr(e)?;
                self.emit(Op::Throw);
            }
            Stmt::Try {
                block,
                param,
                handler,
                finalizer,
                catch_scope,
            } => self.try_stmt(
                block,
                param.as_ref(),
                handler.as_ref(),
                finalizer.as_ref(),
                catch_scope.get() as usize,
            )?,
            Stmt::Switch { disc, cases, scope } => {
                self.switch(disc, cases, scope.get() as usize, Vec::new())?
            }
            Stmt::Labeled(..) => self.labeled(st)?,
            Stmt::With { obj, body, scope } => {
                self.completion_reset();
                self.expr(obj)?;
                self.emit(Op::ToObject);
                let ws = scope.get() as usize;
                let outer = self.scope;
                self.enter_scope(ws);
                match self.r.scopes[ws].vars[0].loc {
                    Loc::Env(k) => self.emit(Op::SetEnv(0, k)),
                    Loc::Local(i) => self.emit(Op::SetLocal(i)),
                    _ => self.emit(Op::Pop),
                };
                self.stmt(body)?;
                self.exit_scope(ws);
                self.scope = outer;
            }
            Stmt::Field(key, value, line) => {
                self.mark_line(*line);
                self.emit(Op::This);
                match key {
                    PropName::Computed(k) => {
                        self.expr(k)?;
                        self.emit(Op::ToPropKey);
                        self.value_or_undef(value.as_ref(), None)?;
                        self.emit(Op::DefineField);
                    }
                    PropName::Private(n) => {
                        self.get_var(&format!("#{n}").into());
                        self.value_or_undef(value.as_ref(), Some(&format!("#{n}")))?;
                        self.emit(Op::DefineField);
                    }
                    k => {
                        let name = static_key(k);
                        let c = self.name_const(&name);
                        self.emit(Op::Const(c));
                        self.value_or_undef(value.as_ref(), Some(&name))?;
                        self.emit(Op::DefineField);
                    }
                }
                self.emit(Op::Pop);
            }
            Stmt::Empty => {}
            Stmt::Debugger => {
                self.emit(Op::Debugger);
            }
        }
        Ok(())
    }

    fn value_or_undef(&mut self, v: Option<&'a Expr>, name: Option<&str>) -> R<()> {
        match v {
            Some(e) => match name {
                Some(n) => self.expr_named(e, &n.into()),
                None => self.expr(e),
            },
            None => {
                self.emit(Op::Undef);
                Ok(())
            }
        }
    }

    fn labeled(&mut self, st: &'a Stmt) -> R<()> {
        let mut labels = Vec::new();
        let mut cur = st;
        while let Stmt::Labeled(l, b) = cur {
            labels.push(l.clone());
            cur = b;
        }
        match cur {
            Stmt::For {
                init,
                test,
                update,
                body,
                scope,
            } => self.for_loop(init, test, update, body, scope.get() as usize, labels),
            Stmt::ForIn {
                left,
                right,
                body,
                scope,
                head_scope,
            } => self.for_in(
                left,
                right,
                body,
                (scope.get() as usize, head_scope.get() as usize),
                labels,
            ),
            Stmt::ForOf {
                left,
                right,
                body,
                scope,
                head_scope,
                is_await,
            } => self.for_of(
                left,
                right,
                body,
                (scope.get() as usize, head_scope.get() as usize),
                *is_await,
                labels,
            ),
            Stmt::While(t, b) => self.while_loop(t, b, labels),
            Stmt::DoWhile(b, t) => self.do_while(b, t, labels),
            Stmt::Switch { disc, cases, scope } => {
                self.switch(disc, cases, scope.get() as usize, labels)
            }
            other => {
                self.ctl.push(Ctl::Breakable {
                    labels,
                    breaks: Vec::new(),
                    switch: false,
                });
                self.stmt(other)?;
                if let Some(Ctl::Breakable { breaks, .. }) = self.ctl.pop() {
                    for b in breaks {
                        self.patch(b);
                    }
                }
                Ok(())
            }
        }
    }

    fn end_loop(&mut self, cont_target: u32) {
        if let Some(Ctl::Loop {
            breaks, continues, ..
        }) = self.ctl.pop()
        {
            for c in continues {
                self.patch_to(c, cont_target);
            }
            for b in breaks {
                self.patch(b);
            }
        }
    }

    fn while_loop(&mut self, t: &'a Expr, b: &'a Stmt, labels: Vec<Name>) -> R<()> {
        self.completion_reset();
        let top = self.here();
        self.expr(t)?;
        let exit = self.emit(Op::JumpIfFalse(0));
        self.ctl.push(Ctl::Loop {
            labels,
            breaks: Vec::new(),
            continues: Vec::new(),
            for_of: false,
            for_in: false,
            is_await: false,
        });
        self.stmt(b)?;
        self.emit(Op::Jump(top));
        self.patch(exit);
        self.end_loop(top);
        Ok(())
    }

    fn do_while(&mut self, b: &'a Stmt, t: &'a Expr, labels: Vec<Name>) -> R<()> {
        self.completion_reset();
        let top = self.here();
        self.ctl.push(Ctl::Loop {
            labels,
            breaks: Vec::new(),
            continues: Vec::new(),
            for_of: false,
            for_in: false,
            is_await: false,
        });
        self.stmt(b)?;
        let cont = self.here();
        // patch continues to the condition
        if let Some(Ctl::Loop { continues, .. }) = self.ctl.last_mut() {
            let cs = std::mem::take(continues);
            for c in cs {
                self.patch_to(c, cont);
            }
        }
        self.expr(t)?;
        self.emit(Op::JumpIfTrue(top));
        self.end_loop(cont);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn for_loop(
        &mut self,
        init: &'a Option<ForInit>,
        test: &'a Option<Expr>,
        update: &'a Option<Expr>,
        body: &'a Stmt,
        s: usize,
        labels: Vec<Name>,
    ) -> R<()> {
        self.completion_reset();
        let outer = self.scope;
        self.enter_scope(s);
        let per_iter = self.r.scopes[s].needs_env
            && matches!(init, Some(ForInit::Var(k, _)) if *k != VarKind::Var);
        let frame = match init {
            Some(ForInit::Var(k, _)) if k.is_using() => {
                Some(self.using_begin(*k == VarKind::AwaitUsing))
            }
            _ => None,
        };
        match init {
            Some(ForInit::Var(k, decls)) => {
                for d in decls {
                    match &d.init {
                        Some(i) => {
                            match &d.target {
                                Pattern::Ident(n, _) => self.expr_named(i, n)?,
                                _ => self.expr(i)?,
                            }
                            if k.is_using() {
                                self.using_add(*k);
                            }
                            self.bind(&d.target, *k != VarKind::Var)?;
                        }
                        None if *k != VarKind::Var => {
                            self.emit(Op::Undef);
                            self.bind(&d.target, true)?;
                        }
                        None => {}
                    }
                }
            }
            Some(ForInit::Expr(e)) => {
                self.expr(e)?;
                self.emit(Op::Pop);
            }
            None => {}
        }
        if per_iter {
            self.emit(Op::CopyEnv);
        }
        let top = self.here();
        let exit = match test {
            Some(t) => {
                self.expr(t)?;
                Some(self.emit(Op::JumpIfFalse(0)))
            }
            None => None,
        };
        self.ctl.push(Ctl::Loop {
            labels,
            breaks: Vec::new(),
            continues: Vec::new(),
            for_of: false,
            for_in: false,
            is_await: false,
        });
        self.stmt(body)?;
        let cont = self.here();
        if per_iter {
            self.emit(Op::CopyEnv);
        }
        if let Some(u) = update {
            self.expr(u)?;
            self.emit(Op::Pop);
        }
        self.emit(Op::Jump(top));
        if let Some(e) = exit {
            self.patch(e);
        }
        self.end_loop(cont);
        if let Some(f) = frame {
            self.using_end(f);
        }
        self.exit_scope(s);
        self.scope = outer;
        Ok(())
    }

    fn for_left_assign(&mut self, left: &'a ForLeft) -> R<()> {
        match left {
            ForLeft::Decl(k, p) => {
                if k.is_using() {
                    self.using_add(*k);
                }
                self.bind(p, *k != VarKind::Var)
            }
            ForLeft::Target(p) => self.destructure(p, false),
        }
    }

    /// Evaluate the right-hand side of a `for-in`/`for-of`. With a
    /// `let`/`const` head it runs in a scope where the loop's names are
    /// still uninitialised.
    fn loop_head(&mut self, left: &'a ForLeft, right: &'a Expr, head: usize) -> R<()> {
        if matches!(left, ForLeft::Decl(k, _) if *k != VarKind::Var) {
            let outer = self.scope;
            self.enter_scope(head);
            self.expr(right)?;
            self.exit_scope(head);
            self.scope = outer;
            Ok(())
        } else {
            self.expr(right)
        }
    }

    fn for_in(
        &mut self,
        left: &'a ForLeft,
        right: &'a Expr,
        body: &'a Stmt,
        (s, head): (usize, usize),
        labels: Vec<Name>,
    ) -> R<()> {
        self.completion_reset();
        self.loop_head(left, right, head)?;
        self.emit(Op::ForInInit);
        let top = self.here();
        let next = self.emit(Op::ForInNext(0));
        self.ctl.push(Ctl::Loop {
            labels,
            breaks: Vec::new(),
            continues: Vec::new(),
            for_of: false,
            for_in: true,
            is_await: false,
        });
        let outer = self.scope;
        self.enter_scope(s);
        self.for_left_assign(left)?;
        self.stmt(body)?;
        self.exit_scope(s);
        self.scope = outer;
        self.emit(Op::Jump(top));
        self.patch(next);
        self.emit(Op::Pop);
        // breaks land after the pop (they pop the iterator themselves)
        self.end_loop(top);
        Ok(())
    }

    fn for_of(
        &mut self,
        left: &'a ForLeft,
        right: &'a Expr,
        body: &'a Stmt,
        (s, head): (usize, usize),
        is_await: bool,
        labels: Vec<Name>,
    ) -> R<()> {
        self.completion_reset();
        self.loop_head(left, right, head)?;
        self.emit(if is_await {
            Op::GetAsyncIter
        } else {
            Op::GetIter
        });
        let try_at = self.emit(Op::EnterTry(0));
        let top = self.here();
        let (next, unwrap) = if is_await {
            let n = self.emit(Op::AsyncForNext(0));
            self.emit(Op::Await);
            (n, Some(self.emit(Op::AsyncForUnwrap(0))))
        } else {
            (self.emit(Op::IterNext(0)), None)
        };
        self.ctl.push(Ctl::Loop {
            labels,
            breaks: Vec::new(),
            continues: Vec::new(),
            for_of: true,
            for_in: false,
            is_await,
        });
        let outer = self.scope;
        self.enter_scope(s);
        let frame = match left {
            ForLeft::Decl(k, _) if k.is_using() => {
                Some(self.using_begin(*k == VarKind::AwaitUsing))
            }
            _ => None,
        };
        self.for_left_assign(left)?;
        self.stmt(body)?;
        if let Some(f) = frame {
            self.using_end(f);
        }
        self.exit_scope(s);
        self.scope = outer;
        self.emit(Op::Jump(top));
        self.patch(next);
        if let Some(u) = unwrap {
            self.patch(u);
        }
        self.emit(Op::LeaveTry);
        self.emit(Op::IterDrop);
        let done = self.emit(Op::Jump(0));
        // exception inside the loop: close the iterator, rethrow
        self.patch(try_at);
        self.emit(Op::Swap);
        if is_await {
            // AsyncIteratorClose with a throw completion: wait for
            // return() to settle (ignoring how), then rethrow
            let skip = self.emit(Op::AsyncIterCloseThrow(0));
            let wait = self.emit(Op::EnterTry(0));
            self.emit(Op::Await);
            self.emit(Op::LeaveTry);
            self.emit(Op::Pop);
            let rethrow = self.emit(Op::Jump(0));
            self.patch(wait);
            self.emit(Op::Pop);
            self.emit(Op::Pop);
            self.patch(rethrow);
            self.patch(skip);
        } else {
            self.emit(Op::IterCloseThrow);
        }
        self.emit(Op::Throw);
        self.patch(done);
        self.end_loop(top);
        Ok(())
    }

    fn switch(&mut self, disc: &'a Expr, cases: &'a [Case], s: usize, labels: Vec<Name>) -> R<()> {
        self.completion_reset();
        self.expr(disc)?;
        let t = self.temp();
        self.emit(Op::SetLocal(t));
        let outer = self.scope;
        self.enter_scope(s);
        for c in cases {
            self.hoist_functions(&c.body)?;
        }
        let mut jumps = Vec::new();
        for c in cases {
            if let Some(test) = &c.test {
                self.emit(Op::GetLocal(t));
                self.expr(test)?;
                self.emit(Op::StrictEq);
                jumps.push(Some(self.emit(Op::JumpIfTrue(0))));
            } else {
                jumps.push(None);
            }
        }
        let to_default = self.emit(Op::Jump(0));
        self.ctl.push(Ctl::Breakable {
            labels,
            breaks: Vec::new(),
            switch: true,
        });
        let mut default_at = None;
        for (i, c) in cases.iter().enumerate() {
            match jumps[i] {
                Some(j) => self.patch(j),
                None => default_at = Some(self.here()),
            }
            self.stmts(&c.body)?;
        }
        let end = self.here();
        self.patch_to(to_default, default_at.unwrap_or(end));
        if let Some(Ctl::Breakable { breaks, .. }) = self.ctl.pop() {
            for b in breaks {
                self.patch(b);
            }
        }
        self.exit_scope(s);
        self.scope = outer;
        Ok(())
    }

    fn try_stmt(
        &mut self,
        block: &'a Block,
        param: Option<&'a Pattern>,
        handler: Option<&'a Block>,
        finalizer: Option<&'a Block>,
        cs: usize,
    ) -> R<()> {
        self.completion_reset();
        let catch_at = self.emit(Op::EnterTry(0));
        self.ctl.push(Ctl::Try { finalizer });
        self.block(block)?;
        self.ctl.pop();
        self.emit(Op::LeaveTry);
        if let Some(f) = finalizer {
            self.finally_block(f)?;
        }
        let mut ends = vec![self.emit(Op::Jump(0))];
        self.patch(catch_at);
        // exception on the stack
        match handler {
            Some(h) => {
                let fin_at = finalizer.map(|_| self.emit(Op::EnterTry(0)));
                if finalizer.is_some() {
                    self.ctl.push(Ctl::Try { finalizer });
                }
                if self.is_gen {
                    self.emit(Op::CatchGuard);
                }
                let outer = self.scope;
                self.enter_scope(cs);
                match param {
                    Some(p) => self.bind(p, true)?,
                    None => {
                        self.emit(Op::Pop);
                    }
                }
                self.completion_reset();
                self.block(h)?;
                self.exit_scope(cs);
                self.scope = outer;
                if let (Some(f), Some(fa)) = (finalizer, fin_at) {
                    self.ctl.pop();
                    self.emit(Op::LeaveTry);
                    self.finally_block(f)?;
                    ends.push(self.emit(Op::Jump(0)));
                    self.patch(fa);
                    let t = self.temp();
                    self.emit(Op::SetLocal(t));
                    self.finally_block(f)?;
                    self.emit(Op::GetLocal(t));
                    self.emit(Op::Throw);
                }
            }
            None => {
                let t = self.temp();
                self.emit(Op::SetLocal(t));
                if let Some(f) = finalizer {
                    self.finally_block(f)?;
                }
                self.emit(Op::GetLocal(t));
                self.emit(Op::Throw);
            }
        }
        for e in ends {
            self.patch(e);
        }
        Ok(())
    }

    /// Cleanup for leaving control entries above `upto` (exclusive).
    fn unwind_to(&mut self, upto: usize) -> R<()> {
        let mut i = self.ctl.len();
        while i > upto {
            i -= 1;
            match &self.ctl[i] {
                Ctl::Env => {
                    self.emit(Op::PopEnv);
                }
                Ctl::Try { finalizer } => {
                    let fin = *finalizer;
                    self.emit(Op::LeaveTry);
                    if let Some(f) = fin {
                        // run the finally block with the control stack as it was outside it
                        let saved: Vec<Ctl<'a>> = self.ctl.drain(i..).collect();
                        let save_scope = self.scope;
                        self.finally_block(f)?;
                        self.scope = save_scope;
                        self.ctl.extend(saved);
                    }
                }
                Ctl::Using { slot, is_async } => {
                    let (slot, is_async) = (*slot, *is_async);
                    self.emit(Op::LeaveTry);
                    self.emit_dispose(slot, is_async, false);
                }
                Ctl::Loop {
                    for_of: true,
                    is_await: true,
                    ..
                } => {
                    self.emit(Op::LeaveTry);
                    self.emit(Op::AsyncIterClose(0));
                    self.emit(Op::Await);
                    self.emit(Op::Pop);
                }
                Ctl::Loop { for_of: true, .. } => {
                    self.emit(Op::LeaveTry);
                    self.emit(Op::IterClose);
                }
                Ctl::Loop { for_in: true, .. } => {
                    self.emit(Op::Pop);
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn emit_jump_out(&mut self, label: Option<&Name>, is_continue: bool) -> R<()> {
        let target = (0..self.ctl.len()).rev().find(|&i| match &self.ctl[i] {
            Ctl::Loop { labels, .. } => label.map(|l| labels.contains(l)).unwrap_or(true),
            Ctl::Breakable { labels, switch, .. } => {
                !is_continue && label.map(|l| labels.contains(l)).unwrap_or(*switch)
            }
            _ => false,
        });
        let Some(t) = target else {
            self.err(if is_continue {
                "Illegal continue statement"
            } else {
                "Illegal break statement"
            });
            return Ok(());
        };
        self.unwind_to(t + 1)?;
        if !is_continue {
            // leaving the loop itself
            match &self.ctl[t] {
                Ctl::Loop {
                    for_of: true,
                    is_await: true,
                    ..
                } => {
                    self.emit(Op::LeaveTry);
                    self.emit(Op::AsyncIterClose(0));
                    self.emit(Op::Await);
                    self.emit(Op::Pop);
                }
                Ctl::Loop { for_of: true, .. } => {
                    self.emit(Op::LeaveTry);
                    self.emit(Op::IterClose);
                }
                Ctl::Loop { for_in: true, .. } => {
                    self.emit(Op::Pop);
                }
                _ => {}
            }
        }
        let j = self.emit(Op::Jump(0));
        match &mut self.ctl[t] {
            Ctl::Loop {
                breaks, continues, ..
            } => {
                if is_continue {
                    continues.push(j)
                } else {
                    breaks.push(j)
                }
            }
            Ctl::Breakable { breaks, .. } => breaks.push(j),
            _ => {}
        }
        Ok(())
    }

    fn emit_return(&mut self) -> R<()> {
        let needs = self.ctl.iter().any(|c| {
            matches!(
                c,
                Ctl::Try { .. }
                    | Ctl::Using { .. }
                    | Ctl::Loop { for_of: true, .. }
                    | Ctl::Loop { for_in: true, .. }
            )
        });
        if needs {
            let t = self.temp();
            self.emit(Op::SetLocal(t));
            self.unwind_to(0)?;
            self.emit(Op::GetLocal(t));
        }
        self.emit(Op::Return);
        Ok(())
    }

    // -------------------------------------------------------- patterns

    /// Bind a declaration pattern from the stack top.
    fn bind(&mut self, p: &'a Pattern, init: bool) -> R<()> {
        self.destructure(p, init)
    }

    fn destructure(&mut self, p: &'a Pattern, init: bool) -> R<()> {
        match p {
            Pattern::Ident(n, _) => self.store_var(n, init),
            Pattern::Member(e) if is_call_target(e) => self.call_target(e)?,
            Pattern::Member(e) => {
                let r = self.member_ref(e)?;
                self.member_put(e, r)?;
            }
            Pattern::Object { props, rest } => {
                self.emit(Op::RequireObjectCoercible);
                let mut key_temps: Vec<u32> = Vec::new();
                for pp in props {
                    self.emit(Op::Dup);
                    if let PropName::Computed(k) = &pp.key {
                        self.expr(k)?;
                        self.emit(Op::ToPropKey);
                        if rest.is_some() {
                            let t = self.temp();
                            self.emit(Op::Dup);
                            self.emit(Op::SetLocal(t));
                            key_temps.push(t);
                        }
                    }
                    let member = match &pp.target {
                        Pattern::Member(e) if !is_call_target(e) => Some((e, self.member_ref(e)?)),
                        _ => None,
                    };
                    let with_ref = match &pp.target {
                        Pattern::Ident(n, _) if !init => {
                            let ws = self.with_scopes(n);
                            (!ws.is_empty()).then(|| {
                                let t = self.with_ref_temp(n, &ws);
                                (n, ws, t)
                            })
                        }
                        _ => None,
                    };
                    match &pp.key {
                        PropName::Computed(_) => {
                            self.emit(Op::GetElem);
                        }
                        k => {
                            let c = self.name_const(&static_key(k));
                            self.emit(Op::GetProp(c));
                        }
                    }
                    if let Some(d) = &pp.default {
                        let j = self.emit(Op::JumpIfNotUndefKeep(0));
                        match &pp.target {
                            Pattern::Ident(n, _) => self.expr_named(d, n)?,
                            _ => self.expr(d)?,
                        }
                        self.patch(j);
                    }
                    match (member, with_ref) {
                        (Some((e, r)), _) => self.member_put(e, r)?,
                        (_, Some((n, ws, t))) => self.with_store(n, &ws, Some(t)),
                        _ => self.destructure(&pp.target, init)?,
                    }
                }
                if let Some(r) = rest {
                    let with_ref = match &**r {
                        Pattern::Ident(n, _) if !init => {
                            let ws = self.with_scopes(n);
                            (!ws.is_empty()).then(|| {
                                let t = self.with_ref_temp(n, &ws);
                                (n, ws, t)
                            })
                        }
                        _ => None,
                    };
                    let mut n = 0;
                    let mut ti = 0;
                    for pp in props {
                        match &pp.key {
                            PropName::Computed(_) => {
                                self.emit(Op::GetLocal(key_temps[ti]));
                                ti += 1;
                            }
                            k => {
                                let c = self.name_const(&static_key(k));
                                self.emit(Op::Const(c));
                            }
                        }
                        n += 1;
                    }
                    self.emit(Op::ObjectRest(n));
                    match with_ref {
                        Some((name, ws, t)) => self.with_store(name, &ws, Some(t)),
                        None => self.destructure(r, init)?,
                    }
                } else {
                    self.emit(Op::Pop);
                }
            }
            Pattern::Array { elems, rest } => {
                self.emit(Op::GetIter);
                let try_at = self.emit(Op::EnterTry(0));
                for el in elems {
                    match el {
                        None => {
                            self.emit(Op::IterValue);
                            self.emit(Op::Pop);
                        }
                        Some(pe) => self.element(&pe.target, pe.default.as_ref(), false, init)?,
                    }
                }
                if let Some(r) = rest {
                    self.element(r, None, true, init)?;
                }
                self.emit(Op::LeaveTry);
                self.emit(Op::IterClose);
                let done = self.emit(Op::Jump(0));
                // abrupt completion: close the iterator, rethrow
                self.patch(try_at);
                self.emit(Op::Swap);
                self.emit(Op::IterCloseThrow);
                self.emit(Op::Throw);
                self.patch(done);
            }
        }
        Ok(())
    }

    /// One array pattern element (or rest) from the iterator record on the
    /// stack top. A member target is evaluated before the iterator steps.
    fn element(
        &mut self,
        target: &'a Pattern,
        default: Option<&'a Expr>,
        rest: bool,
        init: bool,
    ) -> R<()> {
        let member = match target {
            Pattern::Member(e) => Some((e, self.member_ref(e)?)),
            _ => None,
        };
        let with_ref = match target {
            Pattern::Ident(n, _) if !init => {
                let ws = self.with_scopes(n);
                (!ws.is_empty()).then(|| {
                    let t = self.with_ref_temp(n, &ws);
                    (n, ws, t)
                })
            }
            _ => None,
        };
        self.emit(if rest { Op::IterRest } else { Op::IterValue });
        if let Some(d) = default {
            let j = self.emit(Op::JumpIfNotUndefKeep(0));
            match target {
                Pattern::Ident(n, _) => self.expr_named(d, n)?,
                _ => self.expr(d)?,
            }
            self.patch(j);
        }
        match (member, with_ref) {
            (Some((e, r)), _) => self.member_put(e, r),
            (_, Some((n, ws, t))) => {
                self.with_store(n, &ws, Some(t));
                Ok(())
            }
            _ => self.destructure(target, init),
        }
    }

    /// Evaluate a member target's base and key into temporaries.
    fn member_ref(&mut self, e: &'a Expr) -> R<[Option<u32>; 2]> {
        let mut r = [None; 2];
        match e {
            Expr::Member { obj, prop, .. } => {
                self.expr(obj)?;
                r[0] = Some(self.spill());
                if let MemberProp::Computed(k) = prop {
                    self.expr(k)?;
                    r[1] = Some(self.spill());
                }
            }
            Expr::SuperMember(prop) => {
                self.super_ref(prop)?;
                r[1] = Some(self.spill());
                r[0] = Some(self.spill());
            }
            _ => self.err("Invalid destructuring target"),
        }
        Ok(r)
    }

    fn spill(&mut self) -> u32 {
        let t = self.temp();
        self.emit(Op::SetLocal(t));
        t
    }

    /// Store the value on the stack top through `member_ref`'s result.
    fn member_put(&mut self, e: &'a Expr, [obj, key]: [Option<u32>; 2]) -> R<()> {
        match e {
            Expr::Member { prop, .. } => {
                let Some(obj) = obj else { return Ok(()) };
                self.emit(Op::GetLocal(obj));
                if let MemberProp::Name(n) = prop {
                    self.emit(Op::Swap);
                    let c = self.name_const(n);
                    self.emit(Op::SetProp(c));
                } else {
                    // [v obj key] → [obj key v]
                    if let Some(k) = key {
                        self.emit(Op::GetLocal(k));
                    } else if let MemberProp::Private(n) = prop {
                        self.get_var(&format!("#{n}").into());
                    }
                    self.emit(Op::Rot3);
                    self.emit(Op::Rot3);
                    self.emit(Op::SetElem);
                }
                self.emit(Op::Pop);
            }
            Expr::SuperMember(_) => {
                let (Some(home), Some(key)) = (obj, key) else {
                    return Ok(());
                };
                self.emit(Op::GetLocal(home));
                self.emit(Op::GetLocal(key));
                self.emit(Op::Rot3);
                self.emit(Op::Rot3);
                self.emit(Op::SuperPut);
                self.emit(Op::Pop);
            }
            _ => {}
        }
        Ok(())
    }

    // -------------------------------------------------------- expressions

    /// Compile `e`, naming it `name` if it is an anonymous function/class.
    fn expr_named(&mut self, e: &'a Expr, name: &Name) -> R<()> {
        let default: Name = "default".into();
        let name = if &**name == "*default*" {
            &default
        } else {
            name
        };
        match e {
            Expr::Function(f) if f.name.is_none() => {
                let idx = self.compile_fn(f, Some(name))?;
                self.emit(Op::Closure(idx));
                Ok(())
            }
            Expr::Class(c) if c.name.is_none() => self.class(c, Some(name)),
            Expr::Paren(inner) => self.expr_named(inner, name),
            _ => self.expr(e),
        }
    }

    fn args(&mut self, args: &'a [ArrElem]) -> R<Option<u16>> {
        if args.iter().any(|a| a.spread) {
            self.emit(Op::NewArray(args.len() as u32));
            for a in args {
                self.expr(&a.expr)?;
                self.emit(if a.spread {
                    Op::ArraySpread
                } else {
                    Op::ArrayPush
                });
            }
            Ok(None)
        } else {
            for a in args {
                self.expr(&a.expr)?;
            }
            Ok(Some(args.len() as u16))
        }
    }

    fn opt_jump(&mut self, extra: u16) {
        let j = self.emit(Op::JumpIfNullishPop(0, extra));
        match &mut self.opt_end {
            Some(v) => v.push(j),
            None => self.err("optional chain outside of chain"),
        }
    }

    fn member_get(&mut self, prop: &'a MemberProp, keep: bool) -> R<()> {
        match prop {
            MemberProp::Name(n) => {
                let c = self.name_const(n);
                self.emit(if keep {
                    Op::GetPropKeep(c)
                } else {
                    Op::GetProp(c)
                });
            }
            MemberProp::Computed(k) => {
                self.expr(k)?;
                self.emit(if keep { Op::GetElemKeep } else { Op::GetElem });
            }
            MemberProp::Private(n) => {
                self.get_var(&format!("#{n}").into());
                self.emit(if keep { Op::GetElemKeep } else { Op::GetElem });
            }
        }
        Ok(())
    }

    fn call(&mut self, callee: &'a Expr, args: &'a [ArrElem], optional: bool) -> R<()> {
        if let Expr::Ident(n, _) = callee {
            // the prelude's `call(f, this, …)` is a call of `f`
            if &*self.file == crate::prelude::FILE
                && &**n == "call"
                && args.len() > 1
                && !args.iter().any(|a| a.spread)
            {
                for a in args {
                    self.expr(&a.expr)?;
                }
                self.emit(Op::Call(args.len() as u16 - 2));
                return Ok(());
            }
        }
        let mut c = callee;
        while let Expr::Paren(inner) = c {
            c = inner;
        }
        let callee = c;
        let inner_opt = match callee {
            Expr::OptChain(inner) if matches!(**inner, Expr::Member { .. }) => Some(&**inner),
            _ => None,
        };
        match inner_opt.unwrap_or(callee) {
            Expr::Function(f) => {
                let prev = self.eager_fn;
                self.eager_fn = true;
                let idx = self.compile_fn(f, None);
                self.eager_fn = prev;
                self.emit(Op::Closure(idx?));
                if optional {
                    self.opt_jump(0);
                }
                self.emit(Op::Undef);
            }
            Expr::Member {
                obj,
                prop,
                optional: mopt,
            } => {
                let save = inner_opt.map(|_| self.opt_end.replace(Vec::new()));
                self.expr(obj)?;
                if *mopt {
                    self.opt_jump(0);
                }
                self.member_get(prop, true)?;
                if let Some(save) = save {
                    let jumps = std::mem::replace(&mut self.opt_end, save).unwrap_or_default();
                    if !jumps.is_empty() {
                        // On the normal path swap [obj, fn] -> [fn, obj] and skip padding.
                        self.emit(Op::Swap);
                        let ok = self.emit(Op::Jump(0));
                        for j in jumps {
                            self.patch(j);
                        }
                        self.emit(Op::Undef);
                        self.patch(ok);
                    } else {
                        self.emit(Op::Swap);
                    }
                    if optional {
                        self.emit(Op::Swap);
                        self.opt_jump(1);
                        self.emit(Op::Swap);
                    }
                } else {
                    if optional {
                        self.opt_jump(1);
                    }
                    self.emit(Op::Swap);
                }
            }
            Expr::SuperMember(prop) => {
                self.super_get(prop)?;
                self.emit(Op::This);
            }
            Expr::Ident(n, _) if !optional && !self.with_scopes(n).is_empty() => {
                let ws = self.with_scopes(n);
                self.with_get(n, &ws, None, true, false);
            }
            _ => {
                self.expr(callee)?;
                if optional {
                    self.opt_jump(0);
                }
                self.emit(Op::Undef);
            }
        }
        let direct_eval = !optional && is_eval_callee(callee);
        let site = if direct_eval {
            Some(self.eval_site())
        } else {
            None
        };
        match (self.args(args)?, site) {
            (Some(n), None) => self.emit(Op::Call(n)),
            (None, None) => self.emit(Op::CallSpread),
            (Some(n), Some(i)) => self.emit(Op::CallEval(n, i)),
            (None, Some(i)) => self.emit(Op::CallEvalSpread(i)),
        };
        Ok(())
    }

    /// Record what direct eval code called here can see: a copy of the
    /// scope chain (outermost first) with every binding's slot.
    fn eval_site(&mut self) -> u32 {
        let r = self.r;
        let mut chain = Vec::new();
        let mut c = Some(self.scope);
        while let Some(i) = c {
            chain.push(i);
            c = r.scopes[i].parent;
        }
        chain.reverse();
        let map: crate::fxhash::FxHashMap<usize, usize> =
            chain.iter().enumerate().map(|(n, &i)| (i, n)).collect();
        let scopes: Vec<Scope> = chain
            .iter()
            .map(|&i| {
                let mut sc = r.scopes[i].clone();
                sc.parent = sc.parent.and_then(|p| map.get(&p).copied());
                sc.func = map.get(&sc.func).copied().unwrap_or(0);
                sc.param_ctx = sc
                    .param_ctx
                    .iter()
                    .filter_map(|p| map.get(p).copied())
                    .collect();
                for v in &mut sc.vars {
                    v.inited = std::cell::Cell::new(false);
                    v.tdz = v.tdz_able;
                }
                sc
            })
            .collect();
        let func = r.scopes[self.scope].func;
        let mut hidden: Vec<usize> = r.scopes[func]
            .param_ctx
            .iter()
            .filter_map(|p| map.get(p).copied())
            .collect();
        if self.in_params {
            hidden.extend(map.get(&func).copied());
        }
        // what the nearest non-arrow function allows
        let mut kind = None;
        let mut c = Some(self.scope);
        while let Some(i) = c {
            let sc = &r.scopes[i];
            if sc.kind == ScopeKind::Function && !sc.is_arrow {
                kind = sc.fn_kind;
                break;
            }
            c = sc.parent;
        }
        let mut privates = Vec::new();
        for sc in &scopes {
            for n in sc.names.keys() {
                if let Some(p) = n.strip_prefix('#') {
                    privates.push(Name::from(p));
                }
            }
        }
        let opts = crate::parser::EvalOpts {
            strict: self.strict,
            new_target: kind.is_some(),
            super_prop: matches!(
                kind,
                Some(
                    FnKind::Method
                        | FnKind::Getter
                        | FnKind::Setter
                        | FnKind::ClassCtor
                        | FnKind::DerivedCtor
                        | FnKind::FieldInit
                )
            ),
            super_call: kind == Some(FnKind::DerivedCtor),
            field_init: kind == Some(FnKind::FieldInit),
            privates,
        };
        self.evals.push(Rc::new(EvalSite {
            scopes,
            hidden,
            opts,
            module: r.module,
            has_with: r.has_with,
        }));
        self.evals.len() as u32 - 1
    }

    /// Sloppy eval code: store the stack top into `var` (or function)
    /// `name` of the caller's variable environment, skipping block
    /// bindings and `with` objects in between.
    fn eval_var_store(&mut self, name: &Name, kind: EvalVar) {
        let r = self.r;
        let es = self.eval_scope();
        let vs = r.var_scope(r.scopes[es].parent.unwrap_or(es));
        let c = self.name_const(name);
        if r.scopes[vs].kind == ScopeKind::Script {
            self.emit(if kind == EvalVar::AnnexB {
                Op::SetVarAnnexB(c)
            } else {
                Op::EvalDeclareGlobal(c, true)
            });
            return;
        }
        if let Some(vi) = self.var_scope_binding(vs, name) {
            match r.scopes[vs].vars[vi].loc {
                Loc::Env(k) => {
                    let d = self.env_depth(vs);
                    self.emit(Op::SetEnv(d, k));
                }
                Loc::Local(i) => {
                    self.emit(Op::SetLocal(i));
                }
                _ => {
                    self.emit(Op::Pop);
                }
            }
            return;
        }
        self.load_with_obj(vs);
        self.emit(Op::EvalDeclareObj(c, true));
    }

    /// The binding of `name` that sloppy eval code compiled now would
    /// assign in variable scope `vs` (its body's declarations don't count
    /// when the eval is in its parameter expressions).
    fn var_scope_binding(&self, vs: usize, name: &str) -> Option<usize> {
        self.r.var_scope_binding(vs, name)
    }

    /// The top scope of the eval code being compiled.
    fn eval_scope(&self) -> usize {
        self.r.frozen
    }

    fn super_get(&mut self, prop: &'a MemberProp) -> R<()> {
        match prop {
            MemberProp::Name(n) => {
                let c = self.name_const(n);
                self.emit(Op::SuperGet(c));
            }
            MemberProp::Computed(k) => {
                // `this` is read (and may be uninitialised) before the key
                self.emit(Op::This);
                self.emit(Op::Pop);
                self.expr(k)?;
                self.emit(Op::SuperGetElem);
            }
            MemberProp::Private(_) => self.err("Unexpected private name after super"),
        }
        Ok(())
    }

    /// Push `[home key]` for `super.x` / `super[k]`.
    fn super_ref(&mut self, prop: &'a MemberProp) -> R<()> {
        match prop {
            MemberProp::Name(n) => {
                let c = self.name_const(n);
                self.emit(Op::Const(c));
            }
            MemberProp::Computed(k) => {
                // `this` is read (and may be uninitialised) before the key
                self.emit(Op::This);
                self.emit(Op::Pop);
                self.expr(k)?;
            }
            MemberProp::Private(_) => self.err("Unexpected private name after super"),
        }
        self.emit(Op::SuperRef);
        Ok(())
    }

    /// Alias `arguments[i]` to the parameter at `i` (the last one of a name).
    fn map_arguments(&mut self, params: &'a [PatElem]) {
        self.get_var(&"arguments".into());
        for (i, p) in params.iter().enumerate() {
            let Pattern::Ident(n, _) = &p.target else {
                continue;
            };
            let later = params[i + 1..]
                .iter()
                .any(|q| matches!(&q.target, Pattern::Ident(m, _) if m == n));
            if let (false, Some(Loc::Env(k))) = (later, self.lookup(n).map(|(_, v)| v.loc)) {
                self.emit(Op::MapArgument(i as u16, k));
            }
        }
        self.emit(Op::Pop);
    }

    fn binop(&mut self, op: BinOp) {
        self.emit(match op {
            BinOp::Add => Op::Add,
            BinOp::Sub => Op::Sub,
            BinOp::Mul => Op::Mul,
            BinOp::Div => Op::Div,
            BinOp::Mod => Op::Mod,
            BinOp::Exp => Op::Exp,
            BinOp::Shl => Op::Shl,
            BinOp::Shr => Op::Shr,
            BinOp::UShr => Op::UShr,
            BinOp::BitAnd => Op::BitAnd,
            BinOp::BitOr => Op::BitOr,
            BinOp::BitXor => Op::BitXor,
            BinOp::Eq => Op::Eq,
            BinOp::Ne => Op::Ne,
            BinOp::StrictEq => Op::StrictEq,
            BinOp::StrictNe => Op::StrictNe,
            BinOp::Lt => Op::Lt,
            BinOp::Le => Op::Le,
            BinOp::Gt => Op::Gt,
            BinOp::Ge => Op::Ge,
            BinOp::In => Op::In,
            BinOp::InstanceOf => Op::InstanceOf,
        });
    }

    fn logical_jump(&mut self, op: LogOp) -> usize {
        self.emit(match op {
            LogOp::And => Op::JumpIfFalseKeep(0),
            LogOp::Or => Op::JumpIfTrueKeep(0),
            LogOp::Nullish => Op::JumpIfNotNullishKeep(0),
        })
    }

    fn expr(&mut self, e: &'a Expr) -> R<()> {
        if !crate::stack::ok() {
            return Err(CompileError {
                msg: crate::stack::MESSAGE.into(),
                line: self.line,
            });
        }
        match e {
            Expr::Num(n) => self.num(*n),
            Expr::BigInt(n) => {
                let b = crate::bigint::BigInt::parse_digits(n.as_bytes(), 10).unwrap_or_default();
                let c = self.konst(Value::from(b));
                self.emit(Op::Const(c));
            }
            Expr::Str(s) => {
                let c = self.str_const(s);
                self.emit(Op::Const(c));
            }
            Expr::Template { quasis, exprs } => {
                let c = self.str_const(&quasis[0]);
                self.emit(Op::Const(c));
                for (i, x) in exprs.iter().enumerate() {
                    self.expr(x)?;
                    self.emit(Op::ToStr);
                    self.emit(Op::Add);
                    if !quasis[i + 1].is_empty() {
                        let c = self.str_const(&quasis[i + 1]);
                        self.emit(Op::Const(c));
                        self.emit(Op::Add);
                    }
                }
            }
            Expr::Tagged {
                tag,
                cooked,
                raw,
                exprs,
                ..
            } => {
                match &**tag {
                    Expr::Member { obj, prop, .. } => {
                        self.expr(obj)?;
                        self.member_get(prop, true)?;
                        self.emit(Op::Swap);
                    }
                    t => {
                        self.expr(t)?;
                        self.emit(Op::Undef);
                    }
                }
                self.templates.push(TemplateSite {
                    cooked: cooked
                        .iter()
                        .map(|c| c.as_ref().map(|s| JsStr::from_rc(s.clone())))
                        .collect(),
                    raw: raw.iter().map(|r| JsStr::new(r)).collect(),
                });
                self.emit(Op::TemplateObject(self.templates.len() as u32 - 1));
                for x in exprs {
                    self.expr(x)?;
                }
                self.emit(Op::Call(1 + exprs.len() as u16));
            }
            Expr::Regex(b, f) => {
                let bc = self.name_const(b);
                let fc = self.name_const(f);
                self.emit(Op::RegExp(bc, fc));
            }
            Expr::Ident(n, _) => self.get_var(n),
            Expr::This(_) => {
                self.emit(Op::This);
            }
            Expr::Null => {
                self.emit(Op::Null);
            }
            Expr::Bool(b) => {
                self.emit(if *b { Op::True } else { Op::False });
            }
            Expr::Array(elems) => {
                self.emit(Op::NewArray(elems.len() as u32));
                for el in elems {
                    match el {
                        None => {
                            self.emit(Op::ArrayHole);
                        }
                        Some(a) => {
                            self.expr(&a.expr)?;
                            self.emit(if a.spread {
                                Op::ArraySpread
                            } else {
                                Op::ArrayPush
                            });
                        }
                    }
                }
            }
            Expr::Object(props) => self.object(props)?,
            Expr::Function(f) => {
                let idx = self.compile_fn(f, None)?;
                self.emit(Op::Closure(idx));
            }
            Expr::Class(c) => self.class(c, None)?,
            Expr::Unary(op, x) => match op {
                UnOp::Typeof => {
                    let mut x = &**x;
                    while let Expr::Paren(inner) = x {
                        x = inner;
                    }
                    if let Expr::Ident(n, _) = x {
                        let ws = self.with_scopes(n);
                        if !ws.is_empty() {
                            self.with_get(n, &ws, None, false, true);
                            self.emit(Op::Typeof);
                            return Ok(());
                        }
                        if self.lookup(n).is_none() && &**n != "undefined" {
                            let c = self.name_const(n);
                            self.emit(Op::GetGlobalOrUndef(c));
                            self.emit(Op::Typeof);
                            return Ok(());
                        }
                    }
                    self.expr(x)?;
                    self.emit(Op::Typeof);
                }
                UnOp::Delete => self.delete(x)?,
                UnOp::Void => {
                    self.expr(x)?;
                    self.emit(Op::Pop);
                    self.emit(Op::Undef);
                }
                UnOp::Neg => {
                    if let Expr::Num(n) = &**x {
                        self.num(-*n);
                    } else {
                        self.expr(x)?;
                        self.emit(Op::Neg);
                    }
                }
                UnOp::Plus => {
                    self.expr(x)?;
                    self.emit(Op::Plus);
                }
                UnOp::Not => {
                    self.expr(x)?;
                    self.emit(Op::Not);
                }
                UnOp::BitNot => {
                    self.expr(x)?;
                    self.emit(Op::BitNot);
                }
            },
            Expr::Update {
                inc,
                prefix,
                target,
            } => self.update(*inc, *prefix, target)?,
            Expr::Binary(op, a, b) => {
                self.expr(a)?;
                self.expr(b)?;
                self.binop(*op);
            }
            Expr::Logical(op, a, b) => {
                self.expr(a)?;
                let j = self.logical_jump(*op);
                self.expr(b)?;
                self.patch(j);
            }
            Expr::Assign { op, target, value } => self.assign(*op, target, value)?,
            Expr::Cond(t, a, b) => {
                self.expr(t)?;
                let j = self.emit(Op::JumpIfFalse(0));
                self.expr(a)?;
                let j2 = self.emit(Op::Jump(0));
                self.patch(j);
                self.expr(b)?;
                self.patch(j2);
            }
            Expr::Call {
                callee,
                args,
                optional,
                line,
            } => {
                self.mark_line(*line);
                self.call(callee, args, *optional)?;
            }
            Expr::New { callee, args, line } => {
                self.mark_line(*line);
                self.expr(callee)?;
                self.emit(Op::Undef);
                match self.args(args)? {
                    Some(n) => self.emit(Op::New(n)),
                    None => self.emit(Op::NewSpread),
                };
            }
            Expr::Member {
                obj,
                prop,
                optional,
            } => {
                self.expr(obj)?;
                if *optional {
                    self.opt_jump(0);
                }
                self.member_get(prop, false)?;
            }
            Expr::OptChain(inner) => {
                let save = self.opt_end.replace(Vec::new());
                self.expr(inner)?;
                let jumps = std::mem::replace(&mut self.opt_end, save).unwrap_or_default();
                for j in jumps {
                    self.patch(j);
                }
            }
            Expr::SuperMember(p) => self.super_get(p)?,
            Expr::SuperCallForward(line) => {
                self.mark_line(*line);
                self.emit(Op::SuperCallForward);
            }
            Expr::SuperCall(args, line) => {
                self.mark_line(*line);
                match self.args(args)? {
                    Some(n) => self.emit(Op::SuperCall(n)),
                    None => self.emit(Op::SuperCallSpread),
                };
            }
            Expr::Seq(v) => {
                for (i, x) in v.iter().enumerate() {
                    self.expr(x)?;
                    if i + 1 < v.len() {
                        self.emit(Op::Pop);
                    }
                }
            }
            Expr::Yield { arg, delegate } => {
                match arg {
                    Some(a) => self.expr(a)?,
                    None => {
                        self.emit(Op::Undef);
                    }
                }
                if *delegate && self.is_async {
                    // [rec received mode] loop: forward the request to the inner
                    // iterator, await its result, yield its value as is
                    self.emit(Op::GetAsyncIter);
                    self.emit(Op::Undef);
                    self.num(0.0);
                    let top = self.here();
                    self.emit(Op::YStarCall);
                    self.emit(Op::Swap);
                    self.emit(Op::Await);
                    let done = self.emit(Op::YStarCheck(0));
                    self.emit(Op::YieldDeleg);
                    self.emit(Op::Jump(top));
                    self.patch(done);
                    self.emit(Op::Swap);
                    self.emit(Op::Pop);
                } else if *delegate {
                    self.emit(Op::GetIter);
                    self.emit(Op::Undef);
                    self.emit(Op::YieldStar);
                } else {
                    if self.is_async {
                        // in async generators `yield v` is `yield await v`
                        self.emit(Op::Await);
                    }
                    self.emit(Op::Yield);
                }
            }
            Expr::Await(x) => {
                self.expr(x)?;
                self.emit(Op::Await);
            }
            Expr::ImportMeta => {
                self.emit(Op::ImportMeta);
            }
            Expr::Import(spec, opts) => {
                self.expr(spec)?;
                match opts {
                    Some(o) => self.expr(o)?,
                    None => {
                        self.emit(Op::Undef);
                    }
                }
                self.emit(Op::DynamicImport);
            }
            Expr::NewTarget => {
                self.emit(Op::NewTarget);
            }
            Expr::Paren(x) => self.expr(x)?,
            Expr::PrivateIn(n, rhs) => {
                self.get_var(&format!("#{n}").into());
                self.expr(rhs)?;
                self.emit(Op::In);
            }
            Expr::CoverInit(..) => self.err("Invalid shorthand property initializer"),
        }
        Ok(())
    }

    fn delete(&mut self, x: &'a Expr) -> R<()> {
        match x {
            Expr::Member { obj, prop, .. } => {
                self.expr(obj)?;
                match prop {
                    MemberProp::Name(n) => {
                        let c = self.name_const(n);
                        self.emit(Op::DeleteProp(c));
                    }
                    MemberProp::Computed(k) => {
                        self.expr(k)?;
                        self.emit(Op::DeleteElem);
                    }
                    MemberProp::Private(_) => self.err("Private fields can not be deleted"),
                }
            }
            Expr::Ident(n, _) if !self.with_scopes(n).is_empty() => {
                let ws = self.with_scopes(n);
                self.with_resolve(n, &ws);
                let c = self.name_const(n);
                let j = self.emit(Op::WithDelete(c, 0));
                if self.lookup(n).is_some() {
                    self.emit(Op::False);
                } else {
                    self.emit(Op::DeleteGlobal(c));
                }
                self.patch(j);
            }
            Expr::Ident(n, _) => {
                if self
                    .lookup(n)
                    .map(|(_, v)| v.loc != Loc::Global)
                    .unwrap_or(false)
                {
                    self.emit(Op::False);
                } else {
                    let c = self.name_const(n);
                    self.emit(Op::DeleteGlobal(c));
                }
            }
            Expr::SuperMember(prop) => {
                self.emit(Op::This);
                self.emit(Op::Pop);
                if let MemberProp::Computed(k) = prop {
                    self.expr(k)?;
                    self.emit(Op::Pop);
                }
                self.emit(Op::ThrowDeleteSuper);
            }
            Expr::Paren(inner) => self.delete(inner)?,
            Expr::OptChain(inner) => {
                let save = self.opt_end.replace(Vec::new());
                self.delete(inner)?;
                let jumps = std::mem::replace(&mut self.opt_end, save).unwrap_or_default();
                if !jumps.is_empty() {
                    let j = self.emit(Op::Jump(0));
                    for x in jumps {
                        self.patch(x);
                    }
                    self.emit(Op::Pop);
                    self.emit(Op::True);
                    self.patch(j);
                }
            }
            other => {
                self.expr(other)?;
                self.emit(Op::Pop);
                self.emit(Op::True);
            }
        }
        Ok(())
    }

    fn update(&mut self, inc: bool, prefix: bool, target: &'a Expr) -> R<()> {
        let step = if inc { Op::Inc } else { Op::Dec };
        if is_call_target(target) {
            return self.call_target(target);
        }
        match target {
            Expr::Ident(n, _) if !self.with_scopes(n).is_empty() => {
                let ws = self.with_scopes(n);
                let t = self.with_ref_temp(n, &ws);
                self.with_get(n, &ws, Some(t), false, false);
                self.emit(Op::ToNumeric);
                if prefix {
                    self.emit(step);
                    self.emit(Op::Dup);
                } else {
                    self.emit(Op::Dup);
                    self.emit(step);
                }
                self.with_store(n, &ws, Some(t));
            }
            Expr::Ident(n, _) => {
                self.get_var(n);
                self.emit(Op::ToNumeric);
                if prefix {
                    self.emit(step);
                    self.emit(Op::Dup);
                } else {
                    self.emit(Op::Dup);
                    self.emit(step);
                }
                self.store_var(n, false);
            }
            Expr::Member { obj, prop, .. } => {
                self.expr(obj)?;
                match prop {
                    MemberProp::Name(n) => {
                        let c = self.name_const(n);
                        self.emit(Op::Dup);
                        self.emit(Op::GetProp(c));
                        self.emit(Op::ToNumeric);
                        if prefix {
                            self.emit(step);
                            self.emit(Op::SetProp(c));
                        } else {
                            // obj old → old obj new
                            self.emit(Op::Dup);
                            self.emit(Op::Rot3);
                            self.emit(step);
                            self.emit(Op::SetProp(c));
                            self.emit(Op::Pop);
                        }
                    }
                    MemberProp::Computed(_) | MemberProp::Private(_) => {
                        match prop {
                            MemberProp::Computed(k) => {
                                self.expr(k)?;
                                self.emit(Op::ToPropKeyBase);
                            }
                            MemberProp::Private(n) => self.get_var(&format!("#{n}").into()),
                            _ => unreachable!(),
                        }
                        self.emit(Op::Dup2);
                        self.emit(Op::GetElem);
                        self.emit(Op::ToNumeric);
                        if prefix {
                            self.emit(step);
                            self.emit(Op::SetElem);
                        } else {
                            // obj key old → old obj key new
                            let t = self.temp();
                            self.emit(Op::Dup);
                            self.emit(Op::SetLocal(t));
                            self.emit(step);
                            self.emit(Op::SetElem);
                            self.emit(Op::Pop);
                            self.emit(Op::GetLocal(t));
                        }
                    }
                }
            }
            Expr::Paren(inner) => self.update(inc, prefix, inner)?,
            Expr::SuperMember(prop) => {
                self.super_ref(prop)?;
                self.emit(Op::SuperRefGet);
                self.emit(Op::ToNumeric);
                if prefix {
                    self.emit(step);
                    self.emit(Op::SuperPut);
                } else {
                    let t = self.temp();
                    self.emit(Op::Dup);
                    self.emit(Op::SetLocal(t));
                    self.emit(step);
                    self.emit(Op::SuperPut);
                    self.emit(Op::Pop);
                    self.emit(Op::GetLocal(t));
                }
            }
            _ => self.err("Invalid left-hand side expression in update operation"),
        }
        Ok(())
    }

    /// Annex B: run the call, then throw.
    fn call_target(&mut self, call: &'a Expr) -> R<()> {
        self.expr(call)?;
        self.emit(Op::ThrowAssignCall);
        Ok(())
    }

    /// Fast path for `[a, b] = [b, a]` / `[a[i], a[j]] = [a[j], a[i]]` as a
    /// statement when `Array.prototype[Symbol.iterator]` is unmodified: skips
    /// allocating the temporary array and iterator record.
    fn try_array_literal_assign(&mut self, e: &'a Expr) -> R<bool> {
        let Expr::Assign {
            op: AssignOp::Assign,
            target,
            value,
        } = e
        else {
            return Ok(false);
        };
        let Pattern::Array { elems, rest: None } = &**target else {
            return Ok(false);
        };
        let Expr::Array(rhs) = &**value else {
            return Ok(false);
        };
        let n = elems.len();
        if n == 0 || n != rhs.len() || n > 8 {
            return Ok(false);
        }
        if !rhs.iter().all(|el| matches!(el, Some(r) if !r.spread)) {
            return Ok(false);
        }
        let ok_lhs = elems.iter().all(|el| match el {
            Some(pe) if pe.default.is_none() => match &pe.target {
                Pattern::Member(m) => {
                    matches!(&**m, Expr::Member { .. } | Expr::SuperMember(_)) && !is_call_target(m)
                }
                Pattern::Ident(name, _) => self.with_scopes(name).is_empty(),
                _ => false,
            },
            _ => false,
        });
        if !ok_lhs {
            return Ok(false);
        }
        for r in rhs {
            self.expr(&r.as_ref().unwrap().expr)?;
        }
        let fallback = self.emit(Op::JumpIfNotArrayIter(0));
        let mut vals = Vec::with_capacity(n);
        for _ in 0..n {
            vals.push(self.spill());
        }
        vals.reverse();
        for (el, val) in elems.iter().zip(vals) {
            match &el.as_ref().unwrap().target {
                Pattern::Member(m) => match &**m {
                    Expr::Member {
                        obj,
                        prop: MemberProp::Name(name),
                        ..
                    } => {
                        self.expr(obj)?;
                        self.emit(Op::GetLocal(val));
                        let c = self.name_const(name);
                        self.emit(Op::SetProp(c));
                        self.emit(Op::Pop);
                    }
                    Expr::Member {
                        obj,
                        prop: MemberProp::Computed(k),
                        ..
                    } => {
                        self.expr(obj)?;
                        self.expr(k)?;
                        self.emit(Op::GetLocal(val));
                        self.emit(Op::SetElem);
                        self.emit(Op::Pop);
                    }
                    _ => {
                        let r = self.member_ref(m)?;
                        self.emit(Op::GetLocal(val));
                        self.member_put(m, r)?;
                    }
                },
                Pattern::Ident(name, _) => {
                    self.emit(Op::GetLocal(val));
                    self.store_var(name, false);
                }
                _ => unreachable!(),
            }
        }
        let done = self.emit(Op::Jump(0));
        self.patch(fallback);
        self.emit(Op::NewArray(n as u32));
        self.destructure(target, false)?;
        self.patch(done);
        Ok(true)
    }

    fn assign(&mut self, op: AssignOp, target: &'a Pattern, value: &'a Expr) -> R<()> {
        if let Pattern::Member(m) = target {
            if is_call_target(m) {
                return self.call_target(m);
            }
        }
        match (op, target) {
            (AssignOp::Assign, Pattern::Ident(n, _)) if !self.with_scopes(n).is_empty() => {
                let ws = self.with_scopes(n);
                let t = self.with_ref_temp(n, &ws);
                self.expr_named(value, n)?;
                self.emit(Op::Dup);
                self.with_store(n, &ws, Some(t));
            }
            (AssignOp::Op(b), Pattern::Ident(n, _)) if !self.with_scopes(n).is_empty() => {
                let ws = self.with_scopes(n);
                let t = self.with_ref_temp(n, &ws);
                self.with_get(n, &ws, Some(t), false, false);
                self.expr(value)?;
                self.binop(b);
                self.emit(Op::Dup);
                self.with_store(n, &ws, Some(t));
            }
            (AssignOp::Logical(l), Pattern::Ident(n, _)) if !self.with_scopes(n).is_empty() => {
                let ws = self.with_scopes(n);
                let t = self.with_ref_temp(n, &ws);
                self.with_get(n, &ws, Some(t), false, false);
                let j = self.logical_jump(l);
                self.expr_named(value, n)?;
                self.emit(Op::Dup);
                self.with_store(n, &ws, Some(t));
                self.patch(j);
            }
            (AssignOp::Assign, Pattern::Ident(n, _)) => {
                self.expr_named(value, n)?;
                self.emit(Op::Dup);
                self.store_var(n, false);
            }
            (AssignOp::Assign, Pattern::Member(m)) => match &**m {
                Expr::Member { obj, prop, .. } => {
                    self.expr(obj)?;
                    match prop {
                        MemberProp::Name(n) => {
                            self.expr(value)?;
                            let c = self.name_const(n);
                            self.emit(Op::SetProp(c));
                        }
                        MemberProp::Computed(k) => {
                            self.expr(k)?;
                            self.expr(value)?;
                            self.emit(Op::SetElem);
                        }
                        MemberProp::Private(n) => {
                            self.get_var(&format!("#{n}").into());
                            self.expr(value)?;
                            self.emit(Op::SetElem);
                        }
                    }
                }
                Expr::SuperMember(prop) => {
                    self.super_ref(prop)?;
                    self.expr(value)?;
                    self.emit(Op::SuperPut);
                }
                _ => self.err("Invalid assignment target"),
            },
            (AssignOp::Assign, pat) => {
                self.expr(value)?;
                self.emit(Op::Dup);
                self.destructure(pat, false)?;
            }
            (AssignOp::Op(b), Pattern::Ident(n, _)) => {
                self.get_var(n);
                self.expr(value)?;
                self.binop(b);
                self.emit(Op::Dup);
                self.store_var(n, false);
            }
            (AssignOp::Op(b), Pattern::Member(m)) => match &**m {
                Expr::Member { obj, prop, .. } => {
                    self.expr(obj)?;
                    match prop {
                        MemberProp::Name(n) => {
                            let c = self.name_const(n);
                            self.emit(Op::Dup);
                            self.emit(Op::GetProp(c));
                            self.expr(value)?;
                            self.binop(b);
                            self.emit(Op::SetProp(c));
                        }
                        MemberProp::Computed(_) | MemberProp::Private(_) => {
                            match prop {
                                MemberProp::Computed(k) => {
                                    self.expr(k)?;
                                    self.emit(Op::ToPropKeyBase);
                                }
                                MemberProp::Private(n) => self.get_var(&format!("#{n}").into()),
                                _ => unreachable!(),
                            }
                            self.emit(Op::Dup2);
                            self.emit(Op::GetElem);
                            self.expr(value)?;
                            self.binop(b);
                            self.emit(Op::SetElem);
                        }
                    }
                }
                Expr::SuperMember(prop) => {
                    self.super_ref(prop)?;
                    self.emit(Op::SuperRefGet);
                    self.expr(value)?;
                    self.binop(b);
                    self.emit(Op::SuperPut);
                }
                _ => self.err("Invalid assignment target"),
            },
            (AssignOp::Logical(l), Pattern::Ident(n, _)) => {
                self.get_var(n);
                let j = self.logical_jump(l);
                self.expr_named(value, n)?;
                self.emit(Op::Dup);
                self.store_var(n, false);
                self.patch(j);
            }
            (AssignOp::Logical(l), Pattern::Member(m)) => {
                if let Expr::SuperMember(prop) = &**m {
                    self.super_ref(prop)?;
                    self.emit(Op::SuperRefGet);
                    let skip = self.logical_jump(l);
                    self.expr(value)?;
                    self.emit(Op::SuperPut);
                    let end = self.emit(Op::Jump(0));
                    self.patch(skip);
                    self.emit(Op::Rot3);
                    self.emit(Op::Pop);
                    self.emit(Op::Pop);
                    self.patch(end);
                    return Ok(());
                }
                let Expr::Member { obj, prop, .. } = &**m else {
                    self.err("Invalid assignment target");
                    return Ok(());
                };
                self.expr(obj)?;
                match prop {
                    MemberProp::Name(n) => {
                        let c = self.name_const(n);
                        self.emit(Op::Dup);
                        self.emit(Op::GetProp(c));
                        let skip = self.logical_jump(l);
                        self.expr(value)?;
                        self.emit(Op::SetProp(c));
                        let end = self.emit(Op::Jump(0));
                        self.patch(skip);
                        self.emit(Op::Swap);
                        self.emit(Op::Pop);
                        self.patch(end);
                    }
                    _ => {
                        match prop {
                            MemberProp::Computed(k) => {
                                self.expr(k)?;
                                self.emit(Op::ToPropKeyBase);
                            }
                            MemberProp::Private(n) => self.get_var(&format!("#{n}").into()),
                            _ => unreachable!(),
                        }
                        self.emit(Op::Dup2);
                        self.emit(Op::GetElem);
                        let skip = self.logical_jump(l);
                        self.expr(value)?;
                        self.emit(Op::SetElem);
                        let end = self.emit(Op::Jump(0));
                        self.patch(skip);
                        // obj key val → val
                        self.emit(Op::Rot3);
                        self.emit(Op::Pop);
                        self.emit(Op::Pop);
                        self.patch(end);
                    }
                }
            }
            _ => self.err("Invalid assignment target"),
        }
        Ok(())
    }

    fn object(&mut self, props: &'a [ObjProp]) -> R<()> {
        let cap = props
            .iter()
            .filter(|p| match p.kind {
                PropKind::Spread => false,
                PropKind::Init => {
                    matches!(p.key, PropName::Computed(_)) || static_key(&p.key) != "__proto__"
                }
                _ => true,
            })
            .count();
        self.emit(Op::NewObject(cap.min(u32::MAX as usize) as u32));
        for p in props {
            match p.kind {
                PropKind::Spread => {
                    self.expr(&p.value)?;
                    self.emit(Op::CopyDataProps);
                }
                PropKind::Init | PropKind::Shorthand => match &p.key {
                    PropName::Computed(k) => {
                        self.expr(k)?;
                        self.emit(Op::ToPropKey);
                        self.expr(&p.value)?;
                        self.emit(Op::DefineElem);
                    }
                    k => {
                        let name = static_key(k);
                        if name == "__proto__" && p.kind == PropKind::Init {
                            self.expr(&p.value)?;
                            self.emit(Op::SetProtoLit);
                        } else {
                            self.expr_named(&p.value, &name.as_str().into())?;
                            let c = self.name_const(&name);
                            self.emit(Op::DefineProp(c));
                        }
                    }
                },
                PropKind::Method | PropKind::Get | PropKind::Set => {
                    let Expr::Function(f) = &p.value else {
                        continue;
                    };
                    match &p.key {
                        PropName::Computed(k) => {
                            self.expr(k)?;
                            self.emit(Op::ToPropKey);
                            let idx = self.compile_fn(f, None)?;
                            self.emit(Op::Closure(idx));
                            self.emit(match p.kind {
                                PropKind::Get => Op::DefineGetterElem(1),
                                PropKind::Set => Op::DefineSetterElem(1),
                                _ => Op::DefineMethodElem(1),
                            });
                        }
                        k => {
                            let name = static_key(k);
                            let idx = self.compile_fn(f, Some(&name))?;
                            self.emit(Op::Closure(idx));
                            let c = self.name_const(&name);
                            self.emit(match p.kind {
                                PropKind::Get => Op::DefineGetter(c, 1),
                                PropKind::Set => Op::DefineSetter(c, 1),
                                _ => Op::DefineMethod(c, 1),
                            });
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Evaluate a computed field key into its class-scope binding.
    fn field_key(&mut self, k: &'a FieldKey) -> R<()> {
        self.expr(&k.expr)?;
        self.emit(Op::ToPropKey);
        self.store_var(&k.name, true);
        Ok(())
    }

    /// Treat the class's inner name binding as initialised (or not) while
    /// compiling code that can only run after it is.
    fn class_binding(&mut self, cs: usize, c: &Class, inited: bool) {
        if let Some(n) = &c.name {
            if let Some(&i) = self.r.scopes[cs].names.get(n) {
                self.r.scopes[cs].vars[i].inited.set(inited);
            }
        }
    }

    fn class_fn(&mut self, cs: usize, c: &Class, f: &Function, hint: Option<&str>) -> R<u32> {
        self.class_binding(cs, c, true);
        let r = self.compile_fn(f, hint);
        self.class_binding(cs, c, false);
        r
    }

    fn class(&mut self, c: &'a Class, name_hint: Option<&Name>) -> R<()> {
        let cs = c.scope.get() as usize;
        let outer = self.scope;
        self.enter_scope(cs);
        for p in &c.privates {
            let pn: Name = format!("#{p}").into();
            let k = self.name_const(&pn);
            self.emit(Op::NewPrivate(k));
            self.store_var(&pn, true);
        }
        if let Some(e) = &c.extends {
            self.expr(e)?;
        }
        let cname = c
            .name
            .clone()
            .or_else(|| name_hint.cloned())
            .unwrap_or_else(|| "".into());
        // The class's own functions only run once the binding is
        // initialised (below, after the heritage and the computed keys),
        // so they are compiled as if it already was.
        self.class_binding(cs, c, true);
        let ctor = compile_function(
            self.r,
            &c.ctor,
            self.source.clone(),
            self.file.clone(),
            Some(&cname),
        );
        self.class_binding(cs, c, false);
        self.funcs.push(ctor?);
        let ci = self.funcs.len() as u32 - 1;
        self.emit(Op::Class(ci, c.extends.is_some() as u8));
        if let Some(fi) = &c.ctor.fields {
            let idx = self.class_fn(cs, c, fi, Some("<fields>"))?;
            self.emit(Op::Closure(idx));
            self.emit(Op::SetFields);
        }
        let mut keys = c.field_keys.iter().peekable();
        for (i, m) in c.members.iter().enumerate() {
            while let Some(k) = keys.next_if(|k| k.before == i) {
                self.field_key(k)?;
            }
            self.emit(if m.is_static { Op::Over } else { Op::Dup });
            match &m.key {
                PropName::Computed(k) => {
                    self.expr(k)?;
                    self.emit(Op::ToPropKey);
                    let idx = self.class_fn(cs, c, &m.func, None)?;
                    self.emit(Op::Closure(idx));
                    self.emit(match m.kind {
                        MemberKind::Method => Op::DefineMethodElem(0),
                        MemberKind::Getter => Op::DefineGetterElem(0),
                        MemberKind::Setter => Op::DefineSetterElem(0),
                    });
                }
                PropName::Private(n) => {
                    self.get_var(&format!("#{n}").into());
                    let idx = self.class_fn(cs, c, &m.func, Some(&format!("#{n}")))?;
                    self.emit(Op::Closure(idx));
                    self.emit(match m.kind {
                        k if !m.is_static => Op::PrivateMethod(k as u8),
                        MemberKind::Method => Op::DefineMethodElem(0),
                        MemberKind::Getter => Op::DefineGetterElem(0),
                        MemberKind::Setter => Op::DefineSetterElem(0),
                    });
                }
                k => {
                    let name = static_key(k);
                    let idx = self.class_fn(cs, c, &m.func, Some(&name))?;
                    self.emit(Op::Closure(idx));
                    let kc = self.name_const(&name);
                    self.emit(match m.kind {
                        MemberKind::Method => Op::DefineMethod(kc, 0),
                        MemberKind::Getter => Op::DefineGetter(kc, 0),
                        MemberKind::Setter => Op::DefineSetter(kc, 0),
                    });
                }
            }
            self.emit(Op::Pop);
        }
        for k in keys {
            self.field_key(k)?;
        }
        // The binding is initialised before the static elements run.
        if let Some(n) = &c.name {
            self.emit(Op::Over);
            self.store_var(n, true);
        }
        for si in &c.static_init {
            let idx = self.class_fn(cs, c, si, Some("<static>"))?;
            self.emit(Op::Closure(idx));
            self.emit(Op::RunStaticInit);
        }
        self.emit(Op::Pop);
        self.exit_scope(cs);
        self.scope = outer;
        Ok(())
    }

    fn finish(
        self,
        name: JsStr,
        f: Option<&Function>,
        nparams: u32,
        length: u32,
        needs_args: bool,
        is_script: bool,
    ) -> R<Rc<Code>> {
        if let Some(e) = self.errors.into_iter().next() {
            return Err(e);
        }
        let (kind, is_async, is_gen, source) = match f {
            Some(f) => (
                f.kind,
                f.is_async,
                f.is_gen,
                Some((self.source.clone(), f.span.0, f.span.1)),
            ),
            None => (FnKind::Normal, false, false, None),
        };
        let mut lines = self.lines;
        Ok(Rc::new(Code {
            name,
            ops: crate::peephole::shorten(self.ops, &mut lines),
            consts: self.consts,
            funcs: self.funcs,
            templates: self.templates,
            lines,
            nparams,
            length,
            nlocals: self.nlocals,
            kind: if is_script { FnKind::Normal } else { kind },
            is_async,
            is_gen,
            strict: self.strict,
            needs_args,
            is_script,
            source,
            file: self.file,
            caches: std::cell::OnceCell::new(),
            module: self.r.module,
            evals: self.evals,
            is_eval: self.is_eval,
            lazy: None,
        }))
    }
}

fn static_key(k: &PropName) -> String {
    match k {
        PropName::Ident(n) => n.to_string(),
        PropName::Str(s) => String::from_utf16_lossy(s),
        PropName::Num(n) => crate::numfmt::to_js_string(*n),
        PropName::Private(n) => format!("#{n}"),
        PropName::Computed(_) => String::new(),
    }
}

fn compile_function(
    r: &Resolver,
    f: &Function,
    source: Rc<str>,
    file: Rc<str>,
    name_hint: Option<&str>,
) -> R<Rc<Code>> {
    let fs = f.scope.get() as usize;
    let mut g = Gen::new(r, fs, f.strict, source, file, f.kind);
    g.is_gen = f.is_gen;
    g.is_async = f.is_async;
    let name = f
        .name
        .as_deref()
        .filter(|n| !n.is_empty())
        .or(name_hint)
        .unwrap_or("");
    let name = if name == "*default*" { "default" } else { name };
    g.mark_line(f.line);
    // environment for captured variables
    if r.scopes[fs].is_module {
        // the environment, its dead zones and the hoisted functions were
        // made when the module was instantiated (`compile_module_init`)
        g.emit(Op::ModuleEnv);
        g.reset_inited(fs);
    } else {
        if r.scopes[fs].needs_env {
            g.emit(Op::PushEnv(r.scopes[fs].env_size));
        }
        g.scope_bindings(fs);
        if r.scopes[fs].dyn_obj.is_some() {
            // the variables sloppy direct evals add
            g.emit(Op::NewNullObject);
            g.store_var_static(&"%evalvars".into(), true);
        }
    }
    // An async function starts its promise first: an error in its
    // parameters rejects it. A generator binds its parameters as part of
    // the call and only then creates the generator object (below).
    if f.is_async && !f.is_gen {
        g.emit(Op::GenStart);
    }
    // parameters
    let simple = f.simple_params();
    // The arguments object exists before parameter defaults run.
    let mut needs_args = f.rest.is_some()
        || matches!(
            f.body.as_slice(),
            [Stmt::Expr(Expr::SuperCallForward(_), _)]
        );
    for key in ["arguments", "%arguments"] {
        if let Some(&vi) = r.scopes[fs].names.get(key) {
            if r.scopes[fs].vars[vi].kind == DeclKind::Arguments {
                needs_args = true;
                g.emit(Op::CreateArguments(!simple));
                g.store_var(&key.into(), true);
            }
        }
    }
    // the function's own name (visible to the parameter expressions)
    if f.named_expr {
        if let Some(n) = &f.name {
            if let Some(&vi) = r.scopes[fs].names.get(n) {
                if r.scopes[fs].vars[vi].kind == DeclKind::FnSelf {
                    g.emit(Op::Callee);
                    g.store_var(n, true);
                }
            }
        }
    }
    let mapped = r.scopes[fs].mapped
        && r.scopes[fs]
            .names
            .get("arguments")
            .is_some_and(|&a| r.scopes[fs].vars[a].kind == DeclKind::Arguments);
    g.in_params = true;
    for (i, p) in f.params.iter().enumerate() {
        match (&p.target, &p.default) {
            (Pattern::Ident(n, _), None) => {
                let copy = match g.lookup(n) {
                    Some((_, v)) => {
                        matches!(v.loc, Loc::Env(_))
                            || matches!((v.loc, v.param_index), (Loc::Local(_), None))
                    }
                    None => false,
                };
                if copy {
                    // captured, duplicate/shadowed or after a default value
                    g.emit(Op::GetLocal(i as u32));
                    g.store_var(n, true);
                }
            }
            (target, default) => {
                g.emit(Op::GetLocal(i as u32));
                if let Some(d) = default {
                    let j = g.emit(Op::JumpIfNotUndefKeep(0));
                    match target {
                        Pattern::Ident(n, _) => g.expr_named(d, n)?,
                        _ => g.expr(d)?,
                    }
                    g.patch(j);
                }
                g.bind(target, true)?;
            }
        }
    }
    if mapped {
        g.map_arguments(&f.params);
    }
    let nparams = f.params.len() as u32;
    if let Some(r) = &f.rest {
        g.emit(Op::RestArgs(nparams));
        g.bind(r, true)?;
    }
    g.in_params = false;
    if !r.scopes[fs].is_module {
        g.hoist_functions(&f.body)?;
    }
    if f.is_gen {
        g.emit(Op::GenStart);
    }
    if f.kind == FnKind::ClassCtor {
        g.emit(Op::InitFields);
    }
    g.stmts(&f.body)?;
    g.emit(Op::Undef);
    g.emit(Op::Return);
    let length = f.params.iter().take_while(|p| p.default.is_none()).count() as u32;
    let _ = simple;
    g.finish(
        JsStr::new(name),
        Some(f),
        nparams,
        length,
        needs_args,
        false,
    )
}

/// Compile a script. `completion`: the script returns the value of its
/// last expression statement (eval / REPL).
pub fn compile_program(
    p: &Program,
    file: &str,
    completion: bool,
) -> Result<Rc<Code>, CompileError> {
    let _entry = crate::stack::Entry::new();
    let mut r = Resolver {
        scopes: Vec::new(),
        refs: Vec::new(),
        param_ctx: Vec::new(),
        seq: 0,
        strict_stack: Vec::new(),
        too_deep: false,
        module: None,
        annexb: crate::fxhash::map(),
        has_with: false,
        evals: Vec::new(),
        frozen: 0,
        eval_vars: Vec::new(),
        outer_cache: std::cell::RefCell::new(crate::fxhash::map()),
        ascii: std::cell::OnceCell::new(),
    };
    r.program(p);
    if r.too_deep {
        return Err(CompileError {
            msg: crate::stack::MESSAGE.into(),
            line: 0,
        });
    }
    r.finish();
    let s = p.scope.get() as usize;
    let mut g = Gen::new(
        &r,
        s,
        p.strict,
        p.source.clone(),
        file.into(),
        FnKind::Normal,
    );
    if completion {
        let t = g.temp();
        g.completion = Some(t);
    }
    // global declarations
    let sc = &r.scopes[s];
    let mut decls: Vec<(Name, DeclKind)> = sc
        .names
        .iter()
        .map(|(n, &i)| (n.clone(), sc.vars[i].kind))
        .collect();
    decls.sort_by(|a, b| a.0.cmp(&b.0));
    // every check comes before any declaration
    for (n, k) in &decls {
        let c = g.name_const(n);
        match k {
            DeclKind::Let | DeclKind::Const | DeclKind::Class => {
                g.emit(Op::CheckGlobalLex(c));
            }
            DeclKind::Var | DeclKind::Function if !sc.vars[sc.names[n]].annexb => {
                g.emit(Op::EvalCheckGlobal(c, *k == DeclKind::Function));
            }
            _ => {}
        }
    }
    for (n, k) in decls {
        let c = g.name_const(&n);
        match k {
            DeclKind::Var | DeclKind::Function => {
                if sc.vars[sc.names[&n]].annexb {
                    g.emit(Op::DeclareVarAnnexB(c));
                } else if k == DeclKind::Function {
                    g.emit(Op::DeclareFnGlobal(c));
                } else {
                    g.emit(Op::DeclareVar(c));
                }
            }
            DeclKind::Let | DeclKind::Class => {
                g.emit(Op::DeclareLex(c, 0));
            }
            DeclKind::Const => {
                g.emit(Op::DeclareLex(c, 1));
            }
            _ => {}
        }
    }
    g.hoist_functions(&p.body)?;
    g.stmts(&p.body)?;
    match g.completion {
        Some(t) => {
            g.emit(Op::GetLocal(t));
        }
        None => {
            g.emit(Op::Undef);
        }
    }
    g.emit(Op::Return);
    g.finish(JsStr::new(""), None, 0, 0, false, true)
}

impl EvalSite {
    /// Indirect eval: sloppy code (unless it says otherwise) in the
    /// global scope.
    pub fn global() -> EvalSite {
        let mut r = Resolver {
            scopes: Vec::new(),
            refs: Vec::new(),
            param_ctx: Vec::new(),
            seq: 0,
            strict_stack: Vec::new(),
            too_deep: false,
            module: None,
            annexb: crate::fxhash::map(),
            has_with: false,
            evals: Vec::new(),
            frozen: 0,
            eval_vars: Vec::new(),
            outer_cache: std::cell::RefCell::new(crate::fxhash::map()),
            ascii: std::cell::OnceCell::new(),
        };
        r.new_scope(ScopeKind::Script, None, false);
        EvalSite {
            scopes: r.scopes,
            hidden: Vec::new(),
            opts: crate::parser::EvalOpts::default(),
            module: None,
            has_with: false,
        }
    }
}

/// Compile direct eval code for call site `site`. It runs in a frame of
/// its own whose environment starts as the caller's.
pub fn compile_eval(p: &Program, site: &EvalSite, file: &str) -> Result<Rc<Code>, CompileError> {
    let _entry = crate::stack::Entry::new();
    let n = site.scopes.len();
    let mut r = Resolver {
        scopes: site.scopes.clone(),
        refs: Vec::new(),
        param_ctx: site.hidden.clone(),
        seq: 0,
        strict_stack: vec![p.strict],
        too_deep: false,
        module: site.module,
        annexb: crate::fxhash::map(),
        has_with: site.has_with,
        evals: Vec::new(),
        frozen: n,
        eval_vars: Vec::new(),
        outer_cache: std::cell::RefCell::new(crate::fxhash::map()),
        ascii: std::cell::OnceCell::new(),
    };
    // The eval code's own scope: a function scope for its locals, but
    // transparent for `this` and `arguments` (like an arrow function).
    let es = r.new_scope(ScopeKind::Function, Some(n - 1), true);
    r.scopes[es].eval_sloppy = !p.strict;
    p.scope.set(es as u32);
    r.declare_lexical(es, &p.body, true);
    for st in &p.body {
        r.stmt(st, es);
    }
    if r.too_deep {
        return Err(CompileError {
            msg: crate::stack::MESSAGE.into(),
            line: 0,
        });
    }
    let vs = r.var_scope(n - 1);
    let global_vars = r.scopes[vs].kind == ScopeKind::Script;
    if !p.strict {
        // `var`s and functions go to the caller's variable environment
        let mut names: Vec<(Name, usize)> = r.scopes[es]
            .names
            .iter()
            .filter(|(_, &i)| {
                matches!(
                    r.scopes[es].vars[i].kind,
                    DeclKind::Var | DeclKind::Function
                )
            })
            .map(|(n, &i)| (n.clone(), i))
            .collect();
        names.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, vi) in names {
            r.scopes[es].names.remove(&name);
            let v = &r.scopes[es].vars[vi];
            let is_fn = v.kind == DeclKind::Function;
            // a lexical binding between here and the variable scope
            let mut blocked = None;
            let mut c = Some(n - 1);
            while let Some(i) = c {
                let sc = &r.scopes[i];
                let found = if i == vs {
                    r.var_scope_binding(vs, &name)
                } else {
                    sc.names.get(&name).copied()
                };
                if let Some(bi) = found {
                    let k = sc.vars[bi].kind;
                    let lexical = matches!(k, DeclKind::Let | DeclKind::Const | DeclKind::Class);
                    if i != vs && !matches!(k, DeclKind::Catch | DeclKind::CatchPat)
                        || i == vs && lexical && !global_vars
                    {
                        blocked = Some(k);
                        break;
                    }
                }
                if i == vs {
                    break;
                }
                c = sc.parent;
            }
            if v.annexb {
                // B.3.3: no `var` when a binding of the name is in the way
                if blocked.is_none() {
                    r.eval_vars.push((name, EvalVar::AnnexB));
                }
                continue;
            }
            if blocked.is_some() {
                return Err(CompileError {
                    msg: format!("Identifier '{name}' has already been declared"),
                    line: 0,
                });
            }
            // in a parameter expression, a `var` can't redeclare a
            // parameter or the function's arguments object
            if site.hidden.contains(&vs) && r.scopes[vs].kind == ScopeKind::Function {
                let param = r
                    .var_scope_binding(vs, &name)
                    .is_some_and(|bi| r.scopes[vs].vars[bi].kind != DeclKind::FnSelf);
                if param || (&*name == "arguments" && !r.scopes[vs].is_arrow) {
                    return Err(CompileError {
                        msg: format!("Identifier '{name}' has already been declared"),
                        line: 0,
                    });
                }
            }
            r.eval_vars.push((
                name,
                if is_fn {
                    EvalVar::Function
                } else {
                    EvalVar::Var
                },
            ));
        }
    }
    r.finish();
    let mut g = Gen::new(
        &r,
        es,
        p.strict,
        p.source.clone(),
        file.into(),
        FnKind::Normal,
    );
    g.is_eval = true;
    let t = g.temp();
    g.completion = Some(t);
    if r.scopes[es].needs_env {
        g.emit(Op::PushEnv(r.scopes[es].env_size));
    }
    g.scope_bindings(es);
    if p.strict {
        g.hoist_functions(&p.body)?;
    } else {
        let decls = r.eval_vars.clone();
        if global_vars {
            // every check before any declaration
            for (name, k) in &decls {
                if *k != EvalVar::AnnexB {
                    let c = g.name_const(name);
                    g.emit(Op::EvalCheckGlobal(c, *k == EvalVar::Function));
                }
            }
        }
        for (name, k) in &decls {
            if *k == EvalVar::Function {
                continue;
            }
            let c = g.name_const(name);
            if global_vars {
                g.emit(if *k == EvalVar::AnnexB {
                    Op::EvalDeclareAnnexB(c)
                } else {
                    Op::EvalDeclareGlobal(c, false)
                });
            } else if r.var_scope_binding(vs, name).is_none() {
                g.load_with_obj(vs);
                g.emit(Op::EvalDeclareObj(c, false));
            }
        }
        for st in &p.body {
            if let Stmt::Function(f) = unlabel(st) {
                if let Some(name) = &f.name {
                    let idx = g.compile_fn(f, None)?;
                    g.emit(Op::Closure(idx));
                    g.eval_var_store(name, EvalVar::Function);
                }
            }
        }
    }
    g.stmts(&p.body)?;
    g.emit(Op::GetLocal(t));
    g.emit(Op::Return);
    g.finish(JsStr::new("eval"), None, 0, 0, false, false)
}

/// A compiled module: body, instantiation code, environment slot of each
/// top-level binding.
pub type ModuleCode = (Rc<Code>, Rc<Code>, std::collections::HashMap<String, u16>);

/// Instantiation of a module (spec: InitializeEnvironment): make its
/// environment, put the let/const/class bindings other modules can reach
/// in their dead zone and create the hoisted functions. Runs for every
/// module of a graph before any module body.
fn compile_module_init(r: &Resolver, f: &Function, source: Rc<str>, file: Rc<str>) -> R<Rc<Code>> {
    let fs = f.scope.get() as usize;
    let mut g = Gen::new(r, fs, true, source, file, FnKind::Normal);
    if r.scopes[fs].needs_env {
        g.emit(Op::PushEnv(r.scopes[fs].env_size));
    }
    g.scope_bindings(fs);
    g.emit(Op::BindModule);
    g.hoist_functions(&f.body)?;
    g.emit(Op::Undef);
    g.emit(Op::Return);
    g.finish(JsStr::new("<module init>"), None, 0, 0, false, false)
}

/// Compile module `id`: its body becomes a function (async with top-level
/// `await`) whose environment holds every top-level binding. Returns the
/// code and the environment slot of each top-level binding.
pub fn compile_module(m: &Module, file: &str, id: u32) -> Result<ModuleCode, CompileError> {
    let _entry = crate::stack::Entry::new();
    let mut r = Resolver {
        scopes: Vec::new(),
        refs: Vec::new(),
        param_ctx: Vec::new(),
        seq: 0,
        strict_stack: Vec::new(),
        too_deep: false,
        module: Some(id),
        annexb: crate::fxhash::map(),
        has_with: false,
        evals: Vec::new(),
        frozen: 0,
        eval_vars: Vec::new(),
        outer_cache: std::cell::RefCell::new(crate::fxhash::map()),
        ascii: std::cell::OnceCell::new(),
    };
    r.module(m);
    if r.too_deep {
        return Err(CompileError {
            msg: crate::stack::MESSAGE.into(),
            line: 0,
        });
    }
    r.finish();
    let fs = m.func.scope.get() as usize;
    let mut slots = std::collections::HashMap::new();
    for (name, &vi) in r.scopes[fs].names.iter() {
        if let Loc::Env(k) = r.scopes[fs].vars[vi].loc {
            slots.insert(name.to_string(), k);
        }
    }
    // The init code runs first: it flags the dead zones the body's checks
    // were compiled against, so compile it first as well.
    let init = compile_module_init(&r, &m.func, m.source.clone(), file.into())?;
    let code = compile_function(&r, &m.func, m.source.clone(), file.into(), Some(file))?;
    Ok((code, init, slots))
}
