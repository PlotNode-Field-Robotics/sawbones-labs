#!/usr/bin/env python3
"""Regression guard: a bug fix must add a real check, and checks must not shrink.

For every issue the PR closes (any GitHub closing keyword in the title or body)
that is labelled `bug`, the diff must:
  1. add or change a Rust test function (a `#[test]` fn, or any fn in a file
     under `tests/`) whose name or comment-free body contains `regression_<N>`,
     or add a non-comment line naming `#<N>` or `regression_<N>` in a CI
     workflow or a script under `ci/`; a comment alone does not count, and
  2. add a row `| #<N> |` to docs/REGRESSIONS.md.

Independently of any issue, the PR fails unless it carries the label
`guards-change` when it:
  - deletes or renames away a Rust test function,
  - adds an ignore attribute: `#[ignore]` in the spellings the scanner reads (whitespace
    and comments between tokens, `cfg_attr(.., ignore)`, raw identifiers, a bare `ignore`
    attribute token in a `macro_rules!` body), moves one onto another item, or
    changes a file it cannot read reliably. CONTRIBUTING.md lists what it does not see,
  - removes a CI job or step from a workflow,
  - edits this script or its workflow.

Inputs (environment): PR_TITLE, PR_BODY, PR_LABELS (JSON array of label names),
BASE_REF (git ref to diff against), REPO and GH_TOKEN (for `gh api`). For local
testing set FAKE_BUG_ISSUES to a comma-separated list of issue numbers to treat
as bugs instead of calling gh.
"""
import collections
import json
import os
import re
import subprocess
import sys

GUARD_LABEL = "guards-change"
LEDGER = "docs/REGRESSIONS.md"
GUARD_FILES = {"ci/regression_guard.py", ".github/workflows/regression-guard.yml"}
CI_PATH = re.compile(r"^\.github/workflows/|^ci/")
TESTS_DIR = re.compile(r"(^|/)tests/")

CLOSING = r"(?:close[sd]?|fix(?:e[sd])?|resolve[sd]?)"


def run(*cmd):
    return subprocess.run(cmd, check=True, capture_output=True, encoding="utf-8", errors="replace").stdout


def referenced_issues(text, repo=None):
    """Issue numbers of `repo` closed by `text`, for every closing keyword."""
    repo = (repo or os.environ.get("REPO") or "rafe-walker/sawbones-labs").lower()
    found = set()
    ref = rf"(?:(?P<repo>[\w.-]+/[\w.-]+))?#(?P<n>\d+)\b"
    url = rf"https://github\.com/(?P<urepo>[\w.-]+/[\w.-]+)/issues/(?P<un>\d+)\b"
    pattern = re.compile(rf"(?<![\w-]){CLOSING}\b:?\s+(?:{ref}|{url})", re.IGNORECASE)
    for m in pattern.finditer(text):
        if m.group("n"):
            if m.group("repo") is None or m.group("repo").lower() == repo:
                found.add(int(m.group("n")))
        elif m.group("urepo").lower() == repo:
            found.add(int(m.group("un")))
    return sorted(found)


def is_bug(n):
    fake = os.environ.get("FAKE_BUG_ISSUES")
    if fake is not None:
        return str(n) in {s.strip() for s in fake.split(",")}
    out = run("gh", "api", f"repos/{os.environ['REPO']}/issues/{n}", "--jq", "[.labels[].name] | join(\",\")")
    return "bug" in out.strip().split(",")


def git_show(rev, path):
    r = subprocess.run(["git", "show", f"{rev}:{path}"], capture_output=True)
    return r.stdout.decode("utf-8", errors="replace") if r.returncode == 0 else None


def changed_files(base):
    return [f for f in run("git", "diff", "--name-only", "--no-renames", f"{base}...HEAD").splitlines() if f]


def added_lines(base, path):
    diff = run("git", "diff", "--text", "-U0", "--no-renames", f"{base}...HEAD", "--", path)
    return [l[1:] for l in diff.splitlines() if l.startswith("+") and not l.startswith("+++")]


# ---------------------------------------------------------------- Rust parsing

_TOKEN = re.compile(r'//[^\n]*|/\*.*?\*/|r(#*)".*?"\1|"(?:\\.|[^"\\])*"|\'(?:\\.[^\']*|[^\\\'])\'', re.DOTALL)


def _blank(m, keep_strings):
    s = m.group(0)
    if s.startswith("/"):
        return re.sub(r"[^\n]", " ", s)
    return s if keep_strings else re.sub(r"[^\n]", "_", s)


def rust_views(src):
    """Two same-length views of `src`: (code with comments blanked,
    code with comments and string contents blanked)."""
    return (_TOKEN.sub(lambda m: _blank(m, True), src), _TOKEN.sub(lambda m: _blank(m, False), src))


_FN = re.compile(r"((?:#\[[^\]]*\]\s*)*)(?:pub(?:\([^)]*\))?\s+)?(?:async\s+|const\s+|unsafe\s+)*fn\s+(\w+)")
_TEST_ATTR = re.compile(r"#\[\s*(?:[\w]+::)*test\b")


def rust_fns(src, in_tests_dir=False):
    """Return {name: (is_test, comment-free body text)} for the fns in `src`."""
    code, skeleton = rust_views(src)
    out = {}
    for m in _FN.finditer(skeleton):
        start = m.start()
        brace = skeleton.find("{", m.end())
        semi = skeleton.find(";", m.end())
        if brace == -1 or (semi != -1 and semi < brace):
            continue
        depth, i = 0, brace
        while i < len(skeleton):
            c = skeleton[i]
            depth += c == "{"
            depth -= c == "}"
            i += 1
            if depth == 0:
                break
        is_test = bool(_TEST_ATTR.search(m.group(1)))
        out[m.group(2)] = (is_test, " ".join(code[start:i].split()), in_tests_dir or is_test)
    return out


def test_fn_names(src, in_tests_dir=False):
    return [n for n, (is_test, _, _) in rust_fns(src, in_tests_dir).items() if is_test]


# ---------------------------------------------------- `ignore` attribute detection
# (issue #287) The scanner reads each changed `.rs` file as a whole, in base and
# in HEAD, never through diff line numbers. See "Known limits" in CONTRIBUTING.md.

MAX_SCAN_BYTES = 4 * 1024 * 1024  # a changed .rs file above this fails closed
_OLD_IGNORE = re.compile(r"#\[\s*ignore\b|cfg_attr\([^\]]*\bignore\b")  # the pre-#287 rule, kept as a floor
_RAW_STR = re.compile(r'r(#*)"')
_RAW_IDENT = re.compile(r"r#[A-Za-z_]")
_IDENT_CH = re.compile(r"[A-Za-z0-9_]")


def _is_ident(src, k):
    return k >= 0 and bool(_IDENT_CH.match(src[k]))


def _raw_string_start(src, i):
    """src[i] is `r`: does a raw string literal (`r"`, `r#"`, `br#"`, `cr"`) start here?"""
    before = i - 1
    if before >= 0 and src[before] in "bc":
        before -= 1
    return not _is_ident(src, before) and bool(_RAW_STR.match(src, i))


def blank_rust(src):
    """(blanked, ok). Comments (nested block comments too) become spaces; contents of
    string, raw string and char literals become `_`; raw identifiers `r#x` lose their
    `r#`; a first-line `#!` shebang is blanked. Same length, newlines kept (a lone CR is
    ordinary whitespace, as in rustc). `ok` is False when the scan ended inside a string,
    comment or char literal or met a char escape it could not close: the caller must fail
    closed then."""
    out = list(src)
    n = len(src)
    ok = True
    i = 0

    def fill(a, b, ch):
        for k in range(a, min(b, n)):
            if out[k] != "\n":
                out[k] = ch

    if src.startswith("#!") and not re.match(r"#!\s*\[", src):
        j = src.find("\n")
        j = n if j == -1 else j
        fill(0, j, " ")
        i = j
    while i < n:
        c = src[i]
        if c == "/" and src.startswith("//", i):
            j = src.find("\n", i)
            j = n if j == -1 else j
            fill(i, j, " ")
            i = j
        elif c == "/" and src.startswith("/*", i):
            depth, j = 1, i + 2
            while j < n and depth:
                if src.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif src.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            if depth:
                ok = False
            fill(i, j, " ")
            i = j
        elif c == "r" and _raw_string_start(src, i):
            m = _RAW_STR.match(src, i)
            close = '"' + m.group(1)
            j = src.find(close, m.end())
            if j == -1:
                ok = False
                j = n
            fill(m.end(), j, "_")
            i = j + len(close)
        elif c == "r" and not _is_ident(src, i - 1) and _RAW_IDENT.match(src, i):
            out[i] = out[i + 1] = " "
            i += 2
        elif c == '"':
            j = i + 1
            while j < n and src[j] != '"':
                j += 2 if src[j] == "\\" else 1
            if j >= n:
                ok = False
            fill(i + 1, j, "_")
            i = j + 1
        elif c == "'":
            if i + 1 < n and src[i + 1] == "\\":
                j = src.find("'", i + 3)  # any escape, `\u{..}` of any length
                if j == -1:
                    ok = False
                    i += 1
                else:
                    fill(i + 1, j, "_")
                    i = j + 1
            elif i + 2 < n and src[i + 2] == "'" and src[i + 1] not in "'\n":
                out[i + 1] = "_"
                i += 3
            else:
                i += 1  # a lifetime
        else:
            i += 1
    return "".join(out), ok


def _split_top(s):
    parts, depth, cur = [], 0, []
    for ch in s:
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            depth -= 1
        if ch == "," and depth == 0:
            parts.append("".join(cur))
            cur = []
        else:
            cur.append(ch)
    parts.append("".join(cur))
    return parts


_IGNORE_HEAD = re.compile(r"(?:::)?\s*(?:\w+\s*::\s*)*ignore\b(?!\s*::)")
_CFG_ATTR = re.compile(r"(?:::)?\s*(?:\w+\s*::\s*)*cfg_attr\s*\((.*)\)\s*$", re.DOTALL)
_BARE_IGNORE = re.compile(r"(?<![\w$])ignore\b")
_MACRO = re.compile(r"\bmacro_rules\s*!\s*\w+\s*([{(\[])")
_ATTR_OPEN = re.compile(r"#\s*(?:!\s*)?\[")
_BRACKET = re.compile(r"[()\[\]{}]")
_PAIR = {")": "(", "]": "[", "}": "{"}


def is_ignore_attr(body, in_macro=False):
    """True if the text inside `#[ ... ]` (comments already blanked) disables a test:
    `ignore`, `ignore = ".."`, a path ending in `ignore`, or `cfg_attr(<predicate>, ..)`
    with any later argument that is itself such an attribute (nested too).
    Inside a `macro_rules!` body any bare `ignore` token in the brackets counts."""
    body = body.strip()
    if _IGNORE_HEAD.match(body):
        return True
    m = _CFG_ATTR.match(body)
    if m and any(is_ignore_attr(p, in_macro) for p in _split_top(m.group(1))[1:]):
        return True
    return bool(in_macro and _BARE_IGNORE.search(body))


def scan_ignores(src):
    """([(start, end, key)], ok): every ignore attribute in `src`; key is the
    whitespace-free attribute text plus the head of the item it attaches to
    (later attributes skipped, text up to the first `{`, `;` or `(`).
    `ok` False: the file could not be read reliably, fail closed. Linear time."""
    text, ok = blank_rust(src)
    match, stack = {}, []
    for m in _BRACKET.finditer(text):
        ch = m.group()
        if ch in "([{":
            stack.append((ch, m.start()))
        elif stack and stack[-1][0] == _PAIR[ch]:
            match[stack.pop()[1]] = m.start()
        else:
            ok = False
    if stack:
        ok = False
    diff = {}
    for m in _MACRO.finditer(text):
        a = m.end() - 1
        e = match.get(a, len(text))
        diff[a] = diff.get(a, 0) + 1
        diff[e] = diff.get(e, 0) - 1
    marks = sorted(diff)
    found, depth, k = [], 0, 0
    for m in _ATTR_OPEN.finditer(text):
        while k < len(marks) and marks[k] <= m.start():
            depth += diff[marks[k]]
            k += 1
        close = match.get(m.end() - 1)
        if close is None:
            continue
        b = close + 1
        if not is_ignore_attr(text[m.end():close], depth > 0):
            continue
        pos = b
        while True:
            w = _skip_ws(text, pos)
            if text.startswith("#", w):
                o = _ATTR_OPEN.match(text, w)
                c2 = match.get(o.end() - 1) if o else None
                if c2 is not None:
                    pos = c2 + 1
                    continue
            break
        head = " ".join(re.split(r"[{;(]", text[w:w + 400], maxsplit=1)[0].split())[:80]
        found.append((m.start(), b, ("".join(text[m.start():b].split()), head)))
    return found, ok


def _skip_ws(text, i):
    while i < len(text) and text[i].isspace():
        i += 1
    return i


def ignore_attr_spans(src):
    """[(start, end)] of every ignore attribute in `src` (see scan_ignores)."""
    return [(a, b) for a, b, _ in scan_ignores(src)[0]]


def git_show_bytes(rev, path):
    r = subprocess.run(["git", "show", f"{rev}:{path}"], capture_output=True)
    return r.stdout if r.returncode == 0 else None


def _scan_file(rev, path):
    """(Counter of keys, {key: text}, problem or None) for `path` at `rev`."""
    raw = git_show_bytes(rev, path)
    if raw is None:
        return collections.Counter(), {}, None
    if len(raw) > MAX_SCAN_BYTES:
        return collections.Counter(), {}, f"is larger than {MAX_SCAN_BYTES} bytes"
    try:
        src = raw.decode("utf-8")
    except UnicodeDecodeError:
        return collections.Counter(), {}, "is not valid UTF-8"
    found, ok = scan_ignores(src)
    if not ok:
        return collections.Counter(), {}, "could not be read reliably (unbalanced brackets, or an unterminated string, comment or char literal)"
    return (collections.Counter(k for _, _, k in found),
            {k: " ".join(src[a:b].split()) for a, b, k in found}, None)


def ignore_findings(base_rev, files):
    """Messages for every ignore attribute the PR adds, or cannot be shown not to add.
    Per file the ignore attributes of base and HEAD are compared as a multiset of
    (attribute, item it attaches to) summed over all changed `.rs` files, so a moved
    file, a deleted comment marker or a deleted neighbouring item is seen, and no diff
    line number is used. The pre-#287 one-line rule also still runs on added lines."""
    rs = [f for f in files if f.endswith(".rs")]
    out, before, after, text = [], collections.Counter(), collections.Counter(), {}
    for f in rs:
        for rev, tally in ((base_rev, before), ("HEAD", after)):
            c, t, problem = _scan_file(rev, f)
            if problem:
                out.append(f"`#[ignore]` scan of {f} ({rev[:8] if rev != 'HEAD' else 'HEAD'}) failed closed: the file {problem}")
            tally.update(c)
            if rev == "HEAD":
                text.update({k: (f, v) for k, v in t.items()})
    for key, n in sorted((after - before).items()):
        f, t = text[key]
        out.append(f"`#[ignore]` added in {f}: {t} (attached to `{key[1]}`)")
    for f in rs:
        for l in non_comment(added_lines(base_rev, f), ("//", "*", "/*")):
            if _OLD_IGNORE.search(l):
                out.append(f"`#[ignore]` added in {f}: {l.strip()}")
    return out


# ------------------------------------------------------------- workflow parsing


def workflow_items(text):
    """Job ids and step identities of a workflow, by indentation (no YAML lib)."""
    items = set()
    in_jobs = False
    job = None
    for line in text.splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        if re.match(r"^\S", line):
            in_jobs = line.startswith("jobs:")
            job = None
            continue
        if not in_jobs:
            continue
        m = re.match(r"^  ([\w-]+):\s*$", line)
        if m:
            job = m.group(1)
            items.add(f"job {job}")
            continue
        m = re.match(r"^\s+-\s+(?:name|uses|run):\s*(.*?)\s*$", line)
        if m and job:
            ident = re.sub(r"\s+#.*$", "", m.group(1))[:100]
            items.add(f"step {job}: {ident}")
    return items


def non_comment(lines, prefixes=("#", "//")):
    return [l for l in lines if l.strip() and not l.lstrip().startswith(prefixes)]


# ------------------------------------------------------------------ the checks


def find_removals(base_rev, files):
    """What the PR removes: lists of strings describing each removal."""
    removed = []
    for f in files:
        if f.startswith(".github/workflows/") and f.endswith((".yml", ".yaml")):
            before, after = git_show(base_rev, f), git_show("HEAD", f)
            lost = workflow_items(before or "") - workflow_items(after or "")
            for item in sorted(lost):
                removed.append(f"CI {item} removed from {f}")
    # Test fns compare by name across all changed Rust files so that a move
    # between files is not a deletion.
    b, h = collections.Counter(), collections.Counter()
    where = {}
    for f in files:
        if not f.endswith(".rs"):
            continue
        for rev, c in ((base_rev, b), ("HEAD", h)):
            src = git_show(rev, f)
            if src is None:
                continue
            for n in test_fn_names(src, bool(TESTS_DIR.search(f))):
                c[n] += 1
                if rev == base_rev:
                    where.setdefault(n, f)
    for n in sorted((b - h).elements()):
        removed.append(f"test function `{n}` removed (was in {where[n]})")
    removed.extend(ignore_findings(base_rev, files))
    return removed


def has_real_check(n, base_rev, files):
    """A changed Rust test fn naming regression_<n>, or a CI step/script naming it."""
    needle = re.compile(rf"regression_{n}(?![0-9])")
    for f in files:
        if f == LEDGER or f in GUARD_FILES:
            continue
        if f.endswith(".rs"):
            head = git_show("HEAD", f)
            if head is None:
                continue
            base = git_show(base_rev, f)
            tests_dir = bool(TESTS_DIR.search(f))
            before = rust_fns(base, tests_dir) if base else {}
            for name, (is_test, body, counts) in rust_fns(head, tests_dir).items():
                if not counts or before.get(name, (None, None))[1] == body:
                    continue
                if needle.search(name) or needle.search(body):
                    return f"{f}::{name}"
        elif CI_PATH.search(f):
            ref = re.compile(rf"(#{n}(?![0-9])|regression_{n}(?![0-9]))")
            if any(ref.search(l) for l in non_comment(added_lines(base_rev, f))):
                return f
    return None


def main():
    base = os.environ.get("BASE_REF", "origin/main")
    base_rev = run("git", "merge-base", base, "HEAD").strip()
    labels = set(json.loads(os.environ.get("PR_LABELS") or "[]"))
    text = f"{os.environ.get('PR_TITLE', '')}\n{os.environ.get('PR_BODY', '')}"
    files = changed_files(base)
    errors = []

    guard_edits = sorted(GUARD_FILES & set(files))
    removals = find_removals(base_rev, files)
    if (guard_edits or removals) and GUARD_LABEL not in labels:
        for f in guard_edits:
            errors.append(f"{f} is changed: the PR needs the `{GUARD_LABEL}` label and the clean-room reviewer.")
        for r in removals:
            errors.append(f"{r}: the PR needs the `{GUARD_LABEL}` label.")
    elif guard_edits or removals:
        for item in guard_edits + removals:
            print(f"NOTICE (allowed by `{GUARD_LABEL}`): {item}")

    issues = referenced_issues(text)
    if not issues:
        print("No closing keyword for an issue of this repo: no regression check needed.")
    for n in issues:
        if not is_bug(n):
            print(f"#{n} is not labelled bug: skipped.")
            continue
        found = has_real_check(n, base_rev, files)
        ledger_ok = LEDGER in files and any(re.match(rf"\|\s*#{n}\s*\|", l) for l in added_lines(base_rev, LEDGER))
        if not found:
            errors.append(f"#{n} is a bug, but the diff adds no real check for it: add a Rust test fn (#[test], or any fn under tests/) whose name or body contains `regression_{n}`, or a CI step or ci/ script naming #{n}. A comment does not count.")
        if not ledger_ok:
            errors.append(f"#{n} is a bug, but the diff adds no row for it to {LEDGER}. Add a row starting `| #{n} |`.")
        if found and ledger_ok:
            print(f"#{n}: regression check ({found}) and ledger row found.")
    if errors:
        for e in errors:
            print(f"::error::{e}")
        print("Every bug becomes a check, and checks do not shrink silently. See CONTRIBUTING.md.")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
