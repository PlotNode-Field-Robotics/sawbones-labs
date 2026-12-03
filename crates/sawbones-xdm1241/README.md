# sawbones-xdm1241

A read-only reader for the OWON XDM1241 bench multimeter (and its mains sibling, the XDM1041). The meter talks SCPI-style text over a CH340 USB serial chip at 115200 8N1. The reader asks it fixed queries and turns the answers into observations with exact decimal values.

**Status: provisional, and not yet run against a real meter.** It was written from OWON's programming manual and community notes. The tests use a scripted link and a simulated meter (`SimMeter`). Nothing here has been checked against the real device.

## It sends only fixed commands

Some undocumented commands on this meter family start a factory calibration. So the reader sends only the fixed command words in this crate. There is no way to send free text, and nothing outside the reader can reach its link mutably (issue #323). A source-scan test and compile-fail doc-tests pin this.

Changing the function to resistance, continuity, diode, capacitance or a current function puts a test current or a shunt into the thing under test. `effect_of` classes those changes `AppliesStimulus`; the host decides.

## How the host builds it

```rust
let meter = Xdm1241::new(id, "/dev/sawbones/meter", link, clock)?   // clock: Arc<dyn Clock>
    .with_settings(Settings { temp_unit: Some(TempUnit::Celsius), ..Settings::default() });
```

The host opens the port and passes a `Link` already set to 115200 8N1. The endpoint text is copied into provenance as given: use an operator label or a resolved device name, never a by-id path or serial number.

The first poll identifies the meter if the host has not. `*IDN?` is asked again every `identity_check_every` polls (default 4) and after any failed call, before readings are served. A changed identity latches: health reads `Faulted` and every later call returns `IdentityChanged`.

## Channels

| Source id | Quantity | Unit | Unit basis |
| --- | --- | --- | --- |
| `<id>/primary`, `<id>/secondary` on DC volts or diode test | `volt_dc` | `V` | `DeclaredBySource` |
| same, AC volts | `volt_ac` | `V` | `DeclaredBySource` |
| same, DC or AC current | `curr_dc`, `curr_ac` | `A` | `DeclaredBySource` |
| same, resistance or continuity | `res` | `Ω` | `DeclaredBySource` |
| same, capacitance | `cap` | `F` | `DeclaredBySource` |
| same, frequency or period | `freq`, `period` | `Hz`, `s` | `DeclaredBySource` |
| same, temperature | `temp` | `°C` if the operator sets `temp_unit`, else none | `InferredFromName`, else `Unknown` |

`DeclaredBySource` is right only because the meter answers `FUNC?` and the function fixes the unit. The meter cannot be asked which temperature unit it shows, so that unit is an operator setting. The function itself (continuity, diode) is kept typed in `PollReport`, because it decides the stimulus class.

An overload is never a value: no observation is made and `last_poll()` reports it. If the dial or the sub display changes during a poll, the affected readings are not served and `last_poll()` says `FunctionChanged`.

## To verify on the real meter

- The flat query set (`*IDN?`, `FUNC?`, `FUNC2?`, `MEAS1?`, `MEAS2?`, `RANGE1?`, `AUTO1?`, `RATE?`) answers, and hierarchical queries stay silent.
- Readings come in base units (volts, not millivolts, on the 50 mV range).
- The figure the meter sends on overload or open circuit (assumed at or above `1E+9`), and whether it ever sends a word such as `OL`.
- `FUNC?` answers a bare `VOLT` on DC volts; function replies may come quoted.
- The `CONF:...` set command spellings, especially `CONF:TEMP:RTD` for the thermocouple.
- The range tables and that `RANGE <n>` takes the 1-based range number.
- `RATE S` is accepted for slow (the manual says `L`).
- Range replies carry the ohm and micro signs as GB2312 bytes.
- Old firmware answers every set command with `OK` three times.
- The `*IDN?` format is `OWON,<model>,<serial>,<firmware>,3`.
- A slow-rate reading arrives within the 1 s timestamp bound, and a reply within 2 s.
