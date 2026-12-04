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
import contextlib
import io
import re
import sys
import tempfile
from pathlib import Path

# `uses:` as any key of a step (first or not), any case, quoted or not.
USES = re.compile(r"""^uses:\s*["']?swatinem/rust-cache@""", re.IGNORECASE)
MAIN_REF = "github.ref == 'refs/heads/main'"
# Exactly this expression: a looser one (`... || true`) could still save from a PR.
MAIN_ONLY = "${{ " + MAIN_REF + " }}"
ITEM = re.compile(r"^(\s*)-\s+(\S.*)$")


def _indent(line):
    return len(line) - len(line.lstrip())


def _unquote(value):
    value = value.split(" #", 1)[0].strip()
    if len(value) >= 2 and value[0] == value[-1] and value[0] in "\"'":
        value = value[1:-1]
    return value


def find_steps(text):
    """Yield (line number, save-if value or None) for each rust-cache step.

    A step is a list item (`- key: ...`); its keys sit at the column after the
    dash. `save-if` counts only as a direct child of that step's `with:`.
    """
    lines = text.splitlines()
    for idx, line in enumerate(lines):
        m = ITEM.match(line)
        if not m:
            continue
        dash = len(m.group(1))
        key_col = line.index(m.group(2))
        # The step's own lines, as (column, stripped text, line number).
        body = [(key_col, m.group(2).strip(), idx + 1)]
        for j in range(idx + 1, len(lines)):
            nxt = lines[j]
            if not nxt.strip() or nxt.lstrip().startswith("#"):
                continue
            if _indent(nxt) <= dash:
                break
            body.append((_indent(nxt), nxt.strip(), j + 1))
        keys = [(t, n) for c, t, n in body if c == key_col]
        if not any(USES.match(t) for t, _ in keys):
            continue
        save_if = None
        in_with = False
        child_col = None
        for col, t, _ in body:
            if col == key_col:
                key, _, value = t.partition(":")
                in_with = key.strip() == "with" and not value.strip()
                child_col = None
                continue
            if not in_with:
                continue
            if child_col is None:
                child_col = col
            if col != child_col:
                continue
            key, _, value = t.partition(":")
            if key.strip().strip("\"'") == "save-if":
                save_if = _unquote(value)
        yield idx + 1, save_if


def check_text(name, text):
    errors = []
    for line_no, save_if in find_steps(text):
        if save_if in ("false", MAIN_ONLY):
            continue
        if save_if is None:
            msg = "rust-cache step has no save-if input"
        else:
            msg = f"rust-cache save-if `{save_if}` is neither false nor exactly {MAIN_ONLY}"
        errors.append(f"::error file={name},line={line_no}::{msg} (#455)")
    return errors


def workflow_files(root):
    base = Path(root, ".github")
    return sorted(p for p in base.rglob("*") if p.suffix in (".yml", ".yaml") and p.is_file())


def count_steps(root):
    return sum(len(list(find_steps(p.read_text()))) for p in workflow_files(root))


def check(root):
    errors = []
    for path in workflow_files(root):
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


def regression_455_any_step_layout_is_found():
    bad = "        with:\n          save-if: true\n"
    layouts = [
        "      - name: cache\n        uses: Swatinem/rust-cache@abc # v2\n" + bad,
        "      - uses: \"Swatinem/rust-cache@abc\"\n" + bad,
        "      - uses: swatinem/rust-cache@abc\n" + bad,
        "      - name: cache\n        uses: 'SWATINEM/Rust-Cache@abc'\n" + bad,
    ]
    for layout in layouts:
        text = "jobs:\n  a:\n    steps:\n" + layout
        assert len(check_text("x.yml", text)) == 1, layout


def regression_455_save_if_outside_with_does_not_count():
    text = ("jobs:\n  a:\n    steps:\n      - uses: Swatinem/rust-cache@abc\n"
            "        with:\n          shared-key: a\n        env:\n          save-if: false\n")
    assert check_text("x.yml", text), "save-if under env must not count"


def regression_455_yaml_and_actions_files_are_scanned():
    with tempfile.TemporaryDirectory() as tmp:
        for rel in (".github/workflows/a.yaml", ".github/actions/b/action.yml"):
            path = Path(tmp, rel)
            path.parent.mkdir(parents=True)
            path.write_text(sample(""))
        assert len(check(tmp)) == 2


def regression_455_no_steps_found_fails():
    with tempfile.TemporaryDirectory() as tmp:
        Path(tmp, ".github/workflows").mkdir(parents=True)
        with contextlib.redirect_stdout(io.StringIO()) as out:
            assert main(["x", tmp]) == 1
        assert "no rust-cache steps found" in out.getvalue()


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
    if count_steps(root) == 0:
        print("::error::no rust-cache steps found; the checker no longer matches the workflows (#455)")
        return 1
    errors = check(root)
    for e in errors:
        print(e)
    if errors:
        return 1
    print("every rust-cache step saves only from main (or never)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
