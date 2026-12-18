// Annex B.3: function declarations in blocks, `if` bodies and labels
// (sloppy mode): a block-scoped binding plus a `var` of the enclosing
// function that is assigned when the declaration is evaluated.

test("var binding exists (undefined) before the block runs", () => {
  (function () {
    eq(typeof f, "undefined");
    eq(f, undefined);
    {
      function f() {
        return 1;
      }
    }
    eq(f(), 1);
  })();
});

test("not assigned before the declaration is evaluated", () => {
  (function () {
    {
      eq(typeof f, "function"); // block binding, hoisted within the block
      var outerBefore = (() => typeof f)();
      function f() {}
    }
    eq(typeof f, "function");
  })();
  (function () {
    if (false) {
      function g() {}
    }
    eq(g, undefined); // var created, never assigned
  })();
});

test("block binding is separate from the var", () => {
  var inner, after;
  (function () {
    {
      function f() {
        inner = f;
        f = 123;
        return "decl";
      }
    }
    var fromVar = f;
    fromVar();
    after = f;
    eq(inner(), "decl");
    eq(after(), "decl");
  })();
});

test("if bodies and else bodies", () => {
  (function () {
    if (true) function a() { return "a"; }
    else function b() { return "b"; }
    eq(a(), "a");
    eq(b, undefined);
  })();
  (function () {
    if (false) function a() {}
    else function b() { return "b"; }
    eq(a, undefined);
    eq(b(), "b");
  })();
});

test("labelled functions", () => {
  (function () {
    l: function f() { return 7; }
    eq(f(), 7);
    {
      m: function g() { return 8; }
    }
    eq(g(), 8);
  })();
});

test("switch cases", () => {
  (function () {
    switch (1) {
      case 1:
        function f() { return "sw"; }
    }
    eq(f(), "sw");
  })();
});

test("skipped when a lexical declaration is in the way", () => {
  (function () {
    let f = 123;
    {
      function f() {}
    }
    eq(f, 123);
  })();
  (function () {
    {
      let f = 1;
      {
        function f() {}
      }
      eq(f, 1);
    }
    throws(ReferenceError, () => f);
  })();
  (function () {
    for (let f; ; ) {
      {
        function f() {}
      }
      break;
    }
    throws(ReferenceError, () => f);
  })();
  (function () {
    for (let f of [1]) {
      {
        function f() {}
      }
    }
    throws(ReferenceError, () => f);
  })();
  (function () {
    switch (0) {
      default:
        let f;
        {
          function f() {}
        }
    }
    throws(ReferenceError, () => f);
  })();
  (function () {
    try {
      throw [];
    } catch ([f]) {
      {
        function f() {}
      }
    }
    throws(ReferenceError, () => f);
  })();
  (function () {
    class f {}
    {
      function f() {}
    }
    eq(typeof f, "function");
    eq(String(f).startsWith("class"), true);
  })();
});

test("an outer block function also blocks the inner one", () => {
  (function () {
    {
      function f() { return "outer"; }
      {
        function f() { return "inner"; }
      }
      eq(f(), "outer");
    }
    eq(f(), "outer");
  })();
});

test("skipped for parameters, applied for a simple catch parameter", () => {
  (function (f) {
    eq(f, 1);
    {
      function f() {}
    }
    eq(f, 1);
  })(1);
  (function (f = 123) {
    {
      function f() {}
    }
    eq(f, 123);
  })();
  (function () {
    eq(f, undefined);
    try {
      throw null;
    } catch (f) {
      {
        function f() { return 123; }
      }
    }
    eq(typeof f, "function");
    eq(f(), 123);
  })();
});

test("arguments is left alone", () => {
  (function () {
    {
      function arguments() {}
    }
    eq(Object.prototype.toString.call(arguments), "[object Arguments]");
  })();
});

test("existing var and function bindings are updated", () => {
  (function () {
    var f = 123;
    eq(f, 123);
    {
      function f() {}
    }
    eq(typeof f, "function");
  })();
  (function () {
    function f() { return "top"; }
    eq(f(), "top");
    {
      function f() { return "block"; }
    }
    eq(f(), "block");
  })();
});

test("generators and async functions in blocks stay block scoped", () => {
  (function () {
    {
      function* g() {}
      async function a() {}
    }
    eq(typeof g, "undefined");
    eq(typeof a, "undefined");
  })();
});

test("captured by a closure", () => {
  var get;
  (function () {
    get = () => f;
    {
      function f() { return 5; }
    }
  })();
  eq(get()(), 5);
});

test("strict mode keeps block scope only", () => {
  (function () {
    "use strict";
    {
      function f() {}
    }
    eq(typeof f, "undefined");
  })();
});

let annexbLex = 5;
test("global code", () => {
  const ev = eval;
  ev("var before = typeof gf; { function gf() { return 1; } }");
  eq(ev("before"), "undefined");
  eq(ev("gf()"), 1);
  eq(ev("Object.getOwnPropertyDescriptor(this, 'gf') !== undefined"), true);
  // a top-level let of the same name stops the hoisting (eval code's
  // `let` is its own, not a global binding)
  eq(ev("let gl = 1; { function gl() {} } gl"), 1);
  eq(ev("typeof gl"), "undefined");
  // a global lexical binding made by a script stops it too
  ev("{ function annexbLex() {} }");
  eq(annexbLex, 5);
  eq(ev("Object.prototype.hasOwnProperty.call(this, 'annexbLex')"), false);
});

test("global code in an if", () => {
  const ev = eval;
  ev("if (true) function gi() { return 3; }");
  eq(ev("gi()"), 3);
});
