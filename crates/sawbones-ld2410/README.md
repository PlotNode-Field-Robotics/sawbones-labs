# sawbones-ld2410

A listen-only reader for the Hi-Link HLK-LD2410C 24 GHz presence radar.

**Status: provisional, and not yet run against a real module.** It is written from the vendor protocol document and ESPHome's `ld2410` component. The tests use hand-built synthetic frames.

## It cannot transmit

The module streams report frames on its own. Every configuration command is a transmit to the module, and this crate has none. It is built on `ListenLink`, which has no write method. Engineering mode is off after power-on; switch it on outside this crate if you want per-gate energies.

## Line settings

Default 256000 baud, 8 data bits, no parity, 1 stop bit, 3.3 V logic (vendor document; to verify). Opening the port is another crate's job.

## Use

```rust,ignore
let reader = Ld2410::new(Ident::new("ld2410-0")?, "/dev/sawbones/ld2410-0", link, clock)?
    .with_config(PollConfig::default());
```

`id` must pass `vocab::check_instrument_id`; `endpoint` becomes every observation's `broker`; `clock` is an `Arc<dyn Clock>`. `link` is a `ListenLink`. `parse_frame` and `Decoder` are available on their own; `parse_frame` is the fuzz entry point.

## Channels

| Source id | Quantity | Unit | Unit basis |
| --- | --- | --- | --- |
| `<id>/presence`, `moving`, `stationary` | `flag` | none | `Unknown` |
| `<id>/moving_distance`, `stationary_distance`, `detection_distance` | `distance` | `m` | `InferredFromName` |
| `<id>/moving_energy`, `stationary_energy` | `level` | none | `Unknown` |

Distances are exact decimal metres from the integer centimetres in the frame.

## Health

One health event per poll. Quiet link: empty success, then `Timeout` after `silent_polls_before_timeout` quiet polls. Link error "not found" or `ENODEV`: `Absent`. `identify` returns `claimed: None` and records a success; a swapped module cannot be detected.

## To verify on the real device

- Line settings (256000 baud, 8N1) and the 3.3 V level.
- Reporting rate (about 10 frames a second).
- Energies never exceed 100; a basic frame is always 13 data bytes.
- The centimetre unit of the distances (the module sends none).
- Meaning of the retained bytes in engineering frames (not decoded).
- Target-state values above 3 (treated as malformed).
- What a disconnected USB adapter returns on read (mapped to `Absent` only for `NotFound` or `ENODEV`).
