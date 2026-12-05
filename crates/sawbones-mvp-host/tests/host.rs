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
use sawbones_xdm1241::protocol::{Function, Rate};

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
    /// The serial a latched reader says it saw (`Instrument::refused_identity`).
    refused_serial: Option<&'static str>,
    opens: u32,
    polls: u32,
    /// The clock moves this far before the poll stamps its readings, as real
    /// time does between the host's read of the clock and the instrument's
    /// reply (#346).
    lag_before_ns: i64,
    /// The clock moves this far after the poll stamped its readings: a step
    /// of the system clock between the stamp and the pair check.
    step_after_ns: i64,
}

type Shared = Rc<RefCell<FakeState>>;

fn state(serial: &'static str, steady: Next) -> Shared {
    Rc::new(RefCell::new(FakeState {
        serial,
        script: VecDeque::new(),
        steady,
        identify_fails: None,
        open_fails: false,
        refused_serial: None,
        opens: 0,
        polls: 0,
        lag_before_ns: 0,
        step_after_ns: 0,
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
        let (next, step_after) = {
            let mut s = self.state.borrow_mut();
            s.polls += 1;
            self.clock.advance_nanos(s.lag_before_ns);
            (
                s.script.pop_front().unwrap_or_else(|| s.steady.clone()),
                s.step_after_ns,
            )
        };
        let now = self.clock.now();
        self.clock.advance_nanos(step_after);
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

    fn refused_identity(&self) -> Option<Identity> {
        let serial = self.state.borrow().refused_serial?;
        Some(Identity {
            instrument_id: self.id.clone(),
            kind: InstrumentKind::Multimeter,
            endpoint: "fake".into(),
            claimed: None,
            model: Some(WorldText::new("FAKE-1", 32)),
            serial: Some(WorldText::new(serial, 32)),
            firmware: Some(WorldText::new("1.0", 32)),
        })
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
    assert_eq!(
        r.verdict(),
        PairVerdict::NotComparable(NotComparable::QuantityMismatch)
    );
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
fn a_reading_is_held_for_its_pair_and_released_unverified_when_time_is_up() {
    let mut r = rig(volts("5.0"), volts("5.0"));
    r.b.borrow_mut().identify_fails = Some(InstrumentError::Timeout { waited_ms: 10 });
    let report = r.host.tick();
    assert_eq!(
        r.state_of("b"),
        SlotState::Withheld(Withheld::IdentifyFailed)
    );
    assert_eq!(report.readings, 0, "a/x is held for its pair");
    assert_eq!(r.host.held(), 1);
    assert!(r.host.pairs()[0].last().is_none());
    assert_eq!(
        r.host.next_due().unwrap().as_unix_nanos(),
        1_800_000_000 * SECOND + SECOND,
        "the next poll comes before the deadline"
    );
    r.b.borrow_mut().open_fails = true;
    r.clock.advance_nanos(2 * SECOND + 1);
    r.host.tick();
    assert_eq!(r.verdict(), PairVerdict::Waiting(PairSide::B));
    assert_eq!(r.last_tier("a/x"), Trust::Unverified);
    assert_eq!(r.host.held(), 1, "the newer a/x waits in turn");
}

#[test]
fn a_disagreement_leaves_every_reading_linked_to_it_unverified() {
    let text = r#"
[[instrument]]
id = "a"
kind = "brain"
[[instrument]]
id = "b"
kind = "brain"
[[instrument]]
id = "c"
kind = "brain"
[[pair]]
name = "ab"
a = "a/x"
b = "b/x"
relative_ppm = 0
absolute = "0.5"
max_skew_ms = 2000
[[pair]]
name = "ac"
a = "a/x"
b = "c/x"
relative_ppm = 0
absolute = "0.5"
max_skew_ms = 2000
"#;
    let clock = ManualClock::new(UtcNanos::from_unix_nanos(1_800_000_000 * SECOND));
    let config = config::parse(text).unwrap();
    let states = [
        state("SYNTH-A", volts("25.1")),
        state("SYNTH-B", volts("25.3")),
        state("SYNTH-C", volts("31.0")),
    ];
    let host_clock: Arc<dyn Clock> = Arc::new(clock.clone());
    let mut host = Host::new(config, host_clock, |c| {
        let n = usize::from(c.id.as_str().as_bytes()[0] - b'a');
        opener(&c.id, &states[n], &clock)
    });
    let sink = Collect::default();
    host.set_sink(Box::new(sink.clone()));
    let report = host.tick();
    assert_eq!((report.readings, report.measured), (3, 0));
    let tiers: Vec<Trust> = sink.0.borrow().iter().map(Reading::trust).collect();
    assert_eq!(
        tiers,
        [Trust::Unverified; 3],
        "b agreed with a, which disagreed with c"
    );
    let counts: Vec<_> = host.pairs().iter().map(|p| p.counts()).collect();
    assert_eq!(counts, [(1, 0, 0), (0, 1, 0)]);
    states[2].borrow_mut().steady = volts("25.2");
    clock.advance_nanos(SECOND);
    assert_eq!(host.tick().measured, 3);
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
    let slot = r.host.slot("a").unwrap();
    assert!(!slot.channels().is_empty(), "the last values stay, stale");
    assert!(slot.withheld_since().is_some());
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
    assert!(r.host.slot("a").unwrap().withheld_since().is_some());
    r.step();
    assert_eq!(r.a.borrow().opens, 2, "a fresh reader");
    assert_eq!(r.state_of("a"), SlotState::Serving);
    assert_eq!(r.host.slot("a").unwrap().reidentified(), 1);
    assert_eq!(r.host.slot("a").unwrap().health().state, HealthState::Ok);
    assert!(r.host.slot("a").unwrap().withheld_since().is_none());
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
    r.host.tick();
    r.clock.advance_nanos(2 * SECOND + 1);
    r.host.tick();
    assert_eq!(r.last_tier("b/x"), Trust::Unverified);
    assert_eq!(r.host.slot("a").unwrap().foreign(), 2);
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

fn sim_allowing_stimulus() -> (SimWorld, Host, Collect) {
    let world = SimWorld::new().unwrap();
    let text = world
        .config_text()
        .replace("allow_stimulus = false", "allow_stimulus = true");
    let clock: Arc<dyn Clock> = Arc::new(world.clock());
    let mut host = Host::new(config::parse(&text).unwrap(), clock, |c| world.opener(c));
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
    // climate/temp agreed with the probe and disagreed with the DHT22: the
    // disagreement leaves all three unverified.
    assert_eq!(tier("climate/temp"), Trust::Unverified);
    assert_eq!(tier("probe/probe"), Trust::Unverified);
    assert_eq!(tier("dht/temp"), Trust::Unverified);
    assert!(seen.iter().any(|r| r.source_id().as_str() == "iron/tip"));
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
    assert_eq!(m.provenance().broker, "sim-meter@115200-8N1");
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
    world.set_meter_unplugged(true);
    for _ in 0..4 {
        sim_step(&world, &mut host);
    }
    let meter = host.slot("meter").unwrap();
    assert!(
        matches!(meter.state(), SlotState::Withheld(_)),
        "{:?}",
        meter.state()
    );
    assert!(!meter.channels().is_empty(), "stale values are kept");
    // The power meter's side has nothing current to compare with: its
    // readings wait out the skew, then go out unverified.
    for _ in 0..3 {
        sim_step(&world, &mut host);
    }
    assert_eq!(verdict(&host, "vbus"), PairVerdict::Waiting(PairSide::A));
    world.set_meter_unplugged(false);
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
    world.set_meter_unplugged(true);
    sim_step(&world, &mut host);
    world
        .meter()
        .set_identity(b"OWON,XDM1241,99999999,V4.3.0,3");
    world.set_meter_unplugged(false);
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
    assert_ne!(
        meter.latest_identity().unwrap().serial,
        meter.pinned().unwrap().serial
    );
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
        world.meter().function(),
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

/// Owner's decision of 2 December 2026 (#311): on this bench the agent never
/// sets a meter function that applies a stimulus; the person turns the dial
/// and the agent reads. To be revisited when the bench has a physical press.
/// This test ties the host's refusal to the driver's own `Function::effect`,
/// so a function added later cannot slip through by being left off a list.
#[test]
fn regression_311_every_stimulus_function_is_refused_by_default() {
    let mut stimulus = 0;
    for f in Function::ALL {
        let (world, mut host, _) = sim();
        host.tick();
        let result = host.configure("meter", &change("function", f.name()));
        match f.effect() {
            ConfigEffect::AppliesStimulus => {
                stimulus += 1;
                assert_eq!(
                    result.unwrap_err(),
                    ConfigureRefusal::StimulusNotAllowed,
                    "{}",
                    f.name()
                );
                assert_eq!(
                    world.meter().function(),
                    Function::VoltDc,
                    "{}: nothing was sent",
                    f.name()
                );
            }
            ConfigEffect::InstrumentOnly => {
                assert_eq!(
                    result.unwrap().effect,
                    ConfigEffect::InstrumentOnly,
                    "{}",
                    f.name()
                );
            }
        }
    }
    assert_eq!(
        stimulus, 6,
        "resistance, continuity, diode, capacitance and both current functions"
    );
}

/// Every range value and rate value the driver knows.
fn every_range_and_rate_change() -> Vec<ConfigChange> {
    let mut changes = vec![change("range", "auto")];
    for f in Function::ALL {
        for r in f.ranges() {
            changes.push(change("range", r));
        }
    }
    for r in Rate::ALL {
        changes.push(change("rate", r.name()));
    }
    changes
}

/// Regression test for #332: the class of a range or rate change depends on
/// where the person has turned the dial. On resistance or capacitance the
/// range sets the test current; in a current function it changes the shunt.
/// The driver answers instrument-only for any known range, so the host
/// decides from the function the meter reported at its last poll.
#[test]
fn regression_332_no_range_or_rate_change_while_the_dial_is_on_a_stimulus_function() {
    let changes = every_range_and_rate_change();
    assert!(changes.len() > 10, "the ranges and rates are not empty");
    let mut stimulus = 0;
    for f in Function::ALL {
        let (world, mut host, _) = sim();
        host.tick();
        // The person turns the dial; the host polls.
        world.meter().set_function(f);
        sim_step(&world, &mut host);
        let sent = world.meter().received_count();
        match f.effect() {
            ConfigEffect::AppliesStimulus => {
                stimulus += 1;
                for c in &changes {
                    assert_eq!(
                        host.configure("meter", c).unwrap_err(),
                        ConfigureRefusal::DialOnStimulusFunction,
                        "{}: {} {}",
                        f.name(),
                        c.setting.as_str(),
                        c.value.as_str()
                    );
                    let last = host.config_log().back().unwrap();
                    assert_eq!(last.effect, Some(ConfigEffect::AppliesStimulus));
                    assert_eq!(
                        last.result,
                        ConfigResult::Refused(ConfigureRefusal::DialOnStimulusFunction)
                    );
                }
                assert_eq!(
                    world.meter().received_count(),
                    sent,
                    "{}: nothing was sent to the meter",
                    f.name()
                );
                assert_eq!(world.meter().function(), f, "{}", f.name());
                // Leaving the stimulus function for an instrument-only one is allowed.
                let out = host
                    .configure("meter", &change("function", "volt_dc"))
                    .unwrap();
                assert_eq!(out.effect, ConfigEffect::InstrumentOnly);
                assert_eq!(world.meter().function(), Function::VoltDc);
            }
            ConfigEffect::InstrumentOnly => {
                for r in Rate::ALL {
                    let out = host.configure("meter", &change("rate", r.name())).unwrap();
                    assert_eq!(out.effect, ConfigEffect::InstrumentOnly, "{}", f.name());
                    assert_eq!(world.meter().rate(), r, "{}", f.name());
                }
                for r in f.ranges() {
                    let out = host.configure("meter", &change("range", r)).unwrap();
                    assert_eq!(out.effect, ConfigEffect::InstrumentOnly, "{}", f.name());
                }
                if !f.ranges().is_empty() {
                    host.configure("meter", &change("range", "auto")).unwrap();
                    assert!(world.meter().auto_range(), "{}", f.name());
                }
            }
        }
    }
    assert_eq!(stimulus, 6);
}

/// The commands the meter received after the first `before` of them.
fn received_since(world: &SimWorld, before: usize) -> Vec<Vec<u8>> {
    world.meter().received().split_off(before)
}

/// Reproduces the review of #332: the last poll saw DC volts, the person
/// turns the dial to resistance before the next poll, and a range change
/// arrives. The reader asks the meter `FUNC?` first, sees the dial moved and
/// sends no set command.
#[test]
fn regression_332_a_dial_turned_since_the_last_poll_refuses_a_range_change() {
    for value in ["auto", Function::Res.ranges()[0]] {
        let (world, mut host, _) = sim();
        host.tick();
        sim_step(&world, &mut host);
        world.meter().set_function(Function::Res);
        let before = world.meter().received_count();
        assert_eq!(
            host.configure("meter", &change("range", value))
                .unwrap_err(),
            ConfigureRefusal::DialMoved,
            "{value}"
        );
        assert_eq!(received_since(&world, before), vec![b"FUNC?".to_vec()]);
        let text = ConfigureRefusal::DialMoved.to_string();
        assert!(text.contains("nothing was changed"));
        assert!(text.contains("read again"));
        // After a poll the host knows the dial is on resistance.
        sim_step(&world, &mut host);
        assert_eq!(
            host.configure("meter", &change("range", value))
                .unwrap_err(),
            ConfigureRefusal::DialOnStimulusFunction
        );
    }
}

/// The rate equivalent of the test above.
#[test]
fn regression_332_a_dial_turned_since_the_last_poll_refuses_a_rate_change() {
    let (world, mut host, _) = sim();
    host.tick();
    sim_step(&world, &mut host);
    world.meter().set_function(Function::Cap);
    let before = world.meter().received_count();
    assert_eq!(
        host.configure("meter", &change("rate", "fast"))
            .unwrap_err(),
        ConfigureRefusal::DialMoved
    );
    assert_eq!(received_since(&world, before), vec![b"FUNC?".to_vec()]);
    assert_ne!(world.meter().rate(), Rate::Fast);
}

/// With `allow_stimulus = true` a range change on a stimulus function is
/// made, as before (#332).
#[test]
fn regression_332_allow_stimulus_still_allows_a_range_change_on_a_stimulus_function() {
    let (world, mut host, _) = sim_allowing_stimulus();
    host.tick();
    world.meter().set_function(Function::Res);
    sim_step(&world, &mut host);
    let out = host.configure("meter", &change("range", "auto")).unwrap();
    assert!(out.confirmed);
    assert!(world.meter().auto_range());
}

/// Unknown means most restricted (#332): until a poll has succeeded, the
/// host does not know the function, so a range or rate change is refused
/// and only a change of function to an instrument-only function is made.
#[test]
fn regression_332_no_range_or_rate_change_while_the_dial_is_unknown() {
    let (world, mut host, _) = sim();
    host.tick();
    // The next poll fails: the meter says nothing.
    world.meter().silence_next(1000);
    sim_step(&world, &mut host);
    let sent = world.meter().received_count();
    for c in &every_range_and_rate_change() {
        assert_eq!(
            host.configure("meter", c).unwrap_err(),
            ConfigureRefusal::DialFunctionUnknown,
            "{} {}",
            c.setting.as_str(),
            c.value.as_str()
        );
        let last = host.config_log().back().unwrap();
        assert_eq!(last.effect, Some(ConfigEffect::AppliesStimulus));
    }
    assert_eq!(world.meter().received_count(), sent, "nothing was sent");
    // The escape works: a change of function to an instrument-only one.
    world.meter().silence_next(0);
    host.configure("meter", &change("function", "volt_dc"))
        .unwrap();
    // A confirmed function change does not make the dial known. Only a
    // successful poll does: until then range and rate changes stay refused.
    for c in &every_range_and_rate_change() {
        assert_eq!(
            host.configure("meter", c).unwrap_err(),
            ConfigureRefusal::DialFunctionUnknown,
            "after the escape, before a poll: {} {}",
            c.setting.as_str(),
            c.value.as_str()
        );
    }
    // After a successful poll on an instrument-only function they work.
    sim_step(&world, &mut host);
    host.configure("meter", &change("rate", "fast")).unwrap();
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
    assert_eq!(world.meter().function(), Function::VoltAc);
    host.configure("meter", &change("rate", "fast")).unwrap();
    let last = host.config_log().back().unwrap();
    assert_eq!(last.effect, Some(ConfigEffect::InstrumentOnly));
    assert_eq!(last.result, ConfigResult::Applied { confirmed: true });
    // The meter now reports AC volts: the vbus pair is for DC volts.
    sim_step(&world, &mut host);
    assert_eq!(
        verdict(&host, "vbus"),
        PairVerdict::NotComparable(NotComparable::QuantityMismatch)
    );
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
    assert_eq!(world.meter().function(), Function::Res);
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
    world.meter().set_ignore_sets(true);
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
fn a_single_link_error_does_not_withhold() {
    let mut r = rig(volts("5.0"), volts("5.0"));
    r.host.tick();
    r.a.borrow_mut()
        .script
        .push_back(Next::Fail(InstrumentError::Io("broken pipe".into())));
    r.step();
    assert_eq!(r.state_of("a"), SlotState::Serving);
    assert_eq!(
        r.host.slot("a").unwrap().health().state,
        HealthState::Degraded
    );
    r.step();
    assert_eq!(r.state_of("a"), SlotState::Serving);
    assert_eq!(r.a.borrow().opens, 1, "the reader was kept");
    assert_eq!(r.host.slot("a").unwrap().reidentified(), 0);
}

#[test]
fn an_absent_instrument_is_withheld_and_its_reader_replaced() {
    let mut r = rig(volts("5.0"), volts("5.0"));
    r.host.tick();
    r.a.borrow_mut()
        .script
        .push_back(Next::Fail(InstrumentError::Absent("gone".into())));
    r.step();
    assert_eq!(r.state_of("a"), SlotState::Withheld(Withheld::LinkLost));
    assert_eq!(
        r.host.slot("a").unwrap().health().state,
        HealthState::Absent
    );
    r.step();
    assert_eq!(r.state_of("a"), SlotState::Serving);
    assert_eq!(r.a.borrow().opens, 2);
}

#[test]
fn the_simulated_iron_makes_joints() {
    let (world, mut host, _) = sim();
    host.tick();
    for _ in 0..25 {
        sim_step(&world, &mut host);
    }
    assert_eq!(host.joints().len(), 2, "one joint every ten polls");
    let j = &host.joints()[0];
    assert_eq!(j.instrument.as_str(), "iron");
    assert_eq!(j.report.min_tip_c, 330);
    assert_eq!(j.report.outcome, sawbones_pinecil::JointOutcome::Recovered);
    assert_eq!(host.joint_samples_refused(), 0);
}

#[test]
fn a_partial_poll_is_served_and_does_not_withhold() {
    let (world, mut host, _) = sim();
    host.tick();
    world
        .write("sys/class/hwmon/hwmon3/in3_input", "not a number\n")
        .unwrap();
    sim_step(&world, &mut host);
    let p = host.slot("usbpower").unwrap();
    assert_eq!(p.state(), SlotState::Serving);
    assert_eq!(p.health().state, HealthState::Degraded);
    assert_eq!(
        verdict(&host, "vbus"),
        PairVerdict::Agree,
        "vbus still read"
    );
}

fn call(
    server: &mut sawbones_mcp::Server<sawbones_mvp_host::Bench>,
    tool: &str,
    args: &str,
) -> String {
    let line = format!(
        r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"{tool}","arguments":{args}}}}}"#
    );
    let reply: serde_json::Value =
        serde_json::from_str(&server.handle(line.as_bytes()).unwrap()).unwrap();
    reply["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn a_withheld_instrument_shows_its_last_values_marked_stale() {
    let mut server = sawbones_mcp::Server::with_backend(
        sawbones_mvp_host::Bench::sim(SimWorld::new().unwrap()).unwrap(),
    );
    server.handle(br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
    let fresh = call(&mut server, "read", r#"{"instrument":"meter"}"#);
    assert!(!fresh.contains("STALE"), "{fresh}");
    server.backend().world().unwrap().set_meter_unplugged(true);
    for _ in 0..5 {
        call(&mut server, "orient", "{}");
    }
    let stale = call(&mut server, "read", r#"{"instrument":"meter"}"#);
    assert!(
        stale.contains("STALE: instrument meter is withheld: "),
        "{stale}"
    );
    assert!(stale.contains("ms ago)"), "{stale}");
    assert!(
        stale.contains("stale: meter/primary volt_dc = 5.0123 V"),
        "{stale}"
    );
    let status = call(&mut server, "orient", "{}");
    assert!(status.contains("1 withheld"), "{status}");
    assert!(status.contains("\noutbox: "), "{status}");
}

// ---------------------------------------------------------------------
// #363: reopening a port is rationed, fault history survives a replacement,
// and a silent listen-only radar is neither lost nor reopened.
// ---------------------------------------------------------------------

fn fail_timeouts(r: &Rig, n: usize) {
    for _ in 0..n {
        r.a.borrow_mut()
            .script
            .push_back(Next::Fail(InstrumentError::Timeout { waited_ms: 500 }));
    }
}

#[test]
fn regression_363_a_replacement_waits_for_the_floor_and_the_wait_grows() {
    // Polled every 100 ms, far faster than the reopen floor.
    let text = "[[instrument]]\nid = \"a\"\nkind = \"brain\"\npoll_ms = 100";
    let mut r = rig_with(text, volts("5.0"), volts("5.0"));
    r.host.tick();
    fail_timeouts(&r, 3);
    let tick = |r: &mut Rig, ms: i64| {
        r.clock.advance_nanos(ms * 1_000_000);
        r.host.tick();
    };
    for _ in 0..3 {
        tick(&mut r, 100);
    }
    assert_eq!(r.state_of("a"), SlotState::Withheld(Withheld::Faulted));
    assert_eq!(r.a.borrow().opens, 1);
    // Nothing reopens before the floor, however often the host ticks.
    assert_eq!(sawbones_mvp_host::host::REOPEN_FLOOR_MS, 1_000);
    let mut waited = 0;
    while waited + 100 < 1_000 {
        tick(&mut r, 100);
        waited += 100;
        assert_eq!(r.a.borrow().opens, 1, "reopened {waited} ms after the drop");
    }
    tick(&mut r, 200);
    assert_eq!(r.a.borrow().opens, 2, "reopened once the floor has passed");
    assert_eq!(r.state_of("a"), SlotState::Serving);
    // Serving ok again resets the wait: the same fault waits the floor again.
    fail_timeouts(&r, 3);
    for _ in 0..3 {
        tick(&mut r, 100);
    }
    assert_eq!(r.state_of("a"), SlotState::Withheld(Withheld::Faulted));
    // A reader that faults again before an ok poll doubles the wait.
    r.a.borrow_mut().identify_fails = Some(InstrumentError::Absent("gone".into()));
    tick(&mut r, 1_000);
    assert_eq!(r.a.borrow().opens, 3);
    assert_eq!(
        r.state_of("a"),
        SlotState::Withheld(Withheld::IdentifyFailed)
    );
    for _ in 0..19 {
        tick(&mut r, 100);
        assert_eq!(r.a.borrow().opens, 3, "the second wait is twice the floor");
    }
    tick(&mut r, 300);
    assert_eq!(r.a.borrow().opens, 4);
}

#[test]
fn regression_363_a_replacement_does_not_erase_fault_history() {
    let mut r = rig(volts("5.0"), volts("5.0"));
    r.host.tick();
    fail_timeouts(&r, 3);
    r.step();
    r.step();
    r.step();
    assert_eq!(r.state_of("a"), SlotState::Withheld(Withheld::Faulted));
    assert_eq!(r.host.slot("a").unwrap().health().timeouts, 3);
    r.step();
    assert_eq!(r.a.borrow().opens, 2, "a fresh reader");
    let h = r.host.slot("a").unwrap().health();
    assert_eq!(h.state, HealthState::Ok);
    assert_eq!(h.timeouts, 3, "the dropped reader's timeouts are kept");
    assert!(h.ok >= 3, "and its successes: {h:?}");
    assert_eq!(
        h.consecutive_failures, 0,
        "a run of failures is the current reader's"
    );
}

#[test]
fn regression_363_a_silent_radar_is_withheld_as_silent_and_never_reopened() {
    let text = "[[instrument]]\nid = \"a\"\nkind = \"ld2410\"\nport = \"/dev/ttyUSB9\"\nmark_set = \"2026-12-01\"";
    let mut r = rig_with(text, volts("5.0"), volts("5.0"));
    r.host.tick();
    assert_eq!(r.state_of("a"), SlotState::Serving);
    fail_timeouts(&r, 20);
    for _ in 0..20 {
        r.step();
    }
    assert_eq!(r.state_of("a"), SlotState::Withheld(Withheld::Silent));
    assert!(Withheld::Silent.reason().contains("it is silent"));
    assert!(
        !Withheld::Silent.reason().contains("faulted"),
        "true for a radar that never sent a frame too"
    );
    assert!(!Withheld::Silent.reason().contains("link went away"));
    let slot = r.host.slot("a").unwrap();
    assert_eq!(slot.opens(), 1, "never reopened while silent");
    assert!(slot.health().timeouts >= 18, "{:?}", slot.health());
    assert_eq!(slot.reidentified(), 0);
    // Frames resume: served again by the same reader.
    r.step();
    assert_eq!(r.state_of("a"), SlotState::Serving);
    assert_eq!(r.host.slot("a").unwrap().opens(), 1);
    assert_eq!(r.host.slot("a").unwrap().reidentified(), 0);
    assert!(r.host.slot("a").unwrap().withheld_since().is_none());
}

#[test]
fn regression_363_a_radar_that_says_it_is_absent_is_still_a_lost_link() {
    let text = "[[instrument]]\nid = \"a\"\nkind = \"ld2410\"\nport = \"/dev/ttyUSB9\"\nmark_set = \"2026-12-01\"";
    let mut r = rig_with(text, volts("5.0"), volts("5.0"));
    r.host.tick();
    r.a.borrow_mut()
        .script
        .push_back(Next::Fail(InstrumentError::Absent("gone".into())));
    r.step();
    assert_eq!(r.state_of("a"), SlotState::Withheld(Withheld::LinkLost));
}

#[test]
fn regression_347_a_latched_reader_shows_the_identity_it_refused() {
    let mut r = rig(volts("5.0"), volts("5.0"));
    r.host.tick();
    r.a.borrow_mut().refused_serial = Some("SYNTH-OTHER");
    r.a.borrow_mut()
        .script
        .push_back(Next::Fail(InstrumentError::IdentityChanged));
    r.step();
    assert_eq!(
        r.state_of("a"),
        SlotState::Withheld(Withheld::IdentityChanged)
    );
    let slot = r.host.slot("a").unwrap();
    // Before the replacement reader has identified, the host already shows
    // what the device gave, and still pins the first identity.
    assert_eq!(
        slot.latest_identity().unwrap().serial,
        Some(WorldText::new("SYNTH-OTHER", 32))
    );
    assert_eq!(
        slot.pinned().unwrap().serial,
        Some(WorldText::new("SYNTH-A", 32))
    );
    assert!(slot.refused_identity_known());
}

#[test]
fn regression_347_a_reader_that_cannot_say_is_not_shown_as_what_it_gave() {
    let mut r = rig(volts("5.0"), volts("5.0"));
    r.host.tick();
    r.a.borrow_mut()
        .script
        .push_back(Next::Fail(InstrumentError::IdentityChanged));
    r.step();
    let slot = r.host.slot("a").unwrap();
    assert_eq!(slot.state(), SlotState::Withheld(Withheld::IdentityChanged));
    assert!(!slot.refused_identity_known());
    assert_eq!(
        slot.latest_identity().unwrap().serial,
        Some(WorldText::new("SYNTH-A", 32)),
        "the last identity that matched, and the inventory says so"
    );
}

// ---------------------------------------------------------------------
// #348: a channel that stops updating is stale after the stated bound.
// ---------------------------------------------------------------------

#[test]
fn regression_348_a_channel_with_no_new_reading_is_stale_after_the_bound() {
    let text = "[[instrument]]\nid = \"a\"\nkind = \"brain\"";
    let both = Next::Values(vec![
        ("x", "volt_dc", "5.0", Some("V")),
        ("y", "volt_dc", "4.0", Some("V")),
    ]);
    let mut r = rig_with(text, both, volts("1"));
    r.host.tick();
    // From now on only `y` is delivered: `x`'s file is gone.
    r.a.borrow_mut().steady = Next::Values(vec![("y", "volt_dc", "4.0", Some("V"))]);
    let slot = r.host.slot("a").unwrap();
    assert_eq!(slot.stale_after_ms(), 5_000, "5 polls of 1000 ms");
    for _ in 0..5 {
        r.step();
        assert!(
            r.host
                .slot("a")
                .unwrap()
                .stale_channels(r.host.now())
                .is_empty(),
            "not stale before the bound"
        );
    }
    r.step();
    let stale = r.host.slot("a").unwrap().stale_channels(r.host.now());
    assert_eq!(stale.len(), 1, "{stale:?}");
    assert_eq!(stale[0].0, "a/x");
    assert!(stale[0].1 > 5_000);
    assert_eq!(r.state_of("a"), SlotState::Serving, "still serving");
    // Withheld is reported as withheld, not as stale channels.
    r.a.borrow_mut().identify_fails = Some(InstrumentError::Timeout { waited_ms: 1 });
    r.a.borrow_mut()
        .script
        .push_back(Next::Fail(InstrumentError::Absent("gone".into())));
    r.step();
    assert!(r
        .host
        .slot("a")
        .unwrap()
        .stale_channels(r.host.now())
        .is_empty());
}

#[test]
fn regression_348_the_bound_is_never_under_three_seconds() {
    let text = "[[instrument]]\nid = \"a\"\nkind = \"brain\"\npoll_ms = 200";
    let r = rig_with(text, volts("1"), volts("1"));
    assert_eq!(r.host.slot("a").unwrap().stale_after_ms(), 3_000);
}

// ---------------------------------------------------------------------
// #348 (review 368): a stale channel is not a witness for its pair.
// ---------------------------------------------------------------------

fn stale_pair_config(skew: u64, age: u64) -> String {
    format!(
        "[host]\npoll_ms = 1000\n[[instrument]]\nid = \"a\"\nkind = \"brain\"\n\
         [[instrument]]\nid = \"b\"\nkind = \"brain\"\n[[pair]]\nname = \"node\"\n\
         a = \"a/x\"\nb = \"b/x\"\nrelative_ppm = 5000\nabsolute = \"0.005\"\n\
         max_skew_ms = {skew}\nmax_age_ms = {age}\n"
    )
}

#[test]
fn regression_348_stale_channel_is_not_a_witness() {
    // The reviewer's numbers: skew 10 s, age 20 s, poll 1 s. `a/x` stops
    // updating after the first tick (its file vanished), `b/x` keeps coming.
    // `read` marks `a/x` stale once its age passes 5 s; from then on it must
    // not help `b/x` earn Measured, although the pair's own windows still
    // accept it.
    let both = Next::Values(vec![
        ("x", "volt_dc", "5.0", Some("V")),
        ("y", "volt_dc", "4.0", Some("V")),
    ]);
    let mut r = rig_with(&stale_pair_config(10_000, 20_000), both, volts("5.0"));
    let t0 = r.clock.now();
    r.host.tick();
    r.a.borrow_mut().steady = Next::Values(vec![("y", "volt_dc", "4.0", Some("V"))]);
    // Long enough for every held reading to be released (held up to the skew).
    for _ in 0..25 {
        r.step();
    }
    let mut seen = 0;
    for reading in r.sink.0.borrow().iter() {
        if reading.source_id().as_str() != "b/x" {
            continue;
        }
        let at_s = reading.received_at().nanos_since(t0) / SECOND;
        seen += 1;
        // `a/x` is marked stale once its age passes 5 s (5 polls of 1 s).
        let want = if at_s <= 5 {
            Trust::Measured
        } else {
            Trust::Unverified
        };
        assert_eq!(
            reading.trust(),
            want,
            "b/x received {at_s} s after a/x's last reading"
        );
    }
    assert!(seen >= 10, "readings of b/x seen: {seen}");
    let stale = r.host.slot("a").unwrap().stale_channels(r.host.now());
    assert_eq!(stale.len(), 1);
}

// ---------------------------------------------------------------------
// #363 (review 368): a radar-like reader that behaves as the real one does.
// ---------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum RMode {
    Quiet,
    Garbage,
    Timeout,
    AbsentErr,
    Frames,
}

struct RadarLike {
    id: Ident,
    mode: Rc<RefCell<RMode>>,
    counters: HealthCounters,
    clock: ManualClock,
}

impl Instrument for RadarLike {
    fn id(&self) -> &Ident {
        &self.id
    }
    fn kind(&self) -> InstrumentKind {
        InstrumentKind::SerialSensor
    }
    // Like the real reader: identify learns nothing and records quiet.
    fn identify(&mut self) -> Result<Identity, InstrumentError> {
        self.counters.record_quiet();
        Ok(Identity {
            instrument_id: self.id.clone(),
            kind: InstrumentKind::SerialSensor,
            endpoint: "fake".into(),
            claimed: None,
            model: None,
            serial: None,
            firmware: None,
        })
    }
    fn poll(&mut self) -> Result<Vec<Observation>, InstrumentError> {
        let now = self.clock.now();
        let mode = *self.mode.borrow();
        match mode {
            RMode::Quiet => {
                self.counters.record_quiet();
                Ok(vec![])
            }
            RMode::Garbage => self.counters.record(
                now,
                Err(InstrumentError::Malformed(WorldText::new("bad", 8))),
            ),
            RMode::Timeout => self
                .counters
                .record(now, Err(InstrumentError::Timeout { waited_ms: 300 })),
            RMode::AbsentErr => self
                .counters
                .record(now, Err(InstrumentError::Absent("NotFound".into()))),
            RMode::Frames => self.counters.record(
                now,
                Ok(vec![obs(
                    self.id.as_str(),
                    "presence",
                    "flag",
                    "1",
                    None,
                    now,
                )]),
            ),
        }
    }
    fn health(&self) -> Health {
        self.counters.health()
    }
}

type RadarRig = (Host, ManualClock, Rc<RefCell<RMode>>, Rc<RefCell<u32>>);

fn radar_rig(mode: RMode) -> RadarRig {
    let clock = ManualClock::new(UtcNanos::from_unix_nanos(1_800_000_000 * SECOND));
    let config: Config =
        config::parse("[[instrument]]\nid = \"a\"\nkind = \"ld2410\"\nport = \"/dev/ttyUSB9\"\nmark_set = \"2026-12-01\"")
            .unwrap();
    let mode = Rc::new(RefCell::new(mode));
    let opens = Rc::new(RefCell::new(0u32));
    let (m2, o2, c2) = (mode.clone(), opens.clone(), clock.clone());
    let host_clock: Arc<dyn Clock> = Arc::new(clock.clone());
    let host = Host::new(config, host_clock, move |c| {
        let (id, m, o, cl) = (c.id.clone(), m2.clone(), o2.clone(), c2.clone());
        Box::new(move || {
            *o.borrow_mut() += 1;
            Ok(Driver::Plain(Box::new(RadarLike {
                id: id.clone(),
                mode: m.clone(),
                counters: HealthCounters::new(),
                clock: cl.clone(),
            })))
        })
    });
    (host, clock, mode, opens)
}

fn radar_ticks(host: &mut Host, clock: &ManualClock, n: u32) {
    for _ in 0..n {
        clock.advance_nanos(SECOND);
        host.tick();
    }
}

#[test]
fn regression_363_a_radar_sending_only_garbage_is_noise_not_a_lost_link() {
    // The radar reader's docs (`Ld2410::poll`): only rejected frames is a
    // `Malformed` error, and a module that has never sent a frame stays
    // `Absent` for its first two errors of any kind. That `Absent` is "never
    // heard a frame", not the link going away. A wrong baud rate looks
    // exactly like this.
    let (mut host, clock, mode, opens) = radar_rig(RMode::Garbage);
    radar_ticks(&mut host, &clock, 40);
    let s = host.slot("a").unwrap();
    assert_eq!(s.state(), SlotState::Withheld(Withheld::Noise));
    assert!(!s.state().describe().contains("link went away"));
    assert_eq!(*opens.borrow(), 1, "the port is not reopened for noise");
    assert!(s.health().malformed >= 30, "{:?}", s.health());
    // Frames arrive (the baud rate was corrected elsewhere): served again.
    *mode.borrow_mut() = RMode::Frames;
    radar_ticks(&mut host, &clock, 1);
    assert_eq!(host.slot("a").unwrap().state(), SlotState::Serving);
    assert_eq!(*opens.borrow(), 1);
}

#[test]
fn regression_363_a_radar_that_never_sent_a_frame_is_silent_not_faulted() {
    let (mut host, clock, _mode, opens) = radar_rig(RMode::Quiet);
    radar_ticks(&mut host, &clock, 10);
    let s = host.slot("a").unwrap();
    assert_eq!(s.state(), SlotState::Withheld(Withheld::Silent));
    assert!(
        !s.state().describe().contains("faulted"),
        "{}",
        s.state().describe()
    );
    assert_eq!(*opens.borrow(), 1);
}

#[test]
fn regression_363_a_silent_radar_whose_port_vanishes_is_lost_at_once() {
    let (mut host, clock, mode, _opens) = radar_rig(RMode::Frames);
    radar_ticks(&mut host, &clock, 2);
    *mode.borrow_mut() = RMode::Timeout;
    radar_ticks(&mut host, &clock, 8);
    assert_eq!(
        host.slot("a").unwrap().state(),
        SlotState::Withheld(Withheld::Silent)
    );
    *mode.borrow_mut() = RMode::AbsentErr;
    radar_ticks(&mut host, &clock, 1);
    assert_eq!(
        host.slot("a").unwrap().state(),
        SlotState::Withheld(Withheld::LinkLost),
        "not Faulted for one poll first"
    );
}

// #346: pairs on a clock that moves while the host works.
//
// The host reads the clock at the top of a tick, the instruments stamp
// their readings as they answer, and the pair check judges freshness
// against the clock. On the real clock the stamps come after the tick's
// own read. The `lag_before_ns` of a fake moves the shared clock before it
// stamps, which is the same order of events, exactly and without sleeping.
// ---------------------------------------------------------------------

const MS: i64 = 1_000_000;

struct Many {
    host: Host,
    clock: ManualClock,
    states: Vec<Shared>,
    sink: Collect,
}

/// One instrument per entry of `steady`, ids `a`, `b`, `c`, ... in order.
fn many(text: &str, steady: &[&'static str]) -> Many {
    let clock = ManualClock::new(UtcNanos::from_unix_nanos(1_800_000_000 * SECOND));
    let config: Config = config::parse(text).unwrap();
    let states: Vec<Shared> = steady.iter().map(|v| state("SYNTH", volts(v))).collect();
    let host_clock: Arc<dyn Clock> = Arc::new(clock.clone());
    let mut host = Host::new(config, host_clock, |c| {
        let n = usize::from(c.id.as_str().as_bytes()[0] - b'a');
        opener(&c.id, &states[n], &clock)
    });
    let sink = Collect::default();
    host.set_sink(Box::new(sink.clone()));
    Many {
        host,
        clock,
        states,
        sink,
    }
}

impl Many {
    fn tier(&self, source: &str) -> Trust {
        self.sink
            .0
            .borrow()
            .iter()
            .rev()
            .find(|r| r.source_id().as_str() == source)
            .unwrap()
            .trust()
    }

    fn verdict(&self, pair: usize) -> PairVerdict {
        self.host.pairs()[pair].last().unwrap().verdict
    }
}

/// Two instruments, one pair, the given skew and age windows (ms) and
/// poll periods (ms).
fn two_with(skew_ms: u64, age_ms: u64, poll_a: u64, poll_b: u64) -> String {
    format!(
        "[host]\npoll_ms = 1000\n\
         [[instrument]]\nid = \"a\"\nkind = \"brain\"\npoll_ms = {poll_a}\n\
         [[instrument]]\nid = \"b\"\nkind = \"brain\"\npoll_ms = {poll_b}\n\
         [[pair]]\nname = \"node\"\na = \"a/x\"\nb = \"b/x\"\nrelative_ppm = 5000\n\
         absolute = \"0.005\"\nmax_skew_ms = {skew_ms}\nmax_age_ms = {age_ms}\n"
    )
}

/// The reproduction of #346 without sleeping: the readings are stamped
/// after the tick read the clock, and the pair must still be compared.
/// Each row is (lag before a's stamp, lag before b's stamp, expected).
/// The rows around the 2 s skew window state both sides of it; the pair's
/// age window is 3 s and is not reached by any row.
#[test]
fn regression_346_readings_stamped_after_the_ticks_clock_read_are_compared() {
    let rows: [(i64, i64, PairVerdict); 6] = [
        (0, 0, PairVerdict::Agree),
        (1, 1, PairVerdict::Agree),
        (MS, 2 * MS, PairVerdict::Agree),
        (1_500 * MS, 0, PairVerdict::Agree),
        // b is stamped exactly the skew after a: inside.
        (0, 2_000 * MS, PairVerdict::Agree),
        // One nanosecond more: outside, and the reason is time, not age.
        (
            0,
            2_000 * MS + 1,
            PairVerdict::NotComparable(NotComparable::TooFarApartInTime),
        ),
    ];
    for (lag_a, lag_b, want) in rows {
        let mut m = many(&two_with(2_000, 3_000, 1_000, 1_000), &["5.012", "5.0123"]);
        m.states[0].borrow_mut().lag_before_ns = lag_a;
        m.states[1].borrow_mut().lag_before_ns = lag_b;
        m.host.tick();
        assert_eq!(m.verdict(0), want, "lags {lag_a} and {lag_b} ns");
        let tier = if want == PairVerdict::Agree {
            Trust::Measured
        } else {
            Trust::Unverified
        };
        assert_eq!(m.tier("a/x"), tier, "lags {lag_a} and {lag_b} ns");
        assert_eq!(m.tier("b/x"), tier, "lags {lag_a} and {lag_b} ns");
    }
}

/// The age window, both sides, with a partner that is older because its
/// instrument polls rarely: a's fresh reading is compared against b's
/// reading from the first tick. Not widened by the fix: exactly the age
/// limit is still fresh, one nanosecond more is stale and earns nothing.
#[test]
fn regression_346_a_partner_older_than_the_age_window_is_stale_and_one_inside_it_agrees() {
    for (extra_ns, want, tier) in [
        (-1, PairVerdict::Agree, Trust::Measured),
        (0, PairVerdict::Agree, Trust::Measured),
        (
            1,
            PairVerdict::NotComparable(NotComparable::Stale),
            Trust::Unverified,
        ),
        (
            1_000 * MS,
            PairVerdict::NotComparable(NotComparable::Stale),
            Trust::Unverified,
        ),
    ] {
        // b polls once an hour, a every second; the skew window is wide so
        // only age can refuse.
        let mut m = many(&two_with(10_000, 3_000, 1_000, 3_600_000), &["5.0", "5.0"]);
        m.states[0].borrow_mut().lag_before_ns = MS;
        m.host.tick();
        assert_eq!(m.verdict(0), PairVerdict::Agree);
        // The next a reading is stamped 3 s plus `extra_ns` after b's
        // only one, 1 ms of it being the lag.
        m.clock.advance_nanos(3_000 * MS + extra_ns - MS);
        m.host.tick();
        assert_eq!(m.verdict(0), want, "extra {extra_ns} ns");
        assert_eq!(m.tier("a/x"), tier, "extra {extra_ns} ns");
        assert_eq!(m.states[1].borrow().polls, 1, "b was not polled again");
    }
}

/// One instrument withheld (it will not open): the other waits out its
/// time and is released unverified, with the pair waiting. A clock that
/// moves while the host works changes nothing about that.
#[test]
fn regression_346_a_withheld_partner_leaves_the_reading_unverified_on_a_moving_clock() {
    let mut m = many(&two_with(2_000, 3_000, 1_000, 1_000), &["5.0", "5.0"]);
    for s in &m.states {
        s.borrow_mut().lag_before_ns = MS;
    }
    m.states[1].borrow_mut().open_fails = true;
    m.host.tick();
    assert_eq!(m.host.held(), 1);
    assert!(m.host.pairs()[0].last().is_none());
    m.clock.advance_nanos(2_100 * MS);
    m.host.tick();
    assert_eq!(m.verdict(0), PairVerdict::Waiting(PairSide::B));
    assert_eq!(m.tier("a/x"), Trust::Unverified);
    assert_eq!(m.host.readings_made().1, 0, "nothing was measured");
}

/// The system clock steps between a reading's stamp and the pair check.
/// A step back puts a reading in the future: refused, never corroborated.
/// A step forward ages it: still fine up to the age window, refused past
/// it. Each row is (step after a's stamp, expected).
#[test]
fn regression_346_a_clock_step_between_the_stamp_and_the_check_is_judged_by_the_window() {
    for (step_ns, want, tier) in [
        (
            -3_000 * MS,
            PairVerdict::NotComparable(NotComparable::Stale),
            Trust::Unverified,
        ),
        (
            -1,
            PairVerdict::NotComparable(NotComparable::Stale),
            Trust::Unverified,
        ),
        (0, PairVerdict::Agree, Trust::Measured),
        (1, PairVerdict::Agree, Trust::Measured),
        (3_000 * MS, PairVerdict::Agree, Trust::Measured),
        (
            3_000 * MS + 1,
            PairVerdict::NotComparable(NotComparable::Stale),
            Trust::Unverified,
        ),
        (
            3_600_000 * MS,
            PairVerdict::NotComparable(NotComparable::Stale),
            Trust::Unverified,
        ),
    ] {
        let mut m = many(&two_with(60_000, 3_000, 1_000, 1_000), &["5.0", "5.0"]);
        m.states[0].borrow_mut().step_after_ns = step_ns;
        m.host.tick();
        assert_eq!(m.verdict(0), want, "step {step_ns} ns");
        assert_eq!(m.tier("a/x"), tier, "step {step_ns} ns");
        assert_eq!(m.tier("b/x"), tier, "step {step_ns} ns");
    }
}

const SHARED: &str = r#"
[host]
poll_ms = 1000
[[instrument]]
id = "a"
kind = "brain"
[[instrument]]
id = "b"
kind = "brain"
[[instrument]]
id = "c"
kind = "brain"
poll_ms = 3600000
[[pair]]
name = "ab"
a = "a/x"
b = "b/x"
relative_ppm = 0
absolute = "0.5"
max_skew_ms = 2000
max_age_ms = 3000
[[pair]]
name = "ac"
a = "a/x"
b = "c/x"
relative_ppm = 0
absolute = "0.5"
max_skew_ms = 60000
max_age_ms = 3000
"#;

/// Two pairs sharing instrument `a`, on a moving clock. When both partners
/// agree, all three readings are measured; when one disagrees, none is; and
/// when one partner's reading is too old (its instrument polls rarely), that
/// pair is not comparable and gives no vote, while the pair that is fresh
/// still decides on its own.
#[test]
fn regression_346_two_pairs_sharing_an_instrument_on_a_moving_clock() {
    // Both agree.
    let mut m = many(SHARED, &["25.1", "25.3", "25.2"]);
    for s in &m.states {
        s.borrow_mut().lag_before_ns = MS;
    }
    m.host.tick();
    assert_eq!(m.host.pairs()[0].counts(), (1, 0, 0));
    assert_eq!(m.host.pairs()[1].counts(), (1, 0, 0));
    assert_eq!(m.host.readings_made(), (3, 3));

    // One disagrees: a disagreed with c, b agreed with a, nobody is measured.
    let mut m = many(SHARED, &["25.1", "25.3", "31.0"]);
    for s in &m.states {
        s.borrow_mut().lag_before_ns = MS;
    }
    m.host.tick();
    assert_eq!(m.host.pairs()[0].counts(), (1, 0, 0));
    assert_eq!(m.host.pairs()[1].counts(), (0, 1, 0));
    assert_eq!(m.host.readings_made(), (3, 0));

    // c's reading ages out of the window; a and b keep agreeing.
    let mut m = many(SHARED, &["25.1", "25.3", "25.2"]);
    for s in &m.states {
        s.borrow_mut().lag_before_ns = MS;
    }
    m.host.tick();
    assert_eq!(m.host.readings_made(), (3, 3));
    // c stays at 25.2, so a stale c can not be what makes `ac` agree again.
    m.clock.advance_nanos(3_500 * MS);
    m.host.tick();
    assert_eq!(m.host.pairs()[0].counts(), (2, 0, 0));
    assert_eq!(
        m.host.pairs()[1].counts(),
        (1, 0, 1),
        "c's old reading is stale: not comparable"
    );
    assert_eq!(
        m.verdict(1),
        PairVerdict::NotComparable(NotComparable::Stale)
    );
    assert_eq!(m.states[2].borrow().polls, 1, "c was not polled again");
    // a and b still agree with each other, so they are measured; c's only
    // reading is the one from the first tick.
    assert_eq!(m.tier("a/x"), Trust::Measured);
    assert_eq!(m.tier("b/x"), Trust::Measured);

    // If instead b is the one that went stale, a has no fresh partner in `ab`
    // and its only fresh vote is `ac`, which is not available either: nothing
    // earns Measured from stale values alone.
    let mut m = many(
        &SHARED.replace(
            "id = \"b\"\nkind = \"brain\"",
            "id = \"b\"\nkind = \"brain\"\npoll_ms = 3600000",
        ),
        &["25.1", "25.3", "25.2"],
    );
    m.host.tick();
    m.clock.advance_nanos(3_500 * MS);
    m.host.tick();
    assert_eq!(
        m.verdict(0),
        PairVerdict::NotComparable(NotComparable::Stale)
    );
    assert_eq!(
        m.verdict(1),
        PairVerdict::NotComparable(NotComparable::Stale)
    );
    assert_eq!(m.tier("a/x"), Trust::Unverified);
}
