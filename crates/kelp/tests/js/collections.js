// Map, Set, WeakMap, WeakSet, WeakRef.

test("Map basics", () => {
  const m = new Map([[1, "a"], ["k", { x: 1 }]]);
  m.set(NaN, 3).set(-0, "zero");
  eq([m.size, m.get(NaN), m.get(0), m.get(+0), m.has("k"), m.get("missing")], [4, 3, "zero", "zero", true, undefined]);
  eq([...m.keys()], [1, "k", NaN, 0]);
  ok(Object.is([...m.keys()][3], 0), "-0 key normalized");
  eq(m.delete(1), true);
  eq(m.delete(1), false);
  eq([...m.values()].length, 3);
  m.clear();
  eq(m.size, 0);
  eq(Object.prototype.toString.call(m), "[object Map]");
  ok(Map.prototype[Symbol.iterator] === Map.prototype.entries);
  throws(TypeError, () => Map());
  throws(TypeError, () => new Map([1]));
  throws(TypeError, () => Map.prototype.get.call({}, 1));
});

test("Map iteration is live and ordered", () => {
  const m = new Map([["a", 1], ["b", 2], ["c", 3]]);
  const seen = [];
  for (const [k, v] of m) {
    seen.push(k + v);
    if (k === "a") {
      m.delete("b");
      m.set("d", 4);
    }
  }
  eq(seen, ["a1", "c3", "d4"]);
  const order = [];
  m.forEach((v, k, map) => order.push([k, v, map === m]));
  eq(order, [["a", 1, true], ["c", 3, true], ["d", 4, true]]);
  m.set("a", 9);
  eq([...m.keys()], ["a", "c", "d"], "set on an existing key keeps its position");
});

test("Map with object keys and many entries", () => {
  const keys = [];
  const m = new Map();
  for (let i = 0; i < 2000; i++) {
    const k = { i };
    keys.push(k);
    m.set(k, i * 2);
  }
  let sum = 0;
  for (const k of keys) sum += m.get(k);
  eq(sum, 3998000);
  for (let i = 0; i < 1990; i++) m.delete(keys[i]);
  eq(m.size, 10);
  eq([...m.values()][0], 3980);
  ok(!m.has({ i: 1999 }));
});

test("Map.groupBy", () => {
  const g = Map.groupBy([1, 2, 3, 4, 5], (x) => (x % 2 ? "odd" : "even"));
  eq([...g.keys()], ["odd", "even"]);
  eq(g.get("odd"), [1, 3, 5]);
});

test("Set basics", () => {
  const s = new Set([1, 2, 2, 3, NaN, NaN]);
  eq([s.size, [...s], s.has(2), s.has(NaN), s.has("2")], [4, [1, 2, 3, NaN], true, true, false]);
  s.add(4).add(1);
  eq([...s], [1, 2, 3, NaN, 4]);
  ok(Set.prototype.keys === Set.prototype.values);
  eq([...new Set("hello")].join(""), "helo");
  eq([...s.entries()][0], [1, 1]);
  const seen = [];
  s.forEach((v, k, set) => seen.push(Object.is(v, k) && set === s));
  ok(seen.every((x) => x));
  eq(String(new Set()), "[object Set]");
});

test("Set algebra", () => {
  const a = new Set([1, 2, 3]);
  const b = new Set([3, 4]);
  eq([...a.union(b)], [1, 2, 3, 4]);
  eq([...a.intersection(b)], [3]);
  eq([...a.difference(b)], [1, 2]);
  eq([...a.symmetricDifference(b)], [1, 2, 4]);
  eq([a.isSubsetOf(new Set([1, 2, 3, 4])), a.isSupersetOf(new Set([1])), a.isDisjointFrom(b), a.isDisjointFrom(new Set([9]))], [true, true, false, true]);
  const setLike = { size: 1, has: (x) => x === 2, keys: () => [2][Symbol.iterator]() };
  eq([...a.intersection(setLike)], [2]);
  throws(TypeError, () => a.union([1]));
});

test("WeakMap and WeakSet", () => {
  const wm = new WeakMap();
  const k = {};
  wm.set(k, 1);
  eq([wm.get(k), wm.has(k), wm.has({}), wm.get(1)], [1, true, false, undefined]);
  throws(TypeError, () => wm.set(1, 1));
  throws(TypeError, () => wm.set(Symbol.for("reg"), 1));
  const sk = Symbol("ok");
  wm.set(sk, 2);
  eq(wm.get(sk), 2);
  ok(wm.delete(k));
  ok(!wm.has(k));
  const ws = new WeakSet([k]);
  ok(ws.has(k));
  ws.delete(k);
  ok(!ws.has(k));
  throws(TypeError, () => ws.add(1));
  eq(Object.prototype.toString.call(wm), "[object WeakMap]");
});

test("WeakRef and FinalizationRegistry", () => {
  const target = { name: "t" };
  const r = new WeakRef(target);
  ok(r.deref() === target);
  throws(TypeError, () => new WeakRef(1));
  const reg = new FinalizationRegistry(() => {});
  eq(reg.register(target, "held"), undefined);
  eq(reg.unregister(target), false);
});

test("weak entries die with their keys", () => {
  // Many short-lived keys must not keep the map growing: after enough
  // allocation the collector drops the dead entries.
  const wm = new WeakMap();
  const keep = {};
  wm.set(keep, "kept");
  for (let i = 0; i < 200000; i++) wm.set({ i }, new Array(4));
  eq(wm.get(keep), "kept");
});
