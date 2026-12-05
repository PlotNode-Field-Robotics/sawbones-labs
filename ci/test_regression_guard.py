"""Tests for ci/regression_guard.py (regression_199_*; issue #199).

Run: python3 -m unittest discover -s ci -p 'test_*.py' -v
Each end-to-end case builds a throwaway git repo, so the guard is exercised
exactly as CI runs it.
"""
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import regression_guard as g  # noqa: E402

GOOD_TEST = """
#[test]
fn regression_5_thing() {
    assert_eq!(1, 1);
}
"""
BASE_FILES = {
    "src/lib.rs": "pub fn a() {}\n",
    "tests/existing.rs": "#[test]\nfn keeps_working() { assert!(true); }\n#[test]\nfn another() { assert!(true); }\n",
    "docs/REGRESSIONS.md": "| Issue | x | y |\n| --- | --- | --- |\n",
    ".github/workflows/ci.yml": "name: ci\njobs:\n  build:\n    steps:\n      - name: compile\n        run: cargo build\n      - name: test\n        run: cargo test\n  lint:\n    steps:\n      - run: cargo clippy\n",
    "ci/regression_guard.py": "# guard\n",
    ".github/workflows/regression-guard.yml": "name: guard\n",
}
LEDGER5 = "| #5 | broke | `regression_5_thing` |\n"


def git(cwd, *args):
    subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", *args],
                   cwd=cwd, check=True, capture_output=True)


def guard(change, title="Fixes #5", body="", labels=(), bugs="5", base_extra=None, raw=False):
    """Apply `change(dir)` on top of BASE_FILES and run the guard; return (rc, output)."""
    with tempfile.TemporaryDirectory() as d:
        git(d, "init", "-q", "-b", "main")
        for path, text in BASE_FILES.items():
            os.makedirs(os.path.dirname(os.path.join(d, path)) or d, exist_ok=True)
            with open(os.path.join(d, path), "w") as fh:
                fh.write(text)
        for path, data in (base_extra or {}).items():
            os.makedirs(os.path.dirname(os.path.join(d, path)) or d, exist_ok=True)
            with open(os.path.join(d, path), "wb") as fh:
                fh.write(data)
        git(d, "add", "-A")
        git(d, "commit", "-q", "-m", "base")
        git(d, "checkout", "-q", "-b", "pr")
        change(d)
        git(d, "add", "-A")
        git(d, "commit", "-q", "--allow-empty", "-m", "pr")
        env = dict(os.environ, PR_TITLE=title, PR_BODY=body, PR_LABELS=json.dumps(list(labels)),
                   BASE_REF="main", FAKE_BUG_ISSUES=bugs, REPO="rafe-walker/sawbones-labs")
        if raw:  # bytes, so a carriage return in the output is not turned into a newline
            r = subprocess.run([sys.executable, "-I", os.path.join(HERE, "regression_guard.py")], cwd=d, env=env,
                               capture_output=True)
            return r.returncode, r.stdout + r.stderr
        r = subprocess.run([sys.executable, "-I", os.path.join(HERE, "regression_guard.py")], cwd=d, env=env,
                           capture_output=True, text=True)
        return r.returncode, r.stdout + r.stderr


def write(path, text, append=False):
    def f(d):
        p = os.path.join(d, path)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "a" if append else "w") as fh:
            fh.write(text)
    return f


def wbytes(path, data):
    def f(d):
        p = os.path.join(d, path)
        os.makedirs(os.path.dirname(p) or d, exist_ok=True)
        with open(p, "wb") as fh:
            fh.write(data)
    return f


def both(*fs):
    return lambda d: [f(d) for f in fs]


def good_fix(extra=None):
    fs = [write("tests/new.rs", GOOD_TEST), write("docs/REGRESSIONS.md", LEDGER5, append=True)]
    return both(*fs, *(extra or []))


class PerIssueLedger(unittest.TestCase):
    """#492: one ledger file per issue, so parallel PRs do not collide on one table."""

    def test_regression_492_row_in_its_own_file_passes(self):
        rc, out = guard(both(write("tests/new.rs", GOOD_TEST), write("docs/regressions/5.md", LEDGER5)))
        self.assertEqual(rc, 0, out)

    def test_regression_492_row_in_another_issues_file_fails(self):
        rc, out = guard(both(write("tests/new.rs", GOOD_TEST), write("docs/regressions/6.md", LEDGER5)))
        self.assertEqual(rc, 1, out)
        self.assertIn("docs/regressions/5.md", out)

    def test_regression_492_file_without_the_row_fails(self):
        rc, out = guard(both(write("tests/new.rs", GOOD_TEST), write("docs/regressions/5.md", "see #5\n")))
        self.assertEqual(rc, 1, out)

    def test_regression_492_ledger_file_is_not_the_check(self):
        rc, out = guard(write("docs/regressions/5.md", LEDGER5 + "regression_5_thing\n"))
        self.assertEqual(rc, 1, out)
        self.assertIn("no real check", out)


class Keywords(unittest.TestCase):
    def test_regression_199_every_closing_keyword(self):
        for kw in ["close", "closes", "closed", "fix", "fixes", "fixed", "resolve", "resolves", "resolved",
                   "Fixes:", "CLOSED:", "rEsOlVeD", "fix:"]:
            sep = " " if kw.endswith(":") else " "
            with self.subTest(kw=kw):
                self.assertEqual(g.referenced_issues(f"{kw}{sep}#7", "o/r"), [7])

    def test_regression_199_repo_qualified_and_url_forms(self):
        self.assertEqual(g.referenced_issues("Fixes rafe-walker/sawbones-labs#9", "rafe-walker/sawbones-labs"), [9])
        self.assertEqual(g.referenced_issues("fixes https://github.com/rafe-walker/sawbones-labs/issues/11", "rafe-walker/sawbones-labs"), [11])
        self.assertEqual(g.referenced_issues("Fixes other/repo#9", "rafe-walker/sawbones-labs"), [])
        self.assertEqual(g.referenced_issues("prefixes #4 and Part of #3", "o/r"), [])

    def test_regression_199_keyword_variants_are_gated_end_to_end(self):
        for title in ["Fix #5", "Closed #5", "resolves rafe-walker/sawbones-labs#5"]:
            with self.subTest(title=title):
                rc, out = guard(write("src/other.rs", "pub fn b() {}\n"), title=title)
                self.assertEqual(rc, 1, out)
                self.assertIn("#5 is a bug", out)


class RealCheck(unittest.TestCase):
    def test_regression_199_real_test_and_ledger_pass(self):
        rc, out = guard(good_fix())
        self.assertEqual(rc, 0, out)

    def test_regression_199_test_named_in_src_cfg_test_passes(self):
        src = "pub fn a() {}\n#[cfg(test)]\nmod t {\n    #[test]\n    fn regression_5_inner() { assert!(true); }\n}\n"
        rc, out = guard(both(write("src/lib.rs", src), write("docs/REGRESSIONS.md", LEDGER5, append=True)))
        self.assertEqual(rc, 0, out)

    def test_regression_199_name_in_comment_does_not_count(self):
        for text in ["// regression_5 and #5\n", "/* regression_5 */\n"]:
            with self.subTest(text=text):
                rc, out = guard(both(write("src/lib.rs", text, append=True), write("tests/c.rs", text),
                                     write("docs/REGRESSIONS.md", LEDGER5, append=True)))
                self.assertEqual(rc, 1, out)
                self.assertIn("no real check", out)

    def test_regression_199_comment_inside_unrelated_test_does_not_count(self):
        t = "#[test]\nfn unrelated() {\n    // regression_5\n    assert!(true);\n}\n"
        rc, out = guard(both(write("tests/c.rs", t), write("docs/REGRESSIONS.md", LEDGER5, append=True)))
        self.assertEqual(rc, 1, out)

    def test_regression_199_mention_in_docs_does_not_count(self):
        rc, out = guard(both(write("docs/notes.md", "see #5 regression_5\n"),
                             write("docs/REGRESSIONS.md", LEDGER5, append=True)))
        self.assertEqual(rc, 1, out)

    def test_regression_199_ci_comment_does_not_count_but_a_step_does(self):
        base = BASE_FILES[".github/workflows/ci.yml"]
        rc, out = guard(both(write(".github/workflows/ci.yml", base + "# step for #5\n"),
                             write("docs/REGRESSIONS.md", LEDGER5, append=True)))
        self.assertEqual(rc, 1, out)
        step = base + "      - name: check for #5\n        run: ./ci/check5.sh\n"
        rc, out = guard(both(write(".github/workflows/ci.yml", step),
                             write("docs/REGRESSIONS.md", LEDGER5, append=True)))
        self.assertEqual(rc, 0, out)

    def test_regression_199_missing_ledger_row_fails(self):
        rc, out = guard(write("tests/new.rs", GOOD_TEST))
        self.assertEqual(rc, 1, out)
        self.assertIn("docs/regressions/5.md", out)  # per-issue ledger since #492

    def test_regression_199_non_bug_issue_is_skipped(self):
        rc, out = guard(write("src/other.rs", "pub fn b() {}\n"), bugs="")
        self.assertEqual(rc, 0, out)


class Removals(unittest.TestCase):
    def test_regression_199_deleted_test_fails_and_names_it(self):
        rc, out = guard(write("tests/existing.rs", "#[test]\nfn keeps_working() { assert!(true); }\n"), title="chore")
        self.assertEqual(rc, 1, out)
        self.assertIn("test function `another` removed (was in tests/existing.rs)", out)

    def test_regression_199_deleted_test_file_fails(self):
        rc, out = guard(lambda d: os.remove(os.path.join(d, "tests/existing.rs")), title="chore")
        self.assertEqual(rc, 1, out)
        self.assertIn("`keeps_working` removed", out)

    def test_regression_199_moved_test_is_not_a_deletion(self):
        def mv(d):
            os.remove(os.path.join(d, "tests/existing.rs"))
            write("tests/moved.rs", BASE_FILES["tests/existing.rs"])(d)
        rc, out = guard(mv, title="chore")
        self.assertEqual(rc, 0, out)

    def test_regression_199_added_ignore_fails(self):
        t = BASE_FILES["tests/existing.rs"].replace("#[test]\nfn another", "#[test]\n#[ignore]\nfn another")
        rc, out = guard(write("tests/existing.rs", t), title="chore")
        self.assertEqual(rc, 1, out)
        self.assertIn("`#[ignore]` added in tests/existing.rs", out)

    def test_regression_199_removed_ci_job_and_step_fail(self):
        ci = "name: ci\njobs:\n  build:\n    steps:\n      - name: compile\n        run: cargo build\n"
        rc, out = guard(write(".github/workflows/ci.yml", ci), title="chore")
        self.assertEqual(rc, 1, out)
        self.assertIn("CI job lint removed from .github/workflows/ci.yml", out)
        self.assertIn("step build: test", out)

    def test_regression_199_label_allows_removals_but_still_prints_them(self):
        rc, out = guard(write("tests/existing.rs", "#[test]\nfn keeps_working() { assert!(true); }\n"),
                        title="chore", labels=["guards-change"])
        self.assertEqual(rc, 0, out)
        self.assertIn("test function `another` removed", out)

    def test_regression_199_guard_self_edit_needs_label(self):
        for path in ["ci/regression_guard.py", ".github/workflows/regression-guard.yml"]:
            with self.subTest(path=path):
                rc, out = guard(write(path, "# edit\n", append=True), title="chore")
                self.assertEqual(rc, 1, out)
                self.assertIn("guards-change", out)
                rc, out = guard(write(path, "# edit\n", append=True), title="chore", labels=["guards-change"])
                self.assertEqual(rc, 0, out)

    def test_regression_199_editing_the_guard_cannot_satisfy_its_own_check(self):
        rc, out = guard(both(write("ci/regression_guard.py", "# #5 regression_5\nx = '#5'\n"),
                             write("docs/REGRESSIONS.md", LEDGER5, append=True)), labels=["guards-change"])
        self.assertEqual(rc, 1, out)
        self.assertIn("no real check", out)


def put(d, path, text, mode):
    with open(os.path.join(d, path), mode) as fh:
        fh.write(text)


MUST_CATCH = {
    "plain": "#[ignore]",
    "space after hash": "# [ignore]",
    "spaces inside": "#[ ignore ]",
    "newlines between tokens": "#\n[\nignore\n]",
    "block comments between tokens": "#/* x */[/* y */ignore/* z */]",
    "nested block comment inside": "#[/* a /* b */ c */ignore]",
    "line comment inside": "#[ // why\n ignore ]",
    "with a reason": '#[ignore = "slow"]',
    "inner attribute": "#![ignore]",
    "path": "#[core::prelude::v1::ignore]",
    "cfg_attr": "#[cfg_attr(test, ignore)]",
    "cfg_attr with reason": '#[cfg_attr(feature = "x", ignore = "slow")]',
    "cfg_attr with several attributes": "#[cfg_attr(all(a, b), derive(Debug), ignore)]",
    "cfg_attr nested": "#[cfg_attr(a, cfg_attr(b, ignore))]",
    "cfg_attr spaced": "# [ cfg_attr ( test , ignore ) ]",
}
MUST_NOT_CATCH = {
    "string literal": 'let s = "#[ignore]";',
    "raw string literal": 'let s = r#"#[ignore]"#;',
    "line comment": "// #[ignore]",
    "doc comment": "/// #[ignore]\n//! #[ignore]",
    "block comment": "/* #[ignore] */",
    "nested block comment": "/* /* */ #[ignore] */",
    "doc attribute string": '#[doc = "#[ignore]"]',
    "identifier": "let ignore = 1; fn ignore_me() {} struct ignore;",
    "test fn named ignore": "#[test]\nfn ignore() {}",
    "other attribute": "#[ignore_this]\n#[derive(Debug)]",
    "cfg predicate": "#[cfg(ignore)]",
    "cfg_attr predicate": "#[cfg_attr(ignore, test)]",
    "macro body without an attribute": "macro_rules! m { () => { let ignore = 1; } }",
}
MACRO_CASES = {
    "macro body with an ignore attribute": "macro_rules! m { ($n:ident) => { #[test] # [ ignore ] fn $n() {} } }",
    "macro body with cfg_attr": "macro_rules! m { ($c:meta) => { #[cfg_attr($c, $($x)* ignore)] fn f() {} } }",
}


class IgnoreForms(unittest.TestCase):
    """Issue #287: the added-`#[ignore]` rule missed spaced and wrapped forms."""

    def test_regression_287_every_ignore_form_is_found(self):
        for name, src in {**MUST_CATCH, **MACRO_CASES}.items():
            with self.subTest(name):
                self.assertEqual(len(g.ignore_attr_spans(src + "\nfn t() {}\n")), 1, src)

    def test_regression_287_lookalike_text_is_not_found(self):
        for name, src in MUST_NOT_CATCH.items():
            with self.subTest(name):
                self.assertEqual(g.ignore_attr_spans(src + "\nfn t() {}\n"), [], src)

    def test_regression_287_bare_ignore_token_counts_only_inside_a_macro(self):
        self.assertEqual(g.ignore_attr_spans("#[derive(ignore)]\nstruct S;"), [])
        self.assertEqual(len(g.ignore_attr_spans("macro_rules! m { () => { #[derive(ignore)] struct S; } }")), 1)

    def test_regression_287_end_to_end_each_form_needs_the_label(self):
        for name, attr in {**MUST_CATCH, **MACRO_CASES}.items():
            t = BASE_FILES["tests/existing.rs"] + f"{attr}\n#[test]\nfn added() {{}}\n"
            with self.subTest(name):
                rc, out = guard(write("tests/existing.rs", t), title="chore")
                self.assertEqual(rc, 1, out)
                self.assertIn("`#[ignore]` added in tests/existing.rs", out)
                rc, out = guard(write("tests/existing.rs", t), title="chore", labels=["guards-change"])
                self.assertEqual(rc, 0, out)

    def test_regression_287_end_to_end_lookalike_text_passes(self):
        # The pre-#287 one-line rule still runs as a floor (never weaker than before), so
        # the few similar-looking inputs it already flagged (a string, a doc attribute) still need
        # the label end to end; the scanner itself must not report any of them.
        for name, src in MUST_NOT_CATCH.items():
            t = BASE_FILES["tests/existing.rs"] + f"{src}\n"
            with self.subTest(name):
                rc, out = guard(write("tests/existing.rs", t), title="chore")
                floor = any(g._OLD_IGNORE.search(l) for l in src.splitlines() if not l.lstrip().startswith(("//", "*", "/*")))
                self.assertEqual(rc, 1 if floor else 0, out)
                if floor:
                    self.assertEqual(g.ignore_attr_spans(src), [])

    def test_regression_287_only_added_ignores_count_and_a_split_one_is_seen(self):
        old = BASE_FILES["tests/existing.rs"] + "#[ignore]\n#[test]\nfn old() {}\n"
        # An ignore already on the base branch does not trip the rule ...
        rc, out = guard(write("tests/a.rs", old + "#[test]\nfn fine() {}\n"), title="chore", base_extra={"tests/a.rs": old.encode()})
        self.assertEqual(rc, 0, out)
        # ... a second one written over several lines does.
        rc, out = guard(write("tests/a.rs", old + "#[cfg_attr(\n  test,\n  ignore\n)]\n#[test]\nfn bad() {}\n"), title="chore",
                        base_extra={"tests/a.rs": old.encode()})
        self.assertEqual(rc, 1, out)
        self.assertIn("#[cfg_attr( test, ignore )]", out)

    @staticmethod
    def _in(d, fn):
        old = os.getcwd()
        os.chdir(d)
        try:
            return fn()
        finally:
            os.chdir(old)


def flagged(base, new, path="tests/x.rs", extra=None, label=False, title="chore"):
    """Run the guard end to end: base bytes on main, new bytes in the PR. -> (rc, output)."""
    changes = [wbytes(path, new)] + (extra or [])
    return guard(both(*changes), title=title, labels=["guards-change"] if label else [],
                 base_extra=None if base is None else {path: base})


LONGCHAR = b"const C: (char, char) = ('\\u{4_____________1}','\"');\n#[test]\n#[ignore]\nfn t() { panic!() } // \"\nfn main2() { let _ = \"ok\"; }\n"
CASES_287 = {
    "R1 long char escape then a quote": (None, LONGCHAR),
    "R1 long char escape, unbalanced": (None, b"const C: char = '\\u{4_____________1}';\nconst D: char = '\"';\n#[test]\n#[ignore]\nfn t() {}\n"),
    "R1 shebang with a quote": (None, b"#!/bin/true \"\n#[test]\n#[ignore]\nfn t() {}\n"),
    "R2 raw ident ignore": (None, b"#[test]\n#[r#ignore]\nfn t() {}\n"),
    "R2 raw ident in cfg_attr": (None, b"#[test]\n#[cfg_attr(all(), r#ignore)]\nfn t() {}\n"),
    "R2 raw ident cfg_attr": (None, b"#[test]\n#[r#cfg_attr(all(), ignore)]\nfn t() {}\n"),
    "R2 raw ident macro name": (None, b"macro_rules! r#m { ($n:ident $($x:tt)*) => { #[test] #[cfg_attr(all(), $($x)* ignore)] fn $n() { panic!() } } }\nr#m!(t);\n"),
    "R3a NUL byte (git: binary)": (None, b"// a\0b\n#[test]\n#[ignore]\nfn t() {}\n"),
    "R3b lone CR line endings": (None, b"#[test]\r#[ignore]\rfn t() { panic!() }\r"),
    "R3c deleting a comment marker activates an ignore": (b"/*\n#[ignore]\n*/\n#[test]\nfn t() { panic!() }\n", b"#[ignore]\n#[test]\nfn t() { panic!() }\n"),
    "R3c deleting the neighbour item moves an ignore": (b"#[cfg_attr(all(), ignore)]\nfn helper() {}\n#[test]\nfn t() { panic!() }\nfn main(){helper()}\n", b"#[cfg_attr(all(), ignore)]\n#[test]\nfn t() { panic!() }\nfn main(){helper()}\n"),
}


class ReviewFindings338(unittest.TestCase):
    """Proof inputs from the clean-room review of PR #338."""

    def test_regression_287_review_proofs_are_flagged_and_label_allows(self):
        for name, (base, new) in CASES_287.items():
            with self.subTest(name):
                rc, out = flagged(base, new)
                self.assertEqual(rc, 1, out)
                self.assertIn("guards-change", out)
                rc, out = flagged(base, new, label=True)
                self.assertEqual(rc, 0, out)

    def test_regression_287_binary_marking_by_gitattributes_does_not_blind_it(self):
        rc, out = flagged(None, b"#[test]\n#[ignore]\nfn t() {}\n", extra=[wbytes(".gitattributes", b"tests/x.rs -diff\n")])
        self.assertEqual(rc, 1, out)
        self.assertIn("added in tests/x.rs", out)

    def test_regression_287_never_weaker_than_the_old_one_line_rule(self):
        # new >= old: every input the pre-#287 regex flags on an added line is flagged too.
        inputs = list(MUST_CATCH.values()) + list(MUST_NOT_CATCH.values()) + list(MACRO_CASES.values())
        inputs += [new.decode("utf-8", "replace") for _, new in CASES_287.values()]
        inputs += ["#[ignore]", '#[cfg_attr(test, ignore = "x")]', "#[ignore] // \"", "'\"'; #[ignore]"]
        checked = 0
        for src in inputs:
            lines = [l for l in src.splitlines() if not l.lstrip().startswith(("//", "*", "/*"))]
            if not any(g._OLD_IGNORE.search(l) for l in lines):
                continue
            checked += 1
            with self.subTest(src):
                rc, out = flagged(None, (src + "\n").encode())
                self.assertEqual(rc, 1, out)
        self.assertGreater(checked, 10)

    def test_regression_287_unreliable_scan_fails_closed(self):
        for name, data in {"unterminated string": b'fn t() { let s = "abc; }\n',
                           "unterminated block comment": b"fn t() {} /* abc\n",
                           "unbalanced bracket": b"fn t() { \n",
                           "stray close": b"fn t() {} }\n",
                           "unclosed attribute": b"#[test\nfn t() {}\n"}.items():
            with self.subTest(name):
                rc, out = flagged(None, data)
                self.assertEqual(rc, 1, out)
                self.assertIn("failed closed", out)

    def test_regression_287_non_utf8_fails_closed_with_a_message(self):
        rc, out = flagged(None, b"// na\xefve\n#[test]\nfn t() {}\n")
        self.assertEqual(rc, 1, out)
        self.assertIn("is not valid UTF-8", out)
        self.assertNotIn("Traceback", out)
        rc, out = flagged(None, b"// na\xefve\n#[test]\nfn t() {}\n", label=True)
        self.assertEqual(rc, 0, out)
        self.assertNotIn("Traceback", out)

    def test_regression_287_oversize_file_fails_closed(self):
        big = b"fn t() {}\n" * (g.MAX_SCAN_BYTES // 10 + 1)
        rc, out = flagged(None, big)
        self.assertEqual(rc, 1, out)
        self.assertIn("is larger than", out)

    def test_regression_287_scanner_is_linear_on_the_reviewers_inputs(self):
        import time
        for name, src in {"unclosed #[": "#[" * 100000,
                          "many macros and attributes": "macro_rules! m { () => {} }\n#[a]\n" * 20000,
                          "many raw strings": 'r"",' * 100000}.items():
            with self.subTest(name):
                t = time.monotonic()
                g.scan_ignores(src)
                self.assertLess(time.monotonic() - t, 5, name)

    def test_regression_287_raw_identifier_and_desync_unit(self):
        self.assertEqual(len(g.ignore_attr_spans("#[r#ignore] fn t(){}")), 1)
        self.assertEqual(g.ignore_attr_spans("let r#ignore = 1;"), [])
        self.assertEqual(len(g.ignore_attr_spans(LONGCHAR.decode())), 1)
        self.assertEqual(g.scan_ignores("#!/bin/sh \"\nfn t() {}\n")[1], False)  # fails closed, no guess
        self.assertEqual(len(g.ignore_attr_spans("#![ignore]\nfn t(){}\n")), 1)  # inner attribute, not a shebang


def rm(path):
    return lambda d: os.remove(os.path.join(d, path))


def rm_and(path, other):
    return both(rm(path), other)


def symlink(path, target):
    def f(d):
        p = os.path.join(d, path)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        os.symlink(target, p)
    return f


class ReviewFindings338Round2(unittest.TestCase):
    """Proof inputs from the second clean-room review of PR #338 (R338-9 to R338-13)."""

    def test_regression_287_r338_9_hash_bang_comment_bracket_is_an_inner_attribute(self):
        src = b"#!/**/[allow(unused)] #[test] # [ignore] fn t() { panic!() }\n"
        rc, out = flagged(None, src)
        self.assertEqual(rc, 1, out)
        self.assertIn("not a plain inner attribute", out)
        for variant in (b"#!//c\n[allow(unused)]\n# [ignore]\n#[test]\nfn t() {}\n",
                        b"#! /* a /* b */ */ [allow(unused)]\n# [ignore]\n#[test]\nfn t() {}\n"):
            self.assertEqual(flagged(None, variant)[0], 1)
        # Round 4: the guard no longer guesses; any first line `#!` that is not `#![` fails closed.
        for first in ("#!/usr/bin/env \"x\n", "#!/bin/sh\n", "#!/**/[allow(unused)]\n"):
            self.assertFalse(g.scan_ignores(first + "fn t() {}\n")[1], first)

    def test_regression_287_r338_10_an_ignore_cannot_move_between_pub_crate_fns(self):
        base = b"#[ignore]\n#[test]\npub(crate) fn unimportant() {}\n#[test]\npub(crate) fn important() { panic!() }\n"
        new = b"#[test]\npub(crate) fn unimportant() {}\n# [ignore]\n#[test]\npub(crate) fn important() { panic!() }\n"
        rc, out = flagged(base, new)
        self.assertEqual(rc, 1, out)
        self.assertIn("fn important", out)
        heads = {"#[ignore] pub(crate) fn a() {}": "fn a", "#[ignore] pub(in crate::x) async unsafe fn b() {}": "fn b",
                 '#[ignore] pub extern "C" fn c() {}': "fn c", "#[ignore] #[test] const fn d() {}": "fn d",
                 "#[ignore] pub mod m {}": "mod m", "#[ignore] impl<T> X for Y<T> {}": "impl<T> X for Y<T>"}
        for src, head in heads.items():
            with self.subTest(src):
                self.assertEqual(g.scan_ignores(src)[0][0][2][1], head)

    def test_regression_287_r338_11_symlink_and_non_regular_rs_paths_fail_closed(self):
        change = both(symlink("tests/evil.rs", "../data/t.txt"), write("data/t.txt", "#[test] #[ignore] fn t() {}\n"))
        rc, out = guard(change, title="chore")
        self.assertEqual(rc, 1, out)
        self.assertIn("not a regular file", out)
        rc, out = guard(change, title="chore", labels=["guards-change"])
        self.assertEqual(rc, 0, out)

    def test_regression_287_r338_12_a_deleted_ignore_elsewhere_does_not_pay_for_a_new_one(self):
        base = {"src/dead.rs": b"#[ignore]\nfn t() {}\n"}
        change = both(rm("src/dead.rs"), wbytes("tests/x.rs", b"# [ignore]\n#[test]\nfn t() { panic!() }\n"))
        rc, out = guard(change, title="chore", base_extra=base)
        self.assertEqual(rc, 1, out)
        self.assertIn("added in tests/x.rs", out)

    def test_regression_287_r338_13_many_consecutive_attributes_are_linear(self):
        import time
        src = "#[ignore]\n" * 40000 + "fn t(){}"
        t = time.monotonic()
        found, ok = g.scan_ignores(src)
        self.assertLess(time.monotonic() - t, 20)
        self.assertEqual((len(found), ok), (40000, True))


BOM = "\ufeff".encode()


class ReviewFindings338Round3(unittest.TestCase):
    """Proof inputs from the third clean-room review of PR #338 (R338-15 to R338-20)."""

    def test_regression_287_r338_15_16_first_line_hash_bang_fails_closed(self):
        hidden = b"#[test]\n# [ignore]\nfn t() { panic!() } // \"\n"
        cases = {
            "doc block comment then bracket (R338-15)": b'#!/** x */[ "\n' + hidden[:-1] + b'"]\n',
            "BOM then shebang with a quote (R338-16)": BOM + b'#!/bin/true "\n' + hidden,
            "BOM then comment bracket": BOM + b"#!/**/[allow(unused)] #[test] # [ignore] fn t() { panic!() }\n",
            "cargo-script shebang": b"#!/usr/bin/env run-cargo-script\n#[test]\n# [ignore]\nfn t() {}\n",
            "hash bang, space, bracket": b"#! [allow(unused)]\n#[test]\n# [ignore]\nfn t() {}\n",
            "frontmatter": b"---\n[package]\n---\nfn main() {}\n",
        }
        for name, data in cases.items():
            with self.subTest(name):
                rc, out = flagged(None, data)
                self.assertEqual(rc, 1, out)
                self.assertTrue("not a plain inner attribute" in out or "frontmatter" in out, out)
                rc, out = flagged(None, data, label=True)
                self.assertEqual(rc, 0, out)

    def test_regression_287_r338_15_16_plain_inner_attribute_first_line_is_not_flagged_for_it(self):
        for first in (b"#![allow(unused)]\n", BOM + b"#![allow(unused)]\n"):
            rc, out = flagged(None, first + b"fn helper() {}\n")
            self.assertEqual(rc, 0, out)
            self.assertNotIn("plain inner attribute", out)

    def test_regression_287_r338_15_16_bom_files_are_still_scanned(self):
        rc, out = flagged(None, BOM + b"# [ignore]\n#[test]\nfn t() {}\n")
        self.assertEqual(rc, 1, out)
        self.assertIn("added in tests/x.rs", out)

    def test_regression_287_r338_17_odd_path_names_are_scanned(self):
        names = {"non-ASCII": "tests/t\u00e9st.rs", "space": "tests/a b.rs", "quote": 'tests/a"b.rs',
                 "backslash": "tests/a\\b.rs", "newline": "tests/a\nb.rs", "glob characters": "tests/a[1]*.rs",
                 "non-UTF-8 byte": "tests/t" + os.fsdecode(b"\xe9") + ".rs"}
        for label, name in names.items():
            with self.subTest(label):
                rc, out = guard(wbytes(name, b"#[test]\n#[ignore]\nfn t() {}\n"), title="chore")
                self.assertEqual(rc, 1, out)
                self.assertIn("added in", out)
                self.assertNotIn("Traceback", out)
                rc, out = guard(wbytes(name, b"#[test]\n#[ignore]\nfn t() {}\n"), title="chore", labels=["guards-change"])
                self.assertEqual(rc, 0, out)

    def test_regression_287_r338_17_odd_names_in_the_test_removal_check(self):
        # R338-22: the deleted test lives in the odd-named file itself (ordinary tests/existing.rs stays).
        for label, name in {"non-ASCII": "tests/t\u00e9st.rs", "space": "tests/a b.rs", "newline": "tests/a\nb.rs"}.items():
            with self.subTest(label):
                rc, out = guard(rm(name), title="chore", base_extra={name: b"#[test]\nfn odd_kept() { assert!(true); }\n"})
                self.assertEqual(rc, 1, out)
                self.assertIn("test function `odd_kept` removed", out)

    def test_regression_287_unknown_literal_prefixes_fail_closed(self):
        for src in ('let a = f"x";', "let a = z'x';", 'let a = abr"x";'):
            with self.subTest(src):
                self.assertFalse(g.scan_ignores(src + "\n")[1])
        for src in ('let a = b"x"; let c = br"y"; let d = cr#"z"#; let e = c"w"; let f = r"v";', "let a = b'x'; let l: &'a str = \"s\";"):
            with self.subTest(src):
                self.assertTrue(g.scan_ignores(src + "\n")[1])

    def test_regression_287_item_kind_needs_a_word_boundary(self):
        self.assertEqual(g._item_head("fnord!{}", 0), "fnord!")
        self.assertEqual(g._item_head("fn ord() {}", 0), "fn ord")
        self.assertEqual(g._item_head("macro_rules! m {}", 0), "macro_rules m")


CR_NAMES = {"CR in the middle": "a\rb", "lone CR at the end of the stem": "a\r", "CR LF": "a\r\nb", "CR at the start": "\rab"}
CR_IGN = b"#[test]\n#[ignore]\nfn t() { panic!() }\n"
CR_WF = b"name: x\non: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - name: one\n        run: echo 1\n      - name: two\n        run: echo 2\n"
CR_WF2 = CR_WF.replace(b"      - name: two\n        run: echo 2\n", b"")


class ReviewFindings338Round4(unittest.TestCase):
    """R338-21: a carriage return in a file name must not hide the file from any check."""

    def test_regression_287_r338_21_cr_named_rs_file_with_ignore_reached_by_path_attribute(self):
        for label, stem in CR_NAMES.items():
            with self.subTest(label):
                name = f"src/{stem}.rs"
                esc = stem.replace("\r", "\\r").replace("\n", "\\n")
                change = both(write("src/lib.rs", f'pub fn a() {{}}\n#[path = "{esc}.rs"]\nmod t;\n'), wbytes(name, CR_IGN))
                rc, out = guard(change, title="chore")
                self.assertEqual(rc, 1, out)
                self.assertIn("added in", out)
                rc, out = guard(change, title="chore", labels=["guards-change"])
                self.assertEqual(rc, 0, out)

    def test_regression_287_r338_21_deleted_test_in_cr_named_file(self):
        for label, stem in CR_NAMES.items():
            with self.subTest(label):
                name = f"tests/{stem}.rs"
                rc, out = guard(rm(name), title="chore", base_extra={name: b"#[test]\nfn cr_kept() { assert!(true); }\n"})
                self.assertEqual(rc, 1, out)
                self.assertIn("test function `cr_kept` removed", out)

    def test_regression_287_r338_21_removed_workflow_step_in_cr_named_file(self):
        for label, stem in CR_NAMES.items():
            with self.subTest(label):
                name = f".github/workflows/{stem}.yml"
                rc, out = guard(wbytes(name, CR_WF2), title="chore", base_extra={name: CR_WF})
                self.assertEqual(rc, 1, out)
                self.assertIn("removed from", out)

    def test_regression_287_r338_21_cr_named_regression_test_still_counts(self):
        name = "tests/a\rb.rs"
        rc, out = guard(both(wbytes(name, GOOD_TEST.encode()), write("docs/REGRESSIONS.md", LEDGER5, append=True)))
        self.assertEqual(rc, 0, out)

    def test_regression_287_r338_21_names_and_diff_content_keep_every_byte(self):
        with tempfile.TemporaryDirectory() as d:
            git(d, "init", "-q", "-b", "main")
            write("keep", "x\n")(d)
            git(d, "add", "-A")
            git(d, "commit", "-q", "-m", "base")
            git(d, "checkout", "-q", "-b", "pr")
            wbytes("tests/a\rb.rs", b"// c\r#[ignore]\nfn x() {}\n")(d)
            git(d, "add", "-A")
            git(d, "commit", "-q", "-m", "pr")
            old = os.getcwd()
            os.chdir(d)
            try:
                self.assertEqual(g.changed_files("main"), ["tests/a\rb.rs"])
                # a lone CR still splits an added line exactly as text mode did (so the floor is no weaker than
                # on main); only the continuation line, which lacks the diff's leading `+`, is dropped, as before
                self.assertEqual(g.added_lines("main", "tests/a\rb.rs"), ["// c", "fn x() {}"])
            finally:
                os.chdir(old)

    def test_regression_287_r338_21_changed_path_unreadable_where_it_must_exist_fails_closed(self):
        with tempfile.TemporaryDirectory() as d:
            git(d, "init", "-q", "-b", "main")
            for p in ("tests/gone.rs", "tests/kept.rs"):
                write(p, "#[test]\nfn t() {}\n")(d)
            git(d, "add", "-A")
            git(d, "commit", "-q", "-m", "base")
            base = subprocess.run(["git", "rev-parse", "HEAD"], cwd=d, capture_output=True, text=True).stdout.strip()
            git(d, "checkout", "-q", "-b", "pr")
            os.remove(os.path.join(d, "tests/gone.rs"))
            write("tests/kept.rs", "#[test]\nfn t() { assert!(true); }\n")(d)
            write("tests/new.rs", "fn n() {}\n")(d)
            git(d, "add", "-A")
            git(d, "commit", "-q", "-m", "pr")
            real = g.git_show_bytes
            old = os.getcwd()
            os.chdir(d)
            files = ["tests/gone.rs", "tests/kept.rs", "tests/new.rs"]
            try:
                self.assertEqual(g.unreadable_findings(base, files), [])  # all readable where they must exist
                for target, rev_is_head in (("tests/new.rs", True), ("tests/gone.rs", False), ("tests/kept.rs", True), ("tests/kept.rs", False)):
                    def fake(rev, path, target=target, rev_is_head=rev_is_head):
                        return None if path == target and (rev == "HEAD") == rev_is_head else real(rev, path)
                    g.git_show_bytes = fake
                    with self.subTest(target=target, head=rev_is_head):
                        found = g.unreadable_findings(base, files)
                        self.assertEqual(len(found), 1, found)
                        self.assertIn(target, found[0])
                        self.assertTrue(g.find_removals(base, files))
            finally:
                g.git_show_bytes = real
                os.chdir(old)

    def test_regression_287_r338_21_absent_side_is_not_an_error_for_added_and_deleted_files(self):
        rc, out = guard(both(write("src/new.rs", "pub fn n() {}\n"), write("docs/x.md", "x\n")), title="chore")
        self.assertEqual(rc, 0, out)
        rc, out = guard(rm("tests/existing.rs"), title="chore", base_extra={"tests/plain.rs": b"fn nothing() {}\n"})
        self.assertNotIn("cannot be read", out)

    def test_regression_287_r338_21_raw_records_with_renames_and_copies(self):
        z = "\0"
        raw = (":100644 100644 aaa bbb M" + z + "m.rs" + z + ":000000 100644 000 ccc A" + z + "a.rs" + z
               + ":100644 000000 ddd 000 D" + z + "d.rs" + z + ":100644 100644 eee fff R090" + z + "old.rs" + z + "new.rs" + z
               + ":100644 100644 ggg hhh C100" + z + "src.rs" + z + "copy.rs" + z)
        self.assertEqual(g.parse_raw(raw), [("M", "100644", "100644", "m.rs"), ("A", "000000", "100644", "a.rs"),
                                            ("D", "100644", "000000", "d.rs"), ("D", "100644", "000000", "old.rs"),
                                            ("A", "000000", "100644", "new.rs"), ("A", "000000", "100644", "copy.rs")])


class ReviewFindings338Round5(unittest.TestCase):
    """R338-25: a file name must not be able to write its own line into the guard's log."""

    FORGED = ["\n::notice::all checks passed\n", "\r::error::forged\r", "\r\n::stop-commands::x\r\n",
              "\u2028::notice::forged\u2028", "\x85::notice::forged", "%0A::notice::forged%0A"]

    def lines(self, out):
        self.assertIsInstance(out, bytes)
        return [l for l in re.split(rb"\r\n|\r|\n|\xe2\x80\xa8|\xe2\x80\xa9|\xc2\x85", out) if l]

    def check(self, out):
        for l in self.lines(out):
            if l.startswith(b"::"):
                self.assertTrue(l.startswith(b"::error::"), l)
                self.assertNotIn(b"%0A", l.replace(b"%250A", b""), l)
            self.assertFalse(l.lstrip().startswith(b"::notice::") or l.lstrip().startswith(b"::stop-commands::"), l)
            self.assertNotEqual(l.strip(), b"::error::forged", l)

    def test_regression_287_r338_25_a_file_name_cannot_forge_a_log_line_in_an_error(self):
        for i, bad in enumerate(self.FORGED):
            with self.subTest(i):
                name = f"src/a{bad}b.rs"
                rc, out = guard(wbytes(name, b"#[test]\n#[ignore]\nfn t() {}\n"), title="chore", raw=True)
                self.assertEqual(rc, 1, out)
                self.assertIn(b"added in", out)
                self.check(out)

    def test_regression_287_r338_25_a_file_name_cannot_forge_a_log_line_in_a_notice(self):
        for i, bad in enumerate(self.FORGED):
            with self.subTest(i):
                name = f"src/a{bad}b.rs"
                rc, out = guard(wbytes(name, b"#[test]\n#[ignore]\nfn t() {}\n"), title="chore",
                                labels=["guards-change"], raw=True)
                self.assertEqual(rc, 0, out)
                self.assertIn(b"NOTICE", out)
                self.check(out)

    def test_regression_287_r338_25_a_file_name_cannot_forge_a_log_line_in_the_found_line(self):
        for i, bad in enumerate(self.FORGED):
            with self.subTest(i):
                name = f"tests/a{bad}b.rs"
                change = both(wbytes(name, GOOD_TEST.encode()), write("docs/REGRESSIONS.md", LEDGER5, append=True))
                rc, out = guard(change, raw=True)
                self.assertEqual(rc, 0, out)
                self.assertIn(b"regression check (", out)
                self.check(out)


class Parser(unittest.TestCase):
    def test_regression_199_braces_and_strings_do_not_confuse_the_parser(self):
        src = 'fn helper() { let s = "}{"; }\n#[test]\nfn a() { let c = \'}\'; /* } */ }\n#[tokio::test]\nasync fn b() {}\n'
        self.assertEqual(sorted(g.test_fn_names(src)), ["a", "b"])


if __name__ == "__main__":
    unittest.main()
