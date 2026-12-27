//! Abstract syntax tree. Nodes that open a scope carry a [`ScopeCell`]
//! filled in by the resolver (`compiler::scope`) and read by code
//! generation.

use std::cell::Cell;
use std::rc::Rc;

pub type Name = Rc<str>;
pub type Str16 = Rc<[u16]>;
pub type ScopeCell = Cell<u32>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VarKind {
    Var,
    Let,
    Const,
    /// `using x = v`: a `const` whose value is disposed when the scope exits.
    Using,
    /// `await using x = v`: like `Using`, but disposal awaits.
    AwaitUsing,
}

impl VarKind {
    /// Immutable bindings (`const`, `using`, `await using`).
    pub fn is_const(self) -> bool {
        matches!(self, VarKind::Const | VarKind::Using | VarKind::AwaitUsing)
    }

    pub fn is_using(self) -> bool {
        matches!(self, VarKind::Using | VarKind::AwaitUsing)
    }
}

#[derive(Debug)]
pub struct Block {
    pub body: Vec<Stmt>,
    pub scope: ScopeCell,
}

#[derive(Debug)]
pub struct Declarator {
    pub target: Pattern,
    pub init: Option<Expr>,
}

#[derive(Debug)]
pub enum ForInit {
    Var(VarKind, Vec<Declarator>),
    Expr(Expr),
}

#[derive(Debug)]
pub enum ForLeft {
    Decl(VarKind, Pattern),
    Target(Pattern),
}

#[derive(Debug)]
pub struct Case {
    pub test: Option<Expr>,
    pub body: Vec<Stmt>,
}

#[derive(Debug)]
pub enum Stmt {
    Expr(Expr, u32),
    Var(VarKind, Vec<Declarator>, u32),
    Function(Rc<Function>),
    Class(Rc<Class>),
    Return(Option<Expr>, u32),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    Block(Block),
    For {
        init: Option<ForInit>,
        test: Option<Expr>,
        update: Option<Expr>,
        body: Box<Stmt>,
        scope: ScopeCell,
    },
    ForIn {
        left: ForLeft,
        right: Expr,
        body: Box<Stmt>,
        scope: ScopeCell,
        /// `let`/`const` heads: the scope `right` is evaluated in (the
        /// loop's names, uninitialised).
        head_scope: ScopeCell,
    },
    ForOf {
        left: ForLeft,
        right: Expr,
        body: Box<Stmt>,
        scope: ScopeCell,
        head_scope: ScopeCell,
        is_await: bool,
    },
    While(Expr, Box<Stmt>),
    DoWhile(Box<Stmt>, Expr),
    Break(Option<Name>, u32),
    Continue(Option<Name>, u32),
    Throw(Expr, u32),
    Try {
        block: Block,
        param: Option<Pattern>,
        handler: Option<Block>,
        finalizer: Option<Block>,
        catch_scope: ScopeCell,
    },
    Switch {
        disc: Expr,
        cases: Vec<Case>,
        scope: ScopeCell,
    },
    Labeled(Name, Box<Stmt>),
    /// `with (obj) body` (sloppy mode only). `scope` holds the hidden
    /// binding of the object.
    With {
        obj: Expr,
        body: Box<Stmt>,
        scope: ScopeCell,
    },
    /// Inside synthesized class field initializers: define `key` on `this`.
    Field(PropName, Option<Expr>, u32),
    Empty,
    Debugger,
}

#[derive(Debug)]
pub enum Pattern {
    Ident(Name, u32),
    /// An assignment target like `a.b` or `a[i]` (assignment patterns only).
    Member(Box<Expr>),
    Object {
        props: Vec<PatProp>,
        rest: Option<Box<Pattern>>,
    },
    Array {
        elems: Vec<Option<PatElem>>,
        rest: Option<Box<Pattern>>,
    },
}

#[derive(Debug)]
pub struct PatElem {
    pub target: Pattern,
    pub default: Option<Expr>,
}

#[derive(Debug)]
pub struct PatProp {
    pub key: PropName,
    pub target: Pattern,
    pub default: Option<Expr>,
}

#[derive(Debug, Clone)]
pub enum PropName {
    Ident(Name),
    Str(Str16),
    Num(f64),
    Computed(Rc<Expr>),
    Private(Name),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Plus,
    Not,
    BitNot,
    Typeof,
    Void,
    Delete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Exp,
    Shl,
    Shr,
    UShr,
    BitAnd,
    BitOr,
    BitXor,
    Eq,
    Ne,
    StrictEq,
    StrictNe,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    InstanceOf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogOp {
    And,
    Or,
    Nullish,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssignOp {
    Assign,
    Op(BinOp),
    Logical(LogOp),
}

#[derive(Debug)]
pub struct ArrElem {
    pub expr: Expr,
    pub spread: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropKind {
    Init,
    Shorthand,
    Get,
    Set,
    Method,
    Spread,
}

#[derive(Debug)]
pub struct ObjProp {
    pub kind: PropKind,
    pub key: PropName,
    pub value: Expr,
}

#[derive(Debug)]
pub enum MemberProp {
    Name(Name),
    Computed(Box<Expr>),
    Private(Name),
}

#[derive(Debug)]
pub enum Expr {
    Num(f64),
    /// A BigInt literal, in decimal.
    BigInt(Rc<str>),
    Str(Str16),
    Template {
        quasis: Vec<Str16>,
        exprs: Vec<Expr>,
    },
    Tagged {
        tag: Box<Expr>,
        cooked: Vec<Option<Str16>>,
        raw: Vec<Name>,
        exprs: Vec<Expr>,
        site: u32,
    },
    Regex(Name, Name),
    Ident(Name, u32),
    This(u32),
    Null,
    Bool(bool),
    Array(Vec<Option<ArrElem>>),
    Object(Vec<ObjProp>),
    Function(Rc<Function>),
    Class(Rc<Class>),
    Unary(UnOp, Box<Expr>),
    Update {
        inc: bool,
        prefix: bool,
        target: Box<Expr>,
    },
    Binary(BinOp, Box<Expr>, Box<Expr>),
    Logical(LogOp, Box<Expr>, Box<Expr>),
    Assign {
        op: AssignOp,
        target: Box<Pattern>,
        value: Box<Expr>,
    },
    Cond(Box<Expr>, Box<Expr>, Box<Expr>),
    Call {
        callee: Box<Expr>,
        args: Vec<ArrElem>,
        optional: bool,
        line: u32,
    },
    New {
        callee: Box<Expr>,
        args: Vec<ArrElem>,
        line: u32,
    },
    Member {
        obj: Box<Expr>,
        prop: MemberProp,
        optional: bool,
    },
    /// The end of an optional chain (`a?.b.c`): short-circuits to undefined.
    OptChain(Box<Expr>),
    SuperMember(MemberProp),
    SuperCall(Vec<ArrElem>, u32),
    /// Default derived constructor `super(...args)` forwarding raw args without `@@iterator`.
    SuperCallForward(u32),
    Seq(Vec<Expr>),
    Yield {
        arg: Option<Box<Expr>>,
        delegate: bool,
    },
    Await(Box<Expr>),
    NewTarget,
    /// `import(specifier, options)`.
    Import(Box<Expr>, Option<Box<Expr>>),
    /// `import.meta`.
    ImportMeta,
    Paren(Box<Expr>),
    /// `#x in obj`
    PrivateIn(Name, Box<Expr>),
    /// Placeholder for a shorthand `{a = 1}` that must become a pattern.
    CoverInit(Name, Box<Expr>, u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FnKind {
    Normal,
    Arrow,
    Method,
    Getter,
    Setter,
    ClassCtor,
    DerivedCtor,
    /// Synthesized class field initializer (instance or static).
    FieldInit,
}

#[derive(Debug)]
pub struct Function {
    pub name: Option<Name>,
    pub params: Vec<PatElem>,
    pub rest: Option<Pattern>,
    pub body: Vec<Stmt>,
    pub kind: FnKind,
    pub is_async: bool,
    pub is_gen: bool,
    pub strict: bool,
    pub scope: ScopeCell,
    /// Source span (character offsets) for Function.prototype.toString.
    pub span: (usize, usize),
    pub line: u32,
    /// A function expression whose name binds inside the function.
    pub named_expr: bool,
    /// For class constructors: the class's instance field initializer.
    pub fields: Option<Rc<Function>>,
}

impl Function {
    pub fn simple_params(&self) -> bool {
        self.rest.is_none()
            && self
                .params
                .iter()
                .all(|p| p.default.is_none() && matches!(p.target, Pattern::Ident(..)))
    }
    pub fn is_arrow(&self) -> bool {
        self.kind == FnKind::Arrow
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberKind {
    Method,
    Getter,
    Setter,
}

#[derive(Debug)]
pub struct ClassMember {
    pub key: PropName,
    pub kind: MemberKind,
    pub is_static: bool,
    pub func: Rc<Function>,
}

#[derive(Debug)]
pub struct Class {
    pub name: Option<Name>,
    pub extends: Option<Expr>,
    pub ctor: Rc<Function>,
    pub members: Vec<ClassMember>,
    /// Static fields and static blocks, in order (runs with this = class).
    pub static_init: Option<Rc<Function>>,
    /// Private names declared by the class body.
    pub privates: Vec<Name>,
    /// Computed field keys, evaluated once at class definition time (in
    /// source order with the members) into hidden class-scope bindings that
    /// the field initializers read.
    pub field_keys: Vec<FieldKey>,
    pub scope: ScopeCell,
    pub span: (usize, usize),
}

/// `[expr] = …` in a class body: `expr` runs before member `before`
/// (an index into `Class::members`) and is stored in binding `name`.
#[derive(Debug)]
pub struct FieldKey {
    pub before: usize,
    pub name: Name,
    pub expr: Rc<Expr>,
}

#[derive(Debug)]
pub struct Program {
    pub body: Vec<Stmt>,
    pub strict: bool,
    pub scope: ScopeCell,
    pub source: Rc<str>,
}

/// What an import binds: an export by name, or the module namespace.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ImportName {
    Name(String),
    Namespace,
}

/// `import x from "m"`, `import {a as b} from "m"`, `import * as ns from "m"`.
#[derive(Debug, Clone)]
pub struct ImportEntry {
    pub specifier: String,
    pub name: ImportName,
    pub local: Name,
}

#[derive(Debug, Clone)]
pub enum ExportEntry {
    /// A binding of this module exported as `exported`.
    Local { local: Name, exported: String },
    /// `export {a as b} from "m"`, `export * as ns from "m"`.
    Indirect {
        specifier: String,
        name: ImportName,
        exported: String,
    },
    /// `export * from "m"`.
    Star { specifier: String },
}

/// A module request: the specifier and its `type` import attribute ("" or "json").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleRequest {
    pub specifier: String,
    pub kind: String,
}

/// A parsed ES module: its body runs as a function (async when it uses
/// top-level `await`).
#[derive(Debug)]
pub struct Module {
    pub func: Rc<Function>,
    pub imports: Vec<ImportEntry>,
    pub exports: Vec<ExportEntry>,
    pub requests: Vec<ModuleRequest>,
    pub source: Rc<str>,
}
