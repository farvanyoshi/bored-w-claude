//! The state of a WebGL context and its methods.
//!
//! [`Gl::call`] runs a method by its place in [`METHODS`], with arguments
//! that the engine has already turned into [`Arg`]s. Objects are counted
//! references, so what is bound or attached outlives its wrapper.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use crate::check;
use crate::exec::Stop;
use crate::glsl::compile::{compile, Shader, Stage};
use crate::glsl::types::{Base, Ty};
use crate::link::{link, Program, MAX_ATTRIBS};
use crate::raster::*;
use crate::texture::*;

mod feedback;
mod pixels;
mod state;

use feedback::Feedback;

/// Textures and renderbuffers have at most this many pixels a side.
pub const MAX_SIDE: u32 = 4096;
const UNITS: usize = 32;

const ENUM: u32 = 0x500;
const VALUE: u32 = 0x501;
const OPERATION: u32 = 0x502;
const MEMORY: u32 = 0x505;
const FRAMEBUFFER: u32 = 0x506;

/// An object scripts hold. `tag` is for the engine: its wrapper.
#[derive(Default)]
pub struct Thing<T> {
    pub tag: Cell<Option<u32>>,
    pub deleted: Cell<bool>,
    /// The number of its context.
    owner: Cell<u32>,
    pub data: RefCell<T>,
    room: RefCell<Room>,
}

/// Bytes that pictures and buffers may take, shared by all contexts of a
/// page (and with whatever else the engine counts in it).
#[derive(Clone)]
pub struct Budget {
    pub used: Rc<Cell<usize>>,
    pub max: usize,
}

/// What an object takes of a budget while it lives.
#[derive(Default)]
struct Room {
    of: Option<Budget>,
    n: usize,
}

impl Room {
    /// Take `n` bytes instead of what it has; `false` if there aren't any.
    fn set(&mut self, of: &Budget, n: usize) -> bool {
        let rest = of.used.get() - self.n;
        if rest.saturating_add(n) > of.max && n > self.n {
            return false;
        }
        of.used.set(rest + n);
        self.n = n;
        self.of = Some(of.clone());
        true
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        if let Some(b) = &self.of {
            b.used.set(b.used.get() - self.n);
        }
    }
}

type Ref<T> = Rc<Thing<T>>;

#[derive(Default)]
pub struct Buffer {
    data: Vec<u8>,
    usage: u32,
    bound: bool,
    /// Holds indices.
    index: bool,
}

pub struct ShaderObj {
    fragment: bool,
    source: String,
    log: String,
    done: Option<Rc<Shader>>,
    /// Programs it is part of.
    uses: u32,
}

#[derive(Default)]
pub struct ProgramObj {
    shaders: Vec<Ref<ShaderObj>>,
    wanted: HashMap<String, u32>,
    /// Varyings to capture: their names, and if they go one after the
    /// other into one buffer.
    capture: (Vec<String>, bool),
    linked: Option<Program>,
    log: String,
    /// Counts links: locations of an older one are void.
    turn: u32,
    /// The uniforms of each stage.
    store: [Vec<u32>; 2],
}

#[derive(Default)]
pub struct Renderbuffer {
    level: Option<Level>,
    /// As asked for; there is always one.
    samples: u32,
    bound: bool,
}

/// Bits of channel `k` (4: depth, 5: stencil) of a picture as scripts are
/// told.
fn bits(f: &Format, internal: u32, k: usize) -> u32 {
    if f.kind == Kind::Depth {
        return match (k, internal) {
            (4, 0x8d48) => 0,
            (4, 0x81a5) => 16,
            (4, 0x8cac | 0x8cad) => 32,
            (4, _) => 24,
            (5, _) if f.stencil => 8,
            _ => 0,
        };
    }
    if k > 3 || !f.has[k] {
        return 0;
    }
    match internal {
        0x8056 => 4,
        0x8057 if k == 3 => 1,
        0x8057 => 5,
        0x8d62 if k == 1 => 6,
        0x8d62 => 5,
        0x8059 | 0x906f if k == 3 => 2,
        0x8059 | 0x906f => 10,
        0x8c3a if k == 2 => 10,
        0x8c3a => 11,
        0x822d | 0x822f | 0x881a | 0x881b => 16,
        0x8231 | 0x8232 | 0x8237 | 0x8238 | 0x8d8f | 0x8d7d | 0x8d8e | 0x8d7c => 8,
        0x8233 | 0x8234 | 0x8239 | 0x823a | 0x8d89 | 0x8d77 | 0x8d88 | 0x8d76 => 16,
        _ if f.kind == Kind::U8 => 8,
        _ => 32,
    }
}

#[derive(Clone, Default)]
pub enum Attached {
    #[default]
    None,
    /// texture, face, level, layer
    Tex(Ref<Texture>, usize, usize, usize),
    Buffer(Ref<Renderbuffer>),
}

#[derive(Default)]
pub struct Framebuffer {
    colors: [Attached; 4],
    depth: Attached,
    stencil: Attached,
    /// In WebGL 1: what is at the places of depth, stencil and both.
    parts: [Attached; 3],
    draw: Option<Vec<u32>>,
    read: u32,
    bound: bool,
}

#[derive(Clone)]
struct Pointer {
    on: bool,
    buffer: Option<Ref<Buffer>>,
    size: usize,
    ty: u32,
    normalized: bool,
    int: bool,
    stride: usize,
    /// the stride a script gave
    given: u32,
    offset: usize,
    divisor: u32,
}

pub struct Vao {
    attribs: Vec<Pointer>,
    elements: Option<Ref<Buffer>>,
    bound: bool,
}

impl Default for Vao {
    fn default() -> Vao {
        let p = Pointer {
            on: false,
            buffer: None,
            size: 4,
            ty: 0x1406,
            normalized: false,
            int: false,
            stride: 0,
            given: 0,
            offset: 0,
            divisor: 0,
        };
        Vao {
            attribs: vec![p; MAX_ATTRIBS],
            elements: None,
            bound: false,
        }
    }
}

#[derive(Clone)]
pub enum Object {
    Buffer(Ref<Buffer>),
    Texture(Ref<Texture>),
    Shader(Ref<ShaderObj>),
    Program(Ref<ProgramObj>),
    Framebuffer(Ref<Framebuffer>),
    Renderbuffer(Ref<Renderbuffer>),
    Vao(Ref<Vao>),
    Sampler(Ref<Params>),
    Query(Ref<Query>),
    Sync(Ref<()>),
    Feedback(Ref<Feedback>),
    /// a uniform of a program: which, and the element
    Location(Ref<(Ref<ProgramObj>, u32, usize, u32)>),
}

impl Object {
    /// Where the engine keeps the number of the wrapper.
    pub fn tag(&self) -> &Cell<Option<u32>> {
        match self {
            Object::Buffer(o) => &o.tag,
            Object::Texture(o) => &o.tag,
            Object::Shader(o) => &o.tag,
            Object::Program(o) => &o.tag,
            Object::Framebuffer(o) => &o.tag,
            Object::Renderbuffer(o) => &o.tag,
            Object::Vao(o) => &o.tag,
            Object::Sampler(o) => &o.tag,
            Object::Query(o) => &o.tag,
            Object::Sync(o) => &o.tag,
            Object::Feedback(o) => &o.tag,
            Object::Location(o) => &o.tag,
        }
    }

    fn owner(&self) -> &Cell<u32> {
        match self {
            Object::Buffer(o) => &o.owner,
            Object::Texture(o) => &o.owner,
            Object::Shader(o) => &o.owner,
            Object::Program(o) => &o.owner,
            Object::Framebuffer(o) => &o.owner,
            Object::Renderbuffer(o) => &o.owner,
            Object::Vao(o) => &o.owner,
            Object::Sampler(o) => &o.owner,
            Object::Query(o) => &o.owner,
            Object::Sync(o) => &o.owner,
            Object::Feedback(o) => &o.owner,
            Object::Location(o) => &o.owner,
        }
    }

    /// Its place in [`KINDS`].
    pub fn kind(&self) -> usize {
        match self {
            Object::Buffer(_) => 0,
            Object::Texture(_) => 1,
            Object::Shader(_) => 2,
            Object::Program(_) => 3,
            Object::Framebuffer(_) => 4,
            Object::Renderbuffer(_) => 5,
            Object::Vao(_) => 6,
            Object::Sampler(_) => 7,
            Object::Query(_) => 8,
            Object::Sync(_) => 9,
            Object::Feedback(_) => 10,
            Object::Location(_) => 11,
        }
    }

    fn deleted(&self) -> &Cell<bool> {
        match self {
            Object::Buffer(o) => &o.deleted,
            Object::Texture(o) => &o.deleted,
            Object::Shader(o) => &o.deleted,
            Object::Program(o) => &o.deleted,
            Object::Framebuffer(o) => &o.deleted,
            Object::Renderbuffer(o) => &o.deleted,
            Object::Vao(o) => &o.deleted,
            Object::Sampler(o) => &o.deleted,
            Object::Query(o) => &o.deleted,
            Object::Sync(o) => &o.deleted,
            Object::Feedback(o) => &o.deleted,
            Object::Location(o) => &o.deleted,
        }
    }
}

/// The interfaces of the objects.
pub const KINDS: [&str; 12] = [
    "WebGLBuffer",
    "WebGLTexture",
    "WebGLShader",
    "WebGLProgram",
    "WebGLFramebuffer",
    "WebGLRenderbuffer",
    "WebGLVertexArrayObject",
    "WebGLSampler",
    "WebGLQuery",
    "WebGLSync",
    "WebGLTransformFeedback",
    "WebGLUniformLocation",
];

/// Counts what is drawn.
#[derive(Default)]
pub struct Query {
    target: u32,
    count: u64,
}

/// What a script passes.
#[derive(Clone)]
pub enum Arg {
    Null,
    Num(f64),
    Str(String),
    /// the bytes of a buffer or view, and those of one element
    Bytes(Vec<u8>, usize),
    Nums(Vec<f64>),
    /// where pixels go: how many bytes there are, those of an element, and
    /// the type it is for (or 0)
    Room(usize, usize, u32),
    Names(Vec<String>),
    Object(Object),
    /// a picture: straight alpha, top row first; `true`: taken as it is,
    /// whatever `pixelStorei` says
    Image(u32, u32, Vec<u8>, bool),
}

/// What it gets back.
pub enum Ret {
    Undefined,
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Object(Object),
    /// A typed array: `f`, `i`, `u`; `a` for a plain one, `b` of booleans.
    Nums(char, Vec<f64>),
    Objects(Vec<Object>),
    /// name, size, type
    Info(String, u32, u32),
    /// Bytes for the buffer of argument `0`, from byte `1` on: rows of `3`
    /// bytes, that start `4` apart.
    Into(usize, usize, Vec<u8>, usize, usize),
}

macro_rules! methods {
    ($($name:ident)*) => {
        #[allow(non_camel_case_types)]
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        enum M { $($name),* }
        const ALL: &[M] = &[$(M::$name),*];
        /// The methods, in the order [`Gl::call`] numbers them.
        pub const METHODS: &[&str] = &[$(stringify!($name)),*];
    };
}

// (those of WebGL 2 alone come after `vertexAttribPointer`)
methods! {
    activeTexture attachShader bindAttribLocation bindBuffer bindFramebuffer bindRenderbuffer
    bindTexture blendColor blendEquation blendEquationSeparate blendFunc blendFuncSeparate
    bufferData bufferSubData checkFramebufferStatus clear clearColor clearDepth clearStencil
    colorMask compileShader copyTexImage2D copyTexSubImage2D createBuffer createFramebuffer
    createProgram createRenderbuffer createShader createTexture cullFace deleteBuffer
    deleteFramebuffer deleteProgram deleteRenderbuffer deleteShader deleteTexture depthFunc
    depthMask depthRange detachShader disable disableVertexAttribArray drawArrays drawElements
    enable enableVertexAttribArray finish flush framebufferRenderbuffer framebufferTexture2D
    frontFace generateMipmap getActiveAttrib getActiveUniform getAttachedShaders
    getAttribLocation getBufferParameter getError getParameter getProgramInfoLog
    getProgramParameter getShaderInfoLog getShaderParameter getShaderSource getTexParameter
    getUniformLocation hint isEnabled lineWidth linkProgram pixelStorei polygonOffset readPixels
    renderbufferStorage sampleCoverage scissor shaderSource stencilFunc stencilFuncSeparate
    stencilMask stencilMaskSeparate stencilOp stencilOpSeparate texImage2D texParameterf
    texParameteri texSubImage2D uniform1f uniform1fv uniform1i uniform1iv uniform2f uniform2fv
    uniform2i uniform2iv uniform3f uniform3fv uniform3i uniform3iv uniform4f uniform4fv uniform4i
    uniform4iv uniformMatrix2fv uniformMatrix3fv uniformMatrix4fv useProgram validateProgram
    vertexAttrib1f vertexAttrib1fv vertexAttrib2f vertexAttrib2fv vertexAttrib3f vertexAttrib3fv
    vertexAttrib4f vertexAttrib4fv vertexAttribPointer getUniform getVertexAttrib
    getVertexAttribOffset getRenderbufferParameter getFramebufferAttachmentParameter
    getShaderPrecisionFormat isBuffer isTexture isShader isProgram isFramebuffer isRenderbuffer
    compressedTexImage2D compressedTexSubImage2D viewport
    createVertexArray deleteVertexArray bindVertexArray isVertexArray drawArraysInstanced
    drawElementsInstanced vertexAttribDivisor drawBuffers readBuffer texImage3D texSubImage3D
    texStorage2D texStorage3D framebufferTextureLayer renderbufferStorageMultisample
    blitFramebuffer invalidateFramebuffer clearBufferfv clearBufferiv clearBufferuiv
    clearBufferfi createSampler deleteSampler bindSampler samplerParameteri samplerParameterf
    bindBufferBase bindBufferRange getUniformBlockIndex uniformBlockBinding
    vertexAttribIPointer uniform1ui uniform1uiv uniform2ui uniform2uiv uniform3ui uniform3uiv
    uniform4ui uniform4uiv uniformMatrix2x3fv uniformMatrix2x4fv uniformMatrix3x2fv
    uniformMatrix3x4fv uniformMatrix4x2fv uniformMatrix4x3fv getFragDataLocation
    drawRangeElements copyBufferSubData isSampler isQuery isSync isTransformFeedback
    getSamplerParameter createQuery deleteQuery beginQuery endQuery getQuery getQueryParameter
    fenceSync deleteSync clientWaitSync waitSync getSyncParameter getBufferSubData
    vertexAttribI4i vertexAttribI4iv vertexAttribI4ui vertexAttribI4uiv copyTexSubImage3D
    invalidateSubFramebuffer getActiveUniforms getUniformIndices getActiveUniformBlockName
    getActiveUniformBlockParameter getIndexedParameter getInternalformatParameter
    compressedTexImage3D compressedTexSubImage3D createTransformFeedback deleteTransformFeedback
    bindTransformFeedback beginTransformFeedback endTransformFeedback pauseTransformFeedback
    resumeTransformFeedback transformFeedbackVaryings getTransformFeedbackVarying
}

/// Methods from here on are WebGL 2's.
pub fn is_new(i: usize) -> bool {
    i > M::viewport as usize
}

/// What a context is made for.
#[derive(Clone, Copy)]
pub struct Wants {
    pub alpha: bool,
    pub depth: bool,
    pub stencil: bool,
    pub preserve: bool,
}

/// The picture of the canvas.
struct Screen {
    color: Level,
    depth: Vec<f32>,
    stencil: Vec<u8>,
}

pub struct Gl {
    pub version: u32,
    pub deadline: Option<Instant>,
    /// Drawn on since the engine last looked.
    pub dirty: bool,
    /// Shown, so that the next drawing starts from nothing.
    pub shown: bool,
    pub wants: Wants,
    pub lost: bool,
    /// The last call found no room. Unless `last` is set it did nothing,
    /// so that the engine can free some and try again.
    pub full: bool,
    pub last: bool,
    budget: Budget,
    room: Room,
    /// Objects carry it, to tell them from those of other contexts.
    id: u32,
    screen: Screen,
    error: u32,
    buffers: HashMap<u32, Ref<Buffer>>,
    ranges: Vec<Option<(Ref<Buffer>, usize, usize)>>,
    unit: usize,
    textures: HashMap<(usize, u32), Ref<Texture>>,
    samplers: Vec<Option<Ref<Params>>>,
    draw_to: Option<Ref<Framebuffer>>,
    read_from: Option<Ref<Framebuffer>>,
    renderbuffer: Option<Ref<Renderbuffer>>,
    program: Option<Ref<ProgramObj>>,
    vao: Ref<Vao>,
    own_vao: Ref<Vao>,
    fixed: [[u32; 4]; MAX_ATTRIBS],
    fixed_kind: [char; MAX_ATTRIBS],
    enabled: Vec<u32>,
    viewport: [i32; 4],
    scissor: [i32; 4],
    clear: ([f32; 4], f32, i32),
    mask: [bool; 4],
    range: [f32; 2],
    depth: (u32, bool),
    stencil: [Stencil; 2],
    blend: Blend,
    cull: u32,
    front: u32,
    offset: [f32; 2],
    line: f32,
    coverage: (f32, bool),
    /// `pixelStorei` and `hint`.
    store: HashMap<u32, i32>,
    screen_draw: bool,
    screen_read: u32,
    query: Option<Ref<Query>>,
    /// Counts primitives that are captured.
    written: Option<Ref<Query>>,
    feedback: Ref<Feedback>,
    own_feedback: Ref<Feedback>,
    /// Extensions a script asked for.
    pub extensions: Vec<String>,
}

fn new<T>(v: T) -> Ref<T> {
    Rc::new(Thing {
        tag: Cell::new(None),
        deleted: Cell::new(false),
        owner: Cell::new(0),
        data: RefCell::new(v),
        room: RefCell::default(),
    })
}

fn blank(w: u32, h: u32) -> Screen {
    let n = w as usize * h as usize;
    let f = format(0x8058, 0x1401).expect("there is");
    Screen {
        color: Level::new(w, h, 1, f, 0x8058, 0x1401),
        depth: vec![1.0; n],
        stencil: vec![0; n],
    }
}

/// Arguments, read leniently.
struct Args<'a>(&'a [Arg]);

impl Args<'_> {
    fn f(&self, i: usize) -> f64 {
        match self.0.get(i) {
            Some(Arg::Num(v)) => *v,
            Some(Arg::Str(s)) => s.trim().parse().unwrap_or(0.0),
            _ => 0.0,
        }
    }
    fn i(&self, i: usize) -> i32 {
        self.f(i) as i64 as i32
    }
    fn u(&self, i: usize) -> u32 {
        self.f(i) as i64 as u32
    }
    fn b(&self, i: usize) -> bool {
        self.f(i) != 0.0
    }
    fn s(&self, i: usize) -> &str {
        match self.0.get(i) {
            Some(Arg::Str(s)) => s,
            _ => "",
        }
    }
    /// A list of numbers; `float`: of a view of floats.
    fn list(&self, i: usize, float: bool) -> Vec<u32> {
        match self.0.get(i) {
            Some(Arg::Bytes(b, _)) => b
                .chunks_exact(4)
                .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect(),
            Some(Arg::Nums(v)) => {
                let bits = |v: &f64| match float {
                    true => (*v as f32).to_bits(),
                    false => *v as i64 as u32,
                };
                v.iter().map(bits).collect()
            }
            _ => Vec::new(),
        }
    }
    /// Of a list: what the numbers after it, a start and a count, choose.
    fn part(&self, i: usize, float: bool, k: usize) -> Vec<u32> {
        let v = self.list(i, float);
        let from = self.u(k) as usize;
        let n = match self.u(k + 1) as usize {
            0 => v.len().saturating_sub(from),
            n => n,
        };
        v.get(from..from.saturating_add(n))
            .map(<[u32]>::to_vec)
            .unwrap_or_default()
    }
    fn enums(&self, i: usize) -> Vec<u32> {
        self.list(i, false)
    }
}

macro_rules! object {
    ($a:expr, $i:expr, $k:ident) => {
        match $a.0.get($i) {
            Some(Arg::Object(Object::$k(o))) => Some(o.clone()),
            _ => None,
        }
    };
}

impl Gl {
    pub fn new(version: u32, w: u32, h: u32, wants: Wants, budget: Budget) -> Option<Gl> {
        thread_local!(static LAST: Cell<u32> = const { Cell::new(0) });
        let id = LAST.get().wrapping_add(1).max(1);
        LAST.set(id);
        let feedback = new(Feedback::default());
        let side = |v: u32| v.clamp(1, MAX_SIDE) as i32;
        let vao = new(Vao::default());
        let st = Stencil {
            func: 0x207,
            value: 0,
            mask: !0,
            write: !0,
            ops: [0x1e00; 3],
        };
        let mut g = Gl {
            version,
            deadline: None,
            dirty: true,
            shown: false,
            wants,
            lost: false,
            full: false,
            last: true,
            budget,
            room: Room::default(),
            id,
            screen: blank(0, 0),
            error: 0,
            buffers: HashMap::new(),
            ranges: vec![None; 24],
            unit: 0,
            textures: HashMap::new(),
            samplers: vec![None; UNITS],
            draw_to: None,
            read_from: None,
            renderbuffer: None,
            program: None,
            vao: vao.clone(),
            own_vao: vao,
            fixed: [[0, 0, 0, 1f32.to_bits()]; MAX_ATTRIBS],
            fixed_kind: ['f'; MAX_ATTRIBS],
            enabled: vec![0xbd0],
            viewport: [0, 0, side(w), side(h)],
            scissor: [0, 0, side(w), side(h)],
            clear: ([0.0; 4], 1.0, 0),
            mask: [true; 4],
            range: [0.0, 1.0],
            depth: (0x201, true),
            stencil: [st; 2],
            blend: Blend {
                eq: [0x8006; 2],
                src: [1; 2],
                dst: [0; 2],
                color: [0.0; 4],
            },
            cull: 0x405,
            front: 0x901,
            offset: [0.0; 2],
            line: 1.0,
            coverage: (1.0, false),
            store: HashMap::new(),
            screen_draw: true,
            screen_read: 0x405,
            query: None,
            written: None,
            feedback: feedback.clone(),
            own_feedback: feedback,
            extensions: Vec::new(),
        };
        g.resize(w, h).then_some(g)
    }

    /// The canvas got another size; `false`: there is no room for it.
    pub fn resize(&mut self, w: u32, h: u32) -> bool {
        let (w, h) = (w.clamp(1, MAX_SIDE), h.clamp(1, MAX_SIDE));
        if !self.room.set(&self.budget, w as usize * h as usize * 9) {
            return false;
        }
        self.screen = blank(w, h);
        self.fresh();
        true
    }

    /// Forget everything, as when a graphics card is unplugged.
    pub fn lose(&mut self) {
        self.lost = true;
        self.error = 0x9242;
    }

    /// Start a picture from nothing.
    fn fresh(&mut self) {
        let s = &mut self.screen;
        s.depth.fill(1.0);
        s.stencil.fill(0);
        if let Store::U8(v) = &mut s.color.store {
            v.fill([0; 4]);
        }
        if !self.wants.alpha {
            if let Store::U8(v) = &mut self.screen.color.store {
                v.fill([0, 0, 0, 255]);
            }
        }
        self.dirty = true;
        self.shown = false;
    }

    /// The picture was handed over: start another.
    pub fn handed(&mut self) {
        self.fresh();
    }

    /// Was the picture shown and is gone since?
    pub fn is_gone(&self) -> bool {
        self.shown && !self.wants.preserve
    }

    /// The picture: size and pixels, bottom row first, alpha multiplied in
    /// as the page did.
    pub fn picture(&self) -> (u32, u32, &[[u8; 4]]) {
        let c = &self.screen.color;
        match &c.store {
            Store::U8(v) => (c.w, c.h, v),
            _ => (c.w, c.h, &[]),
        }
    }

    /// Objects that must stay while the context does.
    pub fn held(&self, f: &mut dyn FnMut(&Object)) {
        let buffers = self
            .buffers
            .values()
            .chain(self.ranges.iter().flatten().map(|r| &r.0));
        buffers.for_each(|b| f(&Object::Buffer(b.clone())));
        self.textures
            .values()
            .for_each(|t| f(&Object::Texture(t.clone())));
        for s in self.samplers.iter().flatten() {
            f(&Object::Sampler(s.clone()));
        }
        for b in self.draw_to.iter().chain(&self.read_from) {
            f(&Object::Framebuffer(b.clone()));
        }
        if let Some(r) = &self.renderbuffer {
            f(&Object::Renderbuffer(r.clone()));
        }
        if let Some(p) = &self.program {
            f(&Object::Program(p.clone()));
            for s in &p.data.borrow().shaders {
                f(&Object::Shader(s.clone()));
            }
        }
        f(&Object::Vao(self.vao.clone()));
        f(&Object::Feedback(self.feedback.clone()));
        for q in self.query.iter().chain(&self.written) {
            f(&Object::Query(q.clone()));
        }
        let to = self.feedback.data.borrow();
        for b in to.buffers.iter().flatten() {
            f(&Object::Buffer(b.0.clone()));
        }
        let v = self.vao.data.borrow();
        let used = v.attribs.iter().filter_map(|a| a.buffer.as_ref());
        used.chain(&v.elements)
            .for_each(|b| f(&Object::Buffer(b.clone())));
    }

    /// Room for `n` bytes in `o`.
    fn room<T>(&mut self, o: &Thing<T>, n: usize) -> bool {
        let ok = o.room.borrow_mut().set(&self.budget, n);
        if !ok {
            self.full = true;
            if self.last {
                self.fail(MEMORY);
            }
        }
        ok
    }

    fn fail(&mut self, code: u32) -> Ret {
        if self.error == 0 {
            self.error = code;
        }
        Ret::Undefined
    }

    fn on(&self, what: u32) -> bool {
        self.enabled.contains(&what)
    }

    /// Run method `i`.
    pub fn call(&mut self, i: usize, args: &[Arg]) -> Ret {
        let Some(m) = ALL.get(i).copied() else {
            return Ret::Undefined;
        };
        let a = Args(args);
        let nothing = match m {
            M::getAttribLocation | M::getFragDataLocation => Ret::Num(-1.0),
            M::getVertexAttribOffset => Ret::Num(0.0),
            M::checkFramebufferStatus => Ret::Num(if self.lost { 0x8cdd } else { 0 } as f64),
            _ if METHODS[i].starts_with("is") => Ret::Bool(false),
            _ if METHODS[i].starts_with("get") => Ret::Null,
            _ => Ret::Undefined,
        };
        // (objects are made even then, but are good for nothing)
        let makes = METHODS[i].starts_with("create");
        if self.lost && !makes && m != M::getError {
            return nothing;
        }
        for o in args {
            let Arg::Object(o) = o else { continue };
            if o.owner().get() != self.id {
                if !METHODS[i].starts_with("is") {
                    self.fail(OPERATION);
                }
                return nothing;
            }
            if self.gone(o) && !METHODS[i].starts_with("is") && !METHODS[i].starts_with("delete") {
                self.fail(VALUE);
                return nothing;
            }
        }
        let r = match self.known(m, &a) {
            true => self.run(m, &a),
            false => {
                self.fail(ENUM);
                nothing
            }
        };
        match &r {
            Ret::Object(o) if o.owner().get() == 0 => o.owner().set(self.id),
            Ret::Undefined if METHODS[i].starts_with("get") => return Ret::Null,
            _ => {}
        }
        r
    }

    /// Is this a shader or program that is deleted and out of use?
    fn gone(&self, o: &Object) -> bool {
        match o {
            Object::Shader(s) => s.deleted.get() && s.data.borrow().uses == 0,
            Object::Program(p) => {
                let used = self.program.as_ref().is_some_and(|x| Rc::ptr_eq(x, p));
                p.deleted.get() && !used
            }
            _ => false,
        }
    }

    fn run(&mut self, m: M, a: &Args) -> Ret {
        use M::*;
        match m {
            activeTexture => match a.u(0).wrapping_sub(0x84c0) as usize {
                u if u < UNITS => self.unit = u,
                _ => return self.fail(ENUM),
            },
            createBuffer => return Ret::Object(Object::Buffer(new(Buffer::default()))),
            createTexture => return Ret::Object(Object::Texture(new(Texture::default()))),
            createProgram => return Ret::Object(Object::Program(new(ProgramObj::default()))),
            createSampler => return Ret::Object(Object::Sampler(new(Params::default()))),
            createVertexArray => return Ret::Object(Object::Vao(new(Vao::default()))),
            createRenderbuffer => {
                return Ret::Object(Object::Renderbuffer(new(Renderbuffer::default())))
            }
            createFramebuffer => {
                let f = Framebuffer {
                    read: 0x8ce0,
                    ..Framebuffer::default()
                };
                return Ret::Object(Object::Framebuffer(new(f)));
            }
            createShader => {
                let fragment = match a.u(0) {
                    0x8b30 => true,
                    0x8b31 => false,
                    _ => {
                        self.fail(ENUM);
                        return Ret::Null;
                    }
                };
                return Ret::Object(Object::Shader(new(ShaderObj {
                    fragment,
                    source: String::new(),
                    log: String::new(),
                    done: None,
                    uses: 0,
                })));
            }
            attachShader | detachShader => {
                let (Some(p), Some(s)) = (object!(a, 0, Program), object!(a, 1, Shader)) else {
                    return self.fail(VALUE);
                };
                let mut p = p.data.borrow_mut();
                let has = p.shaders.iter().position(|o| Rc::ptr_eq(o, &s));
                if m == detachShader {
                    let Some(i) = has else {
                        return self.fail(OPERATION);
                    };
                    p.shaders.remove(i);
                    s.data.borrow_mut().uses -= 1;
                } else {
                    // one of each kind
                    let kind = s.data.borrow().fragment;
                    if has.is_some() || p.shaders.iter().any(|o| o.data.borrow().fragment == kind) {
                        return self.fail(OPERATION);
                    }
                    s.data.borrow_mut().uses += 1;
                    p.shaders.push(s);
                }
            }
            shaderSource => {
                if let Some(s) = object!(a, 0, Shader) {
                    s.data.borrow_mut().source = a.s(1).into();
                }
            }
            compileShader => {
                if let Some(s) = object!(a, 0, Shader) {
                    self.compile(&mut s.data.borrow_mut());
                }
            }
            bindAttribLocation => {
                if let Some(p) = object!(a, 0, Program) {
                    if a.u(1) as usize >= MAX_ATTRIBS || !named(a.s(2), self.version) {
                        return self.fail(VALUE);
                    }
                    if ["gl_", "webgl_", "_webgl_"]
                        .iter()
                        .any(|s| a.s(2).starts_with(s))
                    {
                        return self.fail(OPERATION);
                    }
                    let mut p = p.data.borrow_mut();
                    p.wanted.insert(a.s(2).into(), a.u(1));
                }
            }
            linkProgram => {
                if let Some(p) = object!(a, 0, Program) {
                    let f = self.feedback.data.borrow();
                    if f.on && f.program.as_ref().is_some_and(|x| Rc::ptr_eq(x, &p)) {
                        drop(f);
                        return self.fail(OPERATION);
                    }
                    p.data.borrow_mut().link();
                }
            }
            useProgram => {
                let p = object!(a, 0, Program);
                if p.as_ref().is_some_and(|p| p.data.borrow().linked.is_none()) {
                    return self.fail(OPERATION);
                }
                if self.feedback.data.borrow().going() {
                    return self.fail(OPERATION);
                }
                let old = std::mem::replace(&mut self.program, p);
                if let Some(old) = old.filter(|o| self.gone(&Object::Program(o.clone()))) {
                    old.data.borrow_mut().scrap();
                }
            }
            validateProgram | finish | flush | invalidateFramebuffer | invalidateSubFramebuffer => {
            }
            hint => {
                self.store.insert(a.u(0), a.i(1));
            }
            lineWidth => {
                let w = a.f(0) as f32;
                if w.is_nan() || w <= 0.0 {
                    return self.fail(VALUE);
                }
                self.line = w;
            }
            sampleCoverage => self.coverage = (a.f(0).clamp(0.0, 1.0) as f32, a.b(1)),
            getShaderParameter => {
                let Some(s) = object!(a, 0, Shader) else {
                    return Ret::Null;
                };
                return match a.u(1) {
                    0x8b81 => Ret::Bool(s.data.borrow().done.is_some()),
                    0x8b80 => Ret::Bool(s.deleted.get()),
                    0x8b4f if s.data.borrow().fragment => Ret::Num(0x8b30 as f64),
                    0x8b4f => Ret::Num(0x8b31 as f64),
                    _ => self.fail(ENUM),
                };
            }
            getShaderInfoLog => {
                let s = object!(a, 0, Shader);
                return s.map_or(Ret::Null, |s| Ret::Str(s.data.borrow().log.clone()));
            }
            getShaderSource => {
                let s = object!(a, 0, Shader);
                return s.map_or(Ret::Null, |s| Ret::Str(s.data.borrow().source.clone()));
            }
            getProgramInfoLog => {
                let p = object!(a, 0, Program);
                return p.map_or(Ret::Null, |p| Ret::Str(p.data.borrow().log.clone()));
            }
            getAttachedShaders => {
                let Some(p) = object!(a, 0, Program) else {
                    return Ret::Null;
                };
                let p = p.data.borrow();
                return Ret::Objects(p.shaders.iter().cloned().map(Object::Shader).collect());
            }
            getProgramParameter => {
                let Some(o) = object!(a, 0, Program) else {
                    return Ret::Null;
                };
                let p = o.data.borrow();
                let l = p.linked.as_ref();
                return match a.u(1) {
                    0x8b82 | 0x8b83 => Ret::Bool(l.is_some()),
                    0x8b80 => Ret::Bool(o.deleted.get()),
                    0x8b85 => Ret::Num(p.shaders.len() as f64),
                    0x8b89 => Ret::Num(l.map_or(0, |l| l.attribs.len()) as f64),
                    0x8b86 => Ret::Num(l.map_or(0, |l| l.uniforms.len()) as f64),
                    0x8a36 if self.version == 2 => Ret::Num(l.map_or(0, |l| l.blocks.len()) as f64),
                    0x8c83 if self.version == 2 => Ret::Num(l.map_or(0, |l| l.taken.len()) as f64),
                    0x8c7f if self.version == 2 => {
                        Ret::Num(if p.capture.1 { 0x8c8c } else { 0x8c8d } as f64)
                    }
                    _ => self.fail(ENUM),
                };
            }
            getActiveAttrib | getActiveUniform => {
                let Some(p) = object!(a, 0, Program) else {
                    return Ret::Null;
                };
                let p = p.data.borrow();
                let i = a.u(1) as usize;
                let info = p.linked.as_ref().and_then(|l| match m {
                    getActiveAttrib => l.attribs.get(i).map(|v| (v.name.clone(), 1, v.ty.gl())),
                    _ => {
                        let u = l.uniforms.get(i)?;
                        Some((u.name.clone(), u.count.max(1), u.ty.gl()))
                    }
                });
                return match info {
                    Some((n, c, t)) => Ret::Info(n, c, t),
                    None => {
                        self.fail(VALUE);
                        Ret::Null
                    }
                };
            }
            getAttribLocation | getFragDataLocation => {
                let Some(p) = object!(a, 0, Program) else {
                    return Ret::Num(-1.0);
                };
                let p = p.data.borrow();
                let none = Ret::Num(-1.0);
                if !named(a.s(1), self.version) {
                    self.fail(VALUE);
                    return none;
                }
                let Some(l) = &p.linked else {
                    self.fail(OPERATION);
                    return none;
                };
                if m == getFragDataLocation {
                    let stem = a.s(1).strip_suffix("[0]").unwrap_or(a.s(1));
                    let found = l.results.iter().find(|r| r.0 == stem);
                    return found.map_or(none, |r| Ret::Num(r.1 as f64));
                }
                let found = l.attribs.iter().find(|v| v.name == a.s(1));
                return found.map_or(none, |v| Ret::Num(v.location as f64));
            }
            getUniformLocation => {
                let Some(o) = object!(a, 0, Program) else {
                    return Ret::Null;
                };
                let p = o.data.borrow();
                let name = a.s(1);
                if !named(name, self.version) {
                    self.fail(VALUE);
                    return Ret::Null;
                }
                if p.linked.is_none() {
                    self.fail(OPERATION);
                    return Ret::Null;
                }
                // `a`, `a[0]` and `a[2]` are places in the same array
                let (stem, at) = match name.strip_suffix(']').and_then(|n| n.rsplit_once('[')) {
                    Some((s, n)) => (s, n.parse::<u32>().ok()),
                    None => (name, Some(0)),
                };
                for (i, u) in p.linked.iter().flat_map(|l| &l.uniforms).enumerate() {
                    let hit = match u.count {
                        0 if u.name == name => Some(0),
                        0 => None,
                        n if u.name.strip_suffix("[0]") == Some(stem) => at.filter(|a| *a < n),
                        _ => None,
                    };
                    if let Some(k) = hit {
                        return Ret::Object(Object::Location(new((o.clone(), p.turn, i, k))));
                    }
                }
                return Ret::Null;
            }
            getUniformBlockIndex => {
                let Some(p) = object!(a, 0, Program) else {
                    return Ret::Num(u32::MAX as f64);
                };
                let p = p.data.borrow();
                let mut all = p.linked.iter().flat_map(|l| &l.blocks);
                let i = all.position(|b| b.name == a.s(1));
                return Ret::Num(i.map_or(u32::MAX as f64, |i| i as f64));
            }
            uniformBlockBinding => {
                let Some(p) = object!(a, 0, Program) else {
                    return self.fail(VALUE);
                };
                let mut p = p.data.borrow_mut();
                let b = p
                    .linked
                    .as_mut()
                    .and_then(|l| l.blocks.get_mut(a.u(1) as usize));
                match b {
                    Some(b) if a.u(2) < 24 => b.binding = a.u(2),
                    _ => return self.fail(VALUE),
                }
            }
            uniform1f | uniform2f | uniform3f | uniform4f => {
                let v = (1..a.0.len()).map(|i| (a.f(i) as f32).to_bits()).collect();
                return self.uniform(a, v, 'f', m);
            }
            uniform1i | uniform2i | uniform3i | uniform4i | uniform1ui | uniform2ui
            | uniform3ui | uniform4ui => {
                let v = (1..a.0.len()).map(|i| a.u(i)).collect();
                return self.uniform(a, v, 'i', m);
            }
            uniform1fv | uniform2fv | uniform3fv | uniform4fv => {
                return self.uniform(a, a.part(1, true, 2), 'f', m);
            }
            uniform1iv | uniform2iv | uniform3iv | uniform4iv | uniform1uiv | uniform2uiv
            | uniform3uiv | uniform4uiv => {
                return self.uniform(a, a.part(1, false, 2), 'i', m);
            }
            uniformMatrix2fv | uniformMatrix3fv | uniformMatrix4fv | uniformMatrix2x3fv
            | uniformMatrix2x4fv | uniformMatrix3x2fv | uniformMatrix3x4fv | uniformMatrix4x2fv
            | uniformMatrix4x3fv => {
                if a.b(1) && self.version == 1 {
                    return self.fail(VALUE);
                }
                return self.uniform(a, a.part(2, true, 3), 'f', m);
            }
            bindBuffer => {
                let b = object!(a, 1, Buffer);
                if let Some(b) = &b {
                    if b.deleted.get() {
                        return self.fail(OPERATION);
                    }
                    // (indices and other data don't mix in one buffer)
                    let mut d = b.data.borrow_mut();
                    let index = a.u(0) == 0x8893;
                    if d.bound && d.index != index && !(0x8f36..=0x8f37).contains(&a.u(0)) {
                        return self.fail(OPERATION);
                    }
                    if !(0x8f36..=0x8f37).contains(&a.u(0)) {
                        (d.bound, d.index) = (true, index);
                    }
                }
                match (a.u(0), b) {
                    (0x8893, b) => self.vao.data.borrow_mut().elements = b,
                    (t, Some(b)) => {
                        self.buffers.insert(t, b);
                    }
                    (t, None) => {
                        self.buffers.remove(&t);
                    }
                }
            }
            bindBufferBase | bindBufferRange => {
                let Some(i) = Some(a.u(1) as usize).filter(|i| *i < self.ranges.len()) else {
                    return self.fail(VALUE);
                };
                let b = object!(a, 2, Buffer);
                let (at, n) = match m {
                    bindBufferRange => (a.f(3), a.f(4)),
                    _ => (0.0, f64::INFINITY),
                };
                let step = match a.u(0) {
                    0x8a11 => 256.0,
                    0x8c8e => 4.0,
                    _ => return self.fail(ENUM),
                };
                if a.u(0) == 0x8c8e && i >= 4 || b.is_some() && (at < 0.0 || n <= 0.0) {
                    return self.fail(VALUE);
                }
                if at % step != 0.0 || a.u(0) == 0x8c8e && n % 4.0 != 0.0 && n.is_finite() {
                    return self.fail(VALUE);
                }
                if a.u(0) == 0x8c8e && self.feedback.data.borrow().on {
                    return self.fail(OPERATION);
                }
                if let Some(b) = &b {
                    let mut d = b.data.borrow_mut();
                    if d.bound && d.index || b.deleted.get() {
                        return self.fail(OPERATION);
                    }
                    d.bound = true;
                }
                match &b {
                    Some(b) => self.buffers.insert(a.u(0), b.clone()),
                    None => self.buffers.remove(&a.u(0)),
                };
                let part = b.map(|b| (b, at as usize, n as usize));
                match a.u(0) {
                    0x8a11 => self.ranges[i] = part,
                    _ => self.feedback.data.borrow_mut().buffers[i] = part,
                }
            }
            bufferData => {
                let Some(b) = self.buffer(a.u(0)) else {
                    return self.fail(OPERATION);
                };
                let size = match a.0.get(1) {
                    Some(Arg::Bytes(v, each)) => {
                        let end = (a.u(3) as usize + a.u(4) as usize).saturating_mul(*each);
                        if end > v.len() {
                            return self.fail(VALUE);
                        }
                        v.len()
                    }
                    Some(Arg::Num(n)) if *n >= 0.0 => n.min(1e12) as usize,
                    _ => return self.fail(VALUE),
                };
                if !self.room(&b, size) {
                    return Ret::Undefined;
                }
                let data = match a.0.get(1) {
                    Some(Arg::Bytes(v, each)) => {
                        let from = (a.u(3) as usize * each).min(v.len());
                        let n = match a.u(4) as usize {
                            0 => v.len() - from,
                            n => (n * each).min(v.len() - from),
                        };
                        v[from..from + n].to_vec()
                    }
                    Some(Arg::Num(n)) if *n >= 0.0 => vec![0; *n as usize],
                    _ => return self.fail(VALUE),
                };
                let mut b = b.data.borrow_mut();
                (b.data, b.usage) = (data, a.u(2));
            }
            bufferSubData => {
                let Some(b) = self.buffer(a.u(0)) else {
                    return self.fail(OPERATION);
                };
                let Some(Arg::Bytes(v, each)) = a.0.get(2) else {
                    return self.fail(VALUE);
                };
                let from = (a.u(3) as usize).saturating_mul(*each);
                let n = match a.u(4) as usize {
                    0 => v.len().saturating_sub(from),
                    n => n.saturating_mul(*each),
                };
                if a.f(1) < 0.0 || from.saturating_add(n) > v.len() {
                    return self.fail(VALUE);
                }
                let at = a.u(1) as usize;
                let mut b = b.data.borrow_mut();
                match b.data.get_mut(at..at + n) {
                    Some(to) => to.copy_from_slice(&v[from..from + n]),
                    None => return self.fail(VALUE),
                }
            }
            copyBufferSubData => {
                let (Some(x), Some(y)) = (self.buffer(a.u(0)), self.buffer(a.u(1))) else {
                    return self.fail(OPERATION);
                };
                if (2..5).any(|i| a.f(i) < 0.0) {
                    return self.fail(VALUE);
                }
                let (from, to, n) = (a.u(2) as usize, a.u(3) as usize, a.u(4) as usize);
                if x.data.borrow().index != y.data.borrow().index {
                    return self.fail(OPERATION);
                }
                if Rc::ptr_eq(&x, &y) && from < to + n && to < from + n {
                    return self.fail(VALUE);
                }
                let part = x.data.borrow().data.get(from..from + n).map(<[u8]>::to_vec);
                let mut y = y.data.borrow_mut();
                match (part, y.data.get_mut(to..to + n)) {
                    (Some(p), Some(to)) => to.copy_from_slice(&p),
                    _ => return self.fail(VALUE),
                }
            }
            getBufferParameter => {
                let Some(b) = self.buffer(a.u(0)) else {
                    return self.fail(OPERATION);
                };
                let b = b.data.borrow();
                return Ret::Num(if a.u(1) == 0x8764 {
                    b.data.len() as f64
                } else {
                    b.usage as f64
                });
            }
            bindTexture => {
                let key = (self.unit, a.u(0));
                match object!(a, 1, Texture) {
                    Some(t) if t.deleted.get() => return self.fail(OPERATION),
                    Some(t) => {
                        let mut d = t.data.borrow_mut();
                        if d.target == 0 {
                            d.target = a.u(0);
                        }
                        if d.target != a.u(0) {
                            return self.fail(OPERATION);
                        }
                        drop(d);
                        self.textures.insert(key, t);
                    }
                    None => {
                        self.textures.remove(&key);
                    }
                }
            }
            bindSampler if object!(a, 1, Sampler).is_some_and(|s| s.deleted.get()) => {
                return self.fail(OPERATION);
            }
            bindSampler => match self.samplers.get_mut(a.u(0) as usize) {
                Some(s) => *s = object!(a, 1, Sampler),
                None => return self.fail(VALUE),
            },
            bindFramebuffer => {
                let f = object!(a, 1, Framebuffer);
                if let Some(f) = &f {
                    if f.deleted.get() {
                        return self.fail(OPERATION);
                    }
                    f.data.borrow_mut().bound = true;
                }
                if a.u(0) != 0x8ca8 {
                    self.draw_to = f.clone();
                }
                if a.u(0) != 0x8ca9 {
                    self.read_from = f;
                }
            }
            bindRenderbuffer => {
                let r = object!(a, 1, Renderbuffer);
                if let Some(r) = &r {
                    if r.deleted.get() {
                        return self.fail(OPERATION);
                    }
                    r.data.borrow_mut().bound = true;
                }
                self.renderbuffer = r;
            }
            bindVertexArray => {
                let v = object!(a, 0, Vao);
                if let Some(v) = &v {
                    if v.deleted.get() {
                        return self.fail(OPERATION);
                    }
                    v.data.borrow_mut().bound = true;
                }
                self.vao = v.unwrap_or_else(|| self.own_vao.clone());
            }
            deleteBuffer
            | deleteTexture
            | deleteFramebuffer
            | deleteRenderbuffer
            | deleteShader
            | deleteProgram
            | deleteVertexArray
            | deleteSampler
            | deleteQuery
            | deleteSync
            | deleteTransformFeedback => self.delete(a),
            blendColor => {
                let half = self.version == 1 && self.ext("EXT_color_buffer_half_float");
                let low = self.version == 1 && !half && !self.color_floats();
                let c = [0, 1, 2, 3].map(|i| a.f(i) as f32);
                self.blend.color = c.map(|v| if low { v.clamp(0.0, 1.0) } else { v });
            }
            blendEquation => self.blend.eq = [a.u(0); 2],
            blendEquationSeparate => self.blend.eq = [a.u(0), a.u(1)],
            // (these two don't go together everywhere)
            blendFunc | blendFuncSeparate
                if matches!(
                    (a.u(0), a.u(1)),
                    (0x8001 | 0x8002, 0x8003 | 0x8004) | (0x8003 | 0x8004, 0x8001 | 0x8002)
                ) =>
            {
                return self.fail(OPERATION)
            }
            blendFunc => (self.blend.src, self.blend.dst) = ([a.u(0); 2], [a.u(1); 2]),
            blendFuncSeparate => {
                self.blend.src = [a.u(0), a.u(2)];
                self.blend.dst = [a.u(1), a.u(3)];
            }
            clearColor => self.clear.0 = [0, 1, 2, 3].map(|i| a.f(i) as f32),
            clearDepth => self.clear.1 = a.f(0).clamp(0.0, 1.0) as f32,
            clearStencil => self.clear.2 = a.i(0),
            colorMask => self.mask = [0, 1, 2, 3].map(|i| a.b(i)),
            cullFace => self.cull = a.u(0),
            depthFunc => self.depth.0 = a.u(0),
            depthMask => self.depth.1 = a.b(0),
            depthRange if a.f(0) > a.f(1) => return self.fail(OPERATION),
            depthRange => self.range = [0, 1].map(|i| a.f(i).clamp(0.0, 1.0) as f32),
            frontFace => self.front = a.u(0),
            polygonOffset => self.offset = [a.f(0) as f32, a.f(1) as f32],
            enable => {
                if !self.on(a.u(0)) {
                    self.enabled.push(a.u(0));
                }
            }
            disable => self.enabled.retain(|e| *e != a.u(0)),
            isEnabled => return Ret::Bool(self.on(a.u(0))),
            viewport | scissor => {
                let v = [0, 1, 2, 3].map(|i| a.i(i));
                if v[2] < 0 || v[3] < 0 {
                    return self.fail(VALUE);
                }
                let v = [v[0], v[1], v[2].min(8192), v[3].min(8192)];
                match m {
                    viewport => self.viewport = v,
                    _ => self.scissor = v,
                }
            }
            stencilFunc | stencilFuncSeparate | stencilMask | stencilMaskSeparate | stencilOp
            | stencilOpSeparate => {
                let (face, k) = match m {
                    stencilFunc | stencilMask | stencilOp => (0x408, 0),
                    _ => (a.u(0), 1),
                };
                for (i, s) in self.stencil.iter_mut().enumerate() {
                    if face != 0x408 && face != 0x404 + i as u32 {
                        continue;
                    }
                    match m {
                        stencilFunc | stencilFuncSeparate => {
                            (s.func, s.value, s.mask) = (a.u(k), a.i(k + 1), a.u(k + 2));
                        }
                        stencilMask | stencilMaskSeparate => s.write = a.u(k),
                        _ => s.ops = [a.u(k), a.u(k + 1), a.u(k + 2)],
                    }
                }
            }
            pixelStorei => {
                let v = a.i(1);
                let ok = match a.u(0) {
                    0x0cf5 | 0x0d05 => matches!(v, 1 | 2 | 4 | 8),
                    0x9243 => matches!(v, 0 | 0x9244),
                    0x9240 | 0x9241 => true,
                    _ => v >= 0,
                };
                if !ok {
                    return self.fail(VALUE);
                }
                self.store.insert(a.u(0), a.i(1));
            }
            getError => return Ret::Num(std::mem::take(&mut self.error) as f64),
            enableVertexAttribArray | disableVertexAttribArray | vertexAttribDivisor => {
                let v = self.vao.clone();
                let mut v = v.data.borrow_mut();
                let Some(p) = v.attribs.get_mut(a.u(0) as usize) else {
                    return self.fail(VALUE);
                };
                match m {
                    vertexAttribDivisor => p.divisor = a.u(1),
                    _ => p.on = m == enableVertexAttribArray,
                }
            }
            vertexAttribPointer | vertexAttribIPointer => {
                let int = m == vertexAttribIPointer;
                let k = 3 + !int as usize;
                let (size, ty) = (a.u(1) as usize, a.u(2));
                let (stride, offset) = (a.i(k), a.i(k + 1));
                let new = self.version == 2;
                let known = match ty {
                    0x1400..=0x1403 => true,
                    0x1404 | 0x1405 => new,
                    0x1406 => !int,
                    0x140b | 0x8368 | 0x8d9f => new && !int,
                    _ => false,
                };
                if !known {
                    return self.fail(ENUM);
                }
                if !(1..=4).contains(&size) || !(0..=255).contains(&stride) || offset < 0 {
                    return self.fail(VALUE);
                }
                let each = type_size(ty) as i32;
                if stride % each != 0 || offset % each != 0 {
                    return self.fail(OPERATION);
                }
                if matches!(ty, 0x8368 | 0x8d9f) && size != 4 {
                    return self.fail(OPERATION);
                }
                let buffer = self.buffers.get(&0x8892).cloned();
                if buffer.is_none() && offset != 0 {
                    return self.fail(OPERATION);
                }
                let packed = matches!(ty, 0x8368 | 0x8d9f);
                let tight = if packed { 4 } else { size * type_size(ty) };
                let v = self.vao.clone();
                let mut v = v.data.borrow_mut();
                let Some(p) = v.attribs.get_mut(a.u(0) as usize) else {
                    return self.fail(VALUE);
                };
                *p = Pointer {
                    on: p.on,
                    divisor: p.divisor,
                    buffer,
                    size,
                    ty,
                    normalized: !int && a.b(3),
                    int,
                    stride: if stride == 0 { tight } else { stride as usize },
                    given: stride as u32,
                    offset: offset as usize,
                };
            }
            vertexAttrib1f | vertexAttrib2f | vertexAttrib3f | vertexAttrib4f | vertexAttrib1fv
            | vertexAttrib2fv | vertexAttrib3fv | vertexAttrib4fv => {
                let v: Vec<u32> = match a.0.get(1) {
                    Some(Arg::Num(_)) => {
                        let f = |i| (a.f(i) as f32).to_bits();
                        (1..a.0.len()).map(f).collect()
                    }
                    _ => a.list(1, true),
                };
                let need = [
                    vertexAttrib1fv,
                    vertexAttrib2fv,
                    vertexAttrib3fv,
                    vertexAttrib4fv,
                ];
                if need
                    .iter()
                    .position(|n| *n == m)
                    .is_some_and(|n| v.len() <= n)
                {
                    return self.fail(VALUE);
                }
                let Some(f) = self.fixed.get_mut(a.u(0) as usize) else {
                    return self.fail(VALUE);
                };
                self.fixed_kind[a.u(0) as usize] = 'f';
                *f = [0, 0, 0, 1f32.to_bits()];
                f.iter_mut().zip(v).for_each(|(f, v)| *f = v);
            }
            texParameteri | texParameterf => {
                let Some(t) = self.texture(a.u(0)) else {
                    return self.fail(OPERATION);
                };
                if matches!(a.u(1), 0x813c | 0x813d) && a.f(2) < 0.0 {
                    return self.fail(VALUE);
                }
                let ok = set_param(&mut t.data.borrow_mut().params, a.u(1), a.f(2));
                if !ok {
                    return self.fail(ENUM);
                }
            }
            samplerParameteri | samplerParameterf => {
                let Some(s) = object!(a, 0, Sampler) else {
                    return self.fail(VALUE);
                };
                let ok = set_param(&mut s.data.borrow_mut(), a.u(1), a.f(2));
                if !ok {
                    return self.fail(ENUM);
                }
            }
            getTexParameter => {
                let Some(t) = self.texture(a.u(0)) else {
                    return self.fail(OPERATION);
                };
                let p = t.data.borrow().params;
                return self.param(&p, a.u(1), true);
            }
            generateMipmap => {
                let Some(t) = self.texture(a.u(0)) else {
                    return self.fail(OPERATION);
                };
                {
                    let t = t.data.borrow();
                    let base = if self.version == 1 {
                        0
                    } else {
                        t.params.levels[0] as usize
                    };
                    let Some(l) = t.level(0, base) else {
                        return self.fail(OPERATION);
                    };
                    let odd = !l.w.is_power_of_two() || !l.h.is_power_of_two();
                    let faces = if t.target == 0x8513 { 6 } else { 1 };
                    let all = (0..faces).all(|f| {
                        t.level(f, base)
                            .is_some_and(|x| x.w == l.w && x.internal == l.internal)
                    });
                    // sizes that numbers beyond 1 and whole numbers don't have
                    let kind = l.format.kind;
                    let sized = l.internal != 0x1906 && !(0x1907..=0x190a).contains(&l.internal);
                    let whole = l.format.is_int() || kind == Kind::Depth;
                    let some = sized && !check::renderable(&l.format, l.internal, true, 2);
                    if odd && self.version == 1 || !all || whole || some || l.w == 0 {
                        return self.fail(OPERATION);
                    }
                }
                let most = t.data.borrow().bytes() * 2;
                if !self.room(&t, most) {
                    return Ret::Undefined;
                }
                let o = t.clone();
                let mut t = t.data.borrow_mut();
                let (base, deep) = (t.params.levels[0] as usize, t.target == 0x806f);
                let base = if self.version == 1 { 0 } else { base };
                if t.level(0, base).is_none() {
                    return self.fail(OPERATION);
                }
                t.faces.iter_mut().for_each(|f| mipmaps(f, base, deep));
                self.room(&o, t.bytes());
            }
            texImage2D | texSubImage2D | texImage3D | texSubImage3D => return self.upload(m, a),
            texStorage2D | texStorage3D => {
                let Some(t) = self.texture(a.u(0)) else {
                    return self.fail(OPERATION);
                };
                let (w, h) = (a.u(3), a.u(4));
                let d = if m == texStorage3D { a.u(5) } else { 1 };
                let known = check::internal_known(a.u(2), 2) && !check::format_known(a.u(2), 2);
                let Some(f) = format(a.u(2), 0x1401).filter(|_| known) else {
                    return self.fail(ENUM);
                };
                if t.data.borrow().fixed || a.u(0) == 0x806f && f.kind == Kind::Depth {
                    return self.fail(OPERATION);
                }
                let whole = w as u64 * h as u64 * d as u64 * f.bytes() as u64 * 6;
                if w.max(h).max(d) > MAX_SIDE || w.min(h).min(d) == 0 || a.u(1) > 13 {
                    return self.fail(VALUE);
                }
                let one = t.data.borrow().target != 0x8513;
                let side = w.max(h).max(if a.u(0) == 0x806f { d } else { 1 });
                if !one && w != h || a.u(1) == 0 || a.u(0) == 0x8c1a && d > 256 {
                    return self.fail(VALUE);
                }
                if a.u(1) > side.ilog2() + 1 {
                    return self.fail(OPERATION);
                }
                if !self.room(&t, if one { whole / 6 } else { whole } as usize * 4 / 3) {
                    return Ret::Undefined;
                }
                let mut t = t.data.borrow_mut();
                let deep = t.target == 0x806f;
                let faces = if t.target == 0x8513 { 6 } else { 1 };
                for face in &mut t.faces[..faces] {
                    let level = |l: u32| {
                        let d = if deep { (d >> l).max(1) } else { d };
                        Some(Level::new(
                            (w >> l).max(1),
                            (h >> l).max(1),
                            d,
                            f,
                            a.u(2),
                            0,
                        ))
                    };
                    *face = (0..a.u(1)).map(level).collect();
                }
                t.fixed = true;
            }
            renderbufferStorage | renderbufferStorageMultisample => {
                let k = if m == renderbufferStorage { 1 } else { 2 };
                let samples = if k == 2 { a.u(1) } else { 0 };
                let internal = a.u(k);
                let floats = matches!(internal, 0x881a | 0x8814);
                let more = match floats && self.version == 1 {
                    true => self.ext("EXT_color_buffer_half_float") || self.color_floats(),
                    false => true,
                };
                if !check::buffer_known(internal, self.version) || !more {
                    return self.fail(ENUM);
                }
                let Some(r) = self.renderbuffer.clone() else {
                    return self.fail(OPERATION);
                };
                let (w, h) = (a.u(k + 1), a.u(k + 2));
                if w.max(h) > MAX_SIDE || a.i(1) < 0 && k == 2 {
                    return self.fail(VALUE);
                }
                let Some(f) = format(internal, 0x1401) else {
                    return self.fail(ENUM);
                };
                if samples > if f.is_int() { 0 } else { 4 } {
                    return self.fail(OPERATION);
                }
                if !self.room(&r, w as usize * h as usize * f.bytes()) {
                    return Ret::Undefined;
                }
                let mut r = r.data.borrow_mut();
                let mut l = Level::new(w, h, 1, f, internal, 0);
                if let Store::Depth(d) = &mut l.store {
                    d.fill(1.0);
                }
                (r.level, r.samples) = (Some(l), samples);
            }
            framebufferRenderbuffer | framebufferTexture2D | framebufferTextureLayer => {
                let f = if a.u(0) == 0x8ca8 {
                    &self.read_from
                } else {
                    &self.draw_to
                };
                let Some(f) = f.clone() else {
                    return self.fail(OPERATION);
                };
                if m == framebufferTextureLayer && a.0.get(2).is_some() {
                    if let Some(t) = object!(a, 2, Texture) {
                        let target = t.data.borrow().target;
                        let max = if target == 0x806f { MAX_SIDE } else { 256 };
                        if !matches!(target, 0x806f | 0x8c1a) {
                            return self.fail(OPERATION);
                        }
                        if a.u(3) > 12 || a.u(4) >= max {
                            return self.fail(VALUE);
                        }
                    }
                }
                let what = match m {
                    framebufferRenderbuffer => match object!(a, 3, Renderbuffer) {
                        Some(r) if !r.data.borrow().bound => return self.fail(OPERATION),
                        r => r.map_or(Attached::None, Attached::Buffer),
                    },
                    framebufferTexture2D => match object!(a, 3, Texture) {
                        None => Attached::None,
                        Some(t) => {
                            let face = a.u(2).wrapping_sub(0x8515);
                            let cube = t.data.borrow().target == 0x8513;
                            let flat = t.data.borrow().target == 0xde1;
                            if cube != (face < 6) || !cube && !flat {
                                return self.fail(OPERATION);
                            }
                            if a.u(4) > if self.version == 1 { 0 } else { 12 } {
                                return self.fail(VALUE);
                            }
                            Attached::Tex(
                                t,
                                if cube { face as usize } else { 0 },
                                a.u(4) as usize,
                                0,
                            )
                        }
                    },
                    _ => object!(a, 2, Texture).map_or(Attached::None, |t| {
                        Attached::Tex(t, 0, a.u(3) as usize, a.u(4) as usize)
                    }),
                };
                let mut f = f.data.borrow_mut();
                match a.u(1) {
                    c @ 0x8ce0..=0x8ce3 => f.colors[(c - 0x8ce0) as usize] = what,
                    p if self.version == 1 => {
                        f.parts[match p {
                            0x8d00 => 0,
                            0x8d20 => 1,
                            _ => 2,
                        }] = what;
                        f.sort();
                    }
                    0x8d00 => f.depth = what,
                    0x8d20 => f.stencil = what,
                    _ => (f.depth, f.stencil) = (what.clone(), what),
                }
            }
            checkFramebufferStatus => {
                let f = if a.u(0) == 0x8ca8 {
                    &self.read_from
                } else {
                    &self.draw_to
                };
                let s = f.as_ref().map_or(0x8cd5, |f| f.data.borrow().status(self));
                return Ret::Num(s as f64);
            }
            drawBuffers => {
                let list = a.enums(0);
                let screen = self.draw_to.is_none();
                let ok = list.iter().enumerate().all(|(i, v)| match (*v, screen) {
                    (0, _) => true,
                    (0x405, true) => list.len() == 1,
                    (v, false) => v == 0x8ce0 + i as u32,
                    _ => false,
                });
                if list
                    .iter()
                    .any(|v| !matches!(v, 0 | 0x405 | 0x8ce0..=0x8cef))
                {
                    return self.fail(ENUM);
                }
                if list.len() > 4 {
                    return self.fail(VALUE);
                }
                if !ok || screen && list.len() != 1 {
                    return self.fail(OPERATION);
                }
                match &self.draw_to {
                    Some(f) => f.data.borrow_mut().draw = Some(list),
                    None => self.screen_draw = list[0] != 0,
                }
            }
            readBuffer => match (&self.read_from, a.u(0)) {
                (_, v) if !matches!(v, 0 | 0x405 | 0x8ce0..=0x8cef) => return self.fail(ENUM),
                (Some(f), v @ (0 | 0x8ce0..=0x8ce3)) => f.data.borrow_mut().read = v,
                (None, v @ (0 | 0x405)) => self.screen_read = v,
                _ => return self.fail(OPERATION),
            },
            clear if a.u(0) & !0x4500 != 0 => return self.fail(VALUE),
            clear => return self.clear_planes(a.u(0)),
            clearBufferfv | clearBufferiv | clearBufferuiv | clearBufferfi => {
                return self.clear_one(m, a)
            }
            readPixels => return self.read_pixels(a),
            copyTexImage2D | copyTexSubImage2D | copyTexSubImage3D => {
                return self.copy_texture(m, a)
            }
            blitFramebuffer => return self.blit(a),
            drawArrays | drawArraysInstanced => {
                let n = if m == drawArrays { 1 } else { a.u(3) };
                return self.draw(a.u(0), a.i(1), a.i(2), None, n);
            }
            drawElements | drawElementsInstanced => {
                let n = if m == drawElements { 1 } else { a.u(4) };
                return self.draw(a.u(0), 0, a.i(1), Some((a.u(2), a.f(3))), n);
            }
            drawRangeElements => {
                if a.u(2) < a.u(1) {
                    return self.fail(VALUE);
                }
                return self.draw(a.u(0), 0, a.i(3), Some((a.u(4), a.f(5))), 1);
            }
            getParameter => return self.parameter(a.u(0)),
            _ => return self.more(m, a),
        }
        Ret::Undefined
    }

    fn buffer(&self, target: u32) -> Option<Ref<Buffer>> {
        match target {
            0x8893 => self.vao.data.borrow().elements.clone(),
            t => self.buffers.get(&t).cloned(),
        }
    }

    fn texture(&self, target: u32) -> Option<Ref<Texture>> {
        let t = if (0x8515..0x851b).contains(&target) {
            0x8513
        } else {
            target
        };
        self.textures.get(&(self.unit, t)).cloned()
    }

    fn compile(&self, s: &mut ShaderObj) {
        let stage = if s.fragment {
            Stage::Fragment
        } else {
            Stage::Vertex
        };
        // (what GLSL calls the extensions a script asked for)
        let all: Vec<String> = match self.version {
            1 => self.extensions.iter().map(|e| format!("GL_{e}")).collect(),
            _ => Vec::new(),
        };
        let mut old: Vec<&str> = all.iter().map(String::as_str).collect();
        if old.contains(&"GL_WEBGL_draw_buffers") {
            old.push("GL_EXT_draw_buffers");
        }
        s.log.clear();
        s.done = None;
        match compile(stage, &s.source, &old) {
            Ok(d) => s.done = Some(Rc::new(d)),
            Err(e) => s.log = format!("ERROR: 0:{e}\n"),
        }
    }

    fn delete(&mut self, a: &Args) {
        let Some(Arg::Object(o)) = a.0.first() else {
            return;
        };
        if matches!(o, Object::Feedback(f) if f.data.borrow().on) {
            self.fail(OPERATION);
            return;
        }
        if o.deleted().replace(true) {
            return;
        }
        // (what is bound is let go; what is in use stays)
        match o {
            Object::Buffer(b) => {
                self.buffers.retain(|_, x| !Rc::ptr_eq(x, b));
                let gone = |x: &Option<Ref<Buffer>>| x.as_ref().is_some_and(|x| Rc::ptr_eq(x, b));
                for r in &mut self.ranges {
                    if r.as_ref().is_some_and(|r| Rc::ptr_eq(&r.0, b)) {
                        *r = None;
                    }
                }
                let mut v = self.vao.data.borrow_mut();
                if gone(&v.elements) {
                    v.elements = None;
                }
                for p in &mut v.attribs {
                    if gone(&p.buffer) {
                        p.buffer = None;
                    }
                }
            }
            Object::Texture(t) => {
                self.textures.retain(|_, x| !Rc::ptr_eq(x, t));
                self.detach(|x| matches!(x, Attached::Tex(x, ..) if Rc::ptr_eq(x, t)));
            }
            Object::Renderbuffer(r) => {
                if self.renderbuffer.as_ref().is_some_and(|x| Rc::ptr_eq(x, r)) {
                    self.renderbuffer = None;
                }
                self.detach(|x| matches!(x, Attached::Buffer(x) if Rc::ptr_eq(x, r)));
            }
            Object::Framebuffer(f) => {
                for at in [&mut self.draw_to, &mut self.read_from] {
                    if at.as_ref().is_some_and(|x| Rc::ptr_eq(x, f)) {
                        *at = None;
                    }
                }
            }
            Object::Program(p) => {
                if !self.program.as_ref().is_some_and(|x| Rc::ptr_eq(x, p)) {
                    p.data.borrow_mut().scrap();
                }
            }
            Object::Feedback(f) => {
                if Rc::ptr_eq(&self.feedback, f) {
                    self.feedback = self.own_feedback.clone();
                }
            }
            Object::Vao(v) => {
                if Rc::ptr_eq(&self.vao, v) {
                    self.vao = self.own_vao.clone();
                }
            }
            Object::Sampler(s) => {
                for x in &mut self.samplers {
                    if x.as_ref().is_some_and(|x| Rc::ptr_eq(x, s)) {
                        *x = None;
                    }
                }
            }
            Object::Query(q) => {
                for at in [&mut self.query, &mut self.written] {
                    if at.as_ref().is_some_and(|x| Rc::ptr_eq(x, q)) {
                        *at = None;
                    }
                }
            }
            _ => {}
        }
    }

    /// Take what `which` says off the bound framebuffers.
    fn detach(&self, which: impl Fn(&Attached) -> bool) {
        for f in [&self.draw_to, &self.read_from].into_iter().flatten() {
            let mut f = f.data.borrow_mut();
            let f = &mut *f;
            let deep = [&mut f.depth, &mut f.stencil];
            for a in f.colors.iter_mut().chain(&mut f.parts).chain(deep) {
                if which(a) {
                    *a = Attached::None;
                }
            }
            if self.version == 1 {
                f.sort();
            }
        }
    }

    /// Methods few pages use.
    fn more(&mut self, m: M, a: &Args) -> Ret {
        use M::*;
        let num = |v: u32| Ret::Num(v as f64);
        match m {
            isBuffer | isTexture | isShader | isProgram | isFramebuffer | isRenderbuffer
            | isVertexArray | isSampler | isQuery | isSync | isTransformFeedback => {
                let kind = match m {
                    isBuffer => 0,
                    isTexture => 1,
                    isShader => 2,
                    isProgram => 3,
                    isFramebuffer => 4,
                    isRenderbuffer => 5,
                    isVertexArray => 6,
                    isSampler => 7,
                    isQuery => 8,
                    isSync => 9,
                    _ => 10,
                };
                let Some(Arg::Object(o)) = a.0.first() else {
                    return Ret::Bool(false);
                };
                // (some exist only once they were bound)
                let used = match o {
                    Object::Texture(t) => t.data.borrow().target != 0,
                    Object::Buffer(b) => b.data.borrow().bound,
                    Object::Framebuffer(f) => f.data.borrow().bound,
                    Object::Renderbuffer(r) => r.data.borrow().bound,
                    Object::Vao(v) => v.data.borrow().bound,
                    Object::Query(q) => q.data.borrow().target != 0,
                    Object::Feedback(f) => f.data.borrow().bound,
                    _ => true,
                };
                let gone = match o {
                    Object::Shader(_) | Object::Program(_) => self.gone(o),
                    _ => o.deleted().get(),
                };
                return Ret::Bool(o.kind() == kind && used && !gone);
            }
            getUniform => {
                let (Some(p), Some(l)) = (object!(a, 0, Program), object!(a, 1, Location)) else {
                    return Ret::Null;
                };
                let l = l.data.borrow();
                let d = p.data.borrow();
                if !Rc::ptr_eq(&l.0, &p) || l.1 != d.turn {
                    self.fail(OPERATION);
                    return Ret::Null;
                }
                let Some(u) = d.linked.as_ref().and_then(|x| x.uniforms.get(l.2)) else {
                    return Ret::Null;
                };
                let n = u.ty.size();
                let mut v = vec![0; n];
                for (s, b) in d.store.iter().zip(u.base) {
                    let at = b.map(|b| b as usize + l.3 as usize * n);
                    if let Some(x) = at.and_then(|at| s.get(at..at + n)) {
                        v.copy_from_slice(x);
                    }
                }
                return typed(&u.ty, &v);
            }
            getVertexAttrib => {
                let i = a.u(0) as usize;
                if i >= MAX_ATTRIBS {
                    self.fail(VALUE);
                    return Ret::Null;
                }
                let v = self.vao.data.borrow();
                let p = &v.attribs[i];
                return match a.u(1) {
                    0x8622 => Ret::Bool(p.on),
                    0x8623 => num(p.size as u32),
                    0x8624 => num(p.given),
                    0x8625 => num(p.ty),
                    0x886a => Ret::Bool(p.normalized),
                    0x88fd if self.version == 2 => Ret::Bool(p.int),
                    0x88fe if self.ext("ANGLE_instanced_arrays") => num(p.divisor),
                    0x889f => match &p.buffer {
                        Some(b) => Ret::Object(Object::Buffer(b.clone())),
                        None => Ret::Null,
                    },
                    0x8626 => {
                        let f = self.fixed[i];
                        match self.fixed_kind[i] {
                            'f' => Ret::Nums('f', f.map(|v| f32::from_bits(v) as f64).to_vec()),
                            'i' => Ret::Nums('i', f.map(|v| v as i32 as f64).to_vec()),
                            k => Ret::Nums(k, f.map(f64::from).to_vec()),
                        }
                    }
                    _ => {
                        drop(v);
                        self.fail(ENUM);
                        Ret::Null
                    }
                };
            }
            getVertexAttribOffset => {
                let v = self.vao.data.borrow();
                let p = v.attribs.get(a.u(0) as usize);
                let at = p.filter(|_| a.u(1) == 0x8645).map(|p| p.offset as u32);
                drop(v);
                if at.is_none() {
                    self.fail(if a.u(1) == 0x8645 { VALUE } else { ENUM });
                }
                return num(at.unwrap_or(0));
            }
            vertexAttribI4i | vertexAttribI4iv | vertexAttribI4ui | vertexAttribI4uiv => {
                let v = match m {
                    vertexAttribI4i | vertexAttribI4ui => (1..5).map(|i| a.u(i)).collect(),
                    _ => a.list(1, false),
                };
                let i = a.u(0) as usize;
                if i >= MAX_ATTRIBS || v.len() < 4 {
                    return self.fail(VALUE);
                }
                self.fixed[i].copy_from_slice(&v[..4]);
                let signed = matches!(m, vertexAttribI4i | vertexAttribI4iv);
                self.fixed_kind[i] = if signed { 'i' } else { 'u' };
            }
            getRenderbufferParameter => {
                let Some(r) = &self.renderbuffer else {
                    self.fail(OPERATION);
                    return Ret::Null;
                };
                let r = r.data.borrow();
                let l = r.level.as_ref();
                let of = |k: usize| l.map_or(0, |l| bits(&l.format, l.internal, k));
                return num(match a.u(1) {
                    0x8d42 => l.map_or(0, |l| l.w),
                    0x8d43 => l.map_or(0, |l| l.h),
                    0x8d44 => l.map_or(0x8056, |l| l.internal),
                    0x8cab if self.version == 2 => r.samples,
                    c @ 0x8d50..=0x8d55 => of((c - 0x8d50) as usize),
                    _ => {
                        drop(r);
                        self.fail(ENUM);
                        return Ret::Null;
                    }
                });
            }
            getFramebufferAttachmentParameter => return self.attachment(a),
            getShaderPrecisionFormat => {
                return match (a.u(0), a.u(1)) {
                    (0x8b30 | 0x8b31, 0x8df0..=0x8df2) => Ret::Nums('a', vec![127.0, 127.0, 23.0]),
                    (0x8b30 | 0x8b31, 0x8df3..=0x8df5) => Ret::Nums('a', vec![31.0, 30.0, 0.0]),
                    _ => {
                        self.fail(ENUM);
                        Ret::Null
                    }
                };
            }
            compressedTexImage2D
            | compressedTexSubImage2D
            | compressedTexImage3D
            | compressedTexSubImage3D => return self.fail(ENUM),
            getSamplerParameter => {
                let Some(s) = object!(a, 0, Sampler) else {
                    return Ret::Null;
                };
                let p = *s.data.borrow();
                return self.param(&p, a.u(1), false);
            }
            createQuery => return Ret::Object(Object::Query(new(Query::default()))),
            beginQuery | endQuery | getQuery => {
                let slot = match a.u(0) {
                    0x8c2f | 0x8d6a => &mut self.query,
                    0x8c88 => &mut self.written,
                    _ => return self.fail(ENUM),
                };
                let mine = slot
                    .as_ref()
                    .is_some_and(|q| q.data.borrow().target == a.u(0));
                match m {
                    getQuery if a.u(1) != 0x8865 => return self.fail(ENUM),
                    getQuery => {
                        let q = slot.clone().filter(|_| mine);
                        return q.map_or(Ret::Null, |q| Ret::Object(Object::Query(q)));
                    }
                    endQuery if !mine => return self.fail(OPERATION),
                    endQuery => {
                        *slot = None;
                        return Ret::Undefined;
                    }
                    _ => {}
                }
                let q = object!(a, 1, Query);
                let (Some(q), None) = (q, &slot) else {
                    return self.fail(OPERATION);
                };
                let was = q.data.borrow().target;
                if q.deleted.get() || was != 0 && was != a.u(0) {
                    return self.fail(OPERATION);
                }
                *q.data.borrow_mut() = Query {
                    target: a.u(0),
                    count: 0,
                };
                *slot = Some(q);
            }
            getQueryParameter => {
                let Some(q) = object!(a, 0, Query) else {
                    return Ret::Null;
                };
                let busy = [&self.query, &self.written]
                    .into_iter()
                    .flatten()
                    .any(|x| Rc::ptr_eq(x, &q));
                if busy || q.data.borrow().target == 0 || q.deleted.get() {
                    return self.fail(OPERATION);
                }
                let (target, count) = (q.data.borrow().target, q.data.borrow().count);
                return match a.u(1) {
                    0x8867 => Ret::Bool(true),
                    0x8866 if target == 0x8c88 => Ret::Num(count as f64),
                    0x8866 => num((count > 0) as u32),
                    _ => {
                        self.fail(ENUM);
                        Ret::Null
                    }
                };
            }
            // drawing is over when the call returns
            fenceSync if a.u(0) != 0x9117 => return self.fail(ENUM),
            fenceSync if a.u(1) != 0 => return self.fail(VALUE),
            fenceSync => return Ret::Object(Object::Sync(new(()))),
            clientWaitSync | waitSync => {
                if object!(a, 0, Sync).is_none_or(|s| s.deleted.get()) {
                    return self.fail(VALUE);
                }
                if m == clientWaitSync {
                    return num(0x911a);
                }
            }
            getSyncParameter => {
                return num(match a.u(1) {
                    0x9112 => 0x9116,
                    0x9113 => 0x9117,
                    0x9114 => 0x9119,
                    0x9115 => 0,
                    _ => {
                        self.fail(ENUM);
                        return Ret::Null;
                    }
                })
            }
            getBufferSubData => {
                let Some(b) = self.buffer(a.u(0)) else {
                    return self.fail(OPERATION);
                };
                let Some(Arg::Room(len, each, _)) = a.0.get(2) else {
                    return self.fail(VALUE);
                };
                let from = (a.u(3) as usize).saturating_mul(*each);
                let n = match a.u(4) as usize {
                    0 => len.saturating_sub(from),
                    n => n.saturating_mul(*each),
                };
                let at = a.u(1) as usize;
                if a.f(1) < 0.0 || from > *len {
                    return self.fail(VALUE);
                }
                let part = b.data.borrow().data.get(at..at + n).map(<[u8]>::to_vec);
                return match part {
                    Some(p) if from + n <= *len => Ret::Into(2, from, p, n, n),
                    _ => self.fail(VALUE),
                };
            }
            getActiveUniforms => {
                let Some(p) = object!(a, 0, Program) else {
                    return Ret::Null;
                };
                let p = p.data.borrow();
                let mut out = Vec::new();
                for i in a.enums(1) {
                    let u = p.linked.as_ref().and_then(|l| l.uniforms.get(i as usize));
                    let Some(u) = u else {
                        drop(p);
                        self.fail(VALUE);
                        return Ret::Null;
                    };
                    out.push(match a.u(2) {
                        0x8a37 => u.ty.gl() as f64,
                        0x8a38 => u.count.max(1) as f64,
                        0x8a3e => 0.0,
                        _ => -1.0,
                    });
                }
                return Ret::Nums(if a.u(2) == 0x8a3e { 'b' } else { 'a' }, out);
            }
            getUniformIndices => {
                let (Some(p), Some(Arg::Names(names))) = (object!(a, 0, Program), a.0.get(1))
                else {
                    return Ret::Null;
                };
                let p = p.data.borrow();
                let place = |n: &String| {
                    let mut all = p.linked.iter().flat_map(|l| &l.uniforms);
                    let i = all.position(|u| u.name == *n || u.name.strip_suffix("[0]") == Some(n));
                    i.map_or(u32::MAX as f64, |i| i as f64)
                };
                return Ret::Nums('a', names.iter().map(place).collect());
            }
            getActiveUniformBlockName | getActiveUniformBlockParameter => {
                let Some(p) = object!(a, 0, Program) else {
                    return Ret::Null;
                };
                let p = p.data.borrow();
                let all = p.linked.as_ref().map_or(&[][..], |l| &l.blocks);
                let Some(b) = all.get(a.u(1) as usize) else {
                    drop(p);
                    self.fail(VALUE);
                    return Ret::Null;
                };
                let uses = |stage| b.copies.iter().any(|c| c.stage == stage);
                return match (m, a.u(2)) {
                    (getActiveUniformBlockName, _) => Ret::Str(b.name.clone()),
                    (_, 0x8a3f) => num(b.binding),
                    (_, 0x8a40) => num(b.size),
                    (_, 0x8a42) => num(0),
                    (_, 0x8a43) => Ret::Nums('u', Vec::new()),
                    (_, 0x8a44) => Ret::Bool(uses(0)),
                    (_, 0x8a46) => Ret::Bool(uses(1)),
                    _ => {
                        drop(p);
                        self.fail(ENUM);
                        Ret::Null
                    }
                };
            }
            getIndexedParameter => {
                let i = a.u(1) as usize;
                let r = match a.u(0) {
                    0x8a28..=0x8a2a => self.ranges.get(i).cloned(),
                    0x8c84 | 0x8c85 | 0x8c8f => self.feedback.data.borrow().buffers.get(i).cloned(),
                    _ => return self.fail(ENUM),
                };
                let Some(r) = r else {
                    return self.fail(VALUE);
                };
                return match (a.u(0), r) {
                    (0x8a28 | 0x8c8f, Some(r)) => Ret::Object(Object::Buffer(r.0)),
                    (0x8a28 | 0x8c8f, None) => Ret::Null,
                    (0x8a29 | 0x8c84, Some(r)) => Ret::Num(r.1 as f64),
                    (_, Some(r)) if r.2 != usize::MAX => Ret::Num(r.2 as f64),
                    _ => num(0),
                };
            }
            getInternalformatParameter => {
                let f = format(a.u(2 - 1), 0x1401);
                if a.u(0) != 0x8d41 || a.u(2) != 0x80a9 || !check::buffer_known(a.u(1), 2) {
                    return self.fail(ENUM);
                }
                return Ret::Nums(
                    'i',
                    match f.is_some_and(|f| f.is_int()) {
                        true => Vec::new(),
                        false => vec![4.0, 1.0],
                    },
                );
            }
            createTransformFeedback => {
                return Ret::Object(Object::Feedback(new(Feedback::default())))
            }
            bindTransformFeedback => {
                if a.u(0) != 0x8e22 {
                    return self.fail(ENUM);
                }
                let f = object!(a, 1, Feedback);
                let gone = f.as_ref().is_some_and(|f| f.deleted.get());
                if gone || self.feedback.data.borrow().going() {
                    return self.fail(OPERATION);
                }
                if let Some(f) = &f {
                    f.data.borrow_mut().bound = true;
                }
                self.feedback = f.unwrap_or_else(|| self.own_feedback.clone());
            }
            beginTransformFeedback => return self.begin_feedback(a.u(0)),
            endTransformFeedback | pauseTransformFeedback | resumeTransformFeedback => {
                return self.end_feedback(m)
            }
            transformFeedbackVaryings => {
                let Some(p) = object!(a, 0, Program) else {
                    return self.fail(VALUE);
                };
                let names = match a.0.get(1) {
                    Some(Arg::Names(n)) => n.clone(),
                    _ => Vec::new(),
                };
                let joined = match a.u(2) {
                    0x8c8c => true,
                    0x8c8d if names.len() > 4 => return self.fail(VALUE),
                    0x8c8d => false,
                    _ => return self.fail(ENUM),
                };
                p.data.borrow_mut().capture = (names, joined);
            }
            getTransformFeedbackVarying => {
                let Some(p) = object!(a, 0, Program) else {
                    return Ret::Null;
                };
                let p = p.data.borrow();
                let Some(l) = &p.linked else {
                    return self.fail(OPERATION);
                };
                return match l.taken.get(a.u(1) as usize) {
                    Some(t) => Ret::Info(t.name.clone(), t.count, t.ty.gl()),
                    None => self.fail(VALUE),
                };
            }
            _ => {}
        }
        Ret::Undefined
    }

    fn param(&mut self, p: &Params, name: u32, texture: bool) -> Ret {
        let num = |v: u32| Ret::Num(v as f64);
        match name {
            0x2800 => num(p.mag),
            0x2801 => num(p.min),
            0x2802 => num(p.wrap[0]),
            0x2803 => num(p.wrap[1]),
            0x8072 if self.version == 2 => num(p.wrap[2]),
            0x813a if self.version == 2 => Ret::Num(p.lod[0] as f64),
            0x813b if self.version == 2 => Ret::Num(p.lod[1] as f64),
            0x884c if self.version == 2 => num(if p.compare { 0x884e } else { 0 }),
            0x884d if self.version == 2 => num(p.func),
            0x813c if texture && self.version == 2 => num(p.levels[0]),
            0x813d if texture && self.version == 2 => num(p.levels[1]),
            _ => {
                self.fail(ENUM);
                Ret::Null
            }
        }
    }

    fn attachment(&mut self, a: &Args) -> Ret {
        let num = |v: u32| Ret::Num(v as f64);
        let f = if a.u(0) == 0x8ca8 {
            &self.read_from
        } else {
            &self.draw_to
        };
        let name = a.u(2);
        let Some(f) = f.clone() else {
            // the canvas itself
            if self.version == 1 {
                return self.fail(OPERATION);
            }
            let w = self.wants;
            let has = match a.u(1) {
                0x405 => true,
                0x1801 => w.depth,
                0x1802 => w.stencil,
                _ => return self.fail(ENUM),
            };
            return match (name, a.u(1)) {
                (0x8cd0, _) => num(if has { 0x8218 } else { 0 }),
                _ if !has => self.fail(OPERATION),
                (0x8210, _) => num(0x2601),
                (0x8211, _) => num(0x8c17),
                (0x8212..=0x8214, 0x405) => num(8),
                (0x8215, 0x405) => num(8 * w.alpha as u32),
                (0x8216, 0x1801) => num(24),
                (0x8217, 0x1802) => num(8),
                (0x8212..=0x8217, _) => num(0),
                _ => self.fail(ENUM),
            };
        };
        let f = f.data.borrow();
        let old = self.version == 1;
        let at = match a.u(1) {
            0x8d00 if old => &f.parts[0],
            0x8d20 if old => &f.parts[1],
            0x821a if old => &f.parts[2],
            0x8d00 => &f.depth,
            0x8d20 => &f.stencil,
            0x821a if f.depth.same(&f.stencil) => &f.depth,
            0x821a if !matches!((&f.depth, &f.stencil), (Attached::None, Attached::None)) => {
                return self.fail(OPERATION);
            }
            0x821a => &Attached::None,
            0x8ce0 => &f.colors[0],
            c @ 0x8ce1..=0x8ce3 if self.ext("WEBGL_draw_buffers") => {
                &f.colors[(c - 0x8ce0) as usize]
            }
            _ => return self.fail(ENUM),
        };
        if name == 0x8211 && a.u(1) == 0x821a {
            return self.fail(OPERATION);
        }
        let types = self.ext("EXT_color_buffer_half_float") || self.color_floats();
        if (0x8210..=0x8217).contains(&name) && old && !(name == 0x8211 && types) {
            return self.fail(ENUM);
        }
        let format = |f: Option<(Format, u32, u32)>| match (name, f) {
            (0x8210, Some((f, ..))) if f.srgb => 0x8c40,
            (0x8210, _) => 0x2601,
            (0x8211, Some((_, i, _))) if (0x8f94..=0x8f97).contains(&i) => 0x8f9c,
            (0x8211, Some((_, 0x8cac | 0x8cad, _))) if a.u(1) != 0x8d20 => 0x1406,
            (0x8211, Some((f, ..))) => match f.kind {
                Kind::Depth if a.u(1) == 0x8d20 => 0x1405,
                Kind::U8 | Kind::Depth => 0x8c17,
                Kind::F32 => 0x1406,
                Kind::I32 => 0x1404,
                Kind::U32 => 0x1405,
            },
            (_, Some((f, i, _))) => bits(&f, i, (name - 0x8212) as usize),
            _ => 0,
        };
        match (at, name) {
            (Attached::None, 0x8cd0) => num(0),
            (Attached::None, _) => {
                self.fail(if old { ENUM } else { OPERATION });
                Ret::Null
            }
            (Attached::Tex(..), 0x8cd0) => num(0x1702),
            (Attached::Buffer(_), 0x8cd0) => num(0x8d41),
            (Attached::Tex(t, ..), 0x8cd1) => Ret::Object(Object::Texture(t.clone())),
            (Attached::Buffer(r), 0x8cd1) => Ret::Object(Object::Renderbuffer(r.clone())),
            (Attached::Tex(_, _, l, _), 0x8cd2) => num(*l as u32),
            (Attached::Tex(t, f, ..), 0x8cd3) if t.data.borrow().target == 0x8513 => {
                num(0x8515 + *f as u32)
            }
            (Attached::Tex(..), 0x8cd3) => num(0),
            (Attached::Tex(_, _, _, z), 0x8cd4) if !old => num(*z as u32),
            (at, 0x8210..=0x8217) => num(format(at.about())),
            _ => {
                self.fail(ENUM);
                Ret::Null
            }
        }
    }

    /// Set a uniform with method `m`.
    fn uniform(&mut self, a: &Args, v: Vec<u32>, kind: char, m: M) -> Ret {
        let Some(l) = object!(a, 0, Location) else {
            return Ret::Undefined;
        };
        let l = l.data.borrow();
        let (o, turn, i, k) = &*l;
        let same = self.program.as_ref().is_some_and(|p| Rc::ptr_eq(p, o));
        let mut p = o.data.borrow_mut();
        let p = &mut *p;
        let Some(u) = p.linked.as_ref().and_then(|l| l.uniforms.get(*i)) else {
            return self.fail(OPERATION);
        };
        if !same || p.turn != *turn {
            return self.fail(OPERATION);
        }
        let n = u.ty.size();
        let sampler = !matches!(u.ty, Ty::Num(..));
        let (base, c, r) = match u.ty {
            Ty::Num(b, c, r) => (b, c as usize, r as usize),
            _ => (Base::Int, 1, 1),
        };
        // what the method's name says: 3x4 numbers, floats or whole ones
        let name = METHODS[m as usize];
        let matrix = name.starts_with("uniformMatrix");
        let digits: Vec<usize> = name
            .chars()
            .filter_map(|c| c.to_digit(10))
            .map(|d| d as usize)
            .collect();
        let shape = match (matrix, &digits[..]) {
            (true, [c, r]) => (*c, *r),
            (true, [c, ..]) => (*c, *c),
            (_, d) => (1, d.first().copied().unwrap_or(1)),
        };
        let flip = matrix && a.b(1);
        let of = match (kind, name.contains("ui")) {
            ('f', _) => Base::Float,
            (_, true) => Base::Uint,
            _ => Base::Int,
        };
        if v.is_empty() || v.len() % n != 0 && shape == (c, r) {
            return self.fail(VALUE);
        }
        if base != of && base != Base::Bool
            || base == Base::Bool && matrix
            || shape != (c, r)
            || v.len() > n && u.count == 0
        {
            return self.fail(OPERATION);
        }
        if sampler && v.iter().any(|v| *v as usize >= UNITS) {
            return self.fail(VALUE);
        }
        let room = (u.count.max(1) - k) as usize * n;
        for (j, v) in v.iter().take(room).enumerate() {
            let mut at = j;
            if flip {
                let e = j % n;
                at = j - e + (e % c) * r + e / c;
            }
            let v = match base {
                Base::Bool if kind == 'f' => (f32::from_bits(*v) != 0.0) as u32 * !0,
                Base::Bool => (*v != 0) as u32 * !0,
                _ => *v,
            };
            for (s, b) in p.store.iter_mut().zip(u.base) {
                let at = b.map(|b| b as usize + *k as usize * n + at);
                if let Some(s) = at.and_then(|at| s.get_mut(at)) {
                    *s = v;
                }
            }
        }
        Ret::Undefined
    }

    // -------------------------------------------------- framebuffers

    /// Take what is drawn on out of its objects, so that nothing else can
    /// reach it meanwhile.
    fn take(&mut self, read: bool) -> Option<Taken> {
        let f = if read { &self.read_from } else { &self.draw_to };
        let Some(f) = f else {
            if self.is_gone() {
                // (what is on the screen stays until something is drawn)
                let dirty = self.dirty;
                self.fresh();
                self.dirty = dirty;
            }
            self.shown = false;
            self.dirty |= !read;
            let s = &mut self.screen;
            let (w, h) = (s.color.w, s.color.h);
            let mut has = s.color.format.has;
            has[3] = self.wants.alpha;
            // (left alone when it isn't drawn on)
            let used = if read {
                self.screen_read != 0
            } else {
                self.screen_draw
            };
            let color = used.then(|| {
                let store = std::mem::replace(&mut s.color.store, Store::U8(Vec::new()));
                (store, has, s.color.format, 0)
            });
            return Some(Taken {
                w,
                h,
                colors: vec![color],
                depth: Some((Store::Depth(std::mem::take(&mut s.depth)), 0)),
                stencil: Some((std::mem::take(&mut s.stencil), 0)),
                hides: [!self.wants.depth, !self.wants.stencil],
            });
        };
        let mut f = f.data.borrow_mut();
        let f = &mut *f;
        if f.status(self) != 0x8cd5 {
            return None;
        }
        let (w, h) = f.size()?;
        let mut colors = Vec::new();
        for (i, c) in f.colors.iter().enumerate() {
            let on = match (&f.draw, read) {
                (_, true) => f.read == 0x8ce0 + i as u32,
                (Some(d), _) => d.get(i).is_some_and(|d| *d != 0),
                (None, _) => i == 0,
            };
            let t = if on { c.take() } else { None };
            colors.push(t.map(|(s, f, at)| (s, f.has, f, at)));
        }
        let depth = f.depth.take().map(|(s, _, at)| (s, at));
        let stencil = f.stencil.take_stencil();
        Some(Taken {
            w,
            h,
            colors,
            depth,
            stencil: stencil.filter(|s| !s.0.is_empty()),
            hides: [false; 2],
        })
    }

    fn give(&mut self, t: Taken, read: bool) {
        let f = if read { &self.read_from } else { &self.draw_to };
        let mut colors = t.colors.into_iter();
        let Some(f) = f else {
            let s = &mut self.screen;
            if let Some(Some((c, ..))) = colors.next() {
                s.color.store = c;
            }
            if let Some((Store::Depth(d), _)) = t.depth {
                s.depth = d;
            }
            s.stencil = t.stencil.map(|s| s.0).unwrap_or_default();
            return;
        };
        let f = f.data.borrow();
        for (c, at) in colors.zip(&f.colors) {
            if let Some((s, ..)) = c {
                at.give(s);
            }
        }
        if let Some((s, _)) = t.depth {
            f.depth.give(s);
        }
        if let Some((s, _)) = t.stencil {
            f.stencil.give_stencil(s);
        }
    }

    /// `x0, y0, x1, y1` that drawing may reach.
    fn clip(&self, w: u32, h: u32) -> [i32; 4] {
        let mut c = [0, 0, w as i32, h as i32];
        if self.on(0xc11) {
            let s = self.scissor;
            c = [
                s[0].max(0),
                s[1].max(0),
                s[0].saturating_add(s[2]).min(c[2]),
                s[1].saturating_add(s[3]).min(c[3]),
            ];
        }
        [c[0], c[1], c[2].max(c[0]), c[3].max(c[1])]
    }

    fn clear_planes(&mut self, bits: u32) -> Ret {
        let Some(mut t) = self.take(false) else {
            return self.fail(FRAMEBUFFER);
        };
        let ints = t.colors.iter().flatten().any(|c| c.2.is_int());
        if self.on(0x8c89) || ints && bits & 0x4000 != 0 {
            self.give(t, false);
            return match self.on(0x8c89) {
                true => Ret::Undefined,
                false => self.fail(OPERATION),
            };
        }
        let (color, depth, stencil) = self.clear;
        let c = self.clip(t.w, t.h);
        if bits & 0x4000 != 0 {
            for p in t.colors.iter_mut().flatten() {
                wipe(p, t.w, c, color.map(f32::to_bits), self.mask);
            }
        }
        if bits & 0x100 != 0 && self.depth.1 {
            wipe_depth(&mut t, c, depth);
        }
        if bits & 0x400 != 0 {
            wipe_stencil(&mut t, c, stencil as u8, self.stencil[0].write as u8);
        }
        self.give(t, false);
        Ret::Undefined
    }

    fn clear_one(&mut self, m: M, a: &Args) -> Ret {
        use M::*;
        let what = a.u(0);
        let known = match m {
            clearBufferfv => matches!(what, 0x1800 | 0x1801),
            clearBufferiv => matches!(what, 0x1800 | 0x1802),
            clearBufferuiv => what == 0x1800,
            _ => what == 0x84f9,
        };
        if !known {
            return self.fail(ENUM);
        }
        let v = a.part(2, m == clearBufferfv, 3);
        let need = if what == 0x1800 { 4 } else { 1 };
        let i = a.u(1) as usize;
        if m != clearBufferfi && v.len() < need || i >= if what == 0x1800 { 4 } else { 1 } {
            return self.fail(VALUE);
        }
        let Some(mut t) = self.take(false) else {
            return self.fail(FRAMEBUFFER);
        };
        let c = self.clip(t.w, t.h);
        let mask = self.stencil[0].write as u8;
        let mut wrong = false;
        let off = self.on(0x8c89);
        match what {
            _ if off => {}
            0x1800 => {
                if let Some(Some(p)) = t.colors.get_mut(i) {
                    let kind = match m {
                        clearBufferfv => matches!(p.2.kind, Kind::U8 | Kind::F32),
                        clearBufferiv => p.2.kind == Kind::I32,
                        _ => p.2.kind == Kind::U32,
                    };
                    wrong = !kind;
                    if kind {
                        wipe(p, t.w, c, [v[0], v[1], v[2], v[3]], self.mask);
                    }
                }
            }
            0x84f9 => {
                if self.depth.1 {
                    wipe_depth(&mut t, c, a.f(2).clamp(0.0, 1.0) as f32);
                }
                wipe_stencil(&mut t, c, a.i(3) as u8, mask);
            }
            0x1801 if self.depth.1 => {
                wipe_depth(&mut t, c, f32::from_bits(v[0]).clamp(0.0, 1.0));
            }
            0x1802 => wipe_stencil(&mut t, c, v[0] as u8, mask),
            _ => {}
        }
        self.give(t, false);
        if wrong {
            return self.fail(OPERATION);
        }
        Ret::Undefined
    }

    // -------------------------------------------------- drawing

    fn draw(
        &mut self,
        mode: u32,
        first: i32,
        count: i32,
        elements: Option<(u32, f64)>,
        instances: u32,
    ) -> Ret {
        if mode > 6 {
            return self.fail(ENUM);
        }
        if first < 0 || count < 0 || instances > i32::MAX as u32 {
            return self.fail(VALUE);
        }
        if elements.is_some_and(|e| e.1 < 0.0) {
            return self.fail(VALUE);
        }
        let elements = elements.map(|e| (e.0, e.1.min(1e15) as usize));
        if self.on(0xb90) && self.planes()[1] {
            let [a, b] = &self.stencil;
            let value = |s: &Stencil| s.value.clamp(0, 255);
            if value(a) != value(b) || (a.mask ^ b.mask | a.write ^ b.write) & 255 != 0 {
                return self.fail(OPERATION);
            }
        }
        let Some(program) = self.program.clone() else {
            return self.fail(OPERATION);
        };
        let mut program = program.data.borrow_mut();
        let program = &mut *program;
        let Some(p) = &program.linked else {
            return self.fail(OPERATION);
        };
        let vao = self.vao.clone();
        let vao = vao.data.borrow();
        let index = vao.elements.as_ref().map(|b| b.data.borrow());
        let nothing = count == 0 || instances == 0;
        let mut indices: Option<(&[u8], usize)> = None;
        if let Some((ty, offset)) = elements {
            let size = match ty {
                0x1401 => 1,
                0x1403 => 2,
                0x1405 if self.ext("OES_element_index_uint") => 4,
                _ => return self.fail(ENUM),
            };
            if offset % size != 0 {
                return self.fail(OPERATION);
            }
            let end = offset + count as usize * size;
            match index.as_ref().and_then(|b| b.data.get(offset..end)) {
                Some(d) => indices = Some((d, size)),
                None if nothing && index.is_some() => {}
                None => return self.fail(OPERATION),
            }
            if self.feedback.data.borrow().going() {
                return self.fail(OPERATION);
            }
        }
        let new = self.version == 2;
        let at = |i: usize| -> Option<u32> {
            let Some((d, size)) = indices else {
                return Some(first as u32 + i as u32);
            };
            let (v, end) = match size {
                1 => (d[i] as u32, 0xff),
                2 => (u16::from_le_bytes([d[2 * i], d[2 * i + 1]]) as u32, 0xffff),
                _ => {
                    let b = &d[4 * i..];
                    (u32::from_le_bytes([b[0], b[1], b[2], b[3]]), !0)
                }
            };
            (!new || v != end).then_some(v)
        };
        if vao.attribs.iter().any(|a| a.on && a.buffer.is_none()) {
            return self.fail(OPERATION);
        }
        // every vertex must be in the buffers
        let most = match indices {
            None => (first as u64 + count as u64).saturating_sub(1),
            Some(_) => (0..count as usize).filter_map(at).max().unwrap_or(0) as u64,
        };
        let held: Vec<_> = vao
            .attribs
            .iter()
            .map(|a| a.buffer.as_ref().map(|b| b.data.borrow()))
            .collect();
        if self.version == 1 && !p.attribs.is_empty() {
            // (one at least must go on from vertex to vertex)
            let on = |a: &&crate::link::Attrib| vao.attribs[a.location as usize].on;
            let mut used = p.attribs.iter().filter(on).peekable();
            let each = |a: &crate::link::Attrib| vao.attribs[a.location as usize].divisor > 0;
            if used.peek().is_some() && used.all(each) {
                return self.fail(OPERATION);
            }
        }
        let mut attrs: Vec<Attr> = self.fixed.iter().map(|f| Attr::Fixed(*f)).collect();
        for a in &p.attribs {
            let kind = match a.ty {
                Ty::Num(Base::Int, ..) => 'i',
                Ty::Num(Base::Uint, ..) => 'u',
                _ => 'f',
            };
            for l in a.location as usize..a.location as usize + a.columns() {
                let v = &vao.attribs[l];
                // whole numbers go only to whole numbers
                let has = match (v.on, v.int, v.ty) {
                    (false, ..) => self.fixed_kind[l],
                    (_, false, _) => 'f',
                    (_, _, 0x1400 | 0x1402 | 0x1404) => 'i',
                    _ => 'u',
                };
                if new && kind != has {
                    return self.fail(OPERATION);
                }
                if !v.on {
                    continue;
                }
                let Some(b) = &held[l] else {
                    return self.fail(OPERATION);
                };
                let last = match v.divisor {
                    0 => most,
                    d => (instances as u64).saturating_sub(1) / d as u64,
                };
                let packed = matches!(v.ty, 0x8368 | 0x8d9f);
                let one = if packed { 4 } else { v.size * type_size(v.ty) } as u64;
                if !nothing && v.offset as u64 + last * v.stride as u64 + one > b.data.len() as u64
                {
                    return self.fail(OPERATION);
                }
                attrs[l] = Attr::Array {
                    data: &b.data,
                    offset: v.offset,
                    stride: v.stride,
                    size: v.size,
                    ty: v.ty,
                    normalized: v.normalized,
                    int: v.int,
                    divisor: v.divisor,
                };
            }
        }
        // uniform blocks
        for b in &p.blocks {
            let Some((o, from, n)) = self.ranges[b.binding as usize].clone() else {
                return self.fail(OPERATION);
            };
            let o = o.data.borrow();
            let data = o.data.get(from..).unwrap_or_default();
            let data = &data[..data.len().min(n)];
            if data.len() < b.size as usize {
                return self.fail(OPERATION);
            }
            for c in &b.copies {
                let b = &data[c.at as usize..c.at as usize + 4];
                program.store[c.stage][c.slot as usize] =
                    u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            }
        }
        let mut found = [Vec::new(), Vec::new()];
        for stage in 0..2 {
            for (i, slot) in p.samplers[stage].iter().enumerate() {
                let code = [&p.vs, &p.fs][stage];
                let kind = code.tex.iter().find(|t| t.sampler == i as u32);
                let target = match kind.map(|t| t.kind.shape) {
                    Some(crate::glsl::types::Shape::Cube) => 0x8513,
                    Some(crate::glsl::types::Shape::D3) => 0x806f,
                    Some(crate::glsl::types::Shape::Array) => 0x8c1a,
                    _ => 0xde1,
                };
                let unit = program.store[stage][*slot as usize] as usize % UNITS;
                let t = self.textures.get(&(unit, target)).cloned();
                found[stage].push((unit, t, target));
            }
        }
        // one unit has one kind of texture
        let mut all: Vec<_> = found.iter().flatten().map(|f| (f.0, f.2)).collect();
        all.sort_unstable();
        all.dedup();
        if all.windows(2).any(|w| w[0].0 == w[1].0) {
            return self.fail(OPERATION);
        }
        // what is drawn on can't be read meanwhile
        if let Some(f) = self.draw_to.clone() {
            let f = f.data.borrow();
            let deep = self.on(0xb71) || self.on(0xb90);
            let on = f
                .colors
                .iter()
                .chain([&f.depth, &f.stencil].into_iter().filter(|_| deep));
            for a in on {
                let Attached::Tex(x, _, l, _) = a else {
                    continue;
                };
                let reads = |f: &(usize, Option<Ref<Texture>>, u32)| {
                    f.1.as_ref().is_some_and(|t| Rc::ptr_eq(t, x)) && {
                        let p = self.params(f.0, &x.data.borrow());
                        let mips = !matches!(p.min, 0x2600 | 0x2601);
                        let first = if new { p.levels[0] as usize } else { 0 };
                        *l == first || mips && *l > first && *l <= p.levels[1] as usize
                    }
                };
                // (one that isn't complete isn't read at all)
                let whole = |f: &(usize, Option<Ref<Texture>>, u32)| {
                    let t = f.1.as_ref().map(|t| t.data.borrow());
                    !self.view(f.0, &t).is_black()
                };
                if found.iter().flatten().any(|f| reads(f) && whole(f)) {
                    return self.fail(OPERATION);
                }
            }
        }
        let Some(mut t) = self.take(false) else {
            return self.fail(FRAMEBUFFER);
        };
        // what the shader writes must fit the pictures
        let wrong = t.colors.iter().enumerate().any(|(i, c)| {
            let Some((_, has, f, _)) = c else {
                return false;
            };
            let writes = has.iter().zip(self.mask).any(|(h, m)| *h && m);
            let out = p.kinds.iter().find(|k| k.0 as usize == i).map(|k| k.1);
            let base = match f.kind {
                Kind::I32 => Base::Int,
                Kind::U32 => Base::Uint,
                _ => Base::Float,
            };
            writes && out.is_some_and(|o| o != base)
        });
        if wrong || nothing {
            self.give(t, false);
            return match wrong {
                true => self.fail(OPERATION),
                false => Ret::Undefined,
            };
        }
        let held = found.each_ref().map(|f| {
            f.iter()
                .map(|(u, t, _)| (*u, t.as_ref().map(|t| t.data.borrow())))
                .collect::<Vec<_>>()
        });
        let views = [0, 1].map(|s| {
            held[s]
                .iter()
                .map(|(u, t)| self.view(*u, t))
                .collect::<Vec<_>>()
        });
        let cull = self.on(0xb44);
        let depth_on = self.on(0xb71) && t.depth.is_some() && !t.hides[0];
        let stencil_on = self.on(0xb90) && t.stencil.is_some() && !t.hides[1];
        let fixed = Fixed {
            viewport: self.viewport,
            range: self.range,
            clip: self.clip(t.w, t.h),
            cull: [cull && self.cull != 0x405, cull && self.cull != 0x404],
            clockwise: self.front == 0x900,
            offset: self.on(0x8037).then_some(self.offset),
            depth: depth_on.then_some(self.depth.0),
            depth_write: self.depth.1,
            stencil: stencil_on.then_some(self.stencil),
            blend: self.on(0xbe2).then_some(self.blend),
            mask: self.mask,
        };
        let stop = Stop {
            deadline: self.deadline,
            ..Stop::default()
        };
        let shape = match mode {
            0 => Shape::Points,
            1..=3 => Shape::Lines,
            _ => Shape::Triangles,
        };
        let drawing = Drawing {
            program: p,
            fixed: &fixed,
            attrs: &attrs,
            uniforms: [&program.store[0], &program.store[1]],
            views: [&views[0], &views[1]],
            stop: &stop,
            shape,
        };
        let mut captured = Ok(());
        if self.feedback.data.borrow().going() {
            let count = count as usize;
            let whole = match mode {
                1 => count / 2 * 2,
                4 => count / 3 * 3,
                _ => count,
            };
            let mut next = assemble(mode, count, instances, &at);
            let all = whole.saturating_mul(instances as usize);
            captured = self.capture(&drawing, mode, program.capture.1, &mut next, all);
        }
        let mut next = assemble(mode, count as usize, instances, &at);
        let n = t.w as usize * t.h as usize;
        let mut target = Target {
            width: t.w as usize,
            height: t.h as usize,
            colors: t
                .colors
                .iter_mut()
                .map(|c| {
                    let (store, has, f, from) = c.as_mut()?;
                    (store.len() >= *from + n).then_some(Plane {
                        store,
                        has: *has,
                        srgb: f.srgb,
                        from: *from,
                    })
                })
                .collect(),
            depth: match &mut t.depth {
                Some((Store::Depth(d), from)) => d.get_mut(*from..*from + n),
                _ => None,
            },
            stencil: match &mut t.stencil {
                Some((s, from)) => s.get_mut(*from..*from + n),
                _ => None,
            },
        };
        let done = match captured {
            Err(true) => Some(0),
            Err(false) => None,
            Ok(()) if self.on(0x8c89) => Some(0),
            Ok(()) => draw(&drawing, &mut target, &mut next),
        };
        if let (Some(q), Some(n)) = (&self.query, done) {
            q.data.borrow_mut().count += n;
        }
        drop(views);
        drop(held);
        self.give(t, false);
        if done.is_none() {
            self.lost = true;
            self.error = 0x9242;
        }
        if captured == Err(true) {
            return self.fail(OPERATION);
        }
        Ret::Undefined
    }

    /// How unit `unit` reads `t`: as its sampler says, or the texture.
    fn params(&self, unit: usize, t: &Texture) -> Params {
        let own = self.samplers[unit].as_ref().map(|s| *s.data.borrow());
        // (levels stay the texture's own)
        Params {
            levels: t.params.levels,
            ..own.unwrap_or(t.params)
        }
    }

    /// What the shaders see in a unit.
    fn view<'t>(&self, unit: usize, t: &'t Option<std::cell::Ref<Texture>>) -> View<'t> {
        let Some(t) = t else {
            return View::default();
        };
        // (numbers beyond 1 aren't smoothed everywhere)
        let of = |ty| match ty {
            0x1406 => self.version == 1 && !self.ext("OES_texture_float_linear"),
            0x8d61 => !self.ext("OES_texture_half_float_linear"),
            _ => false,
        };
        let first = t.level(0, 0).map_or(0, |l| l.ty);
        let p = self.params(unit, t);
        if of(first) && (p.mag != 0x2600 || !matches!(p.min, 0x2600 | 0x2700)) {
            return View::default();
        }
        t.view(&p, self.version == 1)
    }
}

/// Can this be the name of something in a shader?
fn named(s: &str, version: u32) -> bool {
    let odd = |c: char| !c.is_ascii() || matches!(c, '"' | '$' | '\\' | '@' | '`' | '\'');
    s.len() <= if version == 1 { 256 } else { 1024 } && !s.contains(odd)
}

/// The primitives of a drawing, one after the other.
fn assemble<'a>(
    mode: u32,
    count: usize,
    instances: u32,
    at: &'a dyn Fn(usize) -> Option<u32>,
) -> impl FnMut() -> Option<([u32; 3], u32)> + 'a {
    let mut inst = 0;
    let mut i = 0;
    // the corners since the start of the strip, and the first of all
    let mut last: Vec<u32> = Vec::new();
    let mut first = 0;
    let mut n = 0usize;
    move || loop {
        if inst >= instances {
            return None;
        }
        let v = if i < count { at(i) } else { None };
        i += 1;
        let Some(v) = v else {
            // the end of a strip or of all; a loop closes
            let close = (mode == 2 && n >= 2).then(|| [last[last.len() - 1], first, 0]);
            let owner = inst;
            last.clear();
            n = 0;
            if i > count {
                inst += 1;
                i = 0;
            }
            if let Some(c) = close {
                return Some((c, owner));
            }
            continue;
        };
        n += 1;
        if n == 1 {
            first = v;
        }
        last.push(v);
        let k = last.len();
        let out = match mode {
            0 => {
                last.clear();
                Some([v, 0, 0])
            }
            1 if k == 2 => {
                let p = [last[0], v, 0];
                last.clear();
                Some(p)
            }
            2 | 3 if k >= 2 => {
                let p = [last[k - 2], v, 0];
                last.drain(..k - 1);
                Some(p)
            }
            4 if k == 3 => {
                let p = [last[0], last[1], v];
                last.clear();
                Some(p)
            }
            5 if k == 3 => {
                let p = match n % 2 {
                    1 => [last[0], last[1], v],
                    _ => [last[1], last[0], v],
                };
                last.remove(0);
                Some(p)
            }
            6 if k == 3 => {
                let p = [first, last[1], v];
                last.remove(1);
                Some(p)
            }
            _ => None,
        };
        if let Some(p) = out {
            return Some((p, inst));
        }
    }
}

struct Taken {
    w: u32,
    h: u32,
    /// pixels, which channels may change, format, where the layer starts
    colors: Vec<Option<(Store, [bool; 4], Format, usize)>>,
    depth: Option<(Store, usize)>,
    stencil: Option<(Vec<u8>, usize)>,
    /// The canvas has a plane for depth, for stencil, that the script
    /// didn't ask for.
    hides: [bool; 2],
}

fn wipe(
    p: &mut (Store, [bool; 4], Format, usize),
    w: u32,
    c: [i32; 4],
    v: [u32; 4],
    mask: [bool; 4],
) {
    let (store, has, f, from) = p;
    let m: [bool; 4] = std::array::from_fn(|k| has[k] && mask[k]);
    let floats = v.map(f32::from_bits);
    let mut bytes = floats.map(|v| v.clamp(0.0, 1.0));
    if f.srgb {
        for b in &mut bytes[..3] {
            *b = unlight(*b);
        }
    }
    let bytes = bytes.map(to_u8);
    for y in c[1]..c[3] {
        let row = *from + y as usize * w as usize;
        for i in row + c[0] as usize..row + c[2] as usize {
            for k in 0..4 {
                if m[k] {
                    match store {
                        Store::U8(s) if i < s.len() => s[i][k] = bytes[k],
                        Store::F32(s) if i < s.len() => s[i][k] = floats[k],
                        Store::U32(s) if i < s.len() => s[i][k] = v[k],
                        _ => {}
                    }
                }
            }
        }
    }
}

fn wipe_depth(t: &mut Taken, c: [i32; 4], v: f32) {
    if let Some((Store::Depth(d), from)) = &mut t.depth {
        for y in c[1]..c[3] {
            let row = *from + y as usize * t.w as usize;
            if let Some(r) = d.get_mut(row + c[0] as usize..row + c[2] as usize) {
                r.fill(v);
            }
        }
    }
}

fn wipe_stencil(t: &mut Taken, c: [i32; 4], v: u8, mask: u8) {
    if let Some((s, from)) = &mut t.stencil {
        for y in c[1]..c[3] {
            let row = *from + y as usize * t.w as usize;
            for b in s
                .iter_mut()
                .take(row + c[2] as usize)
                .skip(row + c[0] as usize)
            {
                *b = (*b & !mask) | (v & mask);
            }
        }
    }
}

/// Channels a format lacks read as 0, and alpha as 1; gray is taken from
/// red.
fn lack(s: &mut Store, at: usize, n: usize, f: &Format) {
    if f.gray && f.has[0] {
        match s {
            Store::U8(v) => v[at..at + n].iter_mut().for_each(|p| {
                *p = [p[0], p[0], p[0], if f.has[3] { p[3] } else { 255 }];
            }),
            Store::F32(v) => v[at..at + n].iter_mut().for_each(|p| {
                *p = [p[0], p[0], p[0], if f.has[3] { p[3] } else { 1.0 }];
            }),
            _ => {}
        }
        return;
    }
    for i in at..at + n {
        for k in 0..4 {
            if !f.has[k] {
                match s {
                    Store::U8(v) => v[i][k] = if k == 3 { 255 } else { 0 },
                    Store::F32(v) => v[i][k] = if k == 3 { 1.0 } else { 0.0 },
                    Store::U32(v) => v[i][k] = (k == 3) as u32,
                    Store::Depth(_) => {}
                }
            }
        }
    }
}

/// Is `v` a value of the texture parameter `name`?
fn value_known(name: u32, v: u32) -> bool {
    match name {
        0x2800 => matches!(v, 0x2600 | 0x2601),
        0x2801 => matches!(v, 0x2600 | 0x2601 | 0x2700..=0x2703),
        0x2802 | 0x2803 | 0x8072 => matches!(v, 0x2901 | 0x812f | 0x8370),
        0x884c => matches!(v, 0 | 0x884e),
        0x884d => matches!(v, 0x200..=0x207),
        _ => true,
    }
}

fn set_param(p: &mut Params, name: u32, v: f64) -> bool {
    let e = v as i64 as u32;
    match name {
        0x2800 => p.mag = e,
        0x2801 => p.min = e,
        0x2802 => p.wrap[0] = e,
        0x2803 => p.wrap[1] = e,
        0x8072 => p.wrap[2] = e,
        0x813a => p.lod[0] = v as f32,
        0x813b => p.lod[1] = v as f32,
        0x813c => p.levels[0] = e.min(1000),
        0x813d => p.levels[1] = e,
        0x884c => p.compare = e == 0x884e,
        0x884d => p.func = e,
        _ => return false,
    }
    true
}

/// The value of a uniform.
fn typed(ty: &Ty, v: &[u32]) -> Ret {
    let (base, n) = match ty {
        Ty::Num(b, c, r) => (*b, c * r),
        _ => (Base::Int, 1),
    };
    let one = |v: &u32| match base {
        Base::Float => f32::from_bits(*v) as f64,
        Base::Int => *v as i32 as f64,
        Base::Uint => *v as f64,
        Base::Bool => (*v != 0) as u32 as f64,
    };
    match (base, n) {
        (Base::Bool, 1) => Ret::Bool(v[0] != 0),
        (_, 1) => Ret::Num(one(&v[0])),
        _ => {
            let kind = match base {
                Base::Float => 'f',
                Base::Int => 'i',
                Base::Uint => 'u',
                Base::Bool => 'b',
            };
            Ret::Nums(kind, v.iter().map(one).collect())
        }
    }
}

impl ProgramObj {
    fn link(&mut self) {
        self.linked = None;
        self.log.clear();
        self.turn += 1;
        let find = |f: bool| {
            let s = self
                .shaders
                .iter()
                .find(|s| s.data.borrow().fragment == f)?;
            s.data.borrow().done.clone()
        };
        let (Some(vs), Some(fs)) = (find(false), find(true)) else {
            self.log = "a program needs two compiled shaders".into();
            return;
        };
        match link(&vs, &fs, &self.wanted, &self.capture.0) {
            Ok(p) => {
                self.store = p.slots.map(|n| vec![0; n as usize]);
                self.linked = Some(p);
            }
            Err(e) => self.log = e,
        }
    }
}

impl ProgramObj {
    /// It is deleted and out of use: its shaders may go.
    fn scrap(&mut self) {
        for s in self.shaders.drain(..) {
            s.data.borrow_mut().uses -= 1;
        }
    }
}

impl Attached {
    /// Do both name the same picture?
    fn same(&self, o: &Attached) -> bool {
        match (self, o) {
            (Attached::Tex(a, f, l, z), Attached::Tex(b, g, m, y)) => {
                Rc::ptr_eq(a, b) && (f, l, z) == (g, m, y)
            }
            (Attached::Buffer(a), Attached::Buffer(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// Its format, the name of that, and the type it was made with.
    fn about(&self) -> Option<(Format, u32, u32)> {
        let of = |l: &Level| (l.format, l.internal, l.ty);
        match self {
            Attached::None => None,
            Attached::Tex(t, f, l, _) => t.data.borrow().level(*f, *l).map(of),
            Attached::Buffer(r) => r.data.borrow().level.as_ref().map(of),
        }
    }

    /// Run `f` on what is attached.
    fn with<T>(&self, f: impl FnOnce(&mut Level, usize) -> T) -> Option<T> {
        match self {
            Attached::None => None,
            Attached::Tex(t, face, l, z) => {
                let mut t = t.data.borrow_mut();
                let l = t.faces[*face].get_mut(*l)?.as_mut()?;
                Some(f(l, *z * l.w as usize * l.h as usize))
            }
            Attached::Buffer(r) => r.data.borrow_mut().level.as_mut().map(|l| f(l, 0)),
        }
    }

    fn take_stencil(&self) -> Option<(Vec<u8>, usize)> {
        self.with(|l, at| (std::mem::take(&mut l.stencil), at))
    }

    fn give_stencil(&self, s: Vec<u8>) {
        self.with(|l, _| l.stencil = s);
    }

    /// Take the pixels out: format, and where the layer starts.
    fn take(&self) -> Option<(Store, Format, usize)> {
        self.with(|l, at| {
            let s = std::mem::replace(&mut l.store, Store::U8(Vec::new()));
            (s, l.format, at)
        })
    }

    fn give(&self, s: Store) {
        if !s.is_empty() {
            self.with(|l, _| l.store = s);
        }
    }

    fn size(&self) -> Option<(u32, u32)> {
        match self {
            Attached::None => None,
            _ => Some(
                self.with(|l, at| match at < l.store.len() {
                    true => (l.w, l.h),
                    false => (0, 0),
                })
                .unwrap_or_default(),
            ),
        }
    }

    fn samples(&self) -> u32 {
        match self {
            Attached::Buffer(r) => r.data.borrow().samples,
            _ => 0,
        }
    }
}

impl Framebuffer {
    /// Its size, if all pictures have the same.
    fn size(&self) -> Option<(u32, u32)> {
        let all = self.colors.iter().chain([&self.depth, &self.stencil]);
        let mut all = all.filter_map(Attached::size);
        let first = all.next()?;
        all.all(|s| s == first).then_some(first)
    }

    /// WebGL 1 has a place for depth and stencil together.
    fn sort(&mut self) {
        let [depth, stencil, both] = &self.parts;
        (self.depth, self.stencil) = match both {
            Attached::None => (depth.clone(), stencil.clone()),
            b => (b.clone(), b.clone()),
        };
    }

    /// What `checkFramebufferStatus` says.
    fn status(&self, gl: &Gl) -> u32 {
        let none = |a: &Attached| matches!(a, Attached::None);
        let old = gl.version == 1;
        let floats = gl.color_floats() || gl.ext("EXT_color_buffer_half_float") && old;
        let mut some = false;
        for a in &self.colors {
            // (all faces of a cube must be there)
            if let Attached::Tex(t, f, l, _) = a {
                let t = t.data.borrow();
                let side = t.level(*f, *l).map(|l| (l.w, l.internal));
                if t.target == 0x8513
                    && (0..6).any(|f| t.level(f, *l).map(|l| (l.w, l.internal)) != side)
                {
                    return 0x8cd6;
                }
            }
            let good = match a.about() {
                None if none(a) => continue,
                None => false,
                Some((f, internal, _)) => {
                    check::renderable(&f, internal, floats, gl.version)
                        || !old && internal == 0x881a && gl.ext("EXT_color_buffer_half_float")
                }
            };
            if !good || a.size().is_none_or(|s| s.0 == 0 || s.1 == 0) {
                return 0x8cd6;
            }
            some = true;
        }
        let parts: &[Attached] = if old { &self.parts } else { &[] };
        let deep = [&self.depth, &self.stencil];
        for (i, a) in deep.into_iter().enumerate() {
            if none(a) {
                continue;
            }
            let good = a.about().is_some_and(|(f, internal, _)| match i {
                0 => f.kind == Kind::Depth && internal != 0x8d48,
                _ => f.stencil,
            });
            if !good || a.size().is_none_or(|s| s.0 == 0 || s.1 == 0) {
                return 0x8cd6;
            }
            some = true;
        }
        // one that is both must be put where both go
        for (a, both) in parts.iter().zip([false, false, true]) {
            if a.about()
                .is_some_and(|(f, i, _)| (i == 0x84f9 || f.stencil && i != 0x8d48) != both)
            {
                return 0x8cd6;
            }
        }
        if parts.iter().filter(|p| !none(p)).count() > 1 {
            return 0x8cdd;
        }
        if !some {
            return 0x8cd7;
        }
        if self.size().is_none() {
            return 0x8cd9;
        }
        if !old && !none(&self.depth) && !none(&self.stencil) && !self.depth.same(&self.stencil) {
            return 0x8cdd;
        }
        let all = || self.colors.iter().chain(deep).filter(|a| !none(a));
        let first = all().next().map_or(0, Attached::samples);
        if all().any(|a| a.samples() != first) {
            return 0x8d56;
        }
        // no picture twice
        for (i, a) in self.colors.iter().enumerate() {
            if self.colors[..i].iter().any(|b| a.same(b)) {
                return 0x8cdd;
            }
        }
        0x8cd5
    }
}

impl Gl {
    /// Can pictures with numbers beyond 1 be drawn on?
    fn color_floats(&self) -> bool {
        let has = |n: &str| self.extensions.iter().any(|e| e == n);
        match self.version {
            1 => {
                has("WEBGL_color_buffer_float")
                    || has("OES_texture_float")
                    || has("OES_texture_half_float")
            }
            _ => has("EXT_color_buffer_float"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct T(Gl);

    impl T {
        fn go(&mut self, name: &str, a: &[Arg]) -> Ret {
            let i = METHODS.iter().position(|m| *m == name).expect(name);
            self.0.call(i, a)
        }
        fn make(&mut self, name: &str, a: &[Arg]) -> Arg {
            match self.go(name, a) {
                Ret::Object(o) => Arg::Object(o),
                _ => panic!("{name} gave no object"),
            }
        }
        fn error(&mut self) -> u32 {
            match self.go("getError", &[]) {
                Ret::Num(v) => v as u32,
                _ => panic!(),
            }
        }
        fn program(&mut self, vs: &str, fs: &str) -> Arg {
            let p = self.make("createProgram", &[]);
            for (kind, src) in [(0x8b31, vs), (0x8b30, fs)] {
                let s = self.make("createShader", &[n(kind)]);
                self.go("shaderSource", &[s.clone(), Arg::Str(src.into())]);
                self.go("compileShader", std::slice::from_ref(&s));
                self.go("attachShader", &[p.clone(), s]);
            }
            self.go("linkProgram", std::slice::from_ref(&p));
            let Arg::Object(Object::Program(o)) = &p else {
                panic!()
            };
            assert_eq!(o.data.borrow().log, "");
            self.go("useProgram", std::slice::from_ref(&p));
            p
        }
        fn points(&mut self, size: u32, v: &[f32]) {
            let b = self.make("createBuffer", &[]);
            self.go("bindBuffer", &[n(0x8892), b]);
            self.go("bufferData", &[n(0x8892), floats(v), n(0x88e4)]);
            self.go("enableVertexAttribArray", &[n(0)]);
            let a = [n(0), n(size), n(0x1406), n(0), n(0), n(0)];
            self.go("vertexAttribPointer", &a);
        }
        fn at(&self, x: usize, y: usize) -> [u8; 4] {
            let (w, _, p) = self.0.picture();
            p[y * w as usize + x]
        }
    }

    fn gl(version: u32, w: u32, h: u32, alpha: bool, preserve: bool) -> Gl {
        let budget = Budget {
            used: Rc::default(),
            max: 64 << 20,
        };
        let wants = Wants {
            alpha,
            depth: true,
            stencil: true,
            preserve,
        };
        Gl::new(version, w, h, wants, budget).expect("room")
    }

    fn n(v: u32) -> Arg {
        Arg::Num(v as f64)
    }

    fn floats(v: &[f32]) -> Arg {
        Arg::Bytes(v.iter().flat_map(|v| v.to_le_bytes()).collect(), 4)
    }

    const VS: &str = "attribute vec4 p; void main() { gl_Position = p; }";
    const FS: &str = "precision mediump float; uniform vec4 c; void main() { gl_FragColor = c; }";
    /// The lower left half of the picture, `z` near or far.
    const HALF: [f32; 6] = [-1.0, -1.0, 1.0, -1.0, -1.0, 1.0];

    fn color(t: &mut T, p: &Arg, c: [f64; 4]) {
        let l = t.make("getUniformLocation", &[p.clone(), Arg::Str("c".into())]);
        let a = c.map(Arg::Num);
        let [r, g, b, a] = a;
        t.go("uniform4f", &[l, r, g, b, a]);
    }

    #[test]
    fn triangles_cover_their_pixels() {
        let mut t = T(gl(1, 200, 100, true, false));
        let p = t.program(VS, FS);
        t.points(2, &HALF);
        color(&mut t, &p, [1.0, 0.0, 0.5, 1.0]);
        t.go("drawArrays", &[n(4), n(0), n(3)]);
        assert_eq!(t.error(), 0);
        assert_eq!(t.at(0, 0), [255, 0, 128, 255]);
        assert_eq!(t.at(97, 50), [255, 0, 128, 255]);
        assert_eq!(t.at(103, 50), [0; 4]);
        assert_eq!(t.at(199, 99), [0; 4]);
    }

    #[test]
    fn two_halves_meet_without_gap_or_overlap() {
        let mut t = T(gl(1, 63, 41, true, false));
        let p = t.program(VS, FS);
        let v = [
            -1.0, -1.0, 1.0, -1.0, -1.0, 1.0, -1.0, 1.0, 1.0, -1.0, 1.0, 1.0,
        ];
        t.points(2, &v);
        color(&mut t, &p, [0.2, 0.2, 0.2, 0.2]);
        t.go("enable", &[n(0xbe2)]);
        t.go("blendFunc", &[n(1), n(1)]);
        t.go("drawArrays", &[n(4), n(0), n(6)]);
        for y in 0..41 {
            for x in 0..63 {
                assert_eq!(t.at(x, y), [51; 4], "{x} {y}");
            }
        }
    }

    #[test]
    fn what_is_nearer_stays() {
        let mut t = T(gl(1, 20, 20, true, false));
        let p = t.program(VS, FS);
        let v = [
            -1.0, -1.0, -0.5, 3.0, -1.0, -0.5, -1.0, 3.0, -0.5, -1.0, -1.0, 0.5, 3.0, -1.0, 0.5,
            -1.0, 3.0, 0.5,
        ];
        t.points(3, &v);
        t.go("enable", &[n(0xb71)]);
        color(&mut t, &p, [0.0, 1.0, 0.0, 1.0]);
        t.go("drawArrays", &[n(4), n(0), n(3)]);
        color(&mut t, &p, [1.0, 0.0, 0.0, 1.0]);
        t.go("drawArrays", &[n(4), n(3), n(3)]);
        assert_eq!(t.at(10, 10), [0, 255, 0, 255]);
    }

    #[test]
    fn textures_show_and_can_be_drawn_on() {
        let mut t = T(gl(1, 16, 16, true, false));
        let fs = "precision mediump float; uniform sampler2D s;
            void main() { gl_FragColor = texture2D(s, gl_FragCoord.xy / 16.0); }";
        let tex = t.make("createTexture", &[]);
        t.go("bindTexture", &[n(0xde1), tex.clone()]);
        let px: Vec<u8> = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255], [9; 4]].concat();
        let size = [
            n(0xde1),
            n(0),
            n(0x1908),
            n(2),
            n(2),
            n(0),
            n(0x1908),
            n(0x1401),
        ];
        t.go("texImage2D", &[&size[..], &[Arg::Bytes(px, 1)]].concat());
        t.go("texParameteri", &[n(0xde1), n(0x2801), n(0x2600)]);
        t.go("texParameteri", &[n(0xde1), n(0x2800), n(0x2600)]);
        t.program(VS, fs);
        t.points(2, &[-1.0, -1.0, 3.0, -1.0, -1.0, 3.0]);
        t.go("drawArrays", &[n(4), n(0), n(3)]);
        assert_eq!(t.error(), 0);
        assert_eq!(t.at(1, 1), [255, 0, 0, 255]);
        assert_eq!(t.at(12, 1), [0, 255, 0, 255]);
        assert_eq!(t.at(1, 12), [0, 0, 255, 255]);
        assert_eq!(t.at(12, 12), [9; 4]);
        let f = t.make("createFramebuffer", &[]);
        t.go("bindFramebuffer", &[n(0x8d40), f]);
        let a = [n(0x8d40), n(0x8ce0), n(0xde1), tex, n(0)];
        t.go("framebufferTexture2D", &a);
        t.go("clearColor", &[Arg::Num(1.0), n(1), n(0), n(1)]);
        t.go("clear", &[n(0x4000)]);
        t.go("bindFramebuffer", &[n(0x8d40), Arg::Null]);
        t.go("drawArrays", &[n(4), n(0), n(3)]);
        assert_eq!(t.at(12, 12), [255, 255, 0, 255]);
    }

    #[test]
    fn indices_past_the_buffer_are_refused() {
        let mut t = T(gl(1, 8, 8, true, false));
        t.program(VS, FS);
        t.points(2, &HALF);
        t.go("drawArrays", &[n(4), n(1), n(3)]);
        assert_eq!(t.error(), OPERATION);
        let b = t.make("createBuffer", &[]);
        t.go("bindBuffer", &[n(0x8893), b]);
        t.go(
            "bufferData",
            &[n(0x8893), Arg::Bytes(vec![0, 1, 3], 1), n(0x88e4)],
        );
        t.go("drawElements", &[n(4), n(3), n(0x1401), n(0)]);
        assert_eq!(t.error(), OPERATION);
        t.go("drawElements", &[n(4), n(4), n(0x1401), n(0)]);
        assert_eq!(t.error(), OPERATION);
        assert_eq!(t.at(1, 1), [0; 4]);
    }

    #[test]
    fn a_drawing_out_of_sight_does_nothing() {
        let mut t = T(gl(1, 8, 8, true, false));
        t.program(VS, FS);
        t.points(2, &HALF.map(|v| v + 9.0));
        t.go("drawArrays", &[n(4), n(0), n(3)]);
        assert_eq!(t.error(), 0);
        assert!(!t.0.lost);
    }

    #[test]
    fn a_drawing_past_its_time_loses_the_context() {
        let mut t = T(gl(1, 64, 64, true, false));
        t.program(VS, FS);
        t.points(2, &HALF);
        t.0.deadline = Some(Instant::now());
        t.go("drawArrays", &[n(4), n(0), n(3)]);
        assert!(t.0.lost);
        assert_eq!(t.error(), 0x9242);
    }

    /// Random calls with plausible and with wild arguments: nothing panics.
    #[test]
    fn random_calls_do_no_harm() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut roll = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 20) as usize % n
        };
        const ENUMS: &[u32] = &[
            0xde1, 0x8513, 0x806f, 0x8c1a, 0x8515, 0x8517, 0x8892, 0x8893, 0x8a11, 0x8d40, 0x8ca8,
            0x8ca9, 0x8ce0, 0x8ce1, 0x8d00, 0x8d20, 0x821a, 0x1908, 0x1907, 0x1909, 0x190a, 0x1902,
            0x84f9, 0x8058, 0x881a, 0x8814, 0x8d7c, 0x8c43, 0x81a6, 0x88f0, 0x8d48, 0x1400, 0x1401,
            0x1402, 0x1403, 0x1404, 0x1405, 0x1406, 0x140b, 0x8363, 0x8033, 0x84fa, 0x8d99, 0xb44,
            0xb71, 0xb90, 0xbe2, 0xc11, 0x8037, 0x2600, 0x2601, 0x2703, 0x2800, 0x2801, 0x2802,
            0x4000, 0x4500, 0x812f, 0x8370, 0x1800, 0x1801, 0x1802, 0x8d61, 0x9240, 0x9241, 0xcf2,
            0xcf3, 0xcf4, 0xcf5, 0x806e, 0x806d, 0x813c, 0x813d, 0x813a, 0x884c, 0x84c0, 0x84c1,
        ];
        let start = Instant::now();
        let (mut drawn, mut lost) = (0, 0);
        for round in 0..3000 {
            let mut t = T(gl(1 + round % 2, 33, 17, true, round % 3 == 0));
            let fs = "precision mediump float; uniform sampler2D s; uniform samplerCube k;
                uniform vec4 c; void main() { gl_FragColor = c + texture2D(s, gl_FragCoord.xy / 9.0)
                + textureCube(k, gl_FragCoord.xyz); }";
            let p = t.program(VS, fs);
            t.points(2, &HALF);
            let mut objects = vec![p.clone()];
            for u in ["c", "s", "k"] {
                let a = [p.clone(), Arg::Str(u.into())];
                objects.push(t.make("getUniformLocation", &a));
            }
            // (one unit can't have both kinds of texture)
            t.go("useProgram", std::slice::from_ref(&p));
            t.go("uniform1i", &[objects[3].clone(), n(1)]);
            for _ in 0..150 {
                let i = roll(METHODS.len());
                let name = METHODS[i];
                // (what draws comes more often than its share)
                let name = match roll(8) {
                    0 => "drawArrays",
                    1 => "texImage2D",
                    2 => "framebufferTexture2D",
                    _ => name,
                };
                let mut args: Vec<Arg> = (0..roll(11))
                    .map(|_| match roll(12) {
                        0..=4 => n(ENUMS[roll(ENUMS.len())]),
                        5..=7 => n(roll(9) as u32),
                        8 => Arg::Bytes(vec![roll(256) as u8; roll(3000)], [1, 2, 4][roll(3)]),
                        9 => Arg::Num([-1.0, 4e9, f64::NAN, 1e300, -5e9, 300.0][roll(6)]),
                        10 => Arg::Image(3, 5, vec![7; 60], false),
                        _ => objects[roll(objects.len())].clone(),
                    })
                    .collect();
                if name.starts_with("create") {
                    args = vec![n(0x8b30)];
                }
                if name == "drawArrays" {
                    args = vec![n(roll(7) as u32), n(roll(2) as u32), n(roll(4) as u32)];
                }
                if name == "texImage2D" && roll(2) == 0 {
                    let f = ENUMS[17 + roll(6)];
                    let (w, h) = (n(roll(20) as u32), n(roll(20) as u32));
                    let data = Arg::Bytes(vec![roll(256) as u8; 4096], 1);
                    args = vec![n(ENUMS[roll(6)]), n(roll(3) as u32), n(f), w, h, n(0), n(f)];
                    args.extend([n(0x1401), data]);
                }
                if name == "framebufferTexture2D" && roll(2) == 0 {
                    let o = objects[roll(objects.len())].clone();
                    args = vec![n(0x8d40), n(ENUMS[12 + roll(5)]), n(0xde1), o, n(0)];
                }
                if name.starts_with("bind") && !args.is_empty() {
                    let last = args.len() - 1;
                    args[last] = objects[roll(objects.len())].clone();
                }
                t.0.deadline = Some(Instant::now() + std::time::Duration::from_millis(50));
                t.0.error = 0;
                if let Ret::Object(o) = t.go(name, &args) {
                    objects.push(Arg::Object(o));
                }
                drawn += (name == "drawArrays" && t.0.error == 0 && !t.0.lost) as u32;
            }
            lost += t.0.lost as u32;
            if start.elapsed().as_secs() > 20 {
                break;
            }
        }
        assert!(drawn > 1000 && lost < 100, "{drawn} drawn, {lost} lost");
    }
}
