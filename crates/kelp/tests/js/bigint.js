// BigInt: literals, operators, conversions, the builtin, typed arrays.

test("literals and typeof", () => {
  eq([0n, 10n, 0xffn, 0o17n, 0b101n, 1_000n], [0n, 10n, 255n, 15n, 5n, 1000n]);
  eq(typeof 1n, "bigint");
  eq(typeof Object(1n), "object");
  eq(0x1234567890abcdef1234567890abcdefn.toString(16), "1234567890abcdef1234567890abcdef");
  eq({ 1n: "a" }["1"], "a");
  ok(!0n && !!1n && !!-1n, "truthiness");
  eq(String(-12345678901234567890123n), "-12345678901234567890123");
  eq(`${2n ** 70n}`, "1180591620717411303424");
});

test("arithmetic", () => {
  const a = 123456789012345678901234567890n;
  eq(a + 1n, 123456789012345678901234567891n);
  eq(a - a, 0n);
  eq(a * -a, -15241578753238836750495351562536198787501905199875019052100n);
  eq([7n / 2n, -7n / 2n, 7n % -2n, -7n % 2n], [3n, -3n, 1n, -1n]);
  eq([2n ** 0n, (-2n) ** 3n, 0n ** 0n], [1n, -8n, 1n]);
  eq(-(-5n), 5n);
  eq(Object.is(-0n, 0n), true);
  let x = 5n;
  x++;
  x += 2n;
  x *= 3n;
  eq([x, x--, x, --x], [24n, 24n, 23n, 22n]);
  throws(RangeError, () => 1n / 0n);
  throws(RangeError, () => 1n % 0n);
  throws(RangeError, () => 2n ** -1n);
  throws(RangeError, () => 2n ** 10000000n);
  throws(RangeError, () => 1n << 100000000n);
});

test("bitwise and shifts", () => {
  eq([-5n & 3n, -5n | 3n, -5n ^ 3n, ~5n, ~-1n], [3n, -5n, -8n, -6n, 0n]);
  eq([1n << 64n, -5n >> 1n, 5n >> 1n, 256n << -4n, -1n >> 1000n], [18446744073709551616n, -3n, 2n, 16n, -1n]);
  eq(5n >> (2n ** 64n), 0n);
  eq(0n << (2n ** 64n), 0n);
  throws(TypeError, () => 1n >>> 0n);
});

test("mixing types", () => {
  throws(TypeError, () => 1n + 1);
  throws(TypeError, () => 1 * 1n);
  throws(TypeError, () => 1n | 0);
  throws(TypeError, () => +1n);
  throws(TypeError, () => Math.abs(1n));
  eq(1n + "x", "1x");
  eq("x" + 2n, "x2");
  eq([1n == 1, 1n === 1, 1n == "1", 2n == "0x2", 1n == "1.0", 0n == "", 1n == true], [true, false, true, true, false, true, true]);
  eq([1n < 2, 2n > 1.5, 2n < 1.5, 1n < NaN, 1n >= NaN, 3n > -Infinity], [true, true, false, false, false, true]);
  eq(["10" > 9n, "x" < 1n, "x" >= 1n, 9007199254740993n > 9007199254740992], [true, false, false, true]);
  eq(Object(3n) + 1n, 4n);
  eq({ valueOf: () => 2n } * 3n, 6n);
});

test("BigInt()", () => {
  eq([BigInt(10), BigInt(-0), BigInt(true), BigInt("  0x10  "), BigInt(""), BigInt("-12")], [10n, 0n, 1n, 16n, 0n, -12n]);
  eq(BigInt(1e21), 1000000000000000000000n);
  eq(BigInt(Number.MAX_VALUE) > 10n ** 300n, true);
  throws(RangeError, () => BigInt(1.5));
  throws(RangeError, () => BigInt(NaN));
  throws(SyntaxError, () => BigInt("1.5"));
  throws(SyntaxError, () => BigInt("-0x1"));
  throws(SyntaxError, () => BigInt("1n"));
  throws(TypeError, () => BigInt(undefined));
  throws(TypeError, () => BigInt(Symbol()));
  throws(TypeError, () => new BigInt(1));
  eq([Number(2n ** 64n), Number(-1n), Number(9007199254740993n), Number(2n ** 1024n)], [18446744073709551616, -1, 9007199254740992, Infinity]);
  eq([parseInt("12n"), BigInt.length, BigInt.name], [12, 1, "BigInt"]);
});

test("asIntN and asUintN", () => {
  eq(BigInt.asUintN(8, 257n), 1n);
  eq(BigInt.asUintN(64, -1n), 18446744073709551615n);
  eq(BigInt.asIntN(64, 2n ** 63n), -(2n ** 63n));
  eq(BigInt.asIntN(8, 255n), -1n);
  eq(BigInt.asIntN(0, 5n), 0n);
  eq(BigInt.asIntN(2 ** 40, -3n), -3n);
  throws(RangeError, () => BigInt.asIntN(-1, 0n));
  throws(TypeError, () => BigInt.asUintN(8, 1));
});

test("prototype", () => {
  eq([(255n).toString(16), (-255n).toString(2), (10n).toString(), (35n).toString(36)], ["ff", "-11111111", "10", "z"]);
  throws(RangeError, () => (1n).toString(1));
  eq((12n).toLocaleString(), "12");
  eq(Object(5n).valueOf(), 5n);
  eq(Object.prototype.toString.call(1n), "[object BigInt]");
  throws(TypeError, () => BigInt.prototype.valueOf.call(1));
  eq(5n.constructor, BigInt);
});

test("collections and JSON", () => {
  const m = new Map([[1n, "a"]]);
  eq(m.get(1n), "a");
  ok(new Set([2n ** 80n]).has(2n ** 80n));
  ok([1n, 2n].includes(2n));
  eq([3n, 1n, 2n].indexOf(1n), 1);
  throws(TypeError, () => JSON.stringify({ a: 1n }));
  BigInt.prototype.toJSON = function () {
    return this.toString();
  };
  eq(JSON.stringify({ a: 1n }), '{"a":"1"}');
  delete BigInt.prototype.toJSON;
});

test("BigInt64Array and BigUint64Array", () => {
  const a = new BigInt64Array([1n, -1n, 2n ** 63n]);
  eq([...a], [1n, -1n, -(2n ** 63n)]);
  const u = new BigUint64Array(a.buffer);
  eq([...u], [1n, 2n ** 64n - 1n, 2n ** 63n]);
  eq(BigInt64Array.BYTES_PER_ELEMENT, 8);
  u[0] = -2n;
  eq(u[0], 2n ** 64n - 2n);
  throws(TypeError, () => (u[0] = 1));
  throws(TypeError, () => new BigInt64Array([1]));
  throws(TypeError, () => new BigInt64Array(new Uint8Array(1)));
  throws(TypeError, () => new Float64Array(a));
  throws(TypeError, () => a.set(new Int8Array(1)));
  eq(a[0], -2n, "a and u share a buffer");
  eq([...a.fill(7n, 1)], [-2n, 7n, 7n]);
  throws(TypeError, () => a.fill(1));
  eq([...a.map((x) => x * 2n)], [-4n, 14n, 14n]);
  eq([...new BigInt64Array([3n, -1n, 2n]).sort()], [-1n, 2n, 3n]);
  eq(a.join("-"), "-2-7-7");
  eq(a.indexOf(7n), 1);
  eq(a.indexOf(7), -1);
  ok(a.includes(-2n));
  eq([...a.with(0, 5n)], [5n, 7n, 7n]);
  eq([...BigUint64Array.from([1n, 2n])], [1n, 2n]);
  eq([...BigInt64Array.of(3n)], [3n]);
  eq(Object.prototype.toString.call(u), "[object BigUint64Array]");
});

test("DataView BigInt methods", () => {
  const d = new DataView(new ArrayBuffer(16));
  d.setBigInt64(0, -2n);
  eq(d.getBigInt64(0), -2n);
  eq(d.getBigUint64(0), 2n ** 64n - 2n);
  eq(d.getUint8(0), 255);
  d.setBigUint64(8, 0x0102030405060708n, true);
  eq(d.getUint8(8), 8);
  eq(d.getBigUint64(8, true), 0x0102030405060708n);
  eq(d.getBigInt64(8), 0x0807060504030201n);
  throws(TypeError, () => d.setBigInt64(0, 1));
  throws(RangeError, () => d.getBigInt64(9));
  eq([DataView.prototype.getBigInt64.length, DataView.prototype.setBigUint64.length], [1, 2]);
});

test("size limit", () => {
  throws(RangeError, () => BigInt("9".repeat(400000)));
  throws(SyntaxError, () => eval("9".repeat(400000) + "n"));
  throws(RangeError, () => (2n ** 600000n) * (2n ** 600000n));
  let x = 1n;
  throws(RangeError, () => {
    for (;;) x <<= 4096n;
  });
  eq(BigInt("0".repeat(1000) + "5"), 5n);
  const big = 3n ** 100000n;
  eq(BigInt(big.toString()), big);
  eq(BigInt("0x" + big.toString(16)), big);
});

test("with, Proxy and direct eval", () => {
  const o = { a: 10n, b: 1n };
  with (o) {
    a += b;
    b = a * 2n;
  }
  eq([o.a, o.b], [11n, 22n]);
  const p = new Proxy(
    { x: 5n },
    {
      get: (t, k, r) => (typeof t[k] === "bigint" ? t[k] * 2n : Reflect.get(t, k, r)),
      set: (t, k, v) => {
        t[k] = BigInt(v);
        return true;
      },
    },
  );
  p.y = 7;
  eq([p.x, p.y], [10n, 14n]);
  with (p) {
    eq(x + y, 24n);
  }
  eq(Reflect.apply(BigInt.prototype.toString, 255n, [16]), "ff");
  throws(TypeError, () => JSON.stringify(new Proxy({ v: 1n }, {})));
  throws(TypeError, () => BigInt64Array.prototype.fill.call(new Proxy(new BigInt64Array(1), {}), 1n));
  function f() {
    let n = 3n;
    eval("n **= 4n; var m = n + 1n");
    return [n, m];
  }
  eq(f(), [81n, 82n]);
  eq(eval("0x10n * 2n"), 32n);
  eq(new Function("return -(2n ** 64n)")(), -18446744073709551616n);
});
