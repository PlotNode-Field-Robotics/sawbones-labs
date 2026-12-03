# Bench MVP conventions

Written 3 December 2026, after two clean-room reviews of the first ten reader crates ([#323](https://github.com/rafe-walker/sawbones-labs/issues/323) and the consistency review). Ten crates were written in parallel against one contract, and they came out agreeing on the contract and disagreeing on the details: names, units, constructor shapes, what a failed poll means. One host process now drives all of them and compares their readings with each other, so the details are fixed here. Every bench MVP reader follows these rules. They are provisional, like the bench MVP itself.

The code for rules 1 to 3 is in `sawbones_instrument::vocab`.

## 1. Instrument ids and source ids

- An instrument id is at most 32 bytes and has no `/`. Every constructor calls `vocab::check_instrument_id`.
- A `source_id` is `<instrument id>/<channel>`, built with `vocab::source_id`. The channel is at most 31 bytes, so a source id never passes 64 bytes.
- A reader that cannot build a source id returns `InstrumentError::InvalidId`. It never drops an observation silently.
- Readers do not invent ids from device serial numbers. The host gives each reader its id, and where there are several of one kind (temperature probes on one bus) the default is the kind and a sorted index: `ds18b20-0`, `ds18b20-1`.

## 2. Quantity is the physical kind; the channel says which point

| Reading | `source_id` | `quantity` | Unit |
| --- | --- | --- | --- |
| Meter main display on DC volts | `xdm1241/primary` | `volt_dc` | `V` |
| Power meter bus voltage | `km003c/vbus` | `volt_dc` | `V` |
| Power meter bus current | `km003c/ibus` | `curr_dc` | `A` |
| Soldering iron tip | `pinecil/tip` | `temp` | `°C` |
| Soldering iron supply | `pinecil/input` | `volt_dc` | `V` |
| Brain processor | `brain/soc` | `temp` | `°C` |
| Probe on the 1-Wire bus | `ds18b20-0/probe` | `temp` | `°C` |

Quantity names come from `vocab::quantity`. A name like `tip_temp` or `input_volt` is a channel, not a quantity. `corroborate` refuses a pair whose quantities differ, so two instruments on one node must use the same quantity name to be compared at all.

## 3. One spelling per unit

Units come from `vocab::unit`: `V`, `A`, `W`, `Ω`, `F`, `Hz`, `s`, `ms`, `°C`, `%`, `m`, `m/s^2`, `rpm`, `bit/s`, `Mbit/s`, `dBm`. These follow the examples `sawbones_reading::Unit` already documents, and the Solar Assistant reader's spellings. A flag, a count or a device-defined level has no unit.

## 4. Where a unit came from

| `UnitBasis` | When |
| --- | --- |
| `DeclaredBySource` | The device or tool sent the unit, or sent the function that fixes it (a meter answering `FUNC?`). |
| `InferredFromName` | We applied the unit: from a kernel interface's documented unit, a datasheet, or an operator setting. |
| `Unknown` | No unit. |

The same case gets the same basis in every reader. A unit fixed by the kernel's documented interface is inferred, not declared: the device did not send it.

## 5. Constructors

```rust
Reader::new(id: Ident, endpoint: impl Into<String>, <link or directory or source>, clock: Arc<dyn Clock>)
    -> Result<Self, InstrumentError>
```

One shape, so the host holds one clock and builds every reader the same way. `Arc<dyn Clock>` and `Box<dyn Clock>` are both `Clock`. Extra settings go through `with_...` methods or a settings struct.

## 6. What a poll returns

Every call records exactly one outcome in the reader's `HealthCounters`:

| Outcome | Call | When | What it does to health |
| --- | --- | --- | --- |
| ok | `record_ok` | Every channel was read. | Counts `ok`, marks the instrument present, sets `last_ok_at`, ends a run of errors. State `Ok`. |
| partial | `record_partial` | At least one channel was read and another failed. | Counts `partial` and the first failure in its own counter, marks present, sets `last_ok_at`, ends a run of errors. State `Degraded`; partial polls never reach `Faulted` on their own. |
| quiet | `record_quiet` | Nothing was learned about the instrument: a listen-only device that has not spoken, `identify` on a device that cannot say who it is. | Counts `quiet` and nothing else. The state does not change, so a device that has only been quiet stays `Absent`. |
| error | `record_error` | Nothing was readable, or a result would mislead. | Counts the error in its own counter and extends the run of errors: `Degraded`, then `Faulted` after three in a row. `Absent` errors read `Absent`. |

- A poll returns every channel it could read.
- The whole poll fails only when nothing is readable, or when serving a partial result would mislead (a meter whose function changed mid-poll).
- A reader that can identify its instrument does so on its first poll if the host has not, and again after any link error before it serves readings.
- An identity change latches: health reads `Faulted` through every later outcome, and every later poll returns `IdentityChanged` until a fresh reader is built.
- A reader that has never completed a call reads `Absent`, not `Degraded`.
- A silent link is a `Timeout` on the poll where the silence passes the reader's stated bound, and quiet before that.
- `identify` records an outcome like any other call. A device that cannot say who it is returns an identity with `claimed: None` and records quiet, and its docs say that a swap cannot be detected.

## 7. Provenance carries nothing private

- `broker` is an operator's label or a resolved device name (`/dev/ttyUSB0`, `/dev/sawbones/meter`, a sysfs directory). Never a by-id path, a Bluetooth address, a serial number or a network name.
- `topic` is the fixed request or attribute name. Never a free-form argument list.
- `raw_payload` is the device's own reply, bounded. Never a tool's whole output: a Wi-Fi scan or a network test names other people's networks and hosts, so those stay in the typed result and out of stored readings.

## 8. Anything that acts takes a typed consent

A method that only reads takes no extra argument. A method that transmits, drops a link, or puts a stimulus into the thing under test takes a typed value that says so (`ConfigEffect` for a meter, a consent type for a network test), so it cannot be called by accident and the host can class it.

## 9. Timestamps

Each reader documents its default stated uncertainty and lets the host override it.

## 10. Every "to verify" becomes an arrival check

A reader's list of unconfirmed facts about the real device is copied into the bring-up tick-list in [bench-mvp-bringup.md](bench-mvp-bringup.md), and into `deploy/brain/arrival-checks.sh` where a script can check it.
