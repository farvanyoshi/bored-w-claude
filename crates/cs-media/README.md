# cs-media: audio and video from scratch

Reads media files and decodes them to samples and pictures; encodes
both and writes WebM files. It plays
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
| `src/video/mod.rs` | `open(track)` gives a `Decoder` of `Frame`s: planar pictures with their colour matrix and range |
| `src/video/vp8.rs` | VP8 (its bit reader, transforms and tables are `cs-codec`'s, from WebP) |
| `src/video/vp8/encode.rs` | the VP8 encoder: one pass at a bit rate, whole macroblocks, vectors to a quarter of a pixel, the last picture as the only reference |
| `src/video/vp9/` | VP9: `header.rs`, `probs.rs` (probabilities and their adaptation), `block.rs` (partitions, modes, vectors), `token.rs`, `transform.rs`, `intra.rs`, `inter.rs` (scaled references), `filter.rs`, `tables.rs` |
| `src/video/{mc,edge}.rs` | motion compensation and edge filters for both |
| `examples/encode.rs` | raw pictures or samples to a WebM file |
| `examples/decode.rs` | a file to raw samples or pictures, for comparing with other decoders |
| `NOTICES.md` | licences of the reference decoders the tables come from |

## How exact it is

- VP9: 305 of libvpx's 306 test vectors for profiles 0 and 1, bit for bit.
  The other is 19,200 pixels wide, over the limit below.
- VP8: all 62 test vectors, bit for bit.
- PCM and FLAC are exact. MP3, Vorbis and Opus are within rounding of
  minimp3/ffmpeg, libvorbis and libopus (over 84 dB in the tests, whose
  references have 16 bits).

On one core of the test machine 1080p VP9 decodes at about 70 pictures a
second.

The VP8 encoder does about 50 to 100 pictures of 720p a second on one core,
and at 2.5 Mbit/s two synthetic clips come out as close to the original as
with libvpx in its real-time mode (28.9 and 31.9 dB against 28.9 and 31.4).
What a decoder shows is exactly what the encoder expects.

The Opus encoder writes 20 ms packets at a constant rate, more for sudden
sounds and three bytes for silence, some 300 times faster than real time. On
a synthetic tune it is 2 dB (128 kbit/s) to 3 dB (64) behind libopus: it has
no pitch filter and doesn't look for the best trade of time for frequency.

## Not here

- **H.264, H.265 and AAC**: their patents need a licence. A file that uses
  them is read, and the track says which codec it has.
- **AV1**, and VP9 with 10 or 12 bits (profiles 2 and 3).
- MP3 layers I and II and free-format MP3, chained Ogg streams (the first
  is played), encrypted files.

## Limits

Files are hostile input: there is no `unsafe`, a length is checked before
anything is allocated for it, and work per packet is bounded.

| | |
|---|---|
| picture | 8192 pixels a side, 4096×2304 in all |
| packet | 32 MiB |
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
`vp9-*` files are libvpx test vectors. `cs-fuzz` has three targets for this
crate: `media` (whole files), `sound` and `video` (packets).
