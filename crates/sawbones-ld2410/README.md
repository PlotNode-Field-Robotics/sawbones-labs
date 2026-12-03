# sawbones-ld2410

A listen-only reader for the Hi-Link HLK-LD2410C 24 GHz presence radar.

**Status: provisional, and not yet run against a real module.** It is written from the vendor protocol document and ESPHome's `ld2410` component. The tests use hand-built synthetic frames.

## It cannot transmit

The module streams report frames on its own. Every configuration command is a transmit to the module, and this crate has none. It is built on `ListenLink`, which has no write method. Engineering mode is off after power-on; switch it on outside this crate if you want per-gate energies.

## Line settings

Default 256000 baud, 8 data bits, no parity, 1 stop bit, 3.3 V logic (vendor document; to verify). Opening the port is another crate's job.

## Use

`Ld2410::new(id, endpoint, link, clock)` gives an `Instrument` of kind `SerialSensor`. `poll` drains the link for a bounded number of reads and serves the newest good report as `<id>/presence`, `moving`, `stationary`, `moving_distance`, `stationary_distance` (metres), `moving_energy` and `stationary_energy`. `parse_frame` and `Decoder` are available on their own; `parse_frame` is the fuzz entry point.

See the crate docs for the frame layout, the identity rule and the list of things to verify on arrival.
