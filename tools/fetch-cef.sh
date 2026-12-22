#!/usr/bin/env bash
# Download Chromium into .cache/chromium (see crates/cs-cef/src/install.rs).
set -euo pipefail
cd "$(dirname "$0")/.."
exec cargo run --release -- --install-chromium
