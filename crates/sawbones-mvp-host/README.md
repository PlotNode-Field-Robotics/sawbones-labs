# sawbones-mvp-host (PROVISIONAL)

The bench MVP host, `saw-bench`. One process owns the bench's read-only instruments, polls them, cross-checks them, stamps trust tiers and serves the results over MCP (T.R.I.A.G.E.) on `sawbones-mcp`'s server loop. It switches nothing on the thing under test, and the only bytes it sends on a serial port are the meter's fixed SCPI questions.

**On the brain it runs as a daemon and a front end** (#366, the first piece of phase A of the T.R.I.A.G.E. design):

| Command | What it is | Who runs it |
| --- | --- | --- |
| `saw-bench daemon --config FILE --state-dir DIR` | The bench host. It alone opens the instruments and the state directory, opens each port once at start (no tool call opens one), and serves MCP on the Unix socket named in the configuration. It takes each caller from the socket's peer user id and keeps one taint latch per principal. | The service user, under `deploy/brain/saw-bench.service` |
| `saw-bench front [--socket PATH]` | A relay between stdio and the daemon's socket, in fixed 16 KiB pieces. It reads no configuration, opens no device or state file, parses nothing and is trusted for nothing. It exits 3 with a fixed line on stderr if the daemon closes the connection, 4 if it cannot reach the socket. | The MCP client, once per connection (`ssh brain saw-bench front`) |
| `saw-bench --sim`, `saw-bench --config FILE [--state-dir DIR] [--headless]` | The **single-process development mode**: one process per connection that opens everything itself, as whoever started it, with no principal and one latch. Kept for the simulated bench and the fake-bench tests. **Not for the brain.** | A developer |

The daemon is Linux only (the caller's user id is read with `SO_PEERCRED`). Its design, bounds and what it refuses are in the module documentation of `daemon.rs`; the files on the brain and their owners are in `deploy/brain/README.md`.

### The daemon's configuration

Two more sections in the same file (the single-process modes ignore them):

```toml
[daemon]
socket = "/run/sawbones/saw-bench.sock"   # default
socket_group = "sawbones-mcp"             # a group name (read from /etc/group once, at start) or a number
socket_mode = "0660"                      # "0660" (default) or "0600"
max_connections = 16                      # all principals together, 1 to 64
max_connections_per_principal = 4         # 1 to max_connections

[[principal]]
name = "mac-1"        # letters, digits, '_', '-', '.'; at most 32 bytes
uid = 1000            # the Unix user id of the login that connects (id -u LOGIN)
```

`config_allowed_signers` is no longer a key here: a file that sets it is refused with a message naming `--config-allowed-signers` (see Signing the configuration). A file with no `[[principal]]` is refused. A user id that maps to nothing is sent one fixed line (`refused: the user running this connection is not a principal of this bench`) and disconnected before any of its input is read. Nothing a client or front end sends (a field, a header, the first message, an environment variable) names or changes the principal. `orient` names it in a host-written line.

**The latch, per principal.** Outside text returned on any connection of a principal trips that principal's latch for all its connections, present and future, and no other principal's. Every latch starts tripped, as it always has. The daemon keeps a small record of which principals have read outside text in `<state-dir>/latch-state` (mode 0600, written once per principal and kind of outside text), so a daemon restart cannot quietly become a clear: a principal that had read outside text, or whose record cannot be read, starts as "tripped by outside content read before the daemon's last restart (carried over)". Nothing in the bench MVP clears a latch.

A record that cannot be read taints every principal, and the record written in its place keeps a `carried` entry for each of them, so the taint survives any number of restarts; only the owner clears it, by deleting `latch-state` after looking at why it was bad. A daemon that cannot write the record does not send outside text it could not record: the call gets a fixed host-written error (`refused: this reply would carry outside text, and the host could not record that you read it ...`) and `orient` says the record cannot be written. The record is keyed by principal *name*: renaming a principal in the configuration (same user id) gives the new name a fresh latch.

**What a principal is.** The principal is the user id that called `connect()` on the socket, not necessarily the user that is speaking now: a process that connects and then hands the open connection to another process (descriptor passing, `fork`, `exec`) lends its identity to it, and the daemon cannot tell. That is a stated limit, and it is the principal's own act. The daemon never receives or sends descriptors. Root, the daemon's own user id and `nobody` (65534, what `PrivateUsers=` would turn every peer into) are refused as principals; `saw-bench daemon --allow-own-uid` lets the daemon's own user be one; it is compiled only into debug builds (`debug_assertions`: tests and development), so the installed release `saw-bench` rejects it as an unknown argument, and `ci/check_systemd_unit.sh` also refuses any unit that could pass it (the switch in any spelling, any `Environment=`, a `$`, `%` or backslash in `ExecStart=`, or an `ExecStart=` that is not `/usr/local/bin/saw-bench` itself).

**The state directory** (`/var/lib/sawbones`: the outbox, serial captures, the latch record) holds outside text. The unit's `Group=` is the socket's group (`sawbones-mcp`, so no `chown` is needed), which means systemd gives the state directory to that group too. The daemon therefore refuses to start, and stops, when the directory or anything in it has any group or other permission bit, is not its own, is a link or carries an ACL: the directory is checked before every call and tick, the whole tree every 30 s. The install job runs `find /var/lib/sawbones -perm /077` and requires no output. One daemon at a time holds `<state-dir>/daemon.lock` (an exclusive `flock`); a second is refused, and so is the single-process development mode (`--state-dir`), which also makes only private files. A socket path inside the state directory is refused.

**Front end exit codes.** 0: the client closed its input and the last reply came through. 3: the daemon closed the connection (a restart, a refusal, a cut connection); fixed stderr line. 4: the socket could not be reached. 5: this connection was replaced by a newer one of the same user (the daemon's last line was its fixed replacement notice); its own stderr line, so a client can tell it from a restart.

**Bounds.** A line is at most 64 KiB (refused whole when longer); a half-received line that waits 30 s closes the connection; a write blocked for 10 s cuts off a reader that does not read; each connection is one thread with a 512 KiB stack and an 8 KiB read buffer; one message per 10 ms per connection; at most `max_connections` connections (default 16, 1 to 64, and never fewer than the number of principals) and `max_connections_per_principal` per principal (default 4); one slot is kept free for every principal that has none, so no principal can take the slots another needs; a connection is never closed for being quiet (a client that says nothing for hours keeps its session), but when a principal that holds a connection needs another place (it is at its own limit, or the bench has none left for it) its own longest-idle connection is closed with a host-written reason and the new one takes the place, and another principal's connection is never closed for it. The replaced connection is closed at once from the accept path (the fixed reason line, then both directions shut) and stays counted against `max_connections` until its thread has ended; when that leaves no spare place the new connection is told to retry (`-32003`) and the retry is served. A principal may replace at most 4 connections per second; beyond that new connections are refused with `-32005` and a fixed line. With only one place per principal (principals equal to `max_connections`, or `max_connections_per_principal = 1`), two concurrent agents of one principal end each other's sessions; a connection over a limit, or an unmapped user, costs the daemon one short write. Handles (`rd-N`) are per connection (at most 256, each a copy of one instrument's kept readings, so `history` in `[host]` is what bounds them).

**Ports.** The daemon opens every configured port at start and no tool call opens one, but the host's own tick still reopens an instrument whose driver dropped after a fault or a replug, and opens one that was absent at start when it appears. The design's "a replugged port stays closed until the owner acts" is not built (tracked separately).

**A bug in the bench thread ends the daemon.** A panic there is caught only to print one fixed line; the daemon then exits non-zero so that systemd restarts it with the latch record intact, rather than carrying on with a host and outbox that may be half-way through a change.

**Nothing here has run against real hardware yet** (it arrives 8 to 12 December 2026).

## Tools (read class only)

| Tool | Arguments | Returns | Trips the taint latch | `structuredContent` |
| --- | --- | --- | --- | --- |
| `orient` | optional `cursor` (from an earlier `orient`), optional `response_format` (`concise` default, or `detailed`) | Where things stand, in host lines (design 7.1): `bench:` (instrument counts, the withheld ones and why, identity changed, mode, time, clock source, read-only), `you may:`, `latch:` for every principal (the caller marked `(you)`), `budget:` (the caller's lowest remaining bucketed-value budget for `render`, per source, of 512 an hour; not part of the version), `config:` (first 8 hex of the SHA-256 of the canonical configuration text, then `signed (key SHA256:...)` or `unsigned (<reason>)`), `ports:` (each serial port's mark, role, power declaration and mark date; none sendable), `changed since <cursor>:` (or the last 24 hours with no cursor), `unfinished:`, `your last receipts:`, `blind spots:`, `sources:` (listed up to 16, by instrument above that), then the facts the old status line carried (pairs, readings, over-limit count, stimulus policy, outbox, handles, version) and `cursor:`. A cursor is `c-<8 hex>-<n>`; one from another run or older than the 512-entry change log gets the full 24-hour summary and says so; a malformed one is refused. The change log is kept in memory only, so after a restart every older cursor is from another run and gets the full summary. Never returns outside text | No, and never | yes |
| `inventory` | `kind` (`instruments`, `pairs` or `usb`; default `instruments`), `limit`, `cursor` (both optional) | Host-written fields only, one row per item, each with `latch: none` or `text` (what `describe` on it would cost): instruments (id, kind, state and why, poll period, health counters, opens, re-identifications), pairs (from the configuration, unsigned), usb (port, vendor and product numbers, speed, parent). Never a device's own string. The version, and a host-minted cursor when more rows follow | No | yes |
| `describe` | `item_id` (`instrument/<id>` or `usb/<port>`, from `inventory`) | The item's own words, fenced: an instrument's model, serial and firmware, a USB device's manufacturer, product and serial strings. An unknown id is an error with no outside text | Yes, whenever it returns any text (`readOnlyHint: false`, so a client asks first) | **no: text only** |
| `read` | `instrument` | The latest reading of each channel (decimal string, unit, tier, corroboration, age, time source, receive time), the version, and an `rd-N` handle with its content hash. A withheld instrument's last values, marked STALE with the reason and age | Yes | yes |
| `crosscheck` | none | Each configured pair: last verdict (AGREE, DISAGREE, not comparable, waiting), the two values, tolerance, counts, and the version | Yes, when values are shown | yes |
| `energy` | none | Charge and energy through each power meter, **computed by the host** from its VBUS and IBUS readings, and the version | Yes | yes |
| `joints` | none | Joints detected on each Pinecil from its telemetry: start, duration, lowest tip, recovery, peak power, and the version | Yes | yes |
| `session_query` | `handle`, `from`, `to`, all optional; or `idempotency_key` alone (8 to 128 of `A-Za-z0-9._:-`) | The handles, or per channel count, last, minimum, maximum and how many were measured over a window, with the handle's content hash and a version. With a key: what that key did for the caller in the journal: its intent (`jr-N`), whether it settled, the outcome word, code and settlement, and whether the key was released; a key the caller never bound says nothing was attempted through this journal since its recorded head (9.6); `journal_unavailable` where there is no journal | Yes, for a handle | yes |
| `plan` | `ops` (1 to 64 of `op`, `target`, optional `args`, `if_version`), optional `guarantee` floor (`all_or_nothing`, `compensated`, `ordered_stop`) | The answer across the whole list before anything moves (design 9.2), and **it changes nothing**: a header (`plan pl-N`, steps, lane, guarantee, valid 600 s), one line per step (class, would apply or no-op, undo, proof, staged), `relies on:` (versions, and for a hold step the hold fact: `hold:none`, `hold:self` or `hold:hd-N`), `after:` (what will be different afterwards; also `structuredContent.saw.after`, closed words), `needs now:` (from the steps' verdicts) and the exact `next_call`. If any step would be refused there is no plan id: the first line says nothing was changed and no plan id was made, the first 8 refused steps are listed with their typed code and what would fix them (the rest are counted; an op outside the vocabulary is named by position and code only), and `structuredContent.saw.steps` carries every step's `index`, `verdict` and `code`; a floor the bench cannot meet, and any floor of `compensated` (not built), is refused and names the strongest it can. Host-written; nothing a caller sent is echoed but validated op and target ids | No, and never | yes |
| `render` | `from_handles` (1 to 4 `rd-N`), `from`, `to` or `window` (`{"last_s": N}`: the N seconds up to the newest reading of the handles, 64 time buckets, x axis in time), `kind` (`band`, the default, `bars` or `histogram`) | One PNG chart, at most 4 series: `band` per bucket the minimum, mean and maximum; `bars` per bucket a bar from zero (or the nearer axis end) to the mean; `histogram` the count of readings in each of up to 64 equal-width value bins. A text legend with the axes and each series' count, minimum, maximum, mean and slope (and a histogram's count per bin), and a `budget:` line with what is left per charted source. **Budget (design 7.3, #418):** each bucket or bin of each series is one bucketed value, and a principal may have `BUCKET_BUDGET_PER_SOURCE_PER_HOUR` = 512 per source in a sliding hour on the host's clock, shared by all of that principal's connections. A chart that would go past it is refused whole (`bucket_budget_spent`, naming the RFC 3339 UTC time enough is back, and the ways on: `session_query` is never budgeted, `look` comes in phase D) and charges nothing. The budget is in memory: **a daemon restart refills it** (only the owner restarts the daemon). A refusal is coded in its text only | Yes, when a chart is drawn (#411) | **no: image and text** |
| `wait_for` | `any` (1 to 4 numeric conditions: `source`, `cmp`, `value` or `low` and `high`, `for_ms`), `timeout_s` (1 to 110, default 30), `response_format` | `met: <i>` or `timed_out`, the time waited, and per condition the source, comparison, last value, age and held time. Fresh readings only; a timeout is a normal result. The bench thread is never held: sim moves the simulated clock, live sleeps, the daemon drives the wait from the connection. Progress notifications when the request has a progress token. Job, approval, person and cursor conditions are refused with a code | Yes (values and outcome) | yes |

### The v1 result shape

(T.R.I.A.G.E. design, section 6; piece 2 of phase A.) Every result is built by one function in this order: host lines (the first is the answer), the latch line, the omissions line, then fenced outside text. Nine tools also return `structuredContent.saw`, the typed form of the host lines, and declare an `outputSchema` for it (pinned in `tests/golden/tools_list.json`). `describe`, the one tool that carries outside text, returns text only and declares no `outputSchema`: an agent whose client passes only `structuredContent` to the model could otherwise never read an identity string, and the latch would trip for nothing. `structuredContent` is **sterile by construction**: it is built only from `sawbones_mcp::sterile::Sterile` values, which have no constructor from free text (a decimal string in the design's grammar, a word fixed by the host's code, an id or unit that passes a shape check, a hash, a count, an RFC 3339 time). The envelope drops it from any result that carries fenced outside text. Each half is complete without the other, and `tests/shape.rs` checks that they agree.

`saw` always has: `shape` (`saw-result/1`), `tool`, `latch` (`state`, `by` as a closed word, `turn`), `outside_text` (`fenced_in_text`, always false here; `reported_to_latch`, true when the call put a device's value in the result and so tripped the latch), `omissions` (`host_summary_cut`, `untrusted_items_left_out`), and, on an error, `error.code`. Every tool with a structured half adds its own fields and `version`.

**Numbers** are decimal strings matching `^-?(0|[1-9][0-9]*)(\.[0-9]+)?$`: no exponent, no leading `+`, never a JSON float. The host writes every number (`shape::format_decimal`): an exponent is expanded, a leading `+` dropped, `.5` becomes `0.5`, and the value is rounded half away from zero to at most 12 significant digits, so a device cannot choose how many digits reach the agent. The places an instrument sent are kept (`53.20` stays `53.20`). The instrument's enrolled resolution is not in the configuration yet, so only the cap applies. A number that cannot be written plainly is `null` in the structured half and `(not representable)` in the text.

**Rounding is visible.** The 12-digit cap stays. A value the cap changed carries a boolean beside it in the structured half, always present, `false` when nothing was lost: `rounded` beside `v` (readings, crosscheck observations, joints' `lowest_tip` and `peak_power`), `last_rounded`, `min_rounded` and `max_rounded` beside each of those in session_query channels (one flag per number, not an OR), `limit_v_rounded` beside orient's `over_limit.limit_v`, and `absolute_rounded` beside a crosscheck tolerance's `absolute`. The text number gets a ` (rounded to 12 significant digits)` note. Integer counters are not exempt. The one exception is energy and charge: the host computes them as fixed-point totals truncated to six places by design (never rounded by the cap), so they carry no flag.

**Units.** In the structured half `u` is `null` when the reader gave no unit, a table item when it is in the closed table, and the closed word `unknown` when the reader has a unit the table lacks. The text half agrees: the table unit, `(no unit)`, or `(unit outside the table)`; a reader's own unit text is never printed.

**Provenance by type.** `sawbones_mcp::Sterile` has no constructor from free text. A string reaches the structured half only as a table item (`Sterile::member` against a closed `Vocabulary`), a handle the host minted, or a join of those. Instrument and source ids come from the enrolled configuration, units from the closed unit table (two items, `Ω` and `°C`, are not ASCII, so `u` is an enum of table items rather than an ASCII pattern), quantities from the quantity table, channels from the channel table. A value outside its table is `null` in the structured half (the schemas allow it; a unit outside the table is `unknown`, see above). The channel table is hand-maintained; tests walk every channel the simulator produces and every wired reader's own table where the crate exports it (powerz, Pinecil, serial-tap, sysfs, net), and list by hand the names private to the ld2410, xdm1241, brain, accelerometer and tap-host code.

**Version epoch.** `Bench::sim` seeds the version epoch per process (clock plus process id), so two simulator starts give different tokens. Tests and goldens use `Bench::sim_seeded` with a fixed epoch.

**Each reading** (`read`) carries `source`, `q` (quantity), `v`, `u` (unit, null when not known), `tier` (`measured`, `operator_attested`, `documented`, `agent_inferred`, `unverified`), `received_at`, `age_ms`, `time_source` (what the host clock is disciplined by, from the configuration), `stale`, and `corroboration`: `status` (`agreed` when the tier is measured; `disagreed` when any configured pair touching the source disagrees; otherwise the first touching pair's `not_comparable`, `waiting` or `not_checked`; `no_pair` when no configured pair names the source), the names of the pairs, and `pair_config`: `signed` when the owner's signature on the configuration verified (the same state `orient` reports as `config: ... signed`), otherwise `unsigned` (every pair is then the operator's unsigned word) (#502).

**Versions.** `saw.version` is `{token, of}`, and the text half has a `version:` line. A token is `v:` (a complete read) or `pv:` (a projected or cut one: a `session_query` window, a listing cut at 32 handles) and 16 hexadecimal characters: a SHA-256 of the subject, a boot epoch, a generation, the content and which of the two it is. A live subject (an instrument, `bench`, `crosscheck`, `energy`, `joints`, `inventory`, `usb`) has a generation that rises whenever its content differs from the last seen, so a token never comes back after A, B, A; what changes only with time (ages, the clock, health counters) is not content. A stored set (`rd-N`) and the session's listing cannot change once made and use generation 1. **Where the generations live** is `shape::VersionLedger`: `MemoryLedger` keeps them in memory (they start again at a restart, so the boot epoch is hashed into every token and a token from before a restart never equals one made after it), and a later piece (#380) replaces it with a persistent one through `Bench::set_version_ledger`, without any tool changing. The reading store in `src/store` does not do this yet. Nothing here checks a version yet: there is no tool that takes one.

**Evidence stamps** (phase A): a stored set of readings (`rd-N`) carries the SHA-256 of its readings in the canonical form (`Reading::canonical_json`), scheme `saw/evidence/rd/1`: `saw.evidence` is `{handle, content_hash, scheme}` in `read` and in a handle's `session_query`, and the text half has an `evidence:` line. It says which records are meant; it does not make them trusted. The reading's `saw-obs/1` outbox key is not included: the outbox keys only the readings its change filter lets through, and a stored set is not mapped to them until the persistent store exists.

**`explain {ref_id, response_format?}`** (design 7.4; `src/explain.rs`) gives the chain behind a handle (`rd-N`: the instrument, each channel's source, quantity and unit, the clock the readings were stamped with, the content hash, the count per tier, the configured pairs that touch it with tolerance, skew, maximum age and last verdict, and the configuration entry the tier rests on), a source id or an instrument id (the same without the stored part), or a refusal code this host emits (which rule refused and what would have to be true to pass; the table is `explain::REFUSALS`, and `tests/explain.rs` fails if a code in `src/` is missing from it). Handle kinds of phase B or later (`jr-`, `pl-`, `ap-`, `job-`, `sx-`, `nt-`, `hd-`, `im-`, `doc-`) are refused with `not_in_this_phase`, anything else with `unknown_ref`. Every line is host-written. Latch, under today's rule (design 8): configuration and refusal rules are free; a pair's last verdict, the counts and a stored set's tiers, quantities and units depend on what a device reported and report to the latch like `read` and `crosscheck`.

**Errors** of the eight tools carry a typed `error.code` (`invalid_arguments`, `unknown_instrument`, `store_full`, `bad_handle`, `no_such_handle`, `empty_window`, `not_in_this_phase`, `unknown_ref`, and, from `plan` and the journal lookup, the codes of `docs/closed-vocabularies.md` list 7: `not_in_vocabulary`, `version_required`, `version_conflict`, `replan_after_clear`, `outcome_unknown`, `irreversible_not_last`, `guarantee_unavailable`, `held`, `no_such_instrument`, `no_such_hold`, `conflicting_steps`, `too_many_plans`, `journal_unavailable`) beside the host-written reason. Refusals made by the daemon itself (the latch record cannot be written, the bench thread is slow or gone) are text only; the record refusal drops both halves, since the structured half holds the same device values as the text.

The tool list, the `initialize` result and one result of each tool on the simulated bench (text and structured halves) are pinned in `tests/golden/`. Bless changes with `SAWBONES_BLESS=1 cargo test -p sawbones-mvp-host --test golden --test shape` and review the diff.

**Tiers.** A lone instrument's value is `unverified`. A reading that belongs to a configured pair is held until its pairs are checked (or the pair's skew passes), then released: `measured` only if at least one of its pairs agreed (same quantity and unit, within tolerance, skew and maximum age, through `corroborate_fresh`) and no disagreement touches it or any reading it agreed with. A disagreement is shown as a result.

**Identity and health.** Each instrument's identity is pinned at its first identify. The host follows each reader's own health: it withholds an instrument only when its health is `Faulted` or `Absent` or a poll returned `IdentityChanged` (one link error or a partial poll does not). A withheld instrument's reader is replaced, and the fresh one must identify as the pinned instrument before it serves again; its last values stay visible, marked stale. A swapped or reflashed meter stays withheld; check it and restart `saw-bench` to accept a new one.

**Outbox.** With `--state-dir` (and always in `--sim`, in a temporary directory) every reading goes through the change filter (send on change, plus the configured heartbeat) into the `saw-obs/1` export outbox under `<state-dir>/outbox`, with the node id kept in the state directory. A failed write is counted and shown in `orient`; it never stops readings being served.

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
mark_set = "2026-12-08"           # required on every serial port (see Port marks)
line = "9600-8N1"                 # default 9600-8N1; to verify from captures
max_seconds = 600                 # 1 to 86400, default 600
max_bytes = 1048576               # 1 to 67108864, default 1 MiB
```

It needs `--state-dir`: files go to `<state-dir>/captures/<id>-<n>.jsonl` (directory mode 0700, files created new with mode 0600; a state directory inside a git work tree is refused). `inventory` shows a host-written capture state for each tap, and `orient` counts them: *capturing*; *nothing heard yet* (port open, no byte yet: an unplugged pair, a silent device and a wrong port look the same); *STOPPED* at its byte, time or read cap, or after a fault; or *REFUSED*. A tap that is not plainly capturing has health `Degraded`, not `Ok`. A tap that has stopped gives one final answer (`capturing` 0, no `quiet_reads`) and then none, so its readings keep their old times and the `read` ages grow. A fault or a hang-up drops the reader and starts a new file when it reopens; at most 64 per tap per run. Channels (quantity `count`, no unit, except `capturing`, a flag): `bytes`, `chunks`, `frames_crc_ok`, `quiet_reads`, `unframed_runs`, `file_bytes`, `last_byte_unix_s` (absent until a byte is heard), `capturing`.

**Checks before the port is opened, and refusals.** The file cap, the git-work-tree check and the capture-directory checks run before the port is opened, so a refused tap never opens it. A `captures/` entry that is a symlink or not a directory, is not owned by the user `saw-bench` runs as (checked where `/proc/self` can be read, that is Linux), or is writable by group or others is refused; a state directory that cannot be resolved or looked at counts as inside a git work tree. A refused tap is withheld as *REFUSED* and **is not retried until `saw-bench` restarts** (change the configuration or the directory, then restart).

**One port, one instrument.** The file is refused if two serial instruments (`xdm1241`, `ld2410`, `serial_tap`) name the same device: the same path text, the same resolved path (a `/dev/serial/by-id` name and `/dev/ttyUSB0`), or the same character-device number. So the inverter and battery lines cannot get a second, read-write reader by a configuration mistake. The host has no configuration for serial sending (`sawbones-serial-send` is a library, not wired), so there is no send configuration to check here. The check is made when the file is loaded; it is not repeated when a port is reopened after a replug. **An alias is caught by device number only if the device is plugged in when the configuration loads.** If the device is absent at that moment, the path cannot be resolved and the host cannot read its device number, so only identical path text is caught: a `/dev/serial/by-id` name for a port that another instrument names by `/dev/ttyUSB0` would pass the check. Name each port the same way in every entry, and load the file with the devices plugged in.

**What opening a tap's port does to the control lines.** Opening a serial port makes the kernel raise DTR and RTS, before any code of ours runs (`sawbones-serial` documents this); the open then sets exclusive use, the line settings (no flow control, `HUPCL` off) and flushes the input. No byte is sent, and the host changes no modem line after the open. On RS232 with only RX and ground wired that is harmless. **On two-wire RS485, where A and B are both the receive and the transmit pair, an adapter whose driver-enable follows RTS turns its driver on when RTS rises and drives the bus.** This host does not solve that: it belongs to the serial crate and is tracked separately. Do not tap the battery's RS485 pair with an adapter whose transmit enable follows RTS (or one that cannot be told apart from that) until it is solved; a receive-only transceiver, or an adapter checked on the bench with the meter on the A/B pair, is the way to know. To verify on arrival.

**What the tap's counters mean.** `unframed_runs` counts stretches of bytes that matched no CRC-valid frame; a frame with a bad checksum is one, and so is line noise: the tap cannot tell them apart. A line that has only ever been quiet is *serving* with `bytes` 0, not absent. `read` on a tap trips the taint latch like any `read`; the numbers are still device-derived.

**A radar that sends only junk.** A radar whose port is open but which sends nothing valid (a baud mismatch, line noise, a wedged adapter) is shown as *Noise* and is not reopened, because reopening changes nothing. Unplug it or restart the host to clear a wedged adapter.

### Network checks

`netcheck` reads link state under `/sys/class/net` and runs `ethtool -S <interface>` (the only command the host's runner will start; any other command line is refused before it reaches a process, and only `ethtool` has a path). Only the `Instrument` side of the library is handed to the host, so `cable_test`, `iperf` and an active `wifi_survey` cannot be called, and the file has no key that could ask. Driver-chosen counter names are outside text, so none becomes a channel: the host serves the two link readings and the standard kernel counters from a compiled list (`readers::NET_CHANNELS`: packets, bytes, errors, drops, CRC, frame, FIFO and similar), under compiled names, and drops every other counter the driver prints. The number dropped so far is the channel `counters_dropped`; it adds up over polls (each poll adds the counters dropped in that poll, and the total only goes back to zero when the reader is reopened or `saw-bench` restarts), so it grows by the same amount every poll on a driver that prints extra counters. Read it as how many were left out in total, not how many differ now. Readings still go through `read`'s latch-tripping lines like any device value.

```toml
[[instrument]]
id = "lan"
kind = "netcheck"
interface = "eth0"                # a kernel interface name
net_root = "/sys/class/net"       # optional
```

## Running it in sim mode from Claude Code on a Mac

This is the single-process development mode (see the command table): one process per connection, no daemon, no principal, one latch. On the brain, use `saw-bench front` against the daemon instead.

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

Simulated time moves one poll period per tool call. The read tools change nothing, so they can be allowed without a prompt. `describe` is left out on purpose: it reports to the taint latch, so the client asks first:

```json
{
  "permissions": {
    "allow": [
      "mcp__saw-bench__orient",
      "mcp__saw-bench__inventory",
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
claude mcp add --transport stdio saw-bench -- ssh brain saw-bench front
```

`saw-bench front` is the relay to the daemon's socket (see the table at the top). The login that runs it needs no instrument group, only the socket's group (`sawbones-mcp`), and must be a `[[principal]]` in the configuration. SSH is still the authentication to the brain; the principal (who the daemon thinks is asking) is the login's Unix user.

`deploy/brain/saw-bench.service` runs `saw-bench daemon`: the poll loop, the export outbox in `/var/lib/sawbones` and MCP on `/run/sawbones/saw-bench.sock`.

## Configuration

TOML, strict: an unknown key, a key that does not fit the instrument's kind, a duplicate id or an out-of-range value is an error. No secrets: endpoints are device paths.

```toml
bench_id = "bench-1"      # optional: this bench's name in the signed text; the daemon's --bench-id must equal it
config_serial = 1         # optional, default 0: raise it with every signed change; the daemon refuses a lower one than it accepted before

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
mark_set = "2026-12-08"         # required on every serial port (see Port marks)
line = "115200-8N1"       # optional
temp_unit = "celsius"     # optional: set only if the meter shows °C, so its thermocouple can be cross-checked
open_resets_device = "untested"   # optional, serial kinds only: untested (default), yes or no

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
mark_set = "2026-12-08"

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

[[node]]                  # a point a person can be asked to probe (`operator.request`, design 9.8)
name = "rail_5v"
source = "meter/volts_dc" # the one source that reads it; not a listen-only tap
noise_floor = "0.010"     # exact decimal above zero, in the source's unit; a band must stay clear of it
placement = "by_hand"     # "fixed" (default) or "by_hand": a hand-held probe, whose readings carry the asked label
```

**Nodes and `operator.request`** (design 9.8, #450). A `[[node]]` is your signed statement of what a person can be asked to probe and which one source reads it; the agent writes none of it, and the lines are in the canonical text you sign (a file with no nodes signs exactly as before). `operator.request` goes through `plan` and `invoke_safe` (`{op: "operator.request", target: <node>, args: {instruction: "probe_on" | "probe_off", expect: {source, cmp: "between", low, high}, timeout_s: 1 to 600}}`). The reply carries the instruction text the host built from the vocabulary and the node name. The job (`job-N`) completes when a fresh reading of the node's source moves into the band after the request; a reading already in the band completes as `already_plausible`. The band must stay clear of zero and the node's noise floor, and no request is made while the meter is, or may be, on a function that applies a stimulus. Jobs live in memory and a restart forgets them. Not built yet: the hand-held label on `read` and `wait_for` lines, an `rd-N` for the completing reading, and the line about the meter's lead after a current function.

**`open_resets_device`** (design section 7.3). Opening a serial port can reset the device behind it: some USB serial adapters raise DTR and RTS on open, and on a board wired to them that reboots the board. The owner tests each adapter at bring-up (open the port with the device attached and watch whether it resets) and writes the answer on that instrument: `"no"`, `"yes"` or `"untested"`. The default is `untested`. It is accepted on `xdm1241`, `ld2410` and `serial_tap` and refused on every other kind; any other value refuses the file. `inventory` shows it on each port's row, and `orient` counts the ports still `untested`. It is the operator's unsigned word, like the rest of the file. Only `"no"` can make a port sendable (`OpenResets::sendable_by_reset_test`); a port marked `untested` or `yes` is not. No send path exists yet, so nothing reads that answer today.

**Port marks, roles and power flags** (design sections 3 and 9.7.1). Each serial-port instrument (`xdm1241`, `ld2410`, `serial_tap`) takes these keys, refused on every other kind:

```toml
mark = "ask"                  # "ask" (default) or "never"
role = "inverter"             # "inverter" or "battery"; required with mark = "never" on a non-tap
power = "undeclared"          # "undeclared" (default), "none" or "behind"; true and false are refused
power_declared = "2026-12-08" # a real calendar date; required with "none" and "behind", refused with "undeclared"
mark_set = "2026-12-08"       # required on every serial port: the day you set the mark
```

`undeclared` means you have not said, and it counts as powered (design 9.7: an undeclared port is treated as having power behind it); `none` is your statement that no power is applied behind the wire. A `mark_set` or `power_declared` date later than the bench clock's date is refused when the daemon (or `--config`) starts, before any port is opened (#498).

A `serial_tap` is always `never` (leave `mark` out; `ask` on a tap is refused) and a role is optional there. A role is refused with `ask`. `mark = "free"` is refused with its own message: `free` comes only by a promotion with its card (phase C, design 9.7.1), never from the file. There is no send path in this phase, so a mark changes what `orient` says and what a later phase will require, not what the bench does today.

**Signing the configuration** (design section 3: configuration is yours only if you signed it; decision 13: one key per kind of approval). The signature covers a canonical text of the parsed configuration, so comments, spacing and the order of keys, instruments and pairs do not matter, and every field that changes behaviour does. Its SHA-256 is the digest `orient` shows.

```text
saw-bench config canonical /etc/sawbones/saw-bench.toml > saw-bench.toml.canonical
saw-bench config diff /etc/sawbones/saw-bench.toml --state-dir /var/lib/sawbones     # what changed since the last signed one
ssh-keygen -Y sign -n sawbones-config -f <your config key> saw-bench.toml.canonical   # writes saw-bench.toml.canonical.sig
mv saw-bench.toml.canonical.sig /etc/sawbones/saw-bench.toml.sig                      # the signature sits next to the file as <config path>.sig
```

The signature file is a detached, armoured OpenSSH signature over exactly the bytes `config canonical` prints, in the namespace `sawbones-config`. Review the difference (`config diff`) before you sign: it shows lines removed (`- `) and added (`+ `) against the canonical text the daemon last accepted as signed, kept as `config.signed` in the state directory (all lines are new the first time).

**The trust anchor is not in the file it vouches for (#496).** The `[daemon]` table is not signed, so the allowed-signers file is named by the daemon's start arguments, `saw-bench daemon ... --config-allowed-signers PATH` (default `/etc/sawbones/config_allowed_signers`), and a file that still sets `config_allowed_signers` is refused. The file and every directory above it must be owned by root or the daemon's own user and not writable by group or others; otherwise the configuration is `unsigned (allowed_signers_not_owner_only)`. The principals (name and user id, in user-id order) are in the signed text as `daemon principal <name> <uid>` lines; `saw-bench config canonical` adds them when the file has a `[[principal]]` and leaves them out otherwise (the single-process modes have none).

**One bench, and never an older file (#497).** The canonical text begins `sawbones-config canonical v2`, then `bench_id <id>` (`none` if the file sets none) and `config_serial <n>` (0 if unset). A signature that verifies counts only if the signed `bench_id` equals the daemon's `--bench-id` (else `unsigned (other_bench)`, or `no_bench_id` when either side has none) and the signed `config_serial` is not lower than the highest the daemon accepted before (else `unsigned (serial_rolled_back)`). The highest accepted serial is kept in `config.serial` in the state directory (mode 0600, written atomically) and moves only when a signature is accepted; a record that cannot be read or written is `serial_state_bad`. Raise `config_serial` every time you sign a changed file. Expiry is not here: it belongs with the approval helper (#330).

Every line of that file must be exactly `owner namespaces="sawbones-config" <key type> <base64 key> [comment]`: the principal `owner`, this one namespace and nothing else. **A key must be listed for this namespace only.** A line for another principal, with no `namespaces`, or listing more than `sawbones-config` (for example a key also used to approve sends or a root window) makes the whole file refused (`allowed_signers_bad`). At start the daemon runs `ssh-keygen -Y verify -n sawbones-config -I owner` (fixed arguments, no shell, a 5-second limit) with the canonical text on standard input. If it verifies, `orient` shows `config: digest <8 hex>, signed (key SHA256:...)` and the accepted text is written to `config.signed`. In every other case the daemon still starts, read-only, and `orient` shows `unsigned (<reason>)` with one of: `no_allowed_signers`, `allowed_signers_not_owner_only`, `allowed_signers_bad`, `no_signature`, `signature_unreadable`, `bad_signature` (wrong namespace, a key not listed, or the file changed after signing), `verifier_failed` (could not run or timed out), `verify_output_unexpected`, `no_bench_id`, `other_bench`, `serial_rolled_back`, `serial_state_bad`, `serial_text_changed` (the same serial as the one already accepted, over a different text: raise the serial; #510). The single-process modes (`--sim`, `--config`) are always unsigned (`no_allowed_signers`). No port is sendable either way: there is no send path in this phase.

Kinds: `xdm1241`, `km003c`, `sht45`, `ds18b20`, `dht22`, `accel`, `ld2410`, `brain`, `pinecil`, `serial_tap`, `netcheck`. Pairs name source ids (`ds18b20-0/probe`, `km003c/vbus`), never quantities. `discover` works for `km003c` and `sht45` and needs exactly one match.

## The intent journal (phase B, #446)

`src/journal` is the daemon's append-only, hash-chained record of every change (design 9.6). An intent (key, principal, plan digest, steps, guarantee, latch state) is written and synced before the first effect: an effect needs an `IntentToken`, which only `Journal::record_intent` makes, and the outcome consumes it. Each send and proof is appended, then the outcome. Refusals before any effect are journaled with the principal and latch state.

- **Format:** one line per entry, `<sha256 hex> <json>`, the hash over a tag, the previous hash and the JSON bytes. Entries are `jr-1`, `jr-2`, ... and never reused. Every string is checked against a closed character set when written and when read.
- **At open:** every line is verified. A last line with no newline is a torn write and is cut; any other damage refuses the journal for writing. The head is mirrored to `<state>/journal-head`; a journal whose head went backwards, forked, or whose mirror is stale is refused, and so is one of two or more entries whose mirror is missing (a missing mirror at 0 or 1 entries is the crash window after the first write, and is rewritten).
- **One writer (#499):** `open` takes an exclusive, non-blocking lock on the journal file and holds it until the journal is dropped. A second `open` of the same state directory while the first is alive fails with `JournalError::Locked` and does not touch the file.
- **A started marker before every effect (#499):** `Effect::WriteStarted` (still `write_started` on disk) is the started marker for every kind of effect, not only serial writes. `record_effect` refuses any other effect of step `k` (`NoStartMarker`, nothing written) until step `k` has the marker, so "not sent" cannot be claimed for an intent whose send was never marked. A refusal before the marker still releases the key.
- **Settlement must agree with the effects (#499):** `settle` and `record_outcome` refuse (`JournalError::Inconsistent`, nothing written, journal not poisoned) an outcome and settlement that disagree with the intent's effects: `not_sent` needs `not_applied` and no marker, drain or proof; `not_applied` needs no standing drain or proof (an `undone` step cancels its own) and no failed put-back; `applied` needs a proof on every step (or settlement `settled_by_driver` or `read_at_restart` standing in) and no contradicted, put-back or failed step; `settled_by_driver` needs a drain on every step; `owner_assumed_not_sent` allows only `not_applied` or `unknown` and no standing proof (a started marker is fine); `owner_assumed_sent` allows only `unknown` or `partial`, never `not_applied` or `applied`. The table is on `journal::check_settlement`.
- **After a failed write** the journal refuses every later write until it is reopened, so no effect can follow a write it did not see land.
- **After a crash** an intent with no outcome is listed by `Journal::unsettled`, never reported as failed. For a send, `Journal::driver_settlement` reads the driver's own write and drain records, per step against the intent's step count: not sent, settled by the driver (every step drained), partial (some drained, the rest never started), or needs the owner.
- **Residuals** (named in 9.6): a person at the front panel, another program on the port, a restored storage card with its mirror, storage that lost an acknowledged sync. Deleting the journal and its mirror together is caught only once the trust root keeps the counter.
- **Idempotency keys (#447, design 9.5):** the journal keeps an index of every key it has bound, per principal, rebuilt at open from the journal itself and kept current by every append. `Journal::key_status(principal, key, fingerprint)` answers `Free`, `Replay` (same request, settled: return the first receipt, no new effect), `InFlight` (same request, not settled) or `Reused` (a different request: `idempotency_key_reused`). The fingerprint is the intent's plan digest. `record_intent` binds only a free key. An intent settled `not_applied` with no effect journaled releases its key, so the retry after a refusal may reuse it; any effect keeps the key bound for good, rolled back or not. A journal that binds a held key twice is damage.
- **What a receipt reads (#500, design 9.4, 13, 22):** `Journal::entry_hash(seq)` is the chain hash of an entry (the receipt's `journal.sha256`), kept from `open` and extended by every append; it equals what the chain check computes and the hex at the start of the line. `LatchState::Tripped { origin }` names the taint with a closed snake_case word (`device`, `plugin`, `file`, `page`, `image`, `speech`, `note`, mirroring the supervisor's `Origin`, and `host_start` and `carried` for the two host-latch states that have no origin; `From<latch::Tripped> for LatchState` maps the host latch), in both `Intent` and `Refusal`. `Effect::Proof` carries, besides `verdict`, the `source` instrument (`Option<Target>`, `None` for `settled_by_driver` and `not_shown`), `age_ms`, and the value `from` and `to` as `DecimalText` (an optional sign, digits, optionally a point and digits, at most 32 characters; checked in the constructor and again when read). `Journal::last_settled_for(target)` is the sequence of the latest settled intent (any outcome) that had a step on the target, from an index rebuilt at open and updated only after an outcome line has landed.
- **On-disk format is new-format only (#500):** the latch and proof changes alter the entry lines. There are no deployed journals yet, so there is no reader for the old lines; a journal written before #500 is refused as damaged at open.
- **Wired for reading (#448):** the daemon opens the journal in its state directory at start (after the state tree checks) and installs it on the bench. If it cannot be opened the daemon still starts: the error is kept, one line goes to the log, reads continue, `plan` is refused `journal_unavailable` (it cannot see unsettled intents) and the journal refuses writes. `session_query {idempotency_key}` reads the key index for the caller's principal (stdio and simulated modes have no journal, so it answers `journal_unavailable`; their principal is `local`). `plan` reads the journal for two things: a target with an unsettled intent is refused (`outcome_unknown`), and a plan's suggested key carries the target's last settled sequence. `invoke_safe` (#449) is its first writer.

## `plan` (phase B, #448)

`src/plan` holds the planner and `src/plan_tool.rs` the bench's side of it. `plan` runs the real validation across the whole list (kinds, targets, arguments, versions, latch, outcome-unknown targets, limits, the guarantee) with the effect stage removed. A list in which any step would be refused gets no plan id. A plan is a short id (`pl-N`), single use, bound to the principal and to the latch state it was made in (state, what tripped it and the turn; the design's arm-cycle epoch does not exist yet), valid 600 s on the daemon's monotonic clock and void at a restart; ids of a run start above every id an earlier run could have made (boot count times 1,000,000, or a random start when the boot counter is not kept; stdio and simulated modes use a random start too, so ids never restart at `pl-1`). The version a plan relies on for a handle (`timemark.add`) is the token `session_query` gives the whole handle (`v:` and 16 hex), so a version read there is the one `plan` checks. `plan` reads the safe lane's hold store, so a `hold.release` of a hold that is not the caller's is refused `no_such_hold`, a `hold.acquire` of another principal's instrument is `held`, and the hold state is checked again at commit. The commit named in `next_call` is `invoke_safe` (next section).

## `invoke_safe`: committing a safe change (phase B, #449)

(T.R.I.A.G.E. design, sections 9.2 to 9.7.) The one act tool of the bench MVP so far. It is not read class: it is listed after the read tools with `readOnlyHint: false`, and `TOOLS` stays read class only (`tools::ACT_TOOLS` holds it).

- **Arguments.** `idempotency_key` (required, 8 to 128 of `A-Z a-z 0-9 . _ : -`) and exactly one of `plan_id` (a plan from `plan`, single use, 600 s) or `ops` (exactly one operation: `op`, `target`, `args`, `if_version`). Two or more operations are `wrong_tool` and point to `plan`.
- **The key is checked first**, before the plan id. The same key and request again returns the first receipt with `mws.replayed: true` and no new effect, also after a restart and also when the plan id died with it. The same key with another request (another plan digest, or on the direct path another operation or `if_version`) is `idempotency_key_reused`. An intent with no outcome is `unknown`/`in_progress`, retry with the same key.
- **Same validation as `plan`.** A plan is taken (single use) and rebuilt from its steps through the planner; it must come out with the same digest, so every relied-on version still holds (`version_conflict` if not). The direct path runs its operation through the planner too. `if_version` is required where the kind rejects stale writes (`version_required`). A plan above the safe lane is `wrong_tool` and names the right tool.
- **Journal first.** The intent is written and synced before the first effect. If it cannot be, nothing happens (`journal_unavailable`; the daemon opens the journal at start, and without one every call is refused). Each step is journaled the way the journal's rules require (#499, #500): a step that cannot run is refused first with nothing journaled for it; otherwise its `write_started` marker is synced before the effect (if that write fails the effect does not start), then the effect, then a `proof` (`verified_self_reported`, source `bench`, age 0: the bench's own stores report their new state, and no other instrument shows a hold or a note), so every step of an `applied` outcome has a proof; then the outcome. A step that fails is put back under `all_or_nothing` (`undone`); a note is staged after the other steps. The daemon's journal and the planner are the ones `plan` uses.
- **Effects.** `hold.acquire` and `hold.release` (a daemon-owned store, `hd-N` ids, never reused, principal-bound, released by the holder only) and `note.add` (the bench log, `nt-N` ids; flagged `written_under_taint` when the latch was tripped). `timemark.add` is declared by the plan library but has no effect yet: it is refused before any effect with `not_in_this_phase`.
- **Receipt.** Built by `receipt.rs`: the first line, then the receipt (`mws` and `saw`) as one JSON line. The journal entry is the intent's `jr-N` with its chain hash from `Journal::entry_hash`. A refusal before any effect is an error result, changes nothing and leaves the key free.
- **Not yet.** Holds and notes live in memory and are forgotten at a restart. The receipt has no `structuredContent` or output schema yet. Free serial sends, `meter.configure` and `compensated` are out of scope.

## Not here yet

- An MCP tool for meter changes (#272), a paired-token transport (#211: a principal is a Unix user for now).
- Serial sending, and the acting network checks (cable test, `iperf3`, Wi-Fi scans): libraries only, with typed consent, out of the tool list and out of the file. Solar Assistant's MQTT reader is left unwired too (see above).
