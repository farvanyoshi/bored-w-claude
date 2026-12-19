// Statement completion values: what `eval` (direct and indirect) returns.
// A statement list's value is the last non-empty one; `if`, loops,
// `switch`, `try` and `with` give `undefined` when their body leaves
// nothing (UpdateEmpty(C, undefined)); `break`/`continue` carry the value
// reached so far.

var geval = eval;

test("expression statements and empty statements", () => {
  eq(eval("1;"), 1);
  eq(eval("1; var x = 2;"), 1);
  eq(eval("1; ;"), 1);
  eq(eval("1; function f() {}"), 1);
  eq(eval("1; let y = 3;"), 1);
  eq(eval("1; class C {}"), 1);
  eq(eval(""), undefined);
  eq(eval("var z;"), undefined);
  eq(eval("'use strict'; 4"), 4);
});

test("blocks and labels keep the earlier value", () => {
  eq(eval("1; {}"), 1);
  eq(eval("1; { 2; }"), 2);
  eq(eval("1; L: { break L; }"), 1);
  eq(eval("1; L: { 2; break L; }"), 2);
  eq(eval("1; L: { 2; { 3; break L; } 4; }"), 3);
});

test("if", () => {
  eq(eval("1; if (true) {}"), undefined);
  eq(eval("1; if (false) 2;"), undefined);
  eq(eval("1; if (false) 2; else {}"), undefined);
  eq(eval("1; if (true) 2;"), 2);
  eq(eval("1; if (false) 2; else 3;"), 3);
  eq(eval("1; L: if (true) { 2; break L; }"), 2);
  eq(eval("1; L: if (true) { break L; }"), undefined);
});

test("loops", () => {
  eq(eval("1; while (false);"), undefined);
  eq(eval("1; do {} while (false)"), undefined);
  eq(eval("1; do { 2; } while (false)"), 2);
  eq(eval("1; for (var i = 0; i < 3; i++) i * 10;"), 20);
  eq(eval("1; for (var i = 0; i < 3; i++) { if (i == 2) break; i; }"), undefined);
  eq(eval("1; for (var i = 0; i < 3; i++) { i; if (i == 1) break; }"), undefined);
  eq(eval("1; for (var i = 0; i < 3; i++) { 5; break; }"), 5);
  eq(eval("1; for (var i = 0; i < 3; i++) { if (i) continue; 7; }"), undefined);
  eq(eval("1; for (var i = 0; i < 3; i++) { 6; continue; }"), 6);
  eq(eval("1; for (var k in { a: 1, b: 2 }) k;"), "b");
  eq(eval("1; for (var k in null) k;"), undefined);
  eq(eval("1; for (var k in {}) k;"), undefined);
  eq(eval("1; for (var v of [3, 4]) v;"), 4);
  eq(eval("1; for (var v of [3, 4]) { v; break; }"), 3);
  eq(eval("1; for (let v of []) v;"), undefined);
  eq(eval("1; outer: for (;;) { 2; for (;;) { break outer; } }"), undefined);
  eq(eval("1; outer: for (;;) { for (;;) { 3; break outer; } }"), 3);
  eq(eval("1; outer: for (var j = 0; j < 2; j++) { j; for (;;) continue outer; }"), undefined);
});

test("switch", () => {
  eq(eval("1; switch (0) {}"), undefined);
  eq(eval("1; switch (0) { case 1: 2; }"), undefined);
  eq(eval("1; switch (0) { case 0: }"), undefined);
  eq(eval("1; switch (0) { case 0: 2; case 1: 3; }"), 3);
  eq(eval("1; switch (0) { case 0: 2; break; case 1: 3; }"), 2);
  eq(eval("1; switch (0) { case 0: break; default: 3; }"), undefined);
  eq(eval("1; switch (5) { case 0: 2; default: 4; }"), 4);
});

test("try, catch and finally", () => {
  eq(eval("1; try {} catch (e) {}"), undefined);
  eq(eval("1; try { 2; } catch (e) {}"), 2);
  eq(eval("1; try { 2; throw 0; } catch (e) {}"), undefined);
  eq(eval("1; try { throw 0; } catch (e) { 3; }"), 3);
  eq(eval("1; try { 2; } finally { 3; }"), 2);
  eq(eval("1; try {} finally { 3; }"), undefined);
  eq(eval("1; try { 2; throw 0; } catch (e) { 3; } finally { 4; }"), 3);
  eq(eval("1; L: try { 2; break L; } finally { 3; }"), 2);
  eq(eval("1; L: try { 2; } finally { 3; break L; }"), 3);
  eq(eval("1; L: try { 2; } finally { break L; }"), undefined);
  eq(eval("1; L: try { 2; throw 0; } finally { break L; }"), undefined);
  eq(eval("1; L: try { throw 0; } catch (e) { 5; break L; } finally { 6; }"), 5);
  eq(eval("1; do { 2; try { 3; continue; } finally { 4; } } while (false)"), 3);
});

test("with", () => {
  eq(eval("1; with ({}) {}"), undefined);
  eq(eval("1; with ({ a: 9 }) a;"), 9);
});

test("indirect eval", () => {
  eq(geval("1; if (false) 2;"), undefined);
  eq(geval("1; for (var q = 0; q < 2; q++) q;"), 1);
  eq(geval("1; try { 2; } finally { 3; }"), 2);
  eq(geval("1; switch (1) { case 1: 2; break; }"), 2);
  delete globalThis.q;
});

test("function code is unaffected", () => {
  function f() {
    for (var i = 0; i < 3; i++) i;
    try { 1; } finally { 2; }
    return i;
  }
  eq(f(), 3);
  eq(eval("(function () { 1; if (true) {} return 2; })()"), 2);
  eq(eval("1; (function () { if (true) {} })(); "), undefined);
  eq(eval("1; [0].forEach(function () { if (true) {} }); 5"), 5);
});
