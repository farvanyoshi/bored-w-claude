// ArrayBuffer, the typed arrays and DataView.

test("ArrayBuffer basics", () => {
  const b = new ArrayBuffer(8);
  eq([b.byteLength, b.maxByteLength, b.resizable, b.detached], [8, 8, false, false]);
  eq(Object.prototype.toString.call(b), "[object ArrayBuffer]");
  throws(TypeError, () => ArrayBuffer(1));
  throws(RangeError, () => new ArrayBuffer(-1));
  throws(RangeError, () => new ArrayBuffer(2 ** 53));
  eq(new ArrayBuffer().byteLength, 0);
  ok(ArrayBuffer.isView(new Uint8Array(1)));
  ok(ArrayBuffer.isView(new DataView(b)));
  ok(!ArrayBuffer.isView(b));
  ok(!ArrayBuffer.isView([]));
  const u = new Uint8Array(b);
  u.set([1, 2, 3, 4, 5, 6, 7, 8]);
  const s = b.slice(2, -2);
  eq([s.byteLength, ...new Uint8Array(s)], [4, 3, 4, 5, 6]);
  new Uint8Array(s)[0] = 99;
  eq(u[2], 3, "slice copies");
  eq(b.slice(6, 2).byteLength, 0);
});

test("resizable ArrayBuffer and transfer", () => {
  const b = new ArrayBuffer(4, { maxByteLength: 16 });
  eq([b.resizable, b.maxByteLength, b.byteLength], [true, 16, 4]);
  const all = new Uint8Array(b);
  const fixed = new Uint8Array(b, 0, 4);
  all.set([1, 2, 3, 4]);
  eq(all.length, 4);
  b.resize(8);
  eq([all.length, fixed.length, all[3], all[7]], [8, 4, 4, 0]);
  b.resize(2);
  eq([all.length, fixed.length, fixed.byteLength, fixed.byteOffset], [2, 0, 0, 0]);
  throws(TypeError, () => fixed.fill(0));
  throws(RangeError, () => b.resize(17));
  const t = b.transfer();
  eq([b.detached, b.byteLength, t.byteLength, t.resizable], [true, 0, 2, true]);
  eq(all.length, 0);
  throws(TypeError, () => b.slice());
  const f = t.transferToFixedLength(5);
  eq([f.byteLength, f.resizable, t.detached], [5, false, true]);
  throws(TypeError, () => new ArrayBuffer(4).resize(2));
});

test("typed array construction and indexing", () => {
  const a = new Uint8Array(4);
  eq([a.length, a.byteLength, a.byteOffset, a.BYTES_PER_ELEMENT, Uint8Array.BYTES_PER_ELEMENT], [4, 4, 0, 1, 1]);
  eq([...a], [0, 0, 0, 0]);
  a[0] = 257;
  a[1] = -1;
  a[2] = 3.9;
  a[3] = "12";
  eq([...a], [1, 255, 3, 12]);
  const i16 = new Int16Array([1, -2, 40000]);
  eq([...i16], [1, -2, -25536]);
  const u32 = new Uint32Array([-1, 2 ** 32 + 5]);
  eq([...u32], [4294967295, 5]);
  const i32 = new Int32Array([2 ** 31, NaN, Infinity]);
  eq([...i32], [-2147483648, 0, 0]);
  const i8 = Int8Array.of(127, 128, 255, -129);
  eq([...i8], [127, -128, -1, 127]);
  eq(new Uint8Array({ length: 2, 0: 5, 1: 6 }).join(), "5,6");
  eq(new Uint8Array(new Set([7, 8])).join(), "7,8");
  eq(Uint16Array.from([1, 2, 3], (x) => x * 2).join(), "2,4,6");
  ok(a instanceof Uint8Array);
  ok(Object.getPrototypeOf(Uint8Array) === Object.getPrototypeOf(Int8Array));
  const TA = Object.getPrototypeOf(Int8Array);
  throws(TypeError, () => TA());
  throws(TypeError, () => new TA());
  throws(TypeError, () => Uint8Array(1));
  throws(RangeError, () => new Uint8Array(-1));
  throws(RangeError, () => new Uint16Array(new ArrayBuffer(3)));
  throws(RangeError, () => new Uint16Array(new ArrayBuffer(4), 1));
  throws(RangeError, () => new Uint8Array(new ArrayBuffer(4), 5));
  eq(Object.prototype.toString.call(a), "[object Uint8Array]");
  eq(TA.prototype[Symbol.toStringTag], undefined);
  eq(Uint8Array.name + Uint8Array.length, "Uint8Array3");
});

test("clamping, rounding and floats", () => {
  const c = new Uint8ClampedArray([-5, 0, 0.5, 1.5, 2.5, 254.5, 255.5, 300, NaN, 3.5000001]);
  eq([...c], [0, 0, 0, 2, 2, 254, 255, 255, 0, 4]);
  const f = new Float32Array([1.1, 16777217, 1e40, -0]);
  eq([f[0], f[1], f[2]], [Math.fround(1.1), 16777216, Infinity]);
  ok(Object.is(f[3], -0));
  const d = new Float64Array([0.1, NaN]);
  eq([d[0]], [0.1]);
  ok(Number.isNaN(d[1]));
  const h = new Float16Array([1.337, 65504, 65520, 1e-8, 0.1]);
  eq([h[0], h[1], h[2], h[3], h[4]], [1.3369140625, 65504, Infinity, 0, 0.0999755859375]);
  eq(Math.f16round(1.337), 1.3369140625);
});

test("out-of-range access", () => {
  const a = new Uint8Array(2);
  a[2] = 9;
  a[-1] = 9;
  a[1.5] = 9;
  a["-0"] = 9;
  a.foo = 1;
  eq([a[2], a[-1], a[1.5], a["-0"], a[10], a.foo, a.length], [undefined, undefined, undefined, undefined, undefined, 1, 2]);
  ok(!(2 in a) && !("-0" in a) && !("1.5" in a) && 1 in a);
  Object.prototype[5] = "proto";
  eq(a[5], undefined, "no prototype lookup for numeric keys");
  delete Object.prototype[5];
  eq(Object.keys(a).join(), "0,1,foo");
  eq(delete a[2], true);
  eq(Reflect.deleteProperty(a, 0), false);
  throws(TypeError, () => {
    "use strict";
    delete a[0];
  });
  eq(Reflect.set(a, 5, 1), true);
  eq(Reflect.defineProperty(a, 5, { value: 1 }), false);
  eq(Reflect.defineProperty(a, 0, { value: 7 }), true);
  eq(a[0], 7);
  eq(Reflect.defineProperty(a, 0, { value: 7, writable: false }), false);
  eq(Reflect.defineProperty(a, 0, { get() {} }), false);
  const d = Object.getOwnPropertyDescriptor(a, 0);
  eq([d.value, d.writable, d.enumerable, d.configurable], [7, true, true, true]);
  eq(Object.getOwnPropertyDescriptor(a, 2), undefined);
  throws(TypeError, () => Object.freeze(a));
  Object.freeze(new Uint8Array(0));
  a[0] = { valueOf() { return 42; } };
  eq(a[0], 42);
});

test("subarray shares the buffer; slice copies", () => {
  const a = new Uint8Array([1, 2, 3, 4, 5, 6]);
  const s = a.subarray(1, 4);
  eq([s.length, s.byteOffset, s.buffer === a.buffer], [3, 1, true]);
  s[0] = 20;
  eq(a[1], 20);
  a[2] = 30;
  eq([...s], [20, 30, 4]);
  eq([...a.subarray(-2)], [5, 6]);
  eq(a.subarray(4, 2).length, 0);
  const c = a.slice(1, 3);
  c[0] = 0;
  eq([a[1], c.buffer === a.buffer, c.length], [20, false, 2]);
  const w = new Uint16Array(a.buffer, 2, 2);
  eq([w.length, w.byteOffset, w.byteLength], [2, 2, 4]);
});

test("TypedArray.prototype methods", () => {
  const a = new Int16Array([5, 1, 4, -3, 2]);
  eq([...a.map((x) => x * 2)], [10, 2, 8, -6, 4]);
  ok(a.map((x) => x) instanceof Int16Array);
  eq([...a.filter((x) => x > 1)], [5, 4, 2]);
  eq(a.reduce((x, y) => x + y), 9);
  eq(a.reduceRight((x, y) => x + "," + y), "2,-3,4,1,5");
  eq([a.indexOf(4), a.lastIndexOf(4), a.indexOf(9), a.includes(-3), a.includes(NaN)], [2, 2, -1, true, false]);
  eq(new Float32Array([NaN]).includes(NaN), true);
  eq(new Float32Array([NaN]).indexOf(NaN), -1);
  eq([a.find((x) => x < 0), a.findIndex((x) => x < 0), a.findLast((x) => x > 1), a.findLastIndex((x) => x > 1)], [-3, 3, 2, 4]);
  eq([a.every((x) => x > -9), a.some((x) => x > 4), a.at(-1), a.at(9)], [true, true, 2, undefined]);
  eq(a.join("-"), "5-1-4--3-2");
  eq(a.toString(), "5,1,4,-3,2");
  ok(a.toString === Array.prototype.toString);
  const seen = [];
  a.forEach((v, i, arr) => seen.push([v, i, arr === a]));
  eq(seen[1], [1, 1, true]);
  eq([...new Int16Array([1, 2, 3]).reverse()], [3, 2, 1]);
  eq([...new Int8Array([1, 2, 3, 4, 5]).copyWithin(0, 3)], [4, 5, 3, 4, 5]);
  eq([...new Int8Array(5).fill(7, 1, -1)], [0, 7, 7, 7, 0]);
  eq([...a.keys()], [0, 1, 2, 3, 4]);
  eq([...a.values()], [5, 1, 4, -3, 2]);
  eq([...a.entries()][1], [1, 1]);
  ok(a[Symbol.iterator] === a.values);
  eq([...a.toReversed()], [2, -3, 4, 1, 5]);
  eq([...a.with(0, 100)], [100, 1, 4, -3, 2]);
  throws(RangeError, () => a.with(9, 1));
  eq(a.toLocaleString(), "5,1,4,-3,2");
});

test("set", () => {
  const a = new Uint8Array(6);
  a.set([1, 2, 3]);
  a.set(new Uint8Array([9, 8]), 4);
  eq([...a], [1, 2, 3, 0, 9, 8]);
  a.set({ length: 1, 0: 77 }, 1);
  eq(a[1], 77);
  throws(RangeError, () => a.set([1, 2], 5));
  throws(RangeError, () => a.set([1], -1));
  // overlapping views of one buffer
  const b = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8]);
  b.set(b.subarray(0, 4), 2);
  eq([...b], [1, 2, 1, 2, 3, 4, 7, 8]);
  const f = new Float32Array(2);
  f.set(new Uint8Array([200, 7]));
  eq([...f], [200, 7]);
  const c = new Uint8ClampedArray(2);
  c.set(new Float64Array([300, -1]));
  eq([...c], [255, 0]);
});

test("sort", () => {
  eq([...new Float64Array([3, -0, 0, NaN, -Infinity, 10, 2]).sort()].map((x) => (Object.is(x, -0) ? "-0" : String(x))), ["-Infinity", "-0", "0", "2", "3", "10", "NaN"]);
  eq([...new Uint8Array([10, 9, 100, 1]).sort()], [1, 9, 10, 100]);
  eq([...new Int8Array([3, 1, 2]).sort((a, b) => b - a)], [3, 2, 1]);
  const stable = new Uint8Array([5, 3, 4, 1, 2]);
  const order = [];
  stable.sort((a, b) => { order.push(a); return (a % 2) - (b % 2); });
  eq([...stable], [4, 2, 5, 3, 1]);
  eq([...new Int8Array([3, 1, 2]).toSorted()], [1, 2, 3]);
  throws(TypeError, () => new Int8Array(2).sort("x"));
});

test("DataView", () => {
  const b = new ArrayBuffer(16);
  const v = new DataView(b, 2, 12);
  eq([v.byteLength, v.byteOffset, v.buffer === b], [12, 2, true]);
  v.setUint16(0, 0x1234);
  eq([v.getUint8(0), v.getUint8(1)], [0x12, 0x34]);
  v.setUint16(0, 0x1234, true);
  eq([v.getUint8(0), v.getUint8(1)], [0x34, 0x12]);
  eq([v.getUint16(0, true), v.getUint16(0, false)], [0x1234, 0x3412]);
  v.setInt32(4, -2, false);
  eq([v.getUint32(4), v.getUint32(4, true), v.getInt32(4)], [4294967294, 4278190079, -2]);
  v.setFloat32(0, 1.5);
  eq([v.getFloat32(0), v.getUint8(0), v.getUint8(1)], [1.5, 0x3f, 0xc0]);
  v.setFloat64(0, Math.PI, true);
  eq(v.getFloat64(0, true), Math.PI);
  v.setFloat16(0, 1.337);
  eq(v.getFloat16(0), 1.3369140625);
  v.setInt8(0, -1);
  eq([v.getInt8(0), v.getUint8(0)], [-1, 255]);
  v.setUint32(0, 0xdeadbeef);
  eq(v.getInt16(2), -16657);
  throws(RangeError, () => v.getUint8(12));
  throws(RangeError, () => v.getUint32(9));
  throws(RangeError, () => v.getUint8(-1));
  throws(TypeError, () => DataView.prototype.getUint8.call({}, 0));
  throws(TypeError, () => DataView(b));
  throws(TypeError, () => new DataView({}));
  throws(RangeError, () => new DataView(b, 17));
  throws(RangeError, () => new DataView(b, 4, 13));
  eq(new DataView(b, 4).byteLength, 12);
  eq(Object.prototype.toString.call(v), "[object DataView]");
  eq(v.setUint8(0, 1), undefined);
  const t = new DataView(new ArrayBuffer(8, { maxByteLength: 16 }));
  t.buffer.resize(12);
  eq(t.byteLength, 12);
});

test("typed arrays in other builtins", () => {
  const a = new Uint8Array([3, 1, 2]);
  eq(Array.from(a), [3, 1, 2]);
  eq(Array.prototype.slice.call(a, 1), [1, 2]);
  eq(JSON.stringify(a), '{"0":3,"1":1,"2":2}');
  eq(Object.entries(a), [["0", 3], ["1", 1], ["2", 2]]);
  eq([...Object.keys(new Float32Array(2))], ["0", "1"]);
  eq(Array.isArray(a), false);
  let n = 0;
  for (const x of a) n += x;
  eq(n, 6);
  for (const k in a) n += Number(k);
  eq(n, 9);
  const [p, q] = a;
  eq([p, q], [3, 1]);
  eq(Math.max(...a), 3);
});

test("species and subclassing", () => {
  class My extends Uint8Array {}
  const m = new My(4);
  ok(m.map((x) => x) instanceof My);
  ok(m.slice(1) instanceof My);
  ok(m.subarray(1) instanceof My);
  ok(m.filter(() => true) instanceof My);
  eq(My.BYTES_PER_ELEMENT, 1);
  ok(My.from([1, 2]) instanceof My);
  ok(My.of(1, 2) instanceof My);
  class Plain extends Uint8Array {
    static get [Symbol.species]() { return Uint8Array; }
  }
  const p = new Plain(2);
  ok(!(p.map((x) => x) instanceof Plain));
  eq(Object.getPrototypeOf(p.map((x) => x)), Uint8Array.prototype);
  eq(Uint8Array[Symbol.species], Uint8Array);
});

test("getters on the prototype", () => {
  const TA = Object.getPrototypeOf(Int8Array);
  const d = Object.getOwnPropertyDescriptor(TA.prototype, "length");
  ok(typeof d.get === "function" && d.set === undefined);
  throws(TypeError, () => d.get.call({}));
  throws(TypeError, () => d.get.call(new DataView(new ArrayBuffer(1))));
  eq(d.get.call(new Uint8Array(3)), 3);
  const tag = Object.getOwnPropertyDescriptor(TA.prototype, Symbol.toStringTag).get;
  eq([tag.call(new Float64Array(1)), tag.call({}), tag.call(3)], ["Float64Array", undefined, undefined]);
  eq(Uint8Array.prototype.constructor, Uint8Array);
  eq(Object.getPrototypeOf(Uint8Array.prototype), TA.prototype);
  eq(Uint8Array.prototype.BYTES_PER_ELEMENT, 1);
  eq(Object.hasOwn(Uint8Array.prototype, "length"), false);
});

test("detached buffers", () => {
  const b = new ArrayBuffer(8);
  const a = new Uint8Array(b);
  const t = b.transfer();
  eq([a.length, a.byteLength, a.byteOffset, a[0]], [0, 0, 0, undefined]);
  a[0] = 1;
  throws(TypeError, () => a.fill(1));
  throws(TypeError, () => new Uint8Array(b));
  throws(TypeError, () => new DataView(b));
  eq(t.byteLength, 8);
});

test("view over a buffer is live", () => {
  const b = new ArrayBuffer(4);
  const u8 = new Uint8Array(b);
  const u32 = new Uint32Array(b);
  u32[0] = 0x01020304;
  eq([...u8], [4, 3, 2, 1]);
  const f = new Float64Array(new ArrayBuffer(8));
  f[0] = 1;
  eq([...new Uint8Array(f.buffer)], [0, 0, 0, 0, 0, 0, 0xf0, 0x3f]);
  const big = new Uint8Array(1 << 20);
  big[(1 << 20) - 1] = 5;
  eq(big.at(-1), 5);
});
