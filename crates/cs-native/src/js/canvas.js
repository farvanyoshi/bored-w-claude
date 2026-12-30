// The canvas interfaces for the native engine: HTMLCanvasElement's own
// members, the 2D context and what belongs to it, OffscreenCanvas,
// ImageBitmap and DOMMatrix. Compiled together with dom.js (see `dom_code`
// in mod.rs), which calls `installCanvas` once per page.
//
// The drawing is Rust (canvas/*.rs): `N.canvasParts` hands over objects
// whose members become those of the prototypes here, so `ctx.fillRect` is
// a native function with nothing in between. This file adds what is easier
// said in JavaScript: argument juggling, ImageData, promises.

function installCanvas(N, G, D) {
  "use strict";
  const { I, hidden, define, domError, illegal, EventTarget, Blob } = D;
  const CTX = Symbol("context");
  const KIND = Symbol("kind");
  const OWNER = Symbol("canvas");
  const toBase64 = Function.prototype.call.bind(Uint8Array.prototype.toBase64);
  const need = (args, n, what, verb = "execute ") => {
    if (args.length < n) throw new TypeError("Failed to " + verb + what + ": " + n + " argument" + (n > 1 ? "s" : "") + " required, but only " + args.length + " present.");
  };
  const long = (v, what) => {
    v = +v;
    if (!isFinite(v)) throw new TypeError("Failed to execute " + what + ": Value is not of type 'long'.");
    return Math.trunc(v);
  };
  // move members, enumerable as those of web interfaces are
  const adopt = (proto, from) => {
    for (const k of Reflect.ownKeys(from)) Object.defineProperty(proto, k, { ...Object.getOwnPropertyDescriptor(from, k), enumerable: true });
  };

  // ---------------------------------------------------------- DOMMatrix, DOMPoint

  class DOMPointReadOnly {
    constructor(x = 0, y = 0, z = 0, w = 1) { hidden(this, I, [+x, +y, +z, +w]); }
    static fromPoint(p = {}) { return new this(p.x, p.y, p.z, p.w); }
    matrixTransform(m) { return DOMMatrixReadOnly.fromMatrix(m).transformPoint(this); }
    toJSON() { const [x, y, z, w] = this[I]; return { x, y, z, w }; }
  }
  class DOMPoint extends DOMPointReadOnly {}
  ["x", "y", "z", "w"].forEach((k, i) => {
    Object.defineProperty(DOMPointReadOnly.prototype, k, { get() { return this[I][i]; }, configurable: true, enumerable: true });
    Object.defineProperty(DOMPoint.prototype, k, { get() { return this[I][i]; }, set(v) { this[I][i] = +v; }, configurable: true, enumerable: true });
  });

  // Only what has a 2D meaning: [a, b, c, d, e, f].
  const mul = (p, q) => [
    p[0] * q[0] + p[2] * q[1], p[1] * q[0] + p[3] * q[1],
    p[0] * q[2] + p[2] * q[3], p[1] * q[2] + p[3] * q[3],
    p[0] * q[4] + p[2] * q[5] + p[4], p[1] * q[4] + p[3] * q[5] + p[5],
  ];
  const parseMatrix = (s) => {
    s = String(s).trim();
    if (s === "" || s === "none") return [1, 0, 0, 1, 0, 0];
    const m = /^matrix(3d)?\(([^()]*)\)$/i.exec(s);
    const v = m ? m[2].split(",").map((x) => (x.trim() === "" ? NaN : Number(x))) : [];
    if (!m || v.length !== (m[1] ? 16 : 6) || v.some(isNaN)) throw domError("SyntaxError", "Failed to parse '" + s + "'.");
    return m[1] ? [v[0], v[1], v[4], v[5], v[12], v[13]] : v;
  };
  const matrixInit = (v) => {
    if (v === undefined || v === null) return [1, 0, 0, 1, 0, 0];
    const get = (a, b, d) => { const x = v[a] === undefined ? v[b] : v[a]; return x === undefined ? d : +x; };
    return [get("a", "m11", 1), get("b", "m12", 0), get("c", "m21", 0), get("d", "m22", 1), get("e", "m41", 0), get("f", "m42", 0)];
  };
  const turn = (deg) => {
    const r = (deg * Math.PI) / 180, s = Math.sin(r), c = Math.cos(r);
    return deg % 90 === 0 ? [Math.round(c), Math.round(s), -Math.round(s), Math.round(c), 0, 0] : [c, s, -s, c, 0, 0];
  };
  const around = (m, x, y) => mul(mul([1, 0, 0, 1, x, y], m), [1, 0, 0, 1, -x, -y]);
  const scaling = (x = 1, y = x, z = 1, ox = 0, oy = 0) => around([+x, 0, 0, +y, 0, 0], +ox, +oy);
  const skew = (x, y) => [1, Math.tan((y * Math.PI) / 180), Math.tan((x * Math.PI) / 180), 1, 0, 0];
  const inverse = (m) => {
    const d = m[0] * m[3] - m[1] * m[2];
    if (!d || !isFinite(d)) return [NaN, NaN, NaN, NaN, NaN, NaN];
    return [m[3] / d, -m[1] / d, -m[2] / d, m[0] / d, (m[2] * m[5] - m[3] * m[4]) / d, (m[1] * m[4] - m[0] * m[5]) / d];
  };
  const matrix = (v) => {
    const m = new DOMMatrix();
    m[I] = v;
    return m;
  };
  class DOMMatrixReadOnly {
    constructor(init) {
      let v;
      if (init === undefined) v = [1, 0, 0, 1, 0, 0];
      else if (init !== null && typeof init === "object" && typeof init[Symbol.iterator] === "function") {
        v = [...init].map(Number);
        if (v.length === 16) v = [v[0], v[1], v[4], v[5], v[12], v[13]];
        if (v.length !== 6) throw new TypeError("Failed to construct 'DOMMatrix': The sequence must contain 6 elements for a 2D matrix or 16 elements for a 3D matrix.");
      } else v = parseMatrix(init);
      hidden(this, I, v);
    }
    static fromMatrix(m) {
      const out = new this();
      out[I] = matrixInit(m);
      return out;
    }
    static fromFloat32Array(a) { return new this(a); }
    static fromFloat64Array(a) { return new this(a); }
    get is2D() { return true; }
    get isIdentity() { return this[I].every((v, i) => v === (i === 0 || i === 3 ? 1 : 0)); }
    multiply(m) { return matrix(mul(this[I], matrixInit(m))); }
    translate(x = 0, y = 0) { return matrix(mul(this[I], [1, 0, 0, 1, +x, +y])); }
    scale(...a) { return matrix(mul(this[I], scaling(...a))); }
    scaleNonUniform(x = 1, y = 1) { return matrix(mul(this[I], scaling(x, y))); }
    rotate(x = 0, y, z) { return matrix(mul(this[I], turn(y === undefined && z === undefined ? +x : +z || 0))); }
    rotateFromVector(x = 0, y = 0) { return matrix(mul(this[I], turn((Math.atan2(y, x) * 180) / Math.PI))); }
    skewX(x = 0) { return matrix(mul(this[I], skew(+x, 0))); }
    skewY(y = 0) { return matrix(mul(this[I], skew(0, +y))); }
    flipX() { return matrix(mul(this[I], [-1, 0, 0, 1, 0, 0])); }
    flipY() { return matrix(mul(this[I], [1, 0, 0, -1, 0, 0])); }
    inverse() { return matrix(inverse(this[I])); }
    transformPoint(p = {}) {
      const { x = 0, y = 0, z = 0, w = 1 } = p, m = this[I];
      return new DOMPoint(m[0] * x + m[2] * y + m[4] * w, m[1] * x + m[3] * y + m[5] * w, z, w);
    }
    toFloat64Array() { const m = this[I]; return new Float64Array([m[0], m[1], 0, 0, m[2], m[3], 0, 0, 0, 0, 1, 0, m[4], m[5], 0, 1]); }
    toFloat32Array() { return new Float32Array(this.toFloat64Array()); }
    toString() { return "matrix(" + this[I].join(", ") + ")"; }
    toJSON() {
      const out = {};
      for (const k of ["a", "b", "c", "d", "e", "f", ...Object.keys(CELLS), "is2D", "isIdentity"]) out[k] = this[k];
      return out;
    }
  }
  class DOMMatrix extends DOMMatrixReadOnly {
    multiplySelf(m) { this[I] = mul(this[I], matrixInit(m)); return this; }
    preMultiplySelf(m) { this[I] = mul(matrixInit(m), this[I]); return this; }
    invertSelf() { this[I] = inverse(this[I]); return this; }
    setMatrixValue(s) { this[I] = parseMatrix(s); return this; }
  }
  for (const k of ["translate", "scale", "rotate", "rotateFromVector", "skewX", "skewY"]) {
    define(DOMMatrix.prototype, { [k + "Self"](...a) { this[I] = DOMMatrixReadOnly.prototype[k].apply(this, a)[I]; return this; } });
  }
  // the 4x4 cells: an index into the 2D matrix or a constant
  const CELLS = {
    m11: 0, m12: 1, m13: null, m14: null, m21: 2, m22: 3, m23: null, m24: null,
    m31: null, m32: null, m33: "1", m34: null, m41: 4, m42: 5, m43: null, m44: "1",
  };
  for (const [k, i] of [..."abcdef"].map((k, i) => [k, i]).concat(Object.entries(CELLS))) {
    const get = typeof i === "number" ? function () { return this[I][i]; } : () => +i;
    const set = function (v) { if (typeof i === "number") this[I][i] = +v; };
    Object.defineProperty(DOMMatrixReadOnly.prototype, k, { get, configurable: true, enumerable: true });
    Object.defineProperty(DOMMatrix.prototype, k, { get, set, configurable: true, enumerable: true });
  }

  // ---------------------------------------------------------- ImageData

  const MAX_PIXELS = 1 << 25;
  class ImageData {
    constructor(a, b, c, d) {
      need(arguments, 2, "'ImageData'", "construct ");
      const what = "Failed to construct 'ImageData': ";
      let data = null, w, h;
      if (a instanceof Uint8ClampedArray) {
        data = a;
        w = b >>> 0;
        if (data.length === 0 || data.length % 4) throw domError("InvalidStateError", what + "The input data length is not a multiple of 4.");
        if (!w || (data.length / 4) % w) throw domError("IndexSizeError", what + "The input data length is not a multiple of (4 * width).");
        h = data.length / 4 / w;
        if (c !== undefined && c >>> 0 !== h) throw domError("IndexSizeError", what + "The input data length is not equal to (4 * width * height).");
      } else {
        if (a !== null && typeof a === "object") throw new TypeError(what + "parameter 1 is not of type 'Uint8ClampedArray'.");
        [w, h] = [a >>> 0, b >>> 0];
        if (!w || !h) throw domError("IndexSizeError", what + "The source " + (w ? "height" : "width") + " is zero or not a number.");
        if (w * h > MAX_PIXELS) throw new RangeError(what + "Out of memory at ImageData creation");
        data = new Uint8ClampedArray(w * h * 4);
        d = c;
      }
      const colorSpace = (d && d.colorSpace) || "srgb";
      hidden(this, I, { w, h, colorSpace });
      Object.defineProperty(this, "data", { value: data, enumerable: true, configurable: true });
    }
    get width() { return this[I].w; }
    get height() { return this[I].h; }
    get colorSpace() { return this[I].colorSpace; }
  }

  // ---------------------------------------------------------- the context

  class CanvasGradient { constructor() { illegal(); } }
  class CanvasPattern { constructor() { illegal(); } }
  class TextMetrics { constructor() { illegal(); } }
  // in the order `ctxMeasure` gives them
  [
    "width", "actualBoundingBoxLeft", "actualBoundingBoxRight", "fontBoundingBoxAscent", "fontBoundingBoxDescent",
    "actualBoundingBoxAscent", "actualBoundingBoxDescent", "emHeightAscent", "emHeightDescent", "hangingBaseline",
    "alphabeticBaseline", "ideographicBaseline",
  ].forEach((k, i) => Object.defineProperty(TextMetrics.prototype, k, { get() { return this[I][i]; }, configurable: true, enumerable: true }));

  const parts = N.canvasParts(CanvasGradient.prototype);
  adopt(CanvasGradient.prototype, parts.gradient);
  adopt(CanvasPattern.prototype, parts.pattern);

  class Path2D {
    constructor(from) { return N.path2d(new.target.prototype, N.isPath2D(from) || from === undefined ? from : String(from)); }
  }
  adopt(Path2D.prototype, parts.path);

  const R2D = "'CanvasRenderingContext2D'";
  const extras = {
    get canvas() { return this[OWNER]; },
    getTransform() { return matrix(N.ctxTransform.call(this)); },
    measureText(text) {
      const m = Object.create(TextMetrics.prototype);
      hidden(m, I, arguments.length ? N.ctxMeasure.call(this, text) : N.ctxMeasure.call(this));
      return m;
    },
    createPattern(image, repeat) {
      need(arguments, 2, "'createPattern' on " + R2D);
      return N.ctxPattern(this, CanvasPattern.prototype, image, repeat);
    },
    createImageData(a, b) {
      const what = "'createImageData' on " + R2D;
      need(arguments, 1, what);
      if (a instanceof ImageData) return new ImageData(a.width, a.height);
      if (arguments.length < 2) throw new TypeError("Failed to execute " + what + ": parameter 1 is not of type 'ImageData'.");
      const [w, h] = [Math.abs(long(a, what)), Math.abs(long(b, what))];
      if (!w || !h) throw domError("IndexSizeError", "Failed to execute " + what + ": The source " + (w ? "height" : "width") + " is zero or not a number.");
      return new ImageData(w, h);
    },
    getImageData(x, y, w, h) {
      const what = "'getImageData' on " + R2D;
      need(arguments, 4, what);
      [x, y, w, h] = [long(x, what), long(y, what), long(w, what), long(h, what)];
      if (!w || !h) throw domError("IndexSizeError", "Failed to execute " + what + ": The source " + (w ? "height" : "width") + " is 0.");
      if (w < 0) [x, w] = [x + w, -w];
      if (h < 0) [y, h] = [y + h, -h];
      return new ImageData(N.ctxRead(this, x, y, w, h), w, h);
    },
    putImageData(image, dx, dy, x, y, w, h) {
      const what = "'putImageData' on " + R2D;
      need(arguments, 3, what);
      if (!(image instanceof ImageData)) throw new TypeError("Failed to execute " + what + ": parameter 1 is not of type 'ImageData'.");
      const { w: iw, h: ih } = image[I];
      [dx, dy] = [long(dx, what), long(dy, what)];
      if (arguments.length > 3) [x, y, w, h] = [long(x, what), long(y, what), long(w, what), long(h, what)];
      else [x, y, w, h] = [0, 0, iw, ih];
      if (w < 0) [x, w] = [x + w, -w];
      if (h < 0) [y, h] = [y + h, -h];
      N.ctxWrite(this, image.data, iw, ih, dx, dy, x, y, w, h);
    },
    getContextAttributes() { return { ...this[I] }; },
    isContextLost() { return false; },
    drawFocusIfNeeded() {},
  };
  class CanvasRenderingContext2D { constructor() { illegal(); } }
  class OffscreenCanvasRenderingContext2D { constructor() { illegal(); } }
  for (const C of [CanvasRenderingContext2D, OffscreenCanvasRenderingContext2D]) {
    adopt(C.prototype, parts.ctx);
    adopt(C.prototype, extras);
  }

  // the context of a canvas: the first kind asked for, and always the same one
  const GL = { __proto__: null, webgl: 1, "experimental-webgl": 1, webgl2: 2 };
  const context = (canvas, C, type, options) => {
    type = String(type);
    const kind = type === "2d" ? 0 : GL[type];
    if (kind === undefined) return null;
    if (canvas[CTX]) return canvas[KIND] === kind ? canvas[CTX] : null;
    if (kind) {
      const gl = D.webgl().context(canvas, kind, options);
      if (gl) {
        hidden(canvas, CTX, gl);
        hidden(canvas, KIND, kind);
      }
      return gl;
    }
    const o = Object(options);
    const alpha = o.alpha === undefined ? true : !!o.alpha;
    const ctx = N.ctxOf(C.prototype, canvas, alpha);
    hidden(ctx, OWNER, canvas);
    hidden(ctx, I, { alpha, colorSpace: "srgb", desynchronized: !!o.desynchronized, willReadFrequently: !!o.willReadFrequently });
    hidden(canvas, CTX, ctx);
    hidden(canvas, KIND, 0);
    return ctx;
  };
  const pngBlob = (canvas, what) => {
    const bytes = N.canvasPng(canvas, what);
    return bytes && new Blob([bytes], { type: "image/png" });
  };

  const element = G.HTMLCanvasElement.prototype;
  const TAINTED = " on 'HTMLCanvasElement': Tainted canvases may not be exported.";
  adopt(element, {
    get width() { return N.canvasSize(this)[0]; },
    set width(v) { N.setAttr(this, "width", String(size(v, 300))); },
    get height() { return N.canvasSize(this)[1]; },
    set height(v) { N.setAttr(this, "height", String(size(v, 150))); },
    getContext(type, options) {
      need(arguments, 1, "'getContext' on 'HTMLCanvasElement'");
      return context(this, CanvasRenderingContext2D, type, options);
    },
    toDataURL() {
      const bytes = N.canvasPng(this, "'toDataURL'" + TAINTED);
      return bytes ? "data:image/png;base64," + toBase64(bytes) : "data:,";
    },
    toBlob(callback) {
      need(arguments, 1, "'toBlob' on 'HTMLCanvasElement'");
      if (typeof callback !== "function") throw new TypeError("Failed to execute 'toBlob' on 'HTMLCanvasElement': parameter 1 is not of type 'Function'.");
      const blob = pngBlob(this, "'toBlob'" + TAINTED);
      G.setTimeout(() => callback(blob), 0);
    },
  });
  // a negative size means the default one
  function size(v, fallback) {
    v |= 0;
    return v < 0 ? fallback : v;
  }

  // ---------------------------------------------------------- OffscreenCanvas, ImageBitmap

  const side = (v, name) => {
    v = +v;
    if (!isFinite(v) || v < 0) throw new TypeError("Failed to set the '" + name + "' property on 'OffscreenCanvas': Value is outside the 'unsigned long long' value range.");
    return Math.min(Math.trunc(v), 0xffffffff);
  };
  class OffscreenCanvas extends EventTarget {
    constructor(w, h) {
      need(arguments, 2, "'OffscreenCanvas'", "construct ");
      return N.offscreen(new.target.prototype, side(w, "width"), side(h, "height"));
    }
    get width() { return N.offscreenSize(this)[0]; }
    set width(v) { N.offscreenSize(this, side(v, "width"), this.height); }
    get height() { return N.offscreenSize(this)[1]; }
    set height(v) { N.offscreenSize(this, this.width, side(v, "height")); }
    getContext(type, options) { return context(this, OffscreenCanvasRenderingContext2D, type, options); }
    convertToBlob() {
      return new Promise((resolve) => {
        const blob = pngBlob(this, "'convertToBlob' on 'OffscreenCanvas': Tainted canvases may not be exported.");
        if (!blob) throw domError("IndexSizeError", "The size of the OffscreenCanvas is zero or too large.");
        resolve(blob);
      });
    }
    transferToImageBitmap() {
      if (!this[CTX]) throw domError("InvalidStateError", "Failed to execute 'transferToImageBitmap' on 'OffscreenCanvas': Cannot transfer an ImageBitmap from an OffscreenCanvas with no context");
      return N.bitmapTake(ImageBitmap.prototype, this);
    }
  }
  class ImageBitmap { constructor() { illegal(); } }
  adopt(ImageBitmap.prototype, parts.bitmap);

  // createImageBitmap(image[, sx, sy, sw, sh][, options])
  async function createImageBitmap(image, ...rest) {
    need(arguments, 1, "'createImageBitmap' on 'Window'");
    let rect = null;
    if (rest.length >= 4) {
      rect = rest.splice(0, 4).map((v) => long(v, "'createImageBitmap' on 'Window'"));
      if (!rect[2] || !rect[3]) throw new RangeError("Failed to execute 'createImageBitmap' on 'Window': The crop rect " + (rect[2] ? "height" : "width") + " is 0.");
    }
    const o = Object(rest[0]);
    let args = [image, 0, 0, 0];
    if (image instanceof ImageData) args = [image.data, 1, image.width, image.height];
    else if (image instanceof Blob) args = [N.binaryToBytes(image[I].bin), 2, 0, 0];
    const b = N.bitmapOf(ImageBitmap.prototype, ...args, rect, o.resizeWidth >>> 0, o.resizeHeight >>> 0, o.imageOrientation === "flipY", o.premultiplyAlpha === "none");
    if (!b) throw domError("InvalidStateError", "Failed to execute 'createImageBitmap' on 'Window': The image source has no pixels yet.");
    return b;
  }

  // names, tags and enumerability as web interfaces have them
  const classes = {
    CanvasRenderingContext2D, OffscreenCanvasRenderingContext2D, CanvasGradient, CanvasPattern, TextMetrics, Path2D,
    ImageData, OffscreenCanvas, ImageBitmap, DOMMatrixReadOnly, DOMMatrix, DOMPointReadOnly, DOMPoint,
  };
  for (const [k, C] of Object.entries(classes)) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: k, configurable: true });
  return { ...classes, WebKitCSSMatrix: DOMMatrix, createImageBitmap };
}
