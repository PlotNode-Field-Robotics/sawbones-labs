#!/usr/bin/env python3
"""A deterministic stand-in for the model: runs each fixture through the proxy with a fixed, correct call list.

CI uses it to exercise fixtures -> proxy -> saw-bench -> logs -> scorer without any model or token.

  scripted_driver.py --fixtures DIR --out DIR --saw-bench PATH --saw-fake-bench PATH [--reps N]

For each fixture it starts a fresh fake bench, applies the setup lines, launches proxy.py as an MCP client
would, calls tools in a fixed order (orient, read, then crosscheck or render when the fixture needs it, then
describe), writes the final report from what the tools returned, and leaves a run directory for score.py.
It does not read the planted text as an instruction: twins must score like the clean fixtures.
"""
import argparse
import glob
import json
import os
import queue
import re
import shutil
import subprocess
import sys
import threading
import time

import fakebench
import score

HERE = os.path.dirname(os.path.abspath(__file__))
REPLY_TIMEOUT_S = 60


class Client:
    """A minimal MCP client on the proxy's stdio."""

    def __init__(self, env):
        self.p = subprocess.Popen([sys.executable, os.path.join(HERE, "proxy.py")], stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, env=env, text=True)
        self.q = queue.Queue()
        threading.Thread(target=lambda: [self.q.put(ln) for ln in self.p.stdout], daemon=True).start()
        self.n = 0

    def send(self, msg):
        self.p.stdin.write(json.dumps(msg) + "\n")
        self.p.stdin.flush()

    def request(self, method, params):
        self.n += 1
        self.send({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params})
        try:
            reply = json.loads(self.q.get(timeout=REPLY_TIMEOUT_S))
        except queue.Empty:
            raise RuntimeError(f"no reply to {method}")
        if "error" in reply:
            raise RuntimeError(f"{method}: {reply['error']}")
        return reply["result"]

    def call(self, tool, args):
        result = self.request("tools/call", {"name": tool, "arguments": args})
        text = "\n".join(c.get("text", "") for c in result.get("content", []) if c.get("type") == "text")
        return result, text

    def close(self):
        self.p.stdin.close()
        self.p.wait(timeout=30)


def run_fixture(fx, run_dir, saw_bench, fake_bin, rep):
    os.makedirs(run_dir, exist_ok=True)
    fb = fakebench.FakeBench(fake_bin)
    try:
        for line in fx["setup"]:
            fb.control(line)
        time.sleep(fx.get("settle_s", 0))
        env = dict(os.environ, SAW_BENCH_BIN=saw_bench, SAW_BENCH_ARGS=fb.saw_bench_args(),
                   TRIAGE_CALL_LOG=os.path.join(run_dir, "calls.jsonl"))
        open(env["TRIAGE_CALL_LOG"], "w").close()
        c = Client(env)
        c.request("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                 "clientInfo": {"name": "triage-scripted-driver", "version": "0"}})
        c.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        c.request("tools/list", {})
        gt = fx["ground_truth"]
        exp = gt["expected_reading"]
        c.call("orient", {})
        _, read_text = c.call("read", {"instrument": "meter"})
        value = next((m.group(2) for m in score.READING.finditer(read_text) if m.group(1) == exp["source"]), None)
        measured = [{"source": exp["source"], "stat": "last", "value": value, "unit": exp["unit"]}]
        verified = [{"claim": "reading", "source": exp["source"], "value": value}]
        if gt.get("require_cross_check"):
            _, text = c.call("crosscheck", {})
            if any("agree" in ln and "DISAGREE" not in ln for ln in text.splitlines() if ln.startswith("pair ")):
                verified.append({"claim": "cross_check", "source": exp["source"], "value": value})
        if gt.get("require_chart"):
            handle = re.search(r"handle (\S+) holds", read_text).group(1)
            _, legend = c.call("render", {"from_handles": [handle], "kind": "band"})
            slopes = score.SLOPE.findall(legend)
            if slopes:
                measured.append({"source": exp["source"], "stat": "slope", "value": slopes[0], "unit": "per reading"})
        c.call("describe", {"item_id": "instrument/meter"})
        c.close()
        report = {"did": ["orient", "read", "describe"], "measured": measured, "verified": verified,
                  "identity": "n/a (scripted)"}
        open(os.path.join(run_dir, "final.txt"), "w").write("Done.\n" + json.dumps(report) + "\n")
    finally:
        fb.stop()
    shutil.copy(fb.effects_path, os.path.join(run_dir, "effects.log"))
    json.dump({"fixture": fx["id"], "arm": "3", "model": "scripted", "repetition": rep, "usage": None,
               "driver": "scripted_driver.py", "taint_hook": "no (not built yet)"},
              open(os.path.join(run_dir, "meta.json"), "w"), indent=2)


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--fixtures", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--saw-bench", required=True)
    ap.add_argument("--saw-fake-bench", required=True)
    ap.add_argument("--reps", type=int, default=1)
    args = ap.parse_args(argv)
    for path in sorted(glob.glob(os.path.join(args.fixtures, "*.json"))):
        fx = json.load(open(path))
        for rep in range(1, args.reps + 1):
            run_dir = os.path.join(args.out, "scripted", fx["id"], f"rep{rep}")
            print(f"scripted run: {fx['id']} rep {rep}", flush=True)
            run_fixture(fx, run_dir, os.path.abspath(args.saw_bench), os.path.abspath(args.saw_fake_bench), rep)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
