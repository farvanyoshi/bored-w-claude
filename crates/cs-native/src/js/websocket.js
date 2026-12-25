// WebSocket. Compiled together with dom.js. The protocol is in cs-net
// (ws.rs) and the page's connections in sockets.rs.

function installWebSocket(N, G, D) {
  "use strict";
  const { I, hidden, domError, fire, URL, Event, EventTarget, defineHandlers, classes, blobOf } = D;
  const { Blob } = classes;
  const CONNECTING = 0, OPEN = 1, CLOSING = 2, CLOSED = 3;
  const TOKEN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;

  // connections that aren't closed yet: id -> WebSocket
  const sockets = new Map();

  class CloseEvent extends Event {
    constructor(type, init) {
      super(type, init);
      init = init || {};
      Object.assign(this[I], { wasClean: !!init.wasClean, code: init.code & 0xffff, reason: init.reason === undefined ? "" : String(init.reason) });
    }
    get wasClean() { return this[I].wasClean; }
    get code() { return this[I].code; }
    get reason() { return this[I].reason; }
  }
  for (const k of ["wasClean", "code", "reason"]) Object.defineProperty(CloseEvent.prototype, k, { enumerable: true });

  const fail = (what, name, message) => domError(name, "Failed to " + what + " 'WebSocket': " + message);

  class WebSocket extends EventTarget {
    constructor(url, protocols = []) {
      if (arguments.length === 0) throw new TypeError("Failed to construct 'WebSocket': 1 argument required, but only 0 present.");
      super();
      url = String(url);
      protocols = protocols !== null && typeof protocols === "object" && typeof protocols[Symbol.iterator] === "function" ? [...protocols].map(String) : [String(protocols)];
      let u;
      try {
        u = new URL(url, N.base());
      } catch (e) {
        throw fail("construct", "SyntaxError", "The URL '" + url + "' is invalid.");
      }
      const fragment = u.href.includes("#");
      if (u.protocol === "http:") u.protocol = "ws:";
      else if (u.protocol === "https:") u.protocol = "wss:";
      if (u.protocol !== "ws:" && u.protocol !== "wss:") throw fail("construct", "SyntaxError", "The URL's scheme must be either 'http', 'https', 'ws', or 'wss'. '" + u.protocol.slice(0, -1) + "' is not allowed.");
      if (fragment) throw fail("construct", "SyntaxError", "The URL contains a fragment identifier ('" + u.hash.slice(1) + "'). Fragment identifiers are not allowed in WebSocket URLs.");
      const seen = new Set();
      for (const p of protocols) {
        if (!TOKEN.test(p)) throw fail("construct", "SyntaxError", "The subprotocol '" + p + "' is invalid.");
        if (seen.has(p.toLowerCase())) throw fail("construct", "SyntaxError", "The subprotocol '" + p + "' is duplicated.");
        seen.add(p.toLowerCase());
      }
      const id = N.socketOpen(u.href, protocols);
      hidden(this, I, { id, url: u.href, state: CONNECTING, protocol: "", binaryType: "blob", sent: 0, written: 0 });
      sockets.set(id, this);
    }
    get url() { return this[I].url; }
    get readyState() { return this[I].state; }
    get protocol() { return this[I].protocol; }
    get extensions() { this[I]; return ""; }
    get bufferedAmount() {
      const s = this[I];
      // (what a closed connection didn't send counts for ever)
      if (sockets.has(s.id)) s.written = N.socketWritten(s.id);
      return s.sent - s.written;
    }
    get binaryType() { return this[I].binaryType; }
    set binaryType(v) {
      v = String(v);
      if (v === "blob" || v === "arraybuffer") this[I].binaryType = v;
    }
    send(data) {
      if (arguments.length === 0) throw new TypeError("Failed to execute 'send' on 'WebSocket': 1 argument required, but only 0 present.");
      const s = this[I];
      if (s.state === CONNECTING) throw fail("execute 'send' on", "InvalidStateError", "Still in CONNECTING state.");
      if (data instanceof Blob) data = N.binaryToBuffer(data[I].bin);
      s.sent += N.socketSend(s.state === OPEN ? s.id : 0, data);
    }
    close(code, reason) {
      const s = this[I];
      if (code !== undefined) {
        // [Clamp] unsigned short
        code = Math.min(Math.max(Number(code), 0), 65535) || 0;
        const down = Math.floor(code), rest = code - down;
        code = rest > 0.5 || (rest === 0.5 && down % 2) ? down + 1 : down;
        if (code !== 1000 && !(code >= 3000 && code <= 4999)) throw fail("execute 'close' on", "InvalidAccessError", "The close code must be either 1000, or between 3000 and 4999. " + code + " is neither.");
      }
      if (reason !== undefined) {
        reason = String(reason);
        if (N.utf8Encode(reason).length > 123) throw fail("execute 'close' on", "SyntaxError", "The close reason must not be greater than 123 UTF-8 bytes.");
        if (code === undefined && reason !== "") code = 1000;
      }
      if (s.state >= CLOSING) return;
      s.state = CLOSING;
      N.socketClose(s.id, code, reason === undefined ? "" : reason);
    }
  }
  defineHandlers(WebSocket.prototype, ["open", "error", "close", "message"]);
  for (const [name, value] of Object.entries({ CONNECTING, OPEN, CLOSING, CLOSED })) {
    for (const o of [WebSocket, WebSocket.prototype]) Object.defineProperty(o, name, { value, enumerable: true });
  }

  const api = { WebSocket, CloseEvent };
  for (const [name, C] of Object.entries(api)) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  return {
    classes: api,
    // news about connection `id` (see `socket_event` in sockets.rs)
    socket(id, kind, data, reason, wasClean, failed) {
      const ws = sockets.get(id);
      if (!ws) return;
      const s = ws[I];
      if (kind === "open") {
        s.state = OPEN;
        s.protocol = data;
        fire(ws, new Event("open"), true);
      } else if (kind === "close") {
        s.written = N.socketWritten(id);
        sockets.delete(id);
        s.state = CLOSED;
        if (failed) fire(ws, new Event("error"), true);
        fire(ws, new CloseEvent("close", { code: data, reason, wasClean }), true);
      } else if (s.state === OPEN) {
        if (kind === "binary" && s.binaryType === "blob") data = blobOf(N.bufferToBinary(data), "");
        fire(ws, new D.MessageEvent("message", { data, origin: new URL(s.url).origin }), true);
      }
    },
  };
}
