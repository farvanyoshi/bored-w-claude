// structuredClone, MessageChannel, BroadcastChannel and window.postMessage.
// Compiled together with dom.js. Channels and the clone algorithm are in
// Rust (messaging.rs, clone.rs); this file shapes the API and describes the
// objects that only dom.js knows.

function installMessaging(N, G, D) {
  "use strict";
  const { I, hidden, define, domError, illegal, fire, EventTarget, MessageEvent, DOMException, defineHandlers, isNode, classes, blobOf, ImageData } = D;
  const { Blob, File } = classes;
  const own = Object.prototype.hasOwnProperty;

  // started ports: id -> function (event init or null)
  const receivers = new Map();

  class MessagePort extends EventTarget {
    constructor() {
      super();
      illegal();
    }
    postMessage(message, options) {
      if (arguments.length === 0) throw new TypeError("Failed to execute 'postMessage' on 'MessagePort': 1 argument required, but only 0 present.");
      N.portPost(this[I].id, message, transferList(options));
    }
    start() {
      const { id } = this[I];
      if (!id || receivers.has(id)) return;
      receivers.set(id, (init) => deliver(this, init));
      N.portStart(id);
    }
    close() {
      const s = this[I];
      receivers.delete(s.id);
      N.portClose(s.id);
      s.id = 0;
    }
  }
  defineHandlers(MessagePort.prototype, ["message", "messageerror"]);
  startsOnMessage(MessagePort.prototype, (port) => port.start());

  // setting onmessage starts a port; addEventListener doesn't
  function startsOnMessage(proto, start) {
    const d = Object.getOwnPropertyDescriptor(proto, "onmessage");
    Object.defineProperty(proto, "onmessage", {
      configurable: true,
      enumerable: true,
      get: d.get,
      set(v) {
        d.set.call(this, v);
        start(this);
      },
    });
  }

  const newPort = (id) => {
    const p = Object.create(MessagePort.prototype);
    hidden(p, I, { id });
    return p;
  };

  function sequence(list) {
    if (list === undefined) return [];
    if (list === null || typeof list !== "object" || typeof list[Symbol.iterator] !== "function") throw new TypeError("The transfer list can't be converted to a sequence.");
    return [...list];
  }
  // `{ transfer }`
  function transferOption(options) {
    if (options === undefined || options === null) return [];
    if (typeof options !== "object" && typeof options !== "function") throw new TypeError("The provided value is not of type 'StructuredSerializeOptions'.");
    return sequence(options.transfer);
  }
  // `sequence<object>` or `{ transfer }`
  function transferList(options) {
    return options && typeof options === "object" && typeof options[Symbol.iterator] === "function" ? [...options] : transferOption(options);
  }
  // `init` is null for a message that couldn't be read
  const deliver = (target, init) => {
    const e = new MessageEvent(init ? "message" : "messageerror", init || {});
    if (init) e[I].data = init.data;
    fire(target, e, true);
  };

  class MessageChannel {
    constructor() {
      const [a, b] = N.portPair();
      hidden(this, I, { port1: newPort(a), port2: newPort(b) });
    }
    get port1() { return this[I].port1; }
    get port2() { return this[I].port2; }
  }

  class BroadcastChannel extends EventTarget {
    constructor(name) {
      if (arguments.length === 0) throw new TypeError("Failed to construct 'BroadcastChannel': 1 argument required, but only 0 present.");
      super();
      name = String(name);
      const [number, id] = N.broadcastOpen(name);
      hidden(this, I, { name, number, id });
      const origin = G.location.origin;
      receivers.set(id, (init) => deliver(this, init && Object.assign(init, { origin })));
      N.portStart(id);
    }
    get name() { return this[I].name; }
    postMessage(message) {
      if (arguments.length === 0) throw new TypeError("Failed to execute 'postMessage' on 'BroadcastChannel': 1 argument required, but only 0 present.");
      const s = this[I];
      if (!s.id) throw domError("InvalidStateError", "Failed to execute 'postMessage' on 'BroadcastChannel': Channel is closed");
      N.broadcastPost(s.name, s.number, message);
    }
    close() {
      const s = this[I];
      receivers.delete(s.id);
      N.portClose(s.id);
      s.id = 0;
    }
  }
  defineHandlers(BroadcastChannel.prototype, ["message", "messageerror"]);

  // --- the clone algorithm's view of our objects (see `Hooks` in clone.rs)

  const describe = (v) => {
    if (v === G || isNode(v)) return null;
    if (v instanceof DOMException) return ["DOMException", v.message, v.name, String(v.stack)];
    if (!own.call(v, I)) return undefined;
    const s = v[I];
    if (v instanceof MessagePort) return s.id;
    if (v instanceof File) return ["File", s.bin, s.type, s.name, s.lastModified];
    if (v instanceof Blob) return ["Blob", s.bin, s.type];
    if (v instanceof ImageData) return ["ImageData", v.data, s.w, s.colorSpace];
    return null;
  };
  const revive = (tag, a, b, c, d) => {
    if (tag === "MessagePort") return newPort(a);
    if (tag === "Blob") return blobOf(a, b);
    if (tag === "ImageData") return new ImageData(a, b, undefined, { colorSpace: c });
    if (tag === "File") {
      const f = new File([], c, { type: b, lastModified: d });
      f[I].bin = a;
      return f;
    }
    const e = new DOMException(a, b);
    hidden(e, "stack", c);
    return e;
  };
  N.cloneHooks(describe, revive);

  // --- window.postMessage: a channel from the window to itself

  let self = null;
  const postToWindow = (message, target, transfer) => {
    if (target !== null && typeof target === "object") {
      transfer = transferOption(target);
      target = target.targetOrigin;
    }
    target = target === undefined ? "/" : String(target);
    const origin = G.location.origin;
    if (target !== "*" && target !== "/") {
      try {
        target = new D.URL(target).origin;
      } catch (e) {
        throw domError("SyntaxError", "Failed to execute 'postMessage' on 'Window': Invalid target origin '" + target + "' in a call to 'postMessage'.");
      }
    }
    if (!self) {
      const [from, to] = N.portPair();
      self = { from, targets: [] };
      receivers.set(to, (init) => {
        const { target, origin } = self.targets.shift();
        if (target !== "*" && target !== "/" && target !== G.location.origin) return;
        deliver(G, init && Object.assign(init, { origin, source: G }));
      });
      N.portStart(to);
    }
    N.portPost(self.from, message, sequence(transfer));
    self.targets.push({ target, origin });
  };

  const api = { MessageChannel, MessagePort, BroadcastChannel };
  for (const [name, C] of Object.entries(api)) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  return {
    classes: api,
    methods: {
      structuredClone(value, options) {
        if (arguments.length === 0) throw new TypeError("Failed to execute 'structuredClone' on 'Window': 1 argument required, but only 0 present.");
        return N.structuredClone(value, transferOption(options));
      },
      postMessage(message, targetOrigin, transfer) {
        if (arguments.length === 0) throw new TypeError("Failed to execute 'postMessage' on 'Window': 1 argument required, but only 0 present.");
        postToWindow(message, targetOrigin, transfer);
      },
    },
    clone: (v) => N.structuredClone(v, []),
    // for workers: messages for port `id` are events at `target`
    ports: {
      listen(id, target) {
        receivers.set(id, (init) => deliver(target, init));
        N.portStart(id);
      },
      close(id) {
        receivers.delete(id);
        N.portClose(id);
      },
      transferList,
    },
    // a message for port `id`; `ports` is null when it couldn't be read
    message(id, data, ports) {
      const f = receivers.get(id);
      if (f) f(ports ? { data, ports: Object.freeze(ports) } : null);
    },
  };
}
