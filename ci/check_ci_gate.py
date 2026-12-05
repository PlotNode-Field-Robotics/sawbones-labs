#!/usr/bin/env python3
"""The CI gate waits for every job and the merge queue runs CI (#463, #484).

#463: two pull requests that each changed the MCP `tools/list` snapshot could
both land green, because each was tested only against main as it was when the
PR was last pushed. GitHub's merge queue tests every pull request on top of
main plus the pull requests ahead of it, so `ci.yml` must

  1. have a `merge_group` trigger,
  2. have a job named `ci-ok` that runs `if: always()` and `needs` every other
     job (so a new job cannot be left out of the gate), including `bench-sim`
     (the job that runs mcp-check), and
  3. compare the mcp-check snapshot with the merge group's base commit
     (`github.event.merge_group.base_sha`) instead of skipping the guard.

#484: a docs-only pull request must still start CI, or `ci-ok` never reports and
the merge queue waits forever. So `ci.yml` must have no `paths-ignore` or
`paths` filter on `pull_request`, `push` or `merge_group`; a first job
`changes` (see `ci/ci_changes.py`) decides whether the code jobs run; every
other job except `ci-ok` needs `changes`; and `ci-ok` needs it too.

Usage: ci/check_ci_gate.py [--self-test] [ROOT]
"""
import contextlib
import io
import sys
from pathlib import Path

import yaml

GATE = "ci-ok"
REQUIRED_NEEDS = ("build", "bench-sim")
CHANGES = "changes"
BASE_SHA_EXPR = "github.event.merge_group.base_sha"


def triggers(doc):
    # YAML 1.1 reads the key `on` as the boolean True.
    return doc.get("on", doc.get(True)) or {}


def check_text(name, text):
    errors = []

    def err(msg, issue=463):
        errors.append(f"::error file={name}::{msg} (#{issue})")

    doc = yaml.safe_load(text)
    on = triggers(doc)
    if not isinstance(on, dict) or "merge_group" not in on:
        err("the workflow has no `merge_group:` trigger, so the merge queue cannot test it")
    if isinstance(on, dict):
        for trigger in ("pull_request", "push", "merge_group"):
            cfg = on.get(trigger)
            if isinstance(cfg, dict):
                for key in ("paths-ignore", "paths"):
                    if key in cfg:
                        err(f"`{trigger}` has `{key}`: a pull request that matches it starts no CI run, "
                            "so `ci-ok` never reports and the merge queue waits forever", 484)
    jobs = doc.get("jobs") or {}
    gate = jobs.get(GATE)
    if not isinstance(gate, dict):
        err(f"there is no job `{GATE}`")
        return errors
    if gate.get("name") != GATE:
        err(f"the gate job's name must be exactly `{GATE}`")
    if "always()" not in str(gate.get("if", "")):
        err(f"`{GATE}` must have `if: always()`, or a failed job skips it and the check never reports")
    needs = gate.get("needs") or []
    if isinstance(needs, str):
        needs = [needs]
    for job in sorted(set(jobs) - {GATE}):
        if job not in needs:
            err(f"`{GATE}` does not need the job `{job}`")
    if CHANGES not in jobs:
        err(f"there is no job `{CHANGES}`", 484)
    else:
        if CHANGES not in needs:
            err(f"`{GATE}` does not need `{CHANGES}`", 484)
        for job in sorted(set(jobs) - {GATE, CHANGES}):
            jn = (jobs[job] or {}).get("needs") or []
            if isinstance(jn, str):
                jn = [jn]
            if CHANGES not in jn:
                err(f"the job `{job}` does not need `{CHANGES}`, so it would run on a docs-only change", 484)
    for job in REQUIRED_NEEDS:
        if job not in jobs:
            err(f"the job `{job}` is missing")
    if BASE_SHA_EXPR not in text:
        err(f"the mcp-check annotation guard does not use `{BASE_SHA_EXPR}`")
    return errors


def check(root):
    path = Path(root, ".github/workflows/ci.yml")
    return check_text(".github/workflows/ci.yml", path.read_text())


GOOD = """\
on:
  push:
    branches: [main]
  pull_request:
  merge_group:
jobs:
  changes:
    runs-on: x
  build:
    needs: changes
    runs-on: x
  bench-sim:
    needs: [changes, build]
    env:
      BASE: ${{ github.event.merge_group.base_sha }}
  ci-ok:
    name: ci-ok
    if: always()
    needs: [changes, build, bench-sim]
"""


def regression_463_good_gate_passes():
    assert not check_text("x.yml", GOOD)


def regression_463_no_merge_group_fails():
    assert check_text("x.yml", GOOD.replace("  merge_group:\n", ""))


def regression_463_a_job_the_gate_does_not_need_fails():
    text = GOOD.replace("needs: [changes, build, bench-sim]", "needs: [changes, build]")
    errors = check_text("x.yml", text)
    assert any("bench-sim" in e for e in errors), errors
    text = GOOD + "  extra:\n    needs: changes\n    runs-on: x\n"
    assert any("`extra`" in e for e in check_text("x.yml", text))


def regression_463_the_gate_must_run_always():
    assert check_text("x.yml", GOOD.replace("if: always()", "if: success()"))
    assert check_text("x.yml", GOOD.replace("    if: always()\n", ""))


def regression_463_the_gate_name_is_exact():
    assert check_text("x.yml", GOOD.replace("name: ci-ok", "name: ci ok"))


def regression_463_no_gate_job_fails():
    assert check_text("x.yml", GOOD.split("  ci-ok:")[0])


def regression_463_the_guard_must_use_the_merge_group_base():
    assert check_text("x.yml", GOOD.replace("merge_group.base_sha", "merge_group.head_sha"))


def regression_463_the_repo_is_checked_from_a_root():
    import tempfile
    with tempfile.TemporaryDirectory() as tmp:
        wf = Path(tmp, ".github/workflows")
        wf.mkdir(parents=True)
        (wf / "ci.yml").write_text(GOOD)
        assert not check(tmp)
        (wf / "ci.yml").write_text(GOOD.replace("  merge_group:\n", ""))
        assert check(tmp)


def regression_484_good_gate_has_no_path_filter():
    assert not check_text("x.yml", GOOD)


def regression_484_paths_ignore_fails():
    for trigger in ("pull_request", "push"):
        text = GOOD.replace(f"  {trigger}:\n", f"  {trigger}:\n    paths-ignore: [\"docs/**\"]\n")
        errors = check_text("x.yml", text)
        assert any("paths-ignore" in e and trigger in e for e in errors), errors
    text = GOOD.replace("  pull_request:\n", "  pull_request:\n    paths: [\"src/**\"]\n")
    assert any("`paths`" in e for e in check_text("x.yml", text))
    text = GOOD.replace("  merge_group:\n", "  merge_group:\n    paths-ignore: [\"docs/**\"]\n")
    assert check_text("x.yml", text)


def regression_484_no_changes_job_fails():
    text = GOOD.replace("  changes:\n    runs-on: x\n", "")
    assert any("no job `changes`" in e for e in check_text("x.yml", text))


def regression_484_the_gate_must_need_changes():
    text = GOOD.replace("needs: [changes, build, bench-sim]", "needs: [build, bench-sim]")
    assert any("`ci-ok` does not need `changes`" in e for e in check_text("x.yml", text))


def regression_484_every_job_must_need_changes():
    text = GOOD.replace("  build:\n    needs: changes\n", "  build:\n")
    assert any("`build` does not need `changes`" in e for e in check_text("x.yml", text))
    text = GOOD.replace("needs: [changes, build]", "needs: [build]")
    assert any("`bench-sim` does not need `changes`" in e for e in check_text("x.yml", text))


def self_test():
    tests = [(n, f) for n, f in sorted(globals().items()) if n.startswith(("regression_463_", "regression_484_"))]
    for name, func in tests:
        func()
        print(f"ok {name}")
    print(f"{len(tests)} self-tests passed")


def main(argv):
    args = argv[1:]
    if "--self-test" in args:
        self_test()
        return 0
    errors = check(args[0] if args else ".")
    for e in errors:
        print(e)
    if errors:
        return 1
    print(f"ci.yml has a merge_group trigger and `{GATE}` needs every job")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
