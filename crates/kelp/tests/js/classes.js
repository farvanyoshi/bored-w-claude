// Classes, inheritance, super, private members.

test("basic class", () => {
  class A {
    #p = 1;
    static s = 7;
    constructor(v) {
      this.v = v;
    }
    get p() {
      return this.#p;
    }
    m() {
      return "A" + this.v;
    }
    static sm() {
      return A.s;
    }
  }
  const a = new A(3);
  eq([a.m(), a.p, A.sm(), typeof A], ["A3", 1, 7, "function"]);
  eq(Object.keys(a), ["v"]);
  throws(TypeError, () => A());
  eq(Object.getOwnPropertyNames(A.prototype), ["constructor", "p", "m"]);
});

test("inheritance and super", () => {
  class A {
    constructor(v) {
      this.v = v;
    }
    m() {
      return "A" + this.v;
    }
    static who() {
      return "A";
    }
  }
  class B extends A {
    constructor() {
      super(10);
    }
    m() {
      return "B" + super.m();
    }
    static who() {
      return "B<" + super.who();
    }
  }
  const b = new B();
  eq([b.m(), b instanceof A, b instanceof B, B.who()], ["BA10", true, true, "B<A"]);
  eq(Object.getPrototypeOf(B), A);
  class C extends B {}
  eq(new C().m(), "BA10");
});

test("derived constructor rules", () => {
  class A {}
  class NoSuper extends A {
    constructor() {}
  }
  throws(ReferenceError, () => new NoSuper());
  class ThisBefore extends A {
    constructor() {
      this.x = 1;
      super();
    }
  }
  throws(ReferenceError, () => new ThisBefore());
  class ReturnsObj extends A {
    constructor() {
      return { custom: true };
    }
  }
  eq(new ReturnsObj(), { custom: true });
});

test("fields and initialization order", () => {
  const log = [];
  class A {
    a = log.push("A field");
    constructor() {
      log.push("A ctor");
    }
  }
  class B extends A {
    b = log.push("B field");
    constructor() {
      log.push("B before super");
      super();
      log.push("B after super");
    }
  }
  new B();
  eq(log, ["B before super", "A field", "A ctor", "B field", "B after super"]);
  class F {
    x = 1;
    y = this.x + 1;
    ["comp" + "uted"] = 3;
  }
  eq({ ...new F() }, { x: 1, y: 2, computed: 3 });
});

test("private members", () => {
  class P {
    #m() {
      return 1;
    }
    static #s = 2;
    #count = 0;
    get #g() {
      return this.#count;
    }
    t() {
      return this.#m() + P.#s;
    }
    has(o) {
      return #m in o;
    }
    inc() {
      this.#count++;
      return this.#g;
    }
  }
  const p = new P();
  eq([p.t(), p.has(new P()), p.has({}), p.inc(), p.inc()], [3, true, false, 1, 2]);
  eq(Object.keys(p), []);
  eq(JSON.stringify(p), "{}");
  throws(TypeError, () => P.prototype.inc.call({}));
});

test("static blocks and static inheritance", () => {
  class S {
    static x;
    static {
      S.x = 5;
    }
    static create() {
      return new this();
    }
  }
  class T extends S {}
  eq(S.x, 5);
  eq(T.x, 5);
  ok(T.create() instanceof T);
});

test("accessors and computed members", () => {
  const k = "dyn";
  class C {
    [k]() {
      return 1;
    }
    static [k + "S"] = 2;
    get [k + "G"]() {
      return 3;
    }
  }
  eq([new C().dyn(), C.dynS, new C().dynG], [1, 2, 3]);
  class A {
    get v() {
      return 1;
    }
  }
  class B extends A {
    get v() {
      return super.v + 1;
    }
  }
  eq(new B().v, 2);
});

test("class expressions and name binding", () => {
  const K = class Named {
    who() {
      return Named.name;
    }
  };
  eq(new K().who(), "Named");
  eq(K.name, "Named");
  const Anon = class {};
  eq(Anon.name, "Anon");
});

test("extending builtins", () => {
  class MyErr extends Error {
    constructor(m) {
      super(m);
      this.name = "MyErr";
    }
  }
  const e = new MyErr("bad");
  ok(e instanceof Error);
  ok(e instanceof MyErr);
  eq(String(e), "MyErr: bad");
  class MyArr extends Array {
    sum() {
      return this.reduce((a, b) => a + b, 0);
    }
  }
  const m = MyArr.from([1, 2, 3]);
  ok(m instanceof MyArr);
  eq(m.sum(), 6);
  ok(m.map((x) => x) instanceof MyArr);
  eq(m.length, 3);
  class Nul extends null {}
  eq(Object.getPrototypeOf(Nul.prototype), null);
});

test("instanceof and Symbol.hasInstance", () => {
  class Even {
    static [Symbol.hasInstance](n) {
      return n % 2 === 0;
    }
  }
  eq([2 instanceof Even, 3 instanceof Even], [true, false]);
  throws(TypeError, () => ({}) instanceof 5);
  ok([] instanceof Object);
  ok(!(Object.create(null) instanceof Object));
});

test("methods are not enumerable and not constructors", () => {
  class C {
    m() {}
  }
  eq(Object.keys(C.prototype), []);
  throws(TypeError, () => new (new C().m)());
  const o = { m() {} };
  throws(TypeError, () => new o.m());
  throws(TypeError, () => new (() => {})());
});

test("super in object literals", () => {
  const base = {
    hi() {
      return "base";
    },
  };
  const der = {
    __proto__: base,
    hi() {
      return "der+" + super.hi();
    },
  };
  eq(der.hi(), "der+base");
});

test("computed field keys are evaluated once, in member order", () => {
  // (test262: cpn-class-*-fields-computed-property-name-from-yield-expression)
  const log = [];
  const k = (name) => (log.push(name), name);
  let n = 0;
  class A {
    [k("m1")]() {}
    [k("f1")] = ++n;
    static [k("s1")] = "static";
    [k("m2")]() {}
    [k("f2")] = ++n;
  }
  log.push("defined");
  const a = new A();
  const b = new A();
  eq(log, ["m1", "f1", "s1", "m2", "f2", "defined"]);
  eq([a.f1, a.f2, b.f1, b.f2, A.s1], [1, 2, 3, 4, "static"]);
  // yield in a key suspends the enclosing generator (used to panic)
  function* g() {
    class C {
      [yield "key"] = "v";
      static [yield "skey"] = "s";
    }
    return C;
  }
  const it = g();
  eq([it.next().value, it.next("x").value], ["key", "skey"]);
  const r = it.next("y");
  eq([r.done, new r.value().x, r.value.y], [true, "v", "s"]);
  // `this` in a key is the enclosing `this`, not the instance
  const o = {
    name: "outer",
    m() {
      class E {
        [this.name] = 1;
      }
      return Object.keys(new E());
    },
  };
  eq(o.m(), ["outer"]);
});

test("field initializers don't see constructor parameters", () => {
  // the initializer closure lives in the class scope (used to panic with
  // "missing environment")
  const b = 1;
  class Z {
    a = b;
    constructor(b) {
      this.c = b;
    }
  }
  const z = new Z(2);
  eq([z.a, z.c], [1, 2]);
});

test("await in a computed field key", async () => {
  async function f() {
    class D {
      [await Promise.resolve("ak")] = 1;
    }
    return new D().ak;
  }
  eq(await f(), 1);
});

test("an inherited getter can run its own read again on another prototype", () => {
  class A {
    constructor(next) { this.next = next; }
    get depth() { return this.next ? this.next.depth + 1 : 0; }
  }
  class B extends A { other() {} }
  for (let i = 0; i < 4; i++) eq(new A(new A(null)).depth, 1);
  eq(new A(new A(new B(null))).depth, 2);
});

test("super() runs construct before checking whether this is already bound", () => {
  let calls = 0;
  class Base { constructor() { calls++; } }
  class Sub extends Base { constructor() { super(); super(); } }
  let threw = false;
  try { new Sub(); } catch (e) { threw = e instanceof ReferenceError; }
  eq(threw, true);
  eq(calls, 2);
});

test("#x in respects relational precedence and no_in", () => {
  class C {
    #x;
    static check(o) { return #x in o === true && (#x in o); }
  }
  const c = new C();
  eq(C.check(c), true);
  eq(C.check({}), false);
  for (const bad of [
    "class C { #x; m(o) { return !#x in o; } }",
    "class C { #x; m(o) { return 1 + #x in o; } }",
    "class C { #x; m(o) { return 1 < #x in o; } }",
    "class C { #x; #y; m(o) { return #x in #y in o; } }",
    "class C { #x; m(o) { for (#x in o;;) break; } }",
  ]) {
    let ok = false;
    try { eval(bad); } catch (e) { ok = e instanceof SyntaxError; }
    eq(ok, true, bad);
  }
});

test("default derived constructor does not invoke Array.prototype[Symbol.iterator]", () => {
  let iterCalls = 0;
  const orig = Array.prototype[Symbol.iterator];
  Array.prototype[Symbol.iterator] = function () { iterCalls++; return orig.call(this); };
  try {
    let got;
    class Base { constructor(a, b) { got = [a, b]; } }
    class Sub extends Base {}
    new Sub(1, 2);
    eq(iterCalls, 0);
    eq(got[0], 1);
    eq(got[1], 2);
  } finally {
    Array.prototype[Symbol.iterator] = orig;
  }
});

test("class static blocks have isolated var scopes", () => {
  let seen;
  class C {
    static a = 1;
    static { var x = 10; }
    static b = (() => { seen = typeof x; return 2; })();
    static { let x = 20; if (x !== 20) throw new Error("static block let"); }
  }
  eq(C.a, 1);
  eq(C.b, 2);
  eq(seen, "undefined");
});

test("class static block still rejects duplicate let/var declarations", () => {
  for (const bad of [
    "class C { static { let x = 1; var x = 2; } }",
    "class C { static { let x = 1; let x = 2; } }",
  ]) {
    let ok = false;
    try { eval(bad); } catch (e) { ok = e instanceof SyntaxError; }
    eq(ok, true, bad);
  }
});
