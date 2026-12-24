// IndexedDB. Compiled together with dom.js; the data is in Rust
// (`crate::idb`), reached through `N.idb(op, …)`.
//
// Keys go to Rust as strings that sort, by code unit, as the keys do;
// values as JSON that keeps what structured cloning keeps.

function installIdb(N, D) {
  "use strict";
  const { I, PARENT, hidden, domError, illegal, fire, Event, EventTarget, defineHandlers, Blob, File } = D;
  const later = (f) => { N.setTimer(f, 0, false); };
  const dataError = (m) => domError("DataError", m || "The data provided does not meet requirements.");
  const invalidState = (m) => domError("InvalidStateError", m || "The object is in the wrong state.");
  const TOKEN = Symbol("idb");

  // ---------------------------------------------------------- keys

  const buffer = new DataView(new ArrayBuffer(8));
  // 16 hex digits that sort as the numbers do
  const sortable = (n) => {
    buffer.setFloat64(0, n === 0 ? 0 : n);
    let hi = buffer.getUint32(0), lo = buffer.getUint32(4);
    if (hi >>> 31) { hi = ~hi >>> 0; lo = ~lo >>> 0; } else { hi = (hi | 0x80000000) >>> 0; }
    return (hi + 0x100000000).toString(16).slice(1) + (lo + 0x100000000).toString(16).slice(1);
  };
  const unsortable = (s) => {
    let hi = parseInt(s.slice(0, 8), 16), lo = parseInt(s.slice(8, 16), 16);
    if (hi >>> 31) { hi = (hi & 0x7fffffff) >>> 0; } else { hi = ~hi >>> 0; lo = ~lo >>> 0; }
    buffer.setUint32(0, hi);
    buffer.setUint32(4, lo);
    return buffer.getFloat64(0);
  };
  const bytesOf = (v) => (ArrayBuffer.isView(v) ? new Uint8Array(v.buffer, v.byteOffset, v.byteLength) : new Uint8Array(v));
  // units move up by one so that 0 can end a string; the top two take two
  const escapeUnits = (s) => {
    let out = "";
    for (let i = 0; i < s.length; i++) {
      const c = s.charCodeAt(i);
      out += c < 0xfffe ? String.fromCharCode(c + 1) : "\uffff" + String.fromCharCode(c - 0xfffd);
    }
    return out + "\u0000";
  };

  // the encoded key, or null if `v` is not one
  const encode = (v, seen) => {
    if (typeof v === "number") return v === v ? "\u0010" + sortable(v) : null;
    if (typeof v === "string") return "\u0030" + escapeUnits(v);
    if (v instanceof Date) { const t = v.getTime(); return t === t ? "\u0020" + sortable(t) : null; }
    if (v instanceof ArrayBuffer || ArrayBuffer.isView(v)) {
      let out = "\u0040";
      for (const b of bytesOf(v)) out += String.fromCharCode(b + 1);
      return out + "\u0000";
    }
    if (Array.isArray(v)) {
      seen = seen || new Set();
      if (seen.has(v) || seen.size > 64) return null;
      seen.add(v);
      let out = "\u0050";
      for (let i = 0; i < v.length; i++) {
        const k = i in v ? encode(v[i], seen) : null;
        if (k === null) return null;
        out += k;
      }
      seen.delete(v);
      return out + "\u0000";
    }
    return null;
  };
  const keyOf = (v) => {
    const k = encode(v);
    if (k === null) throw dataError("The parameter is not a valid key.");
    return k;
  };

  const decode = (s) => {
    let at = 0;
    const read = () => {
      const tag = s.charCodeAt(at++);
      if (tag === 0x10 || tag === 0x20) {
        const n = unsortable(s.slice(at, (at += 16)));
        return tag === 0x10 ? n : new Date(n);
      }
      if (tag === 0x30) {
        let out = "";
        for (let c = s.charCodeAt(at++); c !== 0; c = s.charCodeAt(at++)) {
          out += String.fromCharCode(c === 0xffff ? s.charCodeAt(at++) + 0xfffd : c - 1);
        }
        return out;
      }
      if (tag === 0x40) {
        const bytes = [];
        for (let c = s.charCodeAt(at++); c !== 0; c = s.charCodeAt(at++)) bytes.push(c - 1);
        return new Uint8Array(bytes).buffer;
      }
      const out = [];
      while (s.charCodeAt(at) !== 0) out.push(read());
      at++;
      return out;
    };
    return read();
  };

  // ---------------------------------------------------------- values

  const VIEWS = { Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array, Float32Array, Float64Array, BigInt64Array, BigUint64Array, DataView };
  const ERRORS = { Error, EvalError, RangeError, ReferenceError, SyntaxError, TypeError, URIError };
  const tagOf = (v) => Object.prototype.toString.call(v).slice(8, -1);
  const cloneError = () => domError("DataCloneError", "The object can not be cloned.");

  // Every array in the output is tagged; other JSON values stand for
  // themselves. Objects are numbered as they are met, for references.
  const serialize = (value) => {
    const seen = new Map();
    const walk = (v, depth) => {
      if (v === null || typeof v === "boolean" || typeof v === "string") return v;
      if (v === undefined) return ["u"];
      if (typeof v === "number") return Number.isFinite(v) && !Object.is(v, -0) ? v : ["n", Object.is(v, -0) ? "-0" : String(v)];
      if (typeof v === "bigint") return ["i", String(v)];
      if (typeof v !== "object") throw cloneError();
      if (seen.has(v)) return ["r", seen.get(v)];
      if (depth > 500) throw cloneError();
      seen.set(v, seen.size);
      const next = (x) => walk(x, depth + 1);
      const props = () => Object.keys(v).map((k) => [k, next(v[k])]);
      if (Array.isArray(v)) return ["A", v.length, props()];
      if (v instanceof Blob) {
        const bin = v[I].bin;
        return v instanceof File ? ["F", v.name, v.type, bin, v.lastModified] : ["L", v.type, bin];
      }
      const tag = tagOf(v);
      if (v instanceof Date) return ["D", next(v.getTime())];
      if (v instanceof RegExp) return ["R", v.source, v.flags];
      if (v instanceof ArrayBuffer) return ["B", N.bufferToBinary(v)];
      if (ArrayBuffer.isView(v)) {
        const name = v instanceof DataView ? "DataView" : tag;
        return ["V", name, next(v.buffer), v.byteOffset, v instanceof DataView ? v.byteLength : v.length];
      }
      if (v instanceof Map) return ["M", Array.from(v, ([k, x]) => [next(k), next(x)])];
      if (v instanceof Set) return ["S", Array.from(v, next)];
      if (v instanceof Error) return ["E", v.name, String(v.message)];
      if (tag === "Boolean" || tag === "Number" || tag === "String") return ["P", next(v.valueOf())];
      if (tag !== "Object" || v instanceof EventTarget || v instanceof Promise || v instanceof WeakMap || v instanceof WeakSet) throw cloneError();
      return ["O", props()];
    };
    return JSON.stringify(walk(value, 0));
  };

  const deserialize = (text) => {
    const made = [];
    const keep = (o) => { made.push(o); return o; };
    const set = (o, k, v) => Object.defineProperty(o, k, { value: v, writable: true, enumerable: true, configurable: true });
    const read = (j) => {
      if (!Array.isArray(j)) return j;
      switch (j[0]) {
        case "u": return undefined;
        case "n": return j[1] === "-0" ? -0 : Number(j[1]);
        case "i": return BigInt(j[1]);
        case "r": return made[j[1]];
        case "A": { const a = keep(new Array(j[1])); for (const [k, x] of j[2]) set(a, k, read(x)); return a; }
        case "O": { const o = keep({}); for (const [k, x] of j[1]) set(o, k, read(x)); return o; }
        case "D": { const at = made.push(null) - 1; return (made[at] = new Date(read(j[1]))); }
        case "R": return keep(new RegExp(j[1], j[2]));
        case "B": return keep(N.binaryToBuffer(j[1]));
        case "V": { const at = made.push(null) - 1; const C = VIEWS[j[1]]; return (made[at] = new C(read(j[2]), j[3], j[4])); }
        case "M": { const m = keep(new Map()); for (const [k, x] of j[1]) { const key = read(k); m.set(key, read(x)); } return m; }
        case "S": { const s = keep(new Set()); for (const x of j[1]) s.add(read(x)); return s; }
        case "E": { const C = ERRORS[j[1]] || Error; return keep(new C(j[2])); }
        case "P": { const at = made.push(null) - 1; return (made[at] = Object(read(j[1]))); }
        case "L": { const b = keep(new Blob([], { type: j[1] })); b[I].bin = j[2]; return b; }
        case "F": { const f = keep(new File([], j[1], { type: j[2], lastModified: j[4] })); f[I].bin = j[3]; return f; }
        default: return null;
      }
    };
    return read(JSON.parse(text));
  };

  // ---------------------------------------------------------- key paths

  const IDENTIFIER = /^[$_\p{ID_Start}][$\u200c\u200d\p{ID_Continue}]*$/u;
  const validPath = (p) => typeof p === "string" && (p === "" || p.split(".").every((s) => IDENTIFIER.test(s)));
  const keyPathOf = (p) => {
    if (p === undefined || p === null) return null;
    const out = typeof p !== "string" && typeof p[Symbol.iterator] === "function" ? Array.from(p, String) : String(p);
    if (Array.isArray(out) ? out.length === 0 || !out.every(validPath) : !validPath(out)) {
      throw domError("SyntaxError", "The keyPath argument contains an invalid key path.");
    }
    return out;
  };
  // the value at the path, or undefined
  const evaluate = (value, path) => {
    if (Array.isArray(path)) {
      const out = path.map((p) => evaluate(value, p));
      return out.includes(undefined) ? undefined : out;
    }
    if (path === "") return value;
    let v = value;
    for (const part of path.split(".")) {
      if (typeof v === "string" && part === "length") v = v.length;
      else if (v instanceof Blob && (part === "size" || part === "type" || (v instanceof File && (part === "name" || part === "lastModified")))) v = v[part];
      else if (v !== null && typeof v === "object" && Object.prototype.hasOwnProperty.call(v, part)) v = v[part];
      else return undefined;
    }
    return v;
  };
  // put a generated key where the path says; false if it can't go there
  const inject = (value, path, key) => {
    const parts = path.split(".");
    const last = parts.pop();
    let v = value;
    for (const part of parts) {
      if (v === null || typeof v !== "object") return false;
      if (!Object.prototype.hasOwnProperty.call(v, part)) v[part] = {};
      v = v[part];
    }
    if (v === null || typeof v !== "object") return false;
    v[last] = key;
    return true;
  };
  const indexKeys = (value, index) => {
    const v = evaluate(value, index.keyPath);
    if (v === undefined) return [];
    if (index.multiEntry && Array.isArray(v)) return Array.from(new Set(v.map((x) => encode(x)).filter((k) => k !== null)));
    const k = encode(v);
    return k === null ? [] : [k];
  };

  // ---------------------------------------------------------- objects

  class DOMStringList extends Array {
    contains(s) { return this.includes(String(s)); }
    item(i) { return i < this.length ? this[i] : null; }
  }
  const names = (keys) => {
    const list = new DOMStringList();
    for (const k of Array.from(keys).sort()) list.push(k);
    return list;
  };

  class IDBVersionChangeEvent extends Event {
    constructor(type, init) {
      super(type, init);
      const i = init || {};
      hidden(this, "versions", { old: i.oldVersion === undefined ? 0 : Number(i.oldVersion), new: i.newVersion === undefined || i.newVersion === null ? null : Number(i.newVersion) });
    }
    get oldVersion() { return this.versions.old; }
    get newVersion() { return this.versions.new; }
  }
  for (const k of ["oldVersion", "newVersion"]) Object.defineProperty(IDBVersionChangeEvent.prototype, k, { enumerable: true });

  // fire at `target`; false if it was cancelled or a handler threw
  const send = (target, type, init, versions) => {
    const ev = versions ? new IDBVersionChangeEvent(type, versions) : new Event(type, init);
    const kept = fire(target, ev);
    return { kept, threw: !!ev[I].threw };
  };

  class IDBKeyRange {
    constructor(token, lower, upper, lowerOpen, upperOpen) {
      if (token !== TOKEN) illegal();
      hidden(this, I, { lower, upper, lowerOpen, upperOpen, a: lower === undefined ? null : keyOf(lower), b: upper === undefined ? null : keyOf(upper) });
    }
    get lower() { return this[I].lower; }
    get upper() { return this[I].upper; }
    get lowerOpen() { return this[I].lowerOpen; }
    get upperOpen() { return this[I].upperOpen; }
    includes(key) {
      const k = keyOf(key), r = this[I];
      if (r.a !== null && (k < r.a || (k === r.a && r.lowerOpen))) return false;
      return !(r.b !== null && (k > r.b || (k === r.b && r.upperOpen)));
    }
    static only(v) { return new IDBKeyRange(TOKEN, v, v, false, false); }
    static lowerBound(v, open) { keyOf(v); return new IDBKeyRange(TOKEN, v, undefined, !!open, true); }
    static upperBound(v, open) { keyOf(v); return new IDBKeyRange(TOKEN, undefined, v, true, !!open); }
    static bound(l, u, lowerOpen, upperOpen) {
      const a = keyOf(l), b = keyOf(u);
      if (a > b || (a === b && (lowerOpen || upperOpen))) throw dataError("The lower key is greater than the upper key.");
      return new IDBKeyRange(TOKEN, l, u, !!lowerOpen, !!upperOpen);
    }
  }
  const EVERYTHING = [null, null, false, false];
  // a key or range as Rust takes it
  const rangeOf = (query, required) => {
    if (query === undefined || query === null) {
      if (required) throw dataError("No key or key range specified.");
      return EVERYTHING;
    }
    if (query instanceof IDBKeyRange) return [query[I].a, query[I].b, query[I].lowerOpen, query[I].upperOpen];
    const k = keyOf(query);
    return [k, k, false, false];
  };

  class IDBRequest extends EventTarget {
    constructor(token, source, transaction) {
      if (token !== TOKEN) illegal();
      super();
      hidden(this, I, { source, transaction, done: false, result: undefined, error: null });
      hidden(this, PARENT, transaction);
    }
    get source() { return this[I].source; }
    get transaction() { return this[I].transaction; }
    get readyState() { return this[I].done ? "done" : "pending"; }
    get result() {
      if (!this[I].done) throw invalidState("The request has not finished.");
      return this[I].result;
    }
    get error() {
      if (!this[I].done) throw invalidState("The request has not finished.");
      return this[I].error;
    }
  }
  defineHandlers(IDBRequest.prototype, ["success", "error"]);
  class IDBOpenDBRequest extends IDBRequest {}
  defineHandlers(IDBOpenDBRequest.prototype, ["upgradeneeded", "blocked"]);
  const settle = (request, result, error) => {
    const s = request[I];
    s.done = true;
    s.result = result;
    s.error = error || null;
  };

  // ---------------------------------------------------------- transactions

  // per database name: unfinished transactions in the order made, open
  // connections, and open or delete requests waiting their turn
  const live = new Map();
  const connections = new Map();
  const jobs = new Map();
  const listOf = (map, key) => {
    let l = map.get(key);
    if (!l) map.set(key, (l = []));
    return l;
  };
  const remove = (list, x) => { const i = list.indexOf(x); if (i >= 0) list.splice(i, 1); };

  const clashes = (a, b) => {
    if (a.mode === "readonly" && b.mode === "readonly") return false;
    if (a.mode === "versionchange" || b.mode === "versionchange") return true;
    return a.scope.some((n) => b.scope.includes(n));
  };

  class IDBTransaction extends EventTarget {
    constructor(token, db, scope, mode, durability) {
      if (token !== TOKEN) illegal();
      super();
      hidden(this, I, { db, scope, mode, durability, id: null, queue: [], finished: false, scheduled: false, error: null, stores: new Map(), after: null });
      hidden(this, PARENT, db);
      listOf(live, db.name).push(this);
    }
    get db() { return this[I].db; }
    get mode() { return this[I].mode; }
    get durability() { return this[I].durability; }
    get error() { return this[I].error; }
    get objectStoreNames() { return names(this[I].mode === "versionchange" ? this[I].db[I].meta.stores.keys() : this[I].scope); }
    objectStore(name) {
      const t = this[I];
      if (t.finished) throw invalidState("The transaction has finished.");
      name = String(name);
      const meta = t.db[I].meta.stores.get(name);
      if (!meta || (t.mode !== "versionchange" && !t.scope.includes(name))) throw domError("NotFoundError", "The specified object store was not found.");
      let s = t.stores.get(name);
      if (!s) t.stores.set(name, (s = new IDBObjectStore(TOKEN, this, name, meta)));
      return s;
    }
    abort() {
      if (this[I].finished) throw invalidState("The transaction has finished.");
      abort(this, null);
    }
    commit() {
      if (this[I].finished) throw invalidState("The transaction has finished.");
      schedule(this);
    }
  }
  defineHandlers(IDBTransaction.prototype, ["abort", "complete", "error"]);

  // run the transaction's next step in a task of its own, so that the
  // promise jobs of the last one have run
  const schedule = (tx) => {
    const t = tx[I];
    if (t.scheduled || t.finished) return;
    t.scheduled = true;
    later(() => { t.scheduled = false; step(tx); });
  };
  const blocked = (tx) => {
    const list = listOf(live, tx[I].db.name);
    for (const other of list) {
      if (other === tx) return false;
      if (clashes(other[I], tx[I])) return true;
    }
    return false;
  };
  const begin = (tx) => {
    const t = tx[I];
    if (t.id === null) t.id = N.idb("begin", t.db.name);
    return t.id;
  };
  const step = (tx) => {
    const t = tx[I];
    if (t.finished || blocked(tx)) return;
    const op = t.queue.shift();
    if (op) {
      begin(tx);
      op.run();
      schedule(tx);
    } else {
      finish(tx);
      if (t.id !== null) N.idb("commit", t.id);
      send(tx, "complete");
      if (t.after) t.after(true);
    }
  };
  const finish = (tx) => {
    const t = tx[I];
    t.finished = true;
    const list = listOf(live, t.db.name);
    remove(list, tx);
    for (const other of list) schedule(other);
    if (t.db[I].closing) closed(t.db);
  };
  const abort = (tx, error) => {
    const t = tx[I];
    if (t.finished) return;
    t.error = error;
    const pending = t.queue.splice(0);
    finish(tx);
    if (t.id !== null) N.idb("abort", t.id);
    if (t.mode === "versionchange") t.db[I].meta = t.db[I].before;
    later(() => {
      for (const op of pending) {
        settle(op.request, undefined, domError("AbortError", "The transaction was aborted."));
        send(op.request, "error", { bubbles: true, cancelable: true });
      }
      send(tx, "abort", { bubbles: true });
      if (t.after) t.after(false);
    });
  };

  // queue `run` as a request of the transaction
  const request = (tx, source, run, into) => {
    const t = tx[I];
    if (t.finished) throw domError("TransactionInactiveError", "The transaction has finished.");
    const r = into || new IDBRequest(TOKEN, source, tx);
    r[I].done = false;
    t.queue.push({
      request: r,
      run() {
        let result, error;
        try {
          result = run();
        } catch (e) {
          error = e;
        }
        settle(r, result, error);
        const sent = error ? send(r, "error", { bubbles: true, cancelable: true }) : send(r, "success");
        if (sent.threw) abort(tx, domError("AbortError", "A request handler threw an exception."));
        else if (error && sent.kept) abort(tx, error);
      },
    });
    schedule(tx);
    return r;
  };

  // ---------------------------------------------------------- stores, indexes, cursors

  const ALL = 4294967295;
  const limitOf = (count) => (count === undefined ? ALL : Math.min(Number(count) >>> 0 || ALL, ALL));
  const scan = (store, index, range, direction, from, limit) =>
    N.idb("scan", store[I].tx[I].id, store[I].name, index, range, direction.startsWith("prev"), direction.endsWith("unique"), from, limit);
  const directionOf = (d) => {
    d = d === undefined ? "next" : String(d);
    if (d !== "next" && d !== "nextunique" && d !== "prev" && d !== "prevunique") throw new TypeError("Invalid cursor direction.");
    return d;
  };

  // what object stores and indexes read the same way
  const readers = (source, store, index) => {
    const tx = () => {
      const s = store();
      if (s[I].gone) throw invalidState("The object store has been deleted.");
      return s[I].tx;
    };
    const one = (query, pick) => {
      const range = rangeOf(query, true), t = tx();
      return request(t, source(), () => {
        const [found] = scan(store(), index(), range, "next", null, 1);
        return found && pick(found);
      });
    };
    const many = (query, count, pick) => {
      const range = rangeOf(query, false), limit = limitOf(count), t = tx();
      return request(t, source(), () => scan(store(), index(), range, "next", null, limit).map(pick));
    };
    const cursor = (query, direction, withValue) => {
      const range = rangeOf(query, false), d = directionOf(direction), t = tx();
      const c = new (withValue ? IDBCursorWithValue : IDBCursor)(TOKEN, source(), store(), index(), range, d);
      const r = new IDBRequest(TOKEN, source(), t);
      c[I].request = r;
      return request(t, source(), () => advance(c, null, 1), r);
    };
    return {
      get(query) { return one(query, (f) => deserialize(f[2])); },
      getKey(query) { return one(query, (f) => decode(f[1])); },
      getAll(query, count) { return many(query, count, (f) => deserialize(f[2])); },
      getAllKeys(query, count) { return many(query, count, (f) => decode(f[1])); },
      count(query) {
        const range = rangeOf(query, false), t = tx();
        return request(t, source(), () => N.idb("count", t[I].id, store()[I].name, index(), range));
      },
      openCursor(query, direction) { return cursor(query, direction, true); },
      openKeyCursor(query, direction) { return cursor(query, direction, false); },
    };
  };

  const writable = (tx) => {
    if (tx[I].finished) throw domError("TransactionInactiveError", "The transaction has finished.");
    if (tx[I].mode === "readonly") throw domError("ReadOnlyError", "The transaction is read-only.");
  };
  const upgrading = (tx) => {
    if (tx[I].mode !== "versionchange") throw invalidState("The database is not running a version change transaction.");
    if (tx[I].finished) throw domError("TransactionInactiveError", "The transaction has finished.");
  };

  const write = (store, value, key, add, source) => {
    const s = store[I], meta = s.meta;
    writable(s.tx);
    if (meta.keyPath !== null && key !== undefined) throw dataError("The object store uses in-line keys and the key parameter was provided.");
    if (meta.keyPath === null && !meta.autoIncrement && key === undefined) throw dataError("The object store uses out-of-line keys and has no key generator and the key parameter was not provided.");
    let text = serialize(value);
    let given = key;
    if (meta.keyPath !== null) {
      given = evaluate(deserialize(text), meta.keyPath);
      if (given === undefined && !meta.autoIncrement) throw dataError("Evaluating the object store's key path did not yield a value.");
    }
    let encoded = given === undefined ? null : keyOf(given);
    return request(s.tx, source || store, () => {
      const id = s.tx[I].id;
      const copy = deserialize(text);
      if (encoded === null) {
        const n = N.idb("generate", id, s.name);
        if (meta.keyPath !== null) {
          if (!inject(copy, meta.keyPath, n)) throw dataError("A generated key could not be inserted into the value.");
          text = serialize(copy);
        }
        encoded = keyOf(n);
      } else if (meta.autoIncrement && typeof given === "number") {
        N.idb("bump", id, s.name, given);
      }
      const entries = [];
      for (const [name, index] of meta.indexes) {
        const keys = indexKeys(copy, index);
        if (keys.length) entries.push([name, keys]);
      }
      N.idb("put", id, s.name, encoded, text, entries, add);
      return decode(encoded);
    });
  };

  class IDBObjectStore {
    constructor(token, tx, name, meta) {
      if (token !== TOKEN) illegal();
      hidden(this, I, { tx, name, meta, gone: false, indexes: new Map() });
    }
    get name() { return this[I].name; }
    get keyPath() { const p = this[I].meta.keyPath; return Array.isArray(p) ? p.slice() : p; }
    get autoIncrement() { return this[I].meta.autoIncrement; }
    get indexNames() { return names(this[I].meta.indexes.keys()); }
    get transaction() { return this[I].tx; }
    put(value, key) { return write(this, value, key, false); }
    add(value, key) { return write(this, value, key, true); }
    delete(query) {
      const s = this[I];
      writable(s.tx);
      const range = rangeOf(query, true);
      return request(s.tx, this, () => { N.idb("delete", s.tx[I].id, s.name, range); });
    }
    clear() {
      const s = this[I];
      writable(s.tx);
      return request(s.tx, this, () => { N.idb("clear", s.tx[I].id, s.name); });
    }
    index(name) {
      const s = this[I];
      if (s.gone || s.tx[I].finished) throw invalidState();
      name = String(name);
      const meta = s.meta.indexes.get(name);
      if (!meta) throw domError("NotFoundError", "The specified index was not found.");
      let i = s.indexes.get(name);
      if (!i) s.indexes.set(name, (i = new IDBIndex(TOKEN, this, name, meta)));
      return i;
    }
    createIndex(name, keyPath, options) {
      const s = this[I];
      upgrading(s.tx);
      name = String(name);
      if (s.meta.indexes.has(name)) throw domError("ConstraintError", "An index with the specified name already exists.");
      const path = keyPathOf(keyPath === undefined || keyPath === null ? String(keyPath) : keyPath);
      const o = options || {};
      const unique = !!o.unique, multiEntry = !!o.multiEntry;
      if (multiEntry && Array.isArray(path)) throw domError("InvalidAccessError", "A multiEntry index can't have an array key path.");
      const id = s.tx[I].id;
      N.idb("createIndex", id, s.name, name, JSON.stringify(path), unique, multiEntry);
      const meta = { keyPath: path, unique, multiEntry };
      s.meta.indexes.set(name, meta);
      // enter what is stored already
      try {
        for (const [, primary, text] of N.idb("scan", id, s.name, null, EVERYTHING, false, false, null, ALL)) {
          const keys = indexKeys(deserialize(text), meta);
          if (keys.length) N.idb("indexAdd", id, s.name, name, primary, keys);
        }
      } catch (e) {
        const tx = s.tx;
        later(() => abort(tx, e));
      }
      return this.index(name);
    }
    deleteIndex(name) {
      const s = this[I];
      upgrading(s.tx);
      name = String(name);
      if (!s.meta.indexes.has(name)) throw domError("NotFoundError", "The specified index was not found.");
      N.idb("deleteIndex", s.tx[I].id, s.name, name);
      s.meta.indexes.delete(name);
      const i = s.indexes.get(name);
      if (i) i[I].gone = true;
      s.indexes.delete(name);
    }
  }
  const define = (C, props) => {
    for (const k of Object.keys(props)) Object.defineProperty(C.prototype, k, { value: props[k], writable: true, configurable: true, enumerable: true });
  };
  // `this` is read at each call
  const reading = (C, storeOf, indexOf) => {
    for (const k of ["get", "getKey", "getAll", "getAllKeys", "count", "openCursor", "openKeyCursor"]) {
      define(C, { [k](a, b) { return readers(() => this, () => storeOf(this), () => indexOf(this))[k](a, b); } });
    }
  };
  reading(IDBObjectStore, (s) => s, () => null);

  class IDBIndex {
    constructor(token, store, name, meta) {
      if (token !== TOKEN) illegal();
      hidden(this, I, { store, name, meta, gone: false });
    }
    get name() { return this[I].name; }
    get objectStore() { return this[I].store; }
    get keyPath() { const p = this[I].meta.keyPath; return Array.isArray(p) ? p.slice() : p; }
    get unique() { return this[I].meta.unique; }
    get multiEntry() { return this[I].meta.multiEntry; }
  }
  reading(IDBIndex, (i) => i[I].store, (i) => i[I].name);

  // move the cursor to the `n`th record past `from` (where it stands, when
  // null) and give it, or null at the end
  const advance = (cursor, from, n) => {
    const c = cursor[I];
    const stand = from || (c.at ? [c.at[0], c.direction.endsWith("unique") ? null : c.at[1], false] : null);
    const found = scan(c.store, c.index, c.range, c.direction, stand, n);
    const f = found[n - 1];
    c.got = !!f;
    if (!f) {
      c.key = c.primaryKey = c.value = undefined;
      return null;
    }
    c.at = f;
    c.key = decode(f[0]);
    c.primaryKey = decode(f[1]);
    c.value = c.withValue ? deserialize(f[2]) : undefined;
    return cursor;
  };
  const proceed = (cursor, from, n) => {
    const c = cursor[I];
    if (!c.got) throw invalidState("The cursor is being iterated or has iterated past its end.");
    c.got = false;
    request(c.store[I].tx, c.source, () => advance(cursor, from, n), c.request);
  };

  class IDBCursor {
    constructor(token, source, store, index, range, direction) {
      if (token !== TOKEN) illegal();
      hidden(this, I, { source, store, index, range, direction, at: null, got: false, key: undefined, primaryKey: undefined, value: undefined, withValue: false, request: null });
    }
    get source() { return this[I].source; }
    get direction() { return this[I].direction; }
    get key() { return this[I].key; }
    get primaryKey() { return this[I].primaryKey; }
    get request() { return this[I].request; }
    continue(key) {
      const c = this[I];
      if (key === undefined) return proceed(this, null, 1);
      const k = keyOf(key), forward = c.direction.startsWith("next");
      if (c.at && (forward ? k <= c.at[0] : k >= c.at[0])) throw dataError("The parameter is not beyond the cursor's position.");
      return proceed(this, [k, null, true], 1);
    }
    continuePrimaryKey(key, primaryKey) {
      const c = this[I];
      if (c.index === null || c.direction.endsWith("unique")) throw domError("InvalidAccessError", "continuePrimaryKey needs an index cursor that is not unique.");
      return proceed(this, [keyOf(key), keyOf(primaryKey), true], 1);
    }
    advance(n) {
      n = Number(n);
      if (!(n >= 1 && n <= ALL)) throw new TypeError("advance() needs a positive count.");
      return proceed(this, null, Math.floor(n));
    }
    update(value) {
      const c = this[I], s = c.store[I];
      writable(s.tx);
      if (!c.got || !c.withValue) throw invalidState();
      if (s.meta.keyPath === null) return write(c.store, value, c.primaryKey, false, this);
      const k = evaluate(value, s.meta.keyPath);
      if (k === undefined || encode(k) !== c.at[1]) throw dataError("The value's key differs from the cursor's.");
      return write(c.store, value, undefined, false, this);
    }
    delete() {
      const c = this[I], s = c.store[I];
      writable(s.tx);
      if (!c.got || !c.withValue) throw invalidState();
      const primary = c.at[1];
      return request(s.tx, this, () => { N.idb("delete", s.tx[I].id, s.name, [primary, primary, false, false]); });
    }
  }
  class IDBCursorWithValue extends IDBCursor {
    constructor(...args) {
      super(...args);
      this[I].withValue = true;
    }
    get value() { return this[I].value; }
  }

  // ---------------------------------------------------------- databases

  const load = (name) => {
    const d = N.idb("describe", name);
    const meta = { version: d ? d[0] : 0, stores: new Map() };
    for (const [store, path, autoIncrement, indexes] of d ? d[1] : []) {
      meta.stores.set(store, {
        keyPath: JSON.parse(path),
        autoIncrement,
        indexes: new Map(indexes.map(([n, p, unique, multiEntry]) => [n, { keyPath: JSON.parse(p), unique, multiEntry }])),
      });
    }
    return meta;
  };

  class IDBDatabase extends EventTarget {
    constructor(token, name, meta, version) {
      if (token !== TOKEN) illegal();
      super();
      hidden(this, I, { name, meta, version, closing: false, upgrade: null, before: null });
    }
    get name() { return this[I].name; }
    get version() { return this[I].version; }
    get objectStoreNames() { return names(this[I].meta.stores.keys()); }
    close() {
      this[I].closing = true;
      closed(this);
    }
    transaction(stores, mode, options) {
      const d = this[I];
      if (d.upgrade && !d.upgrade[I].finished) throw invalidState("A version change transaction is running.");
      if (d.closing) throw invalidState("The database connection is closing.");
      const scope = Array.from(new Set(typeof stores === "string" ? [stores] : Array.from(stores, String)));
      if (!scope.every((n) => d.meta.stores.has(n))) throw domError("NotFoundError", "One of the specified object stores was not found.");
      if (!scope.length) throw domError("InvalidAccessError", "The storeNames parameter was empty.");
      mode = mode === undefined ? "readonly" : String(mode);
      if (mode !== "readonly" && mode !== "readwrite") throw new TypeError("The mode provided is not 'readonly' or 'readwrite'.");
      const tx = new IDBTransaction(TOKEN, this, scope, mode, (options && options.durability) || "default");
      schedule(tx);
      return tx;
    }
    createObjectStore(name, options) {
      const d = this[I], tx = d.upgrade;
      if (!tx) throw invalidState("The database is not running a version change transaction.");
      upgrading(tx);
      name = String(name);
      const o = options || {};
      const keyPath = keyPathOf(o.keyPath), autoIncrement = !!o.autoIncrement;
      if (d.meta.stores.has(name)) throw domError("ConstraintError", "An object store with the specified name already exists.");
      if (autoIncrement && (keyPath === "" || Array.isArray(keyPath))) throw domError("InvalidAccessError", "A key generator needs a key path that is a single name.");
      N.idb("createStore", tx[I].id, name, JSON.stringify(keyPath), autoIncrement);
      d.meta.stores.set(name, { keyPath, autoIncrement, indexes: new Map() });
      return tx.objectStore(name);
    }
    deleteObjectStore(name) {
      const d = this[I], tx = d.upgrade;
      if (!tx) throw invalidState("The database is not running a version change transaction.");
      upgrading(tx);
      name = String(name);
      if (!d.meta.stores.has(name)) throw domError("NotFoundError", "The specified object store was not found.");
      N.idb("deleteStore", tx[I].id, name);
      d.meta.stores.delete(name);
      const s = tx[I].stores.get(name);
      if (s) s[I].gone = true;
      tx[I].stores.delete(name);
    }
  }
  defineHandlers(IDBDatabase.prototype, ["abort", "close", "error", "versionchange"]);

  const copyMeta = (meta) => ({
    version: meta.version,
    stores: new Map(Array.from(meta.stores, ([n, s]) => [n, { keyPath: s.keyPath, autoIncrement: s.autoIncrement, indexes: new Map(s.indexes) }])),
  });

  // a connection with nothing left to do is gone; that may unblock a job
  const closed = (db) => {
    const name = db.name;
    if (listOf(live, name).some((t) => t[I].db === db)) return;
    remove(listOf(connections, name), db);
    const job = listOf(jobs, name)[0];
    if (job && job.waiting && !listOf(connections, name).length) {
      const go = job.waiting;
      job.waiting = null;
      later(go);
    }
  };

  // open and delete requests of one database run one at a time
  const enqueue = (name, run) => {
    const list = listOf(jobs, name);
    list.push({ run, waiting: null });
    if (list.length === 1) later(() => run(list[0]));
  };
  const done = (name) => {
    const list = listOf(jobs, name);
    list.shift();
    if (list.length) later(() => list[0].run(list[0]));
  };
  // tell the other connections, then go on once they are closed
  const whenAlone = (job, request, name, oldVersion, newVersion, go) => {
    const open = listOf(connections, name);
    for (const db of open.slice()) {
      if (!db[I].closing) send(db, "versionchange", null, { oldVersion, newVersion });
    }
    if (!open.length) return go();
    job.waiting = go;
    if (open.some((db) => !db[I].closing)) send(request, "blocked", null, { oldVersion, newVersion });
  };

  const openJob = (job, request, name, asked) => {
    let meta;
    try {
      meta = load(name);
    } catch (e) {
      settle(request, undefined, e);
      send(request, "error", { bubbles: true, cancelable: true });
      return done(name);
    }
    const current = meta.version;
    const version = asked === undefined ? current || 1 : asked;
    const fail = (error) => {
      settle(request, undefined, error);
      send(request, "error", { bubbles: true, cancelable: true });
      done(name);
    };
    if (version < current) return fail(domError("VersionError", "The requested version (" + version + ") is less than the existing version (" + current + ")."));
    const db = new IDBDatabase(TOKEN, name, meta, version);
    const succeed = () => {
      request[I].transaction = null;
      settle(request, db);
      send(request, "success");
      done(name);
    };
    if (version === current) {
      listOf(connections, name).push(db);
      return succeed();
    }
    whenAlone(job, request, name, current, version, function upgrade() {
      // transactions of closed connections finish first
      if (listOf(live, name).length) return later(upgrade);
      listOf(connections, name).push(db);
      const d = db[I];
      d.before = copyMeta(meta);
      const tx = new IDBTransaction(TOKEN, db, [], "versionchange", "default");
      d.upgrade = tx;
      tx[I].after = (committed) => {
        d.upgrade = null;
        if (committed && !d.closing) return later(succeed);
        db.close();
        later(() => fail(domError("AbortError", "The version change transaction was aborted.")));
      };
      try {
        N.idb("setVersion", begin(tx), version);
      } catch (e) {
        abort(tx, e);
        return;
      }
      d.meta.version = version;
      request[I].transaction = tx;
      hidden(request, PARENT, tx);
      settle(request, db);
      if (send(request, "upgradeneeded", null, { oldVersion: current, newVersion: version }).threw) {
        abort(tx, domError("AbortError", "The upgradeneeded handler threw."));
      }
      schedule(tx);
    });
  };

  class IDBFactory {
    constructor(token) {
      if (token !== TOKEN) illegal();
    }
    open(name, version) {
      if (arguments.length < 1) throw new TypeError("Failed to execute 'open' on 'IDBFactory': 1 argument required.");
      name = String(name);
      if (version !== undefined) {
        version = Number(version);
        if (!(version >= 1 && version <= Number.MAX_SAFE_INTEGER)) throw new TypeError("The version provided must not be 0 or out of range.");
        version = Math.floor(version);
      }
      // pages without an origin throw here
      N.idb("databases");
      const r = new IDBOpenDBRequest(TOKEN, null, null);
      enqueue(name, (job) => openJob(job, r, name, version));
      return r;
    }
    deleteDatabase(name) {
      name = String(name);
      N.idb("databases");
      const r = new IDBOpenDBRequest(TOKEN, null, null);
      enqueue(name, (job) => {
        const old = load(name).version;
        whenAlone(job, r, name, old, null, () => {
          N.idb("deleteDatabase", name);
          settle(r, undefined);
          send(r, "success", null, { oldVersion: old, newVersion: null });
          done(name);
        });
      });
      return r;
    }
    databases() {
      try {
        return Promise.resolve(N.idb("databases").map(([name, version]) => ({ name, version })));
      } catch (e) {
        return Promise.reject(e);
      }
    }
    cmp(a, b) {
      const x = keyOf(a), y = keyOf(b);
      return x < y ? -1 : x > y ? 1 : 0;
    }
  }

  const classes = { DOMStringList, IDBCursor, IDBCursorWithValue, IDBDatabase, IDBFactory, IDBIndex, IDBKeyRange, IDBObjectStore, IDBOpenDBRequest, IDBRequest, IDBTransaction, IDBVersionChangeEvent };
  return { classes, indexedDB: new IDBFactory(TOKEN) };
}
