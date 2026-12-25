# JavaScript Engine Comparison: kelp vs. QuickJS vs. V8

Comparison of **kelp** (`crates/kelp`), **QuickJS** (`bellard.org/quickjs`, `2026-06-04`), and **V8** (`d8` `15.6.75`) on ECMAScript conformance (`test262`), benchmark speed (`bench/js/`), binary size, peak memory, integration effort, and security posture.

## Recommendation

**Do not add QuickJS (or `rquickjs`) as an optional JavaScript engine in cellsurf.**

While QuickJS `2026-06-04` is genuinely smaller (`1.02 MiB` stripped vs. `kelp`'s `3.02 MiB`), faster to start (`2.95 ms` vs. `19.95 ms`), lighter on peak RSS (`1.71 MiB` vs. `6.86 MiB` empty), and **2.71×** faster on `bench/js/` at `6797ff0` (geometric mean, `1.33×–5.12×` wall-clock; later PR #128 / `73cccc6` narrowed the gap to `2.54×` vs. `3.03×` on Claude's rerun), the tradeoffs weigh against integrating it:

1. **Small conformance gain — and worse coverage on newer syntax.** On kelp's official `test262` runner (`48,882` files), QuickJS `2026-06-04` passes **87.66%** (`42,850`; `42,835` on Claude's machine) vs. kelp's **86.52%** (`42,295`) — a gap of **555 files (+1.14 pp)**, or **96.79%** vs. **95.54%** without `Temporal` (`0/4,613` on both). Running the `6,537` skipped files via the standalone CLI raises kelp's zero-skip count to `87.10%` (`42,576`, `"+274 files"`), but **241** of those `281` extra passes are `negative: phase: parse` tests that pass only because the syntax is unimplemented (`+1` other negative test and `+39` non-negative tests), so the official runner's **555-file** gap (`86.52%` vs. `87.66%`) is the authoritative comparison. Excluding `Atomics` and `SharedArrayBuffer` (which kelp omits by design), **kelp passes 527 tests on the official runner (530 zero-skip) that QuickJS `2026-06-04` fails** (including `Array.fromAsync` 95/95, `DisposableStack` 92/93, `AsyncDisposableStack` 103/104, and `using`/`await using`) vs. 421 the other way.
2. **Material security regression for untrusted web content.** `crates/kelp/src/` is 45,696 lines of pure safe Rust (`0` `unsafe` blocks). Embedding QuickJS (or `quickjs-ng` via `rquickjs`) introduces a C engine that runs untrusted page scripts in-process, where memory-corruption bugs become full host code execution. Both Bellard's QuickJS and `rquickjs-sys` / `quickjs-ng` have serious recent advisories — including **RUSTSEC-2026-0709** (issued 2026-12-22 for `rquickjs-sys < 0.15.0`, covering multiple UAF/OOB bugs in its vendored `quickjs-ng` snapshot; the advisory states *bugs of this class* were actively exploited in the wild in December 2026 for host native code execution, while the specific bug used is unknown) and **CVE-2026-88378** (heap OOB write in Bellard's QuickJS bytecode reader, which requires attacker-supplied serialized bytecode so ordinary page scripts alone do not reach it).
3. **Conflicts with repository policy.** `CONTRIBUTING.md` restricts external dependencies to `libc`, `rustls`, and `cef`, and requires zero `unsafe` in kelp. Adding `rquickjs` violates both rules.
4. **High integration and dual-maintenance cost.** `crates/cs-native/src/js/` spans **27,269 lines**: the `12,504` lines of self-hosted JS bindings are largely reusable, but **14,765 lines of Rust** (`11,352` in `src/js/*.rs` + `3,413` in `src/js/canvas/*.rs`) are tightly coupled to kelp's `Vm`, `ObjRef`, `Kind::Host`, GC rooting, `HostState` lending, deadline metering, and `catch_unwind` containment. Supporting two engines doubles binding, fuzzing, and security-review effort.

**Suggested path instead:** Keep kelp as the native engine (and Chromium/CEF via `cs-cef` for maximum compatibility). If JS throughput becomes a real bottleneck in cellsurf, invest engineering time in optimizing kelp (startup object count/time, array sort, string/JSON hot paths, bytecode dispatch) where every win keeps the single safe-Rust backend intact.

---

## Test Environment and Versions

| Item | Value |
|---|---|
| Repository commit | `6797ff031681c16141127be2b5ec0e2bff04636e` (`main` at baseline measurement; speed also re-checked on another machine at `42372bc` after PR #128 / `73cccc6` and `opt-level = 2`) |
| `tc39/test262` commit | `91c70759363c46557b694792bf34a2551a7af5ba` |
| OS / Kernel | Linux `6.18.65` `x86_64` GNU/Linux (Ubuntu 24.04) |
| CPU | 4 × `Intel(R) Xeon(R) CPU @ 2.30GHz` (4 cores, 1 thread/core) |
| RAM / Swap | 15 GiB RAM / 8.0 GiB Swap |
| Rust / Cargo | `rustc 1.97.0 (2d8144b78 2026-07-07)` / `cargo 1.97.0 (c980f4866 2026-06-30)` |
| C compiler | `gcc (Ubuntu 13.3.0-6ubuntu2~24.04.1) 13.3.0` |
| Python | `Python 3.12.16` |
| kelp build | `cargo build --release -p kelp --bins` (`opt-level = 3`, `codegen-units = 1`, `debug = 1` at `6797ff0`; `main` subsequently switched `[profile.release]` to `opt-level = 2`) |
| QuickJS version | `2026-06-04` (`https://bellard.org/quickjs/quickjs-2026-06-04.tar.xz`, SHA-256 `b376e839b322978313d929fd20663b11ba58b75df5a46c126dd19ea2fa70ad2a`), built with default `Makefile` flags (`gcc -O2 -fwrapv`) |
| V8 (`d8`) version | `15.6.75` (`https://storage.googleapis.com/chromium-v8/official/canary/v8-linux64-rel-15.6.75.zip`, SHA-256 `9c544527df8a5cf8ead040dcf0b3a3f16e10f3833f4005e41847f63febc36b80`) |
| Date measured | 2026-12-25 |

---

## 1. Correctness (`test262` at `91c70759`)

Suite scope matches `crates/kelp/src/bin/test262.rs`: `test/harness`, `test/built-ins`, `test/language`, and `test/annexB`, excluding `*_FIXTURE.js` helper modules (**48,882 files total**, of which **4,613** have `Temporal` in their path and **389** are under `test/built-ins/Atomics/`). `intl402` and `staging` are outside those four directories and were not run.

### Overall Results (All 48,882 Files)

| Engine | Pass | Fail | Skip | Timeout | Crash | Pass Rate (48,882) | Without `Temporal` (44,269) |
|---|---:|---:|---:|---:|---:|---:|---:|
| **kelp** (official runner, skips counted as fail) | **42,295** | 50 | 6,537 | 0 | 0 | **86.52%** | **95.54%** (42,295) |
| **kelp** (zero-skip; skipped files executed via CLI) | 42,576 | 6,306 | 0 | 0 | 0 | 87.10% | 96.18% (42,576) |
| **QuickJS `2026-06-04`** (zero-skip, `mode=both`) | **42,850** | 6,032 | 0 | 0 | 0 | **87.66%** | **96.79%** (42,850) |
| **V8 `d8` `15.6.75`** (excl. `Atomics`, 48,493 files) | **47,504** | 989 | 0 | 0 | 0 | 97.96%* | 97.75% (42,891 / 43,880)* |
| **V8 `d8` `15.6.75`** (`Atomics` only, 389 files, 2 s limit) | 269 | 11 | 0 | 109 | 0 | 69.15% | — |
| **V8 `d8` `15.6.75`** (combined, all 48,882 files) | **47,773** | 1,000 | 0 | 109 | 0 | **97.73%** | **97.49%** (43,160) |

\* Out of 48,493 non-`Atomics` files (43,880 non-`Atomics`, non-`Temporal` files). On the authoritative official runner, kelp trails QuickJS by **555 files** (`42,295` vs. `42,850`, `86.52%` vs. `87.66%`); see Methodology Caveats below for why the zero-skip CLI pass adds 281 passes.

### Per-Directory Breakdown (Zero Skips)

| Directory | Files | kelp (official) | kelp (zero-skip) | QuickJS `2026-06-04` | V8 `d8` `15.6.75` |
|---|---:|---:|---:|---:|---:|
| `annexB` | 1,086 | 1,041 (95.86%) | 1,051 (96.78%) | 1,053 (96.96%) | 1,034 (95.21%) |
| `built-ins` | 23,852 | 17,925 (75.15%) | 17,950 (75.26%) | 18,318 (76.80%) | 23,397 (98.09%)† |
| `harness` | 116 | 113 (97.41%) | 113 (97.41%) | 116 (100.00%) | 116 (100.00%) |
| `language` | 23,828 | 23,216 (97.43%) | **23,462 (98.46%)** | 23,363 (98.05%) | 23,226 (97.47%) |
| `Temporal` subset | 4,613 | 0 (0.00%) | 0 (0.00%) | 0 (0.00%) | **4,613 (100.00%)** |
| `built-ins/Atomics` | 389 | — (skipped) | 0 (0.00%) | 279 (71.72%) | 269 (69.15%, 109 timeouts) |

† Includes `Atomics` (`269/389` pass, `11` fail, `109` timeout). Excluding `Atomics`, V8 `built-ins` is `23,128 / 23,463` (**98.57%**).

### Verification Against Early Numbers

| Metric | Early estimate | Measured here | Match / Explanation |
|---|---:|---:|---|
| kelp (all 48,882) | 87.1% | **86.52%** official (42,295) / 87.10% zero-skip (42,576) | Official runner skips 6,537 → 86.52%; CLI zero-skip adds 281 passes (241 parse-negative) |
| kelp (no `Temporal`) | 96.2% | **95.54%** official / 96.18% zero-skip | `42,295` or `42,576 / 44,269` |
| QuickJS (all 48,882) | 87.5% | **87.66%** (42,850) | +0.16 pp (`42,835` on Claude's machine) |
| QuickJS (no `Temporal`) | 96.6% | **96.79%** (42,850 / 44,269) | +0.19 pp |
| V8 `built-ins` | not run | **98.57%** excl. `Atomics` (23,128 / 23,463) | Run in full, including `Temporal` 4,613/4,613 (100%) |
| V8 `Atomics` | can hang | 269 pass, 11 fail, **109 timeout** (2 s limit) | Confirmed; reported separately |

### Head-to-Head: kelp vs. QuickJS `2026-06-04`

Out of all 48,882 files (zero-skip runs):
- **Both pass:** 42,046
- **Only kelp passes:** **530** (zero-skip) / **527** (official runner, per Claude's verification)
- **Only QuickJS passes:** **804** (`42,835` total QuickJS passes on Claude's machine vs. `42,850` here)

Notable differences:

| Area | kelp | QuickJS `2026-06-04` |
|---|---:|---:|
| `built-ins/Array/fromAsync` | **95 / 95** | 0 / 95 |
| `built-ins/AsyncDisposableStack` | **103 / 104** | 0 / 104 |
| `built-ins/DisposableStack` | **92 / 93** | 0 / 93 |
| `language/statements` (`using`, `await using`, etc.) | **+124 kelp-only** | — |
| `built-ins/SuppressedError` | **+21 kelp-only** | — |
| `built-ins/Atomics` | 0 / 389 (omitted) | **279 / 389** |
| `built-ins/SharedArrayBuffer` | 0 (omitted) | **+104 qjs-only** |
| `built-ins/TypedArrayConstructors` | — | **+78 qjs-only** |
| `built-ins/DataView` | — | **+40 qjs-only** |
| `built-ins/Proxy` | — | **+37 qjs-only** |
| `built-ins/Function` (e.g. `caller`) | — | **+35 qjs-only** |
| `built-ins/JSON` (`json-parse-with-source`) | — | **+23 qjs-only** |

Outside `Atomics` and `SharedArrayBuffer` (383 qjs-only passes), **kelp passes more tests than QuickJS `2026-06-04` (527 on the official runner / 530 zero-skip vs. 421)**.

QuickJS's top failure directories (6,032 total failures): `built-ins/Temporal` (4,605), `built-ins/Iterator` (232), `language/expressions` (192), `language/statements` (155), `built-ins/Atomics` (110), `built-ins/AsyncDisposableStack` (104), `language/import` (104), `built-ins/Array` (95), `built-ins/DisposableStack` (93), `built-ins/Promise` (89), `built-ins/ShadowRealm` (64).

### Key Takeaways on `Temporal`, `Atomics`, and `SharedArrayBuffer`

- **`Temporal` (4,613 files, ~9.4% of suite):** Both kelp and QuickJS `2026-06-04` are `0/4,613`; V8 `d8` `15.6.75` passes `4,613/4,613` (`100.00%`). `Temporal` alone accounts for nearly the entire headline gap between kelp/QuickJS and V8. Without `Temporal`, kelp (`95.54%` official / `96.18%` zero-skip) is within **1.31–1.95 pp** of V8 (`97.49%`).
- **`Atomics` (389 files):** kelp skips/omits it (`0/389`); QuickJS passes `279/389` (`71.72%`); V8 passes `269/389` (`11` fail, `109` timeout at 2 s). Future V8 `d8` runs testing `Atomics` should wire up `$262.agent.receiveBroadcast` / `getReport` worker queues to avoid those 109 timeout-induced non-passes.
- **`SharedArrayBuffer`:** Omitted by kelp by design (no shared JS heap between tabs/workers); accounts for `104` of QuickJS's qjs-only passes.
- **Core takeaway:** Outside `Temporal`, `Atomics`, and `SharedArrayBuffer`, kelp is competitive with V8 on core spec coverage and ahead of QuickJS `2026-06-04` on newer ES2024/2025 additions (`Array.fromAsync`, `DisposableStack`, `AsyncDisposableStack`, `using`/`await using`).

### Methodology Caveats (What Was Run and Limitations)

- **kelp zero-skip run:** Of the 281 skipped files that passed when executed via the standalone `kelp` CLI, **241** are `negative: phase: parse` tests (mainly `source-phase-imports` and `import-defer`) that pass simply because kelp rejects the unimplemented syntax with `SyntaxError`, **1** is another negative test, and **39** are non-negative tests (several using `IsHTMLDDA`, where the minimal `$262` shim leaves `$262.IsHTMLDDA` as `undefined`, allowing trivial equality/falsy checks to pass). Official runner counts (`42,295` / `86.52%`) remain the authoritative measure of implemented features.
- **QuickJS `run-test262`:** Run with `mode=both` (sloppy + strict), `async=yes`, `module=yes`, all 199 feature tags enabled, and an empty `[exclude]` section across 4 single-threaded shards (so `reportfile` is emitted for every file; 93,709 total individual runs, 0 crashes, 0 timeouts). Note that QuickJS's `run-test262.c` checks `negative: type:` without verifying `negative: phase:` (marked `/* XXX: should extract the phase */` in upstream source), which can slightly overcount negative tests that throw the right error type in the wrong phase.
- **V8 `d8` harness:** Run with default V8 shipping flags (no `--harmony-*` flags; `Temporal`, `Iterator`, and `DisposableStack` are enabled by default in V8 `15.6.75`), using persistent `Realm.createAllowCrossRealmAccess()` workers (recycled every 800 tests) and fresh subprocesses for `module`, `raw`, `async`, `import(`, `$262.agent`, `IsHTMLDDA`, `cross-realm`, and `Atomics` tests.
  - Strict-mode subprocess tests initially placed a `"use strict";\n` temp copy in `/tmp/`, causing 242 relative dynamic-import fixture lookup errors; those 242 files were re-run with relative `.js` specifiers resolved against the original test directory, recovering **239 passes**.
  - Our minimal `$262` shim did not expose `IsHTMLDDA` (which explains the lower `annexB` score, 95.21%, vs. QuickJS's 96.96%) and did not implement `$262.agent.receiveBroadcast` / `getReport` worker queues (so the 109 `Atomics` timeouts at 2 s reflect tests waiting on worker messages/waits, not necessarily V8 bugs).
  - Remaining V8 failures are dominated by unshipped/stage-2–3 proposals (`dynamic-import` syntax for `import.defer`/`source-phase`, `await-dictionary`, `iterator-chunking`, `ShadowRealm`, `immutable-arraybuffer`, `error-stack-accessor`, `tail-call-optimization`).

---

## 2. Speed (`bench/js/`)

All 7 self-checking scripts in `bench/js/` (plus an empty script `__empty__` for process startup baseline) were run at commit `6797ff0` (`opt-level = 3`) via `tools/js-bench/measure_rss.c`: **1 warm-up + 10 timed runs** per engine per script. Every run exited `0` (all scripts passed their built-in Node-derived correctness assertions).

| Script | kelp med (ms) | kelp min / MAD | QuickJS med (ms) | QuickJS min / MAD | V8 `d8` med (ms) | V8 `d8` min / MAD | QuickJS vs. kelp | V8 vs. kelp |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `__empty__` (startup) | 19.95 | 19.29 / 0.35 | **2.95** | 2.53 / 0.36 | 21.11 | 19.87 / 0.56 | **6.76× faster** | 0.94× |
| `arrays.js` | 609.15 | 593.07 / 10.69 | 118.88 | 114.71 / 3.28 | **67.53** | 64.41 / 0.88 | 5.12× faster | 9.02× faster |
| `closures.js` | 191.18 | 184.02 / 2.72 | 39.59 | 38.05 / 1.16 | **38.77** | 36.62 / 2.03 | 4.83× faster | 4.93× faster |
| `json.js` | 251.67 | 241.39 / 3.59 | 189.35 | 179.40 / 5.37 | **117.27** | 112.52 / 3.85 | 1.33× faster | 2.15× faster |
| `regex.js` | 196.40 | 191.05 / 1.44 | 106.85 | 98.96 / 4.89 | **54.31** | 51.90 / 1.47 | 1.84× faster | 3.62× faster |
| `scheduler.js` | 390.30 | 367.37 / 11.81 | 122.26 | 112.94 / 6.33 | **56.85** | 52.43 / 3.03 | 3.19× faster | 6.87× faster |
| `strings.js` | 290.19 | 285.40 / 4.37 | 110.69 | 106.71 / 2.21 | **64.11** | 55.59 / 3.03 | 2.62× faster | 4.53× faster |
| `tree.js` | 170.59 | 165.13 / 3.06 | 80.66 | 78.69 / 1.05 | **32.20** | 30.11 / 0.92 | 2.11× faster | 5.30× faster |

- **Geometric mean speedup across the 7 benchmark scripts at `6797ff0` (wall-clock median):**
  - QuickJS `2026-06-04` is **2.71× faster** than kelp.
  - V8 `d8` `15.6.75` is **4.78× faster** than kelp (**1.76× faster** than QuickJS).
- **Post-measurement interpreter speedup (PR #128 / `73cccc6` and `opt-level = 2`):** The table above was measured at `6797ff0` before PR #128 (`73cccc6`) added `LocalProp`, `IncLocal`, in-place stack writes, and zero-alloc `≤4`-arg built-in calls, and before `main` switched `[profile.release]` to `opt-level = 2`. On Claude's rerun on another machine, median-time geometric mean vs. QuickJS moved from **3.03×** at `6797ff0` to **2.54×** at `42372bc` (note that machine differences also affect absolute timings).
- **Net compute time at `6797ff0` (median minus `__empty__` startup):**
  - QuickJS vs. kelp: `1.24×` (`json.js`), `1.70×` (`regex.js`), `1.94×` (`tree.js`), `2.51×` (`strings.js`), `3.10×` (`scheduler.js`), `4.67×` (`closures.js`), `5.08×` (`arrays.js`).
  - V8 vs. kelp: `2.41×` (`json.js`), `5.31×` (`regex.js`), `6.28×` (`strings.js`), `9.69×` (`closures.js`), `10.36×` (`scheduler.js`), `12.69×` (`arrays.js`), `13.58×` (`tree.js`).

QuickJS `2026-06-04` gained a substantial interpreter speedup over its 2025 release (upstream notes +42% on `bench-v8`). kelp is closest on built-in-heavy workloads (`json.js` 1.33×, `regex.js` 1.84×) and furthest on bytecode-loop/comparator-heavy code (`arrays.js` 5.12×, `closures.js` 4.83× at `6797ff0`).

---

## 3. Size and Peak Memory

### Stripped Binary Size

| Engine | Unstripped (bytes) | Stripped (bytes) | Stripped (MiB) | Companion files required | Dynamic libs (`ldd`) |
|---|---:|---:|---:|---|---|
| **kelp** (`opt-level=3`) | 15,629,240 | 3,170,880 | **3.02 MiB** | none | `libgcc_s`, `libm`, `libc` |
| **QuickJS** (`qjs`, `-O2`) | 5,079,248 | 1,067,376 | **1.02 MiB** | none | `libm`, `libc` |
| **V8** (`d8`) | 53,579,040 | 34,720,168 | **33.11 MiB** | `icudtl.dat` (10.32 MiB) + `snapshot_blob.bin` (0.36 MiB) = **43.79 MiB total** | `libpthread`, `libm`, `libgcc_s`, `libc` |

Context: `crates/cellsurf/tests/budget.rs` enforces a **12.3 MiB** ceiling on the stripped `cellsurf` browser binary.
- **V8** (`43.79 MiB` total) is **3.6× larger than the entire browser's binary budget** and is out of the question as a built-in engine.
- **QuickJS** (`1.02 MiB` stripped) is **2.00 MiB smaller** than standalone `kelp` (`3.02 MiB`). Note that keeping QuickJS as an *optional* second engine alongside kelp would **increase** a dual-engine binary by ~1 MiB (plus FFI glue), not shrink it; size savings only apply if replacing kelp entirely. (Also note `kelp` was built with `opt-level = 3`, not `"s"`.)

### Peak RSS Memory (True `ru_maxrss` via C `posix_spawn` + `wait4`)

*(An initial Python `os.wait4()` pass was discarded after catching that Linux reports at least the parent Python process's RSS — ~12.12 MiB — on forked children. Numbers below come from the C `posix_spawn` wrapper.)*

| Script | kelp med / max (MiB) | QuickJS med / max (MiB) | V8 `d8` med / max (MiB) |
|---|---:|---:|---:|
| `__empty__` | 6.86 / 6.87 | **1.71 / 1.82** | 28.24 / 28.37 |
| `arrays.js` | 13.04 / 13.13 | **4.43 / 4.50** | 40.58 / 40.80 |
| `closures.js` | 12.11 / 12.19 | **2.35 / 2.43** | 41.25 / 42.27 |
| `json.js` | 28.52 / 28.59 | **17.99 / 18.07** | 53.80 / 54.06 |
| `regex.js` | 13.52 / 13.68 | **5.47 / 5.55** | 46.02 / 46.41 |
| `scheduler.js` | 14.62 / 14.77 | **3.96 / 4.05** | 46.49 / 47.00 |
| `strings.js` | 19.13 / 19.19 | **3.35 / 3.44** | 46.32 / 46.72 |
| `tree.js` | 20.23 / 20.32 | **4.98 / 5.08** | 40.19 / 40.46 |

QuickJS uses **1.6×–5.7× less peak RSS** than kelp (largely due to reference counting + cycle collection vs. kelp's tracing GC threshold of 50,000 objects, and smaller stdlib initialization footprint) and **3.0×–17.6× less** than V8.

---

## 4. Integration Cost

Line counts in `crates/cs-native/src/js/` at commit `6797ff0`:

| Layer | Lines | Portability to QuickJS |
|---|---:|---|
| `crates/cs-native/src/js/*.rs` (DOM, events, fetch, storage, workers, modules, messaging, ranges, shadow, SVG, etc.) | 11,352 | Must rewrite or abstract behind a new engine trait |
| `crates/cs-native/src/js/canvas/*.rs` (`ctx.rs`, `image.rs`, `mod.rs`, `path.rs`, `text.rs`) | 3,413 | Must rewrite or abstract behind a new engine trait |
| `crates/cs-native/src/js/*.js` (18 self-hosted files, e.g., `dom.js` 4,658 lines) | 12,504 | Mostly reusable (calls into native primitives) |
| **Total `crates/cs-native/src/js/`** | **27,269** | — |

Additional coupling outside `crates/cs-native/src/js/`:
- `kelp::` is directly referenced in `crates/cs-native/src/{lib,tab,forms}.rs`, `crates/cs-native/tests/campaign.rs`, `crates/cs-bench/src/workloads.rs`, and `crates/cs-fuzz/src/{pool,targets}.rs`.
- `crates/cs-native/src/js/mod.rs` relies directly on kelp-specific mechanics: `HostState` page lending through `&mut Vm`, `Kind::Host(NodeRef)` identity wrappers rooted for the page lifetime, `vm.deadline` (3 s `TASK_BUDGET`), `kelp::stack` guard, `catch_unwind` containment, and deterministic step/GC counters (`js.steps`, `js.gc_cycles`, `js.peak_objects`) gated by `cs-bench`.
- QuickJS also has no equivalent of kelp's pure-Rust deterministic `js.steps` / `js.gc_cycles` counters or `KELP_GC_STRESS=7` GC-stress test mode.

---

## 5. Security Advisories (QuickJS, `quickjs-ng`, and `rquickjs`)

`crates/kelp/src/` contains **0** `unsafe` blocks across 45,696 lines (the only occurrence of the word `unsafe` in `crates/kelp/src/` is a doc comment in `crates/kelp/src/object.rs:4`). In contrast, QuickJS is written in C and has a recurring stream of memory-corruption vulnerabilities — directly relevant because a browser evaluates **untrusted JavaScript from arbitrary websites**, and in-process memory corruption turns a JS bug into host native code execution.

### Notable Advisories Found (as of 2026-12-25)

| Target | ID | Published | Summary |
|---|---|---|---|
| **`rquickjs-sys`** (`< 0.15.0`) | **RUSTSEC-2026-0709** | 2026-12-22 | Vendors an untagged `quickjs-ng` snapshot (whose `QJS_VERSION` header misleadingly reports `0.16.2`) missing 6 memory-safety fixes from 2026-11-15 — including UAFs in `Map/Set.prototype.clear` (`b15a5f1`), `FinalizationRegistry.prototype.unregister` (`b3f3934`), and generator prologue capture (`9520aeb`), plus OOB/heap-buffer-overflow bugs (`691775b`, `4589fdb`, `16ae782`). First two trigger from `< 300` bytes of ordinary JS. The advisory states that **bugs of this class were exploited in the wild in December 2026** for native code execution in the host process (the specific bug used is unknown). Advisory notes no tagged `quickjs-ng` release through `v0.18.0` contains all six fixes. |
| **`rquickjs`** (`< 0.4.2`) | **CVE-2024-58366** | 2024 (NVD updated 2026-07) | Format-string vulnerability in `Exception::throw_type` allowing arbitrary memory read / code execution via crafted error inputs (discovered via SurrealDB). |
| **`rquickjs-core`** (`0.14.0`) | `DelSkayn/rquickjs#792` | 2026-11-03 | Open (unconfirmed) report of potential safe-Rust soundness issue: repeated `Value::clone` + `mem::forget` advances unchecked 32-bit signed refcount in `JS_DupValue`. (Also see `#409` on `ParallelSend` / `Send` soundness when `parallel` feature is enabled.) |
| **Bellard `quickjs`** | **CVE-2026-88378** | 2026-09-24 | Heap out-of-bounds write (`CWE-787`) in `JS_ReadFunctionTag()` at commit `04be24600` (fixed in `4252603`); requires attacker-supplied serialized bytecode, so ordinary page scripts alone do not reach it. |
| **Bellard `quickjs`** (`2025-09-13`) | **CVE-2025-69654** | 2026-03-06 | Crafted JS under `-m` low memory limit triggers `JS_FreeRuntime` assertion (`list_empty(&rt->gc_obj_list)`) → `SIGABRT` DoS (fixed in `fcd33c1afa7b`). |
| **Bellard `quickjs`** | **CVE-2025-12745** | 2025-11-05 | Buffer over-read (`CWE-126`) in `js_array_buffer_slice` (fixed in `c6fe5a98fd3e`). |
| **Bellard `quickjs`** | **CVE-2025-62491** | 2025-10-16 | Use-after-free in `js_std_promise_rejection_check` when a custom getter on a rejected Error calls `.catch()` and frees the current list node. |
| **Bellard `quickjs`** | **CVE-2025-62494** | 2025-10-16 | Type confusion in string `+` (`JS_ConcatStringInPlace`) when `JS_ToPrimitiveFree` callback mutates the left operand from string to non-string (CVSS 8.8 reported). |
| **Bellard `quickjs`** | **CVE-2025-62496** | 2025-10-16 | Signed 32-bit integer overflow in `js_bigint_from_string` leading to heap out-of-bounds write. |
| **Bellard `quickjs`** (older) | **CVE-2023-48184** / **CVE-2023-48183** / **CVE-2023-31922** | 2023–2024 | Historical UAF in `JS_FreeValueRT` (async functions with closures), NULL dereference in `build_for_in_iterator`, and stack overflow in `js_proxy_isArray`. |
| **`quickjs-ng`** (fork used by `rquickjs`) | **CVE-2026-120438**, **CVE-2026-37630**, **CVE-2026-3979**, **CVE-2026-1145**, **CVE-2026-0821**, **CVE-2026-0822**, **CVE-2025-46687**, **CVE-2025-46688** | 2025–2026 | Multiple heap buffer overflows / RCE / integer overflows in `quickjs.c` (`js_proxy_get_own_property_names`, `js_typed_array_sort`, `js_typed_array_constructor_ta`, `js_iterator_concat_return`, `JS_ReadString`, `JS_ReadBigInt`). |

*Note:* `rquickjs-sys` vendors raw `quickjs-ng` C source rather than linking a system library, so security fixes only arrive when the crate cuts a new snapshot release. Combined with the fork split between **Bellard's QuickJS** and **`quickjs-ng`** (which do not share identical patch levels or version numbers), this makes QuickJS/`rquickjs` unsafe for use in cellsurf's **in-process** native engine, where tabs are isolated with `TabCore::contained` (`catch_unwind`) and safe Rust rather than OS-sandboxed renderer processes. Running it safely for untrusted JS would require an out-of-process sandbox, adding IPC complexity and forfeiting QuickJS's embedded simplicity.

---

## 6. Optimization Roadmap for kelp

Without building a JIT, kelp has substantial single-threaded CPU headroom. Reaching QuickJS-tier interpreter speed (~**1.8×–2.5×** behind V8 on raw wall-clock compute, and closing cold startup toward QuickJS's `2.95 ms` — kelp's `19.95 ms` already beats V8's `21.11 ms`) is realistic in safe Rust. On most normal web pages (network-, parse-, and layout-bound), that gap is barely noticeable; `cs-cef` remains available for heavy SPAs.

### Prioritized Targets

1. **Cold startup (`19.95 ms` → `<5 ms`)**
   - Each `Vm::new()` builds ~6,900 standard-library objects and evaluates `src/prelude.js` from scratch (~9,300 objects on a small page with `dom.js`).
   - Precompiling `prelude.js` / `dom.js` to bytecode, lazily initializing heavy built-ins (as already done for `intl.js`), or cloning a base heap snapshot cuts startup directly on every navigation.
2. **Call frames & bytecode dispatch (`arrays.js` 5.1×, `closures.js` 4.8×, `scheduler.js` 3.2× behind QuickJS at `6797ff0`)**
   - **Done in PR #128 (`73cccc6`):** `LocalProp`, `IncLocal`, in-place stack writes, and zero-alloc `≤4`-arg built-in calls (moving Claude's rerun median-time geomean vs. QuickJS from `3.03×` at `6797ff0` to `2.54×` at `42372bc`).
   - Replace heap-allocated call frames with a flat/pooled frame stack to cut per-call overhead on comparator- and closure-heavy code.
   - Add inline caches (ICs) for monomorphic property lookups instead of repeated table hashing.
   - Add specialized numeric opcodes / quickening (or register-style / fused superinstructions) for integer/float loops.
3. **Built-in hot paths in Rust (`json.js` 1.33×, `regex.js` 1.84× already close)**
   - Where time stays inside Rust built-ins rather than the bytecode loop, kelp is already near QuickJS. Moving more hot `prelude.js` paths into Rust (and tightening inner loops in `Array`, `Map`, `Set`, and string methods) is low-risk and high-payoff.
4. **Tracing GC & memory footprint (`tree.js` 2.1×, 1.6×–5.7× higher peak RSS)**
   - Tune the 50,000-object collection threshold, shrink object/value headers, reduce temporary allocations, and consider a small nursery/generational pass for short-lived objects.

### Approaches Not Recommended (and Rules for `unsafe`)

- **Reference-counting (RC) GC:** Likely not worth replacing the tracing GC. While RC lowers peak RSS, it adds refcount traffic on every value copy/drop, still requires a cycle collector (a recurring source of UAF bugs, as seen in `RUSTSEC-2026-0709`), and maps awkwardly onto safe Rust.
- **GPU acceleration for JS:** Poor fit for dynamic, branchy, pointer-chasing workloads; transfer and synchronization overhead dwarfs any compute win.
- **Targeted `unsafe` Rust:** May help in narrow, isolated hotspots, **but only after heavy profiling** shows safe Rust leaves real performance on the table. Any `unsafe` block must be proven measurably faster/better and tested extensively (fuzzing, GC stress, sanitizers) to preserve cellsurf's in-process safety guarantees.

---

## Exact Commands Used

### Setup (outside repository)

```bash
# test262 at pinned commit
mkdir -p ~/tc39 && GIT_LFS_SKIP_SMUDGE=1 git clone --depth 1 https://github.com/tc39/test262 ~/tc39/test262
git -C ~/tc39/test262 fetch --depth 1 origin 91c70759363c46557b694792bf34a2551a7af5ba
git -C ~/tc39/test262 checkout 91c70759363c46557b694792bf34a2551a7af5ba

# QuickJS 2026-06-04
mkdir -p ~/tools && cd ~/tools
curl -fsSL -o quickjs-2026-06-04.tar.xz https://bellard.org/quickjs/quickjs-2026-06-04.tar.xz
sha256sum quickjs-2026-06-04.tar.xz
tar -xf quickjs-2026-06-04.tar.xz
make -C quickjs-2026-06-04 -j$(nproc) qjs run-test262

# V8 d8 15.6.75 (invoked by full path; /opt/android-sdk/cmdline-tools/latest/bin/d8 is Android's DEX tool)
mkdir -p ~/tools/v8 && cd ~/tools/v8
curl -fsSL -o v8-linux64-rel-15.6.75.zip https://storage.googleapis.com/chromium-v8/official/canary/v8-linux64-rel-15.6.75.zip
sha256sum v8-linux64-rel-15.6.75.zip
python3 -c "import zipfile; zipfile.ZipFile('v8-linux64-rel-15.6.75.zip').extractall('.')"
chmod +x ~/tools/v8/d8

# kelp release binaries (from repo root)
cargo build --release -p kelp --bins
```

### Correctness (`test262`)

```bash
# 1. kelp official runner (from repo root)
cargo run --release -p kelp --bin test262 -- --root ~/tc39/test262 --jobs 4 \
  --json "$SCRATCH/kelp_t262.json" --summary "$SCRATCH/kelp_t262_summary.md"

# 2. kelp zero-skip check on the 6,537 skipped files (external Python harness using target/release/kelp)
python3 tools/js-bench/run_kelp_skipped.py --kelp target/release/kelp --root ~/tc39/test262 \
  --kelp-json "$SCRATCH/kelp_t262.json" --jobs 4 --timeout 5 --out "$SCRATCH/kelp_skipped_results.json"

# 3. QuickJS 2026-06-04 (mode=both, async=yes, module=yes, all 199 features enabled, empty [exclude], 4 shards)
python3 tools/js-bench/gen_qjs_shards.py --root ~/tc39/test262 --out-dir "$SCRATCH"
for k in 0 1 2 3; do
  ~/tools/quickjs-2026-06-04/run-test262 -c "$SCRATCH/qjs_shard_${k}.conf" -T 1 > "$SCRATCH/qjs_shard_${k}.log" 2>&1 &
done; wait

# 4. V8 d8 15.6.75 (Realm.createAllowCrossRealmAccess workers + subprocesses for module/raw/async/etc.)
python3 tools/js-bench/run_t262_d8_fast.py --d8 ~/tools/v8/d8 --root ~/tc39/test262 \
  --jobs 4 --timeout 5 --exclude "test/built-ins/Atomics/" --out "$SCRATCH/d8_t262_no_atomics.json"

# 5. V8 d8 15.6.75 Atomics separately (2 s per-test timeout)
python3 tools/js-bench/run_t262_d8_fast.py --d8 ~/tools/v8/d8 --root ~/tc39/test262 \
  --jobs 4 --timeout 2 --include "test/built-ins/Atomics/" --out "$SCRATCH/d8_t262_atomics.json"
```

*(Note: For step 4, the 242 strict-mode dynamic-import tests affected by `/tmp/` relative path lookup were re-run with relative `.js` specifiers rewritten to the original test directory, recovering 239 passes.)*

### Speed, Size, and Memory

```bash
# Stripped binary sizes (copies in $SCRATCH/stripped)
strip "$SCRATCH/stripped/kelp" "$SCRATCH/stripped/qjs" "$SCRATCH/stripped/d8"
stat -c '%s %n' target/release/kelp ~/tools/quickjs-2026-06-04/qjs ~/tools/v8/d8 \
  "$SCRATCH/stripped/kelp" "$SCRATCH/stripped/qjs" "$SCRATCH/stripped/d8" \
  ~/tools/v8/icudtl.dat ~/tools/v8/snapshot_blob.bin

# True wall-clock time & peak RSS (1 warm-up + 10 runs per engine per script via C posix_spawn + wait4)
gcc -O2 -o "$SCRATCH/measure_rss" tools/js-bench/measure_rss.c
# invoked as: $SCRATCH/measure_rss <engine_bin> <bench/js/*.js | empty.js>
```

### Integration Surface & Safety Check

```bash
wc -l crates/cs-native/src/js/*.rs        # 11,352
wc -l crates/cs-native/src/js/*.js        # 12,504
wc -l crates/cs-native/src/js/canvas/*    #  3,413
find crates/cs-native/src/js -type f | xargs wc -l   # 27,269
find crates/kelp/src -type f -name '*.rs' | xargs wc -l  # 45,696
rg -n '\bunsafe\b' crates/kelp/src/       # 1 match (doc comment in object.rs:4)
```
