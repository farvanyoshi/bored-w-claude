// String and Number methods, number formatting.

test("string methods", () => {
  eq(["abc".toUpperCase(), "ABC".toLowerCase(), " x ".trim(), " x ".trimStart(), " x ".trimEnd()], ["ABC", "abc", "x", "x ", " x"]);
  eq(["a-b-c".split("-"), "abc".split(""), "a,b".split(",", 1), "".split(","), "abc".split()], [["a", "b", "c"], ["a", "b", "c"], ["a"], [""], ["abc"]]);
  eq(["abc".at(-1), "x".padStart(3, "0"), "x".padEnd(4, "ab"), "ab".repeat(3)], ["c", "00x", "xaba", "ababab"]);
  eq(["aXbX".replace("X", "y"), "aXbX".replaceAll("X", "y"), "a1b2".replace("1", (m) => "[" + m + "]")], ["aybX", "ayby", "a[1]b2"]);
  eq("x-y".replace("-", "$&$&"), "x--y");
  eq("abc".replace("b", "$`$'"), "aacc");
  eq(["hello".slice(1, -1), "hello".substring(3, 1), "hello".substr(-3, 2)], ["ell", "el", "ll"]);
  eq(["hello".indexOf("l"), "hello".lastIndexOf("l"), "hello".includes("ell"), "hello".startsWith("he"), "hello".endsWith("lo")], [2, 3, true, true, true]);
  eq(["abc".charAt(1), "abc".charCodeAt(1), "abc"[1], "abc".charAt(9)], ["b", 98, "b", ""]);
  eq(["a".concat(1, [2]), String.fromCharCode(72, 105), String.fromCodePoint(128512)], ["a12", "Hi", "😀"]);
  eq(["😀".length, "😀".codePointAt(0), "😀".charCodeAt(0), [..."a😀"].length], [2, 128512, 55357, 2]);
  eq("b".localeCompare("a"), 1);
  eq("\ud800".isWellFormed(), false);
  eq("\ud800x".toWellFormed(), "�x");
  eq("café".normalize("NFC").length, 4);
});

test("string immutability and indexing", () => {
  const s = "abc";
  ok(s.length === 3);
  eq(Object.keys("ab"), ["0", "1"]);
  eq(Object.getOwnPropertyNames("ab"), ["0", "1", "length"]);
  const wrapped = new String("xy");
  eq([typeof wrapped, wrapped.length, wrapped[0], String(wrapped)], ["object", 2, "x", "xy"]);
});

test("long strings", () => {
  let s = "";
  for (let i = 0; i < 20000; i++) s += "ab";
  eq(s.length, 40000);
  eq(s.slice(39998), "ab");
  eq(s.indexOf("ba"), 1);
  let t = "";
  for (let i = 0; i < 5000; i++) t = i % 10 + t;
  eq(t.length, 5000);
  eq(t[0], "9");
  const parts = [];
  for (let i = 0; i < 100; i++) parts.push(i);
  eq(parts.join("").length, 190);
});

test("number to string", () => {
  eq([String(0.1 + 0.2), String(1e21), String(1e-7), String(123e-20), String(-1e-7), String(2 ** 53), String(1 / 3)], ["0.30000000000000004", "1e+21", "1e-7", "1.23e-18", "-1e-7", "9007199254740992", "0.3333333333333333"]);
  eq([(255).toString(16), (255).toString(2), (-255).toString(36), (0.5).toString(2), (3.75).toString(16)], ["ff", "11111111", "-73", "0.1", "3.c"]);
  eq([String(5e-324), String(1.7976931348623157e308), String(100), String(1e100)], ["5e-324", "1.7976931348623157e+308", "100", "1e+100"]);
});

test("toFixed, toPrecision, toExponential", () => {
  eq([(1.005).toFixed(2), (1e21).toFixed(2), (0).toFixed(2), (-1.5).toFixed(0), (123.456).toFixed(1), (0.000001).toFixed(7)], ["1.00", "1e+21", "0.00", "-2", "123.5", "0.0000010"]);
  eq([(123.456).toPrecision(4), (0.000123).toPrecision(2), (123456).toPrecision(2), (1.45).toPrecision(2), (0).toPrecision(3)], ["123.5", "0.00012", "1.2e+5", "1.4", "0.00"]);
  eq([(123456).toExponential(2), (0.00015).toExponential(1), (1).toExponential(), (-5.5).toExponential(0)], ["1.23e+5", "1.5e-4", "1e+0", "-6e+0"]);
});

test("Number statics", () => {
  eq([Number.isInteger(5.0), Number.isInteger(5.5), Number.isSafeInteger(2 ** 53), Number.isFinite("1"), Number.isNaN("x")], [true, false, false, false, false]);
  eq([Number.MAX_SAFE_INTEGER, Number.EPSILON > 0, Number.MIN_VALUE, Number.parseFloat === parseFloat], [9007199254740991, true, 5e-324, true]);
  eq(Number.parseInt("101", 2), 5);
  eq((25).toString(36), "p");
  eq(new Number(5) + 1, 6);
  eq(typeof new Number(5), "object");
  eq(Number.prototype.toString.call(7), "7");
  throws(TypeError, () => Number.prototype.toString.call("7"));
});

test("Boolean", () => {
  eq([Boolean(""), Boolean("0"), Boolean([]), Boolean(0), Boolean(NaN), !!document_like()], [false, true, true, false, false, false]);
  function document_like() {
    return null;
  }
  eq(new Boolean(false) ? "truthy" : "falsy", "truthy");
  eq(String(true), "true");
});

test("toLocaleString does not insert commas into exponents and matchAll checks this first", () => {
  eq((1e21).toLocaleString(), "1e+21");
  eq((-1e21).toLocaleString(), "-1e+21");
  let read = false;
  const rx = { get [Symbol.match]() { read = true; return true; } };
  let threw = false;
  try { String.prototype.matchAll.call(null, rx); } catch (e) { threw = e instanceof TypeError; }
  eq(threw, true);
  eq(read, false);
});
