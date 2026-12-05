#!/usr/bin/env python3
"""Regression guard: a bug fix must add a real check, and checks must not shrink.

For every issue the PR closes (any GitHub closing keyword in the title or body)
that is labelled `bug`, the diff must:
  1. add or change a Rust test function (a `#[test]` fn, or any fn in a file
     under `tests/`) whose name or comment-free body contains `regression_<N>`,
     or add a non-comment line naming `#<N>` or `regression_<N>` in a CI
     workflow or a script under `ci/`; a comment alone does not count, and
  2. add a row `| #<N> |` to docs/regressions/<N>.md (one file per issue, so
     parallel PRs never append to the same lines; #492). A row added to the
     frozen legacy table docs/REGRESSIONS.md is still accepted.

Independently of any issue, the PR fails unless it carries the label
`guards-change` when it:
  - deletes or renames away a Rust test function,
  - adds an ignore attribute: `#[ignore]` in the spellings the scanner reads (whitespace
    and comments between tokens, `cfg_attr(.., ignore)`, raw identifiers, a bare `ignore`
    attribute token in a `macro_rules!` body), moves one onto another item, or
    changes a file it cannot read reliably or does not guess about (a first line `#!`
    that is not `#![`, frontmatter, unknown literal prefixes, symlinks, odd encodings).
    File names come from `git ... -z`, never from quoted output. CONTRIBUTING.md lists
    what it does not see,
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
LEDGER_DIR = "docs/regressions/"


def ledger_file(n):
    """The per-issue ledger file for issue n (#492)."""
    return f"{LEDGER_DIR}{n}.md"
GUARD_FILES = {"ci/regression_guard.py", ".github/workflows/regression-guard.yml"}
CI_PATH = re.compile(r"^\.github/workflows/|^ci/")
TESTS_DIR = re.compile(r"(^|/)tests/")

CLOSING = r"(?:close[sd]?|fix(?:e[sd])?|resolve[sd]?)"


def run(*cmd):
    """Output of a command as text. Read as bytes and decoded afterwards, so no newline
    translation happens: a carriage return reaches the caller as a carriage return."""
    return subprocess.run(cmd, check=True, capture_output=True).stdout.decode("utf-8", errors="replace")


def run_paths(*cmd):
    """Output of a git command that lists paths, as text that round-trips any byte in a
    name (surrogateescape), to be split on NUL. Never parse quoted path output. Read as
    bytes: text mode would turn a carriage return in a name into a newline (R338-21)."""
    return subprocess.run(cmd, check=True, capture_output=True).stdout.decode("utf-8", errors="surrogateescape")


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


def parse_raw(raw):
    """Parse `git diff --raw -z --no-abbrev` output into [(status letter, old mode, new mode, path)],
    one entry per path with the side it must exist on given by the letter: `A` only at HEAD,
    `D` only at the base, anything else at both. A rename (`R`) is a `D` of the old path and an
    `A` of the new one; a copy (`C`) is an `A` of the new path (the source is unchanged)."""
    parts = raw.split("\0")
    out, i = [], 0
    while i < len(parts) and parts[i].startswith(":"):
        fields = parts[i].split()
        old_mode, new_mode, status = fields[0][1:], fields[1], fields[4][0]
        if status in "RC":
            src, dst = parts[i + 1], parts[i + 2]
            i += 3
            if status == "R":
                out.append(("D", old_mode, "000000", src))
            out.append(("A", "000000", new_mode, dst))
        else:
            out.append((status, old_mode, new_mode, parts[i + 1]))
            i += 2
    return out


def file_changes(base_rev):
    """[(status, old mode, new mode, path)] for every path the PR changes. Names are read
    from NUL-separated output as bytes, so no byte of a name is altered."""
    return parse_raw(run_paths("git", "diff", "--raw", "-z", "--no-abbrev", "--no-renames", f"{base_rev}...HEAD"))


def changed_files(base):
    return [path for _, _, _, path in file_changes(base)]


_LINE_END = re.compile(r"\r\n|\r|\n")  # what text-mode reading used to split on; kept so the floor is not weaker


def added_lines(base, path):
    diff = run("git", "--literal-pathspecs", "diff", "--text", "-U0", "--no-renames", f"{base}...HEAD", "--", path)
    return [l[1:] for l in _LINE_END.split(diff) if l.startswith("+") and not l.startswith("+++")]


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


FIRST_LINE_HASH_BANG = "has a first line starting with #! that is not a plain inner attribute (#![...]); the guard does not guess whether the compiler treats it as a shebang"
FIRST_LINE_FRONTMATTER = "starts with `---` (cargo-script frontmatter); the guard does not read it"


def _first_line_problem(src):
    """Why the first line of `src` (BOM already dropped) cannot be read reliably, or None."""
    if src.startswith("#!") and not src.startswith("#!["):
        return FIRST_LINE_HASH_BANG
    if src.startswith("---"):
        return FIRST_LINE_FRONTMATTER
    return None


def _prefix_token(src, i):
    """The identifier characters that end directly before src[i]."""
    j = i
    while j > 0 and _IDENT_CH.match(src[j - 1]):
        j -= 1
    return src[j:i]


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

    if src.startswith("\ufeff"):  # rustc drops a leading BOM first
        rest, rest_ok = blank_rust(src[1:])
        return " " + rest, rest_ok
    if _first_line_problem(src):
        ok = False  # no guessing whether rustc reads `#!..` as a shebang: fail closed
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
            if _prefix_token(src, i) not in ("", "b", "c", "br", "cr", "r"):
                ok = False  # an unknown literal prefix: do not guess how rustc reads it
            j = i + 1
            while j < n and src[j] != '"':
                j += 2 if src[j] == "\\" else 1
            if j >= n:
                ok = False
            fill(i + 1, j, "_")
            i = j + 1
        elif c == "'":
            if _prefix_token(src, i) not in ("", "b"):
                ok = False  # an identifier glued to a quote: do not guess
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
    (later attributes, visibility and modifiers skipped; kind and name).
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
    attrs = []  # (start, end) of every attribute, in order
    for m in _ATTR_OPEN.finditer(text):
        close = match.get(m.end() - 1)
        if close is not None:
            attrs.append((m.start(), close + 1, m.end(), close))
    nxt = {}  # attribute start -> where the item it decorates starts (later attributes skipped)
    ends = {a0: e for a0, e, _, _ in attrs}
    for a0, e, _, _ in reversed(attrs):
        w = _skip_ws(text, e)
        nxt[a0] = nxt[w] if w in nxt else w
    found, depth, k = [], 0, 0
    for a0, b, o, close in attrs:
        while k < len(marks) and marks[k] <= a0:
            depth += diff[marks[k]]
            k += 1
        if not is_ignore_attr(text[o:close], depth > 0):
            continue
        found.append((a0, b, ("".join(text[a0:b].split()), _item_head(text, nxt[a0]))))
    return found, ok


_VIS_MODS = re.compile(r'(?:pub\s*(?:\([^)]*\))?\s*|(?:const|async|unsafe|default|safe)\s+|extern\s*(?:"_*"\s*)?)*')
_ITEM = re.compile(r"(?:(fn|struct|enum|union|mod|trait|static|const|type|use|macro|extern\s+crate)\b|(macro_rules)\s*!)\s*(\w+)?")


def _item_head(text, pos):
    """`kind name` of the item starting at `pos`, after visibility (`pub(crate)`) and
    modifiers (`async`, `unsafe`, `extern "C"`, ...); otherwise the text up to the
    first `{` or `;` (an `impl` block, for example)."""
    chunk = text[pos:pos + 400]
    rest = chunk[_VIS_MODS.match(chunk).end():]
    im = _ITEM.match(rest)
    if im:
        kind = "".join((im.group(1) or im.group(2)).split())
        return (kind + " " + (im.group(3) or "")).strip()
    return " ".join(re.split(r"[{;]", rest, maxsplit=1)[0].split())[:120]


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
    src = src.removeprefix("\ufeff")
    why = _first_line_problem(src)
    if why:
        return collections.Counter(), {}, why
    found, ok = scan_ignores(src)
    if not ok:
        return collections.Counter(), {}, "could not be read reliably (unbalanced brackets, an unterminated string, comment or char literal, or an unknown literal prefix)"
    return (collections.Counter(k for _, _, k in found),
            {k: " ".join(src[a:b].split()) for a, b, k in found}, None)


def file_modes(base_rev):
    """{path: (old mode, new mode)} of every file the PR changes (`000000` = absent)."""
    return {path: (old, new) for _, old, new, path in file_changes(base_rev)}


_REGULAR = {"100644", "100755", "000000"}


def ignore_findings(base_rev, files):
    """Messages for every ignore attribute the PR adds, or cannot be shown not to add.
    For each changed `.rs` file the ignore attributes of base and HEAD are compared as a
    multiset of (attribute, kind and name of the item it attaches to); a file whose count
    for a key grows is reported, and the files are not pooled (a file moved or renamed
    counts as an addition). No diff line number is used. A changed `.rs` path that is not
    a regular file (symlink, submodule) fails closed. The pre-#287 one-line rule also
    still runs on added lines."""
    rs = [f for f in files if f.endswith(".rs")]
    out = []
    modes = file_modes(base_rev)
    for f in rs:
        old, new = modes.get(f, ("000000", "000000"))
        if old not in _REGULAR or new not in _REGULAR:
            out.append(f"`#[ignore]` scan of {f} failed closed: the path is not a regular file (mode {old} -> {new}), so its contents are not read")
    for f in rs:
        tallies = {}
        for rev in (base_rev, "HEAD"):
            c, t, problem = _scan_file(rev, f)
            if problem:
                out.append(f"`#[ignore]` scan of {f} ({'HEAD' if rev == 'HEAD' else rev[:8]}) failed closed: the file {problem}")
            tallies[rev] = (c, t)
        before, after = tallies[base_rev][0], tallies["HEAD"][0]
        for key, n in sorted((after - before).items()):
            out.append(f"`#[ignore]` added in {f}: {tallies['HEAD'][1][key]} (attached to `{key[1]}`)")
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


def unreadable_findings(base_rev, files):
    """Fail closed (R338-21): a changed `.rs` or workflow path that git says exists at a revision
    but cannot be read there is reported, never treated as absent. The status letter says which
    side must exist: added -> HEAD, deleted -> base, anything else -> both."""
    status = {path: st for st, _, _, path in file_changes(base_rev)}
    out = []
    for f in files:
        if not (f.endswith(".rs") or (f.startswith(".github/workflows/") and f.endswith((".yml", ".yaml")))):
            continue
        st = status.get(f, "M")
        for rev, label, needed in ((base_rev, "base", st != "A"), ("HEAD", "HEAD", st != "D")):
            if needed and git_show_bytes(rev, f) is None:
                out.append(f"{f} is changed (status {st}) but cannot be read at {label}, so it cannot be checked")
    return out


def find_removals(base_rev, files):
    """What the PR removes: lists of strings describing each removal."""
    removed = unreadable_findings(base_rev, files)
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
        if f == LEDGER or f.startswith(LEDGER_DIR) or f in GUARD_FILES:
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


def one_line(text, command=False):
    """Text that came from the pull request (a file name, a source line, an item
    name), made safe to print on one log line. A name may hold a newline, and a
    line of its own in the job log could pass for the guard's words or for a
    workflow command (R338-25). Control characters and the Unicode line
    separators are shown as escapes; in a workflow command `%` is escaped too,
    because GitHub decodes `%0A` there."""
    out = []
    for ch in text:
        o = ord(ch)
        if command and ch == "%":
            out.append("%25")
        elif o < 0x20 or 0x7F <= o <= 0x9F or ch in "\u2028\u2029":
            out.append(f"\\x{o:02x}" if o < 0x100 else f"\\u{o:04x}")
        else:
            out.append(ch)
    return "".join(out)


def main():
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(errors="backslashreplace")  # a path with odd bytes must not crash a message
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
            print(f"NOTICE (allowed by `{GUARD_LABEL}`): {one_line(item)}")

    issues = referenced_issues(text)
    if not issues:
        print("No closing keyword for an issue of this repo: no regression check needed.")
    for n in issues:
        if not is_bug(n):
            print(f"#{n} is not labelled bug: skipped.")
            continue
        found = has_real_check(n, base_rev, files)
        row = re.compile(rf"\|\s*#{n}\s*\|")
        ledger_ok = any(f in files and any(row.match(l) for l in added_lines(base_rev, f))
                        for f in (ledger_file(n), LEDGER))
        if not found:
            errors.append(f"#{n} is a bug, but the diff adds no real check for it: add a Rust test fn (#[test], or any fn under tests/) whose name or body contains `regression_{n}`, or a CI step or ci/ script naming #{n}. A comment does not count.")
        if not ledger_ok:
            errors.append(f"#{n} is a bug, but the diff adds no row for it to {ledger_file(n)}. Add a row starting `| #{n} |` there.")
        if found and ledger_ok:
            print(f"#{n}: regression check ({one_line(found)}) and ledger row found.")
    if errors:
        for e in errors:
            print(f"::error::{one_line(e, command=True)}")
        print("Every bug becomes a check, and checks do not shrink silently. See CONTRIBUTING.md.")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
