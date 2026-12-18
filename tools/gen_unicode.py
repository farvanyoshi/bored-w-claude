#!/usr/bin/env python3
"""Generate crates/kelp/src/unicode_data.rs from the Unicode Character Database.

kelp's RegExp engine needs the properties that `\\p{...}` can name: the
General_Category values, Script, Script_Extensions and the binary properties
ECMAScript lists. This script turns the UCD text files into Rust range
tables. The data files are not committed; download them first:

    V=17.0.0; D=.cache/ucd-$V; mkdir -p $D
    for f in extracted/DerivedGeneralCategory.txt Scripts.txt ScriptExtensions.txt \\
             PropList.txt DerivedCoreProperties.txt emoji/emoji-data.txt \\
             extracted/DerivedBinaryProperties.txt DerivedNormalizationProps.txt \\
             PropertyAliases.txt PropertyValueAliases.txt CaseFolding.txt; do
      curl -sS -o $D/$(basename $f) https://www.unicode.org/Public/$V/ucd/$f
    done
    # the properties of strings (`\\p{RGI_Emoji}` and friends, `v` flag)
    for f in emoji-sequences.txt emoji-zwj-sequences.txt; do
      curl -sS -o $D/$f https://www.unicode.org/Public/$V/emoji/$f
    done
    python3 -I tools/gen_unicode.py .cache/ucd-$V crates/kelp/src/unicode_data.rs

Use the Unicode version that the pinned test262 commit tests against (it is
named in the header of test/built-ins/RegExp/property-escapes/generated/*).
"""
import re
import sys

MAX = 0x10FFFF

# Binary properties of ECMAScript's table "Binary Unicode property aliases
# and their canonical property names", minus the three computed below.
BINARY = """ASCII_Hex_Digit Alphabetic Bidi_Control Bidi_Mirrored Case_Ignorable
Cased Changes_When_Casefolded Changes_When_Casemapped Changes_When_Lowercased
Changes_When_NFKC_Casefolded Changes_When_Titlecased Changes_When_Uppercased
Dash Default_Ignorable_Code_Point Deprecated Diacritic Emoji Emoji_Component
Emoji_Modifier Emoji_Modifier_Base Emoji_Presentation Extended_Pictographic
Extender Grapheme_Base Grapheme_Extend Hex_Digit IDS_Binary_Operator
IDS_Trinary_Operator ID_Continue ID_Start Ideographic Join_Control
Logical_Order_Exception Lowercase Math Noncharacter_Code_Point Pattern_Syntax
Pattern_White_Space Quotation_Mark Radical Regional_Indicator
Sentence_Terminal Soft_Dotted Terminal_Punctuation Unified_Ideograph Uppercase
Variation_Selector White_Space XID_Continue XID_Start""".split()

GC_GROUPS = {
    "C": "Cc Cf Cn Co Cs", "L": "Ll Lm Lo Lt Lu", "LC": "Ll Lt Lu",
    "M": "Mc Me Mn", "N": "Nd Nl No", "P": "Pc Pd Pe Pf Pi Po Ps",
    "S": "Sc Sk Sm So", "Z": "Zl Zp Zs",
}


def lines(path):
    """Data lines of a UCD file as lists of fields, comments removed."""
    with open(path, encoding="utf-8") as f:
        for line in f:
            line = line.split("#", 1)[0].strip()
            if line:
                yield [x.strip() for x in line.split(";")]


def span(field):
    lo, _, hi = field.partition("..")
    return int(lo, 16), int(hi or lo, 16)


def merge(ranges):
    out = []
    for lo, hi in sorted(ranges):
        if out and lo <= out[-1][1] + 1:
            out[-1][1] = max(out[-1][1], hi)
        else:
            out.append([lo, hi])
    return [(a, b) for a, b in out]


def complement(ranges):
    out, at = [], 0
    for lo, hi in merge(ranges):
        if lo > at:
            out.append((at, lo - 1))
        at = hi + 1
    if at <= MAX:
        out.append((at, MAX))
    return out


def subtract(ranges, minus):
    """Code points in `ranges` but not in `minus` (both merged)."""
    cut = complement(minus)
    out, j = [], 0
    for lo, hi in ranges:
        while j < len(cut) and cut[j][1] < lo:
            j += 1
        k = j
        while k < len(cut) and cut[k][0] <= hi:
            out.append((max(lo, cut[k][0]), min(hi, cut[k][1])))
            k += 1
    return merge(out)


def main(ucd, out_path):
    version = "unknown"
    with open(f"{ucd}/PropertyAliases.txt", encoding="utf-8") as f:
        m = re.search(r"PropertyAliases-([\d.]+)\.txt", f.readline())
        if m:
            version = m.group(1)

    # names: every spelling of a property, canonical (long) name first
    prop_names = {}
    for f in lines(f"{ucd}/PropertyAliases.txt"):
        long = f[1]
        prop_names[long] = [long] + [x for x in [f[0]] + f[2:] if x != long]
    alias_to_long = {a: long for long, al in prop_names.items() for a in al}

    value_names = {"gc": {}, "sc": {}}
    for f in lines(f"{ucd}/PropertyValueAliases.txt"):
        if f[0] in value_names:
            short, long = f[1], f[2]
            names = [long] + [x for x in [short] + f[3:] if x != long]
            value_names[f[0]][short] = names

    # --- General_Category
    gc = {}
    for f in lines(f"{ucd}/DerivedGeneralCategory.txt"):
        gc.setdefault(f[1], []).append(span(f[0]))
    gc = {k: merge(v) for k, v in gc.items()}
    for group, members in GC_GROUPS.items():
        gc[group] = merge([r for m in members.split() for r in gc[m]])
    gc_table = [(value_names["gc"][short], gc[short]) for short in sorted(gc)]

    # --- Script and Script_Extensions
    long_to_short = {names[0]: short for short, names in value_names["sc"].items()}
    sc = {short: [] for short in value_names["sc"]}
    for f in lines(f"{ucd}/Scripts.txt"):
        sc[long_to_short[f[1]]].append(span(f[0]))
    sc = {k: merge(v) for k, v in sc.items()}
    sc["Zzzz"] = complement([r for k, v in sc.items() if k != "Zzzz" for r in v])
    listed, ext = [], {short: [] for short in sc}
    for f in lines(f"{ucd}/ScriptExtensions.txt"):
        listed.append(span(f[0]))
        for short in f[1].split():
            ext[short].append(span(f[0]))
    listed = merge(listed)
    scx = {k: merge(subtract(sc[k], listed) + ext[k]) for k in sc}
    sc_table = [(value_names["sc"][k], sc[k]) for k in sorted(sc)]
    scx_table = [(value_names["sc"][k], scx[k]) for k in sorted(scx)]

    # --- binary properties
    binary = {name: [] for name in BINARY}
    for name in ["PropList", "DerivedCoreProperties", "emoji-data",
                 "DerivedBinaryProperties", "DerivedNormalizationProps"]:
        for f in lines(f"{ucd}/{name}.txt"):
            if len(f) == 2 and alias_to_long.get(f[1], f[1]) in binary:
                binary[alias_to_long.get(f[1], f[1])].append(span(f[0]))
    missing = [k for k, v in binary.items() if not v]
    if missing:
        sys.exit(f"no data for {missing}")
    binary = {k: merge(v) for k, v in binary.items()}
    binary["Any"] = [(0, MAX)]
    binary["ASCII"] = [(0, 0x7F)]
    binary["Assigned"] = complement(gc["Cn"])
    prop_names.setdefault("Any", ["Any"])
    prop_names.setdefault("ASCII", ["ASCII"])
    prop_names.setdefault("Assigned", ["Assigned"])
    bin_table = [(prop_names[k], binary[k]) for k in sorted(binary)]

    out = []
    w = out.append
    w("//! Unicode property tables for `\\p{…}` in regular expressions.")
    w("//!")
    w(f"//! Generated by `tools/gen_unicode.py` from the Unicode Character Database,")
    w(f"//! version {version}. Don't edit by hand; rerun the script (its header says")
    w("//! how). The data is © Unicode, Inc. and used under the Unicode License v3")
    w("//! (<https://www.unicode.org/license.txt>).")
    w("")
    w(f"/// The Unicode version of the tables.")
    w(f'pub const VERSION: &str = "{version}";')
    w("")
    w("/// A property or property value: every name it can be written with")
    w("/// (the canonical one first) and its code points as sorted, disjoint,")
    w("/// inclusive ranges.")
    w("pub struct Prop {")
    w("    pub names: &'static [&'static str],")
    w("    pub ranges: &'static [(u32, u32)],")
    w("}")
    for const, doc, table in [
        ("GENERAL_CATEGORY", "Values of General_Category, including the groups (`L`, `LC`, …).", gc_table),
        ("SCRIPT", "Values of Script.", sc_table),
        ("SCRIPT_EXTENSIONS", "Values of Script_Extensions (same names as Script).", scx_table),
        ("BINARY", "The binary properties ECMAScript allows in `\\p{…}`.", bin_table),
    ]:
        w("")
        w(f"/// {doc}")
        w("#[rustfmt::skip]")
        w(f"pub static {const}: &[Prop] = &[")
        for names, ranges in table:
            ns = ", ".join(f'"{n}"' for n in names)
            w(f"    Prop {{ names: &[{ns}], ranges: &[")
            row = []
            for lo, hi in ranges:
                row.append(f"({lo:#x},{hi:#x})")
                if len(row) == 8:
                    w("        " + ",".join(row) + ",")
                    row = []
            if row:
                w("        " + ",".join(row) + ",")
            w("    ] },")
        w("];")
    # --- simple case folding (status C and S of CaseFolding.txt)
    fold = sorted((int(f[0], 16), int(f[2], 16))
                  for f in lines(f"{ucd}/CaseFolding.txt") if f[1] in ("C", "S"))
    w("")
    w("/// Simple case folding: (code point, folded code point), sorted. Code points")
    w("/// that are not listed fold to themselves.")
    w("#[rustfmt::skip]")
    w("pub static SIMPLE_CASE_FOLDING: &[(u32, u32)] = &[")
    row = []
    for a, b in fold:
        row.append(f"({a:#x},{b:#x})")
        if len(row) == 8:
            w("    " + ",".join(row) + ",")
            row = []
    if row:
        w("    " + ",".join(row) + ",")
    w("];")

    # --- properties of strings: one string per property, sequences separated
    # by spaces, the code points of a sequence in hex separated by dots
    seqs = {}
    for name in ("emoji-sequences", "emoji-zwj-sequences"):
        for f in lines(f"{ucd}/{name}.txt"):
            if len(f) < 2:
                continue
            if ".." in f[0]:
                lo, hi = span(f[0])
                items = [[c] for c in range(lo, hi + 1)]
            else:
                items = [[int(x, 16) for x in f[0].split()]]
            seqs.setdefault(f[1], []).extend(items)
    w("")
    w("/// Properties of strings (`\\p{RGI_Emoji}` and friends). `RGI_Emoji` is the")
    w("/// union of the others and is computed by the regex engine.")
    w("pub static STRING_PROPERTIES: &[(&str, &str)] = &[")
    for kind in sorted(seqs):
        text = " ".join(".".join(f"{c:x}" for c in s) for s in seqs[kind])
        w(f'    ("{kind}", "{text}"),')
    w("];")

    with open(out_path, "w", encoding="utf-8") as f:
        f.write("\n".join(out) + "\n")
    total = sum(len(r) for t in (gc_table, sc_table, scx_table, bin_table) for _, r in t)
    print(f"Unicode {version}: {len(gc_table)} categories, {len(sc_table)} scripts, "
          f"{len(bin_table)} binary properties, {total} ranges")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(sys.argv[1], sys.argv[2])
