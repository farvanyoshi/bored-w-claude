#!/usr/bin/env python3
"""Generate the web font fixtures in tests/golden/fonts: small subsets of
OFL-licensed fonts, and expected.tsv, what fontTools says their glyphs are.

    pip install fonttools brotli
    python3 tools/gen_fonts.py DIR

DIR holds Pacifico-Regular.ttf and Fraunces[SOFT,WONK,opsz,wght].ttf (from
github.com/google/fonts, ofl/) and Inter-Regular.otf and Inter-Black.otf
(Inter 4, Debian's fonts-inter).
"""
import os, sys
from fontTools import subset
from fontTools.designspaceLib import AxisDescriptor, DesignSpaceDocument, SourceDescriptor
from fontTools.pens.areaPen import AreaPen
from fontTools.pens.boundsPen import BoundsPen
from fontTools.ttLib import TTFont
from fontTools.varLib import build, instancer

SRC = sys.argv[1]
OUT = os.path.join(os.path.dirname(__file__), "..", "tests", "golden", "fonts")
os.makedirs(OUT, exist_ok=True)
ASCII = "".join(map(chr, range(32, 127)))


def cut(font, text):
    o = subset.Options(hinting=False, name_IDs=[0, 1, 2, 4, 6, 13, 14], notdef_outline=True)
    o.layout_features = []
    o.drop_tables += ["GSUB", "GPOS", "GDEF", "STAT", "DSIG", "meta"]
    s = subset.Subsetter(o)
    s.populate(text=text)
    s.subset(font)
    return font


def save(font, name, flavor=None):
    font.flavor = flavor
    font["head"].modified = font["head"].created
    font.recalcTimestamp = False
    font.save(f"{OUT}/{name}")


def expect(rows, name, chars, location={}):
    font = TTFont(f"{OUT}/{name}")
    glyphs, cmap = font.getGlyphSet(location=location or None), font.getBestCmap()
    where = ",".join(f"{k}={v}" for k, v in location.items())
    for c in chars:
        g = glyphs[cmap[ord(c)]]
        area, bounds = AreaPen(glyphs), BoundsPen(glyphs)
        g.draw(area)
        g.draw(bounds)
        numbers = [g.width, area.value, *(bounds.bounds or (0, 0, 0, 0))]
        rows.append("\t".join([name, where, c, *(f"{v:.1f}" for v in numbers)]))


def main():
    rows = []
    script = lambda: cut(TTFont(f"{SRC}/Pacifico-Regular.ttf"), ASCII + "é")
    save(script(), "script.woff2", "woff2")
    small = cut(TTFont(f"{SRC}/Pacifico-Regular.ttf"), "Wof é")
    save(small, "script-small.woff", "woff")
    save(small, "script-small.ttf")
    save(cut(TTFont(f"{SRC}/Inter-Regular.otf"), ASCII), "sans-cff.otf")
    var = TTFont(f"{SRC}/Fraunces[SOFT,WONK,opsz,wght].ttf")
    var = instancer.instantiateVariableFont(var, {"opsz": 72, "WONK": 0})
    save(cut(var, ASCII), "serif-variable.woff2", "woff2")
    # a CFF2 variable font, from two static ones
    doc = DesignSpaceDocument()
    doc.addAxis(AxisDescriptor(tag="wght", name="Weight", minimum=400, default=400, maximum=900))
    for style, weight in (("Regular", 400), ("Black", 900)):
        master = cut(TTFont(f"{SRC}/Inter-{style}.otf"), "HOSg ")
        doc.addSource(SourceDescriptor(font=master, location={"Weight": weight}, name=style))
    save(build(doc, optimize=True)[0], "sans-cff2.otf")

    for f in ("script.woff2", "script-small.woff", "script-small.ttf"):
        expect(rows, f, "Wof é")
    expect(rows, "sans-cff.otf", "HOSg&@ ")
    for loc in ({}, {"wght": 650}, {"wght": 900, "SOFT": 100}, {"wght": 100}):
        expect(rows, "serif-variable.woff2", "HOSg&@i ", loc)
    for loc in ({}, {"wght": 650}, {"wght": 900}):
        expect(rows, "sans-cff2.otf", "HOSg ", loc)
    with open(f"{OUT}/expected.tsv", "w") as f:
        f.write("file\taxes\tchar\tadvance\tarea\tx_min\ty_min\tx_max\ty_max\n")
        f.write("\n".join(rows) + "\n")


main()
