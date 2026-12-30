//! WebAssembly MVP module validator (types, limits, const exprs, and
//! polymorphic structured control flow).

use std::collections::HashSet;

use crate::wasm::types::*;
use crate::wasm::{WasmError, MAX_TABLE_ELEMS, SPEC_MAX_MEM_PAGES};

pub fn validate(m: &mut Module) -> Result<(), WasmError> {
    let total_tables = m.num_imported_tables as usize + m.tables.len();
    if total_tables > 1 {
        return Err(WasmError::compile("multiple tables"));
    }
    let total_memories = m.num_imported_memories as usize + m.memories.len();
    if total_memories > 1 {
        return Err(WasmError::compile("multiple memories"));
    }
    let total_funcs = m.num_imported_funcs as usize + m.funcs.len();
    let total_globals = m.num_imported_globals as usize + m.globals.len();

    // Validate imports.
    for imp in &m.imports {
        match &imp.desc {
            ImportDesc::Func(ti) => {
                if (*ti as usize) >= m.types.len() {
                    return Err(WasmError::compile("unknown type in function import"));
                }
            }
            ImportDesc::Table(tt) => validate_limits(tt.limits, MAX_TABLE_ELEMS)?,
            ImportDesc::Mem(mt) => validate_limits(mt.limits, SPEC_MAX_MEM_PAGES)?,
            ImportDesc::Global(_) => {}
        }
    }

    // Validate defined function type indices.
    for &ti in &m.funcs {
        if (ti as usize) >= m.types.len() {
            return Err(WasmError::compile("unknown type in function declaration"));
        }
    }

    // Validate defined tables and memories.
    for tt in &m.tables {
        validate_limits(tt.limits, MAX_TABLE_ELEMS)?;
    }
    for mt in &m.memories {
        validate_limits(mt.limits, SPEC_MAX_MEM_PAGES)?;
    }

    // Validate globals (const init expressions can only reference immutable imported globals).
    let imported_globals: Vec<GlobalType> = m
        .imports
        .iter()
        .filter_map(|i| match i.desc {
            ImportDesc::Global(g) => Some(g),
            _ => None,
        })
        .collect();
    for g in &m.globals {
        let got = validate_const_expr(g.init, &imported_globals)?;
        if got != g.ty.val_type {
            return Err(WasmError::compile("global initializer type mismatch"));
        }
    }

    // Validate exports (unique names + valid indices).
    let mut export_names = HashSet::new();
    for exp in &m.exports {
        if !export_names.insert(exp.name.as_str()) {
            return Err(WasmError::compile("duplicate export name"));
        }
        match exp.desc {
            ExportDesc::Func(i) if (i as usize) >= total_funcs => {
                return Err(WasmError::compile("unknown function in export"));
            }
            ExportDesc::Table(i) if (i as usize) >= total_tables => {
                return Err(WasmError::compile("unknown table in export"));
            }
            ExportDesc::Mem(i) if (i as usize) >= total_memories => {
                return Err(WasmError::compile("unknown memory in export"));
            }
            ExportDesc::Global(i) if (i as usize) >= total_globals => {
                return Err(WasmError::compile("unknown global in export"));
            }
            _ => {}
        }
    }

    // Validate start function.
    if let Some(si) = m.start {
        let ty = m
            .func_type(si)
            .ok_or_else(|| WasmError::compile("unknown start function"))?;
        if !ty.params.is_empty() || !ty.results.is_empty() {
            return Err(WasmError::compile(
                "start function must have signature [] -> []",
            ));
        }
    }

    // Validate element segments.
    for el in &m.elems {
        if let ElemMode::Active { table_idx, offset } = el.mode {
            if table_idx != 0 || table_idx as usize >= total_tables {
                return Err(WasmError::compile("unknown table in element segment"));
            }
            if validate_const_expr(offset, &imported_globals)? != ValType::I32 {
                return Err(WasmError::compile("element offset must be i32"));
            }
        }
        for &fi in &el.func_idxs {
            if fi as usize >= total_funcs {
                return Err(WasmError::compile("unknown function in element segment"));
            }
        }
    }

    // Validate data segments.
    for d in &m.data {
        if let DataMode::Active { mem_idx, offset } = d.mode {
            if mem_idx != 0 || mem_idx as usize >= total_memories {
                return Err(WasmError::compile("unknown memory in data segment"));
            }
            if validate_const_expr(offset, &imported_globals)? != ValType::I32 {
                return Err(WasmError::compile("data offset must be i32"));
            }
        }
    }

    // Validate function bodies and compute jump targets.
    if m.codes.len() != m.funcs.len() {
        return Err(WasmError::compile(
            "function and code section have inconsistent lengths",
        ));
    }

    let types = m.types.clone();
    let func_types: Vec<u32> = m
        .imports
        .iter()
        .filter_map(|i| match i.desc {
            ImportDesc::Func(ti) => Some(ti),
            _ => None,
        })
        .chain(m.funcs.iter().copied())
        .collect();
    let mut all_globals = imported_globals;
    all_globals.extend(m.globals.iter().map(|g| g.ty));
    let has_mem = total_memories > 0;
    let has_table = total_tables > 0;

    let ctx = Ctx {
        types: &types,
        func_types: &func_types,
        globals: &all_globals,
        has_mem,
        has_table,
        data_count: m.data_count,
        num_elems: m.elems.len(),
    };

    for (idx, body) in m.codes.iter_mut().enumerate() {
        let fty = &ctx.types[m.funcs[idx] as usize];
        validate_body(&ctx, fty, body)?;
    }

    Ok(())
}

fn validate_limits(limits: Limits, max_allowed: u32) -> Result<(), WasmError> {
    if limits.min > max_allowed {
        return Err(WasmError::compile("limit minimum exceeds maximum allowed"));
    }
    if let Some(max) = limits.max {
        if max > max_allowed {
            return Err(WasmError::compile("limit maximum exceeds maximum allowed"));
        }
        if limits.min > max {
            return Err(WasmError::compile(
                "size minimum must not be greater than maximum",
            ));
        }
    }
    Ok(())
}

fn validate_const_expr(expr: ConstExpr, globals: &[GlobalType]) -> Result<ValType, WasmError> {
    match expr {
        ConstExpr::I32(_) => Ok(ValType::I32),
        ConstExpr::I64(_) => Ok(ValType::I64),
        ConstExpr::F32(_) => Ok(ValType::F32),
        ConstExpr::F64(_) => Ok(ValType::F64),
        ConstExpr::GlobalGet(gi) => {
            let gt = globals
                .get(gi as usize)
                .ok_or_else(|| WasmError::compile("unknown global in constant expression"))?;
            if gt.mutable {
                return Err(WasmError::compile(
                    "constant expression required (mutable global)",
                ));
            }
            Ok(gt.val_type)
        }
    }
}

struct Ctx<'a> {
    types: &'a [FuncType],
    func_types: &'a [u32],
    globals: &'a [GlobalType],
    has_mem: bool,
    has_table: bool,
    data_count: Option<u32>,
    num_elems: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FrameKind {
    Block,
    Loop,
    If,
    Else,
    Func,
}

struct CtrlFrame {
    kind: FrameKind,
    params: Box<[ValType]>,
    results: Box<[ValType]>,
    height: usize,
    unreachable: bool,
    start_pc: usize,
    else_pc: Option<usize>,
}

impl CtrlFrame {
    fn label_types(&self) -> &[ValType] {
        match self.kind {
            FrameKind::Loop => &self.params,
            _ => &self.results,
        }
    }
}

struct Validator {
    vals: Vec<Option<ValType>>, // None = polymorphic unknown type
    ctrls: Vec<CtrlFrame>,
}

impl Validator {
    fn push_val(&mut self, ty: ValType) {
        self.vals.push(Some(ty));
    }

    fn pop_any(&mut self) -> Result<Option<ValType>, WasmError> {
        let top = self
            .ctrls
            .last()
            .ok_or_else(|| WasmError::compile("empty control stack"))?;
        if self.vals.len() == top.height {
            if top.unreachable {
                return Ok(None);
            }
            return Err(WasmError::compile("type mismatch: stack underflow"));
        }
        Ok(self.vals.pop().unwrap())
    }

    fn pop_val(&mut self, expected: ValType) -> Result<(), WasmError> {
        match self.pop_any()? {
            None => Ok(()),
            Some(actual) if actual == expected => Ok(()),
            Some(actual) => Err(WasmError::compile(format!(
                "type mismatch: expected {}, got {}",
                expected.name(),
                actual.name()
            ))),
        }
    }

    fn pop_vals(&mut self, expected: &[ValType]) -> Result<(), WasmError> {
        for &ty in expected.iter().rev() {
            self.pop_val(ty)?;
        }
        Ok(())
    }

    fn push_vals(&mut self, tys: &[ValType]) {
        for &t in tys {
            self.push_val(t);
        }
    }

    fn push_ctrl(
        &mut self,
        kind: FrameKind,
        params: Box<[ValType]>,
        results: Box<[ValType]>,
        start_pc: usize,
    ) {
        self.ctrls.push(CtrlFrame {
            kind,
            params,
            results,
            height: self.vals.len(),
            unreachable: false,
            start_pc,
            else_pc: None,
        });
    }

    fn pop_ctrl(&mut self) -> Result<CtrlFrame, WasmError> {
        let frame = self
            .ctrls
            .last()
            .ok_or_else(|| WasmError::compile("empty control stack"))?;
        let results = frame.results.clone();
        let height = frame.height;
        self.pop_vals(&results)?;
        if self.vals.len() != height {
            return Err(WasmError::compile(
                "type mismatch: values left on stack at block end",
            ));
        }
        Ok(self.ctrls.pop().unwrap())
    }

    fn unreachable(&mut self) -> Result<(), WasmError> {
        let top = self
            .ctrls
            .last_mut()
            .ok_or_else(|| WasmError::compile("empty control stack"))?;
        self.vals.truncate(top.height);
        top.unreachable = true;
        Ok(())
    }

    fn label_types(&self, depth: u32) -> Result<&[ValType], WasmError> {
        let idx = self
            .ctrls
            .len()
            .checked_sub(1 + depth as usize)
            .ok_or_else(|| WasmError::compile("unknown label"))?;
        Ok(self.ctrls[idx].label_types())
    }
}

fn block_sig(
    bt: BlockType,
    types: &[FuncType],
) -> Result<(Box<[ValType]>, Box<[ValType]>), WasmError> {
    match bt {
        BlockType::Empty => Ok((Box::new([]), Box::new([]))),
        BlockType::Val(t) => Ok((Box::new([]), Box::new([t]))),
        BlockType::TypeIdx(ti) => {
            let ft = types
                .get(ti as usize)
                .ok_or_else(|| WasmError::compile("unknown type in block"))?;
            Ok((ft.params.clone(), ft.results.clone()))
        }
    }
}

fn validate_body(ctx: &Ctx, fty: &FuncType, body: &mut FuncBody) -> Result<(), WasmError> {
    let mut locals: Vec<ValType> = Vec::with_capacity(fty.params.len() + body.locals.len());
    locals.extend_from_slice(&fty.params);
    locals.extend_from_slice(&body.locals);

    let mut v = Validator {
        vals: Vec::new(),
        ctrls: Vec::new(),
    };
    v.push_ctrl(FrameKind::Func, Box::new([]), fty.results.clone(), 0);

    let code_len = body.code.len();
    body.targets.clear();
    body.targets.resize(code_len, 0);
    body.if_ends.clear();

    for pc in 0..code_len {
        let instr = &body.code[pc];
        match instr {
            Instr::Unreachable => v.unreachable()?,
            Instr::Nop => {}
            Instr::Block(bt) => {
                let (params, results) = block_sig(*bt, ctx.types)?;
                v.pop_vals(&params)?;
                v.push_ctrl(FrameKind::Block, params, results, pc);
                let pushed = v.ctrls.last().unwrap().params.clone();
                v.push_vals(&pushed);
            }
            Instr::Loop(bt) => {
                let (params, results) = block_sig(*bt, ctx.types)?;
                v.pop_vals(&params)?;
                v.push_ctrl(FrameKind::Loop, params, results, pc);
                let pushed = v.ctrls.last().unwrap().params.clone();
                v.push_vals(&pushed);
            }
            Instr::If(bt) => {
                v.pop_val(ValType::I32)?;
                let (params, results) = block_sig(*bt, ctx.types)?;
                v.pop_vals(&params)?;
                v.push_ctrl(FrameKind::If, params, results, pc);
                let pushed = v.ctrls.last().unwrap().params.clone();
                v.push_vals(&pushed);
            }
            Instr::Else => {
                let frame = v.pop_ctrl()?;
                if frame.kind != FrameKind::If {
                    return Err(WasmError::compile("else without matching if"));
                }
                body.targets[frame.start_pc] = pc as u32;
                let params = frame.params.clone();
                v.push_ctrl(FrameKind::Else, frame.params, frame.results, frame.start_pc);
                if let Some(top) = v.ctrls.last_mut() {
                    top.else_pc = Some(pc);
                }
                v.push_vals(&params);
            }
            Instr::End => {
                let frame = v.pop_ctrl()?;
                match frame.kind {
                    FrameKind::Block | FrameKind::Loop => {
                        body.targets[frame.start_pc] = pc as u32;
                    }
                    FrameKind::If => {
                        // If without else must preserve its input stack type.
                        if frame.params != frame.results {
                            return Err(WasmError::compile(
                                "type mismatch: if without else parameter/result mismatch",
                            ));
                        }
                        body.targets[frame.start_pc] = pc as u32;
                        body.if_ends.push((frame.start_pc as u32, pc as u32));
                    }
                    FrameKind::Else => {
                        if let Some(else_pc) = frame.else_pc {
                            body.targets[else_pc] = pc as u32;
                        }
                        body.if_ends.push((frame.start_pc as u32, pc as u32));
                    }
                    FrameKind::Func => {
                        if pc + 1 != code_len {
                            return Err(WasmError::compile("trailing instructions after end"));
                        }
                    }
                }
                v.push_vals(&frame.results);
            }
            Instr::Br(d) => {
                let lt = v.label_types(*d)?.to_vec();
                v.pop_vals(&lt)?;
                v.unreachable()?;
            }
            Instr::BrIf(d) => {
                v.pop_val(ValType::I32)?;
                let lt = v.label_types(*d)?.to_vec();
                v.pop_vals(&lt)?;
                v.push_vals(&lt);
            }
            Instr::BrTable(bt) => {
                v.pop_val(ValType::I32)?;
                let def_ty = v.label_types(bt.default)?.to_vec();
                for &t in &bt.targets {
                    if v.label_types(t)? != def_ty.as_slice() {
                        return Err(WasmError::compile("br_table target type mismatch"));
                    }
                }
                v.pop_vals(&def_ty)?;
                v.unreachable()?;
            }
            Instr::Return => {
                v.pop_vals(&fty.results)?;
                v.unreachable()?;
            }
            Instr::Call(fi) => {
                let ti = *ctx
                    .func_types
                    .get(*fi as usize)
                    .ok_or_else(|| WasmError::compile("unknown function in call"))?;
                let ty = &ctx.types[ti as usize];
                for &p in ty.params.iter().rev() {
                    v.pop_val(p)?;
                }
                for &r in &ty.results {
                    v.push_val(r);
                }
            }
            Instr::CallIndirect(ti) => {
                if !ctx.has_table {
                    return Err(WasmError::compile("unknown table in call_indirect"));
                }
                let ty = ctx
                    .types
                    .get(*ti as usize)
                    .ok_or_else(|| WasmError::compile("unknown type in call_indirect"))?;
                v.pop_val(ValType::I32)?;
                for &p in ty.params.iter().rev() {
                    v.pop_val(p)?;
                }
                for &r in &ty.results {
                    v.push_val(r);
                }
            }
            Instr::Drop => {
                v.pop_any()?;
            }
            Instr::Select => {
                v.pop_val(ValType::I32)?;
                let t2 = v.pop_any()?;
                let t1 = v.pop_any()?;
                match (t1, t2) {
                    (Some(a), Some(b)) if a == b => v.push_val(a),
                    (Some(a), None) => v.push_val(a),
                    (None, Some(b)) => v.push_val(b),
                    (None, None) => v.vals.push(None),
                    (Some(_), Some(_)) => {
                        return Err(WasmError::compile("select operand type mismatch"));
                    }
                }
            }
            Instr::LocalGet(i) => {
                let ty = *locals
                    .get(*i as usize)
                    .ok_or_else(|| WasmError::compile("unknown local"))?;
                v.push_val(ty);
            }
            Instr::LocalSet(i) => {
                let ty = *locals
                    .get(*i as usize)
                    .ok_or_else(|| WasmError::compile("unknown local"))?;
                v.pop_val(ty)?;
            }
            Instr::LocalTee(i) => {
                let ty = *locals
                    .get(*i as usize)
                    .ok_or_else(|| WasmError::compile("unknown local"))?;
                v.pop_val(ty)?;
                v.push_val(ty);
            }
            Instr::GlobalGet(i) => {
                let gt = ctx
                    .globals
                    .get(*i as usize)
                    .ok_or_else(|| WasmError::compile("unknown global"))?;
                v.push_val(gt.val_type);
            }
            Instr::GlobalSet(i) => {
                let gt = ctx
                    .globals
                    .get(*i as usize)
                    .ok_or_else(|| WasmError::compile("unknown global"))?;
                if !gt.mutable {
                    return Err(WasmError::compile("global is immutable"));
                }
                v.pop_val(gt.val_type)?;
            }
            Instr::Mem(mop, arg) => {
                if !ctx.has_mem {
                    return Err(WasmError::compile("unknown memory"));
                }
                if arg.align > mop.natural_align() {
                    return Err(WasmError::compile(
                        "alignment must not be larger than natural",
                    ));
                }
                if mop.is_store() {
                    v.pop_val(mop.val_type())?;
                    v.pop_val(ValType::I32)?;
                } else {
                    v.pop_val(ValType::I32)?;
                    v.push_val(mop.val_type());
                }
            }
            Instr::MemorySize => {
                if !ctx.has_mem {
                    return Err(WasmError::compile("unknown memory"));
                }
                v.push_val(ValType::I32);
            }
            Instr::MemoryGrow => {
                if !ctx.has_mem {
                    return Err(WasmError::compile("unknown memory"));
                }
                v.pop_val(ValType::I32)?;
                v.push_val(ValType::I32);
            }
            Instr::I32Const(_) => v.push_val(ValType::I32),
            Instr::I64Const(_) => v.push_val(ValType::I64),
            Instr::F32Const(_) => v.push_val(ValType::F32),
            Instr::F64Const(_) => v.push_val(ValType::F64),

            Instr::I32Eqz => unop(&mut v, ValType::I32, ValType::I32)?,
            Instr::I32Eq
            | Instr::I32Ne
            | Instr::I32LtS
            | Instr::I32LtU
            | Instr::I32GtS
            | Instr::I32GtU
            | Instr::I32LeS
            | Instr::I32LeU
            | Instr::I32GeS
            | Instr::I32GeU => binop(&mut v, ValType::I32, ValType::I32)?,
            Instr::I32Clz | Instr::I32Ctz | Instr::I32Popcnt => {
                unop(&mut v, ValType::I32, ValType::I32)?
            }
            Instr::I32Add
            | Instr::I32Sub
            | Instr::I32Mul
            | Instr::I32DivS
            | Instr::I32DivU
            | Instr::I32RemS
            | Instr::I32RemU
            | Instr::I32And
            | Instr::I32Or
            | Instr::I32Xor
            | Instr::I32Shl
            | Instr::I32ShrS
            | Instr::I32ShrU
            | Instr::I32Rotl
            | Instr::I32Rotr => binop(&mut v, ValType::I32, ValType::I32)?,

            Instr::I64Eqz => unop(&mut v, ValType::I64, ValType::I32)?,
            Instr::I64Eq
            | Instr::I64Ne
            | Instr::I64LtS
            | Instr::I64LtU
            | Instr::I64GtS
            | Instr::I64GtU
            | Instr::I64LeS
            | Instr::I64LeU
            | Instr::I64GeS
            | Instr::I64GeU => binop(&mut v, ValType::I64, ValType::I32)?,
            Instr::I64Clz | Instr::I64Ctz | Instr::I64Popcnt => {
                unop(&mut v, ValType::I64, ValType::I64)?
            }
            Instr::I64Add
            | Instr::I64Sub
            | Instr::I64Mul
            | Instr::I64DivS
            | Instr::I64DivU
            | Instr::I64RemS
            | Instr::I64RemU
            | Instr::I64And
            | Instr::I64Or
            | Instr::I64Xor
            | Instr::I64Shl
            | Instr::I64ShrS
            | Instr::I64ShrU
            | Instr::I64Rotl
            | Instr::I64Rotr => binop(&mut v, ValType::I64, ValType::I64)?,

            Instr::F32Eq
            | Instr::F32Ne
            | Instr::F32Lt
            | Instr::F32Gt
            | Instr::F32Le
            | Instr::F32Ge => binop(&mut v, ValType::F32, ValType::I32)?,
            Instr::F32Abs
            | Instr::F32Neg
            | Instr::F32Ceil
            | Instr::F32Floor
            | Instr::F32Trunc
            | Instr::F32Nearest
            | Instr::F32Sqrt => unop(&mut v, ValType::F32, ValType::F32)?,
            Instr::F32Add
            | Instr::F32Sub
            | Instr::F32Mul
            | Instr::F32Div
            | Instr::F32Min
            | Instr::F32Max
            | Instr::F32Copysign => binop(&mut v, ValType::F32, ValType::F32)?,

            Instr::F64Eq
            | Instr::F64Ne
            | Instr::F64Lt
            | Instr::F64Gt
            | Instr::F64Le
            | Instr::F64Ge => binop(&mut v, ValType::F64, ValType::I32)?,
            Instr::F64Abs
            | Instr::F64Neg
            | Instr::F64Ceil
            | Instr::F64Floor
            | Instr::F64Trunc
            | Instr::F64Nearest
            | Instr::F64Sqrt => unop(&mut v, ValType::F64, ValType::F64)?,
            Instr::F64Add
            | Instr::F64Sub
            | Instr::F64Mul
            | Instr::F64Div
            | Instr::F64Min
            | Instr::F64Max
            | Instr::F64Copysign => binop(&mut v, ValType::F64, ValType::F64)?,

            Instr::I32WrapI64 => unop(&mut v, ValType::I64, ValType::I32)?,
            Instr::I32TruncF32S | Instr::I32TruncF32U => unop(&mut v, ValType::F32, ValType::I32)?,
            Instr::I32TruncF64S | Instr::I32TruncF64U => unop(&mut v, ValType::F64, ValType::I32)?,
            Instr::I64ExtendI32S | Instr::I64ExtendI32U => {
                unop(&mut v, ValType::I32, ValType::I64)?
            }
            Instr::I64TruncF32S | Instr::I64TruncF32U => unop(&mut v, ValType::F32, ValType::I64)?,
            Instr::I64TruncF64S | Instr::I64TruncF64U => unop(&mut v, ValType::F64, ValType::I64)?,
            Instr::F32ConvertI32S | Instr::F32ConvertI32U => {
                unop(&mut v, ValType::I32, ValType::F32)?
            }
            Instr::F32ConvertI64S | Instr::F32ConvertI64U => {
                unop(&mut v, ValType::I64, ValType::F32)?
            }
            Instr::F32DemoteF64 => unop(&mut v, ValType::F64, ValType::F32)?,
            Instr::F64ConvertI32S | Instr::F64ConvertI32U => {
                unop(&mut v, ValType::I32, ValType::F64)?
            }
            Instr::F64ConvertI64S | Instr::F64ConvertI64U => {
                unop(&mut v, ValType::I64, ValType::F64)?
            }
            Instr::F64PromoteF32 => unop(&mut v, ValType::F32, ValType::F64)?,
            Instr::I32ReinterpretF32 => unop(&mut v, ValType::F32, ValType::I32)?,
            Instr::I64ReinterpretF64 => unop(&mut v, ValType::F64, ValType::I64)?,
            Instr::F32ReinterpretI32 => unop(&mut v, ValType::I32, ValType::F32)?,
            Instr::F64ReinterpretI64 => unop(&mut v, ValType::I64, ValType::F64)?,
            Instr::I32Extend8S | Instr::I32Extend16S => unop(&mut v, ValType::I32, ValType::I32)?,
            Instr::I64Extend8S | Instr::I64Extend16S | Instr::I64Extend32S => {
                unop(&mut v, ValType::I64, ValType::I64)?
            }
            Instr::I32TruncSatF32S | Instr::I32TruncSatF32U => {
                unop(&mut v, ValType::F32, ValType::I32)?
            }
            Instr::I32TruncSatF64S | Instr::I32TruncSatF64U => {
                unop(&mut v, ValType::F64, ValType::I32)?
            }
            Instr::I64TruncSatF32S | Instr::I64TruncSatF32U => {
                unop(&mut v, ValType::F32, ValType::I64)?
            }
            Instr::I64TruncSatF64S | Instr::I64TruncSatF64U => {
                unop(&mut v, ValType::F64, ValType::I64)?
            }
            Instr::MemoryInit(di) => {
                if !ctx.has_mem {
                    return Err(WasmError::compile("unknown memory"));
                }
                let dc = ctx
                    .data_count
                    .ok_or_else(|| WasmError::compile("data count section required"))?;
                if *di >= dc {
                    return Err(WasmError::compile("unknown data segment"));
                }
                for _ in 0..3 {
                    v.pop_val(ValType::I32)?;
                }
            }
            Instr::DataDrop(di) => {
                let dc = ctx
                    .data_count
                    .ok_or_else(|| WasmError::compile("data count section required"))?;
                if *di >= dc {
                    return Err(WasmError::compile("unknown data segment"));
                }
            }
            Instr::MemoryCopy | Instr::MemoryFill => {
                if !ctx.has_mem {
                    return Err(WasmError::compile("unknown memory"));
                }
                for _ in 0..3 {
                    v.pop_val(ValType::I32)?;
                }
            }
            Instr::TableInit(ei) => {
                if !ctx.has_table {
                    return Err(WasmError::compile("unknown table"));
                }
                if (*ei as usize) >= ctx.num_elems {
                    return Err(WasmError::compile("unknown elem segment"));
                }
                for _ in 0..3 {
                    v.pop_val(ValType::I32)?;
                }
            }
            Instr::ElemDrop(ei) => {
                if (*ei as usize) >= ctx.num_elems {
                    return Err(WasmError::compile("unknown elem segment"));
                }
            }
            Instr::TableCopy => {
                if !ctx.has_table {
                    return Err(WasmError::compile("unknown table"));
                }
                for _ in 0..3 {
                    v.pop_val(ValType::I32)?;
                }
            }
        }
    }

    if !v.ctrls.is_empty() {
        return Err(WasmError::compile("unclosed block in function body"));
    }
    Ok(())
}

#[inline]
fn unop(v: &mut Validator, arg: ValType, res: ValType) -> Result<(), WasmError> {
    v.pop_val(arg)?;
    v.push_val(res);
    Ok(())
}

#[inline]
fn binop(v: &mut Validator, arg: ValType, res: ValType) -> Result<(), WasmError> {
    v.pop_val(arg)?;
    v.pop_val(arg)?;
    v.push_val(res);
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::wasm::parse_and_validate;

    fn header() -> Vec<u8> {
        vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00]
    }

    fn section(id: u8, payload: &[u8]) -> Vec<u8> {
        let mut v = vec![id, payload.len() as u8];
        v.extend_from_slice(payload);
        v
    }

    #[test]
    fn validates_minimal_and_add_module() {
        let mut m = header();
        assert!(parse_and_validate(&m).is_ok());

        // (func (export "add") (param i32 i32) (result i32) local.get 0 local.get 1 i32.add)
        m.extend(section(1, &[1, 0x60, 2, 0x7F, 0x7F, 1, 0x7F]));
        m.extend(section(3, &[1, 0]));
        m.extend(section(7, &[1, 3, b'a', b'd', b'd', 0, 0]));
        let body = [0, 0x20, 0, 0x20, 1, 0x6A, 0x0B];
        let mut code = vec![1, body.len() as u8];
        code.extend_from_slice(&body);
        m.extend(section(10, &code));

        let parsed = parse_and_validate(&m).unwrap();
        assert_eq!(parsed.exports.len(), 1);
        assert_eq!(parsed.codes[0].code.len(), 4);
    }

    #[test]
    fn validates_if_else_and_polymorphic_stack() {
        let mut m = header();
        m.extend(section(1, &[1, 0x60, 1, 0x7F, 1, 0x7F]));
        m.extend(section(3, &[1, 0]));
        // if (result i32) unreachable else i32.const 42 end
        let body = [
            0, // 0 local groups
            0x20, 0, // local.get 0
            0x04, 0x7F, // if (result i32)
            0x00, // unreachable (polymorphic)
            0x05, // else
            0x41, 42,   // i32.const 42
            0x0B, // end
            0x0B, // end
        ];
        let mut code = vec![1, body.len() as u8];
        code.extend_from_slice(&body);
        m.extend(section(10, &code));

        let parsed = parse_and_validate(&m).unwrap();
        // If at pc=1 jumps to Else at pc=3; Else jumps to End at pc=5.
        assert_eq!(parsed.codes[0].targets[1], 3);
        assert_eq!(parsed.codes[0].targets[3], 5);
        assert_eq!(parsed.codes[0].if_ends, vec![(1, 5)]);
    }

    #[test]
    fn rejects_hostile_and_invalid_modules() {
        // Bad magic / version
        assert!(parse_and_validate(b"nope\x01\0\0\0").is_err());
        assert!(parse_and_validate(b"\0asm\x02\0\0\0").is_err());

        // Overlong / overflowing LEB128 count in type section
        let mut m = header();
        m.extend(section(1, &[0xFF, 0xFF, 0xFF, 0xFF, 0x7F]));
        assert!(parse_and_validate(&m).is_err());

        // Duplicate section
        let mut m = header();
        m.extend(section(1, &[0]));
        m.extend(section(1, &[0]));
        assert!(parse_and_validate(&m).is_err());

        // Out-of-order section
        let mut m = header();
        m.extend(section(3, &[0]));
        m.extend(section(1, &[0]));
        assert!(parse_and_validate(&m).is_err());

        // Invalid UTF-8 export name
        let mut m = header();
        m.extend(section(7, &[1, 1, 0xFF, 0, 0]));
        assert!(parse_and_validate(&m).is_err());

        // Alignment larger than natural alignment (i32.load align=3 > 2)
        let mut m = header();
        m.extend(section(1, &[1, 0x60, 0, 1, 0x7F]));
        m.extend(section(3, &[1, 0]));
        m.extend(section(5, &[1, 0, 1]));
        let body = [0, 0x41, 0, 0x28, 3, 0, 0x0B];
        let mut code = vec![1, body.len() as u8];
        code.extend_from_slice(&body);
        m.extend(section(10, &code));
        assert!(parse_and_validate(&m).is_err());

        // Memory access with no memory declared
        let mut m = header();
        m.extend(section(1, &[1, 0x60, 0, 1, 0x7F]));
        m.extend(section(3, &[1, 0]));
        let body = [0, 0x41, 0, 0x28, 2, 0, 0x0B];
        let mut code = vec![1, body.len() as u8];
        code.extend_from_slice(&body);
        m.extend(section(10, &code));
        assert!(parse_and_validate(&m).is_err());

        // Stack type mismatch (i64 passed to i32.add)
        let mut m = header();
        m.extend(section(1, &[1, 0x60, 0, 1, 0x7F]));
        m.extend(section(3, &[1, 0]));
        let body = [0, 0x42, 1, 0x41, 2, 0x6A, 0x0B];
        let mut code = vec![1, body.len() as u8];
        code.extend_from_slice(&body);
        m.extend(section(10, &code));
        assert!(parse_and_validate(&m).is_err());

        // Duplicate export name
        let mut m = header();
        m.extend(section(1, &[1, 0x60, 0, 0]));
        m.extend(section(3, &[1, 0]));
        m.extend(section(7, &[2, 1, b'f', 0, 0, 1, b'f', 0, 0]));
        let body = [0, 0x0B];
        let mut code = vec![1, body.len() as u8];
        code.extend_from_slice(&body);
        m.extend(section(10, &code));
        assert!(parse_and_validate(&m).is_err());

        // Start function with non-empty signature
        let mut m = header();
        m.extend(section(1, &[1, 0x60, 0, 1, 0x7F]));
        m.extend(section(3, &[1, 0]));
        m.extend(section(8, &[0]));
        let body = [0, 0x41, 0, 0x0B];
        let mut code = vec![1, body.len() as u8];
        code.extend_from_slice(&body);
        m.extend(section(10, &code));
        assert!(parse_and_validate(&m).is_err());

        // Unmatched else
        let mut m = header();
        m.extend(section(1, &[1, 0x60, 0, 0]));
        m.extend(section(3, &[1, 0]));
        let body = [0, 0x05, 0x0B];
        let mut code = vec![1, body.len() as u8];
        code.extend_from_slice(&body);
        m.extend(section(10, &code));
        assert!(parse_and_validate(&m).is_err());

        // If without else returning a value
        let mut m = header();
        m.extend(section(1, &[1, 0x60, 0, 1, 0x7F]));
        m.extend(section(3, &[1, 0]));
        let body = [0, 0x41, 1, 0x04, 0x7F, 0x41, 2, 0x0B, 0x0B];
        let mut code = vec![1, body.len() as u8];
        code.extend_from_slice(&body);
        m.extend(section(10, &code));
        assert!(parse_and_validate(&m).is_err());

        // Memory min > max
        let mut m = header();
        m.extend(section(5, &[1, 1, 5, 2]));
        assert!(parse_and_validate(&m).is_err());

        // Mutable global in constant expression
        let mut m = header();
        m.extend(section(2, &[1, 1, b'm', 1, b'g', 3, 0x7F, 1]));
        m.extend(section(6, &[1, 0x7F, 0, 0x23, 0, 0x0B]));
        assert!(parse_and_validate(&m).is_err());
    }
}
