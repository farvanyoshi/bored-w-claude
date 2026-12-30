# cs-fuzz

The deterministic fuzzer (item A2 of the audit). It makes inputs from
grammar generators, byte mutators and the repository's own test files,
runs each in a worker process, minimises what fails, and keeps the fixed
findings as a regression corpus.

## Targets

| target | what it runs |
| --- | --- |
| `js-parse` | kelp's parser and early errors |
| `js-run` | kelp: compile and run, with jobs |
| `js-gc` | kelp: runs each program normally and with a collection every 7 allocations; console output and final variable values must agree (finds missing GC roots) |
| `regex` | kelp's regex compiler and matcher; captures in bounds |
| `json` | JSON.parse; stringify(parse(x)) is stable |
| `html` | tree builder and serializer; serializing again is stable (not checked for documents with `<plaintext>` or a form nested in a form: the specification says they cannot round-trip) |
| `css` | style sheets, selectors, declaration values |
| `layout` | the native engine without scripts; every box is finite |
| `svg` | random SVG documents (hostile numbers, path data, transforms, viewBoxes, gradients, clip paths, `use`/`symbol` with cycles, dashes, text, patterns, masks, markers, group opacity, `<image>`) laid out and painted at two scales; every box and every polygon is finite and in range; the same markup parsed as an SVG image and drawn at three sizes |
| `page` | the native engine with scripts calling the DOM |
| `policy` | the native engine: pages with frames in frames (`srcdoc`, `sandbox`), content security policies, nonces, integrity, and scripts that reach into other frames, navigate, remove or rewrite them |
| `image` | PNG, JPEG, GIF, BMP, WebP decoders; sizes agree |
| `webp` | WebP: VP8, VP8L, ALPH, VP8X and ANMF, mutated inside valid containers (seeds: the WebP fixtures, mutated whole, one chunk mutated with sizes fixed up, or reassembled into random extended files); every frame is the canvas size and the first is the still image |
| `media` | WebM, MP4, Ogg, FLAC, MP3 and WAV files, damaged whole, then played and seeked; samples and pictures have the sizes they should |
| `sound` | MP3, Vorbis, Opus, FLAC and PCM packets, damaged after the container is read so that the damage reaches the decoder; every sample is finite |
| `video` | VP8, VP9 and AV1 packets, damaged, dropped and mixed the same way; every picture has the size it says |
| `vtt` | files of subtitles (WebVTT); times and places are in range, and removing tags adds no text |
| `feed` | WebM and MP4 in pieces, damaged, moved, cut and removed as a page can (Media Source Extensions), then read and seeked; times go up |
| `encode` | pictures and sound encoded, written to WebM and decoded again; every picture is the one the encoder expects |
| `inflate` | zlib, raw deflate, gzip and Brotli streams |
| `font` | TrueType/OpenType/CFF/WOFF parsing, instances, outlines, shaping and colour glyphs (system fonts and `tests/golden/fonts` as seeds) |
| `shape` | text of any script and direction: line breaks, runs, shaping in `tests/golden/fonts`, text for terminals; every glyph has its place in the text, in order |
| `url` | URL parser; serializing parses back to itself |
| `cookie` | Set-Cookie into the jar; no control characters come out |
| `http` | HTTP/1.1 responses from a local server: framing, encodings |
| `term` | terminal input decoder: read whole or in pieces, the same keys |
| `h2` | HTTP/2 from a local server: frames in any order, broken header blocks |
| `ws` | WebSocket frames from a local server, whole, cut up and wrong; no message over the limit |
| `hpack` | HTTP/2 header blocks; what is decoded survives a round trip, within the limit |
| `text` | Content-Disposition, Content-Type, caching, HSTS and sign-in headers, dates, charsets, data: URLs, download names, damaged cookie and HTTPS-only files |
| `zstd` | Zstandard streams, within the limit |
| `xz` | xz files (the Chromium download) |
| `screen` | page text on its way to the terminal: bars, title, clipboard, log, text mode; no control character gets through |
| `filters` | block lists (ad blocking) and requests; more rules never block less |
| `shader` | WebGL shaders: compiled, linked and drawn with, within the time given |
| `webgl` | calls of WebGL's methods with plausible and wild arguments; objects stay within their memory and give it back |
| `remote` | what a page process says to the browser (Linux): whole and damaged messages, cut anywhere; no `file:` address that the user didn't open reaches the shell |
| `form` | form fields: values, limits, steps and validity of every input type; cleaning a value twice is cleaning it once, and dates and numbers read back as written |

Slow targets get fewer inputs: a target runs `iters * weight / 10` inputs
(`layout` 2, `h2` 2, `ws` 2, `js-gc` 3, `svg` 3, `page` 1, `policy` 1, `http` 3, `font`, `shader`,
`webgl` and `video` 5, `encode` 2, the rest 10).

The JavaScript generator makes programs that parse: about 95% of its
unmutated output does.

## What counts as a finding

- a panic anywhere, even one the browser would contain (a panic the
  browser raises on purpose, over the memory budget, is not a finding);
- the worker dying (a stack overflow, an abort, a signal) or not
  answering within the timeout (a hang);
- the target's oracle saying the result is wrong: round trips that must be
  stable, sizes that must agree, boxes that must be finite.

## Determinism

An input depends only on the seed, the target and its index, so the same
seed gives the same log, byte for byte: the log has no times, and each
target line carries a digest of its generated inputs. Scripts are stopped
by kelp's instruction budget, never by the clock. Progress goes to stderr.

## Isolation

Each input runs in a worker process (`cs-fuzz worker`), reused until it
dies. The worker runs the input on a thread with an 8 MiB stack, as the
browser's main thread has, under a 6 GiB address-space `ulimit`, with the
browser's 1 GiB memory budget set. A crash costs one input.

## Commands

```
cs-fuzz run [--seed N] [--iters N] [--targets a,b] [--jobs N]
            [--timeout SECS] [--out DIR] [--no-minimize]
cs-fuzz replay [--jobs N] [--timeout SECS]
cs-fuzz min TARGET FILE [-o OUT]
cs-fuzz show TARGET SEED INDEX > x.in
cs-fuzz try TARGET FILE
cs-fuzz list
```

`run` prints the log, writes `log.txt`, `report.md` and `findings/` under
`--out` (default `target/fuzz`), and exits 1 on any finding.

## When it finds something

1. `cs-fuzz show TARGET SEED INDEX > x.in`, then `cs-fuzz min TARGET x.in`
   (a campaign already writes `findings/*.min.in`).
2. Fix the bug.
3. Copy the `.min.in` to `corpus/<target>/<name>.in`, named after what it
   caught. `cs-fuzz replay` and `cargo test -p cs-fuzz` then keep it fixed.

An unfixed finding goes into `corpus/known.tsv` with its signature and a
reason; replay then requires it to keep failing the same way, and tells
you when it starts to pass.

## Not covered

Anything that needs a window, a network or a real font stack: painting to
a terminal, TLS, the CEF backend. Mutation is blind to coverage
([`fuzz/`](../../fuzz/README.md) runs these targets coverage-guided). Timing
and thread races are not explored, and the fuzzer finds only what its
oracles can see.
