# cs-cef: the Chromium engine

Implements `cs_api::Engine`/`Tab` on the Chromium Embedded Framework 156,
in **off-screen rendering** mode. Chromium paints each tab into a BGRA
buffer with dirty rectangles, and we copy those into the tab's RGBA
`Frame`. Terminal input is forwarded as Chromium mouse and key events.

| File | Contents |
|---|---|
| `src/engine.rs` | `CefEngine`: initialization, the external message pump (scheduled by CEF, driven from the shell's poll loop), tab creation, shutdown |
| `src/app.rs` | CEF `App` / `BrowserProcessHandler`: command-line switches (`disable-gpu`, headless Ozone without a display), pump scheduling |
| `src/client.rs` | the `Client` and every handler: render (paint, popups, cursor), display (URL, title, status, console), load, life span (popups → new tabs), JS dialogs, context menu, find |
| `src/tab.rs` | `CefTab`: the `cs_api::Tab` implementation (navigation, input, zoom, find, hints, `eval_js`) |
| `src/keys.rs` | terminal keys → Windows virtual-key codes (what CEF expects everywhere) |
| `src/bridge.rs` | page ↔ shell channel over `console.debug` with a random token (hint targets, console results) |

## Setup and gotchas

- CEF binaries: `./tools/fetch-cef.sh`, or let the first build download
  them. They go into `.cache/cef` (`CEF_PATH` in `.cargo/config.toml`).
- Chromium re-executes the cellsurf binary for its subprocesses.
  `cellsurf/src/main.rs` calls `cs_cef::run_subprocess_if_needed()`
  first.
- The engine runs with `--no-sandbox`, which is required as root in
  containers. Without `$DISPLAY`/`$WAYLAND_DISPLAY` it uses
  `ozone-platform=headless`.
- Chromium's own output goes to `~/.cellsurf/cef.log`; stdio is redirected
  before CEF starts.
- cellsurf's cargo feature `cef` (on by default) gates this crate.

**Tests:** `cargo test -p cs-cef` (unit), and
`CELLSURF_E2E_CEF=1 cargo test -p cellsurf --test e2e` (end to end).
