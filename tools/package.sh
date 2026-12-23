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
tar -czf "$out/cellsurf-$target.tar.gz" -C "$stage" cellsurf
