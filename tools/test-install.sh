#!/bin/sh
# Test install.sh against release files on disk: tools/test-install.sh DIR
# DIR holds this platform's cellsurf-TARGET.tar.gz (tools/package.sh).
set -eu
cd "$(dirname "$0")/.."
dist=$(cd "$1" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp "$dist"/cellsurf-*.tar.gz "$work/"
if command -v sha256sum >/dev/null 2>&1; then sum="sha256sum"; else sum="shasum -a 256"; fi
(cd "$work" && $sum cellsurf-*.tar.gz > SHA256SUMS)

export HOME="$work/home"
unset CELLSURF_HOME CELLSURF_CHROMIUM
mkdir "$HOME"
install() { CELLSURF_BASE_URL="file://$work" CELLSURF_INSTALL_DIR="$work/bin" sh -s -- --without-chromium < install.sh; }
fail() { echo "FAIL: $*" >&2; exit 1; }

install
"$work/bin/cellsurf" --version
echo "== upgrade over an existing copy"
install

echo "== private repository: curl is refused, so gh downloads"
mkdir "$work/fake"
printf '#!/bin/sh\nexit 22\n' > "$work/fake/curl"
cat > "$work/fake/gh" <<FAKE
#!/bin/sh
# gh release download -R REPO -p FILE -O OUT --clobber
while [ \$# -gt 0 ]; do
    case \$1 in -p) file=\$2 ;; -O) out=\$2 ;; esac
    shift
done
cp "$work/\$file" "\$out"
FAKE
chmod +x "$work/fake/curl" "$work/fake/gh"
rm "$work/bin/cellsurf"
PATH="$work/fake:$PATH" CELLSURF_INSTALL_DIR="$work/bin" sh -s -- --without-chromium < install.sh
"$work/bin/cellsurf" --version

echo "== Chromium only when chosen"
# a stand-in program that notes what it was asked to download
mkdir -p "$work/stub/cellsurf"
cat > "$work/stub/cellsurf/cellsurf" <<STUB
#!/bin/sh
[ "\$1" != --install-chromium ] || echo asked >> "$work/asked"
STUB
chmod +x "$work/stub/cellsurf/cellsurf"
for f in "$work"/cellsurf-*.tar.gz; do tar -czf "$work/stub/$(basename "$f")" -C "$work/stub" cellsurf; done
(cd "$work/stub" && $sum cellsurf-*.tar.gz > SHA256SUMS)
# choose WANT ANSWER [OPTION]: install on a terminal (none if ANSWER is -)
choose() {
    rm -f "$work/asked"
    CELLSURF_BASE_URL="file://$work/stub" CELLSURF_INSTALL_DIR="$work/bin" \
        python3 -I tools/on-tty.py "$2" sh -c "sh -s -- ${3:-} < install.sh" > "$work/out"
    if [ -e "$work/asked" ]; then got=yes; else got=no; fi
    [ "$got" = "$1" ] || { cat "$work/out"; fail "answer '$2' ${3:-}: Chromium $got, want $1"; }
}
choose no -
choose no ""
choose no n
choose yes y
choose yes YES
choose yes n --with-chromium
choose yes - --with-chromium
choose no y --without-chromium
mkdir -p "$HOME/.cellsurf/chromium/old"
choose yes -
choose no - --without-chromium
rm -r "$HOME/.cellsurf"

echo "== a tampered archive is refused and the old copy stays"
cp "$work/bin/cellsurf" "$work/before"
for f in "$work"/cellsurf-*.tar.gz; do echo x >> "$f"; done
if install; then fail "installed a tampered archive"; fi
cmp "$work/before" "$work/bin/cellsurf" || fail "the old copy changed"

echo "== a missing checksum is refused"
: > "$work/SHA256SUMS"
if install; then fail "installed without a checksum"; fi
echo "install.sh: all tests passed"
