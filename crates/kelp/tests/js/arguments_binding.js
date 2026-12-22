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
