#!/usr/bin/env python3
"""Generate small codec test fixtures (PNG in every color type / bit depth,
interlaced variants, raw DEFLATE/zlib/gzip streams from CPython's zlib).

Each image fixture NAME.png comes with NAME.rgba: the expected decoded pixels
as raw RGBA8 (prefixed by u32 BE width and height). Run from the repo root:

    python3 tools/gen_fixtures.py

Requires only the standard library (+ ImageMagick `convert` for the
interlaced variants, skipped if unavailable).
"""
import os, struct, zlib, gzip, subprocess, shutil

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

if __name__ == "__main__":
    main()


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


if __name__ == "__main__":
    pil_fixtures()
