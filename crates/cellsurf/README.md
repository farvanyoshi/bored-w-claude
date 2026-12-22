# cellsurf (the binary)

The terminal browser itself: the shell around the page engines. It only
talks to engines through the [`cs-api`](../cs-api/) traits, so every
feature here works with both Chromium (`cs-cef`) and the native engine
(`cs-native`).

## Files

| File | Contents |
|---|---|
| `src/main.rs` | startup: args, config, CEF subprocess check, engine creation (`make_engine`), stdio redirection, run the shell |
| `src/args.rs` | hand-written CLI parsing (`--engine`, `--protocol`, `--no-js`, `--dump-png`, `--dump-console`, `--dump-boxes`, …); the dump modes themselves are `cs_xdiff::dump`; `USAGE` text |
| `src/paths.rs` | `~/.cellsurf` (or `$CELLSURF_HOME`), downloads dir, CEF profile (persistent or temporary) |
| `src/session.rs` | owns the tty: capabilities, geometry, renderer config, restore sequence (incl. Kitty teardown) |
| `src/shell/mod.rs` | the browser shell: tabs, URL bar, status line, vim-style modes, mouse routing, the frame loop |
| `src/shell/overlay.rs` | text overlays over the page: hint labels, menus, dialogs, JS console, help, URL suggestions |
| `src/shell/hints.rs` | hint-label generation (Vimium style) |
| `src/shell/lineedit.rs` | single-line editor (URL bar, find, prompts, console) with emacs keys |
| `src/shell/store.rs` | bookmarks, history, the `key = value` config file |
| `src/shell/view.rs` | images or text mode: which renderer draws the page (`:protocol blocks` is text mode). The config key `colors = full\|256\|16` overrides the detected number of colours |
| `src/demo.rs` | `--demo`: terminal self-test without an engine |
| `build.rs` | `$ORIGIN` rpath so `libcef.so` next to the binary is found |
| `tests/e2e.rs` | end-to-end tests: the real binary in a pseudo-terminal, answering probes as xterm or kitty, injecting SGR mouse/key bytes, decoding the output into a `VirtualScreen` |

## Build, run, test

```bash
cargo build --release                         # with the CEF engine (needs CEF, see HANDOFF.md §1.5)
cargo build --release --no-default-features   # native engine only
./target/release/cellsurf --engine native https://example.com
cargo test --release -p cellsurf --test e2e   # needs CEF; CELLSURF_E2E_CEF=1 adds the Chromium tests
cargo test --release -p cellsurf --no-default-features --test e2e   # without Chromium
```

The e2e suite has 21 tests and takes about 10 s once built. Three of them
drive Chromium (`chromium_engine_clicks_dialogs_and_navigation`,
`page_text_cannot_inject_terminal_sequences_chromium`,
`chromium_is_quiet_and_keeps_to_itself`) and return early unless
`CELLSURF_E2E_CEF=1` is set.

Keys, mouse, config and terminals are in the [main README](../../README.md).
