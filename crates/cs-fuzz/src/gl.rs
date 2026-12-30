//! WebGL: shaders, and calls of a context's methods.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use cs_gl::gl::{Arg, Budget, Gl, Object, Ret, Wants, METHODS};

use crate::mutate::mutate;
use crate::rng::Rng;

const VERTEX: &str = "attribute vec4 p; uniform mat4 m; varying vec2 v; varying vec4 w;
void main() { v = p.xy * 2.0; w = p; gl_PointSize = 5.0; gl_Position = p; }";

/// The same in the newer language.
fn newer(vertex: bool, s: &str) -> String {
    let (old, new) = if vertex {
        ("varying", "out")
    } else {
        ("varying", "in")
    };
    let out = if vertex {
        ""
    } else {
        "out highp vec4 color;\n"
    };
    let s = s
        .replace("attribute", "in")
        .replace(old, new)
        .replace("texture2D(", "texture(")
        .replace("textureCube(", "texture(")
        .replace("gl_FragColor", "color");
    format!("#version 300 es\n{out}{s}")
}

const TOKENS: &[&[u8]] = &[
    b"for (int i = 0; i < 4; i++) {",
    b"while (true)",
    b"if (v.x > 0.5) {",
    b"}",
    b"{",
    b"return;",
    b"discard;",
    b"break;",
    b"continue;",
    b"float",
    b"vec4",
    b"mat3",
    b"int",
    b"[2]",
    b"[i]",
    b"struct S { float a; vec2 b[3]; } s;",
    b"#define A(x) x A(x)\n",
    b"#if 1\n",
    b"#endif\n",
    b"#version 300 es\n",
    b"texture2D(s, v)",
    b"/",
    b"%",
    b"0",
    b"1e38",
    b"2147483647",
    b"(",
    b")",
    b".xyzw",
    b"const",
    b"switch (j) { case 0: int q = 1; break; default: q = 2; }",
    b"case 1:",
    b"default:",
];

/// An expression of `n` floats.
fn value(rng: &mut Rng, n: usize, deep: usize) -> String {
    let same = |rng: &mut Rng| value(rng, n, deep - 1);
    if deep == 0 {
        return match (n, rng.below(4)) {
            (1, 0) => "v.y".into(),
            (1, 1) => "u".into(),
            (1, 2) => format!("float({})", *rng.pick(&["1", "0", "-3", "65536"])),
            (1, _) => {
                (*rng.pick(&["0.0", "1.0", "-0.5", "1e30", "a", "b.y", "gl_FragCoord.x"])).into()
            }
            (2, 0) => "v".into(),
            (2, _) => "b".into(),
            (3, _) => "w.zyx".into(),
            (_, 0) => "w".into(),
            _ => "k[1]".into(),
        };
    }
    match rng.below(12) {
        0..=3 => {
            let op = *rng.pick(&["+", "-", "*", "/"]);
            format!("({} {op} {})", same(rng), same(rng))
        }
        4 | 5 => {
            let f = *rng.pick(&[
                "sin",
                "exp",
                "sqrt",
                "abs",
                "floor",
                "fract",
                "log",
                "tan",
                "inversesqrt",
                "normalize",
            ]);
            format!("{f}({})", same(rng))
        }
        6 => {
            let f = *rng.pick(&["min", "max", "mod", "pow", "step", "atan"]);
            format!("{f}({}, {})", same(rng), same(rng))
        }
        7 => format!("mix({}, {}, {})", same(rng), same(rng), same(rng)),
        8 if n == 4 => format!("texture2D(s, {})", value(rng, 2, deep - 1)),
        8 if n == 1 => format!(
            "dot({}, {})",
            value(rng, 3, deep - 1),
            value(rng, 3, deep - 1)
        ),
        9 if n > 1 => {
            let all: Vec<String> = (0..n).map(|_| value(rng, 1, deep - 1)).collect();
            format!("vec{n}({})", all.join(", "))
        }
        10 if n == 1 => format!("k[int({})][1]", value(rng, 1, 0)),
        10 => format!("(m{n} * {})", same(rng)).replace("m1", "u"),
        _ => format!(
            "({} < {} ? {} : {})",
            value(rng, 1, 0),
            value(rng, 1, 0),
            same(rng),
            same(rng)
        ),
    }
}

fn body(rng: &mut Rng, deep: usize, out: &mut String) {
    for _ in 0..rng.range(1, 4) {
        match rng.below(10) {
            0..=2 => {
                let (name, n) =
                    *rng.pick(&[("a", 1), ("b", 2), ("c", 4), ("k[2]", 4), ("k[j]", 4)]);
                let op = *rng.pick(&["=", "+=", "*=", "-="]);
                *out += &format!("{name} {op} {};\n", value(rng, n, 2));
            }
            3 | 4 if deep > 0 => {
                *out += &format!("if ({} > {}) {{\n", value(rng, 1, 1), value(rng, 1, 0));
                body(rng, deep - 1, out);
                *out += "} else {\n";
                body(rng, deep - 1, out);
                *out += "}\n";
            }
            5 if deep > 0 => {
                *out += &format!("for (int j = 0; j < {}; j++) {{\n", rng.range(1, 6));
                body(rng, deep - 1, out);
                if rng.chance(1, 2) {
                    *out += &format!(
                        "if (a > {}) {};\n",
                        value(rng, 1, 0),
                        *rng.pick(&["break", "continue"])
                    );
                }
                *out += "}\n";
            }
            // (a shader with one is in the newer language)
            8 if deep > 0 => {
                *out += "switch (j) {\ncase 0:\n";
                body(rng, deep - 1, out);
                *out += &format!(
                    "int q{deep} = 3;\n{}case 1:\n",
                    *rng.pick(&["break;\n", ""])
                );
                body(rng, deep - 1, out);
                *out += &format!("q{deep} = j; j = q{deep};\ndefault:\n");
                body(rng, deep - 1, out);
                *out += "}\n";
            }
            6 => *out += &format!("a = f(a, {});\n", value(rng, 2, 1)),
            7 if rng.chance(1, 4) => *out += *rng.pick(&["discard;\n", "return;\n"]),
            _ => *out += "j = (j + 1) - (j / 3) * 3;\n",
        }
    }
}

/// A fragment shader, sometimes damaged.
pub fn gen_shader(rng: &mut Rng) -> Vec<u8> {
    let mut main = String::new();
    let mut f = String::new();
    body(rng, 3, &mut main);
    body(rng, 1, &mut f);
    // (it returns something, and does not call itself)
    let f = f
        .replace("return;", "return a;")
        .replace("a = f(", "a = g(");
    let s = format!(
        "precision highp float;
uniform sampler2D s; uniform float u; uniform vec4 k0; varying vec2 v; varying vec4 w;
uniform mat2 m2; uniform mat3 m3; uniform mat4 m4;
float g(float a, vec2 b) {{ return min(a, 0.1 * length(b)); }}
float f(float a, vec2 b) {{ vec4 c = vec4(a); vec4 k[4]; int j = 0; {f} return a; }}
void main() {{
float a = 0.25; vec2 b = v; vec4 c = w; vec4 k[4]; int j = 0;
for (int i = 0; i < 4; i++) k[i] = k0 * float(i);
{main}
gl_FragColor = c + vec4(b, a, 1.0) + k[2];
}}"
    );
    let switches = s.contains("switch");
    let mut s = match switches || rng.chance(1, 3) {
        true => newer(false, &s),
        false => s,
    }
    .into_bytes();
    if rng.chance(1, 3) {
        mutate(&mut s, rng, TOKENS, &[]);
    }
    s
}

struct Page {
    gl: Gl,
    used: Rc<Cell<usize>>,
}

const ROOM: usize = 16 << 20;

impl Page {
    fn new(version: u32) -> Page {
        let used = Rc::new(Cell::new(0));
        let budget = Budget {
            used: used.clone(),
            max: ROOM,
        };
        let wants = Wants {
            alpha: true,
            depth: true,
            stencil: true,
            preserve: false,
        };
        let gl = Gl::new(version, 40, 24, wants, budget).expect("there is room");
        Page { gl, used }
    }

    fn call(&mut self, name: &str, args: &[Arg]) -> Ret {
        let i = METHODS.iter().position(|m| *m == name).expect("a method");
        self.gl.deadline = Some(Instant::now() + Duration::from_millis(300));
        self.gl.call(i, args)
    }

    fn make(&mut self, name: &str, args: &[Arg]) -> Arg {
        match self.call(name, args) {
            Ret::Object(o) => Arg::Object(o),
            _ => Arg::Null,
        }
    }

    /// A program in use, with a triangle over the whole picture.
    fn program(&mut self, fragment: &str) -> Option<Arg> {
        let p = self.make("createProgram", &[]);
        let vertex = match fragment.starts_with("#version 300 es") {
            true => newer(true, VERTEX),
            false => VERTEX.into(),
        };
        for (kind, src) in [(0x8b31, vertex.as_str()), (0x8b30, fragment)] {
            let s = self.make("createShader", &[num(kind)]);
            self.call("shaderSource", &[s.clone(), Arg::Str(src.into())]);
            self.call("compileShader", std::slice::from_ref(&s));
            if let Ret::Bool(false) = self.call("getShaderParameter", &[s.clone(), num(0x8b81)]) {
                return None;
            }
            self.call("attachShader", &[p.clone(), s]);
        }
        self.call("linkProgram", std::slice::from_ref(&p));
        self.call("useProgram", std::slice::from_ref(&p));
        let b = self.make("createBuffer", &[]);
        self.call("bindBuffer", &[num(0x8892), b]);
        let points = [-1f32, -1.0, 3.0, -1.0, -1.0, 3.0];
        let bytes = points.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.call(
            "bufferData",
            &[num(0x8892), Arg::Bytes(bytes, 4), num(0x88e4)],
        );
        self.call("enableVertexAttribArray", &[num(0)]);
        let a = [num(0), num(2), num(0x1406), num(0), num(0), num(0)];
        self.call("vertexAttribPointer", &a);
        Some(p)
    }

    /// Keep what the vertex shader writes: turned on, with too little room
    /// for a second triangle.
    fn capture(&mut self, p: &Arg) {
        let names = Arg::Names(vec!["w".into(), "v".into()]);
        self.call(
            "transformFeedbackVaryings",
            &[p.clone(), names, num(0x8c8c)],
        );
        self.call("linkProgram", std::slice::from_ref(p));
        self.call("useProgram", std::slice::from_ref(p));
        let b = self.make("createBuffer", &[]);
        self.call("bindBufferBase", &[num(0x8c8e), num(0), b]);
        self.call("bufferData", &[num(0x8c8e), num(100), num(0x88e4)]);
        self.call("beginTransformFeedback", &[num(4)]);
    }

    /// Nothing may be left when the context and its objects are gone.
    fn end(self) -> Result<(), String> {
        if self.used.get() > ROOM {
            return Err(format!("{} bytes in use", self.used.get()));
        }
        let used = self.used.clone();
        drop(self);
        match used.get() {
            0 => Ok(()),
            n => Err(format!("{n} bytes still counted")),
        }
    }
}

fn num(v: u32) -> Arg {
    Arg::Num(v as f64)
}

pub fn run_shader(d: &[u8]) -> Result<(), String> {
    let s = String::from_utf8_lossy(d);
    let mut page = Page::new(1 + s.starts_with("#version 300 es") as u32);
    if let Some(p) = page.program(&s) {
        if s.len() % 2 == 1 {
            page.capture(&p);
        }
        page.call("drawArrays", &[num(4), num(0), num(3)]);
        page.call("drawArrays", &[num(0), num(0), num(3)]);
    }
    page.end()
}

/// Calls: a byte for the method, one for how many arguments, then those.
pub fn gen_calls(rng: &mut Rng) -> Vec<u8> {
    (0..rng.range(20, 1500)).map(|_| rng.next() as u8).collect()
}

/// In `CALLS`: an object of that kind, or none.
const BUFFER: u32 = 0xffff_ff00;
const TEXTURE: u32 = 0xffff_ff01;
const FRAME: u32 = 0xffff_ff04;
const RENDERBUFFER: u32 = 0xffff_ff05;

/// Calls that work, or nearly: one of the arguments may be another.
const CALLS: &[(&str, &[u32])] = &[
    ("drawArrays", &[4, 0, 3]),
    ("drawArrays", &[0, 0, 3]),
    ("readPixels", &[1, 2, 4, 3, 0x1908, 0x1401, 0]),
    (
        "texImage2D",
        &[0xde1, 0, 0x1908, 4, 4, 0, 0x1908, 0x1401, 0],
    ),
    (
        "texImage2D",
        &[0xde1, 0, 0x88f0, 4, 4, 0, 0x84f9, 0x84fa, 0],
    ),
    (
        "texImage3D",
        &[0x806f, 0, 0x8058, 3, 3, 2, 0, 0x1908, 0x1401, 0],
    ),
    ("texSubImage2D", &[0xde1, 0, 1, 1, 2, 2, 0x1908, 0x1401, 0]),
    (
        "texSubImage3D",
        &[0x806f, 0, 1, 1, 0, 2, 2, 1, 0x1908, 0x1401, 0],
    ),
    ("texStorage2D", &[0xde1, 2, 0x8058, 4, 4]),
    ("texStorage3D", &[0x806f, 2, 0x8058, 4, 4, 4]),
    ("copyTexImage2D", &[0xde1, 0, 0x1908, 1, 1, 4, 4, 0]),
    ("copyTexSubImage2D", &[0xde1, 0, 0, 0, 1, 1, 3, 3]),
    ("copyTexSubImage3D", &[0x806f, 0, 0, 0, 1, 1, 1, 2, 2]),
    (
        "blitFramebuffer",
        &[0, 0, 9, 9, 3, 3, 30, 20, 0x4000, 0x2601],
    ),
    ("bindTexture", &[0xde1, TEXTURE]),
    ("bindTexture", &[0xde1, TEXTURE]),
    ("bindTexture", &[0x806f, TEXTURE]),
    ("bindBuffer", &[0x88ec, BUFFER]),
    ("bindBuffer", &[0x88eb, BUFFER]),
    ("bindFramebuffer", &[0x8d40, FRAME]),
    ("bindFramebuffer", &[0x8ca8, FRAME]),
    ("bindFramebuffer", &[0x8ca9, FRAME]),
    ("bindRenderbuffer", &[0x8d41, RENDERBUFFER]),
    ("renderbufferStorage", &[0x8d41, 0x8058, 40, 24]),
    ("renderbufferStorage", &[0x8d41, 0x88f0, 40, 24]),
    ("framebufferTexture2D", &[0x8d40, 0x8ce0, 0xde1, TEXTURE, 0]),
    (
        "framebufferRenderbuffer",
        &[0x8d40, 0x8ce0, 0x8d41, RENDERBUFFER],
    ),
    (
        "framebufferRenderbuffer",
        &[0x8d40, 0x821a, 0x8d41, RENDERBUFFER],
    ),
    ("framebufferTextureLayer", &[0x8d40, 0x8ce0, TEXTURE, 0, 1]),
    ("texParameteri", &[0xde1, 0x2801, 0x2601]),
    ("disable", &[0xb71]),
    ("deleteTexture", &[TEXTURE]),
    ("deleteBuffer", &[BUFFER]),
    ("bufferData", &[0x88ec, 200, 0x88e4]),
    ("bufferData", &[0x88eb, 200, 0x88e4]),
    ("bufferData", &[0x8c8e, 500, 0x88e4]),
    ("copyBufferSubData", &[0x88ec, 0x88eb, 0, 4, 9]),
    ("pixelStorei", &[0xcf2, 5]),
    ("pixelStorei", &[0xcf4, 1]),
    ("pixelStorei", &[0xd02, 6]),
    ("pixelStorei", &[0xd04, 1]),
    ("pixelStorei", &[0xcf5, 1]),
    ("beginTransformFeedback", &[4]),
    ("beginTransformFeedback", &[0]),
    ("endTransformFeedback", &[]),
    ("generateMipmap", &[0xde1]),
    ("clear", &[0x4500]),
    ("enable", &[0xb90]),
    ("enable", &[0xb71]),
];

const ENUMS: &[u32] = &[
    0xde1, 0x8513, 0x806f, 0x8c1a, 0x8515, 0x8517, 0x8892, 0x8893, 0x8a11, 0x8d40, 0x8ca8, 0x8ca9,
    0x8ce0, 0x8ce1, 0x8d00, 0x8d20, 0x821a, 0x8d41, 0x1908, 0x1907, 0x1909, 0x190a, 0x1902, 0x84f9,
    0x8058, 0x881a, 0x8814, 0x8d7c, 0x8c43, 0x81a6, 0x88f0, 0x8d48, 0x1400, 0x1401, 0x1402, 0x1403,
    0x1404, 0x1405, 0x1406, 0x140b, 0x8363, 0x8033, 0x84fa, 0x8d99, 0xb44, 0xb71, 0xb90, 0xbe2,
    0xc11, 0x8037, 0x2600, 0x2601, 0x2703, 0x2800, 0x2801, 0x2802, 0x4000, 0x4500, 0x812f, 0x8370,
    0x1800, 0x1801, 0x1802, 0x8d61, 0x9240, 0x9241, 0xcf2, 0xcf3, 0xcf4, 0xcf5, 0x806e, 0x806d,
    0x813c, 0x813d, 0x813a, 0x884c, 0x84c0, 0x84c1, 0x8c2f, 0x8b30, 0x8b31, 0x1e01, 0x150a, 0x207,
];

pub fn run_calls(d: &[u8]) -> Result<(), String> {
    let mut at = 0;
    let mut next = || {
        let b = d.get(at).copied();
        at += 1;
        b.map(usize::from)
    };
    let Some(first) = next() else { return Ok(()) };
    let mut page = Page::new(1 + (first % 4 > 0) as u32);
    let fragment = "precision mediump float; uniform sampler2D s; uniform samplerCube k;
        uniform vec4 c; varying vec2 v; void main() {
        gl_FragColor = c + texture2D(s, v) + textureCube(k, vec3(v, 1.0)); }";
    let newer_one = newer(false, fragment);
    let fragment = if first % 4 == 3 { &newer_one } else { fragment };
    let Some(p) = page.program(fragment) else {
        return Err("the shaders don't compile".into());
    };
    if first % 4 == 3 {
        page.capture(&p);
    }
    // (one unit can't have both kinds of texture)
    let k = page.make("getUniformLocation", &[p.clone(), Arg::Str("k".into())]);
    page.call("uniform1i", &[k, num(1)]);
    let mut objects: Vec<Object> = Vec::new();
    if let Arg::Object(o) = &p {
        objects.push(o.clone());
    }
    for u in ["c", "s", "k"] {
        let a = [p.clone(), Arg::Str(u.into())];
        if let Arg::Object(o) = page.make("getUniformLocation", &a) {
            objects.push(o);
        }
    }
    for (what, kinds) in [
        ("Texture", &[0xde1, 0x8513, 0x806f, 0x8c1a][..]),
        ("Buffer", &[0x8893, 0x88ec, 0x88eb]),
        ("Framebuffer", &[0x8d40]),
        ("Renderbuffer", &[0x8d41]),
    ] {
        for kind in kinds {
            let o = page.make(&format!("create{what}"), &[]);
            page.call(&format!("bind{what}"), &[num(*kind), o.clone()]);
            if what == "Buffer" {
                page.call("bufferData", &[num(*kind), num(300), num(0x88e4)]);
            }
            if let Arg::Object(o) = o {
                objects.push(o);
            }
        }
        // drawings go to the canvas and pixels to and from the caller, or not
        for (bit, kind) in [(4, 0x88ec), (8, 0x88eb), (16, 0x8d40)] {
            if what.ends_with("uffer") && kinds.contains(&kind) && first & bit == 0 {
                page.call(&format!("bind{what}"), &[num(kind), Arg::Null]);
            }
        }
    }
    while let (Some(m), Some(n)) = (next(), next()) {
        if (150..200).contains(&m) {
            let (name, args) = CALLS[n % CALLS.len()];
            let object = |kind: u32| {
                let kind = (kind - BUFFER) as usize;
                let all: Vec<&Object> = objects.iter().filter(|o| o.kind() == kind).collect();
                match all.len() {
                    0 => Arg::Null,
                    // (the newest most often)
                    _ if m % 5 == 0 => Arg::Null,
                    l => Arg::Object(all[l - 1 - m % l.min(3)].clone()),
                }
            };
            let of = |v: &u32| if *v >= BUFFER { object(*v) } else { num(*v) };
            let mut args: Vec<Arg> = args.iter().map(of).collect();
            if name.starts_with("tex") && !name.contains("Storage") && m % 3 > 0 {
                args.pop();
                args.push(Arg::Bytes(vec![m as u8; 100], 1));
            }
            if name == "readPixels" && m % 3 > 0 {
                args.pop();
                args.push(Arg::Room(m, 1, 0x1401));
            }
            if m % 4 == 0 && !args.is_empty() {
                let i = m / 4 % args.len();
                args[i] = num([0, 1, 5, 31, 1 << 31, 0xffff_fff0][n % 6]);
            }
            page.call(name, &args);
            continue;
        }
        let name = match m {
            200..=219 => "drawArrays",
            220..=229 => "texImage2D",
            230..=239 => "framebufferTexture2D",
            240..=247 => "bindTexture",
            248..=255 => "bindFramebuffer",
            m => METHODS[m % METHODS.len()],
        };
        let mut args = Vec::new();
        for _ in 0..n % 12 {
            let (Some(k), Some(v)) = (next(), next()) else {
                break;
            };
            args.push(match k % 14 {
                0..=4 => num(ENUMS[v % ENUMS.len()]),
                5..=7 => num(v as u32 % 10),
                8 => Arg::Bytes(vec![v as u8; k * 12], [1, 2, 4][v % 3]),
                9 => Arg::Num([-1.0, 4e9, f64::NAN, 1e300, -5e9, 300.0][v % 6]),
                10 => Arg::Image(3, 5, vec![v as u8; 60], v > 99),
                11 => Arg::Room(v * 3, [1, 2, 4][k % 3], [0, 0x1401, 0x1406][v % 3]),
                12 => match v % 3 {
                    0 => Arg::Names(vec!["v".into(), "w".into(), "nothing".into()]),
                    1 => Arg::Nums(vec![v as f64; k % 20]),
                    _ => Arg::Str("w".into()),
                },
                _ => Arg::Object(objects[v % objects.len()].clone()),
            });
        }
        if let Ret::Object(o) = page.call(name, &args) {
            objects.push(o);
        }
    }
    drop(p);
    // (programs and locations hold no counted bytes, the rest goes here)
    drop(objects);
    page.end()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn most_shaders_compile() {
        let mut rng = Rng::new(1);
        let good = |_: &i32| {
            let s = gen_shader(&mut rng);
            let s = String::from_utf8_lossy(&s);
            let version = 1 + s.starts_with("#version 300 es") as u32;
            Page::new(version).program(&s).is_some()
        };
        let n = (0..200).filter(good).count();
        assert!(n > 100, "only {n} of 200 compile");
    }
}
