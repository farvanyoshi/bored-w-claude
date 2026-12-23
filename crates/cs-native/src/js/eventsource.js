// EventSource (server-sent events). Compiled together with dom.js; the
// requests are those of net.js.

function installEventSource(N, G, D) {
  "use strict";
  const { I, hidden, domError, fire, URL, Event, EventTarget, MessageEvent, defineHandlers, streaming } = D;
  const { setTimeout, clearTimeout } = G;
  const CONNECTING = 0, OPEN = 1, CLOSED = 2;
  // ms before connecting again, until the server says otherwise, and the
  // most that failures in a row stretch it to
  const RETRY = 3000, MOST = 60000;
  // characters of an event that doesn't end
  const MAX_EVENT = 64 * 1024 * 1024;
  // ms spent on events before other tasks get their turn
  const TURN = 50;

  class EventSource extends EventTarget {
    constructor(url, init) {
      if (arguments.length === 0) throw new TypeError("Failed to construct 'EventSource': 1 argument required, but only 0 present.");
      super();
      let u;
      try {
        u = new URL(String(url), N.base()).href;
      } catch (e) {
        throw domError("SyntaxError", "Failed to construct 'EventSource': Cannot open an EventSource to '" + url + "'. The URL is invalid.");
      }
      const withCredentials = !!(init && init.withCredentials);
      hidden(this, I, { url: u, withCredentials, state: CONNECTING, id: 0, timer: 0, retry: RETRY, failures: 0, lastId: "" });
      connect(this);
    }
    get url() { return this[I].url; }
    get withCredentials() { return this[I].withCredentials; }
    get readyState() { return this[I].state; }
    close() {
      const s = this[I];
      s.state = CLOSED;
      clearTimeout(s.timer);
      if (s.id) streaming.cancel(s.id);
      s.id = 0;
    }
  }
  defineHandlers(EventSource.prototype, ["open", "message", "error"]);
  for (const [name, value] of Object.entries({ CONNECTING, OPEN, CLOSED })) {
    for (const o of [EventSource, EventSource.prototype]) Object.defineProperty(o, name, { value, enumerable: true });
  }
  Object.defineProperty(EventSource.prototype, Symbol.toStringTag, { value: "EventSource", configurable: true });

  function connect(es) {
    const s = es[I];
    const headers = [["accept", "text/event-stream"]];
    if (s.lastId) headers.push(["last-event-id", s.lastId]);
    const refuse = (why) => {
      if (s.state === CLOSED) return;
      es.close();
      N.log("error", "EventSource's response " + why + ". Aborting the connection.");
      fire(es, new Event("error"), true);
    };
    s.id = streaming.start(s.url, headers, s.withCredentials, (ok, status, statusText, url, redirected, type, flat) => {
      // (what isn't allowed now won't be later)
      if (!ok) return refuse("can't be used");
      if (type === "error") {
        s.failures++;
        return again(es);
      }
      if (status !== 200) return refuse("has the status " + status + " instead of 200");
      const at = flat.findIndex((k, i) => i % 2 === 0 && k.toLowerCase() === "content-type");
      const mime = at < 0 ? "" : flat[at + 1];
      if (!/^\s*text\/event-stream\s*(;|$)/i.test(mime)) return refuse('has the MIME type "' + mime + '" instead of "text/event-stream"');
      s.state = OPEN;
      s.failures = 0;
      const id = s.id;
      const parse = parser(es, new URL(url).origin);
      const next = () => {
        if (s.id === id) streaming.pull(id, piece);
      };
      const piece = (kind, data) => {
        if (s.id !== id) return;
        if (kind !== 0) return again(es);
        parse(N.bufferToBinary(data), next, () => refuse("has an event that is too large"));
      };
      fire(es, new Event("open"), true);
      next();
    });
  }

  function again(es) {
    const s = es[I];
    if (s.state === CLOSED) return;
    s.id = 0;
    s.state = CONNECTING;
    fire(es, new Event("error"), true);
    if (s.state !== CONNECTING) return;
    const wait = s.failures > 1 ? Math.max(s.retry, Math.min(MOST, s.retry * 2 ** Math.min(s.failures - 1, 10))) : s.retry;
    s.timer = setTimeout(() => connect(es), wait);
  }

  // Returns `parse(bytes, done, tooLarge)`, which takes the stream piece by
  // piece and fires its events.
  function parser(es, origin) {
    const s = es[I];
    const id = s.id;
    // the pieces of a line that hasn't ended
    let rest = [], restSize = 0, first = true, afterCR = false;
    let type = "", data = [], size = 0, lastId = s.lastId;

    const line = (bytes) => {
      const text = N.decodeChunk(bytes, "utf-8", false, false, !first)[0];
      first = false;
      if (text === "") return dispatch();
      const colon = text.indexOf(":");
      if (colon === 0) return;
      const field = colon < 0 ? text : text.slice(0, colon);
      const value = colon < 0 ? "" : text.slice(colon + (text[colon + 1] === " " ? 2 : 1));
      if (field === "data") {
        data.push(value);
        size += value.length + 1;
      } else if (field === "event") type = value;
      else if (field === "id" && !value.includes("\0")) lastId = value;
      else if (field === "retry" && /^[0-9]+$/.test(value)) s.retry = Math.min(Number(value), 0x7fffffff);
    };
    const dispatch = () => {
      s.lastId = lastId;
      const e = data.length ? new MessageEvent(type || "message", { data: data.join("\n"), origin, lastEventId: lastId }) : null;
      type = "";
      data = [];
      size = 0;
      if (e) fire(es, e, true);
    };

    return (bytes, done, tooLarge) => {
      if (afterCR && bytes[0] === "\n") bytes = bytes.slice(1);
      afterCR = bytes === "" ? afterCR : bytes.endsWith("\r");
      // the next line feed and carriage return from `at` on; -1: none left
      let at = 0, lf = -2, cr = -2;
      const find = (c, found) => (found === -1 || found >= at ? found : bytes.indexOf(c, at));
      const turn = () => {
        const start = Date.now();
        while (s.id === id) {
          lf = find("\n", lf);
          cr = find("\r", cr);
          const end = cr >= 0 && (lf < 0 || cr < lf) ? cr : lf;
          if (end < 0) break;
          const whole = rest.join("") + bytes.slice(at, end);
          rest = [];
          restSize = 0;
          at = end + (end === cr && lf === cr + 1 ? 2 : 1);
          line(whole);
          if (Date.now() - start > TURN) return setTimeout(turn, 0);
        }
        if (s.id !== id) return;
        rest.push(bytes.slice(at));
        restSize += bytes.length - at;
        if (restSize + size > MAX_EVENT) tooLarge();
        else done();
      };
      turn();
    };
  }

  return { classes: { EventSource } };
}
