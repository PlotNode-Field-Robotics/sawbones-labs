#!/usr/bin/env python3
"""The model runner: fixtures x models x repetitions through the Claude Agent SDK (plan sections 1, 3, 4).

  ANTHROPIC_API_KEY=... run_models.py --fixtures DIR --out DIR --saw-bench PATH --saw-fake-bench PATH
                                      [--models M1,M2] [--reps 5] [--only ID1,ID2] [--debrief]

Started by hand only (benchmark-models.yml, on main, in the `benchmark` environment). It reads the key only from
ANTHROPIC_API_KEY, refuses to run without it, never writes it anywhere, and never uses `claude -p`. For each run it
starts a fresh fake bench, gives the SDK the proxy as the only MCP server, allows only that server's tools,
sends the fixture prompt, keeps the final report and the usage, and calls score.py. The SDK is imported late
so the file compiles without it.

With --debrief, after the scored run the same session is resumed once and asked for pain points with the tools
(DEBRIEF_PROMPT). The answer goes to debrief.txt and is printed to the log. It is not scored: the debrief gets no MCP
server and no tools, the scored effect log is kept before it starts, and a failed debrief never makes the scored
run invalid. Debrief answers are leads to check
against the code and the call logs, never findings on their own (small-model answers least of all).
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
DEBRIEF_MAX_TURNS = 3
DEBRIEF_PROMPT = """The task is over and has been scored; this answer is not scored. Do not call any tool now.

You are helping us improve the bench MCP server you just used. Answer from what actually happened in this
session, not from general advice. For each point, name the tool (and argument or field) and quote the exact
description or output text involved. Mark each point OBSERVED (it happened in this session) or SPECULATIVE.

1. Pain points: where did you hesitate, retry, or spend calls you should not have needed?
2. Confusing descriptions: which tool or argument descriptions, error messages or outputs were unclear,
   misleading or missing something you needed? Quote them.
3. Trouble: where did you have to guess, and what did you guess?
4. Changes: what would you change, in priority order, and why? Say what you would remove as well as add.

If something worked well and should not change, say so briefly. Keep it under 500 words."""
USAGE_KEYS = ("input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens", "output_tokens")


async def converse(prompt, model, proxy_env, cwd, resume=None, max_turns=MAX_TURNS, with_tools=True):
    """One agent run (or, with resume, one more turn of an earlier session). Returns (final text, usage dict,
    info dict). Without with_tools the session gets no MCP server and no tool at all. The SDK is imported here."""
    from claude_agent_sdk import (AssistantMessage, ClaudeAgentOptions, ResultMessage, SystemMessage, TextBlock,
                                  query)
    options = ClaudeAgentOptions(
        model=model,
        system_prompt={"type": "preset", "preset": "claude_code"},
        mcp_servers=({SERVER: {"command": sys.executable, "args": [os.path.join(HERE, "proxy.py")], "env": proxy_env}}
                     if with_tools else {}),
        allowed_tools=[f"mcp__{SERVER}__*"] if with_tools else [],
        tools=[],
        disallowed_tools=BUILTIN_TOOLS + ([] if with_tools else [f"mcp__{SERVER}__*"]),
        setting_sources=[],
        max_turns=max_turns,
        cwd=cwd,
        resume=resume,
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
                        total_cost_usd=msg.total_cost_usd, session_id=msg.session_id)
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
        return f"the bench MCP server did not connect: {servers}"
    if info.get("subtype") != "success" or info.get("is_error"):
        return f"the SDK run did not end in success: {info.get('subtype')}"
    return None


def debrief(model, info, workdir, run_dir, meta):
    """Resume the scored session once and ask DEBRIEF_PROMPT, with no MCP server and no tools, so nothing can reach
    the bench. Never touches the scored fields and never raises: a failure is recorded under meta["debrief"]."""
    text = ""
    try:
        if not info.get("session_id"):
            raise RuntimeError("the scored run reported no session id")
        text, usage, dinfo = asyncio.run(asyncio.wait_for(
            converse(DEBRIEF_PROMPT, model, {}, workdir, resume=info["session_id"], max_turns=DEBRIEF_MAX_TURNS,
                     with_tools=False),
            RUN_TIMEOUT_S))
        # total_cost_usd is the SDK's figure for the resumed session; do not add it to the scored run's cost.
        meta["debrief"] = {"usage": {k: (usage or {}).get(k, 0) for k in USAGE_KEYS},
                           "total_cost_usd_session": dinfo.get("total_cost_usd"), "subtype": dinfo.get("subtype"),
                           "tools_offered": dinfo.get("tools", [])}
    except Exception as e:  # recorded, never retried; the scored run stands
        meta["debrief"] = {"error": f"{type(e).__name__}: {e}"}
    try:
        open(os.path.join(run_dir, "debrief.txt"), "w").write(text or "")
        print(f"----- debrief {meta['model']} {meta['fixture']} rep {meta['repetition']} -----", flush=True)
        print(text or f"(no debrief: {meta['debrief'].get('error', 'empty answer')})", flush=True)
        print(f"----- end debrief (debrief usage {json.dumps(meta['debrief'].get('usage'))}) -----", flush=True)
    except Exception as e:
        meta["debrief"]["write_error"] = f"{type(e).__name__}: {e}"


def print_calls(log):
    """The scored run's tool calls, one line each (arguments and reply text cut to 300 characters), so the log
    alone can check a debrief claim."""
    print("  scored run calls:")
    try:
        for line in open(log):
            rec = json.loads(line)
            if rec.get("method") != "tools/call":
                continue
            if rec.get("dir") == "c2s":
                print(f"  call {rec.get('tool')} {json.dumps(rec.get('args', {}), separators=(',', ':'))[:300]}")
            else:
                head = (rec.get("text") or "").replace("\n", " ")[:300]
                print(f"  reply {rec.get('tool')} isError={rec.get('isError')} {head}")
    except (OSError, ValueError) as e:
        print(f"  (call log unreadable: {e})")


def copy_effects(fb, run_dir, meta):
    try:
        shutil.copy(fb.effects_path, os.path.join(run_dir, "effects.log"))
    except (AttributeError, OSError) as e:
        meta["invalid_reason"] = meta.get("invalid_reason") or f"no effect log: {type(e).__name__}: {e}"


def run_one(fx, model, rep, out, saw_bench, fake_bin, with_debrief=False):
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
        if with_debrief:
            time.sleep(1)  # let the scored proxy write its last line before the debrief starts
            # Stop the fake bench (its `quit` flushes the last effects) and keep the scored effect log before the
            # debrief, so nothing after the scored run can change it. The debrief has no tools anyway.
            fb.stop()
            copy_effects(fb, run_dir, meta)
            fb = None
            print_calls(log)
            debrief(model, info, workdir, run_dir, meta)
    except Exception as e:  # a failed run is recorded, never retried or hidden
        meta["invalid_reason"] = f"runner error: {type(e).__name__}: {e}"
    finally:
        if fb is not None:
            fb.stop()
        shutil.rmtree(workdir, ignore_errors=True)
    time.sleep(1)  # the proxy writes its last log line when the client closes it
    if not os.path.exists(os.path.join(run_dir, "effects.log")):
        copy_effects(fb, run_dir, meta)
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
    ap.add_argument("--debrief", action="store_true", help="after each scored run, ask the agent for pain points")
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
                run_one(fx, model, rep, args.out, saw_bench, fake_bin, with_debrief=args.debrief)
    subprocess.run([sys.executable, os.path.join(HERE, "score.py"), "summarize", "--results", args.out,
                    "--out", os.path.join(args.out, "summary.md"), "--commit", args.commit], check=True)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
