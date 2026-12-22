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

install() { CELLSURF_BASE_URL="file://$work" CELLSURF_INSTALL_DIR="$work/bin" sh < install.sh; }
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
PATH="$work/fake:$PATH" CELLSURF_INSTALL_DIR="$work/bin" sh < install.sh
"$work/bin/cellsurf" --version

echo "== a tampered archive is refused and the old copy stays"
cp "$work/bin/cellsurf" "$work/before"
for f in "$work"/cellsurf-*.tar.gz; do echo x >> "$f"; done
if install; then fail "installed a tampered archive"; fi
cmp "$work/before" "$work/bin/cellsurf" || fail "the old copy changed"

echo "== a missing checksum is refused"
: > "$work/SHA256SUMS"
if install; then fail "installed without a checksum"; fi
echo "install.sh: all tests passed"
