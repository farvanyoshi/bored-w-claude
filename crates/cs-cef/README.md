# cs-cef: the Chromium engine

Implements `cs_api::Engine`/`Tab` on the Chromium Embedded Framework 156,
in **off-screen rendering** mode. Chromium paints each tab into a BGRA
buffer with dirty rectangles, and we copy those into the tab's RGBA
`Frame`. Terminal input is forwarded as Chromium mouse and key events.

| File | Contents |
|---|---|
| `src/engine.rs` | `CefEngine`: initialization, the external message pump (scheduled by CEF, driven from the shell's poll loop), tab creation, the in-memory request context that private tabs share, shutdown |
| `src/install.rs` | the first-use download: byte ranges, SHA-256, unpacking, removal of old versions; the pinned CEF build and how to update it |
| `src/loader.rs` | opens the library at run time and fills in the C functions the `cef` crate calls |
| `src/system.rs` | the Linux packages Chromium needs, per distribution |
| `src/macos.rs` | the `NSApplication` Chromium expects |
| `src/app.rs` | CEF `App` / `BrowserProcessHandler`: command-line switches (`disable-gpu`, headless Ozone without a display, and those that stop background traffic: component updates, background networking, domain reliability, sync, pings), the Local State preferences set in `on_context_initialized` (component updates, network time, DNS-over-HTTPS off), pump scheduling |
| `src/client.rs` | the `Client` and every handler: render (paint, popups, cursor), display (URL, title, status, console), load, life span (popups → tabs that keep `window.opener`; those no click asked for are blocked), drags, selected text, JS dialogs, context menu, find |
| `src/tab.rs` | `CefTab`: the `cs_api::Tab` implementation (navigation, input, zoom, find, hints, `eval_js`) |
| `src/keys.rs` | terminal keys → Windows virtual-key codes (what CEF expects everywhere) |
| `src/dialogs.rs` | questions to the user: JavaScript dialogs, permissions, HTTP sign-in (asked for on Chromium's IO thread, shown from the main one), files to upload or save |
| `src/passkeys.js` | refuses passkey requests at once (Chromium's window for them is never shown here) and tells pages there is no authenticator |
| `src/permissions.js` | has the user asked where Chromium won't: without a display it refuses every permission by itself |
| `src/hints.rs` | hint targets in a page and all its frames, of other sites too |
| `src/cdp.rs` | runs scripts through the DevTools protocol: cellsurf's own in an *isolated world*, which the page's JavaScript can neither see nor change; console input in the page's world |
| `src/bridge.rs` | the scripts for hint targets and console results, and what they report |
| `src/textmode.rs`, `src/textmode.js` | text mode (terminals without graphics): a script in the page sets text in a monospace font that fits the cells, makes it transparent and reports its place, colour and clipping. Not covered: text in frames from other origins, in open `<select>` popups, canvases and images stays pixels |

Copying: Chromium's clipboard is not the terminal's. `bridge::copies` runs in
every frame and reports what the page copies (Copy buttons, `copy`
listeners); it counts only within 5 s of a click or a key. Selecting with the
keys uses `Selection.modify`, in the main frame only, and shows the caret as
one selected character.
On a Mac Chromium expects Cmd for editing, so Ctrl-A, C, V, X, Y and Z run
the frame's own commands.

## Setup and gotchas

- Chromium is not linked: building this crate needs no download. `install`
  puts it in the directory cellsurf names (`~/.cellsurf/chromium`, or
  `CELLSURF_CHROMIUM`; `.cache/chromium` under cargo) and `load` opens it.
  Both engines and Chromium's child processes start from the same program.
- Chromium re-executes the cellsurf binary for its subprocesses.
  `cellsurf/src/main.rs` calls `cs_cef::run_subprocess_if_needed()`
  first.
- Chromium's sandbox is on (`src/sandbox.rs`; on macOS each helper process enters
  it in `src/macos.rs` before it loads Chromium). On Linux it needs an ordinary user
  and either user namespaces or the setuid helper; where neither works
  (root in a container, Ubuntu 23.10+ with AppArmor's limit) the engine
  refuses to start and says what to do (on Ubuntu: one command that adds an
  AppArmor profile for cellsurf). `--no-sandbox` runs it unconfined.
  Around both engines, cellsurf itself limits what can be written
  (`cs-remote/src/jail.rs`): a new directory has to be named in
  `paths::writable`.
- Without `$DISPLAY`/`$WAYLAND_DISPLAY` it uses
  `ozone-platform=headless`.
- Permissions: Chromium keeps the user's decisions as its settings for a
  site, which only the shell changes; those of earlier runs are cleared at the
  start and set again from the shell's list. The clipboard is asked about only
  just after a click or a key. On Linux without a display a script in the page (`permissions.js`) only has the question asked; the page can't answer
  it, and faking the script's message needs a secret made for the tab. In that
  mode nobody is asked, and Chromium refuses: calls inside frames or on the
  first page of a pop-up, the local network, embedded storage, many downloads.
- Location is what `CefOptions::location` says; without it sites get
  "position unavailable".
- A certificate error can't be passed over: there is no such option.
- Notifications go to the desktop's own service, not to the terminal.
- Chromium's log goes to `~/.cellsurf/cef.log`. Before CEF starts,
  cellsurf also sends its standard output and error, which Chromium's child
  processes inherit, to `~/.cellsurf/cellsurf.log`, in screenshot mode
  too, so nothing Chromium prints reaches the terminal.
- Two start-up requests remain (an update check to `update.googleapis.com`
  and a connection to `www.google.com`); the e2e test
  `chromium_is_quiet_and_keeps_to_itself` fails if any other appears.
- cellsurf's cargo feature `cef` (on by default) gates this crate.

**Tests:** `cargo test -p cs-cef` (unit), and
`CELLSURF_E2E_CEF=1 cargo test -p cellsurf --test e2e` (end to end: the
tests named `chromium_…` return early without the variable). CI's
`chromium` job runs both. The "Clean install" workflow runs
`tools/clean-check.sh` on Linux and macOS.
