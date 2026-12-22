// GlobalDeclarationInstantiation across scripts (indirect eval shares it).
let g1 = 1;
var g2 = 2;

test("function declarations replace configurable globals", () => {
  Object.defineProperty(globalThis, "conf", { configurable: true, value: 0 });
  (0, eval)("function conf() {}");
  eq(typeof conf, "function");
});

test("eval var can't shadow a global let", () => {
  throws(SyntaxError, () => (0, eval)("var fresh1; var g1;"));
  eq(typeof fresh1, "undefined");
});

test("with: var initializer assigns the binding found first", () => {
  const obj = { p: 1 };
  with (obj) {
    var p = delete obj.p;
  }
  eq([obj.p, p], [true, undefined]);
});
