// Statements and control flow, exceptions.

test("labels with break and continue", () => {
  const out = [];
  outer: for (let i = 0; i < 3; i++) {
    for (let j = 0; j < 3; j++) {
      if (j === 1) continue outer;
      if (i === 2) break outer;
      out.push(i + "" + j);
    }
  }
  eq(out, ["00", "10"]);
  let r = "no";
  block: {
    if (true) break block;
    r = "yes";
  }
  eq(r, "no");
});

test("switch", () => {
  function sw(v) {
    switch (v) {
      case 1:
        return "one";
      case "2":
        return "two";
      default:
        return "def";
      case 3:
        return "three";
    }
  }
  eq([sw(1), sw("2"), sw(2), sw(3), sw(4)], ["one", "two", "def", "three", "def"]);
  const log = [];
  switch (2) {
    case 1:
      log.push(1);
    case 2:
      log.push(2);
    case 3:
      log.push(3);
      break;
    case 4:
      log.push(4);
  }
  eq(log, [2, 3]);
  switch (0) {
    case 1: {
      let scoped = 1;
    }
  }
});

test("loops", () => {
  let i = 0;
  do {
    i++;
  } while (i < 5);
  eq(i, 5);
  let n = 0;
  while (true) {
    if (++n > 3) break;
  }
  eq(n, 4);
  let s = 0;
  for (let a = 0, b = 10; a < b; a++, b--) s++;
  eq(s, 5);
  for (;;) break;
  const ks = [];
  for (const k in { p: 1, q: 2 }) ks.push(k);
  eq(ks, ["p", "q"]);
  const inherited = Object.create({ base: 1 });
  inherited.own = 1;
  const keys = [];
  for (const k in inherited) keys.push(k);
  eq(keys, ["own", "base"]);
  const vs = [];
  for (const v of [1, 2, 3]) {
    if (v === 2) continue;
    vs.push(v);
  }
  eq(vs, [1, 3]);
  let x;
  for (x of "ab");
  eq(x, "b");
});

test("for-in skips deleted and shadowed keys", () => {
  const o = { a: 1, b: 2, c: 3 };
  const seen = [];
  for (const k in o) {
    if (k === "a") delete o.b;
    seen.push(k);
  }
  eq(seen, ["a", "c"]);
  const p = Object.create({ x: 1 });
  Object.defineProperty(p, "x", { value: 2, enumerable: false });
  const q = [];
  for (const k in p) q.push(k);
  eq(q, []);
});

test("try/catch/finally", () => {
  const log = [];
  function tf() {
    try {
      return 1;
    } finally {
      log.push("f");
    }
  }
  eq([tf(), log], [1, ["f"]]);
  function override() {
    try {
      return 1;
    } finally {
      return 2;
    }
  }
  eq(override(), 2);
  function swallow() {
    try {
      throw new Error("x");
    } finally {
      return "swallowed";
    }
  }
  eq(swallow(), "swallowed");
  function nested() {
    const l = [];
    try {
      try {
        throw 1;
      } finally {
        l.push("inner");
      }
    } catch (e) {
      l.push("caught " + e);
    } finally {
      l.push("outer");
    }
    return l;
  }
  eq(nested(), ["inner", "caught 1", "outer"]);
  let caught;
  try {
    throw { code: 5 };
  } catch ({ code }) {
    caught = code;
  }
  eq(caught, 5);
  try {
    throw 1;
  } catch {
    caught = "no binding";
  }
  eq(caught, "no binding");
});

test("finally with break and continue", () => {
  const log = [];
  for (const x of [1, 2, 3]) {
    try {
      if (x === 1) continue;
      if (x === 2) break;
    } finally {
      log.push("f" + x);
    }
  }
  eq(log, ["f1", "f2"]);
  const log2 = [];
  outer: for (let i = 0; i < 2; i++) {
    try {
      for (let j = 0; j < 2; j++) {
        try {
          if (j === 1) continue outer;
        } finally {
          log2.push(`in${i}${j}`);
        }
      }
    } finally {
      log2.push(`out${i}`);
    }
  }
  eq(log2, ["in00", "in01", "out0", "in10", "in11", "out1"]);
});

test("exceptions from the engine", () => {
  const e1 = throws(TypeError, () => null.x);
  ok(e1.message.length > 0);
  const e2 = throws(ReferenceError, () => undefinedVar);
  eq(e2.message, "undefinedVar is not defined");
  throws(TypeError, () => undefined());
  throws(TypeError, () => ({}).f());
  throws(TypeError, () => new 5());
  throws(RangeError, () => new Array(-1));
  throws(RangeError, () => (1).toFixed(101));
  throws(SyntaxError, () => JSON.parse("{bad"));
  throws(TypeError, () => {
    const c = 1;
    c = 2;
  });
});

test("error objects", () => {
  function f() {
    throw new Error("x");
  }
  try {
    f();
  } catch (e) {
    eq(e.stack.split("\n")[0], "Error: x");
    ok(e.stack.includes("at f (control.js:208)"));
    ok(e.stack.includes("(control.js:211)"));
  }
  const obj = { get s() { return new Error("g").stack; } };
  const dummy = 1 + 2;
  const gs = obj.s;
  ok(dummy === 3 && gs.includes("(control.js:219)"), gs);
  eq(String(new RangeError("bad")), "RangeError: bad");
  eq(new Error("a", { cause: 5 }).cause, 5);
  ok(new TypeError() instanceof Error);
  eq(Object.getPrototypeOf(TypeError), Error);
  eq(new Error().message, "");
  eq(Error("no new").message, "no new");
  const agg = new AggregateError([1, 2], "many");
  eq([agg.errors, agg.message, agg.name], [[1, 2], "many", "AggregateError"]);
  ok(!Object.keys(new Error("m")).includes("message"));
});

test("throw any value", () => {
  for (const v of [1, "s", null, undefined, { o: 1 }]) {
    try {
      throw v;
    } catch (e) {
      eq(e, v);
    }
  }
});

test("const and let", () => {
  const c = { inner: 1 };
  c.inner = 2;
  eq(c.inner, 2);
  throws(TypeError, () => {
    const k = 1;
    k++;
  });
  let l;
  eq(l, undefined);
});

test("with is a SyntaxError in strict code", () => {
  throws(SyntaxError, () => eval("'use strict'; with ({}) {}"));
});
