#!/usr/bin/env python3
"""Helpers for ci/install_to_working.sh (issue #336).

The shell script installs saw-bench the way deploy/brain/README.md says and
starts the real systemd unit. This file holds the parts that are easier to get
right, and to test, in Python:

  fake-tree ROOT            write the fake /sys and /proc trees the file readers use
  set-value ROOT NAME VAL   change one fake reading (NAME: vbus, ibus, climate, probe, dht)
  config ROOT [--principal NAME=UID]... [--socket-group GROUP]
                            print the saw-bench configuration that points at ROOT, with the
                            daemon's [daemon] and [[principal]] sections
  session [--principal NAME] CMD...
                            speak MCP to CMD (saw-bench front) over stdio and check every tool's reply
  two-latches NAME_A NAME_B CMD_A... :: CMD_B...
                            trip one principal's latch: the other's stays as it was; a new
                            connection of the first sees the same latch
  latch-line CMD...         print the latch phrase CMD's orient carries
  refused CMD...            the daemon refuses this user with its fixed line, before any tool
  no-socket CMD...          this user cannot reach the socket (the front end exits 4)
  kill-front USER CMD... :: CMD_OTHER...
                            kill USER's front ends: another connection and a new one still work
  restart-front CMD...      restart the unit under an open front end: it exits 3 with the fixed line
  groups USER...            each user is in no instrument group (and only its own and sawbones-mcp)
  socket-check README       the socket, its directory and the state directory are what the README says
  outbox STATE_DIR OWNER    check the export outbox under STATE_DIR (format, owner, mode,
                            sealed-segment digests; --expect SRC=VALUE wants a changed reading)
  --self-test               prove the checkers refuse canned bad input (no root needed)

The checkers for the tool replies are the ones in ci/smoke_saw_bench.py,
imported, not copied. Only the "(simulated)" mark differs: a configured bench
says "(live)".

Every value in the fake trees is synthetic.
"""
import importlib.util
import json
import os
import pwd
import re
import stat
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def _load_smoke():
    path = Path(__file__).with_name("smoke_saw_bench.py")
    spec = importlib.util.spec_from_file_location("smoke_saw_bench", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


smoke = _load_smoke()
Broken = smoke.Broken

# ---- the fake trees ---------------------------------------------------------

# name -> (relative file, text written, what the reader should report).
# The layout is the one `saw-bench --sim` builds (crates/sawbones-mvp-host/src/sim.rs).
VALUES = {
    "vbus": ("sys/class/hwmon/hwmon3/in0_input", "{milli}\n", 5.012),
    "ibus": ("sys/class/hwmon/hwmon3/curr1_input", "{milli}\n", 0.250),
    "climate": ("sys/class/hwmon/hwmon4/temp1_input", "{milli}\n", 25.1),
    "probe": ("sys/bus/w1/devices/28-00000000abcd/temperature", "{milli}\n", 25.3),
    "dht": ("sys/bus/iio/devices/iio:device0/in_temp_input", "{milli}\n", 25.2),
}
# Readings the session must find, as source id -> (expected value, tolerance).
EXPECTED_READINGS = {
    "usbpower/vbus": (5.012, 0.0005),
    "usbpower/ibus": (0.250, 0.0005),
    "climate/temp": (25.1, 0.05),
    "probe/probe": (25.3, 0.05),
    "dht/temp": (25.2, 0.05),
}
# The instruments the configuration declares, in order.
INSTRUMENTS = ["usbpower", "climate", "probe", "dht", "brain"]


def _write(root, rel, text):
    path = Path(root) / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)


def _device(root, name, ids, strings):
    d = f"sys/devices/usbtree/{name}"
    for attr, value in zip(["idVendor", "idProduct", "bDeviceClass", "speed"], ids):
        _write(root, f"{d}/{attr}", value + "\n")
    for attr, value in zip(["manufacturer", "product", "serial"], strings):
        if value:
            _write(root, f"{d}/{attr}", value + "\n")
    link = Path(root) / f"sys/bus/usb/devices/{name}"
    link.parent.mkdir(parents=True, exist_ok=True)
    if link.is_symlink():
        link.unlink()
    link.symlink_to(Path(root) / d)


def fake_tree(root):
    """Write the fake /sys and /proc under `root`. Synthetic values only."""
    root = Path(root)
    pz = "sys/class/hwmon/hwmon3"
    _write(root, f"{pz}/name", "powerz\n")
    for n, label, value in [
        ("in0", "VBUS", "5012"),
        ("in1", "VCC1", "1650"),
        ("in2", "VCC2", "0"),
        ("in3", "VDP", "612"),
        ("in4", "VDM", "598"),
        ("in5", "VDD", "3300"),
    ]:
        _write(root, f"{pz}/{n}_input", value + "\n")
        _write(root, f"{pz}/{n}_label", label + "\n")
    _write(root, f"{pz}/curr1_input", "250\n")
    _write(root, f"{pz}/curr1_label", "IBUS\n")
    _write(root, f"{pz}/temp1_input", "27500\n")
    _write(root, f"{pz}/temp1_label", "TEMP\n")
    _write(root, "sys/class/hwmon/hwmon4/name", "sht4x\n")
    _write(root, "sys/class/hwmon/hwmon4/temp1_input", "25100\n")
    _write(root, "sys/class/hwmon/hwmon4/humidity1_input", "41000\n")
    w1 = "sys/bus/w1/devices/28-00000000abcd"
    _write(root, f"{w1}/name", "28-00000000abcd\n")
    _write(root, f"{w1}/temperature", "25300\n")
    iio = "sys/bus/iio/devices/iio:device0"
    _write(root, f"{iio}/name", "dht11\n")
    _write(root, f"{iio}/in_temp_input", "25200\n")
    _write(root, f"{iio}/in_humidityrelative_input", "40000\n")
    _write(root, "sys/class/thermal/thermal_zone0/temp", "48312\n")
    _write(root, "proc/sys/kernel/osrelease", "6.12.0-synthetic\n")
    (root / "proc/device-tree").mkdir(parents=True, exist_ok=True)
    (root / "proc/device-tree/model").write_bytes(b"Synthetic Compute Module\0")
    _device(root, "usb1", ["1d6b", "0002", "09", "480"], ["", "", ""])
    _device(root, "1-1", ["05e3", "0608", "09", "480"], ["", "USB2.0 Hub", ""])
    _device(root, "1-1.1", ["1a86", "7523", "ff", "12"], ["wch.cn", "USB Serial", ""])
    _device(root, "1-1.3", ["5fc9", "0063", "00", "12"], ["SyntheticLab", "Synthetic power meter", "SYNTH0001"])
    _device(root, "1-1.4", ["0403", "6001", "00", "12"], ["FTDI", "FT232R USB UART", "SYNTHFT01"])


def set_value(root, name, value):
    """Change one fake reading. `value` is in the reading's own unit."""
    rel, template, _ = VALUES[name]
    milli = round(float(value) * 1000)
    _write(root, rel, template.format(milli=milli))


def config_text(root, principals=(), socket_group=None):
    """The saw-bench configuration for the fake tree at `root`.

    The serial instruments (the meter, the radar) and the iron are left out of
    this version: see the SERIAL FAKES HOOK in ci/install_to_working.sh.
    `principals` is a list of (name, uid); the daemon's sections follow."""
    text = f"""# Written by ci/install_to_working.py. Every path is in the fake tree.
[host]
poll_ms = 1000
history = 16
allow_stimulus = false
bench_max_volts = "12"
usb_sys_root = "{root}/sys"
time_source = "real_time_clock"
heartbeat_s = 2

[[instrument]]
id = "usbpower"
kind = "km003c"
discover = "{root}/sys/class/hwmon"

[[instrument]]
id = "climate"
kind = "sht45"
discover = "{root}/sys/class/hwmon"

[[instrument]]
id = "probe"
kind = "ds18b20"
sysfs = "{root}/sys/bus/w1/devices/28-00000000abcd"

[[instrument]]
id = "dht"
kind = "dht22"
sysfs = "{root}/sys/bus/iio/devices/iio:device0"

[[instrument]]
id = "brain"
kind = "brain"
sys_root = "{root}/sys"
proc_root = "{root}/proc"

[[pair]]
name = "bench_temp"
a = "climate/temp"
b = "probe/probe"
relative_ppm = 0
absolute = "0.5"
max_skew_ms = 2000

[[pair]]
name = "dht_temp"
a = "climate/temp"
b = "dht/temp"
relative_ppm = 0
absolute = "0.5"
max_skew_ms = 2000
"""
    if principals or socket_group:
        text += "\n[daemon]\n"
        if socket_group:
            text += f'socket_group = "{socket_group}"\n'
        for name, uid in principals:
            text += f'\n[[principal]]\nname = "{name}"\nuid = {int(uid)}\n'
    return text


# ---- the MCP session --------------------------------------------------------

READING_VALUES = re.compile(r"^(\S+/\S+) \S+ = (-?\d+(?:\.\d+)?) \S+ \(", re.M)


def check_live_status_complete(text, principal=None):
    """Every configured instrument is serving (the file readers have no excuse).

    With `principal`, the status names it, from the daemon's own lookup."""
    smoke.check_orient(text, mode="live")
    if principal is not None:
        smoke.check_principal(text, principal)
    total = smoke._count(text, r"(\d+) instrument\(s\)", "orient: instrument count")
    serving = smoke._count(text, r"(\d+) serving", "orient: serving count")
    if total != len(INSTRUMENTS):
        raise Broken(f"orient: {total} instruments, the configuration has {len(INSTRUMENTS)}")
    if serving != total:
        raise Broken(f"orient: {serving} of {total} serving")


def check_inventory_names(text):
    """The inventory lists exactly the configured instruments."""
    got = re.findall(r"^instrument (\S+) \(", text, re.M)
    if got != INSTRUMENTS:
        raise Broken(f"inventory: instruments {got}, expected {INSTRUMENTS}")


def check_reading_values(text):
    """The readings match what the fake tree holds (to the tolerance)."""
    found = {m.group(1): float(m.group(2)) for m in READING_VALUES.finditer(text)}
    for source, (want, tol) in EXPECTED_READINGS.items():
        if source in found and abs(found[source] - want) > tol:
            raise Broken(f"read: {source} is {found[source]}, the fake tree holds {want}")
    return found


def run_session(cmd, settle_s=60, principal=None):
    """Speak MCP to `cmd` over stdio and check every tool. Returns table rows."""
    child = subprocess.Popen(
        cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=sys.stderr, text=True
    )
    rows = []
    next_id = 1

    def send(obj):
        child.stdin.write(json.dumps(obj) + "\n")
        child.stdin.flush()

    def request(method, params):
        nonlocal next_id
        mid = next_id
        next_id += 1
        send({"jsonrpc": "2.0", "id": mid, "method": method, "params": params})
        line = child.stdout.readline()
        if not line:
            raise Broken(f"{method}: the server closed stdout")
        if not line.endswith("\n") or line.count("\n") != 1:
            raise Broken(f"{method}: not one message per line")
        reply = json.loads(line)
        if reply.get("jsonrpc") != "2.0" or reply.get("id") != mid or "method" in reply:
            raise Broken(f"{method}: unexpected envelope")
        if "error" in reply:
            raise Broken(f"{method}: JSON-RPC error")
        return reply["result"]

    schemas = {}

    def call(tool, arguments):
        result = request("tools/call", {"name": tool, "arguments": arguments})
        content = result.get("content", [])
        if result.get("isError") is not False or len(content) != 1 or not content[0].get("text"):
            raise Broken(f"{tool}: a tool error or an empty reply: {content!r}")
        smoke.check_shape(tool, result, schemas)
        return content[0]["text"]

    def settled(tool, arguments, check):
        """Call until `check` accepts the reply: the readers need a few polls
        to start and the pairs hold a reading until they are checked."""
        deadline = time.monotonic() + settle_s
        tries = 0
        while True:
            tries += 1
            text = call(tool, arguments)
            try:
                check(text)
                return text, tries
            except Broken as e:
                if time.monotonic() > deadline:
                    print(f"session: last {tool} reply was:\n{text}", file=sys.stderr)
                    raise Broken(f"{e} (after {tries} tries over {settle_s} s)")
                time.sleep(1)

    try:
        init = request(
            "initialize",
            {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "ci-install", "version": "0"}},
        )
        if init["serverInfo"]["name"] != "saw-bench":
            raise Broken("initialize: wrong server name")
        rows.append(("initialize", "ok"))
        send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        listed = request("tools/list", {})["tools"]
        names = [t["name"] for t in listed]
        schemas.update({t["name"]: t["outputSchema"] for t in listed if "outputSchema" in t})
        if names != smoke.TOOLS:
            raise Broken(f"tools/list: got {names}")
        rows.append(("tools/list", f"{len(names)} tools"))
        status, tries = settled(
            "orient", {}, lambda text: check_live_status_complete(text, principal)
        )
        rows.append(("orient", f"ok, all instruments serving after {tries} call(s)"))
        inventory = call("inventory", {})
        smoke.check_inventory(inventory)
        check_inventory_names(inventory)
        rows.append(("inventory", "ok, the five configured instruments"))
        usb = call("inventory", {"kind": "usb"})
        smoke.check_inventory_usb(usb)
        rows.append(("inventory usb", "ok"))
        smoke.check_describe(call("describe", {"item_id": smoke.usb_item_with_words(usb)}))
        rows.append(("describe", "ok, fenced words"))
        seen = {}
        last_read = None
        for ident in INSTRUMENTS:
            text, _ = settled("read", {"instrument": ident}, smoke.check_read)
            seen.update(check_reading_values(text))
            last_read = text
        missing = sorted(set(EXPECTED_READINGS) - set(seen))
        if missing:
            raise Broken(f"read: no reading from {missing}")
        rows.append(("read", f"ok, all {len(INSTRUMENTS)} instruments; values match the fake tree"))
        smoke.check_crosscheck(call("crosscheck", {}))
        rows.append(("crosscheck", "ok"))
        smoke.check_energy(call("energy", {}))
        rows.append(("energy", "ok"))
        # With no iron configured the reply is "joints: 0 detected on 0 iron(s)".
        smoke.check_joints(call("joints", {}))
        rows.append(("joints", "ok (no iron in this version)"))
        handle = re.search(r"handle (\S+) holds", last_read)
        if not handle:
            raise Broken("read: no stored handle named")
        smoke.check_session_query(call("session_query", {}), handle.group(1))
        rows.append(("session_query", "ok"))
        smoke.check_plan(call("plan", smoke.PLAN_ARGUMENTS))
        rows.append(("plan", "ok, one note planned; nothing changed"))
        # #443: explain's structured half on the live bench passes the checker.
        explained = call("explain", {"ref_id": handle.group(1)})
        if handle.group(1) not in explained:
            raise Broken("explain: the handle is not named in its own chain")
        rows.append(("explain", "ok"))
        source = re.search(r"^(?:stale: )?(\S+/\S+) \S+ = ", last_read, re.M)
        if not source:
            raise Broken("read: no source line to wait on")
        waited = call("wait_for", {"any": [{"source": source.group(1), "cmp": "lt", "value": "-1000000"}], "timeout_s": 1})
        if "timed_out" not in waited:
            raise Broken("wait_for: an impossible condition did not time out")
        rows.append(("wait_for", "ok, timed out as a normal result"))
        # render returns an image block and a legend, so it is not `call`'s
        # one text block (#408: the live session calls every tool).
        for kind in ("band", "bars", "histogram"):
            smoke.check_render(
                request("tools/call", {"name": "render", "arguments": {"from_handles": [handle.group(1)], "kind": kind}})
            )
        rows.append(("render", "ok, band, bars and histogram: one PNG image and a legend each"))
        child.stdin.close()
        if child.wait(timeout=30) != 0:
            raise Broken("exit: not clean after stdin closed")
        rows.append(("exit on end of input", "ok"))
    except (Broken, KeyError, ValueError, subprocess.TimeoutExpired, BrokenPipeError) as e:
        child.kill()
        child.wait()
        raise Broken(f"{type(e).__name__}: {e}") from e
    return rows



# ---- the daemon: principals, latches, the socket, restarts -------------------

# What the daemon and the front end write, fixed in crates/sawbones-mvp-host
# (daemon.rs REFUSED_UNMAPPED, front.rs DAEMON_CLOSED and NO_SOCKET). They are
# copied here on purpose: if either side's words change, this job fails and
# someone looks.
REFUSED_UNMAPPED = (
    '{"jsonrpc":"2.0","id":null,"error":{"code":-32001,"message":"refused: the user '
    'running this connection is not a principal of this bench"}}'
)
DAEMON_CLOSED = (
    "saw-bench front: the bench daemon closed the connection (it may have restarted, or "
    "refused this user); start the client again"
)
NO_SOCKET = (
    "saw-bench front: cannot reach the bench daemon's socket (is it running, and is this "
    "user in the socket's group?)"
)
# Groups that open instruments, or the bench's own. A login in any of them
# could reach a device without the daemon.
INSTRUMENT_GROUPS = {
    "sawbones", "dialout", "plugdev", "bluetooth", "gpio", "i2c", "spi", "uucp", "tty",
    "video", "input", "root", "sudo", "adm",
}


class Mcp:
    """One MCP connection over stdio to `cmd` (a saw-bench front)."""

    def __init__(self, cmd, label):
        self.label = label
        self.child = subprocess.Popen(
            cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True
        )
        self.next_id = 1

    def send(self, obj):
        self.child.stdin.write(json.dumps(obj) + "\n")
        self.child.stdin.flush()

    def request(self, method, params):
        mid = self.next_id
        self.next_id += 1
        self.send({"jsonrpc": "2.0", "id": mid, "method": method, "params": params})
        line = self.child.stdout.readline()
        if not line:
            raise Broken(f"{self.label}: {method}: the connection closed")
        reply = json.loads(line)
        if reply.get("id") != mid or "error" in reply:
            raise Broken(f"{self.label}: {method}: unexpected reply")
        return reply["result"]

    def init(self):
        self.request(
            "initialize",
            {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "ci-install", "version": "0"}},
        )
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def call(self, tool, arguments=None):
        result = self.request("tools/call", {"name": tool, "arguments": arguments or {}})
        content = result.get("content", [])
        if result.get("isError") is not False or len(content) != 1:
            raise Broken(f"{self.label}: {tool}: a tool error or an empty reply")
        return content[0]["text"]

    def status(self):
        return self.call("orient")

    def close(self):
        """Ends stdin and returns (exit status, stderr text)."""
        try:
            self.child.stdin.close()
        except OSError:
            pass
        try:
            code = self.child.wait(timeout=30)
        except subprocess.TimeoutExpired:
            self.child.kill()
            code = self.child.wait()
            raise Broken(f"{self.label}: the front end did not exit")
        return code, self.child.stderr.read()

    def kill(self):
        self.child.kill()
        self.child.wait()


def split_commands(args):
    """`CMD_A... :: CMD_B...` into two lists."""
    if "::" not in args:
        raise Broken("expected CMD_A :: CMD_B")
    i = args.index("::")
    return args[:i], args[i + 1 :]


def two_latches(name_a, name_b, cmd_a, cmd_b):
    """One principal's taint trips its latch on all its connections and on nobody else's."""
    a, b = Mcp(cmd_a, name_a), Mcp(cmd_b, name_b)
    extra = None
    try:
        a.init()
        b.init()
        sa, sb = a.status(), b.status()
        smoke.check_principal(sa, name_a)
        smoke.check_principal(sb, name_b)
        a0, b0 = smoke.latch_phrase(sa), smoke.latch_phrase(sb)
        if a0 != "host start" or b0 != "host start":
            raise Broken(f"before any outside text the latches say '{a0}' and '{b0}', not 'host start'")
        usb_list = a.call("inventory", {"kind": "usb"})
        if "UNTRUSTED_DATA" in usb_list:
            raise Broken("inventory returned outside text: it must be host-written fields only")
        usb = a.call("describe", {"item_id": smoke.usb_item_with_words(usb_list)})
        if "UNTRUSTED_DATA" not in usb:
            raise Broken("describe returned no fenced outside text, so the taint check proves nothing")
        a1 = smoke.latch_phrase(a.status())
        b1 = smoke.latch_phrase(b.status())
        if not a1.startswith("device input in turn"):
            raise Broken(f"{name_a}'s latch did not trip after outside text: '{a1}'")
        if b1 != b0:
            raise Broken(f"{name_b}'s latch changed ('{b0}' -> '{b1}') when {name_a} read outside text")
        # A second and a later connection of the first principal see the same latch.
        extra = Mcp(cmd_a, name_a)
        extra.init()
        e1 = smoke.latch_phrase(extra.status())
        if e1 != a1:
            raise Broken(f"another connection of {name_a} sees '{e1}', not '{a1}'")
        # And the other way round.
        b_list = b.call("inventory")
        if "UNTRUSTED_DATA" in b_list or smoke.latch_phrase(b.status()) != b0:
            raise Broken("inventory changed the latch or carried outside text")
        words = re.search(r"^  describe (instrument/\S+): latch text$", b_list, re.M)
        if not words:
            raise Broken("inventory: no instrument with words to describe")
        b.call("describe", {"item_id": words.group(1)})
        b2 = smoke.latch_phrase(b.status())
        a2 = smoke.latch_phrase(a.status())
        if not b2.startswith("device input in turn"):
            raise Broken(f"{name_b}'s latch did not trip: '{b2}'")
        if a2 != a1:
            raise Broken(f"{name_a}'s latch changed ('{a1}' -> '{a2}') when {name_b} read outside text")
    finally:
        for m in (a, b, extra):
            if m is not None:
                try:
                    m.close()
                except Broken:
                    m.kill()
    return [
        ("two principals", f"{name_a} and {name_b} are named by the daemon from their user ids"),
        ("latch trips for one", f"{name_a}: host start -> {a1}; {name_b} stayed '{b1}'"),
        ("latch shared per principal", f"a second connection of {name_a} sees '{e1}'; {name_b} tripping left {name_a} at '{a2}'"),
    ]


def latch_line(cmd):
    """The latch phrase `orient` carries for the user running `cmd`."""
    m = Mcp(cmd, "latch-line")
    try:
        m.init()
        return smoke.latch_phrase(m.status())
    finally:
        try:
            m.close()
        except Broken:
            m.kill()


def refused(cmd):
    """The daemon refuses this user with its one fixed line, before any tool.

    The line is read before this script sends anything."""
    child = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    try:
        line = child.stdout.readline()
        if line.rstrip("\n") != REFUSED_UNMAPPED:
            raise Broken(f"the refusal line is not the fixed one: {line!r}")
        try:
            child.stdin.write(json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "orient", "arguments": {}}}) + "\n")
            child.stdin.flush()
        except OSError:
            pass
        rest = child.stdout.read()
        if rest.strip():
            raise Broken(f"the refused user got more than the refusal: {rest!r}")
        code = child.wait(timeout=30)
        err = child.stderr.read().strip()
        if code != 3 or err != DAEMON_CLOSED:
            raise Broken(f"the front end ended with {code} and {err!r}, expected 3 and the fixed line")
    finally:
        child.kill()
        child.wait()


def no_socket(cmd):
    """A user outside the socket's group cannot reach it."""
    child = subprocess.run(cmd, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30)
    if child.returncode != 4 or child.stderr.strip() != NO_SOCKET or child.stdout:
        raise Broken(f"expected exit 4 and the fixed line; got {child.returncode}, {child.stderr!r}, {child.stdout!r}")


def kill_front(user, cmd_user, cmd_other):
    """Killing a user's front ends leaves the daemon serving others and the user again."""
    victim = Mcp(cmd_user, user)
    other = Mcp(cmd_other, "bystander")
    try:
        victim.init()
        other.init()
        victim.status()
        pid_before = subprocess.run(["systemctl", "show", "-p", "MainPID", "--value", "saw-bench"], capture_output=True, text=True).stdout.strip()
        subprocess.run(["sudo", "-n", "pkill", "-KILL", "-u", user, "-f", "saw-bench front"], check=False)
        time.sleep(1)
        smoke.check_orient(other.status(), mode="live")
        again = Mcp(cmd_user, user)
        try:
            again.init()
            smoke.check_orient(again.status(), mode="live")
        finally:
            again.close()
        pid_after = subprocess.run(["systemctl", "show", "-p", "MainPID", "--value", "saw-bench"], capture_output=True, text=True).stdout.strip()
        if pid_before != pid_after or pid_before in ("", "0"):
            raise Broken(f"the daemon's main process changed ({pid_before} -> {pid_after})")
    finally:
        victim.kill()
        try:
            other.close()
        except Broken:
            other.kill()


def restart_front(cmd):
    """Restarting the unit under an open front end ends it with the fixed line and status 3."""
    m = Mcp(cmd, "restart-front")
    try:
        m.init()
        m.status()
        subprocess.run(["sudo", "-n", "systemctl", "restart", "saw-bench"], check=True)
        try:
            code = m.child.wait(timeout=30)
        except subprocess.TimeoutExpired:
            raise Broken("the open front end did not exit after the daemon restarted")
        err = m.child.stderr.read().strip()
        if code != 3 or err != DAEMON_CLOSED:
            raise Broken(f"the front end ended with {code} and {err!r}, expected 3 and the fixed line")
    finally:
        m.kill()


def check_groups(users):
    """No login is in an instrument group; its groups are its own and sawbones-mcp."""
    rows = []
    for user in users:
        out = subprocess.run(["id", "-nG", user], capture_output=True, text=True, check=True).stdout.split()
        bad = sorted(set(out) & INSTRUMENT_GROUPS)
        if bad:
            raise Broken(f"{user} is in instrument group(s) {bad}")
        extra = sorted(set(out) - {user, "sawbones-mcp"})
        if extra:
            raise Broken(f"{user} is in groups beyond its own and sawbones-mcp: {extra}")
        rows.append(f"{user}: {' '.join(out)}")
    return rows


README_ROW = re.compile(r"^\| `(/[^`]+)` \| (socket|directory) \| `([^`]+)` \| `([^`]+)` \| `(0[0-7]{3})` \|$", re.M)


def check_socket_files(readme_path):
    """The socket, its directory and the state directory are what the README table says."""
    import grp
    text = Path(readme_path).read_text()
    rows = README_ROW.findall(text)
    paths = [r[0] for r in rows]
    for needed in ("/run/sawbones", "/run/sawbones/saw-bench.sock", "/var/lib/sawbones"):
        if needed not in paths:
            raise Broken(f"the README has no table row for {needed}")
    done = []
    for path, kind, owner, group, mode in rows:
        st = os.lstat(path)
        if kind == "socket" and not stat.S_ISSOCK(st.st_mode):
            raise Broken(f"{path} is not a socket")
        if kind == "directory" and not stat.S_ISDIR(st.st_mode):
            raise Broken(f"{path} is not a directory")
        got_owner = pwd.getpwuid(st.st_uid).pw_name
        got_group = grp.getgrgid(st.st_gid).gr_name
        got_mode = f"{stat.S_IMODE(st.st_mode):04o}"
        if (got_owner, got_group, got_mode) != (owner, group, mode):
            raise Broken(
                f"{path}: owner {got_owner}, group {got_group}, mode {got_mode}; "
                f"the README says {owner}, {group}, {mode}"
            )
        done.append(f"{path} {kind} {owner}:{group} {mode}")
    return done


# ---- the export outbox ------------------------------------------------------

FIXED = 51
MIN_ENTRY, MAX_ENTRY = 58, 263
IDENT = re.compile(rb"[A-Za-z0-9_./-]+")
DECIMAL = re.compile(rb"-?[0-9]+(\.[0-9]+)?")


def decode_entry(b):
    """Decode one saw-obs/1 entry (docs/flynnos-alignment.md, section 5).

    Refuses what the document says a decoder refuses: an unknown version or
    code, a reserved flag bit, a string outside its character set or cap, and
    trailing bytes. (It does not re-encode: it checks the same rules by hand.)"""
    if not MIN_ENTRY <= len(b) <= MAX_ENTRY:
        raise Broken(f"entry of {len(b)} bytes is outside {MIN_ENTRY}..{MAX_ENTRY}")
    if b[0] != 1:
        raise Broken(f"entry version {b[0]}, not 1")
    node = b[1:17]
    seq, t_rx, t_dev = struct.unpack(">Qqq", b[17:41])
    tq, unc, tsrc, flags, tier, ub, tr = struct.unpack(">BIBBBBB", b[41:51])
    if tq > 2 or tsrc > 3 or tier > 4 or ub > 2 or tr > 5:
        raise Broken("an unknown code in the fixed part")
    if flags & ~1:
        raise Broken("a reserved flag bit is set")
    pos = FIXED
    strings = []
    for cap in (64, 64, 64, 16):
        if pos >= len(b):
            raise Broken("entry ends inside the strings")
        n = b[pos]
        if n > cap or pos + 1 + n > len(b):
            raise Broken("a string is over its cap or runs past the entry")
        strings.append(b[pos + 1 : pos + 1 + n])
        pos += 1 + n
    if pos != len(b):
        raise Broken("trailing bytes after the entry")
    src, qty, val, unit = strings
    for what, s in (("src", src), ("qty", qty)):
        if not IDENT.fullmatch(s):
            raise Broken(f"{what} is empty or has a character outside the identifier set")
    if not DECIMAL.fullmatch(val):
        raise Broken("val is not decimal text")
    return {
        "node": node, "seq": seq, "t_rx": t_rx, "tq": tq, "tsrc": tsrc, "flags": flags,
        "tr": tr, "src": src.decode(), "qty": qty.decode(), "val": val.decode(),
        "unit": unit.decode("utf-8"),
    }


def split_records(data):
    """Split a segment into entry byte strings. Returns (records, torn_bytes).

    A final record that is cut short is returned as torn bytes (a reader of a
    live outbox can meet one mid-write); a bad length anywhere else is Broken."""
    records, pos = [], 0
    while pos < len(data):
        if len(data) - pos < 2:
            return records, len(data) - pos
        (n,) = struct.unpack(">H", data[pos : pos + 2])
        if not MIN_ENTRY <= n <= MAX_ENTRY:
            raise Broken(f"record length {n} at offset {pos} is outside {MIN_ENTRY}..{MAX_ENTRY}")
        if pos + 2 + n > len(data):
            return records, len(data) - pos
        records.append(data[pos + 2 : pos + 2 + n])
        pos += 2 + n
    return records, 0


def check_entries(segments, node_id, tsrc, now_ns=None, max_age_s=600):
    """Check entries across segments (a list of (first_seq_in_name, bytes)).

    Gap-free and duplicate-free sequence, one node id equal to the node-id file,
    t_rx never going back, tsrc as configured, plausible clock. Returns stats."""
    entries, torn = [], 0
    for index, (first, data) in enumerate(segments):
        records, torn_here = split_records(data)
        if torn_here:
            if index != len(segments) - 1:
                raise Broken(f"a torn record inside a segment that is not the newest (seg {first})")
            torn = torn_here
        decoded = [decode_entry(r) for r in records]
        if decoded and decoded[0]["seq"] != first:
            raise Broken(f"segment named for seq {first} starts at seq {decoded[0]['seq']}")
        entries.extend(decoded)
    if not entries:
        raise Broken("the outbox holds no entry")
    for prev, cur in zip(entries, entries[1:]):
        if cur["seq"] == prev["seq"]:
            raise Broken(f"duplicate sequence number {cur['seq']}")
        if cur["seq"] != prev["seq"] + 1:
            raise Broken(f"sequence gap: {prev['seq']} then {cur['seq']}")
        if cur["t_rx"] < prev["t_rx"]:
            raise Broken(f"t_rx went back at seq {cur['seq']}")
    for e in entries:
        if e["node"] != node_id:
            raise Broken(f"seq {e['seq']} carries a different node id than the node-id file")
        if e["tsrc"] != tsrc:
            raise Broken(f"seq {e['seq']} has tsrc {e['tsrc']}, the configuration says {tsrc}")
        if e["tr"] != 2:
            raise Broken(f"seq {e['seq']} has transport {e['tr']}, a sysfs reader writes 2")
        if e["tq"] != 0:
            raise Broken(f"seq {e['seq']} has time quality {e['tq']}, host receive is 0")
    if now_ns is not None:
        newest = entries[-1]["t_rx"]
        if abs(now_ns - newest) > max_age_s * 1_000_000_000:
            raise Broken(f"the newest t_rx is {abs(now_ns - newest) / 1e9:.0f} s from the clock")
    return {
        "count": len(entries), "first": entries[0]["seq"], "last": entries[-1]["seq"],
        "torn": torn, "sources": sorted({e["src"] for e in entries}),
        "entries": [(e["seq"], e["src"], e["val"]) for e in entries],
    }


def find_value(entries, after_seq, src, want, tol=1e-9):
    """An entry after `after_seq` from `src` whose value equals `want`.

    Proves a changed reading reached the outbox, not just heartbeats."""
    for seq, source, val in entries:
        if seq > after_seq and source == src and abs(float(val) - want) <= tol:
            return seq
    raise Broken(f"no entry after seq {after_seq} has {src} = {want}")


def segment_digest_hex(data):
    """The sealed-segment digest: SHA-256 of the tag `saw/seg/1` then the whole
    file (crates/sawbones-export/src/lib.rs, "Tag then data in hashes")."""
    import hashlib
    return hashlib.sha256(b"saw/seg/1" + data).hexdigest()


def check_mode_owner(path, st, owner, exact=None, forbid=0o077):
    """Owner is `owner`; mode is exactly `exact`, or has none of the `forbid` bits."""
    name = pwd.getpwuid(st.st_uid).pw_name
    if name != owner:
        raise Broken(f"{path}: owned by {name}, expected {owner}")
    mode = stat.S_IMODE(st.st_mode)
    if exact is not None and mode != exact:
        raise Broken(f"{path}: mode {mode:04o}, expected {exact:04o}")
    if exact is None and mode & forbid:
        raise Broken(f"{path}: mode {mode:04o} gives access to group or others")


def check_outbox_dir(state_dir, owner, tsrc, expect_node_sha=None):
    """Check the state directory as the unit's StateDirectory= and the export
    crate document it. Returns stats plus the node id's hex."""
    state = Path(state_dir)
    check_mode_owner(state, state.stat(), owner, exact=0o700)
    node_file = state / "node-id"
    check_mode_owner(node_file, node_file.stat(), owner, exact=0o600)
    node_id = node_file.read_bytes()
    if len(node_id) != 16:
        raise Broken(f"{node_file}: {len(node_id)} bytes, not 16")
    if node_id == bytes(16):
        raise Broken("the node id is 16 zero bytes")
    if expect_node_sha is not None:
        import hashlib
        if hashlib.sha256(node_id).hexdigest() != expect_node_sha:
            raise Broken("the node id changed")
    outbox = state / "outbox"
    check_mode_owner(outbox, outbox.stat(), owner)
    segments = []
    for seg in sorted(outbox.glob("seg-*.saw")):
        m = re.fullmatch(r"seg-(\d{20})\.saw", seg.name)
        if not m:
            raise Broken(f"{seg.name}: not a 20-digit segment name")
        check_mode_owner(seg, seg.stat(), owner, exact=0o600)
        segments.append((int(m.group(1)), seg.read_bytes()))
    for dig in outbox.glob("*.sha256"):
        if not re.fullmatch(r"seg-\d{20}\.saw\.sha256", dig.name):
            raise Broken(f"{dig.name}: not a segment digest name")
        if not (outbox / dig.name[: -len(".sha256")]).exists():
            raise Broken(f"{dig.name}: a digest with no segment")
        text = dig.read_text()
        if not re.fullmatch(r"[0-9a-f]{64}\n", text):
            raise Broken(f"{dig.name}: not 64 hex characters and a newline")
        seg_bytes = (outbox / dig.name[: -len(".sha256")]).read_bytes()
        if text.strip() != segment_digest_hex(seg_bytes):
            raise Broken(f"{dig.name}: does not match the segment's saw/seg/1 digest")
    ckpt = state / "checkpoint"
    if ckpt.exists() and ckpt.stat().st_size != 16:
        raise Broken("checkpoint is not 16 bytes")
    if not segments:
        raise Broken("no segment file in the outbox")
    stats = check_entries(segments, node_id, tsrc, now_ns=time.time_ns())
    import hashlib
    stats["node_sha"] = hashlib.sha256(node_id).hexdigest()
    return stats


# ---- self-test --------------------------------------------------------------


def encode_entry(node, seq, t_rx, src="usbpower/vbus", qty="volt_dc", val="5.012", unit="V",
                 tsrc=1, tr=2, tq=0, flags=0, version=1):
    def s(text):
        raw = text.encode()
        return bytes([len(raw)]) + raw
    fixed = bytes([version]) + node + struct.pack(">Qqq", seq, t_rx, -(2**63)) + struct.pack(
        ">BIBBBBB", tq, 0xFFFFFFFF, tsrc, flags, 0, 2, tr)
    return fixed + s(src) + s(qty) + s(val) + s(unit)


def record(entry):
    return struct.pack(">H", len(entry)) + entry


def self_test():
    """The checkers accept a good case and refuse canned bad ones."""
    smoke.self_test()
    node = bytes(range(1, 17))
    good = [encode_entry(node, i, 1_000 + i) for i in range(4)]

    def segs(entries, first=0):
        return [(first, b"".join(record(e) for e in entries))]

    stats = check_entries(segs(good), node, 1)
    assert (stats["count"], stats["first"], stats["last"], stats["torn"]) == (4, 0, 3, 0), stats
    # A final record cut short is a torn tail, reported not refused.
    cut = segs(good)[0][1] + record(encode_entry(node, 4, 2_000))[:30]
    assert check_entries([(0, cut)], node, 1)["torn"] == 30
    # A restart that continues the sequence is accepted across two segments.
    two = [(0, b"".join(record(e) for e in good[:2])), (2, b"".join(record(e) for e in good[2:]))]
    assert check_entries(two, node, 1)["count"] == 4

    other = bytes(16)
    bad_cases = {
        "a gap": segs([good[0], good[2]]),
        "a duplicate": segs([good[0], good[1], good[1]]),
        "a restart that reused a number": segs([good[0], good[1], encode_entry(node, 1, 1_900)]),
        "a restart that skipped a number": segs([good[0], good[1], encode_entry(node, 3, 1_900)]),
        "time going back": segs([good[0], encode_entry(node, 1, 500)]),
        "another node": segs([good[0], encode_entry(other, 1, 1_100)]),
        "the wrong time source": segs([good[0], encode_entry(node, 1, 1_100, tsrc=0)]),
        "the wrong transport": segs([encode_entry(node, 0, 1_000, tr=1)]),
        "a reserved flag": segs([encode_entry(node, 0, 1_000, flags=2)]),
        "an unknown version": segs([encode_entry(node, 0, 1_000, version=2)]),
        "an unknown time quality": segs([encode_entry(node, 0, 1_000, tq=3)]),
        "a bad source id": segs([encode_entry(node, 0, 1_000, src="a b/c")]),
        "val that is not decimal": segs([encode_entry(node, 0, 1_000, val="5.0e1")]),
        "an empty outbox": [(0, b"")],
        "a segment named for the wrong first number": segs(good, first=7),
        "trailing bytes": segs([good[0] + b"\x00"]),
        "a record length of zero": [(0, b"\x00\x00" + b"x" * 80)],
        "a torn record in an older segment": [(0, segs(good)[0][1] + record(good[0])[:20]), (5, segs(good, 5)[0][1])],
    }
    for name, segments in bad_cases.items():
        try:
            check_entries(segments, node, 1)
        except Broken:
            continue
        raise AssertionError(f"check_entries accepted {name}")

    # A changed reading must appear; heartbeats of other values do not count.
    entries = check_entries(segs(good), node, 1)["entries"]
    assert find_value(entries, 0, "usbpower/vbus", 5.012) == 1
    for args in ((0, "usbpower/vbus", 9.0), (3, "usbpower/vbus", 5.012), (0, "climate/temp", 5.012)):
        try:
            find_value(entries, *args)
        except Broken:
            continue
        raise AssertionError(f"find_value accepted {args}")
    import hashlib
    assert segment_digest_hex(b"abc") == hashlib.sha256(b"saw/seg/1abc").hexdigest()

    # Owner and mode.
    me = pwd.getpwuid(os.getuid()).pw_name

    class St:
        def __init__(self, uid, mode):
            self.st_uid, self.st_mode = uid, mode

    check_mode_owner("f", St(os.getuid(), stat.S_IFREG | 0o600), me, exact=0o600)
    check_mode_owner("d", St(os.getuid(), stat.S_IFDIR | 0o700), me)
    for uid, mode, owner, exact in [
        (os.getuid(), stat.S_IFREG | 0o644, me, 0o600),
        (os.getuid(), stat.S_IFREG | 0o640, me, None),
        (os.getuid(), stat.S_IFREG | 0o600, "nobody-such-user", 0o600),
    ]:
        try:
            check_mode_owner("f", St(uid, mode), owner, exact=exact)
        except Broken:
            continue
        raise AssertionError(f"check_mode_owner accepted mode {mode:o} owner {owner}")

    # The live-mode status and inventory checks.
    live = "bench: saw-bench (live) at T: 5 instrument(s), 5 serving, 0 starting, 0 withheld | withheld: none | x"
    check_live_status_complete(live)
    for bad in (
        live.replace("(live)", "(simulated)"),
        live.replace("5 serving", "4 serving"),
        live.replace("5 instrument(s)", "4 instrument(s)").replace("5 serving", "4 serving"),
        live.replace("0 withheld", "1 withheld"),
    ):
        try:
            check_live_status_complete(bad)
        except Broken:
            continue
        raise AssertionError(f"check_live_status_complete accepted {bad!r}")
    check_inventory_names("".join(f"instrument {i} (x), label l: serving\n" for i in INSTRUMENTS))
    for bad in ("", "instrument usbpower (x), label l: serving\n"):
        try:
            check_inventory_names(bad)
        except Broken:
            continue
        raise AssertionError("check_inventory_names accepted a short list")
    check_reading_values("usbpower/vbus volt_dc = 5.012 V (measured), x\n")
    try:
        check_reading_values("usbpower/vbus volt_dc = 9.000 V (measured), x\n")
    except Broken:
        pass
    else:
        raise AssertionError("check_reading_values accepted a wrong value")

    # The configuration and the fake tree agree with the config parser's idea of
    # a path (absolute, printable, no spaces).
    import tempfile
    with tempfile.TemporaryDirectory() as d:
        fake_tree(d)
        text = config_text(d)
        assert f'discover = "{d}/sys/class/hwmon"' in text
        assert (Path(d) / "sys/class/hwmon/hwmon3/name").read_text() == "powerz\n"
        set_value(d, "climate", 26.0)
        assert (Path(d) / "sys/class/hwmon/hwmon4/temp1_input").read_text() == "26000\n"
    # The daemon's configuration sections.
    with tempfile.TemporaryDirectory() as d:
        text = config_text(d, [("mac-1", 1001), ("mac-2", 1002)], "sawbones-mcp")
        assert '[daemon]\nsocket_group = "sawbones-mcp"' in text
        assert '[[principal]]\nname = "mac-1"\nuid = 1001' in text and 'name = "mac-2"\nuid = 1002' in text
        assert "[daemon]" not in config_text(d)
    # The words the daemon and the front end write are the ones copied here.
    crate = Path(__file__).resolve().parent.parent / "crates" / "sawbones-mvp-host" / "src"
    daemon_rs = (crate / "daemon.rs").read_text()
    front_rs = (crate / "front.rs").read_text()
    assert REFUSED_UNMAPPED in daemon_rs, "REFUSED_UNMAPPED differs from daemon.rs"
    assert DAEMON_CLOSED + "\\n" in front_rs, "DAEMON_CLOSED differs from front.rs"
    assert NO_SOCKET + "\\n" in front_rs, "NO_SOCKET differs from front.rs"
    # The README table the socket check reads.
    readme = Path(__file__).resolve().parent.parent / "deploy" / "brain" / "README.md"
    rows = README_ROW.findall(readme.read_text())
    assert {r[0] for r in rows} >= {"/run/sawbones", "/run/sawbones/saw-bench.sock", "/var/lib/sawbones"}, rows
    sock = [r for r in rows if r[0].endswith(".sock")][0]
    assert sock[1:] == ("socket", "sawbones", "sawbones-mcp", "0660"), sock
    # The instrument-group list covers the groups the README and the unit name.
    assert {"sawbones", "dialout", "plugdev", "bluetooth"} <= INSTRUMENT_GROUPS
    # Two connections' commands split on ::.
    assert split_commands(["a", "b", "::", "c"]) == (["a", "b"], ["c"])
    try:
        split_commands(["a"])
    except Broken:
        pass
    else:
        raise AssertionError("split_commands accepted a missing ::")
    # check_principal with a live status.
    named = "bench: saw-bench (live) at T: 5 instrument(s), 5 serving, 0 starting, 0 withheld | principal: mac-1 (from the connecting user's id; x)"
    check_live_status_complete(named, "mac-1")
    try:
        check_live_status_complete(named, "mac-2")
    except Broken:
        pass
    else:
        raise AssertionError("a status naming another principal passed")
    print("self-test ok")


def main(argv):
    if argv[1:] == ["--self-test"]:
        self_test()
        return 0
    try:
        if len(argv) == 3 and argv[1] == "fake-tree":
            fake_tree(argv[2])
        elif len(argv) == 5 and argv[1] == "set-value":
            set_value(argv[2], argv[3], argv[4])
        elif len(argv) >= 3 and argv[1] == "config":
            principals, group, rest = [], None, argv[3:]
            while rest:
                if rest[0] == "--principal" and len(rest) >= 2 and "=" in rest[1]:
                    name, uid = rest[1].split("=", 1)
                    principals.append((name, int(uid)))
                    rest = rest[2:]
                elif rest[0] == "--socket-group" and len(rest) >= 2:
                    group, rest = rest[1], rest[2:]
                else:
                    print(__doc__, file=sys.stderr)
                    return 2
            sys.stdout.write(config_text(argv[2], principals, group))
        elif len(argv) >= 5 and argv[1] == "two-latches":
            cmd_a, cmd_b = split_commands(argv[4:])
            print("| Check | Result |")
            print("| --- | --- |")
            for step, result in two_latches(argv[2], argv[3], cmd_a, cmd_b):
                print(f"| `{step}` | {result} |")
        elif len(argv) >= 3 and argv[1] == "latch-line":
            print(latch_line(argv[2:]))
        elif len(argv) >= 3 and argv[1] == "refused":
            refused(argv[2:])
            print("refused with the fixed line, before any tool, and disconnected")
        elif len(argv) >= 3 and argv[1] == "no-socket":
            no_socket(argv[2:])
            print("could not reach the socket: exit 4 with the fixed line")
        elif len(argv) >= 5 and argv[1] == "kill-front":
            cmd_user, cmd_other = split_commands(argv[3:])
            kill_front(argv[2], cmd_user, cmd_other)
            print("the daemon kept serving: the other connection, a new one, same main process")
        elif len(argv) >= 3 and argv[1] == "restart-front":
            restart_front(argv[2:])
            print("the open front end exited 3 with the fixed line")
        elif len(argv) >= 3 and argv[1] == "groups":
            for row in check_groups(argv[2:]):
                print(row)
        elif len(argv) == 3 and argv[1] == "socket-check":
            for row in check_socket_files(argv[2]):
                print(row)
        elif len(argv) >= 3 and argv[1] == "session":
            rest = argv[2:]
            principal = None
            if rest[:1] == ["--principal"] and len(rest) >= 3:
                principal, rest = rest[1], rest[2:]
            rows = run_session(rest, principal=principal)
            print("| Tool | Result |")
            print("| --- | --- |")
            for step, result in rows:
                print(f"| `{step}` | {result} |")
        elif len(argv) >= 4 and argv[1] == "outbox":
            # outbox STATE_DIR OWNER [--node-sha SHA] [--after-last N --after-count M]
            state, owner, rest = argv[2], argv[3], argv[4:]
            opts = dict(zip(rest[::2], rest[1::2]))
            stats = check_outbox_dir(state, owner, 1, opts.get("--node-sha"))
            if "--after-last" in opts and stats["last"] <= int(opts["--after-last"]):
                raise Broken(f"the outbox did not continue: last seq {stats['last']}, was {opts['--after-last']}")
            if "--after-count" in opts and stats["count"] <= int(opts["--after-count"]):
                raise Broken(f"the outbox did not grow: {stats['count']} entries, was {opts['--after-count']}")
            if "--expect" in opts:
                src, want = opts["--expect"].split("=", 1)
                find_value(stats["entries"], int(opts.get("--after-last", -1)), src, float(want))
            for key in ("count", "first", "last", "torn", "node_sha"):
                print(f"{key}={stats[key]}")
            print("sources=" + ",".join(stats["sources"]))
        else:
            print(__doc__, file=sys.stderr)
            return 2
    except Broken as e:
        print(f"install_to_working: FAILED: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
