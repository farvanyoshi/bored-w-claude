# cs-term: everything between a pixel frame and the terminal

| File | Contents |
|---|---|
| `src/tty.rs` | raw mode on `/dev/tty`, window size, signal self-pipe, restore on exit/panic/signal |
| `src/input.rs` | byte stream → keys, mouse, paste, focus, and replies to our queries (`Response`, incl. `KittyGraphics`) |
| `src/mouse.rs` | SGR 1006 / 1016 (pixel) mouse report decoding |
| `src/probe.rs` | capability probing (DA1, XTVERSION, cell size, XTSMGRAPHICS, DECRQM 1016, the Kitty graphics query, tmux detection) and `best_protocol()` |
| `src/kitty.rs` | Kitty graphics: zlib RGB tiles, z below text backgrounds, stable ids, Unicode placeholders for tmux, teardown |
| `src/sixel.rs` | Sixel encoder (fixed 256-colour palette, optional Bayer dither, RLE) |
| `src/iterm2.rs` | iTerm2 OSC 1337 inline PNG tiles |
| `src/blocks.rs` | `▀` half-block fallback with 24-bit colour |
| `src/tmux.rs` | DCS passthrough wrapping |
| `src/render.rs` | cell-aligned tiles, hashing, re-encoding only changed tiles in parallel, overlay restore, `teardown` |
| `src/text.rs`, `src/width.rs` | terminal text for the chrome; character cell widths |
| `src/decode.rs` | Sixel/OSC 1337/Kitty decoders and `VirtualScreen`, the model terminal used by tests and the e2e harness |

Protocol order when auto-detecting: Kitty → iTerm2 → Sixel → half-blocks.
Details per protocol: ARCHITECTURE.md, "Terminal protocols in one
paragraph each".

`cargo test -p cs-term` runs the encoders through the decoders, plus the
probe and input parser tests.
