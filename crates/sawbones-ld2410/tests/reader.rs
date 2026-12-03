//! `Ld2410` as an `Instrument`, against a scripted listen-only link.

mod common;

use std::io::ErrorKind;
use std::sync::Arc;
use std::time::Duration;

use common::*;
use sawbones_instrument::vocab::INSTRUMENT_ID_MAX_BYTES;
use sawbones_instrument::{
    HealthState, Instrument, InstrumentError, InstrumentKind, ManualClock, ScriptedLink, Step,
};
use sawbones_ld2410::{Ld2410, PollConfig};
use sawbones_reading::{Ident, Observation, TimestampQuality, Transport, UnitBasis, UtcNanos};

const T0: i64 = 1_800_000_000_000_000_000;

fn reader(steps: Vec<Step>) -> (Ld2410<ScriptedLink>, ManualClock) {
    reader_with(steps, PollConfig::default())
}

fn reader_with(steps: Vec<Step>, config: PollConfig) -> (Ld2410<ScriptedLink>, ManualClock) {
    let clock = ManualClock::new(UtcNanos::from_unix_nanos(T0));
    let r = Ld2410::new(
        Ident::new("ld2410-0").unwrap(),
        "/dev/ttyTEST0@256000",
        ScriptedLink::new(steps),
        Arc::new(clock.clone()),
    )
    .unwrap()
    .with_config(config);
    (r, clock)
}

fn value<'a>(obs: &'a [Observation], channel: &str) -> &'a Observation {
    let want = format!("ld2410-0/{channel}");
    obs.iter()
        .find(|o| o.source_id.as_str() == want)
        .unwrap_or_else(|| panic!("no {channel}"))
}

fn text<'a>(obs: &'a [Observation], channel: &str) -> &'a str {
    value(obs, channel).value.text()
}

#[test]
fn a_basic_frame_becomes_eight_observations() {
    let (mut r, _) = reader(vec![Step::Reply(basic(3, 81, 70, 150, 55, 200))]);
    let obs = r.poll().unwrap();
    assert_eq!(obs.len(), 8);
    assert_eq!(text(&obs, "presence"), "1");
    assert_eq!(text(&obs, "moving"), "1");
    assert_eq!(text(&obs, "stationary"), "1");
    assert_eq!(text(&obs, "moving_distance"), "0.81");
    assert_eq!(text(&obs, "stationary_distance"), "1.50");
    assert_eq!(text(&obs, "detection_distance"), "2.00");
    assert_eq!(text(&obs, "moving_energy"), "70");
    assert_eq!(text(&obs, "stationary_energy"), "55");
    for o in &obs {
        let (instrument, quantity) = o.source_id.as_str().split_once('/').unwrap();
        assert_eq!(instrument, "ld2410-0");
        let want = match quantity {
            "presence" | "moving" | "stationary" => "flag",
            "moving_distance" | "stationary_distance" | "detection_distance" => "distance",
            "moving_energy" | "stationary_energy" => "level",
            other => panic!("unexpected channel {other}"),
        };
        assert_eq!(o.quantity.as_str(), want);
        assert_eq!(o.received_at.as_unix_nanos(), T0);
        assert_eq!(o.source_timestamp, None);
        assert!(matches!(
            o.timestamp_quality,
            TimestampQuality::HostReceive { .. }
        ));
        assert_eq!(o.provenance.transport, Transport::Serial);
        assert_eq!(o.provenance.broker, "/dev/ttyTEST0@256000");
        assert!(o.provenance.topic.is_empty());
        assert!(!o.provenance.retained);
        assert_eq!(
            o.provenance.raw_payload,
            sawbones_reading::WorldText::new(&r.latest_report().unwrap().raw_hex(), 256)
        );
    }
    assert_eq!(
        r.latest_report().unwrap().raw_hex(),
        "F4 F3 F2 F1 0D 00 02 AA 03 51 00 46 96 00 37 C8 00 55 00 F8 F7 F6 F5"
    );
}

#[test]
fn units_and_unit_bases() {
    let (mut r, _) = reader(vec![Step::Reply(basic(3, 81, 70, 150, 55, 200))]);
    let obs = r.poll().unwrap();
    for q in [
        "moving_distance",
        "stationary_distance",
        "detection_distance",
    ] {
        let o = value(&obs, q);
        assert_eq!(o.unit.as_ref().unwrap().as_str(), "m");
        assert_eq!(o.unit_basis, UnitBasis::InferredFromName);
    }
    for q in [
        "presence",
        "moving",
        "stationary",
        "moving_energy",
        "stationary_energy",
    ] {
        let o = value(&obs, q);
        assert!(o.unit.is_none(), "{q}");
        assert_eq!(o.unit_basis, UnitBasis::Unknown, "{q}");
    }
}

#[test]
fn each_target_state_sets_the_flags() {
    for (state, presence, moving, stationary) in [
        (0u8, "0", "0", "0"),
        (1, "1", "1", "0"),
        (2, "1", "0", "1"),
        (3, "1", "1", "1"),
    ] {
        let (mut r, _) = reader(vec![Step::Reply(basic(state, 10, 20, 30, 40, 50))]);
        let obs = r.poll().unwrap();
        assert_eq!(text(&obs, "presence"), presence, "state {state}");
        assert_eq!(text(&obs, "moving"), moving, "state {state}");
        assert_eq!(text(&obs, "stationary"), stationary, "state {state}");
    }
}

#[test]
fn distances_are_exact_decimal_text_from_integer_centimetres() {
    // Detection distance goes through the same conversion.
    for (cm, want) in [
        (0u16, "0.00"),
        (1, "0.01"),
        (9, "0.09"),
        (10, "0.10"),
        (99, "0.99"),
        (100, "1.00"),
        (101, "1.01"),
        (1234, "12.34"),
        (65535, "655.35"),
    ] {
        let (mut r, _) = reader(vec![Step::Reply(basic(3, cm, 1, cm, 1, cm))]);
        let obs = r.poll().unwrap();
        assert_eq!(text(&obs, "moving_distance"), want);
        assert_eq!(text(&obs, "stationary_distance"), want);
        assert_eq!(text(&obs, "detection_distance"), want);
    }
}

#[test]
fn an_engineering_frame_serves_the_same_eight_and_keeps_the_gates() {
    let (mut r, _) = reader(vec![Step::Reply(VENDOR_ENGINEERING.to_vec())]);
    let obs = r.poll().unwrap();
    assert_eq!(obs.len(), 8);
    assert_eq!(text(&obs, "moving_distance"), "0.30");
    assert_eq!(text(&obs, "moving_energy"), "60");
    assert_eq!(text(&obs, "stationary_energy"), "57");
    assert!(r.latest_report().unwrap().is_engineering());
}

#[test]
fn a_burst_serves_the_latest_frame() {
    let mut burst = basic(1, 100, 10, 0, 0, 100);
    burst.extend_from_slice(&basic(1, 200, 20, 0, 0, 200));
    burst.extend_from_slice(&basic(2, 0, 0, 300, 30, 300));
    let (mut r, _) = reader(vec![Step::Reply(burst)]);
    let obs = r.poll().unwrap();
    assert_eq!(obs.len(), 8);
    assert_eq!(text(&obs, "moving"), "0");
    assert_eq!(text(&obs, "stationary"), "1");
    assert_eq!(text(&obs, "stationary_distance"), "3.00");
    assert_eq!(r.frames_seen(), 3);
}

#[test]
fn a_burst_across_several_reads_serves_the_latest_frame() {
    let steps = (1..=5u16)
        .map(|i| Step::Reply(basic(1, i * 10, 10, 0, 0, 0)))
        .collect();
    let (mut r, _) = reader(steps);
    let obs = r.poll().unwrap();
    assert_eq!(text(&obs, "moving_distance"), "0.50");
}

#[test]
fn frames_split_across_reads_inside_one_poll() {
    let f = basic(3, 81, 70, 150, 55, 200);
    for cut in 1..f.len() {
        let (mut r, _) = reader(vec![
            Step::Reply(f[..cut].to_vec()),
            Step::Reply(f[cut..].to_vec()),
        ]);
        let obs = r.poll().unwrap();
        assert_eq!(obs.len(), 8, "cut {cut}");
        assert_eq!(text(&obs, "moving_distance"), "0.81");
    }
}

#[test]
fn a_frame_split_across_two_polls() {
    let f = basic(3, 81, 70, 150, 55, 200);
    let (mut r, _) = reader(vec![
        Step::Reply(f[..9].to_vec()),
        Step::Silence,
        Step::Reply(f[9..].to_vec()),
    ]);
    assert!(r.poll().unwrap().is_empty());
    let obs = r.poll().unwrap();
    assert_eq!(obs.len(), 8);
}

#[test]
fn junk_and_a_bad_frame_do_not_fail_a_poll_with_a_good_frame() {
    let mut bad = basic(1, 11, 101, 31, 41, 51);
    let mut stream = vec![0x00, 0x13, 0x37];
    stream.append(&mut bad);
    stream.extend_from_slice(&basic(2, 0, 0, 250, 40, 250));
    stream.extend_from_slice(&[0xFF, 0xFE]);
    let (mut r, _) = reader(vec![Step::Reply(stream)]);
    let obs = r.poll().unwrap();
    assert_eq!(text(&obs, "stationary_distance"), "2.50");
    // One poll is one health event; the rejected frame is counted apart.
    let h = r.health();
    assert_eq!(h.malformed, 0);
    assert_eq!(h.ok, 1);
    assert_eq!(h.consecutive_failures, 0);
    assert_eq!(h.state, HealthState::Ok);
    assert_eq!(r.frames_rejected(), 1);
}

#[test]
fn only_bad_frames_is_malformed_and_counted() {
    let mut bad = basic(1, 11, 21, 31, 41, 51);
    bad[17] = 0x00; // wrong tail
    let (mut r, _) = reader(vec![Step::Reply(bad)]);
    match r.poll() {
        Err(InstrumentError::Malformed(w)) => assert!(!w.is_empty()),
        other => panic!("{other:?}"),
    }
    let h = r.health();
    assert_eq!(h.malformed, 1);
    assert_eq!(h.ok, 0);
    // The instrument contract keeps a reader that has never had a good call
    // as Absent, however many failures it counts.
    assert_eq!(h.state, HealthState::Absent);
    assert_eq!(h.consecutive_failures, 1);
    assert_eq!(r.frames_seen(), 0);
    assert!(r.latest_report().is_none());
}

#[test]
fn an_energy_out_of_range_is_malformed_not_clamped() {
    let (mut r, _) = reader(vec![Step::Reply(basic(1, 11, 200, 31, 41, 51))]);
    assert!(matches!(r.poll(), Err(InstrumentError::Malformed(_))));
}

#[test]
fn silence_before_any_frame_is_quiet_and_the_module_stays_absent() {
    let (mut r, _) = reader(vec![]);
    for _ in 0..10 {
        assert!(r.poll().unwrap().is_empty());
    }
    let h = r.health();
    assert_eq!(h.state, HealthState::Absent);
    assert_eq!((h.quiet, h.ok, h.timeouts), (10, 0, 0));
    assert_eq!(h.consecutive_failures, 0);
    assert_eq!(h.last_ok_at, None);
}

#[test]
fn silence_after_frames_is_quiet_then_a_timeout_at_the_stated_bound() {
    let (mut r, _) = reader(vec![
        Step::Reply(basic(1, 50, 5, 0, 0, 50)),
        Step::Silence,
        Step::Silence,
        Step::Silence,
        Step::Silence,
        Step::Silence,
    ]);
    assert_eq!(r.poll().unwrap().len(), 8);
    let ok_at = r.health().last_ok_at;
    // Silence within the bound is quiet: no new success, state unchanged.
    assert!(r.poll().unwrap().is_empty());
    assert!(r.poll().unwrap().is_empty());
    let h = r.health();
    assert_eq!((h.ok, h.quiet, h.state), (1, 2, HealthState::Ok));
    assert_eq!(h.last_ok_at, ok_at);
    assert_eq!(r.poll(), Err(InstrumentError::Timeout { waited_ms: 300 }));
    assert_eq!(r.poll(), Err(InstrumentError::Timeout { waited_ms: 400 }));
    let h = r.health();
    assert_eq!(h.timeouts, 2);
    assert_eq!(h.consecutive_failures, 2);
    assert_eq!(h.state, HealthState::Degraded);
    assert!(r.poll().is_err());
    assert_eq!(r.health().state, HealthState::Faulted);
}

#[test]
fn a_frame_after_silence_recovers_and_resets_the_count() {
    let (mut r, _) = reader(vec![
        Step::Reply(basic(1, 50, 5, 0, 0, 50)),
        // Ends the first poll's reads.
        Step::Silence,
        Step::Silence,
        Step::Silence,
        Step::Silence,
        Step::Silence,
        Step::Reply(basic(1, 50, 5, 0, 0, 50)),
    ]);
    // Each poll stops on the first silent read.
    assert_eq!(r.poll().unwrap().len(), 8);
    assert!(r.poll().unwrap().is_empty());
    assert!(r.poll().unwrap().is_empty());
    assert!(matches!(r.poll(), Err(InstrumentError::Timeout { .. })));
    assert!(matches!(r.poll(), Err(InstrumentError::Timeout { .. })));
    assert_eq!(r.poll().unwrap().len(), 8);
    assert_eq!(r.health().state, HealthState::Ok);
    // The silence counter starts again from zero.
    assert!(r.poll().unwrap().is_empty());
    assert!(r.poll().unwrap().is_empty());
    assert!(matches!(r.poll(), Err(InstrumentError::Timeout { .. })));
}

#[test]
fn the_timeout_threshold_and_read_timeout_are_configurable() {
    let config = PollConfig {
        read_timeout: Duration::from_millis(250),
        silent_polls_before_timeout: 1,
        ..PollConfig::default()
    };
    let (mut r, _) = reader_with(vec![Step::Reply(basic(1, 1, 1, 1, 1, 1))], config);
    assert_eq!(r.poll().unwrap().len(), 8);
    assert_eq!(r.poll(), Err(InstrumentError::Timeout { waited_ms: 250 }));
    // Zero values are raised to one rather than meaning "never" or "no reads".
    let config = PollConfig {
        max_reads: 0,
        silent_polls_before_timeout: 0,
        ..PollConfig::default()
    };
    let (mut r, _) = reader_with(vec![Step::Reply(basic(1, 1, 1, 1, 1, 1))], config);
    assert_eq!(r.poll().unwrap().len(), 8);
    assert!(matches!(r.poll(), Err(InstrumentError::Timeout { .. })));
}

#[test]
fn junk_alone_counts_as_silence() {
    let (mut r, _) = reader(vec![
        Step::Reply(vec![0x00, 0x01, 0x02]),
        Step::Reply(vec![0x03, 0x04]),
        Step::Reply(vec![0x05]),
    ]);
    assert!(r.poll().unwrap().is_empty());
    assert!(matches!(r.poll(), Ok(v) if v.is_empty()));
}

#[test]
fn a_link_error_is_io_and_counted() {
    let (mut r, _) = reader(vec![Step::Fail(ErrorKind::BrokenPipe)]);
    assert_eq!(r.poll(), Err(InstrumentError::Io("BrokenPipe".to_owned())));
    let h = r.health();
    assert_eq!(h.link_errors, 1);
    assert_eq!(h.state, HealthState::Absent);
}

#[test]
fn a_link_error_after_a_good_frame_still_serves_the_frame() {
    let (mut r, _) = reader(vec![
        Step::Reply(basic(1, 123, 5, 0, 0, 123)),
        Step::Fail(ErrorKind::TimedOut),
    ]);
    let obs = r.poll().unwrap();
    assert_eq!(text(&obs, "moving_distance"), "1.23");
    // The good frame wins: one poll, one health event, a success.
    let h = r.health();
    assert_eq!(h.link_errors, 0);
    assert_eq!(h.ok, 1);
    assert_eq!(h.state, HealthState::Ok);
}

#[test]
fn three_link_errors_in_a_row_fault_the_reader() {
    let (mut r, _) = reader(vec![
        Step::Fail(ErrorKind::BrokenPipe),
        Step::Fail(ErrorKind::BrokenPipe),
        Step::Fail(ErrorKind::BrokenPipe),
    ]);
    for _ in 0..3 {
        assert!(r.poll().is_err());
    }
    assert_eq!(r.health().state, HealthState::Faulted);
}

#[test]
fn reads_per_poll_are_bounded_and_the_rest_waits_for_the_next_poll() {
    let config = PollConfig {
        max_reads: 2,
        ..PollConfig::default()
    };
    let steps = (1..=5u16)
        .map(|i| Step::Reply(basic(1, i * 100, 10, 0, 0, 0)))
        .collect();
    let (mut r, _) = reader_with(steps, config);
    let obs = r.poll().unwrap();
    assert_eq!(text(&obs, "moving_distance"), "2.00");
    assert!(!r.link().is_finished());
    let obs = r.poll().unwrap();
    assert_eq!(text(&obs, "moving_distance"), "4.00");
    let obs = r.poll().unwrap();
    assert_eq!(text(&obs, "moving_distance"), "5.00");
    assert!(r.link().is_finished());
}

#[test]
fn a_poll_stops_at_the_first_silent_read() {
    let (mut r, _) = reader(vec![
        Step::Reply(basic(1, 100, 10, 0, 0, 0)),
        Step::Silence,
        Step::Reply(basic(1, 200, 10, 0, 0, 0)),
    ]);
    let obs = r.poll().unwrap();
    assert_eq!(text(&obs, "moving_distance"), "1.00");
    let obs = r.poll().unwrap();
    assert_eq!(text(&obs, "moving_distance"), "2.00");
}

#[test]
fn time_comes_from_the_injected_clock() {
    let (mut r, clock) = reader(vec![
        Step::Reply(basic(1, 1, 1, 1, 1, 1)),
        Step::Silence,
        Step::Reply(basic(1, 1, 1, 1, 1, 1)),
    ]);
    let first = r.poll().unwrap();
    clock.advance_nanos(5_000_000_000);
    let second = r.poll().unwrap();
    assert_eq!(first[0].received_at.as_unix_nanos(), T0);
    assert_eq!(second[0].received_at.as_unix_nanos(), T0 + 5_000_000_000);
    assert_eq!(
        r.health().last_ok_at.unwrap().as_unix_nanos(),
        T0 + 5_000_000_000
    );
}

#[test]
fn observations_serialise_with_exact_text_and_no_floats() {
    let (mut r, _) = reader(vec![Step::Reply(basic(3, 81, 70, 150, 55, 200))]);
    let obs = r.poll().unwrap();
    let json = serde_json::to_string(value(&obs, "moving_distance")).unwrap();
    assert!(json.contains(r#""value":{"text":"0.81"}"#), "{json}");
    assert!(json.contains(r#""unit":"m""#), "{json}");
}

#[test]
fn identify_claims_nothing_and_touches_no_link() {
    let (mut r, _) = reader(vec![Step::Reply(basic(1, 1, 1, 1, 1, 1))]);
    let id = r.identify().unwrap();
    assert_eq!(id.instrument_id.as_str(), "ld2410-0");
    assert_eq!(id.kind, InstrumentKind::SerialSensor);
    assert_eq!(id.endpoint, "/dev/ttyTEST0@256000");
    assert!(id.claimed.is_none());
    assert!(id.model.is_none());
    assert!(id.serial.is_none());
    assert!(id.firmware.is_none());
    assert!(id.same_instrument(&r.identify().unwrap()));
    // A swapped module cannot be detected: every identity is the same.
    // identify learns nothing, so it is quiet and the module stays Absent.
    let h = r.health();
    assert_eq!((h.ok, h.quiet, h.state), (0, 2, HealthState::Absent));
    assert!(!r.link().is_finished(), "identify read the link");
    assert_eq!(r.frames_seen(), 0);
    r.poll().unwrap();
    assert_eq!(r.frames_seen(), 1);
    assert_eq!(r.health().state, HealthState::Ok);
}

#[test]
fn the_reader_is_a_serial_sensor_and_never_writes() {
    let (mut r, _) = reader(vec![
        Step::Reply(basic(1, 1, 1, 1, 1, 1)),
        Step::Reply(vec![0xF4, 0xF3, 0xF2, 0xF1, 0xFF, 0xFF]),
        Step::Fail(ErrorKind::BrokenPipe),
    ]);
    assert_eq!(r.kind(), InstrumentKind::SerialSensor);
    assert_eq!(r.id().as_str(), "ld2410-0");
    let _ = r.poll();
    let _ = r.poll();
    let _ = r.poll();
    assert!(r.link().written().is_empty());
}

#[test]
fn instrument_ids_are_checked_at_construction() {
    let make = |id: &str| {
        Ld2410::new(
            Ident::new(id).unwrap(),
            "x",
            ScriptedLink::new([]),
            Arc::new(ManualClock::new(UtcNanos::from_unix_nanos(0))),
        )
    };
    assert!(matches!(make("a/b"), Err(InstrumentError::InvalidId)));
    let longest = "a".repeat(INSTRUMENT_ID_MAX_BYTES);
    assert!(make(&longest).is_ok());
    assert!(matches!(
        make(&format!("{longest}a")),
        Err(InstrumentError::InvalidId)
    ));
}

#[test]
fn the_longest_id_still_produces_valid_observations() {
    let longest = "a".repeat(INSTRUMENT_ID_MAX_BYTES);
    let mut r = Ld2410::new(
        Ident::new(&longest).unwrap(),
        "x",
        ScriptedLink::new([Step::Reply(basic(1, 1, 1, 1, 1, 1))]),
        Arc::new(ManualClock::new(UtcNanos::from_unix_nanos(0))),
    )
    .unwrap();
    let obs = r.poll().unwrap();
    assert_eq!(obs.len(), 8);
    assert!(obs.iter().all(|o| o.source_id.as_str().len() <= 64));
}

#[test]
fn a_missing_device_is_absent() {
    let (mut r, _) = reader(vec![Step::Fail(ErrorKind::NotFound)]);
    assert_eq!(
        r.poll(),
        Err(InstrumentError::Absent("NotFound".to_owned()))
    );
    let h = r.health();
    assert_eq!(h.link_errors, 1);
    assert_eq!(h.state, HealthState::Absent);
}

#[test]
fn a_poll_records_exactly_one_health_event() {
    // Good frame plus a rejected frame plus a link error: one event.
    let mut bad = basic(1, 11, 101, 31, 41, 51);
    bad.extend_from_slice(&basic(1, 5, 5, 5, 5, 5));
    let (mut r, _) = reader(vec![Step::Reply(bad), Step::Fail(ErrorKind::BrokenPipe)]);
    r.poll().unwrap();
    let h = r.health();
    assert_eq!(
        h.ok + h.timeouts + h.rejected + h.malformed + h.link_errors,
        1
    );
}

#[test]
fn the_default_uncertainty_is_stated_and_overridable() {
    let (mut r, _) = reader(vec![Step::Reply(basic(1, 1, 1, 1, 1, 1))]);
    let obs = r.poll().unwrap();
    assert_eq!(
        obs[0].timestamp_quality,
        TimestampQuality::HostReceive {
            uncertainty_ns: sawbones_ld2410::DEFAULT_UNCERTAINTY_NS
        }
    );
    let config = PollConfig {
        uncertainty_ns: 42,
        ..PollConfig::default()
    };
    let (mut r, _) = reader_with(vec![Step::Reply(basic(1, 1, 1, 1, 1, 1))], config);
    let obs = r.poll().unwrap();
    assert_eq!(
        obs[0].timestamp_quality,
        TimestampQuality::HostReceive { uncertainty_ns: 42 }
    );
}

#[test]
fn regression_358_junk_the_decoder_skips_is_counted_in_health() {
    let mut stream = vec![0x00, 0x13, 0x37];
    stream.extend_from_slice(&basic(2, 0, 0, 250, 40, 250));
    stream.extend_from_slice(&[0xFF, 0xFE]);
    let (mut r, _) = reader(vec![Step::Reply(stream)]);
    r.poll().unwrap();
    let h = r.health();
    // Three bytes in front of the frame; the two after it are kept as a
    // possible start of a header only if they match it (they do not).
    assert_eq!(h.discarded_bytes, r.decoder().discarded_bytes());
    assert!(h.discarded_bytes >= 3, "{h:?}");
    assert_eq!((h.state, h.ok, h.malformed), (HealthState::Ok, 1, 0));
}

#[test]
fn regression_358_a_clean_stream_discards_nothing() {
    let (mut r, _) = reader(vec![
        Step::Reply(basic(3, 81, 70, 150, 55, 200)),
        Step::Reply(basic(3, 81, 70, 150, 55, 200)),
    ]);
    r.poll().unwrap();
    r.poll().unwrap();
    assert_eq!(r.health().discarded_bytes, 0);
}
