# cs-api: the shell ⇄ engine contract

The traits and types shared by the shell (`cellsurf`) and the two page
engines (`cs-cef`, `cs-native`). Nothing here does I/O.

| File | Contents |
|---|---|
| `src/lib.rs` | `Engine` (create tabs, `pump`, `next_wakeup`, shutdown) and `Tab` (navigate, input, `poll_events`, `eval_js`, find, zoom, hints, frame access); `TabEvent` (URL/title/progress/console/dialog/cursor/… events); `Viewport`, `HintTarget`/`HintKind`, `DialogRequest`/`DialogResponse`, `DownloadInfo`, `CursorShape`, `LogLevel`, `Waker` |
| `src/permission.rs`, `src/cert.rs` | what a site may use only with the user's leave; why a certificate was refused, in words |
| `src/frame.rs` | `Frame`: the RGBA8 framebuffer with damage rects, shared by engines, shell and encoders |
| `src/geom.rs` | integer `Point`, `Size`, `Rect` in device pixels |
| `src/input.rs` | decoded `KeyInput`/`Key`, `MouseInput`/`MouseKind`/`MouseButton`, `Modifiers` |
| `src/text.rs` | text mode: `TextCells` (the terminal's grid, given with `Tab::set_text_cells`) and `TextRun` (characters the page shows, from `Tab::text_runs`) |

**Questions to the user.** An engine sends `TabEvent::Dialog`, and the shell
answers with `Tab::respond_dialog`; `TabEvent::DialogGone` takes a question
back. A script's `alert`, `confirm` or `prompt` in an engine that runs on the
shell's thread goes through `Ask` (`Engine::set_ask`) and waits. The shell
writes the words of all but the script dialogs, from `DialogKind`. It tells
engines what was decided for good with `Engine::set_permission`.

`Engine::create_private_tab` makes a tab whose cookies and storage only the
other private tabs see, kept in memory until the last of them closes. What it
opens is private too.

Change these carefully: both engines and the shell implement or consume
them. `cargo test -p cs-api`.
