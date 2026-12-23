#!/usr/bin/env python3
"""Refresh crates/cs-net/src/psl.txt from the Public Suffix List.

    tools/update-psl.py [FILE]    # FILE: a downloaded list, or fetch it

One rule a line, names in Punycode, sorted by byte so that cs-net can search
it in place. The list is under the Mozilla Public License 2.0.
"""
import pathlib
import sys
import urllib.request

URL = "https://publicsuffix.org/list/public_suffix_list.dat"
OUT = pathlib.Path(__file__).parent.parent / "crates/cs-net/src/psl.txt"


def ascii(rule):
    return ".".join(
        label if label.isascii() else "xn--" + label.encode("punycode").decode()
        for label in rule.lower().split(".")
    )


if len(sys.argv) > 1:
    text = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
else:
    text = urllib.request.urlopen(URL).read().decode("utf-8")
rules = {
    ascii(line.split()[0])
    for line in text.splitlines()
    if line.strip() and not line.startswith("//")
}
assert len(rules) > 9000, "that isn't the whole list"
OUT.write_text("\n".join(sorted(rules)) + "\n", encoding="ascii")
print(f"{len(rules)} rules")
