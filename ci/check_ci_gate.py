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

#482: `.config/nextest.toml` `[profile.ci]` must have `retries = 0`, or a test
that fails once and passes on retry shows as FLAKY in a green job.

#483: the gate must not be hollowed out from inside. No job or step may have
`continue-on-error` (a failure there would not fail the job), no job may have
an `if:` other than the allowlist below (a new or changed condition could skip
a gated job and `ci-ok` would pass), and the set of jobs `ci-ok` accepts as
`skipped` on a draft pull request is exactly {coverage, install-to-working}.

Usage: ci/check_ci_gate.py [--self-test] [ROOT]
"""
import contextlib
import io
import re
import sys
import tomllib
from pathlib import Path

import yaml

GATE = "ci-ok"
REQUIRED_NEEDS = ("build", "bench-sim")
CHANGES = "changes"
BASE_SHA_EXPR = "github.event.merge_group.base_sha"
CODE_ONLY = "needs.changes.outputs.code == 'true'"
SLOW_ONLY = (
    "${{ needs.changes.outputs.code == 'true' && "
    "(github.event_name != 'pull_request' || !github.event.pull_request.draft) }}"
)
# The only job-level `if:` expressions allowed, by job id. A job not listed
# here may have none. Anything new or changed fails (#483).
ALLOWED_IF = {
    "quick": CODE_ONLY,
    "sudo-rs-refusal": CODE_ONLY,  # the access kit's installer refuses sudo-rs (#328)
    "build": CODE_ONLY,
    "test": CODE_ONLY,
    "arm64": CODE_ONLY,
    "install-to-working": SLOW_ONLY,
    "embedded": CODE_ONLY,
    "bench-sim": CODE_ONLY,
    "triage-harness": CODE_ONLY,  # benchmark harness, no model (#505)
    "mws-standalone": CODE_ONLY,  # shared MWS crates build alone (#538)
    "coverage": SLOW_ONLY,
    "deny": CODE_ONLY,
    GATE: "always()",
}
DRAFT_SKIPPED = {"coverage", "install-to-working"}
# The gate's steps, pinned exactly (#483). Which skipped jobs it accepts, and
# when, lives in this script, and shell can say "skip this job" in too many
# ways to parse safely. Any change to it fails here, and changing the copy
# below is a change under ci/, so it needs `guards-change` and a cold review.
# Today it accepts as skipped: every code job on a docs-only change
# (`changes` said code=false), and only DRAFT_SKIPPED on a draft PR. It
# accepts a failed `coverage` with a warning: that job is informational.
GATE_STEPS_YAML = """\
    steps:
      - name: Every needed job succeeded (or is a draft-skipped one)
        env:
          NEEDS: ${{ toJSON(needs) }}
          IS_DRAFT: ${{ github.event_name == 'pull_request' && github.event.pull_request.draft }}
          CODE: ${{ needs.changes.outputs.code }}
        run: |
          status=0
          for job in $(echo "$NEEDS" | jq -r 'keys[]'); do
            result="$(echo "$NEEDS" | jq -r --arg j "$job" '.[$j].result')"
            if [ "$job" = changes ]; then
              # Without a classification nothing can be trusted.
              [ "$result" = success ] || { echo "::error::changes: $result"; status=1; }
              echo "changes: $result (code=$CODE)"
              continue
            fi
            case "$result" in
              success) ;;
              skipped)
                if [ "$CODE" = false ]; then
                  echo "$job: skipped (docs-only change)"
                  continue
                fi
                if [ "$IS_DRAFT" = true ] && { [ "$job" = coverage ] || [ "$job" = install-to-working ]; }; then
                  echo "$job: skipped (draft pull request)"
                  continue
                fi
                echo "::error::$job was skipped"
                status=1 ;;
              *)
                if [ "$job" = coverage ]; then
                  # Informational: a coverage failure is shown, never gates.
                  echo "::warning::coverage: $result (informational, does not gate)"
                  continue
                fi
                echo "::error::$job: $result"
                status=1 ;;
            esac
            echo "$job: $result"
          done
          exit "$status"
"""
GATE_STEPS = yaml.safe_load(GATE_STEPS_YAML)["steps"]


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
    for job, cfg in sorted(jobs.items()):
        if not isinstance(cfg, dict):
            continue
        places = [(f"the job `{job}`", cfg)] + [
            (f"a step of the job `{job}`", st) for st in cfg.get("steps") or [] if isinstance(st, dict)
        ]
        for where, node in places:
            if "continue-on-error" in node and str(node["continue-on-error"]).strip().lower() != "false":
                err(f"{where} has `continue-on-error`: a failure there would not fail the gate", 483)
        got = cfg.get("if")
        got = " ".join(str(got).split()) if got is not None else None
        want = ALLOWED_IF.get(job)
        # No `if:` only means the job always runs, which skips nothing.
        if got is not None and got != want:
            err(f"the job `{job}` has `if: {got}` but only {want!r} is allowed: "
                "a changed condition can skip a gated job", 483)
    if gate.get("steps") != GATE_STEPS:
        err(f"`{GATE}`'s steps differ from the copy pinned in ci/check_ci_gate.py: the gate "
            f"script decides which skipped jobs pass (today only {sorted(DRAFT_SKIPPED)} on a draft, "
            "or every code job on a docs-only change); update both together", 483)
    if BASE_SHA_EXPR not in text:
        err(f"the mcp-check annotation guard does not use `{BASE_SHA_EXPR}`")
    return errors


def _retry_settings(profile_name, table):
    """Every `retries` value in one nextest profile, with where it is."""
    found = []
    if "retries" in table:
        found.append((f"[profile.{profile_name}]", table["retries"]))
    for i, ov in enumerate(table.get("overrides") or []):
        if isinstance(ov, dict) and "retries" in ov:
            found.append((f"[[profile.{profile_name}.overrides]] #{i + 1}", ov["retries"]))
    return found


def check_nextest_text(name, text):
    """CI's profile must never retry a test (#482). `ci` inherits from
    `default`, and overrides can set retries per test, so every profile and
    every override is checked; the only accepted value is the integer 0."""
    try:
        profiles = tomllib.loads(text)["profile"]
        profiles["ci"]
    except (KeyError, TypeError, tomllib.TOMLDecodeError):
        return [f"::error file={name}::no readable `[profile.ci]` (#482)"]
    errors = []
    for pname, table in sorted(profiles.items()):
        if not isinstance(table, dict):
            continue
        for where, value in _retry_settings(pname, table):
            if type(value) is not int or value != 0:
                errors.append(f"::error file={name}::{where} has retries = {value!r}, it must be 0: "
                              "a test that passes on a retry is reported FLAKY in a green job and can hide a race (#482)")
    return errors


def check(root):
    path = Path(root, ".github/workflows/ci.yml")
    errors = check_text(".github/workflows/ci.yml", path.read_text())
    nextest = Path(root, ".config/nextest.toml")
    return errors + check_nextest_text(".config/nextest.toml", nextest.read_text())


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
""" + GATE_STEPS_YAML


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
        Path(tmp, ".config").mkdir()
        Path(tmp, ".config/nextest.toml").write_text("[profile.ci]\nretries = 0\n")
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


def regression_483_good_gate_and_real_file_pass():
    assert not check_text("x.yml", GOOD)
    assert not check(Path(__file__).resolve().parent.parent)


def regression_483_continue_on_error_fails():
    for value in ("true", "${{ matrix.x }}", "yes"):
        job = GOOD.replace("  build:\n    needs: changes\n", f"  build:\n    needs: changes\n    continue-on-error: {value}\n")
        assert any("continue-on-error" in e for e in check_text("x.yml", job)), value
        step = GOOD.replace("  build:\n    needs: changes\n",
                            f"  build:\n    needs: changes\n    steps:\n      - run: x\n        continue-on-error: {value}\n")
        assert any("a step of the job `build`" in e for e in check_text("x.yml", step)), value
    ok = GOOD.replace("  build:\n    needs: changes\n", "  build:\n    needs: changes\n    continue-on-error: false\n")
    assert not check_text("x.yml", ok)


def regression_483_stray_if_fails():
    added = GOOD.replace("  build:\n    needs: changes\n", "  build:\n    needs: changes\n    if: github.actor != 'x'\n")
    assert any("`build` has `if:" in e for e in check_text("x.yml", added))
    changed = GOOD.replace("    if: always()\n", "    if: always() && false\n")
    assert any(ALLOWED_IF[GATE] in e for e in check_text("x.yml", changed))
    real = Path(__file__).resolve().parent.parent / ".github/workflows/ci.yml"
    text = real.read_text().replace("    if: needs.changes.outputs.code == 'true'\n    needs: [changes, build]\n  ",
                                    "    if: needs.changes.outputs.code != 'false'\n    needs: [changes, build]\n  ", 1)
    assert any("`if:" in e for e in check_text("x.yml", text))


def regression_483_gate_script_is_pinned():
    real = (Path(__file__).resolve().parent.parent / ".github/workflows/ci.yml").read_text()
    assert not [e for e in check_text("x.yml", real) if "pinned" in e]
    # Every way to widen the skip list changes the script, so every one fails.
    for old, new in (
        ('[ "$job" = coverage ]', '[ "$job" = coverage ] || [ "$job" = build ]'),
        ('            case "$result" in', '            [ "$job" = build ] && continue\n            case "$result" in'),
        ("if [ \"$CODE\" = false ]; then", "if [ \"$CODE\" != true ]; then"),
        ("github.event.pull_request.draft }}", "true }}"),
        ('exit "$status"', "exit 0"),
    ):
        at = real.find(old, real.index("\n  ci-ok:"))
        assert at >= 0, old
        bad = real[:at] + new + real[at + len(old):]
        assert any("pinned" in e for e in check_text("x.yml", bad)), new
    assert any("pinned" in e for e in check_text("x.yml", GOOD.replace("exit \"$status\"", "exit 0")))


NEXTEST = "[profile.ci]\nretries = 0\nfail-fast = false\n"


def regression_482_nextest_retries_must_be_zero():
    assert not check_nextest_text("n.toml", NEXTEST)
    assert not check_nextest_text("n.toml", "[profile.ci]\nfail-fast = false\n")
    for bad in ("retries = 1", "retries = 2", "retries = { backoff = \"fixed\", count = 1 }", "retries = false",
                "retries = 0.0", "retries = { count = 0 }"):
        assert check_nextest_text("n.toml", NEXTEST.replace("retries = 0", bad)), bad
    assert check_nextest_text("n.toml", "[profile.default]\nretries = 0\n")  # no ci profile
    assert check_nextest_text("n.toml", "[profile.default]\nretries = 1\n" + NEXTEST)  # inherited
    assert check_nextest_text("n.toml", NEXTEST + "[[profile.ci.overrides]]\nfilter = \"test(x)\"\nretries = 2\n")
    assert not check_nextest_text("n.toml", NEXTEST + "[[profile.ci.overrides]]\nfilter = \"test(x)\"\nretries = 0\n")
    assert check_nextest_text("n.toml", "not toml [")


def regression_482_the_real_nextest_config_has_no_retries():
    root = Path(__file__).resolve().parent.parent
    assert not check_nextest_text("n.toml", Path(root, ".config/nextest.toml").read_text())
    import tempfile
    with tempfile.TemporaryDirectory() as tmp:
        (Path(tmp) / ".github/workflows").mkdir(parents=True)
        (Path(tmp) / ".config").mkdir()
        (Path(tmp) / ".github/workflows/ci.yml").write_text(GOOD)
        (Path(tmp) / ".config/nextest.toml").write_text(NEXTEST)
        assert not check(tmp)
        (Path(tmp) / ".config/nextest.toml").write_text(NEXTEST.replace("0", "1"))
        assert check(tmp)


def self_test():
    tests = [(n, f) for n, f in sorted(globals().items()) if n.startswith(("regression_463_", "regression_484_", "regression_483_", "regression_482_"))]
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
