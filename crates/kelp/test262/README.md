# kelp on test262

[test262](https://github.com/tc39/test262) is the official ECMAScript
conformance suite. The runner is `crates/kelp/src/bin/test262.rs`.

| File | What it is |
|---|---|
| [`RESULTS.md`](RESULTS.md) | the published results: totals, a per-directory table, the most common failure messages, and the skipped features. Generated, don't edit by hand |
| [`baseline.tsv`](baseline.tsv) | pass/fail/skip counts per directory. `--baseline` fails the run if any directory's pass count drops |

**Current:** 82.5% of 37,587 runnable files at test262 commit `91c70759`,
with 0 crashes and 0 timeouts.

## Running

The suite itself isn't committed. Clone it at the pinned commit:

```bash
mkdir -p ~/tc39 && cd ~/tc39 && GIT_LFS_SKIP_SMUDGE=1 git clone --depth 1 https://github.com/tc39/test262
cd test262 && git fetch --depth 1 origin 91c70759363c46557b694792bf34a2551a7af5ba && git checkout 91c70759363c46557b694792bf34a2551a7af5ba
```

Then, from the repo root:

```bash
cargo run --release -p kelp --bin test262 -- --root ~/tc39/test262                       # everything (~20 s on 4 cores)
cargo run --release -p kelp --bin test262 -- --root ~/tc39/test262 built-ins/Array/      # path-substring filters
cargo run --release -p kelp --bin test262 -- --root ~/tc39/test262 -v language/module-code/instn-star-props-nrml.js   # print errors
cargo run --release -p kelp --bin test262 -- --root ~/tc39/test262 --baseline crates/kelp/test262/baseline.tsv        # regression gate
cargo run --release -p kelp --bin test262 -- --root ~/tc39/test262 --baseline crates/kelp/test262/baseline.tsv \
    --summary crates/kelp/test262/RESULTS.md --write-baseline crates/kelp/test262/baseline.tsv                     # refresh after improvements
```

Other options: `--jobs N`, `--timeout SECS`, `--json FILE` (every result),
and `KELP_TEST262=DIR` in place of `--root`.

## How it works

- **Frontmatter:** the runner reads `includes`, `flags` and `features` and
  the expected negative phase from each file.
- **Strictness modes:** each file runs sloppy and strict, unless it is
  flagged `onlyStrict`, `noStrict` or `raw`. `module` files run once as
  modules, with `*_FIXTURE.js` imports resolved next to the test.
- **Isolation:** each run gets a fresh VM, and each test runs in a worker
  process, so crashes and timeouts are isolated and reported.
- **Async tests** pass when they print `Test262:AsyncTestComplete`.
- **Unsupported features** are skipped via `UNSUPPORTED_FEATURES` in the
  runner. Remove a feature from that list when you implement it.

**Gotcha:** workers re-execute the runner binary. Rebuild after switching
working trees (e.g. `git stash`), or you'll measure a stale binary.

What to fix next, by payoff: [HANDOFF.md §4.7](../../../HANDOFF.md).
