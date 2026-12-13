// ArrayBuffer and DataView (typed arrays are in typedarrays.js).

function bytes(buf) {
  const v = new DataView(buf);
  const out = [];
  for (let i = 0; i < v.byteLength; i++) out.push(v.getUint8(i));
  return out;
}

test("ArrayBuffer basics", () => {
  const b = new ArrayBuffer(8);
  eq([b.byteLength, b.maxByteLength, b.resizable, b.detached], [8, 8, false, false]);
  eq(Object.prototype.toString.call(b), "[object ArrayBuffer]");
  throws(TypeError, () => ArrayBuffer(1));
  throws(RangeError, () => new ArrayBuffer(-1));
  throws(RangeError, () => new ArrayBuffer(2 ** 53));
  throws(RangeError, () => new ArrayBuffer(2 ** 50));
  eq(new ArrayBuffer().byteLength, 0);
  eq(new ArrayBuffer("3").byteLength, 3);
  eq(new ArrayBuffer(2.9).byteLength, 2);
  ok(ArrayBuffer.isView(new DataView(b)));
  ok(!ArrayBuffer.isView(b));
  ok(!ArrayBuffer.isView([]));
  eq(ArrayBuffer[Symbol.species], ArrayBuffer);
  throws(TypeError, () => ArrayBuffer.prototype.slice.call({}));
  throws(TypeError, () => Object.getOwnPropertyDescriptor(ArrayBuffer.prototype, "byteLength").get.call([]));
  eq(Object.getOwnPropertyDescriptor(ArrayBuffer.prototype, "byteLength").set, undefined);
});

test("ArrayBuffer slice copies", () => {
  const b = new ArrayBuffer(8);
  const v = new DataView(b);
  for (let i = 0; i < 8; i++) v.setUint8(i, i + 1);
  const s = b.slice(2, -2);
  eq(bytes(s), [3, 4, 5, 6]);
  new DataView(s).setUint8(0, 99);
  eq(v.getUint8(2), 3, "slice copies");
  eq(b.slice(6, 2).byteLength, 0);
  eq(bytes(b.slice(-3)), [6, 7, 8]);
  eq(b.slice().byteLength, 8);
  class Sub extends ArrayBuffer {}
  ok(new Sub(4).slice(1) instanceof Sub);
  throws(TypeError, () => {
    const x = new ArrayBuffer(4);
    x.constructor = { [Symbol.species]: function () { return x; } };
    x.slice(1);
  });
});

test("resizable ArrayBuffer", () => {
  const b = new ArrayBuffer(4, { maxByteLength: 16 });
  eq([b.resizable, b.maxByteLength, b.byteLength], [true, 16, 4]);
  new DataView(b).setUint8(3, 7);
  b.resize(8);
  eq(bytes(b), [0, 0, 0, 7, 0, 0, 0, 0]);
  b.resize(2);
  eq(bytes(b), [0, 0]);
  b.resize(0);
  eq(b.byteLength, 0);
  throws(RangeError, () => b.resize(17));
  throws(RangeError, () => b.resize(-1));
  throws(TypeError, () => new ArrayBuffer(4).resize(2));
  throws(RangeError, () => new ArrayBuffer(8, { maxByteLength: 4 }));
  throws(RangeError, () => new ArrayBuffer(0, { maxByteLength: 2 ** 40 }));
  eq(new ArrayBuffer(4, { maxByteLength: undefined }).resizable, false);
  eq(new ArrayBuffer(4, 7).resizable, false);
});

test("transfer detaches", () => {
  const b = new ArrayBuffer(4, { maxByteLength: 16 });
  new DataView(b).setUint16(0, 0xabcd);
  const t = b.transfer();
  eq([b.detached, b.byteLength, b.maxByteLength, t.byteLength, t.resizable, t.maxByteLength], [true, 0, 0, 4, true, 16]);
  eq(bytes(t), [0xab, 0xcd, 0, 0]);
  throws(TypeError, () => b.slice());
  throws(TypeError, () => b.transfer());
  throws(TypeError, () => b.resize(1));
  const f = t.transferToFixedLength(6);
  eq([f.byteLength, f.resizable, t.detached], [6, false, true]);
  eq(bytes(f), [0xab, 0xcd, 0, 0, 0, 0]);
  eq(f.transfer(2).byteLength, 2);
  throws(RangeError, () => new ArrayBuffer(4, { maxByteLength: 8 }).transfer(9));
});

test("DataView endianness and types", () => {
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
  v.setFloat64(0, Math.PI);
  eq(v.getUint8(0), 0x40);
  v.setFloat16(0, 1.337);
  eq(v.getFloat16(0), 1.3369140625);
  v.setInt8(0, -1);
  eq([v.getInt8(0), v.getUint8(0)], [-1, 255]);
  v.setUint32(0, 0xdeadbeef);
  eq(v.getInt16(2), -16657);
  v.setUint8(0, 300);
  eq(v.getUint8(0), 44);
  v.setInt16(0, 70000);
  eq(v.getInt16(0), 4464);
  v.setFloat32(0, 16777217);
  eq(v.getFloat32(0), 16777216);
  eq(v.setUint8(0, 1), undefined);
  eq(v.getUint8("1"), v.getUint8(1));
});

test("DataView errors", () => {
  const b = new ArrayBuffer(16);
  const v = new DataView(b, 2, 12);
  throws(RangeError, () => v.getUint8(12));
  throws(RangeError, () => v.getUint32(9));
  throws(RangeError, () => v.getUint8(-1));
  throws(RangeError, () => v.setFloat64(5, 1));
  throws(TypeError, () => DataView.prototype.getUint8.call({}, 0));
  throws(TypeError, () => DataView(b));
  throws(TypeError, () => new DataView({}));
  throws(RangeError, () => new DataView(b, 17));
  throws(RangeError, () => new DataView(b, 4, 13));
  throws(RangeError, () => new DataView(b, -1));
  eq(new DataView(b, 4).byteLength, 12);
  eq(Object.prototype.toString.call(v), "[object DataView]");
  eq(DataView.prototype.getInt8.length + DataView.prototype.setInt8.length, 3);
  let got;
  v.setUint8(0, { valueOf() { got = true; return 1; } });
  ok(got);
});

test("DataView over a resizable or transferred buffer", () => {
  const b = new ArrayBuffer(8, { maxByteLength: 16 });
  const tracking = new DataView(b, 2);
  const fixed = new DataView(b, 2, 4);
  b.resize(12);
  eq([tracking.byteLength, fixed.byteLength], [10, 4]);
  b.resize(4);
  eq([tracking.byteLength, fixed.byteLength, fixed.byteOffset], [2, 0, 0]);
  throws(TypeError, () => fixed.getUint8(0));
  b.resize(8);
  eq([fixed.byteLength, fixed.byteOffset], [4, 2]);
  b.transfer();
  eq([tracking.byteLength, tracking.byteOffset], [0, 0]);
  throws(TypeError, () => tracking.getUint8(0));
  throws(TypeError, () => new DataView(b));
});
