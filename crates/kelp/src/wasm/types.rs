//! WebAssembly MVP core types and decoded instruction representation.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ValType {
    I32,
    I64,
    F32,
    F64,
}

impl ValType {
    pub fn from_byte(b: u8) -> Option<ValType> {
        match b {
            0x7F => Some(ValType::I32),
            0x7E => Some(ValType::I64),
            0x7D => Some(ValType::F32),
            0x7C => Some(ValType::F64),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            ValType::I32 => "i32",
            ValType::I64 => "i64",
            ValType::F32 => "f32",
            ValType::F64 => "f64",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockType {
    Empty,
    Val(ValType),
    TypeIdx(u32),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FuncType {
    pub params: Box<[ValType]>,
    pub results: Box<[ValType]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub min: u32,
    pub max: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TableType {
    pub limits: Limits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemType {
    pub limits: Limits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlobalType {
    pub val_type: ValType,
    pub mutable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportDesc {
    Func(u32),
    Table(TableType),
    Mem(MemType),
    Global(GlobalType),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Import {
    pub module: String,
    pub name: String,
    pub desc: ImportDesc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportDesc {
    Func(u32),
    Table(u32),
    Mem(u32),
    Global(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Export {
    pub name: String,
    pub desc: ExportDesc,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ConstExpr {
    I32(i32),
    I64(i64),
    F32(u32),
    F64(u64),
    GlobalGet(u32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlobalDef {
    pub ty: GlobalType,
    pub init: ConstExpr,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ElemMode {
    Active { table_idx: u32, offset: ConstExpr },
    Passive,
    Declarative,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ElemSegment {
    pub mode: ElemMode,
    pub func_idxs: Vec<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DataMode {
    Active { mem_idx: u32, offset: ConstExpr },
    Passive,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DataSegment {
    pub mode: DataMode,
    pub data: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemArg {
    pub align: u32,
    pub offset: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BrTable {
    pub targets: Box<[u32]>,
    pub default: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FuncBody {
    /// Declared local variable types (excluding parameters).
    pub locals: Vec<ValType>,
    pub code: Vec<Instr>,
    /// Jump targets populated by the validator:
    /// - For `Block`/`Loop`/`If`, the index of the matching `End` (or `Else` for `If`).
    /// - For `Else`, the index of the matching `End`.
    pub targets: Vec<u32>,
    /// For `If`, index of matching `End` (separate from `targets` which points to `Else` when present).
    pub if_ends: Vec<(u32, u32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemOp {
    I32Load,
    I64Load,
    F32Load,
    F64Load,
    I32Load8S,
    I32Load8U,
    I32Load16S,
    I32Load16U,
    I64Load8S,
    I64Load8U,
    I64Load16S,
    I64Load16U,
    I64Load32S,
    I64Load32U,
    I32Store,
    I64Store,
    F32Store,
    F64Store,
    I32Store8,
    I32Store16,
    I64Store8,
    I64Store16,
    I64Store32,
}

impl MemOp {
    /// Natural alignment log2 (and byte width = `1 << natural_align()`).
    pub fn natural_align(self) -> u32 {
        match self {
            MemOp::I32Load8S | MemOp::I32Load8U | MemOp::I64Load8S | MemOp::I64Load8U => 0,
            MemOp::I32Store8 | MemOp::I64Store8 => 0,
            MemOp::I32Load16S | MemOp::I32Load16U | MemOp::I64Load16S | MemOp::I64Load16U => 1,
            MemOp::I32Store16 | MemOp::I64Store16 => 1,
            MemOp::I32Load | MemOp::F32Load | MemOp::I64Load32S | MemOp::I64Load32U => 2,
            MemOp::I32Store | MemOp::F32Store | MemOp::I64Store32 => 2,
            MemOp::I64Load | MemOp::F64Load | MemOp::I64Store | MemOp::F64Store => 3,
        }
    }

    pub fn val_type(self) -> ValType {
        match self {
            MemOp::I32Load
            | MemOp::I32Load8S
            | MemOp::I32Load8U
            | MemOp::I32Load16S
            | MemOp::I32Load16U
            | MemOp::I32Store
            | MemOp::I32Store8
            | MemOp::I32Store16 => ValType::I32,
            MemOp::I64Load
            | MemOp::I64Load8S
            | MemOp::I64Load8U
            | MemOp::I64Load16S
            | MemOp::I64Load16U
            | MemOp::I64Load32S
            | MemOp::I64Load32U
            | MemOp::I64Store
            | MemOp::I64Store8
            | MemOp::I64Store16
            | MemOp::I64Store32 => ValType::I64,
            MemOp::F32Load | MemOp::F32Store => ValType::F32,
            MemOp::F64Load | MemOp::F64Store => ValType::F64,
        }
    }

    pub fn is_store(self) -> bool {
        matches!(
            self,
            MemOp::I32Store
                | MemOp::I64Store
                | MemOp::F32Store
                | MemOp::F64Store
                | MemOp::I32Store8
                | MemOp::I32Store16
                | MemOp::I64Store8
                | MemOp::I64Store16
                | MemOp::I64Store32
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Instr {
    // Control
    Unreachable,
    Nop,
    Block(BlockType),
    Loop(BlockType),
    If(BlockType),
    Else,
    End,
    Br(u32),
    BrIf(u32),
    BrTable(Box<BrTable>),
    Return,
    Call(u32),
    CallIndirect(u32),

    // Parametric
    Drop,
    Select,

    // Variables
    LocalGet(u32),
    LocalSet(u32),
    LocalTee(u32),
    GlobalGet(u32),
    GlobalSet(u32),

    // Memory
    Mem(MemOp, MemArg),
    MemorySize,
    MemoryGrow,

    // Constants (floats stored as raw bit patterns to preserve NaN payloads)
    I32Const(i32),
    I64Const(i64),
    F32Const(u32),
    F64Const(u64),

    // Numeric (i32)
    I32Eqz,
    I32Eq,
    I32Ne,
    I32LtS,
    I32LtU,
    I32GtS,
    I32GtU,
    I32LeS,
    I32LeU,
    I32GeS,
    I32GeU,
    I32Clz,
    I32Ctz,
    I32Popcnt,
    I32Add,
    I32Sub,
    I32Mul,
    I32DivS,
    I32DivU,
    I32RemS,
    I32RemU,
    I32And,
    I32Or,
    I32Xor,
    I32Shl,
    I32ShrS,
    I32ShrU,
    I32Rotl,
    I32Rotr,

    // Numeric (i64)
    I64Eqz,
    I64Eq,
    I64Ne,
    I64LtS,
    I64LtU,
    I64GtS,
    I64GtU,
    I64LeS,
    I64LeU,
    I64GeS,
    I64GeU,
    I64Clz,
    I64Ctz,
    I64Popcnt,
    I64Add,
    I64Sub,
    I64Mul,
    I64DivS,
    I64DivU,
    I64RemS,
    I64RemU,
    I64And,
    I64Or,
    I64Xor,
    I64Shl,
    I64ShrS,
    I64ShrU,
    I64Rotl,
    I64Rotr,

    // Numeric (f32)
    F32Eq,
    F32Ne,
    F32Lt,
    F32Gt,
    F32Le,
    F32Ge,
    F32Abs,
    F32Neg,
    F32Ceil,
    F32Floor,
    F32Trunc,
    F32Nearest,
    F32Sqrt,
    F32Add,
    F32Sub,
    F32Mul,
    F32Div,
    F32Min,
    F32Max,
    F32Copysign,

    // Numeric (f64)
    F64Eq,
    F64Ne,
    F64Lt,
    F64Gt,
    F64Le,
    F64Ge,
    F64Abs,
    F64Neg,
    F64Ceil,
    F64Floor,
    F64Trunc,
    F64Nearest,
    F64Sqrt,
    F64Add,
    F64Sub,
    F64Mul,
    F64Div,
    F64Min,
    F64Max,
    F64Copysign,

    // Conversions
    I32WrapI64,
    I32TruncF32S,
    I32TruncF32U,
    I32TruncF64S,
    I32TruncF64U,
    I64ExtendI32S,
    I64ExtendI32U,
    I64TruncF32S,
    I64TruncF32U,
    I64TruncF64S,
    I64TruncF64U,
    F32ConvertI32S,
    F32ConvertI32U,
    F32ConvertI64S,
    F32ConvertI64U,
    F32DemoteF64,
    F64ConvertI32S,
    F64ConvertI32U,
    F64ConvertI64S,
    F64ConvertI64U,
    F64PromoteF32,
    I32ReinterpretF32,
    I64ReinterpretF64,
    F32ReinterpretI32,
    F64ReinterpretI64,
    // Sign-extension ops (0xC0..=0xC4)
    I32Extend8S,
    I32Extend16S,
    I64Extend8S,
    I64Extend16S,
    I64Extend32S,
    // Non-trapping (saturating) float-to-int conversions (0xFC 0x00..=0x07)
    I32TruncSatF32S,
    I32TruncSatF32U,
    I32TruncSatF64S,
    I32TruncSatF64U,
    I64TruncSatF32S,
    I64TruncSatF32U,
    I64TruncSatF64S,
    I64TruncSatF64U,
    // Bulk memory & table ops (0xFC 0x08..=0x0E)
    MemoryInit(u32),
    DataDrop(u32),
    MemoryCopy,
    MemoryFill,
    TableInit(u32),
    ElemDrop(u32),
    TableCopy,
}

#[derive(Clone, Debug, Default)]
pub struct Module {
    pub types: Vec<FuncType>,
    pub imports: Vec<Import>,
    /// Type indices for defined functions (after imported functions).
    pub funcs: Vec<u32>,
    pub tables: Vec<TableType>,
    pub memories: Vec<MemType>,
    pub globals: Vec<GlobalDef>,
    pub exports: Vec<Export>,
    pub start: Option<u32>,
    pub elems: Vec<ElemSegment>,
    pub data_count: Option<u32>,
    pub codes: Vec<FuncBody>,
    pub data: Vec<DataSegment>,
    /// Total imported counts cached for fast index lookup.
    pub num_imported_funcs: u32,
    pub num_imported_tables: u32,
    pub num_imported_memories: u32,
    pub num_imported_globals: u32,
}

impl Module {
    pub fn func_type_idx(&self, func_idx: u32) -> Option<u32> {
        let mut cur = 0u32;
        for imp in &self.imports {
            if let ImportDesc::Func(ti) = imp.desc {
                if cur == func_idx {
                    return Some(ti);
                }
                cur += 1;
            }
        }
        let local_idx = func_idx.checked_sub(cur)? as usize;
        self.funcs.get(local_idx).copied()
    }

    pub fn func_type(&self, func_idx: u32) -> Option<&FuncType> {
        let ti = self.func_type_idx(func_idx)? as usize;
        self.types.get(ti)
    }

    pub fn global_type(&self, global_idx: u32) -> Option<GlobalType> {
        let mut cur = 0u32;
        for imp in &self.imports {
            if let ImportDesc::Global(gt) = imp.desc {
                if cur == global_idx {
                    return Some(gt);
                }
                cur += 1;
            }
        }
        let local_idx = global_idx.checked_sub(cur)? as usize;
        self.globals.get(local_idx).map(|g| g.ty)
    }

    pub fn has_memory(&self) -> bool {
        self.num_imported_memories > 0 || !self.memories.is_empty()
    }

    pub fn has_table(&self) -> bool {
        self.num_imported_tables > 0 || !self.tables.is_empty()
    }
}
