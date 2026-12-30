// WebAssembly JS API and MVP execution tests.

const HEADER = [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
const sec = (id, payload) => [id, payload.length, ...payload];
const mod = (...secs) => new Uint8Array([...HEADER, ...secs.flat()]);

test("validate rejects bad modules and accepts valid ones", () => {
  eq(WebAssembly.validate(new Uint8Array(HEADER)), true);
  eq(WebAssembly.validate(new Uint8Array([1, 2, 3, 4])), false);
  eq(WebAssembly.validate(new Uint8Array([...HEADER, 1, 5, 0xff, 0xff, 0xff, 0xff, 0x7f])), false);
  throws(WebAssembly.CompileError, () => new WebAssembly.Module(new Uint8Array([0, 0, 0, 0])));
});

test("basic add function and Module.exports/imports", () => {
  const bytes = mod(
    sec(1, [1, 0x60, 2, 0x7f, 0x7f, 1, 0x7f]),
    sec(3, [1, 0]),
    sec(7, [1, 3, 97, 100, 100, 0, 0]), // "add"
    sec(10, [1, 7, 0, 0x20, 0, 0x20, 1, 0x6a, 0x0b]),
  );
  const m = new WebAssembly.Module(bytes);
  eq(WebAssembly.Module.exports(m).length, 1);
  eq(WebAssembly.Module.exports(m)[0].name, "add");
  eq(WebAssembly.Module.exports(m)[0].kind, "function");
  eq(WebAssembly.Module.imports(m).length, 0);

  const inst = new WebAssembly.Instance(m);
  eq(inst.exports.add(20, 22), 42);
  eq(inst.exports.add(-5, 3), -2);
  eq(inst.exports.add(0x7fffffff, 1), -2147483648);
});

test("shared Memory buffer live sync and detach on grow", () => {
  const mem = new WebAssembly.Memory({ initial: 1, maximum: 2 });
  const storeBody = [0, 0x20, 0, 0x20, 1, 0x36, 2, 0, 0x0b];
  const loadBody = [0, 0x20, 0, 0x28, 2, 0, 0x0b];
  const bytes = mod(
    sec(1, [2, 0x60, 2, 0x7f, 0x7f, 0, 0x60, 1, 0x7f, 1, 0x7f]),
    sec(2, [1, 3, 101, 110, 118, 3, 109, 101, 109, 2, 0, 1]), // env.mem
    sec(3, [2, 0, 1]),
    sec(7, [2, 5, 115, 116, 111, 114, 101, 0, 0, 4, 108, 111, 97, 100, 0, 1]),
    sec(10, [2, storeBody.length, ...storeBody, loadBody.length, ...loadBody]),
  );
  const inst = new WebAssembly.Instance(new WebAssembly.Module(bytes), { env: { mem } });
  const u32 = new Uint32Array(mem.buffer);
  u32[0] = 0x12345678;
  eq(inst.exports.load(0), 0x12345678);
  inst.exports.store(4, 99);
  eq(u32[1], 99);

  const oldBuf = mem.buffer;
  eq(mem.grow(1), 1);
  eq(oldBuf.byteLength, 0); // detached
  eq(mem.buffer.byteLength, 131072);
  eq(new Uint32Array(mem.buffer)[1], 99);
  throws(RangeError, () => mem.grow(1));
});

test("host JS import callback", () => {
  const bytes = mod(
    sec(1, [1, 0x60, 1, 0x7f, 1, 0x7f]),
    sec(2, [1, 3, 101, 110, 118, 1, 102, 0, 0]), // env.f
    sec(3, [1, 0]),
    sec(7, [1, 1, 99, 0, 1]), // "c"
    sec(10, [1, 6, 0, 0x20, 0, 0x10, 0, 0x0b]),
  );
  const inst = new WebAssembly.Instance(new WebAssembly.Module(bytes), {
    env: { f: (x) => x * 3 + 1 },
  });
  eq(inst.exports.c(10), 31);
});

test("Table, Global, i64 BigInt, and RuntimeError traps", () => {
  const g = new WebAssembly.Global({ value: "i32", mutable: true }, 7);
  eq(g.value, 7);
  g.value = 12;
  eq(g.valueOf(), 12);

  const im = new WebAssembly.Global({ value: "i64", mutable: false }, 123456789012345n);
  eq(im.value, 123456789012345n);
  throws(TypeError, () => { im.value = 0n; });

  const t = new WebAssembly.Table({ initial: 2, maximum: 4, element: "funcref" });
  eq(t.length, 2);
  eq(t.get(0), null);
  eq(t.grow(1), 2);
  eq(t.length, 3);
  throws(RangeError, () => t.grow(2));

  // unreachable traps with RuntimeError
  const trapBytes = mod(
    sec(1, [1, 0x60, 0, 0]),
    sec(3, [1, 0]),
    sec(7, [1, 1, 116, 0, 0]),
    sec(10, [1, 3, 0, 0x00, 0x0b]),
  );
  const inst = new WebAssembly.Instance(new WebAssembly.Module(trapBytes));
  throws(WebAssembly.RuntimeError, () => inst.exports.t());
});

test("compile and instantiate promises", async () => {
  const bytes = mod(
    sec(1, [1, 0x60, 0, 1, 0x7f]),
    sec(3, [1, 0]),
    sec(7, [1, 1, 102, 0, 0]),
    sec(10, [1, 4, 0, 0x41, 9, 0x0b]),
  );
  const m = await WebAssembly.compile(bytes);
  const inst = await WebAssembly.instantiate(m);
  eq(inst.exports.f(), 9);
  const pair = await WebAssembly.instantiate(bytes);
  eq(pair.instance.exports.f(), 9);
  let rejected = false;
  try {
    await WebAssembly.compile(new Uint8Array([0, 1, 2]));
  } catch (e) {
    rejected = e instanceof WebAssembly.CompileError;
  }
  eq(rejected, true);
});

test("multi-value return and host import", () => {
  // type 0: (i32, i32) -> (i32, i32)
  // import env.pair: type 0
  // export swap(a, b) -> (b, a)
  // export call_pair(a, b) -> env.pair(a, b)
  const bytes = mod(
    sec(1, [1, 0x60, 2, 0x7f, 0x7f, 2, 0x7f, 0x7f]),
    sec(2, [1, 3, 101, 110, 118, 4, 112, 97, 105, 114, 0, 0]),
    sec(3, [2, 0, 0]),
    sec(
      7,
      [
        2,
        4, 115, 119, 97, 112, 0, 1,
        9, 99, 97, 108, 108, 95, 112, 97, 105, 114, 0, 2,
      ],
    ),
    sec(
      10,
      [
        2,
        6, 0, 0x20, 1, 0x20, 0, 0x0b,
        8, 0, 0x20, 0, 0x20, 1, 0x10, 0, 0x0b,
      ],
    ),
  );
  const inst = new WebAssembly.Instance(new WebAssembly.Module(bytes), {
    env: { pair: (a, b) => [a + 1, b + 2] },
  });
  const s = inst.exports.swap(3, 8);
  eq(Array.isArray(s), true);
  eq(s.length, 2);
  eq(s[0], 8);
  eq(s[1], 3);
  const p = inst.exports.call_pair(10, 20);
  eq(p[0], 11);
  eq(p[1], 22);
});

