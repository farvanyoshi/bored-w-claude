#!/usr/bin/env bash
# Check a cellsurf program on a machine without Chromium: it opens a page in
# the native engine, then downloads Chromium and opens the page in it.
#
#   tools/clean-check.sh path/to/cellsurf
#
# As root in a Linux container, the pages are opened by an ordinary user, as
# Chromium's sandbox needs; root installs the system libraries Chromium needs,
# with the command cellsurf prints. Docker must allow user namespaces:
# --security-opt seccomp=unconfined.
set -euo pipefail
cellsurf=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export HOME=$work
unset CELLSURF_HOME CELLSURF_CHROMIUM
cd "$work"
as_user=
if [ "$(id -u)" = 0 ] && [ "$(uname)" = Linux ]; then
  chown 12345:12345 "$work"
  as_user="setpriv --reuid=12345 --regid=12345 --clear-groups"
fi
cat > page.html <<'HTML'
<!doctype html><title>t</title><h1 style="background:#08f">Hello</h1>
<script>console.log('height', document.querySelector('h1').offsetHeight > 10,
  'chromium', navigator.userAgent.includes('Chrome/'))</script>
HTML

# open_page ENGINE WANT: the page's script ran, its layout is right, and
# there is a picture
open_page() {
  rm -f out.png out.txt
  $as_user "$cellsurf" --engine "$1" --dump-png out.png --dump-console out.txt "file://$work/page.html" || return
  grep -q "height true chromium $2" out.txt && [ "$(wc -c < out.png)" -gt 2000 ] || {
    echo "$1: wrong output"; cat out.txt; ls -l; return 1
  }
  echo "$1: ok"
}

open_page native false
[ ! -e .cellsurf/chromium ] || { echo "the native engine downloaded Chromium"; exit 1; }
if [ "$as_user" ]; then
  # root is told why not, before the download
  "$cellsurf" --engine cef --dump-png out.png page.html 2>&1 | tee error.txt || true
  grep -q "runs as root. Start cellsurf as an ordinary user" error.txt && ! grep -q downloading error.txt || exit 1
  if open_page cef true 2> error.txt; then
    echo "Chromium's libraries were already there"
  else
    cat error.txt
    install=$(sed -n 's/^ *sudo //p' error.txt)
    [ -n "$install" ] || { echo "no advice"; exit 1; }
    DEBIAN_FRONTEND=noninteractive timeout 1200 sh -c "$install" > install.txt 2>&1 < <(yes 2> /dev/null) || { tail install.txt; exit 1; }
  fi
fi
if ! open_page cef true; then
  tail -n 50 .cellsurf/*.log
  exit 1
fi
# installed: starts at once, without the download
$as_user "$cellsurf" --install-chromium 2>&1 | grep . && { echo "downloaded again"; exit 1; }
du -sh .cellsurf/chromium
