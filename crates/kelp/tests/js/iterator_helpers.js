// Iterator helpers, Iterator.from and Iterator.concat.
function* nums(n) {
  for (let i = 1; i <= n; i++) yield i;
}

// An iterator that logs calls to next/return into `log`.
function logged(log, n, ret = {}) {
  let i = 0;
  return {
    __proto__: Iterator.prototype,
    next() {
      log.push("next");
      return i < n ? { value: ++i, done: false } : { value: undefined, done: true };
    },
    return() {
      log.push("return");
      return ret;
    },
  };
}

test("Iterator constructor", () => {
  throws(TypeError, () => Iterator());
  throws(TypeError, () => new Iterator());
  class A extends Iterator {}
  ok(new A() instanceof Iterator);
  eq(Iterator.length, 0);
  eq(Iterator.prototype, Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]())));
  eq(Object.getOwnPropertyDescriptor(Iterator, "prototype").writable, false);
  eq(Iterator.prototype.constructor, Iterator);
  eq(Iterator.prototype[Symbol.toStringTag], "Iterator");
  throws(TypeError, () => (Iterator.prototype.constructor = 1));
  const o = Object.create(Iterator.prototype);
  o.constructor = 5;
  eq(Object.getOwnPropertyDescriptor(o, "constructor").value, 5);
});

test("map, filter, take, drop", () => {
  eq(nums(5).map((x, i) => x * 10 + i).toArray(), [10, 21, 32, 43, 54]);
  eq(nums(6).filter((x) => x % 2 === 0).toArray(), [2, 4, 6]);
  eq(nums(6).take(2).toArray(), [1, 2]);
  eq(nums(3).take(10).toArray(), [1, 2, 3]);
  eq(nums(6).drop(4).toArray(), [5, 6]);
  eq(nums(3).drop(Infinity).toArray(), []);
  eq(nums(3).drop(0).toArray(), [1, 2, 3]);
  const h = nums(2).map((x) => x);
  eq(Object.prototype.toString.call(h), "[object Iterator Helper]");
  ok(h[Symbol.iterator]() === h);
});

test("flatMap, reduce and consumers", () => {
  eq(nums(3).flatMap((x) => [x, -x]).toArray(), [1, -1, 2, -2, 3, -3]);
  throws(TypeError, () => nums(2).flatMap((x) => "ab").toArray());
  eq(nums(4).reduce((a, b) => a + b), 10);
  eq(nums(4).reduce((a, b) => a + b, 100), 110);
  throws(TypeError, () => nums(0).reduce((a, b) => a));
  eq(nums(0).reduce((a, b) => a, 7), 7);
  const seen = [];
  eq(nums(3).forEach((x, i) => seen.push([x, i])), undefined);
  eq(seen, [[1, 0], [2, 1], [3, 2]]);
  ok(nums(5).some((x) => x > 4));
  ok(!nums(5).some((x) => x > 5));
  ok(nums(5).every((x) => x > 0));
  ok(!nums(5).every((x) => x < 3));
  eq(nums(5).find((x) => x > 2), 3);
  eq(nums(5).find((x) => x > 9), undefined);
});

test("closing order", () => {
  let log = [];
  logged(log, 5).take(1).toArray();
  eq(log, ["next", "return"]);
  log = [];
  ok(logged(log, 5).some((x) => x === 2));
  eq(log, ["next", "next", "return"]);
  log = [];
  throws(Error, () => logged(log, 5).map(() => { throw new Error("x"); }).next());
  eq(log, ["next", "return"]);
  // argument validation closes the receiver
  log = [];
  throws(TypeError, () => logged(log, 1).map(1));
  throws(RangeError, () => logged(log, 1).take(-1));
  throws(RangeError, () => logged(log, 1).drop(NaN));
  eq(log, ["return", "return", "return"]);
  // return() before start closes, then the helper is done
  log = [];
  const h = logged(log, 3).filter(() => true);
  eq(h.return(), { value: undefined, done: true });
  eq(h.next(), { value: undefined, done: true });
  eq(log, ["return"]);
  // a non-object result from return() is a TypeError
  throws(TypeError, () => logged([], 3, 1).map((x) => x).return());
  // a throwing return() is swallowed when the callback threw
  const bad = { __proto__: Iterator.prototype, next: () => ({ value: 1, done: false }), return() { throw new RangeError("r"); } };
  throws(TypeError, () => bad.forEach(() => { throw new TypeError("t"); }));
});

test("flatMap closes inner then outer", () => {
  const log = [];
  const inner = { [Symbol.iterator]() { return this; }, next: () => ({ value: 1, done: false }), return() { log.push("inner"); return {}; } };
  const outer = logged(log, 3);
  const h = outer.flatMap(() => inner);
  h.next();
  h.return();
  eq(log, ["next", "inner", "return"]);
});

test("running helper rejects re-entry", () => {
  let h;
  h = nums(3).map(() => h.next());
  throws(TypeError, () => h.next());
});

test("non-object this and bad next", () => {
  throws(TypeError, () => Iterator.prototype.map.call(1, (x) => x));
  const broken = { __proto__: Iterator.prototype, next: 1 };
  const m = broken.map((x) => x);
  throws(TypeError, () => m.next());
  eq(m.next(), { value: undefined, done: true });
});

test("Iterator.from", () => {
  eq(Iterator.from("ab").toArray(), ["a", "b"]);
  throws(TypeError, () => Iterator.from(1));
  const g = nums(2);
  ok(Iterator.from(g) === g);
  const plain = { next: () => ({ done: true }) };
  const w = Iterator.from(plain);
  ok(w !== plain && Object.getPrototypeOf(Object.getPrototypeOf(w)) === Iterator.prototype);
  eq(w.return(), { value: undefined, done: true });
});

test("Iterator.concat", () => {
  eq(Iterator.concat([1, 2], new Set([3]), Object("xy")).toArray(), [1, 2, 3, "x", "y"]);
  throws(TypeError, () => Iterator.concat("xy"));
  eq(Iterator.concat().toArray(), []);
  throws(TypeError, () => Iterator.concat(1));
  throws(TypeError, () => Iterator.concat({}));
  eq(Iterator.concat.length, 0);
  let log = [];
  const it = { [Symbol.iterator]: () => logged(log, 3) };
  const h = Iterator.concat(it, it);
  h.return();
  eq(log, []);
  h.next();
  h.return();
  eq(log, []);
  const h2 = Iterator.concat(it);
  h2.next();
  h2.return();
  eq(log, ["next", "return"]);
});

test("method shapes", () => {
  for (const k of ["map", "filter", "take", "drop", "flatMap", "reduce", "toArray", "forEach", "some", "every", "find"]) {
    const f = Iterator.prototype[k];
    eq(f.name, k);
    throws(TypeError, () => new f());
    eq(Object.getOwnPropertyDescriptor(Iterator.prototype, k).enumerable, false);
  }
  eq(Iterator.prototype.reduce.length, 1);
  eq(Iterator.prototype.map.length, 1);
  eq(Iterator.prototype.toArray.length, 0);
  eq(Iterator.from.length, 1);
});
