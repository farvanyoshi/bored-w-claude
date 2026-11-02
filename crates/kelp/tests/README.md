# kelp's own tests

| Path | What it is |
|---|---|
| `js.rs` + `js/*.js` | the JavaScript suite. Each `js/<name>.js` is one Rust test, run in a fresh VM after `js/_harness.js`, then again under GC stress (collect every 97 allocations) |
| `js/_harness.js` | `test(name, fn)` (sync or async), `eq(actual, expected)` (deep, `Object.is` on leaves), `ok(cond, msg)`, `throws(Ctor, fn)` |
| `modules.rs` + `modules/` | ES modules. `modules/main.mjs` imports every form; its console output must match line by line, also under GC stress. Plus `script.js` (`import()` from a script), early-error and loader-less cases |

**Adding a JS test file:**
1. Create `js/<name>.js`.
2. Add `<name>` to the `js_tests!` list in `js.rs`. The
   `all_files_listed` test fails if you forget.

**Adding a module case:** add files under `modules/`, import them from
`main.mjs`, and extend `MAIN_EXPECTED` in `modules.rs`.

`cargo test --release -p kelp` runs these, the unit tests and the test262
runner's own tests.
