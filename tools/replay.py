#!/usr/bin/env python3
"""Time page loads on saved copies of real pages.

    tools/replay.py record PAGES --bin CELLSURF NAME=URL ...
    tools/replay.py time   PAGES --bin CELLSURF [--bin OTHER] [--runs N] [NAME ...]

`record` loads each URL with cellsurf through a proxy on this machine that
keeps every answer in PAGES/NAME.zip, several times over, fetching only what
it does not have yet. `time` loads those copies again, with
nothing fetched from outside, and reports each load's wall and CPU seconds
and peak memory (MiB). Builds take turns, so a change in the machine's load hits them all.

Needs `openssl`. Saved pages hold other people's content and the cookies the
sites set: keep PAGES out of the repository.
"""

import argparse
import base64
import http.client
import http.server
import json
import os
import re
import socketserver
import ssl
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import zipfile

# headers that describe one connection, not the answer
HOP = {"connection", "keep-alive", "proxy-connection", "transfer-encoding",
       "content-length", "upgrade", "te", "trailer", "alt-svc"}


class Authority:
    """A certificate authority that lives as long as this run."""

    def __init__(self, directory):
        self.dir = directory
        self.lock = threading.Lock()
        self.contexts = {}
        self.ca = os.path.join(directory, "ca.pem")
        self.ssl("req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256",
                 "-nodes", "-keyout", "ca.key", "-out", "ca.pem", "-days", "2",
                 "-subj", "/CN=replay",
                 "-addext", "basicConstraints=critical,CA:TRUE",
                 "-addext", "keyUsage=critical,keyCertSign,cRLSign")
        self.ssl("ecparam", "-genkey", "-name", "prime256v1", "-noout", "-out", "leaf.key")

    def ssl(self, *args):
        subprocess.run(["openssl", *args], cwd=self.dir, check=True, capture_output=True)

    def context(self, host):
        with self.lock:
            if host not in self.contexts:
                n = str(len(self.contexts))
                address = host.replace(".", "").isdigit() or ":" in host
                with open(os.path.join(self.dir, n + ".ext"), "w") as f:
                    f.write("subjectAltName=%s:%s\nextendedKeyUsage=serverAuth\n"
                            % ("IP" if address else "DNS", host))
                self.ssl("req", "-new", "-key", "leaf.key", "-subj", "/CN=leaf", "-out", n + ".csr")
                self.ssl("x509", "-req", "-in", n + ".csr", "-CA", "ca.pem", "-CAkey", "ca.key",
                         "-set_serial", str(int(n) + 2), "-days", "2", "-extfile", n + ".ext",
                         "-out", n + ".pem")
                ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
                ctx.load_cert_chain(os.path.join(self.dir, n + ".pem"),
                                    os.path.join(self.dir, "leaf.key"))
                ctx.set_alpn_protocols(["http/1.1"])
                self.contexts[host] = ctx
            return self.contexts[host]


class Page:
    """The saved answers of one page."""

    def __init__(self, url):
        self.url = url
        self.answers = {}  # "GET https://..." -> [(status, headers, body)]
        self.lock = threading.Lock()
        self.reset()

    def reset(self):
        self.served = {}
        self.exact = self.near = 0
        self.missed = []

    def keep(self, key, answer):
        with self.lock:
            self.answers.setdefault(key, []).append(answer)

    def find(self, key, near=True):
        """The answer saved for `key`: in the order they came, the last one
        again once they run out. A script's cache-busting number changes the
        query from load to load, so failing that the closest query does (if
        `near`)."""
        with self.lock:
            if key in self.answers:
                self.exact += 1
            else:
                base, _, query = key.partition("?")
                want = set(query.split("&"))
                others = sorted(k for k in self.answers if near and k.partition("?")[0] == base)
                if not others:
                    self.missed.append(key)
                    return None
                key = max(others, key=lambda k: len(want & set(k.partition("?")[2].split("&"))))
                self.near += 1
            n = self.served.get(key, 0)
            self.served[key] = n + 1
            saved = self.answers[key]
            return saved[min(n, len(saved) - 1)]

    def save(self, path):
        index = {"url": self.url, "answers": []}
        with self.lock:  # late answers may still be coming in
            saved = [(key, list(answers)) for key, answers in self.answers.items()]
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
            n = 0
            for key, answers in saved:
                for status, headers, body in answers:
                    z.writestr(str(n), body)
                    index["answers"].append([key, status, headers, n])
                    n += 1
            z.writestr("index.json", json.dumps(index))

    @staticmethod
    def load(path):
        with zipfile.ZipFile(path) as z:
            index = json.loads(z.read("index.json"))
            page = Page(index["url"])
            for key, status, headers, n in index["answers"]:
                page.keep(key, (status, headers, z.read(str(n))))
        return page


def upstream(url, method, headers, body, outside):
    """Ask the real server, through the proxy this machine already uses."""
    u = urllib.parse.urlsplit(url)
    tls = u.scheme == "https"
    make = http.client.HTTPSConnection if tls else http.client.HTTPConnection
    extra = {"context": ssl.create_default_context()} if tls else {}
    path = (u.path or "/") + ("?" + u.query if u.query else "")
    if outside:
        p = urllib.parse.urlsplit(outside)
        conn = make(p.hostname, p.port, timeout=20, **extra)
        auth = {}
        if p.username:
            pair = "%s:%s" % (urllib.parse.unquote(p.username), urllib.parse.unquote(p.password or ""))
            auth["Proxy-Authorization"] = "Basic " + base64.b64encode(pair.encode()).decode()
        conn.set_tunnel(u.hostname, u.port or (443 if tls else 80), auth)
    else:
        conn = make(u.hostname, u.port, timeout=20, **extra)
    try:
        conn.putrequest(method, path, skip_host=True, skip_accept_encoding=True)
        for k, v in headers:
            conn.putheader(k, v)
        conn.endheaders(body or None)
        r = conn.getresponse()
        return r.status, [(k, v) for k, v in r.getheaders() if k.lower() not in HOP], r.read()
    finally:
        conn.close()


def part(wanted, saved):
    """The part of a whole answer that a `Range` header asks for. Players ask
    for other parts each time, so whole files are what gets saved."""
    status, headers, data = saved
    m = re.fullmatch(r"bytes=(\d*)-(\d*)", wanted or "")
    if status != 200 or not m or m.group(0) == "bytes=-":
        return saved
    size = len(data)
    if m.group(1):
        first, last = int(m.group(1)), min(int(m.group(2) or size - 1), size - 1)
    else:
        first, last = max(size - int(m.group(2)), 0), size - 1
    if first > last:
        return 416, [("Content-Range", "bytes */%d" % size)], b""
    headers = headers + [("Content-Range", "bytes %d-%d/%d" % (first, last, size))]
    return 206, headers, data[first:last + 1]


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    origin = None  # set inside a tunnel

    def log_message(self, *args):
        pass

    def do_CONNECT(self):
        host, _, port = self.path.rpartition(":")
        host = host.strip("[]")
        self.wfile.write(b"HTTP/1.1 200 Connection established\r\n\r\n")
        self.wfile.flush()
        try:
            self.connection = self.server.authority.context(host).wrap_socket(
                self.connection, server_side=True)
        except (OSError, ssl.SSLError):
            self.close_connection = True
            return
        self.rfile = self.connection.makefile("rb")
        self.wfile = self.connection.makefile("wb")
        name = "[%s]" % host if ":" in host else host
        self.origin = "https://" + name + ("" if port == "443" else ":" + port)
        self.close_connection = False

    def answer(self):
        url = self.origin + self.path if self.origin else self.path
        length = int(self.headers.get("Content-Length") or 0)
        body = self.rfile.read(length) if length else b""
        page, key = self.server.page, self.command + " " + url
        saved = page.find(key, near=not self.server.record)
        if saved is None and self.server.record:
            headers = [(k, v) for k, v in self.headers.items()
                       if k.lower() not in HOP | {"range", "if-range"} and not k.lower().startswith("proxy-")]
            if length:
                headers.append(("Content-Length", str(length)))
            try:
                saved = upstream(url, self.command, headers, body, self.server.outside)
            except (OSError, http.client.HTTPException) as e:
                print("  not fetched: %s (%s)" % (url[:100], e), file=sys.stderr)
                saved = (504, [], b"")
            page.keep(key, saved)
        saved = saved or (404, [("Content-Type", "text/plain")], b"")
        status, headers, data = part(self.headers.get("Range"), saved)
        self.send_response_only(status)
        for k, v in headers:
            self.send_header(k, v)
        if status >= 200 and status not in (204, 304):
            self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(data)
        self.wfile.flush()

    do_GET = do_POST = do_HEAD = do_PUT = do_OPTIONS = do_DELETE = do_PATCH = answer


class Proxy(socketserver.ThreadingTCPServer):
    daemon_threads = True

    def __init__(self, authority, record):
        super().__init__(("127.0.0.1", 0), Handler)
        self.authority, self.record, self.page = authority, record, None
        self.outside = os.environ.get("HTTPS_PROXY") or os.environ.get("https_proxy")
        threading.Thread(target=self.serve_forever, daemon=True).start()

    def handle_error(self, request, client_address):
        pass  # the browser closes connections when it pleases


def load(proxy, binary, page, wait):
    """Load `page` once: wall and CPU seconds, the peak memory in MiB of its
    largest process, the page's text and the console."""
    address = "http://127.0.0.1:%d" % proxy.server_address[1]
    env = {k: v for k, v in os.environ.items() if not k.lower().endswith("_proxy")}
    env.update(HTTPS_PROXY=address, HTTP_PROXY=address, SSL_CERT_FILE=proxy.authority.ca)
    command = [binary, "--engine", "native", "--temp-profile", "-v",
               "--wait", str(wait), "--print", "text", page.url]
    with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
        start = time.monotonic()
        child = subprocess.Popen(command, env=env, stdin=subprocess.DEVNULL, stdout=out, stderr=err)
        timer = threading.Timer(120, child.kill)
        timer.start()
        _, status, used = os.wait4(child.pid, 0)
        wall = time.monotonic() - start
        timer.cancel()
        child.returncode = os.waitstatus_to_exitcode(status)
        out.seek(0)
        err.seek(0)
        text = out.read()
        console = err.read().decode("utf-8", "replace")
    if child.returncode:
        print("  %s exited with %d: %s" % (binary, child.returncode, console[-300:]), file=sys.stderr)
    peak = used.ru_maxrss / (1 << 20 if sys.platform == "darwin" else 1 << 10)
    return wall, used.ru_utime + used.ru_stime, peak, text, console


def main():
    args = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    args.add_argument("what", choices=["record", "time"])
    args.add_argument("pages", help="directory of saved pages, outside the repository")
    args.add_argument("names", nargs="*", help="record: NAME=URL; time: NAME (default all)")
    args.add_argument("--bin", action="append", required=True, help="a cellsurf to run (repeatable)")
    args.add_argument("--runs", type=int, default=5)
    args.add_argument("--wait", type=int, default=1500, help="cellsurf's --wait, in ms")
    args.add_argument("--log", help="time: keep each load's page text and console in this directory")
    a = args.parse_intermixed_args()

    with tempfile.TemporaryDirectory() as tmp:
        authority = Authority(tmp)
        proxy = Proxy(authority, a.what == "record")
        os.makedirs(a.pages, exist_ok=True)
        if a.what == "record":
            for name, url in (n.split("=", 1) for n in a.names):
                proxy.page = Page(url)
                # again and again: with the answers at hand the page gets further
                # than over the network, and asks for more
                for _ in range(4):
                    proxy.page.reset()
                    wall, _, _, text, _ = load(proxy, a.bin[0], proxy.page, a.wait)
                    print("%s: %.1f s, %d lines of text, %d answers"
                          % (name, wall, text.count(b"\n"), len(proxy.page.answers)))
                proxy.page.save(os.path.join(a.pages, name + ".zip"))
            return
        names = a.names or sorted(f[:-4] for f in os.listdir(a.pages) if f.endswith(".zip"))
        for name in names:
            page = Page.load(os.path.join(a.pages, name + ".zip"))
            proxy.page = page
            results = [[] for _ in a.bin]
            for run in range(a.runs):
                for i, binary in enumerate(a.bin):
                    page.reset()
                    wall, cpu, peak, text, console = load(proxy, binary, page, a.wait)
                    lines = text.count(b"\n")
                    stopped = console.count(" stopped")
                    results[i].append((wall, cpu, peak))
                    print("%s run %d [%d] wall %.2f cpu %.2f mem %.0f lines %d stopped %d saved %d near %d missing %d"
                          % (name, run + 1, i, wall, cpu, peak, lines, stopped,
                             page.exact, page.near, len(page.missed)), flush=True)
                    if a.log:
                        os.makedirs(a.log, exist_ok=True)
                        base = os.path.join(a.log, "%s.%d.%d" % (name, i, run + 1))
                        with open(base + ".log", "w") as f:
                            f.write(console + "".join("missing %s\n" % m for m in page.missed))
                        with open(base + ".txt", "wb") as f:
                            f.write(text)
            for i, binary in enumerate(a.bin):
                for what, col in (("wall", 0), ("cpu", 1), ("mem", 2)):
                    v = [r[col] for r in results[i]]
                    print("%s [%d] %-4s median %.2f (%.2f to %.2f)  %s"
                          % (name, i, what, statistics.median(v), min(v), max(v), binary))


if __name__ == "__main__":
    main()
