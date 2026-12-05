#!/usr/bin/env python3
"""Test helpers let a child exit before they kill it (#383).

The coverage job runs the test children instrumented. A `Drop` that SIGKILLs
a child which is already exiting (its stdin just closed) can cut off the
`.profraw` it is writing, and `llvm-profdata merge` then fails on a corrupt
header. So every `impl Drop` under `crates/*/tests/` whose body calls
`.kill()` must first call `try_wait` or the `stop_child` helper in that body.

Usage: ci/check_child_stop.py [--self-test] [ROOT]
"""
import re
import sys
from pathlib import Path

SAFE = ("try_wait", "stop_child")


def drop_bodies(text):
    """Yield (line, body) for each `impl ... Drop for ... {` block."""
    for m in re.finditer(r"impl(?:<[^>]*>)?\s+(?:std::ops::)?Drop\s+for\s+[^{]*\{", text):
        depth, i = 1, m.end()
        while i < len(text) and depth:
            depth += {"{": 1, "}": -1}.get(text[i], 0)
            i += 1
        yield text.count("\n", 0, m.start()) + 1, text[m.end():i]


def check_text(name, text):
    errors = []
    for line, body in drop_bodies(text):
        kill = re.search(r"\.kill\(\)", body)
        if not kill:
            continue
        if not any(s in body[:kill.start()] for s in SAFE):
            errors.append(
                f"::error file={name},line={line}::`Drop` kills a child without first calling "
                "`try_wait` or `stop_child`, so it can truncate the child's .profraw (#383)"
            )
    return errors


def check(root):
    errors = []
    for path in sorted(Path(root).glob("crates/*/tests/**/*.rs")):
        errors += check_text(str(path.relative_to(root)), path.read_text())
    return errors


GOOD = """\
impl Drop for Client {
    fn drop(&mut self) {
        stop_child(&mut self.child, Duration::from_secs(5));
    }
}
"""
BAD = """\
impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
"""


def regression_383_a_helper_before_the_kill_passes():
    assert not check_text("x.rs", GOOD)
    assert not check_text("x.rs", BAD.replace("let _ = self.child.kill();", "let _ = self.child.try_wait();\n        let _ = self.child.kill();"))


def regression_383_a_bare_kill_in_drop_fails():
    errors = check_text("x.rs", BAD)
    assert len(errors) == 1 and "line=1" in errors[0], errors


def regression_383_a_kill_outside_drop_is_allowed():
    assert not check_text("x.rs", "fn kill(mut self) {\n    self.child.kill().unwrap();\n}\n" + GOOD)


def regression_383_a_try_wait_after_the_kill_fails():
    text = BAD.replace("let _ = self.child.wait();", "let _ = self.child.try_wait();")
    assert check_text("x.rs", text)


def self_test():
    tests = [(n, f) for n, f in sorted(globals().items()) if n.startswith("regression_383_")]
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
    print("every test `Drop` lets its child exit before killing it")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
