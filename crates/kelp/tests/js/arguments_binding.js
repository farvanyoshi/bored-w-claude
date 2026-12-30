// A declaration named `arguments` and the arguments object.
test("body var keeps the object", () => {
  function f() {
    const t = typeof arguments;
    var arguments = 1;
    return [t, arguments];
  }
  eq(f(), ["object", 1]);
});

test("parameter expressions see the object, not the body's binding", () => {
  let a;
  (function (x = (a = arguments)) {
    function arguments() {}
    eq(typeof arguments, "function");
  })();
  eq(typeof a, "object");
  (function (x = (a = () => arguments)) {
    let arguments = 2;
    eq(arguments, 2);
  })(undefined);
  eq(typeof a(), "object");
});

test("arguments indexed reads invalidate on delete and defineProperty", () => {
  function unmapped() {
    "use strict";
    let s = 0;
    for (let i = 0; i < arguments.length; i++) s += arguments[i];
    eq(s, 6);
    delete arguments[1];
    eq(arguments[1], undefined);
    Object.defineProperty(arguments, "0", { get: () => 42 });
    eq(arguments[0], 42);
    eq(arguments[2], 3);
    arguments.extra = 9;
    eq(arguments[3], undefined);
  }
  unmapped(1, 2, 3);

  function mapped(a, b) {
    eq(arguments[0] + arguments[1], 3);
    a = 10;
    eq(arguments[0], 10);
    arguments[1] = 20;
    eq(b, 20);
    delete arguments[0];
    eq(arguments[0], undefined);
    eq(arguments[1], 20);
  }
  mapped(1, 2);

  // shared "length" property read site across plain object, array, and string wrapper
  const readLen = (o) => o.length;
  eq(readLen({ length: 7 }), 7);
  eq(readLen([1, 2, 3]), 3);
  eq(readLen(new String("abcd")), 4);
  eq(readLen({ foo: 1 }), undefined);
  eq(readLen([1, 2]), 2);
});
