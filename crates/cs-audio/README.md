# cs-audio: sound output

One mixer for the whole process. Each media element has a `Voice`: it takes
stereo samples at 48 kHz and knows how many have been heard, counting the
sound still inside the device. Video follows that clock.

| File | Contents |
|---|---|
| `src/lib.rs` | `Mixer`, `Voice`, `Tap` (a copy of what a voice plays, for recordings), the mixer's thread, the silent clock |
| `src/convert.rs` | `Convert`: any rate (windowed sinc), 1 to 8 channels down to 2, any speed at the same pitch (WSOLA) |
| `src/linux.rs` | ALSA's `default` device; `libasound.so.2` is loaded at run time, so the binary also starts where it is missing. PulseAudio and PipeWire are reached through it, or else through `pacat` or `pw-cat` |
| `src/mac.rs` | AudioToolbox audio queues |
| `examples/tone.rs` | a second of 440 Hz, to hear whether it works |

- The device opens when something starts to play and closes two seconds
  after the last sound. The thread sleeps the rest of the time.
- It is kept 50 ms ahead of the speakers; a voice holds half a second.
- Without a device, and with `CELLSURF_AUDIO=off`, sound goes nowhere at
  the right speed, so videos still play.
- Over SSH the sound comes out of the machine cellsurf runs on.
- `play_elsewhere` gives the samples to someone else in place of the device:
  the page process of `cs-remote`, which may open none.
- `unsafe` is used only to call ALSA and AudioToolbox, in `linux.rs` and
  `mac.rs`.

**Tests:** `cargo test --release -p cs-audio`, with `Mixer::manual()`,
which has no device and plays when told to. The devices need a machine:
ALSA was checked with PulseAudio's null sink by recording the tone. The
macOS code is type-checked with
`cargo clippy -p cs-audio --target aarch64-apple-darwin` and has not been
heard on a Mac yet.
