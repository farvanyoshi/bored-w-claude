// Functions, closures, scope, this.

test("closures", () => {
  function counter() {
    let n = 0;
    return () => ++n;
  }
  const c = counter();
  c();
  c();
  eq(c(), 3);
  const d = counter();
  eq(d(), 1);
});

test("let per-iteration bindings", () => {
  const fs = [];
  for (let i = 0; i < 3; i++) fs.push(() => i);
  eq(fs.map((f) => f()), [0, 1, 2]);
  const gs = [];
  for (const k of ["a", "b"]) gs.push(() => k);
  eq(gs.map((f) => f()), ["a", "b"]);
  const hs = [];
  for (const k in { x: 1, y: 2 }) hs.push(() => k);
  eq(hs.map((f) => f()), ["x", "y"]);
});

test("var in loops shares one binding", () => {
  var fs = [];
  for (var i = 0; i < 3; i++) fs.push(() => i);
  eq(fs.map((f) => f()), [3, 3, 3]);
});

test("hoisting", () => {
  eq(typeof hoisted, "function");
  eq(v, undefined);
  var v = 1;
  function hoisted() {}
  {
    function inBlock() {
      return "block";
    }
  }
  eq(inBlock(), "block");
});

test("shadowing and block scope", () => {
  const x = 1;
  {
    const x = 2;
    eq(x, 2);
    {
      let x = 3;
      eq(x, 3);
    }
  }
  eq(x, 1);
  let y = "outer";
  function f() {
    let y = "inner";
    return y;
  }
  eq([f(), y], ["inner", "outer"]);
});

test("default parameters", () => {
  eq(((a, b = a * 2) => a + b)(2), 6);
  eq(((a = 1, b = 2) => a + b)(undefined, 5), 6);
  eq(((a = 1) => a)(null), null);
  let calls = 0;
  const f = (x = ++calls) => x;
  f(1);
  f();
  eq(calls, 1);
});

test("rest parameters and arguments", () => {
  eq(((a, ...r) => r)(1, 2, 3), [2, 3]);
  eq(((...r) => r.length)(), 0);
  function args() {
    return arguments.length + ":" + Array.prototype.slice.call(arguments).join();
  }
  eq(args(1, 2, 3), "3:1,2,3");
  function sloppy(a) {
    arguments[0] = 9;
    return arguments[0];
  }
  eq(sloppy(1), 9);
  function len() {
    return arguments.length;
  }
  eq(len(undefined, undefined), 2);
});

test("function length and name", () => {
  eq([((a, b = 1, c) => 0).length, ((...r) => 0).length, function (a, b) {}.length], [1, 0, 2]);
  const named = () => {};
  const o = { meth() {}, ["comp" + 1]: () => {}, get g() { return 1; } };
  eq([named.name, o.meth.name, o.comp1.name], ["named", "meth", "comp1"]);
  eq(Object.getOwnPropertyDescriptor(o, "g").get.name, "get g");
  eq(function () {}.name, "");
  let assigned;
  assigned = function () {};
  eq(assigned.name, "assigned");
  class K {
    static m() {}
  }
  eq([K.name, K.m.name], ["K", "m"]);
});

test("this binding", () => {
  eq(
    (function () {
      return this === globalThis;
    })(),
    true,
  );
  eq(
    (function () {
      "use strict";
      return this;
    })(),
    undefined,
  );
  const obj = {
    m() {
      return () => this;
    },
    n() {
      return this;
    },
  };
  eq(obj.m()() === obj, true);
  const n = obj.n;
  eq(n(), globalThis);
  eq(obj["n"](), obj);
  eq((0, obj.n)(), globalThis);
});

test("call, apply, bind", () => {
  function f(a, b) {
    return [this.x, a, b];
  }
  eq(f.call({ x: 1 }, 2, 3), [1, 2, 3]);
  eq(f.apply({ x: 4 }, [5, 6]), [4, 5, 6]);
  eq(f.apply({ x: 4 }, { length: 2, 0: "a", 1: "b" }), [4, "a", "b"]);
  const g = f.bind({ x: 7 }, 8);
  eq(g(9), [7, 8, 9]);
  eq(g.name, "bound f");
  eq(g.length, 1);
  function P(a) {
    this.a = a;
  }
  const BP = P.bind(null, 3);
  const p = new BP();
  eq(p.a, 3);
  ok(p instanceof P);
  eq(Function.prototype.call.call(f, { x: 0 }, 1, 2), [0, 1, 2]);
  eq(Math.max.apply(null, [1, 5, 2]), 5);
});

test("recursion", () => {
  function fib(n) {
    return n < 2 ? n : fib(n - 1) + fib(n - 2);
  }
  eq(fib(20), 6765);
  const fact = function f(n) {
    return n <= 1 ? 1 : n * f(n - 1);
  };
  eq(fact(10), 3628800);
});

test("deep recursion throws RangeError", () => {
  function down(n) {
    return down(n + 1) + 1;
  }
  throws(RangeError, () => down(0));
});

test("Function constructor and eval", () => {
  eq(new Function("a", "b", "return a + b")(2, 3), 5);
  eq(Function("return 7")(), 7);
  eq(eval("1 + 1"), 2);
  eq(eval("var evalVar = 3; evalVar * 2"), 6);
  // direct eval: the `var` belongs to this arrow function, not the global
  eq(evalVar, 3);
  eq("evalVar" in globalThis, false);
  eq((0, eval)("var evalVar2 = 4; evalVar2"), 4);
  eq(globalThis.evalVar2, 4);
  delete globalThis.evalVar2;
  eq(eval(42), 42);
  throws(SyntaxError, () => eval("{"));
});

test("immediately invoked and nested functions", () => {
  const r = (function outer(a) {
    function inner(b) {
      return a + b;
    }
    return inner(2);
  })(1);
  eq(r, 3);
  eq((() => ({ obj: true }))(), { obj: true });
});

test("closures over loop variables in callbacks", () => {
  const out = [];
  [1, 2, 3].forEach((x, i) => {
    out.push(() => x * 10 + i);
  });
  eq(out.map((f) => f()), [10, 21, 32]);
});

test("new.target", () => {
  function F() {
    return new.target === F;
  }
  ok(new F() instanceof F);
  eq(F(), false);
});

test("arrow parameters with templates and regexps in their defaults", () => {
  const nested = (e, t = { m: `a ${e} b ${`n ${e} )`} )` }) => t.m;
  eq(nested(2), "a 2 b n 2 ) )");
  const slash = (a = `${(() => ({ b: 1 }))().b}`, r = /\)`/g) => a + r.source;
  eq(slash(), "1\\)`");
  eq((`)=>${1}`, (4) / 2 + 1), 3);
});

test("lazily compiled functions keep closures, TDZ, names, toString, and strictness", () => {
  function outer(a, b = 2) {
    let x = a + b;
    function inner(c) {
      const padding = "this keeps the function span over 40 chars";
      return x + c + (padding.length > 0 ? 1 : 0);
    }
    const named = function selfRef(n) {
      const padding = "this keeps the function span over 40 chars";
      return n <= 0 ? (padding.length > 0 ? 0 : 1) : n + selfRef(n - 1);
    };
    const anon = function (k) {
      const padding = "this keeps the function span over 40 chars";
      return k * 2 + (padding.length > 0 ? 0 : 1);
    };
    x += 10;
    return [inner(3), inner.name, inner.length, named(4), named.name, anon(5), anon.name];
  }
  eq(outer(1), [17, "inner", 1, 10, "selfRef", 10, "anon"]);

  // outer TDZ check still fires inside lazily compiled function
  function tdzOuter() {
    function readLater() {
      const padding = "this keeps the function span over 40 chars";
      return later + (padding.length > 0 ? 0 : 1);
    }
    throws(ReferenceError, () => readLater());
    const later = 7;
    eq(readLater(), 7);
  }
  tdzOuter();

  // strict mode inheritance from enclosing function
  function strictOuter() {
    "use strict";
    function checkStrict() {
      const padding = "this keeps the function span over 40 chars";
      return this === undefined && padding.length > 0;
    }
    return checkStrict();
  }
  eq(strictOuter(), true);
});

test("paren_is_arrow handles nested IIFEs and all arrow parameter starts", () => {
  const iife = (function () {
    return (function () {
      return (function () {
        return 42;
      })();
    })();
  })();
  eq(iife, 42);
  const f0 = () => 1;
  const f1 = (a) => a + 1;
  const f2 = (a, b = 2) => a + b;
  const f3 = ([a, b]) => a + b;
  const f4 = ({ a, b = 3 }) => a + b;
  const f5 = (...xs) => xs.length;
  const f6 = (a = /\)/) => a.source;
  const f7 = (yield) => yield + 1;
  eq([f0(), f1(1), f2(1), f3([1, 2]), f4({ a: 1 }), f5(1, 2, 3), f6(), f7(4)], [1, 2, 3, 3, 4, 3, "\\)", 5]);
});
