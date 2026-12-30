# Coverage-guided fuzzing

`cs-fuzz` ([`crates/cs-fuzz`](../crates/cs-fuzz/README.md)) is deterministic
and blind to coverage. This runs the same targets under
[cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) (libFuzzer with
AddressSanitizer), which keeps every input that reaches new code and mutates
that. It shares cs-fuzz's targets, oracles and memory and stack limits.

It is a workspace of its own, with its own `Cargo.lock`. Nothing in it is
built by the main workspace or CI, or shipped, and its outside crates are not
cellsurf's dependencies.

## Setup (once per machine)

```bash
rustup toolchain install nightly --profile minimal
cargo install cargo-fuzz --locked
```

`rust-toolchain.toml` still pins everything else; only `cargo +nightly fuzz`
uses nightly.

## Run

```bash
fuzz/run.sh image            # 5 minutes
fuzz/run.sh shader 3600      # an hour
fuzz/run.sh html 600 -jobs=4 -workers=4
```

The argument is any name from `cargo run -p cs-fuzz -- list`. Start with
the ones that read bytes from the network and are the largest or newest:

| target | why first |
| --- | --- |
| `image`, `webp` | every page sends images |
| `font` | web fonts are large binary files with offsets everywhere |
| `inflate`, `zstd` | every response can be compressed |
| `video` | our own VP8, VP9 and AV1 decoders |
| `shader`, `webgl` | a compiler and a rasterizer a page programs directly |
| `html`, `css` | every page |

`fuzz/corpus/`, `fuzz/seeds/` and `fuzz/artifacts/` are not committed.

## When it finds something

The run stops and names the input under `fuzz/artifacts/TARGET/`. Then, as
for any cs-fuzz finding:

```bash
cargo run --release -p cs-fuzz -- try TARGET FILE    # does it fail without the sanitizer?
cargo run --release -p cs-fuzz -- min TARGET FILE -o x.in
```

Fix the bug and copy `x.in` to `crates/cs-fuzz/corpus/TARGET/`, so
`cargo test` keeps it fixed. **If it could be a security bug, keep the input
and the description out of the public repository and its issues** until the
fix is merged.

`crates/kelp` is Gemini's: do not fix it from here;
report its findings in an issue, or privately if they are security bugs.
