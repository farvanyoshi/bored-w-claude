//! `WebGLRenderingContext` and `WebGL2RenderingContext`: values between
//! scripts and the crate cs-gl, which does the drawing in software.
//! `webgl.js` builds the interfaces around these natives.
//!
//! All methods are one native, [`method`], which carries the method's place
//! in [`METHODS`]. A [`Gl`] is never borrowed while JavaScript runs.

use std::time::{Duration, Instant};

use cs_gl::gl::{is_new, Arg, Budget, Gl, Object, Ret, Wants, KINDS, METHODS};
use kelp::binary::TaKind;
use kelp::{Call, JsResult, NativeFn, PropKey};

use super::image::{canvas_arg, picture_of};
use super::*;
use crate::js::natives::{arg_num, dom_err, node_of, page_mut};

/// Script budgets that drawing may add to one task.
const EXCUSED: u32 = 3;

pub(super) type GlRc = Rc<RefCell<Gl>>;

/// What a canvas keeps of its WebGL context.
pub(super) struct GlPart {
    pub gl: GlRc,
    /// The colours have alpha multiplied in.
    pub premultiplied: bool,
}

/// A context.
struct GlCtx {
    gl: GlRc,
    canvas: CanvasRc,
    version: u32,
    wants: Wants,
    /// Prototypes, in the order of [`KINDS`].
    protos: Vec<ObjRef>,
    /// Called when a drawing takes too long.
    lost: ObjRef,
}

/// `WebGLBuffer` and so on.
struct GlObject(Object);

impl Drop for GlObject {
    fn drop(&mut self) {
        // the next script that gets the object gets a new wrapper
        self.0.tag().set(None);
    }
}

host_data!(GlCtx, "WebGLRenderingContext", trace_context);
host_data!(GlObject, "WebGLObject");

fn trace_context(c: &GlCtx, out: &mut Vec<ObjRef>) {
    out.extend(&c.protos);
    out.push(c.lost);
    // a collection can start only while no call runs
    if let Ok(gl) = c.gl.try_borrow() {
        gl.held(&mut |o| out.extend(o.tag().get().map(ObjRef)));
    }
}

/// Copy what was drawn since the last time to the canvas's own pixels.
pub(super) fn pull(c: &mut Canvas) {
    let Some(part) = &c.gl else { return };
    let (gl, premultiplied) = (part.gl.clone(), part.premultiplied);
    let mut gl = gl.borrow_mut();
    if !std::mem::take(&mut gl.dirty) || !c.allocate() {
        return;
    }
    let (w, h, from) = gl.picture();
    let Some(held) = &mut c.held else { return };
    let (cw, ch) = (held.pix.width as usize, held.pix.height as usize);
    let (w, h) = (w as usize, h as usize);
    if w * h == 0 || from.len() < w * h {
        return;
    }
    for (y, row) in held.pix.data.chunks_exact_mut(cw * 4).enumerate() {
        // bottom row first there; a very large canvas is stretched
        let line = h - 1 - if h == ch { y } else { y * h / ch };
        let line = &from[line * w..(line + 1) * w];
        for (x, p) in row.chunks_exact_mut(4).enumerate() {
            let q = line[if w == cw { x } else { x * w / cw }];
            p.copy_from_slice(&if premultiplied {
                [q[0].min(q[3]), q[1].min(q[3]), q[2].min(q[3]), q[3]]
            } else {
                cs_gfx::canvas2d::premul(q)
            });
        }
    }
}

/// A blank canvas instead of `c`, if its picture was shown and wasn't to
/// be kept. (On the screen it stays.)
pub(super) fn kept(c: &CanvasRc) -> Option<CanvasRc> {
    let c = c.borrow();
    if !c.gl.as_ref()?.gl.borrow().is_gone() {
        return None;
    }
    let mut blank = Canvas::new(None, c.width, c.height, c.used.clone());
    blank.alpha = c.alpha;
    blank.allocate();
    Some(Rc::new(RefCell::new(blank)))
}

fn budget(used: &Rc<Cell<usize>>) -> Budget {
    Budget {
        used: used.clone(),
        max: MAX_PAGE_BYTES,
    }
}

/// `glContext(proto, canvas, version, alpha, preserve, premultiplied,
/// prototypes, lost, depth, stencil) -> context | null`.
pub(super) fn n_context(vm: &mut Vm, c: &Call) -> JsResult {
    let version = arg_num(vm, c, 2)? as u32;
    let flag = |i| kelp::vm::truthy(&c.arg(i));
    let premultiplied = flag(5);
    let wants = Wants {
        alpha: flag(3),
        depth: flag(8),
        stencil: flag(9),
        preserve: flag(4),
    };
    let protos: Vec<ObjRef> = vm
        .array_items(&c.arg(6))
        .iter()
        .filter_map(Value::as_obj)
        .collect();
    let (Some(lost), true) = (c.arg(7).as_obj(), protos.len() == KINDS.len()) else {
        return Ok(Value::Null);
    };
    let cv = match canvas_arg(vm, &c.arg(1)) {
        Some(cv) => cv,
        None => {
            let Some(n) = node_of(vm, &c.arg(1)) else {
                return vm.type_error("Illegal invocation");
            };
            let page = page_mut(vm);
            let (w, h) = canvas_size(&page.doc, n);
            let cv = Canvas::new(Some(n), w, h, page.canvases.used.clone());
            let cv = Rc::new(RefCell::new(cv));
            page.canvases.nodes.insert(n, cv.clone());
            cv
        }
    };
    let (w, h, used) = {
        let c = cv.borrow();
        (c.width, c.height, c.used.clone())
    };
    let make = || Gl::new(version, w, h, wants, budget(&used));
    let gl = match make() {
        Some(gl) => gl,
        None => {
            vm.gc();
            match make() {
                Some(gl) => gl,
                None => return Ok(Value::Null),
            }
        }
    };
    let gl = Rc::new(RefCell::new(gl));
    {
        let mut c = cv.borrow_mut();
        c.gl = Some(GlPart {
            gl: gl.clone(),
            premultiplied,
        });
        c.alpha = wants.alpha;
    }
    touched(vm, &cv);
    let ctx = GlCtx {
        gl,
        canvas: cv,
        version,
        wants,
        protos,
        lost,
    };
    Ok(host_object(vm, &c.arg(0), Box::new(ctx)))
}

/// `glState(context, what[, name])`: 0: is it lost? 1, 2: width, height;
/// 3: lose it; 4: start it over; 5: turn the extension `name` on.
pub(super) fn n_state(vm: &mut Vm, c: &Call) -> JsResult {
    let what = arg_num(vm, c, 1)? as u32;
    let name = vm.to_string(&c.arg(2))?.to_rust();
    let Some(ctx) = host_ref::<GlCtx>(vm, &c.arg(0)) else {
        return vm.type_error("Illegal invocation");
    };
    let mut gl = ctx.gl.borrow_mut();
    let (w, h, _) = gl.picture();
    Ok(match what {
        0 => Value::Bool(gl.lost),
        1 => Value::Num(w as f64),
        2 => Value::Num(h as f64),
        3 => {
            gl.lose();
            Value::Undefined
        }
        4 => {
            let (w, h, used) = {
                let c = ctx.canvas.borrow();
                (c.width, c.height, c.used.clone())
            };
            gl.resize(0, 0);
            let b = budget(&used);
            match Gl::new(ctx.version, w, h, ctx.wants, b) {
                Some(new) => {
                    *gl = new;
                    Value::Bool(true)
                }
                None => Value::Bool(false),
            }
        }
        _ => {
            gl.extensions.push(name);
            Value::Undefined
        }
    })
}

/// `glKinds() -> [name]`: the interfaces of what a context makes.
pub(super) fn n_kinds(vm: &mut Vm, _: &Call) -> JsResult {
    let names = KINDS.iter().map(|k| Value::str(k)).collect();
    Ok(Value::Obj(vm.new_array(names)))
}

/// `glMethods(info, precision) -> { old, modern }`: the methods of WebGL 1,
/// and those only WebGL 2 has. The arguments make `WebGLActiveInfo` and
/// `WebGLShaderPrecisionFormat`.
pub(super) fn n_methods(vm: &mut Vm, c: &Call) -> JsResult {
    let sets = [vm.new_object(), vm.new_object()];
    for (i, name) in METHODS.iter().enumerate() {
        let (f, data): (NativeFn, Value) = (method, Value::Num(i as f64));
        let f = vm.native_with_data(name, 0, f, data);
        // (these two return objects of `webgl.js`)
        let make = match *name {
            "getActiveAttrib" | "getActiveUniform" | "getTransformFeedbackVarying" => Some(0),
            "getShaderPrecisionFormat" => Some(1),
            _ => None,
        };
        if let Some(k) = make {
            let key = PropKey::Str(kelp::JsStr::new("make"));
            vm.define_data(f, key, c.arg(k));
        }
        let key = PropKey::Str(kelp::JsStr::new(name));
        vm.define_data(sets[is_new(i) as usize], key, Value::Obj(f));
    }
    let out = vm.new_object();
    for (name, o) in ["old", "modern"].into_iter().zip(sets) {
        let key = PropKey::Str(kelp::JsStr::new(name));
        vm.define_data(out, key, Value::Obj(o));
    }
    Ok(Value::Obj(out))
}

/// Any method of a context.
fn method(vm: &mut Vm, c: &Call) -> JsResult {
    let which = match &vm.heap.get(c.callee).kind {
        Kind::Native(f) => match f.data {
            Value::Num(i) => i as usize,
            _ => 0,
        },
        _ => 0,
    };
    let Some(ctx) = host_ref::<GlCtx>(vm, &c.this) else {
        return vm.type_error("Illegal invocation");
    };
    let (gl, canvas) = (ctx.gl.clone(), ctx.canvas.clone());
    let name = METHODS[which];
    if c.args.len() < least(name) {
        let msg = format!("Failed to execute '{name}': too few arguments");
        return vm.type_error(&msg);
    }
    let mut args = Vec::with_capacity(c.args.len());
    for (i, v) in c.args.iter().enumerate() {
        args.push(argument(vm, name, i, v)?);
    }
    if !suits(name, &args) {
        let msg = format!("Failed to execute '{name}': an argument has another type");
        return vm.type_error(&msg);
    }
    let was = {
        let mut gl = gl.borrow_mut();
        gl.deadline = vm.deadline;
        gl.last = false;
        gl.lost
    };
    let start = Instant::now();
    let mut ret = gl.borrow_mut().call(which, &args);
    if std::mem::take(&mut gl.borrow_mut().full) {
        // unreachable pictures may be holding the room
        vm.gc();
        gl.borrow_mut().last = true;
        ret = gl.borrow_mut().call(which, &args);
        gl.borrow_mut().full = false;
    }
    if name.starts_with("draw") {
        excuse(vm, start.elapsed());
    }
    if name.starts_with("tex") || name == "bufferData" {
        // let the collector know that these objects are heavier than they look
        let size: usize = args.iter().map(weight).sum();
        vm.heap.since_gc += size >> 11;
    }
    let (dirty, lost) = {
        let gl = gl.borrow();
        (gl.dirty, gl.lost && !was)
    };
    if dirty {
        touched(vm, &canvas);
    }
    if lost {
        let f = host_ref::<GlCtx>(vm, &c.this).map(|x| x.lost);
        if let Some(f) = f {
            // the script is out of time, this is not its doing any more
            let end = vm.deadline.take();
            let told = vm.call(
                &Value::Obj(f),
                Value::Undefined,
                std::slice::from_ref(&c.this),
            );
            vm.deadline = end;
            told?;
        }
    }
    give(vm, c, ret)
}

/// Elsewhere a graphics card draws while the script goes on, so time spent
/// drawing isn't the script's: it ends later, up to [`EXCUSED`] budgets.
fn excuse(vm: &mut Vm, took: Duration) {
    let Some(end) = vm.deadline else { return };
    let given = &mut page_mut(vm).canvases.excused;
    // (another end than the one set here: another task)
    let had = given.filter(|g| g.0 == end).map_or(Duration::ZERO, |g| g.1);
    let more = took.min((crate::js::task_budget() * EXCUSED).saturating_sub(had));
    *given = Some((end + more, had + more));
    vm.deadline = Some(end + more);
}

fn weight(a: &Arg) -> usize {
    match a {
        Arg::Bytes(b, _) => b.len(),
        Arg::Image(_, _, p, _) => p.len(),
        _ => 0,
    }
}

/// How many arguments a method needs, of those whose number says what is
/// meant.
fn least(name: &str) -> usize {
    match name {
        "texImage2D" | "copyBufferSubData" => 5 + (name == "texImage2D") as usize,
        "texSubImage2D" | "readPixels" | "compressedTexImage2D" => 7,
        "compressedTexSubImage2D" | "copyTexImage2D" | "copyTexSubImage2D" => 8,
        "texImage3D" | "blitFramebuffer" => 10,
        "texSubImage3D" => 11,
        "bindBuffer" | "bindTexture" | "bindFramebuffer" | "bindRenderbuffer" => 2,
        _ => 0,
    }
}

/// Are the objects among the arguments those the method is for?
fn suits(name: &str, args: &[Arg]) -> bool {
    let is = |i: usize, kind: usize| match args.get(i) {
        Some(Arg::Object(o)) => o.kind() == kind,
        _ => false,
    };
    let maybe =
        |i: usize, kind: usize| matches!(args.get(i), None | Some(Arg::Null)) || is(i, kind);
    match name {
        "attachShader" | "detachShader" => is(0, 3) && is(1, 2),
        "getUniform" => is(0, 3) && is(1, 11),
        "compileShader" | "shaderSource" | "getShaderParameter" | "getShaderInfoLog"
        | "getShaderSource" => is(0, 2),
        "linkProgram"
        | "validateProgram"
        | "bindAttribLocation"
        | "getProgramParameter"
        | "getProgramInfoLog"
        | "getAttachedShaders"
        | "getActiveAttrib"
        | "getActiveUniform"
        | "getAttribLocation"
        | "getUniformLocation"
        | "getUniformBlockIndex"
        | "uniformBlockBinding"
        | "getFragDataLocation"
        | "transformFeedbackVaryings"
        | "getTransformFeedbackVarying"
        | "getActiveUniforms"
        | "getUniformIndices"
        | "getActiveUniformBlockName"
        | "getActiveUniformBlockParameter" => is(0, 3),
        "useProgram" | "deleteProgram" => maybe(0, 3),
        "deleteBuffer" => maybe(0, 0),
        "deleteTexture" => maybe(0, 1),
        "deleteShader" => maybe(0, 2),
        "deleteFramebuffer" => maybe(0, 4),
        "deleteRenderbuffer" => maybe(0, 5),
        "deleteVertexArray" | "bindVertexArray" => maybe(0, 6),
        "deleteSampler" => maybe(0, 7),
        "deleteQuery" => maybe(0, 8),
        "deleteSync" => maybe(0, 9),
        "deleteTransformFeedback" => maybe(0, 10),
        "bindBuffer" => maybe(1, 0),
        "bindTexture" => maybe(1, 1),
        "bindFramebuffer" => maybe(1, 4),
        "bindRenderbuffer" => maybe(1, 5),
        "bindSampler" => maybe(1, 7),
        "bindTransformFeedback" => maybe(1, 10),
        "beginQuery" => is(1, 8),
        "getQueryParameter" => is(0, 8),
        "clientWaitSync" | "waitSync" | "getSyncParameter" => is(0, 9),
        "samplerParameteri" | "samplerParameterf" | "getSamplerParameter" => is(0, 7),
        "bindBufferBase" | "bindBufferRange" => maybe(2, 0),
        "framebufferTexture2D" => maybe(3, 1),
        "framebufferRenderbuffer" => maybe(3, 5),
        "framebufferTextureLayer" => maybe(2, 1),
        // (the short ways to give a picture need one)
        "texImage2D" if args.len() < 9 => matches!(args.get(5), Some(Arg::Image(..))),
        "texSubImage2D" if args.len() < 9 => matches!(args.get(6), Some(Arg::Image(..))),
        "texImage2D" | "texSubImage2D" => !matches!(args.get(8), Some(Arg::Str(_) | Arg::Nums(_))),
        "bufferSubData" => !matches!(
            args.get(2),
            Some(Arg::Num(_) | Arg::Str(_) | Arg::Nums(_) | Arg::Null)
        ),
        "drawBuffers" => matches!(args.first(), Some(Arg::Nums(_))),
        _ if name.starts_with("uniform") => {
            let list = match name.ends_with('v') {
                true if name.starts_with("uniformMatrix") => args.get(2),
                true => args.get(1),
                false => Some(&Arg::Nums(Vec::new())),
            };
            maybe(0, 11) && matches!(list, Some(Arg::Nums(_) | Arg::Bytes(..)))
        }
        _ => true,
    }
}

/// What a script passed, as cs-gl takes it.
fn argument(vm: &mut Vm, name: &str, i: usize, v: &Value) -> Result<Arg, Value> {
    let o = match v {
        Value::Num(n) => return Ok(Arg::Num(*n)),
        Value::Undefined | Value::Null
            if matches!(
                name,
                "getAttribLocation"
                    | "getUniformLocation"
                    | "bindAttribLocation"
                    | "shaderSource"
                    | "getFragDataLocation"
            ) && i + 1 == if name == "bindAttribLocation" { 3 } else { 2 } =>
        {
            return Ok(Arg::Str(vm.to_string(v)?.to_rust()))
        }
        Value::Undefined | Value::Null => return Ok(Arg::Null),
        Value::Str(_) if name == "bufferData" && i == 1 => {
            let n = vm.to_number(v)?;
            return Ok(Arg::Num(if n.is_finite() { n.trunc() } else { 0.0 }));
        }
        Value::Bool(b) => return Ok(Arg::Num(*b as u32 as f64)),
        Value::Str(s) => return Ok(Arg::Str(s.to_rust())),
        Value::Obj(o) => *o,
        _ => return vm.to_number(v).map(Arg::Num),
    };
    let elem = match &vm.heap.get(o).kind {
        Kind::Host(h) => match h.as_any().downcast_ref::<GlObject>() {
            Some(g) => return Ok(Arg::Object(g.0.clone())),
            None => 0,
        },
        Kind::TypedArray(t) => t.kind.size(),
        Kind::ArrayBuffer(_) | Kind::DataView(_) => 1,
        _ => 0,
    };
    if elem > 0 {
        // (where pixels go isn't read)
        if matches!(name, "readPixels" | "getBufferSubData") {
            let len = match vm.ta_info(o) {
                Some(t) => vm.ta_len(&t).unwrap_or(0) * elem,
                None => vm.buffer_source_bytes(v).map_or(0, |b| b.len()),
            };
            let of = match &vm.heap.get(o).kind {
                Kind::TypedArray(t) => match t.kind {
                    TaKind::Int8 => 0x1400,
                    TaKind::Uint8 | TaKind::Uint8Clamped => 0x1401,
                    TaKind::Int16 => 0x1402,
                    TaKind::Uint16 => 0x1403,
                    TaKind::Int32 => 0x1404,
                    TaKind::Uint32 => 0x1405,
                    TaKind::Float32 => 0x1406,
                    _ => 0,
                },
                _ => 0,
            };
            return Ok(Arg::Room(len, elem, of));
        }
        if name.starts_with("uniform") && vm.ta_info(o).is_some_and(|t| t.kind == TaKind::Float64) {
            return numbers(vm, v);
        }
        return Ok(Arg::Bytes(
            vm.buffer_source_bytes(v).unwrap_or_default(),
            elem,
        ));
    }
    if name.starts_with("tex") && i > 4 {
        return picture_of(vm, v, name);
    }
    if name != "bufferData" && matches!(&vm.heap.get(o).kind, Kind::Array(_)) {
        let names = matches!(name, "getUniformIndices" | "transformFeedbackVaryings");
        if names {
            let mut out = Vec::new();
            for v in vm.array_items(v) {
                out.push(vm.to_string(&v)?.to_rust());
            }
            return Ok(Arg::Names(out));
        }
        return numbers(vm, v);
    }
    match name {
        "shaderSource" | "getAttribLocation" | "getUniformLocation" | "bindAttribLocation" => {
            Ok(Arg::Str(vm.to_string(v)?.to_rust()))
        }
        "bufferData" if i == 1 => {
            let n = vm.to_number(v)?;
            Ok(Arg::Num(if n.is_finite() { n.trunc() } else { 0.0 }))
        }
        // (not one of ours: `suits` refuses it)
        _ if name.starts_with("bind") || name.starts_with("delete") || name == "useProgram" => {
            Ok(Arg::Nums(Vec::new()))
        }
        _ => Ok(Arg::Null),
    }
}

fn numbers(vm: &mut Vm, v: &Value) -> Result<Arg, Value> {
    let list = match (vm.array_items(v), v.as_obj()) {
        (l, Some(o)) if l.is_empty() => {
            let n = vm.ta_info(o).and_then(|t| vm.ta_len(&t)).unwrap_or(0);
            (0..n).filter_map(|i| vm.ta_read(o, i)).collect()
        }
        (l, _) => l,
    };
    let mut out = Vec::with_capacity(list.len());
    for v in list {
        out.push(match v {
            Value::Num(n) => n,
            v => vm.to_number(&v)?,
        });
    }
    Ok(Arg::Nums(out))
}

/// The wrapper of an object: the one it has, or a new one.
fn wrap(vm: &mut Vm, this: &Value, o: Object) -> Value {
    if let Some(i) = o.tag().get() {
        return Value::Obj(ObjRef(i));
    }
    let proto = host_ref::<GlCtx>(vm, this).map(|c| c.protos[o.kind()]);
    let proto = proto.map_or(Value::Null, Value::Obj);
    let v = host_object(vm, &proto, Box::new(GlObject(o.clone())));
    o.tag().set(v.as_obj().map(|o| o.0));
    v
}

/// What cs-gl returned, for the script.
fn give(vm: &mut Vm, c: &Call, r: Ret) -> JsResult {
    let make = |vm: &mut Vm, list: Vec<Value>| {
        let f = vm.get_str(&Value::Obj(c.callee), "make")?;
        let list = Value::Obj(vm.new_array(list));
        match f {
            Value::Undefined => Ok(list),
            f => vm.call(&f, Value::Undefined, &[list]),
        }
    };
    Ok(match r {
        Ret::Undefined => Value::Undefined,
        Ret::Null => Value::Null,
        Ret::Bool(b) => Value::Bool(b),
        Ret::Num(n) => Value::Num(n),
        Ret::Str(s) => Value::str(&s),
        Ret::Object(o) => wrap(vm, &c.this, o),
        Ret::Objects(l) => {
            let l = l.into_iter().map(|o| wrap(vm, &c.this, o)).collect();
            Value::Obj(vm.new_array(l))
        }
        Ret::Info(name, size, ty) => {
            let l = vec![
                Value::str(&name),
                Value::Num(size as f64),
                Value::Num(ty as f64),
            ];
            return make(vm, l);
        }
        Ret::Nums('a', l) => return make(vm, l.into_iter().map(Value::Num).collect()),
        Ret::Nums('b', l) => {
            let l = l.into_iter().map(|v| Value::Bool(v != 0.0)).collect();
            Value::Obj(vm.new_array(l))
        }
        Ret::Nums(k, l) => {
            let n = l.len();
            let (kind, bytes): (_, Vec<u8>) = match k {
                'f' => (
                    TaKind::Float32,
                    l.iter().flat_map(|v| (*v as f32).to_le_bytes()).collect(),
                ),
                'i' => (
                    TaKind::Int32,
                    l.iter().flat_map(|v| (*v as i32).to_le_bytes()).collect(),
                ),
                _ => (
                    TaKind::Uint32,
                    l.iter().flat_map(|v| (*v as u32).to_le_bytes()).collect(),
                ),
            };
            let buf = vm.new_array_buffer_from(bytes)?;
            let proto = vm.ta_proto(kind);
            Value::Obj(vm.new_typed_array(kind, proto, buf, 0, Some(n)))
        }
        Ret::Into(i, at, bytes, row, stride) => {
            let Some(o) = c.arg(i).as_obj() else {
                return Ok(Value::Undefined);
            };
            let place = match &vm.heap.get(o).kind {
                Kind::TypedArray(t) => vm.ta_len(t).map(|n| {
                    let n = n * t.kind.size();
                    (t.buffer, t.byte_offset + at.min(n), t.byte_offset + n)
                }),
                Kind::DataView(d) => vm
                    .dv_len(d)
                    .map(|n| (d.buffer, d.byte_offset + at.min(n), d.byte_offset + n)),
                Kind::ArrayBuffer(b) => Some((o, at.min(b.data.len()), b.data.len())),
                _ => None,
            };
            if let Some((b, from, end)) = place {
                if let Some(to) = vm.buf_mut(b).data.get_mut(from..end) {
                    for (i, r) in bytes.chunks_exact(row.max(1)).enumerate() {
                        if let Some(to) = to.get_mut(i * stride..i * stride + row) {
                            to.copy_from_slice(r);
                        }
                    }
                }
            }
            Value::Undefined
        }
    })
}

/// (an image a page may not read)
pub(super) fn refuse<T>(vm: &mut Vm, name: &str) -> Result<T, Value> {
    let msg = format!("Failed to execute '{name}' on 'WebGLRenderingContext': The image element contains cross-origin data, and may not be loaded.");
    Err(dom_err(vm, "SecurityError", &msg))
}
