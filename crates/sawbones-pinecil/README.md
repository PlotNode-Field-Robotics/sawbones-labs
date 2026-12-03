# sawbones-pinecil

A read-only reader for a Pinecil V2 soldering iron's live telemetry over Bluetooth Low Energy, plus a pure solder-joint detector (`JointWatch`).

**Status: provisional, and not yet run against a real iron.** It was written from the IronOS source and documentation. Anything about the real device is "to verify" below.

It cannot write: `GattSource` has a read method and nothing else.

## How the host builds it

```rust
let gatt = BusctlGatt::new(ProcessRunner::debian(), adapter, address);
let mut iron = Pinecil::new(Ident::new("pinecil")?, "pinecil-bench", gatt, clock)?;
```

- `id` is the instrument id (at most 32 bytes, no `/`).
- `endpoint` is the operator's label for the iron. It goes into provenance `broker` and `Identity::endpoint`. A Bluetooth address, in any spelling, is refused with `InvalidId`. The address goes only to `BusctlGatt`.
- `clock` is the host's one `Arc<dyn Clock>`.
- The first `poll` identifies the iron, and so does the first poll after a link error. A different iron latches `IdentityChanged`.
- One poll is one health event. Default timestamp uncertainty is 1 s (host receive time); override with `with_receive_uncertainty_ns`.

## Channels

One bulk read gives eight observations. The iron sends no unit; scaling comes from the IronOS source, so every unit is `InferredFromName`. Channels with no unit are `Unknown`.

| Source id | Quantity | Unit | Unit basis |
| --- | --- | --- | --- |
| `<id>/tip` | `temp` | `°C` | inferred |
| `<id>/setpoint` | `temp` | `°C` | inferred |
| `<id>/handle` | `temp` | `°C` | inferred |
| `<id>/input` | `volt_dc` | `V` | inferred |
| `<id>/heater` | `power` | `W` | inferred (the firmware's estimate) |
| `<id>/tip_resistance` | `res` | `Ω` | inferred |
| `<id>/power_level` | `level` | none | unknown |
| `<id>/mode` | `level` | none | unknown |

## To verify on the real iron

- BlueZ returns the full 56-byte bulk value in one `ReadValue`.
- Reads work without pairing, and in the iron's read-only Bluetooth mode.
- The word layout and scaling of the bulk payload (see the `bulk` module notes).
- The device serial and factory id are stable across power cycles, so identity does not latch by mistake.
- How long a `busctl` read takes, and the right poll rate.
- Whether the service user needs the `bluetooth` group.
