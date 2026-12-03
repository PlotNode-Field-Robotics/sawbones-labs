# sawbones-brain

A read-only view of the S.A.W. bench computer's own health (Raspberry Pi CM4 on a Waveshare CM4-IO-BASE-B): SoC temperature, fan controller, under-voltage and throttle flags, RTC, kernel and board, and a USB inventory with a sourced VID:PID table.

**Status: provisional, never run on the real board.** Every fact comes from a cited kernel or Raspberry Pi source, and what the real board does beyond that is marked "to verify" in the crate docs. Run `cargo doc -p sawbones-brain --open` for the source table.

It cannot write: it reads files under an injectable `/sys` root and `/proc` root, runs no command and opens no socket. A test scans the source for anything that could.

## How the host builds it

```rust
let brain = BrainHealth::new(
    Ident::new("brain")?,          // instrument id: at most 32 bytes, no `/`
    "bench-brain",                 // endpoint: the operator's label
    BrainRoots::system(),          // /sys and /proc
    clock,                         // Arc<dyn Clock>
)?;
```

## Channels

The unit basis is `InferredFromName` for every unit here (the unit is fixed by the kernel's documented interface, not sent by the device) and `Unknown` where there is no unit.

| Source id | Quantity | Unit | Read from |
| --- | --- | --- | --- |
| `<id>/soc` | `temp` | `°C` | `class/thermal/thermal_zone0/temp` (millidegrees) |
| `<id>/fan` | `speed_rotational` | `rpm` | hwmon `fan1_input` |
| `<id>/fan_pwm` | `level` | none | hwmon `pwm1` (raw 0 to 255) |
| `<id>/fan_fault` | `flag` | none | hwmon `fan1_fault` |
| `<id>/fan_present` | `flag` | none | whether a fan hwmon node was found |
| `<id>/rtc_present` | `flag` | none | whether `class/rtc/rtc0` exists |
| `<id>/undervoltage_occurred` | `flag` | none | hwmon `rpi_volt` `in0_lcrit_alarm` (bit 16), or the whole word below |
| `<id>/undervoltage_now`, `freq_capped_now`, `throttled_now`, `soft_temp_limit_now`, `freq_capped_occurred`, `throttled_occurred`, `soft_temp_limit_occurred` | `flag` | none | only if a `get_throttled` file exists (older kernels; unverified on 6.12) |

A poll fails only when the temperature cannot be read. Its one health event is success, or the first optional piece that was present but unreadable (see `last_problems`). Kernel release and board model are the identity: a different value after the first read latches `IdentityChanged`.

## Paths the service must be able to read

| Path | Used for | If hidden |
| --- | --- | --- |
| `/sys/class/thermal/thermal_zone0/temp` | temperature (required) | the poll fails |
| `/sys/class/hwmon/*/name`, `fan1_input`, `pwm1`, `fan1_fault`, `in0_lcrit_alarm` | fan, under-voltage | no fan or throttle readings |
| `/sys/class/rtc/rtc0/name` | RTC | RTC reads as absent |
| `/sys/bus/usb/devices/*` | USB inventory (not part of a poll) | inventory is `Absent` |
| `/proc/sys/kernel/osrelease` | kernel release (identity) | identity field `None`, a `Note::Unavailable`, no failure |
| `/proc/device-tree/model` | board model (identity) | same |

`ProcSubset=pid` in a systemd unit hides the last two. The reader copes (identity `claimed: None`, so a board swap cannot be detected), but the service should be allowed to read them for the identity check to mean anything.

## USB inventory and privacy

Device strings (manufacturer, product, serial number) stay in the typed inventory as `WorldText` and never enter an observation. To name a serial port in another reader's provenance, use `SerialNode::endpoint_name()` or `UsbInventory::serial_endpoint_at()`, which give the resolved `/dev/ttyUSBn` or `/dev/ttyACMn`, never a by-id path. The number can change between boots; use a udev symlink where a fixed name matters.

## To verify on the real device

- `thermal_zone0` is the SoC on this image.
- The fan controller's hwmon `name` is `emc2305` and `fan1_input`, `pwm1` and `fan1_fault` exist.
- The `rpi_volt` hwmon node exists on the installed kernel, and its alarm timing (the firmware poll clears sticky bits).
- No `get_throttled` file exists on 6.12 (the crate reads one if it does).
- The RTC `name` text for the PCF85063.
- Where `ttyUSBn` and `ttyACMn` sit under `bus/usb/devices` interfaces.
- `proc/sys/kernel/osrelease` and `proc/device-tree/model` are readable under the installed service unit.
