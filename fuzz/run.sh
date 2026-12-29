#!/usr/bin/env bash
# Coverage-guided fuzzing of one cs-fuzz target.
#
#   fuzz/run.sh TARGET [SECONDS] [libFuzzer options...]
#
# TARGET is a name from `cs-fuzz list`. SECONDS defaults to 300.
# Needs nightly Rust and cargo-fuzz (see README.md). Exits non-zero on a
# finding, whose input is left in fuzz/artifacts/TARGET/.
set -euo pipefail
cd "$(dirname "$0")/.."

target=${1:?usage: fuzz/run.sh TARGET [SECONDS]}
seconds=${2:-300}
shift $(($# > 1 ? 2 : 1))

cargo build -q --release -p cs-fuzz
cs_fuzz=${CARGO_TARGET_DIR:-target}/release/cs-fuzz
"$cs_fuzz" list | grep -q "^$target " || { echo "unknown target $target" >&2; exit 2; }

# start from inputs cs-fuzz's own generators and mutators make
seeds=fuzz/seeds/$target corpus=fuzz/corpus/$target artifacts=fuzz/artifacts/$target
mkdir -p "$seeds" "$corpus" "$artifacts"
if [ -z "$(ls -A "$seeds")" ]; then
    for i in $(seq 0 199); do
        "$cs_fuzz" show "$target" 1 "$i" >"$seeds/$i"
    done
fi
regressions=crates/cs-fuzz/corpus/$target
[ -d "$regressions" ] && cp "$regressions"/*.in "$seeds"/ 2>/dev/null || true

CS_FUZZ_TARGET=$target cargo +nightly fuzz run target "$corpus" "$seeds" -- \
    -artifact_prefix="$artifacts/" -max_total_time="$seconds" \
    -timeout=25 -rss_limit_mb=4096 -max_len=131072 "$@"
