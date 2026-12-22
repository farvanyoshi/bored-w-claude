// a sibling of a module with top-level await does not wait for it
console.log("sync", globalThis.done);
