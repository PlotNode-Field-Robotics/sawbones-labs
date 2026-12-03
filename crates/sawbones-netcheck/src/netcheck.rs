//! [`NetCheck`]: the checks behind the [`Instrument`] contract.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use sawbones_instrument::vocab;
use sawbones_instrument::{
    Clock, Health, HealthCounters, Identity, Instrument, InstrumentError, InstrumentKind,
};
use sawbones_reading::{Ident, Observation};

use crate::args::Interface;
use crate::cable::{self, CableTestOutcome};
use crate::consent::Disruption;
use crate::counters::{self, StatsOutcome};
use crate::iperf::{self, IperfOutcome, IperfRequest};
use crate::link::{LinkProbe, LinkState, DEFAULT_NET_ROOT};
use crate::observe::Context;
use crate::runner::{CommandRunner, RunLimits};
use crate::wifi::{self, ScanMode, SurveyOutcome, WifiCapabilities};

/// A typed result and the observations that go with it.
#[derive(Debug, Clone, PartialEq)]
pub struct Checked<T> {
    /// The typed result.
    pub outcome: T,
    /// Observations, where a number makes sense. No trust tier.
    pub observations: Vec<Observation>,
    /// Items in the result whose names could not be made into a channel
    /// (an `ethtool -S` counter over 31 bytes, say). They are in the typed
    /// outcome; they have no observation.
    pub skipped: usize,
}

/// The network checks for one wired interface (and, for the Wi-Fi methods, an
/// interface passed in), as an [`Instrument`].
///
/// # Building one
///
/// ```text
/// NetCheck::new(id, endpoint, interface, runner, clock)
///     .with_management_interface(..)   // the interface carrying the brain's own link
///     .with_uncertainty_ns(..)         // optional override
/// ```
///
/// `endpoint` is the operator's label (it is the provenance `broker` of every
/// command-based observation). `id` is checked with
/// [`vocab::check_instrument_id`].
///
/// # What `poll` does
///
/// `poll` takes the passive reads only: link state and statistics counters.
/// It returns every channel it could read and records one health outcome:
/// ok if both reads worked, partial (the first failure counted, health
/// `Degraded`) if one did. It fails as a whole only when neither could be
/// read. `identify` records quiet when it succeeds: it learns nothing about
/// who the device is. On its first poll (and after any
/// link error) it first calls [`Instrument::identify`], which checks that the
/// interface exists. A network interface has no identity to claim
/// (`claimed: None`), so **a swap of the adapter behind the interface name
/// cannot be detected**.
///
/// # Acting methods
///
/// [`NetCheck::cable_test`] (link down), [`NetCheck::iperf`] (traffic) and
/// [`NetCheck::wifi_survey`] with a scan mode other than
/// [`ScanMode::CachedDump`] (radio) each take a [`Disruption`] by value that
/// names the effect and is checked against the command. None is reached
/// from `poll`. A refusal is [`InstrumentError::Unsupported`] with fixed
/// text, and does not count against health.
///
/// # Default stated uncertainty of timestamps
///
/// Link and counters 1 s, cable test 5 s, iperf3 the test time plus 5 s,
/// Wi-Fi survey 10 s. [`NetCheck::with_uncertainty_ns`] replaces all of them.
pub struct NetCheck<R: CommandRunner> {
    id: Ident,
    endpoint: String,
    interface: Interface,
    management: Option<Interface>,
    runner: R,
    clock: Arc<dyn Clock>,
    probe: LinkProbe,
    counters: HealthCounters,
    identified: bool,
    skipped_total: u64,
    uncertainty_override: Option<u64>,
    passive_limits: RunLimits,
    cable_limits: RunLimits,
    scan_limits: RunLimits,
}

const LINK_UNCERTAINTY_NS: u64 = 1_000_000_000;
const CABLE_UNCERTAINTY_NS: u64 = 5_000_000_000;
const WIFI_UNCERTAINTY_NS: u64 = 10_000_000_000;

impl<R: CommandRunner> NetCheck<R> {
    /// A check on `interface` named `id` (the first segment of every
    /// observation's `source_id`), labelled `endpoint`, looking under
    /// `/sys/class/net`. `InstrumentError::InvalidId` if `id` is over 32
    /// bytes or has a `/`.
    pub fn new(
        id: Ident,
        endpoint: impl Into<String>,
        interface: Interface,
        runner: R,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, InstrumentError> {
        vocab::check_instrument_id(&id)?;
        Ok(Self {
            id,
            endpoint: endpoint.into(),
            interface,
            management: None,
            runner,
            clock,
            probe: LinkProbe::new(DEFAULT_NET_ROOT),
            counters: HealthCounters::new(),
            identified: false,
            skipped_total: 0,
            uncertainty_override: None,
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
        })
    }

    /// Looks for the interface under another root (tests).
    pub fn with_net_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.probe = LinkProbe::new(root);
        self
    }

    /// Names the interface that carries the brain's own management link. A
    /// cable test on it is refused unless its consent is
    /// [`Disruption::link_down_on_management_link`].
    pub fn with_management_interface(mut self, interface: Interface) -> Self {
        self.management = Some(interface);
        self
    }

    /// Replaces every default stated timestamp uncertainty, in nanoseconds.
    pub fn with_uncertainty_ns(mut self, uncertainty_ns: u64) -> Self {
        self.uncertainty_override = Some(uncertainty_ns);
        self
    }

    /// The runner, for tests that inspect what was run.
    pub fn runner(&self) -> &R {
        &self.runner
    }

    /// How many items so far had no observation because their name could not
    /// be a channel. They are still in each typed outcome.
    pub fn skipped_total(&self) -> u64 {
        self.skipped_total
    }

    /// Checks that the interface exists and builds the identity, recording
    /// nothing (the caller records the call's one outcome).
    fn identify_unrecorded(&mut self) -> Result<Identity, InstrumentError> {
        self.read_link()?;
        self.identified = true;
        Ok(Identity {
            instrument_id: self.id.clone(),
            kind: InstrumentKind::NetworkCheck,
            endpoint: self.endpoint.clone(),
            claimed: None,
            model: None,
            serial: None,
            firmware: None,
        })
    }

    fn record<T>(&mut self, result: Result<T, InstrumentError>) -> Result<T, InstrumentError> {
        let now = self.clock.now();
        self.counters.record(now, result)
    }

    fn context(&self, default_ns: u64) -> Context<'_> {
        Context {
            instrument: &self.id,
            clock: &*self.clock,
            endpoint: &self.endpoint,
            uncertainty_ns: self.uncertainty_override.unwrap_or(default_ns),
        }
    }

    fn read_link(&self) -> Result<LinkState, InstrumentError> {
        self.probe.read(&self.interface).map_err(Into::into)
    }

    fn link_observations(&self, state: &LinkState) -> Result<Vec<Observation>, InstrumentError> {
        state.observations(&self.context(LINK_UNCERTAINTY_NS))
    }

    fn read_stats(&mut self) -> Result<Checked<StatsOutcome>, InstrumentError> {
        let (_, _, outcome) =
            counters::run_stats(&mut self.runner, &self.interface, &self.passive_limits)
                .map_err(InstrumentError::from)?;
        let built = match &outcome {
            StatsOutcome::Counters(c) => {
                counters::counter_observations(c, &self.context(LINK_UNCERTAINTY_NS))
            }
            StatsOutcome::NoStats => crate::observe::Built::default(),
        };
        self.skipped_total += built.skipped as u64;
        Ok(Checked {
            outcome,
            observations: built.observations,
            skipped: built.skipped,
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
    /// `consent` must be a [`Disruption::link_down`] for this check's
    /// interface; for the management interface it must be
    /// [`Disruption::link_down_on_management_link`]. Otherwise
    /// [`InstrumentError::Unsupported`] and nothing runs.
    pub fn cable_test(
        &mut self,
        consent: Disruption,
    ) -> Result<Checked<CableTestOutcome>, InstrumentError> {
        let r = self.cable_test_inner(&consent);
        self.record(r)
    }

    fn cable_test_inner(
        &mut self,
        consent: &Disruption,
    ) -> Result<Checked<CableTestOutcome>, InstrumentError> {
        let (_, _, outcome) = cable::run_cable_test(
            &mut self.runner,
            &self.interface,
            &self.cable_limits,
            consent,
            self.management.as_ref(),
        )
        .map_err(InstrumentError::from)?;
        let observations = match &outcome {
            CableTestOutcome::Completed(report) => {
                cable::cable_observations(report, &self.context(CABLE_UNCERTAINTY_NS))?
            }
            _ => Vec::new(),
        };
        Ok(Checked {
            outcome,
            observations,
            skipped: 0,
        })
    }

    /// `iperf3` client run. **Active: sends traffic at the target.**
    /// `consent` must be a [`Disruption::traffic`] for this request's target,
    /// with at least its seconds and a rate at or above its rate (see
    /// [`IperfRequest::command`]). Otherwise [`InstrumentError::Unsupported`]
    /// and nothing runs.
    pub fn iperf(
        &mut self,
        request: &IperfRequest,
        consent: Disruption,
    ) -> Result<Checked<IperfOutcome>, InstrumentError> {
        let r = self.iperf_inner(request, &consent);
        self.record(r)
    }

    fn iperf_inner(
        &mut self,
        request: &IperfRequest,
        consent: &Disruption,
    ) -> Result<Checked<IperfOutcome>, InstrumentError> {
        let (_, outcome) =
            iperf::run_iperf(&mut self.runner, request, consent).map_err(InstrumentError::from)?;
        let observations = match &outcome {
            IperfOutcome::Completed(result) => {
                let ctx = self.context(request.default_uncertainty_ns());
                iperf::iperf_observations(result, &ctx)?
            }
            IperfOutcome::ServerError(_) => Vec::new(),
        };
        Ok(Checked {
            outcome,
            observations,
            skipped: 0,
        })
    }

    /// A Wi-Fi survey on `wlan`. [`ScanMode::CachedDump`] reads the kernel's
    /// cache and takes no consent (`None`). [`ScanMode::Passive`] and
    /// [`ScanMode::Active`] trigger the radio (`Active` sends probe
    /// requests) and need `Some(`[`Disruption::radio_transmit`]`)` naming
    /// `wlan`; otherwise [`InstrumentError::Unsupported`] and nothing runs.
    /// The SSIDs and BSSIDs in the result are private.
    pub fn wifi_survey(
        &mut self,
        wlan: &Interface,
        mode: ScanMode,
        consent: Option<Disruption>,
    ) -> Result<Checked<SurveyOutcome>, InstrumentError> {
        let r = self.wifi_survey_inner(wlan, mode, consent.as_ref());
        self.record(r)
    }

    fn wifi_survey_inner(
        &mut self,
        wlan: &Interface,
        mode: ScanMode,
        consent: Option<&Disruption>,
    ) -> Result<Checked<SurveyOutcome>, InstrumentError> {
        let (_, _, outcome) =
            wifi::run_survey(&mut self.runner, wlan, mode, &self.scan_limits, consent)
                .map_err(InstrumentError::from)?;
        let built = match &outcome {
            SurveyOutcome::Completed(s) => {
                wifi::survey_observations(s, &self.context(WIFI_UNCERTAINTY_NS))
            }
            _ => crate::observe::Built::default(),
        };
        self.skipped_total += built.skipped as u64;
        Ok(Checked {
            outcome,
            observations: built.observations,
            skipped: built.skipped,
        })
    }

    /// `iw list`: which adapters list `monitor` among their modes. Passive.
    pub fn wifi_capabilities(&mut self) -> Result<WifiCapabilities, InstrumentError> {
        let r = wifi::run_capabilities(&mut self.runner, &self.passive_limits)
            .map(|(_, c)| c)
            .map_err(InstrumentError::from);
        self.record(r)
    }
}

impl<R: CommandRunner> Instrument for NetCheck<R> {
    fn id(&self) -> &Ident {
        &self.id
    }

    fn kind(&self) -> InstrumentKind {
        InstrumentKind::NetworkCheck
    }

    /// Checks that the interface exists. `claimed` is `None`: an interface
    /// name says nothing about the adapter behind it, so a swap cannot be
    /// detected. Because it learns nothing about who the device is, a
    /// successful call records quiet; an interface that cannot be read
    /// records the error.
    fn identify(&mut self) -> Result<Identity, InstrumentError> {
        match self.identify_unrecorded() {
            Ok(identity) => {
                self.counters.record_quiet();
                Ok(identity)
            }
            Err(e) => {
                self.counters.record_error(&e);
                Err(e)
            }
        }
    }

    /// Link state and counters. Passive: nothing is sent and the link is not
    /// touched. Returns every channel that could be read and records one
    /// health outcome: ok if both reads worked, partial (first failure
    /// counted) if one did; fails as a whole, recording the error, only if
    /// neither read worked or the interface check before it failed. A tool
    /// that says it has no statistics is not an error.
    fn poll(&mut self) -> Result<Vec<Observation>, InstrumentError> {
        if !self.identified {
            if let Err(e) = self.identify_unrecorded() {
                self.counters.record_error(&e);
                return Err(e);
            }
        }
        let mut observations = Vec::new();
        let mut first_error: Option<InstrumentError> = None;
        let mut read_something = false;

        match self
            .read_link()
            .and_then(|state| self.link_observations(&state))
        {
            Ok(o) => {
                observations.extend(o);
                read_something = true;
            }
            Err(e) => {
                if matches!(e, InstrumentError::Absent(_) | InstrumentError::Io(_)) {
                    // The interface went away: identify again before serving
                    // readings.
                    self.identified = false;
                }
                first_error = Some(e);
            }
        }
        match self.read_stats() {
            Ok(c) => {
                observations.extend(c.observations);
                read_something = true;
            }
            Err(e) => {
                first_error.get_or_insert(e);
            }
        }

        match first_error {
            None => self.record(Ok(observations)),
            Some(e) if read_something => {
                let now = self.clock.now();
                self.counters.record_partial(now, &e);
                Ok(observations)
            }
            Some(e) => self.record(Err(e)),
        }
    }

    fn health(&self) -> Health {
        self.counters.health()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::{Target, TestSeconds, UdpMbit};
    use crate::consent::DisruptionEffect;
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

    fn clock() -> Arc<dyn Clock> {
        Arc::new(ManualClock::new(UtcNanos::from_unix_nanos(7)))
    }

    fn nc(runner: ScriptedRunner, root: &PathBuf) -> NetCheck<ScriptedRunner> {
        NetCheck::new(
            Ident::new("netcheck").unwrap(),
            "eth0",
            eth(),
            runner,
            clock(),
        )
        .unwrap()
        .with_net_root(root)
    }

    fn link_down() -> Disruption {
        Disruption::link_down(eth())
    }

    fn cable_cmd() -> crate::runner::CommandLine {
        cable::cable_test_command(&eth(), &link_down(), None).unwrap()
    }

    const STATS: &str = "NIC statistics:\n     rx_packets: 10\n     rx_crc_errors: 0\n";

    #[test]
    fn the_constructor_checks_the_instrument_id() {
        for bad in ["a".repeat(33), "bench/net".to_owned()] {
            let r = NetCheck::new(
                Ident::new(&bad).unwrap(),
                "eth0",
                eth(),
                ScriptedRunner::new(),
                clock(),
            );
            assert!(matches!(r, Err(InstrumentError::InvalidId)), "{bad}");
        }
        assert!(NetCheck::new(
            Ident::new(&"a".repeat(32)).unwrap(),
            "eth0",
            eth(),
            ScriptedRunner::new(),
            clock()
        )
        .is_ok());
    }

    #[test]
    fn identify_checks_the_interface_exists_and_claims_nothing() {
        let root = root("id");
        let mut n = nc(ScriptedRunner::new(), &root);
        let id = n.identify().unwrap();
        assert_eq!(id.kind, InstrumentKind::NetworkCheck);
        assert_eq!(id.endpoint, "eth0");
        assert!(id.claimed.is_none());
        assert!(id.same_instrument(&n.identify().unwrap()));
        // It learned nothing about who the device is: quiet, still Absent.
        let h = n.health();
        assert_eq!((h.ok, h.quiet, h.state), (0, 2, HealthState::Absent));
        let mut gone = NetCheck::new(
            Ident::new("netcheck").unwrap(),
            "nope0",
            Interface::new("nope0").unwrap(),
            ScriptedRunner::new(),
            clock(),
        )
        .unwrap()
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
        let ids: Vec<_> = obs.iter().map(|o| o.source_id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "netcheck/link_speed",
                "netcheck/carrier",
                "netcheck/rx_crc_errors",
                "netcheck/rx_packets"
            ]
        );
        // Only the statistics command ran: no cable test, no iperf, no scan.
        let calls = n.runner().calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].args(), ["-S", "eth0"]);
        assert_eq!(n.health().state, HealthState::Ok);
        // One outcome for the poll, including its first-poll identify.
        assert_eq!((n.health().ok, n.health().quiet), (1, 0));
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
    fn a_partial_poll_serves_what_it_read_and_records_the_first_failure() {
        let root = root("fail");
        let runner = ScriptedRunner::new()
            .expect(
                counters::stats_command(&eth()),
                Ok(RunOutput::failed(71, "boom")),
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
        // The link is readable, so each poll serves it and records partial
        // with the stats failure counted. Partial polls hold Degraded and
        // never walk to Faulted.
        for _ in 0..3 {
            assert_eq!(n.poll().unwrap().len(), 2);
            assert_eq!(n.health().state, HealthState::Degraded);
        }
        let h = n.health();
        assert_eq!((h.rejected, h.timeouts, h.malformed), (1, 1, 1));
        assert_eq!((h.partial, h.ok, h.consecutive_failures), (3, 0, 0));
        assert_eq!(h.state, HealthState::Degraded);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_poll_fails_as_a_whole_only_when_nothing_is_readable() {
        let root = root("nothing");
        let runner = ScriptedRunner::new().expect(
            counters::stats_command(&Interface::new("nope0").unwrap()),
            Err(RunError::Unscripted),
        );
        let mut n = NetCheck::new(
            Ident::new("netcheck").unwrap(),
            "nope0",
            Interface::new("nope0").unwrap(),
            runner,
            clock(),
        )
        .unwrap()
        .with_net_root(&root);
        // First poll: identify fails (interface absent), one error recorded.
        assert!(matches!(n.poll(), Err(InstrumentError::Absent(_))));
        assert_eq!(n.health().link_errors, 1);
        assert_eq!(n.health().state, HealthState::Absent);
        // The interface appears; the next poll identifies again, then serves.
        fs::create_dir_all(root.join("nope0")).unwrap();
        fs::write(root.join("nope0/carrier"), "1\n").unwrap();
        assert_eq!(n.poll().unwrap().len(), 1);
        // The stats tool failed, so the poll was partial.
        assert_eq!(n.health().partial, 1);
        assert_eq!(n.health().state, HealthState::Degraded);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_link_error_makes_the_next_poll_identify_again() {
        let root = root("reidentify");
        let runner = ScriptedRunner::new()
            .expect(counters::stats_command(&eth()), Ok(RunOutput::ok(STATS)))
            .expect(counters::stats_command(&eth()), Err(RunError::Unscripted))
            .expect(counters::stats_command(&eth()), Ok(RunOutput::ok(STATS)));
        let mut n = nc(runner, &root);
        n.poll().unwrap();
        assert!(n.identified);
        assert_eq!(n.health().ok, 1);
        // Interface goes away: link and stats both fail.
        let moved = root.with_extension("gone");
        fs::rename(root.join("eth0"), &moved).unwrap();
        assert!(n.poll().is_err());
        assert!(!n.identified);
        // While it is gone, the next poll fails at the identify step: one
        // error, and the stats tool is not run.
        assert!(matches!(n.poll(), Err(InstrumentError::Absent(_))));
        assert_eq!(n.runner().calls().len(), 2);
        assert_eq!(n.health().consecutive_failures, 2);
        fs::rename(&moved, root.join("eth0")).unwrap();
        // Back again: identify runs first, then the poll. One outcome.
        n.poll().unwrap();
        assert!(n.identified);
        assert_eq!(n.health().ok, 2);
        assert_eq!(n.health().state, HealthState::Ok);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_missing_tool_is_unsupported_and_the_link_is_still_served() {
        let root = root("notool");
        let runner = ScriptedRunner::new().expect(
            counters::stats_command(&eth()),
            Err(RunError::NotAllowed("ethtool")),
        );
        let mut n = nc(runner, &root);
        assert_eq!(n.poll().unwrap().len(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn active_checks_run_only_when_called_with_consent() {
        let root = root("active");
        let wlan = Interface::new("wlan1").unwrap();
        let req = IperfRequest::tcp(
            Target::new("192.0.2.5").unwrap(),
            TestSeconds::new(5).unwrap(),
        )
        .with_tcp_limit(UdpMbit::new(100).unwrap());
        let traffic = || {
            Disruption::traffic(
                Target::new("192.0.2.5").unwrap(),
                UdpMbit::new(100).unwrap(),
                TestSeconds::new(5).unwrap(),
            )
        };
        let radio = || Disruption::radio_transmit(wlan.clone());
        let runner = ScriptedRunner::new()
            .expect(
                cable_cmd(),
                Ok(RunOutput::ok(
                    r#"[{"pair":"Pair A","code":"Open Circuit"},{"pair":"Pair A","length":2.5}]"#,
                )),
            )
            .expect(
                req.command(&traffic()).unwrap(),
                Ok(RunOutput::ok(
                    r#"{"end":{"sum_received":{"bits_per_second":941e6}}}"#,
                )),
            )
            .expect(
                wifi::scan_command(&wlan, ScanMode::CachedDump, None).unwrap(),
                Ok(RunOutput::ok(
                    "BSS 02:00:5e:00:00:01\n\tfreq: 2412\n\tsignal: -40.00 dBm\n",
                )),
            )
            .expect(
                wifi::scan_command(&wlan, ScanMode::Active, Some(&radio())).unwrap(),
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
        let c = n.cable_test(link_down()).unwrap();
        assert!(matches!(c.outcome, CableTestOutcome::Completed(_)));
        assert_eq!(c.observations.len(), 1);
        assert_eq!(
            c.observations[0].source_id.as_str(),
            "netcheck/cable_pair_a"
        );
        let i = n.iperf(&req, traffic()).unwrap();
        assert_eq!(i.observations.len(), 1);
        let w = n.wifi_survey(&wlan, ScanMode::CachedDump, None).unwrap();
        assert_eq!(w.observations.len(), 2);
        let w = n
            .wifi_survey(&wlan, ScanMode::Active, Some(radio()))
            .unwrap();
        assert_eq!(w.observations.len(), 2);
        let caps = n.wifi_capabilities().unwrap();
        assert_eq!(caps.wiphys[0].monitor(), wifi::MonitorSupport::Supported);
        assert!(n.runner().is_finished());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn regression_323_acting_calls_are_refused_without_matching_consent() {
        let root = root("refused");
        let wlan = Interface::new("wlan1").unwrap();
        let req = IperfRequest::tcp(
            Target::new("192.0.2.5").unwrap(),
            TestSeconds::new(5).unwrap(),
        )
        .with_tcp_limit(UdpMbit::new(100).unwrap());
        let mut n = nc(ScriptedRunner::new(), &root);

        // Cable test: another interface, another effect.
        for consent in [
            Disruption::link_down(Interface::new("eth1").unwrap()),
            Disruption::radio_transmit(eth()),
        ] {
            assert!(matches!(
                n.cable_test(consent),
                Err(InstrumentError::Unsupported(_))
            ));
        }
        // iperf: another target, too long, no rate cap, TCP with no limit, wrong effect.
        let t = |target: &str, mbit: u16, secs: u16| {
            Disruption::traffic(
                Target::new(target).unwrap(),
                UdpMbit::new(mbit).unwrap(),
                TestSeconds::new(secs).unwrap(),
            )
        };
        for consent in [
            t("192.0.2.6", 100, 5),
            t("192.0.2.5", 100, 4),
            t("192.0.2.5", 99, 5),
            Disruption::link_down(eth()),
        ] {
            assert!(matches!(
                n.iperf(&req, consent),
                Err(InstrumentError::Unsupported(_))
            ));
        }
        let unlimited = IperfRequest::tcp(
            Target::new("192.0.2.5").unwrap(),
            TestSeconds::new(5).unwrap(),
        );
        assert!(matches!(
            n.iperf(&unlimited, t("192.0.2.5", 1000, 60)),
            Err(InstrumentError::Unsupported(_))
        ));
        // Wi-Fi: no consent, another interface, wrong effect. A passive scan
        // is covered by the same rule.
        for mode in [ScanMode::Passive, ScanMode::Active] {
            for consent in [
                None,
                Some(Disruption::radio_transmit(Interface::new("wlan0").unwrap())),
                Some(Disruption::link_down(wlan.clone())),
            ] {
                assert!(matches!(
                    n.wifi_survey(&wlan, mode, consent),
                    Err(InstrumentError::Unsupported(_))
                ));
            }
        }
        // Nothing reached the runner, and no refusal counted against health.
        assert!(n.runner().calls().is_empty());
        let h = n.health();
        assert_eq!((h.ok, h.consecutive_failures), (0, 0));
        assert_eq!(h.state, HealthState::Absent);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn regression_323_the_management_link_is_not_dropped_by_accident() {
        let root = root("mgmt");
        let runner = ScriptedRunner::new().expect(
            cable_cmd(),
            Ok(RunOutput::ok(r#"[{"pair":"Pair A","code":"OK"}]"#)),
        );
        let mut n = nc(runner, &root).with_management_interface(eth());
        assert!(matches!(
            n.cable_test(link_down()),
            Err(InstrumentError::Unsupported(_))
        ));
        assert!(n.runner().calls().is_empty());
        // The explicit consent runs it.
        let explicit = Disruption::link_down_on_management_link(eth());
        assert_eq!(explicit.effect(), DisruptionEffect::LinkDown);
        n.cable_test(explicit).unwrap();
        assert!(n.runner().is_finished());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn typed_unsupported_outcomes_pass_through_without_counting_as_failures() {
        let root = root("unsup");
        let runner = ScriptedRunner::new().expect(
            cable_cmd(),
            Ok(RunOutput::failed(
                75,
                "netlink error: Operation not supported",
            )),
        );
        let mut n = nc(runner, &root);
        let c = n.cable_test(link_down()).unwrap();
        assert_eq!(c.outcome, CableTestOutcome::Unsupported);
        assert!(c.observations.is_empty());
        assert_eq!(n.health().state, HealthState::Ok);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_host_can_override_the_stated_uncertainty() {
        let root = root("uncertainty");
        let runner =
            ScriptedRunner::new().expect(counters::stats_command(&eth()), Ok(RunOutput::ok(STATS)));
        let mut n = nc(runner, &root).with_uncertainty_ns(123);
        for o in n.poll().unwrap() {
            assert!(matches!(
                o.timestamp_quality,
                sawbones_reading::TimestampQuality::HostReceive {
                    uncertainty_ns: 123
                }
            ));
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn long_counter_names_are_counted_as_skipped() {
        let root = root("skipped");
        let long = format!("rx_{}_errors", "a".repeat(40));
        let text = format!("NIC statistics:\n     rx_packets: 1\n     {long}: 2\n");
        let runner = ScriptedRunner::new().expect(
            counters::stats_command(&eth()),
            Ok(RunOutput::ok(text.clone())),
        );
        let mut n = nc(runner, &root);
        // `ethtool -S` names longer than 32 bytes are lines the typed parser
        // already skips; a 32-byte name is the one that needs the channel rule.
        let _ = n.poll().unwrap();
        let name32 = format!("rx_{}_errors", "a".repeat(32 - "rx__errors".len()));
        let text = format!("NIC statistics:\n     rx_packets: 1\n     {name32}: 2\n");
        let runner =
            ScriptedRunner::new().expect(counters::stats_command(&eth()), Ok(RunOutput::ok(text)));
        let mut n = nc(runner, &root);
        let got = n.stats().unwrap();
        assert_eq!(got.skipped, 1);
        assert_eq!(got.observations.len(), 1);
        assert_eq!(n.skipped_total(), 1);
        fs::remove_dir_all(root).unwrap();
    }
}
