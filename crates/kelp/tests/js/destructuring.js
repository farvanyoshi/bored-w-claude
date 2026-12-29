// Destructuring, spread, templates.

test("object and array patterns", () => {
  const { a, b: [x, , y = 5], ...rest } = { a: 1, b: [2, 3], c: 4, d: 5 };
  eq([a, x, y, rest], [1, 2, 5, { c: 4, d: 5 }]);
  const [p, [q, [r]]] = [1, [2, [3]]];
  eq([p, q, r], [1, 2, 3]);
  const { length } = "hello";
  eq(length, 5);
  const [s0, s1] = "hi";
  eq([s0, s1], ["h", "i"]);
});

test("defaults", () => {
  eq((({ a: { b = 2 } = {} } = {}) => b)(), 2);
  const [m = 1, n = m + 1] = [];
  eq([m, n], [1, 2]);
  const { u = "dflt", v = "dv" } = { u: null, v: undefined };
  eq([u, v], [null, "dv"]);
  let calls = 0;
  const [w = ++calls] = [0];
  eq([w, calls], [0, 0]);
});

test("assignment patterns", () => {
  let a, b;
  [a, b] = [1, 2];
  [a, b] = [b, a];
  eq([a, b], [2, 1]);
  const o = {};
  ({ x: o.x, y: o["y"] = 9 } = { x: 1 });
  eq(o, { x: 1, y: 9 });
  const arr = [];
  [arr[0], ...arr[1]] = [1, 2, 3];
  eq(arr, [1, [2, 3]]);
});

test("patterns in parameters and loops", () => {
  const f = ({ a, b = 2 }, [c, ...d]) => [a, b, c, d];
  eq(f({ a: 1 }, [3, 4, 5]), [1, 2, 3, [4, 5]]);
  const pairs = [];
  for (const [k, v] of Object.entries({ x: 1, y: 2 })) pairs.push(k + v);
  eq(pairs, ["x1", "y2"]);
  for (const { id } of [{ id: 7 }]) eq(id, 7);
});

test("destructuring errors", () => {
  throws(TypeError, () => {
    const { a } = null;
  });
  throws(TypeError, () => {
    const [a] = {};
  });
  throws(TypeError, () => {
    const [a] = 1;
  });
});

test("spread", () => {
  eq(Math.max(...[1, 9, 3]), 9);
  eq([...[1, 2], ...[3], ..."ab"], [1, 2, 3, "a", "b"]);
  const f = (...args) => args;
  eq(f(0, ...[1, 2], 3, ...[]), [0, 1, 2, 3]);
  function* g() {
    yield 1;
    yield 2;
  }
  eq([...g()], [1, 2]);
  class P {
    constructor(...a) {
      this.a = a;
    }
  }
  eq(new P(...[1, 2]).a, [1, 2]);
  eq([, ...[1]], [, 1]);
  throws(TypeError, () => [...{}]);
});

test("template literals", () => {
  eq(`x${1 + 1}y${"z"}`, "x2yz");
  eq(`multi
line`, "multi\nline");
  eq(`A\x42\n`, "AB\n");
  eq(`${`nested ${1}`}!`, "nested 1!");
  const o = { toString: () => "obj" };
  eq(`${o}`, "obj");
  eq(`a${[1, 2]}b`, "a1,2b");
});

test("tagged templates", () => {
  function tag(s, ...v) {
    return s.raw.join("|") + v.join(",");
  }
  eq(tag`a${1}b${2}c`, "a|b|c1,2");
  eq(String.raw`a\nb${1}`, "a\\nb1");
  function strs(s) {
    return s;
  }
  const s1 = strs`same`;
  const f = () => strs`same`;
  ok(f() === f(), "site object is cached per call site");
  ok(Object.isFrozen(s1));
  function cooked(s) {
    return [s[0], s.raw[0]];
  }
  eq(cooked`\unicode`, [undefined, "\\unicode"]);
  const obj = { m(s, v) { return this === obj && v; } };
  eq(obj.m`x${5}`, 5);
});

function tracked(n, onReturn) {
  const log = [];
  let i = 0;
  const it = {
    [Symbol.iterator]() { return this; },
    next() { log.push("next"); return { done: i >= n, value: i++ }; },
    return() { log.push("return"); return onReturn ? onReturn() : {}; },
  };
  return [it, log];
}

test("array patterns close an unfinished iterator", () => {
  let [it, log] = tracked(9);
  const [a] = it;
  eq(log, ["next", "return"]);
  [it, log] = tracked(9);
  (([]) => 0)(it);
  eq(log, ["return"]);
  [it, log] = tracked(1);
  let b, c;
  [b, c] = it;
  eq(log, ["next", "next"]);
  [it, log] = tracked(2);
  [...b] = it;
  eq(log, ["next", "next", "next"]);
  [it] = tracked(9, () => 1);
  throws(TypeError, () => { [b] = it; });
});

test("array patterns close on abrupt completion", () => {
  const boom = () => { throw new RangeError(); };
  const bad = () => { throw new TypeError(); };
  let [it, log] = tracked(9, bad);
  throws(RangeError, () => { const [, { [boom()]: x }] = it; });
  eq(log, ["next", "next", "return"]);
  // the target is evaluated before next(); return()'s error is dropped
  [it, log] = tracked(9, bad);
  throws(RangeError, () => { [{}[boom()]] = it; });
  eq(log, ["return"]);
  [it, log] = tracked(9);
  throws(RangeError, () => { [...{}[boom()]] = it; });
  eq(log, ["return"]);
});

test("a throwing next() or value does not close", () => {
  for (const step of [() => { throw new RangeError(); }, () => ({ get value() { throw new RangeError(); } })]) {
    let closed = false;
    const it = { [Symbol.iterator]() { return this; }, next: step, return() { closed = true; return {}; } };
    throws(RangeError, () => { const [a] = it; });
    eq(closed, false);
  }
});

test("generator return() inside a pattern closes, keeping return()'s error", () => {
  const [it, log] = tracked(9, () => { throw new RangeError(); });
  function* g() { [{}[yield]] = it; }
  const gen = g();
  gen.next();
  throws(RangeError, () => gen.return());
  eq(log, ["return"]);
});

test("array-literal swap fast path preserves order and falls back if Symbol.iterator changes", () => {
  function run() {
    let a = [1, 2, 3];
    [a[0], a[2]] = [a[2], a[0]];
    eq(a, [3, 2, 1]);
    let x = 10, y = 20;
    [x, y] = [y, x];
    eq([x, y], [20, 10]);
    const o = { p: 1, q: 2 };
    [o.p, o.q] = [o.q, o.p];
    eq([o.p, o.q], [2, 1]);
  }
  run();

  const log = [];
  const lhs = (name) => {
    log.push("obj-" + name);
    return { set v(val) { log.push("set-" + name + "=" + val); } };
  };
  const rhs = (val) => { log.push("rhs-" + val); return val; };
  function order() {
    [lhs("a").v, lhs("b").v] = [rhs(1), rhs(2)];
  }
  order();
  eq(log, ["rhs-1", "rhs-2", "obj-a", "set-a=1", "obj-b", "set-b=2"]);

  const orig = Array.prototype[Symbol.iterator];
  try {
    let used = 0;
    Array.prototype[Symbol.iterator] = function* () { used++; yield 99; yield 88; };
    function fallback() {
      let p = 0, q = 0;
      [p, q] = [1, 2];
      return [p, q];
    }
    eq(fallback(), [99, 88]);
    eq(used, 1);
  } finally {
    Array.prototype[Symbol.iterator] = orig;
  }

  // mutating Array.prototype[Symbol.iterator] while evaluating RHS triggers fallback
  try {
    function mutateRhs() {
      let p = 0, q = 0;
      const flip = () => {
        Array.prototype[Symbol.iterator] = function* () { yield 7; yield 8; };
        return 1;
      };
      [p, q] = [flip(), 2];
      return [p, q];
    }
    eq(mutateRhs(), [7, 8]);
  } finally {
    Array.prototype[Symbol.iterator] = orig;
  }
});
