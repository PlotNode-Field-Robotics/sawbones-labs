# sawbones-serial-tap (PROVISIONAL)

A listen-only tap on someone else's serial line, and the analysis of what it heard. Not yet run against real hardware.

## What it reads

A `ListenLink` (receive only, no write method) into a bounded capture file (JSON Lines), with live counters. Offline, it finds Modbus RTU and JBD frames, scores line settings and summarises traffic. It decodes no values and sends nothing.

## How the host builds it

```rust
Tap::new(id, endpoint, link, writer, clock /* Arc<dyn Clock> */, TapConfig::new())
    -> Result<Tap<_, _>, InstrumentError>
```

- `id`: instrument id, at most 32 bytes, no `/` (else `InvalidId`).
- `endpoint`: the host's label for the port, such as `/dev/ttyUSB0@9600-8N1`. It becomes provenance `broker`.
- The default timestamp uncertainty is the capture header's `clock_uncertainty_ns`; the host sets it there.
- Real captures are written outside any git work tree. See the crate docs.

## Channels

Basis is `Unknown`: counts have no unit. All are quantity `count`.

| Source id | Quantity | Unit | Unit basis | Meaning |
| --- | --- | --- | --- | --- |
| `<id>/bytes` | `count` | none | `Unknown` | Bytes captured |
| `<id>/chunks` | `count` | none | `Unknown` | Chunks captured |
| `<id>/frames_crc_ok` | `count` | none | `Unknown` | CRC-valid frames so far |
| `<id>/quiet_reads` | `count` | none | `Unknown` | Reads in a row that heard nothing |

## Health

A silent line is an empty success, never a timeout: a tap that hears nothing is not faulty. Watch `quiet_reads`. A `NotFound` link error reads `Absent`; other link errors are `Io`. `identify` returns `claimed: None` (a swap of the device on the line cannot be detected) and records a health event.

## To verify on the real device

- The tap hears the inverter's RS232 side only (one direction) and the battery's RS485 (both).
- Real read sizes and timing from the USB adapters (batching makes chunk times coarse).
- Which baud and framing score best on each line.
- The JBD frame layout against the owner's pack.
- What error a pulled USB adapter gives (only `NotFound` maps to `Absent` today).
