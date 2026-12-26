#!/usr/bin/env python3
"""Fast, faithful, zero-skip test262 runner for V8 d8.

Uses persistent d8 worker processes with fresh Realm.create() per test
(recycled every 1,000 tests to bound memory), and fresh d8 subprocesses for
module/raw/async/crash/timeout tests.

Matches crates/kelp/src/bin/test262.rs semantics:
- SUITE_DIRS: test/harness, test/built-ins, test/language, test/annexB
- Excludes *_FIXTURE.js
- Modes: module -> [module], raw -> [raw], onlyStrict -> [strict],
         noStrict -> [sloppy], else [sloppy, strict]
- Skips NOTHING (Temporal, Atomics, Intl*, decorators, etc. all run!)
"""
import argparse
import concurrent.futures
import json
import os
import queue
import re
import subprocess
import sys
import tempfile
import threading
import time
from collections import defaultdict
from pathlib import Path

SUITE_DIRS = ["test/harness", "test/built-ins", "test/language", "test/annexB"]


def unquote(s: str) -> str:
    return s.strip().strip("\"'")


def parse_meta(src: str):
    meta = {"includes": [], "flags": [], "features": [], "negative": None}
    start = src.find("/*---")
    if start == -1:
        return meta
    end = src.find("---*/", start)
    if end == -1:
        return meta
    yaml = src[start + 5 : end].replace("\r", "\n")
    lines = yaml.splitlines()
    i = 0
    while i < len(lines):
        line = lines[i]
        i += 1
        if not line.strip() or line[0] in (" ", "\t"):
            continue
        if ":" not in line:
            continue
        key, rest = line.split(":", 1)
        key = key.strip()
        rest = rest.strip()

        def read_list(rest_val):
            nonlocal i
            if rest_val.startswith("["):
                while "]" not in rest_val and i < len(lines):
                    rest_val += " " + lines[i].strip()
                    i += 1
                inner = rest_val.lstrip("[").split("]", 1)[0]
                return [unquote(x) for x in inner.split(",") if unquote(x)]
            if not rest_val:
                out = []
                while i < len(lines):
                    t = lines[i].strip()
                    if t.startswith("- "):
                        out.append(unquote(t[2:]))
                        i += 1
                    elif t.startswith("-"):
                        out.append(unquote(t[1:]))
                        i += 1
                    elif not t:
                        i += 1
                    else:
                        break
                return out
            return [unquote(rest_val)]

        if key == "includes":
            meta["includes"] = read_list(rest)
        elif key == "flags":
            meta["flags"] = read_list(rest)
        elif key == "features":
            meta["features"] = read_list(rest)
        elif key == "negative":
            phase, ty = "", ""
            while i < len(lines) and (not lines[i].strip() or lines[i][0] in (" ", "\t")):
                t = lines[i].strip()
                if ":" in t:
                    k, v = t.split(":", 1)
                    k = k.strip()
                    if k == "phase":
                        phase = unquote(v)
                    elif k == "type":
                        ty = unquote(v)
                i += 1
            meta["negative"] = (phase, ty)
    return meta


def test_modes(meta):
    flags = set(meta["flags"])
    if "module" in flags:
        return ["module"]
    if "raw" in flags:
        return ["raw"]
    if "onlyStrict" in flags:
        return ["strict"]
    if "noStrict" in flags:
        return ["sloppy"]
    return ["sloppy", "strict"]


def collect_tests(root: Path, include_sub=None, exclude_sub=None):
    files = []
    for sd in SUITE_DIRS:
        base = root / sd
        for dp, _, fns in os.walk(base):
            for fn in fns:
                if not fn.endswith(".js") or "_FIXTURE" in fn:
                    continue
                full = Path(dp) / fn
                rel = full.relative_to(root).as_posix()
                if include_sub and not any(s in rel for s in include_sub):
                    continue
                if exclude_sub and any(s in rel for s in exclude_sub):
                    continue
                files.append(rel)
    files.sort()
    return files


D8_WORKER_JS = r"""
var __harness_cache = Object.create(null);
function __get_harness(path) {
  if (!(path in __harness_cache)) {
    __harness_cache[path] = read(path);
  }
  return __harness_cache[path];
}

function __make_262(r, realGlobal) {
  var _workers = [];
  function detach(ab) {
    if (typeof ab === 'object' && ab !== null && typeof ab.transfer === 'function') {
      ab.transfer();
      return null;
    }
    throw new TypeError('detachArrayBuffer: not a transferable ArrayBuffer');
  }
  function makeRealmObj(rr) {
    var gg = Realm.global(rr);
    return {
      global: gg,
      evalScript: function(src) { return Realm.eval(rr, src); },
      gc: function() { if (typeof gc === 'function') gc(); },
      detachArrayBuffer: detach,
      createRealm: function() { return makeRealmObj(Realm.createAllowCrossRealmAccess()); },
      agent: {
        start: function() { throw new Error('agent.start unsupported in realm worker'); },
        broadcast: function() { throw new Error('agent.broadcast unsupported in realm worker'); },
        getReport: function() { return null; },
        sleep: function() {},
        monotonicNow: function() { return performance.now(); }
      }
    };
  }
  return makeRealmObj(r);
}

while (true) {
  var line = readline();
  if (!line) break;
  var req;
  try {
    req = JSON.parse(line);
  } catch (e) {
    break;
  }
  var r = Realm.createAllowCrossRealmAccess();
  var g = Realm.global(r);
  var out = [];
  var ok = true;
  var errName = '';
  var errMsg = '';
  try {
    g.print = function() {
      var parts = [];
      for (var i = 0; i < arguments.length; i++) parts.push(String(arguments[i]));
      out.push(parts.join(' '));
    };
    g.$262 = __make_262(r, g);
    g.gc = (typeof gc === 'function') ? gc : function() {};
    var hpaths = req.harness;
    for (var i = 0; i < hpaths.length; i++) {
      Realm.eval(r, __get_harness(hpaths[i]));
    }
  } catch (e) {
    ok = false;
    errName = 'HarnessError';
    errMsg = String(e);
    print('__RES__' + JSON.stringify({ id: req.id, ok: false, harness: true, errName: errName, errMsg: errMsg, out: out }));
    continue;
  }
  try {
    var src = req.strict ? ('"use strict";\n' + read(req.path)) : read(req.path);
    Realm.eval(r, src);
  } catch (e) {
    ok = false;
    try {
      if (e && typeof e === 'object') {
        errName = (e.constructor && e.constructor.name) ? String(e.constructor.name) : (e.name ? String(e.name) : '');
        errMsg = String(e);
      } else {
        errMsg = String(e);
      }
    } catch (_) {
      errMsg = '<unprintable>';
    }
  }
  print('__RES__' + JSON.stringify({ id: req.id, ok: ok, errName: errName, errMsg: errMsg.slice(0, 200), out: out }));
}
"""

D8_SUBPROC_SHIM = r"""
var $262 = (function(global) {
  function detach(ab) {
    if (typeof ab === 'object' && ab !== null && typeof ab.transfer === 'function') {
      ab.transfer();
      return null;
    }
    throw new TypeError('detachArrayBuffer: not a transferable ArrayBuffer');
  }
  function makeRealmObj(rr) {
    return {
      global: Realm.global(rr),
      evalScript: function(src) { return Realm.eval(rr, src); },
      gc: function() { if (typeof gc === 'function') gc(); },
      detachArrayBuffer: detach,
      createRealm: function() { return makeRealmObj(Realm.createAllowCrossRealmAccess()); },
      agent: {
        start: function(script) {
          if (!this._workers) this._workers = [];
          this._workers.push(new Worker(script, { type: 'string' }));
        },
        broadcast: function(sab, id) {
          for (var i = 0; i < (this._workers || []).length; i++) {
            this._workers[i].postMessage({ sab: sab, id: id });
          }
        },
        getReport: function() { return null; },
        sleep: function(ms) {
          var end = performance.now() + ms;
          while (performance.now() < end) {}
        },
        monotonicNow: function() { return performance.now(); }
      }
    };
  }
  return makeRealmObj(Realm.current());
})(this);
"""


def error_name_from_text(text: str) -> str:
    m = re.search(r"(?:^|\n)(?:[^:\n]+:\d+: )?(?:Uncaught )?([A-Za-z_$][A-Za-z0-9_$]*Error)\b", text)
    if m:
        return m.group(1)
    m = re.search(r"\b([A-Za-z_$][A-Za-z0-9_$]*Error):", text)
    return m.group(1) if m else ""


def judge(ok: bool, err_name: str, err_msg: str, neg, is_async: bool, out_lines):
    if not ok:
        if neg:
            phase, ty = neg
            if err_name == ty:
                return "pass", ""
            return "fail", f"expected {phase}:{ty}, got {err_name or err_msg[:80]}"
        return "fail", err_msg[:180]
    if neg:
        phase, ty = neg
        return "fail", f"expected {phase}:{ty} to be thrown"
    if is_async:
        if any(l == "Test262:AsyncTestComplete" for l in out_lines):
            return "pass", ""
        for l in out_lines:
            if l.startswith("Test262:AsyncTestFailure:"):
                return "fail", l[:180]
        return "fail", "async test did not call $DONE"
    return "pass", ""


class D8Worker:
    def __init__(self, d8_bin: str, worker_js: str, timeout: float):
        self.d8_bin = d8_bin
        self.worker_js = worker_js
        self.timeout = timeout
        self.proc = None
        self.count = 0
        self.next_id = 0
        self.reader_q = None

    def _spawn(self):
        self.kill()
        self.proc = subprocess.Popen(
            [self.d8_bin, "--expose-gc", "--no-arguments", self.worker_js],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            bufsize=1,
            errors="replace",
        )
        self.count = 0
        q = queue.Queue()
        self.reader_q = q
        proc = self.proc

        def _read():
            try:
                for line in proc.stdout:
                    if line.startswith("__RES__"):
                        q.put(line[7:])
            except Exception:
                pass
            q.put(None)

        t = threading.Thread(target=_read, daemon=True)
        t.start()

    def kill(self):
        if self.proc is not None:
            try:
                self.proc.kill()
            except OSError:
                pass
            try:
                self.proc.wait(timeout=2)
            except Exception:
                pass
            self.proc = None

    def run(self, path: str, harness_paths: list[str], strict: bool):
        if self.proc is None or self.proc.poll() is not None or self.count >= 800:
            self._spawn()
        self.next_id += 1
        req_id = self.next_id
        self.count += 1
        payload = json.dumps({"id": req_id, "path": path, "harness": harness_paths, "strict": strict}) + "\n"
        try:
            self.proc.stdin.write(payload)
            self.proc.stdin.flush()
        except Exception:
            self.kill()
            return "crash", "stdin closed", False, "", []
        try:
            raw = self.reader_q.get(timeout=self.timeout)
        except queue.Empty:
            self.kill()
            return "timeout", f">{self.timeout}s", False, "", []
        if raw is None:
            rc = self.proc.wait() if self.proc else -1
            self.kill()
            return "crash", f"exit {rc}", False, "", []
        try:
            res = json.loads(raw)
        except Exception:
            self.kill()
            return "crash", "bad worker json", False, "", []
        return "done", "", res["ok"], res.get("errName", ""), res.get("errMsg", ""), res.get("out", [])


def run_subproc(d8_bin: str, shim_js: str, root: Path, rel: str, src: str, meta: dict, mode: str, timeout: float):
    flags = set(meta["flags"])
    is_async = "async" in flags
    neg = meta["negative"]
    full = root / rel
    hdir = root / "harness"
    includes = ["assert.js", "sta.js"]
    if is_async:
        includes.append("doneprintHandle.js")
    includes.extend(meta["includes"])

    tmp_files = []
    try:
        if mode == "raw":
            cmd = [d8_bin, "--expose-gc", "--no-arguments", str(full)]
        elif mode == "module":
            cmd = [d8_bin, "--expose-gc", shim_js]
            for inc in includes:
                cmd.append(str(hdir / inc))
            cmd.extend(["--module", str(full)])
        else:
            cmd = [d8_bin, "--expose-gc", "--no-arguments", shim_js]
            for inc in includes:
                cmd.append(str(hdir / inc))
            if mode == "strict":
                tf = tempfile.NamedTemporaryFile("w", suffix=".js", encoding="utf-8", delete=False)
                tf.write('"use strict";\n' + src)
                tf.close()
                tmp_files.append(tf.name)
                cmd.append(tf.name)
            else:
                cmd.append(str(full))
        p = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout, errors="replace")
        if p.returncode < 0:
            return "crash", f"signal {-p.returncode}"
        if p.returncode != 0:
            en = error_name_from_text(p.stdout) or error_name_from_text(p.stderr)
            first = ((p.stderr or "") + "\n" + (p.stdout or "")).strip().splitlines()
            msg = first[0][:180] if first else f"exit {p.returncode}"
            return judge(False, en, msg, neg, is_async, p.stdout.splitlines())
        return judge(True, "", "", neg, is_async, p.stdout.splitlines())
    except subprocess.TimeoutExpired:
        return "timeout", f">{timeout}s"
    finally:
        for tf in tmp_files:
            try:
                os.unlink(tf)
            except OSError:
                pass


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--d8", required=True)
    ap.add_argument("--root", required=True)
    ap.add_argument("--jobs", type=int, default=4)
    ap.add_argument("--timeout", type=float, default=5.0)
    ap.add_argument("--include", action="append", default=[])
    ap.add_argument("--exclude", action="append", default=[])
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    root = Path(args.root).resolve()
    hdir = root / "harness"
    files = collect_tests(root, args.include or None, args.exclude or None)
    print(f"Collected {len(files)} test files", flush=True)

    with tempfile.NamedTemporaryFile("w", suffix=".js", encoding="utf-8", delete=False) as tf_w:
        tf_w.write(D8_WORKER_JS)
        worker_js = tf_w.name
    with tempfile.NamedTemporaryFile("w", suffix=".js", encoding="utf-8", delete=False) as tf_s:
        tf_s.write(D8_SUBPROC_SHIM)
        shim_js = tf_s.name

    work_q = queue.Queue()
    for rel in files:
        work_q.put(rel)

    results = {}
    counts = defaultdict(lambda: defaultdict(int))
    lock = threading.Lock()
    t0 = time.monotonic()
    done = [0]

    def worker_thread():
        w = D8Worker(args.d8, worker_js, args.timeout)
        try:
            while True:
                try:
                    rel = work_q.get_nowait()
                except queue.Empty:
                    break
                full = root / rel
                src = full.read_text("utf-8", errors="replace")
                meta = parse_meta(src)
                flags = set(meta["flags"])
                is_async = "async" in flags
                neg = meta["negative"]
                ms = test_modes(meta)
                # Use subprocess for module, raw, async, Atomics/agent, or $262.gc/detach-heavy?
                # No: Realm worker handles $262.gc, detach, createRealm. Subprocess handles module/raw/async/agent/Atomics.
                needs_subproc = (
                    is_async
                    or "module" in flags
                    or "raw" in flags
                    or "Atomics" in meta["features"]
                    or "built-ins/Atomics/" in rel
                    or "import(" in src
                    or "$262.agent" in src
                    or "IsHTMLDDA" in meta["features"]
                    or "cross-realm" in meta["features"]
                    or "CanBlockIsFalse" in flags
                    or "CanBlockIsTrue" in flags
                )
                outcomes = {}
                worst = "pass"
                wmsg = ""
                for m in ms:
                    if needs_subproc or m in ("module", "raw"):
                        st, em = run_subproc(args.d8, shim_js, root, rel, src, meta, m, args.timeout)
                    else:
                        incs = ["assert.js", "sta.js"] + meta["includes"]
                        hpaths = [str(hdir / inc) for inc in incs]
                        res = w.run(str(full), hpaths, m == "strict")
                        if res[0] != "done":
                            st, em = res[0], res[1]
                        else:
                            _, _, ok, en, emsg, out_lines = res
                            # Double-check negative phase parse failures in subprocess if uncertain?
                            # Realm.eval throws SyntaxError on parse error, matching classic scripts!
                            st, em = judge(ok, en, emsg, neg, False, out_lines)
                            # Re-verify unexpected failures in fresh subprocess ONLY for worker quirks
                            # (e.g. `with`, `this === globalThis`, `print`, `arguments`, `Realm`, etc.)
                            if st == "fail" and ("global" in src or "print(" in src or "eval(" in src or "delete " in src):
                                st2, em2 = run_subproc(args.d8, shim_js, root, rel, src, meta, m, args.timeout)
                                st, em = st2, em2
                    outcomes[m] = [st, em]
                    if st != "pass" and worst == "pass":
                        worst = st
                        wmsg = em
                with lock:
                    results[rel] = {"status": worst, "msg": wmsg, "outcomes": outcomes, "features": meta["features"]}
                    top = rel.split("/")[1]
                    counts[top][worst] += 1
                    counts["TOTAL"][worst] += 1
                    done[0] += 1
                    if done[0] % 5000 == 0 or done[0] == len(files):
                        el = time.monotonic() - t0
                        t = counts["TOTAL"]
                        print(
                            f"[{done[0]}/{len(files)}] {el:.1f}s  "
                            f"pass={t['pass']} fail={t['fail']} timeout={t['timeout']} crash={t['crash']}",
                            flush=True,
                        )
        finally:
            w.kill()

    try:
        threads = [threading.Thread(target=worker_thread) for _ in range(args.jobs)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
    finally:
        for p in (worker_js, shim_js):
            try:
                os.unlink(p)
            except OSError:
                pass

    out_data = {
        "total_files": len(files),
        "elapsed_s": time.monotonic() - t0,
        "counts": {k: dict(v) for k, v in counts.items()},
        "results": results,
    }
    with open(args.out, "w") as f:
        json.dump(out_data, f)
    print(f"Wrote {args.out}", flush=True)


if __name__ == "__main__":
    main()
