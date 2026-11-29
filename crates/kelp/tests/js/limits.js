// Deeply nested input throws instead of overflowing the native stack
// (which would abort an embedding browser).

test("deeply nested source code", () => {
  for (const [open, close] of [["[", "]"], ["(", ")"], ["{a:", "}"], ["!", ""], ["2**", "2"], ["{", "}"]]) {
    const src = open.repeat(20000) + "0" + close.repeat(20000);
    throws(SyntaxError, () => eval(src), open);
  }
  throws(SyntaxError, () => Function("return " + "[".repeat(20000) + "]".repeat(20000)));
  // ordinary nesting still works
  eq(eval("[".repeat(100) + "1" + "]".repeat(100)).flat(Infinity), [1]);
});

test("deeply nested JSON.stringify", () => {
  const root = {};
  let cur = root;
  for (let i = 0; i < 20000; i++) {
    cur.a = {};
    cur = cur.a;
  }
  throws(RangeError, () => JSON.stringify(root));
  const arr = [];
  let c = arr;
  for (let i = 0; i < 20000; i++) {
    const n = [];
    c.push(n);
    c = n;
  }
  throws(RangeError, () => JSON.stringify(arr));
  eq(JSON.stringify({ a: { b: [1, { c: 2 }] } }), '{"a":{"b":[1,{"c":2}]}}');
});

test("deeply nested regular expressions", () => {
  throws(SyntaxError, () => new RegExp("(".repeat(50000) + ")".repeat(50000)));
  throws(SyntaxError, () => new RegExp("[".repeat(50000) + "a" + "]".repeat(50000), "v"));
  ok(new RegExp("(".repeat(50) + "a" + ")".repeat(50)).test("a"));
});

// Strings have a maximum length (2^28 code units, as String.prototype.repeat
// and padStart already enforced): going past it throws a catchable
// RangeError instead of failing inside the engine.
test("string length limit", () => {
  for (const grow of [(s) => s + s, (s) => `${s}${s}`, (s) => { s += s; return s; }]) {
    let s = "x";
    let err = null;
    try {
      for (;;) s = grow(s);
    } catch (e) {
      err = e;
    }
    ok(err instanceof RangeError, String(err));
    eq(err.message, "Invalid string length");
    eq(s.length, 2 ** 28);
  }
  // the + operator through ToPrimitive, and the builders that already had
  // the limit
  const big = "y".repeat(2 ** 26);
  const max = big + big + big + big;
  eq(max.length, 2 ** 28);
  throws(RangeError, () => max + { toString: () => "z" });
  throws(RangeError, () => ({ valueOf: () => "z" }) + max);
  throws(RangeError, () => "ab".repeat(2 ** 27 + 1));
  throws(RangeError, () => "a".padStart(2 ** 28 + 1));
});

// The other ways of building a string keep to the same limit and check it
// before they copy anything: past it they throw instead of asking for
// memory that isn't there (a failed allocation aborts the process). The
// inputs are ropes, so these tests copy nothing.
const half = "x".repeat(2 ** 26);
const big = half + half; // 2^27 code units

test("String.prototype.concat length limit", () => {
  eq(throws(RangeError, () => big.concat(big, "!")).message, "Invalid string length");
  eq("a".concat("b", 1, null), "ab1null");
});

test("Array.prototype.join and toString length limit", () => {
  throws(RangeError, () => [big, big, "!"].join(""));
  throws(RangeError, () => [big, big].toString());
  throws(RangeError, () => [big, [big]].join("-"));
  eq([1, [2, 3], null, "a"].join("-"), "1-2,3--a");
});

test("JSON.stringify length limit", () => {
  throws(RangeError, () => JSON.stringify(big + big));
  eq(JSON.stringify({ a: [1, "b"] }), '{"a":[1,"b"]}');
});

test("String.raw length limit", () => {
  throws(RangeError, () => String.raw({ raw: ["", "", "!"] }, big, big));
  eq(String.raw`a\n${1}`, "a\\n1");
});

test("join with a long separator", () => {
  throws(RangeError, () => new Array(1e6).join("x".repeat(1e4)));
});

test("deep recursion through natives", () => {
  let a = [];
  for (let i = 0; i < 20000; i++) a = [a];
  throws(RangeError, () => String(a));
  function f(n) {
    return n === 0 ? 0 : 1 + f(n - 1);
  }
  throws(RangeError, () => f(1e6));
  eq(f(1000), 1000);
});
