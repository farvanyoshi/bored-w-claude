# cs-term: everything between a pixel frame and the terminal

| File | Contents |
|---|---|
| `src/tty.rs` | raw mode on `/dev/tty`, window size, signal self-pipe, restore on exit/panic/signal |
| `src/input.rs` | byte stream → keys, mouse, paste, focus, and replies to our queries (`Response`, incl. `KittyGraphics`). Limits: a CSI sequence longer than 64 bytes (`MAX_CSI`) or an OSC/DCS/APC/PM string longer than 64 KiB (`MAX_STRING`) is dropped whole, never typed; a bracketed paste keeps its first 1 MiB (`MAX_PASTE`) |
| `src/mouse.rs` | SGR 1006 / 1016 (pixel) mouse report decoding |
| `src/probe.rs` | capability probing (DA1, XTVERSION, cell size, XTSMGRAPHICS, DECRQM 1016, the Kitty graphics query, tmux detection: `TmuxInfo` holds the client's terminal, passthrough and pane position) and `best_protocol()` |
| `src/kitty.rs` | Kitty graphics: zlib RGB tiles, z below text backgrounds, stable ids, Unicode placeholders for tmux, teardown |
| `src/sixel.rs` | Sixel encoder (fixed 256-colour palette, optional Bayer dither, RLE) |
| `src/iterm2.rs` | iTerm2 OSC 1337 inline PNG tiles |
| `src/blocks.rs` | `▀` half-block fallback with 24-bit colour |
| `src/textmode.rs` | the page without a graphics protocol: the engine's `TextRun`s as real characters over half blocks, writing only cells that changed |
| `src/color.rs` | terminals without 24-bit colour: detection (`TERM`, `COLORTERM`, an XTVERSION answer), the nearest of 256 or 16 colours, rewriting finished output |
| `src/tmux.rs` | DCS passthrough wrapping |
| `src/render.rs` | cell-aligned tiles, hashing, re-encoding only changed tiles in parallel, overlay restore, `teardown` |
| `src/text.rs`, `src/width.rs` | terminal text for the chrome (`safe_text` turns control characters from pages into spaces and drops bidirectional controls); character cell widths |
| `src/decode.rs` | Sixel/OSC 1337/Kitty decoders and `VirtualScreen`, the model terminal used by tests and the e2e harness |

Protocol order when auto-detecting: Kitty → iTerm2 → Sixel → half-blocks.
Details per protocol: ARCHITECTURE.md, "Terminal protocols in one
paragraph each".

`cargo test -p cs-term` runs the encoders through the decoders, plus the
probe and input parser tests. `tests/input_campaign.rs` feeds the input
parser random bytes and mutated recordings of real terminal output, whole
and in reads of random sizes: no panic, the same events however the bytes
are split, and no key from an unfinished sequence (4,000 rounds by
default; `INPUT_ROUNDS=n` for more).
