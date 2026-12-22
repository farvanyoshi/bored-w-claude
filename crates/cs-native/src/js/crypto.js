// `crypto`: random numbers from the operating system. Compiled together
// with dom.js.

function installCrypto(N, D) {
  "use strict";
  const { illegal, domError } = D;
  const INTEGERS = [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array, BigInt64Array, BigUint64Array];

  class Crypto {
    constructor() { illegal(); }
    getRandomValues(array) {
      if (!ArrayBuffer.isView(array)) throw new TypeError("Failed to execute 'getRandomValues' on 'Crypto': parameter 1 is not of type 'ArrayBufferView'.");
      if (!INTEGERS.some((C) => array instanceof C)) throw domError("TypeMismatchError", "Failed to execute 'getRandomValues' on 'Crypto': The provided ArrayBufferView is not an integer array type");
      const { buffer, byteOffset, byteLength } = array;
      if (byteLength > 65536) throw domError("QuotaExceededError", "Failed to execute 'getRandomValues' on 'Crypto': The ArrayBufferView's byte length (" + byteLength + ") exceeds the number of bytes of entropy available via this API (65536)");
      new Uint8Array(buffer, byteOffset, byteLength).set(N.randomBytes(byteLength));
      return array;
    }
    randomUUID() {
      const b = N.randomBytes(16);
      b[6] = (b[6] & 0x0f) | 0x40;
      b[8] = (b[8] & 0x3f) | 0x80;
      const h = Array.from(b, (x) => (x + 256).toString(16).slice(1)).join("");
      return [h.slice(0, 8), h.slice(8, 12), h.slice(12, 16), h.slice(16, 20), h.slice(20)].join("-");
    }
  }
  return { Crypto, crypto: Object.create(Crypto.prototype) };
}
