# cs-wpt: the web standards score

Runs parts of [web-platform-tests](https://github.com/web-platform-tests/wpt)
(WPT) against the native engine, scores each standard and fails if any test
passes less than the committed baseline. The `wpt` binary is the whole
crate's purpose.

```bash
crates/cs-wpt/fetch.sh                  # once: ~/w3c/wpt at the pinned commit
cargo run --release -p cs-wpt -- --baseline crates/cs-wpt/baseline.tsv
cargo run --release -p cs-wpt -- --failures /tmp/f.tsv css/css-grid/alignment
cargo run --release -p cs-wpt -- --shard 2/4 --baseline crates/cs-wpt/baseline.tsv   # a quarter of the tests
```

`--shard I/N` runs every N-th test of the full list (I starts at 0). CI runs
the four shards on four machines; together they run every test once.

It needs Python 3 (WPT's own server, `wpt serve`) and the DejaVu and
Liberation fonts. `tools/gate.sh` and CI run the baseline check.

## What runs

| Kind | How it is scored |
|---|---|
| testharness.js, `*.any.js`, `*.window.js` | each subtest |
| reftests (`rel=match` / `mismatch`, with `fuzzy`) | 800×600 pictures compared; one subtest |
| crash tests | the engine must not fail on the page; one subtest |

The areas are `dom`, `shadow-dom`, `css/css-flexbox`, `css/css-grid` and `fetch`
([`RESULTS.md`](RESULTS.md) has the numbers). A standard's **score** is the
share of each test's subtests that pass, averaged over its tests, so one
file with thousands of subtests does not decide it.

Not run, and not counted: manual and visual tests, and files that need HTTPS,
HTTP/2 or a worker global. Cross-origin tests use `127.0.0.1` and
`localhost`, so those that need subdomains fail. There is no `testdriver`
automation, so tests that need it fail.

## Against Chrome, Firefox and Safari

`compare.py` lists the tests that all three browsers pass in full
([wpt.fyi](https://wpt.fyi)'s latest aligned stable runs) and we don't, the
groups that most sites use first. The groups and their priority are a
hand-kept table at the top of the script.

```bash
cargo run --release -p cs-wpt -- --write-baseline /tmp/passed.tsv --failures /tmp/failures.tsv
crates/cs-wpt/compare.py /tmp/passed.tsv /tmp/failures.tsv > gaps.md
```

## The baseline

`baseline.tsv` has a line per test that passes anything, with the number of
subtests it passes. A test below its line is run twice more, less crowded,
before it counts as a drop. A test the runner had to cut off has no line,
because how far it got depends on the machine. When results improve, rewrite both files with a
full run and commit them with the change:

```bash
cargo run --release -p cs-wpt -- --write-baseline crates/cs-wpt/baseline.tsv \
    --summary crates/cs-wpt/RESULTS.md
```

To move to a newer WPT, change the commit in `fetch.sh` and rewrite the
baseline in the same commit.

## Files

| File | Contents |
|---|---|
| `src/main.rs` | options, the supervisor and its worker processes |
| `src/collect.rs` | which files are tests, of what kind, at which URL |
| `src/worker.rs` | one test in a headless native engine |
| `src/protocol.rs` | the lines between supervisor and worker |
| `src/server.rs` | starting `wpt serve`; the report script it serves |
| `src/report.rs` | the score table, the baseline and drops below it |
| `fetch.sh` | the pinned, sparse checkout |
| `compare.py` | what other browsers pass and we don't |
