// `with` statements (sloppy mode): names in the body look in the object
// first (HasProperty, then @@unscopables), then fall back to the static
// binding or the global.

test("reads and writes go to the object when it has the name", () => {
  var o = { a: 1 };
  var a = "outer";
  with (o) {
    eq(a, 1);
    a = 2;
  }
  eq(o.a, 2);
  eq(a, "outer");
});

test("names the object lacks fall through", () => {
  var o = {};
  var x = 5;
  with (o) {
    eq(x, 5);
    x = 6;
    y = 7; // sloppy: creates a global
  }
  eq(x, 6);
  eq(globalThis.y, 7);
  delete globalThis.y;
});

test("inherited properties count", () => {
  var o = Object.create({ inherited: 1 });
  with (o) {
    inherited = 2;
  }
  eq(o.hasOwnProperty("inherited"), true);
  eq(o.inherited, 2);
});

test("calls through the object get it as this", () => {
  var o = {
    n: 42,
    m() {
      return this.n;
    },
  };
  with (o) {
    eq(m(), 42);
    eq((m)(), 42);
  }
  function f() {
    return this === undefined || this === globalThis;
  }
  with ({}) {
    ok(f(), "plain function keeps its default this");
  }
});

test("typeof, delete, update and compound assignment", () => {
  var o = { n: 1, gone: 1 };
  with (o) {
    eq(typeof n, "number");
    eq(typeof notThere, "undefined");
    n++;
    n += 10;
    ++n;
    eq(delete gone, true);
  }
  eq(o.n, 13);
  eq("gone" in o, false);
});

test("var with an initialiser assigns through the object", () => {
  var o = { v: 1 };
  with (o) {
    var v = 2;
  }
  eq(o.v, 2);
  eq(v, undefined); // the function's var stays untouched
});

test("@@unscopables", () => {
  var o = { a: 1, b: 2, [Symbol.unscopables]: { a: true } };
  var a = "outer-a";
  with (o) {
    eq(a, "outer-a");
    eq(b, 2);
  }
  var o2 = { a: 1, [Symbol.unscopables]: { a: false } };
  with (o2) {
    eq(a, 1);
  }
  // a non-object @@unscopables is ignored
  var o3 = { a: 1, [Symbol.unscopables]: 5 };
  with (o3) {
    eq(a, 1);
  }
  with (Array.prototype) {
    // hidden by Array.prototype[@@unscopables]
    eq(typeof values, "undefined");
    eq(typeof find, "undefined");
    eq(typeof flat, "undefined");
    eq(typeof push, "function");
  }
  var find = "mine";
  with ([]) {
    eq(find, "mine");
  }
});

test("nested with, closures and generators", () => {
  var a = { x: 1 };
  var b = { y: 2 };
  with (a) {
    with (b) {
      eq(x + y, 3);
      var get = () => x * 10 + y;
    }
  }
  a.x = 5;
  eq(get(), 52);
  function* g() {
    with ({ k: 1 }) {
      yield k;
      yield k + 1;
    }
  }
  eq([...g()], [1, 2]);
});

test("the reference is resolved before the right-hand side runs", () => {
  var o = { p: 1 };
  var p = "outer";
  with (o) {
    p = (delete o.p, 5);
  }
  eq(p, "outer");
  eq(o.p, 5);
});

test("null and undefined are a TypeError, primitives are boxed", () => {
  throws(TypeError, () => {
    with (null) {
    }
  });
  throws(TypeError, () => {
    with (undefined) {
    }
  });
  with ("abc") {
    eq(length, 3);
    eq(charAt(1), "b");
  }
});

test("break, continue and return leave the scope", () => {
  var o = { z: 1 };
  var out = [];
  for (var i = 0; i < 3; i++) {
    with (o) {
      if (i == 1) continue;
      out.push(z);
      if (i == 2) break;
    }
  }
  eq(out, [1, 1]);
  function f() {
    with (o) {
      return z;
    }
  }
  eq(f(), 1);
  l: with (o) {
    break l;
  }
});

test("function declarations in the body", () => {
  var o = { f: 1 };
  with (o) {
    function f() {
      return "fn";
    }
    eq(typeof f, "function");
  }
});

test("the body of a strict function sees the object too", () => {
  var o = { a: 1 };
  with (o) {
    (function () {
      "use strict";
      eq(a, 1);
    })();
  }
});

test("strict mode rejects with", () => {
  throws(SyntaxError, () => eval("'use strict'; with ({}) {}"));
  throws(SyntaxError, () => new Function("'use strict'; with ({}) {}"));
  throws(SyntaxError, () => eval("with ({}) function f() {}"));
});

test("a proxy's has and deleteProperty traps run, and their errors propagate", () => {
  var log = [];
  var p = new Proxy({ a: 1 }, {
    has(t, k) { log.push("has " + String(k)); if (k === "boom") throw new TypeError("has"); return k in t; },
    deleteProperty(t, k) { log.push("delete " + String(k)); throw new RangeError("delete"); },
  });
  with (p) {
    eq(a, 1);
    throws(TypeError, () => boom);
    throws(RangeError, () => { delete a; });
  }
  eq(log.indexOf("has a") >= 0, true);
  eq(log.indexOf("delete a") >= 0, true);
});

test("destructuring resolves with binding before property read and default", () => {
  const scope = { x: 0 };
  const log = [];
  const p = new Proxy(scope, {
    has(t, k) { if (k === "x") log.push("has:x"); return k in t; },
  });
  const src = { get a() { log.push("get:a"); return 5; } };
  with (p) { ({ a: x } = src); }
  eq(scope.x, 5);
  eq(log.slice(0, 2).join(","), "has:x,get:a");
});
