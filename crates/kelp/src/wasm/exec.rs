//! Pure-Rust WebAssembly MVP stack interpreter with strict bounds, memory,
//! call-depth, stack, and instruction-step limits.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use crate::wasm::types::*;
use crate::wasm::{
    WasmError, MAX_CALL_DEPTH, MAX_RUNTIME_MEM_PAGES, MAX_STEPS, MAX_TABLE_ELEMS, MAX_VALUE_STACK,
};

pub const PAGE_SIZE: usize = 65_536;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Val {
    I32(i32),
    I64(i64),
    F32(u32),
    F64(u64),
}

impl Val {
    pub fn val_type(self) -> ValType {
        match self {
            Val::I32(_) => ValType::I32,
            Val::I64(_) => ValType::I64,
            Val::F32(_) => ValType::F32,
            Val::F64(_) => ValType::F64,
        }
    }

    pub fn default_for(ty: ValType) -> Val {
        match ty {
            ValType::I32 => Val::I32(0),
            ValType::I64 => Val::I64(0),
            ValType::F32 => Val::F32(0),
            ValType::F64 => Val::F64(0),
        }
    }

    fn as_i32(self) -> i32 {
        match self {
            Val::I32(v) => v,
            _ => unreachable!("validated i32"),
        }
    }
    fn as_i64(self) -> i64 {
        match self {
            Val::I64(v) => v,
            _ => unreachable!("validated i64"),
        }
    }
    fn as_f32_bits(self) -> u32 {
        match self {
            Val::F32(v) => v,
            _ => unreachable!("validated f32"),
        }
    }
    fn as_f64_bits(self) -> u64 {
        match self {
            Val::F64(v) => v,
            _ => unreachable!("validated f64"),
        }
    }
    fn as_f32(self) -> f32 {
        f32::from_bits(self.as_f32_bits())
    }
    fn as_f64(self) -> f64 {
        f64::from_bits(self.as_f64_bits())
    }
}

/// Shared linear memory object.
#[derive(Debug)]
pub struct Memory {
    pub bytes: Vec<u8>,
    pub max: Option<u32>,
}

impl Memory {
    pub fn new(min: u32, max: Option<u32>) -> Result<Self, WasmError> {
        if let Some(mx) = max {
            if min > mx {
                return Err(WasmError::link("memory initial exceeds maximum"));
            }
        }
        if min > MAX_RUNTIME_MEM_PAGES {
            return Err(WasmError::runtime("memory size exceeds runtime limit"));
        }
        let nbytes = (min as usize)
            .checked_mul(PAGE_SIZE)
            .ok_or_else(|| WasmError::runtime("memory size overflow"))?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(nbytes)
            .map_err(|_| WasmError::runtime("out of memory allocating linear memory"))?;
        bytes.resize(nbytes, 0);
        Ok(Self { bytes, max })
    }

    pub fn pages(&self) -> u32 {
        (self.bytes.len() / PAGE_SIZE) as u32
    }

    /// Spec `memory.grow`: returns previous page count or `-1` on failure.
    pub fn grow(&mut self, delta: u32) -> i32 {
        let old = self.pages();
        let Some(new_pages) = old.checked_add(delta) else {
            return -1;
        };
        if new_pages > MAX_RUNTIME_MEM_PAGES {
            return -1;
        }
        if let Some(max) = self.max {
            if new_pages > max {
                return -1;
            }
        }
        let Some(new_len) = (new_pages as usize).checked_mul(PAGE_SIZE) else {
            return -1;
        };
        let add = new_len - self.bytes.len();
        if self.bytes.try_reserve_exact(add).is_err() {
            return -1;
        }
        self.bytes.resize(new_len, 0);
        old as i32
    }

    fn range(
        &self,
        addr: u32,
        offset: u32,
        len: usize,
    ) -> Result<std::ops::Range<usize>, WasmError> {
        let start = (addr as u64)
            .checked_add(offset as u64)
            .ok_or_else(|| WasmError::runtime("out of bounds memory access"))?;
        let end = start
            .checked_add(len as u64)
            .ok_or_else(|| WasmError::runtime("out of bounds memory access"))?;
        if end > self.bytes.len() as u64 {
            return Err(WasmError::runtime("out of bounds memory access"));
        }
        Ok(start as usize..end as usize)
    }

    pub fn load_bytes(&self, addr: u32, offset: u32, len: usize) -> Result<&[u8], WasmError> {
        let r = self.range(addr, offset, len)?;
        Ok(&self.bytes[r])
    }

    pub fn store_bytes(&mut self, addr: u32, offset: u32, data: &[u8]) -> Result<(), WasmError> {
        let r = self.range(addr, offset, data.len())?;
        self.bytes[r].copy_from_slice(data);
        Ok(())
    }
}

/// Shared function table object.
#[derive(Debug)]
pub struct Table {
    pub elems: Vec<Option<FuncRef>>,
    pub max: Option<u32>,
}

impl Table {
    pub fn new(min: u32, max: Option<u32>) -> Result<Self, WasmError> {
        if let Some(mx) = max {
            if min > mx {
                return Err(WasmError::link("table initial exceeds maximum"));
            }
        }
        if min > MAX_TABLE_ELEMS {
            return Err(WasmError::runtime("table size exceeds limit"));
        }
        let mut elems = Vec::new();
        elems
            .try_reserve_exact(min as usize)
            .map_err(|_| WasmError::runtime("out of memory allocating table"))?;
        elems.resize(min as usize, None);
        Ok(Self { elems, max })
    }

    pub fn grow(&mut self, delta: u32) -> Result<u32, WasmError> {
        let old = self.elems.len() as u32;
        let new_len = old
            .checked_add(delta)
            .filter(|&n| n <= MAX_TABLE_ELEMS && self.max.is_none_or(|m| n <= m))
            .ok_or_else(|| WasmError::runtime("table grow exceeds limit"))?;
        self.elems
            .try_reserve_exact(delta as usize)
            .map_err(|_| WasmError::runtime("out of memory growing table"))?;
        self.elems.resize(new_len as usize, None);
        Ok(old)
    }
}

/// Shared global variable object.
#[derive(Debug)]
pub struct Global {
    pub val: Val,
    pub ty: GlobalType,
}

impl Global {
    pub fn new(val: Val, ty: GlobalType) -> Self {
        Self { val, ty }
    }
}

#[derive(Clone, Debug)]
pub enum FuncRef {
    Wasm {
        instance: Weak<RefCell<Instance>>,
        func_idx: u32,
        ty: FuncType,
    },
    Host {
        id: u32,
        ty: FuncType,
    },
}

impl FuncRef {
    pub fn ty(&self) -> &FuncType {
        match self {
            FuncRef::Wasm { ty, .. } | FuncRef::Host { ty, .. } => ty,
        }
    }
}

/// Resolved imports matching `module.imports` in order.
#[derive(Default)]
pub struct Imports {
    pub funcs: Vec<FuncRef>,
    pub tables: Vec<Rc<RefCell<Table>>>,
    pub memories: Vec<Rc<RefCell<Memory>>>,
    pub globals: Vec<Rc<RefCell<Global>>>,
}

/// Instantiated WebAssembly module.
#[derive(Debug)]
pub struct Instance {
    pub module: Rc<Module>,
    pub funcs: Vec<FuncRef>,
    pub tables: Vec<Rc<RefCell<Table>>>,
    pub memories: Vec<Rc<RefCell<Memory>>>,
    pub globals: Vec<Rc<RefCell<Global>>>,
    pub data_dropped: Rc<RefCell<Vec<bool>>>,
    pub elem_dropped: Rc<RefCell<Vec<bool>>>,
}

/// Callback interface for host imports and periodic budget/deadline checks.
pub trait HostEnv {
    fn call_host(&mut self, id: u32, args: &[Val]) -> Result<Vec<Val>, WasmError>;
    fn tick(&mut self) -> Result<(), WasmError> {
        Ok(())
    }
}

/// Default host environment with no host functions (used by unit tests).
pub struct NoHost;

impl HostEnv for NoHost {
    fn call_host(&mut self, _id: u32, _args: &[Val]) -> Result<Vec<Val>, WasmError> {
        Err(WasmError::runtime("unexpected host function call"))
    }
}

fn checked_span(
    start: u32,
    len: u32,
    bound: usize,
    msg: &'static str,
) -> Result<std::ops::Range<usize>, WasmError> {
    let s = start as u64;
    let e = s
        .checked_add(len as u64)
        .ok_or_else(|| WasmError::runtime(msg))?;
    if e > bound as u64 {
        return Err(WasmError::runtime(msg));
    }
    Ok(s as usize..e as usize)
}

fn eval_const(expr: ConstExpr, globals: &[Rc<RefCell<Global>>]) -> Result<Val, WasmError> {
    Ok(match expr {
        ConstExpr::I32(v) => Val::I32(v),
        ConstExpr::I64(v) => Val::I64(v),
        ConstExpr::F32(b) => Val::F32(b),
        ConstExpr::F64(b) => Val::F64(b),
        ConstExpr::GlobalGet(i) => {
            globals
                .get(i as usize)
                .ok_or_else(|| WasmError::link("global index out of bounds"))?
                .borrow()
                .val
        }
    })
}

fn limits_match(actual_len: u32, actual_max: Option<u32>, req: Limits) -> bool {
    if actual_len < req.min {
        return false;
    }
    if let Some(rmax) = req.max {
        match actual_max {
            Some(amax) if amax <= rmax => {}
            _ => return false,
        }
    }
    true
}

/// Link, initialize memories/tables/globals, and run the optional `start` function.
pub fn instantiate(
    module: Rc<Module>,
    imports: Imports,
    host: &mut dyn HostEnv,
) -> Result<Rc<RefCell<Instance>>, WasmError> {
    let mut created = None;
    instantiate_keeping(module, imports, host, &mut created)
}

/// Like [`instantiate`], but writes the constructed instance into `created`
/// after element/data initialization and before running `start`, so callers
/// with a GC can keep it alive when an imported table holds its functions and
/// `start` traps.
pub fn instantiate_keeping(
    module: Rc<Module>,
    imports: Imports,
    host: &mut dyn HostEnv,
    created: &mut Option<Rc<RefCell<Instance>>>,
) -> Result<Rc<RefCell<Instance>>, WasmError> {
    let mut fi = 0usize;
    let mut ti = 0usize;
    let mut mi = 0usize;
    let mut gi = 0usize;

    for imp in &module.imports {
        match &imp.desc {
            ImportDesc::Func(type_idx) => {
                let f = imports
                    .funcs
                    .get(fi)
                    .ok_or_else(|| WasmError::link("missing imported function"))?;
                let expected = &module.types[*type_idx as usize];
                if f.ty() != expected {
                    return Err(WasmError::link("imported function signature mismatch"));
                }
                fi += 1;
            }
            ImportDesc::Table(tt) => {
                let t = imports
                    .tables
                    .get(ti)
                    .ok_or_else(|| WasmError::link("missing imported table"))?;
                let tb = t.borrow();
                if !limits_match(tb.elems.len() as u32, tb.max, tt.limits) {
                    return Err(WasmError::link("imported table incompatible limits"));
                }
                ti += 1;
            }
            ImportDesc::Mem(mt) => {
                let m = imports
                    .memories
                    .get(mi)
                    .ok_or_else(|| WasmError::link("missing imported memory"))?;
                let mb = m.borrow();
                if !limits_match(mb.pages(), mb.max, mt.limits) {
                    return Err(WasmError::link("imported memory incompatible limits"));
                }
                mi += 1;
            }
            ImportDesc::Global(gt) => {
                let g = imports
                    .globals
                    .get(gi)
                    .ok_or_else(|| WasmError::link("missing imported global"))?;
                if g.borrow().ty != *gt {
                    return Err(WasmError::link("imported global type mismatch"));
                }
                gi += 1;
            }
        }
    }

    let mut tables = imports.tables;
    for tt in &module.tables {
        tables.push(Rc::new(RefCell::new(Table::new(
            tt.limits.min,
            tt.limits.max,
        )?)));
    }

    let mut memories = imports.memories;
    for mt in &module.memories {
        memories.push(Rc::new(RefCell::new(Memory::new(
            mt.limits.min,
            mt.limits.max,
        )?)));
    }

    let mut globals = imports.globals;
    for gd in &module.globals {
        let val = eval_const(gd.init, &globals)?;
        globals.push(Rc::new(RefCell::new(Global::new(val, gd.ty))));
    }

    // Check active element & data segment bounds before mutating shared imports.
    let mut elem_offsets = Vec::with_capacity(module.elems.len());
    let mut elem_dropped = Vec::with_capacity(module.elems.len());
    for el in &module.elems {
        match el.mode {
            ElemMode::Active { table_idx, offset } => {
                let off = eval_const(offset, &globals)?.as_i32() as u32 as usize;
                let tlen = tables[table_idx as usize].borrow().elems.len();
                let end = off
                    .checked_add(el.func_idxs.len())
                    .ok_or_else(|| WasmError::link("elements segment does not fit"))?;
                if end > tlen {
                    return Err(WasmError::link("elements segment does not fit"));
                }
                elem_offsets.push(Some((table_idx, off)));
                elem_dropped.push(true);
            }
            ElemMode::Passive => {
                elem_offsets.push(None);
                elem_dropped.push(false);
            }
            ElemMode::Declarative => {
                elem_offsets.push(None);
                elem_dropped.push(true);
            }
        }
    }

    let mut data_offsets = Vec::with_capacity(module.data.len());
    let mut data_dropped = Vec::with_capacity(module.data.len());
    for d in &module.data {
        match d.mode {
            DataMode::Active { mem_idx, offset } => {
                let off = eval_const(offset, &globals)?.as_i32() as u32 as usize;
                let mlen = memories[mem_idx as usize].borrow().bytes.len();
                let end = off
                    .checked_add(d.data.len())
                    .ok_or_else(|| WasmError::link("data segment does not fit"))?;
                if end > mlen {
                    return Err(WasmError::link("data segment does not fit"));
                }
                data_offsets.push(Some((mem_idx, off)));
                data_dropped.push(true);
            }
            DataMode::Passive => {
                data_offsets.push(None);
                data_dropped.push(false);
            }
        }
    }

    let inst = Rc::new(RefCell::new(Instance {
        module: module.clone(),
        funcs: Vec::new(),
        tables,
        memories,
        globals,
        data_dropped: Rc::new(RefCell::new(data_dropped)),
        elem_dropped: Rc::new(RefCell::new(elem_dropped)),
    }));

    // Populate function table (imported first, then defined).
    let mut funcs = imports.funcs;
    for (local_i, &type_idx) in module.funcs.iter().enumerate() {
        let func_idx = module.num_imported_funcs + local_i as u32;
        funcs.push(FuncRef::Wasm {
            instance: Rc::downgrade(&inst),
            func_idx,
            ty: module.types[type_idx as usize].clone(),
        });
    }

    // Apply active element and data segments now that all bounds checks passed.
    for (el, off_opt) in module.elems.iter().zip(elem_offsets) {
        if let Some((table_idx, off)) = off_opt {
            let tbl_rc = inst.borrow().tables[table_idx as usize].clone();
            let mut tbl = tbl_rc.borrow_mut();
            for (i, &fidx) in el.func_idxs.iter().enumerate() {
                tbl.elems[off + i] = Some(funcs[fidx as usize].clone());
            }
        }
    }
    for (d, off_opt) in module.data.iter().zip(data_offsets) {
        if let Some((mem_idx, off)) = off_opt {
            let mem_rc = inst.borrow().memories[mem_idx as usize].clone();
            let mut mem = mem_rc.borrow_mut();
            mem.bytes[off..off + d.data.len()].copy_from_slice(&d.data);
        }
    }
    inst.borrow_mut().funcs = funcs;
    *created = Some(inst.clone());

    if let Some(start_idx) = module.start {
        let f = inst.borrow().funcs[start_idx as usize].clone();
        let _ = call_func_ref(&f, &[], host)?;
    }

    Ok(inst)
}

/// Invoke an exported or referenced function with step, depth, and stack limits.
pub fn call_func_ref(
    func: &FuncRef,
    args: &[Val],
    host: &mut dyn HostEnv,
) -> Result<Vec<Val>, WasmError> {
    call_func_ref_with_limit(func, args, host, MAX_STEPS)
}

pub fn call_func_ref_with_limit(
    func: &FuncRef,
    args: &[Val],
    host: &mut dyn HostEnv,
    max_steps: u64,
) -> Result<Vec<Val>, WasmError> {
    let mut exec = Executor {
        stack: Vec::new(),
        steps: 0,
        max_steps,
        depth: 0,
        host,
    };
    exec.invoke(func, args)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CtrlKind {
    Block,
    Loop,
    If,
    Func,
}

#[derive(Clone, Copy)]
struct Label {
    kind: CtrlKind,
    start_pc: usize,
    end_pc: usize,
    height: usize,
    params: usize,
    results: usize,
}

#[inline]
fn block_arity(bt: BlockType, types: &[FuncType]) -> (usize, usize) {
    match bt {
        BlockType::Empty => (0, 0),
        BlockType::Val(_) => (0, 1),
        BlockType::TypeIdx(ti) => {
            let ft = &types[ti as usize];
            (ft.params.len(), ft.results.len())
        }
    }
}

struct Executor<'a> {
    stack: Vec<Val>,
    steps: u64,
    max_steps: u64,
    depth: usize,
    host: &'a mut dyn HostEnv,
}

impl Executor<'_> {
    #[inline]
    fn push(&mut self, v: Val) -> Result<(), WasmError> {
        if self.stack.len() >= MAX_VALUE_STACK {
            return Err(WasmError::runtime("operand stack overflow"));
        }
        self.stack.push(v);
        Ok(())
    }

    #[inline]
    fn pop(&mut self) -> Val {
        self.stack.pop().expect("validated operand stack non-empty")
    }

    fn take_n(&mut self, n: usize) -> Vec<Val> {
        if n == 0 {
            return Vec::new();
        }
        let start = self.stack.len() - n;
        self.stack.drain(start..).collect()
    }

    fn invoke(&mut self, func: &FuncRef, args: &[Val]) -> Result<Vec<Val>, WasmError> {
        let ty = func.ty();
        if args.len() != ty.params.len() {
            return Err(WasmError::runtime("argument count mismatch"));
        }
        for (a, &p) in args.iter().zip(ty.params.iter()) {
            if a.val_type() != p {
                return Err(WasmError::runtime("argument type mismatch"));
            }
        }
        match func {
            FuncRef::Host { id, .. } => {
                if self.depth >= MAX_CALL_DEPTH {
                    return Err(WasmError::runtime("call stack exhausted"));
                }
                self.depth += 1;
                let r = self.host.call_host(*id, args);
                self.depth -= 1;
                r
            }
            FuncRef::Wasm {
                instance,
                func_idx,
                ty,
            } => {
                if self.depth >= MAX_CALL_DEPTH {
                    return Err(WasmError::runtime("call stack exhausted"));
                }
                let inst_rc = instance
                    .upgrade()
                    .ok_or_else(|| WasmError::runtime("instance dropped"))?;
                let (module, body_idx, mem, tbl, globals, funcs, data_dropped, elem_dropped) = {
                    let inst = inst_rc.borrow();
                    let bi = (*func_idx - inst.module.num_imported_funcs) as usize;
                    (
                        inst.module.clone(),
                        bi,
                        inst.memories.first().cloned(),
                        inst.tables.first().cloned(),
                        inst.globals.clone(),
                        inst.funcs.clone(),
                        inst.data_dropped.clone(),
                        inst.elem_dropped.clone(),
                    )
                };
                let body = &module.codes[body_idx];
                let mut locals = Vec::with_capacity(args.len() + body.locals.len());
                locals.extend_from_slice(args);
                for &lt in &body.locals {
                    locals.push(Val::default_for(lt));
                }
                let func_results = ty.results.len();
                self.depth += 1;
                let res = self.run_body(
                    &module,
                    body,
                    &mut locals,
                    func_results,
                    &mem,
                    &tbl,
                    &globals,
                    &funcs,
                    &data_dropped,
                    &elem_dropped,
                );
                self.depth -= 1;
                res
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_body(
        &mut self,
        module: &Module,
        body: &FuncBody,
        locals: &mut [Val],
        func_results: usize,
        mem: &Option<Rc<RefCell<Memory>>>,
        tbl: &Option<Rc<RefCell<Table>>>,
        globals: &[Rc<RefCell<Global>>],
        funcs: &[FuncRef],
        data_dropped: &Rc<RefCell<Vec<bool>>>,
        elem_dropped: &Rc<RefCell<Vec<bool>>>,
    ) -> Result<Vec<Val>, WasmError> {
        let base = self.stack.len();
        let mut labels = vec![Label {
            kind: CtrlKind::Func,
            start_pc: 0,
            end_pc: body.code.len().saturating_sub(1),
            height: base,
            params: 0,
            results: func_results,
        }];
        let mut pc = 0usize;
        let code = &body.code;
        let targets = &body.targets;

        while pc < code.len() {
            self.steps = self.steps.saturating_add(1);
            if self.steps > self.max_steps {
                return Err(WasmError::runtime("execution step limit exceeded"));
            }
            if (self.steps & 0x3FFF) == 0 {
                self.host.tick()?;
            }

            let instr = &code[pc];
            match instr {
                Instr::Unreachable => return Err(WasmError::runtime("unreachable")),
                Instr::Nop => pc += 1,
                Instr::Block(bt) => {
                    let (params, results) = block_arity(*bt, &module.types);
                    labels.push(Label {
                        kind: CtrlKind::Block,
                        start_pc: pc,
                        end_pc: targets[pc] as usize,
                        height: self.stack.len() - params,
                        params,
                        results,
                    });
                    pc += 1;
                }
                Instr::Loop(bt) => {
                    let (params, results) = block_arity(*bt, &module.types);
                    labels.push(Label {
                        kind: CtrlKind::Loop,
                        start_pc: pc,
                        end_pc: targets[pc] as usize,
                        height: self.stack.len() - params,
                        params,
                        results,
                    });
                    pc += 1;
                }
                Instr::If(bt) => {
                    let cond = self.pop().as_i32();
                    let t = targets[pc] as usize;
                    let has_else = matches!(code[t], Instr::Else);
                    let end_pc = if has_else { targets[t] as usize } else { t };
                    let (params, results) = block_arity(*bt, &module.types);
                    if cond != 0 {
                        labels.push(Label {
                            kind: CtrlKind::If,
                            start_pc: pc,
                            end_pc,
                            height: self.stack.len() - params,
                            params,
                            results,
                        });
                        pc += 1;
                    } else if has_else {
                        labels.push(Label {
                            kind: CtrlKind::If,
                            start_pc: pc,
                            end_pc,
                            height: self.stack.len() - params,
                            params,
                            results,
                        });
                        pc = t + 1;
                    } else {
                        pc = t + 1;
                    }
                }
                Instr::Else => {
                    let _ = labels.pop();
                    pc = targets[pc] as usize + 1;
                }
                Instr::End => {
                    let lbl = labels.pop().expect("validated label");
                    if lbl.kind == CtrlKind::Func {
                        let res = self.take_n(lbl.results);
                        self.stack.truncate(base);
                        return Ok(res);
                    }
                    pc += 1;
                }
                Instr::Br(depth) => {
                    if let Some(ret) = self.branch(&mut labels, *depth as usize, &mut pc, base) {
                        return Ok(ret);
                    }
                }
                Instr::BrIf(depth) => {
                    if self.pop().as_i32() != 0 {
                        if let Some(ret) = self.branch(&mut labels, *depth as usize, &mut pc, base)
                        {
                            return Ok(ret);
                        }
                    } else {
                        pc += 1;
                    }
                }
                Instr::BrTable(bt) => {
                    let idx = self.pop().as_i32() as u32 as usize;
                    let depth = bt.targets.get(idx).copied().unwrap_or(bt.default) as usize;
                    if let Some(ret) = self.branch(&mut labels, depth, &mut pc, base) {
                        return Ok(ret);
                    }
                }
                Instr::Return => {
                    let res = self.take_n(func_results);
                    self.stack.truncate(base);
                    return Ok(res);
                }
                Instr::Call(fi) => {
                    let callee = &funcs[*fi as usize];
                    let args = self.take_n(callee.ty().params.len());
                    for r in self.invoke(callee, &args)? {
                        self.push(r)?;
                    }
                    pc += 1;
                }
                Instr::CallIndirect(ti) => {
                    let elem_idx = self.pop().as_i32() as u32 as usize;
                    let table = tbl.as_ref().expect("validated table").borrow();
                    let slot = table
                        .elems
                        .get(elem_idx)
                        .ok_or_else(|| WasmError::runtime("undefined element"))?;
                    let callee = slot
                        .as_ref()
                        .ok_or_else(|| WasmError::runtime("uninitialized element"))?
                        .clone();
                    drop(table);
                    let exp = &module.types[*ti as usize];
                    if callee.ty() != exp {
                        return Err(WasmError::runtime("indirect call type mismatch"));
                    }
                    let args = self.take_n(exp.params.len());
                    for r in self.invoke(&callee, &args)? {
                        self.push(r)?;
                    }
                    pc += 1;
                }
                Instr::Drop => {
                    let _ = self.pop();
                    pc += 1;
                }
                Instr::Select => {
                    let c = self.pop().as_i32();
                    let b = self.pop();
                    let a = self.pop();
                    self.push(if c != 0 { a } else { b })?;
                    pc += 1;
                }
                Instr::LocalGet(i) => {
                    self.push(locals[*i as usize])?;
                    pc += 1;
                }
                Instr::LocalSet(i) => {
                    locals[*i as usize] = self.pop();
                    pc += 1;
                }
                Instr::LocalTee(i) => {
                    let v = *self.stack.last().expect("validated non-empty");
                    locals[*i as usize] = v;
                    pc += 1;
                }
                Instr::GlobalGet(i) => {
                    let v = globals[*i as usize].borrow().val;
                    self.push(v)?;
                    pc += 1;
                }
                Instr::GlobalSet(i) => {
                    globals[*i as usize].borrow_mut().val = self.pop();
                    pc += 1;
                }
                Instr::Mem(mop, arg) => {
                    self.exec_mem(mem.as_ref().expect("validated memory"), *mop, *arg)?;
                    pc += 1;
                }
                Instr::MemorySize => {
                    let p = mem.as_ref().expect("validated memory").borrow().pages();
                    self.push(Val::I32(p as i32))?;
                    pc += 1;
                }
                Instr::MemoryGrow => {
                    let delta = self.pop().as_i32() as u32;
                    let prev = mem
                        .as_ref()
                        .expect("validated memory")
                        .borrow_mut()
                        .grow(delta);
                    self.push(Val::I32(prev))?;
                    pc += 1;
                }
                Instr::MemoryInit(di) => {
                    let n = self.pop().as_i32() as u32;
                    let src = self.pop().as_i32() as u32;
                    let dst = self.pop().as_i32() as u32;
                    let seg = &module.data[*di as usize].data;
                    let src_len = if data_dropped.borrow()[*di as usize] {
                        0
                    } else {
                        seg.len()
                    };
                    let src_r = checked_span(src, n, src_len, "out of bounds memory access")?;
                    let mut m = mem.as_ref().expect("validated memory").borrow_mut();
                    let dst_r = checked_span(dst, n, m.bytes.len(), "out of bounds memory access")?;
                    self.charge_bulk(n as usize)?;
                    if n != 0 {
                        m.bytes[dst_r].copy_from_slice(&seg[src_r]);
                    }
                    pc += 1;
                }
                Instr::DataDrop(di) => {
                    data_dropped.borrow_mut()[*di as usize] = true;
                    pc += 1;
                }
                Instr::MemoryCopy => {
                    let n = self.pop().as_i32() as u32;
                    let src = self.pop().as_i32() as u32;
                    let dst = self.pop().as_i32() as u32;
                    let mut m = mem.as_ref().expect("validated memory").borrow_mut();
                    let src_r = checked_span(src, n, m.bytes.len(), "out of bounds memory access")?;
                    let dst_r = checked_span(dst, n, m.bytes.len(), "out of bounds memory access")?;
                    self.charge_bulk(n as usize)?;
                    if n != 0 {
                        m.bytes.copy_within(src_r, dst_r.start);
                    }
                    pc += 1;
                }
                Instr::MemoryFill => {
                    let n = self.pop().as_i32() as u32;
                    let val = self.pop().as_i32() as u8;
                    let dst = self.pop().as_i32() as u32;
                    let mut m = mem.as_ref().expect("validated memory").borrow_mut();
                    let dst_r = checked_span(dst, n, m.bytes.len(), "out of bounds memory access")?;
                    self.charge_bulk(n as usize)?;
                    if n != 0 {
                        m.bytes[dst_r].fill(val);
                    }
                    pc += 1;
                }
                Instr::TableInit(ei) => {
                    let n = self.pop().as_i32() as u32;
                    let src = self.pop().as_i32() as u32;
                    let dst = self.pop().as_i32() as u32;
                    let seg = &module.elems[*ei as usize].func_idxs;
                    let src_len = if elem_dropped.borrow()[*ei as usize] {
                        0
                    } else {
                        seg.len()
                    };
                    let src_r = checked_span(src, n, src_len, "out of bounds table access")?;
                    let mut t = tbl.as_ref().expect("validated table").borrow_mut();
                    let dst_r = checked_span(dst, n, t.elems.len(), "out of bounds table access")?;
                    self.charge_bulk(n as usize)?;
                    for (i, &fidx) in seg[src_r].iter().enumerate() {
                        t.elems[dst_r.start + i] = Some(funcs[fidx as usize].clone());
                    }
                    pc += 1;
                }
                Instr::ElemDrop(ei) => {
                    elem_dropped.borrow_mut()[*ei as usize] = true;
                    pc += 1;
                }
                Instr::TableCopy => {
                    let n = self.pop().as_i32() as u32;
                    let src = self.pop().as_i32() as u32;
                    let dst = self.pop().as_i32() as u32;
                    let mut t = tbl.as_ref().expect("validated table").borrow_mut();
                    let src_r = checked_span(src, n, t.elems.len(), "out of bounds table access")?;
                    let dst_r = checked_span(dst, n, t.elems.len(), "out of bounds table access")?;
                    self.charge_bulk(n as usize)?;
                    let cnt = n as usize;
                    if dst_r.start <= src_r.start {
                        for i in 0..cnt {
                            t.elems[dst_r.start + i] = t.elems[src_r.start + i].clone();
                        }
                    } else {
                        for i in (0..cnt).rev() {
                            t.elems[dst_r.start + i] = t.elems[src_r.start + i].clone();
                        }
                    }
                    pc += 1;
                }
                Instr::I32Const(v) => {
                    self.push(Val::I32(*v))?;
                    pc += 1;
                }
                Instr::I64Const(v) => {
                    self.push(Val::I64(*v))?;
                    pc += 1;
                }
                Instr::F32Const(b) => {
                    self.push(Val::F32(*b))?;
                    pc += 1;
                }
                Instr::F64Const(b) => {
                    self.push(Val::F64(*b))?;
                    pc += 1;
                }
                other => {
                    self.exec_numeric(other)?;
                    pc += 1;
                }
            }
        }
        Err(WasmError::runtime("unexpected end of function body"))
    }

    fn branch(
        &mut self,
        labels: &mut Vec<Label>,
        depth: usize,
        pc: &mut usize,
        base: usize,
    ) -> Option<Vec<Val>> {
        let idx = labels.len() - 1 - depth;
        let lbl = labels[idx];
        let arity = if lbl.kind == CtrlKind::Loop {
            lbl.params
        } else {
            lbl.results
        };
        let vals = self.take_n(arity);
        if lbl.kind == CtrlKind::Func {
            self.stack.truncate(base);
            return Some(vals);
        }
        self.stack.truncate(lbl.height);
        self.stack.extend_from_slice(&vals);
        if lbl.kind == CtrlKind::Loop {
            labels.truncate(idx + 1);
            *pc = lbl.start_pc + 1;
        } else {
            labels.truncate(idx);
            *pc = lbl.end_pc + 1;
        }
        None
    }

    fn charge_bulk(&mut self, n: usize) -> Result<(), WasmError> {
        let extra = (n as u64).div_ceil(256);
        if extra > 0 {
            self.steps = self.steps.saturating_add(extra);
            if self.steps > self.max_steps {
                return Err(WasmError::runtime("execution step limit exceeded"));
            }
            self.host.tick()?;
        }
        Ok(())
    }

    fn exec_mem(
        &mut self,
        mem_rc: &Rc<RefCell<Memory>>,
        mop: MemOp,
        arg: MemArg,
    ) -> Result<(), WasmError> {
        if mop.is_store() {
            let v = self.pop();
            let addr = self.pop().as_i32() as u32;
            let mut mem = mem_rc.borrow_mut();
            match mop {
                MemOp::I32Store => mem.store_bytes(addr, arg.offset, &v.as_i32().to_le_bytes())?,
                MemOp::I64Store => mem.store_bytes(addr, arg.offset, &v.as_i64().to_le_bytes())?,
                MemOp::F32Store => {
                    mem.store_bytes(addr, arg.offset, &v.as_f32_bits().to_le_bytes())?
                }
                MemOp::F64Store => {
                    mem.store_bytes(addr, arg.offset, &v.as_f64_bits().to_le_bytes())?
                }
                MemOp::I32Store8 => mem.store_bytes(addr, arg.offset, &[v.as_i32() as u8])?,
                MemOp::I32Store16 => {
                    mem.store_bytes(addr, arg.offset, &(v.as_i32() as u16).to_le_bytes())?
                }
                MemOp::I64Store8 => mem.store_bytes(addr, arg.offset, &[v.as_i64() as u8])?,
                MemOp::I64Store16 => {
                    mem.store_bytes(addr, arg.offset, &(v.as_i64() as u16).to_le_bytes())?
                }
                MemOp::I64Store32 => {
                    mem.store_bytes(addr, arg.offset, &(v.as_i64() as u32).to_le_bytes())?
                }
                _ => unreachable!(),
            }
            Ok(())
        } else {
            let addr = self.pop().as_i32() as u32;
            let mem = mem_rc.borrow();
            let val = match mop {
                MemOp::I32Load => {
                    let b = mem.load_bytes(addr, arg.offset, 4)?;
                    Val::I32(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                }
                MemOp::I64Load => {
                    let b = mem.load_bytes(addr, arg.offset, 8)?;
                    Val::I64(i64::from_le_bytes([
                        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
                    ]))
                }
                MemOp::F32Load => {
                    let b = mem.load_bytes(addr, arg.offset, 4)?;
                    Val::F32(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                }
                MemOp::F64Load => {
                    let b = mem.load_bytes(addr, arg.offset, 8)?;
                    Val::F64(u64::from_le_bytes([
                        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
                    ]))
                }
                MemOp::I32Load8S => Val::I32(mem.load_bytes(addr, arg.offset, 1)?[0] as i8 as i32),
                MemOp::I32Load8U => Val::I32(mem.load_bytes(addr, arg.offset, 1)?[0] as i32),
                MemOp::I32Load16S => {
                    let b = mem.load_bytes(addr, arg.offset, 2)?;
                    Val::I32(i16::from_le_bytes([b[0], b[1]]) as i32)
                }
                MemOp::I32Load16U => {
                    let b = mem.load_bytes(addr, arg.offset, 2)?;
                    Val::I32(u16::from_le_bytes([b[0], b[1]]) as i32)
                }
                MemOp::I64Load8S => Val::I64(mem.load_bytes(addr, arg.offset, 1)?[0] as i8 as i64),
                MemOp::I64Load8U => Val::I64(mem.load_bytes(addr, arg.offset, 1)?[0] as i64),
                MemOp::I64Load16S => {
                    let b = mem.load_bytes(addr, arg.offset, 2)?;
                    Val::I64(i16::from_le_bytes([b[0], b[1]]) as i64)
                }
                MemOp::I64Load16U => {
                    let b = mem.load_bytes(addr, arg.offset, 2)?;
                    Val::I64(u16::from_le_bytes([b[0], b[1]]) as i64)
                }
                MemOp::I64Load32S => {
                    let b = mem.load_bytes(addr, arg.offset, 4)?;
                    Val::I64(i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as i64)
                }
                MemOp::I64Load32U => {
                    let b = mem.load_bytes(addr, arg.offset, 4)?;
                    Val::I64(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as i64)
                }
                _ => unreachable!(),
            };
            drop(mem);
            self.push(val)
        }
    }

    fn exec_numeric(&mut self, instr: &Instr) -> Result<(), WasmError> {
        let out = match instr {
            // i32
            Instr::I32Eqz => Val::I32(i32::from(self.pop().as_i32() == 0)),
            Instr::I32Eq => self.bi32(|a, b| i32::from(a == b)),
            Instr::I32Ne => self.bi32(|a, b| i32::from(a != b)),
            Instr::I32LtS => self.bi32(|a, b| i32::from(a < b)),
            Instr::I32LtU => self.bi32(|a, b| i32::from((a as u32) < (b as u32))),
            Instr::I32GtS => self.bi32(|a, b| i32::from(a > b)),
            Instr::I32GtU => self.bi32(|a, b| i32::from((a as u32) > (b as u32))),
            Instr::I32LeS => self.bi32(|a, b| i32::from(a <= b)),
            Instr::I32LeU => self.bi32(|a, b| i32::from((a as u32) <= (b as u32))),
            Instr::I32GeS => self.bi32(|a, b| i32::from(a >= b)),
            Instr::I32GeU => self.bi32(|a, b| i32::from((a as u32) >= (b as u32))),
            Instr::I32Clz => Val::I32(self.pop().as_i32().leading_zeros() as i32),
            Instr::I32Ctz => Val::I32(self.pop().as_i32().trailing_zeros() as i32),
            Instr::I32Popcnt => Val::I32(self.pop().as_i32().count_ones() as i32),
            Instr::I32Add => self.bi32(i32::wrapping_add),
            Instr::I32Sub => self.bi32(i32::wrapping_sub),
            Instr::I32Mul => self.bi32(i32::wrapping_mul),
            Instr::I32DivS => {
                let b = self.pop().as_i32();
                let a = self.pop().as_i32();
                if b == 0 {
                    return Err(WasmError::runtime("integer divide by zero"));
                }
                if a == i32::MIN && b == -1 {
                    return Err(WasmError::runtime("integer overflow"));
                }
                Val::I32(a.wrapping_div(b))
            }
            Instr::I32DivU => {
                let b = self.pop().as_i32() as u32;
                let a = self.pop().as_i32() as u32;
                if b == 0 {
                    return Err(WasmError::runtime("integer divide by zero"));
                }
                Val::I32((a / b) as i32)
            }
            Instr::I32RemS => {
                let b = self.pop().as_i32();
                let a = self.pop().as_i32();
                if b == 0 {
                    return Err(WasmError::runtime("integer divide by zero"));
                }
                Val::I32(if a == i32::MIN && b == -1 {
                    0
                } else {
                    a.wrapping_rem(b)
                })
            }
            Instr::I32RemU => {
                let b = self.pop().as_i32() as u32;
                let a = self.pop().as_i32() as u32;
                if b == 0 {
                    return Err(WasmError::runtime("integer divide by zero"));
                }
                Val::I32((a % b) as i32)
            }
            Instr::I32And => self.bi32(|a, b| a & b),
            Instr::I32Or => self.bi32(|a, b| a | b),
            Instr::I32Xor => self.bi32(|a, b| a ^ b),
            Instr::I32Shl => self.bi32(|a, b| a.wrapping_shl(b as u32)),
            Instr::I32ShrS => self.bi32(|a, b| a.wrapping_shr(b as u32)),
            Instr::I32ShrU => self.bi32(|a, b| ((a as u32).wrapping_shr(b as u32)) as i32),
            Instr::I32Rotl => self.bi32(|a, b| a.rotate_left(b as u32)),
            Instr::I32Rotr => self.bi32(|a, b| a.rotate_right(b as u32)),

            // i64
            Instr::I64Eqz => Val::I32(i32::from(self.pop().as_i64() == 0)),
            Instr::I64Eq => self.bi64_cmp(|a, b| a == b),
            Instr::I64Ne => self.bi64_cmp(|a, b| a != b),
            Instr::I64LtS => self.bi64_cmp(|a, b| a < b),
            Instr::I64LtU => self.bi64_cmp(|a, b| (a as u64) < (b as u64)),
            Instr::I64GtS => self.bi64_cmp(|a, b| a > b),
            Instr::I64GtU => self.bi64_cmp(|a, b| (a as u64) > (b as u64)),
            Instr::I64LeS => self.bi64_cmp(|a, b| a <= b),
            Instr::I64LeU => self.bi64_cmp(|a, b| (a as u64) <= (b as u64)),
            Instr::I64GeS => self.bi64_cmp(|a, b| a >= b),
            Instr::I64GeU => self.bi64_cmp(|a, b| (a as u64) >= (b as u64)),
            Instr::I64Clz => Val::I64(self.pop().as_i64().leading_zeros() as i64),
            Instr::I64Ctz => Val::I64(self.pop().as_i64().trailing_zeros() as i64),
            Instr::I64Popcnt => Val::I64(self.pop().as_i64().count_ones() as i64),
            Instr::I64Add => self.bi64(i64::wrapping_add),
            Instr::I64Sub => self.bi64(i64::wrapping_sub),
            Instr::I64Mul => self.bi64(i64::wrapping_mul),
            Instr::I64DivS => {
                let b = self.pop().as_i64();
                let a = self.pop().as_i64();
                if b == 0 {
                    return Err(WasmError::runtime("integer divide by zero"));
                }
                if a == i64::MIN && b == -1 {
                    return Err(WasmError::runtime("integer overflow"));
                }
                Val::I64(a.wrapping_div(b))
            }
            Instr::I64DivU => {
                let b = self.pop().as_i64() as u64;
                let a = self.pop().as_i64() as u64;
                if b == 0 {
                    return Err(WasmError::runtime("integer divide by zero"));
                }
                Val::I64((a / b) as i64)
            }
            Instr::I64RemS => {
                let b = self.pop().as_i64();
                let a = self.pop().as_i64();
                if b == 0 {
                    return Err(WasmError::runtime("integer divide by zero"));
                }
                Val::I64(if a == i64::MIN && b == -1 {
                    0
                } else {
                    a.wrapping_rem(b)
                })
            }
            Instr::I64RemU => {
                let b = self.pop().as_i64() as u64;
                let a = self.pop().as_i64() as u64;
                if b == 0 {
                    return Err(WasmError::runtime("integer divide by zero"));
                }
                Val::I64((a % b) as i64)
            }
            Instr::I64And => self.bi64(|a, b| a & b),
            Instr::I64Or => self.bi64(|a, b| a | b),
            Instr::I64Xor => self.bi64(|a, b| a ^ b),
            Instr::I64Shl => self.bi64(|a, b| a.wrapping_shl(b as u32)),
            Instr::I64ShrS => self.bi64(|a, b| a.wrapping_shr(b as u32)),
            Instr::I64ShrU => self.bi64(|a, b| ((a as u64).wrapping_shr(b as u32)) as i64),
            Instr::I64Rotl => self.bi64(|a, b| a.rotate_left(b as u32)),
            Instr::I64Rotr => self.bi64(|a, b| a.rotate_right(b as u32)),

            // f32
            Instr::F32Eq => self.bf32_cmp(|a, b| a == b),
            Instr::F32Ne => self.bf32_cmp(|a, b| a != b),
            Instr::F32Lt => self.bf32_cmp(|a, b| a < b),
            Instr::F32Gt => self.bf32_cmp(|a, b| a > b),
            Instr::F32Le => self.bf32_cmp(|a, b| a <= b),
            Instr::F32Ge => self.bf32_cmp(|a, b| a >= b),
            Instr::F32Abs => Val::F32(self.pop().as_f32_bits() & 0x7FFF_FFFF),
            Instr::F32Neg => Val::F32(self.pop().as_f32_bits() ^ 0x8000_0000),
            Instr::F32Ceil => Val::F32(f32_canon(self.pop().as_f32().ceil())),
            Instr::F32Floor => Val::F32(f32_canon(self.pop().as_f32().floor())),
            Instr::F32Trunc => Val::F32(f32_canon(self.pop().as_f32().trunc())),
            Instr::F32Nearest => Val::F32(f32_canon(self.pop().as_f32().round_ties_even())),
            Instr::F32Sqrt => Val::F32(f32_canon(self.pop().as_f32().sqrt())),
            Instr::F32Add => self.bf32(|a, b| a + b),
            Instr::F32Sub => self.bf32(|a, b| a - b),
            Instr::F32Mul => self.bf32(|a, b| a * b),
            Instr::F32Div => self.bf32(|a, b| a / b),
            Instr::F32Min => self.bf32(f32_min),
            Instr::F32Max => self.bf32(f32_max),
            Instr::F32Copysign => {
                let b = self.pop().as_f32_bits();
                let a = self.pop().as_f32_bits();
                Val::F32((a & 0x7FFF_FFFF) | (b & 0x8000_0000))
            }

            // f64
            Instr::F64Eq => self.bf64_cmp(|a, b| a == b),
            Instr::F64Ne => self.bf64_cmp(|a, b| a != b),
            Instr::F64Lt => self.bf64_cmp(|a, b| a < b),
            Instr::F64Gt => self.bf64_cmp(|a, b| a > b),
            Instr::F64Le => self.bf64_cmp(|a, b| a <= b),
            Instr::F64Ge => self.bf64_cmp(|a, b| a >= b),
            Instr::F64Abs => Val::F64(self.pop().as_f64_bits() & 0x7FFF_FFFF_FFFF_FFFF),
            Instr::F64Neg => Val::F64(self.pop().as_f64_bits() ^ 0x8000_0000_0000_0000),
            Instr::F64Ceil => Val::F64(f64_canon(self.pop().as_f64().ceil())),
            Instr::F64Floor => Val::F64(f64_canon(self.pop().as_f64().floor())),
            Instr::F64Trunc => Val::F64(f64_canon(self.pop().as_f64().trunc())),
            Instr::F64Nearest => Val::F64(f64_canon(self.pop().as_f64().round_ties_even())),
            Instr::F64Sqrt => Val::F64(f64_canon(self.pop().as_f64().sqrt())),
            Instr::F64Add => self.bf64(|a, b| a + b),
            Instr::F64Sub => self.bf64(|a, b| a - b),
            Instr::F64Mul => self.bf64(|a, b| a * b),
            Instr::F64Div => self.bf64(|a, b| a / b),
            Instr::F64Min => self.bf64(f64_min),
            Instr::F64Max => self.bf64(f64_max),
            Instr::F64Copysign => {
                let b = self.pop().as_f64_bits();
                let a = self.pop().as_f64_bits();
                Val::F64((a & 0x7FFF_FFFF_FFFF_FFFF) | (b & 0x8000_0000_0000_0000))
            }

            // conversions
            Instr::I32WrapI64 => Val::I32(self.pop().as_i64() as i32),
            Instr::I32TruncF32S => {
                let f = self.pop().as_f32();
                if f.is_nan() {
                    return Err(WasmError::runtime("invalid conversion to integer"));
                }
                let t = f.trunc();
                if !(-2147483648.0_f32..2147483648.0_f32).contains(&t) {
                    return Err(WasmError::runtime("integer overflow"));
                }
                Val::I32(t as i32)
            }
            Instr::I32TruncF32U => {
                let f = self.pop().as_f32();
                if f.is_nan() {
                    return Err(WasmError::runtime("invalid conversion to integer"));
                }
                let t = f.trunc();
                if !(0.0_f32..4294967296.0_f32).contains(&t) {
                    return Err(WasmError::runtime("integer overflow"));
                }
                Val::I32(t as u32 as i32)
            }
            Instr::I32TruncF64S => {
                let f = self.pop().as_f64();
                if f.is_nan() {
                    return Err(WasmError::runtime("invalid conversion to integer"));
                }
                let t = f.trunc();
                if !(-2147483648.0_f64..2147483648.0_f64).contains(&t) {
                    return Err(WasmError::runtime("integer overflow"));
                }
                Val::I32(t as i32)
            }
            Instr::I32TruncF64U => {
                let f = self.pop().as_f64();
                if f.is_nan() {
                    return Err(WasmError::runtime("invalid conversion to integer"));
                }
                let t = f.trunc();
                if !(0.0_f64..4294967296.0_f64).contains(&t) {
                    return Err(WasmError::runtime("integer overflow"));
                }
                Val::I32(t as u32 as i32)
            }
            Instr::I64ExtendI32S => Val::I64(self.pop().as_i32() as i64),
            Instr::I64ExtendI32U => Val::I64(self.pop().as_i32() as u32 as i64),
            Instr::I64TruncF32S => {
                let f = self.pop().as_f32();
                if f.is_nan() {
                    return Err(WasmError::runtime("invalid conversion to integer"));
                }
                let t = f.trunc();
                if !(-9223372036854775808.0_f32..9223372036854775808.0_f32).contains(&t) {
                    return Err(WasmError::runtime("integer overflow"));
                }
                Val::I64(t as i64)
            }
            Instr::I64TruncF32U => {
                let f = self.pop().as_f32();
                if f.is_nan() {
                    return Err(WasmError::runtime("invalid conversion to integer"));
                }
                let t = f.trunc();
                if !(0.0_f32..18446744073709551616.0_f32).contains(&t) {
                    return Err(WasmError::runtime("integer overflow"));
                }
                Val::I64(t as u64 as i64)
            }
            Instr::I64TruncF64S => {
                let f = self.pop().as_f64();
                if f.is_nan() {
                    return Err(WasmError::runtime("invalid conversion to integer"));
                }
                let t = f.trunc();
                if !(-9223372036854775808.0_f64..9223372036854775808.0_f64).contains(&t) {
                    return Err(WasmError::runtime("integer overflow"));
                }
                Val::I64(t as i64)
            }
            Instr::I64TruncF64U => {
                let f = self.pop().as_f64();
                if f.is_nan() {
                    return Err(WasmError::runtime("invalid conversion to integer"));
                }
                let t = f.trunc();
                if !(0.0_f64..18446744073709551616.0_f64).contains(&t) {
                    return Err(WasmError::runtime("integer overflow"));
                }
                Val::I64(t as u64 as i64)
            }
            Instr::F32ConvertI32S => Val::F32((self.pop().as_i32() as f32).to_bits()),
            Instr::F32ConvertI32U => Val::F32((self.pop().as_i32() as u32 as f32).to_bits()),
            Instr::F32ConvertI64S => Val::F32((self.pop().as_i64() as f32).to_bits()),
            Instr::F32ConvertI64U => Val::F32((self.pop().as_i64() as u64 as f32).to_bits()),
            Instr::F32DemoteF64 => Val::F32(f32_canon(self.pop().as_f64() as f32)),
            Instr::F64ConvertI32S => Val::F64((self.pop().as_i32() as f64).to_bits()),
            Instr::F64ConvertI32U => Val::F64((self.pop().as_i32() as u32 as f64).to_bits()),
            Instr::F64ConvertI64S => Val::F64((self.pop().as_i64() as f64).to_bits()),
            Instr::F64ConvertI64U => Val::F64((self.pop().as_i64() as u64 as f64).to_bits()),
            Instr::F64PromoteF32 => Val::F64(f64_canon(self.pop().as_f32() as f64)),
            Instr::I32ReinterpretF32 => Val::I32(self.pop().as_f32_bits() as i32),
            Instr::I64ReinterpretF64 => Val::I64(self.pop().as_f64_bits() as i64),
            Instr::F32ReinterpretI32 => Val::F32(self.pop().as_i32() as u32),
            Instr::F64ReinterpretI64 => Val::F64(self.pop().as_i64() as u64),
            Instr::I32Extend8S => Val::I32(self.pop().as_i32() as i8 as i32),
            Instr::I32Extend16S => Val::I32(self.pop().as_i32() as i16 as i32),
            Instr::I64Extend8S => Val::I64(self.pop().as_i64() as i8 as i64),
            Instr::I64Extend16S => Val::I64(self.pop().as_i64() as i16 as i64),
            Instr::I64Extend32S => Val::I64(self.pop().as_i64() as i32 as i64),
            Instr::I32TruncSatF32S => Val::I32(self.pop().as_f32() as i32),
            Instr::I32TruncSatF32U => Val::I32(self.pop().as_f32() as u32 as i32),
            Instr::I32TruncSatF64S => Val::I32(self.pop().as_f64() as i32),
            Instr::I32TruncSatF64U => Val::I32(self.pop().as_f64() as u32 as i32),
            Instr::I64TruncSatF32S => Val::I64(self.pop().as_f32() as i64),
            Instr::I64TruncSatF32U => Val::I64(self.pop().as_f32() as u64 as i64),
            Instr::I64TruncSatF64S => Val::I64(self.pop().as_f64() as i64),
            Instr::I64TruncSatF64U => Val::I64(self.pop().as_f64() as u64 as i64),
            _ => unreachable!("handled in run_body"),
        };
        self.push(out)
    }

    #[inline]
    fn bi32(&mut self, f: fn(i32, i32) -> i32) -> Val {
        let b = self.pop().as_i32();
        let a = self.pop().as_i32();
        Val::I32(f(a, b))
    }
    #[inline]
    fn bi64(&mut self, f: fn(i64, i64) -> i64) -> Val {
        let b = self.pop().as_i64();
        let a = self.pop().as_i64();
        Val::I64(f(a, b))
    }
    #[inline]
    fn bi64_cmp(&mut self, f: fn(i64, i64) -> bool) -> Val {
        let b = self.pop().as_i64();
        let a = self.pop().as_i64();
        Val::I32(i32::from(f(a, b)))
    }
    #[inline]
    fn bf32(&mut self, f: fn(f32, f32) -> f32) -> Val {
        let b = self.pop().as_f32();
        let a = self.pop().as_f32();
        Val::F32(f32_canon(f(a, b)))
    }
    #[inline]
    fn bf32_cmp(&mut self, f: fn(f32, f32) -> bool) -> Val {
        let b = self.pop().as_f32();
        let a = self.pop().as_f32();
        Val::I32(i32::from(f(a, b)))
    }
    #[inline]
    fn bf64(&mut self, f: fn(f64, f64) -> f64) -> Val {
        let b = self.pop().as_f64();
        let a = self.pop().as_f64();
        Val::F64(f64_canon(f(a, b)))
    }
    #[inline]
    fn bf64_cmp(&mut self, f: fn(f64, f64) -> bool) -> Val {
        let b = self.pop().as_f64();
        let a = self.pop().as_f64();
        Val::I32(i32::from(f(a, b)))
    }
}

#[inline]
fn f32_canon(x: f32) -> u32 {
    if x.is_nan() {
        0x7FC0_0000
    } else {
        x.to_bits()
    }
}

#[inline]
fn f64_canon(x: f64) -> u64 {
    if x.is_nan() {
        0x7FF8_0000_0000_0000
    } else {
        x.to_bits()
    }
}

#[inline]
fn f32_min(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        f32::NAN
    } else if a == 0.0 && b == 0.0 {
        f32::from_bits(a.to_bits() | b.to_bits())
    } else if a < b {
        a
    } else {
        b
    }
}

#[inline]
fn f32_max(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        f32::NAN
    } else if a == 0.0 && b == 0.0 {
        f32::from_bits(a.to_bits() & b.to_bits())
    } else if a > b {
        a
    } else {
        b
    }
}

#[inline]
fn f64_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == 0.0 && b == 0.0 {
        f64::from_bits(a.to_bits() | b.to_bits())
    } else if a < b {
        a
    } else {
        b
    }
}

#[inline]
fn f64_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == 0.0 && b == 0.0 {
        f64::from_bits(a.to_bits() & b.to_bits())
    } else if a > b {
        a
    } else {
        b
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wasm::parse_and_validate;

    fn header() -> Vec<u8> {
        vec![0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00]
    }
    fn section(id: u8, payload: &[u8]) -> Vec<u8> {
        let mut v = vec![id, payload.len() as u8];
        v.extend_from_slice(payload);
        v
    }
    fn run_export(
        m: &[u8],
        name: &str,
        args: &[Val],
        max_steps: u64,
    ) -> Result<Vec<Val>, WasmError> {
        let module = Rc::new(parse_and_validate(m).unwrap());
        let inst = instantiate(module.clone(), Imports::default(), &mut NoHost)?;
        let idx = module
            .exports
            .iter()
            .find_map(|e| match e.desc {
                ExportDesc::Func(i) if e.name == name => Some(i as usize),
                _ => None,
            })
            .unwrap();
        let f = inst.borrow().funcs[idx].clone();
        call_func_ref_with_limit(&f, args, &mut NoHost, max_steps)
    }

    #[test]
    fn executes_add_and_recursive_fib() {
        // (func (export "fib") (param i32) (result i32)
        //   local.get 0 i32.const 2 i32.lt_s
        //   if (result i32) local.get 0
        //   else local.get 0 i32.const 1 i32.sub call 0
        //        local.get 0 i32.const 2 i32.sub call 0 i32.add
        //   end)
        let mut m = header();
        m.extend(section(1, &[1, 0x60, 1, 0x7F, 1, 0x7F]));
        m.extend(section(3, &[1, 0]));
        m.extend(section(7, &[1, 3, b'f', b'i', b'b', 0, 0]));
        let body = [
            0, // 0 local groups
            0x20, 0, 0x41, 2, 0x48, // local.get 0 < 2
            0x04, 0x7F, // if (result i32)
            0x20, 0,    // local.get 0
            0x05, // else
            0x20, 0, 0x41, 1, 0x6B, 0x10, 0, // fib(n-1)
            0x20, 0, 0x41, 2, 0x6B, 0x10, 0,    // fib(n-2)
            0x6A, // i32.add
            0x0B, 0x0B,
        ];
        let mut code = vec![1, body.len() as u8];
        code.extend_from_slice(&body);
        m.extend(section(10, &code));

        assert_eq!(
            run_export(&m, "fib", &[Val::I32(10)], MAX_STEPS),
            Ok(vec![Val::I32(55)])
        );
    }

    #[test]
    fn enforces_step_limit_and_memory_bounds_and_div_traps() {
        // Infinite loop: (loop br 0 end)
        let mut loop_m = header();
        loop_m.extend(section(1, &[1, 0x60, 0, 0]));
        loop_m.extend(section(3, &[1, 0]));
        loop_m.extend(section(7, &[1, 1, b'l', 0, 0]));
        let body = [0, 0x03, 0x40, 0x0C, 0, 0x0B, 0x0B];
        let mut code = vec![1, body.len() as u8];
        code.extend_from_slice(&body);
        loop_m.extend(section(10, &code));
        assert!(run_export(&loop_m, "l", &[], 1_000).is_err());

        // Memory out-of-bounds + offset overflow trap
        let mut mem_m = header();
        mem_m.extend(section(1, &[1, 0x60, 1, 0x7F, 1, 0x7F]));
        mem_m.extend(section(3, &[1, 0]));
        mem_m.extend(section(5, &[1, 0, 1])); // 1 page = 65536 bytes
        mem_m.extend(section(7, &[1, 2, b'l', b'd', 0, 0]));
        let body = [0, 0x20, 0, 0x28, 2, 0, 0x0B];
        let mut code = vec![1, body.len() as u8];
        code.extend_from_slice(&body);
        mem_m.extend(section(10, &code));
        assert_eq!(
            run_export(&mem_m, "ld", &[Val::I32(65532)], MAX_STEPS),
            Ok(vec![Val::I32(0)])
        );
        assert!(run_export(&mem_m, "ld", &[Val::I32(65533)], MAX_STEPS).is_err());

        // Memory.grow capped at MAX_RUNTIME_MEM_PAGES
        let mut mem = Memory::new(1, None).unwrap();
        assert_eq!(mem.grow(1), 1);
        assert_eq!(mem.grow(MAX_RUNTIME_MEM_PAGES), -1);

        // Divide by zero & MIN / -1 traps
        let mut div_m = header();
        div_m.extend(section(1, &[1, 0x60, 2, 0x7F, 0x7F, 1, 0x7F]));
        div_m.extend(section(3, &[1, 0]));
        div_m.extend(section(7, &[1, 1, b'd', 0, 0]));
        let body = [0, 0x20, 0, 0x20, 1, 0x6D, 0x0B];
        let mut code = vec![1, body.len() as u8];
        code.extend_from_slice(&body);
        div_m.extend(section(10, &code));
        assert_eq!(
            run_export(&div_m, "d", &[Val::I32(10), Val::I32(3)], MAX_STEPS),
            Ok(vec![Val::I32(3)])
        );
        assert!(run_export(&div_m, "d", &[Val::I32(1), Val::I32(0)], MAX_STEPS).is_err());
        assert!(run_export(&div_m, "d", &[Val::I32(i32::MIN), Val::I32(-1)], MAX_STEPS).is_err());
    }

    fn one_fn_module(params: &[u8], results: &[u8], body: &[u8]) -> Vec<u8> {
        let mut m = header();
        let mut ty = vec![1, 0x60, params.len() as u8];
        ty.extend_from_slice(params);
        ty.push(results.len() as u8);
        ty.extend_from_slice(results);
        m.extend(section(1, &ty));
        m.extend(section(3, &[1, 0]));
        m.extend(section(7, &[1, 1, b'f', 0, 0]));
        let mut code = vec![1, (body.len() + 2) as u8, 0];
        code.extend_from_slice(body);
        code.push(0x0B);
        m.extend(section(10, &code));
        m
    }

    #[test]
    fn sign_ext_trunc_sat_and_padded_call_indirect() {
        // Sign-extension ops
        let m = one_fn_module(&[0x7F], &[0x7F], &[0x20, 0, 0xC0]);
        assert_eq!(
            run_export(&m, "f", &[Val::I32(0xFF)], MAX_STEPS),
            Ok(vec![Val::I32(-1)])
        );
        let m = one_fn_module(&[0x7F], &[0x7F], &[0x20, 0, 0xC1]);
        assert_eq!(
            run_export(&m, "f", &[Val::I32(0x8000)], MAX_STEPS),
            Ok(vec![Val::I32(-32768)])
        );
        let m = one_fn_module(&[0x7E], &[0x7E], &[0x20, 0, 0xC2]);
        assert_eq!(
            run_export(&m, "f", &[Val::I64(0x80)], MAX_STEPS),
            Ok(vec![Val::I64(-128)])
        );
        let m = one_fn_module(&[0x7E], &[0x7E], &[0x20, 0, 0xC3]);
        assert_eq!(
            run_export(&m, "f", &[Val::I64(0xFFFF)], MAX_STEPS),
            Ok(vec![Val::I64(-1)])
        );
        let m = one_fn_module(&[0x7E], &[0x7E], &[0x20, 0, 0xC4]);
        assert_eq!(
            run_export(&m, "f", &[Val::I64(0x8000_0000)], MAX_STEPS),
            Ok(vec![Val::I64(-2_147_483_648)])
        );

        // Saturating float-to-int (NaN -> 0, +/-inf -> MIN/MAX, -0.5 -> 0)
        let f32_s = one_fn_module(&[0x7D], &[0x7F], &[0x20, 0, 0xFC, 0x00]);
        assert_eq!(
            run_export(&f32_s, "f", &[Val::F32(f32::NAN.to_bits())], MAX_STEPS),
            Ok(vec![Val::I32(0)])
        );
        assert_eq!(
            run_export(&f32_s, "f", &[Val::F32(f32::INFINITY.to_bits())], MAX_STEPS),
            Ok(vec![Val::I32(i32::MAX)])
        );
        assert_eq!(
            run_export(
                &f32_s,
                "f",
                &[Val::F32(f32::NEG_INFINITY.to_bits())],
                MAX_STEPS
            ),
            Ok(vec![Val::I32(i32::MIN)])
        );
        let f32_u = one_fn_module(&[0x7D], &[0x7F], &[0x20, 0, 0xFC, 0x01]);
        assert_eq!(
            run_export(&f32_u, "f", &[Val::F32((-1.0_f32).to_bits())], MAX_STEPS),
            Ok(vec![Val::I32(0)])
        );
        assert_eq!(
            run_export(&f32_u, "f", &[Val::F32(f32::INFINITY.to_bits())], MAX_STEPS),
            Ok(vec![Val::I32(u32::MAX as i32)])
        );
        let f64_u = one_fn_module(&[0x7C], &[0x7E], &[0x20, 0, 0xFC, 0x07]);
        assert_eq!(
            run_export(&f64_u, "f", &[Val::F64(f64::NAN.to_bits())], MAX_STEPS),
            Ok(vec![Val::I64(0)])
        );
        assert_eq!(
            run_export(&f64_u, "f", &[Val::F64(f64::INFINITY.to_bits())], MAX_STEPS),
            Ok(vec![Val::I64(u64::MAX as i64)])
        );
        let f64_s = one_fn_module(&[0x7C], &[0x7E], &[0x20, 0, 0xFC, 0x06]);
        assert_eq!(
            run_export(
                &f64_s,
                "f",
                &[Val::F64(f64::NEG_INFINITY.to_bits())],
                MAX_STEPS
            ),
            Ok(vec![Val::I64(i64::MIN)])
        );

        // Unknown 0xFC sub-opcode rejected
        let bad_fc = one_fn_module(&[], &[], &[0xFC, 0x7F]);
        assert!(parse_and_validate(&bad_fc).is_err());

        // Overlong 0xFC LEB128 sub-opcode rejected
        let overlong_fc = one_fn_module(&[], &[], &[0xFC, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00]);
        assert!(parse_and_validate(&overlong_fc).is_err());

        // Padded LEB128 table index 0 (0x80, 0x00) accepted in call_indirect
        let mut ci = header();
        ci.extend(section(1, &[1, 0x60, 0, 1, 0x7F]));
        ci.extend(section(3, &[1, 0]));
        ci.extend(section(4, &[1, 0x70, 0, 1]));
        let body = [0, 0x41, 0, 0x11, 0, 0x80, 0x00, 0x0B];
        let mut code = vec![1, body.len() as u8];
        code.extend_from_slice(&body);
        ci.extend(section(10, &code));
        assert!(parse_and_validate(&ci).is_ok());

        // Non-zero table index rejected in call_indirect
        let mut ci_bad = header();
        ci_bad.extend(section(1, &[1, 0x60, 0, 1, 0x7F]));
        ci_bad.extend(section(3, &[1, 0]));
        ci_bad.extend(section(4, &[1, 0x70, 0, 1]));
        let body = [0, 0x41, 0, 0x11, 0, 0x81, 0x00, 0x0B];
        let mut code = vec![1, body.len() as u8];
        code.extend_from_slice(&body);
        ci_bad.extend(section(10, &code));
        assert!(parse_and_validate(&ci_bad).is_err());
    }

    #[test]
    fn bulk_memory_and_data_count() {
        // Module with 1 memory page, DataCount=1, passive data b"abcd",
        // exports: init(d,s,n), drop(), copy(d,s,n), fill(d,v,n), ld(a)->i32
        let mut m = header();
        m.extend(section(
            1,
            &[
                3, 0x60, 3, 0x7F, 0x7F, 0x7F, 0, // type 0: (i32,i32,i32)->()
                0x60, 0, 0, // type 1: ()->()
                0x60, 1, 0x7F, 1, 0x7F, // type 2: (i32)->i32
            ],
        ));
        m.extend(section(3, &[5, 0, 1, 0, 0, 2]));
        m.extend(section(5, &[1, 0, 1])); // 1 page = 65536 bytes
        m.extend(section(
            7,
            &[
                5, 4, b'i', b'n', b'i', b't', 0, 0, 4, b'd', b'r', b'o', b'p', 0, 1, 4, b'c', b'o',
                b'p', b'y', 0, 2, 4, b'f', b'i', b'l', b'l', 0, 3, 2, b'l', b'd', 0, 4,
            ],
        ));
        m.extend(section(12, &[1])); // DataCount = 1 (before Code section 10)
        let b_init = [0, 0x20, 0, 0x20, 1, 0x20, 2, 0xFC, 8, 0, 0, 0x0B];
        let b_drop = [0, 0xFC, 9, 0, 0x0B];
        let b_copy = [0, 0x20, 0, 0x20, 1, 0x20, 2, 0xFC, 10, 0, 0, 0x0B];
        let b_fill = [0, 0x20, 0, 0x20, 1, 0x20, 2, 0xFC, 11, 0, 0x0B];
        let b_ld = [0, 0x20, 0, 0x28, 2, 0, 0x0B];
        let mut code = vec![5];
        for b in [
            &b_init[..],
            &b_drop[..],
            &b_copy[..],
            &b_fill[..],
            &b_ld[..],
        ] {
            code.push(b.len() as u8);
            code.extend_from_slice(b);
        }
        m.extend(section(10, &code));
        m.extend(section(11, &[1, 1, 4, b'a', b'b', b'c', b'd'])); // passive

        let module = Rc::new(parse_and_validate(&m).unwrap());
        let inst = instantiate(module.clone(), Imports::default(), &mut NoHost).unwrap();
        let call = |name: &str, args: &[Val], max: u64| {
            let idx = module
                .exports
                .iter()
                .find_map(|e| match e.desc {
                    ExportDesc::Func(i) if e.name == name => Some(i as usize),
                    _ => None,
                })
                .unwrap();
            let f = inst.borrow().funcs[idx].clone();
            call_func_ref_with_limit(&f, args, &mut NoHost, max)
        };

        // memory.init passive segment into offset 0
        assert_eq!(
            call("init", &[Val::I32(0), Val::I32(0), Val::I32(4)], MAX_STEPS),
            Ok(vec![])
        );
        assert_eq!(
            call("ld", &[Val::I32(0)], MAX_STEPS),
            Ok(vec![Val::I32(i32::from_le_bytes(*b"abcd"))])
        );

        // overlapping memory.copy forward (dst > src) then backward (dst < src)
        assert_eq!(
            call("copy", &[Val::I32(1), Val::I32(0), Val::I32(3)], MAX_STEPS),
            Ok(vec![])
        );
        assert_eq!(
            call("ld", &[Val::I32(0)], MAX_STEPS),
            Ok(vec![Val::I32(i32::from_le_bytes(*b"aabc"))])
        );
        assert_eq!(
            call("copy", &[Val::I32(0), Val::I32(1), Val::I32(3)], MAX_STEPS),
            Ok(vec![])
        );
        assert_eq!(
            call("ld", &[Val::I32(0)], MAX_STEPS),
            Ok(vec![Val::I32(i32::from_le_bytes(*b"abcc"))])
        );

        // memory.fill + zero-len OOB trap + step-limit charging
        assert_eq!(
            call(
                "fill",
                &[Val::I32(0), Val::I32(0x42), Val::I32(4)],
                MAX_STEPS
            ),
            Ok(vec![])
        );
        assert_eq!(
            call("ld", &[Val::I32(0)], MAX_STEPS),
            Ok(vec![Val::I32(0x4242_4242)])
        );
        assert!(call(
            "fill",
            &[Val::I32(65536), Val::I32(0), Val::I32(0)],
            MAX_STEPS
        )
        .is_ok());
        assert!(call(
            "fill",
            &[Val::I32(65537), Val::I32(0), Val::I32(0)],
            MAX_STEPS
        )
        .is_err());
        assert!(call("fill", &[Val::I32(0), Val::I32(0), Val::I32(65536)], 10).is_err());
        assert!(call(
            "copy",
            &[Val::I32(65537), Val::I32(0), Val::I32(0)],
            MAX_STEPS
        )
        .is_err());

        // data.drop: n=0,src=0 still ok; n=1 traps
        assert_eq!(call("drop", &[], MAX_STEPS), Ok(vec![]));
        assert_eq!(
            call("init", &[Val::I32(0), Val::I32(0), Val::I32(0)], MAX_STEPS),
            Ok(vec![])
        );
        assert!(call("init", &[Val::I32(0), Val::I32(0), Val::I32(1)], MAX_STEPS).is_err());
        assert!(call(
            "init",
            &[Val::I32(65537), Val::I32(0), Val::I32(0)],
            MAX_STEPS
        )
        .is_err());

        // Missing DataCount with memory.init rejected
        let mut no_dc = header();
        no_dc.extend(section(1, &[1, 0x60, 0, 0]));
        no_dc.extend(section(3, &[1, 0]));
        no_dc.extend(section(5, &[1, 0, 1]));
        no_dc.extend(section(
            10,
            &[1, 10, 0, 0x41, 0, 0x41, 0, 0x41, 0, 0xFC, 8, 0, 0, 0x0B],
        ));
        no_dc.extend(section(11, &[1, 1, 1, 0xAA]));
        assert!(parse_and_validate(&no_dc).is_err());

        // DataCount mismatch rejected
        let mut bad_dc = header();
        bad_dc.extend(section(12, &[2]));
        bad_dc.extend(section(11, &[1, 1, 1, 0xAA]));
        assert!(parse_and_validate(&bad_dc).is_err());

        // Duplicate DataCount section rejected
        let mut dup_dc = header();
        dup_dc.extend(section(12, &[0]));
        dup_dc.extend(section(12, &[0]));
        assert!(parse_and_validate(&dup_dc).is_err());

        // DataCount after Code section rejected
        let mut late_dc = header();
        late_dc.extend(section(1, &[1, 0x60, 0, 0]));
        late_dc.extend(section(3, &[1, 0]));
        late_dc.extend(section(10, &[1, 2, 0, 0x0B]));
        late_dc.extend(section(12, &[0]));
        assert!(parse_and_validate(&late_dc).is_err());

        // Non-zero reserved byte on memory.fill rejected
        let mut bad_fill = header();
        bad_fill.extend(section(1, &[1, 0x60, 0, 0]));
        bad_fill.extend(section(3, &[1, 0]));
        bad_fill.extend(section(5, &[1, 0, 1]));
        bad_fill.extend(section(
            10,
            &[1, 10, 0, 0x41, 0, 0x41, 0, 0x41, 0, 0xFC, 11, 1, 0x0B],
        ));
        assert!(parse_and_validate(&bad_fill).is_err());
    }

    #[test]
    fn bulk_table_and_passive_elems() {
        // Table of 4 funcrefs, passive elem [f10, f20], declarative elem [f10]
        // exports: init(d,s,n), drop(), copy(d,s,n), call_t(i)->i32
        let mut m = header();
        m.extend(section(
            1,
            &[
                4, 0x60, 3, 0x7F, 0x7F, 0x7F, 0, // 0: (i32,i32,i32)->()
                0x60, 0, 0, // 1: ()->()
                0x60, 1, 0x7F, 1, 0x7F, // 2: (i32)->i32
                0x60, 0, 1, 0x7F, // 3: ()->i32
            ],
        ));
        m.extend(section(3, &[6, 0, 1, 0, 2, 3, 3])); // f4=10, f5=20
        m.extend(section(4, &[1, 0x70, 0, 4])); // table len 4
        m.extend(section(
            7,
            &[
                4, 4, b'i', b'n', b'i', b't', 0, 0, 4, b'd', b'r', b'o', b'p', 0, 1, 4, b'c', b'o',
                b'p', b'y', 0, 2, 6, b'c', b'a', b'l', b'l', b'_', b't', 0, 3,
            ],
        ));
        // elem 0: passive [f4, f5]; elem 1: declarative [f4]
        m.extend(section(9, &[2, 1, 0, 2, 4, 5, 3, 0, 1, 4]));
        let b_init = [0, 0x20, 0, 0x20, 1, 0x20, 2, 0xFC, 12, 0, 0, 0x0B];
        let b_drop = [0, 0xFC, 13, 0, 0x0B];
        let b_copy = [0, 0x20, 0, 0x20, 1, 0x20, 2, 0xFC, 14, 0, 0, 0x0B];
        let b_call = [0, 0x20, 0, 0x11, 3, 0, 0x0B];
        let b_10 = [0, 0x41, 10, 0x0B];
        let b_20 = [0, 0x41, 20, 0x0B];
        let mut code = vec![6];
        for b in [
            &b_init[..],
            &b_drop[..],
            &b_copy[..],
            &b_call[..],
            &b_10[..],
            &b_20[..],
        ] {
            code.push(b.len() as u8);
            code.extend_from_slice(b);
        }
        m.extend(section(10, &code));

        let module = Rc::new(parse_and_validate(&m).unwrap());
        let inst = instantiate(module.clone(), Imports::default(), &mut NoHost).unwrap();
        let call = |name: &str, args: &[Val]| {
            let idx = module
                .exports
                .iter()
                .find_map(|e| match e.desc {
                    ExportDesc::Func(i) if e.name == name => Some(i as usize),
                    _ => None,
                })
                .unwrap();
            let f = inst.borrow().funcs[idx].clone();
            call_func_ref(&f, args, &mut NoHost)
        };

        assert_eq!(
            call("init", &[Val::I32(0), Val::I32(0), Val::I32(2)]),
            Ok(vec![])
        );
        assert_eq!(call("call_t", &[Val::I32(0)]), Ok(vec![Val::I32(10)]));
        assert_eq!(call("call_t", &[Val::I32(1)]), Ok(vec![Val::I32(20)]));
        // Overlapping table.copy forward then backward
        assert_eq!(
            call("copy", &[Val::I32(1), Val::I32(0), Val::I32(2)]),
            Ok(vec![])
        );
        assert_eq!(call("call_t", &[Val::I32(2)]), Ok(vec![Val::I32(20)]));
        assert_eq!(
            call("copy", &[Val::I32(0), Val::I32(1), Val::I32(2)]),
            Ok(vec![])
        );
        assert_eq!(call("call_t", &[Val::I32(0)]), Ok(vec![Val::I32(10)]));
        assert_eq!(call("call_t", &[Val::I32(1)]), Ok(vec![Val::I32(20)]));
        // elem.drop
        assert_eq!(call("drop", &[]), Ok(vec![]));
        assert!(call("init", &[Val::I32(0), Val::I32(0), Val::I32(1)]).is_err());
        assert_eq!(
            call("init", &[Val::I32(0), Val::I32(0), Val::I32(0)]),
            Ok(vec![])
        );
        // Non-zero table index rejected in table.copy
        let mut bad_tc = header();
        bad_tc.extend(section(1, &[1, 0x60, 0, 0]));
        bad_tc.extend(section(3, &[1, 0]));
        bad_tc.extend(section(4, &[1, 0x70, 0, 1]));
        bad_tc.extend(section(
            10,
            &[1, 11, 0, 0x41, 0, 0x41, 0, 0x41, 0, 0xFC, 14, 1, 0, 0x0B],
        ));
        assert!(parse_and_validate(&bad_tc).is_err());
    }

    #[test]
    fn multi_value_blocks_loops_and_funcs() {
        // type 0: (i32, i32) -> (i32, i32)
        // type 1: (i32, i32, i32) -> (i32, i32)
        // type 2: (i32) -> (i32, i32)
        // type 3: (i32, i32) -> (i32)
        // f0 swap(a,b) -> (b,a)
        // f1 pair_sum_loop(n, acc): loop (type 0) using multi-value br_if
        // f2 cond_no_else(a,b,c): if (type 0) swap else (implicit!) end
        // f3 blk_br_table(sel): block (type 0) with br_table matching (i32,i32)
        let mut m = header();
        m.extend(section(
            1,
            &[
                4, 0x60, 2, 0x7F, 0x7F, 2, 0x7F, 0x7F, // 0
                0x60, 3, 0x7F, 0x7F, 0x7F, 2, 0x7F, 0x7F, // 1
                0x60, 1, 0x7F, 2, 0x7F, 0x7F, // 2
                0x60, 2, 0x7F, 0x7F, 1, 0x7F, // 3
            ],
        ));
        m.extend(section(3, &[4, 0, 0, 1, 2]));
        m.extend(section(
            7,
            &[
                4, 4, b's', b'w', b'a', b'p', 0, 0, 4, b'l', b'o', b'o', b'p', 0, 1, 4, b'c', b'o',
                b'n', b'd', 0, 2, 3, b'b', b'r', b't', 0, 3,
            ],
        ));
        // f0: swap(a, b) = (b, a) via block (type 0)
        let b_swap = [
            0, 0x20, 1, 0x20, 0, // push b, a
            0x02, 0, // block (type 0) (i32,i32)->(i32,i32)
            0x0C, 0, // br 0 carrying (b, a)
            0x0B, 0x0B,
        ];
        // f1: loop (type 0) accumulating sum(1..=n) in (cnt, acc)
        let b_loop = [
            0, 0x20, 0, 0x20, 1, // push n, acc
            0x03, 0, // loop (type 0): (i32,i32)->(i32,i32)
            0x21, 1, // local.set 1 (acc)
            0x22, 0, // local.tee 0 (cnt)
            0x20, 1, // local.get 1
            0x20, 0,    // local.get 0
            0x6A, // i32.add (acc+cnt)
            0x21, 1, // local.set 1
            0x41, 1, 0x6B, // cnt - 1
            0x22, 0, // local.tee 0
            0x20, 1, // push new acc
            0x20, 0, // push cnt-1 as cond
            0x0D, 0, // br_if 0 (carries [cnt-1, new_acc])
            0x0B, 0x0B,
        ];
        // f2: if (type 0) without else (params == results == (i32,i32))
        let b_cond = [
            0, 0x20, 0, 0x20, 1, // push a, b
            0x20, 2, // cond = c
            0x04, 0, // if (type 0)
            0x1A, 0x1A, // drop, drop
            0x20, 1, 0x20, 0, // push b, a
            0x0B, 0x0B,
        ];
        // f3: br_table carrying (i32, i32)
        let b_brt = [
            0, 0x41, 10, 0x41, 20, // push (10, 20)
            0x02, 0, // outer block (i32,i32)->(i32,i32)
            0x02, 0, // inner block (i32,i32)->(i32,i32)
            0x1A, 0x1A, // drop, drop
            0x41, 1, 0x41, 2, // push (1, 2)
            0x20, 0, // sel
            0x0E, 1, 0, 1, // 0 -> inner end (1,2), else -> outer end (1,2)
            0x0B, 0x1A, 0x1A, // inner fallthrough drops (1,2)
            0x41, 3, 0x41, 4, // push (3, 4)
            0x0B, 0x0B,
        ];
        let mut code = vec![4];
        for b in [&b_swap[..], &b_loop[..], &b_cond[..], &b_brt[..]] {
            code.push(b.len() as u8);
            code.extend_from_slice(b);
        }
        m.extend(section(10, &code));

        let module = Rc::new(parse_and_validate(&m).unwrap());
        let inst = instantiate(module.clone(), Imports::default(), &mut NoHost).unwrap();
        let call = |name: &str, args: &[Val]| {
            let idx = module
                .exports
                .iter()
                .find_map(|e| match e.desc {
                    ExportDesc::Func(i) if e.name == name => Some(i as usize),
                    _ => None,
                })
                .unwrap();
            let f = inst.borrow().funcs[idx].clone();
            call_func_ref(&f, args, &mut NoHost)
        };

        assert_eq!(
            call("swap", &[Val::I32(1), Val::I32(2)]),
            Ok(vec![Val::I32(2), Val::I32(1)])
        );
        assert_eq!(
            call("loop", &[Val::I32(5), Val::I32(0)]),
            Ok(vec![Val::I32(0), Val::I32(15)])
        );
        assert_eq!(
            call("cond", &[Val::I32(7), Val::I32(9), Val::I32(0)]),
            Ok(vec![Val::I32(7), Val::I32(9)])
        );
        assert_eq!(
            call("cond", &[Val::I32(7), Val::I32(9), Val::I32(1)]),
            Ok(vec![Val::I32(9), Val::I32(7)])
        );
        assert_eq!(
            call("brt", &[Val::I32(0)]),
            Ok(vec![Val::I32(3), Val::I32(4)])
        );
        assert_eq!(
            call("brt", &[Val::I32(1)]),
            Ok(vec![Val::I32(1), Val::I32(2)])
        );

        // Reject if without else when params != results
        let mut bad_if = header();
        bad_if.extend(section(1, &[1, 0x60, 1, 0x7F, 2, 0x7F, 0x7F]));
        bad_if.extend(section(3, &[1, 0]));
        bad_if.extend(section(
            10,
            &[1, 10, 0, 0x41, 1, 0x41, 1, 0x04, 0, 0x41, 2, 0x0B, 0x0B],
        ));
        assert!(parse_and_validate(&bad_if).is_err());

        // Reject invalid negative block type (-5)
        let mut bad_bt = header();
        bad_bt.extend(section(1, &[1, 0x60, 0, 0]));
        bad_bt.extend(section(3, &[1, 0]));
        bad_bt.extend(section(10, &[1, 5, 0, 0x02, 0x7B, 0x0B, 0x0B]));
        assert!(parse_and_validate(&bad_bt).is_err());
    }
}
