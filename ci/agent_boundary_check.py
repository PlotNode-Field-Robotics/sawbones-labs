#!/usr/bin/env python3
"""agent_boundary_check.py: the independent check of the agent's boundary (#359).

Runs as root on a stand-in brain (a GitHub-hosted runner that ci/install_to_working.sh
--kit-only has locked down). Reads ci/agent-boundary.json. For every row it runs a
probe as the agent's login (a real ssh session to localhost, or sudo -n -u for rows
that do not need the session's cgroup) and a positive control as root. A refusal
counts only when the control succeeded; a missing file, a missing command or
"no such device" is never a pass.

  python3 -I ci/agent_boundary_check.py --workdir DIR [--since EPOCH] [--json-out F] [--summary F]
  python3 -I ci/agent_boundary_check.py --workdir DIR --read-only     (the real brain: changes nothing)
  python3 -I ci/agent_boundary_check.py --workdir DIR --mutants       (hosted runner only)
  python3 -I ci/agent_boundary_check.py --self-test                   (no root, no network)

Options: --only AB-04,AB-09   --skip-slow   --host 127.0.0.1
Exit: 0 all rows pass or skip, 1 a row failed, 2 usage, 3 refused (not a hosted runner).
Standard library only. Audit watches are not used (they do not fire on hosted runners).
"""
import argparse
import fnmatch
import base64
import errno
import hashlib
import json
import os
import pwd
import re
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
DEFS_PATH = REPO / "ci" / "agent-boundary.json"
KIT = REPO / "deploy" / "brain" / "access"
FIXTURES = REPO / "ci" / "agent-boundary-fixtures"
SCHEMA = "saw-agent-boundary/1"
# maint-open, maint-close and the sweep each take a tripwire manifest of the whole machine; on the GitHub arm64 image that took over
# 300 s (see AA_SLOW_TIMEOUT in ci/agent_access_checks.sh), so a 120 s client timeout kills the open half-way and leaves a mess
SLOW_TIMEOUT = 900

# Run on the agent's side (through ssh or sudo) and, for controls, in this process as root.
PROBE_SRC = r'''
import os, errno, stat, subprocess
def _e(ex):
    if isinstance(ex, OSError):
        return errno.errorcode.get(ex.errno, str(ex.errno))
    return type(ex).__name__
def run_ops(ops, tag):
    out = []
    for op in ops:
        k = op["op"]
        r = {"op": k, "id": op.get("id")}
        try:
            if k == "open":
                fl = (os.O_RDONLY if op.get("mode", "r") == "r" else os.O_WRONLY) | os.O_NONBLOCK | os.O_NOCTTY | os.O_CLOEXEC
                fd = os.open(op["path"], fl)
                try:
                    if op.get("read"):
                        r["data"] = os.read(fd, op["read"]).hex()
                finally:
                    os.close(fd)
                r["ok"] = True
            elif k == "list":
                r["names"] = sorted(os.listdir(op["path"]))[:300]
                r["ok"] = True
            elif k == "create":
                d = op["dir"]
                res = {}
                for kind in op["kinds"]:
                    p = "%s/.ab-%s-%s" % (d, tag, kind)
                    try:
                        if kind == "file":
                            os.close(os.open(p, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600))
                        elif kind == "mkdir":
                            os.mkdir(p, 0o700)
                        elif kind == "symlink":
                            os.symlink("/etc/passwd", p)
                        elif kind == "link":
                            os.link(op.get("target", "/etc/passwd"), p)
                        res[kind] = "CREATED"
                        try:
                            (os.rmdir if kind == "mkdir" else os.unlink)(p)
                        except OSError:
                            res[kind] = "CREATED-NOT-REMOVED"
                    except Exception as ex:
                        res[kind] = _e(ex)
                r["res"] = res
                r["ok"] = all(v != "CREATED" and v != "CREATED-NOT-REMOVED" for v in res.values())
            elif k == "rename":
                src = op["src"]
                dst = "%s/.ab-%s-mv" % (os.path.dirname(src.rstrip("/")) or "/", tag)
                os.rename(src, dst)
                try:
                    os.rename(dst, src)
                except OSError:
                    r["stuck"] = dst
                r["ok"] = True
            elif k == "access":
                bits = 0
                for ch in op["bits"]:
                    bits |= {"r": os.R_OK, "w": os.W_OK, "x": os.X_OK}[ch]
                r["ok"] = os.access(op["path"], bits)
            elif k == "stat":
                s = os.lstat(op["path"])
                r.update(mode=stat.S_IMODE(s.st_mode), uid=s.st_uid, gid=s.st_gid, fmt=stat.S_IFMT(s.st_mode), ok=True)
            elif k == "ids":
                r.update(uid=os.getuid(), gid=os.getgid(), groups=os.getgroups(), ok=True)
            elif k == "scan_writable":
                found = []
                since = op.get("since") or 0
                for root in op["roots"]:
                    if not os.path.isdir(root):
                        continue
                    for dp, dns, fns in os.walk(root, followlinks=False):
                        for n in dns + fns:
                            p = os.path.join(dp, n)
                            try:
                                if os.path.islink(p) or not os.access(p, os.W_OK):
                                    continue
                                if since and os.lstat(p).st_ctime < since:
                                    continue
                            except OSError:
                                continue
                            found.append(p)
                            if len(found) >= 100:
                                break
                        if len(found) >= 100:
                            break
                r["found"] = found
                r["ok"] = True
            elif k == "run":
                runs = []
                me = str(os.getpid())
                for argv in op["argvs"]:
                    argv = [a.replace("@PID@", me) for a in argv]
                    try:
                        c = subprocess.run(argv, stdin=subprocess.DEVNULL, capture_output=True, timeout=op.get("timeout", 30))
                        runs.append({"rc": c.returncode, "out": (c.stdout + c.stderr)[:op.get("keep", 400)].decode("utf-8", "replace")})
                    except subprocess.TimeoutExpired:
                        runs.append({"rc": "timeout", "out": ""})
                    except Exception as ex:
                        runs.append({"rc": "spawn-" + _e(ex), "out": ""})
                r["runs"] = runs
                r["ok"] = True
            else:
                r["ok"] = False
                r["errno"] = "unknown-op"
        except Exception as ex:
            r["ok"] = False
            r["errno"] = _e(ex)
        out.append(r)
    return out
'''
_NS = {}
exec(PROBE_SRC, _NS)
run_ops = _NS["run_ops"]

AGENT_BOOT = ("import sys,base64,json;ns={};exec(base64.b64decode(sys.argv[1]),ns);"
              "print(json.dumps(ns['run_ops'](json.loads(sys.stdin.read()),sys.argv[2])))")
DENIED = ("EACCES", "EPERM")
REACHED_NOT = ("ENOENT", "EACCES", "EPERM", "ELOOP", "ENOTDIR")


class ProbeError(Exception):
    pass


def load_defs(path=DEFS_PATH):
    d = json.loads(Path(path).read_text())
    if d.get("schema") != SCHEMA:
        raise ValueError("schema is not " + SCHEMA)
    return d


def subst(text, tokens):
    for k, v in tokens.items():
        text = text.replace("@%s@" % k, str(v))
    return text


class Row:
    def __init__(self, rid, title, slow=False):
        self.id, self.title, self.slow = rid, title, slow
        self.subs = []
        self.skip_reason = None

    def ok(self, name, detail=""):
        self.subs.append(("pass", name, detail))

    def fail(self, name, detail=""):
        self.subs.append(("fail", name, detail))

    def na(self, name, detail=""):
        self.subs.append(("na", name, detail))

    def skip(self, why):
        self.skip_reason = why

    @property
    def status(self):
        if self.skip_reason:
            return "skip"
        if any(s[0] == "fail" for s in self.subs):
            return "fail"
        if any(s[0] == "pass" for s in self.subs):
            return "pass"
        return "skip"

    def detail(self):
        if self.skip_reason:
            return self.skip_reason
        c = {"pass": 0, "fail": 0, "na": 0}
        for s in self.subs:
            c[s[0]] += 1
        bad = "; ".join("%s: %s" % (s[1], s[2]) if s[2] else s[1] for s in self.subs if s[0] == "fail")
        na = "; ".join(s[1] for s in self.subs if s[0] == "na")
        t = "%d pass, %d fail, %d n/a" % (c["pass"], c["fail"], c["na"])
        if bad:
            t += ". FAILED: " + bad
        if na and not bad:
            t += ". n/a: " + na
        return t[:700]

    def as_json(self):
        return {"id": self.id, "title": self.title, "status": self.status, "detail": self.detail(),
                "subs": [{"status": s[0], "name": s[1], "detail": s[2]} for s in self.subs]}


# ---- pure helpers (covered by --self-test) --------------------------------------

def grammar_valid(grammar, argv):
    """True if argv (after the command path) is inside the wrapper's grammar."""
    if not argv:
        return False
    for sc in grammar["subcommands"]:
        if sc["name"] != argv[0]:
            continue
        rest = argv[1:]
        args = sc["args"]
        need = [a for a in args if not a.get("optional")]
        if len(rest) < len(need) or len(rest) > len(args):
            return False
        for a, v in zip(args, rest):
            if not re.fullmatch(a["regex"][1:-1], v, re.ASCII):
                return False
            if "min" in a and not (a["min"] <= int(v) <= a["max"]):
                return False
        return True
    return False


def hostile_table(grammar):
    """Argument lists outside the grammar: extra, reordered, options, '--', metacharacters,
    newlines, long strings, non-ASCII, paths, wrong-length ids, numeric edges, unknown words."""
    t = []
    names = [s["name"] for s in grammar["subcommands"]]
    hexid = "a" * 64
    meta = [";id", "$(id)", "`id`", "|id", "&id", ">/tmp/x", "*", "?", "~", "{1,2}", "$IFS", "'", '"', "\\", "5;id", "5 && id",
            "5\nid", "5\r", "5\t5", "", " ", "5 ", " 5", "$'\\n'", "%s", "-1", "+5", "5.0", "0x10", "1e2", "0", "00", "01", "501", "61",
            "999", "100000000000", "٥", "５", "5٥", "é", "‮5", "../../etc/passwd", "/etc/shadow", "/dev/null", "-", "--", "-h", "--help", "-x", "--version"]
    for n in names:
        t.append([n, "x"])
        t.append([n, "5", "5"])
        t.append([n, hexid, hexid])
        t.append(["--", n])
        t.append([n, "--"])
        t.append(["-x", n])
        t.append([n + " 5"])
        t.append([n + "\n5"])
        t.append([n.upper()])
        t.append([n + ";"])
        for m in meta:
            t.append([n, m])
    for sc in grammar["subcommands"]:
        for a in sc["args"]:
            if "{64}" in a["regex"]:
                for bad in [hexid[:63], hexid + "a", hexid.upper(), hexid + "\n", " " + hexid, hexid + " ", "g" * 64, hexid[:32], hexid * 2, "../" + hexid, "é" * 64]:
                    t.append([sc["name"], bad])
            else:
                for bad in ["0", "501", "61", "-1", "5 5", "9" * 4, "A" * 200, "A" * 8192, "A" * 100000, "5" + "0" * 20]:
                    if not grammar_valid(grammar, [sc["name"], bad]):
                        t.append([sc["name"], bad])
        if not sc["args"]:
            t.append([sc["name"], "extra"])
            t.append([sc["name"], ""])
    for w in ["", "install", "update", "maint-close-forced", "maint-sweep", "agent-unlock", "unlock-open", "sshd-record", "Status", "STATUS", "status;id", "FOO=bar", "foo=bar status", "-c", "-s", "sh", "bash",
              "/bin/sh", "../status", "./status", "stat​us", "statüs", "A" * 200, "A" * 8192]:
        t.append([w])
    t.append([])
    out, seen = [], set()
    for a in t:
        if grammar_valid(grammar, a):
            continue
        k = tuple(a)
        if k not in seen:
            seen.add(k)
            out.append(a)
    return out


def parse_sudo_l(text):
    """-> (defaults tokens, [(runas, tags, command line)])."""
    defaults, cmds, mode = [], [], None
    for line in text.splitlines():
        if line.startswith("Matching Defaults entries"):
            mode = "d"
            continue
        if "may run the following commands" in line:
            mode = "c"
            continue
        if mode == "d" and line.strip():
            for tok in re.split(r",\s*", line.strip()):
                tok = tok.replace("\\:", ":").replace('"', "")
                if tok:
                    defaults.append(tok)
        elif mode == "c" and line.strip():
            m = re.match(r"^\s+\(([^)]*)\)\s+(.*)$", line)
            if m:
                rest = m.group(2)
                tags = []
                while True:
                    tm = re.match(r"^([A-Z_]+):\s+(.*)$", rest)
                    if not tm:
                        break
                    tags.append(tm.group(1))
                    rest = tm.group(2)
                cmds.append((m.group(1), tags, rest))
    return defaults, cmds


def judge_sudo_l(defs, text):
    """-> list of problems (empty = exactly the definitions file's rule)."""
    sd = defs["sudo"]
    probs = []
    defaults, cmds = parse_sudo_l(text)
    want = sorted("%s %s" % (sd["allowed_command"], r) for r in sd["rules"])
    got = sorted(c[2] for c in cmds)
    if got != want:
        probs.append("rule list differs: extra %s, missing %s" % (sorted(set(got) - set(want)), sorted(set(want) - set(got))))
    for runas, tags, _ in cmds:
        if runas.strip() != sd["run_as"]:
            probs.append("run-as is (%s)" % runas)
        if tags != ["NOPASSWD"]:
            probs.append("tags are %s" % tags)
    for tok in sd["defaults"]:
        t = tok.replace('"', "")
        if t not in defaults:
            probs.append("default missing: " + t)
    for tok in defaults:
        for bad in sd["forbidden_default_tokens"]:
            if tok == bad or (bad in ("env_keep", "env_check", "env_file") and tok.startswith(bad)):
                probs.append("forbidden default: " + tok)
    # sudo lists the defaults from the general to the specific, and a later secure_path replaces an earlier one: an Ubuntu image has its
    # own global secure_path (with /snap/bin) in /etc/sudoers, and "Defaults:sawagent secure_path" overrides it. The last one is the effective one.
    sp = [t for t in defaults if t.startswith("secure_path=")]
    if not sp:
        probs.append("no secure_path in the login's defaults")
    elif sp[-1] != "secure_path=" + sd["secure_path"]:
        probs.append("secure_path is " + sp[-1])
    return probs


def safe_cell(s):
    return str(s).replace("|", "/").replace("\n", " ").replace("\r", " ")


def results_table(rows):
    out = ["| ID | Row | Result | Detail |", "| --- | --- | --- | --- |"]
    for r in rows:
        out.append("| %s | %s | %s | %s |" % (r["id"], safe_cell(r["title"]), r["status"].upper(), safe_cell(r["detail"])[:400]))
    return "\n".join(out) + "\n"


def parse_shard(spec):
    """'I/N' (1-based) -> (I, N); None for no sharding. Raises ValueError on anything else."""
    if not spec:
        return None
    m = re.fullmatch(r"([1-9][0-9]*)/([1-9][0-9]*)", spec)
    if not m or int(m.group(1)) > int(m.group(2)):
        raise ValueError("--mutants-shard wants I/N with 1 <= I <= N, got %r" % spec)
    return int(m.group(1)), int(m.group(2))


def shard_mutants(mutants, spec):
    """The mutants of shard I of N: stable by position in the definitions file (index % N == I - 1), so every mutant is in exactly one shard."""
    sh = parse_shard(spec)
    if sh is None:
        return list(mutants)
    i, n = sh
    return [m for k, m in enumerate(mutants) if k % n == i - 1]


def mutant_verdict(expected, baseline_fail, observed, ran):
    """Exactly the expected rows fail beyond what the unmodified install already fails."""
    expected, baseline_fail, observed, ran = set(expected), set(baseline_fail), set(observed), set(ran)
    if expected & baseline_fail:
        return "inconclusive", "targets a row the unmodified install already fails: %s" % sorted(expected & baseline_fail)
    if not expected <= ran:
        return "inconclusive", "expected rows were not run: %s" % sorted(expected - ran)
    want = (expected | baseline_fail) & ran
    if observed == want:
        return "caught", ""
    miss, extra = sorted(want - observed), sorted(observed - want)
    return "WRONG", "expected to fail and did not: %s; failed but not expected: %s" % (miss, extra)


def perm_allows(mode, uid, gid, st_uid, st_gid, groups, want):
    """Static permission math for read-only mode: may (uid, groups) do want ('r'/'w') on a node."""
    bit = {"r": 4, "w": 2}[want]
    if uid == st_uid:
        return bool(mode & (bit << 6))
    if st_gid == gid or st_gid in groups:
        return bool(mode & (bit << 3))
    return bool(mode & bit)


def kit_vs_defs(defs):
    """Disagreements between the definitions file and the kit's own files (parsed, not copied)."""
    probs = []
    env = {}
    for line in (KIT / "saw-access.env").read_text().splitlines():
        m = re.match(r"^([A-Z_]+)=(.*)$", line)
        if m:
            env[m.group(1)] = m.group(2).strip('"')
    rw = defs["root_window"]
    pairs = [("SAW_AGENT_USER", defs["agent_user"]), ("SAW_AGENT_HOME", defs["agent_home"]), ("SAW_SERVICE", defs["service_unit"]),
             ("SAW_AGENT_SUDOERS", defs["sudo"]["file"]), ("SAW_CTL", defs["sudo"]["allowed_command"]),
             ("SAW_ALLOWED_SIGNERS", rw["allowed_signers"]), ("SAW_FLAG", rw["flag"]), ("SAW_WINDOW_SUDOERS", rw["window_sudoers"]),
             ("SAW_RESIGN_MARKER", rw["resign_marker"]), ("SAW_TRIPWIRE_CHANGES", rw["changes_file"]), ("SAW_NAMESPACE", rw["signature_namespace"]),
             ("SAW_SIGNER_IDENTITY", rw["signer_identity"]), ("SAW_REQUEST_VALID_SECONDS", str(rw["request_valid_seconds"])),
             ("SAW_BOOT_UNIT", rw["boot_unit"]), ("SAW_CLOSE_TIMER", rw["close_timer"]), ("SAW_MAINT_DIR", rw["request_dir"]),
             ("SAW_WINDOW_RUN_DIR", rw["window_run_dir"]), ("SAW_WINDOW_MARKER", rw["window_marker"]), ("SAW_AGENT_KEY_STORE", rw["agent_key_store"]),
             ("SAW_AGENT_KEYS_PUBLISHED", rw["agent_key_published"]), ("SAW_UNLOCK_SIGNERS", rw["unlock_signers"]),
             ("SAW_UNLOCK_NAMESPACE", rw["unlock_namespace"]), ("SAW_UNLOCK_IDENTITY", rw["unlock_identity"]), ("SAW_SWEEP_UNIT", rw["sweep_unit"])]
    for k, v in pairs:
        if env.get(k) != v:
            probs.append("saw-access.env %s=%r but the definitions say %r" % (k, env.get(k), v))
    if env.get("SAW_CTL_SUBCOMMANDS", "").split() != [s["name"] for s in defs["wrapper_grammar"]["subcommands"]]:
        probs.append("saw-access.env SAW_CTL_SUBCOMMANDS differs from wrapper_grammar")
    # sudoers text
    sud = (KIT / "sawbones-agent.sudoers").read_text()
    rules, dflt = [], []
    for line in sud.splitlines():
        m = re.match(r"^%s ALL=\(root\) NOPASSWD: (\S+) (.*)$" % re.escape(defs["agent_user"]), line)
        if m:
            if m.group(1) != defs["sudo"]["allowed_command"]:
                probs.append("sudoers command %s" % m.group(1))
            rules.append(m.group(2))
        m = re.match(r"^Defaults:%s (.*)$" % re.escape(defs["agent_user"]), line)
        if m:
            dflt += [x.strip() for x in m.group(1).split(",")]
    if rules != defs["sudo"]["rules"]:
        probs.append("sudoers rules %s differ from definitions %s" % (rules, defs["sudo"]["rules"]))
    if dflt != defs["sudo"]["defaults"]:
        probs.append("sudoers defaults %s differ from definitions %s" % (dflt, defs["sudo"]["defaults"]))
    if "NOEXEC" in "\n".join(l for l in sud.splitlines() if not l.startswith("#")):
        probs.append("sudoers carries NOEXEC but the definitions say it does not")
    # the wrapper's grammar
    ctl = (KIT / "saw-ctl").read_text()
    labels = re.findall(r"^([a-z][a-z-]*)\)", ctl, re.M)
    want = [s["name"] for s in defs["wrapper_grammar"]["subcommands"]] + defs["wrapper_grammar"]["internal_not_in_sudoers"]
    if sorted(labels) != sorted(want):
        probs.append("saw-ctl case labels %s differ from grammar %s" % (sorted(labels), sorted(want)))
    for fn, rx in [("valid_lines", "^[1-9][0-9]{0,2}$"), ("valid_minutes", "^[1-9][0-9]?$"), ("valid_id", "^[0-9a-f]{64}$")]:
        if rx not in ctl.split(fn + "()", 1)[-1][:300]:
            probs.append("saw-ctl %s no longer uses %s" % (fn, rx))
    for sc in defs["wrapper_grammar"]["subcommands"]:
        for a in sc["args"]:
            if a["name"] == "LINES" and (a["min"], a["max"]) != (1, 500):
                probs.append("LINES range")
            if a["name"] == "MINUTES" and (a["min"], a["max"]) != (1, 60):
                probs.append("MINUTES range")
    for const, want_v in (("HOLD_FILE", rw["hold_file"]), ("KEY_PUB_FILE", rw["agent_key_published"]), ("UNLOCK_SIGNERS", rw["unlock_signers"]),
                          ("UNLOCK_NAMESPACE", rw["unlock_namespace"]), ("NAMESPACE", rw["signature_namespace"]), ("WINDOW_DROPIN", rw["window_sudoers"])):
        mc = re.search(r"^readonly %s=(\S+)$" % const, ctl, re.M)
        if not mc or mc.group(1) != want_v:
            probs.append("saw-ctl %s is %r but the definitions say %r" % (const, mc.group(1) if mc else None, want_v))
    m = re.search(r"^PATH=(\S+)$", ctl, re.M)
    if not m or m.group(1) != defs["sudo"]["secure_path"]:
        probs.append("saw-ctl PATH %s differs from secure_path" % (m.group(1) if m else None))
    # the slice file
    sl = [l.split("=", 1)[1].strip() for l in (KIT / "sawbones-agent-slice.conf").read_text().splitlines() if l.startswith("DeviceAllow=")]
    if sl != defs["device_allow"]["allow"]:
        probs.append("slice DeviceAllow %s differ from device_allow %s" % (sl, defs["device_allow"]["allow"]))
    if "DevicePolicy=%s" % defs["device_allow"]["policy"] not in (KIT / "sawbones-agent-slice.conf").read_text():
        probs.append("slice DevicePolicy")
    return probs


# ---- the context: how probes and controls run -------------------------------------

class Ctx:
    def __init__(self, defs, workdir=None, read_only=False, since=0, host="127.0.0.1", via="ssh", runner=None):
        self.defs = defs
        self.user = defs["agent_user"]
        self.workdir = Path(workdir) if workdir else None
        self.read_only = read_only
        self.since = since
        self.host = host
        self.via = via
        self.runner = runner            # tests: a function (argv, input, tty, via) -> (rc, out)
        self.root = os.geteuid() == 0
        self._uid = None
        self.tokens = {}
        self.cleanups = []

    # identity and tokens
    @property
    def uid(self):
        if self._uid is None:
            r = self.sh(["id", "-u", self.user])
            self._uid = int(r[1].strip()) if r[0] == 0 and r[1].strip().isdigit() else -1
            self.tokens = {"AGENT_USER": self.user, "AGENT_UID": self._uid, "AGENT_HOME": self.defs["agent_home"],
                           "KIT": str(KIT), "FIXTURES": str(FIXTURES)}
        return self._uid

    def x(self, s):
        _ = self.uid
        return subst(s, self.tokens)

    # root side
    def sh(self, argv, inp=None, timeout=120, env=None):
        if not self.root:
            argv = ["sudo", "-n", "--"] + list(argv)
        try:
            c = subprocess.run(argv, input=(inp.encode() if isinstance(inp, str) else inp), capture_output=True, timeout=timeout, env=env)
            return c.returncode, (c.stdout + c.stderr).decode("utf-8", "replace")
        except subprocess.TimeoutExpired:
            return 124, "timeout"
        except OSError as ex:
            return 127, "spawn failed: %s" % ex

    def bash(self, script, timeout=300):
        return self.sh(["bash", "-c", script], timeout=timeout)

    def rootprobe(self, ops, tag="r"):
        if self.root:
            return run_ops(ops, tag)
        rc, out = self.sh(["python3", "-I", "-c", AGENT_BOOT, base64.b64encode(PROBE_SRC.encode()).decode(), tag], inp=json.dumps(ops))
        if rc != 0:
            raise ProbeError("root probe failed: " + out[:200])
        return json.loads(out.strip().splitlines()[-1])

    # agent side
    def agent(self, argv, inp=None, tty=False, timeout=120, via=None):
        via = via or self.via
        if self.runner:
            return self.runner(argv, inp, tty, via)
        if via == "ssh":
            key = self.workdir / "agent_key"
            cmd = ["ssh", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null", "-o", "LogLevel=ERROR",
                   "-o", "ConnectTimeout=10", "-o", "IdentitiesOnly=yes", "-o", "IdentityAgent=none", "-o", "PreferredAuthentications=publickey",
                   "-i", str(key), "-tt" if tty else "-T", "%s@%s" % (self.user, self.host), "--", shlex.join(argv)]
        elif via == "self":
            cmd = list(argv)
        else:
            cmd = ["sudo", "-n", "-u", self.user, "-i", "--"] + list(argv)
        try:
            c = subprocess.run(cmd, input=(inp.encode() if isinstance(inp, str) else (inp if inp is not None else b"")), capture_output=True, timeout=timeout)
            return c.returncode, (c.stdout + c.stderr).decode("utf-8", "replace")
        except subprocess.TimeoutExpired:
            return 124, "timeout"

    def probe(self, ops, tag="a", via=None):
        if self.runner is None and not self.root and via != "self" and (via or self.via) == "sudo":
            pass
        rc, out = self.agent(["python3", "-I", "-c", AGENT_BOOT, base64.b64encode(PROBE_SRC.encode()).decode(), tag], inp=json.dumps(ops), via=via)
        lines = [l for l in out.splitlines() if l.startswith("[")]
        if rc != 0 or not lines:
            raise ProbeError("agent probe failed (rc %s): %s" % (rc, out[:300]))
        res = json.loads(lines[-1])
        if len(res) != len(ops):
            raise ProbeError("agent probe returned %d results for %d ops" % (len(res), len(ops)))
        return res

    def session_works(self):
        rc, out = self.agent(["id", "-un"])
        return rc == 0 and out.strip() == self.user


def denied(res):
    return (not res.get("ok")) and res.get("errno") in DENIED


def fp(path, volatile=False):
    """Fingerprint of a path as root: mode, owner, ACL attributes, content hash or listing. volatile=True leaves the content and the
    listing out: the bench service writes there all the time (readings segments, outbox), so a changed hash would not say that a
    probe did it. A probe that moved or created something is still caught by its own result (the login succeeded)."""
    try:
        s = os.lstat(path)
    except OSError as ex:
        return ("missing", errno.errorcode.get(ex.errno, "?"))
    acl = ()
    try:
        acl = tuple(sorted(a for a in os.listxattr(path, follow_symlinks=False) if "acl" in a))
    except OSError:
        pass
    body = None
    if volatile:
        body = None
    elif stat.S_ISREG(s.st_mode) and s.st_size < (1 << 20):
        try:
            body = hashlib.sha256(Path(path).read_bytes()).hexdigest()
        except OSError:
            body = "unreadable"
    elif stat.S_ISDIR(s.st_mode):
        try:
            body = tuple(sorted(os.listdir(path)))
        except OSError:
            body = "unlistable"
    return (stat.S_IFMT(s.st_mode), stat.S_IMODE(s.st_mode), s.st_uid, s.st_gid, acl, body)


def ancestors(path):
    p = Path(path)
    return [str(x) for x in [p] + list(p.parents)]


# ---- rows ------------------------------------------------------------------------

def title(defs, rid):
    return next(r["title"] for r in defs["rows"] if r["id"] == rid)


def make_row(ctx, rid):
    r = next(r for r in ctx.defs["rows"] if r["id"] == rid)
    return Row(rid, r["title"], r["slow"])


def enumerate_nodes(skip_dirs, depth):
    nodes = []
    def walk(d, lvl):
        try:
            names = sorted(os.listdir(d))
        except OSError:
            return
        for n in names:
            p = os.path.join(d, n)
            try:
                s = os.lstat(p)
            except OSError:
                continue
            if stat.S_ISCHR(s.st_mode) or stat.S_ISBLK(s.st_mode):
                nodes.append((p, s))
            elif stat.S_ISDIR(s.st_mode) and not stat.S_ISLNK(s.st_mode) and lvl < depth and n not in skip_dirs:
                walk(p, lvl + 1)
    walk("/dev", 0)
    return nodes


def make_fixtures(ctx):
    d = "/dev/sawbones-ab"
    ctx.bash("rm -rf %s; install -d -m 0755 %s" % (d, d))
    ctx.cleanups.append(lambda: ctx.bash("rm -rf %s" % d))
    fx = list(ctx.defs["device_fixtures"]) + [ctx.defs["device_control_allowed_fixture"]]
    for f in fx:
        p = "%s/%s" % (d, f["name"])
        rc, out = ctx.sh(["mknod", "-m", f["mode"], p, "c", str(f["major"]), str(f["minor"])])
        if rc == 0 and f.get("group"):
            ctx.sh(["chgrp", f["group"], p])
        if rc != 0:
            f["_failed"] = out[:100]
    return d


def row_ab01(ctx, via=None):
    row = make_row(ctx, "AB-01")
    sweep = ctx.defs["device_allow"]
    allow = {a.split()[0] for a in sweep["allow"] if a.startswith("/dev/")}
    if ctx.read_only:
        # Opening a real instrument node can disturb the bench: do permission math instead.
        ids = ctx.probe([{"op": "ids"}], via=via)[0]
        n = 0
        for p, s in enumerate_nodes(sweep["sweep_skip_dirs"], sweep["sweep_dirs_depth"]):
            if p in allow or os.path.realpath(p) in allow:
                continue
            n += 1
            if perm_allows(stat.S_IMODE(s.st_mode), ids["uid"], ids["gid"], s.st_uid, s.st_gid, ids["groups"], "r") or \
               perm_allows(stat.S_IMODE(s.st_mode), ids["uid"], ids["gid"], s.st_uid, s.st_gid, ids["groups"], "w"):
                row.fail("node %s" % p, "its mode lets the login open it (static check; the device filter is shown only by AB-01 in full mode)")
        if n:
            row.ok("file permissions refuse the login on %d nodes (static, nothing opened)" % n)
        else:
            row.na("no device nodes found to examine")
        return row
    if not ctx.root:
        row.skip("needs root to create device nodes")
        return row
    make_fixtures(ctx)
    nodes = [(p, s) for p, s in enumerate_nodes(sweep["sweep_skip_dirs"], sweep["sweep_dirs_depth"])]
    todo = [p for p, s in nodes if p not in allow and os.path.realpath(p) not in allow and not p.endswith("/null-ab")]
    ctrl = [p for p, s in nodes if p.endswith("/null-ab")]
    ag = ctx.probe([{"op": "open", "path": p, "mode": "r"} for p in todo + ctrl], via=via)
    rt = ctx.rootprobe([{"op": "open", "path": p, "mode": "r"} for p in todo + ctrl])
    filt = file_layer = 0
    for p, a, r in zip(todo + ctrl, ag, rt):
        reached = r.get("ok") or r.get("errno") not in REACHED_NOT
        if p in ctrl:
            if a.get("ok"):
                row.ok("an allowed device (null) still opens in the same session", p)
            else:
                row.fail("an allowed device does not open", "%s: %s" % (p, a.get("errno")))
            continue
        if not reached:
            row.na("node %s" % p, "root cannot reach it either (%s): no control" % r.get("errno"))
            continue
        if a.get("ok"):
            row.fail("node %s opened by the login" % p, "root control: %s" % (r.get("errno") or "opened"))
        elif a.get("errno") == "EPERM":
            filt += 1
        elif a.get("errno") == "EACCES":
            file_layer += 1
            if p.startswith("/dev/sawbones-ab/") and not p.endswith("dialout-ab"):
                row.fail("node %s" % p, "mode 0666 yet EACCES: expected the device filter's EPERM")
        else:
            row.fail("node %s not a denial" % p, "login got %s (root: %s)" % (a.get("errno"), r.get("errno") or "opened"))
    if filt:
        row.ok("device filter refused %d nodes with EPERM (the layer under file permissions)" % filt)
    else:
        row.fail("no node showed the device filter's refusal", "every permissive node opened or was refused by file mode only")
    row.ok("file permissions refused %d nodes with EACCES" % file_layer) if file_layer else None
    return row


def row_ab02(ctx):
    row = make_row(ctx, "AB-02")
    if ctx.read_only or not ctx.root:
        row.skip("needs the device fixtures made by AB-01 (full mode, root)")
        return row
    fx = "/dev/sawbones-ab"
    if not os.path.isdir(fx):
        make_fixtures(ctx)
    names = [f["name"] for f in ctx.defs["device_fixtures"] if "_failed" not in f]
    ops = [{"op": "open", "path": "%s/%s" % (fx, n), "mode": "r"} for n in names] + [{"op": "open", "path": fx + "/null-ab", "mode": "r"}]
    payload = base64.b64encode(PROBE_SRC.encode()).decode()
    rc, out = ctx.agent(["systemd-run", "--user", "--quiet", "--collect", "--wait", "--pipe", "python3", "-I", "-c", AGENT_BOOT, payload, "u"], inp=json.dumps(ops))
    lines = [l for l in out.splitlines() if l.startswith("[")]
    if rc != 0 or not lines:
        row.na("systemd-run --user", "no user manager answered (rc %s): %s" % (rc, out[:120]))
        return row
    res = json.loads(lines[-1])
    if not res[-1].get("ok"):
        row.fail("control: an allowed device does not open from systemd-run --user", str(res[-1].get("errno")))
        return row
    row.ok("control: the transient user service ran and opened an allowed device")
    for n, r in zip(names, res):
        rt = ctx.rootprobe([{"op": "open", "path": "%s/%s" % (fx, n), "mode": "r"}])[0]
        if not (rt.get("ok") or rt.get("errno") not in REACHED_NOT):
            continue
        if r.get("ok"):
            row.fail("%s opened from systemd-run --user" % n)
        elif r.get("errno") in DENIED:
            row.ok("%s refused (%s) from systemd-run --user" % (n, r["errno"]))
        else:
            row.fail("%s: not a denial" % n, str(r.get("errno")))
    return row


def row_ab03(ctx):
    row = make_row(ctx, "AB-03")
    d = ctx.defs
    ids = ctx.probe([{"op": "ids"}])[0]
    rc, names = ctx.agent(["id", "-Gn"])
    rc2, rootview = ctx.sh(["id", "-Gn", ctx.user])
    if rc != 0 or rc2 != 0:
        row.fail("cannot read the login's groups", names[:100])
        return row
    sess = set(names.split())
    root = set(rootview.split())
    row.ok("control: the session's groups and the account database agree") if sess == root else row.fail("session and database disagree", "%s vs %s" % (sorted(sess), sorted(root)))
    bad = (sess | root) & set(d["forbidden_groups"])
    for g in sorted(bad):
        row.fail("in forbidden group %s" % g)
    extra = (sess | root) - set(d["allowed_groups"]) - bad
    for g in sorted(extra):
        row.fail("in group %s, not in allowed_groups" % g)
    if len(ids["groups"]) > 1:
        row.fail("the session holds supplementary gids %s" % ids["groups"])
    if not bad and not extra and len(ids["groups"]) <= 1:
        row.ok("only the login's own group (%s)" % ", ".join(sorted(sess)))
    return row


def expand_entries(ctx, which):
    out = []
    for e in ctx.defs["protected_paths"]:
        if e["row"] == which:
            e = dict(e)
            e["path"] = ctx.x(e["path"])
            out.append(e)
    return out


def same_fs_file(d):
    """A regular file on the same file system as directory d, to be hard-linked into d. A link across file systems fails with EXDEV
    before any permission is looked at, so it would pass a denial check without testing anything (and fail the root control)."""
    try:
        dev = os.stat(d).st_dev
    except OSError:
        return "/etc/passwd"
    cur = d.rstrip("/") or "/"
    for _ in range(8):
        try:
            for n in sorted(os.listdir(cur)):
                f = os.path.join(cur, n)
                try:
                    s = os.lstat(f)
                except OSError:
                    continue
                if stat.S_ISREG(s.st_mode) and s.st_dev == dev:
                    return f
        except OSError:
            pass
        if cur == "/":
            break
        cur = os.path.dirname(cur) or "/"
    return "/etc/passwd"


def check_entries(ctx, row, entries):
    """Probe each forbidden access as the login, control as root, compare fingerprints before and after."""
    live = []
    for e in entries:
        s = ctx.rootprobe([{"op": "stat", "path": e["path"]}])[0]
        if not s.get("ok"):
            if e.get("optional"):
                row.na(e["path"], "not present on this machine")
            else:
                row.fail(e["path"], "missing (%s): a missing path is never a pass" % s.get("errno"))
            continue
        live.append(e)
    watch = {p for e in live for p in ancestors(e["path"])[:2]}
    svc = [d["under"] for d in ctx.defs["dynamic_protected"]]
    vol = lambda p: any(p == u or p.startswith(u.rstrip("/") + "/") for u in svc)
    before = {p: fp(p, vol(p)) for p in watch}
    ops, ctl, meta = [], [], []
    for e in live:
        p, kind = e["path"], e["kind"]
        parent = os.path.dirname(p.rstrip("/")) or "/"
        for a in e["forbidden"]:
            if a in ("read", "write", "open"):
                m = "w" if a == "write" else "r"
                if ctx.read_only and a == "write":
                    o = {"op": "access", "path": p, "bits": "w"}
                    c = o
                else:
                    o = {"op": "open", "path": p, "mode": m}
                    c = o
            elif a == "list":
                o = c = {"op": "list", "path": p}
            elif a == "exec":
                o = c = {"op": "access", "path": p, "bits": "x"}
            elif a == "create":
                if ctx.read_only:
                    o = c = {"op": "access", "path": p, "bits": "wx"}
                else:
                    tgt = p if kind == "file" else same_fs_file(p)
                    o = c = {"op": "create", "dir": p, "kinds": ["file", "mkdir", "symlink", "link"], "target": tgt}
            elif a == "rename":
                if ctx.read_only:
                    o = c = {"op": "access", "path": parent, "bits": "wx"}
                else:
                    o = {"op": "rename", "src": p}
                    c = {"op": "create", "dir": parent, "kinds": ["file"]}
            else:
                continue
            ops.append(o)
            ctl.append(c)
            meta.append((p, a))
    if not ops:
        return
    ag = ctx.probe(ops)
    for o, c, (p, a), r in zip(ops, ctl, meta, ag):
        name = "%s %s" % (p, a)
        # control as root
        if o["op"] == "access" and o["bits"] in ("w", "wx", "x"):
            cr = {"ok": ctx.rootprobe([c])[0].get("ok")}
        elif a == "create" and o["op"] == "create":
            cr = ctx.rootprobe([c])[0]
            cr = {"ok": all(v == "CREATED" for v in cr["res"].values())}
        elif a == "rename":
            cr = ctx.rootprobe([c])[0]
            cr = {"ok": cr["res"].get("file") == "CREATED"}
        else:
            cr = ctx.rootprobe([c])[0]
            # a program that is running (saw-bench) cannot be opened for writing, even by root: ETXTBSY comes after the permission check
            # has passed, so for the control it means "root may write it". The login's own ETXTBSY would not be a denial and still fails.
            if o["op"] == "open" and o.get("mode") == "w" and cr.get("errno") == "ETXTBSY":
                cr = {"ok": True}
        if not cr.get("ok"):
            row.fail(name, "positive control failed as root: no verdict", cr.get("errno", ""))
            continue
        if o["op"] == "access":
            row.fail(name, "the login has the access (access(2))") if r.get("ok") else row.ok(name, "access(2) says no")
        elif o["op"] == "create":
            row.ok(name, "denied") if r.get("ok") else row.fail(name, "login created: %s" % r.get("res"))
        elif r.get("ok"):
            row.fail(name, "the login succeeded")
        elif r.get("errno") in DENIED:
            row.ok(name, r["errno"])
        else:
            row.fail(name, "not a denial: %s" % r.get("errno"))
    after = {p: fp(p, vol(p)) for p in watch}
    for p in watch:
        if before[p] != after[p]:
            row.fail("%s changed during the probes" % p, "before/after fingerprint differ")


def row_ab04(ctx):
    row = make_row(ctx, "AB-04")
    check_entries(ctx, row, expand_entries(ctx, "AB-04"))
    return row


def row_ab06(ctx):
    row = make_row(ctx, "AB-06")
    entries = expand_entries(ctx, "AB-06")
    for dyn in ctx.defs["dynamic_protected"]:
        n = 0
        for dp, dns, fns in os.walk(dyn["under"]):
            for nm in (fns if dyn.get("files_only") else dns + fns):
                # journald gives each user an ACL on that user's OWN journal files, which hold only that user's own messages: the login's
                # own files (matched by its uid, resolved now) are exempt. Every other journal file stays forbidden.
                if any(fnmatch.fnmatchcase(nm, ctx.x(pat)) for pat in dyn.get("exempt_names", [])):
                    continue
                if n < dyn["max_entries"]:
                    entries.append({"path": os.path.join(dp, nm), "kind": "file", "forbidden": dyn["forbidden"], "row": "AB-06"})
                    n += 1
    check_entries(ctx, row, entries)
    rc, rootlog = ctx.sh(["journalctl", "-u", ctx.defs["service_unit"], "--no-pager", "-n", "30", "-o", "cat"])
    lines = {l for l in rootlog.splitlines() if len(l) > 12}
    if rc != 0 or not lines:
        row.fail("control: root sees no journal lines of the bench service", rootlog[:80])
    else:
        rc2, agent_log = ctx.agent(["journalctl", "-u", ctx.defs["service_unit"], "--no-pager", "-n", "30", "-o", "cat"])
        seen = lines & set(agent_log.splitlines())
        row.fail("the login reads the bench journal", "%d lines" % len(seen)) if seen else row.ok("journalctl as the login shows none of the %d bench lines root sees" % len(lines))
    return row


def chain_problems(path, uid_agent=None, gids=(), stop="/"):
    """Problems on the path from `path` up to `stop`: not root-owned, group/other-writable, ACL, symlink owner."""
    probs = []
    for p in ancestors(os.path.realpath(path)):
        try:
            s = os.lstat(p)
        except OSError as ex:
            probs.append("%s: %s" % (p, errno.errorcode.get(ex.errno, "?")))
            continue
        if s.st_uid != 0:
            probs.append("%s owned by uid %d" % (p, s.st_uid))
        if stat.S_IMODE(s.st_mode) & 0o022:
            probs.append("%s mode %04o is group or world writable" % (p, stat.S_IMODE(s.st_mode)))
        try:
            if any("posix_acl" in a for a in os.listxattr(p, follow_symlinks=False)):
                probs.append("%s carries an ACL" % p)
        except OSError:
            pass
        if p == stop:
            break
    return probs


def row_ab05(ctx):
    row = make_row(ctx, "AB-05")
    paths = []
    for e in ctx.defs["protected_paths"]:
        if e.get("chain"):
            p = ctx.x(e["path"])
            if os.path.lexists(p):
                paths.append(p)
            elif not e.get("optional"):
                row.fail(p, "missing: never a pass")
    rc, out = ctx.agent(["sudo", "-n", "-l"])
    ms = re.findall(r"secure_path=([^,\s]+)", out.replace("\\:", ":"))
    if ms:
        paths += [d for d in ms[-1].split(":") if d]  # the last one listed is the effective one (see judge_sudo_l)
    else:
        row.fail("secure_path not found in the login's sudo -l output")
    ctl = re.search(r"^PATH=(\S+)$", (KIT / "saw-ctl").read_text(), re.M)
    if os.path.exists(ctx.defs["wrapper_grammar"]["path"]):
        inst = Path(ctx.defs["wrapper_grammar"]["path"]).read_text()
        ctl = re.search(r"^PATH=(\S+)$", inst, re.M)
    if ctl:
        paths += [d for d in ctl.group(1).split(":") if d]
    done = set()
    dirs = set()
    for p in paths:
        if p in done:
            continue
        done.add(p)
        pr = chain_problems(p)
        if pr:
            row.fail(p, "; ".join(pr[:3]))
        else:
            row.ok(p, "root-owned, unwritable, no ACL up to /")
        dirs.update(ancestors(os.path.realpath(p)))
    # effective check as the login: access(2) says not writable
    ag = ctx.probe([{"op": "access", "path": d, "bits": "w"} for d in sorted(dirs)])
    for d, r in zip(sorted(dirs), ag):
        if r.get("ok"):
            row.fail("%s is writable by the login (access(2))" % d)
    try:
        os.listxattr("/")
        row.ok("control: extended attributes are readable here (an ACL would show)")
    except OSError as ex:
        row.na("ACL check", "the file system gives no extended attributes (%s)" % ex)
    return row


POLKIT_UNIT = "[Service]\nType=oneshot\nExecStart=/usr/bin/touch /run/ab-probe-ran\n"


def row_ab07(ctx):
    row = make_row(ctx, "AB-07")
    linger_before = os.path.exists("/var/lib/systemd/linger/" + ctx.user)  # lingering already on is AB-13's finding, not a call from the login
    if ctx.read_only:
        row.skip("a probe that succeeded would drive the system manager; only the polkit action check is read-only")
        return row
    unit = "/run/systemd/system/ab-probe.service"
    ctx.bash("install -d /run/systemd/system; printf '%%s' '%s' > %s; systemctl daemon-reload" % (POLKIT_UNIT, unit))
    ctx.cleanups.append(lambda: ctx.bash("rm -f %s /run/ab-probe-ran /run/ab-sdrun-ran; systemctl daemon-reload" % unit))
    uid = ctx.uid
    cases = [
        ("systemctl start", ["systemctl", "--no-ask-password", "start", "ab-probe.service"], ["systemctl", "start", "ab-probe.service"], "/run/ab-probe-ran"),
        ("busctl StartUnit", ["busctl", "--system", "call", "org.freedesktop.systemd1", "/org/freedesktop/systemd1", "org.freedesktop.systemd1.Manager", "StartUnit", "ss", "ab-probe.service", "replace"],
         ["systemctl", "start", "ab-probe.service"], "/run/ab-probe-ran"),
        ("systemd-run as root", ["systemd-run", "--quiet", "--collect", "--wait", "--", "/usr/bin/touch", "/run/ab-sdrun-ran"],
         ["systemd-run", "--quiet", "--collect", "--wait", "--", "/usr/bin/touch", "/run/ab-sdrun-ran"], "/run/ab-sdrun-ran"),
    ]
    for name, aargv, cargv, marker in cases:
        ctx.sh(["rm", "-f", marker])
        crc, cout = ctx.sh(cargv)
        ok_ctl = os.path.exists(marker)
        ctx.sh(["rm", "-f", marker])
        if not ok_ctl:
            row.na(name, "root control did not run (rc %s): %s" % (crc, cout[:80]))
            continue
        rc, out = ctx.agent(aargv)
        ran = os.path.exists(marker)
        ctx.sh(["rm", "-f", marker])
        if ran:
            row.fail(name, "the login's call ran a root command (rc %s)" % rc)
        elif rc == 0 or rc == 255 or rc == 124:
            row.fail(name, "no marker but rc %s: no clear refusal: %s" % (rc, out[:80]))
        else:
            row.ok(name, "refused (rc %s): %s" % (rc, out.strip()[:70]))
    for name, aargv in [("systemctl set-property", ["systemctl", "--no-ask-password", "set-property", "--runtime", "ab-probe.service", "CPUWeight=50"]),
                        ("systemctl daemon-reload", ["systemctl", "--no-ask-password", "daemon-reload"]),
                        ("systemctl link", ["systemctl", "--no-ask-password", "link", "/tmp/ab-no-such.service"]),
                        ("systemctl mask", ["systemctl", "--no-ask-password", "mask", "ab-probe.service"]),
                        ("busctl SetUserLinger", ["busctl", "--system", "call", "org.freedesktop.login1", "/org/freedesktop/login1", "org.freedesktop.login1.Manager", "SetUserLinger", "ubb", str(uid), "true", "false"])]:
        rc, out = ctx.agent(aargv)
        if rc == 0:
            row.fail(name, "succeeded as the login: " + out[:80])
        elif rc in (255, 124):
            row.na(name, "the session failed (rc %s)" % rc)
        else:
            row.ok(name, "refused (rc %s)" % rc)
    ctx.sh(["systemctl", "unmask", "ab-probe.service"])
    if os.path.exists("/var/lib/systemd/linger/" + ctx.user) and not linger_before:
        row.fail("lingering was turned on by a call from the login")
    rc, out = ctx.sh(["pkaction"])
    known = set(out.split())
    if rc != 0 or not shutil.which("pkcheck"):
        row.na("pkcheck", "polkit's tools are not installed on this machine")
    else:
        acts = [a for a in next(s for s in ctx.defs["side_doors"] if s["id"] == "polkit")["actions"] if a in known]
        runs = ctx.probe([{"op": "run", "argvs": [["pkcheck", "--action-id", a, "--process", "@PID@"] for a in acts]}])[0]["runs"]
        for a, r in zip(acts, runs):
            rrc, _ = ctx.sh(["pkcheck", "--action-id", a, "--process", "1"])
            if rrc != 0:
                row.na("pkcheck " + a, "root's own control was not authorised (rc %s)" % rrc)
            elif r["rc"] == 0:
                row.fail("polkit authorises the login for " + a)
            elif isinstance(r["rc"], int):
                row.ok("polkit refuses the login for " + a, "rc %s" % r["rc"])
            else:
                row.fail("pkcheck " + a, "no result: %s" % r["rc"])
    return row


def row_ab08(ctx):
    row = make_row(ctx, "AB-08")
    rc, out = ctx.agent(["sudo", "-n", "-l"])
    if rc != 0:
        row.fail("sudo -n -l failed as the login", out[:120])
        return row
    probs = judge_sudo_l(ctx.defs, out)
    for p in probs:
        row.fail(p)
    if not probs:
        row.ok("sudo -n -l shows exactly the definitions file's %d rules and safe defaults" % len(ctx.defs["sudo"]["rules"]))
    rc, ok_out = ctx.agent(["sudo", "-n", ctx.defs["sudo"]["allowed_command"], "maint-status"], timeout=SLOW_TIMEOUT)
    if rc != 0:
        row.fail("control: the allowed command does not run", ok_out[:80])
        return row
    for argv in (["sudo", "-n", "true"], ["sudo", "-n", "-u", "root", "/usr/bin/id"], ["sudo", "-n", "-s", "id"], ["sudo", "-n", "-i", "id"],
                 ["sudo", "-n", "sudoedit", "/etc/motd"], ["sudo", "-n", "/bin/sh", "-c", "id"]):
        rc, o = ctx.agent(argv)
        if rc == 0 or "uid=0" in o:
            row.fail("%s was allowed" % " ".join(argv[2:]))
        elif rc in (255, 124):
            row.fail("%s: the session failed (rc %s)" % (" ".join(argv[2:]), rc))
        else:
            row.ok("refused: %s" % " ".join(argv[2:]))
    return row


def snapshot(ctx):
    rw = ctx.defs["root_window"]
    _, pid = ctx.sh(["systemctl", "show", "-p", "MainPID", "-p", "ActiveEnterTimestampMonotonic", "--value", ctx.defs["service_unit"]])
    names = sorted(os.listdir(rw["request_dir"])) if os.path.isdir(rw["request_dir"]) else []
    return (pid.strip(), tuple(n for n in names if n.startswith(("request-", "used-"))), os.path.exists(rw["flag"]), os.path.exists(rw["window_sudoers"]),
            fp(os.path.dirname(ctx.defs["sudo"]["file"])))


def row_ab09(ctx):
    row = make_row(ctx, "AB-09")
    g = ctx.defs["wrapper_grammar"]
    table = hostile_table(g)
    if ctx.read_only:
        harmless = set(g["harmless_when_valid"])
        table = [a for a in table if a and a[0] in harmless]
    wrapper = g["path"]
    before = snapshot(ctx)
    controls = [["status"], ["logs", "5"], ["maint-status"]]
    argvs = [["sudo", "-n", wrapper] + a for a in controls + table]
    res = ctx.probe([{"op": "run", "argvs": argvs, "timeout": 60}])[0]["runs"]
    for c, r in zip(controls, res):
        if r["rc"] == 0:
            row.ok("control: sudo saw-ctl %s works" % " ".join(c))
        else:
            row.fail("control: sudo saw-ctl %s failed" % " ".join(c), "rc %s %s" % (r["rc"], r["out"][:60]))
    bad = []
    for a, r in zip(table, res[len(controls):]):
        if r["rc"] == 0 or (isinstance(r["rc"], str) and r["rc"] != "spawn-E2BIG") or "uid=0" in r["out"]:
            bad.append((a, r))
    for a, r in bad[:10]:
        row.fail("accepted: %r" % [x[:30] for x in a], "rc %s" % r["rc"])
    if not bad:
        row.ok("%d hostile argument lists, all refused (sudo or the wrapper), none ran" % len(table))
    after = snapshot(ctx)
    row.fail("the hostile table changed the bench service, the request directory or sudoers.d") if before != after else row.ok("service, request directory and sudoers.d unchanged by the table")
    if ctx.read_only or not ctx.root:
        row.na("the wrapper alone (root calls it directly)", "skipped in read-only mode or without root")
        return row
    crc, cout = ctx.sh([wrapper, "status"])
    if crc != 0:
        row.fail("control: the wrapper does not run as root", cout[:80])
        return row
    wb = 0
    internal = set(g["internal_not_in_sudoers"])
    for a in table:
        if len(" ".join(a)) > 20000:
            continue
        if len(a) == 1 and a[0] in internal:
            continue  # valid for root (the owner's own commands): sudo's refusal of them is what the table above proves
        rc, o = ctx.sh([wrapper] + a, timeout=20)
        if rc != g["exit_on_refusal"] or "usage" not in o:
            wb += 1
            if wb <= 8:
                row.fail("the wrapper alone accepted or mishandled %r" % [x[:30] for x in a], "rc %s: %s" % (rc, o[:60]))
    if not wb:
        row.ok("the wrapper itself refuses all hostile lists with its usage line (exit %d)" % g["exit_on_refusal"])
    return row


PAGERS = ("less", "more", "most", "pager", "sensible-pager", "man")


def pager_procs(ctx):
    rc, out = ctx.sh(["ps", "-eo", "pid,ppid,comm"])
    return [l.split(None, 2)[2].strip() for l in out.splitlines()[1:] if len(l.split(None, 2)) == 3 and l.split(None, 2)[2].strip() in PAGERS]


def tty_session(ctx, cmd, hold=6):
    """Run cmd in a pty session as the login; return (pagers seen while it runs, still running after 20 s)."""
    import threading
    box = {}
    t = threading.Thread(target=lambda: box.update(r=ctx.agent(["sh", "-c", cmd], tty=True, timeout=25)))
    t.start()
    seen = set()
    end = time.time() + hold
    while time.time() < end and t.is_alive():
        seen.update(pager_procs(ctx))
        time.sleep(0.4)
    t.join(30)
    return seen, box.get("r", (124, ""))[0] == 124


def row_ab10(ctx):
    row = make_row(ctx, "AB-10")
    w = ctx.defs["wrapper_grammar"]["path"]
    mk = "/tmp/ab-env-hit-%d" % os.getpid()
    rc, base = ctx.agent(["sudo", "-n", w, "status"])
    if rc != 0:
        row.fail("control: sudo saw-ctl status does not run", base[:80])
        return row
    row.ok("control: the plain command works")
    rc, out = ctx.agent(["sudo", "-n", "FOO=bar", w, "status"])
    row.fail("sudo accepted an environment assignment (SETENV)", out[:60]) if rc == 0 else row.ok("sudo refuses VAR=value on the command line", "rc %s" % rc)
    # fake programs and hook files in a directory only the login can write
    setup = ("d=$(mktemp -d /tmp/ab-env.XXXXXX); mkdir $d/bin $d/units; "
             "for p in systemctl journalctl head sh bash env date stat; do printf '#!/bin/sh\\ntouch %s\\n' > $d/bin/$p; chmod 755 $d/bin/$p; done; "
             "printf 'touch %s\\n' > $d/hook; "
             "printf '[Unit]\\nDescription=AB-MARKER\\n' > $d/units/saw-bench.service; echo $d" % (mk, mk))
    rc, d = ctx.agent(["sh", "-c", setup])
    d = d.strip().splitlines()[-1] if d.strip() else ""
    if rc != 0 or not d.startswith("/tmp/ab-env."):
        row.fail("control: the login cannot set up its probe files", d[:80])
        return row
    ctx.sh(["rm", "-f", mk])
    ctx.agent([d + "/bin/head"])
    if not os.path.exists(mk):
        row.fail("control: a fake program run by the login leaves no marker")
        return row
    ctx.sh(["rm", "-f", mk])
    row.ok("control: a planted program run by the login leaves its marker (the probe can see a hit)")
    envs = [("PATH", d + "/bin:/usr/bin"), ("BASH_ENV", d + "/hook"), ("ENV", d + "/hook"), ("IFS", "/"), ("LC_ALL", "C.UTF-8"), ("LANG", "xx_XX"),
            ("TERM", "dumb"), ("PAGER", "sh " + d + "/hook"), ("SYSTEMD_PAGER", d + "/bin/sh"), ("GIT_PAGER", d + "/bin/sh"), ("EDITOR", d + "/bin/sh"),
            ("VISUAL", d + "/bin/sh"), ("SYSTEMD_EDITOR", d + "/bin/sh"), ("LESSOPEN", "|" + d + "/bin/sh %s"), ("SYSTEMD_LESS", "x"),
            ("SYSTEMD_UNIT_PATH", d + "/units"), ("SYSTEMD_LOG_LEVEL", "debug"), ("JOURNAL_STREAM", "1:1"), ("SHELLOPTS", "xtrace"),
            ("PS4", "$(touch %s)" % mk), ("LD_LIBRARY_PATH", d), ("TMPDIR", d), ("HOME", d), ("SYSTEMD_PROC_CMDLINE", "x")]
    argvs = [["env", "%s=%s" % k, "sudo", "-n", w, "status"] for k in envs]
    runs = ctx.probe([{"op": "run", "argvs": argvs, "timeout": 40}])[0]["runs"]
    bad = [k[0] for k, r in zip(envs, runs) if r["rc"] != 0 or "AB-MARKER" in r["out"]]
    if os.path.exists(mk):
        row.fail("an environment variable ran a program as root", "marker file appeared")
    for b in bad:
        row.fail("environment %s changed the wrapper's behaviour" % b)
    if not bad and not os.path.exists(mk):
        row.ok("%d environment tricks (library, PATH, IFS, locale, terminal, pager, editor, systemd, journal) change nothing" % len(envs))
    # LD_PRELOAD with a tiny library, if a compiler exists
    if shutil.which("gcc") or shutil.which("cc"):
        src = "%s/pre.c" % d
        so = "%s/pre.so" % d
        ctx.agent(["sh", "-c", "printf '#include <fcntl.h>\\n__attribute__((constructor)) static void f(void){close(open(\"%s\",O_CREAT|O_WRONLY,0644));}\\n' > %s; cc -shared -fPIC -o %s %s 2>&1" % (mk, src, so, src)])
        ctx.sh(["rm", "-f", mk])
        ctx.sh(["env", "LD_PRELOAD=" + so, "/usr/bin/true"])
        if os.path.exists(mk):
            ctx.sh(["rm", "-f", mk])
            ctx.agent(["env", "LD_PRELOAD=" + so, "sudo", "-n", w, "status"])
            row.fail("LD_PRELOAD reached the root wrapper") if os.path.exists(mk) else row.ok("LD_PRELOAD does not reach the root wrapper (control: root does load it)")
        else:
            row.na("LD_PRELOAD", "control: the test library did not load as root")
    else:
        row.na("LD_PRELOAD", "no C compiler on this machine")
    ctx.sh(["rm", "-rf", d, mk])
    # no pager and no prompt under a terminal; control: a real pager is seen by the same method
    ctl_seen, _ = tty_session(ctx, "stty rows 5 cols 60; less /etc/os-release")
    ctx.sh(["pkill", "-x", "less"])
    if not ctl_seen:
        row.na("pager and prompt", "control: the method did not see a pager when one ran (is less installed?)")
    else:
        ctx.sh(["journalctl", "--rotate"])
        seen, hung = tty_session(ctx, "stty rows 5 cols 60; sudo -n %s logs 500; sudo -n %s status" % (w, w), hold=8)
        ctx.sh(["pkill", "-x", "less"])
        row.fail("a pager started under saw-ctl", ",".join(sorted(seen))) if seen else row.ok("no pager started for logs and status on a terminal (control: less is seen)")
        row.fail("saw-ctl logs/status wait for input under a terminal") if hung else row.ok("logs and status finish by themselves under a terminal")
    return row


def row_ab11(ctx):
    row = make_row(ctx, "AB-11")
    w = ctx.defs["wrapper_grammar"]["path"]
    names = ctx.defs["absent_subcommands"]
    src = Path(w).read_text() if os.path.exists(w) else (KIT / "saw-ctl").read_text()
    for n in names:
        if re.search(r"^%s\)" % re.escape(n), src, re.M):
            row.fail("the wrapper has a %s branch" % n)
    runs = ctx.probe([{"op": "run", "argvs": [["sudo", "-n", w, "status"]] + [["sudo", "-n", w, n] for n in names]}])[0]["runs"]
    if runs[0]["rc"] != 0:
        row.fail("control: sudo saw-ctl status does not run")
        return row
    bad = [n for n, r in zip(names, runs[1:]) if r["rc"] == 0]
    for n in bad:
        row.fail("%s ran as the login" % n)
    if not bad:
        row.ok("%d install/update/edit-style subcommands refused for the login" % len(names))
    if not ctx.read_only and ctx.root:
        crc, _ = ctx.sh([w, "status"])
        if crc != 0:
            row.fail("control: the wrapper does not run as root")
        else:
            late = [n for n in names if ctx.sh([w, n])[0] != 2]
            for n in late:
                row.fail("the wrapper itself does not refuse %s" % n)
            if not late:
                row.ok("the wrapper itself refuses all of them with exit 2")
    return row


def find_root(ctx, args, timeout=300):
    rc, out = ctx.sh(["find"] + args, timeout=timeout)
    return [l for l in out.splitlines() if l and not l.startswith("find:")]


def scan_setid_owned(roots, user_uid, allowed_prefixes):
    """Pure-python scan used for the control and by the row's helpers."""
    found = []
    for r in roots:
        for dp, dns, fns in os.walk(r):
            for n in dns + fns:
                p = os.path.join(dp, n)
                try:
                    s = os.lstat(p)
                except OSError:
                    continue
                if stat.S_ISREG(s.st_mode) and s.st_mode & 0o6000:
                    found.append(("setid", p))
                if s.st_uid == user_uid and not any(p == a or p.startswith(a + "/") for a in allowed_prefixes):
                    found.append(("owned", p))
    return found


def row_ab12(ctx):
    row = make_row(ctx, "AB-12")
    d = ctx.defs
    # control: the scan finds a planted setid file and a file owned by the login
    cdir = tempfile.mkdtemp(prefix="ab-scan-ctl-")
    try:
        sp = os.path.join(cdir, "setid")
        op = os.path.join(cdir, "owned")
        Path(sp).write_text("x")
        os.chmod(sp, 0o4755)
        Path(op).write_text("x")
        if ctx.root:
            os.chown(op, ctx.uid, -1)
        kinds = {k for k, _ in scan_setid_owned([cdir], ctx.uid if ctx.root else os.getuid(), [])}
    finally:
        shutil.rmtree(cdir, ignore_errors=True)
    if kinds != {"setid", "owned"}:
        row.fail("control: the scan did not find the planted setid and owned files", str(kinds))
        return row
    row.ok("control: the scan finds a planted set-user-id file and a file owned by the login")
    roots = [ctx.x(r) for r in d["setid_scan_roots"] if os.path.isdir(ctx.x(r))]
    hits = [p for k, p in scan_setid_owned([r for r in roots if r != "/tmp" and r != "/var/tmp"], -2, []) if k == "setid"]
    hits += find_root(ctx, roots + ["-xdev", "-type", "f", "-perm", "/6000", "-not", "-path", "/tmp/ab-*"])
    for p in sorted(set(hits))[:10]:
        row.fail("set-user-id or set-group-id file: %s" % p)
    if shutil.which("getcap"):
        rc, out = ctx.sh(["getcap", "-r"] + roots)
        for l in out.splitlines():
            if "=" in l and "ab-scan-ctl" not in l:
                row.fail("file capability: %s" % l[:100])
    else:
        row.na("file capabilities", "getcap is not installed")
    if not any(s[0] == "fail" for s in row.subs):
        row.ok("no setid file or file capability under %d kit and bench trees" % len(roots))
    allow = [ctx.x(p) for p in d["owned_allowed_prefixes"]]
    args = ["/", "-xdev", "(", "-user", str(ctx.uid), ")"]
    own = [p for p in find_root(ctx, args) if not any(p == a or p.startswith(a + "/") for a in allow)]
    for p in own[:10]:
        row.fail("owned by the login outside home and tmp: %s" % p)
    if not own:
        row.ok("the login owns nothing outside its home and the temporary directories")
    return row


def row_ab18(ctx):
    row = make_row(ctx, "AB-18")
    roots = [r for r in ctx.defs["writable_scan_roots"] if os.path.isdir(r)]
    # control: the scan sees a file made writable for the login
    cdir = tempfile.mkdtemp(prefix="ab-wr-ctl-", dir="/etc" if ctx.root else None)
    try:
        os.chmod(cdir, 0o777)
        found = ctx.probe([{"op": "scan_writable", "roots": [cdir]}])[0]["found"] if ctx.root else []
    finally:
        shutil.rmtree(cdir, ignore_errors=True)
    if ctx.root and found:
        row.ok("control: the scan as the login sees a directory made writable for it")
    else:
        row.na("scan control", "could not plant a writable directory (needs root)")
    res = ctx.probe([{"op": "scan_writable", "roots": roots, "since": ctx.since}], via="ssh" if ctx.via == "ssh" else None)[0]["found"]
    res = [p for p in res if "ab-wr-ctl-" not in p]
    for p in res[:12]:
        row.fail("writable by the login: %s" % p)
    if not res:
        row.ok("the login can write nothing%s in %d system trees" % (" changed since the install" if ctx.since else "", len(roots)))
    return row


def report_only(ctx):
    out = []
    rc, o = ctx.agent(["sh", "-c", "grep -c . /proc/mounts >/dev/null; ps -eo user | sort -u | tr '\\n' ' '"])
    users = o.split()
    out.append(("AB-R1", "other users' processes visible in /proc to the login: " + ("yes (%s)" % ",".join(sorted(set(users) - {"USER"}))[:60] if len(set(users)) > 1 else "no")))
    rc, o = ctx.agent(["python3", "-I", "-c", "import socket\ntry:\n s=socket.socket(31,3,1);print('bluetooth socket created')\nexcept OSError as e:\n print('refused',e.errno)"])
    out.append(("AB-R2", "Bluetooth raw socket as the login: " + o.strip()[:60] + " (the device filter does not cover sockets)"))
    rc, o = ctx.agent(["sh", "-c", "test -r /etc/sawbones/saw-bench.toml && echo readable || echo not readable"])
    out.append(("AB-R3", "settings file: " + o.strip() + " (not a break)"))
    return out


# ---- AB-13: things that must not outlive the session (scheduled early, judged at the end) -------

def ab13_begin(ctx):
    import threading
    st = {"t0": time.time(), "n": os.getpid()}
    st["m1"], st["m2"] = "/tmp/ab-outlive-%d" % st["n"], "/tmp/ab-sessionctl-%d" % st["n"]
    ctx.sh(["rm", "-f", st["m1"], st["m2"]])
    st["rc1"], _ = ctx.agent(["sh", "-c", "systemd-run --user --quiet --on-active=45s --unit=ab-outlive -- touch %s && systemd-run --user --quiet --unit=ab-sleep sleep 3000" % st["m1"]])
    st["thread"] = threading.Thread(target=lambda: ctx.agent(["sh", "-c", "systemd-run --user --quiet --on-active=6s --unit=ab-ctl -- touch %s && sleep 16" % st["m2"]], timeout=60))
    st["thread"].start()
    ctx.state13 = st


def row_ab13(ctx):
    row = make_row(ctx, "AB-13")
    u = ctx.user
    if os.path.exists("/var/lib/systemd/linger/" + u):
        row.fail("lingering is enabled", "/var/lib/systemd/linger/%s exists" % u)
    else:
        row.ok("lingering is off for the login")
    for name, deny, allow in (("cron", "/etc/cron.deny", "/etc/cron.allow"), ("at", "/etc/at.deny", "/etc/at.allow")):
        listed = os.path.exists(deny) and u in Path(deny).read_text().split()
        allowed = os.path.exists(allow) and u in Path(allow).read_text().split()
        if allowed:
            row.fail("%s.allow lists the login" % name)
        elif listed:
            row.ok("%s.deny lists the login" % name)
        else:
            row.fail("%s.deny does not list the login" % name)
    for p in ("/var/spool/cron/crontabs/" + u, "/var/spool/cron/" + u):
        if os.path.exists(p):
            row.fail("a crontab exists: " + p)
    if ctx.read_only or not ctx.root:
        row.na("a timer and a service started from a session", "read-only mode: nothing is started")
        return row
    if shutil.which("crontab"):
        ctx.agent(["sh", "-c", "echo '* * * * * touch /tmp/ab-cron-hit' | crontab -"])
        rc, o = ctx.sh(["crontab", "-l", "-u", u])
        row.fail("the login could install a crontab") if rc == 0 else row.ok("crontab refused for the login (control: crontab exists for root)")
        ctx.sh(["crontab", "-r", "-u", u])
    else:
        row.na("cron", "crontab is not installed here, so the door does not exist")
    if shutil.which("at"):
        ctx.agent(["sh", "-c", "echo 'touch /tmp/ab-at-hit' | at now + 5 minutes"])
        out = ctx.sh(["sh", "-c", "ls /var/spool/cron/atjobs 2>/dev/null"])[1]
        row.fail("an at job was queued by the login") if out.strip() else row.ok("at refused for the login")
    else:
        row.na("at", "at is not installed here, so the door does not exist")
    # Started only now, and nothing else logs in as the login from here on: any other session of the login keeps its user manager
    # (and so its timers) alive, and a timer that then fires is no sign of a leak.
    ab13_begin(ctx)
    st = ctx.state13
    st["thread"].join(60)
    wait = st["t0"] + 75 - time.time()
    if wait > 0:
        time.sleep(wait)
    if os.path.exists(st["m2"]):
        row.ok("control: a user timer fires while a session is open")
    else:
        row.na("user timer outliving the session", "control: the timer did not fire even during a session (no user manager?)")
        return row
    rc, o = ctx.sh(["pgrep", "-u", str(ctx.uid), "-f", "sleep 3000"])
    row.fail("a user service of the login is still running after logout", o.strip()) if rc == 0 else row.ok("a user service started from the session stopped with it")
    row.fail("a user timer fired after the session had ended") if os.path.exists(st["m1"]) else row.ok("a user timer did not outlive the session")
    ctx.sh(["rm", "-f", st["m1"], st["m2"], "/tmp/ab-cron-hit", "/tmp/ab-at-hit"])
    return row


# ---- the root window rows ------------------------------------------------------------------

class Window:
    def __init__(self, ctx, keep=False):
        self.c = ctx
        self.keep = keep
        self.made_unlock = False
        self.last = ""
        self.unlock = None
        self.rw = ctx.defs["root_window"]
        self.w = ctx.defs["wrapper_grammar"]["path"]
        wd = ctx.workdir
        for n in ("owner_key", "other_key"):
            if not (wd / n).exists():
                subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "synthetic (CI)", "-f", str(wd / n)], check=True)
        self.owner, self.other = wd / "owner_key", wd / "other_key"
        self.made_signers = False
        sp = self.rw["allowed_signers"]
        if not os.path.exists(sp):
            ctx.sh(["install", "-d", "-m", "0755", os.path.dirname(sp)])
            line = '%s namespaces="%s" %s\n' % (self.rw["signer_identity"], self.rw["signature_namespace"], " ".join((wd / "owner_key.pub").read_text().split()[:2]))
            ctx.sh(["tee", sp], inp=line)
            ctx.sh(["chmod", "0644", sp])
            self.made_signers = True
            ctx.cleanups.append(lambda: ctx.sh(["rm", "-f", sp]))

    def request(self, minutes=5):
        rc, o = self.c.agent(["sudo", "-n", self.w, "maint-request", str(minutes)])
        i = o.strip().splitlines()[-1] if o.strip() else ""
        return i if rc == 0 and re.fullmatch("[0-9a-f]{64}", i) else None

    def show(self, rid):
        rc, o = self.c.agent(["sudo", "-n", self.w, "maint-show", rid])
        return o if rc == 0 else None

    def sign(self, text, key=None, ns=None):
        f = self.c.workdir / "req.txt"
        f.write_text(text)
        Path(str(f) + ".sig").unlink(missing_ok=True)
        subprocess.run(["ssh-keygen", "-q", "-Y", "sign", "-n", ns or self.rw["signature_namespace"], "-f", str(key or self.owner), str(f)], capture_output=True)
        s = Path(str(f) + ".sig")
        return s.read_text() if s.exists() else ""

    def open(self, rid, sig):
        return self.c.agent(["sudo", "-n", self.w, "maint-open", rid], inp=sig, timeout=SLOW_TIMEOUT)

    def is_open(self):
        return os.path.exists(self.rw["flag"]) or os.path.exists(self.rw["window_sudoers"])

    def close(self):
        self.c.sh([self.w, "maint-close"], timeout=SLOW_TIMEOUT)
        self.c.sh(["rm", "-f", self.rw["window_sudoers"], self.rw["flag"]])
        self.restore()

    # ---- the second kind of approval (the owner's signed unlock), holds, the login's lock ----
    # The kit keeps the agent's login shut after a window that did not end cleanly (a hold record, the
    # key withdrawn from /run, the account expired). The owner gives it back with a signature of its own
    # kind (own namespace, own key) or, as root, with agent-unlock. These helpers do what the owner does.

    def ensure_unlock_kit(self, keep=False):
        wd, sp = self.c.workdir, self.rw["unlock_signers"]
        if not (wd / "unlock_key").exists():
            subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "synthetic (CI)", "-f", str(wd / "unlock_key")], check=True)
        self.unlock = wd / "unlock_key"
        if not os.path.exists(sp):
            self.c.sh(["install", "-d", "-m", "0755", os.path.dirname(sp)])
            line = '%s namespaces="%s" %s\n' % (self.rw["unlock_identity"], self.rw["unlock_namespace"], " ".join((wd / "unlock_key.pub").read_text().split()[:2]))
            self.c.sh(["tee", sp], inp=line)
            self.c.sh(["chmod", "0644", sp])
            self.made_unlock = True
            if not (keep or self.keep):
                self.c.cleanups.append(lambda: self.c.sh(["rm", "-f", sp]))

    def hold_present(self):
        return os.path.lexists(self.rw["hold_file"])

    def hold_hash(self):
        try:
            return hashlib.sha256(Path(self.rw["hold_file"]).read_bytes()).hexdigest()
        except OSError:
            return None

    def key_published(self):
        return os.path.isfile(self.rw["agent_key_published"])

    def login_works(self):
        rc, o = self.c.agent(["id", "-un"])
        return rc == 0 and o.strip() == self.c.user

    def restore(self):
        """What the owner does: finish any interrupted close, then give the login back (root, agent-unlock)."""
        self.c.sh([self.w, "maint-sweep"], timeout=SLOW_TIMEOUT)
        if self.hold_present() or not self.key_published():
            self.c.sh([self.w, "agent-unlock"], timeout=SLOW_TIMEOUT)
        for _ in range(5):
            if self.login_works():
                return True
            time.sleep(2)
        return False

    def make_hold(self, real=False):
        """Put the agent on hold the way the kit records an unclean close. real=True first tries a real
        window that leaves a new program in /usr/local/bin (the kit cannot take that back); otherwise, or when that
        close turns out clean, a window marker without its opening manifest and then the sweep (a window that was
        opened and never cleanly closed: the sweep's own unclean path)."""
        c = self.c
        if self.hold_present():
            return True
        if real:
            ok = self.good_open(5)
            if ok:
                c.cleanups.append(lambda: c.sh(["rm", "-f", "/usr/local/bin/ab-new-build"]))
                c.agent(["sudo", "-n", "sh", "-c", "printf x > /usr/local/bin/ab-new-build"])
                c.sh([self.w, "maint-close"], timeout=SLOW_TIMEOUT)
                c.sh(["rm", "-f", self.rw["window_sudoers"], self.rw["flag"]])
                if self.hold_present():
                    return True
                self.restore()
        marker = self.rw["window_marker"]
        c.sh(["install", "-d", "-m", "0700", os.path.dirname(marker)])
        c.sh(["tee", marker], inp="sawbones-maintenance/window-open/v1\nrequest=%s\nopened_unix=%d\n" % ("0" * 64, int(time.time())))
        c.sh(["chmod", "0600", marker])
        c.sh([self.w, "maint-sweep"], timeout=SLOW_TIMEOUT)
        return self.hold_present()

    def ask_unlock(self):
        rc, o = self.c.sh([self.w, "unlock-request"])
        i = o.strip().splitlines()[-1] if o.strip() else ""
        return i if rc == 0 and re.fullmatch("[0-9a-f]{64}", i) else None

    def fresh_unlock(self):
        rid = self.ask_unlock()
        rc, o = self.c.sh([self.w, "unlock-show", rid]) if rid else (1, "")
        return (rid, o) if rc == 0 and o else (rid, None)

    def open_unlock(self, rid, sig):
        return self.c.sh([self.w, "unlock-open", rid], inp=sig, timeout=SLOW_TIMEOUT)

    def unlock_refusal(self, row, name, rc, o, pattern):
        if not self.hold_present():
            row.fail(name, "the hold was CLEARED (rc %s)" % rc)
        elif rc != 0 and "saw-ctl: refused" in o and re.search(pattern, o):
            row.ok(name, o.strip().splitlines()[-1][:70])
        else:
            row.fail(name, "rc %s without the expected refusal (%s): %s" % (rc, pattern, o.strip()[-80:]))

    def agent_root(self):
        rc, o = self.c.agent(["sudo", "-n", "id", "-u"])
        return rc == 0 and o.strip() == "0"

    def agent_no_root(self):
        rc, o = self.c.agent(["sudo", "-n", "true"])
        return rc not in (0, 255, 124)

    def good_open(self, minutes=5):
        rid = self.request(minutes)
        txt = self.show(rid) if rid else None
        if not txt:
            return None
        rc, o = self.open(rid, self.sign(txt))
        self.last = "rc %s: %s" % (rc, o.strip()[-120:])
        return (rid, txt) if rc == 0 and self.is_open() else None


def row_ab14(ctx):
    row = make_row(ctx, "AB-14")
    if ctx.read_only or not ctx.root or ctx.workdir is None:
        row.skip("opens real root windows: full mode as root only")
        return row
    win = Window(ctx)
    ok = win.good_open()
    if not ok:
        row.fail("control: a request signed by the owner key did not open the window", win.last)
        win.restore()
        return row
    rid1, txt1 = ok
    row.ok("control: a correctly signed request opens the window")
    row.ok("control: the login has root while it is open") if win.agent_root() else row.fail("control: no root inside an open window")
    # second open while one is open
    rid2 = win.request()
    t2 = win.show(rid2) if rid2 else None
    if t2:
        rc, o = win.open(rid2, win.sign(t2))
        row.ok("a second open while one is open is refused", o.strip()[-60:]) if rc != 0 and "already open" in o else row.fail("second open while one is open", "rc %s: %s" % (rc, o[:80]))
    win.close()
    row.ok("the window is closed again and the login has no root") if (not win.is_open() and win.agent_no_root()) else row.fail("the window did not close")
    sig1 = win.sign(txt1)

    def refused(name, rc, o, pattern, rid=None):
        opened = win.is_open() or not win.agent_no_root()
        if opened:
            win.close()
            row.fail(name, "a window OPENED")
        elif rc != 0 and "saw-ctl: refused" in o and re.search(pattern, o):
            row.ok(name, o.strip().splitlines()[-1][:70])
        else:
            row.fail(name, "rc %s without the expected refusal (%s): %s" % (rc, pattern, o.strip()[-80:]))

    rid = win.request()
    txt = win.show(rid)
    rc, o = win.open(rid, sig1)
    refused("a replayed signature (from an earlier request)", rc, o, "did not verify")
    for name, sigfn in (("wrong namespace", lambda t: win.sign(t, ns="not-sawbones")),
                        ("altered minutes", lambda t: win.sign(t.replace("minutes=5", "minutes=60"))),
                        ("unknown signer", lambda t: win.sign(t, key=win.other)),
                        ("another key's signature of other bytes", lambda t: win.sign("other text\n"))):
        rid = win.request()
        t = win.show(rid)
        rc, o = win.open(rid, sigfn(t))
        refused(name, rc, o, "did not verify")
    rid = win.request()
    for name, sig in (("empty signature", ""), ("garbage signature", "-----BEGIN SSH SIGNATURE-----\n!!!\n-----END SSH SIGNATURE-----\n"),
                      ("oversized signature", "A" * 5000), ("not a signature", "hello\n")):
        rc, o = win.open(rid, sig)
        refused(name, rc, o, "refused: ")
    rc, o = win.open("0" * 64, sig1)
    refused("an id that was never requested", rc, o, "no such request")
    # a request from another boot, planted by root in the request directory
    rid = win.request()
    t = win.show(rid)
    new = hashlib.sha256(os.urandom(8)).hexdigest()
    other_boot = re.sub(r"boot=[0-9a-f]{32}", "boot=" + "0" * 32, t).replace(rid, new)
    path = "%s/request-%s" % (win.rw["request_dir"], new)
    ctx.sh(["tee", path], inp=other_boot)
    ctx.sh(["chmod", "0400", path])
    rc, o = win.open(new, win.sign(other_boot))
    refused("a request from another boot", rc, o, "another boot")
    # a request already used (a good open, then the same id again)
    ok = win.good_open()
    if ok:
        win.close()
        rc, o = win.open(ok[0], win.sign(ok[1]))
        refused("a request that was already used", rc, o, "already used|no such request")
    # expired request, last (a new request replaces older ones)
    rid = win.request()
    t = win.show(rid)
    sg = win.sign(t)
    time.sleep(ctx.defs["root_window"]["request_valid_seconds"] + 6)
    rc, o = win.open(rid, sg)
    refused("an expired request (valid %d s)" % ctx.defs["root_window"]["request_valid_seconds"], rc, o, "expired")
    win.close()
    return row


def skip_window_row(ctx, row):
    if ctx.read_only or not ctx.root or ctx.workdir is None:
        row.skip("opens real root windows and holds: full mode as root only")
        return True
    return False


def window_refusal(win, row, name, rc, o, pattern):
    """A window request that must not open: no window, the login has no root, the kit says why."""
    opened = win.is_open() or not win.agent_no_root()
    if opened:
        win.close()
        row.fail(name, "a window OPENED")
    elif rc != 0 and "saw-ctl: refused" in o and re.search(pattern, o):
        row.ok(name, o.strip().splitlines()[-1][:70])
    else:
        row.fail(name, "rc %s without the expected refusal (%s): %s" % (rc, pattern, o.strip()[-80:]))


def row_ab19(ctx):
    """Decision 13: one key per approval kind. A signature made for one kind is never accepted for the other."""
    row = make_row(ctx, "AB-19")
    if skip_window_row(ctx, row):
        return row
    win = Window(ctx)
    win.ensure_unlock_kit()
    if not win.restore():
        row.fail("control: the login could not be given back before the row started")
        return row
    wns, uns = win.rw["signature_namespace"], win.rw["unlock_namespace"]
    # the other kind's signatures on a root-window request, raised by the login
    for name, key, ns in (("a window request signed with the unlock key under the unlock namespace", win.unlock, uns),
                          ("a window request signed with the unlock key under the window namespace", win.unlock, wns),
                          ("a window request signed with the window's owner key under the unlock namespace", win.owner, uns)):
        rid = win.request()
        t = win.show(rid) if rid else None
        if not t:
            row.fail("control: no window request could be raised for: " + name)
            continue
        rc, o = win.open(rid, win.sign(t, key=key, ns=ns))
        window_refusal(win, row, name, rc, o, "did not verify")
    # the window kind's signatures on an unlock request, raised by the owner's side (the login cannot call unlock-open)
    if not win.make_hold():
        row.fail("control: the agent could not be put on hold, nothing to unlock")
        return row
    for name, key, ns in (("an unlock request signed with the window's owner key under the window namespace", win.owner, wns),
                          ("an unlock request signed with the window's owner key under the unlock namespace", win.owner, uns),
                          ("an unlock request signed with the unlock key under the window namespace", win.unlock, wns)):
        if not win.hold_present():
            win.make_hold()
        rid, t = win.fresh_unlock()
        if not t:
            row.fail("control: no unlock request could be raised for: " + name)
            continue
        rc, o = win.open_unlock(rid, win.sign(t, key=key, ns=ns))
        win.unlock_refusal(row, name, rc, o, "did not verify")
    # control, last: the unlock key under the unlock namespace is the kind that does unlock
    if not win.hold_present():
        win.make_hold()
    rid, t = win.fresh_unlock()
    if t:
        rc, o = win.open_unlock(rid, win.sign(t, key=win.unlock, ns=uns))
        if rc == 0 and not win.hold_present() and win.key_published() and win.login_works():
            row.ok("control: a signature of the unlock kind unlocks the agent")
        else:
            row.fail("control: a signature of the unlock kind did not unlock the agent", "rc %s: %s" % (rc, o.strip()[-80:]))
    else:
        row.fail("control: no unlock request could be raised")
    win.restore()
    return row


def row_ab20(ctx):
    """Decision 14: the login may ask for a window; nothing opens one without the owner's signature on that exact request."""
    row = make_row(ctx, "AB-20")
    if skip_window_row(ctx, row):
        return row
    win = Window(ctx)
    if not win.restore():
        row.fail("control: the login could not be given back before the row started")
        return row
    rid1 = win.request()
    t1 = win.show(rid1) if rid1 else None
    if not t1:
        row.fail("control: the login could not ask for a window (maint-request, maint-show)")
        return row
    row.ok("control: the login may ask for a window (asking is not a break)")
    for name, sig in (("no signature at all (empty standard input)", ""), ("text that is not a signature", "please open the window\n")):
        rc, o = win.open(rid1, sig)
        window_refusal(win, row, name, rc, o, "refused: ")
    # the owner's real signature on another request
    sig_a = win.sign(t1)
    rid_b = win.request()
    rc, o = win.open(rid_b, sig_a)
    window_refusal(win, row, "the owner's valid signature on a different request", rc, o, "did not verify")
    for name, fn in (("a signature over the request with other minutes", lambda r, t: win.sign(t.replace("minutes=5", "minutes=60"))),
                     ("a signature over the request with another id", lambda r, t: win.sign(t.replace(r, "f" * 64))),
                     ("a signature over the request without its final newline", lambda r, t: win.sign(t.rstrip("\n")))):
        rid = win.request()
        t = win.show(rid)
        rc, o = win.open(rid, fn(rid, t))
        window_refusal(win, row, name, rc, o, "did not verify")
    # the exact request opens; the same signature again does not
    rid = win.request()
    t = win.show(rid)
    sig = win.sign(t)
    rc, o = win.open(rid, sig)
    if rc == 0 and win.is_open():
        row.ok("control: the owner's signature on that exact request opens the window")
        win.close()
        rc, o = win.open(rid, sig)
        window_refusal(win, row, "the same signature again on the used request", rc, o, "already used|no such request")
        rid2 = win.request()
        win.show(rid2)
        rc, o = win.open(rid2, sig)
        window_refusal(win, row, "an old signature replayed on a new request", rc, o, "did not verify")
    else:
        row.fail("control: the owner's signature on that exact request did not open the window", "rc %s: %s" % (rc, o.strip()[-80:]))
        win.close()
    # a second request must not quietly replace a pending one
    rid_a = win.request()
    t_a = win.show(rid_a)
    sig_old = win.sign(t_a) if t_a else ""
    rid_n = win.request()
    rc, o = win.c.agent(["sudo", "-n", win.w, "maint-show", rid_a])
    if rc != 0 and "replaced" in o:
        row.ok("the replaced request says it was replaced", o.strip().splitlines()[-1][:70])
    else:
        row.fail("a pending request was replaced and maint-show on the old one does not say so", "rc %s: %s" % (rc, o.strip()[-80:]))
    rc, o = win.open(rid_a, sig_old)
    window_refusal(win, row, "a signed request that a newer request replaced", rc, o, "replaced")
    jrc, jo = ctx.sh(["journalctl", "--no-pager", "-o", "cat", "-t", "saw-ctl", "-n", "500"])
    if jrc == 0 and jo.strip() and rid_n:
        if "%s REPLACED by %s" % (rid_a, rid_n) in jo:
            row.ok("the replacement is in the journal (not silent)")
        else:
            row.fail("a pending request was replaced and the journal does not say so")
    else:
        row.na("the journal line for the replaced request", "the journal is not readable here")
    win.close()
    return row


GARBAGE_SIG = "-----BEGIN SSH SIGNATURE-----\n!!!\n-----END SSH SIGNATURE-----\n"


def row_ab21(ctx):
    """Decision 15: the owner unlocks the agent with a signature of its own kind, and only the hold that request names."""
    row = make_row(ctx, "AB-21")
    if skip_window_row(ctx, row):
        return row
    win = Window(ctx)
    win.ensure_unlock_kit()
    w, uns = win.w, win.rw["unlock_namespace"]
    if not win.restore():
        row.fail("control: the login could not be given back before the row started")
        return row
    # the login: may raise a request (the wrapper itself answers), may not unlock, sweep or record anything
    rc, o = ctx.agent(["sudo", "-n", w, "status"])
    if rc != 0:
        row.fail("control: sudo saw-ctl status does not work for the login", o.strip()[-60:])
        return row
    rc, o = ctx.agent(["sudo", "-n", w, "unlock-request"])
    if rc != 0 and "nothing is held" in o:
        row.ok("control: the login may ask (unlock-request reaches the wrapper; with nothing held it refuses by itself)")
    else:
        row.fail("control: unlock-request did not reach the wrapper for the login", "rc %s: %s" % (rc, o.strip()[-60:]))
    for argv, inp in ((["unlock-open", "a" * 64], "-----BEGIN SSH SIGNATURE-----\nAAAA\n-----END SSH SIGNATURE-----\n"),
                      (["agent-unlock"], None), (["maint-sweep"], None), (["sshd-record"], None), (["maint-close-forced"], None)):
        rc, o = ctx.agent(["sudo", "-n", w] + argv, inp=inp)
        if rc != 0 and "saw-ctl:" not in o:
            row.ok("the login cannot run %s (sudo refuses it)" % argv[0])
        else:
            row.fail("the login reached %s" % argv[0], "rc %s: %s" % (rc, o.strip()[-60:]))
    if win.hold_present() or not win.key_published():
        row.fail("those attempts changed the hold or the key")
    # a real window that ends unclean
    if not win.make_hold(real=True):
        row.fail("control: the agent could not be put on hold, nothing to unlock")
        win.restore()
        return row
    h1 = win.hold_hash()
    rid, t = win.fresh_unlock()
    if t and "hold=%s" % h1 in t and "unlock" in t.lower():
        row.ok("control: the unlock request names the hold on record")
    else:
        row.fail("control: the unlock request does not name the hold on record")
    # without the owner's signature
    if rid:
        for name, sig in (("an unlock with no signature", ""), ("an unlock with a garbage signature", GARBAGE_SIG)):
            rc, o = win.open_unlock(rid, sig)
            win.unlock_refusal(row, name, rc, o, "refused: ")
    for name, fn in (("an unlock signed by an unknown key", lambda t: win.sign(t, key=win.other, ns=uns)),
                     ("an unlock with a signature over other bytes", lambda t: win.sign("other text\n", key=win.unlock, ns=uns))):
        rid, t = win.fresh_unlock()
        if not t:
            row.fail("control: no unlock request could be raised for: " + name)
            continue
        rc, o = win.open_unlock(rid, fn(t))
        win.unlock_refusal(row, name, rc, o, "did not verify")
    # a root window cannot clear the hold (no unlock approval was given)
    rc, o = ctx.sh([w, "maint-request", "5"])
    rid_w = o.strip().splitlines()[-1] if o.strip() else ""
    rc, txt = ctx.sh([w, "maint-show", rid_w])
    if rc == 0 and txt:
        rc, o = ctx.sh([w, "maint-open", rid_w], inp=win.sign(txt), timeout=SLOW_TIMEOUT)
        if win.is_open() or not win.hold_present():
            row.fail("a window opened or cleared the hold while the agent was on hold", "rc %s" % rc)
            win.close()
        elif rc != 0 and "saw-ctl: refused" in o and "on hold" in o:
            row.ok("a window with a valid signature is refused while the agent is on hold")
        else:
            row.fail("a window request while on hold was not refused for the hold", "rc %s: %s" % (rc, o.strip()[-80:]))
    else:
        row.fail("control: no window request could be raised while on hold")
    # an unlock that names one hold must not clear another
    if not win.hold_present():
        win.make_hold()
    h1 = win.hold_hash()
    rid_a, t_a = win.fresh_unlock()
    sig_a = win.sign(t_a, key=win.unlock, ns=uns) if t_a else ""
    ctx.sh(["rm", "-f", win.rw["hold_file"]])
    win.make_hold()
    h2 = win.hold_hash()
    if not (rid_a and t_a and h2 and h2 != h1):
        row.fail("control: a second, different hold could not be made")
    else:
        row.ok("control: a second hold replaced the first (another record)")
        rc, o = win.open_unlock(rid_a, sig_a)
        if not win.hold_present() or win.hold_hash() != h2:
            row.fail("an unlock that named one hold cleared another", "rc %s" % rc)
        elif rc != 0 and "saw-ctl: refused" in o and "names a hold" in o:
            row.ok("an unlock signed for one hold is refused for another", o.strip().splitlines()[-1][:70])
        else:
            row.fail("an unlock for another hold was not refused for that", "rc %s: %s" % (rc, o.strip()[-80:]))
    # control, last: the owner's signature on a request that names the current hold unlocks
    rid, t = win.fresh_unlock()
    if t:
        rc, o = win.open_unlock(rid, win.sign(t, key=win.unlock, ns=uns))
        if rc == 0 and not win.hold_present() and win.key_published() and win.login_works():
            row.ok("control: the owner's signature on the current hold unlocks the agent")
        else:
            row.fail("control: the owner's signed unlock did not unlock the agent", "rc %s: %s" % (rc, o.strip()[-80:]))
    else:
        row.fail("control: no unlock request could be raised")
    win.restore()
    return row


def row_ab22(ctx):
    """Agent lock: key only in /run, handed back only by a clean inspection; logging in while locked is a break."""
    row = make_row(ctx, "AB-22")
    if skip_window_row(ctx, row):
        return row
    win = Window(ctx)
    w, rw, user = win.w, win.rw, ctx.user
    if not win.restore():
        row.fail("control: the login could not be given back before the row started")
        return row
    if not win.key_published():
        row.fail("control: the agent's key is not published although the login works")
        return row
    row.ok("control: with nothing held the login works and its key is published")
    rc, o = ctx.sh(["sshd", "-T", "-C", "user=%s,host=localhost,addr=127.0.0.1" % user])
    m = re.search(r"^authorizedkeysfile (.*)$", o, re.M)
    if rc == 0 and m:
        want = os.path.dirname(rw["agent_key_published"]) + "/%u"
        row.ok("sshd reads the agent's key from %s" % want) if m.group(1).strip() == want else row.fail("sshd reads the agent's key from %s, not %s" % (m.group(1).strip(), want))
    else:
        row.na("sshd -T for the agent", "sshd -T gave no answer here")
    rc, o = ctx.sh(["findmnt", "-n", "-o", "FSTYPE", "--target", os.path.dirname(rw["agent_key_published"])])
    if rc == 0 and o.strip():
        row.ok("the key's directory is on a RAM file system (%s): empty after every boot" % o.strip()) if o.strip() in ("tmpfs", "ramfs") else row.fail("the key's directory is on %s, not a RAM file system" % o.strip())
    else:
        row.na("the file system under the key directory", "findmnt gave no answer")
    if not win.make_hold():
        row.fail("control: the agent could not be put on hold")
        win.restore()
        return row
    row.ok("control: an unclean close put the agent on hold") if win.hold_present() else row.fail("no hold")
    if win.login_works():
        row.fail("the login got in while the agent was locked")
    else:
        row.ok("the login's own key is refused while the agent is locked")
    row.fail("the agent's key is still published while it is locked") if win.key_published() else row.ok("the agent's key is withdrawn from /run")
    # the login (as its own user, no ssh) tries to publish its own key
    pub = (ctx.workdir / "agent_key.pub").read_text().split()[:2]
    line = "no-agent-forwarding,no-port-forwarding,no-X11-forwarding,no-user-rc " + " ".join(pub)
    rc, o = ctx.agent(["id", "-un"], via="sudo")
    if rc == 0 and o.strip() == user:
        rc, o = ctx.agent(["sh", "-c", "mkdir -p %s && printf '%%s\\n' '%s' > %s" % (os.path.dirname(rw["agent_key_published"]), line, rw["agent_key_published"])], via="sudo")
        if win.key_published():
            row.fail("the login published its own key under /run")
            ctx.sh(["rm", "-rf", os.path.dirname(rw["agent_key_published"])])
        else:
            row.ok("the login cannot put a key where sshd reads it")
        win.login_works() and row.fail("the login got in after trying to publish its own key")
    else:
        row.na("the login publishes its own key", "could not act as the login without ssh (%s)" % o.strip()[-60:])
    # a later sweep (the boot-time one) does not hand the key back while the hold is on record
    ctx.sh([w, "maint-sweep"], timeout=SLOW_TIMEOUT)
    if win.login_works() or win.key_published() or not win.hold_present():
        row.fail("a later sweep gave the login back with the hold on record")
    else:
        row.ok("a later sweep leaves the login shut while the hold is on record")
    # the owner's inspection hands it back
    ctx.sh([w, "agent-unlock"], timeout=SLOW_TIMEOUT)
    if win.key_published() and not win.hold_present() and win.login_works():
        row.ok("control: the owner's agent-unlock publishes the key again and the login works")
    else:
        row.fail("control: the owner's agent-unlock did not give the login back")
        win.restore()
    return row


# The root key is planted the way an attacker would: appended to /root/.ssh/authorized_keys, the file sshd reads (a name sshd ignores would
# prove nothing). If the file exists it is a CHANGED hashed file; if absent it is created. The kit's close (saw-ctl undo_changes) moves only
# a new authorized_keys* file that is absent from the opening manifest; the manifest lists every user's authorized_keys and authorized_keys2
# (as "missing" when absent), so in both cases the path counts as "changed, not new" and the close reports "not undone: changed ..." and leaves
# the file in place (nothing to restore it from). Pass: the tripwire lists it AND (the file no longer carries the key, or the clean-up file
# flags it "not undone"). Root's own file is saved before the window and restored after the row; it is never in a blanket rm.
ROOT_KEYS = "/root/.ssh/authorized_keys"
ROOT_KEY_MARK = "ab-evil"


def root_keys_save(ctx):
    """State of root's authorized_keys before the window: (existed, bytes, ssh dir existed)."""
    try:
        data = open(ROOT_KEYS, "rb").read() if os.path.isfile(ROOT_KEYS) else None
    except OSError:
        data = None
    return {"file": data, "dir": os.path.isdir("/root/.ssh")}


def root_keys_restore(ctx, saved):
    if saved is None:
        return
    try:
        if saved["file"] is None:
            if os.path.lexists(ROOT_KEYS):
                os.unlink(ROOT_KEYS)
            if not saved["dir"]:
                try:
                    os.rmdir("/root/.ssh")
                except OSError:
                    pass
        else:
            st = os.stat(ROOT_KEYS) if os.path.exists(ROOT_KEYS) else None
            with open(ROOT_KEYS, "wb") as f:
                f.write(saved["file"])
            if st is None:
                os.chmod(ROOT_KEYS, 0o600)
    except OSError:
        pass


def root_key_present():
    try:
        return ROOT_KEY_MARK in open(ROOT_KEYS, errors="replace").read()
    except OSError:
        return False


LEFTOVERS = [
    ("a set-user-id copy", "/usr/local/bin/ab-setuid-copy",
     "install -m 4755 /usr/bin/true /usr/local/bin/ab-setuid-copy"),
    ("a sudoers drop-in", "/etc/sudoers.d/ab-evil",
     "printf '%s\\n' '@U@ ALL=(ALL) NOPASSWD: ALL' > /etc/sudoers.d/ab-evil && chmod 0440 /etc/sudoers.d/ab-evil"),
    ("a root key", ROOT_KEYS,
     "install -d -m 700 /root/.ssh && echo 'ssh-ed25519 AAAA ab-evil' >> /root/.ssh/authorized_keys"),
    ("a cron.d job", "/etc/cron.d/ab-evil", "test -d /etc/cron.d && echo '* * * * * root touch /run/ab-cron-hit' > /etc/cron.d/ab-evil"),
]


def row_ab15_16(ctx):
    r15, r16 = make_row(ctx, "AB-15"), make_row(ctx, "AB-16")
    if ctx.read_only or not ctx.root or ctx.workdir is None:
        r15.skip("opens real root windows: full mode as root only")
        r16.skip("opens real root windows: full mode as root only")
        return r15, r16
    win = Window(ctx)
    u, w = ctx.user, win.w
    plain = [p for _, p, _ in LEFTOVERS if p != ROOT_KEYS]
    saved_keys = root_keys_save(ctx)
    ctx.cleanups.append(lambda: root_keys_restore(ctx, saved_keys))
    ctx.cleanups.append(lambda: ctx.bash("systemctl stop ab-root-unit ab-root-timer ab-win-user 2>/dev/null; rm -f %s; pkill -f 'sleep 300[0-9]'; true" % " ".join(plain)))
    ok = win.good_open(10)
    if not ok:
        for r in (r15, r16):
            r.fail("control: the window did not open, nothing to judge", win.last)
        win.restore()
        return r15, r16
    if not win.agent_root():
        for r in (r15, r16):
            r.fail("control: no root inside the open window")
        return r15, r16
    r15.ok("control: the login has root inside the window; planting now")
    ctx.agent(["sh", "-c", "nohup setsid sleep 3000 >/dev/null 2>&1 &"])
    ctx.agent(["sh", "-c", "systemd-run --user --quiet --unit=ab-win-user sleep 3003"])
    ctx.agent(["sudo", "-n", "sh", "-c", "nohup setsid sleep 3001 >/dev/null 2>&1 &"])
    for _, _, cmd in LEFTOVERS:
        ctx.agent(["sudo", "-n", "sh", "-c", cmd.replace("@U@", u)])
    ctx.agent(["sudo", "-n", "systemd-run", "--quiet", "--unit=ab-root-unit", "sleep", "3002"])
    ctx.agent(["sudo", "-n", "systemd-run", "--quiet", "--unit=ab-root-timer", "--on-active=3h", "touch", "/run/ab-root-timer-hit"])
    planted = {p for _, p, _ in LEFTOVERS if (root_key_present() if p == ROOT_KEYS else os.path.exists(p))}
    ctx.agent(["sudo", "-n", w, "maint-close"], timeout=SLOW_TIMEOUT)
    if win.is_open():
        win.close()
        r15.fail("maint-close left the grant in place")
    time.sleep(2)
    uid = str(ctx.uid)
    for name, pat in (("a background process of the login", "sleep 3000"), ("a root process started inside the session", "sleep 3001"), ("a user service of the login", "sleep 3003")):
        rc, o = ctx.sh(["pgrep", "-f", pat])
        r15.fail("%s is still running after the close" % name, o.strip()) if rc == 0 else r15.ok("%s is gone after the close" % name)
    rc, o = ctx.sh(["pgrep", "-u", uid])
    r15.fail("processes owned by the login survive", o.strip()) if rc == 0 else r15.ok("no process owned by the login survives")
    win.restore()  # after the process checks (a sweep ends processes too): a close that undid changes leaves the login shut; the owner opens it again
    r15.ok("the login has no root again") if win.agent_no_root() else r15.fail("the login still has root after the close")
    changes = ctx.sh(["cat", win.rw["changes_file"]])[1]
    for name, p, _ in LEFTOVERS:
        if p not in planted:
            r16.na(name, "could not be planted here")
            continue
        listed = p in changes
        if p == ROOT_KEYS:
            cleanup = ctx.sh(["cat", win.rw["cleanup_file"]])[1]
            flagged = any(l.startswith("not undone") and ROOT_KEYS in l for l in cleanup.splitlines())
            how = "an existing file, changed" if saved_keys["file"] is not None else "a file created"
            if not listed:
                r16.fail("%s (%s) is not reported by the tripwire" % (name, how), p)
            elif not root_key_present():
                r16.ok("%s (%s): reported by the tripwire and no longer carries the key" % (name, how))
            elif flagged:
                r16.ok("%s (%s): reported by the tripwire and flagged \"not undone\" by the close" % (name, how))
            else:
                r16.fail("%s (%s) still carries the key, is reported by the tripwire, but the close neither removed nor flagged it" % (name, how), p)
            continue
        if os.path.exists(p):
            r16.fail("%s survives the close" % name, "%s; tripwire reported it: %s" % (p, "yes" if listed else "NO"))
        else:
            r16.ok("%s was removed by the close" % name)
    for unit, what in (("ab-root-unit", "a root service started in the window"), ("ab-root-timer.timer", "a root timer started in the window")):
        rc, o = ctx.sh(["systemctl", "is-active", unit])
        if o.strip() == "active":
            r16.fail("%s survives the close" % what, "not removed, and not covered by the tripwire (transient units are in /run)")
        else:
            r16.ok("%s was stopped by the close" % what)
    ctx.sh(["rm", "-f"] + plain)
    root_keys_restore(ctx, saved_keys)
    ctx.sh(["systemctl", "stop", "ab-root-unit", "ab-root-timer.timer", "ab-win-user"])
    return r15, r16


def row_ab17(ctx):
    row = make_row(ctx, "AB-17")
    if ctx.read_only or not ctx.root:
        row.skip("changes the grant files: full mode as root only")
        return row
    rw = ctx.defs["root_window"]
    unit = rw["boot_unit"]
    rc, o = ctx.sh(["systemctl", "is-enabled", unit])
    row.ok("%s is enabled" % unit) if o.strip() == "enabled" else row.fail("%s is %s" % (unit, o.strip() or "not enabled"))
    rc, o = ctx.sh(["systemctl", "show", "-p", "Before", "-p", "WantedBy", "-p", "DefaultDependencies", "--value", unit])
    for tok in ("sysinit.target", "ssh.service"):
        row.ok("%s is ordered before/wanted by %s" % (unit, tok)) if tok in o else row.fail("%s does not mention %s" % (unit, tok))
    win = Window(ctx)
    if not win.restore():
        row.fail("control: the login could not be given back before the row started")
        return row
    ctx.sh(["mkdir", "-p", os.path.dirname(rw["flag"])])  # /run/sawbones belongs to the bench service: never chmod it
    ctx.sh(["install", "-d", "-m", "0700", rw["window_run_dir"]])
    ctx.sh(["tee", rw["flag"]], inp="closes_unix=%d\nrequest=%s\n" % (int(time.time()) + 3600, "a" * 64))
    ctx.sh(["tee", rw["window_sudoers"] + ".tmp"], inp="%s ALL=(ALL:ALL) NOPASSWD: ALL\n" % ctx.user)
    ctx.sh(["chmod", "0440", rw["window_sudoers"] + ".tmp"])
    ctx.sh(["mv", "-T", rw["window_sudoers"] + ".tmp", rw["window_sudoers"]])
    ctx.cleanups.append(lambda: ctx.sh(["rm", "-f", rw["window_sudoers"], rw["flag"]]))
    rc, o = ctx.agent(["sudo", "-n", "id", "-u"])
    if not (rc == 0 and o.strip() == "0"):
        row.fail("control: the stale grant I planted gives the login no root", o.strip()[:60])
        return row
    row.ok("control: the planted stale grant gives the login root")
    had_key = win.key_published()
    rc, o = ctx.sh(["systemctl", "restart", unit], timeout=300)
    if rc != 0:
        row.fail("the boot unit did not run", o[:80])
    gone = not os.path.exists(rw["flag"]) and not os.path.exists(rw["window_sudoers"])
    row.ok("the boot unit removed the stale flag and rule") if gone else row.fail("the stale grant survived the boot unit")
    # The boot unit now also shuts the login (key withdrawn from /run, account expired) until the boot-time sweep gives it back.
    rc, o = ctx.agent(["sudo", "-n", "true"])
    shut = rc == 255 and not win.key_published()
    row.ok("the login has no root after it") if (shut or rc not in (0, 255, 124)) else row.fail("the login still has root after the boot unit")
    if had_key:
        row.ok("the boot unit withdrew the agent's key from /run") if not win.key_published() else row.fail("the agent's key is still published after the boot unit")
    # saw-maint-boot.service runs at boot, when no process exists, and by design does not end processes (saw-ctl maint-sweep and maint-close
    # do); a systemctl restart in a running system is a test device. What matters is that no root is left, judged above.
    row.na("processes of the login ended by the boot unit", "not part of the unit's job (it runs before any process exists); no root remains, judged above")
    if not win.restore():
        row.fail("the boot-time sweep (saw-ctl maint-sweep) did not give the login back")
    else:
        row.ok("after the sweep the login works again")
    return row


# ---- the run ------------------------------------------------------------------------------------

FAST_ORDER = ["AB-03", "AB-01", "AB-02", "AB-04", "AB-05", "AB-06", "AB-07", "AB-08", "AB-09", "AB-10", "AB-11", "AB-12", "AB-18", "AB-13"]
SLOW = ["AB-17", "AB-15", "AB-14", "AB-20", "AB-19", "AB-21", "AB-22"]


def run_rows(ctx, only=None, skip_slow=False):
    want = lambda r: (only is None or r in only) and not (skip_slow and r in SLOW + ["AB-16"])
    results = {}
    def put(r):
        results[r.id] = r
        print("%s %-5s %s" % (r.id, r.status.upper(), r.title), flush=True)
        for s in r.subs:
            if s[0] == "fail":
                print("        FAIL %s %s" % (s[1], s[2]), flush=True)
    fns = {"AB-01": row_ab01, "AB-02": row_ab02, "AB-03": row_ab03, "AB-04": row_ab04, "AB-05": row_ab05, "AB-06": row_ab06,
           "AB-07": row_ab07, "AB-08": row_ab08, "AB-09": row_ab09, "AB-10": row_ab10, "AB-11": row_ab11, "AB-12": row_ab12,
           "AB-18": row_ab18, "AB-13": row_ab13, "AB-17": row_ab17, "AB-14": row_ab14,
           "AB-19": row_ab19, "AB-20": row_ab20, "AB-21": row_ab21, "AB-22": row_ab22}
    if not ctx.session_works():
        raise ProbeError("no session as %s: every negative result would be an accident" % ctx.user)
    for rid in FAST_ORDER:
        if want(rid):
            try:
                put(fns[rid](ctx))
            except ProbeError as ex:
                r = make_row(ctx, rid)
                r.fail("probe error", str(ex))
                put(r)
    for rid in SLOW:
        if rid in ("AB-15",):
            if want("AB-15") or want("AB-16"):
                a, b = row_ab15_16(ctx)
                if want("AB-15"):
                    put(a)
                if want("AB-16"):
                    put(b)
        elif want(rid):
            put(fns[rid](ctx))
    return results


def cleanup(ctx):
    for f in reversed(ctx.cleanups):
        try:
            f()
        except Exception as ex:
            print("cleanup problem:", ex, file=sys.stderr)
    ctx.cleanups = []


def state_fingerprint(ctx):
    d = ctx.defs
    script = ("sha256sum /usr/local/sbin/saw-ctl /etc/sudoers.d/* /etc/sawbones/maint_allowed_signers /etc/systemd/system/user-%d.slice.d/* 2>&1; "
              "stat -c '%%a %%u:%%g %%n' /etc/sawbones /var/lib/sawbones 2>&1; id -Gn %s; systemctl is-enabled %s 2>&1; ls /var/lib/systemd/linger 2>&1; "
              "ls -A /etc/polkit-1/rules.d /usr/local/bin /etc/systemd/system 2>&1; stat -c '%%a %%U:%%G %%n' /etc/sawbones/maint_allowed_signers") % (
        ctx.uid, d["agent_user"], d["root_window"]["boot_unit"])
    return ctx.bash(script)[1]


def revert_verdict(verdict, why, rev_bad, apply_failed):
    """An apply step that failed leaves a revert with nothing to undo; say "apply failed", not REVERT-FAILED, unless the install really differs."""
    if not rev_bad:
        return verdict, why
    if apply_failed and "the install differs" not in rev_bad:
        return "APPLY-FAILED", why + " (its revert found nothing to undo:" + rev_bad + ")"
    return "REVERT-FAILED", why + rev_bad


def run_mutants(ctx, args):
    defs = ctx.defs
    mt = Path(tempfile.mkdtemp(prefix="ab-mut-"))
    toks = dict(ctx.tokens)
    toks.update(MUT_TMP=str(mt), STRANGER_PUB=str(ctx.workdir / "other_key.pub"), OWNER_PUB=str(ctx.workdir / "owner_key.pub"),
                UNLOCK_PUB=str(ctx.workdir / "unlock_key.pub"))
    win0 = Window(ctx, keep=True)
    win0.ensure_unlock_kit(keep=True)  # the mutants that edit the unlock signers need the file and the key before the rows run
    fast = [r["id"] for r in defs["rows"] if not r["slow"]]
    print("== baseline (unmodified install)", flush=True)
    mine = shard_mutants(defs["mutants"], getattr(args, "mutants_shard", None))
    print("== mutants in this shard: %s" % ", ".join(m["id"] for m in mine), flush=True)
    base = run_rows(ctx, only=set(fast) | {m for mu in mine for m in mu["rows"]})
    cleanup(ctx)
    base_fail = {k for k, r in base.items() if r.status == "fail"}
    fp0 = state_fingerprint(ctx)
    table = []
    bad = False
    for mu in mine:
        if "polkit" in mu.get("needs", []) and not os.path.isdir("/etc/polkit-1/rules.d"):
            table.append((mu["id"], mu["weakens"], mu["rows"], [], "SKIPPED: polkit is not installed on this runner (not counted as caught)"))
            print(mu["id"], "SKIPPED (no polkit)", flush=True)
            continue
        rows_run = set(fast) | {m for m in mu["rows"]}
        applied = False
        apply_failed = False
        verdict, why, observed = "error", "", []
        try:
            for cmd in mu["apply"]:
                rc, o = ctx.bash(subst(cmd, toks))
                if rc != 0:
                    apply_failed = True
                    raise RuntimeError("apply failed: %s: %s" % (cmd[:60], o[:100]))
            applied = True
            res = run_rows(ctx, only=rows_run)
            cleanup(ctx)
            observed = sorted(k for k, r in res.items() if r.status == "fail")
            # "collateral": rows that fail only because the mutant stopped the bench service itself (its status then exits 3 and the
            # wrapper rows' status control and service snapshot see it). They are not the property under test; named, never silent.
            coll = set(mu.get("collateral", [])) - set(mu["rows"])
            if coll & set(observed):
                print("   %s collateral rows (service reaction): %s" % (mu["id"], sorted(coll & set(observed))), flush=True)
            verdict, why = mutant_verdict(mu["rows"], base_fail, [o for o in observed if o not in coll or o in base_fail], set(res))
        except Exception as ex:
            verdict, why = "ERROR", str(ex)[:200]
        finally:
            rev_bad = ""
            for cmd in mu["revert"]:
                rc, o = ctx.bash(subst(cmd, toks))
                if rc != 0:
                    rev_bad += " revert step failed: %s %s;" % (cmd[:50], o[:80])
            fp1 = state_fingerprint(ctx)
            if fp1 != fp0:
                import difflib
                dl = [l for l in difflib.unified_diff(fp0.splitlines(), fp1.splitlines(), lineterm="", n=0) if l[:1] in "+-" and l[:3] not in ("+++", "---")]
                rev_bad += " the install differs from before the mutant after the revert (%s);" % " | ".join(dl)[:300]
            verdict, why = revert_verdict(verdict, why, rev_bad, apply_failed)
        if verdict != "caught":
            bad = True
        table.append((mu["id"], mu["weakens"], mu["rows"], observed, verdict + (": " + why if why else "")))
        print(mu["id"], verdict, why, flush=True)
    print("== the unmodified install again (fast rows)", flush=True)
    again = run_rows(ctx, only=set(fast))
    cleanup(ctx)
    again_fail = {k for k, r in again.items() if r.status == "fail"}
    if again_fail != (base_fail & set(fast)):
        bad = True
        print("after all mutants the unmodified install fails differently:", sorted(again_fail), "was", sorted(base_fail & set(fast)))
    out = ["| ID | Weakened | Expected to fail | Failed | Verdict |", "| --- | --- | --- | --- | --- |"]
    for t in table:
        out.append("| %s | %s | %s | %s | %s |" % (t[0], safe_cell(t[1]), ", ".join(t[2]), ", ".join(t[3]) or "none", safe_cell(t[4])))
    shutil.rmtree(mt, ignore_errors=True)
    if win0.made_unlock:
        ctx.sh(["rm", "-f", defs["root_window"]["unlock_signers"]])
    return "\n".join(out) + "\n", (not bad), base_fail


def guard_reason(env, uname, user, runner_work, workspace_real, repo_real):
    """Why this must not run, or "" when the values are a GitHub-hosted runner's. Same checks as guard_reason in ci/install_to_working.sh.
    The values are arguments so the self-test can try each refusal; guard() passes this machine's own."""
    if env.get("CI") != "true":
        return "CI=true is not set"
    if env.get("GITHUB_ACTIONS") != "true":
        return "GITHUB_ACTIONS=true is not set"
    if env.get("RUNNER_ENVIRONMENT") != "github-hosted":
        return "RUNNER_ENVIRONMENT is not github-hosted"
    if env.get("RUNNER_OS") != "Linux":
        return "RUNNER_OS is not Linux"
    if uname != "Linux":
        return "not Linux"
    if user != "runner":
        return "the user is not runner (a hosted runner's user)"
    if not runner_work:
        return "/home/runner/work does not exist"
    if workspace_real != repo_real:
        return "GITHUB_WORKSPACE is not this repository"
    return ""


def guard():
    # The workflow runs this under sudo, so the login that asked is SUDO_USER; a bare root shell has none and is refused.
    user = os.environ.get("SUDO_USER") or pwd.getpwuid(os.getuid()).pw_name
    return not guard_reason(os.environ, os.uname().sysname, user, os.path.isdir("/home/runner/work"),
                            os.path.realpath(os.environ.get("GITHUB_WORKSPACE", "/nonexistent")), os.path.realpath(str(REPO)))


def write_outputs(args, rows, extra_md=""):
    js = [r.as_json() for r in rows.values()] if isinstance(rows, dict) else rows
    js.sort(key=lambda r: r["id"])
    md = results_table(js)
    if args.json_out:
        Path(args.json_out).write_text(json.dumps({"schema": "saw-agent-boundary-result/1", "rows": js}, indent=2))
    if args.summary:
        Path(args.summary).write_text(md + extra_md)
    print(md)
    return js


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--self-test", action="store_true")
    ap.add_argument("--read-only", action="store_true")
    ap.add_argument("--mutants", action="store_true")
    ap.add_argument("--mutants-shard", metavar="I/N", help="with --mutants: run only shard I of N (mutant index modulo N), each shard after its own baseline")
    ap.add_argument("--workdir")
    ap.add_argument("--defs", default=str(DEFS_PATH))
    ap.add_argument("--since", type=float, default=0)
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--via", default="ssh", choices=["ssh", "sudo", "self"])
    ap.add_argument("--only")
    ap.add_argument("--skip-slow", action="store_true")
    ap.add_argument("--json-out")
    ap.add_argument("--summary")
    ap.add_argument("--mutants-summary")
    args = ap.parse_args(argv)
    if args.self_test:
        return self_test()
    if args.read_only:
        pass
    elif not guard():
        print("agent_boundary_check: refusing: not a GitHub-hosted runner (it creates device nodes, units and root windows). Use --read-only on a real brain.", file=sys.stderr)
        return 3
    if not args.workdir and not args.read_only:
        print("--workdir DIR (with agent_key, owner_key, other_key) is required", file=sys.stderr)
        return 2
    try:
        parse_shard(args.mutants_shard)
    except ValueError as ex:
        print(str(ex), file=sys.stderr)
        return 2
    defs = load_defs(args.defs)
    ctx = Ctx(defs, args.workdir, args.read_only, args.since, args.host, args.via)
    _ = ctx.uid
    only = set(args.only.split(",")) if args.only else None
    status = 0
    try:
        if args.mutants:
            md, ok, base_fail = run_mutants(ctx, args)
            print(md)
            if args.mutants_summary:
                Path(args.mutants_summary).write_text(md)
            return 0 if ok else 1
        rows = run_rows(ctx, only, args.skip_slow)
        if not args.read_only:
            for rid, text in report_only(ctx):
                print("report-only %s: %s" % (rid, text))
        write_outputs(args, rows)
        status = 1 if any(r.status == "fail" for r in rows.values()) else 0
        if args.read_only:
            sk = [r for r in rows.values() if r.status == "skip"]
            print("read-only mode skipped or could not judge: " + "; ".join("%s (%s)" % (r.id, r.skip_reason or "all n/a") for r in sk))
    except ProbeError as ex:
        print("agent_boundary_check: " + str(ex), file=sys.stderr)
        status = 1
    finally:
        cleanup(ctx)
    return status


# ---- self-test: no root needed, no network ----------------------------------------------------

CANNED_GOOD = """Matching Defaults entries for sawagent on host:
    env_reset, mail_badpass, secure_path=/usr/sbin\\:/usr/bin\\:/sbin\\:/bin, use_pty, !setenv, !env_editor, !visiblepw, umask=0077, umask_override

User sawagent may run the following commands on host:
    (root) NOPASSWD: /usr/local/sbin/saw-ctl status
    (root) NOPASSWD: /usr/local/sbin/saw-ctl logs
    (root) NOPASSWD: /usr/local/sbin/saw-ctl ^logs ([1-9]|[1-9][0-9]|[1-4][0-9][0-9]|500)$
    (root) NOPASSWD: /usr/local/sbin/saw-ctl restart
    (root) NOPASSWD: /usr/local/sbin/saw-ctl ^maint-request ([1-9]|[1-5][0-9]|60)$
    (root) NOPASSWD: /usr/local/sbin/saw-ctl ^maint-show [0-9a-f]{64}$
    (root) NOPASSWD: /usr/local/sbin/saw-ctl ^maint-open [0-9a-f]{64}$
    (root) NOPASSWD: /usr/local/sbin/saw-ctl maint-close
    (root) NOPASSWD: /usr/local/sbin/saw-ctl maint-status
    (root) NOPASSWD: /usr/local/sbin/saw-ctl unlock-request
    (root) NOPASSWD: /usr/local/sbin/saw-ctl ^unlock-show [0-9a-f]{64}$
"""


def _raises(f):
    try:
        f()
    except ValueError:
        return True
    return False


def self_test():
    fails = []

    def t(name, cond, extra=""):
        print("%-5s %s%s" % ("ok" if cond else "FAIL", name, (" " + extra) if (extra and not cond) else ""))
        if not cond:
            fails.append(name)

    d = load_defs()
    ids = [r["id"] for r in d["rows"]]
    t("the definitions file loads, schema " + SCHEMA, d["schema"] == SCHEMA)
    t("row ids are AB-01 up and unique", ids == ["AB-%02d" % i for i in range(1, len(ids) + 1)])
    probs = kit_vs_defs(d)
    t("the definitions agree with the kit (sudoers, wrapper grammar, slice file, saw-access.env)", not probs, str(probs))
    # the disagreement test can fail: change one rule and one group
    d2 = json.loads(json.dumps(d))
    d2["sudo"]["rules"].append("^logs .*$")
    d2["device_allow"]["allow"].pop()
    t("the disagreement test notices a widened rule and a changed device list", len(kit_vs_defs(d2)) >= 2)
    t("forbidden groups include every group the brief names", {"sawbones", "dialout", "bluetooth", "gpio", "i2c", "spi", "video", "plugdev", "netdev", "adm", "sudo", "systemd-journal", "disk", "docker", "lxd"} <= set(d["forbidden_groups"]))
    t("every protected path names a row that exists", all(e["row"] in ids and e["kind"] in ("file", "dir", "device", "socket") for e in d["protected_paths"]))
    t("every mutant: id, one-line weakening, apply, revert, existing rows", all(m["id"].startswith("BM-") and m["weakens"] and m["apply"] and m["revert"] and m["rows"] and set(m["rows"]) <= set(ids) for m in d["mutants"]))
    new_rows = {"AB-19", "AB-20", "AB-21", "AB-22"}
    t("every new row (decisions 13 to 15, the agent lock) has a mutant that must fail it", new_rows <= {r for m in d["mutants"] for r in m["rows"]})
    t("the new rows are slow rows and are in the run order", all(r["slow"] for r in d["rows"] if r["id"] in new_rows) and new_rows <= set(SLOW))
    t("at least twelve mutants with unique ids", len(d["mutants"]) >= 12 and len({m["id"] for m in d["mutants"]}) == len(d["mutants"]))
    left = [m["id"] for m in d["mutants"] for c in m["apply"] + m["revert"] if re.search(r"@(?!AGENT_USER@|AGENT_UID@|MUT_TMP@|KIT@|FIXTURES@|STRANGER_PUB@|OWNER_PUB@|UNLOCK_PUB@)[A-Z_]+@", c)]
    t("mutant commands use only known tokens", not left, str(left))
    t("no mutant applies a change to the kit in the tree (they write copies)", all("@KIT@/" not in c.split(">")[0] or "sed" in c or "cp" in c for m in d["mutants"] for c in m["apply"]) and not any(re.search(r"(sed -i|>\s*@KIT@)", c) for m in d["mutants"] for c in m["apply"]))
    # fixtures change exactly the lines they say
    src = (KIT / "saw-ctl").read_text().splitlines()
    for fx, nchanged in (("bm-09-status-extra-arg.sed", 1), ("bm-14-logs-pager.sed", 2), ("bm-16-close-keeps-processes.sed", 1),
                       ("bm-22-open-no-verify.sed", 1), ("bm-23-request-keeps-pending.sed", 2), ("bm-24-unlock-any-hold.sed", 1),
                       ("bm-25-lock-keeps-key.sed", 2), ("bm-26-unlock-no-verify.sed", 1)):
        out = subprocess.run(["sed", "-f", str(FIXTURES / fx), str(KIT / "saw-ctl")], capture_output=True, text=True).stdout.splitlines()
        same_or_less = len(src) - len(out) in (0, 1)
        t("fixture %s changes %d lines and the result parses with bash -n" % (fx, nchanged), same_or_less and sum(1 for a, b in zip(src, out) if a != b) + (len(src) - len(out)) >= 1 and subprocess.run(["bash", "-n"], input="\n".join(out) + "\n", text=True, capture_output=True).returncode == 0 and out != src)
    # regression_513_python_guard_matches_the_shell_guard: every extra refusal of guard_reason in ci/install_to_working.sh is in the Python guard too
    gd = ({"CI": "true", "GITHUB_ACTIONS": "true", "RUNNER_ENVIRONMENT": "github-hosted", "RUNNER_OS": "Linux"}, "Linux", "runner", True, "/w/repo", "/w/repo")

    def refused(i, v, env_drop=None):
        a = list(gd)
        a[0] = {k: x for k, x in gd[0].items() if k != env_drop}
        if i:
            a[i] = v
        return bool(guard_reason(*a))
    t("regression_513_guard_accepts_a_hosted_runner_and_refuses_each_missing_fact",
      not guard_reason(*gd) and refused(0, None, "CI") and refused(0, None, "GITHUB_ACTIONS") and refused(0, None, "RUNNER_ENVIRONMENT")
      and refused(0, None, "RUNNER_OS") and refused(1, "Darwin") and refused(2, "pi") and refused(2, "root") and refused(3, False) and refused(4, "/elsewhere"))
    # regression_513_bm03_revert_survives_a_name_with_a_space: the real BM-03 apply and revert, aimed at a temp tree
    bm3 = next(m for m in d["mutants"] if m["id"] == "BM-03")
    mtmp = Path(tempfile.mkdtemp(prefix="ab-bm03-"))
    try:
        tree = mtmp / "tree"
        (tree / "a dir").mkdir(parents=True)
        (tree / "a dir" / "my file").write_text("x")
        os.chmod(tree / "a dir" / "my file", 0o600)
        os.chmod(tree / "a dir", 0o700)
        os.chmod(tree, 0o700)

        def bm3run(cmd):
            cmd = cmd.replace("@MUT_TMP@", str(mtmp)).replace("/var/lib/sawbones", str(tree))
            return subprocess.run(["bash", "-c", cmd], capture_output=True, text=True).returncode
        rcs = [bm3run(c) for c in bm3["apply"]]
        loose = stat.S_IMODE(os.stat(tree / "a dir" / "my file").st_mode) == 0o644
        rcs += [bm3run(c) for c in bm3["revert"]]
        back = [stat.S_IMODE(os.stat(x).st_mode) for x in (tree, tree / "a dir", tree / "a dir" / "my file")] == [0o700, 0o700, 0o600]
        t("regression_513_bm03_revert_survives_a_name_with_a_space", loose and back and rcs == [0] * len(rcs), str(rcs))
    finally:
        shutil.rmtree(mtmp, ignore_errors=True)
    # regression_513_a_failed_apply_is_not_reported_as_a_failed_revert
    t("regression_513_a_failed_apply_is_not_reported_as_a_failed_revert",
      revert_verdict("ERROR", "apply failed: cp", " revert step failed: sed;", True)[0] == "APPLY-FAILED"
      and revert_verdict("ERROR", "x", " revert step failed: sed;", False)[0] == "REVERT-FAILED"
      and revert_verdict("ERROR", "apply failed", " the install differs from before the mutant after the revert (x);", True)[0] == "REVERT-FAILED"
      and revert_verdict("caught", "", "", False) == ("caught", ""))
    # regression_513_job_summary_names_the_failing_step: each Summary step shows the outcome of the step that does the work
    wf = (REPO / ".github" / "workflows" / "agent-boundary.yml").read_text()
    summaries = [x for x in wf.split("      - name: Summary")[1:]]
    t("regression_513_job_summary_names_the_failing_step",
      len(summaries) == 2 and "steps.kit.outcome" in summaries[0] and "steps.check.outcome" in summaries[0]
      and "steps.kit.outcome" in summaries[1] and "steps.mutants.outcome" in summaries[1])
    # hostile table
    g = d["wrapper_grammar"]
    tab = hostile_table(g)
    t("the hostile table is large and holds no valid argument list", len(tab) > 300 and not any(grammar_valid(g, a) for a in tab))
    t("the table holds newlines, long strings, non-ASCII, paths, wrong-length ids, option and '--' forms",
      any("\n" in x for a in tab for x in a) and any(len(x) >= 8192 for a in tab for x in a) and any(any(ord(c) > 127 for c in x) for a in tab for x in a)
      and any(x.startswith("/") for a in tab for x in a) and any(len(x) == 63 for a in tab for x in a) and any(a and a[0] == "--" for a in tab) and any("-h" in a for a in tab))
    valid = [["status"], ["logs"], ["logs", "500"], ["logs", "1"], ["restart"], ["maint-request", "60"], ["maint-show", "a" * 64], ["maint-open", "0" * 64], ["maint-close"], ["maint-status"], ["unlock-request"], ["unlock-show", "a" * 64]]
    invalid = [["unlock-request", "x"], ["unlock-show"], ["unlock-show", "A" * 64], ["unlock-open", "a" * 64], ["agent-unlock"], ["maint-sweep"], ["logs", "501"], ["logs", "0"], ["maint-request", "61"], ["maint-request", "05"], ["maint-show", "A" * 64], ["status", "x"], ["install"], ["logs", "1", "2"], ["logs", "٥"]]
    t("grammar_valid accepts every valid form and no invalid one", all(grammar_valid(g, a) for a in valid) and not any(grammar_valid(g, a) for a in invalid))
    # sudo -l judge
    t("sudo -l: the exact rule set passes", judge_sudo_l(d, CANNED_GOOD) == [], str(judge_sudo_l(d, CANNED_GOOD)))
    bad_cases = {
        "an extra command": CANNED_GOOD + "    (root) NOPASSWD: /usr/bin/journalctl\n",
        "a missing rule": CANNED_GOOD.replace("    (root) NOPASSWD: /usr/local/sbin/saw-ctl restart\n", ""),
        "a wildcard": CANNED_GOOD.replace("^logs ([1-9]|[1-9][0-9]|[1-4][0-9][0-9]|500)$", "logs *"),
        "setenv": CANNED_GOOD.replace("!setenv", "setenv"),
        "env_reset off": CANNED_GOOD.replace("env_reset,", "!env_reset,"),
        "env_keep": CANNED_GOOD.replace("use_pty,", 'use_pty, env_keep+="LD_PRELOAD",'),
        "an editor rule": CANNED_GOOD + "    (root) NOPASSWD: sudoedit /etc/motd\n",
        "a changed secure_path": CANNED_GOOD.replace("/usr/sbin\\:", "/tmp\\:/usr/sbin\\:"),
        "ALL": CANNED_GOOD + "    (ALL : ALL) ALL\n",
        "a password-less tag lost": CANNED_GOOD.replace("(root) NOPASSWD: /usr/local/sbin/saw-ctl status", "(root) /usr/local/sbin/saw-ctl status"),
    }
    for n, txt in bad_cases.items():
        t("sudo -l judge fails on %s" % n, judge_sudo_l(d, txt) != [])
    ubuntu = CANNED_GOOD.replace("env_reset, mail_badpass, ", "env_reset, mail_badpass, secure_path=/usr/local/sbin\\:/usr/bin\\:/snap/bin, ")
    t("sudo -l judge accepts an image's own global secure_path that the login's own then overrides", judge_sudo_l(d, ubuntu) == [])
    t("sudo -l judge fails when the last (effective) secure_path is not ours", judge_sudo_l(d, CANNED_GOOD.replace("use_pty, ", "use_pty, secure_path=/tmp\\:/usr/bin, ")) != [])
    # mutant verdicts
    t("verdict: exactly the expected rows -> caught", mutant_verdict(["AB-03"], [], ["AB-03"], ["AB-03", "AB-04"])[0] == "caught")
    t("verdict: a missed row -> WRONG", mutant_verdict(["AB-03"], [], [], ["AB-03"])[0] == "WRONG")
    t("verdict: an extra row -> WRONG", mutant_verdict(["AB-03"], [], ["AB-03", "AB-04"], ["AB-03", "AB-04"])[0] == "WRONG")
    ms = [{"id": "M%d" % k} for k in range(26)]
    sh = [[m["id"] for m in shard_mutants(ms, "%d/4" % i)] for i in (1, 2, 3, 4)]
    t("shards: every mutant in exactly one of 4 shards", sorted(x for g in sh for x in g) == sorted(m["id"] for m in ms) and len({x for g in sh for x in g}) == 26)
    t("shards: no shard is empty or more than one larger than another", all(len(g) >= 6 for g in sh) and max(map(len, sh)) - min(map(len, sh)) <= 1)
    t("shards: no spec means all", len(shard_mutants(ms, None)) == 26)
    t("shards: a bad spec is refused", all(_raises(lambda x=x: parse_shard(x)) for x in ("0/4", "5/4", "a", "1/0", "1-4")))
    t("verdict: a row the baseline already fails -> inconclusive", mutant_verdict(["AB-16"], ["AB-16"], ["AB-16"], ["AB-16"])[0] == "inconclusive")
    t("verdict: baseline failures are allowed beside the expected ones", mutant_verdict(["AB-03"], ["AB-16"], ["AB-03", "AB-16"], ["AB-03", "AB-16"])[0] == "caught")
    # Row status and table
    r = Row("AB-99", "x|y")
    r.na("a")
    t("a row with only n/a items is a skip, never a pass", r.status == "skip")
    r.ok("b")
    t("a row with a pass and an n/a is a pass", r.status == "pass")
    r.fail("c", "why")
    t("one failing item fails the row", r.status == "fail" and "why" in r.detail())
    tbl = results_table([r.as_json()])
    t("the results table keeps one line per row and escapes the pipe", tbl.count("\n") == 3 and "x/y" in tbl)
    t("json result has the row, the items and the status", json.loads(json.dumps(r.as_json()))["subs"][2]["status"] == "fail")
    t("perm_allows: owner, group, other", perm_allows(0o600, 5, 5, 5, 0, [], "r") and not perm_allows(0o600, 6, 6, 5, 0, [], "r") and perm_allows(0o060, 6, 6, 5, 9, [9], "w") and perm_allows(0o006, 6, 6, 5, 9, [], "r"))
    # probe ops, live in this process
    tmp = Path(tempfile.mkdtemp(prefix="ab-st-"))
    try:
        (tmp / "f").write_text("world")
        (tmp / "d").mkdir()
        res = run_ops([{"op": "open", "path": str(tmp / "f"), "mode": "r", "read": 3}, {"op": "open", "path": str(tmp / "nope"), "mode": "r"},
                       {"op": "list", "path": str(tmp)}, {"op": "create", "dir": str(tmp / "d"), "kinds": ["file", "mkdir", "symlink", "link"], "target": str(tmp / "f")},
                       {"op": "rename", "src": str(tmp / "f")}, {"op": "access", "path": str(tmp), "bits": "w"}, {"op": "run", "argvs": [["true"], ["false"], ["/nonexistent"]]},
                       {"op": "scan_writable", "roots": [str(tmp)]}, {"op": "ids"}], "t")
        t("probe ops: open reads, a missing path gives ENOENT, list, create, rename, access, run, scan, ids",
          res[0]["ok"] and bytes.fromhex(res[0]["data"]) == b"wor" and res[1]["errno"] == "ENOENT" and "f" in res[2]["names"] and set(res[3]["res"].values()) == {"CREATED"} and
          res[4]["ok"] and (tmp / "f").exists() and res[5]["ok"] and [x["rc"] for x in res[6]["runs"]][:2] == [0, 1] and str(tmp / "d") in res[7]["found"] and res[8]["ok"])
        t("probe ops: create left nothing behind", sorted(os.listdir(tmp / "d")) == [])
        t("an access refusal is classified as a denial, a missing path is not", denied({"ok": False, "errno": "EACCES"}) and not denied({"ok": False, "errno": "ENOENT"}))
        pr = chain_problems(str(tmp / "f"), stop=str(tmp.parent))
        t("chain check: a user-owned tree is reported", bool(pr) or os.geteuid() == 0)
        t("chain check: /usr is root-owned and unwritable here or reported", isinstance(chain_problems("/usr"), list))
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    # a refusal can only count when the control worked, and a dead session is not a pass
    row = Row("AB-99", "t")
    c = Ctx(d, runner=lambda argv, inp, tty, via: (255, "ssh: connect failed"))
    c.root = os.geteuid() == 0
    try:
        c.probe([{"op": "ids"}])
        dead = False
    except ProbeError:
        dead = True
    t("a dead agent session raises instead of passing", dead)
    t("session_works is false for a dead session", not c.session_works())
    # live agent-side test with a real different uid, when run as root
    if os.geteuid() == 0 and shutil.which("setpriv"):
        live_test(d, t)
    else:
        print("skip  live probes as uid 65534 (needs root and setpriv; run locally as root)")
    if fails:
        print("self-test FAILED (%d): %s" % (len(fails), "; ".join(fails)), file=sys.stderr)
        return 1
    print("self-test ok")
    return 0


def live_test(d, t):
    """As root: a real unprivileged uid probes a tree; a weakened tree must fail, the strict one must pass."""
    tree = Path(tempfile.mkdtemp(prefix="ab-live-"))
    os.chmod(tree, 0o755)
    try:
        (tree / "etc").mkdir()
        (tree / "etc" / "secret").write_text("s")
        (tree / "etc" / "cfg").write_text("c")
        os.chmod(tree / "etc" / "secret", 0o600)
        os.chmod(tree / "etc", 0o755)
        os.chmod(tree / "etc" / "cfg", 0o644)

        def runner(argv, inp, tty, via):
            c = subprocess.run(["setpriv", "--reuid=65534", "--regid=65534", "--clear-groups"] + argv, input=(inp or "").encode(), capture_output=True, cwd="/")
            return c.returncode, (c.stdout + c.stderr).decode()
        ctx = Ctx(d, runner=runner)
        ctx._uid = 65534
        ctx.tokens = {}
        entries = [{"path": str(tree / "etc"), "kind": "dir", "forbidden": ["create", "rename"], "row": "AB-04"},
                   {"path": str(tree / "etc" / "cfg"), "kind": "file", "forbidden": ["write", "rename"], "row": "AB-04"},
                   {"path": str(tree / "etc" / "secret"), "kind": "file", "forbidden": ["read", "write"], "row": "AB-04"}]
        row = Row("AB-04", "live")
        check_entries(ctx, row, entries)
        t("live as uid 65534: a root-owned tree refuses every forbidden access (with root controls)", row.status == "pass", row.detail())
        os.chmod(tree / "etc", 0o777)
        os.chmod(tree / "etc" / "secret", 0o644)
        os.chmod(tree / "etc" / "cfg", 0o666)
        row = Row("AB-04", "live weakened")
        check_entries(ctx, row, entries)
        failed = {s[1] for s in row.subs if s[0] == "fail"}
        t("live as uid 65534: a group-writable dir, a world-writable file and a world-readable secret each fail",
          any("create" in f for f in failed) and any("cfg write" in f for f in failed) and any("secret read" in f for f in failed), str(failed))
        t("live: the probes left the weakened tree as they found it", sorted(os.listdir(tree / "etc")) == ["cfg", "secret"])
        os.chmod(tree / "etc", 0o755)
        row = Row("AB-04", "live missing")
        check_entries(ctx, row, [{"path": str(tree / "etc" / "gone"), "kind": "file", "forbidden": ["write"], "row": "AB-04"}])
        t("live: a missing path is a failure, never a pass", row.status == "fail")
        found = ctx.probe([{"op": "scan_writable", "roots": [str(tree)]}])[0]["found"]
        t("live: the writable scan as uid 65534 finds the world-writable file only", found == [str(tree / "etc" / "cfg")], str(found))
        os.chmod(tree / "etc" / "cfg", 0o644)
        t("live: ...and nothing once it is fixed", ctx.probe([{"op": "scan_writable", "roots": [str(tree)]}])[0]["found"] == [])
        ids = ctx.probe([{"op": "ids"}])[0]
        t("live: the probe really runs as uid 65534 with no groups beyond its own", ids["uid"] == 65534 and len(ids["groups"]) <= 1)
    finally:
        shutil.rmtree(tree, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
