# sawbones-serial (PROVISIONAL)

Real serial ports for the bench MVP, on Linux. Readers never open a device
themselves: they take a `ListenLink` or `Link`, and this crate supplies the
real ones. It reads nothing by itself and makes no readings, so it has no
channels. Tested only against pseudo-terminals; not yet run against a real
adapter.

## What is here

| Item | What it is |
| --- | --- |
| `ListenPort` | Receive only: `ListenLink`, opened `O_RDONLY`. For the solar RS232 and RS485 taps. |
| `Port` | Read and write: `Link`, opened `O_RDWR`. For the meter's SCPI. |
| `SerialSettings` | Baud (any rate, such as 256000), 8 data bits, parity N/E/O, 1 or 2 stop bits. Short form `9600-8N1`. |
| `discover` | The `/dev/serial/by-id` links, names kept as `WorldText`. |

## How the host builds one

```rust
let settings = SerialSettings::parse("115200-8N1")?;
let port = Port::open("/dev/serial/by-id/usb-...", &settings)?
    .with_label(&Ident::new("/dev/sawbones/meter")?);
// port.endpoint() == "/dev/sawbones/meter@115200-8N1"
```

Without a label the endpoint names the resolved device (`/dev/ttyUSB0@115200-8N1`),
never the by-id name, which carries the adapter's USB serial number. The path as
passed is `opened_as()`, as outside text, for the host's own records.

## Guards, and their limits

- A port another visible process has open is refused as `Busy` before anything is
  changed (a `/proc/*/fd` scan, best effort: it cannot see processes we may not
  inspect). Then `flock` and `TIOCEXCL`: exclusive against later opens by processes
  without `CAP_SYS_ADMIN`. The mark is cleared on drop only if this open set it.
- The opened node must be the one `stat` checked, and a terminal, before any setting
  is touched. The open itself can have effects (DTR and RTS rise; a watchdog would
  arm): pass only ports you configured.
- `ListenPort` never hands out its descriptor. The kernel refuses `write(2)` on it but
  not terminal ioctls, so **the wiring is the real guard for the solar ports**:
  receive and ground only, through the isolated adapter.

## To verify on the real device

- Each adapter keeps 8N1 at the rates used (and parity or two stop bits if needed).
- The rate each adapter reports back for 256000 is within 2 %.
- Whether opening an ESP32's port (DTR and RTS raised) resets the board.
- Unplugging an adapter mid-read gives a hang-up error, not endless timeouts.
- Each by-id link resolves to a `/dev/ttyUSBn` or `/dev/ttyACMn` node.
- The bench service (not root) can read its own `/proc/<pid>/fd`, and a second
  program holding a port is refused as `Busy`.
