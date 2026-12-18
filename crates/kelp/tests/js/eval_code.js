// Direct and indirect `eval`. Direct eval (`eval(...)` where `eval` is
// %eval%) runs in the caller's scope: it sees its bindings, `this`,
// `new.target`, `super` and private names. In sloppy code its `var`s and
// functions go to the caller's variable environment; strict eval code
// gets one of its own. Indirect eval runs in the global scope.

test("direct eval sees the caller's bindings", () => {
  function f(a) {
    var b = 2;
    let c = 3;
    const d = 4;
    return eval("a + b + c + d");
  }
  eq(f(1), 10);
  function g() {
    var x = 1;
    eval("x = 5");
    return x;
  }
  eq(g(), 5);
  function h() {
    const k = 1;
    eval("k = 2");
  }
  throws(TypeError, h);
  // a closure made in eval code keeps the caller's environment
  function mk() {
    var n = 0;
    return eval("() => ++n");
  }
  const inc = mk();
  inc();
  eq(inc(), 2);
});

test("sloppy eval declares vars in the caller's function", () => {
  function f() {
    eval("var x = 5");
    return x;
  }
  eq(f(), 5);
  eq("x" in globalThis, false);
  function g() {
    var r = eval("var y = 1; y + 1");
    return [r, typeof y, delete y, typeof y];
  }
  eq(g(), [2, "number", true, "undefined"]);
  function h() {
    eval("function inner() { return 42; }");
    return inner();
  }
  eq(h(), 42);
  // an existing var is reused
  function i() {
    var v = 1;
    eval("var v = 2");
    return v;
  }
  eq(i(), 2);
  // closures see vars added later
  function j() {
    const get = () => typeof late;
    eval("var late = 1");
    return get();
  }
  eq(j(), "number");
  // an inner function's var shadows the outer one
  function k() {
    var x = 1;
    function inner() {
      eval("var x = 2");
      return x;
    }
    return [inner(), x];
  }
  eq(k(), [2, 1]);
});

test("strict eval code keeps its declarations", () => {
  function f() {
    "use strict";
    eval("var z = 1; function zf() {}");
    return [typeof z, typeof zf];
  }
  eq(f(), ["undefined", "undefined"]);
  function g() {
    eval("'use strict'; var w = 1");
    return typeof w;
  }
  eq(g(), "undefined");
  function h() {
    return eval("let l = 3; l * 2");
  }
  eq(h(), 6);
});

test("var conflicts with lexical bindings are SyntaxErrors", () => {
  function f() {
    let q = 1;
    eval("var q = 2");
  }
  throws(SyntaxError, f);
  function g() {
    {
      let b = 1;
      eval("var b");
    }
  }
  throws(SyntaxError, g);
  // a catch parameter is fine (B.3.4)
  function h() {
    try {
      throw 1;
    } catch (e) {
      eval("var e = 2");
      return e;
    }
  }
  eq(h(), 2);
  // `var arguments` in a parameter expression
  function p(a = eval("var arguments")) {}
  throws(SyntaxError, p);
});

test("this, new.target, super and private names come from the caller", () => {
  var o = {
    m() {
      return eval("this") === o;
    },
  };
  eq(o.m(), true);
  function nt() {
    return eval("new.target");
  }
  eq(nt(), undefined);
  eq(new nt() !== undefined, true);
  class A {
    constructor() {
      this.v = 1;
    }
    get g() {
      return "A";
    }
  }
  class B extends A {
    #p = 7;
    constructor() {
      eval("super()");
      this.w = 2;
    }
    s() {
      return eval("super.g");
    }
    p() {
      return eval("this.#p");
    }
  }
  const b = new B();
  eq([b.v, b.w, b.s(), b.p()], [1, 2, "A", 7]);
  function args() {
    return eval("arguments.length");
  }
  eq(args(1, 2, 3), 3);
  const arrow = () => eval("this");
  eq(arrow.call(5), globalThis);
  throws(SyntaxError, () => eval("new.target"));
  throws(SyntaxError, () => eval("super.x"));
});

test("eval inside with and nested eval", () => {
  function f() {
    with ({ k: 1 }) {
      return eval("k");
    }
  }
  eq(f(), 1);
  function g() {
    var o = { x: 1 };
    with (o) {
      eval("var x = 2");
    }
    return [o.x, x];
  }
  eq(g(), [2, undefined]);
  function h() {
    eval("eval('var deep = 3')");
    return deep;
  }
  eq(h(), 3);
  eq(eval("eval('1 + 1')"), 2);
});

test("block functions in eval code (B.3.3)", () => {
  function f() {
    eval("{ function bf() { return 'b'; } }");
    return bf();
  }
  eq(f(), "b");
  function g() {
    let bg = 1;
    eval("{ function bg() {} }");
    return bg;
  }
  eq(g(), 1);
});

test("what counts as direct eval", () => {
  var probe = "global";
  globalThis.probe = "global";
  function f() {
    var probe = "local";
    return [eval("probe"), (eval)("probe"), (0, eval)("probe"), eval?.("probe")];
  }
  eq(f(), ["local", "local", "global", "global"]);
  delete globalThis.probe;
  // a local `eval` holding %eval% still makes a direct eval
  function g() {
    var eval = globalThis.eval;
    var loc = 1;
    return eval("loc");
  }
  eq(g(), 1);
  // another function called `eval` is just called
  function h() {
    var eval = (s) => "not " + s;
    return eval("x");
  }
  eq(h(), "not x");
  // spread arguments
  function sp() {
    var a = 4;
    return eval(...["a * 2"]);
  }
  eq(sp(), 8);
  eq(eval(42), 42);
  eq(eval(), undefined);
});

test("global eval code", () => {
  const ev = eval;
  ev("var gv1 = 9; function gf1() { return 1; }");
  eq(gv1, 9);
  eq(gf1(), 1);
  // eval code's vars and functions can be deleted
  eq(Object.getOwnPropertyDescriptor(globalThis, "gv1").configurable, true);
  eq(delete globalThis.gv1, true);
  eq(delete globalThis.gf1, true);
  // its let/const stay in the eval code
  eq(ev("let el = 1; el + 1"), 2);
  eq(typeof globalThis.el, "undefined");
  // strict eval code doesn't leak
  ev("'use strict'; var sv = 1");
  eq("sv" in globalThis, false);
  // a global let blocks a var of the same name
  throws(SyntaxError, () => ev("var evalLex"));
  throws(TypeError, () => ev("function NaN() {}"));
});
let evalLex = 1;
