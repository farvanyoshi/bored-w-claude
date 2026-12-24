#!/usr/bin/env python3
"""Generate the fonts for ligatures, kerning and complex scripts in
tests/golden/fonts, and shaping.tsv: how HarfBuzz shapes sample texts.

    pip install fonttools brotli uharfbuzz
    python3 tools/gen_shaping.py DIR            # fonts and shaping.tsv
    python3 tools/gen_shaping.py - OUT < LIST   # only shape a list of
                                                # font, script, ltr or rtl, features, text

DIR holds MaterialIcons-Regular.ttf (Apache License 2.0, from
github.com/google/material-design-icons, font/), Inter-Regular.otf (Inter 4,
Debian's fonts-inter), NotoSansKR[wght].ttf (github.com/google/fonts,
ofl/notosanskr/) and the other Noto fonts named below (Debian's
fonts-noto-core); those are under the SIL Open Font License 1.1.
"""
import io, os, sys, unicodedata
from fontTools import subset
from fontTools.ttLib import TTFont
from fontTools.varLib import instancer
import uharfbuzz as hb

OUT = os.path.join(os.path.dirname(__file__), "..", "tests", "golden", "fonts")
ICONS = "home menu search settings arrow_back arrow_back_ios favorite"

ARABIC = " .:()[]«»،؛؟!-0123456789\u200c\u200d\u0670پچژکگی" + "".join(
    map(chr, [*range(0x621, 0x63B), *range(0x640, 0x653), *range(0x660, 0x66A)])
)

# font: source, characters
FONTS = {
    "latin-layout.woff2": ("Inter-Regular.otf", "AVTWYRaeiofltvy.,-=>1234/⁄ \u0301\u0308\u0323é"),
    "cjk.woff2": ("NotoSansKR[wght].ttf", "、。々「」すちっでとのょキシッャュー則改文日本禁章行語국꿈는단도바사서스어에이줄텍트한！（）"),
    "arabic.woff2": ("NotoNaskhArabic-Regular.ttf", ARABIC),
    "hebrew.woff2": ("NotoSansHebrew-Regular.ttf", " .,-:()!?" + "".join(map(chr, [*range(0x5B0, 0x5C8), *range(0x5D0, 0x5EB)]))),
    "thai.woff2": ("NotoSansThai-Regular.ttf", "".join(map(chr, range(0xE01, 0xE5C)))),
}
# script, name in the file of its Noto font, texts: the font keeps what is in them
SYLLABIC = [
    ("deva", "Devanagari", ["हिन्दी क्षत्रिय", "र्कि विद्यार्थी श्री", "क्\u200dष क्\u200cष ट्रकि", "ि दिं़ अा र्"]),
    ("beng", "Bengali", ["বাংলা স্বাধীন", "কো কৌ র্কি শ্রী র\u200d্য", "ে ়ক্"]),
    ("guru", "Gurmukhi", ["ਪੰਜਾਬੀ ਸ੍ਰੀ", "ਪ੍ਰਿ ਹੱਕਾਂ ਖ਼"]),
    ("gujr", "Gujarati", ["ગુજરાતી ર્કિ", "શ્રી સ્વતંત્ર"]),
    ("orya", "Oriya", ["ଓଡ଼ିଆ ସ୍ୱାଧୀନ", "କୋ କୌ ର୍କ ନ୍ମେ"]),
    ("taml", "Tamil", ["தமிழ் கொள்கை", "பௌ ஸ்ரீ ஔ கூ"]),
    ("telu", "Telugu", ["తెలుగు స్వతంత్ర", "క్షై ర్కి ర్\u200dక"]),
    ("knda", "Kannada", ["ಕನ್ನಡ ಸ್ವಾತಂತ್ರ್ಯ", "ಕೋ ರ್ಕಿ ರ್\u200dಕ"]),
    ("mlym", "Malayalam", ["മലയാളം സ്വാതന്ത്ര്യം", "കോ പ്രി ൎക ക്ക"]),
    ("khmr", "Khmer", ["ភាសាខ្មែរ ស្រី", "កោះ ញ៉ាំ ស្ត្រី កៀ", "ី ្ក"]),
    ("mymr", "Myanmar", ["မြန်မာ တွေ့", "င်္ဂ က္က ကြို ကျွန်ုပ်", "ေ ှု"]),
]
parts = lambda text: text + unicodedata.normalize("NFD", text)
FONTS |= {
    f"{name.lower()}.woff2": (f"NotoSans{name}-Regular.ttf", " \u200c\u200d◌\u17c1" + parts("".join(texts)))
    for _, name, texts in SYLLABIC
}
# scripts of the universal shaping engine
UNIVERSAL = [
    ("sinh", "ltr", "SansSinhala", ["සිංහල ශ්\u200dරී ලංකා", "ක්\u200dෂ කෝ කෞ ර්\u200dක", "අා ෙ"]),
    ("tibt", "ltr", "SerifTibetan", ["བོད་སྐད། བསྒྲུབས", "རྒྱ་གར་ ཧཱུྃ", "ྲ"]),
    ("java", "ltr", "SansJavanese", ["ꦧꦱꦗꦮ ꦏꦿꦺꦴ", "ꦱ꧀ꦠꦿꦶ ꦤ꧀ꦢꦺꦴ ꦂ"]),
    ("bali", "ltr", "SansBalinese", ["ᬩᬲᬩᬮᬶ ᬓ᭄ᬱᭀ", "ᬲ᭄ᬯᬃ ᬓᭂᬳ᭄ᬬ"]),
    ("lana", "ltr", "SansTaiTham", ["ᨣᩴᩤᨾᩮᩬᩥᨦ", "ᨠᩕᩣ ᩉ᩠ᨶᩮᩢ"]),
    ("mong", "ltr", "SansMongolian", ["ᠮᠣᠩᠭᠣᠯ ᠬᠡᠯᠡ", "ᠨᠠ᠋ ᠭᠠ᠎ᠠ"]),
    ("nkoo", "rtl", "SansNKo", ["ߒߞߏ ߓߊ߯ߙߊ", "ߞߊ߲߬ ߛߓߍ߫"]),
]
FONTS |= {
    name.replace("Sans", "").replace("Serif", "").lower() + ".woff2": (f"Noto{name}-Regular.ttf", " \u200c\u200d◌" + parts("".join(texts)))
    for _, _, name, texts in UNIVERSAL
}
# font, script, direction, features, texts
SAMPLES = [
    ("icons.woff2", "latn", "ltr", ["", "liga=0"], ["home", "menu search", "arrow_back_ios arrow_bac", "h\u200come"]),
    (
        "latin-layout.woff2", "latn", "ltr", ["", "kern=0,calt=0"],
        ["AVATAR To. Ye, fi ffl", "e\u0301a\u0308y\u0323\u0301\u0308", "-> => 1/2 3⁄4", "T\u200bo A\u200dV"],
    ),
    (
        "arabic.woff2", "arab", "rtl", ["", "liga=0,kern=0"],
        ["السلام عليكم", "بِسْمِ اللَّهِ الرَّحْمٰنِ", "لا إله إلا الله", "(مرحبا)", "می\u200cخواهم گفتگو", "ه\u200d ه", "لُؤْلُؤَة ثَمَانِيَة"],
    ),
    ("hebrew.woff2", "hebr", "rtl", [""], ["שלום עולם", "בְּרֵאשִׁית בָּרָא", "(אבג)"]),
]
SAMPLES += [(f"{name.lower()}.woff2", script, "ltr", [""], texts) for script, name, texts in SYLLABIC]
SAMPLES += [
    (name.replace("Sans", "").replace("Serif", "").lower() + ".woff2", script, direction, [""], texts)
    for script, direction, name, texts in UNIVERSAL
]


def cut(font, glyphs=(), **populate):
    o = subset.Options(hinting=False, name_IDs=[0, 1, 2, 4, 6, 13, 14], notdef_outline=True)
    o.layout_features = "ccmp locl rlig calt clig liga kern mark mkmk curs dist frac numr dnom rclt rvrn".split() + (
        "isol init medi med2 fina fin2 fin3 nukt akhn rphf rkrf pref blwf abvf half pstf cjct vatu cfar"
        " pres abvs blws psts haln abvm blwm ljmo vjmo tjmo".split()
    )
    o.layout_closure = not glyphs
    o.drop_tables += ["STAT", "DSIG", "meta"]
    s = subset.Subsetter(o)
    s.populate(glyphs=glyphs, **populate)
    s.subset(font)
    return font


def save(font, name):
    font.flavor = "woff2"
    font["head"].modified = font["head"].created
    font.recalcTimestamp = False
    font.save(f"{OUT}/{name}")


def shape(rows, out):
    fonts = {}
    with open(out, "w", encoding="utf-8") as f:
        for name, script, direction, features, text in rows:
            if name not in fonts:
                font, data = TTFont(os.path.join(OUT, name), fontNumber=0), io.BytesIO()
                font.flavor = None
                font.save(data)
                fonts[name] = hb.Font(hb.Face(data.getvalue()))
            buf = hb.Buffer()
            buf.add_utf8(text.encode())
            buf.script, buf.direction, buf.language = script.capitalize(), direction, "en"
            buf.flags = hb.BufferFlags.REMOVE_DEFAULT_IGNORABLES
            hb.shape(fonts[name], buf, {x[:4]: int(x[5:]) for x in features.split(",") if x})
            glyphs = list(zip(buf.glyph_infos, buf.glyph_positions))
            if direction == "rtl":
                glyphs.reverse()
            glyphs = (f"{i.codepoint}={i.cluster}+{p.x_advance}@{p.x_offset},{p.y_offset}" for i, p in glyphs)
            f.write("\t".join([name, script, direction, features, text, " ".join(glyphs)]) + "\n")


def main(src):
    icons = TTFont(f"{src}/MaterialIcons-Regular.ttf")
    names = set(ICONS.split())
    cmap = icons.getBestCmap()
    letters = {cmap[ord(c)] for c in ICONS.replace(" ", "")}
    char = {g: chr(c) for c, g in cmap.items()}
    glyphs = set(letters)
    for lookup in icons["GSUB"].table.LookupList.Lookup:
        for table in lookup.SubTable:
            table = getattr(table, "ExtSubTable", table)
            for first, ligatures in table.ligatures.items():
                for l in ligatures:
                    if "".join(char[g] for g in [first, *l.Component]) in names:
                        glyphs.add(l.LigGlyph)
    save(cut(icons, glyphs), "icons.woff2")
    for name, (source, text) in FONTS.items():
        font = TTFont(f"{src}/{source}")
        if "fvar" in font:
            instancer.instantiateVariableFont(font, {"wght": 400}, inplace=True)
        save(cut(font, text=text), name)
    shape([(f, s, d, x, t) for f, s, d, xs, ts in SAMPLES for x in xs for t in ts], f"{OUT}/shaping.tsv")


if sys.argv[1] == "-":
    shape([line.rstrip("\n").split("\t") for line in sys.stdin], sys.argv[2])
else:
    main(sys.argv[1])
