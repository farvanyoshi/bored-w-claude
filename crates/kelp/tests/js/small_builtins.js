// RegExp modifiers, Array.fromAsync, Promise.try, Error.isError,
// Math.sumPrecise, Uint8Array base64/hex, Map/WeakMap upsert.

test("regexp modifiers: add and remove", () => {
  ok(/(?i:a)b/.test("Ab"));
  ok(!/(?i:a)b/.test("AB"));
  ok(!/(?-i:a)b/i.test("Ab"));
  ok(!/(?-i:a)b/i.test("AB"));
  ok(/(?-i:a)b/i.test("aB"));
  ok(/(?s:.)/.test("\n"));
  ok(!/(?-s:.)/s.test("\n"));
  ok(/(?m:^b)/.test("a\nb"));
  ok(!/(?-m:^b)/m.test("a\nb"));
  ok(/(?m-s:^.$)/s.test("\n") === false);
  ok(/^(?i:a|b)c/.test("Bc"));
});

test("regexp modifiers: scope, backrefs, \\b", () => {
  eq(/(a)(?i:\1)/.exec("aA")[0], "aA");
  eq(/(a)\1/i.exec("aA")[0], "aA");
  eq(/(a)(?-i:\1)/i.exec("aA"), null);
  ok(/(?i:[a-z])/.test("Q"));
  ok(!/(?:[a-z])/.test("Q"));
  eq("xAbC".match(/(?i:a)b(?i:c)/)[0], "AbC");
  eq("xABC".match(/(?i:a)b(?i:c)/), null);
  eq("xAbC".match(/(?i:ab)c/i)[0], "AbC");
});

test("regexp modifiers: syntax errors", () => {
  for (const src of ["(?-:a)", "(?ii:a)", "(?i-i:a)", "(?i-m-s:a)", "(?x:a)", "(?i)", "(?-)", "(?i", "(?I:a)", "(?ims", "(?-ii:a)"]) {
    throws(SyntaxError, () => new RegExp(src), src);
  }
  new RegExp("(?i-:a)");
  new RegExp("(?ims-:a)").test("");
});

test("Error.isError", () => {
  ok(Error.isError(new Error()));
  ok(Error.isError(new TypeError()));
  ok(Error.isError(new (class extends Error {})()));
  ok(Error.isError(new AggregateError([])));
  ok(!Error.isError({ __proto__: Error.prototype }));
  ok(!Error.isError(Error.prototype));
  ok(!Error.isError(Object.create(new Error())));
  ok(!Error.isError("x"));
  ok(!Error.isError());
  eq(Error.isError.length, 1);
});

test("Math.sumPrecise", () => {
  eq(Math.sumPrecise([]), -0);
  eq(Math.sumPrecise([-0]), -0);
  eq(Math.sumPrecise([0, -0]), 0);
  eq(Math.sumPrecise([1, 2, 3]), 6);
  eq(Math.sumPrecise([0.1, 0.2]), 0.30000000000000004);
  eq(Math.sumPrecise([0.1, 0.2, -0.3]), 2.7755575615628914e-17);
  eq(Math.sumPrecise([1e308, 1e308, -1e308]), 1e308);
  eq(Math.sumPrecise([1e308, 1e308]), Infinity);
  eq(Math.sumPrecise([-1e308, -1e308]), -Infinity);
  eq(Math.sumPrecise([1, 1e100, 1, -1e100]), 2);
  eq(Math.sumPrecise([Number.MAX_VALUE, Number.MAX_VALUE / 2 ** 53 / 2]), Number.MAX_VALUE);
  eq(Math.sumPrecise([Number.MAX_VALUE, Number.MAX_VALUE / 2 ** 53]), Infinity);
  eq(Math.sumPrecise([5e-324, 5e-324]), 1e-323);
  eq(Math.sumPrecise([2 ** 53, 1, 1]), 2 ** 53 + 2);
  eq(Math.sumPrecise([2 ** 53, 1]), 2 ** 53);
  eq(Math.sumPrecise([2 ** 53, 1, 1e-300]), 2 ** 53 + 2);
  eq(Math.sumPrecise([Infinity, 1]), Infinity);
  eq(Math.sumPrecise([Infinity, -Infinity]), NaN);
  eq(Math.sumPrecise([NaN, 1]), NaN);
  throws(TypeError, () => Math.sumPrecise([1, "2"]));
  throws(TypeError, () => Math.sumPrecise(1));
  let closed = false;
  const it = { [Symbol.iterator]() { return { next: () => ({ value: "x", done: false }), return() { closed = true; return {}; } }; } };
  throws(TypeError, () => Math.sumPrecise(it));
  ok(closed);
});

test("Promise.try", async () => {
  eq(await Promise.try(() => 1), 1);
  eq(await Promise.try((a, b) => a + b, 2, 3), 5);
  let err;
  await Promise.try(() => { throw 7; }).catch((e) => (err = e));
  eq(err, 7);
  const p = Promise.resolve(1);
  ok(Promise.try(() => p) === p);
  class Sub extends Promise {}
  ok(Sub.try(() => 1) instanceof Sub);
  ok(Sub.resolve(1) instanceof Sub);
  throws(TypeError, () => Promise.try.call(1, () => {}));
  eq(Promise.try.length, 1);
});

test("Array.fromAsync", async () => {
  eq(await Array.fromAsync([1, Promise.resolve(2), 3]), [1, 2, 3]);
  eq(await Array.fromAsync({ length: 2, 0: "a", 1: Promise.resolve("b") }), ["a", "b"]);
  async function* g() { yield 1; yield 2; }
  eq(await Array.fromAsync(g(), (x, i) => x * 10 + i), [10, 21]);
  eq(await Array.fromAsync(new Set([1, 2]), async (x) => x + 1), [2, 3]);
  let e;
  await Array.fromAsync(null).catch((x) => (e = x));
  ok(e instanceof TypeError);
  e = undefined;
  await Array.fromAsync([1], 5).catch((x) => (e = x));
  ok(e instanceof TypeError);
  function C() {}
  const a = await Array.fromAsync.call(C, [7]);
  ok(a instanceof C);
  eq(a.length, 1);
  eq(Array.fromAsync.length, 1);
  let closed = false;
  const it = { [Symbol.asyncIterator]() { return { next: async () => ({ value: 1, done: false }), return: async () => { closed = true; return {}; } }; } };
  e = undefined;
  await Array.fromAsync(it, () => { throw 9; }).catch((x) => (e = x));
  eq(e, 9);
  ok(closed);
});

test("Uint8Array base64", () => {
  const vectors = [["", ""], ["f", "Zg=="], ["fo", "Zm8="], ["foo", "Zm9v"], ["foob", "Zm9vYg=="], ["fooba", "Zm9vYmE="], ["foobar", "Zm9vYmFy"]];
  for (const [text, b64] of vectors) {
    const bytes = Uint8Array.from(text, (c) => c.charCodeAt(0));
    eq(bytes.toBase64(), b64);
    eq(Array.from(Uint8Array.fromBase64(b64)), Array.from(bytes));
    eq(bytes.toBase64({ omitPadding: true }), b64.replace(/=/g, ""));
  }
  eq(new Uint8Array([251, 255]).toBase64({ alphabet: "base64url" }), "-_8=");
  eq(Array.from(Uint8Array.fromBase64("-_8", { alphabet: "base64url" })), [251, 255]);
  throws(SyntaxError, () => Uint8Array.fromBase64("-_8=", {}));
  throws(SyntaxError, () => Uint8Array.fromBase64("Zg", { lastChunkHandling: "strict" }));
  eq(Array.from(Uint8Array.fromBase64("Zg", { lastChunkHandling: "loose" })), [102]);
  eq(Array.from(Uint8Array.fromBase64("Zm9vYg", { lastChunkHandling: "stop-before-partial" })), [102, 111, 111]);
  throws(SyntaxError, () => Uint8Array.fromBase64("Zh==", { lastChunkHandling: "strict" }));
  eq(Array.from(Uint8Array.fromBase64(" Z m 9\nv ")), [102, 111, 111]);
  throws(SyntaxError, () => Uint8Array.fromBase64("Z"));
  throws(TypeError, () => Uint8Array.fromBase64(1));
  throws(TypeError, () => Uint8Array.fromBase64("", { alphabet: "x" }));
  throws(TypeError, () => new Uint8ClampedArray(1).toBase64());
  const t = new Uint8Array(4);
  eq(t.setFromBase64("Zm9vYmFy"), { read: 4, written: 3 });
  eq(Array.from(t), [102, 111, 111, 0]);
  const u = new Uint8Array(8);
  throws(SyntaxError, () => u.setFromBase64("Zm9v!!!!"));
  eq(Array.from(u.subarray(0, 4)), [102, 111, 111, 0]);
  eq(Uint8Array.fromBase64.length, 1);
  eq(Uint8Array.prototype.toBase64.length, 0);
});

test("Uint8Array hex", () => {
  eq(new Uint8Array([0, 15, 255]).toHex(), "000fff");
  eq(Array.from(Uint8Array.fromHex("000FfF")), [0, 15, 255]);
  throws(SyntaxError, () => Uint8Array.fromHex("abc"));
  throws(SyntaxError, () => Uint8Array.fromHex("zz"));
  throws(TypeError, () => Uint8Array.fromHex(12));
  const t = new Uint8Array(2);
  eq(t.setFromHex("aabbcc"), { read: 4, written: 2 });
  eq(Array.from(t), [170, 187]);
  throws(SyntaxError, () => new Uint8Array(4).setFromHex("aazz"));
  const b = new ArrayBuffer(4, { maxByteLength: 8 });
  const r = new Uint8Array(b);
  b.resize(2);
  eq(r.toHex(), "0000");
});

test("Map/WeakMap upsert", () => {
  const m = new Map([[1, "a"]]);
  eq(m.getOrInsert(1, "z"), "a");
  eq(m.getOrInsert(2, "b"), "b");
  eq(m.get(2), "b");
  m.getOrInsert(-0, "zero");
  ok(Object.is([...m.keys()][2], 0));
  let calls = 0;
  eq(m.getOrInsertComputed(1, () => calls++), "a");
  eq(calls, 0);
  eq(m.getOrInsertComputed(3, (k) => k * 2), 6);
  eq(m.get(3), 6);
  m.getOrInsertComputed(-0, () => 1);
  m.getOrInsertComputed(9, (k) => { m.set(9, "mutated"); return "final"; });
  eq(m.get(9), "final");
  throws(TypeError, () => m.getOrInsertComputed(5, 1));
  throws(RangeError, () => m.getOrInsertComputed(5, () => { throw new RangeError("x"); }));
  ok(!m.has(5));
  throws(TypeError, () => Map.prototype.getOrInsert.call(new WeakMap(), 1, 1));
  throws(TypeError, () => Map.prototype.getOrInsert.call(1, 1, 1));
  const w = new WeakMap();
  const k = {};
  eq(w.getOrInsert(k, 1), 1);
  eq(w.getOrInsert(k, 2), 1);
  eq(w.getOrInsertComputed({}, () => 5), 5);
  const s = Symbol("s");
  eq(w.getOrInsert(s, "sym"), "sym");
  throws(TypeError, () => w.getOrInsert(1, 1));
  throws(TypeError, () => w.getOrInsert(Symbol.for("r"), 1));
  throws(TypeError, () => w.getOrInsertComputed("x", () => 1));
  throws(TypeError, () => WeakMap.prototype.getOrInsert.call(new Map(), {}, 1));
  eq(Map.prototype.getOrInsert.length, 2);
  eq(WeakMap.prototype.getOrInsertComputed.name, "getOrInsertComputed");
});
