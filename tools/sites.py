#!/usr/bin/env python3
"""Load the sites of sites.tsv in cellsurf, headlessly, and report which are usable.

    cargo build --release                      # or --no-default-features
    tools/sites.py --engine native --engine cef

Each page gets a fresh profile. A screenshot, the visible text and the
console log of every page, and report.md, go to --out (default target/sites).

A page passes when it shows every string sites.tsv asks for, at least the
given amount of text and visible links, and no bot check. "blocked" means the
site refused us with a bot check or an error page; cellsurf does not work
around those. Look at the screenshots too: a page can pass and still be laid
out badly. Video playback is not checked.

This uses the live network, so it is not part of tools/gate.sh or CI.
Chromium refuses to run as root: run --engine cef as an ordinary user.
"""
import argparse
import concurrent.futures
import os
import pathlib
import re
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parent.parent
# Phrases of bot checks and refusals. Only looked for in short pages, so an
# article that merely mentions one does not count.
BLOCKED = re.compile(
    r"access denied|captcha|verify (that )?you('| a)re (a )?human|are you a robot|"
    r"not a robot|unusual traffic|just a moment|enable javascript and cookies|"
    r"you have been blocked|request (was )?blocked|performing security verification|"
    r"bots use duckduckgo|confirm that you're a human|verify to continue|"
    r"something went wrong on our end|"
    r"pardon our interruption|403 forbidden|too many requests|whoa there",
    re.I,
)
ERROR_PAGE = re.compile(r"^load error (.*)$", re.M)


def sites():
    for line in (ROOT / "tools" / "sites.tsv").read_text().splitlines():
        if line and not line.startswith("#"):
            name, category, url, expect, chars, links = line.split("\t")
            yield name, category, url, expect.split("|"), int(chars), int(links)


def refusal(url):
    """The HTTP status if the server refuses cellsurf's User-Agent, else None."""
    version = re.search(r'^version = "([^"]+)"', (ROOT / "Cargo.toml").read_text(), re.M)
    agent = f"cellsurf/{version[1] if version else 0} (+https://github.com/farvanyoshi/bored-w-claude)"
    try:
        urllib.request.urlopen(urllib.request.Request(url, headers={"User-Agent": agent}), timeout=20)
    except urllib.error.HTTPError as e:
        return e.code if e.code in (401, 403, 429) else None
    except OSError:
        pass
    return None


def judge(text, expect, min_chars, min_links):
    _title, links, body = (text.split("\n", 2) + ["0", ""])[:3]
    links = int(links) if links.isdigit() else 0
    if len(body) < 3000 and (found := BLOCKED.search(text)):
        return "blocked", f"page says “{found[0]}”"
    why = []
    missing = [s for s in expect if s.lower() not in text.lower()]
    if missing:
        why.append("missing " + ", ".join(f"“{s}”" for s in missing))
    if len(body) < min_chars:
        why.append(f"{len(body)} characters of text, want {min_chars}")
    if links < min_links:
        why.append(f"{links} visible links, want {min_links}")
    return ("fail", "; ".join(why)) if why else ("pass", "")


def load(binary, engine, site, out, wait):
    name, _, url, expect, min_chars, min_links = site
    files = {k: out / f"{name}.{k}" for k in ("png", "txt", "console", "log")}
    for f in files.values():
        f.unlink(missing_ok=True)
    start = time.monotonic()
    with tempfile.TemporaryDirectory() as home:
        cmd = [binary, "--engine", engine, "--temp-profile", "--wait", str(wait),
               "--dump-png", files["png"], "--dump-text", files["txt"],
               "--dump-console", files["console"], url]
        try:
            run = subprocess.run(cmd, env={**os.environ, "CELLSURF_HOME": home},
                                 capture_output=True, text=True, errors="replace", timeout=90)
            code, err = run.returncode, run.stderr
        except subprocess.TimeoutExpired as e:
            code, err = "timeout", (e.stderr or b"").decode(errors="replace")
    seconds = time.monotonic() - start
    files["log"].write_text(err)
    if code == 0:
        text = files["txt"].read_text(errors="replace")
        status, why = judge(text, expect, min_chars, min_links)
        if status == "fail" and (code_ := refusal(url)):
            status, why = "blocked", f"server answers {code_}; {why}"
        if status != "pass" and (found := ERROR_PAGE.search(err)):
            why = f"load error {found[1][:150]}; {why}"
    elif code == "timeout":
        status, why = "fail", "no result after 90 s"
    else:
        last = err.strip().splitlines()[-1:] or ["no message"]
        status, why = "fail", f"exit {code}: {last[0][:200]}"
    return status, why, seconds


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("ids", nargs="*", help="only these sites")
    p.add_argument("--engine", action="append", choices=("native", "cef"), help="default: native")
    p.add_argument("--binary", default=str(ROOT / "target" / "release" / "cellsurf"))
    p.add_argument("--out", type=pathlib.Path, default=ROOT / "target" / "sites")
    p.add_argument("--skip", action="append", default=[], metavar="ID=REASON",
                   help="do not load a site that cannot be reached from here")
    p.add_argument("--wait", type=int, default=3000, help="settle time per page in ms")
    p.add_argument("--jobs", type=int, default=3)
    args = p.parse_args()
    engines = args.engine or ["native"]
    skip = dict((s.split("=", 1) + ["skipped by --skip"])[:2] for s in args.skip)
    every = list(sites())
    unknown = (set(args.ids) | set(skip)) - {s[0] for s in every}
    if unknown:
        p.error("no such site: " + ", ".join(sorted(unknown)))
    chosen = [s for s in every if not args.ids or s[0] in args.ids]

    results = {}
    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        running = {}
        for engine in engines:
            out = (args.out / engine).resolve()
            out.mkdir(parents=True, exist_ok=True)
            for site in chosen:
                if site[0] in skip:
                    results[engine, site[0]] = ("skipped", skip[site[0]], 0.0)
                else:
                    running[pool.submit(load, args.binary, engine, site, out, args.wait)] = engine, site[0]
        for done in concurrent.futures.as_completed(running):
            engine, name = running[done]
            results[engine, name] = status, why, seconds = done.result()
            print(f"{engine:6} {name:14} {status:7} {seconds:5.1f}s  {why}", flush=True)

    lines = ["| Site | Category | " + " | ".join(engines) + " |",
             "|---|---|" + "---|" * len(engines)]
    for name, category, *_ in chosen:
        cells = []
        for engine in engines:
            status, why, _ = results[engine, name]
            cells.append(status + (": " + why.replace("|", "\\|") if why else ""))
        lines.append(f"| {name} | {category} | " + " | ".join(cells) + " |")
    totals = ", ".join(
        f"{e}: {sum(results[e, s[0]][0] == 'pass' for s in chosen)}/{len(chosen)} pass" for e in engines
    )
    args.out.mkdir(parents=True, exist_ok=True)
    (args.out / "report.md").write_text("\n".join([totals, "", *lines]) + "\n")
    print(totals, f"(report: {args.out / 'report.md'})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
