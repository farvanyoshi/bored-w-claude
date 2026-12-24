#!/bin/sh
# Pack a built cellsurf as a release archive: tools/package.sh TARGET OUTDIR
set -eu
cd "$(dirname "$0")/.."
target=$1 out=$2
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/cellsurf" "$out"
cp "target/$target/release/cellsurf" LICENSE README.md "$stage/cellsurf/"
cp crates/cs-media/NOTICES.md "$stage/cellsurf/NOTICES.md"
# strip here: Cargo ignores its `strip` setting once packages have profile
# overrides, as ours do
strip "$stage/cellsurf/cellsurf"
# the size budget of crates/cellsurf/tests/budget.rs holds for what we ship
limit=$(sed -n 's/.*("binary", "MiB", \([0-9.]*\)).*/\1/p' crates/cellsurf/tests/budget.rs)
size=$(wc -c < "$stage/cellsurf/cellsurf")
awk -v s="$size" -v l="$limit" -v t="$target" 'BEGIN {
    printf "%s: %.1f MiB, limit %s\n", t, s / 1048576, l
    exit !(l > 0 && s <= l * 1048576)
}' || { echo "package.sh: the program is over the size limit" >&2; exit 1; }
tar -czf "$out/cellsurf-$target.tar.gz" -C "$stage" cellsurf
