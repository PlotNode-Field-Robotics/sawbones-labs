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

## Which readers the host serves, and which are libraries only

| Reader | Kind in the file | Served by `saw-bench` |
| --- | --- | --- |
| OWON XDM1241 meter | `xdm1241` | yes (the one reader that sends: fixed SCPI questions) |
| POWER-Z KM003C | `km003c` | yes |
| SHT45, DS18B20, DHT22 | `sht45`, `ds18b20`, `dht22` | yes |
| KXTJ3 accelerometer | `accel` | yes (in `--sim` too, since #337) |
| LD2410C radar | `ld2410` | yes (receive only) |
| Brain health | `brain` | yes |
| Pinecil V2 | `pinecil` | yes |
| Listen-only serial tap (`sawbones-serial-tap`) | `serial_tap` | yes (#337), counters only, see below |
| Passive network checks (`sawbones-netcheck`) | `netcheck` | yes (#337): link state and `ethtool -S` counters only |
| Acting network checks (cable test, `iperf3`, an active or passive Wi-Fi scan) | none | **no**: library only, unreachable from the file |
| Serial sending (`sawbones-serial-send`) | none | **no**: library only |
| Solar Assistant MQTT (`sawbones-solar-assistant`) | none | **no**: library only. It connects over the network to another computer with credentials and brings that computer's topic and payload text, so it is not passive in the sense this host needs. Left unwired on purpose |

### Serial taps: what the agent sees

A `serial_tap` records a line it does not own (the inverter's RS232, the battery's RS485) to a file and serves **only numbers about the capture**. No captured byte and no decoded text reaches any tool reply, log line or the export outbox.

```toml
[[instrument]]
id = "inverter_tap"
kind = "serial_tap"
label = "inverter-line"           # not a path; must not contain the word "synthetic"
port = "/dev/sawbones/inverter"   # opened receive only, read-only
line = "9600-8N1"                 # default 9600-8N1; to verify from captures
max_seconds = 600                 # 1 to 86400, default 600
max_bytes = 1048576               # 1 to 67108864, default 1 MiB
```

It needs `--state-dir`: files go to `<state-dir>/captures/<id>-<n>.jsonl` (directory mode 0700, files created new with mode 0600; a state directory inside a git work tree is refused). A tap stops capturing at its time or byte cap and keeps serving its final counts. A fault or a hang-up starts a new file; at most 64 per tap per run. Channels (quantity `count`, no unit): `bytes`, `chunks`, `frames_crc_ok`, `quiet_reads`, `unframed_runs`, `file_bytes`, `last_byte_unix_s` (absent until a byte is heard). `unframed_runs` counts stretches of bytes that matched no CRC-valid frame; a frame with a bad checksum is one, and so is line noise: the tap cannot tell them apart. A line that has only ever been quiet is *serving* with `bytes` 0, not absent. `read` on a tap trips the taint latch like any `read`; the numbers are still device-derived.

### Network checks

`netcheck` reads link state under `/sys/class/net` and runs `ethtool -S <interface>` (the only command the host's runner will start; any other command line is refused before it reaches a process, and only `ethtool` has a path). Only the `Instrument` side of the library is handed to the host, so `cable_test`, `iperf` and an active `wifi_survey` cannot be called, and the file has no key that could ask. Counter names come from the driver's own text; they are checked as channel names and shown inside `read`'s fenced, latch-tripping lines.

```toml
[[instrument]]
id = "lan"
kind = "netcheck"
interface = "eth0"                # a kernel interface name
net_root = "/sys/class/net"       # optional
```

## Running it in sim mode from Claude Code on a Mac

The simulated bench needs no hardware: the real readers run against a simulated meter, a simulated radar link, a simulated solar-line tap (synthetic Modbus RTU frames, one with a bad checksum, plus a text marker that must never appear in a reply), a network check over a fake interface and fake `/sys` and `/proc` trees in a temporary directory (removed on exit).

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

Kinds: `xdm1241`, `km003c`, `sht45`, `ds18b20`, `dht22`, `accel`, `ld2410`, `brain`, `pinecil`, `serial_tap`, `netcheck`. Pairs name source ids (`ds18b20-0/probe`, `km003c/vbus`), never quantities. `discover` works for `km003c` and `sht45` and needs exactly one match.

## Not here yet

- An MCP tool for meter changes (#272), transport authentication (#211).
- Serial sending, and the acting network checks (cable test, `iperf3`, Wi-Fi scans): libraries only, with typed consent, out of the tool list and out of the file. Solar Assistant's MQTT reader is left unwired too (see above).
- `structuredContent`: results are text only.
