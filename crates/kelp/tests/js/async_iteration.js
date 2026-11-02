// Async generators and for await.

test("async generator protocol", async () => {
  const log = [];
  async function* gen() {
    log.push("start");
    const x = yield 1;
    log.push("got " + x);
    await null;
    yield Promise.resolve(2);
    try {
      yield 3;
    } finally {
      log.push("cleanup");
    }
    return "end";
  }
  const g = gen();
  eq(Object.prototype.toString.call(g), "[object AsyncGenerator]");
  ok(g[Symbol.asyncIterator]() === g);
  eq(log, [], "nothing runs before next()");
  eq(await g.next(), { value: 1, done: false });
  eq(await g.next("hi"), { value: 2, done: false });
  eq(await g.next(), { value: 3, done: false });
  eq(await g.return("early"), { value: "early", done: true });
  eq(await g.next(), { value: undefined, done: true });
  eq(log, ["start", "got hi", "cleanup"]);
});

test("for await over async and sync iterables", async () => {
  async function* count(n) {
    for (let i = 0; i < n; i++) {
      await null;
      yield i;
    }
  }
  const seen = [];
  for await (const v of count(4)) seen.push(v);
  eq(seen, [0, 1, 2, 3]);
  const s2 = [];
  for await (const v of [Promise.resolve("a"), "b", Promise.resolve("c")]) s2.push(v);
  eq(s2, ["a", "b", "c"]);
  const custom = {
    [Symbol.asyncIterator]() {
      let i = 0;
      return { next: async () => ({ value: i, done: i++ >= 2 }) };
    },
  };
  const cs = [];
  for await (const v of custom) cs.push(v);
  eq(cs, [0, 1]);
});

test("break and errors close async iterators", async () => {
  const closed = [];
  async function* inf() {
    try {
      let i = 0;
      while (true) yield i++;
    } finally {
      closed.push("closed");
    }
  }
  for await (const v of inf()) {
    if (v === 2) break;
  }
  eq(closed, ["closed"]);
  try {
    for await (const v of inf()) throw new Error("stop");
  } catch (e) {
    eq(e.message, "stop");
  }
  eq(closed, ["closed", "closed"]);
  async function* bad() {
    yield 1;
    throw new Error("boom");
  }
  let caught = null;
  try {
    for await (const v of bad());
  } catch (e) {
    caught = e.message;
  }
  eq(caught, "boom");
});

test("yield* to async iterables and queued requests", async () => {
  async function* count(n) {
    for (let i = 0; i < n; i++) yield i;
  }
  async function* outer() {
    const r = yield* count(3);
    yield "after";
  }
  const o = [];
  for await (const v of outer()) o.push(v);
  eq(o, [0, 1, 2, "after"]);
  const g2 = count(3);
  const ps = [g2.next(), g2.next(), g2.next(), g2.next()];
  eq(await Promise.all(ps), [{ value: 0, done: false }, { value: 1, done: false }, { value: 2, done: false }, { value: undefined, done: true }]);
  async function* thrower() {
    yield 1;
  }
  const t = thrower();
  const e = await t.throw(new Error("before start")).catch((x) => x.message);
  eq(e, "before start");
  eq(await t.next(), { value: undefined, done: true });
});

test("async generator methods and classes", async () => {
  class K {
    async *items() {
      yield* [1, 2];
    }
  }
  const out = [];
  for await (const v of new K().items()) out.push(v);
  eq(out, [1, 2]);
  const obj = {
    async *[Symbol.asyncIterator]() {
      yield "x";
    },
  };
  const xs = [];
  for await (const v of obj) xs.push(v);
  eq(xs, ["x"]);
});
