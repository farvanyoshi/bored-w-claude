# Contributing

Start with [`HANDOFF.md`](HANDOFF.md). It covers the current state, how to
set up an identical environment, the rules below in more detail, and the
step-by-step plan for the remaining work.

## Where to find things

| You want… | Read |
|---|---|
| to use cellsurf | [`README.md`](README.md) |
| how it fits together | [`ARCHITECTURE.md`](ARCHITECTURE.md) |
| what each crate contains | [`crates/README.md`](crates/README.md), then each crate's `README.md` |
| what to work on next | [`HANDOFF.md` §4](HANDOFF.md) |
| what the verification pass checked and found | [`VERIFICATION.md`](VERIFICATION.md) |
| JavaScript conformance | [`crates/kelp/test262/`](crates/kelp/test262/) |

## The short version of the rules

**Code and dependencies:**
- **From scratch.** The only external crates are `libc`, `rustls` and
  `cef`. kelp has no `unsafe`.
- **Honest networking.** Keep the honest User-Agent; never get around bot
  checks; never skip TLS verification.

**Untrusted pages:**
- A page must not be able to take the browser down. JS runs under a time
  budget, the stack guard and `catch_unwind`, and every other entry point
  of the native engine under `TabCore::contained`, so a panic ends only
  that page. This is not complete yet: nothing limits the size of a
  document, the DOM or the script heap, and running out of memory still
  aborts the whole process (F9 in `VERIFICATION.md`).
- Anything driven by page input must be bounded.
- Root kelp objects that Rust holds across JS calls.

**Tests:**
- Run `cargo test --workspace --release` before committing. Without CEF,
  run what CI runs:
  `cargo test --workspace --exclude cs-cef --release --no-default-features`.
- For JS-facing work, also run
  `KELP_GC_STRESS=7 cargo test --release -p cs-native`.
- For kelp changes, also run the test262 `--baseline` check (no directory
  may lose passes).
- Before changing `cs-cef` or cellsurf's `cef` feature, run clippy with
  default features and `CELLSURF_E2E_CEF=1 cargo test -p cellsurf --test e2e`
  locally: CI never builds them.

**Differential suite** (`crates/cs-xdiff`, audit A4). `cargo test` checks
the native engine against Chromium's recorded references for every page
under `tests/differential/`. When a change makes a page match Chromium,
remove its line from `tests/differential/expected-differences.tsv` (the
check fails on a line that no longer explains anything). When it makes a
page differ, fix it, or add a line with the reason. After adding or
editing a page, re-record its references with Chromium (`cs-xdiff record`,
see the crate README) and commit the `.ref.*` files.
`target/xdiff/report.md` and the `*.diff.png` images show what differs.

**Benchmarks** (`crates/cs-bench`, audit A3, [`BENCHMARKS.md`](BENCHMARKS.md)).
`cargo test` runs `cs-bench check`: every deterministic counter (kelp steps
and collections, nodes styled, boxes laid out…) must be within 2% above
`bench/baseline.json`, and no benchmark or counter may be missing or extra.
When a change moves counters on purpose (more work for a reason, a new
benchmark, a changed generator), run
`cargo run --release -p cs-bench -- record`, look at the diff of
`bench/baseline.json` and commit it with the change, saying why in the
message. A counter that fell by more than 2% passes but asks to be
re-recorded. Wall times are never gated. Adding a benchmark: see the crate
README.

**Fuzzing** (`crates/cs-fuzz`, audit A2, see its README). `cargo test`
replays the regression corpus (`crates/cs-fuzz/corpus/<target>/`) and checks
that one seed gives one log. Run a campaign
(`cargo run --release -p cs-fuzz -- run --iters N`) after changing a parser,
the HTML tree builder, the JS engine's GC or compiler, an image or font
decoder, or the HTTP, cookie or terminal-input code. A finding is a panic,
a dead or hung worker, or a failed oracle. To reproduce one:
`cs-fuzz show TARGET SEED INDEX > x.in` (a campaign also writes
`findings/*.min.in`), then `cs-fuzz min TARGET x.in` to minimise it and
`cs-fuzz try TARGET x.min.in` to run it. Rule: every fixed finding gets a
unit test in the crate it was in, plus its minimised input in
`crates/cs-fuzz/corpus/<target>/<name>.in`. A finding you do not fix goes
in `crates/cs-fuzz/corpus/known.tsv` with its signature and a reason;
replay then requires it to keep failing that way. Use `--jobs` to keep a
campaign from taking the whole machine.

**Seeded campaigns** (fixed seeds, so a failure reproduces exactly). Each
runs a short default in `cargo test`; the variable runs a longer one. They stay: they are cheap and run with every test run, while `cs-fuzz` is for longer campaigns:

| Test | What it mutates | Longer run |
|---|---|---|
| `crates/cs-native/tests/campaign.rs` | fonts, HTML, CSS, URLs, JavaScript through their parsers | `CAMPAIGN=n` rounds per seed (default 2); `ONLY=font\|html\|css\|url\|js` |
| `crates/cs-codec/tests/corrupt.rs` | every image fixture and a zlib stream | `CORRUPT_ROUNDS=n` (default 300) |
| `crates/cs-net/tests/corrupt.rs` | `data:` URLs, IP-address hosts, text in every encoding | `CORRUPT_ROUNDS=n` (default 300) |
| `crates/cs-net/tests/server.rs` (`mutated_responses_never_panic`) | HTTP responses through a real socket | `HTTP_ROUNDS=n` (default 60) |
| `crates/cs-term/tests/input_campaign.rs` | terminal input: random bytes and recorded replies, split into reads of random sizes | `INPUT_ROUNDS=n` (default 4,000) |

Two more test files need something outside the repository:
- `crates/cs-codec/tests/interop.rs` checks our DEFLATE, zlib, gzip and
  PNG against CPython and PIL, both ways. It does nothing unless
  `CS_CODEC_INTEROP=1` (needs `python3` with PIL).
- `crates/cs-native/tests/https.rs` serves a page over HTTPS with
  `openssl s_server` and checks that it can't load plain http. It is
  skipped when `openssl` is missing.

**Formatting and lints:** `cargo fmt --all` and
`cargo clippy --workspace --all-targets -- -D warnings` must be clean.
CI (`.github/workflows/ci.yml`) builds and tests the Chromium engine in a job
of its own; the other jobs check everything else: `cargo fmt --all -- --check`; clippy (with
`-D warnings`), the tests and `cargo doc` (with `RUSTDOCFLAGS=-D warnings`)
for `--workspace --exclude cs-cef --no-default-features`; the cs-native
tests under `KELP_GC_STRESS=7`; and the test262 `--baseline` gate.

**Docs:** update the README, `ARCHITECTURE.md`, the crate READMEs and
`HANDOFF.md` with the code.

**Commits:**
- Subjects look like `M8 (part 2): …` or `kelp: …`.
- Bodies are a bullet list of the changes and how they were tested.
- Development happens on `claude/friendly-dirac-656yjf`.
