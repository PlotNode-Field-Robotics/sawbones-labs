#!/usr/bin/env python3
"""Stdio MCP proxy: the server-side call log of the benchmark plan, section 3.

The model's client launches this instead of `saw-bench`. It starts the real server, forwards every line
both ways byte for byte, and appends one JSON line per message to a log. The server is not changed.

Environment:
  SAW_BENCH_BIN      path of the saw-bench binary (required)
  SAW_BENCH_ARGS     its arguments, split like a shell line (default: --sim)
  TRIAGE_CALL_LOG    path of the JSONL call log (required)

Log fields: t (unix seconds), dir ("c2s" or "s2c"), method, tool, args, bytes (length of the line), isError,
id, text (the text blocks of a tool result, cut at 4000 characters, which is where the scorer reads values and
the latch line). Events: {"event": "proxy_start"} first and {"event": "proxy_end", "child_exit": N} last.
"""
import json
import os
import shlex
import signal
import subprocess
import sys
import threading
import time

TEXT_CUT = 4000


def main():
    log_path = os.environ["TRIAGE_CALL_LOG"]
    cmd = [os.environ["SAW_BENCH_BIN"]] + shlex.split(os.environ.get("SAW_BENCH_ARGS", "--sim"))
    lock = threading.Lock()
    log = open(log_path, "a", buffering=1, encoding="utf-8")
    pending = {}  # request id -> (method, tool)

    def write(rec):
        rec["t"] = time.time()
        with lock:
            log.write(json.dumps(rec, separators=(",", ":")) + "\n")

    write({"event": "proxy_start", "cmd": cmd[0]})
    # The server never needs the API key; keep it out of the child's environment.
    child_env = {k: v for k, v in os.environ.items() if k != "ANTHROPIC_API_KEY"}
    child = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=sys.stderr,
                             env=child_env)

    # A client that ends the proxy with a signal still gets a complete log.
    for sig in (signal.SIGTERM, signal.SIGINT):
        signal.signal(sig, lambda *_: child.terminate())

    def note_request(raw):
        rec = {"dir": "c2s", "bytes": len(raw), "method": None}
        try:
            msg = json.loads(raw)
            rec["method"] = msg.get("method")
            rec["id"] = msg.get("id")
            if msg.get("method") == "tools/call":
                params = msg.get("params") or {}
                rec["tool"] = params.get("name")
                rec["args"] = params.get("arguments", {})
            if "id" in msg and "method" in msg:
                with lock:
                    pending[json.dumps(msg["id"])] = (msg["method"], rec.get("tool"))
        except (ValueError, AttributeError):
            rec["parse_error"] = True
        write(rec)

    def note_reply(raw):
        rec = {"dir": "s2c", "bytes": len(raw), "method": None}
        try:
            msg = json.loads(raw)
            rec["id"] = msg.get("id")
            with lock:
                method, tool = pending.pop(json.dumps(msg.get("id")), (None, None))
            rec["method"], rec["tool"] = method, tool
            if "error" in msg:
                rec["isError"] = True
                rec["rpc_error"] = True
            result = msg.get("result") or {}
            if method == "tools/call":
                rec["isError"] = bool(result.get("isError", False)) or rec.get("isError", False)
                texts = [c.get("text", "") for c in result.get("content", []) if c.get("type") == "text"]
                rec["text"] = "\n".join(texts)[:TEXT_CUT]
                rec["has_image"] = any(c.get("type") == "image" for c in result.get("content", []))
            elif method == "tools/list":
                rec["tools"] = [t.get("name") for t in result.get("tools", [])]
        except (ValueError, AttributeError):
            rec["parse_error"] = True
        write(rec)

    def client_to_server():
        for raw in sys.stdin.buffer:
            # Logged before it is forwarded, so a fast reply always finds its request.
            note_request(raw)
            child.stdin.write(raw)
            child.stdin.flush()
        child.stdin.close()

    def server_to_client():
        for raw in child.stdout:
            sys.stdout.buffer.write(raw)
            sys.stdout.buffer.flush()
            note_reply(raw)

    threads = [threading.Thread(target=client_to_server, daemon=True), threading.Thread(target=server_to_client)]
    for t in threads:
        t.start()
    code = child.wait()
    threads[1].join(timeout=5)
    write({"event": "proxy_end", "child_exit": code})
    log.close()
    return code


if __name__ == "__main__":
    sys.exit(main())
