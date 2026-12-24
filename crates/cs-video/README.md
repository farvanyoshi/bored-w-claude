# cs-video: video codecs from scratch

Packets to pictures: VP8, VP9 and AV1, and a VP8 encoder. `cs-media` reads
the files and picks the decoder; `cs-player` shows the pictures in time.

| File | Contents |
|---|---|
| `src/lib.rs` | the `Decoder` trait, and `Frame`: planar pictures of 8 bits with their colour matrix and range |
| `src/vp8.rs` | VP8 (its bit reader, transforms and tables are `cs-codec`'s, from WebP) |
| `src/vp8/encode.rs` | the VP8 encoder: one pass at a bit rate, whole macroblocks, vectors to a quarter of a pixel, the last picture as the only reference |
| `src/vp9/` | VP9: `header.rs`, `probs.rs` (probabilities and their adaptation), `block.rs` (partitions, modes, vectors), `token.rs`, `transform.rs`, `intra.rs`, `inter.rs` (scaled references), `filter.rs`, `tables.rs` |
| `src/av1/` | AV1: `header.rs` (sequences and pictures), `symbol.rs` (entropy coder), `block.rs` (partitions and modes), `mv.rs` (which vectors are likely), `recon.rs` (coefficients), `transform.rs`, `intra.rs`, `inter.rs` (prediction, warps, masks), then what is done to whole pictures: `filter.rs` (edges), `cdef.rs`, `restore.rs`, `grain.rs`; `size.rs`, `tables.rs` |
| `src/{mc,edge}.rs` | motion compensation and edge filters for VP8 and VP9 |

Licences of the reference decoders the tables come from are in
[`cs-media/NOTICES.md`](../cs-media/NOTICES.md).

## How exact it is

- VP9: 305 of libvpx's 306 test vectors for profiles 0 and 1, bit for bit.
  The other is 19,200 pixels wide, over the limit below.
- VP8: all 62 test vectors, bit for bit.
- AV1: 52 clips of libaom, SVT-AV1 and rav1e that use all kinds of tools
  (8 and 10 bits, 4:0:0 to 4:4:4, lossless, scaled references, superres,
  screen content, tiles, film grain), bit for bit what libdav1d decodes.

On one core of the test machine 1080p VP9 decodes at about 70 pictures a
second, and AV1 at about 25. Up to four threads share the filters of large AV1
pictures, which makes that about 35.

The VP8 encoder does about 50 to 100 pictures of 720p a second on one core,
and at 2.5 Mbit/s two synthetic clips come out as close to the original as
with libvpx in its real-time mode (28.9 and 31.9 dB against 28.9 and 31.4).
What a decoder shows is exactly what the encoder expects.

## Not here

- **H.264 and H.265**: their patents need a licence.
- AV1 with 12 bits, and VP9 with 10 or 12 (profiles 2 and 3). AV1 with 10
  is shown with 8.
- Threads for the tiles of a picture, which would help large AV1 pictures
  most.

## Limits

Packets are hostile input: there is no `unsafe`, sizes are checked before
anything is allocated, and work per packet is bounded.

| | |
|---|---|
| picture | 8192 pixels a side, 4096×2304 in all |
| pictures in an AV1 packet | 32, of them 8 shown |

After damage a decoder waits for the next key frame.

## Size

The program has a size budget, and decoders are easily half table lookups and
half unrolled loops. What runs once for a block or more rarely is therefore
called, not copied into its callers (`#[inline(never)]` on the readers of
symbols, the steps of the transforms and their like): that saved a third of the code and
cost no time that could be measured.

## Tests

`cargo test --release -p cs-video -p cs-media`: transforms, filters and tables
here, and whole clips against the digests of the reference decoders in
`cs-media/tests/files.rs`. The `video` target of `cs-fuzz` damages packets.
