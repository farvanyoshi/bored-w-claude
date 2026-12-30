//! JavaScript `WebAssembly` API backed by the pure-Rust interpreter in [`crate::wasm`].

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::bigint::BigInt;
use crate::binary::Buffer;
use crate::object::*;
use crate::value::*;
use crate::vm::{Call, JsResult, Vm};
use crate::wasm::exec::{self, FuncRef, Global, HostEnv, Imports, Instance, Memory, Table, Val};
use crate::wasm::types::{ExportDesc, GlobalType, ImportDesc, Module, ValType};
use crate::wasm::{self, WasmErrKind, WasmError, MAX_TABLE_ELEMS};

/// Prototypes stored as `HostData` on the global `WebAssembly` object.
struct WasmProtos {
    compile_error: ObjRef,
    link_error: ObjRef,
    runtime_error: ObjRef,
    module: ObjRef,
    instance: ObjRef,
    memory: ObjRef,
    table: ObjRef,
    global: ObjRef,
}

impl HostData for WasmProtos {
    fn trace(&self, out: &mut Vec<ObjRef>) {
        out.extend([
            self.compile_error,
            self.link_error,
            self.runtime_error,
            self.module,
            self.instance,
            self.memory,
            self.table,
            self.global,
        ]);
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn class_name(&self) -> &'static str {
        "WebAssembly"
    }
}

struct WasmModuleData(Rc<Module>);

impl HostData for WasmModuleData {
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn class_name(&self) -> &'static str {
        "WebAssembly.Module"
    }
}

#[derive(Clone)]
struct SyncMem {
    mem: Rc<RefCell<Memory>>,
    buf: Rc<RefCell<Option<ObjRef>>>,
    pre_len: Rc<Cell<usize>>,
}

impl SyncMem {
    /// Move live bytes from JS `ArrayBuffer` into `exec::Memory` before entering Wasm.
    fn sync_in(&self, vm: &mut Vm) {
        let Some(buf_ref) = *self.buf.borrow() else {
            self.pre_len.set(self.mem.borrow().bytes.len());
            return;
        };
        if let Kind::ArrayBuffer(b) = &mut vm.heap.get_mut(buf_ref).kind {
            if !b.detached {
                let mut m = self.mem.borrow_mut();
                if m.bytes.is_empty() && !b.data.is_empty() {
                    std::mem::swap(&mut m.bytes, &mut b.data);
                }
                self.pre_len.set(m.bytes.len());
            }
        }
    }

    /// Move bytes back into JS `ArrayBuffer` (detaching old buffer if `memory.grow` ran).
    fn sync_out(&self, vm: &mut Vm) {
        let Some(buf_ref) = *self.buf.borrow() else {
            return;
        };
        let grew = self.mem.borrow().bytes.len() != self.pre_len.get();
        if grew {
            if let Kind::ArrayBuffer(b) = &mut vm.heap.get_mut(buf_ref).kind {
                b.detached = true;
                b.data.clear();
            }
            *self.buf.borrow_mut() = None;
            return;
        }
        if let Kind::ArrayBuffer(b) = &mut vm.heap.get_mut(buf_ref).kind {
            if !b.detached {
                let mut m = self.mem.borrow_mut();
                if b.data.is_empty() && !m.bytes.is_empty() {
                    std::mem::swap(&mut m.bytes, &mut b.data);
                }
            }
        }
    }
}

struct WasmMemoryData {
    sync: SyncMem,
}

impl HostData for WasmMemoryData {
    fn trace(&self, out: &mut Vec<ObjRef>) {
        if let Some(b) = *self.sync.buf.borrow() {
            out.push(b);
        }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn class_name(&self) -> &'static str {
        "WebAssembly.Memory"
    }
}

struct WasmTableData {
    table: Rc<RefCell<Table>>,
    /// JS wrappers kept alive for elements stored in the table.
    wrappers: Rc<RefCell<Vec<Option<ObjRef>>>>,
    /// Owning instance objects whose functions were written into this table.
    owners: Rc<RefCell<Vec<ObjRef>>>,
}

impl HostData for WasmTableData {
    fn trace(&self, out: &mut Vec<ObjRef>) {
        for w in self.wrappers.borrow().iter().flatten() {
            out.push(*w);
        }
        out.extend(self.owners.borrow().iter().copied());
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn class_name(&self) -> &'static str {
        "WebAssembly.Table"
    }
}

struct WasmGlobalData {
    global: Rc<RefCell<Global>>,
}

impl HostData for WasmGlobalData {
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn class_name(&self) -> &'static str {
        "WebAssembly.Global"
    }
}

struct WasmInstanceData {
    _inst: Rc<RefCell<Instance>>,
    host_fns: Rc<RefCell<Vec<ObjRef>>>,
    sync_mems: Rc<RefCell<Vec<SyncMem>>>,
}

impl HostData for WasmInstanceData {
    fn trace(&self, out: &mut Vec<ObjRef>) {
        out.extend(self.host_fns.borrow().iter().copied());
        for sm in self.sync_mems.borrow().iter() {
            if let Some(b) = *sm.buf.borrow() {
                out.push(b);
            }
        }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn class_name(&self) -> &'static str {
        "WebAssembly.Instance"
    }
}

struct WasmFuncData {
    func: FuncRef,
    host_fns: Rc<RefCell<Vec<ObjRef>>>,
    sync_mems: Rc<RefCell<Vec<SyncMem>>>,
    /// Keep owning instance alive so `FuncRef::Wasm`'s `Weak` stays valid.
    inst: Option<Rc<RefCell<Instance>>>,
}

impl HostData for WasmFuncData {
    fn trace(&self, out: &mut Vec<ObjRef>) {
        out.extend(self.host_fns.borrow().iter().copied());
        for sm in self.sync_mems.borrow().iter() {
            if let Some(b) = *sm.buf.borrow() {
                out.push(b);
            }
        }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn class_name(&self) -> &'static str {
        "Function"
    }
}

fn wasm_obj(vm: &Vm) -> Option<ObjRef> {
    let k = PropKey::Str(JsStr::new("WebAssembly"));
    match vm.heap.get(vm.global).props.get(&k)?.slot {
        Slot::Data(Value::Obj(o)) => Some(*o),
        _ => None,
    }
}

fn with_protos<R>(vm: &Vm, f: impl FnOnce(&WasmProtos) -> R) -> Option<R> {
    let o = wasm_obj(vm)?;
    match &vm.heap.get(o).kind {
        Kind::Host(h) => h.as_any().downcast_ref::<WasmProtos>().map(f),
        _ => None,
    }
}

fn wasm_err(vm: &mut Vm, err: WasmError) -> Value {
    let proto = with_protos(vm, |p| match err.kind {
        WasmErrKind::Compile => p.compile_error,
        WasmErrKind::Link => p.link_error,
        WasmErrKind::Runtime => p.runtime_error,
    })
    .unwrap_or(vm.realm.error_proto);
    Value::Obj(vm.make_error(proto, &err.message))
}

fn err_ctor_for(vm: &mut Vm, c: &Call, kind: WasmErrKind) -> JsResult {
    let default_proto = with_protos(vm, |p| match kind {
        WasmErrKind::Compile => p.compile_error,
        WasmErrKind::Link => p.link_error,
        WasmErrKind::Runtime => p.runtime_error,
    })
    .unwrap_or(vm.realm.error_proto);
    let nt = c.new_target.unwrap_or(c.callee);
    let proto = vm.proto_from_ctor(nt, default_proto)?;
    let msg = c.arg(0);
    let m = if msg.is_undefined() {
        String::new()
    } else {
        vm.to_string(&msg)?.to_rust()
    };
    let e = vm.make_error(proto, &m);
    if msg.is_undefined() {
        let mk = vm.names.message.clone();
        vm.heap.get_mut(e).props.remove(&mk);
    }
    Ok(Value::Obj(e))
}

fn compile_error_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    err_ctor_for(vm, c, WasmErrKind::Compile)
}
fn link_error_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    err_ctor_for(vm, c, WasmErrKind::Link)
}
fn runtime_error_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    err_ctor_for(vm, c, WasmErrKind::Runtime)
}

/// Extract bytes from an `ArrayBuffer`, `TypedArray`, or `DataView`.
fn read_buffer_source(vm: &mut Vm, v: &Value) -> Result<Vec<u8>, Value> {
    let Value::Obj(o) = *v else {
        return vm.type_error("WebAssembly argument must be a BufferSource");
    };
    let (buf_ref, off, len) = match &vm.heap.get(o).kind {
        Kind::ArrayBuffer(b) => {
            if b.detached {
                return vm.type_error("Cannot use a detached ArrayBuffer");
            }
            return Ok(b.data.clone());
        }
        Kind::TypedArray(t) => (t.buffer, t.byte_offset, t.length.map(|l| l * t.kind.size())),
        Kind::DataView(d) => (d.buffer, d.byte_offset, d.byte_length),
        _ => return vm.type_error("WebAssembly argument must be a BufferSource"),
    };
    match &vm.heap.get(buf_ref).kind {
        Kind::ArrayBuffer(b) => {
            if b.detached {
                return vm.type_error("Cannot use a detached ArrayBuffer");
            }
            let end = len.map_or(b.data.len(), |l| off.saturating_add(l).min(b.data.len()));
            let start = off.min(end);
            Ok(b.data[start..end].to_vec())
        }
        _ => vm.type_error("Invalid backing buffer"),
    }
}

fn parse_val_type(s: &str) -> Option<ValType> {
    match s {
        "i32" => Some(ValType::I32),
        "i64" => Some(ValType::I64),
        "f32" => Some(ValType::F32),
        "f64" => Some(ValType::F64),
        _ => None,
    }
}

fn js_to_wasm(vm: &mut Vm, v: &Value, ty: ValType) -> Result<Val, Value> {
    match ty {
        ValType::I32 => {
            let n = vm.to_number(v)?;
            Ok(Val::I32(crate::conv::f64_to_int32(n)))
        }
        ValType::I64 => match v {
            Value::BigInt(b) => Ok(Val::I64(b.to_u64_wrapping() as i64)),
            _ => vm.type_error("Cannot convert non-BigInt to WebAssembly i64"),
        },
        ValType::F32 => Ok(Val::F32((vm.to_number(v)? as f32).to_bits())),
        ValType::F64 => Ok(Val::F64(vm.to_number(v)?.to_bits())),
    }
}

fn wasm_to_js(val: Val) -> Value {
    match val {
        Val::I32(v) => Value::Num(v as f64),
        Val::I64(v) => Value::BigInt(Rc::new(BigInt::from_i64(v))),
        Val::F32(b) => Value::Num(f32::from_bits(b) as f64),
        Val::F64(b) => Value::Num(f64::from_bits(b)),
    }
}

fn kind_name(desc: &ImportDesc) -> &'static str {
    match desc {
        ImportDesc::Func(_) => "function",
        ImportDesc::Table(_) => "table",
        ImportDesc::Mem(_) => "memory",
        ImportDesc::Global(_) => "global",
    }
}

fn export_kind_name(desc: &ExportDesc) -> &'static str {
    match desc {
        ExportDesc::Func(_) => "function",
        ExportDesc::Table(_) => "table",
        ExportDesc::Mem(_) => "memory",
        ExportDesc::Global(_) => "global",
    }
}

/// Wrapper for a `HostEnv` that converts host return values using the exact `FuncType`.
struct TypedHostEnv<'a> {
    vm: &'a mut Vm,
    host_fns: Rc<RefCell<Vec<ObjRef>>>,
    host_tys: Vec<Box<[ValType]>>,
    sync_mems: Rc<RefCell<Vec<SyncMem>>>,
    err: Option<Value>,
}

impl HostEnv for TypedHostEnv<'_> {
    fn tick(&mut self) -> Result<(), WasmError> {
        if let Err(e) = self.vm.tick() {
            let msg = self.vm.error_text(&e);
            self.err = Some(e);
            return Err(WasmError::runtime(msg));
        }
        Ok(())
    }

    fn call_host(&mut self, id: u32, args: &[Val]) -> Result<Vec<Val>, WasmError> {
        let fobj = *self
            .host_fns
            .borrow()
            .get(id as usize)
            .ok_or_else(|| WasmError::runtime("missing host function"))?;
        let ret_tys = self.host_tys.get(id as usize).map(|b| &**b).unwrap_or(&[]);
        let syncs = self.sync_mems.borrow().clone();
        for sm in &syncs {
            sm.sync_out(self.vm);
        }
        let js_args: Vec<Value> = args.iter().map(|&v| wasm_to_js(v)).collect();
        let res = self.vm.call(&Value::Obj(fobj), Value::Undefined, &js_args);
        let out = match res {
            Ok(v) => match ret_tys.len() {
                0 => Ok(Vec::new()),
                1 => js_to_wasm(self.vm, &v, ret_tys[0])
                    .map(|w| vec![w])
                    .map_err(|e| {
                        let msg = self.vm.error_text(&e);
                        self.err = Some(e);
                        WasmError::runtime(msg)
                    }),
                n => {
                    let convert = (|| -> Result<Vec<Val>, Value> {
                        let items = self.vm.iterate_to_vec(&v)?;
                        if items.len() != n {
                            return self.vm.type_error(format!(
                                "Expected {n} return values from host function, got {}",
                                items.len()
                            ));
                        }
                        let mut vals = Vec::with_capacity(n);
                        for (item, &ty) in items.iter().zip(ret_tys) {
                            vals.push(js_to_wasm(self.vm, item, ty)?);
                        }
                        Ok(vals)
                    })();
                    convert.map_err(|e| {
                        let msg = self.vm.error_text(&e);
                        self.err = Some(e);
                        WasmError::runtime(msg)
                    })
                }
            },
            Err(e) => {
                let msg = self.vm.error_text(&e);
                self.err = Some(e);
                Err(WasmError::runtime(msg))
            }
        };
        for sm in &syncs {
            sm.sync_in(self.vm);
        }
        out
    }
}

fn exported_fn_call(vm: &mut Vm, c: &Call) -> JsResult {
    let data_obj = match &vm.heap.get(c.callee).kind {
        Kind::Native(n) => match n.data {
            Value::Obj(o) => o,
            _ => return vm.type_error("Invalid WebAssembly function"),
        },
        _ => return vm.type_error("Invalid WebAssembly function"),
    };
    let (func, host_fns, sync_mems, _inst) = match &vm.heap.get(data_obj).kind {
        Kind::Host(h) => match h.as_any().downcast_ref::<WasmFuncData>() {
            Some(d) => (
                d.func.clone(),
                d.host_fns.clone(),
                d.sync_mems.clone(),
                d.inst.clone(),
            ),
            None => return vm.type_error("Invalid WebAssembly function"),
        },
        _ => return vm.type_error("Invalid WebAssembly function"),
    };
    let ty = func.ty().clone();
    let mut args = Vec::with_capacity(ty.params.len());
    for (i, &pty) in ty.params.iter().enumerate() {
        args.push(js_to_wasm(vm, &c.arg(i), pty)?);
    }
    let syncs = sync_mems.borrow().clone();
    for sm in &syncs {
        sm.sync_in(vm);
    }
    // Extract host result types from the instance's imported functions.
    let host_tys = _inst
        .as_ref()
        .map(|ir| {
            ir.borrow()
                .funcs
                .iter()
                .filter_map(|f| match f {
                    FuncRef::Host { ty, .. } => Some(ty.results.clone()),
                    FuncRef::Wasm { .. } => None,
                })
                .collect()
        })
        .unwrap_or_default();
    let (res, saved_err) = {
        let mut env = TypedHostEnv {
            vm,
            host_fns,
            host_tys,
            sync_mems: sync_mems.clone(),
            err: None,
        };
        let r = exec::call_func_ref(&func, &args, &mut env);
        (r, env.err)
    };
    for sm in &syncs {
        sm.sync_out(vm);
    }
    match res {
        Ok(vs) => match vs.len() {
            0 => Ok(Value::Undefined),
            1 => Ok(wasm_to_js(vs[0])),
            _ => {
                let items = vs.into_iter().map(wasm_to_js).collect();
                Ok(Value::Obj(vm.new_array(items)))
            }
        },
        Err(e) => {
            if let Some(js_err) = saved_err {
                Err(js_err)
            } else {
                Err(wasm_err(vm, e))
            }
        }
    }
}

fn wrap_wasm_func(
    vm: &mut Vm,
    func: FuncRef,
    host_fns: Rc<RefCell<Vec<ObjRef>>>,
    sync_mems: Rc<RefCell<Vec<SyncMem>>>,
    inst: Option<Rc<RefCell<Instance>>>,
    name: &str,
) -> ObjRef {
    let arity = func.ty().params.len() as u32;
    let data = vm.heap.alloc(Object::new(
        None,
        Kind::Host(Box::new(WasmFuncData {
            func,
            host_fns,
            sync_mems,
            inst,
        })),
    ));
    vm.native_with_data(name, arity, exported_fn_call, Value::Obj(data))
}

fn wrap_module(vm: &mut Vm, m: Rc<Module>) -> ObjRef {
    let proto = with_protos(vm, |p| p.module).unwrap_or(vm.realm.object_proto);
    vm.heap.alloc(Object::new(
        Some(proto),
        Kind::Host(Box::new(WasmModuleData(m))),
    ))
}

fn get_module(vm: &mut Vm, v: &Value) -> Result<Rc<Module>, Value> {
    if let Value::Obj(o) = *v {
        if let Kind::Host(h) = &vm.heap.get(o).kind {
            if let Some(d) = h.as_any().downcast_ref::<WasmModuleData>() {
                return Ok(d.0.clone());
            }
        }
    }
    vm.type_error("Expected a WebAssembly.Module")
}

fn wrap_memory(vm: &mut Vm, sync: SyncMem) -> ObjRef {
    let proto = with_protos(vm, |p| p.memory).unwrap_or(vm.realm.object_proto);
    vm.heap.alloc(Object::new(
        Some(proto),
        Kind::Host(Box::new(WasmMemoryData { sync })),
    ))
}

fn wrap_table(vm: &mut Vm, table: Rc<RefCell<Table>>) -> ObjRef {
    let len = table.borrow().elems.len();
    let proto = with_protos(vm, |p| p.table).unwrap_or(vm.realm.object_proto);
    vm.heap.alloc(Object::new(
        Some(proto),
        Kind::Host(Box::new(WasmTableData {
            table,
            wrappers: Rc::new(RefCell::new(vec![None; len])),
            owners: Rc::new(RefCell::new(Vec::new())),
        })),
    ))
}

fn wrap_global(vm: &mut Vm, global: Rc<RefCell<Global>>) -> ObjRef {
    let proto = with_protos(vm, |p| p.global).unwrap_or(vm.realm.object_proto);
    vm.heap.alloc(Object::new(
        Some(proto),
        Kind::Host(Box::new(WasmGlobalData { global })),
    ))
}

fn instantiate_module(vm: &mut Vm, module: Rc<Module>, import_obj: Value) -> Result<ObjRef, Value> {
    let mut imports = Imports::default();
    let host_fns = Rc::new(RefCell::new(Vec::new()));
    let mut host_tys = Vec::new();
    let sync_mems = Rc::new(RefCell::new(Vec::new()));
    let mut imported_table_owners = Vec::new();

    if !module.imports.is_empty() && import_obj.as_obj().is_none() {
        return vm.type_error("Imports argument must be an object");
    }

    for imp in &module.imports {
        let mk = PropKey::Str(JsStr::new(&imp.module));
        let mod_val = vm.get(&import_obj, &mk)?;
        if mod_val.as_obj().is_none() {
            return Err(wasm_err(
                vm,
                WasmError::link(format!("import module '{}' is not an object", imp.module)),
            ));
        }
        let nk = PropKey::Str(JsStr::new(&imp.name));
        let val = vm.get(&mod_val, &nk)?;
        match &imp.desc {
            ImportDesc::Func(ti) => {
                let ty = module.types[*ti as usize].clone();
                let Value::Obj(fo) = val else {
                    return Err(wasm_err(
                        vm,
                        WasmError::link(format!(
                            "import '{}.{}' is not a function",
                            imp.module, imp.name
                        )),
                    ));
                };
                if !vm.heap.get(fo).is_callable() {
                    return Err(wasm_err(
                        vm,
                        WasmError::link(format!(
                            "import '{}.{}' is not a function",
                            imp.module, imp.name
                        )),
                    ));
                }
                // Check if this is already a wrapped Wasm function.
                let existing = match &vm.heap.get(fo).kind {
                    Kind::Native(n) => match n.data {
                        Value::Obj(do_) => match &vm.heap.get(do_).kind {
                            Kind::Host(h) => h
                                .as_any()
                                .downcast_ref::<WasmFuncData>()
                                .map(|d| d.func.clone()),
                            _ => None,
                        },
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(wf) = existing {
                    if wf.ty() != &ty {
                        return Err(wasm_err(
                            vm,
                            WasmError::link("imported function signature mismatch"),
                        ));
                    }
                    imports.funcs.push(wf);
                } else {
                    let id = host_fns.borrow().len() as u32;
                    host_fns.borrow_mut().push(fo);
                    host_tys.push(ty.results.clone());
                    imports.funcs.push(FuncRef::Host { id, ty });
                }
            }
            ImportDesc::Mem(_) => {
                let sm = match val {
                    Value::Obj(o) => match &vm.heap.get(o).kind {
                        Kind::Host(h) => h
                            .as_any()
                            .downcast_ref::<WasmMemoryData>()
                            .map(|d| d.sync.clone()),
                        _ => None,
                    },
                    _ => None,
                }
                .ok_or_else(|| {
                    wasm_err(
                        vm,
                        WasmError::link(format!(
                            "import '{}.{}' is not a Memory",
                            imp.module, imp.name
                        )),
                    )
                })?;
                sm.sync_in(vm);
                imports.memories.push(sm.mem.clone());
                sync_mems.borrow_mut().push(sm);
            }
            ImportDesc::Table(_) => {
                let (tb, owners) = match val {
                    Value::Obj(o) => match &vm.heap.get(o).kind {
                        Kind::Host(h) => h
                            .as_any()
                            .downcast_ref::<WasmTableData>()
                            .map(|d| (d.table.clone(), d.owners.clone())),
                        _ => None,
                    },
                    _ => None,
                }
                .ok_or_else(|| {
                    wasm_err(
                        vm,
                        WasmError::link(format!(
                            "import '{}.{}' is not a Table",
                            imp.module, imp.name
                        )),
                    )
                })?;
                imports.tables.push(tb);
                imported_table_owners.push(owners);
            }
            ImportDesc::Global(gt) => {
                let g = match &val {
                    Value::Obj(o) => match &vm.heap.get(*o).kind {
                        Kind::Host(h) => h
                            .as_any()
                            .downcast_ref::<WasmGlobalData>()
                            .map(|d| d.global.clone()),
                        _ => None,
                    },
                    Value::Num(_) if gt.val_type != ValType::I64 && !gt.mutable => {
                        let wv = js_to_wasm(vm, &val, gt.val_type)?;
                        Some(Rc::new(RefCell::new(Global::new(wv, *gt))))
                    }
                    Value::BigInt(_) if gt.val_type == ValType::I64 && !gt.mutable => {
                        let wv = js_to_wasm(vm, &val, gt.val_type)?;
                        Some(Rc::new(RefCell::new(Global::new(wv, *gt))))
                    }
                    _ => None,
                }
                .ok_or_else(|| {
                    wasm_err(
                        vm,
                        WasmError::link(format!(
                            "import '{}.{}' is not a compatible Global",
                            imp.module, imp.name
                        )),
                    )
                })?;
                imports.globals.push(g);
            }
        }
    }

    let syncs = sync_mems.borrow().clone();
    let mut created_inst = None;
    let (res, saved_err) = {
        let mut env = TypedHostEnv {
            vm,
            host_fns: host_fns.clone(),
            host_tys,
            sync_mems: sync_mems.clone(),
            err: None,
        };
        let r = exec::instantiate_keeping(module.clone(), imports, &mut env, &mut created_inst);
        (r, env.err)
    };
    for sm in &syncs {
        sm.sync_out(vm);
    }
    let inst = match res {
        Ok(i) => i,
        Err(e) => {
            // If element segments populated an imported table before `start` trapped,
            // keep the instance alive via the table's GC-traced owners list.
            if let Some(ci) = created_inst {
                if !imported_table_owners.is_empty() && !module.elems.is_empty() {
                    let proto = with_protos(vm, |p| p.instance).unwrap_or(vm.realm.object_proto);
                    let holder = vm.heap.alloc(Object::new(
                        Some(proto),
                        Kind::Host(Box::new(WasmInstanceData {
                            _inst: ci,
                            host_fns: host_fns.clone(),
                            sync_mems: sync_mems.clone(),
                        })),
                    ));
                    for owners in &imported_table_owners {
                        owners.borrow_mut().push(holder);
                    }
                }
            }
            if let Some(js_err) = saved_err {
                return Err(js_err);
            }
            return Err(wasm_err(vm, e));
        }
    };

    // Build `exports` null-prototype object.
    let exports_obj = vm.new_object_with_proto(None);
    let inst_ref = inst.borrow();
    let mem_wrappers: Vec<ObjRef> = inst_ref
        .memories
        .iter()
        .map(|m| {
            let found = sync_mems
                .borrow()
                .iter()
                .find(|s| Rc::ptr_eq(&s.mem, m))
                .cloned();
            if let Some(sm) = found {
                wrap_memory(vm, sm)
            } else {
                let sm = SyncMem {
                    mem: m.clone(),
                    buf: Rc::new(RefCell::new(None)),
                    pre_len: Rc::new(Cell::new(m.borrow().bytes.len())),
                };
                sync_mems.borrow_mut().push(sm.clone());
                wrap_memory(vm, sm)
            }
        })
        .collect();
    let tbl_wrappers: Vec<ObjRef> = inst_ref
        .tables
        .iter()
        .map(|t| wrap_table(vm, t.clone()))
        .collect();
    let glob_wrappers: Vec<ObjRef> = inst_ref
        .globals
        .iter()
        .map(|g| wrap_global(vm, g.clone()))
        .collect();
    let funcs_snapshot = inst_ref.funcs.clone();
    drop(inst_ref);

    for exp in &module.exports {
        let val = match exp.desc {
            ExportDesc::Func(i) => {
                let f = funcs_snapshot[i as usize].clone();
                Value::Obj(wrap_wasm_func(
                    vm,
                    f,
                    host_fns.clone(),
                    sync_mems.clone(),
                    Some(inst.clone()),
                    &exp.name,
                ))
            }
            ExportDesc::Mem(i) => Value::Obj(mem_wrappers[i as usize]),
            ExportDesc::Table(i) => Value::Obj(tbl_wrappers[i as usize]),
            ExportDesc::Global(i) => Value::Obj(glob_wrappers[i as usize]),
        };
        let k = PropKey::Str(JsStr::new(&exp.name));
        vm.heap
            .get_mut(exports_obj)
            .props
            .insert(k, Prop::data(val, ENUMERABLE));
    }
    vm.heap.get_mut(exports_obj).extensible = false;

    let proto = with_protos(vm, |p| p.instance).unwrap_or(vm.realm.object_proto);
    let obj = vm.heap.alloc(Object::new(
        Some(proto),
        Kind::Host(Box::new(WasmInstanceData {
            _inst: inst,
            host_fns,
            sync_mems,
        })),
    ));
    let ek = PropKey::Str(JsStr::new("exports"));
    vm.heap
        .get_mut(obj)
        .props
        .insert(ek, Prop::data(Value::Obj(exports_obj), CONFIGURABLE));
    if !module.elems.is_empty() {
        for owners in &imported_table_owners {
            owners.borrow_mut().push(obj);
        }
    }
    Ok(obj)
}

fn validate_fn(vm: &mut Vm, c: &Call) -> JsResult {
    let bytes = read_buffer_source(vm, &c.arg(0))?;
    Ok(Value::Bool(wasm::parse_and_validate(&bytes).is_ok()))
}

fn module_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    if c.new_target.is_none() {
        return vm.type_error("WebAssembly.Module requires 'new'");
    }
    let bytes = read_buffer_source(vm, &c.arg(0))?;
    match wasm::parse_and_validate(&bytes) {
        Ok(m) => Ok(Value::Obj(wrap_module(vm, Rc::new(m)))),
        Err(e) => Err(wasm_err(vm, e)),
    }
}

fn module_exports(vm: &mut Vm, c: &Call) -> JsResult {
    let m = get_module(vm, &c.arg(0))?;
    let mut items = Vec::with_capacity(m.exports.len());
    for exp in &m.exports {
        let o = vm.new_object();
        vm.heap.get_mut(o).props.insert(
            PropKey::Str(JsStr::new("name")),
            Prop::data(Value::str(&exp.name), WEC),
        );
        vm.heap.get_mut(o).props.insert(
            PropKey::Str(JsStr::new("kind")),
            Prop::data(Value::str(export_kind_name(&exp.desc)), WEC),
        );
        items.push(Value::Obj(o));
    }
    Ok(Value::Obj(vm.new_array(items)))
}

fn module_imports(vm: &mut Vm, c: &Call) -> JsResult {
    let m = get_module(vm, &c.arg(0))?;
    let mut items = Vec::with_capacity(m.imports.len());
    for imp in &m.imports {
        let o = vm.new_object();
        vm.heap.get_mut(o).props.insert(
            PropKey::Str(JsStr::new("module")),
            Prop::data(Value::str(&imp.module), WEC),
        );
        vm.heap.get_mut(o).props.insert(
            PropKey::Str(JsStr::new("name")),
            Prop::data(Value::str(&imp.name), WEC),
        );
        vm.heap.get_mut(o).props.insert(
            PropKey::Str(JsStr::new("kind")),
            Prop::data(Value::str(kind_name(&imp.desc)), WEC),
        );
        items.push(Value::Obj(o));
    }
    Ok(Value::Obj(vm.new_array(items)))
}

fn instance_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    if c.new_target.is_none() {
        return vm.type_error("WebAssembly.Instance requires 'new'");
    }
    let m = get_module(vm, &c.arg(0))?;
    Ok(Value::Obj(instantiate_module(vm, m, c.arg(1))?))
}

fn to_u32_limit(vm: &mut Vm, v: &Value, name: &str) -> Result<u32, Value> {
    let n = vm.to_number(v)?;
    if !n.is_finite() || n < 0.0 || n > u32::MAX as f64 {
        return Err(vm.make_range_error(&format!("Invalid WebAssembly {name}")));
    }
    Ok(n.trunc() as u32)
}

fn memory_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    if c.new_target.is_none() {
        return vm.type_error("WebAssembly.Memory requires 'new'");
    }
    let desc = c.arg(0);
    if desc.as_obj().is_none() {
        return vm.type_error("WebAssembly.Memory descriptor must be an object");
    }
    let init_v = vm.get(&desc, &PropKey::Str(JsStr::new("initial")))?;
    let initial = to_u32_limit(vm, &init_v, "memory initial")?;
    let max_v = vm.get(&desc, &PropKey::Str(JsStr::new("maximum")))?;
    let maximum = if max_v.is_undefined() {
        None
    } else {
        Some(to_u32_limit(vm, &max_v, "memory maximum")?)
    };
    let mem = Memory::new(initial, maximum).map_err(|e| vm.make_range_error(&e.message))?;
    let sync = SyncMem {
        mem: Rc::new(RefCell::new(mem)),
        buf: Rc::new(RefCell::new(None)),
        pre_len: Rc::new(Cell::new(initial as usize * exec::PAGE_SIZE)),
    };
    Ok(Value::Obj(wrap_memory(vm, sync)))
}

fn memory_buffer(vm: &mut Vm, c: &Call) -> JsResult {
    let sync = match &c.this {
        Value::Obj(o) => match &vm.heap.get(*o).kind {
            Kind::Host(h) => h
                .as_any()
                .downcast_ref::<WasmMemoryData>()
                .map(|d| d.sync.clone()),
            _ => None,
        },
        _ => None,
    }
    .ok_or_else(|| vm.make_type_error("Expected WebAssembly.Memory"))?;
    if let Some(b) = *sync.buf.borrow() {
        return Ok(Value::Obj(b));
    }
    let data = std::mem::take(&mut sync.mem.borrow_mut().bytes);
    let proto = vm.realm.arraybuffer_proto;
    let buf_obj = vm.heap.alloc(Object::new(
        Some(proto),
        Kind::ArrayBuffer(Box::new(Buffer {
            data,
            detached: false,
            max_len: None,
        })),
    ));
    *sync.buf.borrow_mut() = Some(buf_obj);
    Ok(Value::Obj(buf_obj))
}

fn memory_grow(vm: &mut Vm, c: &Call) -> JsResult {
    let sync = match &c.this {
        Value::Obj(o) => match &vm.heap.get(*o).kind {
            Kind::Host(h) => h
                .as_any()
                .downcast_ref::<WasmMemoryData>()
                .map(|d| d.sync.clone()),
            _ => None,
        },
        _ => None,
    }
    .ok_or_else(|| vm.make_type_error("Expected WebAssembly.Memory"))?;
    let delta = to_u32_limit(vm, &c.arg(0), "memory grow delta")?;
    sync.sync_in(vm);
    let prev = sync.mem.borrow_mut().grow(delta);
    sync.sync_out(vm);
    if prev < 0 {
        return Err(vm.make_range_error("Maximum memory size exceeded"));
    }
    Ok(Value::Num(prev as f64))
}

fn table_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    if c.new_target.is_none() {
        return vm.type_error("WebAssembly.Table requires 'new'");
    }
    let desc = c.arg(0);
    if desc.as_obj().is_none() {
        return vm.type_error("WebAssembly.Table descriptor must be an object");
    }
    let elem_v = vm.get(&desc, &PropKey::Str(JsStr::new("element")))?;
    let elem_s = vm.to_string(&elem_v)?.to_rust();
    if elem_s != "anyfunc" && elem_s != "funcref" {
        return vm.type_error("WebAssembly.Table element must be 'anyfunc' or 'funcref'");
    }
    let init_v = vm.get(&desc, &PropKey::Str(JsStr::new("initial")))?;
    let initial = to_u32_limit(vm, &init_v, "table initial")?;
    let max_v = vm.get(&desc, &PropKey::Str(JsStr::new("maximum")))?;
    let maximum = if max_v.is_undefined() {
        None
    } else {
        Some(to_u32_limit(vm, &max_v, "table maximum")?)
    };
    if initial > MAX_TABLE_ELEMS {
        return Err(vm.make_range_error("Table initial size exceeds limit"));
    }
    let table = Table::new(initial, maximum).map_err(|e| vm.make_range_error(&e.message))?;
    Ok(Value::Obj(wrap_table(vm, Rc::new(RefCell::new(table)))))
}

fn table_length(vm: &mut Vm, c: &Call) -> JsResult {
    let tb = match &c.this {
        Value::Obj(o) => match &vm.heap.get(*o).kind {
            Kind::Host(h) => h
                .as_any()
                .downcast_ref::<WasmTableData>()
                .map(|d| d.table.clone()),
            _ => None,
        },
        _ => None,
    }
    .ok_or_else(|| vm.make_type_error("Expected WebAssembly.Table"))?;
    let n = tb.borrow().elems.len();
    Ok(Value::Num(n as f64))
}

fn table_get(vm: &mut Vm, c: &Call) -> JsResult {
    let (tb, wrappers) = match &c.this {
        Value::Obj(o) => match &vm.heap.get(*o).kind {
            Kind::Host(h) => h
                .as_any()
                .downcast_ref::<WasmTableData>()
                .map(|d| (d.table.clone(), d.wrappers.clone())),
            _ => None,
        },
        _ => None,
    }
    .ok_or_else(|| vm.make_type_error("Expected WebAssembly.Table"))?;
    let idx = to_u32_limit(vm, &c.arg(0), "table index")? as usize;
    let slot = tb
        .borrow()
        .elems
        .get(idx)
        .cloned()
        .ok_or_else(|| vm.make_range_error("Table index out of bounds"))?;
    let Some(fr) = slot else {
        return Ok(Value::Null);
    };
    if let Some(Some(w)) = wrappers.borrow().get(idx) {
        return Ok(Value::Obj(*w));
    }
    let w = wrap_wasm_func(
        vm,
        fr,
        Rc::new(RefCell::new(Vec::new())),
        Rc::new(RefCell::new(Vec::new())),
        None,
        "",
    );
    let mut ws = wrappers.borrow_mut();
    if idx < ws.len() {
        ws[idx] = Some(w);
    }
    Ok(Value::Obj(w))
}

fn table_set(vm: &mut Vm, c: &Call) -> JsResult {
    let (tb, wrappers) = match &c.this {
        Value::Obj(o) => match &vm.heap.get(*o).kind {
            Kind::Host(h) => h
                .as_any()
                .downcast_ref::<WasmTableData>()
                .map(|d| (d.table.clone(), d.wrappers.clone())),
            _ => None,
        },
        _ => None,
    }
    .ok_or_else(|| vm.make_type_error("Expected WebAssembly.Table"))?;
    let idx = to_u32_limit(vm, &c.arg(0), "table index")? as usize;
    let val = c.arg(1);
    if idx >= tb.borrow().elems.len() {
        return Err(vm.make_range_error("Table index out of bounds"));
    }
    if matches!(val, Value::Null) {
        tb.borrow_mut().elems[idx] = None;
        if let Some(slot) = wrappers.borrow_mut().get_mut(idx) {
            *slot = None;
        }
        return Ok(Value::Undefined);
    }
    let Value::Obj(fo) = val else {
        return vm.type_error("Table.set value must be null or a WebAssembly exported function");
    };
    let wf = match &vm.heap.get(fo).kind {
        Kind::Native(n) => match n.data {
            Value::Obj(do_) => match &vm.heap.get(do_).kind {
                Kind::Host(h) => h
                    .as_any()
                    .downcast_ref::<WasmFuncData>()
                    .map(|d| d.func.clone()),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
    .ok_or_else(|| vm.make_type_error("Table.set value must be a WebAssembly exported function"))?;
    tb.borrow_mut().elems[idx] = Some(wf);
    if let Some(slot) = wrappers.borrow_mut().get_mut(idx) {
        *slot = Some(fo);
    }
    Ok(Value::Undefined)
}

fn table_grow(vm: &mut Vm, c: &Call) -> JsResult {
    let (tb, wrappers) = match &c.this {
        Value::Obj(o) => match &vm.heap.get(*o).kind {
            Kind::Host(h) => h
                .as_any()
                .downcast_ref::<WasmTableData>()
                .map(|d| (d.table.clone(), d.wrappers.clone())),
            _ => None,
        },
        _ => None,
    }
    .ok_or_else(|| vm.make_type_error("Expected WebAssembly.Table"))?;
    let delta = to_u32_limit(vm, &c.arg(0), "table grow delta")?;
    let prev = tb
        .borrow_mut()
        .grow(delta)
        .map_err(|e| vm.make_range_error(&e.message))?;
    let new_len = tb.borrow().elems.len();
    wrappers.borrow_mut().resize(new_len, None);
    Ok(Value::Num(prev as f64))
}

fn global_ctor(vm: &mut Vm, c: &Call) -> JsResult {
    if c.new_target.is_none() {
        return vm.type_error("WebAssembly.Global requires 'new'");
    }
    let desc = c.arg(0);
    if desc.as_obj().is_none() {
        return vm.type_error("WebAssembly.Global descriptor must be an object");
    }
    let vt_v = vm.get(&desc, &PropKey::Str(JsStr::new("value")))?;
    let vt_s = vm.to_string(&vt_v)?.to_rust();
    let val_type = parse_val_type(&vt_s)
        .ok_or_else(|| vm.make_type_error("Invalid WebAssembly.Global value type"))?;
    let mut_v = vm.get(&desc, &PropKey::Str(JsStr::new("mutable")))?;
    let mutable = crate::vm::truthy(&mut_v);
    let init_v = c.arg(1);
    let val = if init_v.is_undefined() {
        Val::default_for(val_type)
    } else {
        js_to_wasm(vm, &init_v, val_type)?
    };
    Ok(Value::Obj(wrap_global(
        vm,
        Rc::new(RefCell::new(Global::new(
            val,
            GlobalType { val_type, mutable },
        ))),
    )))
}

fn global_get(vm: &mut Vm, c: &Call) -> JsResult {
    let g = match &c.this {
        Value::Obj(o) => match &vm.heap.get(*o).kind {
            Kind::Host(h) => h
                .as_any()
                .downcast_ref::<WasmGlobalData>()
                .map(|d| d.global.clone()),
            _ => None,
        },
        _ => None,
    }
    .ok_or_else(|| vm.make_type_error("Expected WebAssembly.Global"))?;
    let v = g.borrow().val;
    Ok(wasm_to_js(v))
}

fn global_set(vm: &mut Vm, c: &Call) -> JsResult {
    let g = match &c.this {
        Value::Obj(o) => match &vm.heap.get(*o).kind {
            Kind::Host(h) => h
                .as_any()
                .downcast_ref::<WasmGlobalData>()
                .map(|d| d.global.clone()),
            _ => None,
        },
        _ => None,
    }
    .ok_or_else(|| vm.make_type_error("Expected WebAssembly.Global"))?;
    let ty = g.borrow().ty;
    if !ty.mutable {
        return vm.type_error("Cannot modify immutable WebAssembly.Global");
    }
    let val = js_to_wasm(vm, &c.arg(0), ty.val_type)?;
    g.borrow_mut().val = val;
    Ok(Value::Undefined)
}

fn compile_fn(vm: &mut Vm, c: &Call) -> JsResult {
    let p = vm.new_promise();
    let bytes = match read_buffer_source(vm, &c.arg(0)) {
        Ok(b) => b,
        Err(e) => {
            vm.reject_promise(p, e);
            return Ok(Value::Obj(p));
        }
    };
    match wasm::parse_and_validate(&bytes) {
        Ok(m) => {
            let mo = Value::Obj(wrap_module(vm, Rc::new(m)));
            vm.resolve_promise(p, mo);
        }
        Err(e) => {
            let err = wasm_err(vm, e);
            vm.reject_promise(p, err);
        }
    }
    Ok(Value::Obj(p))
}

fn instantiate_fn(vm: &mut Vm, c: &Call) -> JsResult {
    let p = vm.new_promise();
    let src = c.arg(0);
    let imports = c.arg(1);

    let is_mod = matches!(
        &src,
        Value::Obj(o) if matches!(&vm.heap.get(*o).kind, Kind::Host(h) if h.as_any().is::<WasmModuleData>())
    );
    if is_mod {
        let m = match get_module(vm, &src) {
            Ok(m) => m,
            Err(e) => {
                vm.reject_promise(p, e);
                return Ok(Value::Obj(p));
            }
        };
        match instantiate_module(vm, m, imports) {
            Ok(inst) => vm.resolve_promise(p, Value::Obj(inst)),
            Err(e) => vm.reject_promise(p, e),
        }
        return Ok(Value::Obj(p));
    }

    let bytes = match read_buffer_source(vm, &src) {
        Ok(b) => b,
        Err(e) => {
            vm.reject_promise(p, e);
            return Ok(Value::Obj(p));
        }
    };
    let module = match wasm::parse_and_validate(&bytes) {
        Ok(m) => Rc::new(m),
        Err(e) => {
            let err = wasm_err(vm, e);
            vm.reject_promise(p, err);
            return Ok(Value::Obj(p));
        }
    };
    let inst = match instantiate_module(vm, module.clone(), imports) {
        Ok(i) => i,
        Err(e) => {
            vm.reject_promise(p, e);
            return Ok(Value::Obj(p));
        }
    };
    let res = vm.new_object();
    let mo = wrap_module(vm, module);
    vm.heap.get_mut(res).props.insert(
        PropKey::Str(JsStr::new("module")),
        Prop::data(Value::Obj(mo), WEC),
    );
    vm.heap.get_mut(res).props.insert(
        PropKey::Str(JsStr::new("instance")),
        Prop::data(Value::Obj(inst), WEC),
    );
    vm.resolve_promise(p, Value::Obj(res));
    Ok(Value::Obj(p))
}

impl Vm {
    fn make_range_error(&mut self, msg: &str) -> Value {
        let p = self.realm.range_error_proto;
        Value::Obj(self.make_error(p, msg))
    }
    fn make_type_error(&mut self, msg: &str) -> Value {
        let p = self.realm.type_error_proto;
        Value::Obj(self.make_error(p, msg))
    }
}

pub fn install(vm: &mut Vm) {
    let op = vm.realm.object_proto;
    let ep = vm.realm.error_proto;

    let compile_error_p = vm.new_object_with_proto(Some(ep));
    let link_error_p = vm.new_object_with_proto(Some(ep));
    let runtime_error_p = vm.new_object_with_proto(Some(ep));
    let module_p = vm.new_object_with_proto(Some(op));
    let instance_p = vm.new_object_with_proto(Some(op));
    let memory_p = vm.new_object_with_proto(Some(op));
    let table_p = vm.new_object_with_proto(Some(op));
    let global_p = vm.new_object_with_proto(Some(op));

    vm.to_string_tag(module_p, "WebAssembly.Module");
    vm.to_string_tag(instance_p, "WebAssembly.Instance");
    vm.to_string_tag(memory_p, "WebAssembly.Memory");
    vm.to_string_tag(table_p, "WebAssembly.Table");
    vm.to_string_tag(global_p, "WebAssembly.Global");

    let ce_ctor = vm.make_ctor("CompileError", 1, compile_error_ctor, compile_error_p);
    vm.heap.get_mut(compile_error_p).props.insert(
        vm.names.name.clone(),
        Prop::data(Value::str("CompileError"), WC),
    );
    let le_ctor = vm.make_ctor("LinkError", 1, link_error_ctor, link_error_p);
    vm.heap.get_mut(link_error_p).props.insert(
        vm.names.name.clone(),
        Prop::data(Value::str("LinkError"), WC),
    );
    let re_ctor = vm.make_ctor("RuntimeError", 1, runtime_error_ctor, runtime_error_p);
    vm.heap.get_mut(runtime_error_p).props.insert(
        vm.names.name.clone(),
        Prop::data(Value::str("RuntimeError"), WC),
    );

    let mod_ctor = vm.make_ctor("Module", 1, module_ctor, module_p);
    vm.method(mod_ctor, "exports", 1, module_exports);
    vm.method(mod_ctor, "imports", 1, module_imports);

    let inst_ctor = vm.make_ctor("Instance", 1, instance_ctor, instance_p);

    let mem_ctor = vm.make_ctor("Memory", 1, memory_ctor, memory_p);
    vm.getter(memory_p, "buffer", memory_buffer, None);
    vm.method(memory_p, "grow", 1, memory_grow);

    let tbl_ctor = vm.make_ctor("Table", 1, table_ctor, table_p);
    vm.getter(table_p, "length", table_length, None);
    vm.method(table_p, "get", 1, table_get);
    vm.method(table_p, "set", 2, table_set);
    vm.method(table_p, "grow", 1, table_grow);

    let glob_ctor = vm.make_ctor("Global", 1, global_ctor, global_p);
    vm.getter(global_p, "value", global_get, Some(global_set));
    vm.method(global_p, "valueOf", 0, global_get);

    let ns = vm.heap.alloc(Object::new(
        Some(op),
        Kind::Host(Box::new(WasmProtos {
            compile_error: compile_error_p,
            link_error: link_error_p,
            runtime_error: runtime_error_p,
            module: module_p,
            instance: instance_p,
            memory: memory_p,
            table: table_p,
            global: global_p,
        })),
    ));
    vm.to_string_tag(ns, "WebAssembly");
    vm.method(ns, "validate", 1, validate_fn);
    vm.method(ns, "compile", 1, compile_fn);
    vm.method(ns, "instantiate", 1, instantiate_fn);
    for (name, ctor) in [
        ("CompileError", ce_ctor),
        ("LinkError", le_ctor),
        ("RuntimeError", re_ctor),
        ("Module", mod_ctor),
        ("Instance", inst_ctor),
        ("Memory", mem_ctor),
        ("Table", tbl_ctor),
        ("Global", glob_ctor),
    ] {
        vm.heap.get_mut(ns).props.insert(
            PropKey::Str(JsStr::new(name)),
            Prop::data(Value::Obj(ctor), WC),
        );
    }
    let g = vm.global;
    vm.hidden(g, "WebAssembly", Value::Obj(ns));
}
