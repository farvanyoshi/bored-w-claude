# cs-bench: benchmarks with deterministic counters (audit A3)

`cs-bench` runs 20 benchmarks and reports two kinds of numbers:

- **counters**: work done, counted by the engine crates (see
  [`BENCHMARKS.md`](../../BENCHMARKS.md) for what each means). Two runs give
  identical counters on any machine, so the gate uses them;
- **wall time**: min, median and median absolute deviation (MAD) over N
  samples. Informational only.

| File | What it is |
|---|---|
| `src/lib.rs` | `Bench`, `measure` (determinism check across samples), `run`, `Timing`, `compare` and `check` (the 2% gate), the result table |
| `src/workloads.rs` | the benchmark list: kelp scripts, html, css, layout, whole pages |
| `src/gen.rs` | seeded generators: documents (20k elements), stylesheets (500 rules), table, nested-floats, flex/grid and text pages |
| `src/font.rs` | a TrueType font built in code, used by every layout and page benchmark so line breaking, and with it the counters, don't depend on the machine's fonts |
| `src/json.rs` | the small JSON reader and writer `bench/baseline.json` needs |
| `src/main.rs` | the `cs-bench` command |
| `tests/bench.rs` | `cargo test`: the counters match the baseline; two runs give identical counters |
| `../../bench/js/*.js` | the kelp workloads; each checks its own result and throws if it is wrong |
| `../../bench/baseline.json` | the committed counters |

See [`BENCHMARKS.md`](../../BENCHMARKS.md) for the counters, results and caveats.

```bash
cargo run --release -p cs-bench -- list
cargo run --release -p cs-bench -- run [FILTER] [--samples N]    # warm-up, then N samples (default 10)
cargo run --release -p cs-bench -- check [FILTER] [--samples N]  # 2 samples; exit 1 on a counter over the baseline
cargo run --release -p cs-bench -- record                        # rewrite bench/baseline.json
cargo test --release -p cs-bench                                 # the gate, about 3 s
```

`FILTER` is a substring of the benchmark name (`js/`, `layout`, `page/js-json`).

**Adding a benchmark:** add a `Bench` in `src/workloads.rs` whose `prepare`
builds the input (not timed) and returns the job (timed) that reports its
counters; a kelp script goes in `bench/js` and in the `SCRIPTS` list, with
its expected result computed independently (for instance with another
JavaScript engine) and checked inside the script. Then `cs-bench record`.

**Counters in the engine crates:** `kelp::Vm::stats()`,
`cs_html::stats`, `cs_css::stats`, `cs_layout::stats`. Each is one integer
add on a path that already does work (a thread-local `Cell` in the native
crates, a field on `Vm` in kelp), no atomics.
