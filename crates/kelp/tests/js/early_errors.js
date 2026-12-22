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
