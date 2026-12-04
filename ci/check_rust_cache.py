#!/usr/bin/env python3
"""Rust caches are saved only from main (#455).

`Swatinem/rust-cache` saves a cache at the end of every job. A cache saved
from a pull request can be read only by that pull request, and those caches
filled the 10 GB repository limit and evicted main's caches, so pull requests
built cold. Every rust-cache step must therefore have a `save-if` input that
is either `false` or an expression that tests `github.ref == 'refs/heads/main'`.

The workflows are regular, so this is line-based: a step starts with
`- uses: Swatinem/rust-cache@...` and its inputs are the indented lines of the
`with:` block that follows it.

Usage: ci/check_rust_cache.py [--self-test] [ROOT]
"""
import re
import sys
import tempfile
from pathlib import Path

USES = re.compile(r"^(\s*)-\s+uses:\s*Swatinem/rust-cache@")
MAIN_REF = "github.ref == 'refs/heads/main'"
# Exactly this expression: a looser one (`... || true`) could still save from a PR.
MAIN_ONLY = "${{ " + MAIN_REF + " }}"


def find_steps(text):
    """Yield (line number, save-if value or None) for each rust-cache step."""
    lines = text.splitlines()
    for idx, line in enumerate(lines):
        m = USES.match(line)
        if not m:
            continue
        step_indent = len(m.group(1))
        save_if = None
        in_with = False
        for nxt in lines[idx + 1:]:
            if not nxt.strip() or nxt.lstrip().startswith("#"):
                continue
            indent = len(nxt) - len(nxt.lstrip())
            if indent <= step_indent:
                break  # next step or end of the steps
            key, _, value = nxt.strip().partition(":")
            if key == "with" and not value.strip():
                in_with = True
            elif in_with and key == "save-if":
                value = value.split(" #", 1)[0].strip()
                if len(value) >= 2 and value[0] == value[-1] and value[0] in "\"'":
                    value = value[1:-1]
                save_if = value
        yield idx + 1, save_if


def check_text(name, text):
    errors = []
    for line_no, save_if in find_steps(text):
        if save_if is None:
            msg = "rust-cache step has no save-if input"
        elif save_if in ("false", MAIN_ONLY):
            continue
        else:
            msg = f"rust-cache save-if `{save_if}` is neither false nor exactly {MAIN_ONLY}"
        errors.append(f"::error file={name},line={line_no}::{msg} (#455)")
    return errors


def check(root):
    errors = []
    for path in sorted(Path(root, ".github/workflows").glob("*.yml")):
        rel = path.relative_to(root).as_posix()
        errors += check_text(rel, path.read_text())
    return errors


SAMPLE = """\
jobs:
  a:
    steps:
      - uses: Swatinem/rust-cache@d1527c8f67ef9af357290475d4af4b0fab8f12e0 # v2.9.3
{with_block}      - name: next
        run: cargo build
"""


def sample(with_block):
    return SAMPLE.format(with_block=with_block)


def regression_455_missing_save_if_fails():
    assert check_text("x.yml", sample("")), "no with block must fail"
    assert check_text("x.yml", sample("        with:\n          shared-key: a\n"))


def regression_455_pr_save_fails():
    for value in ("true", "${{ github.event_name == 'pull_request' }}", "${{ always() }}"):
        assert check_text("x.yml", sample(f"        with:\n          save-if: {value}\n")), value


def regression_455_main_only_passes():
    block = "        with:\n          save-if: ${{ github.ref == 'refs/heads/main' }}\n"
    assert not check_text("x.yml", sample(block))


def regression_455_a_loosened_main_check_fails():
    for value in ("${{ github.ref == 'refs/heads/main' || true }}",
                  "${{ github.ref == 'refs/heads/main' || github.event_name == 'pull_request' }}"):
        assert check_text("x.yml", sample(f"        with:\n          save-if: {value}\n")), value


def regression_455_false_passes():
    assert not check_text("x.yml", sample("        with:\n          save-if: false\n"))


def regression_455_a_later_step_save_if_does_not_count():
    text = sample("") + "        with:\n          save-if: false\n"
    assert check_text("x.yml", text), "save-if of another step must not count"


def regression_455_every_step_is_reported_with_its_line():
    text = sample("") + sample("")
    errors = check_text("x.yml", text)
    assert len(errors) == 2 and all(e.startswith("::error file=x.yml,line=") for e in errors)


def regression_455_the_repo_is_checked_from_a_root():
    with tempfile.TemporaryDirectory() as tmp:
        wf = Path(tmp, ".github/workflows")
        wf.mkdir(parents=True)
        (wf / "bad.yml").write_text(sample(""))
        (wf / "good.yml").write_text(sample("        with:\n          save-if: false\n"))
        errors = check(tmp)
    assert len(errors) == 1 and "bad.yml" in errors[0]


def self_test():
    tests = [(n, f) for n, f in sorted(globals().items()) if n.startswith("regression_455_")]
    for name, func in tests:
        func()
        print(f"ok {name}")
    print(f"{len(tests)} self-tests passed")


def main(argv):
    args = argv[1:]
    if "--self-test" in args:
        self_test()
        return 0
    root = args[0] if args else "."
    errors = check(root)
    for e in errors:
        print(e)
    if errors:
        return 1
    print("every rust-cache step saves only from main (or never)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
