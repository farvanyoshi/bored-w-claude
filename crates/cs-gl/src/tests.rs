//! Shaders that compute, checked against what they should give.

use crate::exec::{run, Env, Regs, Stop, N};
use crate::glsl::compile::{compile, Stage};

/// The colour of a fragment shader, for `v` = 0, 1, 2… in the lanes.
fn colors(src: &str) -> Result<Vec<[f32; 4]>, String> {
    let s = compile(Stage::Fragment, src, &[]).map_err(|e| e.to_string())?;
    let mut ins = Vec::new();
    for i in &s.inputs {
        ins.extend(i.values.iter().map(|v| (i.name.clone(), *v)));
    }
    let vals: Vec<u32> = ins.iter().map(|i| i.1).collect();
    let out = s.outputs.first().ok_or("no output")?.values.clone();
    let (code, at, outs) = s.ir.finish(&vals, &out).map_err(|e| e.to_string())?;
    let mut r = Regs::default();
    r.fit(code.regs);
    let stop = Stop::default();
    let uniforms: Vec<u32> = (0..64).map(|i| (i as f32).to_bits()).collect();
    let env = Env {
        uniforms: &uniforms,
        textures: &[],
        stop: &stop,
    };
    run(&code.before, &[], &mut r, &env);
    for ((name, _), at) in ins.iter().zip(at) {
        if let (Some(at), "v") = (at, name.as_str()) {
            *r.get_mut(at) = std::array::from_fn(|i| i as f32);
        }
    }
    run(&code.main, &code.tex, &mut r, &env);
    Ok((0..N)
        .map(|i| std::array::from_fn(|k| r.get(outs[k])[i]))
        .collect())
}

/// `body` sets `float r`; what it is in the first lanes.
fn values(body: &str) -> Vec<f32> {
    let src = format!(
        "#version 300 es\nprecision highp float;\nin float v; uniform float u[8]; out vec4 o;
float sq(float x) {{ return x * x; }}
float early(float x) {{ if (x > 2.) return 1.; x += 1.; return x; }}
void both(float x, out float a, inout float b) {{ a = x; b += x; }}
void main() {{ float r = 0.; {body}\n o = vec4(r); }}"
    );
    match colors(&src) {
        Ok(c) => c[..5].iter().map(|c| c[0]).collect(),
        Err(e) => panic!("{body}: {e}"),
    }
}

#[test]
fn shaders_compute() {
    for (body, want) in [
        ("r = v * 2. + 1.;", [1.0, 3.0, 5.0, 7.0, 9.0]),
        ("r = sq(v) - sq(2.);", [-4.0, -3.0, 0.0, 5.0, 12.0]),
        ("r = early(v);", [1.0, 2.0, 3.0, 1.0, 1.0]),
        ("if (v < 2.) r = 1.; else if (v < 3.) r = 2.; else r = v;", [1.0, 1.0, 2.0, 3.0, 4.0]),
        ("for (int i = 0; i < 4; i++) r += float(i) * v;", [0.0, 6.0, 12.0, 18.0, 24.0]),
        ("for (int i = 0; i < int(v); i++) r += 2.;", [0.0, 2.0, 4.0, 6.0, 8.0]),
        ("for (int i = 0; i < 9; i++) { if (float(i) > v) break; r += 1.; }", [1.0, 2.0, 3.0, 4.0, 5.0]),
        ("for (int i = 0; i < 5; i++) { if (float(i) == v) continue; r += float(i); }", [10.0, 9.0, 8.0, 7.0, 6.0]),
        ("float a = 0., b = 1.; for (int i = 0; i < int(v); i++) { float t = a; a = b; b += t; } r = a;", [0.0, 1.0, 1.0, 2.0, 3.0]),
        ("float a = 1., b = 2.; for (int i = 0; i < int(v); i++) { float t = a; a = b; b = t; } r = a;", [1.0, 2.0, 1.0, 2.0, 1.0]),
        ("int i = 0; do { r += 1.; i++; } while (i < int(v));", [1.0, 1.0, 2.0, 3.0, 4.0]),
        ("int i = int(v); while (true) { if (i <= 0) break; for (int j = 0; j < i; j++) r += 1.; i--; }", [0.0, 1.0, 3.0, 6.0, 10.0]),
        ("switch (int(v)) { case 0: r = 5.; break; case 1: r = 1.; case 2: r += 2.; break; default: r = 9.; }", [5.0, 3.0, 2.0, 9.0, 9.0]),
        ("float a[3] = float[3](4., 5., 6.); r = a[int(v)];", [4.0, 5.0, 6.0, 6.0, 6.0]),
        ("float a[3]; a[int(v)] = 7.; r = a[1];", [0.0, 7.0, 0.0, 0.0, 0.0]),
        ("r = u[int(v)] + u[2];", [2.0, 3.0, 4.0, 5.0, 6.0]),
        ("float a, b = 1.; both(v, a, b); r = a * 10. + b;", [1.0, 12.0, 23.0, 34.0, 45.0]),
        ("vec3 p = vec3(v, 1., 2.); p.xy = p.yx; r = p.x * 100. + p.y * 10. + p.z;", [102.0, 112.0, 122.0, 132.0, 142.0]),
        ("mat2 m = mat2(1., 2., 3., 4.); vec2 p = m * vec2(v, 1.); r = p.x * 10. + p.y;", [34.0, 46.0, 58.0, 70.0, 82.0]),
        ("mat3 m = mat3(2., 0., 1., 0., 3., 0., 1., 0., 1.); mat3 i = inverse(m) * m; r = i[0][0] + i[1][0] + i[2][2] + v;", [2.0, 3.0, 4.0, 5.0, 6.0]),
        ("struct S { float a; vec2 b; }; S s = S(v, vec2(1., 2.)); s.b.y = v; r = s.a + s.b.y;", [0.0, 2.0, 4.0, 6.0, 8.0]),
        ("r = float((7u >> 1) + uint(v)) ; r += float(int(v) % 3);", [3.0, 5.0, 7.0, 6.0, 8.0]),
        ("r = v > 1. && v < 4. ? 1. : -1.;", [-1.0, -1.0, 1.0, 1.0, -1.0]),
        ("r = mod(-v, 3.) + clamp(v, 1., 3.);", [1.0, 3.0, 3.0, 3.0, 5.0]),
        ("r = dFdx(v) + dFdy(v);", [3.0; 5]),
        ("r = dot(vec3(v), vec3(1., 2., 3.));", [0.0, 6.0, 12.0, 18.0, 24.0]),
    ] {
        let got = values(body);
        let near = got.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-3);
        assert!(near, "{body}\n{got:?}\nnot {want:?}");
    }
}

#[test]
fn wrong_shaders_say_why() {
    for (src, want) in [
        ("void main() { x = 1.; }", "'x' is not declared"),
        (
            "void main() { float a = 1; }",
            "cannot convert from 'int' to 'float'",
        ),
        ("void main() { float a = 1. }", "syntax error at '}'"),
        (
            "float f(float x) { return f(x); } void main() { f(1.); }",
            "calls itself",
        ),
        ("void f() { y = 1.; } void main() {}", "'y' is not declared"),
        (
            "uniform float a; void main() { a = 1.; }",
            "can't be assigned",
        ),
        (
            "void main() { vec3 a = vec3(1., 2.); }",
            "not enough arguments",
        ),
        ("void main() { sin(1, 2); }", "no function 'sin'"),
        ("int a;", "no main()"),
    ] {
        match compile(Stage::Fragment, src, &[]) {
            Err(e) => assert!(e.to_string().contains(want), "{src}: {e}"),
            Ok(_) => panic!("{src} compiled"),
        }
    }
}
