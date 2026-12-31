// fetch, XMLHttpRequest and the body types (Blob, FormData, …) for the
// native engine. Compiled
// together with dom.js (see `dom_code` in mod.rs), which calls
// `installNet` once per page with the primitives `N`, the global `G` and
// the dom.js internals it needs (`D`). Pages can reach neither.
//
// The rules of the web (same-origin policy, CORS, preflights, redirects,
// which headers a script may set or read) are enforced in Rust
// (crates/cs-native/src/fetch.rs and cors.rs), never here: this file only
// shapes the API. Bodies travel as "binary strings", one UTF-16 unit per
// byte; `arrayBuffer()` and friends turn them into ArrayBuffers and
// Uint8Arrays at the edge.

function installNet(N, G, D) {
  "use strict";
  const { I, hidden, define, domError, illegal, fire, Event, FormDataEvent, ProgressEvent, EventTarget, defineHandlers, URL, URLSearchParams, streams } = D;

  // ---------------------------------------------------------- Headers

  // largest body put together for a script (as in fetch.rs)
  const MAX_BODY = 64 * 1024 * 1024;
  const TOKEN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
  // headers the browser controls (the engine drops them too)
  const FORBIDDEN = new Set([
    "accept-charset", "accept-encoding", "access-control-request-headers", "access-control-request-method", "connection",
    "content-length", "cookie", "cookie2", "date", "dnt", "expect", "host", "keep-alive", "origin", "referer", "set-cookie",
    "te", "trailer", "transfer-encoding", "upgrade", "user-agent", "via",
  ]);
  const forbidden = (n, v) => FORBIDDEN.has(n) || n.startsWith("proxy-") || n.startsWith("sec-") ||
    (METHOD_OVERRIDE.has(n) && v.split(",").some((m) => /^(connect|trace|track)$/i.test(m.replace(/^[\t ]+|[\t ]+$/g, ""))));
  // these may not name a forbidden method
  const METHOD_OVERRIDE = new Set(["x-http-method", "x-http-method-override", "x-method-override"]);
  const headerName = (name) => {
    name = String(name);
    if (!TOKEN.test(name)) throw new TypeError("Invalid header name: '" + name + "'");
    return name.toLowerCase();
  };
  const headerValue = (v) => {
    v = String(v).replace(/^[\t\n\r ]+|[\t\n\r ]+$/g, "");
    if (/[^\u0001-\u0009\u000b\u000c\u000e-\u00ff]/.test(v)) throw new TypeError("Invalid header value");
    return v;
  };
  // may `name` be changed? (throws for immutable headers)
  const writable = (s, name, value = "") => {
    if (s.guard === "immutable") throw new TypeError("Headers are immutable");
    return !(s.guard === "request" && forbidden(name, value));
  };
  const appendHeader = (h, name, value) => {
    name = headerName(name);
    value = headerValue(value);
    if (writable(h[I], name, value)) h[I].list.push([name, value]);
  };
  const fillHeaders = (h, init) => {
    if (init instanceof Headers) {
      for (const [k, v] of init[I].list) appendHeader(h, k, v);
    } else if (init !== null && typeof init === "object" && typeof init[Symbol.iterator] === "function") {
      for (const pair of init) {
        const p = [...pair];
        if (p.length !== 2) throw new TypeError("Failed to construct 'Headers': Invalid value");
        appendHeader(h, p[0], p[1]);
      }
    } else if (init !== null && typeof init === "object") {
      for (const k of Object.keys(init)) appendHeader(h, k, init[k]);
    } else {
      throw new TypeError("Failed to construct 'Headers': The provided value is not of type '(record or sequence)'.");
    }
  };
  // sorted by name, values of one name joined (Set-Cookie stays separate)
  const sortedHeaders = (h) => {
    const names = [...new Set(h[I].list.map((x) => x[0]))].sort();
    const out = [];
    for (const n of names) {
      const values = h[I].list.filter((x) => x[0] === n).map((x) => x[1]);
      if (n === "set-cookie") for (const v of values) out.push([n, v]);
      else out.push([n, values.join(", ")]);
    }
    return out;
  };

  class Headers {
    constructor(init) {
      hidden(this, I, { list: [], guard: "none" });
      if (init !== undefined) fillHeaders(this, init);
    }
    append(name, value) { appendHeader(this, name, value); }
    delete(name) {
      name = headerName(name);
      const s = this[I];
      if (writable(s, name)) s.list = s.list.filter((h) => h[0] !== name);
    }
    get(name) {
      name = headerName(name);
      const values = this[I].list.filter((h) => h[0] === name).map((h) => h[1]);
      return values.length ? values.join(", ") : null;
    }
    getSetCookie() { return this[I].list.filter((h) => h[0] === "set-cookie").map((h) => h[1]); }
    has(name) {
      name = headerName(name);
      return this[I].list.some((h) => h[0] === name);
    }
    set(name, value) {
      name = headerName(name);
      value = headerValue(value);
      const s = this[I];
      if (!writable(s, name, value)) return;
      const i = s.list.findIndex((h) => h[0] === name);
      if (i < 0) s.list.push([name, value]);
      else {
        s.list[i][1] = value;
        s.list = s.list.filter((h, j) => j === i || h[0] !== name);
      }
    }
    forEach(cb, thisArg) {
      for (const [k, v] of sortedHeaders(this)) cb.call(thisArg, v, k, this);
    }
    entries() { return sortedHeaders(this)[Symbol.iterator](); }
    keys() { return sortedHeaders(this).map((h) => h[0])[Symbol.iterator](); }
    values() { return sortedHeaders(this).map((h) => h[1])[Symbol.iterator](); }
    [Symbol.iterator]() { return this.entries(); }
  }
  const guarded = (init, guard) => {
    const h = new Headers();
    h[I].guard = guard === "immutable" ? "none" : guard;
    if (init !== undefined && init !== null) fillHeaders(h, init);
    h[I].guard = guard;
    return h;
  };

  // ---------------------------------------------------------- bodies

  // Blob and File hold their bytes as a binary string.
  class Blob {
    constructor(parts = undefined, options = undefined) {
      const items = [];
      if (parts !== undefined) {
        if (parts === null || typeof parts !== "object" || typeof parts[Symbol.iterator] !== "function") {
          throw new TypeError("Failed to construct 'Blob': The provided value cannot be converted to a sequence.");
        }
        for (const p of parts) items.push(p instanceof Blob ? [p[I].bin] : [N.bufferToBinary(p) ?? String(p), !ArrayBuffer.isView(p) && !(p instanceof ArrayBuffer)]);
      }
      options = options === undefined || options === null ? {} : options;
      if (typeof options !== "object" && typeof options !== "function") throw new TypeError("Failed to construct 'Blob': The provided value is not of type 'BlobPropertyBag'.");
      const endings = options.endings === undefined ? "transparent" : String(options.endings);
      if (endings !== "transparent" && endings !== "native") throw new TypeError("Failed to construct 'Blob': The provided value '" + endings + "' is not a valid enum value of type EndingType.");
      let type = options.type === undefined ? "" : String(options.type);
      const bin = items.map(([b, text]) => (text ? N.utf8Encode(endings === "native" ? b.replace(/\r\n?/g, "\n") : b) : b)).join("");
      type = /[^ -~]/.test(type) ? "" : type.toLowerCase();
      hidden(this, I, { bin, type });
    }
    get size() { return this[I].bin.length; }
    get type() { return this[I].type; }
    slice(start, end, type) {
      const n = this[I].bin.length;
      const at = (v, fallback) => {
        if (v === undefined) return fallback;
        // ([Clamp]: to the nearest, halves to the even one)
        v = +v || 0;
        const r = Math.round(v);
        v = r - v === 0.5 && r % 2 !== 0 ? r - 1 : r;
        return v < 0 ? Math.max(n + v, 0) : Math.min(v, n);
      };
      const a = at(start, 0), b = at(end, n);
      const out = new Blob([], { type: type === undefined ? "" : type });
      out[I].bin = this[I].bin.slice(a, Math.max(a, b));
      return out;
    }
    text() { return Promise.resolve(N.utf8Decode(this[I].bin)); }
    arrayBuffer() { return Promise.resolve(N.binaryToBuffer(this[I].bin)); }
    bytes() { return Promise.resolve(N.binaryToBytes(this[I].bin)); }
    stream() { return binaryStream(this[I].bin); }
  }
  // a byte stream of a binary string
  const binaryStream = (bin) => {
    let at = 0;
    return streams().byteSource((push, close) => {
      if (at >= bin.length) close();
      else push(N.binaryToBytes(bin.slice(at, (at += 65536))));
      return Promise.resolve();
    }, () => Promise.resolve());
  };
  const blobOf = (bin, type) => {
    const b = new Blob([], { type });
    b[I].bin = bin;
    return b;
  };
  class File extends Blob {
    constructor(parts, name, options) {
      if (arguments.length < 2) throw new TypeError("Failed to construct 'File': 2 arguments required, but only " + arguments.length + " present.");
      super(parts, options);
      this[I].name = String(name);
      this[I].lastModified = options && options.lastModified !== undefined ? Math.trunc(+options.lastModified) || 0 : Date.now();
    }
    get name() { return this[I].name; }
    get lastModified() { return this[I].lastModified; }
    get webkitRelativePath() { return this[I].path || ""; }
  }
  // one the user gave the page
  const makeFile = ([name, type, lastModified, bin, path]) => {
    const f = new File([], name, { type, lastModified });
    f[I].bin = bin;
    f[I].path = path;
    return f;
  };

  // FormData: a list of [name, string | File].
  const formEntry = (name, value, filename) => {
    name = String(name);
    if (!(value instanceof Blob)) return [name, String(value)];
    if (!(value instanceof File) || filename !== undefined) {
      const f = new File([], filename !== undefined ? String(filename) : value instanceof File ? value.name : "blob", { type: value.type });
      f[I].bin = value[I].bin;
      value = f;
    }
    return [name, value];
  };
  // forms whose entry list is being built
  const listing = new Set();
  class FormData {
    constructor(form, submitter) {
      hidden(this, I, []);
      if (form === undefined || form === null) return;
      if (!(form instanceof G.HTMLFormElement)) throw new TypeError("Failed to construct 'FormData': parameter 1 is not of type 'HTMLFormElement'.");
      if (listing.has(form)) throw domError("InvalidStateError", "Failed to construct 'FormData': The form is constructing entry list.");
      for (const [k, v] of N.formEntries(form, submitter === undefined ? null : submitter)) this[I].push([k, typeof v === "string" ? v : makeFile(v)]);
      listing.add(form);
      try {
        fire(form, new FormDataEvent("formdata", { formData: this, bubbles: true }));
      } finally {
        listing.delete(form);
      }
    }
    append(name, value, filename) { this[I].push(formEntry(name, value, filename)); }
    delete(name) {
      name = String(name);
      const list = this[I];
      for (let i = list.length - 1; i >= 0; i--) if (list[i][0] === name) list.splice(i, 1);
    }
    get(name) {
      name = String(name);
      const e = this[I].find((x) => x[0] === name);
      return e ? e[1] : null;
    }
    getAll(name) {
      name = String(name);
      return this[I].filter((x) => x[0] === name).map((x) => x[1]);
    }
    has(name) {
      name = String(name);
      return this[I].some((x) => x[0] === name);
    }
    set(name, value, filename) {
      const e = formEntry(name, value, filename);
      const list = this[I];
      const i = list.findIndex((x) => x[0] === e[0]);
      if (i < 0) return void list.push(e);
      list[i] = e;
      for (let j = list.length - 1; j > i; j--) if (list[j][0] === e[0]) list.splice(j, 1);
    }
    forEach(cb, thisArg) {
      for (const [k, v] of this[I]) cb.call(thisArg, v, k, this);
    }
    entries() { return this[I].map((x) => [x[0], x[1]])[Symbol.iterator](); }
    keys() { return this[I].map((x) => x[0])[Symbol.iterator](); }
    values() { return this[I].map((x) => x[1])[Symbol.iterator](); }
    [Symbol.iterator]() { return this.entries(); }
  }

  // multipart/form-data, working on binary strings
  const crlf = (s) => String(s).replace(/\r\n|\r|\n/g, "\r\n");
  const multipartName = (s) => N.utf8Encode(crlf(s)).replace(/\r/g, "%0D").replace(/\n/g, "%0A").replace(/"/g, "%22");
  const encodeMultipart = (fd) => {
    const boundary = "----cellsurfFormBoundary" + Math.random().toString(36).slice(2) + Math.random().toString(36).slice(2);
    let out = "";
    for (const [name, value] of fd[I]) {
      out += "--" + boundary + '\r\nContent-Disposition: form-data; name="' + multipartName(name) + '"';
      if (value instanceof Blob) {
        out += '; filename="' + multipartName(value.name) + '"\r\nContent-Type: ' + (value.type || "application/octet-stream") + "\r\n\r\n" + value[I].bin + "\r\n";
      } else {
        out += "\r\n\r\n" + N.utf8Encode(crlf(value)) + "\r\n";
      }
    }
    return [out + "--" + boundary + "--\r\n", "multipart/form-data; boundary=" + boundary];
  };
  const badForm = () => new TypeError("Failed to parse the body as FormData");
  const decodeMultipart = (bin, contentType) => {
    const m = /boundary=(?:"([^"]+)"|([^;]+))/i.exec(contentType);
    if (!m) throw badForm();
    const boundary = "--" + (m[1] || m[2]).trim();
    const text = (s) => N.utf8Decode(s.replace(/%0D/gi, "\r").replace(/%0A/gi, "\n").replace(/%22/g, '"'));
    const fd = new FormData();
    let pos = bin.indexOf(boundary);
    if (pos < 0) throw badForm();
    for (let parts = 0; parts < 10000; parts++) {
      pos += boundary.length;
      if (bin.startsWith("--", pos)) return fd;
      const headEnd = bin.indexOf("\r\n\r\n", pos);
      if (headEnd < 0) throw badForm();
      const next = bin.indexOf("\r\n" + boundary, headEnd + 2);
      if (next < 0) throw badForm();
      const head = bin.slice(pos, headEnd);
      const body = bin.slice(headEnd + 4, Math.max(next, headEnd + 4));
      const disposition = /content-disposition:[^\r\n]*/i.exec(head);
      const name = disposition && /[;\s]name="([^"]*)"/i.exec(disposition[0]);
      if (!name) throw badForm();
      const filename = /[;\s]filename="([^"]*)"/i.exec(disposition[0]);
      if (filename) {
        const type = /content-type:[ \t]*([^\r\n]*)/i.exec(head);
        const f = new File([], text(filename[1]), { type: type ? type[1].trim() : "" });
        f[I].bin = body;
        fd[I].push([text(name[1]), f]);
      } else {
        fd[I].push([text(name[1]), N.utf8Decode(body)]);
      }
      pos = next + 2;
    }
    throw badForm();
  };

  // A body is read at most once. It is one of
  // * `{ bin }`: a binary string, or null for no body;
  // * `{ net }`: a response still arriving (see "response bodies");
  // * `{ stream }`: a stream, the page's own or one made from the above
  //   when the page asked for `body`.
  const BODY = Symbol("body");
  // BodyInit -> [body, default Content-Type or null]
  const extractBody = (body) => {
    if (body === undefined || body === null) return [{ bin: null }, null];
    if (body instanceof Blob) return [{ bin: body[I].bin }, body.type || null];
    if (body instanceof FormData) {
      const [bin, type] = encodeMultipart(body);
      return [{ bin }, type];
    }
    if (body instanceof URLSearchParams) return [{ bin: N.utf8Encode(String(body)) }, "application/x-www-form-urlencoded;charset=UTF-8"];
    const raw = N.bufferToBinary(body);
    if (raw !== undefined) return [{ bin: raw }, null];
    // (a page without streams has none to pass)
    if (typeof body === "object" && streams.used() && streams().isStream(body)) {
      if (streams().locked(body) || streams().disturbed(body)) throw new TypeError("The body stream is locked or was already read");
      return [{ stream: body }, null];
    }
    return [{ bin: N.utf8Encode(String(body)) }, "text/plain;charset=UTF-8"];
  };
  const isNull = (b) => b.bin === null;
  const isUsed = (b) => !!b.used || (!!b.stream && streams().disturbed(b.stream));
  const unusable = (b) => isUsed(b) || (!!b.stream && streams().locked(b.stream));
  const bodyStream = (b) => {
    if (b.stream) return b.stream;
    if (isNull(b)) return null;
    b.stream = b.net ? netStream(b.net) : binaryStream(b.bin);
    // read before anyone asked for the stream
    if (b.used) streams().spend(b.stream);
    b.bin = b.net = undefined;
    return b.stream;
  };
  // the bytes of a body, as a promise for a binary string
  const readBody = (b) => {
    b.used = true;
    if (b.net) return netCollect(b.net);
    if (!b.stream) return Promise.resolve(b.bin === null ? "" : b.bin);
    const parts = [];
    let size = 0;
    return streams().drain(b.stream, (chunk) => {
      if (!(chunk instanceof Uint8Array)) throw new TypeError("The body stream gave a chunk that is not a Uint8Array");
      size += chunk.length;
      if (size > MAX_BODY) throw new TypeError("The body is too large");
      parts.push(N.bufferToBinary(chunk));
    }).then(() => parts.join(""));
  };
  const consume = (o) => {
    const b = o[BODY];
    if (unusable(b)) return Promise.reject(new TypeError("Failed to read the body: body stream already read"));
    if (isNull(b)) return Promise.resolve("");
    return readBody(b);
  };
  // split a body for clone(): both halves can be read
  const cloneBody = (b) => {
    if (!b.net && !b.stream) return { bin: b.bin };
    const [one, two] = streams().tee(bodyStream(b), D.clone);
    b.stream = one;
    return { stream: two };
  };
  const contentType = (o) => o[I].headers.get("content-type") || "";
  const bodyMixin = {
    get body() { return bodyStream(this[BODY]); },
    get bodyUsed() { return isUsed(this[BODY]); },
    text() { return consume(this).then((bin) => N.utf8Decode(bin)); },
    json() { return consume(this).then((bin) => JSON.parse(N.utf8Decode(bin))); },
    arrayBuffer() { return consume(this).then((bin) => N.binaryToBuffer(bin)); },
    bytes() { return consume(this).then((bin) => N.binaryToBytes(bin)); },
    blob() {
      const type = contentType(this);
      return consume(this).then((bin) => blobOf(bin, type));
    },
    formData() {
      const type = contentType(this);
      return consume(this).then((bin) => {
        const essence = type.split(";")[0].trim().toLowerCase();
        if (essence === "multipart/form-data") return decodeMultipart(bin, type);
        if (essence !== "application/x-www-form-urlencoded") throw badForm();
        const fd = new FormData();
        for (const [k, v] of new URLSearchParams(N.utf8Decode(bin))) fd.append(k, v);
        return fd;
      });
    },
  };

  // ---------------------------------------------------------- text codecs, FileReader

  class TextEncoder {
    get encoding() { return "utf-8"; }
    encode(s) {
      return N.binaryToBytes(N.utf8Encode(s === undefined ? "" : String(s)));
    }
    encodeInto(s, to) {
      s = String(s);
      if (!(to instanceof Uint8Array)) throw new TypeError("Failed to execute 'encodeInto' on 'TextEncoder': parameter 2 is not of type 'Uint8Array'.");
      // no unit takes less than one byte
      let bytes = this.encode(s.slice(0, to.length + 1));
      let n = Math.min(bytes.length, to.length);
      while (n < bytes.length && (bytes[n] & 0xc0) === 0x80) n--;
      if (n < bytes.length) bytes = bytes.subarray(0, n);
      to.set(bytes);
      let read = 0;
      for (const b of bytes) if ((b & 0xc0) !== 0x80) read += b >= 0xf0 ? 2 : 1;
      return { read, written: n };
    }
  }
  const LABELS = {};
  for (const [enc, labels] of [
    ["utf-8", "unicode-1-1-utf-8 unicode11utf8 unicode20utf8 utf-8 utf8 x-unicode20utf8"],
    ["utf-16le", "csunicode iso-10646-ucs-2 ucs-2 unicode unicodefeff utf-16 utf-16le"],
    ["utf-16be", "unicodefffe utf-16be"],
    ["windows-1252", "ansi_x3.4-1968 ascii cp1252 cp819 csisolatin1 ibm819 iso-8859-1 iso-ir-100 iso8859-1 iso88591 iso_8859-1 iso_8859-1:1987 l1 latin1 us-ascii windows-1252 x-cp1252"],
  ]) for (const l of labels.split(" ")) LABELS[l] = enc;
  class TextDecoder {
    constructor(label, options) {
      const enc = LABELS[label === undefined ? "utf-8" : String(label).replace(/^[\t\n\f\r ]+|[\t\n\f\r ]+$/g, "").toLowerCase()];
      if (!enc) throw new RangeError("Failed to construct 'TextDecoder': The encoding label provided ('" + label + "') is invalid.");
      // `rest`: the bytes of a character cut off by the end of a chunk
      hidden(this, I, { enc, fatal: !!(options && options.fatal), ignoreBOM: !!(options && options.ignoreBOM), rest: "", started: false });
    }
    get encoding() { return this[I].enc; }
    get fatal() { return this[I].fatal; }
    get ignoreBOM() { return this[I].ignoreBOM; }
    decode(input, options) {
      const s = this[I];
      const more = !!(options && options.stream);
      let bin = "";
      if (input !== undefined) {
        bin = N.bufferToBinary(input);
        if (bin === undefined) throw new TypeError("Failed to execute 'decode' on 'TextDecoder': The provided value is not of type '(ArrayBuffer or ArrayBufferView)'.");
      }
      if (s.rest) bin = s.rest + bin;
      const out = N.decodeChunk(bin, s.enc, more, s.fatal, s.ignoreBOM || s.started);
      s.rest = more && out ? bin.slice(bin.length - out[1]) : "";
      s.started = more && !!out && (s.started || bin.length > out[1]);
      if (!out) throw new TypeError("Failed to execute 'decode' on 'TextDecoder': The encoded data was not valid.");
      return out[0];
    }
  }

  class FileReader extends EventTarget {
    constructor() {
      super();
      hidden(this, I, { state: 0, result: null, error: null, run: 0 });
    }
    get readyState() { return this[I].state; }
    get result() { return this[I].result; }
    get error() { return this[I].error; }
    readAsText(blob, label) { readBlob(this, blob, (bin) => N.decodeText(bin, "text/plain;charset=" + (label === undefined ? "utf-8" : String(label)))); }
    readAsDataURL(blob) { readBlob(this, blob, (bin) => "data:" + (blob.type || "application/octet-stream") + ";base64," + G.btoa(bin)); }
    readAsBinaryString(blob) { readBlob(this, blob, (bin) => bin); }
    readAsArrayBuffer(blob) { readBlob(this, blob, (bin) => N.binaryToBuffer(bin)); }
    abort() {
      const s = this[I];
      if (s.state !== 1) return;
      s.run++;
      s.state = 2;
      s.result = null;
      fire(this, new ProgressEvent("abort"));
      fire(this, new ProgressEvent("loadend"));
    }
  }
  const readBlob = (reader, blob, convert) => {
    if (!(blob instanceof Blob)) throw new TypeError("Failed to execute 'read' on 'FileReader': parameter 1 is not of type 'Blob'.");
    const s = reader[I];
    if (s.state === 1) throw domError("InvalidStateError", "The FileReader is busy reading blobs.");
    s.state = 1;
    s.result = null;
    s.error = null;
    const run = ++s.run;
    const bin = blob[I].bin;
    G.setTimeout(() => {
      if (s.run !== run) return;
      fire(reader, new ProgressEvent("loadstart"));
      s.result = convert(bin);
      s.state = 2;
      const size = { lengthComputable: true, loaded: bin.length, total: bin.length };
      fire(reader, new ProgressEvent("progress", size));
      fire(reader, new ProgressEvent("load", size));
      fire(reader, new ProgressEvent("loadend", size));
    }, 0);
  };
  for (const C of [FileReader, FileReader.prototype]) Object.assign(C, { EMPTY: 0, LOADING: 1, DONE: 2 });
  defineHandlers(FileReader.prototype, ["loadstart", "progress", "load", "abort", "error", "loadend"]);

  // ---------------------------------------------------------- Request

  const METHODS = ["DELETE", "GET", "HEAD", "OPTIONS", "POST", "PUT", "PATCH"];
  const oneOf = (v, allowed, what) => {
    v = String(v);
    if (!allowed.includes(v)) throw new TypeError("Failed to construct 'Request': The provided value '" + v + "' is not a valid enum value of type " + what + ".");
    return v;
  };

  const REFERRER_POLICIES = ["", "no-referrer", "no-referrer-when-downgrade", "same-origin", "origin", "strict-origin", "origin-when-cross-origin", "strict-origin-when-cross-origin", "unsafe-url"];

  class Request {
    constructor(input, init) {
      init = init === undefined || init === null ? {} : init;
      let s;
      let body = [{ bin: null }, null];
      if (input instanceof Request) {
        if (unusable(input[BODY]) && !(init.body !== undefined && init.body !== null)) throw new TypeError("Failed to construct 'Request': Cannot construct a Request with a Request object that has already been used.");
        s = Object.assign({}, input[I]);
        s.headers = guarded(input[I].headers, "request");
        body = [input[BODY], null];
      } else {
        let url;
        try {
          url = new URL(String(input), N.base());
        } catch (e) {
          throw new TypeError("Failed to construct 'Request': Failed to parse URL from " + String(input));
        }
        if (url.username || url.password) throw new TypeError("Failed to construct 'Request': Request cannot be constructed from a URL that includes credentials: " + String(input));
        s = {
          url: url.href, method: "GET", headers: guarded(null, "request"), mode: "cors", credentials: "same-origin", redirect: "follow",
          cache: "default", referrer: "about:client", referrerPolicy: "", integrity: "", keepalive: false, signal: null,
        };
      }
      if (init.method !== undefined) {
        let m = String(init.method);
        if (!TOKEN.test(m)) throw new TypeError("Failed to construct 'Request': '" + m + "' is not a valid HTTP method.");
        const upper = m.toUpperCase();
        if (["CONNECT", "TRACE", "TRACK"].includes(upper)) throw new TypeError("Failed to construct 'Request': '" + m + "' HTTP method is unsupported.");
        if (METHODS.includes(upper)) m = upper;
        s.method = m;
      }
      if (init.mode !== undefined) s.mode = oneOf(init.mode, ["cors", "no-cors", "same-origin"], "RequestMode");
      if (init.credentials !== undefined) s.credentials = oneOf(init.credentials, ["omit", "same-origin", "include"], "RequestCredentials");
      if (init.redirect !== undefined) s.redirect = oneOf(init.redirect, ["follow", "error", "manual"], "RequestRedirect");
      if (init.cache !== undefined) s.cache = oneOf(init.cache, ["default", "no-store", "reload", "no-cache", "force-cache", "only-if-cached"], "RequestCache");
      if (s.cache === "only-if-cached" && s.mode !== "same-origin") throw new TypeError("Failed to construct 'Request': 'only-if-cached' can be set only with 'same-origin' mode");
      if (init.referrer !== undefined) {
        const r = String(init.referrer);
        try {
          s.referrer = r === "" ? "" : new URL(r, N.base()).href;
        } catch (e) {
          throw new TypeError("Failed to construct 'Request': Referrer '" + r + "' is not a valid URL.");
        }
        if (r !== "" && new URL(r, N.base()).origin !== G.location.origin) s.referrer = "about:client";
      }
      if (init.referrerPolicy !== undefined) s.referrerPolicy = oneOf(init.referrerPolicy, REFERRER_POLICIES, "ReferrerPolicy");
      if (init.priority !== undefined) oneOf(init.priority, ["high", "low", "auto"], "RequestPriority");
      if (init.duplex !== undefined) oneOf(init.duplex, ["half"], "RequestDuplex");
      if (init.window !== undefined && init.window !== null) throw new TypeError("Failed to construct 'Request': 'window' can only be null");
      if (s.mode === "no-cors" && !["GET", "HEAD", "POST"].includes(s.method)) throw new TypeError("Failed to construct 'Request': '" + s.method + "' is unsupported in no-cors mode.");
      if (init.integrity !== undefined) s.integrity = String(init.integrity);
      if (init.keepalive !== undefined) s.keepalive = !!init.keepalive;
      if (init.signal !== undefined) s.signal = init.signal === null ? null : init.signal;
      if (init.headers !== undefined) s.headers = guarded(init.headers, "request");
      if (init.body !== undefined && init.body !== null) {
        body = extractBody(init.body);
        if (body[0].stream && init.duplex !== "half") throw new TypeError("Failed to construct 'Request': The `duplex` member must be specified for a request with a streaming body");
        if (body[1] !== null && !s.headers.has("content-type")) s.headers.append("content-type", body[1]);
      }
      if (!isNull(body[0]) && (s.method === "GET" || s.method === "HEAD")) throw new TypeError("Failed to construct 'Request': Request with GET/HEAD method cannot have body.");
      hidden(this, I, s);
      const own = !(input instanceof Request && body[0] === input[BODY]);
      hidden(this, BODY, own || isNull(body[0]) ? body[0] : Object.assign({}, body[0]));
      if (!own && !isNull(body[0])) {
        // the bytes are this request's now
        if (input[BODY].stream) this[BODY].stream = streams().pass(input[BODY].stream);
        else input[BODY].used = true;
      }
    }
    get url() { return this[I].url; }
    get method() { return this[I].method; }
    get headers() { return this[I].headers; }
    get mode() { return this[I].mode; }
    get credentials() { return this[I].credentials; }
    get redirect() { return this[I].redirect; }
    get cache() { return this[I].cache; }
    get referrer() { return this[I].referrer; }
    get referrerPolicy() { return this[I].referrerPolicy; }
    get integrity() { return this[I].integrity; }
    get keepalive() { return this[I].keepalive; }
    get destination() { return ""; }
    get duplex() { return "half"; }
    get signal() {
      const s = this[I];
      if (!s.signal) s.signal = new G.AbortController().signal;
      return s.signal;
    }
    clone() {
      if (unusable(this[BODY])) throw new TypeError("Failed to execute 'clone' on 'Request': Request body is already used");
      const r = Object.create(Request.prototype);
      hidden(r, I, Object.assign({}, this[I], { headers: guarded(this[I].headers, "request") }));
      hidden(r, BODY, cloneBody(this[BODY]));
      return r;
    }
  }
  define(Request.prototype, bodyMixin);

  // ---------------------------------------------------------- Response

  const NULL_BODY = [101, 103, 204, 205, 304];
  const makeResponse = (s, body, headers) => {
    const r = Object.create(Response.prototype);
    hidden(r, I, Object.assign({ type: "default", url: "", redirected: false, status: 200, statusText: "" }, s, { headers }));
    hidden(r, BODY, body);
    return r;
  };

  class Response {
    constructor(body, init) {
      init = init === undefined || init === null ? {} : init;
      const status = init.status === undefined ? 200 : init.status >>> 0;
      if (status < 200 || status > 599) throw new RangeError("Failed to construct 'Response': The status provided (" + init.status + ") is outside the range [200, 599].");
      const statusText = init.statusText === undefined ? "" : String(init.statusText);
      if (/[^\t -~\u0080-ÿ]/.test(statusText)) throw new TypeError("Failed to construct 'Response': Invalid statusText");
      const headers = guarded(init.headers, "none");
      const [content, type] = extractBody(body);
      if (!isNull(content) && NULL_BODY.includes(status)) throw new TypeError("Failed to construct 'Response': Response with null body status cannot have body");
      if (type !== null && !headers.has("content-type")) headers.append("content-type", type);
      hidden(this, I, { type: "default", url: "", redirected: false, status, statusText, headers });
      hidden(this, BODY, content);
    }
    static error() {
      return makeResponse({ type: "error", status: 0 }, { bin: null }, guarded(null, "immutable"));
    }
    static redirect(url, status) {
      status = status === undefined ? 302 : status >>> 0;
      const target = new URL(String(url), N.base()).href;
      if (![301, 302, 303, 307, 308].includes(status)) throw new RangeError("Failed to execute 'redirect' on 'Response': Invalid status code");
      return makeResponse({ status }, { bin: null }, guarded([["location", target]], "immutable"));
    }
    static json(data, init) {
      const text = JSON.stringify(data);
      if (text === undefined) throw new TypeError("Failed to execute 'json' on 'Response': The data is not JSON serializable");
      const r = new Response(text, init);
      if (!(init && init.headers && new Headers(init.headers).has("content-type"))) r[I].headers.set("content-type", "application/json");
      return r;
    }
    get type() { return this[I].type; }
    get url() { return this[I].url; }
    get redirected() { return this[I].redirected; }
    get status() { return this[I].status; }
    get ok() { return this[I].status >= 200 && this[I].status <= 299; }
    get statusText() { return this[I].statusText; }
    get headers() { return this[I].headers; }
    clone() {
      if (unusable(this[BODY])) throw new TypeError("Failed to execute 'clone' on 'Response': Response body is already used");
      return makeResponse(this[I], cloneBody(this[BODY]), guarded(this[I].headers, this[I].headers[I].guard));
    }
  }
  define(Response.prototype, bodyMixin);

  // ---------------------------------------------------------- fetch

  // requests under way: id -> (ok, status, statusText, url, redirected, type, headers, body)
  const pending = new Map();

  // Start the request described by a Request's state; `done` is called
  // once unless it is cancelled: with everything (`whole`) or as soon as
  // the head of the response is there. Returns the id.
  const requestDescriptor = (s, bin) => {
    const flat = [];
    for (const [k, v] of s.headers[I].list) flat.push(k, v);
    return [s.method, s.url, flat, bin, s.mode, s.credentials, s.redirect, s.cache, !!s.keepalive];
  };
  const startRequest = (s, bin, whole, done) => {
    const id = N.fetchStart(requestDescriptor(s, bin), whole);
    pending.set(id, done);
    return id;
  };
  // (a request by its descriptor, for what other files load)
  const fetchFor = (descriptor, done) => {
    pending.set(N.fetchStart(descriptor, true), done);
  };
  const cancelRequest = (id) => {
    pending.delete(id);
    N.fetchCancel(id);
  };
  // for EventSource: a GET whose answer comes piece by piece. Its headers
  // are the browser's own, so they need no preflight.
  const streaming = {
    start(url, headers, credentials, done) {
      const flat = headers.flat();
      const id = N.fetchStart(["GET", url, flat, null, "cors", credentials ? "include" : "same-origin", "follow", "no-store", false, true], false);
      pending.set(id, done);
      return id;
    },
    pull(id, f) {
      readers.set(id, (kind, data) => {
        readers.delete(id);
        f(kind, data);
      });
      N.fetchPull(id);
    },
    cancel(id) {
      readers.delete(id);
      cancelRequest(id);
    },
  };
  const pairs = (flat) => {
    const out = [];
    for (let i = 0; i + 1 < flat.length; i += 2) out.push([flat[i], flat[i + 1]]);
    return out;
  };

  // --- response bodies
  //
  // A body still arriving is `{ id, failed }`. The engine buffers a little
  // and then holds the server back until the page reads. Bodies nobody can
  // read any more are given up (`arriving` holds them weakly).
  const arriving = new Map();
  // id -> (kind, data): 0 a piece (Uint8Array), 1 the end (all of it as a
  // binary string after fetchCollect), 2 failed (a message), 3 aborted (the reason)
  const readers = new Map();
  const newNet = (id) => {
    if (arriving.size >= 16) {
      for (const [k, ref] of arriving) {
        if (ref.deref() || readers.has(k)) continue;
        arriving.delete(k);
        N.fetchCancel(k);
      }
    }
    const net = { id, failed: null, stop: null };
    arriving.set(id, new WeakRef(net));
    return net;
  };
  const endNet = (net) => {
    readers.delete(net.id);
    arriving.delete(net.id);
    if (net.stop) net.stop();
  };
  const failNet = (net, e) => {
    net.failed = [e];
    const waiting = readers.get(net.id);
    N.fetchCancel(net.id);
    endNet(net);
    if (waiting) waiting(3, e);
  };
  const netError = (kind, data) => (kind === 3 ? data : new TypeError("Failed to read the response body: " + data));
  const netCollect = (net) =>
    new Promise((resolve, reject) => {
      if (net.failed) return reject(net.failed[0]);
      readers.set(net.id, (kind, data) => {
        endNet(net);
        if (kind === 1) resolve(data);
        else reject(netError(kind, data));
      });
      N.fetchCollect(net.id);
    });
  const netStream = (net) => {
    const stream = streams().byteSource(
      (push, close) =>
        new Promise((resolve, reject) => {
          if (net.failed) return reject(net.failed[0]);
          readers.set(net.id, (kind, data) => {
            readers.delete(net.id);
            if (kind === 0) push(data);
            else endNet(net);
            if (kind === 1) close();
            if (kind >= 2) reject(netError(kind, data));
            else resolve();
          });
          N.fetchPull(net.id);
        }),
      () => {
        N.fetchCancel(net.id);
        endNet(net);
        return Promise.resolve();
      },
    );
    net.fail = (e) => streams().error(stream, e);
    return stream;
  };

  function fetch(input, init) {
    return new Promise((resolve, reject) => {
      const request = new Request(input, init);
      const s = request[I];
      const signal = s.signal;
      if (signal && signal.aborted) return reject(signal.reason);
      const body = request[BODY];
      let id = 0, net = null, aborted = false;
      const onAbort = () => {
        aborted = true;
        if (!net) {
          if (id) cancelRequest(id);
          return reject(signal.reason);
        }
        if (net.fail) net.fail(signal.reason);
        failNet(net, signal.reason);
      };
      const unlisten = () => {
        if (signal) signal.removeEventListener("abort", onAbort);
      };
      const start = (bin) => {
        if (aborted) return;
        id = startRequest(s, bin, false, (ok, status, statusText, url, redirected, type, headers) => {
          let head = null;
          if (ok) {
            // a header no server may send makes it a network error
            try { head = guarded(pairs(headers), "immutable"); } catch { N.fetchCancel(id); }
          }
          if (!head) {
            unlisten();
            return reject(new TypeError("Failed to fetch"));
          }
          const noBody = type === "opaque" || type === "opaqueredirect" || NULL_BODY.includes(status) || s.method === "HEAD";
          if (noBody) {
            unlisten();
            N.fetchCancel(id);
          } else {
            net = newNet(id);
            net.stop = unlisten;
          }
          resolve(makeResponse({ type, url, redirected, status, statusText }, noBody ? { bin: null } : { net }, head));
          // the response alone keeps its body alive
          if (net && !signal) net = null;
        });
      };
      if (signal) signal.addEventListener("abort", onAbort);
      if (body.stream) {
        readBody(body).then(start, (e) => {
          unlisten();
          reject(e);
        });
      } else {
        if (!isNull(body)) body.used = true;
        start(body.bin);
      }
    });
  }

  // ---------------------------------------------------------- XMLHttpRequest

  class XMLHttpRequestEventTarget extends EventTarget {}
  defineHandlers(XMLHttpRequestEventTarget.prototype, ["loadstart", "progress", "abort", "error", "load", "timeout", "loadend"]);
  class XMLHttpRequestUpload extends XMLHttpRequestEventTarget {
    constructor() { super(); illegal(); }
  }

  const xhrProgress = (x, type) => {
    const n = x[I].bin.length;
    fire(x, new ProgressEvent(type, { lengthComputable: n > 0, loaded: n, total: n }));
  };
  const xhrState = (x, state) => {
    x[I].state = state;
    fire(x, new Event("readystatechange"));
  };
  const xhrClearResponse = (s) => {
    Object.assign(s, { status: 0, statusText: "", responseURL: "", respHeaders: [], bin: "", parsed: undefined, doc: undefined });
  };
  const xhrStop = (x) => {
    const s = x[I];
    if (s.id) cancelRequest(s.id);
    if (s.timer) G.clearTimeout(s.timer);
    s.id = 0;
    s.timer = 0;
  };
  // the request failed: `type` is error, timeout or abort
  const xhrFail = (x, type) => {
    const s = x[I];
    xhrStop(x);
    s.failed = true;
    s.sending = false;
    xhrClearResponse(s);
    xhrState(x, 4);
    xhrProgress(x, type);
    xhrProgress(x, "loadend");
  };
  const xhrReceive = (s, r) => {
    Object.assign(s, { status: r[1], statusText: r[2], responseURL: r[3], respHeaders: pairs(r[6]), bin: s.method === "HEAD" ? "" : r[7] });
  };
  const xhrContentType = (s) => {
    if (s.mime !== null) return s.mime;
    const h = s.respHeaders.find((x) => x[0] === "content-type");
    return h ? h[1] : "";
  };
  const xhrCheckOpen = (x, what) => {
    const s = x[I];
    if (s.state !== 1 || s.sending) throw domError("InvalidStateError", "Failed to execute '" + what + "' on 'XMLHttpRequest': The object's state must be OPENED.");
    return s;
  };
  let syncWarned = false;

  class XMLHttpRequest extends XMLHttpRequestEventTarget {
    constructor() {
      super();
      hidden(this, I, {
        state: 0, method: "GET", url: "", async: true, headers: null, sending: false, failed: false, withCredentials: false, timeout: 0,
        responseType: "", mime: null, id: 0, timer: 0, status: 0, statusText: "", responseURL: "", respHeaders: [], bin: "",
        parsed: undefined, doc: undefined, upload: null,
      });
    }
    get readyState() { return this[I].state; }
    get status() { return this[I].status; }
    get statusText() { return this[I].statusText; }
    get responseURL() { return this[I].responseURL; }
    get upload() {
      const s = this[I];
      if (!s.upload) s.upload = Object.create(XMLHttpRequestUpload.prototype);
      return s.upload;
    }
    get timeout() { return this[I].timeout; }
    set timeout(v) {
      const s = this[I];
      if (!s.async && s.state !== 0) throw domError("InvalidAccessError", "Failed to set the 'timeout' property on 'XMLHttpRequest': Timeouts cannot be set for synchronous requests.");
      s.timeout = Math.max(0, Math.trunc(+v) || 0);
    }
    get withCredentials() { return this[I].withCredentials; }
    set withCredentials(v) {
      const s = this[I];
      if ((s.state !== 0 && s.state !== 1) || s.sending) throw domError("InvalidStateError", "Failed to set the 'withCredentials' property on 'XMLHttpRequest': The value may only be set if the object's state is UNSENT or OPENED.");
      s.withCredentials = !!v;
    }
    get responseType() { return this[I].responseType; }
    set responseType(v) {
      const s = this[I];
      v = String(v);
      if (s.state >= 3) throw domError("InvalidStateError", "Failed to set the 'responseType' property on 'XMLHttpRequest': The response type cannot be set if the object's state is LOADING or DONE.");
      if (!s.async && s.state !== 0) throw domError("InvalidAccessError", "Failed to set the 'responseType' property on 'XMLHttpRequest': The response type cannot be changed for synchronous requests.");
      if (["", "text", "json", "document", "blob", "arraybuffer"].includes(v)) s.responseType = v;
    }

    open(method, url, async, user, password) {
      if (arguments.length < 2) throw new TypeError("Failed to execute 'open' on 'XMLHttpRequest': 2 arguments required, but only " + arguments.length + " present.");
      method = String(method);
      if (!TOKEN.test(method)) throw domError("SyntaxError", "Failed to execute 'open' on 'XMLHttpRequest': '" + method + "' is not a valid HTTP method.");
      const upper = method.toUpperCase();
      if (["CONNECT", "TRACE", "TRACK"].includes(upper)) throw domError("SecurityError", "Failed to execute 'open' on 'XMLHttpRequest': '" + method + "' HTTP method is unsupported.");
      if (METHODS.includes(upper)) method = upper;
      let parsed;
      try {
        parsed = new URL(String(url), N.base());
      } catch (e) {
        throw domError("SyntaxError", "Failed to execute 'open' on 'XMLHttpRequest': Invalid URL");
      }
      // a user name and password in the URL or the arguments are not sent
      parsed.username = "";
      parsed.password = "";
      async = async === undefined ? true : !!async;
      const s = this[I];
      if (!async && (s.timeout !== 0 || s.responseType !== "")) {
        throw domError("InvalidAccessError", "Failed to execute 'open' on 'XMLHttpRequest': Synchronous requests must not set a timeout or a response type.");
      }
      xhrStop(this);
      Object.assign(s, { method, url: parsed.href, async, headers: guarded(null, "request"), sending: false, failed: false, mime: s.mime });
      xhrClearResponse(s);
      if (s.state !== 1) xhrState(this, 1);
    }
    setRequestHeader(name, value) {
      const s = xhrCheckOpen(this, "setRequestHeader");
      try {
        s.headers.append(name, value);
      } catch (e) {
        throw domError("SyntaxError", "Failed to execute 'setRequestHeader' on 'XMLHttpRequest': '" + name + "' is not a valid HTTP header field name or value.");
      }
    }
    overrideMimeType(mime) {
      const s = this[I];
      if (s.state >= 3) throw domError("InvalidStateError", "Failed to execute 'overrideMimeType' on 'XMLHttpRequest': MimeType cannot be overridden when the state is LOADING or DONE.");
      s.mime = String(mime);
    }
    send(body) {
      const s = xhrCheckOpen(this, "send");
      let bin = null;
      if (s.method !== "GET" && s.method !== "HEAD" && body !== undefined && body !== null) {
        const [b, type] = extractBody(body);
        bin = b.bin;
        if (type !== null && !s.headers.has("content-type")) s.headers.append("content-type", type);
        if (b.stream) throw new TypeError("Failed to execute 'send' on 'XMLHttpRequest': streams are not supported");
      }
      const request = { method: s.method, url: s.url, headers: s.headers, mode: "cors", credentials: s.withCredentials ? "include" : "same-origin", redirect: "follow" };
      s.failed = false;
      if (!s.async) {
        if (!syncWarned && "document" in G) {
          syncWarned = true;
          N.log("warn", "Synchronous XMLHttpRequest on the main thread is deprecated: the page is blocked while it waits.");
        }
        const r = N.fetchSync(requestDescriptor(request, bin));
        if (!r[0]) {
          s.failed = true;
          xhrClearResponse(s);
          s.state = 4;
          throw domError("NetworkError", "Failed to execute 'send' on 'XMLHttpRequest': Failed to load '" + s.url + "'.");
        }
        xhrReceive(s, r);
        xhrState(this, 4);
        xhrProgress(this, "load");
        xhrProgress(this, "loadend");
        return;
      }
      s.sending = true;
      xhrProgress(this, "loadstart");
      // a listener may have aborted or reopened it
      if (s.state !== 1 || !s.sending) return;
      s.id = startRequest(request, bin, true, (...r) => {
        s.id = 0;
        if (s.timer) G.clearTimeout(s.timer);
        s.timer = 0;
        if (!r[0]) return xhrFail(this, "error");
        xhrReceive(s, r);
        xhrState(this, 2);
        if (s.state !== 2) return;
        if (s.bin.length) {
          xhrState(this, 3);
          if (s.state !== 3) return;
          xhrProgress(this, "progress");
        }
        s.sending = false;
        xhrState(this, 4);
        if (s.state !== 4) return;
        xhrProgress(this, "load");
        xhrProgress(this, "loadend");
      });
      if (s.timeout > 0) {
        s.timer = G.setTimeout(() => {
          s.timer = 0;
          if (s.sending) xhrFail(this, "timeout");
        }, s.timeout);
      }
    }
    abort() {
      const s = this[I];
      const busy = (s.state === 1 && s.sending) || s.state === 2 || s.state === 3;
      xhrStop(this);
      if (busy) xhrFail(this, "abort");
      if (s.state === 4) {
        // back to UNSENT without an event
        s.state = 0;
        s.failed = false;
      }
    }
    getResponseHeader(name) {
      const s = this[I];
      if (s.state < 2 || s.failed) return null;
      name = String(name).toLowerCase();
      const values = s.respHeaders.filter((h) => h[0] === name).map((h) => h[1]);
      return values.length ? values.join(", ") : null;
    }
    getAllResponseHeaders() {
      const s = this[I];
      if (s.state < 2 || s.failed) return "";
      return s.respHeaders.slice().sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0)).map((h) => h[0] + ": " + h[1] + "\r\n").join("");
    }
    get responseText() {
      const s = this[I];
      if (s.responseType !== "" && s.responseType !== "text") {
        throw domError("InvalidStateError", "Failed to read the 'responseText' property from 'XMLHttpRequest': The value is only accessible if the object's 'responseType' is '' or 'text' (was '" + s.responseType + "').");
      }
      if (s.state < 3 || s.failed) return "";
      if (s.parsed === undefined) s.parsed = N.decodeText(s.bin, xhrContentType(s));
      return s.parsed;
    }
    get responseXML() {
      const s = this[I];
      if (s.responseType !== "" && s.responseType !== "document") {
        throw domError("InvalidStateError", "Failed to read the 'responseXML' property from 'XMLHttpRequest': The value is only accessible if the object's 'responseType' is '' or 'document' (was '" + s.responseType + "').");
      }
      if (s.state !== 4 || s.failed) return null;
      const essence = xhrContentType(s).split(";")[0].trim().toLowerCase();
      const markup = essence === "text/html" || essence.endsWith("/xml") || essence.endsWith("+xml");
      if (!markup || (essence === "text/html" && s.responseType !== "document")) return null;
      if (s.doc === undefined) {
        s.doc = N.parseDocument(N.decodeText(s.bin, xhrContentType(s)), essence);
        // XML with a mistake in it is no document
        if (essence !== "text/html" && s.doc.querySelector("parsererror")) s.doc = null;
      }
      return s.doc;
    }
    get response() {
      const s = this[I];
      if (s.responseType === "" || s.responseType === "text") return this.responseText;
      if (s.state !== 4 || s.failed) return null;
      if (s.parsed !== undefined) return s.parsed;
      if (s.responseType === "json") {
        try {
          s.parsed = JSON.parse(N.utf8Decode(s.bin));
        } catch (e) {
          s.parsed = null;
        }
      } else if (s.responseType === "blob") {
        s.parsed = blobOf(s.bin, xhrContentType(s));
      } else if (s.responseType === "arraybuffer") {
        s.parsed = N.binaryToBuffer(s.bin);
      } else {
        s.parsed = this.responseXML;
      }
      return s.parsed;
    }
  }
  for (const C of [XMLHttpRequest, XMLHttpRequest.prototype]) Object.assign(C, { UNSENT: 0, OPENED: 1, HEADERS_RECEIVED: 2, LOADING: 3, DONE: 4 });
  defineHandlers(XMLHttpRequest.prototype, ["readystatechange"]);

  // navigator.sendBeacon: a fire-and-forget POST. Unlike browsers it sends
  // no cookies to other sites.
  function sendBeacon(url, data) {
    try {
      fetch(url, { method: "POST", body: data, mode: "no-cors", keepalive: true }).catch(() => {});
      return true;
    } catch (e) {
      return false;
    }
  }

  // URL.createObjectURL
  const createObjectURL = (blob) => {
    if (!(blob instanceof Blob)) throw new TypeError("Failed to execute 'createObjectURL' on 'URL': Overload resolution failed.");
    return N.blobUrl(blob[I].bin, blob[I].type);
  };

  // WebAssembly.compileStreaming and instantiateStreaming take a fetch
  // Response, or a promise of one. The response already passed the origin,
  // CORS and CSP checks in fetch, so these add no request of their own.
  if (typeof WebAssembly === "object") {
    const wasmBytes = async (source, fn) => {
      const r = await source;
      if (!(r instanceof Response)) throw new TypeError("Failed to execute '" + fn + "' on 'WebAssembly': Argument 1 must be a Response");
      if (!r.ok) throw new TypeError("Failed to execute '" + fn + "' on 'WebAssembly': Response has an unsuccessful status");
      const type = (r.headers.get("content-type") || "").split(";")[0].trim().toLowerCase();
      if (type !== "application/wasm") throw new TypeError("Failed to execute '" + fn + "' on 'WebAssembly': Incorrect response MIME type. Expected 'application/wasm'.");
      return r.arrayBuffer();
    };
    WebAssembly.compileStreaming = function compileStreaming(source) {
      return wasmBytes(source, "compileStreaming").then((bytes) => WebAssembly.compile(bytes));
    };
    WebAssembly.instantiateStreaming = function instantiateStreaming(source, imports) {
      return wasmBytes(source, "instantiateStreaming").then((bytes) => WebAssembly.compile(bytes)).then(async (module) => ({ module, instance: await WebAssembly.instantiate(module, imports) }));
    };
  }

  const classes = { Headers, Request, Response, Blob, File, FormData, FileReader, TextEncoder, TextDecoder, XMLHttpRequest, XMLHttpRequestEventTarget, XMLHttpRequestUpload };
  for (const [name, C] of Object.entries(classes)) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  return {
    createObjectURL,
    blobOf,
    streaming,
    fetchFor,
    classes,
    makeFile,
    methods: { fetch },
    sendBeacon,
    hooks: {
      // the engine finished request `id` (the reason for a failure is in
      // the console; scripts don't get it)
      fetchDone(id, ok, status, statusText, url, redirected, type, headers, bin) {
        const done = pending.get(id);
        if (!done) return;
        pending.delete(id);
        done(ok, status, statusText, url, redirected, type, headers, bin);
      },
      // more of the body of `id` (see `readers`)
      fetchBody(id, kind, data) {
        const f = readers.get(id);
        if (f) f(kind, data);
      },
    },
  };
}
