//! [`NetCheck`]: the checks behind the [`Instrument`] contract.

use std::path::PathBuf;
use std::time::Duration;

use sawbones_instrument::{
    Clock, Health, HealthCounters, Identity, Instrument, InstrumentError, InstrumentKind,
};
use sawbones_reading::{Ident, Observation};

use crate::args::Interface;
use crate::cable::{self, CableTestOutcome};
use crate::counters::{self, StatsOutcome};
use crate::error::CheckError;
use crate::iperf::{self, IperfOutcome, IperfRequest};
use crate::link::{LinkProbe, LinkState, DEFAULT_NET_ROOT};
use crate::runner::{CommandRunner, RunLimits};
use crate::wifi::{self, ScanMode, SurveyOutcome, WifiCapabilities};

/// A typed result and the observations that go with it.
#[derive(Debug, Clone, PartialEq)]
pub struct Checked<T> {
    /// The typed result.
    pub outcome: T,
    /// Observations, where a number makes sense. No trust tier.
    pub observations: Vec<Observation>,
}

/// The network checks for one wired interface (and, for the Wi-Fi methods, any
/// interface passed in), as an [`Instrument`].
///
/// `poll` takes the passive reads only: link state and statistics counters.
/// [`NetCheck::cable_test`] and [`NetCheck::iperf`] act on the network and
/// [`NetCheck::wifi_survey`] with [`ScanMode::Active`] transmits, so the host
/// calls them deliberately; none of them is reached from `poll`.
pub struct NetCheck<R: CommandRunner, C: Clock> {
    id: Ident,
    interface: Interface,
    runner: R,
    clock: C,
    probe: LinkProbe,
    counters: HealthCounters,
    passive_limits: RunLimits,
    cable_limits: RunLimits,
    scan_limits: RunLimits,
}

impl<R: CommandRunner, C: Clock> NetCheck<R, C> {
    /// A check on `interface` named `id` (the first segment of every
    /// observation's `source_id`), looking under `/sys/class/net`.
    pub fn new(id: Ident, interface: Interface, runner: R, clock: C) -> Self {
        Self {
            id,
            interface,
            runner,
            clock,
            probe: LinkProbe::new(DEFAULT_NET_ROOT),
            counters: HealthCounters::new(),
            passive_limits: RunLimits {
                max_stdout_bytes: 256 * 1024,
                deadline: Duration::from_secs(10),
            },
            cable_limits: RunLimits {
                max_stdout_bytes: 64 * 1024,
                deadline: Duration::from_secs(30),
            },
            scan_limits: RunLimits {
                max_stdout_bytes: wifi::MAX_STDOUT_BYTES,
                deadline: Duration::from_secs(30),
            },
        }
    }

    /// Looks for the interface under another root (tests).
    pub fn with_net_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.probe = LinkProbe::new(root);
        self
    }

    /// The runner, for tests that inspect what was run.
    pub fn runner(&self) -> &R {
        &self.runner
    }

    fn record<T>(&mut self, result: Result<T, CheckError>) -> Result<T, InstrumentError> {
        let now = self.clock.now();
        self.counters
            .record(now, result.map_err(InstrumentError::from))
    }

    fn read_link(&self) -> Result<LinkState, CheckError> {
        self.probe.read(&self.interface)
    }

    fn read_stats(&mut self) -> Result<Checked<StatsOutcome>, CheckError> {
        let (command, output, outcome) =
            counters::run_stats(&mut self.runner, &self.interface, &self.passive_limits)?;
        let observations = match &outcome {
            StatsOutcome::Counters(c) => {
                counters::counter_observations(c, &command, &output.stdout, &self.id, &self.clock)
            }
            StatsOutcome::NoStats => Vec::new(),
        };
        Ok(Checked {
            outcome,
            observations,
        })
    }

    /// The link state, with its findings left to the caller
    /// ([`LinkState::assess`]).
    pub fn link_state(&mut self) -> Result<LinkState, InstrumentError> {
        let r = self.read_link();
        self.record(r)
    }

    /// `ethtool -S`: counters as name to value. Compare two with
    /// [`counters::Counters::delta_since`].
    pub fn stats(&mut self) -> Result<Checked<StatsOutcome>, InstrumentError> {
        let r = self.read_stats();
        self.record(r)
    }

    /// `ethtool --cable-test`. **Active: the link drops while it runs.**
    pub fn cable_test(&mut self) -> Result<Checked<CableTestOutcome>, InstrumentError> {
        let r = cable::run_cable_test(&mut self.runner, &self.interface, &self.cable_limits).map(
            |(command, output, outcome)| {
                let observations = match &outcome {
                    CableTestOutcome::Completed(report) => cable::cable_observations(
                        report,
                        &command,
                        &output.stdout,
                        &self.id,
                        &self.clock,
                    ),
                    _ => Vec::new(),
                };
                Checked {
                    outcome,
                    observations,
                }
            },
        );
        self.record(r)
    }

    /// `iperf3` client run. **Active: sends traffic at the target.**
    pub fn iperf(
        &mut self,
        request: &IperfRequest,
    ) -> Result<Checked<IperfOutcome>, InstrumentError> {
        let r = iperf::run_iperf(&mut self.runner, request).map(|(output, outcome)| {
            let observations = match &outcome {
                IperfOutcome::Completed(result) => iperf::iperf_observations(
                    result,
                    request,
                    &output.stdout,
                    &self.id,
                    &self.clock,
                ),
                IperfOutcome::ServerError(_) => Vec::new(),
            };
            Checked {
                outcome,
                observations,
            }
        });
        self.record(r)
    }

    /// A Wi-Fi survey on `wlan`. [`ScanMode::Active`] transmits probe
    /// requests; the other modes do not. The SSIDs and BSSIDs in the result
    /// are private.
    pub fn wifi_survey(
        &mut self,
        wlan: &Interface,
        mode: ScanMode,
    ) -> Result<Checked<SurveyOutcome>, InstrumentError> {
        let r = wifi::run_survey(&mut self.runner, wlan, mode, &self.scan_limits).map(
            |(command, output, outcome)| {
                let observations = match &outcome {
                    SurveyOutcome::Completed(s) => wifi::survey_observations(
                        s,
                        &command,
                        &output.stdout,
                        &self.id,
                        &self.clock,
                    ),
                    _ => Vec::new(),
                };
                Checked {
                    outcome,
                    observations,
                }
            },
        );
        self.record(r)
    }

    /// `iw list`: which adapters list `monitor` among their modes.
    pub fn wifi_capabilities(&mut self) -> Result<WifiCapabilities, InstrumentError> {
        let r = wifi::run_capabilities(&mut self.runner, &self.passive_limits).map(|(_, c)| c);
        self.record(r)
    }
}

impl<R: CommandRunner, C: Clock> Instrument for NetCheck<R, C> {
    fn id(&self) -> &Ident {
        &self.id
    }

    fn kind(&self) -> InstrumentKind {
        InstrumentKind::NetworkCheck
    }

    fn identify(&mut self) -> Result<Identity, InstrumentError> {
        self.link_state()?;
        Ok(Identity {
            instrument_id: self.id.clone(),
            kind: InstrumentKind::NetworkCheck,
            endpoint: self.interface.to_string(),
            claimed: None,
            model: None,
            serial: None,
            firmware: None,
        })
    }

    /// Link state and counters. Passive: nothing is sent and the link is not
    /// touched. A tool that says it has no statistics is not an error. The
    /// two reads count as one success or one failure in the health counters.
    fn poll(&mut self) -> Result<Vec<Observation>, InstrumentError> {
        let result = (|| {
            let state = self.read_link()?;
            let mut observations = state.observations(&self.id, &self.clock);
            observations.extend(self.read_stats()?.observations);
            Ok(observations)
        })();
        self.record(result)
    }

    fn health(&self) -> Health {
        self.counters.health()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::{Target, TestSeconds};
    use crate::runner::{Exit, RunError, RunOutput, ScriptedRunner};
    use sawbones_instrument::{HealthState, ManualClock};
    use sawbones_reading::UtcNanos;
    use std::fs;

    fn root(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("sawbones-netcheck-nc-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("eth0")).unwrap();
        fs::write(dir.join("eth0/carrier"), "1\n").unwrap();
        fs::write(dir.join("eth0/speed"), "1000\n").unwrap();
        dir
    }

    fn eth() -> Interface {
        Interface::new("eth0").unwrap()
    }

    fn nc(runner: ScriptedRunner, root: &PathBuf) -> NetCheck<ScriptedRunner, ManualClock> {
        NetCheck::new(
            Ident::new("netcheck").unwrap(),
            eth(),
            runner,
            ManualClock::new(UtcNanos::from_unix_nanos(7)),
        )
        .with_net_root(root)
    }

    const STATS: &str = "NIC statistics:\n     rx_packets: 10\n     rx_crc_errors: 0\n";

    #[test]
    fn identify_checks_the_interface_exists() {
        let root = root("id");
        let mut n = nc(ScriptedRunner::new(), &root);
        let id = n.identify().unwrap();
        assert_eq!(id.kind, InstrumentKind::NetworkCheck);
        assert_eq!(id.endpoint, "eth0");
        assert!(id.same_instrument(&n.identify().unwrap()));
        let mut gone = NetCheck::new(
            Ident::new("netcheck").unwrap(),
            Interface::new("nope0").unwrap(),
            ScriptedRunner::new(),
            ManualClock::new(UtcNanos::from_unix_nanos(0)),
        )
        .with_net_root(&root);
        assert!(matches!(gone.identify(), Err(InstrumentError::Absent(_))));
        assert_eq!(gone.health().state, HealthState::Absent);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn poll_is_passive_and_returns_link_and_counter_observations() {
        let root = root("poll");
        let runner =
            ScriptedRunner::new().expect(counters::stats_command(&eth()), Ok(RunOutput::ok(STATS)));
        let mut n = nc(runner, &root);
        let obs = n.poll().unwrap();
        let q: Vec<_> = obs.iter().map(|o| o.quantity.as_str()).collect();
        assert_eq!(q, ["link_speed", "carrier", "rx_crc_errors", "rx_packets"]);
        assert!(obs
            .iter()
            .all(|o| o.source_id.as_str().starts_with("netcheck/")));
        // Only the statistics command ran: no cable test, no iperf, no scan.
        let calls = n.runner().calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].args(), ["-S", "eth0"]);
        assert_eq!(n.health().state, HealthState::Ok);
        assert_eq!(n.health().ok, 1);
        assert_eq!(n.kind(), InstrumentKind::NetworkCheck);
        assert_eq!(n.id().as_str(), "netcheck");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_driver_with_no_stats_still_polls() {
        let root = root("nostats");
        let runner = ScriptedRunner::new().expect(
            counters::stats_command(&eth()),
            Ok(RunOutput::failed(94, "no stats available\n")),
        );
        let obs = nc(runner, &root).poll().unwrap();
        assert_eq!(obs.len(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tool_failures_map_to_instrument_errors_and_health() {
        let root = root("fail");
        let runner = ScriptedRunner::new()
            .expect(
                counters::stats_command(&eth()),
                Ok(RunOutput::failed(71, "boom")),
            )
            .expect(
                counters::stats_command(&eth()),
                Err(RunError::NotAllowed("ethtool")),
            )
            .expect(
                counters::stats_command(&eth()),
                Ok(RunOutput {
                    exit: Exit::DeadlineExceeded,
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                }),
            )
            .expect(
                counters::stats_command(&eth()),
                Ok(RunOutput::ok("garbage")),
            );
        let mut n = nc(runner, &root);
        assert!(matches!(n.poll(), Err(InstrumentError::Rejected(_))));
        assert!(matches!(n.poll(), Err(InstrumentError::Unsupported(_))));
        assert!(matches!(n.poll(), Err(InstrumentError::Timeout { .. })));
        assert!(matches!(n.poll(), Err(InstrumentError::Malformed(_))));
        assert_eq!(n.health().state, HealthState::Faulted);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn active_checks_run_only_when_called() {
        let root = root("active");
        let wlan = Interface::new("wlan1").unwrap();
        let req = IperfRequest::tcp(
            Target::new("192.0.2.5").unwrap(),
            TestSeconds::new(5).unwrap(),
        );
        let runner = ScriptedRunner::new()
            .expect(
                cable::cable_test_command(&eth()),
                Ok(RunOutput::ok(
                    r#"[{"pair":"Pair A","code":"Open Circuit"},{"pair":"Pair A","length":2.5}]"#,
                )),
            )
            .expect(
                req.command(),
                Ok(RunOutput::ok(
                    r#"{"end":{"sum_received":{"bits_per_second":941e6}}}"#,
                )),
            )
            .expect(
                wifi::scan_command(&wlan, ScanMode::CachedDump),
                Ok(RunOutput::ok(
                    "BSS 02:00:5e:00:00:01\n\tfreq: 2412\n\tsignal: -40.00 dBm\n",
                )),
            )
            .expect(
                wifi::list_command(),
                Ok(RunOutput::ok(
                    "Wiphy phy0\n\tSupported interface modes:\n\t\t * monitor\n",
                )),
            );
        let mut n = nc(runner, &root);
        let c = n.cable_test().unwrap();
        assert!(matches!(c.outcome, CableTestOutcome::Completed(_)));
        assert_eq!(c.observations.len(), 1);
        let i = n.iperf(&req).unwrap();
        assert_eq!(i.observations.len(), 1);
        let w = n.wifi_survey(&wlan, ScanMode::CachedDump).unwrap();
        assert_eq!(w.observations.len(), 2);
        let caps = n.wifi_capabilities().unwrap();
        assert_eq!(caps.wiphys[0].monitor(), wifi::MonitorSupport::Supported);
        assert!(n.runner().is_finished());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn typed_unsupported_outcomes_pass_through_without_counting_as_failures() {
        let root = root("unsup");
        let runner = ScriptedRunner::new().expect(
            cable::cable_test_command(&eth()),
            Ok(RunOutput::failed(
                75,
                "netlink error: Operation not supported",
            )),
        );
        let mut n = nc(runner, &root);
        let c = n.cable_test().unwrap();
        assert_eq!(c.outcome, CableTestOutcome::Unsupported);
        assert!(c.observations.is_empty());
        assert_eq!(n.health().state, HealthState::Ok);
        fs::remove_dir_all(root).unwrap();
    }
}
