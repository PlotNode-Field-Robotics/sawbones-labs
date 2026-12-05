//! The OWON XDM1241 driver (#534, step 2) under the daemon's supervisor:
//! the real driver code in its own process behind `saw-driver-launch`, both
//! sandbox stages, the real SCPI safety table, and the reader crate's
//! simulated meter as the link the host holds. These are the meter's
//! behaviour tests, through the driver in sim mode.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use saw_driver_owon_xdm::MANIFEST;
use sawbones_driver_host::{
    sha256_hex, Admission, AdmittedDriver, HostLink, Limits, LinkSet, RemoteConfig,
    RemoteInstrument, RemoteState, ScpiMeterTable, SpawnSpec,
};
use sawbones_instrument::{
    ConfigChange, ConfigEffect, Configurable, HealthState, Instrument, InstrumentError,
    InstrumentKind,
};
use sawbones_reading::Ident;
use sawbones_xdm1241::protocol::{Function, Rate};
use sawbones_xdm1241::{SimControl, SimMeter};

const DRIVER: &str = env!("CARGO_BIN_EXE_owon-xdm-under-test");
const LAUNCHER: &str = env!("CARGO_BIN_EXE_saw-driver-launch");

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "saw-owon-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Rig {
    _dir: TempDir,
    inst: RemoteInstrument,
    meter: SimControl,
}

fn driver(dir: &TempDir) -> Arc<AdmittedDriver> {
    let manifest_path = dir.path().join("manifest.json");
    std::fs::write(&manifest_path, MANIFEST).unwrap();
    Arc::new(
        AdmittedDriver::load(&Admission {
            name: "owon.xdm".into(),
            version: "0.1.0".into(),
            exe_path: PathBuf::from(DRIVER),
            exe_sha256: sha256_hex(&std::fs::read(DRIVER).unwrap()),
            manifest_path,
            manifest_sha256: sha256_hex(MANIFEST.as_bytes()),
        })
        .unwrap(),
    )
}

fn limits() -> Limits {
    Limits {
        startup_deadline: Duration::from_secs(10),
        request_deadline: Duration::from_secs(10),
        close_deadline: Duration::from_millis(500),
        restart_floor: Duration::from_millis(100),
        restart_cap: Duration::from_millis(400),
        ..Limits::default()
    }
}

/// The driver in normal mode, with the simulated meter as the link the host
/// holds: every command the reader sends goes through a `link_call`, the
/// host's frame builder and the safety table.
fn rig_with(args: &[&str], settings: &[(&str, &str)], with_link: bool) -> Rig {
    let dir = TempDir::new();
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let sim = SimMeter::new();
    let meter = sim.control();
    meter.set_primary_reply(b"5.0123E+00");
    let links = if with_link {
        LinkSet::new().with("port", HostLink::Serial(Box::new(sim)))
    } else {
        LinkSet::new()
    };
    let mut config = RemoteConfig::new(
        Ident::new("meter").unwrap(),
        InstrumentKind::Multimeter,
        driver(&dir),
        SpawnSpec {
            launcher: PathBuf::from(LAUNCHER),
            work_dir: work,
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            spawner_socket: None,
        },
        links,
    );
    config.limits = limits();
    config.write_check = Box::new(ScpiMeterTable::builtin().unwrap());
    config.settings = settings
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    let inst = RemoteInstrument::new(config).unwrap();
    Rig {
        _dir: dir,
        inst,
        meter,
    }
}

fn rig() -> Rig {
    rig_with(&[], &[], true)
}

fn change(setting: &str, value: &str) -> ConfigChange {
    ConfigChange {
        setting: Ident::new(setting).unwrap(),
        value: Ident::new(value).unwrap(),
    }
}

/// The frames the simulated meter received since `before`, as text.
fn received_since(meter: &SimControl, before: usize) -> Vec<String> {
    meter
        .received()
        .split_off(before)
        .into_iter()
        .map(|l| String::from_utf8_lossy(&l).trim_end().to_owned())
        .collect()
}

#[test]
fn the_meter_is_identified_and_read_through_the_driver() {
    let mut r = rig();
    let id = r.inst.identify().unwrap();
    assert!(id.model.as_ref().unwrap().fenced().contains("XDM1241"));
    assert_eq!(r.inst.state(), RemoteState::Serving);
    let obs = r.inst.poll().unwrap();
    assert_eq!(obs.len(), 1);
    assert_eq!(obs[0].source_id.as_str(), "meter/primary");
    assert_eq!(obs[0].quantity.as_str(), "volt_dc");
    assert_eq!(obs[0].unit.as_ref().unwrap().as_str(), "V");
    assert_eq!(obs[0].value.text(), "5.0123");
    assert_eq!(r.inst.health().state, HealthState::Ok);
    assert_eq!(r.inst.stats().refused_writes, 0);
    // Only queries reached the meter, and no set command.
    assert!(r.meter.received_count() > 0);
    assert!(!r.meter.received_stimulus_set());
    assert!(r
        .meter
        .received()
        .iter()
        .all(|l| l.ends_with(b"?\n") || l.ends_with(b"?")));
}

#[test]
fn the_sub_display_and_every_function_give_their_own_quantity() {
    let mut r = rig();
    r.inst.identify().unwrap();
    r.meter
        .set_secondary(Some((Function::Freq, b"5.0E+01".as_slice())));
    let obs = r.inst.poll().unwrap();
    let names: Vec<&str> = obs.iter().map(|o| o.source_id.as_str()).collect();
    assert_eq!(names, ["meter/primary", "meter/secondary"]);
    assert_eq!(obs[1].quantity.as_str(), "freq");
    // The dial moves to resistance: the primary channel is now ohms, which
    // the manifest allows on that channel and the host accepts.
    r.meter.set_function(Function::Res);
    r.meter.set_secondary(None);
    r.meter.set_primary_reply(b"1.0E+03");
    let obs = r.inst.poll().unwrap();
    assert_eq!(obs[0].quantity.as_str(), "res");
    assert_eq!(obs[0].value.text(), "1000");
    assert_eq!(r.inst.stats().dropped_observations, 0);
}

#[test]
fn an_instrument_only_function_change_is_made_and_read_back() {
    let mut r = rig();
    r.inst.identify().unwrap();
    r.inst.poll().unwrap();
    assert_eq!(
        r.inst.effect_of(&change("function", "volt_ac")).unwrap(),
        ConfigEffect::InstrumentOnly
    );
    let before = r.meter.received_count();
    let out = r.inst.configure(&change("function", "volt_ac")).unwrap();
    assert!(out.confirmed);
    assert_eq!(r.meter.function(), Function::VoltAc);
    let sent = received_since(&r.meter, before);
    assert!(sent.contains(&"CONF:VOLT:AC".to_owned()), "{sent:?}");
    assert_eq!(r.inst.stats().refused_writes, 0);
}

#[test]
fn stimulus_functions_are_classed_by_the_manifest_and_never_reach_the_meter() {
    let mut r = rig();
    r.inst.identify().unwrap();
    r.inst.poll().unwrap();
    for f in Function::ALL {
        let want = f.effect();
        assert_eq!(
            r.inst.effect_of(&change("function", f.name())).unwrap(),
            want,
            "{}",
            f.name()
        );
    }
    // Even if the host were told to allow a stimulus, the driver has no
    // frame for it and the table would refuse the bytes: the meter never
    // receives a set line for it.
    for f in [
        Function::Res,
        Function::CurrDc,
        Function::Cap,
        Function::Diode,
    ] {
        let _ = r.inst.configure(&change("function", f.name()));
    }
    assert!(!r.meter.received_stimulus_set());
    assert_eq!(r.meter.function(), Function::VoltDc);
}

#[test]
fn range_and_rate_changes_are_made_on_voltage_and_read_back() {
    let mut r = rig();
    r.inst.identify().unwrap();
    r.inst.poll().unwrap();
    assert_eq!(r.inst.dial_effect(), Some(ConfigEffect::InstrumentOnly));
    let out = r.inst.configure(&change("rate", "fast")).unwrap();
    assert!(out.confirmed);
    assert_eq!(r.meter.rate(), Rate::Fast);
    let out = r.inst.configure(&change("range", "5V")).unwrap();
    assert!(out.confirmed);
    assert!(!r.meter.auto_range());
    assert_eq!(r.meter.range_number(), 3);
    let out = r.inst.configure(&change("range", "auto")).unwrap();
    assert!(out.confirmed);
    assert!(r.meter.auto_range());
    assert!(matches!(
        r.inst.effect_of(&change("range", "42parsecs")),
        Err(InstrumentError::Unsupported(_))
    ));
}

#[test]
fn the_dial_check_is_answered_from_the_drivers_reported_function() {
    let mut r = rig();
    r.inst.identify().unwrap();
    // Unknown before any poll.
    assert_eq!(r.inst.dial_effect(), None);
    r.inst.poll().unwrap();
    assert_eq!(r.inst.dial_effect(), Some(ConfigEffect::InstrumentOnly));
    // A person turns the dial to each function; the next poll reports it.
    // (A small value: it must be inside every function's bounds in the
    // manifest, capacitance included.)
    r.meter.set_primary_reply(b"1.0E-03");
    for f in Function::ALL {
        r.meter.set_function(f);
        r.inst.poll().unwrap();
        assert_eq!(r.inst.dial_effect(), Some(f.effect()), "{}", f.name());
    }
    // A failed poll leaves it unknown, not at the old value.
    r.meter.silence_next(1000);
    assert!(r.inst.poll().is_err());
    assert_eq!(r.inst.dial_effect(), None);
}

#[test]
fn a_dial_that_moved_since_the_last_reading_stops_a_range_change() {
    let mut r = rig();
    r.inst.identify().unwrap();
    r.inst.poll().unwrap();
    // The person turns the dial to resistance and the host has not read yet:
    // the driver asks FUNC? first and refuses; nothing is set. The reason
    // survives the wire as the meter's own words.
    r.meter.set_function(Function::Res);
    let before = r.meter.received_count();
    let err = r.inst.configure(&change("range", "500Ohm")).unwrap_err();
    assert_eq!(
        err,
        InstrumentError::Unsupported(sawbones_instrument::DIAL_MOVED)
    );
    let sent = received_since(&r.meter, before);
    assert!(
        sent.iter().all(|l| l.ends_with('?')),
        "only questions: {sent:?}"
    );
}

#[test]
fn the_meter_runs_in_the_drivers_own_sim_mode_with_no_link() {
    let mut r = rig_with(&["--sim"], &[], false);
    let id = r.inst.identify().unwrap();
    assert!(id.model.as_ref().unwrap().fenced().contains("XDM1241"));
    let obs = r.inst.poll().unwrap();
    assert_eq!(obs[0].value.text(), "5.0123");
    assert_eq!(r.inst.dial_effect(), Some(ConfigEffect::InstrumentOnly));
    assert!(
        r.inst
            .configure(&change("function", "freq"))
            .unwrap()
            .confirmed
    );
    assert!(
        r.inst
            .configure(&change("rate", "medium"))
            .unwrap()
            .confirmed
    );
    // The host's own simulated meter was never touched.
    assert_eq!(r.meter.received_count(), 0);
}

#[test]
fn the_operator_sets_the_temperature_unit_and_unknown_settings_are_refused() {
    let mut r = rig_with(&[], &[("temp_unit", "celsius")], true);
    r.inst.identify().unwrap();
    r.meter.set_function(Function::Temp);
    r.meter.set_primary_reply(b"2.51E+01");
    let obs = r.inst.poll().unwrap();
    assert_eq!(obs[0].quantity.as_str(), "temp");
    assert_eq!(obs[0].unit.as_ref().unwrap().as_str(), "\u{b0}C");
    // Without it the reading carries no unit, and the manifest allows that.
    let mut r = rig();
    r.inst.identify().unwrap();
    r.meter.set_function(Function::Temp);
    r.meter.set_primary_reply(b"2.51E+01");
    let obs = r.inst.poll().unwrap();
    assert!(obs[0].unit.is_none());
    assert_eq!(r.inst.stats().dropped_observations, 0);
    // An operator setting the driver does not know stops the open.
    let mut r = rig_with(&[], &[("surprise", "1")], true);
    assert!(r.inst.identify().is_err());
}
