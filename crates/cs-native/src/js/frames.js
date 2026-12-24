// Other windows of the tab, for the native engine: `parent`, `top`,
// `frames`, `contentWindow` and messages between them. Compiled together with dom.js (see
// `dom_code` in mod.rs), which calls `installFrames` once per page.
//
// Each page has a VM of its own, so another window is only a number and a
// proxy that answers what may be known of it. A page of the same origin
// can't be reached into either: its proxy offers what works without that,
// and `document.open()`/`write()`/`close()` for a frame. Origins are
// checked in Rust (js/frames.rs, frame.rs).

function installFrames(N, G, D) {
  "use strict";
  const { domError } = D;
  const { sequence, transferOption, deliver } = D.messaging;

  // ---------------------------------------------------------- windows

  const TOP = 1;
  const windows = new Map();
  const proxies = new WeakSet();
  const strange = (what) => domError("SecurityError", "Failed to " + what + " on 'Window': Blocked a frame with origin \"" + N.docOrigin() + "\" from accessing a cross-origin frame.");

  // What a window of this origin has that is the same in every one of them.
  // Scripts take these from a fresh frame to get ones nobody has replaced;
  // with no realms they get this page's, as they were before it ran.
  const builtins = { __proto__: null };
  for (const k of ["Object", "Function", "Array", "String", "Number", "Boolean", "Symbol", "BigInt", "Math", "JSON", "Date", "RegExp",
    "Error", "TypeError", "RangeError", "SyntaxError", "Promise", "Map", "Set", "WeakMap", "WeakSet", "Reflect", "Proxy",
    "ArrayBuffer", "Uint8Array", "Uint16Array", "Uint32Array", "Int8Array", "Int16Array", "Int32Array", "Float32Array",
    "Float64Array", "DataView", "parseInt", "parseFloat", "isNaN", "isFinite", "encodeURI", "encodeURIComponent",
    "decodeURI", "decodeURIComponent", "setTimeout", "clearTimeout", "setInterval", "clearInterval",
    "requestAnimationFrame", "cancelAnimationFrame", "queueMicrotask", "atob", "btoa"]) {
    const v = G[k];
    if (v !== undefined) builtins[k] = v;
  }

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

  const needOne = (args) => {
    if (args.length === 0) throw new TypeError("Failed to execute 'postMessage' on 'Window': 1 argument required, but only 0 present.");
  };

  // `(message, targetOrigin, transfer)` or `(message, options)`
  function post(id, message, target, transfer) {
    const options = target !== null && typeof target === "object";
    const list = options ? transferOption(target) : sequence(transfer);
    if (options) target = target.targetOrigin;
    N.winPost(id, target === undefined ? "/" : String(target), message, list);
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
      postMessage(message, target, transfer) {
        needOne(arguments);
        post(id, message, target, transfer);
      },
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
      return same[k] ? same[k]() : builtins[k];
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
    postMessage(message, target, transfer) {
      needOne(arguments);
      post(N.winSelf(), message, target, transfer);
    },
    contentDocument(id) {
      return id && N.winSame(id) ? windowOf(id).document : null;
    },
    // the window `from` sent this page a message; `ports` is null when it
    // couldn't be read
    windowMessage(from, origin, data, ports) {
      const source = N.winOpen(from) ? windowOf(from) : null;
      deliver(G, { origin, source, data, ports }, ports !== null);
    },
  };
}
