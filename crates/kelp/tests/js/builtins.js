// Array, Math, JSON and friends.

test("array basics", () => {
  const a = [1, 2, 3];
  eq([a.push(4), a.pop(), a.shift(), a.unshift(0), a], [4, 4, 1, 3, [0, 2, 3]]);
  eq([1, 2, 3, 4, 5].slice(1, -1), [2, 3, 4]);
  const s = [1, 2, 3, 4, 5];
  eq([s.splice(1, 2, "x"), s], [[2, 3], [1, "x", 4, 5]]);
  eq([1, [2]].concat(3, [4, [5]]), [1, [2], 3, 4, [5]]);
  eq([1, 2, 3].join("-"), "1-2-3");
  eq([null, undefined, 1].join(), ",,1");
  eq([3, 1, 2].reverse(), [2, 1, 3]);
  eq([1, 2, 3, 2].indexOf(2), 1);
  eq([1, 2, 3, 2].lastIndexOf(2), 3);
  eq([NaN].includes(NaN), true);
  eq([NaN].indexOf(NaN), -1);
  eq(new Array(3).fill(0), [0, 0, 0]);
  eq([1, 2, 3].at(-1), 3);
  eq([1, 2, 3, 4, 5].copyWithin(0, 3), [4, 5, 3, 4, 5]);
  eq(Array.of(7, 8), [7, 8]);
  eq(Array.isArray([]), true);
  eq(Array(3).length, 3);
  eq(Array(1, 2), [1, 2]);
  const cyc = [1];
  cyc.push(cyc);
  eq(cyc.join(), "1,");
});

test("includes and indexOf edge cases", () => {
  eq([1, -0, NaN, undefined, 5].includes(+0), true);
  eq([1, -0, NaN, undefined, 5].indexOf(+0), 1);
  eq([1, , 3].includes(undefined), true);
  eq([1, , 3].indexOf(undefined), -1);
  eq([1, 2, 3].includes(1, -2), false);
  eq([1, 2, 3].includes(2, -2), true);
  eq([1, 2, 3].includes(2, 10), false);
  eq([1, 2, 3].indexOf(2, 10), -1);
  // Hole sees prototype value
  const proto = Object.create(Array.prototype);
  proto[1] = "p";
  const h = [0, , 2];
  Object.setPrototypeOf(h, proto);
  eq(h.includes("p"), true);
  eq(h.indexOf("p"), 1);
  eq(h.includes(undefined), false);
  // Own getter after dense prefix
  const g = [1, 2, , 4];
  let called = 0;
  Object.defineProperty(g, 2, { get() { called++; return 99; } });
  eq(g.includes(99), true);
  eq(called, 1);
  called = 0;
  eq(g.indexOf(99), 2);
  eq(called, 1);
});

test("callback methods", () => {
  eq([1, 2, 3].map((x, i) => x * 10 + i), [10, 21, 32]);
  eq([1, 2, 3, 4].filter((x) => x % 2), [1, 3]);
  eq([1, 2, 3].reduce((a, b) => a + b), 6);
  eq([1, 2, 3].reduce((a, b) => a + b, 10), 16);
  eq(["a", "b"].reduceRight((a, b) => a + b), "ba");
  throws(TypeError, () => [].reduce((a, b) => a));
  eq([1, 2, 3].some((x) => x > 2), true);
  eq([1, 2, 3].every((x) => x > 2), false);
  eq([1, 2, 3].find((x) => x > 1), 2);
  eq([1, 2, 3].findIndex((x) => x > 5), -1);
  eq([1, 2, 3].findLast((x) => x < 3), 2);
  eq([1, 2, 3].findLastIndex((x) => x < 3), 1);
  eq([1, [2, [3, [4]]]].flat(), [1, 2, [3, [4]]]);
  eq([1, [2, [3, [4]]]].flat(Infinity), [1, 2, 3, 4]);
  eq([1, 2].flatMap((x) => [x, x * 10]), [1, 10, 2, 20]);
  const seen = [];
  [1, , 3].forEach((x, i) => seen.push(i));
  eq(seen, [0, 2]);
  const ctx = { k: 5 };
  eq([1].map(function (x) { return this.k + x; }, ctx), [6]);
  throws(TypeError, () => [1].map(5));
  throws(TypeError, () => [1].filter(5));
  eq([1, , 3].map((x) => x * 2), [2, , 6]);
  eq([1, , 3, 4].filter((x) => x % 2 === 0), [4]);
  eq(Array.prototype.map.length, 1);
  eq(Array.prototype.filter.length, 1);
  class SubArr extends Array {}
  const subM = new SubArr(1, 2, 3).map((x) => x + 1);
  ok(subM instanceof SubArr);
  eq([...subM], [2, 3, 4]);
  const subF = new SubArr(1, 2, 3).filter((x) => x > 1);
  ok(subF instanceof SubArr);
  eq([...subF], [2, 3]);
  eq([1, 2, 3].filter(function (x) { return x > this.k - 4; }, ctx), [2, 3]);
  eq([1, 2].map((x, i, a) => { if (i === 0) a.push(99); return x * 2; }), [2, 4]);
  throws(TypeError, () => [1].forEach(5));
  eq(Array.prototype.forEach.length, 1);
  let feSum = 0;
  [1, , 3].forEach(function (x, i) { feSum += x + i + this.k; }, ctx);
  eq(feSum, (1 + 0 + 5) + (3 + 2 + 5));
  for (const m of ["map", "filter"]) {
    const src = [1];
    src.constructor = {
      [Symbol.species]: function (len) {
        const q = new Array(len);
        Object.defineProperty(q, 0, { value: 0, writable: false, configurable: true, enumerable: false });
        return q;
      },
    };
    const r = src[m](() => true);
    const d = Object.getOwnPropertyDescriptor(r, 0);
    eq(d.writable && d.configurable && d.enumerable, true, m + " resets descriptor");
  }
  // reduce / reduceRight edge cases
  eq([].reduce((a, b) => a + b, undefined), undefined);
  eq([].reduceRight((a, b) => a + b, undefined), undefined);
  throws(TypeError, () => [].reduceRight((a, b) => a));
  throws(TypeError, () => [, ,].reduce((a, b) => a));
  throws(TypeError, () => [, ,].reduceRight((a, b) => a));
  throws(TypeError, () => [1].reduce(123));
  throws(TypeError, () => [1].reduceRight(123));
  eq(Array.prototype.reduce.length, 1);
  eq(Array.prototype.reduceRight.length, 1);
  const rLog = [];
  eq([, 10, , 20, ].reduce((acc, v, i, arr) => {
    rLog.push(i + ":" + v);
    if (i === 1) arr.push(99); // length captured once
    return acc + v;
  }), 30);
  eq(rLog, ["3:20"]);
  const rrLog = [];
  eq([1, , 3].reduceRight((acc, v, i) => { rrLog.push(i); return acc + v; }, 0), 4);
  eq(rrLog, [2, 0]);
  const rProto = Object.create(Array.prototype);
  rProto[1] = 5;
  const rHole = [1, , 2];
  Object.setPrototypeOf(rHole, rProto);
  eq(rHole.reduce((a, b) => a + b, 0), 8);
  eq(rHole.reduceRight((a, b) => a + b, 0), 8);
  eq(Array.prototype.reduce.call({ length: 2, 0: "a", 1: "b" }, (x, y) => x + y), "ab");
  eq(Array.prototype.reduceRight.call({ length: 2, 0: "a", 1: "b" }, (x, y) => x + y), "ba");
});

test("sort", () => {
  const recs = [{ k: 1, i: 0 }, { k: 0, i: 1 }, { k: 1, i: 2 }, { k: 0, i: 3 }];
  eq(recs.sort((p, q) => p.k - q.k).map((r) => r.i), [1, 3, 0, 2], "stable");
  eq([10, 9, 1, 100, undefined, 2].sort(), [1, 10, 100, 2, 9, undefined]);
  eq([3, 1, 2].sort((a, b) => b - a), [3, 2, 1]);
  eq([3, 1, 2].sort((a, b) => a > b), [1, 2, 3], "boolean comparator");
  const holes = [3, , 1, undefined];
  holes.sort();
  eq([holes.length, holes[0], holes[1], holes[2], 3 in holes], [4, 1, 3, undefined, false]);
  const orig = [3, 1, 2];
  eq([orig.toSorted(), orig], [[1, 2, 3], [3, 1, 2]]);
  throws(TypeError, () => [].sort(5));
  const big = [];
  for (let i = 0; i < 2000; i++) big.push({ v: (i * 7919) % 1000, i });
  big.sort((a, b) => a.v - b.v);
  let okOrder = true;
  for (let i = 1; i < big.length; i++) {
    if (big[i - 1].v > big[i].v || (big[i - 1].v === big[i].v && big[i - 1].i > big[i].i)) okOrder = false;
  }
  ok(okOrder, "large stable sort");
  eq(["b", "a", "C", "á"].sort(), ["C", "a", "b", "á"]);
  eq(Array.prototype.sort.length, 1);
  eq(Array.prototype.toSorted.length, 1);
  eq([3, , 1, undefined].toSorted(), [1, 3, undefined, undefined]);
  eq(Array.prototype.toSorted.call({ length: 3, 0: "c", 1: "a", 2: "b" }), ["a", "b", "c"]);
  throws(TypeError, () => [].toSorted(5));
  throws(RangeError, () => Array.prototype.toSorted.call({ length: 4294967296 }));
  // Comparator mutating receiver into accessor falls back to spec write-back
  const mut = [3, 1, 2];
  let setHits = 0;
  mut.sort((a, b) => {
    if (setHits === 0) {
      setHits = -1;
      Object.defineProperty(mut, 0, {
        get() { return 0; },
        set() { setHits++; },
        configurable: true,
      });
    }
    return a - b;
  });
  ok(setHits >= 0, "accessor write-back invoked");
  eq([3, 1, 2].sort(() => NaN), [3, 1, 2], "NaN comparator preserves order");
  eq([...new Int32Array([5, 1, 4, 2, 3]).sort((a, b) => b - a)], [5, 4, 3, 2, 1]);
});

test("copying methods", () => {
  const a = [1, 2, 3];
  eq(a.toReversed(), [3, 2, 1]);
  eq(a.toSpliced(1, 1, "x", "y"), [1, "x", "y", 3]);
  eq(a.with(1, 9), [1, 9, 3]);
  eq(a, [1, 2, 3]);
  throws(RangeError, () => a.with(5, 1));
});

test("Array.from", () => {
  eq(Array.from("abc"), ["a", "b", "c"]);
  eq(Array.from({ length: 3 }, (_, i) => i * i), [0, 1, 4]);
  eq(Array.from([1, 2], (x) => x + 1), [2, 3]);
  eq(Array.from({ length: 2, 0: "a", 1: "b" }), ["a", "b"]);
  const alMut = { length: 3 };
  eq(Array.from(alMut, (v, i) => { if (i === 0) alMut[1] = 42; return v; }), [undefined, 42, undefined]);
  try {
    eq(Array.from({ length: 2 }, (v, i) => { if (i === 0) Object.prototype[1] = 7; return v; }), [undefined, 7]);
  } finally {
    delete Object.prototype[1];
  }
  throws(TypeError, () => Array.from(null));
});

test("generic array methods", () => {
  const al = { length: 2, 0: "x", 1: "y" };
  eq(Array.prototype.join.call(al, "+"), "x+y");
  eq(Array.prototype.map.call(al, (s) => s.toUpperCase()), ["X", "Y"]);
  eq(Array.prototype.slice.call("abc", 1), ["b", "c"]);
  Array.prototype.push.call(al, "z");
  eq(al.length, 3);
});

test("generic array methods near the length limits", () => {
  // (test262: Array/prototype/{slice,splice,unshift,lastIndexOf}, which
  // used to exhaust memory or loop over 2^53 indices)
  const max = 2 ** 53 - 1;
  const al = { length: max };
  Array.prototype.splice.call(al);
  eq(al.length, max);
  Array.prototype.unshift.call(al);
  eq(al.length, max);
  al.length = Infinity;
  Array.prototype.splice.call(al);
  eq(al.length, max);
  throws(TypeError, () => Array.prototype.splice.call({ length: max }, 0, 0, null));
  throws(TypeError, () => Array.prototype.unshift.call({ length: max }, null));
  throws(RangeError, () => Array.prototype.slice.call({ length: 2 ** 32 }));
  throws(RangeError, () => Array.prototype.splice.call({ length: 2 ** 32 }, 0));
  const big = { length: max };
  big[max - 3] = "el";
  eq(Array.prototype.lastIndexOf.call(big, "el", max - 1), max - 3);
  eq(Array.prototype.indexOf.call({ length: 2 ** 32 + 2, [2 ** 32 + 1]: "x" }, "x", 2 ** 32), 2 ** 32 + 1);
  // splice and unshift keep holes as holes
  const h = { length: 4, 0: "a", 2: "c", 3: "d" };
  eq(Array.prototype.splice.call(h, 0, 1), ["a"]);
  eq([h.length, 0 in h, h[1], h[2], 3 in h], [3, false, "c", "d", false]);
  const u = { length: 2, 1: "b" };
  Array.prototype.unshift.call(u, "z");
  eq([u.length, u[0], 1 in u, u[2]], [3, "z", false, "b"]);
  const r = Array.prototype.splice.call({ length: 3, 0: 1, 2: 3 }, 0, 3);
  eq([r.length, 1 in r], [3, false]);
});

test("Math", () => {
  eq([Math.round(2.5), Math.round(-2.5), Math.round(0.49999999999999994), Math.trunc(-4.7), Math.sign(-3)], [3, -2, 0, -4, -1]);
  eq([Math.hypot(3, 4), Math.cbrt(27), Math.floor(-1.5), Math.ceil(1.2), Math.abs(-2)], [5, 3, -2, 2, 2]);
  eq([Math.max(), Math.min(), Math.max(1, NaN)], [-Infinity, Infinity, NaN]);
  eq([Math.clz32(1), Math.fround(5.5), Math.imul(3, 4), Math.log2(8), Math.expm1(0)], [31, 5.5, 12, 3, 0]);
  ok(Math.abs(Math.PI - 3.141592653589793) < 1e-15);
  const r = Math.random();
  ok(r >= 0 && r < 1);
  eq(Math.atan2(1, 1), Math.PI / 4);
});

test("JSON.stringify", () => {
  eq(JSON.stringify({ a: [1, "s", null, true], b: { c: undefined } }), '{"a":[1,"s",null,true],"b":{}}');
  eq(JSON.stringify({ a: [1] }, null, 2), '{\n  "a": [\n    1\n  ]\n}');
  eq(JSON.stringify([undefined, () => 1, Symbol()]), "[null,null,null]");
  eq(JSON.stringify(" \n\"\u0001"), '" \\n\\"\\u0001"');
  eq(JSON.stringify({ toJSON: () => "custom" }), '"custom"');
  eq(JSON.stringify({ a: 1, b: 2, c: 3 }, ["a", "c"]), '{"a":1,"c":3}');
  eq(JSON.stringify({ a: 1, b: "x" }, (k, v) => (typeof v === "number" ? v * 2 : v)), '{"a":2,"b":"x"}');
  eq(JSON.stringify([NaN, Infinity, -0]), "[null,null,0]");
  eq(JSON.stringify(undefined), undefined);
  const cyc = {};
  cyc.self = cyc;
  throws(TypeError, () => JSON.stringify(cyc));
  eq(JSON.stringify({ a: 1 }, null, "--"), '{\n--"a": 1\n}');
});

test("JSON.parse", () => {
  eq(JSON.parse('{"a":[1,2,{"b":null}],"c":"\\u00e9"}'), { a: [1, 2, { b: null }], c: "é" });
  eq(JSON.parse(" [1e2, -0.5, true, false] "), [100, -0.5, true, false]);
  eq(JSON.parse('"\\ud83d\\ude00"'), "😀");
  eq(JSON.parse('{"a":1,"b":2}', (k, v) => (k === "a" ? undefined : v)), { b: 2 });
  for (const bad of ["{a:1}", "[1,]", "'s'", "01", "", "[1] x", '{"a":1,}', "NaN"]) {
    throws(SyntaxError, () => JSON.parse(bad), bad);
  }
  eq(JSON.parse('{"__proto__": 1}').__proto__, 1);
});

test("JSON round trip", () => {
  const data = { s: "x\ty\u0000", n: [0, -1.5e-7, 1e21], nested: { deep: [[[]]] }, u: "😀\ud800" };
  eq(JSON.parse(JSON.stringify(data)), data);
});

test("globals", () => {
  eq([isNaN("x"), isFinite("1"), parseInt("08"), parseInt("0x1f"), parseInt("12px"), parseInt("z", 36), parseFloat("3.14abc")], [true, true, 8, 31, 12, 35, 3.14]);
  ok(Number.isNaN(parseInt("")));
  eq(parseInt("  -42"), -42);
  eq(parseFloat(".5e1"), 5);
  eq(encodeURIComponent("a b&c/é😀"), "a%20b%26c%2F%C3%A9%F0%9F%98%80");
  eq(encodeURI("http://x.y/a b?q=1&r=é#h"), "http://x.y/a%20b?q=1&r=%C3%A9#h");
  eq(decodeURIComponent("a%20b%26c%2F%C3%A9%F0%9F%98%80"), "a b&c/é😀");
  eq(decodeURI("%2F%20"), "%2F ");
  throws(URIError, () => decodeURIComponent("%E0%A4%A"));
  throws(URIError, () => encodeURIComponent("\ud800"));
  eq(escape("a b+é"), "a%20b+%E9");
  eq(unescape("%u0041%41"), "AA");
  eq(typeof globalThis, "object");
  ok(globalThis.globalThis === globalThis);
});

test("console exists", () => {
  for (const m of ["log", "info", "warn", "error", "debug", "trace", "assert", "time", "timeEnd", "count", "group", "groupEnd", "table", "dir"]) {
    eq(typeof console[m], "function", m);
  }
});

test("Function.prototype.toString", () => {
  function sample(a, b) {
    return a + b;
  }
  eq(sample.toString(), "function sample(a, b) {\n    return a + b;\n  }");
  eq(((x) => x * 2).toString(), "(x) => x * 2");
  eq(Math.max.toString(), "function max() { [native code] }");
  eq([].map.toString(), "function map() { [native code] }");
});
