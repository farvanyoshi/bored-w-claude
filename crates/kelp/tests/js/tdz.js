// Temporal dead zone: let, const and class bindings throw a ReferenceError
// until their declaration has run.

function refErr(fn, what) {
  try {
    fn();
  } catch (e) {
    if (!(e instanceof ReferenceError)) throw new Error(`${what}: wrong error ${e}`);
    ok(/Cannot access 'x' before initialization/.test(e.message), `${what}: message ${e.message}`);
    return;
  }
  throw new Error(`${what}: did not throw`);
}

test("read before let", () => {
  refErr(() => {
    x;
    let x = 1;
  }, "let");
  refErr(() => {
    x;
    const x = 1;
  }, "const");
  refErr(() => {
    x;
    class x {}
  }, "class");
});

test("write before let", () => {
  refErr(() => {
    x = 1;
    let x;
  }, "assign");
  refErr(() => {
    x += 1;
    let x = 0;
  }, "compound assign");
  refErr(() => {
    x++;
    let x = 0;
  }, "update");
  refErr(() => {
    [x] = [1];
    let x;
  }, "destructuring assign");
  refErr(() => {
    x = 1;
    const x = 0;
  }, "const write");
});

test("typeof in the dead zone", () => {
  refErr(() => {
    typeof x;
    let x;
  }, "typeof let");
  refErr(() => {
    typeof x;
    class x {}
  }, "typeof class");
  eq(typeof undeclaredThing, "undefined");
});

test("let x = x", () => {
  refErr(() => {
    let x = x;
  }, "let x = x");
  refErr(() => {
    const x = x + 1;
  }, "const");
  refErr(() => {
    let [a = x, x] = [];
  }, "destructuring default");
  refErr(() => {
    let { x = x } = {};
  }, "self default");
  // later binding of the same pattern sees the earlier one
  eq(
    (() => {
      let [a, b = a] = [5];
      return b;
    })(),
    5,
  );
});

test("closures run before the declaration", () => {
  refErr(() => {
    const f = () => x;
    f();
    let x = 1;
  }, "arrow");
  refErr(() => {
    function f() {
      return x;
    }
    f();
    let x = 1;
  }, "hoisted function");
  refErr(() => {
    function f() {
      x = 2;
    }
    f();
    let x = 1;
  }, "hoisted function write");
  // after the declaration it works
  eq(
    (() => {
      function f() {
        return x;
      }
      let x = 7;
      return f();
    })(),
    7,
  );
  eq(
    (() => {
      const f = () => x;
      let x = 8;
      return f();
    })(),
    8,
  );
});

test("hoisted function using a later let, called after it", () => {
  function outer() {
    function get() {
      return v * 2;
    }
    let v = 21;
    return get();
  }
  eq(outer(), 42);
  eq(
    (() => {
      let r = [];
      {
        function g() {
          return k;
        }
        let k = 3;
        r.push(g());
      }
      return r;
    })(),
    [3],
  );
});

test("class name and heritage", () => {
  refErr(() => {
    class x extends x {}
  }, "extends itself");
  refErr(() => {
    class x {
      static [x] = 1;
    }
  }, "computed key");
  // the inner binding is initialised before static fields run
  eq(
    (() => {
      class x {
        static y = x.name;
      }
      return x.y;
    })(),
    "x",
  );
  refErr(() => {
    const k = class x extends x {};
  }, "class expression");
  eq(
    (() => {
      class x {
        static make() {
          return new x();
        }
      }
      return x.make() instanceof x;
    })(),
    true,
  );
  // outer binding is in the TDZ while the class body runs, inner is not
  refErr(() => {
    let C = class {
      static y = x;
    };
    let x = 1;
  }, "outer let from static initializer");
});

test("class declaration is in the TDZ before it runs", () => {
  refErr(() => {
    new x();
    class x {}
  }, "new");
  refErr(() => {
    function make() {
      return new x();
    }
    make();
    class x {}
  }, "via function");
});

test("switch lexical scope", () => {
  function sw(v) {
    switch (v) {
      case 0:
        let x = 1;
        return x;
      case 1:
        return typeof x;
      case 2:
        x = 5;
        return x;
      case 3:
        let y = 2;
      // falls through
      case 4:
        return y;
    }
  }
  eq(sw(0), 1);
  eq(sw(3), 2);
  throws(ReferenceError, () => sw(1));
  throws(ReferenceError, () => sw(2));
  throws(ReferenceError, () => sw(4));
  eq(
    (() => {
      switch (1) {
        case 0:
          let z = 1;
        case 1:
          try {
            z;
          } catch (e) {
            return e instanceof ReferenceError;
          }
      }
    })(),
    true,
  );
});

test("block scopes re-enter the dead zone", () => {
  let out = [];
  for (let i = 0; i < 3; i++) {
    try {
      out.push(typeof q);
    } catch (e) {
      out.push("tdz");
    }
    let q = i;
    out.push(q);
  }
  eq(out, ["tdz", 0, "tdz", 1, "tdz", 2]);
  out = [];
  function f() {
    for (const n of [1, 2]) {
      try {
        out.push(w);
      } catch (e) {
        out.push("tdz");
      }
      const w = n;
    }
  }
  f();
  eq(out, ["tdz", "tdz"]);
});

test("for loop heads", () => {
  refErr(() => {
    for (let x = x; ; ) break;
  }, "for init");
  refErr(() => {
    for (let x of [x]) break;
  }, "for-of rhs");
  refErr(() => {
    for (let x in { [x]: 1 }) break;
  }, "for-in rhs");
  refErr(() => {
    for (const x of (() => x)()) break;
  }, "for-of closure rhs");
});

test("fresh let per iteration", () => {
  const fs = [];
  for (let i = 0; i < 3; i++) fs.push(() => i);
  eq(
    fs.map((f) => f()),
    [0, 1, 2],
  );
  const gs = [];
  for (const k of ["a", "b"]) gs.push(() => k);
  eq(
    gs.map((f) => f()),
    ["a", "b"],
  );
  const hs = [];
  for (let i = 0, j = 10; i < 2; i++, j--) hs.push(() => i + j);
  eq(
    hs.map((f) => f()),
    [10, 10],
  );
  let n = 0;
  const ws = [];
  while (n < 3) {
    let m = n * 2;
    ws.push(() => m);
    n++;
  }
  eq(
    ws.map((f) => f()),
    [0, 2, 4],
  );
});

test("loop closure that sees the variable later", () => {
  const fs = [];
  for (let i = 0; i < 2; i++) {
    fs.push(() => v);
    let v = i * 10;
  }
  eq(
    fs.map((f) => f()),
    [0, 10],
  );
});

test("catch and finally scopes", () => {
  refErr(() => {
    try {
      throw 1;
    } catch {
      x;
      let x;
    }
  }, "catch body");
  refErr(() => {
    try {
    } finally {
      x;
      let x;
    }
  }, "finally body");
  // a finally block runs inline more than once; each run starts in the dead zone
  const r = [];
  function g(flag) {
    try {
      if (flag) return "ret";
    } finally {
      try {
        r.push(typeof y);
      } catch (e) {
        r.push("tdz");
      }
      let y = 1;
    }
  }
  g(true);
  g(false);
  eq(r, ["tdz", "tdz"]);
});

test("generators and async functions", async () => {
  function* gen() {
    yield 1;
    try {
      x;
    } catch (e) {
      yield e instanceof ReferenceError;
    }
    let x = 1;
    yield x;
  }
  eq([...gen()], [1, true, 1]);
  async function af() {
    await 0;
    try {
      x;
    } catch (e) {
      await 0;
      return e instanceof ReferenceError;
    }
    let x;
  }
  eq(await af(), true);
});

test("parameters and function-level lets", () => {
  refErr(() => {
    var f = function () {
      return x;
    };
    f();
    let x;
  }, "var function");
  eq(
    ((a, b = a) => {
      let c = b;
      return c;
    })(4),
    4,
  );
});

test("the error is a ReferenceError naming the binding", () => {
  try {
    (() => {
      foo;
      let foo;
    })();
  } catch (e) {
    eq(e.name, "ReferenceError");
    eq(e.message, "Cannot access 'foo' before initialization");
    return;
  }
  throw new Error("no throw");
});

test("the dead zone value does not leak", () => {
  const seen = [];
  try {
    (() => {
      seen.push(x);
      let x;
    })();
  } catch (e) {}
  eq(seen, []);
  eq(
    (() => {
      let x;
      return x;
    })(),
    undefined,
  );
  eq(
    (() => {
      let x;
      x = undefined;
      return [x, typeof x];
    })(),
    [undefined, "undefined"],
  );
});

test("global lexical bindings", () => {
  throws(ReferenceError, () => (0, eval)("g1; let g1 = 1;"));
  throws(ReferenceError, () => (0, eval)("typeof g2; let g2;"));
  eq(typeof globalThis.g1, "undefined");
});

test("labels, nested functions and class bodies", () => {
  // a method sees its own class binding
  eq(
    (() => {
      class A {
        static n = 1;
        get() {
          return A.n;
        }
      }
      return new A().get();
    })(),
    1,
  );
  // computed key reading a later let
  refErr(() => {
    class K {
      [x]() {}
    }
    let x = "m";
  }, "computed key");
  // a closure made in a loop head
  const fs = [];
  for (let i = 0, g = () => i; i < 2; i++) fs.push(g);
  eq(fs[0](), 0);
  // nested function declared in a block, called later
  eq(
    (() => {
      let out;
      {
        function h() {
          return y;
        }
        let y = 9;
        out = h();
      }
      return out;
    })(),
    9,
  );
  refErr(() => {
    {
      function h() {
        return x;
      }
      h();
      let x = 9;
    }
  }, "block function early call");
});

test("destructuring declarations", () => {
  refErr(() => {
    let { a = x, b: x } = { b: 1 };
  }, "object default");
  eq(
    (() => {
      let { a, b = a } = { a: 3 };
      return b;
    })(),
    3,
  );
  refErr(() => {
    const [a = x, x] = [];
  }, "array default");
});

test("typeof of an initialised binding", () => {
  eq(
    (() => {
      let a = 1;
      const b = "s";
      class C {}
      return [typeof a, typeof b, typeof C];
    })(),
    ["number", "string", "function"],
  );
});

test("export-style hoisting: function reads a let defined after it", () => {
  const log = [];
  function reader() {
    return log.length + count;
  }
  let count = 10;
  eq(reader(), 10);
  count = 20;
  eq(reader(), 20);
});

test("parameters are in the dead zone until bound", () => {
  refErr(() => ((a = x, x) => a)(), "later parameter");
  refErr(() => ((x = x) => x)(), "itself");
  refErr(() => ((a = () => x, b = a(), x = 1) => b)(), "closure in a default");
  refErr(() => ((w = 1, { y = w, z = x } = {}, x) => 0)(), "pattern default");
  refErr(
    () =>
      function (a = x, x) {
        return 1;
      }(),
    "function expression",
  );
  refErr(() => {
    function f(a = x, x) {}
    f();
  }, "function declaration");
  refErr(() => {
    const o = { m(a = x, x) {} };
    o.m();
  }, "method");
  refErr(() => {
    class C {
      m(a = x, x) {}
    }
    new C().m();
  }, "class method");
  refErr(() => {
    function* g(a = x, x) {}
    g();
  }, "generator");
  refErr(() => ((a = x, ...x) => 0)(), "rest");
  // earlier parameters and arguments are fine
  eq(((a, b = a) => [a, b])(1), [1, 1]);
  eq(((a = 1, b = a + 1, c = b + 1) => [a, b, c])(), [1, 2, 3]);
  eq(((a, b = () => a) => b())(5), 5);
  eq(((a = 1, b) => [a, b])(undefined, 2), [1, 2]);
  eq(((a = 1, b, c = b) => [a, b, c])(undefined, 2), [1, 2, 2]);
  eq(((a, { b, c = b }, [d = c]) => [a, b, c, d])(0, { b: 1 }, []), [0, 1, 1, 1]);
  eq(
    (function (a = 1, b) {
      return arguments.length + b;
    })(undefined, 2),
    4,
  );
  eq(
    (function (a = 1, b) {
      return h();
      function h() {
        return a + b;
      }
    })(undefined, 2),
    3,
  );
  // a captured later parameter
  eq(((a = 0, b) => () => a + b)(1, 2)(), 3);
});

test("super property access before super() hits the uninitialised this", () => {
  class Base {}
  let seen = [];
  class D1 extends Base {
    constructor() {
      try {
        super.x;
      } catch (e) {
        seen.push(e instanceof ReferenceError);
      }
      try {
        super["y"] = 1;
      } catch (e) {
        seen.push(e instanceof ReferenceError);
      }
      super();
    }
  }
  new D1();
  eq(seen, [true, true]);
  let called = false;
  class B2 {
    constructor() {
      called = true;
    }
  }
  class D2 extends B2 {
    constructor() {
      super[super()] = 0;
    }
  }
  throws(ReferenceError, () => new D2());
  eq(called, false);
});

// Parameter expressions see the outer scope, not the body's declarations.
var x = "outer";
test("parameter defaults do not see body lexical declarations", () => {
  eq(
    (function (a = x) {
      let x = 1;
      return a;
    })(),
    "outer",
  );
  eq(
    (function (a = () => x) {
      let x = 1;
      return a();
    })(),
    "outer",
  );
  eq(
    (function (a = x) {
      var x = 1;
      return a;
    })(),
    "outer",
  );
  eq(
    (function (a = () => x) {
      var x = 1;
      return a();
    })(),
    "outer",
  );
  eq(
    (function (a = x) {
      function x() {}
      return a;
    })(),
    "outer",
  );
  eq(
    (function (a = () => x) {
      class x {}
      return a();
    })(),
    "outer",
  );
  // the body still sees its own
  eq(
    (function (a = 0) {
      let x = 1;
      var y = 2;
      return [x, y];
    })(),
    [1, 2],
  );
  eq(((a = () => x) => ((x) => a())(1))(), "outer");
  // parameters and the function's own name are visible in defaults
  eq(
    (function me(a = me) {
      return a;
    })().name,
    "me",
  );
  eq(((a, b = a) => b)(3), 3);
  eq(((a, b = () => a) => b())(4), 4);
  eq(
    (function (a, b = arguments.length) {
      return b;
    })(1),
    1,
  );
  // arrow and methods
  eq(
    ((a = x) => {
      let x = 1;
      return a;
    })(),
    "outer",
  );
  eq(
    {
      m(a = x) {
        let x = 1;
        return a;
      },
    }.m(),
    "outer",
  );
  // a body declaration of the same name as a parameter still shares it
  eq(
    (function (p = 1) {
      var p;
      return p;
    })(),
    1,
  );
});

test("a switch without lexical declarations works as before", () => {
  eq(
    (() => {
      let r = [];
      for (const v of [0, 1, 2]) {
        switch (v) {
          case 0:
            r.push("a");
            break;
          default:
            r.push("d");
        }
      }
      return r;
    })(),
    ["a", "d", "d"],
  );
});
