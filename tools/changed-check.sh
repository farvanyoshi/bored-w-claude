#!/usr/bin/env bash
# Quick local check: run the tests of the crates a change touches, plus the
# crates that depend on them. Not a replacement for tools/gate.sh: CI and the
# full gate still run everything before a merge.
#
#   tools/changed-check.sh            # against origin/main
#   BASE=origin/other tools/changed-check.sh
#
# Prints what it will test first. If the change touches the workspace itself
# (Cargo files, toolchain, CI or tools), it says to run tools/gate.sh instead.
set -euo pipefail
cd "$(dirname "$0")/.."

BASE=${BASE:-origin/main}
NATIVE=(--workspace --exclude cs-cef --no-default-features)

# Files changed on this branch, plus uncommitted and new files.
changed=$( { git diff --name-only "$BASE...HEAD" 2>/dev/null || true
             git diff --name-only HEAD 2>/dev/null || true
             git ls-files --others --exclude-standard; } | sort -u)

if [ -z "$changed" ]; then
    echo "No changed files against $BASE; nothing to check."
    exit 0
fi

if echo "$changed" | grep -qvE '^(crates/|tests/|bench/)' ; then
    if echo "$changed" | grep -qE '^(Cargo\.(toml|lock)|rust-toolchain\.toml|\.cargo/|\.github/|tools/)' ; then
        echo "The change touches the workspace, CI or tools: run tools/gate.sh."
        exit 2
    fi
fi

# Map changed files to crates, then add every crate that depends on them.
crates=$(python3 - "$changed" <<'PY'
import json, subprocess, sys
changed = sys.argv[1].split()
meta = json.loads(subprocess.check_output(
    ["cargo", "metadata", "--no-deps", "--format-version", "1"]))
members = {p["name"]: p for p in meta["packages"]}
direct = set()
for f in changed:
    parts = f.split("/")
    if len(parts) > 1 and parts[0] == "crates" and parts[1] in members:
        direct.add(parts[1])
    elif parts[0] in ("tests", "bench"):
        pass  # shared test data: picked up by the crates that read it
# Reverse dependencies inside the workspace.
rev = {n: set() for n in members}
for n, p in members.items():
    for d in p["dependencies"]:
        if d["name"] in rev:
            rev[d["name"]].add(n)
todo, seen = list(direct), set(direct)
while todo:
    c = todo.pop()
    for r in rev.get(c, ()):
        if r not in seen:
            seen.add(r); todo.append(r)
seen.discard("cs-cef")  # excluded everywhere else, see gate.sh
print(" ".join(sorted(seen)))
PY
)

if [ -z "$crates" ]; then
    echo "No crate changed (only tests or bench data). Running fmt only."
    cargo fmt --all -- --check
    exit 0
fi

echo "Testing: $crates"
cargo fmt --all -- --check
args=()
for c in $crates; do args+=(-p "$c"); done
cargo test "${args[@]}" --release --no-default-features --no-fail-fast
echo "changed-check passed for: $crates (run tools/gate.sh before merging)"
