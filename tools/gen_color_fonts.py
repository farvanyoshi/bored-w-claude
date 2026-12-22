#!/usr/bin/env python3
"""Generate the colour fonts in tests/golden/fonts.

    pip install fonttools brotli
    python3 tools/gen_color_fonts.py NotoColorEmoji.ttf

The argument is Google's font with CBDT pictures (SIL Open Font License 1.1;
Debian's fonts-noto-color-emoji). emoji-cbdt.woff2 is a subset of it and
emoji-sbix.woff2 has the same pictures in the other format. color-layers.woff2
is made from scratch: COLR version 0 (A, B) and version 1 (the others), at
least one glyph for each kind of paint.
"""
import os, sys
from fontTools import subset
from fontTools.colorLib.builder import buildCOLR, buildCPAL
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import TTFont, newTable
from fontTools.ttLib.tables import otTables as ot
from fontTools.ttLib.tables.sbixGlyph import Glyph
from fontTools.ttLib.tables.sbixStrike import Strike

OUT = os.path.join(os.path.dirname(__file__), "..", "tests", "golden", "fonts")
EMOJI = "😀⭐❤👍🏽👩‍💻1\ufe0f\u20e3🇺🇸"
F = ot.PaintFormat
M = ot.CompositeMode
RED, GREEN, BLUE, YELLOW, HALF, INK = 0, 1, 2, 3, 4, 0xFFFF
PALETTE = [(0.85, 0.1, 0.1, 1), (0.1, 0.6, 0.2, 1), (0.1, 0.3, 0.9, 1), (1, 0.8, 0, 1), (0, 0, 0, 0.5)]


def save(font, name):
    font.flavor = "woff2"
    font["head"].modified = font["head"].created
    font.recalcTimestamp = False
    font.save(f"{OUT}/{name}")


def polygon(*points):
    pen = TTGlyphPen(None)
    pen.moveTo(points[0])
    for p in points[1:]:
        pen.lineTo(p)
    pen.closePath()
    return pen.glyph()


def circle(x, y, r):
    pen = TTGlyphPen(None)
    pen.moveTo((x + r, y))
    for a, b in [((1, -1), (0, -1)), ((-1, -1), (-1, 0)), ((-1, 1), (0, 1)), ((1, 1), (1, 0))]:
        pen.qCurveTo((x + a[0] * r, y + a[1] * r), (x + b[0] * r, y + b[1] * r))
    pen.closePath()
    return pen.glyph()


def solid(i, alpha=1.0):
    return {"Format": F.PaintSolid, "PaletteIndex": i, "Alpha": alpha}


def glyph(name, paint):
    return {"Format": F.PaintGlyph, "Glyph": name, "Paint": paint}


def layers(*paints):
    return {"Format": F.PaintColrLayers, "Layers": list(paints)}


def line(extend, *stops):
    return {
        "Extend": extend,
        "ColorStop": [{"StopOffset": o, "PaletteIndex": i, "Alpha": a} for o, i, a in stops],
    }


def linear(colors, *p):
    return dict(zip(["x0", "y0", "x1", "y1", "x2", "y2"], p), Format=F.PaintLinearGradient, ColorLine=colors)


def radial(colors, *p):
    return dict(zip(["x0", "y0", "r0", "x1", "y1", "r1"], p), Format=F.PaintRadialGradient, ColorLine=colors)


def sweep(colors, start, end):
    return {
        "Format": F.PaintSweepGradient,
        "ColorLine": colors,
        "centerX": 500,
        "centerY": 350,
        "startAngle": start,
        "endAngle": end,
    }


def turned(kind, paint, **values):
    return dict(values, Format=getattr(F, "Paint" + kind), Paint=paint)


def composite(mode, source, backdrop):
    return {
        "Format": F.PaintComposite,
        "SourcePaint": source,
        "CompositeMode": mode,
        "BackdropPaint": backdrop,
    }


def color_layers():
    rgb = [(0, RED, 1), (0.5, YELLOW, 1), (1, BLUE, 1)]
    short = [(0.3, RED, 1), (0.6, BLUE, 0.5)]
    middle = {"centerX": 500, "centerY": 350}
    small = glyph("small", solid(BLUE))
    over = [glyph("left", solid(RED, 0.8)), glyph("right", solid(GREEN, 0.8))]
    modes = [M.SRC_IN, M.XOR, M.MULTIPLY, M.SCREEN, M.DIFFERENCE, M.HSL_HUE]
    paints = {
        "A": [("box", YELLOW), ("disc", RED), ("small", INK)],
        "B": [("disc", HALF), ("left", BLUE)],
        "C": glyph("box", linear(line("pad", *rgb), 100, 0, 900, 0, 100, 700)),
        "D": glyph("box", linear(line("repeat", *short), 100, 0, 900, 0, 300, 700)),
        "E": glyph("disc", linear(line("reflect", *short), 200, 100, 700, 500, -200, 600)),
        "F": glyph("disc", radial(line("pad", *rgb), 500, 350, 0, 500, 350, 350)),
        "G": glyph("box", radial(line("repeat", *short), 300, 250, 50, 600, 400, 200)),
        "H": glyph("box", radial(line("pad", *rgb), 250, 350, 150, 700, 350, 50)),
        "I": glyph("disc", sweep(line("pad", *rgb), 0, 360)),
        "J": glyph("disc", sweep(line("reflect", *short), 45, 180)),
        "K": layers(
            glyph("box", solid(YELLOW)),
            turned("Translate", small, dx=-250, dy=150),
            turned("Rotate", small, angle=20),
            turned("RotateAroundCenter", small, angle=45, **middle),
        ),
        "L": layers(
            turned("Scale", glyph("box", solid(YELLOW)), scaleX=1, scaleY=0.5),
            turned("ScaleUniform", small, scale=0.5),
            turned("ScaleAroundCenter", small, scaleX=1.5, scaleY=0.5, **middle),
            turned("ScaleUniformAroundCenter", glyph("small", solid(RED)), scale=0.4, **middle),
        ),
        "M": layers(
            turned("Skew", glyph("small", solid(GREEN)), xSkewAngle=20, ySkewAngle=0),
            turned("SkewAroundCenter", small, xSkewAngle=-20, ySkewAngle=10, **middle),
            turned(
                "Transform",
                glyph("small", solid(INK, 0.5)),
                Transform={"xx": 0.5, "yx": 0.2, "xy": -0.2, "yy": 0.5, "dx": 500, "dy": 300},
            ),
        ),
        "N": layers(
            {"Format": F.PaintColrGlyph, "Glyph": "F"},
            turned("ScaleUniformAroundCenter", {"Format": F.PaintColrGlyph, "Glyph": "D"}, scale=0.4, **middle),
        ),
    }
    paints.update({chr(ord("O") + i): composite(m, over[0], over[1]) for i, m in enumerate(modes)})
    shapes = {
        ".notdef": polygon((100, 0), (100, 700), (900, 700), (900, 0)),
        "box": polygon((100, 0), (100, 700), (900, 700), (900, 0)),
        "disc": circle(500, 350, 350),
        "small": polygon((350, 200), (350, 500), (650, 500), (650, 200)),
        "left": circle(350, 350, 250),
        "right": circle(650, 350, 250),
    }
    shapes.update({c: polygon((100, 0), (500, 700), (900, 0)) for c in paints})
    fb = FontBuilder(1000)
    fb.setupGlyphOrder(list(shapes))
    fb.setupCharacterMap({ord(c): c for c in paints})
    fb.setupGlyf(shapes)
    fb.setupHorizontalMetrics({g: (1000, fb.font["glyf"][g].xMin) for g in shapes})
    fb.setupHorizontalHeader(ascent=800, descent=-200)
    fb.setupNameTable({"familyName": "Color Layers", "styleName": "Regular"})
    fb.setupOS2(sTypoAscender=800, sTypoDescender=-200, usWinAscent=800, usWinDescent=200)
    fb.setupPost()
    font = fb.font
    font["COLR"] = buildCOLR(paints, glyphMap=font.getReverseGlyphMap())
    font["CPAL"] = buildCPAL([PALETTE])
    save(font, "color-layers.woff2")


def emoji(path):
    font = TTFont(path)
    o = subset.Options(name_IDs=[0, 1, 2, 4, 6, 13, 14], notdef_outline=True)
    s = subset.Subsetter(o)
    # the ligatures of these characters only, not of the letters of all flags
    s.populate(text=EMOJI)
    s.subset(font)
    save(font, "emoji-cbdt.woff2")

    strike = Strike(ppem=109, resolution=72)
    for name, g in font["CBDT"].strikeData[0].items():
        # both put the picture's edge relative to the pen position
        m = g.metrics
        strike.glyphs[name] = Glyph(
            graphicType="png ",
            glyphName=name,
            imageData=g.imageData,
            originOffsetX=m.BearingX,
            originOffsetY=m.BearingY - m.height,
        )
    font["sbix"] = sbix = newTable("sbix")
    sbix.strikes = {109: strike}
    del font["CBDT"], font["CBLC"]
    fb = FontBuilder(font=font)
    fb.isTTF = True
    fb.setupGlyf({g: TTGlyphPen(None).glyph() for g in font.getGlyphOrder()})
    save(font, "emoji-sbix.woff2")


color_layers()
emoji(sys.argv[1])
