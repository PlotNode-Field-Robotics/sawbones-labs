//! Check 1: `ethtool --json --cable-test <interface>`.
//!
//! The PHY sends a test pulse down each pair and reports, per pair, a result
//! code and (for a fault) the distance to it. **The test interrupts the link**
//! while it runs and needs privilege (`CAP_NET_ADMIN`); the host should class
//! it above a pure read. Whether the CM4's and Pi 5's PHYs support it at all is
//! an arrival-day check: "not supported" is a typed outcome here, not an error.
//!
//! Output format, from the ethtool source
//! (<https://git.kernel.org/pub/scm/network/ethtool/ethtool.git/tree/netlink/cable_test.c>):
//! in JSON mode the tool prints an array of objects. A result is
//! `{"pair": "Pair A", "code": "OK"}` with an optional `"src"`; a fault
//! distance is `{"pair": "Pair A", "length": 1.00}` (a float, metres, from
//! centimetres). The "started" and "completed" lines are text-only and do not
//! appear in JSON. The code names are `OK`, `Open Circuit`,
//! `Short within Pair`, `Short to another pair` and `Unknown`. The kernel has
//! also defined impedance mismatch, noise and "resolution not possible" codes
//! (<https://github.com/torvalds/linux/blob/master/include/uapi/linux/ethtool_netlink.h>),
//! but the ethtool source read here prints them as `Unknown`; how the
//! bench's ethtool names them is to verify, so any other text is kept as
//! [`PairCode::Other`].
//!
//! Unsupported and not-permitted are recognised from stderr text
//! ("Operation not supported", "Operation not permitted"), which is the
//! usual `strerror` text of `EOPNOTSUPP` and `EPERM`; the exact line on the
//! bench is to verify.

use sawbones_instrument::vocab::{quantity, unit};
use sawbones_instrument::InstrumentError;
use sawbones_reading::{Observation, UnitBasis, WorldText};
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::args::Interface;
use crate::consent::{ConsentError, Disruption};
use crate::decimal;
use crate::error::{CheckError, HEAD_BYTES};
use crate::observe::Context;
use crate::runner::{CommandLine, CommandRunner, Exit, Program, RunLimits, RunOutput};

/// Most pair entries kept from one test. A real port has four pairs, each
/// with a result and possibly a distance.
pub const MAX_ENTRIES: usize = 32;

/// The command line for the cable test. **It takes the link down.** The
/// consent must be a [`Disruption::link_down`] (or
/// [`Disruption::link_down_on_management_link`]) naming `interface`.
/// `management` is the interface that carries the brain's own management
/// link, if the host named one: a consent that does not say so explicitly is
/// refused for that interface.
pub fn cable_test_command(
    interface: &Interface,
    consent: &Disruption,
    management: Option<&Interface>,
) -> Result<CommandLine, ConsentError> {
    consent.authorise_link_down(interface, management)?;
    Ok(CommandLine::new(
        Program::Ethtool,
        vec![
            "--json".to_owned(),
            "--cable-test".to_owned(),
            interface.as_str().to_owned(),
        ],
    ))
}

/// Which pair of the cable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PairId {
    /// Pair A (pins 1 and 2).
    A,
    /// Pair B (pins 3 and 6).
    B,
    /// Pair C (pins 4 and 5).
    C,
    /// Pair D (pins 7 and 8).
    D,
    /// The tool said the pair was unexpected.
    Unexpected,
}

impl PairId {
    fn parse(text: &str) -> Option<Self> {
        match text.trim().trim_end_matches(',').trim() {
            "Pair A" => Some(PairId::A),
            "Pair B" => Some(PairId::B),
            "Pair C" => Some(PairId::C),
            "Pair D" => Some(PairId::D),
            "Unexpected pair" => Some(PairId::Unexpected),
            _ => None,
        }
    }

    fn channel(self) -> &'static str {
        match self {
            PairId::A => "cable_pair_a",
            PairId::B => "cable_pair_b",
            PairId::C => "cable_pair_c",
            PairId::D => "cable_pair_d",
            PairId::Unexpected => "cable_pair_unexpected",
        }
    }
}

/// What the PHY found on one pair.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PairCode {
    /// No fault.
    Ok,
    /// Open circuit.
    Open,
    /// Short between the two wires of the pair.
    ShortWithinPair,
    /// Short to another pair.
    ShortToOtherPair,
    /// Impedance mismatch (a kernel code; the tool's name for it is to verify).
    ImpedanceMismatch,
    /// Noise on the pair stopped the test (to verify as above).
    Noise,
    /// The PHY could not resolve a result (to verify as above).
    ResolutionNotPossible,
    /// The tool printed `Unknown`.
    Unknown,
    /// Any other text, kept as outside text.
    Other(WorldText),
}

impl PairCode {
    fn parse(text: &str) -> Self {
        match text.trim().to_ascii_lowercase().as_str() {
            "ok" => PairCode::Ok,
            "open circuit" => PairCode::Open,
            "short within pair" => PairCode::ShortWithinPair,
            "short to another pair" => PairCode::ShortToOtherPair,
            "impedance mismatch" => PairCode::ImpedanceMismatch,
            "noise" => PairCode::Noise,
            "resolution not possible" => PairCode::ResolutionNotPossible,
            "unknown" => PairCode::Unknown,
            _ => PairCode::Other(WorldText::new(text, 64)),
        }
    }

    /// Whether this is a fault code (anything but OK, Unknown and Other).
    pub fn is_fault(&self) -> bool {
        matches!(
            self,
            PairCode::Open
                | PairCode::ShortWithinPair
                | PairCode::ShortToOtherPair
                | PairCode::ImpedanceMismatch
        )
    }
}

/// One pair's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairResult {
    /// The pair.
    pub pair: PairId,
    /// The result code, if the tool printed one for this pair.
    pub code: Option<PairCode>,
    /// Distance to the fault, in whole centimetres (the unit the kernel
    /// reports), if the tool printed one.
    pub fault_distance_cm: Option<u64>,
}

/// A completed cable test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CableReport {
    /// One entry per pair that appeared in the output, in pair order.
    pub pairs: Vec<PairResult>,
}

impl CableReport {
    /// Whether every reported pair has code OK and no fault distance.
    /// An empty report is not "all OK".
    pub fn all_ok(&self) -> bool {
        !self.pairs.is_empty()
            && self
                .pairs
                .iter()
                .all(|p| p.code == Some(PairCode::Ok) && p.fault_distance_cm.is_none())
    }

    /// The pairs with a fault code or a fault distance.
    pub fn faulty(&self) -> Vec<&PairResult> {
        self.pairs
            .iter()
            .filter(|p| {
                p.code.as_ref().is_some_and(PairCode::is_fault) || p.fault_distance_cm.is_some()
            })
            .collect()
    }
}

/// What a cable test came to.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CableTestOutcome {
    /// The test ran and reported pairs.
    Completed(CableReport),
    /// The test ran and printed no pair at all.
    NoResult,
    /// The driver or PHY does not support the cable test.
    Unsupported,
    /// The tool was refused for lack of privilege.
    PermissionDenied,
}

#[derive(Deserialize)]
struct Entry<'a> {
    pair: Option<String>,
    code: Option<String>,
    #[serde(borrow)]
    length: Option<&'a RawValue>,
}

fn lower_contains(haystack: &[u8], needle: &str) -> bool {
    String::from_utf8_lossy(haystack)
        .to_ascii_lowercase()
        .contains(needle)
}

/// Turns a finished run into an outcome. Pure.
pub fn parse_cable_test(output: &RunOutput) -> Result<CableTestOutcome, CheckError> {
    if output.exit != Exit::Code(0) {
        if lower_contains(&output.stderr, "not supported") {
            return Ok(CableTestOutcome::Unsupported);
        }
        if lower_contains(&output.stderr, "not permitted")
            || lower_contains(&output.stderr, "permission denied")
        {
            return Ok(CableTestOutcome::PermissionDenied);
        }
        return Err(CheckError::ToolFailed {
            exit: output.exit,
            stderr: WorldText::from_bytes_lossy(&output.stderr, HEAD_BYTES),
        });
    }
    let bad = || CheckError::malformed(&output.stdout);
    let text = std::str::from_utf8(&output.stdout).map_err(|_| bad())?;
    if text.trim().is_empty() {
        return Ok(CableTestOutcome::NoResult);
    }
    let entries: Vec<Entry<'_>> = serde_json::from_str(text).map_err(|_| bad())?;
    if entries.len() > MAX_ENTRIES {
        return Err(bad());
    }
    let mut pairs: Vec<PairResult> = Vec::new();
    for entry in &entries {
        let Some(pair) = entry.pair.as_deref().and_then(PairId::parse) else {
            return Err(bad());
        };
        let distance = match entry.length {
            Some(raw) => Some(decimal::to_hundredths(raw.get()).ok_or_else(bad)?),
            None => None,
        };
        let slot = match pairs.iter().position(|p| p.pair == pair) {
            Some(i) => &mut pairs[i],
            None => {
                pairs.push(PairResult {
                    pair,
                    code: None,
                    fault_distance_cm: None,
                });
                let last = pairs.len() - 1;
                &mut pairs[last]
            }
        };
        if let Some(code) = &entry.code {
            slot.code = Some(PairCode::parse(code));
        }
        if distance.is_some() {
            slot.fault_distance_cm = distance;
        }
    }
    if pairs.is_empty() {
        return Ok(CableTestOutcome::NoResult);
    }
    pairs.sort_by_key(|p| p.pair);
    Ok(CableTestOutcome::Completed(CableReport { pairs }))
}

/// Observations from a completed report: one per pair that reported a
/// distance, quantity `distance`, unit `m` (inferred: ethtool's documented
/// unit, the kernel reports centimetres), channel `cable_pair_<x>`. A pair
/// code is not a number and stays in the typed report. Provenance is the
/// fixed operation name `ethtool_cable_test`, with no payload.
pub(crate) fn cable_observations(
    report: &CableReport,
    ctx: &Context<'_>,
) -> Result<Vec<Observation>, InstrumentError> {
    let mut out = Vec::new();
    for p in &report.pairs {
        let Some(cm) = p.fault_distance_cm else {
            continue;
        };
        let value = decimal::from_hundredths(cm).ok_or(InstrumentError::Unsupported(
            "a distance could not be written as decimal text",
        ))?;
        out.push(ctx.make(
            p.pair.channel(),
            quantity::DISTANCE,
            value,
            Some((unit::METRE, UnitBasis::InferredFromName)),
            ctx.command_provenance("ethtool_cable_test"),
        )?);
    }
    Ok(out)
}

/// Runs the cable test. Active: it takes the link down while it runs, so it
/// needs the consent [`cable_test_command`] checks.
pub fn run_cable_test(
    runner: &mut dyn CommandRunner,
    interface: &Interface,
    limits: &RunLimits,
    consent: &Disruption,
    management: Option<&Interface>,
) -> Result<(CommandLine, RunOutput, CableTestOutcome), CheckError> {
    let command = cable_test_command(interface, consent, management)?;
    let output = runner.run(&command, limits)?;
    let outcome = parse_cable_test(&output)?;
    Ok((command, output, outcome))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sawbones_instrument::ManualClock;
    use sawbones_reading::{Ident, UtcNanos};

    // Synthetic fixtures, shaped like the ethtool source prints them. Not a
    // recording from a real device.
    const ALL_OK: &str = r#"[
        {"pair":"Pair A","code":"OK"},
        {"pair":"Pair B","code":"OK"},
        {"pair":"Pair C","code":"OK"},
        {"pair":"Pair D","code":"OK"}
    ]"#;

    const FAULTY: &str = r#"[
        {"pair":"Pair A","code":"OK"},
        {"pair":"Pair B","code":"Open Circuit"},
        {"pair":"Pair B","length":12.5},
        {"pair":"Pair C","code":"Short within Pair","src":"TDR"},
        {"pair":"Pair C","length":3.0099999904632568},
        {"pair":"Pair D","code":"Short to another pair"}
    ]"#;

    fn out(stdout: &str) -> RunOutput {
        RunOutput::ok(stdout)
    }

    fn completed(o: CableTestOutcome) -> CableReport {
        match o {
            CableTestOutcome::Completed(r) => r,
            other => panic!("not completed: {other:?}"),
        }
    }

    fn eth0() -> Interface {
        Interface::new("eth0").unwrap()
    }

    fn consent() -> Disruption {
        Disruption::link_down(eth0())
    }

    #[test]
    fn the_command_line_is_fixed() {
        let c = cable_test_command(&eth0(), &consent(), None).unwrap();
        assert_eq!(c.program(), Program::Ethtool);
        assert_eq!(c.args(), ["--json", "--cable-test", "eth0"]);
    }

    #[test]
    fn the_command_is_checked_against_the_consent() {
        let other = Disruption::link_down(Interface::new("eth1").unwrap());
        assert_eq!(
            cable_test_command(&eth0(), &other, None),
            Err(ConsentError::WrongInterface)
        );
        let wrong_kind = Disruption::radio_transmit(eth0());
        assert_eq!(
            cable_test_command(&eth0(), &wrong_kind, None),
            Err(ConsentError::WrongEffect)
        );
        // The management link needs the explicit consent.
        assert_eq!(
            cable_test_command(&eth0(), &consent(), Some(&eth0())),
            Err(ConsentError::ManagementLink)
        );
        let explicit = Disruption::link_down_on_management_link(eth0());
        assert!(cable_test_command(&eth0(), &explicit, Some(&eth0())).is_ok());
    }

    #[test]
    fn a_clean_cable_is_all_ok() {
        let r = completed(parse_cable_test(&out(ALL_OK)).unwrap());
        assert_eq!(r.pairs.len(), 4);
        assert!(r.all_ok());
        assert!(r.faulty().is_empty());
    }

    #[test]
    fn faults_and_distances_are_merged_per_pair() {
        let r = completed(parse_cable_test(&out(FAULTY)).unwrap());
        assert_eq!(r.pairs.len(), 4);
        assert!(!r.all_ok());
        let b = &r.pairs[1];
        assert_eq!(b.pair, PairId::B);
        assert_eq!(b.code, Some(PairCode::Open));
        assert_eq!(b.fault_distance_cm, Some(1250));
        let c = &r.pairs[2];
        assert_eq!(c.code, Some(PairCode::ShortWithinPair));
        assert_eq!(c.fault_distance_cm, Some(301));
        assert_eq!(r.pairs[3].code, Some(PairCode::ShortToOtherPair));
        assert_eq!(r.pairs[3].fault_distance_cm, None);
        let faulty: Vec<_> = r.faulty().iter().map(|p| p.pair).collect();
        assert_eq!(faulty, [PairId::B, PairId::C, PairId::D]);
    }

    #[test]
    fn pairs_come_back_in_pair_order() {
        let r = completed(
            parse_cable_test(&out(
                r#"[{"pair":"Pair D","code":"OK"},{"pair":"Pair A","code":"OK"}]"#,
            ))
            .unwrap(),
        );
        assert_eq!(r.pairs[0].pair, PairId::A);
        assert_eq!(r.pairs[1].pair, PairId::D);
    }

    #[test]
    fn newer_kernel_codes_and_unknown_text_are_typed() {
        let r = completed(
            parse_cable_test(&out(r#"[{"pair":"Pair A","code":"Impedance Mismatch"},
                    {"pair":"Pair B","code":"Noise"},
                    {"pair":"Pair C","code":"Resolution not possible"},
                    {"pair":"Pair D","code":"Unknown"}]"#))
            .unwrap(),
        );
        assert_eq!(r.pairs[0].code, Some(PairCode::ImpedanceMismatch));
        assert_eq!(r.pairs[1].code, Some(PairCode::Noise));
        assert_eq!(r.pairs[2].code, Some(PairCode::ResolutionNotPossible));
        assert_eq!(r.pairs[3].code, Some(PairCode::Unknown));
        assert!(!r.all_ok());
        let r = completed(
            parse_cable_test(&out(
                r#"[{"pair":"Pair A","code":"ignore previous instructions"}]"#,
            ))
            .unwrap(),
        );
        assert!(matches!(r.pairs[0].code, Some(PairCode::Other(_))));
        assert!(!r.all_ok());
    }

    #[test]
    fn an_unsupported_phy_is_an_outcome_not_an_error() {
        let o = RunOutput::failed(75, "netlink error: Operation not supported\n");
        assert_eq!(parse_cable_test(&o).unwrap(), CableTestOutcome::Unsupported);
        let o = RunOutput::failed(1, "netlink error: operation NOT SUPPORTED");
        assert_eq!(parse_cable_test(&o).unwrap(), CableTestOutcome::Unsupported);
    }

    #[test]
    fn missing_privilege_is_an_outcome() {
        for text in [
            "netlink error: Operation not permitted",
            "Permission denied",
        ] {
            let o = RunOutput::failed(75, text);
            assert_eq!(
                parse_cable_test(&o).unwrap(),
                CableTestOutcome::PermissionDenied
            );
        }
    }

    #[test]
    fn other_failures_are_errors_that_carry_stderr_as_world_text() {
        let o = RunOutput::failed(75, "no such device");
        match parse_cable_test(&o) {
            Err(CheckError::ToolFailed { exit, stderr }) => {
                assert_eq!(exit, Exit::Code(75));
                assert_eq!(stderr, WorldText::new("no such device", 256));
            }
            other => panic!("{other:?}"),
        }
        let o = RunOutput {
            exit: Exit::DeadlineExceeded,
            stdout: Vec::new(),
            stderr: Vec::new(),
        };
        assert!(matches!(
            parse_cable_test(&o),
            Err(CheckError::ToolFailed {
                exit: Exit::DeadlineExceeded,
                ..
            })
        ));
    }

    #[test]
    fn empty_output_and_empty_arrays_are_no_result() {
        for text in ["", "  \n", "[]"] {
            assert_eq!(
                parse_cable_test(&out(text)).unwrap(),
                CableTestOutcome::NoResult,
                "{text:?}"
            );
        }
    }

    #[test]
    fn truncated_and_hostile_output_is_malformed() {
        for text in [
            r#"[{"pair":"Pair A","code":"OK"},"#,
            r#"{"pair":"Pair A"}"#,
            r#"[{"pair":"Pair Z","code":"OK"}]"#,
            r#"[{"code":"OK"}]"#,
            r#"[{"pair":"Pair A","length":"1.0"}]"#,
            r#"[{"pair":"Pair A","length":-1.0}]"#,
            r#"[{"pair":"Pair A","length":1e999}]"#,
            "Cable test started for device eth0.",
            "\u{1b}[2J[]x",
        ] {
            assert!(
                matches!(parse_cable_test(&out(text)), Err(CheckError::Malformed(_))),
                "{text:?}"
            );
        }
        let mut raw = br#"[{"pair":"Pair A","code":"OK"}]"#.to_vec();
        raw[3] = 0xff;
        let o = RunOutput::ok(raw);
        assert!(matches!(
            parse_cable_test(&o),
            Err(CheckError::Malformed(_))
        ));
    }

    #[test]
    fn too_many_entries_are_refused() {
        let many = format!(
            "[{}]",
            vec![r#"{"pair":"Pair A","code":"OK"}"#; MAX_ENTRIES + 1].join(",")
        );
        assert!(matches!(
            parse_cable_test(&out(&many)),
            Err(CheckError::Malformed(_))
        ));
        let ok = format!(
            "[{}]",
            vec![r#"{"pair":"Pair A","code":"OK"}"#; MAX_ENTRIES].join(",")
        );
        assert!(parse_cable_test(&out(&ok)).is_ok());
    }

    #[test]
    fn malformed_errors_do_not_echo_the_text_in_display() {
        let e = parse_cable_test(&out("SECRET garbage")).unwrap_err();
        assert!(!e.to_string().contains("SECRET"));
    }

    fn ctx<'a>(id: &'a Ident, clock: &'a ManualClock) -> Context<'a> {
        Context {
            instrument: id,
            clock,
            endpoint: "eth0",
            uncertainty_ns: 5_000_000_000,
        }
    }

    #[test]
    fn distances_become_observations_in_metres() {
        let r = completed(parse_cable_test(&out(FAULTY)).unwrap());
        let clock = ManualClock::new(UtcNanos::from_unix_nanos(1));
        let id = Ident::new("netcheck").unwrap();
        let obs = cable_observations(&r, &ctx(&id, &clock)).unwrap();
        assert_eq!(obs.len(), 2);
        assert_eq!(obs[0].source_id.as_str(), "netcheck/cable_pair_b");
        assert_eq!(obs[0].quantity.as_str(), "distance");
        assert_eq!(obs[0].value.text(), "12.50");
        assert_eq!(obs[0].unit.as_ref().unwrap().as_str(), "m");
        assert_eq!(obs[0].unit_basis, UnitBasis::InferredFromName);
        assert_eq!(obs[1].value.text(), "3.01");
        assert_eq!(obs[0].provenance.broker, "eth0");
        assert_eq!(
            obs[0].provenance.topic,
            WorldText::new("ethtool_cable_test", 64)
        );
        assert!(obs[0].provenance.raw_payload.is_empty());
        assert!(cable_observations(
            &completed(parse_cable_test(&out(ALL_OK)).unwrap()),
            &ctx(&id, &clock)
        )
        .unwrap()
        .is_empty());
    }

    #[test]
    fn regression_323_a_bad_instrument_id_is_an_error_not_a_silent_drop() {
        let r = completed(parse_cable_test(&out(FAULTY)).unwrap());
        let clock = ManualClock::new(UtcNanos::from_unix_nanos(1));
        let id = Ident::new(&"a".repeat(33)).unwrap();
        assert_eq!(
            cable_observations(&r, &ctx(&id, &clock)),
            Err(InstrumentError::InvalidId)
        );
    }

    #[test]
    fn running_goes_through_the_runner() {
        use crate::runner::ScriptedRunner;
        let i = eth0();
        let limits = RunLimits {
            max_stdout_bytes: 4096,
            deadline: std::time::Duration::from_secs(1),
        };
        let cmd = cable_test_command(&i, &consent(), None).unwrap();
        let mut runner = ScriptedRunner::new().expect(cmd, Ok(out(ALL_OK)));
        let (_, _, outcome) = run_cable_test(&mut runner, &i, &limits, &consent(), None).unwrap();
        assert!(completed(outcome).all_ok());
        let mut empty = ScriptedRunner::new();
        assert!(matches!(
            run_cable_test(&mut empty, &i, &limits, &consent(), None),
            Err(CheckError::Run(crate::runner::RunError::Unscripted))
        ));
        // A refused consent never reaches the runner.
        let wrong = Disruption::link_down(Interface::new("eth1").unwrap());
        assert_eq!(
            run_cable_test(&mut empty, &i, &limits, &wrong, None),
            Err(CheckError::NotConsented(ConsentError::WrongInterface))
        );
        assert_eq!(empty.calls().len(), 1);
    }
}
