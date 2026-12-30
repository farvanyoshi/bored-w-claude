//! Pure-Rust WebAssembly core interpreter (no JIT, `#![forbid(unsafe_code)]`).
//!
//! Every `.wasm` binary is treated as hostile: decoding enforces strict
//! LEB128/UTF-8/section bounds and caps, validation checks all types and
//! structured control flow before execution, and runtime execution enforces
//! bounds-checked memory/table accesses, memory/call-depth/stack/step limits.

pub mod decode;
pub mod exec;
pub mod types;
pub mod validate;

/// Hard caps to bound parsing, validation, and execution of hostile modules.
pub const MAX_MODULE_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_TYPES: usize = 10_000;
pub const MAX_IMPORTS: usize = 10_000;
pub const MAX_FUNCS: usize = 50_000;
pub const MAX_TABLES: usize = 1;
pub const MAX_MEMORIES: usize = 1;
pub const MAX_GLOBALS: usize = 10_000;
pub const MAX_EXPORTS: usize = 10_000;
pub const MAX_ELEMS: usize = 100_000;
pub const MAX_DATA_SEGS: usize = 100_000;
pub const MAX_LOCALS: usize = 50_000;
pub const MAX_FUNC_INSTRS: usize = 250_000;
pub const MAX_BR_TABLE: usize = 100_000;

/// Spec limit for 32-bit linear memory (65,536 * 64 KiB = 4 GiB).
pub const SPEC_MAX_MEM_PAGES: u32 = 65_536;
/// Runtime allocation cap for linear memory (1,024 pages = 64 MiB).
pub const MAX_RUNTIME_MEM_PAGES: u32 = 1024;
/// Spec / runtime cap for funcref tables.
pub const MAX_TABLE_ELEMS: u32 = 100_000;
/// Maximum WebAssembly call frame nesting depth.
pub const MAX_CALL_DEPTH: usize = 512;
/// Maximum operand value stack depth.
pub const MAX_VALUE_STACK: usize = 65_536;
/// Default instruction step budget per JS -> Wasm invocation.
pub const MAX_STEPS: u64 = 50_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmErrKind {
    Compile,
    Link,
    Runtime,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WasmError {
    pub kind: WasmErrKind,
    pub message: String,
}

impl WasmError {
    pub fn compile(msg: impl Into<String>) -> Self {
        Self {
            kind: WasmErrKind::Compile,
            message: msg.into(),
        }
    }
    pub fn link(msg: impl Into<String>) -> Self {
        Self {
            kind: WasmErrKind::Link,
            message: msg.into(),
        }
    }
    pub fn runtime(msg: impl Into<String>) -> Self {
        Self {
            kind: WasmErrKind::Runtime,
            message: msg.into(),
        }
    }
}

impl std::fmt::Display for WasmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

/// Decode and fully validate a WebAssembly binary module.
pub fn parse_and_validate(bytes: &[u8]) -> Result<types::Module, WasmError> {
    let mut module = decode::decode(bytes)?;
    validate::validate(&mut module)?;
    Ok(module)
}
