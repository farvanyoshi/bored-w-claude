// Operators, typeof, equality, conversions.

test("arithmetic", () => {
  eq(1 + 2 * 3, 7);
  eq((1 + 2) * 3, 9);
  eq(7 % 3, 1);
  eq(-7 % 3, -1);
  eq(5.5 % 2, 1.5);
  eq(2 ** 10, 1024);
  eq((-2) ** 3, -8);
  eq(2 ** -1, 0.5);
  eq(2 ** 3 ** 2, 512);
  eq(1 / 0, Infinity);
  eq(-1 / 0, -Infinity);
  ok(Number.isNaN(0 / 0));
  eq(0.1 + 0.2, 0.30000000000000004);
  eq(-0 + 0, 0);
  ok(Object.is(-0 * 1, -0));
});

test("increment and compound assignment", () => {
  let a = 5;
  eq(a++, 5);
  eq(a, 6);
  eq(++a, 7);
  eq(a--, 7);
  eq(--a, 5);
  a += 10;
  a -= 3;
  a *= 2;
  a /= 4;
  eq(a, 6);
  a **= 2;
  a %= 7;
  eq(a, 1);
  let s = "x";
  s += 1;
  eq(s, "x1");
  const o = { n: 1 };
  o.n++;
  o["n"] += 5;
  eq(o.n, 7);
});

test("bitwise", () => {
  eq([5 & 3, 5 | 3, 5 ^ 3, ~5], [1, 7, 6, -6]);
  eq(1 << 31, -2147483648);
  eq(-1 >>> 28, 15);
  eq(-16 >> 2, -4);
  eq(2 ** 32 + 5 | 0, 5);
  eq(1.9 | 0, 1);
  eq(-1.9 | 0, -1);
  let b = 6;
  b &= 3;
  b |= 8;
  b ^= 1;
  b <<= 2;
  b >>= 1;
  b >>>= 1;
  eq(b, 11);
});

test("typeof", () => {
  eq(
    [typeof 1, typeof "", typeof true, typeof {}, typeof [], typeof null, typeof undefined, typeof (() => 1), typeof Symbol(), typeof class {}],
    ["number", "string", "boolean", "object", "object", "object", "undefined", "function", "symbol", "function"],
  );
  eq(typeof notDeclaredAnywhere, "undefined");
});

test("loose equality", () => {
  eq([null == undefined, 0 == "", "1" == 1, [] == false, NaN == NaN, null == 0, undefined == 0], [true, true, true, true, false, false, false]);
  eq(["0" == false, [1] == 1, [1, 2] == "1,2", ({}) == "[object Object]"], [true, true, true, true]);
  const o = { valueOf: () => 42 };
  ok(o == 42);
});

test("strict equality and SameValue", () => {
  ok(NaN !== NaN);
  ok(0 === -0);
  ok(Object.is(NaN, NaN));
  ok(!Object.is(0, -0));
  const a = {};
  ok(a === a);
  ok({} !== {});
  ok("ab" === "a" + "b");
});

test("relational", () => {
  eq(["a" < "b", "10" < "9", 10 < 9, null < 1, undefined < 1, "B" < "a"], [true, true, false, true, false, true]);
  eq([1 <= 1, 2 >= 3, "2" > 1, NaN < 1, NaN >= 1], [true, false, true, false, false]);
});

test("logical operators", () => {
  eq(0 || "x", "x");
  eq(1 && "x", "x");
  eq(null ?? "d", "d");
  eq(0 ?? "d", 0);
  eq("" ?? "d", "");
  eq(!0, true);
  eq(!!"s", true);
  let calls = 0;
  const f = () => ++calls;
  false && f();
  true || f();
  1 ?? f();
  eq(calls, 0);
});

test("logical assignment", () => {
  let a = null,
    b = 1,
    c = 0;
  a ??= 5;
  b &&= 7;
  c ||= 3;
  eq([a, b, c], [5, 7, 3]);
  const o = { x: 0 };
  o.x ||= 9;
  o.y ??= 2;
  eq(o, { x: 9, y: 2 });
});

test("conditional, comma, void", () => {
  eq(true ? 1 : 2, 1);
  eq(false ? 1 : null ? 2 : 3, 3);
  eq((1, 2, 3), 3);
  eq(void 0, undefined);
  eq(void "x", undefined);
});

test("in and delete", () => {
  const o = { a: 1, b: undefined };
  ok("a" in o);
  ok("b" in o);
  ok(!("c" in o));
  ok("toString" in o);
  ok(delete o.a);
  ok(!("a" in o));
  ok(delete o.nothing);
  const arr = [1, 2, 3];
  delete arr[1];
  eq(arr.length, 3);
  ok(!(1 in arr));
});

test("string conversion", () => {
  eq(String(null), "null");
  eq(String(undefined), "undefined");
  eq(String(123), "123");
  eq(String(-0), "0");
  eq(String([1, [2, 3]]), "1,2,3");
  eq(String({}), "[object Object]");
  eq(String(Symbol("q")), "Symbol(q)");
  eq("" + { toString: () => "T" }, "T");
  eq(`${{ toString: () => "T", valueOf: () => "V" }}`, "T");
  eq("" + { toString: () => "T", valueOf: () => "V" }, "V");
  throws(TypeError, () => "" + Symbol());
  throws(TypeError, () => `${Symbol()}`);
});

test("number conversion", () => {
  eq([Number(""), Number(" 12 "), Number("0x10"), Number("0b101"), Number("0o17"), Number("1e3"), Number([5]), Number(null), Number(true)], [0, 12, 16, 5, 15, 1000, 5, 0, 1]);
  ok(Number.isNaN(Number("abc")));
  ok(Number.isNaN(Number(undefined)));
  ok(Number.isNaN(Number({})));
  eq(+"  \n42\t", 42);
  eq(Number("-Infinity"), -Infinity);
  eq(-"5", -5);
});

test("ToPrimitive order", () => {
  const log = [];
  const o = {
    valueOf() {
      log.push("valueOf");
      return {};
    },
    toString() {
      log.push("toString");
      return "7";
    },
  };
  eq(o * 2, 14);
  eq(log, ["valueOf", "toString"]);
  const p = { [Symbol.toPrimitive]: (hint) => (hint === "number" ? 1 : hint === "string" ? "s" : "d") };
  eq([+p, `${p}`, p + ""], [1, "s", "d"]);
});

test("numeric separators and literals", () => {
  eq(1_000_000, 1000000);
  eq(0xff, 255);
  eq(0o777, 511);
  eq(0b1010, 10);
  eq(.5, 0.5);
  eq(5., 5);
  eq(1e-7, 0.0000001);
});

test("automatic semicolon insertion", () => {
  let a = 1
  let b = 2
  const f = () => {
    return
    42
  }
  eq(a + b, 3)
  eq(f(), undefined)
  let c = a
  ++b
  eq([c, b], [1, 3])
});

test("parenthesized optional chain member calls preserve this", () => {
  const obj = { v: 42, f() { return this.v; } };
  eq((obj?.f)(), 42);
  eq(((obj?.f))(), 42);
  eq((obj?.f)?.(), 42);
  const n = null;
  eq((n?.f)?.(), undefined);
  let threw = false;
  try { (n?.f)(); } catch (e) { threw = e instanceof TypeError; }
  eq(threw, true);
});
