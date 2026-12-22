// Worker, and what makes the global object of a worker one. Compiled
// together with dom.js. The threads are in worker.rs.

function installWorker(N, G, D) {
  "use strict";
  const { I, hidden, domError, illegal, fire, URL, Event, ErrorEvent, EventTarget, defineHandlers, classes, ports, builtins, Navigator } = D;

  // running workers: id -> Worker
  const workers = new Map();

  class Worker extends EventTarget {
    constructor(url, options) {
      if (arguments.length === 0) throw new TypeError("Failed to construct 'Worker': 1 argument required, but only 0 present.");
      super();
      options = options || {};
      const type = options.type === undefined ? "classic" : String(options.type);
      if (type !== "classic" && type !== "module") throw new TypeError("Failed to construct 'Worker': The provided value '" + type + "' is not a valid enum value of type WorkerType.");
      const credentials = options.credentials === undefined ? "same-origin" : String(options.credentials);
      if (!["omit", "same-origin", "include"].includes(credentials)) throw new TypeError("Failed to construct 'Worker': The provided value '" + credentials + "' is not a valid enum value of type RequestCredentials.");
      let u;
      try {
        u = new URL(String(url), N.base());
      } catch (e) {
        throw domError("SyntaxError", "Failed to construct 'Worker': '" + url + "' is not a valid URL.");
      }
      if (u.protocol !== "data:" && !N.sameOrigin(u.href)) throw domError("SecurityError", "Failed to construct 'Worker': Script at '" + u.href + "' cannot be accessed from origin '" + G.origin + "'.");
      const [id, port] = N.workerStart(u.href, type === "module", options.name === undefined ? "" : String(options.name), credentials);
      hidden(this, I, { id, port });
      workers.set(id, this);
      ports.listen(port, this);
    }
    postMessage(message, options) {
      if (arguments.length === 0) throw new TypeError("Failed to execute 'postMessage' on 'Worker': 1 argument required, but only 0 present.");
      N.portPost(this[I].port, message, ports.transferList(options));
    }
    terminate() {
      const s = this[I];
      N.workerStop(s.id);
      ended(s);
    }
  }
  defineHandlers(Worker.prototype, ["message", "messageerror", "error"]);
  Object.defineProperty(Worker.prototype, Symbol.toStringTag, { value: "Worker", configurable: true });
  classes.Worker = Worker;

  const ended = (s) => {
    workers.delete(s.id);
    ports.close(s.port);
    s.port = 0;
  };

  // ---------------------------------------------------------- inside a worker

  // what dom.js and the others give to workers too
  const EXPOSED = [
    "self", "origin", "crossOriginIsolated", "performance", "crypto",
    "setTimeout", "setInterval", "clearTimeout", "clearInterval", "requestAnimationFrame", "cancelAnimationFrame", "reportError",
    "atob", "btoa", "fetch", "structuredClone", "queueMicrotask", "addEventListener", "removeEventListener", "dispatchEvent",
    "DOMException", "Event", "CustomEvent", "MessageEvent", "ErrorEvent", "ProgressEvent", "PromiseRejectionEvent", "CloseEvent", "EventTarget",
    "URL", "URLSearchParams", "AbortController", "AbortSignal", "DOMRect", "DOMRectReadOnly", "DOMPoint", "DOMPointReadOnly", "DOMMatrix",
    "DOMMatrixReadOnly", "DOMQuad", "Performance", "PerformanceEntry", "PerformanceMark", "PerformanceMeasure", "PerformanceObserver",
    "Headers", "Request", "Response", "XMLHttpRequest", "XMLHttpRequestEventTarget", "XMLHttpRequestUpload", "Blob", "File", "FileReader",
    "FileReaderSync", "FileList", "FormData", "TextEncoder", "TextDecoder", "Crypto", "CryptoKey", "SubtleCrypto", "MessageChannel",
    "MessagePort", "BroadcastChannel", "WebSocket", "EventSource", "Worker", "ImageData", "ImageBitmap", "createImageBitmap",
    "OffscreenCanvas", "OffscreenCanvasRenderingContext2D", "Path2D", "CanvasGradient", "CanvasPattern", "TextMetrics", "FontFace",
    ...D.streamClasses,
  ];

  let open = null;
  function enterWorker(port, name, isModule, secure) {
    if (open) return open();

    const keep = new Set([...builtins, ...EXPOSED]);
    for (const k of Object.getOwnPropertyNames(G)) if (!keep.has(k)) delete G[k];

    class WorkerGlobalScope extends EventTarget {
      constructor() { illegal(); }
    }
    class DedicatedWorkerGlobalScope extends WorkerGlobalScope {}
    defineHandlers(WorkerGlobalScope.prototype, ["error", "languagechange", "offline", "online", "rejectionhandled", "unhandledrejection"]);
    defineHandlers(DedicatedWorkerGlobalScope.prototype, ["message", "messageerror"]);
    Object.setPrototypeOf(G, DedicatedWorkerGlobalScope.prototype);

    const address = new URL(N.base());
    class WorkerLocation {
      constructor() { illegal(); }
      toString() { return address.href; }
    }
    for (const part of ["href", "origin", "protocol", "host", "hostname", "port", "pathname", "search", "hash"]) {
      Object.defineProperty(WorkerLocation.prototype, part, { get: () => address[part], enumerable: true, configurable: true });
    }
    class WorkerNavigator {
      constructor() { illegal(); }
    }
    for (const k of ["userAgent", "appVersion", "appName", "appCodeName", "product", "platform", "language", "languages", "onLine", "hardwareConcurrency"]) {
      Object.defineProperty(WorkerNavigator.prototype, k, Object.getOwnPropertyDescriptor(Navigator.prototype, k));
    }
    const location = Object.create(WorkerLocation.prototype), navigator = Object.create(WorkerNavigator.prototype);
    hidden(location, I, {});
    hidden(navigator, I, {});

    for (const [k, value] of Object.entries({ WorkerGlobalScope, DedicatedWorkerGlobalScope, WorkerLocation, WorkerNavigator })) {
      Object.defineProperty(value.prototype, Symbol.toStringTag, { value: k, configurable: true });
      Object.defineProperty(G, k, { value, writable: true, configurable: true });
    }
    const origin = N.origin();
    const getters = { self: () => G, location: () => location, navigator: () => navigator };
    for (const [k, get] of Object.entries(getters)) Object.defineProperty(G, k, { get, set() {}, enumerable: true, configurable: true });
    // (these can be replaced)
    for (const [k, value] of Object.entries({ name, origin, isSecureContext: secure })) {
      Object.defineProperty(G, k, { get: () => value, set: (v) => Object.defineProperty(G, k, { value: v, writable: true, enumerable: true, configurable: true }), enumerable: true, configurable: true });
    }
    const methods = {
      postMessage(message, options) {
        if (arguments.length === 0) throw new TypeError("Failed to execute 'postMessage' on 'DedicatedWorkerGlobalScope': 1 argument required, but only 0 present.");
        N.portPost(port, message, ports.transferList(options));
      },
      close() { N.workerClose(); },
      importScripts(...urls) {
        if (isModule) throw new TypeError("Failed to execute 'importScripts' on 'WorkerGlobalScope': Module scripts don't support importScripts().");
        const all = urls.map((url) => {
          try {
            return new URL(String(url), N.base()).href;
          } catch (e) {
            throw domError("SyntaxError", "Failed to execute 'importScripts' on 'WorkerGlobalScope': The URL '" + url + "' is invalid.");
          }
        });
        for (const url of all) {
          const why = N.importScript(url);
          if (why !== undefined) throw domError("NetworkError", "Failed to execute 'importScripts' on 'WorkerGlobalScope': The script at '" + url + "' failed to load: " + why);
        }
      },
    };
    for (const [k, value] of Object.entries(methods)) Object.defineProperty(G, k, { value, writable: true, enumerable: true, configurable: true });

    // errors nobody handles go to the owner
    D.onUnhandled((message, file, line, column) => N.workerError(message, file, line, column));
    open = () => ports.listen(port, G);
  }

  return {
    enterWorker,
    // news about worker `id` (see `worker_event` in worker.rs): it couldn't
    // be loaded, it ended (null), or an error nobody handled
    worker(id, message, filename, lineno, colno) {
      const w = workers.get(id);
      if (!w) return;
      if (message === null) ended(w[I]);
      else if (message === undefined) fire(w, new Event("error"), true);
      else fire(w, new ErrorEvent("error", { message, filename, lineno, colno, cancelable: true }), true);
    },
  };
}
