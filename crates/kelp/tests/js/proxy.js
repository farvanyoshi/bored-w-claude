// Proxy and Reflect.

test("get/set/has/delete traps and logging", () => {
  const log = [];
  const t = { a: 1 };
  const p = new Proxy(t, {
    get(t, k, r) { log.push("get:" + String(k)); return Reflect.get(t, k, r); },
    set(t, k, v, r) { log.push("set:" + String(k)); return Reflect.set(t, k, v, r); },
    has(t, k) { log.push("has:" + String(k)); return k in t; },
    deleteProperty(t, k) { log.push("del:" + String(k)); return delete t[k]; },
  });
  eq(p.a, 1);
  p.b = 2;
  eq(t.b, 2);
  eq("a" in p, true);
  eq(delete p.a, true);
  eq("a" in t, false);
  eq(log, ["get:a", "set:b", "has:a", "del:a"]);
});

test("no traps forwards to the target", () => {
  const t = [1, 2, 3];
  const p = new Proxy(t, {});
  eq(p.length, 3);
  p.push(4);
  eq(t, [1, 2, 3, 4]);
  eq(Array.isArray(p), true);
  eq(Object.prototype.toString.call(p), "[object Array]");
  eq(Object.keys(p), ["0", "1", "2", "3"]);
  eq(JSON.stringify(p), "[1,2,3,4]");
  eq(typeof p, "object");
  eq(typeof new Proxy(function () {}, {}), "function");
});

test("ownKeys, getOwnPropertyDescriptor feed Object.keys, for-in, spread, JSON", () => {
  const p = new Proxy({}, {
    ownKeys() { return ["x", "y", "z"]; },
    getOwnPropertyDescriptor(t, k) {
      return k === "z" ? undefined : { value: k + "!", enumerable: true, configurable: true };
    },
    get(t, k) { return k + "?"; },
  });
  eq(Object.keys(p), ["x", "y"]);
  const seen = [];
  for (const k in p) seen.push(k);
  eq(seen, ["x", "y"]);
  eq({ ...p }, { x: "x?", y: "y?" });
  eq(JSON.stringify(p), '{"x":"x?","y":"y?"}');
  eq(Object.entries(p), [["x", "x?"], ["y", "y?"]]);
  eq(Object.assign({}, p), { x: "x?", y: "y?" });
});

test("apply and construct", () => {
  const p = new Proxy(function f(a, b) { return a + b; }, {
    apply(t, th, args) { return t(...args) * 10; },
    construct(t, args, nt) { return { made: args, same: nt === p }; },
  });
  eq(p(1, 2), 30);
  eq(p.call(null, 2, 3), 50);
  const o = new p(7);
  eq(o.made, [7]);
  eq(o.same, true);
  eq(Reflect.construct(p, [1]).made, [1]);
  throws(TypeError, () => new (new Proxy(() => {}, {}))());
  throws(TypeError, () => new Proxy({}, {})());
});

test("prototype traps and instanceof", () => {
  class A {}
  const p = new Proxy({}, { getPrototypeOf() { return A.prototype; } });
  eq(p instanceof A, true);
  eq(Object.getPrototypeOf(p), A.prototype);
  eq(A.prototype.isPrototypeOf(p), true);
  const q = new Proxy({}, {
    setPrototypeOf(t, pr) { return false; },
  });
  eq(Reflect.setPrototypeOf(q, null), false);
  throws(TypeError, () => Object.setPrototypeOf(q, null));
});

test("extensibility traps", () => {
  const t = {};
  const p = new Proxy(t, {});
  eq(Object.isExtensible(p), true);
  Object.preventExtensions(p);
  eq(Object.isExtensible(t), false);
  const bad = new Proxy({}, { isExtensible() { return false; } });
  throws(TypeError, () => Object.isExtensible(bad));
  const bad2 = new Proxy({}, { preventExtensions() { return true; } });
  throws(TypeError, () => Object.preventExtensions(bad2));
  eq(Reflect.preventExtensions(new Proxy({}, { preventExtensions() { return false; } })), false);
  throws(TypeError, () => Object.freeze(new Proxy({}, { preventExtensions() { return false; } })));
});

test("invariants", () => {
  const t = {};
  Object.defineProperty(t, "k", { value: 1, configurable: false, writable: false });
  throws(TypeError, () => new Proxy(t, { get() { return 2; } }).k);
  eq(new Proxy(t, { get() { return 1; } }).k, 1);
  throws(TypeError, () => "k" in new Proxy(t, { has() { return false; } }));
  throws(TypeError, () => delete new Proxy(t, { deleteProperty() { return true; } }).k);
  throws(TypeError, () => Object.keys(new Proxy(t, { ownKeys() { return []; } })));
  throws(TypeError, () => Object.keys(new Proxy({}, { ownKeys() { return ["a", "a"]; } })));
  throws(TypeError, () => Object.keys(new Proxy({}, { ownKeys() { return [1]; } })));
  throws(TypeError, () => Object.getOwnPropertyDescriptor(new Proxy(t, { getOwnPropertyDescriptor() { return undefined; } }), "k"));
  throws(TypeError, () => Object.defineProperty(new Proxy({}, { defineProperty() { return true; } }), "x", { configurable: false, value: 1 }));
  const frozen = Object.freeze({ a: 1 });
  throws(TypeError, () => Object.keys(new Proxy(frozen, { ownKeys() { return ["a", "b"]; } })));
  throws(TypeError, () => { "use strict"; new Proxy(t, { set() { return true; } }).k = 5; });
  throws(TypeError, () => new Proxy({}, { get: 1 }).x);
});

test("receiver and prototype chain", () => {
  const log = [];
  const p = new Proxy({}, { get(t, k, r) { log.push(r); return 5; } });
  const o = Object.create(p);
  eq(o.anything, 5);
  eq(log[0], o);
  const sets = [];
  const p2 = new Proxy({}, { set(t, k, v, r) { sets.push([k, v, r === o2]); return true; } });
  const o2 = Object.create(p2);
  o2.x = 1;
  eq(sets, [["x", 1, true]]);
  eq(Reflect.set({}, "a", 1, new Proxy({}, { defineProperty(t, k, d) { sets.push(d); return true; } })), true);
  eq(sets[1], { value: 1, writable: true, enumerable: true, configurable: true });
});

test("revocable", () => {
  const { proxy, revoke } = Proxy.revocable({ a: 1 }, {});
  eq(proxy.a, 1);
  revoke();
  revoke();
  throws(TypeError, () => proxy.a);
  throws(TypeError, () => Object.keys(proxy));
  throws(TypeError, () => Array.isArray(proxy));
  eq(typeof proxy, "object");
  eq(revoke.name, "");
  eq(revoke.length, 0);
  eq(Proxy.length, 2);
  eq(Proxy.prototype, undefined);
  throws(TypeError, () => Proxy({}, {}));
  throws(TypeError, () => new Proxy(1, {}));
  throws(TypeError, () => new Proxy({}, null));
});

test("Reflect with proxies and edge cases", () => {
  const p = new Proxy({ a: 1 }, {});
  eq(Reflect.ownKeys(p), ["a"]);
  eq(Reflect.getOwnPropertyDescriptor(p, "a").value, 1);
  eq(Reflect.defineProperty(p, "b", { value: 2 }), true);
  eq(Reflect.has(p, "b"), true);
  eq(Reflect.getPrototypeOf(p), Object.prototype);
  eq(Reflect.apply(Math.max, undefined, [1, 5]), 5);
  throws(TypeError, () => Reflect.get(1, "a"));
  throws(TypeError, () => Reflect.apply(1));
  eq(Reflect.construct(function () { return new.target; }, [], Array) === Array, true);
  throws(TypeError, () => Reflect.ownKeys(null));
  eq(Reflect.getOwnPropertyDescriptor({}, "x"), undefined);
});

test("proxy as class, as prototype, nested, with Symbol keys", () => {
  const s = Symbol("s");
  const p = new Proxy({ [s]: 1 }, {});
  eq(p[s], 1);
  eq(Object.getOwnPropertySymbols(p), [s]);
  const pp = new Proxy(new Proxy({ v: 9 }, {}), {});
  eq(pp.v, 9);
  class C { constructor() { this.z = 1; } }
  const PC = new Proxy(C, {});
  eq(new PC().z, 1);
  class D extends PC {}
  eq(new D().z, 1);
  throws(TypeError, () => `${new Proxy({}, { get() {} })}`);
});

test("array methods through a proxy", () => {
  const p = new Proxy([3, 1, 2], {});
  eq(Array.prototype.slice.call(p), [3, 1, 2]);
  eq([].concat(p), [3, 1, 2]);
  eq(p.map(x => x * 2), [6, 2, 4]);
  p.sort();
  eq(Array.from(p), [1, 2, 3]);
  eq(Object.getOwnPropertyNames(p), ["0", "1", "2", "length"]);
});

test("inspecting a very deep proxy chain does not overflow the stack", () => {
  let p = {};
  for (let i = 0; i < 100000; i++) p = new Proxy(p, {});
  console.log(p);
  eq(typeof p, "object");
});

test("bind takes the prototype from the proxy's getPrototypeOf trap", () => {
  const proto = { marker: 1 };
  const pf = new Proxy(function () {}, { getPrototypeOf() { return proto; } });
  const b = Function.prototype.bind.call(pf);
  eq(Object.getPrototypeOf(b), proto);
  const plain = function () {}.bind();
  eq(Object.getPrototypeOf(plain), Function.prototype);
});

test("new throws TypeError when proxy is revoked while reading non-object prototype", () => {
  const { proxy, revoke } = Proxy.revocable(function () {}, {
    get(_, p) {
      if (p === "prototype") { revoke(); return undefined; }
      return undefined;
    },
  });
  let threw = false;
  try { new proxy(); } catch (e) { threw = e instanceof TypeError; }
  eq(threw, true);
});


