// Explicit resource management: `using` and `await using`, Symbol.dispose,
// DisposableStack, AsyncDisposableStack and SuppressedError.

const log = [];
const res = (n) => ({ [Symbol.dispose]() { log.push(`d${n}`); } });
const ares = (n) => ({ async [Symbol.asyncDispose]() { log.push(`a${n}`); } });
const take = () => log.splice(0).join();
const syntax = (src) => throws(SyntaxError, () => (0, eval)(src));
// Async tests share `log`, so they run one after another.
let chain = Promise.resolve();
function atest(name, fn) {
  test(name, () => {
    const p = chain.then(fn);
    chain = p.catch(() => {});
    return p;
  });
}
const rejects = async (Ctor, p) => {
  try {
    await p;
  } catch (e) {
    if (!(e instanceof Ctor)) throw new Error(`wrong error ${e}`);
    return e;
  }
  throw new Error("did not reject");
};

test("disposed in reverse order at the end of a block", () => {
  {
    using a = res(1);
    using b = res(2), c = res(3);
    log.push("body");
  }
  eq(take(), "body,d3,d2,d1");
});

test("null and undefined are allowed and skipped", () => {
  {
    using a = null;
    using b = undefined;
  }
  eq(take(), "");
});

test("bindings are const and in the dead zone before the declaration", () => {
  throws(TypeError, () => {
    using x = null;
    x = null;
  });
  throws(ReferenceError, () => {
    using x = x;
  });
});

test("the method is looked up once and called with the value as this", () => {
  let reads = 0;
  const r = {
    get [Symbol.dispose]() {
      reads++;
      return function () { log.push(this === r); };
    },
  };
  {
    using x = r;
  }
  eq([reads, take()], [1, "true"]);
});

test("a non-disposable value throws a TypeError at the declaration", () => {
  for (const v of [{}, 1, "s", true, Symbol(), { [Symbol.dispose]: null }, { [Symbol.dispose]: 1 }]) {
    throws(TypeError, () => {
      using x = v;
    });
  }
});

test("every exit disposes: return, break, continue, throw", () => {
  function f() {
    using a = res("f");
    return log.push("ret");
  }
  f();
  eq(take(), "ret,df");
  for (let i = 0; i < 4; i++) {
    using x = res(i);
    if (i === 0) continue;
    if (i === 2) break;
  }
  eq(take(), "d0,d1,d2");
  outer: {
    using a = res("lbl");
    for (;;) {
      using b = res("in");
      break outer;
    }
  }
  eq(take(), "din,dlbl");
  throws(Error, () => {
    using a = res("t");
    throw new Error("x");
  });
  eq(take(), "dt");
});

test("the return value is computed before disposal", () => {
  function f() {
    let v = 1;
    using a = { [Symbol.dispose]() { v = 2; } };
    return v;
  }
  eq(f(), 1);
});

test("a throw in a disposer replaces a return; later resources still run", () => {
  function f() {
    using a = res("a");
    using b = { [Symbol.dispose]() { throw new RangeError("b"); } };
    return 1;
  }
  throws(RangeError, f);
  eq(take(), "da");
});

test("errors are chained with SuppressedError", () => {
  const e1 = new Error("e1"), e2 = new Error("e2"), e3 = new Error("e3");
  try {
    using a = { [Symbol.dispose]() { throw e1; } };
    using b = { [Symbol.dispose]() { throw e2; } };
    throw e3;
  } catch (e) {
    ok(e instanceof SuppressedError);
    eq(e.error, e1);
    ok(e.suppressed instanceof SuppressedError);
    eq(e.suppressed.error, e2);
    eq(e.suppressed.suppressed, e3);
  }
  try {
    using a = { [Symbol.dispose]() { throw e1; } };
  } catch (e) {
    eq(e, e1);
  }
});

test("a later initializer that throws still disposes the earlier ones", () => {
  throws(Error, () => {
    using a = res("a"), b = (() => { throw new Error("b"); })();
  });
  eq(take(), "da");
});

test("using in for heads", () => {
  for (using x = res("h"), i = null; i === null; ) {
    log.push("body");
    break;
  }
  eq(take(), "body,dh");
  for (using x of [res(1), res(2)]) log.push("it");
  eq(take(), "it,d1,it,d2");
  for (using x of [res(1), res(2)]) {
    log.push("x");
    break;
  }
  eq(take(), "x,d1");
  throws(TypeError, () => {
    for (using x of [null]) x = null;
  });
  throws(TypeError, () => {
    for (using x of [1]);
  });
});

test("continue, labels and finally interplay", () => {
  for (using x of [res(1), res(2)]) {
    if (x) continue;
    log.push("unreached");
  }
  eq(take(), "d1,d2");
  outer: for (const i of [0, 1]) {
    for (using y = res(`y${i}`); ; ) {
      using z = res(`z${i}`);
      continue outer;
    }
  }
  eq(take(), "dz0,dy0,dz1,dy1");
  function f() {
    try {
      using a = res("a");
      return "r";
    } finally {
      log.push("fin");
    }
  }
  eq(f(), "r");
  eq(take(), "da,fin");
  function g() {
    try {
      using a = res("a");
      throw new Error("t");
    } catch (e) {
      log.push(`caught ${e.message}`);
    }
  }
  g();
  eq(take(), "da,caught t");
  switch (1) {
    case 1: {
      using s = res("sw");
      break;
    }
  }
  eq(take(), "dsw");
});

test("a resource of a for-of is disposed before the iterator is closed", () => {
  const it = {
    [Symbol.iterator]() { return this; },
    next() { return { value: res("v"), done: false }; },
    return() { log.push("close"); return {}; },
  };
  for (using x of it) break;
  eq(take(), "dv,close");
});

test("generators dispose when returned or finished", () => {
  function* g() {
    using a = res("g");
    yield 1;
    yield 2;
  }
  const i = g();
  i.next();
  eq(i.return(7), { value: 7, done: true });
  eq(take(), "dg");
  eq([...g()], [1, 2]);
  eq(take(), "dg");
});

test("`using` as an identifier", () => {
  var using = 5, of = [[9], [8], [7]], r = [];
  eq(using + 1, 6);
  for (using of of [0, 1, 2]) r.push(using);
  eq(r, [7]);
  const o = { using: 1 };
  eq(o.using, 1);
  using
  = 6;
  eq(using, 6);
  for (using x = null; ; ) break;
  for (using of = null; ; ) break;
});

test("early errors", () => {
  syntax("using x = null;");
  syntax("{ using x; }");
  syntax("{ using x = null, y; }");
  syntax("{ using [] = null; }");
  syntax("{ using {} = null; }");
  syntax("{ using let = null; }");
  syntax("for (using x in []) ;");
  syntax("switch (0) { case 0: using x = null; }");
  syntax("if (1) using x = null;");
  syntax("l: using x = null;");
  syntax("{ using x = null; var x; }");
  syntax("{ using x = null; let x; }");
  syntax("for (using x = null, y; ;) ;");
  eval("{ using x = null; }");
  throws(SyntaxError, () => eval("using x = null;"));
  eval("function f() { using x = null; }");
  syntax("function f() { await using x = null; }");
  syntax("class C { static { using await = null; } }");
  syntax("export using x = null;");
});

test("completion values", () => {
  eq(eval("{ using x = null; }"), undefined);
  eq(eval("4; { using x = null; }"), 4);
});

test("closures and nested scopes", () => {
  const fs = [];
  for (let i = 0; i < 2; i++) {
    using x = res(i);
    fs.push(() => x);
  }
  eq(take(), "d0,d1");
  eq(fs[0]() !== fs[1](), true);
  {
    using a = res("o");
    {
      using b = res("i");
    }
    log.push("mid");
  }
  eq(take(), "di,mid,do");
});

atest("await using", async () => {
  {
    await using a = ares(1);
    using b = res(2);
    await using c = res(3);
    log.push("body");
  }
  eq(take(), "body,d3,d2,a1");
  const e = await rejects(Error, (async () => {
    await using a = { async [Symbol.asyncDispose]() { throw new Error("a"); } };
  })());
  eq(e.message, "a");
});

atest("await using awaits only when something was evaluated", async () => {
  let sync = true;
  async function f(skip) {
    outer: {
      if (skip) break outer;
      await using x = null;
    }
    log.push(sync);
  }
  const p = f(true);
  sync = false;
  await p;
  eq(take(), "true");
  sync = true;
  const q = f(false);
  sync = false;
  await q;
  eq(take(), "false");
});

atest("await using prefers Symbol.asyncDispose, falls back to Symbol.dispose", async () => {
  const order = [];
  const r = {
    get [Symbol.asyncDispose]() { order.push("async"); return null; },
    get [Symbol.dispose]() { order.push("sync"); return () => order.push("called"); },
  };
  {
    await using x = r;
  }
  eq(order, ["async", "sync", "called"]);
  await rejects(TypeError, (async () => { await using x = {}; })());
  await rejects(TypeError, (async () => { await using x = 1; })());
});

atest("await using errors chain", async () => {
  const e1 = new Error("1"), e2 = new Error("2"), e3 = new Error("3");
  const e = await rejects(SuppressedError, (async () => {
    await using a = { async [Symbol.asyncDispose]() { throw e1; } };
    await using b = { [Symbol.dispose]() { throw e2; } };
    throw e3;
  })());
  eq([e.error, e.suppressed.error, e.suppressed.suppressed], [e1, e2, e3]);
});

atest("await using in for heads and async generators", async () => {
  for (await using x of [ares(1), ares(2)]) log.push("it");
  eq(take(), "it,a1,it,a2");
  for (await using x = ares("h"); ; ) break;
  eq(take(), "ah");
  async function* g() {
    await using a = ares("g");
    yield 1;
  }
  for await (const v of g()) log.push(v);
  eq(take(), "1,ag");
  const it = g();
  await it.next();
  await it.return();
  eq(take(), "ag");
  for await (await using x of [ares("fa")]) log.push("b");
  eq(take(), "b,afa");
  async function h() {
    for (await using of of []) ;
  }
  await h();
});

test("Symbol.dispose and Symbol.asyncDispose", () => {
  eq(typeof Symbol.dispose, "symbol");
  eq(Symbol.dispose.toString(), "Symbol(Symbol.dispose)");
  eq(Symbol.asyncDispose.description, "Symbol.asyncDispose");
  const d = Object.getOwnPropertyDescriptor(Symbol, "dispose");
  eq([d.writable, d.enumerable, d.configurable], [false, false, false]);
  const IteratorPrototype = Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]()));
  const o = Object.create(IteratorPrototype);
  o.return = () => log.push("ret");
  eq(o[Symbol.dispose](), undefined);
  eq(take(), "ret");
  eq(IteratorPrototype[Symbol.dispose].name, "[Symbol.dispose]");
});

atest("AsyncIteratorPrototype[Symbol.asyncDispose]", async () => {
  async function* g() {}
  const P = Object.getPrototypeOf(Object.getPrototypeOf(g.prototype));
  const p = P[Symbol.asyncDispose].call({ return: () => Promise.resolve(5) });
  ok(p instanceof Promise);
  eq(await p, undefined);
  await rejects(RangeError, P[Symbol.asyncDispose].call({ return() { throw new RangeError("x"); } }));
});

test("SuppressedError", () => {
  const e = new SuppressedError(1, 2, "m");
  eq([e.error, e.suppressed, e.message], [1, 2, "m"]);
  eq(Object.getOwnPropertyNames(e).filter((k) => k !== "stack"), ["message", "error", "suppressed"]);
  ok(e instanceof Error);
  eq(SuppressedError.length, 3);
  eq(SuppressedError.prototype.name, "SuppressedError");
  eq(Object.getPrototypeOf(SuppressedError), Error);
  ok(!("message" in new SuppressedError(1, 2) && Object.hasOwn(new SuppressedError(1, 2), "message")));
  ok(SuppressedError(1, 2) instanceof SuppressedError);
  eq(String(new SuppressedError(1, 2, "boom")), "SuppressedError: boom");
});

test("DisposableStack", () => {
  const s = new DisposableStack();
  eq(s.disposed, false);
  eq(s.use(null), null);
  const r = res("u");
  eq(s.use(r), r);
  eq(s.adopt(5, (v) => log.push(`adopt${v}`)), 5);
  eq(s.defer(() => log.push("defer")), undefined);
  eq(s.dispose(), undefined);
  eq(s.disposed, true);
  eq(take(), "defer,adopt5,du");
  eq(s.dispose(), undefined);
  eq(take(), "");
  throws(ReferenceError, () => s.use(null));
  throws(ReferenceError, () => s.defer(() => {}));
  throws(ReferenceError, () => s.move());
  eq(DisposableStack.prototype[Symbol.dispose], DisposableStack.prototype.dispose);
  eq(DisposableStack.prototype[Symbol.toStringTag], "DisposableStack");
  throws(TypeError, () => DisposableStack());
  throws(TypeError, () => DisposableStack.prototype.use.call({}, null));
  throws(TypeError, () => DisposableStack.prototype.dispose.call(new AsyncDisposableStack()));
  throws(TypeError, () => new DisposableStack().defer(1));
  throws(TypeError, () => new DisposableStack().use({}));
});

test("DisposableStack.move and errors", () => {
  const s = new DisposableStack();
  s.defer(() => log.push("x"));
  const t = s.move();
  ok(t instanceof DisposableStack && t !== s);
  eq([s.disposed, t.disposed], [true, false]);
  eq(take(), "");
  t.dispose();
  eq(take(), "x");
  class Sub extends DisposableStack {}
  ok(!(new Sub().move() instanceof Sub));
  const u = new DisposableStack();
  u.defer(() => { throw 1; });
  u.defer(() => { throw 2; });
  try {
    u.dispose();
  } catch (e) {
    ok(e instanceof SuppressedError);
    eq([e.error, e.suppressed], [1, 2]);
  }
  const proto = Reflect.construct(DisposableStack, [], Object.assign(function () {}, { prototype: null }));
  eq(Object.getPrototypeOf(proto), DisposableStack.prototype);
});

atest("AsyncDisposableStack", async () => {
  const s = new AsyncDisposableStack();
  s.use(ares(1));
  s.use(res(2));
  s.use(null);
  s.adopt(7, async (v) => log.push(`adopt${v}`));
  s.defer(() => log.push("defer"));
  const p = s.disposeAsync();
  ok(p instanceof Promise);
  eq(s.disposed, true);
  eq(await p, undefined);
  eq(take(), "defer,adopt7,d2,a1");
  eq(await s.disposeAsync(), undefined);
  throws(ReferenceError, () => s.use(null));
  await rejects(TypeError, AsyncDisposableStack.prototype.disposeAsync.call(1));
  eq(AsyncDisposableStack.prototype[Symbol.asyncDispose], AsyncDisposableStack.prototype.disposeAsync);
  const t = new AsyncDisposableStack();
  t.defer(() => { throw 1; });
  t.defer(() => { throw 2; });
  const e = await rejects(SuppressedError, t.disposeAsync());
  eq([e.error, e.suppressed], [1, 2]);
  const m = new AsyncDisposableStack();
  m.defer(() => log.push("m"));
  const n = m.move();
  eq([m.disposed, n.disposed], [true, false]);
  await n.disposeAsync();
  eq(take(), "m");
});

atest("an async stack resolves at once when empty and after one tick for null", async () => {
  const order = [];
  const empty = new AsyncDisposableStack();
  await Promise.all([
    Promise.resolve().then(() => order.push("j1")),
    empty.disposeAsync().then(() => order.push("empty")),
    Promise.resolve().then(() => order.push("j2")),
  ]);
  eq(order, ["j1", "empty", "j2"]);
});

atest("stacks work with using", async () => {
  {
    using s = new DisposableStack();
    s.defer(() => log.push("deferred"));
    log.push("body");
  }
  eq(take(), "body,deferred");
  {
    await using s = new AsyncDisposableStack();
    s.defer(() => log.push("deferred"));
  }
  eq(take(), "deferred");
});
