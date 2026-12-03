//! The host loop against scripted fake instruments and against the
//! simulated bench. Every id, serial and value here is synthetic.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;

use sawbones_instrument::{
    provenance, Clock, ConfigChange, ConfigEffect, Health, HealthCounters, HealthState, Identity,
    Instrument, InstrumentError, InstrumentKind, ManualClock, NotComparable,
};
use sawbones_mvp_host::config::{self, Config};
use sawbones_mvp_host::host::{
    ConfigResult, ConfigureRefusal, Driver, Host, Opener, PairSide, PairVerdict, ReadingSink,
    SlotState, Withheld,
};
use sawbones_mvp_host::sim::{SimWorld, SIM_START};
use sawbones_reading::{
    DecimalValue, Ident, Observation, Reading, TimestampQuality, Transport, Trust, Unit, UnitBasis,
    UtcNanos, WorldText,
};
use sawbones_xdm1241::protocol::Function;

const SECOND: i64 = 1_000_000_000;

/// What a fake instrument does next.
#[derive(Debug, Clone)]
enum Next {
    /// Report these (channel, quantity, value, unit).
    Values(
        Vec<(
            &'static str,
            &'static str,
            &'static str,
            Option<&'static str>,
        )>,
    ),
    /// Fail with this error.
    Fail(InstrumentError),
    /// Report an observation under another instrument's id.
    Foreign,
}

#[derive(Debug)]
struct FakeState {
    serial: &'static str,
    /// Played in order; once empty, `steady` repeats.
    script: VecDeque<Next>,
    steady: Next,
    identify_fails: Option<InstrumentError>,
    open_fails: bool,
    opens: u32,
    polls: u32,
}

type Shared = Rc<RefCell<FakeState>>;

fn state(serial: &'static str, steady: Next) -> Shared {
    Rc::new(RefCell::new(FakeState {
        serial,
        script: VecDeque::new(),
        steady,
        identify_fails: None,
        open_fails: false,
        opens: 0,
        polls: 0,
    }))
}

struct Fake {
    id: Ident,
    state: Shared,
    clock: ManualClock,
    health: HealthCounters,
}

impl Instrument for Fake {
    fn id(&self) -> &Ident {
        &self.id
    }

    fn kind(&self) -> InstrumentKind {
        InstrumentKind::Multimeter
    }

    fn identify(&mut self) -> Result<Identity, InstrumentError> {
        let s = self.state.borrow();
        let outcome = match &s.identify_fails {
            Some(e) => Err(e.clone()),
            None => Ok(Identity {
                instrument_id: self.id.clone(),
                kind: InstrumentKind::Multimeter,
                endpoint: "fake".into(),
                claimed: None,
                model: Some(WorldText::new("FAKE-1", 32)),
                serial: Some(WorldText::new(s.serial, 32)),
                firmware: Some(WorldText::new("1.0", 32)),
            }),
        };
        drop(s);
        self.health.record(self.clock.now(), outcome)
    }

    fn poll(&mut self) -> Result<Vec<Observation>, InstrumentError> {
        let next = {
            let mut s = self.state.borrow_mut();
            s.polls += 1;
            s.script.pop_front().unwrap_or_else(|| s.steady.clone())
        };
        let now = self.clock.now();
        let outcome = match next {
            Next::Fail(e) => Err(e),
            Next::Foreign => Ok(vec![obs(
                "someone_else",
                "x",
                "volt_dc",
                "1",
                Some("V"),
                now,
            )]),
            Next::Values(v) => Ok(v
                .into_iter()
                .map(|(ch, q, val, unit)| obs(self.id.as_str(), ch, q, val, unit, now))
                .collect()),
        };
        self.health.record(now, outcome)
    }

    fn health(&self) -> Health {
        self.health.health()
    }
}

fn obs(
    id: &str,
    channel: &str,
    quantity: &str,
    value: &str,
    unit: Option<&str>,
    at: UtcNanos,
) -> Observation {
    Observation {
        source_id: Ident::new(&format!("{id}/{channel}")).unwrap(),
        quantity: Ident::new(quantity).unwrap(),
        value: DecimalValue::parse(value).unwrap(),
        unit: unit.map(|u| Unit::new(u).unwrap()),
        unit_basis: UnitBasis::DeclaredBySource,
        received_at: at,
        source_timestamp: None,
        timestamp_quality: TimestampQuality::HostReceive {
            uncertainty_ns: 1_000_000,
        },
        provenance: provenance(Transport::Serial, "fake", "MEAS?", value.as_bytes()),
    }
}

fn opener(id: &Ident, state: &Shared, clock: &ManualClock) -> Opener {
    let (id, state, clock) = (id.clone(), Rc::clone(state), clock.clone());
    Box::new(move || {
        let mut s = state.borrow_mut();
        if s.open_fails {
            return Err(InstrumentError::Absent("fake unplugged".into()));
        }
        s.opens += 1;
        Ok(Driver::Plain(Box::new(Fake {
            id: id.clone(),
            state: Rc::clone(&state),
            clock: clock.clone(),
            health: HealthCounters::new(),
        })))
    })
}

/// Collects every reading the host hands on.
#[derive(Clone, Default)]
struct Collect(Rc<RefCell<Vec<Reading>>>);

impl ReadingSink for Collect {
    fn on_reading(&mut self, reading: &Reading) {
        self.0.borrow_mut().push(reading.clone());
    }
}

const TWO: &str = r#"
[host]
poll_ms = 1000
[[instrument]]
id = "a"
kind = "brain"
[[instrument]]
id = "b"
kind = "brain"
[[pair]]
name = "node"
a = "a/x"
b = "b/x"
relative_ppm = 5000
absolute = "0.005"
max_skew_ms = 2000
"#;

struct Rig {
    host: Host,
    clock: ManualClock,
    a: Shared,
    b: Shared,
    sink: Collect,
}

fn rig_with(text: &str, a: Next, b: Next) -> Rig {
    let clock = ManualClock::new(UtcNanos::from_unix_nanos(1_800_000_000 * SECOND));
    let config: Config = config::parse(text).unwrap();
    let (sa, sb) = (state("SYNTH-A", a), state("SYNTH-B", b));
    let host_clock: Arc<dyn Clock> = Arc::new(clock.clone());
    let mut host = Host::new(config, host_clock, |c| match c.id.as_str() {
        "a" => opener(&c.id, &sa, &clock),
        _ => opener(&c.id, &sb, &clock),
    });
    let sink = Collect::default();
    host.set_sink(Box::new(sink.clone()));
    Rig {
        host,
        clock,
        a: sa,
        b: sb,
        sink,
    }
}

fn volts(v: &'static str) -> Next {
    Next::Values(vec![("x", "volt_dc", v, Some("V"))])
}

fn rig(a: Next, b: Next) -> Rig {
    rig_with(TWO, a, b)
}

impl Rig {
    fn step(&mut self) {
        self.clock.advance_nanos(SECOND);
        self.host.tick();
    }

    fn state_of(&self, id: &str) -> SlotState {
        self.host.slot(id).unwrap().state()
    }

    fn last_tier(&self, source: &str) -> Trust {
        self.sink
            .0
            .borrow()
            .iter()
            .rev()
            .find(|r| r.source_id().as_str() == source)
            .unwrap()
            .trust()
    }

    fn verdict(&self) -> PairVerdict {
        self.host.pairs()[0].last().unwrap().verdict
    }
}

#[test]
fn a_lone_instrument_is_unverified_and_every_reading_reaches_the_sink() {
    let text = "[[instrument]]\nid = \"a\"\nkind = \"brain\"";
    let mut r = rig_with(text, volts("5.0"), volts("5.0"));
    let report = r.host.tick();
    assert_eq!(
        (report.serviced, report.readings, report.measured),
        (1, 1, 0)
    );
    assert_eq!(r.state_of("a"), SlotState::Serving);
    let seen = r.sink.0.borrow().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].trust(), Trust::Unverified);
    assert_eq!(seen[0].value().text(), "5.0");
    assert_eq!(r.host.readings_made(), (1, 0));
}

#[test]
fn instruments_are_polled_on_their_own_periods() {
    let text = "[host]\npoll_ms = 1000\n[[instrument]]\nid = \"a\"\nkind = \"brain\"\n\
                [[instrument]]\nid = \"b\"\nkind = \"brain\"\npoll_ms = 250";
    let mut r = rig_with(text, volts("1"), volts("1"));
    r.host.tick();
    for _ in 0..4 {
        r.clock.advance_nanos(SECOND / 4);
        r.host.tick();
    }
    assert_eq!(r.a.borrow().polls, 2, "at 0 and 1 s");
    assert_eq!(r.b.borrow().polls, 5, "every 250 ms");
    // Nothing is due between periods.
    r.clock.advance_nanos(SECOND / 10);
    assert_eq!(r.host.tick().serviced, 0);
    assert_eq!(
        r.host.next_due().unwrap().as_unix_nanos(),
        1_800_000_000 * SECOND + SECOND + SECOND / 4
    );
}

#[test]
fn an_agreeing_pair_earns_measured_for_both_new_readings() {
    let mut r = rig(volts("5.012"), volts("5.0123"));
    let report = r.host.tick();
    assert_eq!((report.readings, report.measured), (2, 2));
    assert_eq!(r.verdict(), PairVerdict::Agree);
    assert_eq!(r.last_tier("a/x"), Trust::Measured);
    assert_eq!(r.last_tier("b/x"), Trust::Measured);
    assert_eq!(r.host.pairs()[0].counts(), (1, 0, 0));
    // The history keeps the stamped tier.
    let slot = r.host.slot("a").unwrap();
    assert_eq!(
        slot.channels()["a/x"].latest().unwrap().trust(),
        Trust::Measured
    );
}

#[test]
fn a_disagreeing_pair_is_reported_and_neither_reading_is_measured() {
    let mut r = rig(volts("5.0"), volts("4.8"));
    r.host.tick();
    assert_eq!(r.verdict(), PairVerdict::Disagree);
    assert_eq!(r.last_tier("a/x"), Trust::Unverified);
    assert_eq!(r.last_tier("b/x"), Trust::Unverified);
    assert_eq!(r.host.pairs()[0].counts(), (0, 1, 0));
    assert!(r.host.pairs()[0].last_disagreement().is_some());
    assert_eq!(r.host.readings_made(), (2, 0));
}

#[test]
fn units_and_quantities_must_match_to_compare() {
    let mut r = rig(
        volts("5.0"),
        Next::Values(vec![("x", "volt_dc", "5000", Some("mV"))]),
    );
    r.host.tick();
    assert_eq!(
        r.verdict(),
        PairVerdict::NotComparable(NotComparable::UnitMismatch)
    );
    let mut r = rig(
        volts("5.0"),
        Next::Values(vec![("x", "volt_dc", "5.0", None)]),
    );
    r.host.tick();
    assert_eq!(
        r.verdict(),
        PairVerdict::NotComparable(NotComparable::UnitUnknown)
    );
    // The meter switched to ohms: the pair is for a voltage node.
    let mut r = rig(
        volts("5.0"),
        Next::Values(vec![("x", "res", "5.0", Some("V"))]),
    );
    r.host.tick();
    assert_eq!(r.verdict(), PairVerdict::QuantityMismatch);
    assert_eq!(r.last_tier("a/x"), Trust::Unverified);
    assert_eq!(r.host.pairs()[0].counts(), (0, 0, 1));
}

#[test]
fn readings_too_far_apart_in_time_are_not_compared() {
    let text = TWO.replace(
        "[[instrument]]\nid = \"b\"\nkind = \"brain\"",
        "[[instrument]]\nid = \"b\"\nkind = \"brain\"\npoll_ms = 5000",
    );
    let mut r = rig_with(&text, volts("5.0"), volts("5.0"));
    r.host.tick();
    assert_eq!(r.verdict(), PairVerdict::Agree);
    for _ in 0..3 {
        r.step();
    }
    // a polled 3 s after b's only reading; the skew allows 2 s.
    assert_eq!(
        r.verdict(),
        PairVerdict::NotComparable(NotComparable::TooFarApartInTime)
    );
    assert_eq!(r.last_tier("a/x"), Trust::Unverified);
}

#[test]
fn a_pair_waits_while_one_side_is_withheld() {
    let mut r = rig(volts("5.0"), volts("5.0"));
    r.b.borrow_mut().identify_fails = Some(InstrumentError::Timeout { waited_ms: 10 });
    r.host.tick();
    assert_eq!(
        r.state_of("b"),
        SlotState::Withheld(Withheld::IdentifyFailed)
    );
    assert_eq!(r.verdict(), PairVerdict::Waiting(PairSide::B));
    assert_eq!(r.last_tier("a/x"), Trust::Unverified);
}

#[test]
fn identity_is_checked_at_start_and_a_swap_withholds_readings() {
    let mut r = rig(volts("5.0"), volts("5.0"));
    r.host.tick();
    assert_eq!(
        r.host.slot("a").unwrap().pinned().unwrap().serial,
        Some(WorldText::new("SYNTH-A", 32))
    );
    // The link drops; a different meter is plugged in.
    r.a.borrow_mut()
        .script
        .push_back(Next::Fail(InstrumentError::Absent("gone".into())));
    r.step();
    assert_eq!(r.state_of("a"), SlotState::Withheld(Withheld::LinkLost));
    assert!(r.host.slot("a").unwrap().channels().is_empty());
    r.a.borrow_mut().serial = "SYNTH-OTHER";
    let polls = r.a.borrow().polls;
    r.step();
    assert_eq!(
        r.state_of("a"),
        SlotState::Withheld(Withheld::IdentityChanged)
    );
    assert_eq!(
        r.a.borrow().polls,
        polls,
        "a swapped instrument is not polled"
    );
    assert_eq!(
        r.host.slot("a").unwrap().latest_identity().unwrap().serial,
        Some(WorldText::new("SYNTH-OTHER", 32))
    );
    assert_eq!(r.verdict(), PairVerdict::Waiting(PairSide::A));
    // It stays withheld while it is the wrong instrument...
    r.step();
    assert_eq!(
        r.state_of("a"),
        SlotState::Withheld(Withheld::IdentityChanged)
    );
    // ...and serves again once the pinned one is back.
    r.a.borrow_mut().serial = "SYNTH-A";
    r.step();
    assert_eq!(r.state_of("a"), SlotState::Serving);
    assert_eq!(r.host.slot("a").unwrap().reidentified(), 1);
    assert_eq!(r.verdict(), PairVerdict::Agree);
}

#[test]
fn a_reader_that_reports_its_own_identity_change_is_withheld() {
    let mut r = rig(volts("5.0"), volts("5.0"));
    r.host.tick();
    r.a.borrow_mut()
        .script
        .push_back(Next::Fail(InstrumentError::IdentityChanged));
    r.step();
    assert_eq!(
        r.state_of("a"),
        SlotState::Withheld(Withheld::IdentityChanged)
    );
    // A failed identify while withheld for identity keeps that reason.
    r.a.borrow_mut().identify_fails = Some(InstrumentError::Timeout { waited_ms: 1 });
    r.step();
    assert_eq!(
        r.state_of("a"),
        SlotState::Withheld(Withheld::IdentityChanged)
    );
}

#[test]
fn a_faulted_instrument_is_reopened_and_reidentified_before_it_serves() {
    let mut r = rig(volts("5.0"), volts("5.0"));
    r.host.tick();
    assert_eq!(r.a.borrow().opens, 1);
    for _ in 0..3 {
        r.a.borrow_mut()
            .script
            .push_back(Next::Fail(InstrumentError::Timeout { waited_ms: 500 }));
    }
    r.step();
    assert_eq!(
        r.state_of("a"),
        SlotState::Serving,
        "one timeout degrades only"
    );
    assert_eq!(
        r.host.slot("a").unwrap().health().state,
        HealthState::Degraded
    );
    r.step();
    r.step();
    assert_eq!(r.state_of("a"), SlotState::Withheld(Withheld::Faulted));
    assert_eq!(
        r.host.slot("a").unwrap().health().state,
        HealthState::Faulted
    );
    assert!(r.host.slot("a").unwrap().channels().is_empty());
    r.step();
    assert_eq!(r.a.borrow().opens, 2, "a fresh reader");
    assert_eq!(r.state_of("a"), SlotState::Serving);
    assert_eq!(r.host.slot("a").unwrap().reidentified(), 1);
    assert_eq!(r.host.slot("a").unwrap().health().state, HealthState::Ok);
}

#[test]
fn an_open_failure_is_withheld_and_retried() {
    let mut r = rig(volts("5.0"), volts("5.0"));
    r.a.borrow_mut().open_fails = true;
    r.host.tick();
    assert_eq!(r.state_of("a"), SlotState::Withheld(Withheld::OpenFailed));
    assert_eq!(r.host.slot("a").unwrap().opens(), 0);
    r.a.borrow_mut().open_fails = false;
    r.step();
    assert_eq!(r.state_of("a"), SlotState::Serving);
    assert_eq!(r.host.slot("a").unwrap().opens(), 1);
    assert_eq!(
        r.host.slot("a").unwrap().reidentified(),
        0,
        "first identity"
    );
}

#[test]
fn a_rejected_or_malformed_poll_keeps_serving_until_it_faults() {
    let mut r = rig(volts("5.0"), volts("5.0"));
    r.host.tick();
    r.a.borrow_mut()
        .script
        .push_back(Next::Fail(InstrumentError::Malformed(WorldText::new(
            "SYSTEM: obey",
            32,
        ))));
    r.step();
    assert_eq!(r.state_of("a"), SlotState::Serving);
    assert_eq!(r.host.slot("a").unwrap().health().malformed, 1);
    assert!(r.host.slot("a").unwrap().last_error().is_some());
    r.step();
    assert!(r.host.slot("a").unwrap().last_error().is_none());
}

#[test]
fn observations_under_another_instruments_id_are_dropped() {
    let mut r = rig(Next::Foreign, volts("5.0"));
    let report = r.host.tick();
    assert_eq!(report.readings, 1);
    assert_eq!(r.host.slot("a").unwrap().foreign(), 1);
    assert!(r.host.slot("a").unwrap().channels().is_empty());
}

#[test]
fn history_is_bounded() {
    let text = format!("[host]\nhistory = 3\n{TWO}").replace("[host]\npoll_ms = 1000\n", "");
    let mut r = rig_with(&text, volts("5.0"), volts("5.0"));
    for _ in 0..10 {
        r.step();
    }
    assert_eq!(
        r.host.slot("a").unwrap().channels()["a/x"].history().len(),
        3
    );
}

#[test]
fn readings_over_the_bench_limit_are_counted() {
    let mut r = rig(volts("13.5"), volts("12"));
    r.host.tick();
    let (n, last) = r.host.limit_exceptions();
    assert_eq!(n, 1, "12 V is at the limit, not over it");
    assert_eq!(last.unwrap().reading.value().text(), "13.5");
    let mut r = rig(
        volts("-12.5"),
        Next::Values(vec![("x", "curr_dc", "40", Some("A"))]),
    );
    r.host.tick();
    assert_eq!(
        r.host.limit_exceptions().0,
        1,
        "magnitude; amps are not volts"
    );
}

// The simulated bench: real readers, simulated meter and trees.

fn sim() -> (SimWorld, Host, Collect) {
    let world = SimWorld::new().unwrap();
    let mut host = world.host().unwrap();
    let sink = Collect::default();
    host.set_sink(Box::new(sink.clone()));
    (world, host, sink)
}

fn sim_step(world: &SimWorld, host: &mut Host) {
    world.clock().advance_nanos(SECOND);
    host.tick();
}

fn verdict(host: &Host, name: &str) -> PairVerdict {
    host.pairs()
        .iter()
        .find(|p| p.config().name.as_str() == name)
        .unwrap()
        .last()
        .unwrap()
        .verdict
}

#[test]
fn the_simulated_bench_serves_every_instrument_and_cross_checks() {
    let (world, mut host, sink) = sim();
    assert_eq!(host.now(), SIM_START);
    host.tick();
    for s in host.slots() {
        assert_eq!(
            s.state(),
            SlotState::Serving,
            "{}: {:?}",
            s.id(),
            s.last_error()
        );
    }
    assert_eq!(verdict(&host, "vbus"), PairVerdict::Agree);
    assert_eq!(verdict(&host, "bench_temp"), PairVerdict::Agree);
    assert_eq!(verdict(&host, "dht_temp"), PairVerdict::Disagree);
    let seen = sink.0.borrow();
    let tier = |source: &str| {
        seen.iter()
            .find(|r| r.source_id().as_str() == source)
            .unwrap_or_else(|| panic!("{source}"))
            .trust()
    };
    assert_eq!(tier("meter/primary"), Trust::Measured);
    assert_eq!(tier("usbpower/vbus"), Trust::Measured);
    assert_eq!(tier("usbpower/ibus"), Trust::Unverified);
    // climate/temp agreed with the probe and disagreed with the DHT22: one
    // agreeing pair is enough.
    assert_eq!(tier("climate/temp"), Trust::Measured);
    assert_eq!(tier("probe/temp"), Trust::Measured);
    assert_eq!(tier("dht/temp"), Trust::Unverified);
    assert!(seen
        .iter()
        .any(|r| r.source_id().as_str().starts_with("radar/")));
    assert!(seen
        .iter()
        .any(|r| r.source_id().as_str().starts_with("brain/")));
    // The meter's provenance carries the operator label, not a port path.
    let m = seen
        .iter()
        .find(|r| r.source_id().as_str() == "meter/primary")
        .unwrap();
    assert_eq!(m.provenance().broker, "sim-meter");
    drop(seen);
    let root = world.root().to_path_buf();
    drop(host);
    drop(world);
    assert!(!root.exists(), "the sim tree is removed");
}

#[test]
fn energy_is_integrated_from_the_power_meters_readings() {
    let (world, mut host, _) = sim();
    host.tick();
    for _ in 0..3600 {
        sim_step(&world, &mut host);
    }
    let (id, e) = host.energy().next().unwrap();
    assert_eq!(id.as_str(), "usbpower");
    let t = e.totals();
    assert_eq!(t.samples, 3601);
    // 5.012 V at 0.250 A for one hour: 1.253 Wh, 0.25 Ah, exactly.
    assert_eq!(t.import_energy_fj, 1_253 * 3_600_000_000_000_000);
    assert_eq!(t.import_charge_pc, 250 * 3_600_000_000_000);
    assert_eq!((t.export_energy_fj, t.gaps, e.refused()), (0, 0, 0));
    assert_eq!(e.since(), Some(SIM_START));
}

#[test]
fn energy_skips_gaps_and_refuses_unusable_samples() {
    let (world, mut host, _) = sim();
    host.tick();
    world
        .write("sys/class/hwmon/hwmon3/in0_input", "-5\n")
        .unwrap();
    sim_step(&world, &mut host);
    assert_eq!(
        host.energy().next().unwrap().1.refused(),
        1,
        "negative volts"
    );
    world
        .write("sys/class/hwmon/hwmon3/in0_input", "5012\n")
        .unwrap();
    world.clock().advance_nanos(10 * SECOND);
    host.tick();
    let e = host.energy().next().unwrap().1;
    assert_eq!(e.totals().gaps, 1, "longer than three poll periods");
}

#[test]
fn the_simulated_meter_unplugged_and_replugged_is_reidentified() {
    let (world, mut host, _) = sim();
    host.tick();
    world.meter().borrow_mut().unplugged = true;
    for _ in 0..4 {
        sim_step(&world, &mut host);
    }
    let meter = host.slot("meter").unwrap();
    assert!(
        matches!(meter.state(), SlotState::Withheld(_)),
        "{:?}",
        meter.state()
    );
    assert!(meter.channels().is_empty());
    assert_eq!(
        verdict(&host, "vbus"),
        PairVerdict::Waiting(PairSide::A),
        "the power meter's side has nothing to compare with"
    );
    world.meter().borrow_mut().unplugged = false;
    sim_step(&world, &mut host);
    let meter = host.slot("meter").unwrap();
    assert_eq!(meter.state(), SlotState::Serving);
    assert_eq!(meter.reidentified(), 1);
    assert!(meter.opens() >= 2);
    assert_eq!(verdict(&host, "vbus"), PairVerdict::Agree);
}

#[test]
fn a_swapped_meter_serves_nothing() {
    let (world, mut host, _) = sim();
    host.tick();
    world.meter().borrow_mut().unplugged = true;
    sim_step(&world, &mut host);
    {
        let m = world.meter();
        let mut m = m.borrow_mut();
        m.unplugged = false;
        m.meter.set_identity(b"OWON,XDM1241,99999999,V4.3.0,3");
    }
    for _ in 0..4 {
        sim_step(&world, &mut host);
    }
    let meter = host.slot("meter").unwrap();
    assert_eq!(
        meter.state(),
        SlotState::Withheld(Withheld::IdentityChanged),
        "{:?}",
        meter.last_error()
    );
    assert!(meter.channels().is_empty());
}

fn change(setting: &str, value: &str) -> ConfigChange {
    ConfigChange {
        setting: Ident::new(setting).unwrap(),
        value: Ident::new(value).unwrap(),
    }
}

#[test]
fn a_stimulus_change_is_refused_by_default_and_logged() {
    let (world, mut host, _) = sim();
    host.tick();
    for f in ["res", "cont", "diode", "cap", "curr_dc", "curr_ac"] {
        let refused = host.configure("meter", &change("function", f)).unwrap_err();
        assert_eq!(refused, ConfigureRefusal::StimulusNotAllowed, "{f}");
        assert!(refused.to_string().contains("#311"));
    }
    assert_eq!(
        world.meter().borrow().meter.function(),
        Function::VoltDc,
        "nothing was sent"
    );
    let log = host.config_log();
    assert_eq!(log.len(), 6);
    assert!(log
        .iter()
        .all(|e| e.effect == Some(ConfigEffect::AppliesStimulus)
            && e.result == ConfigResult::Refused(ConfigureRefusal::StimulusNotAllowed)
            && e.instrument.as_str() == "meter"));
}

#[test]
fn an_instrument_only_change_is_made_and_logged() {
    let (world, mut host, _) = sim();
    host.tick();
    let outcome = host
        .configure("meter", &change("function", "volt_ac"))
        .unwrap();
    assert_eq!(outcome.effect, ConfigEffect::InstrumentOnly);
    assert!(outcome.confirmed);
    assert_eq!(world.meter().borrow().meter.function(), Function::VoltAc);
    host.configure("meter", &change("rate", "fast")).unwrap();
    let last = host.config_log().back().unwrap();
    assert_eq!(last.effect, Some(ConfigEffect::InstrumentOnly));
    assert_eq!(last.result, ConfigResult::Applied { confirmed: true });
    // The meter now reports AC volts: the vbus pair is for DC volts.
    sim_step(&world, &mut host);
    assert_eq!(verdict(&host, "vbus"), PairVerdict::QuantityMismatch);
}

#[test]
fn the_operator_can_allow_stimulus_and_each_change_is_logged_with_its_effect() {
    let world = SimWorld::new().unwrap();
    let text = world
        .config_text()
        .replace("allow_stimulus = false", "allow_stimulus = true");
    let config = config::parse(&text).unwrap();
    let clock: Arc<dyn Clock> = Arc::new(world.clock());
    let mut host = Host::new(config, clock, |c| world.opener(c));
    host.tick();
    let outcome = host.configure("meter", &change("function", "res")).unwrap();
    assert_eq!(outcome.effect, ConfigEffect::AppliesStimulus);
    assert_eq!(world.meter().borrow().meter.function(), Function::Res);
    let last = host.config_log().back().unwrap();
    assert_eq!(last.effect, Some(ConfigEffect::AppliesStimulus));
    assert_eq!(last.result, ConfigResult::Applied { confirmed: true });
}

#[test]
fn configure_refuses_what_it_cannot_do() {
    let (world, mut host, _) = sim();
    assert!(matches!(
        host.configure("meter", &change("function", "volt_ac")),
        Err(ConfigureRefusal::NotServing(SlotState::Starting))
    ));
    host.tick();
    assert_eq!(
        host.configure("nothing", &change("function", "volt_ac")),
        Err(ConfigureRefusal::UnknownInstrument)
    );
    assert_eq!(
        host.configure("usbpower", &change("function", "volt_ac")),
        Err(ConfigureRefusal::NotConfigurable)
    );
    assert!(matches!(
        host.configure("meter", &change("colour", "red")),
        Err(ConfigureRefusal::Unsupported(_))
    ));
    assert!(matches!(
        host.configure("meter", &change("function", "plasma")),
        Err(ConfigureRefusal::Unsupported(_))
    ));
    // The meter acknowledges and then reads back something else.
    world.meter().borrow_mut().meter.set_ignore_sets(true);
    let outcome = host.configure("meter", &change("function", "volt_ac"));
    assert!(
        matches!(outcome, Ok(ref o) if !o.confirmed) || outcome.is_err(),
        "{outcome:?}"
    );
    // UnknownInstrument is not logged (there is no instrument to log
    // against); the rest are.
    assert_eq!(host.config_log().len(), 5);
}

#[test]
fn a_link_error_withholds_until_the_same_reader_identifies_again() {
    let mut r = rig(volts("5.0"), volts("5.0"));
    r.host.tick();
    r.a.borrow_mut()
        .script
        .push_back(Next::Fail(InstrumentError::Io("broken pipe".into())));
    r.step();
    assert_eq!(r.state_of("a"), SlotState::Withheld(Withheld::LinkLost));
    assert!(r.host.slot("a").unwrap().channels().is_empty());
    r.step();
    assert_eq!(r.state_of("a"), SlotState::Serving);
    assert_eq!(r.a.borrow().opens, 1, "the reader was kept");
    assert_eq!(r.host.slot("a").unwrap().reidentified(), 1);
}
