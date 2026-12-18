// Test harness for kelp's JavaScript test suite (loaded before each file).
//
//   test(name, fn)          run fn; a thrown error (or a rejected promise,
//                           for async fn) is a failure
//   eq(actual, expected)    deep equality (Object.is on leaves)
//   ok(cond, msg)           truthiness
//   throws(Ctor, fn)        fn must throw an instance of Ctor
const __results = { failures: [], pending: 0, count: 0 };

function __describe(e) {
  if (e && typeof e === "object" && typeof e.stack === "string") return e.stack;
  return String(e);
}

function test(name, fn) {
  __results.count++;
  try {
    const r = fn();
    if (r && typeof r.then === "function") {
      __results.pending++;
      r.then(
        () => {
          __results.pending--;
        },
        (e) => {
          __results.pending--;
          __results.failures.push(`${name}: ${__describe(e)}`);
        },
      );
    }
  } catch (e) {
    __results.failures.push(`${name}: ${__describe(e)}`);
  }
}

function show(v, depth = 0) {
  if (typeof v === "string") return JSON.stringify(v);
  if (typeof v === "symbol") return v.toString();
  if (typeof v === "bigint") return `${v}n`;
  if (typeof v === "function") return `[Function ${v.name}]`;
  if (Object.is(v, -0)) return "-0";
  if (v === null || typeof v !== "object") return String(v);
  if (depth > 3) return "…";
  if (Array.isArray(v)) {
    const items = [];
    for (let i = 0; i < v.length; i++) items.push(i in v ? show(v[i], depth + 1) : "<hole>");
    return `[${items.join(", ")}]`;
  }
  const keys = Object.keys(v);
  return `{${keys.map((k) => `${k}: ${show(v[k], depth + 1)}`).join(", ")}}`;
}

function same(a, b) {
  if (Object.is(a, b)) return true;
  if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  if (Array.isArray(a)) {
    if (a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) {
      if (i in a !== i in b || !same(a[i], b[i])) return false;
    }
    return true;
  }
  if (Object.getPrototypeOf(a) !== Object.getPrototypeOf(b)) return false;
  const ka = Object.keys(a);
  const kb = Object.keys(b);
  if (ka.length !== kb.length) return false;
  for (let i = 0; i < ka.length; i++) {
    if (ka[i] !== kb[i] || !same(a[ka[i]], b[kb[i]])) return false;
  }
  return true;
}

function eq(actual, expected, msg) {
  if (!same(actual, expected)) {
    throw new Error(`${msg ? msg + ": " : ""}got ${show(actual)}, expected ${show(expected)}`);
  }
}

function ok(cond, msg) {
  if (!cond) throw new Error(`not ok${msg ? ": " + msg : ""}`);
}

function throws(Ctor, fn, msg) {
  try {
    fn();
  } catch (e) {
    if (!(e instanceof Ctor)) {
      throw new Error(`${msg ? msg + ": " : ""}expected ${Ctor.name}, got ${__describe(e)}`);
    }
    return e;
  }
  throw new Error(`${msg ? msg + ": " : ""}expected ${Ctor.name} to be thrown`);
}

function __report() {
  const f = __results.failures.slice();
  if (__results.pending > 0) f.push(`${__results.pending} async test(s) never settled`);
  return f.join("\n");
}
