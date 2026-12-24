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
| `src/shell/dialogs.rs` | questions to the user: scripts' dialogs, permissions, sign-in, the file picker; the list of decisions |
| `src/shell/pickers.rs` | what form fields open in the native engine: the list of a `<select>`, the calendar of a date, the palette of a colour |
| `src/shell/hints.rs` | hint-label generation (Vimium style) |
| `src/shell/lineedit.rs` | single-line editor (URL bar, find, prompts, console) with emacs keys |
| `src/shell/store.rs` | bookmarks, history, the `key = value` config file |
| `src/shell/view.rs` | images or text mode: which renderer draws the page (`:protocol blocks` is text mode). The config key `colors = full\|256\|16` overrides the detected number of colours |
| `src/demo.rs` | `--demo`: terminal self-test without an engine |
| `src/chromium.rs` | gets Chromium ready: downloads it before the first page, or in the background while browsing |
| `tests/e2e/dialogs.rs` | the questions to the user, each in both engines |
| `tests/e2e.rs` | end-to-end tests: the real binary in a pseudo-terminal, answering probes as xterm or kitty, injecting SGR mouse/key bytes, decoding the output into a `VirtualScreen` |

## Questions to the user

- The browser's own questions (permissions, sign-in, files) cover the toolbar,
  where no page can draw, name the site that asks, and ignore keys and clicks
  for half a second, so that input meant for the page can't answer them.
  Enter alone refuses a permission. A script's dialog stays off the toolbar.
- A question of a tab in the background marks the tab with `?` and waits
  until it is shown. From the second dialog on, `x` silences a site's scripts.
- "Always" and "never" are kept in `~/.cellsurf/permissions`, one line each
  (`allow location https://a.example`), and not with `--temp-profile`.
  `:permissions` lists them with those for this time; `x` takes one back.
- `location = 52.5, 13.4` in the config is what sites that may know your
  location are told; without it they get none.
- In the file picker type a path or part of a name, Tab marks several files,
  Enter opens a folder or takes the file.
- A site with a bad certificate is not opened, and there is no way around it.
- Native engine only: a `<select>` opens a list (type to find, Space marks in
  a multiple one), a date a calendar (arrows, PgUp/PgDn for months), a colour
  a palette. Each also takes the value typed (`2026-12-24`, `#ff8800`).

## Build, run, test

```bash
cargo build --release                         # both engines
cargo build --release --no-default-features   # native engine only
./target/release/cellsurf --engine native https://example.com
cargo test --release -p cellsurf --test e2e   # CELLSURF_E2E_CEF=1 adds the Chromium tests
cargo test --release -p cellsurf --no-default-features --test e2e   # without Chromium
```

The tests that drive Chromium have `chromium` in their names and return early
unless `CELLSURF_E2E_CEF=1` is set.

Keys, mouse, config and terminals are in the [main README](../../README.md).
