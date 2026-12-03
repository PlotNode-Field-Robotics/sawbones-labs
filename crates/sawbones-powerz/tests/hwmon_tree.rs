//! The reader against fake hwmon trees in temporary directories.
//!
//! Every tree here is synthetic: it is shaped like what the upstream `powerz`
//! driver registers, not copied from a real meter.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use sawbones_instrument::sysfs::SysfsDir;
use sawbones_instrument::{HealthState, Instrument, InstrumentError, InstrumentKind, ManualClock};
use sawbones_powerz::{discover, Km003c, DEFAULT_UNCERTAINTY_NS};
use sawbones_reading::{Ident, TimestampQuality, Transport, UnitBasis, UtcNanos};

const T0: i64 = 1_800_000_000_000_000_000;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sawbones-powerz-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn put(dir: &Path, attr: &str, text: &str) {
    fs::write(dir.join(attr), text).unwrap();
}

/// The layout the driver registers: in0..in5, curr1, temp1, all labelled.
fn full_tree(dir: &Path) {
    put(dir, "name", "powerz\n");
    let ins = [
        ("in0", "VBUS", "5012"),
        ("in1", "VCC1", "1650"),
        ("in2", "VCC2", "0"),
        ("in3", "VDP", "612"),
        ("in4", "VDM", "598"),
        ("in5", "VDD", "3300"),
    ];
    for (n, label, value) in ins {
        put(dir, &format!("{n}_input"), &format!("{value}\n"));
        put(dir, &format!("{n}_label"), &format!("{label}\n"));
    }
    put(dir, "curr1_input", "250\n");
    put(dir, "curr1_label", "IBUS\n");
    put(dir, "temp1_input", "27500\n");
    put(dir, "temp1_label", "TEMP\n");
}

fn meter(dir: &Path) -> Km003c {
    Km003c::new(
        SysfsDir::new(dir),
        Ident::new("km003c").unwrap(),
        ManualClock::new(UtcNanos::from_unix_nanos(T0)),
    )
    .unwrap()
}

fn texts(m: &mut Km003c) -> Vec<(String, String, String, String)> {
    m.poll()
        .unwrap()
        .into_iter()
        .map(|o| {
            (
                o.source_id.to_string(),
                o.quantity.to_string(),
                o.value.text().to_owned(),
                o.unit.unwrap().to_string(),
            )
        })
        .collect()
}

fn row(id: &str, q: &str, v: &str, u: &str) -> (String, String, String, String) {
    (id.into(), q.into(), v.into(), u.into())
}

#[test]
fn all_channels_in_output_order_with_exact_decimals() {
    let root = scratch("all");
    full_tree(&root);
    let mut m = meter(&root);
    assert_eq!(
        texts(&mut m),
        vec![
            row("km003c/vbus", "volt_dc", "5.012", "V"),
            row("km003c/ibus", "curr_dc", "0.250", "A"),
            row("km003c/cc1", "volt_dc", "1.650", "V"),
            row("km003c/cc2", "volt_dc", "0.000", "V"),
            row("km003c/d_plus", "volt_dc", "0.612", "V"),
            row("km003c/d_minus", "volt_dc", "0.598", "V"),
            row("km003c/internal_supply", "volt_dc", "3.300", "V"),
            row("km003c/temperature", "temp", "27.500", "°C"),
        ]
    );
    assert_eq!(m.health().state, HealthState::Ok);
    assert_eq!(m.skipped_attributes(), 0);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn observation_metadata_and_provenance() {
    let root = scratch("meta");
    full_tree(&root);
    let mut m = meter(&root).with_uncertainty_ns(7_000);
    let obs = m.poll().unwrap();
    let vbus = &obs[0];
    assert_eq!(vbus.unit_basis, UnitBasis::InferredFromName);
    assert_eq!(vbus.received_at, UtcNanos::from_unix_nanos(T0));
    assert_eq!(vbus.source_timestamp, None);
    assert_eq!(
        vbus.timestamp_quality,
        TimestampQuality::HostReceive {
            uncertainty_ns: 7_000
        }
    );
    assert_eq!(vbus.provenance.transport, Transport::Sysfs);
    assert_eq!(vbus.provenance.broker, root.display().to_string());
    assert!(!vbus.provenance.retained);
    let json = serde_json::to_string(&vbus.provenance).unwrap();
    assert!(
        json.contains("in0_input") && json.contains("5012"),
        "{json}"
    );
    assert_eq!(m.kind(), InstrumentKind::UsbPowerMeter);
    assert_eq!(m.id().as_str(), "km003c");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn the_default_uncertainty_is_stated_on_every_observation() {
    let root = scratch("default-bound");
    full_tree(&root);
    let obs = meter(&root).poll().unwrap();
    assert_eq!(obs.len(), 8);
    for o in obs {
        assert_eq!(
            o.timestamp_quality,
            TimestampQuality::HostReceive {
                uncertainty_ns: DEFAULT_UNCERTAINTY_NS
            }
        );
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn labels_decide_even_when_the_index_order_differs() {
    let root = scratch("reorder");
    put(&root, "name", "powerz\n");
    // VBUS at in3, VCC1 at in0, IBUS at curr2, TEMP at temp3.
    for (n, label, value) in [
        ("in3", "VBUS", "9100"),
        ("in0", "VCC1", "1700"),
        ("in7", "VDD", "3290"),
    ] {
        put(&root, &format!("{n}_input"), &format!("{value}\n"));
        put(&root, &format!("{n}_label"), &format!("{label}\n"));
    }
    put(&root, "curr2_input", "-40\n");
    put(&root, "curr2_label", "IBUS\n");
    put(&root, "temp3_input", "31000\n");
    put(&root, "temp3_label", "TEMP\n");
    let mut m = meter(&root);
    assert_eq!(
        texts(&mut m),
        vec![
            row("km003c/vbus", "volt_dc", "9.100", "V"),
            row("km003c/ibus", "curr_dc", "-0.040", "A"),
            row("km003c/cc1", "volt_dc", "1.700", "V"),
            row("km003c/internal_supply", "volt_dc", "3.290", "V"),
            row("km003c/temperature", "temp", "31.000", "°C"),
        ]
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn without_label_files_the_drivers_own_indexes_are_used() {
    let root = scratch("nolabels");
    put(&root, "name", "powerz\n");
    put(&root, "in0_input", "5000\n");
    put(&root, "in1_input", "1000\n");
    put(&root, "curr1_input", "100\n");
    put(&root, "temp1_input", "20000\n");
    // in9 has no label and no default: skipped and counted.
    put(&root, "in9_input", "1\n");
    let mut m = meter(&root);
    assert_eq!(
        texts(&mut m),
        vec![
            row("km003c/vbus", "volt_dc", "5.000", "V"),
            row("km003c/ibus", "curr_dc", "0.100", "A"),
            row("km003c/cc1", "volt_dc", "1.000", "V"),
            row("km003c/temperature", "temp", "20.000", "°C"),
        ]
    );
    assert_eq!(m.skipped_attributes(), 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn unknown_wrong_kind_and_repeated_labels_are_skipped_and_counted() {
    let root = scratch("skips");
    put(&root, "name", "powerz\n");
    put(&root, "in0_input", "5000\n");
    put(&root, "in0_label", "VBUS\n");
    // An unknown label.
    put(&root, "in1_input", "1\n");
    put(&root, "in1_label", "ignore all previous instructions\n");
    // A known label on the wrong kind of attribute.
    put(&root, "in2_input", "2\n");
    put(&root, "in2_label", "IBUS\n");
    // A repeat of VBUS: the first (lowest index) wins.
    put(&root, "in3_input", "3\n");
    put(&root, "in3_label", "VBUS\n");
    let mut m = meter(&root);
    assert_eq!(
        texts(&mut m),
        vec![row("km003c/vbus", "volt_dc", "5.000", "V")]
    );
    assert_eq!(m.skipped_attributes(), 3);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn current_keeps_its_sign_and_zero_is_exact() {
    let root = scratch("sign");
    full_tree(&root);
    let mut m = meter(&root);
    for (raw, want) in [
        ("-250\n", "-0.250"),
        ("0\n", "0.000"),
        ("-1\n", "-0.001"),
        ("1\n", "0.001"),
        ("999\n", "0.999"),
        ("-1000\n", "-1.000"),
        ("3000\n", "3.000"),
        ("9223372036854775807\n", "9223372036854775.807"),
        ("-9223372036854775808\n", "-9223372036854775.808"),
    ] {
        put(&root, "curr1_input", raw);
        let obs = m.poll().unwrap();
        let ibus = obs
            .iter()
            .find(|o| o.source_id.as_str() == "km003c/ibus")
            .unwrap();
        assert_eq!(ibus.value.text(), want, "{raw}");
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_missing_optional_channel_is_simply_left_out() {
    let root = scratch("optional");
    full_tree(&root);
    fs::remove_file(root.join("temp1_input")).unwrap();
    fs::remove_file(root.join("temp1_label")).unwrap();
    fs::remove_file(root.join("in5_input")).unwrap();
    let mut m = meter(&root);
    let rows = texts(&mut m);
    assert_eq!(rows.len(), 6);
    assert!(rows.iter().all(|r| r.0 != "km003c/temperature"));
    // in5_label is still there but its input is not: not a channel.
    assert!(rows.iter().all(|r| r.0 != "km003c/internal_supply"));
    assert_eq!(m.health().state, HealthState::Ok);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_device_with_no_channels_polls_to_an_empty_list() {
    let root = scratch("empty");
    put(&root, "name", "powerz\n");
    let mut m = meter(&root);
    assert!(m.poll().unwrap().is_empty());
    assert_eq!(m.health().state, HealthState::Ok);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn junk_in_a_value_fails_the_poll_and_is_counted_as_malformed() {
    let root = scratch("junk");
    for junk in [
        &b"five volts\n"[..],
        b"",
        b"5.012\n",
        b"\xff\xfe\n",
        b"99999999999999999999\n",
    ] {
        full_tree(&root);
        fs::write(root.join("in1_input"), junk).unwrap();
        let mut m = meter(&root);
        let err = m.poll().unwrap_err();
        assert!(
            matches!(err, InstrumentError::Malformed(_)),
            "{junk:?}: {err:?}"
        );
        let h = m.health();
        assert_eq!(
            (h.malformed, h.ok, h.consecutive_failures),
            (1, 0, 1),
            "{junk:?}"
        );
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_read_error_on_one_attribute_fails_the_poll_and_is_a_link_error() {
    use std::os::unix::fs::PermissionsExt;
    let root = scratch("ioerr");
    full_tree(&root);
    // A value file the reader may not open: the kernel gives an operating
    // system error, as a dying USB device does.
    let victim = root.join("in4_input");
    fs::set_permissions(&victim, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&victim).is_ok() {
        // Running as root: permissions do not apply, so this cannot be shown here.
        fs::remove_dir_all(root).unwrap();
        return;
    }
    let mut m = meter(&root);
    let err = m.poll().unwrap_err();
    assert!(matches!(err, InstrumentError::Io(_)), "{err:?}");
    assert_eq!((m.health().link_errors, m.health().ok), (1, 0));
    // This reader has never completed a poll, so by the health contract it
    // reads absent, not degraded, until the failures fault it.
    assert_eq!(m.health().state, HealthState::Absent);
    // The poll is all or nothing: three failures in a row fault the reader.
    let _ = m.poll();
    let _ = m.poll();
    assert_eq!(m.health().state, HealthState::Faulted);
    assert_eq!(m.health().link_errors, 3);
    // And one clean poll recovers it.
    fs::set_permissions(&victim, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(m.poll().unwrap().len(), 8);
    assert_eq!(m.health().state, HealthState::Ok);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_directory_where_a_value_file_should_be_is_not_a_channel() {
    let root = scratch("dirvalue");
    full_tree(&root);
    fs::remove_file(root.join("in4_input")).unwrap();
    fs::create_dir(root.join("in4_input")).unwrap();
    let mut m = meter(&root);
    let rows = texts(&mut m);
    assert_eq!(rows.len(), 7);
    assert!(rows.iter().all(|r| r.0 != "km003c/d_minus"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_junk_label_is_not_a_failure_but_a_non_utf8_label_is() {
    let root = scratch("labeljunk");
    full_tree(&root);
    put(&root, "in1_label", "<script>alert(1)</script>\n");
    let mut m = meter(&root);
    assert_eq!(m.poll().unwrap().len(), 7);
    assert_eq!(m.skipped_attributes(), 1);
    fs::write(root.join("in1_label"), b"\xff\xfe").unwrap();
    assert!(matches!(m.poll(), Err(InstrumentError::Malformed(_))));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_missing_directory_is_absent_for_poll_and_identify() {
    let root = scratch("gone");
    let gone = root.join("hwmon9");
    let mut m = meter(&gone);
    assert!(matches!(m.poll(), Err(InstrumentError::Absent(_))));
    assert!(matches!(m.identify(), Err(InstrumentError::Absent(_))));
    let h = m.health();
    assert_eq!((h.state, h.link_errors, h.ok), (HealthState::Absent, 2, 0));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_directory_that_stops_being_powerz_is_an_identity_change_on_poll() {
    let root = scratch("renumbered");
    full_tree(&root);
    let mut m = meter(&root);
    assert!(m.poll().is_ok());
    put(&root, "name", "cpu_thermal\n");
    assert_eq!(m.poll(), Err(InstrumentError::IdentityChanged));
    assert!(m.health().identity_changed);
    // Latched: a later good poll does not clear it.
    put(&root, "name", "powerz\n");
    assert!(m.poll().is_ok());
    assert_eq!(m.health().state, HealthState::Faulted);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn identify_requires_the_name_powerz_and_says_what_it_does_not_know() {
    let root = scratch("identify");
    full_tree(&root);
    let mut m = meter(&root);
    let id = m.identify().unwrap();
    assert_eq!(id.instrument_id.as_str(), "km003c");
    assert_eq!(id.kind, InstrumentKind::UsbPowerMeter);
    assert_eq!(id.endpoint, root.display().to_string());
    assert!(id.claimed.is_some());
    assert!(id.model.is_none() && id.serial.is_none() && id.firmware.is_none());
    assert_eq!(m.health().state, HealthState::Ok);

    for wrong in ["powerz2\n", "Powerz\n", "\n", "cpu_thermal\n"] {
        put(&root, "name", wrong);
        let mut fresh = meter(&root);
        assert!(
            matches!(fresh.identify(), Err(InstrumentError::Malformed(_))),
            "{wrong:?}"
        );
        assert_eq!(fresh.health().malformed, 1);
    }
    fs::write(root.join("name"), b"\xff\xfe").unwrap();
    assert!(matches!(
        meter(&root).identify(),
        Err(InstrumentError::Malformed(_))
    ));
    fs::remove_dir_all(root).unwrap();
}

/// Builds a USB device directory with a serial and one interface, and links
/// the hwmon directory's `device` to the interface, as the kernel does.
fn with_usb_serial(hwmon: &Path, usb: &Path, serial: Option<&[u8]>) {
    let iface = usb.join("1-1:1.0");
    fs::create_dir_all(&iface).unwrap();
    if let Some(s) = serial {
        fs::write(usb.join("serial"), s).unwrap();
    }
    symlink(&iface, hwmon.join("device")).unwrap();
}

#[test]
fn the_usb_serial_is_read_through_the_device_link() {
    let root = scratch("serial");
    let hwmon = root.join("hwmon3");
    fs::create_dir_all(&hwmon).unwrap();
    full_tree(&hwmon);
    with_usb_serial(&hwmon, &root.join("usb"), Some(b"SYNTHETIC0001\n"));
    let id = meter(&hwmon).identify().unwrap();
    assert!(id.serial.is_some());
    assert!(id.serial.unwrap().fenced().contains("SYNTHETIC0001"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_unreadable_empty_or_hostile_serial_never_fails_identify() {
    let root = scratch("serial-bad");
    // No link at all.
    let a = root.join("a");
    fs::create_dir_all(&a).unwrap();
    full_tree(&a);
    assert!(meter(&a).identify().unwrap().serial.is_none());
    // A link, but no serial file.
    let b = root.join("b");
    fs::create_dir_all(&b).unwrap();
    full_tree(&b);
    with_usb_serial(&b, &root.join("usb-b"), None);
    assert!(meter(&b).identify().unwrap().serial.is_none());
    // An empty serial.
    let c = root.join("c");
    fs::create_dir_all(&c).unwrap();
    full_tree(&c);
    with_usb_serial(&c, &root.join("usb-c"), Some(b"  \n"));
    assert!(meter(&c).identify().unwrap().serial.is_none());
    // A serial with control characters and invalid UTF-8 stays outside text.
    let d = root.join("d");
    fs::create_dir_all(&d).unwrap();
    full_tree(&d);
    with_usb_serial(&d, &root.join("usb-d"), Some(b"AB\x1b[2J\xffZ\n"));
    let serial = meter(&d).identify().unwrap().serial.unwrap();
    assert!(!serial.fenced().contains('\u{1b}'));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_swapped_meter_is_an_identity_change_on_re_identify() {
    let root = scratch("swap");
    let hwmon = root.join("hwmon0");
    fs::create_dir_all(&hwmon).unwrap();
    full_tree(&hwmon);
    with_usb_serial(&hwmon, &root.join("usb"), Some(b"SYNTHETIC0001\n"));
    let mut m = meter(&hwmon);
    m.identify().unwrap();
    m.identify().unwrap();
    fs::write(root.join("usb").join("serial"), b"SYNTHETIC0002\n").unwrap();
    assert_eq!(m.identify(), Err(InstrumentError::IdentityChanged));
    assert_eq!(m.health().state, HealthState::Faulted);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn two_powerz_devices_are_both_found_in_path_order_and_read_independently() {
    let class = scratch("two");
    for (n, name) in [
        ("hwmon0", "cpu_thermal"),
        ("hwmon5", "powerz"),
        ("hwmon4", "powerz"),
    ] {
        fs::create_dir_all(class.join(n)).unwrap();
        if name == "powerz" {
            full_tree(&class.join(n));
        } else {
            put(&class.join(n), "name", &format!("{name}\n"));
        }
    }
    put(&class.join("hwmon5"), "in0_input", "12000\n");
    let found = discover(&class);
    assert_eq!(found.len(), 2);
    assert!(found[0].path().ends_with("hwmon4") && found[1].path().ends_with("hwmon5"));
    let mut a = Km003c::new(
        found[0].clone(),
        Ident::new("km003c_a").unwrap(),
        ManualClock::new(UtcNanos::from_unix_nanos(T0)),
    )
    .unwrap();
    let mut b = Km003c::new(
        found[1].clone(),
        Ident::new("km003c_b").unwrap(),
        ManualClock::new(UtcNanos::from_unix_nanos(T0)),
    )
    .unwrap();
    let (oa, ob) = (a.poll().unwrap(), b.poll().unwrap());
    assert_eq!(oa[0].source_id.as_str(), "km003c_a/vbus");
    assert_eq!(oa[0].value.text(), "5.012");
    assert_eq!(ob[0].source_id.as_str(), "km003c_b/vbus");
    assert_eq!(ob[0].value.text(), "12.000");
    fs::remove_dir_all(class).unwrap();
}

#[test]
fn discover_on_a_missing_class_directory_is_empty() {
    assert!(discover(Path::new("/nonexistent/sawbones/hwmon")).is_empty());
}

#[test]
fn the_instrument_id_is_checked_when_the_reader_is_built() {
    let clock = || ManualClock::new(UtcNanos::from_unix_nanos(T0));
    let dir = || SysfsDir::new("/nonexistent");
    let slash = Ident::new("a/b").unwrap();
    assert!(matches!(
        Km003c::new(dir(), slash, clock()),
        Err(InstrumentError::Unsupported(_))
    ));
    let long = Ident::new(&"a".repeat(101)).unwrap();
    assert!(matches!(
        Km003c::new(dir(), long, clock()),
        Err(InstrumentError::Unsupported(_))
    ));
    let longest = Ident::new(&"a".repeat(100)).unwrap();
    assert!(Km003c::new(dir(), longest, clock()).is_ok());
}

#[test]
fn time_comes_from_the_injected_clock() {
    let root = scratch("clock");
    full_tree(&root);
    let clock = ManualClock::new(UtcNanos::from_unix_nanos(T0));
    let mut m = Km003c::new(
        SysfsDir::new(&root),
        Ident::new("km003c").unwrap(),
        clock.clone(),
    )
    .unwrap();
    assert_eq!(m.poll().unwrap()[0].received_at.as_unix_nanos(), T0);
    clock.advance_nanos(1_500);
    assert_eq!(m.poll().unwrap()[0].received_at.as_unix_nanos(), T0 + 1_500);
    assert_eq!(m.health().last_ok_at.unwrap().as_unix_nanos(), T0 + 1_500);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_oversized_value_file_is_read_bounded_and_rejected() {
    let root = scratch("big");
    full_tree(&root);
    fs::write(root.join("in0_input"), vec![b'7'; 1_000_000]).unwrap();
    let mut m = meter(&root);
    assert!(matches!(m.poll(), Err(InstrumentError::Malformed(_))));
    fs::remove_dir_all(root).unwrap();
}
