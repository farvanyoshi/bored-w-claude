// The dynamic function constructors and Function.prototype.toString.
const GeneratorFunction = Object.getPrototypeOf(function* () {}).constructor;
const AsyncFunction = Object.getPrototypeOf(async () => {}).constructor;

test("generator and async constructors", () => {
  eq([GeneratorFunction.name, AsyncFunction.name], ["GeneratorFunction", "AsyncFunction"]);
  eq([...GeneratorFunction("a", "yield a; yield a + 1")(1)], [1, 2]);
  eq(Object.getPrototypeOf(AsyncFunction), Function);
  throws(SyntaxError, () => GeneratorFunction("x = yield", ""));
  throws(TypeError, () => new (GeneratorFunction())());
});

test("parameters and body are parsed separately", () => {
  throws(SyntaxError, () => Function("/*", "*/){"));
  throws(SyntaxError, () => Function("a){}, function(b", ""));
  throws(SyntaxError, () => Function("}), (function() {"));
  throws(ReferenceError, () => Function("return anonymous")());
});

test("new.target picks the prototype", () => {
  class F extends Function {}
  const f = new F("return 1");
  ok(f instanceof F);
  eq(f(), 1);
});

test("toString", () => {
  eq(String(Function("a", "b", "return a")), "function anonymous(a,b\n) {\nreturn a\n}");
  class C {
    static async *m() {}
  }
  eq(C.m.toString(), "async *m() {}");
});
