#!/usr/bin/env bash
# Fetch the CEF (Chromium Embedded Framework) binary distribution and lay it
# out exactly the way the `cef-dll-sys` build script expects to find it under
# $CEF_PATH/<cef-version>/cef_<os>_<arch>/ (plus an archive.json marker).
#
# Why this exists: cef-dll-sys can download CEF by itself, but its HTTP client
# ships its own root certificates. Behind a TLS-intercepting proxy (corporate
# networks, CI sandboxes) that download fails. This script uses curl, which
# uses the system trust store and honours HTTPS_PROXY.
set -euo pipefail

CEF_VERSION="${CEF_VERSION:-156.0.15}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CEF_PATH="${CEF_PATH:-$ROOT/.cache/cef}"
CDN="${CEF_DOWNLOAD_URL:-https://cef-builds.spotifycdn.com}"

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64)  PLATFORM=linux64;    OS=linux; ARCH=x86_64 ;;
  Linux-aarch64) PLATFORM=linuxarm64; OS=linux; ARCH=aarch64 ;;
  Darwin-arm64)  PLATFORM=macosarm64; OS=macos; ARCH=aarch64 ;;
  Darwin-x86_64) PLATFORM=macosx64;   OS=macos; ARCH=x86_64 ;;
  *) echo "unsupported platform $(uname -s)-$(uname -m)" >&2; exit 1 ;;
esac

LOCATION="$CEF_PATH/$CEF_VERSION"
DEST="$LOCATION/cef_${OS}_${ARCH}"
if [ -f "$DEST/archive.json" ]; then
  echo "CEF $CEF_VERSION already installed at $DEST"
  exit 0
fi

echo "Looking up CEF $CEF_VERSION ($PLATFORM) in $CDN/index.json ..."
read -r NAME SHA1 < <(curl -fsSL "$CDN/index.json" | python3 -c '
import json, sys
platform, prefix = sys.argv[1], sys.argv[2] + "+"
for v in json.load(sys.stdin)[platform]["versions"]:
    if v["cef_version"].startswith(prefix):
        f = next(f for f in v["files"] if f["type"] == "minimal")
        print(f["name"], f["sha1"]); break
else:
    sys.exit("version not found")
' "$PLATFORM" "$CEF_VERSION")

mkdir -p "$LOCATION"
ARCHIVE="$LOCATION/$NAME"
CACHED="$ROOT/.cache/cef-download/cef_minimal.tar.bz2"
if [ ! -f "$ARCHIVE" ] && [ -f "$CACHED" ] && [ "$(sha1sum "$CACHED" | cut -d' ' -f1)" = "$SHA1" ]; then
  mv "$CACHED" "$ARCHIVE"
fi
if [ ! -f "$ARCHIVE" ] || [ "$(sha1sum "$ARCHIVE" | cut -d' ' -f1)" != "$SHA1" ]; then
  # '+' must be percent-encoded in the CDN path.
  URL="$CDN/$(printf '%s' "$NAME" | sed 's/+/%2B/g')"
  echo "Downloading $URL"
  curl -fL --retry 4 -o "$ARCHIVE" "$URL"
fi
echo "Verifying SHA1 ..."
[ "$(sha1sum "$ARCHIVE" | cut -d' ' -f1)" = "$SHA1" ] || { echo "SHA1 mismatch" >&2; exit 1; }

echo "Extracting ..."
tar -xjf "$ARCHIVE" -C "$LOCATION"
EXTRACTED="$LOCATION/${NAME%.tar.bz2}"
rm -rf "$DEST"
mv "$EXTRACTED/Release" "$DEST"
if [ "$OS" != macos ]; then
  mv "$EXTRACTED/Resources/"* "$DEST/"
fi
for item in CMakeLists.txt cmake include libcef_dll CREDITS.html; do
  mv "$EXTRACTED/$item" "$DEST/$item"
done
rm -rf "$EXTRACTED" "$ARCHIVE"
printf '{\n  "type": "minimal",\n  "name": "%s",\n  "sha1": "%s"\n}' "$NAME" "$SHA1" > "$DEST/archive.json"
echo "CEF installed at $DEST"
