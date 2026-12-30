//! Strict WebAssembly MVP binary decoder.

use crate::wasm::types::*;
use crate::wasm::{
    WasmError, MAX_BR_TABLE, MAX_DATA_SEGS, MAX_ELEMS, MAX_EXPORTS, MAX_FUNCS, MAX_FUNC_INSTRS,
    MAX_GLOBALS, MAX_IMPORTS, MAX_LOCALS, MAX_MEMORIES, MAX_MODULE_BYTES, MAX_TABLES, MAX_TYPES,
};

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn is_empty(&self) -> bool {
        self.pos >= self.data.len()
    }

    fn byte(&mut self) -> Result<u8, WasmError> {
        let b = *self
            .data
            .get(self.pos)
            .ok_or_else(|| WasmError::compile("unexpected end of section or file"))?;
        self.pos += 1;
        Ok(b)
    }

    fn slice(&mut self, len: usize) -> Result<&'a [u8], WasmError> {
        let end = self
            .pos
            .checked_add(len)
            .filter(|&e| e <= self.data.len())
            .ok_or_else(|| WasmError::compile("unexpected end of section or file"))?;
        let s = &self.data[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn u32_leb(&mut self) -> Result<u32, WasmError> {
        let mut res = 0u32;
        let mut shift = 0u32;
        for i in 0..5 {
            let b = self.byte()?;
            if i == 4 && (b & 0xF0) != 0 {
                return Err(WasmError::compile("integer representation too long"));
            }
            res |= u32::from(b & 0x7F) << shift;
            if b & 0x80 == 0 {
                return Ok(res);
            }
            shift += 7;
        }
        Err(WasmError::compile("integer representation too long"))
    }

    fn i32_leb(&mut self) -> Result<i32, WasmError> {
        let mut res = 0i32;
        let mut shift = 0u32;
        for i in 0..5 {
            let b = self.byte()?;
            if i == 4 {
                // Top unused bits must all match sign bit (bit 3).
                let high = b & 0xF8;
                let sign = b & 0x08;
                if (sign == 0 && high != 0) || (sign != 0 && high != 0x78) {
                    return Err(WasmError::compile("integer too large"));
                }
            }
            res |= i32::from(b & 0x7F) << shift;
            shift += 7;
            if b & 0x80 == 0 {
                if shift < 32 && (b & 0x40) != 0 {
                    res |= !0i32 << shift;
                }
                return Ok(res);
            }
        }
        Err(WasmError::compile("integer representation too long"))
    }

    fn i64_leb(&mut self) -> Result<i64, WasmError> {
        let mut res = 0i64;
        let mut shift = 0u32;
        for i in 0..10 {
            let b = self.byte()?;
            if i == 9 {
                let high = b & 0xFE;
                let sign = b & 0x01;
                if (sign == 0 && high != 0) || (sign != 0 && high != 0x7E) {
                    return Err(WasmError::compile("integer too large"));
                }
            }
            res |= i64::from(b & 0x7F) << shift;
            shift += 7;
            if b & 0x80 == 0 {
                if shift < 64 && (b & 0x40) != 0 {
                    res |= !0i64 << shift;
                }
                return Ok(res);
            }
        }
        Err(WasmError::compile("integer representation too long"))
    }

    fn f32_bits(&mut self) -> Result<u32, WasmError> {
        let s = self.slice(4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }

    fn f64_bits(&mut self) -> Result<u64, WasmError> {
        let s = self.slice(8)?;
        Ok(u64::from_le_bytes([
            s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
        ]))
    }

    fn name(&mut self) -> Result<String, WasmError> {
        let len = self.u32_leb()? as usize;
        let bytes = self.slice(len)?;
        std::str::from_utf8(bytes)
            .map(String::from)
            .map_err(|_| WasmError::compile("invalid UTF-8 encoding"))
    }

    fn val_type(&mut self) -> Result<ValType, WasmError> {
        let b = self.byte()?;
        ValType::from_byte(b).ok_or_else(|| WasmError::compile("invalid value type"))
    }

    fn s33_leb(&mut self) -> Result<i64, WasmError> {
        let mut res = 0i64;
        let mut shift = 0u32;
        for i in 0..5 {
            let b = self.byte()?;
            if i == 4 {
                // 33 bits fit in 5 bytes (35 bits): bits 5..=6 must match sign bit 4.
                let high = b & 0x60;
                let sign = b & 0x10;
                if (sign == 0 && high != 0) || (sign != 0 && high != 0x60) {
                    return Err(WasmError::compile("integer too large"));
                }
            }
            res |= i64::from(b & 0x7F) << shift;
            shift += 7;
            if b & 0x80 == 0 {
                if shift < 64 && (b & 0x40) != 0 {
                    res |= !0i64 << shift;
                }
                return Ok(res);
            }
        }
        Err(WasmError::compile("integer representation too long"))
    }

    fn block_type(&mut self) -> Result<BlockType, WasmError> {
        let v = self.s33_leb()?;
        match v {
            -64 => Ok(BlockType::Empty),
            -1 => Ok(BlockType::Val(ValType::I32)),
            -2 => Ok(BlockType::Val(ValType::I64)),
            -3 => Ok(BlockType::Val(ValType::F32)),
            -4 => Ok(BlockType::Val(ValType::F64)),
            0..=0xFFFF_FFFF => Ok(BlockType::TypeIdx(v as u32)),
            _ => Err(WasmError::compile("invalid block type")),
        }
    }

    fn limits(&mut self) -> Result<Limits, WasmError> {
        let flags = self.byte()?;
        match flags {
            0x00 => Ok(Limits {
                min: self.u32_leb()?,
                max: None,
            }),
            0x01 => Ok(Limits {
                min: self.u32_leb()?,
                max: Some(self.u32_leb()?),
            }),
            _ => Err(WasmError::compile("invalid limits flag")),
        }
    }

    fn table_type(&mut self) -> Result<TableType, WasmError> {
        let elem = self.byte()?;
        if elem != 0x70 {
            return Err(WasmError::compile("invalid table element type"));
        }
        Ok(TableType {
            limits: self.limits()?,
        })
    }

    fn mem_type(&mut self) -> Result<MemType, WasmError> {
        Ok(MemType {
            limits: self.limits()?,
        })
    }

    fn global_type(&mut self) -> Result<GlobalType, WasmError> {
        let val_type = self.val_type()?;
        let mut_b = self.byte()?;
        let mutable = match mut_b {
            0x00 => false,
            0x01 => true,
            _ => return Err(WasmError::compile("invalid mutability byte")),
        };
        Ok(GlobalType { val_type, mutable })
    }

    fn mem_arg(&mut self) -> Result<MemArg, WasmError> {
        let align = self.u32_leb()?;
        let offset = self.u32_leb()?;
        Ok(MemArg { align, offset })
    }

    fn count(&mut self, max: usize, what: &str) -> Result<usize, WasmError> {
        let n = self.u32_leb()? as usize;
        if n > max {
            return Err(WasmError::compile(format!("{what} count exceeds limit")));
        }
        Ok(n)
    }

    fn const_expr(&mut self) -> Result<ConstExpr, WasmError> {
        let op = self.byte()?;
        let expr = match op {
            0x41 => ConstExpr::I32(self.i32_leb()?),
            0x42 => ConstExpr::I64(self.i64_leb()?),
            0x43 => ConstExpr::F32(self.f32_bits()?),
            0x44 => ConstExpr::F64(self.f64_bits()?),
            0x23 => ConstExpr::GlobalGet(self.u32_leb()?),
            _ => return Err(WasmError::compile("constant expression required")),
        };
        let end = self.byte()?;
        if end != 0x0B {
            return Err(WasmError::compile(
                "constant expression must terminate with end",
            ));
        }
        Ok(expr)
    }
}

fn section_order(id: u8) -> Option<u8> {
    match id {
        1..=9 => Some(id),
        12 => Some(10),
        10 => Some(11),
        11 => Some(12),
        _ => None,
    }
}

pub fn decode(bytes: &[u8]) -> Result<Module, WasmError> {
    if bytes.len() > MAX_MODULE_BYTES {
        return Err(WasmError::compile("module exceeds size limit"));
    }
    let mut r = Reader::new(bytes);
    if r.slice(4)? != b"\0asm" {
        return Err(WasmError::compile("magic header not detected"));
    }
    if r.slice(4)? != [0x01, 0x00, 0x00, 0x00] {
        return Err(WasmError::compile("unknown binary version"));
    }

    let mut module = Module::default();
    let mut last_order = 0u8;
    let mut seen_code = false;
    let mut num_func_decls = 0usize;

    while !r.is_empty() {
        let id = r.byte()?;
        let size = r.u32_leb()? as usize;
        let payload = r.slice(size)?;
        let mut s = Reader::new(payload);

        if id == 0 {
            // Custom section: must start with a valid UTF-8 name.
            let _name = s.name()?;
            continue;
        }
        let Some(order) = section_order(id) else {
            return Err(WasmError::compile("invalid section id"));
        };
        if order <= last_order {
            return Err(WasmError::compile("junk after last section"));
        }
        last_order = order;

        match id {
            1 => decode_types(&mut s, &mut module)?,
            2 => decode_imports(&mut s, &mut module)?,
            3 => {
                decode_funcs(&mut s, &mut module)?;
                num_func_decls = module.funcs.len();
            }
            4 => decode_tables(&mut s, &mut module)?,
            5 => decode_memories(&mut s, &mut module)?,
            6 => decode_globals(&mut s, &mut module)?,
            7 => decode_exports(&mut s, &mut module)?,
            8 => module.start = Some(s.u32_leb()?),
            9 => decode_elems(&mut s, &mut module)?,
            10 => {
                seen_code = true;
                decode_code(&mut s, &mut module)?;
            }
            11 => decode_data(&mut s, &mut module)?,
            12 => {
                let dc = s.count(MAX_DATA_SEGS, "data count")? as u32;
                module.data_count = Some(dc);
            }
            _ => unreachable!(),
        }

        if !s.is_empty() {
            return Err(WasmError::compile("section size mismatch"));
        }
    }

    if seen_code && module.codes.len() != num_func_decls {
        return Err(WasmError::compile(
            "function and code section have inconsistent lengths",
        ));
    }
    if !seen_code && num_func_decls != 0 {
        return Err(WasmError::compile(
            "function and code section have inconsistent lengths",
        ));
    }
    if let Some(dc) = module.data_count {
        if dc as usize != module.data.len() {
            return Err(WasmError::compile(
                "data count and data section have inconsistent lengths",
            ));
        }
    }
    Ok(module)
}

fn decode_types(s: &mut Reader, m: &mut Module) -> Result<(), WasmError> {
    let n = s.count(MAX_TYPES, "type")?;
    m.types.reserve(n.min(64));
    for _ in 0..n {
        if s.byte()? != 0x60 {
            return Err(WasmError::compile("expected function type tag 0x60"));
        }
        let np = s.count(MAX_LOCALS, "param")?;
        let mut params = Vec::with_capacity(np.min(64));
        for _ in 0..np {
            params.push(s.val_type()?);
        }
        let nr = s.count(MAX_LOCALS, "result")?;
        let mut results = Vec::with_capacity(nr.min(64));
        for _ in 0..nr {
            results.push(s.val_type()?);
        }
        m.types.push(FuncType {
            params: params.into_boxed_slice(),
            results: results.into_boxed_slice(),
        });
    }
    Ok(())
}

fn decode_imports(s: &mut Reader, m: &mut Module) -> Result<(), WasmError> {
    let n = s.count(MAX_IMPORTS, "import")?;
    m.imports.reserve(n.min(64));
    for _ in 0..n {
        let module = s.name()?;
        let name = s.name()?;
        let desc = match s.byte()? {
            0x00 => {
                m.num_imported_funcs = m
                    .num_imported_funcs
                    .checked_add(1)
                    .ok_or_else(|| WasmError::compile("too many imported functions"))?;
                ImportDesc::Func(s.u32_leb()?)
            }
            0x01 => {
                m.num_imported_tables = m
                    .num_imported_tables
                    .checked_add(1)
                    .ok_or_else(|| WasmError::compile("too many imported tables"))?;
                ImportDesc::Table(s.table_type()?)
            }
            0x02 => {
                m.num_imported_memories = m
                    .num_imported_memories
                    .checked_add(1)
                    .ok_or_else(|| WasmError::compile("too many imported memories"))?;
                ImportDesc::Mem(s.mem_type()?)
            }
            0x03 => {
                m.num_imported_globals = m
                    .num_imported_globals
                    .checked_add(1)
                    .ok_or_else(|| WasmError::compile("too many imported globals"))?;
                ImportDesc::Global(s.global_type()?)
            }
            _ => return Err(WasmError::compile("invalid import descriptor kind")),
        };
        m.imports.push(Import { module, name, desc });
    }
    Ok(())
}

fn decode_funcs(s: &mut Reader, m: &mut Module) -> Result<(), WasmError> {
    let n = s.count(MAX_FUNCS, "function")?;
    m.funcs.reserve(n.min(64));
    for _ in 0..n {
        m.funcs.push(s.u32_leb()?);
    }
    Ok(())
}

fn decode_tables(s: &mut Reader, m: &mut Module) -> Result<(), WasmError> {
    let n = s.count(MAX_TABLES, "table")?;
    for _ in 0..n {
        m.tables.push(s.table_type()?);
    }
    Ok(())
}

fn decode_memories(s: &mut Reader, m: &mut Module) -> Result<(), WasmError> {
    let n = s.count(MAX_MEMORIES, "memory")?;
    for _ in 0..n {
        m.memories.push(s.mem_type()?);
    }
    Ok(())
}

fn decode_globals(s: &mut Reader, m: &mut Module) -> Result<(), WasmError> {
    let n = s.count(MAX_GLOBALS, "global")?;
    m.globals.reserve(n.min(64));
    for _ in 0..n {
        let ty = s.global_type()?;
        let init = s.const_expr()?;
        m.globals.push(GlobalDef { ty, init });
    }
    Ok(())
}

fn decode_exports(s: &mut Reader, m: &mut Module) -> Result<(), WasmError> {
    let n = s.count(MAX_EXPORTS, "export")?;
    m.exports.reserve(n.min(64));
    for _ in 0..n {
        let name = s.name()?;
        let desc = match s.byte()? {
            0x00 => ExportDesc::Func(s.u32_leb()?),
            0x01 => ExportDesc::Table(s.u32_leb()?),
            0x02 => ExportDesc::Mem(s.u32_leb()?),
            0x03 => ExportDesc::Global(s.u32_leb()?),
            _ => return Err(WasmError::compile("invalid export descriptor kind")),
        };
        m.exports.push(Export { name, desc });
    }
    Ok(())
}

fn decode_elems(s: &mut Reader, m: &mut Module) -> Result<(), WasmError> {
    let n = s.count(MAX_ELEMS, "element")?;
    m.elems.reserve(n.min(64));
    for _ in 0..n {
        let flags = s.u32_leb()?;
        let mode = match flags {
            0 => ElemMode::Active {
                table_idx: 0,
                offset: s.const_expr()?,
            },
            1 => {
                if s.byte()? != 0x00 {
                    return Err(WasmError::compile("invalid element kind"));
                }
                ElemMode::Passive
            }
            2 => {
                let table_idx = s.u32_leb()?;
                let offset = s.const_expr()?;
                if s.byte()? != 0x00 {
                    return Err(WasmError::compile("invalid element kind"));
                }
                ElemMode::Active { table_idx, offset }
            }
            3 => {
                if s.byte()? != 0x00 {
                    return Err(WasmError::compile("invalid element kind"));
                }
                ElemMode::Declarative
            }
            _ => return Err(WasmError::compile("invalid element segment flag")),
        };
        let nf = s.count(MAX_FUNCS, "element function")?;
        let mut func_idxs = Vec::with_capacity(nf.min(64));
        for _ in 0..nf {
            func_idxs.push(s.u32_leb()?);
        }
        m.elems.push(ElemSegment { mode, func_idxs });
    }
    Ok(())
}

fn decode_code(s: &mut Reader, m: &mut Module) -> Result<(), WasmError> {
    let n = s.count(MAX_FUNCS, "code")?;
    if n != m.funcs.len() {
        return Err(WasmError::compile(
            "function and code section have inconsistent lengths",
        ));
    }
    m.codes.reserve(n.min(64));
    for _ in 0..n {
        let body_size = s.u32_leb()? as usize;
        let body_bytes = s.slice(body_size)?;
        let mut b = Reader::new(body_bytes);

        let ng = b.count(MAX_LOCALS, "local group")?;
        let mut locals = Vec::new();
        for _ in 0..ng {
            let cnt = b.u32_leb()? as usize;
            let ty = b.val_type()?;
            if locals.len().saturating_add(cnt) > MAX_LOCALS {
                return Err(WasmError::compile("too many locals"));
            }
            locals.resize(locals.len() + cnt, ty);
        }

        let mut code = Vec::new();
        let mut depth = 1usize; // Implicit function block
        while !b.is_empty() {
            if code.len() >= MAX_FUNC_INSTRS {
                return Err(WasmError::compile(
                    "function body exceeds instruction limit",
                ));
            }
            let instr = decode_instr(&mut b)?;
            match instr {
                Instr::Block(_) | Instr::Loop(_) | Instr::If(_) => {
                    depth = depth
                        .checked_add(1)
                        .ok_or_else(|| WasmError::compile("control nesting overflow"))?;
                }
                Instr::End => {
                    depth -= 1;
                    code.push(instr);
                    if depth == 0 {
                        break;
                    }
                    continue;
                }
                _ => {}
            }
            code.push(instr);
        }
        if depth != 0 || !b.is_empty() {
            return Err(WasmError::compile("function body size or end mismatch"));
        }

        let targets = vec![0; code.len()];
        m.codes.push(FuncBody {
            locals,
            code,
            targets,
            if_ends: Vec::new(),
        });
    }
    Ok(())
}

fn decode_data(s: &mut Reader, m: &mut Module) -> Result<(), WasmError> {
    let n = s.count(MAX_DATA_SEGS, "data")?;
    m.data.reserve(n.min(64));
    for _ in 0..n {
        let flags = s.u32_leb()?;
        let mode = match flags {
            0 => DataMode::Active {
                mem_idx: 0,
                offset: s.const_expr()?,
            },
            1 => DataMode::Passive,
            2 => {
                let mem_idx = s.u32_leb()?;
                let offset = s.const_expr()?;
                DataMode::Active { mem_idx, offset }
            }
            _ => return Err(WasmError::compile("invalid data segment flag")),
        };
        let len = s.u32_leb()? as usize;
        let data = s.slice(len)?.to_vec();
        m.data.push(DataSegment { mode, data });
    }
    Ok(())
}

fn decode_instr(r: &mut Reader) -> Result<Instr, WasmError> {
    let op = r.byte()?;
    Ok(match op {
        0x00 => Instr::Unreachable,
        0x01 => Instr::Nop,
        0x02 => Instr::Block(r.block_type()?),
        0x03 => Instr::Loop(r.block_type()?),
        0x04 => Instr::If(r.block_type()?),
        0x05 => Instr::Else,
        0x0B => Instr::End,
        0x0C => Instr::Br(r.u32_leb()?),
        0x0D => Instr::BrIf(r.u32_leb()?),
        0x0E => {
            let n = r.count(MAX_BR_TABLE, "br_table")?;
            let mut targets = Vec::with_capacity(n.min(64));
            for _ in 0..n {
                targets.push(r.u32_leb()?);
            }
            let default = r.u32_leb()?;
            Instr::BrTable(Box::new(BrTable {
                targets: targets.into_boxed_slice(),
                default,
            }))
        }
        0x0F => Instr::Return,
        0x10 => Instr::Call(r.u32_leb()?),
        0x11 => {
            let ty = r.u32_leb()?;
            let tbl = r.u32_leb()?;
            if tbl != 0 {
                return Err(WasmError::compile(
                    "zero table index expected after call_indirect",
                ));
            }
            Instr::CallIndirect(ty)
        }
        0x1A => Instr::Drop,
        0x1B => Instr::Select,
        0x20 => Instr::LocalGet(r.u32_leb()?),
        0x21 => Instr::LocalSet(r.u32_leb()?),
        0x22 => Instr::LocalTee(r.u32_leb()?),
        0x23 => Instr::GlobalGet(r.u32_leb()?),
        0x24 => Instr::GlobalSet(r.u32_leb()?),

        0x28 => Instr::Mem(MemOp::I32Load, r.mem_arg()?),
        0x29 => Instr::Mem(MemOp::I64Load, r.mem_arg()?),
        0x2A => Instr::Mem(MemOp::F32Load, r.mem_arg()?),
        0x2B => Instr::Mem(MemOp::F64Load, r.mem_arg()?),
        0x2C => Instr::Mem(MemOp::I32Load8S, r.mem_arg()?),
        0x2D => Instr::Mem(MemOp::I32Load8U, r.mem_arg()?),
        0x2E => Instr::Mem(MemOp::I32Load16S, r.mem_arg()?),
        0x2F => Instr::Mem(MemOp::I32Load16U, r.mem_arg()?),
        0x30 => Instr::Mem(MemOp::I64Load8S, r.mem_arg()?),
        0x31 => Instr::Mem(MemOp::I64Load8U, r.mem_arg()?),
        0x32 => Instr::Mem(MemOp::I64Load16S, r.mem_arg()?),
        0x33 => Instr::Mem(MemOp::I64Load16U, r.mem_arg()?),
        0x34 => Instr::Mem(MemOp::I64Load32S, r.mem_arg()?),
        0x35 => Instr::Mem(MemOp::I64Load32U, r.mem_arg()?),
        0x36 => Instr::Mem(MemOp::I32Store, r.mem_arg()?),
        0x37 => Instr::Mem(MemOp::I64Store, r.mem_arg()?),
        0x38 => Instr::Mem(MemOp::F32Store, r.mem_arg()?),
        0x39 => Instr::Mem(MemOp::F64Store, r.mem_arg()?),
        0x3A => Instr::Mem(MemOp::I32Store8, r.mem_arg()?),
        0x3B => Instr::Mem(MemOp::I32Store16, r.mem_arg()?),
        0x3C => Instr::Mem(MemOp::I64Store8, r.mem_arg()?),
        0x3D => Instr::Mem(MemOp::I64Store16, r.mem_arg()?),
        0x3E => Instr::Mem(MemOp::I64Store32, r.mem_arg()?),

        0x3F => {
            if r.byte()? != 0x00 {
                return Err(WasmError::compile("zero byte expected after memory.size"));
            }
            Instr::MemorySize
        }
        0x40 => {
            if r.byte()? != 0x00 {
                return Err(WasmError::compile("zero byte expected after memory.grow"));
            }
            Instr::MemoryGrow
        }

        0x41 => Instr::I32Const(r.i32_leb()?),
        0x42 => Instr::I64Const(r.i64_leb()?),
        0x43 => Instr::F32Const(r.f32_bits()?),
        0x44 => Instr::F64Const(r.f64_bits()?),

        0x45 => Instr::I32Eqz,
        0x46 => Instr::I32Eq,
        0x47 => Instr::I32Ne,
        0x48 => Instr::I32LtS,
        0x49 => Instr::I32LtU,
        0x4A => Instr::I32GtS,
        0x4B => Instr::I32GtU,
        0x4C => Instr::I32LeS,
        0x4D => Instr::I32LeU,
        0x4E => Instr::I32GeS,
        0x4F => Instr::I32GeU,

        0x50 => Instr::I64Eqz,
        0x51 => Instr::I64Eq,
        0x52 => Instr::I64Ne,
        0x53 => Instr::I64LtS,
        0x54 => Instr::I64LtU,
        0x55 => Instr::I64GtS,
        0x56 => Instr::I64GtU,
        0x57 => Instr::I64LeS,
        0x58 => Instr::I64LeU,
        0x59 => Instr::I64GeS,
        0x5A => Instr::I64GeU,

        0x5B => Instr::F32Eq,
        0x5C => Instr::F32Ne,
        0x5D => Instr::F32Lt,
        0x5E => Instr::F32Gt,
        0x5F => Instr::F32Le,
        0x60 => Instr::F32Ge,

        0x61 => Instr::F64Eq,
        0x62 => Instr::F64Ne,
        0x63 => Instr::F64Lt,
        0x64 => Instr::F64Gt,
        0x65 => Instr::F64Le,
        0x66 => Instr::F64Ge,

        0x67 => Instr::I32Clz,
        0x68 => Instr::I32Ctz,
        0x69 => Instr::I32Popcnt,
        0x6A => Instr::I32Add,
        0x6B => Instr::I32Sub,
        0x6C => Instr::I32Mul,
        0x6D => Instr::I32DivS,
        0x6E => Instr::I32DivU,
        0x6F => Instr::I32RemS,
        0x70 => Instr::I32RemU,
        0x71 => Instr::I32And,
        0x72 => Instr::I32Or,
        0x73 => Instr::I32Xor,
        0x74 => Instr::I32Shl,
        0x75 => Instr::I32ShrS,
        0x76 => Instr::I32ShrU,
        0x77 => Instr::I32Rotl,
        0x78 => Instr::I32Rotr,

        0x79 => Instr::I64Clz,
        0x7A => Instr::I64Ctz,
        0x7B => Instr::I64Popcnt,
        0x7C => Instr::I64Add,
        0x7D => Instr::I64Sub,
        0x7E => Instr::I64Mul,
        0x7F => Instr::I64DivS,
        0x80 => Instr::I64DivU,
        0x81 => Instr::I64RemS,
        0x82 => Instr::I64RemU,
        0x83 => Instr::I64And,
        0x84 => Instr::I64Or,
        0x85 => Instr::I64Xor,
        0x86 => Instr::I64Shl,
        0x87 => Instr::I64ShrS,
        0x88 => Instr::I64ShrU,
        0x89 => Instr::I64Rotl,
        0x8A => Instr::I64Rotr,

        0x8B => Instr::F32Abs,
        0x8C => Instr::F32Neg,
        0x8D => Instr::F32Ceil,
        0x8E => Instr::F32Floor,
        0x8F => Instr::F32Trunc,
        0x90 => Instr::F32Nearest,
        0x91 => Instr::F32Sqrt,
        0x92 => Instr::F32Add,
        0x93 => Instr::F32Sub,
        0x94 => Instr::F32Mul,
        0x95 => Instr::F32Div,
        0x96 => Instr::F32Min,
        0x97 => Instr::F32Max,
        0x98 => Instr::F32Copysign,

        0x99 => Instr::F64Abs,
        0x9A => Instr::F64Neg,
        0x9B => Instr::F64Ceil,
        0x9C => Instr::F64Floor,
        0x9D => Instr::F64Trunc,
        0x9E => Instr::F64Nearest,
        0x9F => Instr::F64Sqrt,
        0xA0 => Instr::F64Add,
        0xA1 => Instr::F64Sub,
        0xA2 => Instr::F64Mul,
        0xA3 => Instr::F64Div,
        0xA4 => Instr::F64Min,
        0xA5 => Instr::F64Max,
        0xA6 => Instr::F64Copysign,

        0xA7 => Instr::I32WrapI64,
        0xA8 => Instr::I32TruncF32S,
        0xA9 => Instr::I32TruncF32U,
        0xAA => Instr::I32TruncF64S,
        0xAB => Instr::I32TruncF64U,
        0xAC => Instr::I64ExtendI32S,
        0xAD => Instr::I64ExtendI32U,
        0xAE => Instr::I64TruncF32S,
        0xAF => Instr::I64TruncF32U,
        0xB0 => Instr::I64TruncF64S,
        0xB1 => Instr::I64TruncF64U,
        0xB2 => Instr::F32ConvertI32S,
        0xB3 => Instr::F32ConvertI32U,
        0xB4 => Instr::F32ConvertI64S,
        0xB5 => Instr::F32ConvertI64U,
        0xB6 => Instr::F32DemoteF64,
        0xB7 => Instr::F64ConvertI32S,
        0xB8 => Instr::F64ConvertI32U,
        0xB9 => Instr::F64ConvertI64S,
        0xBA => Instr::F64ConvertI64U,
        0xBB => Instr::F64PromoteF32,
        0xBC => Instr::I32ReinterpretF32,
        0xBD => Instr::I64ReinterpretF64,
        0xBE => Instr::F32ReinterpretI32,
        0xBF => Instr::F64ReinterpretI64,
        0xC0 => Instr::I32Extend8S,
        0xC1 => Instr::I32Extend16S,
        0xC2 => Instr::I64Extend8S,
        0xC3 => Instr::I64Extend16S,
        0xC4 => Instr::I64Extend32S,
        0xFC => match r.u32_leb()? {
            0 => Instr::I32TruncSatF32S,
            1 => Instr::I32TruncSatF32U,
            2 => Instr::I32TruncSatF64S,
            3 => Instr::I32TruncSatF64U,
            4 => Instr::I64TruncSatF32S,
            5 => Instr::I64TruncSatF32U,
            6 => Instr::I64TruncSatF64S,
            7 => Instr::I64TruncSatF64U,
            8 => {
                let data_idx = r.u32_leb()?;
                if r.byte()? != 0x00 {
                    return Err(WasmError::compile("zero byte expected after memory.init"));
                }
                Instr::MemoryInit(data_idx)
            }
            9 => Instr::DataDrop(r.u32_leb()?),
            10 => {
                if r.byte()? != 0x00 || r.byte()? != 0x00 {
                    return Err(WasmError::compile("zero bytes expected after memory.copy"));
                }
                Instr::MemoryCopy
            }
            11 => {
                if r.byte()? != 0x00 {
                    return Err(WasmError::compile("zero byte expected after memory.fill"));
                }
                Instr::MemoryFill
            }
            12 => {
                let elem_idx = r.u32_leb()?;
                if r.u32_leb()? != 0 {
                    return Err(WasmError::compile(
                        "zero table index expected after table.init",
                    ));
                }
                Instr::TableInit(elem_idx)
            }
            13 => Instr::ElemDrop(r.u32_leb()?),
            14 => {
                if r.u32_leb()? != 0 || r.u32_leb()? != 0 {
                    return Err(WasmError::compile(
                        "zero table indices expected after table.copy",
                    ));
                }
                Instr::TableCopy
            }
            sub => return Err(WasmError::compile(format!("illegal 0xfc sub-opcode {sub}"))),
        },

        _ => return Err(WasmError::compile(format!("illegal opcode 0x{op:02x}"))),
    })
}
