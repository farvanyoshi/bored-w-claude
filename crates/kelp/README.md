# kelp: a JavaScript engine from scratch

Safe Rust (`#![forbid(unsafe_code)]`). The pipeline:

```
source → lexer → parser (AST) → compiler (scope analysis → stack bytecode) → VM (heap frames, GC'd arena)
```

Builtins that take callbacks are self-hosted in `src/prelude.js`.

```rust
let mut vm = kelp::Vm::new();
let v = vm.eval_script("[1, 2, 3].map(x => x * 2).join()", "example", true).unwrap();
assert_eq!(vm.display(&v), "2,4,6");
```

## Files

| File | Contents |
|---|---|
| `src/lexer.rs`, `src/parser.rs`, `src/ast.rs` | tokens (regex vs division, ASI), recursive-descent/Pratt parser, early errors; `parse` (scripts) and `parse_module` |
| `src/early.rs` | the early-error pass over the AST (redeclarations, labels, duplicate parameters and private names, `super`/`new.target` placement, class member rules, strict-mode targets) |
| `src/compiler.rs`, `src/bytecode.rs` | resolver (scopes, captured variables → heap `Env`s, module bindings, imports, object environments for `with` and sloppy `eval`) and code generator; `compile_program`, `compile_module`, `compile_eval` (eval code against a direct eval call site's `EvalSite`) |
| `src/vm.rs` | the VM: ops, calls (no Rust recursion for JS→JS), exceptions, generators/async, the `Host` hooks (console, time, modules, embedder data), GC roots; `Vm::stats()` returns the deterministic work counters (`Stats`: steps, collections, peak heap objects) that `cs-bench` gates on |
| `src/object.rs`, `src/value.rs`, `src/props.rs` | the heap and objects (`Kind`), values and UTF-16 strings (ropes), property access semantics |
| `src/builtins/intl.rs`, `src/intl.js`, `src/intl_data.txt`, `src/tzif.rs` | `Intl` (below): natives (collation, zones, tables), the formatters, locale data, time zone files |
| `src/conv.rs`, `src/numfmt.rs`, `src/iter.rs` | conversions and operators (ToNumeric, ToBigInt, the Number/BigInt operator rules in `numeric_op`), exact number ↔ string, iteration protocol |
| `src/promise.rs` | promises, microtask jobs, `await` support, NewPromiseCapability and species (`then`, `resolve`, `reject`, `withResolvers`) |
| `src/module.rs` | ES modules: records, loading through a host loader, linking (`export *` rules), namespaces, evaluation driver (TLA), `import()`, `import.meta`, `file_loader`, `run_module_file` |
| `src/regex.rs`, `src/regexp.rs` | the backtracking RegExp engine (explicit stack, step budget) and the RegExp/String protocol |
| `src/unicode_data.rs` | generated Unicode 17.0.0 tables behind `\p{…}` (`tools/gen_unicode.py`; don't edit by hand) |
| `src/bigint.rs` | arbitrary-precision integers behind BigInt: sign and 32-bit limbs, schoolbook multiplication, Knuth division, two's complement bitwise operators, `asIntN`/`asUintN`, correctly rounded Number conversion, radix parsing and divide-and-conquer formatting, the `MAX_BITS` size cap |
| `src/builtins/base64.rs` | `Uint8Array` base64 and hex: `fromBase64`/`fromHex`, `toBase64`/`toHex`, `setFromBase64`/`setFromHex` |
| `src/binary.rs` | binary data: ArrayBuffer storage (`Vec<u8>`, detach, resizable), typed array and DataView records, element encoding (clamping, Float32, Float16), canonical numeric index strings, the integer-indexed exotic behaviour `props.rs` calls |
| `src/builtins/*.rs` | Object, Function, Array, String, Number, BigInt, Boolean, Symbol, errors, Math, JSON, Date, Map/Set/Weak*, Reflect, ArrayBuffer, DataView, typed arrays, iterators, globals |
| `src/lean.rs` | drops the comments and indentation of the JavaScript files in the program while it is compiled |
| `src/prelude.rs`, `src/prelude.js` | the self-hosted standard library, including the `using` helpers, `DisposableStack` and `AsyncDisposableStack` |
| `src/stack.rs` | native stack guard: deep nesting becomes "Maximum call stack size exceeded", never an abort |
| `src/fxhash.rs` | fast hasher for internal maps |
| `src/bin/kelp.rs` | CLI: REPL, `file.js`, `main.mjs` / `--module`, `-e`, `--dump-ast`, `--dump-bytecode` |
| `src/bin/test262.rs` | the test262 runner (see [`test262/`](test262/)) |
| `tests/js.rs` + `tests/js/*.js` | the JS test suite; each file runs normally and under GC stress (see [`tests/`](tests/)) |
| `tests/modules.rs` + `tests/modules/` | a module graph covering every import/export form, also under GC stress |

## Language and deviations

**Supported:** ES2023 plus RegExp modifiers (`(?i:…)`, `(?-s:…)`), `Array.fromAsync`, `Promise.try`, `Error.isError`, `Math.sumPrecise`, `Uint8Array` base64/hex and `Map`/`WeakMap` `getOrInsert[Computed]`, including classes, generators, async/await, async
iteration, destructuring, optional chaining, RegExp, Map/Set/WeakRef,
Date, Reflect, **BigInt**, **ArrayBuffer** (resizable, `transfer`),
**iterator helpers** (`Iterator`, `Iterator.from`/`concat`, `map`/`filter`/`take`/`drop`/`flatMap`/`reduce`/…), **DataView** and the typed arrays (Int8 to Float64, Uint8Clamped, Float16,
BigInt64 and BigUint64), **ES modules**, the `with` statement, direct
and indirect `eval` with their full scoping rules (sloppy `var` hoisting
into the caller, Annex B included), and **explicit resource management**:
`using` and `await using` (blocks, function bodies, `for` and `for-of`
heads, module top level), `Symbol.dispose`/`Symbol.asyncDispose`,
`DisposableStack`, `AsyncDisposableStack` and `SuppressedError`.

**Documented deviations:**
- Proxy (with `Proxy.revocable`) and Reflect are complete (`builtins/proxy.rs`); no SharedArrayBuffer, Atomics or Temporal;
- `Intl` is partial and approximate (see below);
- a BigInt is at most 2^20 bits (`bigint::MAX_BITS`; V8 allows 2^30): past it is `RangeError: Maximum BigInt size exceeded`;
- an ArrayBuffer is at most 1 GiB (`binary::MAX_BUFFER_LEN`), and the embedder's `Vm::would_exceed` can lower that.

**Conformance:** 99.9% of runnable test262 files; see
[`test262/RESULTS.md`](test262/RESULTS.md). The improvement plan, ordered
by payoff, is in [HANDOFF.md §4.7](../../HANDOFF.md).

## `Intl`

`src/intl.js`, compiled on first use. Locales: en-US (the default), en-GB,
en-IN, de, fr, es, es-MX, it, pt-BR, nl, sv, pl, ru, tr, ja, ko, zh-CN and
zh-TW; other regions of those languages use the nearest, other languages
fall back to en-US (`PluralRules` also knows ar, he, hi, uk, cs, da and a
few more). `src/intl_data.txt` holds one JSON line per locale, parsed when
first asked for; `node tools/gen_intl.js` writes it from Node's ICU.
`timeZone` takes IANA names (from `/usr/share/zoneinfo`), UTC and fixed
offsets.

Still English or missing: units, currency names, eras and time zone names;
collation is root order plus the letters of sv, fi, da, nb, es, pl and tr
(no pinyin or kana order); no `DisplayNames`, `Locale`, `DurationFormat` or
`supportedValuesOf`; `formatRange` only joins the two ends.

`test262/intl402.txt` lists the 616 `intl402` files that pass; the gate and
CI require all of them.

## `using` declarations

`using x = v` / `await using x = v` are `const` bindings (`VarKind::Using`,
`AwaitUsing`; identifiers only, an initializer is required). The compiler
gives every statement list that declares one (`Gen::stmts`) and every
`for`/`for-of` head a hidden local that holds the scope's resource list
(`Ctl::Using`, like a `try`/`finally` entry):
- `UsingAdd` registers the value (the `Symbol.dispose` method is read once,
  `null` and `undefined` are skipped);
- every way out runs the disposal: falling off the end (`Dispose`), a throw
  (`DisposeErr`: dispose, then rethrow, chaining a `SuppressedError` when a
  disposer throws too), and `break`/`continue`/`return` (`unwind_to`);
- a generator's `return()` is a normal exit, not an error;
- in a scope with `await using`, `DisposeAsync`/`DisposeAsyncErr` return a
  promise that the compiler awaits, and skip the await when no async
  resource was added (a scope whose `await using` never ran doesn't await).

The three helpers (`addResource`, `disposeSync`, `disposeAsync`) are in
`prelude.js` and are registered with `setUsingHelpers`; the stacks share
them. Early errors: `using` is rejected at the top level of scripts and
eval code, in `switch` clauses, in `for-in`, without an initializer and
with patterns (`early.rs`, `parser.rs`: `using_kind`). Tests:
`tests/js/using.js`, `tests/modules/using.mjs`.

## Embedding rules

- **Entry points:** `eval_script`, `run_code`, `call`, `construct`,
  `run_jobs`, and the module API (table in HANDOFF.md §3.2).
- **GC:** collection only happens at safepoints with
  `native_depth <= 1`. Rust holding `ObjRef`s across calls at depth 0
  must root them (`persist`/`unpersist`, `temp_roots`).
- **Limits:** `vm.deadline` stops runaway code: it is checked every 1,024
  backward jumps, every 1,024 calls, and every 1,024 steps of a native
  that loops over a length the script chose (`Vm::tick`). Strings are limited
  to `MAX_STRING_LEN` (2^28 UTF-16 units); going past it throws
  `RangeError: Invalid string length`. A regular expression match gives up
  after 50,000,000 steps. Raise `kelp::stack::set_limit` on big-stack
  threads.

## Tests

```bash
cargo test --release -p kelp
KELP_GC_STRESS=1 cargo run -p kelp --bin kelp -- file.js   # the crate has two binaries: name one
cargo run --release -p kelp --bin test262 -- --root ~/tc39/test262 --baseline crates/kelp/test262/baseline.tsv
```
