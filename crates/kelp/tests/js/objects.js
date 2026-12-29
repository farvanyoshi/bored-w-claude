// Objects, properties, prototypes, symbols.

test("property order", () => {
  eq(Object.keys({ b: 1, 2: 1, a: 1, 1: 1, [-1]: 1 }), ["1", "2", "b", "a", "-1"]);
  const o = {};
  o.z = 1;
  o[10] = 1;
  o.y = 1;
  o[5] = 1;
  eq(Object.keys(o), ["5", "10", "z", "y"]);
  eq(JSON.stringify(o), '{"5":1,"10":1,"z":1,"y":1}');
});

test("getters and setters", () => {
  const gs = {
    _v: 1,
    get v() {
      return this._v;
    },
    set v(x) {
      this._v = x * 2;
    },
  };
  gs.v = 5;
  eq(gs.v, 10);
  const child = Object.create(gs);
  child.v = 1;
  eq([child.v, child._v, gs._v], [2, 2, 10]);
  const ro = {
    get x() {
      return 1;
    },
  };
  ro.x = 5;
  eq(ro.x, 1);
  throws(TypeError, () => {
    "use strict";
    ro.x = 5;
  });
});

test("defineProperty and descriptors", () => {
  const o = {};
  Object.defineProperty(o, "x", {
    get() {
      return 42;
    },
  });
  eq([o.x, Object.keys(o)], [42, []]);
  Object.defineProperty(o, "y", { value: 1, writable: false, enumerable: true, configurable: false });
  o.y = 2;
  eq(o.y, 1);
  throws(TypeError, () => Object.defineProperty(o, "y", { value: 3 }));
  eq(Object.getOwnPropertyDescriptor(o, "y"), { value: 1, writable: false, enumerable: true, configurable: false });
  ok(!delete o.y);
  Object.defineProperties(o, { a: { value: "A", enumerable: true }, b: { value: "B" } });
  eq(Object.keys(o), ["y", "a"]);
  eq(Object.getOwnPropertyNames(o), ["x", "y", "a", "b"]);
});

test("freeze, seal, preventExtensions", () => {
  const f = Object.freeze({ x: 1, nested: { y: 1 } });
  f.x = 2;
  f.z = 3;
  f.nested.y = 2;
  eq([f.x, f.z, f.nested.y], [1, undefined, 2]);
  ok(Object.isFrozen(f));
  throws(TypeError, () => {
    "use strict";
    f.x = 2;
  });
  const s = Object.seal({ a: 1 });
  s.a = 2;
  delete s.a;
  s.b = 1;
  eq(s, { a: 2 });
  ok(Object.isSealed(s));
  const p = Object.preventExtensions({ q: 1 });
  p.r = 1;
  ok(!Object.isExtensible(p));
  eq(p, { q: 1 });
  const arr = Object.freeze([1, 2]);
  throws(TypeError, () => arr.push(3));
});

test("prototype chain", () => {
  const base = { greet() { return "hi " + this.name; } };
  const o = Object.create(base);
  o.name = "o";
  eq(o.greet(), "hi o");
  eq(Object.getPrototypeOf(o), base);
  ok(base.isPrototypeOf(o));
  ok(!o.hasOwnProperty("greet"));
  ok(Object.hasOwn(o, "name"));
  const n = Object.create(null);
  eq(Object.getPrototypeOf(n), null);
  ok(!("toString" in n));
  Object.setPrototypeOf(n, base);
  eq(typeof n.greet, "function");
  const lit = { __proto__: base, own: 1 };
  eq(Object.getPrototypeOf(lit), base);
  eq(Object.keys(lit), ["own"]);
});

test("__proto__ accessor", () => {
  const a = {};
  const b = { x: 1 };
  a.__proto__ = b;
  eq(a.x, 1);
  eq(a.__proto__, b);
});

test("Object statics", () => {
  eq(Object.entries({ a: 1, b: 2 }), [["a", 1], ["b", 2]]);
  eq(Object.values({ a: 1, b: 2 }), [1, 2]);
  eq(Object.fromEntries([["a", 1], ["b", 2]]), { a: 1, b: 2 });
  eq(Object.assign({}, { a: 1 }, null, { b: 2 }, "xy"), { 0: "x", 1: "y", a: 1, b: 2 });
  eq(Object.is(Object, Object), true);
  eq(Object.keys("ab"), ["0", "1"]);
  const g = Object.groupBy([1, 2, 3, 4], (x) => (x % 2 ? "odd" : "even"));
  eq([g.odd, g.even], [[1, 3], [2, 4]]);
  eq(Object.getPrototypeOf(g), null);
});

test("symbols", () => {
  const sym = Symbol("s");
  const so = { [sym]: 1, a: 2 };
  eq(Object.keys(so), ["a"]);
  eq(Object.getOwnPropertySymbols(so), [sym]);
  eq([sym.toString(), sym.description], ["Symbol(s)", "s"]);
  ok(Symbol.for("k") === Symbol.for("k"));
  eq(Symbol.keyFor(Symbol.for("k")), "k");
  eq(Symbol.keyFor(sym), undefined);
  ok(Symbol() !== Symbol());
  eq(typeof Symbol.iterator, "symbol");
  throws(TypeError, () => new Symbol());
  eq(JSON.stringify({ [sym]: 1 }), "{}");
});

test("toString tags", () => {
  const ts = Object.prototype.toString;
  eq(
    [ts.call([]), ts.call(null), ts.call(undefined), ts.call(1), ts.call(""), ts.call(() => 1), ts.call(new Error()), ts.call(Promise.resolve())],
    ["[object Array]", "[object Null]", "[object Undefined]", "[object Number]", "[object String]", "[object Function]", "[object Error]", "[object Promise]"],
  );
  eq(ts.call({ [Symbol.toStringTag]: "Custom" }), "[object Custom]");
  eq(ts.call(JSON), "[object JSON]");
  eq(ts.call(Math), "[object Math]");
});

test("computed and shorthand properties", () => {
  const k = "dyn";
  const x = 1;
  const o = { x, [k + "amic"]: 2, ["a" + 1]() { return 3; }, 1.5: "num", "quoted key": 4 };
  eq(o, { x: 1, dynamic: 2, a1: o.a1, "1.5": "num", "quoted key": 4 });
  eq(o.a1(), 3);
  eq(o[1.5], "num");
});

test("object spread and rest", () => {
  const src = { a: 1, b: 2, c: 3 };
  const copy = { ...src, b: 9 };
  eq(copy, { a: 1, b: 9, c: 3 });
  const { a, ...rest } = src;
  eq([a, rest], [1, { b: 2, c: 3 }]);
  eq({ ...null, ...undefined, ..."hi" }, { 0: "h", 1: "i" });
  const getterSrc = {
    get g() {
      return "got";
    },
  };
  eq(Object.getOwnPropertyDescriptor({ ...getterSrc }, "g").value, "got");
});

test("optional chaining", () => {
  const n = null;
  const o = { p: 1, f() { return this.p; }, deep: { arr: [10] } };
  eq([n?.x, n?.[1], o?.p, o.zz?.(), o.f?.(), o.deep?.arr?.[0], n?.a.b.c], [undefined, undefined, 1, undefined, 1, 10, undefined]);
  throws(TypeError, () => o.missing.x);
  let calls = 0;
  n?.[calls++];
  eq(calls, 0);
});

test("array exotic length", () => {
  const arr = [1, 2, 3];
  arr.length = 1;
  eq(arr, [1]);
  arr[4] = 5;
  eq(arr.length, 5);
  ok(!(2 in arr));
  throws(RangeError, () => {
    arr.length = -1;
  });
  const h = [1, , 3];
  eq([h.length, 1 in h, h.indexOf(undefined), h.includes(undefined)], [3, false, -1, true]);
  const big = [];
  big[1000] = 1;
  eq(big.length, 1001);
});

test("property keys are converted", () => {
  const o = {};
  o[1] = "one";
  o[{ toString: () => "obj" }] = "o";
  o[null] = "n";
  eq(o["1"], "one");
  eq(o.obj, "o");
  eq(o["null"], "n");
  const arr = ["a", "b"];
  eq(arr["1"], "b");
  eq(arr[1.0], "b");
  eq(arr["01"], undefined);
});

test("Object.assign handles non-empty, multi-source, overwrite, self, and fallback", () => {
  eq(Object.assign({ z: 0 }, { a: 1, b: 2 }, { b: 3, c: 4 }), { z: 0, a: 1, b: 3, c: 4 });
  const self = { a: 1, b: 2 };
  eq(Object.assign(self, self), { a: 1, b: 2 });

  const ne = {};
  Object.defineProperty(ne, "a", { value: 1, writable: true, enumerable: false, configurable: true });
  Object.assign(ne, { a: 99, b: 2 });
  eq(ne.a, 99);
  eq(ne.b, 2);
  eq(Object.getOwnPropertyDescriptor(ne, "a").enumerable, false);

  let setVal = 0;
  const withSet = { set a(v) { setVal = v; } };
  Object.assign(withSet, { a: 7 });
  eq(setVal, 7);

  const ro = {};
  Object.defineProperty(ro, "a", { value: 1, writable: false, enumerable: true, configurable: true });
  throws(TypeError, () => Object.assign(ro, { a: 2 }));
});
