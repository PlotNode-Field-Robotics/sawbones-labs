#!/usr/bin/env python3
"""End-to-end smoke for `saw-bench --sim` (bench MVP).

Usage: ci/smoke_saw_bench.py PATH_TO_SAW_BENCH

Starts the simulated bench, speaks MCP to it over stdio (initialize, tools/list,
then one call to every tool that needs no arguments), and checks the replies:
one JSON message per line, nothing else on stdout, the expected server name and
tool list, no tool error, and a clean exit when stdin closes. The tools stay
read-only: this script sends no write or switching call, because none exists.
Prints a markdown table of the calls. Exits 1 on the first broken expectation.
"""
import json
import subprocess
import sys

TOOLS = [
    "bench_status",
    "inventory",
    "usb_inventory",
    "read",
    "crosscheck",
    "energy",
    "joints",
    "session_query",
]
# Called with no arguments. `session_query` needs a handle, `read` and
# `crosscheck` are covered by cargo's own end-to-end test with arguments.
NO_ARGUMENT_CALLS = ["bench_status", "inventory", "usb_inventory"]


class Broken(Exception):
    """A reply did not match what the smoke expects."""


def main(argv):
    if len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    child = subprocess.Popen(
        [argv[1], "--sim"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=sys.stderr,
        text=True,
    )
    rows = []
    next_id = 1

    def request(method, params):
        nonlocal next_id
        mid = next_id
        next_id += 1
        child.stdin.write(json.dumps({"jsonrpc": "2.0", "id": mid, "method": method, "params": params}) + "\n")
        child.stdin.flush()
        line = child.stdout.readline()
        if not line:
            raise Broken(f"{method}: the server closed stdout")
        if not line.endswith("\n") or line.count("\n") != 1:
            raise Broken(f"{method}: not one message per line")
        reply = json.loads(line)
        if reply.get("jsonrpc") != "2.0" or reply.get("id") != mid or "method" in reply:
            raise Broken(f"{method}: unexpected envelope")
        if "error" in reply:
            raise Broken(f"{method}: JSON-RPC error")
        return reply["result"]

    try:
        init = request(
            "initialize",
            {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "ci-smoke", "version": "0"}},
        )
        if init["serverInfo"]["name"] != "saw-bench":
            raise Broken("initialize: wrong server name")
        rows.append(("initialize", "ok"))
        child.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
        child.stdin.flush()
        names = [t["name"] for t in request("tools/list", {})["tools"]]
        if names != TOOLS:
            raise Broken(f"tools/list: got {names}")
        rows.append(("tools/list", f"{len(names)} tools"))
        for tool in NO_ARGUMENT_CALLS:
            result = request("tools/call", {"name": tool, "arguments": {}})
            content = result.get("content", [])
            if result.get("isError") is not False or len(content) != 1 or not content[0].get("text"):
                raise Broken(f"{tool}: a tool error or an empty reply")
            rows.append((tool, "ok"))
        child.stdin.close()
        if child.wait(timeout=30) != 0:
            raise Broken("exit: not clean after stdin closed")
        rows.append(("exit on end of input", "ok"))
    except (Broken, KeyError, ValueError, subprocess.TimeoutExpired) as e:
        child.kill()
        child.wait()
        print(f"smoke_saw_bench: FAILED: {type(e).__name__}: {e}", file=sys.stderr)
        return 1
    print("| Step | Result |")
    print("| --- | --- |")
    for step, result in rows:
        print(f"| `{step}` | {result} |")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
