#!/usr/bin/env python3
"""Runs every file that crates/kelp/src/bin/test262.rs skipped against standalone kelp CLI.

This verifies honestly whether any skipped file actually passes or fails in kelp,
so our comparison reports true zero-skip numbers over all 48,882 files.
"""
import argparse
import concurrent.futures
import json
import os
import re
import subprocess
import tempfile
import time
from collections import defaultdict
from pathlib import Path

from run_t262_d8_fast import parse_meta, test_modes

KELP_SHIM_JS = r"""
var $262 = {
  global: globalThis,
  evalScript: function(src) { return (0, eval)(src); },
  gc: function() {},
  detachArrayBuffer: function() { throw new TypeError('detachArrayBuffer unavailable in kelp CLI'); }
};
var print = function() {
  var parts = [];
  for (var i = 0; i < arguments.length; i++) parts.push(String(arguments[i]));
  console.log(parts.join(' '));
};
"""


def error_name(text: str) -> str:
    m = re.search(r"(?:Uncaught )?([A-Za-z_$][A-Za-z0-9_$]*Error)\b", text)
    return m.group(1) if m else ""


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--kelp", required=True)
    ap.add_argument("--root", required=True)
    ap.add_argument("--kelp-json", required=True)
    ap.add_argument("--jobs", type=int, default=4)
    ap.add_argument("--timeout", type=float, default=5.0)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    root = Path(args.root).resolve()
    hdir = root / "harness"
    data = json.loads(Path(args.kelp_json).read_text())
    # Inspect format of kelp json
    if isinstance(data, list):
        skipped = sorted({r["path"] for r in data if r.get("status") == "skip"})
    elif isinstance(data, dict) and "results" in data:
        skipped = sorted({r["path"] for r in data["results"] if r.get("status") == "skip"})
    else:
        raise ValueError(f"Unknown kelp json schema: {list(data.keys()) if isinstance(data, dict) else type(data)}")
    print(f"Found {len(skipped)} skipped files in {args.kelp_json}", flush=True)

    harness_cache = {}
    for hp in hdir.glob("*.js"):
        harness_cache[hp.name] = hp.read_text("utf-8", errors="replace")

    t0 = time.monotonic()

    def run_one(rel):
        full = root / rel
        src = full.read_text("utf-8", errors="replace")
        meta = parse_meta(src)
        flags = set(meta["flags"])
        is_async = "async" in flags
        neg = meta["negative"]
        ms = test_modes(meta)
        worst = "pass"
        wmsg = ""
        outcomes = {}
        for m in ms:
            if m == "raw":
                script = src
                suffix = ".js"
                cmd_extra = []
            elif m == "module":
                # kelp CLI loads modules with --module; harness must be inlined carefully
                # Wait: ES module cannot have static imports after statements unless fine,
                # so prepend non-import harness before module source.
                incs = ["assert.js", "sta.js"] + (["doneprintHandle.js"] if is_async else []) + meta["includes"]
                pre = KELP_SHIM_JS + "\n" + "\n;\n".join(harness_cache.get(i, "") for i in incs)
                # Place harness inside a separate temp file? kelp CLI only takes one file;
                # inline harness at top of .mjs (note: import/export hoisting still works in ES modules!).
                script = pre + "\n;\n" + src
                suffix = ".mjs"
                cmd_extra = ["--module"]
            else:
                incs = ["assert.js", "sta.js"] + (["doneprintHandle.js"] if is_async else []) + meta["includes"]
                pre = KELP_SHIM_JS + "\n" + "\n;\n".join(harness_cache.get(i, "") for i in incs)
                body = ('"use strict";\n' + src) if m == "strict" else src
                # Note: "use strict" only takes effect at top of script or via eval; kelp's own runner
                # compiles harness and test separately. For skipped tests, use (0, eval) for strictness
                # ONLY when not negative:parse, else direct body with "use strict" directive above?
                # Wait: let's put the body in a separate eval? Even simpler: for sloppy/strict, run directly!
                if m == "strict" and not neg:
                    script = pre + "\n;(0, eval)(" + json.dumps(body) + ");\n"
                else:
                    script = pre + "\n;\n" + body
                suffix = ".js"
                cmd_extra = []

            # For module tests that import *_FIXTURE.js, write temp file in same dir? No, never write into test262!
            # Instead, rewrite relative imports `./foo` to absolute path of full.parent / 'foo'.
            if m == "module":
                parent = str(full.parent)
                script = re.sub(
                    r"""((?:from|import)\s*['"])(\.[^'"]+)(['"])""",
                    lambda mo: f"{mo.group(1)}{os.path.join(parent, mo.group(2))}{mo.group(3)}",
                    script,
                )

            with tempfile.NamedTemporaryFile("w", suffix=suffix, encoding="utf-8", delete=False) as tf:
                tf.write(script)
                tpath = tf.name
            try:
                p = subprocess.run(
                    [args.kelp] + cmd_extra + [tpath],
                    capture_output=True,
                    text=True,
                    timeout=args.timeout,
                    errors="replace",
                )
                if p.returncode < 0:
                    st, em = "crash", f"signal {-p.returncode}"
                elif p.returncode != 0:
                    txt = (p.stderr or "") + "\n" + (p.stdout or "")
                    en = error_name(txt)
                    if neg and en == neg[1]:
                        st, em = "pass", ""
                    elif neg:
                        st, em = "fail", f"expected {neg[0]}:{neg[1]}, got {en or txt.strip()[:80]}"
                    else:
                        first = txt.strip().splitlines()
                        st, em = "fail", first[0][:160] if first else f"exit {p.returncode}"
                else:
                    if neg:
                        st, em = "fail", f"expected {neg[0]}:{neg[1]} to be thrown"
                    elif is_async:
                        if any(l == "Test262:AsyncTestComplete" for l in p.stdout.splitlines()):
                            st, em = "pass", ""
                        else:
                            st, em = "fail", "async test did not call $DONE"
                    else:
                        st, em = "pass", ""
            except subprocess.TimeoutExpired:
                st, em = "timeout", f">{args.timeout}s"
            finally:
                try:
                    os.unlink(tpath)
                except OSError:
                    pass
            outcomes[m] = [st, em]
            if st != "pass" and worst == "pass":
                worst = st
                wmsg = em
        return rel, worst, wmsg, outcomes, meta["features"]

    results = {}
    counts = defaultdict(lambda: defaultdict(int))
    by_feat = defaultdict(lambda: defaultdict(int))
    done = 0
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.jobs) as ex:
        for rel, st, msg, outcomes, feats in ex.map(run_one, skipped, chunksize=8):
            results[rel] = {"status": st, "msg": msg, "outcomes": outcomes, "features": feats}
            top = rel.split("/")[1]
            counts[top][st] += 1
            counts["TOTAL"][st] += 1
            for f in (feats or ["<none>"]):
                by_feat[f][st] += 1
            done += 1
            if done % 1000 == 0 or done == len(skipped):
                t = counts["TOTAL"]
                print(
                    f"[{done}/{len(skipped)}] {time.monotonic()-t0:.1f}s  "
                    f"pass={t['pass']} fail={t['fail']} timeout={t['timeout']} crash={t['crash']}",
                    flush=True,
                )

    out = {
        "total": len(skipped),
        "elapsed_s": time.monotonic() - t0,
        "counts": {k: dict(v) for k, v in counts.items()},
        "by_feature": {k: dict(v) for k, v in by_feat.items()},
        "results": results,
    }
    Path(args.out).write_text(json.dumps(out))
    print(f"Wrote {args.out}", flush=True)


if __name__ == "__main__":
    main()
