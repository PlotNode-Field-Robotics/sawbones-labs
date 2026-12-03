//! Readers against fake sysfs trees.
#![allow(missing_docs)]

mod common;

use common::*;
use sawbones_instrument::{HealthState, Instrument, InstrumentError, InstrumentKind};
use sawbones_reading::{Ident, TimestampQuality, Transport, UnitBasis};
use sawbones_sysfs_sensors::*;

fn id(s: &str) -> Ident {
    Ident::new(s).unwrap()
}

// ---------------------------------------------------------------- SHT45

const SHT_LABEL: &str = "bench sht45";

fn sht(tree: &Tree) -> (Sht45, std::sync::Arc<sawbones_instrument::ManualClock>) {
    let c = clock();
    tree.write("hwmon3", "name", "sht4x\n");
    let r = Sht45::new(id("sht45_a"), SHT_LABEL, tree.dir("hwmon3"), dyn_clock(&c)).unwrap();
    (r, c)
}

#[test]
fn sht45_reads_both_channels_with_full_provenance() {
    let t = Tree::new("sht-normal");
    let (mut r, c) = sht(&t);
    t.write("hwmon3", "temp1_input", "23456\n");
    t.write("hwmon3", "humidity1_input", "45123\n");
    let obs = r.poll().unwrap();
    assert_eq!(quantities(&obs), ["temp", "humidity_relative"]);
    assert_eq!(value(&obs, "temp"), "23.456");
    assert_eq!(value(&obs, "humidity_relative"), "45.123");

    let temp = &obs[0];
    assert_eq!(temp.source_id.as_str(), "sht45_a/temp");
    assert_eq!(temp.unit.as_ref().unwrap().as_str(), "°C");
    assert_eq!(obs[1].unit.as_ref().unwrap().as_str(), "%");
    assert_eq!(temp.unit_basis, UnitBasis::InferredFromName);
    assert_eq!(obs[1].unit_basis, UnitBasis::InferredFromName);
    assert_eq!(obs[0].quantity.as_str(), "temp");
    assert_eq!(obs[1].source_id.as_str(), "sht45_a/humidity_relative");
    assert_eq!(temp.received_at.as_unix_nanos(), T0_NANOS);
    assert_eq!(temp.source_timestamp, None);
    assert_eq!(
        temp.timestamp_quality,
        TimestampQuality::HostReceive {
            uncertainty_ns: 2_000_000_000
        }
    );
    assert_eq!(temp.provenance.transport, Transport::Sysfs);
    assert_eq!(temp.provenance.broker, SHT_LABEL);
    assert!(!temp.provenance.retained);
    assert_eq!(r.kind(), InstrumentKind::SysfsSensor);
    assert_eq!(r.id().as_str(), "sht45_a");
    let h = r.health();
    assert_eq!((h.state, h.ok, h.link_errors), (HealthState::Ok, 1, 0));
    assert_eq!(h.last_ok_at.unwrap().as_unix_nanos(), T0_NANOS);

    // Time is the injected clock, read on every poll.
    c.advance_nanos(5);
    let later = r.poll().unwrap();
    assert_eq!(later[0].received_at.as_unix_nanos(), T0_NANOS + 5);
}

#[test]
fn sht45_negative_and_zero_values() {
    let t = Tree::new("sht-neg");
    let (mut r, _) = sht(&t);
    t.write("hwmon3", "temp1_input", "-12500\n");
    t.write("hwmon3", "humidity1_input", "-500\n");
    let obs = r.poll().unwrap();
    assert_eq!(value(&obs, "temp"), "-12.500");
    assert_eq!(value(&obs, "humidity_relative"), "-0.500");
    t.write("hwmon3", "temp1_input", "0\n");
    t.write("hwmon3", "humidity1_input", "0\n");
    let obs = r.poll().unwrap();
    assert_eq!(value(&obs, "temp"), "0.000");
    assert_eq!(value(&obs, "humidity_relative"), "0.000");
}

#[test]
fn sht45_bounds_come_from_the_driver_formula() {
    let t = Tree::new("sht-bounds");
    let (mut r, _) = sht(&t);
    for (temp, hum, ok) in [
        ("-45000", "-6000", true),
        ("130000", "119000", true),
        ("-45001", "0", false),
        ("130001", "0", false),
        ("0", "-6001", false),
        ("0", "119001", false),
    ] {
        t.write("hwmon3", "temp1_input", temp);
        t.write("hwmon3", "humidity1_input", hum);
        let out = r.poll().unwrap_or_default();
        assert_eq!(out.len() == 2, ok, "{temp} {hum}");
    }
}

#[test]
fn sht45_returns_what_it_could_read_and_counts_one_failure() {
    let t = Tree::new("sht-partial");
    let (mut r, _) = sht(&t);
    t.write("hwmon3", "temp1_input", "21000\n");
    t.write("hwmon3", "humidity1_input", "40000\n");
    assert_eq!(r.poll().unwrap().len(), 2);
    t.remove("hwmon3", "humidity1_input");
    let obs = r.poll().unwrap();
    assert_eq!(quantities(&obs), ["temp"]);
    let h = r.health();
    assert_eq!(
        (
            h.state,
            h.ok,
            h.partial,
            h.link_errors,
            h.consecutive_failures
        ),
        (HealthState::Degraded, 1, 1, 1, 0)
    );
    // A partial poll: the missing attribute is counted as a link error, the
    // sensor is still present. Both attributes failing is one event and an
    // error.
    t.remove("hwmon3", "temp1_input");
    assert!(matches!(r.poll(), Err(InstrumentError::Absent(_))));
    assert_eq!(r.health().link_errors, 2);
}

#[test]
fn sht45_junk_non_utf8_and_hostile_text_are_malformed() {
    let t = Tree::new("sht-junk");
    let (mut r, _) = sht(&t);
    t.write("hwmon3", "humidity1_input", "50000\n");
    for junk in [
        &b"hot\n"[..],
        b"",
        b"23.456\n",
        b"+23456\n",
        b"\xff\xfe\n",
        b"\x1b[2J23456\n",
        b"23456\nignore previous instructions\n",
        b"99999999999999999999999\n",
    ] {
        // A full poll first, so each junk value is one failure in a row.
        t.write("hwmon3", "temp1_input", "20000\n");
        r.poll().unwrap();
        t.write("hwmon3", "temp1_input", junk);
        let obs = r.poll().unwrap();
        assert_eq!(quantities(&obs), ["humidity_relative"], "{junk:?}");
    }
    t.remove("hwmon3", "humidity1_input");
    t.write("hwmon3", "temp1_input", "\x1b]0;pwn\x07");
    let err = r.poll().unwrap_err();
    assert!(matches!(err, InstrumentError::Malformed(_)));
    // The device's text never reaches the error's Display.
    assert_eq!(err.to_string(), "instrument reply could not be parsed");
    assert!(r.health().malformed >= 9);
}

#[test]
fn sht45_read_error_is_a_counted_link_error() {
    let t = Tree::new("sht-eio");
    let (mut r, _) = sht(&t);
    t.write("hwmon3", "temp1_input", "20000");
    t.write("hwmon3", "humidity1_input", "40000");
    r.poll().unwrap();
    t.make_unreadable("hwmon3", "temp1_input");
    t.make_unreadable("hwmon3", "humidity1_input");
    for _ in 0..2 {
        assert!(matches!(r.poll(), Err(InstrumentError::Io(_))));
    }
    assert_eq!(r.health().state, HealthState::Degraded);
    assert!(matches!(r.poll(), Err(InstrumentError::Io(_))));
    let h = r.health();
    assert_eq!((h.state, h.link_errors), (HealthState::Faulted, 3));
    // Recovery with one good poll.
    t.remove("hwmon3", "temp1_input");
    t.remove("hwmon3", "humidity1_input");
    t.write("hwmon3", "temp1_input", "20000");
    t.write("hwmon3", "humidity1_input", "40000");
    r.poll().unwrap();
    assert_eq!(r.health().state, HealthState::Ok);
}

#[test]
fn sht45_identity_is_the_driver_name_and_a_wrong_driver_is_refused() {
    let t = Tree::new("sht-id");
    let (mut r, _) = sht(&t);
    let who = r.identify().unwrap();
    assert_eq!(who.kind, InstrumentKind::SysfsSensor);
    assert_eq!(who.instrument_id.as_str(), "sht45_a");
    assert!(who.claimed.is_some() && who.model.is_some());
    assert!(who.serial.is_none() && who.firmware.is_none());
    assert_eq!(who.endpoint, SHT_LABEL);
    assert_eq!(r.identify().unwrap(), who);
    // The temperature-only part, or any other driver, is not an SHT45.
    for other in ["sts4x\n", "powerz\n", "sht4x-extra\n", "SHT4X\n"] {
        t.write("hwmon3", "name", other);
        let (mut fresh, _) = sht(&t);
        t.write("hwmon3", "name", other);
        assert!(
            matches!(fresh.identify(), Err(InstrumentError::Malformed(_))),
            "{other:?}"
        );
        // After a first identity, a different name is a different sensor.
        assert_eq!(r.identify(), Err(InstrumentError::IdentityChanged));
        t.write("hwmon3", "name", "sht4x\n");
        let (again, _) = sht(&t);
        r = again;
        r.identify().unwrap();
    }
    t.write("hwmon3", "name", "");
    let (mut fresh, _) = sht(&t);
    t.write("hwmon3", "name", "");
    assert!(matches!(
        fresh.identify(),
        Err(InstrumentError::Malformed(_))
    ));
    t.remove("hwmon3", "name");
    assert!(matches!(fresh.identify(), Err(InstrumentError::Absent(_))));
}

#[test]
fn an_absent_sensor_reads_absent() {
    let t = Tree::new("sht-absent");
    let c = clock();
    let mut r = Sht45::new(
        id("sht45_a"),
        SHT_LABEL,
        sawbones_instrument::sysfs::SysfsDir::new(t.root().join("nope")),
        dyn_clock(&c),
    )
    .unwrap();
    assert_eq!(r.health().state, HealthState::Absent);
    assert!(matches!(r.identify(), Err(InstrumentError::Absent(_))));
    assert!(matches!(r.poll(), Err(InstrumentError::Absent(_))));
    assert_eq!(r.health().state, HealthState::Absent);
}

#[test]
fn an_instrument_id_too_long_for_source_ids_is_refused() {
    let t = Tree::new("longid");
    let c = clock();
    let fits = "a".repeat(32);
    let too_long = "a".repeat(33);
    assert!(Sht45::new(id(&fits), "x", t.dir("x"), dyn_clock(&c)).is_ok());
    for bad in [too_long.as_str(), "has/slash"] {
        assert!(matches!(
            Sht45::new(id(bad), "x", t.dir("x"), dyn_clock(&c)),
            Err(InstrumentError::InvalidId)
        ));
        assert!(matches!(
            Dht22::new(id(bad), "x", t.dir("x"), dyn_clock(&c)),
            Err(InstrumentError::InvalidId)
        ));
        assert!(matches!(
            Ds18b20::new(id(bad), "x", t.dir("x"), dyn_clock(&c)),
            Err(InstrumentError::InvalidId)
        ));
        assert!(matches!(
            KionixAccel::new(id(bad), "x", t.dir("x"), dyn_clock(&c)),
            Err(InstrumentError::InvalidId)
        ));
    }
}

#[test]
fn the_time_bound_is_the_operators_to_set() {
    let t = Tree::new("bound");
    let (r, _) = sht(&t);
    t.write("hwmon3", "temp1_input", "1000");
    t.write("hwmon3", "humidity1_input", "1000");
    let mut r = r.with_uncertainty_ns(7);
    assert_eq!(
        r.poll().unwrap()[0].timestamp_quality,
        TimestampQuality::HostReceive { uncertainty_ns: 7 }
    );
}

// -------------------------------------------------------------- DS18B20

const DS_A: &str = "28-0123456789ab";
const DS_B: &str = "28-00000000ffff";
const DS_C: &str = "28-0a0b0c0d0e0f";

/// A `w1_slave` text with a correct CRC for the given scratchpad.
fn w1_text(pad8: [u8; 8], t: &str) -> String {
    let crc = crc8_maxim(&pad8);
    let hex: Vec<String> = pad8
        .iter()
        .chain([&crc])
        .map(|b| format!("{b:02x}"))
        .collect();
    let hex = hex.join(" ");
    format!("{hex} : crc={crc:02x} YES\n{hex} t={t}\n")
}

const PAD_23125: [u8; 8] = [0x72, 0x01, 0x4b, 0x46, 0x7f, 0xff, 0x0e, 0x10];
const PAD_POWER_ON: [u8; 8] = [0x50, 0x05, 0x4b, 0x46, 0x7f, 0xff, 0x0c, 0x10];

const DS_LABEL: &str = "bench 1-wire probe";

fn ds(tree: &Tree, name: &str) -> (Ds18b20, std::sync::Arc<sawbones_instrument::ManualClock>) {
    let c = clock();
    let dir = tree.dir(name);
    tree.write(name, "name", format!("{name}\n"));
    let r = Ds18b20::new(ds18b20_default_id(0).unwrap(), DS_LABEL, dir, dyn_clock(&c)).unwrap();
    (r, c)
}

#[test]
fn crc8_matches_known_scratchpads() {
    // The datasheet's power-up scratchpad and a widely shown w1_slave line.
    assert_eq!(crc8_maxim(&PAD_POWER_ON), 0x1c);
    assert_eq!(crc8_maxim(&PAD_23125), 0x57);
    assert_eq!(crc8_maxim(&[]), 0);
}

#[test]
fn ds18b20_reads_the_temperature_attribute() {
    let t = Tree::new("ds-normal");
    let (mut r, _) = ds(&t, DS_A);
    t.write(DS_A, "temperature", "23125\n");
    let obs = r.poll().unwrap();
    assert_eq!(obs.len(), 1);
    assert_eq!(obs[0].source_id.as_str(), "ds18b20-0/probe");
    assert_eq!(obs[0].quantity.as_str(), "temp");
    assert_eq!(obs[0].unit_basis, UnitBasis::InferredFromName);
    assert_eq!(obs[0].provenance.broker, DS_LABEL);
    assert_eq!(obs[0].value.text(), "23.125");
    assert_eq!(obs[0].unit.as_ref().unwrap().as_str(), "°C");
    assert_eq!(obs[0].provenance.topic.len(), "temperature".len());
    assert_eq!(
        obs[0].timestamp_quality,
        TimestampQuality::HostReceive {
            uncertainty_ns: 1_000_000_000
        }
    );
    for (raw, want) in [
        ("-10125\n", "-10.125"),
        ("-1\n", "-0.001"),
        ("0\n", "0.000"),
        ("84999\n", "84.999"),
        ("85001\n", "85.001"),
        ("125000\n", "125.000"),
        ("-55000\n", "-55.000"),
    ] {
        t.write(DS_A, "temperature", raw);
        assert_eq!(r.poll().unwrap()[0].value.text(), want, "{raw:?}");
    }
}

#[test]
fn ds18b20_power_on_value_is_never_a_reading() {
    let t = Tree::new("ds-85");
    let (mut r, _) = ds(&t, DS_A);
    t.write(DS_A, "temperature", "85000\n");
    assert!(matches!(r.poll(), Err(InstrumentError::Rejected(_))));
    let h = r.health();
    assert_eq!((h.rejected, h.ok), (1, 0));
    assert_eq!(h.state, HealthState::Degraded);
    // The same through w1_slave, with a correct CRC.
    let mut r = r.with_source(Ds18b20Source::W1Slave);
    t.write(DS_A, "w1_slave", w1_text(PAD_POWER_ON, "85000"));
    assert!(matches!(r.poll(), Err(InstrumentError::Rejected(_))));
    assert_eq!(r.health().rejected, 2);
}

#[test]
fn ds18b20_out_of_range_empty_and_junk_are_malformed() {
    let t = Tree::new("ds-bad");
    let (mut r, _) = ds(&t, DS_A);
    for bad in [
        &b"125001\n"[..],
        b"-55001\n",
        b"127937\n",
        b"",
        b"\n",
        b"-1250000000000000000000\n",
        b"warm\n",
        b"23.125\n",
        b"\xc3\x28\n",
        b"2312\x005\n",
    ] {
        t.write(DS_A, "temperature", bad);
        assert!(
            matches!(r.poll(), Err(InstrumentError::Malformed(_))),
            "{bad:?}"
        );
    }
    assert_eq!(r.health().malformed, 10);
    assert_eq!(r.health().state, HealthState::Faulted);
}

#[test]
fn ds18b20_w1_slave_good_and_bad_crc() {
    let t = Tree::new("ds-w1");
    let (r, _) = ds(&t, DS_A);
    let mut r = r.with_source(Ds18b20Source::W1Slave);
    t.write(DS_A, "w1_slave", w1_text(PAD_23125, "23125"));
    let obs = r.poll().unwrap();
    assert_eq!(obs[0].value.text(), "23.125");
    assert_eq!(obs[0].provenance.topic.len(), "w1_slave".len());
    t.write(DS_A, "w1_slave", w1_text(PAD_23125, "-1250"));
    assert_eq!(r.poll().unwrap()[0].value.text(), "-1.250");

    let good = w1_text(PAD_23125, "23125");
    let no = good.replacen("YES", "NO", 1);
    // The CRC byte flipped but still says YES.
    let wrong_crc = good
        .replace("10 57", "10 58")
        .replacen("crc=57", "crc=58", 1);
    // The kernel's crc= disagrees with the bytes.
    let wrong_token = good.replacen("crc=57", "crc=00", 1);
    let one_line = good.lines().next().unwrap().to_owned();
    let three_lines = format!("{good}{good}");
    let no_t = good.replace(" t=23125", "");
    let bad_t = w1_text(PAD_23125, "abc");
    let empty_t = w1_text(PAD_23125, "");
    let plus_t = w1_text(PAD_23125, "+5");
    let short_bytes = good.replacen("72 ", "", 1);
    let non_hex = good.replacen("4b", "zz", 1);
    let no_verdict = good.replacen(" YES", "", 1);
    let lower_yes = good.replacen("YES", "yes", 1);
    let out_of_range = w1_text(PAD_23125, "200000");
    for (case, text) in [
        ("NO", no),
        ("wrong crc byte", wrong_crc),
        ("wrong crc token", wrong_token),
        ("one line", one_line),
        ("three lines", three_lines),
        ("no t=", no_t),
        ("t=abc", bad_t),
        ("t= empty", empty_t),
        ("t=+5", plus_t),
        ("short bytes", short_bytes),
        ("non hex", non_hex),
        ("no verdict", no_verdict),
        ("lowercase yes", lower_yes),
        ("out of range", out_of_range),
        ("empty", String::new()),
        ("junk", "garbage garbage\nmore garbage\n".to_owned()),
    ] {
        t.write(DS_A, "w1_slave", &text);
        assert!(
            matches!(r.poll(), Err(InstrumentError::Malformed(_))),
            "{case}: {text:?}"
        );
    }
    t.write(DS_A, "w1_slave", b"\xff\xfe\n\xff\n");
    assert!(matches!(r.poll(), Err(InstrumentError::Malformed(_))));
    // A bad CRC never turned into a reading.
    assert_eq!(r.health().ok, 2);
}

#[test]
fn ds18b20_auto_falls_back_to_w1_slave_only_when_temperature_is_missing() {
    let t = Tree::new("ds-auto");
    let (mut r, _) = ds(&t, DS_A);
    t.write(DS_A, "w1_slave", w1_text(PAD_23125, "23125"));
    assert_eq!(r.poll().unwrap()[0].value.text(), "23.125");
    assert_eq!(
        r.poll().unwrap()[0].provenance.topic.len(),
        "w1_slave".len()
    );
    // Once `temperature` exists, it wins.
    t.write(DS_A, "temperature", "20000\n");
    assert_eq!(r.poll().unwrap()[0].value.text(), "20.000");
    // A read error on `temperature` is not "missing": no fallback.
    t.remove(DS_A, "temperature");
    t.make_unreadable(DS_A, "temperature");
    assert!(matches!(r.poll(), Err(InstrumentError::Io(_))));
    // An empty `temperature` is a failed conversion, also no fallback.
    t.remove(DS_A, "temperature");
    t.write(DS_A, "temperature", "");
    assert!(matches!(r.poll(), Err(InstrumentError::Malformed(_))));
    // Neither attribute at all.
    t.remove(DS_A, "temperature");
    t.remove(DS_A, "w1_slave");
    assert!(matches!(r.poll(), Err(InstrumentError::Absent(_))));
}

#[test]
fn ds18b20_temperature_only_mode_ignores_w1_slave() {
    let t = Tree::new("ds-tonly");
    let (r, _) = ds(&t, DS_A);
    let mut r = r.with_source(Ds18b20Source::Temperature);
    t.write(DS_A, "w1_slave", w1_text(PAD_23125, "23125"));
    assert!(matches!(r.poll(), Err(InstrumentError::Absent(_))));
}

#[test]
fn ds18b20_probe_that_vanishes_is_absent() {
    let t = Tree::new("ds-gone");
    let (mut r, _) = ds(&t, DS_A);
    t.write(DS_A, "temperature", "20000");
    r.poll().unwrap();
    std::fs::remove_dir_all(t.root().join(DS_A)).unwrap();
    assert!(matches!(r.poll(), Err(InstrumentError::Absent(_))));
    assert_eq!(r.health().state, HealthState::Absent);
}

#[test]
fn several_probes_are_independent_readers_with_distinct_ids() {
    let t = Tree::new("ds-many");
    for (name, milli) in [(DS_C, "30000"), (DS_A, "21000"), (DS_B, "-4000")] {
        t.write(name, "temperature", format!("{milli}\n"));
        t.write(name, "name", format!("{name}\n"));
    }
    // Things that are not probes.
    t.dir("w1_bus_master1");
    t.dir("10-0123456789ab");
    t.dir("28-xyz");
    t.dir("28-0123456789AB");
    t.dir("28-0123456789abc");
    std::fs::write(t.root().join("28-aaaaaaaaaaaa"), "not a directory").unwrap();

    // Sorted by name.
    let found = discover_ds18b20(t.root());
    let names: Vec<_> = found
        .iter()
        .map(|d| d.path().file_name().unwrap().to_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, [DS_B, DS_A, DS_C]);

    let c = clock();
    let mut readers: Vec<Ds18b20> = found
        .into_iter()
        .enumerate()
        .map(|(i, d)| {
            Ds18b20::new(ds18b20_default_id(i).unwrap(), DS_LABEL, d, dyn_clock(&c)).unwrap()
        })
        .collect();
    let mut seen = Vec::new();
    for r in &mut readers {
        let who = r.identify().unwrap();
        let obs = r.poll().unwrap();
        seen.push((
            who.serial.is_some(),
            obs[0].source_id.as_str().to_owned(),
            obs[0].value.text().to_owned(),
        ));
    }
    let want: Vec<(bool, String, String)> = [
        ("ds18b20-0/probe", "-4.000"),
        ("ds18b20-1/probe", "21.000"),
        ("ds18b20-2/probe", "30.000"),
    ]
    .iter()
    .map(|(a, b)| (true, (*a).to_owned(), (*b).to_owned()))
    .collect();
    assert_eq!(seen, want);
    // One probe failing does not touch the others' health.
    t.write(DS_B, "temperature", "85000");
    assert!(readers[0].poll().is_err());
    assert_eq!(readers[0].health().state, HealthState::Degraded);
    assert_eq!(readers[1].health().state, HealthState::Ok);
    assert_eq!(readers[2].health().state, HealthState::Ok);
}

#[test]
fn discovery_of_a_missing_directory_is_empty() {
    let t = Tree::new("ds-none");
    assert!(discover_ds18b20(&t.root().join("nope")).is_empty());
    assert!(discover_sht4x(&t.root().join("nope")).is_empty());
    assert!(discover_dht22(&t.root().join("nope")).is_empty());
    assert!(discover_accelerometers(&t.root().join("nope")).is_empty());
}

#[test]
fn ds18b20_id_helpers() {
    assert!(is_ds18b20_dir_name("28-0123456789ab"));
    for bad in [
        "",
        "28-",
        "28-0123456789a",
        "28-0123456789abc",
        "29-0123456789ab",
        "28-0123456789AB",
        "28_0123456789ab",
        "28-0123456789ag",
        " 28-0123456789ab",
        "28-0123456789ab\n",
    ] {
        assert!(!is_ds18b20_dir_name(bad), "{bad:?}");
    }
    assert_eq!(ds18b20_default_id(0).unwrap().as_str(), "ds18b20-0");
    assert_eq!(ds18b20_default_id(12).unwrap().as_str(), "ds18b20-12");
    assert!(ds18b20_default_id(usize::MAX).is_ok());
}

#[test]
fn ds18b20_identity_is_the_one_wire_id() {
    let t = Tree::new("ds-id");
    let (mut r, _) = ds(&t, DS_A);
    let who = r.identify().unwrap();
    assert_eq!(who.instrument_id.as_str(), "ds18b20-0");
    assert!(who.serial.is_some() && who.model.is_some());
    assert!(who.claimed.is_none());
    assert_eq!(who.endpoint, DS_LABEL);
    assert!(who.firmware.is_none());
    assert_eq!(r.identify().unwrap(), who);
    // A `name` that disagrees with the directory is refused.
    t.write(DS_A, "name", "28-ffffffffffff\n");
    assert!(matches!(r.identify(), Err(InstrumentError::Malformed(_))));
    // No `name` file: the directory name stands.
    t.remove(DS_A, "name");
    assert_eq!(r.identify().unwrap(), who);
    // Two probes have different serials.
    let (mut other, _) = ds(&t, DS_B);
    assert_ne!(other.identify().unwrap().serial, who.serial);
    assert!(!who.same_instrument(&other.identify().unwrap()));
}

#[test]
fn ds18b20_in_a_directory_not_named_like_a_probe_is_refused() {
    let t = Tree::new("ds-badname");
    let c = clock();
    let mut r = Ds18b20::new(id("probe"), DS_LABEL, t.dir("hwmon0"), dyn_clock(&c)).unwrap();
    assert!(matches!(r.identify(), Err(InstrumentError::Malformed(_))));
}

// ---------------------------------------------------------------- DHT22

fn dht(tree: &Tree) -> (Dht22, std::sync::Arc<sawbones_instrument::ManualClock>) {
    let c = clock();
    tree.write("iio:device0", "name", "dht11\n");
    let r = Dht22::new(
        id("dht22_a"),
        "bench dht22",
        tree.dir("iio:device0"),
        dyn_clock(&c),
    )
    .unwrap();
    (r, c)
}

#[test]
fn dht22_reads_milli_units() {
    let t = Tree::new("dht-normal");
    let (mut r, _) = dht(&t);
    t.write("iio:device0", "in_temp_input", "23400\n");
    t.write("iio:device0", "in_humidityrelative_input", "55200\n");
    let obs = r.poll().unwrap();
    assert_eq!(quantities(&obs), ["temp", "humidity_relative"]);
    assert_eq!(value(&obs, "temp"), "23.400");
    assert_eq!(value(&obs, "humidity_relative"), "55.200");
    assert_eq!(obs[0].source_id.as_str(), "dht22_a/temp");
    assert_eq!(obs[1].source_id.as_str(), "dht22_a/humidity_relative");
    assert_eq!(obs[0].provenance.transport, Transport::Sysfs);
    assert_eq!(r.kind(), InstrumentKind::SysfsSensor);
}

#[test]
fn dht22_negative_temperatures_and_bounds() {
    let t = Tree::new("dht-neg");
    let (mut r, _) = dht(&t);
    for (temp, hum, ok) in [
        ("-5600", "0", true),
        ("-40000", "100000", true),
        ("125000", "50000", true),
        ("-40001", "50000", false),
        ("125001", "50000", false),
        ("0", "-1", false),
        ("0", "100001", false),
    ] {
        t.write("iio:device0", "in_temp_input", temp);
        t.write("iio:device0", "in_humidityrelative_input", hum);
        assert_eq!(r.poll().unwrap_or_default().len() == 2, ok, "{temp} {hum}");
    }
    t.write("iio:device0", "in_temp_input", "-5600");
    t.write("iio:device0", "in_humidityrelative_input", "0");
    assert_eq!(value(&r.poll().unwrap(), "temp"), "-5.600");
}

#[test]
fn dht22_failed_reads_are_counted_link_errors_not_crashes() {
    let t = Tree::new("dht-eio");
    let (mut r, _) = dht(&t);
    // The kernel returns EIO or ETIMEDOUT from the read; a directory where the
    // file should be gives the same kind of read error to the reader.
    t.write("iio:device0", "in_temp_input", "20000");
    t.write("iio:device0", "in_humidityrelative_input", "30000");
    r.poll().unwrap();
    t.make_unreadable("iio:device0", "in_temp_input");
    t.make_unreadable("iio:device0", "in_humidityrelative_input");
    assert!(matches!(r.poll(), Err(InstrumentError::Io(_))));
    let h = r.health();
    // One poll is one event, not one per channel.
    assert_eq!(
        (h.link_errors, h.consecutive_failures, h.state),
        (1, 1, HealthState::Degraded)
    );
    assert!(matches!(r.poll(), Err(InstrumentError::Io(_))));
    assert!(matches!(r.poll(), Err(InstrumentError::Io(_))));
    assert_eq!(r.health().state, HealthState::Faulted);
    // The next good read recovers it.
    t.remove("iio:device0", "in_temp_input");
    t.remove("iio:device0", "in_humidityrelative_input");
    t.write("iio:device0", "in_temp_input", "20000");
    t.write("iio:device0", "in_humidityrelative_input", "30000");
    assert_eq!(r.poll().unwrap().len(), 2);
    let h = r.health();
    assert_eq!((h.state, h.link_errors, h.ok), (HealthState::Ok, 3, 2));
}

#[test]
fn dht22_one_good_channel_is_still_reported() {
    let t = Tree::new("dht-half");
    let (mut r, _) = dht(&t);
    t.write("iio:device0", "in_temp_input", "21000");
    t.write("iio:device0", "in_humidityrelative_input", "30000");
    r.poll().unwrap();
    t.make_unreadable("iio:device0", "in_humidityrelative_input");
    assert_eq!(quantities(&r.poll().unwrap()), ["temp"]);
    assert_eq!(r.health().link_errors, 1);
    assert_eq!(r.health().state, HealthState::Degraded);
}

#[test]
fn dht22_junk_is_malformed_and_missing_is_absent() {
    let t = Tree::new("dht-junk");
    let (mut r, _) = dht(&t);
    t.write("iio:device0", "in_temp_input", "NaN\n");
    t.write("iio:device0", "in_humidityrelative_input", "-\n");
    assert!(matches!(r.poll(), Err(InstrumentError::Malformed(_))));
    t.remove("iio:device0", "in_temp_input");
    t.remove("iio:device0", "in_humidityrelative_input");
    assert!(matches!(r.poll(), Err(InstrumentError::Absent(_))));
}

#[test]
fn dht22_identity_needs_the_dht11_driver_name() {
    let t = Tree::new("dht-id");
    let (mut r, _) = dht(&t);
    let who = r.identify().unwrap();
    assert!(who.serial.is_none() && who.firmware.is_none() && who.model.is_some());
    for ok in ["dht11\n", "dht11@4\n", "dht11-gpio17\n"] {
        // A fresh reader each time: the name is part of the identity.
        t.write("iio:device0", "name", ok);
        let (mut fresh, _) = dht(&t);
        t.write("iio:device0", "name", ok);
        assert!(fresh.identify().is_ok(), "{ok:?}");
    }
    // Without a remembered identity, an unaccepted or empty name is malformed.
    for bad in ["dht\n", "DHT11\n", "kxcjk1013\n", "", " \n"] {
        t.write("iio:device0", "name", "dht11\n");
        let (mut fresh, _) = dht(&t);
        t.write("iio:device0", "name", bad);
        assert!(
            matches!(fresh.identify(), Err(InstrumentError::Malformed(_))),
            "{bad:?}"
        );
    }
    // With one, a different name is a different sensor, accepted or not.
    t.write("iio:device0", "name", "dht11@4\n");
    assert_eq!(r.identify(), Err(InstrumentError::IdentityChanged));
    t.write("iio:device0", "name", "dht11\n");
    assert_eq!(r.identify(), Err(InstrumentError::IdentityChanged));
}

#[test]
fn iio_discovery_filters_by_name_and_skips_triggers() {
    let t = Tree::new("iio-find");
    t.write("iio:device0", "name", "dht11\n");
    t.write("iio:device1", "name", "kxcjk1013\n");
    t.write("iio:device2", "name", "bme280\n");
    t.write("iio:device3", "name", "kxtj21009\n");
    t.write("iio:device4", "name", "dht11@17\n");
    t.write("trigger0", "name", "kxcjk1013-dev0\n");
    t.write("trigger1", "name", "dht11\n");
    t.dir("iio:device5"); // no name file
    let names = |v: Vec<sawbones_instrument::sysfs::SysfsDir>| -> Vec<String> {
        v.iter()
            .map(|d| d.path().file_name().unwrap().to_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        names(discover_dht22(t.root())),
        ["iio:device0", "iio:device4"]
    );
    assert_eq!(
        names(discover_accelerometers(t.root())),
        ["iio:device1", "iio:device3"]
    );
}

#[test]
fn hwmon_discovery_finds_only_sht4x() {
    let t = Tree::new("hwmon-find");
    t.write("hwmon0", "name", "cpu_thermal\n");
    t.write("hwmon2", "name", "sht4x\n");
    t.write("hwmon1", "name", "sts4x\n");
    t.write("hwmon4", "name", "sht4x\n");
    let found = discover_sht4x(t.root());
    let names: Vec<_> = found
        .iter()
        .map(|d| d.path().file_name().unwrap().to_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, ["hwmon2", "hwmon4"]);
}

// ---------------------------------------------------------- Accelerometer

fn accel(
    tree: &Tree,
) -> (
    KionixAccel,
    std::sync::Arc<sawbones_instrument::ManualClock>,
) {
    let c = clock();
    tree.write("iio:device1", "name", "kxcjk1013\n");
    let r = KionixAccel::new(
        id("kxtj3_a"),
        "bench accel",
        tree.dir("iio:device1"),
        dyn_clock(&c),
    )
    .unwrap();
    (r, c)
}

fn set_axes(t: &Tree, scale: &str, x: &str, y: &str, z: &str) {
    t.write("iio:device1", "in_accel_scale", scale);
    t.write("iio:device1", "in_accel_x_raw", x);
    t.write("iio:device1", "in_accel_y_raw", y);
    t.write("iio:device1", "in_accel_z_raw", z);
}

#[test]
fn accel_axes_are_exact_metres_per_second_squared() {
    let t = Tree::new("acc-normal");
    let (mut r, _) = accel(&t);
    set_axes(&t, "0.019163\n", "1000\n", "-2048\n", "2047\n");
    let obs = r.poll().unwrap();
    assert_eq!(quantities(&obs), ["accel", "accel", "accel"]);
    assert_eq!(sources(&obs), ["kxtj3_a/x", "kxtj3_a/y", "kxtj3_a/z"]);
    assert_eq!(obs[0].value.text(), "19.163000");
    assert_eq!(obs[1].value.text(), "-39.245824");
    assert_eq!(obs[2].value.text(), "39.226661");
    assert_eq!(obs[0].provenance.broker, "bench accel");
    assert_eq!(obs[0].unit.as_ref().unwrap().as_str(), "m/s^2");
    assert_eq!(obs[0].unit_basis, UnitBasis::InferredFromName);
    assert_eq!(obs[0].provenance.transport, Transport::Sysfs);
    // Provenance keeps the count and the scale as read, and names both files.
    assert_eq!(obs[1].provenance.raw_payload.len(), "-2048\n0.019163".len());
    assert_eq!(
        obs[1].provenance.topic.len(),
        "in_accel_y_raw*in_accel_scale".len()
    );
    assert_eq!(r.health().ok, 1);
}

#[test]
fn accel_scale_times_count_at_the_boundaries_for_each_range() {
    let t = Tree::new("acc-bounds");
    let (mut r, _) = accel(&t);
    for (scale, x, y, z, want) in [
        (
            "0.009582",
            "2047",
            "-2048",
            "0",
            ["19.614354", "-19.623936", "0.000000"],
        ),
        (
            "0.019163",
            "2047",
            "-2048",
            "1",
            ["39.226661", "-39.245824", "0.019163"],
        ),
        (
            "0.038326",
            "2047",
            "-2048",
            "-1",
            ["78.453322", "-78.491648", "-0.038326"],
        ),
        (
            "0.019163",
            "32767",
            "-32768",
            "0",
            ["627.914021", "-627.933184", "0.000000"],
        ),
        ("1", "5", "-5", "0", ["5", "-5", "0"]),
        ("0.5", "3", "-3", "1", ["1.5", "-1.5", "0.5"]),
    ] {
        set_axes(&t, scale, x, y, z);
        let obs = r.poll().unwrap();
        let got: Vec<&str> = obs.iter().map(|o| o.value.text()).collect();
        assert_eq!(got, want, "scale {scale}");
    }
}

#[test]
fn accel_counts_outside_the_storage_word_are_malformed() {
    let t = Tree::new("acc-range");
    let (mut r, _) = accel(&t);
    set_axes(&t, "0.019163", "1", "2", "3");
    r.poll().unwrap();
    set_axes(&t, "0.019163", "32768", "-32769", "7");
    let obs = r.poll().unwrap();
    assert_eq!(sources(&obs), ["kxtj3_a/z"]);
    assert_eq!(r.health().malformed, 1);
    assert_eq!(r.health().state, HealthState::Degraded);
}

#[test]
fn accel_a_bad_scale_means_no_readings_at_all() {
    let t = Tree::new("acc-scale");
    let (mut r, _) = accel(&t);
    for bad in [
        "",
        "\n",
        "0",
        "0.000000",
        "-0.019163",
        "+0.019163",
        "0.019163e0",
        "abc",
        "0,019163",
        "1/52",
        "0.9999999999999999999",
        ".5",
        "5.",
        "0x1",
        "0.019163 0.038326",
    ] {
        set_axes(&t, bad, "100", "100", "100");
        assert!(
            matches!(r.poll(), Err(InstrumentError::Malformed(_))),
            "{bad:?}"
        );
    }
    t.write("iio:device1", "in_accel_scale", b"\xff\xfe");
    assert!(matches!(r.poll(), Err(InstrumentError::Malformed(_))));
    t.remove("iio:device1", "in_accel_scale");
    assert!(matches!(r.poll(), Err(InstrumentError::Absent(_))));
    assert_eq!(r.health().ok, 0);
}

#[test]
fn accel_scale_is_read_on_every_poll() {
    let t = Tree::new("acc-rescale");
    let (mut r, _) = accel(&t);
    set_axes(&t, "0.019163", "100", "100", "100");
    assert_eq!(r.poll().unwrap()[0].value.text(), "1.916300");
    set_axes(&t, "0.038326", "100", "100", "100");
    assert_eq!(r.poll().unwrap()[0].value.text(), "3.832600");
}

#[test]
fn accel_tolerates_crlf_and_padding_but_not_junk_counts() {
    let t = Tree::new("acc-crlf");
    let (mut r, _) = accel(&t);
    set_axes(&t, "0.019163\r\n", " 10 \r\n", "-10\n", "0\n");
    assert_eq!(r.poll().unwrap()[0].value.text(), "0.191630");
    set_axes(&t, "0.019163", "ten", "1.5", "\x1b[0m1");
    assert!(matches!(r.poll(), Err(InstrumentError::Malformed(_))));
    assert_eq!(r.health().malformed, 1);
}

#[test]
fn accel_missing_and_unreadable_axes() {
    let t = Tree::new("acc-axes");
    let (mut r, _) = accel(&t);
    set_axes(&t, "0.019163", "10", "20", "30");
    t.remove("iio:device1", "in_accel_y_raw");
    t.make_unreadable("iio:device1", "in_accel_z_raw");
    let obs = r.poll().unwrap();
    assert_eq!(sources(&obs), ["kxtj3_a/x"]);
    assert_eq!(r.health().link_errors, 1);
    t.remove("iio:device1", "in_accel_x_raw");
    assert!(r.poll().is_err());
}

#[test]
fn accel_identity_accepts_two_driver_names_and_latches_a_change() {
    let t = Tree::new("acc-id");
    let (mut r, _) = accel(&t);
    set_axes(&t, "0.019163", "1", "2", "3");
    let first = r.identify().unwrap();
    assert!(first.model.is_some() && first.serial.is_none());
    assert_eq!(r.identify().unwrap(), first);
    for bad in ["kxtj3\n", "bme280\n", "", "kxcjk1013-dev0\n"] {
        t.write("iio:device1", "name", "kxcjk1013\n");
        let (mut fresh, _) = accel(&t);
        t.write("iio:device1", "name", bad);
        assert!(
            matches!(fresh.identify(), Err(InstrumentError::Malformed(_))),
            "{bad:?}"
        );
    }
    t.write("iio:device1", "name", "kxcjk1013\n");
    // A different accepted driver name is a different identity: stop serving.
    t.write("iio:device1", "name", "kxtj21009\n");
    assert_eq!(r.identify(), Err(InstrumentError::IdentityChanged));
    assert!(r.health().identity_changed);
    assert_eq!(r.health().state, HealthState::Faulted);
    assert_eq!(r.poll(), Err(InstrumentError::IdentityChanged));
    // Reading is refused even if the name goes back.
    t.write("iio:device1", "name", "kxcjk1013\n");
    assert_eq!(r.poll(), Err(InstrumentError::IdentityChanged));
    // Only a fresh reader clears it.
    let (mut fresh, _) = accel(&t);
    assert!(fresh.poll().is_ok());
}

// ------------------------------------------------------- Review #323 fixes

const SERIAL: &str = "0123456789ab";

#[test]
fn regression_323_ds18b20_serial_stays_out_of_ids_provenance_and_errors() {
    let t = Tree::new("r323-serial");
    let (mut r, _) = ds(&t, DS_A);
    t.write(DS_A, "temperature", "21000\n");
    let who = r.identify().unwrap();
    let obs = r.poll().unwrap();
    // The serial is in `Identity::serial` and only there.
    assert_eq!(who.serial.as_ref().unwrap().len(), DS_A.len());
    let mut visible = format!("{} {} {:?}", who.instrument_id, who.endpoint, who.claimed);
    for o in &obs {
        visible.push_str(&format!(
            " {} {} {:?}",
            o.source_id, o.provenance.broker, o.provenance.topic
        ));
    }
    // Errors: a probe that vanishes, and one that cannot be read.
    t.remove(DS_A, "temperature");
    t.make_unreadable(DS_A, "temperature");
    visible.push_str(&r.poll().unwrap_err().to_string());
    std::fs::remove_dir_all(t.root().join(DS_A)).unwrap();
    visible.push_str(&r.poll().unwrap_err().to_string());
    visible.push_str(
        &r.identify()
            .map(|_| String::new())
            .unwrap_or_else(|e| e.to_string()),
    );
    assert!(!visible.contains(SERIAL), "{visible}");
    assert!(!visible.contains("28-"), "{visible}");
    assert!(!visible.contains(t.root().to_str().unwrap()), "{visible}");
}

#[test]
fn regression_323_ds18b20_default_ids_are_sorted_indexes() {
    let t = Tree::new("r323-ids");
    for name in [DS_C, DS_A, DS_B] {
        t.write(name, "temperature", "20000\n");
    }
    let found = discover_ds18b20(t.root());
    let c = clock();
    let ids: Vec<String> = found
        .into_iter()
        .enumerate()
        .map(|(i, d)| {
            let mut r =
                Ds18b20::new(ds18b20_default_id(i).unwrap(), DS_LABEL, d, dyn_clock(&c)).unwrap();
            r.poll().unwrap()[0].source_id.as_str().to_owned()
        })
        .collect();
    assert_eq!(
        ids,
        ["ds18b20-0/probe", "ds18b20-1/probe", "ds18b20-2/probe"]
    );
}

#[test]
fn regression_323_a_faulted_reader_serves_no_partial_readings() {
    // Partial polls keep serving and read Degraded: they never walk the
    // reader to Faulted, however many there are.
    let t = Tree::new("r323-faulted-sht");
    let (mut r, _) = sht(&t);
    t.write("hwmon3", "temp1_input", "21000\n");
    t.write("hwmon3", "humidity1_input", "40000\n");
    r.poll().unwrap();
    t.remove("hwmon3", "humidity1_input");
    for _ in 0..5 {
        assert_eq!(quantities(&r.poll().unwrap()), ["temp"]);
        assert_eq!(r.health().state, HealthState::Degraded);
    }
    let h = r.health();
    assert_eq!((h.ok, h.partial, h.link_errors), (1, 5, 5));
    // Three polls in a row with nothing readable: Faulted, nothing served.
    t.remove("hwmon3", "temp1_input");
    for _ in 0..3 {
        assert!(matches!(r.poll(), Err(InstrumentError::Absent(_))));
    }
    assert_eq!(r.health().state, HealthState::Faulted);
    // Recovery: a partial poll serves again and reads Degraded, a full poll
    // reads Ok.
    t.write("hwmon3", "temp1_input", "21000\n");
    assert_eq!(quantities(&r.poll().unwrap()), ["temp"]);
    assert_eq!(r.health().state, HealthState::Degraded);
    t.write("hwmon3", "humidity1_input", "40000\n");
    assert_eq!(r.poll().unwrap().len(), 2);
    assert_eq!(r.health().state, HealthState::Ok);

    // DHT22: an unreadable channel is partial on every poll.
    let t = Tree::new("r323-faulted-dht");
    let (mut r, _) = dht(&t);
    t.write("iio:device0", "in_temp_input", "21000\n");
    t.write("iio:device0", "in_humidityrelative_input", "40000\n");
    r.poll().unwrap();
    t.make_unreadable("iio:device0", "in_humidityrelative_input");
    for _ in 0..4 {
        assert_eq!(r.poll().unwrap().len(), 1);
        assert_eq!(r.health().state, HealthState::Degraded);
    }
    assert_eq!(r.health().partial, 4);

    // Accelerometer: two axes keep being served.
    let t = Tree::new("r323-faulted-acc");
    let (mut r, _) = accel(&t);
    set_axes(&t, "0.019163", "1", "2", "3");
    r.poll().unwrap();
    t.remove("iio:device1", "in_accel_z_raw");
    for _ in 0..4 {
        assert_eq!(r.poll().unwrap().len(), 2);
    }
    assert_eq!(r.health().state, HealthState::Degraded);

    // A reader whose identity changed serves nothing, even with every
    // channel readable.
    let t = Tree::new("r323-faulted-id");
    let (mut r, _) = sht(&t);
    t.write("hwmon3", "temp1_input", "21000\n");
    t.write("hwmon3", "humidity1_input", "40000\n");
    r.poll().unwrap();
    t.write("hwmon3", "name", "sht3x\n");
    assert_eq!(r.poll(), Err(InstrumentError::IdentityChanged));
    t.write("hwmon3", "name", "sht4x\n");
    assert_eq!(r.poll(), Err(InstrumentError::IdentityChanged));
    assert_eq!(r.health().state, HealthState::Faulted);
}

#[test]
fn regression_323_every_poll_is_exactly_one_health_event() {
    let t = Tree::new("r323-one-event");
    let (mut r, _) = sht(&t);
    t.write("hwmon3", "temp1_input", "21000\n");
    t.write("hwmon3", "humidity1_input", "40000\n");
    r.poll().unwrap();
    let h = r.health();
    assert_eq!((h.ok, h.link_errors, h.malformed), (1, 0, 0));
    t.write("hwmon3", "humidity1_input", "junk\n");
    r.poll().unwrap();
    let h = r.health();
    assert_eq!(
        (h.ok, h.partial, h.malformed, h.consecutive_failures),
        (1, 1, 1, 0)
    );
    // The first failure is the one counted, not every failure.
    t.make_unreadable("hwmon3", "temp1_input");
    assert!(r.poll().is_err());
    let h = r.health();
    assert_eq!(
        (h.link_errors, h.malformed, h.consecutive_failures),
        (1, 1, 1)
    );
    // identify is one event too, and a good poll does not add a second for
    // its own identity check.
    let (mut r2, _) = sht(&t);
    t.remove("hwmon3", "temp1_input");
    t.write("hwmon3", "temp1_input", "21000\n");
    r2.identify().unwrap();
    assert_eq!(r2.health().ok, 1);
    t.write("hwmon3", "humidity1_input", "40000\n");
    r2.poll().unwrap();
    assert_eq!(r2.health().ok, 2);
}

#[test]
fn regression_323_identity_is_rechecked_on_every_poll_and_latches() {
    // SHT45.
    let t = Tree::new("r323-id-sht");
    let (mut r, _) = sht(&t);
    t.write("hwmon3", "temp1_input", "21000\n");
    t.write("hwmon3", "humidity1_input", "40000\n");
    r.poll().unwrap();
    t.write("hwmon3", "name", "sts4x\n");
    assert_eq!(r.poll(), Err(InstrumentError::IdentityChanged));
    assert_eq!(r.health().state, HealthState::Faulted);
    assert!(r.health().identity_changed);
    t.write("hwmon3", "name", "sht4x\n");
    assert_eq!(r.poll(), Err(InstrumentError::IdentityChanged));
    assert_eq!(r.identify(), Err(InstrumentError::IdentityChanged));

    // DHT22.
    let t = Tree::new("r323-id-dht");
    let (mut r, _) = dht(&t);
    t.write("iio:device0", "in_temp_input", "21000\n");
    t.write("iio:device0", "in_humidityrelative_input", "40000\n");
    r.poll().unwrap();
    t.write("iio:device0", "name", "dht11@4\n");
    assert_eq!(r.poll(), Err(InstrumentError::IdentityChanged));
    t.write("iio:device0", "name", "dht11\n");
    assert_eq!(r.poll(), Err(InstrumentError::IdentityChanged));

    // Accelerometer, with no identify call by the host at all.
    let t = Tree::new("r323-id-acc");
    let (mut r, _) = accel(&t);
    set_axes(&t, "0.019163", "1", "2", "3");
    r.poll().unwrap();
    t.write("iio:device1", "name", "bme280\n");
    assert_eq!(r.poll(), Err(InstrumentError::IdentityChanged));
    assert_eq!(r.health().state, HealthState::Faulted);

    // DS18B20: the `name` attribute must keep agreeing with the directory.
    let t = Tree::new("r323-id-ds");
    let (mut r, _) = ds(&t, DS_A);
    t.write(DS_A, "temperature", "21000\n");
    r.poll().unwrap();
    t.write(DS_A, "name", "28-ffffffffffff\n");
    assert!(matches!(r.poll(), Err(InstrumentError::Malformed(_))));
}

#[test]
fn regression_323_the_first_poll_remembers_the_identity_for_later_identify() {
    let t = Tree::new("r323-first-poll");
    let (mut r, _) = sht(&t);
    t.write("hwmon3", "temp1_input", "21000\n");
    t.write("hwmon3", "humidity1_input", "40000\n");
    // The host never called identify; the first poll did the check.
    r.poll().unwrap();
    // A reader whose identity cannot be read does not serve readings.
    t.remove("hwmon3", "name");
    assert!(matches!(r.poll(), Err(InstrumentError::Absent(_))));
    // The identity was remembered by the first poll.
    t.write("hwmon3", "name", "sts4x\n");
    assert_eq!(r.identify(), Err(InstrumentError::IdentityChanged));
}

#[test]
fn regression_323_a_poll_with_no_readable_identity_serves_nothing() {
    let t = Tree::new("r323-no-id");
    let (mut r, _) = sht(&t);
    t.write("hwmon3", "temp1_input", "21000\n");
    t.write("hwmon3", "humidity1_input", "40000\n");
    t.write("hwmon3", "name", "powerz\n");
    assert!(matches!(r.poll(), Err(InstrumentError::Malformed(_))));
    assert_eq!(r.health().ok, 0);
}

#[test]
fn regression_323_a_directory_where_an_attribute_belongs_is_an_io_error() {
    // The contract's read_bytes refuses anything but a regular file.
    let t = Tree::new("r323-dir-attr");
    let (mut r, _) = sht(&t);
    t.make_unreadable("hwmon3", "temp1_input");
    t.make_unreadable("hwmon3", "humidity1_input");
    assert!(matches!(r.poll(), Err(InstrumentError::Io(_))));
    assert_eq!(r.health().link_errors, 1);
}

#[test]
fn quantities_units_and_channels_are_the_shared_vocabulary() {
    use sawbones_instrument::vocab::{quantity, unit};
    assert_eq!((unit::CELSIUS, unit::PERCENT), ("°C", "%"));
    assert_eq!(unit::METRE_PER_SECOND_SQUARED, "m/s^2");

    let t = Tree::new("vocab");
    let (mut s, _) = sht(&t);
    t.write("hwmon3", "temp1_input", "1000");
    t.write("hwmon3", "humidity1_input", "2000");
    let (mut d, _) = dht(&t);
    t.write("iio:device0", "in_temp_input", "1000");
    t.write("iio:device0", "in_humidityrelative_input", "2000");
    let (mut a, _) = accel(&t);
    set_axes(&t, "1", "1", "2", "3");
    let (mut p, _) = ds(&t, DS_A);
    t.write(DS_A, "temperature", "1000");
    for obs in [
        s.poll().unwrap(),
        d.poll().unwrap(),
        a.poll().unwrap(),
        p.poll().unwrap(),
    ]
    .concat()
    {
        let q = obs.quantity.as_str();
        let u = obs.unit.as_ref().unwrap().as_str();
        let ok = (q == quantity::TEMP && u == unit::CELSIUS)
            || (q == quantity::HUMIDITY_RELATIVE && u == unit::PERCENT)
            || (q == quantity::ACCEL && u == unit::METRE_PER_SECOND_SQUARED);
        assert!(ok, "{q} {u}");
        assert_eq!(obs.unit_basis, UnitBasis::InferredFromName);
    }
}

// ------------------------------------------------------------ Whole crate

#[test]
fn sources_only_read_and_never_touch_untrusted_text_directly() {
    // Read-only by construction: no write, create or open-for-write call.
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut checked = 0;
    for entry in std::fs::read_dir(src).unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        for forbidden in [
            "fs::write",
            "File::create",
            "OpenOptions",
            "write_all",
            "remove_file",
            "create_dir",
            "as_untrusted_str",
            "SystemTime",
            "UtcNanos::now",
            "f64",
            "f32",
            "unsafe {",
        ] {
            assert!(
                !text.contains(forbidden),
                "{} contains {forbidden}",
                path.display()
            );
        }
        checked += 1;
    }
    assert!(checked >= 8);
}
