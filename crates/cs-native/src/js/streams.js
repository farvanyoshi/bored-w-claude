// The Streams Standard for the native engine: readable (default and byte),
// writable and transform streams, their strategies, and the text codec
// streams. Compiled together with dom.js and set up the first time a page
// touches one of the names it defines (`STREAM_CLASSES`).
//
// The code follows the standard's abstract operations; internal state
// lives under the private symbol `I`. `R` below is a readable stream's
// state, `W` a writable's, `C` a controller's.

const STREAM_CLASSES = [
  "ReadableStream", "ReadableStreamDefaultReader", "ReadableStreamBYOBReader", "ReadableStreamDefaultController", "ReadableByteStreamController", "ReadableStreamBYOBRequest",
  "WritableStream", "WritableStreamDefaultWriter", "WritableStreamDefaultController", "TransformStream", "TransformStreamDefaultController",
  "CountQueuingStrategy", "ByteLengthQueuingStrategy", "TextEncoderStream", "TextDecoderStream",
];

function installStreams(N, G, D) {
  "use strict";
  const { I, hidden, illegal, Promise, then } = D;

  // ---------------------------------------------------------- helpers

  // a promise and the functions that settle it; `done` once it is settled
  const deferred = () => {
    const d = { done: false };
    d.promise = new Promise((resolve, reject) => {
      const once = (f) => (v) => {
        d.done = true;
        f(v);
      };
      d.resolve = once(resolve);
      d.reject = once(reject);
    });
    return d;
  };
  const resolved = (v) => {
    const d = deferred();
    d.resolve(v);
    return d;
  };
  const rejected = (e) => {
    const d = deferred();
    handled(d.promise);
    d.reject(e);
    return d;
  };
  const handled = (p) => {
    then(p, undefined, () => {});
    return p;
  };
  // `d` rejected with `e`: itself if it is still pending, else a new one
  const fail = (d, e) => {
    if (d.done) return rejected(e);
    handled(d.promise);
    d.reject(e);
    return d;
  };
  // call `f` and make a promise of what it does
  const attempt = (f, self, ...args) =>
    new Promise((resolve) => resolve(f === undefined ? undefined : Reflect.apply(f, self, args)));
  const method = (o, name) => {
    const f = o[name];
    if (f === undefined) return undefined;
    if (typeof f !== "function") throw new TypeError("'" + name + "' is not a function");
    return f;
  };
  const dict = (v, what) => {
    if (v === undefined || v === null) return {};
    if (typeof v !== "object" && typeof v !== "function") throw new TypeError(what + " is not an object");
    return v;
  };
  const isA = (o, C) => o instanceof C && o[I] !== undefined;
  const state = (o, C) => {
    if (!isA(o, C)) throw new TypeError("Illegal invocation");
    return o[I];
  };
  const isView = (v) => ArrayBuffer.isView(v);
  // a copy-free move: the page's reference to the buffer is detached
  const transfer = (buffer) => {
    if (buffer.detached) throw new TypeError("The ArrayBuffer is detached");
    return buffer.transfer();
  };

  // a queuing strategy as { hwm, size }, either undefined
  const strategyOf = (v) => {
    v = dict(v, "The strategy");
    const hwm = v.highWaterMark;
    return { hwm: hwm === undefined ? undefined : +hwm, size: method(v, "size") };
  };
  const highWaterMark = ({ hwm }, fallback) => {
    if (hwm === undefined) return fallback;
    if (!(hwm >= 0)) throw new RangeError("Invalid highWaterMark");
    return hwm;
  };
  const sizeFunction = ({ size }) => (size ? (chunk) => size(chunk) : () => 1);

  // a queue with the total size of what is in it
  const newQueue = (s) => {
    s.queue = [];
    s.total = 0;
  };
  const enqueueSized = (s, value, size) => {
    size = +size;
    if (!(size >= 0) || size === Infinity) throw new RangeError("Invalid chunk size");
    s.queue.push({ value, size });
    s.total += size;
  };
  const dequeue = (s) => {
    const e = s.queue.shift();
    s.total = Math.max(0, s.total - e.size);
    return e.value;
  };

  // ---------------------------------------------------------- readable

  const newReadable = () => {
    const stream = Object.create(ReadableStream.prototype);
    hidden(stream, I, { state: "readable", reader: null, error: undefined, disturbed: false, ctrl: null });
    return stream;
  };

  // make a stream from functions (`pull` and `cancel` return promises)
  const createReadable = (pull, cancel, hwm = 1, size = () => 1) => {
    const stream = newReadable();
    setupDefault(stream, Object.create(ReadableStreamDefaultController.prototype), undefined, pull, cancel, hwm, size);
    return stream;
  };
  const createByteReadable = (pull, cancel, hwm = 0) => {
    const stream = newReadable();
    setupByte(stream, Object.create(ReadableByteStreamController.prototype), undefined, pull, cancel, hwm, undefined);
    return stream;
  };

  const isLocked = (stream) => stream[I].reader !== null;

  const readableClose = (R) => {
    R.state = "closed";
    const reader = R.reader;
    if (!reader) return;
    reader.closed.resolve(undefined);
    if (!reader.byob) for (const r of reader.requests.splice(0)) r.close();
  };
  const readableError = (R, e) => {
    R.state = "errored";
    R.error = e;
    const reader = R.reader;
    if (!reader) return;
    handled(reader.closed.promise);
    reader.closed.reject(e);
    for (const r of reader.requests.splice(0)) r.error(e);
  };
  const readableCancel = (stream, reason) => {
    const R = stream[I];
    R.disturbed = true;
    if (R.state === "closed") return Promise.resolve();
    if (R.state === "errored") return Promise.reject(R.error);
    readableClose(R);
    const reader = R.reader;
    if (reader && reader.byob) for (const r of reader.requests.splice(0)) r.close(undefined);
    const C = R.ctrl;
    if (C.bytes) dropPending(C);
    newQueue(C);
    const p = C.cancel(reason);
    clearAlgorithms(C);
    return then(p, () => undefined);
  };
  const clearAlgorithms = (C) => {
    C.pull = C.cancel = C.size = undefined;
  };

  // --- default controller

  const desired = (C) => {
    const st = C.stream[I].state;
    return st === "errored" ? null : st === "closed" ? 0 : C.hwm - C.total;
  };
  const canEnqueue = (C) => !C.closeRequested && C.stream[I].state === "readable";
  const shouldPull = (C) => {
    if (!canEnqueue(C) || !C.started) return false;
    const reader = C.stream[I].reader;
    if (reader && reader.requests.length > 0) return true;
    return C.hwm - C.total > 0;
  };
  const callPull = (C) => {
    if (!shouldPull(C)) return;
    if (C.pulling) {
      C.pullAgain = true;
      return;
    }
    C.pulling = true;
    then(
      C.pull(),
      () => {
        C.pulling = false;
        if (C.pullAgain) {
          C.pullAgain = false;
          callPull(C);
        }
      },
      (e) => controllerError(C, e),
    );
  };
  const controllerError = (C, e) => {
    const R = C.stream[I];
    if (R.state !== "readable") return;
    if (C.bytes) dropPending(C);
    newQueue(C);
    clearAlgorithms(C);
    readableError(R, e);
  };
  const startController = (stream, controller, C, start) => {
    hidden(controller, I, C);
    stream[I].ctrl = C;
    then(
      attemptStart(start),
      () => {
        C.started = true;
        callPull(C);
      },
      (e) => controllerError(C, e),
    );
  };
  // an exception from start() leaves the constructor; a rejection doesn't
  const attemptStart = (start) => {
    const v = start ? start() : undefined;
    return new Promise((resolve) => resolve(v));
  };

  const setupDefault = (stream, controller, start, pull, cancel, hwm, size) => {
    const C = { stream, controller, bytes: false, started: false, closeRequested: false, pulling: false, pullAgain: false, pull, cancel, hwm, size };
    newQueue(C);
    startController(stream, controller, C, start);
    return C;
  };
  const defaultClose = (C) => {
    if (!canEnqueue(C)) return;
    C.closeRequested = true;
    if (C.queue.length === 0) {
      clearAlgorithms(C);
      readableClose(C.stream[I]);
    }
  };
  const defaultEnqueue = (C, chunk) => {
    if (!canEnqueue(C)) return;
    const reader = C.stream[I].reader;
    if (reader && reader.requests.length > 0) {
      reader.requests.shift().chunk(chunk);
    } else {
      try {
        enqueueSized(C, chunk, C.size(chunk));
      } catch (e) {
        controllerError(C, e);
        throw e;
      }
    }
    callPull(C);
  };
  const defaultPull = (C, request) => {
    if (C.queue.length > 0) {
      const chunk = dequeue(C);
      if (C.closeRequested && C.queue.length === 0) {
        clearAlgorithms(C);
        readableClose(C.stream[I]);
      } else {
        callPull(C);
      }
      request.chunk(chunk);
    } else {
      C.stream[I].reader.requests.push(request);
      callPull(C);
    }
  };

  class ReadableStreamDefaultController {
    constructor() { illegal(); }
    get desiredSize() { return desired(state(this, ReadableStreamDefaultController)); }
    close() {
      const C = state(this, ReadableStreamDefaultController);
      if (!canEnqueue(C)) throw new TypeError("The stream is not in a state that permits close");
      defaultClose(C);
    }
    enqueue(chunk) {
      const C = state(this, ReadableStreamDefaultController);
      if (!canEnqueue(C)) throw new TypeError("The stream is not in a state that permits enqueue");
      defaultEnqueue(C, chunk);
    }
    error(e) { controllerError(state(this, ReadableStreamDefaultController), e); }
  }

  // --- byte controller
  //
  // The queue holds { buffer, offset, length }; `pending` holds the "pull
  // into" descriptors, the reads waiting to be filled:
  // { buffer, size (of the buffer), offset, length, filled, min, unit, View, type }.

  const setupByte = (stream, controller, start, pull, cancel, hwm, auto) => {
    const C = { stream, controller, bytes: true, started: false, closeRequested: false, pulling: false, pullAgain: false, pull, cancel, hwm, auto, pending: [], request: null };
    newQueue(C);
    startController(stream, controller, C, start);
    return C;
  };
  const dropPending = (C) => {
    dropRequest(C);
    C.pending = [];
  };
  const dropRequest = (C) => {
    if (!C.request) return;
    C.request[I].ctrl = null;
    C.request[I].view = null;
    C.request = null;
  };
  const queueBytes = (C, buffer, offset, length) => {
    C.queue.push({ buffer, offset, length });
    C.total += length;
  };
  const copyBytes = (to, at, from, offset, length) => {
    new Uint8Array(to, at, length).set(new Uint8Array(from, offset, length));
  };
  // move queued bytes into `d`; true when it may be handed out
  const fillFromQueue = (C, d) => {
    const most = Math.min(C.total, d.length - d.filled);
    let left = most, ready = false;
    const aligned = d.filled + most - ((d.filled + most) % d.unit);
    if (aligned >= d.min) {
      left = aligned - d.filled;
      ready = true;
    }
    while (left > 0) {
      const head = C.queue[0];
      const n = Math.min(left, head.length);
      copyBytes(d.buffer, d.offset + d.filled, head.buffer, head.offset, n);
      if (n === head.length) C.queue.shift();
      else {
        head.offset += n;
        head.length -= n;
      }
      C.total -= n;
      d.filled += n;
      left -= n;
    }
    return ready;
  };
  const viewOf = (d) => new d.View(transfer(d.buffer), d.offset, d.filled / d.unit);
  const commit = (C, d) => {
    const R = C.stream[I];
    const done = R.state === "closed";
    const view = viewOf(d);
    const r = R.reader.requests.shift();
    if (done) r.close(R.reader.byob ? view : undefined);
    else r.chunk(view);
  };
  const fillPending = (C) => {
    const ready = [];
    while (C.pending.length && C.total > 0 && fillFromQueue(C, C.pending[0])) ready.push(C.pending.shift());
    return ready;
  };
  const drained = (C) => {
    if (C.total === 0 && C.closeRequested) {
      clearAlgorithms(C);
      readableClose(C.stream[I]);
    } else {
      callPull(C);
    }
  };
  const byteClose = (C) => {
    if (!canEnqueue(C)) return;
    if (C.total > 0) {
      C.closeRequested = true;
      return;
    }
    const d = C.pending[0];
    if (d && d.filled % d.unit !== 0) {
      const e = new TypeError("Insufficient bytes to fill elements in the given buffer");
      controllerError(C, e);
      throw e;
    }
    C.closeRequested = true;
    clearAlgorithms(C);
    readableClose(C.stream[I]);
  };
  const byteEnqueue = (C, view) => {
    if (!canEnqueue(C)) return;
    const { byteOffset: offset, byteLength: length } = view;
    const reader = C.stream[I].reader;
    const first = C.pending[0];
    if (first && first.buffer.detached) throw new TypeError("The BYOB request's buffer has been detached");
    const buffer = transfer(view.buffer);
    if (first) {
      dropRequest(C);
      first.buffer = transfer(first.buffer);
      if (first.type === "none") releaseHead(C, first);
    }
    if (reader && !reader.byob) {
      // reads waiting for bytes already queued, then this chunk
      while (reader.requests.length && C.total > 0) giveQueued(C, reader.requests.shift());
      if (reader.requests.length === 0) {
        queueBytes(C, buffer, offset, length);
      } else {
        if (C.pending.length) C.pending.shift();
        reader.requests.shift().chunk(new Uint8Array(buffer, offset, length));
      }
    } else {
      queueBytes(C, buffer, offset, length);
      if (reader) for (const d of fillPending(C)) commit(C, d);
    }
    callPull(C);
  };
  // close, and answer the reads that are waiting for bytes
  const byteFinish = (C) => {
    if (!canEnqueue(C)) return;
    byteClose(C);
    if (C.pending.length) respond(C, 0);
  };
  // a read into a buffer whose reader is gone: what it got goes back
  const releaseHead = (C, d) => {
    if (d.filled > 0) queueBytes(C, d.buffer.slice(d.offset, d.offset + d.filled), 0, d.filled);
    C.pending.shift();
  };
  const giveQueued = (C, request) => {
    const e = C.queue.shift();
    C.total -= e.length;
    drained(C);
    request.chunk(new Uint8Array(e.buffer, e.offset, e.length));
  };
  const bytePull = (C, request) => {
    if (C.total > 0) return giveQueued(C, request);
    if (C.auto !== undefined) {
      let buffer;
      try {
        buffer = new ArrayBuffer(C.auto);
      } catch (e) {
        return request.error(e);
      }
      C.pending.push({ buffer, size: C.auto, offset: 0, length: C.auto, filled: 0, min: 1, unit: 1, View: Uint8Array, type: "default" });
    }
    C.stream[I].reader.requests.push(request);
    callPull(C);
  };
  const pullInto = (C, view, min, request) => {
    const R = C.stream[I];
    const View = view.constructor;
    const unit = View === DataView ? 1 : View.BYTES_PER_ELEMENT;
    const { byteOffset: offset, byteLength: length } = view;
    let buffer;
    try {
      buffer = transfer(view.buffer);
    } catch (e) {
      return request.error(e);
    }
    const d = { buffer, size: buffer.byteLength, offset, length, filled: 0, min: min * unit, unit, View, type: "byob" };
    if (C.pending.length) {
      C.pending.push(d);
      R.reader.requests.push(request);
      return;
    }
    if (R.state === "closed") return request.close(new View(d.buffer, d.offset, 0));
    if (C.total > 0) {
      if (fillFromQueue(C, d)) {
        const v = viewOf(d);
        drained(C);
        return request.chunk(v);
      }
      if (C.closeRequested) {
        const e = new TypeError("Insufficient bytes to fill elements in the given buffer");
        controllerError(C, e);
        return request.error(e);
      }
    }
    C.pending.push(d);
    R.reader.requests.push(request);
    callPull(C);
  };
  const respond = (C, written) => {
    const d = C.pending[0];
    const R = C.stream[I];
    dropRequest(C);
    if (R.state === "closed") {
      if (d.type === "none") C.pending.shift();
      if (R.reader && R.reader.byob) while (R.reader.requests.length) commit(C, C.pending.shift());
    } else {
      d.filled += written;
      if (d.type === "none") {
        releaseHead(C, d);
        for (const x of R.reader ? fillPending(C) : []) commit(C, x);
      } else if (d.filled >= d.min) {
        C.pending.shift();
        const extra = d.filled % d.unit;
        if (extra > 0) {
          const end = d.offset + d.filled;
          queueBytes(C, d.buffer.slice(end - extra, end), 0, extra);
          d.filled -= extra;
        }
        const more = fillPending(C);
        commit(C, d);
        for (const x of more) commit(C, x);
      }
    }
    callPull(C);
  };

  const respondWithView = (C, view) => {
    const d = C.pending[0];
    if (C.stream[I].state === "closed") {
      if (view.byteLength !== 0) throw new TypeError("The view must be empty when the stream is closed");
    } else if (view.byteLength === 0) {
      throw new TypeError("The view must not be empty");
    }
    if (d.offset + d.filled !== view.byteOffset || d.size !== view.buffer.byteLength || d.filled + view.byteLength > d.length) {
      throw new RangeError("The view does not match the BYOB request");
    }
    const n = view.byteLength;
    d.buffer = transfer(view.buffer);
    respond(C, n);
  };
  // the request for the first pending read, or null
  const byobRequest = (C) => {
    if (!C.request && C.pending.length) {
      const d = C.pending[0];
      C.request = Object.create(ReadableStreamBYOBRequest.prototype);
      hidden(C.request, I, { ctrl: C, view: new Uint8Array(d.buffer, d.offset + d.filled, d.length - d.filled) });
    }
    return C.request;
  };

  class ReadableStreamBYOBRequest {
    constructor() { illegal(); }
    get view() { return state(this, ReadableStreamBYOBRequest).view; }
    respond(bytesWritten) {
      const { ctrl: C, view } = state(this, ReadableStreamBYOBRequest);
      if (!C) throw new TypeError("This BYOB request has been invalidated");
      const n = Math.trunc(+bytesWritten);
      if (!(n >= 0)) throw new TypeError("Invalid number of bytes");
      if (view.buffer.detached) throw new TypeError("The BYOB request's buffer has been detached");
      const d = C.pending[0];
      if (C.stream[I].state === "closed") {
        if (n !== 0) throw new TypeError("bytesWritten must be 0 when the stream is closed");
      } else {
        if (n === 0) throw new TypeError("bytesWritten must be greater than 0");
        if (d.filled + n > d.length) throw new RangeError("bytesWritten out of range");
      }
      d.buffer = transfer(d.buffer);
      respond(C, n);
    }
    respondWithNewView(view) {
      const { ctrl: C } = state(this, ReadableStreamBYOBRequest);
      if (!isView(view)) throw new TypeError("Not an ArrayBufferView");
      if (!C) throw new TypeError("This BYOB request has been invalidated");
      if (view.buffer.detached) throw new TypeError("The view's buffer has been detached");
      respondWithView(C, view);
    }
  }

  class ReadableByteStreamController {
    constructor() { illegal(); }
    get byobRequest() { return byobRequest(state(this, ReadableByteStreamController)); }
    get desiredSize() { return desired(state(this, ReadableByteStreamController)); }
    close() {
      const C = state(this, ReadableByteStreamController);
      if (!canEnqueue(C)) throw new TypeError("The stream is not in a state that permits close");
      byteClose(C);
    }
    enqueue(chunk) {
      const C = state(this, ReadableByteStreamController);
      if (!isView(chunk)) throw new TypeError("The chunk is not an ArrayBufferView");
      if (chunk.byteLength === 0) throw new TypeError("The chunk is empty");
      if (!canEnqueue(C)) throw new TypeError("The stream is not in a state that permits enqueue");
      byteEnqueue(C, chunk);
    }
    error(e) { controllerError(state(this, ReadableByteStreamController), e); }
  }

  // --- readers: { stream, requests, closed, byob }. A request is
  // { chunk(value), close(value), error(e) }.

  const lockReader = (reader, stream, byob) => {
    if (isLocked(stream)) throw new TypeError("The stream is already locked to a reader");
    const R = stream[I];
    const s = { stream, requests: [], byob, closed: R.state === "readable" ? deferred() : R.state === "closed" ? resolved(undefined) : rejected(R.error) };
    hidden(reader, I, s);
    R.reader = s;
    return s;
  };
  const release = (s) => {
    const R = s.stream[I];
    const e = new TypeError("The reader was released");
    s.closed = fail(s.closed, e);
    const C = R.ctrl;
    if (C.bytes && C.pending.length) {
      // the buffer being filled stays, but nobody waits for it
      C.pending[0].type = "none";
      C.pending = [C.pending[0]];
    }
    R.reader = null;
    s.stream = null;
    for (const r of s.requests.splice(0)) r.error(e);
  };
  const readerRead = (s, request) => {
    const R = s.stream[I];
    R.disturbed = true;
    if (R.state === "closed") request.close();
    else if (R.state === "errored") request.error(R.error);
    else if (R.ctrl.bytes) bytePull(R.ctrl, request);
    else defaultPull(R.ctrl, request);
  };
  const readPromise = (s) =>
    new Promise((resolve, reject) => {
      readerRead(s, {
        chunk: (value) => resolve({ value, done: false }),
        close: () => resolve({ value: undefined, done: true }),
        error: reject,
      });
    });
  const noStream = () => new TypeError("The reader has been released");
  const genericReader = (C) => ({
    get closed() {
      const s = this[I];
      return this instanceof C && s ? s.closed.promise : Promise.reject(new TypeError("Illegal invocation"));
    },
    cancel(reason) {
      const s = this[I];
      return this instanceof C && s && s.stream ? readableCancel(s.stream, reason) : Promise.reject(noStream());
    },
  });

  class ReadableStreamDefaultReader {
    constructor(stream) {
      state(stream, ReadableStream);
      lockReader(this, stream, false);
    }
    read() {
      const s = this[I];
      if (!(this instanceof ReadableStreamDefaultReader) || !s || !s.stream) return Promise.reject(noStream());
      return readPromise(s);
    }
    releaseLock() {
      const s = state(this, ReadableStreamDefaultReader);
      if (s.stream) release(s);
    }
  }
  D.define(ReadableStreamDefaultReader.prototype, genericReader(ReadableStreamDefaultReader));

  class ReadableStreamBYOBReader {
    constructor(stream) {
      if (!state(stream, ReadableStream).ctrl.bytes) throw new TypeError("The stream is not a byte stream");
      lockReader(this, stream, true);
    }
    read(view, options) {
      return new Promise((resolve, reject) => {
        const s = this[I];
        if (!isView(view)) throw new TypeError("Not an ArrayBufferView");
        if (view.buffer.detached) throw new TypeError("The view's buffer has been detached");
        if (view.byteLength === 0) throw new TypeError("The view must not be empty");
        const min = options && options.min !== undefined ? Math.trunc(+options.min) : 1;
        if (!(min >= 1)) throw new TypeError("'min' must be greater than 0");
        if (min > (view.length === undefined ? view.byteLength : view.length)) throw new RangeError("'min' is larger than the view");
        if (!s.stream) throw noStream();
        const R = s.stream[I];
        R.disturbed = true;
        if (R.state === "errored") throw R.error;
        pullInto(R.ctrl, view, min, {
          chunk: (value) => resolve({ value, done: false }),
          close: (value) => resolve({ value, done: true }),
          error: reject,
        });
      });
    }
    releaseLock() {
      const s = state(this, ReadableStreamBYOBReader);
      if (s.stream) release(s);
    }
  }
  D.define(ReadableStreamBYOBReader.prototype, genericReader(ReadableStreamBYOBReader));

  // --- tee

  // The branches of a byte stream are byte streams, each with bytes of its
  // own; a read into a buffer on a branch becomes one on the source.
  // `clone` copies the second branch's chunks.
  const tee = (stream, clone) => {
    const source = stream[I].ctrl;
    const bytes = source.bytes;
    const both = deferred();
    const branches = [];
    const gone = [false, false], again = [false, false], reasons = [];
    const each = (f) => branches.forEach((b, i) => gone[i] || f(b[I].ctrl, i));
    const finish = () => {
      if (!gone[0] || !gone[1]) both.resolve();
    };
    let reading = false, reader;
    const lock = (byob) => {
      if (reader && reader.byob === byob) return;
      if (reader) release(reader);
      const mine = (reader = lockReader({}, stream, byob));
      then(mine.closed.promise, undefined, (e) => {
        if (reader !== mine) return;
        for (const b of branches) controllerError(b[I].ctrl, e);
        finish();
      });
    };
    // hand out a chunk in a microtask, then see who wants more
    const deliver = (f) =>
      queueMicrotask(() => {
        again.fill(false);
        f();
        reading = false;
        if (again[0]) pull(0);
        else if (bytes && again[1]) pull(1);
      });
    const failed = () => {
      reading = false;
    };
    const plain = {
      chunk(v) {
        deliver(() => {
          let second = v;
          if (bytes && !gone[0] && !gone[1]) second = v.slice();
          else if (clone && !bytes && !gone[1]) {
            try {
              second = clone(v);
            } catch (e) {
              for (const b of branches) controllerError(b[I].ctrl, e);
              return both.resolve(readableCancel(stream, e));
            }
          }
          each((C, i) => (bytes ? byteEnqueue : defaultEnqueue)(C, i ? second : v));
        });
      },
      close() {
        reading = false;
        each(bytes ? byteFinish : defaultClose);
        finish();
      },
      error: failed,
    };
    // branch `i` wants its buffer filled
    const into = (i) => ({
      chunk(v) {
        deliver(() => {
          const copy = gone[1 - i] ? null : v.slice();
          if (!gone[i]) respondWithView(branches[i][I].ctrl, v);
          if (copy) byteEnqueue(branches[1 - i][I].ctrl, copy);
        });
      },
      close(v) {
        reading = false;
        each(byteClose);
        if (v !== undefined) {
          const other = branches[1 - i][I].ctrl;
          if (!gone[i]) respondWithView(branches[i][I].ctrl, v);
          if (!gone[1 - i] && other.pending.length) respond(other, 0);
        }
        finish();
      },
      error: failed,
    });
    const pull = (i) => {
      if (reading) {
        again[i] = true;
        return Promise.resolve();
      }
      reading = true;
      const request = bytes ? byobRequest(branches[i][I].ctrl) : null;
      lock(request !== null);
      if (request) {
        stream[I].disturbed = true;
        pullInto(source, request[I].view, 1, into(i));
      } else {
        readerRead(reader, plain);
      }
      return Promise.resolve();
    };
    const cancel = (i, reason) => {
      gone[i] = true;
      reasons[i] = reason;
      if (gone[1 - i]) both.resolve(readableCancel(stream, reasons));
      return both.promise;
    };
    for (const i of [0, 1]) {
      branches.push((bytes ? createByteReadable : createReadable)(() => pull(bytes ? i : 0), (reason) => cancel(i, reason)));
    }
    lock(false);
    return branches;
  };

  // --- pipeTo

  const pipe = (source, dest, preventClose, preventAbort, preventCancel, signal) => {
    const reader = lockReader({}, source, false);
    const writer = lockWriter({}, dest);
    const R = source[I], W = dest[I];
    R.disturbed = true;
    const result = deferred();
    let ending = false, writes = Promise.resolve();
    const onAbort = () => {
      const e = signal.reason;
      const actions = [];
      if (!preventAbort) actions.push(() => (W.state === "writable" ? writableAbort(dest, e) : Promise.resolve()));
      if (!preventCancel) actions.push(() => (R.state === "readable" ? readableCancel(source, e) : Promise.resolve()));
      end(() => Promise.all(actions.map((a) => a())), true, e);
    };
    const settle = (failed, e) => {
      releaseWriter(writer);
      release(reader);
      if (signal) signal.removeEventListener("abort", onAbort);
      if (failed) result.reject(e);
      else result.resolve(undefined);
    };
    // every chunk already read is written before the pipe ends
    const end = (action, failed, e) => {
      if (ending) return;
      ending = true;
      const go = () => {
        if (!action) return settle(failed, e);
        then(action(), () => settle(failed, e), (e2) => settle(true, e2));
      };
      if (W.state === "writable" && !closing(W)) {
        const wait = () => {
          const last = writes;
          return then(last, () => (last === writes ? undefined : wait()));
        };
        then(wait(), go);
      } else go();
    };
    const step = () => {
      if (ending) return;
      then(writer.ready.promise, () => {
        if (ending) return;
        readerRead(reader, {
          chunk(v) {
            writes = new Promise((done) => {
              queueMicrotask(() => {
                then(writerWrite(writer, v), done, done);
                step();
              });
            });
          },
          close() {},
          error() {},
        });
      }, () => {});
    };
    if (signal) {
      if (signal.aborted) {
        onAbort();
        return result.promise;
      }
      signal.addEventListener("abort", onAbort);
    }
    const sourceError = (e) => (preventAbort ? end(null, true, e) : end(() => writableAbort(dest, e), true, e));
    const destError = (e) => (preventCancel ? end(null, true, e) : end(() => readableCancel(source, e), true, e));
    if (R.state === "errored") sourceError(R.error);
    else then(reader.closed.promise, undefined, sourceError);
    if (W.state === "errored") destError(W.error);
    else then(writer.closed.promise, undefined, destError);
    const sourceClosed = () => (preventClose ? end() : end(() => closeWithErrors(writer)));
    if (R.state === "closed") sourceClosed();
    else then(reader.closed.promise, sourceClosed, () => {});
    if (closing(W) || W.state === "closed") {
      destError(new TypeError("The destination stream closed before all the data could be piped to it"));
    }
    step();
    return result.promise;
  };

  class ReadableStream {
    constructor(source, strategy) {
      if (source === null) throw new TypeError("Failed to construct 'ReadableStream': the underlying source is null");
      if (source !== undefined) dict(source, "The underlying source");
      strategy = strategyOf(strategy);
      source = dict(source);
      const auto = source.autoAllocateChunkSize;
      const cancel = method(source, "cancel"), pull = method(source, "pull"), start = method(source, "start");
      const type = source.type;
      if (type !== undefined && String(type) !== "bytes") throw new TypeError("Failed to construct 'ReadableStream': invalid type");
      hidden(this, I, { state: "readable", reader: null, error: undefined, disturbed: false, ctrl: null });
      const bytes = type !== undefined;
      const controller = Object.create((bytes ? ReadableByteStreamController : ReadableStreamDefaultController).prototype);
      const starts = start && (() => Reflect.apply(start, source, [controller]));
      const pulls = () => attempt(pull, source, controller);
      const cancels = (reason) => attempt(cancel, source, reason);
      if (bytes) {
        if (strategy.size !== undefined) throw new RangeError("The strategy for a byte stream cannot have a size function");
        if (auto !== undefined && !(Math.trunc(+auto) > 0)) throw new TypeError("autoAllocateChunkSize must be greater than 0");
        setupByte(this, controller, starts, pulls, cancels, highWaterMark(strategy, 0), auto === undefined ? undefined : Math.trunc(+auto));
      } else {
        const size = sizeFunction(strategy);
        setupDefault(this, controller, starts, pulls, cancels, highWaterMark(strategy, 1), size);
      }
    }
    static from(iterable) {
      const isObject = (v, what) => {
        if (v === null || (typeof v !== "object" && typeof v !== "function")) throw new TypeError("ReadableStream.from: " + what + " is not an object");
        return v;
      };
      isObject(iterable, "the argument");
      let make = iterable[Symbol.asyncIterator];
      if (make === undefined || make === null) make = iterable[Symbol.iterator];
      if (typeof make !== "function") throw new TypeError("ReadableStream.from: not iterable");
      const it = isObject(Reflect.apply(make, iterable, []), "the iterator");
      const next = it.next;
      const stream = createReadable(
        () =>
          then(attempt(next, it), (r) => {
            if (isObject(r, "the result").done) return defaultClose(stream[I].ctrl);
            return then(Promise.resolve(r.value), (v) => defaultEnqueue(stream[I].ctrl, v));
          }),
        (reason) => {
          const back = it.return;
          if (back === undefined || back === null) return Promise.resolve();
          return then(attempt(back, it, reason), (r) => void isObject(r, "the result"));
        },
        0,
      );
      return stream;
    }
    get locked() {
      state(this, ReadableStream);
      return isLocked(this);
    }
    cancel(reason) {
      if (!isA(this, ReadableStream)) return Promise.reject(new TypeError("Illegal invocation"));
      if (isLocked(this)) return Promise.reject(new TypeError("Cannot cancel a locked stream"));
      return readableCancel(this, reason);
    }
    getReader(options) {
      state(this, ReadableStream);
      const mode = dict(options, "The options").mode;
      if (mode === undefined) return new ReadableStreamDefaultReader(this);
      if (String(mode) !== "byob") throw new TypeError("Invalid reader mode");
      return new ReadableStreamBYOBReader(this);
    }
    pipeTo(dest, options) {
      try {
        state(this, ReadableStream);
        if (!isA(dest, WritableStream)) throw new TypeError("The destination is not a WritableStream");
        const o = pipeOptions(options);
        if (isLocked(this) || dest[I].writer) throw new TypeError("Cannot pipe a locked stream");
        return pipe(this, dest, ...o);
      } catch (e) {
        return Promise.reject(e);
      }
    }
    pipeThrough(pair, options) {
      state(this, ReadableStream);
      const readable = dict(pair, "The transform").readable;
      if (!isA(readable, ReadableStream)) throw new TypeError("'readable' is not a ReadableStream");
      const writable = pair.writable;
      if (!isA(writable, WritableStream)) throw new TypeError("'writable' is not a WritableStream");
      const o = pipeOptions(options);
      if (isLocked(this) || writable[I].writer) throw new TypeError("Cannot pipe a locked stream");
      handled(pipe(this, writable, ...o));
      return readable;
    }
    tee() {
      state(this, ReadableStream);
      return tee(this);
    }
    values(options) {
      state(this, ReadableStream);
      const it = Object.create(ReadableStreamAsyncIterator);
      hidden(it, I, { reader: lockReader({}, this, false), keep: !!(options && options.preventCancel), last: undefined, done: false });
      return it;
    }
  }
  const pipeOptions = (o) => {
    o = dict(o, "The options");
    const abort = !!o.preventAbort, cancel = !!o.preventCancel, close = !!o.preventClose;
    if (o.signal !== undefined && !(o.signal instanceof G.AbortSignal)) throw new TypeError("'signal' is not an AbortSignal");
    return [close, abort, cancel, o.signal];
  };
  Object.defineProperty(ReadableStream.prototype, Symbol.asyncIterator, { value: ReadableStream.prototype.values, writable: true, configurable: true });

  // one step after another, however the calls overlap
  const inTurn = (s, f) => {
    s.last = s.last ? then(s.last, f, f) : f();
    return s.last;
  };
  const ReadableStreamAsyncIterator = Object.setPrototypeOf(
    {
      next() {
        const s = this[I];
        return inTurn(s, () => {
          if (s.done) return Promise.resolve({ value: undefined, done: true });
          const end = () => {
            s.done = true;
            release(s.reader);
          };
          const p = new Promise((resolve, reject) => {
            readerRead(s.reader, {
              chunk: (value) => resolve({ value, done: false }),
              close: () => {
                end();
                resolve({ value: undefined, done: true });
              },
              error: (e) => {
                end();
                reject(e);
              },
            });
          });
          return then(p, (r) => r);
        });
      },
      return(value) {
        const s = this[I];
        return inTurn(s, () => {
          if (s.done) return Promise.resolve({ value, done: true });
          s.done = true;
          const p = s.keep ? Promise.resolve() : readableCancel(s.reader.stream, value);
          release(s.reader);
          return then(p, () => ({ value, done: true }));
        });
      },
    },
    Object.getPrototypeOf(Object.getPrototypeOf(async function* () {}).prototype),
  );

  // ---------------------------------------------------------- writable
  //
  // W: { state: writable | erroring | errored | closed, error, writer, ctrl,
  // writes (deferreds), inFlight, closeReq, closing, abort, pressure }

  const newWritable = () => ({ state: "writable", error: undefined, writer: null, ctrl: null, writes: [], inFlight: null, closeReq: null, closing: null, abort: null, pressure: false });

  const createWritable = (start, write, close, abort, hwm, size) => {
    const stream = Object.create(WritableStream.prototype);
    hidden(stream, I, newWritable());
    setupWritable(stream, Object.create(WritableStreamDefaultController.prototype), start, write, close, abort, hwm, size);
    return stream;
  };
  const setupWritable = (stream, controller, start, write, close, abort, hwm, size) => {
    const C = { stream, started: false, write, close, abort, hwm, size, controller: new G.AbortController() };
    newQueue(C);
    hidden(controller, I, C);
    const W = stream[I];
    W.ctrl = C;
    setPressure(W, C.hwm - C.total <= 0);
    then(
      attemptStart(start),
      () => {
        C.started = true;
        advance(C);
      },
      (e) => {
        C.started = true;
        dealWithRejection(W, e);
      },
    );
  };
  // is close() under way or asked for?
  const closing = (W) => W.closeReq !== null || W.closing !== null;
  const setPressure = (W, on) => {
    const w = W.writer;
    if (w && on !== W.pressure) {
      if (on) w.ready = deferred();
      else w.ready.resolve(undefined);
    }
    W.pressure = on;
  };
  const startErroring = (W, e) => {
    const C = W.ctrl;
    W.state = "erroring";
    W.error = e;
    if (W.writer) W.writer.ready = fail(W.writer.ready, e);
    if (!W.inFlight && !W.closing && C.started) finishErroring(W);
  };
  const dealWithRejection = (W, e) => {
    if (W.state === "writable") startErroring(W, e);
    else if (W.state === "erroring") finishErroring(W);
  };
  const rejectClosed = (W) => {
    if (W.closeReq) {
      W.closeReq.reject(W.error);
      W.closeReq = null;
    }
    if (W.writer) {
      handled(W.writer.closed.promise);
      W.writer.closed.reject(W.error);
    }
  };
  const finishErroring = (W) => {
    W.state = "errored";
    newQueue(W.ctrl);
    for (const d of W.writes.splice(0)) d.reject(W.error);
    const a = W.abort;
    if (!a) return rejectClosed(W);
    W.abort = null;
    if (a.wasErroring) {
      a.done.reject(W.error);
      return rejectClosed(W);
    }
    const p = W.ctrl.abort ? W.ctrl.abort(a.reason) : Promise.resolve();
    clearWritable(W.ctrl);
    then(
      p,
      () => {
        a.done.resolve(undefined);
        rejectClosed(W);
      },
      (e) => {
        a.done.reject(e);
        rejectClosed(W);
      },
    );
  };
  const clearWritable = (C) => {
    C.write = C.close = C.abort = C.size = undefined;
  };
  const CLOSE = Symbol("close");
  const advance = (C) => {
    const W = C.stream[I];
    if (!C.started || W.inFlight || W.closing) return;
    if (W.state === "erroring") return finishErroring(W);
    if (C.queue.length === 0 || W.state !== "writable") return;
    const value = C.queue[0].value;
    if (value === CLOSE) {
      W.closing = W.closeReq;
      W.closeReq = null;
      dequeue(C);
      const p = C.close();
      clearWritable(C);
      then(
        p,
        () => {
          W.closing.resolve(undefined);
          W.closing = null;
          if (W.state === "erroring") {
            W.error = undefined;
            if (W.abort) {
              W.abort.done.resolve(undefined);
              W.abort = null;
            }
          }
          W.state = "closed";
          if (W.writer) W.writer.closed.resolve(undefined);
        },
        (e) => {
          W.closing.reject(e);
          W.closing = null;
          if (W.abort) {
            W.abort.done.reject(e);
            W.abort = null;
          }
          dealWithRejection(W, e);
        },
      );
      return;
    }
    W.inFlight = W.writes.shift();
    then(
      C.write(value),
      () => {
        W.inFlight.resolve(undefined);
        W.inFlight = null;
        dequeue(C);
        if (!closing(W) && W.state === "writable") setPressure(W, C.hwm - C.total <= 0);
        advance(C);
      },
      (e) => {
        if (W.state === "writable") clearWritable(C);
        W.inFlight.reject(e);
        W.inFlight = null;
        dealWithRejection(W, e);
      },
    );
  };
  const writableAbort = (stream, reason) => {
    const W = stream[I];
    if (W.state === "closed" || W.state === "errored") return Promise.resolve();
    W.ctrl.controller.abort(reason);
    if (W.state === "closed" || W.state === "errored") return Promise.resolve();
    if (W.abort) return W.abort.done.promise;
    const wasErroring = W.state === "erroring";
    W.abort = { done: deferred(), reason: wasErroring ? undefined : reason, wasErroring };
    const p = W.abort.done.promise;
    if (!wasErroring) startErroring(W, reason);
    return p;
  };
  const writableClose = (stream) => {
    const W = stream[I];
    if (W.state === "closed" || W.state === "errored") return Promise.reject(new TypeError("The stream is " + W.state));
    const d = (W.closeReq = deferred());
    if (W.writer && W.pressure && W.state === "writable") W.writer.ready.resolve(undefined);
    enqueueSized(W.ctrl, CLOSE, 0);
    advance(W.ctrl);
    return d.promise;
  };

  class WritableStream {
    constructor(sink, strategy) {
      if (sink === null) throw new TypeError("Failed to construct 'WritableStream': the underlying sink is null");
      if (sink !== undefined) dict(sink, "The underlying sink");
      strategy = strategyOf(strategy);
      sink = dict(sink);
      const abort = method(sink, "abort"), close = method(sink, "close"), start = method(sink, "start");
      if (sink.type !== undefined) throw new RangeError("Failed to construct 'WritableStream': invalid type");
      const write = method(sink, "write");
      const size = sizeFunction(strategy), hwm = highWaterMark(strategy, 1);
      hidden(this, I, newWritable());
      const controller = Object.create(WritableStreamDefaultController.prototype);
      setupWritable(
        this,
        controller,
        start && (() => Reflect.apply(start, sink, [controller])),
        (chunk) => attempt(write, sink, chunk, controller),
        () => attempt(close, sink),
        (reason) => attempt(abort, sink, reason),
        hwm,
        size,
      );
    }
    get locked() { return state(this, WritableStream).writer !== null; }
    abort(reason) {
      if (!isA(this, WritableStream)) return Promise.reject(new TypeError("Illegal invocation"));
      if (this[I].writer) return Promise.reject(new TypeError("Cannot abort a locked stream"));
      return writableAbort(this, reason);
    }
    close() {
      if (!isA(this, WritableStream)) return Promise.reject(new TypeError("Illegal invocation"));
      if (this[I].writer) return Promise.reject(new TypeError("Cannot close a locked stream"));
      if (closing(this[I])) return Promise.reject(new TypeError("The stream is already closing"));
      return writableClose(this);
    }
    getWriter() { return new WritableStreamDefaultWriter(this); }
  }

  class WritableStreamDefaultController {
    constructor() { illegal(); }
    get signal() { return state(this, WritableStreamDefaultController).controller.signal; }
    error(e) {
      const C = state(this, WritableStreamDefaultController);
      if (C.stream[I].state !== "writable") return;
      clearWritable(C);
      startErroring(C.stream[I], e);
    }
  }

  const lockWriter = (writer, stream) => {
    const W = stream[I];
    if (W.writer) throw new TypeError("The stream is already locked to a writer");
    const w = { stream, ready: null, closed: null };
    if (W.state === "writable") {
      w.ready = !closing(W) && W.pressure ? deferred() : resolved(undefined);
      w.closed = deferred();
    } else if (W.state === "erroring") {
      w.ready = rejected(W.error);
      w.closed = deferred();
    } else if (W.state === "closed") {
      w.ready = resolved(undefined);
      w.closed = resolved(undefined);
    } else {
      w.ready = rejected(W.error);
      w.closed = rejected(W.error);
    }
    W.writer = w;
    hidden(writer, I, w);
    return w;
  };
  const releaseWriter = (w) => {
    const e = new TypeError("The writer was released");
    const W = w.stream[I];
    w.ready = fail(w.ready, e);
    w.closed = fail(w.closed, e);
    W.writer = null;
    w.stream = null;
  };
  const writerWrite = (w, chunk) => {
    const stream = w.stream;
    const W = stream[I], C = W.ctrl;
    let size = 1;
    if (C.size) {
      try {
        size = C.size(chunk);
      } catch (e) {
        if (W.state === "writable") {
          clearWritable(C);
          startErroring(W, e);
        }
      }
    }
    if (w.stream !== stream) return Promise.reject(new TypeError("The writer was released"));
    if (W.state === "errored") return Promise.reject(W.error);
    if (closing(W) || W.state === "closed") return Promise.reject(new TypeError("The stream is closing or closed"));
    if (W.state === "erroring") return Promise.reject(W.error);
    const d = deferred();
    W.writes.push(d);
    try {
      enqueueSized(C, chunk, size);
      if (!closing(W) && W.state === "writable") setPressure(W, C.hwm - C.total <= 0);
      advance(C);
    } catch (e) {
      if (W.state === "writable") {
        clearWritable(C);
        startErroring(W, e);
      }
    }
    return d.promise;
  };
  const closeWithErrors = (w) => {
    const W = w.stream[I];
    if (closing(W) || W.state === "closed") return Promise.resolve();
    if (W.state === "errored") return Promise.reject(W.error);
    return writableClose(w.stream);
  };

  class WritableStreamDefaultWriter {
    constructor(stream) {
      state(stream, WritableStream);
      lockWriter(this, stream);
    }
    get closed() { return this[I] ? this[I].closed.promise : Promise.reject(new TypeError("Illegal invocation")); }
    get ready() { return this[I] ? this[I].ready.promise : Promise.reject(new TypeError("Illegal invocation")); }
    get desiredSize() {
      const w = state(this, WritableStreamDefaultWriter);
      if (!w.stream) throw new TypeError("The writer was released");
      const W = w.stream[I];
      if (W.state === "errored" || W.state === "erroring") return null;
      return W.state === "closed" ? 0 : W.ctrl.hwm - W.ctrl.total;
    }
    abort(reason) {
      const w = this[I];
      return w && w.stream ? writableAbort(w.stream, reason) : Promise.reject(new TypeError("The writer was released"));
    }
    close() {
      const w = this[I];
      if (!w || !w.stream) return Promise.reject(new TypeError("The writer was released"));
      if (closing(w.stream[I])) return Promise.reject(new TypeError("The stream is already closing"));
      return writableClose(w.stream);
    }
    write(chunk) {
      const w = this[I];
      return w && w.stream ? writerWrite(w, chunk) : Promise.reject(new TypeError("The writer was released"));
    }
    releaseLock() {
      const w = state(this, WritableStreamDefaultWriter);
      if (w.stream) releaseWriter(w);
    }
  }

  // ---------------------------------------------------------- transform

  const setupTransform = (T, controller, start, transform, flush, cancel, wHwm, wSize, rHwm, rSize) => {
    const started = deferred();
    // T: { readable, writable, pressure, change, ending }
    T.pressure = undefined;
    const setPressureT = (on) => {
      if (T.change) T.change.resolve(undefined);
      T.change = deferred();
      T.pressure = on;
    };
    const unblock = () => {
      if (T.pressure) setPressureT(false);
    };
    const clear = () => {
      transform = flush = cancel = undefined;
    };
    T.errorWritable = (e) => {
      clear();
      const W = T.writable[I];
      if (W.state === "writable") {
        clearWritable(W.ctrl);
        startErroring(W, e);
      }
      unblock();
    };
    T.error = (e) => {
      controllerError(T.readable[I].ctrl, e);
      T.errorWritable(e);
    };
    T.enqueue = (chunk) => {
      const C = T.readable[I].ctrl;
      if (!canEnqueue(C)) throw new TypeError("The readable side is not in a state that permits enqueue");
      try {
        defaultEnqueue(C, chunk);
      } catch (e) {
        T.errorWritable(e);
        throw T.readable[I].error;
      }
      if (!shouldPull(C) && !T.pressure) setPressureT(true);
    };
    T.terminate = () => {
      defaultClose(T.readable[I].ctrl);
      T.errorWritable(new TypeError("The transform stream was terminated"));
    };
    const perform = (chunk) =>
      then(transform(chunk), undefined, (e) => {
        T.error(e);
        throw e;
      });
    const write = (chunk) => {
      if (!T.pressure) return perform(chunk);
      return then(T.change.promise, () => {
        const W = T.writable[I];
        if (W.state === "erroring") throw W.error;
        return perform(chunk);
      });
    };
    const close = () => {
      if (T.ending) return T.ending.promise;
      T.ending = deferred();
      const p = flush();
      clear();
      const R = T.readable[I];
      then(
        p,
        () => {
          if (R.state === "errored") T.ending.reject(R.error);
          else {
            defaultClose(R.ctrl);
            T.ending.resolve(undefined);
          }
        },
        (e) => {
          controllerError(R.ctrl, e);
          T.ending.reject(e);
        },
      );
      return T.ending.promise;
    };
    const abort = (reason) => {
      if (T.ending) return T.ending.promise;
      T.ending = deferred();
      const p = cancel(reason);
      clear();
      const R = T.readable[I];
      then(
        p,
        () => {
          if (R.state === "errored") T.ending.reject(R.error);
          else {
            controllerError(R.ctrl, reason);
            T.ending.resolve(undefined);
          }
        },
        (e) => {
          controllerError(R.ctrl, e);
          T.ending.reject(e);
        },
      );
      return T.ending.promise;
    };
    const cancelReadable = (reason) => {
      if (T.ending) return T.ending.promise;
      T.ending = deferred();
      const p = cancel(reason);
      clear();
      const W = T.writable[I];
      then(
        p,
        () => {
          if (W.state === "errored") T.ending.reject(W.error);
          else {
            T.errorWritable(reason);
            T.ending.resolve(undefined);
          }
        },
        (e) => {
          T.errorWritable(e);
          T.ending.reject(e);
        },
      );
      return T.ending.promise;
    };
    T.writable = createWritable(() => started.promise, write, close, abort, wHwm, wSize);
    T.readable = newReadable();
    setupDefault(
      T.readable,
      Object.create(ReadableStreamDefaultController.prototype),
      () => started.promise,
      () => {
        setPressureT(false);
        return T.change.promise;
      },
      cancelReadable,
      rHwm,
      rSize,
    );
    setPressureT(true);
    hidden(controller, I, T);
    started.resolve(start ? start() : undefined);
  };

  class TransformStream {
    constructor(transformer, writableStrategy, readableStrategy) {
      if (transformer === null) throw new TypeError("Failed to construct 'TransformStream': the transformer is null");
      if (transformer !== undefined) dict(transformer, "The transformer");
      writableStrategy = strategyOf(writableStrategy);
      readableStrategy = strategyOf(readableStrategy);
      transformer = dict(transformer);
      const cancel = method(transformer, "cancel"), flush = method(transformer, "flush");
      if (transformer.readableType !== undefined) throw new RangeError("Invalid readableType");
      const start = method(transformer, "start"), transform = method(transformer, "transform");
      if (transformer.writableType !== undefined) throw new RangeError("Invalid writableType");
      const rHwm = highWaterMark(readableStrategy, 0), rSize = sizeFunction(readableStrategy);
      const wHwm = highWaterMark(writableStrategy, 1), wSize = sizeFunction(writableStrategy);
      const T = {};
      hidden(this, I, T);
      const controller = Object.create(TransformStreamDefaultController.prototype);
      setupTransform(
        T,
        controller,
        start && (() => Reflect.apply(start, transformer, [controller])),
        transform
          ? (chunk) => attempt(transform, transformer, chunk, controller)
          : (chunk) => attempt(() => T.enqueue(chunk)),
        () => attempt(flush, transformer, controller),
        (reason) => attempt(cancel, transformer, reason),
        wHwm,
        wSize,
        rHwm,
        rSize,
      );
    }
    get readable() { return state(this, TransformStream).readable; }
    get writable() { return state(this, TransformStream).writable; }
  }
  class TransformStreamDefaultController {
    constructor() { illegal(); }
    get desiredSize() { return desired(state(this, TransformStreamDefaultController).readable[I].ctrl); }
    enqueue(chunk) { state(this, TransformStreamDefaultController).enqueue(chunk); }
    error(e) { state(this, TransformStreamDefaultController).error(e); }
    terminate() { state(this, TransformStreamDefaultController).terminate(); }
  }

  // ---------------------------------------------------------- strategies

  const strategyClass = (name, size) => {
    Object.defineProperty(size, "name", { value: "size" });
    const C = {
      [name]: class {
        constructor(init) {
          if (init === null || typeof init !== "object" || init.highWaterMark === undefined) throw new TypeError("Failed to construct '" + name + "': highWaterMark is required");
          hidden(this, I, +init.highWaterMark);
        }
        get highWaterMark() { return this[I]; }
        get size() { return size; }
      },
    }[name];
    return C;
  };
  const CountQueuingStrategy = strategyClass("CountQueuingStrategy", () => 1);
  const ByteLengthQueuingStrategy = strategyClass("ByteLengthQueuingStrategy", (chunk) => chunk.byteLength);

  // ---------------------------------------------------------- text

  class TextEncoderStream {
    constructor() {
      const encoder = new G.TextEncoder();
      let high = "";
      hidden(this, I, new TransformStream({
        transform(chunk, c) {
          let s = high + String(chunk);
          high = "";
          const last = s.charCodeAt(s.length - 1);
          if (last >= 0xd800 && last < 0xdc00) {
            high = s[s.length - 1];
            s = s.slice(0, -1);
          }
          if (s) c.enqueue(encoder.encode(s));
        },
        flush(c) {
          if (high) c.enqueue(encoder.encode(high));
        },
      }));
    }
    get encoding() { return "utf-8"; }
    get readable() { return this[I].readable; }
    get writable() { return this[I].writable; }
  }
  class TextDecoderStream {
    constructor(label, options) {
      const decoder = new G.TextDecoder(label, options);
      const out = (c, s) => {
        if (s) c.enqueue(s);
      };
      hidden(this, I, new TransformStream({
        transform(chunk, c) {
          if (!isView(chunk) && !(chunk instanceof ArrayBuffer)) throw new TypeError("The chunk is not a buffer");
          out(c, decoder.decode(chunk, { stream: true }));
        },
        flush(c) { out(c, decoder.decode()); },
      }));
      hidden(this, "decoder", decoder);
    }
    get encoding() { return this.decoder.encoding; }
    get fatal() { return this.decoder.fatal; }
    get ignoreBOM() { return this.decoder.ignoreBOM; }
    get readable() { return this[I].readable; }
    get writable() { return this[I].writable; }
  }

  // ---------------------------------------------------------- for net.js

  return {
    classes: {
      ReadableStream, ReadableStreamDefaultReader, ReadableStreamBYOBReader, ReadableStreamDefaultController, ReadableByteStreamController, ReadableStreamBYOBRequest,
      WritableStream, WritableStreamDefaultWriter, WritableStreamDefaultController, TransformStream, TransformStreamDefaultController,
      CountQueuingStrategy, ByteLengthQueuingStrategy, TextEncoderStream, TextDecoderStream,
    },
    // a byte stream fed by `pull(push, close)`
    byteSource(pull, cancel) {
      const stream = createByteReadable(
        () => {
          const C = stream[I].ctrl;
          return pull((bytes) => byteEnqueue(C, bytes), () => byteFinish(C));
        },
        cancel,
      );
      return stream;
    },
    error: (stream, e) => controllerError(stream[I].ctrl, e),
    isStream: (v) => isA(v, ReadableStream),
    disturbed: (stream) => stream[I].disturbed,
    locked: isLocked,
    tee,
    // the same chunks in a new stream, which takes over from this one
    pass: (stream) => stream.pipeThrough(new TransformStream()),
    // make it look read to its end
    spend(stream) {
      lockReader({}, stream, false);
      stream[I].disturbed = true;
      byteFinish(stream[I].ctrl);
    },
    // call `each(chunk)` for every chunk; a promise for the end
    drain(stream, each) {
      const s = lockReader({}, stream, false);
      return new Promise((resolve, reject) => {
        const next = () =>
          readerRead(s, {
            chunk(v) {
              try {
                each(v);
              } catch (e) {
                then(readableCancel(stream, e), undefined, () => {});
                return reject(e);
              }
              queueMicrotask(next);
            },
            close: resolve,
            error: reject,
          });
        next();
      });
    },
  };
}
