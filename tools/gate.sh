#!/usr/bin/env bash
# Run every check CI runs (except the Chromium build and the hostile-memory
# job), in CI's order. Exits non-zero on the first failure.
#
#   tools/gate.sh                 # check only
#   tools/gate.sh --push BRANCH   # check, then push HEAD to origin/BRANCH
#
# TEST262 points at a test262 checkout at the commit pinned in
# .github/workflows/ci.yml (default: ~/tc39/test262).
set -euo pipefail
cd "$(dirname "$0")/.."

NATIVE=(--workspace --exclude cs-cef --no-default-features)
TEST262=${TEST262:-$HOME/tc39/test262}

step() { printf '\n== %s\n' "$*"; }

step fmt
cargo fmt --all -- --check
step clippy
cargo clippy "${NATIVE[@]}" --all-targets --release -- -D warnings
# type-checks the Chromium engine without the CEF download
cargo clippy -p cs-cef --features cef/dox --all-targets --release -- -D warnings
step tests
cargo test "${NATIVE[@]}" --release --no-fail-fast
step docs
RUSTDOCFLAGS="-D warnings" cargo doc "${NATIVE[@]}" --no-deps
step "GC stress"
KELP_GC_STRESS=7 cargo test --release -p cs-native
step "test262 baseline"
[ -d "$TEST262/test" ] || { echo "no test262 checkout at $TEST262"; exit 1; }
cargo run --release -p kelp --bin test262 -- --root "$TEST262" \
    --baseline crates/kelp/test262/baseline.tsv
cargo run --release -p kelp --bin test262 -- --root "$TEST262" \
    --list crates/kelp/test262/intl402.txt

step "all checks passed"
if [ "${1:-}" = "--push" ]; then
    branch=${2:?--push needs a branch name}
    for i in 1 2 3 4; do
        git push -u origin "HEAD:$branch" && exit 0
        sleep $((2 ** i))
    done
    exit 1
fi
