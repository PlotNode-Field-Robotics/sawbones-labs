//! Check 3: `ethtool -S <interface>`, the driver's statistics counters.
//!
//! Output format, from `do_gstats` in the ethtool source
//! (<https://git.kernel.org/pub/scm/network/ethtool/ethtool.git/tree/ethtool.c>):
//! the line `NIC statistics:` followed by one `     <name>: <unsigned
//! decimal>` line per counter, names cut at 32 bytes. When the driver has no
//! statistics it prints `no stats available` on stderr. The legacy `-S` has no
//! JSON form in that source, so this parser reads the text. The counter names
//! are the driver's own and differ between drivers; which names the CM4
//! (`bcmgenet`) and Pi 5 (`macb`/RP1) drivers use is to verify, so error
//! counters are recognised by words in the name (see [`is_error_counter`]).
//!
//! Counter names are outside text. A name is kept only if every byte is
//! printable ASCII from a small set; the characters `[`, `]`, `:` and space
//! are written as `_` so the name is a valid [`sawbones_reading::Ident`] segment. Lines that fail
//! these rules are counted in [`Counters::skipped_lines`], never stored.

use std::collections::BTreeMap;

use sawbones_instrument::vocab::{self, quantity};
use sawbones_reading::WorldText;

use crate::args::Interface;
use crate::decimal;
use crate::error::{CheckError, HEAD_BYTES};
use crate::observe::{Built, Context};
use crate::runner::{CommandLine, CommandRunner, Exit, Program, RunLimits, RunOutput};

/// Most counters kept from one snapshot. Large multi-queue NICs have a few
/// hundred.
pub const MAX_COUNTERS: usize = 1024;

/// Longest counter name, in bytes (ethtool's `ETH_GSTRING_LEN`).
pub const MAX_NAME_BYTES: usize = 32;

/// The command line for the statistics.
pub fn stats_command(interface: &Interface) -> CommandLine {
    CommandLine::new(
        Program::Ethtool,
        vec!["-S".to_owned(), interface.as_str().to_owned()],
    )
}

/// One snapshot of the counters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Counters {
    values: BTreeMap<String, u64>,
    /// Lines after the header that were not a valid `name: value` pair.
    pub skipped_lines: usize,
}

/// What `ethtool -S` came to.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum StatsOutcome {
    /// A snapshot.
    Counters(Counters),
    /// The driver has no statistics (`no stats available`).
    NoStats,
}

impl Counters {
    /// The counter's value, by normalised name.
    pub fn get(&self, name: &str) -> Option<u64> {
        self.values.get(name).copied()
    }

    /// All counters, in name order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, u64)> {
        self.values.iter().map(|(k, v)| (k.as_str(), *v))
    }

    /// How many counters.
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Counters that moved between `earlier` and `self`.
    pub fn delta_since(&self, earlier: &Counters) -> CounterDeltas {
        let mut changes = BTreeMap::new();
        let mut appeared = Vec::new();
        for (name, after) in &self.values {
            match earlier.values.get(name) {
                Some(before) => {
                    changes.insert(name.clone(), delta(*before, *after));
                }
                None => appeared.push(name.clone()),
            }
        }
        let vanished = earlier
            .values
            .keys()
            .filter(|k| !self.values.contains_key(*k))
            .cloned()
            .collect();
        CounterDeltas {
            changes,
            appeared,
            vanished,
        }
    }
}

/// How one counter moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delta {
    /// It went up (or stayed) by this much.
    Increase(u64),
    /// It went down while both values fit in 32 bits, so it is taken to be a
    /// 32-bit counter that wrapped; this is the increase on that assumption.
    /// A reset to zero looks the same, so this is a guess, not a fact.
    Wrapped32(u64),
    /// It went down in a way a 32-bit wrap does not explain: the driver or
    /// the interface was reset, or a 64-bit counter wrapped (not plausible).
    /// No increase can be stated.
    Reset,
}

/// The change in one counter between two snapshots.
///
/// Rules: `after >= before` is `Increase(after - before)`. If `after <
/// before` and `before <= u32::MAX`, the counter is assumed to be 32-bit and
/// to have wrapped once: `Wrapped32(2^32 - before + after)`. Otherwise
/// `Reset`. A counter that reset and then climbed past its old value cannot be
/// told from a normal increase; run snapshots close together.
pub fn delta(before: u64, after: u64) -> Delta {
    if after >= before {
        Delta::Increase(after - before)
    } else if before <= u64::from(u32::MAX) {
        Delta::Wrapped32(u64::from(u32::MAX) - before + 1 + after)
    } else {
        Delta::Reset
    }
}

/// The result of comparing two snapshots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CounterDeltas {
    /// Every counter present in both, with how it moved.
    pub changes: BTreeMap<String, Delta>,
    /// Counters only in the later snapshot.
    pub appeared: Vec<String>,
    /// Counters only in the earlier snapshot.
    pub vanished: Vec<String>,
}

/// The error counters' movement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorDeltas {
    /// The sum of the increases of every error counter (saturating).
    pub total: u64,
    /// Each error counter that rose, with its increase, in name order.
    pub rose: Vec<(String, u64)>,
    /// Whether any error counter was a [`Delta::Reset`] or a
    /// [`Delta::Wrapped32`] guess: the total is then a lower bound or
    /// unreliable.
    pub unreliable: bool,
}

impl CounterDeltas {
    /// Sums the movement of the CRC, frame and other error counters.
    pub fn errors(&self) -> ErrorDeltas {
        let mut total = 0u64;
        let mut rose = Vec::new();
        let mut unreliable = false;
        for (name, d) in &self.changes {
            if !is_error_counter(name) {
                continue;
            }
            match d {
                Delta::Increase(n) => {
                    total = total.saturating_add(*n);
                    if *n > 0 {
                        rose.push((name.clone(), *n));
                    }
                }
                Delta::Wrapped32(n) => {
                    unreliable = true;
                    total = total.saturating_add(*n);
                    rose.push((name.clone(), *n));
                }
                Delta::Reset => unreliable = true,
            }
        }
        ErrorDeltas {
            total,
            rose,
            unreliable,
        }
    }
}

/// Whether a counter name looks like an error or drop counter: it contains
/// one of `err`, `crc`, `fcs`, `align`, `runt`, `jabber`, `frag`, `drop`,
/// `discard`, `collision`, `overflow`, `ovrflow`, `oversize`, `undersize`,
/// `symbol` or `miss`, ignoring case. A heuristic: the real names are
/// driver-specific and to verify.
pub fn is_error_counter(name: &str) -> bool {
    const WORDS: [&str; 16] = [
        "err",
        "crc",
        "fcs",
        "align",
        "runt",
        "jabber",
        "frag",
        "drop",
        "discard",
        "collision",
        "overflow",
        "ovrflow",
        "oversize",
        "undersize",
        "symbol",
        "miss",
    ];
    let lower = name.to_ascii_lowercase();
    WORDS.iter().any(|w| lower.contains(w))
}

fn normalise_name(raw: &str) -> Option<String> {
    let name = raw.trim();
    if name.is_empty() || name.len() > MAX_NAME_BYTES {
        return None;
    }
    let mut out = String::with_capacity(name.len());
    for b in name.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'/' => {
                out.push(char::from(b));
            }
            b'[' | b']' | b':' | b' ' => out.push('_'),
            _ => return None,
        }
    }
    Some(out)
}

fn parse_value(text: &str) -> Option<u64> {
    let t = text.trim();
    if t.is_empty() || t.len() > 20 || !t.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    t.parse().ok()
}

/// Turns a finished run into an outcome. Pure.
pub fn parse_stats(output: &RunOutput) -> Result<StatsOutcome, CheckError> {
    if output.exit != Exit::Code(0) {
        if String::from_utf8_lossy(&output.stderr).contains("no stats available") {
            return Ok(StatsOutcome::NoStats);
        }
        return Err(CheckError::ToolFailed {
            exit: output.exit,
            stderr: WorldText::from_bytes_lossy(&output.stderr, HEAD_BYTES),
        });
    }
    let bad = || CheckError::malformed(&output.stdout);
    let text = std::str::from_utf8(&output.stdout).map_err(|_| bad())?;
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("NIC statistics:") {
        return Err(bad());
    }
    let mut values = BTreeMap::new();
    let mut skipped = 0usize;
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let parsed = line
            .rsplit_once(':')
            .and_then(|(n, v)| Some((normalise_name(n)?, parse_value(v)?)));
        match parsed {
            Some((name, value)) => {
                if values.insert(name, value).is_some() {
                    return Err(bad());
                }
                if values.len() > MAX_COUNTERS {
                    return Err(bad());
                }
            }
            None => skipped += 1,
        }
    }
    Ok(StatsOutcome::Counters(Counters {
        values,
        skipped_lines: skipped,
    }))
}

/// Observations for the packet and byte totals and every error-like counter:
/// quantity `count`, no unit, on a channel named for the counter. Absolute
/// values; compare two snapshots with [`Counters::delta_since`].
///
/// A counter whose name cannot be a channel (over 31 bytes, or holding a
/// `/`) is not dropped silently: it stays in the typed [`Counters`] and is
/// counted in [`Built::skipped`].
pub(crate) fn counter_observations(counters: &Counters, ctx: &Context<'_>) -> Built {
    let mut built = Built::default();
    for (name, value) in counters.iter().filter(|(name, _)| {
        is_error_counter(name)
            || matches!(*name, "rx_packets" | "tx_packets" | "rx_bytes" | "tx_bytes")
    }) {
        if vocab::source_id(ctx.instrument, name).is_err() {
            built.skipped += 1;
            continue;
        }
        let made = decimal::from_u64(value).map(|v| {
            ctx.make(
                name,
                quantity::COUNT,
                v,
                None,
                ctx.command_provenance("ethtool_stats"),
            )
        });
        match made {
            Some(Ok(o)) => built.push(o),
            _ => built.skipped += 1,
        }
    }
    built
}

/// Runs `ethtool -S`. Passive: it only reads counters.
pub fn run_stats(
    runner: &mut dyn CommandRunner,
    interface: &Interface,
    limits: &RunLimits,
) -> Result<(CommandLine, RunOutput, StatsOutcome), CheckError> {
    let command = stats_command(interface);
    let output = runner.run(&command, limits)?;
    let outcome = parse_stats(&output)?;
    Ok((command, output, outcome))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sawbones_instrument::ManualClock;
    use sawbones_reading::{Ident, UtcNanos};

    // Synthetic fixture shaped like `do_gstats` prints. Not from a device.
    const SAMPLE: &str = "NIC statistics:\n     rx_packets: 1000\n     tx_packets: 900\n     rx_bytes: 123456\n     tx_bytes: 654321\n     rx_crc_errors: 3\n     rx_frame_errors: 0\n     tx_dropped: 7\n     rx_queue_0_packets: 500\n";

    fn counters(text: &str) -> Counters {
        match parse_stats(&RunOutput::ok(text)).unwrap() {
            StatsOutcome::Counters(c) => c,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_command_line_is_fixed() {
        let c = stats_command(&Interface::new("end0").unwrap());
        assert_eq!(c.args(), ["-S", "end0"]);
    }

    #[test]
    fn parses_names_and_values() {
        let c = counters(SAMPLE);
        assert_eq!(c.len(), 8);
        assert_eq!(c.get("rx_packets"), Some(1000));
        assert_eq!(c.get("rx_crc_errors"), Some(3));
        assert_eq!(c.get("rx_frame_errors"), Some(0));
        assert_eq!(c.get("missing"), None);
        assert_eq!(c.skipped_lines, 0);
        assert!(!c.is_empty());
    }

    #[test]
    fn the_full_u64_range_parses() {
        let c = counters("NIC statistics:\n     big: 18446744073709551615\n");
        assert_eq!(c.get("big"), Some(u64::MAX));
        let c = counters("NIC statistics:\n     big: 18446744073709551616\n");
        assert_eq!(c.get("big"), None);
        assert_eq!(c.skipped_lines, 1);
    }

    #[test]
    fn driver_quirks_in_names_are_normalised() {
        let c = counters("NIC statistics:\n     [0]: rx_ucast_packets: 5\n     tx queue 1: 9\n");
        assert_eq!(c.get("_0___rx_ucast_packets"), Some(5));
        assert_eq!(c.get("tx_queue_1"), Some(9));
    }

    #[test]
    fn bad_lines_are_skipped_and_counted_not_stored() {
        let c = counters(
            "NIC statistics:\n     ok: 1\n     no colon here\n     neg: -5\n     frac: 1.5\n     hex: 0x10\n     : 4\n     \u{1b}[31mred: 1\n     name;rm: 2\n     ünï: 3\n     empty: \n",
        );
        assert_eq!(c.len(), 1);
        assert_eq!(c.skipped_lines, 9);
        assert!(c.iter().all(|(n, _)| !n.contains(';')));
    }

    #[test]
    fn name_length_boundary_is_thirty_two_bytes() {
        let ok = "a".repeat(32);
        let long = "b".repeat(33);
        let c = counters(&format!("NIC statistics:\n     {ok}: 1\n     {long}: 2\n"));
        assert_eq!(c.get(&ok), Some(1));
        assert_eq!(c.skipped_lines, 1);
    }

    #[test]
    fn a_missing_header_or_duplicate_name_is_malformed() {
        for text in [
            "",
            "rx: 1\n",
            "Port statistics:\n a: 1\n",
            "NIC statistics:\n a: 1\n a: 2\n",
            "\n",
        ] {
            assert!(
                matches!(
                    parse_stats(&RunOutput::ok(text)),
                    Err(CheckError::Malformed(_))
                ),
                "{text:?}"
            );
        }
        assert!(matches!(
            parse_stats(&RunOutput::ok(vec![0xffu8, 0xfe])),
            Err(CheckError::Malformed(_))
        ));
    }

    #[test]
    fn a_header_with_no_counters_is_an_empty_snapshot() {
        let c = counters("NIC statistics:\n");
        assert!(c.is_empty());
    }

    #[test]
    fn too_many_counters_is_malformed() {
        let mut text = String::from("NIC statistics:\n");
        for i in 0..=MAX_COUNTERS {
            text.push_str(&format!("     c{i}: 1\n"));
        }
        assert!(matches!(
            parse_stats(&RunOutput::ok(text)),
            Err(CheckError::Malformed(_))
        ));
        let mut text = String::from("NIC statistics:\n");
        for i in 0..MAX_COUNTERS {
            text.push_str(&format!("     c{i}: 1\n"));
        }
        assert_eq!(counters(&text).len(), MAX_COUNTERS);
    }

    #[test]
    fn no_stats_is_an_outcome_and_other_failures_are_errors() {
        let o = RunOutput::failed(94, "no stats available\n");
        assert_eq!(parse_stats(&o).unwrap(), StatsOutcome::NoStats);
        let o = RunOutput::failed(71, "Cannot get stats strings information: No such device\n");
        assert!(matches!(
            parse_stats(&o),
            Err(CheckError::ToolFailed { .. })
        ));
    }

    #[test]
    fn delta_rules() {
        assert_eq!(delta(5, 5), Delta::Increase(0));
        assert_eq!(delta(5, 9), Delta::Increase(4));
        assert_eq!(delta(0, u64::MAX), Delta::Increase(u64::MAX));
        // 32-bit wrap: from 4_294_967_290 to 4 is 10 packets.
        assert_eq!(delta(4_294_967_290, 4), Delta::Wrapped32(10));
        assert_eq!(delta(u64::from(u32::MAX), 0), Delta::Wrapped32(1));
        assert_eq!(delta(1, 0), Delta::Wrapped32(u64::from(u32::MAX)));
        // Above 32 bits a decrease is a reset.
        assert_eq!(delta(u64::from(u32::MAX) + 1, 0), Delta::Reset);
        assert_eq!(delta(u64::MAX, 0), Delta::Reset);
    }

    #[test]
    fn deltas_between_snapshots_and_error_sums() {
        let before = counters("NIC statistics:\n rx_crc_errors: 3\n rx_frame_errors: 0\n tx_dropped: 7\n rx_packets: 10\n gone: 1\n");
        let after = counters("NIC statistics:\n rx_crc_errors: 8\n rx_frame_errors: 2\n tx_dropped: 7\n rx_packets: 50\n new_counter: 1\n");
        let d = after.delta_since(&before);
        assert_eq!(d.changes["rx_packets"], Delta::Increase(40));
        assert_eq!(d.appeared, ["new_counter"]);
        assert_eq!(d.vanished, ["gone"]);
        let e = d.errors();
        assert_eq!(e.total, 7);
        assert_eq!(
            e.rose,
            [
                ("rx_crc_errors".to_owned(), 5),
                ("rx_frame_errors".to_owned(), 2)
            ]
        );
        assert!(!e.unreliable);
    }

    #[test]
    fn a_wrap_or_reset_in_an_error_counter_makes_the_sum_unreliable() {
        let before = counters("NIC statistics:\n rx_crc_errors: 4294967290\n");
        let after = counters("NIC statistics:\n rx_crc_errors: 4\n");
        let e = after.delta_since(&before).errors();
        assert_eq!(e.total, 10);
        assert!(e.unreliable);
        let before = counters("NIC statistics:\n rx_crc_errors: 5000000000\n");
        let after = counters("NIC statistics:\n rx_crc_errors: 1\n");
        let e = after.delta_since(&before).errors();
        assert_eq!(e.total, 0);
        assert!(e.unreliable);
    }

    #[test]
    fn the_error_sum_saturates() {
        let before = counters("NIC statistics:\n a_err: 0\n b_err: 0\n");
        let after = counters(&format!(
            "NIC statistics:\n a_err: {}\n b_err: 5\n",
            u64::MAX
        ));
        assert_eq!(after.delta_since(&before).errors().total, u64::MAX);
    }

    #[test]
    fn error_counter_recognition() {
        for yes in [
            "rx_crc_errors",
            "rx_FCS_err",
            "rx_align_errors",
            "tx_dropped",
            "rx_ovrflow",
            "rx_runt_pkts",
            "rx_missed_errors",
            "collisions",
        ] {
            assert!(is_error_counter(yes), "{yes}");
        }
        for no in [
            "rx_packets",
            "tx_bytes",
            "rx_queue_0_packets",
            "rx_multicast",
        ] {
            assert!(!is_error_counter(no), "{no}");
        }
    }

    fn ctx<'a>(id: &'a Ident, clock: &'a ManualClock) -> Context<'a> {
        Context {
            instrument: id,
            clock,
            endpoint: "eth0",
            uncertainty_ns: 1_000_000_000,
        }
    }

    #[test]
    fn observations_cover_totals_and_error_counters() {
        let c = counters(SAMPLE);
        let clock = ManualClock::new(UtcNanos::from_unix_nanos(9));
        let id = Ident::new("netcheck").unwrap();
        let built = counter_observations(&c, &ctx(&id, &clock));
        assert_eq!(built.skipped, 0);
        let obs = built.observations;
        let channels: Vec<_> = obs.iter().map(|o| o.source_id.as_str()).collect();
        assert_eq!(
            channels,
            [
                "netcheck/rx_bytes",
                "netcheck/rx_crc_errors",
                "netcheck/rx_frame_errors",
                "netcheck/rx_packets",
                "netcheck/tx_bytes",
                "netcheck/tx_dropped",
                "netcheck/tx_packets"
            ]
        );
        assert!(obs.iter().all(|o| o.quantity.as_str() == "count"));
        assert!(obs.iter().all(|o| o.unit.is_none()));
        assert!(obs
            .iter()
            .all(|o| o.unit_basis == sawbones_reading::UnitBasis::Unknown));
        assert_eq!(obs[1].value.text(), "3");
        // Provenance: fixed operation name, the operator's label, no payload.
        assert_eq!(obs[0].provenance.topic, WorldText::new("ethtool_stats", 64));
        assert_eq!(obs[0].provenance.broker, "eth0");
        assert!(obs[0].provenance.raw_payload.is_empty());
    }

    #[test]
    fn a_counter_that_cannot_be_a_channel_is_counted_not_dropped() {
        // 31 bytes is the longest channel; 32 is ethtool's own longest name.
        let ok_name = format!("rx_{}_errors", "a".repeat(31 - "rx__errors".len()));
        let long_name = format!("rx_{}_errors", "a".repeat(32 - "rx__errors".len()));
        assert_eq!(ok_name.len(), 31);
        assert_eq!(long_name.len(), 32);
        let text = format!(
            "NIC statistics:\n     {ok_name}: 4\n     {long_name}: 5\n     rx/odd_errors: 6\n     rx_packets: 7\n"
        );
        let c = counters(&text);
        // All four are in the typed snapshot.
        assert_eq!(c.len(), 4);
        assert_eq!(c.get(&long_name), Some(5));
        let clock = ManualClock::new(UtcNanos::from_unix_nanos(9));
        let id = Ident::new("netcheck").unwrap();
        let built = counter_observations(&c, &ctx(&id, &clock));
        assert_eq!(built.skipped, 2);
        assert_eq!(built.observations.len(), 2);
    }
}
