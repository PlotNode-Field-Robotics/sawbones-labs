//! Regression tests for the safety findings in issue #323 against this crate.
//! Synthetic data only; no device, no network, no wall clock.

use std::io;
use std::sync::Arc;
use std::time::Duration;

use sawbones_instrument::{
    HealthState, Instrument, InstrumentError, ManualClock, ScriptedLink, Step,
};
use sawbones_reading::{Ident, UtcNanos};
use sawbones_xdm1241::{ChannelStatus, Function, Settings, SimControl, SimMeter, Xdm1241};

const IDN: &str = "OWON,XDM1241,00000001,V4.3.0,3";
const OTHER_IDN: &[u8] = b"OWON,XDM1241,00000002,V4.3.0,3";

fn settings(identity_check_every: u32) -> Settings {
    Settings {
        read_timeout: Duration::from_millis(100),
        max_empty_reads: 2,
        drain_timeout: Duration::from_millis(5),
        timestamp_uncertainty_ns: 250_000_000,
        identity_check_every,
        temp_unit: None,
    }
}

fn meter<L: sawbones_instrument::Link>(link: L, every: u32) -> Xdm1241<L> {
    Xdm1241::new(
        Ident::new("xdm1241").unwrap(),
        "meter",
        link,
        Arc::new(ManualClock::new(UtcNanos::from_unix_nanos(0))),
    )
    .unwrap()
    .with_settings(settings(every))
}

fn sim(every: u32) -> (Xdm1241<SimMeter>, SimControl) {
    let s = SimMeter::new();
    let c = s.control();
    (meter(s, every), c)
}

fn idn_count(c: &SimControl) -> usize {
    c.received()
        .iter()
        .filter(|l| l.as_slice() == b"*IDN?")
        .count()
}

fn ex(cmd: &str) -> Step {
    Step::Expect(format!("{cmd}\n").into_bytes())
}

fn rep(text: &str) -> Step {
    Step::Reply(format!("{text}\r\n").into_bytes())
}

// ---- Finding 1: no way to reach the link mutably ---------------------------

/// The source of `Xdm1241`. The reader's public surface is pinned here: a new
/// public method, a mutable accessor to the link or a second write path fails
/// this test. The compile-fail doc-tests on `Xdm1241` pin the same from the
/// outside.
const READER_SRC: &str = include_str!("../src/reader.rs");

/// The reader's code without its comments (the doc comments hold the
/// compile-fail examples, which name the banned calls on purpose).
fn reader_code() -> String {
    READER_SRC
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn regression_323_no_mutable_link_access() {
    let code = reader_code();
    // Every public function in the reader module, by name.
    let mut public: Vec<&str> = code
        .lines()
        .map(str::trim_start)
        .filter_map(|l| {
            l.strip_prefix("pub fn ")
                .or_else(|| l.strip_prefix("pub const fn "))
        })
        .map(|rest| rest.split(['(', '<']).next().unwrap_or(""))
        .collect();
    public.sort_unstable();
    assert_eq!(
        public,
        [
            "any_overload",
            "first_identity",
            "last_poll",
            "link",
            "new",
            "settings",
            "spelling",
            "with_settings",
        ],
        "the reader's public functions changed: check that none of them can send bytes or reach the link mutably"
    );

    // No mutable borrow of the link escapes, in any form.
    for banned in [
        "&mut self.link",
        "-> &mut",
        "&mut L",
        "link_mut",
        "into_link",
    ] {
        assert!(!code.contains(banned), "{banned}");
    }

    // Exactly one write to the link, in `send`, which takes only a
    // `&'static` command from this crate.
    assert_eq!(code.matches(".write_all(").count(), 1);
    let send_at = code
        .find("fn send(&mut self, command: &'static [u8])")
        .expect("send takes a static command");
    let write_at = code.find(".write_all(").unwrap();
    let next_fn = code[send_at + 1..]
        .find("\n    fn ")
        .map_or(code.len(), |i| send_at + 1 + i);
    assert!(send_at < write_at && write_at < next_fn);
    // `send` and `query` are private.
    assert!(!code.contains("pub fn send"));
    assert!(!code.contains("pub fn query"));
    assert!(!code.contains("pub fn set("));
}

#[test]
fn regression_323_a_session_sends_only_the_fixed_commands() {
    // Whatever the test does through its control handle, the meter only ever
    // receives this crate's own lines.
    let (mut m, c) = sim(2);
    for _ in 0..5 {
        m.poll().unwrap();
    }
    c.set_identity(OTHER_IDN);
    let _ = m.poll();
    let _ = m.poll();
    assert!(c.received_only(&[b"*IDN?", b"FUNC?", b"MEAS1?", b"FUNC2?"]));
}

// ---- Finding 2: the sub display's function is asked again -----------------

#[test]
fn regression_323_secondary_function_rechecked() {
    let (mut m, c) = sim(1000);
    m.identify().unwrap();
    c.set_secondary(Some((Function::Freq, b"5.0000E+01".as_slice())));
    // The poll sends FUNC?, MEAS1?, FUNC2?, MEAS2?, ...: the sub display
    // changes to period as MEAS2? arrives, after FUNC2? said frequency.
    c.change_secondary_after(4, Some(Function::Period));
    let obs = m.poll().unwrap();
    assert_eq!(obs.len(), 1, "the secondary reading must not be served");
    assert_eq!(obs[0].source_id.as_str(), "xdm1241/primary");
    let r = m.last_poll();
    assert_eq!(r.primary, ChannelStatus::Value);
    assert_eq!(r.secondary, ChannelStatus::FunctionChanged);
    assert_eq!(c.received().last().unwrap(), b"FUNC2?");
    // A dial-or-button change is not a fault of the meter.
    assert_eq!(m.health().state, HealthState::Ok);

    // Unchanged on the next poll: served, as period.
    let obs = m.poll().unwrap();
    assert_eq!(obs.len(), 2);
    assert_eq!(obs[1].quantity.as_str(), "period");
}

#[test]
fn regression_323_secondary_function_rechecked_exact_bytes() {
    let mut m = meter(
        ScriptedLink::new([
            ex("*IDN?"),
            rep(IDN),
            ex("FUNC?"),
            rep("VOLT AC"),
            ex("MEAS1?"),
            rep("1.2E+01"),
            ex("FUNC2?"),
            rep("FREQ"),
            ex("MEAS2?"),
            rep("5.0E+01"),
            ex("FUNC?"),
            rep("VOLT AC"),
            ex("FUNC2?"),
            rep("NONe"),
        ]),
        1000,
    );
    let obs = m.poll().unwrap();
    assert_eq!(obs.len(), 1);
    assert_eq!(m.last_poll().secondary, ChannelStatus::FunctionChanged);
    assert!(m.link().is_finished());

    // A recheck that cannot be read fails the poll: nothing half-checked is
    // served.
    let mut m = meter(
        ScriptedLink::new([
            ex("*IDN?"),
            rep(IDN),
            ex("FUNC?"),
            rep("VOLT AC"),
            ex("MEAS1?"),
            rep("1.2E+01"),
            ex("FUNC2?"),
            rep("FREQ"),
            ex("MEAS2?"),
            rep("5.0E+01"),
            ex("FUNC?"),
            rep("VOLT AC"),
            ex("FUNC2?"),
        ]),
        1000,
    );
    assert!(matches!(m.poll(), Err(InstrumentError::Timeout { .. })));
}

// ---- Finding 3: identity is checked again ----------------------------------

#[test]
fn regression_323_identity_rechecked_every_n_polls() {
    let (mut m, c) = sim(3);
    // The first poll identifies; the next two do not ask again.
    for _ in 0..3 {
        m.poll().unwrap();
    }
    assert_eq!(idn_count(&c), 1);
    // The fourth asks again.
    m.poll().unwrap();
    assert_eq!(idn_count(&c), 2);

    // A meter swapped on the same port is caught within three polls.
    c.set_identity(OTHER_IDN);
    let mut served_after_swap = 0;
    let mut caught = false;
    for _ in 0..3 {
        match m.poll() {
            Ok(_) => served_after_swap += 1,
            Err(e) => {
                assert_eq!(e, InstrumentError::IdentityChanged);
                caught = true;
                break;
            }
        }
    }
    assert!(caught);
    assert!(served_after_swap < 3);
    let h = m.health();
    assert_eq!(h.state, HealthState::Faulted);
    assert!(h.identity_changed);

    // Latched, even if the first meter comes back: nothing more is sent.
    c.set_identity(IDN.as_bytes());
    let sent = c.received_count();
    assert_eq!(m.poll(), Err(InstrumentError::IdentityChanged));
    assert_eq!(m.identify(), Err(InstrumentError::IdentityChanged));
    assert_eq!(c.received_count(), sent);
}

#[test]
fn regression_323_identity_check_cannot_be_turned_off() {
    let (mut m, c) = sim(0);
    for n in 1..=3 {
        m.poll().unwrap();
        assert_eq!(idn_count(&c), n);
    }
}

#[test]
fn regression_323_identity_rechecked_after_a_timeout() {
    let (mut m, c) = sim(1000);
    m.poll().unwrap();
    c.silence_next(1);
    assert!(matches!(m.poll(), Err(InstrumentError::Timeout { .. })));
    // The meter is swapped while the link was silent.
    c.set_identity(OTHER_IDN);
    assert_eq!(m.poll(), Err(InstrumentError::IdentityChanged));
    assert_eq!(m.health().state, HealthState::Faulted);
}

#[test]
fn regression_323_identity_rechecked_after_a_bad_reply() {
    let (mut m, c) = sim(1000);
    m.poll().unwrap();
    c.set_primary_reply(b"garbage");
    assert!(matches!(m.poll(), Err(InstrumentError::Malformed(_))));
    c.set_primary_reply(b"1.0E+00");
    let before = idn_count(&c);
    m.poll().unwrap();
    assert_eq!(idn_count(&c), before + 1);
}

#[test]
fn regression_323_identity_rechecked_after_a_link_error() {
    let mut m = meter(
        ScriptedLink::new([
            ex("*IDN?"),
            rep(IDN),
            ex("FUNC?"),
            Step::Fail(io::ErrorKind::BrokenPipe),
            // Reconnected to a different meter: asked before any reading.
            ex("*IDN?"),
            Step::Reply(b"OWON,XDM1241,00000002,V4.3.0,3\r\n".to_vec()),
        ]),
        1000,
    );
    m.identify().unwrap();
    assert!(matches!(m.poll(), Err(InstrumentError::Io(_))));
    assert_eq!(m.poll(), Err(InstrumentError::IdentityChanged));
    assert!(m.link().is_finished());

    // And after a failed configure, before the next set command.
    let mut m = meter(
        ScriptedLink::new([
            ex("*IDN?"),
            rep(IDN),
            ex("FUNC?"),
            rep("VOLT DC"),
            ex("RATE F"),
            rep("WHAT"),
            ex("*IDN?"),
            rep(IDN),
            ex("FUNC?"),
            rep("VOLT DC"),
            ex("RATE F"),
            rep("OK"),
            ex("RATE?"),
            rep("F"),
        ]),
        1000,
    );
    m.identify().unwrap();
    let fast = sawbones_instrument::ConfigChange {
        setting: Ident::new("rate").unwrap(),
        value: Ident::new("fast").unwrap(),
    };
    use sawbones_instrument::Configurable;
    assert!(matches!(
        m.configure(&fast),
        Err(InstrumentError::Malformed(_))
    ));
    assert!(m.configure(&fast).unwrap().confirmed);
    assert!(m.link().is_finished());
}

#[test]
fn a_refused_request_does_not_force_a_new_identify() {
    // `Unsupported` is this reader refusing before sending: the meter did
    // nothing wrong, so no extra `*IDN?`.
    let (mut m, c) = sim(1000);
    m.poll().unwrap();
    let bad = sawbones_instrument::ConfigChange {
        setting: Ident::new("relay").unwrap(),
        value: Ident::new("close").unwrap(),
    };
    use sawbones_instrument::Configurable;
    assert!(matches!(
        m.configure(&bad),
        Err(InstrumentError::Unsupported(_))
    ));
    m.poll().unwrap();
    assert_eq!(idn_count(&c), 1);
}
