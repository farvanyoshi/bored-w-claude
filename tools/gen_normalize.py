#!/usr/bin/env python3
"""Generate crates/kelp/src/normalize_data.rs: the tables behind
String.prototype.normalize (UAX #15: NFC, NFD, NFKC, NFKD).

The tables come from the Unicode Character Database. The data files are not
committed; download them first:

    V=17.0.0; D=.cache/ucd-$V; mkdir -p $D
    for f in UnicodeData.txt CompositionExclusions.txt \\
             DerivedNormalizationProps.txt NormalizationTest.txt; do
      curl -sS -o $D/$f https://www.unicode.org/Public/$V/ucd/$f
    done
    python3 -I tools/gen_normalize.py .cache/ucd-$V crates/kelp/src/normalize_data.rs

NormalizationTest.txt is not read here: the ignored conformance test in
normalize.rs reads it (`cargo test --release -p kelp -- --ignored normalize`).

What the generator writes:
- CCC: canonical combining classes as (first, last, class) ranges, classes
  other than 0 only.
- CANON, COMPAT: the one-level decomposition mappings from UnicodeData.txt,
  canonical (no tag) and compatibility (`<tag>`). Each row is (code point,
  offset, length) into MAPPINGS, which holds all mapping sequences.
  Hangul syllables are not listed: normalize.rs computes them.
- COMPOSE: primary composites as (first, second, composite), sorted for
  binary search. A canonical mapping of two code points is a primary
  composite unless it is in Full_Composition_Exclusion
  (DerivedNormalizationProps.txt), which also covers singletons and
  non-starter decompositions.

The tables are checked against CompositionExclusions.txt on the way: every
code point listed there must be in Full_Composition_Exclusion.
"""
import re
import sys

MAX_LINE_ITEMS = {"ccc": 6, "decomp": 8, "units": 16, "compose": 4}


def fields(path):
    """Data lines of a UCD file as lists of fields, comments removed."""
    with open(path, encoding="utf-8") as f:
        for line in f:
            line = line.split("#", 1)[0].strip()
            if line:
                yield [x.strip() for x in line.split(";")]


def span(field):
    lo, _, hi = field.partition("..")
    return int(lo, 16), int(hi or lo, 16)


def read_unicode_data(path):
    """(ccc ranges, canonical mappings, compat mappings) from UnicodeData.txt."""
    ccc_points = []  # (first, last, class)
    canon, compat = {}, {}
    range_start = None
    for f in fields(path):
        cp = int(f[0], 16)
        name, cls, decomp = f[1], int(f[3]), f[5]
        if name.endswith(", First>"):
            range_start = cp
            continue
        if name.endswith(", Last>"):
            ccc_points.append((range_start, cp, cls))
            range_start = None
            continue
        ccc_points.append((cp, cp, cls))
        if not decomp:
            continue
        if decomp.startswith("<"):
            tag, _, rest = decomp.partition(">")
            compat[cp] = [int(x, 16) for x in rest.split()]
        else:
            canon[cp] = [int(x, 16) for x in decomp.split()]
    return ccc_points, canon, compat


def ccc_ranges(points):
    """Merged (first, last, class) ranges of the non-zero classes."""
    out = []
    for lo, hi, cls in sorted(p for p in points if p[2] != 0):
        if out and out[-1][2] == cls and lo == out[-1][1] + 1:
            out[-1][1] = hi
        else:
            out.append([lo, hi, cls])
    return [tuple(x) for x in out]


def read_exclusions(path):
    """Code points of Full_Composition_Exclusion."""
    out = set()
    for f in fields(path):
        if f[1] == "Full_Composition_Exclusion":
            lo, hi = span(f[0])
            out.update(range(lo, hi + 1))
    return out


def read_composition_exclusions(path):
    out = set()
    for f in fields(path):
        lo, hi = span(f[0])
        out.update(range(lo, hi + 1))
    return out


def chunks(items, n):
    for i in range(0, len(items), n):
        yield items[i:i + n]


def table(items, per_line, fmt):
    """Rust array body: `items` formatted with `fmt`, several per line."""
    return "\n".join(
        "    " + " ".join(fmt(x) + "," for x in row) for row in chunks(items, per_line)
    )


def main(ucd, out_path):
    with open(f"{ucd}/DerivedNormalizationProps.txt", encoding="utf-8") as f:
        m = re.search(r"DerivedNormalizationProps-([\d.]+)\.txt", f.readline())
        version = m.group(1) if m else "unknown"

    ccc_points, canon, compat = read_unicode_data(f"{ucd}/UnicodeData.txt")
    excluded = read_exclusions(f"{ucd}/DerivedNormalizationProps.txt")
    for cp in read_composition_exclusions(f"{ucd}/CompositionExclusions.txt"):
        if cp not in excluded:
            sys.exit(f"U+{cp:04X} is in CompositionExclusions.txt but not in "
                     "Full_Composition_Exclusion")

    # mapping sequences, shared by CANON and COMPAT rows
    units = []
    rows = {}
    for name, mapping in (("canon", canon), ("compat", compat)):
        rows[name] = []
        for cp in sorted(mapping):
            seq = mapping[cp]
            if len(seq) > 255:
                sys.exit(f"mapping of U+{cp:04X} is too long")
            rows[name].append((cp, len(units), len(seq)))
            units.extend(seq)

    # primary composites: canonical two-code-point mappings that are not excluded
    compose = []
    for cp in sorted(canon):
        if cp in excluded:
            continue
        seq = canon[cp]
        if len(seq) != 2:
            sys.exit(f"U+{cp:04X} is not excluded but has {len(seq)} code points")
        compose.append((seq[0], seq[1], cp))
    compose.sort()

    ccc = ccc_ranges(ccc_points)

    hexs = lambda x: f"0x{x:X}"  # noqa: E731
    out = []
    out.append(f"""//! Normalization tables for `normalize.rs`: canonical combining classes,
//! decomposition mappings and primary composites.
//!
//! Generated by `tools/gen_normalize.py` from the Unicode Character Database,
//! version {version}. Don't edit by hand; rerun the script (its header says
//! how). The data is © Unicode, Inc. and used under the Unicode License v3
//! (<https://www.unicode.org/license.txt>).

/// The Unicode version of the tables.
pub const VERSION: &str = "{version}";

/// Canonical combining class: (first, last, class) for every range of code
/// points whose class is not 0, sorted.
#[rustfmt::skip]
pub static CCC: &[(u32, u32, u8)] = &[
{table(ccc, MAX_LINE_ITEMS["ccc"], lambda r: f"({hexs(r[0])},{hexs(r[1])},{r[2]})")}
];

/// Canonical decomposition mappings, sorted by code point: (code point,
/// offset into `MAPPINGS`, length).
#[rustfmt::skip]
pub static CANON: &[(u32, u32, u8)] = &[
{table(rows["canon"], MAX_LINE_ITEMS["decomp"], lambda r: f"({hexs(r[0])},{r[1]},{r[2]})")}
];

/// Compatibility decomposition mappings (the `<tag>` ones), sorted by code
/// point: (code point, offset into `MAPPINGS`, length). One level only: a
/// mapping's code points may decompose further.
#[rustfmt::skip]
pub static COMPAT: &[(u32, u32, u8)] = &[
{table(rows["compat"], MAX_LINE_ITEMS["decomp"], lambda r: f"({hexs(r[0])},{r[1]},{r[2]})")}
];

/// The code points of every mapping in `CANON` and `COMPAT`.
#[rustfmt::skip]
pub static MAPPINGS: &[u32] = &[
{table(units, MAX_LINE_ITEMS["units"], hexs)}
];

/// Primary composites: (first, second, composite), sorted by (first, second).
#[rustfmt::skip]
pub static COMPOSE: &[(u32, u32, u32)] = &[
{table(compose, MAX_LINE_ITEMS["compose"], lambda r: f"({hexs(r[0])},{hexs(r[1])},{hexs(r[2])})")}
];
""")
    with open(out_path, "w", encoding="utf-8") as f:
        f.write("\n".join(out))
    print(f"wrote {out_path}: {len(ccc)} ccc ranges, {len(rows['canon'])} canonical, "
          f"{len(rows['compat'])} compatibility mappings, {len(units)} mapped code points, "
          f"{len(compose)} composites")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(sys.argv[1], sys.argv[2])
