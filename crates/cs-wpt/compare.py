#!/usr/bin/env python3
"""List the web-platform-tests that Chrome, Firefox and Safari all pass in
full and our native engine does not, the ones that matter most to real sites
first. The browsers' results are wpt.fyi's latest aligned stable runs.

    cargo run --release -p cs-wpt -- --write-baseline /tmp/passed.tsv \\
        --failures /tmp/failures.tsv
    crates/cs-wpt/compare.py /tmp/passed.tsv /tmp/failures.tsv > gaps.md

The two files together name every test that ran. Results are compared per
file: a test is listed if any of its subtests fail here. A browser's subtest
names are not compared, so the number of failing subtests is ours alone.
The runs are cached in ~/.cache/wptfyi (delete it for newer ones).
"""

import gzip
import json
import os
import re
import sys
import urllib.request
from collections import defaultdict
from pathlib import Path

RUNS = (
    "https://wpt.fyi/api/runs?label=stable&label=master&aligned"
    "&product=chrome&product=firefox&product=safari"
)
CACHE = Path.home() / ".cache/wptfyi"
ROOT = Path(os.environ.get("CS_WPT", Path.home() / "w3c/wpt"))

# (tier, group, pattern on the test's path). The first match wins, so the
# rare and the new come first. Tier 1: what most sites do. Tier 2: common in
# web apps. Tier 3: rare, old or new enough that sites don't depend on it.
GROUPS = [
    (3, "Grid lanes (masonry), new", r"css-grid/.*(grid-lanes|masonry)"),
    (3, "Vertical and orthogonal writing modes",
     r"^css/.*(writing-mode|vertical|orthogonal|wmvert|vertWM|-v(lr|rl)\b|_v(lr|rl)\b|\bv(lr|rl)-)"),
    (3, "XML, XHTML, namespaces, XPath, XSLT",
     r"^(dom|shadow-dom)/.*(xml|xhtml|xht$|namespace|NS\b|xpath|xslt|processing|doctype|DocumentType|createDocument)"),
    (3, "Rare or experimental fetch features",
     r"^fetch/(private-network|local-network|compression-dictionary|fetch-later|orb|corb|"
     r"connection-pool|stale-while|range|h1-parsing|http-cache/(split|partition)|"
     r"cross-origin-resource-policy|metadata|nosniff|security|wai-aria)"),
    (1, "DOM events (clicks, keys, dispatch)", r"^dom/events/"),
    (1, "DOM nodes (query, create, insert, mutation observers)", r"^dom/nodes/"),
    (1, "DOM lists and classList, abort signals", r"^dom/(lists|abort|collections)/"),
    (2, "DOM ranges and selection", r"^dom/ranges/"),
    (2, "DOM traversal", r"^dom/traversal/"),
    (2, "DOM, other", r"^dom/"),
    (1, "fetch() requests, responses, headers, bodies", r"^fetch/api/"),
    (1, "Fetching: content types, redirects, CORS", r"^fetch/(content-|redirect|origin|data-urls)"),
    (2, "Fetching: HTTP cache and the rest", r"^fetch/"),
    (1, "Flexbox alignment", r"css-flexbox/.*(align|justify|baseline|margin-auto|auto-margin)"),
    (1, "Flexbox sizing (basis, grow, shrink, min and max, gaps, ratios)",
     r"css-flexbox/.*(flex-basis|grow|shrink|min-|max-|size|sizing|width|height|gap|aspect)"),
    (2, "Flexbox absolute children", r"css-flexbox/.*(abspos|position)"),
    (1, "Flexbox, other (wrap, order, direction)", r"css-flexbox/"),
    (2, "Grid animation and interpolation", r"css-grid/(animation|.*interpolation)"),
    (1, "Grid alignment", r"css-grid/(alignment|.*(align|justify))"),
    (1, "Grid track sizing and definitions",
     r"css-grid/(grid-definition|layout-algorithm|track-sizing|.*(sizing|track|template|gap))"),
    (1, "Grid items and placement", r"css-grid/(grid-items|placement|grid-model)"),
    (2, "Subgrid", r"css-grid/subgrid"),
    (2, "Grid absolute children", r"css-grid/abspos"),
    (2, "Grid, other", r"css-grid/"),
    (2, "Shadow DOM (web components)", r"^shadow-dom/"),
    (3, "Other", r""),
]
TIERS = {
    1: "Most sites use these",
    2: "Common in web apps",
    3: "Rare, old or very new",
}


def fetch(url, name):
    path = CACHE / name
    if not path.exists():
        CACHE.mkdir(parents=True, exist_ok=True)
        with urllib.request.urlopen(url, timeout=300) as r:
            data = r.read()
        if data[:2] == b"\x1f\x8b":
            data = gzip.decompress(data)
        json.loads(data)  # never cache half a download
        path.write_bytes(data)
    return json.loads(path.read_bytes())


def passes(result):
    """Did a browser pass every part of a test? `result` is wpt.fyi's
    {"s": status letter, "c": [subtests passed, subtests]}."""
    if result is None or result["s"] not in ("O", "P"):
        return False
    passed, total = result["c"]
    return passed == total


def ours(passed_file, failures_file):
    """Test name to (complete, passed, total, message)."""
    tests = {}
    for line in Path(passed_file).read_text().splitlines():
        if line and not line.startswith("#"):
            name, passed = line.split("\t")
            tests[name] = (True, int(passed), int(passed), "")
    # the failures name every incomplete test, those passing in part too
    for line in Path(failures_file).read_text().splitlines():
        name, _kind, passed, total, message = (line.split("\t", 4) + [""])[:5]
        tests[name] = (False, int(passed), int(total), message)
    return tests


def needs_testdriver(name):
    """The runner can't click or type for a test (no testdriver)."""
    path = ROOT / name.split("?")[0]
    if ".any." in path.name or ".window." in path.name:
        path = path.with_name(path.name.split(".any.")[0].split(".window.")[0]
                              + (".any.js" if ".any." in path.name else ".window.js"))
    try:
        return b"testdriver" in path.read_bytes()
    except OSError:
        return False


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    runs = fetch(RUNS, "runs.json")
    browsers = [
        fetch(r["results_url"], f"{r['browser_name']}-{r['revision']}.json")
        for r in runs
    ]
    if len(browsers) != 3:
        sys.exit(f"expected 3 aligned runs, got {len(browsers)}")
    tests = ours(sys.argv[1], sys.argv[2])

    gaps = defaultdict(list)  # (tier, group) -> [(name, passed, total, message)]
    runner = []
    broken = []
    compared = complete = unknown = 0
    for name, (done, passed, total, message) in sorted(tests.items()):
        theirs = [b.get("/" + name) for b in browsers]
        if any(t is None for t in theirs):
            unknown += 1
            continue
        compared += 1
        if done:
            complete += 1
            continue
        if not all(map(passes, theirs)):
            continue
        row = (name, passed, total, message)
        if needs_testdriver(name):
            runner.append(row)
            continue
        if message.startswith(("crash", "timeout: worker")):
            broken.append(row)
        tier, group = next((t, g) for t, g, p in GROUPS if re.search(p, name))
        gaps[(tier, group)].append(row)

    order = list(dict.fromkeys((t, g) for t, g, _ in GROUPS))
    keys = sorted(gaps, key=lambda k: (k[0], -len(gaps[k]), order.index(k)))
    count = sum(map(len, gaps.values()))

    print("# Tests Chrome, Firefox and Safari pass and we don't\n")
    for r in runs:
        print(f"- {r['browser_name']} {r['browser_version']}, WPT "
              f"{r['revision']}, {r['time_start'][:10]}")
    print(f"\n{compared} of our tests are in all three runs ({unknown} are not). "
          f"We pass {complete} of them in full. All three browsers pass {count} "
          f"that we don't, and {len(runner)} more that our runner can't run "
          "(they need testdriver).\n")
    print("| Priority | Group | Tests |\n|---|---|---|")
    for tier, group in keys:
        print(f"| {tier} | {group} | {len(gaps[(tier, group)])} |")

    if broken:
        print(f"\n## Crashes and hangs ({len(broken)})\n")
        for name, _, _, message in broken:
            print(f"- `{name}`: {message}")

    tier = None
    for key in keys:
        if key[0] != tier:
            tier = key[0]
            print(f"\n## Priority {tier}: {TIERS[tier]}")
        rows = sorted(gaps[key], key=lambda r: (-(r[2] - r[1]), r[0]))
        print(f"\n### {key[1]} ({len(rows)})\n")
        for name, passed, total, message in rows:
            why = message.split(" | ")[0].replace("`", "'")[:120]
            print(f"- `{name}` {passed}/{total}: {why}")

    print(f"\n## Needs testdriver ({len(runner)})\n")
    for name, *_ in runner:
        print(f"- `{name}`")


if __name__ == "__main__":
    main()
