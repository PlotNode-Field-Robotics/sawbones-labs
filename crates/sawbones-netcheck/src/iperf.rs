//! Check 4: `iperf3 --json -c <target> -t <seconds>` (and `-u -b`, `-R`).
//!
//! Active: it sends bulk traffic at the target. The target must be a host the
//! owner runs an `iperf3 -s` on; that scope check is not made here.
//!
//! JSON shape, from the iperf3 source
//! (<https://github.com/esnet/iperf/blob/master/src/iperf_api.c>,
//! `iperf_print_results`): `end.sum_sent` and `end.sum_received` each hold
//! `bytes`, `bits_per_second`, `seconds`, and for TCP the sender's
//! `retransmits`; for UDP `jitter_ms`, `lost_packets`, `packets` and
//! `lost_percent`. Older iperf3 releases give a single `end.sum` for UDP; it is
//! read as the receiver's figures. A failed run prints `{"error": "..."}` at
//! the top level; that is a typed outcome ([`IperfOutcome::ServerError`]).
//! `retransmits` is `-1` where the platform cannot report it.
//!
//! # Floats
//!
//! iperf3 writes its numbers with a C float format. This parser never turns
//! them into an `f64`. It deserialises each number as a `serde_json`
//! `RawValue`, the JSON number's own text, and hands that text to
//! [`DecimalValue::parse`], which accepts plain decimals with an optional
//! exponent and rejects `null`, `NaN`, strings and objects. The text is what
//! iperf3 printed: no digit is added, dropped or re-rounded here. (The value
//! was a double inside iperf3, so it is exact to the tool's own print width and
//! no more.) Integer fields are read from the same text as `u64` and a
//! non-integer or negative one is refused.

use std::time::Duration;

use sawbones_instrument::vocab::{quantity, unit};
use sawbones_instrument::InstrumentError;
use sawbones_reading::{DecimalValue, Observation, UnitBasis, WorldText};
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::args::{Port, Target, TestSeconds, UdpMbit};
use crate::consent::{ConsentError, Disruption};
use crate::error::{CheckError, HEAD_BYTES};
use crate::observe::{decimal_u64, Context};
use crate::runner::{CommandLine, CommandRunner, Exit, Program, RunLimits, RunOutput};

/// Most stdout bytes worth keeping from one run. The per-interval list for a
/// 60 second run is well under this.
pub const MAX_STDOUT_BYTES: usize = 1024 * 1024;

/// What to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IperfRequest {
    /// The server to connect to.
    pub target: Target,
    /// The server's port.
    pub port: Port,
    /// How long to send.
    pub seconds: TestSeconds,
    /// `Some(rate)` runs UDP at that offered rate; `None` runs TCP.
    pub udp: Option<UdpMbit>,
    /// `-R`: the server sends and this host receives.
    pub reverse: bool,
    /// For a TCP test, `-b <n>M`: iperf3 paces the sender to this rate.
    /// Without it TCP runs as fast as the path allows, so a TCP test with no
    /// limit is refused by every [`crate::Disruption`]. Ignored for UDP,
    /// whose offered rate is `udp`. Whether iperf3 holds a TCP rate to `-b`
    /// closely is to verify.
    pub tcp_limit: Option<UdpMbit>,
}

impl IperfRequest {
    /// A TCP test on the default port.
    pub fn tcp(target: Target, seconds: TestSeconds) -> Self {
        Self {
            target,
            port: Port::IPERF3_DEFAULT,
            seconds,
            udp: None,
            reverse: false,
            tcp_limit: None,
        }
    }

    /// The same test paced to `limit` (see [`IperfRequest::tcp_limit`]).
    pub fn with_tcp_limit(mut self, limit: UdpMbit) -> Self {
        self.tcp_limit = Some(limit);
        self
    }

    /// The rate that bounds this test: the UDP offered rate, or the TCP
    /// limit. `None` means unbounded.
    pub fn rate(&self) -> Option<UdpMbit> {
        match self.udp {
            Some(r) => Some(r),
            None => self.tcp_limit,
        }
    }

    /// The command line. Fixed tokens and validated values only:
    /// `--json -c <target> -p <port> -t <seconds> [-u -b <n>M | -b <n>M] [-R]`.
    ///
    /// **This sends traffic at the target.** `consent` must be a
    /// [`Disruption::traffic`] for this target, with at least this many
    /// seconds, and a rate limit at or above this request's rate; the request
    /// must carry a rate (UDP `-b`, or [`IperfRequest::tcp_limit`]).
    pub fn command(&self, consent: &Disruption) -> Result<CommandLine, ConsentError> {
        consent.authorise_traffic(&self.target, self.seconds, self.rate())?;
        let mut args = vec![
            "--json".to_owned(),
            "-c".to_owned(),
            self.target.as_str().to_owned(),
            "-p".to_owned(),
            self.port.get().to_string(),
            "-t".to_owned(),
            self.seconds.get().to_string(),
        ];
        if let Some(rate) = self.udp {
            args.push("-u".to_owned());
            args.push("-b".to_owned());
            args.push(format!("{}M", rate.get()));
        } else if let Some(rate) = self.tcp_limit {
            args.push("-b".to_owned());
            args.push(format!("{}M", rate.get()));
        }
        if self.reverse {
            args.push("-R".to_owned());
        }
        Ok(CommandLine::new(Program::Iperf3, args))
    }

    /// The default stated uncertainty of this test's observations: the test
    /// time plus 5 seconds, in nanoseconds.
    pub fn default_uncertainty_ns(&self) -> u64 {
        (u64::from(self.seconds.get()) + 5) * 1_000_000_000
    }

    /// Limits that fit this request: the test time plus 15 seconds for the
    /// connection and the report, and [`MAX_STDOUT_BYTES`].
    pub fn limits(&self) -> RunLimits {
        RunLimits {
            max_stdout_bytes: MAX_STDOUT_BYTES,
            deadline: Duration::from_secs(u64::from(self.seconds.get()) + 15),
        }
    }
}

/// One side's totals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IperfSum {
    /// Bytes moved.
    pub bytes: Option<u64>,
    /// Throughput in bit/s, as the tool's own number text.
    pub bits_per_second: DecimalValue,
    /// Duration in seconds, as the tool's own number text.
    pub seconds: Option<DecimalValue>,
    /// TCP retransmits (sender only; `None` where not reported).
    pub retransmits: Option<u64>,
    /// UDP jitter in milliseconds.
    pub jitter_ms: Option<DecimalValue>,
    /// UDP lost packets.
    pub lost_packets: Option<u64>,
    /// UDP packets.
    pub packets: Option<u64>,
    /// UDP loss in percent.
    pub lost_percent: Option<DecimalValue>,
}

/// A completed test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IperfResult {
    /// Whether the test was UDP (what was asked for).
    pub udp: bool,
    /// The sending side's totals, where reported.
    pub sender: Option<IperfSum>,
    /// The receiving side's totals, where reported.
    pub receiver: Option<IperfSum>,
}

impl IperfResult {
    /// The throughput that matters: what the receiver saw, or the sender's
    /// figure if the receiver's is missing.
    pub fn throughput_bps(&self) -> Option<&DecimalValue> {
        self.receiver
            .as_ref()
            .or(self.sender.as_ref())
            .map(|s| &s.bits_per_second)
    }
}

/// What a run came to.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum IperfOutcome {
    /// The test ran.
    Completed(Box<IperfResult>),
    /// iperf3 reported an error in its JSON (could not connect, server busy).
    /// The text is outside text.
    ServerError(WorldText),
}

#[derive(Deserialize)]
struct Doc<'a> {
    error: Option<String>,
    #[serde(borrow)]
    end: Option<End<'a>>,
}

#[derive(Deserialize)]
struct End<'a> {
    #[serde(borrow)]
    sum_sent: Option<RawSum<'a>>,
    #[serde(borrow)]
    sum_received: Option<RawSum<'a>>,
    #[serde(borrow)]
    sum: Option<RawSum<'a>>,
}

#[derive(Deserialize)]
struct RawSum<'a> {
    #[serde(borrow)]
    bytes: Option<&'a RawValue>,
    #[serde(borrow)]
    bits_per_second: Option<&'a RawValue>,
    #[serde(borrow)]
    seconds: Option<&'a RawValue>,
    #[serde(borrow)]
    retransmits: Option<&'a RawValue>,
    #[serde(borrow)]
    jitter_ms: Option<&'a RawValue>,
    #[serde(borrow)]
    lost_packets: Option<&'a RawValue>,
    #[serde(borrow)]
    packets: Option<&'a RawValue>,
    #[serde(borrow)]
    lost_percent: Option<&'a RawValue>,
}

fn decimal_field(raw: Option<&RawValue>) -> Result<Option<DecimalValue>, ()> {
    match raw {
        None => Ok(None),
        Some(r) => DecimalValue::parse(r.get()).map(Some).map_err(|_| ()),
    }
}

/// An integer field. `-1` means "not reported" and is `None`; any other
/// negative number, fraction or non-number is an error.
fn count_field(raw: Option<&RawValue>) -> Result<Option<u64>, ()> {
    match raw {
        None => Ok(None),
        Some(r) => {
            let text = r.get();
            if text == "-1" {
                return Ok(None);
            }
            if text.is_empty() || text.len() > 20 || !text.bytes().all(|b| b.is_ascii_digit()) {
                return Err(());
            }
            text.parse().map(Some).map_err(|_| ())
        }
    }
}

fn sum(raw: &RawSum<'_>) -> Result<IperfSum, ()> {
    Ok(IperfSum {
        bytes: count_field(raw.bytes)?,
        bits_per_second: decimal_field(raw.bits_per_second)?.ok_or(())?,
        seconds: decimal_field(raw.seconds)?,
        retransmits: count_field(raw.retransmits)?,
        jitter_ms: decimal_field(raw.jitter_ms)?,
        lost_packets: count_field(raw.lost_packets)?,
        packets: count_field(raw.packets)?,
        lost_percent: decimal_field(raw.lost_percent)?,
    })
}

/// Turns a finished run into an outcome. `udp` is what was asked for. Pure.
pub fn parse_iperf(output: &RunOutput, udp: bool) -> Result<IperfOutcome, CheckError> {
    // iperf3 prints its JSON even on a failed run (exit code 1), so parse
    // stdout first and look at the exit only if there is nothing to read.
    let bad = || CheckError::malformed(&output.stdout);
    let tool_failed = || CheckError::ToolFailed {
        exit: output.exit,
        stderr: WorldText::from_bytes_lossy(&output.stderr, HEAD_BYTES),
    };
    if matches!(
        output.exit,
        Exit::DeadlineExceeded | Exit::OutputCapExceeded | Exit::Signalled
    ) {
        return Err(tool_failed());
    }
    if output.stdout.iter().all(u8::is_ascii_whitespace) {
        return Err(if output.succeeded() {
            bad()
        } else {
            tool_failed()
        });
    }
    let text = std::str::from_utf8(&output.stdout).map_err(|_| bad())?;
    let doc: Doc<'_> = serde_json::from_str(text).map_err(|_| bad())?;
    if let Some(error) = doc.error {
        return Ok(IperfOutcome::ServerError(WorldText::new(&error, 160)));
    }
    if !output.succeeded() {
        return Err(tool_failed());
    }
    let end = doc.end.ok_or_else(bad)?;
    let mut sender = end
        .sum_sent
        .as_ref()
        .map(sum)
        .transpose()
        .map_err(|()| bad())?;
    let mut receiver = end
        .sum_received
        .as_ref()
        .map(sum)
        .transpose()
        .map_err(|()| bad())?;
    if sender.is_none() && receiver.is_none() {
        // Older UDP output: one `sum`, the receiver's figures.
        receiver = end.sum.as_ref().map(sum).transpose().map_err(|()| bad())?;
    }
    if sender.is_none() && receiver.is_none() {
        return Err(bad());
    }
    if !udp {
        // TCP has no loss or jitter; ignore anything a odd tool wrote there so
        // the typed result means what its field names say.
        for side in [&mut sender, &mut receiver].into_iter().flatten() {
            side.jitter_ms = None;
            side.lost_packets = None;
            side.packets = None;
            side.lost_percent = None;
        }
    }
    Ok(IperfOutcome::Completed(Box::new(IperfResult {
        udp,
        sender,
        receiver,
    })))
}

/// Observations from a completed test, all with the fixed operation name
/// `iperf3_tcp` or `iperf3_udp` as provenance topic and no payload (the
/// target's address stays out of stored readings):
///
/// | Channel | Quantity | Unit | Basis |
/// | --- | --- | --- | --- |
/// | `throughput` | `throughput` | `bit/s` | declared (iperf3's `bits_per_second`) |
/// | `jitter` (UDP) | `jitter` | `ms` | declared (`jitter_ms`) |
/// | `loss` (UDP) | `loss` | `%` | declared (`lost_percent`) |
/// | `retransmits` (TCP sender) | `count` | none | |
pub(crate) fn iperf_observations(
    result: &IperfResult,
    ctx: &Context<'_>,
) -> Result<Vec<Observation>, InstrumentError> {
    let topic = if result.udp {
        "iperf3_udp"
    } else {
        "iperf3_tcp"
    };
    let prov = || ctx.command_provenance(topic);
    let mut out = Vec::new();
    let recv = result.receiver.as_ref().or(result.sender.as_ref());
    if let Some(r) = recv {
        out.push(ctx.make(
            "throughput",
            quantity::THROUGHPUT,
            r.bits_per_second.clone(),
            Some((unit::BIT_PER_SECOND, UnitBasis::DeclaredBySource)),
            prov(),
        )?);
        if let Some(j) = &r.jitter_ms {
            out.push(ctx.make(
                "jitter",
                quantity::JITTER,
                j.clone(),
                Some((unit::MILLISECOND, UnitBasis::DeclaredBySource)),
                prov(),
            )?);
        }
        if let Some(l) = &r.lost_percent {
            out.push(ctx.make(
                "loss",
                quantity::LOSS,
                l.clone(),
                Some((unit::PERCENT, UnitBasis::DeclaredBySource)),
                prov(),
            )?);
        }
    }
    if let Some(n) = result.sender.as_ref().and_then(|s| s.retransmits) {
        out.push(ctx.make(
            "retransmits",
            quantity::COUNT,
            decimal_u64(n)?,
            None,
            prov(),
        )?);
    }
    Ok(out)
}

/// Runs a test. Active: it sends traffic to the target, so it needs the
/// consent [`IperfRequest::command`] checks.
pub fn run_iperf(
    runner: &mut dyn CommandRunner,
    request: &IperfRequest,
    consent: &Disruption,
) -> Result<(RunOutput, IperfOutcome), CheckError> {
    let command = request.command(consent)?;
    let output = runner.run(&command, &request.limits())?;
    let outcome = parse_iperf(&output, request.udp.is_some())?;
    Ok((output, outcome))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sawbones_instrument::ManualClock;
    use sawbones_reading::{Ident, UtcNanos};

    // Synthetic fixtures shaped like iperf3's JSON. Not recordings.
    const TCP: &str = r#"{
      "start": {"connected": [], "test_start": {"protocol": "TCP", "reverse": 0}},
      "intervals": [{"sum": {"bits_per_second": 9.4e8}}],
      "end": {
        "sum_sent": {"start": 0, "end": 10.000123, "seconds": 10.000123, "bytes": 1181548544, "bits_per_second": 945238821.6875, "retransmits": 12, "sender": true},
        "sum_received": {"start": 0, "end": 10.003, "seconds": 10.003, "bytes": 1180000000, "bits_per_second": 943696.5e3, "sender": true},
        "cpu_utilization_percent": {"host_total": 12.3}
      }
    }"#;

    const UDP: &str = r#"{"start":{},"intervals":[],"end":{
      "sum_sent":{"seconds":10,"bytes":12500000,"bits_per_second":10000000.000000002,"jitter_ms":0,"lost_packets":0,"packets":8961,"lost_percent":0,"sender":true},
      "sum_received":{"seconds":10.001,"bytes":12400000,"bits_per_second":9917000.5,"jitter_ms":0.0123456,"lost_packets":90,"packets":8961,"lost_percent":1.00435,"sender":false}}}"#;

    const UDP_OLD: &str = r#"{"end":{"sum":{"seconds":10,"bytes":1000,"bits_per_second":800,"jitter_ms":0.5,"lost_packets":1,"packets":10,"lost_percent":10}}}"#;

    fn req() -> IperfRequest {
        IperfRequest::tcp(
            Target::new("192.0.2.5").unwrap(),
            TestSeconds::new(10).unwrap(),
        )
        .with_tcp_limit(UdpMbit::new(100).unwrap())
    }

    fn consent() -> Disruption {
        Disruption::traffic(
            Target::new("192.0.2.5").unwrap(),
            UdpMbit::new(1000).unwrap(),
            TestSeconds::new(60).unwrap(),
        )
    }

    fn completed(o: IperfOutcome) -> IperfResult {
        match o {
            IperfOutcome::Completed(r) => *r,
            other => panic!("{other:?}"),
        }
    }

    fn parse(text: &str, udp: bool) -> Result<IperfOutcome, CheckError> {
        parse_iperf(&RunOutput::ok(text), udp)
    }

    #[test]
    fn command_lines_are_exactly_as_documented() {
        assert_eq!(
            req().command(&consent()).unwrap().args(),
            [
                "--json",
                "-c",
                "192.0.2.5",
                "-p",
                "5201",
                "-t",
                "10",
                "-b",
                "100M"
            ]
        );
        let mut r = req();
        r.reverse = true;
        r.udp = Some(UdpMbit::new(100).unwrap());
        r.port = Port::new(5300).unwrap();
        assert_eq!(
            r.command(&consent()).unwrap().args(),
            [
                "--json",
                "-c",
                "192.0.2.5",
                "-p",
                "5300",
                "-t",
                "10",
                "-u",
                "-b",
                "100M",
                "-R"
            ]
        );
        assert_eq!(r.command(&consent()).unwrap().program(), Program::Iperf3);
    }

    #[test]
    fn the_command_is_checked_against_the_consent() {
        let narrow = |target: &str, mbit: u16, secs: u16| {
            Disruption::traffic(
                Target::new(target).unwrap(),
                UdpMbit::new(mbit).unwrap(),
                TestSeconds::new(secs).unwrap(),
            )
        };
        // Another target.
        assert_eq!(
            req().command(&narrow("192.0.2.6", 1000, 60)),
            Err(ConsentError::WrongTarget)
        );
        // Too long.
        assert_eq!(
            req().command(&narrow("192.0.2.5", 1000, 9)),
            Err(ConsentError::TooLong)
        );
        // The request's rate is above the consent's.
        assert_eq!(
            req().command(&narrow("192.0.2.5", 99, 60)),
            Err(ConsentError::RateTooHigh)
        );
        assert!(req().command(&narrow("192.0.2.5", 100, 10)).is_ok());
        // UDP is held to the same rate.
        let mut u = req();
        u.udp = Some(UdpMbit::new(500).unwrap());
        assert_eq!(
            u.command(&narrow("192.0.2.5", 100, 60)),
            Err(ConsentError::RateTooHigh)
        );
        // TCP with no limit is unbounded, so no consent covers it.
        let unlimited = IperfRequest::tcp(
            Target::new("192.0.2.5").unwrap(),
            TestSeconds::new(10).unwrap(),
        );
        assert_eq!(
            unlimited.command(&consent()),
            Err(ConsentError::RateNotLimited)
        );
        // Another kind of consent.
        assert_eq!(
            req().command(&Disruption::link_down(
                crate::args::Interface::new("eth0").unwrap()
            )),
            Err(ConsentError::WrongEffect)
        );
    }

    #[test]
    fn the_deadline_follows_the_test_time() {
        assert_eq!(req().limits().deadline, Duration::from_secs(25));
        assert_eq!(req().limits().max_stdout_bytes, MAX_STDOUT_BYTES);
    }

    #[test]
    fn a_target_cannot_smuggle_a_flag_into_the_command() {
        assert!(Target::new("--bind-dev=eth0").is_err());
        assert!(Target::new("-h").is_err());
    }

    #[test]
    fn tcp_results_keep_the_tools_own_number_text() {
        let r = completed(parse(TCP, false).unwrap());
        let s = r.sender.as_ref().unwrap();
        assert_eq!(s.bits_per_second.text(), "945238821.6875");
        assert_eq!(s.seconds.as_ref().unwrap().text(), "10.000123");
        assert_eq!(s.bytes, Some(1_181_548_544));
        assert_eq!(s.retransmits, Some(12));
        let rc = r.receiver.as_ref().unwrap();
        assert_eq!(rc.bits_per_second.text(), "943696.5e3");
        assert_eq!(rc.retransmits, None);
        assert_eq!(r.throughput_bps().unwrap().text(), "943696.5e3");
        assert!(!r.udp);
    }

    #[test]
    fn udp_results_carry_loss_and_jitter() {
        let r = completed(parse(UDP, true).unwrap());
        let rc = r.receiver.as_ref().unwrap();
        assert_eq!(rc.jitter_ms.as_ref().unwrap().text(), "0.0123456");
        assert_eq!(rc.lost_packets, Some(90));
        assert_eq!(rc.packets, Some(8961));
        assert_eq!(rc.lost_percent.as_ref().unwrap().text(), "1.00435");
        assert_eq!(
            r.sender.as_ref().unwrap().bits_per_second.text(),
            "10000000.000000002"
        );
        assert!(r.udp);
    }

    #[test]
    fn the_older_single_udp_sum_is_the_receivers() {
        let r = completed(parse(UDP_OLD, true).unwrap());
        assert!(r.sender.is_none());
        assert_eq!(r.receiver.as_ref().unwrap().lost_packets, Some(1));
        assert_eq!(r.throughput_bps().unwrap().text(), "800");
    }

    #[test]
    fn loss_fields_are_dropped_from_a_tcp_result() {
        let r = completed(parse(UDP, false).unwrap());
        let rc = r.receiver.unwrap();
        assert!(rc.jitter_ms.is_none() && rc.lost_packets.is_none() && rc.lost_percent.is_none());
    }

    #[test]
    fn no_retransmit_support_is_none_not_minus_one() {
        let r = completed(
            parse(
                r#"{"end":{"sum_sent":{"bits_per_second":5,"retransmits":-1}}}"#,
                false,
            )
            .unwrap(),
        );
        assert_eq!(r.sender.unwrap().retransmits, None);
    }

    #[test]
    fn a_connection_error_is_a_typed_outcome_even_with_a_failing_exit_code() {
        let out = RunOutput {
            exit: Exit::Code(1),
            stdout: br#"{"start":{},"intervals":[],"end":{},"error":"error - unable to connect to server: Connection refused"}"#.to_vec(),
            stderr: Vec::new(),
        };
        match parse_iperf(&out, false).unwrap() {
            IperfOutcome::ServerError(w) => {
                assert_eq!(
                    w,
                    WorldText::new(
                        "error - unable to connect to server: Connection refused",
                        160
                    )
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_error_text_is_capped_and_not_in_display() {
        let long = "x".repeat(1000);
        let out = RunOutput::ok(format!(r#"{{"error":"{long}"}}"#));
        match parse_iperf(&out, false).unwrap() {
            IperfOutcome::ServerError(w) => {
                assert!(w.was_truncated());
                assert_eq!(w.len(), 160);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn failures_without_json_are_tool_errors() {
        let out = RunOutput::failed(1, "iperf3: error - some thing\n");
        assert!(matches!(
            parse_iperf(&out, false),
            Err(CheckError::ToolFailed { .. })
        ));
        for exit in [
            Exit::DeadlineExceeded,
            Exit::OutputCapExceeded,
            Exit::Signalled,
        ] {
            let out = RunOutput {
                exit,
                stdout: TCP.as_bytes().to_vec(),
                stderr: Vec::new(),
            };
            assert!(
                matches!(parse_iperf(&out, false), Err(CheckError::ToolFailed { .. })),
                "{exit:?}"
            );
        }
        let out = RunOutput {
            exit: Exit::Code(1),
            stdout: TCP.as_bytes().to_vec(),
            stderr: Vec::new(),
        };
        assert!(matches!(
            parse_iperf(&out, false),
            Err(CheckError::ToolFailed { .. })
        ));
    }

    #[test]
    fn truncated_and_hostile_json_is_malformed() {
        for text in [
            "",
            "   ",
            "{",
            &TCP[..TCP.len() / 2],
            "[]",
            "null",
            r#"{"end":{}}"#,
            r#"{"end":null}"#,
            r#"{}"#,
            r#"{"end":{"sum_sent":{}}}"#,
            r#"{"end":{"sum_sent":{"bits_per_second":"fast"}}}"#,
            r#"{"end":{"sum_sent":{"bits_per_second":null}}}"#,
            r#"{"end":{"sum_sent":{"bits_per_second":{"a":1}}}}"#,
            r#"{"end":{"sum_sent":{"bits_per_second":NaN}}}"#,
            r#"{"end":{"sum_sent":{"bits_per_second":1e999}}}"#,
            r#"{"end":{"sum_sent":{"bits_per_second":1,"retransmits":-2}}}"#,
            r#"{"end":{"sum_sent":{"bits_per_second":1,"retransmits":1.5}}}"#,
            r#"{"end":{"sum_sent":{"bits_per_second":1,"bytes":"7"}}}"#,
            r#"{"end":{"sum_sent":{"bits_per_second":1,"packets":99999999999999999999}}}"#,
            "<html>iperf3: error</html>",
            "\u{1b}[31m{}",
        ] {
            assert!(
                matches!(parse(text, false), Err(CheckError::Malformed(_))),
                "{text:?}"
            );
        }
        let out = RunOutput::ok(vec![b'{', 0xff, b'}']);
        assert!(matches!(
            parse_iperf(&out, false),
            Err(CheckError::Malformed(_))
        ));
    }

    #[test]
    fn deeply_nested_input_does_not_overflow_the_stack() {
        let deep = format!("{}{}", "[".repeat(10_000), "]".repeat(10_000));
        assert!(matches!(parse(&deep, false), Err(CheckError::Malformed(_))));
        let deep_obj = format!(r#"{{"x":{}1{}}}"#, "[".repeat(10_000), "]".repeat(10_000));
        assert!(matches!(
            parse(&deep_obj, false),
            Err(CheckError::Malformed(_))
        ));
    }

    #[test]
    fn a_number_text_over_sixty_four_bytes_is_refused() {
        let long = format!("1.{}", "0".repeat(70));
        let text = format!(r#"{{"end":{{"sum_sent":{{"bits_per_second":{long}}}}}}}"#);
        assert!(matches!(parse(&text, false), Err(CheckError::Malformed(_))));
    }

    fn ctx<'a>(id: &'a Ident, clock: &'a ManualClock, request: &IperfRequest) -> Context<'a> {
        Context {
            instrument: id,
            clock,
            endpoint: "eth0",
            uncertainty_ns: request.default_uncertainty_ns(),
        }
    }

    #[test]
    fn observations_use_the_receiver_and_the_senders_retransmits() {
        let r = completed(parse(TCP, false).unwrap());
        let clock = ManualClock::new(UtcNanos::from_unix_nanos(5));
        let id = Ident::new("netcheck").unwrap();
        let obs = iperf_observations(&r, &ctx(&id, &clock, &req())).unwrap();
        let q: Vec<_> = obs
            .iter()
            .map(|o| {
                (
                    o.source_id.as_str(),
                    o.quantity.as_str(),
                    o.value.text().to_owned(),
                )
            })
            .collect();
        assert_eq!(
            q,
            [
                ("netcheck/throughput", "throughput", "943696.5e3".to_owned()),
                ("netcheck/retransmits", "count", "12".to_owned())
            ]
        );
        assert_eq!(obs[0].unit.as_ref().unwrap().as_str(), "bit/s");
        assert_eq!(obs[0].unit_basis, UnitBasis::DeclaredBySource);
        assert_eq!(obs[1].unit_basis, UnitBasis::Unknown);
        assert_eq!(obs[0].provenance.broker, "eth0");
        assert_eq!(obs[0].provenance.topic, WorldText::new("iperf3_tcp", 64));
        assert!(matches!(
            obs[0].timestamp_quality,
            sawbones_reading::TimestampQuality::HostReceive {
                uncertainty_ns: 15_000_000_000
            }
        ));

        let r = completed(parse(UDP, true).unwrap());
        let mut ureq = req();
        ureq.udp = Some(UdpMbit::new(10).unwrap());
        let obs = iperf_observations(&r, &ctx(&id, &clock, &ureq)).unwrap();
        let q: Vec<_> = obs.iter().map(|o| o.source_id.as_str()).collect();
        assert_eq!(
            q,
            ["netcheck/throughput", "netcheck/jitter", "netcheck/loss"]
        );
        let quantities: Vec<_> = obs.iter().map(|o| o.quantity.as_str()).collect();
        assert_eq!(quantities, ["throughput", "jitter", "loss"]);
        assert_eq!(obs[1].unit.as_ref().unwrap().as_str(), "ms");
        assert_eq!(obs[2].unit.as_ref().unwrap().as_str(), "%");
        assert_eq!(obs[2].provenance.topic, WorldText::new("iperf3_udp", 64));
    }

    #[test]
    fn regression_323_iperf_provenance_carries_no_target_and_no_payload() {
        let r = completed(parse(TCP, false).unwrap());
        let clock = ManualClock::new(UtcNanos::from_unix_nanos(5));
        let id = Ident::new("netcheck").unwrap();
        let obs = iperf_observations(&r, &ctx(&id, &clock, &req())).unwrap();
        let json = serde_json::to_string(&obs).unwrap();
        assert!(!json.contains("192.0.2.5"), "{json}");
        for o in &obs {
            assert!(o.provenance.raw_payload.is_empty());
        }
    }

    #[test]
    fn running_goes_through_the_runner() {
        use crate::runner::ScriptedRunner;
        let r = req();
        let mut runner =
            ScriptedRunner::new().expect(r.command(&consent()).unwrap(), Ok(RunOutput::ok(TCP)));
        let (_, outcome) = run_iperf(&mut runner, &r, &consent()).unwrap();
        assert!(!completed(outcome).udp);
        assert!(runner.is_finished());
        // A refused consent never reaches the runner.
        let wrong = Disruption::traffic(
            Target::new("192.0.2.9").unwrap(),
            UdpMbit::new(1000).unwrap(),
            TestSeconds::new(60).unwrap(),
        );
        let mut none = ScriptedRunner::new();
        assert_eq!(
            run_iperf(&mut none, &r, &wrong).unwrap_err(),
            CheckError::NotConsented(ConsentError::WrongTarget)
        );
        assert!(none.calls().is_empty());
    }
}
