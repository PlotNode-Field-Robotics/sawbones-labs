#!/usr/bin/env python3
"""CI-only bridge: Streamable HTTP in front of a stdio MCP server (#399).

Usage: ci/mcp_conformance_bridge.py --port PORT -- SERVER_COMMAND [ARGS...]
       ci/mcp_conformance_bridge.py --self-test

The official conformance suite tests a server over HTTP only. `saw-bench`
speaks stdio only. This bridge spawns the server once, then turns each POST to
/mcp into one line on the server's stdin and sends the one line it answers
back. A message with no `id` is a notification: the server sends nothing, so
the reply is 202 with no body. It holds no MCP logic and checks only what the
transport needs: path, method, size, valid JSON object. It mints no session id
and does not look at the MCP-Protocol-Version or Mcp-Method headers.

Not a product component. Listens on 127.0.0.1 only.
"""
import argparse
import http.client
import json
import queue
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

MAX_BODY = 65536  # the server's own message cap
READ_TIMEOUT = 10.0  # seconds to wait for the server's reply line
PATH = "/mcp"
EOF_MARK = object()


class Child:
    """One stdio server process, used by one request at a time."""

    def __init__(self, argv):
        self.proc = subprocess.Popen(
            argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1
        )
        self.lines = queue.Queue()
        self.lock = threading.Lock()
        threading.Thread(target=self._pump, daemon=True).start()

    def _pump(self):
        for line in self.proc.stdout:
            self.lines.put(line)
        self.lines.put(EOF_MARK)

    def alive(self):
        return self.proc.poll() is None

    def exchange(self, line, expect_reply, timeout):
        """Returns (status, text). Status is 200, 202, 502 or 504."""
        with self.lock:
            if not self.alive():
                return 502, "server process is gone"
            try:
                self.proc.stdin.write(line + "\n")
                self.proc.stdin.flush()
            except (BrokenPipeError, OSError):
                return 502, "server process is gone"
            if not expect_reply:
                return 202, ""
            try:
                got = self.lines.get(timeout=timeout)
            except queue.Empty:
                # A late reply would answer the wrong request next time.
                self.proc.kill()
                return 504, "server did not answer in time"
            if got is EOF_MARK:
                return 502, "server process closed its output"
            return 200, got.rstrip("\n")

    def close(self):
        try:
            self.proc.stdin.close()
        except OSError:
            pass
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()


def make_handler(child, timeout):
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *args):
            pass

        def _send(self, status, body="", ctype="application/json", extra=None):
            data = body.encode()
            self.send_response(status)
            if status != 202 and data:
                self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(data)))
            for k, v in (extra or {}).items():
                self.send_header(k, v)
            self.end_headers()
            self.wfile.write(data)

        def _path_ok(self):
            if self.path.split("?", 1)[0] != PATH:
                self.close_connection = True  # a POST body may be unread
                self._send(404, '{"error":"not found"}')
                return False
            return True

        def do_GET(self):
            if self._path_ok():
                self._send(405, '{"error":"no server-to-client stream"}', extra={"Allow": "POST"})

        def do_DELETE(self):
            if self._path_ok():
                self._send(405, '{"error":"no sessions"}', extra={"Allow": "POST"})

        def do_POST(self):
            if not self._path_ok():
                return
            try:
                n = int(self.headers.get("Content-Length", ""))
            except ValueError:
                self._send(411, '{"error":"length required"}')
                return
            if n < 0 or n > MAX_BODY:
                self.close_connection = True
                left = n if 0 < n <= 4 * MAX_BODY else 0
                while left > 0:  # drain, so the client sees the 413 and not a reset
                    chunk = self.rfile.read(min(left, 8192))
                    if not chunk:
                        break
                    left -= len(chunk)
                self._send(413, '{"error":"body too large"}')
                return
            raw = self.rfile.read(n)
            try:
                msg = json.loads(raw)
            except ValueError:
                msg = None
            if not isinstance(msg, dict):
                self._send(400, '{"error":"body must be one JSON object"}')
                return
            status, text = child.exchange(json.dumps(msg, separators=(",", ":")), "id" in msg, timeout)
            if status == 200:
                self._send(200, text)
            elif status == 202:
                self._send(202)
            else:
                self._send(status, json.dumps({"error": text}))

    return Handler


def serve(port, argv, timeout=READ_TIMEOUT):
    child = Child(argv)
    httpd = ThreadingHTTPServer(("127.0.0.1", port), make_handler(child, timeout))
    httpd.daemon_threads = True
    return httpd, child


FAKE = (
    "import sys, json\n"
    "for l in sys.stdin:\n"
    "    m = json.loads(l)\n"
    "    if 'id' in m:\n"
    "        print(json.dumps({'jsonrpc': '2.0', 'id': m['id'], 'result': {'echo': m.get('method')}}), flush=True)\n"
)


def self_test():
    httpd, child = serve(0, [sys.executable, "-c", FAKE], timeout=5)
    port = httpd.server_address[1]
    threading.Thread(target=httpd.serve_forever, daemon=True).start()

    def req(method, path, body=None, headers=None):
        c = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
        c.request(method, path, body=body, headers=headers or {})
        r = c.getresponse()
        data = r.read()
        c.close()
        return r.status, r.getheader("Content-Type"), data

    fails = []

    def check(name, ok):
        print(("ok   " if ok else "FAIL ") + name)
        if not ok:
            fails.append(name)

    hdr = {"Content-Type": "application/json", "Mcp-Method": "ping", "MCP-Protocol-Version": "2026-07-28"}
    s, ct, d = req("POST", "/mcp", json.dumps({"jsonrpc": "2.0", "id": 7, "method": "ping"}), hdr)
    check("round trip", s == 200 and ct == "application/json" and json.loads(d)["id"] == 7)
    s, _, d = req("POST", "/mcp", json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}), hdr)
    check("notification gives 202 with no body", s == 202 and d == b"")
    s, _, d = req("POST", "/mcp", json.dumps({"jsonrpc": "2.0", "id": 8, "method": "ping"}), hdr)
    check("round trip after a notification", s == 200 and json.loads(d)["id"] == 8)
    check("GET gives 405", req("GET", "/mcp")[0] == 405)
    check("other path gives 404", req("POST", "/other", "{}")[0] == 404)
    big = json.dumps({"jsonrpc": "2.0", "id": 9, "method": "x", "params": {"p": "a" * MAX_BODY}})
    check("oversize body gives 413", req("POST", "/mcp", big, hdr)[0] == 413)
    check("non-object body gives 400", req("POST", "/mcp", "[1]", hdr)[0] == 400)
    httpd.shutdown()
    child.close()
    if fails:
        print("self-test FAILED: " + ", ".join(fails))
        return 1
    print("self-test passed")
    return 0


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--port", type=int)
    ap.add_argument("--self-test", action="store_true")
    ap.add_argument("cmd", nargs="*", help="after --: the server command")
    a = ap.parse_args(argv)
    if a.self_test:
        return self_test()
    if not a.port or not a.cmd:
        ap.error("need --port and a server command after --")
    httpd, child = serve(a.port, a.cmd)
    print(f"bridge listening on 127.0.0.1:{a.port}", flush=True)
    try:
        httpd.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        child.close()
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
