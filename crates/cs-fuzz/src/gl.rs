//! WebGL: shaders, and calls of a context's methods.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use cs_gl::gl::{Arg, Budget, Gl, Object, Ret, METHODS};

use crate::mutate::mutate;
use crate::rng::Rng;

const VERTEX: &str = "attribute vec4 p; uniform mat4 m; varying vec2 v; varying vec4 w;
void main() { v = p.xy * 2.0; w = p; gl_PointSize = 5.0; gl_Position = p; }";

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
        match rng.below(9) {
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
    // (the function returns something, and has no `return;`)
    let f = f
        .replace("return;", "return a;")
        .replace("a = f(", "a = min(a + ")
        .replace("a + a, ", "a, 0.1 * length(");
    let f = f
        .replace("length(", "length(vec2(")
        .replace(");\n", "));\n");
    let f = if rng.chance(1, 2) {
        f
    } else {
        "a = a * 0.5 + b.x;\n".into()
    };
    let mut s = format!(
        "precision highp float;
uniform sampler2D s; uniform float u; uniform vec4 k0; varying vec2 v; varying vec4 w;
uniform mat2 m2; uniform mat3 m3; uniform mat4 m4;
float f(float a, vec2 b) {{ vec4 c = vec4(a); vec4 k[4]; int j = 0; {f} return a; }}
void main() {{
float a = 0.25; vec2 b = v; vec4 c = w; vec4 k[4]; int j = 0;
for (int i = 0; i < 4; i++) k[i] = k0 * float(i);
{main}
gl_FragColor = c + vec4(b, a, 1.0) + k[2];
}}"
    )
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
        let gl = Gl::new(version, 40, 24, true, false, budget).expect("there is room");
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
        for (kind, src) in [(0x8b31, VERTEX), (0x8b30, fragment)] {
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
    let mut page = Page::new(1);
    if page.program(&s).is_some() {
        page.call("drawArrays", &[num(4), num(0), num(3)]);
        page.call("drawArrays", &[num(0), num(0), num(3)]);
    }
    page.end()
}

/// Calls: a byte for the method, one for how many arguments, then those.
pub fn gen_calls(rng: &mut Rng) -> Vec<u8> {
    (0..rng.range(20, 1500)).map(|_| rng.next() as u8).collect()
}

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
    let mut page = Page::new(1 + first as u32 % 2);
    let fragment = "precision mediump float; uniform sampler2D s; uniform samplerCube k;
        uniform vec4 c; varying vec2 v; void main() {
        gl_FragColor = c + texture2D(s, v) + textureCube(k, vec3(v, 1.0)); }";
    let Some(p) = page.program(fragment) else {
        return Err("the shaders don't compile".into());
    };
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
    while let (Some(m), Some(n)) = (next(), next()) {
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
            args.push(match k % 12 {
                0..=4 => num(ENUMS[v % ENUMS.len()]),
                5..=7 => num(v as u32 % 10),
                8 => Arg::Bytes(vec![v as u8; k * 12], [1, 2, 4][v % 3]),
                9 => Arg::Num([-1.0, 4e9, f64::NAN, 1e300, -5e9, 300.0][v % 6]),
                10 => Arg::Image(3, 5, vec![v as u8; 60], v > 99),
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
            let mut p = Page::new(1);
            let ok = p.program(&s).is_some();
            if !ok {
                if let Err(e) = cs_gl::glsl::compile::compile(cs_gl::glsl::compile::Stage::Fragment, &s, &[]) { eprintln!("ZZ {e}"); }
            }
            ok
        };
        let n = (0..200).filter(good).count();
        assert!(n > 100, "only {n} of 200 compile");
    }
}
