# cs-media: audio and video from scratch

Reads media files and decodes their sound, encodes Opus and writes WebM
files. Pictures are the work of [`cs-video`](../cs-video/), a crate of its own
because this one is built to be small and that one to be fast. It plays
nothing by itself: the engine that uses it owns the clock, the speakers and
the screen.

| File | Contents |
|---|---|
| `src/lib.rs` | `Source` (random access to a file that may still be downloading), `Track`, `Packet`, `Codec`, `Error` |
| `src/demux/mod.rs` | `open(source)` finds the format and gives a `Demuxer`: tracks, packets in file order, `seek`; the buffered `Reader` |
| `src/demux/mkv.rs` | WebM and Matroska: cues (or hopping over clusters without them), lacing, header stripping, files that are still being written |
| `src/demux/mp4.rs` | MP4 and QuickTime: sample tables, fragments, edit lists |
| `src/demux/{ogg,flac,mp3,wav}.rs` | Ogg (Opus, Vorbis, FLAC), bare FLAC, bare MP3 (ID3, Xing/LAME, VBRI), WAV |
| `src/segments.rs` | `Segments`: cuts a WebM or fragmented MP4 stream that arrives in pieces into set-up data and segments (Media Source Extensions) |
| `src/mux.rs` | `WebmWriter`: packets to a WebM file, whole or in parts while it is recorded |
| `src/audio/mod.rs` | `open(track)` gives a `Decoder` of interleaved `f32`; `Stream` adds the time and drops encoder padding |
| `src/audio/{pcm,flac,mp3,vorbis}.rs`, `mdct.rs`, `mp3_tables.rs` | the sound codecs, and the transform Vorbis and Opus share |
| `src/audio/opus/` | Opus: `range.rs` (entropy coder), `silk.rs` (speech), `celt.rs` and `bands.rs` (music), `mod.rs` (packets, hybrid, switching, surround), `encode.rs` (an encoder that uses CELT alone) |
| `src/webvtt.rs` | reads files of subtitles: `parse` gives the cues, `spans` the text of one without its tags |
| `src/video.rs` | `open(track)` gives a `Decoder` of `Frame`s; the decoders themselves are [`cs-video`](../cs-video/) |
| `examples/encode.rs` | raw pictures or samples to a WebM file |
| `examples/decode.rs` | a file to raw samples or pictures, for comparing with other decoders |
| `NOTICES.md` | licences of the reference decoders the tables come from |

## How exact it is

- Video is exact, see [`cs-video`](../cs-video/README.md).
- PCM and FLAC are exact. MP3, Vorbis and Opus are within rounding of
  minimp3/ffmpeg, libvorbis and libopus (over 84 dB in the tests, whose
  references have 16 bits).

The Opus encoder writes 20 ms packets at a constant rate, more for sudden
sounds and three bytes for silence, some 300 times faster than real time. On
a synthetic tune it is 2 dB (128 kbit/s) to 3 dB (64) behind libopus: it has
no pitch filter and doesn't look for the best trade of time for frequency.

## Not here

- **H.264, H.265 and AAC**: their patents need a licence. A file that uses
  them is read, and the track says which codec it has.
- MP3 layers I and II and free-format MP3, chained Ogg streams (the first
  is played), encrypted files.

## Limits

Files are hostile input: there is no `unsafe`, a length is checked before
anything is allocated for it, and work per packet is bounded.

| | |
|---|---|
| packet | 32 MiB |
| a file of subtitles | 4 MiB, 20,000 cues; the rest is left out |
| sound | 8 channels, 384 kHz |
| Matroska header element | 16 MiB |
| a segment of a stream in pieces | 64 MiB |

After damage a video decoder waits for the next key frame, and an audio
decoder goes on with the next packet.

## Tests

`cargo test --release -p cs-media`. `tests/files.rs` checks every format
and codec on `/tests/fixtures/media`: exact samples or pictures, the same
sound from every container, sample-accurate seeking, damaged files. The
clips are made by `tools/gen_media.sh`, which needs ffmpeg; the `vp8-*` and
`vp9-*` files are libvpx test vectors. For the `av1-*` files it also needs
aomenc. `cs-fuzz` has three targets for this crate: `media` (whole files),
`sound` and `video` (packets).
