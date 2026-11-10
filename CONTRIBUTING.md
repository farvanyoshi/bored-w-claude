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
| what to work on next | [`HANDOFF.md` §4](HANDOFF.md), and `grep -rn "TODO(handoff)" crates` |
| JavaScript conformance | [`crates/kelp/test262/`](crates/kelp/test262/) |

## The short version of the rules

**Code and dependencies:**
- **From scratch.** The only external crates are `libc`, `rustls` and
  `cef`. kelp has no `unsafe`.
- **Honest networking.** Keep the honest User-Agent; never get around bot
  checks; never skip TLS verification.

**Untrusted pages:**
- A page must never crash the browser. JS runs under a time budget, the
  stack guard and `catch_unwind`.
- Anything driven by page input must be bounded.
- Root kelp objects that Rust holds across JS calls.

**Tests:**
- Run `cargo test --workspace --release` before committing.
- For JS-facing work, also run
  `KELP_GC_STRESS=7 cargo test --release -p cs-native`.
- For kelp changes, also run the test262 `--baseline` check (no directory
  may lose passes).

**Formatting and lints:** `cargo fmt --all` and
`cargo clippy --workspace --all-targets -- -D warnings` must be clean; CI
(`.github/workflows/ci.yml`) checks both, the tests, and test262.

**Docs:** update the README, `ARCHITECTURE.md`, the crate READMEs and
`HANDOFF.md` with the code.

**Commits:**
- Subjects look like `M8 (part 2): …` or `kelp: …`.
- Bodies are a bullet list of the changes and how they were tested.
- Development happens on `claude/friendly-dirac-656yjf`.
