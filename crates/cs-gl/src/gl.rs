//! The state of a WebGL context and its methods.
//!
//! [`Gl::call`] runs a method by its place in [`METHODS`], with arguments
//! that the engine has already turned into [`Arg`]s. Objects are counted
//! references, so what is bound or attached outlives its wrapper.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use crate::exec::Stop;
use crate::glsl::compile::{compile, Shader, Stage};
use crate::glsl::types::{Base, Ty};
use crate::link::{link, Program, MAX_ATTRIBS};
use crate::raster::*;
use crate::texture::*;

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
}

#[derive(Default)]
pub struct ProgramObj {
    shaders: Vec<Ref<ShaderObj>>,
    wanted: HashMap<String, u32>,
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
    stencil: Vec<u8>,
    size: (u32, u32),
    internal: u32,
    bound: bool,
}

impl Renderbuffer {
    fn bits(&self, k: usize) -> u32 {
        match self.internal {
            0x8056 => 4,
            0x8057 if k == 3 => 1,
            0x8057 => 5,
            0x8d62 if k == 1 => 6,
            0x8d62 => 5,
            _ => match self.level.as_ref().map(|l| l.format.kind) {
                Some(Kind::U8) => 8,
                _ => 32,
            },
        }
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
    Feedback(Ref<()>),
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
            Object::Sync(o) | Object::Feedback(o) => &o.deleted,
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
    /// Bytes for the buffer of argument `0`.
    Into(usize, usize, Vec<u8>),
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
    pub preserve: bool,
    pub lost: bool,
    /// The last call found no room. Unless `last` is set it did nothing,
    /// so that the engine can free some and try again.
    pub full: bool,
    pub last: bool,
    budget: Budget,
    room: Room,
    alpha: bool,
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
    store: HashMap<u32, i32>,
    screen_draw: bool,
    query: Option<Ref<Query>>,
    feedback: Option<Ref<()>>,
    /// Extensions a script asked for.
    pub extensions: Vec<String>,
}

fn new<T>(v: T) -> Ref<T> {
    Rc::new(Thing {
        tag: Cell::new(None),
        deleted: Cell::new(false),
        data: RefCell::new(v),
        room: RefCell::default(),
    })
}

fn blank(w: u32, h: u32) -> Screen {
    let n = w as usize * h as usize;
    let f = format(0x8058, 0x1401).expect("there is");
    Screen {
        color: Level::new(w, h, 1, f, 0x8058),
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
    pub fn new(
        version: u32,
        w: u32,
        h: u32,
        alpha: bool,
        preserve: bool,
        budget: Budget,
    ) -> Option<Gl> {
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
            preserve,
            lost: false,
            full: false,
            last: true,
            budget,
            room: Room::default(),
            alpha,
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
            enabled: Vec::new(),
            viewport: [0, 0, w as i32, h as i32],
            scissor: [0, 0, w as i32, h as i32],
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
            store: HashMap::new(),
            screen_draw: true,
            query: None,
            feedback: None,
            extensions: Vec::new(),
        };
        g.resize(w, h).then_some(g)
    }

    /// The canvas got another size; `false`: there is no room for it.
    pub fn resize(&mut self, w: u32, h: u32) -> bool {
        let (w, h) = (w.min(MAX_SIDE), h.min(MAX_SIDE));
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
        if !self.alpha {
            if let Store::U8(v) = &mut self.screen.color.store {
                v.fill([0, 0, 0, 255]);
            }
        }
        self.dirty = true;
        self.shown = false;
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
        if self.lost && !matches!(m, M::getError | M::getParameter) {
            return match m {
                M::checkFramebufferStatus => Ret::Num(0x8cdd as f64),
                _ => Ret::Null,
            };
        }
        let a = Args(args);
        match self.known(m, &a) {
            true => self.run(m, &a),
            false => self.fail(ENUM),
        }
    }

    /// Are the names among the arguments ones the method takes?
    fn known(&self, m: M, a: &Args) -> bool {
        use M::*;
        let new = self.version == 2;
        let equation = |v| matches!(v, 0x8006..=0x8008 | 0x800a | 0x800b);
        let factor = |v| matches!(v, 0 | 1 | 0x300..=0x308 | 0x8001..=0x8004);
        let compare = |v| matches!(v, 0x200..=0x207);
        let face = |v| matches!(v, 0x404 | 0x405 | 0x408);
        let op = |v| matches!(v, 0 | 0x1e00..=0x1e03 | 0x150a | 0x8507 | 0x8508);
        let buffer = |v| match v {
            0x8892 | 0x8893 => true,
            0x8a11 | 0x8f36 | 0x8f37 | 0x88eb | 0x88ec | 0x8c8e => new,
            _ => false,
        };
        let texture = |v| matches!(v, 0xde1 | 0x8513) || new && matches!(v, 0x806f | 0x8c1a);
        match m {
            enable | disable | isEnabled => match a.u(0) {
                0xb44 | 0xb71 | 0xb90 | 0xbd0 | 0xbe2 | 0xc11 | 0x8037 | 0x809e | 0x80a0 => true,
                0x8c89 => new,
                _ => false,
            },
            blendEquation => equation(a.u(0)),
            blendEquationSeparate => equation(a.u(0)) && equation(a.u(1)),
            blendFunc => factor(a.u(0)) && factor(a.u(1)),
            blendFuncSeparate => (0..4).all(|i| factor(a.u(i))),
            depthFunc | stencilFunc => compare(a.u(0)),
            stencilFuncSeparate => face(a.u(0)) && compare(a.u(1)),
            stencilOp => (0..3).all(|i| op(a.u(i))),
            stencilOpSeparate => face(a.u(0)) && (1..4).all(|i| op(a.u(i))),
            stencilMaskSeparate | cullFace => face(a.u(0)),
            frontFace => matches!(a.u(0), 0x900 | 0x901),
            bufferData => {
                let usage = a.u(2);
                let old = matches!(usage, 0x88e0 | 0x88e4 | 0x88e8);
                buffer(a.u(0)) && (old || new && matches!(usage, 0x88e0..=0x88ea))
            }
            bufferSubData | getBufferParameter => buffer(a.u(0)),
            bindTexture | generateMipmap | getTexParameter => texture(a.u(0)),
            texParameteri | texParameterf => texture(a.u(0)) && value_known(a.u(1), a.u(2)),
            samplerParameteri | samplerParameterf => value_known(a.u(1), a.u(2)),
            _ => true,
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
                })));
            }
            attachShader | detachShader => {
                let (Some(p), Some(s)) = (object!(a, 0, Program), object!(a, 1, Shader)) else {
                    return self.fail(VALUE);
                };
                let mut p = p.data.borrow_mut();
                p.shaders.retain(|o| !Rc::ptr_eq(o, &s));
                if m == attachShader {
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
                    if a.u(1) as usize >= MAX_ATTRIBS {
                        return self.fail(VALUE);
                    }
                    let mut p = p.data.borrow_mut();
                    p.wanted.insert(a.s(2).into(), a.u(1));
                }
            }
            linkProgram => {
                if let Some(p) = object!(a, 0, Program) {
                    p.data.borrow_mut().link();
                }
            }
            useProgram => {
                let p = object!(a, 0, Program);
                if p.as_ref().is_some_and(|p| p.data.borrow().linked.is_none()) {
                    return self.fail(OPERATION);
                }
                self.program = p;
            }
            validateProgram
            | hint
            | finish
            | flush
            | lineWidth
            | sampleCoverage
            | invalidateFramebuffer
            | invalidateSubFramebuffer => {}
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
                    0x8a36 => Ret::Num(l.map_or(0, |l| l.blocks.len()) as f64),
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
                let all = p.linked.iter().flat_map(|l| &l.attribs);
                let mut found = all.filter(|v| v.name == a.s(1) && m == getAttribLocation);
                return Ret::Num(found.next().map_or(-1.0, |v| v.location as f64));
            }
            getUniformLocation => {
                let Some(o) = object!(a, 0, Program) else {
                    return Ret::Null;
                };
                let p = o.data.borrow();
                let name = a.s(1);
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
                return self.uniform(a, v, 'f', None);
            }
            uniform1i | uniform2i | uniform3i | uniform4i | uniform1ui | uniform2ui
            | uniform3ui | uniform4ui => {
                let v = (1..a.0.len()).map(|i| a.u(i)).collect();
                return self.uniform(a, v, 'i', None);
            }
            uniform1fv | uniform2fv | uniform3fv | uniform4fv => {
                return self.uniform(a, a.list(1, true), 'f', None);
            }
            uniform1iv | uniform2iv | uniform3iv | uniform4iv | uniform1uiv | uniform2uiv
            | uniform3uiv | uniform4uiv => {
                return self.uniform(a, a.list(1, false), 'i', None);
            }
            uniformMatrix2fv | uniformMatrix3fv | uniformMatrix4fv | uniformMatrix2x3fv
            | uniformMatrix2x4fv | uniformMatrix3x2fv | uniformMatrix3x4fv | uniformMatrix4x2fv
            | uniformMatrix4x3fv => {
                return self.uniform(a, a.list(2, true), 'f', Some(a.b(1)));
            }
            bindBuffer => {
                let b = object!(a, 1, Buffer);
                let new = self.version == 2;
                match a.u(0) {
                    0x8892 | 0x8893 => {}
                    0x8a11 | 0x8f36 | 0x8f37 | 0x88eb | 0x88ec | 0x8c8e if new => {}
                    _ => return self.fail(ENUM),
                }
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
                if !matches!(a.u(0), 0x8a11 | 0x8c8e) {
                    return self.fail(ENUM);
                }
                if let Some(b) = &b {
                    b.data.borrow_mut().bound = true;
                    self.buffers.insert(a.u(0), b.clone());
                }
                if a.u(0) == 0x8a11 {
                    let (at, n) = match m {
                        bindBufferRange => (a.u(3) as usize, a.u(4) as usize),
                        _ => (0, usize::MAX),
                    };
                    self.ranges[i] = b.map(|b| (b, at, n));
                }
            }
            bufferData => {
                let Some(b) = self.buffer(a.u(0)) else {
                    return self.fail(OPERATION);
                };
                let size = match a.0.get(1) {
                    Some(Arg::Bytes(v, _)) => v.len(),
                    _ => a.f(1).clamp(0.0, 1e12) as usize,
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
                let from = (a.u(3) as usize * each).min(v.len());
                let n = match a.u(4) as usize {
                    0 => v.len() - from,
                    n => (n * each).min(v.len() - from),
                };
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
                let (from, to, n) = (a.u(2) as usize, a.u(3) as usize, a.u(4) as usize);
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
            bindSampler => match self.samplers.get_mut(a.u(0) as usize) {
                Some(s) => *s = object!(a, 1, Sampler),
                None => return self.fail(VALUE),
            },
            bindFramebuffer => {
                let f = object!(a, 1, Framebuffer);
                match a.u(0) {
                    0x8d40 => {}
                    0x8ca8 | 0x8ca9 if self.version == 2 => {}
                    _ => return self.fail(ENUM),
                }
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
                if a.u(0) != 0x8d41 {
                    return self.fail(ENUM);
                }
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
            blendColor => self.blend.color = [0, 1, 2, 3].map(|i| a.f(i) as f32),
            blendEquation => self.blend.eq = [a.u(0); 2],
            blendEquationSeparate => self.blend.eq = [a.u(0), a.u(1)],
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
                let known = matches!(ty, 0x1400..=0x1406 | 0x140b | 0x8368 | 0x8d9f);
                if !(1..=4).contains(&size) || !(0..=255).contains(&stride) || offset < 0 {
                    return self.fail(VALUE);
                }
                if !known {
                    return self.fail(ENUM);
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
                let Some(f) = format(a.u(2), 0x1401) else {
                    return self.fail(ENUM);
                };
                let whole = w as u64 * h as u64 * d as u64 * f.bytes() as u64 * 6;
                if w.max(h).max(d) > MAX_SIDE || w.min(h).min(d) == 0 || a.u(1) > 13 {
                    return self.fail(VALUE);
                }
                let one = t.data.borrow().target != 0x8513;
                if !self.room(&t, if one { whole / 6 } else { whole } as usize * 4 / 3) {
                    return Ret::Undefined;
                }
                let mut t = t.data.borrow_mut();
                let deep = t.target == 0x806f;
                let faces = if t.target == 0x8513 { 6 } else { 1 };
                for face in &mut t.faces[..faces] {
                    let level = |l: u32| {
                        let d = if deep { (d >> l).max(1) } else { d };
                        Some(Level::new((w >> l).max(1), (h >> l).max(1), d, f, a.u(2)))
                    };
                    *face = (0..a.u(1)).map(level).collect();
                }
                t.fixed = true;
            }
            renderbufferStorage | renderbufferStorageMultisample => {
                let k = if m == renderbufferStorage { 1 } else { 2 };
                let Some(r) = self.renderbuffer.clone() else {
                    return self.fail(OPERATION);
                };
                let (w, h) = (a.u(k + 1), a.u(k + 2));
                if w.max(h) > MAX_SIDE {
                    return self.fail(VALUE);
                }
                let each = format(a.u(k), 0x1401).map_or(1, |f| f.bytes() + f.stencil as usize);
                if !self.room(&r, w as usize * h as usize * each) {
                    return Ret::Undefined;
                }
                let mut r = r.data.borrow_mut();
                r.stencil = Vec::new();
                r.level = None;
                (r.size, r.internal) = ((w, h), a.u(k));
                if matches!(a.u(k), 0x8d48) {
                    r.stencil = vec![0; w as usize * h as usize];
                    return Ret::Undefined;
                }
                let Some(f) = format(a.u(k), 0x1401) else {
                    return self.fail(ENUM);
                };
                if f.stencil {
                    r.stencil = vec![0; w as usize * h as usize];
                }
                r.level = Some(Level::new(w, h, 1, f, a.u(k)));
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
                let what = match m {
                    framebufferRenderbuffer => {
                        object!(a, 3, Renderbuffer).map_or(Attached::None, Attached::Buffer)
                    }
                    framebufferTexture2D => object!(a, 3, Texture).map_or(Attached::None, |t| {
                        let face = a.u(2).wrapping_sub(0x8515);
                        let face = if face < 6 { face as usize } else { 0 };
                        Attached::Tex(t, face, a.u(4) as usize, 0)
                    }),
                    _ => object!(a, 2, Texture).map_or(Attached::None, |t| {
                        Attached::Tex(t, 0, a.u(3) as usize, a.u(4) as usize)
                    }),
                };
                let mut f = f.data.borrow_mut();
                match a.u(1) {
                    0x8d00 => f.depth = what,
                    0x8d20 => f.stencil = what,
                    0x821a => (f.depth, f.stencil) = (what.clone(), what),
                    c @ 0x8ce0..=0x8ce3 => f.colors[(c - 0x8ce0) as usize] = what,
                    _ => return self.fail(ENUM),
                }
            }
            checkFramebufferStatus => {
                let f = if a.u(0) == 0x8ca8 {
                    &self.read_from
                } else {
                    &self.draw_to
                };
                let ok = f.as_ref().is_none_or(|f| f.data.borrow().size().is_some());
                return Ret::Num(if ok { 0x8cd5 } else { 0x8cd6 } as f64);
            }
            drawBuffers => match &self.draw_to {
                Some(f) => f.data.borrow_mut().draw = Some(a.enums(0)),
                None => self.screen_draw = a.enums(0).first() != Some(&0),
            },
            readBuffer => {
                if let Some(f) = &self.read_from {
                    f.data.borrow_mut().read = a.u(0);
                }
            }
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
                return self.draw(a.u(0), 0, a.i(1), Some((a.u(2), a.u(3) as usize)), n);
            }
            drawRangeElements => {
                return self.draw(a.u(0), 0, a.i(3), Some((a.u(4), a.u(5) as usize)), 1);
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
                if self.query.as_ref().is_some_and(|x| Rc::ptr_eq(x, q)) {
                    self.query = None;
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
            for a in f.colors.iter_mut().chain([&mut f.depth, &mut f.stencil]) {
                if which(a) {
                    *a = Attached::None;
                }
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
                    _ => true,
                };
                return Ret::Bool(o.kind() == kind && used && !o.deleted().get());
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
                    0x88fd => Ret::Bool(p.int),
                    0x88fe => num(p.divisor),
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
                return num(v
                    .attribs
                    .get(a.u(0) as usize)
                    .map_or(0, |p| p.offset as u32));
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
                let has = r.level.as_ref().map(|l| l.format);
                let color = |k: usize| match has {
                    Some(f) if f.kind != Kind::Depth && f.has[k] => r.bits(k),
                    _ => 0,
                };
                return num(match a.u(1) {
                    0x8d42 => r.size.0,
                    0x8d43 => r.size.1,
                    0x8d44 => r.internal,
                    0x8cab => 0,
                    c @ 0x8d50..=0x8d53 => color((c - 0x8d50) as usize),
                    0x8d54 if has.is_some_and(|f| f.kind == Kind::Depth) => match r.internal {
                        0x81a5 => 16,
                        0x8cac | 0x8cad => 32,
                        _ => 24,
                    },
                    0x8d55 if !r.stencil.is_empty() => 8,
                    0x8d54 | 0x8d55 => 0,
                    _ => {
                        drop(r);
                        self.fail(ENUM);
                        return Ret::Null;
                    }
                });
            }
            getFramebufferAttachmentParameter => return self.attachment(a),
            getShaderPrecisionFormat => {
                return match a.u(1) {
                    0x8df0..=0x8df2 => Ret::Nums('a', vec![127.0, 127.0, 23.0]),
                    0x8df3..=0x8df5 => Ret::Nums('a', vec![31.0, 30.0, 0.0]),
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
            beginQuery | endQuery => {
                let slot = match a.u(0) {
                    0x8c2f | 0x8d6a => &mut self.query,
                    // primitives written: always none
                    0x8c88 => return Ret::Undefined,
                    _ => return self.fail(ENUM),
                };
                if m == endQuery {
                    if slot.take().is_none() {
                        return self.fail(OPERATION);
                    }
                    return Ret::Undefined;
                }
                let q = object!(a, 1, Query);
                let (Some(q), None) = (q, &slot) else {
                    return self.fail(OPERATION);
                };
                *q.data.borrow_mut() = Query {
                    target: a.u(0),
                    count: 0,
                };
                self.query = Some(q);
            }
            getQuery => {
                let q = self.query.clone();
                return q.map_or(Ret::Null, |q| Ret::Object(Object::Query(q)));
            }
            getQueryParameter => {
                let Some(q) = object!(a, 0, Query) else {
                    return Ret::Null;
                };
                return match a.u(1) {
                    0x8867 => Ret::Bool(true),
                    0x8866 => num((q.data.borrow().count > 0) as u32),
                    _ => {
                        self.fail(ENUM);
                        Ret::Null
                    }
                };
            }
            // drawing is over when the call returns
            fenceSync => return Ret::Object(Object::Sync(new(()))),
            clientWaitSync => return num(0x911a),
            waitSync => {}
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
                let Some(Arg::Bytes(v, each)) = a.0.get(2) else {
                    return self.fail(VALUE);
                };
                let from = a.u(3) as usize * each;
                let n = match a.u(4) as usize {
                    0 => v.len().saturating_sub(from),
                    n => n * each,
                };
                let at = a.u(1) as usize;
                let part = b.data.borrow().data.get(at..at + n).map(<[u8]>::to_vec);
                return match part {
                    Some(p) if from + n <= v.len() => Ret::Into(2, a.u(3) as usize, p),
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
                let Some(r) = self.ranges.get(a.u(1) as usize) else {
                    self.fail(VALUE);
                    return Ret::Null;
                };
                return match (a.u(0), r) {
                    (0x8a28, Some(r)) => Ret::Object(Object::Buffer(r.0.clone())),
                    (0x8a29, Some(r)) => Ret::Num(r.1 as f64),
                    (0x8a2a, Some(r)) if r.2 != usize::MAX => Ret::Num(r.2 as f64),
                    (0x8a29 | 0x8a2a, _) => num(0),
                    _ => Ret::Null,
                };
            }
            getInternalformatParameter => return Ret::Nums('i', vec![4.0, 1.0]),
            createTransformFeedback => return Ret::Object(Object::Feedback(new(()))),
            bindTransformFeedback => self.feedback = object!(a, 1, Feedback),
            // not made yet: a page gets an error instead of a wrong picture
            beginTransformFeedback => return self.fail(OPERATION),
            getTransformFeedbackVarying => return Ret::Null,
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
            return match (self.version, name) {
                (1, _) => {
                    self.fail(OPERATION);
                    Ret::Null
                }
                (_, 0x8cd0) => num(0x8218),
                (_, 0x8210) => num(0x2601),
                (_, 0x8211) => num(0x8c17),
                (_, 0x8216) => num(24),
                _ => num(8),
            };
        };
        let f = f.data.borrow();
        let at = match a.u(1) {
            0x8d00 | 0x821a => &f.depth,
            0x8d20 => &f.stencil,
            c @ 0x8ce0..=0x8ce3 => &f.colors[(c - 0x8ce0) as usize],
            _ => {
                self.fail(ENUM);
                return Ret::Null;
            }
        };
        let format = |l: Option<&Level>| match (name, l.map(|l| l.format)) {
            (0x8210, Some(f)) if f.srgb => 0x8c40,
            (0x8210, _) => 0x2601,
            (0x8211, Some(f)) => match f.kind {
                Kind::U8 | Kind::Depth => 0x8c17,
                Kind::F32 => 0x1406,
                Kind::I32 => 0x1404,
                Kind::U32 => 0x1405,
            },
            (0x8212..=0x8215, Some(f)) if f.has[(name - 0x8212) as usize] => match f.kind {
                Kind::U8 => 8,
                Kind::Depth => 0,
                _ => 32,
            },
            (0x8216, Some(f)) if f.kind == Kind::Depth => 24,
            (0x8217, Some(f)) if f.stencil => 8,
            _ => 0,
        };
        match (at, name) {
            (Attached::None, 0x8cd0) => num(0),
            (Attached::None, _) => {
                self.fail(if self.version == 1 { ENUM } else { OPERATION });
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
            (Attached::Tex(_, _, _, z), 0x8cd4) => num(*z as u32),
            (Attached::Tex(t, f, l, _), 0x8210..=0x8217) => {
                num(format(t.data.borrow().level(*f, *l)))
            }
            (Attached::Buffer(r), 0x8210..=0x8217) => num(format(r.data.borrow().level.as_ref())),
            _ => {
                self.fail(ENUM);
                Ret::Null
            }
        }
    }

    /// Set a uniform; `flip`: a matrix, whose rows may come first.
    fn uniform(&mut self, a: &Args, v: Vec<u32>, kind: char, flip: Option<bool>) -> Ret {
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
        let (base, c, r) = match u.ty {
            Ty::Num(b, c, r) => (b, c as usize, r as usize),
            _ => (Base::Int, 1, 1),
        };
        if (base == Base::Float) != (kind == 'f') && base != Base::Bool
            || flip.is_some() != (c > 1)
            || v.is_empty()
        {
            return self.fail(OPERATION);
        }
        if v.len() % n != 0 {
            return self.fail(VALUE);
        }
        let room = (u.count.max(1) - k) as usize * n;
        for (j, v) in v.iter().take(room).enumerate() {
            let mut at = j;
            if flip == Some(true) {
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

    fn option(&self, name: u32, default: i32) -> i32 {
        self.store.get(&name).copied().unwrap_or(default)
    }

    fn upload(&mut self, m: M, a: &Args) -> Ret {
        let Some(o) = self.texture(a.u(0)) else {
            return self.fail(OPERATION);
        };
        let face = a.u(0).wrapping_sub(0x8515) as usize;
        let face = if face < 6 { face } else { 0 };
        let level = a.u(1) as usize;
        if level > 12 {
            return self.fail(VALUE);
        }
        let sub = matches!(m, M::texSubImage2D | M::texSubImage3D);
        let deep = matches!(m, M::texImage3D | M::texSubImage3D);
        // the picture is last, its size may be left out
        let image = a.0.iter().position(|v| matches!(v, Arg::Image(..)));
        let short = image == Some(5) && !sub || image == Some(6) && sub && !deep;
        let mut k = 2;
        let mut internal = 0;
        if !sub {
            internal = a.u(2);
            k = 3;
        }
        let mut at = [0; 3];
        if sub {
            for v in at.iter_mut().take(if deep { 3 } else { 2 }) {
                *v = a.u(k);
                k += 1;
            }
        }
        let (mut w, mut h, mut d) = (0, 0, 1);
        if !short {
            (w, h) = (a.u(k), a.u(k + 1));
            k += 2;
            if deep {
                d = a.u(k);
                k += 1;
            }
            // (the border)
            k += !sub as usize;
        } else if let Some(Arg::Image(iw, ih, ..)) = image.map(|i| &a.0[i]) {
            (w, h) = (*iw, *ih);
        }
        let (fmt, ty) = (a.u(k), a.u(k + 1));
        if w.max(h).max(d) > MAX_SIDE {
            return self.fail(VALUE);
        }
        let mut t = o.data.borrow_mut();
        if !sub {
            let Some(f) = format(internal, ty) else {
                return self.fail(VALUE);
            };
            if pixel_size(fmt, ty).is_none() {
                return self.fail(ENUM);
            }
            if t.fixed {
                return self.fail(OPERATION);
            }
            let old = t.level(face, level).map_or(0, Level::bytes);
            let need = w as usize * h as usize * d as usize * f.bytes();
            if !self.room(&o, t.bytes() - old + need) {
                return Ret::Undefined;
            }
            while t.faces[face].len() <= level {
                t.faces[face].push(None);
            }
            t.faces[face][level] = Some(Level::new(w, h, d, f, internal));
        }
        let Some(Some(l)) = t.faces[face].get_mut(level) else {
            return self.fail(OPERATION);
        };
        let end = [
            at[0] as u64 + w as u64,
            at[1] as u64 + h as u64,
            at[2] as u64 + d as u64,
        ];
        if end[0] > l.w as u64 || end[1] > l.h as u64 || end[2] > l.d as u64 {
            return self.fail(VALUE);
        }
        let raw = matches!(image.map(|i| &a.0[i]), Some(Arg::Image(.., true)));
        let flip = !raw && self.option(0x9240, 0) != 0;
        let multiply = !raw && self.option(0x9241, 0) != 0;
        let mut row = self.option(0x0cf2, 0).max(0) as usize;
        let align = self.option(0x0cf5, 4).clamp(1, 8) as usize;
        let (data, size, stride, from, fmt, ty, skip);
        // a picture's height: it is turned as a whole, data piece by piece
        let mut whole = None;
        let held;
        match (image.map(|i| &a.0[i]), a.0.get(k + 2)) {
            (Some(Arg::Image(iw, ih, px, _)), _) => {
                // (rows of a picture are as long as it is)
                skip = [0x0cf4, 0x0cf3, 0x806d].map(|s| self.option(s, 0).max(0) as usize);
                if skip[0] + w as usize > *iw as usize {
                    return self.fail(OPERATION);
                }
                held = match multiply {
                    true => px
                        .chunks_exact(4)
                        .flat_map(|p| {
                            let m = |c: u8| ((c as u32 * p[3] as u32 + 127) / 255) as u8;
                            [m(p[0]), m(p[1]), m(p[2]), p[3]]
                        })
                        .collect(),
                    false => px.clone(),
                };
                (data, size, stride) = (&held[..], 4, *iw as usize * 4);
                (from, fmt, ty) = (0, 0x1908, 0x1401);
                whole = Some(*ih as usize);
            }
            (_, Some(Arg::Bytes(b, each))) => {
                (fmt, ty) = (a.u(k), a.u(k + 1));
                skip = [0x0cf4, 0x0cf3, 0x806d].map(|s| self.option(s, 0).max(0) as usize);
                let Some((n, _)) = pixel_size(fmt, ty) else {
                    return self.fail(ENUM);
                };
                if row == 0 {
                    row = w as usize;
                }
                size = n;
                stride = (row * n).next_multiple_of(align);
                from = a.u(k + 3) as usize * each;
                data = b;
            }
            _ => return Ret::Undefined,
        }
        let tall = match self.option(0x806e, 0) {
            0 => h as usize,
            n => n.max(0) as usize,
        };
        let n = w as usize;
        for z in 0..d as usize {
            for y in 0..h as usize {
                let line = match whole {
                    None if flip => h as usize - 1 - y,
                    _ => y,
                };
                let mut rows = (z + skip[2]).saturating_mul(tall) + line + skip[1];
                if let Some(all) = whole.filter(|_| flip) {
                    rows = all.checked_sub(rows + 1).unwrap_or(usize::MAX);
                }
                let start = rows.saturating_mul(stride).saturating_add(from) + skip[0] * size;
                let Some(src) = data.get(start..start.saturating_add(n * size)) else {
                    return self.fail(OPERATION);
                };
                let to = ((at[2] as usize + z) * l.h as usize + at[1] as usize + y) * l.w as usize
                    + at[0] as usize;
                unpack(&mut l.store, to, n, src, fmt, ty);
                if !l.format.has[3] || !l.format.has[1] || l.format.gray {
                    lack(&mut l.store, to, n, &l.format);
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
            if self.shown && !self.preserve && !read {
                self.fresh();
            }
            self.shown = false;
            self.dirty |= !read;
            let s = &mut self.screen;
            let (w, h) = (s.color.w, s.color.h);
            let mut has = s.color.format.has;
            has[3] = self.alpha;
            // (left alone when it isn't drawn on)
            let color = (read || self.screen_draw).then(|| {
                let store = std::mem::replace(&mut s.color.store, Store::U8(Vec::new()));
                (store, has, s.color.format, 0)
            });
            return Some(Taken {
                w,
                h,
                colors: vec![color],
                depth: Some((Store::Depth(std::mem::take(&mut s.depth)), 0)),
                stencil: Some(std::mem::take(&mut s.stencil)),
            });
        };
        let mut f = f.data.borrow_mut();
        let f = &mut *f;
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
        let stencil = match &f.stencil {
            Attached::Buffer(r) => Some(std::mem::take(&mut r.data.borrow_mut().stencil)),
            _ => None,
        };
        Some(Taken {
            w,
            h,
            colors,
            depth,
            stencil: stencil.filter(|s| !s.is_empty()),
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
            s.stencil = t.stencil.unwrap_or_default();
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
        if let (Some(s), Attached::Buffer(r)) = (t.stencil, &f.stencil) {
            r.data.borrow_mut().stencil = s;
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
        let Some(mut t) = self.take(false) else {
            return self.fail(FRAMEBUFFER);
        };
        let c = self.clip(t.w, t.h);
        let v = a.list(2, m == M::clearBufferfv);
        match (a.u(0), m) {
            (0x1800, _) => {
                if let Some(Some(p)) = t.colors.get_mut(a.u(1) as usize) {
                    let v = std::array::from_fn(|i| v.get(i).copied().unwrap_or(0));
                    wipe(p, t.w, c, v, self.mask);
                }
            }
            (0x84f9, _) => {
                if self.depth.1 {
                    wipe_depth(&mut t, c, a.f(2) as f32);
                }
                wipe_stencil(&mut t, c, a.i(3) as u8, self.stencil[0].write as u8);
            }
            (0x1801, _) if self.depth.1 => {
                wipe_depth(&mut t, c, f32::from_bits(v.first().copied().unwrap_or(0)));
            }
            (0x1802, _) => {
                let v = v.first().copied().unwrap_or(0);
                wipe_stencil(&mut t, c, v as u8, self.stencil[0].write as u8);
            }
            _ => {}
        }
        self.give(t, false);
        Ret::Undefined
    }

    /// Pixels of what is read, `None` outside.
    fn pixels(&mut self, x: i32, y: i32, w: u32, h: u32) -> Option<(Level, Vec<bool>)> {
        let t = self.take(true)?;
        let out = t.colors.iter().flatten().next().map(|(s, _, f, from)| {
            let mut l = Level::new(w, h, 1, *f, 0);
            let mut inside = vec![false; w as usize * h as usize];
            for j in 0..h as i32 {
                for i in 0..w as i32 {
                    let (sx, sy) = (x.saturating_add(i), y.saturating_add(j));
                    if sx < 0 || sy < 0 || sx >= t.w as i32 || sy >= t.h as i32 {
                        continue;
                    }
                    let to = j as usize * w as usize + i as usize;
                    let at = from + sy as usize * t.w as usize + sx as usize;
                    if at < s.len() {
                        l.store.copy(to, s, at, 1);
                        inside[to] = true;
                    }
                }
            }
            (l, inside)
        });
        self.give(t, true);
        out
    }

    fn read_pixels(&mut self, a: &Args) -> Ret {
        let (x, y, w, h) = (a.i(0), a.i(1), a.u(2), a.u(3));
        let (fmt, ty) = (a.u(4), a.u(5));
        let Some((size, _)) = pixel_size(fmt, ty) else {
            return self.fail(ENUM);
        };
        if w.max(h) > MAX_SIDE {
            return self.fail(VALUE);
        }
        let Some((l, _)) = self.pixels(x, y, w, h) else {
            return self.fail(FRAMEBUFFER);
        };
        let n = size / if ty != 0x1401 { 4 } else { 1 };
        let mut out = Vec::with_capacity(l.store.len() * size);
        let align = self.option(0x0d05, 4).clamp(1, 8) as usize;
        for (i, _) in (0..l.store.len()).enumerate() {
            if i > 0 && i % w as usize == 0 {
                out.resize(out.len().next_multiple_of(align), 0);
            }
            match &l.store {
                Store::U8(v) if ty == 0x1401 => out.extend(&v[i][..n]),
                Store::F32(v) if ty == 0x1406 => {
                    v[i][..n].iter().for_each(|v| out.extend(v.to_le_bytes()));
                }
                Store::F32(v) if ty == 0x1401 => out.extend(v[i][..n].iter().map(|v| to_u8(*v))),
                Store::F32(v) if matches!(ty, 0x140b | 0x8d61) => {
                    let n = size / 2;
                    for v in &v[i][..n] {
                        out.extend(crate::exec::to_half(*v).to_le_bytes());
                    }
                }
                Store::U8(v) if ty == 0x1406 => {
                    let f = |v: &u8| (*v as f32 / 255.0).to_le_bytes();
                    v[i][..n].iter().for_each(|v| out.extend(f(v)));
                }
                Store::U32(v) if matches!(ty, 0x1404 | 0x1405) => {
                    v[i][..n].iter().for_each(|v| out.extend(v.to_le_bytes()));
                }
                _ => return self.fail(OPERATION),
            }
        }
        Ret::Into(6, a.u(7) as usize, out)
    }

    fn copy_texture(&mut self, m: M, a: &Args) -> Ret {
        let sub = m != M::copyTexImage2D;
        let (to, layer, from) = match m {
            M::copyTexSubImage3D => ([a.i(2), a.i(3)], a.u(4), 5),
            M::copyTexSubImage2D => ([a.i(2), a.i(3)], 0, 4),
            _ => ([0, 0], 0, 3),
        };
        let (x, y, w, h) = (a.i(from), a.i(from + 1), a.u(from + 2), a.u(from + 3));
        if w.max(h) > MAX_SIDE {
            return self.fail(VALUE);
        }
        let Some((mut l, inside)) = self.pixels(x, y, w, h) else {
            return self.fail(FRAMEBUFFER);
        };
        let Some(o) = self.texture(a.u(0)) else {
            return self.fail(OPERATION);
        };
        let mut t = o.data.borrow_mut();
        let face = a.u(0).wrapping_sub(0x8515) as usize;
        let face = &mut t.faces[if face < 6 { face } else { 0 }];
        let level = (a.u(1) as usize).min(12);
        if !sub {
            let old = face.get(level).and_then(Option::as_ref);
            let old = old.map_or(0, Level::bytes);
            let had = o.room.borrow().n;
            if !self.room(&o, had.saturating_sub(old) + l.bytes()) {
                return Ret::Undefined;
            }
            if let Some(f) = format(a.u(2), 0x1401) {
                (l.format.has, l.format.gray) = (f.has, f.gray);
                l.internal = a.u(2);
                let n = l.store.len();
                lack(&mut l.store, 0, n, &f);
            }
            while face.len() <= level {
                face.push(None);
            }
            face[level] = Some(l);
            return Ret::Undefined;
        }
        let Some(Some(d)) = face.get_mut(level) else {
            return self.fail(OPERATION);
        };
        if layer >= d.d {
            return self.fail(VALUE);
        }
        for j in 0..h as i32 {
            for i in 0..w as i32 {
                let (dx, dy) = (to[0].saturating_add(i), to[1].saturating_add(j));
                let k = j as usize * w as usize + i as usize;
                if dx >= 0 && dy >= 0 && dx < d.w as i32 && dy < d.h as i32 && inside[k] {
                    let row = layer as usize * d.h as usize + dy as usize;
                    let at = row * d.w as usize + dx as usize;
                    d.store.copy(at, &l.store, k, 1);
                    lack(&mut d.store, at, 1, &d.format);
                }
            }
        }
        Ret::Undefined
    }

    fn blit(&mut self, a: &Args) -> Ret {
        let s = [0, 1, 2, 3].map(|i| a.i(i).clamp(-8192, 8192));
        let d = [4, 5, 6, 7].map(|i| a.i(i).clamp(-8192, 8192));
        let (sw, sh) = ((s[2] - s[0]).unsigned_abs(), (s[3] - s[1]).unsigned_abs());
        if a.u(8) & 0x4000 == 0 || sw == 0 || sh == 0 {
            return Ret::Undefined;
        }
        if sw.max(sh) > MAX_SIDE {
            return self.fail(VALUE);
        }
        let (sx, sy) = (s[0].min(s[2]), s[1].min(s[3]));
        let Some((l, inside)) = self.pixels(sx, sy, sw, sh) else {
            return self.fail(FRAMEBUFFER);
        };
        let Some(mut t) = self.take(false) else {
            return self.fail(FRAMEBUFFER);
        };
        let c = self.clip(t.w, t.h);
        for (store, _, _, from) in t.colors.iter_mut().flatten() {
            for y in d[1].min(d[3]).max(c[1])..d[1].max(d[3]).min(c[3]) {
                for x in d[0].min(d[2]).max(c[0])..d[0].max(d[2]).min(c[2]) {
                    let at = |v: i32, d0: i32, d1: i32, s0: i32, s1: i32| {
                        let k = (v as f32 + 0.5 - d0 as f32) / (d1 - d0) as f32;
                        (s0 as f32 + k * (s1 - s0) as f32).floor() as i32
                    };
                    let u = at(x, d[0], d[2], s[0], s[2]) - sx;
                    let v = at(y, d[1], d[3], s[1], s[3]) - sy;
                    let k = v as usize * sw as usize + u as usize;
                    if u >= 0 && (u as u32) < sw && inside.get(k) == Some(&true) {
                        let to = *from + y as usize * t.w as usize + x as usize;
                        store.copy(to, &l.store, k, 1);
                    }
                }
            }
        }
        self.give(t, false);
        Ret::Undefined
    }

    // -------------------------------------------------- drawing

    fn draw(
        &mut self,
        mode: u32,
        first: i32,
        count: i32,
        elements: Option<(u32, usize)>,
        instances: u32,
    ) -> Ret {
        if mode > 6 {
            return self.fail(ENUM);
        }
        if first < 0 || count < 0 || instances > i32::MAX as u32 {
            return self.fail(VALUE);
        }
        let Some(program) = self.program.clone() else {
            return self.fail(OPERATION);
        };
        let mut program = program.data.borrow_mut();
        let program = &mut *program;
        let Some(p) = &program.linked else {
            return self.fail(OPERATION);
        };
        if count == 0 || instances == 0 {
            return Ret::Undefined;
        }
        let vao = self.vao.clone();
        let vao = vao.data.borrow();
        let index = vao.elements.as_ref().map(|b| b.data.borrow());
        let mut indices: Option<(&[u8], usize)> = None;
        if let Some((ty, offset)) = elements {
            let size = match ty {
                0x1401 => 1,
                0x1403 => 2,
                0x1405 => 4,
                _ => return self.fail(ENUM),
            };
            let end = offset + count as usize * size;
            match index.as_ref().and_then(|b| b.data.get(offset..end)) {
                Some(d) => indices = Some((d, size)),
                None => return self.fail(OPERATION),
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
        // every vertex must be in the buffers
        let most = match indices {
            None => first as u64 + count as u64 - 1,
            Some(_) => (0..count as usize).filter_map(at).max().unwrap_or(0) as u64,
        };
        let held: Vec<_> = vao
            .attribs
            .iter()
            .map(|a| a.buffer.as_ref().map(|b| b.data.borrow()))
            .collect();
        let mut attrs: Vec<Attr> = self.fixed.iter().map(|f| Attr::Fixed(*f)).collect();
        for a in &p.attribs {
            for l in a.location as usize..a.location as usize + a.columns() {
                let v = &vao.attribs[l];
                if !v.on {
                    continue;
                }
                let Some(b) = &held[l] else {
                    return self.fail(OPERATION);
                };
                let last = match v.divisor {
                    0 => most,
                    d => (instances as u64 - 1) / d as u64,
                };
                let packed = matches!(v.ty, 0x8368 | 0x8d9f);
                let one = if packed { 4 } else { v.size * type_size(v.ty) } as u64;
                if v.offset as u64 + last * v.stride as u64 + one > b.data.len() as u64 {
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
        // take the target first: a texture that is drawn on reads as black
        let Some(mut t) = self.take(false) else {
            return self.fail(FRAMEBUFFER);
        };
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
                found[stage].push((unit, self.textures.get(&(unit, target))));
            }
        }
        let held = found.map(|f| {
            let f = f.into_iter();
            f.map(|(u, t)| (u, t.map(|t| t.data.borrow())))
                .collect::<Vec<_>>()
        });
        let views = [0, 1].map(|s| {
            held[s]
                .iter()
                .map(|(u, t)| self.view(*u, t))
                .collect::<Vec<_>>()
        });
        let cull = self.on(0xb44);
        let depth_on = self.on(0xb71) && t.depth.is_some();
        let fixed = Fixed {
            viewport: self.viewport,
            range: self.range,
            clip: self.clip(t.w, t.h),
            cull: [cull && self.cull != 0x405, cull && self.cull != 0x404],
            clockwise: self.front == 0x900,
            offset: self.on(0x8037).then_some(self.offset),
            depth: depth_on.then_some(self.depth.0),
            depth_write: self.depth.1,
            stencil: (self.on(0xb90) && t.stencil.is_some()).then_some(self.stencil),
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
            stencil: t.stencil.as_deref_mut().filter(|s| s.len() == n),
        };
        let done = draw(&drawing, &mut target, &mut next);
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
        Ret::Undefined
    }

    /// What the shaders see in a unit.
    fn view<'t>(&self, unit: usize, t: &'t Option<std::cell::Ref<Texture>>) -> View<'t> {
        let Some(t) = t else {
            return View::default();
        };
        let own = self.samplers[unit].as_ref().map(|s| *s.data.borrow());
        // (levels stay the texture's own)
        let p = Params {
            levels: t.params.levels,
            ..own.unwrap_or(t.params)
        };
        t.view(&p, self.version == 1)
    }

    fn parameter(&mut self, name: u32) -> Ret {
        let object = |o: Option<Object>| o.map_or(Ret::Null, Ret::Object);
        let nums = |k, v: &[f64]| Ret::Nums(k, v.to_vec());
        let ints = |v: [i32; 4]| Ret::Nums('i', v.map(f64::from).to_vec());
        let new = self.version == 2;
        match name {
            0x1f00 | 0x9245 => Ret::Str("cellsurf".into()),
            0x1f01 | 0x9246 => Ret::Str("cellsurf software renderer".into()),
            0x1f02 if new => Ret::Str("WebGL 2.0 (cellsurf)".into()),
            0x1f02 => Ret::Str("WebGL 1.0 (cellsurf)".into()),
            0x8b8c if new => Ret::Str("WebGL GLSL ES 3.00 (cellsurf)".into()),
            0x8b8c => Ret::Str("WebGL GLSL ES 1.0 (cellsurf)".into()),
            0x0d33 | 0x851c | 0x84e8 | 0x8073 => Ret::Num(MAX_SIDE as f64),
            0x88ff => Ret::Num(256.0),
            0x8872 | 0x8b4c | 0x8869 => Ret::Num(16.0),
            0x8b4d => Ret::Num(UNITS as f64),
            0x8dfb | 0x8dfd => Ret::Num(1024.0),
            0x8b49 | 0x8b4a => Ret::Num(4096.0),
            0x8dfc => Ret::Num(16.0),
            0x8b4b => Ret::Num(64.0),
            0x9122 | 0x9125 => Ret::Num(64.0),
            0x8824 | 0x8cdf | 0x8d57 => Ret::Num(4.0),
            0x8a2f => Ret::Num(24.0),
            0x8a2b | 0x8a2d => Ret::Num(12.0),
            0x8a2e => Ret::Num(24.0),
            0x8a30 => Ret::Num(65536.0),
            0x8a34 => Ret::Num(256.0),
            0x0d3a => ints([8192, 8192, 0, 0]).first(2),
            0x846d => nums('f', &[1.0, 1024.0]),
            0x846e => nums('f', &[1.0, 1.0]),
            0x0d52..=0x0d55 => Ret::Num(8.0),
            0x0d56 => Ret::Num(24.0),
            0x0d57 => Ret::Num(8.0),
            0x80a8 | 0x80a9 => Ret::Num(0.0),
            0x8b9b => Ret::Num(0x1908 as f64),
            0x8b9a => Ret::Num(0x1401 as f64),
            0x86a3 => nums('u', &[]),
            0x0ba2 => ints(self.viewport),
            0x0c10 => ints(self.scissor),
            0x0c22 => nums('f', &self.clear.0.map(f64::from)),
            0x8005 => nums('f', &self.blend.color.map(f64::from)),
            0x0c23 => nums('b', &self.mask.map(|b| b as u8 as f64)),
            0x0b72 => Ret::Bool(self.depth.1),
            0x0b74 => Ret::Num(self.depth.0 as f64),
            0x0b73 => Ret::Num(self.clear.1 as f64),
            0x0b45 => Ret::Num(self.cull as f64),
            0x0b46 => Ret::Num(self.front as f64),
            0x0b21 => Ret::Num(1.0),
            0x84e0 => Ret::Num(self.unit as f64 + 0x84c0 as f64),
            0x8894 => object(self.buffers.get(&0x8892).cloned().map(Object::Buffer)),
            0x8895 => object(self.buffer(0x8893).map(Object::Buffer)),
            0x8b8d => object(self.program.clone().map(Object::Program)),
            0x8ca6 => object(self.draw_to.clone().map(Object::Framebuffer)),
            0x8caa => object(self.read_from.clone().map(Object::Framebuffer)),
            0x8ca7 => object(self.renderbuffer.clone().map(Object::Renderbuffer)),
            0x8069 => object(self.texture(0xde1).map(Object::Texture)),
            0x8514 => object(self.texture(0x8513).map(Object::Texture)),
            0x85b5 if Rc::ptr_eq(&self.vao, &self.own_vao) => Ret::Null,
            0x85b5 => Ret::Object(Object::Vao(self.vao.clone())),
            0x9240 | 0x9241 => Ret::Bool(self.option(name, 0) != 0),
            0x0cf5 | 0x0d05 => Ret::Num(self.option(name, 4) as f64),
            0x0cf2..=0x0cf4 | 0x806d | 0x806e => Ret::Num(self.option(name, 0) as f64),
            0x80c8..=0x80cb => Ret::Num(match name {
                0x80c8 => self.blend.dst[0],
                0x80c9 => self.blend.src[0],
                0x80ca => self.blend.dst[1],
                _ => self.blend.src[1],
            } as f64),
            0x8009 => Ret::Num(self.blend.eq[0] as f64),
            0x883d => Ret::Num(self.blend.eq[1] as f64),
            0xb44 | 0xb71 | 0xb90 | 0xbe2 | 0xbd0 | 0xc11 | 0x8037 | 0x809e | 0x80a0 | 0x8c89 => {
                Ret::Bool(self.on(name))
            }
            _ => {
                self.fail(ENUM);
                Ret::Null
            }
        }
    }
}

impl Ret {
    fn first(self, n: usize) -> Ret {
        match self {
            Ret::Nums(k, mut v) => {
                v.truncate(n);
                Ret::Nums(k, v)
            }
            r => r,
        }
    }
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
    stencil: Option<Vec<u8>>,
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
    if let Some(s) = &mut t.stencil {
        for y in c[1]..c[3] {
            let row = y as usize * t.w as usize;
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
        match link(&vs, &fs, &self.wanted) {
            Ok(p) => {
                self.store = p.slots.map(|n| vec![0; n as usize]);
                self.linked = Some(p);
            }
            Err(e) => self.log = e,
        }
    }
}

impl Attached {
    /// Take the pixels out: format, and where the layer starts.
    fn take(&self) -> Option<(Store, Format, usize)> {
        let out = |l: &mut Level, layer: usize| {
            let s = std::mem::replace(&mut l.store, Store::U8(Vec::new()));
            (s, l.format, layer * l.w as usize * l.h as usize)
        };
        match self {
            Attached::None => None,
            Attached::Tex(t, f, l, z) => {
                let mut t = t.data.borrow_mut();
                let l = t.faces[*f].get_mut(*l)?.as_mut()?;
                Some(out(l, *z))
            }
            Attached::Buffer(r) => r.data.borrow_mut().level.as_mut().map(|l| out(l, 0)),
        }
    }

    fn give(&self, s: Store) {
        if s.is_empty() {
            return;
        }
        match self {
            Attached::None => {}
            Attached::Tex(t, f, l, _) => {
                let mut t = t.data.borrow_mut();
                if let Some(Some(l)) = t.faces[*f].get_mut(*l) {
                    l.store = s;
                }
            }
            Attached::Buffer(r) => {
                if let Some(l) = &mut r.data.borrow_mut().level {
                    l.store = s;
                }
            }
        }
    }

    fn size(&self) -> Option<(u32, u32)> {
        match self {
            Attached::None => None,
            Attached::Tex(t, f, l, z) => {
                let t = t.data.borrow();
                let l = t.level(*f, *l).filter(|l| *z < l.d as usize);
                Some(l.map_or((0, 0), |l| (l.w, l.h)))
            }
            Attached::Buffer(r) => {
                let r = r.data.borrow();
                match &r.level {
                    Some(l) => Some((l.w, l.h)),
                    None => (!r.stencil.is_empty()).then_some((0, 0)),
                }
            }
        }
    }
}

impl Framebuffer {
    /// Its size, if it is complete.
    fn size(&self) -> Option<(u32, u32)> {
        let all = self.colors.iter().chain([&self.depth, &self.stencil]);
        let mut size = None;
        for s in all.filter_map(Attached::size) {
            if s.0 == 0 || s.1 == 0 || size.is_some_and(|z| z != s) {
                return None;
            }
            size = Some(s);
        }
        size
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
        Gl::new(version, w, h, alpha, preserve, budget).expect("room")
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
