//! WebGL in pages: the interfaces and what a drawing shows. The drawing
//! itself is tested in cs-gl.

use super::*;

const PAGE: &str = r#"<!doctype html><canvas id=c width=40 height=30></canvas>
<script>
const c = document.getElementById('c');
const shader = (g, kind, src) => {
  const s = g.createShader(kind);
  g.shaderSource(s, src);
  g.compileShader(s);
  return s;
};
const program = (g, vs, fs) => {
  const p = g.createProgram();
  g.attachShader(p, shader(g, g.VERTEX_SHADER, vs));
  g.attachShader(p, shader(g, g.FRAGMENT_SHADER, fs));
  g.linkProgram(p);
  g.useProgram(p);
  return p;
};
const triangle = (g) => {
  g.bindBuffer(g.ARRAY_BUFFER, g.createBuffer());
  g.bufferData(g.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, -1, 1]), g.STATIC_DRAW);
  g.enableVertexAttribArray(0);
  g.vertexAttribPointer(0, 2, g.FLOAT, false, 0, 0);
  g.drawArrays(g.TRIANGLES, 0, 3);
};
const px = (g, x, y) => {
  const b = new Uint8Array(4);
  g.readPixels(x, y, 1, 1, g.RGBA, g.UNSIGNED_BYTE, b);
  return b.join();
};
const copy = (from, x, y) => {
  const k = document.createElement('canvas').getContext('2d');
  k.drawImage(from, 0, 0);
  return [...k.getImageData(x, y, 1, 1).data].join();
};
const VS = 'attribute vec4 p; void main() { gl_Position = p; }';
const FS = 'precision mediump float; uniform vec4 c; void main() { gl_FragColor = c; }';
</script>"#;

fn check(h: &mut H, cases: &[(&str, &str)]) {
    for (code, want) in cases {
        assert_eq!(h.js(code), *want, "{code}");
    }
}

#[test]
fn a_page_draws_with_webgl() {
    let mut h = H::open(&[("index.html", PAGE)]);
    check(
        &mut h,
        &[
            ("var g = c.getContext('webgl'); g instanceof WebGLRenderingContext", "true"),
            ("c.getContext('webgl') === g && c.getContext('experimental-webgl') === g", "true"),
            ("c.getContext('2d')", "null"),
            ("c.getContext('webgl2')", "null"),
            ("[g.drawingBufferWidth, g.drawingBufferHeight, g.canvas === c].join()", "40,30,true"),
            ("g.drawArraysInstanced", "undefined"),
            ("[WebGLRenderingContext.TRIANGLES, g.COLOR_BUFFER_BIT].join()", "4,16384"),
            ("var p = program(g, VS, FS); g.getProgramParameter(p, g.LINK_STATUS)", "true"),
            ("g.getParameter(g.CURRENT_PROGRAM) === p", "true"),
            ("var u = g.getActiveUniform(p, 0); [u.name, u.size, u.type === g.FLOAT_VEC4].join()", "c,1,true"),
            ("g.uniform4f(g.getUniformLocation(p, 'c'), 1, 0, 0.5, 1); triangle(g); px(g, 1, 1)", "255,0,128,255"),
            ("px(g, 38, 28)", "0,0,0,0"),
            ("g.getError()", "0"),
            // the first row is at the bottom
            ("[copy(c, 1, 28), copy(c, 38, 1)].join(' ')", "255,0,128,255 0,0,0,0"),
            ("g.getUniform(p, g.getUniformLocation(p, 'c')).join()", "1,0,0.5,1"),
            ("g.enable(1); g.getError() === g.INVALID_ENUM", "true"),
            ("c.width = 20; px(g, 1, 1)", "0,0,0,0"),
            ("try { WebGLRenderingContext.prototype.clear.call({}, 1) } catch (e) { e.name }", "TypeError"),
            ("var s = shader(g, g.VERTEX_SHADER, 'void main() { x = 1; }'); g.getShaderParameter(s, g.COMPILE_STATUS)", "false"),
            ("g.getShaderInfoLog(s).startsWith('ERROR: 0:1')", "true"),
        ],
    );
}

#[test]
fn webgl_takes_pictures() {
    let mut h = H::open(&[("index.html", PAGE)]);
    check(
        &mut h,
        &[
            ("var g = c.getContext('webgl2'); g instanceof WebGL2RenderingContext", "true"),
            ("var k = document.createElement('canvas'); k.width = k.height = 2; var q = k.getContext('2d'); q.fillStyle = 'lime'; q.fillRect(0, 0, 2, 1); q.fillStyle = 'blue'; q.fillRect(0, 1, 2, 1); 1", "1"),
            ("var p = program(g, VS, 'precision mediump float; uniform sampler2D s; void main() { gl_FragColor = texture2D(s, vec2(0.5, 0.25)); }'); g.bindTexture(g.TEXTURE_2D, g.createTexture()); g.texParameteri(g.TEXTURE_2D, g.TEXTURE_MIN_FILTER, g.NEAREST); 1", "1"),
            ("g.texImage2D(g.TEXTURE_2D, 0, g.RGBA, g.RGBA, g.UNSIGNED_BYTE, k); triangle(g); px(g, 1, 1)", "0,255,0,255"),
            ("g.pixelStorei(g.UNPACK_FLIP_Y_WEBGL, true); g.texImage2D(g.TEXTURE_2D, 0, g.RGBA, g.RGBA, g.UNSIGNED_BYTE, k); triangle(g); px(g, 1, 1)", "0,0,255,255"),
            ("g.texImage2D(g.TEXTURE_2D, 0, g.RGBA, g.RGBA, g.UNSIGNED_BYTE, new ImageData(new Uint8ClampedArray([9, 8, 7, 255]), 1, 1)); triangle(g); px(g, 1, 1)", "9,8,7,255"),
            ("g.getError()", "0"),
        ],
    );
}

#[test]
fn a_context_is_lost_and_comes_back() {
    let mut h = H::open(&[("index.html", PAGE)]);
    check(
        &mut h,
        &[
            ("var g = c.getContext('webgl'), log = []; for (const t of ['lost', 'restored']) c.addEventListener('webglcontext' + t, (e) => log.push(t + g.isContextLost())); var x = g.getExtension('webgl_lose_context'); x.loseContext(); g.isContextLost()", "true"),
        ],
    );
    h.wait_js("log.join()", "losttrue");
    h.js("x.restoreContext()");
    h.wait_js("log.join()", "losttrue,restoredfalse");
    check(
        &mut h,
        &[(
            "g.clearColor(0, 1, 0, 1); g.clear(g.COLOR_BUFFER_BIT); px(g, 1, 1)",
            "0,255,0,255",
        )],
    );
}

#[test]
fn an_endless_drawing_ends() {
    let mut h = H::open(&[("index.html", PAGE)]);
    let slow = "var g = c.getContext('webgl'); var p = program(g, VS, 'precision mediump float; uniform int n; void main() { float a = 0.0; for (int i = 0; i < 1000000000; i++) { a = fract(a + gl_FragCoord.x * 0.1); } gl_FragColor = vec4(a); }'); triangle(g); 1";
    h.js(slow);
    h.wait_js("g.isContextLost()", "true");
}
