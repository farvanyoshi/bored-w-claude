#!/usr/bin/env bash
# F9 (VERIFICATION.md): pages that try to use up memory must not end the
# browser. Each one is rendered headlessly under a 4 GiB address-space
# limit; cellsurf must exit 0 and write an image (the page itself may be
# replaced by its failure page).
#
#   tools/hostile-memory.sh [path/to/cellsurf]
set -euo pipefail
bin=${1:-target/release/cellsurf}
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT

python3 -c "open('$dir/text.html','w').write('<p>' + 'x' * 50_000_000)"
echo '<p>a<script>for (;;) document.write("<p>x</p>")</script>' >"$dir/write.html"
echo '<body><script>document.body.innerHTML = "<p>x</p>".repeat(25e6)</script>' >"$dir/inner.html"
echo '<body><p>a<script>for (var i = 0; i < 40; i++) document.body.appendChild(document.body.cloneNode(true))</script>' >"$dir/clone.html"
echo '<p>a<script>var a = []; for (;;) a.push({x: 1, y: [1, 2, 3], s: "abc" + a.length})</script>' >"$dir/heap.html"

fail=0
for page in text write inner clone heap; do
    set +e
    (ulimit -v 4194304 && RUST_BACKTRACE=0 timeout 120 "$bin" --engine native \
        --dump-png "$dir/$page.png" "file://$dir/$page.html") >"$dir/$page.log" 2>&1
    code=$?
    set -e
    if [ "$code" -eq 0 ] && [ -s "$dir/$page.png" ]; then
        echo "ok    $page"
    else
        echo "FAIL  $page (exit $code)"
        tail -5 "$dir/$page.log"
        fail=1
    fi
done
exit $fail
