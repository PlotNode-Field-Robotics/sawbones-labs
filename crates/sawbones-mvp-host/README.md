# sawbones-mvp-host (PROVISIONAL)

The bench MVP host, `saw-bench`. One process owns the bench's read-only instruments, polls them, cross-checks them, stamps trust tiers and serves the results over MCP (T.R.I.A.G.E.) on `sawbones-mcp`'s server loop. It switches nothing on the thing under test, and the only bytes it sends on a serial port are the meter's fixed SCPI questions.

**Nothing here has run against real hardware yet** (it arrives 8 to 12 December 2026).

## Tools (read class only)

| Tool | Arguments | Returns | Trips the taint latch |
| --- | --- | --- | --- |
| `bench_status` | none | One line: instruments by state, pairs (any disagreement named), readings made and measured, readings over the bench limit, the meter-change policy, handles | No |
| `inventory` | none | Each instrument: kind, label, state (serving, starting, or withheld and why), health counters, opens and re-identifications; the identity strings it gave, fenced | Yes, when an identity string is shown |
| `usb_inventory` | none | The USB tree: port, vendor and product id, speed, parent, serial nodes, candidate bench roles; descriptor strings fenced | Yes |
| `read` | `instrument` | The latest reading of each channel (exact decimal, unit, tier, receive time) and an `rd-N` handle to the readings kept | Yes |
| `crosscheck` | none | Each configured pair: last verdict (AGREE, DISAGREE, not comparable, waiting), the two values, tolerance, counts | Yes, when values are shown |
| `energy` | none | Charge and energy through each power meter, **computed by the host** from its VBUS and IBUS readings | Yes |
| `session_query` | `handle`, `from`, `to`, all optional | The handles, or per channel count, last, minimum, maximum and how many were measured over a window | Yes, for a handle |

The tool list and the `initialize` result are pinned in `tests/golden/`. Bless changes with `SAWBONES_BLESS=1 cargo test -p sawbones-mvp-host --test golden` and review the diff.

**Tiers.** A lone instrument's value is `unverified`. A value is `measured` only when a pair the operator configured as the same node agrees (same quantity, same unit, within the pair's tolerance and skew). A disagreement is shown as a result: neither value is trusted.

**Identity.** Each instrument's identity is pinned at its first identify. After a link error, a fault or a lost link the host re-identifies it (opening a fresh reader after a fault or an unplug), and serves nothing from it until it identifies as the pinned instrument. A swapped or reflashed meter stays withheld; check it and restart `saw-bench` to accept a new one.

**Meter changes.** Changing the meter's function, range or rate is in the library (`Host::configure`), classed by `ConfigEffect`. Instrument-only changes are made and logged. Changes that drive a test current (ohms, continuity, diode, capacitance) or drop the input resistance (current functions) are refused by default, by decision [#311](https://github.com/rafe-walker/sawbones-labs/issues/311), unless the file sets `allow_stimulus = true`; each is logged with its effect. **There is no MCP tool for it yet**: it is not a pure read, the naming rule puts it in an invoke class, and the read-class-only guard stays until [#272](https://github.com/rafe-walker/sawbones-labs/issues/272).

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

`deploy/brain/saw-bench.service` runs `saw-bench --headless`: the poll loop only, no MCP, readings handed to the reading sink (the export outbox, when it lands). Until then the service has nothing to keep, so leave it disabled.

## Configuration

TOML, strict: an unknown key, a key that does not fit the instrument's kind, a duplicate id or an out-of-range value is an error. No secrets: endpoints are device paths.

```toml
[host]
poll_ms = 1000            # default poll period, 50 to 3600000
history = 64              # readings kept per channel, 1 to 1024
allow_stimulus = false    # decision #311
bench_max_volts = "12"    # volt readings above this are counted as exceptions
usb_sys_root = "/sys"

[[instrument]]
id = "meter"              # at most 32 bytes: letters, digits, '_', '-', '.'
kind = "xdm1241"
label = "/dev/sawbones/meter"   # recorded in provenance; default: the id
port = "/dev/sawbones/meter"    # a udev name, not a by-id path
line = "115200-8N1"       # optional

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

[[pair]]
name = "vbus"
a = "meter/primary"       # source ids, <instrument>/<channel>
b = "usbpower/vbus"
relative_ppm = 5000       # under 1000000
absolute = "0.005"        # exact decimal, in the shared unit
max_skew_ms = 2000        # 1 to 60000
```

Kinds: `xdm1241`, `km003c`, `sht45`, `ds18b20`, `dht22`, `accel`, `ld2410`, `brain`. `discover` works for `km003c` and `sht45` and needs exactly one match.

## Not here yet

- An MCP tool for meter changes (#272), transport authentication (#211).
- The export outbox (it implements `ReadingSink`), serial sending, the Pinecil Bluetooth backend, network and cable checks.
- `structuredContent`: results are text only.
