// Spec edge cases fixed from the test262 failure list: iterator closing,
// throwing array algorithms, species, Promise subclassing, array length.

// ---- iterator closing
function closable(next, log) {
  return {
    [Symbol.iterator]() {
      return {
        next,
        return() {
          log.push("return");
          return {};
        },
      };
    },
  };
}

test("for-of does not close when next(), done or value throw", () => {
  const log = [];
  try {
    for (const x of closable(() => { throw new RangeError("n"); }, log)) {}
  } catch (e) {}
  try {
    for (const x of closable(() => ({ done: false, get value() { throw 1; } }), log)) {}
  } catch (e) {}
  eq(log, []);
});

test("for-of closes on a throwing body, and the body's error wins", () => {
  const it = {
    [Symbol.iterator]() {
      return { next: () => ({ done: false, value: 1 }), return() { throw new RangeError("close"); } };
    },
  };
  throws(EvalError, () => { for (const x of it) throw new EvalError("body"); });
});

test("a non-callable iterator.return is a TypeError on break", () => {
  const it = { [Symbol.iterator]: () => ({ next: () => ({ done: false, value: 1 }), return: 1 }) };
  throws(TypeError, () => { for (const x of it) break; });
});

test("Promise combinators: no close on next() errors, close on resolve errors, ignore setters", async () => {
  for (const name of ["all", "allSettled", "any", "race"]) {
    const log = [];
    const r = await Promise[name](closable(() => { throw new RangeError("n"); }, log)).then(() => "ok", (e) => e.name);
    eq(r, "RangeError");
    eq(log, []);
  }

  // Promise.any closes when promiseResolve throws, ignoring return() results
  {
  const log = [];
  const iter = { [Symbol.iterator]: () => ({ next: () => ({ done: false, value: null }), return() { log.push(1); } }) };
  const old = Promise.resolve;
  Promise.resolve = () => { throw new EvalError("r"); };
  try {
    const e = await Promise.any(iter).then(() => null, (e) => e);
    eq(e.name, "EvalError");
    eq(log, [1]);
  } finally {
    Promise.resolve = old;
  }
  }

  // combinators ignore indexed setters on Array.prototype
  {
  Object.defineProperty(Array.prototype, 0, { set() { throw new EvalError("setter"); }, configurable: true });
  try {
    eq(await Promise.all([42]), [42]);
  } finally {
    delete Array.prototype[0];
  }
  }
});

test("Object.fromEntries closes the iterator on bad entries", () => {
  for (const entry of [null, "ab", 1]) {
    const log = [];
    throws(TypeError, () => Object.fromEntries(closable(() => ({ done: false, value: entry }), log)));
    eq(log, ["return"]);
  }
  const log = [];
  const key = { toString() { throw new EvalError("k"); } };
  throws(EvalError, () => Object.fromEntries(closable(() => ({ done: false, value: [key, 1] }), log)));
  eq(log, ["return"]);
  eq(Object.fromEntries([["a", 1], ["b", 2]]), { a: 1, b: 2 });
});

// ---- Promise capabilities
test("Promise.resolve/reject/withResolvers build through the receiver", () => {
  class P extends Promise {}
  ok(Promise.resolve.call(P, 1) instanceof P);
  ok(Promise.reject.call(P, 1).catch(() => {}) instanceof P);
  ok(Promise.withResolvers.call(P).promise instanceof P);
  throws(TypeError, () => Promise.resolve.call(undefined, 1));
  throws(TypeError, () => Promise.reject.call(1, 1));
  throws(TypeError, () => Promise.withResolvers.call(function () {}));
  throws(TypeError, () => Promise.resolve.call(function (ex) { ex(() => {}, 1); }, 1));
});

test("Promise.prototype.then uses the species constructor", () => {
  let n = 0;
  class P extends Promise {
    static get [Symbol.species]() { n++; return Promise; }
  }
  const p = P.resolve(1);
  ok(!(p.then() instanceof P));
  eq(n, 1);
  const q = Promise.resolve(1);
  q.constructor = { [Symbol.species]: function (ex) { ex(() => {}, () => {}); } };
  ok(!(q.then() instanceof Promise));
  q.constructor = null;
  throws(TypeError, () => q.then());
});

test("Promise.prototype.finally callbacks are anonymous", () => {
  let seen;
  const p = Promise.resolve();
  p.constructor = { [Symbol.species]: function (ex) { ex(() => {}, () => {}); } };
  p.then = function (a, b) { seen = a; return 0; };
  Promise.prototype.finally.call(p, () => {});
  eq(seen.name, "");
  eq(seen.length, 1);
});

// ---- array length
test("array length: RangeError before TypeError, value coerced twice", () => {
  throws(RangeError, () => Object.defineProperty([], "length", { value: -1 }));
  const a = [];
  Object.defineProperty(a, "length", { writable: false });
  throws(RangeError, () => Object.defineProperty(a, "length", { value: 2 ** 53 - 1, writable: true }));
  let calls = 0;
  const arr = [1, 2];
  const len = { valueOf() { if (++calls === 2) Object.defineProperty(arr, "length", { writable: false }); return 2; } };
  throws(TypeError, () => Object.defineProperty(arr, "length", { value: len, writable: true }));
  eq(calls, 2);
});

test("non-writable length does not freeze the elements", () => {
  const a = [1, 2, 3];
  Object.defineProperty(a, "length", { writable: false });
  Object.defineProperty(a, 1, { value: "x" });
  a[0] = "y";
  eq(a.slice(), ["y", "x", 3]);
  throws(TypeError, () => Object.defineProperty(a, 3, { value: 1 }));
  throws(TypeError, () => (function () { "use strict"; a.push(1); })());
});

test("shrinking stops at a non-configurable element", () => {
  const a = [0, 1, 2];
  Object.defineProperty(a, 1, { value: 1, configurable: false });
  throws(TypeError, () => Object.defineProperty(a, "length", { value: 0 }));
  eq(a.length, 2);
  eq(Object.getOwnPropertyDescriptor(a, "length").writable, true);
});

// ---- array algorithms
test("fast paths see indexed accessors on Array.prototype", () => {
  const array = [];
  let calls = 0;
  Object.defineProperty(Array.prototype, 0, { set() { Object.freeze(array); calls++; }, configurable: true });
  try {
    throws(TypeError, () => array.push(1));
    eq(calls, 1);
    eq(array.length, 0);
  } finally {
    delete Array.prototype[0];
  }
});

test("holes read through the prototype", () => {
  Array.prototype[1] = "p";
  try {
    const x = [0];
    x.length = 2;
    eq(x.pop(), "p");
    const y = [0];
    y.length = 2;
    ok(y.slice().hasOwnProperty(1));
  } finally {
    delete Array.prototype[1];
  }
});

test("copyWithin follows the spec: holes delete, failures throw", () => {
  eq([1, , 3, 4].copyWithin(0, 1), [, 3, 4, 4]);
  eq([1, 2, 3, 4, 5].copyWithin(1, 0), [1, 1, 2, 3, 4]);
  const o = { length: 43 };
  Object.defineProperty(o, "42", { configurable: false, writable: true });
  throws(TypeError, () => Array.prototype.copyWithin.call(o, 42, 0));
  const p = new Proxy([1, 2, 3], { has(t, k) { if (k === "1") throw new EvalError("has"); return k in t; } });
  throws(EvalError, () => Array.prototype.copyWithin.call(p, 0, 1));
});

test("indexOf/lastIndexOf/includes check length first and see accessors", () => {
  let n = 0;
  const from = { valueOf() { n++; return 0; } };
  eq([].indexOf(1, from), -1);
  eq([].lastIndexOf(1, from), -1);
  eq([].includes(1, from), false);
  eq(n, 0);
  const a = [0, 1, 2];
  Object.defineProperty(a, 2, { get() { return "g"; }, configurable: false });
  eq(a.indexOf("g"), 2);
  eq(a.lastIndexOf("g"), 2);
});

test("reverse deletes the element that vanished", () => {
  const a = ["first", "second"];
  Object.defineProperty(a, 0, { get() { a.length = 0; return "first"; }, configurable: true });
  a.reverse();
  eq(0 in a, false);
  eq(a[1], "first");
  eq([1, , 3].reverse(), [3, , 1]);
});

test("push past 2^53 - 1 is a TypeError", () => {
  throws(TypeError, () => Array.prototype.push.call({ length: 2 ** 53 - 1 }, 1));
  eq(Array.prototype.push.call({ length: NaN }, "a"), 1);
});

test("slice, splice and concat use ArraySpeciesCreate", () => {
  for (const m of ["slice", "splice", "concat"]) {
    let calls = 0;
    const a = [1, 2, 3];
    a.constructor = { [Symbol.species]: function (n) { calls++; return { length: 0 }; } };
    const r = a[m](0, 1);
    eq(calls, 1);
    eq(r[0], 1);
    a.constructor = 1;
    throws(TypeError, () => a[m](0, 1));
    a.constructor = { [Symbol.species]: 1 };
    throws(TypeError, () => a[m](0, 1));
  }
  const nonExt = (m) => {
    const a = [1];
    a.constructor = { [Symbol.species]: function () { return Object.preventExtensions({}); } };
    throws(TypeError, () => a[m](0, 1));
  };
  nonExt("slice");
  nonExt("splice");
  nonExt("concat");
});

test("concat reads constructor before @@isConcatSpreadable", () => {
  const log = [];
  const a = new Proxy([], { get(t, k) { log.push(String(k)); return t[k]; } });
  Array.prototype.concat.call(a);
  eq(log.slice(0, 2), ["constructor", "Symbol(Symbol.isConcatSpreadable)"]);
});

test("Array.of goes through the receiver", () => {
  function C(n) { this.n = n; }
  const r = Array.of.call(C, "a", "b");
  ok(r instanceof C);
  eq(r.n, 2);
  eq(r.length, 2);
  throws(TypeError, () => Array.of.call(function () { return Object.freeze({}); }, 1));
});

test("CreateDataProperty refuses to redefine a non-configurable property", () => {
  throws(TypeError, () => Array.from.call(function () { Object.defineProperty(this, 0, { value: 1, configurable: false }); }, [1]));
});

test("Object.prototype has an immutable prototype", () => {
  throws(TypeError, () => Object.setPrototypeOf(Object.prototype, {}));
  eq(Reflect.setPrototypeOf(Object.prototype, {}), false);
  eq(Reflect.setPrototypeOf(Object.prototype, null), true);
});

test("species returning the source array writes element by element", () => {
  const mk = () => {
    const a = [1, 2, 3, 4];
    a.constructor = { [Symbol.species]: function () { return a; } };
    return a;
  };
  let a = mk();
  const r = a.slice(1, 3);
  ok(r === a);
  eq(Array.from(a), [2, 3]);
  a = mk();
  const s = a.splice(1, 2);
  ok(s === a);
  eq(a.length, 2);
  eq(a[0], 2);
  eq(1 in a, false);
  a = mk();
  const c = a.concat([9]);
  ok(c === a);
  eq(Array.from(a), [1, 2, 3, 4, 9]);
});

// ---- set methods, builtin receivers, string coercion order
test("Set methods read each iterator value once and iterate this live", () => {
  const seen = [];
  const other = {
    size: 4,
    has() { return false; },
    keys() {
      let i = 0;
      const vals = ["a", "b", "c", "d"];
      return { next() { return { done: i >= vals.length, get value() { seen.push(vals[i]); return vals[i++]; } }; } };
    },
  };
  const u = new Set(["a", "d"]).union(other);
  eq([...u], ["a", "d", "b", "c"]);
  eq(seen, ["a", "b", "c", "d"]);
  const base = new Set(["a", "b", "c"]);
  const evil = { size: 3, has(v) { if (v === "a") base.delete("c"); return ["x", "a", "b"].includes(v); }, keys() { throw 1; } };
  ok(base.isSubsetOf(evil));
  eq([...base], ["a", "b"]);
});

test("WeakRef and FinalizationRegistry check their receiver", () => {
  const unregister = FinalizationRegistry.prototype.unregister;
  let threw = false;
  try { unregister.call({}, {}); } catch (e) { threw = e instanceof TypeError; }
  ok(threw);
  const fr = new FinalizationRegistry(() => {});
  const token = {};
  fr.register({}, undefined, token);
  ok(unregister.call(fr, token) === true);
  ok(fr.unregister(token) === false);
});

test("Date extended years: -000000 rejected, negative years padded to 4 digits", () => {
  ok(Number.isNaN(Date.parse("-000000-03-31T00:45Z")));
  ok(new Date(Date.UTC(-1, 0, 1)).toUTCString().includes(" -0001 "));
});

test("String methods: IsRegExp via Symbol.match, split converts separator first", () => {
  const sv = { get [Symbol.match]() { throw new RangeError("m"); } };
  let threw = false;
  try { "abc".startsWith(sv); } catch (e) { threw = e instanceof RangeError; }
  ok(threw);
  let calls = 0;
  "abc".split({ toString() { calls++; return ","; } }, 0);
  eq(calls, 1);
  eq("ab".padStart.length, 1);
});

test("Object.keys lists lazily created function keys before later keys", () => {
  const fn = () => {};
  fn.a = 1;
  Object.defineProperty(fn, "length", { enumerable: true });
  eq(Object.keys(fn), ["length", "a"]);
});

// Member references: evaluation order.
{
  let key = { toString() { throw new Error("key converted"); } };
  let caught;
  try { null[key] += 1; } catch (e) { caught = e; }
  if (!(caught instanceof TypeError)) throw new Error("null base must be a TypeError first");
  let seen = 0;
  let o = { m() { return super[{ toString() { seen++; return "x"; } }] ||= 5; }, __proto__: { x: 0 } };
  if (o.m() !== 5 || seen !== 1 || o.x !== 5) throw new Error("super ||=");
}

// Private methods belong to instances, and only to them.
{
  class A { #m() { return 1; } static #s() { return 2; } static s(t) { return t.#s(); } call(o) { return o.#m(); } }
  const a = new A();
  if (a.call(a) !== 1 || A.s(A) !== 2) throw new Error("private call");
  for (const bad of [() => a.call(Object.create(a)), () => a.call(A.prototype), () => A.s(class extends A {})]) {
    let ok = false;
    try { bad(); } catch (e) { ok = e instanceof TypeError; }
    if (!ok) throw new Error("private element was inherited");
  }
}

// Sloppy functions with plain parameters: `arguments` aliases them.
{
  const f = function (a, b) { a = a || {}; arguments[1] = 7; return [arguments[0] === a, b, arguments.length]; };
  if (String(f(0, 1)) !== "true,7,2") throw new Error("mapped arguments");
  const g = function (a) { a = 2; return arguments[0]; };
  if (g() !== undefined || g(1) !== 2) throw new Error("unpassed arguments are not mapped");
  const s = function (a) { "use strict"; a = 2; return arguments[0]; };
  if (s(1) !== 1) throw new Error("strict arguments are a copy");
  const d = function (a) { delete arguments[0]; arguments[0] = 3; return a; };
  if (d(1) !== 1) throw new Error("delete unmaps");
}

if (eval("String.raw`a\rb`") !== "a\nb") throw new Error("CR in template");
if (Math.round(-9007199254740991) !== -9007199254740991 || Math.round(2.5) !== 3 || Math.round(-2.5) !== -2) throw new Error("round");
{ function f() {} Object.defineProperty(f, "length", { value: 3.7 }); if (f.bind().length !== 3) throw new Error("bind length"); }

// Stack traces report the current line on slow arithmetic, comparisons, and TDZ checks.
{
  const noop = () => {};
  const check = (fn, wantLine, label) => {
    let stack = "";
    try { fn(); } catch (e) { stack = e.stack; }
    if (!stack.includes(":" + wantLine + ")") && !stack.includes(":" + wantLine + "\n") && !stack.endsWith(":" + wantLine)) {
      throw new Error(label + " stack line: " + stack);
    }
  };
  let captured = "";
  const probe = { valueOf() { captured = new Error().stack; return 1; } };
  const addLine = () => {
    noop();
    return 1 + probe;
  };
  addLine();
  if (!captured.includes(":404")) throw new Error("valueOf Add stack: " + captured);
  const subErr = () => {
    noop();
    return 10 - { valueOf() { throw new Error("sub"); } };
  };
  check(subErr, 410, "valueOf Sub throw");
  const symErr = () => {
    noop();
    return 1 + { valueOf() { return Symbol("sym"); } };
  };
  check(symErr, 415, "valueOf Symbol TypeError");
  const cmpProbe = { valueOf() { captured = new Error().stack; return 2; } };
  const ltLine = () => {
    noop();
    return 1 < cmpProbe;
  };
  ltLine();
  if (!captured.includes(":421")) throw new Error("valueOf Lt stack: " + captured);
  const tdzErr = () => {
    noop();
    let x = x;
  };
  check(tdzErr, 427, "TDZ ReferenceError");
}

