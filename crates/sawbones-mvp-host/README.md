# sawbones-mvp-host (PROVISIONAL)

The bench MVP host, `saw-bench`. One process owns the bench's read-only instruments, polls them, cross-checks them, stamps trust tiers and serves the results over MCP (T.R.I.A.G.E.) on `sawbones-mcp`'s server loop. It switches nothing on the thing under test, and the only bytes it sends on a serial port are the meter's fixed SCPI questions.

**Nothing here has run against real hardware yet** (it arrives 8 to 12 December 2026).

## Tools (read class only)

| Tool | Arguments | Returns | Trips the taint latch |
| --- | --- | --- | --- |
| `bench_status` | none | One line: instruments by state, pairs (any disagreement named), readings made, measured and held, readings over the bench limit, the meter-change policy, the outbox (entries, last sequence, held times, failures), handles | No |
| `inventory` | none | Each instrument: kind, label, state (serving, starting, or withheld and why), health counters, opens and re-identifications; the identity strings it gave, fenced | Yes, when an identity string is shown |
| `usb_inventory` | none | The USB tree: port, vendor and product id, speed, parent, serial nodes, candidate bench roles; descriptor strings fenced | Yes |
| `read` | `instrument` | The latest reading of each channel (exact decimal, unit, tier, receive time) and an `rd-N` handle to the readings kept. A withheld instrument's last values, marked STALE with the reason and age | Yes |
| `crosscheck` | none | Each configured pair: last verdict (AGREE, DISAGREE, not comparable, waiting), the two values, tolerance, counts | Yes, when values are shown |
| `energy` | none | Charge and energy through each power meter, **computed by the host** from its VBUS and IBUS readings | Yes |
| `joints` | none | Joints detected on each Pinecil from its telemetry (power surge with a tip dip): start, duration, lowest tip, recovery, peak power | Yes |
| `session_query` | `handle`, `from`, `to`, all optional | The handles, or per channel count, last, minimum, maximum and how many were measured over a window | Yes, for a handle |

The tool list and the `initialize` result are pinned in `tests/golden/`. Bless changes with `SAWBONES_BLESS=1 cargo test -p sawbones-mvp-host --test golden` and review the diff.

**Tiers.** A lone instrument's value is `unverified`. A reading that belongs to a configured pair is held until its pairs are checked (or the pair's skew passes), then released: `measured` only if at least one of its pairs agreed (same quantity and unit, within tolerance, skew and maximum age, through `corroborate_fresh`) and no disagreement touches it or any reading it agreed with. A disagreement is shown as a result.

**Identity and health.** Each instrument's identity is pinned at its first identify. The host follows each reader's own health: it withholds an instrument only when its health is `Faulted` or `Absent` or a poll returned `IdentityChanged` (one link error or a partial poll does not). A withheld instrument's reader is replaced, and the fresh one must identify as the pinned instrument before it serves again; its last values stay visible, marked stale. A swapped or reflashed meter stays withheld; check it and restart `saw-bench` to accept a new one.

**Outbox.** With `--state-dir` (and always in `--sim`, in a temporary directory) every reading goes through the change filter (send on change, plus the configured heartbeat) into the `saw-obs/1` export outbox under `<state-dir>/outbox`, with the node id kept in the state directory. A failed write is counted and shown in `bench_status`; it never stops readings being served.

**Meter changes.** Changing the meter's function, range or rate is in the library (`Host::configure`), classed by `ConfigEffect`. Instrument-only changes are made and logged. Changes that drive a test current (ohms, continuity, diode, capacitance) or drop the input resistance (current functions) are refused by default, by decision [#311](https://github.com/rafe-walker/sawbones-labs/issues/311), unless the file sets `allow_stimulus = true`; each is logged with its effect. A range or rate change is refused too while the meter's last poll reported a stimulus function (resistance, continuity, diode, capacitance, a current function) or no function at all, because there the range sets the test current or the shunt (#332); only a change of function to an instrument-only function is made then. The reader also asks the meter for its function before a range or rate change and refuses, sending nothing, if the dial moved since the last poll. A small window remains: the dial could still be turned in the few milliseconds between the meter's answer and the command. **Leave that switch off on the bench MVP.** The owner decided on 2 December 2026 that the agent never sets a stimulus function on this bench: the person turns the dial and the agent reads whatever function the meter reports. A current function puts the meter's shunt across its probes, and software cannot see where the probes are. This will be revisited when the bench has a physical press. **There is no MCP tool for it yet**: it is not a pure read, the naming rule puts it in an invoke class, and the read-class-only guard stays until [#272](https://github.com/rafe-walker/sawbones-labs/issues/272).

## Running it in sim mode from Claude Code on a Mac

The simulated bench needs no hardware: the real readers run against a simulated meter, a simulated radar link and fake `/sys` and `/proc` trees in a temporary directory (removed on exit).

```sh
cargo install --locked --path crates/sawbones-mvp-host
claude mcp add --transport stdio saw-bench -- saw-bench --sim
```

Or, for one project, in `.mcp.json`:

```json
{
  "mcpServers": {
    "saw-bench": { "type": "stdio", "command": "saw-bench", "args": ["--sim"] }
  }
}
```

Simulated time moves one poll period per tool call. The read tools change nothing, so they can be allowed without a prompt:

```json
{
  "permissions": {
    "allow": [
      "mcp__saw-bench__bench_status",
      "mcp__saw-bench__inventory",
      "mcp__saw-bench__usb_inventory",
      "mcp__saw-bench__read",
      "mcp__saw-bench__crosscheck",
      "mcp__saw-bench__energy",
      "mcp__saw-bench__joints",
      "mcp__saw-bench__session_query"
    ]
  }
}
```

On a Mac, serial ports are not supported (`sawbones-serial` is Linux only); sim mode works everywhere the tests run.

## Running it on the brain

Build on the brain (or cross-build for aarch64) and install to `/usr/local/bin/saw-bench`. Write the configuration to `/etc/sawbones/saw-bench.toml` (see the format below). From Claude Code on the Mac, run it over SSH as a stdio server:

```sh
claude mcp add --transport stdio saw-bench -- ssh brain saw-bench --config /etc/sawbones/saw-bench.toml
```

There is no transport authentication yet ([#211](https://github.com/rafe-walker/sawbones-labs/issues/211)): whoever can run the command can read the bench. SSH is the authentication for now.

`deploy/brain/saw-bench.service` runs `saw-bench --headless`: the poll loop and the export outbox in `/var/lib/sawbones`, no MCP.

## Configuration

TOML, strict: an unknown key, a key that does not fit the instrument's kind, a duplicate id or an out-of-range value is an error. No secrets: endpoints are device paths.

```toml
[host]
poll_ms = 1000            # default poll period, 50 to 3600000
history = 64              # readings kept per channel, 1 to 1024
allow_stimulus = false    # decision #311
bench_max_volts = "12"    # volt readings above this are counted as exceptions
usb_sys_root = "/sys"
time_source = "real_time_clock"   # unknown (default), real_time_clock, network_time, gnss
heartbeat_s = 60          # outbox heartbeat for unchanged values, 0 to 86400

[[instrument]]
id = "meter"              # at most 32 bytes: letters, digits, '_', '-', '.'
kind = "xdm1241"
label = "/dev/sawbones/meter"   # recorded in provenance; default: the id
port = "/dev/sawbones/meter"    # a udev name, not a by-id path
line = "115200-8N1"       # optional
temp_unit = "celsius"     # optional: set only if the meter shows °C, so its thermocouple can be cross-checked

[[instrument]]
id = "usbpower"
kind = "km003c"
discover = "/sys/class/hwmon"   # or sysfs = "/sys/class/hwmon/hwmon3"

[[instrument]]
id = "ds18b20-0"
kind = "ds18b20"
sysfs = "/sys/bus/w1/devices/28-..."

[[instrument]]
id = "radar"
kind = "ld2410"           # receive only
port = "/dev/sawbones/radar"

[[instrument]]
id = "brain"
kind = "brain"            # sys_root and proc_root default to /sys and /proc

[[instrument]]
id = "pinecil"
kind = "pinecil"
label = "pinecil-bench"
address = "00:00:00:00:00:00"   # stays in this file and the Bluetooth backend; never shown or recorded
adapter = "hci0"          # optional

[[pair]]
name = "vbus"
a = "meter/primary"       # source ids, <instrument>/<channel>
b = "usbpower/vbus"
relative_ppm = 5000       # under 1000000
absolute = "0.005"        # exact decimal, in the shared unit
max_skew_ms = 2000        # 1 to 60000
max_age_ms = 5000         # optional; default skew plus the longer poll period
```

Kinds: `xdm1241`, `km003c`, `sht45`, `ds18b20`, `dht22`, `accel`, `ld2410`, `brain`, `pinecil`. Pairs name source ids (`ds18b20-0/probe`, `km003c/vbus`), never quantities. `discover` works for `km003c` and `sht45` and needs exactly one match.

## Not here yet

- An MCP tool for meter changes (#272), transport authentication (#211).
- Serial sending, and the network and cable checks (their acting operations need typed consent and stay out of the tool list).
- `structuredContent`: results are text only.
