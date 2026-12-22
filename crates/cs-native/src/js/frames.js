// Other windows of the tab, for the native engine: `parent`, `top`,
// `frames`, `contentWindow`, messages between them, MessageChannel, and the
// structured clone they travel as. Compiled together with dom.js (see
// `dom_code` in mod.rs), which calls `installFrames` once per page.
//
// Each page has a VM of its own, so another window is only a number and a
// proxy that answers what may be known of it. A page of the same origin
// can't be reached into either: its proxy offers what works without that,
// and `document.open()`/`write()`/`close()` for a frame. Origins are
// checked in Rust (js/frames.rs, frame.rs).

function installFrames(N, G, D) {
  "use strict";
  const { I, hidden, domError, illegal, fire, isNode, EventTarget, MessageEvent, defineHandlers, Blob, File, ImageData } = D;
  const { stringify, parse } = JSON;

  // ---------------------------------------------------------- structured clone

  // A value is written as JSON: null, booleans, strings and most numbers as
  // themselves, everything else as an array that starts with its kind.
  // Objects are kept in a list and named by their place in it, so shared
  // ones and cycles survive; binary data and ports travel beside the text.
  const VIEWS = new Map();
  for (const k of ["Int8Array", "Uint8Array", "Uint8ClampedArray", "Int16Array", "Uint16Array", "Int32Array", "Uint32Array", "Float16Array", "Float32Array", "Float64Array", "BigInt64Array", "BigUint64Array", "DataView"]) {
    if (typeof G[k] === "function") VIEWS.set(k, G[k]);
  }
  const ERRORS = { Error, EvalError, RangeError, ReferenceError, SyntaxError, TypeError, URIError };
  const tag = (v) => Object.prototype.toString.call(v).slice(8, -1);
  const brand = (f, v) => {
    try {
      f.call(v);
      return true;
    } catch {
      return false;
    }
  };
  const getter = (C, k) => Object.getOwnPropertyDescriptor(C.prototype, k).get;
  const [mapSize, setSize, viewName] = [getter(Map, "size"), getter(Set, "size"), getter(Object.getPrototypeOf(Uint8Array), Symbol.toStringTag)];
  const getTime = Date.prototype.getTime;

  function encode(value, transfer) {
    const buffers = [], ports = [], refs = [], seen = new Map();
    const bad = (v) => {
      let what = "The object";
      try {
        what = typeof v === "function" || typeof v === "symbol" ? String(v) : "#<" + ((v.constructor && v.constructor.name) || "Object") + ">";
      } catch {}
      return domError("DataCloneError", what + " could not be cloned.");
    };
    for (const p of transfer) {
      if (p instanceof MessagePort) {
        if (!p[I].id || ports.includes(p[I].id)) throw domError("DataCloneError", "A port to transfer is closed, or named twice.");
        ports.push(p[I].id);
      } else if (!(p instanceof ArrayBuffer)) throw bad(p);
      else if (p.detached) throw domError("DataCloneError", "An ArrayBuffer is detached and could not be cloned.");
    }
    const bytes = (b) => buffers.push(b) - 1;
    const list = (vs) => {
      let out = "";
      for (let i = 0; i < vs.length; i++) out += (i ? "," : "") + enc(vs[i]);
      return "[" + out + "]";
    };
    const enc = (v) => {
      switch (typeof v) {
        case "string": return stringify(v);
        case "boolean": return v ? "true" : "false";
        case "undefined": return '["u"]';
        case "bigint": return '["b","' + v + '"]';
        case "number": return Number.isFinite(v) && !Object.is(v, -0) ? String(v) : '["n","' + (Object.is(v, -0) ? "-0" : v) + '"]';
        case "function": case "symbol": throw bad(v);
      }
      if (v === null) return "null";
      let at = seen.get(v);
      if (at === undefined) {
        at = refs.length;
        seen.set(v, at);
        refs.push("null");
        refs[at] = object(v);
      }
      return '["r",' + at + "]";
    };
    const object = (v) => {
      if (Array.isArray(v)) {
        const n = v.length, keys = Object.keys(v);
        const dense = keys.length === n && (n === 0 || keys[n - 1] === String(n - 1));
        if (dense) return '["A",' + list(v) + "]";
        return '["a",' + n + "," + entries(v, keys) + "]";
      }
      const view = ArrayBuffer.isView(v) ? viewName.call(v) || "DataView" : null;
      if (view) return '["V","' + view + '",' + enc(v.buffer) + "," + v.byteOffset + "," + (view === "DataView" ? v.byteLength : v.length) + "]";
      if (v instanceof ArrayBuffer) {
        const b = N.bufferToBinary(v);
        if (b === undefined || v.detached) throw domError("DataCloneError", "An ArrayBuffer is detached and could not be cloned.");
        return '["B",' + bytes(b) + "]";
      }
      if (v instanceof Date && brand(getTime, v)) return '["D",' + enc(getTime.call(v)) + "]";
      if (v instanceof RegExp && tag(v) === "RegExp") return '["R",' + stringify(v.source) + "," + stringify(v.flags) + "]";
      if (v instanceof Map && brand(mapSize, v)) {
        const all = [];
        for (const [k, x] of [...v]) all.push(k, x);
        return '["M",' + list(all) + "]";
      }
      if (v instanceof Set && brand(setSize, v)) return '["S",' + list([...v]) + "]";
      if (v instanceof Error) {
        const own = Object.getOwnPropertyDescriptor(v, "message");
        const name = String(v.name);
        return '["E","' + (Object.hasOwn(ERRORS, name) ? name : "Error") + '",' + (own && "value" in own ? stringify(String(own.value)) : "null") + "," + stringify(String(v.stack || "")) + "]";
      }
      if (v instanceof MessagePort) {
        const i = ports.indexOf(v[I].id);
        if (i < 0) throw domError("DataCloneError", "A MessagePort could not be cloned because it was not transferred.");
        return '["P",' + i + "]";
      }
      if (v instanceof File) return '["F",' + bytes(v[I].bin) + "," + stringify(v[I].type) + "," + stringify(v[I].name) + "," + v[I].lastModified + "]";
      if (v instanceof Blob) return '["F",' + bytes(v[I].bin) + "," + stringify(v[I].type) + "]";
      if (v instanceof ImageData) return '["I",' + v.width + "," + v.height + "," + stringify(v[I].colorSpace) + "," + enc(v.data) + "]";
      if (v instanceof Boolean || v instanceof Number || v instanceof String || v instanceof BigInt) return '["W",' + enc(v.valueOf()) + "]";
      // things of the browser, not of the page
      if (isNode(v) || v === G || proxies.has(v) || I in v || v instanceof Promise || v instanceof WeakMap || v instanceof WeakSet || v instanceof WeakRef) throw bad(v);
      return '["O",' + entries(v, Object.keys(v)) + "]";
    };
    const entries = (v, keys) => {
      let out = "";
      for (const k of keys) {
        if (Object.hasOwn(v, k)) out += (out ? "," : "") + stringify(k) + "," + enc(v[k]);
      }
      return "[" + out + "]";
    };
    const root = enc(value);
    // (all went well: now they are gone)
    for (const p of transfer) {
      if (p instanceof MessagePort) neuter(p);
      else N.detach(p);
    }
    return [`[${root},[${refs.join(",")}]]`, buffers, ports];
  }

  function decode(json, buffers, ids) {
    const [root, refs] = parse(json);
    const ports = ids.map(makePort);
    const made = new Array(refs.length);
    const dec = (v) => {
      if (v === null || typeof v !== "object") return v;
      switch (v[0]) {
        case "u": return undefined;
        case "n": return +v[1];
        case "b": return BigInt(v[1]);
        case "r": return made[v[1]] === undefined ? (made[v[1]] = object(refs[v[1]], v[1])) : made[v[1]];
      }
      throw new TypeError("bad message");
    };
    const put = (o, k, v) => Object.defineProperty(o, k, { value: v, writable: true, enumerable: true, configurable: true });
    const object = (r, at) => {
      const keep = (o) => (made[at] = o);
      const fill = (o, kv) => {
        for (let i = 0; i < kv.length; i += 2) put(o, kv[i], dec(kv[i + 1]));
        return o;
      };
      switch (r[0]) {
        case "O": return fill(keep({}), r[1]);
        case "A": {
          const o = keep([]);
          for (let i = 0; i < r[1].length; i++) put(o, i, dec(r[1][i]));
          return o;
        }
        case "a": {
          const o = keep([]);
          o.length = r[1];
          return fill(o, r[2]);
        }
        case "B": return N.binaryToBuffer(buffers[r[1]]);
        case "V": return new (VIEWS.get(r[1]))(dec(r[2]), r[3], r[4]);
        case "D": return new Date(dec(r[1]));
        case "R": return new RegExp(r[1], r[2]);
        case "M": {
          const o = keep(new Map());
          for (let i = 0; i < r[1].length; i += 2) o.set(dec(r[1][i]), dec(r[1][i + 1]));
          return o;
        }
        case "S": {
          const o = keep(new Set());
          for (const x of r[1]) o.add(dec(x));
          return o;
        }
        case "E": {
          const e = r[2] === null ? new ERRORS[r[1]]() : new ERRORS[r[1]](r[2]);
          hidden(e, "stack", r[3]);
          return e;
        }
        case "P": return ports[r[1]];
        case "F": {
          const b = r.length > 3 ? new File([], r[3], { type: r[2], lastModified: r[4] }) : new Blob([], { type: r[2] });
          b[I].bin = buffers[r[1]];
          return b;
        }
        case "I": return new ImageData(dec(r[4]), r[1], r[2], { colorSpace: r[3] });
        case "W": return Object(dec(r[1]));
      }
      throw new TypeError("bad message");
    };
    return [dec(root), ports];
  }

  // `transfer` or `{ transfer }`
  const transferOf = (o) => {
    if (o === undefined || o === null) return [];
    if (typeof o !== "object") throw new TypeError("The transfer list is not an object.");
    const list = typeof o[Symbol.iterator] === "function" ? o : o.transfer;
    return list === undefined ? [] : [...list];
  };

  function structuredClone(value, options) {
    if (arguments.length < 1) throw new TypeError("Failed to execute 'structuredClone' on 'Window': 1 argument required, but only 0 present.");
    const transfer = transferOf(options);
    return decode(...encode(value, transfer))[0];
  }

  // ---------------------------------------------------------- ports

  class MessagePort extends EventTarget {
    constructor() { illegal(); }
    postMessage(message, options) {
      if (arguments.length < 1) throw new TypeError("Failed to execute 'postMessage' on 'MessagePort': 1 argument required, but only 0 present.");
      const transfer = transferOf(options);
      if (transfer.includes(this)) throw domError("DataCloneError", "Failed to execute 'postMessage' on 'MessagePort': The port is in its own transfer list.");
      const [json, buffers, ports] = encode(message, transfer);
      if (this[I].id) N.portPost(this[I].id, json, buffers, ports);
    }
    start() {
      if (!this[I].id || started.has(this[I].id)) return;
      // it lives on while messages may come
      started.set(this[I].id, this);
      N.portStart(this[I].id);
    }
    close() {
      const id = this[I].id;
      neuter(this);
      if (id) N.portClose(id);
    }
  }
  const started = new Map();
  const neuter = (p) => {
    started.delete(p[I].id);
    p[I].id = 0;
  };
  const makePort = (id) => {
    const p = Object.create(MessagePort.prototype);
    hidden(p, I, { id });
    return p;
  };
  defineHandlers(MessagePort.prototype, ["message", "messageerror"]);
  const onmessage = Object.getOwnPropertyDescriptor(MessagePort.prototype, "onmessage");
  Object.defineProperty(MessagePort.prototype, "onmessage", {
    ...onmessage,
    set(v) {
      onmessage.set.call(this, v);
      this.start();
    },
  });

  class MessageChannel {
    constructor() {
      const [a, b] = N.portNew();
      hidden(this, I, [makePort(a), makePort(b)]);
    }
    get port1() { return this[I][0]; }
    get port2() { return this[I][1]; }
  }

  const deliver = (target, init, json, buffers, ids) => {
    let data, ports;
    try {
      [data, ports] = decode(json, buffers, ids);
    } catch {
      return fire(target, new MessageEvent("messageerror", init));
    }
    return fire(target, new MessageEvent("message", { ...init, data, ports: Object.freeze(ports) }));
  };

  // ---------------------------------------------------------- windows

  const TOP = 1;
  const windows = new Map();
  const proxies = new WeakSet();
  const strange = (what) => domError("SecurityError", "Failed to " + what + " on 'Window': Blocked a frame with origin \"" + N.docOrigin() + "\" from accessing a cross-origin frame.");

  // the window `id`, null if there is none
  const windowOf = (id) => {
    if (!id) return null;
    if (id === N.winSelf()) return G;
    let w = windows.get(id);
    if (!w) {
      w = makeWindow(id);
      windows.set(id, w);
      proxies.add(w);
    }
    return w;
  };

  function post(id, message, target, transfer) {
    if (target !== null && typeof target === "object") {
      transfer = target;
      target = target.targetOrigin;
    }
    target = target === undefined ? "/" : String(target);
    const [json, buffers, ports] = encode(message, transferOf(transfer));
    N.winPost(id, target, json, buffers, ports);
  }

  // the document of a frame, as far as another page can have it
  const documentOf = (id) => {
    let html = null;
    const flush = () => {
      if (html !== null) N.winWrite(id, html);
      html = null;
    };
    const doc = {
      open() {
        html = "";
        return doc;
      },
      write(...s) {
        // without close(), what this task writes is shown after it
        if (html === null) html = "";
        if (html === "") Promise.resolve().then(flush);
        html += s.join("");
      },
      writeln(...s) { doc.write(...s, "\n"); },
      close: flush,
      get defaultView() { return windowOf(id); },
      get URL() { return N.winUrl(id); },
      get location() { return windowOf(id).location; },
      readyState: "complete",
      body: null,
      documentElement: null,
    };
    return doc;
  };

  const locationOf = (id) => {
    const go = (u, replace) => N.winNavigate(id, String(u), replace);
    const own = (what) => {
      if (!N.winSame(id)) throw strange(what);
      return N.winUrl(id);
    };
    const l = {
      get href() { return own("read 'href'"); },
      set href(u) { go(u, false); },
      replace(u) { go(u, true); },
      assign(u) {
        own("execute 'assign'");
        go(u, false);
      },
      toString: () => own("read 'href'"),
    };
    for (const k of ["origin", "protocol", "host", "hostname", "port", "pathname", "search", "hash"]) {
      Object.defineProperty(l, k, { enumerable: true, get: () => new D.URL(own("read '" + k + "'"))[k] });
    }
    return Object.freeze(l);
  };

  function makeWindow(id) {
    let location = null, document = null;
    const known = {
      __proto__: null,
      window: () => windowOf(id),
      self: () => windowOf(id),
      frames: () => windowOf(id),
      parent: () => windowOf(N.winParent(id)),
      top: () => windowOf(TOP),
      opener: () => null,
      closed: () => !N.winOpen(id),
      length: () => N.winLength(id),
      location: () => (location = location || locationOf(id)),
    };
    const methods = {
      __proto__: null,
      postMessage(message, target, transfer) { post(id, message, target, transfer); },
      focus() { N.winFocus(id); },
      blur() {},
      close() {},
    };
    // only for pages of the same origin
    const same = {
      __proto__: null,
      document: () => (document = document || documentOf(id)),
      name: () => N.winName(id),
      origin: () => N.docOrigin(),
      frameElement: () => null,
    };
    const find = (k) => {
      if (known[k]) return known[k]();
      if (methods[k]) return methods[k];
      if (typeof k === "symbol" || k === "then") return undefined;
      const kid = /^\d+$/.test(k) ? N.winKid(id, +k) : N.winNamed(id, k);
      if (kid) return windowOf(kid);
      if (!N.winSame(id)) throw strange("read a named property '" + k + "'");
      return same[k] ? same[k]() : undefined;
    };
    const describe = (k) => {
      const value = find(k);
      return value === undefined ? undefined : { value, writable: false, enumerable: false, configurable: true };
    };
    const target = Object.create(null);
    return new Proxy(target, {
      get(t, k) { return k in t ? t[k] : find(k); },
      set(t, k, v) {
        if (k === "location") {
          N.winNavigate(id, String(v), false);
          return true;
        }
        if (!N.winSame(id)) throw strange("set a named property '" + String(k) + "'");
        // (kept here: the page itself doesn't see it)
        t[k] = v;
        return true;
      },
      has: (t, k) => k in t || find(k) !== undefined,
      getOwnPropertyDescriptor: (t, k) => Object.getOwnPropertyDescriptor(t, k) || describe(k),
      ownKeys: (t) => [...new Set([...Object.keys(known), ...Object.keys(methods), ...Reflect.ownKeys(t)])],
      defineProperty(t, k, d) {
        if (!N.winSame(id)) throw strange("define a property");
        return Reflect.defineProperty(t, k, d);
      },
      deleteProperty(t, k) {
        if (!N.winSame(id)) throw strange("delete a property");
        return delete t[k];
      },
      getPrototypeOf: () => null,
      setPrototypeOf: (t, p) => p === null,
      preventExtensions: () => false,
    });
  }

  return {
    windowOf,
    structuredClone,
    classes: { MessagePort, MessageChannel },
    postMessage(message, target, transfer) { post(N.winSelf(), message, target, transfer); },
    contentDocument(id) {
      return id && N.winSame(id) ? windowOf(id).document : null;
    },
    hooks: {
      // `from` sent this page a message
      message(from, origin, json, buffers, ids) {
        deliver(G, { origin, source: N.winOpen(from) ? windowOf(from) : null }, json, buffers, ids);
      },
      portMessage(id, json, buffers, ids) {
        const p = started.get(id);
        if (p) deliver(p, {}, json, buffers, ids);
      },
    },
  };
}
