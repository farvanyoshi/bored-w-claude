# cs-cef: the Chromium engine

Implements `cs_api::Engine`/`Tab` on the Chromium Embedded Framework 156,
in **off-screen rendering** mode. Chromium paints each tab into a BGRA
buffer with dirty rectangles, and we copy those into the tab's RGBA
`Frame`. Terminal input is forwarded as Chromium mouse and key events.

| File | Contents |
|---|---|
| `src/engine.rs` | `CefEngine`: initialization, the external message pump (scheduled by CEF, driven from the shell's poll loop), tab creation, shutdown |
| `src/app.rs` | CEF `App` / `BrowserProcessHandler`: command-line switches (`disable-gpu`, headless Ozone without a display, and those that stop background traffic: component updates, background networking, domain reliability, sync, pings), the Local State preferences set in `on_context_initialized` (component updates, network time, DNS-over-HTTPS off), pump scheduling |
| `src/client.rs` | the `Client` and every handler: render (paint, popups, cursor), display (URL, title, status, console), load, life span (popups → tabs that keep `window.opener`; those no click asked for are blocked), drags, selected text, JS dialogs, context menu, find |
| `src/tab.rs` | `CefTab`: the `cs_api::Tab` implementation (navigation, input, zoom, find, hints, `eval_js`) |
| `src/keys.rs` | terminal keys → Windows virtual-key codes (what CEF expects everywhere) |
| `src/dialogs.rs` | questions to the user: JavaScript dialogs, HTTP sign-in (asked for on Chromium's IO thread, shown from the main one), files to upload or save |
| `src/cdp.rs` | runs scripts through the DevTools protocol: cellsurf's own in an *isolated world*, which the page's JavaScript can neither see nor change; console input in the page's world |
| `src/bridge.rs` | the scripts for hint targets and console results, and what they report |
| `src/textmode.rs`, `src/textmode.js` | text mode (terminals without graphics): a script in the page sets text in a monospace font that fits the cells, makes it transparent and reports its place, colour and clipping. Not covered: text in frames from other origins, in open `<select>` popups, canvases and images stays pixels |

## Setup and gotchas

- CEF binaries: `./tools/fetch-cef.sh`, or let the first build download
  them. They go into `.cache/cef` (`CEF_PATH` in `.cargo/config.toml`).
- Chromium re-executes the cellsurf binary for its subprocesses.
  `cellsurf/src/main.rs` calls `cs_cef::run_subprocess_if_needed()`
  first.
- On Linux Chromium's sandbox is on (`src/sandbox.rs`). It needs an ordinary user
  and either user namespaces or the setuid helper; where neither works
  (root in a container, Ubuntu 23.10+ with AppArmor's limit) the engine
  refuses to start and says what to do. `--no-sandbox`, or
  `sandbox = false` in the config, runs it unconfined.
- Without `$DISPLAY`/`$WAYLAND_DISPLAY` it uses
  `ozone-platform=headless`.
- Chromium's log goes to `~/.cellsurf/cef.log`. Before CEF starts,
  cellsurf also sends its standard output and error, which Chromium's child
  processes inherit, to `~/.cellsurf/cellsurf.log`, in screenshot mode
  too, so nothing Chromium prints reaches the terminal.
- Two start-up requests remain (an update check to `update.googleapis.com`
  and a connection to `www.google.com`); the e2e test
  `chromium_is_quiet_and_keeps_to_itself` fails if any other appears.
- cellsurf's cargo feature `cef` (on by default) gates this crate.

**Tests:** `cargo test -p cs-cef` (unit), and
`CELLSURF_E2E_CEF=1 cargo test -p cellsurf --test e2e` (end to end: six
tests drive Chromium, and they return early without the variable). CI's
`chromium` job runs both. Without the CEF download,
`cargo clippy -p cs-cef --features cef/dox` type-checks the crate.
