// Iteration protocol and generators.

test("generator basics", () => {
  function* gen() {
    const r = yield 1;
    yield r * 2;
    return 9;
  }
  const g = gen();
  eq([g.next().value, g.next(21).value, g.next(), g.next()], [1, 42, { value: 9, done: true }, { value: undefined, done: true }]);
  eq(Object.prototype.toString.call(g), "[object Generator]");
  ok(g[Symbol.iterator]() === g);
  eq(typeof gen.prototype.next, "function");
});

test("yield* delegation", () => {
  function* inner() {
    yield 1;
    yield 2;
    return 3;
  }
  function* outer() {
    const r = yield* inner();
    yield r;
    yield* [4, 5];
    yield* "ab";
  }
  eq([...outer()], [1, 2, 3, 4, 5, "a", "b"]);
});

test("generator return runs finally", () => {
  const log = [];
  function* g() {
    try {
      yield 1;
      yield 2;
    } finally {
      log.push("cleanup");
    }
  }
  const it = g();
  it.next();
  eq([it.return(7), log, it.next()], [{ value: 7, done: true }, ["cleanup"], { value: undefined, done: true }]);
  const fresh = g();
  eq([fresh.return(4), log.length], [{ value: 4, done: true }, 1]);
});

test("generator return through catch and yield in finally", () => {
  const log = [];
  function* g1() {
    try {
      yield 1;
    } catch (e) {
      log.push("caught " + e);
    } finally {
      log.push("fin");
    }
  }
  let it = g1();
  it.next();
  eq([it.return(5), log], [{ value: 5, done: true }, ["fin"]]);
  function* g2() {
    try {
      yield 1;
    } finally {
      yield "in finally";
      log.push("after");
    }
  }
  it = g2();
  it.next();
  eq([it.return(9), it.next(), log.slice(1)], [{ value: "in finally", done: false }, { value: 9, done: true }, ["after"]]);
  function* g3() {
    try {
      yield 1;
    } finally {
      return "override";
    }
  }
  it = g3();
  it.next();
  eq(it.return(1), { value: "override", done: true });
});

test("generator throw", () => {
  function* g() {
    try {
      yield 1;
    } catch (e) {
      yield "caught " + e;
    }
    yield "after";
  }
  const it = g();
  it.next();
  eq([it.throw("x"), it.next(), it.next()], [{ value: "caught x", done: false }, { value: "after", done: false }, { value: undefined, done: true }]);
  const early = g();
  throws(Error, () => early.throw(new Error("early")));
  eq(early.next().done, true);
});

test("yield* forwards return and throw", () => {
  const log = [];
  function* inner() {
    try {
      yield "a";
      yield "b";
    } finally {
      log.push("inner fin");
    }
  }
  function* outer() {
    try {
      yield* inner();
    } finally {
      log.push("outer fin");
    }
  }
  let it = outer();
  it.next();
  eq([it.return(3), log], [{ value: 3, done: true }, ["inner fin", "outer fin"]]);
  function* innerT() {
    try {
      yield 1;
    } catch (e) {
      yield "got " + e;
    }
  }
  function* outerT() {
    return yield* innerT();
  }
  it = outerT();
  it.next();
  eq([it.throw("x"), it.next()], [{ value: "got x", done: false }, { value: undefined, done: true }]);
});

test("generator is not reentrant", () => {
  let it;
  function* g() {
    it.next();
    yield 1;
  }
  it = g();
  throws(TypeError, () => it.next());
});

test("custom iterables", () => {
  const range = {
    from: 1,
    to: 3,
    [Symbol.iterator]() {
      let c = this.from;
      const t = this.to;
      return { next: () => (c <= t ? { value: c++, done: false } : { value: undefined, done: true }) };
    },
  };
  eq([...range], [1, 2, 3]);
  eq(Array.from(range), [1, 2, 3]);
  const [first, ...others] = range;
  eq([first, others], [1, [2, 3]]);
  let sum = 0;
  for (const v of range) sum += v;
  eq(sum, 6);
});

test("for-of closes iterators on early exit", () => {
  const log = [];
  const it = {
    [Symbol.iterator]() {
      return {
        next() {
          return { value: 1, done: false };
        },
        return() {
          log.push("ret");
          return {};
        },
      };
    },
  };
  for (const x of it) break;
  try {
    for (const x of it) throw new Error("stop");
  } catch {}
  (() => {
    for (const x of it) return;
  })();
  const [a] = it;
  eq(log, ["ret", "ret", "ret", "ret"]);
});

test("destructuring closes generators", () => {
  const log = [];
  function* g() {
    try {
      yield 1;
      yield 2;
    } finally {
      log.push("closed");
    }
  }
  const [first] = g();
  eq([first, log], [1, ["closed"]]);
});

test("built-in iterators", () => {
  const arr = ["a", "b"];
  eq([...arr.keys()], [0, 1]);
  eq([...arr.entries()], [[0, "a"], [1, "b"]]);
  eq([...arr.values()], ["a", "b"]);
  ok(arr[Symbol.iterator] === arr.values);
  const ai = arr[Symbol.iterator]();
  eq(Object.prototype.toString.call(ai), "[object Array Iterator]");
  eq([ai.next(), ai.next(), ai.next()], [{ value: "a", done: false }, { value: "b", done: false }, { value: undefined, done: true }]);
  eq([..."a😀b"], ["a", "😀", "b"]);
  const live = [1];
  const li = live.values();
  li.next();
  live.push(2);
  eq(li.next().value, 2);
});

test("infinite generators with take", () => {
  function* naturals() {
    let n = 0;
    while (true) yield n++;
  }
  const out = [];
  for (const n of naturals()) {
    if (n > 4) break;
    out.push(n);
  }
  eq(out, [0, 1, 2, 3, 4]);
});

test("generator methods and arguments", () => {
  const o = {
    *gen(a, b) {
      yield a;
      yield b;
      yield arguments.length;
    },
  };
  eq([...o.gen(1, 2)], [1, 2, 2]);
  class K {
    *[Symbol.iterator]() {
      yield* [1, 2];
    }
  }
  eq([...new K()], [1, 2]);
});

test("generator parameters are bound at the call, the body runs at next()", () => {
  const log = [];
  function* g(a = log.push("default"), [b] = [log.push("pattern")]) {
    log.push("body");
    yield a + b;
  }
  const it = g();
  log.push("called");
  eq(it.next().value, 3);
  eq(log, ["default", "pattern", "called", "body"]);

  // errors in the parameters are thrown by the call itself
  function* bad(x = (() => { throw new RangeError("p"); })()) {}
  throws(RangeError, () => bad());
  function* destr([x]) {}
  throws(TypeError, () => destr(null));
  class C {
    *m({ a }) { yield a; }
    static async *n(x = (() => { throw new RangeError("q"); })()) {}
  }
  throws(TypeError, () => new C().m());
  throws(RangeError, () => C.n());
  eq([...new C().m({ a: 4 })], [4]);

  // arguments and rest are those of the call
  function* args(a, ...rest) {
    yield arguments.length;
    yield rest;
  }
  eq([...args(1, 2, 3)], [3, [2, 3]]);
});

test("built-in iterators stepped without next() behave the same", () => {
  const m = new Map([[1, "a"], [2, "b"], [3, "c"]]);
  const seen = [];
  for (const [k, v] of m) {
    seen.push(k + v);
    if (k === 1) {
      m.delete(2);
      m.set(4, "d");
    }
  }
  eq(seen, ["1a", "3c", "4d"]);
  const s = new Set([undefined, 0, "x"]);
  eq([...s], [undefined, 0, "x"]);
  eq(Array.from(s.entries()), [[undefined, undefined], [0, 0], ["x", "x"]]);
  const all = [];
  s.forEach((v, k, o) => all.push(v === k && o === s));
  eq(all, [true, true, true]);
  const half = s.values();
  half.next();
  eq(Array.from(half), [0, "x"]);
  eq(Array.from(half), []);
  eq(Array.from("a😀"), ["a", "😀"]);
  class A extends Array {}
  ok(A.from(s) instanceof A);
});

test("a replaced next() is called, but not by Set and Map methods", () => {
  const proto = Object.getPrototypeOf(new Set().values());
  const next = proto.next;
  let calls = 0;
  proto.next = function () {
    calls++;
    return next.call(this);
  };
  try {
    const s = new Set([1, 2]);
    eq([...s], [1, 2]);
    eq(Array.from(s), [1, 2]);
    eq(calls, 6);
    s.forEach(() => {});
    eq([...s.union(new Set())].length, 2);
    eq(calls, 6 + 1 + 3);
  } finally {
    proto.next = next;
  }
});

test("yield* passes unfinished inner iterator results through without reading value", () => {
  const make = (r) => ({
    [Symbol.iterator]() { return this; },
    next() { return r; },
    return() { return r; },
    throw() { return r; },
  });
  let reads = 0;
  const raw = { get value() { reads++; throw new Error("value read"); }, done: false };
  function* g(it) { yield* it; }
  const a = g(make(raw));
  eq(a.next(), raw);
  eq(a.throw("x"), raw);
  eq(a.return(1), raw);
  eq(reads, 0);
  const doneNoVal = { done: true };
  let ret = "unset";
  function* g2() { ret = yield* make(doneNoVal); }
  const b = g2();
  const fin = b.next();
  eq(fin.done, true);
  eq(fin.value, undefined);
  eq(ret, undefined);
});
