# sawbones-netcheck (PROVISIONAL)

Network, cable and Wi-Fi checks for the bench MVP. Typed command lines and pure
parsers for `ethtool`, `iperf3` and `iw`, plus sysfs link state. Nothing here
has been run against real hardware.

## How the host builds it

```rust
let check = NetCheck::new(id, "bench-eth", Interface::new("eth0")?, runner, clock)?
    .with_management_interface(Interface::new("eth0")?) // the brain's own link
    .with_uncertainty_ns(2_000_000_000);                // optional
```

`id` is at most 32 bytes with no `/` (else `InvalidId`). `endpoint` is the
operator's label and is the provenance `broker`. `clock` is the host's
`Arc<dyn Clock>`. `poll` is passive: link state and `ethtool -S` counters.

## Acting operations take a `Disruption`

| Method | Effect | Consent |
| --- | --- | --- |
| `cable_test` | link goes down | `Disruption::link_down(iface)`; for the management interface `link_down_on_management_link(iface)` |
| `iperf` | traffic at a host | `Disruption::traffic(target, max_mbit, seconds)`; TCP needs a `tcp_limit` |
| `wifi_survey` (`Passive`, `Active`) | radio scan | `Disruption::radio_transmit(iface)` |

Consent is checked against the actual command (interface, target, seconds,
rate). A refusal is `Unsupported` with fixed text and does not count against
health. `wifi_survey` with `CachedDump`, `link_state`, `stats` and
`wifi_capabilities` take none.

## Channels

Quantities marked "pending" are the dimensionless `level` until the lead adds
the proposed constants to `vocab::quantity`.

| Source id | Quantity | Unit | Unit basis |
| --- | --- | --- | --- |
| `<id>/link_speed` | pending (`LINK_SPEED`) | `Mbit/s` | inferred (kernel ABI) |
| `<id>/carrier` | `flag` | none | unknown |
| `<id>/<counter name>` | `count` | none | unknown |
| `<id>/cable_pair_a` ... `d`, `unexpected` | `distance` | `m` | inferred |
| `<id>/throughput` | pending (`THROUGHPUT`) | `bit/s` | declared |
| `<id>/jitter` | pending (`JITTER`) | `ms` | declared |
| `<id>/loss` | pending (`LOSS`) | `%` | declared |
| `<id>/retransmits` | `count` | none | unknown |
| `<id>/wifi_<mhz>_signal` | pending (`SIGNAL_STRENGTH`) | `dBm` | declared |
| `<id>/wifi_<mhz>_count` | `count` | none | unknown |

Provenance: command-based observations have the endpoint label as `broker`, a
fixed operation name as `topic` (`ethtool_stats`, `ethtool_cable_test`,
`iperf3_tcp`, `iperf3_udp`, `iw_scan`) and no payload. Network names, hardware
addresses and test hosts stay in the typed outcomes only. A counter whose name
is over 31 bytes or holds `/` has no observation and is counted in
`Checked::skipped` and `NetCheck::skipped_total`.

Default stated uncertainty: link and counters 1 s, cable test 5 s, iperf3 test
time plus 5 s, Wi-Fi survey 10 s.

## To verify on the real device

- `speed`, `duplex` and `carrier` read errors while the link is down, and `-1`
  speed, on the CM4 and Pi 5 ports.
- The driver's `ethtool -S` counter names (error counters are matched by words).
- `ethtool --cable-test` is supported by the bench PHY; its JSON shape, code
  names and stderr text for unsupported or not permitted.
- iperf3 holds a TCP rate to `-b` closely enough for the consent bound.
- iperf3 JSON field names on the installed version.
- `iw scan passive` sends nothing on every channel (it is treated as a radio
  action until confirmed); `iw` text format on the installed version.
- Tool paths in `ProcessRunner::with_debian_paths`.
- An adapter swap behind an interface name is not detectable (`claimed: None`).
