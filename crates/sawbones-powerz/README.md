# sawbones-powerz

PROVISIONAL. Read-only reader for the ChargerLAB POWER-Z KM003C USB-C power meter through the Linux `powerz` hwmon driver, plus a pure integer `EnergyIntegrator`. Not yet run against a real meter.

## What it reads

One hwmon directory (find them with `discover`). No write is possible.

## How the host builds it

```rust
let dirs = sawbones_powerz::discover(Path::new("/sys/class/hwmon"));
let meter = Km003c::new(Ident::new("km003c")?, "/sys/class/hwmon/hwmon4", dirs[0].clone(), clock)?;
```

`endpoint` is the operator's label and becomes provenance `broker`. Use the hwmon directory or a name. Never use a by-id path or anything with the USB serial in it.

## Channels

| Source id | Quantity | Unit | Unit basis |
| --- | --- | --- | --- |
| `<id>/vbus` | `volt_dc` | `V` | inferred |
| `<id>/ibus` (signed) | `curr_dc` | `A` | inferred |
| `<id>/cc1`, `cc2`, `d_plus`, `d_minus`, `internal_supply` | `volt_dc` | `V` | inferred |
| `<id>/temperature` | `temp` | `°C` | inferred |

The basis is inferred because the kernel's documented unit is applied here and the meter sends none.

## Behaviour

- A poll returns every readable channel with one health event (first failure if any). It fails whole only if nothing is readable or `name` is not `powerz`.
- The first poll identifies if the host has not, and so does the first poll after a link error.
- An identity change latches: every later call returns `IdentityChanged`.

## To verify on the real device

- The channel labels and attribute indexes match the driver source.
- `VDD` is the internal supply.
- The `device/..` link reaches the USB device and its `serial` file.
- The real timestamp bound (default 100 ms) and the accuracy against the XDM1241.
- Whether a swapped meter reads a different serial.
