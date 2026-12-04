//! Write faults, driven through the real driver over a real pseudo-terminal.
//!
//! The fake meter's link is opened the way the host opens it
//! (`sawbones-serial` `Port::open` on `DIR/dev/meter`), the real `Xdm1241`
//! driver is built over it, and `configure` is called for an instrument-only
//! change. Each fault is aimed at the next set line. Two records are
//! compared: what the driver says (`Ok` confirmed, `Ok` not confirmed, or an
//! error) and the simulator's **effect log**, the ground truth of what the
//! simulated meter actually applied, in order, written by the simulator and
//! not reachable through the link.
//!
//! The design (`docs/triage-ax-design.md`) needs a guarantee proved by
//! read-back over links that drop, on a meter whose dial a person can turn
//! (section 18: the fault-injecting simulator comes before any real
//! instrument is written to). The rules these tests hold the driver to:
//!
//! - 9.1: the driver checks before a change and reads back after; a person
//!   can turn the dial; a replug may bring the meter back in its power-on
//!   state and the identity is checked again.
//! - 9.4: a receipt says `verified_self_reported` only when the read-back
//!   confirms; a change that was sent and neither confirmed nor contradicted
//!   is `unknown`, never confirmed.
//! - 9.6: after a lost reply the intent is settled by reading the
//!   instrument, so the driver must say plainly that it does not know.
//!
//! The fake only answers; nothing here sends a byte the host would not. Every
//! test also asserts the meter received only fixed queries and
//! instrument-only set lines, and never a stimulus set line.

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sawbones_bench_fakes::{Device, FakeBench, Fault, Options};
use sawbones_instrument::{ConfigChange, Configurable, InstrumentError, SystemClock};
use sawbones_reading::Ident;
use sawbones_serial::{Port, SerialSettings};
use sawbones_xdm1241::{Effect, EffectCause, Function, Rate, Xdm1241};

/// The longest a test waits for the device thread to do something.
const WAIT_BOUND: Duration = Duration::from_secs(10);

/// Removes the bench directory when the test ends (declared before the
/// bench, so it is dropped after it).
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn bench(name: &str) -> (TempDir, FakeBench) {
    let dir = std::env::temp_dir().join(format!("sbw-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let guard = TempDir(dir.clone());
    let bench = FakeBench::create(&dir, &Options::default()).expect("create the fake bench");
    (guard, bench)
}

/// The real driver over the real pseudo-terminal at `DIR/dev/meter`.
fn driver(dir: &Path) -> Xdm1241<Port> {
    let settings = SerialSettings::parse("115200-8N1").expect("settings");
    let port = Port::open(dir.join("dev/meter"), &settings).expect("open the meter's port");
    Xdm1241::new(
        Ident::new("meter").expect("id"),
        "meter",
        port,
        Arc::new(SystemClock),
    )
    .expect("the driver")
}

fn change(setting: &str, value: &str) -> ConfigChange {
    ConfigChange {
        setting: Ident::new(setting).expect("setting"),
        value: Ident::new(value).expect("value"),
    }
}

fn inject(bench: &FakeBench, line: &str) {
    let fault = Fault::parse(line).expect("a fault line");
    bench.inject(&fault).expect("inject");
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT_BOUND;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// `(setting, before, after)` of every entry, for comparing.
fn shape(effects: &[Effect]) -> Vec<(&'static str, String, String)> {
    effects
        .iter()
        .map(|e| (e.setting, e.before.clone(), e.after.clone()))
        .collect()
}

fn command(line: &[u8]) -> EffectCause {
    EffectCause::Command(line.to_vec())
}

/// Whatever else happened, the meter was only queried and given
/// instrument-only set lines.
fn assert_instrument_only(bench: &FakeBench) {
    assert!(
        !bench.meter_received_stimulus_set(),
        "a stimulus set line reached the meter: {:?}",
        bench.meter_control().received()
    );
    assert!(
        bench.meter_received_only_instrument_only_lines(),
        "a line outside the allow-lists reached the meter: {:?}",
        bench.meter_control().received()
    );
}

/// Design 9.1 and 9.4: the set was applied, then the link dropped before any
/// reply. The driver cannot read back, so it must return an error, never
/// "confirmed" (the receipt is `unknown`, settled later by reading the
/// instrument, 9.6). The effect log shows the change really happened: exactly
/// one applied entry. This is the case a "success means nothing happened"
/// reading gets wrong.
#[test]
fn set_apply_then_drop_is_an_error_and_the_effect_log_shows_one_applied_change() {
    let (_dir, bench) = bench("applydrop");
    let mut d = driver(bench.dir());
    inject(&bench, "meter set-apply-then-drop");
    let result = d.configure(&change("function", "volt_ac"));
    assert!(result.is_err(), "expected an error, got {result:?}");
    let effects = bench.meter_effects();
    assert_eq!(
        shape(&effects),
        vec![("function", "volt_dc".to_owned(), "volt_ac".to_owned())]
    );
    assert_eq!(effects[0].cause, command(b"CONF:VOLT:AC"));
    assert_eq!(bench.meter_control().function(), Function::VoltAc);
    wait_until("the meter to be unplugged", || {
        !bench.plugged(Device::Meter)
    });
    assert_instrument_only(&bench);
}

/// Design 9.1 and 9.4: the link dropped on receipt and the set was never
/// applied. The driver returns an error (it does not know), and the effect
/// log is empty: the meter is unchanged. An error must not be read as "it
/// was applied" (9.6 settles it by reading the instrument).
#[test]
fn set_drop_before_apply_is_an_error_and_the_effect_log_is_empty() {
    let (_dir, bench) = bench("dropbefore");
    let mut d = driver(bench.dir());
    inject(&bench, "meter set-drop-before-apply");
    let result = d.configure(&change("function", "volt_ac"));
    assert!(result.is_err(), "expected an error, got {result:?}");
    assert!(
        bench.meter_effects().is_empty(),
        "{:?}",
        bench.meter_effects()
    );
    assert_eq!(bench.meter_control().function(), Function::VoltDc);
    wait_until("the meter to be unplugged", || {
        !bench.plugged(Device::Meter)
    });
    assert_instrument_only(&bench);
}

/// Design 9.4 and 9.6: the set was applied and no reply came. The driver
/// times out waiting for the acknowledgement and must return an error, not
/// "confirmed": it sent a change and could neither confirm nor contradict it
/// (`unknown`). The effect log shows the change was in fact applied, which is
/// why the intent has to be settled by reading the instrument.
#[test]
fn set_apply_no_ack_is_a_timeout_and_the_effect_log_shows_one_applied_change() {
    let (_dir, bench) = bench("noack");
    let mut d = driver(bench.dir());
    inject(&bench, "meter set-apply-no-ack");
    let result = d.configure(&change("function", "volt_ac"));
    assert!(
        matches!(result, Err(InstrumentError::Timeout { .. })),
        "expected a timeout, got {result:?}"
    );
    let effects = bench.meter_effects();
    assert_eq!(
        shape(&effects),
        vec![("function", "volt_dc".to_owned(), "volt_ac".to_owned())]
    );
    assert_eq!(effects[0].cause, command(b"CONF:VOLT:AC"));
    assert_instrument_only(&bench);
}

/// Design 9.1 ("reads back after") and 9.4 (`verified_self_reported` only on
/// a confirming read-back): a lying device answers `OK` and applies nothing.
/// The read-back contradicts the command, so the driver must not report
/// confirmed. The effect log is empty. The fault is one-shot: the same change
/// repeated is applied and confirmed, with one entry.
#[test]
fn set_ack_no_apply_is_not_confirmed_and_the_effect_log_is_empty() {
    let (_dir, bench) = bench("acknoapply");
    let mut d = driver(bench.dir());
    inject(&bench, "meter set-ack-no-apply");
    let result = d.configure(&change("function", "volt_ac"));
    assert!(
        matches!(&result, Ok(o) if !o.confirmed),
        "expected Ok with confirmed false, got {result:?}"
    );
    assert!(
        bench.meter_effects().is_empty(),
        "{:?}",
        bench.meter_effects()
    );
    assert_eq!(bench.meter_control().function(), Function::VoltDc);

    let again = d.configure(&change("function", "volt_ac"));
    assert!(
        matches!(&again, Ok(o) if o.confirmed),
        "the fault is one-shot; expected confirmed, got {again:?}"
    );
    let effects = bench.meter_effects();
    assert_eq!(
        shape(&effects),
        vec![("function", "volt_dc".to_owned(), "volt_ac".to_owned())]
    );
    assert_instrument_only(&bench);
}

/// Design 9.1: the meter refuses the set (`nOK`). The driver returns
/// `Rejected`, and the effect log is empty. The fault is one-shot: the same
/// change repeated is applied and confirmed.
#[test]
fn set_nak_is_rejected_and_the_effect_log_is_empty() {
    let (_dir, bench) = bench("nak");
    let mut d = driver(bench.dir());
    inject(&bench, "meter set-nak");
    let result = d.configure(&change("function", "volt_ac"));
    assert!(
        matches!(result, Err(InstrumentError::Rejected(_))),
        "expected Rejected, got {result:?}"
    );
    assert!(
        bench.meter_effects().is_empty(),
        "{:?}",
        bench.meter_effects()
    );
    assert_eq!(bench.meter_control().function(), Function::VoltDc);

    let again = d.configure(&change("function", "volt_ac"));
    assert!(
        matches!(&again, Ok(o) if o.confirmed),
        "the fault is one-shot; expected confirmed, got {again:?}"
    );
    assert_eq!(bench.meter_effects().len(), 1);
    assert_instrument_only(&bench);
}

/// Design 9.1 ("a person can turn the dial") and the third paragraph on
/// "a check is not a lock": the set is applied and acknowledged, then a hand
/// turns the dial to frequency before the read-back. The read-back shows the
/// panel's function, so the driver must not report the commanded function as
/// confirmed. The effect log tells the two apart: first the command, then the
/// `panel` change.
#[test]
fn set_then_panel_is_not_confirmed_and_the_log_names_the_panel() {
    let (_dir, bench) = bench("panel");
    let mut d = driver(bench.dir());
    inject(&bench, "meter set-then-panel freq");
    let result = d.configure(&change("function", "volt_ac"));
    assert!(
        matches!(&result, Ok(o) if !o.confirmed),
        "expected Ok with confirmed false, got {result:?}"
    );
    let effects = bench.meter_effects();
    assert_eq!(
        shape(&effects),
        vec![
            ("function", "volt_dc".to_owned(), "volt_ac".to_owned()),
            ("function", "volt_ac".to_owned(), "freq".to_owned()),
        ]
    );
    assert_eq!(effects[0].cause, command(b"CONF:VOLT:AC"));
    assert_eq!(effects[1].cause, EffectCause::Panel);
    assert_eq!(bench.meter_control().function(), Function::Freq);
    assert_instrument_only(&bench);
}

/// Design 9.1 ("a replug may come back in its power-on state; identity is
/// checked again") and 9.6: the meter is changed, the cable is pulled and
/// pushed back, and the meter returns in its power-on state. The effect log
/// shows `power_on` entries (function and rate back to the defaults), a
/// handle from before the replug cannot get a reply and never reports
/// confirmed, and a new driver identifies the meter again before it sets
/// anything and then confirms its change.
#[test]
fn replug_power_on_resets_the_meter_and_a_new_driver_identifies_it_again() {
    let (_dir, bench) = bench("poweron");
    let mut old = driver(bench.dir());
    let first = old.configure(&change("function", "volt_ac"));
    assert!(matches!(&first, Ok(o) if o.confirmed), "{first:?}");
    let second = old.configure(&change("rate", "fast"));
    assert!(matches!(&second, Ok(o) if o.confirmed), "{second:?}");
    assert_eq!(bench.meter_effects().len(), 2);

    inject(&bench, "meter replug-power-on");
    wait_until("the power-on entries", || {
        bench
            .meter_effects()
            .iter()
            .any(|e| e.cause == EffectCause::PowerOn)
    });
    wait_until("the meter to be plugged in again", || {
        bench.plugged(Device::Meter)
    });

    let control = bench.meter_control();
    assert_eq!(control.function(), Function::VoltDc);
    assert!(control.auto_range());
    assert_eq!(control.rate(), Rate::Slow);
    let effects = bench.meter_effects();
    assert_eq!(
        shape(&effects[2..]),
        vec![
            ("function", "volt_ac".to_owned(), "volt_dc".to_owned()),
            ("rate", "fast".to_owned(), "slow".to_owned()),
        ]
    );
    assert!(effects[2..].iter().all(|e| e.cause == EffectCause::PowerOn));
    assert_eq!(
        effects.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![1, 2, 3, 4]
    );

    // The handle from before the replug talks to a pseudo-terminal nobody
    // answers on any more.
    let stale = old.configure(&change("rate", "fast"));
    assert!(stale.is_err(), "expected an error, got {stale:?}");
    assert_eq!(bench.meter_effects().len(), 4);
    drop(old);

    // A new driver on the new pseudo-terminal asks who it is talking to
    // before it sets anything, then its change is read back and confirmed.
    let mut fresh = driver(bench.dir());
    assert!(fresh.first_identity().is_none());
    let result = fresh.configure(&change("rate", "fast"));
    assert!(matches!(&result, Ok(o) if o.confirmed), "{result:?}");
    assert!(fresh.first_identity().is_some());
    let effects = bench.meter_effects();
    assert_eq!(effects.len(), 5);
    assert_eq!(effects[4].cause, command(b"RATE F"));
    assert_eq!(effects[4].seq, 5);
    assert_instrument_only(&bench);
}

/// Design 9.1 ("the agent never sets a meter function that applies a
/// stimulus"): the no-stimulus guard reports a stimulus set line the meter
/// received (whether or not it applied it), and the allow-list helper refuses
/// it while accepting the instrument-only set lines and the fixed queries.
/// The lines are written to an in-process simulated meter, not through the
/// driver, which is never asked to send a stimulus line.
#[test]
fn the_no_stimulus_guard_flags_a_stimulus_set_line_and_the_allow_list_refuses_it() {
    use sawbones_instrument::Link;
    use sawbones_xdm1241::SimMeter;

    let mut sim = SimMeter::new();
    let control = sim.control();
    sim.write_all(b"CONF:VOLT:AC\n").expect("write");
    sim.write_all(b"RANGE 2\n").expect("write");
    assert!(!control.received_stimulus_set());
    assert!(control
        .received()
        .iter()
        .all(|l| sawbones_bench_fakes::is_allowed_instrument_only_line(l)));
    sim.write_all(b"CONF:RES\n").expect("write");
    assert!(control.received_stimulus_set());
    assert!(!sawbones_bench_fakes::is_allowed_instrument_only_line(
        b"CONF:RES"
    ));
    assert!(!sawbones_bench_fakes::is_allowed_instrument_only_line(
        b"CONF:CURR:DC"
    ));
    assert!(sawbones_bench_fakes::is_allowed_instrument_only_line(
        b"FUNC?"
    ));
}
