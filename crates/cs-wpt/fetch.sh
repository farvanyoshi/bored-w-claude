#!/usr/bin/env bash
# Get web-platform-tests at the commit the baseline was made with (only the
# directories `wpt` runs and what they load).
#
#   crates/cs-wpt/fetch.sh [DIR]     # default: ~/w3c/wpt
set -euo pipefail

SHA=8c16136a970abdf7ae5ad3a2075531311a569e39
DIR=${1:-${CS_WPT:-$HOME/w3c/wpt}}

[ -d "$DIR/.git" ] || git init -q "$DIR"
cd "$DIR"
git remote get-url origin >/dev/null 2>&1 ||
    git remote add origin https://github.com/web-platform-tests/wpt
git sparse-checkout set resources common fonts images interfaces tools docs \
    css/support css/reference css/fonts html/resources dom shadow-dom css/css-flexbox css/css-grid fetch
# the runner overwrites resources/testharnessreport.js
git checkout -q -- . 2>/dev/null || true
git cat-file -e "$SHA^{commit}" 2>/dev/null ||
    GIT_LFS_SKIP_SMUDGE=1 git fetch -q --depth 1 --filter=blob:none origin "$SHA"
GIT_LFS_SKIP_SMUDGE=1 git checkout -q "$SHA"
echo "web-platform-tests $SHA in $DIR"
