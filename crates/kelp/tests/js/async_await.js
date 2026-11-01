// Promises, async functions and the microtask queue.

function ticks(n) {
  return (async () => {
    for (let i = 0; i < n; i++) await null;
  })();
}

test("async function result", async () => {
  async function af() {
    const v = await Promise.resolve(5);
    return v + 1;
  }
  const p = af();
  ok(p instanceof Promise);
  eq(await p, 6);
  eq(await (async () => 7)(), 7);
});

test("await non-promises and errors", async () => {
  eq(await 3, 3);
  try {
    await Promise.reject(new Error("boom"));
    ok(false, "unreachable");
  } catch (e) {
    eq(e.message, "boom");
  }
  async function thrower() {
    throw new TypeError("tt");
  }
  const r = await thrower().catch((e) => e.name);
  eq(r, "TypeError");
});

test("microtask order", async () => {
  const order = [];
  Promise.resolve()
    .then(() => order.push(1))
    .then(() => order.push(4));
  Promise.resolve().then(() => order.push(2));
  queueMicrotask(() => order.push(3));
  (async () => {
    order.push(0);
    await null;
    order.push("x");
  })();
  await ticks(10);
  eq(order, [0, 1, 2, 3, "x", 4]);
});

test("await takes one tick", async () => {
  const log = [];
  async function f() {
    log.push("f1");
    await undefined;
    log.push("f2");
  }
  f();
  Promise.resolve()
    .then(() => log.push("p1"))
    .then(() => log.push("p2"));
  log.push("sync");
  await ticks(5);
  eq(log, ["f1", "sync", "f2", "p1", "p2"]);
});

test("returning a promise from an async function takes three ticks", async () => {
  const log = [];
  async function r() {
    return Promise.resolve(1);
  }
  r().then(() => log.push("r"));
  Promise.resolve()
    .then(() => log.push("a"))
    .then(() => log.push("b"))
    .then(() => log.push("c"))
    .then(() => log.push("d"));
  await ticks(8);
  eq(log, ["a", "b", "r", "c", "d"]);
});

test("thenables", async () => {
  const log = [];
  const thenable = {
    then(res) {
      log.push("then called");
      res("T");
    },
  };
  const v = await thenable;
  eq([v, log], ["T", ["then called"]]);
  eq(await Promise.resolve(thenable), "T");
  const bad = {
    get then() {
      throw new Error("getter");
    },
  };
  const e = await Promise.resolve(bad).catch((x) => x.message);
  eq(e, "getter");
});

test("then chaining and pass-through", async () => {
  eq(await Promise.resolve(1).then().then(null, null).then((x) => x + 1), 2);
  eq(await Promise.reject(1).then((x) => "no").catch((x) => x + 1), 2);
  eq(await Promise.resolve(1).then(() => Promise.resolve(10)), 10);
  eq(await Promise.resolve(1).then(() => { throw 3; }).catch((x) => x), 3);
});

test("executor behaviour", async () => {
  const p = new Promise(() => {
    throw new Error("in executor");
  });
  eq(await p.catch((e) => e.message), "in executor");
  const q = new Promise((res, rej) => {
    res(1);
    rej(2);
    res(3);
  });
  eq(await q, 1);
  throws(TypeError, () => new Promise());
  throws(TypeError, () => Promise());
  const self = new Promise((res) => setTimeoutless(res));
  function setTimeoutless(res) {
    queueMicrotask(() => res(self));
  }
  const err = await self.catch((e) => e);
  ok(err instanceof TypeError);
});

test("Promise.resolve and withResolvers", async () => {
  const p = Promise.resolve(1);
  ok(Promise.resolve(p) === p);
  const { promise, resolve, reject } = Promise.withResolvers();
  resolve("done");
  eq(await promise, "done");
  eq(typeof reject, "function");
});

test("Promise.all", async () => {
  eq(await Promise.all([1, Promise.resolve(2), (async () => 3)()]), [1, 2, 3]);
  eq(await Promise.all([]), []);
  const r = await Promise.all([1, Promise.reject(new Error("no")), 3]).catch((e) => e.message);
  eq(r, "no");
  function* g() {
    yield Promise.resolve("g");
  }
  eq(await Promise.all(g()), ["g"]);
});

test("Promise.allSettled", async () => {
  eq(await Promise.allSettled([Promise.resolve(1), Promise.reject(2)]), [
    { status: "fulfilled", value: 1 },
    { status: "rejected", reason: 2 },
  ]);
});

test("Promise.any", async () => {
  eq(await Promise.any([Promise.reject(1), Promise.resolve(2), 3]), 2);
  const e = await Promise.any([Promise.reject(1), Promise.reject(2)]).catch((x) => x);
  ok(e instanceof AggregateError);
  eq(e.errors, [1, 2]);
  const empty = await Promise.any([]).catch((x) => x);
  ok(empty instanceof AggregateError);
});

test("Promise.race", async () => {
  const slow = (async () => {
    await ticks(3);
    return "slow";
  })();
  eq(await Promise.race([slow, Promise.resolve("fast")]), "fast");
  const r = await Promise.race([Promise.reject("r"), slow]).catch((x) => "caught " + x);
  eq(r, "caught r");
});

test("Promise.prototype.finally", async () => {
  const log = [];
  eq(await Promise.resolve(1).finally(() => log.push("f1")), 1);
  eq(await Promise.reject(2).finally(() => log.push("f2")).catch((x) => x), 2);
  eq(await Promise.resolve(1).finally(() => { throw 9; }).catch((x) => x), 9);
  eq(await Promise.resolve(1).finally(() => 5), 1);
  eq(log, ["f1", "f2"]);
});

test("async methods, arrows and classes", async () => {
  const o = {
    async m() {
      return this === o;
    },
  };
  class K {
    async get(x) {
      return (await x) * 2;
    }
    static async s() {
      return "static";
    }
  }
  const arrow = async (x) => x + 1;
  eq([await o.m(), await new K().get(Promise.resolve(4)), await K.s(), await arrow(1)], [true, 8, "static", 2]);
});

test("sequential and parallel awaits", async () => {
  const delay = async (v, n) => {
    await ticks(n);
    return v;
  };
  const out = [];
  for (const [v, n] of [["a", 3], ["b", 1]]) out.push(await delay(v, n));
  eq(out, ["a", "b"]);
  const both = await Promise.all([delay("x", 3), delay("y", 1)]);
  eq(both, ["x", "y"]);
});

test("await in control structures", async () => {
  let total = 0;
  for (let i = 0; i < 5; i++) {
    if ((await i) % 2) continue;
    total += await Promise.resolve(i);
  }
  eq(total, 6);
  let caught = null;
  try {
    for (const p of [Promise.resolve(1), Promise.reject(new Error("mid"))]) await p;
  } catch (e) {
    caught = e.message;
  } finally {
    total = -1;
  }
  eq([caught, total], ["mid", -1]);
  const r = await (async () => {
    try {
      return await Promise.reject("x");
    } catch (e) {
      return "handled " + e;
    }
  })();
  eq(r, "handled x");
});

test("async closures keep their scope", async () => {
  const fns = [];
  for (let i = 0; i < 3; i++) {
    fns.push(async () => {
      await null;
      return i;
    });
  }
  eq(await Promise.all(fns.map((f) => f())), [0, 1, 2]);
});
