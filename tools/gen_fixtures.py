#!/usr/bin/env python3
"""Generate small codec test fixtures (PNG in every color type / bit depth,
interlaced variants, raw DEFLATE/zlib/gzip streams from CPython's zlib).

Each image fixture NAME.png comes with NAME.rgba: the expected decoded pixels
as raw RGBA8 (prefixed by u32 BE width and height). Run from the repo root:

    python3 tools/gen_fixtures.py

Requires only the standard library (+ ImageMagick `convert` for the
interlaced variants, skipped if unavailable). The JPEG/GIF/BMP fixtures
need Pillow, and the WebP ones Pillow and libwebp's tools (`apt-get install
webp`); `python3 tools/gen_fixtures.py webp` regenerates only the WebP ones.
The Brotli ones need the `brotli` module (`pip install brotli`).
"""
import os, struct, sys, zlib, gzip, subprocess, shutil

OUT = os.path.join(os.path.dirname(__file__), "..", "tests", "fixtures", "codec")
os.makedirs(OUT, exist_ok=True)
W, H = 19, 11

def chunk(t, body):
    c = struct.pack(">I", len(body)) + t + body
    return c + struct.pack(">I", zlib.crc32(t + body) & 0xFFFFFFFF)

def write_png(path, w, h, depth, color, rows, plte=None, trns=None):
    raw = b"".join(b"\x00" + r for r in rows)
    data = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, depth, color, 0, 0, 0))
    if plte is not None:
        data += chunk(b"PLTE", plte)
    if trns is not None:
        data += chunk(b"tRNS", trns)
    data += chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")
    open(path, "wb").write(data)

def pack_bits(values, depth):
    out, acc, n = bytearray(), 0, 0
    for v in values:
        acc = (acc << depth) | v; n += depth
        if n == 8:
            out.append(acc); acc, n = 0, 0
    if n:
        out.append(acc << (8 - n))
    return bytes(out)

def write_expected(path, w, h, pixels):
    with open(path, "wb") as f:
        f.write(struct.pack(">II", w, h))
        for p in pixels:
            f.write(bytes(p))

def sample(x, y, maxv):
    return (x * 7 + y * 13 + x * y) % (maxv + 1)

def gen_gray(depth, trns_value=None):
    maxv = (1 << depth) - 1
    rows, px = [], []
    for y in range(H):
        vals = [sample(x, y, maxv) for x in range(W)]
        if depth == 16:
            rows.append(b"".join(struct.pack(">H", v * 257 if maxv == 65535 else v) for v in vals))
        else:
            rows.append(pack_bits(vals, depth) if depth < 8 else bytes(vals))
        for v in vals:
            g = (v >> 8) if depth == 16 else v * 255 // maxv
            a = 0 if trns_value is not None and v == trns_value else 255
            px.append((g, g, g, a))
    return rows, px

def main():
    # Grayscale 1/2/4/8/16
    for d in (1, 2, 4, 8, 16):
        maxv = (1 << d) - 1
        rows, px = [], []
        for y in range(H):
            vals = [sample(x, y, maxv) for x in range(W)]
            if d == 16:
                rows.append(b"".join(struct.pack(">H", v) for v in vals))
                px += [((v >> 8),) * 3 + (255,) for v in vals]
            elif d == 8:
                rows.append(bytes(vals)); px += [(v, v, v, 255) for v in vals]
            else:
                rows.append(pack_bits(vals, d)); px += [((v * 255 // maxv),) * 3 + (255,) for v in vals]
        name = f"gray{d}"
        write_png(f"{OUT}/{name}.png", W, H, d, 0, rows)
        write_expected(f"{OUT}/{name}.rgba", W, H, px)
    # Gray 8 with tRNS
    rows, px = [], []
    for y in range(H):
        vals = [sample(x, y, 255) for x in range(W)]
        rows.append(bytes(vals)); px += [(v, v, v, 0 if v == 20 else 255) for v in vals]
    write_png(f"{OUT}/gray8_trns.png", W, H, 8, 0, rows, trns=struct.pack(">H", 20))
    write_expected(f"{OUT}/gray8_trns.rgba", W, H, px)
    # RGB 8/16, RGBA 8/16, GA 8/16
    for color, ch, name in ((2, 3, "rgb"), (6, 4, "rgba"), (4, 2, "ga")):
        for d in (8, 16):
            rows, px = [], []
            for y in range(H):
                row = b""
                for x in range(W):
                    s = [sample(x + 3 * c, y + c, 255) for c in range(ch)]
                    if d == 16:
                        row += b"".join(struct.pack(">H", v * 256 + (x & 255)) for v in s)
                    else:
                        row += bytes(s)
                    if ch == 3: px.append((s[0], s[1], s[2], 255))
                    elif ch == 4: px.append(tuple(s))
                    else: px.append((s[0], s[0], s[0], s[1]))
                rows.append(row)
            write_png(f"{OUT}/{name}{d}.png", W, H, d, color, rows)
            write_expected(f"{OUT}/{name}{d}.rgba", W, H, px)
    # Palette 1/2/4/8 with tRNS on some entries
    for d in (1, 2, 4, 8):
        n = 1 << d
        pal = [((i * 37) % 256, (i * 91) % 256, (i * 151) % 256) for i in range(n)]
        trns = bytes([(i * 60) % 256 for i in range(min(n, 5))])
        rows, px = [], []
        for y in range(H):
            vals = [sample(x, y, n - 1) for x in range(W)]
            rows.append(pack_bits(vals, d) if d < 8 else bytes(vals))
            for v in vals:
                a = trns[v] if v < len(trns) else 255
                px.append(pal[v] + (a,))
        write_png(f"{OUT}/pal{d}.png", W, H, d, 3, rows, plte=b"".join(bytes(p) for p in pal), trns=trns)
        write_expected(f"{OUT}/pal{d}.rgba", W, H, px)
    # Interlaced versions via ImageMagick
    if shutil.which("convert"):
        for name in ("rgba8", "pal4", "gray1", "rgb16"):
            src = f"{OUT}/{name}.png"
            subprocess.run(["convert", src, "-interlace", "PNG", "-define", "png:preserve-colormap=true",
                            "-define", f"png:bit-depth={16 if name.endswith('16') else 8}",
                            f"PNG{'64' if name.endswith('16') else '32'}:{OUT}/{name}_adam7.png"], check=True)
            shutil.copy(f"{OUT}/{name}.rgba", f"{OUT}/{name}_adam7.rgba")
    # DEFLATE streams from CPython's zlib at several levels/strategies
    text = b"".join(b"line %d: the quick brown fox jumps over the lazy dog\n" % (i % 97) for i in range(2000))
    open(f"{OUT}/text.bin", "wb").write(text)
    for lvl in (1, 6, 9):
        open(f"{OUT}/text.l{lvl}.zlib", "wb").write(zlib.compress(text, lvl))
    c = zlib.compressobj(6, zlib.DEFLATED, -15, 9, zlib.Z_HUFFMAN_ONLY)
    open(f"{OUT}/text.huff.deflate", "wb").write(c.compress(text) + c.flush())
    c = zlib.compressobj(6, zlib.DEFLATED, -15, 9, zlib.Z_RLE)
    open(f"{OUT}/text.rle.deflate", "wb").write(c.compress(text) + c.flush())
    c = zlib.compressobj(6, zlib.DEFLATED, -15, 9, zlib.Z_FIXED)
    open(f"{OUT}/text.fixed.deflate", "wb").write(c.compress(text) + c.flush())
    open(f"{OUT}/text.gz", "wb").write(gzip.compress(text, 9))
    print("fixtures written to", os.path.normpath(OUT))

def brotli_fixtures():
    """text.br, and words.br: static dictionary words under many transforms."""
    try:
        import brotli
    except ImportError:
        print("no brotli module; skipping the Brotli fixtures")
        return
    text = open(f"{OUT}/text.bin", "rb").read()
    open(f"{OUT}/text.br", "wb").write(brotli.compress(text, quality=5))
    words = zlib.decompress(open(f"{OUT}/../../../crates/cs-codec/src/brotli_dictionary.bin.z", "rb").read())
    bits = [10, 10, 11, 11, 10, 10, 10, 10, 10, 9, 9, 8, 7, 7, 8, 7, 7, 6, 6, 5, 5]
    out, start = [], 0
    for n, b in enumerate(bits, 4):
        for i in range(24):
            at = start + n * (i * 37 % (1 << b))
            w = words[at:at + n]
            w = [w, w.capitalize(), w.upper(), w[1:], w[:-1], w[2:], w[:-3], w][i % 8]
            out.append(w + [b" ", b", ", b'="', b" of ", b"\n"][i % 5])
        start += n << b
    text = b"".join(out)
    open(f"{OUT}/words.bin", "wb").write(text)
    open(f"{OUT}/words.br", "wb").write(brotli.compress(text))

if __name__ == "__main__" and sys.argv[1:] != ["webp"]:
    main()
    brotli_fixtures()


def pil_fixtures():
    """JPEG / GIF / BMP fixtures written by Pillow, with Pillow's own decoded
    pixels as the expected output (JPEG is compared with a tolerance)."""
    try:
        from PIL import Image, ImageDraw
    except ImportError:
        print("Pillow not installed: skipping JPEG/GIF/BMP fixtures")
        return
    import random
    random.seed(7)
    W2, H2 = 61, 37
    img = Image.new("RGB", (W2, H2))
    px = img.load()
    for y in range(H2):
        for x in range(W2):
            px[x, y] = ((x * 4) % 256, (y * 6) % 256, ((x + y) * 3) % 256)
    d = ImageDraw.Draw(img)
    d.ellipse((10, 5, 40, 30), fill=(250, 220, 30))
    d.rectangle((44, 8, 58, 30), fill=(20, 40, 200))
    d.line((0, 36, 60, 0), fill=(255, 255, 255), width=2)

    def expect(name, im):
        rgba = im.convert("RGBA")
        write_expected(f"{OUT}/{name}.rgba", rgba.width, rgba.height, list(rgba.getdata()))

    for name, kw in (("jpeg420", dict(quality=90, subsampling=2)),
                     ("jpeg422", dict(quality=90, subsampling=1)),
                     ("jpeg444", dict(quality=95, subsampling=0)),
                     ("jpegprog", dict(quality=85, progressive=True, subsampling=2)),
                     ("jpegprog444", dict(quality=90, progressive=True, subsampling=0))):
        path = f"{OUT}/{name}.jpg"
        img.save(path, "JPEG", **kw)
        expect(name, Image.open(path))
    gray = img.convert("L")
    gray.save(f"{OUT}/jpeggray.jpg", "JPEG", quality=90)
    expect("jpeggray", Image.open(f"{OUT}/jpeggray.jpg"))
    try:
        img.save(f"{OUT}/jpegrst.jpg", "JPEG", quality=90, restart_marker_blocks=3)
        expect("jpegrst", Image.open(f"{OUT}/jpegrst.jpg"))
    except TypeError:
        pass
    # GIF: palette with transparency (Pillow writes interlaced GIFs by default)
    pal = img.quantize(colors=64)
    pal.info["transparency"] = 0
    pal.save(f"{OUT}/gif_trans.gif", transparency=0)
    expect("gif_trans", Image.open(f"{OUT}/gif_trans.gif"))
    pal.save(f"{OUT}/gif_plain.gif", interlace=False)
    expect("gif_plain", Image.open(f"{OUT}/gif_plain.gif"))
    frames = [Image.new("P", (20, 10), i) for i in range(3)]
    for i, f in enumerate(frames):
        f.putpalette([255, 0, 0, 0, 255, 0, 0, 0, 255] + [0] * 759)
    frames[0].save(f"{OUT}/gif_anim.gif", save_all=True, append_images=frames[1:], duration=[100, 200, 300], loop=0)
    # BMP variants
    img.save(f"{OUT}/bmp24.bmp")
    expect("bmp24", Image.open(f"{OUT}/bmp24.bmp"))
    rgba = img.convert("RGBA")
    rgba.putpixel((0, 0), (10, 20, 30, 128))
    rgba.save(f"{OUT}/bmp32.bmp")
    expect("bmp32", Image.open(f"{OUT}/bmp32.bmp"))
    img.quantize(colors=200).save(f"{OUT}/bmp8.bmp")
    expect("bmp8", Image.open(f"{OUT}/bmp8.bmp"))
    img.convert("1").save(f"{OUT}/bmp1.bmp")
    expect("bmp1", Image.open(f"{OUT}/bmp1.bmp"))


if __name__ == "__main__" and sys.argv[1:] != ["webp"]:
    pil_fixtures()


def blend_nonpremult(src, dst):
    """libwebp's animation blending (non-premultiplied "source over")."""
    sa = src[3]
    if sa == 0:
        return dst
    if sa == 255:
        return src
    dfa = (dst[3] * (256 - sa)) >> 8
    ba = sa + dfa
    scale = (1 << 24) // ba
    return tuple(((src[k] * sa + dst[k] * dfa) * scale) >> 24 for k in range(3)) + (ba,)


def composite_expected(anim, name, cw, ch, tmp):
    """Write NAME.N.rgba for each frame of ANIM: dwebp's decode of each
    stored rectangle, composited as libwebp's animation decoder does."""
    info = subprocess.run(["webpmux", "-info", anim], check=True, capture_output=True, text=True).stdout
    rows = [l.split() for l in info.splitlines() if l.strip()[:1].isdigit() and ":" in l.split()[0]]
    canvas = [(0, 0, 0, 0)] * (cw * ch)
    dispose = None
    for n, r in enumerate(rows, 1):
        fw, fh, fx, fy = int(r[1]), int(r[2]), int(r[4]), int(r[5])
        disp, blend = r[7], r[8]
        sub = f"{tmp}/sub{n}.webp"
        subprocess.run(["webpmux", "-get", "frame", str(n), anim, "-o", sub], check=True,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        pam = f"{tmp}/sub{n}.pam"
        subprocess.run(["dwebp", "-quiet", "-nodither", "-pam", sub, "-o", pam], check=True)
        body = open(pam, "rb").read().partition(b"ENDHDR\n")[2]
        if dispose:
            dx, dy, dw, dh = dispose
            for y in range(dy, dy + dh):
                for x in range(dx, dx + dw):
                    canvas[y * cw + x] = (0, 0, 0, 0)
        for y in range(fh):
            for x in range(fw):
                src = tuple(body[(y * fw + x) * 4:(y * fw + x) * 4 + 4])
                i = (fy + y) * cw + fx + x
                canvas[i] = blend_nonpremult(src, canvas[i]) if blend == "yes" else src
        dispose = (fx, fy, fw, fh) if disp == "background" else None
        write_expected(f"{OUT}/{name}.{n}.rgba", cw, ch, canvas)


def webp_fixtures():
    """WebP fixtures written by libwebp's command-line tools (cwebp,
    img2webp, webpmux) from images drawn with Pillow, each with dwebp's
    decoded RGBA as the expected output (`apt-get install webp`). Lossless
    files must decode exactly; lossy ones within a small tolerance."""
    import tempfile
    try:
        from PIL import Image, ImageDraw
    except ImportError:
        print("Pillow not installed: skipping WebP fixtures")
        return
    if not all(shutil.which(t) for t in ("cwebp", "dwebp", "img2webp", "webpmux")):
        print("cwebp/dwebp/img2webp/webpmux not installed: skipping WebP fixtures")
        return
    tmp = tempfile.mkdtemp()

    def scene(w, h, alpha=False):
        img = Image.new("RGBA", (w, h))
        px = img.load()
        for y in range(h):
            for x in range(w):
                a = 255 if not alpha else (x * 255 // max(w - 1, 1)) if y < h // 2 else (255 if (x // 4 + y // 4) % 2 else 0)
                px[x, y] = ((x * 4) % 256, (y * 6) % 256, ((x + y) * 3) % 256, a)
        d = ImageDraw.Draw(img)
        d.ellipse((w // 6, h // 7, w * 2 // 3, h * 4 // 5), fill=(250, 220, 30, 255 if not alpha else 200))
        d.rectangle((w * 3 // 4, h // 5, w - 3, h * 4 // 5), fill=(20, 40, 200, 255))
        d.line((0, h - 1, w - 1, 0), fill=(255, 255, 255, 255), width=2)
        return img

    def expect(name):
        pam = f"{tmp}/{name}.pam"
        subprocess.run(["dwebp", "-quiet", "-nodither", "-pam", f"{OUT}/{name}.webp", "-o", pam], check=True)
        data = open(pam, "rb").read()
        header, _, body = data.partition(b"ENDHDR\n")
        fields = dict(l.split(b" ", 1) for l in header.split(b"\n")[1:] if b" " in l)
        w, h = int(fields[b"WIDTH"]), int(fields[b"HEIGHT"])
        assert int(fields[b"DEPTH"]) == 4 and len(body) == w * h * 4
        with open(f"{OUT}/{name}.rgba", "wb") as f:
            f.write(struct.pack(">II", w, h) + body)

    def cwebp(name, src, *args):
        subprocess.run(["cwebp", "-quiet", *args, src, "-o", f"{OUT}/{name}.webp"], check=True)
        expect(name)

    rgb = f"{tmp}/rgb.png"
    scene(61, 37).convert("RGB").save(rgb)
    rgba = f"{tmp}/rgba.png"
    scene(61, 37, alpha=True).save(rgba)
    even = f"{tmp}/even.png"
    scene(32, 20).convert("RGB").save(even)
    pal = f"{tmp}/pal.png"
    scene(45, 23).convert("RGB").quantize(colors=12).convert("RGB").save(pal)
    two = f"{tmp}/two.png"
    scene(45, 23).convert("1").convert("RGB").save(two)
    # lossless: predictors, cross-colour, subtract-green, cache, palettes
    cwebp("webp_ll", rgb, "-lossless", "-z", "9")
    cwebp("webp_ll_fast", rgb, "-lossless", "-z", "0")
    cwebp("webp_ll_alpha", rgba, "-lossless", "-exact")
    cwebp("webp_ll_pal", pal, "-lossless")
    cwebp("webp_ll_2col", two, "-lossless")
    # lossy: normal and simple loop filters, segments, sharpness, sizes
    cwebp("webp_lossy", rgb, "-q", "80")
    cwebp("webp_lossy_q20", rgb, "-q", "20", "-sharpness", "5")
    cwebp("webp_lossy_simple", rgb, "-q", "60", "-nostrong", "-segments", "1")
    cwebp("webp_lossy_hq", rgb, "-q", "98", "-f", "0", "-sns", "0")
    cwebp("webp_lossy_even", even, "-q", "75")
    # lossy with alpha: VP8X + ALPH, compressed with each filter, or raw
    cwebp("webp_alpha", rgba, "-q", "80", "-alpha_filter", "best")
    cwebp("webp_alpha_raw", rgba, "-q", "70", "-alpha_method", "0", "-alpha_filter", "none")
    for f in ("fast",):
        cwebp(f"webp_alpha_{f}", rgba, "-q", "70", "-alpha_filter", f)
    # animation: three 30x20 frames; img2webp stores the changed rectangle
    # of each, with blending and disposal of its choosing (frame 3 punches
    # a transparent hole, so it cannot simply blend). The expected
    # composites are dwebp's decodes of the stored rectangles, composited
    # here the way libwebp's animation decoder does it.
    frames = []
    img = scene(30, 20)
    for i in range(3):
        d = ImageDraw.Draw(img)
        if i == 1:
            d.rectangle((3, 4, 14, 11), fill=(255, 0, 0, 255))
        elif i == 2:
            d.rectangle((16, 6, 25, 15), fill=(0, 0, 255, 255))
            d.rectangle((1, 1, 6, 5), fill=(0, 0, 0, 0))
        p = f"{tmp}/f{i}.png"
        img.save(p)
        frames.append(p)
    anim = f"{OUT}/webp_anim.webp"
    subprocess.run(["img2webp", "-loop", "0", "-d", "100", frames[0], "-lossy", "-q", "90", "-d", "200",
                    frames[1], "-lossless", "-d", "300", frames[2], "-o", anim], check=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    composite_expected(anim, "webp_anim", 30, 20, tmp)
    # disposal and blending with semi-transparent frames, assembled by hand:
    # a lossless frame, a lossy frame with alpha disposed after showing, and
    # a frame blended over what is left
    parts = []
    for i, (w, h, c, q) in enumerate([(24, 16, None, None), (10, 8, (200, 30, 30, 160), "70"),
                                      (12, 10, (30, 200, 30, 90), None)]):
        p = f"{tmp}/d{i}.png"
        (scene(w, h, alpha=True) if c is None else Image.new("RGBA", (w, h), c)).save(p)
        out = f"{tmp}/d{i}.webp"
        subprocess.run(["cwebp", "-quiet", *(["-q", q] if q else ["-lossless", "-exact"]), p, "-o", out], check=True)
        parts.append(out)
    anim = f"{OUT}/webp_anim_dispose.webp"
    subprocess.run(["webpmux", "-frame", parts[0], "+50+0+0+0-b", "-frame", parts[1], "+60+4+2+1+b",
                    "-frame", parts[2], "+70+8+4+0+b", "-loop", "1", "-o", anim], check=True,
                   stdout=subprocess.DEVNULL)
    composite_expected(anim, "webp_anim_dispose", 24, 16, tmp)
    shutil.rmtree(tmp)


def archives():
    """tar.xz archives with a name too long for the ustar header: GNU in one
    block, pax in blocks of 100 KiB that say how long they are."""
    import io, tarfile
    big = b"".join(bytes([i * i % 256]) * (i % 700) for i in range(700))
    for fmt, name in ((tarfile.GNU_FORMAT, "gnu"), (tarfile.PAX_FORMAT, "pax")):
        raw = io.BytesIO()
        with tarfile.open(fileobj=raw, mode="w", format=fmt) as t:
            for path, data, mode in (("top/Release", None, 0o755), ("top/Release/run", b"#!\n", 0o755),
                                     ("top/Resources/" + "long name/" * 20 + "big", big, 0o644),
                                     ("top/include/empty", b"", 0o644), ("top/LICENSE.txt", b"free", 0o644)):
                info = tarfile.TarInfo(path)
                info.mode = mode
                info.type = tarfile.DIRTYPE if data is None else tarfile.REGTYPE
                info.size = len(data or b"")
                t.addfile(info, io.BytesIO(data or b""))
        blocks = ["-T2", "--block-size=100KiB"] if name == "pax" else ["-T1"]
        with open(f"{OUT}/{name}.tar.xz", "wb") as f:
            subprocess.run(["xz", *blocks], input=raw.getvalue(), stdout=f, check=True)
    # a block longer than the decoder takes at once, repeating at a distance
    # near the dictionary's size
    period = bytes(((i * i) >> 7) & 0xFF for i in range(60_000))
    with open(f"{OUT}/long.xz", "wb") as f:
        subprocess.run(["xz", "-T1", "--check=crc32", "--lzma2=dict=64KiB"],
                       input=(period * 334)[:20_000_000], stdout=f, check=True)


if __name__ == "__main__":
    archives()
    webp_fixtures()
