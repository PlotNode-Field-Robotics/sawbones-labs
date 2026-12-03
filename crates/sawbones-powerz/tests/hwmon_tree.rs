//! The reader against fake hwmon trees in temporary directories.
//!
//! Every tree here is synthetic: it is shaped like what the upstream `powerz`
//! driver registers, not copied from a real meter.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sawbones_instrument::sysfs::SysfsDir;
use sawbones_instrument::{
    Clock, HealthState, Instrument, InstrumentError, InstrumentKind, ManualClock,
};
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

fn clock() -> Arc<dyn Clock> {
    Arc::new(ManualClock::new(UtcNanos::from_unix_nanos(T0)))
}

fn build(dir: &Path, id: &str) -> Km003c {
    Km003c::new(
        Ident::new(id).unwrap(),
        dir.display().to_string(),
        SysfsDir::new(dir),
        clock(),
    )
    .unwrap()
}

fn meter(dir: &Path) -> Km003c {
    build(dir, "km003c")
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
fn junk_in_one_value_is_counted_as_malformed_and_the_other_channels_are_served() {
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
        let obs = m.poll().unwrap();
        assert_eq!(obs.len(), 7, "{junk:?}");
        assert!(obs.iter().all(|o| o.source_id.as_str() != "km003c/cc1"));
        let h = m.health();
        // One poll, one health outcome: partial, with the first failure
        // counted in its own counter. Data was read, so no run of errors.
        assert_eq!(
            (h.malformed, h.ok, h.partial, h.consecutive_failures),
            (1, 0, 1, 0),
            "{junk:?}"
        );
        assert_eq!(h.state, HealthState::Degraded, "{junk:?}");
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_poll_where_nothing_is_readable_fails_with_the_first_failure() {
    let root = scratch("allbad");
    put(&root, "name", "powerz\n");
    put(&root, "in0_input", "junk\n");
    put(&root, "curr1_input", "also junk\n");
    let mut m = meter(&root);
    assert!(matches!(m.poll(), Err(InstrumentError::Malformed(_))));
    let h = m.health();
    assert_eq!((h.malformed, h.ok), (1, 0));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_clean_poll_is_one_health_event() {
    let root = scratch("one-event");
    full_tree(&root);
    let mut m = meter(&root);
    m.poll().unwrap();
    assert_eq!(m.health().ok, 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn regression_323_one_unreadable_channel_does_not_fail_the_poll() {
    use std::os::unix::fs::PermissionsExt;
    let root = scratch("ioerr");
    full_tree(&root);
    // A value file the reader may not open: the kernel gives an operating
    // system error, as a dying USB device does.
    let victim = root.join("in4_input");
    fs::set_permissions(&victim, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&victim).is_ok() {
        // Running as root: permissions do not apply, so this cannot be shown
        // here. It runs on CI as a normal user.
        fs::remove_dir_all(root).unwrap();
        return;
    }
    let mut m = meter(&root);
    let obs = m.poll().unwrap();
    assert_eq!(obs.len(), 7);
    assert!(obs.iter().all(|o| o.source_id.as_str() != "km003c/d_minus"));
    assert_eq!(
        (m.health().link_errors, m.health().ok, m.health().partial),
        (1, 0, 1)
    );
    // A partial poll read data: the meter is present and Degraded, and
    // partial polls never walk it to Faulted while data is served.
    assert_eq!(m.health().state, HealthState::Degraded);
    assert_eq!(m.poll().unwrap().len(), 7);
    assert_eq!(m.poll().unwrap().len(), 7);
    assert_eq!(m.health().state, HealthState::Degraded);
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
fn a_junk_label_is_skipped_and_a_non_utf8_label_is_counted_as_malformed() {
    let root = scratch("labeljunk");
    full_tree(&root);
    put(&root, "in1_label", "<script>alert(1)</script>\n");
    let mut m = meter(&root);
    assert_eq!(m.poll().unwrap().len(), 7);
    assert_eq!(m.skipped_attributes(), 1);
    fs::write(root.join("in1_label"), b"\xff\xfe").unwrap();
    // The channel behind an unreadable label is dropped and the failure is
    // counted; the rest of the poll is served.
    assert_eq!(m.poll().unwrap().len(), 7);
    assert_eq!(m.health().malformed, 1);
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
fn regression_323_identity_change_latches_for_every_later_poll() {
    let root = scratch("renumbered");
    full_tree(&root);
    let mut m = meter(&root);
    assert!(m.poll().is_ok());
    put(&root, "name", "cpu_thermal\n");
    assert_eq!(m.poll(), Err(InstrumentError::IdentityChanged));
    assert!(m.health().identity_changed);
    // Latched: a later good poll does not clear it.
    put(&root, "name", "powerz\n");
    assert_eq!(m.poll(), Err(InstrumentError::IdentityChanged));
    assert_eq!(m.poll(), Err(InstrumentError::IdentityChanged));
    assert_eq!(m.identify(), Err(InstrumentError::IdentityChanged));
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
    let mut other = Km003c::new(
        Ident::new("km003c").unwrap(),
        "bench-label",
        SysfsDir::new(&root),
        clock(),
    )
    .unwrap();
    assert_eq!(other.identify().unwrap().endpoint, "bench-label");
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
        Ident::new("km003c_a").unwrap(),
        "a",
        found[0].clone(),
        clock(),
    )
    .unwrap();
    let mut b = Km003c::new(
        Ident::new("km003c_b").unwrap(),
        "b",
        found[1].clone(),
        clock(),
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
    let new = |id: &str| {
        Km003c::new(
            Ident::new(id).unwrap(),
            "label",
            SysfsDir::new("/nonexistent"),
            clock(),
        )
    };
    assert!(matches!(new("a/b"), Err(InstrumentError::InvalidId)));
    assert!(matches!(
        new(&"a".repeat(33)),
        Err(InstrumentError::InvalidId)
    ));
    assert!(new(&"a".repeat(32)).is_ok());
}

#[test]
fn a_longest_instrument_id_still_gives_valid_source_ids() {
    let root = scratch("longid");
    full_tree(&root);
    let mut m = build(&root, &"a".repeat(32));
    let obs = m.poll().unwrap();
    assert_eq!(obs.len(), 8);
    for o in obs {
        assert!(o.source_id.as_str().len() <= 64);
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn time_comes_from_the_injected_clock() {
    let root = scratch("clock");
    full_tree(&root);
    let clock = ManualClock::new(UtcNanos::from_unix_nanos(T0));
    let mut m = Km003c::new(
        Ident::new("km003c").unwrap(),
        "label",
        SysfsDir::new(&root),
        Arc::new(clock.clone()),
    )
    .unwrap();
    assert_eq!(m.poll().unwrap()[0].received_at.as_unix_nanos(), T0);
    clock.advance_nanos(1_500);
    assert_eq!(m.poll().unwrap()[0].received_at.as_unix_nanos(), T0 + 1_500);
    assert_eq!(m.health().last_ok_at.unwrap().as_unix_nanos(), T0 + 1_500);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_oversized_value_file_is_read_bounded_and_its_channel_dropped() {
    let root = scratch("big");
    full_tree(&root);
    fs::write(root.join("in0_input"), vec![b'7'; 1_000_000]).unwrap();
    let mut m = meter(&root);
    let obs = m.poll().unwrap();
    assert_eq!(obs.len(), 7);
    assert!(obs.iter().all(|o| o.source_id.as_str() != "km003c/vbus"));
    assert_eq!(m.health().malformed, 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn the_unit_comes_from_the_vocabulary_and_is_inferred_never_declared() {
    let root = scratch("vocab");
    full_tree(&root);
    let obs = meter(&root).poll().unwrap();
    for o in &obs {
        assert_eq!(o.unit_basis, UnitBasis::InferredFromName);
    }
    let temp = obs.last().unwrap();
    assert_eq!(
        temp.quantity.as_str(),
        sawbones_instrument::vocab::quantity::TEMP
    );
    assert_eq!(
        temp.unit.as_ref().unwrap().to_string(),
        sawbones_instrument::vocab::unit::CELSIUS
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn provenance_names_the_operator_label_and_never_the_usb_serial_path() {
    let root = scratch("broker");
    let hwmon = root.join("hwmon3");
    fs::create_dir_all(&hwmon).unwrap();
    full_tree(&hwmon);
    with_usb_serial(
        &hwmon,
        &root.join("usb-SYNTHETIC0001"),
        Some(b"SYNTHETIC0001\n"),
    );
    let mut m = Km003c::new(
        Ident::new("km003c").unwrap(),
        "bench-meter",
        SysfsDir::new(&hwmon),
        clock(),
    )
    .unwrap();
    let id = m.identify().unwrap();
    let obs = m.poll().unwrap();
    for o in &obs {
        assert_eq!(o.provenance.broker, "bench-meter");
        let json = serde_json::to_string(o).unwrap();
        assert!(!json.contains("SYNTHETIC0001"), "{json}");
    }
    // The serial lives in the identity only.
    assert!(id.serial.unwrap().fenced().contains("SYNTHETIC0001"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_link_error_makes_the_next_poll_identify_again_and_a_swap_latches() {
    let root = scratch("poll-identifies");
    let hwmon = root.join("hwmon0");
    fs::create_dir_all(&hwmon).unwrap();
    full_tree(&hwmon);
    with_usb_serial(&hwmon, &root.join("usb"), Some(b"SYNTHETIC0001\n"));
    let mut m = meter(&hwmon);
    // The first poll identifies by itself.
    assert_eq!(m.poll().unwrap().len(), 8);
    fs::write(root.join("usb").join("serial"), b"SYNTHETIC0002\n").unwrap();
    // A different serial alone is not noticed mid-run, only after a link error.
    assert_eq!(m.poll().unwrap().len(), 8);
    fs::remove_file(hwmon.join("name")).unwrap();
    assert!(m.poll().is_err());
    put(&hwmon, "name", "powerz\n");
    assert_eq!(m.poll(), Err(InstrumentError::IdentityChanged));
    assert_eq!(m.poll(), Err(InstrumentError::IdentityChanged));
    assert_eq!(m.health().state, HealthState::Faulted);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn after_a_link_error_the_same_meter_is_served_again() {
    let root = scratch("relink");
    let hwmon = root.join("hwmon0");
    fs::create_dir_all(&hwmon).unwrap();
    full_tree(&hwmon);
    with_usb_serial(&hwmon, &root.join("usb"), Some(b"SYNTHETIC0001\n"));
    let mut m = meter(&hwmon);
    assert!(m.poll().is_ok());
    fs::remove_file(hwmon.join("name")).unwrap();
    assert!(m.poll().is_err());
    put(&hwmon, "name", "powerz\n");
    assert_eq!(m.poll().unwrap().len(), 8);
    assert_eq!(m.health().state, HealthState::Ok);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn regression_348_a_channel_file_that_vanishes_is_a_partial_poll_not_a_silent_skip() {
    let root = scratch("vanish");
    full_tree(&root);
    let mut m = meter(&root);
    assert_eq!(m.poll().unwrap().len(), 8);
    assert_eq!(m.health().state, HealthState::Ok);
    fs::remove_file(root.join("in0_input")).unwrap();
    // The other seven are served, and health says a channel is missing.
    let rows = texts(&mut m);
    assert_eq!(rows.len(), 7);
    assert!(rows.iter().all(|r| r.0 != "km003c/vbus"));
    let h = m.health();
    assert_eq!(h.state, HealthState::Degraded, "{h:?}");
    assert_eq!((h.partial, h.link_errors), (1, 1), "{h:?}");
    // It stays flagged on every poll while the file is gone (never Faulted:
    // partial polls do not walk to it), and clears when the file is back.
    for _ in 0..5 {
        assert_eq!(m.poll().unwrap().len(), 7);
    }
    assert_eq!(m.health().state, HealthState::Degraded);
    put(&root, "in0_input", "5012\n");
    assert_eq!(m.poll().unwrap().len(), 8);
    assert_eq!(m.health().state, HealthState::Ok);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn regression_348_every_channel_vanishing_is_an_error_not_an_empty_success() {
    let root = scratch("vanish-all");
    full_tree(&root);
    let mut m = meter(&root);
    assert_eq!(m.poll().unwrap().len(), 8);
    for n in ["in0", "in1", "in2", "in3", "in4", "in5", "curr1", "temp1"] {
        fs::remove_file(root.join(format!("{n}_input"))).unwrap();
    }
    assert!(matches!(m.poll(), Err(InstrumentError::Absent(_))));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn regression_348_a_channel_that_never_existed_is_still_left_out_quietly() {
    let root = scratch("never");
    full_tree(&root);
    fs::remove_file(root.join("temp1_input")).unwrap();
    let mut m = meter(&root);
    for _ in 0..3 {
        assert_eq!(m.poll().unwrap().len(), 7);
    }
    assert_eq!(m.health().state, HealthState::Ok);
    fs::remove_dir_all(root).unwrap();
}
