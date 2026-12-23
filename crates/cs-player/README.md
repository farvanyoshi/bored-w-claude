# cs-player: plays one media file

A `Player` downloads, decodes and times one file. The page's engine gives it
a `Loader` for the bytes, asks `tick()` for the time and the picture, and is
woken when either changes.

| File | Contents |
|---|---|
| `src/lib.rs` | `Player`, its state and the clock |
| `src/worker.rs` | the decoding thread: which packet next, seeking, catching up |
| `src/source.rs` | `Loader` and the download thread: reading a file while it arrives, byte ranges |
| `src/pixels.rs` | YUV to RGBA, made smaller on the way |

- **Sync.** The time is what the listener has heard, as `cs-audio` counts
  it. Without sound, or with the volume at 0, the sound isn't decoded and
  the caller's clock leads. Late pictures are decoded and not converted;
  more than a second behind, decoding goes on at the next key frame.
- **Seeking is exact**: from the key frame before the time up to it, and the
  sound starts at the sample.
- **Unseen pictures** (`set_pictures(false)`) are not decoded. The packets
  from the last key frame on are kept, so that they can come back.
- **Limits.** 48 MiB of the file are kept, 12 MiB ahead while playing and
  1 MiB while not; 0.4 s of sound and 6 pictures are decoded ahead; 32 MiB of
  packets of one track wait for the other. Connections that break are
  tried again twice. Memory is checked against `cs-mem`'s budget.
- A panic in a decoder ends that player with a failure. `in_player()` tells
  a panic hook that it is one of those.

**Tests:** `cargo test --release -p cs-player` plays the clips in
`tests/fixtures/media` with a clock and a mixer that the test moves: every
picture at its time, seeking, speed, mute, unseen pictures, slow, poor and
broken servers, and damaged files.
