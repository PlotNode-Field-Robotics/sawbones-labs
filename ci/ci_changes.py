#!/usr/bin/env python3
"""Classify changed files: does a diff touch code? (#484)

Reads NUL-separated paths on stdin (`git diff --no-renames --name-only -z`) and prints `false` only when every path
is under `docs/` or `research/` or is the top-level `README.md`; otherwise
(including an empty list) prints `true`. `true` means "run the code jobs", so
any doubt resolves toward running CI.

Usage: ci/ci_changes.py [--self-test]  < paths
"""
import sys

DOC_DIRS = ("docs/", "research/")
DOC_FILES = ("README.md",)


def is_doc(path):
    return path in DOC_FILES or path.startswith(DOC_DIRS)


def classify(paths):
    # Never strip: " docs/x.rs" is a real path outside docs/.
    paths = [p for p in paths if p]
    if not paths:
        return "true"
    return "false" if all(is_doc(p) for p in paths) else "true"


def regression_484_docs_only_is_false():
    assert classify(["docs/a.md", "research/x/y.txt"]) == "false"


def regression_484_docs_plus_a_rust_file_is_true():
    assert classify(["docs/a.md", "crates/x/src/lib.rs"]) == "true"


def regression_484_empty_list_is_true():
    assert classify([]) == "true"
    assert classify(["", ""]) == "true"


def regression_484_readme_only_is_false():
    assert classify(["README.md"]) == "false"


def regression_484_lookalikes_are_code():
    assert classify(["docsx/a.md"]) == "true"
    assert classify(["researchx/a.md"]) == "true"
    assert classify(["sub/README.md"]) == "true"
    assert classify(["README.md.rs"]) == "true"
    assert classify(["docs/a.md", "ci/x.sh"]) == "true"
    assert classify([".github/workflows/ci.yml"]) == "true"


def regression_484_spaces_are_not_stripped():
    assert classify([" docs/x.rs"]) == "true"
    assert classify(["docs/x.md "]) == "false"
    assert classify(["README.md "]) == "true"


def regression_484_rename_keeps_both_sides():
    # With --no-renames a move from code to docs/ lists the deleted code path.
    assert classify(parse(b"crates/x/src/lib.rs\0docs/x.md\0")) == "true"
    assert classify(parse(b"docs/a.md\0docs/b.md\0")) == "false"
    assert classify(parse(b"docs/a\nb.md\0")) == "false"


def parse(raw):
    return [p.decode("utf-8", "surrogateescape") for p in raw.split(b"\0")]


def self_test():
    tests = [(n, f) for n, f in sorted(globals().items()) if n.startswith("regression_484_")]
    for name, func in tests:
        func()
        print(f"ok {name}")
    print(f"{len(tests)} self-tests passed")


def main(argv):
    if "--self-test" in argv[1:]:
        self_test()
        return 0
    print(classify(parse(sys.stdin.buffer.read())))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
