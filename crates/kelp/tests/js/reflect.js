// Reflect.

test("Reflect basics", () => {
  class A {
    constructor(x) {
      this.x = x;
    }
  }
  class B {}
  const o = Reflect.construct(A, [1], B);
  eq([o.x, o instanceof B], [1, true]);
  eq(Reflect.ownKeys({ a: 1, [Symbol.iterator]: 2, 1: 0 }).length, 3);
  eq(Reflect.has({ a: 1 }, "a"), true);
  eq(Reflect.apply(Math.max, null, [1, 3, 2]), 3);
  eq(Reflect.get({ get g() { return this.v; } }, "g", { v: 9 }), 9);
  eq(Reflect.defineProperty(Object.freeze({}), "x", { value: 1 }), false);
  ok(Reflect.getPrototypeOf([]) === Array.prototype);
  eq(Object.prototype.toString.call(Reflect), "[object Reflect]");
  const r = {};
  eq(Reflect.set(r, "k", 5), true);
  eq(r.k, 5);
  eq(Reflect.set(Object.freeze({}), "k", 5), false);
  eq(Reflect.deleteProperty(r, "k"), true);
  eq(Reflect.isExtensible(r), true);
  eq(Reflect.preventExtensions(r), true);
  eq(Reflect.isExtensible(r), false);
  eq(Reflect.setPrototypeOf({}, null), true);
  const c = {};
  eq(Reflect.setPrototypeOf(Object.create(c), c), true);
  eq(Reflect.setPrototypeOf(c, Object.create(c)), false, "cycle");
  eq(Reflect.getOwnPropertyDescriptor({ a: 1 }, "a"), { value: 1, writable: true, enumerable: true, configurable: true });
  throws(TypeError, () => Reflect.get(1, "a"));
  throws(TypeError, () => Reflect.construct(() => {}, []));
});

test("receivers", () => {
  const target = {
    set v(x) {
      this.got = x;
    },
  };
  const recv = {};
  Reflect.set(target, "v", 7, recv);
  eq([recv.got, target.got], [7, undefined]);
});
