// `using` and `await using` at the top level of a module: disposed in
// reverse order when the body finishes.
using a = { [Symbol.dispose]() { console.log("dispose a"); } };
await using b = { async [Symbol.asyncDispose]() { console.log("dispose b"); } };
using c = null;
console.log("body", a !== null, c);
