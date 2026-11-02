#!/usr/bin/env python3
"""Drive an X server with synthetic input (XTest) and take screenshots.

Used to check cellsurf by hand in a real terminal (xterm, kitty) running
under Xvfb, where no human can click. Needs python-xlib (Ubuntu package
`python3-xlib`, or `pip install --target DIR python-xlib` and pass
`--xlib DIR`) and ImageMagick's `import` for screenshots.

    python3 tools/xdrive.py [--display :91] [--xlib DIR] 'CMD ARGS ; CMD ARGS ; ...'

Commands, run in order:
    move X Y            pointer to root-window pixel (X, Y)
    click [BUTTON]      press+release (1 left, 2 middle, 3 right)
    wheel up|down [N]   N wheel notches
    key KEYSYM          one key; "C-x" for Ctrl, single capitals are shifted
    type TEXT           type the rest of the command literally
    sleep SECONDS
    shot FILE [GEOM]    screenshot (default geometry 1000x800+0+0)

Example (xterm rig from HANDOFF.md):
    python3 tools/xdrive.py 'move 300 200 ; click ; sleep 1 ; shot /tmp/a.png'
"""
import argparse
import subprocess
import sys
import time

ap = argparse.ArgumentParser()
ap.add_argument("--display", default=":91")
ap.add_argument("--xlib", help="directory containing the Xlib package")
ap.add_argument("script", nargs="+")
args = ap.parse_args()
if args.xlib:
    sys.path.insert(0, args.xlib)

from Xlib import X, XK, display  # noqa: E402
from Xlib.ext import xtest  # noqa: E402

d = display.Display(args.display)

SPECIAL = {" ": "space", ".": "period", "/": "slash", ":": "colon", "-": "minus", "_": "underscore",
           "?": "question", "=": "equal", "+": "plus", "(": "parenleft", ")": "parenright",
           '"': "quotedbl", "'": "apostrophe", ";": "semicolon", ",": "comma", "!": "exclam",
           "<": "less", ">": "greater", "&": "ampersand"}
SHIFTED = set('ABCDEFGHIJKLMNOPQRSTUVWXYZ:_?+()"!<>&')


def keycode(sym):
    ks = XK.string_to_keysym(sym)
    if ks == 0 and len(sym) == 1:
        ks = ord(sym)
    return d.keysym_to_keycode(ks)


def press_key(sym, shift=False, ctrl=False):
    mods = []
    if shift:
        mods.append(d.keysym_to_keycode(XK.XK_Shift_L))
    if ctrl:
        mods.append(d.keysym_to_keycode(XK.XK_Control_L))
    for m in mods:
        xtest.fake_input(d, X.KeyPress, m)
    kc = keycode(sym)
    xtest.fake_input(d, X.KeyPress, kc)
    xtest.fake_input(d, X.KeyRelease, kc)
    for m in mods:
        xtest.fake_input(d, X.KeyRelease, m)
    d.sync()
    time.sleep(0.05)


for cmd in " ".join(args.script).split(" ; "):
    p = cmd.split()
    if not p:
        continue
    c = p[0]
    if c == "move":
        xtest.fake_input(d, X.MotionNotify, x=int(p[1]), y=int(p[2]))
        d.sync()
        time.sleep(0.1)
    elif c == "click":
        b = int(p[1]) if len(p) > 1 else 1
        xtest.fake_input(d, X.ButtonPress, b)
        d.sync()
        time.sleep(0.05)
        xtest.fake_input(d, X.ButtonRelease, b)
        d.sync()
        time.sleep(0.1)
    elif c == "wheel":
        b = 4 if p[1] == "up" else 5
        for _ in range(int(p[2]) if len(p) > 2 else 1):
            xtest.fake_input(d, X.ButtonPress, b)
            xtest.fake_input(d, X.ButtonRelease, b)
            d.sync()
            time.sleep(0.05)
    elif c == "key":
        sym, shift, ctrl = p[1], False, False
        if sym.startswith("C-"):
            ctrl, sym = True, sym[2:]
        if len(sym) == 1 and sym in SHIFTED:
            shift = True
        press_key(SPECIAL.get(sym, sym), shift=shift, ctrl=ctrl)
    elif c == "type":
        for ch in cmd[5:]:
            press_key(SPECIAL.get(ch, ch), shift=ch in SHIFTED)
    elif c == "sleep":
        time.sleep(float(p[1]))
    elif c == "shot":
        geom = p[2] if len(p) > 2 else "1000x800+0+0"
        subprocess.run(["import", "-window", "root", "-crop", geom, p[1]],
                       env={"DISPLAY": args.display}, check=False)
    else:
        sys.exit(f"unknown command: {c}")
