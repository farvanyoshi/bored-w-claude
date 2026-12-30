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

#[test]
fn webgl2_moves_parts_of_pictures() {
    let mut h = H::open(&[("index.html", PAGE)]);
    check(
        &mut h,
        &[
            // a 4 by 4 picture whose pixel at x, y is (x, y, 7, 255)
            ("var g = c.getContext('webgl2'), id = new ImageData(4, 4); for (let i = 0; i < 16; i++) id.data.set([i % 4, i >> 2, 7, 255], i * 4); var T = g.TEXTURE_2D, C = [g.RGBA, g.UNSIGNED_BYTE]; var show = (t) => { g.bindFramebuffer(g.FRAMEBUFFER, g.createFramebuffer()); g.framebufferTexture2D(g.FRAMEBUFFER, g.COLOR_ATTACHMENT0, T, t, 0); }; var tex = (f) => { const t = g.createTexture(); g.bindTexture(T, t); f(); show(t); return t; }; 1", "1"),
            ("g.pixelStorei(g.UNPACK_SKIP_PIXELS, 1); g.pixelStorei(g.UNPACK_SKIP_ROWS, 2); var t = tex(() => g.texImage2D(T, 0, g.RGBA, 2, 2, 0, ...C, id)); [px(g, 0, 0), px(g, 1, 1)].join(' ')", "1,2,7,255 2,3,7,255"),
            // the same from a buffer
            ("g.pixelStorei(g.UNPACK_ROW_LENGTH, 4); g.bindBuffer(g.PIXEL_UNPACK_BUFFER, g.createBuffer()); g.bufferData(g.PIXEL_UNPACK_BUFFER, id.data, g.STATIC_DRAW); tex(() => g.texImage2D(T, 0, g.RGBA, 2, 2, 0, ...C, 0)); [px(g, 0, 0), px(g, 1, 1)].join(' ')", "1,2,7,255 2,3,7,255"),
            // one that is too short changes nothing
            ("g.texSubImage2D(T, 0, 0, 0, 2, 2, ...C, 16); [g.getError() === g.INVALID_OPERATION, px(g, 0, 0)].join(' ')", "true 1,2,7,255"),
            ("g.bindBuffer(g.PIXEL_UNPACK_BUFFER, null); for (const n of ['SKIP_PIXELS', 'SKIP_ROWS', 'ROW_LENGTH']) g.pixelStorei(g['UNPACK_' + n], 0); var t = tex(() => g.texImage2D(T, 0, ...C.slice(0, 1), ...C, id)); px(g, 3, 3)", "3,3,7,255"),
            // pixels outside of the picture stay as they were
            ("var b = new Uint8Array(16).fill(1); g.readPixels(3, 3, 2, 2, ...C, b); b.join()", "3,3,7,255,1,1,1,1,1,1,1,1,1,1,1,1"),
            ("g.pixelStorei(g.PACK_ROW_LENGTH, 3); b = new Uint8Array(24); g.readPixels(0, 0, 2, 2, ...C, b); b.join()", "0,0,7,255,1,0,7,255,0,0,0,0,0,1,7,255,1,1,7,255,0,0,0,0"),
            ("g.readPixels(0, 0, 3, 3, ...C, b); [g.getError() === g.INVALID_OPERATION, b[4]].join()", "true,1"),
            ("g.pixelStorei(g.PACK_ROW_LENGTH, 0); g.bindBuffer(g.PIXEL_PACK_BUFFER, g.createBuffer()); g.bufferData(g.PIXEL_PACK_BUFFER, 8, g.STREAM_READ); g.readPixels(2, 1, 1, 1, ...C, 4); b = new Uint8Array(8); g.getBufferSubData(g.PIXEL_PACK_BUFFER, 0, b); g.bindBuffer(g.PIXEL_PACK_BUFFER, null); b.join()", "0,0,0,0,2,1,7,255"),
            ("g.bindFramebuffer(g.DRAW_FRAMEBUFFER, null); g.blitFramebuffer(0, 0, 4, 4, 0, 0, 40, 30, g.COLOR_BUFFER_BIT, g.NEAREST); g.bindFramebuffer(g.FRAMEBUFFER, null); [px(g, 0, 0), px(g, 39, 29)].join(' ')", "0,0,7,255 3,3,7,255"),
            ("g.getError()", "0"),
        ],
    );
}

#[test]
fn webgl2_keeps_what_a_shader_works_out() {
    let mut h = H::open(&[("index.html", PAGE)]);
    check(
        &mut h,
        &[
            ("var g = c.getContext('webgl2'), p = g.createProgram(); g.attachShader(p, shader(g, g.VERTEX_SHADER, '#version 300 es\\nin float a; out float twice; flat out int id; void main() { switch (gl_VertexID) { case 0: break; int k; default: k = 5; id = gl_VertexID + k; } twice = a * 2.0; gl_Position = vec4(0); }')); g.attachShader(p, shader(g, g.FRAGMENT_SHADER, '#version 300 es\\nprecision mediump float; out vec4 c; void main() { c = vec4(1); }')); g.transformFeedbackVaryings(p, ['twice', 'id'], g.INTERLEAVED_ATTRIBS); g.linkProgram(p); g.useProgram(p); g.getProgramParameter(p, g.LINK_STATUS)", "true"),
            ("g.bindBuffer(g.ARRAY_BUFFER, g.createBuffer()); g.bufferData(g.ARRAY_BUFFER, new Float32Array([1, 2, 3]), g.STATIC_DRAW); g.enableVertexAttribArray(0); g.vertexAttribPointer(0, 1, g.FLOAT, false, 0, 0); var o = g.createBuffer(); g.bindBufferBase(g.TRANSFORM_FEEDBACK_BUFFER, 0, o); g.bufferData(g.TRANSFORM_FEEDBACK_BUFFER, 24, g.STREAM_READ); 1", "1"),
            ("g.enable(g.RASTERIZER_DISCARD); g.beginTransformFeedback(g.POINTS); g.drawArrays(g.POINTS, 0, 3); g.endTransformFeedback(); var f = new Float32Array(6); g.getBufferSubData(g.TRANSFORM_FEEDBACK_BUFFER, 0, f); [f[0], f[2], f[4], ...new Int32Array(f.buffer).filter((_, i) => i & 1)].join()", "2,4,6,0,6,7"),
            ("g.getError()", "0"),
            // more than the buffer holds is refused
            ("g.beginTransformFeedback(g.POINTS); g.drawArrays(g.POINTS, 0, 3); g.drawArrays(g.POINTS, 0, 1); g.endTransformFeedback(); g.getError() === g.INVALID_OPERATION", "true"),
        ],
    );
}

#[test]
fn webgl_reads_bitmaps_as_they_were_made() {
    let mut h = H::open(&[("index.html", PAGE)]);
    h.js("var g = c.getContext('webgl'), id = new ImageData(new Uint8ClampedArray([200, 100, 50, 128]), 1, 1), got = []; var up = (b, f = g.RGBA) => { const t = g.createTexture(); g.bindTexture(g.TEXTURE_2D, t); g.texImage2D(g.TEXTURE_2D, 0, f, f, g.UNSIGNED_BYTE, b); g.bindFramebuffer(g.FRAMEBUFFER, g.createFramebuffer()); g.framebufferTexture2D(g.FRAMEBUFFER, g.COLOR_ATTACHMENT0, g.TEXTURE_2D, t, 0); return px(g, 0, 0); }; (async () => { const straight = await createImageBitmap(id, { premultiplyAlpha: 'none' }); got.push(up(straight), up(await createImageBitmap(straight, { premultiplyAlpha: 'none' })), up(await createImageBitmap(id, { premultiplyAlpha: 'premultiply' }))); })()");
    h.wait_js(
        "got.join(' ')",
        "200,100,50,128 200,100,50,128 100,50,25,128",
    );
    check(&mut h, &[("g.getError()", "0")]);
}

#[test]
fn a_kept_webgl_picture_stays() {
    let mut h = H::open(&[("index.html", PAGE)]);
    let red = "g.clearColor(1, 0, 0, 1); g.clear(g.COLOR_BUFFER_BIT); copy(c, 1, 1)";
    h.js("var g = c.getContext('webgl', { preserveDrawingBuffer: true })");
    check(&mut h, &[(red, "255,0,0,255")]);
    h.js("var n = 0; requestAnimationFrame(() => requestAnimationFrame(() => n = 1))");
    h.wait_js("n", "1");
    check(&mut h, &[("copy(c, 1, 1)", "255,0,0,255")]);
}

#[test]
fn webgl_says_what_is_wrong() {
    let mut h = H::open(&[("index.html", PAGE)]);
    check(
        &mut h,
        &[
            ("var g = c.getContext('webgl'), p = program(g, VS, FS); var why = (f) => { f(); const e = g.getError(); for (const k in g) if (g[k] === e && k !== 'NO_ERROR' && k.startsWith('INVALID')) return k; return e; }; 1", "1"),
            ("why(() => { g.enableVertexAttribArray(0); g.drawArrays(g.TRIANGLES, 0, 3); })", "INVALID_OPERATION"),
            ("why(() => triangle(g))", "0"),
            ("why(() => g.drawArrays(g.TRIANGLES, -1, 3))", "INVALID_VALUE"),
            ("why(() => g.drawArrays(99, 0, 3))", "INVALID_ENUM"),
            ("why(() => g.uniform1f(g.getUniformLocation(p, 'c'), 1))", "INVALID_OPERATION"),
            ("why(() => g.texImage2D(g.TEXTURE_2D, 0, g.RGBA, 1, 1, 0, g.RGBA, g.UNSIGNED_BYTE, null))", "INVALID_OPERATION"),
            ("try { g.bindBuffer(g.ARRAY_BUFFER) } catch (e) { e.name }", "TypeError"),
            ("try { g.bindBuffer(g.ARRAY_BUFFER, {}) } catch (e) { e.name }", "TypeError"),
            // an object of another context
            ("var o = document.createElement('canvas').getContext('webgl'); why(() => g.bindBuffer(g.ARRAY_BUFFER, o.createBuffer()))", "INVALID_OPERATION"),
            ("var b = g.createBuffer(); g.deleteBuffer(b); why(() => g.bindBuffer(g.ARRAY_BUFFER, b))", "INVALID_OPERATION"),
        ],
    );
}

#[test]
fn names_of_newer_shaders_are_free_in_old_ones() {
    let mut h = H::open(&[("index.html", PAGE)]);
    check(
        &mut h,
        &[
            ("var g = c.getContext('webgl'); var ok = (src) => g.getShaderParameter(shader(g, g.VERTEX_SHADER, src), g.COMPILE_STATUS); ['uint', 'layout', 'smooth', 'mat2x2', 'sampler3D', 'texture', 'a__b'].filter((n) => !ok(`float ${n}(float x) { return x; } void main() { gl_Position = vec4(${n}(1.0)); }`)).join()", ""),
            ("['int;', 'int, a;', '// a \\\\\\n not code', 'void f() { float; }'].filter((s) => !ok(s + '\\nvoid main() { gl_Position = vec4(1); }')).join()", ""),
            ("['switch', 'gl_x', 'webgl_x', 'enum'].filter((n) => ok(`float ${n}; void main() { gl_Position = vec4(1); }`)).join()", ""),
        ],
    );
}
