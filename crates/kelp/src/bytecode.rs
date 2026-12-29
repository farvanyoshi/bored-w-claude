//! Bytecode for the stack VM.

use std::rc::Rc;

use crate::ast::FnKind;
use crate::value::{JsStr, Value};

/// Instructions. Operands are indices into the code's constant pool
/// (`c`), function table (`f`), local slots or jump targets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    // constants and stack shuffling
    Undef,
    Null,
    True,
    False,
    Int(i32),
    Const(u32),
    Pop,
    Dup,
    /// a b → a b a b
    Dup2,
    Swap,
    /// a b → a b a
    Over,
    /// a b c → c a b
    Rot3,
    /// a b c d → d a b c
    Rot4,

    // variables
    GetLocal(u32),
    SetLocal(u32),
    /// `i++` with the result unused.
    IncLocal(u32),
    GetEnv(u16, u16),
    SetEnv(u16, u16),
    /// Like `GetLocal`/`GetEnv`, for a binding that may still be in its
    /// temporal dead zone: ReferenceError (naming constant `c`) when it
    /// holds the uninitialised marker.
    GetLocalChk(u32, u32),
    GetEnvChk(u16, u16, u32),
    /// Likewise for stores: the check looks at the old value.
    SetLocalChk(u32, u32),
    SetEnvChk(u16, u16, u32),
    /// Scope entry: mark a local / a slot of the current environment
    /// uninitialised.
    TdzLocal(u32),
    TdzEnv(u16),
    /// Read a global (lexical record, then global object); ReferenceError if missing.
    GetGlobal(u32),
    /// typeof-safe global read (undefined if missing).
    GetGlobalOrUndef(u32),
    /// Assign a global (strict: ReferenceError if undeclared).
    SetGlobal(u32),
    /// Declare a top-level `var` (property of the global object).
    DeclareVar(u32),
    /// A call whose callee is the name `eval`: `[f this args…]`. A direct
    /// eval when `f` is %eval% (the code compiled against eval site
    /// `code.evals[i]`), else an ordinary call.
    CallEval(u16, u32),
    /// Likewise with spread arguments: `[f this array]`.
    CallEvalSpread(u32),
    /// Push an object with a null prototype.
    NewNullObject,
    /// Sloppy eval code at the top level: throw unless global `var` (or,
    /// `true`, function) `c` can be declared.
    EvalCheckGlobal(u32, bool),
    /// Declare global `var` `c` (deletable); `true`: a function, `[v]` → `[]`.
    EvalDeclareGlobal(u32, bool),
    /// B.3.3 in global eval code: declare `c` unless something is in the way.
    EvalDeclareAnnexB(u32),
    /// Sloppy eval code in a function: `[obj]` → `[]`, declaring `var` `c`
    /// on the function's eval-variables object; `true`: `[v obj]` → `[]`,
    /// setting it.
    EvalDeclareObj(u32, bool),
    /// `with`: `[v]` → `[ToObject(v)]`.
    ToObject,
    /// `with` name resolution: `[withObject]` → `[withObject]` and jump
    /// when the object has binding `c` (HasProperty and not blocked by
    /// `@@unscopables`), else `[]`.
    WithBase(u32, u32),
    /// `[base]`: when `base` is a with object, read binding `c` from it
    /// (`[value]`, jump); otherwise pop it and fall through.
    WithGetBase(u32, u32),
    /// Likewise for a call: `[value this]` (this = the object).
    WithGetBaseThis(u32, u32),
    /// `[base v]`: when `base` is a with object, assign binding `c` there
    /// (consumes both, jump); otherwise pop `base` and fall through.
    WithPut(u32, u32),
    /// `[base]`: `delete name`: `[bool]` and jump, or pop and fall through.
    WithDelete(u32, u32),
    /// Annex B.3.3: declare the `var` of a block function at the top level
    /// of a script, unless a lexical binding or a non-extensible global
    /// object is in the way.
    DeclareVarAnnexB(u32),
    /// Annex B.3.3: assign that `var` when the declaration is evaluated
    /// (skipped when it wasn't declared).
    SetVarAnnexB(u32),
    /// Script start: throw unless `c` can be declared lexically.
    CheckGlobalLex(u32),
    /// Declare a script's top-level function `c` (assigned afterwards).
    DeclareFnGlobal(u32),
    /// Declare a top-level let/const/class (u8: 1 = const).
    DeclareLex(u32, u8),
    /// Initialize a top-level lexical binding.
    InitLex(u32),
    DeleteGlobal(u32),
    PushEnv(u16),
    PopEnv,
    /// Replace the current env with a copy (per-iteration bindings).
    CopyEnv,

    // function-level values
    This,
    NewTarget,
    /// Module instantiation: publish the frame's environment as the module's.
    BindModule,
    /// Module body start: use the environment made at instantiation.
    ModuleEnv,
    /// Read import binding `i` of the current module (live).
    GetImport(u32),
    ImportMeta,
    /// `import(specifier)`: pops the specifier, pushes a promise.
    DynamicImport,
    Callee,
    /// Create the arguments object; `true` = unmapped (strict or
    /// non-simple parameters), with a poisoned `callee`.
    CreateArguments(bool),
    /// Array of the arguments from index n on.
    RestArgs(u32),
    /// Run the class field initializer of the current constructor.
    InitFields,

    // objects and arrays
    NewObject(u32),
    NewArray(u32),
    /// arr v → arr
    ArrayPush,
    /// arr iterable → arr
    ArraySpread,
    /// arr → arr (append a hole)
    ArrayHole,
    /// obj → value
    GetProp(u32),
    /// `a.c` of local `a`: → value
    LocalProp(u32, u32),
    /// obj → obj value
    GetPropKeep(u32),
    /// obj val → val
    SetProp(u32),
    /// obj key → value
    GetElem,
    /// obj key → obj value
    GetElemKeep,
    /// obj key val → val
    SetElem,
    DeleteProp(u32),
    DeleteElem,
    /// obj val → obj (enumerable data property, for literals)
    DefineProp(u32),
    /// obj key val → obj
    DefineElem,
    /// obj fn → obj: method (u8: 1 = enumerable (object literal), 0 = class)
    DefineMethod(u32, u8),
    /// obj key fn → obj
    DefineMethodElem(u8),
    /// obj fn → obj (u8: 1 = enumerable)
    DefineGetter(u32, u8),
    DefineSetter(u32, u8),
    /// obj key fn → obj
    DefineGetterElem(u8),
    DefineSetterElem(u8),
    /// obj src → obj (object spread)
    CopyDataProps,
    /// obj proto → obj (`__proto__: x` in a literal)
    SetProtoLit,
    /// src k1..kn → rest-object (object rest in destructuring)
    ObjectRest(u32),
    /// value → value; TypeError if null/undefined (destructuring)
    RequireObjectCoercible,
    ToPropKey,
    /// [obj k] → [obj key]; a nullish obj throws before the key is converted.
    ToPropKeyBase,
    ToStr,
    ToNumeric,
    TemplateObject(u32),
    RegExp(u32, u32),

    // functions and calls
    Closure(u32),
    /// f this a1..an → result
    Call(u16),
    /// f this argsArray → result
    CallSpread,
    /// f placeholder a1..an → object
    New(u16),
    NewSpread,
    SuperCall(u16),
    SuperCallSpread,
    SuperCallForward,
    /// key → value (`super[key]`)
    SuperGetElem,
    SuperGet(u32),
    /// key val → val
    SuperPut,
    /// `[k]` → `[home k]`: the base of `super[k]`, taken before the key is converted.
    SuperRef,
    /// `[arguments]` → `[arguments]`: alias index `.0` to slot `.1` of the
    /// current environment.
    MapArgument(u16, u16),
    /// `[this key value]` → `[this]`: define a class field.
    DefineField,
    /// [ctor proto name fn] → [ctor proto]: a method (0), getter (1) or
    /// setter (2) that every instance gets as a private element.
    PrivateMethod(u8),
    /// [home k] → [home key value].
    SuperRefGet,
    ThrowDeleteSuper,
    Return,

    // classes
    /// [super] → ctor proto (u8: 1 = has heritage)
    Class(u32, u8),
    /// ctor proto fieldsFn → ctor proto
    SetFields,
    /// ctor proto fn → ctor proto (calls fn with this = ctor)
    RunStaticInit,
    /// → symbol (private name)
    NewPrivate(u32),

    // operators
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Exp,
    Neg,
    Plus,
    Not,
    BitNot,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    UShr,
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
    Typeof,
    Inc,
    Dec,

    // control flow
    Jump(u32),
    JumpIfFalse(u32),
    JumpIfTrue(u32),
    /// keep the value when jumping, pop otherwise
    JumpIfFalseKeep(u32),
    JumpIfTrueKeep(u32),
    /// `??`: jump keeping the value if it is not nullish
    JumpIfNotNullishKeep(u32),
    /// optional chaining: if top is nullish, pop it and n more, push undefined, jump
    JumpIfNullishPop(u32, u16),
    /// default values: if top is undefined pop it and fall through, else jump keeping it
    JumpIfNotUndefKeep(u32),
    Throw,
    /// throw a ReferenceError / TypeError naming constant c
    ThrowRef(u32),
    /// Annex B: an assignment to a call expression
    ThrowAssignCall,
    ThrowConst(u32),
    ThrowTypeError(u32),
    EnterTry(u32),
    LeaveTry,

    // iteration
    /// obj → iteratorRecord
    GetIter,
    /// jump to target if Array.prototype[Symbol.iterator] was replaced
    JumpIfNotArrayIter(u32),
    /// rec → rec value, or jump (keeping rec) when done
    IterNext(u32),
    /// rec → rec value (undefined once done)
    IterValue,
    /// rec → rec array
    IterRest,
    /// rec → (closes the iterator unless it is done)
    IterClose,
    /// IteratorClose for the exception or return marker below the record:
    /// errors from `return` are ignored for a throw completion.
    IterCloseThrow,
    /// rec → (no close)
    IterDrop,
    /// obj → forInIterator
    ForInInit,
    /// it → it key, or jump when done
    ForInNext(u32),

    // coroutines
    Yield,
    /// rec value → (delegating yield*): pushes the final result
    YieldStar,
    Await,
    /// async/generator function prologue marker
    GenStart,

    /// `for await` / async `yield*`: `[v]` → `[record]` of v's async iterator
    /// (or its sync iterator when it has no Symbol.asyncIterator).
    GetAsyncIter,
    /// for await step 1: `[rec]` → `[rec x]`: the promise from an async
    /// iterator's next(), or a sync iterator's value (jump when done).
    AsyncForNext(u32),
    /// for await step 2 (after Await): [rec r] → [rec r.value]; jump
    /// (popping r) when r.done. A no-op for sync iterators.
    AsyncForUnwrap(u32),
    /// async `yield*`, forwarding one request: `[rec received mode]` →
    /// `[rec x kind]`. `mode` is how the generator was resumed (0 next,
    /// 1 throw, 2 return); `x` is what to await next, and `kind` says what
    /// to do with the awaited `x` (see `YStarCheck`).
    YStarCall,
    /// async `yield*` after the await: `[rec kind r]` → `[rec value]`; jumps
    /// when the inner iterator is done (and throws the `return` completion
    /// when it finished a forwarded `return`).
    YStarCheck(u32),
    /// async `yield*`: `[rec value]` → yield `value` as is; resumed with
    /// `[rec received mode]`.
    YieldDeleg,
    /// Close an async iterator: `[rec]` → `[p]` (the return() result, or
    /// undefined). With 1: ignore errors and push nothing.
    AsyncIterClose(u8),
    /// `for await` body threw: `[err rec]` → `[err p]` where p is the
    /// return() result (errors ignored); jumps, leaving `[err]`, when the
    /// iterator is already done.
    AsyncIterCloseThrow(u32),
    /// At the start of a `catch` handler in a generator: rethrow the
    /// internal marker that `return()` throws through the generator.
    CatchGuard,
    /// `using` declarations: `[v]` → `[v]`, adding `v` to the resource
    /// list in the local. The `u8` is 0 for `using`, 1 for `await using`.
    UsingAdd(u32, u8),
    /// Leave a scope normally: dispose the local's resources, in reverse.
    Dispose(u32),
    /// A throw completion `[err]` leaves the scope: dispose, then throw
    /// `err` (or an error suppressing it). A generator's return marker is
    /// not an error and is left for the caller to rethrow.
    DisposeErr(u32),
    /// Like `Dispose`, with awaits: `[]` → `[promise]`, or jumps (nothing
    /// pushed) when no `await using` resource needs one.
    DisposeAsync(u32, u32),
    /// Like `DisposeErr`: `[err]` → `[promise]`, or jumps.
    DisposeAsyncErr(u32, u32),
    Debugger,
    Nop,
}

impl Op {
    /// Where the instruction may jump to.
    pub fn target(self) -> Option<u32> {
        match self {
            Op::Jump(t)
            | Op::JumpIfFalse(t)
            | Op::JumpIfTrue(t)
            | Op::JumpIfFalseKeep(t)
            | Op::JumpIfTrueKeep(t)
            | Op::JumpIfNotNullishKeep(t)
            | Op::JumpIfNullishPop(t, _)
            | Op::JumpIfNotUndefKeep(t)
            | Op::JumpIfNotArrayIter(t)
            | Op::WithBase(_, t)
            | Op::WithGetBase(_, t)
            | Op::WithGetBaseThis(_, t)
            | Op::WithPut(_, t)
            | Op::WithDelete(_, t)
            | Op::EnterTry(t)
            | Op::DisposeAsync(_, t)
            | Op::DisposeAsyncErr(_, t)
            | Op::IterNext(t)
            | Op::AsyncForNext(t)
            | Op::AsyncForUnwrap(t)
            | Op::YStarCheck(t)
            | Op::AsyncIterCloseThrow(t)
            | Op::ForInNext(t) => Some(t),
            _ => None,
        }
    }

    /// The same instruction, jumping to `t`; one that doesn't jump as it is.
    pub fn with_target(self, t: u32) -> Op {
        match self {
            Op::Jump(_) => Op::Jump(t),
            Op::JumpIfFalse(_) => Op::JumpIfFalse(t),
            Op::JumpIfTrue(_) => Op::JumpIfTrue(t),
            Op::JumpIfFalseKeep(_) => Op::JumpIfFalseKeep(t),
            Op::JumpIfTrueKeep(_) => Op::JumpIfTrueKeep(t),
            Op::JumpIfNotNullishKeep(_) => Op::JumpIfNotNullishKeep(t),
            Op::JumpIfNullishPop(_, n) => Op::JumpIfNullishPop(t, n),
            Op::JumpIfNotUndefKeep(_) => Op::JumpIfNotUndefKeep(t),
            Op::JumpIfNotArrayIter(_) => Op::JumpIfNotArrayIter(t),
            Op::WithBase(c, _) => Op::WithBase(c, t),
            Op::WithGetBase(c, _) => Op::WithGetBase(c, t),
            Op::WithGetBaseThis(c, _) => Op::WithGetBaseThis(c, t),
            Op::WithPut(c, _) => Op::WithPut(c, t),
            Op::WithDelete(c, _) => Op::WithDelete(c, t),
            Op::EnterTry(_) => Op::EnterTry(t),
            Op::DisposeAsync(s, _) => Op::DisposeAsync(s, t),
            Op::DisposeAsyncErr(s, _) => Op::DisposeAsyncErr(s, t),
            Op::IterNext(_) => Op::IterNext(t),
            Op::AsyncForNext(_) => Op::AsyncForNext(t),
            Op::AsyncForUnwrap(_) => Op::AsyncForUnwrap(t),
            Op::YStarCheck(_) => Op::YStarCheck(t),
            Op::AsyncIterCloseThrow(_) => Op::AsyncIterCloseThrow(t),
            Op::ForInNext(_) => Op::ForInNext(t),
            o => o,
        }
    }
}

/// A template site: cooked strings, raw strings.
#[derive(Debug, Clone)]
pub struct TemplateSite {
    pub cooked: Vec<Option<JsStr>>,
    pub raw: Vec<JsStr>,
}

/// Inline caches allocated lazily when a [`Code`] object first runs.
#[derive(Debug)]
pub struct InlineCaches {
    /// Inline cache for global variable access, one entry per constant
    /// (all sites naming the same global share it). See `Vm::global_ic`.
    pub gcache: Vec<std::cell::Cell<u64>>,
    /// Where property accesses found their key, one entry per constant.
    pub sites: Vec<std::cell::Cell<crate::props_map::Site>>,
    /// How property reads found an inherited key, one entry per constant.
    pub paths: Vec<std::cell::RefCell<crate::props_map::Path>>,
    /// How property writes added their key, one entry per constant.
    pub steps: Vec<std::cell::RefCell<Option<Box<crate::props_map::Step>>>>,
}

/// A compiled function (or script).
#[derive(Debug)]
pub struct Code {
    pub name: JsStr,
    pub ops: Vec<Op>,
    pub consts: Vec<Value>,
    pub funcs: Vec<Rc<Code>>,
    pub templates: Vec<TemplateSite>,
    /// (pc, line) pairs, increasing pc.
    pub lines: Vec<(u32, u32)>,
    /// Formal parameters occupying locals 0..nparams.
    pub nparams: u32,
    /// Function.length.
    pub length: u32,
    pub nlocals: u32,
    pub kind: FnKind,
    pub is_async: bool,
    pub is_gen: bool,
    pub strict: bool,
    /// Keep all arguments (arguments object / rest parameter).
    pub needs_args: bool,
    pub is_script: bool,
    /// Source text and span for Function.prototype.toString.
    pub source: Option<(Rc<str>, usize, usize)>,
    pub file: Rc<str>,
    /// Inline caches, created on first execution so uncalled functions pay nothing.
    pub caches: std::cell::OnceCell<Box<InlineCaches>>,
    /// The module this code belongs to (`Vm::modules` index).
    pub module: Option<u32>,
    /// Direct `eval` call sites (`Op::CallEval`).
    pub evals: Vec<Rc<crate::compiler::EvalSite>>,
    /// Direct eval code (runs in a frame that shares the caller's `this`).
    pub is_eval: bool,
    /// Deferred function body, compiled on first call.
    pub lazy: Option<Box<crate::compiler::LazyFn>>,
}

impl Code {
    #[inline]
    pub fn ic(&self) -> &InlineCaches {
        self.caches.get_or_init(|| {
            let n = self.consts.len();
            Box::new(InlineCaches {
                gcache: (0..n).map(|_| std::cell::Cell::new(0)).collect(),
                sites: vec![Default::default(); n],
                paths: (0..n).map(|_| Default::default()).collect(),
                steps: (0..n).map(|_| Default::default()).collect(),
            })
        })
    }
    pub fn line_at(&self, pc: usize) -> u32 {
        let mut line = 0;
        for &(p, l) in &self.lines {
            if p as usize > pc {
                break;
            }
            line = l;
        }
        line
    }

    pub fn is_constructor(&self) -> bool {
        !self.is_async
            && !self.is_gen
            && matches!(
                self.kind,
                FnKind::Normal | FnKind::ClassCtor | FnKind::DerivedCtor
            )
            && !self.is_script
    }

    pub fn disassemble(&self) -> String {
        let mut out = format!(
            "== {} (params {}, locals {}{}) ==\n",
            self.name,
            self.nparams,
            self.nlocals,
            if self.strict { ", strict" } else { "" }
        );
        for (i, op) in self.ops.iter().enumerate() {
            let extra = match op {
                Op::Const(c)
                | Op::GetProp(c)
                | Op::LocalProp(_, c)
                | Op::SetProp(c)
                | Op::GetPropKeep(c)
                | Op::GetGlobal(c)
                | Op::SetGlobal(c)
                | Op::GetGlobalOrUndef(c) => {
                    format!("  ; {:?}", self.consts.get(*c as usize))
                }
                _ => String::new(),
            };
            out.push_str(&format!("{i:5}  {op:?}{extra}\n"));
        }
        for f in &self.funcs {
            out.push('\n');
            out.push_str(&f.disassemble());
        }
        out
    }
}
