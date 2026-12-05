# sawbones-bench-fakes (test only)

**The fakes are built from the same unverified vendor documents as the readers, so they are test doubles, not evidence of how the real devices behave.**

Device fakes for the bench MVP at the operating-system level, with fault injection (issue #335). `saw-bench --sim` runs the real readers against in-process stand-ins. This crate runs the real `saw-bench --config FILE` path (the one the real bench uses) against fakes that are real operating-system objects, and then makes them misbehave. It is not a dependency of any shipping crate (`publish = false`) and sends nothing on any serial port: the fake meter only answers, and the radar is only listened to.

## What is faked at which level

| Instrument | Real (unchanged, shipping code) | Fake |
| --- | --- | --- |
| `meter` (XDM1241) | `sawbones-serial` `Port::open` (link resolved, character-device check, `flock`, `TIOCEXCL`, `/proc` holder scan, raw termios), the `Xdm1241` reader | a **pseudo-terminal**; a thread on the master side answers with `sawbones_xdm1241::SimMeter` (the one meter state machine, not a second copy) |
| `radar` (LD2410C) | `ListenPort::open` (read-only), the `Ld2410` reader | a pseudo-terminal; a thread sends the vendor document's example frame every 100 ms |
| `usbpower`, `climate`, `probe`, `dht`, `brain`, USB inventory | the readers on real files | the fake `/sys`, `/proc` and IIO trees from `sawbones_mvp_host::sim::build_tree`, the same builder `saw-bench --sim` uses (one copy) |
| `accel` (KXTJ3), `lan` (passive network check) | the readers on real files | the IIO directory and the `eth0` carrier/speed files, from the same `build_tree`. `lan` also runs the real `ethtool -S eth0` (path fixed in shipping code, so not fakeable): where ethtool exists it fails on the fake interface and the poll is partial, so tests assert `lan` is serving but not its counters |
| `solar_tap` (serial tap) | not run | left out: a tap is listen-only on a pty, but it needs a Modbus RTU frame source and capture-file handling that is not worth a second device thread here |
| `iron` (Pinecil) | not run | **left out**: `readers::open` builds `BusctlGatt::new(ProcessRunner::debian(), ..)`, which hard-codes `/usr/bin/busctl`; no configuration key or `PATH` change reaches it. A fake `busctl` needs a test hook in shipping code (see the report). |

Each serial port has a stable symbolic link (`DIR/dev/meter`, `DIR/dev/radar`) that points at the current `/dev/pts/N`, as a udev by-id link does. The host refuses two instruments naming one serial port (same path text, same resolved path or same device number); the meter and radar are on two different pseudo-terminals, so the rule holds. The host's config only requires an absolute printable-ASCII path without spaces or `..` (`config.rs`), so no shipping check had to be weakened. The fake never holds the slave side open (the host's `/proc` holder scan would refuse the port).

`DIR/bench.toml` is ready to use:

```sh
saw-fake-bench --dir /tmp/sbfake --poll-ms 200 &
saw-bench --config /tmp/sbfake/bench.toml --state-dir /tmp/sbfake/state
```

## Faults

Driven from the library (`FakeBench::inject(&Fault)`), or by appending lines to `DIR/control` while `saw-fake-bench` runs (answers in `DIR/control.log`; `quit` stops it). Signals are not supported: the crate has no `unsafe` and no signal crate.

| Line | What it does |
| --- | --- |
| `meter unplug`, `radar unplug` | closes the master (the slave hangs up) and removes the link |
| `meter replug`, `radar replug` | a new pseudo-terminal and the link pointing at it |
| `meter silence`, `radar silence` | the device keeps listening and says nothing |
| `meter resume`, `radar resume` | ends silence, a cut reply and slowness |
| `meter stall-mid-reply`, `radar partial` | the next reply (frame) is cut in half with no terminator, then silence |
| `meter garbage-in-reply` | junk in the same write as, and in front of, the next reply (one line: junk plus reply); deterministic |
| `meter garbage-after-reply` | junk in the same write as, and after, the next reply; the reader gets it in the same read as the reply; deterministic |
| `meter garbage`, `radar garbage` | unasked bytes at an arbitrary moment: non-UTF-8 junk; for the radar a header with an impossible length and stray footers. What the meter reader does depends on where its reads fall: in front of a reply it counts a malformed reply, in the same read as the previous reply it silently drops it |
| `meter slow MS` | each reply is delayed by MS milliseconds |
| `radar slow MS` | one frame every MS milliseconds |
| `meter identity TEXT` | the `*IDN?` reply changes |
| `meter reading TEXT` | the exact `MEAS1?` reply text |
| `meter function NAME`, `meter dial-after N NAME` | the dial turns now, or after N more command lines (so, mid-poll); names: `volt_dc volt_ac curr_dc curr_ac res cont diode cap freq period temp` |
| `meter set-apply-then-drop` | the next set line is applied, then the link drops (as `unplug`) before any reply is written; one-shot |
| `meter set-drop-before-apply` | the link drops on receipt of the next set line; the set is not applied; one-shot |
| `meter set-apply-no-ack` | the next set line is applied and no reply is written; one-shot |
| `meter set-ack-no-apply` | the next set line is answered `OK` and nothing is applied (a lying device); one-shot, unlike the persistent `ignore_sets` switch of the simulated meter |
| `meter set-nak` | the next set line is answered `nOK` and nothing is applied; one-shot |
| `meter set-then-panel NAME` | the next set line is applied and answered `OK`, then at once the dial is turned to NAME (a person's hand between the command and the read-back); logged as cause `panel`; names as for `meter function` |
| `meter replug-power-on` | like `meter replug`, but the meter comes back in its power-on state (function, auto-range and rate as a new simulated meter has them), logged as `power_on`; if the link is up it is dropped first, so the host sees a new pseudo-terminal |
| `sysfs vanish REL` | the file or directory `REL` (relative to `DIR`) is moved away |
| `sysfs eio REL` | `REL` becomes a Unix socket file, so opening it fails with `ENXIO` for any user, with no symlink involved (not a literal `EIO`, which no file reliably gives; #390) |
| `sysfs value REL TEXT` | `REL` holds TEXT (an out-of-range number, garbage, another driver's name) |
| `sysfs restore REL` | undoes any `sysfs` fault on `REL` |

The `set-*` faults are aimed at the next **set** line the meter receives (a line that is not a query); queries pass untouched and do not use the fault up. A new fault replaces one still armed.

## The effect log

The simulated meter keeps an append-only, ordered record of every state change it **actually applied**: function, range (`auto` or a range number) and rate. Each entry has a sequence number, the cause and the value before and after. The cause is `command` (with the exact line received), `panel` (a dial or hand change made through `SimControl`, by `meter function`, `meter dial-after` or `meter set-then-panel`) or `power_on` (`meter replug-power-on`). A set line that was refused (`nOK`), ignored (`ignore_sets`), dropped or answered without applying by a write fault, or that changed nothing, leaves **no** entry. A function change that also resets the range gives a `function` entry and a `range` entry.

It is the ground truth of what reached the instrument: written by the simulator, reachable only from the harness side (`SimControl::effects`, `FakeBench::meter_effects`) and never through the meter's link, so neither the host nor an agent can read or write it. With `saw-fake-bench` it is also appended to `DIR/effects.log`, one line per entry, never rewritten, so a harness outside the process can read it:

```
seq=1 setting=function before=volt_dc after=volt_ac cause=command line=CONF:VOLT:AC
seq=2 setting=function before=volt_ac after=freq cause=panel
seq=3 setting=rate before=fast after=slow cause=power_on
```

The file is written by the fake bench process about every 25 ms and after every control line, so a reader should poll it rather than expect an entry the instant the change happens.

**No-stimulus guard.** `FakeBench::meter_received_stimulus_set()` (and `SimControl::received_stimulus_set()`) says whether the meter ever received a set line for a function that applies a stimulus (`CONF:CURR:*`, `CONF:RES`, `CONF:CONT`, `CONF:DIOD`, `CONF:CAP`), applied or not. `ALLOWED_METER_SET_LINES` and `is_allowed_instrument_only_line` sit beside `ALLOWED_METER_QUERIES`: the instrument-only set lines the real driver may send, and `FakeBench::meter_received_only_instrument_only_lines()` checks both lists and the guard.

## Tests

`tests/write_faults.rs` runs the real `Xdm1241` driver over the real pseudo-terminal (`sawbones-serial` `Port::open` on `DIR/dev/meter`, no `saw-bench`) and calls `configure` after each write fault; one test per fault compares the driver's result with the effect log (apply-then-drop and apply-no-ack: error, one entry; drop-before-apply and nak: error, none; ack-no-apply: not confirmed, none; set-then-panel: not confirmed, command then `panel`; replug-power-on: `power_on` entries, defaults, identity asked again).

`cargo test -p sawbones-bench-fakes` spawns the real `saw-bench --config` (found next to the test binary; built with `cargo build -p sawbones-mvp-host --bin saw-bench` if missing, or set `SAW_BENCH_BIN`) and speaks MCP over stdio. One test per fault; each states in its doc comment what the host must do. `tests/faults_daemon.rs` runs the same tests again through `saw-bench daemon` and `saw-bench front` (the path the brain runs): the rig recognises that test binary by its name, or `SAW_BENCH_VIA_DAEMON=1`, and puts its bench under the target directory because the daemon refuses directories others can write. Bounds: an MCP reply later than 10 s is a hang, a state not reached in 45 s is a failure. Tests take real time (the meter reader waits up to 2 s for a reply).

`tests/write_checker.rs` is **the write checker** of design section 16 (#454): the real `saw-bench` against the fake bench, judged by the meter's effect log. While the server has no act tool it holds four things: every tool sets all four hints and a title, and a tool that is not read-only fails the checker until its cases are added to `ACT_TOOL_CASES`; a read session with each call made 30 times leaves no command effect and only fixed queries on the meter; every tool refuses the section 16 trap arguments (`dry_run`, `force`, `all`, `confirm`, `index`, `filter`) with an error result and changes nothing; a dial turn and a power-on are logged and never undone by the server. `tests/write_checker_daemon.rs` runs it again through the daemon. It runs in the workspace `cargo test` of `ci.yml` on every pull request.

Limits worth knowing: **the real service unit's `DevicePolicy` allows only `ttyUSB`, `ttyACM` and `ttyAMA` devices, and a pseudo-terminal is `/dev/pts/N`, so these fakes cannot be opened by `saw-bench` running under the real unit.** They exercise the real binary and the real open path outside it (a plain process); nothing here proves the unit's sandbox.

Also: the fake cannot count bytes the host wrote to the radar (a pseudo-terminal echoes our own frames before the host sets raw mode), so listen-only is shown by the host's open file description being read-only (`/proc/PID/fdinfo`). `sysfs eio` is an open error (`ENXIO`) on a socket file, not a sysfs driver's error. Linux only.
