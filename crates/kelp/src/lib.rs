//! # kelp — a JavaScript engine from scratch
//!
//! Source text goes through [`lexer`] → [`parser`] (an [`ast`]) →
//! [`compiler`] (scope analysis and [`bytecode`]) → the [`vm`], a stack
//! machine whose objects live in a garbage-collected arena ([`object`]).
//! The standard library is in [`builtins`] (Rust) and `prelude.js`
//! (self-hosted JavaScript for builtins that take callbacks).
//!
//! ```
//! let mut vm = kelp::Vm::new();
//! let v = vm.eval_script("[1, 2, 3].map(x => x * 2).join()", "example", true).unwrap();
//! assert_eq!(vm.display(&v), "2,4,6");
//! ```
#![forbid(unsafe_code)]

pub mod ast;
pub mod bigint;
pub mod binary;
pub mod builtins;
pub mod bytecode;
pub mod compiler;
pub mod conv;
pub mod early;
pub mod fxhash;
pub mod iter;
pub mod lean;
pub mod lexer;
pub mod module;
pub mod normalize;
pub mod normalize_data;
pub mod numfmt;
pub mod object;
pub mod parser;
pub mod peephole;
pub mod prelude;
pub mod promise;
pub mod props;
pub mod props_map;
pub mod regex;
pub mod regexp;
pub mod stack;
pub mod tzif;
pub mod unicode_data;
pub mod value;
pub mod vm;
pub mod wasm;

pub use object::{HostData, Kind, Object};
pub use value::{JsStr, ObjRef, PropKey, Sym, Value};
pub use vm::{Call, ErrKind, Host, JsResult, NativeFn, Stats, Vm};
