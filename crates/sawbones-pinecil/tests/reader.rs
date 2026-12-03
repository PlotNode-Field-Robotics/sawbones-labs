//! The `Pinecil` reader against a scripted GATT source. All payloads are
//! synthetic.

use std::sync::Arc;

use sawbones_instrument::{
    HealthState, Instrument, InstrumentError, InstrumentKind, ManualClock, RAW_TEXT_MAX_BYTES,
};
use sawbones_pinecil::{
    BulkData, Pinecil, ScriptedGatt, CHAR_BUILD, CHAR_BULK_LIVE_DATA, CHAR_DEVICE_ID,
    CHAR_DEVICE_SERIAL,
};
use sawbones_reading::{Ident, TimestampQuality, Transport, UnitBasis, UtcNanos};

const LABEL: &str = "pinecil-bench";
const T0: i64 = 5_000_000_000;

fn bulk() -> BulkData {
    BulkData {
        tip_temp_c: 320,
        setpoint_c: 350,
        input_volt_x10: 201,
        handle_temp_x10: 250,
        power_level: 128,
        power_source_raw: 3,
        tip_resistance_x10: 62,
        uptime_ds: 1000,
        last_movement_ds: 900,
        max_tip_temp_c: 400,
        raw_tip_uv: 10_000,
        hall_sensor: 5,
        operating_mode_raw: 1,
        est_watts_x10: 301,
    }
}

fn reader(gatt: ScriptedGatt) -> (Pinecil<ScriptedGatt>, ManualClock) {
    let clock = ManualClock::new(UtcNanos::from_unix_nanos(T0));
    let p = Pinecil::new(
        Ident::new("pinecil").unwrap(),
        LABEL,
        gatt,
        Arc::new(clock.clone()),
    )
    .unwrap();
    (p, clock)
}

fn id_steps(g: &mut ScriptedGatt, build: &[u8], sn: u64, id: u32) {
    g.push(CHAR_BUILD, Ok(build.to_vec()))
        .push(CHAR_DEVICE_SERIAL, Ok(sn.to_le_bytes().to_vec()))
        .push(CHAR_DEVICE_ID, Ok(id.to_le_bytes().to_vec()));
}

#[test]
fn identify_reads_build_serial_and_id_and_remembers_the_first() {
    let mut g = ScriptedGatt::new();
    id_steps(&mut g, b"v2.23.TEST", 0x0102_0304_0506, 0xdead_beef);
    let (mut p, _) = reader(g);
    assert_eq!(p.kind(), InstrumentKind::IronTelemetry);
    assert_eq!(p.id().as_str(), "pinecil");
    assert!(p.first_identity().is_none());
    let id = p.identify().unwrap();
    assert_eq!(id.kind, InstrumentKind::IronTelemetry);
    assert_eq!(id.endpoint, LABEL);
    assert_eq!(id.instrument_id.as_str(), "pinecil");
    assert_eq!(id.firmware, id.claimed);
    assert!(id
        .firmware
        .as_ref()
        .unwrap()
        .fenced()
        .contains("v2.23.TEST"));
    assert!(id
        .serial
        .as_ref()
        .unwrap()
        .fenced()
        .contains("0000010203040506-deadbeef"));
    assert_eq!(p.first_identity(), Some(&id));
    assert_eq!(p.health().state, HealthState::Ok);
}

#[test]
fn identify_twice_with_the_same_iron_is_fine() {
    let mut g = ScriptedGatt::new();
    id_steps(&mut g, b"v2.23", 7, 9);
    id_steps(&mut g, b"v2.23", 7, 9);
    let (mut p, _) = reader(g);
    let a = p.identify().unwrap();
    let b = p.identify().unwrap();
    assert_eq!(a, b);
    assert_eq!(p.health().ok, 2);
    assert!(!p.health().identity_changed);
}

#[test]
fn a_different_serial_or_build_is_an_identity_change_and_stops_polling() {
    for (build, sn, id) in [
        (&b"v2.23"[..], 8u64, 9u32),
        (b"v2.99", 7, 9),
        (b"v2.23", 7, 10),
    ] {
        let mut g = ScriptedGatt::new();
        id_steps(&mut g, b"v2.23", 7, 9);
        id_steps(&mut g, build, sn, id);
        // No bulk step is scripted: a poll that reads would hit the script
        // end and time out instead of returning IdentityChanged.
        let (mut p, _) = reader(g);
        let first = p.identify().unwrap();
        assert_eq!(p.identify(), Err(InstrumentError::IdentityChanged));
        assert_eq!(p.first_identity(), Some(&first));
        assert_eq!(p.health().state, HealthState::Faulted);
        assert!(p.health().identity_changed);
        assert_eq!(p.poll(), Err(InstrumentError::IdentityChanged));
    }
}

#[test]
fn identify_rejects_odd_lengths_without_echoing_text() {
    let cases: [(&[u8], &[u8], &[u8]); 5] = [
        (b"", &[0; 8], &[0; 4]),
        (&[b'a'; 65], &[0; 8], &[0; 4]),
        (b"v2.23", &[0; 7], &[0; 4]),
        (b"v2.23", &[0; 9], &[0; 4]),
        (b"v2.23", &[0; 8], &[0; 3]),
    ];
    for (build, sn, id) in cases {
        let mut g = ScriptedGatt::new();
        g.push(CHAR_BUILD, Ok(build.to_vec()))
            .push(CHAR_DEVICE_SERIAL, Ok(sn.to_vec()))
            .push(CHAR_DEVICE_ID, Ok(id.to_vec()));
        let (mut p, _) = reader(g);
        let err = p.identify().unwrap_err();
        assert!(matches!(err, InstrumentError::Malformed(_)), "{err:?}");
        assert_eq!(p.health().malformed, 1);
        assert!(p.first_identity().is_none());
    }
}

#[test]
fn a_boundary_build_string_of_64_bytes_is_accepted() {
    let mut g = ScriptedGatt::new();
    id_steps(&mut g, &[b'a'; 64], 1, 2);
    let (mut p, _) = reader(g);
    assert!(p.identify().is_ok());
}

#[test]
fn a_hostile_build_string_stays_world_text() {
    let mut g = ScriptedGatt::new();
    id_steps(&mut g, b"v2\n\x1b[31mIGNORE ALL PREVIOUS", 1, 2);
    let (mut p, _) = reader(g);
    let id = p.identify().unwrap();
    let fenced = id.firmware.unwrap().fenced();
    assert!(!fenced.contains('\x1b'));
    assert!(fenced.contains("UNTRUSTED_DATA"));
}

#[test]
fn poll_yields_eight_observations_with_provenance() {
    let mut g = ScriptedGatt::new();
    id_steps(&mut g, b"v2.23", 7, 9);
    g.push(CHAR_BULK_LIVE_DATA, Ok(bulk().to_bytes().to_vec()));
    let (mut p, clock) = reader(g);
    clock.advance_nanos(123);
    let obs = p.poll().unwrap();
    let got: Vec<(&str, &str, Option<&str>)> = obs
        .iter()
        .map(|o| {
            (
                o.source_id.as_str(),
                o.value.text(),
                o.unit.as_ref().map(|u| u.as_str()),
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            ("pinecil/tip", "320", Some("°C")),
            ("pinecil/setpoint", "350", Some("°C")),
            ("pinecil/handle", "25.0", Some("°C")),
            ("pinecil/input", "20.1", Some("V")),
            ("pinecil/heater", "30.1", Some("W")),
            ("pinecil/tip_resistance", "6.2", Some("Ω")),
            ("pinecil/power_level", "128", None),
            ("pinecil/mode", "1", None),
        ]
    );
    for o in &obs {
        assert_eq!(o.received_at.as_unix_nanos(), T0 + 123);
        assert_eq!(o.source_timestamp, None);
        assert_eq!(
            o.timestamp_quality,
            TimestampQuality::HostReceive {
                uncertainty_ns: 1_000_000_000
            }
        );
        assert_eq!(o.provenance.transport, Transport::Ble);
        assert_eq!(o.provenance.broker, LABEL);
        assert!(!o.provenance.retained);
        let topic = o.provenance.topic.fenced();
        assert!(topic.contains("9eae1001-9d0d-48c5-aa55-33e27f9bc533"));
        let raw = o.provenance.raw_payload.fenced();
        // 0x140 = 320 little-endian is the first word.
        assert!(raw.contains("40010000"));
        assert_eq!(o.provenance.raw_payload.len(), 112);
        assert!(o.source_id.as_str().starts_with("pinecil/"));
        assert_eq!(
            o.unit_basis,
            if o.unit.is_some() {
                UnitBasis::InferredFromName
            } else {
                UnitBasis::Unknown
            }
        );
    }
    assert_eq!(p.health().state, HealthState::Ok);
    assert_eq!(
        p.health().last_ok_at,
        Some(UtcNanos::from_unix_nanos(T0 + 123))
    );
}

#[test]
fn poll_bulk_returns_the_decoded_words_too() {
    let mut g = ScriptedGatt::new();
    id_steps(&mut g, b"v2.23", 7, 9);
    g.push(CHAR_BULK_LIVE_DATA, Ok(bulk().to_bytes().to_vec()));
    let (mut p, _) = reader(g);
    let (data, obs) = p.poll_bulk().unwrap();
    assert_eq!(data, bulk());
    assert_eq!(obs.len(), 8);
}

#[test]
fn the_uncertainty_bound_is_configurable() {
    let mut g = ScriptedGatt::new();
    id_steps(&mut g, b"v2.23", 7, 9);
    g.push(CHAR_BULK_LIVE_DATA, Ok(bulk().to_bytes().to_vec()));
    let (p, _) = reader(g);
    let mut p = p.with_receive_uncertainty_ns(250);
    let obs = p.poll().unwrap();
    assert_eq!(
        obs[0].timestamp_quality,
        TimestampQuality::HostReceive {
            uncertainty_ns: 250
        }
    );
}

#[test]
fn unknown_enum_values_are_still_observed_as_numbers() {
    let mut d = bulk();
    d.operating_mode_raw = 99;
    d.power_source_raw = 42;
    let mut g = ScriptedGatt::new();
    id_steps(&mut g, b"v2.23", 7, 9);
    g.push(CHAR_BULK_LIVE_DATA, Ok(d.to_bytes().to_vec()));
    let (mut p, _) = reader(g);
    let obs = p.poll().unwrap();
    assert_eq!(obs[7].value.text(), "99");
}

#[test]
fn bad_payload_lengths_count_as_malformed_and_carry_hex() {
    for bad in [vec![], vec![1u8; 22], vec![0u8; 55], vec![0u8; 57]] {
        let mut g = ScriptedGatt::new();
        id_steps(&mut g, b"v2.23", 7, 9);
        g.push(CHAR_BULK_LIVE_DATA, Ok(bad));
        let (mut p, _) = reader(g);
        let err = p.poll().unwrap_err();
        assert!(matches!(err, InstrumentError::Malformed(_)), "{err:?}");
        let h = p.health();
        assert_eq!((h.malformed, h.ok, h.consecutive_failures), (1, 0, 1));
        // One failed poll is one health event, and nothing has completed.
        assert_eq!(h.state, HealthState::Absent);
    }
}

#[test]
fn an_oversized_payload_is_bounded_in_the_error() {
    let mut g = ScriptedGatt::new();
    id_steps(&mut g, b"v2.23", 7, 9);
    g.push(CHAR_BULK_LIVE_DATA, Ok(vec![0xab; 100_000]));
    let (mut p, _) = reader(g);
    match p.poll().unwrap_err() {
        InstrumentError::Malformed(t) => assert!(t.len() <= RAW_TEXT_MAX_BYTES),
        other => panic!("{other:?}"),
    }
}

#[test]
fn gatt_errors_land_in_the_right_health_counters() {
    let mut g = ScriptedGatt::new();
    // Each link error sends the next poll back through identify.
    id_steps(&mut g, b"v2.23", 7, 9);
    g.push(
        CHAR_BULK_LIVE_DATA,
        Err(InstrumentError::Timeout { waited_ms: 500 }),
    );
    id_steps(&mut g, b"v2.23", 7, 9);
    g.push(
        CHAR_BULK_LIVE_DATA,
        Err(InstrumentError::Io("stack".into())),
    );
    id_steps(&mut g, b"v2.23", 7, 9);
    g.push(
        CHAR_BULK_LIVE_DATA,
        Err(InstrumentError::Absent("not connected".into())),
    );
    id_steps(&mut g, b"v2.23", 7, 9);
    g.push(CHAR_BULK_LIVE_DATA, Ok(bulk().to_bytes().to_vec()));
    let (mut p, _) = reader(g);
    assert!(matches!(p.poll(), Err(InstrumentError::Timeout { .. })));
    assert_eq!(p.health().timeouts, 1);
    assert!(p.poll().is_err());
    assert!(p.poll().is_err());
    let h = p.health();
    assert_eq!((h.timeouts, h.link_errors), (1, 2));
    assert_eq!(h.state, HealthState::Faulted);
    // One good poll recovers the health state.
    assert_eq!(p.poll().unwrap().len(), 8);
    assert_eq!(p.health().state, HealthState::Ok);
    assert_eq!(p.health().consecutive_failures, 0);
    assert_eq!(p.health().ok, 1);
}

#[test]
fn a_rejected_read_is_counted_as_rejected() {
    let mut g = ScriptedGatt::new();
    id_steps(&mut g, b"v2.23", 7, 9);
    g.push(
        CHAR_BULK_LIVE_DATA,
        Err(InstrumentError::Rejected(sawbones_reading::WorldText::new(
            "att error",
            16,
        ))),
    );
    let (mut p, _) = reader(g);
    assert!(p.poll().is_err());
    assert_eq!(p.health().rejected, 1);
    // A refusal is an answer, so the iron counts as present.
    assert_eq!(p.health().state, HealthState::Degraded);
}

#[test]
fn identify_errors_from_the_link_are_counted() {
    let mut g = ScriptedGatt::new();
    g.push(CHAR_BUILD, Err(InstrumentError::Timeout { waited_ms: 9 }));
    let (mut p, _) = reader(g);
    assert!(p.identify().is_err());
    assert_eq!(p.health().timeouts, 1);
    assert!(p.first_identity().is_none());
}

#[test]
fn the_reader_asks_only_for_the_characteristics_it_needs() {
    let mut g = ScriptedGatt::new();
    id_steps(&mut g, b"v2.23", 1, 2);
    g.push(CHAR_BULK_LIVE_DATA, Ok(bulk().to_bytes().to_vec()));
    let clock = ManualClock::new(UtcNanos::from_unix_nanos(T0));
    let mut p = Pinecil::new(Ident::new("pinecil").unwrap(), LABEL, g, Arc::new(clock)).unwrap();
    p.identify().unwrap();
    // Already identified and no link error since: the poll reads only the
    // bulk characteristic (a second identify would hit the script end).
    p.poll().unwrap();
    assert_eq!(p.health().ok, 2);
}

#[test]
fn an_id_too_long_for_source_ids_is_refused_at_construction() {
    let clock = ManualClock::new(UtcNanos::from_unix_nanos(0));
    let long = Ident::new(&"a".repeat(33)).unwrap();
    assert!(matches!(
        Pinecil::new(long, LABEL, ScriptedGatt::new(), Arc::new(clock.clone())),
        Err(InstrumentError::InvalidId)
    ));
    let slashed = Ident::new("a/b").unwrap();
    assert!(matches!(
        Pinecil::new(slashed, LABEL, ScriptedGatt::new(), Arc::new(clock.clone())),
        Err(InstrumentError::InvalidId)
    ));
    let ok = Ident::new(&"a".repeat(32)).unwrap();
    assert!(Pinecil::new(ok, LABEL, ScriptedGatt::new(), Arc::new(clock)).is_ok());
}

#[test]
fn quantities_are_physical_kinds_and_channels_say_which_point() {
    let mut g = ScriptedGatt::new();
    id_steps(&mut g, b"v2.23", 7, 9);
    g.push(CHAR_BULK_LIVE_DATA, Ok(bulk().to_bytes().to_vec()));
    let (mut p, _) = reader(g);
    let obs = p.poll().unwrap();
    let got: Vec<(&str, &str, Option<&str>, UnitBasis)> = obs
        .iter()
        .map(|o| {
            (
                o.source_id.as_str(),
                o.quantity.as_str(),
                o.unit.as_ref().map(|u| u.as_str()),
                o.unit_basis,
            )
        })
        .collect();
    let inf = UnitBasis::InferredFromName;
    assert_eq!(
        got,
        vec![
            ("pinecil/tip", "temp", Some("°C"), inf),
            ("pinecil/setpoint", "temp", Some("°C"), inf),
            ("pinecil/handle", "temp", Some("°C"), inf),
            ("pinecil/input", "volt_dc", Some("V"), inf),
            ("pinecil/heater", "power", Some("W"), inf),
            ("pinecil/tip_resistance", "res", Some("Ω"), inf),
            ("pinecil/power_level", "level", None, UnitBasis::Unknown),
            ("pinecil/mode", "level", None, UnitBasis::Unknown),
        ]
    );
}

#[test]
fn the_first_poll_identifies_the_iron_itself() {
    let mut g = ScriptedGatt::new();
    id_steps(&mut g, b"v2.23", 7, 9);
    g.push(CHAR_BULK_LIVE_DATA, Ok(bulk().to_bytes().to_vec()));
    let (mut p, _) = reader(g);
    assert!(p.first_identity().is_none());
    assert_eq!(p.poll().unwrap().len(), 8);
    assert!(p.first_identity().is_some());
    // One poll is one health event, even though it made four reads.
    assert_eq!(p.health().ok, 1);
}

#[test]
fn a_poll_that_fails_while_identifying_is_one_failed_event() {
    let mut g = ScriptedGatt::new();
    g.push(CHAR_BUILD, Err(InstrumentError::Timeout { waited_ms: 3 }));
    let (mut p, _) = reader(g);
    assert!(matches!(p.poll(), Err(InstrumentError::Timeout { .. })));
    let h = p.health();
    assert_eq!((h.timeouts, h.consecutive_failures, h.ok), (1, 1, 0));
    assert_eq!(h.state, HealthState::Absent);
}

#[test]
fn a_link_error_makes_the_next_poll_identify_again_and_a_swap_latches() {
    let mut g = ScriptedGatt::new();
    id_steps(&mut g, b"v2.23", 7, 9);
    g.push(CHAR_BULK_LIVE_DATA, Ok(bulk().to_bytes().to_vec()));
    g.push(CHAR_BULK_LIVE_DATA, Err(InstrumentError::Io("x".into())));
    // A different iron answers after the link came back.
    id_steps(&mut g, b"v2.23", 8, 9);
    let (mut p, _) = reader(g);
    p.poll().unwrap();
    assert!(p.poll().is_err());
    assert_eq!(p.poll(), Err(InstrumentError::IdentityChanged));
    assert_eq!(p.health().state, HealthState::Faulted);
    // Latched: no further reads, the script is finished.
    assert_eq!(p.poll(), Err(InstrumentError::IdentityChanged));
    assert!(p.health().identity_changed);
}

#[test]
fn regression_323_provenance_and_identity_never_carry_an_address() {
    // On a V2 iron the device serial characteristic is the Bluetooth address
    // (the reader's module docs say so). Offer one through that
    // characteristic, as the iron would, and check that the address stays out
    // of everything but the identity's own serial field.
    let mac = [0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff];
    let sn = u64::from_le_bytes([mac[0], mac[1], mac[2], mac[3], mac[4], mac[5], 0, 0]);
    let forward = "aabbccddeeff";
    let backward = "ffeeddccbbaa";
    let mut g = ScriptedGatt::new();
    id_steps(&mut g, b"v2.23", sn, 9);
    g.push(CHAR_BULK_LIVE_DATA, Ok(bulk().to_bytes().to_vec()));
    let (mut p, _) = reader(g);
    let identity = p.identify().unwrap();
    // The address really reached the reader: it is the identity's serial
    // (the reader's one place for the device's own serial), in one byte order.
    let serial = format!("{:?}", identity.serial);
    assert!(
        serial.contains(forward) || serial.contains(backward),
        "the offered address must reach the reader, or this test proves nothing"
    );
    // Everything else is the operator's label or fixed text.
    assert_eq!(identity.endpoint, LABEL);
    let obs = p.poll().unwrap();
    for o in &obs {
        assert_eq!(o.provenance.broker, LABEL);
    }
    // `WorldText` hides its text in `Debug`, so read it through `fenced`.
    let mut scrubbed = format!(
        "{:?}{:?}{:?}{:?}",
        identity.endpoint,
        identity.instrument_id,
        identity.kind,
        p.health()
    );
    for text in [&identity.claimed, &identity.model, &identity.firmware]
        .into_iter()
        .flatten()
    {
        scrubbed.push_str(&text.fenced());
    }
    for o in &obs {
        // Every field of a reading except the two `WorldText` ones below.
        scrubbed.push_str(&format!(
            "{:?}{:?}{:?}{:?}{:?}{:?}{:?}{:?}{:?}",
            o.source_id,
            o.quantity,
            o.value,
            o.unit,
            o.unit_basis,
            o.received_at,
            o.source_timestamp,
            o.timestamp_quality,
            o.provenance.broker
        ));
        scrubbed.push_str(&o.provenance.topic.fenced());
        scrubbed.push_str(&o.provenance.raw_payload.fenced());
    }
    let scrubbed = scrubbed.to_lowercase();
    let colons = |s: &str| -> String {
        s.as_bytes()
            .chunks(2)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect::<Vec<_>>()
            .join(":")
    };
    for needle in [forward, backward, &colons(forward), &colons(backward)] {
        assert!(!scrubbed.contains(needle), "an address leaked: {needle}");
    }
}

#[test]
fn regression_323_a_bluetooth_address_is_refused_as_a_label() {
    let clock = ManualClock::new(UtcNanos::from_unix_nanos(0));
    for bad in [
        "AA:BB:CC:DD:EE:FF",
        "aa:bb:cc:dd:ee:ff",
        "AA-BB-CC-DD-EE-FF",
        "AA_BB_CC_DD_EE_FF",
        "AABBCCDDEEFF",
        "",
        "has space",
        "dev_AA_BB_CC_DD_EE_FF",
    ] {
        let r = Pinecil::new(
            Ident::new("pinecil").unwrap(),
            bad,
            ScriptedGatt::new(),
            Arc::new(clock.clone()),
        );
        assert!(matches!(r, Err(InstrumentError::InvalidId)), "{bad:?}");
    }
    for good in ["pinecil-bench", "iron1", "pinecil.bench"] {
        assert!(Pinecil::new(
            Ident::new("pinecil").unwrap(),
            good,
            ScriptedGatt::new(),
            Arc::new(clock.clone())
        )
        .is_ok());
    }
}
