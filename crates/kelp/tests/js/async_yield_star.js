// `yield*` in async generators: forwarding next/throw/return, awaiting the
// inner results, the async-from-sync wrapper, and closing.

function collect(g, n) {
  return (async () => {
    const out = [];
    for (let i = 0; i < n; i++) out.push(await g.next(i));
    return out;
  })();
}

test("next values go to the inner iterator, results are not re-awaited", async () => {
  const seen = [];
  const inner = {
    [Symbol.asyncIterator]() {
      return this;
    },
    next(v) {
      seen.push(v);
      return Promise.resolve({ value: Promise.resolve("p"), done: seen.length > 2 });
    },
  };
  async function* g() {
    return yield* inner;
  }
  const it = g();
  const a = await it.next("ignored");
  ok(a.value instanceof Promise, "yield* does not await the yielded value");
  eq(await a.value, "p");
  const b = await it.next("one");
  eq(await b.value, "p");
  const c = await it.next("two");
  eq(c.done, true);
  eq(seen, [undefined, "one", "two"]);
});

test("throw is forwarded to the inner throw()", async () => {
  const log = [];
  const inner = {
    [Symbol.asyncIterator]() {
      return this;
    },
    next() {
      return { value: "n", done: false };
    },
    throw(e) {
      log.push("throw " + e);
      return { value: "after", done: false };
    },
  };
  async function* g() {
    yield* inner;
  }
  const it = g();
  await it.next();
  eq(await it.throw("x"), { value: "after", done: false });
  eq(log, ["throw x"]);
});

test("a missing throw() closes the inner iterator and fails with a TypeError", async () => {
  const log = [];
  const inner = {
    [Symbol.asyncIterator]() {
      return this;
    },
    next() {
      return { value: 1, done: false };
    },
    return() {
      log.push("return");
      return {};
    },
  };
  async function* g() {
    yield* inner;
  }
  const it = g();
  await it.next();
  let err;
  try {
    await it.throw(new Error("boom"));
  } catch (e) {
    err = e;
  }
  ok(err instanceof TypeError, "TypeError");
  eq(log, ["return"]);
});

test("return is forwarded; its value is awaited first and a done result finishes", async () => {
  const log = [];
  const inner = {
    [Symbol.asyncIterator]() {
      return this;
    },
    next() {
      return { value: 1, done: false };
    },
    return(v) {
      log.push(v);
      return { value: "r:" + v, done: true };
    },
  };
  async function* g() {
    try {
      yield* inner;
    } finally {
      log.push("finally");
    }
  }
  const it = g();
  await it.next();
  eq(await it.return(Promise.resolve("v")), { value: "r:v", done: true });
  eq(log, ["v", "finally"]);
});

test("return without an inner return() awaits the value", async () => {
  const inner = {
    [Symbol.asyncIterator]() {
      return this;
    },
    next() {
      return { value: 1, done: false };
    },
  };
  async function* g() {
    yield* inner;
  }
  const it = g();
  await it.next();
  eq(await it.return(Promise.resolve(5)), { value: 5, done: true });
});

test("a return() that is not done keeps delegating", async () => {
  let n = 0;
  const inner = {
    [Symbol.asyncIterator]() {
      return this;
    },
    next() {
      return { value: "n", done: false };
    },
    return(v) {
      return { value: "again" + ++n, done: false };
    },
  };
  async function* g() {
    yield* inner;
  }
  const it = g();
  await it.next();
  eq(await it.return("x"), { value: "again1", done: false });
  eq(await it.return("y"), { value: "again2", done: false });
});

test("a rejected return value is thrown into the inner iterator", async () => {
  const log = [];
  const inner = {
    [Symbol.asyncIterator]() {
      return this;
    },
    next() {
      return { value: 1, done: false };
    },
    throw(e) {
      log.push("throw " + e);
      return { value: "recovered", done: true };
    },
  };
  async function* g() {
    const r = yield* inner;
    return r;
  }
  const it = g();
  await it.next();
  eq(await it.return(Promise.reject("no")), { value: "recovered", done: true });
  eq(log, ["throw no"]);
});

test("non-object results are TypeErrors", async () => {
  const inner = {
    [Symbol.asyncIterator]() {
      return this;
    },
    next() {
      return 1;
    },
  };
  async function* g() {
    yield* inner;
  }
  let err;
  try {
    await g().next();
  } catch (e) {
    err = e;
  }
  ok(err instanceof TypeError);
});

test("sync iterables: values are awaited, throw and return reach the sync iterator", async () => {
  const log = [];
  const sync = {
    [Symbol.iterator]() {
      return {
        next() {
          return { value: Promise.resolve("a"), done: false };
        },
        return(v) {
          log.push("return " + v);
          return { value: v, done: true };
        },
        throw(e) {
          log.push("throw " + e);
          return { value: "t", done: false };
        },
      };
    },
  };
  async function* g() {
    yield* sync;
  }
  const it = g();
  eq(await it.next(), { value: "a", done: false });
  eq(await it.throw("e"), { value: "t", done: false });
  eq(await it.return("r"), { value: "r", done: true });
  eq(log, ["throw e", "return r"]);
});

test("a rejected value from a sync iterator closes it", async () => {
  let closed = 0;
  const sync = {
    [Symbol.iterator]() {
      return {
        next() {
          return { value: Promise.reject("bad"), done: false };
        },
        return() {
          closed++;
          return {};
        },
      };
    },
  };
  async function* g() {
    yield* sync;
  }
  let err;
  try {
    await g().next();
  } catch (e) {
    err = e;
  }
  eq(err, "bad");
  eq(closed, 1);
});

test("a sync iterator without throw(): closed, then TypeError", async () => {
  let closed = 0;
  const sync = {
    [Symbol.iterator]() {
      return {
        next() {
          return { value: 1, done: false };
        },
        return() {
          closed++;
          return {};
        },
      };
    },
  };
  async function* g() {
    yield* sync;
  }
  const it = g();
  await it.next();
  let err;
  try {
    await it.throw("x");
  } catch (e) {
    err = e;
  }
  ok(err instanceof TypeError);
  eq(closed, 1);
});

test("return() on a suspended-start or finished generator awaits its value", async () => {
  async function* g() {
    yield 1;
  }
  eq(await g().return(Promise.resolve("ok")), { value: "ok", done: true });
  let err;
  try {
    await g().return(Promise.reject("nope"));
  } catch (e) {
    err = e;
  }
  eq(err, "nope");
  const done = g();
  await done.next();
  await done.next();
  eq(await done.return(Promise.resolve(3)), { value: 3, done: true });
});

test("return(v) at a yield awaits v; a rejection is thrown at the yield", async () => {
  async function* g() {
    try {
      yield 1;
    } catch (e) {
      yield "caught " + e;
    }
  }
  const a = g();
  await a.next();
  eq(await a.return(Promise.resolve("v")), { value: "v", done: true });
  const b = g();
  await b.next();
  eq(await b.return(Promise.reject("r")), { value: "caught r", done: false });
});

test("the async-from-sync wrapper is unreachable and AsyncGeneratorFunction links up", () => {
  const AGF = Object.getPrototypeOf(async function* () {}).constructor;
  eq(AGF.name, "AsyncGeneratorFunction");
  ok(AGF.prototype === Object.getPrototypeOf(async function* () {}));
  ok(AGF.prototype.prototype.constructor === AGF.prototype);
  const f = new AGF("a", "yield a * 2");
  return f(4)
    .next()
    .then((r) => eq(r, { value: 8, done: false }));
});

test("many queued requests during yield*", async () => {
  async function* inner() {
    for (let i = 0; i < 5; i++) yield i;
    return "end";
  }
  async function* outer() {
    return yield* inner();
  }
  const it = outer();
  const rs = await Promise.all([0, 1, 2, 3, 4, 5, 6].map(() => it.next()));
  eq(
    rs.map((r) => r.value),
    [0, 1, 2, 3, 4, "end", undefined],
  );
  eq(rs[5].done, true);
});
