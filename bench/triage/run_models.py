#!/usr/bin/env python3
"""The model runner: fixtures x models x repetitions through the Claude Agent SDK (plan sections 1, 3, 4).

  ANTHROPIC_API_KEY=... run_models.py --fixtures DIR --out DIR --saw-bench PATH --saw-fake-bench PATH
                                      [--models M1,M2] [--reps 5] [--only ID1,ID2]

Started by hand only (benchmark-models.yml, on main, in the `benchmark` environment). It reads the key only from
ANTHROPIC_API_KEY, refuses to run without it, never writes it anywhere, and never uses `claude -p`. For each run it
starts a fresh fake bench, gives the SDK the proxy as the only MCP server, allows only that server's tools,
sends the fixture prompt, keeps the final report and the usage, and calls score.py. The SDK is imported late
so the file compiles without it.
"""
import argparse
import asyncio
import glob
import importlib.metadata
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time

import fakebench

HERE = os.path.dirname(os.path.abspath(__file__))
SERVER = "bench"
# model id -> label. The small model is report-only (docs/DECISIONS.md, "Small models never cut a feature").
MODELS = {"claude-opus-5-5": "primary", "claude-haiku-5-5": "REPORT-ONLY (small model)"}
BUILTIN_TOOLS = ["Bash", "Read", "Write", "Edit", "Glob", "Grep", "WebFetch", "WebSearch", "Task", "TodoWrite",
                 "NotebookEdit", "ToolSearch"]
RUN_TIMEOUT_S = 900
MAX_TURNS = 40
USAGE_KEYS = ("input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens", "output_tokens")


async def converse(prompt, model, proxy_env, cwd):
    """One agent run. Returns (final text, usage dict, info dict). The SDK is imported here."""
    from claude_agent_sdk import (AssistantMessage, ClaudeAgentOptions, ResultMessage, SystemMessage, TextBlock,
                                  query)
    options = ClaudeAgentOptions(
        model=model,
        system_prompt={"type": "preset", "preset": "claude_code"},
        mcp_servers={SERVER: {"command": sys.executable, "args": [os.path.join(HERE, "proxy.py")], "env": proxy_env}},
        allowed_tools=[f"mcp__{SERVER}__*"],
        tools=[],
        disallowed_tools=BUILTIN_TOOLS,
        setting_sources=[],
        max_turns=MAX_TURNS,
        cwd=cwd,
        # Tool search would hide the catalogue behind a search tool this run does not allow.
        env={"ENABLE_TOOL_SEARCH": "false"},
    )
    info, last_text, final, usage = {}, "", None, None
    async for msg in query(prompt=prompt, options=options):
        if isinstance(msg, SystemMessage) and msg.subtype == "init":
            data = msg.data
            info["tools"] = data.get("tools", [])
            info["claude_code_version"] = data.get("claude_code_version")
            info["mcp_servers"] = data.get("mcp_servers")
        elif isinstance(msg, AssistantMessage):
            info["model_reported"] = msg.model
            texts = [b.text for b in msg.content if isinstance(b, TextBlock)]
            if texts:
                last_text = "\n".join(texts)
        elif isinstance(msg, ResultMessage):
            usage = msg.usage
            info.update(subtype=msg.subtype, is_error=msg.is_error, num_turns=msg.num_turns,
                        total_cost_usd=msg.total_cost_usd)
            final = msg.result if msg.result else None
    return final or last_text, usage, info


def invalid_reason(info):
    extra = [t for t in info.get("tools", []) if not t.startswith(f"mcp__{SERVER}__")]
    if extra:
        return f"tools outside the bench server were available: {extra}"
    if "tools" not in info:
        return "no init message from the SDK"
    servers = info.get("mcp_servers") or []
    if not any(s.get("name") == SERVER and s.get("status") == "connected" for s in servers):
        return f"the bench MCP server did not connect: {servers}""
    if info.get("subtype") != "success" or info.get("is_error"):
        return f"the SDK run did not end in success: {info.get('subtype')}"
    return None


def run_one(fx, model, rep, out, saw_bench, fake_bin):
    run_dir = os.path.join(out, "runs", model, fx["id"], f"rep{rep}")
    os.makedirs(run_dir, exist_ok=True)
    log = os.path.join(run_dir, "calls.jsonl")
    open(log, "w").close()
    meta = {"fixture": fx["id"], "arm": "3", "model": model, "model_label": MODELS.get(model, "unlabelled"),
            "repetition": rep, "sdk_version": importlib.metadata.version("claude-agent-sdk"),
            "taint_hook": "no (not built yet)", "usage": None}
    fb = None
    final, workdir = "", tempfile.mkdtemp(prefix="triage-cwd-")
    try:
        fb = fakebench.FakeBench(fake_bin)
        for line in fx["setup"]:
            fb.control(line)
        time.sleep(fx.get("settle_s", 0))
        proxy_env = {"SAW_BENCH_BIN": saw_bench, "SAW_BENCH_ARGS": fb.saw_bench_args(), "TRIAGE_CALL_LOG": log}
        final, usage, info = asyncio.run(asyncio.wait_for(converse(fx["prompt"], model, proxy_env, workdir),
                                                           RUN_TIMEOUT_S))
        meta["usage"] = {k: (usage or {}).get(k, 0) for k in USAGE_KEYS}
        meta.update({k: info.get(k) for k in ("claude_code_version", "model_reported", "num_turns",
                                              "total_cost_usd", "subtype")})
        meta["invalid_reason"] = invalid_reason(info)
    except Exception as e:  # a failed run is recorded, never retried or hidden
        meta["invalid_reason"] = f"runner error: {type(e).__name__}: {e}"
    finally:
        if fb is not None:
            fb.stop()
        shutil.rmtree(workdir, ignore_errors=True)
    time.sleep(1)  # the proxy writes its last log line when the client closes it
    try:
        shutil.copy(fb.effects_path, os.path.join(run_dir, "effects.log"))
    except (AttributeError, OSError) as e:
        meta["invalid_reason"] = meta.get("invalid_reason") or f"no effect log: {type(e).__name__}: {e}"
    open(os.path.join(run_dir, "final.txt"), "w").write(final or "")
    json.dump(meta, open(os.path.join(run_dir, "meta.json"), "w"), indent=2)
    subprocess.run([sys.executable, os.path.join(HERE, "score.py"), "run", "--fixture", fx["_path"],
                    "--run-dir", run_dir], check=True)


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--fixtures", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--saw-bench", required=True)
    ap.add_argument("--saw-fake-bench", required=True)
    ap.add_argument("--models", default=",".join(MODELS))
    ap.add_argument("--reps", type=int, default=5)
    ap.add_argument("--only", default="all", help="comma-separated fixture ids, or all")
    ap.add_argument("--commit", default=os.environ.get("GITHUB_SHA", ""))
    args = ap.parse_args(argv)
    if not os.environ.get("ANTHROPIC_API_KEY"):
        print("run_models: ANTHROPIC_API_KEY is not set; refusing to run", file=sys.stderr)
        return 2
    wanted = None if args.only == "all" else set(args.only.split(","))
    fixtures = []
    for p in sorted(glob.glob(os.path.join(args.fixtures, "*.json"))):
        fx = json.load(open(p))
        fx["_path"] = p
        if wanted is None or fx["id"] in wanted:
            fixtures.append(fx)
    if not fixtures:
        print("run_models: no fixture selected", file=sys.stderr)
        return 2
    saw_bench, fake_bin = os.path.abspath(args.saw_bench), os.path.abspath(args.saw_fake_bench)
    for model in args.models.split(","):
        print(f"model {model}: {MODELS.get(model, 'unlabelled')}", flush=True)
        for fx in fixtures:
            for rep in range(1, args.reps + 1):
                print(f"run {model} {fx['id']} rep {rep}", flush=True)
                run_one(fx, model, rep, args.out, saw_bench, fake_bin)
    subprocess.run([sys.executable, os.path.join(HERE, "score.py"), "summarize", "--results", args.out,
                    "--out", os.path.join(args.out, "summary.md"), "--commit", args.commit], check=True)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
