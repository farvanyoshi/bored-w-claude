# Instructions for AI agents

cellsurf is a terminal web browser. Claude and Gemini both work on it, as
equal senior teammates. Read this before you start. Where an older document
disagrees with this one (for example about branch names), this one wins.

## Where to read more

- [`CONTRIBUTING.md`](CONTRIBUTING.md): code rules, tests and checks.
- [`ARCHITECTURE.md`](ARCHITECTURE.md): how the pieces fit together.
- [`HANDOFF.md`](HANDOFF.md): environment setup and history.
- [`docs/SECURITY.md`](docs/SECURITY.md): threat model and security rules.

## Who owns what

- Gemini owns `crates/kelp`, the JavaScript engine, and works on `gemini/`
  branches. Claude does not edit kelp.
- Claude works on `claude/` branches.
- A change one of you needs in the other's area goes into a GitHub issue.
- Claude may review and merge Gemini's good pull requests.

## Limits

- The program stays under 15 MiB (checked in
  `crates/cellsurf/tests/budget.rs`). Watch for bloat.
- Chromium is never installed by default.
- No JIT: JavaScript, and later WebAssembly, are interpreted.

## Pull requests and tests

- Keep pull requests small.
- Merge only when every GitHub check is green, macOS ones included.
- Never skip, disable or weaken a test to get a pass.
- For a bug fix, watch the new test fail before the fix makes it pass.
- The test262 and web standards scores must not drop.
- Claim a speed change only after measuring real pages, several runs each.
  Time the built program, not `cargo run`, and decide how many runs before
  you look at any.
- Before shrinking memory use, find out what grows and what holds on to it.

## Tools

Use one when it helps; none is required, and CI needs none of them.

| For | Use |
|---|---|
| Faster local tests (about half the time) | `cargo nextest run`; it skips doc tests |
| Every use of a common name | rust-analyzer ([setup](HANDOFF.md#13-rust)) |
| Timing a command | `hyperfine` |
| Timing page loads, the same pages every time | [`tools/replay.py`](tools/README.md) |
| Where the CPU time goes | `perf`, built with `-C force-frame-pointers=yes` |
| Coverage-guided fuzzing | [`fuzz/`](fuzz/README.md) |
| What other browsers pass and we don't | `crates/cs-wpt/compare.py` |
| After changing `Cargo.lock` | `cargo audit` |

## Security

- New code follows [`docs/SECURITY.md`](docs/SECURITY.md).
- This repository is public. Never describe a security problem in an issue,
  pull request or commit before it is fixed. Report it privately: tell the
  owner, or use "Report a vulnerability" under the repository's Security tab.
- Check what you are committing. Test runs can leave stray files behind,
  including copies of system files.

## How to work

- **Think first.** Read the code involved. State your assumptions, and ask
  if the request can mean different things.
- **Keep it simple.** Write the least code that solves the problem. No
  features or abstractions nobody asked for.
- **Stay in scope.** Change only what the task needs, in the style around
  it. Mention other problems instead of fixing them in passing.
- **Have a way to check.** Decide what "done" looks like (a failing test
  that passes, a number that moves) and verify it before saying so.
