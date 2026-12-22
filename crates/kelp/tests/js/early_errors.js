// Early errors and HTML-like comments.
const bad = (src) => throws(SyntaxError, () => (0, eval)(src));

test("rejected", () => {
  bad("switch (0) { default: ; default: ; }");
  bad("label: class C {}");
  bad("var async; for (async of [1]) ;");
  bad("'use strict'; var x; delete ((x));");
  bad("function* g() { (x = yield) => {}; }");
  bad("async () => { (a = await/r/g) => {}; };");
  bad("for ([...x,] of [[]]) ;");
  bad("class C { static { return; } }");
  bad("function arguments() { 'use strict'; }");
  bad("(function eval() { 'use strict'; })");
});

test("accepted", () => {
  eq((0, eval)("[...[1],].length"), 1);
  eq((0, eval)("var s = []; for (var k = (s.push(0), 1) in { a: 1 }) s.push(k); s"), [0, "a"]);
  (0, eval)("class C { static { (function await() {}); } }");
  (0, eval)("class C { get\n*a() {} }");
});

test("HTML-like comments", () => {
  eq((0, eval)("/* */ --> x\n1 <!-- y\n"), 1);
});

test("Annex B: a call as assignment target throws when it runs", () => {
  let n = 0;
  function f() {
    n++;
  }
  function g() {
    n = -100;
  }
  throws(ReferenceError, () => eval("f() = g()"));
  throws(ReferenceError, () => eval("f() += g()"));
  throws(ReferenceError, () => eval("++f()"));
  throws(ReferenceError, () => eval("f()--"));
  throws(ReferenceError, () => eval("for (f() in { a: 1 }) ;"));
  throws(ReferenceError, () => eval("for (f() of [1]) ;"));
  eq(n, 6);
  bad("'use strict'; f() = 1");
  bad("f() &&= 1");
  bad("[f()] = [1]");
});
